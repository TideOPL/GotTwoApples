// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for `gottwoapples-master` HTTP API using `MockClock`.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

use gottwoapples_master::http::SERVER_SECRET_HEADER;
use gottwoapples_master::model::{HealthResponse, HeartbeatResponse, ServerListResponse};
use gottwoapples_master::{AppState, Config, MockClock, TrustedProxy, build_router};

fn make_app(config: Config) -> (Router, Arc<MockClock>, Arc<AppState>) {
    let clock = Arc::new(MockClock::new(1_700_000_000));
    let state = AppState::new(config, clock.clone());
    let router = build_router(state.clone());
    (router, clock, state)
}

fn server_id(n: u32) -> String {
    format!("{n:032x}")
}

fn sample_heartbeat(id: &str, secret: &str) -> Value {
    json!({
        "server_id": id,
        "secret": secret,
        "name": "Los Santos Free Roam",
        "host_name": "Franklin",
        "players": 4,
        "max_players": 16,
        "mp_version": "1.0.0",
        "proto_version": 3,
        "address": "https://bright-apple-1234.trycloudflare.com",
        "uses_tunnel": true,
        "region": "US-East"
    })
}

async fn send_req(
    router: &Router,
    method: Method,
    uri: &str,
    peer_ip: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req_body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let mut req = builder.body(req_body).unwrap();
    let peer: SocketAddr = SocketAddr::new(peer_ip.parse::<IpAddr>().unwrap(), 41234);
    req.extensions_mut().insert(ConnectInfo(peer));

    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (status, resp_headers, bytes.to_vec())
}

#[tokio::test]
async fn heartbeat_create_update_and_expire() {
    let (app, clock, _) = make_app(Config::default());
    let id = server_id(1);
    let secret = "supersecret-token-01";

    // Create
    let (status, _, body) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.10",
        &[],
        Some(sample_heartbeat(&id, secret)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let hb_resp: HeartbeatResponse = serde_json::from_slice(&body).unwrap();
    assert!(hb_resp.created);
    assert_eq!(hb_resp.server_id, id);
    assert_eq!(hb_resp.last_seen, 1_700_000_000);
    assert_eq!(hb_resp.expires_in_secs, 90);
    // Secret must never appear in response payload.
    assert!(!String::from_utf8_lossy(&body).contains(secret));

    // Still present at +89 s
    clock.advance_secs(89);
    let (status, headers, body) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    assert!(!String::from_utf8_lossy(&body).contains(secret));
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.count, 1);
    assert_eq!(list.servers[0].players, 4);
    assert_eq!(list.servers[0].last_seen, 1_700_000_000);

    // Refresh at +89 s with updated player count & name
    let mut updated = sample_heartbeat(&id, secret);
    updated["players"] = json!(12);
    updated["name"] = json!("Updated Lobby");
    let (status, _, body) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.10",
        &[],
        Some(updated),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let hb_resp: HeartbeatResponse = serde_json::from_slice(&body).unwrap();
    assert!(!hb_resp.created);
    assert_eq!(hb_resp.last_seen, 1_700_000_089);

    // Check list reflects update
    let (status, _, body) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.count, 1);
    assert_eq!(list.servers[0].players, 12);
    assert_eq!(list.servers[0].name, "Updated Lobby");
    assert_eq!(list.servers[0].last_seen, 1_700_000_089);

    // Expire after 90 s of silence
    clock.advance_secs(90);
    let (status, _, body) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.count, 0);

    // Healthz reports 0 active servers and accurate uptime
    let (status, _, body) =
        send_req(&app, Method::GET, "/healthz", "127.0.0.1", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let health: HealthResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(health.status, "ok");
    assert_eq!(health.active_servers, 0);
    assert_eq!(health.uptime_secs, 179);
}

#[tokio::test]
async fn secret_mismatch_and_delete() {
    let (app, clock, _) = make_app(Config::default());
    let id = server_id(2);
    let secret = "correct-secret-99";

    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.20",
        &[],
        Some(sample_heartbeat(&id, secret)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    clock.advance_secs(30);

    // Heartbeat with wrong secret is rejected with 403 and does not mutate entry
    let mut wrong_hb = sample_heartbeat(&id, "wrong-secret-9999");
    wrong_hb["name"] = json!("Hijacked");
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.99",
        &[],
        Some(wrong_hb),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Delete without secret header -> 401
    let (status, _, _) = send_req(
        &app,
        Method::DELETE,
        &format!("/v1/heartbeat/{id}"),
        "203.0.113.20",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Delete with wrong secret -> 403
    let (status, _, _) = send_req(
        &app,
        Method::DELETE,
        &format!("/v1/heartbeat/{id}"),
        "203.0.113.20",
        &[(SERVER_SECRET_HEADER, "wrong-secret-9999")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Entry still intact with original name
    let (_, _, body) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.count, 1);
    assert_eq!(list.servers[0].name, "Los Santos Free Roam");

    // Delete with correct secret -> 204
    let (status, _, _) = send_req(
        &app,
        Method::DELETE,
        &format!("/v1/heartbeat/{id}"),
        "203.0.113.20",
        &[(SERVER_SECRET_HEADER, secret)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Immediately gone from /v1/servers
    let (_, _, body) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.count, 0);

    // Second delete -> 404
    let (status, _, _) = send_req(
        &app,
        Method::DELETE,
        &format!("/v1/heartbeat/{id}"),
        "203.0.113.20",
        &[(SERVER_SECRET_HEADER, secret)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn direct_address_fallback_and_trusted_proxy() {
    // 1) Without TRUSTED_PROXY, X-Forwarded-For must be ignored.
    let (app, _, _) = make_app(Config::default());
    let mut hb = json!({
        "server_id": server_id(10),
        "secret": "direct-secret-10",
        "name": "Direct Host",
        "host_name": "Trevor",
        "players": 1,
        "max_players": 8,
        "mp_version": "1.0.0",
        "proto_version": 3,
        "port": 27015,
        "uses_tunnel": false
    });
    let (status, _, body) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.42",
        &[("x-forwarded-for", "198.51.100.7")],
        Some(hb.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let resp: HeartbeatResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(resp.address, "203.0.113.42:27015");

    // 2) With TRUSTED_PROXY=127.0.0.1, honour rightmost untrusted X-Forwarded-For.
    let cfg = Config {
        trusted_proxy: TrustedProxy::parse("127.0.0.1").unwrap(),
        ..Config::default()
    };
    let (app, _, _) = make_app(cfg);
    hb["server_id"] = json!(server_id(11));
    let (status, _, body) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "127.0.0.1",
        &[("x-forwarded-for", "1.2.3.4, 198.51.100.7")],
        Some(hb),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let resp: HeartbeatResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(resp.address, "198.51.100.7:27015");
}

#[tokio::test]
async fn validation_rejects_bad_inputs() {
    let (app, _, _) = make_app(Config::default());
    let base = sample_heartbeat(&server_id(20), "valid-secret-20");

    let invalid_cases: Vec<(&str, Value)> = vec![
        ("name > 32 chars", {
            let mut v = base.clone();
            v["name"] = json!("A".repeat(33));
            v
        }),
        ("name control char", {
            let mut v = base.clone();
            v["name"] = json!("Bad\nName");
            v
        }),
        ("host_name empty", {
            let mut v = base.clone();
            v["host_name"] = json!("   ");
            v
        }),
        ("players > max_players", {
            let mut v = base.clone();
            v["players"] = json!(17);
            v["max_players"] = json!(16);
            v
        }),
        ("max_players > 64", {
            let mut v = base.clone();
            v["players"] = json!(1);
            v["max_players"] = json!(65);
            v
        }),
        ("max_players == 0", {
            let mut v = base.clone();
            v["players"] = json!(0);
            v["max_players"] = json!(0);
            v
        }),
        ("proto_version == 0", {
            let mut v = base.clone();
            v["proto_version"] = json!(0);
            v
        }),
        ("bad server_id", {
            let mut v = base.clone();
            v["server_id"] = json!("not-hex");
            v
        }),
        ("short secret", {
            let mut v = base.clone();
            v["secret"] = json!("tiny");
            v
        }),
        ("http tunnel URL", {
            let mut v = base.clone();
            v["address"] = json!("http://abc.trycloudflare.com");
            v
        }),
        ("non-trycloudflare URL", {
            let mut v = base.clone();
            v["address"] = json!("https://evil.example.com");
            v
        }),
        ("tunnel with ip:port", {
            let mut v = base.clone();
            v["uses_tunnel"] = json!(true);
            v["address"] = json!("203.0.113.5:27015");
            v
        }),
        ("direct with tunnel URL", {
            let mut v = base.clone();
            v["uses_tunnel"] = json!(false);
            v["address"] = json!("https://abc.trycloudflare.com");
            v
        }),
        ("direct missing address and port", {
            let mut v = base.clone();
            v["uses_tunnel"] = json!(false);
            v["address"] = Value::Null;
            v
        }),
    ];

    for (label, payload) in invalid_cases {
        let (status, _, _) = send_req(
            &app,
            Method::POST,
            "/v1/heartbeat",
            "203.0.113.50",
            &[],
            Some(payload),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "case '{label}' should return 400"
        );
    }

    // Oversized body (> 4 KiB) is rejected with 413 Payload Too Large.
    let mut huge = base;
    huge["region"] = json!("X".repeat(8192));
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.51",
        &[],
        Some(huge),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn rate_limits_and_capacity_caps() {
    // 1) Per-server_id heartbeat interval (10 s)
    let (app, clock, _) = make_app(Config::default());
    let id = server_id(30);
    let hb = sample_heartbeat(&id, "secret-rate-30");

    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.60",
        &[],
        Some(hb.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    clock.advance_secs(5);
    let (status, headers, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.60",
        &[],
        Some(hb.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.get(header::RETRY_AFTER).is_some());

    clock.advance_secs(5);
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.60",
        &[],
        Some(hb),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 2) Max servers per IP (default 20)
    let (app, _, _) = make_app(Config::default());
    for i in 1..=20u32 {
        let (status, _, _) = send_req(
            &app,
            Method::POST,
            "/v1/heartbeat",
            "203.0.113.61",
            &[],
            Some(sample_heartbeat(&server_id(100 + i), "secret-per-ip-01")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "server #{i} should succeed");
    }
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.61",
        &[],
        Some(sample_heartbeat(&server_id(121), "secret-per-ip-01")),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

    // Different IP still succeeds
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.62",
        &[],
        Some(sample_heartbeat(&server_id(121), "secret-per-ip-01")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 3) Global server cap (configure small cap = 2)
    let cfg = Config {
        max_servers: 2,
        ..Config::default()
    };
    let (app, clock, _) = make_app(cfg);
    for i in 1..=2u32 {
        let (status, _, _) = send_req(
            &app,
            Method::POST,
            "/v1/heartbeat",
            &format!("203.0.113.{}", 70 + i),
            &[],
            Some(sample_heartbeat(&server_id(200 + i), "secret-global-01")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    // 3rd distinct server rejected with 503
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.73",
        &[],
        Some(sample_heartbeat(&server_id(203), "secret-global-01")),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // Refreshing an existing server still works even at capacity
    clock.advance_secs(15);
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.71",
        &[],
        Some(sample_heartbeat(&server_id(201), "secret-global-01")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 4) GET /v1/servers rate limit per IP
    let cfg = Config {
        list_rate_per_min: 60,
        list_burst: 3,
        ..Config::default()
    };
    let (app, clock, _) = make_app(cfg);
    for _ in 0..3 {
        let (status, _, _) =
            send_req(&app, Method::GET, "/v1/servers", "198.51.100.80", &[], None).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, headers, _) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.80", &[], None).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.get(header::RETRY_AFTER).is_some());

    clock.advance_secs(1);
    let (status, _, _) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.80", &[], None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn list_filtering_and_sorting() {
    let (app, _, _) = make_app(Config::default());

    let entries = [
        (server_id(301), "zeta drift", 5u16, 3u32),
        (server_id(302), "Alpha Cruise", 5, 3),
        (server_id(303), "Bravo Heists", 12, 3),
        (server_id(304), "Legacy v2 Room", 20, 2),
        (server_id(305), "Empty Sandbox", 0, 3),
    ];

    for (idx, (id, name, players, proto)) in entries.iter().enumerate() {
        let mut hb = sample_heartbeat(id, "sort-secret-001");
        hb["name"] = json!(name);
        hb["players"] = json!(players);
        hb["max_players"] = json!(32);
        hb["proto_version"] = json!(proto);
        let (status, _, _) = send_req(
            &app,
            Method::POST,
            "/v1/heartbeat",
            &format!("203.0.113.{}", 100 + idx),
            &[],
            Some(hb),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    // Filtered to proto=3: Bravo Heists (12), Alpha Cruise (5), zeta drift (5), Empty Sandbox (0)
    let (status, _, body) = send_req(
        &app,
        Method::GET,
        "/v1/servers?proto=3",
        "198.51.100.1",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    let names: Vec<&str> = list.servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["Bravo Heists", "Alpha Cruise", "zeta drift", "Empty Sandbox"]
    );

    // Unfiltered includes Legacy v2 Room at the top (20 players)
    let (status, _, body) = send_req(
        &app,
        Method::GET,
        "/v1/servers",
        "198.51.100.1",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    let names: Vec<&str> = list.servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "Legacy v2 Room",
            "Bravo Heists",
            "Alpha Cruise",
            "zeta drift",
            "Empty Sandbox"
        ]
    );
}

#[tokio::test]
async fn live_tcp_healthz_smoke_test() {
    use std::io::{Read, Write};
    use tokio::net::TcpListener;

    // Respect HANGAR_PORT_BASE..+19 when set; otherwise use ephemeral port 0.
    let listener = if let Ok(base_str) = std::env::var("HANGAR_PORT_BASE") {
        let base: u16 = base_str.parse().unwrap_or(0);
        let mut bound = None;
        for offset in 0..20u16 {
            if let Ok(l) = TcpListener::bind(("127.0.0.1", base + offset)).await {
                bound = Some(l);
                break;
            }
        }
        bound.expect("failed to bind a port in HANGAR_PORT_BASE range")
    } else {
        TcpListener::bind("127.0.0.1:0").await.unwrap()
    };

    let addr = listener.local_addr().unwrap();
    let (app, _, _) = make_app(Config::default());

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });

    let response = tokio::task::spawn_blocking(move || {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut buf = String::new();
        stream.read_to_string(&mut buf).unwrap();
        buf
    })
    .await
    .unwrap();

    assert!(
        response.starts_with("HTTP/1.1 200 OK"),
        "unexpected response: {response}"
    );
    assert!(response.contains("\"status\":\"ok\""));

    let _ = tx.send(());
    server.await.unwrap();
}
