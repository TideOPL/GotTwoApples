// SPDX-License-Identifier: GPL-3.0-or-later
//! The real server on a real UDP port, run the way the `gottwoapples-server` program runs it, joined by two
//! players speaking protocol v2 through `gottwoapples_coop_proto::client`: joining, snapshots both ways
//! with their extension records, player states passed on at once (player updates), a car the
//! server owns, world sync, the server clock, kicking and stopping.

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gottwoapples_coop_proto::client::{Client, ClientEvent, Closed};
use gottwoapples_coop_proto::{
    ActionState, DisconnectReason, PedLooks, PlayerState, ServerInfo, VehLooks, VehicleState, World, act, ext, pflag,
};
use gottwoapples_server::{Config, Event, WorldMode, run};

/// A port from the range this machine set aside for tests (`HANGAR_PORT_BASE`), else any free one.
fn port(offset: u16) -> u16 {
    std::env::var("HANGAR_PORT_BASE").ok().and_then(|b| b.parse::<u16>().ok()).map_or(0, |b| b + offset)
}

/// A player: a socket and the protocol client.
struct Peer {
    sock: UdpSocket,
    server: SocketAddr,
    client: Client,
}

impl Peer {
    fn new(name: &str, local_port: u16, server_port: u16) -> Self {
        let sock = UdpSocket::bind(("127.0.0.1", local_port)).expect("bind a player socket");
        sock.set_nonblocking(true).unwrap();
        Self { sock, server: SocketAddr::from(([127, 0, 0, 1], server_port)), client: Client::new(name, Instant::now()) }
    }

    fn send(&self, bytes: &[u8]) {
        let _ = self.sock.send_to(bytes, self.server);
    }

    /// Sends what is due and returns what happened.
    fn pump(&mut self) -> Vec<ClientEvent> {
        let mut events: Vec<ClientEvent> = self.client.poll(Instant::now()).into_iter().collect();
        let mut buf = [0u8; 2048];
        loop {
            match self.sock.recv_from(&mut buf) {
                Ok((n, _)) => events.extend(self.client.receive(&buf[..n], Instant::now())),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                // Windows reports an earlier send to a closed port here: carry on.
                Err(_) => {}
            }
        }
        for b in self.client.take_outgoing() {
            self.send(&b);
        }
        events
    }
}

#[test]
fn two_players_meet_on_a_real_server_then_one_is_kicked() {
    let cfg = Config { name: "Test Srv".into(), port: port(0), world: WorldMode::Fixed, time: (21, 30), minute_secs: 0.0, weather: 4, tunnel: false, upnp: false, ..Config::default() };
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let net = {
        let stop = stop.clone();
        std::thread::spawn(move || run(cfg, cmd_rx, ev_tx, stop))
    };
    let server_port = match ev_rx.recv_timeout(Duration::from_secs(5)).expect("server starts") {
        Event::Ready { port: p, v4, .. } => {
            assert!(v4, "IPv4 is open");
            if port(0) != 0 {
                assert_eq!(p, port(0));
            }
            p
        }
        other => panic!("{other:?}"),
    };

    let mut tester = Peer::new("Tester", port(1), server_port);
    let mut buddy = Peer::new("Buddy", port(2), server_port);

    let tester_actions = ActionState { jumps: 3, stance: 1, ..ActionState::default() };
    let tester_looks = PedLooks { version: 9, outfit: 0x55, items: vec![(7 << 32) | 8] };
    let buddy_actions = ActionState { flags: act::AIMING, aim_at: [1.0, 2.0, 3.0], shots: 4, ..ActionState::default() };
    let buddy_looks = PedLooks { version: 1, outfit: 0x77, items: vec![5, 6] };
    let car_looks = VehLooks { version: 4, livery: 2, mods: vec![(10, 11)], kit: Some(gottwoapples_coop_proto::VehKit { kit: 12, preset: 13 }) };
    const CAR: u64 = 0xC0FFEE;

    let (mut saw_buddy, mut saw_buddy_looks, mut saw_car, mut saw_car_looks, mut world_ok, mut info_ok) = (false, false, false, false, false, false);
    let (mut buddy_saw_tester, mut tester_states, mut tester_looks_seen, mut buddy_controls) = (false, 0u32, 0u32, false);
    let (mut last_tester_seq, mut last_server_time) = (None, 0u32);
    let mut buddy_updates = 0u32;
    let mut buddy_car: Option<u16> = None;
    let until = Instant::now() + Duration::from_secs(10);
    let mut frame = 0u32;
    while Instant::now() < until
        && !(saw_buddy && saw_buddy_looks && saw_car && saw_car_looks && world_ok && info_ok && buddy_saw_tester && buddy_controls && tester_states >= 30 && buddy_updates >= 10)
    {
        frame += 1;
        let buddy_id = buddy.client.player_id();
        for ev in tester.pump() {
            match ev {
                ClientEvent::Joined(w) => assert_eq!(w.server_name, "Test Srv"),
                ClientEvent::Snapshot(s) => {
                    last_server_time = last_server_time.max(s.server_time);
                    world_ok |= s.world == Some(World { hour: 21, minute: 30, weather: 4 });
                    info_ok |= s.info == ServerInfo { players: 2, max_players: 8 };
                    for p in s.players.iter().filter(|p| Some(p.id) == buddy_id) {
                        assert_eq!(p.name, "Buddy");
                        saw_buddy |= p.state.weapon_hash == 0x1234_5678
                            && p.state.is_driving()
                            && Some(p.state.vehicle_id) == buddy_car
                            && ext::find(&p.ext, ext::TAG_ACTIONS).and_then(ActionState::from_bytes) == Some(buddy_actions);
                        saw_buddy_looks |= ext::find(&p.ext, ext::TAG_PED_LOOKS).and_then(PedLooks::from_bytes).as_ref() == Some(&buddy_looks);
                    }
                    for v in &s.vehicles {
                        if v.state.model == CAR {
                            assert_eq!(Some(v.controller), buddy_id, "the driver controls the car");
                            if let Some(id) = buddy_car {
                                assert_eq!(v.id, id);
                            }
                            saw_car |= v.state.pos[0] > 110.0;
                            saw_car_looks |= ext::find(&v.ext, ext::TAG_VEH_LOOKS).and_then(VehLooks::from_bytes).as_ref() == Some(&car_looks);
                        }
                    }
                    assert_eq!(s.controlled_by(tester.client.player_id().unwrap()).count(), 0);
                }
                ClientEvent::PlayerUpdate(u) => {
                    // Buddy's state the moment the server took it, with the actions it carried.
                    assert_eq!(Some(u.id), buddy_id, "only buddy's states come to tester");
                    assert_eq!(u.state.weapon_hash, 0x1234_5678);
                    assert_eq!(ext::find(&u.ext, ext::TAG_ACTIONS).and_then(ActionState::from_bytes), Some(buddy_actions));
                    assert!(ext::find(&u.ext, ext::TAG_TRAFFIC).is_none());
                    buddy_updates += 1;
                }
                ClientEvent::Closed(c) => panic!("tester closed early: {}", c.message()),
                ClientEvent::Assigned { .. } => panic!("tester registered nothing"),
                ClientEvent::Traffic(_) | ClientEvent::TrafficRole(_) | ClientEvent::TrafficHits(_) | ClientEvent::Dispatch(_) => {
                    panic!("traffic sent to a client that does not share it")
                }
                ClientEvent::Life(_) => panic!("kill / wreck events sent although nobody saw any"),
            }
        }
        for ev in buddy.pump() {
            match ev {
                ClientEvent::Assigned { local_id: 1, vehicle_id } => buddy_car = Some(vehicle_id),
                ClientEvent::Snapshot(s) => {
                    buddy_controls |= buddy_car.is_some() && s.controlled_by(buddy.client.player_id().unwrap()).any(|v| Some(v.id) == buddy_car);
                    for p in s.players.iter().filter(|p| p.name == "Tester") {
                        buddy_saw_tester |= ext::find(&p.ext, ext::TAG_ACTIONS).and_then(ActionState::from_bytes) == Some(tester_actions);
                        if last_tester_seq != Some(p.seq) {
                            last_tester_seq = Some(p.seq);
                            tester_states += 1;
                        }
                        if let Some(l) = ext::find(&p.ext, ext::TAG_PED_LOOKS).and_then(PedLooks::from_bytes) {
                            assert_eq!(l, tester_looks);
                            tester_looks_seen += 1;
                        }
                    }
                }
                ClientEvent::Closed(c) => panic!("buddy closed early: {}", c.message()),
                _ => {}
            }
        }

        // What each game would send this tick.
        let mut e = Vec::new();
        ext::push(&mut e, ext::TAG_ACTIONS, &tester_actions.to_bytes());
        if frame % 20 == 1 {
            ext::push(&mut e, ext::TAG_PED_LOOKS, &tester_looks.to_bytes());
        }
        let me = PlayerState { pos: [100.0, 200.0, 30.0], ped_model: 0xAB, ..PlayerState::default() };
        if let Some(b) = tester.client.state(World { hour: 9, minute: 0, weather: 1 }, &me, &e) {
            tester.send(&b);
        }
        let mut e = Vec::new();
        ext::push(&mut e, ext::TAG_ACTIONS, &buddy_actions.to_bytes());
        if frame % 20 == 1 {
            ext::push(&mut e, ext::TAG_PED_LOOKS, &buddy_looks.to_bytes());
        }
        let x = 110.0 + frame as f32 * 0.1;
        let seat = PlayerState {
            pos: [x, 205.0, 30.0],
            weapon_hash: 0x1234_5678,
            flags: pflag::IN_VEHICLE,
            vehicle_id: buddy_car.unwrap_or(0),
            ..PlayerState::default()
        };
        if let Some(b) = buddy.client.state(World { hour: 15, minute: 0, weather: 2 }, &seat, &e) {
            buddy.send(&b);
        }
        let mut ce = Vec::new();
        if frame % 20 == 1 {
            ext::push(&mut ce, ext::TAG_VEH_LOOKS, &car_looks.to_bytes());
        }
        let car = VehicleState { model: CAR, pos: [x, 205.0, 30.0], vel: [2.0, 0.0, 0.0], flags: 1, ..VehicleState::default() };
        if let Some(b) = buddy.client.vehicle(0, 1, &car, &ce) {
            buddy.send(&b);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(buddy_car.is_some(), "the server gave buddy's car an id");
    assert!(saw_buddy, "tester sees buddy driving, armed, aiming");
    assert!(saw_buddy_looks, "and dressed");
    assert!(saw_car && saw_car_looks, "tester sees buddy's car, moving, and how it looks");
    assert!(buddy_controls, "buddy's snapshots say buddy controls the car");
    assert!(buddy_saw_tester, "buddy sees what tester is doing");
    assert!(tester.client.player_updates() && buddy_updates >= 10, "buddy's states reach tester at once too ({buddy_updates} updates)");
    assert!(tester_looks_seen >= 1, "looks are relayed");
    assert!(tester_looks_seen < tester_states, "looks are not in every update ({tester_looks_seen} of {tester_states})");
    assert!(world_ok, "the server's fixed clock and weather reach the players");
    assert!(info_ok, "player count");
    // The server clock estimate is running and close to the last snapshot's stamp.
    let est = tester.client.clock.now(Instant::now()).expect("a clock estimate");
    let last = i64::from(last_server_time);
    assert!(est >= last - 100 && est < last + 2000, "estimate {est} vs last stamp {last}");

    // Kicked from the console: the client is told why.
    cmd_tx.send("kick tester".into()).unwrap();
    let mut closed = None;
    let until = Instant::now() + Duration::from_secs(5);
    while closed.is_none() && Instant::now() < until {
        closed = tester.pump().into_iter().find_map(|e| if let ClientEvent::Closed(c) = e { Some(c) } else { None });
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(closed, Some(Closed::Server(DisconnectReason::Kicked)));
    assert!(tester.client.closed().unwrap().message().contains("kicked"));

    // Stopped: buddy is told too.
    cmd_tx.send("stop".into()).unwrap();
    let mut closed = None;
    let until = Instant::now() + Duration::from_secs(5);
    while closed.is_none() && Instant::now() < until {
        closed = buddy.pump().into_iter().find_map(|e| if let ClientEvent::Closed(c) = e { Some(c) } else { None });
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(closed, Some(Closed::Server(DisconnectReason::ServerStopped)));
    net.join().unwrap().unwrap();
    assert!(stop.load(Ordering::Relaxed));
    let lines: Vec<String> = ev_rx.try_iter().filter_map(|e| if let Event::Line(l) = e { Some(l) } else { None }).collect();
    assert!(lines.iter().any(|l| l.contains("Tester joined")), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains("Kicked Tester")), "{lines:?}");
}
