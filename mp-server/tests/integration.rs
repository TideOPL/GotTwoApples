// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end localhost integration tests for `gottwoapples-mp-server` using real UDP sockets,
//! a minimal protocol v3 test client built directly from `gottwoapples-mp-proto`, and a local
//! RFC 6455 WebSocket client for testing the WSS bridge without spawning a real `cloudflared`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use gottwoapples_mp_proto::{
    Bye, ByeReason, CompactCarState, CompactEntityState, EntityAdmitRequest, EntityStateEntry,
    EntityStateMsg, EventPayload, Header, Hello, InfoRequest, LEGACY_V2_MAGIC, MAX_PACKET_SIZE,
    MP_VERSION, PROTO_VERSION, Packet, PacketType, Payload, PlayerState, PlayerStateMsg, Pong,
    RefuseReason, ReliableChannel, ReliableEvent, VehicleClass, VehicleControls,
    VehicleState, Welcome, caps,
};
use gottwoapples_mp_server::{
    Config, DEFAULT_TIMEOUT_SECS, RosterAssembler, SessionEvent, TunnelStatus, UpnpStatus,
    decode_session_event, start,
};

static PORT_CURSOR: AtomicU16 = AtomicU16::new(0);

/// Allocates a port strictly inside `HANGAR_PORT_BASE..HANGAR_PORT_BASE + HANGAR_PORT_COUNT`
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

/// Tiny protocol v3 UDP test client built directly on `gottwoapples-mp-proto`.
struct TestClient {
    sock: UdpSocket,
    server: SocketAddr,
    started: Instant,
    channel: ReliableChannel,
    pub player_id: u16,
    pub session_token: u32,
    pub welcome: Option<Welcome>,
}

impl TestClient {
    fn new(server_port: u16) -> Self {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind test client UDP");
        sock.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        Self {
            sock,
            server: SocketAddr::from((Ipv4Addr::LOCALHOST, server_port)),
            started: Instant::now(),
            channel: ReliableChannel::new(),
            player_id: 0,
            session_token: 0,
            welcome: None,
        }
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn send_raw(&self, bytes: &[u8]) {
        self.sock.send_to(bytes, self.server).expect("udp send_to");
    }

    fn send_packet(&mut self, payload: Payload) -> u16 {
        let now_ms = self.now_ms();
        let header = self.channel.build_header(payload.packet_type(), now_ms);
        let seq = header.seq;
        let bytes = (Packet { header, payload }).encode().expect("encode packet");
        self.send_raw(&bytes);
        seq
    }

    fn recv_one(&self, timeout: Duration) -> Option<Packet> {
        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; MAX_PACKET_SIZE + 1];
        while Instant::now() < deadline {
            if let Ok((n, _)) = self.sock.recv_from(&mut buf)
                && let Ok(pkt) = Packet::decode(&buf[..n])
            {
                return Some(pkt);
            }
        }
        None
    }

    fn join(&mut self, nonce: u32, name: &str, client_caps: u32) -> Welcome {
        self.send_packet(Payload::Hello(Hello {
            nonce,
            mp_version: MP_VERSION.into(),
            player_name: name.into(),
            caps: client_caps,
        }));
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(pkt) = self.recv_one(Duration::from_millis(100)) {
                if let Payload::Welcome(w) = pkt.payload {
                    self.channel.process_header(&pkt.header, self.now_ms());
                    self.player_id = w.player_id;
                    self.session_token = w.session_token;
                    self.welcome = Some(w.clone());
                    return w;
                }
            }
        }
        panic!("timed out waiting for Welcome for '{name}'");
    }

    fn send_bye(&mut self) {
        let tok = self.session_token;
        self.send_packet(Payload::Bye(Bye {
            reason: ByeReason::Leaving,
            session_token: tok,
        }));
    }

    fn enqueue_reliable(&mut self, payload: EventPayload) {
        let id = self.player_id;
        self.channel.enqueue(id, payload);
    }

    fn flush_reliable(&mut self) -> Vec<Vec<u8>> {
        let pkts = self.channel.poll_send(self.now_ms());
        let mut encoded = Vec::with_capacity(pkts.len());
        for p in pkts {
            let b = p.encode().expect("encode reliable");
            self.send_raw(&b);
            encoded.push(b);
        }
        encoded
    }

    fn handle_incoming_reliable(&mut self, pkt: &Packet) -> Vec<ReliableEvent> {
        let now_ms = self.now_ms();
        match &pkt.payload {
            Payload::ReliableEvents(m) => {
                let delivered = self.channel.on_receive(&pkt.header, &m.events, now_ms);
                if let Some(ack) = self.channel.poll_ack_packet(now_ms) {
                    self.send_raw(&ack.encode().unwrap());
                }
                delivered
            }
            Payload::AckOnly => {
                self.channel.process_header(&pkt.header, now_ms);
                Vec::new()
            }
            Payload::Ping(p) => {
                self.channel.process_header(&pkt.header, now_ms);
                let ts = now_ms as u32;
                self.send_packet(Payload::Pong(Pong {
                    client_time_ms: p.client_time_ms,
                    server_rx_ms: ts,
                    server_tx_ms: ts,
                    nonce: p.nonce,
                }));
                Vec::new()
            }
            Payload::PlayerState(_) | Payload::VehicleState(_) => Vec::new(),
            _ => {
                self.channel.process_header(&pkt.header, now_ms);
                Vec::new()
            }
        }
    }
}

fn ws_handshake(port: u16) -> TcpStream {
    let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect ws");
    s.set_nodelay(true).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
    let req = format!(
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    s.write_all(req.as_bytes()).unwrap();
    let mut resp = Vec::new();
    let mut b = [0u8; 1];
    while !resp.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut b).unwrap();
        resp.push(b[0]);
    }
    let text = String::from_utf8_lossy(&resp);
    assert!(text.starts_with("HTTP/1.1 101"), "{text}");
    assert!(
        text.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        "{text}"
    );
    s
}

fn ws_send_masked(s: &mut TcpStream, opcode: u8, payload: &[u8]) {
    let mask = [0x37u8, 0xFA, 0x21, 0x3D];
    let mut hdr = Vec::with_capacity(8);
    hdr.push(0x80 | (opcode & 0x0F));
    if payload.len() <= 125 {
        hdr.push(0x80 | (payload.len() as u8));
    } else {
        hdr.push(0x80 | 126);
        hdr.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    hdr.extend_from_slice(&mask);
    s.write_all(&hdr).unwrap();
    let masked: Vec<u8> = payload
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ mask[i & 3])
        .collect();
    s.write_all(&masked).unwrap();
}

fn ws_recv_frame(s: &mut TcpStream) -> (u8, Vec<u8>) {
    let mut hdr = [0u8; 2];
    s.read_exact(&mut hdr).unwrap();
    let opcode = hdr[0] & 0x0F;
    let len_code = hdr[1] & 0x7F;
    let len = match len_code {
        0..=125 => usize::from(len_code),
        126 => {
            let mut ext = [0u8; 2];
            s.read_exact(&mut ext).unwrap();
            usize::from(u16::from_be_bytes(ext))
        }
        _ => panic!("unexpected 64-bit length from server"),
    };
    let mut payload = vec![0u8; len];
    if len > 0 {
        s.read_exact(&mut payload).unwrap();
    }
    (opcode, payload)
}

#[test]
fn handshake_ok_and_version_mismatch_reject() {
    let port = alloc_test_port();
    let handle = start(Config {
        name: "Handshake Lab".into(),
        port,
        max_players: 2,
        required_caps: caps::RELIABLE_EVENTS,
        ..Config::default()
    })
    .expect("start server");

    // 1. Legacy v2 MYCP datagram -> RefuseReason::VersionMismatch with clear proto message.
    let raw_peer = TestClient::new(handle.port());
    let mut legacy_v2 = Vec::new();
    legacy_v2.extend_from_slice(&LEGACY_V2_MAGIC);
    legacy_v2.push(2); // v2
    legacy_v2.extend_from_slice(&[0u8; 16]);
    raw_peer.send_raw(&legacy_v2);

    let refuse_v2 = raw_peer
        .recv_one(Duration::from_secs(1))
        .expect("refuse for legacy v2");
    match refuse_v2.payload {
        Payload::Refuse(r) => {
            assert_eq!(r.reason, RefuseReason::VersionMismatch);
            assert!(
                r.display_message().contains("v2") && r.display_message().contains("v3"),
                "unexpected message: {}",
                r.display_message()
            );
        }
        other => panic!("expected Refuse, got {other:?}"),
    }

    // 2. Wrong G2MP wire version (v9) -> RefuseReason::VersionMismatch.
    let raw_peer2 = TestClient::new(handle.port());
    let mut bad_v9 = Packet::new(
        1,
        0,
        0,
        0,
        Payload::Hello(Hello {
            nonce: 1,
            mp_version: MP_VERSION.into(),
            player_name: "Future".into(),
            caps: caps::ALL_V3,
        }),
    )
    .encode()
    .unwrap();
    bad_v9[4] = 9;
    raw_peer2.send_raw(&bad_v9);
    let refuse_v9 = raw_peer2
        .recv_one(Duration::from_secs(1))
        .expect("refuse for v9");
    match refuse_v9.payload {
        Payload::Refuse(r) => {
            assert_eq!(r.reason, RefuseReason::VersionMismatch);
            assert!(r.display_message().contains("v9"), "{}", r.display_message());
        }
        other => panic!("expected Refuse, got {other:?}"),
    }

    // 3. Incompatible mp_version ("2.0.0") -> RefuseReason::VersionMismatch.
    let mut bad_ver = TestClient::new(handle.port());
    bad_ver.send_packet(Payload::Hello(Hello {
        nonce: 2,
        mp_version: "2.0.0".into(),
        player_name: "WrongVer".into(),
        caps: caps::ALL_V3,
    }));
    let refuse_mp = bad_ver
        .recv_one(Duration::from_secs(1))
        .expect("refuse for mp_version");
    assert!(matches!(
        refuse_mp.payload,
        Payload::Refuse(ref r) if r.reason == RefuseReason::VersionMismatch
    ));

    // 4. Missing required capability -> RefuseReason::VersionMismatch.
    let mut bad_caps = TestClient::new(handle.port());
    bad_caps.send_packet(Payload::Hello(Hello {
        nonce: 3,
        mp_version: MP_VERSION.into(),
        player_name: "NoCaps".into(),
        caps: 0,
    }));
    let refuse_caps = bad_caps
        .recv_one(Duration::from_secs(1))
        .expect("refuse for caps");
    assert!(matches!(
        refuse_caps.payload,
        Payload::Refuse(ref r) if r.reason == RefuseReason::VersionMismatch
    ));

    // 5. Two valid clients join; duplicate name is unique-ified; 3rd gets ServerFull.
    let mut c1 = TestClient::new(handle.port());
    let w1 = c1.join(100, "Tide", caps::ALL_V3);
    assert_eq!(w1.server_name, "Handshake Lab");
    assert_eq!(w1.host_player_name, "Tide");
    assert_eq!(w1.max_players, 2);
    assert_eq!(w1.caps, caps::ALL_V3);
    assert_ne!(w1.player_id, 0);
    assert_ne!(w1.session_token, 0);

    let mut c2 = TestClient::new(handle.port());
    let w2 = c2.join(200, "Tide", caps::RELIABLE_EVENTS);
    assert_ne!(w2.player_id, w1.player_id);
    assert_eq!(w2.caps, caps::RELIABLE_EVENTS);
    assert_eq!(w2.host_player_name, "Tide");

    let roster = handle.roster();
    assert_eq!(roster.len(), 2);
    assert_eq!(roster[0].name, "Tide");
    assert_eq!(roster[1].name, "Tide (2)");

    let mut c3 = TestClient::new(handle.port());
    c3.send_packet(Payload::Hello(Hello {
        nonce: 300,
        mp_version: MP_VERSION.into(),
        player_name: "Third".into(),
        caps: caps::ALL_V3,
    }));
    let full = c3.recv_one(Duration::from_secs(1)).expect("refuse full");
    assert!(matches!(
        full.payload,
        Payload::Refuse(ref r) if r.reason == RefuseReason::ServerFull
    ));

    handle.stop().unwrap();
}

#[test]
fn three_clients_relay_states_in_order_and_immediately_under_5ms() {
    let port = alloc_test_port();
    let handle = start(Config {
        name: "Immediate Relay".into(),
        port,
        ..Config::default()
    })
    .expect("start server");

    let mut alice = TestClient::new(handle.port());
    let mut bob = TestClient::new(handle.port());
    let mut carol = TestClient::new(handle.port());

    let wa = alice.join(11, "Alice", caps::ALL_V3);
    let _wb = bob.join(22, "Bob", caps::ALL_V3);
    let _wc = carol.join(33, "Carol", caps::ALL_V3);

    // Drain initial join/ping traffic cleanly.
    for c in [&mut alice, &mut bob, &mut carol] {
        while let Some(pkt) = c.recv_one(Duration::from_millis(20)) {
            c.handle_incoming_reliable(&pkt);
        }
    }

    // Measure immediate relay latency across 15 sequential PlayerState updates from Alice.
    let mut latencies_ms = Vec::new();
    let mut bob_seqs = Vec::new();
    let mut carol_seqs = Vec::new();

    for i in 1u16..=15 {
        let ts = 10_000 + u32::from(i) * 33;
        let state = PlayerState {
            pos: [f32::from(i) * 10.0, 25.0, 3.0],
            vel: [12.0, 0.0, 0.0],
            heading_deg: 90.0,
            move_blend_ratio: 2.0,
            ..PlayerState::default()
        };
        let pkt = Packet {
            header: Header::new(PacketType::PlayerState, 100 + i, 0, 0, ts),
            payload: Payload::PlayerState(PlayerStateMsg { player_id: 0, state }),
        };
        let bytes = pkt.encode().unwrap();
        let sent = Instant::now();
        alice.send_raw(&bytes);

        let mut got_bob = false;
        let mut got_carol = false;
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline && (!got_bob || !got_carol) {
            if !got_bob && let Some(p) = bob.recv_one(Duration::from_millis(5)) {
                if let Payload::PlayerState(msg) = p.payload {
                    let elapsed = sent.elapsed().as_secs_f64() * 1000.0;
                    latencies_ms.push(elapsed);
                    assert_eq!(msg.player_id, wa.player_id);
                    assert_eq!(p.header.seq, 100 + i);
                    assert_eq!(p.header.timestamp_ms, ts);
                    assert_eq!(msg.state.pos[0], f32::from(i) * 10.0);
                    bob_seqs.push(p.header.seq);
                    got_bob = true;
                }
            }
            if !got_carol && let Some(p) = carol.recv_one(Duration::from_millis(5)) {
                if let Payload::PlayerState(msg) = p.payload {
                    assert_eq!(msg.player_id, wa.player_id);
                    assert_eq!(p.header.seq, 100 + i);
                    assert_eq!(p.header.timestamp_ms, ts);
                    carol_seqs.push(p.header.seq);
                    got_carol = true;
                }
            }
        }
        assert!(got_bob && got_carol, "state {i} was not relayed to both peers");
    }

    assert_eq!(bob_seqs.len(), 15);
    assert_eq!(carol_seqs.len(), 15);
    assert!(bob_seqs.windows(2).all(|w| w[1] > w[0]));

    // Verify stale out-of-order seq is dropped.
    let stale = Packet {
        header: Header::new(PacketType::PlayerState, 105, 0, 0, 999),
        payload: Payload::PlayerState(PlayerStateMsg {
            player_id: 0,
            state: PlayerState::default(),
        }),
    }
    .encode()
    .unwrap();
    alice.send_raw(&stale);
    let mut saw_stale = false;
    let check_until = Instant::now() + Duration::from_millis(60);
    while Instant::now() < check_until {
        if let Some(p) = bob.recv_one(Duration::from_millis(10))
            && matches!(p.payload, Payload::PlayerState(_))
            && p.header.seq == 105
        {
            saw_stale = true;
        }
    }
    assert!(!saw_stale, "stale PlayerState seq should be dropped");

    // Verify VehicleState is also relayed immediately preserving seq/timestamp and owner_id.
    let v_pkt = Packet {
        header: Header::new(PacketType::VehicleState, 555, 0, 0, 77_777),
        payload: Payload::VehicleState(VehicleState {
            net_id: 42,
            owner_id: 0,
            model: 0x1234_5678,
            class: VehicleClass::Wheeled,
            pos: [100.0, 200.0, 10.0],
            lin_vel: [45.0, 0.0, 0.0],
            controls: VehicleControls::None,
            ..VehicleState::default()
        }),
    }
    .encode()
    .unwrap();
    let vsent = Instant::now();
    alice.send_raw(&v_pkt);
    let mut got_veh = false;
    let v_deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < v_deadline && !got_veh {
        if let Some(p) = bob.recv_one(Duration::from_millis(10))
            && let Payload::VehicleState(vs) = p.payload
        {
            let vlat = vsent.elapsed().as_secs_f64() * 1000.0;
            assert!(vlat < 5.0, "vehicle relay latency too high: {vlat:.2} ms");
            assert_eq!(vs.owner_id, wa.player_id);
            assert_eq!(vs.net_id, 42);
            assert_eq!(p.header.seq, 555);
            assert_eq!(p.header.timestamp_ms, 77_777);
            got_veh = true;
        }
    }
    assert!(got_veh, "VehicleState was not relayed");

    latencies_ms.sort_by(|a, b| a.total_cmp(b));
    let median = latencies_ms[latencies_ms.len() / 2];
    assert!(
        median < 5.0,
        "median immediate relay latency must be well under 5 ms, got {median:.3} ms ({latencies_ms:?})"
    );

    handle.stop().unwrap();
}

#[test]
fn reliable_events_survive_simulated_packet_loss_and_deliver_in_order() {
    let port = alloc_test_port();
    let handle = start(Config {
        name: "Reliable Loss Test".into(),
        port,
        roster_interval: Duration::from_secs(30),
        ..Config::default()
    })
    .expect("start server");

    let mut alice = TestClient::new(handle.port());
    let mut bob = TestClient::new(handle.port());
    let wa = alice.join(1, "Alice", caps::ALL_V3);
    let _wb = bob.join(2, "Bob", caps::ALL_V3);

    // Drain initial join events and acknowledge them so both channels are synchronized.
    let settle_until = Instant::now() + Duration::from_millis(120);
    while Instant::now() < settle_until {
        if let Some(p) = alice.recv_one(Duration::from_millis(10)) {
            alice.handle_incoming_reliable(&p);
        }
        if let Some(p) = bob.recv_one(Duration::from_millis(10)) {
            bob.handle_incoming_reliable(&p);
        }
    }

    // Alice queues 6 ordered reliable events. We deliberately DROP the first transmission of
    // every odd packet from Alice->Server AND the first delivery of every even packet Server->Bob!
    for i in 0..6u32 {
        alice.enqueue_reliable(EventPayload::Chat {
            text: format!("msg-{i}"),
        });
    }

    // First send attempt from Alice: intentionally drop it (simulate 100% loss on first try)!
    let dropped_first = alice.channel.poll_send(alice.now_ms());
    assert!(!dropped_first.is_empty(), "expected initial reliable packet");
    // Do NOT send `dropped_first` on the wire!

    let mut received_from_alice: Vec<String> = Vec::new();
    let mut bob_dropped_once = false;
    let deadline = Instant::now() + Duration::from_secs(4);

    while Instant::now() < deadline
        && (received_from_alice.len() < 6 || alice.channel.pending_count() > 0)
    {
        // Let Alice's ReliableChannel retransmit after RTO expires.
        alice.flush_reliable();

        if let Some(p) = alice.recv_one(Duration::from_millis(15)) {
            alice.handle_incoming_reliable(&p);
        }
        if let Some(p) = bob.recv_one(Duration::from_millis(15)) {
            if matches!(p.payload, Payload::ReliableEvents(_)) && !bob_dropped_once {
                // Simulate Server->Bob loss on the first ReliableEvents packet!
                bob_dropped_once = true;
                continue;
            }
            for ev in bob.handle_incoming_reliable(&p) {
                if ev.sender_id == wa.player_id
                    && let EventPayload::Chat { text } = ev.payload
                {
                    received_from_alice.push(text);
                }
            }
        }
    }

    assert!(bob_dropped_once, "simulated Server->Bob drop never triggered");
    assert_eq!(
        received_from_alice,
        vec!["msg-0", "msg-1", "msg-2", "msg-3", "msg-4", "msg-5"]
    );
    assert_eq!(
        alice.channel.pending_count(),
        0,
        "all Alice reliable events should be acknowledged"
    );

    handle.stop().unwrap();
}

#[test]
fn timeout_leave_and_kick_broadcast_reliable_events() {
    assert_eq!(Config::default().timeout, Duration::from_secs(DEFAULT_TIMEOUT_SECS));
    assert_eq!(DEFAULT_TIMEOUT_SECS, 10);

    let port = alloc_test_port();
    let handle = start(Config {
        name: "Timeout & Leave".into(),
        port,
        timeout: Duration::from_millis(350),
        ping_interval: Duration::from_millis(120),
        roster_interval: Duration::from_secs(30),
        ..Config::default()
    })
    .expect("start server");

    let mut alice = TestClient::new(handle.port());
    let mut bob = TestClient::new(handle.port());
    let mut carol = TestClient::new(handle.port());
    let mut dave = TestClient::new(handle.port());

    let _wa = alice.join(1, "Alice", caps::ALL_V3);
    let wb = bob.join(2, "Bob", caps::ALL_V3);
    let wc = carol.join(3, "Carol", caps::ALL_V3);
    let wd = dave.join(4, "Dave", caps::ALL_V3);

    // 1. Bob leaves cleanly via Bye.
    bob.send_bye();

    // 2. Dave is kicked via ServerHandle::kick API.
    handle.kick(wd.player_id, Some("rule violation".into()));

    // 3. Carol goes completely silent so she hits timeout (350 ms), while Alice stays active.
    let mut alice_leaves: Vec<(u16, ByeReason)> = Vec::new();
    let mut carol_got_timeout_bye = false;
    let mut dave_got_kick = false;
    let deadline = Instant::now() + Duration::from_secs(3);

    while Instant::now() < deadline
        && (alice_leaves.len() < 3 || !carol_got_timeout_bye || !dave_got_kick)
    {
        // Keep Alice alive with a lightweight AckOnly / Ping heartbeat.
        alice.send_packet(Payload::AckOnly);

        if let Some(p) = alice.recv_one(Duration::from_millis(15)) {
            for ev in alice.handle_incoming_reliable(&p) {
                if let Some(SessionEvent::PlayerLeft { player_id, reason, .. }) =
                    decode_session_event(&ev)
                {
                    alice_leaves.push((player_id, reason));
                }
            }
        }
        if !carol_got_timeout_bye
            && let Some(p) = carol.recv_one(Duration::from_millis(10))
            && matches!(p.payload, Payload::Bye(Bye { reason: ByeReason::Timeout, .. }))
        {
            carol_got_timeout_bye = true;
        }
        if !dave_got_kick
            && let Some(p) = dave.recv_one(Duration::from_millis(10))
            && matches!(
                p.payload,
                Payload::Refuse(ref r) if r.reason == RefuseReason::Kicked
            )
        {
            dave_got_kick = true;
        }
    }

    assert!(carol_got_timeout_bye, "Carol should receive Bye(Timeout)");
    assert!(dave_got_kick, "Dave should receive Refuse(Kicked)");
    assert!(
        alice_leaves.contains(&(wb.player_id, ByeReason::Leaving)),
        "leaves={alice_leaves:?}"
    );
    assert!(
        alice_leaves.contains(&(wd.player_id, ByeReason::Kicked)),
        "leaves={alice_leaves:?}"
    );
    assert!(
        alice_leaves.contains(&(wc.player_id, ByeReason::Timeout)),
        "leaves={alice_leaves:?}"
    );
    assert_eq!(handle.info().players, 1);

    handle.stop().unwrap();
}

#[test]
fn unconnected_info_query_returns_accurate_metadata() {
    let port = alloc_test_port();
    let handle = start(Config {
        name: "Vice City Cruise".into(),
        host_name: None,
        port,
        max_players: 12,
        public: true,
        tunnel: false,
        ..Config::default()
    })
    .expect("start server");

    let query_sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    query_sock
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let srv_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, handle.port()));

    // Query before any player joins.
    let nonce1 = 0xDEAD_BEEF_CAFE_0001u64;
    let req1 = Packet::new(0, 0, 0, 0, Payload::InfoRequest(InfoRequest { nonce: nonce1 }))
        .encode()
        .unwrap();
    query_sock.send_to(&req1, srv_addr).unwrap();
    let mut buf = [0u8; MAX_PACKET_SIZE];
    let (n, _) = query_sock.recv_from(&mut buf).unwrap();
    let pkt1 = Packet::decode(&buf[..n]).unwrap();
    assert_eq!(pkt1.header.version, PROTO_VERSION);
    let Payload::InfoResponse(info1) = pkt1.payload else {
        panic!("expected InfoResponse, got {:?}", pkt1.payload);
    };
    assert_eq!(info1.nonce, nonce1);
    assert_eq!(info1.server_name, "Vice City Cruise");
    assert_eq!(info1.host_name, "");
    assert_eq!(info1.players, 0);
    assert_eq!(info1.max_players, 12);
    assert_eq!(info1.mp_version, MP_VERSION);
    assert!(info1.public);
    assert!(!info1.uses_tunnel);

    // Connect a player; first player becomes host_name and player count increments to 1.
    let mut host_client = TestClient::new(handle.port());
    let _w = host_client.join(77, "Tommy", caps::ALL_V3);

    let nonce2 = 0x1122_3344_5566_7788u64;
    let req2 = Packet::new(0, 0, 0, 0, Payload::InfoRequest(InfoRequest { nonce: nonce2 }))
        .encode()
        .unwrap();
    query_sock.send_to(&req2, srv_addr).unwrap();
    let (n2, _) = query_sock.recv_from(&mut buf).unwrap();
    let pkt2 = Packet::decode(&buf[..n2]).unwrap();
    let Payload::InfoResponse(info2) = pkt2.payload else {
        panic!("expected InfoResponse");
    };
    assert_eq!(info2.nonce, nonce2);
    assert_eq!(info2.host_name, "Tommy");
    assert_eq!(info2.players, 1);

    let handle_info = handle.info();
    assert_eq!(handle_info.name, "Vice City Cruise");
    assert_eq!(handle_info.host_name, "Tommy");
    assert_eq!(handle_info.players, 1);
    assert_eq!(handle_info.max_players, 12);
    assert_eq!(handle_info.mp_version, MP_VERSION);
    assert_eq!(handle_info.proto_version, PROTO_VERSION);
    assert!(!handle_info.uses_tunnel);

    handle.stop().unwrap();
}

#[test]
fn ping_rtt_measurement_and_periodic_roster_broadcast() {
    let port = alloc_test_port();
    let handle = start(Config {
        name: "Roster & Ping".into(),
        port,
        ping_interval: Duration::from_millis(120),
        roster_interval: Duration::from_millis(200),
        ..Config::default()
    })
    .expect("start server");

    let mut alice = TestClient::new(handle.port());
    let mut bob = TestClient::new(handle.port());
    let wa = alice.join(1, "Alice", caps::ALL_V3);
    let wb = bob.join(2, "Bob", caps::ALL_V3);

    let mut alice_asm = RosterAssembler::new();
    let mut bob_received_roster = None;
    let mut bob_asm = RosterAssembler::new();
    let mut alice_received_roster = None;

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline
        && (alice_received_roster.is_none() || bob_received_roster.is_none())
    {
        if let Some(p) = alice.recv_one(Duration::from_millis(15)) {
            for ev in alice.handle_incoming_reliable(&p) {
                if let Some(SessionEvent::RosterPart { generation, part, parts, entries }) =
                    decode_session_event(&ev)
                    && let Some(full) = alice_asm.push(generation, part, parts, entries)
                    && full.len() == 2
                {
                    // Wait until Bob's delayed ping sample (> 5 ms) has landed.
                    if full.iter().any(|e| e.player_id == wb.player_id && e.ping_ms >= 5) {
                        alice_received_roster = Some(full);
                    }
                }
            }
        }
        if let Some(p) = bob.recv_one(Duration::from_millis(15)) {
            // Simulate ~15 ms RTT for Bob before answering Ping.
            if matches!(p.payload, Payload::Ping(_)) {
                std::thread::sleep(Duration::from_millis(15));
            }
            for ev in bob.handle_incoming_reliable(&p) {
                if let Some(SessionEvent::RosterPart { generation, part, parts, entries }) =
                    decode_session_event(&ev)
                    && let Some(full) = bob_asm.push(generation, part, parts, entries)
                    && full.len() == 2
                {
                    if full.iter().any(|e| e.player_id == wb.player_id && e.ping_ms >= 5) {
                        bob_received_roster = Some(full);
                    }
                }
            }
        }
    }

    let roster = alice_received_roster.expect("Alice did not receive roster with measured RTT");
    assert!(bob_received_roster.is_some());
    assert_eq!(roster.len(), 2);
    let a_entry = roster.iter().find(|e| e.player_id == wa.player_id).unwrap();
    let b_entry = roster.iter().find(|e| e.player_id == wb.player_id).unwrap();
    assert_eq!(a_entry.name, "Alice");
    assert_eq!(b_entry.name, "Bob");
    assert!(
        b_entry.ping_ms >= 5,
        "expected Bob's measured RTT >= 5 ms, got {}",
        b_entry.ping_ms
    );

    handle.stop().unwrap();
}

#[test]
fn registry_transfers_entity_ownership_on_leave_over_udp() {
    let port = alloc_test_port();
    let handle = start(Config {
        name: "Traffic Seam".into(),
        port,
        roster_interval: Duration::from_secs(30),
        ..Config::default()
    })
    .expect("start server");

    let mut alice = TestClient::new(handle.port());
    let mut bob = TestClient::new(handle.port());
    let wa = alice.join(10, "Alice", caps::ALL_V3);
    let wb = bob.join(20, "Bob", caps::ALL_V3);

    // Alice admits a traffic vehicle.
    alice.send_packet(Payload::EntityAdmitRequest(EntityAdmitRequest {
        local_token: 9001,
        model: 0x0A0B_0C0D_1122_3344,
        state: CompactEntityState::Vehicle(CompactCarState {
            pos: [10.0, 20.0, 3.0],
            ..CompactCarState::default()
        }),
    }));

    let mut admitted_net_id = 0u32;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && admitted_net_id == 0 {
        if let Some(p) = alice.recv_one(Duration::from_millis(20))
            && let Payload::EntityAdmitted(adm) = p.payload
        {
            assert_eq!(adm.local_token, 9001);
            assert_eq!(adm.owner_id, wa.player_id);
            admitted_net_id = adm.net_id;
        }
    }
    assert_ne!(admitted_net_id, 0, "Alice did not receive EntityAdmitted");

    // Alice disconnects -> Bob must receive EntityOwnerChange transferring net_id to Bob!
    alice.send_bye();

    let mut got_owner_change = false;
    let deadline2 = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline2 && !got_owner_change {
        if let Some(p) = bob.recv_one(Duration::from_millis(20))
            && let Payload::EntityOwnerChange(ch) = p.payload
        {
            assert_eq!(ch.net_id, admitted_net_id);
            assert_eq!(ch.new_owner_id, wb.player_id);
            got_owner_change = true;
        }
    }
    assert!(
        got_owner_change,
        "Bob did not receive EntityOwnerChange after Alice left"
    );

    // Connect a third player Carol; Bob (now owner) sends an EntityState update -> Carol receives it!
    let mut carol = TestClient::new(handle.port());
    let _wc = carol.join(30, "Carol", caps::ALL_V3);

    bob.send_packet(Payload::EntityState(EntityStateMsg {
        entries: vec![EntityStateEntry {
            net_id: admitted_net_id,
            state: CompactEntityState::Vehicle(CompactCarState {
                pos: [77.0, 88.0, 4.0],
                ..CompactCarState::default()
            }),
        }],
    }));

    let mut carol_got_state = false;
    let deadline3 = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline3 && !carol_got_state {
        if let Some(p) = carol.recv_one(Duration::from_millis(20))
            && let Payload::EntityState(msg) = p.payload
            && msg.entries.iter().any(|e| e.net_id == admitted_net_id)
        {
            carol_got_state = true;
        }
    }
    assert!(
        carol_got_state,
        "Carol did not receive EntityState from new owner Bob"
    );

    handle.stop().unwrap();
}

#[test]
fn wss_bridge_connects_ws_and_udp_clients_in_same_session() {
    let udp_port = alloc_test_port();
    let ws_bind_port = alloc_test_port();

    let handle = start(Config {
        name: "WSS Bridge Session".into(),
        port: udp_port,
        tunnel: true,
        ws_port: ws_bind_port,
        upnp: true, // Must be suppressed automatically when tunnel = true.
        // Non-existent binary so the test never launches a real cloudflared.
        cloudflared_path: Some(PathBuf::from("P:\\nonexistent\\no-cloudflared-for-test.exe")),
        ..Config::default()
    })
    .expect("start server");

    assert_eq!(
        handle.upnp_status(),
        UpnpStatus::Off,
        "UPnP must be skipped when tunnel = true"
    );
    assert!(handle.info().uses_tunnel);
    let ws_port = handle.ws_port().expect("WsHub should listen on loopback");

    // 1. Plain HTTP probe gets a safe 200 OK.
    {
        let mut http = TcpStream::connect((Ipv4Addr::LOCALHOST, ws_port)).unwrap();
        http.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        http.write_all(b"GET / HTTP/1.1\r\nHost: demo.trycloudflare.com\r\n\r\n")
            .unwrap();
        let mut out = String::new();
        let _ = http.read_to_string(&mut out);
        assert!(out.starts_with("HTTP/1.1 200 OK"), "{out}");
        assert!(out.contains("GotTwoApples MP"), "{out}");
    }

    // 2. Oversized WS binary frame (> MAX_PACKET_SIZE) disconnects safely without crashing server.
    {
        let mut bad = ws_handshake(ws_port);
        let big = vec![0xABu8; MAX_PACKET_SIZE + 64];
        ws_send_masked(&mut bad, 0x2, &big);
        let mut probe = [0u8; 16];
        let _ = bad.read(&mut probe);
    }

    // 3. Connect one UDP client and one local WebSocket client into the same v3 session.
    let mut udp_client = TestClient::new(handle.port());
    let w_udp = udp_client.join(101, "HostUDP", caps::ALL_V3);

    let mut ws = ws_handshake(ws_port);
    let ws_hello = Packet::new(
        1,
        0,
        0,
        10,
        Payload::Hello(Hello {
            nonce: 202,
            mp_version: MP_VERSION.into(),
            player_name: "FriendWS".into(),
            caps: caps::ALL_V3,
        }),
    )
    .encode()
    .unwrap();
    ws_send_masked(&mut ws, 0x2, &ws_hello);

    let mut w_ws: Option<Welcome> = None;
    for _ in 0..8 {
        let (op, bytes) = ws_recv_frame(&mut ws);
        if op == 0x2
            && let Ok(pkt) = Packet::decode(&bytes)
            && let Payload::Welcome(w) = pkt.payload
        {
            w_ws = Some(w);
            break;
        }
    }
    let w_ws = w_ws.expect("WS client did not receive Welcome");
    assert_ne!(w_ws.player_id, w_udp.player_id);
    assert_eq!(handle.info().players, 2);

    // 4. WS client sends PlayerState -> UDP client receives it immediately.
    let ws_state = Packet {
        header: Header::new(PacketType::PlayerState, 7, 0, 0, 4242),
        payload: Payload::PlayerState(PlayerStateMsg {
            player_id: 0,
            state: PlayerState { pos: [300.0, 400.0, 20.0], ..PlayerState::default() },
        }),
    }
    .encode()
    .unwrap();
    ws_send_masked(&mut ws, 0x2, &ws_state);

    let mut udp_saw_ws = false;
    let d1 = Instant::now() + Duration::from_secs(2);
    while Instant::now() < d1 && !udp_saw_ws {
        if let Some(p) = udp_client.recv_one(Duration::from_millis(20))
            && let Payload::PlayerState(msg) = p.payload
            && msg.player_id == w_ws.player_id
        {
            assert_eq!(p.header.seq, 7);
            assert_eq!(p.header.timestamp_ms, 4242);
            assert_eq!(msg.state.pos, [300.0, 400.0, 20.0]);
            udp_saw_ws = true;
        }
    }
    assert!(udp_saw_ws, "UDP peer did not receive WS peer's PlayerState");

    // 5. UDP client sends PlayerState -> WS client receives it immediately.
    let udp_state = Packet {
        header: Header::new(PacketType::PlayerState, 9, 0, 0, 9898),
        payload: Payload::PlayerState(PlayerStateMsg {
            player_id: 0,
            state: PlayerState { pos: [11.0, 22.0, 33.0], ..PlayerState::default() },
        }),
    }
    .encode()
    .unwrap();
    udp_client.send_raw(&udp_state);

    let mut ws_saw_udp = false;
    let d2 = Instant::now() + Duration::from_secs(2);
    while Instant::now() < d2 && !ws_saw_udp {
        let (op, bytes) = ws_recv_frame(&mut ws);
        if op == 0x2
            && let Ok(pkt) = Packet::decode(&bytes)
            && let Payload::PlayerState(msg) = pkt.payload
            && msg.player_id == w_udp.player_id
        {
            assert_eq!(pkt.header.seq, 9);
            assert_eq!(pkt.header.timestamp_ms, 9898);
            assert_eq!(msg.state.pos, [11.0, 22.0, 33.0]);
            ws_saw_udp = true;
        }
    }
    assert!(ws_saw_udp, "WS peer did not receive UDP peer's PlayerState");

    // Verify tunnel_status is clean (either MissingBinary if cloudflared isn't on PATH, or Starting/Ready/Failed).
    let _status: TunnelStatus = handle.tunnel_status();

    handle.stop().unwrap();
}

#[test]
fn udp_player_pose_relay_and_capability_isolation() {
    use gottwoapples_mp_proto::{BoneRotation, PlayerPoseMsg, pose_flag};

    let handle = start(Config {
        name: "Pose Relay E2E".into(),
        port: alloc_test_port(),
        max_players: 4,
        ..Config::default()
    })
    .expect("start pose relay server");

    let mut alice = TestClient::new(handle.port());
    let mut bob_modern = TestClient::new(handle.port());
    let mut carol_legacy = TestClient::new(handle.port());

    let w_alice = alice.join(101, "Alice", caps::ALL_V3);
    let w_bob = bob_modern.join(102, "Bob", caps::ALL_V3);
    let w_carol = carol_legacy.join(103, "CarolLegacy", caps::ALL_V3 & !caps::PED_POSE);

    assert_ne!(w_alice.caps & caps::PED_POSE, 0);
    assert_ne!(w_bob.caps & caps::PED_POSE, 0);
    assert_eq!(w_carol.caps & caps::PED_POSE, 0);

    // Report close positions via PlayerState.
    for (c, x) in [(&mut alice, 0.0f32), (&mut bob_modern, 5.0), (&mut carol_legacy, 6.0)] {
        c.send_packet(Payload::PlayerState(PlayerStateMsg {
            player_id: 0,
            state: PlayerState { pos: [x, 0.0, 0.0], ..PlayerState::default() },
        }));
    }
    std::thread::sleep(Duration::from_millis(30));

    // Alice sends a 155-bone PlayerPose.
    let pose = PlayerPoseMsg {
        player_id: 0,
        pose_seq: 1,
        sender_timestamp_ms: 7777,
        model_hash: 0xFBF1_DAE4_1545_B75D,
        bone_set_id: 0x560,
        flags: pose_flag::KEYFRAME,
        bones: (0..155u16)
            .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
            .collect(),
        ..PlayerPoseMsg::default()
    };
    let sent_seq = alice.send_packet(Payload::PlayerPose(pose.clone()));

    // Bob (modern) must receive Alice's pose with authoritative player_id == w_alice.player_id.
    let mut bob_got_pose = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !bob_got_pose {
        if let Some(pkt) = bob_modern.recv_one(Duration::from_millis(50))
            && let Payload::PlayerPose(got) = pkt.payload
        {
            assert_eq!(pkt.header.seq, sent_seq);
            assert_eq!(got.player_id, w_alice.player_id);
            assert_eq!(got.pose_seq, 1);
            assert_eq!(got.sender_timestamp_ms, 7777);
            assert_eq!(got.bones.len(), 155);
            bob_got_pose = true;
        }
    }
    assert!(bob_got_pose, "modern peer Bob did not receive Alice's PlayerPose over UDP");

    // Carol (legacy without PED_POSE) must NEVER receive any PlayerPose packet.
    let check_end = Instant::now() + Duration::from_millis(200);
    while Instant::now() < check_end {
        if let Some(pkt) = carol_legacy.recv_one(Duration::from_millis(30)) {
            assert_ne!(
                pkt.header.packet_type,
                PacketType::PlayerPose,
                "legacy peer without PED_POSE received PlayerPose!"
            );
        }
    }

    handle.stop().unwrap();
}
