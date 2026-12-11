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

pub mod radio;

use std::collections::{HashMap, VecDeque};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use gottwoapples_game::entity::{
    GameThread, ScriptHandle, get_script_handle, read_position_in_slab, read_position_veh,
};
use gottwoapples_game::mem::{PoolSlab, USER_MIN_ADDR, veh_read};
use gottwoapples_game::pools::WorldPools;
use gottwoapples_game::rva::RvaTable;
use gottwoapples_game::vehicle::{
    AircraftControls as GameAircraftControls, ApplyVehicleOptions, DriverInputs as GameDriverInputs,
    LandingGearState as GameLandingGearState, MotionCommand, ReadVehicleOptions, ReleaseOptions,
    RemoteVehicleTarget, SpawnCompletion, SpawnDiagnostics, SpawnPath, SpawnPurpose, SpawnResult,
    StatusApplyReport, VehicleClass as GameVehicleClass, VehicleControls as GameVehicleControls,
    VehicleCopyState, VehicleLightsRaw, VehicleRadio as GameVehicleRadio, VehicleSnapshot,
    VehicleSpawner, WireVehicleState, apply_vehicle, classify, read_car_parts_with_handle,
    read_vehicle, read_vehicle_seats, release_vehicle_copy, spawn_vehicle_copy, vdoor,
    write_neutral_car_inputs,
};
use gottwoapples_mp_proto::{
    AircraftControls, DEFAULT_VEHICLE_TICK_HZ, DriverInputs, LandingGearState, VehicleClass,
    VehicleControls, VehicleRadio, VehicleState, caps, seq_older, vflag,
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
/// Always logs the very first lights apply and the very first doors apply on a copy,
/// then rate-limits subsequent log lines to at most once per [`STATUS_LOG_COOLDOWN`].
#[derive(Clone, Copy, Debug, Default)]
pub struct StatusLogState {
    lights_logged: bool,
    last_lights_log: Option<Instant>,
    doors_logged: bool,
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
        let allow = !self.doors_logged
            || self
                .last_doors_log
                .is_none_or(|t| now.saturating_duration_since(t) >= STATUS_LOG_COOLDOWN);
        if !allow {
            return None;
        }
        let first_tag = if !self.doors_logged { " (first)" } else { "" };
        self.doors_logged = true;
        self.last_doors_log = Some(now);
        Some(format!(
            "[sync_vehicles] copy net_id={net_id:#x} doors applied{first_tag}: opened={:#04x} shut={:#04x} mask={:#04x}",
            status.doors_opened,
            status.doors_shut,
            target_doors & vdoor::STANDARD_MASK,
        ))
    }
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
    /// Normalized seat (`0` = driver/pilot, `1..=15` = passenger); `None` on foot / unknown.
    pub seat: Option<u8>,
    /// Live vehicle snapshot (required when driving to emit `VehicleState`).
    pub snapshot: Option<VehicleSnapshot>,
    /// Sampled car radio state when driving.
    pub radio: Option<VehicleRadio>,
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
    session_epoch: Instant,
    next_counter: u16,

    /// Stable mapping from local vehicle `CVehicle*` -> assigned `net_id` while we reuse it.
    local_entity_ids: HashMap<u64, LocalVehicleRecord>,
    /// Tracked local open-door bitmask per vehicle `CVehicle*` (used as fallback when live
    /// `veh_get_door_angle_ratio_h` is not populated in `rvas.json`).
    local_doors_open: HashMap<u64, u8>,
    /// `net_id` of the vehicle the local player is actively driving right now (`None` when not driver).
    active_driver_net_id: Option<u32>,
    last_send_at: Option<Instant>,
    local_cached_veh: u64,
    local_cached_handle: Option<ScriptHandle>,
    local_radio_tracker: RadioSendTracker,
    local_lights_stabilizer: LocalLightsStabilizer,
    local_lights_log: LocalLightsLogState,
    local_doors_log: LocalDoorsLogState,

    /// Remote vehicles tracked by `net_id` (strictly one copy per `net_id`).
    remotes: HashMap<u32, RemoteVehicle>,
    /// Latest vehicle `net_id` each remote player reported driving (`seat == 0`) via `PlayerState`.
    remote_player_driving: HashMap<u16, Option<u32>>,
    /// Copies queued for leak-free release on the game thread (e.g. from `on_roster_change`).
    pending_releases: Vec<PendingRelease>,

    /// Game-thread pool slabs & guaranteed-fallback spawner.
    pools: WorldPools,
    spawner: VehicleSpawner,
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
            session_epoch: Instant::now(),
            next_counter: 1,
            local_entity_ids: HashMap::new(),
            local_doors_open: HashMap::new(),
            active_driver_net_id: None,
            last_send_at: None,
            local_cached_veh: 0,
            local_cached_handle: None,
            local_radio_tracker: RadioSendTracker::default(),
            local_lights_stabilizer: LocalLightsStabilizer::default(),
            local_lights_log: LocalLightsLogState::default(),
            local_doors_log: LocalDoorsLogState::default(),
            remotes: HashMap::new(),
            remote_player_driving: HashMap::new(),
            pending_releases: Vec::new(),
            pools: WorldPools::new(),
            spawner: VehicleSpawner::new(),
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
        self.active_driver_net_id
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
            || self.active_driver_net_id == Some(state.net_id)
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

        let mut owner_changed = false;
        let mut created_new = false;
        let accepted = {
            let entry = self.remotes.entry(net_id).or_insert_with(|| {
                created_new = true;
                let mut rv = RemoteVehicle::new(net_id, new_owner, new_model, now);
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

        if let Some((ent, _)) = adopted_local {
            self.local_entity_ids.remove(&ent);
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

        // 1. On foot: stop sending and clear local vehicle world state.
        if cur_veh == 0 {
            if let Some(prev_id) = self.active_driver_net_id.take() {
                self.local_radio_tracker.reset();
                self.local_lights_stabilizer.reset();
                self.local_lights_log.reset();
                self.local_doors_log.reset();
                self.log_info(
                    logger,
                    format!("[sync_vehicles] left driver seat of net_id={prev_id:#x}"),
                );
            }
            world::with_world(|w| {
                w.local_vehicle = None;
                w.local_vehicle_entity = 0;
            });
            return;
        }

        // 2. Check if the local player is sitting inside one of our remote copies.
        let remote_copy_net_id = self
            .remotes
            .iter()
            .find(|(_, rv)| rv.lifecycle.live_entity() == cur_veh)
            .map(|(&id, _)| id);

        if let Some(copy_net_id) = remote_copy_net_id {
            let seat_idx = seat.unwrap_or(1);

            // Passenger seat (`seat >= 1`): report in `world.local_vehicle`, do NOT take over,
            // do NOT send `VehicleState`, keep syncing the copy from its owner.
            if seat_idx != 0 {
                if let Some(prev_id) = self.active_driver_net_id.take() {
                    self.local_radio_tracker.reset();
                    self.local_lights_stabilizer.reset();
                    self.local_lights_log.reset();
                    self.local_doors_log.reset();
                    self.log_info(
                        logger,
                        format!(
                            "[sync_vehicles] moved to passenger seat {seat_idx} of copy net_id={copy_net_id:#x} (stopped driving {prev_id:#x})"
                        ),
                    );
                }
                world::with_world(|w| {
                    w.local_vehicle = Some((copy_net_id, seat_idx));
                    w.local_vehicle_entity = cur_veh;
                });
                return;
            }

            // Driver seat (`seat == 0`) of a remote copy: check takeover condition.
            if self.can_take_over_remote(copy_net_id, now) {
                self.take_over_remote_copy(copy_net_id, cur_veh, input, game_ctx, logger);
                // Fall through to local driver send below using the preserved `copy_net_id`!
            } else {
                // Previous owner is still actively driving: never drive the copy with
                // `apply_vehicle` while we sit in seat 0, and wait to take over until they stop.
                self.active_driver_net_id = None;
                world::with_world(|w| {
                    w.local_vehicle = Some((copy_net_id, 0));
                    w.local_vehicle_entity = cur_veh;
                });
                return;
            }
        }

        // 3. Non-copy vehicle (or a remote copy we just took over).
        if seat != Some(0) {
            // Passenger in a non-copy vehicle: stop sending; expose net_id if we previously
            // assigned one to this vehicle.
            if let Some(prev_id) = self.active_driver_net_id.take() {
                self.local_radio_tracker.reset();
                self.local_lights_stabilizer.reset();
                self.local_lights_log.reset();
                self.local_doors_log.reset();
                self.log_info(
                    logger,
                    format!("[sync_vehicles] left driver seat of net_id={prev_id:#x}"),
                );
            }
            let known_id = self.local_entity_ids.get(&cur_veh).map(|r| r.net_id);
            world::with_world(|w| {
                w.local_vehicle = known_id.zip(seat);
                w.local_vehicle_entity = cur_veh;
            });
            return;
        }

        // Local player is DRIVER (`seat == Some(0)`).
        let snap_model = input.snapshot.as_ref().map_or(0, |s| s.model);
        let snap_ent_id = input.snapshot.as_ref().map_or(0, |s| s.entity_id);
        let net_id = self.resolve_or_assign_local_net_id(cur_veh, snap_ent_id, snap_model, logger);

        if self.active_driver_net_id != Some(net_id) {
            self.active_driver_net_id = Some(net_id);
            self.last_send_at = None;
            self.local_radio_tracker.reset();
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

        // Release forced road carinput once so our own local driver controls aren't fought.
        if rv.copy_state.car_input.active
            && let Some((gt, base, rvas, veh_slab)) = game_ctx
            && classify(entity, veh_slab, rvas).is_road_or_bike()
        {
            let _ = write_neutral_car_inputs(gt, base, rvas, veh_slab, entity, false);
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

        self.insert_local_entity_record(
            entity,
            LocalVehicleRecord {
                entity_id,
                model,
                net_id,
            },
        );
        self.active_driver_net_id = Some(net_id);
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
        if self.local_entity_ids.len() >= MAX_LOCAL_ENTITY_CACHE
            && !self.local_entity_ids.contains_key(&entity)
            && let Some(&evict) = self
                .local_entity_ids
                .keys()
                .find(|&&k| Some(self.local_entity_ids[&k].net_id) != self.active_driver_net_id)
        {
            self.local_entity_ids.remove(&evict);
        }
        self.local_entity_ids.insert(entity, rec);
    }

    /// Expires remote vehicles that have been silent for >= [`REMOTE_VEHICLE_TIMEOUT`] (10 s),
    /// removing them from `self.remotes` and `world.vehicle_copies` and queueing any live copies
    /// for leak-free release.
    pub fn expire_timed_out_remotes(&mut self, now: Instant, logger: Option<&LogHandle>) -> usize {
        let expired: Vec<u32> = self
            .remotes
            .iter()
            .filter(|(_, rv)| now.saturating_duration_since(rv.last_rx_at) >= REMOTE_VEHICLE_TIMEOUT)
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
        rv.radio_apply.reset();
        rv.last_destroy_check = None;
        self.counters.spawns += 1;
        if path == SpawnPath::CheatFallback {
            self.counters.fallback_spawns += 1;
        }
        let owner_id = rv.owner_id;
        let model = rv.model;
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
            let _ = release_vehicle_copy(gt, base, rvas, veh_slab, rel.entity, &opts);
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
            return out;
        }

        // Normalized seat occupancy (0..=15, driver_seat_raw -> 0 per S4 Rank 4).
        let seats = read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, cur_veh);
        out.seat = seats.seat_of_ped(local_ped).or_else(|| {
            if seats.driver == Some(local_ped) {
                Some(0)
            } else if seats.max_seats == 0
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
        // discovering a brand-new local vehicle.
        let need_snapshot = out.seat == Some(0)
            && (self.is_send_due(now)
                || !self.local_entity_ids.contains_key(&cur_veh)
                || self.active_driver_net_id.is_none());
        if need_snapshot {
            let mut opts = ReadVehicleOptions::local_driver(local_ped, self.local_cached_handle);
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
                "[sync_vehicles] copies={}/{} in={} (drop={}) out={} snaps={} spawns={} fallback={} refusals={} releases={} respawns={} takeovers={} radio(tx={},rx={})",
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
        self.session_epoch = Instant::now();
        self.next_counter = 1;
        self.local_entity_ids.clear();
        self.local_doors_open.clear();
        self.active_driver_net_id = None;
        self.last_send_at = None;
        self.local_cached_veh = 0;
        self.local_cached_handle = None;
        self.local_radio_tracker.reset();
        self.local_lights_stabilizer.reset();
        self.local_lights_log.reset();
        self.local_doors_log.reset();
        self.remotes.clear();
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
                "[sync_vehicles] session started (local_id={}, tick_hz={}, radio={})",
                self.local_player_id, self.vehicle_tick_hz, self.radio_enabled
            ),
        );
    }

    fn on_session_end(&mut self, reason: &str) {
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
        self.active_driver_net_id = None;
        self.last_send_at = None;
        self.local_cached_veh = 0;
        self.local_cached_handle = None;
        self.local_radio_tracker.reset();
        self.local_lights_stabilizer.reset();
        self.local_lights_log.reset();
        self.local_doors_log.reset();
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
                    let driving = if msg.state.in_vehicle()
                        && msg.state.vehicle_net_id != 0
                        && msg.state.seat == 0
                    {
                        Some(msg.state.vehicle_net_id)
                    } else {
                        None
                    };
                    self.remote_player_driving.insert(msg.player_id, driving);
                }
            }
            _ => {}
        }
    }

    fn on_roster_change(&mut self, change: &RosterChange, _roster: &[RosterPlayer]) {
        if let RosterChange::Left { player_id, .. } = *change {
            self.remote_player_driving.remove(&player_id);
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
                local_input.seat,
            );
        }

        if ctx.budget.allow_p1() {
            self.maybe_log_diag_summary(ctx.now, ctx.logger);
        }
    }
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
}
