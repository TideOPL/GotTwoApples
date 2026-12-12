// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

fn roundtrip(payload: Payload) -> Vec<u8> {
    let pkt = Packet::new(0x1234, 0x5678, 0xA5A5_5A5A, 987_654, payload);
    let raw = pkt.encode().unwrap_or_else(|e| panic!("encode failed: {e}"));
    assert!(raw.len() <= MAX_PACKET_SIZE, "packet {} bytes > {MAX_PACKET_SIZE}", raw.len());
    assert_eq!(peek_version(&raw), Some(PROTO_VERSION));
    let decoded = Packet::decode(&raw).unwrap_or_else(|e| panic!("decode failed: {e}"));
    assert_eq!(decoded, pkt);
    raw
}

fn sample_player(with_aim: bool) -> PlayerState {
    PlayerState {
        pos: [1234.5, -567.25, 42.125],
        vel: [4.5, -1.25, 0.5],
        heading_deg: 215.5,
        move_blend_ratio: 2.75,
        model_hash: 0xDEAD_BEEF_1234_5678,
        weapon_hash: 0x1B06_D571,
        flags: pflag::ON_FOOT | pflag::AIMING | pflag::SPRINTING,
        vehicle_net_id: 0,
        seat: 0,
        state_id: PlayerDiscreteState::Aiming,
        aim_target: with_aim.then_some([1250.0, -540.0, 44.0]),
    }
}

fn sample_radio() -> VehicleRadio {
    VehicleRadio {
        flags: RADIO_ENABLED | RADIO_HAS_TRACK,
        station_hash: 0x5A11_0001,
        track_list_hash: 0x1C00_1234,
        track_sound_hash: 0x0F00_5678,
        track_time_ms: 84_250,
        sent_server_ms: 1_234_567,
    }
}

fn sample_car_state() -> CompactCarState {
    CompactCarState {
        pos: [120.5, -340.25, 18.75],
        rot: quat_from_heading(135.0),
        vel: [22.5, -10.25, 0.5],
        steer: -0.5,
        flags: tflag::HAS_DRIVER | tflag::LIGHTS_OR_RAGDOLL | tflag::LAW,
        health: 220,
    }
    .quantized()
}

fn sample_ped_state() -> CompactPedState {
    CompactPedState {
        pos: [-42.25, 88.5, 12.0],
        vel: [1.5, 0.25, 0.0],
        heading_deg: 90.0,
        flags: tflag::LAW,
        health: 255,
    }
    .quantized()
}

#[test]
fn header_layout_and_version_mismatch() {
    let pkt = Packet::new(0x0102, 0x0304, 0x0506_0708, 0x090A_0B0C, Payload::AckOnly);
    let raw = pkt.encode().unwrap();
    assert_eq!(raw.len(), HEADER_SIZE);
    assert_eq!(&raw[0..4], &MAGIC);
    assert_eq!(raw[4], PROTO_VERSION);
    assert_eq!(raw[5], PacketType::AckOnly as u8);
    assert_eq!(&raw[6..8], &0x0102u16.to_le_bytes());
    assert_eq!(&raw[8..10], &0x0304u16.to_le_bytes());
    assert_eq!(&raw[10..14], &0x0506_0708u32.to_le_bytes());
    assert_eq!(&raw[14..18], &0x090A_0B0Cu32.to_le_bytes());
    assert_eq!(Packet::decode(&raw).unwrap(), pkt);

    // G2MP newer version -> VersionMismatch with readable message
    let mut newer = raw.clone();
    newer[4] = 4;
    let err = Packet::decode(&newer).unwrap_err();
    assert_eq!(err, DecodeError::VersionMismatch { found: 4, expected: PROTO_VERSION });
    let msg = err.to_string();
    assert!(msg.contains("v4") && msg.contains("v3"), "unexpected message: {msg}");

    // G2MP older version
    let mut older = raw.clone();
    older[4] = 2;
    let err = Packet::decode(&older).unwrap_err();
    assert_eq!(err, DecodeError::VersionMismatch { found: 2, expected: PROTO_VERSION });
    assert!(err.to_string().contains("v2"));

    // Legacy v2 MYCP packet -> VersionMismatch(2)
    let legacy = [b'M', b'Y', b'C', b'P', 2, 1, 0, 0];
    assert_eq!(peek_version(&legacy), Some(2));
    assert_eq!(
        Packet::decode(&legacy).unwrap_err(),
        DecodeError::VersionMismatch { found: 2, expected: PROTO_VERSION }
    );

    // Non-matching magic -> NotOurs
    assert_eq!(Packet::decode(b"XXXX\x03\x01").unwrap_err(), DecodeError::NotOurs);
    assert_eq!(Packet::decode(b"G2M").unwrap_err(), DecodeError::NotOurs);
}

#[test]
fn seq_wrapping_comparisons() {
    assert!(seq_newer(1, 0));
    assert!(seq_newer(0, 65535));
    assert!(seq_newer(10, 65530));
    assert!(!seq_newer(65535, 0));
    assert!(!seq_newer(42, 42));
    assert!(seq_older(65535, 0));
    assert!(!seq_older(0, 65535));
}

#[test]
fn connection_and_browser_messages_roundtrip() {
    roundtrip(Payload::Hello(Hello {
        nonce: 0xCAFE_BABE,
        mp_version: MP_VERSION.into(),
        player_name: "Alice".into(),
        caps: caps::ALL_V3,
    }));

    roundtrip(Payload::Welcome(Welcome {
        nonce: 0xCAFE_BABE,
        session_token: 0x1122_3344,
        player_id: 7,
        server_name: "Vice City Free Roam".into(),
        host_player_name: "HostBob".into(),
        max_players: 32,
        player_tick_hz: DEFAULT_PLAYER_TICK_HZ,
        vehicle_tick_hz: DEFAULT_VEHICLE_TICK_HZ,
        traffic_tick_hz: DEFAULT_TRAFFIC_TICK_HZ,
        server_time_ms: 42_000,
        caps: caps::ALL_V3,
    }));

    for reason in [
        RefuseReason::Unknown,
        RefuseReason::ServerFull,
        RefuseReason::Banned,
        RefuseReason::VersionMismatch,
        RefuseReason::NameTaken,
        RefuseReason::InvalidName,
        RefuseReason::Kicked,
        RefuseReason::ServerStopping,
        RefuseReason::TimedOut,
        RefuseReason::PasswordInvalid,
    ] {
        let r = Refuse { reason, message: String::new() };
        assert!(!r.display_message().is_empty());
        roundtrip(Payload::Refuse(r));
        let custom = Refuse { reason, message: "custom reason".into() };
        assert_eq!(custom.display_message(), "custom reason");
        roundtrip(Payload::Refuse(custom));
    }

    roundtrip(Payload::Ping(Ping { client_time_ms: 1000, nonce: 0xABCD }));
    let pong = Pong {
        client_time_ms: 1000,
        server_rx_ms: 5030,
        server_tx_ms: 5034,
        nonce: 0xABCD,
    };
    roundtrip(Payload::Pong(pong));
    // Client sent at 1000, received at 1064 (server spent 4 ms, 30 ms each way, clock +4000 ms).
    let sample = pong.compute_sample(1064);
    assert_eq!(sample.rtt_ms, 60);
    assert_eq!(sample.clock_offset_ms, 4000);

    // Wrapping u32 timestamp test across 0xFFFF_FFFF -> 0
    let wrap_pong = Pong {
        client_time_ms: u32::MAX - 10,
        server_rx_ms: 1020,
        server_tx_ms: 1022,
        nonce: 9,
    };
    let wrap_sample = wrap_pong.compute_sample(31); // 42 ms elapsed on client, 2 ms on server -> 40 ms RTT
    assert_eq!(wrap_sample.rtt_ms, 40);

    for reason in [
        ByeReason::Leaving,
        ByeReason::Timeout,
        ByeReason::Kicked,
        ByeReason::ServerShutdown,
        ByeReason::Error,
    ] {
        roundtrip(Payload::Bye(Bye { reason, session_token: 0x9988_7766 }));
    }

    roundtrip(Payload::InfoRequest(InfoRequest { nonce: 0x0123_4567_89AB_CDEF }));
    for (public, uses_tunnel) in [(false, false), (true, false), (false, true), (true, true)] {
        roundtrip(Payload::InfoResponse(InfoResponse {
            nonce: 0x0123_4567_89AB_CDEF,
            server_name: "Leonida Drift".into(),
            host_name: "Tide".into(),
            players: 5,
            max_players: 16,
            mp_version: MP_VERSION.into(),
            public,
            uses_tunnel,
        }));
    }

    roundtrip(Payload::AckOnly);
}

#[test]
fn player_state_all_discrete_states_roundtrip() {
    roundtrip(Payload::PlayerState(PlayerStateMsg {
        player_id: 3,
        state: sample_player(false),
    }));
    roundtrip(Payload::PlayerState(PlayerStateMsg {
        player_id: 4,
        state: sample_player(true),
    }));

    for id in 0..=20u16 {
        let discrete = PlayerDiscreteState::from_u16(id).expect("valid discrete state");
        let mut st = sample_player(false);
        st.state_id = discrete;
        if discrete == PlayerDiscreteState::InVehicle {
            st.flags = pflag::IN_VEHICLE;
            st.vehicle_net_id = 42;
            st.seat = 1;
        }
        roundtrip(Payload::PlayerState(PlayerStateMsg { player_id: 1, state: st }));
    }
    assert_eq!(PlayerDiscreteState::from_u16(21), None);
}

#[test]
fn vehicle_state_all_classes_controls_and_radio_roundtrip() {
    let base = VehicleState {
        net_id: 101,
        owner_id: 2,
        model: 0x7777_8888_9999_AAAA,
        class: VehicleClass::Wheeled,
        pos: [500.0, -1200.0, 25.0],
        rot: quat_from_heading(45.0),
        lin_vel: [35.0, 12.0, -0.5],
        ang_vel: [0.1, -0.2, 0.3],
        flags: vflag::ENGINE_ON | vflag::LIGHTS | vflag::HIGH_BEAMS | vflag::SIREN | vflag::HORN,
        siren_state: 3,
        health: 850,
        controls: VehicleControls::None,
        radio: None,
        doors_open: 0,
    };

    // Wheeled & Bike with DriverInputs (and with radio)
    for class in [VehicleClass::Wheeled, VehicleClass::Bike] {
        let mut v = base;
        v.class = class;
        v.controls = VehicleControls::Driver(DriverInputs {
            steer: -0.75,
            throttle: 0.9,
            brake: 0.1,
            handbrake: true,
        });
        v.radio = Some(sample_radio());
        roundtrip(Payload::VehicleState(v));

        // Without controls or radio (parked)
        v.controls = VehicleControls::None;
        v.radio = None;
        roundtrip(Payload::VehicleState(v));
    }

    // Plane & Heli with AircraftControls (all landing gear states)
    for class in [VehicleClass::Plane, VehicleClass::Heli] {
        for gear in [
            LandingGearState::Deployed,
            LandingGearState::Retracting,
            LandingGearState::Retracted,
            LandingGearState::Deploying,
            LandingGearState::Broken,
        ] {
            let mut v = base;
            v.class = class;
            v.controls = VehicleControls::Aircraft(AircraftControls {
                pitch: 0.25,
                roll: -0.4,
                yaw: 0.15,
                throttle: 1.0,
                landing_gear: gear,
            });
            v.radio = Some(sample_radio());
            roundtrip(Payload::VehicleState(v));
        }
    }

    // Boat & Other without controls
    for class in [VehicleClass::Boat, VehicleClass::Other] {
        let mut v = base;
        v.class = class;
        v.controls = VehicleControls::None;
        roundtrip(Payload::VehicleState(v));

        // Mismatched controls must be rejected on encode
        v.controls = VehicleControls::Driver(DriverInputs::default());
        assert!(Packet::new(1, 0, 0, 0, Payload::VehicleState(v)).encode().is_err());

        v.controls = VehicleControls::Aircraft(AircraftControls::default());
        assert!(Packet::new(1, 0, 0, 0, Payload::VehicleState(v)).encode().is_err());
    }

    // Cross-class mismatches (Aircraft on Wheeled, Driver on Plane) rejected
    let mut bad = base;
    bad.class = VehicleClass::Wheeled;
    bad.controls = VehicleControls::Aircraft(AircraftControls::default());
    assert!(Packet::new(1, 0, 0, 0, Payload::VehicleState(bad)).encode().is_err());

    bad.class = VehicleClass::Plane;
    bad.controls = VehicleControls::Driver(DriverInputs::default());
    assert!(Packet::new(1, 0, 0, 0, Payload::VehicleState(bad)).encode().is_err());

    // Verify ported v2 radio timing constants
    assert_eq!(RADIO_HEARTBEAT_ON_MS, 2500.0);
    assert_eq!(RADIO_HEARTBEAT_OFF_MS, 5000.0);
    assert_eq!(RADIO_TIME_JUMP_MS, 1500);
    assert!(sample_radio().enabled());
    assert!(sample_radio().has_track());
}

#[test]
fn vehicle_state_flags_indicators_and_doors_roundtrip_and_v3_compat() {
    use crate::vehicle::vdoor;

    // 1. All vehicle status flags (lights, high beams, brake lights, indicators/hazards, siren, horn, engine)
    let all_flags = vflag::ENGINE_ON
        | vflag::LIGHTS
        | vflag::HIGH_BEAMS
        | vflag::SIREN
        | vflag::HORN
        | vflag::DESTROYED
        | vflag::ON_FIRE
        | vflag::BRAKE_LIGHTS
        | vflag::INDICATOR_LEFT
        | vflag::INDICATOR_RIGHT;

    // When doors_open == 0, wire size stays exact BASE_SIZE (byte-for-byte v3 compatible!)
    let mut closed = VehicleState {
        net_id: 77,
        owner_id: 4,
        model: 0xDEAD_BEEF_CAFE_BABE,
        class: VehicleClass::Wheeled,
        pos: [10.0, 20.0, 30.0],
        rot: quat_from_heading(90.0),
        lin_vel: [5.0, 0.0, 0.0],
        ang_vel: [0.0, 0.0, 0.0],
        flags: all_flags,
        siren_state: 5,
        health: 500,
        controls: VehicleControls::None,
        radio: None,
        doors_open: 0,
    };
    assert!(closed.hazards());
    let raw_closed = roundtrip(Payload::VehicleState(closed));
    assert_eq!(raw_closed.len(), HEADER_SIZE + VehicleState::BASE_SIZE);

    // Individual indicator bits (left only, right only)
    for (flags, is_haz) in [
        (vflag::INDICATOR_LEFT, false),
        (vflag::INDICATOR_RIGHT, false),
        (vflag::INDICATOR_LEFT | vflag::INDICATOR_RIGHT, true),
        (vflag::BRAKE_LIGHTS | vflag::LIGHTS, false),
    ] {
        let mut st = closed;
        st.flags = flags;
        assert_eq!(st.hazards(), is_haz);
        roundtrip(Payload::VehicleState(st));
    }

    // 2. Doors open bitmask (single doors 0..=5 incl. bonnet & boot, all open, and with controls + radio)
    for door_idx in 0..8u8 {
        let mut st = closed;
        st.set_door_open(door_idx, true);
        assert!(st.door_open(door_idx));
        assert_eq!(st.doors_open, 1u8 << door_idx);
        let raw = roundtrip(Payload::VehicleState(st));
        assert_eq!(raw.len(), HEADER_SIZE + VehicleState::BASE_SIZE + 1);
        st.set_door_open(door_idx, false);
        assert!(!st.door_open(door_idx));
        assert_eq!(st.doors_open, 0);
    }

    // Combined standard doors (FL + FR + Hood + Trunk) alongside DriverInputs and Radio
    closed.controls = VehicleControls::Driver(DriverInputs {
        steer: 0.25,
        throttle: 0.0,
        brake: 0.8,
        handbrake: false,
    });
    closed.radio = Some(sample_radio());
    closed.doors_open = vdoor::FRONT_LEFT | vdoor::FRONT_RIGHT | vdoor::HOOD | vdoor::TRUNK;
    let raw_combo = roundtrip(Payload::VehicleState(closed));
    assert_eq!(
        raw_combo.len(),
        HEADER_SIZE + VehicleState::BASE_SIZE + DriverInputs::SIZE + VehicleRadio::SIZE + 1
    );

    // 3. Wire-managed bits (13..=15) passed in `flags` are stripped and never leak back
    let mut dirty = VehicleState {
        flags: vflag::LIGHTS | (1 << 13) | (1 << 14) | (1 << 15),
        doors_open: 0,
        ..VehicleState::default()
    };
    let raw_dirty = Packet::new(1, 0, 0, 0, Payload::VehicleState(dirty)).encode().unwrap();
    let decoded = match Packet::decode(&raw_dirty).unwrap().payload {
        Payload::VehicleState(v) => v,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(decoded.flags, vflag::LIGHTS);
    assert_eq!(decoded.doors_open, 0);

    // 4. Truncated packet with HAS_DOORS (bit 13) forced without trailing byte must error cleanly
    dirty.flags = vflag::LIGHTS;
    let mut trunc_doors = Packet::new(1, 0, 0, 0, Payload::VehicleState(dirty)).encode().unwrap();
    let flags_off = HEADER_SIZE + 67;
    let f = u16::from_le_bytes([trunc_doors[flags_off], trunc_doors[flags_off + 1]]) | (1 << 13);
    trunc_doors[flags_off..flags_off + 2].copy_from_slice(&f.to_le_bytes());
    assert_eq!(Packet::decode(&trunc_doors).unwrap_err(), DecodeError::Truncated);
}

#[test]
fn all_reliable_event_types_roundtrip() {
    let all_payloads = vec![
        EventPayload::Jump { pos: [1.0, 2.0, 3.0], heading_deg: 90.0 },
        EventPayload::Climb { pos: [4.0, 5.0, 6.0], heading_deg: 180.0 },
        EventPayload::Vault { pos: [7.0, 8.0, 9.0], heading_deg: 270.0 },
        EventPayload::EnterVehicle { vehicle_net_id: 55, seat: 0 },
        EventPayload::ExitVehicle { vehicle_net_id: 55, seat: 1 },
        EventPayload::Ragdoll { pos: [10.0, 20.0, 30.0], vel: [-2.0, 3.0, 4.0], duration_ms: 1500 },
        EventPayload::Melee {
            target_net_id: 99,
            pos: [11.0, 22.0, 33.0],
            heading_deg: 12.5,
            move_id: 4,
        },
        EventPayload::Emote {
            dict_hash: 0x1111_2222,
            clip_hash: 0x3333_4444,
            flags: anim::LOOP | anim::UPPER_BODY,
        },
        EventPayload::Death { pos: [100.0, -50.0, 5.0], killer_id: 2, weapon_hash: 0x9999_0001 },
        EventPayload::Respawn { pos: [0.0, 0.0, 10.0], heading_deg: 0.0 },
        EventPayload::WeaponFire(vec![
            WeaponFireEntry {
                weapon_hash: 0x1B06_D571,
                origin: [1.0, 2.0, 3.0],
                target: [50.0, 60.0, 4.0],
                time_offset_ms: 0,
            },
            WeaponFireEntry {
                weapon_hash: 0x1B06_D571,
                origin: [1.2, 2.1, 3.0],
                target: [51.0, 59.5, 4.2],
                time_offset_ms: 90,
            },
        ]),
        EventPayload::Chat { text: "Meet at Ocean Beach!".into() },
        EventPayload::World(WorldState {
            hour: 22,
            minute: 45,
            weather: 7,
            flags: wflag::APPLY_TIME | wflag::APPLY_WEATHER,
        }),
        EventPayload::PedLooks(PedLooksState {
            version: 3,
            outfit_hash: 0x2F68_63DD,
            items: vec![
                PedLooksItem {
                    item_hash: 0x1111_AAAA,
                    var_hash: 0x44E2_1C90,
                    category_hash: 0xABCD_0001,
                },
                PedLooksItem {
                    item_hash: 0x2222_BBBB,
                    var_hash: 0,
                    category_hash: 0xABCD_0002,
                },
            ],
        }),
        EventPayload::VehicleLooks(VehicleLooksState {
            net_id: 0x0001_0007,
            version: 2,
            model: 0x1122_3344_5566_7788,
            kit: 0xAA00_0001,
            preset: 0xBB00_0002,
            flags: vlook_flag::PARTS_COMPLETE,
            parts: vec![
                VehicleLooksPart { slot_hash: 0x805D_8F10, item_hash: 0xCC00_0001 },
                VehicleLooksPart { slot_hash: 0xFDB5_08CB, item_hash: 0xCC00_0002 },
            ],
            extras_mask: Some(0x0000_0005),
            dirt_level: Some(64),
        }),
    ];

    for (i, payload) in all_payloads.into_iter().enumerate() {
        let ev = ReliableEvent { event_seq: i as u16, sender_id: 7, payload };
        let raw = roundtrip(Payload::ReliableEvents(ReliableEventsMsg { events: vec![ev.clone()] }));
        assert_eq!(raw.len(), HEADER_SIZE + 1 + ev.wire_size());
    }
}

#[test]
fn traffic_registry_messages_roundtrip() {
    roundtrip(Payload::EntityAdmitRequest(EntityAdmitRequest {
        local_token: 42,
        model: 0xAAAA_BBBB_CCCC_DDDD,
        state: CompactEntityState::Vehicle(sample_car_state()),
    }));
    roundtrip(Payload::EntityAdmitRequest(EntityAdmitRequest {
        local_token: 43,
        model: 0x1111_2222_3333_4444,
        state: CompactEntityState::Ped(sample_ped_state()),
    }));

    roundtrip(Payload::EntityAdmitted(EntityAdmitted {
        local_token: 42,
        net_id: 1001,
        owner_id: 3,
        kind: EntityKind::Vehicle,
        model: 0xAAAA_BBBB_CCCC_DDDD,
        generation: 15,
    }));

    roundtrip(Payload::EntityState(EntityStateMsg {
        entries: vec![
            EntityStateEntry {
                net_id: 1001,
                state: CompactEntityState::Vehicle(sample_car_state()),
            },
            EntityStateEntry {
                net_id: 1002,
                state: CompactEntityState::Ped(sample_ped_state()),
            },
        ],
    }));

    roundtrip(Payload::EntityOwnerChange(EntityOwnerChange {
        net_id: 1001,
        new_owner_id: 5,
        generation: 16,
    }));

    for reason in [
        DespawnReason::OutOfRange,
        DespawnReason::Destroyed,
        DespawnReason::OwnerLeft,
        DespawnReason::CapEvicted,
        DespawnReason::PromotedToVehicle,
        DespawnReason::ServerRemoved,
    ] {
        roundtrip(Payload::EntityDespawn(EntityDespawn {
            net_id: 1001,
            reason,
            generation: 17,
        }));
    }

    // Multi-part EntityListDigest splitting and roundtrip
    let all_ids: Vec<u32> = (1..=600).collect();
    let parts = EntityListDigest::split(99, &all_ids);
    assert_eq!(parts.len(), 3);
    let mut reconstructed = Vec::new();
    for (idx, part) in parts.iter().enumerate() {
        assert_eq!(part.part, idx as u8);
        assert_eq!(part.parts, 3);
        let raw = roundtrip(Payload::EntityListDigest(part.clone()));
        assert!(raw.len() <= MAX_PACKET_SIZE);
        reconstructed.extend_from_slice(&part.net_ids);
    }
    assert_eq!(reconstructed, all_ids);

    // EntityStateMsg splitting for large sets
    let many_entries: Vec<EntityStateEntry> = (1..=100)
        .map(|id| EntityStateEntry {
            net_id: id,
            state: if id % 2 == 0 {
                CompactEntityState::Vehicle(sample_car_state())
            } else {
                CompactEntityState::Ped(sample_ped_state())
            },
        })
        .collect();
    let batches = EntityStateMsg::split(&many_entries);
    assert!(batches.len() >= 3);
    let mut total = 0;
    for batch in batches {
        total += batch.entries.len();
        let raw = roundtrip(Payload::EntityState(batch));
        assert!(raw.len() <= MAX_PACKET_SIZE);
    }
    assert_eq!(total, 100);
}

#[test]
fn max_packet_sizes_never_exceed_1200_bytes() {
    // Worst-case Welcome
    let raw = roundtrip(Payload::Welcome(Welcome {
        nonce: u32::MAX,
        session_token: u32::MAX,
        player_id: u16::MAX,
        server_name: "S".repeat(MAX_SERVER_NAME_BYTES),
        host_player_name: "H".repeat(MAX_NAME_BYTES),
        max_players: 255,
        player_tick_hz: 60,
        vehicle_tick_hz: 60,
        traffic_tick_hz: 30,
        server_time_ms: u32::MAX,
        caps: u32::MAX,
    }));
    assert!(raw.len() <= MAX_PACKET_SIZE);

    // Worst-case Refuse
    let raw = roundtrip(Payload::Refuse(Refuse {
        reason: RefuseReason::Banned,
        message: "X".repeat(MAX_REASON_BYTES),
    }));
    assert!(raw.len() <= MAX_PACKET_SIZE);

    // Worst-case InfoResponse
    let raw = roundtrip(Payload::InfoResponse(InfoResponse {
        nonce: u64::MAX,
        server_name: "S".repeat(MAX_SERVER_NAME_BYTES),
        host_name: "H".repeat(MAX_NAME_BYTES),
        players: 255,
        max_players: 255,
        mp_version: "V".repeat(MAX_VERSION_BYTES),
        public: true,
        uses_tunnel: true,
    }));
    assert!(raw.len() <= MAX_PACKET_SIZE);

    // Worst-case VehicleState (Aircraft + Radio + Doors)
    let raw = roundtrip(Payload::VehicleState(VehicleState {
        net_id: u32::MAX,
        owner_id: u16::MAX,
        model: u64::MAX,
        class: VehicleClass::Plane,
        pos: [99_999.0, -99_999.0, 5000.0],
        rot: [0.0, 0.0, 0.0, 1.0],
        lin_vel: [300.0, -300.0, 50.0],
        ang_vel: [5.0, -5.0, 5.0],
        flags: vflag::ENGINE_ON
            | vflag::LIGHTS
            | vflag::HIGH_BEAMS
            | vflag::SIREN
            | vflag::HORN
            | vflag::BRAKE_LIGHTS
            | vflag::INDICATOR_LEFT
            | vflag::INDICATOR_RIGHT,
        siren_state: MAX_SIREN_STATE,
        health: 1000,
        controls: VehicleControls::Aircraft(AircraftControls {
            pitch: 1.0,
            roll: -1.0,
            yaw: 0.5,
            throttle: 1.0,
            landing_gear: LandingGearState::Retracted,
        }),
        radio: Some(sample_radio()),
        doors_open: crate::vehicle::vdoor::STANDARD_MASK,
    }));
    assert_eq!(raw.len(), HEADER_SIZE + VehicleState::MAX_SIZE);
    assert!(raw.len() <= MAX_PACKET_SIZE);

    // Worst-case WeaponFire batch (16 shots)
    let shots = vec![
        WeaponFireEntry {
            weapon_hash: 0xDEAD_BEEF,
            origin: [1.0, 2.0, 3.0],
            target: [4.0, 5.0, 6.0],
            time_offset_ms: 10,
        };
        MAX_WEAPON_FIRE_BATCH
    ];
    let raw = roundtrip(Payload::ReliableEvents(ReliableEventsMsg {
        events: vec![ReliableEvent {
            event_seq: 0,
            sender_id: 1,
            payload: EventPayload::WeaponFire(shots),
        }],
    }));
    assert!(raw.len() <= MAX_PACKET_SIZE);

    // Worst-case Chat event
    let raw = roundtrip(Payload::ReliableEvents(ReliableEventsMsg {
        events: vec![ReliableEvent {
            event_seq: 1,
            sender_id: 1,
            payload: EventPayload::Chat { text: "C".repeat(MAX_CHAT_BYTES) },
        }],
    }));
    assert!(raw.len() <= MAX_PACKET_SIZE);

    // Worst-case PedLooks event (MAX_PED_LOOKS_ITEMS = 48)
    let max_looks = PedLooksState {
        version: u32::MAX,
        outfit_hash: 0xCAFE_BABE,
        items: (1..=MAX_PED_LOOKS_ITEMS as u32)
            .map(|i| PedLooksItem {
                item_hash: 0x1000 + i,
                var_hash: 0x2000 + i,
                category_hash: 0x3000 + i,
            })
            .collect(),
    };
    assert_eq!(max_looks.payload_size(), MAX_PED_LOOKS_BYTES);
    let raw = roundtrip(Payload::ReliableEvents(ReliableEventsMsg {
        events: vec![ReliableEvent {
            event_seq: 2,
            sender_id: 1,
            payload: EventPayload::PedLooks(max_looks),
        }],
    }));
    assert!(raw.len() <= MAX_PACKET_SIZE);

    // Worst-case VehicleLooks event (MAX_VEHICLE_LOOKS_PARTS = 64 + extras + dirt)
    let max_veh_looks = VehicleLooksState {
        net_id: u32::MAX,
        version: u32::MAX,
        model: u64::MAX,
        kit: 0x1234_5678,
        preset: 0x9ABC_DEF0,
        flags: vlook_flag::PARTS_COMPLETE,
        parts: (1..=MAX_VEHICLE_LOOKS_PARTS as u32)
            .map(|i| VehicleLooksPart { slot_hash: 0x5000 + i, item_hash: 0x6000 + i })
            .collect(),
        extras_mask: Some(0xFFFF_FFFF),
        dirt_level: Some(255),
    };
    assert_eq!(max_veh_looks.payload_size(), MAX_VEHICLE_LOOKS_BYTES);
    let raw = roundtrip(Payload::ReliableEvents(ReliableEventsMsg {
        events: vec![ReliableEvent {
            event_seq: 3,
            sender_id: 1,
            payload: EventPayload::VehicleLooks(max_veh_looks),
        }],
    }));
    assert!(raw.len() <= MAX_PACKET_SIZE);

    // Worst-case EntityStateMsg (40 cars)
    let max_cars: Vec<EntityStateEntry> = (1..=MAX_ENTITY_STATES_PER_PACKET as u32)
        .map(|net_id| EntityStateEntry {
            net_id,
            state: CompactEntityState::Vehicle(sample_car_state()),
        })
        .collect();
    let raw = roundtrip(Payload::EntityState(EntityStateMsg { entries: max_cars }));
    assert!(raw.len() <= MAX_PACKET_SIZE);

    // Worst-case EntityListDigest (256 ids)
    let max_ids: Vec<u32> = (1..=MAX_DIGEST_IDS_PER_PACKET as u32).collect();
    let raw = roundtrip(Payload::EntityListDigest(EntityListDigest {
        generation: u32::MAX,
        part: 0,
        parts: 1,
        net_ids: max_ids,
    }));
    assert!(raw.len() <= MAX_PACKET_SIZE);
}

#[test]
fn traffic_quantization_precision_bounds() {
    // 1. Position precision: 1/64 m -> <= 0.0078125 m error over full ±100_000 m range
    let test_positions = [
        [0.0, 0.0, 0.0],
        [123.456, -789.012, 34.567],
        [99_999.9, -99_999.9, 12_345.678],
        [-0.004, 0.008, -0.015],
    ];
    for p in test_positions {
        let q = wire::quantize_pos_i24(p);
        let back = wire::dequantize_pos_i24(q);
        for i in 0..3 {
            let err = (p[i] - back[i]).abs();
            assert!(err <= 0.008, "pos axis {i} error {err} > 0.008 m for {}", p[i]);
        }
    }

    // 2. Quaternion precision: smallest-three 15-bit -> <= 0.009 deg angular error (analytical worst case ~0.0086 deg)
    let mut max_angle_err = 0.0f32;
    for ax in [-1.0f32, -0.3, 0.0, 0.4, 1.0] {
        for ay in [-1.0f32, -0.5, 0.2, 0.9] {
            for az in [-1.0f32, 0.0, 0.7, 1.0] {
                for aw in [-1.0f32, -0.25, 0.0, 0.6, 1.0] {
                    if ax == 0.0 && ay == 0.0 && az == 0.0 && aw == 0.0 {
                        continue;
                    }
                    let q = normalize_quat([ax, ay, az, aw]);
                    let packed = wire::quantize_quat_48(q);
                    let back = wire::dequantize_quat_48(packed);
                    let angle_err = quat_angle_deg(q, back);
                    max_angle_err = max_angle_err.max(angle_err);
                    assert!(
                        angle_err <= 0.009,
                        "quat angle err {angle_err} deg > 0.009 for {q:?}"
                    );
                }
            }
        }
    }
    assert!(max_angle_err > 0.0);

    // 3. Velocity precision: cm/s -> <= 0.005 m/s over ±327.67 m/s
    for v in [-327.67f32, -123.456, -0.004, 0.0, 15.789, 250.333, 327.67] {
        let back = wire::dequantize_vel_i16(wire::quantize_vel_i16(v));
        let err = (v - back).abs();
        assert!(err <= 0.0051, "vel err {err} > 0.005 m/s for {v}");
    }

    // 4. Heading precision: 360/65536 deg -> <= 0.0028 deg (including negative and >360 wrap)
    for deg in [-720.0f32, -180.0, -0.01, 0.0, 45.123, 179.999, 359.999, 725.5] {
        let back = wire::dequantize_heading_u16(wire::quantize_heading_u16(deg));
        let err = heading_diff_deg(deg, back).abs();
        assert!(err <= 0.0028, "heading err {err} > 0.0028 deg for {deg}");
    }

    // 5. Steering precision: 1/127 -> <= 0.004
    for s in [-1.0f32, -0.666, -0.123, 0.0, 0.333, 0.999, 1.0] {
        let back = wire::dequantize_unit_i8(wire::quantize_unit_i8(s));
        let err = (s - back).abs();
        assert!(err <= 0.004, "steer err {err} > 0.004 for {s}");
    }

    // 6. Health precision: 1/255 -> <= 0.002
    for h in [0.0f32, 0.123, 0.5, 0.876, 1.0] {
        let back = wire::dequantize_health_u8(wire::quantize_health_u8(h));
        let err = (h - back).abs();
        assert!(err <= 0.002, "health err {err} > 0.002 for {h}");
    }
}

#[test]
fn reliable_channel_loss_resend_dedupe_and_reordering() {
    let mut tx = ReliableChannel::new();
    let mut rx = ReliableChannel::new();

    // Enqueue 3 events from sender 1 and send them as separate packets so we can simulate
    // loss, duplication, and reordering independently.
    tx.enqueue(1, EventPayload::Jump { pos: [1.0, 0.0, 0.0], heading_deg: 0.0 });
    let mut p0 = tx.poll_send(0);
    assert_eq!(p0.len(), 1);
    let pkt0 = p0.pop().unwrap();

    tx.enqueue(1, EventPayload::Climb { pos: [2.0, 0.0, 0.0], heading_deg: 90.0 });
    let mut p1 = tx.poll_send(10);
    assert_eq!(p1.len(), 1);
    let pkt1 = p1.pop().unwrap();

    tx.enqueue(1, EventPayload::Vault { pos: [3.0, 0.0, 0.0], heading_deg: 180.0 });
    let mut p2 = tx.poll_send(20);
    assert_eq!(p2.len(), 1);
    let pkt2 = p2.pop().unwrap();

    assert_eq!(tx.pending_count(), 3);

    // Helper to extract events from a ReliableEvents packet
    let unwrap_events = |p: &Packet| match &p.payload {
        Payload::ReliableEvents(m) => m.events.clone(),
        other => panic!("expected ReliableEvents, got {other:?}"),
    };

    // Simulate LOSS of pkt0, REORDERING (pkt2 arrives before pkt1), and DUPLICATION (pkt2 arrives twice).
    let d1 = rx.on_receive(&pkt2.header, &unwrap_events(&pkt2), 40);
    assert!(d1.is_empty(), "event 2 must wait for missing 0 and 1");

    // Duplicate of pkt2
    let d_dup = rx.on_receive(&pkt2.header, &unwrap_events(&pkt2), 45);
    assert!(d_dup.is_empty());

    // pkt1 arrives out-of-order (still waiting for pkt0)
    let d2 = rx.on_receive(&pkt1.header, &unwrap_events(&pkt1), 50);
    assert!(d2.is_empty(), "events 1 and 2 must wait for missing 0");

    // rx sends an ack packet back to tx -> tx sees pkt1 and pkt2 acked, only event 0 remains pending!
    let ack_pkt = rx.poll_ack_packet(55).expect("rx should have dirty ack");
    assert_eq!(ack_pkt.header.packet_type, PacketType::AckOnly);
    tx.process_header(&ack_pkt.header, 80);
    assert_eq!(tx.pending_count(), 1, "events 1 and 2 should be retired, event 0 still unacked");
    assert!(tx.srtt_ms().is_some(), "RTT sample should have been recorded from ack");

    // Before RTO expires, tx does not resend event 0.
    let rto = tx.rto_ms();
    assert!(tx.poll_send(rto.saturating_sub(1)).is_empty());

    // Once RTO expires, tx resends ONLY event 0!
    let resent = tx.poll_send(rto);
    assert_eq!(resent.len(), 1);
    let resent_events = unwrap_events(&resent[0]);
    assert_eq!(resent_events.len(), 1);
    assert_eq!(resent_events[0].event_seq, 0);

    // Now rx receives the resent pkt0 -> all 3 events flush in strict order 0, 1, 2!
    let delivered = rx.on_receive(&resent[0].header, &resent_events, rto + 30);
    assert_eq!(delivered.len(), 3);
    assert_eq!(delivered[0].event_seq, 0);
    assert_eq!(delivered[1].event_seq, 1);
    assert_eq!(delivered[2].event_seq, 2);
    assert!(matches!(delivered[0].payload, EventPayload::Jump { .. }));
    assert!(matches!(delivered[1].payload, EventPayload::Climb { .. }));
    assert!(matches!(delivered[2].payload, EventPayload::Vault { .. }));

    // A late duplicate of pkt0 must be dropped cleanly.
    let late_dup = rx.on_receive(&pkt0.header, &unwrap_events(&pkt0), rto + 40);
    assert!(late_dup.is_empty(), "duplicate event 0 must not be delivered twice");

    // Final ack drains tx send queue completely.
    let final_ack = rx.poll_ack_packet(rto + 40).unwrap();
    tx.process_header(&final_ack.header, rto + 60);
    assert_eq!(tx.pending_count(), 0);
}

#[test]
fn reliable_channel_multi_sender_independence_and_batch_splitting() {
    let mut tx = ReliableChannel::new();
    let mut rx = ReliableChannel::new();

    // Sender 10 has a lost event 0, then event 1 arrives; Sender 20 sends event 0.
    // Sender 20 must be delivered immediately without being blocked by Sender 10.
    let s10_e1 = ReliableEvent {
        event_seq: 1,
        sender_id: 10,
        payload: EventPayload::Chat { text: "s10 second".into() },
    };
    let s20_e0 = ReliableEvent {
        event_seq: 0,
        sender_id: 20,
        payload: EventPayload::Chat { text: "s20 first".into() },
    };
    let hdr = Header::new(PacketType::ReliableEvents, 1, 0, 0, 100);
    let delivered = rx.on_receive(&hdr, &[s10_e1, s20_e0], 100);
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].sender_id, 20);
    assert_eq!(delivered[0].event_seq, 0);

    // Now enqueue 20 max-size chat events (20 * ~206 bytes > 4000 bytes) and ensure poll_send
    // splits them into packets each <= MAX_PACKET_SIZE.
    for i in 0..20 {
        tx.enqueue(5, EventPayload::Chat { text: format!("{i:03}_") + &"A".repeat(190) });
    }
    let pkts = tx.poll_send(1000);
    assert!(pkts.len() >= 4);
    let mut total_events = 0;
    for pkt in pkts {
        let raw = pkt.encode().expect("split packet must fit MAX_PACKET_SIZE");
        assert!(raw.len() <= MAX_PACKET_SIZE);
        let decoded = Packet::decode(&raw).unwrap();
        if let Payload::ReliableEvents(m) = decoded.payload {
            total_events += m.events.len();
        }
    }
    assert_eq!(total_events, 20);
}

#[test]
fn reliable_channel_rtt_adaptation_and_wraparound() {
    let mut fast = ReliableChannel::new();
    let mut slow = ReliableChannel::new();

    // Fast link: 20 ms RTT samples -> RTO should tighten toward MIN_RTO_MS
    for i in 0..10u64 {
        fast.enqueue(1, EventPayload::EnterVehicle { vehicle_net_id: i as u32 + 1, seat: 0 });
        let pkts = fast.poll_send(i * 100);
        let ack_hdr = Header::new(PacketType::AckOnly, (i + 1) as u16, pkts[0].header.seq, 0, 0);
        fast.process_header(&ack_hdr, i * 100 + 20);
    }
    assert!(fast.rto_ms() <= 80, "fast link RTO should adapt down, got {}", fast.rto_ms());

    // Slow link: 400 ms RTT samples -> RTO should grow well above initial 200 ms
    for i in 0..10u64 {
        slow.enqueue(1, EventPayload::EnterVehicle { vehicle_net_id: i as u32 + 1, seat: 0 });
        let pkts = slow.poll_send(i * 1000);
        let ack_hdr = Header::new(PacketType::AckOnly, (i + 1) as u16, pkts[0].header.seq, 0, 0);
        slow.process_header(&ack_hdr, i * 1000 + 400);
    }
    assert!(slow.rto_ms() >= 400, "slow link RTO should adapt up, got {}", slow.rto_ms());

    // Ack bitfield helper across u16 wraparound
    assert!(is_seq_acked(65535, 1, 0b10)); // ack=1, diff=2 -> bit 1
    assert!(is_seq_acked(0, 1, 0b01)); // ack=1, diff=1 -> bit 0
    assert!(!is_seq_acked(65535, 1, 0b01));
    assert!(is_seq_acked(1, 1, 0));
}

#[test]
fn shared_math_snap_threshold_and_projective_velocity_blending() {
    // Speed-scaled snap threshold: max(6.0, speed * 0.3)
    assert_eq!(snap_threshold(0.0), 6.0);
    assert_eq!(snap_threshold(10.0), 6.0);
    assert_eq!(snap_threshold(20.0), 6.0);
    assert!((snap_threshold(30.0) - 9.0).abs() < 1e-5);
    assert!((snap_threshold(100.0) - 30.0).abs() < 1e-5);
    assert!((snap_threshold(250.0) - 75.0).abs() < 1e-5);
    assert_eq!(snap_threshold(-50.0), 6.0);
    assert_eq!(snap_threshold(f32::NAN), 6.0);
    assert_eq!(snap_threshold(f32::INFINITY), 6.0);
    assert!((snap_threshold_from_vel([30.0, 40.0, 0.0]) - 15.0).abs() < 1e-5);

    // Projective velocity blending
    let p0 = [0.0, 0.0, 0.0];
    let v0 = [10.0, 0.0, 0.0];
    let p1 = [2.0, 4.0, 0.0];
    let v1 = [20.0, 10.0, 0.0];
    let duration = 0.25;

    // At t = 0: matches (p0, v0) exactly (C0/C1 continuity, zero pop)
    let start = projective_velocity_blend(p0, v0, p1, v1, 0.0, duration);
    assert_eq!(start.pos, p0);
    assert_eq!(start.vel, v0);

    // At t = duration: arrives exactly at p1 + v1 * duration with velocity v1
    let end = projective_velocity_blend(p0, v0, p1, v1, duration, duration);
    assert!((end.pos[0] - (p1[0] + v1[0] * duration)).abs() < 1e-5);
    assert!((end.pos[1] - (p1[1] + v1[1] * duration)).abs() < 1e-5);
    assert!((end.vel[0] - v1[0]).abs() < 1e-5);
    assert!((end.vel[1] - v1[1]).abs() < 1e-5);

    // Past duration (t = 0.5): continues dead-reckoning cleanly on (p1, v1)
    let after = projective_velocity_blend(p0, v0, p1, v1, 0.5, duration);
    assert!((after.pos[0] - (p1[0] + v1[0] * 0.5)).abs() < 1e-5);
    assert!((after.pos[1] - (p1[1] + v1[1] * 0.5)).abs() < 1e-5);
    assert_eq!(after.vel, v1);

    // Midpoint (t = duration / 2): strictly between old and new projections
    let mid = projective_velocity_blend(p0, v0, p1, v1, duration * 0.5, duration);
    assert!((mid.vel[0] - 15.0).abs() < 1e-5);
    assert!((mid.vel[1] - 5.0).abs() < 1e-5);
    assert!(mid.pos[0] > 0.0 && mid.pos[0] < end.pos[0]);

    // Identity when old == new
    let ident = projective_velocity_blend(p1, v1, p1, v1, 0.1, duration);
    assert!((ident.pos[0] - (p1[0] + v1[0] * 0.1)).abs() < 1e-5);
    assert!((ident.pos[1] - (p1[1] + v1[1] * 0.1)).abs() < 1e-5);

    // Degenerate zero blend duration snaps immediately to new trajectory
    let snap = projective_velocity_blend(p0, v0, p1, v1, 0.1, 0.0);
    assert!((snap.pos[0] - (p1[0] + v1[0] * 0.1)).abs() < 1e-5);
    assert_eq!(snap.vel, v1);

    // With acceleration
    let acc = projective_velocity_blend_accel(p0, v0, p1, v1, [0.0, 0.0, -9.8], duration, duration);
    let expected_z = p1[2] + v1[2] * duration + 0.5 * (-9.8) * duration * duration;
    assert!((acc.pos[2] - expected_z).abs() < 1e-5);
    assert!((acc.vel[2] - (-9.8 * duration)).abs() < 1e-5);
}

#[test]
fn malformed_truncated_and_oversize_inputs_return_errors() {
    // Oversize packet (> 1200 bytes)
    let mut big = vec![0u8; MAX_PACKET_SIZE + 1];
    big[0..4].copy_from_slice(&MAGIC);
    big[4] = PROTO_VERSION;
    big[5] = PacketType::AckOnly as u8;
    assert_eq!(
        Packet::decode(&big).unwrap_err(),
        DecodeError::Oversize { len: MAX_PACKET_SIZE + 1, max: MAX_PACKET_SIZE }
    );

    // Truncated header
    let mut trunc_hdr = vec![0u8; HEADER_SIZE - 1];
    trunc_hdr[0..4].copy_from_slice(&MAGIC);
    trunc_hdr[4] = PROTO_VERSION;
    trunc_hdr[5] = PacketType::AckOnly as u8;
    assert_eq!(Packet::decode(&trunc_hdr).unwrap_err(), DecodeError::Truncated);

    // Unknown packet type
    let mut bad_type = vec![0u8; HEADER_SIZE];
    bad_type[0..4].copy_from_slice(&MAGIC);
    bad_type[4] = PROTO_VERSION;
    bad_type[5] = 250;
    assert_eq!(Packet::decode(&bad_type).unwrap_err(), DecodeError::UnknownPacketType(250));

    // Trailing garbage after valid packet
    let mut trailing = Packet::new(1, 0, 0, 0, Payload::AckOnly).encode().unwrap();
    trailing.push(0xFF);
    assert!(matches!(Packet::decode(&trailing), Err(DecodeError::Malformed(_))));

    // Truncation of every single byte prefix of a complex valid packet must error, never panic
    let sample_pkts = [
        Packet::new(
            1,
            0,
            0,
            0,
            Payload::Hello(Hello {
                nonce: 1,
                mp_version: "1.0.0".into(),
                player_name: "Bob".into(),
                caps: caps::ALL_V3,
            }),
        )
        .encode()
        .unwrap(),
        Packet::new(
            2,
            1,
            0,
            10,
            Payload::PlayerState(PlayerStateMsg { player_id: 1, state: sample_player(true) }),
        )
        .encode()
        .unwrap(),
        Packet::new(
            3,
            2,
            1,
            20,
            Payload::VehicleState(VehicleState {
                class: VehicleClass::Plane,
                controls: VehicleControls::Aircraft(AircraftControls::default()),
                radio: Some(sample_radio()),
                ..VehicleState::default()
            }),
        )
        .encode()
        .unwrap(),
        Packet::new(
            4,
            3,
            2,
            30,
            Payload::EntityState(EntityStateMsg {
                entries: vec![
                    EntityStateEntry {
                        net_id: 1,
                        state: CompactEntityState::Vehicle(sample_car_state()),
                    },
                    EntityStateEntry {
                        net_id: 2,
                        state: CompactEntityState::Ped(sample_ped_state()),
                    },
                ],
            }),
        )
        .encode()
        .unwrap(),
    ];

    for raw in &sample_pkts {
        for cut in 0..raw.len() {
            assert!(
                Packet::decode(&raw[..cut]).is_err(),
                "truncated prefix of len {cut}/{} unexpectedly decoded",
                raw.len()
            );
        }
    }

    // Non-finite float injected into PlayerState pos.x
    let mut nan_pkt = sample_pkts[1].clone();
    nan_pkt[HEADER_SIZE + 2..HEADER_SIZE + 6].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(matches!(Packet::decode(&nan_pkt), Err(DecodeError::Malformed(_))));

    // Out-of-bounds position injected into PlayerState pos.x
    let mut oob_pkt = sample_pkts[1].clone();
    oob_pkt[HEADER_SIZE + 2..HEADER_SIZE + 6].copy_from_slice(&(MAX_COORD * 2.0).to_le_bytes());
    assert!(matches!(Packet::decode(&oob_pkt), Err(DecodeError::Malformed(_))));

    // Invalid UTF-8 in Hello name
    let mut bad_utf8 = sample_pkts[0].clone();
    let len = bad_utf8.len();
    bad_utf8[len - 5] = 0xFF; // last char of player_name before caps u32
    assert!(matches!(Packet::decode(&bad_utf8), Err(DecodeError::Malformed(_))));

    // Controls flag forced on Boat in VehicleState must fail decode
    let mut boat_raw = Packet::new(
        1,
        0,
        0,
        0,
        Payload::VehicleState(VehicleState { class: VehicleClass::Boat, ..VehicleState::default() }),
    )
    .encode()
    .unwrap();
    // flags u16 sits at HEADER_SIZE + 4 + 2 + 8 + 1 + 12 + 16 + 12 + 12 = HEADER_SIZE + 67
    let flags_off = HEADER_SIZE + 67;
    let flags = u16::from_le_bytes([boat_raw[flags_off], boat_raw[flags_off + 1]]) | (1 << 14);
    boat_raw[flags_off..flags_off + 2].copy_from_slice(&flags.to_le_bytes());
    assert!(matches!(Packet::decode(&boat_raw), Err(DecodeError::Malformed(_))));
}

#[test]
fn randomized_bytes_never_panic() {
    // Deterministic XorShift64 PRNG (zero external dependencies)
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let mut buf = Vec::with_capacity(1400);
    for case in 0..10_000u32 {
        let len = match case % 5 {
            0 => (next_u64() % 32) as usize,
            1 => (next_u64() % 180) as usize,
            2 => (next_u64() % 1200) as usize,
            3 => 1200 + (next_u64() % 100) as usize,
            _ => HEADER_SIZE + (next_u64() % 256) as usize,
        };
        buf.clear();
        for _ in 0..len {
            buf.push((next_u64() & 0xFF) as u8);
        }
        // Bias 80% of inputs to carry a valid G2MP v3 header and valid packet type
        // so the fuzz test deeply exercises every payload parser!
        if case % 5 != 0 && buf.len() >= HEADER_SIZE {
            buf[0..4].copy_from_slice(&MAGIC);
            buf[4] = PROTO_VERSION;
            buf[5] = ((case % 19) + 1) as u8;
        }
        let _ = Packet::decode(&buf);
    }
}

#[test]
fn ped_looks_caps_clamping_and_unknown_future_events() {
    // 1. Over-cap PedLooksState is rejected on encode and decode, and clamped() enforces the cap.
    let over_cap = PedLooksState {
        version: 7,
        outfit_hash: 0x1234_5678,
        items: (0..=(MAX_PED_LOOKS_ITEMS as u32 + 5))
            .map(|i| PedLooksItem {
                item_hash: i, // includes 0 which clamped() drops
                var_hash: i * 2,
                category_hash: i * 3,
            })
            .collect(),
    };
    let pkt_over = Packet::new(
        1,
        0,
        0,
        0,
        Payload::ReliableEvents(ReliableEventsMsg {
            events: vec![ReliableEvent {
                event_seq: 0,
                sender_id: 2,
                payload: EventPayload::PedLooks(over_cap.clone()),
            }],
        }),
    );
    assert_eq!(
        pkt_over.encode().unwrap_err(),
        EncodeError::TooManyItems { count: over_cap.items.len(), max: MAX_PED_LOOKS_ITEMS }
    );

    let clamped = over_cap.clamped();
    assert_eq!(clamped.items.len(), MAX_PED_LOOKS_ITEMS);
    assert!(clamped.items.iter().all(|it| it.item_hash != 0));
    let raw_clamped = roundtrip(Payload::ReliableEvents(ReliableEventsMsg {
        events: vec![ReliableEvent {
            event_seq: 0,
            sender_id: 2,
            payload: EventPayload::PedLooks(clamped),
        }],
    }));
    assert!(raw_clamped.len() <= MAX_PACKET_SIZE);

    // Crafted datagram claiming MAX_PED_LOOKS_ITEMS + 1 items fails decode cleanly.
    let mut bad_count = raw_clamped.clone();
    // Offset: HEADER_SIZE(18) + n_events(1) + event_seq(2) + sender_id(2) + tag(1) + version(4) + outfit(4) = 32
    bad_count[HEADER_SIZE + 14] = (MAX_PED_LOOKS_ITEMS + 1) as u8;
    assert!(matches!(Packet::decode(&bad_count), Err(DecodeError::Malformed(_))));

    // 2. Capability bit PED_LOOKS is distinct from 1.0.1 bits (0..=5) and present in ALL_V3.
    let legacy_1_0_1_caps = caps::RELIABLE_EVENTS
        | caps::TRAFFIC_REGISTRY
        | caps::AIRCRAFT_SYNC
        | caps::VEHICLE_RADIO
        | caps::CHAT
        | caps::WORLD_SYNC;
    assert_eq!(legacy_1_0_1_caps & caps::PED_LOOKS, 0);
    assert_ne!(caps::ALL_V3 & caps::PED_LOOKS, 0);

    // 3. Unknown future reliable event tag (>= 15) decodes cleanly as EventPayload::Unknown
    //    when single or trailing, and round-trips through ReliableChannel without stalling.
    let unknown_ev = ReliableEvent {
        event_seq: 0,
        sender_id: 5,
        payload: EventPayload::Unknown { tag: 99, data: vec![0xDE, 0xAD, 0xBE, 0xEF] },
    };
    let raw_unk = roundtrip(Payload::ReliableEvents(ReliableEventsMsg {
        events: vec![unknown_ev.clone()],
    }));
    let decoded = Packet::decode(&raw_unk).expect("unknown event must decode");
    let Payload::ReliableEvents(msg) = decoded.payload else {
        panic!("expected ReliableEvents");
    };
    let mut rx = ReliableChannel::new();
    let delivered = rx.on_receive(&decoded.header, &msg.events, 100);
    assert_eq!(delivered, vec![unknown_ev]);

    // Known event followed by trailing unknown event in the same packet both decode cleanly.
    let pair = vec![
        ReliableEvent {
            event_seq: 1,
            sender_id: 5,
            payload: EventPayload::Chat { text: "hello".into() },
        },
        ReliableEvent {
            event_seq: 2,
            sender_id: 5,
            payload: EventPayload::Unknown { tag: 200, data: vec![1, 2, 3] },
        },
    ];
    let _ = roundtrip(Payload::ReliableEvents(ReliableEventsMsg { events: pair }));
}

#[test]
fn vehicle_looks_caps_clamping_and_wire_validation() {
    // 1. Over-cap VehicleLooksState is rejected on encode, and clamped() drops zeroes/dups,
    //    truncates to MAX_VEHICLE_LOOKS_PARTS, and clears PARTS_COMPLETE when truncated.
    let mut parts: Vec<VehicleLooksPart> = (0..=(MAX_VEHICLE_LOOKS_PARTS as u32 + 5))
        .map(|i| VehicleLooksPart { slot_hash: 0x1000 + i, item_hash: i })
        .collect();
    parts.push(VehicleLooksPart { slot_hash: 0x9999, item_hash: 1 }); // duplicate item_hash
    let over_cap = VehicleLooksState {
        net_id: 0x0002_0001,
        version: 4,
        model: 0xABCD_EF01_2345_6789,
        kit: 0x1111_2222,
        preset: 0x3333_4444,
        flags: vlook_flag::PARTS_COMPLETE,
        parts,
        extras_mask: None,
        dirt_level: Some(128),
    };
    let pkt_over = Packet::new(
        1,
        0,
        0,
        0,
        Payload::ReliableEvents(ReliableEventsMsg {
            events: vec![ReliableEvent {
                event_seq: 0,
                sender_id: 2,
                payload: EventPayload::VehicleLooks(over_cap.clone()),
            }],
        }),
    );
    assert_eq!(
        pkt_over.encode().unwrap_err(),
        EncodeError::TooManyItems { count: over_cap.parts.len(), max: MAX_VEHICLE_LOOKS_PARTS }
    );

    let clamped = over_cap.clamped();
    assert_eq!(clamped.parts.len(), MAX_VEHICLE_LOOKS_PARTS);
    assert!(!clamped.parts_complete(), "truncated clamped list must clear PARTS_COMPLETE");
    assert!(clamped.parts.iter().all(|p| p.item_hash != 0));
    let raw_clamped = roundtrip(Payload::ReliableEvents(ReliableEventsMsg {
        events: vec![ReliableEvent {
            event_seq: 0,
            sender_id: 2,
            payload: EventPayload::VehicleLooks(clamped.clone()),
        }],
    }));
    assert!(raw_clamped.len() <= MAX_PACKET_SIZE);

    // 2. Crafted datagram claiming MAX_VEHICLE_LOOKS_PARTS + 1 parts fails decode cleanly.
    // Offset: HEADER_SIZE(18) + n_events(1) + event_seq(2) + sender_id(2) + tag(1)
    //         + net_id(4) + version(4) + model(8) + kit(4) + preset(4) + flags(1) = HEADER_SIZE + 31
    let mut bad_count = raw_clamped.clone();
    bad_count[HEADER_SIZE + 31] = (MAX_VEHICLE_LOOKS_PARTS + 1) as u8;
    assert!(matches!(Packet::decode(&bad_count), Err(DecodeError::Malformed(_))));

    // 3. Unknown flag bits fail both encode and decode.
    let mut bad_flags_state = clamped.clone();
    bad_flags_state.flags = 0x80;
    let pkt_bad_flags = Packet::new(
        1,
        0,
        0,
        0,
        Payload::ReliableEvents(ReliableEventsMsg {
            events: vec![ReliableEvent {
                event_seq: 0,
                sender_id: 2,
                payload: EventPayload::VehicleLooks(bad_flags_state),
            }],
        }),
    );
    assert!(matches!(pkt_bad_flags.encode(), Err(EncodeError::InvalidValue(_))));

    let mut bad_wire_flags = raw_clamped.clone();
    bad_wire_flags[HEADER_SIZE + 30] |= 0x80;
    assert!(matches!(Packet::decode(&bad_wire_flags), Err(DecodeError::Malformed(_))));

    // 4. Optional extras_mask & dirt_level roundtrip in every combination.
    for (extras_mask, dirt_level) in [
        (None, None),
        (Some(0x0000_000F), None),
        (None, Some(42)),
        (Some(0x1234_5678), Some(255)),
    ] {
        let st = VehicleLooksState {
            net_id: 0x1_0001,
            version: 1,
            model: 0xDEAD_BEEF_CAFE_BABE,
            kit: 0xAAAA_0001,
            preset: 0xBBBB_0002,
            flags: vlook_flag::PARTS_COMPLETE,
            parts: vec![VehicleLooksPart { slot_hash: 0x805D_8F10, item_hash: 0xCCCC_0003 }],
            extras_mask,
            dirt_level,
        };
        let raw = roundtrip(Payload::ReliableEvents(ReliableEventsMsg {
            events: vec![ReliableEvent {
                event_seq: 0,
                sender_id: 1,
                payload: EventPayload::VehicleLooks(st.clone()),
            }],
        }));
        assert_eq!(raw.len(), HEADER_SIZE + 1 + 4 + 1 + st.payload_size());
    }

    // 5. Capability bit VEHICLE_LOOKS is distinct from 1.0.1 bits (0..=5) and PED_LOOKS (bit 6),
    //    and present in ALL_V3.
    let pre_veh_looks_caps = caps::RELIABLE_EVENTS
        | caps::TRAFFIC_REGISTRY
        | caps::AIRCRAFT_SYNC
        | caps::VEHICLE_RADIO
        | caps::CHAT
        | caps::WORLD_SYNC
        | caps::PED_LOOKS;
    assert_eq!(pre_veh_looks_caps & caps::VEHICLE_LOOKS, 0);
    assert_ne!(caps::ALL_V3 & caps::VEHICLE_LOOKS, 0);

    // 6. Unknown tag overlapping VEHICLE_LOOKS (tag 15) is rejected on encode.
    let overlap_unk = Packet::new(
        1,
        0,
        0,
        0,
        Payload::ReliableEvents(ReliableEventsMsg {
            events: vec![ReliableEvent {
                event_seq: 0,
                sender_id: 1,
                payload: EventPayload::Unknown { tag: 15, data: vec![1, 2] },
            }],
        }),
    );
    assert!(matches!(overlap_unk.encode(), Err(EncodeError::InvalidValue(_))));
}

fn deterministic_unit_quat(seed: u64) -> [f32; 4] {
    let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut next_f = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        ((x >> 40) as f32 / ((1u32 << 24) as f32)) * 2.0 - 1.0
    };
    normalize_quat([next_f(), next_f(), next_f(), next_f()])
}

fn sample_pose_bones(indices: impl IntoIterator<Item = u16>, seed_base: u64) -> Vec<BoneRotation> {
    indices
        .into_iter()
        .map(|idx| BoneRotation::new(idx, deterministic_unit_quat(seed_base + u64::from(idx) * 31)))
        .collect()
}

#[test]
fn player_pose_caps_roundtrip_and_precision_under_0_05_deg() {
    // 1. Capability bit PED_POSE = 1 << 8 is distinct from bits 0..=7 and included in ALL_V3.
    assert_eq!(caps::PED_POSE, 1 << 8);
    assert_eq!(PacketType::PlayerPose as u8, 19);
    assert_eq!(PacketType::from_u8(19), Some(PacketType::PlayerPose));
    let pre_pose_caps = caps::RELIABLE_EVENTS
        | caps::TRAFFIC_REGISTRY
        | caps::AIRCRAFT_SYNC
        | caps::VEHICLE_RADIO
        | caps::CHAT
        | caps::WORLD_SYNC
        | caps::PED_LOOKS
        | caps::VEHICLE_LOOKS;
    assert_eq!(pre_pose_caps & caps::PED_POSE, 0);
    assert_ne!(caps::ALL_V3 & caps::PED_POSE, 0);

    // 2. Same-model close-range keyframe with 160 part0 bones + optional clothing parts.
    let pose_full = PlayerPoseMsg {
        player_id: 3,
        pose_seq: 42,
        sender_timestamp_ms: 123_456,
        model_hash: 0xFBF1_DAE4_1545_B75D, // Jason
        bone_set_id: 0x4A53_0230,
        flags: pose_flag::KEYFRAME | pose_flag::HAS_ROOT_QUAT,
        root: RootPoseData {
            pelvis_bind_z_mm: 975,
            pelvis_delta_m: [0.012, -0.034, 0.315],
            root_quat: deterministic_unit_quat(777),
        },
        bones: sample_pose_bones(0..160u16, 1000),
        clothing_parts: vec![
            ClothingPartPose {
                part_hash: 0xAA11_BB22,
                bones: sample_pose_bones(0..8u16, 5000),
            },
            ClothingPartPose {
                part_hash: 0xCC33_DD44,
                bones: sample_pose_bones([0, 2, 5, 9], 6000),
            },
        ],
    };
    let raw = Packet::new(10, 9, 0xFF, 123_456, Payload::PlayerPose(pose_full.clone()))
        .encode()
        .expect("160-bone pose with clothing should fit <= 1200 B");
    assert_eq!(raw.len(), pose_full.wire_packet_size());
    assert!(raw.len() <= MAX_PACKET_SIZE, "len={} > {MAX_PACKET_SIZE}", raw.len());

    let decoded = Packet::decode(&raw).expect("decode 160-bone pose");
    let Payload::PlayerPose(got) = decoded.payload else {
        panic!("expected PlayerPose");
    };
    assert_eq!(got, pose_full.quantized());
    assert_eq!(got.player_id, 3);
    assert_eq!(got.pose_seq, 42);
    assert_eq!(got.sender_timestamp_ms, 123_456);
    assert_eq!(got.model_hash, 0xFBF1_DAE4_1545_B75D);
    assert_eq!(got.bone_set_id, 0x4A53_0230);
    assert_eq!(got.bones.len(), 160);
    assert_eq!(got.clothing_parts.len(), 2);

    // Verify precision < 0.05° on root, every part0 bone, and every clothing bone, and < 0.5 mm on pelvis delta.
    let root_err = quat_angle_deg(pose_full.root.root_quat, got.root.root_quat);
    assert!(root_err < 0.05, "root quat error {root_err}° >= 0.05°");
    for axis in 0..3 {
        let pos_err = (pose_full.root.pelvis_delta_m[axis] - got.root.pelvis_delta_m[axis]).abs();
        assert!(pos_err <= 0.0005, "pelvis delta axis {axis} error {pos_err} m > 0.5 mm");
    }
    let mut max_bone_err = 0.0f32;
    for (orig, dec) in pose_full.bones.iter().zip(&got.bones) {
        assert_eq!(orig.bone_idx, dec.bone_idx);
        let err = quat_angle_deg(orig.quat, dec.quat);
        max_bone_err = max_bone_err.max(err);
        assert!(err < 0.05, "bone {} error {err}° >= 0.05°", orig.bone_idx);
    }
    for (op, dp) in pose_full.clothing_parts.iter().zip(&got.clothing_parts) {
        assert_eq!(op.part_hash, dp.part_hash);
        for (orig, dec) in op.bones.iter().zip(&dp.bones) {
            assert_eq!(orig.bone_idx, dec.bone_idx);
            let err = quat_angle_deg(orig.quat, dec.quat);
            max_bone_err = max_bone_err.max(err);
            assert!(err < 0.05, "clothing bone {} error {err}° >= 0.05°", orig.bone_idx);
        }
    }
    assert!(max_bone_err < 0.01, "expected 48-bit smallest-three < 0.01°, got {max_bone_err}°");

    // 3. Stress-test 2,000 arbitrary + corner quaternions through wire roundtrip for < 0.05° bound.
    let corners: &[[f32; 4]] = &[
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0, -1.0],
        [1.0, 0.0, 0.0, 0.0],
        [0.0, -1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.5, 0.5, 0.5, 0.5],
        [-0.5, 0.5, -0.5, 0.5],
        [0.5, -0.5, 0.5, -0.5],
    ];
    let mut worst_deg = 0.0f32;
    for batch in 0..20u64 {
        let mut bones = Vec::with_capacity(100);
        for i in 0..100u16 {
            let q = if batch == 0 && (i as usize) < corners.len() {
                corners[i as usize]
            } else {
                deterministic_unit_quat(batch * 1000 + u64::from(i))
            };
            bones.push(BoneRotation::new(i * 3, q));
        }
        let msg = PlayerPoseMsg {
            pose_seq: batch as u16,
            bones: bones.clone(),
            ..PlayerPoseMsg::default()
        };
        let bytes = Packet::new(1, 0, 0, 0, Payload::PlayerPose(msg)).encode().unwrap();
        let Payload::PlayerPose(dec) = Packet::decode(&bytes).unwrap().payload else {
            panic!("expected PlayerPose");
        };
        for (orig, got_b) in bones.iter().zip(&dec.bones) {
            let err = quat_angle_deg(orig.quat, got_b.quat);
            worst_deg = worst_deg.max(err);
            assert!(err < 0.05, "quat error {err}° >= 0.05°");
        }
    }
    assert!(worst_deg < 0.01, "48-bit worst-case error was {worst_deg}°");

    // 4. Sparse delta with widely spaced Lucia part0 indices (uses compact IndexList encoding),
    //    cross-model 51-bone palette fallback, and empty bone delta all roundtrip cleanly.
    let sparse_delta = PlayerPoseMsg {
        player_id: 4,
        pose_seq: 43,
        sender_timestamp_ms: 123_489,
        model_hash: 0x6B13_B6B4_3F95_9856, // Lucia
        bone_set_id: 0x4C55_0254,
        flags: pose_flag::DELTA | pose_flag::SEATED,
        root: RootPoseData::default(),
        bones: sample_pose_bones([1, 14, 72, 210, 440, 595], 9000),
        clothing_parts: Vec::new(),
    };
    let raw_sparse = roundtrip(Payload::PlayerPose(sparse_delta.quantized()));
    assert_eq!(raw_sparse.len(), sparse_delta.wire_packet_size());
    assert!(raw_sparse.len() < 120, "6-bone sparse delta should be tiny, got {} B", raw_sparse.len());

    let cross_model = PlayerPoseMsg {
        player_id: 5,
        pose_seq: 1,
        sender_timestamp_ms: 500,
        model_hash: 0x1EB9_238F_686A_8FFC,
        bone_set_id: POSE_BONE_SET_PALETTE_V1,
        flags: pose_flag::KEYFRAME | pose_flag::CROSS_MODEL_PALETTE | pose_flag::RAGDOLL,
        root: RootPoseData::default(),
        bones: sample_pose_bones(0..51u16, 4000),
        clothing_parts: Vec::new(),
    };
    let raw_cross = roundtrip(Payload::PlayerPose(cross_model.quantized()));
    assert_eq!(raw_cross.len(), cross_model.wire_packet_size());

    let empty_delta = PlayerPoseMsg {
        pose_seq: 44,
        flags: pose_flag::DELTA,
        bones: Vec::new(),
        ..PlayerPoseMsg::default()
    };
    let raw_empty = roundtrip(Payload::PlayerPose(empty_delta.quantized()));
    assert_eq!(raw_empty.len(), HEADER_SIZE + PLAYER_POSE_FIXED_SIZE + 2);
}

#[test]
fn player_pose_budget_150_plus_bones_keyframes_deltas_and_clothing_trim() {
    // 1. 186 bones (hard ceiling) in canonical 0..186 ordering fits inside 1200 B.
    let max_pose = PlayerPoseMsg {
        flags: pose_flag::KEYFRAME,
        bones: sample_pose_bones(0..MAX_BONES_PER_PACKET as u16, 100),
        ..PlayerPoseMsg::default()
    };
    let raw_max = Packet::new(1, 0, 0, 0, Payload::PlayerPose(max_pose.clone()))
        .encode()
        .expect("MAX_BONES_PER_PACKET (186) must fit in 1200 B");
    assert!(raw_max.len() <= MAX_PACKET_SIZE);
    assert_eq!(raw_max.len(), max_pose.wire_packet_size());
    assert!(max_pose.bones.len() >= 150);

    // 2. 160 bones spread across raw Lucia part0 indices (0..596) also fit inside 1200 B.
    let lucia_160 = PlayerPoseMsg {
        model_hash: 0x6B13_B6B4_3F95_9856,
        bone_set_id: 0x596,
        flags: pose_flag::KEYFRAME,
        bones: sample_pose_bones((0..160u16).map(|i| i * 3 + (i % 2)), 200),
        ..PlayerPoseMsg::default()
    };
    let raw_lucia = Packet::new(2, 0, 0, 0, Payload::PlayerPose(lucia_160.clone()))
        .encode()
        .expect("160 bones across raw Lucia 0..596 indices must fit in 1200 B");
    assert!(raw_lucia.len() <= MAX_PACKET_SIZE);

    // 3. Optional clothing parts trim cleanly to budget without dropping part0 bones.
    let mut with_heavy_clothing = PlayerPoseMsg {
        flags: pose_flag::KEYFRAME,
        bones: sample_pose_bones(0..155u16, 300),
        clothing_parts: vec![
            ClothingPartPose { part_hash: 0x1111, bones: sample_pose_bones(0..20u16, 400) },
            ClothingPartPose { part_hash: 0x2222, bones: sample_pose_bones(0..20u16, 500) },
        ],
        ..PlayerPoseMsg::default()
    };
    assert!(with_heavy_clothing.wire_packet_size() > MAX_PACKET_SIZE);
    assert!(matches!(
        Packet::new(3, 0, 0, 0, Payload::PlayerPose(with_heavy_clothing.clone())).encode(),
        Err(EncodeError::Oversize { .. })
    ));
    let kept_clothing_bones = with_heavy_clothing.trim_clothing_to_budget(MAX_PACKET_SIZE);
    assert!(kept_clothing_bones > 0, "155 part0 bones should leave room for some clothing bones");
    assert_eq!(with_heavy_clothing.bones.len(), 155, "part0 bones must never be dropped");
    assert!(with_heavy_clothing.wire_packet_size() <= MAX_PACKET_SIZE);
    let raw_trimmed = Packet::new(3, 0, 0, 0, Payload::PlayerPose(with_heavy_clothing))
        .encode()
        .expect("trimmed pose must encode within 1200 B");
    assert!(raw_trimmed.len() <= MAX_PACKET_SIZE);

    // When part0 already consumes almost the whole datagram (186 bones = 1196 B), clothing is
    // dropped completely (receiver uses rigid-follow).
    let mut full_body_plus_cloth = max_pose.clone();
    full_body_plus_cloth.clothing_parts.push(ClothingPartPose {
        part_hash: 0x3333,
        bones: sample_pose_bones(0..5u16, 600),
    });
    assert_eq!(full_body_plus_cloth.trim_clothing_to_budget(MAX_PACKET_SIZE), 0);
    assert!(!full_body_plus_cloth.has_clothing());

    // 4. Periodic keyframe + stateless sparse delta flow (30 Hz close-range bandwidth check).
    let kf_bones = sample_pose_bones(0..160u16, 700);
    let mut receiver_state = Vec::new();
    let mut total_bytes_1s = 0usize;
    let mut prev_sent = kf_bones.clone();

    for frame in 0..30u16 {
        let mut cur = kf_bones.clone();
        // Simulate ~55 active bones moving each frame while ~105 minor bones stay steady.
        for b in cur.iter_mut().take(55) {
            let angle = f32::from(frame) * 0.08 + f32::from(b.bone_idx) * 0.01;
            let half = angle * 0.5;
            b.quat = normalize_quat([half.sin(), 0.0, 0.0, half.cos()]);
        }
        let is_kf = frame % POSE_KEYFRAME_INTERVAL == 0;
        let msg = if is_kf {
            PlayerPoseMsg {
                pose_seq: frame,
                sender_timestamp_ms: u32::from(frame) * 33,
                flags: pose_flag::KEYFRAME,
                bones: cur.clone(),
                ..PlayerPoseMsg::default()
            }
        } else {
            let delta = PlayerPoseMsg::build_delta_bones(
                &prev_sent,
                &cur,
                DEFAULT_BONE_DELTA_THRESHOLD_DEG,
            );
            PlayerPoseMsg {
                pose_seq: frame,
                sender_timestamp_ms: u32::from(frame) * 33,
                flags: pose_flag::DELTA,
                bones: delta,
                ..PlayerPoseMsg::default()
            }
        };
        prev_sent = cur.clone();
        let raw = Packet::new(frame, 0, 0, u32::from(frame) * 33, Payload::PlayerPose(msg))
            .encode()
            .unwrap();
        assert!(raw.len() <= MAX_PACKET_SIZE);
        total_bytes_1s += raw.len();

        // Simulate dropping frame 5 to verify stateless self-healing on frame 6.
        if frame != 5 {
            let Payload::PlayerPose(dec) = Packet::decode(&raw).unwrap().payload else {
                panic!("expected PlayerPose");
            };
            dec.apply_onto_bones(&mut receiver_state);
        }
    }
    assert_eq!(receiver_state.len(), 160);
    // 1 second of 160-bone 30 Hz close-range stream stays well below the 31 kB/s reference mod budget.
    assert!(
        total_bytes_1s <= 20_000,
        "30 Hz 160-bone keyframe+delta stream took {total_bytes_1s} B/s (expected <= 20 kB/s)"
    );
}

#[test]
fn player_pose_malformed_and_fuzz_inputs_never_panic() {
    // 1. Validation failures on encode.
    let bad_flags = PlayerPoseMsg { flags: 0x40, ..PlayerPoseMsg::default() };
    assert!(matches!(
        Packet::new(1, 0, 0, 0, Payload::PlayerPose(bad_flags)).encode(),
        Err(EncodeError::InvalidValue(_))
    ));

    let conflicting = PlayerPoseMsg {
        flags: pose_flag::KEYFRAME | pose_flag::DELTA,
        ..PlayerPoseMsg::default()
    };
    assert!(matches!(
        Packet::new(1, 0, 0, 0, Payload::PlayerPose(conflicting)).encode(),
        Err(EncodeError::InvalidValue(_))
    ));

    let unsorted = PlayerPoseMsg {
        bones: vec![
            BoneRotation::new(5, [0.0, 0.0, 0.0, 1.0]),
            BoneRotation::new(3, [0.0, 0.0, 0.0, 1.0]),
        ],
        ..PlayerPoseMsg::default()
    };
    assert!(matches!(
        Packet::new(1, 0, 0, 0, Payload::PlayerPose(unsorted)).encode(),
        Err(EncodeError::InvalidValue(_))
    ));

    let dup_bone = PlayerPoseMsg {
        bones: vec![
            BoneRotation::new(5, [0.0, 0.0, 0.0, 1.0]),
            BoneRotation::new(5, [0.0, 0.0, 0.0, 1.0]),
        ],
        ..PlayerPoseMsg::default()
    };
    assert!(matches!(
        Packet::new(1, 0, 0, 0, Payload::PlayerPose(dup_bone)).encode(),
        Err(EncodeError::InvalidValue(_))
    ));

    let oob_bone = PlayerPoseMsg {
        bones: vec![BoneRotation::new(MAX_POSE_BONE_INDEX, [0.0, 0.0, 0.0, 1.0])],
        ..PlayerPoseMsg::default()
    };
    assert!(matches!(
        Packet::new(1, 0, 0, 0, Payload::PlayerPose(oob_bone)).encode(),
        Err(EncodeError::InvalidValue(_))
    ));

    let too_many_bones = PlayerPoseMsg {
        bones: sample_pose_bones(0..=(MAX_BONES_PER_PACKET as u16), 1),
        ..PlayerPoseMsg::default()
    };
    assert!(matches!(
        Packet::new(1, 0, 0, 0, Payload::PlayerPose(too_many_bones)).encode(),
        Err(EncodeError::TooManyItems { .. })
    ));

    let nan_pelvis = PlayerPoseMsg {
        root: RootPoseData { pelvis_delta_m: [f32::NAN, 0.0, 0.0], ..RootPoseData::default() },
        ..PlayerPoseMsg::default()
    };
    assert!(matches!(
        Packet::new(1, 0, 0, 0, Payload::PlayerPose(nan_pelvis)).encode(),
        Err(EncodeError::NonFiniteFloat)
    ));

    let empty_cloth = PlayerPoseMsg {
        clothing_parts: vec![ClothingPartPose { part_hash: 1, bones: Vec::new() }],
        ..PlayerPoseMsg::default()
    };
    assert!(matches!(
        Packet::new(1, 0, 0, 0, Payload::PlayerPose(empty_cloth)).encode(),
        Err(EncodeError::InvalidValue(_))
    ));

    // 2. Truncation at every prefix byte fails cleanly for both Bitmask and IndexList + clothing.
    let bitmask_raw = Packet::new(
        1,
        0,
        0,
        0,
        Payload::PlayerPose(PlayerPoseMsg {
            flags: pose_flag::KEYFRAME,
            bones: sample_pose_bones(0..40u16, 11),
            clothing_parts: vec![ClothingPartPose {
                part_hash: 0xDEAD,
                bones: sample_pose_bones(0..4u16, 22),
            }],
            ..PlayerPoseMsg::default()
        }),
    )
    .encode()
    .unwrap();
    let idxlist_raw = Packet::new(
        2,
        0,
        0,
        0,
        Payload::PlayerPose(PlayerPoseMsg {
            flags: pose_flag::DELTA,
            bones: sample_pose_bones([2, 100, 300, 550], 33),
            ..PlayerPoseMsg::default()
        }),
    )
    .encode()
    .unwrap();

    for raw in [&bitmask_raw, &idxlist_raw] {
        for cut in 0..raw.len() {
            assert!(Packet::decode(&raw[..cut]).is_err(), "truncated pose len {cut} decoded");
        }
        let mut trailing = raw.clone();
        trailing.push(0x00);
        assert!(matches!(Packet::decode(&trailing), Err(DecodeError::Malformed(_))));
    }

    // 3. Targeted wire corruptions: unknown flags, KEYFRAME|DELTA, unknown encoding, bad bitmask bounds.
    let mut bad_wire_flags = idxlist_raw.clone();
    bad_wire_flags[HEADER_SIZE + 20] |= 0x40;
    assert!(matches!(Packet::decode(&bad_wire_flags), Err(DecodeError::Malformed(_))));

    let mut both_kf_delta = idxlist_raw.clone();
    both_kf_delta[HEADER_SIZE + 20] = pose_flag::KEYFRAME | pose_flag::DELTA;
    assert!(matches!(Packet::decode(&both_kf_delta), Err(DecodeError::Malformed(_))));

    let mut bad_enc = idxlist_raw.clone();
    bad_enc[HEADER_SIZE + PLAYER_POSE_FIXED_SIZE] = 7;
    assert!(matches!(Packet::decode(&bad_enc), Err(DecodeError::Malformed(_))));

    let mut bad_mask_len = bitmask_raw.clone();
    bad_mask_len[HEADER_SIZE + PLAYER_POSE_FIXED_SIZE + 1] = 120; // base_byte
    bad_mask_len[HEADER_SIZE + PLAYER_POSE_FIXED_SIZE + 2] = 16; // 120 + 16 = 136 > 128
    assert!(matches!(Packet::decode(&bad_mask_len), Err(DecodeError::Malformed(_))));

    // 4. Targeted fuzzing of 5,000 random PacketType::PlayerPose datagrams never panics.
    let mut state: u64 = 0xD1B5_4A32_D192_ED03;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut buf = Vec::with_capacity(1300);
    for case in 0..5_000u32 {
        let len = HEADER_SIZE + (next_u64() % 1200) as usize;
        buf.clear();
        for _ in 0..len {
            buf.push((next_u64() & 0xFF) as u8);
        }
        buf[0..4].copy_from_slice(&MAGIC);
        buf[4] = PROTO_VERSION;
        buf[5] = PacketType::PlayerPose as u8;
        if case % 2 == 0 && buf.len() > HEADER_SIZE + PLAYER_POSE_FIXED_SIZE {
            // Bias flags & encoding byte to valid values so parser reaches deep loops.
            buf[HEADER_SIZE + 20] = if case % 4 == 0 {
                pose_flag::KEYFRAME | pose_flag::HAS_CLOTHING
            } else {
                pose_flag::DELTA
            };
            buf[HEADER_SIZE + PLAYER_POSE_FIXED_SIZE] = (case % 2) as u8;
        }
        let _ = Packet::decode(&buf);
    }
}

#[test]
fn admin_commands_roundtrip_validate_and_use_a_new_cap_bit() {
    let cmds = vec![
        AdminCommand::Kick {
            player_id: 3,
            reason: "You were kicked by Tide.".into(),
        },
        AdminCommand::Kick {
            player_id: 4,
            reason: String::new(),
        },
        AdminCommand::Op { player_id: 2 },
        AdminCommand::Deop { player_id: 2 },
        AdminCommand::TeleportPlayerToPlayer {
            player_id: 2,
            target_id: 5,
        },
        AdminCommand::TeleportAllToPlayer { target_id: 1 },
        AdminCommand::TeleportAllToPos {
            pos: [1234.5, -987.25, 31.0],
        },
        AdminCommand::SetTime {
            hour: 19,
            minute: 30,
        },
        AdminCommand::SetWeather { weather: 44 },
        AdminCommand::SetWeather { weather: -1 },
    ];
    let events: Vec<ReliableEvent> = cmds
        .iter()
        .enumerate()
        .map(|(i, c)| ReliableEvent {
            event_seq: i as u16,
            sender_id: 0,
            payload: EventPayload::Admin(c.clone()),
        })
        .collect();
    for ev in &events {
        let raw = roundtrip(Payload::ReliableEvents(ReliableEventsMsg {
            events: vec![ev.clone()],
        }));
        // header + count(1) + [seq(2) + sender(2) + payload]
        assert_eq!(raw.len(), HEADER_SIZE + 1 + 4 + ev.payload.wire_size());
    }
    // All commands batched in one packet decode in order.
    let _ = roundtrip(Payload::ReliableEvents(ReliableEventsMsg { events }));

    // Out-of-range values are refused on encode.
    for bad in [
        AdminCommand::SetTime {
            hour: 24,
            minute: 0,
        },
        AdminCommand::SetTime {
            hour: 3,
            minute: 60,
        },
        AdminCommand::SetWeather { weather: -2 },
        AdminCommand::TeleportAllToPos {
            pos: [f32::NAN, 0.0, 0.0],
        },
        AdminCommand::Kick {
            player_id: 1,
            reason: "x".repeat(MAX_KICK_REASON_BYTES + 1),
        },
    ] {
        let pkt = Packet::new(
            1,
            0,
            0,
            0,
            Payload::ReliableEvents(ReliableEventsMsg {
                events: vec![ReliableEvent {
                    event_seq: 0,
                    sender_id: 1,
                    payload: EventPayload::Admin(bad.clone()),
                }],
            }),
        );
        assert!(pkt.encode().is_err(), "{bad:?} must not encode");
    }

    // Unknown tags may no longer overlap the ADMIN tag (16).
    let overlap = Packet::new(
        1,
        0,
        0,
        0,
        Payload::ReliableEvents(ReliableEventsMsg {
            events: vec![ReliableEvent {
                event_seq: 0,
                sender_id: 1,
                payload: EventPayload::Unknown {
                    tag: 16,
                    data: vec![1],
                },
            }],
        }),
    );
    assert!(matches!(
        overlap.encode(),
        Err(EncodeError::InvalidValue(_))
    ));

    // CHAT_COMMANDS is a new bit, separate from every earlier capability, and part of ALL_V3.
    let before = caps::ALL_V3 & !caps::CHAT_COMMANDS;
    assert_eq!(before & caps::CHAT_COMMANDS, 0);
    assert_eq!(caps::CHAT_COMMANDS, 1 << 9);
    assert_ne!(caps::ALL_V3 & caps::CHAT_COMMANDS, 0);
}
