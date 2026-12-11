// SPDX-License-Identifier: GPL-3.0-or-later
//! Blocking WinHTTP client and pure JSON/URL/sanitization helpers for the GotTwoApples MP
//! public server list service (`gottwoapples-master`).
//!
//! All network calls must run off the game thread and off the 125 Hz UI thread.

use gottwoapples_mp_proto::{MP_VERSION, PROTO_VERSION};
use serde::{Deserialize, Serialize};

/// Timeout (in milliseconds) applied to DNS resolve, TCP connect, send, and receive.
pub const HTTP_TIMEOUT_MS: i32 = 5_000;
/// Maximum response body size accepted from the master server (256 KiB).
pub const MAX_RESPONSE_BODY_BYTES: usize = 256 * 1024;
/// Maximum character length for display names (`name`, `host_name`, `mp_version`).
pub const MAX_DISPLAY_CHARS: usize = 32;
/// HTTP header carrying the server's secret on `DELETE /v1/heartbeat/{id}`.
pub const SERVER_SECRET_HEADER: &str = "X-Server-Secret";

/// JSON body for `POST /v1/heartbeat` (mirrors `master/src/model.rs`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatRequest {
    pub server_id: String,
    pub secret: String,
    pub name: String,
    pub host_name: String,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: String,
    pub proto_version: u32,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub port: Option<u16>,
    pub uses_tunnel: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub region: Option<String>,
}

/// JSON response for `POST /v1/heartbeat` (mirrors `master/src/model.rs`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatResponse {
    pub server_id: String,
    pub address: String,
    pub last_seen: u64,
    pub expires_in_secs: u64,
    pub created: bool,
}

/// Public server entry returned by `GET /v1/servers` (mirrors `PublicServerEntry`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerEntry {
    pub server_id: String,
    pub name: String,
    pub host_name: String,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: String,
    pub proto_version: u32,
    pub address: String,
    pub uses_tunnel: bool,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub last_seen: u64,
}

/// JSON response for `GET /v1/servers` (mirrors `master/src/model.rs`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerListResponse {
    pub servers: Vec<ServerEntry>,
    #[serde(default)]
    pub server_time: u64,
    #[serde(default)]
    pub count: usize,
}

/// JSON error body returned by `gottwoapples-master` on 4xx/5xx responses.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorResponse {
    pub error: String,
}

/// Parsed HTTP/HTTPS base URL for WinHTTP requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedHttpUrl {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// Optional base path prefix without a trailing slash (empty for root URLs).
    pub base_path: String,
}

/// Canonical `User-Agent` header value sent on all master requests.
pub fn user_agent() -> String {
    format!("GotTwoApplesMP/{MP_VERSION}")
}

/// Parses a master server base URL (`https://...` or `http://...`).
pub fn parse_master_url(raw: &str) -> Result<ParsedHttpUrl, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("master URL is empty".to_owned());
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("master URL contains whitespace or control characters".to_owned());
    }

    let lower = s.to_ascii_lowercase();
    let (secure, rest) = if lower.starts_with("https://") {
        (true, &s["https://".len()..])
    } else if lower.starts_with("http://") {
        (false, &s["http://".len()..])
    } else {
        return Err("master URL must start with https:// or http://".to_owned());
    };

    let (authority, path_raw) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err("master URL is missing host".to_owned());
    }
    if authority.contains('@') || authority.contains('?') || authority.contains('#') {
        return Err("master URL authority is invalid".to_owned());
    }

    let default_port = if secure { 443 } else { 80 };
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some(end) = after_bracket.find(']') else {
            return Err("master URL has unclosed IPv6 bracket".to_owned());
        };
        let h = &after_bracket[..end];
        let rem = &after_bracket[end + 1..];
        let p = if rem.is_empty() {
            default_port
        } else if let Some(ps) = rem.strip_prefix(':') {
            parse_port(ps)?
        } else {
            return Err("master URL has invalid suffix after IPv6 host".to_owned());
        };
        (h.to_owned(), p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        if h.is_empty() {
            return Err("master URL is missing host".to_owned());
        }
        (h.to_owned(), parse_port(ps)?)
    } else {
        (authority.to_owned(), default_port)
    };

    if host.is_empty() {
        return Err("master URL is missing host".to_owned());
    }
    if path_raw.contains('?') || path_raw.contains('#') {
        return Err("master base URL must not contain query or fragment".to_owned());
    }
    let base_path = path_raw.trim_end_matches('/').to_owned();

    Ok(ParsedHttpUrl {
        secure,
        host,
        port,
        base_path,
    })
}

fn parse_port(raw: &str) -> Result<u16, String> {
    let p = raw
        .parse::<u16>()
        .map_err(|_| format!("invalid port '{raw}'"))?;
    if p == 0 {
        return Err("port cannot be 0".to_owned());
    }
    Ok(p)
}

/// Joins a parsed base path (without trailing `/`) and an API endpoint path.
pub fn join_url_path(base_path: &str, endpoint_path: &str) -> String {
    let base = base_path.trim_end_matches('/');
    let ep = endpoint_path.trim_start_matches('/');
    if base.is_empty() {
        format!("/{ep}")
    } else {
        format!("{base}/{ep}")
    }
}

/// Path for `GET /v1/servers?proto=<proto_version>`.
pub fn servers_endpoint_path(proto_version: u32) -> String {
    format!("/v1/servers?proto={proto_version}")
}

/// Path for `POST /v1/heartbeat`.
pub const fn heartbeat_endpoint_path() -> &'static str {
    "/v1/heartbeat"
}

/// Path for `DELETE /v1/heartbeat/{server_id}`.
pub fn delete_heartbeat_endpoint_path(server_id: &str) -> String {
    format!("/v1/heartbeat/{server_id}")
}

/// Truncates `s` to at most `max_chars` Unicode scalar values on a valid character boundary.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => s[..byte_idx].to_owned(),
        None => s.to_owned(),
    }
}

/// Returns `true` for control or invisible formatting/bidi characters that must be stripped from
/// untrusted display strings and heartbeat fields.
fn is_disallowed_display_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// Strips control/bidi characters from an untrusted display string, trims outer whitespace, and
/// truncates to `max_chars` characters on a character boundary.
pub fn sanitize_display_text(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !is_disallowed_display_char(c))
        .collect();
    let trimmed = cleaned.trim();
    truncate_chars(trimmed, max_chars).trim_end().to_owned()
}

/// Formats `"<player_name>'s session"` cut to 32 characters on a character boundary.
pub fn format_session_name(player_name: &str) -> String {
    let host = sanitize_display_text(player_name, MAX_DISPLAY_CHARS);
    let host = if host.is_empty() { "Player" } else { &host };
    let full = format!("{host}'s session");
    truncate_chars(&full, MAX_DISPLAY_CHARS).trim_end().to_owned()
}

/// Parameters needed to build a [`HeartbeatRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeartbeatParams<'a> {
    pub server_id: &'a str,
    pub secret: &'a str,
    pub player_name: &'a str,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: &'a str,
    pub proto_version: u32,
    pub uses_tunnel: bool,
    pub tunnel_url: Option<&'a str>,
    pub server_port: u16,
}

/// Builds a validated [`HeartbeatRequest`] ready to serialize as JSON.
pub fn build_heartbeat_request(params: HeartbeatParams<'_>) -> Result<HeartbeatRequest, String> {
    let name = format_session_name(params.player_name);
    let mut host_name = sanitize_display_text(params.player_name, MAX_DISPLAY_CHARS);
    if host_name.is_empty() {
        host_name = "Player".to_owned();
    }
    let max_players = params.max_players.max(1);
    let players = params.players.min(max_players);

    let (address, port) = if params.uses_tunnel {
        let url = params
            .tunnel_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "tunnel URL is not ready yet".to_owned())?;
        (Some(url.to_owned()), None)
    } else {
        if params.server_port == 0 {
            return Err("server port cannot be 0".to_owned());
        }
        (None, Some(params.server_port))
    };

    Ok(HeartbeatRequest {
        server_id: params.server_id.to_owned(),
        secret: params.secret.to_owned(),
        name,
        host_name,
        players,
        max_players,
        mp_version: params.mp_version.to_owned(),
        proto_version: params.proto_version,
        address,
        port,
        uses_tunnel: params.uses_tunnel,
        region: None,
    })
}

/// Serializes a [`HeartbeatRequest`] to UTF-8 JSON bytes.
pub fn serialize_heartbeat_request(req: &HeartbeatRequest) -> Result<Vec<u8>, String> {
    serde_json::to_vec(req).map_err(|e| format!("failed to encode heartbeat JSON: {e}"))
}

fn extract_http_error(status: u32, body: &[u8]) -> String {
    if !body.is_empty()
        && body.len() <= MAX_RESPONSE_BODY_BYTES
        && let Ok(err) = serde_json::from_slice::<ErrorResponse>(body)
    {
        let clean = sanitize_display_text(&err.error, 96);
        if !clean.is_empty() {
            return format!("HTTP {status}: {clean}");
        }
    }
    format!("HTTP {status}")
}

/// Parses an HTTP response from `GET /v1/servers`. Never panics on garbage or oversized bodies.
pub fn parse_server_list_response(status: u32, body: &[u8]) -> Result<Vec<ServerEntry>, String> {
    if body.len() > MAX_RESPONSE_BODY_BYTES {
        return Err("response exceeded 256 KiB limit".to_owned());
    }
    if status != 200 {
        return Err(extract_http_error(status, body));
    }
    let parsed: ServerListResponse =
        serde_json::from_slice(body).map_err(|e| format!("invalid server list JSON: {e}"))?;
    Ok(parsed.servers)
}

/// Parses an HTTP response from `POST /v1/heartbeat`. Never panics on garbage or oversized bodies.
pub fn parse_heartbeat_response(status: u32, body: &[u8]) -> Result<HeartbeatResponse, String> {
    if body.len() > MAX_RESPONSE_BODY_BYTES {
        return Err("response exceeded 256 KiB limit".to_owned());
    }
    if status != 200 {
        return Err(extract_http_error(status, body));
    }
    serde_json::from_slice::<HeartbeatResponse>(body)
        .map_err(|e| format!("invalid heartbeat response JSON: {e}"))
}

/// Parses an HTTP response from `DELETE /v1/heartbeat/{id}`.
pub fn parse_delete_response(status: u32, body: &[u8]) -> Result<(), String> {
    if body.len() > MAX_RESPONSE_BODY_BYTES {
        return Err("response exceeded 256 KiB limit".to_owned());
    }
    if status == 204 || status == 200 {
        return Ok(());
    }
    Err(extract_http_error(status, body))
}

/// Generates a fresh random 128-bit hex `server_id` (32 lowercase hex chars) and a random
/// secret (32 lowercase hex chars, >= 16 characters). Never log the returned secret.
pub fn generate_server_identity() -> (String, String) {
    let mut raw = [0u8; 32];
    fill_random_bytes(&mut raw);
    (hex_encode(&raw[..16]), hex_encode(&raw[16..]))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

#[cfg(windows)]
fn fill_random_bytes(dst: &mut [u8]) {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };

    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            dst.as_mut_ptr(),
            dst.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        return;
    }
    fallback_random_bytes(dst);
}

#[cfg(not(windows))]
fn fill_random_bytes(dst: &mut [u8]) {
    fallback_random_bytes(dst);
}

fn fallback_random_bytes(dst: &mut [u8]) {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let pid = u64::from(std::process::id());
    for chunk in dst.chunks_mut(8) {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(now_ns);
        h.write_u64(pid);
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        let val = h.finish().to_le_bytes();
        chunk.copy_from_slice(&val[..chunk.len()]);
    }
}

// ---------------------------------------------------------------------------
// Public Blocking Master API (WinHTTP)
// ---------------------------------------------------------------------------

/// Fetches the public server list for our [`PROTO_VERSION`] (`GET /v1/servers?proto=N`).
pub fn fetch_servers(master_url: &str) -> Result<Vec<ServerEntry>, String> {
    let parsed = parse_master_url(master_url)?;
    let path = join_url_path(&parsed.base_path, &servers_endpoint_path(u32::from(PROTO_VERSION)));
    let (status, body) = http_get(&parsed, &path)?;
    parse_server_list_response(status, &body)
}

/// Sends a server heartbeat (`POST /v1/heartbeat`) to register or refresh a hosted session.
pub fn send_heartbeat(master_url: &str, req: &HeartbeatRequest) -> Result<HeartbeatResponse, String> {
    let parsed = parse_master_url(master_url)?;
    let path = join_url_path(&parsed.base_path, heartbeat_endpoint_path());
    let json_bytes = serialize_heartbeat_request(req)?;
    let (status, body) = http_post_json(&parsed, &path, &json_bytes)?;
    parse_heartbeat_response(status, &body)
}

/// Removes a hosted session from the public list (`DELETE /v1/heartbeat/{id}`).
pub fn delete_heartbeat(master_url: &str, server_id: &str, secret: &str) -> Result<(), String> {
    let parsed = parse_master_url(master_url)?;
    let path = join_url_path(&parsed.base_path, &delete_heartbeat_endpoint_path(server_id));
    let (status, body) = http_delete(&parsed, &path, &[(SERVER_SECRET_HEADER, secret)])?;
    parse_delete_response(status, &body)
}

fn http_get(url: &ParsedHttpUrl, path: &str) -> Result<(u32, Vec<u8>), String> {
    winhttp_request("GET", url, path, &[("Accept", "application/json")], None)
}

fn http_post_json(url: &ParsedHttpUrl, path: &str, body: &[u8]) -> Result<(u32, Vec<u8>), String> {
    winhttp_request(
        "POST",
        url,
        path,
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
        ],
        Some(body),
    )
}

fn http_delete(
    url: &ParsedHttpUrl,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<(u32, Vec<u8>), String> {
    winhttp_request("DELETE", url, path, headers, None)
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

#[cfg(windows)]
fn wide_nul(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn format_winhttp_error(code: u32) -> String {
    match code {
        12002 => "timed out".to_owned(),
        12007 => "could not resolve host".to_owned(),
        12029 => "cannot connect".to_owned(),
        12030 => "connection reset".to_owned(),
        12031 => "connection closed".to_owned(),
        12152 => "invalid server response".to_owned(),
        12175 => "TLS handshake failed".to_owned(),
        12037 | 12038 | 12044 | 12045 | 12057 => "TLS certificate error".to_owned(),
        other => format!("network error ({other})"),
    }
}

#[cfg(windows)]
struct WinHttpHandle(*mut std::ffi::c_void);

#[cfg(windows)]
impl WinHttpHandle {
    fn new(raw: *mut std::ffi::c_void) -> Option<Self> {
        if raw.is_null() { None } else { Some(Self(raw)) }
    }

    fn raw(&self) -> *mut std::ffi::c_void {
        self.0
    }
}

#[cfg(windows)]
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn winhttp_request(
    method: &str,
    url: &ParsedHttpUrl,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Result<(u32, Vec<u8>), String> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, WINHTTP_QUERY_FLAG_NUMBER,
        WINHTTP_QUERY_STATUS_CODE, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetOption, WinHttpSetTimeouts,
    };

    let ua_w = wide_nul(&user_agent());
    let host_w = wide_nul(&url.host);
    let method_w = wide_nul(method);
    let path_w = wide_nul(path);

    let access_type = if is_loopback_host(&url.host) {
        WINHTTP_ACCESS_TYPE_NO_PROXY
    } else {
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
    };

    let headers_joined = if headers.is_empty() {
        String::new()
    } else {
        let mut s = String::new();
        for (i, (k, v)) in headers.iter().enumerate() {
            if i > 0 {
                s.push_str("\r\n");
            }
            s.push_str(k);
            s.push_str(": ");
            s.push_str(v);
        }
        s
    };
    let headers_w = if headers_joined.is_empty() {
        Vec::new()
    } else {
        wide_nul(&headers_joined)
    };

    unsafe {
        let h_session = WinHttpHandle::new(WinHttpOpen(
            ua_w.as_ptr(),
            access_type,
            std::ptr::null(),
            std::ptr::null(),
            0,
        ))
        .ok_or_else(|| format_winhttp_error(GetLastError()))?;

        let _ = WinHttpSetTimeouts(
            h_session.raw(),
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
            HTTP_TIMEOUT_MS,
        );

        let h_connect =
            WinHttpHandle::new(WinHttpConnect(h_session.raw(), host_w.as_ptr(), url.port, 0))
                .ok_or_else(|| format_winhttp_error(GetLastError()))?;

        let flags = if url.secure { WINHTTP_FLAG_SECURE } else { 0 };
        let h_req = WinHttpHandle::new(WinHttpOpenRequest(
            h_connect.raw(),
            method_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        ))
        .ok_or_else(|| format_winhttp_error(GetLastError()))?;

        let resp_timeout = HTTP_TIMEOUT_MS as u32;
        let _ = WinHttpSetOption(
            h_req.raw(),
            WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
            (&raw const resp_timeout).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );

        let (hdr_ptr, hdr_len) = if headers_w.is_empty() {
            (std::ptr::null(), 0u32)
        } else {
            (headers_w.as_ptr(), (headers_w.len() - 1) as u32)
        };
        let (body_ptr, body_len) = match body {
            Some(b) if !b.is_empty() => (b.as_ptr().cast::<c_void>(), b.len() as u32),
            _ => (std::ptr::null(), 0u32),
        };

        if WinHttpSendRequest(
            h_req.raw(),
            hdr_ptr,
            hdr_len,
            body_ptr,
            body_len,
            body_len,
            0,
        ) == 0
        {
            return Err(format_winhttp_error(GetLastError()));
        }

        if WinHttpReceiveResponse(h_req.raw(), std::ptr::null_mut()) == 0 {
            return Err(format_winhttp_error(GetLastError()));
        }

        let mut status_code: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            h_req.raw(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&raw mut status_code).cast::<c_void>(),
            &raw mut status_len,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(format_winhttp_error(GetLastError()));
        }

        let mut out = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let remaining_plus_one = (MAX_RESPONSE_BODY_BYTES + 1).saturating_sub(out.len());
            if remaining_plus_one == 0 {
                return Err("response exceeded 256 KiB limit".to_owned());
            }
            let to_read = chunk.len().min(remaining_plus_one) as u32;
            let mut bytes_read: u32 = 0;
            if WinHttpReadData(
                h_req.raw(),
                chunk.as_mut_ptr().cast::<c_void>(),
                to_read,
                &raw mut bytes_read,
            ) == 0
            {
                return Err(format_winhttp_error(GetLastError()));
            }
            if bytes_read == 0 {
                break;
            }
            let n = bytes_read as usize;
            if out.len() + n > MAX_RESPONSE_BODY_BYTES {
                return Err("response exceeded 256 KiB limit".to_owned());
            }
            out.extend_from_slice(&chunk[..n]);
        }

        Ok((status_code, out))
    }
}

#[cfg(not(windows))]
fn winhttp_request(
    _method: &str,
    _url: &ParsedHttpUrl,
    _path: &str,
    _headers: &[(&str, &str)],
    _body: Option<&[u8]>,
) -> Result<(u32, Vec<u8>), String> {
    Err("WinHTTP client requires Windows".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_master_urls_and_joins_paths() {
        let u = parse_master_url("https://servers.hykits.club/").unwrap();
        assert_eq!(
            u,
            ParsedHttpUrl {
                secure: true,
                host: "servers.hykits.club".into(),
                port: 443,
                base_path: String::new(),
            }
        );
        assert_eq!(
            join_url_path(&u.base_path, &servers_endpoint_path(3)),
            "/v1/servers?proto=3"
        );
        assert_eq!(
            join_url_path(&u.base_path, heartbeat_endpoint_path()),
            "/v1/heartbeat"
        );
        assert_eq!(
            join_url_path(&u.base_path, &delete_heartbeat_endpoint_path("abc123")),
            "/v1/heartbeat/abc123"
        );

        let prefixed = parse_master_url("http://127.0.0.1:21005/api/").unwrap();
        assert!(!prefixed.secure);
        assert_eq!(prefixed.host, "127.0.0.1");
        assert_eq!(prefixed.port, 21005);
        assert_eq!(prefixed.base_path, "/api");
        assert_eq!(
            join_url_path(&prefixed.base_path, "/v1/servers?proto=3"),
            "/api/v1/servers?proto=3"
        );

        let v6 = parse_master_url("http://[::1]:8080").unwrap();
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, 8080);

        for bad in [
            "",
            "servers.hykits.club",
            "ftp://servers.hykits.club",
            "https://",
            "https://servers.hykits.club:0",
            "https://user@servers.hykits.club",
            "https://bad host.example",
            "https://servers.hykits.club?x=1",
        ] {
            assert!(parse_master_url(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn builds_and_serializes_tunnel_and_direct_heartbeat_json() {
        let tunnel_req = build_heartbeat_request(HeartbeatParams {
            server_id: "0123456789abcdef0123456789abcdef",
            secret: "0123456789abcdef0123456789abcdef",
            player_name: "Tide",
            players: 3,
            max_players: 8,
            mp_version: MP_VERSION,
            proto_version: u32::from(PROTO_VERSION),
            uses_tunnel: true,
            tunnel_url: Some("https://apple-demo.trycloudflare.com"),
            server_port: 27460,
        })
        .unwrap();

        let bytes = serialize_heartbeat_request(&tunnel_req).unwrap();
        let val: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(val["server_id"], "0123456789abcdef0123456789abcdef");
        assert_eq!(val["name"], "Tide's session");
        assert_eq!(val["host_name"], "Tide");
        assert_eq!(val["players"], 3);
        assert_eq!(val["max_players"], 8);
        assert_eq!(val["mp_version"], MP_VERSION);
        assert_eq!(val["proto_version"], u32::from(PROTO_VERSION));
        assert_eq!(val["uses_tunnel"], true);
        assert_eq!(val["address"], "https://apple-demo.trycloudflare.com");
        assert!(val.get("port").is_none(), "tunnel heartbeat must omit port");

        // Tunnel on without URL yet must refuse to build.
        assert!(
            build_heartbeat_request(HeartbeatParams {
                server_id: "0123456789abcdef0123456789abcdef",
                secret: "0123456789abcdef0123456789abcdef",
                player_name: "Tide",
                players: 1,
                max_players: 8,
                mp_version: MP_VERSION,
                proto_version: u32::from(PROTO_VERSION),
                uses_tunnel: true,
                tunnel_url: None,
                server_port: 27460,
            })
            .is_err()
        );

        // Direct hosting sends uses_tunnel=false and port, omitting address so master infers IP.
        let direct_req = build_heartbeat_request(HeartbeatParams {
            server_id: "fedcba9876543210fedcba9876543210",
            secret: "abcdef0123456789abcdef0123456789",
            player_name: "Alex",
            players: 2,
            max_players: 16,
            mp_version: MP_VERSION,
            proto_version: u32::from(PROTO_VERSION),
            uses_tunnel: false,
            tunnel_url: None,
            server_port: 27460,
        })
        .unwrap();
        let direct_bytes = serialize_heartbeat_request(&direct_req).unwrap();
        let dval: serde_json::Value = serde_json::from_slice(&direct_bytes).unwrap();
        assert_eq!(dval["uses_tunnel"], false);
        assert_eq!(dval["port"], 27460);
        assert!(
            dval.get("address").is_none(),
            "direct heartbeat must omit address so master resolves client IP"
        );
    }

    #[test]
    fn sanitizes_names_and_cuts_session_name_on_char_boundary() {
        assert_eq!(format_session_name("Tide"), "Tide's session");
        assert_eq!(format_session_name("  \n\t\r  "), "Player's session");

        // Long ASCII name cut to 32 chars.
        let long_name = "VeryLongPlayerNameThatExceedsTheLimit";
        let sess = format_session_name(long_name);
        assert!(sess.chars().count() <= 32);
        assert_eq!(sess.chars().count(), 32);

        // Multi-byte UTF-8 name cut safely on a char boundary without panicking.
        let multi = "é".repeat(25);
        let sess_u = format_session_name(&multi);
        assert_eq!(sess_u.chars().count(), 32);
        assert!(sess_u.ends_with("'s sess"), "{sess_u}");

        // Control chars and bidi overrides stripped from untrusted names.
        let dirty = "Bad\x00\n\r\t\u{202E}Host\x1b[31m";
        assert_eq!(sanitize_display_text(dirty, 32), "BadHost[31m");

        // Untrusted long name cut to 32 chars.
        let huge = "🦀".repeat(50);
        assert_eq!(sanitize_display_text(&huge, 32).chars().count(), 32);
    }

    #[test]
    fn parses_responses_and_rejects_garbage_and_oversized_bodies() {
        let ok_json = br#"{
            "servers": [
                {
                    "server_id": "0123456789abcdef0123456789abcdef",
                    "name": "Tide's session",
                    "host_name": "Tide",
                    "players": 3,
                    "max_players": 8,
                    "mp_version": "1.0.1",
                    "proto_version": 3,
                    "address": "https://swift-apple.trycloudflare.com",
                    "uses_tunnel": true,
                    "last_seen": 1700000000
                }
            ],
            "server_time": 1700000010,
            "count": 1
        }"#;
        let servers = parse_server_list_response(200, ok_json).unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "Tide's session");
        assert_eq!(servers[0].players, 3);
        assert_eq!(servers[0].max_players, 8);

        // Garbage JSON and raw binary never panic.
        assert!(parse_server_list_response(200, b"not json at all").is_err());
        assert!(parse_server_list_response(200, &[0xFF, 0xFE, 0x00, 0x01]).is_err());
        assert!(parse_heartbeat_response(200, b"{truncated").is_err());

        // Oversized body (> 256 KiB) rejected cleanly without parsing.
        let oversized = vec![b' '; MAX_RESPONSE_BODY_BYTES + 1];
        let err = parse_server_list_response(200, &oversized).unwrap_err();
        assert!(err.contains("256 KiB"), "{err}");
        assert!(parse_heartbeat_response(200, &oversized).is_err());
        assert!(parse_delete_response(204, &oversized).is_err());

        // Non-200 surfaces master's JSON error field when present.
        let err_json = br#"{"error":"heartbeat sent too soon for this server_id"}"#;
        let msg = parse_heartbeat_response(429, err_json).unwrap_err();
        assert!(msg.contains("429") && msg.contains("too soon"), "{msg}");

        // Delete accepts 204 and rejects 403.
        assert!(parse_delete_response(204, b"").is_ok());
        assert!(parse_delete_response(403, br#"{"error":"server secret mismatch"}"#).is_err());
    }

    #[test]
    fn generates_valid_unique_server_identities() {
        let (id1, sec1) = generate_server_identity();
        let (id2, sec2) = generate_server_identity();
        assert_eq!(id1.len(), 32);
        assert!(id1.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(sec1.len() >= 16);
        assert!(sec1.bytes().all(|b| b.is_ascii_graphic()));
        assert_ne!(id1, id2);
        assert_ne!(sec1, sec2);
        assert_ne!(id1, sec1);
        assert_eq!(user_agent(), format!("GotTwoApplesMP/{MP_VERSION}"));
    }

    #[cfg(windows)]
    #[test]
    fn winhttp_roundtrip_against_real_gottwoapples_master_router() {
        use std::net::SocketAddr;
        use std::sync::Arc;

        use gottwoapples_master::{AppState, Config, SystemClock, build_router};

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build tokio runtime");

        let (addr, shutdown_tx, server_handle) = rt.block_on(async {
            let listener = if let Ok(base_str) = std::env::var("HANGAR_PORT_BASE") {
                let base: u16 = base_str.parse().unwrap_or(0);
                let mut bound = None;
                for offset in 0..20u16 {
                    if let Ok(l) =
                        tokio::net::TcpListener::bind(("127.0.0.1", base + offset)).await
                    {
                        bound = Some(l);
                        break;
                    }
                }
                bound.expect("bind port in HANGAR_PORT_BASE range")
            } else {
                tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap()
            };
            let addr = listener.local_addr().unwrap();
            let state = AppState::new(Config::default(), Arc::new(SystemClock::new()));
            let router = build_router(state);
            let (tx, rx) = tokio::sync::oneshot::channel::<()>();
            let handle = tokio::spawn(async move {
                axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
            });
            (addr, tx, handle)
        });

        let master_url = format!("http://127.0.0.1:{}", addr.port());

        // 1. Initially empty.
        let initial = fetch_servers(&master_url).expect("fetch initial empty list");
        assert!(initial.is_empty());

        // 2. Register a tunnel server and a direct server via real WinHTTP POST.
        let (id1, sec1) = generate_server_identity();
        let req1 = build_heartbeat_request(HeartbeatParams {
            server_id: &id1,
            secret: &sec1,
            player_name: "Tide",
            players: 3,
            max_players: 8,
            mp_version: MP_VERSION,
            proto_version: u32::from(PROTO_VERSION),
            uses_tunnel: true,
            tunnel_url: Some("https://swift-apple-99.trycloudflare.com"),
            server_port: 27460,
        })
        .unwrap();
        let hb1 = send_heartbeat(&master_url, &req1).expect("POST tunnel heartbeat");
        assert!(hb1.created);
        assert_eq!(hb1.address, "https://swift-apple-99.trycloudflare.com");

        let (id2, sec2) = generate_server_identity();
        let req2 = build_heartbeat_request(HeartbeatParams {
            server_id: &id2,
            secret: &sec2,
            player_name: "Alex",
            players: 1,
            max_players: 4,
            mp_version: MP_VERSION,
            proto_version: u32::from(PROTO_VERSION),
            uses_tunnel: false,
            tunnel_url: None,
            server_port: 27461,
        })
        .unwrap();
        let hb2 = send_heartbeat(&master_url, &req2).expect("POST direct heartbeat");
        assert!(hb2.created);
        assert_eq!(hb2.address, "127.0.0.1:27461");

        // 3. GET /v1/servers?proto=<PROTO_VERSION> returns both in master's sort order (players desc).
        let listed = fetch_servers(&master_url).expect("GET /v1/servers");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].server_id, id1);
        assert_eq!(listed[0].name, "Tide's session");
        assert_eq!(listed[0].players, 3);
        assert_eq!(listed[1].server_id, id2);
        assert_eq!(listed[1].address, "127.0.0.1:27461");

        // 4. DELETE with wrong secret fails with 403; DELETE with right secret removes entry.
        assert!(delete_heartbeat(&master_url, &id1, "wrong-secret-0000").is_err());
        delete_heartbeat(&master_url, &id1, &sec1).expect("DELETE server 1");
        let after_del = fetch_servers(&master_url).expect("GET after delete");
        assert_eq!(after_del.len(), 1);
        assert_eq!(after_del[0].server_id, id2);

        delete_heartbeat(&master_url, &id2, &sec2).expect("DELETE server 2");
        assert!(fetch_servers(&master_url).unwrap().is_empty());

        let _ = shutdown_tx.send(());
        rt.block_on(async {
            let _ = server_handle.await;
        });
    }

    #[cfg(windows)]
    #[test]
    fn winhttp_rejects_oversized_response_body_cleanly() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = if let Ok(base_str) = std::env::var("HANGAR_PORT_BASE") {
            let base: u16 = base_str.parse().unwrap_or(0);
            let mut bound = None;
            for offset in 0..20u16 {
                if let Ok(l) = TcpListener::bind(("127.0.0.1", base + offset)) {
                    bound = Some(l);
                    break;
                }
            }
            bound.expect("bind port in HANGAR_PORT_BASE range")
        } else {
            TcpListener::bind("127.0.0.1:0").unwrap()
        };
        let port = listener.local_addr().unwrap().port();

        let srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let big = vec![b'A'; MAX_RESPONSE_BODY_BYTES + 4096];
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    big.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&big);
            }
        });

        let url = format!("http://127.0.0.1:{port}");
        let err = fetch_servers(&url).expect_err("oversized HTTP response must return Err");
        assert!(err.contains("256 KiB"), "unexpected error: {err}");
        let _ = srv.join();
    }

    /// Live HTTPS check against the real list service (needs internet):
    /// `cargo test --release -p gottwoapples-mp live_master -- --ignored`
    #[test]
    #[ignore = "needs internet and the live list service"]
    fn live_master_list_is_reachable_over_https() {
        let servers = fetch_servers(crate::config::DEFAULT_MASTER_URL)
            .expect("live server list must answer over HTTPS");
        eprintln!("live list: {} server(s)", servers.len());
    }
}
