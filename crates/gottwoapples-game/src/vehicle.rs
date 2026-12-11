//! Game-access layer for vehicle & aircraft synchronization in GotTwoApples MP.
//!
//! Provides the five core building blocks on top of zero-syscall Tier 1/2 reads
//! (`crate::mem`, `crate::pools`, `crate::entity`):
//! 1. [`classify`] (`classify_raw`, [`vehicle_is_road_class_safe`]): safe
//!    classification into [`VehicleClass`] (`Road | Bike | Boat | Heli | Plane | Other`,
//!    defaulting to [`VehicleClass::Other`]).
//! 2. [`read_vehicle`]: full transform + quaternion, engine linear & angular
//!    velocity (no finite differences), class-gated controls (`DriverInputs` for
//!    `Road | Bike`; `AircraftControls` for `Heli | Plane` only when verified),
//!    lights/siren/horn/doors/damage/looks, and normalized 16-seat occupancy.
//! 3. [`spawn_vehicle_copy`] & [`release_vehicle_copy`]: async
//!    `submit_vehicle_create` (`0x04ABE250`) with full diagnostics on any
//!    `out_status != 5`, guaranteed `spawn_cheat_vehicle` (`0x03011D30`) fallback
//!    for [`SpawnPurpose::Player`], zero cooldown lockout when request building
//!    fails, and leak-free mission-vehicle release.
//! 4. [`apply_vehicle`]: projective velocity blending using remote
//!    `pos`/`rot`/`lin_vel`/`ang_vel`/`send_timestamp_ms`, speed-scaled snap
//!    threshold `max(6 m, speed * 0.3 s)`, speed-scaled correction cap, full 3D
//!    quaternion SLERP for aircraft, strict `Road | Bike` gating on `carinput`
//!    and the 60-frame `veh_set_ci_enabled_h` fallback.
//! 5. [`copy_to_live_ai`]: S4 Part C Recipe 1 handoff turning a vehicle copy
//!    (and driver) into live autonomous GTA AI without despawning.

pub mod ai;
pub mod apply;
pub mod math;
pub mod read;
pub mod spawn;

use crate::entity::{EntityTransform, GameThread};
use crate::mem::{PoolSlab, USER_MIN_ADDR, veh_read};
use crate::rva::RvaTable;

// Re-export primary public API at `gottwoapples_game::vehicle::*`.
pub use ai::{
    AI_DRIVING_STYLE_NORMAL, AI_WANDER_MAX_SPEED_MPS, AI_WANDER_MIN_SPEED_MPS, AiHandoffPlan,
    AiHandoffResult, CopyToAiOptions, PARKED_SPEED_THRESHOLD_MPS, copy_to_live_ai,
    plan_ai_handoff, resolve_driver_seat_idx,
};
pub use apply::{
    ApplyVehicleOptions, ApplyVehicleReport, CI_ENABLE_FALLBACK_FRAMES, CI_READBACK_TOLERANCE,
    CarInputState, CarStatusApplied, DoorApply, DoorChanges, Edge, HornAction, HornRelay,
    IndicatorApply, ReassertEdge, STATUS_DOOR_CHECK_MS, STATUS_HOLD_CHECK_MS,
    STATUS_REASSERT_MAX_TRIES, STATUS_REASSERT_MS, SirenApply, StatusApplyReport,
    VehicleCopyState, VehicleLooksApplyOutcome, VehicleLooksApplyReport, VehicleLooksFitPlan,
    apply_vehicle, apply_vehicle_door_latch, apply_vehicle_doors_mask, apply_vehicle_doors_mask_ex,
    apply_vehicle_light_channels, apply_vehicle_looks, apply_vehicle_looks_detailed,
    apply_vehicle_status, is_vehicle_model_loaded, plan_vehicle_looks_fit,
    should_apply_aircraft_controls, should_apply_driver_inputs, should_run_ci_readback_enable,
    write_aircraft_controls, write_driver_inputs, write_neutral_car_inputs,
};
pub use math::{
    BlendConfig, BlendedMotion, MAX_EXTRAPOLATE_S, MIN_SNAP_THRESHOLD_M, MotionCommand,
    QUAT_IDENTITY, SNAP_THRESHOLD_SPEED_FACTOR, basis_from_quat, compute_vehicle_blend,
    correction_cap_mps, heading_deg_from_quat, heading_rad_from_quat, normalize_quat,
    project_remote_pose, projective_velocity_blend, quat_angle_deg, quat_from_basis,
    quat_from_heading_deg, quat_integrate_ang_vel, quat_mul, slerp, snap_threshold, vec3_dist,
    vec3_len, yaw_diff_deg,
};
pub use read::{
    CiKeyDefInfo, ReadVehicleOptions, decode_doors_open, decode_headlights,
    decode_headlights_with_reason, decode_indicators, fetch_ci_float, logical_to_raw_seat,
    normalize_seat_occupancy, normalize_seat_occupancy_with_source, passenger_logical_to_raw_seat,
    probe_aircraft_ci_defs, read_aircraft_controls_from_comp, read_angular_velocity_with_handle,
    read_car_parts_with_handle, read_ci_key_def, read_driver_inputs_from_comp,
    read_lights_state_channel, read_vehicle, read_vehicle_doors_with_handle,
    read_vehicle_lights_raw, read_vehicle_looks, read_vehicle_seats, resolve_ped_handle_in_slab,
    resolve_seat_count, sanitize_driver_seat_raw, siren_state_of,
};
pub use spawn::{
    ASYNC_VEH_MAX_INFLIGHT, ASYNC_VEH_TIMEOUT, AsyncSubmitOutcome, DestroyVerdict, ReleaseOptions,
    ReleaseResult, SpawnCompletion, SpawnDecision, SpawnDiagnostics, SpawnPath, SpawnPurpose,
    SpawnResult, VehicleCreateRequest, VehicleSpawner, build_vehicle_create_request,
    call_damage_proof, clear_vehicle_exclusive_drivers, collect_spawn_diagnostics,
    decide_spawn_action, destroy_vehicle_checked, encode_entity_pop_flags, read_entity_pop,
    read_vehicle_exclusive_driver_raw, release_vehicle_copy, set_vehicle_exclusive_driver,
    spawn_vehicle_copy, unlock_vehicle_copy_keep_exclusive_driver, unlock_vehicle_copy_safe,
    veh_id_names_slot, warp_ped_into_passenger_seat_raw, warp_ped_into_vehicle_seat_raw,
    write_entity_pop,
};

// ---------------------------------------------------------------------------
// Verified 1.0.2.1 (`game_scarlett_master.exe`) RVA & offset constants
// Read at runtime via `resolve_rva(rvas, "key", CONST)` so `config/rvas.json`
// does not need editing and explicit `"0x0"` overrides are respected.
// ---------------------------------------------------------------------------

// Globals (verified in `config/rvas.json` schema v28)
/// `cheat_vehicle_handle` global (`config/rvas.json:18`, `src/hook.rs:12782`).
pub const RVA_CHEAT_VEHICLE_HANDLE: u64 = 0x06A9_3230;

// Struct offsets (verified in `config/rvas.json` schema v28 & `src/trainer.rs:2672-2678`)
/// `CVehicle + 0xFA` class byte (`<= 6` road, `>= 7` watercraft/aircraft; `config/rvas.json:282`, `carinput/NOTES.md` §2).
pub const OFF_VEH_CLASS_BYTE: u64 = 0xFA;
/// `CVehicleModelInfo + 0x1DC` `VehicleType` byte (`config/rvas.json:269`, `src/hook.rs:17221`).
pub const OFF_MODEL_INFO_VEH_TYPE: u64 = 0x1DC;
/// `CVehicleFuelComp + 0x10` flags byte; bit 2 (`0x04`) = engine running (`src/hook.rs:2951`).
pub const OFF_VEH_ENGINE_RUNNING: u64 = 0x10;
pub const VEH_ENGINE_RUNNING_BIT: u8 = 0x04;
/// `CVehicleDoorLockComp` (`CVehicleLightsComponent`, `0x04E9DBE0`) `+ 0x20`:
/// live 64-bit active light-channel bitmask (read by `VEHICLE::_GET_LIGHTS_STATE` via `0x0006BD00` -> `0x04EC39F0`).
pub const OFF_VEH_LIGHTS_MASK: u64 = 0x20;
/// `CVehicleLightsComponent + 0x28`: 64-bit script/override locked light-channel bitmask
/// (read by `VEHICLE::_GET_LIGHTS_FLAG` `0x010DBDA0`; bits set here block non-override AI/auto writers).
pub const OFF_VEH_LIGHTS_LOCK: u64 = 0x28;
/// `CVehicleLightsComponent + 0x60`: bits `0..2` headlight switch mode (`0=auto, 1=off, 2=on, 3=special`),
/// bits `3..5` siren (`0..=5`), bit `6` (`0x40`) light-dirty flush flag (set on channel write `0x0006CDFA`,
/// cleared on flush `0x04EC1252`), bit `7` (`0x80`) stream-in init flag (`0x04EC1519`).
pub const OFF_VEH_LIGHT_STATE: u64 = 0x60;
/// `CVehicleLightsComponent + 0x6C`: streamed light-entry count (`0` until light entries finish streaming).
pub const OFF_VEH_LIGHTS_ENTRY_COUNT: u64 = 0x6C;
pub const VEH_SIREN_BITS: u8 = 0x38;
/// Bit 6 (`0x40`) of `CVehicleLightsComponent + 0x60`: light-dirty flush flag (NOT a player toggle).
pub const VEH_LIGHT_DIRTY_BIT: u8 = 0x40;
/// Bit 7 (`0x80`) of `CVehicleLightsComponent + 0x60`: stream-in init flag (`or [comp+0x60], 0xC0`).
pub const VEH_LIGHT_INIT_BIT: u8 = 0x80;
/// `CVehicleEngineComp + 0x278`: 36-byte vehicle options/damage buffer (`_SET_VEHICLE_DAMAGE_ENABLED` `0x04A9E550`;
/// NOT headlights — retained only for legacy `apply_vehicle_light_channels` API compatibility).
pub const OFF_VEH_LIGHT_REQUEST: u64 = 0x278;
/// `CI comp + 0x1C` current value count, `+ 0x20` pointer to 16-byte entries (`carinput/NOTES.md` §2).
pub const OFF_CI_VALUES_COUNT: u64 = 0x1C;
pub const OFF_CI_VALUES_PTR: u64 = 0x20;
/// `CI comp + 0x148` cached steering wheel angle in radians (`carinput/NOTES.md` §2).
pub const OFF_CI_WHEEL_ANGLE: u64 = 0x148;
/// Door lock / seat manager / variation offsets (`config/rvas.json:297-298, 347-357`).
pub const OFF_VEH_DOOR_LOCK_BITSET: u64 = 0x20;
pub const OFF_VEH_DOOR_LOCK_OVERRIDE: u64 = 0x28;
pub const OFF_VEH_DOOR_LOCK_FLAGS: u64 = 0x60;
pub const OFF_VEH_DOOR_LOCK_FLAGS61: u64 = 0x61;
pub const OFF_VEH_DOOR_LOCK_FLAGS63: u64 = 0x63;
pub const OFF_VEH_SEAT_MGR_FLAGS10: u64 = 0x10;
pub const OFF_VEH_SEAT_MGR_FLAGS14: u64 = 0x14;
pub const OFF_VEH_SEAT_MGR_BLOCK_ENTRY: u64 = 0x41;
/// `CVehicleSeatManager + 0xF30`: 2×`u32` exclusive-driver ped-pool handle slots
/// (`0x1_FFFF` = empty; `config/rvas.json` `veh_seat_mgr_excl_driver_off`, verified via
/// `SET_VEHICLE_EXCLUSIVE_DRIVER` `0x04119B20`, `CLEAR_VEHICLE_EXCLUSIVE_DRIVERS` `0x04119BC0`,
/// and `CTaskEnterVehicle` `0x03851309` -> `0x0411B0F0`).
pub const OFF_VEH_SEAT_MGR_EXCL_DRIVER: u64 = 0xF30;
pub const OFF_VEH_SEAT_MGR_LOCK: u64 = 0xF4C;
/// `CVehicleModelInfo + 0xF8`: pointer to seat-layout container (`+0x08` = `CVehicleLayoutInfo*`
/// for vehicle entity type `2`; verified from `0x00562160` called by `CVehicle::GetNumSeats` `0x04DB6280`).
pub const OFF_MODEL_INFO_SEAT_LAYOUT_PTR: u64 = 0xF8;
/// `CVehicleLayoutInfo + 0x83D`: `u8` total seat count (verified from `0x04DB628E`:
/// `movzx eax, byte ptr [rax + 0x83d]`, called by `GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS`
/// `0x04A84370` -> `0x0213C8A0` and `IS_VEHICLE_SEAT_FREE` `0x04A8A720` -> `0x05E8BB50`).
pub const OFF_SEAT_LAYOUT_NUM_SEATS: u64 = 0x83D;
/// `CEntity + 0x30`: entity type byte (`2` = `CVehicle`, verified in `0x04DB62B6` & `0x00562160`).
pub const OFF_ENTITY_TYPE_BYTE: u64 = 0x30;
pub const OFF_VEH_VAR_COMP_FLAGS: u64 = 0x10;
pub const OFF_VEH_ENTRY_STATE: u64 = 0xE8;
/// Vehicle mod component field offsets (`src/trainer.rs:2672-2678`).
pub const OFF_VEH_MOD_COMP_KIT: u64 = 0x2E0;
pub const OFF_VEH_MOD_COMP_PRESET: u64 = 0x2E4;
pub const OFF_VEH_MOD_COMP_COUNT: u64 = 0x304;
pub const OFF_VEH_MOD_COMP_ARR: u64 = 0x308;
pub const OFF_VEH_MOD_ITEM_HASH: u64 = 0x20;
pub const OFF_VEH_MOD_ITEM_DEF: u64 = 0x10;
pub const OFF_VEH_MOD_DEF_SLOT: u64 = 0x0C;

// Functions (verified in `config/rvas.json` schema v28, `carinput/NOTES.md`, & `s4-aircraft-anim-ai.md`)
/// `submit_vehicle_create` (`config/rvas.json:1065`, S4 A.3).
pub const RVA_SUBMIT_VEHICLE_CREATE: u64 = 0x04AB_E250;
/// `spawn_cheat_vehicle` (`config/rvas.json:524`, S4 A.4 Rank 1).
pub const RVA_SPAWN_CHEAT_VEHICLE: u64 = 0x0301_1D30;
/// `get_entity_from_handle` (`config/rvas.json:534`).
pub const RVA_GET_ENTITY_FROM_HANDLE: u64 = 0x04DD_0BD0;
/// `get_model_id_from_hash64` (`config/rvas.json:491`).
pub const RVA_GET_MODEL_ID_FROM_HASH64: u64 = 0x000B_F810;
/// `request_model_by_id` (`config/rvas.json:550`).
pub const RVA_REQUEST_MODEL_BY_ID: u64 = 0x03B2_5440;
/// `has_model_loaded` (`config/rvas.json:551`).
pub const RVA_HAS_MODEL_LOADED: u64 = 0x03B2_54C0;
/// `is_model_loaded_by_id` (`(u32 fw_model_id) -> u8`, `config/rvas.json:746`).
pub const RVA_IS_MODEL_LOADED_BY_ID: u64 = 0x005F_30E0;
/// `release_model_request` (`config/rvas.json:552`).
pub const RVA_RELEASE_MODEL_REQUEST: u64 = 0x052D_56F0;
/// `get_veh_dirt_comp` (`(u32 entity_id) -> CVehicleDirtComp*`, `config/rvas.json:592`).
pub const RVA_GET_VEH_DIRT_COMP: u64 = 0x04EC_8C40;
/// `set_veh_dirt_level` (`(comp, f32 0..1, 2, 0, 1u8, 0u64)`, `config/rvas.json:593`).
pub const RVA_SET_VEH_DIRT_LEVEL: u64 = 0x0096_7B90;
/// `destroy_entity` (`config/rvas.json:549`).
pub const RVA_DESTROY_ENTITY: u64 = 0x009E_A7E0;
/// `veh_delete_record` (`config/rvas.json:1022`, `src/coop/removal.rs:39`).
pub const RVA_VEH_DELETE_RECORD: u64 = 0x04DB_6340;
/// `get_veh_fuel_comp` (`config/rvas.json:619`).
pub const RVA_GET_VEH_FUEL_COMP: u64 = 0x0505_72A0;
/// `get_veh_door_lock_comp` (`config/rvas.json:808`).
pub const RVA_GET_VEH_DOOR_LOCK_COMP: u64 = 0x04E9_DBE0;
/// `get_veh_engine_comp` (`config/rvas.json:598`).
pub const RVA_GET_VEH_ENGINE_COMP: u64 = 0x04DB_7A10;
/// `get_veh_seat_mgr` (`config/rvas.json:723`).
pub const RVA_GET_VEH_SEAT_MGR: u64 = 0x04EB_3780;
/// `get_veh_mod_comp` (`config/rvas.json:957`).
pub const RVA_GET_VEH_MOD_COMP: u64 = 0x04E6_8150;
/// `get_veh_variation_comp_fast` (`config/rvas.json:782`).
pub const RVA_GET_VEH_VARIATION_COMP_FAST: u64 = 0x04E2_4670;
/// `veh_parked_comp` (`config/rvas.json:1012`).
pub const RVA_VEH_PARKED_COMP: u64 = 0x04EB_34D0;
/// `veh_steer_comp` — ECS vehicle control-input component slot `0x0C` (`config/rvas.json:967`, `carinput/NOTES.md` §2).
pub const RVA_VEH_STEER_COMP: u64 = 0x04EC_2D10;
/// `veh_get_steering_from_comp` (`config/rvas.json:968`, `carinput/NOTES.md` §7).
pub const RVA_VEH_GET_STEERING_FROM_COMP: u64 = 0x0549_43E0;
/// `veh_get_throttle_from_comp` (`config/rvas.json:980`, `carinput/NOTES.md` §7).
pub const RVA_VEH_GET_THROTTLE_FROM_COMP: u64 = 0x04EC_2D60;
/// `veh_get_brake_from_comp` (`config/rvas.json:981`, `carinput/NOTES.md` §7).
pub const RVA_VEH_GET_BRAKE_FROM_COMP: u64 = 0x04EC_2F00;
/// `veh_get_handbrake_from_comp` (`config/rvas.json:982`, `carinput/NOTES.md` §7).
pub const RVA_VEH_GET_HANDBRAKE_FROM_COMP: u64 = 0x04FC_F9D0;
/// `veh_ci_store` (`config/rvas.json:976`, `carinput/NOTES.md` §3).
pub const RVA_VEH_CI_STORE: u64 = 0x0163_1990;
/// `veh_ci_fetch` (`config/rvas.json:978`, `carinput/NOTES.md` §7).
pub const RVA_VEH_CI_FETCH: u64 = 0x04EC_2DA0;
/// `veh_ci_def_of` (`config/rvas.json:979`, `carinput/NOTES.md` §2).
pub const RVA_VEH_CI_DEF_OF: u64 = 0x04EC_2F60;
/// `veh_set_ci_float_h` (`config/rvas.json:983`, `carinput/NOTES.md` §9).
pub const RVA_VEH_SET_CI_FLOAT_H: u64 = 0x05D9_6B10;
/// `veh_set_ci_enabled_h` (`config/rvas.json:984`, `carinput/NOTES.md` §9 — Road/Bike ONLY!).
pub const RVA_VEH_SET_CI_ENABLED_H: u64 = 0x0382_6C90;
/// `veh_keep_engine_on_abandoned_h` (`config/rvas.json:988`, `carinput/NOTES.md` §9).
pub const RVA_VEH_KEEP_ENGINE_ON_ABANDONED_H: u64 = 0x04A9_CF60;
/// `veh_set_handbrake_h` (`config/rvas.json:987`, `carinput/NOTES.md` §9).
pub const RVA_VEH_SET_HANDBRAKE_H: u64 = 0x05E8_B6B0;
/// `veh_set_engine_on_h` (`config/rvas.json:963`).
pub const RVA_VEH_SET_ENGINE_ON_H: u64 = 0x01B8_A8E0;
/// `veh_set_siren_h` (`config/rvas.json:964`).
pub const RVA_VEH_SET_SIREN_H: u64 = 0x04A9_C510;
/// `veh_set_emergency_siren_state_h` (`config/rvas.json:992`).
pub const RVA_VEH_SET_EMERGENCY_SIREN_STATE_H: u64 = 0x04AA_26A0;
/// `veh_set_siren_no_driver_h` (`config/rvas.json:993`).
pub const RVA_VEH_SET_SIREN_NO_DRIVER_H: u64 = 0x05E8_F9C0;
/// `veh_play_horn_for_duration_h` (`config/rvas.json:965`).
pub const RVA_VEH_PLAY_HORN_FOR_DURATION_H: u64 = 0x04AA_5940;
/// `veh_stop_horn_h` (`config/rvas.json:966`).
pub const RVA_VEH_STOP_HORN_H: u64 = 0x04A9_A770;
/// `ped_is_pressing_horn` (`config/rvas.json:962`).
pub const RVA_PED_IS_PRESSING_HORN: u64 = 0x04BE_7370;
/// `veh_set_steer_bias_h` (`config/rvas.json:969`).
pub const RVA_VEH_SET_STEER_BIAS_H: u64 = 0x04A9_C210;
/// `veh_get_engine_health_h` (`config/rvas.json:970`).
pub const RVA_VEH_GET_ENGINE_HEALTH_H: u64 = 0x0173_3D60;
/// `veh_get_body_health_h` (`config/rvas.json:971`).
pub const RVA_VEH_GET_BODY_HEALTH_H: u64 = 0x01A9_C9C0;
/// `veh_get_petrol_tank_health_h` (`config/rvas.json:972`).
pub const RVA_VEH_GET_PETROL_TANK_HEALTH_H: u64 = 0x04AA_A890;
/// `veh_set_engine_health_h` (`config/rvas.json:973`).
pub const RVA_VEH_SET_ENGINE_HEALTH_H: u64 = 0x04A9_D900;
/// `veh_set_body_health_h` (`config/rvas.json:974`).
pub const RVA_VEH_SET_BODY_HEALTH_H: u64 = 0x04A9_EE20;
/// `veh_set_petrol_tank_health_h` (`config/rvas.json:975`).
pub const RVA_VEH_SET_PETROL_TANK_HEALTH_H: u64 = 0x04A9_CA40;
/// `veh_set_headlights_native` (`config/rvas.json:832` — currently `0x0`, read dynamically if populated).
pub const RVA_VEH_SET_HEADLIGHTS_NATIVE: u64 = 0;
/// `veh_set_highbeams_native` (`config/rvas.json:833` — currently `0x0`, read dynamically if populated).
pub const RVA_VEH_SET_HIGHBEAMS_NATIVE: u64 = 0;
/// `veh_get_lights_state_h` (`VEHICLE::_GET_LIGHTS_STATE(&ScriptHandle, u32 light_hash) -> u8`,
/// handler `0x04A83F70` -> impl `0x04AB14C0` -> `0x0006BD00(comp, hash)`).
pub const RVA_VEH_GET_LIGHTS_STATE_H: u64 = 0x04AB_14C0;
/// `veh_get_lights_state_comp` (`(CVehicleLightsComp*, u32 light_hash) -> u8`, `0x0006BD00`,
/// tests live bit in `comp + 0x20` resolved by `0x0006BEE0(hash)`).
pub const RVA_VEH_GET_LIGHTS_STATE_COMP: u64 = 0x0006_BD00;
/// `veh_set_lights_h` (`VEHICLE::SET_VEHICLE_LIGHTS(&ScriptHandle, i32 mode)`, handler `0x04A93C10`
/// -> impl `0x058E01F0` -> `0x058E0240`: `2` = force on, `1` = force off, `0` = no-op; locks
/// `LIGHT_HASH_HEADLIGHTS` and clears `LIGHT_HASH_DRL` at priority 4 via `0x019B8E40`).
pub const RVA_VEH_SET_LIGHTS_H: u64 = 0x058E_01F0;
/// `veh_set_headlight_state_h` (`VEHICLE::_SET_HEADLIGHT_STATE_OF_VEHICLE(&ScriptHandle, i32 mode, i32 delay_mode, i32 delay_ms)`,
/// handler `0x04A8FB40` -> impl `0x05E8B870` -> `0x04EC4230`: writes `comp + 0x60 & 7` (`1=off, 2=on`) at priority 4).
pub const RVA_VEH_SET_HEADLIGHT_STATE_H: u64 = 0x05E8_B870;
/// `veh_set_lights_state_h` (`VEHICLE::_SET_LIGHTS_STATE(&ScriptHandle, u32 light_hash, u8 on, u32 delay_mode, u32 delay_ms)`,
/// handler `0x04A90310` -> impl `0x04AA1640` -> `0x04AA1570` -> `0x019B8E40`: sets & locks any light channel at priority 4).
pub const RVA_VEH_SET_LIGHTS_STATE_H: u64 = 0x04AA_1640;
/// `veh_set_fullbeam_h` (`VEHICLE::SET_VEHICLE_FULLBEAM(&ScriptHandle, u8 on)`, handler `0x04A93480`
/// -> impl `0x04A9D610` -> `0x04A9D660` -> `0x0006BE10(comp, &LIGHT_HASH_HIGH_BEAMS, prio=4, on)`).
pub const RVA_VEH_SET_FULLBEAM_H: u64 = 0x04A9_D610;
/// `veh_set_neon_flags` (`config/rvas.json:597`, `src/hook.rs:20652`: commits 36-byte
/// `CVehicleEngineComp + 0x278` lighting state buffer — byte 0 headlights, byte 1 high beams, bytes 8..11 neon).
pub const RVA_VEH_SET_NEON_FLAGS: u64 = 0x00FB_00B0;
/// `veh_set_brake_h` (`VEHICLE::SET_VEHICLE_BRAKE(&ScriptHandle, u8)`, `config/rvas.json:986`, `carinput/NOTES.md` §9).
pub const RVA_VEH_SET_BRAKE_H: u64 = 0x04A9_EDB0;
/// `veh_door_open` (`(CVehicle*, i32 door_idx, u8 loose, u8 open_instantly)`,
/// verified from `VEHICLE::SET_VEHICLE_DOOR_OPEN` handler `0x04A92E20` -> `0x04A9DAD0` -> `0x04A9DB30`).
pub const RVA_VEH_DOOR_OPEN: u64 = 0x04A9_DB30;
/// `veh_set_door_open_h` (`VEHICLE::SET_VEHICLE_DOOR_OPEN(&ScriptHandle, i32 door_idx, u8 loose, u8 open_instantly)`,
/// handler `0x04A92E20`, hash `0x5B98DBEDAAF31C6D`, tail-calls `0x04A9DB30`).
pub const RVA_VEH_SET_DOOR_OPEN_H: u64 = 0x04A9_DAD0;
/// Legacy `veh_door_shut` key in `config/rvas.json:590` (`0x04A9DE80` -> `0x0380C8F0`, handler `0x04A92CE0`,
/// hash `0x148D253A58F70D6A` — only flips bit `0x10` of `[door + 0x5C]`, does NOT shut doors!).
/// Retained only as a constant; use [`RVA_VEH_SET_DOOR_SHUT_H`] / [`RVA_VEH_DOOR_SHUT_DIRECT`] instead.
pub const RVA_VEH_DOOR_SHUT: u64 = 0x04A9_DE80;
/// `veh_set_door_shut_h` (`VEHICLE::SET_VEHICLE_DOOR_SHUT(&ScriptHandle, i32 door_idx, u8 close_instantly)`,
/// verified from handler `0x04A92E90`, hash `0xE02F15F695C3DB46`, tail-calls `0x04A9DA10`).
pub const RVA_VEH_SET_DOOR_SHUT_H: u64 = 0x04A9_D9C0;
/// `veh_door_shut_direct` (`(CVehicle*, i32 door_idx, u8 close_instantly)`, verified from `0x04A9D9C0` -> `0x04A9DA10`).
pub const RVA_VEH_DOOR_SHUT_DIRECT: u64 = 0x04A9_DA10;
/// `get_veh_door_comp` (`(u32 entity_id) -> CDoorComp*`, verified from `0x04AAC040` & `0x04A9DB30`).
pub const RVA_GET_VEH_DOOR_COMP: u64 = 0x04F1_BF10;
/// `veh_set_door_control` (`config/rvas.json:666` — currently `0x0`, read dynamically if populated).
pub const RVA_VEH_SET_DOOR_CONTROL: u64 = 0;
/// `veh_set_brake_lights_h` (`VEHICLE::SET_VEHICLE_BRAKE_LIGHTS(&ScriptHandle, u8 on)`,
/// verified from handler `0x04A92030`, hash `0x50DA6AD7E0691AF6` -> impl `0x05A17BC0` -> `0x05A17C00`,
/// sets/clears `LIGHT_HASH_BRAKE_LIGHTS` `0x6D5BC0DC` at priority 4).
pub const RVA_VEH_SET_BRAKE_LIGHTS_H: u64 = 0x05A1_7BC0;
/// `veh_set_indicator_lights_h` (`VEHICLE::SET_VEHICLE_INDICATOR_LIGHTS(&ScriptHandle, u8 turn_signal_is_left, u8 on)`,
/// verified from handler `0x04A938A0`, hash `0x1561A233A564614A` -> impl `0x04A9D340`:
/// `1` = left `0xE91D4563`, `0` = right `0xF9C8D7FC`).
pub const RVA_VEH_SET_INDICATOR_LIGHTS_H: u64 = 0x04A9_D340;
/// `veh_get_door_angle_ratio_h` (`VEHICLE::GET_VEHICLE_DOOR_ANGLE_RATIO(&ScriptHandle, i32 door_idx) -> f32`,
/// verified from handler `0x04A86410`, hash `0x098A5D55219FEBD4` -> impl `0x04AAC040`:
/// clamps `[CDoor->state + 0x08]` to `0.0..=1.0`, lock-free and class-checked).
pub const RVA_VEH_GET_DOOR_ANGLE_RATIO_H: u64 = 0x04AA_C040;
/// Legacy `veh_set_doors_locked_direct` (`config/rvas.json:951` — actually `SET_VEHICLE_INTERIORLIGHT`
/// `0x04A9D2E0`, hash `0xBD3F844B`! Real `SET_VEHICLE_DOORS_LOCKED` is [`RVA_VEH_SET_LOCK_FLAG`] `0x00FC4FD0`).
pub const RVA_VEH_SET_DOORS_LOCKED_DIRECT: u64 = 0x04A9_D2E0;
/// Legacy `veh_door_lock_set_state` (`config/rvas.json:952` — actually `CVehicleLightsComponent::SetSirenState`
/// `0x019B8030`! Do NOT call to unlock doors).
pub const RVA_VEH_DOOR_LOCK_SET_STATE: u64 = 0x019B_8030;
/// `veh_get_num_seats` (`(CVehicle*) -> u32`): returns total seat count (`0..=16`) from
/// dynamic/model seat layout `+0x83D`. Statically verified against `game_scarlett_master.exe`
/// 1.0.2.1 from `VEHICLE::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS` (handler `0x04A84370`, hash
/// `0xEA19D1F9563AA0E3`, impl `0x0213C8A0`) and `VEHICLE::IS_VEHICLE_SEAT_FREE` (handler
/// `0x04A8A720`, hash `0x355B131B1FAD3E4E`, impl `0x05E8BB50`). Lock-free, `scrThread`-free.
pub const RVA_VEH_GET_NUM_SEATS: u64 = 0x04DB_6280;
/// `veh_set_exclusive_driver` (`(CVehicleSeatManager*, CPed*, u32 slot_idx /* 0 or 1 */)`):
/// writes ped-pool handle (or `0x1_FFFF` if `ped == 0`) to `[sm + 0xF30 + slot_idx*4]`.
/// Statically verified against `game_scarlett_master.exe` 1.0.2.1 from
/// `VEHICLE::SET_VEHICLE_EXCLUSIVE_DRIVER` (handler `0x04A931D0`, hash `0xC46B9C49394640ED`,
/// impl `0x04A9D860`) and its consumer in `CTaskEnterVehicle` (`0x038510E0` at `0x03851309`
/// -> `0x0411B0F0`). Lock-free, `scrThread`-free.
pub const RVA_VEH_SET_EXCLUSIVE_DRIVER: u64 = 0x0411_9B20;
/// `veh_clear_exclusive_drivers` (`(CVehicleSeatManager*)`: writes `0x0001FFFF_0001FFFF` to
/// `[sm + 0xF30]`; `config/rvas.json:953`, verified from `CLEAR_VEHICLE_EXCLUSIVE_DRIVERS`
/// handler `0x04A7FCE0`, hash `0xD7D7C7A6864E6652`, impl `0x04ABB750`).
pub const RVA_VEH_CLEAR_EXCLUSIVE_DRIVERS: u64 = 0x0411_9BC0;
/// `veh_set_lock_flag` — verified real `VEHICLE::SET_VEHICLE_DOORS_LOCKED(&ScriptHandle, u32 lock_state)`
/// (`handler 0x04A92FE0`, hash `0xF8A2AA2669087595` -> impl `0x00FC4FD0` -> door-lock comp `0x000F7490`).
pub const RVA_VEH_SET_LOCK_FLAG: u64 = 0x00FC_4FD0;
/// `veh_add_mod_item_native` (`config/rvas.json:786`).
pub const RVA_VEH_ADD_MOD_ITEM_NATIVE: u64 = 0x04AB_E000;
/// `veh_remove_mod_item_native` (`config/rvas.json:787`).
pub const RVA_VEH_REMOVE_MOD_ITEM_NATIVE: u64 = 0x04AA_5360;
/// `veh_apply_preset_native` (`config/rvas.json:958`).
pub const RVA_VEH_APPLY_PRESET_NATIVE: u64 = 0x04AB_D8E0;
/// `veh_population_budget_mgr` (`config/rvas.json:1005`, `src/hook.rs:38316`).
pub const RVA_VEH_POPULATION_BUDGET_MGR: u64 = 0x0510_C780;
/// `set_entity_damage_proof` / `get_damage_proof_comp` / `get_or_create_damage_proof_comp` / `set_damage_proof_comp_flag` (`config/rvas.json:500-503`).
pub const RVA_SET_ENTITY_DAMAGE_PROOF: u64 = 0x0157_B6C0;
pub const RVA_GET_DAMAGE_PROOF_COMP: u64 = 0x003D_DB40;
pub const RVA_GET_OR_CREATE_DAMAGE_PROOF_COMP: u64 = 0x0157_B710;
pub const RVA_SET_DAMAGE_PROOF_COMP_FLAG: u64 = 0x003D_D960;
/// Copy -> Live AI RVAs (S4 Part C §C.3, `config/rvas.json:632, 645, 695, 721, 1018-1019`).
pub const RVA_PED_SET_MISSION_OWNER: u64 = 0x00CD_D5B0;
pub const RVA_SET_PED_KEEP_TASK: u64 = 0x0214_4690;
pub const RVA_SET_BLOCKING_OF_NON_TEMPORARY_EVENTS_H: u64 = 0x013C_E0A0;
pub const RVA_CLEAR_PED_TASKS: u64 = 0x044F_7490;
pub const RVA_SET_PED_INTO_VEHICLE_DIRECT: u64 = 0x04C0_3280;
pub const RVA_GET_PED_SEAT_WARP_COMP: u64 = 0x01B6_1240;
pub const RVA_WARP_PED_INTO_VEHICLE: u64 = 0x0162_8870;
/// Note S4 C.2/C.3 Test C1: trainer autopilot key `0x044DA6E0` vs native `TASK_VEHICLE_DRIVE_WANDER`
/// impl `0x01B7E0E0` (handler `0x044C9430`). Overridable at runtime via `rvas.json`.
pub const RVA_TASK_VEHICLE_DRIVE_WANDER: u64 = 0x044D_A6E0;

// Unverified / unextracted impl RVAs — defaulted to `0` so they NEVER crash
// until extracted and verified in-game (override via `rvas.json` for testing):
/// `ENTITY::GET_ENTITY_ROTATION_VELOCITY` impl (handler `0x03C0A740`, hash `0x9749C5EA51F1FB46`,
/// `docs/research/vise/leonida-natives-refresh-proposal.tsv:49` — impl RVA not yet extracted).
pub const RVA_GET_ENTITY_ROTATION_VELOCITY_H: u64 = 0;
/// `ENTITY::SET_ENTITY_ANGULAR_VELOCITY` impl (handler `0x03C12E90`, hash `0x6C024422F1CAC1EA`,
/// `docs/research/vise/leonida-natives-refresh-proposal.tsv:64` — impl RVA not yet extracted).
pub const RVA_SET_ENTITY_ANGULAR_VELOCITY_H: u64 = 0;
/// `ENTITY::SET_VEHICLE_AS_NO_LONGER_NEEDED` impl (S4 Part C Test C3 — verify `scrThread`-free).
pub const RVA_SET_VEHICLE_AS_NO_LONGER_NEEDED_H: u64 = 0;
/// `ENTITY::SET_PED_AS_NO_LONGER_NEEDED` impl (`0x01556AED` in S4 C.3, gated to `0` until Test C3 verifies `scrThread`-free).
pub const RVA_SET_PED_AS_NO_LONGER_NEEDED_H: u64 = 0;

// Population type constants (`CEntity + 0xE8` bits `18..=21`)
/// `POPTYPE_RANDOM_WANDER` (ambient traffic cleaned up naturally by the game).
pub const POPTYPE_RANDOM_WANDER: u8 = 5;
/// `POPTYPE_PERMANENT` (protected from ambient culling).
pub const POPTYPE_PERMANENT: u8 = 6;
/// `POPTYPE_MISSION` (set by `submit_vehicle_create` `+0x638 = 7`).
pub const POPTYPE_MISSION: u8 = 7;

// Verified vehicle light channel JOAAT hashes (`game_scarlett_master.exe` 1.0.2.1:
// `SET_VEHICLE_LIGHTS` `0x058E0240`, `SET_VEHICLE_FULLBEAM` `0x04A9D660`,
// `SET_VEHICLE_INDICATOR_LIGHTS` `0x04A9D340`, `SET_VEHICLE_BRAKE_LIGHTS` `0x05A17C00`,
// `headlight_set` `0x04EC4230`, player toggle `0x05D96801`, dashboard `0x04EC3DED`,
// indicator/hazard mutual exclusion `0x0006C840`, auto-cancel `0x04EC3E40`).
/// Headlights / low-beam channel hash (`0x06700B88`).
pub const LIGHT_HASH_HEADLIGHTS: u32 = 0xC6A2_C4F2;
/// High-beams / fullbeam channel hash (`0x06700B8C`).
pub const LIGHT_HASH_HIGH_BEAMS: u32 = 0xE3A0_BAC9;
/// Daytime running / parking lights channel hash (`0x066CEA34`, cleared by `SET_VEHICLE_LIGHTS`).
pub const LIGHT_HASH_DRL: u32 = 0x3EDD_8F5C;
/// Special / parking mode-3 channel hash (`0x06544B94`, `headlight_set` `0x04EC4603`).
pub const LIGHT_HASH_SPECIAL: u32 = 0x82C2_0DEF;
/// Left turn-signal indicator channel hash (`0x06700B84`, `SET_VEHICLE_INDICATOR_LIGHTS` `turnsignal=1`).
pub const LIGHT_HASH_INDICATOR_LEFT: u32 = 0xE91D_4563;
/// Right turn-signal indicator channel hash (`0x066CEA30`, `SET_VEHICLE_INDICATOR_LIGHTS` `turnsignal=0`).
pub const LIGHT_HASH_INDICATOR_RIGHT: u32 = 0xF9C8_D7FC;
/// Hazard lights (both sides flashing) channel hash (`0x06700B80`, mutually exclusive with left/right in `0x0006C840`).
pub const LIGHT_HASH_HAZARD: u32 = 0x4549_7C0D;
/// Brake lights channel hash (`0x06700B7C`, `SET_VEHICLE_BRAKE_LIGHTS` `0x05A17C2F`).
pub const LIGHT_HASH_BRAKE_LIGHTS: u32 = 0x6D5B_C0DC;
/// Interior cabin light channel hash (`0x06700B78`, `0x04A9D2E0`).
pub const LIGHT_HASH_INTERIOR: u32 = 0xBD3F_844B;

// Control-input constants (`docs/research/carinput/NOTES.md` §2 & §4)
/// Forced write priority flag: beats every other writer (AI, player, modifiers, scripts).
pub const CI_FORCED: u32 = 0x2_0000;
/// Road control-input JOAAT keys (`carinput/NOTES.md` §2).
pub const CI_KEY_STEERING: u32 = 0x74D5_E091;
pub const CI_KEY_THROTTLE: u32 = 0xEA01_51DC;
pub const CI_KEY_BRAKE: u32 = 0x0E83_633C;
pub const CI_KEY_HANDBRAKE: u32 = 0x281E_61A5;
/// Aircraft control-input JOAAT keys (`carinput/NOTES.md` §2).
pub const CI_KEY_YAW: u32 = 0xFDFF_BE30;
pub const CI_KEY_PITCH: u32 = 0x3F4B_B8CC;
pub const CI_KEY_ROLL: u32 = 0xCB24_48C6;
pub const CI_KEY_STRAFE: u32 = 0xC906_54B7;

pub const ROAD_CI_KEYS: [(&str, u32); 4] = [
    ("steering", CI_KEY_STEERING),
    ("throttle", CI_KEY_THROTTLE),
    ("brake", CI_KEY_BRAKE),
    ("handbrake", CI_KEY_HANDBRAKE),
];

pub const AIRCRAFT_CI_KEYS: [(&str, u32); 5] = [
    ("yaw", CI_KEY_YAW),
    ("pitch", CI_KEY_PITCH),
    ("roll", CI_KEY_ROLL),
    ("strafe", CI_KEY_STRAFE),
    ("throttle", CI_KEY_THROTTLE),
];

/// Encodes a 32-bit JOAAT key into the 64-bit `hash << 32` format expected by
/// `veh_ci_store`, `veh_ci_fetch`, and `veh_ci_def_of`.
#[inline]
pub const fn ci_key64(hash: u32) -> u64 {
    (hash as u64) << 32
}

/// 16-byte-aligned control-input value (`{f32, u32 type}`, `type 0 = float`),
/// required because `veh_ci_store` (`0x01631990`) loads it with `vmovaps`.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CiValue {
    pub v: f32,
    pub ty: u32,
    pub _pad: [u32; 2],
}

impl CiValue {
    #[inline]
    pub const fn float(v: f32) -> Self {
        Self {
            v,
            ty: 0,
            _pad: [0; 2],
        }
    }
}

/// Resolves an RVA from `rvas.json`, falling back to `default` when the key is
/// absent, while respecting an explicit `"0x0"` disable entry in `rvas.json`.
#[inline]
pub(crate) fn resolve_rva(rvas: &RvaTable, key: &str, default: u64) -> u64 {
    if rvas.get_raw(key) == Some(0) {
        return 0;
    }
    rvas.get(key).unwrap_or(default)
}

// ---------------------------------------------------------------------------
// Protocol-compatible wire constants & types (1:1 with `gottwoapples-mp-proto`)
// ---------------------------------------------------------------------------

/// Maximum linear velocity component (m/s), matching `gottwoapples_mp_proto::MAX_SPEED`.
pub const MAX_SPEED: f32 = 1_000.0;
/// Maximum angular velocity component (rad/s), matching `gottwoapples_mp_proto::MAX_ANG_SPEED`.
pub const MAX_ANG_SPEED: f32 = 100.0;
/// Maximum emergency siren state (`0..=5`), matching `gottwoapples_mp_proto::MAX_SIREN_STATE`.
pub const MAX_SIREN_STATE: u8 = 5;

/// Bit flags matching `gottwoapples_mp_proto::vehicle::vflag` bit-for-bit.
pub mod vflag {
    pub const ENGINE_ON: u16 = 1 << 0;
    pub const LIGHTS: u16 = 1 << 1;
    pub const HIGH_BEAMS: u16 = 1 << 2;
    pub const SIREN: u16 = 1 << 3;
    pub const HORN: u16 = 1 << 4;
    pub const DESTROYED: u16 = 1 << 5;
    pub const ON_FIRE: u16 = 1 << 6;
    pub const BRAKE_LIGHTS: u16 = 1 << 7;
    pub const INDICATOR_LEFT: u16 = 1 << 8;
    pub const INDICATOR_RIGHT: u16 = 1 << 9;
    pub const WIRE_MASK: u16 = (1 << 13) | (1 << 14) | (1 << 15);
}

/// Door-open bitmask constants matching `gottwoapples_mp_proto::vehicle::vdoor` bit-for-bit.
pub mod vdoor {
    pub const FRONT_LEFT: u8 = 1 << 0;
    pub const FRONT_RIGHT: u8 = 1 << 1;
    pub const REAR_LEFT: u8 = 1 << 2;
    pub const REAR_RIGHT: u8 = 1 << 3;
    pub const HOOD: u8 = 1 << 4;
    pub const TRUNK: u8 = 1 << 5;
    pub const EXTRA_1: u8 = 1 << 6;
    pub const EXTRA_2: u8 = 1 << 7;
    pub const STANDARD_MASK: u8 = FRONT_LEFT | FRONT_RIGHT | REAR_LEFT | REAR_RIGHT | HOOD | TRUNK;

    #[inline]
    pub const fn bit(door_idx: u8) -> u8 {
        if door_idx < 8 { 1u8 << door_idx } else { 0 }
    }
}

/// High-level vehicle locomotion class with safe default [`VehicleClass::Other`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VehicleClass {
    /// Motorized 4-wheeled road/offroad vehicles (`Car = 0`, `Quad = 2`, class byte `<= 6`).
    Road,
    /// Motorized motorcycles (`Bike = 7`, class byte `<= 6`).
    Bike,
    /// Watercraft (`Boat/Jetski = 9`, `Canoe = 10`, `RowingBoat = 11`).
    Boat,
    /// Helicopters (`Heli = 5`).
    Heli,
    /// Fixed-wing aircraft & airships (`Plane = 1`, `Blimp = 6`).
    Plane,
    /// Bicycles (`8`), trains (`12..=14`), draft/mounted (`3..=4`), or unreadable/unknown.
    #[default]
    Other,
}

impl VehicleClass {
    /// Returns `true` ONLY for motorized wheeled road vehicles (`Road` or `Bike`)
    /// that safely support `carinput` (`steering/throttle/brake/handbrake`) and
    /// automotive mod kits.
    #[inline]
    pub const fn is_road_or_bike(self) -> bool {
        matches!(self, Self::Road | Self::Bike)
    }

    /// Returns `true` for aircraft (`Heli` or `Plane`).
    #[inline]
    pub const fn is_aircraft(self) -> bool {
        matches!(self, Self::Heli | Self::Plane)
    }

    /// Converts to the exact `repr(u8)` discriminant of
    /// `gottwoapples_mp_proto::vehicle::VehicleClass`:
    /// `0=Wheeled(Road), 1=Bike, 2=Boat, 3=Plane, 4=Heli, 5=Other`.
    #[inline]
    pub const fn to_proto_u8(self) -> u8 {
        match self {
            Self::Road => 0,
            Self::Bike => 1,
            Self::Boat => 2,
            Self::Plane => 3,
            Self::Heli => 4,
            Self::Other => 5,
        }
    }

    /// Converts from the `repr(u8)` discriminant of
    /// `gottwoapples_mp_proto::vehicle::VehicleClass` (unknown values default to `Other`).
    #[inline]
    pub const fn from_proto_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Road,
            1 => Self::Bike,
            2 => Self::Boat,
            3 => Self::Plane,
            4 => Self::Heli,
            _ => Self::Other,
        }
    }
}

/// Pure classification table mapping `(CVehicleModelInfo + 0x1DC veh_type,
/// CVehicle + 0xFA class_byte)` into [`VehicleClass`].
///
/// Mirrors `vehicle_is_road_class_safe` (`src/hook.rs:17221-17262`):
/// - `Car (0)` / `Quad (2)` require `class_byte <= 6` to be [`VehicleClass::Road`];
///   any higher or missing class byte safely falls back to [`VehicleClass::Other`].
/// - `Bike (7)` requires `class_byte <= 6` to be [`VehicleClass::Bike`].
/// - `Plane (1)` / `Blimp (6)` -> [`VehicleClass::Plane`].
/// - `Heli (5)` -> [`VehicleClass::Heli`].
/// - `Boat/Jetski (9)` / `Canoe (10)` / `RowingBoat (11)` -> [`VehicleClass::Boat`].
/// - `Draft/Mounted (3, 4)`, `Bicycle (8)`, `Trains (12..=14)`, unknown, or `None` -> [`VehicleClass::Other`].
pub const fn classify_raw(veh_type: Option<u8>, class_byte: Option<u8>) -> VehicleClass {
    let class_is_road = matches!(class_byte, Some(0..=6));
    match veh_type {
        Some(0 | 2) => {
            if class_is_road {
                VehicleClass::Road
            } else {
                VehicleClass::Other
            }
        }
        Some(7) => {
            if class_is_road {
                VehicleClass::Bike
            } else {
                VehicleClass::Other
            }
        }
        Some(1 | 6) => VehicleClass::Plane,
        Some(5) => VehicleClass::Heli,
        Some(9..=11) => VehicleClass::Boat,
        _ => VehicleClass::Other,
    }
}

/// Classifies a live `CVehicle*` into [`VehicleClass`] using zero-syscall
/// Tier 1 (`PoolSlab`) / Tier 2 (`veh_read`) reads. Returns [`VehicleClass::Other`]
/// safely if the pointer, model info, or fields are unreadable.
pub fn classify(veh: u64, veh_slab: Option<&PoolSlab>, rvas: &RvaTable) -> VehicleClass {
    let veh_u = veh as usize;
    if veh_u < USER_MIN_ADDR {
        return VehicleClass::Other;
    }
    let mi_off = rvas.entity_model_info_off as usize;
    let mi = match veh_slab {
        Some(s) => s.read_field_in_entity::<u64>(veh_u, mi_off),
        None => veh_u.checked_add(mi_off).and_then(veh_read::<u64>),
    };
    let Some(mi_addr) = mi
        .map(|p| p as usize)
        .filter(|&p| p >= USER_MIN_ADDR)
    else {
        return VehicleClass::Other;
    };

    let vt_off = resolve_rva(rvas, "model_info_veh_type", OFF_MODEL_INFO_VEH_TYPE) as usize;
    let veh_type = mi_addr.checked_add(vt_off).and_then(veh_read::<u8>);

    let cls_off = resolve_rva(rvas, "veh_class_byte", OFF_VEH_CLASS_BYTE) as usize;
    let class_byte = if cls_off != 0 {
        match veh_slab {
            Some(s) => s.read_field_in_entity::<u8>(veh_u, cls_off),
            None => veh_u.checked_add(cls_off).and_then(veh_read::<u8>),
        }
    } else {
        None
    };

    classify_raw(veh_type, class_byte)
}

/// Full road-vehicle safety gate (equivalent to `vehicle_is_road_class_safe` in
/// `src/hook.rs:17248`, backed by [`classify`]).
#[inline]
pub fn vehicle_is_road_class_safe(
    veh: u64,
    veh_slab: Option<&PoolSlab>,
    rvas: &RvaTable,
) -> bool {
    classify(veh, veh_slab, rvas).is_road_or_bike()
}

/// Driver controls for [`VehicleClass::Road`] and [`VehicleClass::Bike`],
/// matching `gottwoapples_mp_proto::vehicle::DriverInputs` 1:1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DriverInputs {
    pub steer: f32,
    pub throttle: f32,
    pub brake: f32,
    pub handbrake: bool,
}

/// Aircraft landing gear state matching `gottwoapples_mp_proto::vehicle::LandingGearState` 1:1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LandingGearState {
    #[default]
    Deployed = 0,
    Retracting = 1,
    Retracted = 2,
    Deploying = 3,
    Broken = 4,
}

/// Flight controls for [`VehicleClass::Plane`] and [`VehicleClass::Heli`],
/// matching `gottwoapples_mp_proto::vehicle::AircraftControls` 1:1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AircraftControls {
    pub pitch: f32,
    pub roll: f32,
    pub yaw: f32,
    pub throttle: f32,
    pub landing_gear: LandingGearState,
}

/// Class-specific control payload matching `gottwoapples_mp_proto::vehicle::VehicleControls` 1:1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum VehicleControls {
    #[default]
    None,
    Driver(DriverInputs),
    Aircraft(AircraftControls),
}

/// Vehicle radio sub-record matching `gottwoapples_mp_proto::vehicle::VehicleRadio` 1:1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VehicleRadio {
    pub flags: u8,
    pub station_hash: u32,
    pub track_list_hash: u32,
    pub track_sound_hash: u32,
    pub track_time_ms: u32,
    pub sent_server_ms: u32,
}

/// 1:1 field-for-field mirror of `gottwoapples_mp_proto::vehicle::VehicleState`
/// (allowing `gottwoapples-game` to map cleanly without adding cross-crate
/// dependencies in `Cargo.toml`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WireVehicleState {
    pub net_id: u32,
    pub owner_id: u16,
    pub model: u64,
    /// Proto `VehicleClass` discriminant (`0=Wheeled, 1=Bike, 2=Boat, 3=Plane, 4=Heli, 5=Other`).
    pub class: u8,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub lin_vel: [f32; 3],
    pub ang_vel: [f32; 3],
    pub flags: u16,
    pub siren_state: u8,
    pub health: i16,
    pub controls: VehicleControls,
    pub radio: Option<VehicleRadio>,
    pub doors_open: u8,
}

impl Default for WireVehicleState {
    fn default() -> Self {
        Self {
            net_id: 0,
            owner_id: 0,
            model: 0,
            class: 0,
            pos: [0.0; 3],
            rot: QUAT_IDENTITY,
            lin_vel: [0.0; 3],
            ang_vel: [0.0; 3],
            flags: 0,
            siren_state: 0,
            health: 1000,
            controls: VehicleControls::None,
            radio: None,
            doors_open: 0,
        }
    }
}

/// Provenance of [`SeatOccupancy::max_seats`] for diagnostics and fallback verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SeatCountSource {
    /// Seat manager / layout unreadable.
    #[default]
    Unknown,
    /// Authoritative engine `CVehicle::GetNumSeats` (`0x04DB6280`, layout `+0x83D`).
    EngineLayout,
    /// Direct memory read of `[[CModelInfo + 0xF8] + 0x08 + 0x83D]`.
    ModelInfoLayout,
    /// Safe fallback (`>= 2` seats) for [`VehicleClass::Road`] when layout info was unreadable.
    RoadFallback,
    /// Fallback from `seat_list + 0x02` highest occupied seat index (non-road classes).
    SeatListOccupied,
}

impl SeatCountSource {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::EngineLayout => "engine_layout(0x04db6280)",
            Self::ModelInfoLayout => "model_info_layout(+0x83d)",
            Self::RoadFallback => "road_fallback(>=2)",
            Self::SeatListOccupied => "seat_list_occupied",
        }
    }
}

/// Seat occupancy snapshot supporting all `0..=15` vehicle seats, normalized so
/// logical seat `0` is always the driver seat (`driver_seat_raw` from `list + 0x00`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SeatOccupancy {
    /// Raw engine driver seat index read from `seat_list + 0x00`.
    pub driver_seat_raw: u8,
    /// Total seats reported by the vehicle (`0..=16`).
    pub max_seats: u8,
    /// Where `max_seats` came from (engine seat layout, model info fallback, road fallback, etc.).
    pub seat_count_source: SeatCountSource,
    /// Live `CPed*` currently occupying the driver seat, if any.
    pub driver: Option<u64>,
    /// Live `CPed*` occupants indexed by normalized seat (`0` = driver, `1..16` = passengers).
    pub occupants: [Option<u64>; 16],
}

impl SeatOccupancy {
    /// Returns the normalized seat index (`0` = driver, `1..=15` = passenger)
    /// occupied by `ped`, or `None` if `ped` is not seated in this vehicle.
    pub fn seat_of_ped(&self, ped: u64) -> Option<u8> {
        if ped == 0 {
            return None;
        }
        self.occupants
            .iter()
            .position(|&p| p == Some(ped))
            .map(|i| i as u8)
    }

    /// Number of currently occupied seats.
    pub fn occupied_count(&self) -> usize {
        self.occupants.iter().filter(|p| p.is_some()).count()
    }

    /// Returns the lowest free normalized passenger seat (`1..max_seats`), or `None` if
    /// the vehicle has no passenger seats or every passenger seat is occupied.
    pub fn first_free_passenger_seat(&self) -> Option<u8> {
        let limit = usize::from(self.max_seats.min(16));
        if limit <= 1 {
            return None;
        }
        for seat in 1..limit {
            if self.occupants[seat].is_none() {
                return Some(seat as u8);
            }
        }
        None
    }

    /// Returns `(logical_seat, raw_seat)` for the lowest free passenger seat (`1..max_seats`),
    /// strictly guaranteed never to select logical seat `0` or the vehicle's raw driver seat.
    pub fn first_free_passenger_seat_raw(&self) -> Option<(u8, i32)> {
        let logical = self.first_free_passenger_seat()?;
        let raw =
            read::passenger_logical_to_raw_seat(logical, self.driver_seat_raw, self.max_seats)?;
        Some((logical, raw))
    }
}

/// Maximum fitted mod parts retained in [`VehicleLooks`] (matching `MAX_VEHICLE_LOOKS_PARTS`).
pub const MAX_VEHICLE_LOOKS_PARTS: usize = 64;

/// Verified `1.0.2.1` vehicle mod slot JOAAT hashes (`config/rvas.json:109-112, 1082-1117`).
pub const SLOT_PAINT_PRIMARY: u32 = 0xFDB5_08CB;
pub const SLOT_PAINT_SECONDARY: u32 = 0x9685_3611;
pub const SLOT_PAINT_TERTIARY: u32 = 0x5A3D_8325;
pub const SLOT_PAINT_TRIM: u32 = 0x32A8_7BF6;
pub const SLOT_LIVERY: u32 = 0x805D_8F10;
pub const SLOT_STICKER: u32 = 0x22C1_0B34;
pub const SLOT_WHEELS: u32 = 0x975A_C445;
pub const SLOT_RIMS: u32 = 0x5FBD_8E4D;
pub const SLOT_TYRES: u32 = 0x85BE_39BE;
pub const SLOT_WINDOWS_TINT: u32 = 0xBF7D_CC43;

/// Priority visual slots ordered first so paint and livery are never lost if a vehicle exceeds
/// [`MAX_VEHICLE_LOOKS_PARTS`].
pub const PRIORITY_LOOK_SLOTS: [u32; 6] = [
    SLOT_PAINT_PRIMARY,
    SLOT_PAINT_SECONDARY,
    SLOT_PAINT_TERTIARY,
    SLOT_PAINT_TRIM,
    SLOT_LIVERY,
    SLOT_STICKER,
];

/// Canonicalizes installed vehicle `(slot_hash, item_hash)` parts: drops zero items, deduplicates
/// by `item_hash`, orders [`PRIORITY_LOOK_SLOTS`] (paint & livery) first followed by deterministic
/// `(slot, item)` order, and caps to [`MAX_VEHICLE_LOOKS_PARTS`].
///
/// Returns `(ordered_parts, complete)` where `complete` is `true` iff no valid parts were truncated.
pub fn order_vehicle_looks_parts(
    parts: impl IntoIterator<Item = (u32, u32)>,
) -> (Vec<(u32, u32)>, bool) {
    let mut all: Vec<(u32, u32)> = Vec::new();
    for (slot, item) in parts {
        if item != 0 && !all.iter().any(|&(_, i)| i == item) {
            all.push((slot, item));
        }
    }
    let rank = |slot: u32| {
        PRIORITY_LOOK_SLOTS
            .iter()
            .position(|&s| s == slot)
            .unwrap_or(PRIORITY_LOOK_SLOTS.len())
    };
    all.sort_by_key(|&(slot, item)| (rank(slot), slot, item));
    let complete = all.len() <= MAX_VEHICLE_LOOKS_PARTS;
    all.truncate(MAX_VEHICLE_LOOKS_PARTS);
    (all, complete)
}

/// Vehicle visual mod kit, factory preset, and installed `(slot, item)` parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VehicleLooks {
    pub kit: u32,
    pub preset: u32,
    pub parts: Vec<(u32, u32)>,
    /// `true` when `parts` represents every fitted item on the vehicle (receiver may remove extras).
    pub parts_complete: bool,
    /// Optional extra bitmask when populated.
    pub extras_mask: Option<u32>,
    /// Optional quantized dirt level (`0..=255` -> `0.0..=1.0`) when populated.
    pub dirt_level: Option<u8>,
}

impl Default for VehicleLooks {
    fn default() -> Self {
        Self {
            kit: 0,
            preset: 0,
            parts: Vec::new(),
            parts_complete: true,
            extras_mask: None,
            dirt_level: None,
        }
    }
}

impl VehicleLooks {
    /// Returns a canonically ordered, deduplicated, and capped copy suitable for equality checks
    /// and wire serialization.
    pub fn canonicalized(&self) -> Self {
        let (parts, complete) = order_vehicle_looks_parts(self.parts.iter().copied());
        Self {
            kit: self.kit,
            preset: self.preset,
            parts,
            parts_complete: self.parts_complete && complete,
            extras_mask: self.extras_mask,
            dirt_level: self.dirt_level,
        }
    }

    /// Returns `true` when no kit, preset, parts, extras, or dirt are present.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.kit == 0
            && self.preset == 0
            && self.parts.is_empty()
            && self.extras_mask.is_none()
            && self.dirt_level.is_none()
    }

    /// Extracts `[primary, secondary, tertiary, trim, livery]` item hashes for diagnostic logging
    /// (`0` when a slot has no fitted part).
    pub fn paint_and_livery(&self) -> [u32; 5] {
        const SLOTS: [u32; 5] = [
            SLOT_PAINT_PRIMARY,
            SLOT_PAINT_SECONDARY,
            SLOT_PAINT_TERTIARY,
            SLOT_PAINT_TRIM,
            SLOT_LIVERY,
        ];
        SLOTS.map(|s| {
            self.parts
                .iter()
                .find(|&&(slot, _)| slot == s)
                .map_or(0, |&(_, item)| item)
        })
    }
}

/// Unified 4-state turn-signal / hazard indicator mode matching both the game's three
/// mutually-exclusive light channels (`INDICATOR_LEFT`, `INDICATOR_RIGHT`, `HAZARD`) and
/// the 2-bit wire encoding (`vflag::INDICATOR_LEFT | vflag::INDICATOR_RIGHT`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IndicatorMode {
    #[default]
    Off,
    Left,
    Right,
    Hazard,
}

impl IndicatorMode {
    /// Decodes `IndicatorMode` from wire `vflag` bits (`LEFT && RIGHT` => `Hazard`).
    #[inline]
    pub const fn from_flags(flags: u16) -> Self {
        Self::from_left_right(
            (flags & vflag::INDICATOR_LEFT) != 0,
            (flags & vflag::INDICATOR_RIGHT) != 0,
        )
    }

    /// Decodes `IndicatorMode` from `(left, right)` wire booleans.
    #[inline]
    pub const fn from_left_right(left: bool, right: bool) -> Self {
        match (left, right) {
            (false, false) => Self::Off,
            (true, false) => Self::Left,
            (false, true) => Self::Right,
            (true, true) => Self::Hazard,
        }
    }

    /// Encodes `IndicatorMode` into `(vflag::INDICATOR_LEFT, vflag::INDICATOR_RIGHT)` booleans.
    #[inline]
    pub const fn to_left_right(self) -> (bool, bool) {
        match self {
            Self::Off => (false, false),
            Self::Left => (true, false),
            Self::Right => (false, true),
            Self::Hazard => (true, true),
        }
    }

    /// Short diagnostic label for logs.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Left => "left",
            Self::Right => "right",
            Self::Hazard => "hazard",
        }
    }
}

/// Diagnostic explanation of why [`VehicleLightsRaw::decode_with_reason`] produced its
/// `(headlights, high_beams)` result, included in rate-limited logs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LightsDecodeReason {
    /// Live `_GET_LIGHTS_STATE(HIGH_BEAMS)` is ON in manual mode (`mode=2` or unknown mode).
    LiveHighBeam,
    /// Live `_GET_LIGHTS_STATE(HEADLIGHTS)` is ON in manual mode (`mode=2` or unknown mode).
    LiveLowBeam,
    /// Live `_GET_LIGHTS_STATE(HIGH_BEAMS)` is ON in auto mode (`mode=0`, e.g. night/tunnel).
    AutoHighBeam,
    /// Live `_GET_LIGHTS_STATE(HEADLIGHTS)` is ON in auto mode (`mode=0`, night/tunnel auto lights).
    AutoLowBeam,
    /// Auto mode (`mode=0`) in daytime: DRL (`0x3EDD8F5C`) active, low beams OFF.
    AutoDayDrl,
    /// Auto mode (`mode=0`) with headlights OFF.
    AutoOff,
    /// Switch mode is ON (`mode=2`) while light entries are still streaming (`entries=0`).
    ModeOnStreaming,
    /// Switch mode fallback (`mode=2`) when `_GET_LIGHTS_STATE` could not be queried.
    ModeOnFallback,
    /// Switch mode is explicit OFF (`mode=1`), dirty bit clear.
    ModeOff,
    /// Switch mode is explicit OFF (`mode=1`) with dirty flush bit `0x40` set (NOT a player toggle).
    ModeOffDirty,
    /// Switch mode is parking/special (`mode=3`), headlights OFF.
    ModeSpecial,
    /// Live `_GET_LIGHTS_STATE` reports both low and high beams OFF (e.g. engine off).
    LiveOff,
    /// Neither `_GET_LIGHTS_STATE` nor `comp + 0x60` was readable.
    #[default]
    Unavailable,
}

impl LightsDecodeReason {
    /// Short snake_case label printed in rate-limited diagnostic logs.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LiveHighBeam => "live_high_beam",
            Self::LiveLowBeam => "live_low_beam",
            Self::AutoHighBeam => "auto_high_beam",
            Self::AutoLowBeam => "auto_low_beam",
            Self::AutoDayDrl => "auto_day_drl",
            Self::AutoOff => "auto_off",
            Self::ModeOnStreaming => "mode_on_streaming",
            Self::ModeOnFallback => "mode_on_fallback",
            Self::ModeOff => "mode_off",
            Self::ModeOffDirty => "mode_off_dirty",
            Self::ModeSpecial => "mode_special",
            Self::LiveOff => "live_off",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Raw diagnostic light state read from `CVehicleLightsComponent` (`get_veh_door_lock_comp`
/// `0x04E9DBE0`) and `VEHICLE::_GET_LIGHTS_STATE` (`0x04AB14C0` / `0x0006BD00`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VehicleLightsRaw {
    /// Raw byte at `comp + 0x60` (bits `0..=2`: switch mode `0=auto, 1=off, 2=on, 3=special`;
    /// bits `3..=5`: siren; bit `6` (`0x40`): light-dirty flush flag; bit `7` (`0x80`): init flag).
    pub state_byte: Option<u8>,
    /// Live `_GET_LIGHTS_STATE(veh, LIGHT_HASH_HEADLIGHTS)` (`0xC6A2C4F2`) result.
    pub low_beam: Option<bool>,
    /// Live `_GET_LIGHTS_STATE(veh, LIGHT_HASH_HIGH_BEAMS)` (`0xE3A0BAC9`) result.
    pub high_beam: Option<bool>,
    /// Live `_GET_LIGHTS_STATE(veh, LIGHT_HASH_DRL)` (`0x3EDD8F5C`) result.
    pub drl: Option<bool>,
    /// Live `_GET_LIGHTS_STATE(veh, LIGHT_HASH_BRAKE_LIGHTS)` (`0x6D5BC0DC`) result.
    pub brake_light: Option<bool>,
    /// Live `_GET_LIGHTS_STATE(veh, LIGHT_HASH_INDICATOR_LEFT)` (`0xE91D4563`) result.
    pub indicator_left: Option<bool>,
    /// Live `_GET_LIGHTS_STATE(veh, LIGHT_HASH_INDICATOR_RIGHT)` (`0xF9C8D7FC`) result.
    pub indicator_right: Option<bool>,
    /// Live `_GET_LIGHTS_STATE(veh, LIGHT_HASH_HAZARD)` (`0x45497C0D`) result.
    pub hazard: Option<bool>,
    /// Live 64-bit active light-channel mask (`comp + 0x20`).
    pub active_mask: Option<u64>,
    /// Live 64-bit script/override locked light-channel mask (`comp + 0x28`).
    pub lock_mask: Option<u64>,
    /// Raw byte at `comp + 0x61` (bit 1 = overridden lights, bit 3 = headlights disabled).
    pub flags61: Option<u8>,
    /// Raw byte at `comp + 0x63` (bit 1 = lights forced off, bit 6 = can operate lights).
    pub flags63: Option<u8>,
    /// Streamed light entry count (`comp + 0x6C`); `0` while light entries are still streaming.
    pub entry_count: Option<u32>,
}

impl VehicleLightsRaw {
    /// Returns the headlight switch mode (`comp + 0x60 & 0x07`), if readable.
    #[inline]
    pub const fn switch_mode(&self) -> Option<u8> {
        match self.state_byte {
            Some(b) => Some(b & 0x07),
            None => None,
        }
    }

    /// Returns bit 6 (`0x40`, light-dirty flush flag) of `comp + 0x60`, if readable.
    #[inline]
    pub const fn dirty_bit(&self) -> Option<bool> {
        match self.state_byte {
            Some(b) => Some((b & VEH_LIGHT_DIRTY_BIT) != 0),
            None => None,
        }
    }

    /// Returns `true` when light entries have finished streaming (`entry_count != Some(0)`).
    #[inline]
    pub const fn entries_ready(&self) -> bool {
        !matches!(self.entry_count, Some(0))
    }

    /// Decodes `(headlights_on, high_beams_on, reason)` using [`decode_headlights_with_reason`].
    #[inline]
    pub const fn decode_with_reason(&self) -> (Option<bool>, Option<bool>, LightsDecodeReason) {
        decode_headlights_with_reason(
            self.low_beam,
            self.high_beam,
            self.drl,
            self.state_byte,
            self.entry_count,
        )
    }

    /// Decodes `(headlights_on, high_beams_on)` using [`decode_headlights_with_reason`].
    #[inline]
    pub const fn decode(&self) -> (Option<bool>, Option<bool>) {
        let (hl, hb, _) = self.decode_with_reason();
        (hl, hb)
    }

    /// Decodes live indicator/hazard mode from `indicator_left`, `indicator_right`, and `hazard`.
    #[inline]
    pub const fn decode_indicators(&self) -> Option<IndicatorMode> {
        decode_indicators(self.indicator_left, self.indicator_right, self.hazard)
    }

    /// Formats the raw light fields, decoded `(lights, high)` booleans, indicator/brake bits,
    /// and decoded reason for rate-limited diagnostic logs.
    pub fn format_diag(&self, lights: Option<bool>, high: Option<bool>) -> String {
        let (_, _, reason) = self.decode_with_reason();
        let opt_bool = |v: Option<bool>| match v {
            Some(true) => "1",
            Some(false) => "0",
            None => "?",
        };
        let state60 = self.state_byte.map_or_else(
            || "?".to_string(),
            |b| {
                format!(
                    "{b:#04x} (mode={} dirty={})",
                    b & 0x07,
                    u8::from((b & VEH_LIGHT_DIRTY_BIT) != 0),
                )
            },
        );
        let mask20 = self
            .active_mask
            .map_or_else(|| "?".to_string(), |m| format!("{m:#x}"));
        let lock28 = self
            .lock_mask
            .map_or_else(|| "?".to_string(), |m| format!("{m:#x}"));
        let f61 = self
            .flags61
            .map_or_else(|| "?".to_string(), |b| format!("{b:#04x}"));
        let f63 = self
            .flags63
            .map_or_else(|| "?".to_string(), |b| format!("{b:#04x}"));
        let entries = self
            .entry_count
            .map_or_else(|| "?".to_string(), |n| n.to_string());
        let ind = self
            .decode_indicators()
            .map_or("?", IndicatorMode::as_str);
        format!(
            "state60={state60} low={} high={} ind={ind}({},{},{}) brk={} mask20={mask20} lock28={lock28} f61={f61} f63={f63} entries={entries} reason={} -> lights={} high={}",
            opt_bool(self.low_beam),
            opt_bool(self.high_beam),
            opt_bool(self.indicator_left),
            opt_bool(self.indicator_right),
            opt_bool(self.hazard),
            opt_bool(self.brake_light),
            reason.as_str(),
            opt_bool(lights),
            opt_bool(high),
        )
    }
}

/// Complete game-side vehicle snapshot returned by [`read_vehicle`].
#[derive(Clone, Debug, PartialEq)]
pub struct VehicleSnapshot {
    pub entity: u64,
    pub entity_id: u32,
    pub model: u64,
    pub class: VehicleClass,
    pub transform: EntityTransform,
    pub rot: [f32; 4],
    pub lin_vel: [f32; 3],
    pub lin_vel_valid: bool,
    pub ang_vel: [f32; 3],
    pub ang_vel_valid: bool,
    pub flags: u16,
    pub engine_on: Option<bool>,
    pub headlights: Option<bool>,
    pub high_beams: Option<bool>,
    pub light_state: Option<u8>,
    pub lights_raw: VehicleLightsRaw,
    pub siren_on: Option<bool>,
    pub siren_state: u8,
    pub horn: Option<bool>,
    pub door_lock_flags: Option<u32>,
    /// Bitmask of open doors (`vdoor`: bits `0..=5` = FL, FR, RL, RR, Hood, Trunk).
    pub doors_open: u8,
    pub parked: bool,
    pub health: i16,
    pub damage_parts: Option<[f32; 3]>,
    pub controls: VehicleControls,
    pub looks: Option<VehicleLooks>,
    pub seats: SeatOccupancy,
}

impl Default for VehicleSnapshot {
    fn default() -> Self {
        Self {
            entity: 0,
            entity_id: 0,
            model: 0,
            class: VehicleClass::Other,
            transform: EntityTransform::default(),
            rot: QUAT_IDENTITY,
            lin_vel: [0.0; 3],
            lin_vel_valid: false,
            ang_vel: [0.0; 3],
            ang_vel_valid: false,
            flags: 0,
            engine_on: None,
            headlights: None,
            high_beams: None,
            light_state: None,
            lights_raw: VehicleLightsRaw::default(),
            siren_on: None,
            siren_state: 0,
            horn: None,
            door_lock_flags: None,
            doors_open: 0,
            parked: false,
            health: 1000,
            damage_parts: None,
            controls: VehicleControls::None,
            looks: None,
            seats: SeatOccupancy::default(),
        }
    }
}

/// Authoritative remote vehicle target passed into [`apply_vehicle`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RemoteVehicleTarget {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub lin_vel: [f32; 3],
    pub ang_vel: [f32; 3],
    pub class: VehicleClass,
    pub flags: u16,
    pub siren_state: u8,
    pub health: i16,
    pub damage_parts: Option<[f32; 3]>,
    pub controls: VehicleControls,
    /// Bitmask of open doors (`vdoor`: bits `0..=5` = FL, FR, RL, RR, Hood, Trunk).
    pub doors_open: u8,
    /// Remote/server timestamp (ms) when `pos`/`rot`/`lin_vel`/`ang_vel` were sampled.
    pub send_timestamp_ms: f64,
    /// Current estimated remote/server clock (ms) for projective extrapolation.
    pub now_ms: f64,
    /// Explicit discontinuity / teleport flag from the network layer.
    pub snapped: bool,
}

impl Default for RemoteVehicleTarget {
    fn default() -> Self {
        Self {
            pos: [0.0; 3],
            rot: QUAT_IDENTITY,
            lin_vel: [0.0; 3],
            ang_vel: [0.0; 3],
            class: VehicleClass::Other,
            flags: 0,
            siren_state: 0,
            health: 1000,
            damage_parts: None,
            controls: VehicleControls::None,
            doors_open: 0,
            send_timestamp_ms: 0.0,
            now_ms: 0.0,
            snapped: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Internal zero-syscall entity metadata & ECS component helpers
// ---------------------------------------------------------------------------

/// Reads `CEntity + ped_entity_id` (`+0x9C`) via Tier 1 (`PoolSlab`) or Tier 2 (`veh_read`).
#[inline]
pub(crate) fn read_entity_id(
    ent: u64,
    slab: Option<&PoolSlab>,
    rvas: &RvaTable,
) -> Option<u32> {
    let ent_u = ent as usize;
    let off = rvas.ped_entity_id as usize;
    if ent_u < USER_MIN_ADDR || off == 0 {
        return None;
    }
    let id = match slab {
        Some(s) => s.read_field_in_entity::<u32>(ent_u, off)?,
        None => veh_read::<u32>(ent_u.checked_add(off)?)?,
    };
    (id != 0).then_some(id)
}

/// Reads `[[CEntity + 0x20] + 0x60]` 64-bit model hash via Tier 1/2 reads.
#[inline]
pub(crate) fn read_model_hash64(
    ent: u64,
    slab: Option<&PoolSlab>,
    rvas: &RvaTable,
) -> Option<u64> {
    let ent_u = ent as usize;
    let mi_off = rvas.entity_model_info_off as usize;
    if ent_u < USER_MIN_ADDR {
        return None;
    }
    let mi = match slab {
        Some(s) => s.read_field_in_entity::<u64>(ent_u, mi_off)?,
        None => veh_read::<u64>(ent_u.checked_add(mi_off)?)?,
    } as usize;
    if mi < USER_MIN_ADDR {
        return None;
    }
    let hash = veh_read::<u64>(mi.checked_add(rvas.model_info_hash64_off as usize)?)?;
    (hash != 0).then_some(hash)
}

/// Resolves an ECS component `(u32 entity_id) -> comp*` on the game thread.
#[inline]
pub(crate) fn ecs_comp(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    fn_rva: u64,
    slab: Option<&PoolSlab>,
    ent: u64,
) -> Option<u64> {
    if base == 0 || fn_rva == 0 {
        return None;
    }
    let id = read_entity_id(ent, slab, rvas)?;
    // SAFETY: verified 1-arg ECS component getter `(u32 entity_id) -> comp*`
    // invoked strictly on the main simulation thread (`_gt: &GameThread`).
    let get: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((base + fn_rva) as usize) };
    let comp = get(id);
    ((comp as usize) >= USER_MIN_ADDR).then_some(comp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_table_covers_every_gta_vehicle_type_and_safe_default() {
        // Safe default is Other
        assert_eq!(VehicleClass::default(), VehicleClass::Other);
        assert_eq!(classify_raw(None, None), VehicleClass::Other);
        assert_eq!(classify_raw(None, Some(0)), VehicleClass::Other);

        // Car (0) & Quad (2) with road class byte 0..=6 -> Road
        for vt in [0u8, 2] {
            for cls in 0..=6u8 {
                assert_eq!(classify_raw(Some(vt), Some(cls)), VehicleClass::Road);
            }
            // Non-road class byte (>= 7) or missing class byte -> safe Other!
            assert_eq!(classify_raw(Some(vt), Some(7)), VehicleClass::Other);
            assert_eq!(classify_raw(Some(vt), Some(15)), VehicleClass::Other);
            assert_eq!(classify_raw(Some(vt), None), VehicleClass::Other);
        }

        // Motorcycle (7) with road class byte 0..=6 -> Bike
        for cls in 0..=6u8 {
            assert_eq!(classify_raw(Some(7), Some(cls)), VehicleClass::Bike);
        }
        assert_eq!(classify_raw(Some(7), Some(7)), VehicleClass::Other);
        assert_eq!(classify_raw(Some(7), None), VehicleClass::Other);

        // Aircraft: Plane (1), Blimp (6) -> Plane; Heli (5) -> Heli
        assert_eq!(classify_raw(Some(1), Some(16)), VehicleClass::Plane);
        assert_eq!(classify_raw(Some(1), None), VehicleClass::Plane);
        assert_eq!(classify_raw(Some(6), Some(16)), VehicleClass::Plane);
        assert_eq!(classify_raw(Some(5), Some(15)), VehicleClass::Heli);
        assert_eq!(classify_raw(Some(5), None), VehicleClass::Heli);

        // Boats: Boat/Jetski (9), Canoe (10), RowingBoat (11) -> Boat
        for vt in [9u8, 10, 11] {
            assert_eq!(classify_raw(Some(vt), Some(14)), VehicleClass::Boat);
            assert_eq!(classify_raw(Some(vt), None), VehicleClass::Boat);
        }

        // Draft/Mounted (3, 4), Bicycle (8), Trains (12..=14), unknown (99) -> Other
        for vt in [3u8, 4, 8, 12, 13, 14, 99, 255] {
            assert_eq!(classify_raw(Some(vt), Some(0)), VehicleClass::Other);
            assert_eq!(classify_raw(Some(vt), None), VehicleClass::Other);
        }

        // Predicates
        assert!(VehicleClass::Road.is_road_or_bike());
        assert!(VehicleClass::Bike.is_road_or_bike());
        assert!(!VehicleClass::Boat.is_road_or_bike());
        assert!(!VehicleClass::Heli.is_road_or_bike());
        assert!(!VehicleClass::Plane.is_road_or_bike());
        assert!(!VehicleClass::Other.is_road_or_bike());

        assert!(VehicleClass::Heli.is_aircraft());
        assert!(VehicleClass::Plane.is_aircraft());
        assert!(!VehicleClass::Road.is_aircraft());
        assert!(!VehicleClass::Bike.is_aircraft());
        assert!(!VehicleClass::Boat.is_aircraft());
        assert!(!VehicleClass::Other.is_aircraft());
    }

    #[test]
    fn vehicle_class_proto_u8_mapping_is_bijective() {
        let table = [
            (VehicleClass::Road, 0u8),
            (VehicleClass::Bike, 1),
            (VehicleClass::Boat, 2),
            (VehicleClass::Plane, 3),
            (VehicleClass::Heli, 4),
            (VehicleClass::Other, 5),
        ];
        for (cls, raw) in table {
            assert_eq!(cls.to_proto_u8(), raw);
            assert_eq!(VehicleClass::from_proto_u8(raw), cls);
        }
        assert_eq!(VehicleClass::from_proto_u8(6), VehicleClass::Other);
        assert_eq!(VehicleClass::from_proto_u8(255), VehicleClass::Other);
    }

    #[test]
    fn classify_rejects_null_and_low_pointers_safely() {
        let rvas = RvaTable::default();
        assert_eq!(classify(0, None, &rvas), VehicleClass::Other);
        assert_eq!(classify(0x1000, None, &rvas), VehicleClass::Other);
        assert!(!vehicle_is_road_class_safe(0, None, &rvas));
    }
}
