// SPDX-License-Identifier: GPL-3.0-or-later
//! Axum HTTP router, handlers, and trusted-proxy client IP extraction.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use serde::Deserialize;

use crate::clock::Clock;
use crate::config::{Config, TrustedProxy, canonicalize_ip};
use crate::model::{
    ErrorResponse, HealthResponse, HeartbeatRequest, HeartbeatResponse, ServerListResponse,
    validate_heartbeat, validate_server_id,
};
use crate::rate_limit::IpRateLimiter;
use crate::store::{RemoveError, ServerStore, StoreLimits, UpsertError};

/// Maximum accepted JSON request body size (4 KiB).
pub const MAX_BODY_BYTES: usize = 4 * 1024;
/// Header name carrying the server secret for `DELETE /v1/heartbeat/{server_id}`.
pub const SERVER_SECRET_HEADER: &str = "x-server-secret";

/// Shared application state for the HTTP router.
pub struct AppState {
    pub config: Config,
    pub clock: Arc<dyn Clock>,
    pub store: ServerStore,
    pub list_limiter: IpRateLimiter,
    pub heartbeat_ip_limiter: IpRateLimiter,
    pub delete_ip_limiter: IpRateLimiter,
    start_mono_ms: u64,
}

impl AppState {
    pub fn new(config: Config, clock: Arc<dyn Clock>) -> Arc<Self> {
        let store = ServerStore::new(StoreLimits {
            entry_ttl_ms: config.entry_ttl_secs.saturating_mul(1_000),
            max_servers: config.max_servers,
            max_servers_per_ip: config.max_servers_per_ip,
            heartbeat_min_interval_ms: config.heartbeat_min_interval_secs.saturating_mul(1_000),
        });

        let list_limiter = IpRateLimiter::per_minute(config.list_rate_per_min, config.list_burst);
        // Allow bursts large enough for a legitimate host registering up to `max_servers_per_ip`
        // servers at startup, while stopping request floods from a single IP.
        let hb_burst = u32::try_from(config.max_servers_per_ip.saturating_add(5))
            .unwrap_or(25)
            .max(25);
        let hb_rate_per_min = hb_burst.saturating_mul(4).max(120);
        let heartbeat_ip_limiter = IpRateLimiter::per_minute(hb_rate_per_min, hb_burst);
        let delete_ip_limiter = IpRateLimiter::per_minute(60, 20);
        let start_mono_ms = clock.monotonic_ms();

        Arc::new(Self {
            config,
            clock,
            store,
            list_limiter,
            heartbeat_ip_limiter,
            delete_ip_limiter,
            start_mono_ms,
        })
    }

    /// Reclaim expired server entries and stale rate-limiter IP buckets.
    pub fn sweep(&self) -> usize {
        let removed = self.store.purge_expired(self.clock.as_ref());
        self.list_limiter.prune_stale(self.clock.as_ref());
        self.heartbeat_ip_limiter.prune_stale(self.clock.as_ref());
        self.delete_ip_limiter.prune_stale(self.clock.as_ref());
        removed
    }
}

/// Build the Axum [`Router`] with all routes and body size limits.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/v1/heartbeat", post(post_heartbeat))
        .route("/v1/heartbeat/{server_id}", delete(delete_heartbeat))
        .route("/v1/servers", get(get_servers))
        .route("/healthz", get(get_healthz))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    proto: Option<u32>,
}

async fn post_heartbeat(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<HeartbeatRequest>,
) -> Response {
    let client_ip = resolve_client_ip(peer.ip(), &headers, &state.config.trusted_proxy);

    if let Err(retry_after) = state
        .heartbeat_ip_limiter
        .check(client_ip, state.clock.as_ref())
    {
        return rate_limited_response("too many heartbeat requests from this IP", retry_after);
    }

    let validated = match validate_heartbeat(&req, client_ip, state.config.max_players_limit) {
        Ok(v) => v,
        Err(msg) => return error_response(StatusCode::BAD_REQUEST, msg),
    };

    match state
        .store
        .upsert(validated, client_ip, state.clock.as_ref())
    {
        Ok(outcome) => (
            StatusCode::OK,
            Json(HeartbeatResponse {
                server_id: outcome.server_id,
                address: outcome.address,
                last_seen: outcome.last_seen,
                expires_in_secs: state.config.entry_ttl_secs,
                created: outcome.created,
            }),
        )
            .into_response(),
        Err(UpsertError::SecretMismatch) => {
            error_response(StatusCode::FORBIDDEN, "server secret mismatch")
        }
        Err(UpsertError::TooFrequent { retry_after_secs }) => rate_limited_response(
            "heartbeat sent too soon for this server_id",
            retry_after_secs,
        ),
        Err(UpsertError::IpLimitReached { max_per_ip }) => error_response(
            StatusCode::TOO_MANY_REQUESTS,
            format!("IP has reached the maximum of {max_per_ip} active servers"),
        ),
        Err(UpsertError::GlobalLimitReached { max_servers }) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("server list is at capacity ({max_servers} servers)"),
        ),
    }
}

async fn delete_heartbeat(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(raw_server_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let client_ip = resolve_client_ip(peer.ip(), &headers, &state.config.trusted_proxy);

    if let Err(retry_after) = state
        .delete_ip_limiter
        .check(client_ip, state.clock.as_ref())
    {
        return rate_limited_response("too many remove requests from this IP", retry_after);
    }

    let server_id = match validate_server_id(&raw_server_id) {
        Ok(id) => id,
        Err(msg) => return error_response(StatusCode::BAD_REQUEST, msg),
    };

    let Some(secret) = extract_secret_header(&headers) else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "missing X-Server-Secret header",
        );
    };

    match state
        .store
        .remove(&server_id, secret, state.clock.as_ref())
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(RemoveError::NotFound) => error_response(StatusCode::NOT_FOUND, "server not found"),
        Err(RemoveError::SecretMismatch) => {
            error_response(StatusCode::FORBIDDEN, "server secret mismatch")
        }
    }
}

async fn get_servers(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Response {
    let client_ip = resolve_client_ip(peer.ip(), &headers, &state.config.trusted_proxy);

    if let Err(retry_after) = state.list_limiter.check(client_ip, state.clock.as_ref()) {
        return rate_limited_response("too many server list requests from this IP", retry_after);
    }

    let servers = state.store.list(query.proto, state.clock.as_ref());
    let count = servers.len();
    let body = ServerListResponse {
        servers,
        server_time: state.clock.now_unix_secs(),
        count,
    };

    let mut resp = (StatusCode::OK, Json(body)).into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn get_healthz(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let active_servers = state.store.active_count(state.clock.as_ref());
    let uptime_secs = state
        .clock
        .monotonic_ms()
        .saturating_sub(state.start_mono_ms)
        / 1_000;
    (
        StatusCode::OK,
        Json(HealthResponse {
            status: "ok".to_string(),
            active_servers,
            uptime_secs,
        }),
    )
}

fn extract_secret_header(headers: &HeaderMap) -> Option<&str> {
    if let Some(val) = headers
        .get(SERVER_SECRET_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }

    if let Some(auth) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        let trimmed = auth.trim();
        if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
            let token = trimmed[7..].trim();
            if !token.is_empty() {
                return Some(token);
            }
        }
    }

    None
}

/// Determine the effective client IP from the TCP peer and (only when trusted) `X-Forwarded-For`.
///
/// Walks `X-Forwarded-For` right-to-left so a spoofed leftmost header cannot override
/// the real client IP appended by the reverse proxy.
pub fn resolve_client_ip(
    peer_ip: IpAddr,
    headers: &HeaderMap,
    trusted_proxy: &TrustedProxy,
) -> IpAddr {
    let peer = canonicalize_ip(peer_ip);
    if !trusted_proxy.trusts(peer) {
        return peer;
    }

    let mut hops: Vec<&str> = Vec::new();
    for val in headers.get_all("x-forwarded-for") {
        let Ok(s) = val.to_str() else {
            return peer;
        };
        for part in s.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                hops.push(trimmed);
            }
        }
    }

    if hops.is_empty() {
        return peer;
    }

    if matches!(trusted_proxy, TrustedProxy::Any) {
        return hops
            .last()
            .and_then(|s| s.parse::<IpAddr>().ok())
            .map(canonicalize_ip)
            .unwrap_or(peer);
    }

    for hop in hops.iter().rev() {
        let Ok(ip) = hop.parse::<IpAddr>() else {
            return peer;
        };
        let ip = canonicalize_ip(ip);
        if !trusted_proxy.trusts(ip) {
            return ip;
        }
    }

    peer
}

fn error_response(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorResponse { error: msg.into() })).into_response()
}

fn rate_limited_response(msg: impl Into<String>, retry_after_secs: u64) -> Response {
    let mut resp = error_response(StatusCode::TOO_MANY_REQUESTS, msg);
    if let Ok(val) = HeaderValue::from_str(&retry_after_secs.max(1).to_string()) {
        resp.headers_mut().insert(RETRY_AFTER, val);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xff(val: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_str(val).unwrap());
        h
    }

    #[test]
    fn xff_ignored_when_trusted_proxy_disabled() {
        let peer: IpAddr = "127.0.0.1".parse().unwrap();
        let headers = xff("203.0.113.99");
        assert_eq!(resolve_client_ip(peer, &headers, &TrustedProxy::None), peer);
    }

    #[test]
    fn xff_ignored_from_untrusted_peer() {
        let peer: IpAddr = "198.51.100.5".parse().unwrap();
        let proxy = TrustedProxy::parse("127.0.0.1").unwrap();
        let headers = xff("203.0.113.99");
        assert_eq!(resolve_client_ip(peer, &headers, &proxy), peer);
    }

    #[test]
    fn xff_picks_rightmost_untrusted_ignoring_spoofed_left() {
        let peer: IpAddr = "127.0.0.1".parse().unwrap();
        let proxy = TrustedProxy::parse("127.0.0.1,10.0.0.1").unwrap();
        // Client spoofed 1.2.3.4; real client is 203.0.113.55; upstream trusted proxy is 10.0.0.1.
        let headers = xff("1.2.3.4, 203.0.113.55, 10.0.0.1");
        assert_eq!(
            resolve_client_ip(peer, &headers, &proxy),
            "203.0.113.55".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn xff_any_uses_rightmost_hop() {
        let peer: IpAddr = "172.18.0.2".parse().unwrap();
        let headers = xff("1.2.3.4, 198.51.100.77");
        assert_eq!(
            resolve_client_ip(peer, &headers, &TrustedProxy::Any),
            "198.51.100.77".parse::<IpAddr>().unwrap()
        );
    }
}
