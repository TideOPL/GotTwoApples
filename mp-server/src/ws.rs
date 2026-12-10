// SPDX-License-Identifier: GPL-3.0-or-later
//! Loopback RFC 6455 WebSocket bridge (`std`-only) for tunneling `G2MP` v3 datagrams through
//! Cloudflare Tunnels (`cloudflared tunnel --url http://127.0.0.1:<port>`).
//!
//! Binds strictly to `127.0.0.1:<port>` (unreachable from outside this machine). Every accepted
//! WebSocket peer gets a synthetic loopback [`SocketAddr`] in `127.0.2.x:<port>` so it never
//! collides with local UDP peers (`127.0.0.1`), and maps `1 binary WebSocket frame = 1 G2MP datagram`.

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use gottwoapples_mp_proto::MAX_PACKET_SIZE;

/// Minimum datagram bytes forwarded to the server (enough for `peek_version` on legacy/bad packets).
const MIN_WIRE_BYTES: usize = 5;
/// Maximum simultaneous WebSocket connections (headroom above max players for reconnects).
pub const MAX_WS_PEERS: usize = 64;
/// Maximum HTTP upgrade request header size accepted on the loopback listener.
const MAX_HANDSHAKE_BYTES: usize = 8192;
/// Periodic WebSocket Ping interval to keep connections alive past Cloudflare's 100 s idle timeout.
const WS_PING_EVERY: Duration = Duration::from_secs(30);
/// Per-peer outbound queue depth; excess packets are dropped like UDP rather than stalling the server.
const PEER_TX_QUEUE: usize = 128;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

enum WsOut {
    Binary(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

type PeerMap = Arc<Mutex<HashMap<SocketAddr, SyncSender<WsOut>>>>;

/// Loopback WebSocket listener + peer routing table integrated alongside the server's UDP sockets.
pub struct WsHub {
    port: u16,
    peers: PeerMap,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl WsHub {
    /// Starts listening on `127.0.0.1:0`, forwarding binary frames to `pkt_tx`.
    pub fn start(pkt_tx: Sender<(SocketAddr, Vec<u8>)>, stop: Arc<AtomicBool>) -> io::Result<Self> {
        Self::start_on(0, pkt_tx, stop)
    }

    /// Starts listening on `127.0.0.1:<port>` (`0` selects an ephemeral port), forwarding binary
    /// frames to `pkt_tx`.
    pub fn start_on(
        bind_port: u16,
        pkt_tx: Sender<(SocketAddr, Vec<u8>)>,
        stop: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, bind_port))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;

        let peers: PeerMap = Arc::new(Mutex::new(HashMap::new()));
        let peers_bg = peers.clone();
        let stop_bg = stop.clone();
        let next_id = Arc::new(AtomicU32::new(1));

        let accept_thread = std::thread::Builder::new()
            .name("g2a-mp-ws-accept".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let peers_c = peers_bg.clone();
                            let tx_c = pkt_tx.clone();
                            let stop_c = stop_bg.clone();
                            let id_gen = next_id.clone();
                            let _ = std::thread::Builder::new()
                                .name("g2a-mp-ws-peer".into())
                                .spawn(move || handle_connection(stream, peers_c, tx_c, stop_c, id_gen));
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })?;

        Ok(Self {
            port,
            peers,
            stop,
            accept_thread: Some(accept_thread),
        })
    }

    /// Loopback TCP port `cloudflared` should proxy (`http://127.0.0.1:<port>`).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns `true` if `addr` belongs to a connected WebSocket peer (and queues `bytes` for it).
    pub fn send(&self, addr: SocketAddr, bytes: &[u8]) -> bool {
        let tx = {
            let map = self.peers.lock().unwrap_or_else(|e| e.into_inner());
            map.get(&addr).cloned()
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(WsOut::Binary(bytes.to_vec()));
            true
        } else {
            false
        }
    }

    /// Returns `true` if `addr` is in the synthetic WebSocket peer range (`127.0.2.x`).
    pub fn is_ws_addr(addr: SocketAddr) -> bool {
        match addr {
            SocketAddr::V4(v4) => {
                let o = v4.ip().octets();
                o[0] == 127 && o[1] == 0 && o[2] == 2
            }
            SocketAddr::V6(_) => false,
        }
    }

    /// Stops accepting new connections and signals all active WebSocket peers to close.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let senders: Vec<SyncSender<WsOut>> = {
            let mut map = self.peers.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, tx)| tx).collect()
        };
        for tx in senders {
            let _ = tx.try_send(WsOut::Close);
        }
        if let Some(t) = self.accept_thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for WsHub {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn alloc_virtual_addr(peers: &PeerMap, next_id: &AtomicU32) -> Option<SocketAddr> {
    let map = peers.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= MAX_WS_PEERS {
        return None;
    }
    for _ in 0..128 {
        let id = next_id.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let octet4 = ((id >> 16) as u8).max(1);
        let port = (id as u16).max(1024);
        let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(127, 0, 2, octet4), port));
        if !map.contains_key(&addr) {
            return Some(addr);
        }
    }
    None
}

fn handle_connection(
    mut stream: TcpStream,
    peers: PeerMap,
    pkt_tx: Sender<(SocketAddr, Vec<u8>)>,
    stop: Arc<AtomicBool>,
    next_id: Arc<AtomicU32>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let key = match read_upgrade_key(&mut stream) {
        Ok(Some(k)) => k,
        Ok(None) => {
            // Plain HTTP request (e.g., someone opened the trycloudflare.com URL in a browser).
            let body = "GotTwoApples MP v3 server. Join from the in-game Multiplayer menu.\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            return;
        }
        Err(_) => return,
    };

    let Some(virtual_addr) = alloc_virtual_addr(&peers, &next_id) else {
        let _ = stream.write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    };

    let accept = ws_accept_key(&key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if stream.write_all(resp.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }

    let Ok(mut writer_stream) = stream.try_clone() else {
        return;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = writer_stream.set_write_timeout(Some(Duration::from_secs(5)));

    let (out_tx, out_rx) = mpsc::sync_channel::<WsOut>(PEER_TX_QUEUE);
    {
        let mut map = peers.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_WS_PEERS {
            return;
        }
        map.insert(virtual_addr, out_tx.clone());
    }

    let writer_stop = stop.clone();
    let writer = std::thread::Builder::new()
        .name("g2a-mp-ws-tx".into())
        .spawn(move || {
            while !writer_stop.load(Ordering::Relaxed) {
                match out_rx.recv_timeout(WS_PING_EVERY) {
                    Ok(WsOut::Binary(payload)) => {
                        if write_server_frame(&mut writer_stream, 0x2, &payload).is_err() {
                            break;
                        }
                    }
                    Ok(WsOut::Pong(payload)) => {
                        if write_server_frame(&mut writer_stream, 0xA, &payload).is_err() {
                            break;
                        }
                    }
                    Ok(WsOut::Close) | Err(RecvTimeoutError::Disconnected) => {
                        let _ = write_server_frame(&mut writer_stream, 0x8, &[]);
                        break;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        // Keep Cloudflare Tunnel WebSocket alive past the 100 s idle timeout.
                        if write_server_frame(&mut writer_stream, 0x9, b"g2mp").is_err() {
                            break;
                        }
                    }
                }
            }
        });

    let mut frag_buf: Vec<u8> = Vec::new();
    let mut in_frag = false;

    while !stop.load(Ordering::Relaxed) {
        match read_client_frame(&mut stream) {
            Ok(Some((fin, opcode, payload))) => match opcode {
                // Binary data frame
                0x2 => {
                    if fin && !in_frag {
                        if (MIN_WIRE_BYTES..=MAX_PACKET_SIZE).contains(&payload.len())
                            && pkt_tx.send((virtual_addr, payload)).is_err()
                        {
                            break;
                        }
                    } else if !fin && !in_frag {
                        frag_buf.clear();
                        frag_buf.extend_from_slice(&payload);
                        in_frag = true;
                    } else {
                        break;
                    }
                }
                // Continuation frame
                0x0 => {
                    if !in_frag || frag_buf.len() + payload.len() > MAX_PACKET_SIZE {
                        break;
                    }
                    frag_buf.extend_from_slice(&payload);
                    if fin {
                        let full = std::mem::take(&mut frag_buf);
                        in_frag = false;
                        if (MIN_WIRE_BYTES..=MAX_PACKET_SIZE).contains(&full.len())
                            && pkt_tx.send((virtual_addr, full)).is_err()
                        {
                            break;
                        }
                    }
                }
                // Close
                0x8 => {
                    let _ = out_tx.try_send(WsOut::Close);
                    break;
                }
                // Ping -> Pong
                0x9 => {
                    if payload.len() <= 125 {
                        let _ = out_tx.try_send(WsOut::Pong(payload));
                    }
                }
                // Pong
                0xA => {}
                // Reject text or unknown opcodes safely.
                _ => break,
            },
            Ok(None) => {}
            Err(_) => break,
        }
    }

    {
        let mut map = peers.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&virtual_addr);
    }
    let _ = out_tx.try_send(WsOut::Close);
    drop(out_tx);
    if let Ok(w) = writer {
        let _ = w.join();
    }
}

/// Reads an HTTP/1.1 request and returns `Ok(Some(sec_websocket_key))` if it is a valid
/// WebSocket upgrade request, or `Ok(None)` if it is a plain HTTP request.
fn read_upgrade_key(stream: &mut TcpStream) -> io::Result<Option<String>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(ErrorKind::UnexpectedEof, "eof before headers"));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() >= MAX_HANDSHAKE_BYTES {
            return Err(io::Error::new(ErrorKind::InvalidData, "headers too large"));
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or("");
    if !first.starts_with("GET ") {
        return Ok(None);
    }
    let mut has_upgrade = false;
    let mut ws_key: Option<String> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            let v = v.trim();
            if k.eq_ignore_ascii_case("upgrade") && v.eq_ignore_ascii_case("websocket") {
                has_upgrade = true;
            } else if k.eq_ignore_ascii_case("sec-websocket-key") && !v.is_empty() && v.len() <= 128
            {
                ws_key = Some(v.to_owned());
            }
        }
    }
    if has_upgrade { Ok(ws_key) } else { Ok(None) }
}

/// Reads one RFC 6455 client-to-server frame. Returns `Ok(None)` on read timeout.
fn read_client_frame(stream: &mut TcpStream) -> io::Result<Option<(bool, u8, Vec<u8>)>> {
    let mut hdr = [0u8; 2];
    match read_exact_or_timeout(stream, &mut hdr)? {
        true => {}
        false => return Ok(None),
    }
    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let len_code = hdr[1] & 0x7F;

    if !masked {
        return Err(io::Error::new(ErrorKind::InvalidData, "unmasked client frame"));
    }

    let len: usize = match len_code {
        0..=125 => usize::from(len_code),
        126 => {
            let mut ext = [0u8; 2];
            stream.read_exact(&mut ext)?;
            usize::from(u16::from_be_bytes(ext))
        }
        _ => {
            return Err(io::Error::new(ErrorKind::InvalidData, "frame too large"));
        }
    };

    let max_len = if opcode >= 0x8 { 125 } else { MAX_PACKET_SIZE };
    if len > max_len {
        return Err(io::Error::new(ErrorKind::InvalidData, "payload exceeds limit"));
    }

    let mut mask = [0u8; 4];
    stream.read_exact(&mut mask)?;
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload)?;
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
    }
    Ok(Some((fin, opcode, payload)))
}

fn read_exact_or_timeout(stream: &mut TcpStream, buf: &mut [u8]) -> io::Result<bool> {
    let mut got = 0;
    while got < buf.len() {
        match stream.read(&mut buf[got..]) {
            Ok(0) => return Err(io::Error::new(ErrorKind::UnexpectedEof, "eof")),
            Ok(n) => got += n,
            Err(e)
                if (e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut)
                    && got == 0 =>
            {
                return Ok(false);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// Writes one unmasked server-to-client RFC 6455 frame.
pub fn write_server_frame(stream: &mut impl Write, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut hdr = [0u8; 4];
    hdr[0] = 0x80 | (opcode & 0x0F);
    let hdr_len = if payload.len() <= 125 {
        hdr[1] = payload.len() as u8;
        2
    } else if payload.len() <= u16::MAX as usize {
        hdr[1] = 126;
        let b = (payload.len() as u16).to_be_bytes();
        hdr[2] = b[0];
        hdr[3] = b[1];
        4
    } else {
        return Err(io::Error::new(ErrorKind::InvalidInput, "frame too large"));
    };
    stream.write_all(&hdr[..hdr_len])?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    Ok(())
}

/// Computes `Base64(SHA-1(key || "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"))` per RFC 6455 §1.3.
pub fn ws_accept_key(client_key: &str) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key.as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    base64_encode(&sha1_digest(&input))
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_accept_key_matches_standard_vector() {
        assert_eq!(
            ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn ws_addr_detection_distinguishes_synthetic_from_loopback_udp() {
        assert!(WsHub::is_ws_addr("127.0.2.1:1024".parse().unwrap()));
        assert!(!WsHub::is_ws_addr("127.0.0.1:27460".parse().unwrap()));
        assert!(!WsHub::is_ws_addr("[::1]:27460".parse().unwrap()));
    }
}
