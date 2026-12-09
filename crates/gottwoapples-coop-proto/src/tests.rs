// SPDX-License-Identifier: GPL-3.0-or-later
use std::time::{Duration, Instant};

use super::client::{self, Client, ClientEvent, Closed, Interpolator, ServerClock};
use super::*;

fn player(i: u16) -> PlayerState {
    PlayerState {
        pos: [100.0 + f32::from(i), -200.5, 30.25],
        vel: [1.5, -2.0, 0.25],
        heading_deg: 270.0,
        ped_model: 0xAABB_CCDD_0011_2233,
        weapon_hash: 0x1234_5678,
        flags: pflag::IN_VEHICLE,
        vehicle_id: 7,
        seat: 1,
    }
}

fn car(i: u16) -> VehicleState {
    VehicleState {
        model: 0xC0FF_EE00_0000_0001 + u64::from(i),
        pos: [10.0, 20.0 + f32::from(i), 5.0],
        rot: client::quat_from_heading(90.0),
        vel: [3.0, 0.0, -0.5],
        health: -400,
        steering: -127,
        flags: vflag::ENGINE_ON | vflag::LIGHTS | vflag::SIREN | vflag::HORN | vflag::DESTROYED,
    }
}

fn actions() -> ActionState {
    ActionState {
        flags: act::AIMING | act::IN_AIR,
        aim_at: [1.0, 2.0, 3.0],
        shots: 7,
        jumps: 2,
        ragdolls: 3,
        melees: 4,
        stance: 1,
        anim_dict: 9,
        anim_clip: 10,
        anim_flags: anim::LOOP,
        anim_seq: 5,
        walk_style: 12,
        wanted: Some(WantedLevel { stars: 3, copied: false }),
    }
}

fn ped_looks_ext() -> Vec<u8> {
    let mut e = Vec::new();
    ext::push(&mut e, ext::TAG_ACTIONS, &actions().to_bytes());
    ext::push(&mut e, ext::TAG_PED_LOOKS, &PedLooks { version: 3, outfit: 0xABC, items: (1..=40).collect() }.to_bytes());
    e
}

/// A car look with more parts than fit, and a kit: the biggest record there is (255 bytes).
fn car_looks() -> VehLooks {
    VehLooks {
        version: 5,
        livery: -1,
        mods: (0..40).map(|i| (i, i * 2)).collect(),
        kit: Some(VehKit { kit: 0x1234_5678, preset: 0x9ABC_DEF0 }),
    }
}

fn veh_looks_ext() -> Vec<u8> {
    let mut e = Vec::new();
    ext::push(&mut e, ext::TAG_VEH_LOOKS, &car_looks().to_bytes());
    e
}

fn roundtrip(p: Packet) -> Packet {
    let raw = p.encode();
    assert!(raw.len() <= COOP_MAX_PACKET, "{} bytes", raw.len());
    assert_eq!(peek_version(&raw), Some(COOP_PROTO_VER));
    let back = Packet::decode(&raw).unwrap_or_else(|e| panic!("{e:?} for {p:?}"));
    assert_eq!(back, p);
    back
}

#[test]
fn every_packet_kind_roundtrips() {
    roundtrip(Packet::Hello(Hello { nonce: 0xDEAD_BEEF, name: "Tester".into(), caps: caps::PLAYER_UPDATES }));
    roundtrip(Packet::State(StateMsg {
        session: 99,
        seq: 65535,
        world: World { hour: 21, minute: 30, weather: 4 },
        state: player(1),
        ext: ped_looks_ext(),
    }));
    roundtrip(Packet::Bye { session: 1234 });
    roundtrip(Packet::VehicleState(VehicleMsg { session: 5, seq: 3, vehicle_id: 0, local_id: 77, state: car(1), ext: veh_looks_ext() }));
    roundtrip(Packet::Welcome(Welcome {
        nonce: 1,
        session: 2,
        player_id: 3,
        tick_rate: TICK_RATE,
        server_time: 123_456,
        info: ServerInfo { players: 2, max_players: 8 },
        stream_radius: 500,
        server_name: "GotTwoApples Server".into(),
        caps: caps::PLAYER_UPDATES,
        player_rate: DEFAULT_PLAYER_RATE,
    }));
    roundtrip(Packet::PlayerUpdate(PlayerUpdate { server_time: 123_456, id: 2, seq: 65535, state: player(2), ext: ped_looks_ext() }));
    for r in [
        DisconnectReason::ServerStopped,
        DisconnectReason::Kicked,
        DisconnectReason::ServerFull,
        DisconnectReason::Banned,
        DisconnectReason::VersionMismatch,
        DisconnectReason::TimedOut,
    ] {
        roundtrip(Packet::Kick(r));
    }
    roundtrip(Packet::VehicleAssign { local_id: 77, vehicle_id: 4 });
    roundtrip(Packet::Snapshot(Snapshot {
        tick: 42,
        server_time: 2_100,
        part: 0,
        parts: 1,
        info: ServerInfo { players: 3, max_players: 8 },
        world: Some(World { hour: 6, minute: 5, weather: -1 }),
        players: vec![PlayerEntry { id: 2, seq: 10, name: "Ann".into(), state: player(2), ext: ped_looks_ext() }],
        vehicles: vec![VehicleEntry { id: 7, controller: 2, seq: 9, state: car(7), ext: veh_looks_ext() }],
    }));
    // No world to apply, no entries: the heartbeat snapshot.
    roundtrip(Packet::Snapshot(Snapshot { tick: 1, parts: 1, ..Snapshot::default() }));
}

#[test]
fn hello_wire_bytes_unchanged_for_compat() {
    // Wire protocol must stay byte-identical across the rename (magic `MYCP`, v2, tag 1) so
    // older and newer builds interoperate seamlessly.
    assert_eq!(COOP_MAGIC, *b"MYCP");
    assert_eq!(COOP_PROTO_VER, 2);
    assert_eq!(PKT_HELLO, 1);

    let raw = Packet::Hello(Hello {
        nonce: 0xDEAD_BEEF,
        name: "Tester".into(),
        caps: caps::PLAYER_UPDATES | caps::LIFE_EVENTS,
    })
    .encode();
    let expected: &[u8] = &[
        b'M', b'Y', b'C', b'P', // magic
        2,                      // COOP_PROTO_VER
        1,                      // PKT_HELLO
        0xEF, 0xBE, 0xAD, 0xDE, // nonce LE
        6,                      // name len
        b'T', b'e', b's', b't', b'e', b'r',
        0x03,                   // caps::PLAYER_UPDATES | caps::LIFE_EVENTS
    ];
    assert_eq!(raw.as_slice(), expected);
    assert_eq!(
        Packet::decode(expected).unwrap(),
        Packet::Hello(Hello {
            nonce: 0xDEAD_BEEF,
            name: "Tester".into(),
            caps: caps::PLAYER_UPDATES | caps::LIFE_EVENTS,
        })
    );
}

#[test]
fn records_keep_their_encoding_and_unknown_ones_are_skipped() {
    let looks = PedLooks { version: 3, outfit: 0xABC, items: (1..=40).collect() };
    let car_looks = car_looks();
    let mut e = Vec::new();
    ext::push(&mut e, ext::TAG_ACTIONS, &actions().to_bytes());
    ext::push(&mut e, 99, b"from the future");
    ext::push(&mut e, ext::TAG_PED_LOOKS, &looks.to_bytes());
    ext::push(&mut e, ext::TAG_VEH_LOOKS, &car_looks.to_bytes());
    // The byte layout of the records is the v1 one (the wanted level is an optional last byte).
    assert_eq!(ActionState { wanted: None, ..actions() }.to_bytes().len(), 36);
    assert_eq!(actions().to_bytes().len(), 37);
    assert_eq!(&actions().to_bytes()[..4], &(act::AIMING | act::IN_AIR).to_le_bytes());
    let p = Packet::State(StateMsg { session: 1, seq: 1, world: World::default(), state: player(0), ext: e.clone() });
    let Packet::State(d) = Packet::decode(&p.encode()).unwrap() else { panic!() };
    assert_eq!(ActionState::from_bytes(ext::find(&d.ext, ext::TAG_ACTIONS).unwrap()), Some(actions()));
    assert_eq!(ext::find(&d.ext, 99), Some(&b"from the future"[..]));
    let got = PedLooks::from_bytes(ext::find(&d.ext, ext::TAG_PED_LOOKS).unwrap()).unwrap();
    assert_eq!(got.items, looks.items[..PedLooks::MAX_ITEMS]);
    let got = VehLooks::from_bytes(ext::find(&d.ext, ext::TAG_VEH_LOOKS).unwrap()).unwrap();
    assert_eq!((got.livery, &got.mods[..], got.kit), (-1, &car_looks.mods[..VehLooks::MAX_MODS], car_looks.kit));
    assert_ne!(looks_version([1, 2]), looks_version([2, 1]));
    // A cut-off record is ignored, not misread.
    assert!(ext::records(&e[..e.len() - 1]).all(|(t, _)| t != ext::TAG_VEH_LOOKS));
    // Too much is cut at a whole record.
    // Actions 39 bytes (with the wanted level), the unknown record 17, the ped looks 251: 307 bytes.
    let fitted = ext::fit(&e, 310);
    assert_eq!(fitted.len(), 307);
    assert_eq!(ext::records(fitted).count(), 3);
    assert_eq!(ext::records(ext::fit(&e, 306)).count(), 2);
    // Merging keeps the newest of each tag, in tag order.
    let mut acc = Vec::new();
    ext::merge(&mut acc, &e);
    let mut newer = Vec::new();
    ext::push(&mut newer, ext::TAG_ACTIONS, &ActionState { jumps: 9, ..actions() }.to_bytes());
    ext::merge(&mut acc, &newer);
    let tags: Vec<u8> = ext::records(&acc).map(|(t, _)| t).collect();
    assert_eq!(tags, [1, 2, 3, 99]);
    assert_eq!(ActionState::from_bytes(ext::find(&acc, ext::TAG_ACTIONS).unwrap()).unwrap().jumps, 9);
}

#[test]
fn big_snapshots_split_into_packets_that_each_stand_alone() {
    let mut big_ext = ped_looks_ext();
    ext::push(&mut big_ext, 50, &[7u8; 255]);
    ext::push(&mut big_ext, 51, &[8u8; 255]);
    let snap = Snapshot {
        tick: 7,
        server_time: 350,
        info: ServerInfo { players: 8, max_players: 8 },
        world: Some(World { hour: 1, minute: 2, weather: 3 }),
        players: (1..=8).map(|i| PlayerEntry { id: i, seq: i * 3, name: format!("Player {i}"), state: player(i), ext: big_ext.clone() }).collect(),
        vehicles: (1..=64).map(|i| VehicleEntry { id: i, controller: i % 9, seq: i, state: car(i), ext: veh_looks_ext() }).collect(),
        ..Snapshot::default()
    };
    let parts = snap.encode_split();
    assert!(parts.len() > 3, "{} parts", parts.len());
    let (mut players, mut vehicles) = (Vec::new(), Vec::new());
    for (i, raw) in parts.iter().enumerate() {
        assert!(raw.len() <= COOP_MAX_PACKET, "part {i} is {} bytes", raw.len());
        let Ok(Packet::Snapshot(s)) = Packet::decode(raw) else { panic!("part {i}") };
        assert_eq!((s.tick, s.server_time, s.part, s.parts), (7, 350, i as u8, parts.len() as u8));
        assert_eq!((s.info, s.world), (snap.info, snap.world));
        players.extend(s.players);
        vehicles.extend(s.vehicles);
    }
    // Every entry arrives once, as sent, apart from extension records cut to fit.
    assert_eq!(players.len(), 8);
    assert_eq!(vehicles, snap.vehicles);
    for (got, sent) in players.iter().zip(&snap.players) {
        assert_eq!((got.id, got.seq, &got.name, got.state), (sent.id, sent.seq, &sent.name, sent.state));
        assert_eq!(got.ext, ext::fit(&sent.ext, MAX_EXT));
        assert!(ext::find(&got.ext, ext::TAG_PED_LOOKS).is_some());
    }
    // A small snapshot is one packet; an empty one still goes out.
    assert_eq!(Snapshot { players: snap.players[..1].to_vec(), ..Snapshot::default() }.encode_split().len(), 1);
    let empty = Snapshot::default().encode_split();
    assert_eq!(empty.len(), 1);
    assert!(matches!(Packet::decode(&empty[0]), Ok(Packet::Snapshot(s)) if s.parts == 1 && s.players.is_empty()));
}

#[test]
fn other_versions_and_bad_packets_are_told_apart() {
    let v1_hello = v1::probe_hello(5, "Old").encode();
    assert_eq!(Packet::decode(&v1_hello), Err(DecodeError::Version(1)));
    let mut v3 = Packet::Hello(Hello { nonce: 1, name: "New".into(), caps: 0 }).encode();
    v3[4] = 3;
    assert_eq!(Packet::decode(&v3), Err(DecodeError::Version(3)));
    assert_eq!(Packet::decode(b"GET / HTTP/1.1"), Err(DecodeError::NotOurs));
    assert_eq!(Packet::decode(b"MYC"), Err(DecodeError::NotOurs));
    let state = Packet::State(StateMsg { session: 1, seq: 1, world: World::default(), state: player(0), ext: Vec::new() }).encode();
    assert_eq!(Packet::decode(&state[..state.len() - 1]), Err(DecodeError::Malformed));
    let mut unknown = state.clone();
    unknown[5] = 200;
    assert_eq!(Packet::decode(&unknown), Err(DecodeError::Malformed));
    let nan = Packet::State(StateMsg { session: 1, seq: 1, world: World::default(), state: PlayerState { pos: [f32::NAN, 0.0, 0.0], ..player(0) }, ext: Vec::new() });
    assert_eq!(Packet::decode(&nan.encode()), Err(DecodeError::Malformed));
    let far = Packet::State(StateMsg { session: 1, seq: 1, world: World::default(), state: PlayerState { pos: [0.0, 2e5, 0.0], ..player(0) }, ext: Vec::new() });
    assert_eq!(Packet::decode(&far.encode()), Err(DecodeError::Malformed));
    // Rotations must be close to unit length, and are normalised.
    let squashed = Packet::VehicleState(VehicleMsg { session: 1, seq: 1, vehicle_id: 1, local_id: 0, state: VehicleState { rot: [0.0, 0.0, 0.0, 0.2], ..car(0) }, ext: Vec::new() });
    assert_eq!(Packet::decode(&squashed.encode()), Err(DecodeError::Malformed));
    let long = Packet::VehicleState(VehicleMsg { session: 1, seq: 1, vehicle_id: 1, local_id: 0, state: VehicleState { rot: [0.0, 0.0, 0.0, 1.2], ..car(0) }, ext: Vec::new() });
    let Ok(Packet::VehicleState(v)) = Packet::decode(&long.encode()) else { panic!() };
    assert_eq!(v.state.rot, [0.0, 0.0, 0.0, 1.0]);
    // A kick reason from a newer server is still a kick.
    let mut kick = Packet::Kick(DisconnectReason::Kicked).encode();
    kick[6] = 250;
    assert_eq!(Packet::decode(&kick), Ok(Packet::Kick(DisconnectReason::Unknown)));
    assert!(version_mismatch_message(2, 3).contains("newer"));
    assert!(version_mismatch_message(2, 1).contains("older"));
}

#[test]
fn v1_builds_read_the_refusal_and_ignore_v2_packets() {
    let bye = v1::server_bye("Srv", DisconnectReason::VersionMismatch).encode();
    assert_eq!(bye.len(), v1::PACKET_SIZE);
    // Exactly what a v1 trainer checks: magic, version 1, kind BYE, the server flag, the reason.
    assert_eq!((&bye[0..4], bye[4], bye[5]), (&b"MYCP"[..], 1, v1::PKT_BYE));
    let d = v1::CoopPacket::decode(&bye).unwrap();
    assert_ne!(d.flags & v1::FLAG_SERVER, 0);
    assert_eq!(DisconnectReason::from_u32(d.weapon_hash), Some(DisconnectReason::VersionMismatch));
    // v1 builds drop anything shorter than 96 bytes or of another version.
    for p in [Packet::Kick(DisconnectReason::Kicked).encode(), Snapshot::default().encode_split().remove(0)] {
        assert!(v1::CoopPacket::decode(&p).is_none());
    }
    let mut long = Packet::State(StateMsg { session: 1, seq: 1, world: World::default(), state: player(0), ext: vec![0; 60] }).encode();
    long.resize(v1::PACKET_SIZE, 0);
    assert!(v1::CoopPacket::decode(&long).is_none());
    let info = v1::server_state("Old", ServerInfo { players: 1, max_players: 8 }, 9, 30, 2);
    assert_eq!(v1::CoopPacket::decode(&info.encode()).unwrap(), info);
    assert!(v1::is_player_join_or_state(&v1::probe_hello(9, "x")));
    assert!(!v1::is_player_join_or_state(&info));
}

#[test]
fn sequence_numbers_wrap() {
    assert!(seq_newer(2, 1));
    assert!(!seq_newer(1, 2));
    assert!(!seq_newer(5, 5));
    assert!(seq_newer(0, 65535));
    assert!(seq_newer(10, 65530));
    assert!(!seq_newer(65530, 10));
    assert!(!seq_newer(0x8000, 0), "half way round counts as old");
}

#[test]
fn clock_gap_wraps_midnight() {
    assert_eq!(clock_gap_minutes((23, 59), (0, 1)), 2);
    assert_eq!(clock_gap_minutes((12, 0), (12, 0)), 0);
    assert_eq!(clock_gap_minutes((0, 0), (12, 0)), 720);
}

fn welcome_for(c: &mut Client, t: Instant) -> Welcome {
    c.poll(t);
    let hello = c.take_outgoing().remove(0);
    let Ok(Packet::Hello(h)) = Packet::decode(&hello) else { panic!() };
    Welcome {
        nonce: h.nonce,
        session: 77,
        player_id: 3,
        tick_rate: TICK_RATE,
        server_time: 1000,
        info: ServerInfo { players: 1, max_players: 8 },
        stream_radius: 500,
        server_name: "S".into(),
        caps: caps::PLAYER_UPDATES,
        player_rate: DEFAULT_PLAYER_RATE,
    }
}

#[test]
fn client_joins_numbers_its_states_and_uses_assigned_car_ids() {
    let t = Instant::now();
    let mut c = Client::new("Tester", t);
    assert!(c.state(World::default(), &player(0), &[]).is_none(), "nothing before joining");
    let w = welcome_for(&mut c, t);
    // Someone else's welcome is not ours.
    assert_eq!(c.receive(&Packet::Welcome(Welcome { nonce: w.nonce ^ 1, ..w.clone() }).encode(), t), None);
    assert_eq!(c.receive(&Packet::Welcome(w.clone()).encode(), t), Some(ClientEvent::Joined(w.clone())));
    assert_eq!(c.player_id(), Some(3));
    let seqs: Vec<u16> = (0..3)
        .map(|_| match Packet::decode(&c.state(World::default(), &player(0), &[]).unwrap()) {
            Ok(Packet::State(s)) => {
                assert_eq!(s.session, 77);
                s.seq
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(seq_newer(seqs[1], seqs[0]) && seqs[2] == seqs[1].wrapping_add(1));
    // Registering: vehicle id 0 until the server's answer, then the assigned id.
    let reg = c.vehicle(0, 5, &car(1), &[]).unwrap();
    assert!(matches!(Packet::decode(&reg), Ok(Packet::VehicleState(v)) if v.vehicle_id == 0 && v.local_id == 5 && v.seq == 1));
    let assign = Packet::VehicleAssign { local_id: 5, vehicle_id: 40 }.encode();
    assert_eq!(c.receive(&assign, t), Some(ClientEvent::Assigned { local_id: 5, vehicle_id: 40 }));
    assert_eq!(c.receive(&assign, t), None, "a repeated answer is not news");
    let next = c.vehicle(0, 5, &car(1), &[]).unwrap();
    assert!(matches!(Packet::decode(&next), Ok(Packet::VehicleState(v)) if v.vehicle_id == 40 && v.seq == 2));
    // Snapshots feed the clock.
    let snap = Snapshot { server_time: 5000, parts: 1, ..Snapshot::default() };
    assert!(matches!(c.receive(&snap.encode_split()[0], t), Some(ClientEvent::Snapshot(_))));
    assert_eq!(c.clock.now(t), Some(5000));
    // Kicked: closed with the reason.
    let ev = c.receive(&Packet::Kick(DisconnectReason::Kicked).encode(), t);
    assert_eq!(ev, Some(ClientEvent::Closed(Closed::Server(DisconnectReason::Kicked))));
    assert!(c.closed().unwrap().message().contains("kicked"));
    assert!(c.state(World::default(), &player(0), &[]).is_none());
}

#[test]
fn client_finds_out_the_server_is_old_or_new() {
    let t = Instant::now();
    // An old (v1) server: silent to v2, but it answers the v1 probe sent after 3 tries.
    let mut c = Client::new("Tester", t);
    let mut probe = None;
    for i in 0..5u32 {
        c.poll(t + client::HELLO_EVERY * i);
        for raw in c.take_outgoing() {
            if let Some(p) = v1::CoopPacket::decode(&raw) {
                assert_eq!(p.kind, v1::PKT_HELLO);
                assert!(i >= client::V1_PROBE_AFTER, "probe only after {} tries", client::V1_PROBE_AFTER);
                probe = Some(p);
            }
        }
    }
    let probe = probe.expect("a v1 probe was sent");
    // A newer server turning the probe away is not an answer...
    assert_eq!(c.receive(&v1::server_bye("New", DisconnectReason::VersionMismatch).encode(), t), None);
    // ...an old server's info packet is.
    let old = v1::server_state("Old", ServerInfo { players: 1, max_players: 8 }, 12, 0, -1).encode();
    assert_eq!(c.receive(&old, t), Some(ClientEvent::Closed(Closed::Version { server: 1 })));
    let out = c.take_outgoing();
    let bye = out.iter().find_map(|b| v1::CoopPacket::decode(b)).expect("the probe leaves the old server");
    assert_eq!((bye.kind, bye.peer_id), (v1::PKT_BYE, probe.peer_id));
    assert!(c.closed().unwrap().message().contains("older"));

    // A newer server answers in its own version.
    let mut c = Client::new("Tester", t);
    c.poll(t);
    let mut kick = Packet::Kick(DisconnectReason::VersionMismatch).encode();
    kick[4] = COOP_PROTO_VER + 1;
    assert_eq!(c.receive(&kick, t), Some(ClientEvent::Closed(Closed::Version { server: COOP_PROTO_VER + 1 })));
    assert!(c.closed().unwrap().message().contains("newer"));

    // Nobody there at all.
    let mut c = Client::new("Tester", t);
    let mut last = None;
    for i in 0..=client::HELLO_TRIES {
        last = c.poll(t + client::HELLO_EVERY * i).or(last);
    }
    assert_eq!(last, Some(ClientEvent::Closed(Closed::NoReply)));

    // Joined, then the server goes quiet.
    let mut c = Client::new("Tester", t);
    let w = welcome_for(&mut c, t);
    c.receive(&Packet::Welcome(w).encode(), t);
    assert_eq!(c.poll(t + Duration::from_secs(5)), None);
    assert_eq!(c.poll(t + client::SERVER_SILENCE + Duration::from_secs(1)), Some(ClientEvent::Closed(Closed::Silent)));
}

#[test]
fn server_clock_uses_the_snapshot_that_waited_least() {
    let t = Instant::now();
    let mut clock = ServerClock::new(t);
    assert_eq!(clock.now(t), None);
    // Sent every 50 ms; arrivals delayed by 80, 30, 60 ms.
    clock.on_snapshot(10_000, t + Duration::from_millis(80));
    clock.on_snapshot(10_050, t + Duration::from_millis(80));
    clock.on_snapshot(10_100, t + Duration::from_millis(160));
    assert_eq!(clock.now(t + Duration::from_millis(200)), Some(10_170));
    // Old samples fall out after 40 snapshots.
    for i in 0..client::CLOCK_SAMPLES as u32 {
        clock.on_snapshot(20_000 + i * 50, t + Duration::from_millis(u64::from(10_200 + i * 50)));
    }
    assert_eq!(clock.now(t + Duration::from_millis(12_200)), Some(22_000));
    // The 32-bit server time wrapping keeps counting up.
    let mut c = ServerClock::new(t);
    assert_eq!(c.unwrap(u32::MAX - 10), i64::from(u32::MAX - 10));
    assert_eq!(c.unwrap(20), i64::from(u32::MAX) + 21);
}

#[test]
fn interpolation_draws_in_the_past_and_turns_the_short_way() {
    let mut it = Interpolator::<VehicleState>::default();
    assert!(it.sample(0).is_none());
    let a = VehicleState { pos: [0.0, 0.0, 0.0], rot: client::quat_from_heading(350.0), vel: [10.0, 0.0, 0.0], ..VehicleState::default() };
    let b = VehicleState { pos: [1.0, 0.0, 0.0], rot: client::quat_from_heading(10.0), vel: [10.0, 0.0, 0.0], ..VehicleState::default() };
    it.push(1000, a);
    it.push(1100, b);
    it.push(1050, a); // late: ignored
    // Drawn RENDER_DELAY_MS behind: at server time 1150 we see 1050, half way.
    let mid = it.sample(1050 + client::RENDER_DELAY_MS).unwrap();
    assert!((mid.pos[0] - 0.5).abs() < 1e-4);
    let h = client::heading_from_quat(mid.rot);
    assert!(h < 0.5 || h > 359.5, "the short way through north, not round by south: {h}");
    // q and -q: still the short way.
    let flipped = client::nlerp(a.rot, b.rot.map(|v| -v), 0.5);
    let hf = client::heading_from_quat(flipped);
    assert!(hf < 0.5 || hf > 359.5, "{hf}");
    // Past the newest: carry on along the velocity for a while, rotation held.
    let ahead = it.sample(1100 + client::RENDER_DELAY_MS + 100).unwrap();
    assert!((ahead.pos[0] - 2.0).abs() < 1e-4);
    assert_eq!(ahead.rot, b.rot);
    let far = it.sample(1100 + client::RENDER_DELAY_MS + 5000).unwrap();
    assert!((far.pos[0] - 3.5).abs() < 1e-4, "stops after max_extrapolate_ms");
    // Players blend their heading the short way too.
    let p = PlayerState { heading_deg: 350.0, ..PlayerState::default() }.blend_for_test(&PlayerState { heading_deg: 10.0, ..PlayerState::default() });
    assert!(p < 0.5 || p > 359.5, "{p}");
}

impl PlayerState {
    fn blend_for_test(&self, to: &Self) -> f32 {
        use client::Interpolate;
        self.blend(to, 0.5).heading_deg
    }
}

/// How builds before the kit read a car look (the decoder as it was): it must keep reading new
/// records, and new builds must keep reading its records.
fn car_looks_as_read_before_the_kit(b: &[u8]) -> Option<(u32, i16, Vec<(u32, u32)>)> {
    let mut r = R(b, 0);
    let version = r.u32()?;
    let livery = r.u16()? as i16;
    let n = usize::from(r.u8()?);
    let mods = (0..n).map(|_| Some((r.u32()?, r.u32()?))).collect::<Option<Vec<_>>>()?;
    Some((version, livery, mods))
}

#[test]
fn a_car_looks_kit_and_preset_are_an_optional_tail_both_build_generations_read() {
    let with_kit = VehLooks {
        version: 77,
        livery: -1,
        mods: vec![(0xFDB5_08CB, 0x1111), (0x805D_8F10, 0x2222), (7, 8)],
        kit: Some(VehKit { kit: 0xAAAA_0001, preset: 0xBBBB_0002 }),
    };
    let without = VehLooks { kit: None, ..with_kit.clone() };
    let new_bytes = with_kit.to_bytes();
    let old_bytes = without.to_bytes();
    // The kit is 8 bytes after the parts; everything before it is laid out as it always was.
    assert_eq!(new_bytes.len(), old_bytes.len() + 8);
    assert_eq!(&new_bytes[..old_bytes.len()], &old_bytes[..]);
    assert_eq!(&new_bytes[old_bytes.len()..], &[1, 0, 0xAA, 0xAA, 2, 0, 0xBB, 0xBB]);
    // Builds before it read the new record as before and never see the kit.
    assert_eq!(car_looks_as_read_before_the_kit(&new_bytes), Some((77, -1, with_kit.mods.clone())));
    // This build reads both.
    assert_eq!(VehLooks::from_bytes(&new_bytes), Some(with_kit.clone()));
    assert_eq!(VehLooks::from_bytes(&old_bytes), Some(without.clone()));
    // A cut-off kit is no kit (the parts still count); cut-off parts are no record.
    let cut = VehLooks::from_bytes(&new_bytes[..new_bytes.len() - 4]).unwrap();
    assert_eq!((cut.kit, &cut.mods), (None, &with_kit.mods));
    assert_eq!(VehLooks::from_bytes(&old_bytes[..old_bytes.len() - 1]), None);
    // Only a list sent with the kit, and not cut, says it is every part on the car.
    assert!(with_kit.parts_complete());
    assert!(!without.parts_complete());
    let full = car_looks();
    assert!(!full.parts_complete(), "cut at MAX_MODS");
    // The biggest record (30 parts and the kit) is exactly a record's 255 bytes, and survives
    // the trip through extension records and a snapshot.
    assert_eq!(full.to_bytes().len(), 255);
    let mut e = Vec::new();
    ext::push(&mut e, ext::TAG_VEH_LOOKS, &full.to_bytes());
    let got = VehLooks::from_bytes(ext::find(&e, ext::TAG_VEH_LOOKS).unwrap()).unwrap();
    assert_eq!((got.kit, got.mods.len()), (full.kit, VehLooks::MAX_MODS));
    let snap = Packet::Snapshot(Snapshot {
        tick: 3,
        parts: 1,
        vehicles: vec![VehicleEntry { id: 9, controller: 1, seq: 2, state: car(9), ext: e }],
        ..Snapshot::default()
    });
    let Ok(Packet::Snapshot(s)) = Packet::decode(&snap.encode()) else { panic!() };
    let got = VehLooks::from_bytes(ext::find(&s.vehicles[0].ext, ext::TAG_VEH_LOOKS).unwrap()).unwrap();
    assert_eq!(got.kit, Some(VehKit { kit: 0x1234_5678, preset: 0x9ABC_DEF0 }));
}

fn ped_status() -> PedStatus {
    PedStatus { health: 63.5, max_health: 150.0 }
}

fn veh_status() -> VehStatus {
    VehStatus {
        have: vstat::ENGINE | vstat::LIGHTS | vstat::SIREN | vstat::HORN | vstat::STEER | vstat::DAMAGE | vstat::SIREN_STATE,
        steer: -0.6125,
        engine: health_to_u8(0.75),
        body: health_to_u8(0.5),
        petrol: 255,
        light_state: 5,
        siren_state: 3,
        ..VehStatus::default()
    }
}

#[test]
fn status_records_roundtrip_through_states_and_snapshots() {
    // The bytes are laid out as documented.
    let p = ped_status();
    let pb = p.to_bytes();
    assert_eq!(pb.len(), PedStatus::SIZE);
    assert_eq!(&pb[..4], &63.5f32.to_le_bytes());
    assert_eq!(PedStatus::from_bytes(&pb), Some(p));
    assert_eq!(p.fraction(), Some(63.5 / 150.0));
    assert_eq!(PedStatus { max_health: 0.0, ..p }.fraction(), None);
    let v = veh_status();
    let vb = v.to_bytes();
    assert_eq!(vb.len(), VehStatus::SIZE);
    assert_eq!((vb[0], &vb[1..5], vb[8], vb[9]), (v.have, &(-0.6125f32).to_le_bytes()[..], 5, 3));
    // An older build's 9-byte record: no siren state.
    let old = VehStatus::from_bytes(&vb[..9]).unwrap();
    assert_eq!((old.siren_state, old.light_state), (0, 5));
    assert_eq!(VehStatus::from_bytes(&vb), Some(v));
    let [engine, body, petrol] = v.damage();
    assert!((engine - 0.75).abs() < 0.003 && (body - 0.5).abs() < 0.003 && petrol == 1.0);

    // Through a STATE, a VEHICLE_STATE and a snapshot, next to the older records.
    let mut pe = Vec::new();
    ext::push(&mut pe, ext::TAG_ACTIONS, &actions().to_bytes());
    ext::push(&mut pe, ext::TAG_PED_STATUS, &pb);
    let st = roundtrip(Packet::State(StateMsg { session: 1, seq: 2, world: World::default(), state: player(1), ext: pe.clone() }));
    let Packet::State(st) = st else { panic!() };
    assert_eq!(PedStatus::from_bytes(ext::find(&st.ext, ext::TAG_PED_STATUS).unwrap()), Some(p));
    assert_eq!(ActionState::from_bytes(ext::find(&st.ext, ext::TAG_ACTIONS).unwrap()), Some(actions()));
    let mut ve = veh_looks_ext();
    ext::push(&mut ve, ext::TAG_VEH_STATUS, &vb);
    let car_state = VehicleState { steering: steering_to_i8(v.steer), health: engine_health_to_i16(0.75), flags: vflag::ENGINE_ON | vflag::HIGH_BEAMS, ..car(3) };
    roundtrip(Packet::VehicleState(VehicleMsg { session: 1, seq: 9, vehicle_id: 3, local_id: 0, state: car_state, ext: ve.clone() }));
    let snap = roundtrip(Packet::Snapshot(Snapshot {
        tick: 5,
        parts: 1,
        players: vec![PlayerEntry { id: 2, seq: 2, name: "Ann".into(), state: player(2), ext: pe }],
        vehicles: vec![VehicleEntry { id: 3, controller: 2, seq: 9, state: car_state, ext: ve }],
        ..Snapshot::default()
    }));
    let Packet::Snapshot(s) = snap else { panic!() };
    assert_eq!(VehStatus::from_bytes(ext::find(&s.vehicles[0].ext, ext::TAG_VEH_STATUS).unwrap()), Some(v));
    assert!(VehLooks::from_bytes(ext::find(&s.vehicles[0].ext, ext::TAG_VEH_LOOKS).unwrap()).is_some(), "the looks still read");
    assert_eq!(s.vehicles[0].state.flags & vflag::HIGH_BEAMS, vflag::HIGH_BEAMS);
}

#[test]
fn status_records_are_skipped_by_older_builds_and_may_grow() {
    // An older build knows tags 1-3 only: it finds its records and skips the new ones.
    let mut e = Vec::new();
    ext::push(&mut e, ext::TAG_PED_STATUS, &ped_status().to_bytes());
    ext::push(&mut e, ext::TAG_ACTIONS, &actions().to_bytes());
    ext::push(&mut e, ext::TAG_VEH_STATUS, &veh_status().to_bytes());
    let known: Vec<u8> = ext::records(&e).map(|(t, _)| t).filter(|t| (1..=3).contains(t)).collect();
    assert_eq!(known, [ext::TAG_ACTIONS]);
    assert_eq!(ActionState::from_bytes(ext::find(&e, ext::TAG_ACTIONS).unwrap()), Some(actions()));
    // New action bits are just more bits in the same 36-byte record.
    let a = ActionState { flags: act::SHOOTING | act::SWIMMING | act::UNDER_WATER | act::DEAD | act::RAGDOLL, wanted: None, ..actions() };
    assert_eq!(a.to_bytes().len(), 36);
    assert_eq!(ActionState::from_bytes(&a.to_bytes()), Some(a));
    // A future build adding fields at the end: this build still reads what it knows.
    let mut longer = veh_status().to_bytes();
    longer.extend_from_slice(&[1, 2, 3, 4]);
    assert_eq!(VehStatus::from_bytes(&longer), Some(veh_status()));
    let mut longer = ped_status().to_bytes();
    longer.push(9);
    assert_eq!(PedStatus::from_bytes(&longer), Some(ped_status()));
    // Cut short, or not a number: no record.
    assert_eq!(VehStatus::from_bytes(&veh_status().to_bytes()[..8]), None);
    assert_eq!(PedStatus::from_bytes(&ped_status().to_bytes()[..7]), None);
    let nan = PedStatus { health: f32::NAN, max_health: 1.0 }.to_bytes();
    assert_eq!(PedStatus::from_bytes(&nan), None);
    // The server's merge keeps the newest of each.
    let mut acc = e.clone();
    let mut newer = Vec::new();
    ext::push(&mut newer, ext::TAG_PED_STATUS, &PedStatus { health: 0.0, max_health: 150.0 }.to_bytes());
    ext::merge(&mut acc, &newer);
    assert_eq!(PedStatus::from_bytes(ext::find(&acc, ext::TAG_PED_STATUS).unwrap()).unwrap().health, 0.0);
}

#[test]
fn driver_controls_ride_at_the_end_of_the_car_status() {
    let mut st = veh_status();
    let i = VehInputs { steer: -0.42, throttle: 0.8, brake: 0.25, handbrake: true };
    st.set_inputs(i);
    assert!(st.has(vstat::INPUTS) && st.has(vstat::STEER));
    let b = st.to_bytes();
    assert_eq!(b.len(), VehStatus::SIZE);
    // Throttle 0.8 × 127 = 102, brake 0.25 × 255 = 64, handbrake bit 0, after the 10 older bytes.
    assert_eq!(&b[10..], &[102, 64, 1]);
    assert_eq!(&b[1..5], &(-0.42f32).to_le_bytes());
    let back = VehStatus::from_bytes(&b).unwrap();
    assert_eq!(back, st);
    assert_eq!(back.inputs(), Some(i.quantised()));
    let got = back.inputs().unwrap();
    assert!((got.throttle - 0.8).abs() < 0.5 / 127.0 + 1e-6 && (got.brake - 0.25).abs() < 0.5 / 255.0 + 1e-6);
    assert_eq!((got.steer, got.handbrake), (-0.42, true));
    // Reverse throttle and the other way round.
    st.set_inputs(VehInputs { steer: 0.1, throttle: -1.0, brake: 1.0, handbrake: false });
    let r = VehStatus::from_bytes(&st.to_bytes()).unwrap().inputs().unwrap();
    assert_eq!(r, VehInputs { steer: 0.1, throttle: -1.0, brake: 1.0, handbrake: false });
    // Out of range or not a number: clamped, or 0.
    let q = VehInputs { steer: 3.0, throttle: -2.0, brake: f32::NAN, handbrake: false }.quantised();
    assert_eq!(q, VehInputs { steer: 1.0, throttle: -1.0, brake: 0.0, handbrake: false });
    assert_eq!(VehInputs { steer: f32::INFINITY, ..VehInputs::NEUTRAL }.quantised().steer, 0.0);
    assert_eq!((unit_from_i8(127), unit_from_i8(-127), unit_from_i8(-128), unit_from_i8(0)), (1.0, -1.0, -1.0, 0.0));
}

#[test]
fn a_car_status_without_the_controls_has_none() {
    let mut st = veh_status();
    st.set_inputs(VehInputs { steer: 0.5, throttle: 0.5, brake: 0.0, handbrake: true });
    let b = st.to_bytes();
    // An older build's record (10 bytes): no controls, the rest as before.
    let old = VehStatus::from_bytes(&b[..10]).unwrap();
    assert!(!old.has(vstat::INPUTS) && old.inputs().is_none());
    assert_eq!((old.steer, old.siren_state, old.light_state, old.throttle, old.handbrake), (0.5, 3, 5, 0, false));
    // Cut inside the controls: none either.
    for n in [11, 12] {
        let cut = VehStatus::from_bytes(&b[..n]).unwrap();
        assert!(cut.inputs().is_none() && !cut.has(vstat::INPUTS), "{n} bytes");
    }
    // Bytes there without the bit are not controls.
    let mut no_bit = b.clone();
    no_bit[0] &= !vstat::INPUTS;
    let nb = VehStatus::from_bytes(&no_bit).unwrap();
    assert_eq!((nb.inputs(), nb.throttle, nb.brake, nb.handbrake), (None, 0, 0, false));
    assert_eq!(nb, veh_status_with_steer(0.5));
    // The bit without the steering: no controls (a copy is never steered straight by mistake).
    let mut no_steer = b.clone();
    no_steer[0] &= !vstat::STEER;
    assert!(VehStatus::from_bytes(&no_steer).unwrap().inputs().is_none());
    // An older build reading a new record finds what it knows (it stops after the siren state).
    let mut acc = Vec::new();
    ext::push(&mut acc, ext::TAG_VEH_STATUS, &b);
    let rec = ext::find(&acc, ext::TAG_VEH_STATUS).unwrap();
    assert_eq!(rec.len(), VehStatus::SIZE);
    assert_eq!(VehStatus::from_bytes(rec).map(|s| (s.steer, s.light_state, s.siren_state)), Some((0.5, 5, 3)));
    // Through a VEHICLE_STATE and a snapshot, unchanged.
    let mut ve = Vec::new();
    ext::push(&mut ve, ext::TAG_VEH_STATUS, &b);
    let snap = roundtrip(Packet::Snapshot(Snapshot {
        tick: 1,
        parts: 1,
        vehicles: vec![VehicleEntry { id: 4, controller: 2, seq: 1, state: car(4), ext: ve }],
        ..Snapshot::default()
    }));
    let Packet::Snapshot(s) = snap else { panic!() };
    assert_eq!(VehStatus::from_bytes(ext::find(&s.vehicles[0].ext, ext::TAG_VEH_STATUS).unwrap()).and_then(|v| v.inputs()), st.inputs());
}

fn veh_status_with_steer(steer: f32) -> VehStatus {
    VehStatus { steer, ..veh_status() }
}

#[test]
fn steering_and_health_fit_the_vehicle_state_fields() {
    assert_eq!(steering_to_i8(1.0), 127);
    assert_eq!(steering_to_i8(-1.0), -127);
    assert_eq!(steering_to_i8(-3.0), -127, "clamped");
    assert_eq!(steering_to_i8(0.5), 64);
    assert_eq!(steering_to_i8(f32::NAN), 0);
    assert_eq!(engine_health_to_i16(1.0), 1000);
    assert_eq!(engine_health_to_i16(0.4567), 457);
    assert_eq!(engine_health_to_i16(-0.2), 0);
    assert_eq!(health_to_u8(1.0), 255);
    assert_eq!(health_to_u8(0.0), 0);
    assert_eq!(health_to_u8(f32::INFINITY), 0);
    assert_eq!(health_from_u8(255), 1.0);
    // A default status says nothing was read, and full health.
    let d = VehStatus::default();
    assert!(!d.has(vstat::ENGINE) && !d.has(vstat::DAMAGE));
    assert_eq!(d.damage(), [1.0, 1.0, 1.0]);
}

fn tcar(id: u16, x: f32) -> TrafficCar {
    TrafficCar {
        id,
        model: 0x1234_5678_9ABC_DEF0 + u64::from(id),
        pos: [x, -200.5, 31.25],
        rot: [0.0, 0.0, 0.0, 1.0],
        vel: [12.5, -3.0, 0.25],
        steering: -40,
        flags: traffic::tflag::HAS_DRIVER | traffic::tflag::LIGHTS,
        driver_model: 0xD1_0000 + u64::from(id),
        status: TrafficCarStatus::default(),
        siren: 0,
        look: None,
    }
}

fn tped(id: u16, x: f32) -> TrafficPed {
    TrafficPed { id, model: 0xAA00 + u64::from(id), pos: [x, 10.0, 5.5], heading: -90.5, vel: [1.25, -0.5], flags: 0, status: TrafficPedStatus::default() }
}

#[test]
fn traffic_packets_roundtrip_and_the_full_budget_fits_one_packet() {
    let cars: Vec<TrafficCar> = (1..=traffic::MAX_CARS as u16).map(|i| tcar(i, f32::from(i) * 7.0)).collect();
    let peds: Vec<TrafficPed> = (1..=traffic::MAX_PEDS as u16).map(|i| tped(i, f32::from(i))).collect();
    roundtrip(Packet::TrafficReport(TrafficReport { session: 9, seq: 65535, kind: ListKind::Whole, cars: cars.clone(), peds: Some(peds.clone()) }));
    roundtrip(Packet::TrafficReport(TrafficReport { session: 9, seq: 1, kind: ListKind::Whole, cars: cars.clone(), peds: None }));
    roundtrip(Packet::Traffic(TrafficMsg { server_time: 77_000, owner: 3, seq: 12, kind: ListKind::Whole, cars, peds: Some(peds) }));
    roundtrip(Packet::Traffic(TrafficMsg { server_time: 1, owner: 3, seq: 13, kind: ListKind::Whole, cars: vec![], peds: Some(vec![]) }));
    roundtrip(Packet::TrafficRole(TrafficRole {
        role: RoleKind::Owner,
        owner: 3,
        members: vec![4, 9],
        taken: vec![(17, 300)],
        round2: true,
        police: true,
        server_stats: Some(TrafficServerStats {
            cap_cars: 48,
            cap_peds: 24,
            budget_kbps: 80,
            live_cars: 42,
            live_peds: 20,
            dormant: 3,
            grace_rescues: 14,
            evictions: 29,
            cap_drops: 5,
            budget_drops: 2,
        }),
    }));
    roundtrip(Packet::TrafficRole(TrafficRole {
        role: RoleKind::Follower,
        owner: 3,
        members: vec![3],
        taken: vec![],
        round2: false,
        police: false,
        server_stats: None,
    }));
    roundtrip(Packet::TrafficRole(TrafficRole::default()));
    // More than the budget is cut, never split or refused.
    let many: Vec<TrafficCar> = (1..=40).map(|i| tcar(i, f32::from(i))).collect();
    let raw = Packet::TrafficReport(TrafficReport { session: 1, seq: 1, kind: ListKind::Whole, cars: many, peds: Some((1..40).map(|i| tped(i, 0.0)).collect()) }).encode();
    assert!(raw.len() <= COOP_MAX_PACKET, "{} bytes", raw.len());
    let Ok(Packet::TrafficReport(r)) = Packet::decode(&raw) else { panic!() };
    assert_eq!((r.cars.len(), r.peds.map(|p| p.len())), (traffic::MAX_CARS, Some(traffic::MAX_PEDS)));
}

#[test]
fn traffic_records_are_compact_but_close() {
    let c = TrafficCar {
        id: 5,
        model: 1,
        pos: [1.0, 2.0, 3.0],
        rot: [0.1, -0.2, 0.3, 0.927],
        vel: [55.555, -0.004, 3.0],
        steering: 3,
        flags: 0,
        driver_model: 0x1234_5678_9ABC,
        ..TrafficCar::default()
    };
    let raw = Packet::Traffic(TrafficMsg { cars: vec![c], ..TrafficMsg::default() }).encode();
    let Ok(Packet::Traffic(t)) = Packet::decode(&raw) else { panic!() };
    let b = t.cars[0];
    assert_eq!(b.driver_model, c.driver_model);
    let n = c.rot.iter().map(|v| v * v).sum::<f32>().sqrt();
    for i in 0..4 {
        assert!((b.rot[i] - c.rot[i] / n).abs() < 1e-3, "{:?} vs {:?}", b.rot, c.rot);
    }
    assert!((b.vel[0] - 55.56).abs() < 0.006 && b.vel[1].abs() < 0.006);
    // Velocities past ±327 m/s are clamped, not wrapped.
    let fast = TrafficCar { vel: [900.0, -900.0, 0.0], ..c };
    let raw = Packet::Traffic(TrafficMsg { cars: vec![fast], ..TrafficMsg::default() }).encode();
    let Ok(Packet::Traffic(t)) = Packet::decode(&raw) else { panic!() };
    assert!(t.cars[0].vel[0] > 327.0 && t.cars[0].vel[1] < -327.0);
    // Headings wrap into -180..180.
    assert!((traffic::wrap_heading(270.0) + 90.0).abs() < 1e-4);
    assert!((traffic::wrap_heading(-190.0) - 170.0).abs() < 1e-4);
    assert_eq!(traffic::wrap_heading(180.0), -180.0);
    let p = TrafficPed { heading: 359.0, ..tped(1, 0.0) };
    let raw = Packet::Traffic(TrafficMsg { peds: Some(vec![p]), ..TrafficMsg::default() }).encode();
    let Ok(Packet::Traffic(t)) = Packet::decode(&raw) else { panic!() };
    assert!((t.peds.unwrap()[0].heading + 1.0).abs() < 0.01);
}

#[test]
fn traffic_records_may_grow_and_bad_ones_spoil_the_packet() {
    // A newer build's car record with two more bytes is read by this one.
    let mut raw = Packet::Traffic(TrafficMsg { owner: 2, seq: 1, cars: vec![tcar(1, 5.0)], ..TrafficMsg::default() }).encode();
    let at = HEADER_SIZE + 8 + 2; // time, owner, seq, flags, count
    assert_eq!(raw[at], 46);
    raw[at] = 48;
    raw.extend_from_slice(&[0xEE, 0xEE]);
    let Ok(Packet::Traffic(t)) = Packet::decode(&raw) else { panic!() };
    assert_eq!(t.cars.len(), 1);
    assert_eq!(t.cars[0].pos, tcar(1, 5.0).pos);
    // Shorter than the known fields, cut short, or a rotation of zeros: refused.
    raw[at] = 30;
    assert_eq!(Packet::decode(&raw), Err(DecodeError::Malformed));
    let good = Packet::Traffic(TrafficMsg { cars: vec![tcar(1, 5.0)], ..TrafficMsg::default() }).encode();
    assert_eq!(Packet::decode(&good[..good.len() - 1]), Err(DecodeError::Malformed));
    let zero = TrafficCar { rot: [0.0; 4], ..tcar(1, 5.0) };
    let bad = Packet::Traffic(TrafficMsg { cars: vec![zero], ..TrafficMsg::default() }).encode();
    assert_eq!(Packet::decode(&bad), Err(DecodeError::Malformed));
    let far = TrafficPed { pos: [f32::NAN, 0.0, 0.0], ..tped(1, 0.0) };
    let bad = Packet::Traffic(TrafficMsg { peds: Some(vec![far]), ..TrafficMsg::default() }).encode();
    assert_eq!(Packet::decode(&bad), Err(DecodeError::Malformed));
}

#[test]
fn traffic_capability_and_link_records() {
    let mut e = Vec::new();
    ext::push(&mut e, ext::TAG_ACTIONS, &actions().to_bytes());
    ext::push(&mut e, ext::TAG_TRAFFIC, &traffic::capability(true));
    ext::push(&mut e, ext::TAG_PED_STATUS, &ped_status().to_bytes());
    assert!(traffic::read_capability(ext::find(&e, ext::TAG_TRAFFIC).unwrap()));
    assert!(!traffic::read_capability(&traffic::capability(false)));
    let stripped = ext::without(&e, ext::TAG_TRAFFIC);
    assert!(ext::find(&stripped, ext::TAG_TRAFFIC).is_none());
    assert_eq!(ext::records(&stripped).count(), 2);
    for l in [TrafficLink::OwnKey(513), TrafficLink::Copy(65535)] {
        assert_eq!(TrafficLink::from_bytes(&l.to_bytes()), Some(l));
    }
    assert_eq!(TrafficLink::from_bytes(&[9, 1, 0]), None);
    assert_eq!(TrafficLink::from_bytes(&[0, 1]), None);
}

#[test]
fn nearest_first_keeps_the_closest_to_any_point() {
    let mut v: Vec<TrafficCar> = [50.0, 5.0, 300.0, 210.0, 20.0].iter().enumerate().map(|(i, x)| tcar(i as u16, *x)).collect();
    for c in &mut v {
        c.pos[1] = 0.0;
        c.pos[2] = 0.0;
    }
    traffic::nearest_first(&mut v, |c| c.pos, &[[0.0; 3], [200.0, 0.0, 0.0]], 3);
    let ids: Vec<u16> = v.iter().map(|c| c.id).collect();
    assert_eq!(ids, vec![1, 3, 4]);
}

#[test]
fn client_passes_traffic_on_once_joined_and_numbers_its_reports() {
    let t = Instant::now();
    let mut c = Client::new("Tester", t);
    let msg = Packet::Traffic(TrafficMsg { owner: 2, seq: 1, cars: vec![tcar(1, 0.0)], ..TrafficMsg::default() }).encode();
    let role = Packet::TrafficRole(TrafficRole {
        role: RoleKind::Follower,
        owner: 2,
        members: vec![2],
        taken: vec![],
        round2: true,
        police: true,
        server_stats: None,
    })
    .encode();
    assert_eq!(c.receive(&msg, t), None, "nothing before joining");
    assert!(c.traffic_report(&[], None).is_none());
    let w = welcome_for(&mut c, t);
    c.receive(&Packet::Welcome(w).encode(), t);
    assert!(matches!(c.receive(&msg, t), Some(ClientEvent::Traffic(m)) if m.owner == 2 && m.cars.len() == 1));
    assert!(matches!(c.receive(&role, t), Some(ClientEvent::TrafficRole(r)) if r.role == RoleKind::Follower));
    let seqs: Vec<u16> = (0..2)
        .map(|_| match Packet::decode(&c.traffic_report(&[tcar(4, 1.0)], Some(&[])).unwrap()) {
            Ok(Packet::TrafficReport(r)) => {
                assert_eq!((r.session, r.cars.len(), r.peds.map(|p| p.len())), (77, 1, Some(0)));
                r.seq
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(seqs[1], seqs[0].wrapping_add(1));
}

fn tcar_hurt(id: u16, x: f32) -> TrafficCar {
    TrafficCar {
        status: TrafficCarStatus { bits: traffic::cstat::HAVE | traffic::cstat::WRECKED | traffic::cstat::EXPLODED, engine: 0, body: 77, petrol: 12 },
        flags: traffic::tflag::DEAD,
        ..tcar(id, x)
    }
}

fn tped_hurt(id: u16, x: f32) -> TrafficPed {
    TrafficPed { status: TrafficPedStatus { bits: traffic::pstat::HAVE | traffic::pstat::DEAD, health: 0 }, flags: traffic::tflag::DEAD, ..tped(id, x) }
}

#[test]
fn traffic_status_tails_roundtrip_and_cost_nothing_when_unhurt() {
    // Unhurt records keep their round 1 size; hurt ones carry 4 (car) and 2 (pedestrian) bytes more.
    assert_eq!((tcar(1, 0.0).wire_len(), tped(1, 0.0).wire_len()), (47, 30));
    assert_eq!((tcar_hurt(1, 0.0).wire_len(), tped_hurt(1, 0.0).wire_len()), (51, 32));
    let ragdoll = TrafficPed { status: TrafficPedStatus { bits: traffic::pstat::HAVE | traffic::pstat::RAGDOLL, health: 140 }, ..tped(3, 2.0) };
    let burning = TrafficCar { status: TrafficCarStatus { bits: traffic::cstat::HAVE | traffic::cstat::ON_FIRE, engine: 255, body: 30, petrol: 200 }, ..tcar(4, 9.0) };
    let msg = TrafficMsg { owner: 2, seq: 5, cars: vec![tcar(1, 1.0), tcar_hurt(2, 2.0), burning], peds: Some(vec![tped_hurt(1, 0.0), ragdoll, tped(5, 1.0)]), ..TrafficMsg::default() };
    let back = roundtrip(Packet::Traffic(msg.clone()));
    let Packet::Traffic(t) = back else { panic!() };
    assert_eq!(t.cars[1].status, tcar_hurt(2, 2.0).status);
    assert!(t.cars[1].status.has(traffic::cstat::EXPLODED) && t.cars[2].status.has(traffic::cstat::ON_FIRE));
    assert!((t.cars[1].status.parts()[1] - 77.0 / 255.0).abs() < 1e-6);
    assert_eq!(t.cars[0].status, TrafficCarStatus::default());
    let peds = t.peds.unwrap();
    assert!(peds[0].status.has(traffic::pstat::DEAD) && peds[1].status.has(traffic::pstat::RAGDOLL));
    assert_eq!((peds[1].status.health, peds[2].status), (140, TrafficPedStatus::default()));
    // A round 1 reader sees a hurt record as a grown one: it reads the known fields, skips the rest
    // (the length byte says 50; the 46 known bytes come first, unchanged).
    let raw = Packet::Traffic(TrafficMsg { cars: vec![tcar_hurt(9, 3.0)], ..TrafficMsg::default() }).encode();
    let at = HEADER_SIZE + 8 + 2;
    assert_eq!(raw[at], 50);
    let plain = Packet::Traffic(TrafficMsg { cars: vec![TrafficCar { status: TrafficCarStatus::default(), ..tcar_hurt(9, 3.0) }], ..TrafficMsg::default() }).encode();
    assert_eq!(raw[at + 1..at + 47], plain[at + 1..at + 47]);
}

#[test]
fn whole_lists_stay_one_packet_even_with_every_record_hurt() {
    let cars: Vec<TrafficCar> = (1..=40).map(|i| tcar_hurt(i, f32::from(i))).collect();
    let peds: Vec<TrafficPed> = (1..=40).map(|i| tped_hurt(i, f32::from(i))).collect();
    for p in [
        Packet::TrafficReport(TrafficReport { session: 1, seq: 1, kind: ListKind::Whole, cars: cars.clone(), peds: Some(peds.clone()) }),
        Packet::Traffic(TrafficMsg { cars: cars.clone(), peds: Some(peds.clone()), ..TrafficMsg::default() }),
    ] {
        let raw = p.encode();
        assert!(raw.len() <= COOP_MAX_PACKET, "{} bytes", raw.len());
        let (c, pd) = match Packet::decode(&raw).unwrap() {
            Packet::TrafficReport(r) => (r.cars, r.peds.unwrap()),
            Packet::Traffic(t) => (t.cars, t.peds.unwrap()),
            other => panic!("{other:?}"),
        };
        // Cars come first: all 16 a whole list holds, then the pedestrians that still fit.
        assert_eq!(c.len(), traffic::MAX_CARS);
        assert!(!pd.is_empty() && pd.len() <= traffic::MAX_PEDS, "{}", pd.len());
    }
}

#[test]
fn round2_sets_split_into_packets_and_assemble_in_any_order() {
    let cars: Vec<TrafficCar> = (1..=traffic::DEFAULT_CARS as u16).map(|i| if i % 3 == 0 { tcar_hurt(i, f32::from(i)) } else { tcar(i, f32::from(i)) }).collect();
    let peds: Vec<TrafficPed> = (1..=traffic::DEFAULT_PEDS as u16).map(|i| if i % 4 == 0 { tped_hurt(i, 0.0) } else { tped(i, f32::from(i)) }).collect();
    let packets = TrafficMsg::encode_set(500, 3, 40, &cars, Some(&peds));
    assert!(packets.len() >= 2, "32 cars and 24 people do not fit one packet");
    let mut msgs = Vec::new();
    for raw in &packets {
        assert!(raw.len() <= COOP_MAX_PACKET, "{} bytes", raw.len());
        let Ok(Packet::Traffic(t)) = Packet::decode(raw) else { panic!() };
        assert_eq!((t.server_time, t.owner, t.seq), (500, 3, 40));
        assert!(t.peds.is_some(), "every part says the set has a pedestrian list");
        msgs.push(t);
    }
    // Backwards, with a duplicate and a part of an older set mixed in: the set comes out whole
    // exactly once.
    let mut asm = traffic::SetAssembler::default();
    let mut done = Vec::new();
    let feed = |asm: &mut traffic::SetAssembler, t: &TrafficMsg| {
        let ListKind::Part { part, parts } = t.kind else { panic!("{:?}", t.kind) };
        asm.add(t.seq, part, parts, t.cars.clone(), t.peds.clone())
    };
    for t in msgs.iter().rev() {
        if let Some(set) = feed(&mut asm, t) {
            done.push(set);
        }
        assert!(feed(&mut asm, t).is_none(), "a duplicate adds nothing");
    }
    let old = Packet::decode(&TrafficMsg::encode_set(1, 3, 39, &cars[..2], None)[0]).unwrap();
    let Packet::Traffic(old) = old else { panic!() };
    assert!(feed(&mut asm, &old).is_none(), "an older set is dropped");
    assert_eq!(done.len(), 1);
    let (c, p) = done.pop().unwrap();
    assert_eq!(c.len(), cars.len());
    assert_eq!(p.unwrap().len(), peds.len());
    assert_eq!(c.iter().map(|c| c.id).collect::<Vec<_>>(), cars.iter().map(|c| c.id).collect::<Vec<_>>());
    // A lost part leaves the set incomplete: nothing comes out, and the next set replaces it.
    let mut asm = traffic::SetAssembler::default();
    let next = TrafficMsg::encode_set(1, 3, 41, &cars, Some(&peds));
    for raw in &next[1..] {
        let Ok(Packet::Traffic(t)) = Packet::decode(raw) else { panic!() };
        assert!(feed(&mut asm, &t).is_none());
    }
    let small = TrafficMsg::encode_set(1, 3, 42, &cars[..1], None);
    assert_eq!(small.len(), 1);
    let Ok(Packet::Traffic(t)) = Packet::decode(&small[0]) else { panic!() };
    let (c, p) = feed(&mut asm, &t).unwrap();
    assert_eq!((c.len(), p), (1, None));
    // An empty set is one empty part (it says: nothing is left).
    let empty = TrafficReport::encode_set(7, 9, &[], Some(&[]));
    assert_eq!(empty.len(), 1);
    let Ok(Packet::TrafficReport(r)) = Packet::decode(&empty[0]) else { panic!() };
    assert_eq!((r.session, r.seq, r.kind, r.cars.len(), r.peds), (7, 9, ListKind::Part { part: 0, parts: 1 }, 0, Some(vec![])));
    // Updates roundtrip and say so.
    roundtrip(Packet::TrafficReport(TrafficReport { session: 7, seq: 10, kind: ListKind::Partial, cars: cars[..5].to_vec(), peds: None }));
    roundtrip(Packet::Traffic(TrafficMsg { server_time: 2, owner: 3, seq: 11, kind: ListKind::Partial, cars: cars[..5].to_vec(), peds: Some(peds[..2].to_vec()) }));
    // An update with more than a packet holds is cut, cars first, never refused.
    let many: Vec<TrafficCar> = (1..=60).map(|i| tcar_hurt(i, f32::from(i))).collect();
    let raw = Packet::TrafficReport(TrafficReport { session: 7, seq: 12, kind: ListKind::Partial, cars: many.clone(), peds: Some(peds.clone()) }).encode();
    assert!(raw.len() <= COOP_MAX_PACKET, "{} bytes", raw.len());
    let Ok(Packet::TrafficReport(r)) = Packet::decode(&raw) else { panic!() };
    assert!(r.cars.len() >= 20 && r.cars.len() < 60 && r.peds == Some(vec![]), "{} cars", r.cars.len());
    assert_eq!(r.cars[..], many[..r.cars.len()]);
    // A part number past the count is refused.
    let mut bad = TrafficMsg::encode_set(1, 3, 43, &cars[..1], None).remove(0);
    let at = HEADER_SIZE + 8;
    assert_eq!((bad[at] & 4, bad[at + 1], bad[at + 2]), (4, 0, 1));
    bad[at + 1] = 1;
    assert_eq!(Packet::decode(&bad), Err(DecodeError::Malformed));
}

#[test]
fn traffic_hits_roundtrip_and_capabilities_say_round2() {
    let hits = vec![
        TrafficHit { id: 40, car: false, kind: traffic::hit::KILLED, seq: 1, value: 0, parts: [0; 3], attacker: 0 },
        TrafficHit { id: 41, car: true, kind: traffic::hit::DAMAGED, seq: 2, value: 0, parts: [10, 200, 255], attacker: 0 },
        TrafficHit { id: 41, car: true, kind: traffic::hit::EXPLODED, seq: 3, value: 0, parts: [0; 3], attacker: 9 },
        TrafficHit { id: 2, car: false, kind: traffic::hit::DAMAGED, seq: 65535, value: 64, parts: [0; 3], attacker: 9 },
    ];
    roundtrip(Packet::TrafficHits(TrafficHits { session: 77, hits: hits.clone() }));
    roundtrip(Packet::TrafficHits(TrafficHits { session: 0, hits: vec![] }));
    let many: Vec<TrafficHit> = (0..100).map(|i| TrafficHit { id: i, ..hits[0] }).collect();
    let raw = Packet::TrafficHits(TrafficHits { session: 1, hits: many }).encode();
    assert!(raw.len() <= COOP_MAX_PACKET);
    let Ok(Packet::TrafficHits(h)) = Packet::decode(&raw) else { panic!() };
    assert_eq!(h.hits.len(), traffic::MAX_HITS);
    // A cut-short hit spoils the packet.
    let raw = Packet::TrafficHits(TrafficHits { session: 1, hits: hits.clone() }).encode();
    assert_eq!(Packet::decode(&raw[..raw.len() - 1]), Err(DecodeError::Malformed));
    // This build says it knows round 2; a round 1 record does not, and both read the sharing bit.
    assert!(traffic::read_round2(&traffic::capability(false)) && traffic::read_round2(&traffic::capability(true)));
    assert!(!traffic::read_round2(&traffic::capability_round1(true)));
    assert!(traffic::read_capability(&traffic::capability_round1(true)) && !traffic::read_capability(&traffic::capability(false)));
    // A role from a server before round 2 (no trailing byte) reads as round2 = false.
    let mut raw = Packet::TrafficRole(TrafficRole {
        role: RoleKind::Owner,
        owner: 1,
        members: vec![],
        taken: vec![],
        round2: true,
        police: true,
        server_stats: None,
    })
    .encode();
    raw.pop();
    let Ok(Packet::TrafficRole(r)) = Packet::decode(&raw) else { panic!() };
    assert!(!r.round2 && r.server_stats.is_none() && r.role == RoleKind::Owner);
}

#[test]
fn client_sends_round2_sets_updates_and_hits_once_joined() {
    let t = Instant::now();
    let mut c = Client::new("Tester", t);
    let cars: Vec<TrafficCar> = (1..=30).map(|i| tcar(i, f32::from(i))).collect();
    assert!(c.traffic_report_set(&cars, None).is_empty() && c.traffic_update(&cars, None).is_none());
    let hit = TrafficHit { id: 4, car: false, kind: traffic::hit::KILLED, seq: 1, ..TrafficHit::default() };
    assert!(c.traffic_hits(&[hit]).is_none());
    let w = welcome_for(&mut c, t);
    c.receive(&Packet::Welcome(w).encode(), t);
    let set = c.traffic_report_set(&cars, Some(&[]));
    assert!(set.len() >= 2);
    let seqs: Vec<u16> = set
        .iter()
        .map(|raw| match Packet::decode(raw) {
            Ok(Packet::TrafficReport(r)) => {
                assert!(matches!(r.kind, ListKind::Part { .. }) && r.session == 77);
                r.seq
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(seqs.iter().all(|s| *s == seqs[0]), "one seq per set");
    let Ok(Packet::TrafficReport(u)) = Packet::decode(&c.traffic_update(&cars[..6], None).unwrap()) else { panic!() };
    assert_eq!((u.kind, u.cars.len(), u.seq), (ListKind::Partial, 6, seqs[0].wrapping_add(1)));
    let Ok(Packet::TrafficHits(h)) = Packet::decode(&c.traffic_hits(&[hit]).unwrap()) else { panic!() };
    assert_eq!((h.session, h.hits), (77, vec![hit]));
    assert!(c.traffic_hits(&[]).is_none());
    let to_owner = Packet::TrafficHits(TrafficHits { session: 0, hits: vec![TrafficHit { attacker: 5, ..hit }] }).encode();
    assert!(matches!(c.receive(&to_owner, t), Some(ClientEvent::TrafficHits(h)) if h.hits[0].attacker == 5));
}

/// A police car's look: kit, preset and `n` parts (colours first).
fn police_look(n: u32) -> TrafficLook {
    let parts: Vec<(u32, u32)> = (0..n).map(|i| (0x5100 + i, 0xA000_0000 + i)).collect();
    TrafficLook::new(0x4B17, 0x9E5E7, &parts)
}

#[test]
fn police_cars_carry_siren_and_look_and_older_builds_skip_them() {
    let car = TrafficCar {
        siren: 3,
        look: Some(police_look(7)),
        flags: traffic::tflag::LAW | traffic::tflag::HAS_LOOK | traffic::tflag::HAS_DRIVER,
        status: TrafficCarStatus { bits: traffic::cstat::HAVE, engine: 200, body: 180, petrol: 255 },
        ..tcar(3, 10.0)
    };
    // 46 + status 4 + siren 1 + look 9 + 7 parts × 8.
    assert_eq!(car.wire_len(), 1 + 46 + 4 + 1 + 9 + 56);
    let raw = Packet::Traffic(TrafficMsg { owner: 1, seq: 2, cars: vec![car, tcar(4, 0.0)], ..TrafficMsg::default() }).encode();
    let Ok(Packet::Traffic(t)) = Packet::decode(&raw) else { panic!() };
    assert_eq!(t.cars[0].siren, 3);
    assert_eq!(t.cars[0].look, car.look);
    assert_eq!(t.cars[0].status, car.status);
    assert_eq!((t.cars[1].siren, t.cars[1].look), (0, None), "a plain car stays 46 bytes");
    assert_eq!(tcar(4, 0.0).wire_len(), 47);
    // A siren alone: status (zeros) and the siren byte, no look.
    let s = TrafficCar { siren: 5, ..tcar(5, 0.0) };
    assert_eq!(s.wire_len(), 1 + 46 + 4 + 1);
    let raw = Packet::Traffic(TrafficMsg { cars: vec![s], ..TrafficMsg::default() }).encode();
    let Ok(Packet::Traffic(t)) = Packet::decode(&raw) else { panic!() };
    assert_eq!((t.cars[0].siren, t.cars[0].look, t.cars[0].status.bits), (5, None, 0));
    // Siren states past 5 never come out of a decode.
    let mut raw = Packet::Traffic(TrafficMsg { cars: vec![s], ..TrafficMsg::default() }).encode();
    let last = raw.len() - 1;
    raw[last] = 9;
    let Ok(Packet::Traffic(t)) = Packet::decode(&raw) else { panic!() };
    assert_eq!(t.cars[0].siren, 0);
}

#[test]
fn looks_are_capped_versioned_and_bad_ones_spoil_the_packet() {
    let full = police_look(traffic::MAX_LOOK_PARTS as u32);
    assert!(!full.cut && full.parts().len() == traffic::MAX_LOOK_PARTS);
    let many: Vec<(u32, u32)> = (0..40).map(|i| (i, i + 1)).collect();
    let cut = TrafficLook::new(1, 2, &many);
    assert!(cut.cut && cut.parts().len() == traffic::MAX_LOOK_PARTS && cut.parts()[0] == (0, 1));
    // The biggest record still fits its length byte, and a packet holds a few of them.
    let big = TrafficCar { siren: 1, look: Some(full), status: TrafficCarStatus { bits: 1, ..Default::default() }, ..tcar(1, 0.0) };
    assert!(big.wire_len() <= 256, "{}", big.wire_len());
    let cars: Vec<TrafficCar> = (1..=10).map(|i| TrafficCar { id: i, ..big }).collect();
    let packets = TrafficMsg::encode_set(1, 2, 3, &cars, None);
    assert!(packets.len() >= 3 && packets.iter().all(|p| p.len() <= COOP_MAX_PACKET));
    let mut got = Vec::new();
    for p in &packets {
        let Ok(Packet::Traffic(m)) = Packet::decode(p) else { panic!() };
        got.extend(m.cars);
    }
    assert_eq!(got, cars);
    // Versions follow every field.
    let v = full.version();
    assert_ne!(v, 0);
    assert_eq!(v, police_look(traffic::MAX_LOOK_PARTS as u32).version());
    let mut other = full;
    other.preset = 1;
    assert_ne!(v, other.version());
    assert_ne!(v, police_look(3).version());
    assert_ne!(TrafficLook::new(1, 2, &many[..24]).version(), cut.version(), "a cut list is another look");
    // A count past the cap, or parts running past the record: refused.
    let one = TrafficCar { look: Some(police_look(1)), ..tcar(1, 0.0) };
    let raw = Packet::Traffic(TrafficMsg { cars: vec![one], ..TrafficMsg::default() }).encode();
    let count_at = raw.len() - 8 - 1;
    let mut bad = raw.clone();
    bad[count_at] = 0x7F;
    assert_eq!(Packet::decode(&bad), Err(DecodeError::Malformed));
    let mut bad = raw.clone();
    bad[count_at] = 2;
    assert_eq!(Packet::decode(&bad), Err(DecodeError::Malformed));
}

#[test]
fn dispatch_packets_roundtrip_and_split_into_parts() {
    let cop = TrafficCar {
        siren: 2,
        look: Some(police_look(5)),
        flags: traffic::tflag::LAW | traffic::tflag::DISPATCHED | traffic::tflag::HAS_LOOK | traffic::tflag::HAS_DRIVER,
        ..tcar(9, 1.0)
    };
    let officer = TrafficPed { flags: traffic::tflag::LAW | traffic::tflag::DISPATCHED, ..tped(10, 2.0) };
    roundtrip(Packet::DispatchReport(TrafficReport {
        session: 5,
        seq: 7,
        kind: ListKind::Part { part: 0, parts: 1 },
        cars: vec![cop],
        peds: Some(vec![officer]),
    }));
    roundtrip(Packet::Dispatch(TrafficMsg { server_time: 9, owner: 4, seq: 1, kind: ListKind::Part { part: 0, parts: 1 }, cars: vec![], peds: Some(vec![]) }));
    // A whole dispatch set (more than the caps are cut) in parts.
    let cars: Vec<TrafficCar> = (1..=20).map(|i| TrafficCar { id: i, ..cop }).collect();
    let peds: Vec<TrafficPed> = (1..=30).map(|i| TrafficPed { id: 100 + i, ..officer }).collect();
    let packets = TrafficReport::encode_dispatch_set(5, 8, &cars, &peds);
    let mut asm = traffic::SetAssembler::default();
    let mut whole = None;
    for p in packets.iter().rev() {
        assert!(p.len() <= COOP_MAX_PACKET);
        let Ok(Packet::DispatchReport(r)) = Packet::decode(p) else { panic!() };
        assert_eq!(r.seq, 8);
        let ListKind::Part { part, parts } = r.kind else { panic!() };
        whole = whole.or(asm.add(r.seq, part, parts, r.cars, r.peds));
    }
    let (c, p) = whole.expect("complete");
    assert_eq!((c.len(), p.map(|p| p.len())), (traffic::MAX_DISPATCH_CARS, Some(traffic::MAX_DISPATCH_PEDS)));
    let packets = TrafficMsg::encode_dispatch_set(1, 3, 2, &[cop], &[]);
    assert!(matches!(Packet::decode(&packets[0]), Ok(Packet::Dispatch(m)) if m.owner == 3 && m.cars[0] == cop && m.peds == Some(vec![])));
}

#[test]
fn police_capability_and_role_bits() {
    assert!(traffic::read_police(&traffic::capability(false)) && traffic::read_round2(&traffic::capability(true)));
    assert!(!traffic::read_police(&traffic::capability_round2(true)) && traffic::read_round2(&traffic::capability_round2(true)));
    assert!(!traffic::read_police(&traffic::capability_round1(true)));
    // A round 2 server's role byte (1) says round 2 but not police.
    let mut raw = Packet::TrafficRole(TrafficRole {
        role: RoleKind::Owner,
        owner: 1,
        members: vec![],
        taken: vec![],
        round2: true,
        police: true,
        server_stats: None,
    })
    .encode();
    let last = raw.len() - 1;
    assert_eq!(raw[last], 3);
    raw[last] = 1;
    let Ok(Packet::TrafficRole(r)) = Packet::decode(&raw) else { panic!() };
    assert!(r.round2 && !r.police && r.server_stats.is_none());

    // Server stats tail is backward compatible: older servers omit bit 2, future servers can grow
    // its length-prefixed payload, and `same_assignment` ignores live stats deltas.
    let stats = TrafficServerStats {
        cap_cars: 48,
        cap_peds: 24,
        budget_kbps: 80,
        live_cars: 48,
        live_peds: 24,
        dormant: 4,
        grace_rescues: 11,
        evictions: 22,
        cap_drops: 3,
        budget_drops: 1,
    };
    let a = TrafficRole {
        role: RoleKind::Follower,
        owner: 1,
        members: vec![1],
        taken: vec![],
        round2: true,
        police: true,
        server_stats: Some(stats),
    };
    let b = TrafficRole {
        server_stats: Some(TrafficServerStats { evictions: 99, ..stats }),
        ..a.clone()
    };
    assert!(a.same_assignment(&b));
    let mut grown = Packet::TrafficRole(a.clone()).encode();
    let len_idx = grown.len() - 29;
    assert_eq!(grown[len_idx], 28);
    grown[len_idx] = 32;
    grown.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
    let Ok(Packet::TrafficRole(decoded)) = Packet::decode(&grown) else { panic!() };
    assert_eq!(decoded.server_stats, Some(stats));
    assert_eq!(traffic::DEFAULT_CARS, 48);
}

#[test]
fn client_reports_dispatch_sets_and_passes_dispatch_on() {
    let t = Instant::now();
    let mut c = Client::new("Tester", t);
    assert!(c.dispatch_report_set(&[tcar(1, 0.0)], &[]).is_empty(), "nothing before joining");
    let w = welcome_for(&mut c, t);
    c.receive(&Packet::Welcome(w).encode(), t);
    let seqs: Vec<u16> = (0..2)
        .map(|_| match Packet::decode(&c.dispatch_report_set(&[tcar(1, 0.0)], &[tped(2, 0.0)])[0]) {
            Ok(Packet::DispatchReport(r)) => r.seq,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(seqs, vec![1, 2]);
    let d = TrafficMsg::encode_dispatch_set(1, 7, 1, &[tcar(1, 0.0)], &[]);
    assert!(matches!(c.receive(&d[0], t), Some(ClientEvent::Dispatch(m)) if m.owner == 7));
}

#[test]
fn traffic_update_never_carries_looks_and_emergency_helper_matches() {
    let t = Instant::now();
    let mut c = Client::new("Tester", t);
    let w = welcome_for(&mut c, t);
    c.receive(&Packet::Welcome(w).encode(), t);
    let plain = tcar(1, 0.0);
    let law = TrafficCar { flags: traffic::tflag::LAW | traffic::tflag::HAS_LOOK, look: Some(police_look(20)), ..tcar(2, 5.0) };
    let siren = TrafficCar { siren: 1, ..tcar(3, 10.0) };
    let disp = TrafficCar { flags: traffic::tflag::DISPATCHED, ..tcar(4, 15.0) };
    assert!(!plain.is_emergency());
    assert!(law.is_emergency() && siren.is_emergency() && disp.is_emergency());
    assert!(TrafficLook::new(0, 0, &[]).is_empty());
    assert!(!police_look(1).is_empty());
    // Even if a caller passes cars with looks into traffic_update, Partial packets strip them so
    // many near cars fit in one packet (flags stay intact).
    let cars: Vec<TrafficCar> = (1..=16).map(|i| TrafficCar { id: i, ..law }).collect();
    let raw = c.traffic_update(&cars, None).expect("update packet");
    let Ok(Packet::TrafficReport(r)) = Packet::decode(&raw) else { panic!() };
    assert_eq!(r.kind, ListKind::Partial);
    assert_eq!(r.cars.len(), 16, "all 16 cars fit one packet without 201-byte looks");
    assert!(r.cars.iter().all(|car| car.look.is_none() && car.flags & traffic::tflag::HAS_LOOK != 0));
}

// ---- Player updates (states passed on at once) and the capability bytes --------------------------

/// What a build before the capability bytes writes for a `HELLO` and a `WELCOME`: the same fields,
/// ending at the name.
fn old_hello(nonce: u32, name: &str) -> Vec<u8> {
    let mut b = b"MYCP".to_vec();
    b.extend_from_slice(&[COOP_PROTO_VER, PKT_HELLO]);
    b.extend_from_slice(&nonce.to_le_bytes());
    b.push(name.len() as u8);
    b.extend_from_slice(name.as_bytes());
    b
}

fn old_welcome(w: &Welcome) -> Vec<u8> {
    let mut b = b"MYCP".to_vec();
    b.extend_from_slice(&[COOP_PROTO_VER, PKT_WELCOME]);
    b.extend_from_slice(&w.nonce.to_le_bytes());
    b.extend_from_slice(&w.session.to_le_bytes());
    b.extend_from_slice(&w.player_id.to_le_bytes());
    b.push(w.tick_rate);
    b.extend_from_slice(&w.server_time.to_le_bytes());
    b.extend_from_slice(&[w.info.players, w.info.max_players]);
    b.extend_from_slice(&w.stream_radius.to_le_bytes());
    b.push(w.server_name.len() as u8);
    b.extend_from_slice(w.server_name.as_bytes());
    b
}

#[test]
fn hello_and_welcome_only_grow_at_their_end() {
    // New packets are the old bytes plus the new fields: builds before them read the same
    // fields and stop at the name (the decoder ignores what follows the fields it knows).
    let hello = Packet::Hello(Hello { nonce: 77, name: "Ann".into(), caps: caps::PLAYER_UPDATES }).encode();
    let old = old_hello(77, "Ann");
    assert_eq!(&hello[..old.len()], &old[..]);
    assert_eq!(&hello[old.len()..], &[caps::PLAYER_UPDATES]);
    // An old build's HELLO reads as asking for nothing.
    assert_eq!(Packet::decode(&old), Ok(Packet::Hello(Hello { nonce: 77, name: "Ann".into(), caps: 0 })));

    let w = Welcome {
        nonce: 77,
        session: 9,
        player_id: 4,
        tick_rate: TICK_RATE,
        server_time: 1234,
        info: ServerInfo { players: 2, max_players: 8 },
        stream_radius: 500,
        server_name: "Srv".into(),
        caps: caps::PLAYER_UPDATES,
        player_rate: 45,
    };
    let new = Packet::Welcome(w.clone()).encode();
    let old = old_welcome(&w);
    assert_eq!(&new[..old.len()], &old[..]);
    assert_eq!(&new[old.len()..], &[caps::PLAYER_UPDATES, 45]);
    // An old server's WELCOME reads as offering nothing.
    assert_eq!(Packet::decode(&old), Ok(Packet::Welcome(Welcome { caps: 0, player_rate: 0, ..w })));
}

#[test]
fn the_client_asks_for_updates_and_sends_at_the_rate_the_server_says() {
    let t = Instant::now();
    // This build asks for player updates in its HELLO (every resend the same).
    let mut c = Client::new("Tester", t);
    assert_eq!(c.caps(), caps::PLAYER_UPDATES | caps::LIFE_EVENTS);
    assert_eq!(c.player_rate(), TICK_RATE, "before joining: the tick rate");
    let w = welcome_for(&mut c, t);
    let Ok(Packet::Hello(h)) = Packet::decode(&old_hello(1, "x")) else { panic!() };
    assert_eq!(h.caps, 0);
    c.receive(&Packet::Welcome(Welcome { player_rate: 45, ..w.clone() }).encode(), t);
    assert!(c.player_updates());
    assert_eq!(c.player_rate(), 45);

    // A server that asks for more than the most there may be: capped.
    let mut fast = Client::new("Fast", t);
    let w2 = welcome_for(&mut fast, t);
    fast.receive(&Packet::Welcome(Welcome { player_rate: 200, ..w2 }).encode(), t);
    assert_eq!(fast.player_rate(), MAX_PLAYER_RATE);

    // An old server (its WELCOME ends at the name): no updates, states at its tick rate.
    let mut o = Client::new("Tester", t);
    let w3 = welcome_for(&mut o, t);
    assert!(matches!(o.receive(&old_welcome(&w3), t), Some(ClientEvent::Joined(j)) if j.caps == 0 && j.player_rate == 0));
    assert!(!o.player_updates());
    assert_eq!(o.player_rate(), TICK_RATE);

    // A new server that does not pass states on (player_updates = false): the same.
    let mut n = Client::new("Tester", t);
    let w4 = welcome_for(&mut n, t);
    n.receive(&Packet::Welcome(Welcome { caps: 0, player_rate: TICK_RATE, ..w4 }).encode(), t);
    assert!(!n.player_updates());
    assert_eq!(n.player_rate(), TICK_RATE);

    // A client acting as an older build asks for nothing and keeps the tick rate.
    let mut b = Client::new("Old", t).with_caps(0);
    b.poll(t);
    let Ok(Packet::Hello(h)) = Packet::decode(&b.take_outgoing()[0]) else { panic!() };
    assert_eq!(h.caps, 0);
    b.receive(&Packet::Welcome(Welcome { nonce: h.nonce, player_rate: 45, ..w.clone() }).encode(), t);
    assert!(b.is_joined() && !b.player_updates());
    assert_eq!(b.player_rate(), TICK_RATE);
}

#[test]
fn player_updates_pass_through_the_client_once_joined() {
    let t = Instant::now();
    let mut c = Client::new("Tester", t);
    let u = PlayerUpdate { server_time: 5050, id: 2, seq: 31, state: player(2), ext: ped_looks_ext() };
    let raw = Packet::PlayerUpdate(u.clone()).encode();
    assert!(raw.len() <= COOP_MAX_PACKET);
    // Before joining: not ours to take.
    assert_eq!(c.receive(&raw, t), None);
    let w = welcome_for(&mut c, t);
    c.receive(&Packet::Welcome(w).encode(), t);
    assert_eq!(c.receive(&raw, t), Some(ClientEvent::PlayerUpdate(u)));
    // They do not move the clock estimate (snapshots do).
    assert_eq!(c.clock.now(t), None);
    // An update with the biggest extension records still fits a packet, cut at a record.
    let mut big = Vec::new();
    ext::push(&mut big, ext::TAG_ACTIONS, &actions().to_bytes());
    for _ in 0..8 {
        ext::push(&mut big, ext::TAG_VEH_LOOKS, &car_looks().to_bytes());
    }
    let raw = Packet::PlayerUpdate(PlayerUpdate { server_time: 1, id: 2, seq: 1, state: player(2), ext: big }).encode();
    assert!(raw.len() <= COOP_MAX_PACKET, "{} bytes", raw.len());
    let Ok(Packet::PlayerUpdate(d)) = Packet::decode(&raw) else { panic!() };
    assert!(ext::find(&d.ext, ext::TAG_ACTIONS).is_some() && d.ext.len() <= MAX_EXT);
    // Cut short: unreadable, as every kind.
    assert_eq!(Packet::decode(&raw[..HEADER_SIZE + 20]), Err(DecodeError::Malformed));
}


#[test]
fn the_wanted_level_is_an_optional_last_byte_of_the_actions() {
    // Without it the record is exactly what builds before it sent (36 bytes), and reads as unknown.
    let old = ActionState { wanted: None, ..actions() };
    let b = old.to_bytes();
    assert_eq!(b.len(), 36);
    assert_eq!(ActionState::from_bytes(&b), Some(old));
    // With it: one byte more, after every field older builds read (they stop before it).
    let new = actions();
    let nb = new.to_bytes();
    assert_eq!(nb.len(), 37);
    assert_eq!(&nb[..36], &b[..]);
    assert_eq!(ActionState::from_bytes(&nb), Some(new));
    // Stars and the "copied" bit; nonsense levels are capped; bytes after it are ignored.
    for (l, byte) in [
        (WantedLevel { stars: 0, copied: false }, 0x00),
        (WantedLevel { stars: 5, copied: false }, 0x05),
        (WantedLevel { stars: 2, copied: true }, 0x82),
    ] {
        assert_eq!(l.to_byte(), byte);
        assert_eq!(WantedLevel::from_byte(byte), l);
    }
    assert_eq!(WantedLevel::from_byte(0x7F), WantedLevel { stars: MAX_WANTED_STARS, copied: false });
    assert_eq!(WantedLevel { stars: 9, copied: true }.to_byte(), MAX_WANTED_STARS | WantedLevel::COPIED);
    let mut longer = nb.clone();
    longer.extend_from_slice(&[1, 2, 3]);
    assert_eq!(ActionState::from_bytes(&longer), Some(new));
    // It rides in STATE and snapshots like the rest of the record.
    let mut e = Vec::new();
    ext::push(&mut e, ext::TAG_ACTIONS, &nb);
    let back = roundtrip(Packet::State(StateMsg { session: 1, seq: 2, world: World::default(), state: player(1), ext: e }));
    let Packet::State(st) = back else { panic!() };
    assert_eq!(ext::find(&st.ext, ext::TAG_ACTIONS).and_then(ActionState::from_bytes).and_then(|a| a.wanted), Some(WantedLevel { stars: 3, copied: false }));
}

fn kill(id: u16, x: f32) -> LifeEvent {
    LifeEvent { id, kind: life::KILLED, model: 0x1234_5678_9ABC, pos: [x, -20.5, 31.0] }
}

#[test]
fn life_events_roundtrip_and_bad_ones_are_left_out() {
    let all = vec![kill(1, 10.0), LifeEvent { id: 2, kind: life::WRECKED, ..kill(0, 11.0) }, LifeEvent { id: 3, kind: life::EXPLODED, ..kill(0, 12.0) }];
    let raw = Packet::Life(LifeEvents { session: 77, from: 0, events: all.clone() }).encode();
    assert_eq!(raw.len(), HEADER_SIZE + 7 + 3 * LifeEvent::SIZE);
    roundtrip(Packet::Life(LifeEvents { session: 77, from: 0, events: all.clone() }));
    roundtrip(Packet::Life(LifeEvents { session: 0, from: 4, events: all }));
    assert!(life::is_car(life::WRECKED) && life::is_car(life::EXPLODED) && !life::is_car(life::KILLED));
    // A packet holds at most MAX_LIFE_EVENTS (the rest are not written), and fits easily.
    let many: Vec<LifeEvent> = (0..40).map(|i| kill(i, f32::from(i))).collect();
    let raw = Packet::Life(LifeEvents { session: 1, from: 0, events: many.clone() }).encode();
    assert!(raw.len() <= COOP_MAX_PACKET);
    let Ok(Packet::Life(l)) = Packet::decode(&raw) else { panic!() };
    assert_eq!(l.events, many[..MAX_LIFE_EVENTS]);
    // Kinds this build does not know, no model, or out of the world: left out, the rest kept.
    let odd = vec![LifeEvent { kind: 9, ..kill(1, 0.0) }, LifeEvent { model: 0, ..kill(2, 0.0) }, LifeEvent { pos: [MAX_COORD * 2.0, 0.0, 0.0], ..kill(3, 0.0) }, kill(4, 5.0)];
    let raw = Packet::Life(LifeEvents { session: 1, from: 0, events: odd }).encode();
    let Ok(Packet::Life(l)) = Packet::decode(&raw) else { panic!() };
    assert_eq!(l.events, vec![kill(4, 5.0)]);
    // A non-finite position, a count over the most, or cut short: the packet is unreadable.
    let nan = Packet::Life(LifeEvents { session: 1, from: 0, events: vec![LifeEvent { pos: [f32::NAN, 0.0, 0.0], ..kill(1, 0.0) }] }).encode();
    assert_eq!(Packet::decode(&nan), Err(DecodeError::Malformed));
    let mut over = Packet::Life(LifeEvents { session: 1, from: 0, events: vec![] }).encode();
    *over.last_mut().unwrap() = (MAX_LIFE_EVENTS + 1) as u8;
    assert_eq!(Packet::decode(&over), Err(DecodeError::Malformed));
    let raw = Packet::Life(LifeEvents { session: 1, from: 0, events: vec![kill(1, 1.0)] }).encode();
    assert_eq!(Packet::decode(&raw[..raw.len() - 1]), Err(DecodeError::Malformed));
}

#[test]
fn the_client_sends_life_events_only_to_a_server_that_takes_them() {
    let t = Instant::now();
    // A server that passes them on.
    let mut c = Client::new("Tester", t);
    assert_eq!(c.life_events(&[kill(1, 0.0)]), None, "not joined");
    let w = welcome_for(&mut c, t);
    let incoming = Packet::Life(LifeEvents { session: 0, from: 2, events: vec![kill(9, 3.0)] }).encode();
    assert_eq!(c.receive(&incoming, t), None, "not joined yet: not ours to take");
    c.receive(&Packet::Welcome(Welcome { caps: caps::PLAYER_UPDATES | caps::LIFE_EVENTS, ..w }).encode(), t);
    assert!(c.life_events_on());
    let raw = c.life_events(&[kill(1, 0.0), kill(2, 1.0)]).expect("sent");
    assert_eq!(Packet::decode(&raw), Ok(Packet::Life(LifeEvents { session: 77, from: 0, events: vec![kill(1, 0.0), kill(2, 1.0)] })));
    assert_eq!(c.life_events(&[]), None, "nothing to send");
    assert_eq!(c.receive(&incoming, t), Some(ClientEvent::Life(LifeEvents { session: 0, from: 2, events: vec![kill(9, 3.0)] })));
    // A server that does not (older, or only player updates): nothing is sent.
    let mut o = Client::new("Tester", t);
    let w = welcome_for(&mut o, t);
    o.receive(&Packet::Welcome(w).encode(), t);
    assert!(!o.life_events_on());
    assert_eq!(o.life_events(&[kill(1, 0.0)]), None);
    // A client acting as an older build neither asks for nor takes them.
    let mut b = Client::new("Old", t).with_caps(caps::PLAYER_UPDATES);
    let w = welcome_for(&mut b, t);
    b.receive(&Packet::Welcome(Welcome { caps: caps::PLAYER_UPDATES | caps::LIFE_EVENTS, ..w }).encode(), t);
    assert!(!b.life_events_on());
    assert_eq!(b.receive(&incoming, t), None);
}

#[test]
fn veh_radio_roundtrips_handles_truncation_and_keeps_old_reader_compat() {
    let cases = [
        VehRadio::default(),
        VehRadio {
            flags: RADIO_ENABLED,
            station_hash: 0x1122_3344,
            track_list_hash: 0,
            track_sound_hash: 0,
            track_time_ms: 0,
            sent_server_ms: 12_345,
        },
        VehRadio {
            flags: RADIO_ENABLED | RADIO_HAS_TRACK,
            station_hash: 0xDEAD_BEEF,
            track_list_hash: 0xCAFE_BABE,
            track_sound_hash: 0x0123_4567,
            track_time_ms: u32::MAX,
            sent_server_ms: u32::MAX,
        },
    ];
    for r in cases {
        let bytes = r.to_bytes();
        assert_eq!(bytes.len(), VehRadio::SIZE);
        assert_eq!(VehRadio::from_bytes(&bytes), Some(r));
        assert_eq!(r.enabled(), r.flags & RADIO_ENABLED != 0);
        assert_eq!(r.has_track(), r.flags & RADIO_HAS_TRACK != 0);
        // Forward compatibility: trailing bytes ignored.
        let mut extended = bytes.clone();
        extended.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(VehRadio::from_bytes(&extended), Some(r));
    }
    // Truncated payloads (< 21 bytes) rejected cleanly.
    let full = cases[2].to_bytes();
    for len in 0..VehRadio::SIZE {
        assert_eq!(VehRadio::from_bytes(&full[..len]), None, "len {len}");
    }
    // TLV preservation & old-reader compatibility alongside TAG_VEH_STATUS and TAG_VEH_LOOKS.
    let status = VehStatus { have: vstat::ENGINE, ..VehStatus::default() };
    let looks = car_looks();
    let radio = cases[2];
    let mut e = Vec::new();
    ext::push(&mut e, ext::TAG_VEH_STATUS, &status.to_bytes());
    ext::push(&mut e, ext::TAG_VEH_RADIO, &radio.to_bytes());
    ext::push(&mut e, ext::TAG_VEH_LOOKS, &looks.to_bytes());
    let pkt = Packet::VehicleState(VehicleMsg {
        session: 1,
        seq: 2,
        vehicle_id: 3,
        local_id: 1,
        state: car(1),
        ext: e.clone(),
    });
    let Packet::VehicleState(dec) = roundtrip(pkt) else { panic!() };
    assert_eq!(VehRadio::from_bytes(ext::find(&dec.ext, ext::TAG_VEH_RADIO).unwrap()), Some(radio));
    assert_eq!(VehStatus::from_bytes(ext::find(&dec.ext, ext::TAG_VEH_STATUS).unwrap()), Some(status));
    assert!(VehLooks::from_bytes(ext::find(&dec.ext, ext::TAG_VEH_LOOKS).unwrap()).is_some());
    // Simulate an old v2 reader that only knows tags <= 7: unknown tag 8 is skipped without
    // losing records before or after it.
    let known_to_old: Vec<u8> = ext::records(&dec.ext).filter(|(t, _)| *t <= 7).map(|(t, _)| t).collect();
    assert_eq!(known_to_old, vec![ext::TAG_VEH_STATUS, ext::TAG_VEH_LOOKS]);
    // Merge updates TAG_VEH_RADIO cleanly while preserving other tags in order.
    let mut acc = Vec::new();
    ext::merge(&mut acc, &e);
    let updated = VehRadio { flags: 0, station_hash: 0x077E_9145, ..VehRadio::default() };
    let mut newer = Vec::new();
    ext::push(&mut newer, ext::TAG_VEH_RADIO, &updated.to_bytes());
    ext::merge(&mut acc, &newer);
    assert_eq!(VehRadio::from_bytes(ext::find(&acc, ext::TAG_VEH_RADIO).unwrap()), Some(updated));
    assert_eq!(ext::records(&acc).map(|(t, _)| t).collect::<Vec<_>>(), vec![ext::TAG_VEH_LOOKS, ext::TAG_VEH_STATUS, ext::TAG_VEH_RADIO]);
}

#[test]
fn action_extra_and_new_act_bits_roundtrip_and_keep_old_reader_compat() {
    assert_eq!(ext::TAG_VEH_RADIO, 8);
    assert_eq!(ext::TAG_ACTION_EXTRA, 9);
    // All new action bits are distinct from the original 7 bits and from each other.
    let all_bits = [
        act::AIMING,
        act::RAGDOLL,
        act::IN_AIR,
        act::SHOOTING,
        act::SWIMMING,
        act::UNDER_WATER,
        act::DEAD,
        act::JUMPING,
        act::CLIMBING,
        act::VAULTING,
        act::FALLING,
        act::SPRINTING,
        act::RELOADING,
        act::AIM_HIT,
    ];
    let mut union = 0u32;
    for b in all_bits {
        assert_eq!(b.count_ones(), 1);
        assert_eq!(union & b, 0, "duplicate act bit {b:#x}");
        union |= b;
    }

    let acts = ActionState {
        flags: act::AIMING | act::AIM_HIT | act::JUMPING | act::CLIMBING | act::VAULTING | act::FALLING | act::SPRINTING | act::RELOADING,
        aim_at: [100.5, -250.25, 14.75],
        shots: 42,
        jumps: 7,
        wanted: Some(WantedLevel { stars: 2, copied: false }),
        ..ActionState::default()
    };
    let acts_dec = ActionState::from_bytes(&acts.to_bytes()).expect("ActionState decodes");
    assert_eq!(acts_dec, acts);
    // An older v2 reader masking only bits 0..7 still sees AIMING and ignores unknown bits.
    let old_mask = 0x7Fu32;
    assert_eq!(acts_dec.flags & old_mask, act::AIMING);

    let cases = [
        ActionExtra::default(),
        ActionExtra {
            have: aextra::CLIMB,
            climbs: 1,
            climb_kind: climb_kind::VAULT,
            climb_pos: [12.5, -34.25, 5.75],
            climb_heading_deg: 135.0,
        },
        ActionExtra {
            have: aextra::CLIMB,
            climbs: 255,
            climb_kind: climb_kind::CLIMB,
            climb_pos: [-1024.0, 2048.5, 42.125],
            climb_heading_deg: -90.5,
        },
    ];
    for ex in cases {
        let bytes = ex.to_bytes();
        assert_eq!(bytes.len(), ActionExtra::SIZE);
        assert_eq!(ActionExtra::from_bytes(&bytes), Some(ex));
        assert_eq!(ex.has(aextra::CLIMB), ex.have & aextra::CLIMB != 0);
        // Forward compatibility: trailing bytes ignored.
        let mut extended = bytes.clone();
        extended.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(ActionExtra::from_bytes(&extended), Some(ex));
    }
    // Truncated payloads (< 19 bytes) rejected cleanly.
    let full = cases[1].to_bytes();
    for len in 0..ActionExtra::SIZE {
        assert_eq!(ActionExtra::from_bytes(&full[..len]), None, "len {len}");
    }
    // Non-finite floats rejected cleanly.
    let nan_ex = ActionExtra { have: aextra::CLIMB, climb_pos: [f32::NAN, 0.0, 0.0], ..ActionExtra::default() };
    assert_eq!(ActionExtra::from_bytes(&nan_ex.to_bytes()), None);
    let inf_ex = ActionExtra { have: aextra::CLIMB, climb_heading_deg: f32::INFINITY, ..ActionExtra::default() };
    assert_eq!(ActionExtra::from_bytes(&inf_ex.to_bytes()), None);

    // TLV preservation alongside TAG_ACTIONS and TAG_PED_STATUS on STATE and PLAYER_UPDATE.
    let hp = PedStatus { health: 175.0, max_health: 200.0 };
    let ex = cases[1];
    let mut e = Vec::new();
    ext::push(&mut e, ext::TAG_ACTIONS, &acts.to_bytes());
    ext::push(&mut e, ext::TAG_ACTION_EXTRA, &ex.to_bytes());
    ext::push(&mut e, ext::TAG_PED_STATUS, &hp.to_bytes());
    let pkt = Packet::State(StateMsg { session: 9, seq: 11, world: World::default(), state: player(1), ext: e.clone() });
    let Packet::State(dec) = roundtrip(pkt) else { panic!() };
    assert_eq!(ActionState::from_bytes(ext::find(&dec.ext, ext::TAG_ACTIONS).unwrap()), Some(acts));
    assert_eq!(ActionExtra::from_bytes(ext::find(&dec.ext, ext::TAG_ACTION_EXTRA).unwrap()), Some(ex));
    assert_eq!(PedStatus::from_bytes(ext::find(&dec.ext, ext::TAG_PED_STATUS).unwrap()), Some(hp));
    // Old v2 reader knowing only tags <= 8 skips TAG_ACTION_EXTRA (9) and still reads records before & after.
    let known_to_old: Vec<u8> = ext::records(&dec.ext).filter(|(t, _)| *t <= 8).map(|(t, _)| t).collect();
    assert_eq!(known_to_old, vec![ext::TAG_ACTIONS, ext::TAG_PED_STATUS]);
    // Merge updates TAG_ACTION_EXTRA cleanly while keeping tag order.
    let mut acc = Vec::new();
    ext::merge(&mut acc, &e);
    let updated = cases[2];
    let mut newer = Vec::new();
    ext::push(&mut newer, ext::TAG_ACTION_EXTRA, &updated.to_bytes());
    ext::merge(&mut acc, &newer);
    assert_eq!(ActionExtra::from_bytes(ext::find(&acc, ext::TAG_ACTION_EXTRA).unwrap()), Some(updated));
    assert_eq!(ext::records(&acc).map(|(t, _)| t).collect::<Vec<_>>(), vec![ext::TAG_ACTIONS, ext::TAG_PED_STATUS, ext::TAG_ACTION_EXTRA]);
}
