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
    CI_KEY_STEERING, CI_KEY_THROTTLE, CI_KEY_YAW, CiValue, DriverInputs, IndicatorMode,
    LIGHT_HASH_BRAKE_LIGHTS, LIGHT_HASH_DRL, LIGHT_HASH_HAZARD, LIGHT_HASH_HEADLIGHTS,
    LIGHT_HASH_HIGH_BEAMS, LIGHT_HASH_INDICATOR_LEFT, LIGHT_HASH_INDICATOR_RIGHT, LandingGearState,
    LightsDecodeReason, MAX_ANG_SPEED, MAX_SIREN_STATE, MAX_SPEED, OFF_CI_VALUES_COUNT,
    OFF_CI_VALUES_PTR, OFF_ENTITY_TYPE_BYTE, OFF_MODEL_INFO_SEAT_LAYOUT_PTR,
    OFF_SEAT_LAYOUT_NUM_SEATS, OFF_VEH_DOOR_LOCK_FLAGS61, OFF_VEH_DOOR_LOCK_FLAGS63,
    OFF_VEH_ENGINE_RUNNING, OFF_VEH_LIGHT_STATE, OFF_VEH_LIGHTS_ENTRY_COUNT, OFF_VEH_LIGHTS_LOCK,
    OFF_VEH_LIGHTS_MASK, OFF_VEH_MOD_COMP_ARR, OFF_VEH_MOD_COMP_COUNT, OFF_VEH_MOD_COMP_KIT,
    OFF_VEH_MOD_COMP_PRESET, OFF_VEH_MOD_DEF_SLOT, OFF_VEH_MOD_ITEM_DEF, OFF_VEH_MOD_ITEM_HASH,
    RVA_GET_ENTITY_ROTATION_VELOCITY_H, RVA_GET_VEH_DOOR_LOCK_COMP, RVA_GET_VEH_FUEL_COMP,
    RVA_GET_VEH_MOD_COMP, RVA_GET_VEH_SEAT_MGR, RVA_PED_IS_PRESSING_HORN, RVA_VEH_CI_DEF_OF,
    RVA_VEH_CI_FETCH, RVA_VEH_GET_BODY_HEALTH_H, RVA_VEH_GET_BRAKE_FROM_COMP,
    RVA_VEH_GET_DOOR_ANGLE_RATIO_H, RVA_VEH_GET_ENGINE_HEALTH_H, RVA_VEH_GET_HANDBRAKE_FROM_COMP,
    RVA_VEH_GET_LIGHTS_STATE_COMP, RVA_VEH_GET_LIGHTS_STATE_H, RVA_VEH_GET_NUM_SEATS,
    RVA_VEH_GET_PETROL_TANK_HEALTH_H, RVA_VEH_GET_STEERING_FROM_COMP,
    RVA_VEH_GET_THROTTLE_FROM_COMP, RVA_VEH_PARKED_COMP, RVA_VEH_STEER_COMP, RemoteVehicleTarget,
    SeatCountSource, SeatOccupancy, VEH_ENGINE_RUNNING_BIT,
    VEH_LIGHT_DIRTY_BIT, VEH_SIREN_BITS, VehicleClass, VehicleControls, VehicleLightsRaw,
    VehicleLooks, VehicleSnapshot, WireVehicleState, ci_key64, classify, ecs_comp,
    order_vehicle_looks_parts, read_entity_id, read_model_hash64, resolve_rva, vdoor, vflag,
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

    /// Low-overhead options for reading the local player's last-driven vehicle during the
    /// post-exit grace period (syncs doors, lights, engine, and parked pose without driver
    /// inputs so the receiver releases forced `carinput`).
    pub fn post_exit(cached_handle: Option<ScriptHandle>) -> Self {
        Self {
            cached_handle,
            horn_ped: None,
            read_driver_inputs: false,
            aircraft_controls_verified: false,
            read_looks: false,
            read_damage: true,
            doors_open_override: None,
            indicators_override: None,
        }
    }
}

/// Decodes `(headlights_on, high_beams_on, reason)` from the authoritative
/// `VEHICLE::_GET_LIGHTS_STATE` live channel bits (`low_beam` = `0xC6A2C4F2`,
/// `high_beam` = `0xE3A0BAC9`, `drl` = `0x3EDD8F5C`, verified against the game's own
/// dashboard reader `0x04EC3DC0`), combined with `CVehicleLightsComponent + 0x60` and
/// streamed entry count (`+0x6C`).
///
/// Verified `comp + 0x60` bit layout (`headlight_set` `0x04EC4230`, player toggle `0x05D96750`,
/// light write `0x0006CDFA`, light flush `0x04EC1252`):
/// - bits `0..=2` (`& 0x07`): switch mode:
///   - `0` = AUTO (daytime DRL/off, night & tunnel low beams ON via `0x04EC469E..0x04EC474F`).
///   - `1` = OFF (explicitly off, NOT low beams!).
///   - `2` = ON (used for BOTH low beams and high beams; high beams are controlled separately via
///     `0xE3A0BAC9` / `SET_VEHICLE_FULLBEAM`).
///   - `3` = parking / special (`0x82C20DEF`, headlights off).
/// - bits `3..=5` (`& 0x38`): siren state (`0..=5`).
/// - bit `6` (`0x40`): **light-dirty flush flag** (`or [comp+0x60], 0x40` on channel change,
///   cleared by `0x04EC1252` on render flush) — NEVER a player headlight toggle!
/// - bit `7` (`0x80`): stream-in init flag (`0x04EC1519`).
#[inline]
pub const fn decode_headlights_with_reason(
    low_beam: Option<bool>,
    high_beam: Option<bool>,
    drl: Option<bool>,
    state_byte: Option<u8>,
    entry_count: Option<u32>,
) -> (Option<bool>, Option<bool>, LightsDecodeReason) {
    let mode = match state_byte {
        Some(b) => Some(b & 0x07),
        None => None,
    };
    let dirty = match state_byte {
        Some(b) => (b & VEH_LIGHT_DIRTY_BIT) != 0,
        None => false,
    };

    if low_beam.is_some() || high_beam.is_some() {
        let hb = matches!(high_beam, Some(true));
        let lb = matches!(low_beam, Some(true));
        if hb {
            let reason = if matches!(mode, Some(0)) {
                LightsDecodeReason::AutoHighBeam
            } else {
                LightsDecodeReason::LiveHighBeam
            };
            return (Some(true), Some(true), reason);
        }
        if lb {
            let reason = if matches!(mode, Some(0)) {
                LightsDecodeReason::AutoLowBeam
            } else {
                LightsDecodeReason::LiveLowBeam
            };
            return (Some(true), Some(false), reason);
        }
        // Light entries not yet streamed (`entries == 0`) while switch mode is explicitly ON (`2`).
        if matches!(entry_count, Some(0)) && matches!(mode, Some(2)) {
            return (Some(true), Some(false), LightsDecodeReason::ModeOnStreaming);
        }
        let reason = match mode {
            Some(0) => {
                if matches!(drl, Some(true)) {
                    LightsDecodeReason::AutoDayDrl
                } else {
                    LightsDecodeReason::AutoOff
                }
            }
            Some(1) => {
                if dirty {
                    LightsDecodeReason::ModeOffDirty
                } else {
                    LightsDecodeReason::ModeOff
                }
            }
            Some(3) => LightsDecodeReason::ModeSpecial,
            _ => LightsDecodeReason::LiveOff,
        };
        return (Some(false), Some(false), reason);
    }

    match mode {
        Some(2) => (Some(true), Some(false), LightsDecodeReason::ModeOnFallback),
        Some(1) => (
            Some(false),
            Some(false),
            if dirty {
                LightsDecodeReason::ModeOffDirty
            } else {
                LightsDecodeReason::ModeOff
            },
        ),
        Some(0) => (
            Some(false),
            Some(false),
            if matches!(drl, Some(true)) {
                LightsDecodeReason::AutoDayDrl
            } else {
                LightsDecodeReason::AutoOff
            },
        ),
        Some(3) => (Some(false), Some(false), LightsDecodeReason::ModeSpecial),
        Some(_) => (Some(false), Some(false), LightsDecodeReason::LiveOff),
        None => (None, None, LightsDecodeReason::Unavailable),
    }
}

/// Decodes `(headlights_on, high_beams_on)` using [`decode_headlights_with_reason`].
#[inline]
pub const fn decode_headlights(
    low_beam: Option<bool>,
    high_beam: Option<bool>,
    headlight_mode: Option<u8>,
) -> (Option<bool>, Option<bool>) {
    let (hl, hb, _) = decode_headlights_with_reason(low_beam, high_beam, None, headlight_mode, None);
    (hl, hb)
}

/// Decodes the unified 4-state [`IndicatorMode`] from the three mutually-exclusive
/// `CVehicleLightsComponent` channels (`LIGHT_HASH_INDICATOR_LEFT` `0xE91D4563`,
/// `LIGHT_HASH_INDICATOR_RIGHT` `0xF9C8D7FC`, and `LIGHT_HASH_HAZARD` `0x45497C0D`).
///
/// Returns `None` only if none of the three channels could be queried.
#[inline]
pub const fn decode_indicators(
    indicator_left: Option<bool>,
    indicator_right: Option<bool>,
    hazard: Option<bool>,
) -> Option<IndicatorMode> {
    if indicator_left.is_none() && indicator_right.is_none() && hazard.is_none() {
        return None;
    }
    if matches!(hazard, Some(true)) {
        return Some(IndicatorMode::Hazard);
    }
    let left = matches!(indicator_left, Some(true));
    let right = matches!(indicator_right, Some(true));
    Some(IndicatorMode::from_left_right(left, right))
}

/// Queries a single live vehicle light channel (`LIGHT_HASH_HEADLIGHTS` = `0xC6A2C4F2`,
/// `LIGHT_HASH_HIGH_BEAMS` = `0xE3A0BAC9`, `LIGHT_HASH_INDICATOR_LEFT` = `0xE91D4563`,
/// `LIGHT_HASH_INDICATOR_RIGHT` = `0xF9C8D7FC`, `LIGHT_HASH_HAZARD` = `0x45497C0D`,
/// `LIGHT_HASH_BRAKE_LIGHTS` = `0x6D5BC0DC`, `LIGHT_HASH_DRL` = `0x3EDD8F5C`) via the
/// lock-free component helper `0x0006BD00(CVehicleLightsComp*, u32) -> u8` when `lights_comp`
/// is already resolved, falling back to `VEHICLE::_GET_LIGHTS_STATE` (`0x04AB14C0(&ScriptHandle, u32) -> u8`).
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
    None
}

/// Reads live headlight/high-beam/DRL/brake/indicator/hazard channel states
/// (`VEHICLE::_GET_LIGHTS_STATE` / `0x0006BD00`) plus raw `CVehicleLightsComponent`
/// (`get_veh_door_lock_comp` `0x04E9DBE0`) diagnostic fields (`+0x20` active mask,
/// `+0x28` lock mask, `+0x60` mode/siren/dirty byte, `+0x61`/`+0x63` flags,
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
    let drl = read_lights_state_channel(gt, base, rvas, handle, comp, LIGHT_HASH_DRL);
    let brake_light =
        read_lights_state_channel(gt, base, rvas, handle, comp, LIGHT_HASH_BRAKE_LIGHTS);
    let indicator_left =
        read_lights_state_channel(gt, base, rvas, handle, comp, LIGHT_HASH_INDICATOR_LEFT);
    let indicator_right =
        read_lights_state_channel(gt, base, rvas, handle, comp, LIGHT_HASH_INDICATOR_RIGHT);
    let hazard = read_lights_state_channel(gt, base, rvas, handle, comp, LIGHT_HASH_HAZARD);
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
        drl,
        brake_light,
        indicator_left,
        indicator_right,
        hazard,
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

/// Pure decoder mapping the 6 standard door angle ratios (`0..=5`: FL, FR, RL, RR, Hood, Trunk)
/// returned by `VEHICLE::GET_VEHICLE_DOOR_ANGLE_RATIO` into a `vdoor::STANDARD_MASK` bitmask.
///
/// Non-finite (`NaN`/`inf`), negative, and `<= DOOR_OPEN_ANGLE_THRESHOLD` (`0.05`) ratios decode as closed (`0`).
#[inline]
pub fn decode_doors_open(ratios: [f32; 6]) -> u8 {
    let mut mask = 0u8;
    for (door, ratio) in ratios.into_iter().enumerate() {
        if ratio.is_finite() && ratio > DOOR_OPEN_ANGLE_THRESHOLD {
            mask |= vdoor::bit(door as u8);
        }
    }
    mask
}

/// Reads a vehicle's open-door bitmask (`0..=5`: FL, FR, RL, RR, Hood, Trunk) via
/// `VEHICLE::GET_VEHICLE_DOOR_ANGLE_RATIO` (`0x04AAC040`, handler `0x04A86410`,
/// hash `0x098A5D55219FEBD4`), overridable via `rvas.json` key `veh_get_door_angle_ratio_h`.
///
/// Returns `None` when disabled (`0`) or the handle is invalid.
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
    // SAFETY: verified `VEHICLE::GET_VEHICLE_DOOR_ANGLE_RATIO(*const ScriptHandle, i32 door_idx) -> f32`
    // (`0x04AAC040`, lock-free, class-checked against mask `0x707f`, clamps `[CDoor->state + 0x08]` to `0..=1`).
    let f: extern "system" fn(*const ScriptHandle, i32) -> f32 =
        unsafe { core::mem::transmute((base + fn_ratio) as usize) };
    let mut ratios = [0.0f32; 6];
    for (door, slot) in ratios.iter_mut().enumerate() {
        *slot = f(&handle, door as i32);
    }
    Some(decode_doors_open(ratios))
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
    let mut raw_parts = Vec::with_capacity(count as usize);
    if count > 0 {
        let arr = veh_read::<u64>((comp + off_arr) as usize)?;
        if (arr as usize) >= USER_MIN_ADDR {
            for i in 0..u64::from(count) {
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
                raw_parts.push((slot, hash));
            }
        }
    }
    let (parts, parts_complete) = order_vehicle_looks_parts(raw_parts);
    Some(VehicleLooks {
        kit,
        preset,
        parts,
        parts_complete,
        extras_mask: None,
        dirt_level: None,
    })
}

/// Validates a raw driver seat byte read from `seat_list + 0x00` against `seat_count` (`0..=16`),
/// falling back to `0` if negative (`-1i8` / `0xFF`) or out of bounds so invalid engine bytes
/// never shift seat 0 or cause `logical_to_raw_seat` to map passenger seat 1 onto raw seat 0.
#[inline]
pub const fn sanitize_driver_seat_raw(raw_byte: i8, seat_count: u8) -> u8 {
    let limit = if seat_count > 16 { 16 } else { seat_count };
    if raw_byte >= 0 && (raw_byte as u8) < limit {
        raw_byte as u8
    } else {
        0
    }
}

/// Pure helper that resolves a vehicle's real seat capacity (`0..=16`) and its
/// [`SeatCountSource`] from:
/// 1. Authoritative engine `CVehicle::GetNumSeats` (`0x04DB6280` -> `layout + 0x83D`),
/// 2. Direct model-info seat layout read (`[[CModelInfo + 0xF8] + 0x08 + 0x83D]`),
/// 3. Safe fallback for [`VehicleClass::Road`] (`>= 2` seats),
/// 4. Non-road fallback from `seat_list + 0x02` (`last_occupied + 1`, since `byte[list + 2]`
///    is the highest occupied seat index per `0x050E1D80`, NOT total seat capacity).
///
/// Always ensures the resolved seat count is at least `occupied_bound` (clamped to `16`) so
/// an occupied seat beyond a stale/missing layout is never dropped.
#[inline]
pub const fn resolve_seat_count(
    engine_layout_seats: Option<u8>,
    model_info_seats: Option<u8>,
    seat_list_last_occupied: i8,
    class: VehicleClass,
) -> (u8, SeatCountSource) {
    let occupied_bound = if seat_list_last_occupied >= 0 {
        let idx = seat_list_last_occupied as u8;
        if idx >= 15 { 16 } else { idx + 1 }
    } else {
        0
    };

    if let Some(n) = engine_layout_seats
        && n >= 1
        && n <= 16
    {
        let total = if n > occupied_bound { n } else { occupied_bound };
        return (total, SeatCountSource::EngineLayout);
    }

    if let Some(n) = model_info_seats
        && n >= 1
        && n <= 16
    {
        let total = if n > occupied_bound { n } else { occupied_bound };
        return (total, SeatCountSource::ModelInfoLayout);
    }

    if matches!(class, VehicleClass::Road) {
        let total = if occupied_bound > 2 { occupied_bound } else { 2 };
        return (total, SeatCountSource::RoadFallback);
    }

    if occupied_bound > 0 {
        (occupied_bound, SeatCountSource::SeatListOccupied)
    } else {
        (0, SeatCountSource::Unknown)
    }
}

/// Pure helper that normalizes raw engine seat occupant slots into a
/// [`SeatOccupancy`] where logical seat `0` is ALWAYS the driver seat
/// (`driver_seat_raw` from `seat_list + 0x00`), fixing S4 Part A Rank 4!
pub fn normalize_seat_occupancy(
    driver_seat_raw: u8,
    raw_seat_count: u8,
    raw_occupants: &[Option<u64>],
) -> SeatOccupancy {
    normalize_seat_occupancy_with_source(
        driver_seat_raw,
        raw_seat_count,
        raw_occupants,
        SeatCountSource::Unknown,
    )
}

/// Like [`normalize_seat_occupancy`], recording the [`SeatCountSource`] provenance.
pub fn normalize_seat_occupancy_with_source(
    driver_seat_raw: u8,
    raw_seat_count: u8,
    raw_occupants: &[Option<u64>],
    seat_count_source: SeatCountSource,
) -> SeatOccupancy {
    let max_seats = raw_seat_count.min(16);
    let effective_driver = if max_seats > 0 && driver_seat_raw < max_seats {
        driver_seat_raw
    } else {
        0
    };
    let mut occ = SeatOccupancy {
        driver_seat_raw: effective_driver,
        max_seats,
        seat_count_source,
        driver: None,
        occupants: [None; 16],
    };
    let drv_idx = usize::from(effective_driver);
    if max_seats > 0 && drv_idx < usize::from(max_seats) && drv_idx < raw_occupants.len() {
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

/// Inverse of [`normalize_seat_occupancy`]: maps a normalized logical seat index
/// (`0` = driver/pilot, `1..=15` = passengers) back to the raw engine seat index
/// expected by `set_ped_into_vehicle_direct` / `warp_ped_into_vehicle`.
///
/// Out-of-range `driver_seat_raw >= 16` (e.g. `0xFF` from `-1i8`) is sanitized to `0`
/// so passenger seat `1` never accidentally maps onto raw seat `0`.
#[inline]
pub const fn logical_to_raw_seat(logical_seat: u8, driver_seat_raw: u8) -> i32 {
    let drv = if driver_seat_raw < 16 {
        driver_seat_raw
    } else {
        0
    };
    if logical_seat == 0 {
        drv as i32
    } else if drv == 0 || logical_seat > drv {
        logical_seat as i32
    } else {
        (logical_seat - 1) as i32
    }
}

/// Strictly maps a normalized passenger seat (`1..max_seats`) to its raw engine seat index.
///
/// Returns `None` if `logical_seat == 0`, if the vehicle has no passenger seats (`max_seats <= 1`),
/// if `logical_seat >= max_seats`, or if the mapped raw seat would ever equal the driver seat.
#[inline]
pub const fn passenger_logical_to_raw_seat(
    logical_seat: u8,
    driver_seat_raw: u8,
    max_seats: u8,
) -> Option<i32> {
    let limit = if max_seats > 16 { 16 } else { max_seats };
    if logical_seat == 0 || limit <= 1 || logical_seat >= limit {
        return None;
    }
    let drv = if driver_seat_raw < limit {
        driver_seat_raw
    } else {
        0
    };
    let raw = logical_to_raw_seat(logical_seat, drv);
    if raw < 0 || raw == drv as i32 || raw >= limit as i32 {
        return None;
    }
    Some(raw)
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

/// Queries the engine's authoritative `CVehicle::GetNumSeats(CVehicle*) -> u32` (`0x04DB6280`),
/// verified from `VEHICLE::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS` (`0x04A84370` -> `0x0213C8A0`)
/// and `VEHICLE::IS_VEHICLE_SEAT_FREE` (`0x04A8A720` -> `0x05E8BB50`).
fn read_vehicle_engine_num_seats(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh: u64,
) -> Option<u8> {
    let explicit = rvas.get("veh_get_num_seats");
    let fn_num_seats = resolve_rva(rvas, "veh_get_num_seats", RVA_VEH_GET_NUM_SEATS);
    if base == 0 || fn_num_seats == 0 || (veh as usize) < USER_MIN_ADDR {
        return None;
    }
    let Some(target) = base.checked_add(fn_num_seats) else {
        return None;
    };
    // When using the compiled-in 1.0.2.1 fallback RVA (not an explicit test/table entry),
    // verify `base` points to a live PE image (`MZ`) and the target code byte is mapped so
    // synthetic unit-test bases (e.g. `base = USER_MIN_ADDR`) never jump into unmapped memory.
    if explicit.is_none()
        && (veh_read::<u16>(base as usize) != Some(0x5A4D)
            || veh_read::<u8>(target as usize).is_none())
    {
        return None;
    }
    // SAFETY: verified lock-free, `scrThread`-free leaf chain `0x04DB6280(CVehicle*) -> u32`
    // (`0x04DB6280` -> `0x04DB62A0` -> `0x04DB62B0` -> `0x04DB6310`/`0x00562160` -> `[layout+0x83D]`).
    let get_num_seats: extern "system" fn(u64) -> u32 =
        unsafe { core::mem::transmute(target as usize) };
    let n = get_num_seats(veh);
    (1..=16).contains(&n).then_some(n as u8)
}

/// Pure memory fallback matching `0x00562160` + `0x04DB628E`:
/// for vehicle entities (`[veh + 0x30] == 2`), reads `[[veh + model_info] + 0xF8] + 0x08 + 0x83D`.
fn read_vehicle_model_info_num_seats(
    veh: u64,
    veh_slab: Option<&PoolSlab>,
    rvas: &RvaTable,
) -> Option<u8> {
    let veh_u = veh as usize;
    if veh_u < USER_MIN_ADDR {
        return None;
    }
    let ent_type = match veh_slab {
        Some(s) => s.read_field_in_entity::<u8>(veh_u, OFF_ENTITY_TYPE_BYTE as usize),
        None => veh_u
            .checked_add(OFF_ENTITY_TYPE_BYTE as usize)
            .and_then(veh_read::<u8>),
    }?;
    if ent_type != 2 {
        return None;
    }
    let mi_off = rvas.entity_model_info_off as usize;
    let mi = match veh_slab {
        Some(s) => s.read_field_in_entity::<u64>(veh_u, mi_off),
        None => veh_u.checked_add(mi_off).and_then(veh_read::<u64>),
    }? as usize;
    if mi < USER_MIN_ADDR {
        return None;
    }
    let layout_container = mi
        .checked_add(OFF_MODEL_INFO_SEAT_LAYOUT_PTR as usize)
        .and_then(veh_read::<u64>)? as usize;
    if layout_container < USER_MIN_ADDR {
        return None;
    }
    let n = layout_container
        .checked_add(8 + OFF_SEAT_LAYOUT_NUM_SEATS as usize)
        .and_then(veh_read::<u8>)?;
    (1..=16).contains(&n).then_some(n)
}

/// Reads real seat capacity and occupancy (all `0..=15` seats, normalized with `driver_seat`
/// from `seat_list + 0x00` mapped to logical seat `0`) using Tier 1 [`PoolSlab`] when
/// `ped_slab` is supplied, or Tier 2 [`veh_read`] otherwise.
///
/// Uses `CVehicle::GetNumSeats` (`0x04DB6280` -> `layout + 0x83D`) instead of `byte[list + 2]`
/// (which is the highest occupied seat index per `0x050E1D80`, NOT total seat count), with
/// `CModelInfo` layout read and Road (`>= 2` seats) fallback.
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
    let Some(driver_seat_byte) = veh_read::<i8>(list as usize) else {
        return SeatOccupancy::default();
    };
    let last_occupied = veh_read::<i8>((list + 2) as usize).unwrap_or(-1);

    let engine_seats = read_vehicle_engine_num_seats(gt, base, rvas, veh);
    let model_seats = if engine_seats.is_none() {
        read_vehicle_model_info_num_seats(veh, veh_slab, rvas)
    } else {
        None
    };
    let class = if engine_seats.is_none() && model_seats.is_none() {
        classify(veh, veh_slab, rvas)
    } else {
        VehicleClass::Other
    };
    let (seat_count, seat_count_source) =
        resolve_seat_count(engine_seats, model_seats, last_occupied, class);
    if seat_count == 0 {
        return SeatOccupancy {
            driver_seat_raw: 0,
            max_seats: 0,
            seat_count_source,
            driver: None,
            occupants: [None; 16],
        };
    }
    let driver_seat_raw = sanitize_driver_seat_raw(driver_seat_byte, seat_count);

    // If `last_occupied < 0` the seat list is empty, so skip ped-pool resolution while
    // still preserving the real `max_seats` and `seat_count_source`.
    if last_occupied < 0 {
        return SeatOccupancy {
            driver_seat_raw,
            max_seats: seat_count,
            seat_count_source,
            driver: None,
            occupants: [None; 16],
        };
    }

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
    // `CVehicleSeatList::GetPedInSeat` (`0x04DB6390`) indexes all `0..=15` fixed handle slots
    // directly (`0x1_FFFF` = empty) without gating on `byte[list + 2]`.
    let limit = usize::from(seat_count)
        .max(usize::from(driver_seat_raw).min(15) + 1)
        .min(16);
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

    normalize_seat_occupancy_with_source(
        driver_seat_raw,
        seat_count,
        &raw_occ[..limit],
        seat_count_source,
    )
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
    let brake_from_input = matches!(controls, VehicleControls::Driver(d) if d.brake > 0.05);
    if lights_raw.brake_light == Some(true) || brake_from_input {
        flags |= vflag::BRAKE_LIGHTS;
    }
    let indicators = opts
        .indicators_override
        .or_else(|| lights_raw.decode_indicators().map(IndicatorMode::to_left_right));
    if let Some((left, right)) = indicators {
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
            drl: Some(false),
            brake_light: Some(false),
            indicator_left: Some(false),
            indicator_right: Some(false),
            hazard: Some(false),
            active_mask: Some(0x20040),
            lock_mask: Some(0x200e0),
            flags61: Some(0x10),
            flags63: Some(0x00),
            entry_count: Some(16),
        };
        assert_eq!(
            raw.decode_with_reason(),
            (Some(true), Some(false), LightsDecodeReason::LiveLowBeam)
        );
        assert_eq!(raw.decode(), (Some(true), Some(false)));
        let diag = raw.format_diag(Some(true), Some(false));
        assert!(diag.contains("state60=0x42 (mode=2 dirty=1)"), "{diag}");
        assert!(diag.contains("low=1 high=0"), "{diag}");
        assert!(diag.contains("ind=off(0,0,0) brk=0"), "{diag}");
        assert!(diag.contains("mask20=0x20040 lock28=0x200e0"), "{diag}");
        assert!(diag.contains("reason=live_low_beam"), "{diag}");
        assert!(diag.contains("entries=16 reason=live_low_beam -> lights=1 high=0"), "{diag}");
    }

    #[test]
    fn decode_headlights_matches_all_session_log_vectors() {
        // 1. Freshly spawned car still streaming light entries (0x10012 @ 00:12:24.745):
        //    state60=0xc0 (mode=0, init+dirty) low=0 high=0 entries=0 -> OFF (auto_off)
        let streaming_init = VehicleLightsRaw {
            state_byte: Some(0xc0),
            low_beam: Some(false),
            high_beam: Some(false),
            active_mask: Some(0),
            lock_mask: Some(0),
            flags61: Some(0x20),
            flags63: Some(0x00),
            entry_count: Some(0),
            ..VehicleLightsRaw::default()
        };
        assert_eq!(
            streaming_init.decode_with_reason(),
            (Some(false), Some(false), LightsDecodeReason::AutoOff)
        );

        // 2. Daytime AUTO with DRL only (0x10001: state60=0x00 mode=0 low=0 mask20=0x20):
        //    DRL does NOT count as headlights ON!
        let day_auto_drl = VehicleLightsRaw {
            state_byte: Some(0x00),
            low_beam: Some(false),
            high_beam: Some(false),
            drl: Some(true),
            active_mask: Some(0x20),
            lock_mask: Some(0),
            flags61: Some(0x10),
            flags63: Some(0x10),
            entry_count: Some(19),
            ..VehicleLightsRaw::default()
        };
        assert_eq!(
            day_auto_drl.decode_with_reason(),
            (Some(false), Some(false), LightsDecodeReason::AutoDayDrl)
        );

        // 3. Nighttime / tunnel AUTO (0x40001 @ 22:59:19.635 & 0x50001 @ 21:09:24.661):
        //    state60=0x00 (mode=0) low=1 high=0 mask20=0x20040 -> ON (auto_low_beam)!
        let night_auto = VehicleLightsRaw {
            state_byte: Some(0x00),
            low_beam: Some(true),
            high_beam: Some(false),
            active_mask: Some(0x20040),
            lock_mask: Some(0),
            flags61: Some(0x10),
            flags63: Some(0x00),
            entry_count: Some(18),
            ..VehicleLightsRaw::default()
        };
        assert_eq!(
            night_auto.decode_with_reason(),
            (Some(true), Some(false), LightsDecodeReason::AutoLowBeam)
        );

        // 4. Manual OFF clean (0x10012 @ 00:12:57.419): state60=0x01 (mode=1) low=0 high=0 -> OFF
        let manual_off = VehicleLightsRaw {
            state_byte: Some(0x01),
            low_beam: Some(false),
            high_beam: Some(false),
            active_mask: Some(0),
            lock_mask: Some(0),
            flags61: Some(0x10),
            flags63: Some(0x10),
            entry_count: Some(20),
            ..VehicleLightsRaw::default()
        };
        assert_eq!(
            manual_off.decode_with_reason(),
            (Some(false), Some(false), LightsDecodeReason::ModeOff)
        );

        // 5. Manual OFF with dirty bit 0x40 set (0x10012 @ 00:12:58.904):
        //    state60=0x41 (mode=1, dirty=1) low=0 high=0 -> OFF (mode_off_dirty)!
        //    Bit 0x40 is the light-dirty flush bit (0x0006CDFA / 0x04EC1252), NEVER lights ON.
        let manual_off_dirty = VehicleLightsRaw {
            state_byte: Some(0x41),
            ..manual_off
        };
        assert_eq!(manual_off_dirty.dirty_bit(), Some(true));
        assert_eq!(
            manual_off_dirty.decode_with_reason(),
            (Some(false), Some(false), LightsDecodeReason::ModeOffDirty)
        );

        // 6. Manual OFF while braking (0x10012 @ 00:13:01.199): mask20=0x100 (brake light)
        let manual_off_braking = VehicleLightsRaw {
            brake_light: Some(true),
            active_mask: Some(0x100),
            ..manual_off
        };
        assert_eq!(
            manual_off_braking.decode_with_reason(),
            (Some(false), Some(false), LightsDecodeReason::ModeOff)
        );

        // 7. Manual LOW BEAMS ON (0x50001 @ 21:08:40.270 & 0x10008 @ 22:40:52.543):
        //    state60=0x02 / 0x42 (mode=2) low=1 high=0 mask20=0x20040 -> ON (live_low_beam)
        for s60 in [0x02u8, 0x42] {
            let manual_low = VehicleLightsRaw {
                state_byte: Some(s60),
                low_beam: Some(true),
                high_beam: Some(false),
                active_mask: Some(0x20040),
                lock_mask: Some(0),
                flags61: Some(0x10),
                flags63: Some(0x10),
                entry_count: Some(19),
                ..VehicleLightsRaw::default()
            };
            assert_eq!(
                manual_low.decode_with_reason(),
                (Some(true), Some(false), LightsDecodeReason::LiveLowBeam)
            );
        }

        // 8. Forced HIGH BEAMS ON copy readback (0x10001 @ 21:01:22.009):
        //    state60=0x42 (mode=2) low=1 high=1 mask20=0x200c0 lock28=0x200e0 -> BOTH ON
        let copy_high = VehicleLightsRaw {
            state_byte: Some(0x42),
            low_beam: Some(true),
            high_beam: Some(true),
            active_mask: Some(0x200c0),
            lock_mask: Some(0x200e0),
            flags61: Some(0x10),
            flags63: Some(0x00),
            entry_count: Some(16),
            ..VehicleLightsRaw::default()
        };
        assert_eq!(
            copy_high.decode_with_reason(),
            (Some(true), Some(true), LightsDecodeReason::LiveHighBeam)
        );

        // 9. Freshly spawned vehicle with mode=2 before light entries finish streaming (0x10003 @ 21:08:48.024):
        //    state60=0x02 (mode=2) low=0 high=0 entries=0 -> ModeOnStreaming, entries_ready() == false!
        let mode2_streaming = VehicleLightsRaw {
            state_byte: Some(0x02),
            low_beam: Some(false),
            high_beam: Some(false),
            active_mask: Some(0),
            lock_mask: Some(0),
            flags61: Some(0x00),
            flags63: Some(0x00),
            entry_count: Some(0),
            ..VehicleLightsRaw::default()
        };
        assert!(!mode2_streaming.entries_ready());
        assert_eq!(
            mode2_streaming.decode_with_reason(),
            (Some(true), Some(false), LightsDecodeReason::ModeOnStreaming)
        );
    }

    #[test]
    fn decode_indicators_maps_left_right_and_hazard_channels() {
        assert_eq!(decode_indicators(None, None, None), None);
        assert_eq!(
            decode_indicators(Some(false), Some(false), Some(false)),
            Some(IndicatorMode::Off)
        );
        assert_eq!(
            decode_indicators(Some(true), Some(false), Some(false)),
            Some(IndicatorMode::Left)
        );
        assert_eq!(
            decode_indicators(Some(false), Some(true), Some(false)),
            Some(IndicatorMode::Right)
        );
        // Dedicated engine hazard channel (0x45497C0D) decodes to Hazard (sets both wire bits!)
        assert_eq!(
            decode_indicators(Some(false), Some(false), Some(true)),
            Some(IndicatorMode::Hazard)
        );
        // Both individual bits set also decodes to Hazard
        assert_eq!(
            decode_indicators(Some(true), Some(true), Some(false)),
            Some(IndicatorMode::Hazard)
        );
        // Roundtrip with wire flags
        for mode in [
            IndicatorMode::Off,
            IndicatorMode::Left,
            IndicatorMode::Right,
            IndicatorMode::Hazard,
        ] {
            let (l, r) = mode.to_left_right();
            assert_eq!(IndicatorMode::from_left_right(l, r), mode);
            let mut fl = 0u16;
            if l {
                fl |= vflag::INDICATOR_LEFT;
            }
            if r {
                fl |= vflag::INDICATOR_RIGHT;
            }
            assert_eq!(IndicatorMode::from_flags(fl), mode);
        }
    }

    #[test]
    fn decode_doors_open_thresholds_and_sanitizes_all_six_doors() {
        // All closed or at/below threshold (0.05) -> 0
        assert_eq!(decode_doors_open([0.0, 0.05, -0.1, f32::NAN, f32::INFINITY, 0.049]), 0);
        // Each individual door above threshold maps to its exact vdoor bit
        for d in 0..6usize {
            let mut r = [0.0f32; 6];
            r[d] = 0.06;
            assert_eq!(decode_doors_open(r), vdoor::bit(d as u8));
        }
        // Combined open doors: driver (0), hood (4), trunk (5)
        assert_eq!(
            decode_doors_open([0.85, 0.0, 0.02, 0.0, 1.0, 0.4]),
            vdoor::FRONT_LEFT | vdoor::HOOD | vdoor::TRUNK
        );
        // All 6 open -> STANDARD_MASK (0x3F)
        assert_eq!(decode_doors_open([1.0; 6]), vdoor::STANDARD_MASK);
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

        // `logical_to_raw_seat` is the exact inverse of `normalize_seat_occupancy`:
        assert_eq!(logical_to_raw_seat(0, 2), 2);
        assert_eq!(logical_to_raw_seat(1, 2), 0);
        assert_eq!(logical_to_raw_seat(2, 2), 1);
        assert_eq!(logical_to_raw_seat(3, 2), 3);
        assert_eq!(logical_to_raw_seat(7, 2), 7);
        assert_eq!(logical_to_raw_seat(14, 2), 14);
        assert_eq!(logical_to_raw_seat(0, 0), 0);
        assert_eq!(logical_to_raw_seat(1, 0), 1);
        assert_eq!(logical_to_raw_seat(3, 0), 3);

        // `first_free_passenger_seat`: seat 1 is occupied (raw 0), so seat 2 (raw 1) is first free.
        assert_eq!(occ.first_free_passenger_seat(), Some(2));
        // 1-seater vehicle has no passenger seats.
        let one_seater = normalize_seat_occupancy(0, 1, &[Some(0x1000)]);
        assert_eq!(one_seater.first_free_passenger_seat(), None);
        // Full 2-seater returns None.
        let full_two = normalize_seat_occupancy(0, 2, &[Some(0x1000), Some(0x2000)]);
        assert_eq!(full_two.first_free_passenger_seat(), None);
        assert_eq!(full_two.first_free_passenger_seat_raw(), None);
    }

    #[test]
    fn passenger_seat_mapping_sanitizes_invalid_driver_seat_and_never_returns_driver_seat() {
        // Corrupt/uninitialized `-1i8` (`0xFF`) or out-of-range driver_seat_raw MUST NOT
        // shift seat 0 or map passenger seat 1 onto raw seat 0!
        assert_eq!(sanitize_driver_seat_raw(-1, 4), 0);
        assert_eq!(sanitize_driver_seat_raw(4, 4), 0);
        assert_eq!(sanitize_driver_seat_raw(16, 16), 0);
        assert_eq!(sanitize_driver_seat_raw(0, 4), 0);
        assert_eq!(sanitize_driver_seat_raw(2, 4), 2);
        assert_eq!(sanitize_driver_seat_raw(2, 0), 0);

        let driver_ped = 0xDEAD_0001u64;
        let corrupt = normalize_seat_occupancy(0xFF, 4, &[Some(driver_ped), None, None, None]);
        assert_eq!(corrupt.driver_seat_raw, 0);
        assert_eq!(corrupt.driver, Some(driver_ped));
        assert_eq!(corrupt.seat_of_ped(driver_ped), Some(0));
        assert_eq!(corrupt.first_free_passenger_seat(), Some(1));
        assert_eq!(corrupt.first_free_passenger_seat_raw(), Some((1, 1)));
        assert_eq!(logical_to_raw_seat(1, 0xFF), 1);

        // `passenger_logical_to_raw_seat` rejects logical seat 0 and out-of-range seats,
        // and never returns the effective raw driver seat for any `(driver_seat_raw, max_seats)`.
        for max_seats in 0..=16u8 {
            for driver_raw in [0u8, 1, 2, 3, 7, 15, 16, 0xFF] {
                assert_eq!(passenger_logical_to_raw_seat(0, driver_raw, max_seats), None);
                let eff_drv = if max_seats > 0 && driver_raw < max_seats {
                    driver_raw
                } else {
                    0
                };
                for logical in 1..=16u8 {
                    let res = passenger_logical_to_raw_seat(logical, driver_raw, max_seats);
                    if max_seats <= 1 || logical >= max_seats {
                        assert_eq!(res, None);
                    } else {
                        let raw = res.expect("valid passenger seat must map to raw seat");
                        assert_ne!(
                            raw,
                            i32::from(eff_drv),
                            "passenger logical={logical} must never map to driver raw={eff_drv} (max={max_seats})"
                        );
                        assert!((0..i32::from(max_seats)).contains(&raw));
                    }
                }
            }
        }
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

    #[test]
    fn resolve_seat_count_prefers_engine_and_model_layout_over_last_occupied_with_road_fallback() {
        // Beta 8 regression: only driver seated (`last_occupied == 0`) in a 4-seat sedan.
        // Previously computed `0 + 1 = 1` and skipped passenger entry!
        let (n, src) = resolve_seat_count(Some(4), None, 0, VehicleClass::Road);
        assert_eq!(n, 4);
        assert_eq!(src, SeatCountSource::EngineLayout);
        let occ = normalize_seat_occupancy_with_source(
            0,
            n,
            &[Some(0x1000_35900), None, None, None],
            src,
        );
        assert_eq!(occ.max_seats, 4);
        assert_eq!(occ.seat_count_source, SeatCountSource::EngineLayout);
        assert_eq!(occ.first_free_passenger_seat_raw(), Some((1, 1)));

        // Empty 2-seat coupe (`last_occupied == -1`) still reports real 2 seats.
        assert_eq!(
            resolve_seat_count(Some(2), None, -1, VehicleClass::Road),
            (2, SeatCountSource::EngineLayout)
        );

        // Genuine 1-seater (e.g. forklift / fighter jet) reported by engine layout -> 1 seat.
        assert_eq!(
            resolve_seat_count(Some(1), None, 0, VehicleClass::Road),
            (1, SeatCountSource::EngineLayout)
        );

        // Engine layout unavailable (0 / None), model info layout available -> ModelInfoLayout.
        assert_eq!(
            resolve_seat_count(None, Some(4), 0, VehicleClass::Road),
            (4, SeatCountSource::ModelInfoLayout)
        );
        assert_eq!(
            resolve_seat_count(Some(0), Some(2), 0, VehicleClass::Bike),
            (2, SeatCountSource::ModelInfoLayout)
        );

        // Both layouts unreadable on a Road car -> safe RoadFallback >= 2 seats!
        assert_eq!(
            resolve_seat_count(None, None, 0, VehicleClass::Road),
            (2, SeatCountSource::RoadFallback)
        );
        assert_eq!(
            resolve_seat_count(None, None, -1, VehicleClass::Road),
            (2, SeatCountSource::RoadFallback)
        );
        // Occupied index beyond 1 expands RoadFallback cleanly.
        assert_eq!(
            resolve_seat_count(None, None, 3, VehicleClass::Road),
            (4, SeatCountSource::RoadFallback)
        );

        // Non-road classes with unreadable layouts fall back to occupied bound or Unknown.
        assert_eq!(
            resolve_seat_count(None, None, 0, VehicleClass::Plane),
            (1, SeatCountSource::SeatListOccupied)
        );
        assert_eq!(
            resolve_seat_count(None, None, -1, VehicleClass::Boat),
            (0, SeatCountSource::Unknown)
        );

        // Out-of-range layout byte (> 16) is rejected and falls through cleanly.
        assert_eq!(
            resolve_seat_count(Some(99), Some(6), 0, VehicleClass::Heli),
            (6, SeatCountSource::ModelInfoLayout)
        );
        // Occupied seat beyond layout count is never dropped (clamped to 16).
        assert_eq!(
            resolve_seat_count(Some(2), None, 3, VehicleClass::Road),
            (4, SeatCountSource::EngineLayout)
        );
    }
}
