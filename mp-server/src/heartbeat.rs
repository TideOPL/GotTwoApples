// SPDX-License-Identifier: GPL-3.0-or-later
//! Public server-list heartbeats for the standalone dedicated server.
//!
//! Sends `POST /v1/heartbeat` to a `gottwoapples-master` list service every 30 s (sooner when
//! the player count changes, never closer than 11 s) and `DELETE /v1/heartbeat/{id}` on a clean
//! stop. Speaks plain HTTP only (`http://host[:port]`): it is meant to reach the list service
//! over a private network such as the Docker network the deploy files set up, so it needs no TLS
//! stack. Uses only `std`.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::server::ServerInfo;

/// Regular heartbeat interval (the list service expires entries after 90 s).
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
/// Minimum gap between two heartbeats (the list service rejects anything under 10 s).
pub const MIN_HEARTBEAT_GAP: Duration = Duration::from_secs(11);
/// Longest `name` / `host_name` the list service accepts, in characters.
pub const MAX_LIST_TEXT_CHARS: usize = 32;
/// Shown as `host_name` while nobody is connected.
pub const EMPTY_HOST_NAME: &str = "Dedicated server";

const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: usize = 16 * 1024;

/// Parsed `http://host[:port]` list-service base URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MasterUrl {
    pub host: String,
    pub port: u16,
}

impl MasterUrl {
    fn host_header(&self) -> String {
        if self.port == 80 { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }
}

/// Parses a plain-HTTP list-service URL such as `http://master:8080`.
pub fn parse_master_url(raw: &str) -> Result<MasterUrl, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.starts_with("https://") {
        return Err("the dedicated server can only reach the server list over plain http:// \
                    (use the list service's internal address, e.g. http://master:8080)"
            .into());
    }
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return Err("master_url must start with http://".into());
    };
    if rest.is_empty() || rest.contains(['/', '?', '#', '@', ' ']) {
        return Err("master_url must be http://host or http://host:port".into());
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') || h.ends_with(']') => {
            let port = p.parse::<u16>().map_err(|_| format!("invalid master_url port: {p}"))?;
            (h, port)
        }
        _ => (rest, 80),
    };
    if host.is_empty() || port == 0 {
        return Err("master_url is missing a host or port".into());
    }
    Ok(MasterUrl { host: host.trim_start_matches('[').trim_end_matches(']').to_owned(), port })
}

/// Validates the `ip:port` players should connect to.
pub fn parse_public_address(raw: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = raw.trim().parse().map_err(|_| {
        format!("public_address must be this machine's public ip:port (e.g. 203.0.113.7:27460), not {raw:?}")
    })?;
    if addr.ip().is_unspecified() || addr.port() == 0 {
        return Err("public_address needs a real IP and a non-zero port".into());
    }
    Ok(addr)
}

/// What the heartbeat advertises as the join address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListingAddress {
    /// Direct UDP `ip:port`.
    Direct(SocketAddr),
    /// Cloudflare Tunnel: the live `https://….trycloudflare.com` URL from [`ServerInfo`].
    Tunnel,
}

/// Settings for [`Heartbeat::spawn`].
#[derive(Clone, Debug)]
pub struct HeartbeatConfig {
    pub master: MasterUrl,
    pub address: ListingAddress,
}

/// Pure scheduling state: when the next heartbeat is due.
#[derive(Clone, Debug, Default)]
pub struct Schedule {
    last_attempt: Option<Instant>,
    last_players: Option<u8>,
}

impl Schedule {
    pub fn due(&self, now: Instant, players: u8) -> bool {
        let Some(last) = self.last_attempt else { return true };
        let elapsed = now.saturating_duration_since(last);
        elapsed >= HEARTBEAT_INTERVAL
            || (self.last_players != Some(players) && elapsed >= MIN_HEARTBEAT_GAP)
    }

    /// Records an attempt. A failed attempt forgets the player count so it retries after the
    /// minimum gap instead of waiting a full interval.
    pub fn record(&mut self, now: Instant, players: u8, ok: bool) {
        self.last_attempt = Some(now);
        self.last_players = if ok { Some(players) } else { None };
    }
}

/// Cuts `s` to at most `max` characters after dropping control characters.
pub fn list_text(s: &str, max: usize) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    clean.trim().chars().take(max).collect::<String>().trim_end().to_owned()
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Builds the `POST /v1/heartbeat` JSON body, or `None` while a tunnel URL is not ready yet.
pub fn heartbeat_body(
    server_id: &str,
    secret: &str,
    info: &ServerInfo,
    address: &ListingAddress,
) -> Option<String> {
    let (address, uses_tunnel) = match address {
        ListingAddress::Direct(a) => (a.to_string(), false),
        ListingAddress::Tunnel => (info.tunnel_url.clone()?, true),
    };
    let mut name = list_text(&info.name, MAX_LIST_TEXT_CHARS);
    if name.is_empty() {
        name = "GotTwoApples MP Server".into();
    }
    let mut host_name = list_text(&info.host_name, MAX_LIST_TEXT_CHARS);
    if host_name.is_empty() {
        host_name = EMPTY_HOST_NAME.into();
    }
    let max_players = info.max_players.max(1);
    let players = info.players.min(max_players);
    Some(format!(
        "{{\"server_id\":{},\"secret\":{},\"name\":{},\"host_name\":{},\"players\":{},\
         \"max_players\":{},\"mp_version\":{},\"proto_version\":{},\"address\":{},\
         \"uses_tunnel\":{}}}",
        json_string(server_id),
        json_string(secret),
        json_string(&name),
        json_string(&host_name),
        players,
        max_players,
        json_string(&info.mp_version),
        info.proto_version,
        json_string(&address),
        uses_tunnel,
    ))
}

/// `count` × 16 random hex characters (std `RandomState` keys are seeded from the OS).
pub fn random_hex(count: usize) -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    (0..count)
        .map(|i| {
            let mut h = RandomState::new().build_hasher();
            h.write_usize(i);
            h.write_u128(nanos);
            h.write_u32(std::process::id());
            format!("{:016x}", h.finish())
        })
        .collect()
}

/// Splits a raw HTTP/1.x response into `(status, body)`.
pub fn parse_http_response(raw: &[u8]) -> Result<(u16, String), String> {
    let text = String::from_utf8_lossy(raw);
    let status_line = text.lines().next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    let status = parts.next().and_then(|s| s.parse::<u16>().ok());
    let (true, Some(status)) = (proto.starts_with("HTTP/1."), status) else {
        return Err("the server list sent an invalid HTTP response".into());
    };
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b.trim().to_owned()).unwrap_or_default();
    Ok((status, body))
}

fn http_request(
    master: &MasterUrl,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
) -> Result<(u16, String), String> {
    let addrs: Vec<SocketAddr> = (master.host.as_str(), master.port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {}: {e}", master.host))?
        .collect();
    let mut last_err = format!("no address for {}", master.host);
    let mut stream = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, HTTP_TIMEOUT) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last_err = format!("cannot connect to {addr}: {e}"),
        }
    }
    let mut stream = stream.ok_or(last_err)?;
    let _ = stream.set_read_timeout(Some(HTTP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HTTP_TIMEOUT));

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: gottwoapples-mp-server/{}\r\n\
         Connection: close\r\n",
        master.host_header(),
        gottwoapples_mp_proto::MP_VERSION
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    match body {
        Some(b) => req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}",
            b.len()
        )),
        None => req.push_str("Content-Length: 0\r\n\r\n"),
    }
    stream.write_all(req.as_bytes()).map_err(|e| format!("send failed: {e}"))?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > MAX_RESPONSE_BYTES {
                    return Err("the server list sent an oversized response".into());
                }
            }
            Err(e) if raw.is_empty() => return Err(format!("no response: {e}")),
            Err(_) => break,
        }
    }
    parse_http_response(&raw)
}

fn short(body: &str) -> String {
    body.chars().take(200).collect()
}

/// Background heartbeat sender. Dropping it (or [`Heartbeat::stop`]) delists the server.
pub struct Heartbeat {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Heartbeat {
    /// Starts sending heartbeats on a background thread. `info` reads the live server info;
    /// `log` receives one line per state change (never the secret).
    pub fn spawn(
        cfg: HeartbeatConfig,
        info: impl Fn() -> ServerInfo + Send + 'static,
        log: impl Fn(&str) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("mp-list-heartbeat".into())
            .spawn(move || run(cfg, info, log, &stop_flag))
            .ok();
        Self { stop, thread }
    }

    /// Stops heartbeats and removes the server from the list (best effort, ≤5 s).
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run(
    cfg: HeartbeatConfig,
    info: impl Fn() -> ServerInfo,
    log: impl Fn(&str),
    stop: &AtomicBool,
) {
    let server_id = random_hex(2);
    let secret = random_hex(2);
    let mut schedule = Schedule::default();
    let mut listed = false;
    let mut last_error = String::new();
    let mut waiting_for_tunnel_logged = false;

    while !stop.load(Ordering::SeqCst) {
        let snapshot = info();
        let now = Instant::now();
        if schedule.due(now, snapshot.players) {
            match heartbeat_body(&server_id, &secret, &snapshot, &cfg.address) {
                None => {
                    if !waiting_for_tunnel_logged {
                        log("Server list: waiting for the Cloudflare Tunnel URL before listing");
                        waiting_for_tunnel_logged = true;
                    }
                }
                Some(body) => {
                    let result = http_request(&cfg.master, "POST", "/v1/heartbeat", &[], Some(&body))
                        .and_then(|(status, resp)| match status {
                            200 | 201 => Ok(()),
                            429 => Err("rate limited by the server list".into()),
                            _ => Err(format!("HTTP {status}: {}", short(&resp))),
                        });
                    let ok = result.is_ok();
                    schedule.record(now, snapshot.players, ok);
                    match result {
                        Ok(()) => {
                            if !listed {
                                log("Server list: listed in the public server browser");
                            }
                            listed = true;
                            last_error.clear();
                        }
                        Err(e) => {
                            if e != last_error {
                                log(&format!("Server list: heartbeat failed: {e}"));
                                last_error = e;
                            }
                        }
                    }
                }
            }
        }
        for _ in 0..5 {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    if listed {
        let path = format!("/v1/heartbeat/{server_id}");
        match http_request(&cfg.master, "DELETE", &path, &[("X-Server-Secret", &secret)], None) {
            Ok((204 | 200 | 404, _)) => log("Server list: removed from the public server browser"),
            Ok((status, body)) => log(&format!("Server list: delist failed: HTTP {status}: {}", short(&body))),
            Err(e) => log(&format!("Server list: delist failed: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn info(players: u8) -> ServerInfo {
        ServerInfo {
            name: "Tide's \"24/7\" server with a very long name indeed".into(),
            host_name: String::new(),
            players,
            max_players: 16,
            mp_version: "1.0.1".into(),
            proto_version: 3,
            public: true,
            uses_tunnel: false,
            port: 27460,
            ws_port: None,
            tunnel_url: None,
        }
    }

    #[test]
    fn master_url_parsing() {
        assert_eq!(
            parse_master_url("http://master:8080/").unwrap(),
            MasterUrl { host: "master".into(), port: 8080 }
        );
        assert_eq!(parse_master_url("http://10.0.0.5").unwrap().port, 80);
        assert_eq!(parse_master_url("http://[::1]:9000").unwrap().host, "::1");
        assert!(parse_master_url("https://servers.example.com").is_err());
        assert!(parse_master_url("master:8080").is_err());
        assert!(parse_master_url("http://master:8080/v1").is_err());
        assert!(parse_master_url("http://user@master").is_err());
    }

    #[test]
    fn public_address_must_be_a_real_ip_port() {
        assert!(parse_public_address("203.0.113.7:27460").is_ok());
        assert!(parse_public_address("[2001:db8::1]:27460").is_ok());
        assert!(parse_public_address("0.0.0.0:27460").is_err());
        assert!(parse_public_address("203.0.113.7:0").is_err());
        assert!(parse_public_address("play.example.com:27460").is_err());
    }

    #[test]
    fn body_is_valid_for_the_list_service() {
        let addr = ListingAddress::Direct("203.0.113.7:27460".parse().unwrap());
        let body = heartbeat_body("ab", "secret-123", &info(3), &addr).unwrap();
        assert!(body.contains("\"name\":\"Tide's \\\"24/7\\\" server with a very\""), "{body}");
        assert!(body.contains(&format!("\"host_name\":\"{EMPTY_HOST_NAME}\"")));
        assert!(body.contains("\"players\":3,\"max_players\":16"));
        assert!(body.contains("\"address\":\"203.0.113.7:27460\",\"uses_tunnel\":false"));
        assert!(body.contains("\"proto_version\":3"));

        let mut tunneled = info(0);
        assert_eq!(heartbeat_body("ab", "s", &tunneled, &ListingAddress::Tunnel), None);
        tunneled.tunnel_url = Some("https://a-b.trycloudflare.com".into());
        let body = heartbeat_body("ab", "s", &tunneled, &ListingAddress::Tunnel).unwrap();
        assert!(body.contains("\"address\":\"https://a-b.trycloudflare.com\",\"uses_tunnel\":true"));
    }

    #[test]
    fn schedule_interval_min_gap_and_retry() {
        let t0 = Instant::now();
        let mut s = Schedule::default();
        assert!(s.due(t0, 0));
        s.record(t0, 0, true);
        assert!(!s.due(t0 + Duration::from_secs(5), 1), "player change still waits the min gap");
        assert!(s.due(t0 + MIN_HEARTBEAT_GAP, 1), "player change goes out after the gap");
        assert!(!s.due(t0 + Duration::from_secs(20), 0), "no change waits the full interval");
        assert!(s.due(t0 + HEARTBEAT_INTERVAL, 0));
        s.record(t0, 0, false);
        assert!(s.due(t0 + MIN_HEARTBEAT_GAP, 0), "failures retry after the min gap");
    }

    #[test]
    fn random_ids_differ_and_have_the_right_length() {
        let a = random_hex(2);
        let b = random_hex(2);
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn response_parsing() {
        let (status, body) =
            parse_http_response(b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        assert_eq!((status, body.as_str()), (201, "{}"));
        assert!(parse_http_response(b"garbage").is_err());
        assert!(parse_http_response(b"").is_err());
    }

    /// Fake list service: answers every request with `status` and reports each request line + body.
    fn fake_master(status: &'static str) -> (MasterUrl, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = vec![0u8; 8192];
                let mut got = Vec::new();
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                // Read headers, then the body by Content-Length.
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if body.len() >= len {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&got).to_string();
                let _ = tx.send(text);
                let _ = stream.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
                );
            }
        });
        (MasterUrl { host: "127.0.0.1".into(), port }, rx)
    }

    #[test]
    fn heartbeat_lists_then_delists_on_stop() {
        let (master, rx) = fake_master("201 Created");
        let cfg = HeartbeatConfig {
            master,
            address: ListingAddress::Direct("203.0.113.7:27460".parse().unwrap()),
        };
        let (log_tx, log_rx) = mpsc::channel::<String>();
        let hb = Heartbeat::spawn(cfg, || info(2), move |l| {
            let _ = log_tx.send(l.to_owned());
        });

        let post = rx.recv_timeout(Duration::from_secs(5)).expect("heartbeat POST");
        assert!(post.starts_with("POST /v1/heartbeat HTTP/1.1\r\n"), "{post}");
        assert!(post.contains("\"players\":2"));
        let secret = post
            .split("\"secret\":\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap()
            .to_owned();
        let id = post.split("\"server_id\":\"").nth(1).and_then(|s| s.split('"').next()).unwrap().to_owned();
        assert_eq!(log_rx.recv_timeout(Duration::from_secs(5)).unwrap(), "Server list: listed in the public server browser");

        hb.stop();
        let delete = rx.recv_timeout(Duration::from_secs(5)).expect("DELETE on stop");
        assert!(delete.starts_with(&format!("DELETE /v1/heartbeat/{id} HTTP/1.1\r\n")), "{delete}");
        assert!(delete.contains(&format!("X-Server-Secret: {secret}\r\n")));
        let logs: Vec<String> = log_rx.try_iter().collect();
        assert!(logs.iter().all(|l| !l.contains(&secret)), "secret must never be logged");
    }

    #[test]
    fn rejected_heartbeat_is_logged_once_and_never_delists() {
        let (master, rx) = fake_master("400 Bad Request");
        let cfg = HeartbeatConfig {
            master,
            address: ListingAddress::Direct("203.0.113.7:27460".parse().unwrap()),
        };
        let (log_tx, log_rx) = mpsc::channel::<String>();
        let hb = Heartbeat::spawn(cfg, || info(1), move |l| {
            let _ = log_tx.send(l.to_owned());
        });
        rx.recv_timeout(Duration::from_secs(5)).expect("heartbeat POST");
        let line = log_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(line.starts_with("Server list: heartbeat failed: HTTP 400"), "{line}");
        hb.stop();
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_err(), "never listed, so no DELETE");
    }
}
