// SPDX-License-Identifier: GPL-3.0-or-later
//! Non-blocking WinHTTP WebSocket (`wss://` / `ws://`) client transport for joining GotTwoApples
//! co-op servers hosted behind a Cloudflare Tunnel (`https://<random>.trycloudflare.com` or custom
//! domain), plus Win32 clipboard helpers for copying and pasting tunnel links.
//!
//! Uses Windows' built-in `winhttp.dll` (TLS 1.2/1.3 via Schannel + RFC 6455 WebSockets) so zero
//! external TLS or HTTP crates are needed. All network I/O runs on background threads fed by
//! bounded channels so [`WsClient::try_send`] never stalls the game's render/main thread.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::Instant;

use gottwoapples_coop_proto::{COOP_MAX_PACKET, HEADER_SIZE};

/// Synthetic server address stamped on packets arriving over a WebSocket tunnel so `Session`'s
/// existing `(Instant, SocketAddr, Vec<u8>)` pipeline works identically to UDP.
pub const VIRTUAL_WS_SERVER_ADDR: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(127, 0, 2, 254), 443));

/// Bounded outbound queue depth; excess packets drop cleanly like UDP instead of blocking the game.
const CLIENT_TX_QUEUE: usize = 64;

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
    let (secure, rest) = if let Some(r) = s.strip_prefix("https://").or_else(|| {
        lower.starts_with("https://").then(|| &s["https://".len()..])
    }) {
        (true, r)
    } else if let Some(r) = s.strip_prefix("wss://").or_else(|| {
        lower.starts_with("wss://").then(|| &s["wss://".len()..])
    }) {
        (true, r)
    } else if let Some(r) = s.strip_prefix("http://").or_else(|| {
        lower.starts_with("http://").then(|| &s["http://".len()..])
    }) {
        (false, r)
    } else if let Some(r) = s.strip_prefix("ws://").or_else(|| {
        lower.starts_with("ws://").then(|| &s["ws://".len()..])
    }) {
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

/// Active background WebSocket tunnel connection.
pub struct WsClient {
    tx: SyncSender<Vec<u8>>,
    stop: Arc<AtomicBool>,
    ws_handle: Arc<AtomicUsize>,
}

impl WsClient {
    /// Starts connecting to `target` on a background thread immediately and returns the client
    /// handle plus the inbound packet channel (`(Instant, SocketAddr, Vec<u8>)`).
    pub fn connect(
        target: ParsedWsUrl,
        on_log: impl Fn(&str) + Send + Sync + 'static,
        on_error: impl Fn(&str) + Send + Sync + 'static,
    ) -> Result<(Self, Receiver<(Instant, SocketAddr, Vec<u8>)>, Arc<AtomicBool>), String> {
        let (tx_send, tx_recv) = sync_channel::<Vec<u8>>(CLIENT_TX_QUEUE);
        let (rx_send, rx_recv) = sync_channel::<(Instant, SocketAddr, Vec<u8>)>(1024);
        let stop = Arc::new(AtomicBool::new(false));
        let ws_handle = Arc::new(AtomicUsize::new(0));

        #[cfg(windows)]
        {
            let stop_bg = stop.clone();
            let ws_slot = ws_handle.clone();
            std::thread::Builder::new()
                .name("gottwoapples-coop-ws".into())
                .spawn(move || {
                    winhttp_worker(target, tx_recv, rx_send, stop_bg, ws_slot, &on_log, &on_error);
                })
                .map_err(|e| format!("WebSocket thread: {e}"))?;
        }

        #[cfg(not(windows))]
        {
            let _ = (target, tx_recv, rx_send, on_log, on_error);
            return Err("Cloudflare Tunnel WebSocket client requires Windows".to_owned());
        }

        Ok((
            Self {
                tx: tx_send,
                stop: stop.clone(),
                ws_handle,
            },
            rx_recv,
            stop,
        ))
    }

    /// Non-blocking packet send; returns `true` if queued for transmission.
    pub fn try_send(&self, bytes: &[u8]) -> bool {
        if self.stop.load(Ordering::Relaxed) {
            return false;
        }
        self.tx.try_send(bytes.to_vec()).is_ok()
    }

    /// Requests immediate shutdown without waiting on network threads (safe inside `DllMain`).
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
                        windows_sys::Win32::Networking::WinHttp::WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS as u16,
                        std::ptr::null(),
                        0,
                    );
                }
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
    std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn winhttp_worker(
    target: ParsedWsUrl,
    tx_recv: Receiver<Vec<u8>>,
    rx_send: SyncSender<(Instant, SocketAddr, Vec<u8>)>,
    stop: Arc<AtomicBool>,
    ws_slot: Arc<AtomicUsize>,
    on_log: &(dyn Fn(&str) + Send + Sync),
    on_error: &(dyn Fn(&str) + Send + Sync),
) {
    use std::ffi::c_void;
    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
        WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE, WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE,
        WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE, WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS,
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
        WinHttpWebSocketCompleteUpgrade, WinHttpWebSocketReceive, WinHttpWebSocketSend,
        WinHttpWebSocketShutdown,
    };

    let ua = wide_nul(concat!("GotTwoApples/", env!("CARGO_PKG_VERSION")));
    let host_w = wide_nul(&target.host);
    let method_w = wide_nul("GET");
    let path_w = wide_nul(&target.path);

    unsafe {
        let h_session = WinHttpOpen(
            ua.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        if h_session.is_null() {
            let e = std::io::Error::last_os_error();
            on_log(&format!("tunnel WinHttpOpen failed: {e}"));
            on_error(&format!("Tunnel connection failed: {e}"));
            return;
        }

        // 10 s connect/send timeouts, infinite receive timeout once upgraded to WebSocket.
        let _ = WinHttpSetTimeouts(h_session, 10_000, 10_000, 10_000, 0);

        let h_connect = WinHttpConnect(h_session, host_w.as_ptr(), target.port, 0);
        if h_connect.is_null() {
            let e = std::io::Error::last_os_error();
            on_log(&format!("tunnel WinHttpConnect({}) failed: {e}", target.display));
            on_error(&format!("Could not connect to {}: {e}", target.display));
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
            on_log(&format!("tunnel WinHttpOpenRequest failed: {e}"));
            on_error(&format!("Tunnel request failed: {e}"));
            WinHttpCloseHandle(h_connect);
            WinHttpCloseHandle(h_session);
            return;
        }

        if WinHttpSetOption(h_req, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, std::ptr::null(), 0) == 0 {
            let e = std::io::Error::last_os_error();
            on_log(&format!("tunnel WS upgrade option failed: {e}"));
            on_error(&format!("WebSocket upgrade setup failed: {e}"));
            WinHttpCloseHandle(h_req);
            WinHttpCloseHandle(h_connect);
            WinHttpCloseHandle(h_session);
            return;
        }

        if WinHttpSendRequest(h_req, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(h_req, std::ptr::null_mut()) == 0
        {
            let e = std::io::Error::last_os_error();
            on_log(&format!("tunnel handshake to {} failed: {e}", target.display));
            if !stop.load(Ordering::Relaxed) {
                on_error(&format!("Could not reach {}: {e}", target.display));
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
            on_log(&format!("tunnel {} rejected WebSocket upgrade (HTTP {status_code})", target.display));
            if !stop.load(Ordering::Relaxed) {
                on_error(&format!("Tunnel {} returned HTTP {status_code} (server offline or wrong link)", target.display));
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
            on_log(&format!("tunnel CompleteUpgrade failed: {e}"));
            if !stop.load(Ordering::Relaxed) {
                on_error(&format!("Tunnel upgrade failed: {e}"));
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
        on_log(&format!("tunnel connected to {} (WSS)", target.display));

        // Spawn dedicated TX thread so outbound sends never block RX.
        let h_ws_raw = h_ws as usize;
        let stop_tx = stop.clone();
        let tx_thread = std::thread::Builder::new()
            .name("gottwoapples-coop-ws-tx".into())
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
        let mut chunk = vec![0u8; COOP_MAX_PACKET + 64];
        let mut assembled: Vec<u8> = Vec::with_capacity(COOP_MAX_PACKET);
        let mut oversized = false;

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
                break;
            }
            let n = bytes_read as usize;
            if buf_type == WINHTTP_WEB_SOCKET_BINARY_FRAGMENT_BUFFER_TYPE {
                if assembled.len() + n <= COOP_MAX_PACKET {
                    assembled.extend_from_slice(&chunk[..n]);
                } else {
                    oversized = true;
                }
            } else if buf_type == WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE {
                if !oversized && assembled.is_empty() {
                    if (HEADER_SIZE..=COOP_MAX_PACKET).contains(&n)
                        && let Err(TrySendError::Disconnected(_)) =
                            rx_send.try_send((Instant::now(), VIRTUAL_WS_SERVER_ADDR, chunk[..n].to_vec()))
                    {
                        break;
                    }
                } else {
                    if !oversized && assembled.len() + n <= COOP_MAX_PACKET {
                        assembled.extend_from_slice(&chunk[..n]);
                        let pkt = std::mem::take(&mut assembled);
                        if (HEADER_SIZE..=COOP_MAX_PACKET).contains(&pkt.len())
                            && let Err(TrySendError::Disconnected(_)) =
                                rx_send.try_send((Instant::now(), VIRTUAL_WS_SERVER_ADDR, pkt))
                        {
                            break;
                        }
                    } else {
                        assembled.clear();
                    }
                    oversized = false;
                }
            } else if buf_type == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                break;
            }
        }

        // Teardown: clear shared handle slot BEFORE closing handles, and wait for TX thread.
        stop.store(true, Ordering::Release);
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
        on_log(&format!("tunnel disconnected from {}", target.display));
    }
}

/// Copies UTF-8 text to the Windows clipboard (`CF_UNICODETEXT`).
#[cfg(windows)]
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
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

/// Reads single-line text from the Windows clipboard (`CF_UNICODETEXT`), sanitized for prompt paste.
#[cfg(windows)]
pub fn read_from_clipboard() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let hmem = GetClipboardData(CF_UNICODETEXT);
        if hmem.is_null() {
            CloseClipboard();
            return None;
        }
        let ptr = GlobalLock(hmem).cast::<u16>();
        let out = if !ptr.is_null() {
            let mut len = 0usize;
            while len < 512 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let s = String::from_utf16_lossy(slice);
            GlobalUnlock(hmem);
            Some(s)
        } else {
            None
        };
        CloseClipboard();
        out
    }
}

#[cfg(not(windows))]
pub fn read_from_clipboard() -> Option<String> {
    None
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

        let wss = parse_ws_url("wss://coop.example.com:8443/game").unwrap();
        assert!(wss.secure);
        assert_eq!((wss.host.as_str(), wss.port, wss.path.as_str()), ("coop.example.com", 8443, "/game"));
        assert_eq!(wss.display, "https://coop.example.com:8443/game");

        let local_ws = parse_ws_url("ws://127.0.0.1:9001").unwrap();
        assert!(!local_ws.secure);
        assert_eq!((local_ws.host.as_str(), local_ws.port), ("127.0.0.1", 9001));

        // Direct UDP addresses must return None so parse_address handles them.
        assert!(parse_ws_url("203.0.113.5:7788").is_none());
        assert!(parse_ws_url("[2001:db8::1]:7788").is_none());
        assert!(parse_ws_url("127.0.0.1:7788").is_none());
        assert!(parse_ws_url("myserver.example.com:7788").is_none());
        assert!(parse_ws_url("").is_none());
    }
}
