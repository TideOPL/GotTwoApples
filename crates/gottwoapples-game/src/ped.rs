//! On-foot player synchronization game-access layer for GotTwoApples MP.
//!
//! Provides the game-thread-only building blocks consumed by the MP driver:
//! 1. [`read_local_player`] (and cached [`LocalPlayerReader`]): reads local ped
//!    position, heading, real engine velocity (`GET_ENTITY_SPEED_VECTOR`),
//!    MoveBlendRatio & gait, on-foot / in-vehicle + normalized seat, health &
//!    armour, verified S4 B.3 P0/P1 discrete states, weapon, and appearance model
//!    using zero-syscall Tier 1 [`PoolSlab`] / Tier 2 [`veh_read`] reads where
//!    offsets are known and thin game-thread natives only where needed.
//! 2. [`spawn_player_copy`] & [`despawn_player_copy`]: leak-proof async model
//!    streaming ([`ModelRequestBook`]), 4PlayersCoop AI lock (mission pop/owner,
//!    block non-temporary events, keep task, clear ambient tasks), configurable
//!    invincibility-to-AI damage proofs, and delete-record-checked despawn.
//! 3. [`apply_copy_movement`]: drives copies with far-horizon movement tasks
//!    using remote velocity + gait/MBR, speed-scaled teleport correction
//!    (`max(3.0 m, speed * 0.3 s)` on foot), bounded sprint move-rate catch-up,
//!    and animating-only soft convergence (`CEntity::SetPosition(..., bWarp=0)`).
//! 4. [`apply_discrete_state`]: replays verified discrete actions (timestamped
//!    one-shot jump/climb/vault at take-off pose, ragdoll + retrigger, standing &
//!    moving aim, `damage = 0` mirrored bullets, stance, emotes, direct vehicle
//!    seat enter/exit/shuffle, health/death) and gates unverified S4 B.3 natives
//!    (reload apply Test B2, animated vehicle enter/exit Test B3, ladder climb
//!    Test B4, cover apply Test B5, melee apply Test B6) behind the
//!    `ped-experimental-natives` feature flag (defaulting OFF).
//! 5. [`PedOrderBudget`]: per-frame movement task budget separate from traffic,
//!    ensuring remote friends are always served first.

pub mod loco;
pub mod looks;
pub mod model_req;
pub mod pose;
pub mod rvas;
pub mod skeleton;
pub mod state;
pub mod task_gate;
pub mod task_order;

use crate::entity::{
    GameThread, ScriptHandle, Vec4A, get_script_handle, read_matrix_in_slab, read_matrix_veh,
    read_velocity_with_handle, set_position_light, set_velocity_with_handle, teleport_entity,
};
use crate::mem::{PoolSlab, USER_MIN_ADDR, veh_read, veh_write};
use crate::pools::{EntityKey, extract_gen};
use crate::rva::RvaTable;

pub use loco::{
    ARRIVE_M, CMD_ID_ACHIEVE_HEADING, CMD_ID_GO_STRAIGHT, CONVERGE_MAX_STEP_M, CONVERGE_MIN_M,
    ConvergeStep, DEFAULT_DT_S, DEFAULT_FRIEND_ORDERS_PER_FRAME, DEFAULT_TRAFFIC_ORDERS_PER_FRAME,
    GO_STRAIGHT_NO_HEADING, GoOrder, LocoInput, LocoPlan, LocoSettings, NO_OFFSET_SNAP_MAX_M,
    ON_FOOT_SNAP_MIN_M, ON_FOOT_SNAP_SPEED_S, PedOrderBudget, PedOrderTier, SLIDE_M,
    SPRINT_RATE_ENGINE_MAX, SnapReason, TURN_TIMEOUT_MS, TurnOrder, Walker, blend_for_speed,
    correction_threshold_m, dist_3d, dist_xy, heading_delta_deg, heading_of, hermite, horizon_m,
    is_copy_animating, lead_point, lead_time_s, lerp_heading_deg, pick_blend,
    prioritize_ped_indices, slerp, soft_converge, speed_xy, sprint_move_rate, target_speed_mps,
};
pub use looks::{
    APPLY_COOLDOWN_TICKS, DressOutcome, DressPlan, EnqueueResult, ITEM_STREAM_TIMEOUT_TICKS,
    ItemStepOutcome, MAX_ENCODED_LOOKS_BYTES, MAX_LOOKS_ITEMS, MAX_PENDING_GLOBAL,
    MAX_PENDING_PER_PED, MetaPedItemQueue, MetaPedOps, MissingRvaLogOnce, OutfitApplyResult,
    PedLooks, WornItem, apply_ped_outfit, check_item_rvas, check_outfit_rvas, check_read_rvas,
    decode_looks_bytes, encode_looks_bytes, metaped_apply_replace_flag, ped_has_metaped,
    plan_dress, read_ped_looks, read_ped_outfit_hash, read_worn_items, remove_ped_categories,
    step_metaped_item_queue,
};
pub use model_req::{
    DEFAULT_MAX_INFLIGHT_MODELS, DEFAULT_MODEL_TIMEOUT_MS, ModelBookStats, ModelPoll,
    ModelRequestBook, ModelStreamingOps,
};
pub use rvas::{
    EXPERIMENTAL_NATIVES_ENABLED, GoStraightParams, INVALID_MODEL_ID, Mat44, NmRagdollParams,
    PedCreationParams, PlayAnimParams, ScriptTravelSpeed, ZERO_SCRIPT_HANDLE, resolve_optional_rva,
    resolve_rva,
};
pub use state::{
    AIR_ENGAGE_FRAMES, AIR_FALL_TIMEOUT_MS, AIR_TIMEOUT_MS, AIR_TRIGGER_MAX_DIST_M,
    AIR_XY_CONVERGE_MIN_M, AimAction, AimInput, AimPlan, AimStateMachine, AirAction, AirInput,
    AirPlan, AirTracker, CMD_ID_CLIMB, CMD_ID_GO_WHILE_AIMING, CMD_ID_JUMP, ClimbKind,
    DiscreteEvent, DiscreteFlags, EmoteState, INFERRED_JUMP_MIN_VZ_MPS, JumpEdgeStatus,
    LocalPedState, MAX_MOVE_BLEND_RATIO, PedDiscreteState, PedGait, PedStance,
    RAGDOLL_RETRIGGER_MS, RemotePedTarget, ShotBatch, TakeoffEvent, TakeoffKind, WirePlayerState,
    build_wire_flags, compute_bullet_segment, derive_discrete_state, detect_discrete_transitions,
    is_upward_air_jump, normalize_weapon_hash, ped_flag, plan_peer_shots, should_retrigger_ragdoll,
};
pub use task_gate::{
    PedTaskProbe, TASK_GATE_CHECKS, TaskGateCondition, UNSETTLED_TASK_FAULT_RVA, can_take_task,
    can_take_task_with_probe, task_gate_ready,
};
pub use task_order::{
    RVA_LOCK_ENTER, RVA_LOCK_LEAVE, RVA_NATIVE_LOCK, RVA_TASK_REGISTRY_GETTER_LEA,
    RVA_TASK_REGISTRY_LOCK, TaskLockOrder, with_task_lock_order,
};

// ---------------------------------------------------------------------------
// Game-access context & configuration types
// ---------------------------------------------------------------------------

/// Borrowed game-memory context passed into game-thread ped helpers.
///
/// Provide `ped_slab` / `veh_slab` whenever [`crate::pools::WorldPools`] has
/// validated them for the current frame so entity transforms, IDs, model
/// pointers, and liveness checks stay on the zero-syscall Tier 1 fast path.
#[derive(Clone, Copy)]
pub struct PedContext<'a> {
    pub base: u64,
    pub rvas: &'a RvaTable,
    pub ped_slab: Option<&'a PoolSlab>,
    pub veh_slab: Option<&'a PoolSlab>,
}

impl<'a> PedContext<'a> {
    #[inline]
    pub const fn new(
        base: u64,
        rvas: &'a RvaTable,
        ped_slab: Option<&'a PoolSlab>,
        veh_slab: Option<&'a PoolSlab>,
    ) -> Self {
        Self {
            base,
            rvas,
            ped_slab,
            veh_slab,
        }
    }
}

/// Damage-proof policy for spawned player copies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InvincibilityMode {
    /// No damage proofs set on spawn.
    None,
    /// Protects against ambient AI/world hazards (flames, collisions, melee,
    /// explosions) while leaving explicit network damage/health sync in charge.
    AiHazardsOnly,
    /// Full `CDamageProofComponent` lock (all 6 core proof bits: bullets,
    /// flames, collisions, melee, not-damaged-by-anything, explosions).
    #[default]
    Full,
}

/// 4PlayersCoop-style AI-lock recipe applied to remote player copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiLockOptions {
    /// Mark as mission entity (`POPTYPE_MISSION = 7`, mission owner `6`, pop
    /// bits `6` = `POPTYPE_PERMANENT`) so the ambient culler never deletes it.
    pub mission_entity: bool,
    /// `PED::SET_BLOCKING_OF_NON_TEMPORARY_EVENTS(&h, 1)` (`0x013CE0A0`).
    pub block_non_temporary_events: bool,
    /// `PED::SET_PED_KEEP_TASK(ped, 1)` (`0x02144690`).
    pub keep_task: bool,
    /// Clear spawn tasks/ambient anims via `CLEAR_PED_TASKS(&h, 1)` (`0x044F7490`)
    /// and zero AI flee flags (`0x02B838D0`).
    pub disable_ambient_anims_and_flee: bool,
}

impl Default for AiLockOptions {
    fn default() -> Self {
        Self {
            mission_entity: true,
            block_non_temporary_events: true,
            keep_task: true,
            disable_ambient_anims_and_flee: true,
        }
    }
}

/// Options controlling how [`spawn_player_copy`] creates and locks a ped copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopySpawnOptions {
    /// Whether this copy represents a remote friend (`Friend`) or traffic ped (`Traffic`).
    pub tier: PedOrderTier,
    /// AI-lock recipe applied right after spawn.
    pub ai_lock: AiLockOptions,
    /// Damage-proof invincibility mode.
    pub invincibility: InvincibilityMode,
    /// Optional fallback model hash (e.g. local player model or protagonist hash)
    /// used ONLY if `allow_fallback_while_loading` is true while the requested
    /// model streams asynchronously.
    pub fallback_model_hash: u64,
    /// If `false` (default), returns `Err(SpawnError::ModelLoading)` until the
    /// requested model finishes streaming; if `true`, spawns immediately with
    /// `fallback_model_hash` while keeping the async request running.
    pub allow_fallback_while_loading: bool,
    /// Optional MetaPed outfit preset hash (`0` = pick a random valid outfit).
    /// When set, `spawn_player_copy` attempts to dress the copy in this exact
    /// outfit immediately on spawn instead of flashing a random outfit first.
    pub initial_outfit_hash: u32,
}

impl Default for CopySpawnOptions {
    fn default() -> Self {
        Self {
            tier: PedOrderTier::Friend,
            ai_lock: AiLockOptions::default(),
            invincibility: InvincibilityMode::Full,
            fallback_model_hash: 0,
            allow_fallback_while_loading: false,
            initial_outfit_hash: 0,
        }
    }
}

/// Errors returned by [`spawn_player_copy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnError {
    /// Missing base address or required ped-creation RVAs.
    InvalidContext,
    /// Non-finite or out-of-bounds spawn position/heading.
    InvalidTransform,
    /// Model hash does not resolve to any valid `fwModelId`.
    ModelInvalid(u64),
    /// Async model request has been issued (or is already in-flight); retry next frame.
    ModelLoading(u64),
    /// Async model request book is full; retry after reaping.
    ModelQueueFull(u64),
    /// `create_ped_direct` returned null/invalid entity pointer.
    CreateFailed { model_id: u32 },
}

/// Result of [`despawn_player_copy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DespawnOutcome {
    /// Copy was already despawned or null.
    AlreadyGone,
    /// Copy was no longer live in the ped pool (cleaned up handle only).
    NotLiveInPool,
    /// Ped delete record was missing/already queued/removing; skipped
    /// `destroy_entity` to prevent the engine double-free crash (S4 C.5).
    SkippedUnsafeDeleteRecord,
    /// Released AI lock, proofs, vehicle seat, and submitted `destroy_entity`.
    Destroyed,
}

/// How much control [`apply_discrete_state`] leaves to [`apply_copy_movement`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WalkHold {
    #[default]
    Normal,
    Aiming,
    AirXyOnly,
    AirFallbackXyz,
    Emote,
    Busy,
    InVehicle,
}

/// Live handle & per-copy state machines for one spawned remote player copy.
#[derive(Clone, Debug)]
pub struct CopyHandle {
    pub entity: u64,
    pub entity_id: u32,
    pub key: Option<EntityKey>,
    pub script_handle: Option<ScriptHandle>,
    pub model_hash: u64,
    pub fw_model_id: u32,
    pub options: CopySpawnOptions,
    pub loco_settings: LocoSettings,
    pub walker: Walker,
    pub air: AirTracker,
    pub aim: AimStateMachine,
    pub walk_hold: WalkHold,
    pub loco_boosted: bool,
    pub applied_stance: PedStance,
    pub last_ragdoll_ms: Option<f64>,
    pub busy_until_ms: f64,
    pub active_emote: Option<EmoteState>,
    pub active_vehicle_ptr: u64,
    pub active_seat: Option<u8>,
    pub in_cover: bool,
    pub frame: u64,
    pub despawned: bool,
}

impl CopyHandle {
    /// Returns `true` when this handle points to a non-despawned entity.
    #[inline]
    pub const fn is_valid(&self) -> bool {
        !self.despawned && (self.entity as usize) >= USER_MIN_ADDR
    }

    /// Refreshes and caches the copy's [`ScriptHandle`] on the game thread.
    pub fn ensure_script_handle(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
    ) -> Option<ScriptHandle> {
        if let Some(h) = self.script_handle.filter(|h| h.is_valid()) {
            return Some(h);
        }
        let h = get_script_handle(gt, ctx.base, ctx.rvas, self.entity)?;
        self.script_handle = Some(h);
        Some(h)
    }

    /// O(1), zero-syscall liveness check against `ped_slab` (including ABA
    /// generation check when `key` was captured at spawn).
    pub fn is_live(&self, ped_slab: Option<&PoolSlab>) -> bool {
        if !self.is_valid() {
            return false;
        }
        let Some(slab) = ped_slab else {
            return true;
        };
        let expected_gen = self
            .key
            .map(|k| crate::pools::pack_gen_bits(k.generation));
        slab.slot_if_live(self.entity as usize, expected_gen)
            .is_some()
    }
}

/// Summary of what [`apply_copy_movement`] did on this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MovementOutcome {
    pub hold: WalkHold,
    pub snapped: Option<SnapReason>,
    pub snap_threshold_m: f32,
    pub err_m: f32,
    pub go_issued: bool,
    pub order_deferred: bool,
    pub applied_mbr: Option<f32>,
    pub converged_m: Option<f32>,
    pub move_rate: Option<f32>,
}

/// Options controlling [`apply_discrete_state`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiscreteApplyOptions {
    /// Enable verified jump/climb/vault replay (`TASK_JUMP` / `TASK_CLIMB`).
    pub sync_jump: bool,
    /// Enable verified aiming (`TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD`).
    pub sync_aim: bool,
    /// Enable verified mirrored `damage = 0` bullets (`SHOOT_SINGLE_BULLET_BETWEEN_COORDS`).
    pub sync_fire: bool,
    /// Enable verified ragdoll replay (`GIVE_PED_NM_MESSAGE`).
    pub sync_ragdoll: bool,
    /// Enable verified stance & emote replay (`set_ped_stance`, `TASK_PLAY_ANIM`).
    pub sync_stance_and_emote: bool,
    /// Enable verified direct vehicle seat attach/detach (`set_ped_into_vehicle_direct`).
    pub sync_vehicle_seat: bool,
    /// Runtime opt-in for unverified S4 B.3 natives (`MAKE_PED_RELOAD` Test B2,
    /// animated enter/exit Test B3, ladder climb Test B4, cover apply Test B5,
    /// melee apply Test B6). Defaults to `false` AND requires compile-time
    /// `feature = "ped-experimental-natives"`.
    pub enable_unverified_natives: bool,
}

impl Default for DiscreteApplyOptions {
    fn default() -> Self {
        Self {
            sync_jump: true,
            sync_aim: true,
            sync_fire: true,
            sync_ragdoll: true,
            sync_stance_and_emote: true,
            sync_vehicle_seat: true,
            enable_unverified_natives: false,
        }
    }
}

/// Summary of discrete actions executed by [`apply_discrete_state`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DiscreteApplyOutcome {
    pub hold: WalkHold,
    pub jump_triggered: bool,
    pub climb_triggered: bool,
    pub ragdoll_triggered: bool,
    pub bullets_fired: u16,
    pub aim_issued: bool,
    pub aim_cleared: bool,
    pub stance_changed: bool,
    pub emote_started: bool,
    pub emote_stopped: bool,
    pub vehicle_entered: bool,
    pub vehicle_exited: bool,
    pub killed: bool,
    /// Diagnostic disposition when a jump edge arrived this frame (`Some` on jump edges).
    pub jump_edge_status: Option<JumpEdgeStatus>,
    /// Distance (m) between copy and take-off position on a jump edge frame.
    pub jump_edge_dist_m: Option<f32>,
    /// `true` on the frame an active jump/climb/fall entered 12-frame XYZ fallback.
    pub air_entered_fallback: bool,
    /// Count of experimental/unverified native actions attempted (always 0
    /// unless compiled with `ped-experimental-natives` AND enabled in options).
    pub experimental_invoked: u16,
}

// ---------------------------------------------------------------------------
// Low-level Tier 1 / Tier 2 helpers (zero syscalls)
// ---------------------------------------------------------------------------

#[inline]
pub(crate) fn read_entity_field<T: Copy>(slab: Option<&PoolSlab>, ent: u64, off: u64) -> Option<T> {
    let ent_u = ent as usize;
    if ent_u < USER_MIN_ADDR {
        return None;
    }
    match slab {
        Some(s) => s
            .read_field_in_entity::<T>(ent_u, off as usize)
            .or_else(|| ent_u.checked_add(off as usize).and_then(veh_read::<T>)),
        None => ent_u.checked_add(off as usize).and_then(veh_read::<T>),
    }
}

#[inline]
fn write_entity_field<T: Copy>(slab: Option<&PoolSlab>, ent: u64, off: u64, val: T) -> bool {
    let ent_u = ent as usize;
    if ent_u < USER_MIN_ADDR {
        return false;
    }
    if let Some(s) = slab
        && s.write_field_in_entity::<T>(ent_u, off as usize, val)
    {
        return true;
    }
    ent_u
        .checked_add(off as usize)
        .is_some_and(|a| veh_write::<T>(a, val))
}

/// Encodes population type `pop` (`0..=15`) into `entity+0xE8`, shifting the
/// previous pop bits (`18..=21`) into bits `22..=25` (matches `0x00F3DEB0`).
#[inline]
pub const fn encode_entity_pop_flags(cur: u32, pop: u8) -> u32 {
    let next = (pop & 0xF) as u32;
    let prev = (cur >> 18) & 0xF;
    if prev == next {
        return cur;
    }
    (cur & !0x03FC_0000) | (prev << 22) | (next << 18)
}

#[inline]
fn read_entity_model_hash64(ctx: &PedContext<'_>, slab: Option<&PoolSlab>, ent: u64) -> u64 {
    let Some(mi) = read_entity_field::<u64>(slab, ent, ctx.rvas.entity_model_info_off) else {
        return 0;
    };
    let mi_u = mi as usize;
    if mi_u < USER_MIN_ADDR {
        return 0;
    }
    mi_u.checked_add(ctx.rvas.model_info_hash64_off as usize)
        .and_then(veh_read::<u64>)
        .unwrap_or(0)
}

/// Looks up an ECS component `(u32 ent_id) -> u64` on the game thread.
#[inline]
fn lookup_ecs_comp(_gt: &GameThread, base: u64, fn_rva: u64, ent_id: u32) -> Option<u64> {
    if base == 0 || fn_rva == 0 || ent_id == 0 {
        return None;
    }
    // SAFETY: verified 1-arg ECS component lookup `(u32 ent_id) -> comp*` on main thread.
    let f: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((base + fn_rva) as usize) };
    let comp = f(ent_id);
    ((comp as usize) >= USER_MIN_ADDR).then_some(comp)
}

/// Calls a verified `(CPed*) -> u8` predicate native on the game thread.
#[inline]
fn call_ped_bool(_gt: &GameThread, base: u64, fn_rva: u64, ped: u64) -> Option<bool> {
    if base == 0 || fn_rva == 0 || (ped as usize) < USER_MIN_ADDR {
        return None;
    }
    // SAFETY: verified 1-arg `(CPed*) -> u8` predicate on main thread.
    let f: extern "system" fn(u64) -> u8 =
        unsafe { core::mem::transmute((base + fn_rva) as usize) };
    Some(f(ped) != 0)
}

/// Calls a verified `(*const ScriptHandle) -> u8` predicate native on the game thread.
#[inline]
fn call_handle_bool(
    _gt: &GameThread,
    base: u64,
    fn_rva: u64,
    handle: ScriptHandle,
) -> Option<bool> {
    if base == 0 || fn_rva == 0 || !handle.is_valid() {
        return None;
    }
    // SAFETY: verified 1-arg `(*const ScriptHandle) -> u8` predicate on main thread.
    let f: extern "system" fn(*const ScriptHandle) -> u8 =
        unsafe { core::mem::transmute((base + fn_rva) as usize) };
    Some(f(&handle) != 0)
}

// ---------------------------------------------------------------------------
// 1. Local player reader (`read_local_player` + cached `LocalPlayerReader`)
// ---------------------------------------------------------------------------

/// Stateful local-player reader that caches the local ped's [`ScriptHandle`]
/// across frames (re-resolving only if the `CPed*` or `entity_id` changes) to
/// avoid redundant `GetScriptHandleForEntity` lookups (S5 §5.1).
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalPlayerReader {
    cached_ped: u64,
    cached_ent_id: u32,
    cached_handle: Option<ScriptHandle>,
}

impl LocalPlayerReader {
    pub const fn new() -> Self {
        Self {
            cached_ped: 0,
            cached_ent_id: 0,
            cached_handle: None,
        }
    }

    /// Reads the live [`LocalPedState`] on the game thread, reusing the cached
    /// [`ScriptHandle`] whenever the local ped pointer & entity ID are unchanged.
    pub fn read(&mut self, gt: &GameThread, ctx: &PedContext<'_>) -> Option<LocalPedState> {
        read_local_player_inner(gt, ctx, Some(self))
    }

    pub fn invalidate(&mut self) {
        self.cached_ped = 0;
        self.cached_ent_id = 0;
        self.cached_handle = None;
    }
}

/// Reads the local player ped's complete on-foot / vehicle state on the game
/// thread with zero memory syscalls.
///
/// Uses Tier 1 [`PoolSlab`] reads when `ctx.ped_slab` is provided, falling back
/// to Tier 2 VEH reads, and calls only the minimal verified natives for engine
/// velocity (`GET_ENTITY_SPEED_VECTOR`), MoveBlendRatio, armour, and S4 B.2/B.3
/// component predicates.
pub fn read_local_player(gt: &GameThread, ctx: &PedContext<'_>) -> Option<LocalPedState> {
    read_local_player_inner(gt, ctx, None)
}

fn read_local_player_inner(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    mut cache: Option<&mut LocalPlayerReader>,
) -> Option<LocalPedState> {
    if ctx.base == 0 || ctx.rvas.local_player_ped == 0 {
        return None;
    }
    let ped_addr = ctx.base.checked_add(ctx.rvas.local_player_ped)? as usize;
    let ped = veh_read::<u64>(ped_addr)?;
    if (ped as usize) < USER_MIN_ADDR {
        if let Some(c) = cache.as_deref_mut() {
            c.invalidate();
        }
        return None;
    }

    // 1. Transform (position & heading): Tier 1 PoolSlab (~3 ns) or Tier 2 VEH.
    let transform = match ctx.ped_slab {
        Some(slab) => read_matrix_in_slab(slab, ped as usize, ctx.rvas)
            .or_else(|| read_matrix_veh(ped as usize, ctx.rvas)),
        None => read_matrix_veh(ped as usize, ctx.rvas),
    }?;
    let pos = transform.pos;
    let heading_deg = transform.heading_deg();

    // 2. Entity ID & 64-bit appearance model hash.
    let ent_id = read_entity_field::<u32>(ctx.ped_slab, ped, ctx.rvas.ped_entity_id).unwrap_or(0);
    let model_hash = read_entity_model_hash64(ctx, ctx.ped_slab, ped);

    // 3. Cached or fresh ScriptHandle for velocity & handle-based predicates.
    let handle = if let Some(c) = cache.as_deref_mut() {
        if c.cached_ped == ped && c.cached_ent_id == ent_id && c.cached_handle.is_some() {
            c.cached_handle
        } else {
            let h = get_script_handle(gt, ctx.base, ctx.rvas, ped);
            c.cached_ped = ped;
            c.cached_ent_id = ent_id;
            c.cached_handle = h;
            h
        }
    } else {
        get_script_handle(gt, ctx.base, ctx.rvas, ped)
    };

    // 4. Real engine velocity via `ENTITY::GET_ENTITY_SPEED_VECTOR` (not finite diff).
    let vel = handle
        .and_then(|h| read_velocity_with_handle(gt, ctx.base, ctx.rvas, h))
        .unwrap_or([0.0; 3]);

    // 5. Vehicle occupancy + normalized seat (driver_seat -> 0 per S4 A.4 Rank 4).
    let vehicle_ptr = if ctx.rvas.current_vehicle != 0 {
        ctx.base
            .checked_add(ctx.rvas.current_vehicle)
            .and_then(|a| veh_read::<u64>(a as usize))
            .filter(|&v| (v as usize) >= USER_MIN_ADDR)
            .unwrap_or(0)
    } else {
        0
    };
    let on_foot = vehicle_ptr == 0;
    let seat = if on_foot {
        0
    } else {
        read_ped_seat_normalized(gt, ctx, vehicle_ptr, ped).unwrap_or(0)
    };

    // 6. Locomotion component: stance (+0x14/+0x18) + live MoveBlendRatio.
    let loco_rva = resolve_rva(ctx.rvas, "get_ped_loco_comp", rvas::RVA_GET_PED_LOCO_COMP);
    let loco_comp = lookup_ecs_comp(gt, ctx.base, loco_rva, ent_id);
    let stance = loco_comp
        .and_then(|c| {
            let cur = veh_read::<u32>((c + rvas::OFF_LOCO_STANCE_CURRENT) as usize)?;
            let tgt = veh_read::<u32>((c + rvas::OFF_LOCO_STANCE_TARGET) as usize)?;
            PedStance::from_loco_words(cur, tgt)
        })
        .unwrap_or(PedStance::Standing);

    let mbr_rva = resolve_rva(
        ctx.rvas,
        "get_ped_current_move_blend_ratio",
        rvas::RVA_GET_PED_CURRENT_MBR,
    );
    let move_blend_ratio = read_ped_current_mbr(gt, ctx.base, mbr_rva, ped)
        .or_else(|| {
            // Direct fallback from `loco + 0x1490` live 2D MBR vector (S4 B.2).
            let c = loco_comp?;
            let xy = veh_read::<[f32; 2]>((c + rvas::OFF_LOCO_LIVE_MBR_VEC2) as usize)?;
            (xy[0].is_finite() && xy[1].is_finite()).then(|| xy[0].hypot(xy[1]))
        })
        .unwrap_or(0.0)
        .clamp(0.0, MAX_MOVE_BLEND_RATIO);
    let gait = PedGait::from_mbr(move_blend_ratio);

    // 7. Health & armour (`CHealthComponent` + `PED::_GET_PED_TOTAL_ARMOUR`).
    let (health, max_health) = read_ped_health(gt, ctx, ped, false).unwrap_or((0.0, 0.0));
    let armour_rva = resolve_rva(
        ctx.rvas,
        "ped_get_total_armour",
        rvas::RVA_PED_GET_TOTAL_ARMOUR,
    );
    let armour = read_ped_total_armour(gt, ctx.base, armour_rva, ped).unwrap_or(0.0);

    // 8. S4 B.2 / B.3 cheap discrete predicates (1 ECS lookup -> multiple flags).
    let mut discrete = DiscreteFlags::EMPTY;

    // 8a. Single `ped_shooting_comp` (`0x04FA1860`) -> shooting, climbing, vaulting, falling.
    let shoot_comp_rva = resolve_rva(ctx.rvas, "ped_shooting_comp", rvas::RVA_PED_SHOOTING_COMP);
    if let Some(sc) = lookup_ecs_comp(gt, ctx.base, shoot_comp_rva, ent_id) {
        if veh_read::<u8>((sc + rvas::OFF_SHOOTING_COMP_SHOOTING) as usize)
            .is_some_and(|b| (b & rvas::MASK_SHOOTING_COMP_SHOOTING) != 0)
        {
            discrete.set(DiscreteFlags::SHOOTING, true);
        }
        if veh_read::<u8>((sc + rvas::OFF_SHOOTING_COMP_CLIMBING) as usize)
            .is_some_and(|b| (b & rvas::MASK_SHOOTING_COMP_CLIMBING) != 0)
        {
            discrete.set(DiscreteFlags::CLIMBING, true);
        }
        if veh_read::<u8>((sc + rvas::OFF_SHOOTING_COMP_VAULTING) as usize)
            .is_some_and(|b| (b & rvas::MASK_SHOOTING_COMP_VAULTING) != 0)
        {
            discrete.set(DiscreteFlags::VAULTING, true);
        }
        if veh_read::<u8>((sc + rvas::OFF_SHOOTING_COMP_FALLING) as usize)
            .is_some_and(|b| (b & rvas::MASK_SHOOTING_COMP_FALLING) != 0)
        {
            discrete.set(DiscreteFlags::FALLING, true);
        }
    } else {
        // Fallback to individual verified leaf predicates if component getter unavailable.
        let r_shoot = resolve_rva(ctx.rvas, "ped_is_shooting", rvas::RVA_PED_IS_SHOOTING);
        let r_climb = resolve_rva(ctx.rvas, "ped_is_climbing", rvas::RVA_PED_IS_CLIMBING);
        let r_vault = resolve_rva(ctx.rvas, "ped_is_vaulting", rvas::RVA_PED_IS_VAULTING);
        let r_fall = resolve_rva(ctx.rvas, "ped_is_falling", rvas::RVA_PED_IS_FALLING);
        if call_ped_bool(gt, ctx.base, r_shoot, ped) == Some(true) {
            discrete.set(DiscreteFlags::SHOOTING, true);
        }
        if call_ped_bool(gt, ctx.base, r_climb, ped) == Some(true) {
            discrete.set(DiscreteFlags::CLIMBING, true);
        }
        if call_ped_bool(gt, ctx.base, r_vault, ped) == Some(true) {
            discrete.set(DiscreteFlags::VAULTING, true);
        }
        if call_ped_bool(gt, ctx.base, r_fall, ped) == Some(true) {
            discrete.set(DiscreteFlags::FALLING, true);
        }
    }

    // 8b. Jumping & sprinting (`IS_PED_JUMPING`, `IS_PED_SPRINTING`).
    let mut native_jumping = false;
    if on_foot {
        let r_jump = resolve_rva(ctx.rvas, "ped_is_jumping", rvas::RVA_PED_IS_JUMPING);
        let r_sprint = resolve_rva(ctx.rvas, "ped_is_sprinting", rvas::RVA_PED_IS_SPRINTING);
        if call_ped_bool(gt, ctx.base, r_jump, ped) == Some(true) {
            native_jumping = true;
            discrete.set(DiscreteFlags::JUMPING, true);
        }
        if call_ped_bool(gt, ctx.base, r_sprint, ped) == Some(true) {
            discrete.set(DiscreteFlags::SPRINTING, true);
        }
    }

    // 8c. Single `get_ped_ragdoll_comp` (`0x04E63D10`) -> in-air + swimming.
    let rag_comp_rva = resolve_rva(
        ctx.rvas,
        "get_ped_ragdoll_comp",
        rvas::RVA_GET_PED_RAGDOLL_COMP,
    );
    if let Some(rc) = lookup_ecs_comp(gt, ctx.base, rag_comp_rva, ent_id)
        && let Some(flags_b) = veh_read::<u8>((rc + rvas::OFF_RAGDOLL_COMP_FLAGS) as usize)
    {
        if (flags_b & rvas::MASK_RAGDOLL_COMP_IN_AIR) != 0 {
            discrete.set(DiscreteFlags::IN_AIR, true);
        }
        if (flags_b & rvas::MASK_RAGDOLL_COMP_SWIMMING) != 0 {
            discrete.set(DiscreteFlags::SWIMMING, true);
        }
    }

    // 8d. Ragdoll state (`ped_ragdoll_state_comp` `+0x4AC & 0xF == 6`).
    let rag_state_rva = resolve_rva(
        ctx.rvas,
        "ped_ragdoll_state_comp",
        rvas::RVA_PED_RAGDOLL_STATE_COMP,
    );
    if let Some(rs) = lookup_ecs_comp(gt, ctx.base, rag_state_rva, ent_id)
        && veh_read::<u32>((rs + rvas::OFF_RAGDOLL_STATE_WORD) as usize)
            .is_some_and(|w| (w & 0xF) == rvas::RAGDOLL_STATE_RAGDOLLING)
    {
        discrete.set(DiscreteFlags::RAGDOLL, true);
    }

    // 8e. Underwater (`entity_water_comp` `+0x44 == 1.0`, fallback `IS_PED_SWIMMING_UNDER_WATER`).
    let water_comp_rva = resolve_rva(ctx.rvas, "entity_water_comp", rvas::RVA_ENTITY_WATER_COMP);
    let under_water = if let Some(wc) = lookup_ecs_comp(gt, ctx.base, water_comp_rva, ent_id) {
        veh_read::<f32>((wc + rvas::OFF_WATER_COMP_SUBMERGED) as usize)
            .is_some_and(|v| v.is_finite() && v >= 0.999)
    } else {
        let r_uw = resolve_rva(
            ctx.rvas,
            "ped_is_swimming_under_water",
            rvas::RVA_PED_IS_SWIMMING_UNDER_WATER,
        );
        call_ped_bool(gt, ctx.base, r_uw, ped).unwrap_or(false)
    };
    if under_water {
        discrete.set(DiscreteFlags::UNDER_WATER, true);
    }

    // 8f. Aiming (`PLAYER::IS_PLAYER_FREE_AIMING(0)` + `get_player_comp` lock-on bit).
    if on_foot && is_local_player_aiming(gt, ctx, ent_id) {
        discrete.set(DiscreteFlags::AIMING, true);
    }

    // 8g. Reloading (`PED::IS_PED_RELOADING(&handle)` `0x02144A40`).
    if on_foot
        && let Some(h) = handle
    {
        let r_rel = resolve_rva(ctx.rvas, "is_ped_reloading_h", rvas::RVA_IS_PED_RELOADING_H);
        if call_handle_bool(gt, ctx.base, r_rel, h) == Some(true) {
            discrete.set(DiscreteFlags::RELOADING, true);
        }
    }

    // 8h. Optional / unextracted S4 B.3 P1 readers (active immediately if `rvas.json` supplies them).
    if let Some(r_cov) = resolve_optional_rva(ctx.rvas, "ped_is_in_cover")
        && call_ped_bool(gt, ctx.base, r_cov, ped) == Some(true)
    {
        discrete.set(DiscreteFlags::IN_COVER, true);
        if let Some(r_left) = resolve_optional_rva(ctx.rvas, "ped_is_in_cover_facing_left")
            && call_ped_bool(gt, ctx.base, r_left, ped) == Some(true)
        {
            discrete.set(DiscreteFlags::COVER_FACING_LEFT, true);
        }
    }
    if let Some(r_melee) = resolve_optional_rva(ctx.rvas, "ped_is_in_melee")
        && call_ped_bool(gt, ctx.base, r_melee, ped) == Some(true)
    {
        discrete.set(DiscreteFlags::MELEE, true);
    }
    if let Some(r_enter) = resolve_optional_rva(ctx.rvas, "ped_is_getting_into_vehicle")
        && call_ped_bool(gt, ctx.base, r_enter, ped) == Some(true)
    {
        discrete.set(DiscreteFlags::ENTERING_VEHICLE, true);
    }
    if let Some(r_exit) = resolve_optional_rva(ctx.rvas, "ped_is_leaving_vehicle")
        && call_ped_bool(gt, ctx.base, r_exit, ped) == Some(true)
    {
        discrete.set(DiscreteFlags::EXITING_VEHICLE, true);
    }

    // 8i. Death check from `CHealthComponent`.
    if max_health > 0.0 && health <= 0.0 {
        discrete.set(DiscreteFlags::DEAD, true);
    }

    // 8j. Standing-jump fallback: if `PED::IS_PED_JUMPING` stays false on a standing hop
    // while the ped is genuinely airborne with strong upward velocity (`vel[2] > 1.2 m/s`),
    // promote `JUMPING` so the wire state and takeoff rising edge fire immediately.
    let inferred_jumping =
        !discrete.contains(DiscreteFlags::JUMPING) && is_upward_air_jump(on_foot, discrete, vel[2]);
    if inferred_jumping {
        discrete.set(DiscreteFlags::JUMPING, true);
    }

    // 9. Active equipped weapon hash (human unarmed normalized to 0).
    let weapon_hash = read_ped_weapon_hash(gt, ctx, ent_id);

    let flags = build_wire_flags(on_foot, discrete, stance);
    let state_id = derive_discrete_state(discrete, on_foot, move_blend_ratio, stance);

    Some(LocalPedState {
        entity: ped,
        entity_id: ent_id,
        pos,
        heading_deg,
        vel,
        move_blend_ratio,
        gait,
        on_foot,
        vehicle_ptr,
        seat,
        health,
        max_health,
        armour,
        stance,
        flags,
        discrete_flags: discrete,
        native_jumping,
        inferred_jumping,
        state_id,
        model_hash,
        weapon_hash,
        aim_target: None,
        emote: None,
    })
}

fn read_ped_current_mbr(
    _gt: &GameThread,
    base: u64,
    fn_rva: u64,
    ped: u64,
) -> Option<f32> {
    if base == 0 || fn_rva == 0 || (ped as usize) < USER_MIN_ADDR {
        return None;
    }
    let mut mx = 0.0f32;
    let mut my = 0.0f32;
    // SAFETY: verified `PED::GET_PED_CURRENT_MOVE_BLEND_RATIO(CPed*, *mut f32, *mut f32) -> u8`.
    let f: extern "system" fn(u64, *mut f32, *mut f32) -> u8 =
        unsafe { core::mem::transmute((base + fn_rva) as usize) };
    if f(ped, &mut mx, &mut my) != 0 && mx.is_finite() && my.is_finite() {
        Some(mx.hypot(my))
    } else {
        None
    }
}

fn read_ped_health(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    create: bool,
) -> Option<(f32, f32)> {
    let rva_hc = resolve_rva(
        ctx.rvas,
        "get_ped_health_comp",
        rvas::RVA_GET_PED_HEALTH_COMP,
    );
    if ctx.base == 0
        || rva_hc == 0
        || (ped as usize) < USER_MIN_ADDR
        || ctx.rvas.health_comp_cur_off == 0
        || ctx.rvas.health_comp_max_off == 0
    {
        return None;
    }
    // SAFETY: verified `get_ped_health_comp(CPed*, u8 create) -> CHealthComponent*`.
    let get_hc: extern "system" fn(u64, u8) -> u64 =
        unsafe { core::mem::transmute((ctx.base + rva_hc) as usize) };
    let hc = get_hc(ped, u8::from(create));
    if (hc as usize) < USER_MIN_ADDR {
        return None;
    }
    let cur = veh_read::<f32>((hc + ctx.rvas.health_comp_cur_off) as usize)?;
    let max = veh_read::<f32>((hc + ctx.rvas.health_comp_max_off) as usize)?;
    if !cur.is_finite()
        || !max.is_finite()
        || max < 0.0
        || max > 1.0e7
        || cur < -1000.0
        || cur > 1.0e7
    {
        return None;
    }
    Some((cur, max))
}

fn read_ped_total_armour(_gt: &GameThread, base: u64, fn_rva: u64, ped: u64) -> Option<f32> {
    if base == 0 || fn_rva == 0 || (ped as usize) < USER_MIN_ADDR {
        return None;
    }
    // SAFETY: verified `PED::_GET_PED_TOTAL_ARMOUR(CPed*) -> f32` (`0x05E8F2C0`).
    let f: extern "system" fn(u64) -> f32 =
        unsafe { core::mem::transmute((base + fn_rva) as usize) };
    let val = f(ped);
    (val.is_finite() && (0.0..=10_000.0).contains(&val)).then_some(val)
}

fn is_local_player_aiming(gt: &GameThread, ctx: &PedContext<'_>, ent_id: u32) -> bool {
    let r_aim = resolve_rva(
        ctx.rvas,
        "is_player_free_aiming",
        rvas::RVA_IS_PLAYER_FREE_AIMING,
    );
    if ctx.base != 0 && r_aim != 0 {
        // SAFETY: verified `PLAYER::IS_PLAYER_FREE_AIMING(i32 player_idx) -> u8`.
        let f: extern "system" fn(i32) -> u8 =
            unsafe { core::mem::transmute((ctx.base + r_aim) as usize) };
        if f(0) != 0 {
            return true;
        }
    }
    let r_pc = resolve_rva(ctx.rvas, "get_player_comp", rvas::RVA_GET_PLAYER_COMP);
    if let Some(comp) = lookup_ecs_comp(gt, ctx.base, r_pc, ent_id)
        && let Some(tgt) = veh_read::<u64>((comp + rvas::OFF_PLAYER_COMP_TARGET_PTR) as usize)
        && (tgt as usize) >= USER_MIN_ADDR
        && veh_read::<u8>((tgt + rvas::OFF_PLAYER_TARGET_AIM_FLAG) as usize)
            .is_some_and(|b| (b & 1) != 0)
    {
        return true;
    }
    false
}

fn read_ped_weapon_hash(gt: &GameThread, ctx: &PedContext<'_>, ent_id: u32) -> u32 {
    let r_mgr = resolve_rva(ctx.rvas, "get_ped_weapon_mgr", rvas::RVA_GET_PED_WEAPON_MGR);
    let r_cur = resolve_rva(
        ctx.rvas,
        "get_current_weapon",
        rvas::RVA_GET_CURRENT_WEAPON,
    );
    let Some(mgr) = lookup_ecs_comp(gt, ctx.base, r_mgr, ent_id) else {
        return 0;
    };
    if r_cur == 0 {
        return 0;
    }
    let active_slot_off = resolve_rva(
        ctx.rvas,
        "wep_mgr_active_slot",
        rvas::OFF_WEP_MGR_ACTIVE_SLOT,
    );
    let item_info_hash_off =
        resolve_rva(ctx.rvas, "item_info_hash", rvas::OFF_ITEM_INFO_HASH);
    // SAFETY: verified `get_current_weapon(mgr + active_slot_off, 0) -> CWeapon*`.
    let get_cur: extern "system" fn(u64, u32) -> u64 =
        unsafe { core::mem::transmute((ctx.base + r_cur) as usize) };
    let cur = get_cur(mgr + active_slot_off, 0);
    if (cur as usize) < USER_MIN_ADDR {
        return 0;
    }
    let raw = veh_read::<u64>((cur + rvas::OFF_WEP_ITEM_INFO_PTR) as usize)
        .filter(|&ii| (ii as usize) >= USER_MIN_ADDR)
        .and_then(|ii| veh_read::<u32>((ii + item_info_hash_off) as usize))
        .unwrap_or(0);
    let unarmed = resolve_rva(
        ctx.rvas,
        "weapon_unarmed_human",
        u64::from(rvas::HASH_WEAPON_UNARMED_HUMAN),
    ) as u32;
    normalize_weapon_hash(raw, unarmed)
}

/// Reads the normalized seat index of `ped` inside `veh` (`0` = driver/pilot,
/// `1+` = passenger), normalizing `driver_seat` from `list + 0x00` (fixing S4
/// A.4 Rank 4 so vehicles/aircraft where `driver_seat != 0` still report 0).
fn read_ped_seat_normalized(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    veh: u64,
    ped: u64,
) -> Option<u8> {
    let r_sm = resolve_rva(ctx.rvas, "get_veh_seat_mgr", rvas::RVA_GET_VEH_SEAT_MGR);
    if ctx.base == 0 || r_sm == 0 || (veh as usize) < USER_MIN_ADDR {
        return None;
    }
    let veh_id = read_entity_field::<u32>(ctx.veh_slab, veh, ctx.rvas.ped_entity_id)?;
    let sm = lookup_ecs_comp(gt, ctx.base, r_sm, veh_id)?;
    let list = sm + ctx.rvas.veh_seat_list_off;
    let driver_seat = veh_read::<i8>(list as usize)
        .filter(|&d| (0..=15).contains(&d))
        .unwrap_or(0) as u8;
    let last = veh_read::<i8>((list + 2) as usize)?;
    if last < 0 {
        return None;
    }
    let slab = ctx.ped_slab?;
    for raw_seat in 0..=(last as u8).min(15) {
        let id = veh_read::<u32>((list + 0x44 + 4 * u64::from(raw_seat)) as usize)?;
        if id == 0x1_FFFF {
            continue;
        }
        let idx = (id & 0x1_FFFF) as usize;
        let Some(fl) = slab.read_slot_flags(idx) else {
            continue;
        };
        if !slab.is_flags_live(fl) || (fl & 0x07FE_0000) != (id & 0xFFFE_0000) {
            continue;
        }
        if slab.entity_ptr(idx) == Some(ped as usize) {
            return Some(normalize_seat_index(raw_seat, driver_seat));
        }
    }
    None
}

/// Normalizes an internal engine seat index against `driver_seat` so the
/// driver/pilot always reports wire seat `0`.
#[inline]
pub const fn normalize_seat_index(raw_seat: u8, driver_seat: u8) -> u8 {
    if raw_seat == driver_seat {
        0
    } else if raw_seat == 0 {
        driver_seat
    } else {
        raw_seat
    }
}

/// Resolves the vehicle's internal driver seat index (`sm + veh_seat_list_off`,
/// fallback `0`).
fn resolve_driver_seat_idx(gt: &GameThread, ctx: &PedContext<'_>, veh: u64) -> i32 {
    let r_sm = resolve_rva(ctx.rvas, "get_veh_seat_mgr", rvas::RVA_GET_VEH_SEAT_MGR);
    if let Some(veh_id) = read_entity_field::<u32>(ctx.veh_slab, veh, ctx.rvas.ped_entity_id)
        && let Some(sm) = lookup_ecs_comp(gt, ctx.base, r_sm, veh_id)
        && let Some(ds) = veh_read::<i8>((sm + ctx.rvas.veh_seat_list_off) as usize)
        && (0..=16).contains(&ds)
    {
        return i32::from(ds);
    }
    0
}

// ---------------------------------------------------------------------------
// 2. Async model streaming bridge + `spawn_player_copy` + `despawn_player_copy`
// ---------------------------------------------------------------------------

struct GameModelOps<'a> {
    _gt: &'a GameThread,
    base: u64,
    fn_get_id: u64,
    fn_is_loaded: u64,
    fn_request: u64,
    fn_release: u64,
}

impl<'a> GameModelOps<'a> {
    fn new(gt: &'a GameThread, ctx: &PedContext<'_>) -> Self {
        Self {
            _gt: gt,
            base: ctx.base,
            fn_get_id: resolve_rva(
                ctx.rvas,
                "get_model_id_from_hash64",
                rvas::RVA_GET_MODEL_ID_FROM_HASH64,
            ),
            fn_is_loaded: resolve_rva(
                ctx.rvas,
                "is_model_loaded_by_id",
                rvas::RVA_IS_MODEL_LOADED_BY_ID,
            ),
            fn_request: resolve_rva(
                ctx.rvas,
                "request_model_by_id",
                rvas::RVA_REQUEST_MODEL_BY_ID,
            ),
            fn_release: resolve_rva(
                ctx.rvas,
                "release_model_request",
                rvas::RVA_RELEASE_MODEL_REQUEST,
            ),
        }
    }
}

impl ModelStreamingOps for GameModelOps<'_> {
    fn resolve_model_id(&mut self, hash64: u64) -> u32 {
        if self.base == 0 || self.fn_get_id == 0 || hash64 == 0 {
            return INVALID_MODEL_ID;
        }
        // SAFETY: verified `get_model_id_from_hash64(u64, *mut u32, u32)` on main thread.
        let get_id: extern "system" fn(u64, *mut u32, u32) =
            unsafe { core::mem::transmute((self.base + self.fn_get_id) as usize) };
        let mut mid = INVALID_MODEL_ID;
        get_id(hash64, &mut mid, 0);
        if (mid & INVALID_MODEL_ID) == INVALID_MODEL_ID {
            get_id(hash64, &mut mid, 1);
        }
        mid
    }

    fn is_loaded(&mut self, fw_model_id: u32) -> bool {
        if self.base == 0
            || self.fn_is_loaded == 0
            || (fw_model_id & INVALID_MODEL_ID) == INVALID_MODEL_ID
        {
            return false;
        }
        // SAFETY: verified `is_model_loaded_by_id(u32) -> u8` on main thread.
        let is_loaded: extern "system" fn(u32) -> u8 =
            unsafe { core::mem::transmute((self.base + self.fn_is_loaded) as usize) };
        is_loaded(fw_model_id) != 0
    }

    fn request_model(&mut self, fw_model_id: u32) -> u32 {
        if self.base == 0 || self.fn_request == 0 {
            return 0;
        }
        let mut token = 0u32;
        // SAFETY: verified `request_model_by_id(*mut u32, u32) -> *mut u32` on main thread.
        let req: extern "system" fn(*mut u32, u32) -> *mut u32 =
            unsafe { core::mem::transmute((self.base + self.fn_request) as usize) };
        let _ = req(&mut token, fw_model_id);
        token
    }

    fn release_request(&mut self, token: &mut u32) {
        if (*token & 0x3FFF) != 0 && self.base != 0 && self.fn_release != 0 {
            // SAFETY: verified `release_model_request(*mut u32)` on main thread.
            let rel: extern "system" fn(*mut u32) =
                unsafe { core::mem::transmute((self.base + self.fn_release) as usize) };
            rel(token);
        }
        *token = 0;
    }
}

/// Reaps any loaded or timed-out ped model streaming requests on the game thread,
/// releasing their `strRequest` tokens so streaming memory never leaks.
pub fn reap_model_requests(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    models: &mut ModelRequestBook,
    now_ms: f64,
) -> usize {
    let mut ops = GameModelOps::new(gt, ctx);
    models.reap(now_ms, &mut ops)
}

/// Non-blocking poll/request for `model_hash` through `models`, allowing callers
/// (e.g. seamless mid-session model swaps) to pre-stream a new model while keeping
/// the existing copy visible until [`ModelPoll::Ready`].
pub fn poll_or_request_ped_model(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    models: &mut ModelRequestBook,
    model_hash: u64,
    now_ms: f64,
) -> ModelPoll {
    let mut ops = GameModelOps::new(gt, ctx);
    models.poll_or_request(model_hash, now_ms, &mut ops)
}

/// Releases every outstanding ped model streaming token on session teardown.
pub fn release_all_model_requests(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    models: &mut ModelRequestBook,
) -> usize {
    let mut ops = GameModelOps::new(gt, ctx);
    models.release_all(&mut ops)
}

/// Spawns and AI-locks a remote player copy ped at `(pos, heading_deg)`.
///
/// Async model streaming is handled strictly through `models`: if `model_hash`
/// is not yet loaded, this issues a non-blocking streaming request and returns
/// `Err(SpawnError::ModelLoading(model_hash))` (or falls back to
/// `opts.fallback_model_hash` if `opts.allow_fallback_while_loading` is true),
/// releasing every `strRequest` token automatically once loaded or expired.
#[allow(clippy::too_many_arguments)]
pub fn spawn_player_copy(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    models: &mut ModelRequestBook,
    model_hash: u64,
    pos: [f32; 3],
    heading_deg: f32,
    opts: CopySpawnOptions,
    now_ms: f64,
) -> Result<CopyHandle, SpawnError> {
    if ctx.base == 0 {
        return Err(SpawnError::InvalidContext);
    }
    if !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) || !heading_deg.is_finite() {
        return Err(SpawnError::InvalidTransform);
    }
    let fn_ctor = resolve_rva(ctx.rvas, "ped_params_ctor", rvas::RVA_PED_PARAMS_CTOR);
    let fn_create = resolve_rva(ctx.rvas, "create_ped_direct", rvas::RVA_CREATE_PED_DIRECT);
    if fn_ctor == 0 || fn_create == 0 {
        return Err(SpawnError::InvalidContext);
    }

    let mut ops = GameModelOps::new(gt, ctx);
    let (actual_hash, mid) = match models.poll_or_request(model_hash, now_ms, &mut ops) {
        ModelPoll::Ready(mid) => (model_hash, mid),
        ModelPoll::Loading { .. } => {
            if opts.allow_fallback_while_loading && opts.fallback_model_hash != 0 {
                match models.poll_or_request(opts.fallback_model_hash, now_ms, &mut ops) {
                    ModelPoll::Ready(fb_mid) => (opts.fallback_model_hash, fb_mid),
                    _ => return Err(SpawnError::ModelLoading(model_hash)),
                }
            } else {
                return Err(SpawnError::ModelLoading(model_hash));
            }
        }
        ModelPoll::QueueFull => return Err(SpawnError::ModelQueueFull(model_hash)),
        ModelPoll::InvalidModel => {
            if opts.fallback_model_hash != 0 {
                match models.poll_or_request(opts.fallback_model_hash, now_ms, &mut ops) {
                    ModelPoll::Ready(fb_mid) => (opts.fallback_model_hash, fb_mid),
                    ModelPoll::Loading { .. } => {
                        return Err(SpawnError::ModelLoading(opts.fallback_model_hash));
                    }
                    ModelPoll::QueueFull => {
                        return Err(SpawnError::ModelQueueFull(opts.fallback_model_hash));
                    }
                    ModelPoll::InvalidModel => return Err(SpawnError::ModelInvalid(model_hash)),
                }
            } else {
                return Err(SpawnError::ModelInvalid(model_hash));
            }
        }
    };

    let (s, c) = heading_deg.to_radians().sin_cos();
    let mat = Mat44([
        c,
        s,
        0.0,
        0.0,
        -s,
        c,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
        pos[0],
        pos[1],
        pos[2] + 0.05,
        0.0,
    ]);

    // SAFETY: verified scrThread-free ped creation pipeline (`0x009AC2E0` + `0x03B6A750`)
    // invoked strictly on the main simulation thread (`gt: &GameThread`).
    let ctor: extern "system" fn(*mut PedCreationParams, *const u32, *const Mat44) -> *mut u8 =
        unsafe { core::mem::transmute((ctx.base + fn_ctor) as usize) };
    let create: extern "system" fn(*mut PedCreationParams) -> u64 =
        unsafe { core::mem::transmute((ctx.base + fn_create) as usize) };

    let mut params = PedCreationParams::default();
    let _ = ctor(&mut params, &mid, &mat);
    params.raw[0x00..0x02].copy_from_slice(&1u16.to_le_bytes());
    if opts.ai_lock.mission_entity {
        params.raw[0x04..0x08].copy_from_slice(&7u32.to_le_bytes()); // POPTYPE_MISSION
        params.raw[0x08..0x0A].copy_from_slice(&6u16.to_le_bytes()); // mission owner 6
    }
    params.raw[0x60] = 0;
    params.raw[0x64] = 1;
    params.raw[0x69] = 1;

    let new_ped = create(&mut params);
    if (new_ped as usize) < USER_MIN_ADDR {
        return Err(SpawnError::CreateFailed { model_id: mid });
    }

    // Random default variation + add to world + reset alpha so ped renders immediately.
    let fn_rand_var = resolve_rva(
        ctx.rvas,
        "set_ped_random_variation",
        rvas::RVA_SET_PED_RANDOM_VARIATION,
    );
    if fn_rand_var != 0 {
        let f: extern "system" fn(u64, u32, u32) =
            unsafe { core::mem::transmute((ctx.base + fn_rand_var) as usize) };
        f(new_ped, 0, 0);
    }
    let fn_add_world = resolve_rva(ctx.rvas, "add_ped_to_world", rvas::RVA_ADD_PED_TO_WORLD);
    if fn_add_world != 0 {
        let f: extern "system" fn(u64, u32, u32, u32, u64, u8) =
            unsafe { core::mem::transmute((ctx.base + fn_add_world) as usize) };
        f(new_ped, 0, 0, 0, 0, 0);
    }
    // Story characters (the player models) have no default clothes: without an outfit the copy
    // exists but is never drawn (Gate 2: players invisible to each other). Same as the trainer.
    dress_metaped(gt, ctx, new_ped, opts.initial_outfit_hash);
    let fn_reset_alpha = resolve_rva(
        ctx.rvas,
        "reset_entity_alpha",
        rvas::RVA_RESET_ENTITY_ALPHA,
    );
    if fn_reset_alpha != 0 {
        let f: extern "system" fn(u64) =
            unsafe { core::mem::transmute((ctx.base + fn_reset_alpha) as usize) };
        f(new_ped);
    }

    let ent_id =
        read_entity_field::<u32>(ctx.ped_slab, new_ped, ctx.rvas.ped_entity_id).unwrap_or(0);
    let key = ctx.ped_slab.and_then(|slab| {
        let (slot, fl) = slab.slot_if_live(new_ped as usize, None)?;
        Some(EntityKey {
            slot: slot as u16,
            generation: extract_gen(fl),
        })
    });
    let script_handle = get_script_handle(gt, ctx.base, ctx.rvas, new_ped);

    // Apply damage proofs (invincibility-to-AI policy).
    apply_invincibility(gt, ctx, new_ped, ent_id, opts.invincibility);

    // Apply 4PlayersCoop AI lock recipe.
    apply_ai_lock(gt, ctx, new_ped, script_handle, opts.ai_lock);

    Ok(CopyHandle {
        entity: new_ped,
        entity_id: ent_id,
        key,
        script_handle,
        model_hash: actual_hash,
        fw_model_id: mid,
        options: opts,
        loco_settings: LocoSettings::DEFAULT,
        walker: Walker::default(),
        air: AirTracker::default(),
        aim: AimStateMachine::default(),
        walk_hold: WalkHold::Normal,
        loco_boosted: false,
        applied_stance: PedStance::Standing,
        last_ragdoll_ms: None,
        busy_until_ms: 0.0,
        active_emote: None,
        active_vehicle_ptr: 0,
        active_seat: None,
        in_cover: false,
        frame: 0,
        despawned: false,
    })
}

/// Native 12-byte `MetaPedOutfitHandle`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MetaPedOutfitHandle {
    outfit_hash: u32,
    metaped_key: u32,
    flags: u32,
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct AlignedZero32([u64; 4]);

/// Puts `preferred_outfit` (or a random valid outfit if `0` or not found for this model) on a
/// freshly created MetaPed copy. No-op for non-MetaPeds (animals).
fn dress_metaped(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64, preferred_outfit: u32) {
    if ctx.base == 0 || (ped as usize) < USER_MIN_ADDR {
        return;
    }
    let Some(ent_id) = read_entity_field::<u32>(ctx.ped_slab, ped, ctx.rvas.ped_entity_id) else {
        return;
    };
    // Has a CMetaPedData component? (`get_ped_metaped_data(ent_id) -> ptr`).
    if let Some(check) = ctx
        .rvas
        .get("get_ped_metaped_data")
        .or_else(|| ctx.rvas.get("get_ped_metaped_comp"))
        .or_else(|| ctx.rvas.get("check_ped_has_metaped"))
    {
        let f: extern "system" fn(u32) -> u64 =
            unsafe { core::mem::transmute((ctx.base + check) as usize) };
        if (f(ent_id) as usize) < USER_MIN_ADDR {
            return;
        }
    }
    let Some(model_info) = veh_read::<u64>((ped + 0x20) as usize) else {
        return;
    };
    if (model_info as usize) < USER_MIN_ADDR {
        return;
    }
    let Some(model_id) = veh_read::<u32>((model_info + 0x5c) as usize) else {
        return;
    };

    let mut oh = MetaPedOutfitHandle::default();
    if preferred_outfit != 0
        && let Some(lookup) = ctx.rvas.get("lookup_metaped_outfit")
    {
        // SAFETY: verified `LookupMetaPedOutfit(&mut handle12, u32 model_id, u32 outfit_hash)`.
        let f: extern "system" fn(*mut MetaPedOutfitHandle, u32, u32) -> *mut MetaPedOutfitHandle =
            unsafe { core::mem::transmute((ctx.base + lookup) as usize) };
        f(&mut oh, model_id, preferred_outfit);
    }
    if oh.outfit_hash == 0
        && let Some(pick) = ctx.rvas.get("pick_random_metaped_outfit")
    {
        // SAFETY: verified `PickRandomMetaPedOutfit(&mut handle12, u32 model_id, *const u8 filter=null)`.
        let f: extern "system" fn(*mut MetaPedOutfitHandle, u32, *const u8) -> *mut MetaPedOutfitHandle =
            unsafe { core::mem::transmute((ctx.base + pick) as usize) };
        f(&mut oh, model_id, core::ptr::null());
    }
    if oh.outfit_hash == 0
        && let Some(lookup) = ctx.rvas.get("lookup_metaped_outfit")
        && let Some(mp_key) = veh_read::<u32>((model_info + 0x21c) as usize)
        && let Some(store_oh) = looks::first_metaped_outfit_for_key(ctx, mp_key)
    {
        // SAFETY: verified `LookupMetaPedOutfit(&mut handle12, u32 model_id, u32 outfit_hash)`.
        let f: extern "system" fn(*mut MetaPedOutfitHandle, u32, u32) -> *mut MetaPedOutfitHandle =
            unsafe { core::mem::transmute((ctx.base + lookup) as usize) };
        f(&mut oh, model_id, store_oh);
    }
    if oh.outfit_hash == 0 {
        return;
    }

    if let Some(apply) = ctx.rvas.get("stream_and_apply_metaped_outfit") {
        let mut token = [0u32; 4];
        let zero = AlignedZero32::default();
        // SAFETY: verified `StreamAndApplyMetaPedOutfit(&mut token, CPed*, mode=2, &handle, detail=0, &zero)`.
        let f: extern "system" fn(
            *mut [u32; 4],
            u64,
            u8,
            *const MetaPedOutfitHandle,
            u8,
            *const AlignedZero32,
        ) = unsafe { core::mem::transmute((ctx.base + apply) as usize) };
        f(&mut token, ped, 2, &oh, 0, &zero);
    } else if let Some(apply) = ctx.rvas.get("apply_metaped_outfit_direct") {
        let (za, zb) = (AlignedZero32::default(), AlignedZero32::default());
        // SAFETY: verified `ApplyMetaPedOutfitDirect(CPed*, &handle, mode=2, 0, &zero32, &zero32)`.
        let f: extern "system" fn(
            u64,
            *const MetaPedOutfitHandle,
            u8,
            u32,
            *const AlignedZero32,
            *const AlignedZero32,
        ) -> u8 = unsafe { core::mem::transmute((ctx.base + apply) as usize) };
        let _ = f(ped, &oh, 2, 0, &za, &zb);
    }
}

/// Applies the 4PlayersCoop AI-lock recipe on `ped`: mission entity + owner 6,
/// block non-temporary events, keep task, clear ambient tasks/flee.
fn apply_ai_lock(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    handle: Option<ScriptHandle>,
    lock: AiLockOptions,
) {
    if lock.mission_entity {
        let fn_owner = resolve_rva(
            ctx.rvas,
            "ped_set_mission_owner",
            rvas::RVA_PED_SET_MISSION_OWNER,
        );
        if fn_owner != 0 {
            let f: extern "system" fn(u64, u32) =
                unsafe { core::mem::transmute((ctx.base + fn_owner) as usize) };
            f(ped, 6);
        }
        // Write POPTYPE_PERMANENT (6) into entity+0xE8 bits 18..=21.
        if let Some(cur) =
            read_entity_field::<u32>(ctx.ped_slab, ped, ctx.rvas.entity_pop_flags_off)
        {
            let next = encode_entity_pop_flags(cur, 6);
            if next != cur {
                let _ = write_entity_field(ctx.ped_slab, ped, ctx.rvas.entity_pop_flags_off, next);
            }
        }
    }
    if lock.disable_ambient_anims_and_flee {
        clear_ped_tasks(gt, ctx, handle);
        let fn_flee = resolve_rva(
            ctx.rvas,
            "set_ped_ai_flee_flags",
            rvas::RVA_SET_PED_AI_FLEE_FLAGS,
        );
        if fn_flee != 0 {
            let f: extern "system" fn(u64, u32) =
                unsafe { core::mem::transmute((ctx.base + fn_flee) as usize) };
            f(ped, 0);
        }
    }
    if lock.block_non_temporary_events
        && let Some(h) = handle
    {
        let fn_block = resolve_rva(
            ctx.rvas,
            "set_blocking_of_non_temporary_events_h",
            rvas::RVA_SET_BLOCKING_NON_TEMP_EVENTS_H,
        );
        if fn_block != 0 {
            let f: extern "system" fn(*const ScriptHandle, u8) =
                unsafe { core::mem::transmute((ctx.base + fn_block) as usize) };
            f(&h, 1);
        }
    }
    if lock.keep_task {
        let fn_keep = resolve_rva(ctx.rvas, "set_ped_keep_task", rvas::RVA_SET_PED_KEEP_TASK);
        if fn_keep != 0 {
            let f: extern "system" fn(u64, u8) =
                unsafe { core::mem::transmute((ctx.base + fn_keep) as usize) };
            f(ped, 1);
        }
    }
}

/// Applies `CDamageProofComponent` flags for [`InvincibilityMode`].
fn apply_invincibility(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    ent_id: u32,
    mode: InvincibilityMode,
) {
    // eDamageProofFlags: 0=Bullets, 1=Flames, 2=Collisions, 3=Melee,
    // 4=NotDamagedByAnything, 6=IgnoresExplosions.
    const ALL_PROOFS: [u32; 6] = [0, 1, 2, 3, 4, 6];
    const AI_HAZARD_PROOFS: [u32; 4] = [1, 2, 3, 6];

    let (flags_to_set, enable): (&[u32], bool) = match mode {
        InvincibilityMode::None => (&ALL_PROOFS, false),
        InvincibilityMode::AiHazardsOnly => (&AI_HAZARD_PROOFS, true),
        InvincibilityMode::Full => (&ALL_PROOFS, true),
    };

    let fn_set_flag = resolve_rva(
        ctx.rvas,
        "set_damage_proof_comp_flag",
        rvas::RVA_SET_DAMAGE_PROOF_COMP_FLAG,
    );
    let fn_get = resolve_rva(
        ctx.rvas,
        "get_damage_proof_comp",
        rvas::RVA_GET_DAMAGE_PROOF_COMP,
    );
    let fn_get_or_create = resolve_rva(
        ctx.rvas,
        "get_or_create_damage_proof_comp",
        rvas::RVA_GET_OR_CREATE_DAMAGE_PROOF_COMP,
    );

    if fn_set_flag != 0 && fn_get != 0 && fn_get_or_create != 0 {
        let comp = if enable {
            let f: extern "system" fn(u64) -> u64 =
                unsafe { core::mem::transmute((ctx.base + fn_get_or_create) as usize) };
            f(ped)
        } else if ent_id != 0 {
            let f: extern "system" fn(u32) -> u64 =
                unsafe { core::mem::transmute((ctx.base + fn_get) as usize) };
            f(ent_id)
        } else {
            0
        };
        if (comp as usize) >= USER_MIN_ADDR {
            let set_f: extern "system" fn(u64, u32, u8) =
                unsafe { core::mem::transmute((ctx.base + fn_set_flag) as usize) };
            for &bit in flags_to_set {
                set_f(comp, bit, u8::from(enable));
            }
            return;
        }
    }

    let fn_fallback = resolve_rva(
        ctx.rvas,
        "set_entity_damage_proof",
        rvas::RVA_SET_ENTITY_DAMAGE_PROOF,
    );
    if fn_fallback != 0 {
        let f: extern "system" fn(u64, u32, u8) =
            unsafe { core::mem::transmute((ctx.base + fn_fallback) as usize) };
        for &bit in flags_to_set {
            f(ped, bit, u8::from(enable));
        }
    }
}

/// Checks whether `ent_id` matches pool slot `(idx, slot_flags)` for a `CPed`
/// (`kind == 3`), matching the engine's deferred-delete drain check (S4 C.5).
#[inline]
pub const fn ped_id_names_slot(id: u32, idx: u32, slot_flags: u32) -> bool {
    (id & 0x1_FFFF) == idx
        && ((id >> 17) & 0x1F) == rvas::ENTITY_KIND_PED
        && (id >> 22) == ((slot_flags >> 17) & 0x3FF)
}

/// Pure decision helper for whether a ped delete record is safe to submit to
/// `destroy_entity` (S4 C.5 / `removal.rs`): prevents double-free crashes.
#[inline]
pub const fn is_ped_delete_record_safe(flags_byte: u8, queued_word: u32) -> bool {
    (flags_byte & rvas::MASK_PED_DEL_REC_REMOVING) == 0 && (queued_word & 1) == 0
}

/// Cleanly releases AI locks, move-rate overrides, damage proofs, vehicle seat,
/// and submits a delete-record-checked `destroy_entity` for `copy`.
pub fn despawn_player_copy(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    copy: &mut CopyHandle,
) -> DespawnOutcome {
    if copy.despawned || (copy.entity as usize) < USER_MIN_ADDR {
        copy.despawned = true;
        copy.entity = 0;
        copy.script_handle = None;
        return DespawnOutcome::AlreadyGone;
    }

    let ped = copy.entity;
    let ent_id = copy.entity_id;

    // Verify liveness in ped pool slab when available.
    let live_slot = if let Some(slab) = ctx.ped_slab {
        let expected_gen = copy
            .key
            .map(|k| crate::pools::pack_gen_bits(k.generation));
        match slab.slot_if_live(ped as usize, expected_gen) {
            Some(pair) => Some(pair),
            None => {
                copy.despawned = true;
                copy.entity = 0;
                copy.script_handle = None;
                return DespawnOutcome::NotLiveInPool;
            }
        }
    } else {
        None
    };

    // 1. Reset locomotion move-rate boost if active.
    if copy.loco_boosted {
        set_ped_loco_move_rate(gt, ctx, ent_id, None);
        copy.loco_boosted = false;
    }

    // 2. Detach from any vehicle before destruction.
    if copy.active_vehicle_ptr != 0 {
        detach_ped_from_vehicle(gt, ctx, ped);
        copy.active_vehicle_ptr = 0;
        copy.active_seat = None;
    }

    // 3. Release damage proofs & AI lock (`keep_task = 0`, `block_events = 0`, clear tasks).
    apply_invincibility(gt, ctx, ped, ent_id, InvincibilityMode::None);
    let handle = copy.ensure_script_handle(gt, ctx);
    if let Some(h) = handle {
        let fn_block = resolve_rva(
            ctx.rvas,
            "set_blocking_of_non_temporary_events_h",
            rvas::RVA_SET_BLOCKING_NON_TEMP_EVENTS_H,
        );
        if fn_block != 0 {
            let f: extern "system" fn(*const ScriptHandle, u8) =
                unsafe { core::mem::transmute((ctx.base + fn_block) as usize) };
            f(&h, 0);
        }
    }
    let fn_keep = resolve_rva(ctx.rvas, "set_ped_keep_task", rvas::RVA_SET_PED_KEEP_TASK);
    if fn_keep != 0 {
        let f: extern "system" fn(u64, u8) =
            unsafe { core::mem::transmute((ctx.base + fn_keep) as usize) };
        f(ped, 0);
    }
    clear_ped_tasks(gt, ctx, handle);

    // 4. Demote population bits (`6/7 -> 5` ambient) so mission pool headroom is returned.
    if let Some(cur) = read_entity_field::<u32>(ctx.ped_slab, ped, ctx.rvas.entity_pop_flags_off) {
        let next = encode_entity_pop_flags(cur, 5);
        if next != cur {
            let _ = write_entity_field(ctx.ped_slab, ped, ctx.rvas.entity_pop_flags_off, next);
        }
    }

    // Optional experimental release (S4 C.3 Test C3 — unverified scrThread TLS).
    if EXPERIMENTAL_NATIVES_ENABLED
        && let Some(mut h) = handle
    {
        let fn_nln = resolve_rva(
            ctx.rvas,
            "set_ped_as_no_longer_needed",
            rvas::RVA_SET_PED_AS_NO_LONGER_NEEDED,
        );
        if fn_nln != 0 {
            let f: extern "system" fn(*mut ScriptHandle) =
                unsafe { core::mem::transmute((ctx.base + fn_nln) as usize) };
            f(&mut h);
        }
    }

    // 5. Check delete record before calling `destroy_entity` (S4 C.5 double-free guard).
    let live_id = read_entity_field::<u32>(ctx.ped_slab, ped, ctx.rvas.ped_entity_id).unwrap_or(ent_id);
    if let Some((slot_idx, slot_flags)) = live_slot
        && !ped_id_names_slot(live_id, slot_idx, slot_flags)
    {
        copy.despawned = true;
        copy.entity = 0;
        copy.script_handle = None;
        return DespawnOutcome::NotLiveInPool;
    }

    let fn_del_rec = resolve_rva(ctx.rvas, "ped_delete_record", rvas::RVA_PED_DELETE_RECORD);
    if fn_del_rec != 0 && live_id != 0 {
        let get_rec: extern "system" fn(u32) -> u64 =
            unsafe { core::mem::transmute((ctx.base + fn_del_rec) as usize) };
        let rec = get_rec(live_id);
        let safe = (rec as usize) >= USER_MIN_ADDR
            && veh_read::<u8>((rec + rvas::OFF_PED_DEL_REC_FLAGS) as usize)
                .zip(veh_read::<u32>((rec + rvas::OFF_PED_DEL_REC_QUEUED) as usize))
                .is_some_and(|(fl, q)| is_ped_delete_record_safe(fl, q));
        if !safe {
            copy.despawned = true;
            copy.entity = 0;
            copy.script_handle = None;
            return DespawnOutcome::SkippedUnsafeDeleteRecord;
        }
    }

    let fn_destroy = resolve_rva(ctx.rvas, "destroy_entity", rvas::RVA_DESTROY_ENTITY);
    if ctx.base != 0 && fn_destroy != 0 {
        let destroy: extern "system" fn(u64, u8) =
            unsafe { core::mem::transmute((ctx.base + fn_destroy) as usize) };
        destroy(ped, 0);
    }

    copy.despawned = true;
    copy.entity = 0;
    copy.script_handle = None;
    DespawnOutcome::Destroyed
}

// ---------------------------------------------------------------------------
// 3. Copy movement driver (`plan_hold_movement`, `plan_copy_movement`, `apply_copy_movement`)
// ---------------------------------------------------------------------------

/// Result of an active discrete hold (`WalkHold::Busy`, `AirXyOnly`, `AirFallbackXyz`,
/// `Aiming`, `Emote`, `InVehicle`) when locomotion & snap are skipped for this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HoldStep {
    /// Optional gentle light position trim `(next_pos, step_m)` applied via
    /// `CEntity::SetPosition(..., bWarp=0)` without cancelling the active task.
    pub light_pos: Option<([f32; 3], f32)>,
}

/// Pure per-frame movement decision shared between [`apply_copy_movement`] and
/// headless unit tests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MovementDecision {
    /// An active discrete hold owns the ped this frame (no `Walker::plan`, no snap).
    Hold(HoldStep),
    /// Normal on-foot locomotion plan produced by [`Walker::plan`].
    Walk(LocoPlan),
}

/// Evaluates whether an active [`WalkHold`] handles this frame without running
/// [`Walker::plan`] or snapping.
///
/// Air/parkour and busy holds (`Busy`, `AirXyOnly`, `AirFallbackXyz`) stay active
/// for the entire air arc within `max(snap_thresh, 10.0 m)` regardless of
/// `target_snapped` so a jump/climb/vault task is never interrupted by a
/// `SnapReason::Jumped` teleport.
pub fn plan_hold_movement(
    hold: WalkHold,
    settings: &LocoSettings,
    here: [f32; 3],
    target_pos: [f32; 3],
    target_vel: [f32; 3],
    target_snapped: bool,
    dt: f32,
) -> Option<HoldStep> {
    if hold == WalkHold::InVehicle {
        return Some(HoldStep { light_pos: None });
    }
    let err = [
        target_pos[0] - here[0],
        target_pos[1] - here[1],
        target_pos[2] - here[2],
    ];
    let dist = (err[0] * err[0] + err[1] * err[1] + err[2] * err[2]).sqrt();
    let off_xy = err[0].hypot(err[1]);
    let speed_3d =
        (target_vel[0] * target_vel[0] + target_vel[1] * target_vel[1] + target_vel[2] * target_vel[2])
            .sqrt();
    let snap_thresh = correction_threshold_m(speed_3d);
    let air_snap = snap_thresh.max(10.0);
    let dt_scale = (loco::sanitize_dt(dt) * 60.0).clamp(0.25, 2.0);

    match hold {
        WalkHold::Busy if dist <= air_snap => Some(HoldStep { light_pos: None }),
        WalkHold::AirXyOnly if dist <= air_snap => {
            // Engaged jump / climb / vault / fall: never fight the task's Z arc;
            // apply gentle XY-only convergence when horizontal error exceeds 0.8 m.
            let light_pos = if off_xy > AIR_XY_CONVERGE_MIN_M {
                let alpha = (0.15 * dt_scale).clamp(0.05, 0.30);
                let next_p = [
                    here[0] + err[0] * alpha,
                    here[1] + err[1] * alpha,
                    here[2],
                ];
                Some((next_p, (err[0] * alpha).hypot(err[1] * alpha)))
            } else {
                None
            };
            Some(HoldStep { light_pos })
        }
        WalkHold::AirFallbackXyz if dist <= air_snap => {
            let light_pos = if dist > 0.15 {
                let alpha = (0.25 * dt_scale).clamp(0.08, 0.45);
                let next_p = [
                    here[0] + err[0] * alpha,
                    here[1] + err[1] * alpha,
                    here[2] + err[2] * alpha,
                ];
                Some((next_p, dist * alpha))
            } else {
                None
            };
            Some(HoldStep { light_pos })
        }
        WalkHold::Aiming if dist <= snap_thresh && !target_snapped => {
            let light_pos = soft_converge(settings, here, target_pos, dt)
                .map(|conv| (conv.pos, conv.step_m));
            Some(HoldStep { light_pos })
        }
        WalkHold::Emote if dist <= snap_thresh && !target_snapped => {
            let light_pos = if dist > 0.5 {
                let next_p = [
                    here[0] + err[0] * 0.2,
                    here[1] + err[1] * 0.2,
                    here[2] + err[2] * 0.2,
                ];
                Some((next_p, dist * 0.2))
            } else {
                None
            };
            Some(HoldStep { light_pos })
        }
        _ => None,
    }
}

/// Pure movement planner combining active [`WalkHold`] dispatch and [`Walker::plan`].
pub fn plan_copy_movement(
    hold: WalkHold,
    settings: &LocoSettings,
    input: &LocoInput,
    walker: &mut Walker,
    budget: &mut PedOrderBudget,
    tier: PedOrderTier,
) -> MovementDecision {
    if let Some(step) = plan_hold_movement(
        hold,
        settings,
        input.here,
        input.pos,
        input.vel,
        input.snapped,
        input.dt_s,
    ) {
        walker.forget();
        return MovementDecision::Hold(step);
    }
    MovementDecision::Walk(walker.plan(settings, input, budget, tier))
}

/// Drives `copy` toward `target` using far-horizon movement tasks, remote
/// velocity & MoveBlendRatio/gait, speed-scaled teleport correction
/// (`max(4.5 m, speed * 0.3 s)`), bounded sprint move-rate catch-up, and
/// animating-only soft convergence.
pub fn apply_copy_movement(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    copy: &mut CopyHandle,
    target: &RemotePedTarget,
    budget: &mut PedOrderBudget,
    dt: f32,
) -> MovementOutcome {
    let mut out = MovementOutcome {
        hold: copy.walk_hold,
        ..MovementOutcome::default()
    };
    if !copy.is_live(ctx.ped_slab) || ctx.base == 0 {
        return out;
    }

    copy.frame = copy.frame.saturating_add(1);
    let frame = copy.frame;
    let ped = copy.entity;

    if copy.walk_hold == WalkHold::InVehicle || !target.on_foot() {
        clear_move_rate_if_boosted(gt, ctx, copy);
        copy.walker.forget();
        out.hold = WalkHold::InVehicle;
        return out;
    }

    let Some(tf) = (match ctx.ped_slab {
        Some(slab) => read_matrix_in_slab(slab, ped as usize, ctx.rvas)
            .or_else(|| read_matrix_veh(ped as usize, ctx.rvas)),
        None => read_matrix_veh(ped as usize, ctx.rvas),
    }) else {
        return out;
    };

    let here = tf.pos;
    let here_heading_deg = tf.heading_deg();
    let err = [
        target.pos[0] - here[0],
        target.pos[1] - here[1],
        target.pos[2] - here[2],
    ];
    let dist = (err[0] * err[0] + err[1] * err[1] + err[2] * err[2]).sqrt();
    let off_xy = err[0].hypot(err[1]);
    let speed_3d =
        (target.vel[0] * target.vel[0] + target.vel[1] * target.vel[1] + target.vel[2] * target.vel[2])
            .sqrt();
    let snap_thresh = correction_threshold_m(speed_3d);
    out.err_m = dist;
    out.snap_threshold_m = snap_thresh;

    // Respect active discrete holds (ragdoll, air arc, aiming, full-body emote).
    if let Some(hold_step) = plan_hold_movement(
        copy.walk_hold,
        &copy.loco_settings,
        here,
        target.pos,
        target.vel,
        target.snapped,
        dt,
    ) {
        clear_move_rate_if_boosted(gt, ctx, copy);
        if let Some((next_p, step_m)) = hold_step.light_pos
            && set_position_light(gt, ctx.ped_slab, ped, next_p)
        {
            out.converged_m = Some(step_m);
        }
        copy.walker.forget();
        return out;
    }

    let handle = copy.ensure_script_handle(gt, ctx);
    let task_ended = if copy.walker.needs_liveness_check(frame, off_xy) {
        handle
            .and_then(|h| get_script_task_status(gt, ctx, h, CMD_ID_GO_STRAIGHT))
            .is_some_and(|st| st >= 3)
    } else {
        false
    };

    let actual_speed_mps = handle
        .and_then(|h| read_velocity_with_handle(gt, ctx.base, ctx.rvas, h))
        .map(speed_xy);
    let mbr_rva = resolve_rva(
        ctx.rvas,
        "get_ped_current_move_blend_ratio",
        rvas::RVA_GET_PED_CURRENT_MBR,
    );
    let actual_mbr = read_ped_current_mbr(gt, ctx.base, mbr_rva, ped);

    let remote_mbr = (target.move_blend_ratio.is_finite() && target.move_blend_ratio > 0.0)
        .then_some(target.move_blend_ratio.clamp(0.0, 3.0));

    let input = LocoInput {
        frame,
        dt_s: dt,
        pos: target.pos,
        vel: target.vel,
        heading_deg: target.heading_deg,
        remote_mbr,
        here,
        here_heading_deg,
        snapped: target.snapped,
        task_ended,
        actual_speed_mps,
        actual_mbr,
    };

    let settings = copy.loco_settings;
    let tier = copy.options.tier;
    let plan = copy.walker.plan(&settings, &input, budget, tier);
    out.snapped = plan.snap;
    out.order_deferred = plan.deferred;

    if plan.snap.is_some() {
        clear_move_rate_if_boosted(gt, ctx, copy);
        copy.air.reset();
        let moving = plan.go.is_some() || speed_xy(target.vel) >= loco::MOVING_ON_MPS;
        snap_copy_ped(
            gt,
            ctx,
            ped,
            handle,
            target.pos,
            target.heading_deg,
            target.vel,
            moving,
            plan.err_m,
        );
    }

    let (given, applied_mbr, conv_m, rate) =
        execute_loco_plan(gt, ctx, copy, handle, &settings, &plan);
    if !given {
        copy.walker.forget();
    }
    out.go_issued = plan.go.is_some() && given;
    out.applied_mbr = applied_mbr;
    out.converged_m = conv_m;
    out.move_rate = rate;
    out
}

fn clear_move_rate_if_boosted(gt: &GameThread, ctx: &PedContext<'_>, copy: &mut CopyHandle) {
    if copy.loco_boosted {
        set_ped_loco_move_rate(gt, ctx, copy.entity_id, None);
        copy.loco_boosted = false;
    }
}

#[allow(clippy::too_many_arguments)]
fn snap_copy_ped(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    handle: Option<ScriptHandle>,
    pos: [f32; 3],
    heading_deg: f32,
    vel: [f32; 3],
    moving: bool,
    err_m: f32,
) {
    let used_no_offset = err_m.is_finite()
        && err_m <= NO_OFFSET_SNAP_MAX_M
        && handle.is_some_and(|h| {
            set_entity_coords_heading_no_offset(gt, ctx, h, pos, heading_deg)
                || (set_entity_coords_no_offset(gt, ctx, h, pos) && {
                    let _ = set_entity_heading_deg(gt, ctx, h, heading_deg);
                    true
                })
        });
    if !used_no_offset {
        let (sn, cs) = heading_deg.to_radians().sin_cos();
        let _ = teleport_entity(
            gt,
            ctx.ped_slab,
            ctx.base,
            ctx.rvas,
            ped,
            pos,
            Some(([cs, sn, 0.0], [-sn, cs, 0.0])),
            false,
        );
    }
    if let Some(h) = handle {
        let v = if moving {
            [vel[0], vel[1], 0.0]
        } else {
            [0.0, 0.0, 0.0]
        };
        let _ = set_velocity_with_handle(gt, ctx.base, ctx.rvas, h, v);
    }
}

fn execute_loco_plan(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    copy: &mut CopyHandle,
    handle: Option<ScriptHandle>,
    settings: &LocoSettings,
    plan: &LocoPlan,
) -> (bool, Option<f32>, Option<f32>, Option<f32>) {
    let ped = copy.entity;
    let ent_id = copy.entity_id;
    let mut given = true;
    let mut applied_mbr = None;
    let mut converged_m = None;

    // 1. Go-straight order.
    if let Some(go) = plan.go {
        let initial_mbr = plan
            .speed
            .map_or(1.0, |v| {
                resolve_mbr(gt, ctx, ent_id, settings, v, plan.remote_mbr).0
            })
            .clamp(1.0, 3.0);
        given &= issue_go_straight(gt, ctx, handle, go.target, go.heading_deg, initial_mbr);
    }

    // 2. Clean stop halt without a new go-straight order.
    if plan.go.is_none() && plan.snap.is_none() && plan.speed == Some(0.0) {
        let _ = clear_ped_tasks_advanced(gt, ctx, handle, false, true, false, false);
    }

    // 3. Standing 3-step heading escalation.
    if let Some(turn) = plan.turn {
        match turn {
            TurnOrder::Desired(deg) => {
                let _ = set_ped_desired_heading_deg(gt, ctx, ped, deg);
            }
            TurnOrder::Achieve(deg) => {
                given &= issue_achieve_heading(gt, ctx, handle, deg);
            }
            TurnOrder::Slew(deg) => {
                if let Some(h) = handle {
                    let _ = set_entity_heading_deg(gt, ctx, h, deg);
                }
            }
        }
    }

    // 4. Per-frame pace update via `SET_PED_DESIRED_MOVE_BLEND_RATIO`.
    if let Some(v) = plan.speed {
        let (mbr, _) = resolve_mbr(gt, ctx, ent_id, settings, v, plan.remote_mbr);
        let clamped = mbr.clamp(0.0, 3.0);
        if set_ped_desired_mbr(gt, ctx, ped, clamped) {
            applied_mbr = Some(clamped);
        }
    }

    // 5. Bounded sprint catch-up move-rate override (`1.0..=1.15`).
    let rate_applied = if let Some(r) = plan.move_rate.filter(|r| r.is_finite() && *r > 1.0) {
        let clamped = r.clamp(1.0, SPRINT_RATE_ENGINE_MAX);
        set_ped_loco_move_rate(gt, ctx, ent_id, Some(clamped));
        copy.loco_boosted = true;
        Some(clamped)
    } else if copy.loco_boosted {
        set_ped_loco_move_rate(gt, ctx, ent_id, None);
        copy.loco_boosted = false;
        None
    } else {
        None
    };

    // 6. Animating-only soft position convergence via light `CEntity::SetPosition(..., bWarp=0)`.
    if let Some(conv) = plan.converge
        && set_position_light(gt, ctx.ped_slab, ped, conv.pos)
    {
        converged_m = Some(conv.step_m);
    }

    (given, applied_mbr, converged_m, rate_applied)
}

fn resolve_mbr(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    ent_id: u32,
    settings: &LocoSettings,
    speed_mps: f32,
    remote_mbr: Option<f32>,
) -> (f32, bool) {
    let engine_mbr = if settings.game_blend && ent_id != 0 {
        let fn_rva = resolve_rva(
            ctx.rvas,
            "ped_speed_to_mbr_inner",
            rvas::RVA_PED_SPEED_TO_MBR_INNER,
        );
        if ctx.base != 0 && fn_rva != 0 && speed_mps.is_finite() {
            // SAFETY: verified `CTravelSpeed::SpeedToMBR(u32 ent_id, f32 mps, null) -> f32`.
            let f: extern "system" fn(u32, f32, *const core::ffi::c_void) -> f32 =
                unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
            Some(f(ent_id, speed_mps.max(0.0), core::ptr::null()))
        } else {
            None
        }
    } else {
        None
    };
    pick_blend(settings, speed_mps, engine_mbr, remote_mbr)
}

// ---------------------------------------------------------------------------
// 4. Discrete state replay (`apply_discrete_state`)
// ---------------------------------------------------------------------------

/// Replays discrete state transitions and continuous actions (jump/climb/vault
/// at take-off pos/heading, ragdoll + retrigger, aiming + mirrored bullets,
/// stance, emotes, vehicle enter/exit/seat change, death/health, plus gated
/// experimental S4 B.3 natives for reload/melee/cover/animated enter-exit).
pub fn apply_discrete_state(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    copy: &mut CopyHandle,
    prev: &RemotePedTarget,
    next: &RemotePedTarget,
    opts: DiscreteApplyOptions,
) -> DiscreteApplyOutcome {
    let mut out = DiscreteApplyOutcome::default();
    if !copy.is_live(ctx.ped_slab) || ctx.base == 0 {
        return out;
    }

    let ped = copy.entity;
    let ent_id = copy.entity_id;
    let handle = copy.ensure_script_handle(gt, ctx);
    let now_ms = next.timestamp_ms;
    let transitions = detect_discrete_transitions(prev, next);

    let mut jump_edge: Option<([f32; 3], f32)> = None;
    let mut climb_edge: Option<(ClimbKind, [f32; 3], f32)> = None;
    let mut fell_now = false;
    let experimental_on = EXPERIMENTAL_NATIVES_ENABLED && opts.enable_unverified_natives;

    for ev in transitions {
        match ev {
            DiscreteEvent::Died => {
                if set_ped_health(gt, ctx, ped, 0.0) {
                    out.killed = true;
                }
                copy.aim.reset();
                copy.air.reset();
                copy.walk_hold = WalkHold::Busy;
                out.hold = WalkHold::Busy;
                return out;
            }
            DiscreteEvent::Revived => {
                copy.walk_hold = WalkHold::Normal;
                copy.walker.reset_handback();
            }
            DiscreteEvent::RagdollStart { timestamp_ms } if opts.sync_ragdoll => {
                trigger_ped_nm_ragdoll(gt, ctx, ped, 1500, 4000);
                copy.last_ragdoll_ms = Some(timestamp_ms);
                copy.busy_until_ms = now_ms + 3000.0;
                copy.aim.reset();
                copy.air.reset();
                copy.active_emote = None;
                fell_now = true;
                out.ragdoll_triggered = true;
            }
            DiscreteEvent::RagdollEnd => {
                copy.busy_until_ms = 0.0;
                copy.walker.reset_handback();
            }
            DiscreteEvent::Jump {
                pos, heading_deg, ..
            } => {
                jump_edge = Some((pos, heading_deg));
            }
            DiscreteEvent::Climb {
                kind,
                pos,
                heading_deg,
                ..
            } => {
                climb_edge = Some((kind, pos, heading_deg));
            }
            DiscreteEvent::VehicleEnter {
                vehicle_ptr,
                seat,
                animated,
            } if opts.sync_vehicle_seat => {
                let mut did_animated = false;
                if animated && experimental_on {
                    if try_experimental_task_enter_vehicle(gt, ctx, handle, vehicle_ptr, seat) {
                        out.experimental_invoked += 1;
                        did_animated = true;
                    }
                }
                if !did_animated && !animated {
                    if warp_ped_into_vehicle_seat(gt, ctx, ped, vehicle_ptr, seat) {
                        copy.active_vehicle_ptr = vehicle_ptr;
                        copy.active_seat = Some(seat);
                        out.vehicle_entered = true;
                    }
                }
            }
            DiscreteEvent::VehicleSeatChange { vehicle_ptr, seat } if opts.sync_vehicle_seat => {
                if warp_ped_into_vehicle_seat(gt, ctx, ped, vehicle_ptr, seat) {
                    copy.active_vehicle_ptr = vehicle_ptr;
                    copy.active_seat = Some(seat);
                    out.vehicle_entered = true;
                }
            }
            DiscreteEvent::VehicleExit { animated } if opts.sync_vehicle_seat => {
                let mut did_animated = false;
                if animated && experimental_on {
                    if try_experimental_task_leave_vehicle(gt, ctx, handle) {
                        out.experimental_invoked += 1;
                        did_animated = true;
                    }
                }
                if !did_animated && !animated {
                    detach_ped_from_vehicle(gt, ctx, ped);
                    copy.active_vehicle_ptr = 0;
                    copy.active_seat = None;
                    copy.walker.reset_handback();
                    out.vehicle_exited = true;
                }
            }
            DiscreteEvent::StanceChanged(stance) if opts.sync_stance_and_emote => {
                if apply_ped_stance(gt, ctx, ped, stance) {
                    copy.applied_stance = stance;
                    out.stance_changed = true;
                }
            }
            DiscreteEvent::EmoteStart(emote) if opts.sync_stance_and_emote => {
                if play_emote_on_ped(gt, ctx, handle, emote) {
                    copy.active_emote = Some(emote);
                    out.emote_started = true;
                }
            }
            DiscreteEvent::EmoteStop if opts.sync_stance_and_emote => {
                if let Some(prev_em) = copy.active_emote.take() {
                    if prev_em.upper_body {
                        clear_ped_secondary_task(gt, ctx, ped);
                    } else {
                        clear_ped_tasks(gt, ctx, handle);
                    }
                    out.emote_stopped = true;
                }
            }
            DiscreteEvent::ReloadStart if experimental_on => {
                // S4 B.3 [UNVERIFIED — Test B2]: WEAPON::MAKE_PED_RELOAD (`0x04AA6150`).
                if try_experimental_make_ped_reload(gt, ctx, ped) {
                    out.experimental_invoked += 1;
                }
            }
            DiscreteEvent::MeleeStart if experimental_on => {
                // S4 B.3 [UNVERIFIED — Test B6]: TASK_PUT_PED_DIRECTLY_INTO_MELEE (64-bit p0!).
                if try_experimental_melee(gt, ctx, handle) {
                    out.experimental_invoked += 1;
                }
            }
            DiscreteEvent::CoverEnter {
                pos,
                heading_deg,
                facing_left,
            } if experimental_on => {
                // S4 B.3 [UNVERIFIED — Test B5]: TASK_PUT_PED_DIRECTLY_INTO_COVER.
                if try_experimental_enter_cover(gt, ctx, handle, pos, heading_deg, facing_left) {
                    copy.in_cover = true;
                    out.experimental_invoked += 1;
                }
            }
            DiscreteEvent::CoverExit => {
                if copy.in_cover {
                    let _ = clear_ped_tasks_advanced(gt, ctx, handle, false, true, false, false);
                    copy.in_cover = false;
                }
            }
            _ => {}
        }
    }

    // Vehicle seated hold.
    if !next.on_foot() {
        copy.aim.reset();
        copy.air.reset();
        copy.active_emote = None;
        copy.walk_hold = WalkHold::InVehicle;
        out.hold = WalkHold::InVehicle;
        return out;
    }

    // Sustained ragdoll retrigger while remote stays ragdolled.
    let remote_ragdoll = next.discrete_flags.contains(DiscreteFlags::RAGDOLL)
        || (next.flags & ped_flag::RAGDOLL) != 0;
    if opts.sync_ragdoll && remote_ragdoll && !fell_now {
        let copy_rag = read_ped_ragdolling(gt, ctx, ent_id);
        let since = copy.last_ragdoll_ms.map(|t| now_ms - t);
        if should_retrigger_ragdoll(true, copy_rag, since) {
            trigger_ped_nm_ragdoll(gt, ctx, ped, 1000, 2500);
            copy.last_ragdoll_ms = Some(now_ms);
            out.ragdoll_triggered = true;
        }
        copy.busy_until_ms = copy.busy_until_ms.max(now_ms) + 100.0;
    }
    let busy_ragdoll = now_ms < copy.busy_until_ms;

    // Read copy's current transform for air/aim/bullet math.
    let tf = match ctx.ped_slab {
        Some(slab) => read_matrix_in_slab(slab, ped as usize, ctx.rvas)
            .or_else(|| read_matrix_veh(ped as usize, ctx.rvas)),
        None => read_matrix_veh(ped as usize, ctx.rvas),
    };
    let here = tf.map_or(next.pos, |t| t.pos);
    let copy_up = tf.map_or([0.0, 0.0, 1.0], |t| t.up);
    let (sn, cs) = next.heading_deg.to_radians().sin_cos();
    let fwd = [-sn, cs];

    // One-shot Jump / Climb / Vault state machine (at take-off pos/heading).
    let swimming = next.discrete_flags.contains(DiscreteFlags::SWIMMING)
        || (next.flags & ped_flag::SWIMMING) != 0;
    let fn_jump = resolve_rva(ctx.rvas, "task_jump_h", rvas::RVA_TASK_JUMP_H);
    let fn_climb = resolve_rva(ctx.rvas, "task_climb_h", rvas::RVA_TASK_CLIMB_H);
    let need_air_read = opts.sync_jump
        && (copy.air.is_active()
            || jump_edge.is_some()
            || climb_edge.is_some()
            || next.discrete_flags.contains(DiscreteFlags::FALLING));
    let (copy_jumping, copy_climbing, copy_falling, copy_in_air) = if need_air_read {
        read_copy_air_predicates(gt, ctx, ped, ent_id, handle)
    } else {
        (false, false, false, false)
    };
    let air_plan = copy.air.step(&AirInput {
        frame: copy.frame,
        now_ms,
        enabled: opts.sync_jump && !swimming,
        on_foot: true,
        blocked: busy_ragdoll,
        jump_edge: if fell_now { None } else { jump_edge },
        climb_edge: if fell_now { None } else { climb_edge },
        remote_discrete: next.discrete_flags,
        here,
        copy_jumping,
        copy_climbing_or_vaulting: copy_climbing,
        copy_falling,
        copy_in_air,
        has_task_jump: fn_jump != 0,
        has_task_climb: fn_climb != 0,
    });
    out.air_entered_fallback = air_plan.entered_fallback;
    if fell_now && let Some((jp, _)) = jump_edge {
        out.jump_edge_status = Some(JumpEdgeStatus::Blocked("ragdoll_this_frame"));
        out.jump_edge_dist_m = Some(dist_3d(here, jp));
    } else {
        out.jump_edge_status = air_plan.jump_edge_status;
        out.jump_edge_dist_m = air_plan.jump_edge_dist_m;
    }
    match air_plan.action {
        AirAction::TriggerClimb {
            align_pos,
            align_heading_deg,
            ..
        } => {
            if let Some(h) = handle {
                let _ =
                    set_entity_coords_heading_no_offset(gt, ctx, h, align_pos, align_heading_deg);
                if issue_task_climb(gt, ctx, h) {
                    out.climb_triggered = true;
                }
            }
            copy.aim.reset();
            copy.walker.forget();
        }
        AirAction::TriggerJump {
            align_pos,
            align_heading_deg,
        } => {
            if let Some(h) = handle {
                // Align to take-off pose only when close (within trigger radius) before TASK_JUMP,
                // preserving horizontal running momentum so the jump arc matches the remote.
                if dist_3d(here, align_pos) > 0.25 {
                    let _ = set_entity_coords_heading_no_offset(
                        gt,
                        ctx,
                        h,
                        align_pos,
                        align_heading_deg,
                    );
                    if speed_xy(next.vel) >= loco::MOVING_ON_MPS {
                        let _ = set_velocity_with_handle(
                            gt,
                            ctx.base,
                            ctx.rvas,
                            h,
                            [next.vel[0], next.vel[1], 0.0],
                        );
                    }
                }
                if issue_task_jump(gt, ctx, h) {
                    out.jump_triggered = true;
                } else {
                    out.jump_edge_status = Some(JumpEdgeStatus::Blocked("issue_task_jump_failed"));
                }
            } else {
                out.jump_edge_status = Some(JumpEdgeStatus::Blocked("no_script_handle"));
            }
            copy.aim.reset();
            copy.walker.forget();
        }
        AirAction::Landed => {
            copy.walker.reset_handback();
        }
        AirAction::None | AirAction::TrackXyOnly | AirAction::FallbackXyz => {}
    }

    // Mirrored `damage = 0` bullets (`SHOOT_SINGLE_BULLET_BETWEEN_COORDS`).
    let armed = next.weapon_hash != 0;
    let aim_at = next
        .aim_target
        .filter(|t| t.iter().all(|v| v.is_finite()) && *t != [0.0; 3])
        .unwrap_or([
            next.pos[0] + fwd[0] * 30.0,
            next.pos[1] + fwd[1] * 30.0,
            next.pos[2] + 1.2,
        ]);
    let mut fired_now = false;
    if opts.sync_fire {
        let batch = plan_peer_shots(prev.shot_count, next.shot_count, next.state_age_s, armed && !fell_now);
        if batch.spawn > 0
            && let Some(h) = handle
        {
            let wep_pos = read_ped_weapon_entity_pos(gt, ctx, ped);
            if let Some((start, end, _)) =
                compute_bullet_segment(wep_pos, here, copy_up, fwd, aim_at)
            {
                for _ in 0..batch.spawn {
                    if shoot_single_bullet_zero_damage(gt, ctx, h, start, end, next.weapon_hash) {
                        out.bullets_fired += 1;
                    }
                }
                fired_now = out.bullets_fired > 0;
            }
        }
    }

    // Standing & moving aiming (`TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD`, cmd 0x54).
    let remote_aiming = next.discrete_flags.contains(DiscreteFlags::AIMING)
        || (next.flags & ped_flag::AIMING) != 0;
    let full_body_emote = copy.active_emote.is_some_and(|e| !e.upper_body);
    let aim_task_ended = opts.sync_aim
        && copy.aim.needs_status_check(copy.frame)
        && handle
            .and_then(|h| get_script_task_status(gt, ctx, h, CMD_ID_GO_WHILE_AIMING))
            .is_some_and(|s| s >= 3);
    let aim_plan = copy.aim.step(&AimInput {
        frame: copy.frame,
        now_ms,
        enabled: opts.sync_aim && !swimming,
        on_foot: true,
        armed,
        blocked: busy_ragdoll || air_plan.active() || full_body_emote,
        remote_aiming,
        just_fired: fired_now,
        here,
        target_pos: next.pos,
        vel: next.vel,
        aim_at,
        task_ended: aim_task_ended,
    });
    match aim_plan.action {
        AimAction::Issue {
            go_coord,
            aim_coord,
            move_blend,
            target_speed_mps,
        } => {
            if let Some(h) = handle
                && issue_go_while_aiming(gt, ctx, h, go_coord, aim_coord, move_blend)
            {
                out.aim_issued = true;
                copy.walker.forget();
            }
            let (b, _) = resolve_mbr(gt, ctx, ent_id, &copy.loco_settings, target_speed_mps, None);
            let _ = set_ped_desired_mbr(gt, ctx, ped, b.clamp(0.0, 2.0));
        }
        AimAction::Hold => {
            if let Some(spd) = aim_plan.live_speed_mps {
                let (b, _) = resolve_mbr(gt, ctx, ent_id, &copy.loco_settings, spd, None);
                let _ = set_ped_desired_mbr(gt, ctx, ped, b.clamp(0.0, 2.0));
            }
        }
        AimAction::ClearToWalk => {
            if !clear_ped_tasks_advanced(gt, ctx, handle, false, true, false, false) {
                clear_ped_tasks(gt, ctx, handle);
            }
            copy.walker.forget();
            out.aim_cleared = true;
        }
        AimAction::None => {}
    }

    // Mirror health fraction when provided & changed meaningfully.
    if let Some(frac) = next.health_fraction.filter(|f| f.is_finite() && *f > 0.0)
        && let Some((cur, max)) = read_ped_health(gt, ctx, ped, false)
        && max > 0.0
        && cur > 0.0
        && ((cur / max) - frac.clamp(0.0, 1.0)).abs() >= 0.05
    {
        let _ = set_ped_health(gt, ctx, ped, frac.clamp(0.0, 1.0) * max);
    }

    let hold = if busy_ragdoll {
        WalkHold::Busy
    } else if matches!(air_plan.action, AirAction::FallbackXyz) {
        WalkHold::AirFallbackXyz
    } else if air_plan.active() {
        WalkHold::AirXyOnly
    } else if aim_plan.active {
        WalkHold::Aiming
    } else if full_body_emote {
        WalkHold::Emote
    } else {
        WalkHold::Normal
    };
    copy.walk_hold = hold;
    out.hold = hold;
    out
}

// ---------------------------------------------------------------------------
// Thin verified game-thread native wrappers
// ---------------------------------------------------------------------------

fn read_ped_ragdolling(gt: &GameThread, ctx: &PedContext<'_>, ent_id: u32) -> Option<bool> {
    let r = resolve_rva(
        ctx.rvas,
        "ped_ragdoll_state_comp",
        rvas::RVA_PED_RAGDOLL_STATE_COMP,
    );
    let comp = lookup_ecs_comp(gt, ctx.base, r, ent_id)?;
    veh_read::<u32>((comp + rvas::OFF_RAGDOLL_STATE_WORD) as usize)
        .map(|w| (w & 0xF) == rvas::RAGDOLL_STATE_RAGDOLLING)
}

fn read_copy_air_predicates(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    ent_id: u32,
    handle: Option<ScriptHandle>,
) -> (bool, bool, bool, bool) {
    let r_jump = resolve_rva(ctx.rvas, "ped_is_jumping", rvas::RVA_PED_IS_JUMPING);
    let mut jumping = call_ped_bool(gt, ctx.base, r_jump, ped).unwrap_or(false);
    let sc_rva = resolve_rva(ctx.rvas, "ped_shooting_comp", rvas::RVA_PED_SHOOTING_COMP);
    let (mut climbing, falling) = if let Some(sc) = lookup_ecs_comp(gt, ctx.base, sc_rva, ent_id) {
        let c = veh_read::<u8>((sc + rvas::OFF_SHOOTING_COMP_CLIMBING) as usize)
            .is_some_and(|b| (b & rvas::MASK_SHOOTING_COMP_CLIMBING) != 0);
        let v = veh_read::<u8>((sc + rvas::OFF_SHOOTING_COMP_VAULTING) as usize)
            .is_some_and(|b| (b & rvas::MASK_SHOOTING_COMP_VAULTING) != 0);
        let f = veh_read::<u8>((sc + rvas::OFF_SHOOTING_COMP_FALLING) as usize)
            .is_some_and(|b| (b & rvas::MASK_SHOOTING_COMP_FALLING) != 0);
        (c || v, f)
    } else {
        let r_climb = resolve_rva(ctx.rvas, "ped_is_climbing", rvas::RVA_PED_IS_CLIMBING);
        let r_vault = resolve_rva(ctx.rvas, "ped_is_vaulting", rvas::RVA_PED_IS_VAULTING);
        let r_fall = resolve_rva(ctx.rvas, "ped_is_falling", rvas::RVA_PED_IS_FALLING);
        let c = call_ped_bool(gt, ctx.base, r_climb, ped) == Some(true)
            || call_ped_bool(gt, ctx.base, r_vault, ped) == Some(true);
        let f = call_ped_bool(gt, ctx.base, r_fall, ped) == Some(true);
        (c, f)
    };
    // Also honor live verified `GET_SCRIPT_TASK_STATUS` performing state (`1`) for
    // `TASK_JUMP` (`0x70`) and `TASK_CLIMB` (`0x13`) so anticipation/transition frames
    // are recognized without double-triggering or falling back prematurely.
    if let Some(h) = handle {
        if !jumping && get_script_task_status(gt, ctx, h, CMD_ID_JUMP) == Some(1) {
            jumping = true;
        }
        if !climbing && get_script_task_status(gt, ctx, h, CMD_ID_CLIMB) == Some(1) {
            climbing = true;
        }
    }
    let rc_rva = resolve_rva(
        ctx.rvas,
        "get_ped_ragdoll_comp",
        rvas::RVA_GET_PED_RAGDOLL_COMP,
    );
    let in_air = lookup_ecs_comp(gt, ctx.base, rc_rva, ent_id)
        .and_then(|rc| veh_read::<u8>((rc + rvas::OFF_RAGDOLL_COMP_FLAGS) as usize))
        .is_some_and(|b| (b & rvas::MASK_RAGDOLL_COMP_IN_AIR) != 0);
    (jumping, climbing, falling, in_air)
}

fn set_ped_health(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64, hp: f32) -> bool {
    let r_hc = resolve_rva(
        ctx.rvas,
        "get_ped_health_comp",
        rvas::RVA_GET_PED_HEALTH_COMP,
    );
    let r_set = resolve_rva(
        ctx.rvas,
        "health_comp_set_health",
        rvas::RVA_HEALTH_COMP_SET_HEALTH,
    );
    if ctx.base == 0 || r_hc == 0 || r_set == 0 || !hp.is_finite() {
        return false;
    }
    let get_hc: extern "system" fn(u64, u8) -> u64 =
        unsafe { core::mem::transmute((ctx.base + r_hc) as usize) };
    let hc = get_hc(ped, 1);
    if (hc as usize) < USER_MIN_ADDR {
        return false;
    }
    let set_hp: extern "system" fn(u64, f32, u32) =
        unsafe { core::mem::transmute((ctx.base + r_set) as usize) };
    set_hp(hc, hp.max(0.0), 0);
    true
}

fn set_ped_loco_move_rate(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ent_id: u32,
    rate: Option<f32>,
) {
    let r = resolve_rva(ctx.rvas, "get_ped_loco_comp", rvas::RVA_GET_PED_LOCO_COMP);
    let Some(loco) = lookup_ecs_comp(gt, ctx.base, r, ent_id) else {
        return;
    };
    match rate {
        Some(v) if v.is_finite() => {
            let _ = veh_write::<u8>((loco + rvas::OFF_LOCO_MOVE_RATE_ENABLE) as usize, 1);
            let _ = veh_write::<f32>(
                (loco + rvas::OFF_LOCO_MOVE_RATE_VAL) as usize,
                v.clamp(0.5, 2.5),
            );
        }
        _ => {
            let _ = veh_write::<u8>((loco + rvas::OFF_LOCO_MOVE_RATE_ENABLE) as usize, 0);
            let _ = veh_write::<f32>((loco + rvas::OFF_LOCO_MOVE_RATE_VAL) as usize, 1.0);
        }
    }
}

fn issue_go_straight(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: Option<ScriptHandle>,
    target: [f32; 3],
    heading_deg: Option<f32>,
    blend: f32,
) -> bool {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "task_go_straight_to_coord_h",
        rvas::RVA_TASK_GO_STRAIGHT_TO_COORD_H,
    );
    let Some(h) = handle.filter(|h| h.is_valid()) else {
        return false;
    };
    if ctx.base == 0 || fn_rva == 0 || !target.iter().all(|v| v.is_finite()) {
        return false;
    }
    let final_heading = match heading_deg {
        Some(deg) if deg.is_finite() => deg.to_radians(),
        _ => GO_STRAIGHT_NO_HEADING,
    };
    let params = GoStraightParams {
        target: [target[0], target[1], target[2], 0.0],
        move_blend: blend.clamp(0.0, 3.0),
        timeout_ms: -1,
        flag: 0,
        _pad18: [0; 3],
        unknown_1c: SLIDE_M,
        final_heading,
        face_entity: [0; 4],
        _pad34: [0; 3],
        face_pos: [0.0; 4],
    };
    // SAFETY: verified `TASK_GO_STRAIGHT_TO_COORD(&ScriptHandle, &GoStraightParams)` under
    // native-lock-before-task-registry ordering.
    let go: extern "system" fn(*const ScriptHandle, *const GoStraightParams) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    with_task_lock_order(gt, ctx.base, ctx.rvas, || go(&h, &params));
    true
}

fn set_ped_desired_mbr(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64, mbr: f32) -> bool {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "set_ped_desired_move_blend_ratio",
        rvas::RVA_SET_PED_DESIRED_MBR,
    );
    if ctx.base == 0 || fn_rva == 0 || !mbr.is_finite() {
        return false;
    }
    let f: extern "system" fn(u64, f32) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(ped, mbr.clamp(0.0, 3.0));
    true
}

fn set_ped_desired_heading_deg(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    heading_deg: f32,
) -> bool {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "set_ped_desired_heading",
        rvas::RVA_SET_PED_DESIRED_HEADING,
    );
    if ctx.base == 0 || fn_rva == 0 || !heading_deg.is_finite() {
        return false;
    }
    let f: extern "system" fn(u64, f32) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(ped, heading_deg.to_radians());
    true
}

fn issue_achieve_heading(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: Option<ScriptHandle>,
    heading_deg: f32,
) -> bool {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "task_achieve_heading_h",
        rvas::RVA_TASK_ACHIEVE_HEADING_H,
    );
    if ctx.base == 0 || fn_rva == 0 {
        return true;
    }
    let Some(h) = handle.filter(|h| h.is_valid()) else {
        return false;
    };
    if !heading_deg.is_finite() {
        return false;
    }
    let f: extern "system" fn(*const ScriptHandle, f32, i32) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    with_task_lock_order(gt, ctx.base, ctx.rvas, || {
        f(&h, heading_deg.to_radians(), TURN_TIMEOUT_MS)
    });
    true
}

fn set_entity_heading_deg(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: ScriptHandle,
    heading_deg: f32,
) -> bool {
    let fn_rva = resolve_rva(ctx.rvas, "set_entity_heading_h", rvas::RVA_SET_ENTITY_HEADING_H);
    if ctx.base == 0 || fn_rva == 0 || !handle.is_valid() || !heading_deg.is_finite() {
        return false;
    }
    let f: extern "system" fn(*const ScriptHandle, f32) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(&handle, heading_deg.to_radians());
    true
}

fn set_entity_coords_no_offset(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: ScriptHandle,
    pos: [f32; 3],
) -> bool {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "set_entity_coords_no_offset_h",
        rvas::RVA_SET_ENTITY_COORDS_NO_OFFSET_H,
    );
    if ctx.base == 0
        || fn_rva == 0
        || !handle.is_valid()
        || !pos.iter().all(|v| v.is_finite() && v.abs() < 32_768.0)
    {
        return false;
    }
    let v = Vec4A([pos[0], pos[1], pos[2], 0.0]);
    // arg 3 = 1 (`keep_tasks = 1`, verified in `hook.rs:36377`).
    let f: extern "system" fn(*const ScriptHandle, *const Vec4A, u8, u8, u8, f32) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(&handle, &v, 1, 0, 0, 0.0);
    true
}

fn set_entity_coords_heading_no_offset(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: ScriptHandle,
    pos: [f32; 3],
    heading_deg: f32,
) -> bool {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "set_entity_coords_heading_no_offset_h",
        rvas::RVA_SET_ENTITY_COORDS_HEADING_NO_OFFSET_H,
    );
    if ctx.base == 0
        || fn_rva == 0
        || !handle.is_valid()
        || !heading_deg.is_finite()
        || !pos.iter().all(|v| v.is_finite() && v.abs() < 32_768.0)
    {
        return false;
    }
    let v = Vec4A([pos[0], pos[1], pos[2], 0.0]);
    let f: extern "system" fn(*const ScriptHandle, *const Vec4A, f32, u8, u8, f32) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(&handle, &v, heading_deg.to_radians(), 1, 0, 0.0);
    true
}

fn get_script_task_status(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: ScriptHandle,
    cmd_id: u32,
) -> Option<i32> {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "get_script_task_status_h",
        rvas::RVA_GET_SCRIPT_TASK_STATUS_H,
    );
    if ctx.base == 0 || fn_rva == 0 || !handle.is_valid() {
        return None;
    }
    let f: extern "system" fn(*const ScriptHandle, u32) -> i32 =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    Some(f(&handle, cmd_id))
}

fn clear_ped_tasks(gt: &GameThread, ctx: &PedContext<'_>, handle: Option<ScriptHandle>) {
    let fn_rva = resolve_rva(ctx.rvas, "clear_ped_tasks", rvas::RVA_CLEAR_PED_TASKS);
    if ctx.base == 0 || fn_rva == 0 {
        return;
    }
    if let Some(h) = handle.filter(|h| h.is_valid()) {
        let f: extern "system" fn(*const ScriptHandle, u8) =
            unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
        with_task_lock_order(gt, ctx.base, ctx.rvas, || f(&h, 1));
    }
}

fn clear_ped_tasks_advanced(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: Option<ScriptHandle>,
    reset_loco: bool,
    clear_primary: bool,
    clear_secondary: bool,
    reset_motion: bool,
) -> bool {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "clear_ped_tasks_advanced_h",
        rvas::RVA_CLEAR_PED_TASKS_ADVANCED_H,
    );
    let Some(h) = handle.filter(|h| h.is_valid()) else {
        return false;
    };
    if ctx.base == 0 || fn_rva == 0 {
        return false;
    }
    let f: extern "system" fn(*const ScriptHandle, u8, u8, u8, u8) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    with_task_lock_order(gt, ctx.base, ctx.rvas, || {
        f(
            &h,
            u8::from(reset_loco),
            u8::from(clear_primary),
            u8::from(clear_secondary),
            u8::from(reset_motion),
        )
    });
    true
}

fn clear_ped_secondary_task(gt: &GameThread, ctx: &PedContext<'_>, ped: u64) {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "clear_ped_secondary_task",
        rvas::RVA_CLEAR_PED_SECONDARY_TASK,
    );
    if ctx.base != 0 && fn_rva != 0 && (ped as usize) >= USER_MIN_ADDR {
        let f: extern "system" fn(u64) =
            unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
        with_task_lock_order(gt, ctx.base, ctx.rvas, || f(ped));
    }
}

fn issue_task_jump(gt: &GameThread, ctx: &PedContext<'_>, handle: ScriptHandle) -> bool {
    let fn_rva = resolve_rva(ctx.rvas, "task_jump_h", rvas::RVA_TASK_JUMP_H);
    if ctx.base == 0 || fn_rva == 0 || !handle.is_valid() {
        return false;
    }
    let f: extern "system" fn(*const ScriptHandle) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    with_task_lock_order(gt, ctx.base, ctx.rvas, || f(&handle));
    true
}

fn issue_task_climb(gt: &GameThread, ctx: &PedContext<'_>, handle: ScriptHandle) -> bool {
    let fn_rva = resolve_rva(ctx.rvas, "task_climb_h", rvas::RVA_TASK_CLIMB_H);
    if ctx.base == 0 || fn_rva == 0 || !handle.is_valid() {
        return false;
    }
    let f: extern "system" fn(*const ScriptHandle) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    with_task_lock_order(gt, ctx.base, ctx.rvas, || f(&handle));
    true
}

fn trigger_ped_nm_ragdoll(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    min_ms: i32,
    max_ms: i32,
) {
    let fn_can = resolve_rva(
        ctx.rvas,
        "ped_set_can_ragdoll_direct",
        rvas::RVA_PED_SET_CAN_RAGDOLL_DIRECT,
    );
    if ctx.base != 0 && fn_can != 0 {
        let f: extern "system" fn(u64, u8) =
            unsafe { core::mem::transmute((ctx.base + fn_can) as usize) };
        f(ped, 1);
    }
    let fn_nm = resolve_rva(
        ctx.rvas,
        "give_ped_nm_message",
        rvas::RVA_GIVE_PED_NM_MESSAGE,
    );
    let task_hash = resolve_rva(
        ctx.rvas,
        "nm_relax_task_hash",
        u64::from(rvas::HASH_NM_RELAX_TASK),
    ) as u32;
    if ctx.base != 0 && fn_nm != 0 && task_hash != 0 {
        let params = NmRagdollParams::relax(task_hash, min_ms, max_ms);
        let f: extern "system" fn(u64, *const u8) -> u8 =
            unsafe { core::mem::transmute((ctx.base + fn_nm) as usize) };
        let _ = f(ped, params.0.as_ptr());
    }
}

fn apply_ped_stance(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64, stance: PedStance) -> bool {
    let fn_rva = resolve_rva(ctx.rvas, "set_ped_stance", rvas::RVA_SET_PED_STANCE);
    if ctx.base == 0 || fn_rva == 0 {
        return false;
    }
    let f: extern "system" fn(u64, u32, u8) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(ped, (stance as u32).min(4), 1);
    true
}

fn issue_go_while_aiming(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: ScriptHandle,
    go_coord: [f32; 3],
    aim_coord: [f32; 3],
    move_blend: f32,
) -> bool {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "task_go_to_coord_while_aiming_h",
        rvas::RVA_TASK_GO_TO_COORD_WHILE_AIMING_H,
    );
    if ctx.base == 0
        || fn_rva == 0
        || !handle.is_valid()
        || !go_coord.iter().all(|v| v.is_finite())
        || !aim_coord.iter().all(|v| v.is_finite())
    {
        return false;
    }
    let go = Vec4A([go_coord[0], go_coord[1], go_coord[2], 0.0]);
    let aim = Vec4A([aim_coord[0], aim_coord[1], aim_coord[2], 0.0]);
    // SAFETY: verified 9-arg x64 ABI `0x044E65E0`; `go`, `aim`, `&ZERO_SCRIPT_HANDLE` 16B aligned.
    let f: extern "system" fn(
        *const ScriptHandle,
        *const Vec4A,
        *const Vec4A,
        f32,
        f32,
        u32,
        u32,
        u32,
        *const ScriptHandle,
    ) = unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    with_task_lock_order(gt, ctx.base, ctx.rvas, || {
        f(
            &handle,
            &go,
            &aim,
            move_blend.clamp(0.0, 3.0),
            0.5,
            0,
            0x10,
            0,
            &ZERO_SCRIPT_HANDLE,
        )
    });
    true
}

fn read_ped_weapon_entity_pos(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
) -> Option<[f32; 3]> {
    let fn_wep = resolve_rva(
        ctx.rvas,
        "get_current_ped_weapon_entity_index",
        rvas::RVA_GET_CURRENT_PED_WEAPON_ENTITY_INDEX,
    );
    let fn_ent = resolve_rva(
        ctx.rvas,
        "entity_from_script_handle",
        rvas::RVA_ENTITY_FROM_SCRIPT_HANDLE,
    );
    if ctx.base == 0 || fn_wep == 0 || fn_ent == 0 {
        return None;
    }
    let mut wep_h = ScriptHandle::default();
    let get_wep: extern "system" fn(*mut ScriptHandle, u64, i32) =
        unsafe { core::mem::transmute((ctx.base + fn_wep) as usize) };
    get_wep(&mut wep_h, ped, 0);
    if !wep_h.is_valid() {
        return None;
    }
    let resolve: extern "system" fn(*const ScriptHandle) -> u64 =
        unsafe { core::mem::transmute((ctx.base + fn_ent) as usize) };
    let wep_ptr = resolve(&wep_h);
    if (wep_ptr as usize) < USER_MIN_ADDR {
        return None;
    }
    read_matrix_veh(wep_ptr as usize, ctx.rvas).map(|t| t.pos)
}

fn shoot_single_bullet_zero_damage(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    owner_h: ScriptHandle,
    start: [f32; 3],
    end: [f32; 3],
    weapon_hash: u32,
) -> bool {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "shoot_single_bullet_between_coords_h",
        rvas::RVA_SHOOT_SINGLE_BULLET_BETWEEN_COORDS_H,
    );
    if ctx.base == 0 || fn_rva == 0 || !owner_h.is_valid() || weapon_hash == 0 {
        return false;
    }
    let s = Vec4A([start[0], start[1], start[2], 0.0]);
    let e = Vec4A([end[0], end[1], end[2], 0.0]);
    // SAFETY: S4 B.4 Guardrail #4 — arg8 `f32 speed = -1.0` BEFORE arg9 `u8 is_invisible = 0`.
    let f: extern "system" fn(
        *const Vec4A,
        *const Vec4A,
        i32,
        u8,
        u32,
        *const ScriptHandle,
        u8,
        f32,
        u8,
    ) = unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(&s, &e, 0, 1, weapon_hash, &owner_h, 1, -1.0, 0);
    true
}

fn play_emote_on_ped(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: Option<ScriptHandle>,
    emote: EmoteState,
) -> bool {
    let Some(h) = handle.filter(|h| h.is_valid()) else {
        return false;
    };
    if !emote.is_active() || ctx.base == 0 {
        return false;
    }
    let fn_req = resolve_rva(
        ctx.rvas,
        "request_clip_dict_by_hash",
        rvas::RVA_REQUEST_CLIP_DICT_BY_HASH,
    );
    let fn_loaded = resolve_rva(
        ctx.rvas,
        "is_clip_dict_loaded",
        rvas::RVA_IS_CLIP_DICT_LOADED,
    );
    if fn_req != 0 && fn_loaded != 0 {
        let is_loaded: extern "system" fn(u32) -> u8 =
            unsafe { core::mem::transmute((ctx.base + fn_loaded) as usize) };
        if is_loaded(emote.clip_dict_hash) == 0 {
            let req: extern "system" fn(u32, i16) =
                unsafe { core::mem::transmute((ctx.base + fn_req) as usize) };
            req(emote.clip_dict_hash, -1i16);
            if is_loaded(emote.clip_dict_hash) == 0 {
                return false;
            }
        }
    }
    let fn_play = resolve_rva(ctx.rvas, "task_play_anim", rvas::RVA_TASK_PLAY_ANIM);
    if fn_play == 0 {
        return false;
    }
    let params = PlayAnimParams::new(
        emote.clip_dict_hash,
        emote.clip_hash,
        emote.looped,
        emote.upper_body,
        emote.hold_last,
    );
    let play: extern "system" fn(*const ScriptHandle, *const PlayAnimParams) =
        unsafe { core::mem::transmute((ctx.base + fn_play) as usize) };
    with_task_lock_order(gt, ctx.base, ctx.rvas, || play(&h, &params));
    true
}

fn warp_ped_into_vehicle_seat(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    veh: u64,
    seat: u8,
) -> bool {
    if ctx.base == 0 || (veh as usize) < USER_MIN_ADDR {
        return false;
    }
    let internal_seat = if seat == 0 {
        resolve_driver_seat_idx(gt, ctx, veh)
    } else {
        i32::from(seat)
    };
    let fn_unlock = resolve_rva(ctx.rvas, "veh_set_lock_flag", rvas::RVA_VEH_SET_LOCK_FLAG);
    if fn_unlock != 0
        && let Some(vh) = get_script_handle(gt, ctx.base, ctx.rvas, veh)
    {
        let unlock: extern "system" fn(*const ScriptHandle, u32) =
            unsafe { core::mem::transmute((ctx.base + fn_unlock) as usize) };
        unlock(&vh, 1);
    }
    let fn_direct = resolve_rva(
        ctx.rvas,
        "set_ped_into_vehicle_direct",
        rvas::RVA_SET_PED_INTO_VEHICLE_DIRECT,
    );
    if fn_direct != 0 {
        let f: extern "system" fn(u64, u64, u8, i32) =
            unsafe { core::mem::transmute((ctx.base + fn_direct) as usize) };
        f(ped, veh, 0, internal_seat);
        return true;
    }
    let fn_comp = resolve_rva(
        ctx.rvas,
        "get_ped_seat_warp_comp",
        rvas::RVA_GET_PED_SEAT_WARP_COMP,
    );
    let fn_warp = resolve_rva(
        ctx.rvas,
        "warp_ped_into_vehicle",
        rvas::RVA_WARP_PED_INTO_VEHICLE,
    );
    if fn_comp != 0 && fn_warp != 0 {
        let get_c: extern "system" fn(u64) -> u64 =
            unsafe { core::mem::transmute((ctx.base + fn_comp) as usize) };
        let comp = get_c(ped);
        if (comp as usize) >= USER_MIN_ADDR {
            let warp: extern "system" fn(u64, u64, i32, u64, f32) =
                unsafe { core::mem::transmute((ctx.base + fn_warp) as usize) };
            warp(comp, veh, internal_seat, 0x10u64, -1.0);
            return true;
        }
    }
    false
}

/// Detaches a ped from its vehicle seat.
///
/// `ped_detach_from_vehicle` (`0x078D0C0`) takes the ped's SEAT COMPONENT
/// (`get_ped_seat_warp_comp(ped)`), not the ped: it reads `[arg + 8] & !0xF` as the owning
/// entity and `+0x9C` from that. Passing the ped crashed a player at Gate 2 (read of `0xffc`).
/// Same call as the trainer's working `detach_ped_from_vehicle` (`src/hook.rs`), including the
/// `0x4_0000_0000` flags. Safe on a ped that is not in a vehicle (the game looks the vehicle up
/// and returns early).
fn detach_ped_from_vehicle(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64) {
    if ctx.base == 0 || (ped as usize) < USER_MIN_ADDR {
        return;
    }
    let fn_comp = resolve_rva(
        ctx.rvas,
        "get_ped_seat_warp_comp",
        rvas::RVA_GET_PED_SEAT_WARP_COMP,
    );
    let fn_detach = resolve_rva(
        ctx.rvas,
        "ped_detach_from_vehicle",
        rvas::RVA_PED_DETACH_FROM_VEHICLE,
    );
    if fn_comp == 0 || fn_detach == 0 {
        return;
    }
    let get_comp: extern "system" fn(u64) -> u64 =
        unsafe { core::mem::transmute((ctx.base + fn_comp) as usize) };
    let comp = get_comp(ped);
    if (comp as usize) < USER_MIN_ADDR {
        return;
    }
    let detach: extern "system" fn(u64, u64) =
        unsafe { core::mem::transmute((ctx.base + fn_detach) as usize) };
    detach(comp, 0x0000_0004_0000_0000);
}

// ---------------------------------------------------------------------------
// Experimental / unverified S4 B.3 apply wrappers (feature-gated OFF by default)
// ---------------------------------------------------------------------------

/// S4 B.3 [UNVERIFIED — Test B2]: `WEAPON::MAKE_PED_RELOAD(CPed*) -> u8` (`0x04AA6150`).
fn try_experimental_make_ped_reload(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64) -> bool {
    let fn_rva = resolve_rva(ctx.rvas, "make_ped_reload", rvas::RVA_MAKE_PED_RELOAD);
    if ctx.base == 0 || fn_rva == 0 {
        return false;
    }
    let f: extern "system" fn(u64) -> u8 =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(ped) != 0
}

/// S4 B.3 [UNVERIFIED — Test B6]: `TASK::TASK_PUT_PED_DIRECTLY_INTO_MELEE`
/// (handler `0x044C7DD0`, impl unextracted; S4 B.4 Guardrail #2: `p0` is 64-bit).
fn try_experimental_melee(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: Option<ScriptHandle>,
) -> bool {
    let Some(h) = handle.filter(|h| h.is_valid()) else {
        return false;
    };
    let Some(fn_rva) = resolve_optional_rva(ctx.rvas, "task_put_ped_into_melee") else {
        return false;
    };
    if ctx.base == 0 {
        return false;
    }
    // 64-bit `p0` per VISE ABI warning (S4 B.4 Guardrail #2).
    let f: extern "system" fn(
        *const ScriptHandle,
        *const ScriptHandle,
        u32,
        u32,
        u8,
        u8,
        u8,
        u8,
    ) -> u8 = unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(&h, &ZERO_SCRIPT_HANDLE, 1, 1, 0, 0, 1, 0) != 0
}

/// S4 B.3 [UNVERIFIED — Test B5]: `TASK::TASK_PUT_PED_DIRECTLY_INTO_COVER`
/// (handler `0x044C7CF0`, impl unextracted; S4 B.4 Guardrail #3).
fn try_experimental_enter_cover(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    handle: Option<ScriptHandle>,
    pos: [f32; 3],
    heading_deg: f32,
    facing_left: bool,
) -> bool {
    let Some(h) = handle.filter(|h| h.is_valid()) else {
        return false;
    };
    let Some(fn_rva) = resolve_optional_rva(ctx.rvas, "task_put_ped_directly_into_cover") else {
        return false;
    };
    if ctx.base == 0 || !pos.iter().all(|v| v.is_finite()) || !heading_deg.is_finite() {
        return false;
    }
    let v = Vec4A([pos[0], pos[1], pos[2], 0.0]);
    let f: extern "system" fn(*const ScriptHandle, *const Vec4A, i32, u8, f32, u8) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(&h, &v, -1, u8::from(facing_left), heading_deg.to_radians(), 0);
    true
}

/// S4 B.3 [UNVERIFIED — Test B3]: `TASK::TASK_ENTER_VEHICLE` (handler `0x04BFA020`, impl unextracted).
fn try_experimental_task_enter_vehicle(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped_h: Option<ScriptHandle>,
    veh_ptr: u64,
    seat: u8,
) -> bool {
    let Some(ph) = ped_h.filter(|h| h.is_valid()) else {
        return false;
    };
    let Some(fn_rva) = resolve_optional_rva(ctx.rvas, "task_enter_vehicle_h") else {
        return false;
    };
    let Some(vh) = get_script_handle(gt, ctx.base, ctx.rvas, veh_ptr) else {
        return false;
    };
    let internal_seat = if seat == 0 {
        resolve_driver_seat_idx(gt, ctx, veh_ptr)
    } else {
        i32::from(seat)
    };
    let f: extern "system" fn(*const ScriptHandle, *const ScriptHandle, i32, i32, f32, i32) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(&ph, &vh, 2500, internal_seat, 2.0, 1);
    true
}

/// S4 B.3 [UNVERIFIED — Test B3]: `TASK::TASK_LEAVE_ANY_VEHICLE` (handler `0x044C7440`, impl unextracted).
fn try_experimental_task_leave_vehicle(
    _gt: &GameThread,
    ctx: &PedContext<'_>,
    ped_h: Option<ScriptHandle>,
) -> bool {
    let Some(ph) = ped_h.filter(|h| h.is_valid()) else {
        return false;
    };
    let Some(fn_rva) = resolve_optional_rva(ctx.rvas, "task_leave_any_vehicle_h") else {
        return false;
    };
    let f: extern "system" fn(*const ScriptHandle, i32, i32) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(&ph, 0, 0);
    true
}

// ---------------------------------------------------------------------------
// Public kinematic / pose-mirror helpers (Phase 1 mirror-bones & Phase 3+)
// ---------------------------------------------------------------------------

/// Reads a ped's 64-bit appearance model hash (`CEntity+0x20 -> CBaseModelInfo+0x60`).
#[inline]
pub fn read_ped_model_hash64(ctx: &PedContext<'_>, ped: u64) -> u64 {
    read_entity_model_hash64(ctx, ctx.ped_slab, ped)
}

/// Clears a ped's active tasks on the game thread (`TASK::CLEAR_PED_TASKS`, `0x044F7490`).
pub fn clear_ped_tasks_pub(gt: &GameThread, ctx: &PedContext<'_>, handle: ScriptHandle) {
    clear_ped_tasks(gt, ctx, Some(handle));
}

/// Enables or disables local Euphoria ragdoll on `ped` (`PED::SET_PED_CAN_RAGDOLL`, `0x04BE1B40`).
pub fn set_ped_can_ragdoll(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64, can_ragdoll: bool) -> bool {
    let fn_rva = resolve_rva(
        ctx.rvas,
        "ped_set_can_ragdoll_direct",
        rvas::RVA_PED_SET_CAN_RAGDOLL_DIRECT,
    );
    if ctx.base == 0 || fn_rva == 0 || (ped as usize) < USER_MIN_ADDR {
        return false;
    }
    // SAFETY: verified `(CPed*, u8)` native on game thread.
    let f: extern "system" fn(u64, u8) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(ped, u8::from(can_ragdoll));
    true
}

/// Enables or disables collision on `ent` (`CEntity::SetCollision(ent, toggle, keep_physics=1, record=1)`).
pub fn set_entity_collision(_gt: &GameThread, ctx: &PedContext<'_>, ent: u64, enabled: bool) -> bool {
    let fn_rva = ctx.rvas.fn_set_entity_collision;
    if ctx.base == 0 || fn_rva == 0 || (ent as usize) < USER_MIN_ADDR {
        return false;
    }
    // SAFETY: verified 4-arg `CEntity::SetCollision(entity, toggle, keep_physics=1, record=1)`.
    let f: extern "system" fn(u64, u8, u8, u8) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(ent, u8::from(enabled), 1, 1);
    true
}

/// Freezes `ent`'s physics integration (suppresses gravity while kinematically driving a pose copy).
pub fn phys_freeze_entity(_gt: &GameThread, ctx: &PedContext<'_>, ent: u64) -> bool {
    let fn_rva = ctx.rvas.fn_phys_freeze;
    if ctx.base == 0 || fn_rva == 0 || (ent as usize) < USER_MIN_ADDR {
        return false;
    }
    // SAFETY: verified `(CEntity*)` physics freeze on game thread.
    let f: extern "system" fn(u64) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(ent);
    true
}

/// Unfreezes `ent`'s physics integration.
pub fn phys_unfreeze_entity(_gt: &GameThread, ctx: &PedContext<'_>, ent: u64) -> bool {
    let fn_rva = ctx.rvas.fn_phys_unfreeze;
    if ctx.base == 0 || fn_rva == 0 || (ent as usize) < USER_MIN_ADDR {
        return false;
    }
    // SAFETY: verified `(CEntity*)` physics unfreeze on game thread.
    let f: extern "system" fn(u64) =
        unsafe { core::mem::transmute((ctx.base + fn_rva) as usize) };
    f(ent);
    true
}

/// Kinematically places a pose-driven ped copy at `(pos, heading_deg)` without `CPortalTracker`
/// warp overflow (`ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` `0x01B74350`, `bWarp = 0`
/// for `dist <= 20 m`, falling back to `teleport_entity` only on large teleports `> 20 m`).
pub fn place_ped_kinematic_root(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    handle: Option<ScriptHandle>,
    current_pos: Option<[f32; 3]>,
    target_pos: [f32; 3],
    heading_deg: f32,
) -> bool {
    if (ped as usize) < USER_MIN_ADDR
        || !target_pos.iter().all(|v| v.is_finite() && v.abs() < 32_768.0)
        || !heading_deg.is_finite()
    {
        return false;
    }
    let far = current_pos.is_some_and(|cur| dist_3d(cur, target_pos) > NO_OFFSET_SNAP_MAX_M);
    let moved = if !far && let Some(h) = handle.filter(|h| h.is_valid()) {
        set_entity_coords_heading_no_offset(gt, ctx, h, target_pos, heading_deg)
    } else {
        let (sn, cs) = heading_deg.to_radians().sin_cos();
        teleport_entity(
            gt,
            ctx.ped_slab,
            ctx.base,
            ctx.rvas,
            ped,
            target_pos,
            Some(([cs, sn, 0.0], [-sn, cs, 0.0])),
            false,
        )
    };
    if let Some(h) = handle.filter(|h| h.is_valid()) {
        let _ = set_velocity_with_handle(gt, ctx.base, ctx.rvas, h, [0.0, 0.0, 0.0]);
    }
    moved
}

// ---------------------------------------------------------------------------
// Comprehensive unit tests for all pure logic
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    // -----------------------------------------------------------------------
    // 1. State mapping to/from proto PlayerState (1:1 parity & round-trip)
    // -----------------------------------------------------------------------

    #[test]
    fn wire_player_state_mapping_and_discriminants_match_proto() {
        // Verify exact discriminant values match `gottwoapples_mp_proto::player::PlayerDiscreteState`.
        let expected_states: &[(u16, PedDiscreteState)] = &[
            (0, PedDiscreteState::Idle),
            (1, PedDiscreteState::Walk),
            (2, PedDiscreteState::Run),
            (3, PedDiscreteState::Sprint),
            (4, PedDiscreteState::Crouch),
            (5, PedDiscreteState::Cover),
            (6, PedDiscreteState::Melee),
            (7, PedDiscreteState::Reload),
            (8, PedDiscreteState::Climbing),
            (9, PedDiscreteState::Vaulting),
            (10, PedDiscreteState::Jumping),
            (11, PedDiscreteState::Falling),
            (12, PedDiscreteState::Swimming),
            (13, PedDiscreteState::EnteringVehicle),
            (14, PedDiscreteState::ExitingVehicle),
            (15, PedDiscreteState::InVehicle),
            (16, PedDiscreteState::Emote),
            (17, PedDiscreteState::Ragdoll),
            (18, PedDiscreteState::Dead),
            (19, PedDiscreteState::Aiming),
            (20, PedDiscreteState::Parachuting),
        ];
        for &(disc, st) in expected_states {
            assert_eq!(st.as_u16(), disc);
            assert_eq!(PedDiscreteState::from_u16(disc), Some(st));
        }
        assert_eq!(PedDiscreteState::from_u16(21), None);

        // Verify exact bit positions match `gottwoapples_mp_proto::player::pflag`.
        assert_eq!(ped_flag::ON_FOOT, 1 << 0);
        assert_eq!(ped_flag::IN_VEHICLE, 1 << 1);
        assert_eq!(ped_flag::AIMING, 1 << 2);
        assert_eq!(ped_flag::SPRINTING, 1 << 3);
        assert_eq!(ped_flag::SWIMMING, 1 << 4);
        assert_eq!(ped_flag::RAGDOLL, 1 << 5);
        assert_eq!(ped_flag::DEAD, 1 << 6);
        assert_eq!(ped_flag::CROUCHING, 1 << 7);
        assert_eq!(ped_flag::SHOOTING, 1 << 8);
        assert_eq!(ped_flag::IN_AIR, 1 << 9);
        assert_eq!(ped_flag::UNDER_WATER, 1 << 10);

        // LocalPedState -> WirePlayerState -> RemotePedTarget -> WirePlayerState round-trip.
        let discrete = DiscreteFlags::EMPTY
            .with(DiscreteFlags::AIMING)
            .with(DiscreteFlags::SHOOTING);
        let stance = PedStance::Crouch;
        let local = LocalPedState {
            entity: 0x2000_1000,
            entity_id: 42,
            pos: [120.5, -340.25, 18.0],
            heading_deg: 405.0, // wraps to 45.0
            vel: [1.2, -0.8, 0.0],
            move_blend_ratio: 1.4,
            gait: PedGait::from_mbr(1.4),
            on_foot: true,
            vehicle_ptr: 0,
            seat: 2, // ignored when on_foot
            health: 150.0,
            max_health: 200.0,
            armour: 50.0,
            stance,
            flags: build_wire_flags(true, discrete, stance),
            discrete_flags: discrete,
            native_jumping: false,
            inferred_jumping: false,
            state_id: derive_discrete_state(discrete, true, 1.4, stance),
            model_hash: 0x6b13_b6b4_3f95_9856,
            weapon_hash: 0x1234_5678,
            aim_target: Some([150.0, -310.0, 19.5]),
            emote: None,
        };
        assert_eq!(local.gait, PedGait::Brisk);
        assert_eq!(local.state_id, PedDiscreteState::Aiming);
        assert_eq!(local.health_fraction(), Some(0.75));

        let wire = local.to_wire_state(999);
        assert!(wire.is_valid());
        assert!((wire.heading_deg - 45.0).abs() < 1e-4);
        assert_eq!(wire.vehicle_net_id, 0);
        assert_eq!(wire.seat, 0);
        assert!(wire.has_flag(ped_flag::ON_FOOT));
        assert!(wire.has_flag(ped_flag::AIMING));
        assert!(wire.has_flag(ped_flag::SHOOTING));
        assert!(wire.has_flag(ped_flag::CROUCHING));

        let remote = RemotePedTarget::from_wire_state(&wire, 12_345.0);
        assert_eq!(remote.to_wire_state(), wire);
        assert_eq!(remote.stance, PedStance::Crouch);
        assert!(remote.discrete_flags.contains(DiscreteFlags::AIMING));
        assert!(remote.discrete_flags.contains(DiscreteFlags::SHOOTING));
        assert!(remote.on_foot());

        // In-vehicle mapping preserves vehicle_net_id and seat.
        let mut seated = local;
        seated.on_foot = false;
        seated.vehicle_ptr = 0x3000_2000;
        seated.seat = 1;
        seated.flags = build_wire_flags(false, DiscreteFlags::EMPTY, PedStance::Standing);
        seated.state_id = derive_discrete_state(DiscreteFlags::EMPTY, false, 0.0, PedStance::Standing);
        let seated_wire = seated.to_wire_state(77);
        assert_eq!(seated_wire.vehicle_net_id, 77);
        assert_eq!(seated_wire.seat, 1);
        assert!(seated_wire.in_vehicle());
        assert_eq!(seated_wire.state_id, PedDiscreteState::InVehicle);
        let seated_remote = RemotePedTarget::from_wire_state(&seated_wire, 200.0);
        assert!(!seated_remote.on_foot());
        assert_eq!(seated_remote.seat, 1);
    }

    #[test]
    fn seat_normalization_and_gait_bands() {
        // Aircraft / vehicle with driver_seat == 2 still maps driver to wire seat 0.
        assert_eq!(normalize_seat_index(2, 2), 0);
        assert_eq!(normalize_seat_index(0, 2), 2);
        assert_eq!(normalize_seat_index(1, 2), 1);
        assert_eq!(normalize_seat_index(0, 0), 0);

        // Verified 1.0.2.1 4-gait MBR thresholds.
        assert_eq!(PedGait::from_mbr(0.0), PedGait::Idle);
        assert_eq!(PedGait::from_mbr(0.10), PedGait::Idle);
        assert_eq!(PedGait::from_mbr(0.5), PedGait::Walk);
        assert_eq!(PedGait::from_mbr(1.0), PedGait::Walk);
        assert_eq!(PedGait::from_mbr(1.25), PedGait::Brisk);
        assert_eq!(PedGait::from_mbr(1.8), PedGait::Run);
        assert_eq!(PedGait::from_mbr(2.5), PedGait::Sprint);
        assert_eq!(PedGait::from_mbr(f32::NAN), PedGait::Idle);

        // Unarmed weapon hash normalization.
        assert_eq!(normalize_weapon_hash(0, 0), 0);
        assert_eq!(normalize_weapon_hash(rvas::HASH_WEAPON_UNARMED_HUMAN, 0), 0);
        assert_eq!(normalize_weapon_hash(0xDEAD_BEEF, 0), 0xDEAD_BEEF);
    }

    // -----------------------------------------------------------------------
    // 2. Correction thresholds at various speeds (`max(3.0 m, speed * 0.3 s)`)
    // -----------------------------------------------------------------------

    #[test]
    fn correction_threshold_scales_with_speed() {
        // Below 15 m/s: floor is 4.5 m.
        assert!((correction_threshold_m(0.0) - 4.5).abs() < 1e-5);
        assert!((correction_threshold_m(1.5) - 4.5).abs() < 1e-5); // walk
        assert!((correction_threshold_m(4.0) - 4.5).abs() < 1e-5); // run
        assert!((correction_threshold_m(7.0) - 4.5).abs() < 1e-5); // sprint
        assert!((correction_threshold_m(15.0) - 4.5).abs() < 1e-5); // inflection point

        // Above 15 m/s: scales linearly at `speed * 0.3 s`.
        assert!((correction_threshold_m(20.0) - 6.0).abs() < 1e-5);
        assert!((correction_threshold_m(30.0) - 9.0).abs() < 1e-5);

        // Defensive handling of negative / NaN speeds.
        assert!((correction_threshold_m(-5.0) - 4.5).abs() < 1e-5);
        assert!((correction_threshold_m(f32::NAN) - 4.5).abs() < 1e-5);

        // Verify Walker::plan enforces speed-scaled threshold (teleports ONLY beyond it).
        let settings = LocoSettings::DEFAULT;
        let mut budget = PedOrderBudget::default();

        // At walking speed (1.5 m/s -> threshold 4.5 m): 2.8 m does NOT snap, 4.7 m DOES snap.
        let mut w_walk = Walker::default();
        let near = w_walk.plan(
            &settings,
            &LocoInput {
                frame: 1,
                pos: [2.8, 0.0, 0.0],
                vel: [1.5, 0.0, 0.0],
                here: [0.0, 0.0, 0.0],
                ..LocoInput::default()
            },
            &mut budget,
            PedOrderTier::Friend,
        );
        assert_eq!(near.snap, None);
        assert!((near.snap_threshold_m - 4.5).abs() < 1e-5);

        let far = w_walk.plan(
            &settings,
            &LocoInput {
                frame: 2,
                pos: [4.7, 0.0, 0.0],
                vel: [1.5, 0.0, 0.0],
                here: [0.0, 0.0, 0.0],
                ..LocoInput::default()
            },
            &mut budget,
            PedOrderTier::Friend,
        );
        assert_eq!(far.snap, Some(SnapReason::Far));
        assert!(far.go.is_some(), "post-snap immediate moving order prevents snap-freeze");

        // At 20 m/s (falling/launched -> threshold 6.0 m): 5.0 m does NOT snap, 6.5 m DOES snap.
        let mut w_fast = Walker::default();
        let fast_ok = w_fast.plan(
            &settings,
            &LocoInput {
                frame: 3,
                pos: [5.0, 0.0, 0.0],
                vel: [20.0, 0.0, 0.0],
                here: [0.0, 0.0, 0.0],
                ..LocoInput::default()
            },
            &mut budget,
            PedOrderTier::Friend,
        );
        assert_eq!(fast_ok.snap, None);
        assert!((fast_ok.snap_threshold_m - 6.0).abs() < 1e-5);

        let fast_snap = w_fast.plan(
            &settings,
            &LocoInput {
                frame: 4,
                pos: [6.5, 0.0, 0.0],
                vel: [20.0, 0.0, 0.0],
                here: [0.0, 0.0, 0.0],
                ..LocoInput::default()
            },
            &mut budget,
            PedOrderTier::Friend,
        );
        assert_eq!(fast_snap.snap, Some(SnapReason::Far));
    }

    #[test]
    fn soft_converge_hermite_slerp_and_blend() {
        let s = LocoSettings::DEFAULT;
        // Within 5 cm deadband -> no nudge.
        assert!(soft_converge(&s, [0.0, 0.0, 0.0], [0.03, 0.0, 0.0], DEFAULT_DT_S).is_none());
        // Z error < 0.25 m ignored (left to ground IK).
        let c = soft_converge(&s, [0.0, 0.0, 0.0], [1.0, 0.0, 0.15], DEFAULT_DT_S).unwrap();
        assert_eq!(c.pos[2], 0.0);
        assert!(c.step_m <= s.converge_base_m + 1e-5);
        // Huge error still strictly capped at converge_base_m <= CONVERGE_MAX_STEP_M.
        let c_big = soft_converge(&s, [0.0, 0.0, 0.0], [50.0, 0.0, 5.0], DEFAULT_DT_S).unwrap();
        assert!(c_big.step_m <= CONVERGE_MAX_STEP_M + 1e-5);

        // Hermite midpoint along straight constant-velocity segment.
        let (hp, hv) = hermite(
            [0.0, 0.0, 0.0],
            [4.0, 0.0, 0.0],
            [4.0, 0.0, 0.0],
            [4.0, 0.0, 0.0],
            1.0,
            0.5,
        );
        assert!((hp[0] - 2.0).abs() < 1e-4);
        assert!((hv[0] - 4.0).abs() < 1e-4);

        // Shortest-arc SLERP across opposite quaternion signs.
        let q1 = [0.0, 0.0, 0.0, 1.0];
        let q2 = [0.0, 0.0, 0.0, -1.0];
        let mid = slerp(q1, q2, 0.5);
        assert!((mid[3].abs() - 1.0).abs() < 1e-4);

        // `pick_blend` rejects the spurious `2.001` null-loco fallback at slow walk speed.
        let (mbr_fb, from_game) = pick_blend(&s, 1.0, Some(2.001), None);
        assert!(!from_game);
        assert!((mbr_fb - (1.0 / s.walk_mps)).abs() < 1e-4);

        // `pick_blend` honors sender-provided remote MBR.
        let (mbr_remote, _) = pick_blend(&s, 1.5, Some(1.0), Some(1.6));
        assert!((mbr_remote - 1.6).abs() < 1e-4);
    }

    // -----------------------------------------------------------------------
    // 3. Discrete-state transition detection (edges & timestamped one-shots)
    // -----------------------------------------------------------------------

    #[test]
    fn discrete_transitions_detect_edges_and_timestamped_one_shots() {
        let base = RemotePedTarget {
            pos: [10.0, 20.0, 5.0],
            heading_deg: 90.0,
            flags: ped_flag::ON_FOOT,
            timestamp_ms: 1000.0,
            ..RemotePedTarget::default()
        };

        // 1. Timestamped one-shot jump fires ONCE at takeoff pos/heading and NOT on repeat frame.
        let jump1 = RemotePedTarget {
            pos: [11.0, 20.0, 5.8],
            heading_deg: 92.0,
            discrete_flags: DiscreteFlags::EMPTY.with(DiscreteFlags::JUMPING),
            state_id: PedDiscreteState::Jumping,
            takeoff: Some(TakeoffEvent {
                kind: TakeoffKind::Jump,
                pos: [10.0, 20.0, 5.0],
                heading_deg: 90.0,
                timestamp_ms: 1016.0,
            }),
            timestamp_ms: 1016.0,
            ..base
        };
        let evs = detect_discrete_transitions(&base, &jump1);
        assert_eq!(
            evs,
            vec![DiscreteEvent::Jump {
                pos: [10.0, 20.0, 5.0],
                heading_deg: 90.0,
                timestamp_ms: 1016.0,
            }]
        );
        // Same takeoff timestamp on next frame -> must NOT re-trigger jump!
        let jump1_cont = RemotePedTarget {
            pos: [12.0, 20.0, 5.4],
            timestamp_ms: 1032.0,
            ..jump1
        };
        assert!(detect_discrete_transitions(&jump1, &jump1_cont).is_empty());

        // 2. Timestamped vault event emits ClimbKind::Vault at exact ledge pose.
        let vault = RemotePedTarget {
            discrete_flags: DiscreteFlags::EMPTY.with(DiscreteFlags::VAULTING),
            state_id: PedDiscreteState::Vaulting,
            takeoff: Some(TakeoffEvent {
                kind: TakeoffKind::Vault,
                pos: [15.0, 22.0, 5.0],
                heading_deg: 180.0,
                timestamp_ms: 2000.0,
            }),
            timestamp_ms: 2000.0,
            ..base
        };
        let evs_v = detect_discrete_transitions(&base, &vault);
        assert_eq!(
            evs_v,
            vec![DiscreteEvent::Climb {
                kind: ClimbKind::Vault,
                pos: [15.0, 22.0, 5.0],
                heading_deg: 180.0,
                timestamp_ms: 2000.0,
            }]
        );

        // 3. Reload, Melee, Cover enter/exit, Stance, Emote start/stop edges.
        let action_frame = RemotePedTarget {
            discrete_flags: DiscreteFlags::EMPTY
                .with(DiscreteFlags::RELOADING)
                .with(DiscreteFlags::MELEE)
                .with(DiscreteFlags::IN_COVER)
                .with(DiscreteFlags::COVER_FACING_LEFT),
            stance: PedStance::Crouch,
            emote: Some(EmoteState {
                clip_dict_hash: 0xAA,
                clip_hash: 0xBB,
                looped: true,
                upper_body: true,
                hold_last: false,
                seq: 1,
            }),
            timestamp_ms: 3000.0,
            ..base
        };
        let evs_act = detect_discrete_transitions(&base, &action_frame);
        assert!(evs_act.contains(&DiscreteEvent::ReloadStart));
        assert!(evs_act.contains(&DiscreteEvent::MeleeStart));
        assert!(evs_act.contains(&DiscreteEvent::CoverEnter {
            facing_left: true,
            pos: base.pos,
            heading_deg: base.heading_deg,
        }));
        assert!(evs_act.contains(&DiscreteEvent::StanceChanged(PedStance::Crouch)));
        assert!(evs_act.contains(&DiscreteEvent::EmoteStart(action_frame.emote.unwrap())));

        let evs_back = detect_discrete_transitions(&action_frame, &base);
        assert!(evs_back.contains(&DiscreteEvent::CoverExit));
        assert!(evs_back.contains(&DiscreteEvent::StanceChanged(PedStance::Standing)));
        assert!(evs_back.contains(&DiscreteEvent::EmoteStop));

        // 4. Vehicle enter -> seat change -> exit.
        let in_veh_driver = RemotePedTarget {
            flags: ped_flag::IN_VEHICLE,
            state_id: PedDiscreteState::InVehicle,
            vehicle_ptr: 0x4000_0000,
            seat: 0,
            timestamp_ms: 4000.0,
            ..base
        };
        assert_eq!(
            detect_discrete_transitions(&base, &in_veh_driver),
            vec![DiscreteEvent::VehicleEnter {
                vehicle_ptr: 0x4000_0000,
                seat: 0,
                animated: false,
            }]
        );
        let in_veh_pass = RemotePedTarget {
            seat: 1,
            timestamp_ms: 4100.0,
            ..in_veh_driver
        };
        assert_eq!(
            detect_discrete_transitions(&in_veh_driver, &in_veh_pass),
            vec![DiscreteEvent::VehicleSeatChange {
                vehicle_ptr: 0x4000_0000,
                seat: 1,
            }]
        );
        assert_eq!(
            detect_discrete_transitions(&in_veh_pass, &base),
            vec![DiscreteEvent::VehicleExit { animated: false }]
        );

        // 5. Ragdoll start + retrigger policy + Death/Revive.
        let rag = RemotePedTarget {
            flags: ped_flag::ON_FOOT | ped_flag::RAGDOLL,
            discrete_flags: DiscreteFlags::EMPTY.with(DiscreteFlags::RAGDOLL),
            state_id: PedDiscreteState::Ragdoll,
            timestamp_ms: 5000.0,
            ..base
        };
        assert_eq!(
            detect_discrete_transitions(&base, &rag),
            vec![DiscreteEvent::RagdollStart {
                timestamp_ms: 5000.0
            }]
        );
        assert!(!should_retrigger_ragdoll(true, Some(true), Some(2000.0)));
        assert!(!should_retrigger_ragdoll(true, Some(false), Some(500.0)));
        assert!(should_retrigger_ragdoll(true, Some(false), Some(1500.0)));

        let dead = RemotePedTarget {
            flags: ped_flag::ON_FOOT | ped_flag::DEAD,
            discrete_flags: DiscreteFlags::EMPTY.with(DiscreteFlags::DEAD),
            state_id: PedDiscreteState::Dead,
            timestamp_ms: 6000.0,
            ..base
        };
        assert_eq!(
            detect_discrete_transitions(&base, &dead),
            vec![DiscreteEvent::Died]
        );
        assert_eq!(
            detect_discrete_transitions(&dead, &base),
            vec![DiscreteEvent::Revived]
        );

        // 6. Experimental natives default OFF.
        assert!(!EXPERIMENTAL_NATIVES_ENABLED);
        assert!(!DiscreteApplyOptions::default().enable_unverified_natives);
    }

    #[test]
    fn air_tracker_aim_sm_and_shot_batch() {
        // AirTracker: trigger jump at takeoff -> engage -> land cleanly.
        let mut air = AirTracker::default();
        let p0 = air.step(&AirInput {
            frame: 1,
            now_ms: 100.0,
            enabled: true,
            on_foot: true,
            blocked: false,
            jump_edge: Some(([1.0, 2.0, 3.0], 45.0)),
            climb_edge: None,
            remote_discrete: DiscreteFlags::EMPTY.with(DiscreteFlags::JUMPING),
            here: [1.2, 2.0, 3.0],
            copy_jumping: false,
            copy_climbing_or_vaulting: false,
            copy_falling: false,
            copy_in_air: false,
            has_task_jump: true,
            has_task_climb: true,
        });
        assert_eq!(
            p0.action,
            AirAction::TriggerJump {
                align_pos: [1.0, 2.0, 3.0],
                align_heading_deg: 45.0,
            }
        );

        // Shot planning clamps burst and drops stale packets.
        assert_eq!(
            plan_peer_shots(10, 12, 0.05, true),
            ShotBatch {
                spawn: 2,
                dropped: 0
            }
        );
        assert_eq!(
            plan_peer_shots(10, 16, 0.05, true),
            ShotBatch {
                spawn: 4,
                dropped: 2
            }
        );
        assert_eq!(
            plan_peer_shots(10, 12, 2.5, true),
            ShotBatch {
                spawn: 0,
                dropped: 2
            }
        );

        // Aim state machine issues, holds, then clears cleanly on release.
        let mut aim = AimStateMachine::default();
        let a1 = aim.step(&AimInput {
            frame: 1,
            now_ms: 100.0,
            enabled: true,
            on_foot: true,
            armed: true,
            blocked: false,
            remote_aiming: true,
            just_fired: false,
            here: [0.0; 3],
            target_pos: [0.0; 3],
            vel: [0.0; 3],
            aim_at: [0.0, 20.0, 1.0],
            task_ended: false,
        });
        assert!(matches!(a1.action, AimAction::Issue { .. }));
        assert!(aim.is_active());
    }

    // -----------------------------------------------------------------------
    // 4. Model-request bookkeeping (zero leaks!)
    // -----------------------------------------------------------------------

    struct MockStreaming {
        hash_to_mid: HashMap<u64, u32>,
        loaded: HashSet<u32>,
        next_token: u32,
        live_tokens: HashSet<u32>,
        release_calls: u64,
    }

    impl MockStreaming {
        fn new() -> Self {
            Self {
                hash_to_mid: HashMap::new(),
                loaded: HashSet::new(),
                next_token: 1,
                live_tokens: HashSet::new(),
                release_calls: 0,
            }
        }
    }

    impl ModelStreamingOps for MockStreaming {
        fn resolve_model_id(&mut self, hash64: u64) -> u32 {
            self.hash_to_mid
                .get(&hash64)
                .copied()
                .unwrap_or(INVALID_MODEL_ID)
        }

        fn is_loaded(&mut self, fw_model_id: u32) -> bool {
            self.loaded.contains(&fw_model_id)
        }

        fn request_model(&mut self, _fw_model_id: u32) -> u32 {
            let tok = self.next_token;
            self.next_token += 1;
            self.live_tokens.insert(tok);
            tok
        }

        fn release_request(&mut self, token: &mut u32) {
            if *token != 0 {
                assert!(
                    self.live_tokens.remove(token),
                    "double release of token {}",
                    *token
                );
                self.release_calls += 1;
                *token = 0;
            }
        }
    }

    #[test]
    fn model_request_book_never_leaks_tokens() {
        let mut ops = MockStreaming::new();
        for i in 1..=100u64 {
            ops.hash_to_mid.insert(0x1000 + i, i as u32);
        }
        let mut book = ModelRequestBook::new(4, 5_000.0);

        // 1. Unknown model -> InvalidModel, 0 tokens allocated.
        assert_eq!(
            book.poll_or_request(0xDEAD_BEEF, 0.0, &mut ops),
            ModelPoll::InvalidModel
        );
        assert_eq!(ops.live_tokens.len(), 0);

        // 2. Request model 1 -> Loading (newly_requested = true); repeat poll deduplicates.
        assert_eq!(
            book.poll_or_request(0x1001, 100.0, &mut ops),
            ModelPoll::Loading {
                model_id: 1,
                newly_requested: true
            }
        );
        assert_eq!(
            book.poll_or_request(0x1001, 200.0, &mut ops),
            ModelPoll::Loading {
                model_id: 1,
                newly_requested: false
            }
        );
        assert_eq!(ops.live_tokens.len(), 1);

        // 3. Model 1 finishes loading -> Ready AND token immediately released!
        ops.loaded.insert(1);
        assert_eq!(
            book.poll_or_request(0x1001, 300.0, &mut ops),
            ModelPoll::Ready(1)
        );
        assert_eq!(ops.live_tokens.len(), 0);
        assert_eq!(book.active_count(), 0);

        // 4. Fill queue to capacity (4), verify 5th returns QueueFull without leaking.
        for i in 2..=5u64 {
            assert!(matches!(
                book.poll_or_request(0x1000 + i, 1000.0, &mut ops),
                ModelPoll::Loading {
                    newly_requested: true,
                    ..
                }
            ));
        }
        assert_eq!(ops.live_tokens.len(), 4);
        assert_eq!(
            book.poll_or_request(0x1006, 1100.0, &mut ops),
            ModelPoll::QueueFull
        );
        assert_eq!(ops.live_tokens.len(), 4);

        // 5. After 5 s timeout, all 4 stale tokens are reaped and released, allowing >32 models!
        assert!(matches!(
            book.poll_or_request(0x1006, 6_000.0, &mut ops),
            ModelPoll::Loading {
                model_id: 6,
                newly_requested: true
            }
        ));
        assert_eq!(ops.live_tokens.len(), 1);
        assert_eq!(book.stats().total_expired, 4);

        // 6. Teardown releases every remaining token (total_requested == total_released).
        let released = book.release_all(&mut ops);
        assert_eq!(released, 1);
        assert_eq!(ops.live_tokens.len(), 0);
        let st = book.stats();
        assert_eq!(st.active_requests, 0);
        assert_eq!(st.total_requested, st.total_released);

        // 7. Stress: stream 60 distinct models (> old 32 cap!) with zero leaks.
        let mut t = 10_000.0;
        for i in 10..70u64 {
            let h = 0x1000 + i;
            assert!(matches!(
                book.poll_or_request(h, t, &mut ops),
                ModelPoll::Loading { .. }
            ));
            ops.loaded.insert(i as u32);
            assert_eq!(book.poll_or_request(h, t + 16.0, &mut ops), ModelPoll::Ready(i as u32));
            t += 32.0;
        }
        assert_eq!(ops.live_tokens.len(), 0);
        assert_eq!(book.stats().total_requested, book.stats().total_released);
    }

    // -----------------------------------------------------------------------
    // 5. Budget separation (friends always served first, isolated from traffic)
    // -----------------------------------------------------------------------

    #[test]
    fn order_budget_isolates_friends_from_traffic_and_prioritizes_friends() {
        let mut budget = PedOrderBudget::new(8, 2);

        // Exhaust traffic budget completely on frame 10.
        assert!(budget.take_traffic(10));
        assert!(budget.take_traffic(10));
        assert!(!budget.take_traffic(10));
        assert_eq!(budget.traffic_remaining(), 0);
        assert_eq!(budget.traffic_deferred(), 1);

        // Friends STILL have their entire dedicated budget available!
        assert_eq!(budget.friend_remaining(), 8);
        for _ in 0..8 {
            assert!(budget.take_friend(10));
        }
        assert_eq!(budget.friend_remaining(), 0);
        assert!(!budget.take_friend(10));
        assert_eq!(budget.friend_deferred(), 1);

        // Advancing frame resets both pools independently.
        assert!(budget.take_friend(11));
        assert!(budget.take_traffic(11));
        assert_eq!(budget.friend_used(), 1);
        assert_eq!(budget.traffic_used(), 1);

        // Mixed slice prioritization places all friends before all traffic, preserving order.
        let tiers = [
            PedOrderTier::Traffic,
            PedOrderTier::Friend,
            PedOrderTier::Traffic,
            PedOrderTier::Friend,
            PedOrderTier::Traffic,
        ];
        let order = prioritize_ped_indices(&tiers, |&t| t);
        assert_eq!(order, vec![1, 3, 0, 2, 4]);
    }

    // -----------------------------------------------------------------------
    // 6. Pop-flags & delete-record safety checks
    // -----------------------------------------------------------------------

    #[test]
    fn pop_flags_and_delete_record_helpers() {
        // Shift pop 5 -> 6, preserving other bits and recording prev=5 in bits 22..25.
        let orig = 0x1000_0001 | (5u32 << 18);
        let perm = encode_entity_pop_flags(orig, 6);
        assert_eq!((perm >> 18) & 0xF, 6);
        assert_eq!((perm >> 22) & 0xF, 5);
        assert_eq!(perm & !0x03FC_0000, orig & !0x03FC_0000);
        // Writing same pop again is a no-op.
        assert_eq!(encode_entity_pop_flags(perm, 6), perm);

        // Delete record safety guard.
        assert!(is_ped_delete_record_safe(0x00, 0));
        assert!(!is_ped_delete_record_safe(0x02, 0)); // removing
        assert!(!is_ped_delete_record_safe(0x04, 0)); // torn down
        assert!(!is_ped_delete_record_safe(0x00, 1)); // already queued

        // Entity ID slot/kind/generation verification.
        let gen_val: u32 = 17;
        let slot_idx: u32 = 42;
        let slot_flags = 0x8000_0000 | (gen_val << 17);
        let valid_id = slot_idx | (rvas::ENTITY_KIND_PED << 17) | (gen_val << 22);
        assert!(ped_id_names_slot(valid_id, slot_idx, slot_flags));
        let wrong_gen = slot_idx | (rvas::ENTITY_KIND_PED << 17) | ((gen_val + 1) << 22);
        assert!(!ped_id_names_slot(wrong_gen, slot_idx, slot_flags));
        let wrong_kind = slot_idx | (2u32 << 17) | (gen_val << 22);
        assert!(!ped_id_names_slot(wrong_kind, slot_idx, slot_flags));
    }

    #[test]
    fn rva_resolution_honors_rvas_json_override_and_verified_defaults() {
        // Default table falls back to verified 1.0.2.1 constants.
        let empty = RvaTable::default();
        assert_eq!(
            resolve_rva(&empty, "ped_shooting_comp", rvas::RVA_PED_SHOOTING_COMP),
            rvas::RVA_PED_SHOOTING_COMP
        );
        assert_eq!(
            resolve_rva(&empty, "is_ped_reloading_h", rvas::RVA_IS_PED_RELOADING_H),
            rvas::RVA_IS_PED_RELOADING_H
        );
        assert_eq!(resolve_optional_rva(&empty, "ped_is_in_cover"), None);

        // Inline JSON overrides take precedence over constants.
        let custom = RvaTable::from_json_str(
            r#"{
                "functions": {
                    "ped_shooting_comp": "0x01112220",
                    "ped_is_in_cover": "0x02223330",
                    "task_put_ped_into_melee": "0x0"
                }
            }"#,
            "inline-test",
        );
        assert_eq!(
            resolve_rva(&custom, "ped_shooting_comp", rvas::RVA_PED_SHOOTING_COMP),
            0x0111_2220
        );
        assert_eq!(
            resolve_optional_rva(&custom, "ped_is_in_cover"),
            Some(0x0222_3330)
        );
        assert_eq!(resolve_optional_rva(&custom, "task_put_ped_into_melee"), None);
    }

    #[test]
    fn walker_standing_turn_escalation_and_task_restart() {
        let s = LocoSettings::DEFAULT;
        let mut budget = PedOrderBudget::default();
        let mut w = Walker::default();

        // Issue a moving order on frame 1.
        let p1 = w.plan(
            &s,
            &LocoInput {
                frame: 1,
                pos: [0.0, 1.0, 0.0],
                vel: [0.0, 2.0, 0.0],
                here: [0.0, 0.0, 0.0],
                ..LocoInput::default()
            },
            &mut budget,
            PedOrderTier::Friend,
        );
        assert!(p1.go.is_some());
        assert!(w.is_moving_order());

        // Single task_ended frame does not restart yet; 2nd consecutive frame confirms restart.
        let p2 = w.plan(
            &s,
            &LocoInput {
                frame: 10,
                pos: [0.0, 1.5, 0.0],
                vel: [0.0, 2.0, 0.0],
                here: [0.0, 1.0, 0.0],
                task_ended: true,
                ..LocoInput::default()
            },
            &mut budget,
            PedOrderTier::Friend,
        );
        assert!(!p2.task_restarted);
        let p3 = w.plan(
            &s,
            &LocoInput {
                frame: 11,
                pos: [0.0, 2.0, 0.0],
                vel: [0.0, 2.0, 0.0],
                here: [0.0, 1.0, 0.0],
                task_ended: true,
                ..LocoInput::default()
            },
            &mut budget,
            PedOrderTier::Friend,
        );
        assert!(p3.task_restarted);
        assert!(p3.go.is_some());

        // Standing 3-step turn escalation: Step 0 Desired -> Step 1 Achieve -> Step 2 Slew.
        let mut stand_w = Walker::default();
        let t0 = stand_w.plan(
            &s,
            &LocoInput {
                frame: 50,
                pos: [0.0, 0.0, 0.0],
                vel: [0.0, 0.0, 0.0],
                heading_deg: 90.0,
                here: [0.0, 0.0, 0.0],
                here_heading_deg: 0.0,
                ..LocoInput::default()
            },
            &mut budget,
            PedOrderTier::Friend,
        );
        assert_eq!(t0.turn, Some(TurnOrder::Desired(90.0)));

        let t1 = stand_w.plan(
            &s,
            &LocoInput {
                frame: 60, // +10 frames -> Step 1 Achieve
                pos: [0.0, 0.0, 0.0],
                vel: [0.0, 0.0, 0.0],
                heading_deg: 90.0,
                here: [0.0, 0.0, 0.0],
                here_heading_deg: 0.0,
                ..LocoInput::default()
            },
            &mut budget,
            PedOrderTier::Friend,
        );
        assert_eq!(t1.turn, Some(TurnOrder::Achieve(90.0)));

        let t2 = stand_w.plan(
            &s,
            &LocoInput {
                frame: 76, // +26 frames -> Step 2 Slew
                pos: [0.0, 0.0, 0.0],
                vel: [0.0, 0.0, 0.0],
                heading_deg: 90.0,
                here: [0.0, 0.0, 0.0],
                here_heading_deg: 0.0,
                ..LocoInput::default()
            },
            &mut budget,
            PedOrderTier::Friend,
        );
        assert!(matches!(t2.turn, Some(TurnOrder::Slew(deg)) if deg > 0.0 && deg < 90.0));
    }

    // -----------------------------------------------------------------------
    // 7. End-to-end jump / climb / vault / landing & sprint trailing tests
    // -----------------------------------------------------------------------

    #[test]
    fn recorded_jump_sequence_triggers_one_jump_task_xy_air_follow_and_zero_snaps() {
        let settings = LocoSettings::DEFAULT;
        let mut budget = PedOrderBudget::default();
        let mut walker = Walker::default();
        let mut air = AirTracker::default();

        let mut here = [0.0f32, 0.0, 10.0];
        let mut prev = RemotePedTarget {
            pos: [0.0, 0.0, 10.0],
            vel: [4.0, 0.0, 0.0],
            heading_deg: 270.0,
            move_blend_ratio: 2.0,
            flags: ped_flag::ON_FOOT,
            state_id: PedDiscreteState::Run,
            timestamp_ms: 1000.0,
            ..RemotePedTarget::default()
        };

        let mut jump_tasks = 0u32;
        let mut snaps = 0u32;
        let mut saw_xy_only_air_nudge = false;
        let mut landed_once = false;
        let mut resumed_walk_after_land = false;

        let takeoff_ev = TakeoffEvent {
            kind: TakeoffKind::Jump,
            pos: [0.40, 0.0, 10.0],
            heading_deg: 270.0,
            timestamp_ms: 1100.0,
        };

        // 40 frames at 60 Hz:
        //  1..=6  : run along +X at 4 m/s
        //  7..=24 : jump take-off at frame 7, airborne arc (parabolic Z), copy engages on frame 9
        // 25..=40 : land back on ground and resume running smoothly
        for frame in 1u64..=40 {
            let now_ms = 1000.0 + (frame as f64) * (1000.0 / 60.0);
            let t_s = (frame as f32) / 60.0;
            let remote_x = 4.0 * t_s;
            let (remote_z, vz, state_id, flags, discrete_flags, takeoff) = if frame < 7 {
                (
                    10.0,
                    0.0,
                    PedDiscreteState::Run,
                    ped_flag::ON_FOOT,
                    DiscreteFlags::EMPTY,
                    None,
                )
            } else if frame <= 16 {
                let air_t = ((frame - 7) as f32) / 60.0;
                (
                    10.0 + 4.5 * air_t - 4.9 * air_t * air_t,
                    4.5 - 9.8 * air_t,
                    PedDiscreteState::Jumping,
                    ped_flag::ON_FOOT | ped_flag::IN_AIR,
                    DiscreteFlags::EMPTY
                        .with(DiscreteFlags::JUMPING)
                        .with(DiscreteFlags::IN_AIR),
                    Some(takeoff_ev),
                )
            } else if frame <= 24 {
                let air_t = ((frame - 7) as f32) / 60.0;
                (
                    (10.0 + 4.5 * air_t - 4.9 * air_t * air_t).max(10.0),
                    -2.5,
                    PedDiscreteState::Falling,
                    ped_flag::ON_FOOT | ped_flag::IN_AIR,
                    DiscreteFlags::EMPTY
                        .with(DiscreteFlags::FALLING)
                        .with(DiscreteFlags::IN_AIR),
                    Some(takeoff_ev),
                )
            } else {
                (
                    10.0,
                    0.0,
                    PedDiscreteState::Run,
                    ped_flag::ON_FOOT,
                    DiscreteFlags::EMPTY,
                    None,
                )
            };

            let target = RemotePedTarget {
                pos: [remote_x, 0.0, remote_z],
                vel: [4.0, 0.0, vz],
                heading_deg: 270.0,
                move_blend_ratio: 2.0,
                flags,
                discrete_flags,
                state_id,
                // Simulate a stale snapped flag mid-air on frame 12: AirXyOnly must still NOT snap.
                snapped: frame == 12,
                takeoff,
                timestamp_ms: now_ms,
                ..RemotePedTarget::default()
            };

            let mut jump_edge = None;
            let mut climb_edge = None;
            for ev in detect_discrete_transitions(&prev, &target) {
                match ev {
                    DiscreteEvent::Jump {
                        pos, heading_deg, ..
                    } => jump_edge = Some((pos, heading_deg)),
                    DiscreteEvent::Climb {
                        kind,
                        pos,
                        heading_deg,
                        ..
                    } => climb_edge = Some((kind, pos, heading_deg)),
                    _ => {}
                }
            }

            // Copy ped engages TASK_JUMP 2 frames after trigger and lands on frame 25.
            let copy_air = (9..=24).contains(&frame);
            let air_plan = air.step(&AirInput {
                frame,
                now_ms,
                enabled: true,
                on_foot: true,
                blocked: false,
                jump_edge,
                climb_edge,
                remote_discrete: target.discrete_flags,
                here,
                copy_jumping: (9..=18).contains(&frame),
                copy_climbing_or_vaulting: false,
                copy_falling: (19..=24).contains(&frame),
                copy_in_air: copy_air,
                has_task_jump: true,
                has_task_climb: true,
            });

            match air_plan.action {
                AirAction::TriggerJump { align_pos, .. } => {
                    jump_tasks += 1;
                    assert!(
                        dist_3d(here, align_pos) <= AIR_TRIGGER_MAX_DIST_M,
                        "TriggerJump must only fire within trigger radius"
                    );
                    if dist_3d(here, align_pos) > 0.25 {
                        here = align_pos;
                    }
                    walker.forget();
                }
                AirAction::Landed => {
                    landed_once = true;
                    walker.reset_handback();
                }
                AirAction::TriggerClimb { .. } => panic!("unexpected climb during plain jump"),
                AirAction::None | AirAction::TrackXyOnly | AirAction::FallbackXyz => {}
            }

            let walk_hold = if matches!(air_plan.action, AirAction::FallbackXyz) {
                WalkHold::AirFallbackXyz
            } else if air_plan.active() {
                WalkHold::AirXyOnly
            } else {
                WalkHold::Normal
            };

            // Introduce >0.8 m XY lag on frame 15 to verify XY-only air convergence leaves Z untouched.
            if frame == 15 {
                here[0] = target.pos[0] - 1.2;
                here[2] = 10.6;
            }
            let z_before = here[2];

            let decision = plan_copy_movement(
                walk_hold,
                &settings,
                &LocoInput {
                    frame,
                    dt_s: DEFAULT_DT_S,
                    pos: target.pos,
                    vel: target.vel,
                    heading_deg: target.heading_deg,
                    remote_mbr: Some(target.move_blend_ratio),
                    here,
                    here_heading_deg: 270.0,
                    snapped: target.snapped,
                    task_ended: false,
                    actual_speed_mps: Some(4.0),
                    actual_mbr: Some(2.0),
                },
                &mut walker,
                &mut budget,
                PedOrderTier::Friend,
            );

            match decision {
                MovementDecision::Hold(step) => {
                    assert!(
                        (7..=24).contains(&frame),
                        "hold should only be active during jump/air frames (frame={frame})"
                    );
                    if let Some((next_p, _)) = step.light_pos {
                        if walk_hold == WalkHold::AirXyOnly {
                            assert!(
                                (next_p[2] - z_before).abs() < 1e-6,
                                "AirXyOnly must never alter Z (before={z_before}, after={})",
                                next_p[2]
                            );
                            saw_xy_only_air_nudge = true;
                        }
                        here = next_p;
                    }
                }
                MovementDecision::Walk(plan) => {
                    if plan.snap.is_some() {
                        snaps += 1;
                    }
                    if landed_once && plan.go.is_some() {
                        resumed_walk_after_land = true;
                    }
                    here[0] += 4.0 * DEFAULT_DT_S;
                    here[2] = 10.0;
                }
            }

            prev = target;
        }

        assert_eq!(jump_tasks, 1, "jump sequence must issue TASK_JUMP exactly once");
        assert_eq!(snaps, 0, "jump sequence must produce zero snaps");
        assert!(saw_xy_only_air_nudge, "airborne XY lag must converge XY without touching Z");
        assert!(landed_once, "jump must cleanly transition through AirAction::Landed");
        assert!(
            resumed_walk_after_land,
            "landing handback must resume locomotion immediately without waiting"
        );

        // Outside trigger radius (> AIR_TRIGGER_MAX_DIST_M): must NOT trigger TASK_JUMP or snap.
        let mut far_air = AirTracker::default();
        let far_plan = far_air.step(&AirInput {
            frame: 1,
            now_ms: 2000.0,
            enabled: true,
            on_foot: true,
            blocked: false,
            jump_edge: Some(([10.0, 0.0, 10.0], 270.0)),
            climb_edge: None,
            remote_discrete: DiscreteFlags::EMPTY
                .with(DiscreteFlags::JUMPING)
                .with(DiscreteFlags::IN_AIR),
            here: [5.0, 0.0, 10.0], // 5.0 m away > 2.5 m trigger radius
            copy_jumping: false,
            copy_climbing_or_vaulting: false,
            copy_falling: false,
            copy_in_air: false,
            has_task_jump: true,
            has_task_climb: true,
        });
        assert_eq!(far_plan.action, AirAction::FallbackXyz);
    }

    #[test]
    fn recorded_climb_and_vault_sequence_triggers_one_climb_task_and_zero_snaps() {
        for (kind, discrete_bit, state_id, takeoff_kind) in [
            (
                ClimbKind::Climb,
                DiscreteFlags::CLIMBING,
                PedDiscreteState::Climbing,
                TakeoffKind::Climb,
            ),
            (
                ClimbKind::Vault,
                DiscreteFlags::VAULTING,
                PedDiscreteState::Vaulting,
                TakeoffKind::Vault,
            ),
        ] {
            let settings = LocoSettings::DEFAULT;
            let mut budget = PedOrderBudget::default();
            let mut walker = Walker::default();
            let mut air = AirTracker::default();

            let mut here = [0.0f32, 0.0, 5.0];
            let mut prev = RemotePedTarget {
                pos: [0.0, 0.0, 5.0],
                vel: [3.0, 0.0, 0.0],
                heading_deg: 270.0,
                move_blend_ratio: 1.5,
                flags: ped_flag::ON_FOOT,
                state_id: PedDiscreteState::Run,
                timestamp_ms: 500.0,
                ..RemotePedTarget::default()
            };

            let ledge_pos = [0.5, 0.0, 5.0];
            let takeoff_ev = TakeoffEvent {
                kind: takeoff_kind,
                pos: ledge_pos,
                heading_deg: 270.0,
                timestamp_ms: 600.0,
            };

            let mut climb_tasks = 0u32;
            let mut jump_tasks = 0u32;
            let mut snaps = 0u32;
            let mut landed = false;

            for frame in 1u64..=36 {
                let now_ms = 500.0 + (frame as f64) * (1000.0 / 60.0);
                let (pos, vel, st, fl, df, to) = if frame < 6 {
                    let x = (frame as f32) * 0.08;
                    (
                        [x, 0.0, 5.0],
                        [3.0, 0.0, 0.0],
                        PedDiscreteState::Run,
                        ped_flag::ON_FOOT,
                        DiscreteFlags::EMPTY,
                        None,
                    )
                } else if frame <= 20 {
                    let frac = ((frame - 6) as f32) / 14.0;
                    (
                        [0.5 + frac * 1.0, 0.0, 5.0 + frac * 1.4],
                        [1.5, 0.0, 1.5],
                        state_id,
                        ped_flag::ON_FOOT | ped_flag::IN_AIR,
                        DiscreteFlags::EMPTY.with(discrete_bit).with(DiscreteFlags::IN_AIR),
                        Some(takeoff_ev),
                    )
                } else if frame == 21 {
                    // Simulate RAGE CTaskJump artifact where IS_PED_VAULTING/CLIMBING clears
                    // one frame before IS_PED_JUMPING clears: must NOT fire a bogus Jump!
                    (
                        [1.6, 0.0, 6.4],
                        [2.0, 0.0, 0.0],
                        PedDiscreteState::Jumping,
                        ped_flag::ON_FOOT,
                        DiscreteFlags::EMPTY.with(DiscreteFlags::JUMPING),
                        Some(takeoff_ev),
                    )
                } else {
                    let x = 1.6 + ((frame - 21) as f32) * 0.05;
                    (
                        [x, 0.0, 6.4],
                        [3.0, 0.0, 0.0],
                        PedDiscreteState::Run,
                        ped_flag::ON_FOOT,
                        DiscreteFlags::EMPTY,
                        None,
                    )
                };

                let target = RemotePedTarget {
                    pos,
                    vel,
                    heading_deg: 270.0,
                    move_blend_ratio: 1.5,
                    flags: fl,
                    discrete_flags: df,
                    state_id: st,
                    takeoff: to,
                    timestamp_ms: now_ms,
                    ..RemotePedTarget::default()
                };

                let mut jump_edge = None;
                let mut climb_edge = None;
                for ev in detect_discrete_transitions(&prev, &target) {
                    match ev {
                        DiscreteEvent::Jump {
                            pos, heading_deg, ..
                        } => jump_edge = Some((pos, heading_deg)),
                        DiscreteEvent::Climb {
                            kind,
                            pos,
                            heading_deg,
                            ..
                        } => climb_edge = Some((kind, pos, heading_deg)),
                        _ => {}
                    }
                }

                let air_plan = air.step(&AirInput {
                    frame,
                    now_ms,
                    enabled: true,
                    on_foot: true,
                    blocked: false,
                    jump_edge,
                    climb_edge,
                    remote_discrete: target.discrete_flags,
                    here,
                    copy_jumping: false,
                    copy_climbing_or_vaulting: (8..=20).contains(&frame),
                    copy_falling: false,
                    copy_in_air: (8..=20).contains(&frame),
                    has_task_jump: true,
                    has_task_climb: true,
                });

                match air_plan.action {
                    AirAction::TriggerClimb {
                        align_pos,
                        align_heading_deg,
                        kind: got_kind,
                    } => {
                        climb_tasks += 1;
                        assert_eq!(got_kind, kind);
                        assert_eq!(align_pos, ledge_pos);
                        assert!((align_heading_deg - 270.0).abs() < 1e-3);
                        here = align_pos;
                        walker.forget();
                    }
                    AirAction::TriggerJump { .. } => {
                        jump_tasks += 1;
                    }
                    AirAction::Landed => {
                        landed = true;
                        here = target.pos;
                        walker.reset_handback();
                    }
                    AirAction::None | AirAction::TrackXyOnly | AirAction::FallbackXyz => {}
                }

                let walk_hold = if matches!(air_plan.action, AirAction::FallbackXyz) {
                    WalkHold::AirFallbackXyz
                } else if air_plan.active() {
                    WalkHold::AirXyOnly
                } else {
                    WalkHold::Normal
                };

                match plan_copy_movement(
                    walk_hold,
                    &settings,
                    &LocoInput {
                        frame,
                        dt_s: DEFAULT_DT_S,
                        pos: target.pos,
                        vel: target.vel,
                        heading_deg: target.heading_deg,
                        remote_mbr: Some(target.move_blend_ratio),
                        here,
                        here_heading_deg: 270.0,
                        snapped: false,
                        task_ended: false,
                        actual_speed_mps: Some(3.0),
                        actual_mbr: Some(1.5),
                    },
                    &mut walker,
                    &mut budget,
                    PedOrderTier::Friend,
                ) {
                    MovementDecision::Hold(step) => {
                        if let Some((p, _)) = step.light_pos {
                            here = p;
                        }
                    }
                    MovementDecision::Walk(plan) => {
                        if plan.snap.is_some() {
                            snaps += 1;
                        }
                        here[0] += 3.0 * DEFAULT_DT_S;
                    }
                }

                prev = target;
            }

            assert_eq!(climb_tasks, 1, "{kind:?} must issue TASK_CLIMB exactly once");
            assert_eq!(jump_tasks, 0, "{kind:?} must never emit a spurious TASK_JUMP");
            assert_eq!(snaps, 0, "{kind:?} must produce zero snaps");
            assert!(landed, "{kind:?} must cleanly hand back on landing");
        }
    }

    #[test]
    fn sprint_at_7mps_with_3m_trailing_boosts_gait_and_move_rate_with_zero_snaps() {
        let s = LocoSettings::DEFAULT;
        let mut budget = PedOrderBudget::default();
        let mut walker = Walker::default();

        // Remote sprints at 7.0 m/s along +X; copy starts 3.0 m behind with a slightly
        // lower base sprint speed (6.2 m/s), boosted by move_rate + soft convergence.
        let mut remote_x = 3.0f32;
        let mut copy_x = 0.0f32;
        let mut snaps = 0u32;
        let mut boosted_frames = 0u32;

        // Even when remote reports MBR=2.2 (mid-sprint), catch-up speed must unlock full 3.0 MBR!
        let (catchup_mbr, _) = pick_blend(&s, target_speed_mps(&s, 7.0, 3.0), None, Some(2.2));
        assert!(
            (catchup_mbr - 3.0).abs() < 1e-4,
            "catch-up sprint must reach full MBR 3.0 (got {catchup_mbr})"
        );

        for frame in 1u64..=120 {
            let plan = walker.plan(
                &s,
                &LocoInput {
                    frame,
                    dt_s: DEFAULT_DT_S,
                    pos: [remote_x, 0.0, 10.0],
                    vel: [7.0, 0.0, 0.0],
                    heading_deg: 270.0,
                    remote_mbr: Some(2.4),
                    here: [copy_x, 0.0, 10.0],
                    here_heading_deg: 270.0,
                    snapped: false,
                    task_ended: false,
                    actual_speed_mps: Some(6.2),
                    actual_mbr: Some(3.0),
                },
                &mut budget,
                PedOrderTier::Friend,
            );
            assert_eq!(
                plan.snap, None,
                "sprinting at 7 m/s with <=3 m trailing must not snap (frame={frame}, err={:.2}m)",
                plan.err_m
            );
            if plan.snap.is_some() {
                snaps += 1;
            }
            let rate = plan.move_rate.unwrap_or(1.0);
            if rate > 1.0 {
                boosted_frames += 1;
            }
            // Simulate copy running at 6.2 m/s * move_rate plus soft convergence trim.
            if let Some(conv) = plan.converge {
                copy_x = conv.pos[0];
            }
            copy_x += 6.2 * rate * DEFAULT_DT_S;
            remote_x += 7.0 * DEFAULT_DT_S;
        }

        assert_eq!(snaps, 0);
        assert!(
            boosted_frames > 0,
            "trailing copy at 7 m/s must engage loco move-rate boost"
        );
        assert!(
            remote_x - copy_x < 1.5,
            "boosted copy should close the 3.0 m gap (remaining={:.2} m)",
            remote_x - copy_x
        );
    }

    #[test]
    fn standing_jump_fires_task_jump_once_and_walker_never_retasks_until_landing() {
        let settings = LocoSettings::DEFAULT;
        let mut budget = PedOrderBudget::default();
        let mut walker = Walker::default();
        let mut air = AirTracker::default();

        // Both native `Jumping` take-off and upward-air-only (`IN_AIR` + `vz > 1.2`, no `JUMPING`)
        // from speed 0 must trigger TASK_JUMP exactly once and keep Walker completely quiet until landing.
        for inferred_only in [false, true] {
            walker.reset_handback();
            air.reset();
            let here = [10.0f32, 20.0, 5.0];
            // Deliberately give a 35 deg heading mismatch so standing heading escalation would
            // want to issue Desired/Achieve/Slew if air hold ever let Walker run!
            let here_heading_deg = 0.0f32;
            let remote_heading_deg = 35.0f32;

            let mut prev = RemotePedTarget {
                pos: here,
                vel: [0.0, 0.0, 0.0],
                heading_deg: remote_heading_deg,
                move_blend_ratio: 0.0,
                flags: ped_flag::ON_FOOT,
                discrete_flags: DiscreteFlags::EMPTY,
                state_id: PedDiscreteState::Idle,
                timestamp_ms: 1000.0,
                ..RemotePedTarget::default()
            };

            let mut jump_tasks = 0u32;
            let mut airborne_walk_orders = 0u32;
            let mut airborne_turn_orders = 0u32;
            let mut airborne_snaps = 0u32;
            let mut landed = false;

            // 1..=10  : standing still at speed 0
            // 11..=26 : standing jump (speed_xy = 0, upward vz then falling)
            // 27..=36 : landed, standing still at speed 0
            for frame in 1u64..=36 {
                let now_ms = 1000.0 + (frame as f64) * (1000.0 / 60.0);
                let (remote_z, vz, state_id, flags, discrete_flags) = if frame < 11 {
                    (
                        5.0,
                        0.0,
                        PedDiscreteState::Idle,
                        ped_flag::ON_FOOT,
                        DiscreteFlags::EMPTY,
                    )
                } else if frame <= 19 {
                    let air_t = ((frame - 11) as f32) / 60.0;
                    let vz = 3.8 - 9.8 * air_t;
                    let z = 5.0 + 3.8 * air_t - 4.9 * air_t * air_t;
                    if inferred_only {
                        (
                            z,
                            vz,
                            PedDiscreteState::Idle,
                            ped_flag::ON_FOOT | ped_flag::IN_AIR,
                            DiscreteFlags::EMPTY.with(DiscreteFlags::IN_AIR),
                        )
                    } else {
                        (
                            z,
                            vz,
                            PedDiscreteState::Jumping,
                            ped_flag::ON_FOOT | ped_flag::IN_AIR,
                            DiscreteFlags::EMPTY
                                .with(DiscreteFlags::JUMPING)
                                .with(DiscreteFlags::IN_AIR),
                        )
                    }
                } else if frame <= 26 {
                    let air_t = ((frame - 11) as f32) / 60.0;
                    (
                        (5.0 + 3.8 * air_t - 4.9 * air_t * air_t).max(5.0),
                        -2.2,
                        PedDiscreteState::Falling,
                        ped_flag::ON_FOOT | ped_flag::IN_AIR,
                        DiscreteFlags::EMPTY
                            .with(DiscreteFlags::FALLING)
                            .with(DiscreteFlags::IN_AIR),
                    )
                } else {
                    (
                        5.0,
                        0.0,
                        PedDiscreteState::Idle,
                        ped_flag::ON_FOOT,
                        DiscreteFlags::EMPTY,
                    )
                };

                let target = RemotePedTarget {
                    pos: [here[0], here[1], remote_z],
                    vel: [0.0, 0.0, vz],
                    heading_deg: remote_heading_deg,
                    move_blend_ratio: 0.0,
                    flags,
                    discrete_flags,
                    state_id,
                    snapped: frame == 14,
                    timestamp_ms: now_ms,
                    ..RemotePedTarget::default()
                };

                let mut jump_edge = None;
                for ev in detect_discrete_transitions(&prev, &target) {
                    if let DiscreteEvent::Jump {
                        pos, heading_deg, ..
                    } = ev
                    {
                        jump_edge = Some((pos, heading_deg));
                    }
                }

                // Copy engages TASK_JUMP 2 frames after takeoff and stays airborne through frame 26.
                let copy_air = (13..=26).contains(&frame);
                let air_plan = air.step(&AirInput {
                    frame,
                    now_ms,
                    enabled: true,
                    on_foot: true,
                    blocked: false,
                    jump_edge,
                    climb_edge: None,
                    remote_discrete: target.discrete_flags,
                    here,
                    copy_jumping: (13..=20).contains(&frame),
                    copy_climbing_or_vaulting: false,
                    copy_falling: (21..=26).contains(&frame),
                    copy_in_air: copy_air,
                    has_task_jump: true,
                    has_task_climb: true,
                });

                match air_plan.action {
                    AirAction::TriggerJump { .. } => {
                        jump_tasks += 1;
                        assert_eq!(air_plan.jump_edge_status, Some(JumpEdgeStatus::Triggered));
                        walker.forget();
                    }
                    AirAction::Landed => {
                        landed = true;
                        walker.reset_handback();
                    }
                    AirAction::TriggerClimb { .. } => panic!("unexpected climb on standing jump"),
                    AirAction::None | AirAction::TrackXyOnly | AirAction::FallbackXyz => {}
                }

                let walk_hold = if matches!(air_plan.action, AirAction::FallbackXyz) {
                    WalkHold::AirFallbackXyz
                } else if air_plan.active() {
                    WalkHold::AirXyOnly
                } else {
                    WalkHold::Normal
                };

                let decision = plan_copy_movement(
                    walk_hold,
                    &settings,
                    &LocoInput {
                        frame,
                        dt_s: DEFAULT_DT_S,
                        pos: target.pos,
                        vel: target.vel,
                        heading_deg: target.heading_deg,
                        remote_mbr: Some(0.0),
                        here,
                        here_heading_deg,
                        snapped: target.snapped,
                        task_ended: false,
                        actual_speed_mps: Some(0.0),
                        actual_mbr: Some(0.0),
                    },
                    &mut walker,
                    &mut budget,
                    PedOrderTier::Friend,
                );

                if (11..=26).contains(&frame) {
                    match decision {
                        MovementDecision::Hold(step) => {
                            assert!(
                                step.light_pos.is_none(),
                                "standing jump with 0 XY error must not nudge position (frame={frame})"
                            );
                        }
                        MovementDecision::Walk(plan) => {
                            if plan.go.is_some() {
                                airborne_walk_orders += 1;
                            }
                            if plan.turn.is_some() {
                                airborne_turn_orders += 1;
                            }
                            if plan.snap.is_some() {
                                airborne_snaps += 1;
                            }
                        }
                    }
                }

                prev = target;
            }

            assert_eq!(
                jump_tasks, 1,
                "standing jump (inferred_only={inferred_only}) must fire TASK_JUMP exactly once"
            );
            assert_eq!(airborne_walk_orders, 0);
            assert_eq!(airborne_turn_orders, 0);
            assert_eq!(airborne_snaps, 0);
            assert!(landed, "standing jump must land cleanly");
        }

        // Verify diagnostic JumpEdgeStatus reasons for blocked / fallback cases.
        let mut diag_air = AirTracker::default();
        let base_in = AirInput {
            frame: 1,
            now_ms: 100.0,
            enabled: true,
            on_foot: true,
            blocked: false,
            jump_edge: Some(([0.0, 0.0, 5.0], 0.0)),
            climb_edge: None,
            remote_discrete: DiscreteFlags::EMPTY
                .with(DiscreteFlags::JUMPING)
                .with(DiscreteFlags::IN_AIR),
            here: [0.0, 0.0, 5.0],
            copy_jumping: false,
            copy_climbing_or_vaulting: false,
            copy_falling: false,
            copy_in_air: false,
            has_task_jump: true,
            has_task_climb: true,
        };
        assert_eq!(
            diag_air.step(&AirInput { copy_in_air: true, ..base_in }).jump_edge_status,
            Some(JumpEdgeStatus::Blocked("copy_in_air"))
        );
        assert_eq!(
            diag_air.step(&AirInput { blocked: true, ..base_in }).jump_edge_status,
            Some(JumpEdgeStatus::Blocked("ragdoll_or_busy"))
        );
        assert_eq!(
            diag_air.step(&AirInput { here: [5.0, 0.0, 5.0], ..base_in }).jump_edge_status,
            Some(JumpEdgeStatus::Fallback("too_far"))
        );
        // Second jump edge while already in Jump mode -> Blocked("in_jump_mode").
        assert_eq!(
            diag_air.step(&AirInput { frame: 2, now_ms: 116.0, ..base_in }).jump_edge_status,
            Some(JumpEdgeStatus::Blocked("in_jump_mode"))
        );
    }
}
