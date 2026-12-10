// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for the loopback WebSocket hub (`server::ws`) and Cloudflare Tunnel server
//! mode (`tunnel = true`): mixed UDP + WebSocket `MYCP` v2 round-trip, plain HTTP probe safety,
//! oversized frame rejection, and UPnP suppression when tunneling.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gottwoapples_coop_proto::{COOP_MAX_PACKET, Hello, Packet, PlayerState, StateMsg, World, caps};
use gottwoapples_server::{Config, Event, UpnpStatus, start};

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
    assert!(text.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{text}");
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
    let masked: Vec<u8> = payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]).collect();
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
fn mixed_udp_and_websocket_clients_play_together_and_upnp_is_skipped() {
    let host = start(Config {
        name: "Tunnel Mix".into(),
        port: 0,
        tunnel: true,
        upnp: true,
        // Deliberately point at a non-existent binary so the test never touches external Cloudflare.
        cloudflared_path: Some(PathBuf::from("P:\\nonexistent\\no-cloudflared-for-test.exe")),
        ..Config::default()
    })
    .expect("start server");

    assert!(matches!(host.events().recv_timeout(Duration::from_secs(2)), Ok(Event::Ready { .. })));
    assert_eq!(host.upnp(), UpnpStatus::Off, "UPnP must be skipped when tunnel = true");
    let ws_port = host.ws_port().expect("WsHub should listen on loopback when tunnel = true");

    // 1. Plain HTTP probe gets a clean 200 OK without leaking IPs or server details.
    {
        let mut http = TcpStream::connect((Ipv4Addr::LOCALHOST, ws_port)).unwrap();
        http.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        http.write_all(b"GET / HTTP/1.1\r\nHost: example.trycloudflare.com\r\n\r\n").unwrap();
        let mut out = String::new();
        let _ = http.read_to_string(&mut out);
        assert!(out.starts_with("HTTP/1.1 200 OK"), "{out}");
        assert!(out.contains("GotTwoApples"), "{out}");
    }

    // 2. Oversized WS frame (> COOP_MAX_PACKET) disconnects cleanly without hurting the server.
    {
        let mut bad = ws_handshake(ws_port);
        let big = vec![0xAAu8; COOP_MAX_PACKET + 32];
        ws_send_masked(&mut bad, 0x2, &big);
        let mut probe = [0u8; 16];
        let _ = bad.read(&mut probe);
    }

    // 3. Connect one UDP peer (host loopback) and one WebSocket peer (remote via tunnel).
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let udp_srv = SocketAddr::from((Ipv4Addr::LOCALHOST, host.port()));

    let mut ws = ws_handshake(ws_port);

    let hello_udp = Packet::Hello(Hello {
        nonce: 111,
        name: "HostUDP".into(),
        caps: caps::PLAYER_UPDATES,
    })
    .encode();
    udp.send_to(&hello_udp, udp_srv).unwrap();

    let hello_ws = Packet::Hello(Hello {
        nonce: 222,
        name: "FriendWS".into(),
        caps: caps::PLAYER_UPDATES,
    })
    .encode();
    ws_send_masked(&mut ws, 0x2, &hello_ws);

    // Wait for Welcome on both transports.
    let mut udp_buf = [0u8; COOP_MAX_PACKET + 1];
    let (n, _) = udp.recv_from(&mut udp_buf).unwrap();
    let udp_welcome = match Packet::decode(&udp_buf[..n]).unwrap() {
        Packet::Welcome(w) => w,
        other => panic!("expected Welcome on UDP, got {other:?}"),
    };

    let (op, ws_welcome_bytes) = ws_recv_frame(&mut ws);
    assert_eq!(op, 0x2);
    let ws_welcome = match Packet::decode(&ws_welcome_bytes).unwrap() {
        Packet::Welcome(w) => w,
        other => panic!("expected Welcome on WS, got {other:?}"),
    };
    assert_ne!(udp_welcome.player_id, ws_welcome.player_id);

    // Send a WS player state and verify the UDP host receives it in a snapshot or player update.
    let ws_state = Packet::State(StateMsg {
        session: ws_welcome.session,
        seq: 1,
        state: PlayerState {
            pos: [120.0, 240.0, 15.0],
            ..PlayerState::default()
        },
        world: World::default(),
        ext: Vec::new(),
    })
    .encode();
    ws_send_masked(&mut ws, 0x2, &ws_state);

    let udp_state = Packet::State(StateMsg {
        session: udp_welcome.session,
        seq: 1,
        state: PlayerState {
            pos: [125.0, 240.0, 15.0],
            ..PlayerState::default()
        },
        world: World::default(),
        ext: Vec::new(),
    })
    .encode();
    udp.send_to(&udp_state, udp_srv).unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut udp_saw_ws_friend = false;
    while Instant::now() < deadline && !udp_saw_ws_friend {
        if let Ok((n, _)) = udp.recv_from(&mut udp_buf)
            && let Ok(pkt) = Packet::decode(&udp_buf[..n])
        {
            match pkt {
                Packet::Snapshot(snap) => {
                    if snap.players.iter().any(|p| p.id == ws_welcome.player_id && p.name == "FriendWS") {
                        udp_saw_ws_friend = true;
                    }
                }
                Packet::PlayerUpdate(pu) if pu.id == ws_welcome.player_id => {
                    udp_saw_ws_friend = true;
                }
                _ => {}
            }
        }
    }
    assert!(udp_saw_ws_friend, "UDP host did not receive WebSocket friend's state");

    // Verify WS friend also receives snapshots from the server.
    let mut ws_saw_udp_host = false;
    let deadline2 = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline2 && !ws_saw_udp_host {
        let (op, bytes) = ws_recv_frame(&mut ws);
        if op == 0x2
            && let Ok(Packet::Snapshot(snap)) = Packet::decode(&bytes)
            && snap.players.iter().any(|p| p.id == udp_welcome.player_id && p.name == "HostUDP")
        {
            ws_saw_udp_host = true;
        }
    }
    assert!(ws_saw_udp_host, "WebSocket friend did not receive UDP host's state");

    host.stop().unwrap();
}
