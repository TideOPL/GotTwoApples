//! Game-thread remote vehicle synchronization (`apply_vehicle`), class-gated
//! `carinput` writers, discrete status sync (engine/lights/siren/horn/damage),
//! and road-gated looks application.
//!
//! Enforces every invariant from `docs/research/mp2/s4-aircraft-anim-ai.md` Part A:
//! - Projective velocity blending using remote `pos`, `rot`, `lin_vel`, `ang_vel`,
//!   and `send_timestamp_ms` (`max(6.0 m, speed * 0.3 s)` snap threshold,
//!   speed-scaled correction cap).
//! - Full 3D quaternion SLERP for aircraft (`Heli | Plane`) and `bWarp = false`
//!   so airborne updates never overflow `CPortalTracker`.
//! - `carinput` (`steering`, `throttle`, `brake`, `handbrake`) ONLY for `Road | Bike`
//!   (verified on the live entity via [`classify`]).
//! - The 60-frame readback / `veh_set_ci_enabled_h` (`0x03826C90`) fallback
//!   **NEVER** runs on aircraft (`Heli | Plane`) or any non-road class.
//! - Aircraft controls (`pitch`, `roll`, `yaw`, `throttle`) are written ONLY when
//!   `opts.aircraft_controls_verified == true`.

use crate::entity::{
    GameThread, Mat34V, ScriptHandle, Vec4A, get_script_handle, pack_sector_pos,
    read_matrix_in_slab, read_matrix_veh, read_velocity_with_handle, set_matrix, set_velocity,
    set_velocity_with_handle,
};
use crate::mem::{PoolSlab, USER_MIN_ADDR, veh_read};
use crate::rva::RvaTable;
use crate::vehicle::math::{
    BlendConfig, MotionCommand, basis_from_quat, compute_vehicle_blend, quat_from_basis,
};
use crate::vehicle::read::{
    fetch_ci_float, read_ci_key_def, read_vehicle_doors_with_handle, read_vehicle_lights_raw,
    read_vehicle_looks, siren_state_of,
};
use crate::vehicle::{
    AircraftControls, CI_FORCED, CI_KEY_BRAKE, CI_KEY_HANDBRAKE, CI_KEY_PITCH, CI_KEY_ROLL,
    CI_KEY_STEERING, CI_KEY_THROTTLE, CI_KEY_YAW, CiValue, DriverInputs, IndicatorMode,
    LIGHT_HASH_HAZARD, LIGHT_HASH_HIGH_BEAMS, LIGHT_HASH_INDICATOR_LEFT,
    LIGHT_HASH_INDICATOR_RIGHT, MAX_SIREN_STATE, OFF_VEH_ENGINE_RUNNING, OFF_VEH_LIGHT_REQUEST,
    OFF_VEH_LIGHT_STATE, ROAD_CI_KEYS, RVA_GET_MODEL_ID_FROM_HASH64, RVA_GET_VEH_DIRT_COMP,
    RVA_GET_VEH_DOOR_LOCK_COMP, RVA_GET_VEH_ENGINE_COMP, RVA_GET_VEH_FUEL_COMP,
    RVA_GET_VEH_MOD_COMP, RVA_IS_MODEL_LOADED_BY_ID, RVA_SET_ENTITY_ANGULAR_VELOCITY_H,
    RVA_SET_VEH_DIRT_LEVEL, RVA_VEH_ADD_MOD_ITEM_NATIVE, RVA_VEH_APPLY_PRESET_NATIVE,
    RVA_VEH_CI_STORE, RVA_VEH_DOOR_OPEN,
    RVA_VEH_DOOR_SHUT_DIRECT, RVA_VEH_KEEP_ENGINE_ON_ABANDONED_H, RVA_VEH_PLAY_HORN_FOR_DURATION_H,
    RVA_VEH_REMOVE_MOD_ITEM_NATIVE, RVA_VEH_SET_BODY_HEALTH_H, RVA_VEH_SET_BRAKE_H,
    RVA_VEH_SET_BRAKE_LIGHTS_H, RVA_VEH_SET_CI_ENABLED_H, RVA_VEH_SET_CI_FLOAT_H,
    RVA_VEH_SET_DOOR_CONTROL, RVA_VEH_SET_DOOR_OPEN_H, RVA_VEH_SET_DOOR_SHUT_H,
    RVA_VEH_SET_EMERGENCY_SIREN_STATE_H, RVA_VEH_SET_ENGINE_HEALTH_H, RVA_VEH_SET_ENGINE_ON_H,
    RVA_VEH_SET_FULLBEAM_H, RVA_VEH_SET_HEADLIGHT_STATE_H, RVA_VEH_SET_HEADLIGHTS_NATIVE,
    RVA_VEH_SET_HIGHBEAMS_NATIVE, RVA_VEH_SET_INDICATOR_LIGHTS_H, RVA_VEH_SET_LIGHTS_H,
    RVA_VEH_SET_LIGHTS_STATE_H, RVA_VEH_SET_NEON_FLAGS, RVA_VEH_SET_PETROL_TANK_HEALTH_H,
    RVA_VEH_SET_SIREN_H, RVA_VEH_SET_SIREN_NO_DRIVER_H, RVA_VEH_SET_STEER_BIAS_H,
    RVA_VEH_STEER_COMP, RVA_VEH_STOP_HORN_H, RemoteVehicleTarget, VEH_ENGINE_RUNNING_BIT,
    VehicleClass, VehicleControls, VehicleLightsRaw, VehicleLooks, ci_key64, classify, ecs_comp,
    read_entity_id, resolve_rva, vdoor, vflag,
};

/// Read-back tolerance for `carinput` write confirmation (`docs/research/carinput/NOTES.md` §11.3).
pub const CI_READBACK_TOLERANCE: f32 = 0.01;
/// Number of consecutive checked frames with `won == 0` before enabling road CI keys.
pub const CI_ENABLE_FALLBACK_FRAMES: u32 = 60;
/// Duration (ms) a flipped ground copy stays upside down before snapping upright.
pub const FLIPPED_SNAP_MS: f64 = 1000.0;
/// Horn slice duration passed to `veh_play_horn_for_duration_h`.
pub const HORN_SLICE_MS: i32 = 300;
/// Minimum interval (ms) between repeated horn slices while held.
pub const HORN_REPEAT_MS: f64 = 250.0;
/// Minimum part-damage delta before re-applying health setters.
pub const DAMAGE_STEP: f32 = 0.02;
/// Minimum interval (ms) between damage setter calls.
pub const DAMAGE_EVERY_MS: f64 = 500.0;
/// Periodic readback interval (ms) to check if the game reset engine state.
pub const STATUS_REASSERT_MS: f64 = 1000.0;
/// Periodic readback interval (ms) to check if AI/auto-light logic reset copy lights/indicators.
pub const STATUS_HOLD_CHECK_MS: f64 = 250.0;
/// Periodic readback interval (ms) to check if copy doors drifted from the sender's door bitmask.
pub const STATUS_DOOR_CHECK_MS: f64 = 500.0;
/// Maximum consecutive re-assert retries for capped `ReassertEdge::step` (engine).
pub const STATUS_REASSERT_MAX_TRIES: u8 = 5;

/// Options governing [`apply_vehicle`] behavior.
#[derive(Clone, Copy, Debug)]
pub struct ApplyVehicleOptions {
    /// Blending horizon, extrapolation clamp, and rotation SLERP tuning.
    pub blend: BlendConfig,
    /// Enable `carinput` driving on `Road | Bike` copies when remote sends `DriverInputs`.
    pub enable_driver_inputs: bool,
    /// Prefer the native impl `veh_set_ci_float_h` (`0x05D96B10`) over direct `veh_ci_store`.
    pub prefer_native_ci_writer: bool,
    /// Opt-in gate for applying aircraft flight-control CI keys (`pitch`, `roll`,
    /// `yaw`, `throttle`). Defaults to `false` until verified in-game.
    pub aircraft_controls_verified: bool,
    /// Allow `SET_SIREN_WITH_NO_DRIVER` (`0x05E8F9C0`) on copies with no active AI driver.
    pub siren_no_driver: bool,
}

impl Default for ApplyVehicleOptions {
    fn default() -> Self {
        Self {
            blend: BlendConfig::default(),
            enable_driver_inputs: true,
            prefer_native_ci_writer: false,
            aircraft_controls_verified: false,
            siren_no_driver: true,
        }
    }
}

/// Edge-triggered boolean state tracker (only applies when value changes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edge {
    applied: Option<bool>,
}

impl Edge {
    pub fn step(&mut self, want: bool) -> Option<bool> {
        if self.applied == Some(want) {
            return None;
        }
        self.applied = Some(want);
        Some(want)
    }
}

/// Edge-triggered boolean applier with periodic readback re-assertion (at most once per
/// [`STATUS_REASSERT_MS`], ONLY if live readback disagrees with the wanted value).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReassertEdge {
    applied: Option<bool>,
    last_check_ms: f64,
    reassert_tries: u8,
}

impl ReassertEdge {
    /// Returns `true` when it is due to perform a cheap live readback check (unchanged target,
    /// `>= STATUS_REASSERT_MS` since last check, and retry cap not exhausted).
    #[inline]
    pub fn needs_readback(&self, want: bool, now_ms: f64) -> bool {
        self.applied == Some(want)
            && self.reassert_tries < STATUS_REASSERT_MAX_TRIES
            && (now_ms - self.last_check_ms) >= STATUS_REASSERT_MS
    }

    /// Returns `true` when it is due to perform an uncapped hold readback check (unchanged target
    /// and `>= check_interval_ms` since last check). Never stops checking, so a copy holds the
    /// sender's state indefinitely even if game AI/auto-lights keep trying to reset it.
    #[inline]
    pub fn needs_hold_readback(&self, want: bool, now_ms: f64, check_interval_ms: f64) -> bool {
        self.applied == Some(want) && (now_ms - self.last_check_ms) >= check_interval_ms
    }

    /// Advances the tracker with uncapped hold-on-mismatch semantics:
    /// - Returns `Some(want)` immediately on first sight or whenever `want` changes.
    /// - Returns `None` on every subsequent frame within `check_interval_ms` (never re-applies every frame).
    /// - Once `check_interval_ms` elapses: if `live == Some(want)` returns `None`; if `live == Some(cur)`
    ///   with `cur != want` re-applies `Some(want)` indefinitely; if `live == None` returns `None`.
    pub fn step_hold(
        &mut self,
        want: bool,
        live: Option<bool>,
        now_ms: f64,
        check_interval_ms: f64,
    ) -> Option<bool> {
        if self.applied != Some(want) {
            self.applied = Some(want);
            self.last_check_ms = now_ms;
            self.reassert_tries = 0;
            return Some(want);
        }
        if (now_ms - self.last_check_ms) < check_interval_ms {
            return None;
        }
        self.last_check_ms = now_ms;
        match live {
            Some(cur) if cur == want => {
                self.reassert_tries = 0;
                None
            }
            Some(_) => {
                self.reassert_tries = self.reassert_tries.saturating_add(1);
                Some(want)
            }
            None => None,
        }
    }

    /// Advances the tracker for one frame:
    /// - Returns `Some(want)` immediately on first sight or whenever `want` changes.
    /// - Returns `None` on every subsequent frame within [`STATUS_REASSERT_MS`].
    /// - After [`STATUS_REASSERT_MS`], if `live` is `Some(cur)` and `cur != want`, re-asserts
    ///   `Some(want)` up to [`STATUS_REASSERT_MAX_TRIES`] consecutive times (a matching readback
    ///   resets the counter so later game resets are still detected).
    pub fn step(&mut self, want: bool, live: Option<bool>, now_ms: f64) -> Option<bool> {
        if self.applied != Some(want) {
            self.applied = Some(want);
            self.last_check_ms = now_ms;
            self.reassert_tries = 0;
            return Some(want);
        }
        if (now_ms - self.last_check_ms) < STATUS_REASSERT_MS {
            return None;
        }
        self.last_check_ms = now_ms;
        match live {
            Some(cur) if cur == want => {
                self.reassert_tries = 0;
                None
            }
            Some(_) => {
                if self.reassert_tries < STATUS_REASSERT_MAX_TRIES {
                    self.reassert_tries += 1;
                    Some(want)
                } else {
                    None
                }
            }
            None => None,
        }
    }
}

/// Per-frame door open/shut changes returned by [`DoorApply::step`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DoorChanges {
    /// Bitmask of doors (`0..=5`) to open this frame.
    pub open_mask: u8,
    /// Bitmask of doors (`0..=5`) to shut this frame.
    pub shut_mask: u8,
}

impl DoorChanges {
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.open_mask == 0 && self.shut_mask == 0
    }
}

/// Unified 4-state indicator / hazard tracker (`Off | Left | Right | Hazard`) with
/// edge-triggered apply and uncapped periodic readback hold (re-applies ONLY when live
/// readback differs from `want`, e.g. if steering auto-cancel `0x04EC3E40` turns off a signal).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IndicatorApply {
    applied: Option<IndicatorMode>,
    last_check_ms: f64,
}

impl IndicatorApply {
    /// Returns `true` when it is due to check live indicator channels against `want`.
    #[inline]
    pub fn needs_readback(&self, want: IndicatorMode, now_ms: f64) -> bool {
        self.applied == Some(want) && (now_ms - self.last_check_ms) >= STATUS_HOLD_CHECK_MS
    }

    /// Advances the tracker for one frame:
    /// - On first sight with `want == Off`: records `Off` without dispatching unnecessary calls on spawn.
    /// - On first sight with `want != Off` or any state change: returns `Some(want)` immediately.
    /// - On unchanged state within [`STATUS_HOLD_CHECK_MS`]: returns `None` (never applies every frame).
    /// - Once [`STATUS_HOLD_CHECK_MS`] elapses: returns `Some(want)` ONLY if `live` is `Some(cur)` and `cur != want`.
    pub fn step(
        &mut self,
        want: IndicatorMode,
        live: Option<IndicatorMode>,
        now_ms: f64,
    ) -> Option<IndicatorMode> {
        match self.applied {
            None => {
                self.applied = Some(want);
                self.last_check_ms = now_ms;
                (want != IndicatorMode::Off).then_some(want)
            }
            Some(prev) if prev != want => {
                self.applied = Some(want);
                self.last_check_ms = now_ms;
                Some(want)
            }
            Some(_) => {
                if (now_ms - self.last_check_ms) < STATUS_HOLD_CHECK_MS {
                    return None;
                }
                self.last_check_ms = now_ms;
                match live {
                    Some(cur) if cur != want => Some(want),
                    _ => None,
                }
            }
        }
    }
}

/// Edge-triggered per-door open/shut tracker for standard doors `0..=5`
/// (`FL, FR, RL, RR, Hood/Bonnet, Trunk/Boot`), with uncapped periodic drift re-assertion
/// when live door-angle readback disagrees with the wanted mask.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DoorApply {
    applied_mask: u8,
    last_check_ms: f64,
    reassert_tries: [u8; 6],
}

impl DoorApply {
    /// Returns `true` when it is due to read back live door angles (no pending edge diff
    /// and `>= STATUS_DOOR_CHECK_MS` elapsed).
    #[inline]
    pub fn needs_readback(&self, want_mask: u8, now_ms: f64) -> bool {
        let want = want_mask & vdoor::STANDARD_MASK;
        want == self.applied_mask && (now_ms - self.last_check_ms) >= STATUS_DOOR_CHECK_MS
    }

    /// Computes which doors to open/shut this frame.
    ///
    /// A fresh copy starts with `applied_mask = 0` (all closed), so a target with `want_mask = 0`
    /// emits zero door calls on spawn. Re-applies ONLY doors whose live readback disagrees.
    pub fn step(&mut self, want_mask: u8, live_mask: Option<u8>, now_ms: f64) -> DoorChanges {
        let want = want_mask & vdoor::STANDARD_MASK;
        let diff = want ^ self.applied_mask;
        let mut open_mask = diff & want;
        let mut shut_mask = diff & !want;

        if diff != 0 {
            for (i, tries) in self.reassert_tries.iter_mut().enumerate() {
                if (diff & (1u8 << i)) != 0 {
                    *tries = 0;
                }
            }
            self.applied_mask = want;
            self.last_check_ms = now_ms;
            return DoorChanges { open_mask, shut_mask };
        }

        if (now_ms - self.last_check_ms) < STATUS_DOOR_CHECK_MS {
            return DoorChanges::default();
        }
        self.last_check_ms = now_ms;

        if let Some(live_raw) = live_mask {
            let live = live_raw & vdoor::STANDARD_MASK;
            for (i, tries) in self.reassert_tries.iter_mut().enumerate() {
                let bit = 1u8 << i;
                if (live & bit) == (want & bit) {
                    *tries = 0;
                } else {
                    *tries = tries.saturating_add(1);
                    if (want & bit) != 0 {
                        open_mask |= bit;
                    } else {
                        shut_mask |= bit;
                    }
                }
            }
        }

        DoorChanges { open_mask, shut_mask }
    }

    /// Returns a bitmask of doors (`0..=5`) that have failed smooth readback reconciliation
    /// at least twice in a row and should escalate to `close_instantly = 1` when shutting.
    #[inline]
    pub fn instant_shut_mask(&self) -> u8 {
        let mut mask = 0u8;
        for (i, &tries) in self.reassert_tries.iter().enumerate() {
            if tries >= 2 {
                mask |= 1u8 << i;
            }
        }
        mask
    }
}

/// Horn action for this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HornAction {
    #[default]
    None,
    Play(i32),
    Stop,
}

/// Repeats short horn slices while held and stops cleanly when released.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HornRelay {
    on: bool,
    last_play_ms: Option<f64>,
}

impl HornRelay {
    pub fn step(&mut self, held: bool, now_ms: f64) -> HornAction {
        if held {
            if !self.on || self.last_play_ms.is_none_or(|t| now_ms - t >= HORN_REPEAT_MS) {
                self.on = true;
                self.last_play_ms = Some(now_ms);
                return HornAction::Play(HORN_SLICE_MS);
            }
            HornAction::None
        } else if self.on {
            self.on = false;
            self.last_play_ms = None;
            HornAction::Stop
        } else {
            HornAction::None
        }
    }
}

/// Retrying siren-state applicator (some vehicles reject siren state until their
/// lightbar mod part finishes streaming).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SirenApply {
    want: Option<u8>,
    set: Option<u8>,
    tries: u8,
    at_ms: f64,
}

impl SirenApply {
    pub const TRIES: u8 = 5;
    pub const RETRY_MS: f64 = 1000.0;

    pub fn due(&mut self, want: u8, now_ms: f64) -> Option<u8> {
        let want = want.min(MAX_SIREN_STATE);
        if self.want != Some(want) {
            self.want = Some(want);
            self.tries = 0;
        }
        if self.set.unwrap_or(0) == want {
            return None;
        }
        if self.tries >= Self::TRIES || (self.tries > 0 && now_ms - self.at_ms < Self::RETRY_MS) {
            return None;
        }
        self.tries += 1;
        self.at_ms = now_ms;
        Some(want)
    }

    pub fn result(&mut self, state: u8, read_back: u8) {
        if read_back == state {
            self.set = Some(state);
        }
    }

    /// Returns `true` when a previously confirmed active siren should be read back to check
    /// whether the game reset it (at most once per [`Self::RETRY_MS`]).
    #[inline]
    pub fn needs_drift_check(&self, want: u8, now_ms: f64) -> bool {
        let want = want.min(MAX_SIREN_STATE);
        want > 0
            && self.want == Some(want)
            && self.set == Some(want)
            && (now_ms - self.at_ms) >= Self::RETRY_MS
    }

    /// Re-arms siren application if the game reset the live siren state while `want > 0`.
    pub fn check_drift(&mut self, live_state: u8, now_ms: f64) {
        if let Some(want) = self.want
            && want > 0
            && self.set == Some(want)
            && (now_ms - self.at_ms) >= Self::RETRY_MS
        {
            if live_state != want {
                self.set = None;
                self.tries = 0;
            } else {
                self.at_ms = now_ms;
            }
        }
    }
}

/// Summary of discrete status actions applied during one [`apply_vehicle_status`] call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusApplyReport {
    pub engine_applied: Option<bool>,
    pub lights_applied: Option<bool>,
    pub high_beams_applied: Option<bool>,
    /// Post-apply live readback from `VEHICLE::_GET_LIGHTS_STATE` + `CVehicleLightsComponent`,
    /// populated whenever headlights or high beams were applied on this tick.
    pub lights_readback: Option<VehicleLightsRaw>,
    pub brake_lights_applied: Option<bool>,
    pub indicator_left_applied: Option<bool>,
    pub indicator_right_applied: Option<bool>,
    pub siren_applied: Option<bool>,
    pub siren_state_applied: Option<u8>,
    pub horn_action: HornAction,
    pub doors_opened: u8,
    pub doors_shut: u8,
    /// `true` when door changes were triggered by a live readback mismatch (reconciliation)
    /// rather than an incoming wire mask change.
    pub doors_reconciled: bool,
    /// Post-apply live door bitmask read back from `GET_VEHICLE_DOOR_ANGLE_RATIO` when
    /// doors were applied on this tick.
    pub doors_readback: Option<u8>,
}

impl StatusApplyReport {
    /// Returns `true` if any light/siren switch was applied this frame.
    #[inline]
    pub const fn any_lights_applied(&self) -> bool {
        self.lights_applied.is_some()
            || self.high_beams_applied.is_some()
            || self.brake_lights_applied.is_some()
            || self.indicator_left_applied.is_some()
            || self.indicator_right_applied.is_some()
            || self.siren_applied.is_some()
            || self.siren_state_applied.is_some()
    }

    /// Returns `true` if any door was opened or shut this frame.
    #[inline]
    pub const fn any_doors_applied(&self) -> bool {
        self.doors_opened != 0 || self.doors_shut != 0
    }
}

/// Per-copy discrete status cache.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CarStatusApplied {
    pub engine: ReassertEdge,
    pub lights: ReassertEdge,
    pub high_beams: ReassertEdge,
    pub brake_lights: Edge,
    pub indicators: IndicatorApply,
    pub siren: Edge,
    pub siren_state: SirenApply,
    pub horn: HornRelay,
    pub doors: DoorApply,
    pub damage: Option<[f32; 3]>,
    pub damage_at_ms: Option<f64>,
}

/// Per-copy road `carinput` tracking state (NEVER active on aircraft).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CarInputState {
    pub active: bool,
    pub engine_primed: bool,
    pub defs_probed: bool,
    pub enable_tried: bool,
    pub ranges: [Option<(f32, f32)>; 4],
    pub last_written: Option<[f32; 4]>,
    pub checked_frames: u32,
    pub won_frames: u32,
    pub flipped_since_ms: Option<f64>,
}

impl CarInputState {
    /// Checks last frame's write against `got` readback (each key clamped to its
    /// `KeyDef` range) and updates `checked_frames` / `won_frames`.
    pub fn record_readback(&mut self, got: Option<[f32; 4]>) {
        let (Some(got), Some(want)) = (got, self.last_written) else {
            return;
        };
        self.checked_frames = self.checked_frames.saturating_add(1);
        let matched = want
            .iter()
            .zip(got.iter())
            .zip(self.ranges.iter())
            .all(|((&w, &g), r)| {
                let expected = r.map_or(w, |(lo, hi)| if lo <= hi { w.clamp(lo, hi) } else { w });
                (expected - g).abs() <= CI_READBACK_TOLERANCE
            });
        if matched {
            self.won_frames = self.won_frames.saturating_add(1);
        }
    }

    /// Tracks whether a ground copy has been upside down while the remote car is
    /// upright for [`FLIPPED_SNAP_MS`].
    pub fn flipped_too_long(&mut self, copy_up_z: f32, remote_up_z: f32, now_ms: f64) -> bool {
        if copy_up_z < 0.0 && remote_up_z > 0.3 {
            let since = *self.flipped_since_ms.get_or_insert(now_ms);
            if now_ms - since >= FLIPPED_SNAP_MS {
                self.flipped_since_ms = None;
                return true;
            }
        } else {
            self.flipped_since_ms = None;
        }
        false
    }
}

/// Persistent per-copy synchronization state owned by the caller for each live
/// remote vehicle copy (cached [`ScriptHandle`], `carinput` state, discrete
/// status edges).
#[derive(Clone, Debug, Default)]
pub struct VehicleCopyState {
    pub cached_handle: Option<ScriptHandle>,
    pub car_input: CarInputState,
    pub status: CarStatusApplied,
}

/// Summary returned by [`apply_vehicle`] for diagnostics / telemetry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ApplyVehicleReport {
    pub live_class: VehicleClass,
    pub used_driver_inputs: bool,
    pub used_aircraft_controls: bool,
    pub ci_enable_triggered: bool,
    pub motion: MotionCommand,
    pub status: StatusApplyReport,
}

// ---------------------------------------------------------------------------
// Pure gating helpers (unit-tested to guarantee aircraft safety!)
// ---------------------------------------------------------------------------

/// Pure gate deciding whether road `carinput` (`steering/throttle/brake/handbrake`)
/// may run on this vehicle copy.
///
/// Requires BOTH the live entity class AND the remote target class to be
/// `Road | Bike`, remote controls to be `Driver(_)`, and `enable_driver_inputs`.
#[inline]
pub const fn should_apply_driver_inputs(
    live_class: VehicleClass,
    target_class: VehicleClass,
    controls: VehicleControls,
    enable_driver_inputs: bool,
) -> bool {
    enable_driver_inputs
        && live_class.is_road_or_bike()
        && target_class.is_road_or_bike()
        && matches!(controls, VehicleControls::Driver(_))
}

/// Pure gate deciding whether aircraft flight controls (`pitch/roll/yaw/throttle`)
/// may be written to this vehicle copy.
#[inline]
pub const fn should_apply_aircraft_controls(
    live_class: VehicleClass,
    target_class: VehicleClass,
    controls: VehicleControls,
    aircraft_controls_verified: bool,
) -> bool {
    aircraft_controls_verified
        && live_class.is_aircraft()
        && target_class.is_aircraft()
        && matches!(controls, VehicleControls::Aircraft(_))
}

/// Pure gate deciding whether the 60-frame readback / `veh_set_ci_enabled_h`
/// fallback may run.
///
/// **NEVER** returns `true` for aircraft (`Heli | Plane`), boats, or `Other`
/// (S4 Part A Rank 2).
#[inline]
pub const fn should_run_ci_readback_enable(
    live_class: VehicleClass,
    checked_frames: u32,
    won_frames: u32,
    enable_tried: bool,
) -> bool {
    live_class.is_road_or_bike()
        && !enable_tried
        && checked_frames >= CI_ENABLE_FALLBACK_FRAMES
        && won_frames == 0
}

// ---------------------------------------------------------------------------
// Control-input writers (`veh_ci_store` / `veh_set_ci_float_h`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CiWriter {
    Store(u64),
    Native(u64),
}

fn select_ci_writer(rvas: &RvaTable, prefer_native: bool) -> Option<CiWriter> {
    let store = resolve_rva(rvas, "veh_ci_store", RVA_VEH_CI_STORE);
    let native = resolve_rva(rvas, "veh_set_ci_float_h", RVA_VEH_SET_CI_FLOAT_H);
    match (prefer_native, store != 0 && rvas.ped_entity_id != 0, native != 0) {
        (true, _, true) | (_, false, true) => Some(CiWriter::Native(native)),
        (_, true, _) => Some(CiWriter::Store(store)),
        _ => None,
    }
}

fn write_ci_pairs(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    writer: CiWriter,
    veh: u64,
    handle: Option<ScriptHandle>,
    pairs: &[(u32, f32)],
) -> bool {
    if base == 0 || (veh as usize) < USER_MIN_ADDR {
        return false;
    }
    match writer {
        CiWriter::Store(rva) => {
            let Some(id) = read_entity_id(veh, veh_slab, rvas) else {
                return false;
            };
            // SAFETY: verified `veh_ci_store(u32 id, u64 key64, const CiValue* /*align 16*/, u32 flags)`
            // (`docs/research/carinput/NOTES.md` §3, §11.1).
            let f: extern "system" fn(u32, u64, *const CiValue, u32) =
                unsafe { core::mem::transmute((base + rva) as usize) };
            for &(hash, v) in pairs {
                let val = CiValue::float(v);
                f(id, ci_key64(hash), &val, CI_FORCED);
            }
            true
        }
        CiWriter::Native(rva) => {
            let Some(h) = handle.or_else(|| get_script_handle(gt, base, rvas, veh)) else {
                return false;
            };
            // SAFETY: verified `veh_set_ci_float_h(&ScriptHandle, u64 hash, f32, u32 flags)` (NOTES §9).
            let f: extern "system" fn(*const ScriptHandle, u64, f32, u32) =
                unsafe { core::mem::transmute((base + rva) as usize) };
            for &(hash, v) in pairs {
                f(&h, u64::from(hash), v, CI_FORCED);
            }
            true
        }
    }
}

/// Writes road driver inputs (`steering`, `throttle`, `brake`, `handbrake`) with
/// `CI_FORCED` (`0x20000`) to a Road/Bike copy.
pub fn write_driver_inputs(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    handle: Option<ScriptHandle>,
    inputs: DriverInputs,
    prefer_native: bool,
) -> bool {
    if !classify(veh, veh_slab, rvas).is_road_or_bike() {
        return false;
    }
    let Some(writer) = select_ci_writer(rvas, prefer_native) else {
        return false;
    };
    let pairs = [
        (CI_KEY_STEERING, inputs.steer.clamp(-1.0, 1.0)),
        (CI_KEY_THROTTLE, inputs.throttle.clamp(-1.0, 1.0)),
        (CI_KEY_BRAKE, inputs.brake.clamp(0.0, 1.0)),
        (CI_KEY_HANDBRAKE, if inputs.handbrake { 1.0 } else { 0.0 }),
    ];
    write_ci_pairs(gt, base, rvas, veh_slab, writer, veh, handle, &pairs)
}

/// Writes neutral road inputs once on release so `ci_resolve` clears stale/latched
/// values (`docs/research/carinput/NOTES.md` §5).
pub fn write_neutral_car_inputs(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    handbrake: bool,
) -> bool {
    write_driver_inputs(
        gt,
        base,
        rvas,
        veh_slab,
        veh,
        None,
        DriverInputs {
            steer: 0.0,
            throttle: 0.0,
            brake: 0.0,
            handbrake,
        },
        false,
    )
}

/// Writes verified aircraft flight controls (`pitch`, `roll`, `yaw`, `throttle`)
/// with `CI_FORCED` (`0x20000`). Only invoked when `aircraft_controls_verified == true`.
pub fn write_aircraft_controls(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    handle: Option<ScriptHandle>,
    controls: AircraftControls,
    prefer_native: bool,
) -> bool {
    if !classify(veh, veh_slab, rvas).is_aircraft() {
        return false;
    }
    let Some(writer) = select_ci_writer(rvas, prefer_native) else {
        return false;
    };
    let pairs = [
        (CI_KEY_PITCH, controls.pitch.clamp(-1.0, 1.0)),
        (CI_KEY_ROLL, controls.roll.clamp(-1.0, 1.0)),
        (CI_KEY_YAW, controls.yaw.clamp(-1.0, 1.0)),
        (CI_KEY_THROTTLE, controls.throttle.clamp(-1.0, 1.0)),
    ];
    write_ci_pairs(gt, base, rvas, veh_slab, writer, veh, handle, &pairs)
}

fn enable_road_ci_keys(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh: u64,
    handle: Option<ScriptHandle>,
    keys: &[u32],
) {
    let fn_en = resolve_rva(rvas, "veh_set_ci_enabled_h", RVA_VEH_SET_CI_ENABLED_H);
    if base == 0 || fn_en == 0 {
        return;
    }
    let Some(h) = handle.or_else(|| get_script_handle(gt, base, rvas, veh)) else {
        return;
    };
    // SAFETY: verified `veh_set_ci_enabled_h(&ScriptHandle, u64 hash, u8 enabled)` (NOTES §9).
    let f: extern "system" fn(*const ScriptHandle, u64, u8) =
        unsafe { core::mem::transmute((base + fn_en) as usize) };
    for &hash in keys {
        f(&h, u64::from(hash), 1);
    }
}

fn set_angular_velocity_with_handle(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: ScriptHandle,
    ang_vel: [f32; 3],
) -> bool {
    let fn_set = resolve_rva(
        rvas,
        "set_entity_angular_velocity_h",
        RVA_SET_ENTITY_ANGULAR_VELOCITY_H,
    );
    if base == 0
        || fn_set == 0
        || !handle.is_valid()
        || !ang_vel.iter().all(|v| v.is_finite())
    {
        return false;
    }
    let v = Vec4A([ang_vel[0], ang_vel[1], ang_vel[2], 0.0]);
    // SAFETY: `ENTITY::SET_ENTITY_ANGULAR_VELOCITY(*const ScriptHandle, *const Vec4A)`.
    // Gated to `0` by default until impl RVA is extracted from handler `0x03C12E90`.
    let f: extern "system" fn(*const ScriptHandle, *const Vec4A) =
        unsafe { core::mem::transmute((base + fn_set) as usize) };
    f(&handle, &v);
    true
}

// ---------------------------------------------------------------------------
// Main per-frame `apply_vehicle` entry point
// ---------------------------------------------------------------------------

/// Applies a remote vehicle target state onto a local vehicle copy for one frame:
/// - Projective velocity blending using remote `pos`, `rot`, `lin_vel`, `ang_vel`,
///   and `send_timestamp_ms`.
/// - Speed-scaled snap threshold `max(6.0 m, speed * 0.3 s)` and speed-scaled
///   correction velocity cap.
/// - Full 3D quaternion SLERP for aircraft (`Heli | Plane`), yaw-gated SLERP for
///   `carinput`-driven road vehicles.
/// - Strict road-class gating: `carinput` and the 60-frame readback /
///   `veh_set_ci_enabled_h` path NEVER run on aircraft.
/// - Discrete status sync (engine, lights, high beams, siren state, horn, damage).
#[allow(clippy::too_many_arguments)]
pub fn apply_vehicle(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    copy: u64,
    state: &mut VehicleCopyState,
    target: &RemoteVehicleTarget,
    dt_s: f32,
    opts: &ApplyVehicleOptions,
) -> Option<ApplyVehicleReport> {
    let copy_u = copy as usize;
    if copy_u < USER_MIN_ADDR {
        return None;
    }

    // Always classify the LIVE entity on this machine (never trust wire class alone!).
    let live_class = classify(copy, veh_slab, rvas);
    let cur_mat = match veh_slab {
        Some(s) => read_matrix_in_slab(s, copy_u, rvas)?,
        None => read_matrix_veh(copy_u, rvas)?,
    };
    let cur_rot = quat_from_basis(cur_mat.right, cur_mat.forward, cur_mat.up);

    // Resolve and cache ScriptHandle once per copy to avoid per-frame registry overhead.
    if state.cached_handle.is_none_or(|h| !h.is_valid()) {
        state.cached_handle = get_script_handle(gt, base, rvas, copy);
    }
    let handle = state.cached_handle;

    // Engine velocity of the copy (falls back to remote velocity on first frame if unreadable).
    let cur_vel = handle
        .and_then(|h| read_velocity_with_handle(gt, base, rvas, h))
        .unwrap_or(target.lin_vel);

    // 1. Class-gated controls (carinput ONLY for Road/Bike; aircraft controls ONLY if verified).
    let use_driver_inputs = should_apply_driver_inputs(
        live_class,
        target.class,
        target.controls,
        opts.enable_driver_inputs,
    );
    let use_aircraft_controls = should_apply_aircraft_controls(
        live_class,
        target.class,
        target.controls,
        opts.aircraft_controls_verified,
    );

    let mut ci_enable_triggered = false;

    if use_driver_inputs {
        if let VehicleControls::Driver(drv) = target.controls {
            // Prime engine ON & keep-engine-on-abandoned once when carinput engages.
            if !state.car_input.engine_primed {
                state.car_input.engine_primed = true;
                if let Some(h) = handle {
                    let fn_eng = resolve_rva(rvas, "veh_set_engine_on_h", RVA_VEH_SET_ENGINE_ON_H);
                    if base != 0 && fn_eng != 0 && (target.flags & vflag::ENGINE_ON) != 0 {
                        let f: extern "system" fn(*const ScriptHandle, u8, u8, u8) =
                            unsafe { core::mem::transmute((base + fn_eng) as usize) };
                        f(&h, 1, 1, 1);
                    }
                    let fn_keep = resolve_rva(
                        rvas,
                        "veh_keep_engine_on_abandoned_h",
                        RVA_VEH_KEEP_ENGINE_ON_ABANDONED_H,
                    );
                    if base != 0 && fn_keep != 0 {
                        let f: extern "system" fn(*const ScriptHandle, u8) =
                            unsafe { core::mem::transmute((base + fn_keep) as usize) };
                        f(&h, 1);
                    }
                }
            }

            // Readback & 60-frame `veh_set_ci_enabled_h` fallback — Road/Bike ONLY!
            if let Some(comp) = ecs_comp(
                gt,
                base,
                rvas,
                resolve_rva(rvas, "veh_steer_comp", RVA_VEH_STEER_COMP),
                veh_slab,
                copy,
            ) {
                if !state.car_input.defs_probed {
                    state.car_input.defs_probed = true;
                    let mut disabled_keys = Vec::new();
                    for (idx, &(name, hash)) in ROAD_CI_KEYS.iter().enumerate() {
                        if let Some(def) = read_ci_key_def(gt, base, rvas, comp, name, hash) {
                            if def.min.is_finite() && def.max.is_finite() && def.min <= def.max {
                                state.car_input.ranges[idx] = Some((def.min, def.max));
                            }
                            if def.enabled == Some(0) {
                                disabled_keys.push(hash);
                            }
                        }
                    }
                    if !disabled_keys.is_empty() {
                        state.car_input.enable_tried = true;
                        enable_road_ci_keys(gt, base, rvas, copy, handle, &disabled_keys);
                        ci_enable_triggered = true;
                    }
                }

                let got = (|| {
                    Some([
                        fetch_ci_float(gt, base, rvas, comp, CI_KEY_STEERING)?,
                        fetch_ci_float(gt, base, rvas, comp, CI_KEY_THROTTLE)?,
                        fetch_ci_float(gt, base, rvas, comp, CI_KEY_BRAKE)?,
                        fetch_ci_float(gt, base, rvas, comp, CI_KEY_HANDBRAKE)?,
                    ])
                })();
                state.car_input.record_readback(got);

                if should_run_ci_readback_enable(
                    live_class,
                    state.car_input.checked_frames,
                    state.car_input.won_frames,
                    state.car_input.enable_tried,
                ) {
                    state.car_input.enable_tried = true;
                    let hashes = ROAD_CI_KEYS.map(|(_, h)| h);
                    enable_road_ci_keys(gt, base, rvas, copy, handle, &hashes);
                    ci_enable_triggered = true;
                }
            }

            if write_driver_inputs(
                gt,
                base,
                rvas,
                veh_slab,
                copy,
                handle,
                drv,
                opts.prefer_native_ci_writer,
            ) {
                state.car_input.active = true;
                state.car_input.last_written = Some([
                    drv.steer.clamp(-1.0, 1.0),
                    drv.throttle.clamp(-1.0, 1.0),
                    drv.brake.clamp(0.0, 1.0),
                    if drv.handbrake { 1.0 } else { 0.0 },
                ]);
            }
        }
    } else {
        // Release stale carinput state once if a road copy transitions out of driver inputs.
        if state.car_input.active {
            if live_class.is_road_or_bike() {
                let leave_parked = (target.flags & vflag::ENGINE_ON) == 0;
                let _ = write_neutral_car_inputs(gt, base, rvas, veh_slab, copy, leave_parked);
            }
            state.car_input.active = false;
            state.car_input.last_written = None;
        }
        // Aircraft verified flight controls (NEVER runs 60-frame `veh_set_ci_enabled_h`!).
        if use_aircraft_controls
            && let VehicleControls::Aircraft(ac) = target.controls
        {
            let _ = write_aircraft_controls(
                gt,
                base,
                rvas,
                veh_slab,
                copy,
                handle,
                ac,
                opts.prefer_native_ci_writer,
            );
        }
    }

    // 2. Projective velocity blending & orientation SLERP.
    let age_s = ((target.now_ms - target.send_timestamp_ms) * 0.001) as f32;
    let (_, _, tgt_up) = basis_from_quat(target.rot);
    let flipped = live_class.is_road_or_bike()
        && state
            .car_input
            .flipped_too_long(cur_mat.up[2], tgt_up[2], target.now_ms);

    let motion = compute_vehicle_blend(
        &opts.blend,
        live_class,
        use_driver_inputs,
        cur_mat.pos,
        cur_rot,
        cur_vel,
        target.pos,
        target.rot,
        target.lin_vel,
        target.ang_vel,
        age_s,
        dt_s,
        target.snapped || flipped,
    );

    match motion {
        MotionCommand::Hold { .. } => {}
        MotionCommand::Snap {
            pos,
            rot,
            vel,
            ang_vel,
            warp,
            ..
        } => {
            let (r, f, u) = basis_from_quat(rot);
            let mat = Mat34V {
                right: [r[0], r[1], r[2], 0.0],
                forward: [f[0], f[1], f[2], 0.0],
                up: [u[0], u[1], u[2], 0.0],
                pos_packed: pack_sector_pos(pos),
            };
            let _ = set_matrix(gt, veh_slab, copy, &mat, warp);
            if let Some(h) = handle {
                let _ = set_velocity_with_handle(gt, base, rvas, h, vel);
                let _ = set_angular_velocity_with_handle(gt, base, rvas, h, ang_vel);
            } else {
                let _ = set_velocity(gt, veh_slab, base, rvas, copy, None, vel);
            }
        }
        MotionCommand::Blend {
            vel, rot, ang_vel, ..
        } => {
            if let Some(q) = rot {
                let (r, f, u) = basis_from_quat(q);
                let mat = Mat34V {
                    right: [r[0], r[1], r[2], 0.0],
                    forward: [f[0], f[1], f[2], 0.0],
                    up: [u[0], u[1], u[2], 0.0],
                    pos_packed: pack_sector_pos(cur_mat.pos),
                };
                // Always `warp = false` on streaming orientation slerps!
                let _ = set_matrix(gt, veh_slab, copy, &mat, false);
            }
            if let Some(h) = handle {
                let _ = set_velocity_with_handle(gt, base, rvas, h, vel);
                if let Some(w) = ang_vel {
                    let _ = set_angular_velocity_with_handle(gt, base, rvas, h, w);
                }
            } else {
                let _ = set_velocity(gt, veh_slab, base, rvas, copy, None, vel);
            }
        }
    }

    // 3. Discrete vehicle status (engine, lights, high beams, brake lights, indicators, siren, horn, doors, damage).
    let status = if let Some(h) = handle {
        apply_vehicle_status(
            gt,
            base,
            rvas,
            veh_slab,
            copy,
            h,
            live_class,
            &mut state.status,
            state.car_input.active,
            target,
            opts.siren_no_driver,
        )
    } else {
        StatusApplyReport::default()
    };

    Some(ApplyVehicleReport {
        live_class,
        used_driver_inputs: use_driver_inputs,
        used_aircraft_controls: use_aircraft_controls,
        ci_enable_triggered,
        motion,
        status,
    })
}

/// Updates the headlights (`byte 0`) and high-beams (`byte 1`) channels in the 36-byte
/// `CVehicleEngineComp + 0x278` lighting state buffer and commits them via `veh_set_neon_flags`
/// (`0x00FB00B0`), preserving neon bytes `8..11` and all other channels (ported from
/// `src/hook.rs:20607` `apply_vehicle_light_channel`).
pub fn apply_vehicle_light_channels(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    headlights: bool,
    high_beams: bool,
) -> bool {
    let fn_neon = resolve_rva(rvas, "veh_set_neon_flags", RVA_VEH_SET_NEON_FLAGS);
    if base == 0 || fn_neon == 0 || (veh as usize) < USER_MIN_ADDR {
        return false;
    }
    let Some(comp) = ecs_comp(
        gt,
        base,
        rvas,
        resolve_rva(rvas, "get_veh_engine_comp", RVA_GET_VEH_ENGINE_COMP),
        veh_slab,
        veh,
    ) else {
        return false;
    };
    let (Some(head32), Some(tail4)) = (
        veh_read::<[u8; 32]>((comp + OFF_VEH_LIGHT_REQUEST) as usize),
        veh_read::<[u8; 4]>((comp + OFF_VEH_LIGHT_REQUEST + 0x20) as usize),
    ) else {
        return false;
    };
    #[repr(C, align(16))]
    struct LightStateBuf([u8; 48]);
    let mut buf = LightStateBuf([0u8; 48]);
    buf.0[0..32].copy_from_slice(&head32);
    buf.0[32..36].copy_from_slice(&tail4);
    buf.0[0] = u8::from(headlights);
    buf.0[1] = u8::from(high_beams);
    // SAFETY: verified 2-arg `veh_set_neon_flags(engine_comp, *const u8 /*16-aligned 36B+*/)`
    // (`src/hook.rs:20651`, `docs/research/sync-state/NOTES.md` §7).
    let set_flags: extern "system" fn(u64, *const u8) =
        unsafe { core::mem::transmute((base + fn_neon) as usize) };
    set_flags(comp, buf.0.as_ptr());
    true
}

/// Optional door-latch control helper ported from `src/hook.rs:23680` (`apply_vehicle_door_latch`).
/// Resolves `veh_set_door_control` dynamically (default `0`, safe no-op unless populated in `rvas.json`).
pub fn apply_vehicle_door_latch(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: ScriptHandle,
    door_idx: i32,
    open: bool,
) -> bool {
    let fn_ctrl = resolve_rva(rvas, "veh_set_door_control", RVA_VEH_SET_DOOR_CONTROL);
    if base == 0 || fn_ctrl == 0 || !handle.is_valid() {
        return false;
    }
    // SAFETY: `veh_set_door_control(*const ScriptHandle, i32 door_idx, u8 open)` (gated to 0 by default).
    let f: extern "system" fn(*const ScriptHandle, i32, u8) =
        unsafe { core::mem::transmute((base + fn_ctrl) as usize) };
    f(&handle, door_idx, u8::from(open));
    true
}

/// Opens and shuts individual vehicle doors (`0..=5`: FL, FR, RL, RR, Hood/Bonnet, Trunk/Boot)
/// using the verified `VEHICLE::SET_VEHICLE_DOOR_OPEN` (`0x04A9DAD0` -> `0x04A9DB30`:
/// `(CVehicle*, i32 door_idx, u8 loose, u8 open_instantly)`) and `VEHICLE::SET_VEHICLE_DOOR_SHUT`
/// (`0x04A9D9C0` -> `0x04A9DA10`: `(CVehicle*, i32 door_idx, u8 close_instantly)`).
///
/// NOTE: Does NOT call the legacy misnamed `veh_door_shut` (`0x04A9DE80`), which only toggles
/// bit `0x10` of `[CDoor + 0x5C]` and does not close doors.
///
/// Returns `(opened_mask, shut_mask)` of doors for which the native call was dispatched.
pub fn apply_vehicle_doors_mask(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh: u64,
    handle: Option<ScriptHandle>,
    open_mask: u8,
    shut_mask: u8,
) -> (u8, u8) {
    apply_vehicle_doors_mask_ex(gt, base, rvas, veh, handle, open_mask, shut_mask, 0)
}

/// Variant of [`apply_vehicle_doors_mask`] that allows passing `close_instantly = 1` for
/// specific door bits in `close_instantly_mask` (used when smooth shut retries still read
/// open during readback reconciliation).
#[allow(clippy::too_many_arguments)]
pub fn apply_vehicle_doors_mask_ex(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh: u64,
    handle: Option<ScriptHandle>,
    open_mask: u8,
    shut_mask: u8,
    close_instantly_mask: u8,
) -> (u8, u8) {
    if base == 0 || (veh as usize) < USER_MIN_ADDR {
        return (0, 0);
    }
    let open_bits = open_mask & vdoor::STANDARD_MASK;
    let shut_bits = shut_mask & vdoor::STANDARD_MASK;
    let instant_bits = close_instantly_mask & vdoor::STANDARD_MASK;
    let mut did_open = 0u8;
    let mut did_shut = 0u8;

    if open_bits != 0 {
        let fn_open_h = resolve_rva(rvas, "veh_set_door_open_h", RVA_VEH_SET_DOOR_OPEN_H);
        let fn_open = resolve_rva(rvas, "veh_door_open", RVA_VEH_DOOR_OPEN);
        let valid_h = handle.filter(|h| h.is_valid());
        if fn_open_h != 0
            && let Some(h) = valid_h
        {
            // SAFETY: verified `VEHICLE::SET_VEHICLE_DOOR_OPEN(*const ScriptHandle, i32 door_idx, u8 loose, u8 open_instantly)`
            // (`0x04A9DAD0`, handler `0x04A92E20`, hash `0x5B98DBEDAAF31C6D`).
            let f: extern "system" fn(*const ScriptHandle, i32, u8, u8) =
                unsafe { core::mem::transmute((base + fn_open_h) as usize) };
            for d in 0..6u8 {
                let bit = vdoor::bit(d);
                if (open_bits & bit) != 0 {
                    let _ = apply_vehicle_door_latch(gt, base, rvas, h, i32::from(d), true);
                    // `loose = 0` (held at target angle 1.0), `open_instantly = 0` (smooth open).
                    f(&h, i32::from(d), 0, 0);
                    did_open |= bit;
                }
            }
        } else if fn_open != 0 {
            // SAFETY: verified `veh_door_open(CVehicle*, i32 door_idx, u8 loose, u8 open_instantly)`
            // (`0x04A9DB30`, tail-called by `0x04A9DAD0`).
            let f: extern "system" fn(u64, i32, u8, u8) =
                unsafe { core::mem::transmute((base + fn_open) as usize) };
            for d in 0..6u8 {
                let bit = vdoor::bit(d);
                if (open_bits & bit) != 0 {
                    if let Some(h) = valid_h {
                        let _ = apply_vehicle_door_latch(gt, base, rvas, h, i32::from(d), true);
                    }
                    f(veh, i32::from(d), 0, 0);
                    did_open |= bit;
                }
            }
        }
    }

    if shut_bits != 0 {
        let fn_shut_h = resolve_rva(rvas, "veh_set_door_shut_h", RVA_VEH_SET_DOOR_SHUT_H);
        let fn_shut_direct = resolve_rva(rvas, "veh_door_shut_direct", RVA_VEH_DOOR_SHUT_DIRECT);
        let valid_h = handle.filter(|h| h.is_valid());
        if fn_shut_h != 0
            && let Some(h) = valid_h
        {
            // SAFETY: verified `VEHICLE::SET_VEHICLE_DOOR_SHUT(*const ScriptHandle, i32 door_idx, u8 close_instantly)`
            // (`0x04A9D9C0`, handler `0x04A92E90`, hash `0xE02F15F695C3DB46`).
            let f: extern "system" fn(*const ScriptHandle, i32, u8) =
                unsafe { core::mem::transmute((base + fn_shut_h) as usize) };
            for d in 0..6u8 {
                let bit = vdoor::bit(d);
                if (shut_bits & bit) != 0 {
                    let _ = apply_vehicle_door_latch(gt, base, rvas, h, i32::from(d), false);
                    let close_instantly = u8::from((instant_bits & bit) != 0);
                    f(&h, i32::from(d), close_instantly);
                    did_shut |= bit;
                }
            }
        } else if fn_shut_direct != 0 {
            // SAFETY: verified `veh_door_shut_direct(CVehicle*, i32 door_idx, u8 close_instantly)`
            // (`0x04A9DA10`, tail-called by `0x04A9D9C0`).
            let f: extern "system" fn(u64, i32, u8) =
                unsafe { core::mem::transmute((base + fn_shut_direct) as usize) };
            for d in 0..6u8 {
                let bit = vdoor::bit(d);
                if (shut_bits & bit) != 0 {
                    if let Some(h) = valid_h {
                        let _ = apply_vehicle_door_latch(gt, base, rvas, h, i32::from(d), false);
                    }
                    let close_instantly = u8::from((instant_bits & bit) != 0);
                    f(veh, i32::from(d), close_instantly);
                    did_shut |= bit;
                }
            }
        }
    }

    (did_open, did_shut)
}

/// Applies discrete switches (engine, headlights, high beams, brake lights, indicators,
/// siren, siren state `0..=5`, horn, doors `0..=5`, part damage) to a copy vehicle on change
/// and re-asserts at most once per [`STATUS_REASSERT_MS`] only if the game reset them.
#[allow(clippy::too_many_arguments)]
pub fn apply_vehicle_status(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    handle: ScriptHandle,
    live_class: VehicleClass,
    applied: &mut CarStatusApplied,
    carinput_active: bool,
    target: &RemoteVehicleTarget,
    siren_no_driver: bool,
) -> StatusApplyReport {
    let mut report = StatusApplyReport::default();
    if base == 0 || !handle.is_valid() {
        return report;
    }

    // Emergency siren state (0..=5) with retry until lightbar part streams in, plus 1 s drift check.
    let want_siren_flag = (target.flags & vflag::SIREN) != 0;
    let want_siren_state = if target.siren_state > 0 {
        target.siren_state.min(MAX_SIREN_STATE)
    } else if want_siren_flag {
        1
    } else {
        0
    };
    if applied
        .siren_state
        .needs_drift_check(want_siren_state, target.now_ms)
        && let Some(live_siren) = ecs_comp(
            gt,
            base,
            rvas,
            resolve_rva(rvas, "get_veh_door_lock_comp", RVA_GET_VEH_DOOR_LOCK_COMP),
            veh_slab,
            veh,
        )
        .and_then(|c| veh_read::<u8>((c + OFF_VEH_LIGHT_STATE) as usize))
        .map(siren_state_of)
    {
        applied.siren_state.check_drift(live_siren, target.now_ms);
    }

    if let Some(want_state) = applied.siren_state.due(want_siren_state, target.now_ms) {
        let fn_siren_state = resolve_rva(
            rvas,
            "veh_set_emergency_siren_state_h",
            RVA_VEH_SET_EMERGENCY_SIREN_STATE_H,
        );
        if fn_siren_state != 0 {
            let f: extern "system" fn(*const ScriptHandle, u32, u32, u32) =
                unsafe { core::mem::transmute((base + fn_siren_state) as usize) };
            f(&handle, u32::from(want_state), 0, 0);
            report.siren_state_applied = Some(want_state);
            if siren_no_driver {
                let fn_nd = resolve_rva(
                    rvas,
                    "veh_set_siren_no_driver_h",
                    RVA_VEH_SET_SIREN_NO_DRIVER_H,
                );
                if fn_nd != 0 {
                    let g: extern "system" fn(*const ScriptHandle, u8) =
                        unsafe { core::mem::transmute((base + fn_nd) as usize) };
                    g(&handle, u8::from(want_state != 0));
                }
            }
            let read_back = ecs_comp(
                gt,
                base,
                rvas,
                resolve_rva(rvas, "get_veh_door_lock_comp", RVA_GET_VEH_DOOR_LOCK_COMP),
                veh_slab,
                veh,
            )
            .and_then(|c| veh_read::<u8>((c + OFF_VEH_LIGHT_STATE) as usize))
            .map_or(want_state, siren_state_of);
            applied.siren_state.result(want_state, read_back);
        } else {
            applied.siren_state.result(want_state, want_state);
        }
    }

    let call_u8 = |rva: u64, on: bool| -> bool {
        if rva != 0 {
            let f: extern "system" fn(*const ScriptHandle, u8) =
                unsafe { core::mem::transmute((base + rva) as usize) };
            f(&handle, u8::from(on));
            true
        } else {
            false
        }
    };

    // Engine running (on change, plus 1 s readback re-assert if the game turned it off).
    let want_engine = (target.flags & vflag::ENGINE_ON) != 0;
    let live_engine = if applied.engine.needs_readback(want_engine, target.now_ms) {
        ecs_comp(
            gt,
            base,
            rvas,
            resolve_rva(rvas, "get_veh_fuel_comp", RVA_GET_VEH_FUEL_COMP),
            veh_slab,
            veh,
        )
        .and_then(|c| veh_read::<u8>((c + OFF_VEH_ENGINE_RUNNING) as usize))
        .map(|b| (b & VEH_ENGINE_RUNNING_BIT) != 0)
    } else {
        None
    };
    if let Some(on) = applied.engine.step(want_engine, live_engine, target.now_ms) {
        let fn_keep = resolve_rva(
            rvas,
            "veh_keep_engine_on_abandoned_h",
            RVA_VEH_KEEP_ENGINE_ON_ABANDONED_H,
        );
        if fn_keep != 0 {
            let g: extern "system" fn(*const ScriptHandle, u8) =
                unsafe { core::mem::transmute((base + fn_keep) as usize) };
            g(&handle, u8::from(on));
        }
        let fn_eng = resolve_rva(rvas, "veh_set_engine_on_h", RVA_VEH_SET_ENGINE_ON_H);
        if fn_eng != 0 {
            let f: extern "system" fn(*const ScriptHandle, u8, u8, u8) =
                unsafe { core::mem::transmute((base + fn_eng) as usize) };
            f(&handle, u8::from(on), 1, 1);
            report.engine_applied = Some(on);
        }
    }

    // Headlights, high beams & indicators: shared cheap readback check (at most once per
    // `STATUS_HOLD_CHECK_MS`), re-applying ONLY when live readback disagrees so copies hold
    // the sender's state indefinitely without hammering natives every frame.
    let want_high_beams = (target.flags & vflag::HIGH_BEAMS) != 0;
    let want_lights = (target.flags & vflag::LIGHTS) != 0 || want_high_beams;
    let want_ind = IndicatorMode::from_flags(target.flags);

    let need_lights_rb = applied
        .lights
        .needs_hold_readback(want_lights, target.now_ms, STATUS_HOLD_CHECK_MS)
        || applied
            .high_beams
            .needs_hold_readback(want_high_beams, target.now_ms, STATUS_HOLD_CHECK_MS)
        || applied.indicators.needs_readback(want_ind, target.now_ms);

    let pre_raw = if need_lights_rb {
        Some(read_vehicle_lights_raw(
            gt,
            base,
            rvas,
            veh_slab,
            veh,
            Some(handle),
            None,
        ))
    } else {
        None
    };

    // Wait for light entries to stream in (`entries_ready()`) before trusting `low=0`/`high=0`
    // readback on a freshly spawned copy, so we re-apply cleanly once entries appear.
    let (live_lights, live_high_beams, live_ind) = match pre_raw {
        Some(rb) if rb.entries_ready() => (rb.low_beam, rb.high_beam, rb.decode_indicators()),
        _ => (None, None, None),
    };

    let apply_lights = applied.lights.step_hold(
        want_lights,
        live_lights,
        target.now_ms,
        STATUS_HOLD_CHECK_MS,
    );
    let apply_high = applied.high_beams.step_hold(
        want_high_beams,
        live_high_beams,
        target.now_ms,
        STATUS_HOLD_CHECK_MS,
    );
    let apply_ind = applied.indicators.step(want_ind, live_ind, target.now_ms);

    let fn_set_lights_state = resolve_rva(
        rvas,
        "veh_set_lights_state_h",
        RVA_VEH_SET_LIGHTS_STATE_H,
    );
    let mut any_light_channel_dispatched = false;

    if apply_lights.is_some() || apply_high.is_some() {
        let mut lights_dispatched = false;
        let mut high_dispatched = false;
        let mode = if want_lights { 2 } else { 1 };

        // 1. Verified `VEHICLE::_SET_HEADLIGHT_STATE_OF_VEHICLE(&h, mode, 0, 0)` (`0x05E8B870`):
        // writes `comp + 0x60 & 7` (`2 = on`, `1 = off`) so auto-headlights/auto-high-beams
        // (`mode == 0`) stop running on the copy.
        let fn_set_hl_state = resolve_rva(
            rvas,
            "veh_set_headlight_state_h",
            RVA_VEH_SET_HEADLIGHT_STATE_H,
        );
        if fn_set_hl_state != 0 {
            // SAFETY: verified `0x05E8B870(*const ScriptHandle, i32 mode, i32 delay_mode, i32 delay_ms)`.
            let f: extern "system" fn(*const ScriptHandle, i32, i32, i32) =
                unsafe { core::mem::transmute((base + fn_set_hl_state) as usize) };
            f(&handle, mode, 0, 0);
            lights_dispatched = true;
        }

        // 2. Verified `VEHICLE::SET_VEHICLE_LIGHTS(&h, mode)` (`0x058E01F0`): `2` = force on,
        // `1` = force off. Locks `LIGHT_HASH_HEADLIGHTS` (`0xC6A2C4F2`) and clears
        // `LIGHT_HASH_DRL` (`0x3EDD8F5C`) in `comp + 0x28` at priority 4 so AI/auto cannot override.
        let fn_set_lights = resolve_rva(rvas, "veh_set_lights_h", RVA_VEH_SET_LIGHTS_H);
        if fn_set_lights != 0 {
            // SAFETY: verified `veh_set_lights_h(*const ScriptHandle, i32 mode)`
            // (`docs/research/sync-state/NOTES.md` §7 & Appendix, `0x058E0240`).
            let f: extern "system" fn(*const ScriptHandle, i32) =
                unsafe { core::mem::transmute((base + fn_set_lights) as usize) };
            f(&handle, mode);
            lights_dispatched = true;
        }

        // 3. High beams (`LIGHT_HASH_HIGH_BEAMS` = `0xE3A0BAC9`):
        // Prefer `VEHICLE::_SET_LIGHTS_STATE(&h, hash, on, 0, 0)` (`0x04AA1640`), which calls the
        // exact same `0x019B8E40` priority-4 locked path (`comp + 0x28`) as `SET_VEHICLE_LIGHTS`
        // for both ON and OFF (including clearing high beams when `want_lights == false`), with
        // `VEHICLE::SET_VEHICLE_FULLBEAM(&h, on)` (`0x04A9D610`) as fallback if disabled in `rvas.json`.
        if fn_set_lights_state != 0 {
            // SAFETY: verified `VEHICLE::_SET_LIGHTS_STATE` impl `0x04AA1640`
            // `(*const ScriptHandle, u32 light_hash, u8 on, u32 delay_mode, u32 delay_ms)`.
            let f: extern "system" fn(*const ScriptHandle, u32, u8, u32, u32) =
                unsafe { core::mem::transmute((base + fn_set_lights_state) as usize) };
            f(&handle, LIGHT_HASH_HIGH_BEAMS, u8::from(want_high_beams), 0, 0);
            high_dispatched = true;
        } else {
            let fn_fullbeam = resolve_rva(rvas, "veh_set_fullbeam_h", RVA_VEH_SET_FULLBEAM_H);
            if call_u8(fn_fullbeam, want_high_beams) {
                high_dispatched = true;
            }
        }

        // 4. Optional explicit native overrides if populated in `rvas.json` (default `0`).
        if let Some(on) = apply_lights
            && call_u8(
                resolve_rva(
                    rvas,
                    "veh_set_headlights_native",
                    RVA_VEH_SET_HEADLIGHTS_NATIVE,
                ),
                on,
            )
        {
            lights_dispatched = true;
        }
        if let Some(on) = apply_high
            && call_u8(
                resolve_rva(
                    rvas,
                    "veh_set_highbeams_native",
                    RVA_VEH_SET_HIGHBEAMS_NATIVE,
                ),
                on,
            )
        {
            high_dispatched = true;
        }

        if lights_dispatched || high_dispatched {
            any_light_channel_dispatched = true;
        }
        if apply_lights.is_some() && lights_dispatched {
            report.lights_applied = apply_lights;
        }
        if apply_high.is_some() && high_dispatched {
            report.high_beams_applied = apply_high;
        }
    }

    // Indicators / hazards: `INDICATOR_LEFT` (`0xE91D4563`), `INDICATOR_RIGHT` (`0xF9C8D7FC`),
    // and `HAZARD` (`0x45497C0D`) are mutually exclusive inside `0x0006C840`.
    // Prefer `VEHICLE::_SET_LIGHTS_STATE` (`0x04AA1640`, priority 4 locked in `comp + 0x28`,
    // immune to steering auto-cancel `0x04EC3E40`), clearing inactive channels before setting
    // the active channel; fall back to `VEHICLE::SET_VEHICLE_INDICATOR_LIGHTS` (`0x04A9D340`).
    if let Some(ind_mode) = apply_ind {
        let mut ind_dispatched = false;
        if fn_set_lights_state != 0 {
            // SAFETY: verified `VEHICLE::_SET_LIGHTS_STATE` impl `0x04AA1640`
            // `(*const ScriptHandle, u32 light_hash, u8 on, u32 delay_mode, u32 delay_ms)`.
            let f: extern "system" fn(*const ScriptHandle, u32, u8, u32, u32) =
                unsafe { core::mem::transmute((base + fn_set_lights_state) as usize) };
            match ind_mode {
                IndicatorMode::Off => {
                    f(&handle, LIGHT_HASH_HAZARD, 0, 0, 0);
                    f(&handle, LIGHT_HASH_INDICATOR_LEFT, 0, 0, 0);
                    f(&handle, LIGHT_HASH_INDICATOR_RIGHT, 0, 0, 0);
                }
                IndicatorMode::Left => {
                    f(&handle, LIGHT_HASH_HAZARD, 0, 0, 0);
                    f(&handle, LIGHT_HASH_INDICATOR_RIGHT, 0, 0, 0);
                    f(&handle, LIGHT_HASH_INDICATOR_LEFT, 1, 0, 0);
                }
                IndicatorMode::Right => {
                    f(&handle, LIGHT_HASH_HAZARD, 0, 0, 0);
                    f(&handle, LIGHT_HASH_INDICATOR_LEFT, 0, 0, 0);
                    f(&handle, LIGHT_HASH_INDICATOR_RIGHT, 1, 0, 0);
                }
                IndicatorMode::Hazard => {
                    f(&handle, LIGHT_HASH_INDICATOR_LEFT, 0, 0, 0);
                    f(&handle, LIGHT_HASH_INDICATOR_RIGHT, 0, 0, 0);
                    f(&handle, LIGHT_HASH_HAZARD, 1, 0, 0);
                }
            }
            ind_dispatched = true;
        } else {
            let fn_ind = resolve_rva(
                rvas,
                "veh_set_indicator_lights_h",
                RVA_VEH_SET_INDICATOR_LIGHTS_H,
            );
            if fn_ind != 0 {
                // SAFETY: verified `VEHICLE::SET_VEHICLE_INDICATOR_LIGHTS(*const ScriptHandle, u8 is_left, u8 on)`
                // (`0x04A9D340`, handler `0x04A938A0`: `1` = left `0xE91D4563`, `0` = right `0xF9C8D7FC`).
                let f: extern "system" fn(*const ScriptHandle, u8, u8) =
                    unsafe { core::mem::transmute((base + fn_ind) as usize) };
                match ind_mode {
                    IndicatorMode::Off => {
                        f(&handle, 1, 0);
                        f(&handle, 0, 0);
                    }
                    IndicatorMode::Left => {
                        f(&handle, 0, 0);
                        f(&handle, 1, 1);
                    }
                    IndicatorMode::Right => {
                        f(&handle, 1, 0);
                        f(&handle, 0, 1);
                    }
                    IndicatorMode::Hazard => {
                        f(&handle, 1, 1);
                        f(&handle, 0, 1);
                    }
                }
                ind_dispatched = true;
            }
        }
        if ind_dispatched {
            let (l, r) = ind_mode.to_left_right();
            report.indicator_left_applied = Some(l);
            report.indicator_right_applied = Some(r);
            any_light_channel_dispatched = true;
        }
    }

    if any_light_channel_dispatched {
        report.lights_readback = Some(read_vehicle_lights_raw(
            gt,
            base,
            rvas,
            veh_slab,
            veh,
            Some(handle),
            None,
        ));
    }

    // Brake lights: verified `VEHICLE::SET_VEHICLE_BRAKE_LIGHTS(&h, on)` (`0x05A17BC0`,
    // handler `0x04A92030`, locks `0x6D5BC0DC` when `on=1`, unlocks via `0x0006D920` when `on=0`),
    // falling back to `veh_set_brake_h` when disabled and `carinput` is inactive.
    let want_brake = (target.flags & vflag::BRAKE_LIGHTS) != 0;
    if let Some(on) = applied.brake_lights.step(want_brake) {
        let fn_brake_lights = resolve_rva(
            rvas,
            "veh_set_brake_lights_h",
            RVA_VEH_SET_BRAKE_LIGHTS_H,
        );
        if fn_brake_lights != 0 {
            if call_u8(fn_brake_lights, on) {
                report.brake_lights_applied = Some(on);
            }
        } else if !carinput_active && live_class.is_road_or_bike() {
            let fn_brake = resolve_rva(rvas, "veh_set_brake_h", RVA_VEH_SET_BRAKE_H);
            if call_u8(fn_brake, on) {
                report.brake_lights_applied = Some(on);
            }
        }
    }

    // Siren boolean flag (`SET_VEHICLE_SIREN`).
    if let Some(on) = applied
        .siren
        .step(want_siren_flag || want_siren_state > 0)
        && call_u8(resolve_rva(rvas, "veh_set_siren_h", RVA_VEH_SET_SIREN_H), on)
    {
        report.siren_applied = Some(on);
    }

    // Horn relay (plays short slices while held, stops cleanly on release).
    let horn_act = applied
        .horn
        .step((target.flags & vflag::HORN) != 0, target.now_ms);
    match horn_act {
        HornAction::Play(dur) => {
            let fn_play = resolve_rva(
                rvas,
                "veh_play_horn_for_duration_h",
                RVA_VEH_PLAY_HORN_FOR_DURATION_H,
            );
            if fn_play != 0 {
                let f: extern "system" fn(*const ScriptHandle, i32) =
                    unsafe { core::mem::transmute((base + fn_play) as usize) };
                f(&handle, dur);
                report.horn_action = HornAction::Play(dur);
            }
        }
        HornAction::Stop => {
            let fn_stop = resolve_rva(rvas, "veh_stop_horn_h", RVA_VEH_STOP_HORN_H);
            if fn_stop != 0 {
                let f: extern "system" fn(*const ScriptHandle) =
                    unsafe { core::mem::transmute((base + fn_stop) as usize) };
                f(&handle);
                report.horn_action = HornAction::Stop;
            }
        }
        HornAction::None => {}
    }

    // Doors open/shut (`0..=5`: FL, FR, RL, RR, Hood/Bonnet, Trunk/Boot — skipped on bikes).
    if live_class != VehicleClass::Bike {
        let live_doors = if applied
            .doors
            .needs_readback(target.doors_open, target.now_ms)
        {
            read_vehicle_doors_with_handle(gt, base, rvas, handle)
        } else {
            None
        };
        let door_changes = applied
            .doors
            .step(target.doors_open, live_doors, target.now_ms);
        if !door_changes.is_empty() {
            let instant_shut = applied.doors.instant_shut_mask() & door_changes.shut_mask;
            let (opened, shut) = apply_vehicle_doors_mask_ex(
                gt,
                base,
                rvas,
                veh,
                Some(handle),
                door_changes.open_mask,
                door_changes.shut_mask,
                instant_shut,
            );
            report.doors_opened = opened;
            report.doors_shut = shut;
            report.doors_reconciled = live_doors.is_some();
            report.doors_readback = read_vehicle_doors_with_handle(gt, base, rvas, handle);
        }
    }

    if let Some(want_parts) = target.damage_parts {
        let changed = applied.damage.is_none_or(|d| {
            d.iter()
                .zip(want_parts)
                .any(|(a, b)| (a - b).abs() >= DAMAGE_STEP)
        });
        let due = applied
            .damage_at_ms
            .is_none_or(|t| target.now_ms - t >= DAMAGE_EVERY_MS);
        if changed && due {
            applied.damage = Some(want_parts);
            applied.damage_at_ms = Some(target.now_ms);
            let setters = [
                resolve_rva(rvas, "veh_set_engine_health_h", RVA_VEH_SET_ENGINE_HEALTH_H),
                resolve_rva(rvas, "veh_set_body_health_h", RVA_VEH_SET_BODY_HEALTH_H),
                resolve_rva(
                    rvas,
                    "veh_set_petrol_tank_health_h",
                    RVA_VEH_SET_PETROL_TANK_HEALTH_H,
                ),
            ];
            for (rva, val) in setters.into_iter().zip(want_parts) {
                if rva != 0 && val.is_finite() {
                    let f: extern "system" fn(*const ScriptHandle, f32) =
                        unsafe { core::mem::transmute((base + rva) as usize) };
                    f(&handle, val.clamp(0.0, 1.0));
                }
            }
        }
    }

    // Legacy steer bias fallback ONLY for Road/Bike when `carinput` is NOT active.
    if !carinput_active
        && live_class.is_road_or_bike()
        && let VehicleControls::Driver(drv) = target.controls
    {
        let fn_bias = resolve_rva(rvas, "veh_set_steer_bias_h", RVA_VEH_SET_STEER_BIAS_H);
        if fn_bias != 0
            && ecs_comp(
                gt,
                base,
                rvas,
                resolve_rva(rvas, "veh_steer_comp", RVA_VEH_STEER_COMP),
                veh_slab,
                veh,
            )
            .is_some()
        {
            let f: extern "system" fn(*const ScriptHandle, f32) =
                unsafe { core::mem::transmute((base + fn_bias) as usize) };
            f(&handle, drv.steer.clamp(-1.0, 1.0));
        }
    }

    report
}

/// Pure change plan produced by [`plan_vehicle_looks_fit`] describing what needs to change on
/// a remote vehicle copy so its mod kit, preset, livery, paint, light bar, and parts match `want`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VehicleLooksFitPlan {
    /// Factory preset to apply FIRST via `veh_apply_preset_native` (sets kit + preset + tags +
    /// preset items such as police light bar & agency livery).
    pub preset: Option<u32>,
    /// Mod item hashes missing on the copy (each replaces whatever is currently in its slot).
    pub add: Vec<u32>,
    /// Mod item hashes installed on the copy in slots `want` has nothing in (only populated when
    /// `!keep_extra && want.parts_complete`).
    pub remove: Vec<u32>,
}

impl VehicleLooksFitPlan {
    /// Returns `true` when no preset change, additions, or removals are needed.
    #[inline]
    pub fn is_done(&self) -> bool {
        self.preset.is_none() && self.add.is_empty() && self.remove.is_empty()
    }
}

/// Computes the exact preset/add/remove diff needed to make `have` match `want`.
///
/// - `add` preserves `want.parts` order (paint & livery first) and skips zero or already-fitted
///   items.
/// - `remove` only removes items when `!keep_extra && want.parts_complete` and skips items whose
///   non-zero slot will already be overwritten by an item in `want.parts`.
/// - `preset` is scheduled when `want.preset != 0 && want.preset != have.preset` and either
///   parts differ, `want.parts` is empty, or the kit differs (`want.kit != 0 && want.kit != have.kit`).
pub fn plan_vehicle_looks_fit(
    want: &VehicleLooks,
    have: &VehicleLooks,
    keep_extra: bool,
) -> VehicleLooksFitPlan {
    let mut add = Vec::new();
    for &(_, item) in &want.parts {
        if item != 0 && !have.parts.iter().any(|&(_, i)| i == item) && !add.contains(&item) {
            add.push(item);
        }
    }
    let mut remove = Vec::new();
    if !keep_extra && want.parts_complete {
        for &(slot, item) in &have.parts {
            let wanted = want
                .parts
                .iter()
                .any(|&(s, i)| i == item || (slot != 0 && s == slot));
            if item != 0 && !wanted && !remove.contains(&item) {
                remove.push(item);
            }
        }
    }
    let kit_differs = want.kit != 0 && want.kit != have.kit;
    let preset = if want.preset != 0
        && want.preset != have.preset
        && (!add.is_empty() || !remove.is_empty() || want.parts.is_empty() || kit_differs)
    {
        Some(want.preset)
    } else {
        None
    };
    VehicleLooksFitPlan { preset, add, remove }
}

/// Detailed result of one [`apply_vehicle_looks_detailed`] pass on a live road vehicle copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VehicleLooksApplyReport {
    /// Resolved `CVehicleModComp*` pointer.
    pub comp: u64,
    pub kit_before: u32,
    pub kit_after: u32,
    pub preset_before: u32,
    pub preset_after: u32,
    /// `true` if `veh_apply_preset_native` was invoked during this pass.
    pub preset_applied: bool,
    /// `true` if a preset change was planned but `veh_apply_preset_native` RVA was `0`.
    pub preset_rva_missing: bool,
    /// Number of mod items accepted (`ret != 0`) by `veh_add_mod_item_native`.
    pub items_added: usize,
    /// Number of mod items rejected (`ret == 0`) by `veh_add_mod_item_native`.
    pub items_add_failed: usize,
    /// Number of extra mod items accepted (`ret != 0`) by `veh_remove_mod_item_native`.
    pub items_removed: usize,
    /// Number of extra mod items rejected (`ret == 0`) by `veh_remove_mod_item_native`.
    pub items_remove_failed: usize,
    /// `true` if removals were planned but `veh_remove_mod_item_native` RVA was `0`.
    pub remove_rva_missing: bool,
    /// `true` if optional `dirt_level` was applied via `set_veh_dirt_level`.
    pub dirt_applied: bool,
    /// Post-pass readback count of missing items still not fitted.
    pub remaining_missing: usize,
    /// Post-pass readback count of extra items still present.
    pub remaining_extra: usize,
    /// `true` when post-pass readback confirms zero missing and zero extra items.
    pub converged: bool,
}

impl VehicleLooksApplyReport {
    /// Returns `true` if any preset, mod item, or dirt change was executed this pass.
    #[inline]
    pub const fn mutated_vehicle(&self) -> bool {
        self.preset_applied || self.items_added > 0 || self.items_removed > 0 || self.dirt_applied
    }

    /// Returns `true` if any RVA was missing or any add/remove call failed or remained unapplied.
    #[inline]
    pub const fn has_failures(&self) -> bool {
        self.preset_rva_missing
            || self.remove_rva_missing
            || self.items_add_failed > 0
            || self.items_remove_failed > 0
            || !self.converged
    }
}

/// Outcome returned by [`apply_vehicle_looks_detailed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VehicleLooksApplyOutcome {
    /// Terminal skip (non-road class, invalid entity, or required RVAs unavailable).
    Skipped(&'static str),
    /// Copy is not ready yet (model still streaming, draw handler missing, or mod component null).
    NotReady {
        model_loaded: bool,
        has_draw_handler: bool,
        has_mod_comp: bool,
    },
    /// Attempted apply (or confirmed already converged) against the live mod component.
    Applied(VehicleLooksApplyReport),
}

/// Checks whether `model_hash64` is currently resident in memory via `get_model_id_from_hash64`
/// (`0x000BF810`) + `is_model_loaded_by_id` (`0x005F30E0`).
///
/// If either RVA is explicitly disabled (`0`), returns `true` so downstream draw-handler and
/// mod-component readiness checks still gate safely without locking out.
pub fn is_vehicle_model_loaded(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    model_hash64: u64,
) -> bool {
    if base == 0 || model_hash64 == 0 {
        return false;
    }
    let fn_get_id = resolve_rva(rvas, "get_model_id_from_hash64", RVA_GET_MODEL_ID_FROM_HASH64);
    let fn_loaded = resolve_rva(rvas, "is_model_loaded_by_id", RVA_IS_MODEL_LOADED_BY_ID);
    if fn_get_id == 0 || fn_loaded == 0 {
        return true;
    }
    // SAFETY: verified 3-arg `get_model_id_from_hash64(u64, *mut u32, u32)` on game thread.
    let get_id: extern "system" fn(u64, *mut u32, u32) =
        unsafe { core::mem::transmute((base + fn_get_id) as usize) };
    let mut model_id: u32 = 0x3F_FFFF;
    get_id(model_hash64, &mut model_id, 0);
    if (model_id & 0x3F_FFFF) == 0x3F_FFFF {
        return false;
    }
    // SAFETY: verified 1-arg `is_model_loaded_by_id(u32 fw_model_id) -> u8` on game thread.
    let is_loaded: extern "system" fn(u32) -> u8 =
        unsafe { core::mem::transmute((base + fn_loaded) as usize) };
    is_loaded(model_id) != 0
}

/// Applies mod-kit preset, fitted parts (paint, livery, light bar, body/visual mods), and
/// optional dirt level to a live road vehicle copy once its model, draw handler, and mod
/// component have loaded.
///
/// Strictly gated on [`VehicleClass::is_road_or_bike`] (S4 Part A Rank 5 fix 2) and guarded on
/// non-null `get_veh_mod_comp` (`docs/research/looks/NOTES.md` E4/E5/E15).
#[allow(clippy::too_many_arguments)]
pub fn apply_vehicle_looks_detailed(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    model_hash64: u64,
    want: &VehicleLooks,
    keep_extra: bool,
) -> VehicleLooksApplyOutcome {
    if base == 0 || (veh as usize) < USER_MIN_ADDR {
        return VehicleLooksApplyOutcome::Skipped("invalid base or vehicle pointer");
    }
    if !classify(veh, veh_slab, rvas).is_road_or_bike() {
        return VehicleLooksApplyOutcome::Skipped("non-road vehicle class");
    }
    let fn_mod_comp = resolve_rva(rvas, "get_veh_mod_comp", RVA_GET_VEH_MOD_COMP);
    if fn_mod_comp == 0 {
        return VehicleLooksApplyOutcome::Skipped("get_veh_mod_comp RVA unavailable");
    }
    let fn_add = resolve_rva(rvas, "veh_add_mod_item_native", RVA_VEH_ADD_MOD_ITEM_NATIVE);
    if fn_add == 0 {
        return VehicleLooksApplyOutcome::Skipped("veh_add_mod_item_native RVA unavailable");
    }

    // Apply only after the copy model, draw handler, and mod component are loaded.
    let model_loaded =
        model_hash64 == 0 || is_vehicle_model_loaded(gt, base, rvas, model_hash64);
    let has_draw_handler = if rvas.entity_draw_handler != 0 {
        let dh_off = rvas.entity_draw_handler as usize;
        let dh = match veh_slab {
            Some(s) => s.read_field_in_entity::<u64>(veh as usize, dh_off),
            None => (veh as usize).checked_add(dh_off).and_then(veh_read::<u64>),
        };
        dh.is_some_and(|p| (p as usize) >= USER_MIN_ADDR)
    } else {
        true
    };
    let comp = ecs_comp(gt, base, rvas, fn_mod_comp, veh_slab, veh);
    let has_mod_comp = comp.is_some();
    if !model_loaded || !has_draw_handler || !has_mod_comp {
        return VehicleLooksApplyOutcome::NotReady {
            model_loaded,
            has_draw_handler,
            has_mod_comp,
        };
    }
    let comp_ptr = comp.unwrap_or(0);

    let Some(h) = get_script_handle(gt, base, rvas, veh) else {
        return VehicleLooksApplyOutcome::NotReady {
            model_loaded,
            has_draw_handler,
            has_mod_comp,
        };
    };
    let Some(mut have) = read_vehicle_looks(gt, base, rvas, veh_slab, veh) else {
        return VehicleLooksApplyOutcome::NotReady {
            model_loaded,
            has_draw_handler,
            has_mod_comp,
        };
    };

    let mut report = VehicleLooksApplyReport {
        comp: comp_ptr,
        kit_before: have.kit,
        kit_after: have.kit,
        preset_before: have.preset,
        preset_after: have.preset,
        ..VehicleLooksApplyReport::default()
    };

    let mut plan = plan_vehicle_looks_fit(want, &have, keep_extra);
    if plan.is_done() && want.dirt_level.is_none() {
        report.converged = true;
        return VehicleLooksApplyOutcome::Applied(report);
    }

    // 1. Preset first: sets kit (+0x2E0), preset (+0x2E4), kit tags (+0x680 incl. "police"),
    //    removes non-preset items, and fits preset items (e.g. cop light bar + livery).
    if let Some(preset) = plan.preset {
        let fn_preset = resolve_rva(
            rvas,
            "veh_apply_preset_native",
            RVA_VEH_APPLY_PRESET_NATIVE,
        );
        if fn_preset == 0 {
            report.preset_rva_missing = true;
        } else {
            // SAFETY: verified 2-arg `_APPLY_VEHICLE_PRESET_BY_HASH` inner `(&ScriptHandle, u32)`;
            // mod component verified non-null on this tick (`docs/research/looks/NOTES.md` E14/E15).
            let apply_preset: extern "system" fn(*const ScriptHandle, u32) =
                unsafe { core::mem::transmute((base + fn_preset) as usize) };
            apply_preset(&h, preset);
            report.preset_applied = true;

            // Re-check component and re-read fitted items after the preset changed them.
            if ecs_comp(gt, base, rvas, fn_mod_comp, veh_slab, veh).is_none() {
                return VehicleLooksApplyOutcome::NotReady {
                    model_loaded,
                    has_draw_handler,
                    has_mod_comp: false,
                };
            }
            if let Some(updated) = read_vehicle_looks(gt, base, rvas, veh_slab, veh) {
                have = updated;
                report.kit_after = have.kit;
                report.preset_after = have.preset;
                plan = plan_vehicle_looks_fit(want, &have, keep_extra);
            }
        }
    }

    // 2. Fit missing mod items (each replaces whatever was previously in its slot).
    if !plan.add.is_empty() {
        // SAFETY: verified 2-arg `_ADD_MOD_ITEM_TO_VEHICLE` inner `(&ScriptHandle, u32) -> u8`;
        // mod component verified non-null on this tick (`docs/research/looks/NOTES.md` E4/E8/E9).
        let add_mod: extern "system" fn(*const ScriptHandle, u32) -> u8 =
            unsafe { core::mem::transmute((base + fn_add) as usize) };
        for &item in &plan.add {
            if add_mod(&h, item) != 0 {
                report.items_added += 1;
            } else {
                report.items_add_failed += 1;
            }
        }
    }

    // 3. Remove extra mod items the original car does not have (only when `!keep_extra && complete`).
    if !plan.remove.is_empty() {
        let fn_rem = resolve_rva(
            rvas,
            "veh_remove_mod_item_native",
            RVA_VEH_REMOVE_MOD_ITEM_NATIVE,
        );
        if fn_rem == 0 {
            report.remove_rva_missing = true;
        } else {
            // SAFETY: verified 2-arg `_REMOVE_MOD_ITEM_FROM_VEHICLE` inner `(&ScriptHandle, u32) -> u8`.
            let rem_mod: extern "system" fn(*const ScriptHandle, u32) -> u8 =
                unsafe { core::mem::transmute((base + fn_rem) as usize) };
            for &item in &plan.remove {
                if rem_mod(&h, item) != 0 {
                    report.items_removed += 1;
                } else {
                    report.items_remove_failed += 1;
                }
            }
        }
    }

    // 4. Optional dirt level (`0..=255` -> `0.0..=1.0`) when supplied.
    if let Some(dirt_u8) = want.dirt_level {
        let fn_dirt_comp = resolve_rva(rvas, "get_veh_dirt_comp", RVA_GET_VEH_DIRT_COMP);
        let fn_set_dirt = resolve_rva(rvas, "set_veh_dirt_level", RVA_SET_VEH_DIRT_LEVEL);
        if fn_dirt_comp != 0
            && fn_set_dirt != 0
            && let Some(dirt_comp) = ecs_comp(gt, base, rvas, fn_dirt_comp, veh_slab, veh)
        {
            // SAFETY: verified 6-arg `SetVehDirtLevel(comp, f32 0..1, 2, 0, 1u8, 0u64)`.
            let set_dirt: extern "system" fn(u64, f32, u32, u32, u8, u64) =
                unsafe { core::mem::transmute((base + fn_set_dirt) as usize) };
            set_dirt(dirt_comp, (f32::from(dirt_u8) / 255.0).clamp(0.0, 1.0), 2, 0, 1, 0);
            report.dirt_applied = true;
        }
    }

    // 5. Post-apply readback to verify convergence and report any remaining gaps.
    if let Some(after) = read_vehicle_looks(gt, base, rvas, veh_slab, veh) {
        report.kit_after = after.kit;
        report.preset_after = after.preset;
        let rem_plan = plan_vehicle_looks_fit(want, &after, keep_extra);
        report.remaining_missing = rem_plan.add.len();
        report.remaining_extra = rem_plan.remove.len();
        report.converged = rem_plan.add.is_empty() && rem_plan.remove.is_empty();
    } else {
        report.remaining_missing = plan.add.len();
        report.remaining_extra = plan.remove.len();
        report.converged = false;
    }

    VehicleLooksApplyOutcome::Applied(report)
}

/// Applies mod-kit preset and parts (`VehicleLooks`) to a road vehicle copy.
///
/// Strictly gated on [`VehicleClass::is_road_or_bike`] (S4 Part A Rank 5 fix 2)
/// so aircraft and boats never enter mod-kit code paths.
pub fn apply_vehicle_looks(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    want: &VehicleLooks,
    keep_extra: bool,
) -> bool {
    matches!(
        apply_vehicle_looks_detailed(gt, base, rvas, veh_slab, veh, 0, want, keep_extra),
        VehicleLooksApplyOutcome::Applied(r) if r.converged
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carinput_and_60_frame_enable_never_run_on_aircraft_or_boats() {
        let drv = VehicleControls::Driver(DriverInputs {
            steer: 0.5,
            throttle: 0.8,
            brake: 0.0,
            handbrake: false,
        });
        // Road & Bike allow carinput
        assert!(should_apply_driver_inputs(VehicleClass::Road, VehicleClass::Road, drv, true));
        assert!(should_apply_driver_inputs(VehicleClass::Bike, VehicleClass::Bike, drv, true));
        // Even if remote claims Road, if LIVE entity is Plane/Heli/Boat/Other -> DENIED!
        for live in [
            VehicleClass::Plane,
            VehicleClass::Heli,
            VehicleClass::Boat,
            VehicleClass::Other,
        ] {
            assert!(!should_apply_driver_inputs(live, VehicleClass::Road, drv, true));
            assert!(!should_apply_driver_inputs(live, live, drv, true));
            // 60-frame readback / veh_set_ci_enabled MUST NEVER trigger on non-road classes!
            assert!(
                !should_run_ci_readback_enable(live, 60, 0, false),
                "veh_set_ci_enabled must NEVER run on {live:?}"
            );
            assert!(!should_run_ci_readback_enable(live, 500, 0, false));
        }

        // Road/Bike triggers once at >= 60 frames with 0 wins, never twice
        assert!(!should_run_ci_readback_enable(VehicleClass::Road, 59, 0, false));
        assert!(should_run_ci_readback_enable(VehicleClass::Road, 60, 0, false));
        assert!(should_run_ci_readback_enable(VehicleClass::Bike, 60, 0, false));
        assert!(!should_run_ci_readback_enable(VehicleClass::Road, 60, 1, false));
        assert!(!should_run_ci_readback_enable(VehicleClass::Road, 60, 0, true));
    }

    #[test]
    fn aircraft_controls_require_explicit_verification_flag() {
        let ac = VehicleControls::Aircraft(AircraftControls {
            pitch: 0.2,
            roll: -0.1,
            yaw: 0.0,
            throttle: 0.9,
            ..AircraftControls::default()
        });
        assert!(!should_apply_aircraft_controls(VehicleClass::Plane, VehicleClass::Plane, ac, false));
        assert!(should_apply_aircraft_controls(VehicleClass::Plane, VehicleClass::Plane, ac, true));
        assert!(should_apply_aircraft_controls(VehicleClass::Heli, VehicleClass::Heli, ac, true));
        assert!(!should_apply_aircraft_controls(VehicleClass::Road, VehicleClass::Plane, ac, true));
    }

    #[test]
    fn horn_relay_and_siren_retry_state_machines() {
        let mut horn = HornRelay::default();
        assert_eq!(horn.step(false, 0.0), HornAction::None);
        assert_eq!(horn.step(true, 100.0), HornAction::Play(HORN_SLICE_MS));
        assert_eq!(horn.step(true, 200.0), HornAction::None);
        assert_eq!(horn.step(true, 360.0), HornAction::Play(HORN_SLICE_MS));
        assert_eq!(horn.step(false, 400.0), HornAction::Stop);
        assert_eq!(horn.step(false, 500.0), HornAction::None);

        let mut siren = SirenApply::default();
        assert_eq!(siren.due(0, 0.0), None);
        assert_eq!(siren.due(3, 100.0), Some(3));
        siren.result(3, 0); // refused (lightbar not ready)
        assert_eq!(siren.due(3, 500.0), None); // retry backoff
        assert_eq!(siren.due(3, 1200.0), Some(3));
        siren.result(3, 3); // took!
        assert_eq!(siren.due(3, 5000.0), None);
        // Periodic drift check: if game still reads 3 -> stays quiet; if game resets to 0 -> re-arms!
        assert!(siren.needs_drift_check(3, 2500.0));
        siren.check_drift(3, 2500.0);
        assert_eq!(siren.due(3, 2600.0), None);
        assert!(!siren.needs_drift_check(3, 3000.0));
        assert!(siren.needs_drift_check(3, 3600.0));
        siren.check_drift(0, 3600.0); // game reset siren!
        assert_eq!(siren.due(3, 3600.0), Some(3));
    }

    #[test]
    fn reassert_edge_applies_once_per_change_and_only_reasserts_when_game_resets() {
        let mut edge = ReassertEdge::default();

        // First frame: applies immediately once
        assert_eq!(edge.step(true, None, 100.0), Some(true));
        // Subsequent frames (< 1 s): NEVER applies every frame!
        for t in [116.0, 200.0, 500.0, 1099.0] {
            assert!(!edge.needs_readback(true, t));
            assert_eq!(edge.step(true, Some(false), t), None);
        }

        // At 1 s: live readback matches (`true`) -> zero calls!
        assert!(edge.needs_readback(true, 1100.0));
        assert_eq!(edge.step(true, Some(true), 1100.0), None);
        assert!(!edge.needs_readback(true, 1500.0));

        // At 2.1 s: game reset it to `false` -> re-asserts ONCE!
        assert!(edge.needs_readback(true, 2100.0));
        assert_eq!(edge.step(true, Some(false), 2100.0), Some(true));
        // Next frame: quiet again!
        assert_eq!(edge.step(true, Some(false), 2116.0), None);

        // If readback keeps disagreeing, retries cap at STATUS_REASSERT_MAX_TRIES (already did 1)
        let mut t = 3100.0;
        for _ in 1..STATUS_REASSERT_MAX_TRIES {
            assert_eq!(edge.step(true, Some(false), t), Some(true));
            t += STATUS_REASSERT_MS;
        }
        // Retry cap hit -> stops re-asserting until target changes!
        assert!(!edge.needs_readback(true, t));
        assert_eq!(edge.step(true, Some(false), t), None);

        // Target changes to `false` -> applies immediately once and resets retry counter!
        assert_eq!(edge.step(false, None, t + 16.0), Some(false));
        assert_eq!(edge.step(false, None, t + 32.0), None);
        // After 1 s if game turned it back on -> re-asserts `false`!
        assert!(edge.needs_readback(false, t + 16.0 + STATUS_REASSERT_MS));
        assert_eq!(edge.step(false, Some(true), t + 16.0 + STATUS_REASSERT_MS), Some(false));
    }

    #[test]
    fn door_apply_edges_open_and_shut_once_not_every_frame() {
        let mut doors = DoorApply::default();

        // Fresh copy starts with all doors closed -> target 0 produces ZERO calls!
        assert_eq!(doors.step(0, None, 0.0), DoorChanges::default());
        assert_eq!(doors.step(0, None, 16.0), DoorChanges::default());

        // Remote opens driver door + hood (bonnet) -> opens ONLY those two, ONCE!
        let want1 = vdoor::FRONT_LEFT | vdoor::HOOD;
        assert_eq!(
            doors.step(want1, None, 100.0),
            DoorChanges {
                open_mask: want1,
                shut_mask: 0,
            }
        );
        // Next 60 frames with same target -> ZERO calls!
        for frame in 1..=60 {
            assert_eq!(
                doors.step(want1, None, 100.0 + f64::from(frame) * 16.0),
                DoorChanges::default()
            );
        }

        // Remote shuts driver door and opens trunk (boot) in same update -> exact diff!
        let want2 = vdoor::HOOD | vdoor::TRUNK;
        assert_eq!(
            doors.step(want2, None, 2000.0),
            DoorChanges {
                open_mask: vdoor::TRUNK,
                shut_mask: vdoor::FRONT_LEFT,
            }
        );
        assert_eq!(doors.step(want2, None, 2016.0), DoorChanges::default());

        // Periodic readback (1 s later): game slammed trunk shut (`live = HOOD` only) -> re-opens ONLY trunk!
        assert!(doors.needs_readback(want2, 3000.0));
        assert_eq!(
            doors.step(want2, Some(vdoor::HOOD), 3000.0),
            DoorChanges {
                open_mask: vdoor::TRUNK,
                shut_mask: 0,
            }
        );
        // Next check (4000 ms) with matching readback -> ZERO calls!
        assert_eq!(doors.step(want2, Some(want2), 4000.0), DoorChanges::default());

        // Extra bits above door 5 are safely masked off
        assert_eq!(
            doors.step(want2 | vdoor::EXTRA_1 | vdoor::EXTRA_2, None, 4016.0),
            DoorChanges::default()
        );

        // Shut all remaining open doors
        assert_eq!(
            doors.step(0, None, 4100.0),
            DoorChanges {
                open_mask: 0,
                shut_mask: want2,
            }
        );
        assert_eq!(doors.step(0, None, 4116.0), DoorChanges::default());

        // Indefinite hold: even after 10 repeated game resets, DoorApply keeps re-asserting
        // ONLY when readback differs, never giving up and never applying when readback matches!
        assert_eq!(
            doors.step(vdoor::FRONT_LEFT, None, 5000.0),
            DoorChanges {
                open_mask: vdoor::FRONT_LEFT,
                shut_mask: 0,
            }
        );
        let mut t = 6000.0;
        for _ in 0..10 {
            assert!(doors.needs_readback(vdoor::FRONT_LEFT, t));
            assert_eq!(
                doors.step(vdoor::FRONT_LEFT, Some(0), t),
                DoorChanges {
                    open_mask: vdoor::FRONT_LEFT,
                    shut_mask: 0,
                }
            );
            t += STATUS_DOOR_CHECK_MS;
        }
        // Matching readback emits zero calls and resets instant-shut escalation
        assert_eq!(
            doors.step(vdoor::FRONT_LEFT, Some(vdoor::FRONT_LEFT), t),
            DoorChanges::default()
        );
        assert_eq!(doors.instant_shut_mask(), 0);

        // Post-exit reconciliation: target is 0 (shut), copy driver-ped exit reopens FL door.
        // Edge shut -> smooth (instant_shut_mask == 0), 1st readback mismatch -> smooth (tries == 1),
        // 2nd consecutive mismatch -> escalates to instant shut (tries >= 2), then matching readback resets!
        assert_eq!(
            doors.step(0, None, t + 100.0),
            DoorChanges {
                open_mask: 0,
                shut_mask: vdoor::FRONT_LEFT,
            }
        );
        assert_eq!(doors.instant_shut_mask(), 0);
        let t_r1 = t + 100.0 + STATUS_DOOR_CHECK_MS;
        assert!(doors.needs_readback(0, t_r1));
        assert_eq!(
            doors.step(0, Some(vdoor::FRONT_LEFT), t_r1),
            DoorChanges {
                open_mask: 0,
                shut_mask: vdoor::FRONT_LEFT,
            }
        );
        assert_eq!(doors.instant_shut_mask(), 0, "1st retry still uses smooth shut");
        let t_r2 = t_r1 + STATUS_DOOR_CHECK_MS;
        assert_eq!(
            doors.step(0, Some(vdoor::FRONT_LEFT), t_r2),
            DoorChanges {
                open_mask: 0,
                shut_mask: vdoor::FRONT_LEFT,
            }
        );
        assert_eq!(
            doors.instant_shut_mask(),
            vdoor::FRONT_LEFT,
            "2nd consecutive stubborn mismatch escalates to close_instantly = 1"
        );
        let t_r3 = t_r2 + STATUS_DOOR_CHECK_MS;
        assert_eq!(doors.step(0, Some(0), t_r3), DoorChanges::default());
        assert_eq!(doors.instant_shut_mask(), 0, "confirmed shut resets retry count");
    }

    #[test]
    fn reassert_edge_hold_keeps_reapplying_indefinitely_only_on_mismatch() {
        let mut edge = ReassertEdge::default();

        // First sight applies once
        assert_eq!(
            edge.step_hold(true, None, 100.0, STATUS_HOLD_CHECK_MS),
            Some(true)
        );
        // Inside check window: NEVER re-applies every frame
        for dt in [16.0, 50.0, 100.0, 249.0] {
            assert!(!edge.needs_hold_readback(true, 100.0 + dt, STATUS_HOLD_CHECK_MS));
            assert_eq!(
                edge.step_hold(true, Some(false), 100.0 + dt, STATUS_HOLD_CHECK_MS),
                None
            );
        }

        // Streaming not ready (`live = None`) at check window -> no blind spam
        assert!(edge.needs_hold_readback(true, 350.0, STATUS_HOLD_CHECK_MS));
        assert_eq!(
            edge.step_hold(true, None, 350.0, STATUS_HOLD_CHECK_MS),
            None
        );

        // Matching readback -> zero setter calls
        assert_eq!(
            edge.step_hold(true, Some(true), 600.0, STATUS_HOLD_CHECK_MS),
            None
        );

        // Even if game AI/auto-light resets lights 12 times in a row (> STATUS_REASSERT_MAX_TRIES),
        // `step_hold` NEVER gives up and re-applies once per check interval!
        let mut t = 850.0;
        for _ in 0..12 {
            assert!(edge.needs_hold_readback(true, t, STATUS_HOLD_CHECK_MS));
            assert_eq!(
                edge.step_hold(true, Some(false), t, STATUS_HOLD_CHECK_MS),
                Some(true)
            );
            // Immediately next frame: quiet!
            assert_eq!(
                edge.step_hold(true, Some(false), t + 16.0, STATUS_HOLD_CHECK_MS),
                None
            );
            t += STATUS_HOLD_CHECK_MS;
        }

        // Once readback matches again -> completely silent!
        assert_eq!(
            edge.step_hold(true, Some(true), t, STATUS_HOLD_CHECK_MS),
            None
        );
        // Edge to false applies immediately!
        assert_eq!(
            edge.step_hold(false, None, t + 16.0, STATUS_HOLD_CHECK_MS),
            Some(false)
        );
    }

    #[test]
    fn indicator_apply_handles_left_right_hazard_edges_and_auto_cancel_hold() {
        let mut ind = IndicatorApply::default();

        // Fresh copy starts Off -> zero calls on spawn
        assert_eq!(ind.step(IndicatorMode::Off, None, 0.0), None);
        assert_eq!(ind.step(IndicatorMode::Off, None, 16.0), None);

        // Left indicator turns on immediately
        assert_eq!(
            ind.step(IndicatorMode::Left, None, 100.0),
            Some(IndicatorMode::Left)
        );
        // Quiet within hold check interval
        assert_eq!(ind.step(IndicatorMode::Left, Some(IndicatorMode::Off), 200.0), None);
        // Matching readback at check interval -> zero calls
        assert!(ind.needs_readback(IndicatorMode::Left, 350.0));
        assert_eq!(ind.step(IndicatorMode::Left, Some(IndicatorMode::Left), 350.0), None);
        // Game steering auto-cancel turned it off -> re-applies Left!
        assert_eq!(
            ind.step(IndicatorMode::Left, Some(IndicatorMode::Off), 600.0),
            Some(IndicatorMode::Left)
        );

        // Switch directly Left -> Hazard -> Right -> Off (each applies once immediately)
        assert_eq!(
            ind.step(IndicatorMode::Hazard, None, 616.0),
            Some(IndicatorMode::Hazard)
        );
        assert_eq!(ind.step(IndicatorMode::Hazard, None, 632.0), None);
        assert_eq!(
            ind.step(IndicatorMode::Right, None, 650.0),
            Some(IndicatorMode::Right)
        );
        assert_eq!(
            ind.step(IndicatorMode::Off, None, 700.0),
            Some(IndicatorMode::Off)
        );
        assert_eq!(ind.step(IndicatorMode::Off, Some(IndicatorMode::Off), 950.0), None);
    }

    #[test]
    fn vehicle_looks_fit_plan_handles_cop_presets_mod_diffs_and_truncation() {
        use crate::vehicle::{
            MAX_VEHICLE_LOOKS_PARTS, SLOT_LIVERY, SLOT_PAINT_PRIMARY, SLOT_WINDOWS_TINT,
            order_vehicle_looks_parts,
        };

        // 1. Cop car copy spawned with default preset (no lightbar / no livery) vs owner's
        //    agency cop car (preset + lightbar + livery + paint).
        let cop_want = VehicleLooks {
            kit: 0x0010_C090,
            preset: 0x0020_C091,
            parts: vec![
                (SLOT_PAINT_PRIMARY, 0xAAAA_0001),
                (SLOT_LIVERY, 0xAAAA_0002),
                (0xBC96_A7E5, 0xAAAA_0003), // Roof / lightbar
            ],
            parts_complete: true,
            extras_mask: None,
            dirt_level: None,
        };
        let default_copy = VehicleLooks {
            kit: 0x0010_0001,
            preset: 0x0020_0001,
            parts: vec![
                (SLOT_PAINT_PRIMARY, 0x1111_0001), // same slot -> replaced by add, NOT removed
                (0x8CB8_1681, 0x1111_0099),        // extra spoiler not on cop car -> removed
            ],
            parts_complete: true,
            extras_mask: None,
            dirt_level: None,
        };
        let plan = plan_vehicle_looks_fit(&cop_want, &default_copy, false);
        assert_eq!(plan.preset, Some(0x0020_C091));
        assert_eq!(plan.add, vec![0xAAAA_0001, 0xAAAA_0002, 0xAAAA_0003]);
        assert_eq!(plan.remove, vec![0x1111_0099]);
        assert!(!plan.is_done());

        // 2. Once copy matches all parts and preset -> plan is completely done (zero writes!).
        let converged = plan_vehicle_looks_fit(&cop_want, &cop_want, false);
        assert!(converged.is_done());
        assert_eq!(converged.preset, None);

        // 3. Truncated looks (`parts_complete == false`) or `keep_extra == true` NEVER removes
        //    extra parts on the copy, only adds missing ones.
        let mut partial = cop_want.clone();
        partial.parts_complete = false;
        let partial_plan = plan_vehicle_looks_fit(&partial, &default_copy, false);
        assert!(partial_plan.remove.is_empty());
        assert_eq!(partial_plan.add, vec![0xAAAA_0001, 0xAAAA_0002, 0xAAAA_0003]);

        let keep_plan = plan_vehicle_looks_fit(&cop_want, &default_copy, true);
        assert!(keep_plan.remove.is_empty());

        // 4. Priority ordering puts paint & livery first even when > MAX_VEHICLE_LOOKS_PARTS.
        let mut raw: Vec<(u32, u32)> = (1..=(MAX_VEHICLE_LOOKS_PARTS as u32 + 4))
            .map(|i| (0x1000 + i, 0x2000 + i))
            .collect();
        raw.push((SLOT_LIVERY, 0x9999_0002));
        raw.push((SLOT_PAINT_PRIMARY, 0x9999_0001));
        raw.push((SLOT_WINDOWS_TINT, 0)); // zero item stripped
        raw.push((SLOT_LIVERY, 0x9999_0002)); // duplicate item stripped
        let (ordered, complete) = order_vehicle_looks_parts(raw);
        assert!(!complete);
        assert_eq!(ordered.len(), MAX_VEHICLE_LOOKS_PARTS);
        assert_eq!(ordered[0], (SLOT_PAINT_PRIMARY, 0x9999_0001));
        assert_eq!(ordered[1], (SLOT_LIVERY, 0x9999_0002));
    }
}
