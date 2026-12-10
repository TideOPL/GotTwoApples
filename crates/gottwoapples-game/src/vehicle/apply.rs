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
use crate::vehicle::read::{fetch_ci_float, read_ci_key_def, read_vehicle_looks, siren_state_of};
use crate::vehicle::{
    AircraftControls, CI_FORCED, CI_KEY_BRAKE, CI_KEY_HANDBRAKE, CI_KEY_PITCH, CI_KEY_ROLL,
    CI_KEY_STEERING, CI_KEY_THROTTLE, CI_KEY_YAW, CiValue, DriverInputs, MAX_SIREN_STATE,
    OFF_VEH_LIGHT_STATE, ROAD_CI_KEYS, RVA_GET_VEH_DOOR_LOCK_COMP, RVA_GET_VEH_MOD_COMP,
    RVA_SET_ENTITY_ANGULAR_VELOCITY_H, RVA_VEH_ADD_MOD_ITEM_NATIVE, RVA_VEH_APPLY_PRESET_NATIVE,
    RVA_VEH_CI_STORE, RVA_VEH_KEEP_ENGINE_ON_ABANDONED_H, RVA_VEH_PLAY_HORN_FOR_DURATION_H,
    RVA_VEH_REMOVE_MOD_ITEM_NATIVE, RVA_VEH_SET_BODY_HEALTH_H, RVA_VEH_SET_CI_ENABLED_H,
    RVA_VEH_SET_CI_FLOAT_H, RVA_VEH_SET_EMERGENCY_SIREN_STATE_H, RVA_VEH_SET_ENGINE_HEALTH_H,
    RVA_VEH_SET_ENGINE_ON_H, RVA_VEH_SET_HEADLIGHTS_NATIVE, RVA_VEH_SET_HIGHBEAMS_NATIVE,
    RVA_VEH_SET_PETROL_TANK_HEALTH_H, RVA_VEH_SET_SIREN_H, RVA_VEH_SET_SIREN_NO_DRIVER_H,
    RVA_VEH_SET_STEER_BIAS_H, RVA_VEH_STEER_COMP, RVA_VEH_STOP_HORN_H, RemoteVehicleTarget,
    VehicleClass, VehicleControls, VehicleLooks, ci_key64, classify, ecs_comp, read_entity_id,
    resolve_rva, vflag,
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

/// Horn action for this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HornAction {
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
}

/// Per-copy discrete status cache.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CarStatusApplied {
    pub engine: Edge,
    pub lights: Edge,
    pub high_beams: Edge,
    pub siren: Edge,
    pub siren_state: SirenApply,
    pub horn: HornRelay,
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

    // 3. Discrete vehicle status (engine, lights, high beams, siren, horn, damage).
    if let Some(h) = handle {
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
        );
    }

    Some(ApplyVehicleReport {
        live_class,
        used_driver_inputs: use_driver_inputs,
        used_aircraft_controls: use_aircraft_controls,
        ci_enable_triggered,
        motion,
    })
}

/// Applies discrete switches (engine, headlights, high beams, siren, siren state
/// `0..=5`, horn, part damage) to a copy vehicle when they change.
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
) {
    if base == 0 || !handle.is_valid() {
        return;
    }

    // Emergency siren state (0..=5) with retry until lightbar part streams in.
    if let Some(want_state) = applied.siren_state.due(target.siren_state, target.now_ms) {
        let fn_siren_state = resolve_rva(
            rvas,
            "veh_set_emergency_siren_state_h",
            RVA_VEH_SET_EMERGENCY_SIREN_STATE_H,
        );
        if fn_siren_state != 0 {
            let f: extern "system" fn(*const ScriptHandle, u32, u32, u32) =
                unsafe { core::mem::transmute((base + fn_siren_state) as usize) };
            f(&handle, u32::from(want_state), 0, 0);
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

    let call_u8 = |rva: u64, on: bool| {
        if rva != 0 {
            let f: extern "system" fn(*const ScriptHandle, u8) =
                unsafe { core::mem::transmute((base + rva) as usize) };
            f(&handle, u8::from(on));
        }
    };

    if let Some(on) = applied.engine.step((target.flags & vflag::ENGINE_ON) != 0) {
        let fn_eng = resolve_rva(rvas, "veh_set_engine_on_h", RVA_VEH_SET_ENGINE_ON_H);
        if fn_eng != 0 {
            let f: extern "system" fn(*const ScriptHandle, u8, u8, u8) =
                unsafe { core::mem::transmute((base + fn_eng) as usize) };
            f(&handle, u8::from(on), 1, 1);
        }
    }

    if let Some(on) = applied.lights.step((target.flags & vflag::LIGHTS) != 0) {
        call_u8(
            resolve_rva(rvas, "veh_set_headlights_native", RVA_VEH_SET_HEADLIGHTS_NATIVE),
            on,
        );
    }

    if let Some(on) = applied
        .high_beams
        .step((target.flags & vflag::HIGH_BEAMS) != 0)
    {
        call_u8(
            resolve_rva(rvas, "veh_set_highbeams_native", RVA_VEH_SET_HIGHBEAMS_NATIVE),
            on,
        );
    }

    if let Some(on) = applied.siren.step((target.flags & vflag::SIREN) != 0) {
        call_u8(resolve_rva(rvas, "veh_set_siren_h", RVA_VEH_SET_SIREN_H), on);
    }

    match applied
        .horn
        .step((target.flags & vflag::HORN) != 0, target.now_ms)
    {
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
            }
        }
        HornAction::Stop => {
            let fn_stop = resolve_rva(rvas, "veh_stop_horn_h", RVA_VEH_STOP_HORN_H);
            if fn_stop != 0 {
                let f: extern "system" fn(*const ScriptHandle) =
                    unsafe { core::mem::transmute((base + fn_stop) as usize) };
                f(&handle);
            }
        }
        HornAction::None => {}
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
    if base == 0 || !classify(veh, veh_slab, rvas).is_road_or_bike() {
        return false;
    }
    let fn_mod_comp = resolve_rva(rvas, "get_veh_mod_comp", RVA_GET_VEH_MOD_COMP);
    let fn_add = resolve_rva(rvas, "veh_add_mod_item_native", RVA_VEH_ADD_MOD_ITEM_NATIVE);
    if fn_mod_comp == 0 || fn_add == 0 {
        return false;
    }
    if ecs_comp(gt, base, rvas, fn_mod_comp, veh_slab, veh).is_none() {
        return false;
    }
    let Some(h) = get_script_handle(gt, base, rvas, veh) else {
        return false;
    };
    let Some(mut have) = read_vehicle_looks(gt, base, rvas, veh_slab, veh) else {
        return false;
    };

    let diff_needed = |cur: &VehicleLooks| -> (Vec<u32>, Vec<u32>) {
        let mut add = Vec::new();
        for &(_, item) in &want.parts {
            if item != 0 && !cur.parts.iter().any(|&(_, i)| i == item) && !add.contains(&item) {
                add.push(item);
            }
        }
        let mut remove = Vec::new();
        if !keep_extra {
            for &(slot, item) in &cur.parts {
                let wanted = want
                    .parts
                    .iter()
                    .any(|&(s, i)| i == item || (slot != 0 && s == slot));
                if item != 0 && !wanted && !remove.contains(&item) {
                    remove.push(item);
                }
            }
        }
        (add, remove)
    };

    let (mut add, mut remove) = diff_needed(&have);
    if add.is_empty() && remove.is_empty() {
        return true;
    }

    if want.preset != 0 && want.preset != have.preset {
        let fn_preset = resolve_rva(
            rvas,
            "veh_apply_preset_native",
            RVA_VEH_APPLY_PRESET_NATIVE,
        );
        if fn_preset != 0 {
            let apply_preset: extern "system" fn(*const ScriptHandle, u32) =
                unsafe { core::mem::transmute((base + fn_preset) as usize) };
            apply_preset(&h, want.preset);
            if let Some(updated) = read_vehicle_looks(gt, base, rvas, veh_slab, veh) {
                have = updated;
                (add, remove) = diff_needed(&have);
            }
        }
    }

    let add_mod: extern "system" fn(*const ScriptHandle, u32) -> u8 =
        unsafe { core::mem::transmute((base + fn_add) as usize) };
    for &item in &add {
        let _ = add_mod(&h, item);
    }

    let fn_rem = resolve_rva(
        rvas,
        "veh_remove_mod_item_native",
        RVA_VEH_REMOVE_MOD_ITEM_NATIVE,
    );
    if fn_rem != 0 {
        let rem_mod: extern "system" fn(*const ScriptHandle, u32) -> u8 =
            unsafe { core::mem::transmute((base + fn_rem) as usize) };
        for &item in &remove {
            let _ = rem_mod(&h, item);
        }
    }

    add.is_empty() && remove.is_empty()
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
    }
}
