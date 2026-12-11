//! Guaranteed-fallback vehicle copy spawning (`spawn_vehicle_copy`),
//! diagnostics on `submit_vehicle_create` rejection, and leak-free cleanup
//! (`release_vehicle_copy`).
//!
//! Directly implements the fixes from `docs/research/mp2/s4-aircraft-anim-ai.md`
//! Part A Rank 1 & Rank 5:
//! 1. Primary async path via `submit_vehicle_create` (`0x04ABE250`, `0xC0`-byte
//!    aligned request, `0x60`-byte functor bundle).
//! 2. On ANY `out_status != 5` (or `req_id == u32::MAX`), collects full
//!    diagnostics (`g_RawVehiclePool` live vs capacity, `pop == 6/7` mission
//!    vehicle count, `VEH_BUDGET_HOLD` / `mgr + 0xAC`, model, pos, `out_status`,
//!    `req_id`).
//! 3. For [`SpawnPurpose::Player`], ALWAYS falls back to `spawn_cheat_vehicle`
//!    (`0x03011D30`) on any async rejection, high-altitude request rejection,
//!    queue-full, unavailability, or async callback failure/timeout — so a
//!    player's vehicle can never stay invisible.
//! 4. Never records a cooldown/lockout when `build_vehicle_create_request`
//!    returns `None`.
//! 5. [`release_vehicle_copy`] demotes population type, clears damage proofs,
//!    releases `carinput` overrides, and calls checked deferred deletion
//!    (`veh_delete_record` `0x04DB6340` + `destroy_entity` `0x009EA7E0`) so
//!    `POPTYPE_MISSION = 7` vehicles are never leaked.

use core::mem::{align_of, size_of};
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::entity::{
    GameThread, Mat34V, ScriptHandle, get_script_handle, pack_sector_pos, set_matrix,
};
use crate::mem::{GEN_MASK, GEN_SHIFT, PoolSlab, USER_MIN_ADDR, veh_read, veh_write};
use crate::rva::RvaTable;
use crate::vehicle::apply::write_neutral_car_inputs;
use crate::vehicle::math::{basis_from_quat, heading_rad_from_quat, normalize_quat};
use crate::vehicle::{
    OFF_VEH_ENTRY_STATE, OFF_VEH_SEAT_MGR_BLOCK_ENTRY, OFF_VEH_SEAT_MGR_EXCL_DRIVER,
    OFF_VEH_SEAT_MGR_FLAGS10, OFF_VEH_SEAT_MGR_FLAGS14, OFF_VEH_SEAT_MGR_LOCK,
    OFF_VEH_VAR_COMP_FLAGS, POPTYPE_PERMANENT, POPTYPE_RANDOM_WANDER, RVA_CHEAT_VEHICLE_HANDLE,
    RVA_CLEAR_PED_TASKS, RVA_DESTROY_ENTITY, RVA_GET_DAMAGE_PROOF_COMP, RVA_GET_ENTITY_FROM_HANDLE,
    RVA_GET_MODEL_ID_FROM_HASH64, RVA_GET_OR_CREATE_DAMAGE_PROOF_COMP, RVA_GET_PED_SEAT_WARP_COMP,
    RVA_GET_VEH_SEAT_MGR, RVA_GET_VEH_VARIATION_COMP_FAST, RVA_HAS_MODEL_LOADED,
    RVA_RELEASE_MODEL_REQUEST, RVA_REQUEST_MODEL_BY_ID, RVA_SET_DAMAGE_PROOF_COMP_FLAG,
    RVA_SET_ENTITY_DAMAGE_PROOF, RVA_SET_PED_INTO_VEHICLE_DIRECT,
    RVA_SET_VEHICLE_AS_NO_LONGER_NEEDED_H, RVA_SPAWN_CHEAT_VEHICLE, RVA_SUBMIT_VEHICLE_CREATE,
    RVA_VEH_CLEAR_EXCLUSIVE_DRIVERS, RVA_VEH_DELETE_RECORD, RVA_VEH_KEEP_ENGINE_ON_ABANDONED_H,
    RVA_VEH_POPULATION_BUDGET_MGR, RVA_VEH_SET_EXCLUSIVE_DRIVER, RVA_VEH_SET_LOCK_FLAG,
    RVA_WARP_PED_INTO_VEHICLE, classify, ecs_comp, read_entity_id, resolve_rva,
};

/// Maximum concurrent `submit_vehicle_create` requests in flight.
pub const ASYNC_VEH_MAX_INFLIGHT: usize = 3;
/// Timeout after which an unanswered `submit_vehicle_create` request expires.
pub const ASYNC_VEH_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum frames to wait for `spawn_cheat_vehicle` streaming (`request_model_by_id`).
pub const CHEAT_STREAM_MAX_TICKS: u16 = 240;
/// Maximum frames to wait for `cheat_vehicle_handle` to materialize after calling `spawn_cheat_vehicle`.
pub const CHEAT_DROP_MAX_TICKS: u16 = 120;

/// Pool kind value for vehicles in entity IDs (bits `17..=21`).
const ENTITY_ID_KIND_VEH: u32 = 2;
/// `veh_delete_record` (`0x04DB6340`) flags offset (`+0x6A0`) and removing mask (`0xA`).
const VEH_REC_FLAGS_OFF: u64 = 0x6A0;
const VEH_REC_REMOVING_MASK: u32 = 0xA;
/// `veh_delete_record` queued bit offset (`+0x6A4`, bit 0).
const VEH_REC_QUEUED_OFF: u64 = 0x6A4;

/// Who owns the spawned copy — governs fallback priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpawnPurpose {
    /// A player's vehicle: highest priority, ALWAYS falls back to
    /// `spawn_cheat_vehicle` (`0x03011D30`) so a player's car can never stay invisible.
    Player,
    /// Shared ambient traffic copy: uses `submit_vehicle_create` only and
    /// aborts cleanly with diagnostics if pool headroom rejects it.
    Traffic,
}

/// Which engine spawn path created (or is creating) the vehicle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnPath {
    /// Async `submit_vehicle_create` (`0x04ABE250`).
    AsyncCreate,
    /// Synchronous/streaming `spawn_cheat_vehicle` (`0x03011D30`) fallback.
    CheatFallback,
}

/// Diagnostics snapshot gathered whenever `submit_vehicle_create` returns
/// `out_status != 5` (S4 Part A Rank 1 fix 2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpawnDiagnostics {
    pub model: u64,
    pub pos: [f32; 3],
    pub purpose: SpawnPurpose,
    pub out_status: u32,
    pub req_id: u32,
    pub pool_live: Option<usize>,
    pub pool_capacity: Option<usize>,
    pub mission_vehicle_count: Option<usize>,
    /// Value read from `veh_population_budget_mgr() + 0xAC` (`0` = budget hold active).
    pub veh_budget_mgr_value: Option<u32>,
}

impl SpawnDiagnostics {
    /// Human-readable description of `submit_vehicle_create`'s `out_status` code.
    pub const fn status_reason(out_status: u32) -> &'static str {
        match out_status {
            1 => "queue busy/not ready",
            2 => "invalid model/bounds/pool headroom",
            3 => "non-vehicle model",
            4 => "enqueue rejected",
            5 => "accepted",
            _ => "unknown error",
        }
    }

    /// Formats the single-line diagnostic record required by S4 A.4 Rank 1 fix 2
    /// (for off-thread logging — zero file I/O on the game thread).
    pub fn format_line(&self) -> String {
        let pool_str = match (self.pool_live, self.pool_capacity) {
            (Some(l), Some(c)) => format!("{l}/{c}"),
            (Some(l), None) => format!("{l}/?"),
            (None, Some(c)) => format!("?/{c}"),
            (None, None) => "?/?".to_owned(),
        };
        let mission_str = self
            .mission_vehicle_count
            .map_or_else(|| "?".to_owned(), |n| n.to_string());
        let budget_str = self
            .veh_budget_mgr_value
            .map_or_else(|| "?".to_owned(), |b| b.to_string());
        format!(
            "veh_spawn({:?}): submit_vehicle_create out_status={} ({}) req_id={:#x} model={:#x} pos=({:.1},{:.1},{:.1}) pool={pool_str} mission_vehs(pop6/7)={mission_str} budget_mgr+0xAC={budget_str}",
            self.purpose,
            self.out_status,
            Self::status_reason(self.out_status),
            self.req_id,
            self.model,
            self.pos[0],
            self.pos[1],
            self.pos[2],
        )
    }
}

/// Pure representation of what `submit_vehicle_create` produced, fed into
/// [`decide_spawn_action`] so every spawn/fallback branch is unit-tested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsyncSubmitOutcome {
    /// `submit_vehicle_create` RVA is `0` / disabled.
    Unavailable,
    /// In-flight async queue already has `>= ASYNC_VEH_MAX_INFLIGHT` requests.
    QueueFull,
    /// `build_vehicle_create_request` returned `None` (e.g. `|z| >= 2650 m` or bad coords).
    RequestUnbuildable,
    /// `submit_vehicle_create` returned `(out_status, req_id)`.
    Submitted { out_status: u32, req_id: u32 },
}

/// Pure decision returned by [`decide_spawn_action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnDecision {
    /// Async request accepted (`out_status == 5 && req_id != u32::MAX`).
    PendingAsync { req_id: u32 },
    /// Immediately fall back to `spawn_cheat_vehicle` (`0x03011D30`).
    /// `log_diagnostics` is `true` whenever `out_status != 5` triggered fallback.
    FallbackToCheat { log_diagnostics: bool },
    /// Do not spawn (only for invalid model `0` or [`SpawnPurpose::Traffic`]).
    /// `record_cooldown` is **ALWAYS `false`** for [`AsyncSubmitOutcome::RequestUnbuildable`].
    Abort {
        log_diagnostics: bool,
        record_cooldown: bool,
    },
}

/// Pure spawn-fallback decision table (S4 Part A Rank 1).
///
/// Guarantees:
/// - Any valid (`model_valid == true`) [`SpawnPurpose::Player`] request ALWAYS
///   ends in a spawn attempt (`PendingAsync` or `FallbackToCheat`).
/// - Any `out_status != 5` (or `req_id == u32::MAX`) ALWAYS sets `log_diagnostics = true`.
/// - `RequestUnbuildable` NEVER sets `record_cooldown = true`.
pub const fn decide_spawn_action(
    purpose: SpawnPurpose,
    outcome: AsyncSubmitOutcome,
    model_valid: bool,
) -> SpawnDecision {
    if !model_valid {
        return SpawnDecision::Abort {
            log_diagnostics: false,
            record_cooldown: false,
        };
    }
    match outcome {
        AsyncSubmitOutcome::Submitted { out_status: 5, req_id } if req_id != u32::MAX => {
            SpawnDecision::PendingAsync { req_id }
        }
        AsyncSubmitOutcome::Submitted { .. } => match purpose {
            SpawnPurpose::Player => SpawnDecision::FallbackToCheat {
                log_diagnostics: true,
            },
            SpawnPurpose::Traffic => SpawnDecision::Abort {
                log_diagnostics: true,
                record_cooldown: true,
            },
        },
        AsyncSubmitOutcome::RequestUnbuildable => match purpose {
            // Player flying above 2650 m Z still gets spawned via cheat fallback!
            SpawnPurpose::Player => SpawnDecision::FallbackToCheat {
                log_diagnostics: false,
            },
            // Traffic: never record a cooldown lockout when the request can't be built!
            SpawnPurpose::Traffic => SpawnDecision::Abort {
                log_diagnostics: false,
                record_cooldown: false,
            },
        },
        AsyncSubmitOutcome::Unavailable | AsyncSubmitOutcome::QueueFull => match purpose {
            SpawnPurpose::Player => SpawnDecision::FallbackToCheat {
                log_diagnostics: false,
            },
            SpawnPurpose::Traffic => SpawnDecision::Abort {
                log_diagnostics: false,
                record_cooldown: false,
            },
        },
    }
}

/// Result returned by [`spawn_vehicle_copy`].
#[derive(Clone, Debug, PartialEq)]
pub enum SpawnResult {
    /// Queued on `submit_vehicle_create`; poll [`VehicleSpawner::poll_spawns`] to collect entity.
    PendingAsync { req_id: u32 },
    /// Fell back to `spawn_cheat_vehicle` (streaming or awaiting handle); poll [`VehicleSpawner::poll_spawns`].
    PendingCheatFallback {
        diagnostics: Option<SpawnDiagnostics>,
    },
    /// Materialized immediately on this tick (from `spawn_cheat_vehicle` fallback when already resident).
    SpawnedImmediate {
        entity: u64,
        path: SpawnPath,
        diagnostics: Option<SpawnDiagnostics>,
    },
    /// Did not spawn (invalid model, or `Traffic` rejected / cheat fallback busy).
    Failed {
        reason: &'static str,
        diagnostics: Option<SpawnDiagnostics>,
        /// `false` when the request could not be built (never lock out!).
        record_cooldown: bool,
    },
}

/// Completion event produced by [`VehicleSpawner::poll_spawns`].
#[derive(Clone, Debug, PartialEq)]
pub enum SpawnCompletion {
    Spawned {
        tag: u64,
        model: u64,
        purpose: SpawnPurpose,
        entity: u64,
        path: SpawnPath,
    },
    /// An async `Player` request failed/timed out and was automatically retried on cheat fallback.
    RetryingOnCheatFallback {
        tag: u64,
        model: u64,
        reason: &'static str,
    },
    Failed {
        tag: u64,
        model: u64,
        purpose: SpawnPurpose,
        reason: &'static str,
    },
}

// ---------------------------------------------------------------------------
// Engine `submit_vehicle_create` (`0x04ABE250`) ABI structs & callbacks
// ---------------------------------------------------------------------------

/// `0xC0`-byte (`align(16)`) request passed to `submit_vehicle_create` (`0x04ABE250`,
/// verified in `game_scarlett_master.exe` via `0x04ABE250 -> 0x04AB8920 -> 0x007920B0`;
/// ported from `src/hook.rs:6138-6177`).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct VehicleCreateRequest {
    pub model_hash64: u64,           // +0x00
    pub variation_group: u32,        // +0x08
    pub _pad0c: u32,                 // +0x0C
    pub extra_colors_ptr: u64,       // +0x10
    pub override_hash: u32,          // +0x18
    pub param_dc: u32,               // +0x1C (0xFFFF_FFFF)
    pub position: [f32; 4],          // +0x20 (x, y, z, 0.0)
    pub heading: f32,                // +0x30 (radians)
    pub initial_speed: f32,          // +0x34 (0.0)
    pub flag_38: u8,                 // +0x38 (1)
    pub flag_39: u8,                 // +0x39 (1)
    pub skip_euler_rot: u8,          // +0x3A (0)
    pub flag_3b: u8,                 // +0x3B (0)
    pub color_combo: i32,            // +0x3C (-1)
    pub _pad40: u32,                 // +0x40
    pub _pad44: u8,                  // +0x44
    pub flag_45: u8,                 // +0x45 (0)
    pub is_shop_item: u8,            // +0x46 (0)
    pub is_alt_item: u8,             // +0x47 (0)
    pub flag_48: u8,                 // +0x48 (1)
    pub _pad49: [u8; 7],             // +0x49..+0x50
    pub param_50: [f32; 2],          // +0x50 ([0.0, 3.0])
    pub _pad58: u64,                 // +0x58
    pub inline_mods_cap: u32,        // +0x60 (9)
    pub inline_mods_count: u32,      // +0x64 (0)
    pub inline_mods_ptr: *const u32, // +0x68 (must point to `inline_mods` on stack before call)
    pub inline_mods: [u32; 9],       // +0x70..+0x94
    pub _pad94: [u32; 3],            // +0x94..+0xA0
    pub rotation: [f32; 4],          // +0xA0 (Euler radians: [0, 0, yaw, 0])
    pub script_thread_id: u32,       // +0xB0 (0)
    pub param_b4: i32,               // +0xB4 (-1)
    pub param_b8: f32,               // +0xB8 (0.0)
    pub _padbc: u32,                 // +0xBC
}

const _: () = assert!(size_of::<VehicleCreateRequest>() == 0xC0);
const _: () = assert!(align_of::<VehicleCreateRequest>() == 16);

/// `0x60`-byte callback bundle of three 32-byte `rage::atFunctor` descriptors
/// forwarded by `0x04ABE250 -> 0x007920B0 -> 0x012BA500`.
#[repr(C)]
#[derive(Clone, Copy)]
struct VehicleCreateCallbacks {
    on_success: [u64; 4],
    on_fail: [u64; 4],
    aux: [u64; 4],
}

const _: () = assert!(size_of::<VehicleCreateCallbacks>() == 0x60);

/// Builds a validated `0xC0`-byte [`VehicleCreateRequest`] (world bounds from
/// `0x04AB8720`: `|x|, |y| < 32700`, `|z| < 2650`). Caller MUST set
/// `req.inline_mods_ptr = req.inline_mods.as_ptr()` right before calling
/// `submit_vehicle_create`.
pub fn build_vehicle_create_request(
    model_hash64: u64,
    pos: [f32; 3],
    heading_rad: f32,
) -> Option<VehicleCreateRequest> {
    if model_hash64 == 0
        || !pos.iter().all(|v| v.is_finite())
        || pos[0].abs() >= 32_700.0
        || pos[1].abs() >= 32_700.0
        || pos[2].abs() >= 2_650.0
    {
        return None;
    }
    let yaw = if heading_rad.is_finite() {
        heading_rad
    } else {
        0.0
    };
    // Avoid triggering engine `FindGroundZ` (`z <= -100.0`) on valid low coordinates.
    let z = pos[2].max(-99.0);
    Some(VehicleCreateRequest {
        model_hash64,
        variation_group: 0,
        _pad0c: 0,
        extra_colors_ptr: 0,
        override_hash: 0,
        param_dc: u32::MAX,
        position: [pos[0], pos[1], z, 0.0],
        heading: yaw,
        initial_speed: 0.0,
        flag_38: 1,
        flag_39: 1,
        skip_euler_rot: 0,
        flag_3b: 0,
        color_combo: -1,
        _pad40: 0,
        _pad44: 0,
        flag_45: 0,
        is_shop_item: 0,
        is_alt_item: 0,
        flag_48: 1,
        _pad49: [0; 7],
        param_50: [0.0, 3.0],
        _pad58: 0,
        inline_mods_cap: 9,
        inline_mods_count: 0,
        inline_mods_ptr: core::ptr::null(),
        inline_mods: [0; 9],
        _pad94: [0; 3],
        rotation: [0.0, 0.0, yaw, 0.0],
        script_thread_id: 0,
        param_b4: -1,
        param_b8: 0.0,
        _padbc: 0,
    })
}

// Engine callback queue (the engine's `atFunctor` trampolines call plain C/system functions).
static ASYNC_VEH_DONE_Q: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());
static HAS_ASYNC_VEH_DONE: AtomicBool = AtomicBool::new(false);

extern "system" fn async_veh_on_success(request_id: u32, veh_ptr: u64) {
    ASYNC_VEH_DONE_Q
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((request_id, veh_ptr));
    HAS_ASYNC_VEH_DONE.store(true, Ordering::Release);
}

extern "system" fn async_veh_on_fail(request_id: u32) {
    ASYNC_VEH_DONE_Q
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((request_id, 0));
    HAS_ASYNC_VEH_DONE.store(true, Ordering::Release);
}

extern "system" fn async_veh_aux(_request_id: u32) -> u8 {
    1
}

// ---------------------------------------------------------------------------
// Population bits, immobilizer, damage proof, and checked vehicle deletion
// ---------------------------------------------------------------------------

/// Encodes an internal population value (`0..=15`) into `entity + 0xE8` bits
/// `18..=21`, shifting the previous pop value into bits `22..=25` (matching
/// `entity_set_pop_from_params` `0x00F3DEB0`).
#[inline]
pub const fn encode_entity_pop_flags(cur: u32, pop: u8) -> u32 {
    let next = (pop & 0xF) as u32;
    let prev = (cur >> 18) & 0xF;
    if prev == next {
        return cur;
    }
    (cur & !0x03FC_0000) | (prev << 22) | (next << 18)
}

/// Reads `(current_pop, prev_pop)` from `ent + entity_pop_flags_off` (`+0xE8`).
#[inline]
pub fn read_entity_pop(
    ent: u64,
    slab: Option<&PoolSlab>,
    rvas: &RvaTable,
) -> Option<(u8, u8)> {
    let off = rvas.entity_pop_flags_off as usize;
    if (ent as usize) < USER_MIN_ADDR || off == 0 {
        return None;
    }
    let word = match slab {
        Some(s) => s.read_field_in_entity::<u32>(ent as usize, off)?,
        None => veh_read::<u32>((ent as usize).checked_add(off)?)?,
    };
    Some((((word >> 18) & 0xF) as u8, ((word >> 22) & 0xF) as u8))
}

/// Writes an internal population value (`1..=15`) into `ent + 0xE8`, returning
/// `Some((prev, next))`.
pub fn write_entity_pop(
    ent: u64,
    slab: Option<&PoolSlab>,
    rvas: &RvaTable,
    pop: u8,
) -> Option<(u8, u8)> {
    let off = rvas.entity_pop_flags_off as usize;
    if pop == 0 || (ent as usize) < USER_MIN_ADDR || off == 0 {
        return None;
    }
    let cur = match slab {
        Some(s) => s.read_field_in_entity::<u32>(ent as usize, off)?,
        None => veh_read::<u32>((ent as usize).checked_add(off)?)?,
    };
    let prev = ((cur >> 18) & 0xF) as u8;
    let next = pop & 0xF;
    if prev != next {
        let updated = encode_entity_pop_flags(cur, next);
        let ok = match slab {
            Some(s) => s.write_field_in_entity::<u32>(ent as usize, off, updated),
            None => (ent as usize)
                .checked_add(off)
                .is_some_and(|addr| veh_write::<u32>(addr, updated)),
        };
        if !ok {
            return None;
        }
    }
    Some((prev, next))
}

/// Toggles the 6 core `CDamageProofComponent` flags (`Bullets=0, Flames=1,
/// Collisions=2, Melee=3, NotDamagedByAnything=4, IgnoresExplosions=6`) on any
/// live `CEntity*` (`CPed*`, `CVehicle*`, `CObject*`).
pub fn call_damage_proof(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    slab: Option<&PoolSlab>,
    entity: u64,
    enable: bool,
) -> bool {
    if base == 0 || (entity as usize) < USER_MIN_ADDR {
        return false;
    }
    const PROOF_FLAGS: [u32; 6] = [0, 1, 2, 3, 4, 6];
    let fn_set_flag = resolve_rva(rvas, "set_damage_proof_comp_flag", RVA_SET_DAMAGE_PROOF_COMP_FLAG);
    let fn_get_comp = resolve_rva(rvas, "get_damage_proof_comp", RVA_GET_DAMAGE_PROOF_COMP);
    let fn_get_or_create = resolve_rva(
        rvas,
        "get_or_create_damage_proof_comp",
        RVA_GET_OR_CREATE_DAMAGE_PROOF_COMP,
    );

    if fn_set_flag != 0 && fn_get_comp != 0 && fn_get_or_create != 0 {
        let comp = if enable {
            // SAFETY: verified 1-arg `GetOrCreateDamageProofComp(CEntity*) -> comp*` (`src/hook.rs:10390`).
            let f: extern "system" fn(u64) -> u64 =
                unsafe { core::mem::transmute((base + fn_get_or_create) as usize) };
            f(entity)
        } else {
            let Some(ent_id) = read_entity_id(entity, slab, rvas) else {
                return false;
            };
            // SAFETY: verified 1-arg `GetDamageProofComp(u32 ent_id) -> comp*`.
            let f: extern "system" fn(u32) -> u64 =
                unsafe { core::mem::transmute((base + fn_get_comp) as usize) };
            f(ent_id)
        };
        if (comp as usize) >= USER_MIN_ADDR {
            // SAFETY: verified 3-arg `CDamageProofComponent::SetFlag(comp, flag, enable)`.
            let set_flag: extern "system" fn(u64, u32, u8) =
                unsafe { core::mem::transmute((base + fn_set_flag) as usize) };
            for flag in PROOF_FLAGS {
                set_flag(comp, flag, u8::from(enable));
            }
            return true;
        }
        return false;
    }

    let fn_ent_dp = resolve_rva(rvas, "set_entity_damage_proof", RVA_SET_ENTITY_DAMAGE_PROOF);
    if fn_ent_dp != 0 {
        // SAFETY: verified 3-arg `CEntity::SetDamageProofFlag(CEntity*, u32, u8)`.
        let f: extern "system" fn(u64, u32, u8) =
            unsafe { core::mem::transmute((base + fn_ent_dp) as usize) };
        for flag in PROOF_FLAGS {
            f(entity, flag, u8::from(enable));
        }
        return true;
    }
    false
}

/// Reads the raw ped-pool handle stored in `CVehicleSeatManager + 0xF30` (exclusive driver slot 0),
/// returning `None` if empty (`0x1_FFFF`) or unreadable.
pub fn read_vehicle_exclusive_driver_raw(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
) -> Option<u32> {
    if base == 0 || (veh as usize) < USER_MIN_ADDR {
        return None;
    }
    let sm = ecs_comp(
        gt,
        base,
        rvas,
        resolve_rva(rvas, "get_veh_seat_mgr", RVA_GET_VEH_SEAT_MGR),
        veh_slab,
        veh,
    )?;
    let off = resolve_rva(
        rvas,
        "veh_seat_mgr_excl_driver_off",
        OFF_VEH_SEAT_MGR_EXCL_DRIVER,
    );
    if off == 0 {
        return None;
    }
    let handle = veh_read::<u32>((sm + off) as usize)?;
    ((handle & 0x1_FFFF) != 0x1_FFFF).then_some(handle)
}

/// Designates `driver_ped` as the exclusive driver of `veh` via verified
/// `CVehicleSeatManager::SetExclusiveDriver(sm, ped, slot_idx)` (`0x04119B20`).
///
/// While set, GTA VI's `CTaskEnterVehicle` (`0x038510E0` at `0x03851309` -> `0x0411B0F0`)
/// routes friendly entering peds to passenger entry (`action = 9, flags[9] |= 4`) or
/// refuses driver-seat entry (`action = 5/6`), preventing carjacking or seat-0 takeover.
/// Returns `true` when read-back confirms slot 0 (`[sm + 0xF30]`) holds a non-empty ped handle.
pub fn set_vehicle_exclusive_driver(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    driver_ped: u64,
) -> bool {
    if base == 0 || (veh as usize) < USER_MIN_ADDR || (driver_ped as usize) < USER_MIN_ADDR {
        return false;
    }
    let Some(sm) = ecs_comp(
        gt,
        base,
        rvas,
        resolve_rva(rvas, "get_veh_seat_mgr", RVA_GET_VEH_SEAT_MGR),
        veh_slab,
        veh,
    ) else {
        return false;
    };
    let explicit = rvas.get("veh_set_exclusive_driver");
    let fn_set_excl = resolve_rva(
        rvas,
        "veh_set_exclusive_driver",
        RVA_VEH_SET_EXCLUSIVE_DRIVER,
    );
    if fn_set_excl == 0 {
        return false;
    }
    let Some(target) = base.checked_add(fn_set_excl) else {
        return false;
    };
    if explicit.is_none()
        && (veh_read::<u16>(base as usize) != Some(0x5A4D)
            || veh_read::<u8>(target as usize).is_none())
    {
        return false;
    }
    // SAFETY: verified lock-free, `scrThread`-free `CVehicleSeatManager::SetExclusiveDriver(sm, ped, slot_idx)` (`0x04119B20`).
    let set_excl: extern "system" fn(u64, u64, u32) =
        unsafe { core::mem::transmute(target as usize) };
    set_excl(sm, driver_ped, 0);
    set_excl(sm, 0, 1);

    let off = resolve_rva(
        rvas,
        "veh_seat_mgr_excl_driver_off",
        OFF_VEH_SEAT_MGR_EXCL_DRIVER,
    );
    if off != 0 {
        veh_read::<u32>((sm + off) as usize).is_some_and(|h| (h & 0x1_FFFF) != 0x1_FFFF)
    } else {
        true
    }
}

/// Clears both exclusive-driver slots (`[sm + 0xF30] = 0x0001FFFF_0001FFFF`) via verified
/// `veh_clear_exclusive_drivers` (`0x04119BC0`), restoring normal driver-seat entry when a
/// remote driver leaves a vehicle copy.
pub fn clear_vehicle_exclusive_drivers(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
) -> bool {
    if base == 0 || (veh as usize) < USER_MIN_ADDR {
        return false;
    }
    let Some(sm) = ecs_comp(
        gt,
        base,
        rvas,
        resolve_rva(rvas, "get_veh_seat_mgr", RVA_GET_VEH_SEAT_MGR),
        veh_slab,
        veh,
    ) else {
        return false;
    };
    let explicit = rvas.get("veh_clear_exclusive_drivers");
    let fn_clear_excl = resolve_rva(
        rvas,
        "veh_clear_exclusive_drivers",
        RVA_VEH_CLEAR_EXCLUSIVE_DRIVERS,
    );
    if fn_clear_excl == 0 {
        return false;
    }
    let Some(target) = base.checked_add(fn_clear_excl) else {
        return false;
    };
    if explicit.is_none()
        && (veh_read::<u16>(base as usize) != Some(0x5A4D)
            || veh_read::<u8>(target as usize).is_none())
    {
        return false;
    }
    // SAFETY: verified leaf `CVehicleSeatManager::ClearExclusiveDrivers(sm)` (`0x04119BC0`).
    let clear_excl: extern "system" fn(u64) =
        unsafe { core::mem::transmute(target as usize) };
    clear_excl(sm);
    true
}

/// Class-safe immobilizer / door unlock for spawned copies (S4 Part A Rank 5 fix 2):
/// - Layers 1 & 2 (door-lock + seat manager unlock) run on all vehicle classes.
/// - Layer 3 (variation comp flags + `veh_entry_state`) runs ONLY on Road/Bike.
/// - Raw Layer 4/5 fuel-comp function-pointer callbacks are NEVER invoked on aircraft.
pub fn unlock_vehicle_copy_safe(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
) {
    unlock_vehicle_copy_inner(gt, base, rvas, veh_slab, veh, true);
}

/// Like [`unlock_vehicle_copy_safe`], but **preserves** `CVehicleSeatManager + 0xF30`
/// exclusive-driver protection so warping a passenger into an actively-driven remote copy
/// never clears the remote driver's seat-0 protection.
pub fn unlock_vehicle_copy_keep_exclusive_driver(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
) {
    unlock_vehicle_copy_inner(gt, base, rvas, veh_slab, veh, false);
}

fn unlock_vehicle_copy_inner(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    clear_exclusive_drivers: bool,
) {
    if base == 0 || (veh as usize) < USER_MIN_ADDR {
        return;
    }
    let is_road = classify(veh, veh_slab, rvas).is_road_or_bike();

    // Layer 1: Real `VEHICLE::SET_VEHICLE_DOORS_LOCKED(&ScriptHandle, 1 = UNLOCKED)`
    // (`veh_set_lock_flag` `0x00FC4FD0`, handler `0x04A92FE0` -> door-lock comp `0x000F7490`).
    // NOTE: Do NOT touch `get_veh_door_lock_comp` (`0x04E9DBE0`, which is actually
    // `CVehicleLightsComponent`), `veh_set_doors_locked_direct` (`0x04A9D2E0`, actually
    // `SET_VEHICLE_INTERIORLIGHT`), or `veh_door_lock_set_state` (`0x019B8030`, actually
    // `SetSirenState`) — writing those wipes headlights, indicators, and sirens!
    let fn_doors_locked = resolve_rva(rvas, "veh_set_lock_flag", RVA_VEH_SET_LOCK_FLAG);
    if fn_doors_locked != 0
        && let Some(h) = get_script_handle(gt, base, rvas, veh)
    {
        // SAFETY: verified `VEHICLE::SET_VEHICLE_DOORS_LOCKED(*const ScriptHandle, u32 lock_state)`
        // (`0x00FC4FD0`, lock-free, game-thread safe).
        let f: extern "system" fn(*const ScriptHandle, u32) =
            unsafe { core::mem::transmute((base + fn_doors_locked) as usize) };
        f(&h, 1);
    }

    // Layer 2: Seat manager exclusive-driver & entry-lock flags
    if let Some(sm) = ecs_comp(
        gt,
        base,
        rvas,
        resolve_rva(rvas, "get_veh_seat_mgr", RVA_GET_VEH_SEAT_MGR),
        veh_slab,
        veh,
    ) {
        if clear_exclusive_drivers {
            let fn_clear_excl = resolve_rva(
                rvas,
                "veh_clear_exclusive_drivers",
                RVA_VEH_CLEAR_EXCLUSIVE_DRIVERS,
            );
            if fn_clear_excl != 0 {
                let f: extern "system" fn(u64) =
                    unsafe { core::mem::transmute((base + fn_clear_excl) as usize) };
                f(sm);
            }
        }
        let off_blk = resolve_rva(
            rvas,
            "veh_seat_mgr_block_entry_off",
            OFF_VEH_SEAT_MGR_BLOCK_ENTRY,
        );
        if off_blk != 0 && veh_read::<u8>((sm + off_blk) as usize).unwrap_or(0) != 0 {
            let _ = veh_write::<u8>((sm + off_blk) as usize, 0);
        }
        let off_10 = resolve_rva(rvas, "veh_seat_mgr_flags10_off", OFF_VEH_SEAT_MGR_FLAGS10);
        if off_10 != 0
            && let Some(cur) = veh_read::<u32>((sm + off_10) as usize)
            && (cur & 0x0800_0000) != 0
        {
            let _ = veh_write::<u32>((sm + off_10) as usize, cur & !0x0800_0000);
        }
        let off_14 = resolve_rva(rvas, "veh_seat_mgr_flags14_off", OFF_VEH_SEAT_MGR_FLAGS14);
        if off_14 != 0
            && let Some(cur) = veh_read::<u32>((sm + off_14) as usize)
            && (cur & 0x0000_0800) != 0
        {
            let _ = veh_write::<u32>((sm + off_14) as usize, cur & !0x0000_0800);
        }
        let off_lock = resolve_rva(rvas, "veh_seat_mgr_lock_off", OFF_VEH_SEAT_MGR_LOCK);
        if off_lock != 0 && veh_read::<u32>((sm + off_lock) as usize).unwrap_or(0) != 0 {
            let _ = veh_write::<u32>((sm + off_lock) as usize, 0);
        }
    }

    // Layer 3 (Road/Bike ONLY — skipped for aircraft/boats per S4 Rank 5 fix 2)
    if is_road {
        if let Some(vc) = ecs_comp(
            gt,
            base,
            rvas,
            resolve_rva(
                rvas,
                "get_veh_variation_comp_fast",
                RVA_GET_VEH_VARIATION_COMP_FAST,
            ),
            veh_slab,
            veh,
        ) {
            let off_vf = resolve_rva(rvas, "veh_var_comp_flags_off", OFF_VEH_VAR_COMP_FLAGS);
            if off_vf != 0
                && let Some(cur) = veh_read::<u32>((vc + off_vf) as usize)
                && (cur & 0x0002_0001) != 0
            {
                let _ = veh_write::<u32>((vc + off_vf) as usize, cur & !0x0002_0001);
            }
        }
        let off_es = resolve_rva(rvas, "veh_entry_state_off", OFF_VEH_ENTRY_STATE);
        if off_es != 0
            && let Some(cur) = veh_read::<u32>((veh + off_es) as usize)
        {
            // Clear entry-locked bits (bit 30 / bit 28) without disturbing pop bits 18..25.
            let next = cur & !0x5000_0000;
            if next != cur {
                let _ = veh_write::<u32>((veh + off_es) as usize, next);
            }
        }
    }
}

/// Unlocks `veh`, clears any pending task on `ped`, and seats `ped` directly into
/// `raw_seat` using the verified `SET_PED_INTO_VEHICLE_DIRECT` (`0x04C0_3280`) with
/// `get_ped_seat_warp_comp` (`0x01B6_1240`) + `warp_ped_into_vehicle` (`0x0162_8870`)
/// fallback.
///
/// Preserves exclusive-driver protection (`CVehicleSeatManager + 0xF30`) so seating a
/// passenger into an actively-driven remote copy never strips seat-0 protection.
pub fn warp_ped_into_vehicle_seat_raw(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    ped: u64,
    veh: u64,
    raw_seat: i32,
) -> bool {
    if base == 0 || (ped as usize) < USER_MIN_ADDR || (veh as usize) < USER_MIN_ADDR || raw_seat < 0 {
        return false;
    }

    // Ensure doors and entry-lock bits allow passenger entry while preserving exclusive driver.
    unlock_vehicle_copy_keep_exclusive_driver(gt, base, rvas, veh_slab, veh);

    // Clear any in-progress jack/entry task on the ped so seat attach never fights it.
    let fn_clear = resolve_rva(rvas, "clear_ped_tasks", RVA_CLEAR_PED_TASKS);
    if fn_clear != 0
        && let Some(ph) = get_script_handle(gt, base, rvas, ped)
    {
        // SAFETY: verified `TASK::CLEAR_PED_TASKS(*const ScriptHandle, u8 reset_loco)` (`0x044F_7490`).
        let clear: extern "system" fn(*const ScriptHandle, u8) =
            unsafe { core::mem::transmute((base + fn_clear) as usize) };
        clear(&ph, 0);
    }

    let fn_direct = resolve_rva(
        rvas,
        "set_ped_into_vehicle_direct",
        RVA_SET_PED_INTO_VEHICLE_DIRECT,
    );
    if fn_direct != 0 {
        // SAFETY: verified 4-arg `SET_PED_INTO_VEHICLE_DIRECT(CPed*, CVehicle*, 0, raw_seat)` (`0x04C0_3280`).
        let set_into: extern "system" fn(u64, u64, u8, i32) =
            unsafe { core::mem::transmute((base + fn_direct) as usize) };
        set_into(ped, veh, 0, raw_seat);
        return true;
    }

    let fn_comp = resolve_rva(rvas, "get_ped_seat_warp_comp", RVA_GET_PED_SEAT_WARP_COMP);
    let fn_warp = resolve_rva(rvas, "warp_ped_into_vehicle", RVA_WARP_PED_INTO_VEHICLE);
    if fn_comp != 0 && fn_warp != 0 {
        // SAFETY: verified `GetPedSeatWarpComp(CPed*) -> comp*` + `WarpPedIntoVehicle`.
        let get_comp: extern "system" fn(u64) -> u64 =
            unsafe { core::mem::transmute((base + fn_comp) as usize) };
        let comp = get_comp(ped);
        if (comp as usize) >= USER_MIN_ADDR {
            let warp: extern "system" fn(u64, u64, i32, u64, f32) =
                unsafe { core::mem::transmute((base + fn_warp) as usize) };
            warp(comp, veh, raw_seat, 0x10u64, -1.0);
            return true;
        }
    }

    false
}

/// Passenger-only wrapper around [`warp_ped_into_vehicle_seat_raw`] that verifies against
/// the vehicle's live raw driver seat (`resolve_driver_seat_idx`) and strictly refuses to
/// warp a ped into the driver seat (`raw_seat == driver_seat_raw`) or any negative seat.
pub fn warp_ped_into_passenger_seat_raw(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    ped: u64,
    veh: u64,
    raw_seat: i32,
) -> bool {
    if raw_seat < 0
        || base == 0
        || (ped as usize) < USER_MIN_ADDR
        || (veh as usize) < USER_MIN_ADDR
    {
        return false;
    }
    let driver_raw = crate::vehicle::ai::resolve_driver_seat_idx(gt, base, rvas, veh_slab, veh);
    if raw_seat == driver_raw {
        return false;
    }
    warp_ped_into_vehicle_seat_raw(gt, base, rvas, veh_slab, ped, veh, raw_seat)
}

/// Checks whether a vehicle entity ID names pool slot `idx` with `slot_flags`
/// (index in bits `0..=16`, kind `2` in `17..=21`, generation in `22..=31`
/// matching `slot_flags` bits `17..=26`).
#[inline]
pub const fn veh_id_names_slot(id: u32, idx: u32, slot_flags: u32) -> bool {
    (id & 0x1_FFFF) == idx
        && ((id >> 17) & 0x1F) == ENTITY_ID_KIND_VEH
        && (id >> 22) == ((slot_flags & GEN_MASK) >> GEN_SHIFT)
}

/// Verdict of [`destroy_vehicle_checked`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestroyVerdict {
    /// Queued deferred removal via `destroy_entity`.
    Removed,
    /// Not live in the vehicle pool (or slot recycled to another entity).
    Gone,
    /// Refused because `veh_delete_record` is missing (already torn down — calling
    /// `destroy_entity` again would crash the drain!).
    NoDeleteRecord,
    /// Already queued or being removed by the engine.
    AlreadyRemoving,
    /// Skipped because the local player is currently seated in this vehicle.
    LocalPlayerInside,
    /// Missing `destroy_entity` RVA.
    Unavailable,
}

/// Safely queues deferred destruction of a vehicle copy via `destroy_entity`
/// (`0x009EA7E0`) after validating pool liveness, slot generation match, and
/// `veh_delete_record` (`0x04DB6340`, `+0x6A0` removing mask `0xA` and `+0x6A4`
/// queued bit 0).
pub fn destroy_vehicle_checked(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    local_current_vehicle: Option<u64>,
) -> DestroyVerdict {
    let fn_destroy = resolve_rva(rvas, "destroy_entity", RVA_DESTROY_ENTITY);
    if base == 0 || fn_destroy == 0 {
        return DestroyVerdict::Unavailable;
    }
    if (veh as usize) < USER_MIN_ADDR {
        return DestroyVerdict::Gone;
    }
    if local_current_vehicle == Some(veh) {
        return DestroyVerdict::LocalPlayerInside;
    }
    let Some(id) = read_entity_id(veh, veh_slab, rvas) else {
        return DestroyVerdict::Gone;
    };
    if let Some(slab) = veh_slab {
        let Some((idx, fl)) = slab.slot_if_live(veh as usize, None) else {
            return DestroyVerdict::Gone;
        };
        if !veh_id_names_slot(id, idx, fl) {
            return DestroyVerdict::Gone;
        }
    }
    let fn_rec = resolve_rva(rvas, "veh_delete_record", RVA_VEH_DELETE_RECORD);
    if fn_rec != 0 {
        // SAFETY: verified leaf lookup `veh_delete_record(u32 entity_id) -> record*`.
        let get_rec: extern "system" fn(u32) -> u64 =
            unsafe { core::mem::transmute((base + fn_rec) as usize) };
        let rec = get_rec(id);
        if (rec as usize) < USER_MIN_ADDR {
            return DestroyVerdict::NoDeleteRecord;
        }
        let Some(rec_flags) = veh_read::<u32>((rec + VEH_REC_FLAGS_OFF) as usize) else {
            return DestroyVerdict::NoDeleteRecord;
        };
        let Some(rec_queued) = veh_read::<u32>((rec + VEH_REC_QUEUED_OFF) as usize) else {
            return DestroyVerdict::NoDeleteRecord;
        };
        if (rec_flags & VEH_REC_REMOVING_MASK) != 0 || (rec_queued & 1) != 0 {
            return DestroyVerdict::AlreadyRemoving;
        }
    }
    // SAFETY: verified `destroy_entity(CEntity*, 0)` deferred deletion on game thread.
    let destroy: extern "system" fn(u64, u8) =
        unsafe { core::mem::transmute((base + fn_destroy) as usize) };
    destroy(veh, 0);
    DestroyVerdict::Removed
}

/// Options for [`release_vehicle_copy`].
#[derive(Clone, Copy, Debug)]
pub struct ReleaseOptions {
    /// If `true`, queues checked deferred destruction (`destroy_vehicle_checked`).
    /// If `false`, releases mission ownership and leaves the vehicle in world as ambient (`pop = 5`).
    pub destroy: bool,
    /// Whether `carinput` was actively driving this copy (if so, writes neutral
    /// inputs once before release so `ci_resolve` clears stale values).
    pub was_carinput_active: bool,
    /// If `true` when releasing `carinput` without destroying, pulls handbrake once.
    pub leave_parked: bool,
    /// Local player's current vehicle pointer (if seated in `veh`, destruction is skipped).
    pub local_current_vehicle: Option<u64>,
}

impl Default for ReleaseOptions {
    fn default() -> Self {
        Self {
            destroy: true,
            was_carinput_active: false,
            leave_parked: false,
            local_current_vehicle: None,
        }
    }
}

/// Outcome of [`release_vehicle_copy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseResult {
    pub pop_demoted: bool,
    pub damage_proof_cleared: bool,
    pub destroy_verdict: Option<DestroyVerdict>,
}

/// Releases a spawned vehicle copy cleanly so NO `POPTYPE_MISSION = 7` /
/// `POPTYPE_PERMANENT = 6` mission vehicles are ever leaked:
/// 1. Releases `carinput` overrides (if road/bike) and disables `keep_engine_on_abandoned`.
/// 2. Clears damage proof (`call_damage_proof(false)`).
/// 3. Demotes population bits (`+0xE8` bits 18..21 -> `5` `POPTYPE_RANDOM_WANDER`).
/// 4. Invokes `set_vehicle_as_no_longer_needed_h(&mut aligned_h)` if populated in `rvas.json`.
/// 5. Optionally destroys via [`destroy_vehicle_checked`] when `opts.destroy == true`.
pub fn release_vehicle_copy(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    opts: &ReleaseOptions,
) -> ReleaseResult {
    if (veh as usize) < USER_MIN_ADDR {
        return ReleaseResult {
            pop_demoted: false,
            damage_proof_cleared: false,
            destroy_verdict: opts.destroy.then_some(DestroyVerdict::Gone),
        };
    }

    let is_road = classify(veh, veh_slab, rvas).is_road_or_bike();
    if opts.was_carinput_active && is_road {
        write_neutral_car_inputs(gt, base, rvas, veh_slab, veh, opts.leave_parked);
    }

    // Clear `keep_engine_on_abandoned` and optionally call `SET_VEHICLE_AS_NO_LONGER_NEEDED`.
    if let Some(mut handle) = get_script_handle(gt, base, rvas, veh) {
        let fn_keep_eng = resolve_rva(
            rvas,
            "veh_keep_engine_on_abandoned_h",
            RVA_VEH_KEEP_ENGINE_ON_ABANDONED_H,
        );
        if base != 0 && fn_keep_eng != 0 {
            let f: extern "system" fn(*const ScriptHandle, u8) =
                unsafe { core::mem::transmute((base + fn_keep_eng) as usize) };
            f(&handle, 0);
        }
        let fn_no_longer = resolve_rva(
            rvas,
            "set_vehicle_as_no_longer_needed_h",
            RVA_SET_VEHICLE_AS_NO_LONGER_NEEDED_H,
        );
        if base != 0 && fn_no_longer != 0 {
            // SAFETY: 16-byte-aligned `&mut ScriptHandle` per VISE ABI warning (zeros 16 B).
            // Gated to `0` by default until Test C3 confirms `scrThread`-free.
            let f: extern "system" fn(*mut ScriptHandle) =
                unsafe { core::mem::transmute((base + fn_no_longer) as usize) };
            f(&mut handle);
        }
    }

    let _ = clear_vehicle_exclusive_drivers(gt, base, rvas, veh_slab, veh);
    let damage_proof_cleared = call_damage_proof(gt, base, rvas, veh_slab, veh, false);
    let pop_demoted = write_entity_pop(veh, veh_slab, rvas, POPTYPE_RANDOM_WANDER).is_some();

    let destroy_verdict = if opts.destroy {
        Some(destroy_vehicle_checked(
            gt,
            base,
            rvas,
            veh_slab,
            veh,
            opts.local_current_vehicle,
        ))
    } else {
        None
    };

    ReleaseResult {
        pop_demoted,
        damage_proof_cleared,
        destroy_verdict,
    }
}

// ---------------------------------------------------------------------------
// Diagnostics collection (zero-syscall PoolSlab + Tier 2 reads)
// ---------------------------------------------------------------------------

/// Collects full diagnostics on any `submit_vehicle_create` rejection
/// (`out_status != 5`), matching S4 A.4 Rank 1 fix 2.
pub fn collect_spawn_diagnostics(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    model: u64,
    pos: [f32; 3],
    purpose: SpawnPurpose,
    out_status: u32,
    req_id: u32,
) -> SpawnDiagnostics {
    let mut pool_live = None;
    let mut pool_capacity = None;
    let mut mission_vehicle_count = None;

    if let Some(slab) = veh_slab {
        pool_capacity = Some(slab.max_count);
        let mut live = 0usize;
        let mut mission = 0usize;
        let pop_off = rvas.entity_pop_flags_off as usize;
        for slot in 0..slab.max_count {
            if let Some(fl) = slab.read_slot_flags(slot)
                && slab.is_flags_live(fl)
            {
                live += 1;
                if pop_off != 0
                    && let Some(word) = slab.read_field_at_slot::<u32>(slot, pop_off)
                {
                    let pop = ((word >> 18) & 0xF) as u8;
                    if pop == 6 || pop == 7 {
                        mission += 1;
                    }
                }
            }
        }
        pool_live = Some(live);
        mission_vehicle_count = Some(mission);
    } else if base != 0 && rvas.vehicle_pool != 0 {
        if let Some(pool) = veh_read::<u64>((base + rvas.vehicle_pool) as usize)
            .filter(|&p| (p as usize) >= USER_MIN_ADDR)
        {
            pool_capacity =
                veh_read::<u32>((pool + rvas.pool_max_count) as usize).map(|v| v as usize);
            pool_live =
                veh_read::<u32>((pool + rvas.pool_active_count) as usize).map(|v| v as usize);
        }
    }

    let fn_budget_mgr = resolve_rva(
        rvas,
        "veh_population_budget_mgr",
        RVA_VEH_POPULATION_BUDGET_MGR,
    );
    let veh_budget_mgr_value = if base != 0 && fn_budget_mgr != 0 {
        // SAFETY: verified `() -> u64` vehicle population budget manager getter (`0x0510C780`).
        let get_mgr: extern "system" fn() -> u64 =
            unsafe { core::mem::transmute((base + fn_budget_mgr) as usize) };
        let mgr = get_mgr();
        if (mgr as usize) >= USER_MIN_ADDR {
            veh_read::<u32>((mgr + 0xAC) as usize)
        } else {
            None
        }
    } else {
        None
    };

    SpawnDiagnostics {
        model,
        pos,
        purpose,
        out_status,
        req_id,
        pool_live,
        pool_capacity,
        mission_vehicle_count,
        veh_budget_mgr_value,
    }
}

// ---------------------------------------------------------------------------
// `VehicleSpawner`: manages async `submit_vehicle_create` + `spawn_cheat_vehicle` fallback
// ---------------------------------------------------------------------------

struct PendingAsyncSpawn {
    request_id: u32,
    tag: u64,
    model: u64,
    pos: [f32; 3],
    rot: [f32; 4],
    purpose: SpawnPurpose,
    submitted_at: Instant,
}

enum CheatFallbackPhase {
    Streaming {
        token: u32,
        ticks_left: u16,
    },
    AwaitingDrop {
        ticks_left: u16,
    },
}

struct PendingCheatFallback {
    tag: u64,
    model: u64,
    pos: [f32; 3],
    rot: [f32; 4],
    purpose: SpawnPurpose,
    prev_cheat_handle: u32,
    phase: CheatFallbackPhase,
}

/// Stateful game-thread vehicle copy spawner combining:
/// - Bounded concurrent `submit_vehicle_create` (`0x04ABE250`) requests, and
/// - Guaranteed `spawn_cheat_vehicle` (`0x03011D30`) fallback for [`SpawnPurpose::Player`].
///
/// Holds zero process-lifetime leaks: call [`VehicleSpawner::clear_all_state`]
/// on session leave/rejoin to release all streaming tokens and restore
/// `cheat_vehicle_handle` (fixing S4 A.2 #2 & Rank 5 fix 1).
#[derive(Default)]
pub struct VehicleSpawner {
    inflight_async: Vec<PendingAsyncSpawn>,
    cheat_fallback: Option<PendingCheatFallback>,
    /// Queue of `Player` spawns waiting for the single `cheat_vehicle_handle` fallback slot.
    cheat_queue: Vec<(u64, u64, [f32; 3], [f32; 4], SpawnPurpose)>,
}

impl VehicleSpawner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of currently in-flight async `submit_vehicle_create` requests.
    pub fn inflight_async_count(&self) -> usize {
        self.inflight_async.len()
    }

    /// Returns `true` if a `spawn_cheat_vehicle` fallback is currently in flight.
    pub fn has_cheat_fallback_inflight(&self) -> bool {
        self.cheat_fallback.is_some()
    }

    /// Resets all spawner state cleanly on session leave / direct rejoin:
    /// releases any active `strRequest` token, restores `cheat_vehicle_handle`,
    /// and drains stale callbacks from `ASYNC_VEH_DONE_Q` (destroying any late
    /// orphaned entities so mission vehicles never leak across sessions).
    pub fn clear_all_state(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        veh_slab: Option<&PoolSlab>,
    ) {
        self.inflight_async.clear();
        self.cheat_queue.clear();
        if let Some(mut job) = self.cheat_fallback.take() {
            if let CheatFallbackPhase::Streaming { ref mut token, .. } = job.phase {
                release_str_request(gt, base, rvas, token);
            }
            restore_cheat_handle_on_abort(base, rvas, job.prev_cheat_handle);
        }
        if HAS_ASYNC_VEH_DONE.swap(false, Ordering::AcqRel) {
            let stale = core::mem::take(
                &mut *ASYNC_VEH_DONE_Q.lock().unwrap_or_else(|e| e.into_inner()),
            );
            for (_req_id, veh_ptr) in stale {
                if (veh_ptr as usize) >= USER_MIN_ADDR {
                    let _ = release_vehicle_copy(
                        gt,
                        base,
                        rvas,
                        veh_slab,
                        veh_ptr,
                        &ReleaseOptions::default(),
                    );
                }
            }
        }
    }

    /// Polls completed async `submit_vehicle_create` callbacks, expires timed-out
    /// async requests (automatically retrying `Player` vehicles on cheat fallback!),
    /// and advances any pending `spawn_cheat_vehicle` streaming/drop job.
    pub fn poll_spawns(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        veh_slab: Option<&PoolSlab>,
    ) -> Vec<SpawnCompletion> {
        let mut out = Vec::new();

        // 1. Drain engine `submit_vehicle_create` completion callbacks.
        if HAS_ASYNC_VEH_DONE.load(Ordering::Acquire) {
            let done = core::mem::take(
                &mut *ASYNC_VEH_DONE_Q.lock().unwrap_or_else(|e| e.into_inner()),
            );
            for (req_id, veh_ptr) in done {
                let pending = self
                    .inflight_async
                    .iter()
                    .position(|p| p.request_id == req_id)
                    .map(|i| self.inflight_async.remove(i));
                let Some(p) = pending else {
                    if (veh_ptr as usize) >= USER_MIN_ADDR {
                        let _ = release_vehicle_copy(
                            gt,
                            base,
                            rvas,
                            veh_slab,
                            veh_ptr,
                            &ReleaseOptions::default(),
                        );
                    }
                    continue;
                };
                let live = (veh_ptr as usize) >= USER_MIN_ADDR
                    && veh_slab.map_or(true, |s| s.slot_if_live(veh_ptr as usize, None).is_some());
                if !live {
                    if p.purpose == SpawnPurpose::Player {
                        self.enqueue_or_start_cheat(
                            gt, base, rvas, veh_slab, p.tag, p.model, p.pos, p.rot, p.purpose,
                            &mut out,
                        );
                        out.push(SpawnCompletion::RetryingOnCheatFallback {
                            tag: p.tag,
                            model: p.model,
                            reason: "submit_vehicle_create callback failed/dead",
                        });
                    } else {
                        out.push(SpawnCompletion::Failed {
                            tag: p.tag,
                            model: p.model,
                            purpose: p.purpose,
                            reason: "submit_vehicle_create callback failed/dead",
                        });
                    }
                    continue;
                }
                finalize_spawned_vehicle(gt, base, rvas, veh_slab, veh_ptr, p.pos, p.rot, false);
                out.push(SpawnCompletion::Spawned {
                    tag: p.tag,
                    model: p.model,
                    purpose: p.purpose,
                    entity: veh_ptr,
                    path: SpawnPath::AsyncCreate,
                });
            }
        }

        // 2. Expire stale async requests (retry Player on cheat fallback!).
        let mut i = 0;
        while i < self.inflight_async.len() {
            if self.inflight_async[i].submitted_at.elapsed() >= ASYNC_VEH_TIMEOUT {
                let p = self.inflight_async.remove(i);
                if p.purpose == SpawnPurpose::Player {
                    self.enqueue_or_start_cheat(
                        gt, base, rvas, veh_slab, p.tag, p.model, p.pos, p.rot, p.purpose,
                        &mut out,
                    );
                    out.push(SpawnCompletion::RetryingOnCheatFallback {
                        tag: p.tag,
                        model: p.model,
                        reason: "submit_vehicle_create 10s timeout",
                    });
                } else {
                    out.push(SpawnCompletion::Failed {
                        tag: p.tag,
                        model: p.model,
                        purpose: p.purpose,
                        reason: "submit_vehicle_create 10s timeout",
                    });
                }
            } else {
                i += 1;
            }
        }

        if self.inflight_async.is_empty()
            && ASYNC_VEH_DONE_Q
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        {
            HAS_ASYNC_VEH_DONE.store(false, Ordering::Release);
        }

        // 3. Advance active `spawn_cheat_vehicle` fallback job.
        if let Some(mut job) = self.cheat_fallback.take() {
            let mut keep_job = false;
            match &mut job.phase {
                CheatFallbackPhase::Streaming { token, ticks_left } => {
                    let loaded = check_model_loaded(gt, base, rvas, token);
                    if loaded {
                        let entity = invoke_spawn_cheat_and_poll(
                            gt,
                            base,
                            rvas,
                            veh_slab,
                            job.model,
                            job.pos,
                            job.rot,
                            job.prev_cheat_handle,
                        );
                        release_str_request(gt, base, rvas, token);
                        if let Some(veh) = entity {
                            out.push(SpawnCompletion::Spawned {
                                tag: job.tag,
                                model: job.model,
                                purpose: job.purpose,
                                entity: veh,
                                path: SpawnPath::CheatFallback,
                            });
                        } else {
                            job.phase = CheatFallbackPhase::AwaitingDrop {
                                ticks_left: CHEAT_DROP_MAX_TICKS,
                            };
                            keep_job = true;
                        }
                    } else if *ticks_left > 1 {
                        *ticks_left -= 1;
                        keep_job = true;
                    } else {
                        release_str_request(gt, base, rvas, token);
                        restore_cheat_handle_on_abort(base, rvas, job.prev_cheat_handle);
                        out.push(SpawnCompletion::Failed {
                            tag: job.tag,
                            model: job.model,
                            purpose: job.purpose,
                            reason: "cheat fallback model streaming timed out",
                        });
                    }
                }
                CheatFallbackPhase::AwaitingDrop { ticks_left } => {
                    if let Some(veh) = try_collect_cheat_handle(
                        gt,
                        base,
                        rvas,
                        veh_slab,
                        job.pos,
                        job.rot,
                        job.prev_cheat_handle,
                    ) {
                        out.push(SpawnCompletion::Spawned {
                            tag: job.tag,
                            model: job.model,
                            purpose: job.purpose,
                            entity: veh,
                            path: SpawnPath::CheatFallback,
                        });
                    } else if *ticks_left > 1 {
                        *ticks_left -= 1;
                        keep_job = true;
                    } else {
                        restore_cheat_handle_on_abort(base, rvas, job.prev_cheat_handle);
                        out.push(SpawnCompletion::Failed {
                            tag: job.tag,
                            model: job.model,
                            purpose: job.purpose,
                            reason: "cheat fallback handle drop timed out",
                        });
                    }
                }
            }
            if keep_job {
                self.cheat_fallback = Some(job);
            }
        }

        // 4. Start next queued Player cheat fallback if slot just opened.
        while self.cheat_fallback.is_none() && !self.cheat_queue.is_empty() {
            let (tag, model, pos, rot, purpose) = self.cheat_queue.remove(0);
            match self.start_cheat_fallback(gt, base, rvas, veh_slab, tag, model, pos, rot, purpose)
            {
                CheatStartOutcome::Immediate(veh) => out.push(SpawnCompletion::Spawned {
                    tag,
                    model,
                    purpose,
                    entity: veh,
                    path: SpawnPath::CheatFallback,
                }),
                CheatStartOutcome::Pending => break,
                CheatStartOutcome::Failed(reason) => out.push(SpawnCompletion::Failed {
                    tag,
                    model,
                    purpose,
                    reason,
                }),
            }
        }

        out
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_or_start_cheat(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        veh_slab: Option<&PoolSlab>,
        tag: u64,
        model: u64,
        pos: [f32; 3],
        rot: [f32; 4],
        purpose: SpawnPurpose,
        out: &mut Vec<SpawnCompletion>,
    ) {
        if self.cheat_fallback.is_some() {
            if self.cheat_queue.len() < 16 {
                self.cheat_queue.push((tag, model, pos, rot, purpose));
            }
            return;
        }
        if let CheatStartOutcome::Immediate(veh) =
            self.start_cheat_fallback(gt, base, rvas, veh_slab, tag, model, pos, rot, purpose)
        {
            out.push(SpawnCompletion::Spawned {
                tag,
                model,
                purpose,
                entity: veh,
                path: SpawnPath::CheatFallback,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_cheat_fallback(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        veh_slab: Option<&PoolSlab>,
        tag: u64,
        model: u64,
        pos: [f32; 3],
        rot: [f32; 4],
        purpose: SpawnPurpose,
    ) -> CheatStartOutcome {
        let fn_spawn = resolve_rva(rvas, "spawn_cheat_vehicle", RVA_SPAWN_CHEAT_VEHICLE);
        let rva_handle = resolve_rva(rvas, "cheat_vehicle_handle", RVA_CHEAT_VEHICLE_HANDLE);
        if base == 0 || fn_spawn == 0 || rva_handle == 0 || model == 0 {
            return CheatStartOutcome::Failed("spawn_cheat_vehicle or cheat_vehicle_handle missing");
        }
        let prev_cheat_handle =
            veh_read::<u32>((base + rva_handle) as usize).unwrap_or(0x1_FFFF);

        // Pin & check streaming residency first (`spawn_cheat_vehicle` aborts if not resident).
        let model_id = resolve_model_id_any(gt, base, rvas, model);
        let fn_req = resolve_rva(rvas, "request_model_by_id", RVA_REQUEST_MODEL_BY_ID);
        let fn_has = resolve_rva(rvas, "has_model_loaded", RVA_HAS_MODEL_LOADED);
        if (model_id & 0x3F_FFFF) == 0x3F_FFFF || fn_req == 0 || fn_has == 0 {
            if let Some(veh) = invoke_spawn_cheat_and_poll(
                gt,
                base,
                rvas,
                veh_slab,
                model,
                pos,
                rot,
                prev_cheat_handle,
            ) {
                return CheatStartOutcome::Immediate(veh);
            }
            self.cheat_fallback = Some(PendingCheatFallback {
                tag,
                model,
                pos,
                rot,
                purpose,
                prev_cheat_handle,
                phase: CheatFallbackPhase::AwaitingDrop {
                    ticks_left: CHEAT_DROP_MAX_TICKS,
                },
            });
            return CheatStartOutcome::Pending;
        }

        let mut token: u32 = 0;
        // SAFETY: verified `request_model_by_id(*mut u32 token, u32 model_id)` (`src/hook.rs:12814`).
        let req_fn: extern "system" fn(*mut u32, u32) -> *mut u32 =
            unsafe { core::mem::transmute((base + fn_req) as usize) };
        req_fn(&mut token, model_id);

        if check_model_loaded(gt, base, rvas, &token) {
            let entity = invoke_spawn_cheat_and_poll(
                gt,
                base,
                rvas,
                veh_slab,
                model,
                pos,
                rot,
                prev_cheat_handle,
            );
            release_str_request(gt, base, rvas, &mut token);
            if let Some(veh) = entity {
                return CheatStartOutcome::Immediate(veh);
            }
            self.cheat_fallback = Some(PendingCheatFallback {
                tag,
                model,
                pos,
                rot,
                purpose,
                prev_cheat_handle,
                phase: CheatFallbackPhase::AwaitingDrop {
                    ticks_left: CHEAT_DROP_MAX_TICKS,
                },
            });
            CheatStartOutcome::Pending
        } else {
            self.cheat_fallback = Some(PendingCheatFallback {
                tag,
                model,
                pos,
                rot,
                purpose,
                prev_cheat_handle,
                phase: CheatFallbackPhase::Streaming {
                    token,
                    ticks_left: CHEAT_STREAM_MAX_TICKS,
                },
            });
            CheatStartOutcome::Pending
        }
    }
}

enum CheatStartOutcome {
    Immediate(u64),
    Pending,
    Failed(&'static str),
}

/// Spawns a vehicle copy on the game thread with guaranteed fallback for
/// [`SpawnPurpose::Player`]:
/// 1. Attempts async `submit_vehicle_create` (`0x04ABE250`).
/// 2. On ANY `out_status != 5` (or `req_id == u32::MAX`), collects full
///    [`SpawnDiagnostics`] (pool live/capacity, mission-vehicle count,
///    `mgr + 0xAC`, model, pos, `out_status`, `req_id`).
/// 3. For [`SpawnPurpose::Player`], ALWAYS falls back to `spawn_cheat_vehicle`
///    (`0x03011D30`) so a player's vehicle can never stay invisible.
/// 4. Never records a cooldown/lockout (`record_cooldown == false`) when
///    `build_vehicle_create_request` returns `None`.
#[allow(clippy::too_many_arguments)]
pub fn spawn_vehicle_copy(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    spawner: &mut VehicleSpawner,
    tag: u64,
    model: u64,
    pos: [f32; 3],
    rot: [f32; 4],
    purpose: SpawnPurpose,
) -> SpawnResult {
    let model_valid = model != 0;
    let rot = normalize_quat(rot);
    let yaw = heading_rad_from_quat(rot, 0.0);

    let fn_submit = resolve_rva(rvas, "submit_vehicle_create", RVA_SUBMIT_VEHICLE_CREATE);
    let outcome = if !model_valid {
        AsyncSubmitOutcome::RequestUnbuildable
    } else if base == 0 || fn_submit == 0 {
        AsyncSubmitOutcome::Unavailable
    } else if spawner.inflight_async.len() >= ASYNC_VEH_MAX_INFLIGHT {
        AsyncSubmitOutcome::QueueFull
    } else if let Some(mut req) = build_vehicle_create_request(model, pos, yaw) {
        req.inline_mods_ptr = req.inline_mods.as_ptr();
        let cbs = VehicleCreateCallbacks {
            on_success: [0, async_veh_on_success as *const () as usize as u64, 0, 0],
            on_fail: [0, async_veh_on_fail as *const () as usize as u64, 0, 0],
            aux: [0, async_veh_aux as *const () as usize as u64, 0, 0],
        };
        let mut out_status: u32 = 0;
        // SAFETY: verified `submit_vehicle_create(*mut VehicleCreateRequest /*0xC0 align 16*/,
        // *const VehicleCreateCallbacks /*0x60*/, *mut u32 out_status) -> u32 req_id` (`0x04ABE250`).
        let submit: extern "system" fn(
            *mut VehicleCreateRequest,
            *const VehicleCreateCallbacks,
            *mut u32,
        ) -> u32 = unsafe { core::mem::transmute((base + fn_submit) as usize) };
        let req_id = submit(&mut req, &cbs, &mut out_status);
        AsyncSubmitOutcome::Submitted { out_status, req_id }
    } else {
        AsyncSubmitOutcome::RequestUnbuildable
    };

    let decision = decide_spawn_action(purpose, outcome, model_valid);
    let diagnostics = match (decision, outcome) {
        (
            SpawnDecision::FallbackToCheat {
                log_diagnostics: true,
            }
            | SpawnDecision::Abort {
                log_diagnostics: true,
                ..
            },
            AsyncSubmitOutcome::Submitted { out_status, req_id },
        ) => Some(collect_spawn_diagnostics(
            gt, base, rvas, veh_slab, model, pos, purpose, out_status, req_id,
        )),
        _ => None,
    };

    match decision {
        SpawnDecision::PendingAsync { req_id } => {
            spawner.inflight_async.push(PendingAsyncSpawn {
                request_id: req_id,
                tag,
                model,
                pos,
                rot,
                purpose,
                submitted_at: Instant::now(),
            });
            HAS_ASYNC_VEH_DONE.store(true, Ordering::Release);
            SpawnResult::PendingAsync { req_id }
        }
        SpawnDecision::FallbackToCheat { .. } => {
            if spawner.cheat_fallback.is_some() {
                if spawner.cheat_queue.len() < 16 {
                    spawner.cheat_queue.push((tag, model, pos, rot, purpose));
                }
                return SpawnResult::PendingCheatFallback { diagnostics };
            }
            match spawner.start_cheat_fallback(
                gt, base, rvas, veh_slab, tag, model, pos, rot, purpose,
            ) {
                CheatStartOutcome::Immediate(entity) => SpawnResult::SpawnedImmediate {
                    entity,
                    path: SpawnPath::CheatFallback,
                    diagnostics,
                },
                CheatStartOutcome::Pending => SpawnResult::PendingCheatFallback { diagnostics },
                CheatStartOutcome::Failed(reason) => SpawnResult::Failed {
                    reason,
                    diagnostics,
                    record_cooldown: false,
                },
            }
        }
        SpawnDecision::Abort {
            record_cooldown, ..
        } => {
            let reason = match outcome {
                AsyncSubmitOutcome::RequestUnbuildable => "vehicle create request unbuildable",
                AsyncSubmitOutcome::QueueFull => "submit_vehicle_create inflight queue full",
                AsyncSubmitOutcome::Unavailable => "submit_vehicle_create unavailable",
                AsyncSubmitOutcome::Submitted { out_status, .. } => {
                    SpawnDiagnostics::status_reason(out_status)
                }
            };
            SpawnResult::Failed {
                reason,
                diagnostics,
                record_cooldown,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Internal cheat-fallback helpers
// ---------------------------------------------------------------------------

fn resolve_model_id_any(_gt: &GameThread, base: u64, rvas: &RvaTable, hash64: u64) -> u32 {
    let fn_get = resolve_rva(
        rvas,
        "get_model_id_from_hash64",
        RVA_GET_MODEL_ID_FROM_HASH64,
    );
    if base == 0 || fn_get == 0 || hash64 == 0 {
        return 0x3F_FFFF;
    }
    let get_id: extern "system" fn(u64, *mut u32, u32) =
        unsafe { core::mem::transmute((base + fn_get) as usize) };
    let mut model_id: u32 = 0x3F_FFFF;
    get_id(hash64, &mut model_id, 0);
    if (model_id & 0x3F_FFFF) == 0x3F_FFFF {
        get_id(hash64, &mut model_id, 1);
    }
    model_id
}

fn check_model_loaded(_gt: &GameThread, base: u64, rvas: &RvaTable, token: &u32) -> bool {
    let fn_has = resolve_rva(rvas, "has_model_loaded", RVA_HAS_MODEL_LOADED);
    if base == 0 || fn_has == 0 {
        return false;
    }
    let f: extern "system" fn(*const u32) -> u8 =
        unsafe { core::mem::transmute((base + fn_has) as usize) };
    f(token) != 0
}

fn release_str_request(_gt: &GameThread, base: u64, rvas: &RvaTable, token: &mut u32) {
    let fn_rel = resolve_rva(rvas, "release_model_request", RVA_RELEASE_MODEL_REQUEST);
    if (*token & 0x3FFF) != 0 && base != 0 && fn_rel != 0 {
        let rel: extern "system" fn(*mut u32) =
            unsafe { core::mem::transmute((base + fn_rel) as usize) };
        rel(token);
        *token = 0;
    }
}

fn detach_cheat_handle(base: u64, rvas: &RvaTable) {
    let rva_h = resolve_rva(rvas, "cheat_vehicle_handle", RVA_CHEAT_VEHICLE_HANDLE);
    if base == 0 || rva_h == 0 {
        return;
    }
    let addr = (base + rva_h) as usize;
    if let Some(cur) = veh_read::<u32>(addr) {
        let _ = veh_write::<u32>(addr, cur | 0x1_FFFF);
    }
}

fn restore_cheat_handle_on_abort(base: u64, rvas: &RvaTable, prev_handle: u32) {
    let rva_h = resolve_rva(rvas, "cheat_vehicle_handle", RVA_CHEAT_VEHICLE_HANDLE);
    if base == 0 || rva_h == 0 || (prev_handle & 0x1_FFFF) == 0x1_FFFF {
        return;
    }
    let addr = (base + rva_h) as usize;
    if veh_read::<u32>(addr).is_some_and(|cur| (cur & 0x1_FFFF) == 0x1_FFFF) {
        let _ = veh_write::<u32>(addr, prev_handle);
    }
}

fn restore_cheat_handle_after_spawn(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    copy: u64,
    prev_handle: u32,
) {
    let rva_h = resolve_rva(rvas, "cheat_vehicle_handle", RVA_CHEAT_VEHICLE_HANDLE);
    let fn_ent = resolve_rva(rvas, "get_entity_from_handle", RVA_GET_ENTITY_FROM_HANDLE);
    if base == 0 || rva_h == 0 || fn_ent == 0 {
        return;
    }
    let addr = (base + rva_h) as usize;
    let holds_copy = veh_read::<u32>(addr).is_some_and(|h| {
        if (h & 0x1_FFFF) == 0x1_FFFF {
            return false;
        }
        let get_ent: extern "system" fn(u32) -> u64 =
            unsafe { core::mem::transmute((base + fn_ent) as usize) };
        get_ent(h) == copy
    });
    if !holds_copy {
        return;
    }
    if (prev_handle & 0x1_FFFF) != 0x1_FFFF {
        let _ = veh_write::<u32>(addr, prev_handle);
    } else {
        detach_cheat_handle(base, rvas);
    }
}

#[allow(clippy::too_many_arguments)]
fn invoke_spawn_cheat_and_poll(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    model: u64,
    pos: [f32; 3],
    rot: [f32; 4],
    prev_handle: u32,
) -> Option<u64> {
    let fn_spawn = resolve_rva(rvas, "spawn_cheat_vehicle", RVA_SPAWN_CHEAT_VEHICLE);
    if base == 0 || fn_spawn == 0 {
        return None;
    }
    // Detach previous trainer vehicle handle first so `spawn_cheat_vehicle` NEVER deletes it!
    detach_cheat_handle(base, rvas);
    // SAFETY: verified 1-arg `spawn_cheat_vehicle(u64 model_hash64)` (`0x03011D30`).
    let f: extern "system" fn(u64) =
        unsafe { core::mem::transmute((base + fn_spawn) as usize) };
    f(model);
    try_collect_cheat_handle(gt, base, rvas, veh_slab, pos, rot, prev_handle)
}

fn try_collect_cheat_handle(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    pos: [f32; 3],
    rot: [f32; 4],
    prev_handle: u32,
) -> Option<u64> {
    let rva_h = resolve_rva(rvas, "cheat_vehicle_handle", RVA_CHEAT_VEHICLE_HANDLE);
    let fn_ent = resolve_rva(rvas, "get_entity_from_handle", RVA_GET_ENTITY_FROM_HANDLE);
    if base == 0 || rva_h == 0 || fn_ent == 0 {
        return None;
    }
    let after = veh_read::<u32>((base + rva_h) as usize)?;
    if (after & 0x1_FFFF) == 0x1_FFFF {
        return None;
    }
    let get_ent: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((base + fn_ent) as usize) };
    let veh = get_ent(after);
    if (veh as usize) < USER_MIN_ADDR {
        return None;
    }
    restore_cheat_handle_after_spawn(gt, base, rvas, veh, prev_handle);
    finalize_spawned_vehicle(gt, base, rvas, veh_slab, veh, pos, rot, true);
    Some(veh)
}

#[allow(clippy::too_many_arguments)]
fn finalize_spawned_vehicle(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    veh_slab: Option<&PoolSlab>,
    veh: u64,
    pos: [f32; 3],
    rot: [f32; 4],
    from_cheat: bool,
) {
    let (r, f, u) = basis_from_quat(rot);
    let mat = Mat34V {
        right: [r[0], r[1], r[2], 0.0],
        forward: [f[0], f[1], f[2], 0.0],
        up: [u[0], u[1], u[2], 0.0],
        pos_packed: pack_sector_pos(pos),
    };
    // Always `warp = false` on spawn placement to avoid `CPortalTracker` ring churn.
    let _ = set_matrix(gt, veh_slab, veh, &mat, false);
    if base != 0 && rvas.fn_get_phys_sync_comp != 0 && rvas.fn_commit_phys_sync != 0 {
        if let Some(id) = read_entity_id(veh, veh_slab, rvas) {
            let get_sync: extern "system" fn(u32) -> u64 =
                unsafe { core::mem::transmute((base + rvas.fn_get_phys_sync_comp) as usize) };
            let comp = get_sync(id);
            if (comp as usize) >= USER_MIN_ADDR {
                let commit: extern "system" fn(u64) =
                    unsafe { core::mem::transmute((base + rvas.fn_commit_phys_sync) as usize) };
                commit(comp);
            }
        }
    }
    unlock_vehicle_copy_safe(gt, base, rvas, veh_slab, veh);
    let _ = call_damage_proof(gt, base, rvas, veh_slab, veh, true);
    if from_cheat
        || !read_entity_pop(veh, veh_slab, rvas).is_some_and(|(p, _)| p == 6 || p == 7)
    {
        let _ = write_entity_pop(veh, veh_slab, rvas, POPTYPE_PERMANENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_spawn_always_ends_in_spawn_attempt_across_every_status() {
        // Accepted (out_status == 5, valid req_id) -> PendingAsync
        assert_eq!(
            decide_spawn_action(
                SpawnPurpose::Player,
                AsyncSubmitOutcome::Submitted {
                    out_status: 5,
                    req_id: 7
                },
                true
            ),
            SpawnDecision::PendingAsync { req_id: 7 }
        );

        // ANY non-5 status (1, 2, 3, 4, 0, 99) or u32::MAX req_id -> FallbackToCheat WITH diagnostics!
        for (status, req_id) in [
            (0, 0),
            (1, 0),
            (2, 0),
            (3, 0),
            (4, 0),
            (5, u32::MAX),
            (99, 12),
        ] {
            assert_eq!(
                decide_spawn_action(
                    SpawnPurpose::Player,
                    AsyncSubmitOutcome::Submitted {
                        out_status: status,
                        req_id
                    },
                    true
                ),
                SpawnDecision::FallbackToCheat {
                    log_diagnostics: true
                },
                "Player with status={status} req_id={req_id} must fall back to cheat & log diagnostics"
            );
        }

        // Unavailable, QueueFull, and high-altitude RequestUnbuildable -> FallbackToCheat!
        for outcome in [
            AsyncSubmitOutcome::Unavailable,
            AsyncSubmitOutcome::QueueFull,
            AsyncSubmitOutcome::RequestUnbuildable,
        ] {
            assert_eq!(
                decide_spawn_action(SpawnPurpose::Player, outcome, true),
                SpawnDecision::FallbackToCheat {
                    log_diagnostics: false
                },
                "Player with {outcome:?} must still fall back to cheat"
            );
        }

        // Invalid model (0) -> Abort without lockout
        assert_eq!(
            decide_spawn_action(
                SpawnPurpose::Player,
                AsyncSubmitOutcome::RequestUnbuildable,
                false
            ),
            SpawnDecision::Abort {
                log_diagnostics: false,
                record_cooldown: false
            }
        );
    }

    #[test]
    fn traffic_spawn_aborts_on_rejection_and_never_locks_out_on_unbuildable() {
        assert_eq!(
            decide_spawn_action(
                SpawnPurpose::Traffic,
                AsyncSubmitOutcome::Submitted {
                    out_status: 5,
                    req_id: 42
                },
                true
            ),
            SpawnDecision::PendingAsync { req_id: 42 }
        );

        // out_status == 2 -> Abort with diagnostics and cooldown
        assert_eq!(
            decide_spawn_action(
                SpawnPurpose::Traffic,
                AsyncSubmitOutcome::Submitted {
                    out_status: 2,
                    req_id: u32::MAX
                },
                true
            ),
            SpawnDecision::Abort {
                log_diagnostics: true,
                record_cooldown: true
            }
        );

        // RequestUnbuildable -> NEVER record a lockout (`record_cooldown == false`)!
        assert_eq!(
            decide_spawn_action(
                SpawnPurpose::Traffic,
                AsyncSubmitOutcome::RequestUnbuildable,
                true
            ),
            SpawnDecision::Abort {
                log_diagnostics: false,
                record_cooldown: false
            }
        );

        // QueueFull / Unavailable -> no lockout
        for outcome in [AsyncSubmitOutcome::QueueFull, AsyncSubmitOutcome::Unavailable] {
            assert_eq!(
                decide_spawn_action(SpawnPurpose::Traffic, outcome, true),
                SpawnDecision::Abort {
                    log_diagnostics: false,
                    record_cooldown: false
                }
            );
        }
    }

    #[test]
    fn build_vehicle_create_request_validates_bounds_and_clamps_low_z() {
        assert!(build_vehicle_create_request(0, [0.0, 0.0, 10.0], 0.0).is_none());
        assert!(build_vehicle_create_request(0x1234, [33_000.0, 0.0, 10.0], 0.0).is_none());
        assert!(build_vehicle_create_request(0x1234, [0.0, 0.0, 2_700.0], 0.0).is_none());
        assert!(build_vehicle_create_request(0x1234, [f32::NAN, 0.0, 10.0], 0.0).is_none());

        let req = build_vehicle_create_request(0x719E_595B_D68E_4625, [100.0, -200.0, -150.0], 1.25)
            .expect("valid request");
        assert_eq!(req.model_hash64, 0x719E_595B_D68E_4625);
        assert_eq!(req.position, [100.0, -200.0, -99.0, 0.0]);
        assert!((req.heading - 1.25).abs() < 1e-6);
        assert_eq!(req.inline_mods_cap, 9);
    }

    #[test]
    fn diagnostics_line_contains_all_s4_rank1_fields() {
        let diag = SpawnDiagnostics {
            model: 0x9861_6824_B640_027A,
            pos: [120.5, -340.2, 18.0],
            purpose: SpawnPurpose::Player,
            out_status: 2,
            req_id: u32::MAX,
            pool_live: Some(112),
            pool_capacity: Some(300),
            mission_vehicle_count: Some(14),
            veh_budget_mgr_value: Some(0),
        };
        let line = diag.format_line();
        assert!(line.contains("out_status=2"));
        assert!(line.contains("0x98616824b640027a"));
        assert!(line.contains("pool=112/300"));
        assert!(line.contains("mission_vehs(pop6/7)=14"));
        assert!(line.contains("budget_mgr+0xAC=0"));
        assert!(line.contains("req_id=0xffffffff"));
    }

    #[test]
    fn pop_flag_encoding_shifts_previous_pop_without_touching_other_bits() {
        // Other bits set: 0xA000_0005, current pop = 7 (bits 18..21), prev = 0
        let cur = 0xA000_0005 | (7 << 18);
        let next = encode_entity_pop_flags(cur, 5);
        assert_eq!(next & !0x03FC_0000, 0xA000_0005);
        assert_eq!((next >> 18) & 0xF, 5);
        assert_eq!((next >> 22) & 0xF, 7);
        // Writing same pop again is a no-op
        assert_eq!(encode_entity_pop_flags(next, 5), next);
    }

    #[test]
    fn veh_id_slot_generation_check() {
        // slot = 17, kind = 2, gen = 0x2A
        let id = 17u32 | (2u32 << 17) | (0x2Au32 << 22);
        let flags = 0x8000_0000u32 | (0x2Au32 << 17);
        assert!(veh_id_names_slot(id, 17, flags));
        // Recycled generation fails!
        assert!(!veh_id_names_slot(id, 17, 0x8000_0000u32 | (0x2Bu32 << 17)));
        // Wrong kind (ped = 3) fails!
        assert!(!veh_id_names_slot(17u32 | (3u32 << 17) | (0x2Au32 << 22), 17, flags));
    }
}
