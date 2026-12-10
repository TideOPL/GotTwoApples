//! Game-thread vehicle state readers (`read_vehicle`), seat occupancy reader,
//! class-gated control-input readers, looks/damage readers, and 1:1 mapping to
//! the wire `VehicleState` schema (`crates/gottwoapples-mp-proto/src/vehicle.rs`).
//!
//! Uses zero-syscall Tier 1 [`PoolSlab`] / Tier 2 [`veh_read`] memory access
//! (`docs/research/mp2/s5-perf.md`) and strictly gates road `carinput` reads
//! and mod-kit reads on [`VehicleClass::is_road_or_bike`]
//! (`docs/research/mp2/s4-aircraft-anim-ai.md` Part A Rank 2 & Rank 5).

use crate::entity::{
    EntityTransform, GameThread, ScriptHandle, Vec4A, get_script_handle, read_matrix_in_slab,
    read_matrix_veh, read_velocity_with_handle,
};
use crate::mem::{PoolSlab, USER_MIN_ADDR, veh_read};
use crate::rva::RvaTable;
use crate::vehicle::math::{normalize_quat, quat_from_basis};
use crate::vehicle::{
    AIRCRAFT_CI_KEYS, AircraftControls, CI_KEY_BRAKE, CI_KEY_HANDBRAKE, CI_KEY_PITCH, CI_KEY_ROLL,
    CI_KEY_STEERING, CI_KEY_THROTTLE, CI_KEY_YAW, CiValue, DriverInputs, LIGHT_HASH_HEADLIGHTS,
    LIGHT_HASH_HIGH_BEAMS, LandingGearState, MAX_ANG_SPEED, MAX_SIREN_STATE, MAX_SPEED,
    OFF_CI_VALUES_COUNT, OFF_CI_VALUES_PTR, OFF_VEH_DOOR_LOCK_FLAGS61, OFF_VEH_DOOR_LOCK_FLAGS63,
    OFF_VEH_ENGINE_RUNNING, OFF_VEH_LIGHT_STATE, OFF_VEH_LIGHTS_ENTRY_COUNT, OFF_VEH_LIGHTS_LOCK,
    OFF_VEH_LIGHTS_MASK, OFF_VEH_MOD_COMP_ARR, OFF_VEH_MOD_COMP_COUNT, OFF_VEH_MOD_COMP_KIT,
    OFF_VEH_MOD_COMP_PRESET, OFF_VEH_MOD_DEF_SLOT, OFF_VEH_MOD_ITEM_DEF, OFF_VEH_MOD_ITEM_HASH,
    RVA_GET_ENTITY_ROTATION_VELOCITY_H, RVA_GET_VEH_DOOR_LOCK_COMP, RVA_GET_VEH_FUEL_COMP,
    RVA_GET_VEH_MOD_COMP, RVA_GET_VEH_SEAT_MGR, RVA_PED_IS_PRESSING_HORN, RVA_VEH_CI_DEF_OF,
    RVA_VEH_CI_FETCH, RVA_VEH_GET_BODY_HEALTH_H, RVA_VEH_GET_BRAKE_FROM_COMP,
    RVA_VEH_GET_DOOR_ANGLE_RATIO_H, RVA_VEH_GET_ENGINE_HEALTH_H, RVA_VEH_GET_HANDBRAKE_FROM_COMP,
    RVA_VEH_GET_LIGHTS_STATE_COMP, RVA_VEH_GET_LIGHTS_STATE_H, RVA_VEH_GET_PETROL_TANK_HEALTH_H,
    RVA_VEH_GET_STEERING_FROM_COMP, RVA_VEH_GET_THROTTLE_FROM_COMP, RVA_VEH_PARKED_COMP,
    RVA_VEH_STEER_COMP, RemoteVehicleTarget, SeatOccupancy, VEH_ENGINE_RUNNING_BIT, VEH_SIREN_BITS,
    VehicleClass, VehicleControls, VehicleLightsRaw, VehicleLooks, VehicleSnapshot,
    WireVehicleState, ci_key64, classify, ecs_comp, read_entity_id, read_model_hash64, resolve_rva,
    vdoor, vflag,
};

/// Options controlling optional fields sampled by [`read_vehicle`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadVehicleOptions {
    /// Optional pre-resolved [`ScriptHandle`] for this vehicle (avoids a
    /// `GetScriptHandleForEntity` registry call when cached per copy).
    pub cached_handle: Option<ScriptHandle>,
    /// Local driver `CPed*` when sampling the local player's vehicle, used to
    /// read `PED::IS_PED_PRESSING_HORN` (`0x04BE7370`).
    pub horn_ped: Option<u64>,
    /// Whether to sample `carinput` driver controls (`steering`, `throttle`,
    /// `brake`, `handbrake`) when `class.is_road_or_bike()`.
    pub read_driver_inputs: bool,
    /// Opt-in gate for aircraft flight-control CI keys (`yaw`, `pitch`, `roll`,
    /// `throttle` from `docs/research/carinput/NOTES.md` §2).
    ///
    /// **Defaults to `false`** per S4 Part A Rank 2 until [`probe_aircraft_ci_defs`]
    /// confirms their `KeyDef`s in-game; when `false`, aircraft snapshots carry
    /// [`VehicleControls::None`].
    pub aircraft_controls_verified: bool,
    /// Whether to also read kit/preset/mod parts (`VehicleLooks`) for road
    /// vehicles (never read on aircraft/boats/other).
    pub read_looks: bool,
    /// Whether to sample per-part damage health (`engine`, `body`, `petrol`).
    pub read_damage: bool,
    /// Optional fallback open-door bitmask (`vdoor::STANDARD_MASK`) used when live door-angle
    /// reading (`veh_get_door_angle_ratio_h`) is not populated in `rvas.json` (e.g. recorded
    /// trainer door commands).
    pub doors_open_override: Option<u8>,
    /// Optional `(left, right)` indicator override when no live indicator reader RVA is available.
    pub indicators_override: Option<(bool, bool)>,
}

impl ReadVehicleOptions {
    /// Standard options for reading the local player's driven vehicle at 30 Hz.
    pub fn local_driver(driver_ped: u64, cached_handle: Option<ScriptHandle>) -> Self {
        Self {
            cached_handle,
            horn_ped: Some(driver_ped),
            read_driver_inputs: true,
            aircraft_controls_verified: false,
            read_looks: false,
            read_damage: true,
            doors_open_override: None,
            indicators_override: None,
        }
    }
}

/// Decodes `(headlights_on, high_beams_on)` from the authoritative `VEHICLE::_GET_LIGHTS_STATE`
/// live channel bits (`low_beam` = `0xC6A2C4F2`, `high_beam` = `0xE3A0BAC9`, verified against
/// the game's own dashboard reader `0x04EC3DED`), falling back to the headlight switch mode byte
/// (`CVehicleLightsComponent + 0x60 & 0x07`, backing `VEHICLE::_GET_HEADLIGHT_STATE`) ONLY when
/// neither `_GET_LIGHTS_STATE` channel could be queried.
///
/// Verified `comp + 0x60 & 0x07` switch modes (`headlight_set` `0x04EC4230`, player toggle `0x05D96801`):
/// - `0` = AUTO (daytime off / night & tunnel on — actual on/off comes from `_GET_LIGHTS_STATE`).
/// - `1` = OFF (explicitly off, NOT low beams!).
/// - `2` = ON (used for BOTH low beams and high beams; high beams are controlled separately via
///   `0xE3A0BAC9` / `SET_VEHICLE_FULLBEAM`).
/// - `3` = parking / special (`0x82C20DEF`, headlights off).
#[inline]
pub const fn decode_headlights(
    low_beam: Option<bool>,
    high_beam: Option<bool>,
    headlight_mode: Option<u8>,
) -> (Option<bool>, Option<bool>) {
    if low_beam.is_some() || high_beam.is_some() {
        let hb = match high_beam {
            Some(v) => v,
            None => false,
        };
        let hl = match low_beam {
            Some(v) => v || hb,
            None => hb,
        };
        return (Some(hl), Some(hb));
    }
    match headlight_mode {
        Some(raw) => match raw & 0x07 {
            2 => (Some(true), Some(false)),
            _ => (Some(false), Some(false)),
        },
        None => (None, None),
    }
}

/// Queries a single live vehicle light channel (`LIGHT_HASH_HEADLIGHTS` = `0xC6A2C4F2`,
/// `LIGHT_HASH_HIGH_BEAMS` = `0xE3A0BAC9`) via `VEHICLE::_GET_LIGHTS_STATE`
/// (`0x04AB14C0(&ScriptHandle, u32) -> u8`), falling back to the lock-free component helper
/// `0x0006BD00(CVehicleLightsComp*, u32) -> u8` when no `ScriptHandle` is available.
pub fn read_lights_state_channel(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: Option<ScriptHandle>,
    lights_comp: Option<u64>,
    light_hash: u32,
) -> Option<bool> {
    if base == 0 {
        return None;
    }
    let fn_get_h = resolve_rva(rvas, "veh_get_lights_state_h", RVA_VEH_GET_LIGHTS_STATE_H);
    if fn_get_h != 0
        && let Some(h) = handle.filter(|h| h.is_valid())
    {
        // SAFETY: verified `VEHICLE::_GET_LIGHTS_STATE` impl `0x04AB14C0(*const ScriptHandle, u32) -> u8`
        // (handler `0x04A83F70`), lock-free and game-thread safe.
        let f: extern "system" fn(*const ScriptHandle, u32) -> u8 =
            unsafe { core::mem::transmute((base + fn_get_h) as usize) };
        return Some(f(&h, light_hash) != 0);
    }
    let fn_get_comp = resolve_rva(
        rvas,
        "veh_get_lights_state_comp",
        RVA_VEH_GET_LIGHTS_STATE_COMP,
    );
    if fn_get_comp != 0
        && let Some(comp) = lights_comp.filter(|&c| (c as usize) >= USER_MIN_ADDR)
    {
        // SAFETY: verified `0x0006BD00(CVehicleLightsComp*, u32) -> u8`, tail-called by `0x04AB14C0`.
        let f: extern "system" fn(u64, u32) -> u8 =
            unsafe { core::mem::transmute((base + fn_get_comp) as usize) };
        return Some(f(comp, light_hash) != 0);
    }
    None
}

/// Reads live headlight/high-beam channel states (`VEHICLE::_GET_LIGHTS_STATE`) plus raw
/// `CVehicleLightsComponent` (`get_veh_door_lock_comp` `0x04E9DBE0`) diagnostic fields
/// (`+0x20` active mask, `+0x28` lock mask, `+0x60` mode/siren byte, `+0x61`/`+0x63` flags,
/// `+0x6C` streamed light-entry count).
pub fn read_vehicle_lights_raw(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    handle: Option<ScriptHandle>,
    lights_comp_hint: Option<u64>,
) -> VehicleLightsRaw {
    let comp = lights_comp_hint
        .filter(|&c| (c as usize) >= USER_MIN_ADDR)
        .or_else(|| {
            ecs_comp(
                gt,
                base,
                rvas,
                resolve_rva(rvas, "get_veh_door_lock_comp", RVA_GET_VEH_DOOR_LOCK_COMP),
                veh_slab,
                veh,
            )
        });
    let low_beam = read_lights_state_channel(gt, base, rvas, handle, comp, LIGHT_HASH_HEADLIGHTS);
    let high_beam = read_lights_state_channel(gt, base, rvas, handle, comp, LIGHT_HASH_HIGH_BEAMS);
    let state_byte = comp.and_then(|c| veh_read::<u8>((c + OFF_VEH_LIGHT_STATE) as usize));
    let active_mask = comp.and_then(|c| veh_read::<u64>((c + OFF_VEH_LIGHTS_MASK) as usize));
    let lock_mask = comp.and_then(|c| veh_read::<u64>((c + OFF_VEH_LIGHTS_LOCK) as usize));
    let flags61 = comp.and_then(|c| veh_read::<u8>((c + OFF_VEH_DOOR_LOCK_FLAGS61) as usize));
    let flags63 = comp.and_then(|c| veh_read::<u8>((c + OFF_VEH_DOOR_LOCK_FLAGS63) as usize));
    let entry_count = comp.and_then(|c| veh_read::<u32>((c + OFF_VEH_LIGHTS_ENTRY_COUNT) as usize));
    VehicleLightsRaw {
        state_byte,
        low_beam,
        high_beam,
        active_mask,
        lock_mask,
        flags61,
        flags63,
        entry_count,
    }
}

/// Minimum door open ratio (`0.0..=1.0`) reported by `GET_VEHICLE_DOOR_ANGLE_RATIO`
/// considered "open" for the wire `doors_open` bitmask.
pub const DOOR_OPEN_ANGLE_THRESHOLD: f32 = 0.05;

/// Reads a vehicle's open-door bitmask (`0..=5`: FL, FR, RL, RR, Hood, Trunk) via
/// `veh_get_door_angle_ratio_h` when populated in `rvas.json`.
///
/// Returns `None` when the RVA is `0` (not yet extracted in `config/rvas.json`) or the handle
/// is invalid.
pub fn read_vehicle_doors_with_handle(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: ScriptHandle,
) -> Option<u8> {
    let fn_ratio = resolve_rva(
        rvas,
        "veh_get_door_angle_ratio_h",
        RVA_VEH_GET_DOOR_ANGLE_RATIO_H,
    );
    if base == 0 || fn_ratio == 0 || !handle.is_valid() {
        return None;
    }
    // SAFETY: `VEHICLE::GET_VEHICLE_DOOR_ANGLE_RATIO(*const ScriptHandle, i32 door_idx) -> f32`,
    // defaulted to RVA `0` until extracted and verified in `rvas.json`.
    let f: extern "system" fn(*const ScriptHandle, i32) -> f32 =
        unsafe { core::mem::transmute((base + fn_ratio) as usize) };
    let mut mask = 0u8;
    for door in 0..6u8 {
        let ratio = f(&handle, i32::from(door));
        if ratio.is_finite() && ratio > DOOR_OPEN_ANGLE_THRESHOLD {
            mask |= vdoor::bit(door);
        }
    }
    Some(mask)
}

/// Decodes the emergency siren state (`0..=5`) from door-lock component byte
/// `+0x60` bits `3..=5`. Values `6` and `7` (never written by the game) return `0`.
#[inline]
pub const fn siren_state_of(door_lock_byte: u8) -> u8 {
    let s = (door_lock_byte & VEH_SIREN_BITS) >> 3;
    if s > MAX_SIREN_STATE { 0 } else { s }
}

/// Diagnostic probe result for one control-input key (`veh_ci_def_of`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CiKeyDefInfo {
    pub name: &'static str,
    pub hash: u32,
    pub ty: u32,
    pub default_val: f32,
    pub min: f32,
    pub max: f32,
    pub mode: u32,
    pub def_flags: u32,
    pub enabled: Option<u8>,
    pub value_flags: Option<u8>,
}

/// Reads a single key definition (`veh_ci_def_of` `0x04EC2F60`) and its live
/// `enabled`/`flags` bytes from a vehicle's control-input component `comp`.
pub fn read_ci_key_def(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    comp: u64,
    name: &'static str,
    hash: u32,
) -> Option<CiKeyDefInfo> {
    let fn_def = resolve_rva(rvas, "veh_ci_def_of", RVA_VEH_CI_DEF_OF);
    if base == 0 || fn_def == 0 || (comp as usize) < USER_MIN_ADDR {
        return None;
    }
    // SAFETY: verified `veh_ci_def_of(Comp*, u64 key64) -> KeyDef*` or null (NOTES §2).
    let f: extern "system" fn(u64, u64) -> u64 =
        unsafe { core::mem::transmute((base + fn_def) as usize) };
    let d = f(comp, ci_key64(hash)) as usize;
    if d < USER_MIN_ADDR {
        return None;
    }
    let ty = veh_read::<u32>(d)?;
    let default_val = veh_read::<f32>(d + 0x04)?;
    let min = veh_read::<f32>(d + 0x08)?;
    let max = veh_read::<f32>(d + 0x0C)?;
    let mode = veh_read::<u32>(d + 0x10)?;
    let def_flags = veh_read::<u32>(d + 0x14)?;

    let mut enabled = None;
    let mut value_flags = None;
    let count = veh_read::<u32>((comp + OFF_CI_VALUES_COUNT) as usize)
        .unwrap_or(0)
        .min(64);
    let entries = veh_read::<u64>((comp + OFF_CI_VALUES_PTR) as usize).unwrap_or(0) as usize;
    if entries >= USER_MIN_ADDR {
        for k in 0..usize::from(count as u16) {
            let e = entries + 16 * k;
            if veh_read::<u32>(e + 4) == Some(hash) {
                enabled = veh_read::<u8>(e + 8 + 5);
                value_flags = veh_read::<u8>(e + 8 + 6);
                break;
            }
        }
    }
    Some(CiKeyDefInfo {
        name,
        hash,
        ty,
        default_val,
        min,
        max,
        mode,
        def_flags,
        enabled,
        value_flags,
    })
}

/// Probes the five candidate aircraft CI keys (`yaw`, `pitch`, `roll`, `strafe`,
/// `throttle` from `docs/research/carinput/NOTES.md` §2) on a live aircraft so
/// their `KeyDef` types, ranges, and enabled flags can be verified in-game
/// before turning on [`ReadVehicleOptions::aircraft_controls_verified`].
pub fn probe_aircraft_ci_defs(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
) -> Vec<CiKeyDefInfo> {
    let mut out = Vec::new();
    let Some(comp) = ecs_comp(
        gt,
        base,
        rvas,
        resolve_rva(rvas, "veh_steer_comp", RVA_VEH_STEER_COMP),
        veh_slab,
        veh,
    ) else {
        return out;
    };
    for &(name, hash) in &AIRCRAFT_CI_KEYS {
        if let Some(info) = read_ci_key_def(gt, base, rvas, comp, name, hash) {
            out.push(info);
        }
    }
    out
}

/// Fetches a single float key from a control-input component via `veh_ci_fetch`
/// (`0x04EC2DA0`). Returns `None` if unavailable or non-float/non-finite.
pub fn fetch_ci_float(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    comp: u64,
    hash: u32,
) -> Option<f32> {
    let fn_fetch = resolve_rva(rvas, "veh_ci_fetch", RVA_VEH_CI_FETCH);
    if base == 0 || fn_fetch == 0 || (comp as usize) < USER_MIN_ADDR {
        return None;
    }
    // SAFETY: verified `veh_ci_fetch(Comp*, CiValue* out8, u64 key64) -> CiValue*`
    // (`docs/research/carinput/NOTES.md` §7).
    let f: extern "system" fn(u64, *mut CiValue, u64) -> u64 =
        unsafe { core::mem::transmute((base + fn_fetch) as usize) };
    let mut out = CiValue::float(0.0);
    let ptr = f(comp, &mut out, ci_key64(hash));
    let (v, ty) = if ptr == (&raw const out) as u64 {
        (out.v, out.ty & 0xFF)
    } else if (ptr as usize) >= USER_MIN_ADDR {
        (
            veh_read::<f32>(ptr as usize)?,
            u32::from(veh_read::<u8>((ptr + 4) as usize)?),
        )
    } else {
        return None;
    };
    (ty == 0 && v.is_finite()).then_some(v)
}

/// Reads road/bike driver inputs (`steering`, `throttle`, `brake`, `handbrake`)
/// from a validated control-input component `comp`.
///
/// Caller MUST gate this on [`VehicleClass::is_road_or_bike`] (S4 Rank 2).
pub fn read_driver_inputs_from_comp(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    comp: u64,
) -> Option<DriverInputs> {
    if base == 0 || (comp as usize) < USER_MIN_ADDR {
        return None;
    }
    let fn_steer = resolve_rva(
        rvas,
        "veh_get_steering_from_comp",
        RVA_VEH_GET_STEERING_FROM_COMP,
    );
    let fn_thr = resolve_rva(
        rvas,
        "veh_get_throttle_from_comp",
        RVA_VEH_GET_THROTTLE_FROM_COMP,
    );
    let fn_brk = resolve_rva(rvas, "veh_get_brake_from_comp", RVA_VEH_GET_BRAKE_FROM_COMP);
    let fn_hb = resolve_rva(
        rvas,
        "veh_get_handbrake_from_comp",
        RVA_VEH_GET_HANDBRAKE_FROM_COMP,
    );

    let steer = if fn_steer != 0 {
        // SAFETY: verified `veh_get_steering_from_comp(Comp*) -> f32` (NOTES §7).
        let f: extern "system" fn(u64) -> f32 =
            unsafe { core::mem::transmute((base + fn_steer) as usize) };
        let v = f(comp);
        v.is_finite().then_some(v)
    } else {
        fetch_ci_float(gt, base, rvas, comp, CI_KEY_STEERING)
    }?;

    let throttle = if fn_thr != 0 {
        // SAFETY: verified `veh_get_throttle_from_comp(Comp*) -> f32` (NOTES §7).
        let f: extern "system" fn(u64) -> f32 =
            unsafe { core::mem::transmute((base + fn_thr) as usize) };
        let v = f(comp);
        v.is_finite().then_some(v)
    } else {
        fetch_ci_float(gt, base, rvas, comp, CI_KEY_THROTTLE)
    }?;

    let brake = if fn_brk != 0 {
        // SAFETY: verified `veh_get_brake_from_comp(Comp*) -> f32` (NOTES §7).
        let f: extern "system" fn(u64) -> f32 =
            unsafe { core::mem::transmute((base + fn_brk) as usize) };
        let v = f(comp);
        v.is_finite().then_some(v)
    } else {
        fetch_ci_float(gt, base, rvas, comp, CI_KEY_BRAKE)
    }?;

    let handbrake = if fn_hb != 0 {
        // SAFETY: verified `veh_get_handbrake_from_comp(Comp*) -> bool` (NOTES §7).
        let f: extern "system" fn(u64) -> u8 =
            unsafe { core::mem::transmute((base + fn_hb) as usize) };
        (f(comp) & 1) != 0
    } else {
        fetch_ci_float(gt, base, rvas, comp, CI_KEY_HANDBRAKE).is_some_and(|v| v > 0.5)
    };

    Some(DriverInputs {
        steer: steer.clamp(-1.0, 1.0),
        throttle: throttle.clamp(-1.0, 1.0),
        brake: brake.clamp(0.0, 1.0),
        handbrake,
    })
}

/// Reads aircraft flight controls (`pitch`, `roll`, `yaw`, `throttle`) from a
/// control-input component `comp` via `veh_ci_fetch`, verifying each key has a
/// live float `KeyDef` first.
///
/// Only called when `class.is_aircraft() && opts.aircraft_controls_verified`.
pub fn read_aircraft_controls_from_comp(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    comp: u64,
) -> Option<AircraftControls> {
    if base == 0 || (comp as usize) < USER_MIN_ADDR {
        return None;
    }
    // Require verified float KeyDefs on the component before reading values.
    let pitch_def = read_ci_key_def(gt, base, rvas, comp, "pitch", CI_KEY_PITCH)?;
    let roll_def = read_ci_key_def(gt, base, rvas, comp, "roll", CI_KEY_ROLL)?;
    let yaw_def = read_ci_key_def(gt, base, rvas, comp, "yaw", CI_KEY_YAW)?;
    let thr_def = read_ci_key_def(gt, base, rvas, comp, "throttle", CI_KEY_THROTTLE)?;
    if pitch_def.ty != 0 || roll_def.ty != 0 || yaw_def.ty != 0 || thr_def.ty != 0 {
        return None;
    }

    let pitch = fetch_ci_float(gt, base, rvas, comp, CI_KEY_PITCH)?;
    let roll = fetch_ci_float(gt, base, rvas, comp, CI_KEY_ROLL)?;
    let yaw = fetch_ci_float(gt, base, rvas, comp, CI_KEY_YAW)?;
    let throttle = fetch_ci_float(gt, base, rvas, comp, CI_KEY_THROTTLE)?;

    Some(AircraftControls {
        pitch: pitch.clamp(-1.0, 1.0),
        roll: roll.clamp(-1.0, 1.0),
        yaw: yaw.clamp(-1.0, 1.0),
        throttle: throttle.clamp(-1.0, 1.0),
        landing_gear: LandingGearState::Deployed,
    })
}

/// Reads an entity's engine angular velocity `[wx, wy, wz]` (rad/s) via
/// `get_entity_rotation_velocity_h` (`ENTITY::GET_ENTITY_ROTATION_VELOCITY`,
/// handler `0x03C0A740`, hash `0x9749C5EA51F1FB46`).
///
/// Returns `None` when the impl RVA is not yet populated in `rvas.json` (`0`);
/// NEVER falls back to finite-difference differentiation.
pub fn read_angular_velocity_with_handle(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: ScriptHandle,
) -> Option<[f32; 3]> {
    let fn_rot_vel = resolve_rva(
        rvas,
        "get_entity_rotation_velocity_h",
        RVA_GET_ENTITY_ROTATION_VELOCITY_H,
    );
    if base == 0 || fn_rot_vel == 0 || !handle.is_valid() {
        return None;
    }
    let mut out = Vec4A([0.0; 4]);
    // SAFETY: `ENTITY::GET_ENTITY_ROTATION_VELOCITY(*mut Vec4A, *const ScriptHandle)`
    // invoked strictly on the main simulation thread (`_gt: &GameThread`).
    // Unverified impl RVA — gated to `0` by default until extracted from handler `0x03C0A740`.
    let f: extern "system" fn(*mut Vec4A, *const ScriptHandle) =
        unsafe { core::mem::transmute((base + fn_rot_vel) as usize) };
    f(&mut out, &handle);
    if out.0[0].is_finite() && out.0[1].is_finite() && out.0[2].is_finite() {
        Some([
            out.0[0].clamp(-MAX_ANG_SPEED, MAX_ANG_SPEED),
            out.0[1].clamp(-MAX_ANG_SPEED, MAX_ANG_SPEED),
            out.0[2].clamp(-MAX_ANG_SPEED, MAX_ANG_SPEED),
        ])
    } else {
        None
    }
}

/// Reads a vehicle's engine, body, and petrol tank health (`0.0..=1.0`).
pub fn read_car_parts_with_handle(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    handle: ScriptHandle,
) -> Option<[f32; 3]> {
    if base == 0 || !handle.is_valid() {
        return None;
    }
    let fn_eng = resolve_rva(rvas, "veh_get_engine_health_h", RVA_VEH_GET_ENGINE_HEALTH_H);
    let fn_body = resolve_rva(rvas, "veh_get_body_health_h", RVA_VEH_GET_BODY_HEALTH_H);
    let fn_petrol = resolve_rva(
        rvas,
        "veh_get_petrol_tank_health_h",
        RVA_VEH_GET_PETROL_TANK_HEALTH_H,
    );
    if fn_eng == 0 || fn_body == 0 || fn_petrol == 0 {
        return None;
    }
    let get = |rva: u64| -> f32 {
        // SAFETY: verified `(*const ScriptHandle) -> f32` part health getters (`src/hook.rs:3531`).
        let f: extern "system" fn(*const ScriptHandle) -> f32 =
            unsafe { core::mem::transmute((base + rva) as usize) };
        f(&handle)
    };
    let d = [get(fn_eng), get(fn_body), get(fn_petrol)];
    d.iter()
        .all(|v| v.is_finite())
        .then(|| d.map(|v| v.clamp(0.0, 1.0)))
}

/// Reads a vehicle's kit, factory preset, and installed mod parts from its mod
/// component (`get_veh_mod_comp` `0x04E68150`).
///
/// Strictly gated on [`VehicleClass::is_road_or_bike`] (S4 Part A Rank 5 fix 2)
/// so aircraft and boats never touch road-only mod components.
pub fn read_vehicle_looks(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
) -> Option<VehicleLooks> {
    if !classify(veh, veh_slab, rvas).is_road_or_bike() {
        return None;
    }
    let fn_mod = resolve_rva(rvas, "get_veh_mod_comp", RVA_GET_VEH_MOD_COMP);
    let comp = ecs_comp(gt, base, rvas, fn_mod, veh_slab, veh)?;
    let off_kit = resolve_rva(rvas, "veh_mod_comp_kit_hash_off", OFF_VEH_MOD_COMP_KIT);
    let off_preset = resolve_rva(rvas, "veh_mod_comp_preset_off", OFF_VEH_MOD_COMP_PRESET);
    let off_count = resolve_rva(
        rvas,
        "veh_mod_comp_installed_count_off",
        OFF_VEH_MOD_COMP_COUNT,
    );
    let off_arr = resolve_rva(rvas, "veh_mod_comp_installed_arr_off", OFF_VEH_MOD_COMP_ARR);
    let off_item_hash = resolve_rva(rvas, "veh_mod_item_hash_off", OFF_VEH_MOD_ITEM_HASH);
    let off_item_def = resolve_rva(rvas, "veh_mod_item_def_off", OFF_VEH_MOD_ITEM_DEF);
    let off_def_slot = resolve_rva(rvas, "veh_mod_def_slot_off", OFF_VEH_MOD_DEF_SLOT);

    let kit = veh_read::<u32>((comp + off_kit) as usize)?;
    let preset = veh_read::<u32>((comp + off_preset) as usize)?;
    let count = veh_read::<u32>((comp + off_count) as usize)?;
    if count > 256 {
        return None;
    }
    let mut parts = Vec::with_capacity((count.min(64)) as usize);
    if count > 0 {
        let arr = veh_read::<u64>((comp + off_arr) as usize)?;
        if (arr as usize) >= USER_MIN_ADDR {
            for i in 0..u64::from(count.min(64)) {
                let Some(item) = veh_read::<u64>((arr + i * 8) as usize)
                    .filter(|&p| (p as usize) >= USER_MIN_ADDR)
                else {
                    continue;
                };
                let Some(hash) = veh_read::<u32>((item + off_item_hash) as usize)
                    .filter(|&h| h != 0)
                else {
                    continue;
                };
                let slot = veh_read::<u64>((item + off_item_def) as usize)
                    .filter(|&d| (d as usize) >= USER_MIN_ADDR)
                    .and_then(|d| veh_read::<u32>((d + off_def_slot) as usize))
                    .unwrap_or(0);
                parts.push((slot, hash));
            }
        }
    }
    Some(VehicleLooks { kit, preset, parts })
}

/// Pure helper that normalizes raw engine seat occupant slots into a
/// [`SeatOccupancy`] where logical seat `0` is ALWAYS the driver seat
/// (`driver_seat_raw` from `seat_list + 0x00`), fixing S4 Part A Rank 4!
pub fn normalize_seat_occupancy(
    driver_seat_raw: u8,
    raw_seat_count: u8,
    raw_occupants: &[Option<u64>],
) -> SeatOccupancy {
    let max_seats = raw_seat_count.min(16);
    let mut occ = SeatOccupancy {
        driver_seat_raw,
        max_seats,
        driver: None,
        occupants: [None; 16],
    };
    let drv_idx = usize::from(driver_seat_raw);
    if drv_idx < raw_occupants.len() {
        occ.driver = raw_occupants[drv_idx];
        occ.occupants[0] = occ.driver;
    }
    let mut next_logical = 1usize;
    for (raw_idx, &ped) in raw_occupants
        .iter()
        .take(usize::from(max_seats))
        .enumerate()
    {
        if raw_idx == drv_idx {
            continue;
        }
        if next_logical < 16 {
            occ.occupants[next_logical] = ped;
            next_logical += 1;
        }
    }
    occ
}

/// Resolves a ped-pool handle (`u32`, `0x1_FFFF` = empty) against a [`PoolSlab`]
/// with zero syscalls, checking both `valid_mask` and 10-bit generation bits.
#[inline]
pub fn resolve_ped_handle_in_slab(ped_slab: &PoolSlab, handle: u32) -> Option<u64> {
    if (handle & 0x1_FFFF) == 0x1_FFFF {
        return None;
    }
    let idx = (handle & 0x1_FFFF) as usize;
    let fl = ped_slab.read_slot_flags(idx)?;
    if !ped_slab.is_flags_live(fl) {
        return None;
    }
    if (fl & 0x07FE_0000) != (handle & 0xFFFE_0000) {
        return None;
    }
    ped_slab.entity_ptr(idx).map(|p| p as u64)
}

/// Reads seat occupancy (all `0..=15` seats, normalized with `driver_seat` from
/// `seat_list + 0x00` mapped to logical seat `0`) using Tier 1 [`PoolSlab`] when
/// `ped_slab` is supplied, or Tier 2 [`veh_read`] otherwise.
///
/// Fixes S4 Part A Rank 4 (`driver_seat != 0` and `COOP_MAX_SEAT = 3` cap).
pub fn read_vehicle_seats(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    ped_slab: Option<&PoolSlab>,
    veh: u64,
) -> SeatOccupancy {
    let fn_sm = resolve_rva(rvas, "get_veh_seat_mgr", RVA_GET_VEH_SEAT_MGR);
    let Some(sm) = ecs_comp(gt, base, rvas, fn_sm, veh_slab, veh) else {
        return SeatOccupancy::default();
    };
    let list_off = rvas.veh_seat_list_off;
    if list_off == 0 {
        return SeatOccupancy::default();
    }
    let list = sm + list_off;
    let Some(driver_seat_raw) = veh_read::<u8>(list as usize) else {
        return SeatOccupancy::default();
    };
    let Some(last) = veh_read::<i8>((list + 2) as usize) else {
        return SeatOccupancy::default();
    };
    if last < 0 {
        return SeatOccupancy {
            driver_seat_raw,
            max_seats: 0,
            driver: None,
            occupants: [None; 16],
        };
    }
    let seat_count = (last as u8).min(15) + 1;

    // Fallback Tier 2 ped-pool metadata only when `ped_slab` wasn't passed in.
    let fallback_pool = if ped_slab.is_none() && base != 0 && rvas.ped_pool != 0 {
        veh_read::<u64>((base + rvas.ped_pool) as usize)
            .filter(|&p| (p as usize) >= USER_MIN_ADDR)
            .and_then(|pool| {
                let storage = veh_read::<u64>((pool + rvas.pool_storage) as usize)?;
                let elem = u64::from(veh_read::<u32>((pool + rvas.pool_elem_size) as usize)?);
                let max_count = veh_read::<u32>((pool + rvas.pool_max_count) as usize)?;
                let flags = veh_read::<u64>((pool + rvas.pool_flags) as usize)?;
                let mask = veh_read::<u32>((pool + 0x30) as usize)?;
                if (storage as usize) < USER_MIN_ADDR
                    || (flags as usize) < USER_MIN_ADDR
                    || !(64..=32_768).contains(&elem)
                {
                    return None;
                }
                Some((storage, elem, max_count, flags, mask))
            })
    } else {
        None
    };

    let mut raw_occ = [None; 16];
    let limit = usize::from(seat_count).max(usize::from(driver_seat_raw).min(15) + 1).min(16);
    for (seat, slot) in raw_occ.iter_mut().enumerate().take(limit) {
        let Some(handle) = veh_read::<u32>((list + 0x44 + 4 * (seat as u64)) as usize) else {
            continue;
        };
        if (handle & 0x1_FFFF) == 0x1_FFFF {
            continue;
        }
        *slot = if let Some(slab) = ped_slab {
            resolve_ped_handle_in_slab(slab, handle)
        } else if let Some((storage, elem, max_count, flags, mask)) = fallback_pool {
            let idx = handle & 0x1_FFFF;
            if idx < max_count {
                veh_read::<u32>((flags + u64::from(idx) * 4) as usize).and_then(|fl| {
                    let live = if mask != 0 { (mask & !fl) == 0 } else { fl != 0 };
                    (live && (fl & 0x07FE_0000) == (handle & 0xFFFE_0000))
                        .then_some(storage + u64::from(idx) * elem)
                })
            } else {
                None
            }
        } else {
            None
        };
    }

    normalize_seat_occupancy(driver_seat_raw, seat_count, &raw_occ[..limit])
}

/// Reads the complete state snapshot of a live vehicle on the game thread:
/// - Transform matrix (`right`, `forward`, `up`, `pos`) & unit quaternion
/// - Engine linear velocity (`GET_ENTITY_SPEED_VECTOR`, never finite differences)
/// - Engine angular velocity (`GET_ENTITY_ROTATION_VELOCITY` when available, never finite differences)
/// - Vehicle class ([`classify`])
/// - Class-gated controls:
///   - `Road` / `Bike`: `DriverInputs` (`steering`, `throttle`, `brake`, `handbrake`)
///   - `Heli` / `Plane`: `AircraftControls` ONLY when `opts.aircraft_controls_verified == true`, else `None`
///   - `Boat` / `Other`: always `None`
/// - Lights, high beams, siren state (`0..=5`), horn, doors lock flags, engine running, parked, damage parts, looks (road-only)
/// - Normalized seat occupancy (`0..=15`)
pub fn read_vehicle(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    ped_slab: Option<&PoolSlab>,
    veh: u64,
    opts: &ReadVehicleOptions,
) -> Option<VehicleSnapshot> {
    let veh_u = veh as usize;
    if veh_u < USER_MIN_ADDR {
        return None;
    }

    let transform: EntityTransform = match veh_slab {
        Some(s) => read_matrix_in_slab(s, veh_u, rvas)?,
        None => read_matrix_veh(veh_u, rvas)?,
    };
    let rot = quat_from_basis(transform.right, transform.forward, transform.up);
    let model = read_model_hash64(veh, veh_slab, rvas)?;
    let entity_id = read_entity_id(veh, veh_slab, rvas).unwrap_or(0);
    let class = classify(veh, veh_slab, rvas);

    let handle = opts
        .cached_handle
        .filter(|h| h.is_valid())
        .or_else(|| get_script_handle(gt, base, rvas, veh));

    // Engine linear velocity (GET_ENTITY_SPEED_VECTOR — no finite differences!).
    let (lin_vel, lin_vel_valid) = handle
        .and_then(|h| read_velocity_with_handle(gt, base, rvas, h))
        .map_or(([0.0; 3], false), |v| {
            (
                [
                    v[0].clamp(-MAX_SPEED, MAX_SPEED),
                    v[1].clamp(-MAX_SPEED, MAX_SPEED),
                    v[2].clamp(-MAX_SPEED, MAX_SPEED),
                ],
                true,
            )
        });

    // Engine angular velocity (never finite differences).
    let (ang_vel, ang_vel_valid) = handle
        .and_then(|h| read_angular_velocity_with_handle(gt, base, rvas, h))
        .map_or(([0.0; 3], false), |w| (w, true));

    // Engine running (`get_veh_fuel_comp + 0x10` bit 2).
    let engine_on = ecs_comp(
        gt,
        base,
        rvas,
        resolve_rva(rvas, "get_veh_fuel_comp", RVA_GET_VEH_FUEL_COMP),
        veh_slab,
        veh,
    )
    .and_then(|c| veh_read::<u8>((c + OFF_VEH_ENGINE_RUNNING) as usize))
    .map(|b| (b & VEH_ENGINE_RUNNING_BIT) != 0);

    // Door lock / light state / siren (`get_veh_door_lock_comp + 0x60`).
    let door_lock_comp = ecs_comp(
        gt,
        base,
        rvas,
        resolve_rva(rvas, "get_veh_door_lock_comp", RVA_GET_VEH_DOOR_LOCK_COMP),
        veh_slab,
        veh,
    );
    let door_lock_word =
        door_lock_comp.and_then(|c| veh_read::<u32>((c + OFF_VEH_LIGHT_STATE) as usize));
    let door_lock_byte = door_lock_word.map(|w| (w & 0xFF) as u8);
    let siren_on = door_lock_byte.map(|b| (b & VEH_SIREN_BITS) != 0);
    let siren_state = door_lock_byte.map(siren_state_of);
    let light_state = door_lock_byte.map(|b| b & 0x07);

    // Live headlights & high beams via `VEHICLE::_GET_LIGHTS_STATE` (`0xC6A2C4F2`, `0xE3A0BAC9`)
    // plus raw `CVehicleLightsComponent` (`get_veh_door_lock_comp`) diagnostic fields.
    let lights_raw = read_vehicle_lights_raw(gt, base, rvas, veh_slab, veh, handle, door_lock_comp);
    let (headlights, high_beams) = lights_raw.decode();

    // Doors open bitmask (`0..=5` incl. bonnet/boot): live angle reader when RVA is available,
    // otherwise caller-supplied fallback (e.g. tracked trainer door open/shut commands).
    let doors_open = handle
        .and_then(|h| read_vehicle_doors_with_handle(gt, base, rvas, h))
        .unwrap_or_else(|| opts.doors_open_override.unwrap_or(0))
        & vdoor::STANDARD_MASK;

    // Horn (`ped_is_pressing_horn`, only when local driver ped is provided).
    let horn = opts.horn_ped.and_then(|ped| {
        let fn_horn = resolve_rva(rvas, "ped_is_pressing_horn", RVA_PED_IS_PRESSING_HORN);
        if base == 0 || fn_horn == 0 || (ped as usize) < USER_MIN_ADDR {
            return None;
        }
        // SAFETY: verified `(CPed*) -> bool` (`src/hook.rs:2994`).
        let f: extern "system" fn(u64) -> u8 =
            unsafe { core::mem::transmute((base + fn_horn) as usize) };
        Some(f(ped) != 0)
    });

    // Parked flag (`veh_parked_comp + veh_parked_comp_flags_off` & 0xA).
    let parked = ecs_comp(
        gt,
        base,
        rvas,
        resolve_rva(rvas, "veh_parked_comp", RVA_VEH_PARKED_COMP),
        veh_slab,
        veh,
    )
    .and_then(|c| veh_read::<u32>((c + rvas.veh_parked_comp_flags_off) as usize))
    .is_some_and(|fl| (fl & 0xA) != 0);

    // Class-gated controls (S4 Part A Rank 2: NEVER read road keys on aircraft!).
    let controls = if class.is_road_or_bike() && opts.read_driver_inputs {
        ecs_comp(
            gt,
            base,
            rvas,
            resolve_rva(rvas, "veh_steer_comp", RVA_VEH_STEER_COMP),
            veh_slab,
            veh,
        )
        .and_then(|c| read_driver_inputs_from_comp(gt, base, rvas, c))
        .map_or(VehicleControls::None, VehicleControls::Driver)
    } else if class.is_aircraft() && opts.aircraft_controls_verified {
        ecs_comp(
            gt,
            base,
            rvas,
            resolve_rva(rvas, "veh_steer_comp", RVA_VEH_STEER_COMP),
            veh_slab,
            veh,
        )
        .and_then(|c| read_aircraft_controls_from_comp(gt, base, rvas, c))
        .map_or(VehicleControls::None, VehicleControls::Aircraft)
    } else {
        VehicleControls::None
    };

    // Part damage health (`engine`, `body`, `petrol` in `0.0..=1.0`).
    let damage_parts = if opts.read_damage {
        handle.and_then(|h| read_car_parts_with_handle(gt, base, rvas, h))
    } else {
        None
    };

    // Optional mod-kit looks (strictly gated on `Road | Bike`).
    let looks = if opts.read_looks && class.is_road_or_bike() {
        read_vehicle_looks(gt, base, rvas, veh_slab, veh)
    } else {
        None
    };

    // Normalized seat occupancy (`0..=15`).
    let seats = read_vehicle_seats(gt, base, rvas, veh_slab, ped_slab, veh);

    // Compute proto-compatible `vflag` bitmask and engine health `i16`.
    let mut flags = 0u16;
    if engine_on == Some(true) {
        flags |= vflag::ENGINE_ON;
    }
    if headlights == Some(true) {
        flags |= vflag::LIGHTS;
    }
    if high_beams == Some(true) {
        flags |= vflag::HIGH_BEAMS;
    }
    if siren_on == Some(true) || siren_state.is_some_and(|s| s > 0) {
        flags |= vflag::SIREN;
    }
    if horn == Some(true) {
        flags |= vflag::HORN;
    }
    if let VehicleControls::Driver(d) = controls
        && d.brake > 0.05
    {
        flags |= vflag::BRAKE_LIGHTS;
    }
    if let Some((left, right)) = opts.indicators_override {
        if left {
            flags |= vflag::INDICATOR_LEFT;
        }
        if right {
            flags |= vflag::INDICATOR_RIGHT;
        }
    }
    let health = if let Some([eng, _, _]) = damage_parts {
        if eng <= 0.0 {
            flags |= vflag::DESTROYED;
        }
        (eng.clamp(0.0, 1.0) * 1000.0).round() as i16
    } else {
        1000
    };

    Some(VehicleSnapshot {
        entity: veh,
        entity_id,
        model,
        class,
        transform,
        rot,
        lin_vel,
        lin_vel_valid,
        ang_vel,
        ang_vel_valid,
        flags,
        engine_on,
        headlights,
        high_beams,
        light_state,
        lights_raw,
        siren_on,
        siren_state: siren_state.unwrap_or(0),
        horn,
        door_lock_flags: door_lock_word,
        doors_open,
        parked,
        health,
        damage_parts,
        controls,
        looks,
        seats,
    })
}

impl VehicleSnapshot {
    /// Converts this game-side snapshot 1:1 into [`WireVehicleState`], matching
    /// every field, discriminant, flag bit, and invariant of
    /// `gottwoapples_mp_proto::vehicle::VehicleState`.
    pub fn to_wire_state(&self, net_id: u32, owner_id: u16) -> WireVehicleState {
        // Enforce strict class/control invariant matching `VehicleControls::matches_class`.
        let controls = match (self.class, self.controls) {
            (c, VehicleControls::Driver(d)) if c.is_road_or_bike() => {
                VehicleControls::Driver(DriverInputs {
                    steer: if d.steer.is_finite() { d.steer.clamp(-1.0, 1.0) } else { 0.0 },
                    throttle: if d.throttle.is_finite() {
                        d.throttle.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    },
                    brake: if d.brake.is_finite() { d.brake.clamp(0.0, 1.0) } else { 0.0 },
                    handbrake: d.handbrake,
                })
            }
            (c, VehicleControls::Aircraft(a)) if c.is_aircraft() => {
                VehicleControls::Aircraft(AircraftControls {
                    pitch: if a.pitch.is_finite() { a.pitch.clamp(-1.0, 1.0) } else { 0.0 },
                    roll: if a.roll.is_finite() { a.roll.clamp(-1.0, 1.0) } else { 0.0 },
                    yaw: if a.yaw.is_finite() { a.yaw.clamp(-1.0, 1.0) } else { 0.0 },
                    throttle: if a.throttle.is_finite() {
                        a.throttle.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    },
                    landing_gear: a.landing_gear,
                })
            }
            _ => VehicleControls::None,
        };

        let clamp3 = |v: [f32; 3], lim: f32| {
            [
                if v[0].is_finite() { v[0].clamp(-lim, lim) } else { 0.0 },
                if v[1].is_finite() { v[1].clamp(-lim, lim) } else { 0.0 },
                if v[2].is_finite() { v[2].clamp(-lim, lim) } else { 0.0 },
            ]
        };

        WireVehicleState {
            net_id,
            owner_id,
            model: self.model,
            class: self.class.to_proto_u8(),
            pos: self.transform.pos,
            rot: normalize_quat(self.rot),
            lin_vel: clamp3(self.lin_vel, MAX_SPEED),
            ang_vel: clamp3(self.ang_vel, MAX_ANG_SPEED),
            flags: self.flags & !vflag::WIRE_MASK,
            siren_state: self.siren_state.min(MAX_SIREN_STATE),
            health: self.health,
            controls,
            radio: None,
            doors_open: self.doors_open,
        }
    }
}

impl RemoteVehicleTarget {
    /// Builds a [`RemoteVehicleTarget`] directly from a [`WireVehicleState`]
    /// (1:1 mirror of `gottwoapples_mp_proto::vehicle::VehicleState`), sanitizing
    /// class-control mismatches so aircraft can NEVER receive road `DriverInputs`.
    pub fn from_wire_state(
        wire: &WireVehicleState,
        send_timestamp_ms: f64,
        now_ms: f64,
        snapped: bool,
    ) -> Self {
        let class = VehicleClass::from_proto_u8(wire.class);
        let controls = match (class, wire.controls) {
            (c, VehicleControls::Driver(d)) if c.is_road_or_bike() => VehicleControls::Driver(d),
            (c, VehicleControls::Aircraft(a)) if c.is_aircraft() => VehicleControls::Aircraft(a),
            _ => VehicleControls::None,
        };
        let eng_health_norm = (f32::from(wire.health) / 1000.0).clamp(0.0, 1.0);
        Self {
            pos: wire.pos,
            rot: normalize_quat(wire.rot),
            lin_vel: wire.lin_vel,
            ang_vel: wire.ang_vel,
            class,
            flags: wire.flags & !vflag::WIRE_MASK,
            siren_state: wire.siren_state.min(MAX_SIREN_STATE),
            health: wire.health,
            damage_parts: Some([eng_health_norm, eng_health_norm, eng_health_norm]),
            controls,
            doors_open: wire.doors_open,
            send_timestamp_ms,
            now_ms,
            snapped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vehicle::math::QUAT_IDENTITY;

    #[test]
    fn siren_state_decoding_matches_door_lock_bits() {
        assert_eq!(siren_state_of(0x00), 0);
        assert_eq!(siren_state_of(0x07), 0); // headlight bits ignored
        for s in 0..=5u8 {
            assert_eq!(siren_state_of((s << 3) | 0xC5), s);
        }
        assert_eq!(siren_state_of(6 << 3), 0);
        assert_eq!(siren_state_of(7 << 3), 0);
    }

    #[test]
    fn decode_headlights_uses_live_lights_state_channels_and_safe_mode_fallback() {
        // Nothing readable -> (None, None)
        assert_eq!(decode_headlights(None, None, None), (None, None));

        // Authoritative `_GET_LIGHTS_STATE` channels override switch mode `comp + 0x60 & 7`:
        // Daytime auto (`mode=0`): low=0, high=0 -> OFF
        assert_eq!(
            decode_headlights(Some(false), Some(false), Some(0)),
            (Some(false), Some(false))
        );
        // Night/tunnel auto (`mode=0`): low=1, high=0 -> LOW BEAMS ON
        assert_eq!(
            decode_headlights(Some(true), Some(false), Some(0)),
            (Some(true), Some(false))
        );
        // Night auto high-beams (`mode=0`): low=1, high=1 -> HIGH BEAMS ON
        assert_eq!(
            decode_headlights(Some(true), Some(true), Some(0)),
            (Some(true), Some(true))
        );
        // Manual OFF (`mode=1`, previously misdecoded as low beams ON!): low=0, high=0 -> OFF
        assert_eq!(
            decode_headlights(Some(false), Some(false), Some(1)),
            (Some(false), Some(false))
        );
        // Manual LOW BEAMS (`mode=2`, previously misdecoded as high beams ON!): low=1, high=0 -> LOW BEAMS ONLY
        assert_eq!(
            decode_headlights(Some(true), Some(false), Some(2)),
            (Some(true), Some(false))
        );
        // Manual HIGH BEAMS (`mode=2`): low=1, high=1 -> BOTH ON
        assert_eq!(
            decode_headlights(Some(true), Some(true), Some(2)),
            (Some(true), Some(true))
        );
        // High beams on without low-beam channel bit -> implies headlights ON too
        assert_eq!(
            decode_headlights(Some(false), Some(true), Some(2)),
            (Some(true), Some(true))
        );
        assert_eq!(
            decode_headlights(None, Some(true), None),
            (Some(true), Some(true))
        );
        assert_eq!(
            decode_headlights(Some(true), None, None),
            (Some(true), Some(false))
        );
        // Even if mode byte says 2, authoritative live channels (false, false) win (e.g. engine off)
        assert_eq!(
            decode_headlights(Some(false), Some(false), Some(2)),
            (Some(false), Some(false))
        );

        // Fallback when `_GET_LIGHTS_STATE` is unavailable (only `comp + 0x60` mode byte):
        // mode 0 (auto) -> false, false (no false-positive daytime lights)
        assert_eq!(decode_headlights(None, None, Some(0)), (Some(false), Some(false)));
        // mode 1 (OFF!) -> false, false
        assert_eq!(decode_headlights(None, None, Some(1)), (Some(false), Some(false)));
        // mode 2 (ON) -> low beams only (mode byte alone cannot tell high beams)
        assert_eq!(decode_headlights(None, None, Some(2)), (Some(true), Some(false)));
        // mode 3 (parking/special) -> false, false
        assert_eq!(decode_headlights(None, None, Some(3)), (Some(false), Some(false)));
        // High bits (siren bits 3..5, dirty bit 6) are masked off
        assert_eq!(decode_headlights(None, None, Some(0x38 | 1)), (Some(false), Some(false)));
        assert_eq!(decode_headlights(None, None, Some(0x38 | 2)), (Some(true), Some(false)));

        // `VehicleLightsRaw::decode` & `format_diag` sanity
        let raw = VehicleLightsRaw {
            state_byte: Some(0x42),
            low_beam: Some(true),
            high_beam: Some(false),
            active_mask: Some(0x10),
            lock_mask: Some(0x10),
            flags61: Some(0x10),
            flags63: Some(0x40),
            entry_count: Some(12),
        };
        assert_eq!(raw.decode(), (Some(true), Some(false)));
        let diag = raw.format_diag(Some(true), Some(false));
        assert!(diag.contains("state60=0x42 (mode=2)"), "{diag}");
        assert!(diag.contains("low=1 high=0"), "{diag}");
        assert!(diag.contains("mask20=0x10 lock28=0x10"), "{diag}");
        assert!(diag.contains("entries=12 -> lights=1 high=0"), "{diag}");
    }

    #[test]
    fn seat_occupancy_normalizes_nonzero_driver_seat_and_supports_16_seats() {
        // Aircraft where engine driver seat is raw index 2 and 10 occupants are aboard (seats > 3!)
        let mut raw = [None; 16];
        raw[0] = Some(0x1000_0000);
        raw[2] = Some(0x2000_0000); // pilot at raw index 2!
        raw[7] = Some(0x7000_0000);
        raw[14] = Some(0xE000_0000);

        let occ = normalize_seat_occupancy(2, 16, &raw);
        assert_eq!(occ.driver_seat_raw, 2);
        assert_eq!(occ.max_seats, 16);
        assert_eq!(occ.driver, Some(0x2000_0000));
        // Logical seat 0 MUST be the pilot even when raw index is 2 (S4 Rank 4 fix)
        assert_eq!(occ.seat_of_ped(0x2000_0000), Some(0));
        assert_eq!(occ.seat_of_ped(0x1000_0000), Some(1));
        assert_eq!(occ.seat_of_ped(0x7000_0000), Some(7));
        assert_eq!(occ.seat_of_ped(0xE000_0000), Some(14));
        assert_eq!(occ.occupied_count(), 4);
    }

    #[test]
    fn snapshot_to_wire_and_back_preserves_fields_and_gates_controls_by_class() {
        // 1. Road vehicle with driver inputs + flags + siren + health
        let road_snap = VehicleSnapshot {
            entity: 0x1000_0000,
            entity_id: 0x0004_0010,
            model: 0x9861_6824_B640_027A,
            class: VehicleClass::Road,
            transform: EntityTransform {
                right: [1.0, 0.0, 0.0],
                forward: [0.0, 1.0, 0.0],
                up: [0.0, 0.0, 1.0],
                pos: [123.5, -456.25, 18.0],
            },
            rot: QUAT_IDENTITY,
            lin_vel: [30.0, 40.0, 0.2],
            lin_vel_valid: true,
            ang_vel: [0.01, -0.02, 0.5],
            ang_vel_valid: true,
            flags: vflag::ENGINE_ON
                | vflag::LIGHTS
                | vflag::HIGH_BEAMS
                | vflag::BRAKE_LIGHTS
                | vflag::INDICATOR_LEFT
                | vflag::SIREN
                | vflag::HORN,
            siren_state: 3,
            doors_open: vdoor::FRONT_LEFT | vdoor::HOOD | vdoor::TRUNK,
            health: 850,
            controls: VehicleControls::Driver(DriverInputs {
                steer: -0.45,
                throttle: 0.85,
                brake: 0.0,
                handbrake: false,
            }),
            ..VehicleSnapshot::default()
        };

        let wire = road_snap.to_wire_state(42, 7);
        assert_eq!(wire.net_id, 42);
        assert_eq!(wire.owner_id, 7);
        assert_eq!(wire.class, 0); // proto VehicleClass::Wheeled = 0
        assert_eq!(wire.flags, road_snap.flags);
        assert_eq!(wire.siren_state, 3);
        assert_eq!(wire.doors_open, vdoor::FRONT_LEFT | vdoor::HOOD | vdoor::TRUNK);
        assert_eq!(wire.health, 850);
        assert_eq!(wire.lin_vel, [30.0, 40.0, 0.2]);
        assert_eq!(wire.ang_vel, [0.01, -0.02, 0.5]);
        assert!(matches!(wire.controls, VehicleControls::Driver(_)));

        let target = RemoteVehicleTarget::from_wire_state(&wire, 1000.0, 1030.0, false);
        assert_eq!(target.class, VehicleClass::Road);
        assert_eq!(target.pos, road_snap.transform.pos);
        assert_eq!(target.lin_vel, road_snap.lin_vel);
        assert_eq!(target.ang_vel, road_snap.ang_vel);
        assert_eq!(target.controls, wire.controls);
        assert_eq!(target.flags, road_snap.flags);
        assert_eq!(target.siren_state, 3);
        assert_eq!(target.doors_open, vdoor::FRONT_LEFT | vdoor::HOOD | vdoor::TRUNK);

        // 2. Plane with mismatched DriverInputs MUST have them stripped on BOTH encode and decode!
        let bad_plane = VehicleSnapshot {
            class: VehicleClass::Plane,
            model: 0x719E_595B_D68E_4625, // 747 Bottcher jet
            controls: VehicleControls::Driver(DriverInputs {
                steer: 1.0,
                throttle: 1.0,
                brake: 0.0,
                handbrake: true,
            }),
            ..road_snap.clone()
        };
        let plane_wire = bad_plane.to_wire_state(99, 2);
        assert_eq!(plane_wire.class, 3); // proto VehicleClass::Plane = 3
        assert_eq!(plane_wire.controls, VehicleControls::None);

        // Even if a malicious/buggy peer sends DriverInputs tagged as Plane:
        let forged = WireVehicleState {
            controls: VehicleControls::Driver(DriverInputs::default()),
            ..plane_wire
        };
        let target_plane = RemoteVehicleTarget::from_wire_state(&forged, 1000.0, 1016.0, false);
        assert_eq!(target_plane.class, VehicleClass::Plane);
        assert_eq!(target_plane.controls, VehicleControls::None);

        // 3. Heli with AircraftControls maps 1:1 (proto Heli = 4)
        let heli_snap = VehicleSnapshot {
            class: VehicleClass::Heli,
            controls: VehicleControls::Aircraft(AircraftControls {
                pitch: 0.2,
                roll: -0.3,
                yaw: 0.1,
                throttle: 0.75,
                landing_gear: LandingGearState::Retracted,
            }),
            ..road_snap.clone()
        };
        let heli_wire = heli_snap.to_wire_state(100, 3);
        assert_eq!(heli_wire.class, 4); // proto VehicleClass::Heli = 4
        assert_eq!(heli_wire.controls, heli_snap.controls);
        let heli_target = RemoteVehicleTarget::from_wire_state(&heli_wire, 500.0, 520.0, false);
        assert_eq!(heli_target.class, VehicleClass::Heli);
        assert_eq!(heli_target.controls, heli_snap.controls);

        // 4. Boat & Other strip all controls
        for (cls, proto_u8) in [(VehicleClass::Boat, 2u8), (VehicleClass::Other, 5u8)] {
            let s = VehicleSnapshot {
                class: cls,
                controls: VehicleControls::Driver(DriverInputs::default()),
                ..road_snap.clone()
            };
            let w = s.to_wire_state(1, 1);
            assert_eq!(w.class, proto_u8);
            assert_eq!(w.controls, VehicleControls::None);
        }
    }
}
