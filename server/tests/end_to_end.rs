//! The real server on a real UDP port, joined by the trainer's own co-op client code and by a
//! second (fake) player: relaying, server info, world sync and kicking, end to end.

use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use menyoo_dx12::coop;
use tides_coop_proto::{ActionState, CoopPacket, FLAG_IN_VEHICLE, PKT_STATE, PedLooks, SERVER_PEER_ID, VehLooks, act, ext};
use tides_server::{Config, Event, WorldMode, run};

fn local_frame() -> coop::LocalCoopFrame {
    coop::LocalCoopFrame {
        pos: [100.0, 200.0, 30.0],
        hour: 9,
        minute: 0,
        weather_id: 1,
        actions: ActionState { jumps: 3, stance: 1, ..ActionState::default() },
        ped_looks: Some(PedLooks { version: 9, outfit: 0x55, items: vec![(7 << 32) | 8] }),
        veh_looks: Some(VehLooks { version: 4, livery: 2, mods: vec![(10, 11)] }),
        ..Default::default()
    }
}

#[test]
fn trainer_client_joins_sees_others_gets_world_and_can_be_kicked() {
    let cfg = Config { name: "Test Srv".into(), port: 0, world: WorldMode::Fixed, time: (21, 30), minute_secs: 0.0, weather: 4, ..Config::default() };
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let net = {
        let stop = stop.clone();
        std::thread::spawn(move || run(cfg, cmd_rx, ev_tx, stop))
    };
    let port = match ev_rx.recv_timeout(Duration::from_secs(5)).expect("server starts") {
        Event::Ready { port, v4, .. } => {
            assert!(v4);
            port
        }
        other => panic!("{other:?}"),
    };

    // The trainer joins exactly as the menu does.
    coop::join_lobby(&format!("127.0.0.1:{port}"), "Tester").expect("join");

    // A second player, sending STATE like a trainer would.
    let buddy = UdpSocket::bind("127.0.0.1:0").unwrap();
    buddy.set_nonblocking(true).unwrap();
    let mut buddy_ext = Vec::new();
    let buddy_actions = ActionState { flags: act::AIMING, aim_at: [1.0, 2.0, 3.0], shots: 4, ..ActionState::default() };
    ext::push(&mut buddy_ext, ext::TAG_ACTIONS, &buddy_actions.to_bytes());
    ext::push(&mut buddy_ext, ext::TAG_PED_LOOKS, &PedLooks { version: 1, outfit: 0x77, items: vec![5, 6] }.to_bytes());
    let buddy_state = CoopPacket {
        kind: PKT_STATE,
        flags: FLAG_IN_VEHICLE,
        peer_id: 777,
        name: "Buddy".into(),
        pos: [110.0, 205.0, 30.0],
        veh_model: 0xC0FFEE,
        veh_pos: [110.0, 205.0, 30.0],
        weapon_hash: 0x1234_5678,
        hour: 15,
        minute: 0,
        ext: buddy_ext,
        ..CoopPacket::default()
    }
    .encode();

    let (mut saw_buddy, mut clock, mut weather, mut buddy_saw_tester) = (false, None, None, false);
    let (mut tester_states, mut tester_looks, mut tester_car_looks) = (0u32, 0u32, 0u32);
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until && !(saw_buddy && clock.is_some() && weather.is_some() && buddy_saw_tester && tester_states >= 10) {
        buddy.send_to(&buddy_state, ("127.0.0.1", port)).unwrap();
        let a = coop::tick_network_and_peers(&local_frame());
        assert!(a.peers.iter().all(|p| p.peer_id != SERVER_PEER_ID), "the server is never spawned as a player");
        saw_buddy |= a.peers.iter().any(|p| {
            p.peer_id == 777
                && p.name == "Buddy"
                && p.weapon_hash == 0x1234_5678
                && p.in_vehicle
                && p.veh_model == 0xC0FFEE
                && p.actions == Some(buddy_actions)
                && p.ped_looks.as_ref().is_some_and(|l| l.outfit == 0x77 && l.items == [5, 6])
        });
        clock = clock.or(a.sync_clock);
        weather = weather.or(a.sync_weather);
        let mut buf = [0u8; tides_coop_proto::COOP_MAX_PACKET];
        while let Ok((n, _)) = buddy.recv_from(&mut buf) {
            if let Some(p) = CoopPacket::decode(&buf[..n])
                && p.kind == PKT_STATE
                && p.name == "Tester"
            {
                // The trainer's actions go in every update; its looks only now and then.
                let acts = ext::find(&p.ext, ext::TAG_ACTIONS).and_then(ActionState::from_bytes);
                buddy_saw_tester |= acts.is_some_and(|a| a.jumps == 3 && a.stance == 1);
                tester_states += 1;
                if let Some(l) = ext::find(&p.ext, ext::TAG_PED_LOOKS).and_then(PedLooks::from_bytes) {
                    assert_eq!((l.outfit, l.items.as_slice()), (0x55, &[(7u64 << 32) | 8][..]));
                    tester_looks += 1;
                }
                if let Some(l) = ext::find(&p.ext, ext::TAG_VEH_LOOKS).and_then(VehLooks::from_bytes) {
                    assert_eq!((l.livery, l.mods.as_slice()), (2, &[(10, 11)][..]));
                    tester_car_looks += 1;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(saw_buddy, "trainer sees the other player");
    let (model, _, _) = coop::peer_vehicle_wanted(777).expect("their car is wanted");
    assert_eq!(model, 0xC0FFEE);
    coop::set_peer_vehicle_ptr(777, 0x5000_0000);
    assert!(coop::peer_vehicle_wanted(777).is_none(), "not asked for twice once shown");
    assert!(buddy_saw_tester, "other player sees the trainer, and what it is doing");
    assert!(tester_looks >= 1 && tester_car_looks >= 1, "looks are sent");
    assert!(tester_looks < tester_states, "looks are not sent in every update ({tester_looks} of {tester_states})");
    assert_eq!(clock, Some((21, 30)), "server clock applied");
    assert_eq!(weather, Some(4), "server weather applied");
    let st = coop::status();
    assert_eq!(st.server_name, "Test Srv");
    assert_eq!((st.server_players, st.server_max_players), (2, 8));

    // Kicked from the console: the trainer leaves by itself and tells the player why.
    cmd_tx.send("kick tester".into()).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until && coop::is_active() {
        coop::tick_network_and_peers(&local_frame());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!coop::is_active(), "kicked player is disconnected");
    let notices = coop::take_notices();
    assert!(notices.iter().any(|n| n.contains("kicked")), "{notices:?}");

    cmd_tx.send("stop".into()).unwrap();
    net.join().unwrap().unwrap();
    assert!(stop.load(Ordering::Relaxed));
}
