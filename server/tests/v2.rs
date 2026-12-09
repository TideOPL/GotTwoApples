// SPDX-License-Identifier: GPL-3.0-or-later
//! Protocol v2 flows over real UDP: a server-owned car changing hands, old (v1) and future
//! trainers turned away with something they can show, a v2 client finding out its server is an
//! old one, and the server running inside another program ("Host in Your Game").

use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use gottwoapples_coop_proto::client::{Client, ClientEvent, Closed};
use gottwoapples_coop_proto::{
    COOP_PROTO_VER, DisconnectReason, Hello, Packet, PlayerState, ServerInfo, Snapshot, VehicleState, World, peek_version, pflag, v1,
};
use gottwoapples_server::{Config, Event, start};

/// A port from the range this machine set aside for tests (`HANGAR_PORT_BASE`), else any free one.
fn port(offset: u16) -> u16 {
    std::env::var("HANGAR_PORT_BASE").ok().and_then(|b| b.parse::<u16>().ok()).map_or(0, |b| b + offset)
}

struct Peer {
    sock: UdpSocket,
    server: SocketAddr,
    client: Client,
    /// The newest whole snapshot (parts of one tick put together).
    last: Option<Snapshot>,
}

impl Peer {
    fn new(name: &str, local_port: u16, server_port: u16) -> Self {
        let sock = UdpSocket::bind(("127.0.0.1", local_port)).expect("bind a player socket");
        sock.set_nonblocking(true).unwrap();
        Self { sock, server: SocketAddr::from(([127, 0, 0, 1], server_port)), client: Client::new(name, Instant::now()), last: None }
    }

    fn send(&self, bytes: Option<Vec<u8>>) {
        if let Some(b) = bytes {
            let _ = self.sock.send_to(&b, self.server);
        }
    }

    fn pump(&mut self) -> Vec<ClientEvent> {
        let mut events: Vec<ClientEvent> = self.client.poll(Instant::now()).into_iter().collect();
        let mut buf = [0u8; 2048];
        loop {
            match self.sock.recv_from(&mut buf) {
                Ok((n, _)) => events.extend(self.client.receive(&buf[..n], Instant::now())),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => {}
            }
        }
        for b in self.client.take_outgoing() {
            let _ = self.sock.send_to(&b, self.server);
        }
        for e in &events {
            if let ClientEvent::Snapshot(s) = e {
                match &mut self.last {
                    Some(l) if l.tick == s.tick => {
                        l.players.extend(s.players.iter().cloned());
                        l.vehicles.extend(s.vehicles.iter().cloned());
                    }
                    _ => self.last = Some(s.clone()),
                }
            }
        }
        events
    }

    fn id(&self) -> u16 {
        self.client.player_id().expect("joined")
    }

    fn car_in_last(&self, id: u16) -> Option<(u16, [f32; 3])> {
        self.last.as_ref()?.vehicles.iter().find(|v| v.id == id).map(|v| (v.controller, v.state.pos))
    }
}

fn on_foot(x: f32) -> PlayerState {
    PlayerState { pos: [x, 0.0, 0.0], ..PlayerState::default() }
}

fn driver(x: f32, vehicle_id: u16) -> PlayerState {
    PlayerState { pos: [x, 0.0, 0.0], flags: pflag::IN_VEHICLE, vehicle_id, seat: 0, ..PlayerState::default() }
}

fn car(x: f32) -> VehicleState {
    VehicleState { model: 0xFA57, pos: [x, 0.0, 0.0], ..VehicleState::default() }
}

const NOON: World = World { hour: 12, minute: 0, weather: -1 };

/// Runs both players at 20 Hz until `done` says so (or 8 s pass); `tick` sends what each one sends.
fn run(ann: &mut Peer, bob: &mut Peer, mut tick: impl FnMut(&mut Peer, &mut Peer, u32), mut done: impl FnMut(&Peer, &Peer) -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(8);
    let mut frame = 0;
    while Instant::now() < until {
        frame += 1;
        for p in [&mut *ann, &mut *bob] {
            for e in p.pump() {
                if let ClientEvent::Closed(c) = e {
                    panic!("closed: {}", c.message());
                }
            }
        }
        if ann.client.is_joined() && bob.client.is_joined() {
            if done(ann, bob) {
                return true;
            }
            tick(ann, bob, frame);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn a_server_owned_car_changes_hands() {
    let server = start(Config { name: "Cars".into(), port: port(3), ..Config::default() }).expect("start the server");
    let mut ann = Peer::new("Ann", port(4), server.port());
    let mut bob = Peer::new("Bob", port(5), server.port());

    // Ann gets into a car and drives off: she registers it, and drives it by its new id.
    let mut x = 0.0f32;
    let ok = run(
        &mut ann,
        &mut bob,
        |ann, bob, _| {
            x += 0.5;
            let id = ann.client.vehicle_id_for(7).unwrap_or(0);
            let s = ann.client.state(NOON, &driver(x, id), &[]);
            ann.send(s);
            let v = ann.client.vehicle(0, 7, &car(x), &[]);
            ann.send(v);
            let s = bob.client.state(NOON, &on_foot(30.0), &[]);
            bob.send(s);
        },
        |ann, bob| {
            let Some(id) = ann.client.vehicle_id_for(7) else { return false };
            bob.car_in_last(id).is_some_and(|(c, pos)| c == ann.id() && pos[0] > 3.0)
        },
    );
    assert!(ok, "Bob sees Ann's car, controlled by Ann, moving");
    let id = ann.client.vehicle_id_for(7).unwrap();
    let parked = x;

    // Ann gets out and walks 200 m away: the empty car goes to Bob, who is 30 m from it.
    let ok = run(
        &mut ann,
        &mut bob,
        |ann, bob, _| {
            let s = ann.client.state(NOON, &on_foot(200.0), &[]);
            ann.send(s);
            // Ann keeps reporting the car while her snapshots say it is hers.
            if ann.last.as_ref().is_some_and(|s| s.controlled_by(ann.id()).any(|v| v.id == id)) {
                let v = ann.client.vehicle(id, 7, &car(parked), &[]);
                ann.send(v);
            }
            let s = bob.client.state(NOON, &on_foot(30.0), &[]);
            bob.send(s);
        },
        |ann, bob| {
            let bob_has_it = bob.last.as_ref().is_some_and(|s| s.controlled_by(bob.id()).any(|v| v.id == id));
            bob_has_it && ann.car_in_last(id).is_some_and(|(c, _)| c == bob.id())
        },
    );
    assert!(ok, "the car is handed to the nearest player, and Ann is told");

    // Bob takes the wheel and drives it to x = 60; Ann's reports for it no longer count.
    let mut bx = parked;
    let ok = run(
        &mut ann,
        &mut bob,
        |ann, bob, _| {
            bx = (bx + 2.0).min(60.0);
            let s = bob.client.state(NOON, &driver(bx, id), &[]);
            bob.send(s);
            let v = bob.client.vehicle(id, 0, &car(bx), &[]);
            bob.send(v);
            let s = ann.client.state(NOON, &on_foot(200.0), &[]);
            ann.send(s);
            let v = ann.client.vehicle(id, 7, &car(-100.0), &[]);
            ann.send(v);
        },
        |ann, _| {
            if let Some((_, pos)) = ann.car_in_last(id) {
                assert!(pos[0] > -100.0, "Ann's reports are ignored");
            }
            ann.car_in_last(id).is_some_and(|(c, pos)| c != 0 && pos[0] >= 60.0)
        },
    );
    assert!(ok, "Bob drives the car and everyone sees it move");
    assert_eq!(ann.car_in_last(id).unwrap().0, bob.id());
    server.stop().unwrap();
}

#[test]
fn old_and_future_trainers_are_turned_away() {
    let server = start(Config { name: "New".into(), port: port(6), ..Config::default() }).expect("start the server");
    let to = SocketAddr::from(([127, 0, 0, 1], server.port()));
    let recv = |sock: &UdpSocket| {
        sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut buf = [0u8; 2048];
        let (n, _) = sock.recv_from(&mut buf).expect("an answer");
        buf[..n].to_vec()
    };

    // An old trainer joins the way v1 builds do: HELLO, then STATE.
    let old = UdpSocket::bind(("127.0.0.1", port(7))).unwrap();
    old.send_to(&v1::probe_hello(4242, "Oldie").encode(), to).unwrap();
    let answer = recv(&old);
    let bye = v1::CoopPacket::decode(&answer).expect("an answer a v1 build can read");
    assert_eq!(bye.kind, v1::PKT_BYE);
    assert_ne!(bye.flags & v1::FLAG_SERVER, 0, "from the server, so the old trainer disconnects");
    assert_eq!(DisconnectReason::from_u32(bye.weapon_hash), Some(DisconnectReason::VersionMismatch));

    // A trainer from the future gets our own refusal, whose version byte tells it what we run.
    let future = UdpSocket::bind(("127.0.0.1", port(8))).unwrap();
    let mut hello = Packet::Hello(Hello { nonce: 9, name: "Future".into(), caps: 0 }).encode();
    hello[4] = COOP_PROTO_VER + 1;
    future.send_to(&hello, to).unwrap();
    let answer = recv(&future);
    assert_eq!(peek_version(&answer), Some(COOP_PROTO_VER));
    assert_eq!(Packet::decode(&answer), Ok(Packet::Kick(DisconnectReason::VersionMismatch)));

    // Neither joined, and the console says why.
    server.command("status");
    let until = Instant::now() + Duration::from_secs(3);
    let mut lines = Vec::new();
    while Instant::now() < until && !lines.iter().any(|l: &String| l.contains("0/8 players")) {
        if let Ok(Event::Line(l)) = server.events().recv_timeout(Duration::from_millis(100)) {
            lines.push(l);
        }
    }
    assert!(lines.iter().any(|l| l.contains("0/8 players")), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("older") && l.contains("v1")), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("newer") && l.contains(&format!("v{}", COOP_PROTO_VER + 1))), "{lines:?}");
    server.stop().unwrap();
}

#[test]
fn a_client_finds_out_its_server_is_an_old_one() {
    // An old (v1) server, as it behaved: silent to anything but v1, answers a HELLO with its info
    // packet, takes a BYE off its list.
    let old = UdpSocket::bind(("127.0.0.1", port(9))).unwrap();
    let old_port = old.local_addr().unwrap().port();
    let old_server = std::thread::spawn(move || {
        old.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        let (mut v2_seen, mut joined) = (0, None);
        let mut buf = [0u8; 2048];
        while Instant::now() < until {
            let Ok((n, src)) = old.recv_from(&mut buf) else { continue };
            match v1::CoopPacket::decode(&buf[..n]) {
                Some(p) if p.kind == v1::PKT_HELLO => {
                    joined = Some(p.peer_id);
                    let info = v1::server_state("Old Srv", ServerInfo { players: 1, max_players: 8 }, 12, 0, -1);
                    old.send_to(&info.encode(), src).unwrap();
                }
                Some(p) if p.kind == v1::PKT_BYE && Some(p.peer_id) == joined => return (v2_seen, true),
                Some(_) => {}
                None => v2_seen += 1,
            }
        }
        (v2_seen, false)
    });

    let mut c = Peer::new("Tester", port(10), old_port);
    let until = Instant::now() + Duration::from_secs(8);
    let mut closed = None;
    while closed.is_none() && Instant::now() < until {
        closed = c.pump().into_iter().find_map(|e| if let ClientEvent::Closed(c) = e { Some(c) } else { None });
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(closed, Some(Closed::Version { server: 1 }));
    let msg = c.client.closed().unwrap().message();
    assert!(msg.contains("older") && msg.contains("v1"), "{msg}");
    let (v2_seen, left) = old_server.join().unwrap();
    assert!(v2_seen >= 3, "it tried v2 first ({v2_seen} HELLOs)");
    assert!(left, "and took its probe back off the old server's list");
}

#[test]
fn the_server_runs_inside_a_game_and_says_goodbye_when_it_closes() {
    let host = start(Config { name: "Host Game".into(), port: port(11), ..Config::default() }).expect("start in process");
    if port(11) != 0 {
        assert_eq!(host.port(), port(11));
    }
    assert!(host.listening().0, "IPv4 is open");
    assert!(matches!(host.events().recv_timeout(Duration::from_secs(2)), Ok(Event::Ready { .. })));
    assert!(host.is_running());

    let mut me = Peer::new("Me", port(12), host.port());
    let until = Instant::now() + Duration::from_secs(5);
    let mut welcome = None;
    while welcome.is_none() && Instant::now() < until {
        welcome = me.pump().into_iter().find_map(|e| if let ClientEvent::Joined(w) = e { Some(w) } else { None });
        std::thread::sleep(Duration::from_millis(20));
    }
    let welcome = welcome.expect("joined the in-process server");
    assert_eq!((welcome.server_name.as_str(), welcome.info.max_players, welcome.stream_radius), ("Host Game", 8, 500));

    host.command("status");
    let until = Instant::now() + Duration::from_secs(3);
    let mut status = None;
    while status.is_none() && Instant::now() < until {
        status = host.poll_events().into_iter().find_map(|e| match e {
            Event::Line(l) if l.contains("players") => Some(l),
            _ => None,
        });
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = status.expect("command output comes back as events");
    assert!(status.contains("1/8 players") && status.contains(&format!("co-op v{COOP_PROTO_VER}")), "{status}");

    // The game closes: dropping the handle stops the server, and the player is told.
    drop(host);
    let until = Instant::now() + Duration::from_secs(3);
    let mut closed = None;
    while closed.is_none() && Instant::now() < until {
        closed = me.pump().into_iter().find_map(|e| if let ClientEvent::Closed(c) = e { Some(c) } else { None });
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(closed, Some(Closed::Server(DisconnectReason::ServerStopped)));
}
