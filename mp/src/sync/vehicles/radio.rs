// SPDX-License-Identifier: GPL-3.0-or-later
//! Car radio sync ported from v2 co-op (`src/hook.rs:5671-6128`, `src/coop/sync.rs:575-789`,
//! `src/coop/cars.rs:59-64, 740-769`) using zero-syscall Tier 2 `veh_read` and instance-owned
//! state (zero process-lifetime statics).
//!
//! Architecture:
//! - **Sender (`RadioSendTracker` + `read_vehicle_radio`)**: reads the local vehicle's radio
//!   emitter directly (never personal/phone radio), sends immediately on enable/station/track
//!   change or `> 1500 ms` track-time jump, otherwise heartbeats every `2500 ms` while ON and
//!   `5000 ms` while OFF.
//! - **Receiver Step A (`RadioApply` + priority-4 emitter override)**: tunes remote vehicle copies
//!   ON/OFF to match the driver's station on edges, post-exit passenger grace (`750 ms`), and
//!   periodic re-verification (`2000 ms`).
//! - **Receiver Step B (`pick_station_authority` + `plan_track_sync`)**: selects at most one
//!   winning copy per shared station (passenger copy always wins; never hijacks a station the
//!   local player is driving with; otherwise nearest audible copy within `35 m`), then forces
//!   the track or seeks with hysteresis (`2 s` drift threshold, `4 s` seek / `3 s` force
//!   cooldowns, `2 s` near-end guard, up to `5 s` latency compensation).

use std::time::{Duration, Instant};

use gottwoapples_game::entity::GameThread;
use gottwoapples_game::mem::{USER_MIN_ADDR, veh_read};
use gottwoapples_game::rva::RvaTable;
use gottwoapples_mp_proto::{
    RADIO_ENABLED, RADIO_HAS_TRACK, RADIO_HEARTBEAT_OFF_MS, RADIO_HEARTBEAT_ON_MS,
    RADIO_TIME_JUMP_MS, VehicleRadio,
};

use crate::logger::LogHandle;

// ---------------------------------------------------------------------------
// Verified GTA VI Xbox Series 1.0.2.1 radio offsets, constants, and RVAs
// (docs/research/radio/NOTES.md, config/rvas.json)
// ---------------------------------------------------------------------------

/// `joaat("OFF")` — GTA VI's "radio off" station hash.
pub const HASH_RADIO_OFF: u32 = 0x077E_9145;
/// Periodic emitter re-verification interval (ms), in case ambient spawns or exit logic reset it.
pub const RADIO_REVERIFY_MS: f64 = 2000.0;
/// Grace window after leaving a friend's copy car as passenger where any emitter reset is
/// restored immediately (ms).
pub const RADIO_POST_EXIT_MS: f64 = 750.0;
/// Maximum distance (m) at which a non-seated friend's car can claim station track authority.
pub const RADIO_AUDIBLE_RANGE_M: f32 = 35.0;
/// Drift threshold (s) before seeking on the same song.
pub const RADIO_SEEK_THRESHOLD_S: f64 = 2.0;
/// Minimum interval (ms) between seeks on the same station.
pub const RADIO_SEEK_COOLDOWN_MS: f64 = 4000.0;
/// Minimum interval (ms) after forcing a track on a station (buffering/streaming debounce).
pub const RADIO_FORCE_COOLDOWN_MS: f64 = 3000.0;
/// Do not seek when within this many seconds of the end of the current track.
pub const RADIO_NEAR_END_GUARD_S: f64 = 2.0;
/// Upper bound (ms) on latency compensation applied to `sent_server_ms`.
pub const RADIO_MAX_LATENCY_COMP_MS: i32 = 5000;

const RADIO_MGR_IS_DRIVER_OFF: u64 = 0xFFF;
const RADIO_EMITTER_ACTIVE_STATION_OFF: u64 = 0x1C0;
const RADIO_EMITTER_TUNED_HASH_OFF: u64 = 0x380;
const RADIO_EMITTER_RETUNE_STATE_OFF: u64 = 0x38C;
const RADIO_EMITTER_IS_ON_OFF: u64 = 0x3D7;
const RADIO_STATION_ID_OFF: u64 = 0x08;
const RADIO_STATION_SETTINGS_OFF: u64 = 0x360;
const RADIO_TRACK_LIST_SETTINGS_OFF: u64 = 0x2F0;
const RADIO_TRACK_SOUND_SETTINGS_OFF: u64 = 0x2F8;
const RADIO_META_NAME_HASH_OFF: u64 = 0x08;
const RADIO_META_TYPE_SOUND: i32 = 0x0F;
const RADIO_META_TYPE_TRACK_LIST: u32 = 0x1C;
const RADIO_PRIO_PLAYER_WHEEL: i32 = 4;
const RADIO_STATE_ON: u64 = 0x0000_0001_0000_0001;
const RADIO_STATE_OFF: u64 = 0x0000_0002_0000_0002;

// Verified 1.0.2.1 defaults (config/rvas.json:233, 926-927, 1049-1064).
const RVA_G_RADIO_AUDIO_ENTITY: u64 = 0x0AB5_CDF8;
const RVA_VEH_HAS_RADIO_PLAYER: u64 = 0x0512_3680;
const RVA_VEH_GET_EMITTER_CONST: u64 = 0x04FD_45C0;
const RVA_VEH_GET_EMITTER_MUT: u64 = 0x0183_B510;
const RVA_RADIO_MGR_FIND_STATION_BY_HASH: u64 = 0x009C_9040;
const RVA_RADIO_OVERRIDE_CTOR: u64 = 0x014E_4890;
const RVA_RADIO_EMITTER_PUSH_OVERRIDE: u64 = 0x014E_4FC0;
const RVA_STATION_GET_CURRENT_TRACK: u64 = 0x0510_3000;
const RVA_TRACK_GET_CURRENT_TIME: u64 = 0x051D_3B90;
const RVA_TRACK_GET_DURATION: u64 = 0x04FC_4550;
const RVA_STATION_CLOCK_LOOKUP: u64 = 0x051D_3C40;
const RVA_STATION_SKIP_CURRENT_TRACK_TO_TIME: u64 = 0x0246_0B30;
const RVA_STATION_FIND_SOUND: u64 = 0x0246_07A0;
const RVA_STATION_CLEAR_QUEUE: u64 = 0x0243_03A0;
const RVA_STATION_ENQUEUE_TRACK: u64 = 0x0245_E150;
const RVA_TRACK_REQ_CTOR: u64 = 0x009B_2EC0;
const RVA_AUDIO_META_LOOKUP_SLOT: u64 = 0x0508_6440;
const RVA_GET_GAME_DAT_MGR: u64 = 0x04DD_B100;
const RVA_GAME_DAT_LOOKUP_CLASS: u64 = 0x04E7_E0F0;

#[repr(C, align(16))]
struct RadioOverrideBuf([u8; 0x40]);

#[repr(C, align(16))]
struct RadioTrackReqBuf([u8; 0x50]);

/// Resolves a radio RVA from `rvas.json`, respecting explicit `"0x0"` disables and returning `0`
/// when `rvas` is unloaded (e.g. headless tests).
#[inline]
fn radio_rva(rvas: &RvaTable, key: &str, default_1021: u64) -> u64 {
    if !rvas.loaded {
        return 0;
    }
    if rvas.get_raw(key) == Some(0) {
        return 0;
    }
    rvas.get(key).unwrap_or(default_1021)
}

#[inline]
fn radio_global_rva(rvas: &RvaTable) -> u64 {
    if !rvas.loaded {
        return 0;
    }
    if rvas.get_raw("g_radio_audio_entity") == Some(0) {
        return 0;
    }
    if rvas.g_radio_audio_entity != 0 {
        rvas.g_radio_audio_entity
    } else {
        rvas.get("g_radio_audio_entity")
            .unwrap_or(RVA_G_RADIO_AUDIO_ENTITY)
    }
}

// ---------------------------------------------------------------------------
// Pure radio state machines (unit-tested with zero game dependencies)
// ---------------------------------------------------------------------------

/// Normalizes a raw radio reading from the game emitter into a wire [`VehicleRadio`].
pub fn normalize_radio_reading(
    enabled: bool,
    station_hash: u32,
    track: Option<(u32, u32, f64)>,
    sent_server_ms: u32,
) -> VehicleRadio {
    if !enabled || station_hash == 0 || station_hash == HASH_RADIO_OFF {
        return VehicleRadio {
            flags: 0,
            station_hash: 0,
            track_list_hash: 0,
            track_sound_hash: 0,
            track_time_ms: 0,
            sent_server_ms,
        };
    }
    let mut rad = VehicleRadio {
        flags: RADIO_ENABLED,
        station_hash,
        track_list_hash: 0,
        track_sound_hash: 0,
        track_time_ms: 0,
        sent_server_ms,
    };
    if let Some((list_hash, sound_hash, cur_s)) = track
        && list_hash != 0
        && sound_hash != 0
        && cur_s.is_finite()
    {
        rad.flags |= RADIO_HAS_TRACK;
        rad.track_list_hash = list_hash;
        rad.track_sound_hash = sound_hash;
        rad.track_time_ms = (cur_s.max(0.0) * 1000.0).min(f64::from(u32::MAX)) as u32;
    }
    rad
}

/// Decides when to attach `VehicleRadio` to an outgoing `VehicleState` packet:
/// - Immediately on first read, any enable/station/track change, or `> 1500 ms` track-time jump.
/// - Otherwise every `2500 ms` while ON (`5000 ms` while OFF).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RadioSendTracker {
    last_sent: Option<(VehicleRadio, f64)>,
}

impl RadioSendTracker {
    pub fn reset(&mut self) {
        self.last_sent = None;
    }

    pub fn step(&mut self, read: Option<VehicleRadio>, now_ms: f64) -> Option<VehicleRadio> {
        let r = read?;
        let due = match self.last_sent {
            None => true,
            Some((prev, prev_t)) => {
                let changed = r.enabled() != prev.enabled()
                    || r.station_hash != prev.station_hash
                    || r.has_track() != prev.has_track()
                    || r.track_sound_hash != prev.track_sound_hash
                    || r.track_list_hash != prev.track_list_hash;
                let elapsed_ms = (now_ms - prev_t).max(0.0);
                let time_jumped = r.has_track() && prev.has_track() && {
                    let expected = i64::from(prev.track_time_ms) + elapsed_ms.round() as i64;
                    (i64::from(r.track_time_ms) - expected).abs() > RADIO_TIME_JUMP_MS
                };
                let heartbeat = if r.enabled() {
                    RADIO_HEARTBEAT_ON_MS
                } else {
                    RADIO_HEARTBEAT_OFF_MS
                };
                changed || time_jumped || elapsed_ms >= heartbeat
            }
        };
        if due {
            self.last_sent = Some((r, now_ms));
            Some(r)
        } else {
            None
        }
    }
}

/// Emitter-level action to apply to a remote vehicle copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioEmitterAction {
    None,
    TurnOff,
    TuneOn(u32),
}

/// Per-copy-car radio emitter apply state (edge-triggered with periodic re-verify and post-exit
/// passenger recovery so we never mutate the emitter every frame).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RadioApply {
    pub applied_enabled: Option<bool>,
    pub applied_station: u32,
    pub last_apply_ms: Option<f64>,
    pub was_passenger: bool,
    pub post_exit_until_ms: f64,
}

impl RadioApply {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Decides whether to push a priority-4 radio override onto this copy car's emitter.
    pub fn plan_emitter(
        &mut self,
        desired: &VehicleRadio,
        local_enabled: bool,
        local_station: u32,
        is_passenger_now: bool,
        now_ms: f64,
    ) -> RadioEmitterAction {
        let want_on = desired.enabled()
            && desired.station_hash != 0
            && desired.station_hash != HASH_RADIO_OFF;
        let want_station = if want_on { desired.station_hash } else { 0 };
        let exited_passenger = self.was_passenger && !is_passenger_now;
        self.was_passenger = is_passenger_now;
        if exited_passenger {
            self.post_exit_until_ms = now_ms + RADIO_POST_EXIT_MS;
        }
        let mismatch = (want_on != local_enabled) || (want_on && want_station != local_station);
        let desired_changed = self.applied_enabled != Some(want_on)
            || (want_on && self.applied_station != want_station);
        let in_post_exit = now_ms <= self.post_exit_until_ms;
        let reverify_due = self
            .last_apply_ms
            .is_none_or(|t| now_ms - t >= RADIO_REVERIFY_MS);

        if !mismatch {
            self.applied_enabled = Some(want_on);
            self.applied_station = want_station;
            return RadioEmitterAction::None;
        }
        if desired_changed || exited_passenger || in_post_exit || reverify_due {
            self.applied_enabled = Some(want_on);
            self.applied_station = want_station;
            self.last_apply_ms = Some(now_ms);
            return if want_on {
                RadioEmitterAction::TuneOn(want_station)
            } else {
                RadioEmitterAction::TurnOff
            };
        }
        RadioEmitterAction::None
    }
}

/// Candidate remote vehicle copy competing for track/position authority on a shared station.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RadioStationCandidate {
    pub net_id: u32,
    pub entity: u64,
    pub station_hash: u32,
    pub radio: VehicleRadio,
    pub dist_m: f32,
    pub local_passenger: bool,
}

/// Selects at most one winning remote copy per `station_hash` to drive track/position sync:
/// 1. Never hijacks a station the local player is actively driving with (`local_driver_station`).
/// 2. A copy car the local player sits in as passenger always wins for its station.
/// 3. Otherwise the nearest audible copy car within [`RADIO_AUDIBLE_RANGE_M`] (35 m) wins.
pub fn pick_station_authority(
    candidates: &[RadioStationCandidate],
    local_driver_station: Option<u32>,
) -> Vec<RadioStationCandidate> {
    let mut winners: Vec<RadioStationCandidate> = Vec::new();
    for &c in candidates {
        if !c.radio.enabled()
            || !c.radio.has_track()
            || c.station_hash == 0
            || c.station_hash == HASH_RADIO_OFF
            || c.radio.track_sound_hash == 0
            || c.radio.track_list_hash == 0
        {
            continue;
        }
        if local_driver_station == Some(c.station_hash) {
            continue;
        }
        if !c.local_passenger && (!c.dist_m.is_finite() || c.dist_m > RADIO_AUDIBLE_RANGE_M) {
            continue;
        }
        match winners.iter_mut().find(|w| w.station_hash == c.station_hash) {
            None => winners.push(c),
            Some(w) => {
                let c_beats_w = (c.local_passenger && !w.local_passenger)
                    || (c.local_passenger == w.local_passenger && c.dist_m < w.dist_m);
                if c_beats_w {
                    *w = c;
                }
            }
        }
    }
    winners
}

/// Per-station track force / seek hysteresis state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RadioTrackState {
    pub last_track_sound: u32,
    pub last_track_force_ms: Option<f64>,
    pub last_seek_ms: Option<f64>,
}

/// Track-level action to apply to a winning `audRadioStation*`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RadioTrackAction {
    None,
    ForceTrack {
        list_hash: u32,
        sound_hash: u32,
        target_s: f64,
    },
    Seek {
        target_s: f64,
        drift_s: f64,
    },
}

/// Latency-compensated playback position (seconds) from a received [`VehicleRadio`].
pub fn compute_target_s(remote: &VehicleRadio, server_clock_ms: u32) -> f64 {
    let latency_ms = (server_clock_ms.wrapping_sub(remote.sent_server_ms) as i32)
        .clamp(0, RADIO_MAX_LATENCY_COMP_MS);
    (f64::from(remote.track_time_ms) + f64::from(latency_ms)) / 1000.0
}

/// Decides whether to force a different song or seek on the current song for a shared station,
/// enforcing hysteresis, cooldowns, retune deferral, and the near-end guard.
///
/// `local_track` is `Some((local_sound_hash, local_time_s, local_dur_s))` if a music track is
/// currently active on the local station, or `None` during DJ talk / commercials / silence.
pub fn plan_track_sync(
    state: &mut RadioTrackState,
    remote: &VehicleRadio,
    server_clock_ms: u32,
    local_track: Option<(u32, f64, f64)>,
    retuning: bool,
    now_ms: f64,
) -> RadioTrackAction {
    if retuning
        || !remote.enabled()
        || !remote.has_track()
        || remote.track_sound_hash == 0
        || remote.track_list_hash == 0
    {
        return RadioTrackAction::None;
    }
    let target_s = compute_target_s(remote, server_clock_ms).max(0.0);
    if let Some((local_sound, local_s, dur_s)) = local_track
        && local_sound == remote.track_sound_hash
    {
        if dur_s > 0.0 && target_s >= dur_s - RADIO_NEAR_END_GUARD_S {
            return RadioTrackAction::None;
        }
        let clamped_target = if dur_s > 0.5 {
            target_s.clamp(0.0, dur_s - 0.5)
        } else {
            target_s
        };
        let drift_s = clamped_target - local_s;
        if drift_s.abs() <= RADIO_SEEK_THRESHOLD_S {
            return RadioTrackAction::None;
        }
        let seek_ready = state
            .last_seek_ms
            .is_none_or(|t| now_ms - t >= RADIO_SEEK_COOLDOWN_MS);
        let force_ready = state
            .last_track_force_ms
            .is_none_or(|t| now_ms - t >= RADIO_FORCE_COOLDOWN_MS);
        if seek_ready && force_ready {
            state.last_seek_ms = Some(now_ms);
            return RadioTrackAction::Seek {
                target_s: clamped_target,
                drift_s,
            };
        }
        return RadioTrackAction::None;
    }

    let force_ready = state
        .last_track_force_ms
        .is_none_or(|t| now_ms - t >= RADIO_FORCE_COOLDOWN_MS);
    if force_ready {
        state.last_track_force_ms = Some(now_ms);
        state.last_seek_ms = Some(now_ms);
        state.last_track_sound = remote.track_sound_hash;
        return RadioTrackAction::ForceTrack {
            list_hash: remote.track_list_hash,
            sound_hash: remote.track_sound_hash,
            target_s,
        };
    }
    RadioTrackAction::None
}

// ---------------------------------------------------------------------------
// Instance-owned radio controller (zero process-lifetime statics!)
// ---------------------------------------------------------------------------

/// Input descriptor for one live remote vehicle copy passed into [`RadioController::apply_copies`].
pub struct RadioCopyEntry<'a> {
    pub net_id: u32,
    pub entity: u64,
    pub pos: [f32; 3],
    pub desired: VehicleRadio,
    pub apply_state: &'a mut RadioApply,
}

/// Session-scoped car radio controller owning station track hysteresis state and rate-limited
/// logging state. Cleared completely on session end.
#[derive(Default)]
pub struct RadioController {
    stations: Vec<(u32, RadioTrackState)>,
    missing_rva_mask: u32,
    log_window: Option<(Instant, u32)>,
}

impl RadioController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets all per-session radio state (fixes S4 Rank 5 static leakage across sessions).
    pub fn reset(&mut self) {
        self.stations.clear();
        self.missing_rva_mask = 0;
        self.log_window = None;
    }

    fn log_missing_once(&mut self, bit: u8, logger: Option<&LogHandle>, msg: &str) {
        let mask = 1u32 << bit;
        if self.missing_rva_mask & mask == 0 {
            self.missing_rva_mask |= mask;
            if let Some(log) = logger {
                log.warn(format!("[sync_vehicles] radio: {msg}"));
            }
        }
    }

    fn log_rate_limited(&mut self, now: Instant, logger: Option<&LogHandle>, msg: &str) {
        let Some(log) = logger else {
            return;
        };
        let (since, count) = self.log_window.get_or_insert((now, 0));
        if now.saturating_duration_since(*since) >= Duration::from_secs(10) {
            *since = now;
            *count = 0;
        }
        if *count < 24 {
            *count += 1;
            log.info(format!("[sync_vehicles] radio: {msg}"));
        }
    }

    /// Samples the car radio state directly from a live `CVehicle*` emitter on the game thread
    /// (zero `scrThread`, zero syscalls via `veh_read`).
    pub fn read_vehicle_radio(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        veh: u64,
        sent_server_ms: u32,
        logger: Option<&LogHandle>,
    ) -> Option<VehicleRadio> {
        if base == 0 || (veh as usize) < USER_MIN_ADDR {
            return None;
        }
        let fn_has = radio_rva(rvas, "veh_has_radio_player", RVA_VEH_HAS_RADIO_PLAYER);
        let fn_em_const = radio_rva(rvas, "veh_get_emitter_const", RVA_VEH_GET_EMITTER_CONST);
        if fn_has == 0 || fn_em_const == 0 {
            self.log_missing_once(
                0,
                logger,
                "veh_has_radio_player / veh_get_emitter_const missing; radio send disabled",
            );
            return None;
        }
        if !veh_has_radio(gt, base, fn_has, veh) {
            return None;
        }
        let (_, enabled, station_hash, station_ptr, _) =
            read_emitter_radio_state(gt, base, fn_em_const, veh)?;
        let track = if enabled && station_hash != 0 && station_hash != HASH_RADIO_OFF {
            read_station_current_track(gt, base, rvas, station_ptr)
                .map(|(list_hash, sound_hash, cur_s, _)| (list_hash, sound_hash, cur_s))
        } else {
            None
        };
        Some(normalize_radio_reading(
            enabled,
            station_hash,
            track,
            sent_server_ms,
        ))
    }

    /// Applies received car radio states to live remote vehicle copies:
    /// - Step A: priority-4 emitter override on edges/post-exit/re-verify.
    /// - Step B: single-authority station track force & drift seek with hysteresis.
    ///
    /// Returns the number of emitter or track actions applied this tick.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_copies(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        copies: &mut [RadioCopyEntry<'_>],
        server_clock_ms: u32,
        cur_veh: u64,
        at_wheel: bool,
        local_pos: [f32; 3],
        now: Instant,
        now_ms: f64,
        logger: Option<&LogHandle>,
    ) -> u64 {
        if base == 0 || copies.is_empty() {
            return 0;
        }
        let rva_mgr = radio_global_rva(rvas);
        let fn_has = radio_rva(rvas, "veh_has_radio_player", RVA_VEH_HAS_RADIO_PLAYER);
        let fn_em_const = radio_rva(rvas, "veh_get_emitter_const", RVA_VEH_GET_EMITTER_CONST);
        let fn_em_mut = radio_rva(rvas, "veh_get_emitter_mut", RVA_VEH_GET_EMITTER_MUT);
        let fn_find_station = radio_rva(
            rvas,
            "radio_mgr_find_station_by_hash",
            RVA_RADIO_MGR_FIND_STATION_BY_HASH,
        );
        let fn_override_ctor = radio_rva(rvas, "radio_override_ctor", RVA_RADIO_OVERRIDE_CTOR);
        let fn_push_override = radio_rva(
            rvas,
            "radio_emitter_push_override",
            RVA_RADIO_EMITTER_PUSH_OVERRIDE,
        );
        if rva_mgr == 0
            || fn_has == 0
            || fn_em_const == 0
            || fn_em_mut == 0
            || fn_find_station == 0
            || fn_override_ctor == 0
            || fn_push_override == 0
        {
            self.log_missing_once(
                1,
                logger,
                "missing required radio emitter RVA key(s); radio receive disabled",
            );
            return 0;
        }

        let Some(radio_mgr) =
            veh_read::<u64>((base + rva_mgr) as usize).filter(|&p| (p as usize) >= USER_MIN_ADDR)
        else {
            return 0;
        };

        // SAFETY: verified zero-scrThread 1.0.2.1 radio emitter setters (docs/research/radio/NOTES.md §1.3).
        let find_station: extern "system" fn(u64, u32) -> u64 =
            unsafe { core::mem::transmute((base + fn_find_station) as usize) };
        let get_emitter_mut: extern "system" fn(u64) -> u64 =
            unsafe { core::mem::transmute((base + fn_em_mut) as usize) };
        let override_ctor: extern "system" fn(*mut u8) -> *mut u8 =
            unsafe { core::mem::transmute((base + fn_override_ctor) as usize) };
        let push_override: extern "system" fn(u64, *const u8) -> u8 =
            unsafe { core::mem::transmute((base + fn_push_override) as usize) };

        let mut applied_count = 0u64;
        let mut candidates: Vec<RadioStationCandidate> = Vec::new();

        // Step A: per-car emitter sync (station + on/off at priority 4 with clear_existing).
        for entry in copies.iter_mut() {
            if (entry.entity as usize) < USER_MIN_ADDR {
                continue;
            }
            if !veh_has_radio(gt, base, fn_has, entry.entity) {
                continue;
            }
            let Some((_, local_enabled, local_station, _, _)) =
                read_emitter_radio_state(gt, base, fn_em_const, entry.entity)
            else {
                continue;
            };
            let is_passenger = entry.entity == cur_veh && !at_wheel;
            match entry.apply_state.plan_emitter(
                &entry.desired,
                local_enabled,
                local_station,
                is_passenger,
                now_ms,
            ) {
                RadioEmitterAction::TuneOn(st_hash) => {
                    let st_ptr = find_station(radio_mgr, st_hash);
                    if (st_ptr as usize) >= USER_MIN_ADDR {
                        let em = get_emitter_mut(entry.entity);
                        if (em as usize) >= USER_MIN_ADDR {
                            let mut ov = RadioOverrideBuf([0u8; 0x40]);
                            override_ctor(ov.0.as_mut_ptr());
                            ov.0[0x00..0x08].copy_from_slice(&st_ptr.to_le_bytes());
                            ov.0[0x20..0x28].copy_from_slice(&RADIO_STATE_ON.to_le_bytes());
                            ov.0[0x28..0x2C].copy_from_slice(&RADIO_PRIO_PLAYER_WHEEL.to_le_bytes());
                            ov.0[0x2C..0x30].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                            ov.0[0x38] |= 0x40;
                            let ok = push_override(em, ov.0.as_ptr()) != 0;
                            if ok {
                                applied_count += 1;
                            }
                            self.log_rate_limited(
                                now,
                                logger,
                                &format!(
                                    "applied veh {:#x} ON station {st_hash:#010x} (passenger={is_passenger}, ok={ok})",
                                    entry.net_id
                                ),
                            );
                        }
                    }
                }
                RadioEmitterAction::TurnOff => {
                    let em = get_emitter_mut(entry.entity);
                    if (em as usize) >= USER_MIN_ADDR {
                        let mut ov = RadioOverrideBuf([0u8; 0x40]);
                        override_ctor(ov.0.as_mut_ptr());
                        ov.0[0x00..0x08].copy_from_slice(&0u64.to_le_bytes());
                        ov.0[0x20..0x28].copy_from_slice(&RADIO_STATE_OFF.to_le_bytes());
                        ov.0[0x28..0x2C].copy_from_slice(&RADIO_PRIO_PLAYER_WHEEL.to_le_bytes());
                        ov.0[0x2C..0x30].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                        ov.0[0x38] |= 0x40;
                        let ok = push_override(em, ov.0.as_ptr()) != 0;
                        if ok {
                            applied_count += 1;
                        }
                        self.log_rate_limited(
                            now,
                            logger,
                            &format!(
                                "applied veh {:#x} OFF (passenger={is_passenger}, ok={ok})",
                                entry.net_id
                            ),
                        );
                    }
                }
                RadioEmitterAction::None => {}
            }

            if entry.desired.enabled()
                && entry.desired.has_track()
                && entry.desired.station_hash != 0
                && entry.desired.station_hash != HASH_RADIO_OFF
            {
                let dx = local_pos[0] - entry.pos[0];
                let dy = local_pos[1] - entry.pos[1];
                let dz = local_pos[2] - entry.pos[2];
                candidates.push(RadioStationCandidate {
                    net_id: entry.net_id,
                    entity: entry.entity,
                    station_hash: entry.desired.station_hash,
                    radio: entry.desired,
                    dist_m: (dx * dx + dy * dy + dz * dz).sqrt(),
                    local_passenger: is_passenger,
                });
            }
        }

        if candidates.is_empty() {
            return applied_count;
        }

        // Step B: per-station track & playback position sync (single authority per station).
        let is_local_driver = veh_read::<u8>((radio_mgr + RADIO_MGR_IS_DRIVER_OFF) as usize)
            .unwrap_or(0)
            != 0
            || (cur_veh != 0 && at_wheel);
        let local_driver_station = if is_local_driver
            && (cur_veh as usize) >= USER_MIN_ADDR
            && let Some((_, on, st_hash, _, _)) =
                read_emitter_radio_state(gt, base, fn_em_const, cur_veh)
            && on
            && st_hash != 0
            && st_hash != HASH_RADIO_OFF
        {
            Some(st_hash)
        } else {
            None
        };

        let winners = pick_station_authority(&candidates, local_driver_station);
        for w in winners {
            let station_ptr = find_station(radio_mgr, w.station_hash);
            if (station_ptr as usize) < USER_MIN_ADDR {
                continue;
            }
            // Wait until the winning copy car's emitter has finished retuning onto `station_ptr`.
            let Some((_, _, _, em_station_ptr, retuning)) =
                read_emitter_radio_state(gt, base, fn_em_const, w.entity)
            else {
                continue;
            };
            if retuning || em_station_ptr != station_ptr {
                continue;
            }
            let local_track = read_station_current_track(gt, base, rvas, station_ptr)
                .map(|(_, s, cur_s, dur_s)| (s, cur_s, dur_s));

            let action = {
                let st_state = match self.stations.iter_mut().find(|(h, _)| *h == w.station_hash) {
                    Some((_, s)) => s,
                    None => {
                        if self.stations.len() >= 64 {
                            self.stations.remove(0);
                        }
                        self.stations
                            .push((w.station_hash, RadioTrackState::default()));
                        &mut self.stations.last_mut().unwrap().1
                    }
                };
                plan_track_sync(
                    st_state,
                    &w.radio,
                    server_clock_ms,
                    local_track,
                    retuning,
                    now_ms,
                )
            };

            match action {
                RadioTrackAction::ForceTrack {
                    list_hash,
                    sound_hash,
                    target_s,
                } => {
                    let fn_find_sound =
                        radio_rva(rvas, "station_find_sound", RVA_STATION_FIND_SOUND);
                    let fn_clear_q =
                        radio_rva(rvas, "station_clear_queue", RVA_STATION_CLEAR_QUEUE);
                    let fn_enqueue =
                        radio_rva(rvas, "station_enqueue_track", RVA_STATION_ENQUEUE_TRACK);
                    let fn_req_ctor = radio_rva(rvas, "track_req_ctor", RVA_TRACK_REQ_CTOR);
                    let fn_get_dat_mgr = radio_rva(rvas, "get_game_dat_mgr", RVA_GET_GAME_DAT_MGR);
                    let fn_dat_lookup =
                        radio_rva(rvas, "game_dat_lookup_class", RVA_GAME_DAT_LOOKUP_CLASS);
                    let fn_meta_slot =
                        radio_rva(rvas, "audio_meta_lookup_slot", RVA_AUDIO_META_LOOKUP_SLOT);
                    let has_list_lookup =
                        (fn_get_dat_mgr != 0 && fn_dat_lookup != 0) || fn_meta_slot != 0;
                    if fn_find_sound == 0
                        || fn_clear_q == 0
                        || fn_enqueue == 0
                        || fn_req_ctor == 0
                        || !has_list_lookup
                    {
                        self.log_missing_once(
                            2,
                            logger,
                            "missing track-enqueue RVA key(s); station-only sync active",
                        );
                        continue;
                    }

                    // SAFETY: verified `audSound*(audRadioStation*, u32 list_hash, *const u32 sound_hash)`.
                    let find_sound: extern "system" fn(u64, u32, *const u32) -> u64 =
                        unsafe { core::mem::transmute((base + fn_find_sound) as usize) };
                    let mut sound_ptr = find_sound(station_ptr, list_hash, &sound_hash);
                    if (sound_ptr as usize) < USER_MIN_ADDR && fn_meta_slot != 0 {
                        let lookup_slot: extern "system" fn(u32, *mut u32, i32) -> u64 =
                            unsafe { core::mem::transmute((base + fn_meta_slot) as usize) };
                        let mut slot = 0u32;
                        sound_ptr = lookup_slot(sound_hash, &mut slot, RADIO_META_TYPE_SOUND);
                    }

                    let mut list_ptr = 0u64;
                    if fn_get_dat_mgr != 0 && fn_dat_lookup != 0 {
                        let get_mgr: extern "system" fn(u32) -> u64 =
                            unsafe { core::mem::transmute((base + fn_get_dat_mgr) as usize) };
                        let mgr = get_mgr(2);
                        if (mgr as usize) >= USER_MIN_ADDR {
                            let lookup_typed: extern "system" fn(u64, u32, u32) -> u64 =
                                unsafe { core::mem::transmute((base + fn_dat_lookup) as usize) };
                            list_ptr = lookup_typed(mgr, list_hash, RADIO_META_TYPE_TRACK_LIST);
                        }
                    }
                    if (list_ptr as usize) < USER_MIN_ADDR && fn_meta_slot != 0 {
                        let lookup_slot: extern "system" fn(u32, *mut u32, i32) -> u64 =
                            unsafe { core::mem::transmute((base + fn_meta_slot) as usize) };
                        let mut slot = 0u32;
                        list_ptr =
                            lookup_slot(list_hash, &mut slot, RADIO_META_TYPE_TRACK_LIST as i32);
                    }

                    if (sound_ptr as usize) >= USER_MIN_ADDR && (list_ptr as usize) >= USER_MIN_ADDR
                    {
                        let mut req = RadioTrackReqBuf([0u8; 0x50]);
                        let req_ctor: extern "system" fn(*mut u8) -> *mut u8 =
                            unsafe { core::mem::transmute((base + fn_req_ctor) as usize) };
                        req_ctor(req.0.as_mut_ptr());

                        let fn_clk =
                            radio_rva(rvas, "station_clock_lookup", RVA_STATION_CLOCK_LOOKUP);
                        let start_clock_s = if fn_clk != 0
                            && let Some(station_id) =
                                veh_read::<u16>((station_ptr + RADIO_STATION_ID_OFF) as usize)
                        {
                            let clk_lookup: extern "system" fn(u16) -> u64 =
                                unsafe { core::mem::transmute((base + fn_clk) as usize) };
                            let p = clk_lookup(station_id);
                            if (p as usize) >= USER_MIN_ADDR {
                                veh_read::<f64>(p as usize)
                                    .filter(|v| v.is_finite())
                                    .unwrap_or(0.0)
                            } else {
                                0.0
                            }
                        } else {
                            0.0
                        };

                        req.0[0x00..0x08].copy_from_slice(&start_clock_s.to_le_bytes());
                        req.0[0x10..0x18].copy_from_slice(&list_ptr.to_le_bytes());
                        req.0[0x18..0x20].copy_from_slice(&sound_ptr.to_le_bytes());
                        req.0[0x38..0x40].copy_from_slice(&target_s.max(0.0).to_le_bytes());

                        let clear_q: extern "system" fn(u64) =
                            unsafe { core::mem::transmute((base + fn_clear_q) as usize) };
                        let enqueue: extern "system" fn(u64, *const u8) -> u64 =
                            unsafe { core::mem::transmute((base + fn_enqueue) as usize) };
                        clear_q(station_ptr);
                        let enqueued = enqueue(station_ptr, req.0.as_ptr());
                        let ok = (enqueued as usize) >= USER_MIN_ADDR;
                        if ok {
                            applied_count += 1;
                        }
                        self.log_rate_limited(
                            now,
                            logger,
                            &format!(
                                "station {:#010x} (veh {:#x}) forced track {sound_hash:#010x} (list {list_hash:#010x}) @ {target_s:.2}s (ok={ok})",
                                w.station_hash, w.net_id
                            ),
                        );
                    }
                }
                RadioTrackAction::Seek { target_s, drift_s } => {
                    let fn_skip = radio_rva(
                        rvas,
                        "station_skip_current_track_to_time",
                        RVA_STATION_SKIP_CURRENT_TRACK_TO_TIME,
                    );
                    if fn_skip == 0 {
                        self.log_missing_once(
                            3,
                            logger,
                            "station_skip_current_track_to_time missing; drift seek disabled",
                        );
                        continue;
                    }
                    // SAFETY: verified `bool(audRadioStation*, f64 target_s)`.
                    let skip_to: extern "system" fn(u64, f64) -> u8 =
                        unsafe { core::mem::transmute((base + fn_skip) as usize) };
                    let ok = skip_to(station_ptr, target_s) != 0;
                    if ok {
                        applied_count += 1;
                    }
                    self.log_rate_limited(
                        now,
                        logger,
                        &format!(
                            "station {:#010x} (veh {:#x}) seek -> {target_s:.2}s (drift {:+.0} ms, ok={ok})",
                            w.station_hash,
                            w.net_id,
                            drift_s * 1000.0
                        ),
                    );
                }
                RadioTrackAction::None => {}
            }
        }

        applied_count
    }
}

// ---------------------------------------------------------------------------
// Low-level game-thread radio readers (zero-syscall `veh_read`)
// ---------------------------------------------------------------------------

fn veh_has_radio(_gt: &GameThread, base: u64, fn_rva: u64, veh: u64) -> bool {
    if base == 0 || fn_rva == 0 || (veh as usize) < USER_MIN_ADDR {
        return false;
    }
    // SAFETY: verified `bool(CVehicle*)` (`veh_has_radio_player` 0x05123680), zero scrThread.
    let f: extern "system" fn(u64) -> u8 =
        unsafe { core::mem::transmute((base + fn_rva) as usize) };
    f(veh) != 0
}

/// Reads a live vehicle's radio emitter without creating one:
/// `(emitter_ptr, enabled, station_hash, station_ptr, retuning)`.
fn read_emitter_radio_state(
    _gt: &GameThread,
    base: u64,
    fn_rva: u64,
    veh: u64,
) -> Option<(u64, bool, u32, u64, bool)> {
    if base == 0 || fn_rva == 0 || (veh as usize) < USER_MIN_ADDR {
        return None;
    }
    // SAFETY: verified `RadioEmitter*(CVehicle*)` (`veh_get_emitter_const` 0x04FD45C0), zero scrThread.
    let f: extern "system" fn(u64) -> u64 =
        unsafe { core::mem::transmute((base + fn_rva) as usize) };
    let em = f(veh);
    if (em as usize) < USER_MIN_ADDR {
        return Some((0, false, 0, 0, false));
    }
    let enabled = veh_read::<u8>((em + RADIO_EMITTER_IS_ON_OFF) as usize).unwrap_or(0) != 0;
    let station_ptr = veh_read::<u64>((em + RADIO_EMITTER_ACTIVE_STATION_OFF) as usize).unwrap_or(0);
    let active_hash = if (station_ptr as usize) >= USER_MIN_ADDR {
        veh_read::<u64>((station_ptr + RADIO_STATION_SETTINGS_OFF) as usize)
            .filter(|&s| (s as usize) >= USER_MIN_ADDR)
            .and_then(|s| veh_read::<u32>((s + RADIO_META_NAME_HASH_OFF) as usize))
            .unwrap_or(0)
    } else {
        0
    };
    let tuned_hash = veh_read::<u32>((em + RADIO_EMITTER_TUNED_HASH_OFF) as usize).unwrap_or(0);
    let station_hash = if active_hash != 0 {
        active_hash
    } else {
        tuned_hash
    };
    let retuning = veh_read::<u32>((em + RADIO_EMITTER_RETUNE_STATE_OFF) as usize).unwrap_or(0) == 3;
    Some((em, enabled, station_hash, station_ptr, retuning))
}

/// Reads the active music track on `station_ptr`: `(list_hash, sound_hash, cur_s, dur_s)`.
/// Returns `None` during DJ talk, commercials, or when track RVAs are missing.
fn read_station_current_track(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    station_ptr: u64,
) -> Option<(u32, u32, f64, f64)> {
    let fn_get_trk = radio_rva(
        rvas,
        "station_get_current_track",
        RVA_STATION_GET_CURRENT_TRACK,
    );
    let fn_get_time = radio_rva(rvas, "track_get_current_time", RVA_TRACK_GET_CURRENT_TIME);
    if base == 0 || (station_ptr as usize) < USER_MIN_ADDR || fn_get_trk == 0 || fn_get_time == 0 {
        return None;
    }
    // SAFETY: verified `audRadioTrack*(audRadioStation*)` (`station_get_current_track` 0x05103000).
    let get_trk: extern "system" fn(u64) -> u64 =
        unsafe { core::mem::transmute((base + fn_get_trk) as usize) };
    let trk = get_trk(station_ptr);
    if (trk as usize) < USER_MIN_ADDR {
        return None;
    }
    let list_ptr = veh_read::<u64>((trk + RADIO_TRACK_LIST_SETTINGS_OFF) as usize)
        .filter(|&p| (p as usize) >= USER_MIN_ADDR)?;
    let sound_ptr = veh_read::<u64>((trk + RADIO_TRACK_SOUND_SETTINGS_OFF) as usize)
        .filter(|&p| (p as usize) >= USER_MIN_ADDR)?;
    let list_hash =
        veh_read::<u32>((list_ptr + RADIO_META_NAME_HASH_OFF) as usize).filter(|&h| h != 0)?;
    let sound_hash =
        veh_read::<u32>((sound_ptr + RADIO_META_NAME_HASH_OFF) as usize).filter(|&h| h != 0)?;

    // SAFETY: verified `f64(audRadioTrack*)` (`track_get_current_time` 0x051D3B90).
    let get_time: extern "system" fn(u64) -> f64 =
        unsafe { core::mem::transmute((base + fn_get_time) as usize) };
    let cur_s = get_time(trk);
    if !cur_s.is_finite() {
        return None;
    }

    let fn_get_dur = radio_rva(rvas, "track_get_duration", RVA_TRACK_GET_DURATION);
    let dur_s = if fn_get_dur != 0 {
        // SAFETY: verified `f64(audRadioTrack*)` (`track_get_duration` 0x04FC4550).
        let get_dur: extern "system" fn(u64) -> f64 =
            unsafe { core::mem::transmute((base + fn_get_dur) as usize) };
        let d = get_dur(trk);
        if d.is_finite() && d > 0.0 { d } else { 0.0 }
    } else {
        0.0
    };
    Some((list_hash, sound_hash, cur_s.max(0.0), dur_s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song_radio(station: u32, track: u32, time_ms: u32, sent_ms: u32) -> VehicleRadio {
        VehicleRadio {
            flags: RADIO_ENABLED | RADIO_HAS_TRACK,
            station_hash: station,
            track_list_hash: 0x2222,
            track_sound_hash: track,
            track_time_ms: time_ms,
            sent_server_ms: sent_ms,
        }
    }

    #[test]
    fn radio_normalization_maps_off_hash_and_valid_tracks() {
        let off = normalize_radio_reading(true, HASH_RADIO_OFF, Some((1, 2, 12.5)), 500);
        assert!(!off.enabled());
        assert!(!off.has_track());
        assert_eq!(off.station_hash, 0);

        let dj_talk = normalize_radio_reading(true, 0xAAAA, None, 600);
        assert!(dj_talk.enabled());
        assert!(!dj_talk.has_track());
        assert_eq!(dj_talk.station_hash, 0xAAAA);

        let music = normalize_radio_reading(true, 0xAAAA, Some((0x11, 0x22, 42.75)), 700);
        assert!(music.enabled());
        assert!(music.has_track());
        assert_eq!(music.track_list_hash, 0x11);
        assert_eq!(music.track_sound_hash, 0x22);
        assert_eq!(music.track_time_ms, 42_750);
        assert_eq!(music.sent_server_ms, 700);
    }

    #[test]
    fn radio_send_tracker_matches_v2_heartbeat_change_and_jump_rules() {
        let mut tracker = RadioSendTracker::default();

        // First read sends immediately.
        let r0 = song_radio(0x1111, 0x3333, 10_000, 1000);
        assert_eq!(tracker.step(Some(r0), 1000.0), Some(r0));

        // Normal playback advancement within 2500 ms ON heartbeat is suppressed.
        assert_eq!(
            tracker.step(Some(song_radio(0x1111, 0x3333, 11_000, 2000)), 2000.0),
            None
        );
        assert_eq!(
            tracker.step(Some(song_radio(0x1111, 0x3333, 12_400, 3400)), 3400.0),
            None
        );

        // Periodic ON heartbeat at 2500 ms.
        let r_hb = song_radio(0x1111, 0x3333, 12_500, 3500);
        assert_eq!(tracker.step(Some(r_hb), 3500.0), Some(r_hb));

        // Track-time jump > 1500 ms triggers immediate send.
        let r_jump = song_radio(0x1111, 0x3333, 16_000, 4000);
        assert_eq!(tracker.step(Some(r_jump), 4000.0), Some(r_jump));

        // Station change triggers immediate send.
        let r_st = song_radio(0x9999, 0x3333, 16_100, 4100);
        assert_eq!(tracker.step(Some(r_st), 4100.0), Some(r_st));

        // Track change triggers immediate send.
        let r_trk = song_radio(0x9999, 0x4444, 0, 4200);
        assert_eq!(tracker.step(Some(r_trk), 4200.0), Some(r_trk));

        // Power off triggers immediate send, then waits 5000 ms for OFF heartbeat.
        let r_off = VehicleRadio {
            flags: 0,
            station_hash: 0,
            ..VehicleRadio::default()
        };
        assert_eq!(tracker.step(Some(r_off), 4300.0), Some(r_off));
        assert_eq!(tracker.step(Some(r_off), 8000.0), None);
        assert_eq!(tracker.step(Some(r_off), 9300.0), Some(r_off));
    }

    #[test]
    fn radio_emitter_apply_handles_edges_reverify_and_passenger_exit_grace() {
        let mut apply = RadioApply::default();
        let want = song_radio(0xCAFE, 0xBEEF, 5_000, 100);

        // Initial mismatch -> tunes ON.
        assert_eq!(
            apply.plan_emitter(&want, false, 0, true, 100.0),
            RadioEmitterAction::TuneOn(0xCAFE)
        );
        // Once local emitter matches -> no-op.
        assert_eq!(
            apply.plan_emitter(&want, true, 0xCAFE, true, 200.0),
            RadioEmitterAction::None
        );
        // Passenger exits and game resets emitter to OFF -> immediate post-exit restore!
        assert_eq!(
            apply.plan_emitter(&want, false, 0, false, 250.0),
            RadioEmitterAction::TuneOn(0xCAFE)
        );
        // After post-exit grace expires, mismatch waits for 2000 ms re-verify.
        assert_eq!(
            apply.plan_emitter(&want, false, 0, false, 1500.0),
            RadioEmitterAction::None
        );
        assert_eq!(
            apply.plan_emitter(&want, false, 0, false, 2300.0),
            RadioEmitterAction::TuneOn(0xCAFE)
        );
        // Turning radio OFF emits TurnOff immediately.
        let off = VehicleRadio::default();
        assert_eq!(
            apply.plan_emitter(&off, true, 0xCAFE, false, 2400.0),
            RadioEmitterAction::TurnOff
        );
    }

    #[test]
    fn station_authority_prefers_passenger_respects_local_driver_and_range() {
        let st_a = 0x1001;
        let st_b = 0x2002;
        let candidates = vec![
            RadioStationCandidate {
                net_id: 1,
                entity: 0x10000,
                station_hash: st_a,
                radio: song_radio(st_a, 11, 5000, 1000),
                dist_m: 10.0,
                local_passenger: false,
            },
            RadioStationCandidate {
                net_id: 2,
                entity: 0x20000,
                station_hash: st_a,
                radio: song_radio(st_a, 22, 6000, 1000),
                dist_m: 50.0, // > 35 m, but passenger ALWAYS wins!
                local_passenger: true,
            },
            RadioStationCandidate {
                net_id: 3,
                entity: 0x30000,
                station_hash: st_b,
                radio: song_radio(st_b, 33, 7000, 1000),
                dist_m: 40.0, // > 35 m and not passenger -> ignored
                local_passenger: false,
            },
        ];

        let winners = pick_station_authority(&candidates, None);
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].net_id, 2);

        // If local player is driving with station A, never hijack station A.
        let winners_blocked = pick_station_authority(&candidates, Some(st_a));
        assert!(winners_blocked.is_empty());
    }

    #[test]
    fn track_sync_enforces_latency_comp_drift_threshold_cooldowns_and_near_end_guard() {
        let mut st = RadioTrackState::default();
        let remote = song_radio(0x1111, 0x5555, 10_000, 1_000);

        // Different track -> ForceTrack with 200 ms latency compensation (10.2 s).
        assert_eq!(
            plan_track_sync(&mut st, &remote, 1_200, Some((0x9999, 5.0, 180.0)), false, 1000.0),
            RadioTrackAction::ForceTrack {
                list_hash: 0x2222,
                sound_hash: 0x5555,
                target_s: 10.2,
            }
        );

        // Inside 3000 ms force cooldown -> suppressed.
        assert_eq!(
            plan_track_sync(&mut st, &remote, 1_200, Some((0x9999, 5.0, 180.0)), false, 2000.0),
            RadioTrackAction::None
        );

        // Same track, small drift (<= 2.0 s) -> no seek.
        assert_eq!(
            plan_track_sync(&mut st, &remote, 1_200, Some((0x5555, 9.0, 180.0)), false, 6000.0),
            RadioTrackAction::None
        );

        // Same track, large drift (> 2.0 s) after cooldown -> Seek.
        match plan_track_sync(&mut st, &remote, 1_200, Some((0x5555, 4.0, 180.0)), false, 6000.0) {
            RadioTrackAction::Seek { target_s, drift_s } => {
                assert!((target_s - 10.2).abs() < 1e-6);
                assert!((drift_s - 6.2).abs() < 1e-6);
            }
            other => panic!("expected Seek, got {other:?}"),
        }

        // Near-end guard: within 2 s of track end -> never seek.
        let near_end = song_radio(0x1111, 0x5555, 178_500, 1_000);
        assert_eq!(
            plan_track_sync(
                &mut st,
                &near_end,
                1_200,
                Some((0x5555, 170.0, 180.0)),
                false,
                20_000.0
            ),
            RadioTrackAction::None
        );
    }
}
