// SPDX-License-Identifier: GPL-3.0-or-later
//! Opening the co-op port on the router (UPnP): discovery answers, device descriptions and SOAP
//! calls read from canned router responses, then the whole open / renew / close round trip
//! against a fake router served over HTTP on localhost. Nothing here touches the real network.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gottwoapples_server::upnp::{
    Gateway, HttpResponse, MapperOptions, PortMapper, SoapError, SsdpReply, Url, UpnpState, UpnpStatus, add_port_mapping_args, join_url,
    parse_device_description, parse_http_response, parse_soap_response, parse_ssdp_response, reachable_from_internet, soap_envelope,
    soap_request, ssdp_search_request, xml_text,
};
use gottwoapples_server::{Config, Event, start};

/// A port from the range this machine set aside for tests (`HANGAR_PORT_BASE`), else any free one.
fn port(offset: u16) -> u16 {
    std::env::var("HANGAR_PORT_BASE").ok().and_then(|b| b.parse::<u16>().ok()).map_or(0, |b| b + offset)
}

const IGD_DESCRIPTION: &str = r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
<specVersion><major>1</major><minor>0</minor></specVersion>
<device>
<deviceType>urn:schemas-upnp-org:device:InternetGatewayDevice:1</deviceType>
<friendlyName>Home Router</friendlyName>
<serviceList><service>
<serviceType>urn:schemas-upnp-org:service:Layer3Forwarding:1</serviceType>
<serviceId>urn:upnp-org:serviceId:L3Forwarding1</serviceId>
<controlURL>/ctl/L3F</controlURL>
</service></serviceList>
<deviceList><device>
<deviceType>urn:schemas-upnp-org:device:WANDevice:1</deviceType>
<serviceList><service>
<serviceType>urn:schemas-upnp-org:service:WANCommonInterfaceConfig:1</serviceType>
<controlURL>/ctl/CmnIfCfg</controlURL>
</service></serviceList>
<deviceList><device>
<deviceType>urn:schemas-upnp-org:device:WANConnectionDevice:1</deviceType>
<serviceList>
<service>
<serviceType>urn:schemas-upnp-org:service:WANPPPConnection:1</serviceType>
<serviceId>urn:upnp-org:serviceId:WANPPPConn1</serviceId>
<controlURL>/ctl/PPPConn</controlURL>
</service>
<service>
<serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
<serviceId>urn:upnp-org:serviceId:WANIPConn1</serviceId>
<controlURL>/ctl/IPConn</controlURL>
<eventSubURL>/evt/IPConn</eventSubURL>
<SCPDURL>/WANIPCn.xml</SCPDURL>
</service>
</serviceList>
</device></deviceList>
</device></deviceList>
</device>
</root>"#;

#[test]
fn ssdp_answers_are_read_and_other_traffic_ignored() {
    let req = ssdp_search_request("urn:schemas-upnp-org:device:InternetGatewayDevice:1");
    assert!(req.starts_with("M-SEARCH * HTTP/1.1\r\n"), "{req}");
    assert!(req.contains("HOST: 239.255.255.250:1900\r\n") && req.contains("MAN: \"ssdp:discover\"\r\n"), "{req}");
    assert!(req.contains("ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n") && req.ends_with("\r\n\r\n"), "{req}");

    // As miniupnpd (most home routers) answers.
    let miniupnpd = "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=120\r\nST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\
        USN: uuid:3c4a5e7f-0000-0000-0000-000000000001::urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\nEXT:\r\n\
        SERVER: AsusWRT/3.0 UPnP/1.1 MiniUPnPd/2.3.4\r\nLOCATION: http://192.168.1.1:46193/rootDesc.xml\r\nOPT: \"http://schemas.upnp.org/upnp/1/0/\"; ns=01\r\n\r\n";
    assert_eq!(
        parse_ssdp_response(miniupnpd),
        Some(SsdpReply { location: "http://192.168.1.1:46193/rootDesc.xml".into(), st: "urn:schemas-upnp-org:device:InternetGatewayDevice:1".into() })
    );
    // Header names in any case, bare \n line ends.
    let lower = "HTTP/1.1 200 OK\nst: urn:schemas-upnp-org:service:WANIPConnection:1\nLocation:   http://10.0.0.138:5000/igd.xml  \n\n";
    assert_eq!(parse_ssdp_response(lower).map(|r| r.location), Some("http://10.0.0.138:5000/igd.xml".into()));
    // An announcement, an error, no location, a non-http location: not answers.
    assert_eq!(parse_ssdp_response("NOTIFY * HTTP/1.1\r\nLOCATION: http://192.168.1.1/x.xml\r\nNTS: ssdp:alive\r\n\r\n"), None);
    assert_eq!(parse_ssdp_response("HTTP/1.1 404 Not Found\r\nLOCATION: http://192.168.1.1/x.xml\r\n\r\n"), None);
    assert_eq!(parse_ssdp_response("HTTP/1.1 200 OK\r\nST: upnp:rootdevice\r\n\r\n"), None);
    assert_eq!(parse_ssdp_response("HTTP/1.1 200 OK\r\nLOCATION: https://192.168.1.1/x.xml\r\n\r\n"), None);
    assert_eq!(parse_ssdp_response(""), None);
}

#[test]
fn the_port_forwarding_service_is_found_in_the_device_description() {
    let g = parse_device_description("http://192.168.1.1:46193/rootDesc.xml", IGD_DESCRIPTION).expect("a WAN service");
    assert_eq!(g.service_type, "urn:schemas-upnp-org:service:WANIPConnection:1", "WANIPConnection is preferred");
    assert_eq!(g.control_url, "http://192.168.1.1:46193/ctl/IPConn");

    // Only PPP (DSL routers), a URLBase, a relative URL without the leading slash.
    let ppp = IGD_DESCRIPTION.replace("WANIPConnection", "WANSomethingElse").replace("<specVersion>", "<URLBase>http://192.168.0.1:80/</URLBase><specVersion>");
    let g = parse_device_description("http://192.168.0.1:1900/igd.xml", &ppp).unwrap();
    assert_eq!((g.service_type.as_str(), g.control_url.as_str()), ("urn:schemas-upnp-org:service:WANPPPConnection:1", "http://192.168.0.1:80/ctl/PPPConn"));
    assert_eq!(join_url("http://10.0.0.1:5000/desc/root.xml", "upnp/control/WANIPConn1"), "http://10.0.0.1:5000/desc/upnp/control/WANIPConn1");
    assert_eq!(join_url("http://10.0.0.1:5000/root.xml", "http://10.0.0.1:5001/ctl"), "http://10.0.0.1:5001/ctl");

    // A media server or a printer answers too: no port forwarding there.
    let printer = IGD_DESCRIPTION.replace(":service:WANIPConnection:", ":service:Printer:").replace(":service:WANPPPConnection:", ":service:Scanner:");
    assert_eq!(parse_device_description("http://192.168.1.50/d.xml", &printer), None);

    assert_eq!(Url::parse("http://192.168.1.1:46193/rootDesc.xml"), Some(Url { host: "192.168.1.1".into(), port: 46193, path: "/rootDesc.xml".into() }));
    assert_eq!(Url::parse("http://router.lan").map(|u| (u.port, u.path)), Some((80, "/".into())));
    assert_eq!(Url::parse("ftp://192.168.1.1/"), None);
}

#[test]
fn soap_requests_are_built_as_routers_expect() {
    let ctl = Url::parse("http://192.168.1.1:46193/ctl/IPConn").unwrap();
    let svc = "urn:schemas-upnp-org:service:WANIPConnection:1";
    let req = soap_request(&ctl, svc, "AddPortMapping", &add_port_mapping_args(7788, Ipv4Addr::new(192, 168, 1, 23), 3600));
    let (head, body) = req.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("POST /ctl/IPConn HTTP/1.1\r\n"), "{head}");
    assert!(head.contains("\r\nHost: 192.168.1.1:46193\r\n"), "{head}");
    assert!(head.contains("\r\nSOAPAction: \"urn:schemas-upnp-org:service:WANIPConnection:1#AddPortMapping\"\r\n"), "{head}");
    assert!(head.contains("\r\nContent-Type: text/xml; charset=\"utf-8\""), "{head}");
    assert!(head.contains(&format!("\r\nContent-Length: {}\r\n", body.len())), "{head}");
    assert!(body.contains("<u:AddPortMapping xmlns:u=\"urn:schemas-upnp-org:service:WANIPConnection:1\">"), "{body}");
    let args = "<NewRemoteHost></NewRemoteHost><NewExternalPort>7788</NewExternalPort><NewProtocol>UDP</NewProtocol>\
        <NewInternalPort>7788</NewInternalPort><NewInternalClient>192.168.1.23</NewInternalClient><NewEnabled>1</NewEnabled>\
        <NewPortMappingDescription>GotTwoApples co-op</NewPortMappingDescription><NewLeaseDuration>3600</NewLeaseDuration>";
    assert!(body.contains(args), "the arguments in the order the spec gives: {body}");
    assert!(body.contains("</u:AddPortMapping></s:Body></s:Envelope>"), "{body}");

    // Text is escaped; a call with no arguments is an empty element.
    let e = soap_envelope(svc, "X", &[("Desc", "Apple's <co-op> & more".into())]);
    assert!(e.contains("<Desc>Apple&apos;s &lt;co-op&gt; &amp; more</Desc>"), "{e}");
    assert_eq!(xml_text(&e, "Desc").as_deref(), Some("Apple's <co-op> & more"));
    assert!(soap_envelope(svc, "GetExternalIPAddress", &[]).contains("<u:GetExternalIPAddress xmlns:u=\"urn:schemas-upnp-org:service:WANIPConnection:1\"></u:GetExternalIPAddress>"));
}

#[test]
fn router_answers_and_refusals_are_read() {
    let ok = HttpResponse {
        status: 200,
        body: r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body><u:GetExternalIPAddressResponse xmlns:u="urn:schemas-upnp-org:service:WANIPConnection:1"><NewExternalIPAddress>81.2.69.142</NewExternalIPAddress></u:GetExternalIPAddressResponse></s:Body></s:Envelope>"#.into(),
    };
    let body = parse_soap_response(&ok).unwrap();
    assert_eq!(xml_text(&body, "NewExternalIPAddress").as_deref(), Some("81.2.69.142"));

    let conflict = HttpResponse {
        status: 500,
        body: r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body><s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail><UPnPError xmlns="urn:schemas-upnp-org:control-1-0"><errorCode>718</errorCode><errorDescription>ConflictInMappingEntry</errorDescription></UPnPError></detail></s:Fault></s:Body></s:Envelope>"#.into(),
    };
    let e = parse_soap_response(&conflict).unwrap_err();
    assert_eq!(e, SoapError::Fault { code: Some(718), description: "ConflictInMappingEntry".into() });
    assert_eq!(e.to_string(), "the port is already forwarded to another device");
    let e = parse_soap_response(&HttpResponse { status: 401, body: String::new() }).unwrap_err();
    assert_eq!((e.code(), e.to_string()), (None, "HTTP 401".to_owned()));

    // Whole HTTP answers, chunked (common on routers) or with a length.
    let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/xml\r\n\r\n5\r\n<a>12\r\n7\r\n34</a>x\r\n0\r\n\r\n";
    assert_eq!(parse_http_response(chunked), Some(HttpResponse { status: 200, body: "<a>1234</a>x".into() }));
    assert_eq!(parse_http_response(b"HTTP/1.0 500 Internal Server Error\r\nContent-Length: 3\r\n\r\nabcdef").map(|r| (r.status, r.body)), Some((500, "abc".into())));
    assert_eq!(parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n"), None, "headers not finished");
}

#[test]
fn private_and_carrier_grade_addresses_cannot_take_incoming_players() {
    for ip in ["10.20.30.40", "172.16.0.1", "172.31.255.255", "192.168.1.1", "100.64.0.1", "100.100.100.100", "100.127.255.254", "169.254.3.4", "127.0.0.1", "0.0.0.0"] {
        assert!(!reachable_from_internet(ip.parse().unwrap()), "{ip}");
    }
    for ip in ["81.2.69.142", "100.63.255.255", "100.128.0.1", "172.32.0.1", "8.8.8.8", "203.0.113.7"] {
        assert!(reachable_from_internet(ip.parse().unwrap()), "{ip}");
    }
    let cgnat = UpnpStatus::Unreachable("100.72.3.4".parse().unwrap()).describe(7788);
    assert!(cgnat.contains("100.72.3.4") && cgnat.contains("can't take incoming") && cgnat.contains("VPN") && cgnat.contains("someone else host"), "{cgnat}");
    assert_eq!(UpnpStatus::Unreachable("100.72.3.4".parse().unwrap()).public_endpoint(), None);
    let mapped = UpnpStatus::Mapped(SocketAddrV4::new(Ipv4Addr::new(81, 2, 69, 142), 7788));
    assert_eq!(mapped.describe(7788), "Friends join at 81.2.69.142:7788");
    assert_eq!(mapped.public_endpoint(), Some("81.2.69.142:7788".parse().unwrap()));
}

// ---------------------------------------------------------------------------------------------
// A fake router on localhost
// ---------------------------------------------------------------------------------------------

#[derive(Clone)]
struct Behaviour {
    external_ip: String,
    /// UPnP error code AddPortMapping answers with, if any.
    add_error: Option<u16>,
    /// Refuses leases (error 725) unless the lease is 0.
    permanent_only: bool,
}

impl Default for Behaviour {
    fn default() -> Self {
        Self { external_ip: "203.0.113.7".into(), add_error: None, permanent_only: false }
    }
}

struct FakeRouter {
    location: String,
    /// (SOAP action, request body) for each call, in order.
    calls: Arc<Mutex<Vec<(String, String)>>>,
    behaviour: Arc<Mutex<Behaviour>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeRouter {
    fn start(port: u16) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind the fake router");
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let behaviour = Arc::new(Mutex::new(Behaviour::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (calls, behaviour, stop) = (calls.clone(), behaviour.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((s, _)) => serve_one(s, &calls, &behaviour),
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            })
        };
        Self { location: format!("http://{addr}/rootDesc.xml"), calls, behaviour, stop, thread: Some(thread) }
    }

    fn actions(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(|(a, _)| a.clone()).collect()
    }

    fn set(&self, f: impl FnOnce(&mut Behaviour)) {
        f(&mut self.behaviour.lock().unwrap());
    }
}

impl Drop for FakeRouter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn read_request(s: &mut std::net::TcpStream) -> String {
    s.set_nonblocking(false).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let Ok(n) = s.read(&mut buf) else { break };
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&raw);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let len = head
                .lines()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                .unwrap_or(0);
            if body.len() >= len {
                break;
            }
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

fn fault(code: u16, desc: &str) -> (u16, String) {
    (
        500,
        format!(
            r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail><UPnPError xmlns="urn:schemas-upnp-org:control-1-0"><errorCode>{code}</errorCode><errorDescription>{desc}</errorDescription></UPnPError></detail></s:Fault></s:Body></s:Envelope>"#
        ),
    )
}

fn serve_one(mut s: std::net::TcpStream, calls: &Mutex<Vec<(String, String)>>, behaviour: &Mutex<Behaviour>) {
    let req = read_request(&mut s);
    let b = behaviour.lock().unwrap().clone();
    let (status, body, chunked) = if req.starts_with("GET /rootDesc.xml ") {
        (200, IGD_DESCRIPTION.to_owned(), true)
    } else if req.starts_with("POST /ctl/IPConn ") {
        let action = req
            .lines()
            .find_map(|l| l.strip_prefix("SOAPAction: "))
            .and_then(|a| a.trim().trim_matches('"').split_once('#'))
            .map(|(_, a)| a.to_owned())
            .unwrap_or_default();
        let body = req.split_once("\r\n\r\n").map(|(_, b)| b.to_owned()).unwrap_or_default();
        calls.lock().unwrap().push((action.clone(), body.clone()));
        let ok = |inner: String| (200, format!(r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><u:{action}Response xmlns:u="urn:schemas-upnp-org:service:WANIPConnection:1">{inner}</u:{action}Response></s:Body></s:Envelope>"#));
        let (st, b2) = match action.as_str() {
            "AddPortMapping" => match b.add_error {
                Some(c) => fault(c, "Refused"),
                None if b.permanent_only && !body.contains("<NewLeaseDuration>0</NewLeaseDuration>") => fault(725, "OnlyPermanentLeasesSupported"),
                None => ok(String::new()),
            },
            "DeletePortMapping" => ok(String::new()),
            "GetExternalIPAddress" => ok(format!("<NewExternalIPAddress>{}</NewExternalIPAddress>", b.external_ip)),
            _ => fault(401, "Invalid Action"),
        };
        (st, b2, false)
    } else {
        (404, String::new(), false)
    };
    let reason = if status == 200 { "OK" } else { "Error" };
    let resp = if chunked {
        let (a, c) = body.split_at(body.len() / 2);
        format!("HTTP/1.1 {status} {reason}\r\nContent-Type: text/xml\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{a}\r\n{:x}\r\n{c}\r\n0\r\n\r\n", a.len(), c.len())
    } else {
        format!("HTTP/1.1 {status} {reason}\r\nContent-Type: text/xml; charset=\"utf-8\"\r\nContent-Length: {}\r\n\r\n{body}", body.len())
    };
    let _ = s.write_all(resp.as_bytes());
}

/// Starts a mapper on `router` and waits until it is done trying; returns its lines too.
fn map_with(router: &FakeRouter, server_port: u16) -> (PortMapper, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let opts = MapperOptions { gateway: Some(router.location.clone()), ..MapperOptions::default() };
    let l = lines.clone();
    let m = PortMapper::start(server_port, opts, UpnpState::default(), move |s| l.lock().unwrap().push(s));
    let until = Instant::now() + Duration::from_secs(5);
    while m.status().is_pending() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    (m, lines)
}

#[test]
fn the_fake_router_opens_says_its_address_and_closes() {
    let router = FakeRouter::start(port(16));
    let gw = Gateway::from_location(&router.location).expect("read the description");
    assert!(gw.control_url.ends_with("/ctl/IPConn"), "{}", gw.control_url);
    assert_eq!(gw.local_ip(), Some(Ipv4Addr::LOCALHOST), "this PC as the router sees it");
    assert_eq!(gw.add_port_mapping(7788, Ipv4Addr::LOCALHOST, 3600), Ok(3600));
    assert_eq!(gw.external_ip(), Ok(Ipv4Addr::new(203, 0, 113, 7)));
    assert_eq!(gw.delete_port_mapping(7788), Ok(()));
    assert_eq!(router.actions(), ["AddPortMapping", "GetExternalIPAddress", "DeletePortMapping"]);
    let calls = router.calls.lock().unwrap().clone();
    assert!(calls[0].1.contains("<NewInternalClient>127.0.0.1</NewInternalClient>") && calls[0].1.contains("<NewProtocol>UDP</NewProtocol>"), "{}", calls[0].1);
    assert!(calls[2].1.contains("<NewExternalPort>7788</NewExternalPort><NewProtocol>UDP</NewProtocol>"), "{}", calls[2].1);

    // The router is not on the internet yet.
    router.set(|b| b.external_ip = "0.0.0.0".into());
    assert!(gw.external_ip().unwrap_err().to_string().contains("not connected"));

    // The whole lifetime, as the server runs it: open, report, close when stopped.
    router.set(|b| b.external_ip = "203.0.113.7".into());
    router.calls.lock().unwrap().clear();
    let (m, lines) = map_with(&router, 7788);
    assert_eq!(m.status(), UpnpStatus::Mapped(SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 7788)));
    assert_eq!(m.state().public_endpoint(), Some(SocketAddr::from(([203, 0, 113, 7], 7788))));
    assert_eq!(lines.lock().unwrap().clone(), ["Friends join at 203.0.113.7:7788"]);
    assert_eq!(router.actions(), ["AddPortMapping", "GetExternalIPAddress"]);
    let state = m.state().clone();
    m.stop();
    assert_eq!(router.actions(), ["AddPortMapping", "GetExternalIPAddress", "DeletePortMapping"], "closed on the way out");
    assert_eq!(lines.lock().unwrap().last().map(String::as_str), Some("Closed UDP port 7788 on your router."));
    assert!(matches!(state.get(), UpnpStatus::Mapped(_)), "the last status stays readable");
}

#[test]
fn refusals_carrier_grade_nat_and_permanent_only_routers() {
    let router = FakeRouter::start(port(17));

    // Someone else has the port.
    router.set(|b| b.add_error = Some(718));
    let (m, lines) = map_with(&router, 7788);
    assert_eq!(m.status(), UpnpStatus::Refused("the port is already forwarded to another device".into()));
    let said = lines.lock().unwrap().join("\n");
    assert!(said.contains("would not open UDP port 7788") && said.contains("already forwarded"), "{said}");
    drop(m);
    assert_eq!(router.actions(), ["AddPortMapping"], "nothing to close when nothing was opened");

    // Behind carrier-grade NAT: the router opens the port but its own address is not public.
    router.calls.lock().unwrap().clear();
    router.set(|b| {
        b.add_error = None;
        b.external_ip = "100.72.3.4".into();
    });
    let (m, lines) = map_with(&router, 7788);
    assert_eq!(m.status(), UpnpStatus::Unreachable(Ipv4Addr::new(100, 72, 3, 4)));
    assert_eq!(m.state().public_endpoint(), None);
    assert!(lines.lock().unwrap()[0].contains("can't take incoming"), "{:?}", lines.lock().unwrap());
    drop(m);
    assert_eq!(router.actions().last().map(String::as_str), Some("DeletePortMapping"));

    // A router that only takes permanent mappings gets one with no lease.
    router.calls.lock().unwrap().clear();
    router.set(|b| {
        b.external_ip = "81.2.69.142".into();
        b.permanent_only = true;
    });
    let (m, _) = map_with(&router, 7790);
    assert_eq!(m.status().public_endpoint(), Some("81.2.69.142:7790".parse().unwrap()));
    let calls = router.calls.lock().unwrap().clone();
    assert_eq!(calls.iter().filter(|(a, _)| a == "AddPortMapping").count(), 2);
    assert!(calls[1].1.contains("<NewLeaseDuration>0</NewLeaseDuration>"), "{}", calls[1].1);
}

#[test]
fn no_router_is_reported_quickly() {
    // A port nothing listens on.
    let free = TcpListener::bind(("127.0.0.1", port(18))).unwrap();
    let location = format!("http://{}/rootDesc.xml", free.local_addr().unwrap());
    drop(free);
    let lines = Arc::new(Mutex::new(Vec::new()));
    let l = lines.clone();
    let t0 = Instant::now();
    let m = PortMapper::start(7788, MapperOptions { gateway: Some(location), ..MapperOptions::default() }, UpnpState::default(), move |s| l.lock().unwrap().push(s));
    while m.status().is_pending() && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(m.status(), UpnpStatus::NoRouter);
    assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
    assert!(lines.lock().unwrap()[0].contains("forward UDP port 7788"), "{:?}", lines.lock().unwrap());
}

#[test]
fn a_server_with_upnp_off_says_so_in_status() {
    let host = start(Config { name: "No UPnP".into(), port: port(19), tunnel: false, upnp: false, ..Config::default() }).expect("start the server");
    assert!(matches!(host.events().recv_timeout(Duration::from_secs(2)), Ok(Event::Ready { .. })));
    assert_eq!(host.upnp(), UpnpStatus::Off);
    assert_eq!(host.public_endpoint(), None);
    assert!(host.join_hint().contains("upnp = false"), "{}", host.join_hint());
    host.command("status");
    let until = Instant::now() + Duration::from_secs(3);
    let mut internet = None;
    while internet.is_none() && Instant::now() < until {
        if let Ok(Event::Line(l)) = host.events().recv_timeout(Duration::from_millis(100)) {
            internet = l.strip_prefix("Internet: ").map(str::to_owned);
        }
    }
    let internet = internet.expect("status says where friends join");
    assert!(internet.contains("off") && internet.contains(&format!("UDP port {}", host.port())), "{internet}");
    host.command("help");
    let until = Instant::now() + Duration::from_secs(3);
    let mut help = Vec::new();
    while Instant::now() < until && !help.iter().any(|l: &String| l.contains("upnp = false")) {
        if let Ok(Event::Line(l)) = host.events().recv_timeout(Duration::from_millis(100)) {
            help.push(l);
        }
    }
    assert!(help.iter().any(|l| l.contains("router")) && help.iter().any(|l| l.contains("upnp = false")), "{help:?}");
    host.stop().unwrap();
}
