// SPDX-License-Identifier: GPL-3.0-or-later
//! Headless (no-game) end-to-end integration tests for `gottwoapples-mp`:
//! - In-process `mp-server` + two headless `mp` clients over UDP (connect, roster + ping,
//!   `PlayerState` exchange through bounded queues, `SyncModule` dispatch, clean leave).
//! - End-to-end WebSocket (`ws://`) client through `mp-server`'s RFC 6455 WS bridge (no real
//!   `cloudflared`).
//! - Version mismatch reject message propagation.
//! - Connection timeout and server-shutdown / lost-connection detection.
//! - Bounded queue backpressure (drop oldest state, never block game thread).

use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gottwoapples_game::budget::FrameBudget;
use gottwoapples_game::rva::RvaTable;
use gottwoapples_mp_proto::{PlayerState, PlayerStateMsg};
use gottwoapples_mp_server::{Config as ServerConfig, start as start_server};
use tempfile::tempdir;

use crate::driver::SessionDriver;
use crate::logger::LogHandle;
use crate::net::{InboundMsg, NetClient, NetConfig, NetQueues, OutboundState};
use crate::profiler::MpProfiler;
use crate::session::{SessionState, parse_join_target};
use crate::sync::presence::PresenceModule;
use crate::sync::{SyncModule, SyncRegistry};

static PORT_CURSOR: AtomicU16 = AtomicU16::new(0);

/// Allocates a test port strictly inside `HANGAR_PORT_BASE..HANGAR_PORT_BASE + HANGAR_PORT_COUNT`
/// (falling back to `0` when the environment variables are not set).
fn alloc_test_port() -> u16 {
    let Ok(base_s) = std::env::var("HANGAR_PORT_BASE") else {
        return 0;
    };
    let Ok(base) = base_s.parse::<u16>() else {
        return 0;
    };
    let count = std::env::var("HANGAR_PORT_COUNT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&c| c > 0)
        .unwrap_or(20);
    let offset = PORT_CURSOR.fetch_add(1, Ordering::Relaxed) % count;
    base + offset
}

struct StateCaptureModule {
    received_players: Arc<Mutex<Vec<PlayerStateMsg>>>,
}

impl SyncModule for StateCaptureModule {
    fn name(&self) -> &'static str {
        "capture"
    }

    fn on_message(&mut self, msg: &InboundMsg) {
        if let InboundMsg::PlayerState { msg, .. } = msg {
            self.received_players.lock().unwrap().push(*msg);
        }
    }
}

struct HeadlessClient {
    net: Option<NetClient>,
    driver: SessionDriver,
    captured: Arc<Mutex<Vec<PlayerStateMsg>>>,
    rvas: RvaTable,
}

impl HeadlessClient {
    fn connect(
        addr: &str,
        name: &str,
        cfg: NetConfig,
        is_hosting: bool,
        profiler: Option<&'static MpProfiler>,
    ) -> Self {
        let target = parse_join_target(addr).expect("parse target");
        let display = target.display().to_owned();
        let net = NetClient::connect(target, name.to_owned(), cfg, None, profiler)
            .expect("NetClient::connect");

        let captured = Arc::new(Mutex::new(Vec::new()));
        let mods: Vec<Box<dyn SyncModule>> = vec![
            Box::new(PresenceModule::new(None)),
            Box::new(StateCaptureModule {
                received_players: Arc::clone(&captured),
            }),
        ];
        let registry = SyncRegistry::new(mods, None);
        let mut driver = SessionDriver::new(registry, None);
        driver.attach_direct(Arc::clone(net.queues()), display, name, is_hosting);

        Self {
            net: Some(net),
            driver,
            captured,
            rvas: RvaTable::default(),
        }
    }

    fn tick(&mut self, profiler: Option<&MpProfiler>) {
        let mut budget = FrameBudget::start_frame();
        self.driver
            .tick(None, 0, &self.rvas, &mut budget, profiler, Instant::now());
    }

    fn leave(&mut self) {
        if let Some(net) = self.net.take() {
            net.leave();
        }
        self.driver.detach_direct("Left");
    }
}

impl Drop for HeadlessClient {
    fn drop(&mut self) {
        self.leave();
    }
}

#[test]
fn loopback_two_headless_clients_connect_roster_ping_exchange_player_state_and_leave_cleanly() {
    let port = alloc_test_port();
    let server = start_server(ServerConfig {
        name: "Loopback Lab".into(),
        host_name: Some("Alice".into()),
        port,
        max_players: 8,
        ping_interval: Duration::from_millis(80),
        roster_interval: Duration::from_millis(120),
        ..ServerConfig::default()
    })
    .expect("start in-process mp-server");

    let addr = format!("127.0.0.1:{}", server.port());
    let fast_cfg = NetConfig {
        ping_interval: Duration::from_millis(80),
        ..NetConfig::default()
    };

    let prof = MpProfiler::new(true);
    let mut alice = HeadlessClient::connect(&addr, "Alice", fast_cfg.clone(), true, None);
    alice.driver.register_profiler_sections(&prof);
    prof.set_net_queues(Some(Arc::clone(alice.net.as_ref().unwrap().queues())));

    let mut bob = HeadlessClient::connect(&addr, "Bob", fast_cfg, false, None);

    // 1. Wait until both clients are connected, see 2 players in roster, and have measured RTT.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        alice.tick(Some(&prof));
        bob.tick(None);

        let a_ok = alice.driver.session().is_connected()
            && alice.driver.session().roster.len() == 2
            && alice.driver.session().rtt_ms.is_some();
        let b_ok = bob.driver.session().is_connected()
            && bob.driver.session().roster.len() == 2
            && bob.driver.session().rtt_ms.is_some();
        if a_ok && b_ok {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(alice.driver.session().state, SessionState::Connected);
    assert_eq!(bob.driver.session().state, SessionState::Connected);
    assert_ne!(
        alice.driver.session().local_player_id,
        bob.driver.session().local_player_id
    );
    assert_eq!(alice.driver.session().host_name, "Alice");
    assert_eq!(bob.driver.session().host_name, "Alice");
    assert_eq!(alice.driver.session().max_players, 8);
    assert_eq!(alice.driver.session().roster.len(), 2);
    assert_eq!(bob.driver.session().roster.len(), 2);
    assert!(alice.driver.session().rtt_ms.is_some());
    assert!(bob.driver.session().rtt_ms.is_some());

    // Presence module on Alice should have shown "Bob joined" notice.
    assert_eq!(
        alice.driver.registry().active_hud_notice(Instant::now()).as_deref(),
        Some("Bob joined")
    );

    // 2. Alice sends a PlayerState through her outbound queue -> Bob receives it via his inbound queue.
    let sent_state = PlayerState {
        pos: [123.5, -456.25, 19.0],
        vel: [4.5, -1.5, 0.0],
        heading_deg: 135.0,
        move_blend_ratio: 2.0,
        ..PlayerState::default()
    };
    assert!(alice.driver.outbound().unwrap().send_player_state(sent_state));

    let relay_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < relay_deadline {
        alice.tick(Some(&prof));
        bob.tick(None);
        if !bob.captured.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    {
        let got = bob.captured.lock().unwrap();
        assert!(!got.is_empty(), "Bob did not receive Alice's PlayerState");
        assert_eq!(got[0].player_id, alice.driver.session().local_player_id);
        assert_eq!(got[0].state.pos, sent_state.pos);
        assert_eq!(got[0].state.vel, sent_state.vel);
        assert_eq!(got[0].state.heading_deg, sent_state.heading_deg);
    }

    // Verify profiler logs non-zero net bytes in/out and sync_presence section.
    let dir = tempdir().expect("tempdir");
    let log = LogHandle::start(dir.path().join("mp.log"), dir.path().join("profile.log"));
    let net_stats = alice.net.as_ref().unwrap().queues().stats_snapshot();
    assert!(net_stats.bytes_in > 0);
    assert!(net_stats.bytes_out > 0);
    prof.maybe_flush(Instant::now() + Duration::from_secs(6), &log);
    log.shutdown();
    let prof_text = std::fs::read_to_string(dir.path().join("profile.log")).expect("profile.log");
    assert!(prof_text.contains("sync_presence"), "{prof_text}");
    assert!(prof_text.contains("net(5s): bytes_in "), "{prof_text}");
    assert!(!prof_text.contains("net(5s): bytes_in 0, bytes_out 0"), "{prof_text}");

    // 3. Bob leaves cleanly; Alice observes Bob leaving in roster + presence notice.
    bob.leave();
    let leave_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < leave_deadline {
        alice.tick(None);
        if alice.driver.session().roster.len() == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(alice.driver.session().roster.len(), 1);
    assert_eq!(
        alice.driver.registry().active_hud_notice(Instant::now()).as_deref(),
        Some("Bob left")
    );

    // 4. Alice leaves cleanly and server drops to 0 players.
    alice.leave();
    let empty_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < empty_deadline && server.info().players > 0 {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(server.info().players, 0);
    server.stop().expect("stop server cleanly");
}

#[test]
fn wss_bridge_end_to_end_without_cloudflared() {
    let udp_port = alloc_test_port();
    let ws_port = alloc_test_port();
    let server = start_server(ServerConfig {
        name: "WS Bridge Lab".into(),
        host_name: Some("HostWS".into()),
        port: udp_port,
        ws_bridge: true,
        ws_port,
        tunnel: false,
        ping_interval: Duration::from_millis(80),
        roster_interval: Duration::from_millis(120),
        ..ServerConfig::default()
    })
    .expect("start mp-server with WS bridge");

    let bound_ws = server.ws_port().expect("WS bridge port must be bound");
    let ws_url = format!("ws://127.0.0.1:{bound_ws}");
    let udp_addr = format!("127.0.0.1:{}", server.port());

    let fast_cfg = NetConfig {
        ping_interval: Duration::from_millis(80),
        ..NetConfig::default()
    };

    // Host connects via loopback UDP (just like in-game hosting) and Friend joins via WS bridge!
    let mut host_client = HeadlessClient::connect(&udp_addr, "HostWS", fast_cfg.clone(), true, None);
    let mut ws_friend = HeadlessClient::connect(&ws_url, "FriendWS", fast_cfg, false, None);

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        host_client.tick(None);
        ws_friend.tick(None);
        if host_client.driver.session().is_connected()
            && ws_friend.driver.session().is_connected()
            && host_client.driver.session().roster.len() == 2
            && ws_friend.driver.session().roster.len() == 2
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(host_client.driver.session().state, SessionState::Connected);
    assert_eq!(
        ws_friend.driver.session().state,
        SessionState::Connected,
        "WS friend failed to connect over WS bridge: {:?}",
        ws_friend.driver.session().state
    );
    assert_eq!(ws_friend.driver.session().roster.len(), 2);

    // Exchange PlayerState from WS client -> server -> UDP host client, and vice versa.
    let from_ws = PlayerState {
        pos: [55.0, 66.0, 7.5],
        heading_deg: 270.0,
        ..PlayerState::default()
    };
    ws_friend.driver.outbound().unwrap().send_player_state(from_ws);

    let from_host = PlayerState {
        pos: [-12.0, 34.0, 5.0],
        heading_deg: 45.0,
        ..PlayerState::default()
    };
    host_client
        .driver
        .outbound()
        .unwrap()
        .send_player_state(from_host);

    let relay_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < relay_deadline {
        host_client.tick(None);
        ws_friend.tick(None);
        if !host_client.captured.lock().unwrap().is_empty()
            && !ws_friend.captured.lock().unwrap().is_empty()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(host_client.captured.lock().unwrap()[0].state.pos, from_ws.pos);
    assert_eq!(ws_friend.captured.lock().unwrap()[0].state.pos, from_host.pos);

    ws_friend.leave();
    host_client.leave();
    server.stop().expect("stop WS bridge server");
}

#[test]
fn version_mismatch_surfaces_server_reject_message() {
    let port = alloc_test_port();
    let server = start_server(ServerConfig {
        name: "Strict Server".into(),
        port,
        ..ServerConfig::default()
    })
    .expect("start server");

    let addr = format!("127.0.0.1:{}", server.port());
    let bad_cfg = NetConfig {
        mp_version: "2.0.0".into(),
        connect_timeout: Duration::from_secs(2),
        ..NetConfig::default()
    };
    let mut client = HeadlessClient::connect(&addr, "Outdated", bad_cfg, false, None);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        client.tick(None);
        if matches!(client.driver.session().state, SessionState::Disconnected { .. }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    match &client.driver.session().state {
        SessionState::Disconnected { reason } => {
            assert!(
                reason.contains("version mismatch") || reason.contains("Version"),
                "unexpected reject reason: {reason}"
            );
        }
        other => panic!("expected Disconnected with version mismatch, got {other:?}"),
    }

    server.stop().expect("stop server");
}

#[test]
fn connection_timeout_and_server_shutdown_produce_clear_disconnect_reasons() {
    // 1. Connect to a silent bound UDP socket with short timeout -> times out cleanly.
    let silent_port = alloc_test_port();
    let blackhole = std::net::UdpSocket::bind(("127.0.0.1", silent_port)).expect("bind blackhole");
    let addr = format!("127.0.0.1:{}", blackhole.local_addr().unwrap().port());
    let short_cfg = NetConfig {
        connect_timeout: Duration::from_millis(250),
        ..NetConfig::default()
    };
    let mut c_timeout = HeadlessClient::connect(&addr, "Waiter", short_cfg, false, None);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        c_timeout.tick(None);
        if matches!(c_timeout.driver.session().state, SessionState::Disconnected { .. }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    match &c_timeout.driver.session().state {
        SessionState::Disconnected { reason } => {
            assert!(reason.contains("timed out"), "unexpected timeout reason: {reason}");
        }
        other => panic!("expected Disconnected(timed out), got {other:?}"),
    }
    drop(blackhole);

    // 2. Connect to a live server, then stop the server -> client sees clear disconnect reason.
    let srv_port = alloc_test_port();
    let server = start_server(ServerConfig {
        name: "Shutdown Test".into(),
        port: srv_port,
        ..ServerConfig::default()
    })
    .expect("start server");
    let srv_addr = format!("127.0.0.1:{}", server.port());
    let mut client = HeadlessClient::connect(&srv_addr, "Guest", NetConfig::default(), false, None);

    let c_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < c_deadline && !client.driver.session().is_connected() {
        client.tick(None);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(client.driver.session().is_connected());

    server.stop().expect("stop server");

    let d_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < d_deadline {
        client.tick(None);
        if matches!(client.driver.session().state, SessionState::Disconnected { .. }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    match &client.driver.session().state {
        SessionState::Disconnected { reason } => {
            assert!(
                reason.contains("shut down") || reason.contains("Lost connection"),
                "unexpected shutdown reason: {reason}"
            );
        }
        other => panic!("expected Disconnected after server stop, got {other:?}"),
    }

    // 3. Silent lost-connection detection (peer answers Welcome, then goes completely silent).
    let silent_srv_port = alloc_test_port();
    let fake_srv =
        std::net::UdpSocket::bind(("127.0.0.1", silent_srv_port)).expect("bind fake server");
    let fake_addr = format!("127.0.0.1:{}", fake_srv.local_addr().unwrap().port());
    fake_srv
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let lost_cfg = NetConfig {
        lost_timeout: Duration::from_millis(250),
        ping_interval: Duration::from_millis(100),
        ..NetConfig::default()
    };
    let mut silent_client = HeadlessClient::connect(&fake_addr, "Ghost", lost_cfg, false, None);

    // Reply with a valid Welcome once, then stop sending anything forever.
    let mut buf = [0u8; gottwoapples_mp_proto::MAX_PACKET_SIZE];
    let (n, peer) = fake_srv.recv_from(&mut buf).expect("recv Hello");
    let pkt = gottwoapples_mp_proto::Packet::decode(&buf[..n]).expect("decode Hello");
    let gottwoapples_mp_proto::Payload::Hello(h) = pkt.payload else {
        panic!("expected Hello, got {:?}", pkt.payload);
    };
    let welcome = gottwoapples_mp_proto::Packet::new(
        1,
        pkt.header.seq,
        0,
        10,
        gottwoapples_mp_proto::Payload::Welcome(gottwoapples_mp_proto::Welcome {
            nonce: h.nonce,
            session_token: 99,
            player_id: 1,
            server_name: "Silent".into(),
            host_player_name: "Ghost".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            server_time_ms: 10,
            caps: gottwoapples_mp_proto::caps::ALL_V3,
        }),
    )
    .encode()
    .unwrap();
    fake_srv.send_to(&welcome, peer).unwrap();

    let mut saw_connected = false;
    let lost_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < lost_deadline {
        silent_client.tick(None);
        if silent_client.driver.session().is_connected() {
            saw_connected = true;
        }
        if saw_connected
            && matches!(
                silent_client.driver.session().state,
                SessionState::Disconnected { .. }
            )
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_connected, "client should have reached Connected first");
    match &silent_client.driver.session().state {
        SessionState::Disconnected { reason } => {
            assert!(
                reason.contains("Lost connection"),
                "expected Lost connection reason, got: {reason}"
            );
        }
        other => panic!("expected Disconnected(Lost connection), got {other:?}"),
    }
}

#[test]
fn bounded_queue_backpressure_drops_oldest_state_and_never_blocks_game_thread() {
    let queues = Arc::new(NetQueues::with_capacities(8, 4, 8, 4));
    let outbound = queues.outbound_sender();

    // Flood 20 outbound PlayerStates with no net consumer -> never blocks, keeps newest 4.
    let t0 = Instant::now();
    for i in 0..20u32 {
        let mut st = PlayerState::default();
        st.pos = [i as f32, 0.0, 0.0];
        let no_drop = outbound.send_player_state(st);
        assert_eq!(no_drop, i < 4);
    }
    assert!(t0.elapsed() < Duration::from_millis(50), "outbound push must never block");
    assert_eq!(queues.outbound_states.len(), 4);
    assert_eq!(queues.outbound_states.dropped_count(), 16);

    let mut out_drained = Vec::with_capacity(8);
    queues.outbound_states.drain_into(&mut out_drained, 8);
    let xs: Vec<f32> = out_drained
        .into_iter()
        .map(|s| match s {
            OutboundState::PlayerState(p) => p.pos[0],
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(xs, vec![16.0, 17.0, 18.0, 19.0]);

    // Flood 20 inbound PlayerStates with no game consumer -> drops oldest 16, keeps newest 4.
    for seq in 0..20u16 {
        let evicted = queues.inbound_states.push_drop_oldest(InboundMsg::PlayerState {
            seq,
            timestamp_ms: u32::from(seq) * 33,
            msg: PlayerStateMsg {
                player_id: 2,
                state: PlayerState::default(),
            },
        });
        assert_eq!(evicted, seq >= 4);
    }
    assert_eq!(queues.inbound_states.len(), 4);
    assert_eq!(queues.inbound_states.dropped_count(), 16);

    let mut in_drained = Vec::with_capacity(8);
    queues.inbound_states.drain_into(&mut in_drained, 8);
    let seqs: Vec<u16> = in_drained
        .into_iter()
        .map(|m| match m {
            InboundMsg::PlayerState { seq, .. } => seq,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(seqs, vec![16, 17, 18, 19]);
}

/// A sync module can end the session itself (`OutboundSender::send_leave`, used by the mission
/// lock to refuse a session started mid-mission): the session must reach `Disconnected` on the
/// game thread and the `mp-net` worker must exit so the control thread can release it.
#[test]
fn module_initiated_leave_disconnects_session_and_finishes_net_thread() {
    let port = alloc_test_port();
    let server = start_server(ServerConfig {
        name: "Leave Lab".into(),
        host_name: Some("Alice".into()),
        port,
        max_players: 8,
        ..ServerConfig::default()
    })
    .expect("start in-process mp-server");
    let addr = format!("127.0.0.1:{}", server.port());
    let mut alice = HeadlessClient::connect(&addr, "Alice", NetConfig::default(), true, None);

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !alice.driver.session().is_connected() {
        alice.tick(None);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(alice.driver.session().state, SessionState::Connected);

    assert!(alice.driver.outbound().expect("outbound sender while connected").send_leave());

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && !matches!(alice.driver.session().state, SessionState::Disconnected { .. })
    {
        alice.tick(None);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        matches!(alice.driver.session().state, SessionState::Disconnected { .. }),
        "session should end after a module-initiated leave, got {:?}",
        alice.driver.session().state
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !alice.net.as_ref().unwrap().is_finished() {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(alice.net.as_ref().unwrap().is_finished(), "mp-net thread should have exited");
}

#[test]
fn host_kicks_guest_end_to_end_shows_reason_removes_from_roster_and_allows_rejoin() {
    use crate::config::MpConfig;
    use crate::driver::SharedSessionBridge;
    use crate::host::HostStatusSnapshot;
    use crate::menu::{
        AboutSnapshot, KICKED_BY_HOST_REASON, MenuSessionAction, MpMenuController,
    };
    use gottwoapples_mp_ui::{InputEvent, MenuItem};

    let port = alloc_test_port();
    let server = start_server(ServerConfig {
        name: "Kick Lab".into(),
        host_name: Some("Alice".into()),
        port,
        max_players: 8,
        ping_interval: Duration::from_millis(80),
        roster_interval: Duration::from_millis(120),
        ..ServerConfig::default()
    })
    .expect("start in-process mp-server");

    let addr = format!("127.0.0.1:{}", server.port());
    let fast_cfg = NetConfig {
        ping_interval: Duration::from_millis(80),
        ..NetConfig::default()
    };

    let mut alice = HeadlessClient::connect(&addr, "Alice", fast_cfg.clone(), true, None);
    let mut bob = HeadlessClient::connect(&addr, "Bob", fast_cfg.clone(), false, None);
    let bob_bridge = SharedSessionBridge::new();

    // Wait until both clients are connected and see each other in the roster.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        alice.tick(None);
        bob.tick(None);
        bob.driver.publish_if_changed(&bob_bridge, Instant::now());
        if alice.driver.session().is_connected()
            && bob.driver.session().is_connected()
            && alice.driver.session().roster.len() == 2
            && bob.driver.session().roster.len() == 2
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(alice.driver.session().roster.len(), 2);
    assert_eq!(bob.driver.session().roster.len(), 2);
    let bob_id = bob.driver.session().local_player_id;

    // Host opens Players page and kicks Bob through MpMenuController.
    let mut alice_cfg = MpConfig::default();
    alice_cfg.player_name = "Alice".into();
    let mut alice_menu = MpMenuController::new(alice_cfg, AboutSnapshot::default());
    let host_status = HostStatusSnapshot {
        active: true,
        use_tunnel: false,
        port: server.port(),
        status_line: format!("Hosting on {addr}"),
        note_line: String::new(),
        share_link: Some(addr.clone()),
        browser_line: None,
    };
    alice_menu.sync_session(&alice.driver.session().snapshot(), &host_status, None);
    alice_menu.handle_event(InputEvent::ToggleOpen);
    assert!(alice_menu.ui.menu.push_page("players"));
    alice_menu.handle_event(InputEvent::Select); // enters player_action for Bob (cursor skips self)
    assert_eq!(alice_menu.ui.menu.current_page_id(), "player_action");
    let fx = alice_menu.handle_event(InputEvent::Select); // triggers Kick
    assert_eq!(
        fx.session_action,
        Some(MenuSessionAction::KickPlayer {
            player_id: bob_id,
            player_name: "Bob".into(),
        })
    );

    // Execute the kick on the in-process server (same path as runtime.rs).
    server.kick(bob_id, Some(KICKED_BY_HOST_REASON.to_owned()));

    // Wait for Bob's mp-net to exit cleanly, Bob's session to disconnect with the exact reason,
    // and Alice's roster to drop Bob.
    let mut bob_cfg = MpConfig::default();
    bob_cfg.player_name = "Bob".into();
    let mut bob_menu = MpMenuController::new(bob_cfg, AboutSnapshot::default());
    let init_bob_ui = bob_bridge.read_ui_snapshot();
    bob_menu.sync_session(
        &init_bob_ui.session,
        &HostStatusSnapshot::idle(false),
        init_bob_ui.hud_notice.as_deref(),
    );

    let kick_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < kick_deadline {
        let now = Instant::now();
        alice.tick(None);
        bob.tick(None);
        bob.driver.publish_if_changed(&bob_bridge, now);
        let bob_done = matches!(
            bob.driver.session().state,
            SessionState::Disconnected { .. }
        ) && bob.net.as_ref().unwrap().is_finished();
        let alice_done = alice.driver.session().roster.len() == 1;
        if bob_done && alice_done {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(
        bob.net.as_ref().unwrap().is_finished(),
        "kicked client's mp-net worker thread must exit cleanly"
    );
    assert_eq!(
        bob.driver.session().state,
        SessionState::Disconnected {
            reason: KICKED_BY_HOST_REASON.into()
        }
    );

    // Bob's UI snapshot carries the disconnect notice; menu shows it on Join page & HUD and hides Players.
    let bob_ui = bob_bridge.read_ui_snapshot();
    assert_eq!(bob_ui.hud_notice.as_deref(), Some(KICKED_BY_HOST_REASON));
    bob_menu.sync_session(
        &bob_ui.session,
        &HostStatusSnapshot::idle(false),
        bob_ui.hud_notice.as_deref(),
    );
    let join_status = bob_menu
        .ui
        .menu
        .page("join")
        .unwrap()
        .items
        .iter()
        .find(|i| i.id == "join_status")
        .and_then(MenuItem::right_text);
    assert_eq!(join_status.as_deref(), Some(KICKED_BY_HOST_REASON));
    assert_eq!(bob_menu.ui.hud.top_left, KICKED_BY_HOST_REASON);
    assert!(
        !bob_menu
            .ui
            .menu
            .page("root")
            .unwrap()
            .items
            .iter()
            .any(|i| i.id == "players")
    );

    // Alice sees Bob removed from roster + "Bob was kicked" presence notice + Players page updated.
    assert_eq!(alice.driver.session().roster.len(), 1);
    assert_eq!(
        alice
            .driver
            .registry()
            .active_hud_notice(Instant::now())
            .as_deref(),
        Some("Bob was kicked")
    );
    alice_menu.sync_session(&alice.driver.session().snapshot(), &host_status, None);
    assert_eq!(alice_menu.ui.menu.page("players").unwrap().items.len(), 1);

    // Kicked player can rejoin cleanly later (no ban list).
    drop(bob);
    let mut bob_rejoin = HeadlessClient::connect(&addr, "Bob", fast_cfg, false, None);
    let rejoin_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < rejoin_deadline {
        alice.tick(None);
        bob_rejoin.tick(None);
        if bob_rejoin.driver.session().is_connected()
            && bob_rejoin.driver.session().roster.len() == 2
            && alice.driver.session().roster.len() == 2
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(bob_rejoin.driver.session().state, SessionState::Connected);
    assert_eq!(bob_rejoin.driver.session().roster.len(), 2);
    assert_eq!(alice.driver.session().roster.len(), 2);

    bob_rejoin.leave();
    alice.leave();
    server.stop().expect("stop server cleanly");
}
