// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional UPnP IGD port mapping (`std`-only) so friends outside the home network can reach
//! direct UDP sessions without manual router configuration.

use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Where SSDP discovery requests go.
pub const SSDP_ADDR: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
/// How long discovery waits for a router to answer.
pub const DISCOVER_TIMEOUT: Duration = Duration::from_secs(2);
/// Time allowed for each HTTP exchange with the router.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(2);
/// Lease asked for (seconds); renewed while the server runs.
pub const LEASE_SECS: u32 = 3600;
/// Description shown in the router's port-forwarding table.
pub const MAPPING_DESCRIPTION: &str = "GotTwoApples MP";

const SEARCH_TARGETS: [&str; 4] = [
    "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
    "urn:schemas-upnp-org:device:InternetGatewayDevice:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];
const MORE_ANSWERS: Duration = Duration::from_millis(300);
const MAX_HTTP_RESPONSE: usize = 1 << 20;

/// Current state of optional UPnP port forwarding. Cheap to clone; read via [`UpnpState`].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum UpnpStatus {
    #[default]
    Off,
    Mapping,
    Mapped(SocketAddrV4),
    NoRouter,
    Refused(String),
    Unreachable(Ipv4Addr),
}

impl UpnpStatus {
    pub fn public_endpoint(&self) -> Option<SocketAddr> {
        match self {
            Self::Mapped(a) => Some(SocketAddr::V4(*a)),
            _ => None,
        }
    }

    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Mapping)
    }

    pub fn describe(&self, port: u16) -> String {
        match self {
            Self::Off => format!(
                "UPnP is off: forward UDP port {port} manually if hosting direct UDP over the internet."
            ),
            Self::Mapping => format!("Opening UDP port {port} on your router via UPnP..."),
            Self::Mapped(a) => format!("UPnP mapped: friends join at {a}"),
            Self::NoRouter => format!(
                "No UPnP router answered: forward UDP port {port} manually or enable Cloudflare Tunnel."
            ),
            Self::Refused(why) => {
                format!("Router refused UPnP mapping for UDP port {port} ({why}).")
            }
            Self::Unreachable(ip) => format!(
                "Router external address {ip} is not publicly routable (CGNAT / double NAT); use Cloudflare Tunnel."
            ),
        }
    }
}

/// Thread-safe shared [`UpnpStatus`].
#[derive(Clone, Debug, Default)]
pub struct UpnpState(Arc<Mutex<UpnpStatus>>);

impl UpnpState {
    pub fn new(status: UpnpStatus) -> Self {
        Self(Arc::new(Mutex::new(status)))
    }

    pub fn get(&self) -> UpnpStatus {
        self.0.lock().map_or(UpnpStatus::Off, |s| s.clone())
    }

    pub fn set(&self, status: UpnpStatus) {
        if let Ok(mut s) = self.0.lock() {
            *s = status;
        }
    }

    pub fn public_endpoint(&self) -> Option<SocketAddr> {
        self.get().public_endpoint()
    }
}

/// Returns `true` if `ip` is publicly routable on the internet (not RFC 1918, CGNAT, loopback, etc.).
pub fn reachable_from_internet(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    let cgnat = a == 100 && (b & 0xC0) == 64;
    !(ip.is_private()
        || cgnat
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || a >= 240)
}

pub fn ssdp_search_request(st: &str) -> String {
    format!(
        "M-SEARCH * HTTP/1.1\r\nHOST: {SSDP_ADDR}\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {st}\r\n\r\n"
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SsdpReply {
    pub location: String,
    pub st: String,
}

pub fn parse_ssdp_response(text: &str) -> Option<SsdpReply> {
    let mut lines = text.lines();
    let status = lines.next()?.trim();
    let mut parts = status.split_whitespace();
    if !parts.next()?.to_ascii_uppercase().starts_with("HTTP/") || parts.next()? != "200" {
        return None;
    }
    let (mut location, mut st) = (None, String::new());
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "location" => location = Some(v.trim().to_owned()),
            "st" => st = v.trim().to_owned(),
            _ => {}
        }
    }
    let location = location.filter(|l| l.to_ascii_lowercase().starts_with("http://"))?;
    Some(SsdpReply { location, st })
}

pub fn discover(timeout: Duration, stop: &dyn Fn() -> bool) -> Vec<String> {
    let bind = match crate::local_addresses().0 {
        Some(IpAddr::V4(ip)) => ip,
        _ => Ipv4Addr::UNSPECIFIED,
    };
    let sock = UdpSocket::bind((bind, 0)).or_else(|_| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)));
    let Ok(sock) = sock else { return Vec::new() };
    let _ = sock.set_multicast_ttl_v4(2);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
    for st in SEARCH_TARGETS {
        let _ = sock.send_to(ssdp_search_request(st).as_bytes(), SSDP_ADDR);
    }
    let mut deadline = Instant::now() + timeout;
    let mut found: Vec<SsdpReply> = Vec::new();
    let mut buf = [0u8; 2048];
    let mut resent = false;
    while Instant::now() < deadline && !stop() {
        if !resent && found.is_empty() && Instant::now() + timeout / 2 >= deadline {
            resent = true;
            for st in SEARCH_TARGETS {
                let _ = sock.send_to(ssdp_search_request(st).as_bytes(), SSDP_ADDR);
            }
        }
        let Ok((n, _)) = sock.recv_from(&mut buf) else { continue };
        let Some(r) = parse_ssdp_response(&String::from_utf8_lossy(&buf[..n])) else {
            continue;
        };
        if found.is_empty() {
            deadline = deadline.min(Instant::now() + MORE_ANSWERS);
        }
        if !found.iter().any(|f| f.location == r.location) {
            found.push(r);
        }
    }
    found.sort_by_key(|r| !r.st.contains("InternetGatewayDevice"));
    found.into_iter().map(|r| r.location).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Url {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let rest = s
            .get(..7)
            .filter(|p| p.eq_ignore_ascii_case("http://"))
            .map(|_| &s[7..])?;
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let (host, port) = if let Some(h) = authority.strip_prefix('[') {
            let (h, after) = h.split_once(']')?;
            (
                h.to_owned(),
                after
                    .strip_prefix(':')
                    .map_or(Some(80), |p| p.parse().ok())?,
            )
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h.to_owned(), p.parse().ok()?),
                None => (authority.to_owned(), 80),
            }
        };
        if host.is_empty() {
            return None;
        }
        Some(Self { host, port, path: path.to_owned() })
    }

    pub fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn origin(&self) -> String {
        format!("http://{}", self.authority())
    }

    fn socket_addr(&self) -> std::io::Result<SocketAddr> {
        (self.host.as_str(), self.port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("no address for {}", self.host),
                )
            })
    }
}

pub fn join_url(base: &str, reference: &str) -> String {
    let reference = reference.trim();
    if reference.to_ascii_lowercase().starts_with("http://") {
        return reference.to_owned();
    }
    let base = base.trim();
    match Url::parse(base) {
        Some(u) if reference.starts_with('/') => format!("{}{reference}", u.origin()),
        Some(u) => {
            let dir = u.path.rfind('/').map_or("/", |i| &u.path[..=i]);
            format!("{}{dir}{reference}", u.origin())
        }
        None => reference.to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

pub fn parse_http_response(raw: &[u8]) -> Option<HttpResponse> {
    let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..head_end]).ok()?;
    let body = &raw[head_end + 4..];
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next()?.split_whitespace().nth(1)?.parse().ok()?;
    let (mut length, mut chunked) = (None, false);
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "content-length" => length = v.trim().parse::<usize>().ok(),
            "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }
    let body = if chunked {
        dechunk(body)?
    } else if let Some(n) = length {
        body.get(..n)?.to_vec()
    } else {
        body.to_vec()
    };
    Some(HttpResponse { status, body: String::from_utf8_lossy(&body).into_owned() })
}

fn dechunk(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = data.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&data[..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(data.get(..size)?);
        data = data.get(size + 2..)?;
    }
}

fn http_complete(raw: &[u8]) -> bool {
    let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).to_ascii_lowercase();
    let body = &raw[head_end + 4..];
    if head.contains("transfer-encoding:") && head.contains("chunked") {
        return dechunk(body).is_some();
    }
    head.lines()
        .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
        .is_some_and(|n| body.len() >= n)
}

pub fn http_exchange(url: &Url, request: &[u8], timeout: Duration) -> std::io::Result<HttpResponse> {
    let addr = url.socket_addr()?;
    let mut s = TcpStream::connect_timeout(&addr, timeout)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    s.write_all(request)?;
    let deadline = Instant::now() + timeout;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if http_complete(&raw) || raw.len() > MAX_HTTP_RESPONSE {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
        if Instant::now() > deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the router answered too slowly",
            ));
        }
    }
    parse_http_response(&raw).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "not an HTTP answer")
    })
}

fn http_get(url: &str) -> std::io::Result<HttpResponse> {
    let u = Url::parse(url).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("not an http URL: {url}"))
    })?;
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nUser-Agent: gottwoapples-mp-server UPnP/1.1\r\n\r\n",
        u.path,
        u.authority()
    );
    http_exchange(&u, req.as_bytes(), HTTP_TIMEOUT)
}

pub fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let mut rest = xml;
    while let Some(i) = rest.find('<') {
        rest = &rest[i + 1..];
        let name_end = rest
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .unwrap_or(rest.len());
        let name = &rest[..name_end];
        let local = name.rsplit(':').next().unwrap_or(name);
        if local != tag || name.starts_with('/') {
            continue;
        }
        let open_end = rest.find('>')?;
        if rest[..open_end].ends_with('/') {
            return Some(String::new());
        }
        let content = &rest[open_end + 1..];
        let end = content.find("</")?;
        return Some(xml_unescape(content[..end].trim()));
    }
    None
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gateway {
    pub control_url: String,
    pub service_type: String,
}

pub fn parse_device_description(location: &str, xml: &str) -> Option<Gateway> {
    let base = xml_text(xml, "URLBase")
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| location.to_owned());
    let mut best: Option<(u8, Gateway)> = None;
    for block in xml.split("<service>").skip(1) {
        let block = block.split("</service>").next().unwrap_or(block);
        let (Some(st), Some(ctl)) = (xml_text(block, "serviceType"), xml_text(block, "controlURL"))
        else {
            continue;
        };
        let rank = if st.contains(":service:WANIPConnection:") {
            0
        } else if st.contains(":service:WANPPPConnection:") {
            1
        } else {
            continue;
        };
        if best.as_ref().is_none_or(|(r, _)| rank < *r) {
            best = Some((
                rank,
                Gateway { control_url: join_url(&base, &ctl), service_type: st },
            ));
        }
    }
    best.map(|(_, g)| g)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoapError {
    Io(String),
    Fault { code: Option<u16>, description: String },
}

impl fmt::Display for SoapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Fault { code: Some(718), .. } => {
                write!(f, "the port is already forwarded to another device")
            }
            Self::Fault { code: Some(c), description } if description.is_empty() => {
                write!(f, "router error {c}")
            }
            Self::Fault { code: Some(c), description } => {
                write!(f, "router error {c}: {description}")
            }
            Self::Fault { code: None, description } => write!(f, "{description}"),
        }
    }
}

impl SoapError {
    pub fn code(&self) -> Option<u16> {
        match self {
            Self::Fault { code, .. } => *code,
            Self::Io(_) => None,
        }
    }
}

pub fn soap_envelope(service: &str, action: &str, args: &[(&str, String)]) -> String {
    let mut body = String::new();
    for (k, v) in args {
        body.push_str(&format!("<{k}>{}</{k}>", xml_escape(v)));
    }
    format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{service}\">{body}</u:{action}></s:Body></s:Envelope>\r\n"
    )
}

pub fn soap_request(control: &Url, service: &str, action: &str, args: &[(&str, String)]) -> String {
    let body = soap_envelope(service, action, args);
    format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: text/xml; charset=\"utf-8\"\r\nSOAPAction: \"{service}#{action}\"\r\nContent-Length: {}\r\nConnection: close\r\nUser-Agent: gottwoapples-mp-server UPnP/1.1\r\n\r\n{body}",
        control.path,
        control.authority(),
        body.len()
    )
}

pub fn parse_soap_response(resp: &HttpResponse) -> Result<String, SoapError> {
    if (200..300).contains(&resp.status) && !resp.body.contains("Fault>") {
        return Ok(resp.body.clone());
    }
    let code = xml_text(&resp.body, "errorCode").and_then(|c| c.parse().ok());
    let description = xml_text(&resp.body, "errorDescription")
        .or_else(|| xml_text(&resp.body, "faultstring"))
        .unwrap_or_else(|| format!("HTTP {}", resp.status));
    Err(SoapError::Fault { code, description })
}

pub fn add_port_mapping_args(
    port: u16,
    client: Ipv4Addr,
    lease_secs: u32,
) -> Vec<(&'static str, String)> {
    vec![
        ("NewRemoteHost", String::new()),
        ("NewExternalPort", port.to_string()),
        ("NewProtocol", "UDP".into()),
        ("NewInternalPort", port.to_string()),
        ("NewInternalClient", client.to_string()),
        ("NewEnabled", "1".into()),
        ("NewPortMappingDescription", MAPPING_DESCRIPTION.into()),
        ("NewLeaseDuration", lease_secs.to_string()),
    ]
}

impl Gateway {
    pub fn from_location(location: &str) -> Result<Self, String> {
        let resp = http_get(location).map_err(|e| format!("could not read {location}: {e}"))?;
        if resp.status != 200 {
            return Err(format!("{location} answered HTTP {}", resp.status));
        }
        parse_device_description(location, &resp.body)
            .ok_or_else(|| format!("{location} has no port-forwarding service"))
    }

    fn url(&self) -> Result<Url, SoapError> {
        Url::parse(&self.control_url)
            .ok_or_else(|| SoapError::Io(format!("bad control URL {}", self.control_url)))
    }

    pub fn call(&self, action: &str, args: &[(&str, String)]) -> Result<String, SoapError> {
        let url = self.url()?;
        let req = soap_request(&url, &self.service_type, action, args);
        let resp = http_exchange(&url, req.as_bytes(), HTTP_TIMEOUT)
            .map_err(|e| SoapError::Io(format!("no answer from the router: {e}")))?;
        parse_soap_response(&resp)
    }

    pub fn local_ip(&self) -> Option<Ipv4Addr> {
        let addr = self.url().ok()?.socket_addr().ok()?;
        let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        s.connect(addr).ok()?;
        match s.local_addr().ok()?.ip() {
            IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
            _ => None,
        }
    }

    pub fn add_port_mapping(
        &self,
        port: u16,
        client: Ipv4Addr,
        lease_secs: u32,
    ) -> Result<u32, SoapError> {
        match self.call("AddPortMapping", &add_port_mapping_args(port, client, lease_secs)) {
            Err(e) if e.code() == Some(725) && lease_secs != 0 => self
                .call("AddPortMapping", &add_port_mapping_args(port, client, 0))
                .map(|_| 0),
            r => r.map(|_| lease_secs),
        }
    }

    pub fn delete_port_mapping(&self, port: u16) -> Result<(), SoapError> {
        let args = [
            ("NewRemoteHost", String::new()),
            ("NewExternalPort", port.to_string()),
            ("NewProtocol", "UDP".into()),
        ];
        self.call("DeletePortMapping", &args).map(|_| ())
    }

    pub fn external_ip(&self) -> Result<Ipv4Addr, SoapError> {
        let body = self.call("GetExternalIPAddress", &[])?;
        let text = xml_text(&body, "NewExternalIPAddress").unwrap_or_default();
        match text.parse::<Ipv4Addr>() {
            Ok(ip) if !ip.is_unspecified() => Ok(ip),
            _ if text.is_empty() || text == "0.0.0.0" => Err(SoapError::Fault {
                code: None,
                description: "the router is not connected to the internet".into(),
            }),
            _ => Err(SoapError::Fault {
                code: None,
                description: format!("the router gave an address that is not IPv4: {text}"),
            }),
        }
    }
}

#[derive(Clone, Debug)]
pub struct MapperOptions {
    pub gateway: Option<String>,
    pub discover_timeout: Duration,
    pub lease_secs: u32,
}

impl Default for MapperOptions {
    fn default() -> Self {
        Self { gateway: None, discover_timeout: DISCOVER_TIMEOUT, lease_secs: LEASE_SECS }
    }
}

pub struct PortMapper {
    state: UpnpState,
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl PortMapper {
    pub fn start(
        port: u16,
        opts: MapperOptions,
        state: UpnpState,
        report: impl Fn(String) + Send + 'static,
    ) -> Self {
        state.set(UpnpStatus::Mapping);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let thread = {
            let state = state.clone();
            std::thread::Builder::new()
                .name("g2a-mp-upnp".into())
                .spawn(move || map_port(port, &opts, &state, &report, &stop_rx))
                .ok()
        };
        if thread.is_none() {
            state.set(UpnpStatus::Refused("could not start the router thread".into()));
        }
        Self { state, stop: Some(stop_tx), thread }
    }

    pub fn status(&self) -> UpnpStatus {
        self.state.get()
    }

    pub fn state(&self) -> &UpnpState {
        &self.state
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for PortMapper {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn stopped(stop: &Receiver<()>) -> bool {
    matches!(stop.try_recv(), Err(TryRecvError::Disconnected) | Ok(()))
}

fn map_port(
    port: u16,
    opts: &MapperOptions,
    state: &UpnpState,
    report: &dyn Fn(String),
    stop: &Receiver<()>,
) {
    let finish = |status: UpnpStatus| {
        report(status.describe(port));
        state.set(status);
    };

    let mut gateway = None;
    let mut last_problem = None;
    let locations = match &opts.gateway {
        Some(g) => vec![g.clone()],
        None => discover(opts.discover_timeout, &|| stopped(stop)),
    };
    for loc in &locations {
        if stopped(stop) {
            return;
        }
        match Gateway::from_location(loc) {
            Ok(g) => {
                gateway = Some(g);
                break;
            }
            Err(e) => last_problem = Some(e),
        }
    }
    let Some(gw) = gateway else {
        if !stopped(stop) {
            report(UpnpStatus::NoRouter.describe(port));
            if let Some(p) = last_problem {
                report(format!("  ({p})"));
            }
        }
        state.set(UpnpStatus::NoRouter);
        return;
    };
    let Some(client) = gw.local_ip() else {
        finish(UpnpStatus::Refused(
            "this PC has no address on the router's network".into(),
        ));
        return;
    };
    if stopped(stop) {
        return;
    }

    let lease = match gw.add_port_mapping(port, client, opts.lease_secs) {
        Ok(l) => l,
        Err(e) => {
            finish(UpnpStatus::Refused(e.to_string()));
            return;
        }
    };
    let status = match gw.external_ip() {
        Ok(ip) if reachable_from_internet(ip) => UpnpStatus::Mapped(SocketAddrV4::new(ip, port)),
        Ok(ip) => UpnpStatus::Unreachable(ip),
        Err(e) => UpnpStatus::Refused(format!(
            "the port is open but the router did not say its internet address: {e}"
        )),
    };
    finish(status);

    let renew = if lease == 0 {
        Duration::MAX
    } else {
        Duration::from_secs(u64::from(lease) * 5 / 6).max(Duration::from_secs(1))
    };
    loop {
        match stop.recv_timeout(renew) {
            Err(RecvTimeoutError::Timeout) => {
                if let Err(e) = gw.add_port_mapping(port, client, lease) {
                    report(format!("Could not renew UDP port {port} via UPnP: {e}"));
                }
            }
            _ => break,
        }
    }
    match gw.delete_port_mapping(port) {
        Ok(()) => report(format!("Closed UDP port {port} on router via UPnP.")),
        Err(e) => report(format!("Could not close UDP port {port} on router ({e}).")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reachable_filters_private_and_cgnat() {
        assert!(!reachable_from_internet(Ipv4Addr::new(192, 168, 1, 1)));
        assert!(!reachable_from_internet(Ipv4Addr::new(10, 0, 0, 1)));
        assert!(!reachable_from_internet(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(reachable_from_internet(Ipv4Addr::new(198, 51, 100, 42)));
    }
}
