// SPDX-License-Identifier: GPL-3.0-or-later
//! Vehicle & aircraft sync module (`VehiclesModule`, profiler section `sync_vehicles`).
//!
//! Connects the game-access vehicle layer (`gottwoapples_game::vehicle`) with the multiplayer
//! session layer (`mp/src/sync`, `mp/src/net`):
//! - Assigns stable local net IDs `(local_player_id << 16) | counter` when driving a non-copy
//!   vehicle and transmits `VehicleState` at 30 Hz (real engine velocities, class-gated controls,
//!   and car radio) using the session clock; stops when leaving the driver seat.
//! - Tracks passenger occupancy in remote copies via `world.local_vehicle` and
//!   `world.local_vehicle_entity` without fighting the local player's seat.
//! - Supports last-driver-wins vehicle takeover on remote copies once the previous owner is no
//!   longer driving, preserving the vehicle's `net_id` across all peers.
//! - Buffers inbound `VehicleState` per `net_id` ordered by `(seq, timestamp_ms)`, dropping old
//!   and self-owned packets.
//! - Spawns at most one copy per `net_id` using `SpawnPurpose::Player` (async
//!   `submit_vehicle_create` with guaranteed `spawn_cheat_vehicle` fallback per S4 Part A Rank 1),
//!   registers copies in `world.vehicle_copies` (`entity = 0` while pending), logs full
//!   diagnostics on every spawn refusal, respawns copies that vanish or are destroyed locally,
//!   and releases copies cleanly without leaking `POPTYPE_MISSION = 7` vehicles on owner leave,
//!   10 s timeout, or session end.
//! - Drives copies smoothly at any speed (200+ km/h) and in 3D flight (planes, helicopters, and
//!   747 airliner `0x719e595bd68e4625`) via `apply_vehicle` within `FrameBudget`.
//! - Ports v2 car radio sync (`vehicles/radio.rs`) so passengers and nearby players hear the
//!   driver's station and track in sync.

pub mod local_spawn;
pub mod radio;

use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use gottwoapples_game::entity::{
    GameThread, ScriptHandle, get_script_handle, read_position_in_slab, read_position_veh,
};
use gottwoapples_game::mem::{PoolSlab, USER_MIN_ADDR, veh_read};
use gottwoapples_game::pools::WorldPools;
use gottwoapples_game::rva::RvaTable;
use gottwoapples_game::vehicle::{
    AircraftControls as GameAircraftControls, ApplyVehicleOptions, DestroyVerdict,
    DriverInputs as GameDriverInputs, Edge, LandingGearState as GameLandingGearState,
    MAX_VEHICLE_LOOKS_PARTS, MotionCommand, RVA_CLEAR_PED_TASKS, ReadVehicleOptions,
    ReleaseOptions, RemoteVehicleTarget, SeatCountSource, SirenApply, SpawnCompletion,
    SpawnDiagnostics, SpawnPath, SpawnPurpose, SpawnResult, StatusApplyReport,
    VehicleClass as GameVehicleClass, VehicleControls as GameVehicleControls, VehicleCopyState,
    VehicleLightsRaw, VehicleLooks, VehicleLooksApplyOutcome, VehicleRadio as GameVehicleRadio,
    VehicleSnapshot, VehicleSpawner, WireVehicleState, apply_vehicle, apply_vehicle_looks_detailed,
    classify, clear_vehicle_exclusive_drivers, read_car_parts_with_handle, read_vehicle,
    read_vehicle_exclusive_driver_raw, read_vehicle_looks, read_vehicle_seats,
    release_vehicle_copy, set_vehicle_exclusive_driver, spawn_vehicle_copy, vdoor,
    warp_ped_into_passenger_seat_raw, write_neutral_car_inputs,
};
use gottwoapples_mp_proto::{
    AircraftControls, DEFAULT_VEHICLE_TICK_HZ, DriverInputs, EventPayload, LandingGearState,
    MAX_VEHICLE_LOOKS_PARTS as PROTO_MAX_VEHICLE_LOOKS_PARTS, VehicleClass, VehicleControls,
    VehicleLooksPart, VehicleLooksState, VehicleRadio, VehicleState, caps, seq_older, vflag,
    vlook_flag,
};

use crate::logger::LogHandle;
use crate::net::{InboundMsg, OutboundSender};
use crate::session::{RosterChange, RosterPlayer};
use crate::sync::vehicles::radio::{
    RadioApply, RadioController, RadioCopyEntry, RadioSendTracker,
};
use crate::sync::world::{self, VehicleCopy};
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Large airliner model hash (747 Bottcher jet from S4 Part A) — receives the exact same
/// aircraft treatment as every other plane/helicopter.
pub const MODEL_BOTTCHER_747: u64 = 0x719E_595B_D68E_4625;

/// Inactivity timeout before releasing a remote vehicle copy whose owner stopped sending.
pub const REMOTE_VEHICLE_TIMEOUT: Duration = Duration::from_secs(10);

/// Grace silence from the previous owner before taking over seat 0 of their remote copy
/// (if no `PlayerState` already confirmed they exited the driver seat).
pub const TAKEOVER_OWNER_SILENCE: Duration = Duration::from_millis(350);

/// Short retry delay after an unexpected spawn failure so player vehicles never stay invisible.
pub const RESPAWN_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Maximum number of recent ordered states kept per remote `net_id`.
pub const STATE_BUFFER_CAP: usize = 8;

/// Interval between periodic `sync_vehicles` diagnostic counter log summaries.
const DIAG_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// Interval between P1 local destruction health checks per live remote copy (2 Hz).
const COPY_DESTROY_CHECK_INTERVAL: Duration = Duration::from_millis(500);

/// Duration a spawned copy must survive to reset vanish backoff.
const COPY_STABLE_DURATION: Duration = Duration::from_secs(10);

/// Maximum cached local entity -> net_id bindings remembered across brief exit/re-entry.
const MAX_LOCAL_ENTITY_CACHE: usize = 32;

/// Minimum interval between repeated lights/doors diagnostic log lines for the same car
/// (at most 1 line per second per car; the very first lights/doors event is always logged).
const STATUS_LOG_COOLDOWN: Duration = Duration::from_secs(1);

/// Hold duration suppressing brief `mask20 == 0` wipes while the local car remains in `AUTO`
/// (`mode == 0`) at night without affecting instant manual toggle (`mode == 1 / 2`) latency.
const AUTO_LIGHTS_DROP_HOLD: Duration = Duration::from_millis(600);

/// How often the local player's last-driven parked vehicle is polled during post-exit grace
/// so door-shut and lights-off transitions are spotted promptly (~10 Hz).
pub const POST_EXIT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Low-rate transmit cadence during post-exit grace (~4 Hz; door/lights changes send immediately).
pub const POST_EXIT_SEND_INTERVAL: Duration = Duration::from_millis(250);

/// How long all standard doors (`0..=5`) must remain shut and lights/engine steady before
/// post-exit grace finishes.
pub const POST_EXIT_CLOSED_STEADY: Duration = Duration::from_secs(2);

/// Hard upper bound for post-exit grace (prevents indefinite sending if a door stays open/broken).
pub const POST_EXIT_MAX_DURATION: Duration = Duration::from_secs(15);

/// Status flags tracked for post-exit settle detection (lights, high beams, engine, indicators, siren).
const POST_EXIT_STATUS_MASK: u16 = vflag::ENGINE_ON
    | vflag::LIGHTS
    | vflag::HIGH_BEAMS
    | vflag::INDICATOR_LEFT
    | vflag::INDICATOR_RIGHT
    | vflag::SIREN;

/// Verified 1.0.2.1 story protagonist 64-bit model hashes (`config/rvas.json:100-101`).
pub const DEFAULT_PROTAG_MODEL_HASH_0: u64 = 0x6B13_B6B4_3F95_9856; // Lucia
pub const DEFAULT_PROTAG_MODEL_HASH_1: u64 = 0xFBF1_DAE4_1545_B75D; // Jason

/// Minimum gap between two Enter (F / Y) presses before counting as an intentional double-press
/// (filters single-press controller/HID poll bounces so story-to-story native entry isn't hijacked).
pub const PASSENGER_DOUBLE_PRESS_MIN_GAP: Duration = Duration::from_millis(200);
/// Maximum window for a second Enter (F / Y) press to trigger scripted passenger entry even when
/// both local player and driver copy are story models.
pub const PASSENGER_DOUBLE_PRESS_WINDOW: Duration = Duration::from_millis(1_500);
/// Maximum ticks to retry a scripted passenger seat warp if readback doesn't confirm immediately.
const PASSENGER_WARP_RETRY_TICKS: u8 = 4;
/// Minimum cooldown between seat-0 rescue warps if a passenger accidentally lands in seat 0
/// of an actively-driven remote copy.
const PASSENGER_SEAT0_RESCUE_COOLDOWN: Duration = Duration::from_millis(250);
/// Bounded cache size for remembered remote copy entity pointers (`entity -> net_id`).
const MAX_KNOWN_REMOTE_COPIES: usize = 128;
/// Road/boat/bike proximity radius (m) for scripted passenger entry on Enter (F / Y).
pub const PASSENGER_ENTRY_RADIUS_GROUND_M: f32 = 5.5;
/// Aircraft proximity radius (m) for scripted passenger entry on Enter (F / Y) (covers 747 airliner).
pub const PASSENGER_ENTRY_RADIUS_AIRCRAFT_M: f32 = 12.0;
/// Tight overlap radius (m) within which a vehicle of the exact same model as an actively-driven
/// live remote copy is treated as that remote copy rather than claimed as a new local vehicle.
pub const REMOTE_COPY_OVERLAP_RADIUS_M: f32 = 2.0;

/// How often the local driven vehicle's mod component is polled for variant/mod changes (~500 ms).
pub const VEHICLE_LOOKS_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Stability window before transmitting a detected mid-drive mod/paint/livery change (~400 ms).
pub const VEHICLE_LOOKS_DEBOUNCE: Duration = Duration::from_millis(400);
/// Coalescing delay before re-sending the active vehicle's latest look to a newcomer (same version).
pub const VEHICLE_LOOKS_NEWCOMER_RESEND_COALESCE: Duration = Duration::from_millis(250);
/// Retry delay while waiting for a freshly spawned copy's model, draw handler, and mod component.
pub const VEHICLE_LOOKS_NOT_READY_RETRY: Duration = Duration::from_millis(250);
/// Maximum not-ready polls before giving up on a copy that never streams a mod component (~10 s).
pub const VEHICLE_LOOKS_MAX_NOT_READY_TRIES: u8 = 40;
/// Retry interval between apply passes when parts need streaming after spawn/preset apply.
pub const VEHICLE_LOOKS_RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// Maximum apply passes per looks version on a live copy before logging remaining failures once.
pub const VEHICLE_LOOKS_MAX_APPLY_TRIES: u8 = 5;
/// Bounded cache size for `VehicleLooks` events received before a vehicle's first `VehicleState`.
const MAX_PENDING_VEHICLE_LOOKS: usize = 64;

// ---------------------------------------------------------------------------
// Diagnostics counters
// ---------------------------------------------------------------------------

/// Cumulative telemetry counters for `sync_vehicles`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VehicleSyncCounters {
    /// Accepted inbound remote `VehicleState` packets.
    pub states_in: u64,
    /// Dropped inbound `VehicleState` packets (out-of-order, duplicate, self-owned, invalid).
    pub states_in_dropped: u64,
    /// Outbound local `VehicleState` packets queued for transmission.
    pub states_out: u64,
    /// Hard position/orientation snaps applied by `apply_vehicle`.
    pub snaps: u64,
    /// Remote vehicle copies successfully materialized (async + fallback).
    pub spawns: u64,
    /// Remote vehicle copies materialized via `spawn_cheat_vehicle` fallback.
    pub fallback_spawns: u64,
    /// Spawn refusals / async rejections / failures logged with diagnostics.
    pub refusals: u64,
    /// Remote vehicle copies cleanly released (owner leave, timeout, session end, destruction).
    pub releases: u64,
    /// Respawn requests scheduled after copy vanish or local destruction.
    pub respawns: u64,
    /// Ownership takeovers (local or remote last-driver-wins).
    pub takeovers: u64,
    /// Outbound packets that carried a `VehicleRadio` sub-record.
    pub radio_sent: u64,
    /// Radio emitter/track actions applied to remote copies.
    pub radio_applied: u64,
    /// Outbound reliable `VehicleLooks` variant/mod snapshots sent.
    pub looks_sent: u64,
    /// Accepted inbound remote `VehicleLooks` snapshots.
    pub looks_in: u64,
    /// Remote vehicle copies whose variant/mod look converged successfully.
    pub looks_applied: u64,
    /// Remote vehicle copies whose variant/mod look failed or was skipped.
    pub looks_failed: u64,
}

// ---------------------------------------------------------------------------
// Net ID allocation & wrapping timestamp helpers
// ---------------------------------------------------------------------------

/// Allocates the next stable local vehicle net ID: `(local_player_id << 16) | counter`.
/// Counter wraps strictly within `1..=65535` so the low 16 bits are never `0`.
#[inline]
pub fn alloc_local_net_id(local_player_id: u16, counter: &mut u16) -> u32 {
    let c = if *counter == 0 { 1 } else { *counter };
    *counter = c.wrapping_add(1).max(1);
    (u32::from(local_player_id) << 16) | u32::from(c)
}

/// Returns `true` if wrapping 32-bit timestamp `a` is strictly newer than `b`.
#[inline]
pub fn ts_newer(a: u32, b: u32) -> bool {
    let diff = a.wrapping_sub(b);
    diff != 0 && diff < 0x8000_0000
}

/// Returns `true` if wrapping 32-bit timestamp `a` is strictly older than `b`.
#[inline]
pub fn ts_older(a: u32, b: u32) -> bool {
    ts_newer(b, a)
}

// ---------------------------------------------------------------------------
// 1:1 conversions between `gottwoapples_game::vehicle` and `gottwoapples_mp_proto`
// ---------------------------------------------------------------------------

#[inline]
pub const fn game_class_to_proto(c: GameVehicleClass) -> VehicleClass {
    match c {
        GameVehicleClass::Road => VehicleClass::Wheeled,
        GameVehicleClass::Bike => VehicleClass::Bike,
        GameVehicleClass::Boat => VehicleClass::Boat,
        GameVehicleClass::Plane => VehicleClass::Plane,
        GameVehicleClass::Heli => VehicleClass::Heli,
        GameVehicleClass::Other => VehicleClass::Other,
    }
}

#[inline]
pub const fn proto_class_to_game(c: VehicleClass) -> GameVehicleClass {
    match c {
        VehicleClass::Wheeled => GameVehicleClass::Road,
        VehicleClass::Bike => GameVehicleClass::Bike,
        VehicleClass::Boat => GameVehicleClass::Boat,
        VehicleClass::Plane => GameVehicleClass::Plane,
        VehicleClass::Heli => GameVehicleClass::Heli,
        VehicleClass::Other => GameVehicleClass::Other,
    }
}

fn game_controls_to_proto(
    class: VehicleClass,
    controls: GameVehicleControls,
) -> VehicleControls {
    match (class, controls) {
        (c, GameVehicleControls::Driver(d)) if c.is_ground_wheeled() => {
            VehicleControls::Driver(DriverInputs {
                steer: if d.steer.is_finite() {
                    d.steer.clamp(-1.0, 1.0)
                } else {
                    0.0
                },
                throttle: if d.throttle.is_finite() {
                    d.throttle.clamp(-1.0, 1.0)
                } else {
                    0.0
                },
                brake: if d.brake.is_finite() {
                    d.brake.clamp(0.0, 1.0)
                } else {
                    0.0
                },
                handbrake: d.handbrake,
            })
        }
        (c, GameVehicleControls::Aircraft(a)) if c.is_aircraft() => {
            VehicleControls::Aircraft(AircraftControls {
                pitch: if a.pitch.is_finite() {
                    a.pitch.clamp(-1.0, 1.0)
                } else {
                    0.0
                },
                roll: if a.roll.is_finite() {
                    a.roll.clamp(-1.0, 1.0)
                } else {
                    0.0
                },
                yaw: if a.yaw.is_finite() {
                    a.yaw.clamp(-1.0, 1.0)
                } else {
                    0.0
                },
                throttle: if a.throttle.is_finite() {
                    a.throttle.clamp(-1.0, 1.0)
                } else {
                    0.0
                },
                landing_gear: match a.landing_gear {
                    GameLandingGearState::Deployed => LandingGearState::Deployed,
                    GameLandingGearState::Retracting => LandingGearState::Retracting,
                    GameLandingGearState::Retracted => LandingGearState::Retracted,
                    GameLandingGearState::Deploying => LandingGearState::Deploying,
                    GameLandingGearState::Broken => LandingGearState::Broken,
                },
            })
        }
        // Strictly strip any class/control mismatch (aircraft NEVER carry road DriverInputs!).
        _ => VehicleControls::None,
    }
}

fn proto_controls_to_game(
    class: GameVehicleClass,
    controls: VehicleControls,
) -> GameVehicleControls {
    match (class, controls) {
        (c, VehicleControls::Driver(d)) if c.is_road_or_bike() => {
            GameVehicleControls::Driver(GameDriverInputs {
                steer: d.steer,
                throttle: d.throttle,
                brake: d.brake,
                handbrake: d.handbrake,
            })
        }
        (c, VehicleControls::Aircraft(a)) if c.is_aircraft() => {
            GameVehicleControls::Aircraft(GameAircraftControls {
                pitch: a.pitch,
                roll: a.roll,
                yaw: a.yaw,
                throttle: a.throttle,
                landing_gear: match a.landing_gear {
                    LandingGearState::Deployed => GameLandingGearState::Deployed,
                    LandingGearState::Retracting => GameLandingGearState::Retracting,
                    LandingGearState::Retracted => GameLandingGearState::Retracted,
                    LandingGearState::Deploying => GameLandingGearState::Deploying,
                    LandingGearState::Broken => GameLandingGearState::Broken,
                },
            })
        }
        _ => GameVehicleControls::None,
    }
}

/// Converts a game-side [`VehicleSnapshot`] into a validated wire [`VehicleState`], enforcing
/// strict class-control safety (planes/helis/747 never emit road `DriverInputs`).
pub fn snapshot_to_proto_state(
    snap: &VehicleSnapshot,
    net_id: u32,
    owner_id: u16,
    radio: Option<VehicleRadio>,
) -> VehicleState {
    let wire = snap.to_wire_state(net_id, owner_id);
    let class = game_class_to_proto(snap.class);
    let controls = game_controls_to_proto(class, wire.controls);
    VehicleState {
        net_id: wire.net_id,
        owner_id: wire.owner_id,
        model: wire.model,
        class,
        pos: wire.pos,
        rot: wire.rot,
        lin_vel: wire.lin_vel,
        ang_vel: wire.ang_vel,
        flags: wire.flags,
        siren_state: wire.siren_state,
        health: wire.health,
        controls,
        radio,
        doors_open: wire.doors_open,
    }
}

/// Converts a received wire [`VehicleState`] into a game-side [`RemoteVehicleTarget`], stripping
/// any mismatched controls so aircraft can never receive road `DriverInputs`.
pub fn proto_state_to_remote_target(
    state: &VehicleState,
    send_timestamp_ms: f64,
    now_ms: f64,
    snapped: bool,
) -> RemoteVehicleTarget {
    let game_class = proto_class_to_game(state.class);
    let wire = WireVehicleState {
        net_id: state.net_id,
        owner_id: state.owner_id,
        model: state.model,
        class: state.class as u8,
        pos: state.pos,
        rot: state.rot,
        lin_vel: state.lin_vel,
        ang_vel: state.ang_vel,
        flags: state.flags,
        siren_state: state.siren_state,
        health: state.health,
        controls: proto_controls_to_game(game_class, state.controls),
        radio: state.radio.map(|r| GameVehicleRadio {
            flags: r.flags,
            station_hash: r.station_hash,
            track_list_hash: r.track_list_hash,
            track_sound_hash: r.track_sound_hash,
            track_time_ms: r.track_time_ms,
            sent_server_ms: r.sent_server_ms,
        }),
        doors_open: state.doors_open,
    };
    RemoteVehicleTarget::from_wire_state(&wire, send_timestamp_ms, now_ms, snapped)
}

/// Converts a game-side [`VehicleLooks`] into a wire [`VehicleLooksState`] with `(net_id, version, model)`.
pub fn game_vehicle_looks_to_proto(
    net_id: u32,
    version: u32,
    model: u64,
    looks: &VehicleLooks,
) -> VehicleLooksState {
    let canon = looks.canonicalized();
    let complete = canon.parts_complete && canon.parts.len() <= PROTO_MAX_VEHICLE_LOOKS_PARTS;
    let parts = canon
        .parts
        .into_iter()
        .take(PROTO_MAX_VEHICLE_LOOKS_PARTS)
        .map(|(slot_hash, item_hash)| VehicleLooksPart {
            slot_hash,
            item_hash,
        })
        .collect();
    VehicleLooksState {
        net_id,
        version,
        model,
        kit: canon.kit,
        preset: canon.preset,
        flags: if complete {
            vlook_flag::PARTS_COMPLETE
        } else {
            0
        },
        parts,
        extras_mask: canon.extras_mask,
        dirt_level: canon.dirt_level,
    }
}

/// Converts a wire [`VehicleLooksState`] into a canonical game-side [`VehicleLooks`].
pub fn proto_vehicle_looks_to_game(state: &VehicleLooksState) -> VehicleLooks {
    let parts: Vec<(u32, u32)> = state
        .parts
        .iter()
        .take(MAX_VEHICLE_LOOKS_PARTS)
        .filter(|p| p.item_hash != 0)
        .map(|p| (p.slot_hash, p.item_hash))
        .collect();
    VehicleLooks {
        kit: state.kit,
        preset: state.preset,
        parts,
        parts_complete: state.parts_complete(),
        extras_mask: state.extras_mask,
        dirt_level: state.dirt_level,
    }
    .canonicalized()
}

// ---------------------------------------------------------------------------
// Vehicle looks change-detection (sender) & apply lifecycle (receiver)
// ---------------------------------------------------------------------------

/// Pure local vehicle looks poller, change detector, debouncer, and newcomer re-sender.
///
/// Sends immediately on entering a vehicle (or switching vehicles), debounces rapid mod/paint
/// changes while driving, never sends unchanged looks on the 30 Hz state path, and maintains a
/// monotonic per-`net_id` version counter across brief exits/re-entries.
#[derive(Clone, Debug)]
pub struct LocalVehicleLooksTracker {
    poll_interval: Duration,
    debounce: Duration,
    active_net_id: Option<u32>,
    active_model: u64,
    next_poll_at: Option<Instant>,
    versions: HashMap<u32, u32>,
    last_sent_canon: Option<VehicleLooks>,
    last_sent_wire: Option<VehicleLooksState>,
    pending_change: Option<(VehicleLooks, Instant)>,
    newcomer_resend_at: Option<Instant>,
}

impl Default for LocalVehicleLooksTracker {
    fn default() -> Self {
        Self::new(VEHICLE_LOOKS_POLL_INTERVAL, VEHICLE_LOOKS_DEBOUNCE)
    }
}

impl LocalVehicleLooksTracker {
    pub fn new(poll_interval: Duration, debounce: Duration) -> Self {
        Self {
            poll_interval,
            debounce,
            active_net_id: None,
            active_model: 0,
            next_poll_at: None,
            versions: HashMap::new(),
            last_sent_canon: None,
            last_sent_wire: None,
            pending_change: None,
            newcomer_resend_at: None,
        }
    }

    /// Resets all session state.
    pub fn reset(&mut self) {
        self.active_net_id = None;
        self.active_model = 0;
        self.next_poll_at = None;
        self.versions.clear();
        self.last_sent_canon = None;
        self.last_sent_wire = None;
        self.pending_change = None;
        self.newcomer_resend_at = None;
    }

    /// Clears active-vehicle polling state when the local player leaves the driver seat while
    /// preserving per-`net_id` version numbers so re-entering the same car stays monotonic.
    pub fn on_leave_driver_seat(&mut self) {
        self.active_net_id = None;
        self.active_model = 0;
        self.next_poll_at = None;
        self.last_sent_canon = None;
        self.last_sent_wire = None;
        self.pending_change = None;
        self.newcomer_resend_at = None;
    }

    /// Latest transmitted looks snapshot for the currently driven vehicle, if any.
    #[inline]
    pub fn last_sent(&self) -> Option<&VehicleLooksState> {
        self.last_sent_wire.as_ref()
    }

    /// Returns `true` when it is time to poll the local driven vehicle's mod component.
    #[inline]
    pub fn poll_due(&self, net_id: Option<u32>, now: Instant) -> bool {
        if net_id.is_some() && self.active_net_id != net_id {
            return true;
        }
        self.next_poll_at.is_none_or(|t| now >= t)
    }

    /// Schedules a coalesced re-send (same version) when a newcomer joins the session.
    pub fn on_newcomer_joined(&mut self, now: Instant) {
        if self.last_sent_wire.is_some() && self.newcomer_resend_at.is_none() {
            self.newcomer_resend_at = Some(now + VEHICLE_LOOKS_NEWCOMER_RESEND_COALESCE);
        }
    }

    /// Returns a due newcomer re-send payload without bumping `version`.
    pub fn take_newcomer_resend(&mut self, now: Instant) -> Option<VehicleLooksState> {
        let due = self.newcomer_resend_at?;
        if now < due {
            return None;
        }
        self.newcomer_resend_at = None;
        self.last_sent_wire.clone()
    }

    fn next_version(&mut self, net_id: u32) -> u32 {
        if self.versions.len() >= MAX_LOCAL_ENTITY_CACHE && !self.versions.contains_key(&net_id) {
            self.versions.clear();
        }
        let slot = self.versions.entry(net_id).or_insert(0);
        *slot = slot.wrapping_add(1).max(1);
        *slot
    }

    /// Feeds one live [`VehicleLooks`] reading for `(net_id, model)` at `now`.
    ///
    /// - First non-empty reading for a vehicle emits immediately.
    /// - Subsequent changes emit once after remaining stable for [`Self::debounce`].
    /// - Unchanged or transient all-empty readings return `None`.
    pub fn observe(
        &mut self,
        net_id: u32,
        model: u64,
        reading: &VehicleLooks,
        now: Instant,
    ) -> Option<VehicleLooksState> {
        self.next_poll_at = Some(now + self.poll_interval);
        if net_id == 0 || model == 0 {
            return None;
        }
        let canon = reading.canonicalized();
        if canon.is_empty() {
            return None;
        }

        let switched_vehicle = self.active_net_id != Some(net_id) || self.active_model != model;
        if switched_vehicle || self.last_sent_canon.is_none() {
            let ver = self.next_version(net_id);
            let wire = game_vehicle_looks_to_proto(net_id, ver, model, &canon);
            self.active_net_id = Some(net_id);
            self.active_model = model;
            self.last_sent_canon = Some(canon);
            self.last_sent_wire = Some(wire.clone());
            self.pending_change = None;
            self.newcomer_resend_at = None;
            return Some(wire);
        }

        if self.last_sent_canon.as_ref() == Some(&canon) {
            self.pending_change = None;
            return None;
        }

        match &self.pending_change {
            Some((prev_pending, since)) if prev_pending == &canon => {
                if now.saturating_duration_since(*since) >= self.debounce {
                    let ver = self.next_version(net_id);
                    let wire = game_vehicle_looks_to_proto(net_id, ver, model, &canon);
                    self.last_sent_canon = Some(canon);
                    self.last_sent_wire = Some(wire.clone());
                    self.pending_change = None;
                    self.newcomer_resend_at = None;
                    Some(wire)
                } else {
                    None
                }
            }
            _ => {
                if self.debounce.is_zero() {
                    let ver = self.next_version(net_id);
                    let wire = game_vehicle_looks_to_proto(net_id, ver, model, &canon);
                    self.last_sent_canon = Some(canon);
                    self.last_sent_wire = Some(wire.clone());
                    self.pending_change = None;
                    self.newcomer_resend_at = None;
                    Some(wire)
                } else {
                    self.pending_change = Some((canon, now));
                    None
                }
            }
        }
    }
}

/// Result of recording one [`VehicleLooksApplyOutcome`] on a [`RemoteVehicleLooksState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteLooksStepResult {
    /// `true` when preset/items were fitted and the copy's siren state should re-assert immediately
    /// (cop light bars must be installed before `_SET_EMERGENCY_VEHICLE_SIREN_STATE` takes).
    pub reset_siren: bool,
    /// Single diagnostic log line emitted on convergence, terminal failure, or skip (`None` during
    /// normal retries so logs never spam).
    pub log_line: Option<String>,
    /// `true` when this step finalized a successful apply.
    pub counted_applied: bool,
    /// `true` when this step finalized a skip or exhausted failure.
    pub counted_failed: bool,
}

/// Per-copy receiver/apply controller for remote [`VehicleLooksState`] snapshots.
///
/// Waits until the copy model, draw handler, and mod component have loaded, re-applies after
/// respawn or looks version bump, and logs what was applied and what failed once per version/spawn.
#[derive(Clone, Debug, Default)]
pub struct RemoteVehicleLooksState {
    desired: Option<VehicleLooksState>,
    desired_sender: u16,
    applied_version: Option<u32>,
    apply_tries: u8,
    not_ready_tries: u8,
    next_try_at: Option<Instant>,
    done: bool,
    logged_terminal: bool,
}

impl RemoteVehicleLooksState {
    /// Latest desired wire looks state, if any.
    #[inline]
    pub fn desired(&self) -> Option<&VehicleLooksState> {
        self.desired.as_ref()
    }

    /// Last converged version applied to the current copy entity, if any.
    #[inline]
    pub const fn applied_version(&self) -> Option<u32> {
        self.applied_version
    }

    /// Returns `true` when the current looks version has finished (converged or terminally ended).
    #[inline]
    pub const fn is_done(&self) -> bool {
        self.done
    }

    /// Ingests an incoming [`VehicleLooksState`] from `sender_id`. Returns `true` if the look is
    /// newer (or from a new owner / model) and arms application on the copy.
    pub fn accept(&mut self, sender_id: u16, looks: VehicleLooksState) -> bool {
        if looks.net_id == 0 {
            return false;
        }
        let is_newer = match &self.desired {
            None => true,
            Some(prev) => {
                sender_id != self.desired_sender
                    || looks.model != prev.model
                    || looks.version > prev.version
            }
        };
        if !is_newer {
            return false;
        }
        self.desired = Some(looks);
        self.desired_sender = sender_id;
        self.apply_tries = 0;
        self.not_ready_tries = 0;
        self.next_try_at = None;
        self.done = false;
        self.logged_terminal = false;
        true
    }

    /// Resets apply progress after a spawn, respawn, or ownership takeover while keeping `desired`
    /// so the newly materialized copy immediately receives its variant, livery, and mods.
    pub fn reset_for_spawn(&mut self) {
        self.applied_version = None;
        self.apply_tries = 0;
        self.not_ready_tries = 0;
        self.next_try_at = None;
        self.done = false;
        self.logged_terminal = false;
    }

    /// Returns `true` when an apply pass is due for a live copy of `copy_model` at `now`.
    pub fn is_due(&self, copy_model: u64, now: Instant) -> bool {
        if self.done {
            return false;
        }
        let Some(ref want) = self.desired else {
            return false;
        };
        if want.model != 0 && copy_model != 0 && want.model != copy_model {
            return false;
        }
        self.next_try_at.is_none_or(|t| now >= t)
    }

    /// Processes the outcome of one [`apply_vehicle_looks_detailed`] pass and updates retry/log state.
    pub fn record_outcome(
        &mut self,
        net_id: u32,
        outcome: VehicleLooksApplyOutcome,
        now: Instant,
    ) -> RemoteLooksStepResult {
        let mut res = RemoteLooksStepResult::default();
        let (ver, want_summary) = match &self.desired {
            Some(w) => {
                let g = proto_vehicle_looks_to_game(w);
                let [p1, p2, p3, trim, livery] = g.paint_and_livery();
                (
                    w.version,
                    format!(
                        "v={} kit={:#x} preset={:#x} parts={} paint={p1:#x}/{p2:#x}/{p3:#x} trim={trim:#x} livery={livery:#x}",
                        w.version,
                        w.kit,
                        w.preset,
                        w.parts.len(),
                    ),
                )
            }
            None => (0, "none".to_owned()),
        };

        match outcome {
            VehicleLooksApplyOutcome::Skipped(reason) => {
                self.done = true;
                if !self.logged_terminal {
                    self.logged_terminal = true;
                    res.counted_failed = true;
                    res.log_line = Some(format!(
                        "[sync_vehicles] copy net_id={net_id:#x} looks skipped ({want_summary}): {reason}"
                    ));
                }
            }
            VehicleLooksApplyOutcome::NotReady {
                model_loaded,
                has_draw_handler,
                has_mod_comp,
            } => {
                self.not_ready_tries = self.not_ready_tries.saturating_add(1);
                if self.not_ready_tries >= VEHICLE_LOOKS_MAX_NOT_READY_TRIES {
                    self.done = true;
                    if !self.logged_terminal {
                        self.logged_terminal = true;
                        res.counted_failed = true;
                        res.log_line = Some(format!(
                            "[sync_vehicles] copy net_id={net_id:#x} looks failed ({want_summary}): copy never became ready after {} checks (model_loaded={model_loaded} draw_handler={has_draw_handler} mod_comp={has_mod_comp})",
                            self.not_ready_tries
                        ));
                    }
                } else {
                    self.next_try_at = Some(now + VEHICLE_LOOKS_NOT_READY_RETRY);
                }
            }
            VehicleLooksApplyOutcome::Applied(report) => {
                self.apply_tries = self.apply_tries.saturating_add(1);
                res.reset_siren = report.preset_applied || report.items_added > 0;
                if report.converged {
                    self.done = true;
                    self.applied_version = Some(ver);
                    if !self.logged_terminal {
                        self.logged_terminal = true;
                        res.counted_applied = true;
                        let mut fail_notes = Vec::new();
                        if report.preset_rva_missing {
                            fail_notes.push("preset_rva_missing".to_owned());
                        }
                        if report.remove_rva_missing {
                            fail_notes.push("remove_rva_missing".to_owned());
                        }
                        if report.items_add_failed > 0 {
                            fail_notes.push(format!("add_failed={}", report.items_add_failed));
                        }
                        if report.items_remove_failed > 0 {
                            fail_notes.push(format!("rem_failed={}", report.items_remove_failed));
                        }
                        let fail_suffix = if fail_notes.is_empty() {
                            String::new()
                        } else {
                            format!(" failed=[{}]", fail_notes.join(", "))
                        };
                        res.log_line = Some(format!(
                            "[sync_vehicles] copy net_id={net_id:#x} looks applied ({want_summary}): comp={:#x} kit={:#x}->{:#x} preset={:#x}->{:#x} (applied={}) added={} removed={} dirt={} tries={}{fail_suffix}",
                            report.comp,
                            report.kit_before,
                            report.kit_after,
                            report.preset_before,
                            report.preset_after,
                            u8::from(report.preset_applied),
                            report.items_added,
                            report.items_removed,
                            u8::from(report.dirt_applied),
                            self.apply_tries,
                        ));
                    }
                } else if self.apply_tries >= VEHICLE_LOOKS_MAX_APPLY_TRIES {
                    self.done = true;
                    if !self.logged_terminal {
                        self.logged_terminal = true;
                        res.counted_failed = true;
                        res.log_line = Some(format!(
                            "[sync_vehicles] copy net_id={net_id:#x} looks partial/failed ({want_summary}): comp={:#x} kit={:#x}->{:#x} preset={:#x}->{:#x} (applied={} rva_missing={}) added={} add_failed={} removed={} rem_failed={} rem_rva_missing={} remaining_missing={} remaining_extra={} after {} tries",
                            report.comp,
                            report.kit_before,
                            report.kit_after,
                            report.preset_before,
                            report.preset_after,
                            u8::from(report.preset_applied),
                            u8::from(report.preset_rva_missing),
                            report.items_added,
                            report.items_add_failed,
                            report.items_removed,
                            report.items_remove_failed,
                            u8::from(report.remove_rva_missing),
                            report.remaining_missing,
                            report.remaining_extra,
                            self.apply_tries,
                        ));
                    }
                } else {
                    self.next_try_at = Some(now + VEHICLE_LOOKS_RETRY_INTERVAL);
                }
            }
        }
        res
    }
}

// ---------------------------------------------------------------------------
// Per-net-id ordered state buffer & sender clock estimator
// ---------------------------------------------------------------------------

/// One received remote `VehicleState` sample stored in [`VehicleStateBuffer`].
#[derive(Clone, Copy, Debug)]
pub struct BufferedVehicleState {
    pub seq: u16,
    pub timestamp_ms: u32,
    pub received_at: Instant,
    pub send_local_ms: f64,
    pub state: VehicleState,
}

/// Short per-`net_id` state buffer ordered by `(seq, timestamp_ms)` that drops old/duplicate
/// packets and retains the newest [`STATE_BUFFER_CAP`] samples.
#[derive(Clone, Debug, Default)]
pub struct VehicleStateBuffer {
    samples: VecDeque<BufferedVehicleState>,
}

impl VehicleStateBuffer {
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn latest(&self) -> Option<&BufferedVehicleState> {
        self.samples.back()
    }

    /// Returns `true` if `(seq, timestamp_ms)` is strictly newer than the newest buffered sample.
    pub fn is_newer(&self, seq: u16, timestamp_ms: u32) -> bool {
        let Some(prev) = self.samples.back() else {
            return true;
        };
        if seq_older(seq, prev.seq) {
            return false;
        }
        if seq == prev.seq {
            return ts_newer(timestamp_ms, prev.timestamp_ms);
        }
        // `seq_newer(seq, prev.seq)` is true: still reject if sender timestamp went backward.
        !ts_older(timestamp_ms, prev.timestamp_ms)
    }

    /// Inserts `sample` if it is newer than the current newest buffered state; returns `false`
    /// and drops the packet otherwise.
    pub fn push(&mut self, sample: BufferedVehicleState) -> bool {
        if !self.is_newer(sample.seq, sample.timestamp_ms) {
            return false;
        }
        if self.samples.len() >= STATE_BUFFER_CAP {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
        true
    }
}

/// Smoothly maps a remote sender's wrapping `u32` `header.timestamp_ms` into our local monotonic
/// millisecond clock so `apply_vehicle` receives accurate packet ages regardless of when each
/// peer connected.
#[derive(Clone, Copy, Debug, Default)]
struct SenderClock {
    anchor_sender_ts: Option<u32>,
    unwrapped_sender_ms: f64,
    last_sender_ts: u32,
    sender_to_local_offset_ms: f64,
}

impl SenderClock {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Converts a packet's `(sender_ts_ms, rx_local_ms, one_way_ms)` into the estimated local
    /// monotonic timestamp (ms) when the sender sampled this vehicle state.
    fn map_send_time(&mut self, sender_ts_ms: u32, rx_local_ms: f64, one_way_ms: f64) -> f64 {
        let est_send_local = rx_local_ms - one_way_ms.clamp(0.0, 200.0);
        if self.anchor_sender_ts.is_none() {
            self.anchor_sender_ts = Some(sender_ts_ms);
            self.last_sender_ts = sender_ts_ms;
            self.unwrapped_sender_ms = 0.0;
            self.sender_to_local_offset_ms = est_send_local;
            return est_send_local;
        }

        let delta = sender_ts_ms.wrapping_sub(self.last_sender_ts) as i32;
        self.last_sender_ts = sender_ts_ms;
        self.unwrapped_sender_ms += f64::from(delta);

        let cand_offset = est_send_local - self.unwrapped_sender_ms;
        let diff = cand_offset - self.sender_to_local_offset_ms;
        if diff.abs() > 500.0 {
            self.sender_to_local_offset_ms = cand_offset;
        } else if diff < 0.0 {
            // Earlier arrival = less jitter; tighten quickly.
            self.sender_to_local_offset_ms += diff * 0.25;
        } else {
            // Delayed arrival; drift slowly.
            self.sender_to_local_offset_ms += diff * 0.05;
        }
        self.unwrapped_sender_ms + self.sender_to_local_offset_ms
    }
}

// ---------------------------------------------------------------------------
// Copy lifecycle & remote/local state structs
// ---------------------------------------------------------------------------

/// Lifecycle state of one remote vehicle copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyLifecycle {
    /// No entity yet; waiting to submit a spawn request.
    NeedsSpawn,
    /// Spawn submitted via `spawn_vehicle_copy(..., SpawnPurpose::Player)`.
    Spawning,
    /// Live entity in the world.
    Live {
        entity: u64,
        /// Cached engine entity ID (`CEntity + 0x9C`) for ABA slot-recycling checks.
        entity_id: u32,
        /// `true` if spawned by us (`destroy: true` on release); `false` if adopted from our car.
        spawned_here: bool,
        spawned_at: Instant,
    },
    /// Copy vanished or spawn failed; waiting until `until` to respawn.
    RespawnWait { until: Instant },
}

impl CopyLifecycle {
    #[inline]
    pub fn live_entity(&self) -> u64 {
        match *self {
            Self::Live { entity, .. } => entity,
            _ => 0,
        }
    }
}

/// Stabilizes sender-side `(lights, high_beams)` in `AUTO` mode (`mode == 0`) against brief
/// transient `mask20 == 0` drops (e.g. a 1-frame light flush or external wipe at night), while
/// passing every manual switch transition (`mode = 1` OFF, `mode = 2` ON, high-beam toggle)
/// through with zero delay so each button press flips the wire state exactly once.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalLightsStabilizer {
    last_net_id: Option<u32>,
    last_lights: bool,
    last_high: bool,
    auto_drop_since: Option<Instant>,
}

impl LocalLightsStabilizer {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Stabilizes decoded `(raw_lights, raw_high)` for `net_id` at timestamp `now`.
    pub fn step(
        &mut self,
        net_id: u32,
        raw: VehicleLightsRaw,
        raw_lights: bool,
        raw_high: bool,
        now: Instant,
    ) -> (bool, bool) {
        if self.last_net_id != Some(net_id) {
            self.last_net_id = Some(net_id);
            self.last_lights = raw_lights;
            self.last_high = raw_high;
            self.auto_drop_since = None;
            return (raw_lights, raw_high);
        }

        if raw_lights {
            self.last_lights = true;
            self.last_high = raw_high;
            self.auto_drop_since = None;
            return (true, raw_high);
        }

        // Only hold across a brief drop when still in AUTO mode (`mode == 0`) with DRL off
        // (i.e. `mask20 == 0` wipe at night); explicit manual OFF (`mode == 1`), special (`mode == 3`),
        // or daytime DRL (`drl == Some(true)`) drop immediately with 0 ms latency.
        if self.last_lights && raw.switch_mode() == Some(0) && raw.drl != Some(true) {
            let since = *self.auto_drop_since.get_or_insert(now);
            if now.saturating_duration_since(since) < AUTO_LIGHTS_DROP_HOLD {
                return (true, self.last_high);
            }
        }

        self.last_lights = false;
        self.last_high = false;
        self.auto_drop_since = None;
        (false, false)
    }
}

/// Change-only, rate-limited (`<= 1 line/sec/car`) diagnostic tracker for the local
/// player's open-door bitmask (`vdoor::STANDARD_MASK`).
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalDoorsLogState {
    last_net_id: Option<u32>,
    last_logged: Option<u8>,
    last_log_at: Option<Instant>,
}

impl LocalDoorsLogState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Formats `[sync_vehicles] local doors: net_id=... mask=0x..` on change, rate-limited
    /// to at most once per [`STATUS_LOG_COOLDOWN`] (1 s) per car. Initial all-closed (`0`)
    /// state stays silent until a door opens so idle driving produces zero extra log lines.
    pub fn maybe_format(&mut self, net_id: u32, doors_open: u8, now: Instant) -> Option<String> {
        let mask = doors_open & vdoor::STANDARD_MASK;
        if self.last_net_id != Some(net_id) {
            self.last_net_id = Some(net_id);
            self.last_logged = Some(0);
            self.last_log_at = None;
        }
        if self.last_logged == Some(mask) {
            return None;
        }
        if self
            .last_log_at
            .is_some_and(|t| now.saturating_duration_since(t) < STATUS_LOG_COOLDOWN)
        {
            return None;
        }
        self.last_logged = Some(mask);
        self.last_log_at = Some(now);
        Some(format!(
            "[sync_vehicles] local doors: net_id={net_id:#x} mask={mask:#04x}"
        ))
    }
}

/// Change-only, rate-limited (`<= 1 line/sec/car`) diagnostic tracker for the local
/// player's raw vehicle light bytes/channels and decoded `(lights, high_beams)` flags.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalLightsLogState {
    last_net_id: Option<u32>,
    last_logged: Option<(VehicleLightsRaw, Option<bool>, Option<bool>)>,
    last_log_at: Option<Instant>,
}

impl LocalLightsLogState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Formats a sender-side `[sync_vehicles] local lights raw: ... -> lights=.. high=..`
    /// line whenever raw light bytes/channels or decoded flags change, rate-limited to at most
    /// once per [`STATUS_LOG_COOLDOWN`] (1 s) per car without losing transitions that happen
    /// during the cooldown window.
    pub fn maybe_format(
        &mut self,
        net_id: u32,
        raw: VehicleLightsRaw,
        headlights: Option<bool>,
        high_beams: Option<bool>,
        now: Instant,
    ) -> Option<String> {
        if self.last_net_id != Some(net_id) {
            self.last_net_id = Some(net_id);
            self.last_logged = None;
            self.last_log_at = None;
        }
        let cur = (raw, headlights, high_beams);
        if self.last_logged == Some(cur) {
            return None;
        }
        if self
            .last_log_at
            .is_some_and(|t| now.saturating_duration_since(t) < STATUS_LOG_COOLDOWN)
        {
            return None;
        }
        self.last_logged = Some(cur);
        self.last_log_at = Some(now);
        Some(format!(
            "[sync_vehicles] local lights raw: net_id={net_id:#x} {}",
            raw.format_diag(headlights, high_beams),
        ))
    }
}

/// Per-copy rate-limited logging tracker for lights and door state applications.
/// Always logs the very first lights apply, the very first doors apply, and any door-mask
/// transition (e.g. `0x01 -> 0x00` final shut) on a copy, then rate-limits repeated
/// reconciliations of the same mask to at most once per [`STATUS_LOG_COOLDOWN`].
#[derive(Clone, Copy, Debug, Default)]
pub struct StatusLogState {
    lights_logged: bool,
    last_lights_log: Option<Instant>,
    doors_logged: bool,
    last_doors_mask: Option<u8>,
    last_doors_log: Option<Instant>,
}

impl StatusLogState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Formats a lights-apply log line for `net_id` if lights/siren were applied and logging is due,
    /// including the post-apply live readback when available.
    pub fn maybe_format_lights(
        &mut self,
        net_id: u32,
        status: &StatusApplyReport,
        target: &RemoteVehicleTarget,
        now: Instant,
    ) -> Option<String> {
        if !status.any_lights_applied() {
            return None;
        }
        let allow = !self.lights_logged
            || self
                .last_lights_log
                .is_none_or(|t| now.saturating_duration_since(t) >= STATUS_LOG_COOLDOWN);
        if !allow {
            return None;
        }
        let first_tag = if !self.lights_logged { " (first)" } else { "" };
        self.lights_logged = true;
        self.last_lights_log = Some(now);
        let readback_suffix = status.lights_readback.map_or_else(String::new, |rb| {
            let (hl, hb) = rb.decode();
            format!(" | readback: {}", rb.format_diag(hl, hb))
        });
        Some(format!(
            "[sync_vehicles] copy net_id={net_id:#x} lights applied{first_tag}: lights={} high_beams={} brake={} ind=({},{}) siren={}/{} engine={}{readback_suffix}",
            u8::from((target.flags & vflag::LIGHTS) != 0),
            u8::from((target.flags & vflag::HIGH_BEAMS) != 0),
            u8::from((target.flags & vflag::BRAKE_LIGHTS) != 0),
            u8::from((target.flags & vflag::INDICATOR_LEFT) != 0),
            u8::from((target.flags & vflag::INDICATOR_RIGHT) != 0),
            u8::from((target.flags & vflag::SIREN) != 0),
            target.siren_state,
            u8::from((target.flags & vflag::ENGINE_ON) != 0),
        ))
    }

    /// Formats a doors-apply log line for `net_id` if doors were opened/shut and logging is due.
    ///
    /// Always logs the first doors apply and any change in `target_doors & vdoor::STANDARD_MASK`
    /// (so a final door-shut `0x01 -> 0x00` right after an open is never swallowed by cooldown),
    /// while rate-limiting repeated reconciliations of the same mask to [`STATUS_LOG_COOLDOWN`].
    pub fn maybe_format_doors(
        &mut self,
        net_id: u32,
        status: &StatusApplyReport,
        target_doors: u8,
        now: Instant,
    ) -> Option<String> {
        if !status.any_doors_applied() {
            return None;
        }
        let mask = target_doors & vdoor::STANDARD_MASK;
        let mask_changed = self.last_doors_mask.is_some_and(|prev| prev != mask);
        let allow = !self.doors_logged
            || mask_changed
            || self
                .last_doors_log
                .is_none_or(|t| now.saturating_duration_since(t) >= STATUS_LOG_COOLDOWN);
        if !allow {
            return None;
        }
        let first_tag = if !self.doors_logged { " (first)" } else { "" };
        self.doors_logged = true;
        self.last_doors_mask = Some(mask);
        self.last_doors_log = Some(now);
        let reconcile_tag = if status.doors_reconciled {
            " (reconcile)"
        } else {
            ""
        };
        let readback_suffix = status
            .doors_readback
            .map_or_else(String::new, |rb| format!(" readback={rb:#04x}"));
        Some(format!(
            "[sync_vehicles] copy net_id={net_id:#x} doors applied{first_tag}: opened={:#04x} shut={:#04x} mask={mask:#04x}{reconcile_tag}{readback_suffix}",
            status.doors_opened,
            status.doors_shut,
        ))
    }
}

// ---------------------------------------------------------------------------
// Post-exit door & lights grace state machine
// ---------------------------------------------------------------------------

/// Reason a [`PostExitGrace`] window terminated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostExitStopReason {
    /// All standard doors (`0..=5`) remained shut (and lights/engine steady) for
    /// [`POST_EXIT_CLOSED_STEADY`] (2 s).
    DoorsClosedSteady,
    /// Reached [`POST_EXIT_MAX_DURATION`] (15 s) cap.
    MaxDurationReached,
    /// Another player took over driving this vehicle.
    TakenOverByPeer,
    /// Another ped entered the local vehicle's driver seat.
    OtherDriverSeated,
    /// Local player re-entered a vehicle as driver.
    LocalDriverEntered,
    /// Vehicle entity vanished from the pool or could no longer be read.
    VehicleLost,
}

/// Per-tick decision produced by [`PostExitGrace::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostExitAction {
    /// Grace continues; wait until the next send interval or state change.
    Wait,
    /// Transmit a low-rate post-exit `VehicleState` now (`changed == true` when doors or
    /// lights/engine changed since the previous sample).
    Send { changed: bool },
    /// Grace finished; stop polling and sending.
    Stop(PostExitStopReason),
}

/// Low-rate post-exit transmit tracker for the local player's last-driven vehicle.
///
/// Keeps transmitting the parked vehicle's doors, lights, and engine state after the local
/// player leaves seat 0 until all standard doors (`0..=5`) have been shut and steady for
/// [`POST_EXIT_CLOSED_STEADY`] (2 s), capped at [`POST_EXIT_MAX_DURATION`] (15 s), or until
/// another player takes over driving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostExitGrace {
    pub net_id: u32,
    pub entity: u64,
    pub entity_id: u32,
    pub model: u64,
    started_at: Instant,
    last_poll_at: Option<Instant>,
    last_sent_at: Option<Instant>,
    last_doors_mask: Option<u8>,
    last_status_flags: Option<u16>,
    all_closed_since: Option<Instant>,
    sent_count: u32,
}

impl PostExitGrace {
    /// Starts a post-exit grace window for `(net_id, entity, entity_id, model)` at `now`,
    /// optionally seeded with the last doors mask and flags observed while driving so any
    /// door-shut or lights-off edge immediately after exit triggers an immediate send.
    pub fn start(
        net_id: u32,
        entity: u64,
        entity_id: u32,
        model: u64,
        now: Instant,
        initial_doors: Option<u8>,
        initial_flags: Option<u16>,
    ) -> Self {
        let seeded_doors = initial_doors.map(|d| d & vdoor::STANDARD_MASK);
        let seeded_status = initial_flags.map(|f| f & POST_EXIT_STATUS_MASK);
        Self {
            net_id,
            entity,
            entity_id,
            model,
            started_at: now,
            last_poll_at: None,
            last_sent_at: None,
            last_doors_mask: seeded_doors,
            last_status_flags: seeded_status,
            all_closed_since: (seeded_doors == Some(0)).then_some(now),
            sent_count: 0,
        }
    }

    #[inline]
    pub const fn sent_count(&self) -> u32 {
        self.sent_count
    }

    #[inline]
    pub fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= POST_EXIT_MAX_DURATION
    }

    #[inline]
    pub fn is_poll_due(&self, now: Instant) -> bool {
        self.last_poll_at
            .is_none_or(|t| now.saturating_duration_since(t) >= POST_EXIT_POLL_INTERVAL)
    }

    #[inline]
    pub fn mark_polled(&mut self, now: Instant) {
        self.last_poll_at = Some(now);
    }

    /// Evaluates one observed `(doors_open, flags)` sample at `now` and returns whether to
    /// wait, send now, or stop the grace window.
    pub fn step(&mut self, doors_open: u8, flags: u16, now: Instant) -> PostExitAction {
        if self.is_expired(now) {
            return PostExitAction::Stop(PostExitStopReason::MaxDurationReached);
        }

        let doors = doors_open & vdoor::STANDARD_MASK;
        let status = flags & POST_EXIT_STATUS_MASK;
        let first_sample = self.last_doors_mask.is_none();
        let doors_changed = self.last_doors_mask.is_some_and(|prev| prev != doors);
        let status_changed = self.last_status_flags.is_some_and(|prev| prev != status);
        let changed = doors_changed || status_changed;

        self.last_doors_mask = Some(doors);
        self.last_status_flags = Some(status);

        if doors != 0 {
            self.all_closed_since = None;
        } else if changed || self.all_closed_since.is_none() {
            self.all_closed_since = Some(now);
        } else if let Some(since) = self.all_closed_since
            && self.sent_count > 0
            && now.saturating_duration_since(since) >= POST_EXIT_CLOSED_STEADY
        {
            return PostExitAction::Stop(PostExitStopReason::DoorsClosedSteady);
        }

        let send_due = first_sample
            || changed
            || self
                .last_sent_at
                .is_none_or(|t| now.saturating_duration_since(t) >= POST_EXIT_SEND_INTERVAL);

        if send_due {
            PostExitAction::Send { changed }
        } else {
            PostExitAction::Wait
        }
    }

    /// Records that a post-exit `VehicleState` packet was queued for transmission at `now`.
    pub fn mark_sent(&mut self, now: Instant) {
        self.last_sent_at = Some(now);
        self.sent_count = self.sent_count.saturating_add(1);
    }
}

// ---------------------------------------------------------------------------
// Scripted passenger-entry decision helpers (non-story models & aircraft)
// ---------------------------------------------------------------------------

/// Returns `true` when `model_hash` matches one of the two GTA VI story protagonists
/// (Lucia `0x6b13b6b43f959856` or Jason `0xfbf1dae41545b75d`), or is `0` (unknown).
#[inline]
pub fn is_story_protagonist_model(model_hash: u64, rvas: &RvaTable) -> bool {
    if model_hash == 0 {
        return true;
    }
    let p0 = if rvas.protag_model_hash_0 != 0 {
        rvas.protag_model_hash_0
    } else {
        DEFAULT_PROTAG_MODEL_HASH_0
    };
    let p1 = if rvas.protag_model_hash_1 != 0 {
        rvas.protag_model_hash_1
    } else {
        DEFAULT_PROTAG_MODEL_HASH_1
    };
    model_hash == p0 || model_hash == p1
}

/// Entry proximity radius (m) for scripted passenger entry on Enter (F / Y).
#[inline]
pub const fn passenger_entry_radius_m(class: VehicleClass) -> f32 {
    if matches!(class, VehicleClass::Plane | VehicleClass::Heli) {
        PASSENGER_ENTRY_RADIUS_AIRCRAFT_M
    } else {
        PASSENGER_ENTRY_RADIUS_GROUND_M
    }
}

/// Decides whether pressing Enter (F / Y) near an actively-driven remote vehicle copy should
/// immediately seat the local player into the first free passenger seat (front passenger first)
/// via scripted warp.
///
/// Always returns `true` for actively-driven remote copies (empty/parked copies already exit
/// before calling this function so local takeover into seat 0 works untouched), ensuring GTA VI's
/// native entry AI never reaches the driver seat or attempts to carjack a friend's copy ped.
#[inline]
pub const fn decide_passenger_entry(
    _local_is_story: bool,
    _driver_is_story: bool,
    _class: VehicleClass,
    _second_press_within_window: bool,
) -> bool {
    true
}

/// Formats who occupies seat 0 after an enter attempt for diagnostic logs.
fn describe_seat0_occupant(
    seat0: Option<u64>,
    local_ped: u64,
    remote_driver_ped: Option<u64>,
) -> String {
    match seat0 {
        Some(p) if p != 0 && p == local_ped => format!("local({p:#x})"),
        Some(p) if p != 0 && Some(p) == remote_driver_ped => format!("remote_driver({p:#x})"),
        Some(p) if p != 0 => format!("other({p:#x})"),
        _ => "empty".to_string(),
    }
}

/// Returns `true` when an Enter press on `net_id` at `now` is a genuine second press within
/// `[PASSENGER_DOUBLE_PRESS_MIN_GAP, PASSENGER_DOUBLE_PRESS_WINDOW]` (filtering out
/// sub-200 ms single-press button bounces).
#[inline]
pub fn is_passenger_double_press(
    prev: Option<(u32, Instant)>,
    net_id: u32,
    now: Instant,
) -> bool {
    prev.is_some_and(|(prev_id, t)| {
        if prev_id != net_id {
            return false;
        }
        let dt = now.saturating_duration_since(t);
        dt >= PASSENGER_DOUBLE_PRESS_MIN_GAP && dt <= PASSENGER_DOUBLE_PRESS_WINDOW
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveLocalDriver {
    net_id: u32,
    entity: u64,
    entity_id: u32,
    model: u64,
    last_doors_mask: Option<u8>,
    last_status_flags: Option<u16>,
}

#[derive(Clone, Copy, Debug)]
struct PendingPassengerWarp {
    net_id: u32,
    veh_entity: u64,
    raw_seat: i32,
    logical_seat: u8,
    driver_seat_raw: u8,
    seat_count_source: SeatCountSource,
    remote_driver_ped: Option<u64>,
    retries_left: u8,
}

struct RemoteVehicle {
    net_id: u32,
    owner_id: u16,
    model: u64,
    buffer: VehicleStateBuffer,
    clock: SenderClock,
    last_rx_at: Instant,
    lifecycle: CopyLifecycle,
    copy_state: VehicleCopyState,
    status_log: StatusLogState,
    looks: RemoteVehicleLooksState,
    latest_radio: Option<VehicleRadio>,
    radio_apply: RadioApply,
    vanish_streak: u32,
    last_destroy_check: Option<Instant>,
}

impl RemoteVehicle {
    fn new(net_id: u32, owner_id: u16, model: u64, now: Instant) -> Self {
        Self {
            net_id,
            owner_id,
            model,
            buffer: VehicleStateBuffer::default(),
            clock: SenderClock::default(),
            last_rx_at: now,
            lifecycle: CopyLifecycle::NeedsSpawn,
            copy_state: VehicleCopyState::default(),
            status_log: StatusLogState::default(),
            looks: RemoteVehicleLooksState::default(),
            latest_radio: None,
            radio_apply: RadioApply::default(),
            vanish_streak: 0,
            last_destroy_check: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct LocalVehicleRecord {
    entity_id: u32,
    model: u64,
    net_id: u32,
}

#[derive(Clone, Copy, Debug)]
struct PendingRelease {
    entity: u64,
    spawned_here: bool,
    was_carinput_active: bool,
}

/// Local player vehicle observation for one tick — produced from live game memory when
/// `ctx.game` is `Some(&GameThread)`, or injected directly in headless tests (`game: None`).
#[derive(Clone, Debug, Default)]
pub struct LocalVehicleInput {
    /// Local player `CPed*` (`0` if unavailable).
    pub local_ped: u64,
    /// Local player world position (used for radio 35 m audible range and spawn priority).
    pub local_pos: [f32; 3],
    /// Vehicle entity pointer the local player currently occupies (`0` on foot).
    pub vehicle_entity: u64,
    /// Model hash of `vehicle_entity` (populated even before a full snapshot is taken).
    pub vehicle_model: u64,
    /// Normalized seat (`0` = driver/pilot, `1..=15` = passenger); `None` on foot / unknown.
    pub seat: Option<u8>,
    /// Live vehicle snapshot (required when driving to emit `VehicleState`).
    pub snapshot: Option<VehicleSnapshot>,
    /// Sampled car radio state when driving.
    pub radio: Option<VehicleRadio>,
    /// Sampled vehicle mod-kit looks when driving and a looks poll is due.
    pub looks: Option<VehicleLooks>,
    /// Low-rate snapshot of the last-driven local vehicle during [`PostExitGrace`] (while not in seat 0).
    pub post_exit_snapshot: Option<VehicleSnapshot>,
    /// `true` when the vehicle tracked by [`PostExitGrace`] vanished from the pool or changed `entity_id`.
    pub post_exit_lost: bool,
    /// `true` when another ped (`!= local_ped`) currently occupies the vehicle's driver seat.
    pub remote_driver_present: bool,
}

// ---------------------------------------------------------------------------
// `VehiclesModule`
// ---------------------------------------------------------------------------

/// Built-in vehicle, aircraft, passenger, and car radio [`SyncModule`].
pub struct VehiclesModule {
    logger: Option<LogHandle>,
    local_player_id: u16,
    vehicle_tick_hz: u8,
    radio_enabled: bool,
    looks_enabled: bool,
    session_epoch: Instant,
    next_counter: u16,

    /// Stable mapping from local vehicle `CVehicle*` -> assigned `net_id` while we reuse it.
    local_entity_ids: HashMap<u64, LocalVehicleRecord>,
    /// Tracked local open-door bitmask per vehicle `CVehicle*` (used as fallback when live
    /// `veh_get_door_angle_ratio_h` is not populated in `rvas.json`).
    local_doors_open: HashMap<u64, u8>,
    /// Active local driver state (`None` when not in seat 0).
    active_driver: Option<ActiveLocalDriver>,
    /// Low-rate post-exit grace tracker for syncing doors & lights after leaving seat 0.
    post_exit_grace: Option<PostExitGrace>,
    post_exit_cached_veh: u64,
    post_exit_cached_handle: Option<ScriptHandle>,
    last_send_at: Option<Instant>,
    local_cached_veh: u64,
    local_cached_handle: Option<ScriptHandle>,
    local_radio_tracker: RadioSendTracker,
    local_looks_tracker: LocalVehicleLooksTracker,
    local_lights_stabilizer: LocalLightsStabilizer,
    local_lights_log: LocalLightsLogState,
    local_doors_log: LocalDoorsLogState,

    /// Rising-edge Enter (F / Y) tracker and scripted passenger-warp retry state.
    enter_was_down: bool,
    last_enter_press: Option<(u32, Instant)>,
    pending_passenger_warp: Option<PendingPassengerWarp>,
    /// Last confirmed/requested assisted passenger ride `(net_id, entity, seat >= 1, at)`.
    last_assisted_passenger: Option<(u32, u64, u8, Instant)>,
    /// Cooldown timestamp for seat-0 rescue warps on actively-driven remote copies.
    last_seat0_rescue_at: Option<Instant>,
    /// Effective resolved local seat produced by the latest `step_local_input`.
    last_effective_local_seat: Option<u8>,

    /// Remote vehicles tracked by `net_id` (strictly one copy per `net_id`).
    remotes: HashMap<u32, RemoteVehicle>,
    /// Cached `VehicleLooks` received before a remote vehicle's first `VehicleState` creates its
    /// [`RemoteVehicle`] entry (e.g. late joiner replay from the server).
    pending_vehicle_looks: HashMap<u32, (u16, VehicleLooksState)>,
    /// Remembered remote copy entity pointers (`CVehicle* -> remote net_id`) so a remote copy
    /// that temporarily leaves `CopyLifecycle::Live` while the local player is inside can never
    /// be misclassified as a brand-new local vehicle and given a local `net_id`.
    known_remote_copies: HashMap<u64, u32>,
    /// Latest vehicle `net_id` each remote player reported driving (`seat == 0`) via `PlayerState`.
    remote_player_driving: HashMap<u16, Option<u32>>,
    /// Copies queued for leak-free release on the game thread (e.g. from `on_roster_change`).
    pending_releases: Vec<PendingRelease>,

    /// Game-thread pool slabs & guaranteed-fallback spawner.
    pools: WorldPools,
    spawner: VehicleSpawner,
    /// `/vehicle` spawns for the local player.
    local_spawner: local_spawn::LocalSpawner,
    apply_opts: ApplyVehicleOptions,
    radio: RadioController,

    /// Cached game-thread context so `on_session_end` can release live mission copies cleanly
    /// when invoked on the game thread.
    game_thread_id: Option<ThreadId>,
    last_title_base: u64,
    last_rvas: Option<RvaTable>,
    last_local_vehicle_entity: u64,

    /// Diagnostic counters + periodic summary state.
    counters: VehicleSyncCounters,
    last_diag_log_at: Option<Instant>,
    last_diag_snapshot: VehicleSyncCounters,
    last_rtt_ms: u32,
}

impl VehiclesModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self {
            logger,
            local_player_id: 0,
            vehicle_tick_hz: DEFAULT_VEHICLE_TICK_HZ,
            radio_enabled: true,
            looks_enabled: false,
            session_epoch: Instant::now(),
            next_counter: 1,
            local_entity_ids: HashMap::new(),
            local_doors_open: HashMap::new(),
            active_driver: None,
            post_exit_grace: None,
            post_exit_cached_veh: 0,
            post_exit_cached_handle: None,
            last_send_at: None,
            local_cached_veh: 0,
            local_cached_handle: None,
            local_radio_tracker: RadioSendTracker::default(),
            local_looks_tracker: LocalVehicleLooksTracker::default(),
            local_lights_stabilizer: LocalLightsStabilizer::default(),
            local_lights_log: LocalLightsLogState::default(),
            local_doors_log: LocalDoorsLogState::default(),
            enter_was_down: false,
            last_enter_press: None,
            pending_passenger_warp: None,
            last_assisted_passenger: None,
            last_seat0_rescue_at: None,
            last_effective_local_seat: None,
            remotes: HashMap::new(),
            pending_vehicle_looks: HashMap::new(),
            known_remote_copies: HashMap::new(),
            remote_player_driving: HashMap::new(),
            pending_releases: Vec::new(),
            pools: WorldPools::new(),
            spawner: VehicleSpawner::new(),
            local_spawner: local_spawn::LocalSpawner::default(),
            apply_opts: ApplyVehicleOptions::default(),
            radio: RadioController::new(),
            game_thread_id: None,
            last_title_base: 0,
            last_rvas: None,
            last_local_vehicle_entity: 0,
            counters: VehicleSyncCounters::default(),
            last_diag_log_at: None,
            last_diag_snapshot: VehicleSyncCounters::default(),
            last_rtt_ms: 0,
        }
    }

    /// Snapshot of cumulative `sync_vehicles` counters.
    #[inline]
    pub fn counters(&self) -> VehicleSyncCounters {
        self.counters
    }

    /// Number of currently tracked remote vehicles.
    #[inline]
    pub fn remote_count(&self) -> usize {
        self.remotes.len()
    }

    /// Currently driven local vehicle's `net_id`, if any.
    #[inline]
    pub fn active_driver_net_id(&self) -> Option<u32> {
        self.active_driver.map(|d| d.net_id)
    }

    /// Active post-exit door/lights sync grace window, if any.
    #[inline]
    pub fn post_exit_grace(&self) -> Option<&PostExitGrace> {
        self.post_exit_grace.as_ref()
    }

    /// Latest buffered `VehicleState` for a tracked remote `net_id`.
    pub fn remote_latest_state(&self, net_id: u32) -> Option<&BufferedVehicleState> {
        self.remotes.get(&net_id)?.buffer.latest()
    }

    /// Current `owner_id` of a tracked remote `net_id`.
    pub fn remote_owner(&self, net_id: u32) -> Option<u16> {
        self.remotes.get(&net_id).map(|r| r.owner_id)
    }

    /// Current copy lifecycle state of a tracked remote `net_id`.
    pub fn remote_lifecycle(&self, net_id: u32) -> Option<CopyLifecycle> {
        self.remotes.get(&net_id).map(|r| r.lifecycle)
    }

    /// Latest received `VehicleRadio` for a tracked remote `net_id`.
    pub fn remote_radio(&self, net_id: u32) -> Option<VehicleRadio> {
        self.remotes.get(&net_id)?.latest_radio
    }

    /// Latest received `VehicleLooksState` for a tracked (or pending) remote `net_id`.
    pub fn remote_looks(&self, net_id: u32) -> Option<&VehicleLooksState> {
        if let Some(rv) = self.remotes.get(&net_id) {
            return rv.looks.desired();
        }
        self.pending_vehicle_looks.get(&net_id).map(|(_, l)| l)
    }

    /// Whether a tracked remote `net_id` currently has a looks apply pass due at `now`.
    pub fn remote_looks_due(&self, net_id: u32, now: Instant) -> bool {
        self.remotes
            .get(&net_id)
            .is_some_and(|rv| rv.looks.is_due(rv.model, now))
    }

    /// Deterministic entry point for ingesting a remote reliable `VehicleLooks` event.
    pub fn on_vehicle_looks_at(&mut self, sender_id: u16, looks: VehicleLooksState) -> bool {
        if looks.net_id == 0 {
            return false;
        }
        if (self.local_player_id != 0 && sender_id == self.local_player_id)
            || self.active_driver.is_some_and(|d| d.net_id == looks.net_id)
        {
            return false;
        }
        if let Some(rv) = self.remotes.get_mut(&looks.net_id) {
            if rv.looks.accept(sender_id, looks) {
                self.counters.looks_in += 1;
                return true;
            }
            return false;
        }
        let should_store =
            self.pending_vehicle_looks
                .get(&looks.net_id)
                .is_none_or(|(prev_sender, prev)| {
                    *prev_sender != sender_id
                        || looks.model != prev.model
                        || looks.version > prev.version
                });
        if !should_store {
            return false;
        }
        if self.pending_vehicle_looks.len() >= MAX_PENDING_VEHICLE_LOOKS
            && !self.pending_vehicle_looks.contains_key(&looks.net_id)
            && let Some(&evict_id) = self.pending_vehicle_looks.keys().next()
        {
            self.pending_vehicle_looks.remove(&evict_id);
        }
        self.pending_vehicle_looks
            .insert(looks.net_id, (sender_id, looks));
        self.counters.looks_in += 1;
        true
    }

    /// Records a local vehicle door open/shut action (`door_idx < 0` affects all standard doors
    /// `0..=5`, matching `apply_vehicle_doors` in `src/hook.rs`), used as fallback when no live
    /// door-angle reader RVA is available in `rvas.json`.
    pub fn record_local_door_action(&mut self, vehicle_entity: u64, door_idx: i32, open: bool) {
        if vehicle_entity == 0 {
            return;
        }
        let mask = if door_idx < 0 {
            vdoor::STANDARD_MASK
        } else if (0..6).contains(&door_idx) {
            vdoor::bit(door_idx as u8)
        } else {
            return;
        };
        if self.local_doors_open.len() >= MAX_LOCAL_ENTITY_CACHE
            && !self.local_doors_open.contains_key(&vehicle_entity)
        {
            self.local_doors_open.clear();
        }
        let entry = self.local_doors_open.entry(vehicle_entity).or_insert(0);
        if open {
            *entry |= mask;
        } else {
            *entry &= !mask;
        }
    }

    /// Returns the tracked local open-door bitmask (`0..=5`) for `vehicle_entity`.
    pub fn local_doors_open(&self, vehicle_entity: u64) -> u8 {
        self.local_doors_open
            .get(&vehicle_entity)
            .copied()
            .unwrap_or(0)
            & vdoor::STANDARD_MASK
    }

    fn log_info(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
            log.info(msg);
        }
    }

    fn log_warn(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
            log.warn(msg);
        }
    }

    #[inline]
    fn now_ms(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.session_epoch)
            .as_secs_f64()
            * 1000.0
    }

    #[inline]
    fn estimated_server_clock_ms(&self, now: Instant, clock_offset_ms: i64) -> u32 {
        let local_ms = now
            .saturating_duration_since(self.session_epoch)
            .as_millis() as i64;
        local_ms.wrapping_add(clock_offset_ms) as u32
    }

    #[inline]
    fn send_interval(&self) -> Duration {
        let hz = self.vehicle_tick_hz.clamp(1, 120);
        Duration::from_secs_f64(1.0 / f64::from(hz))
    }

    #[inline]
    fn is_send_due(&self, now: Instant) -> bool {
        self.last_send_at
            .is_none_or(|t| now.saturating_duration_since(t) >= self.send_interval())
    }

    /// Deterministic entry point for ingesting a remote `VehicleState` at explicit timestamp `now`
    /// (called by `on_message` with `Instant::now()`, and directly by headless tests).
    pub fn on_vehicle_state_at(
        &mut self,
        seq: u16,
        timestamp_ms: u32,
        state: VehicleState,
        now: Instant,
    ) -> bool {
        if state.net_id == 0 || state.model == 0 || !state.is_valid() {
            self.counters.states_in_dropped += 1;
            return false;
        }
        // Requirement 2: ignore states for a net id whose owner is us.
        if (self.local_player_id != 0 && state.owner_id == self.local_player_id)
            || self.active_driver.is_some_and(|d| d.net_id == state.net_id)
        {
            self.counters.states_in_dropped += 1;
            return false;
        }

        let rx_local_ms = self.now_ms(now);
        let one_way_ms = f64::from(self.last_rtt_ms) * 0.5;
        let net_id = state.net_id;
        let new_owner = state.owner_id;
        let new_model = state.model;

        // Check if we previously drove this vehicle and stepped out; if someone else took it over,
        // adopt our live local entity instead of spawning a duplicate copy on top of it!
        let adopted_local = if !self.remotes.contains_key(&net_id) {
            self.local_entity_ids
                .iter()
                .find(|(_, rec)| rec.net_id == net_id && rec.model == new_model)
                .map(|(&ent, rec)| (ent, rec.entity_id))
        } else {
            None
        };

        let pending_looks_for_new = if !self.remotes.contains_key(&net_id) {
            self.pending_vehicle_looks.remove(&net_id)
        } else {
            None
        };

        let mut owner_changed = false;
        let mut created_new = false;
        let accepted = {
            let entry = self.remotes.entry(net_id).or_insert_with(|| {
                created_new = true;
                let mut rv = RemoteVehicle::new(net_id, new_owner, new_model, now);
                if let Some((lsender, lstate)) = pending_looks_for_new {
                    let _ = rv.looks.accept(lsender, lstate);
                }
                if let Some((ent, ent_id)) = adopted_local
                    && ent != 0
                {
                    rv.lifecycle = CopyLifecycle::Live {
                        entity: ent,
                        entity_id: ent_id,
                        spawned_here: false,
                        spawned_at: now,
                    };
                }
                rv
            });

            // Last-driver-wins: if a different player took over this `net_id`, switch immediately,
            // reset seq/clock/radio buffers, and keep the existing copy entity (one copy per id).
            if !created_new && new_owner != entry.owner_id {
                owner_changed = true;
                let prev_owner = entry.owner_id;
                entry.owner_id = new_owner;
                entry.buffer.clear();
                entry.clock.reset();
                entry.status_log.reset();
                entry.latest_radio = None;
                entry.radio_apply.reset();
                self.counters.takeovers += 1;
                if let Some(ref log) = self.logger {
                    log.info(format!(
                        "[sync_vehicles] remote takeover net_id={net_id:#x}: owner {prev_owner} -> {new_owner}"
                    ));
                }
            }

            if !entry.buffer.is_newer(seq, timestamp_ms) {
                false
            } else {
                let send_local_ms = entry.clock.map_send_time(timestamp_ms, rx_local_ms, one_way_ms);
                let pushed = entry.buffer.push(BufferedVehicleState {
                    seq,
                    timestamp_ms,
                    received_at: now,
                    send_local_ms,
                    state,
                });
                if pushed {
                    entry.last_rx_at = now;
                    entry.model = new_model;
                    if let Some(rad) = state.radio {
                        entry.latest_radio = Some(rad);
                    }
                }
                pushed
            }
        };

        if !accepted {
            self.counters.states_in_dropped += 1;
            return false;
        }

        self.counters.states_in += 1;

        if self.post_exit_grace.is_some_and(|g| g.net_id == net_id) {
            self.stop_post_exit_grace(PostExitStopReason::TakenOverByPeer, None);
        }

        if let Some((ent, _)) = adopted_local {
            self.local_entity_ids.remove(&ent);
            self.remember_remote_copy_entity(ent, net_id);
        }

        // Register / update `world.vehicle_copies` (entity 0 while pending spawn).
        if created_new || owner_changed {
            let entity = self
                .remotes
                .get(&net_id)
                .map_or(0, |r| r.lifecycle.live_entity());
            world::with_world(|w| {
                w.vehicle_copies.insert(
                    net_id,
                    VehicleCopy {
                        entity,
                        owner_id: new_owner,
                        model: new_model,
                    },
                );
            });
        }

        true
    }

    fn start_post_exit_grace(
        &mut self,
        prev: ActiveLocalDriver,
        now: Instant,
        logger: Option<&LogHandle>,
    ) {
        self.local_radio_tracker.reset();
        self.local_lights_stabilizer.reset();
        self.local_lights_log.reset();
        if prev.entity != 0 && prev.model != 0 {
            if self.local_cached_veh == prev.entity && self.local_cached_handle.is_some() {
                self.post_exit_cached_veh = prev.entity;
                self.post_exit_cached_handle = self.local_cached_handle;
            } else {
                self.post_exit_cached_veh = 0;
                self.post_exit_cached_handle = None;
            }
            self.post_exit_grace = Some(PostExitGrace::start(
                prev.net_id,
                prev.entity,
                prev.entity_id,
                prev.model,
                now,
                prev.last_doors_mask,
                prev.last_status_flags,
            ));
            self.log_info(
                logger,
                format!(
                    "[sync_vehicles] post-exit grace started for net_id={:#x} (doors={:#04x}, max={}s)",
                    prev.net_id,
                    prev.last_doors_mask.unwrap_or(0),
                    POST_EXIT_MAX_DURATION.as_secs(),
                ),
            );
        } else {
            self.local_doors_log.reset();
            self.post_exit_grace = None;
            self.post_exit_cached_veh = 0;
            self.post_exit_cached_handle = None;
        }
    }

    fn stop_post_exit_grace(&mut self, reason: PostExitStopReason, logger: Option<&LogHandle>) {
        if let Some(grace) = self.post_exit_grace.take() {
            self.post_exit_cached_veh = 0;
            self.post_exit_cached_handle = None;
            self.local_doors_log.reset();
            self.log_info(
                logger,
                format!(
                    "[sync_vehicles] post-exit grace ended for net_id={:#x}: {reason:?} (doors={:#04x}, sent={})",
                    grace.net_id,
                    grace.last_doors_mask.unwrap_or(0),
                    grace.sent_count(),
                ),
            );
        }
    }

    fn step_post_exit_grace(
        &mut self,
        input: &LocalVehicleInput,
        outbound: &OutboundSender,
        now: Instant,
        logger: Option<&LogHandle>,
    ) {
        let Some(grace_copy) = self.post_exit_grace else {
            return;
        };
        if input.post_exit_lost {
            self.stop_post_exit_grace(PostExitStopReason::VehicleLost, logger);
            return;
        }
        if grace_copy.is_expired(now) {
            self.stop_post_exit_grace(PostExitStopReason::MaxDurationReached, logger);
            return;
        }
        let Some(ref snap) = input.post_exit_snapshot else {
            return;
        };
        if snap.model == 0 {
            return;
        }
        // If another ped has already entered the driver seat, stop sending immediately.
        if snap
            .seats
            .driver
            .is_some_and(|d| d != 0 && d != input.local_ped)
        {
            self.stop_post_exit_grace(PostExitStopReason::OtherDriverSeated, logger);
            return;
        }

        let net_id = grace_copy.net_id;
        if let Some(line) = self.local_doors_log.maybe_format(net_id, snap.doors_open, now) {
            self.log_info(logger, line);
        }

        let action = {
            let Some(grace) = self.post_exit_grace.as_mut() else {
                return;
            };
            grace.step(snap.doors_open, snap.flags, now)
        };

        match action {
            PostExitAction::Wait => {}
            PostExitAction::Stop(reason) => {
                self.stop_post_exit_grace(reason, logger);
            }
            PostExitAction::Send { changed } => {
                let mut state = snapshot_to_proto_state(snap, net_id, self.local_player_id, None);
                // Parked post-exit state carries no driver steering/throttle so the receiver
                // releases forced `carinput` while applying final doors, lights, and engine.
                state.controls = VehicleControls::None;
                state.radio = None;
                if state.is_valid() {
                    let _ = outbound.send_vehicle_state(state);
                    let first = self
                        .post_exit_grace
                        .as_ref()
                        .is_some_and(|g| g.sent_count() == 0);
                    if let Some(grace) = self.post_exit_grace.as_mut() {
                        grace.mark_sent(now);
                    }
                    self.counters.states_out += 1;
                    if first || changed {
                        self.log_info(
                            logger,
                            format!(
                                "[sync_vehicles] post-exit sent net_id={net_id:#x}: doors={:#04x} lights={} high_beams={} engine={}",
                                state.doors_open & vdoor::STANDARD_MASK,
                                u8::from((state.flags & vflag::LIGHTS) != 0),
                                u8::from((state.flags & vflag::HIGH_BEAMS) != 0),
                                u8::from((state.flags & vflag::ENGINE_ON) != 0),
                            ),
                        );
                    }
                }
            }
        }
    }

    /// Processes a local player vehicle observation (used directly by `on_tick` in-game and by
    /// headless tests with `game: None`).
    #[allow(clippy::too_many_arguments)]
    pub fn step_local_input(
        &mut self,
        input: &LocalVehicleInput,
        outbound: &OutboundSender,
        now: Instant,
        clock_offset_ms: i64,
        game_ctx: Option<(&GameThread, u64, &RvaTable, Option<&PoolSlab>)>,
        logger: Option<&LogHandle>,
    ) {
        let cur_veh = input.vehicle_entity;
        let seat = input.seat;
        self.last_local_vehicle_entity = cur_veh;

        // 1. On foot: clear `world.local_vehicle` and enter/advance post-exit grace for the
        //    last-driven car so door-shut and lights-off transitions still reach peers.
        if cur_veh == 0 {
            self.last_effective_local_seat = None;
            self.local_looks_tracker.on_leave_driver_seat();
            if let Some((_, _, _, at)) = self.last_assisted_passenger
                && now.saturating_duration_since(at) >= Duration::from_secs(2)
            {
                self.last_assisted_passenger = None;
            }
            if let Some(prev) = self.active_driver.take() {
                self.log_info(
                    logger,
                    format!("[sync_vehicles] left driver seat of net_id={:#x}", prev.net_id),
                );
                self.start_post_exit_grace(prev, now, logger);
            }
            world::with_world(|w| {
                w.local_vehicle = None;
                w.local_vehicle_entity = 0;
            });
            self.step_post_exit_grace(input, outbound, now, logger);
            return;
        }

        // 2. Check if the local player is sitting inside one of our remote copies (live in
        //    `self.remotes` OR remembered in `self.known_remote_copies` while still occupied),
        //    OR inside a vehicle overlapping an actively-driven remote copy of the exact same
        //    model while its remote driver is present.
        let cur_model = if input.vehicle_model != 0 {
            input.vehicle_model
        } else {
            input.snapshot.as_ref().map_or(0, |s| s.model)
        };
        let cur_pos = input
            .snapshot
            .as_ref()
            .map_or(input.local_pos, |s| s.transform.pos);
        let (remote_copy_net_id, matched_by_overlap) =
            match self.remote_copy_net_id_for_entity(cur_veh) {
                Some(id) => (Some(id), false),
                None => match self.find_overlapping_active_remote_copy(cur_model, cur_pos, now) {
                    Some(id) => (Some(id), true),
                    None => (None, false),
                },
            };

        if let Some(copy_net_id) = remote_copy_net_id {
            let fallback_passenger_seat = self
                .assisted_passenger_seat_for(cur_veh)
                .unwrap_or(1)
                .max(1);
            let seat_idx = seat.unwrap_or(fallback_passenger_seat);

            // Passenger seat (`seat >= 1` or unread seat): report in `world.local_vehicle` with
            // the owner's `net_id`, NEVER take over, NEVER assign a local `net_id`, NEVER send
            // `VehicleState`, and keep syncing the copy from its owner.
            if seat_idx != 0 {
                self.local_looks_tracker.on_leave_driver_seat();
                if let Some(prev) = self.active_driver.take() {
                    self.log_info(
                        logger,
                        format!(
                            "[sync_vehicles] moved to passenger seat {seat_idx} of copy net_id={copy_net_id:#x} (stopped driving {:#x})",
                            prev.net_id
                        ),
                    );
                    self.start_post_exit_grace(prev, now, logger);
                }
                self.last_effective_local_seat = Some(seat_idx);
                world::with_world(|w| {
                    w.local_vehicle = Some((copy_net_id, seat_idx));
                    w.local_vehicle_entity = cur_veh;
                });
                self.step_post_exit_grace(input, outbound, now, logger);
                return;
            }

            // Local ped appears to be in seat 0 of a remote copy: only allow takeover when the
            // remote owner has genuinely stopped driving and no remote driver occupies seat 0.
            // Never allow takeover on a spatial-overlap match while a remote driver is active.
            let in_remotes = self.remotes.contains_key(&copy_net_id);
            let peer_driving = input.remote_driver_present
                || self
                    .remote_player_driving
                    .values()
                    .any(|&v| v == Some(copy_net_id));
            let allow_takeover = if matched_by_overlap {
                false
            } else if in_remotes {
                !input.remote_driver_present && self.can_take_over_remote(copy_net_id, now)
            } else {
                !peer_driving
            };

            if allow_takeover {
                if in_remotes {
                    self.take_over_remote_copy(copy_net_id, cur_veh, input, game_ctx, logger);
                } else {
                    // Abandoned remote copy shell: preserve its original `copy_net_id` rather
                    // than allocating a brand-new local `net_id` (which would spawn a duplicate).
                    self.known_remote_copies.remove(&cur_veh);
                    let snap_model = input.snapshot.as_ref().map_or(0, |s| s.model);
                    let snap_ent_id = input.snapshot.as_ref().map_or(0, |s| s.entity_id);
                    self.insert_local_entity_record(
                        cur_veh,
                        LocalVehicleRecord {
                            entity_id: snap_ent_id,
                            model: snap_model,
                            net_id: copy_net_id,
                        },
                    );
                }
                // Fall through to local driver send below using the preserved `copy_net_id`!
            } else {
                // Previous owner is still actively driving this copy: NEVER take over, NEVER
                // allocate a local `net_id`, NEVER send `VehicleState`, and NEVER report seat 0
                // (which would detach the remote driver's copy and advertise us as driver).
                if let Some(prev) = self.active_driver.take() {
                    self.start_post_exit_grace(prev, now, logger);
                }
                let mut reported_seat = fallback_passenger_seat;
                if let Some((gt, base, rvas, veh_slab)) = game_ctx
                    && input.local_ped != 0
                    && self.last_seat0_rescue_at.is_none_or(|t| {
                        now.saturating_duration_since(t) >= PASSENGER_SEAT0_RESCUE_COOLDOWN
                    })
                {
                    let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
                    let seats = read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, cur_veh);
                    if let Some((logical_seat, raw_seat)) = seats.first_free_passenger_seat_raw() {
                        self.last_seat0_rescue_at = Some(now);
                        let ok = warp_ped_into_passenger_seat_raw(
                            gt,
                            base,
                            rvas,
                            veh_slab,
                            input.local_ped,
                            cur_veh,
                            raw_seat,
                        );
                        let after =
                            read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, cur_veh);
                        let readback_seat = after.seat_of_ped(input.local_ped);
                        reported_seat = readback_seat
                            .filter(|&s| s >= 1)
                            .unwrap_or(logical_seat)
                            .max(1);
                        self.last_assisted_passenger =
                            Some((copy_net_id, cur_veh, reported_seat, now));
                        self.log_warn(
                            logger,
                            format!(
                                "[sync_vehicles] prevented seat-0 on actively-driven copy net_id={copy_net_id:#x}: moved local ped to chosen_seat={logical_seat} (raw={raw_seat}, driver_raw={}) readback_seat={readback_seat:?} warp_ok={ok}",
                                seats.driver_seat_raw,
                            ),
                        );
                    }
                }
                self.last_effective_local_seat = Some(reported_seat);
                world::with_world(|w| {
                    w.local_vehicle = Some((copy_net_id, reported_seat));
                    w.local_vehicle_entity = cur_veh;
                });
                self.step_post_exit_grace(input, outbound, now, logger);
                return;
            }
        }

        // 3. Non-copy vehicle (or a remote copy we just took over).
        if seat != Some(0) {
            self.local_looks_tracker.on_leave_driver_seat();
            // Passenger in a non-copy vehicle: stop active driving; expose net_id if we previously
            // assigned one to this vehicle, and advance post-exit grace if active.
            if let Some(prev) = self.active_driver.take() {
                self.log_info(
                    logger,
                    format!("[sync_vehicles] left driver seat of net_id={:#x}", prev.net_id),
                );
                self.start_post_exit_grace(prev, now, logger);
            }
            self.last_effective_local_seat = seat;
            let known_id = self.local_entity_ids.get(&cur_veh).map(|r| r.net_id);
            world::with_world(|w| {
                w.local_vehicle = known_id.zip(seat);
                w.local_vehicle_entity = cur_veh;
            });
            self.step_post_exit_grace(input, outbound, now, logger);
            return;
        }

        // Local player is DRIVER (`seat == Some(0)`).
        self.last_effective_local_seat = Some(0);
        if self.post_exit_grace.is_some() {
            self.stop_post_exit_grace(PostExitStopReason::LocalDriverEntered, logger);
        }
        let snap_model = input.snapshot.as_ref().map_or(0, |s| s.model);
        let snap_ent_id = input.snapshot.as_ref().map_or(0, |s| s.entity_id);
        let net_id = self.resolve_or_assign_local_net_id(cur_veh, snap_ent_id, snap_model, logger);

        if self.active_driver.is_none_or(|d| d.net_id != net_id) {
            self.active_driver = Some(ActiveLocalDriver {
                net_id,
                entity: cur_veh,
                entity_id: snap_ent_id,
                model: snap_model,
                last_doors_mask: None,
                last_status_flags: None,
            });
            self.last_send_at = None;
            self.local_radio_tracker.reset();
        } else if let Some(drv) = self.active_driver.as_mut() {
            drv.entity = cur_veh;
            if snap_ent_id != 0 {
                drv.entity_id = snap_ent_id;
            }
            if snap_model != 0 {
                drv.model = snap_model;
            }
        }

        world::with_world(|w| {
            w.local_vehicle = Some((net_id, 0));
            w.local_vehicle_entity = cur_veh;
        });

        // Stabilize local AUTO-mode headlights across brief transient `mask20 == 0` wipes
        // without delaying manual presses, and log sender-side raw lights & doors on change.
        let stabilized_lights = input.snapshot.as_ref().and_then(|snap| {
            if snap.lights_raw.state_byte.is_none()
                && snap.lights_raw.low_beam.is_none()
                && snap.lights_raw.high_beam.is_none()
            {
                return None;
            }
            let raw_hl = snap
                .headlights
                .unwrap_or((snap.flags & vflag::LIGHTS) != 0);
            let raw_hb = snap
                .high_beams
                .unwrap_or((snap.flags & vflag::HIGH_BEAMS) != 0);
            Some(self.local_lights_stabilizer.step(
                net_id,
                snap.lights_raw,
                raw_hl,
                raw_hb,
                now,
            ))
        });

        if let Some(ref snap) = input.snapshot {
            if let Some(drv) = self.active_driver.as_mut() {
                drv.last_doors_mask = Some(snap.doors_open & vdoor::STANDARD_MASK);
                let mut eff_flags = snap.flags;
                if let Some((hl, hb)) = stabilized_lights {
                    if hl {
                        eff_flags |= vflag::LIGHTS;
                    } else {
                        eff_flags &= !vflag::LIGHTS;
                    }
                    if hb {
                        eff_flags |= vflag::HIGH_BEAMS;
                    } else {
                        eff_flags &= !vflag::HIGH_BEAMS;
                    }
                }
                drv.last_status_flags = Some(eff_flags & POST_EXIT_STATUS_MASK);
            }
            let (diag_hl, diag_hb) = match stabilized_lights {
                Some((hl, hb)) => (Some(hl), Some(hb)),
                None => (snap.headlights, snap.high_beams),
            };
            if let Some(line) = self.local_lights_log.maybe_format(
                net_id,
                snap.lights_raw,
                diag_hl,
                diag_hb,
                now,
            ) {
                self.log_info(logger, line);
            }
            if let Some(line) = self.local_doors_log.maybe_format(net_id, snap.doors_open, now) {
                self.log_info(logger, line);
            }
        }

        // 4. Send `VehicleState` at 30 Hz (or configured `vehicle_tick_hz`).
        if self.is_send_due(now)
            && let Some(ref snap) = input.snapshot
            && snap.model != 0
        {
            let now_ms = self.now_ms(now);
            let server_clock_ms = self.estimated_server_clock_ms(now, clock_offset_ms);
            let sampled_radio = if self.radio_enabled {
                input.radio.map(|mut r| {
                    r.sent_server_ms = server_clock_ms;
                    r
                })
            } else {
                None
            };
            let radio_to_send = self.local_radio_tracker.step(sampled_radio, now_ms);
            if radio_to_send.is_some() {
                self.counters.radio_sent += 1;
            }
            let mut state =
                snapshot_to_proto_state(snap, net_id, self.local_player_id, radio_to_send);
            if let Some((hl, hb)) = stabilized_lights {
                if hl {
                    state.flags |= vflag::LIGHTS;
                } else {
                    state.flags &= !vflag::LIGHTS;
                }
                if hb {
                    state.flags |= vflag::HIGH_BEAMS;
                } else {
                    state.flags &= !vflag::HIGH_BEAMS;
                }
            }
            if state.is_valid() {
                let _ = outbound.send_vehicle_state(state);
                self.last_send_at = Some(now);
                self.counters.states_out += 1;
            }
        }

        // 5. Send reliable `VehicleLooks` only when variant/livery/mods change (or newcomer joins),
        //    gated on `caps::VEHICLE_LOOKS` negotiation.
        if self.looks_enabled {
            if let Some(resend) = self.local_looks_tracker.take_newcomer_resend(now)
                && outbound.send_reliable_event(EventPayload::VehicleLooks(resend))
            {
                self.counters.looks_sent += 1;
            }
            let effective_model = if snap_model != 0 {
                snap_model
            } else {
                self.active_driver.map_or(0, |d| d.model)
            };
            if let Some(ref reading) = input.looks
                && effective_model != 0
                && let Some(wire) =
                    self.local_looks_tracker
                        .observe(net_id, effective_model, reading, now)
                && outbound.send_reliable_event(EventPayload::VehicleLooks(wire.clone()))
            {
                self.counters.looks_sent += 1;
                let [p1, p2, p3, trim, livery] = reading.paint_and_livery();
                self.log_info(
                    logger,
                    format!(
                        "[sync_vehicles] local looks sent net_id={net_id:#x} v={} model={effective_model:#x} kit={:#x} preset={:#x} parts={} complete={} paint={p1:#x}/{p2:#x}/{p3:#x} trim={trim:#x} livery={livery:#x}",
                        wire.version,
                        wire.kit,
                        wire.preset,
                        wire.parts.len(),
                        u8::from(wire.parts_complete()),
                    ),
                );
            }
        }
    }

    fn remember_remote_copy_entity(&mut self, entity: u64, net_id: u32) {
        if entity == 0 || net_id == 0 {
            return;
        }
        if self.known_remote_copies.len() >= MAX_KNOWN_REMOTE_COPIES
            && !self.known_remote_copies.contains_key(&entity)
            && let Some(&evict) = self.known_remote_copies.keys().find(|&&ent| {
                ent != self.last_local_vehicle_entity
                    && !self
                        .remotes
                        .values()
                        .any(|rv| rv.lifecycle.live_entity() == ent)
            })
        {
            self.known_remote_copies.remove(&evict);
        }
        self.known_remote_copies.insert(entity, net_id);
    }

    fn remote_copy_net_id_for_entity(&self, entity: u64) -> Option<u32> {
        if entity == 0 {
            return None;
        }
        self.remotes
            .iter()
            .find(|(_, rv)| rv.lifecycle.live_entity() == entity)
            .map(|(&id, _)| id)
            .or_else(|| self.known_remote_copies.get(&entity).copied())
    }

    /// Detects a vehicle of the exact same `model` overlapping (`<= REMOTE_COPY_OVERLAP_RADIUS_M`)
    /// an actively-driven live remote copy while its remote driver is still present, so we never
    /// allocate a duplicate local `net_id` or report seat 0 on a cloned/re-pooled remote copy.
    fn find_overlapping_active_remote_copy(
        &self,
        model: u64,
        pos: [f32; 3],
        now: Instant,
    ) -> Option<u32> {
        if model == 0 || !pos.iter().all(|v| v.is_finite()) {
            return None;
        }
        let max_d2 = REMOTE_COPY_OVERLAP_RADIUS_M * REMOTE_COPY_OVERLAP_RADIUS_M;
        let mut best: Option<(u32, f32)> = None;
        for (&net_id, rv) in &self.remotes {
            if rv.model != model || rv.lifecycle.live_entity() == 0 {
                continue;
            }
            let owner_active = !self.can_take_over_remote(net_id, now)
                || self
                    .remote_player_driving
                    .values()
                    .any(|&v| v == Some(net_id));
            if !owner_active {
                continue;
            }
            let Some(latest) = rv.buffer.latest() else {
                continue;
            };
            let dx = pos[0] - latest.state.pos[0];
            let dy = pos[1] - latest.state.pos[1];
            let dz = pos[2] - latest.state.pos[2];
            let d2 = dx * dx + dy * dy + dz * dz;
            if d2 <= max_d2 && best.is_none_or(|b| d2 < b.1) {
                best = Some((net_id, d2));
            }
        }
        best.map(|(id, _)| id)
    }

    fn assisted_passenger_seat_for(&self, entity: u64) -> Option<u8> {
        if entity == 0 {
            return None;
        }
        if let Some(pw) = self.pending_passenger_warp
            && pw.veh_entity == entity
            && pw.logical_seat >= 1
        {
            return Some(pw.logical_seat);
        }
        if let Some((_, assisted_ent, seat, _)) = self.last_assisted_passenger
            && assisted_ent == entity
            && seat >= 1
        {
            return Some(seat);
        }
        None
    }

    fn can_take_over_remote(&self, net_id: u32, now: Instant) -> bool {
        let Some(rv) = self.remotes.get(&net_id) else {
            return false;
        };
        if rv.owner_id == 0 || rv.owner_id == self.local_player_id {
            return true;
        }
        // If previous owner explicitly reported via `PlayerState` that they are no longer
        // driving this vehicle, allow immediate takeover!
        if let Some(driving_opt) = self.remote_player_driving.get(&rv.owner_id)
            && *driving_opt != Some(net_id)
        {
            return true;
        }
        // Otherwise allow takeover once the previous owner has gone silent beyond grace window.
        now.saturating_duration_since(rv.last_rx_at) >= TAKEOVER_OWNER_SILENCE
    }

    fn take_over_remote_copy(
        &mut self,
        net_id: u32,
        entity: u64,
        input: &LocalVehicleInput,
        game_ctx: Option<(&GameThread, u64, &RvaTable, Option<&PoolSlab>)>,
        logger: Option<&LogHandle>,
    ) {
        let Some(rv) = self.remotes.remove(&net_id) else {
            return;
        };
        self.known_remote_copies.remove(&entity);

        // Restore normal exclusive-driver rules when the local player legitimately takes over
        // an abandoned remote copy, and release forced road carinput once.
        if let Some((gt, base, rvas, veh_slab)) = game_ctx {
            let _ = clear_vehicle_exclusive_drivers(gt, base, rvas, veh_slab, entity);
            if rv.copy_state.car_input.active && classify(entity, veh_slab, rvas).is_road_or_bike()
            {
                let _ = write_neutral_car_inputs(gt, base, rvas, veh_slab, entity, false);
            }
        }

        // Remove from remote copies table and bind the preserved `net_id` to our local vehicle.
        world::with_world(|w| {
            w.vehicle_copies.remove(&net_id);
        });

        let model = input
            .snapshot
            .as_ref()
            .map(|s| s.model)
            .filter(|&m| m != 0)
            .unwrap_or(rv.model);
        let entity_id = input
            .snapshot
            .as_ref()
            .map(|s| s.entity_id)
            .filter(|&id| id != 0)
            .unwrap_or_else(|| match rv.lifecycle {
                CopyLifecycle::Live { entity_id, .. } => entity_id,
                _ => 0,
            });

        if self.post_exit_grace.is_some() {
            self.stop_post_exit_grace(PostExitStopReason::LocalDriverEntered, logger);
        }
        self.insert_local_entity_record(
            entity,
            LocalVehicleRecord {
                entity_id,
                model,
                net_id,
            },
        );
        self.active_driver = Some(ActiveLocalDriver {
            net_id,
            entity,
            entity_id,
            model,
            last_doors_mask: None,
            last_status_flags: None,
        });
        self.last_send_at = None;
        self.local_radio_tracker.reset();
        self.counters.takeovers += 1;

        self.log_info(
            logger,
            format!(
                "[sync_vehicles] took over net_id={net_id:#x} (model={model:#x}) from owner={}",
                rv.owner_id
            ),
        );
    }

    fn resolve_or_assign_local_net_id(
        &mut self,
        entity: u64,
        entity_id: u32,
        model: u64,
        logger: Option<&LogHandle>,
    ) -> u32 {
        if let Some(rec) = self.local_entity_ids.get(&entity) {
            let model_ok = model == 0 || rec.model == 0 || rec.model == model;
            let ent_id_ok = entity_id == 0 || rec.entity_id == 0 || rec.entity_id == entity_id;
            if model_ok && ent_id_ok {
                return rec.net_id;
            }
        }
        let net_id = alloc_local_net_id(self.local_player_id, &mut self.next_counter);
        self.insert_local_entity_record(
            entity,
            LocalVehicleRecord {
                entity_id,
                model,
                net_id,
            },
        );
        self.log_info(
            logger,
            format!(
                "[sync_vehicles] assigned local net_id={net_id:#x} for entity={entity:#x} model={model:#x}"
            ),
        );
        net_id
    }

    fn insert_local_entity_record(&mut self, entity: u64, rec: LocalVehicleRecord) {
        let active_id = self.active_driver_net_id();
        let grace_id = self.post_exit_grace.map(|g| g.net_id);
        if self.local_entity_ids.len() >= MAX_LOCAL_ENTITY_CACHE
            && !self.local_entity_ids.contains_key(&entity)
            && let Some(&evict) = self.local_entity_ids.keys().find(|&&k| {
                let id = Some(self.local_entity_ids[&k].net_id);
                id != active_id && id != grace_id
            })
        {
            self.local_entity_ids.remove(&evict);
        }
        self.local_entity_ids.insert(entity, rec);
    }

    /// Expires remote vehicles that have been silent for >= [`REMOTE_VEHICLE_TIMEOUT`] (10 s),
    /// removing them from `self.remotes` and `world.vehicle_copies` and queueing any live copies
    /// for leak-free release.
    pub fn expire_timed_out_remotes(&mut self, now: Instant, logger: Option<&LogHandle>) -> usize {
        let local_ent = self.last_local_vehicle_entity;
        let expired: Vec<u32> = self
            .remotes
            .iter()
            .filter(|(_, rv)| {
                let local_inside = local_ent != 0 && rv.lifecycle.live_entity() == local_ent;
                !local_inside && now.saturating_duration_since(rv.last_rx_at) >= REMOTE_VEHICLE_TIMEOUT
            })
            .map(|(&id, _)| id)
            .collect();
        if expired.is_empty() {
            return 0;
        }
        let count = expired.len();
        for net_id in expired {
            if let Some(rv) = self.remotes.remove(&net_id) {
                self.queue_remote_release(&rv);
                self.log_info(
                    logger,
                    format!(
                        "[sync_vehicles] released net_id={net_id:#x} (owner={}) after 10 s timeout",
                        rv.owner_id
                    ),
                );
            }
            world::with_world(|w| {
                w.vehicle_copies.remove(&net_id);
            });
        }
        count
    }

    /// Test/lifecycle helper marking a live remote copy as spawned (updates `world.vehicle_copies`).
    pub fn mark_copy_spawned(
        &mut self,
        net_id: u32,
        entity: u64,
        entity_id: u32,
        path: SpawnPath,
        now: Instant,
    ) -> bool {
        let Some(rv) = self.remotes.get_mut(&net_id) else {
            return false;
        };
        if rv.lifecycle.live_entity() != 0 {
            return false;
        }
        rv.lifecycle = CopyLifecycle::Live {
            entity,
            entity_id,
            spawned_here: true,
            spawned_at: now,
        };
        rv.copy_state = VehicleCopyState::default();
        rv.status_log.reset();
        rv.looks.reset_for_spawn();
        rv.radio_apply.reset();
        rv.last_destroy_check = None;
        self.counters.spawns += 1;
        if path == SpawnPath::CheatFallback {
            self.counters.fallback_spawns += 1;
        }
        let owner_id = rv.owner_id;
        let model = rv.model;
        self.remember_remote_copy_entity(entity, net_id);
        world::with_world(|w| {
            w.vehicle_copies.insert(
                net_id,
                VehicleCopy {
                    entity,
                    owner_id,
                    model,
                },
            );
        });
        true
    }

    /// Marks a remote copy as vanished or destroyed locally and schedules a respawn, clearing
    /// `world.vehicle_copies[net_id].entity = 0` while pending.
    pub fn mark_copy_lost(
        &mut self,
        net_id: u32,
        now: Instant,
        destroyed_locally: bool,
        logger: Option<&LogHandle>,
    ) {
        let Some(rv) = self.remotes.get_mut(&net_id) else {
            return;
        };
        if let CopyLifecycle::Live {
            entity,
            spawned_here,
            spawned_at,
            ..
        } = rv.lifecycle
        {
            if destroyed_locally {
                self.pending_releases.push(PendingRelease {
                    entity,
                    spawned_here,
                    was_carinput_active: rv.copy_state.car_input.active,
                });
            }
            if now.saturating_duration_since(spawned_at) >= COPY_STABLE_DURATION {
                rv.vanish_streak = 0;
            }
        }
        rv.copy_state = VehicleCopyState::default();
        rv.status_log.reset();
        rv.looks.reset_for_spawn();
        rv.radio_apply.reset();
        rv.last_destroy_check = None;

        let delay = if destroyed_locally || rv.vanish_streak == 0 {
            Duration::ZERO
        } else {
            let secs = (1u64 << (rv.vanish_streak - 1).min(3)).min(8);
            Duration::from_secs(secs)
        };
        rv.vanish_streak = rv.vanish_streak.saturating_add(1);
        rv.lifecycle = if delay.is_zero() {
            CopyLifecycle::NeedsSpawn
        } else {
            CopyLifecycle::RespawnWait { until: now + delay }
        };
        self.counters.respawns += 1;

        let owner_id = rv.owner_id;
        let model = rv.model;
        world::with_world(|w| {
            w.vehicle_copies.insert(
                net_id,
                VehicleCopy {
                    entity: 0,
                    owner_id,
                    model,
                },
            );
        });

        let cause = if destroyed_locally {
            "destroyed locally"
        } else {
            "vanished from pool"
        };
        self.log_info(
            logger,
            format!(
                "[sync_vehicles] copy {cause} for net_id={net_id:#x} (model={model:#x}); respawn in {} ms",
                delay.as_millis()
            ),
        );
    }

    /// Records a spawn refusal and logs the S4 Part A diagnostics line.
    pub fn record_spawn_refusal(
        &mut self,
        net_id: u32,
        model: u64,
        reason: &str,
        diagnostics: Option<&SpawnDiagnostics>,
        logger: Option<&LogHandle>,
    ) {
        self.counters.refusals += 1;
        match diagnostics {
            Some(diag) => self.log_warn(
                logger,
                format!(
                    "[sync_vehicles] spawn refusal net_id={net_id:#x} ({reason}): {}",
                    diag.format_line()
                ),
            ),
            None => self.log_warn(
                logger,
                format!(
                    "[sync_vehicles] spawn refusal net_id={net_id:#x} model={model:#x}: {reason}"
                ),
            ),
        }
    }

    fn queue_remote_release(&mut self, rv: &RemoteVehicle) {
        if let CopyLifecycle::Live {
            entity,
            spawned_here,
            ..
        } = rv.lifecycle
            && entity != 0
        {
            self.pending_releases.push(PendingRelease {
                entity,
                spawned_here,
                was_carinput_active: rv.copy_state.car_input.active,
            });
        }
    }

    fn drain_pending_releases(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        veh_slab: Option<&PoolSlab>,
        local_current_vehicle: Option<u64>,
    ) {
        if self.pending_releases.is_empty() {
            return;
        }
        let releases = core::mem::take(&mut self.pending_releases);
        for rel in releases {
            let opts = ReleaseOptions {
                destroy: rel.spawned_here,
                was_carinput_active: rel.was_carinput_active,
                leave_parked: false,
                local_current_vehicle,
            };
            let res = release_vehicle_copy(gt, base, rvas, veh_slab, rel.entity, &opts);
            if matches!(
                res.destroy_verdict,
                Some(DestroyVerdict::Removed | DestroyVerdict::Gone)
            ) {
                self.known_remote_copies.remove(&rel.entity);
            }
            self.counters.releases += 1;
        }
    }

    // -----------------------------------------------------------------------
    // Live game-thread tick helpers (only invoked when `ctx.game == Some(gt)`)
    // -----------------------------------------------------------------------

    fn read_local_game_input(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        now: Instant,
        clock_offset_ms: i64,
        logger: Option<&LogHandle>,
    ) -> LocalVehicleInput {
        let mut out = LocalVehicleInput::default();
        if base == 0 || rvas.local_player_ped == 0 {
            return out;
        }
        let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
        let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);

        let local_ped = base
            .checked_add(rvas.local_player_ped)
            .and_then(|a| veh_read::<u64>(a as usize))
            .filter(|&p| (p as usize) >= USER_MIN_ADDR)
            .unwrap_or(0);
        out.local_ped = local_ped;

        if local_ped != 0 {
            out.local_pos = match ped_slab {
                Some(s) => read_position_in_slab(s, local_ped as usize, rvas)
                    .or_else(|| read_position_veh(local_ped as usize, rvas))
                    .unwrap_or([0.0; 3]),
                None => read_position_veh(local_ped as usize, rvas).unwrap_or([0.0; 3]),
            };
        }

        let cur_veh = if rvas.current_vehicle != 0 {
            base.checked_add(rvas.current_vehicle)
                .and_then(|a| veh_read::<u64>(a as usize))
                .filter(|&v| (v as usize) >= USER_MIN_ADDR)
                .unwrap_or(0)
        } else {
            0
        };
        out.vehicle_entity = cur_veh;

        if cur_veh == 0 || local_ped == 0 {
            self.local_cached_veh = 0;
            self.local_cached_handle = None;
        } else {
            out.vehicle_model = read_entity_model_hash64(cur_veh, veh_slab, rvas);
            let veh_pos = match veh_slab {
                Some(s) => read_position_in_slab(s, cur_veh as usize, rvas)
                    .or_else(|| read_position_veh(cur_veh as usize, rvas))
                    .unwrap_or(out.local_pos),
                None => read_position_veh(cur_veh as usize, rvas).unwrap_or(out.local_pos),
            };
            let is_remote_copy = self.remote_copy_net_id_for_entity(cur_veh).is_some()
                || self
                    .find_overlapping_active_remote_copy(out.vehicle_model, veh_pos, now)
                    .is_some();
            // Normalized seat occupancy (0..=15, driver_seat_raw -> 0 per S4 Rank 4).
            let seats = read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, cur_veh);
            out.remote_driver_present = seats.driver.is_some_and(|d| d != 0 && d != local_ped);
            out.seat = seats.seat_of_ped(local_ped).or_else(|| {
                if seats.driver == Some(local_ped) {
                    Some(0)
                } else if !is_remote_copy
                    && seats.max_seats == 0
                    && rvas.fn_get_veh_seat_mgr == 0
                    && rvas.get("get_veh_seat_mgr").is_none()
                {
                    Some(0)
                } else {
                    None
                }
            });

            if self.local_cached_veh != cur_veh
                || self.local_cached_handle.is_none_or(|h| !h.is_valid())
            {
                self.local_cached_veh = cur_veh;
                self.local_cached_handle = get_script_handle(gt, base, rvas, cur_veh);
            }

            // Only run full `read_vehicle` + radio read when driving and either sending now or
            // discovering a brand-new local vehicle. Never snapshot a remote copy while another
            // driver is still present in seat 0.
            let need_snapshot = out.seat == Some(0)
                && (!is_remote_copy || !out.remote_driver_present)
                && (self.is_send_due(now)
                    || !self.local_entity_ids.contains_key(&cur_veh)
                    || self.active_driver.is_none());
            if need_snapshot {
                let mut opts =
                    ReadVehicleOptions::local_driver(local_ped, self.local_cached_handle);
                let tracked_doors = self.local_doors_open(cur_veh);
                if tracked_doors != 0 {
                    opts.doors_open_override = Some(tracked_doors);
                }
                let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
                out.snapshot = read_vehicle(gt, base, rvas, veh_slab, ped_slab, cur_veh, &opts);
                if let Some(ref snap) = out.snapshot {
                    out.local_pos = snap.transform.pos;
                }
                if self.radio_enabled && self.is_send_due(now) {
                    let server_clock_ms = self.estimated_server_clock_ms(now, clock_offset_ms);
                    out.radio = self.radio.read_vehicle_radio(
                        gt,
                        base,
                        rvas,
                        cur_veh,
                        server_clock_ms,
                        logger,
                    );
                }
            }

            // Low-rate (2 Hz / immediate on vehicle switch) mod-component looks read while driving.
            if self.looks_enabled
                && out.seat == Some(0)
                && (!is_remote_copy || !out.remote_driver_present)
            {
                let known_net_id = self.local_entity_ids.get(&cur_veh).map(|r| r.net_id);
                if self.local_looks_tracker.poll_due(known_net_id, now) {
                    let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                    out.looks = read_vehicle_looks(gt, base, rvas, veh_slab, cur_veh);
                }
            }
        }

        // Low-rate post-exit poll of our last-driven vehicle so door-shut & lights-off updates
        // continue arriving after the driver leaves seat 0.
        if out.seat != Some(0)
            && let Some(grace) = self.post_exit_grace.as_mut()
            && grace.is_poll_due(now)
        {
            grace.mark_polled(now);
            let grace_ent = grace.entity;
            let grace_ent_id = grace.entity_id;
            let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
            let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
            let live = if let Some(slab) = veh_slab {
                slab.slot_if_live(grace_ent as usize, None).is_some()
                    && (grace_ent_id == 0
                        || slab
                            .read_field_in_entity::<u32>(
                                grace_ent as usize,
                                rvas.ped_entity_id as usize,
                            )
                            .is_none_or(|cur_id| cur_id == grace_ent_id))
            } else {
                (grace_ent as usize) >= USER_MIN_ADDR
            };
            if !live {
                out.post_exit_lost = true;
            } else {
                if cur_veh == grace_ent && self.local_cached_handle.is_some_and(|h| h.is_valid()) {
                    self.post_exit_cached_veh = grace_ent;
                    self.post_exit_cached_handle = self.local_cached_handle;
                } else if self.post_exit_cached_veh != grace_ent
                    || self.post_exit_cached_handle.is_none_or(|h| !h.is_valid())
                {
                    self.post_exit_cached_veh = grace_ent;
                    self.post_exit_cached_handle = get_script_handle(gt, base, rvas, grace_ent);
                }
                let mut opts = ReadVehicleOptions::post_exit(self.post_exit_cached_handle);
                let tracked_doors = self.local_doors_open(grace_ent);
                if tracked_doors != 0 {
                    opts.doors_open_override = Some(tracked_doors);
                }
                out.post_exit_snapshot =
                    read_vehicle(gt, base, rvas, veh_slab, ped_slab, grace_ent, &opts);
                if out.post_exit_snapshot.is_none() {
                    out.post_exit_lost = true;
                }
            }
        }

        out
    }

    fn poll_spawns_game(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        now: Instant,
        logger: Option<&LogHandle>,
    ) {
        let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
        let completions = self.spawner.poll_spawns(gt, base, rvas, veh_slab);
        for comp in completions {
            match comp {
                SpawnCompletion::Spawned { tag, .. } | SpawnCompletion::Failed { tag, .. }
                    if local_spawn::is_local_tag(tag) =>
                {
                    let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                    match comp {
                        SpawnCompletion::Spawned { entity, .. } => {
                            self.local_spawner
                                .on_spawned(gt, base, rvas, veh_slab, tag, entity);
                        }
                        _ => {
                            self.local_spawner.on_failed(tag);
                        }
                    }
                }
                SpawnCompletion::RetryingOnCheatFallback { tag, .. }
                    if local_spawn::is_local_tag(tag) => {}
                SpawnCompletion::Spawned {
                    tag,
                    model,
                    entity,
                    path,
                    ..
                } => {
                    let net_id = tag as u32;
                    let ent_id = if rvas.ped_entity_id != 0 {
                        let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                        match veh_slab {
                            Some(s) => s
                                .read_field_in_entity::<u32>(
                                    entity as usize,
                                    rvas.ped_entity_id as usize,
                                )
                                .unwrap_or(0),
                            None => veh_read::<u32>((entity + rvas.ped_entity_id) as usize)
                                .unwrap_or(0),
                        }
                    } else {
                        0
                    };
                    if self.mark_copy_spawned(net_id, entity, ent_id, path, now) {
                        self.log_info(
                            logger,
                            format!(
                                "[sync_vehicles] spawned copy net_id={net_id:#x} model={model:#x} entity={entity:#x} via {path:?}"
                            ),
                        );
                    } else {
                        // Remote left, timed out, or already has a live copy: release immediately
                        // so no `POPTYPE_MISSION = 7` vehicle is ever leaked!
                        let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                        let _ = release_vehicle_copy(
                            gt,
                            base,
                            rvas,
                            veh_slab,
                            entity,
                            &ReleaseOptions::default(),
                        );
                        self.counters.releases += 1;
                    }
                }
                SpawnCompletion::RetryingOnCheatFallback { tag, model, reason } => {
                    let net_id = tag as u32;
                    self.record_spawn_refusal(net_id, model, reason, None, logger);
                }
                SpawnCompletion::Failed {
                    tag, model, reason, ..
                } => {
                    let net_id = tag as u32;
                    self.record_spawn_refusal(net_id, model, reason, None, logger);
                    if let Some(rv) = self.remotes.get_mut(&net_id)
                        && matches!(rv.lifecycle, CopyLifecycle::Spawning)
                    {
                        rv.lifecycle = CopyLifecycle::RespawnWait {
                            until: now + RESPAWN_RETRY_DELAY,
                        };
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_remote_copies_game(
        &mut self,
        gt: &GameThread,
        ctx: &mut TickCtx<'_>,
        local_pos: [f32; 3],
        local_veh: u64,
        local_seat: Option<u8>,
    ) {
        let base = ctx.title_base;
        let rvas = ctx.rvas;
        let now = ctx.now;
        let now_ms = self.now_ms(now);
        let dt_s = if ctx.dt_secs > 0.0 {
            ctx.dt_secs
        } else {
            1.0 / 60.0
        };

        // 1. Validate liveness / model match of all Live copies (zero-syscall Tier 1 checks).
        let mut lost_copies: Vec<(u32, bool)> = Vec::new();
        {
            let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
            for (&net_id, rv) in &mut self.remotes {
                let CopyLifecycle::Live {
                    entity,
                    entity_id,
                    ..
                } = rv.lifecycle
                else {
                    continue;
                };
                // Never treat the vehicle the local player is currently seated in as vanished.
                let local_inside = local_veh != 0 && local_veh == entity;
                if !local_inside {
                    let live = if let Some(slab) = veh_slab {
                        slab.slot_if_live(entity as usize, None).is_some()
                            && (entity_id == 0
                                || slab
                                    .read_field_in_entity::<u32>(
                                        entity as usize,
                                        rvas.ped_entity_id as usize,
                                    )
                                    .is_none_or(|cur_id| cur_id == entity_id))
                    } else {
                        (entity as usize) >= USER_MIN_ADDR
                    };
                    if !live {
                        lost_copies.push((net_id, false));
                        continue;
                    }

                    // P1 periodic check (2 Hz): if our copy was destroyed locally while remote is
                    // healthy, respawn it cleanly.
                    if ctx.budget.allow_p1()
                        && rv.last_destroy_check.is_none_or(|t| {
                            now.saturating_duration_since(t) >= COPY_DESTROY_CHECK_INTERVAL
                        })
                        && let Some(latest) = rv.buffer.latest()
                        && (latest.state.flags & vflag::DESTROYED) == 0
                        && latest.state.health > 0
                    {
                        rv.last_destroy_check = Some(now);
                        if let Some(h) = rv.copy_state.cached_handle.filter(|h| h.is_valid())
                            && let Some([eng, _, _]) =
                                read_car_parts_with_handle(gt, base, rvas, h)
                            && eng <= 0.0
                        {
                            lost_copies.push((net_id, true));
                        }
                    }
                }
            }
        }
        for (net_id, destroyed_locally) in lost_copies {
            self.mark_copy_lost(net_id, now, destroyed_locally, ctx.logger);
        }

        // 2. Order live copies: passenger copy FIRST, then nearest to local player.
        let mut live_ids: Vec<(u32, bool, f32)> = self
            .remotes
            .iter()
            .filter_map(|(&net_id, rv)| {
                let ent = rv.lifecycle.live_entity();
                if ent == 0 {
                    return None;
                }
                let latest = rv.buffer.latest()?;
                let is_passenger = local_veh == ent && local_seat.is_some_and(|s| s != 0);
                let dx = local_pos[0] - latest.state.pos[0];
                let dy = local_pos[1] - latest.state.pos[1];
                let dz = local_pos[2] - latest.state.pos[2];
                let dist_sq = dx * dx + dy * dy + dz * dz;
                Some((net_id, is_passenger, dist_sq))
            })
            .collect();
        live_ids.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal))
        });

        // 3. Apply projected motion & class-gated controls within frame budget (P0).
        let apply_opts = self.apply_opts;
        let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
        for (net_id, _, _) in live_ids {
            if ctx.budget.overrun() {
                ctx.budget.record_deferred();
                break;
            }
            let Some(rv) = self.remotes.get_mut(&net_id) else {
                continue;
            };
            let ent = rv.lifecycle.live_entity();
            if ent == 0 {
                continue;
            }
            // Requirement 4: NEVER drive a copy the local player is DRIVING (seat 0).
            if local_veh == ent && local_seat == Some(0) {
                continue;
            }
            let Some(latest) = rv.buffer.latest().copied() else {
                continue;
            };
            let target =
                proto_state_to_remote_target(&latest.state, latest.send_local_ms, now_ms, false);
            if let Some(report) = apply_vehicle(
                gt,
                base,
                rvas,
                veh_slab,
                ent,
                &mut rv.copy_state,
                &target,
                dt_s,
                &apply_opts,
            ) {
                if matches!(report.motion, MotionCommand::Snap { .. }) {
                    self.counters.snaps += 1;
                }
                let lights_line = rv
                    .status_log
                    .maybe_format_lights(net_id, &report.status, &target, now);
                let doors_line = rv.status_log.maybe_format_doors(
                    net_id,
                    &report.status,
                    target.doors_open,
                    now,
                );
                if let Some(line) = lights_line {
                    self.log_info(ctx.logger, line);
                }
                if let Some(line) = doors_line {
                    self.log_info(ctx.logger, line);
                }
            }
        }

        // 4. P1: Car radio sync (emitter tuning + single-authority station track sync).
        if self.radio_enabled && ctx.budget.allow_p1() {
            let server_clock_ms =
                self.estimated_server_clock_ms(now, ctx.session.clock_offset_ms);
            let at_wheel = local_veh != 0 && local_seat == Some(0);
            let mut radio_entries: Vec<RadioCopyEntry<'_>> = self
                .remotes
                .values_mut()
                .filter_map(|rv| {
                    let entity = rv.lifecycle.live_entity();
                    if entity == 0 {
                        return None;
                    }
                    // Do not override radio on a copy the local player is driving.
                    if local_veh == entity && at_wheel {
                        return None;
                    }
                    let desired = rv.latest_radio?;
                    let pos = rv.buffer.latest()?.state.pos;
                    Some(RadioCopyEntry {
                        net_id: rv.net_id,
                        entity,
                        pos,
                        desired,
                        apply_state: &mut rv.radio_apply,
                    })
                })
                .collect();

            if !radio_entries.is_empty() {
                let applied = self.radio.apply_copies(
                    gt,
                    base,
                    rvas,
                    &mut radio_entries,
                    server_clock_ms,
                    local_veh,
                    at_wheel,
                    local_pos,
                    now,
                    now_ms,
                    ctx.logger,
                );
                self.counters.radio_applied += applied;
            }
        }

        // 4b. P1: Apply remote vehicle variants, liveries, presets, and mods (at most 1 copy/frame,
        //     strictly gated on model load + draw handler + mod component readiness).
        if self.looks_enabled && ctx.budget.allow_p1() {
            let at_wheel = local_veh != 0 && local_seat == Some(0);
            let due_net_id = self.remotes.iter().find_map(|(&net_id, rv)| {
                let entity = rv.lifecycle.live_entity();
                if entity == 0 || (local_veh == entity && at_wheel) {
                    return None;
                }
                rv.looks.is_due(rv.model, now).then_some(net_id)
            });
            if let Some(net_id) = due_net_id
                && let Some(rv) = self.remotes.get_mut(&net_id)
                && let Some(desired) = rv.looks.desired().cloned()
            {
                let entity = rv.lifecycle.live_entity();
                let copy_model = rv.model;
                let want = proto_vehicle_looks_to_game(&desired);
                let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                let outcome = apply_vehicle_looks_detailed(
                    gt,
                    base,
                    rvas,
                    veh_slab,
                    entity,
                    copy_model,
                    &want,
                    false,
                );
                let step = rv.looks.record_outcome(net_id, outcome, now);
                if step.reset_siren {
                    // Cop light bars must be fitted before `_SET_EMERGENCY_VEHICLE_SIREN_STATE`
                    // accepts emergency patterns; re-arm siren apply immediately after mutation.
                    rv.copy_state.status.siren = Edge::default();
                    rv.copy_state.status.siren_state = SirenApply::default();
                }
                if step.counted_applied {
                    self.counters.looks_applied += 1;
                }
                if step.counted_failed {
                    self.counters.looks_failed += 1;
                }
                if let Some(line) = step.log_line {
                    self.log_info(ctx.logger, line);
                }
            }
        }

        // 5. P2: Free departed/destroyed copies first (WorkPriority::Despawn), then submit at
        // most 1 new `SpawnPurpose::Player` spawn per frame (S5 §5.1).
        if ctx.budget.allow_p2() {
            let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
            let local_cur_opt = (local_veh != 0).then_some(local_veh);
            self.drain_pending_releases(gt, base, rvas, veh_slab.as_ref(), local_cur_opt);
        }

        if ctx.budget.allow_p2() {
            // Advance expired RespawnWait -> NeedsSpawn.
            for rv in self.remotes.values_mut() {
                if let CopyLifecycle::RespawnWait { until } = rv.lifecycle
                    && now >= until
                {
                    rv.lifecycle = CopyLifecycle::NeedsSpawn;
                }
            }

            // Pick closest pending remote vehicle to spawn this frame (1 spawn/frame cap).
            let mut want_spawn: Vec<(u32, f32)> = self
                .remotes
                .iter()
                .filter_map(|(&net_id, rv)| {
                    if !matches!(rv.lifecycle, CopyLifecycle::NeedsSpawn) {
                        return None;
                    }
                    let latest = rv.buffer.latest()?;
                    let dx = local_pos[0] - latest.state.pos[0];
                    let dy = local_pos[1] - latest.state.pos[1];
                    let dz = local_pos[2] - latest.state.pos[2];
                    Some((net_id, dx * dx + dy * dy + dz * dz))
                })
                .collect();
            want_spawn
                .sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));

            if want_spawn.len() > 1 {
                ctx.budget.record_deferred();
            }

            if let Some(&(net_id, _)) = want_spawn.first()
                && let Some((model, pos, rot)) = self.remotes.get(&net_id).and_then(|rv| {
                    let latest = rv.buffer.latest()?;
                    Some((rv.model, latest.state.pos, latest.state.rot))
                })
            {
                let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                let result = spawn_vehicle_copy(
                    gt,
                    base,
                    rvas,
                    veh_slab,
                    &mut self.spawner,
                    u64::from(net_id),
                    model,
                    pos,
                    rot,
                    SpawnPurpose::Player,
                );
                match result {
                    SpawnResult::PendingAsync { req_id } => {
                        if let Some(rv) = self.remotes.get_mut(&net_id) {
                            rv.lifecycle = CopyLifecycle::Spawning;
                        }
                        self.log_info(
                            ctx.logger,
                            format!(
                                "[sync_vehicles] spawning copy net_id={net_id:#x} model={model:#x} via submit_vehicle_create (req_id={req_id:#x})"
                            ),
                        );
                    }
                    SpawnResult::PendingCheatFallback { diagnostics } => {
                        if let Some(rv) = self.remotes.get_mut(&net_id) {
                            rv.lifecycle = CopyLifecycle::Spawning;
                        }
                        if let Some(ref diag) = diagnostics {
                            self.record_spawn_refusal(
                                net_id,
                                model,
                                "fallback to spawn_cheat_vehicle",
                                Some(diag),
                                ctx.logger,
                            );
                        } else {
                            self.log_info(
                                ctx.logger,
                                format!(
                                    "[sync_vehicles] spawning copy net_id={net_id:#x} model={model:#x} via cheat fallback"
                                ),
                            );
                        }
                    }
                    SpawnResult::SpawnedImmediate {
                        entity,
                        path,
                        diagnostics,
                    } => {
                        if let Some(ref diag) = diagnostics {
                            self.record_spawn_refusal(
                                net_id,
                                model,
                                "immediate fallback to spawn_cheat_vehicle",
                                Some(diag),
                                ctx.logger,
                            );
                        }
                        let ent_id = if rvas.ped_entity_id != 0 {
                            let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                            match veh_slab {
                                Some(s) => s
                                    .read_field_in_entity::<u32>(
                                        entity as usize,
                                        rvas.ped_entity_id as usize,
                                    )
                                    .unwrap_or(0),
                                None => veh_read::<u32>((entity + rvas.ped_entity_id) as usize)
                                    .unwrap_or(0),
                            }
                        } else {
                            0
                        };
                        self.mark_copy_spawned(net_id, entity, ent_id, path, now);
                        self.log_info(
                            ctx.logger,
                            format!(
                                "[sync_vehicles] spawned copy immediately net_id={net_id:#x} model={model:#x} entity={entity:#x} via {path:?}"
                            ),
                        );
                    }
                    SpawnResult::Failed {
                        reason,
                        diagnostics,
                        ..
                    } => {
                        self.record_spawn_refusal(
                            net_id,
                            model,
                            reason,
                            diagnostics.as_ref(),
                            ctx.logger,
                        );
                        if let Some(rv) = self.remotes.get_mut(&net_id) {
                            rv.lifecycle = CopyLifecycle::RespawnWait {
                                until: now + RESPAWN_RETRY_DELAY,
                            };
                        }
                    }
                }
            }
        } else if self
            .remotes
            .values()
            .any(|rv| matches!(rv.lifecycle, CopyLifecycle::NeedsSpawn))
        {
            ctx.budget.record_deferred();
        }
    }

    /// Scripted passenger-entry helper for actively-driven remote vehicle copies.
    ///
    /// When the local player presses Enter (`F` / controller `Y` / `Triangle`) on foot near a
    /// remotely-driven copy, GTA VI can refuse native passenger entry if either the local player
    /// or the remote driver copy uses a non-story ped model (see
    /// `docs/research/mp2/passenger-models.md`). This helper seats the local player directly into
    /// the first free passenger seat via [`warp_ped_into_vehicle_seat_raw`] on the first press for
    /// non-story models / aircraft, or on a double-press within [`PASSENGER_DOUBLE_PRESS_WINDOW`]
    /// for story-to-story ground vehicles (preserving native climb-in animations on single press).
    #[allow(clippy::too_many_arguments)]
    fn step_passenger_entry_game(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        local_ped: u64,
        local_pos: [f32; 3],
        local_veh: u64,
        now: Instant,
        logger: Option<&LogHandle>,
    ) {
        let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
        let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);

        // 1. Advance any pending multi-tick passenger warp confirmation.
        if let Some(mut pw) = self.pending_passenger_warp {
            let veh_live = match veh_slab {
                Some(s) => s.slot_if_live(pw.veh_entity as usize, None).is_some(),
                None => (pw.veh_entity as usize) >= USER_MIN_ADDR,
            };
            let after_seats = if veh_live && local_ped != 0 {
                Some(read_vehicle_seats(
                    gt,
                    base,
                    rvas,
                    veh_slab,
                    ped_slab,
                    pw.veh_entity,
                ))
            } else {
                None
            };
            let readback_seat = after_seats.and_then(|s| s.seat_of_ped(local_ped));
            let seat0_desc = describe_seat0_occupant(
                after_seats.and_then(|s| s.driver),
                local_ped,
                pw.remote_driver_ped,
            );

            if let Some(actual_seat) = readback_seat
                && actual_seat >= 1
            {
                self.last_assisted_passenger = Some((pw.net_id, pw.veh_entity, actual_seat, now));
                self.last_effective_local_seat = Some(actual_seat);
                world::with_world(|w| {
                    w.local_vehicle = Some((pw.net_id, actual_seat));
                    w.local_vehicle_entity = pw.veh_entity;
                });
                self.log_info(
                    logger,
                    format!(
                        "[sync_vehicles] passenger entry assist confirmed: net_id={:#x} seat_count_source={} chosen_seat={} (raw={}, driver_raw={}) readback_seat=Some({actual_seat}) seat0_after={seat0_desc} entity={:#x}",
                        pw.net_id,
                        pw.seat_count_source.as_str(),
                        pw.logical_seat,
                        pw.raw_seat,
                        pw.driver_seat_raw,
                        pw.veh_entity
                    ),
                );
                self.pending_passenger_warp = None;
            } else if readback_seat == Some(0) {
                // Never leave the passenger in seat 0: re-warp to passenger raw_seat immediately.
                let ok = warp_ped_into_passenger_seat_raw(
                    gt,
                    base,
                    rvas,
                    veh_slab,
                    local_ped,
                    pw.veh_entity,
                    pw.raw_seat,
                );
                let retry_seats =
                    read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, pw.veh_entity);
                let after_seat = retry_seats.seat_of_ped(local_ped);
                let after_seat0 =
                    describe_seat0_occupant(retry_seats.driver, local_ped, pw.remote_driver_ped);
                let safe_seat = after_seat.filter(|&s| s >= 1).unwrap_or(pw.logical_seat).max(1);
                self.last_assisted_passenger = Some((pw.net_id, pw.veh_entity, safe_seat, now));
                self.last_effective_local_seat = Some(safe_seat);
                world::with_world(|w| {
                    w.local_vehicle = Some((pw.net_id, safe_seat));
                    w.local_vehicle_entity = pw.veh_entity;
                });
                self.log_warn(
                    logger,
                    format!(
                        "[sync_vehicles] passenger entry assist readback hit seat 0: net_id={:#x} seat_count_source={} retrying chosen_seat={} (raw={}, driver_raw={}) after_readback={after_seat:?} seat0_after={after_seat0} warp_ok={ok}",
                        pw.net_id,
                        pw.seat_count_source.as_str(),
                        pw.logical_seat,
                        pw.raw_seat,
                        pw.driver_seat_raw
                    ),
                );
                pw.retries_left = pw.retries_left.saturating_sub(1);
                self.pending_passenger_warp = if after_seat.is_some_and(|s| s >= 1) {
                    None
                } else {
                    (pw.retries_left > 0).then_some(pw)
                };
            } else if local_veh != 0 && local_veh != pw.veh_entity {
                self.log_info(
                    logger,
                    format!(
                        "[sync_vehicles] passenger entry assist cancelled: local entered other veh {local_veh:#x} (target={:#x} net_id={:#x})",
                        pw.veh_entity, pw.net_id
                    ),
                );
                self.pending_passenger_warp = None;
            } else if local_veh == pw.veh_entity {
                // Already inside the target vehicle while seat-list readback settles: do NOT
                // spam `clear_ped_tasks` again; keep `world.local_vehicle` on the passenger seat.
                self.last_assisted_passenger =
                    Some((pw.net_id, pw.veh_entity, pw.logical_seat, now));
                self.last_effective_local_seat = Some(pw.logical_seat);
                world::with_world(|w| {
                    w.local_vehicle = Some((pw.net_id, pw.logical_seat));
                    w.local_vehicle_entity = pw.veh_entity;
                });
                pw.retries_left = pw.retries_left.saturating_sub(1);
                if pw.retries_left == 0 {
                    self.log_info(
                        logger,
                        format!(
                            "[sync_vehicles] passenger entry assist settled in veh: net_id={:#x} seat_count_source={} chosen_seat={} (raw={}, driver_raw={}) readback_seat=None seat0_after={seat0_desc} entity={:#x}",
                            pw.net_id,
                            pw.seat_count_source.as_str(),
                            pw.logical_seat,
                            pw.raw_seat,
                            pw.driver_seat_raw,
                            pw.veh_entity
                        ),
                    );
                    self.pending_passenger_warp = None;
                } else {
                    self.pending_passenger_warp = Some(pw);
                }
            } else if local_ped == 0 || !veh_live || pw.retries_left == 0 {
                self.log_info(
                    logger,
                    format!(
                        "[sync_vehicles] passenger entry assist ended without seating: net_id={:#x} seat_count_source={} chosen_seat={} (raw={}, driver_raw={}) readback_seat={readback_seat:?} seat0_after={seat0_desc} veh_live={veh_live}",
                        pw.net_id,
                        pw.seat_count_source.as_str(),
                        pw.logical_seat,
                        pw.raw_seat,
                        pw.driver_seat_raw
                    ),
                );
                self.pending_passenger_warp = None;
            } else {
                let ok = warp_ped_into_passenger_seat_raw(
                    gt,
                    base,
                    rvas,
                    veh_slab,
                    local_ped,
                    pw.veh_entity,
                    pw.raw_seat,
                );
                let retry_seats =
                    read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, pw.veh_entity);
                let after_seat = retry_seats.seat_of_ped(local_ped);
                let after_seat0 =
                    describe_seat0_occupant(retry_seats.driver, local_ped, pw.remote_driver_ped);
                pw.retries_left = pw.retries_left.saturating_sub(1);
                if let Some(s) = after_seat
                    && s >= 1
                {
                    self.last_assisted_passenger = Some((pw.net_id, pw.veh_entity, s, now));
                    self.last_effective_local_seat = Some(s);
                    world::with_world(|w| {
                        w.local_vehicle = Some((pw.net_id, s));
                        w.local_vehicle_entity = pw.veh_entity;
                    });
                    self.log_info(
                        logger,
                        format!(
                            "[sync_vehicles] passenger entry assist confirmed on retry: net_id={:#x} seat_count_source={} chosen_seat={} (raw={}, driver_raw={}) readback_seat=Some({s}) seat0_after={after_seat0} warp_ok={ok} entity={:#x}",
                            pw.net_id,
                            pw.seat_count_source.as_str(),
                            pw.logical_seat,
                            pw.raw_seat,
                            pw.driver_seat_raw,
                            pw.veh_entity
                        ),
                    );
                    self.pending_passenger_warp = None;
                } else {
                    self.pending_passenger_warp = (pw.retries_left > 0).then_some(pw);
                }
            }
        }

        // 2. Track rising edge of Enter Vehicle (`F` / `Y` / `Triangle`) even while seated so
        //    holding the exit key never triggers an accidental immediate re-entry.
        let down = enter_vehicle_button_down();
        let rising = down && !self.enter_was_down;
        self.enter_was_down = down;

        if local_veh != 0 {
            self.last_enter_press = None;
            return;
        }
        if !rising || local_ped == 0 || base == 0 {
            return;
        }

        // 3. Find the nearest live remotely-driven vehicle copy within proximity radius.
        let mut best: Option<(u32, u64, u16, VehicleClass, f32)> = None;
        for (&net_id, rv) in &self.remotes {
            let ent = rv.lifecycle.live_entity();
            if ent == 0 {
                continue;
            }
            let Some(latest) = rv.buffer.latest() else {
                continue;
            };
            let pos = match veh_slab {
                Some(s) => read_position_in_slab(s, ent as usize, rvas)
                    .or_else(|| read_position_veh(ent as usize, rvas))
                    .unwrap_or(latest.state.pos),
                None => read_position_veh(ent as usize, rvas).unwrap_or(latest.state.pos),
            };
            let dx = local_pos[0] - pos[0];
            let dy = local_pos[1] - pos[1];
            let dz = local_pos[2] - pos[2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            if dist > passenger_entry_radius_m(latest.state.class) {
                continue;
            }
            if best.is_none_or(|b| dist < b.4) {
                best = Some((net_id, ent, rv.owner_id, latest.state.class, dist));
            }
        }

        let Some((net_id, ent, owner_id, class, dist)) = best else {
            return;
        };

        // 4. Only assist passenger entry when another player is actually driving this copy
        //    (never hijack Enter on an empty/parked copy the local player wants to take over).
        let seats = read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, ent);
        let owner_driving = self
            .remote_player_driving
            .get(&owner_id)
            .copied()
            .flatten()
            == Some(net_id);
        let driver_ped = seats.driver.filter(|&d| d != 0 && d != local_ped);
        if driver_ped.is_none() && !owner_driving {
            return;
        }

        // Ensure the remote driver copy holds exclusive-driver protection on seat 0 right now
        // so GTA VI's native `CTaskEnterVehicle` (`0x03851309`) can never jack or take seat 0.
        let mut excl_active =
            read_vehicle_exclusive_driver_raw(gt, base, rvas, veh_slab, ent).is_some();
        if !excl_active
            && let Some(drv) = driver_ped
        {
            excl_active = set_vehicle_exclusive_driver(gt, base, rvas, veh_slab, ent, drv);
        }

        let Some((logical_seat, raw_seat)) = seats.first_free_passenger_seat_raw() else {
            // Vehicle genuinely has no free passenger seat (e.g. 1-seater or full): clear any
            // native enter/jack task on the local ped so native entry cannot disturb seat 0.
            let fn_clear = if rvas.get_raw("clear_ped_tasks") == Some(0) {
                0
            } else {
                rvas.get("clear_ped_tasks").unwrap_or(RVA_CLEAR_PED_TASKS)
            };
            if fn_clear != 0
                && let Some(ph) = get_script_handle(gt, base, rvas, local_ped)
            {
                // SAFETY: verified `TASK::CLEAR_PED_TASKS(*const ScriptHandle, u8)` (`0x044F_7490`).
                let clear: extern "system" fn(*const ScriptHandle, u8) =
                    unsafe { core::mem::transmute((base + fn_clear) as usize) };
                clear(&ph, 0);
            }
            let after_seats = read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, ent);
            let seat0_after =
                describe_seat0_occupant(after_seats.driver, local_ped, driver_ped);
            self.log_info(
                logger,
                format!(
                    "[sync_vehicles] passenger entry assist skipped: net_id={net_id:#x} no free passenger seat (seat_count_source={}, max_seats={}, driver_raw={}, chosen_seat=none, seat0_after={seat0_after}, excl_driver={excl_active})",
                    seats.seat_count_source.as_str(),
                    seats.max_seats,
                    seats.driver_seat_raw,
                ),
            );
            return;
        };

        let local_model = read_entity_model_hash64(local_ped, ped_slab, rvas);
        let driver_model = driver_ped.map_or(0, |d| read_entity_model_hash64(d, ped_slab, rvas));
        let local_is_story = is_story_protagonist_model(local_model, rvas);
        let driver_is_story =
            driver_ped.is_some() && is_story_protagonist_model(driver_model, rvas);
        let second_press = is_passenger_double_press(self.last_enter_press, net_id, now);

        if decide_passenger_entry(local_is_story, driver_is_story, class, second_press) {
            self.last_enter_press = None;
            let ok = warp_ped_into_passenger_seat_raw(
                gt,
                base,
                rvas,
                veh_slab,
                local_ped,
                ent,
                raw_seat,
            );
            let after_seats = read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, ent);
            let readback_seat = after_seats.seat_of_ped(local_ped);
            let seat0_after =
                describe_seat0_occupant(after_seats.driver, local_ped, driver_ped);
            let readback_cur_veh = if rvas.current_vehicle != 0 {
                base.checked_add(rvas.current_vehicle)
                    .and_then(|a| veh_read::<u64>(a as usize))
                    .filter(|&v| (v as usize) >= USER_MIN_ADDR)
                    .unwrap_or(0)
            } else {
                0
            };

            if let Some(s) = readback_seat
                && s >= 1
            {
                // Confirmed immediately on tick 0: publish `world.local_vehicle` right now so
                // `PlayerSyncModule` on this same tick sends `(net_id, seat >= 1)` with zero lag!
                self.last_assisted_passenger = Some((net_id, ent, s, now));
                self.last_effective_local_seat = Some(s);
                world::with_world(|w| {
                    w.local_vehicle = Some((net_id, s));
                    w.local_vehicle_entity = ent;
                });
                self.pending_passenger_warp = None;
            } else if ok {
                if readback_cur_veh == ent {
                    self.last_assisted_passenger = Some((net_id, ent, logical_seat, now));
                    self.last_effective_local_seat = Some(logical_seat);
                    world::with_world(|w| {
                        w.local_vehicle = Some((net_id, logical_seat));
                        w.local_vehicle_entity = ent;
                    });
                }
                self.pending_passenger_warp = Some(PendingPassengerWarp {
                    net_id,
                    veh_entity: ent,
                    raw_seat,
                    logical_seat,
                    driver_seat_raw: seats.driver_seat_raw,
                    seat_count_source: seats.seat_count_source,
                    remote_driver_ped: driver_ped,
                    retries_left: PASSENGER_WARP_RETRY_TICKS,
                });
            }

            self.log_info(
                logger,
                format!(
                    "[sync_vehicles] passenger entry assist: net_id={net_id:#x} seat_count_source={} max_seats={} chosen_seat={logical_seat} (raw={raw_seat}, driver_raw={}) readback_seat={readback_seat:?} seat0_after={seat0_after} excl_driver={excl_active} readback_veh={readback_cur_veh:#x} target_veh={ent:#x} local_model={local_model:#x} (story={local_is_story}) driver_model={driver_model:#x} (story={driver_is_story}) class={class:?} dist={dist:.1}m warp_ok={ok}",
                    seats.seat_count_source.as_str(),
                    seats.max_seats,
                    seats.driver_seat_raw
                ),
            );
        } else {
            self.last_enter_press = Some((net_id, now));
        }
    }

    fn maybe_log_diag_summary(&mut self, now: Instant, logger: Option<&LogHandle>) {
        let due = self
            .last_diag_log_at
            .is_none_or(|t| now.saturating_duration_since(t) >= DIAG_LOG_INTERVAL);
        if !due {
            return;
        }
        self.last_diag_log_at = Some(now);
        if self.counters == self.last_diag_snapshot {
            return;
        }
        self.last_diag_snapshot = self.counters;
        let c = self.counters;
        let live_copies = self
            .remotes
            .values()
            .filter(|r| r.lifecycle.live_entity() != 0)
            .count();
        self.log_info(
            logger,
            format!(
                "[sync_vehicles] copies={}/{} in={} (drop={}) out={} snaps={} spawns={} fallback={} refusals={} releases={} respawns={} takeovers={} radio(tx={},rx={}) looks(tx={},rx={},ok={},fail={})",
                live_copies,
                self.remotes.len(),
                c.states_in,
                c.states_in_dropped,
                c.states_out,
                c.snaps,
                c.spawns,
                c.fallback_spawns,
                c.refusals,
                c.releases,
                c.respawns,
                c.takeovers,
                c.radio_sent,
                c.radio_applied,
                c.looks_sent,
                c.looks_in,
                c.looks_applied,
                c.looks_failed,
            ),
        );
    }

    fn clear_world_vehicle_fields() {
        world::with_world(|w| {
            w.vehicle_copies.clear();
            w.local_vehicle = None;
            w.local_vehicle_entity = 0;
        });
    }
}

impl SyncModule for VehiclesModule {
    fn name(&self) -> &'static str {
        "vehicles"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, info: &SessionStartInfo) {
        self.local_player_id = info.local_player_id;
        self.vehicle_tick_hz = if info.vehicle_tick_hz == 0 {
            DEFAULT_VEHICLE_TICK_HZ
        } else {
            info.vehicle_tick_hz
        };
        self.radio_enabled =
            info.negotiated_caps == 0 || (info.negotiated_caps & caps::VEHICLE_RADIO) != 0;
        self.looks_enabled = (info.negotiated_caps & caps::VEHICLE_LOOKS) != 0;
        self.session_epoch = Instant::now();
        self.next_counter = 1;
        self.local_entity_ids.clear();
        self.local_doors_open.clear();
        self.active_driver = None;
        self.post_exit_grace = None;
        self.post_exit_cached_veh = 0;
        self.post_exit_cached_handle = None;
        self.last_send_at = None;
        self.local_cached_veh = 0;
        self.local_cached_handle = None;
        self.local_radio_tracker.reset();
        self.local_looks_tracker.reset();
        self.local_lights_stabilizer.reset();
        self.local_lights_log.reset();
        self.local_doors_log.reset();
        self.enter_was_down = false;
        self.last_enter_press = None;
        self.pending_passenger_warp = None;
        self.last_assisted_passenger = None;
        self.last_seat0_rescue_at = None;
        self.last_effective_local_seat = None;
        self.remotes.clear();
        self.pending_vehicle_looks.clear();
        self.known_remote_copies.clear();
        self.remote_player_driving.clear();
        self.pending_releases.clear();
        self.radio.reset();
        self.counters = VehicleSyncCounters::default();
        self.last_diag_log_at = None;
        self.last_diag_snapshot = VehicleSyncCounters::default();
        self.last_rtt_ms = 0;
        self.last_local_vehicle_entity = 0;
        Self::clear_world_vehicle_fields();

        self.log_info(
            None,
            format!(
                "[sync_vehicles] session started (local_id={}, tick_hz={}, radio={}, looks={})",
                self.local_player_id, self.vehicle_tick_hz, self.radio_enabled, self.looks_enabled
            ),
        );
    }

    fn on_session_end(&mut self, reason: &str) {
        self.local_spawner.reset();
        // Queue all live remote copies for release.
        let remotes = core::mem::take(&mut self.remotes);
        for (_, rv) in remotes {
            self.queue_remote_release(&rv);
        }

        // If we are on the game thread with valid base/RVAs, release every live copy and clear
        // all async spawner state right now so zero `POPTYPE_MISSION = 7` vehicles leak!
        let on_game_thread = self.game_thread_id == Some(std::thread::current().id())
            && self.last_title_base != 0;
        if on_game_thread && let Some(rvas) = self.last_rvas.clone() {
            // SAFETY: verified current thread equals the exact `GameThread` captured in `on_tick`.
            let gt = unsafe { GameThread::assert_current_thread() };
            self.pools.refresh_frame(self.last_title_base, &rvas);
            let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
            let local_cur =
                (self.last_local_vehicle_entity != 0).then_some(self.last_local_vehicle_entity);
            self.drain_pending_releases(
                &gt,
                self.last_title_base,
                &rvas,
                veh_slab.as_ref(),
                local_cur,
            );
            self.spawner
                .clear_all_state(&gt, self.last_title_base, &rvas, veh_slab.as_ref());
        } else {
            self.pending_releases.clear();
        }

        self.local_player_id = 0;
        self.next_counter = 1;
        self.local_entity_ids.clear();
        self.local_doors_open.clear();
        self.active_driver = None;
        self.post_exit_grace = None;
        self.post_exit_cached_veh = 0;
        self.post_exit_cached_handle = None;
        self.last_send_at = None;
        self.local_cached_veh = 0;
        self.local_cached_handle = None;
        self.local_radio_tracker.reset();
        self.local_looks_tracker.reset();
        self.local_lights_stabilizer.reset();
        self.local_lights_log.reset();
        self.local_doors_log.reset();
        self.enter_was_down = false;
        self.last_enter_press = None;
        self.pending_passenger_warp = None;
        self.last_assisted_passenger = None;
        self.last_seat0_rescue_at = None;
        self.last_effective_local_seat = None;
        self.known_remote_copies.clear();
        self.pending_vehicle_looks.clear();
        self.remote_player_driving.clear();
        self.radio.reset();
        self.last_local_vehicle_entity = 0;
        Self::clear_world_vehicle_fields();

        self.log_info(
            None,
            format!(
                "[sync_vehicles] session ended ({reason}); total releases={}",
                self.counters.releases
            ),
        );
    }

    fn on_message(&mut self, msg: &InboundMsg) {
        match msg {
            InboundMsg::VehicleState {
                seq,
                timestamp_ms,
                state,
            } => {
                let _ = self.on_vehicle_state_at(*seq, *timestamp_ms, *state, Instant::now());
            }
            InboundMsg::PlayerState { msg, .. } => {
                if msg.player_id != 0 && msg.player_id != self.local_player_id {
                    if !msg.state.in_vehicle() {
                        self.remote_player_driving.insert(msg.player_id, None);
                    } else if msg.state.vehicle_net_id != 0 {
                        let driving = (msg.state.seat == 0).then_some(msg.state.vehicle_net_id);
                        self.remote_player_driving.insert(msg.player_id, driving);
                        if let Some(driven_id) = driving
                            && self.post_exit_grace.is_some_and(|g| g.net_id == driven_id)
                        {
                            self.stop_post_exit_grace(PostExitStopReason::TakenOverByPeer, None);
                        }
                    }
                }
            }
            InboundMsg::ReliableEvent(ev) => {
                if let EventPayload::VehicleLooks(ref vlooks) = ev.payload {
                    let _ = self.on_vehicle_looks_at(ev.sender_id, vlooks.clone());
                }
            }
            _ => {}
        }
    }

    fn on_roster_change(&mut self, change: &RosterChange, _roster: &[RosterPlayer]) {
        match *change {
            RosterChange::Joined { player_id, .. } => {
                if self.looks_enabled && player_id != 0 && player_id != self.local_player_id {
                    self.local_looks_tracker.on_newcomer_joined(Instant::now());
                }
            }
            RosterChange::Left { player_id, .. } => {
                self.remote_player_driving.remove(&player_id);
                self.pending_vehicle_looks
                    .retain(|_, (owner, _)| *owner != player_id);
                let departing: Vec<u32> = self
                    .remotes
                    .iter()
                    .filter(|(_, rv)| rv.owner_id == player_id)
                    .map(|(&id, _)| id)
                    .collect();
                for net_id in departing {
                    if let Some(rv) = self.remotes.remove(&net_id) {
                        self.queue_remote_release(&rv);
                        self.log_info(
                            None,
                            format!(
                                "[sync_vehicles] releasing net_id={net_id:#x} because owner={player_id} left"
                            ),
                        );
                    }
                    world::with_world(|w| {
                        w.vehicle_copies.remove(&net_id);
                    });
                }
            }
            _ => {}
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        self.last_rtt_ms = ctx.session.rtt_ms.unwrap_or(self.last_rtt_ms);

        // Expire 10 s silent remote vehicles (works identically in-game and headless).
        let _ = self.expire_timed_out_remotes(ctx.now, ctx.logger);

        if let Some(gt) = ctx.game {
            self.game_thread_id = Some(std::thread::current().id());
            self.last_title_base = ctx.title_base;
            if self.last_rvas.is_none() && ctx.rvas.loaded {
                self.last_rvas = Some(ctx.rvas.clone());
            }

            // Refresh zero-syscall Tier 1 pool slabs (1 pointer check per pool).
            self.pools.refresh_frame(ctx.title_base, ctx.rvas);

            // Drain completed async/cheat spawns.
            self.poll_spawns_game(gt, ctx.title_base, ctx.rvas, ctx.now, ctx.logger);
            {
                let veh_slab = self.pools.vehicles.as_ref().map(|p| &p.slab);
                self.local_spawner.step(
                    gt,
                    ctx.title_base,
                    ctx.rvas,
                    veh_slab,
                    &mut self.spawner,
                    ctx.now,
                );
            }

            // Read local player vehicle & seat, update `world.local_vehicle`, handle takeover,
            // and send local `VehicleState` at 30 Hz.
            let local_input = self.read_local_game_input(
                gt,
                ctx.title_base,
                ctx.rvas,
                ctx.now,
                ctx.session.clock_offset_ms,
                ctx.logger,
            );
            let veh_slab = self.pools.vehicles.as_ref().map(|p| p.slab);
            self.step_local_input(
                &local_input,
                ctx.outbound,
                ctx.now,
                ctx.session.clock_offset_ms,
                Some((gt, ctx.title_base, ctx.rvas, veh_slab.as_ref())),
                ctx.logger,
            );

            // Drive remote copies, apply radio, and process P2 despawns + 1 spawn/frame.
            self.step_remote_copies_game(
                gt,
                ctx,
                local_input.local_pos,
                local_input.vehicle_entity,
                self.last_effective_local_seat.or(local_input.seat),
            );

            // Assist passenger entry on Enter (F / Y) for non-story models, aircraft, or double-press.
            self.step_passenger_entry_game(
                gt,
                ctx.title_base,
                ctx.rvas,
                local_input.local_ped,
                local_input.local_pos,
                local_input.vehicle_entity,
                ctx.now,
                ctx.logger,
            );
        }

        if ctx.budget.allow_p1() {
            self.maybe_log_diag_summary(ctx.now, ctx.logger);
        }
    }
}

// ---------------------------------------------------------------------------
// Zero-syscall ped model reader & Enter-Vehicle (F / Y / Triangle) button probe
// ---------------------------------------------------------------------------

/// Reads `[[CEntity + entity_model_info_off] + model_info_hash64_off]` via Tier 1/2 reads.
#[inline]
fn read_entity_model_hash64(ent: u64, slab: Option<&PoolSlab>, rvas: &RvaTable) -> u64 {
    let ent_u = ent as usize;
    if ent_u < USER_MIN_ADDR {
        return 0;
    }
    let mi_off = rvas.entity_model_info_off as usize;
    let mi = match slab {
        Some(s) => s.read_field_in_entity::<u64>(ent_u, mi_off),
        None => ent_u.checked_add(mi_off).and_then(veh_read::<u64>),
    }
    .unwrap_or(0) as usize;
    if mi < USER_MIN_ADDR {
        return 0;
    }
    mi.checked_add(rvas.model_info_hash64_off as usize)
        .and_then(veh_read::<u64>)
        .unwrap_or(0)
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct VehXInputGamepad {
    w_buttons: u16,
    b_left_trigger: u8,
    b_right_trigger: u8,
    s_thumb_lx: i16,
    s_thumb_ly: i16,
    s_thumb_rx: i16,
    s_thumb_ry: i16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct VehXInputState {
    dw_packet_number: u32,
    gamepad: VehXInputGamepad,
}

type VehXInputGetStateFn = unsafe extern "system" fn(u32, *mut VehXInputState) -> u32;

fn resolve_xinput_get_state() -> Option<VehXInputGetStateFn> {
    static FN: OnceLock<Option<VehXInputGetStateFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        use windows_sys::Win32::System::LibraryLoader::{
            GetModuleHandleA, GetProcAddress, LoadLibraryA,
        };
        const DLLS: [&[u8]; 3] = [
            b"xinput1_4.dll\0",
            b"xinput9_1_0.dll\0",
            b"xinput1_3.dll\0",
        ];
        for dll in DLLS {
            let h = GetModuleHandleA(dll.as_ptr());
            if !h.is_null()
                && let Some(p) = GetProcAddress(h, b"XInputGetState\0".as_ptr())
            {
                return Some(core::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    VehXInputGetStateFn,
                >(p));
            }
        }
        for dll in DLLS {
            let h = LoadLibraryA(dll.as_ptr());
            if !h.is_null()
                && let Some(p) = GetProcAddress(h, b"XInputGetState\0".as_ptr())
            {
                return Some(core::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    VehXInputGetStateFn,
                >(p));
            }
        }
        None
    })
}

fn xinput_y_down() -> bool {
    const XINPUT_GAMEPAD_Y: u16 = 0x8000;
    let Some(f) = resolve_xinput_get_state() else {
        return false;
    };
    let mut state = VehXInputState::default();
    for slot in 0..4u32 {
        if unsafe { f(slot, &mut state) } == 0 && (state.gamepad.w_buttons & XINPUT_GAMEPAD_Y) != 0
        {
            return true;
        }
    }
    false
}

/// Returns `true` when the Enter Vehicle key/button (`F` on keyboard, `Y` / `Triangle` on
/// LarpCity shared page, VODKA PlayStation HID, or XInput) is currently held while the game
/// window is focused and neither the MP menu nor chat input is capturing controls.
fn enter_vehicle_button_down() -> bool {
    const VK_F: i32 = 0x46;
    const LARP_OR_PS_BTN_Y: u32 = 0x0020;

    if !crate::input::foreground_is_our_process() {
        return false;
    }
    if crate::input::MP_INPUT_STATE
        .block_menu_nav
        .load(Ordering::Acquire)
        || crate::input::MP_INPUT_STATE
            .block_full_keyboard
            .load(Ordering::Acquire)
    {
        return false;
    }
    if crate::input::key_down(VK_F) {
        return true;
    }
    if let Ok(hub) = gottwoapples_hookhub::HookHub::attach_or_create()
        && hub
            .larp_read_buttons()
            .is_some_and(|b| (b & LARP_OR_PS_BTN_Y) != 0)
    {
        return true;
    }
    if gottwoapples_hookhub::input::ps_hid_read_buttons(2500)
        .is_some_and(|b| (b & LARP_OR_PS_BTN_Y) != 0)
    {
        return true;
    }
    xinput_y_down()
}

// ---------------------------------------------------------------------------
// Headless unit & end-to-end tests (`game: None`)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU16, Ordering};

    use gottwoapples_game::budget::FrameBudget;
    use gottwoapples_game::entity::EntityTransform;
    use gottwoapples_mp_proto::{
        ByeReason, PlayerState, PlayerStateMsg, RADIO_ENABLED, RADIO_HAS_TRACK, pflag,
    };
    use gottwoapples_mp_server::{Config as ServerConfig, start as start_server};
    use tempfile::tempdir;

    use crate::driver::SessionDriver;
    use crate::net::{NetClient, NetConfig, NetQueues, OutboundState};
    use crate::session::{SessionSnapshot, SessionState, parse_join_target};
    use crate::sync::SyncRegistry;

    static VEH_TEST_PORT_CURSOR: AtomicU16 = AtomicU16::new(10);

    /// Allocates a test port strictly inside `HANGAR_PORT_BASE..HANGAR_PORT_BASE + HANGAR_PORT_COUNT`.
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
        let offset = VEH_TEST_PORT_CURSOR.fetch_add(1, Ordering::Relaxed) % count;
        base + offset
    }

    fn start_info(local_id: u16) -> SessionStartInfo {
        SessionStartInfo {
            local_player_id: local_id,
            local_player_name: format!("Player{local_id}"),
            server_name: "TestLobby".into(),
            host_name: "Player1".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: caps::ALL_V3,
            is_hosting: local_id == 1,
        }
    }

    fn sample_snapshot(entity: u64, model: u64, class: GameVehicleClass) -> VehicleSnapshot {
        let controls = if class.is_road_or_bike() {
            GameVehicleControls::Driver(GameDriverInputs {
                steer: -0.25,
                throttle: 0.9,
                brake: 0.0,
                handbrake: false,
            })
        } else {
            GameVehicleControls::None
        };
        VehicleSnapshot {
            entity,
            entity_id: (entity as u32) | 0x4_0000,
            model,
            class,
            transform: EntityTransform {
                right: [1.0, 0.0, 0.0],
                forward: [0.0, 1.0, 0.0],
                up: [0.0, 0.0, 1.0],
                pos: [100.0, 200.0, 25.0],
            },
            rot: [0.0, 0.0, 0.0, 1.0],
            lin_vel: [55.5, 0.0, 0.0], // ~200 km/h
            lin_vel_valid: true,
            ang_vel: [0.0, 0.0, 0.15],
            ang_vel_valid: true,
            flags: vflag::ENGINE_ON | vflag::LIGHTS,
            siren_state: 0,
            health: 950,
            controls,
            ..VehicleSnapshot::default()
        }
    }

    fn sample_remote_state(net_id: u32, owner_id: u16, model: u64) -> VehicleState {
        VehicleState {
            net_id,
            owner_id,
            model,
            class: VehicleClass::Wheeled,
            pos: [50.0, -80.0, 12.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            lin_vel: [40.0, 10.0, 0.0],
            ang_vel: [0.0, 0.0, 0.05],
            flags: vflag::ENGINE_ON,
            siren_state: 0,
            health: 1000,
            controls: VehicleControls::Driver(DriverInputs {
                steer: 0.1,
                throttle: 0.8,
                brake: 0.0,
                handbrake: false,
            }),
            radio: None,
            doors_open: 0,
        }
    }

    #[test]
    fn net_id_assignment_stability_30hz_cadence_and_stop_on_exit() {
        world::clear();
        let mut module = VehiclesModule::new(None);
        module.on_session_start(&start_info(3));

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let t0 = Instant::now();

        let veh_a = 0x1000_0000u64;
        let model_a = 0xAAAA_BBBB_CCCC_DDDDu64;
        let drv_a = LocalVehicleInput {
            local_ped: 0x2000_0000,
            local_pos: [100.0, 200.0, 25.0],
            vehicle_entity: veh_a,
            seat: Some(0),
            snapshot: Some(sample_snapshot(veh_a, model_a, GameVehicleClass::Road)),
            radio: None,
            ..LocalVehicleInput::default()
        };

        // 1. Entering car A as driver assigns `(3 << 16) | 1` and sends immediately.
        module.step_local_input(&drv_a, &outbound, t0, 0, None, None);
        let expected_id_a = (3u32 << 16) | 1;
        assert_eq!(module.active_driver_net_id(), Some(expected_id_a));
        assert_eq!(queues.outbound_states.len(), 1);
        world::with_world(|w| {
            assert_eq!(w.local_vehicle, Some((expected_id_a, 0)));
            assert_eq!(w.local_vehicle_entity, veh_a);
        });

        // 2. 16 ms later (< 33.3 ms @ 30 Hz): stable net id, does NOT over-send.
        module.step_local_input(
            &drv_a,
            &outbound,
            t0 + Duration::from_millis(16),
            0,
            None,
            None,
        );
        assert_eq!(queues.outbound_states.len(), 1);

        // 3. 35 ms later (>= 33.3 ms @ 30 Hz): sends second packet with SAME net id.
        module.step_local_input(
            &drv_a,
            &outbound,
            t0 + Duration::from_millis(35),
            0,
            None,
            None,
        );
        assert_eq!(queues.outbound_states.len(), 2);

        // 4. Leave driver seat (on foot) -> stops sending and clears `world.local_vehicle`.
        let on_foot = LocalVehicleInput::default();
        module.step_local_input(
            &on_foot,
            &outbound,
            t0 + Duration::from_millis(100),
            0,
            None,
            None,
        );
        assert_eq!(module.active_driver_net_id(), None);
        assert_eq!(queues.outbound_states.len(), 2);
        world::with_world(|w| {
            assert_eq!(w.local_vehicle, None);
            assert_eq!(w.local_vehicle_entity, 0);
        });

        // 5. Re-entering the SAME car A reuses the SAME stable net id `(3 << 16) | 1`.
        module.step_local_input(
            &drv_a,
            &outbound,
            t0 + Duration::from_millis(200),
            0,
            None,
            None,
        );
        assert_eq!(module.active_driver_net_id(), Some(expected_id_a));
        assert_eq!(queues.outbound_states.len(), 3);

        // 6. Entering a DIFFERENT car B allocates `(3 << 16) | 2`.
        let veh_b = 0x3000_0000u64;
        let drv_b = LocalVehicleInput {
            local_ped: 0x2000_0000,
            local_pos: [110.0, 200.0, 25.0],
            vehicle_entity: veh_b,
            seat: Some(0),
            snapshot: Some(sample_snapshot(veh_b, 0x9999_8888, GameVehicleClass::Bike)),
            radio: None,
            ..LocalVehicleInput::default()
        };
        module.step_local_input(
            &drv_b,
            &outbound,
            t0 + Duration::from_millis(210),
            0,
            None,
            None,
        );
        let expected_id_b = (3u32 << 16) | 2;
        assert_eq!(module.active_driver_net_id(), Some(expected_id_b));
        assert_eq!(queues.outbound_states.len(), 4);

        let mut drained = Vec::new();
        queues.outbound_states.drain_into(&mut drained, 8);
        let net_ids: Vec<u32> = drained
            .into_iter()
            .map(|s| match s {
                OutboundState::VehicleState(v) => {
                    assert_eq!(v.owner_id, 3);
                    v.net_id
                }
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            net_ids,
            vec![expected_id_a, expected_id_a, expected_id_a, expected_id_b]
        );
    }

    #[test]
    fn takeover_rules_local_takeover_and_remote_last_driver_wins() {
        world::clear();
        let mut module = VehiclesModule::new(None);
        module.on_session_start(&start_info(1));

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let t0 = Instant::now();

        let remote_net_id = (2u32 << 16) | 1;
        let copy_ent = 0x5000_0000u64;
        let model = 0x1122_3344_5566_7788u64;

        // Remote player 2 drives `remote_net_id`; copy is spawned.
        assert!(module.on_vehicle_state_at(1, 100, sample_remote_state(remote_net_id, 2, model), t0));
        assert!(module.mark_copy_spawned(remote_net_id, copy_ent, 0x1234, SpawnPath::AsyncCreate, t0));

        // Attempt to sit in seat 0 WHILE player 2 is still actively driving (< 350 ms ago):
        // does NOT take over yet and does NOT send.
        let seat0_input = LocalVehicleInput {
            local_ped: 0x2000_0000,
            local_pos: [50.0, -80.0, 12.0],
            vehicle_entity: copy_ent,
            seat: Some(0),
            snapshot: Some(sample_snapshot(copy_ent, model, GameVehicleClass::Road)),
            radio: None,
            ..LocalVehicleInput::default()
        };
        module.step_local_input(
            &seat0_input,
            &outbound,
            t0 + Duration::from_millis(50),
            0,
            None,
            None,
        );
        assert_eq!(module.active_driver_net_id(), None);
        assert_eq!(queues.outbound_states.len(), 0);
        assert_eq!(module.remote_owner(remote_net_id), Some(2));

        // Player 2 exits driver seat (signaled via PlayerState on foot) -> immediate takeover!
        module.on_message(&InboundMsg::PlayerState {
            seq: 10,
            timestamp_ms: 150,
            msg: PlayerStateMsg {
                player_id: 2,
                state: PlayerState {
                    flags: pflag::ON_FOOT,
                    vehicle_net_id: 0,
                    seat: 0,
                    ..PlayerState::default()
                },
            },
        });
        module.step_local_input(
            &seat0_input,
            &outbound,
            t0 + Duration::from_millis(60),
            0,
            None,
            None,
        );
        // Kept the EXACT SAME net id, removed from remote copies, started sending as owner 1!
        assert_eq!(module.active_driver_net_id(), Some(remote_net_id));
        assert_eq!(module.remote_count(), 0);
        assert_eq!(module.counters().takeovers, 1);
        world::with_world(|w| {
            assert!(!w.vehicle_copies.contains_key(&remote_net_id));
            assert_eq!(w.local_vehicle, Some((remote_net_id, 0)));
            assert_eq!(w.local_vehicle_entity, copy_ent);
        });
        assert_eq!(queues.outbound_states.len(), 1);

        // Stale packet from player 2 while WE are actively driving is ignored.
        assert!(!module.on_vehicle_state_at(
            2,
            160,
            sample_remote_state(remote_net_id, 2, model),
            t0 + Duration::from_millis(80),
        ));

        // Now test remote-to-remote last-driver-wins on a third-party observer (player 4).
        let mut observer = VehiclesModule::new(None);
        observer.on_session_start(&start_info(4));
        assert!(observer.on_vehicle_state_at(
            50,
            500,
            sample_remote_state(remote_net_id, 2, model),
            t0
        ));
        assert!(observer.mark_copy_spawned(
            remote_net_id,
            0x6000_0000,
            0x5678,
            SpawnPath::AsyncCreate,
            t0
        ));
        // Player 1 takes over with a fresh seq=1 -> observer switches owner to 1 and keeps copy!
        assert!(observer.on_vehicle_state_at(
            1,
            10,
            sample_remote_state(remote_net_id, 1, model),
            t0 + Duration::from_millis(100),
        ));
        assert_eq!(observer.remote_owner(remote_net_id), Some(1));
        assert_eq!(
            observer
                .remote_lifecycle(remote_net_id)
                .map(|l| l.live_entity()),
            Some(0x6000_0000)
        );
        world::with_world(|w| {
            let vc = w.vehicle_copies.get(&remote_net_id).expect("copy kept");
            assert_eq!(vc.owner_id, 1);
            assert_eq!(vc.entity, 0x6000_0000);
        });
    }

    #[test]
    fn seq_and_timestamp_ordering_drops_old_duplicates_and_self_owned() {
        world::clear();
        let mut module = VehiclesModule::new(None);
        module.on_session_start(&start_info(1));
        let t0 = Instant::now();
        let nid = (2u32 << 16) | 7;
        let model = 0xDEAD_BEEFu64;

        // Ignore packets with our own owner_id.
        assert!(!module.on_vehicle_state_at(1, 100, sample_remote_state(nid, 1, model), t0));
        assert_eq!(module.remote_count(), 0);

        // Accept seq 10 @ 1000 ms.
        assert!(module.on_vehicle_state_at(10, 1000, sample_remote_state(nid, 2, model), t0));
        // Drop older seq 9 @ 966 ms.
        assert!(!module.on_vehicle_state_at(9, 966, sample_remote_state(nid, 2, model), t0));
        // Drop duplicate seq 10 @ 1000 ms.
        assert!(!module.on_vehicle_state_at(10, 1000, sample_remote_state(nid, 2, model), t0));
        // Drop backward timestamp even with newer seq 11 @ 990 ms.
        assert!(!module.on_vehicle_state_at(11, 990, sample_remote_state(nid, 2, model), t0));
        // Accept newer seq 11 @ 1033 ms.
        let mut st11 = sample_remote_state(nid, 2, model);
        st11.pos = [77.0, 88.0, 9.0];
        assert!(module.on_vehicle_state_at(11, 1033, st11, t0 + Duration::from_millis(33)));
        assert_eq!(module.remote_latest_state(nid).unwrap().seq, 11);
        assert_eq!(module.remote_latest_state(nid).unwrap().state.pos, st11.pos);

        // Wrapping u16 seq: advance across half-window (< 0x8000) up to u16::MAX -> 0 -> 1.
        assert!(module.on_vehicle_state_at(
            0x7FFF,
            1500,
            sample_remote_state(nid, 2, model),
            t0 + Duration::from_millis(500)
        ));
        assert!(module.on_vehicle_state_at(
            u16::MAX,
            2000,
            sample_remote_state(nid, 2, model),
            t0 + Duration::from_secs(1)
        ));
        assert!(module.on_vehicle_state_at(
            0,
            2033,
            sample_remote_state(nid, 2, model),
            t0 + Duration::from_millis(1033)
        ));
        assert!(module.on_vehicle_state_at(
            1,
            2066,
            sample_remote_state(nid, 2, model),
            t0 + Duration::from_millis(1066)
        ));
        assert!(!module.on_vehicle_state_at(
            u16::MAX,
            2000,
            sample_remote_state(nid, 2, model),
            t0 + Duration::from_millis(1070)
        ));
        assert_eq!(module.remote_latest_state(nid).unwrap().seq, 1);

        // Verify `sync::modules()` registers `vehicles` (recording under `sync_vehicles`).
        assert!(crate::sync::modules().iter().any(|m| m.name() == "vehicles"));
    }

    #[test]
    fn copy_lifecycle_spawn_once_respawn_and_release_on_timeout_leave_and_session_end() {
        world::clear();
        let mut module = VehiclesModule::new(None);
        module.on_session_start(&start_info(1));
        let t0 = Instant::now();

        let nid_timeout = (2u32 << 16) | 1;
        let nid_leave = (3u32 << 16) | 1;
        let nid_end = (4u32 << 16) | 1;
        let model = 0x1234_5678u64;

        // 1. Register pending copies (`entity == 0` in `world.vehicle_copies`).
        assert!(module.on_vehicle_state_at(
            1,
            100,
            sample_remote_state(nid_timeout, 2, model),
            t0
        ));
        assert!(module.on_vehicle_state_at(1, 100, sample_remote_state(nid_leave, 3, model), t0));
        assert!(module.on_vehicle_state_at(1, 100, sample_remote_state(nid_end, 4, model), t0));

        world::with_world(|w| {
            assert_eq!(w.vehicle_copies.len(), 3);
            assert_eq!(w.vehicle_copies[&nid_timeout].entity, 0);
            assert_eq!(w.vehicle_entity(nid_timeout), None);
        });

        // 2. Spawn once: second spawn for same net id is refused (one copy per net id).
        assert!(module.mark_copy_spawned(
            nid_timeout,
            0xA000_0000,
            10,
            SpawnPath::AsyncCreate,
            t0
        ));
        assert!(!module.mark_copy_spawned(
            nid_timeout,
            0xB000_0000,
            11,
            SpawnPath::CheatFallback,
            t0
        ));
        assert_eq!(module.counters().spawns, 1);
        world::with_world(|w| {
            assert_eq!(w.vehicle_entity(nid_timeout), Some(0xA000_0000));
        });

        // 3. Vanish -> entity resets to 0 and schedules respawn; cheat fallback increments counter.
        module.mark_copy_lost(nid_timeout, t0 + Duration::from_secs(1), false, None);
        assert_eq!(module.counters().respawns, 1);
        world::with_world(|w| {
            assert_eq!(w.vehicle_copies[&nid_timeout].entity, 0);
        });
        assert!(module.mark_copy_spawned(
            nid_timeout,
            0xC000_0000,
            12,
            SpawnPath::CheatFallback,
            t0 + Duration::from_secs(2)
        ));
        assert_eq!(module.counters().fallback_spawns, 1);

        // 4. Owner 3 leaves -> `nid_leave` immediately removed from `world.vehicle_copies`.
        module.on_roster_change(
            &RosterChange::Left {
                player_id: 3,
                name: "P3".into(),
                reason: ByeReason::Leaving,
            },
            &[],
        );
        assert_eq!(module.remote_owner(nid_leave), None);
        world::with_world(|w| {
            assert!(!w.vehicle_copies.contains_key(&nid_leave));
        });

        // 5. Keep `nid_end` fresh, let `nid_timeout` expire after 10 s via `on_tick`.
        let t_late = t0 + Duration::from_secs(11);
        assert!(module.on_vehicle_state_at(
            2,
            11_100,
            sample_remote_state(nid_end, 4, model),
            t_late - Duration::from_millis(50),
        ));
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let mut budget = FrameBudget::start_frame();
        let snap = SessionSnapshot::default();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &snap,
            now: t_late,
            dt_secs: 0.016,
            logger: None,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_owner(nid_timeout), None);
        assert_eq!(module.remote_owner(nid_end), Some(4));
        world::with_world(|w| {
            assert!(!w.vehicle_copies.contains_key(&nid_timeout));
            assert!(w.vehicle_copies.contains_key(&nid_end));
        });

        // 6. Session end clears ALL remaining copies and `world.vehicle_copies`.
        module.on_session_end("Done");
        assert_eq!(module.remote_count(), 0);
        world::with_world(|w| {
            assert!(w.vehicle_copies.is_empty());
            assert_eq!(w.local_vehicle, None);
            assert_eq!(w.local_vehicle_entity, 0);
        });
    }

    #[test]
    fn passenger_in_remote_copy_sets_local_vehicle_without_taking_over() {
        world::clear();
        let mut module = VehiclesModule::new(None);
        module.on_session_start(&start_info(1));
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let t0 = Instant::now();

        let copy_net_id = (2u32 << 16) | 3;
        let copy_ent = 0x7777_0000u64;
        let model = 0x9861_6824_B640_027Au64;

        assert!(module.on_vehicle_state_at(
            1,
            100,
            sample_remote_state(copy_net_id, 2, model),
            t0
        ));
        assert!(module.mark_copy_spawned(copy_net_id, copy_ent, 55, SpawnPath::AsyncCreate, t0));

        // Local player sits in passenger seat 2 of player 2's copy.
        let passenger_input = LocalVehicleInput {
            local_ped: 0x2000_0000,
            local_pos: [50.0, -80.0, 12.0],
            vehicle_entity: copy_ent,
            seat: Some(2),
            snapshot: None,
            radio: None,
            ..LocalVehicleInput::default()
        };
        module.step_local_input(
            &passenger_input,
            &outbound,
            t0 + Duration::from_millis(50),
            0,
            None,
            None,
        );

        // `world.local_vehicle` is `(copy_net_id, 2)`, did NOT take over, sent 0 VehicleStates.
        assert_eq!(module.active_driver_net_id(), None);
        assert_eq!(module.remote_owner(copy_net_id), Some(2));
        assert_eq!(queues.outbound_states.len(), 0);
        world::with_world(|w| {
            assert_eq!(w.local_vehicle, Some((copy_net_id, 2)));
            assert_eq!(w.local_vehicle_entity, copy_ent);
            assert_eq!(w.vehicle_entity(copy_net_id), Some(copy_ent));
        });
    }

    #[test]
    fn aircraft_and_747_strip_road_controls_and_log_spawn_refusal_diagnostics() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp.log");
        let log = LogHandle::start(log_path.clone(), dir.path().join("profile.log"));

        // 747 Bottcher jet with bogus road DriverInputs MUST strip them on both send and receive.
        let mut jet_snap = sample_snapshot(0x8000_0000, MODEL_BOTTCHER_747, GameVehicleClass::Plane);
        jet_snap.controls = GameVehicleControls::Driver(GameDriverInputs {
            steer: 1.0,
            throttle: 1.0,
            brake: 0.0,
            handbrake: true,
        });
        let proto = snapshot_to_proto_state(&jet_snap, 0x0001_0001, 1, None);
        assert_eq!(proto.model, MODEL_BOTTCHER_747);
        assert_eq!(proto.class, VehicleClass::Plane);
        assert_eq!(proto.controls, VehicleControls::None);
        assert!(proto.is_valid());

        let target = proto_state_to_remote_target(&proto, 1000.0, 1020.0, false);
        assert_eq!(target.class, GameVehicleClass::Plane);
        assert_eq!(target.controls, GameVehicleControls::None);

        // Refusal diagnostics must increment `refusals` and write a clear diagnostic log line.
        let mut module = VehiclesModule::new(Some(log.clone()));
        let diag = SpawnDiagnostics {
            model: MODEL_BOTTCHER_747,
            pos: [500.0, -300.0, 420.0],
            purpose: SpawnPurpose::Player,
            out_status: 2,
            req_id: u32::MAX,
            pool_live: Some(98),
            pool_capacity: Some(300),
            mission_vehicle_count: Some(5),
            veh_budget_mgr_value: Some(0),
        };
        module.record_spawn_refusal(
            0x0002_0001,
            MODEL_BOTTCHER_747,
            "fallback to spawn_cheat_vehicle",
            Some(&diag),
            Some(&log),
        );
        assert_eq!(module.counters().refusals, 1);

        log.shutdown();
        let text = std::fs::read_to_string(&log_path).expect("read log");
        assert!(text.contains("spawn refusal"), "{text}");
        assert!(text.contains("out_status=2"), "{text}");
        assert!(text.contains("0x719e595bd68e4625"), "{text}");
        assert!(text.contains("pool=98/300"), "{text}");
    }

    #[test]
    fn e2e_two_headless_clients_exchange_vehicle_state_and_radio_through_mp_server() {
        world::clear();
        let port = alloc_test_port();
        let server = start_server(ServerConfig {
            name: "Vehicle E2E".into(),
            host_name: Some("Alice".into()),
            port,
            max_players: 8,
            ping_interval: Duration::from_millis(80),
            roster_interval: Duration::from_millis(120),
            ..ServerConfig::default()
        })
        .expect("start in-process mp-server");

        let addr = format!("127.0.0.1:{}", server.port());
        let cfg = NetConfig {
            ping_interval: Duration::from_millis(80),
            ..NetConfig::default()
        };

        let target_a = parse_join_target(&addr).unwrap();
        let target_b = parse_join_target(&addr).unwrap();
        let net_a = NetClient::connect(target_a, "Alice".into(), cfg.clone(), None, None).unwrap();
        let net_b = NetClient::connect(target_b, "Bob".into(), cfg, None, None).unwrap();

        // Alice runs a bare registry (we drive her VehiclesModule explicitly to inject local car);
        // Bob runs the real `VehiclesModule` inside `SessionDriver`!
        let mut alice_driver = SessionDriver::new(SyncRegistry::new(vec![], None), None);
        alice_driver.attach_direct(Arc::clone(net_a.queues()), &addr, "Alice", true);

        let mut bob_driver = SessionDriver::new(
            SyncRegistry::new(vec![Box::new(VehiclesModule::new(None))], None),
            None,
        );
        bob_driver.attach_direct(Arc::clone(net_b.queues()), &addr, "Bob", false);

        let rvas = RvaTable::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let now = Instant::now();
            let mut ba = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut ba, None, now);
            let mut bb = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut bb, None, now);
            if alice_driver.session().state == SessionState::Connected
                && bob_driver.session().state == SessionState::Connected
                && alice_driver.session().roster.len() == 2
                && bob_driver.session().roster.len() == 2
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(alice_driver.session().state, SessionState::Connected);
        assert_eq!(bob_driver.session().state, SessionState::Connected);
        let alice_id = alice_driver.session().local_player_id;
        assert_ne!(alice_id, bob_driver.session().local_player_id);

        // Alice's VehiclesModule drives a car at 200 km/h with radio ON and sends through mp-net!
        let mut alice_veh = VehiclesModule::new(None);
        alice_veh.on_session_start(&start_info(alice_id));
        let veh_ptr = 0x4000_0000u64;
        let model = 0x9861_6824_B640_027Au64;
        let expected_net_id = (u32::from(alice_id) << 16) | 1;
        let radio = VehicleRadio {
            flags: RADIO_ENABLED | RADIO_HAS_TRACK,
            station_hash: 0xCAFE_1234,
            track_list_hash: 0x1111_2222,
            track_sound_hash: 0x3333_4444,
            track_time_ms: 42_000,
            sent_server_ms: 1_000,
        };
        let local_input = LocalVehicleInput {
            local_ped: 0x1000_0000,
            local_pos: [100.0, 200.0, 25.0],
            vehicle_entity: veh_ptr,
            seat: Some(0),
            snapshot: Some(sample_snapshot(veh_ptr, model, GameVehicleClass::Road)),
            radio: Some(radio),
            ..LocalVehicleInput::default()
        };
        alice_veh.step_local_input(
            &local_input,
            alice_driver.outbound().unwrap(),
            Instant::now(),
            alice_driver.session().clock_offset_ms,
            None,
            None,
        );
        assert_eq!(alice_veh.counters().states_out, 1);
        assert_eq!(alice_veh.counters().radio_sent, 1);

        // Wait for Bob's VehiclesModule (driven by SessionDriver) to receive and register the copy.
        let relay_deadline = Instant::now() + Duration::from_secs(3);
        let mut bob_saw_copy = false;
        while Instant::now() < relay_deadline {
            let now = Instant::now();
            let mut ba = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut ba, None, now);
            let mut bb = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut bb, None, now);
            bob_saw_copy = world::with_world(|w| {
                w.vehicle_copies
                    .get(&expected_net_id)
                    .is_some_and(|c| c.owner_id == alice_id && c.model == model && c.entity == 0)
            });
            if bob_saw_copy {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            bob_saw_copy,
            "Bob's VehiclesModule did not receive and register Alice's VehicleState"
        );

        // Alice leaves -> Bob receives RosterChange::Left and clears `world.vehicle_copies`.
        net_a.leave();
        alice_driver.detach_direct("Left");

        let leave_deadline = Instant::now() + Duration::from_secs(3);
        let mut bob_cleared = false;
        while Instant::now() < leave_deadline {
            let now = Instant::now();
            let mut bb = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut bb, None, now);
            bob_cleared = world::with_world(|w| !w.vehicle_copies.contains_key(&expected_net_id));
            if bob_cleared {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            bob_cleared,
            "Bob's VehiclesModule did not release Alice's vehicle copy after Alice left"
        );

        net_b.leave();
        bob_driver.detach_direct("Left");
        server.stop().expect("stop server cleanly");
    }

    #[test]
    fn lights_indicators_doors_wire_roundtrip_and_rate_limited_copy_logging() {
        let mut snap = sample_snapshot(0x4000_0000, 0x9861_6824_B640_027A, GameVehicleClass::Road);
        snap.flags = vflag::ENGINE_ON
            | vflag::LIGHTS
            | vflag::HIGH_BEAMS
            | vflag::BRAKE_LIGHTS
            | vflag::INDICATOR_LEFT
            | vflag::INDICATOR_RIGHT
            | vflag::SIREN
            | vflag::HORN;
        snap.siren_state = 4;
        snap.doors_open = vdoor::FRONT_LEFT | vdoor::HOOD | vdoor::TRUNK;

        let proto = snapshot_to_proto_state(&snap, 0x0001_0002, 1, None);
        assert_eq!(proto.flags, snap.flags);
        assert_eq!(proto.siren_state, 4);
        assert_eq!(proto.doors_open, vdoor::FRONT_LEFT | vdoor::HOOD | vdoor::TRUNK);
        assert!(proto.hazards());
        assert!(proto.is_valid());

        let target = proto_state_to_remote_target(&proto, 1000.0, 1020.0, false);
        assert_eq!(target.flags, snap.flags);
        assert_eq!(target.siren_state, 4);
        assert_eq!(target.doors_open, vdoor::FRONT_LEFT | vdoor::HOOD | vdoor::TRUNK);

        // Local door action tracking (single doors + all doors via -1)
        let mut module = VehiclesModule::new(None);
        let veh = 0x5555_0000u64;
        assert_eq!(module.local_doors_open(veh), 0);
        module.record_local_door_action(veh, 4, true); // open hood
        module.record_local_door_action(veh, 5, true); // open trunk
        assert_eq!(module.local_doors_open(veh), vdoor::HOOD | vdoor::TRUNK);
        module.record_local_door_action(veh, 4, false); // shut hood
        assert_eq!(module.local_doors_open(veh), vdoor::TRUNK);
        module.record_local_door_action(veh, -1, true); // open all
        assert_eq!(module.local_doors_open(veh), vdoor::STANDARD_MASK);
        module.record_local_door_action(veh, -1, false); // shut all
        assert_eq!(module.local_doors_open(veh), 0);

        // Per-copy status logging: logs first lights apply (with readback) and first doors apply, then rate-limits!
        let mut log_state = StatusLogState::default();
        let t0 = Instant::now();
        let rb = VehicleLightsRaw {
            state_byte: Some(0x42),
            low_beam: Some(true),
            high_beam: Some(true),
            active_mask: Some(0x200c0),
            lock_mask: Some(0x200e0),
            flags61: Some(0x10),
            flags63: Some(0x40),
            entry_count: Some(16),
            ..VehicleLightsRaw::default()
        };
        let status_lights = StatusApplyReport {
            lights_applied: Some(true),
            high_beams_applied: Some(true),
            lights_readback: Some(rb),
            ..StatusApplyReport::default()
        };
        let status_doors = StatusApplyReport {
            doors_opened: vdoor::HOOD,
            ..StatusApplyReport::default()
        };

        let first_lights = log_state
            .maybe_format_lights(0x0001_0002, &status_lights, &target, t0)
            .expect("first lights apply must log");
        assert!(first_lights.contains("lights applied (first)"), "{first_lights}");
        assert!(first_lights.contains("| readback:"), "{first_lights}");
        assert!(first_lights.contains("state60=0x42 (mode=2 dirty=1)"), "{first_lights}");
        assert!(first_lights.contains("reason=live_high_beam"), "{first_lights}");
        assert!(first_lights.contains("-> lights=1 high=1"), "{first_lights}");
        // Within cooldown -> suppressed
        assert!(
            log_state
                .maybe_format_lights(
                    0x0001_0002,
                    &status_lights,
                    &target,
                    t0 + Duration::from_millis(500),
                )
                .is_none()
        );
        // After cooldown -> allowed without `(first)` tag
        let second_lights = log_state
            .maybe_format_lights(
                0x0001_0002,
                &status_lights,
                &target,
                t0 + STATUS_LOG_COOLDOWN,
            )
            .expect("lights apply after cooldown must log");
        assert!(!second_lights.contains("(first)"), "{second_lights}");
        assert!(second_lights.contains("| readback:"), "{second_lights}");

        // Sender-side raw light diagnostics: change-only, <= 1 line/sec/car, preserves transitions during cooldown!
        let mut local_log = LocalLightsLogState::default();
        let raw_off = VehicleLightsRaw {
            state_byte: Some(0x01),
            low_beam: Some(false),
            high_beam: Some(false),
            active_mask: Some(0),
            lock_mask: Some(0),
            flags61: Some(0x10),
            flags63: Some(0x40),
            entry_count: Some(8),
            ..VehicleLightsRaw::default()
        };
        let raw_low = VehicleLightsRaw {
            state_byte: Some(0x02),
            low_beam: Some(true),
            high_beam: Some(false),
            active_mask: Some(0x20040),
            lock_mask: Some(0),
            flags61: Some(0x10),
            flags63: Some(0x40),
            entry_count: Some(8),
            ..VehicleLightsRaw::default()
        };
        let l1 = local_log
            .maybe_format(0x10001, raw_off, Some(false), Some(false), t0)
            .expect("first local lights raw must log");
        assert!(l1.starts_with("[sync_vehicles] local lights raw:"), "{l1}");
        assert!(l1.contains("state60=0x01 (mode=1 dirty=0)"), "{l1}");
        assert!(l1.contains("reason=mode_off"), "{l1}");
        assert!(l1.contains("-> lights=0 high=0"), "{l1}");
        // Unchanged after cooldown -> does NOT log
        assert!(
            local_log
                .maybe_format(
                    0x10001,
                    raw_off,
                    Some(false),
                    Some(false),
                    t0 + Duration::from_secs(5),
                )
                .is_none()
        );
        // Changed within 1 s cooldown -> suppressed, but NOT forgotten!
        assert!(
            local_log
                .maybe_format(
                    0x10001,
                    raw_low,
                    Some(true),
                    Some(false),
                    t0 + Duration::from_millis(500),
                )
                .is_none()
        );
        // Once 1 s cooldown elapses -> logs the new state!
        let l2 = local_log
            .maybe_format(
                0x10001,
                raw_low,
                Some(true),
                Some(false),
                t0 + STATUS_LOG_COOLDOWN,
            )
            .expect("pending local lights change must log once 1 s cooldown elapses");
        assert!(l2.contains("state60=0x02 (mode=2 dirty=0)"), "{l2}");
        assert!(l2.contains("reason=live_low_beam"), "{l2}");
        assert!(l2.contains("-> lights=1 high=0"), "{l2}");
        // Different car net_id logs immediately even inside cooldown
        let l3 = local_log
            .maybe_format(
                0x10002,
                raw_off,
                Some(false),
                Some(false),
                t0 + STATUS_LOG_COOLDOWN + Duration::from_millis(100),
            )
            .expect("new local vehicle net_id must log immediately");
        assert!(l3.contains("net_id=0x10002"), "{l3}");

        // Local doors diagnostics: silent while closed, logs on open/close, rate-limited <= 1/sec
        let mut local_doors = LocalDoorsLogState::default();
        assert!(local_doors.maybe_format(0x10001, 0, t0).is_none());
        let d1 = local_doors
            .maybe_format(0x10001, vdoor::FRONT_LEFT, t0 + Duration::from_millis(10))
            .expect("first door open must log");
        assert!(d1.contains("local doors: net_id=0x10001 mask=0x01"), "{d1}");
        assert!(
            local_doors
                .maybe_format(0x10001, vdoor::FRONT_LEFT | vdoor::HOOD, t0 + Duration::from_millis(200))
                .is_none()
        );
        let d2 = local_doors
            .maybe_format(
                0x10001,
                vdoor::FRONT_LEFT | vdoor::HOOD,
                t0 + Duration::from_millis(10) + STATUS_LOG_COOLDOWN,
            )
            .expect("door change after cooldown must log");
        assert!(d2.contains("mask=0x11"), "{d2}");

        let first_doors = log_state
            .maybe_format_doors(0x0001_0002, &status_doors, target.doors_open, t0)
            .expect("first doors apply must log");
        assert!(first_doors.contains("doors applied (first)"), "{first_doors}");
        assert!(first_doors.contains("opened=0x10"), "{first_doors}");
        // Within cooldown -> suppressed
        assert!(
            log_state
                .maybe_format_doors(
                    0x0001_0002,
                    &status_doors,
                    target.doors_open,
                    t0 + Duration::from_millis(500),
                )
                .is_none()
        );
    }

    #[test]
    fn local_lights_stabilizer_suppresses_auto_night_wipe_without_delaying_manual_toggle() {
        let mut stab = LocalLightsStabilizer::default();
        let t0 = Instant::now();

        let auto_night_on = VehicleLightsRaw {
            state_byte: Some(0x00),
            low_beam: Some(true),
            high_beam: Some(false),
            active_mask: Some(0x20040),
            entry_count: Some(18),
            ..VehicleLightsRaw::default()
        };
        let auto_night_wipe = VehicleLightsRaw {
            state_byte: Some(0x40),
            low_beam: Some(false),
            high_beam: Some(false),
            active_mask: Some(0),
            entry_count: Some(18),
            ..VehicleLightsRaw::default()
        };
        let manual_off = VehicleLightsRaw {
            state_byte: Some(0x01),
            low_beam: Some(false),
            high_beam: Some(false),
            active_mask: Some(0),
            entry_count: Some(18),
            ..VehicleLightsRaw::default()
        };
        let auto_day_drl = VehicleLightsRaw {
            state_byte: Some(0x00),
            low_beam: Some(false),
            high_beam: Some(false),
            drl: Some(true),
            active_mask: Some(0x20),
            entry_count: Some(18),
            ..VehicleLightsRaw::default()
        };

        // 1. Nighttime AUTO lights ON (0x40001 @ 22:59:19)
        assert_eq!(stab.step(0x40001, auto_night_on, true, false, t0), (true, false));
        // Brief mask20=0 wipe in AUTO mode (15-tick sweep) -> HELD ON (no strobe!)
        assert_eq!(
            stab.step(0x40001, auto_night_wipe, false, false, t0 + Duration::from_millis(200)),
            (true, false)
        );
        // Auto-lights recover on next frame -> stays ON cleanly
        assert_eq!(
            stab.step(0x40001, auto_night_on, true, false, t0 + Duration::from_millis(233)),
            (true, false)
        );

        // 2. Sustained AUTO off (e.g. exiting tunnel) drops cleanly after AUTO_LIGHTS_DROP_HOLD
        assert_eq!(
            stab.step(0x40001, auto_night_wipe, false, false, t0 + Duration::from_millis(500)),
            (true, false)
        );
        assert_eq!(
            stab.step(
                0x40001,
                auto_night_wipe,
                false,
                false,
                t0 + Duration::from_millis(500) + AUTO_LIGHTS_DROP_HOLD,
            ),
            (false, false)
        );

        // 3. Explicit manual OFF (`mode=1`) drops IMMEDIATELY (0 ms delay, one flip per press!)
        assert_eq!(
            stab.step(0x40001, auto_night_on, true, false, t0 + Duration::from_secs(2)),
            (true, false)
        );
        assert_eq!(
            stab.step(0x40001, manual_off, false, false, t0 + Duration::from_secs(2) + Duration::from_millis(16)),
            (false, false)
        );

        // 4. Daytime DRL in AUTO mode (`drl=true`) drops IMMEDIATELY
        assert_eq!(
            stab.step(0x40001, auto_night_on, true, false, t0 + Duration::from_secs(3)),
            (true, false)
        );
        assert_eq!(
            stab.step(0x40001, auto_day_drl, false, false, t0 + Duration::from_secs(3) + Duration::from_millis(16)),
            (false, false)
        );
    }

    #[test]
    fn post_exit_grace_sends_door_shut_and_stops_after_steady_window() {
        let t0 = Instant::now();
        let mut grace = PostExitGrace::start(
            0x20001,
            0x4000_0000,
            0x1234,
            0x9861_6824_B640_027A,
            t0,
            Some(vdoor::FRONT_LEFT),
            Some(vflag::ENGINE_ON | vflag::LIGHTS),
        );

        // Immediately after exit (door FL still open): first send fires immediately.
        assert_eq!(
            grace.step(vdoor::FRONT_LEFT, vflag::ENGINE_ON | vflag::LIGHTS, t0 + Duration::from_millis(50)),
            PostExitAction::Send { changed: false }
        );
        grace.mark_sent(t0 + Duration::from_millis(50));

        // 100 ms later (< 250 ms send interval, unchanged): waits.
        assert_eq!(
            grace.step(vdoor::FRONT_LEFT, vflag::ENGINE_ON | vflag::LIGHTS, t0 + Duration::from_millis(150)),
            PostExitAction::Wait
        );

        // 250 ms after last send (door still open): low-rate keepalive send.
        assert_eq!(
            grace.step(vdoor::FRONT_LEFT, vflag::ENGINE_ON | vflag::LIGHTS, t0 + Duration::from_millis(300)),
            PostExitAction::Send { changed: false }
        );
        grace.mark_sent(t0 + Duration::from_millis(300));

        // 4 s after exit: driver shuts door behind them (`0x01 -> 0x00`) -> immediate send!
        let t_shut = t0 + Duration::from_secs(4);
        assert_eq!(
            grace.step(0, vflag::ENGINE_ON | vflag::LIGHTS, t_shut),
            PostExitAction::Send { changed: true }
        );
        grace.mark_sent(t_shut);

        // 1 s after door shut (< 2 s steady window): still sending keepalives, not stopped yet.
        let t_lights_off = t_shut + Duration::from_secs(1);
        // Lights & engine turn off -> immediate send AND resets the 2 s steady window!
        assert_eq!(
            grace.step(0, 0, t_lights_off),
            PostExitAction::Send { changed: true }
        );
        grace.mark_sent(t_lights_off);

        // 1.5 s after lights-off (< 2 s): still active.
        assert_eq!(
            grace.step(0, 0, t_lights_off + Duration::from_millis(1500)),
            PostExitAction::Send { changed: false }
        );
        grace.mark_sent(t_lights_off + Duration::from_millis(1500));

        // If a door reopens before steady finishes, steady timer resets!
        let t_reopen = t_lights_off + Duration::from_millis(1800);
        assert_eq!(
            grace.step(vdoor::FRONT_RIGHT, 0, t_reopen),
            PostExitAction::Send { changed: true }
        );
        grace.mark_sent(t_reopen);

        // Door shuts again; steady for full 2 s -> stops with DoorsClosedSteady.
        let t_shut2 = t_reopen + Duration::from_millis(500);
        assert_eq!(
            grace.step(0, 0, t_shut2),
            PostExitAction::Send { changed: true }
        );
        grace.mark_sent(t_shut2);
        assert_eq!(
            grace.step(0, 0, t_shut2 + POST_EXIT_CLOSED_STEADY),
            PostExitAction::Stop(PostExitStopReason::DoorsClosedSteady)
        );
    }

    #[test]
    fn post_exit_grace_stops_at_max_duration_cap() {
        let t0 = Instant::now();
        let mut grace = PostExitGrace::start(
            0x20001,
            0x4000_0000,
            0x1234,
            0x9861_6824_B640_027A,
            t0,
            Some(vdoor::FRONT_LEFT),
            Some(vflag::LIGHTS),
        );

        // Door stays open (e.g. broken or propped open) until just under 15 s.
        assert_eq!(
            grace.step(vdoor::FRONT_LEFT, vflag::LIGHTS, t0 + Duration::from_secs(14)),
            PostExitAction::Send { changed: false }
        );
        grace.mark_sent(t0 + Duration::from_secs(14));

        // At 15 s cap: stops unconditionally.
        assert_eq!(
            grace.step(vdoor::FRONT_LEFT, vflag::LIGHTS, t0 + POST_EXIT_MAX_DURATION),
            PostExitAction::Stop(PostExitStopReason::MaxDurationReached)
        );
    }

    #[test]
    fn post_exit_grace_module_sends_logs_and_stops_on_takeover_reentry_and_loss() {
        world::clear();
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp_post_exit.log");
        let log = LogHandle::start(log_path.clone(), dir.path().join("profile.log"));

        let mut sender = VehiclesModule::new(Some(log.clone()));
        sender.on_session_start(&start_info(2));
        let mut receiver = VehiclesModule::new(Some(log.clone()));
        receiver.on_session_start(&start_info(1));

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let t0 = Instant::now();

        let veh = 0x4000_0000u64;
        let model = 0x9861_6824_B640_027Au64;
        let expected_id = (2u32 << 16) | 1;

        // 1. Driver is in seat 0 with FL door open & lights on.
        let mut snap_open = sample_snapshot(veh, model, GameVehicleClass::Road);
        snap_open.doors_open = vdoor::FRONT_LEFT;
        snap_open.flags = vflag::ENGINE_ON | vflag::LIGHTS;
        let drv = LocalVehicleInput {
            local_ped: 0x2000_0000,
            local_pos: [100.0, 200.0, 25.0],
            vehicle_entity: veh,
            seat: Some(0),
            snapshot: Some(snap_open.clone()),
            ..LocalVehicleInput::default()
        };
        sender.step_local_input(&drv, &outbound, t0, 0, None, Some(&log));
        assert_eq!(sender.active_driver_net_id(), Some(expected_id));

        // 2. Driver exits to on-foot: grace starts, world.local_vehicle clears immediately.
        let t_exit = t0 + Duration::from_secs(1);
        let exit_open = LocalVehicleInput {
            local_ped: 0x2000_0000,
            local_pos: [101.0, 200.0, 25.0],
            post_exit_snapshot: Some(snap_open.clone()),
            ..LocalVehicleInput::default()
        };
        sender.step_local_input(&exit_open, &outbound, t_exit, 0, None, Some(&log));
        assert_eq!(sender.active_driver_net_id(), None);
        assert!(sender.post_exit_grace().is_some());
        world::with_world(|w| {
            assert_eq!(w.local_vehicle, None);
        });

        // 3. 4 s later: character shuts door behind them & lights turn off -> post-exit send!
        let t_shut = t_exit + Duration::from_secs(4);
        let mut snap_shut = snap_open.clone();
        snap_shut.doors_open = 0;
        snap_shut.flags = 0;
        let exit_shut = LocalVehicleInput {
            local_ped: 0x2000_0000,
            local_pos: [103.0, 200.0, 25.0],
            post_exit_snapshot: Some(snap_shut.clone()),
            ..LocalVehicleInput::default()
        };
        sender.step_local_input(&exit_shut, &outbound, t_shut, 0, None, Some(&log));

        // Drain outbound packets and feed into receiver; verify final packet has controls=None & doors=0.
        let mut drained = Vec::new();
        queues.outbound_states.drain_into(&mut drained, 16);
        assert!(drained.len() >= 3, "expected drive + post-exit open + post-exit shut packets");
        let mut last_state = None;
        for (i, item) in drained.into_iter().enumerate() {
            if let OutboundState::VehicleState(st) = item {
                assert!(receiver.on_vehicle_state_at(
                    (i + 1) as u16,
                    ((i + 1) * 100) as u32,
                    st,
                    t_shut + Duration::from_millis(i as u64 * 10),
                ));
                last_state = Some(st);
            }
        }
        let final_st = last_state.expect("final VehicleState");
        assert_eq!(final_st.net_id, expected_id);
        assert_eq!(final_st.doors_open, 0);
        assert_eq!(final_st.flags, 0);
        assert_eq!(final_st.controls, VehicleControls::None);
        assert_eq!(receiver.remote_latest_state(expected_id).unwrap().state.doors_open, 0);

        // Simulate receiver logging doors applied for the final shut state (mask=0x00).
        let mut status_log = StatusLogState::default();
        let open_report = StatusApplyReport {
            doors_opened: vdoor::FRONT_LEFT,
            doors_readback: Some(vdoor::FRONT_LEFT),
            ..StatusApplyReport::default()
        };
        if let Some(line) = status_log.maybe_format_doors(expected_id, &open_report, vdoor::FRONT_LEFT, t_exit) {
            log.info(line);
        }
        let shut_report = StatusApplyReport {
            doors_shut: vdoor::FRONT_LEFT,
            doors_reconciled: true,
            doors_readback: Some(0),
            ..StatusApplyReport::default()
        };
        // Even within 1 s cooldown, a mask change (0x01 -> 0x00) MUST log immediately!
        let shut_line = status_log
            .maybe_format_doors(expected_id, &shut_report, 0, t_exit + Duration::from_millis(200))
            .expect("final door shut must log immediately without cooldown suppression");
        log.info(shut_line);

        // 4. Steady closed for 2 s -> grace ends cleanly with DoorsClosedSteady.
        sender.step_local_input(
            &exit_shut,
            &outbound,
            t_shut + POST_EXIT_CLOSED_STEADY,
            0,
            None,
            Some(&log),
        );
        assert!(sender.post_exit_grace().is_none());

        // 5. Verify cancellation paths:
        // (a) Another player takes over via PlayerState driving this net_id.
        let t_b = t_shut + Duration::from_secs(5);
        sender.step_local_input(&drv, &outbound, t_b, 0, None, Some(&log));
        sender.step_local_input(&exit_open, &outbound, t_b + Duration::from_millis(100), 0, None, Some(&log));
        assert!(sender.post_exit_grace().is_some());
        sender.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 100,
            msg: PlayerStateMsg {
                player_id: 3,
                state: PlayerState {
                    flags: pflag::IN_VEHICLE,
                    vehicle_net_id: expected_id,
                    seat: 0,
                    ..PlayerState::default()
                },
            },
        });
        assert!(sender.post_exit_grace().is_none());

        // (b) Another ped sits in seat 0 locally (`OtherDriverSeated`).
        sender.step_local_input(&drv, &outbound, t_b + Duration::from_secs(1), 0, None, Some(&log));
        sender.step_local_input(&exit_open, &outbound, t_b + Duration::from_millis(1100), 0, None, Some(&log));
        let mut snap_stolen = snap_open.clone();
        snap_stolen.seats.driver = Some(0x9999_0000);
        sender.step_local_input(
            &LocalVehicleInput {
                local_ped: 0x2000_0000,
                post_exit_snapshot: Some(snap_stolen),
                ..LocalVehicleInput::default()
            },
            &outbound,
            t_b + Duration::from_millis(1200),
            0,
            None,
            Some(&log),
        );
        assert!(sender.post_exit_grace().is_none());

        // (c) Vehicle vanishes from pool (`post_exit_lost = true`).
        sender.step_local_input(&drv, &outbound, t_b + Duration::from_secs(2), 0, None, Some(&log));
        sender.step_local_input(&exit_open, &outbound, t_b + Duration::from_millis(2100), 0, None, Some(&log));
        sender.step_local_input(
            &LocalVehicleInput {
                local_ped: 0x2000_0000,
                post_exit_lost: true,
                ..LocalVehicleInput::default()
            },
            &outbound,
            t_b + Duration::from_millis(2200),
            0,
            None,
            Some(&log),
        );
        assert!(sender.post_exit_grace().is_none());

        // (d) Peer VehicleState takeover cancels grace (`TakenOverByPeer`).
        sender.step_local_input(&drv, &outbound, t_b + Duration::from_secs(3), 0, None, Some(&log));
        sender.step_local_input(&exit_open, &outbound, t_b + Duration::from_millis(3100), 0, None, Some(&log));
        assert!(sender.on_vehicle_state_at(
            1,
            1000,
            sample_remote_state(expected_id, 3, model),
            t_b + Duration::from_millis(3200),
        ));
        assert!(sender.post_exit_grace().is_none());

        // Verify emitted log lines show both post-exit send and final door shut applied.
        log.shutdown();
        let text = std::fs::read_to_string(&log_path).expect("read log");
        assert!(text.contains("post-exit sent net_id=0x20001: doors=0x00 lights=0"), "{text}");
        assert!(text.contains("doors applied: opened=0x00 shut=0x01 mask=0x00 (reconcile) readback=0x00"), "{text}");
        assert!(text.contains("post-exit grace ended for net_id=0x20001: DoorsClosedSteady"), "{text}");
    }

    #[test]
    fn passenger_entry_decision_rules_and_protag_detection() {
        let rvas = RvaTable::default();
        let lucia = DEFAULT_PROTAG_MODEL_HASH_0;
        let jason = DEFAULT_PROTAG_MODEL_HASH_1;
        let non_story = 0x9546_0BFD_B390_7738u64; // Tide's beta 5 non-story model

        assert!(is_story_protagonist_model(lucia, &rvas));
        assert!(is_story_protagonist_model(jason, &rvas));
        assert!(is_story_protagonist_model(0, &rvas));
        assert!(!is_story_protagonist_model(non_story, &rvas));

        // Radii: 5.5 m ground, 12 m aircraft
        assert_eq!(passenger_entry_radius_m(VehicleClass::Wheeled), PASSENGER_ENTRY_RADIUS_GROUND_M);
        assert_eq!(passenger_entry_radius_m(VehicleClass::Boat), PASSENGER_ENTRY_RADIUS_GROUND_M);
        assert_eq!(passenger_entry_radius_m(VehicleClass::Plane), PASSENGER_ENTRY_RADIUS_AIRCRAFT_M);
        assert_eq!(passenger_entry_radius_m(VehicleClass::Heli), PASSENGER_ENTRY_RADIUS_AIRCRAFT_M);

        // Non-story local player OR non-story driver -> immediate assist on first press.
        assert!(decide_passenger_entry(false, true, VehicleClass::Wheeled, false));
        assert!(decide_passenger_entry(true, false, VehicleClass::Wheeled, false));
        assert!(decide_passenger_entry(false, false, VehicleClass::Wheeled, false));

        // Aircraft -> immediate assist on first press even for story-to-story.
        assert!(decide_passenger_entry(true, true, VehicleClass::Plane, false));
        assert!(decide_passenger_entry(true, true, VehicleClass::Heli, false));

        // Actively-driven friend's vehicle -> always assist passenger entry on 1st press so
        // native GTA VI entry AI never reaches seat 0 or tries to jack the friend's copy ped.
        assert!(decide_passenger_entry(true, true, VehicleClass::Wheeled, false));
        assert!(decide_passenger_entry(true, true, VehicleClass::Wheeled, true));

        // Double-press debounce: sub-200ms bounce must NOT hijack native story entry.
        let t0 = Instant::now();
        let prev = Some((0xF0001, t0));
        assert!(!is_passenger_double_press(prev, 0xF0001, t0 + Duration::from_millis(33)));
        assert!(!is_passenger_double_press(prev, 0xF0001, t0 + Duration::from_millis(199)));
        assert!(is_passenger_double_press(prev, 0xF0001, t0 + PASSENGER_DOUBLE_PRESS_MIN_GAP));
        assert!(is_passenger_double_press(prev, 0xF0001, t0 + PASSENGER_DOUBLE_PRESS_WINDOW));
        assert!(!is_passenger_double_press(
            prev,
            0xF0001,
            t0 + PASSENGER_DOUBLE_PRESS_WINDOW + Duration::from_millis(1)
        ));
        assert!(!is_passenger_double_press(prev, 0xF0002, t0 + Duration::from_millis(400)));
        assert!(!is_passenger_double_press(None, 0xF0001, t0 + Duration::from_millis(400)));
    }

    #[test]
    fn passenger_in_remote_copy_never_assigns_local_net_id_or_reports_seat_0() {
        world::clear();
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp_passenger_guard.log");
        let log = LogHandle::start(log_path.clone(), dir.path().join("profile.log"));

        // Andy (#16) rides in Tide's (#15) car `0xf0001` (exact beta 7 repro setup).
        let mut module = VehiclesModule::new(Some(log.clone()));
        module.on_session_start(&start_info(16));
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let t0 = Instant::now();

        let tide_net_id = (15u32 << 16) | 1; // 0xf0001
        let copy_ent = 0x262D_68440u64;
        let model = 0x9861_6824_B640_027Au64;

        assert!(module.on_vehicle_state_at(
            1,
            100,
            sample_remote_state(tide_net_id, 15, model),
            t0,
        ));
        assert!(module.mark_copy_spawned(tide_net_id, copy_ent, 0x4_0010, SpawnPath::AsyncCreate, t0));
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 100,
            msg: PlayerStateMsg {
                player_id: 15,
                state: PlayerState {
                    flags: pflag::IN_VEHICLE,
                    vehicle_net_id: tide_net_id,
                    seat: 0,
                    ..PlayerState::default()
                },
            },
        });

        // 1. Transient peer `PlayerState` with `IN_VEHICLE` and `vehicle_net_id == 0`
        //    must NOT clear `remote_player_driving` or enable takeover!
        module.on_message(&InboundMsg::PlayerState {
            seq: 2,
            timestamp_ms: 133,
            msg: PlayerStateMsg {
                player_id: 15,
                state: PlayerState {
                    flags: pflag::IN_VEHICLE,
                    vehicle_net_id: 0,
                    seat: 0,
                    ..PlayerState::default()
                },
            },
        });

        // 2. Seat read temporarily returns `None` right after entering remote copy ->
        //    must report `(0xf0001, 1)` (seat >= 1), NEVER seat 0, NEVER assign `0x100001`.
        let unknown_seat_input = LocalVehicleInput {
            local_ped: 0x2000_0016,
            local_pos: [50.0, -80.0, 12.0],
            vehicle_entity: copy_ent,
            seat: None,
            snapshot: Some(sample_snapshot(copy_ent, model, GameVehicleClass::Road)),
            remote_driver_present: true,
            ..LocalVehicleInput::default()
        };
        module.step_local_input(
            &unknown_seat_input,
            &outbound,
            t0 + Duration::from_millis(50),
            0,
            None,
            Some(&log),
        );
        assert_eq!(module.active_driver_net_id(), None);
        assert_eq!(queues.outbound_states.len(), 0);
        world::with_world(|w| {
            let (nid, seat) = w.local_vehicle.expect("must report remote vehicle");
            assert_eq!(nid, tide_net_id);
            assert!(seat >= 1, "passenger must never report seat 0, got {seat}");
        });

        // 3. Even if seat read briefly reports `Some(0)` while Tide is actively driving,
        //    Andy MUST NOT take over, MUST NOT assign `0x100001`, MUST NOT send VehicleState,
        //    and MUST NOT report seat 0 in `world.local_vehicle`!
        let bogus_seat0_input = LocalVehicleInput {
            local_ped: 0x2000_0016,
            local_pos: [50.0, -80.0, 12.0],
            vehicle_entity: copy_ent,
            seat: Some(0),
            snapshot: Some(sample_snapshot(copy_ent, model, GameVehicleClass::Road)),
            remote_driver_present: true,
            ..LocalVehicleInput::default()
        };
        module.step_local_input(
            &bogus_seat0_input,
            &outbound,
            t0 + Duration::from_millis(100),
            0,
            None,
            Some(&log),
        );
        assert_eq!(module.active_driver_net_id(), None);
        assert_eq!(module.remote_owner(tide_net_id), Some(15));
        assert_eq!(queues.outbound_states.len(), 0);
        world::with_world(|w| {
            let (nid, seat) = w.local_vehicle.expect("must keep owner net_id");
            assert_eq!(nid, tide_net_id);
            assert!(seat >= 1, "must never report seat 0 while owner drives, got {seat}");
        });

        // 4. Even if the copy temporarily leaves `CopyLifecycle::Live` (`mark_copy_lost`) while
        //    Andy is seated inside, `known_remote_copies` keeps it bound to `0xf0001` so it
        //    NEVER allocates a brand-new local `net_id` (`0x100001`)!
        module.mark_copy_lost(tide_net_id, t0 + Duration::from_millis(150), false, Some(&log));
        module.step_local_input(
            &bogus_seat0_input,
            &outbound,
            t0 + Duration::from_millis(200),
            0,
            None,
            Some(&log),
        );
        assert_eq!(module.active_driver_net_id(), None);
        assert_eq!(queues.outbound_states.len(), 0);
        world::with_world(|w| {
            let (nid, seat) = w.local_vehicle.expect("known remote copy must keep owner net_id");
            assert_eq!(nid, tide_net_id);
            assert!(seat >= 1, "must never report seat 0 after mark_copy_lost, got {seat}");
        });

        // 5. Re-mark spawned and verify `expire_timed_out_remotes` does NOT orphan the copy
        //    while Andy is seated inside as a passenger (`seat = 1`).
        assert!(module.mark_copy_spawned(
            tide_net_id,
            copy_ent,
            0x4_0010,
            SpawnPath::AsyncCreate,
            t0 + Duration::from_millis(250),
        ));
        let passenger_seat1 = LocalVehicleInput {
            local_ped: 0x2000_0016,
            local_pos: [50.0, -80.0, 12.0],
            vehicle_entity: copy_ent,
            seat: Some(1),
            remote_driver_present: true,
            ..LocalVehicleInput::default()
        };
        module.step_local_input(
            &passenger_seat1,
            &outbound,
            t0 + Duration::from_millis(300),
            0,
            None,
            Some(&log),
        );
        assert_eq!(
            module.expire_timed_out_remotes(t0 + Duration::from_secs(20), Some(&log)),
            0,
            "must not expire a remote copy while the local player is sitting inside it"
        );
        assert_eq!(module.remote_owner(tide_net_id), Some(15));
        assert_eq!(queues.outbound_states.len(), 0);
        world::with_world(|w| {
            assert_eq!(w.local_vehicle, Some((tide_net_id, 1)));
        });

        log.shutdown();
        let text = std::fs::read_to_string(&log_path).expect("read log");
        assert!(
            !text.contains("assigned local net_id"),
            "passenger in remote copy must never assign a local net_id:\n{text}"
        );
    }

    #[test]
    fn overlapping_vehicle_same_model_while_remote_driver_present_is_never_claimed_or_reported_seat_0()
    {
        world::clear();
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp_overlap_guard.log");
        let log = LogHandle::start(log_path.clone(), dir.path().join("profile.log"));

        // Tide (#24) near Andy's (#23) copy `0x170001` (same model `0x65a46d35b8a9cfad`).
        let mut module = VehiclesModule::new(Some(log.clone()));
        module.on_session_start(&start_info(24));
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let t0 = Instant::now();

        let andy_net_id = (23u32 << 16) | 1; // 0x170001
        let andy_copy_ent = 0x25720_C200u64;
        let model = 0x65A4_6D35_B8A9_CFADu64;
        let mut remote_state = sample_remote_state(andy_net_id, 23, model);
        remote_state.pos = [100.0, 200.0, 15.0];

        assert!(module.on_vehicle_state_at(1, 100, remote_state, t0));
        assert!(module.mark_copy_spawned(
            andy_net_id,
            andy_copy_ent,
            0x4_01C2,
            SpawnPath::AsyncCreate,
            t0,
        ));
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 100,
            msg: PlayerStateMsg {
                player_id: 23,
                state: PlayerState {
                    flags: pflag::IN_VEHICLE,
                    vehicle_net_id: andy_net_id,
                    seat: 0,
                    ..PlayerState::default()
                },
            },
        });

        // 1. Different entity pointer at Andy's exact position with the exact same model while
        //    Andy is actively driving -> MUST NOT claim, MUST NOT emit VehicleState, MUST NOT
        //    report seat 0!
        let overlapping_ent = 0x2571F_0F00u64;
        let mut overlap_snap = sample_snapshot(overlapping_ent, model, GameVehicleClass::Road);
        overlap_snap.transform.pos = [100.4, 200.2, 15.0]; // 0.45 m from Andy's copy
        let overlap_input = LocalVehicleInput {
            local_ped: 0x10003_0200,
            local_pos: [100.4, 200.2, 15.0],
            vehicle_entity: overlapping_ent,
            vehicle_model: model,
            seat: Some(0),
            snapshot: Some(overlap_snap),
            remote_driver_present: true,
            ..LocalVehicleInput::default()
        };
        module.step_local_input(
            &overlap_input,
            &outbound,
            t0 + Duration::from_millis(50),
            0,
            None,
            Some(&log),
        );
        assert_eq!(module.active_driver_net_id(), None);
        assert_eq!(queues.outbound_states.len(), 0);
        world::with_world(|w| {
            let (nid, seat) = w.local_vehicle.expect("must report Andy's remote net_id");
            assert_eq!(nid, andy_net_id);
            assert!(seat >= 1, "overlapping copy must never report seat 0, got {seat}");
        });

        // 2. Tide's OWN separate car of the same model parked 10 m away -> legitimately claimed!
        let mut own_snap = sample_snapshot(overlapping_ent, model, GameVehicleClass::Road);
        own_snap.transform.pos = [110.0, 200.0, 15.0]; // 10 m away from Andy's copy
        let own_car_input = LocalVehicleInput {
            local_ped: 0x10003_0200,
            local_pos: [110.0, 200.0, 15.0],
            vehicle_entity: overlapping_ent,
            vehicle_model: model,
            seat: Some(0),
            snapshot: Some(own_snap),
            remote_driver_present: false,
            ..LocalVehicleInput::default()
        };
        module.step_local_input(
            &own_car_input,
            &outbound,
            t0 + Duration::from_millis(100),
            0,
            None,
            Some(&log),
        );
        let expected_local_id = (24u32 << 16) | 1;
        assert_eq!(module.active_driver_net_id(), Some(expected_local_id));
        world::with_world(|w| {
            assert_eq!(w.local_vehicle, Some((expected_local_id, 0)));
        });

        log.shutdown();
    }

    #[test]
    fn local_vehicle_looks_tracker_sends_on_enter_debounces_changes_and_resends_for_newcomer() {
        use gottwoapples_game::vehicle::{SLOT_LIVERY, SLOT_PAINT_PRIMARY};

        let t0 = Instant::now();
        let mut tracker = LocalVehicleLooksTracker::default();
        let net_id = 0x0001_0001;
        let model = 0xC09C_A200_0000_0001;

        let cop_v1 = VehicleLooks {
            kit: 0x0010_C090,
            preset: 0x0020_C091,
            parts: vec![
                (0xBC96_A7E5, 0xAAAA_0003), // lightbar
                (SLOT_LIVERY, 0xAAAA_0002),
                (SLOT_PAINT_PRIMARY, 0xAAAA_0001),
            ],
            parts_complete: true,
            extras_mask: None,
            dirt_level: None,
        };

        // 1. First non-empty reading emits immediately as v1 with paint & livery ordered first.
        assert!(tracker.poll_due(Some(net_id), t0));
        let sent1 = tracker
            .observe(net_id, model, &cop_v1, t0)
            .expect("first non-empty look must emit immediately");
        assert_eq!(sent1.net_id, net_id);
        assert_eq!(sent1.version, 1);
        assert_eq!(sent1.kit, 0x0010_C090);
        assert_eq!(sent1.preset, 0x0020_C091);
        assert!(sent1.parts_complete());
        assert_eq!(sent1.parts[0].slot_hash, SLOT_PAINT_PRIMARY);
        assert_eq!(sent1.parts[1].slot_hash, SLOT_LIVERY);

        // 2. Unchanged reads (even with permuted part order) emit nothing.
        let mut permuted = cop_v1.clone();
        permuted.parts.reverse();
        assert_eq!(
            tracker.observe(net_id, model, &permuted, t0 + Duration::from_millis(600)),
            None
        );

        // 3. Transient empty read is ignored cleanly.
        assert_eq!(
            tracker.observe(
                net_id,
                model,
                &VehicleLooks::default(),
                t0 + Duration::from_millis(1200)
            ),
            None
        );

        // 4. Rapid browsing changes are debounced; emits v2 only once settled >= VEHICLE_LOOKS_DEBOUNCE.
        let mut modded_a = cop_v1.clone();
        modded_a.parts.push((0x8CB8_1681, 0xBBBB_0001));
        let mut modded_b = cop_v1.clone();
        modded_b.parts.push((0x8CB8_1681, 0xBBBB_0002));
        assert_eq!(
            tracker.observe(net_id, model, &modded_a, t0 + Duration::from_millis(1800)),
            None
        );
        assert_eq!(
            tracker.observe(net_id, model, &modded_b, t0 + Duration::from_millis(2000)),
            None
        );
        assert_eq!(
            tracker.observe(net_id, model, &modded_b, t0 + Duration::from_millis(2200)),
            None
        );
        let sent2 = tracker
            .observe(net_id, model, &modded_b, t0 + Duration::from_millis(2450))
            .expect("settled change must emit v2");
        assert_eq!(sent2.version, 2);
        assert!(sent2.parts.iter().any(|p| p.item_hash == 0xBBBB_0002));

        // 5. Newcomer join triggers coalesced resend with SAME version (no version bump).
        let join_at = t0 + Duration::from_millis(3000);
        tracker.on_newcomer_joined(join_at);
        assert!(tracker.take_newcomer_resend(join_at + Duration::from_millis(100)).is_none());
        let resend = tracker
            .take_newcomer_resend(join_at + VEHICLE_LOOKS_NEWCOMER_RESEND_COALESCE)
            .expect("coalesced newcomer resend must fire");
        assert_eq!(resend, sent2);
        assert!(tracker.take_newcomer_resend(join_at + Duration::from_secs(1)).is_none());

        // 6. Leaving and re-entering the same vehicle preserves monotonic version (v3).
        tracker.on_leave_driver_seat();
        let sent3 = tracker
            .observe(net_id, model, &modded_b, t0 + Duration::from_millis(5000))
            .expect("re-entering car must emit immediately with next version");
        assert_eq!(sent3.version, 3);
    }

    #[test]
    fn remote_vehicle_looks_waits_for_model_load_reapplies_after_respawn_and_logs_once() {
        use gottwoapples_game::vehicle::{
            SLOT_LIVERY, SLOT_PAINT_PRIMARY, VehicleLooksApplyReport,
        };
        use gottwoapples_mp_proto::ReliableEvent;

        world::clear();
        let mut module = VehiclesModule::new(None);
        module.on_session_start(&start_info(2));

        let t0 = Instant::now();
        let cop_net_id = 0x0001_0001;
        let cop_model = 0xC09C_A200_0000_0001;
        let cop_v1 = VehicleLooksState {
            net_id: cop_net_id,
            version: 1,
            model: cop_model,
            kit: 0x0010_C090,
            preset: 0x0020_C091,
            flags: vlook_flag::PARTS_COMPLETE,
            parts: vec![
                VehicleLooksPart {
                    slot_hash: SLOT_PAINT_PRIMARY,
                    item_hash: 0xAAAA_0001,
                },
                VehicleLooksPart {
                    slot_hash: SLOT_LIVERY,
                    item_hash: 0xAAAA_0002,
                },
                VehicleLooksPart {
                    slot_hash: 0xBC96_A7E5,
                    item_hash: 0xAAAA_0003,
                },
            ],
            extras_mask: None,
            dirt_level: None,
        };

        // 1. Late-joiner ordering: VehicleLooks arrives BEFORE first VehicleState.
        module.on_message(&InboundMsg::ReliableEvent(ReliableEvent {
            event_seq: 0,
            sender_id: 1,
            payload: EventPayload::VehicleLooks(cop_v1.clone()),
        }));
        assert_eq!(module.remote_looks(cop_net_id), Some(&cop_v1));
        assert_eq!(module.counters().looks_in, 1);

        // First VehicleState creates RemoteVehicle and attaches cached pending looks.
        assert!(module.on_vehicle_state_at(
            1,
            100,
            sample_remote_state(cop_net_id, 1, cop_model),
            t0,
        ));
        assert_eq!(module.remote_looks(cop_net_id), Some(&cop_v1));
        assert!(module.remote_looks_due(cop_net_id, t0));

        // 2. Spawn copy -> looks due immediately; NotReady (model still loading) retries silently.
        assert!(module.mark_copy_spawned(
            cop_net_id,
            0x3000_0001,
            0x4_0001,
            SpawnPath::AsyncCreate,
            t0,
        ));
        let rv = module.remotes.get_mut(&cop_net_id).unwrap();
        let not_ready = rv.looks.record_outcome(
            cop_net_id,
            VehicleLooksApplyOutcome::NotReady {
                model_loaded: false,
                has_draw_handler: false,
                has_mod_comp: false,
            },
            t0,
        );
        assert!(not_ready.log_line.is_none());
        assert!(!not_ready.reset_siren);
        assert!(!rv.looks.is_done());
        assert!(!rv.looks.is_due(cop_model, t0 + Duration::from_millis(100)));
        assert!(rv.looks.is_due(cop_model, t0 + VEHICLE_LOOKS_NOT_READY_RETRY));

        // 3. Once model & mod component load, preset + items apply -> converges, resets siren,
        //    logs ONCE with applied details, and stops retrying.
        let converged_report = VehicleLooksApplyReport {
            comp: 0x5000_1234,
            kit_before: 0x0010_0001,
            kit_after: 0x0010_C090,
            preset_before: 0x0020_0001,
            preset_after: 0x0020_C091,
            preset_applied: true,
            items_added: 2,
            converged: true,
            ..VehicleLooksApplyReport::default()
        };
        let applied = rv.looks.record_outcome(
            cop_net_id,
            VehicleLooksApplyOutcome::Applied(converged_report),
            t0 + VEHICLE_LOOKS_NOT_READY_RETRY,
        );
        assert!(applied.reset_siren, "preset/items apply must reset siren state for lightbar");
        assert!(applied.counted_applied);
        assert!(!applied.counted_failed);
        let line = applied.log_line.expect("must log applied summary once");
        assert!(line.contains("looks applied"), "{line}");
        assert!(line.contains("livery=0xaaaa0002"), "{line}");
        assert!(rv.looks.is_done());
        assert_eq!(rv.looks.applied_version(), Some(1));
        assert!(!rv.looks.is_due(cop_model, t0 + Duration::from_secs(60)));

        // Duplicate same-version looks must not re-arm apply.
        assert!(!rv.looks.accept(1, cop_v1.clone()));
        assert!(rv.looks.is_done());

        // 4. Respawn after copy loss MUST re-arm apply for the new entity!
        module.mark_copy_lost(cop_net_id, t0 + Duration::from_secs(5), false, None);
        assert!(module.mark_copy_spawned(
            cop_net_id,
            0x3000_0002,
            0x4_0002,
            SpawnPath::AsyncCreate,
            t0 + Duration::from_secs(6),
        ));
        assert!(
            module.remote_looks_due(cop_net_id, t0 + Duration::from_secs(6)),
            "respawned copy must re-apply vehicle looks"
        );

        // 5. Partial/failing apply retries up to VEHICLE_LOOKS_MAX_APPLY_TRIES and logs ONCE on give-up.
        let mut fail_state = RemoteVehicleLooksState::default();
        assert!(fail_state.accept(1, cop_v1.clone()));
        let partial = VehicleLooksApplyReport {
            comp: 0x5000_5678,
            items_add_failed: 1,
            remaining_missing: 1,
            converged: false,
            ..VehicleLooksApplyReport::default()
        };
        let mut t = t0;
        for try_idx in 0..VEHICLE_LOOKS_MAX_APPLY_TRIES {
            let step = fail_state.record_outcome(
                cop_net_id,
                VehicleLooksApplyOutcome::Applied(partial),
                t,
            );
            if try_idx + 1 < VEHICLE_LOOKS_MAX_APPLY_TRIES {
                assert!(step.log_line.is_none());
                assert!(!fail_state.is_done());
                t += VEHICLE_LOOKS_RETRY_INTERVAL;
            } else {
                assert!(fail_state.is_done());
                assert!(step.counted_failed);
                let msg = step.log_line.expect("must log failure once on final try");
                assert!(msg.contains("looks partial/failed"), "{msg}");
                assert!(msg.contains("add_failed=1"), "{msg}");
            }
        }
        // Further calls never double-log.
        let extra = fail_state.record_outcome(
            cop_net_id,
            VehicleLooksApplyOutcome::Skipped("non-road vehicle class"),
            t,
        );
        assert!(extra.log_line.is_none());
    }

    #[test]
    fn vehicle_looks_capability_gating_and_end_to_end_server_relay_with_late_joiner() {
        use crate::net::OutboundEvent;
        use gottwoapples_game::vehicle::{SLOT_LIVERY, SLOT_PAINT_PRIMARY};

        // 1. Legacy server without caps::VEHICLE_LOOKS -> client never emits VehicleLooks.
        world::clear();
        let mut legacy_mod = VehiclesModule::new(None);
        let mut legacy_info = start_info(1);
        legacy_info.negotiated_caps = caps::ALL_V3 & !caps::VEHICLE_LOOKS;
        legacy_mod.on_session_start(&legacy_info);

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let t0 = Instant::now();
        let veh = 0x1000_9999u64;
        let model = 0xC09C_A200_0000_0001u64;
        let cop_looks = VehicleLooks {
            kit: 0x0010_C090,
            preset: 0x0020_C091,
            parts: vec![
                (SLOT_PAINT_PRIMARY, 0xAAAA_0001),
                (SLOT_LIVERY, 0xAAAA_0002),
                (0xBC96_A7E5, 0xAAAA_0003),
            ],
            parts_complete: true,
            extras_mask: None,
            dirt_level: None,
        };
        let input = LocalVehicleInput {
            local_ped: 0x2000_0001,
            local_pos: [10.0, 20.0, 30.0],
            vehicle_entity: veh,
            seat: Some(0),
            snapshot: Some(sample_snapshot(veh, model, GameVehicleClass::Road)),
            looks: Some(cop_looks.clone()),
            ..LocalVehicleInput::default()
        };
        legacy_mod.step_local_input(&input, &outbound, t0, 0, None, None);
        assert_eq!(legacy_mod.counters().looks_sent, 0);
        let mut drained = Vec::new();
        assert_eq!(queues.outbound_events.drain_into(&mut drained, 8), 0);

        // 2. Modern client -> server -> late joiner over live UDP inside HANGAR_PORT_BASE range.
        let mut cfg = ServerConfig::default();
        cfg.port = alloc_test_port();
        let server = start_server(cfg).expect("start in-process mp-server");
        let addr = format!("127.0.0.1:{}", server.port());

        let alice_target = parse_join_target(&addr).unwrap();
        let alice_net = NetClient::connect(
            alice_target,
            "Alice".into(),
            NetConfig::default(),
            None,
            None,
        )
        .unwrap();
        let alice_queues = Arc::clone(alice_net.queues());
        let alice_out = alice_queues.outbound_sender();
        let mut alice_driver = SessionDriver::new(SyncRegistry::new(vec![], None), None);
        alice_driver.attach_direct(Arc::clone(&alice_queues), &addr, "Alice", true);
        let rvas = RvaTable::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let mut b = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b, None, Instant::now());
            if alice_driver.session().state == SessionState::Connected {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(alice_driver.session().state, SessionState::Connected);
        let alice_id = alice_driver.session().local_player_id;
        assert_ne!(
            alice_driver.session().negotiated_caps & caps::VEHICLE_LOOKS,
            0
        );

        let mut alice_mod = VehiclesModule::new(None);
        let mut alice_start = start_info(alice_id);
        alice_start.negotiated_caps = alice_driver.session().negotiated_caps;
        alice_mod.on_session_start(&alice_start);
        alice_mod.step_local_input(&input, &alice_out, Instant::now(), 0, None, None);
        assert_eq!(alice_mod.counters().looks_sent, 1);
        let alice_net_id = alice_mod.active_driver_net_id().unwrap();
        let expected_v1 = game_vehicle_looks_to_proto(alice_net_id, 1, model, &cop_looks);
        // Give mp-net worker time to deliver Alice's reliable VehicleLooks to the server.
        std::thread::sleep(Duration::from_millis(100));

        // Bob joins late and must receive Alice's cached cop car VehicleLooks v1!
        let bob_target = parse_join_target(&addr).unwrap();
        let bob_net = NetClient::connect(
            bob_target,
            "Bob".into(),
            NetConfig::default(),
            None,
            None,
        )
        .unwrap();
        let bob_queues = Arc::clone(bob_net.queues());
        let seen_looks = Arc::new(std::sync::Mutex::new(None::<VehicleLooksState>));
        struct SpyLooksMod {
            inner: VehiclesModule,
            net_id: u32,
            seen: Arc<std::sync::Mutex<Option<VehicleLooksState>>>,
        }
        impl SyncModule for SpyLooksMod {
            fn name(&self) -> &'static str {
                "vehicles_spy"
            }
            fn on_session_start(&mut self, info: &SessionStartInfo) {
                self.inner.on_session_start(info);
            }
            fn on_session_end(&mut self, reason: &str) {
                self.inner.on_session_end(reason);
            }
            fn on_message(&mut self, msg: &InboundMsg) {
                self.inner.on_message(msg);
                if let Some(l) = self.inner.remote_looks(self.net_id) {
                    *self.seen.lock().unwrap() = Some(l.clone());
                }
            }
        }
        let mut bob_driver = SessionDriver::new(
            SyncRegistry::new(
                vec![Box::new(SpyLooksMod {
                    inner: VehiclesModule::new(None),
                    net_id: alice_net_id,
                    seen: Arc::clone(&seen_looks),
                })],
                None,
            ),
            None,
        );
        bob_driver.attach_direct(Arc::clone(&bob_queues), &addr, "Bob", false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let mut b = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b, None, Instant::now());
            if seen_looks.lock().unwrap().as_ref() == Some(&expected_v1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            seen_looks.lock().unwrap().as_ref(),
            Some(&expected_v1),
            "late joiner Bob must receive Alice's cached cop car VehicleLooks v1"
        );

        // Alice adds a custom mod (v2) -> Bob receives v2 live!
        let mut modded = cop_looks.clone();
        modded.parts.push((0x8CB8_1681, 0xDDDD_0001));
        let expected_v2 = game_vehicle_looks_to_proto(alice_net_id, 2, model, &modded);
        assert!(alice_out.send_reliable_event(EventPayload::VehicleLooks(expected_v2.clone())));
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let mut b = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b, None, Instant::now());
            if seen_looks.lock().unwrap().as_ref() == Some(&expected_v2) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            seen_looks.lock().unwrap().as_ref(),
            Some(&expected_v2),
            "Bob must receive Alice's updated VehicleLooks v2 live"
        );

        let _ = core::mem::size_of::<OutboundEvent>();
        bob_net.leave();
        alice_net.leave();
        bob_driver.detach_direct("Left");
        alice_driver.detach_direct("Left");
        let _ = server.stop();
    }
}
