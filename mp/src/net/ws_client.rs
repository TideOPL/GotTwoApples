// SPDX-License-Identifier: GPL-3.0-or-later
//! Non-blocking WinHTTP WebSocket (`wss://` / `ws://`) client transport for joining GotTwoApples
//! MP v3 servers hosted behind a Cloudflare Tunnel (`https://<random>.trycloudflare.com` or custom
//! domain) or a local loopback WebSocket bridge, plus Win32 clipboard copy helper.
//!
//! Uses Windows' built-in `winhttp.dll` (TLS 1.2/1.3 via Schannel + RFC 6455 WebSockets) so zero
//! external TLS or HTTP crates are needed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Instant;

use gottwoapples_mp_proto::{HEADER_SIZE, MAX_PACKET_SIZE};

/// Minimum bytes accepted in a binary WS frame (5 bytes suffices for `peek_version` on legacy v2).
const MIN_WS_WIRE_BYTES: usize = 5;
/// Bounded outbound frame queue depth; excess packets drop cleanly like UDP.
const CLIENT_TX_QUEUE: usize = 128;
/// Bounded inbound WS event queue depth fed to `mp-net`.
const CLIENT_RX_QUEUE: usize = 512;

/// Parsed WebSocket / Cloudflare Tunnel destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedWsUrl {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub display: String,
}

/// Parses a Cloudflare Tunnel or WebSocket URL (`https://...`, `wss://...`, `http://...`,
/// `ws://...`, or a bare `*.trycloudflare.com` hostname). Returns `None` if the string looks like
/// a direct UDP `ip:port` / hostname instead.
pub fn parse_ws_url(input: &str) -> Option<ParsedWsUrl> {
    let s = input.trim();
    if s.is_empty() || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }

    let lower = s.to_ascii_lowercase();
    let (secure, rest) = if let Some(r) = s
        .strip_prefix("https://")
        .or_else(|| lower.starts_with("https://").then(|| &s["https://".len()..]))
    {
        (true, r)
    } else if let Some(r) = s
        .strip_prefix("wss://")
        .or_else(|| lower.starts_with("wss://").then(|| &s["wss://".len()..]))
    {
        (true, r)
    } else if let Some(r) = s
        .strip_prefix("http://")
        .or_else(|| lower.starts_with("http://").then(|| &s["http://".len()..]))
    {
        (false, r)
    } else if let Some(r) = s
        .strip_prefix("ws://")
        .or_else(|| lower.starts_with("ws://").then(|| &s["ws://".len()..]))
    {
        (false, r)
    } else if lower.ends_with(".trycloudflare.com") || lower.contains(".trycloudflare.com/") {
        (true, s)
    } else {
        return None;
    };

    let (authority, path_raw) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }

    let default_port = if secure { 443 } else { 80 };
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let end = after_bracket.find(']')?;
        let h = &after_bracket[..end];
        let rem = &after_bracket[end + 1..];
        let p = if let Some(ps) = rem.strip_prefix(':') {
            ps.parse::<u16>().ok()?
        } else if rem.is_empty() {
            default_port
        } else {
            return None;
        };
        (h.to_owned(), p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        if h.is_empty() {
            return None;
        }
        let p = ps.parse::<u16>().ok()?;
        (h.to_owned(), p)
    } else {
        (authority.to_owned(), default_port)
    };

    if host.is_empty() || host.contains('@') {
        return None;
    }

    let path = if path_raw.is_empty() {
        "/".to_owned()
    } else {
        path_raw.to_owned()
    };

    let scheme = if secure { "https" } else { "http" };
    let display = if port == default_port && path == "/" {
        format!("{scheme}://{host}")
    } else if port == default_port {
        format!("{scheme}://{host}{path}")
    } else if path == "/" {
        format!("{scheme}://{host}:{port}")
    } else {
        format!("{scheme}://{host}:{port}{path}")
    };

    Some(ParsedWsUrl {
        secure,
        host,
        port,
        path,
        display,
    })
}

/// How long [`WsClient::shutdown`] waits for the WinHTTP worker before detaching it.
const WORKER_JOIN_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Event delivered from the WinHTTP WebSocket worker thread to the `mp-net` loop.
#[derive(Debug)]
pub enum WsEvent {
    /// WebSocket upgrade (HTTP 101) succeeded; datagrams can now flow.
    Connected,
    /// One complete binary WebSocket frame (a single `G2MP` datagram).
    Datagram { received_at: Instant, bytes: Vec<u8> },
    /// Transport error or remote close with a plain-text reason.
    Closed(String),
}

/// Active background WebSocket tunnel connection owned by `mp-net`.
pub struct WsClient {
    tx: SyncSender<Vec<u8>>,
    stop: Arc<AtomicBool>,
    ws_handle: Arc<AtomicUsize>,
    worker: Option<JoinHandle<()>>,
}

impl WsClient {
    /// Starts connecting to `target` on a background WinHTTP worker thread and returns the client
    /// handle plus the bounded inbound [`WsEvent`] receiver.
    pub fn connect(
        target: ParsedWsUrl,
        connect_timeout_ms: u32,
        on_wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<(Self, Receiver<WsEvent>), String> {
        let (tx_send, tx_recv) = sync_channel::<Vec<u8>>(CLIENT_TX_QUEUE);
        let (rx_send, rx_recv) = sync_channel::<WsEvent>(CLIENT_RX_QUEUE);
        let stop = Arc::new(AtomicBool::new(false));
        let ws_handle = Arc::new(AtomicUsize::new(0));

        #[cfg(windows)]
        let worker = {
            let stop_bg = stop.clone();
            let ws_slot = ws_handle.clone();
            std::thread::Builder::new()
                .name("mp-ws-rx".into())
                .spawn(move || {
                    winhttp_worker(
                        target,
                        connect_timeout_ms,
                        tx_recv,
                        rx_send,
                        stop_bg,
                        ws_slot,
                        &on_wake,
                    );
                })
                .map_err(|e| format!("WebSocket thread failed: {e}"))?
        };

        #[cfg(not(windows))]
        {
            let _ = (target, connect_timeout_ms, tx_recv, rx_send, on_wake);
            return Err("Cloudflare Tunnel WebSocket client requires Windows".to_owned());
        }

        Ok((
            Self {
                tx: tx_send,
                stop,
                ws_handle,
                worker: Some(worker),
            },
            rx_recv,
        ))
    }

    /// Non-blocking packet send; returns `true` if queued for transmission.
    pub fn try_send(&self, bytes: &[u8]) -> bool {
        if self.stop.load(Ordering::Relaxed) {
            return false;
        }
        self.tx.try_send(bytes.to_vec()).is_ok()
    }

    /// Requests immediate shutdown without blocking (safe under loader lock).
    pub fn signal_stop(&self) {
        self.stop.store(true, Ordering::Release);
        #[cfg(windows)]
        {
            let raw = self.ws_handle.load(Ordering::Acquire);
            if raw != 0 {
                // SAFETY: `WinHttpWebSocketShutdown` aborts any blocked `WinHttpWebSocketReceive`
                // while leaving `WinHttpCloseHandle` exclusively to the worker thread once TX exits.
                unsafe {
                    windows_sys::Win32::Networking::WinHttp::WinHttpWebSocketShutdown(
                        raw as *mut std::ffi::c_void,
                        windows_sys::Win32::Networking::WinHttp::WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS
                            as u16,
                        std::ptr::null(),
                        0,
                    );
                }
            }
        }
    }

    /// Signals stop and joins the WinHTTP worker thread when `join == true`.
    ///
    /// The join is bounded by [`WORKER_JOIN_WAIT`]: before the upgrade the worker can sit in a
    /// blocking WinHTTP call (DNS, TCP connect, waiting for the reply) that `signal_stop` cannot
    /// abort. Such a worker is detached and exits on its own when WinHTTP gives up, so `mp-net`
    /// (and the menu waiting on it) never hangs on an address that does not answer.
    pub fn shutdown(mut self, join: bool) {
        self.signal_stop();
        if join && let Some(h) = self.worker.take() {
            let deadline = std::time::Instant::now() + WORKER_JOIN_WAIT;
            while !h.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }
}

impl Drop for WsClient {
    fn drop(&mut self) {
        self.signal_stop();
    }
}

#[cfg(windows)]
fn wide_nul(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

#[cfg(windows)]
fn winhttp_worker(
    target: ParsedWsUrl,
    connect_timeout_ms: u32,
    tx_recv: Receiver<Vec<u8>>,
    rx_send: SyncSender<WsEvent>,
    stop: Arc<AtomicBool>,
    ws_slot: Arc<AtomicUsize>,
    on_wake: &(dyn Fn() + Send + Sync),
) {
    use std::ffi::c_void;
    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
        WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE,
        WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE, WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE,
        WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetOption, WinHttpSetTimeouts, WinHttpWebSocketCompleteUpgrade,
        WinHttpWebSocketReceive, WinHttpWebSocketSend, WinHttpWebSocketShutdown,
    };

    let emit = |ev: WsEvent| {
        let _ = rx_send.try_send(ev);
        on_wake();
    };

    let ua = wide_nul(concat!("GotTwoApplesMP/", env!("CARGO_PKG_VERSION")));
    let host_w = wide_nul(&target.host);
    let method_w = wide_nul("GET");
    let path_w = wide_nul(&target.path);
    let timeout_i32 = connect_timeout_ms.clamp(500, 30_000) as i32;

    let access_type = if is_loopback_host(&target.host) {
        WINHTTP_ACCESS_TYPE_NO_PROXY
    } else {
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
    };

    unsafe {
        let h_session = WinHttpOpen(
            ua.as_ptr(),
            access_type,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        if h_session.is_null() {
            let e = std::io::Error::last_os_error();
            emit(WsEvent::Closed(format!("Tunnel connection failed: {e}")));
            return;
        }

        // Connect/send timeouts, infinite receive timeout once upgraded to WebSocket.
        let _ = WinHttpSetTimeouts(h_session, timeout_i32, timeout_i32, timeout_i32, 0);

        let h_connect = WinHttpConnect(h_session, host_w.as_ptr(), target.port, 0);
        if h_connect.is_null() {
            let e = std::io::Error::last_os_error();
            emit(WsEvent::Closed(format!(
                "Could not connect to {}: {e}",
                target.display
            )));
            WinHttpCloseHandle(h_session);
            return;
        }

        let flags = if target.secure { WINHTTP_FLAG_SECURE } else { 0 };
        let h_req = WinHttpOpenRequest(
            h_connect,
            method_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        );
        if h_req.is_null() {
            let e = std::io::Error::last_os_error();
            emit(WsEvent::Closed(format!("Tunnel request failed: {e}")));
            WinHttpCloseHandle(h_connect);
            WinHttpCloseHandle(h_session);
            return;
        }

        if WinHttpSetOption(
            h_req,
            WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
            std::ptr::null(),
            0,
        ) == 0
        {
            let e = std::io::Error::last_os_error();
            emit(WsEvent::Closed(format!(
                "WebSocket upgrade setup failed: {e}"
            )));
            WinHttpCloseHandle(h_req);
            WinHttpCloseHandle(h_connect);
            WinHttpCloseHandle(h_session);
            return;
        }

        // Bound the wait for the HTTP 101 reply: an address that accepts TCP but never answers
        // (wrong port, not a tunnel) would otherwise block `WinHttpReceiveResponse` with the
        // infinite session receive timeout set above for the upgraded socket.
        let resp_timeout: u32 = timeout_i32 as u32;
        let _ = WinHttpSetOption(
            h_req,
            WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
            (&raw const resp_timeout).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );

        if WinHttpSendRequest(h_req, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(h_req, std::ptr::null_mut()) == 0
        {
            let e = std::io::Error::last_os_error();
            if !stop.load(Ordering::Relaxed) {
                emit(WsEvent::Closed(format!(
                    "Could not reach {}: {e}",
                    target.display
                )));
            }
            WinHttpCloseHandle(h_req);
            WinHttpCloseHandle(h_connect);
            WinHttpCloseHandle(h_session);
            return;
        }

        let mut status_code: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        let got_status = WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&raw mut status_code).cast::<c_void>(),
            &raw mut status_len,
            std::ptr::null_mut(),
        );
        if got_status == 0 || status_code != 101 {
            if !stop.load(Ordering::Relaxed) {
                emit(WsEvent::Closed(format!(
                    "Tunnel {} returned HTTP {status_code} (server offline or wrong link)",
                    target.display
                )));
            }
            WinHttpCloseHandle(h_req);
            WinHttpCloseHandle(h_connect);
            WinHttpCloseHandle(h_session);
            return;
        }

        let h_ws = WinHttpWebSocketCompleteUpgrade(h_req, 0);
        WinHttpCloseHandle(h_req);
        if h_ws.is_null() {
            let e = std::io::Error::last_os_error();
            if !stop.load(Ordering::Relaxed) {
                emit(WsEvent::Closed(format!("Tunnel upgrade failed: {e}")));
            }
            WinHttpCloseHandle(h_connect);
            WinHttpCloseHandle(h_session);
            return;
        }

        if stop.load(Ordering::Acquire) {
            WinHttpCloseHandle(h_ws);
            WinHttpCloseHandle(h_connect);
            WinHttpCloseHandle(h_session);
            return;
        }

        ws_slot.store(h_ws as usize, Ordering::Release);
        emit(WsEvent::Connected);

        // Spawn dedicated TX thread so outbound sends never block RX.
        let h_ws_raw = h_ws as usize;
        let stop_tx = stop.clone();
        let tx_thread = std::thread::Builder::new()
            .name("mp-ws-tx".into())
            .spawn(move || {
                while !stop_tx.load(Ordering::Relaxed) {
                    let Ok(pkt) = tx_recv.recv() else { break };
                    if stop_tx.load(Ordering::Relaxed) {
                        break;
                    }
                    let rc = WinHttpWebSocketSend(
                        h_ws_raw as *mut c_void,
                        WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE,
                        pkt.as_ptr().cast::<c_void>(),
                        pkt.len() as u32,
                    );
                    if rc != 0 {
                        break;
                    }
                }
            })
            .ok();

        // RX loop on this thread.
        let mut chunk = vec![0u8; MAX_PACKET_SIZE + 64];
        let mut assembled: Vec<u8> = Vec::with_capacity(MAX_PACKET_SIZE);
        let mut oversized = false;
        let mut close_reason = format!("Lost connection to {}", target.display);

        while !stop.load(Ordering::Relaxed) {
            let mut bytes_read: u32 = 0;
            let mut buf_type: i32 = 0;
            let rc = WinHttpWebSocketReceive(
                h_ws,
                chunk.as_mut_ptr().cast::<c_void>(),
                chunk.len() as u32,
                &raw mut bytes_read,
                &raw mut buf_type,
            );
            if rc != 0 {
                if !stop.load(Ordering::Relaxed) {
                    close_reason = format!("Tunnel connection lost (error {rc})");
                }
                break;
            }
            let n = bytes_read as usize;
            if buf_type == WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE {
                if assembled.len() + n <= MAX_PACKET_SIZE {
                    assembled.extend_from_slice(&chunk[..n]);
                } else {
                    oversized = true;
                }
            } else if buf_type == WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE {
                let min_len = MIN_WS_WIRE_BYTES.min(HEADER_SIZE);
                if !oversized && assembled.is_empty() {
                    if (min_len..=MAX_PACKET_SIZE).contains(&n) {
                        match rx_send.try_send(WsEvent::Datagram {
                            received_at: Instant::now(),
                            bytes: chunk[..n].to_vec(),
                        }) {
                            Ok(()) => on_wake(),
                            Err(TrySendError::Full(_)) => {}
                            Err(TrySendError::Disconnected(_)) => break,
                        }
                    }
                } else {
                    if !oversized && assembled.len() + n <= MAX_PACKET_SIZE {
                        assembled.extend_from_slice(&chunk[..n]);
                        let pkt = std::mem::take(&mut assembled);
                        if (min_len..=MAX_PACKET_SIZE).contains(&pkt.len()) {
                            match rx_send.try_send(WsEvent::Datagram {
                                received_at: Instant::now(),
                                bytes: pkt,
                            }) {
                                Ok(()) => on_wake(),
                                Err(TrySendError::Full(_)) => {}
                                Err(TrySendError::Disconnected(_)) => break,
                            }
                        }
                    } else {
                        assembled.clear();
                    }
                    oversized = false;
                }
            } else if buf_type == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                close_reason = "Tunnel connection closed by server".to_owned();
                break;
            }
        }

        // Teardown: clear shared handle slot BEFORE closing handles, and wait for TX thread.
        let was_stopped = stop.swap(true, Ordering::AcqRel);
        ws_slot.store(0, Ordering::Release);
        let _ = WinHttpWebSocketShutdown(
            h_ws,
            WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS as u16,
            std::ptr::null(),
            0,
        );
        if let Some(t) = tx_thread {
            let _ = t.join();
        }
        WinHttpCloseHandle(h_ws);
        WinHttpCloseHandle(h_connect);
        WinHttpCloseHandle(h_session);

        if !was_stopped {
            emit(WsEvent::Closed(close_reason));
        }
    }
}

/// Copies UTF-8 text to the Windows clipboard (`CF_UNICODETEXT`).
#[cfg(windows)]
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    let wide = wide_nul(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err("Could not open Windows clipboard".to_owned());
        }
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            CloseClipboard();
            return Err("Clipboard allocation failed".to_owned());
        }
        let dst = GlobalLock(hmem);
        if dst.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("Clipboard lock failed".to_owned());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(), dst.cast::<u8>(), byte_len);
        GlobalUnlock(hmem);
        if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("Could not write to Windows clipboard".to_owned());
        }
        CloseClipboard();
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn copy_to_clipboard(_text: &str) -> Result<(), String> {
    Err("Clipboard requires Windows".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trycloudflare_and_wss_urls_and_leaves_udp_alone() {
        let q = parse_ws_url("https://bright-river-stone.trycloudflare.com").unwrap();
        assert!(q.secure);
        assert_eq!(q.host, "bright-river-stone.trycloudflare.com");
        assert_eq!(q.port, 443);
        assert_eq!(q.path, "/");
        assert_eq!(q.display, "https://bright-river-stone.trycloudflare.com");

        let bare = parse_ws_url("  bright-river-stone.trycloudflare.com  ").unwrap();
        assert_eq!(bare, q);

        let wss = parse_ws_url("wss://mp.example.com:8443/game").unwrap();
        assert!(wss.secure);
        assert_eq!(
            (wss.host.as_str(), wss.port, wss.path.as_str()),
            ("mp.example.com", 8443, "/game")
        );
        assert_eq!(wss.display, "https://mp.example.com:8443/game");

        let local_ws = parse_ws_url("ws://127.0.0.1:9001").unwrap();
        assert!(!local_ws.secure);
        assert_eq!((local_ws.host.as_str(), local_ws.port), ("127.0.0.1", 9001));

        // Direct UDP addresses must return None so UDP parser handles them.
        assert!(parse_ws_url("203.0.113.5:27460").is_none());
        assert!(parse_ws_url("[2001:db8::1]:27460").is_none());
        assert!(parse_ws_url("127.0.0.1:27460").is_none());
        assert!(parse_ws_url("myserver.example.com:27460").is_none());
        assert!(parse_ws_url("").is_none());
    }
}
