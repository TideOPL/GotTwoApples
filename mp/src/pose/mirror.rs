// SPDX-License-Identifier: GPL-3.0-or-later
//! Phase 1 local "mirror-bones" prototype (`[debug] mirror_ped = true`, zero networking).
//!
//! Spawns ONE test copy ped 1.5 m to the local player's right once the player's world transform
//! is valid, dresses it with the player's MetaPed looks (mode 1 additive), drives its root
//! kinematically (`ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET`, `bWarp = 0`), and writes
//! its pose through HookHub's shared `skin_mtx_*` Save -> Overwrite -> Upload -> Restore
//! sandwich:
//! - **Same model (`part0` match):** exact full-`part0` local rotations + matched MetaPed clothing
//!   local TRS copy `(local_q, local_p)` + rigid rest-relative attach for any unmatched clothing
//!   parts (`obj_attach_new * inv(obj_attach_rest) * obj_clothing_rest`).
//! - **Cross-model (`Delete` / `mirror_model`):** canonical 51-bone palette (`RestNormalized` by
//!   default, walking the destination's real parent chain with identity deltas for extra
//!   intermediate bones, height-scaled root/pelvis delta, and rigid clothing attach; legacy
//!   `DirectLocal` behind `[debug] pose_direct_local = true`).
//!
//! Supports switching the mirror ped's model via `[debug] mirror_model = <name|hash>` in
//! `mp.ini` AND cycling live via `[debug] mirror_model_key` (default `Delete` / `0x2E`).

use std::time::{Duration, Instant};

use gottwoapples_game::entity::{GameThread, read_matrix_veh};
use gottwoapples_game::mem::{PoolSlab, USER_MIN_ADDR};
use gottwoapples_game::ped::model_req::ModelRequestBook;
use gottwoapples_game::ped::pose::{
    BoneTransform, CORE_BONE_COUNT, ClothingBoneMap, LocalPoseFrame, PALETTE_LEN, RetargetMode,
    build_clothing_bone_map, capture_canonical_pose, capture_exact_local_pose_for_dst_into,
    entity_tilt_quat, part0_skeletons_match, reconstruct_canonical_rotations,
};
use gottwoapples_game::ped::skeleton::{
    PedSkeletonSet, SkeletonCache, SkeletonRefresh, build_skeleton_cache,
    read_all_object_transforms_fast, read_canonical_object_transforms, refresh_skeleton_cache,
    resolve_ped_skeleton_chain, resolve_ped_skeleton_set,
};
use gottwoapples_game::ped::{
    AiLockOptions, CopyHandle, CopySpawnOptions, EnqueueResult, InvincibilityMode,
    MetaPedItemQueue, MissingRvaLogOnce, OutfitApplyResult, PedContext, PedLooks, PedOrderTier,
    SpawnError, apply_ped_outfit, check_item_rvas, clear_ped_tasks_pub, correction_threshold_m,
    despawn_player_copy, dist_3d, phys_freeze_entity, place_ped_kinematic_root, plan_dress,
    read_ped_looks, read_ped_model_hash64, read_worn_items, release_all_model_requests,
    remove_ped_categories, set_entity_collision, set_ped_can_ragdoll, spawn_player_copy,
    step_metaped_item_queue,
};
use gottwoapples_game::rva::RvaTable;

use crate::logger::LogHandle;
use crate::pose::hooks::{PoseHookEngine, SkinMtxHitStats};
use crate::pose::probe::SkeletonProbe;
use crate::pose::{CopyPhysicsOverride, execute_copy_snap_warp};
use crate::profiler::MpProfiler;
use crate::sync::players::pose::{PoseModeController, PoseModeInput};
use crate::sync::players::track::is_local_teleport_jump;

/// Horizontal offset to the local player's right in metres.
pub const MIRROR_RIGHT_OFFSET_M: f32 = 1.5;

/// Distance in metres used by `[debug] mirror_teleport_key` (default `End`) to snap-teleport
/// the mirror copy through the same snap/warp reset path as networked copies.
pub const MIRROR_TELEPORT_OFFSET_M: f32 = 15.0;

/// Copy slot index dedicated to the Phase 1 local mirror ped inside [`PoseHookEngine`].
const MIRROR_COPY_SLOT: usize = 0;

/// Verified fallback protagonist hashes (`config/rvas.json:100-101`).
const FALLBACK_LUCIA_HASH: u64 = 0x6B13_B6B4_3F95_9856;
const FALLBACK_JASON_HASH: u64 = 0xFBF1_DAE4_1545_B75D;

/// Interval for periodic 5-second mirror diagnostics to `GotTwoApplesMP.log`.
const MIRROR_STATS_INTERVAL: Duration = Duration::from_secs(5);

/// How often the local player's MetaPed looks are polled for wardrobe changes.
const MIRROR_LOOKS_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Delay after applying a base outfit before diffing/applying overlay clothing items.
const MIRROR_OUTFIT_SETTLE_DELAY: Duration = Duration::from_millis(1500);

/// Brief delay after spawning a copy when `outfit_hash == 0` so `CMetaPedData` initializes.
const MIRROR_POST_SPAWN_DELAY: Duration = Duration::from_millis(300);

/// Delay after the item queue drains before running a single verification pass.
const MIRROR_ITEMS_SETTLE_DELAY: Duration = Duration::from_millis(1500);

/// Hard timeout while waiting for queued MetaPed items to stream.
const MIRROR_ITEMS_TIMEOUT: Duration = Duration::from_secs(20);

/// Returns `true` when the local player's world transform is valid for spawning the mirror ped.
///
/// Rejects non-finite/out-of-bounds coordinates, zero basis vectors, and the loading-screen
/// placeholder sitting at world origin `[0, 0, 1]` (which previously caused the first mirror
/// spawn to land at `[1.50, 0.00, 1.00]`).
pub fn is_valid_spawn_player_transform(
    pos: [f32; 3],
    heading_deg: f32,
    forward: [f32; 3],
) -> bool {
    if !pos.iter().all(|v| v.is_finite() && v.abs() < 32_768.0) || !heading_deg.is_finite() {
        return false;
    }
    if !forward.iter().all(|v| v.is_finite()) || forward[0].hypot(forward[1]) < 0.1 {
        return false;
    }
    // Loading placeholder ped sits at [0.0, 0.0, 1.0]; wait until placed in Leonida.
    pos[0].hypot(pos[1]) > 2.0 || pos[2].abs() > 2.0
}

/// Computes the mirror ped's target position `MIRROR_RIGHT_OFFSET_M` metres to the player's right
/// using the player's actual world position and heading.
#[inline]
pub fn compute_mirror_spawn_pos(local_pos: [f32; 3], local_heading_deg: f32) -> [f32; 3] {
    let (sn, cs) = local_heading_deg.to_radians().sin_cos();
    [
        local_pos[0] + cs * MIRROR_RIGHT_OFFSET_M,
        local_pos[1] + sn * MIRROR_RIGHT_OFFSET_M,
        local_pos[2],
    ]
}

/// Computes the debug teleport target position `MIRROR_TELEPORT_OFFSET_M` (15 m) ahead of the
/// local player along their facing direction so the teleported mirror copy stays in view.
#[inline]
pub fn compute_mirror_teleport_pos(local_pos: [f32; 3], local_heading_deg: f32) -> [f32; 3] {
    let (sn, cs) = local_heading_deg.to_radians().sin_cos();
    [
        local_pos[0] - sn * MIRROR_TELEPORT_OFFSET_M,
        local_pos[1] + cs * MIRROR_TELEPORT_OFFSET_M,
        local_pos[2],
    ]
}

/// Desired model policy for the Phase 1 mirror ped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MirrorModelSpec {
    /// Always match the local player's current model.
    SameAsLocal,
    /// Lucia (`protag_model_hash_0`).
    Lucia,
    /// Jason (`protag_model_hash_1`).
    Jason,
    /// Opposite protagonist (Jason -> Lucia, anything else -> Jason).
    OtherProtag,
    /// Explicit 64-bit model hash from `mp.ini` or sampled live NPC.
    Hash(u64),
}

impl MirrorModelSpec {
    /// Parses `[debug] mirror_model` from `mp.ini`.
    pub fn parse(raw: &str) -> Self {
        let s = raw.trim();
        if s.is_empty() {
            return Self::SameAsLocal;
        }
        let lower = s.to_ascii_lowercase();
        match lower.as_str() {
            "same" | "local" | "player" | "0" => Self::SameAsLocal,
            "lucia" | "protag0" => Self::Lucia,
            "jason" | "protag1" => Self::Jason,
            "other" | "swap" | "opposite" => Self::OtherProtag,
            _ => {
                if let Some(hex) = lower.strip_prefix("0x") {
                    if let Ok(h) = u64::from_str_radix(hex, 16)
                        && h != 0
                    {
                        return Self::Hash(h);
                    }
                } else if let Ok(h) = lower.parse::<u64>()
                    && h != 0
                {
                    return Self::Hash(h);
                }
                Self::SameAsLocal
            }
        }
    }

    /// Resolves this policy into a concrete 64-bit model hash given the local player's model & `RvaTable`.
    pub fn resolve_hash(&self, local_model: u64, rvas: &RvaTable) -> u64 {
        let lucia = if rvas.protag_model_hash_0 != 0 {
            rvas.protag_model_hash_0
        } else {
            FALLBACK_LUCIA_HASH
        };
        let jason = if rvas.protag_model_hash_1 != 0 {
            rvas.protag_model_hash_1
        } else {
            FALLBACK_JASON_HASH
        };
        match *self {
            Self::SameAsLocal => {
                if local_model != 0 {
                    local_model
                } else {
                    jason
                }
            }
            Self::Lucia => lucia,
            Self::Jason => jason,
            Self::OtherProtag => {
                if local_model == jason {
                    lucia
                } else {
                    jason
                }
            }
            Self::Hash(h) => h,
        }
    }

    pub fn label(&self) -> String {
        match *self {
            Self::SameAsLocal => "same".into(),
            Self::Lucia => "lucia".into(),
            Self::Jason => "jason".into(),
            Self::OtherProtag => "other_protag".into(),
            Self::Hash(h) => format!("0x{h:016X}"),
        }
    }
}

/// Active pose path reported in cache logs and 5-second mirror summaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivePosePath {
    ExactSameModel,
    CrossModel(RetargetMode),
}

impl ActivePosePath {
    fn label(self) -> &'static str {
        match self {
            Self::ExactSameModel => "ExactSameModel",
            Self::CrossModel(RetargetMode::DirectLocal) => "CrossModel(DirectLocal)",
            Self::CrossModel(RetargetMode::RestNormalized) => "CrossModel(RestNormalized)",
        }
    }
}

/// Per-copy outfit/item dressing phase for the mirror ped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MirrorLooksPhase {
    Idle,
    WaitBeforeItems {
        at: Instant,
        round: u8,
    },
    WaitQueueDrain {
        round: u8,
        started_at: Instant,
    },
    WaitItemsSettle {
        at: Instant,
        round: u8,
    },
    Done,
}

/// Phase 1 local mirror-bones controller driven on `MainTick`.
pub struct MirrorPedController {
    enabled: bool,
    cycle_key_vk: u32,
    cycle_key_was_down: bool,
    teleport_key_vk: u32,
    teleport_key_was_down: bool,
    teleport_offset_active: bool,
    custom_ini_spec: Option<MirrorModelSpec>,
    active_spec: MirrorModelSpec,
    cycle_index: usize,
    cross_model_mode: RetargetMode,
    last_pose_path: ActivePosePath,
    pose_mode: PoseModeController,
    phys: CopyPhysicsOverride,
    prev_local_pos: Option<[f32; 3]>,
    post_snap_hold_ticks: u8,
    last_tick_at: Instant,

    models: ModelRequestBook,
    copy: Option<CopyHandle>,
    local_cache: Option<SkeletonCache>,
    copy_cache: Option<SkeletonCache>,
    copy_skel_set: PedSkeletonSet,
    copy_topo_gen: u64,
    clothing_map: ClothingBoneMap,
    clothing_map_dirty: bool,
    local_obj_scratch: Vec<BoneTransform>,
    local_valid_scratch: Vec<bool>,
    exact_pose_scratch: LocalPoseFrame,

    // Outfit / MetaPed looks mirroring (uses `ped/looks.rs` public API, mode 1 additive).
    tick_count: u64,
    last_looks_poll_at: Instant,
    local_looks: Option<PedLooks>,
    applied_looks_entity: u64,
    applied_looks_snapshot: Option<PedLooks>,
    looks_phase: MirrorLooksPhase,
    looks_queue: MetaPedItemQueue,
    missing_rva_log: MissingRvaLogOnce,

    epoch: Instant,
    last_spawn_log_at: Instant,
    last_stats_at: Instant,
    last_stats_hits: SkinMtxHitStats,
    window_frames: u32,
    window_us_sum: u64,
    window_us_max: u32,
}

impl MirrorPedController {
    pub fn new(
        enabled: bool,
        mirror_model_raw: &str,
        cycle_key_vk: u32,
        teleport_key_vk: u32,
        pose_direct_local: bool,
    ) -> Self {
        let initial_spec = MirrorModelSpec::parse(mirror_model_raw);
        let custom_ini_spec = match &initial_spec {
            MirrorModelSpec::Hash(_) => Some(initial_spec.clone()),
            _ => None,
        };
        let cross_model_mode = if pose_direct_local {
            RetargetMode::DirectLocal
        } else {
            RetargetMode::RestNormalized
        };
        let now = Instant::now();
        Self {
            enabled,
            cycle_key_vk,
            cycle_key_was_down: false,
            teleport_key_vk,
            teleport_key_was_down: false,
            teleport_offset_active: false,
            custom_ini_spec,
            active_spec: initial_spec,
            cycle_index: 0,
            cross_model_mode,
            last_pose_path: ActivePosePath::ExactSameModel,
            pose_mode: PoseModeController::new(),
            phys: CopyPhysicsOverride::default(),
            prev_local_pos: None,
            post_snap_hold_ticks: 0,
            last_tick_at: now,
            models: ModelRequestBook::default(),
            copy: None,
            local_cache: None,
            copy_cache: None,
            copy_skel_set: PedSkeletonSet::default(),
            copy_topo_gen: 0,
            clothing_map: ClothingBoneMap::default(),
            clothing_map_dirty: true,
            local_obj_scratch: Vec::with_capacity(1024),
            local_valid_scratch: Vec::with_capacity(1024),
            exact_pose_scratch: LocalPoseFrame::default(),
            tick_count: 0,
            last_looks_poll_at: now - MIRROR_LOOKS_POLL_INTERVAL,
            local_looks: None,
            applied_looks_entity: 0,
            applied_looks_snapshot: None,
            looks_phase: MirrorLooksPhase::Idle,
            looks_queue: MetaPedItemQueue::default(),
            missing_rva_log: MissingRvaLogOnce::new(),
            epoch: now,
            last_spawn_log_at: now - Duration::from_secs(10),
            last_stats_at: now,
            last_stats_hits: SkinMtxHitStats::default(),
            window_frames: 0,
            window_us_sum: 0,
            window_us_max: 0,
        }
    }

    /// Returns the currently live mirror copy's `CPed*` pointer (for Phase 0 Check R1/R3/R6).
    #[inline]
    pub fn copy_ped_ptr(&self) -> Option<u64> {
        self.copy
            .as_ref()
            .filter(|c| c.is_valid())
            .map(|c| c.entity)
    }

    /// Tears down the mirror ped safely on the game thread (unregistering `skin_mtx` first!).
    pub fn despawn_copy(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        engine: &PoseHookEngine,
        logger: &LogHandle,
        reason: &str,
    ) {
        engine.unregister_copy_slot(MIRROR_COPY_SLOT);
        self.pose_mode.reset();
        self.phys.clear_flags();
        self.teleport_offset_active = false;
        self.post_snap_hold_ticks = 0;
        self.copy_cache = None;
        self.copy_skel_set = PedSkeletonSet::default();
        self.clothing_map = ClothingBoneMap::default();
        self.clothing_map_dirty = true;
        self.applied_looks_entity = 0;
        self.applied_looks_snapshot = None;
        self.looks_phase = MirrorLooksPhase::Idle;
        if let Some(mut handle) = self.copy.take() {
            let ent = handle.entity;
            self.looks_queue.cancel_ped(ent);
            let outcome = despawn_player_copy(gt, ctx, &mut handle);
            logger.info(format!(
                "[POSE-MIRROR] Despawned mirror ped 0x{ent:X} ({reason}): {outcome:?}"
            ));
        }
    }

    /// Releases outstanding model streaming requests on shutdown.
    pub fn release_models(&mut self, gt: &GameThread, ctx: &PedContext<'_>) {
        let _ = release_all_model_requests(gt, ctx, &mut self.models);
    }

    /// Runs one `MainTick` frame of the Phase 1 mirror prototype.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        local_ped: u64,
        engine: &PoseHookEngine,
        mut probe: Option<&mut SkeletonProbe>,
        profiler: &MpProfiler,
        logger: &LogHandle,
        now: Instant,
    ) {
        if !self.enabled || (local_ped as usize) < USER_MIN_ADDR {
            return;
        }
        let t0 = Instant::now();
        self.tick_count = self.tick_count.wrapping_add(1);
        let now_ms = self.epoch.elapsed().as_secs_f64() * 1000.0;
        let dt_ms = now
            .saturating_duration_since(self.last_tick_at)
            .as_secs_f32()
            * 1000.0;
        self.last_tick_at = now;

        // 1. Poll live model-cycle debug key (default Delete / 0x2E) and teleport repro key
        //    (default End / 0x23).
        if self.cycle_key_vk != 0 {
            let down = crate::input::foreground_is_our_process()
                && crate::input::key_down(self.cycle_key_vk as i32);
            if down && !self.cycle_key_was_down {
                self.cycle_mirror_model(ctx, local_ped, logger);
            }
            self.cycle_key_was_down = down;
        }
        let mut manual_teleport_requested = false;
        if self.teleport_key_vk != 0 {
            let down = crate::input::foreground_is_our_process()
                && crate::input::key_down(self.teleport_key_vk as i32);
            if down && !self.teleport_key_was_down {
                self.teleport_offset_active = !self.teleport_offset_active;
                manual_teleport_requested = true;
                logger.important(format!(
                    "[POSE-MIRROR] Teleport repro key 0x{:02X} ({}) pressed -> target={}",
                    self.teleport_key_vk,
                    crate::config::vk_display_name(self.teleport_key_vk),
                    if self.teleport_offset_active {
                        "15m_ahead"
                    } else {
                        "1.5m_right"
                    },
                ));
            }
            self.teleport_key_was_down = down;
        }

        // 2. Read local player transform, model hash, and crSkeleton*.
        let Some(local_tf) = read_matrix_veh(local_ped as usize, ctx.rvas) else {
            return;
        };
        let local_pos = local_tf.pos;
        let local_heading_deg = local_tf.heading_deg();
        let local_model = read_ped_model_hash64(ctx, local_ped);
        if local_model == 0
            || !is_valid_spawn_player_transform(local_pos, local_heading_deg, local_tf.forward)
        {
            // Loading screen or uninitialized placeholder at world origin [0,0,1]: wait!
            return;
        }
        let desired_model = self.active_spec.resolve_hash(local_model, ctx.rvas);

        let local_chain = resolve_ped_skeleton_chain(gt, ctx.base, ctx.rvas, local_ped);
        if !local_chain.is_valid() {
            return;
        }
        let local_skel = local_chain.skel;
        let local_refresh = match self.local_cache.as_mut() {
            Some(c) => refresh_skeleton_cache(c, local_skel, local_model),
            None => SkeletonRefresh::RebuildRequired,
        };
        match local_refresh {
            SkeletonRefresh::Unchanged => {}
            SkeletonRefresh::ClothingUpdated => {
                self.clothing_map_dirty = true;
            }
            SkeletonRefresh::RebuildRequired => {
                if let Some(c) =
                    build_skeleton_cache(gt, ctx.base, ctx.rvas, local_skel, local_model)
                {
                    logger.important(format!(
                        "[POSE-MIRROR] Local skeleton cached: ped=0x{:X} skel=0x{:X} model=0x{:016X} bones={}/{} (clothing={} parts={}) slots={} palette_core={}/{} extra={}/{} unmapped_part0={}",
                        local_ped,
                        c.header.skel,
                        local_model,
                        c.header.part0_bones,
                        c.header.total_bones,
                        c.bind.clothing_bone_count(),
                        c.bind.part_count,
                        c.header.n_slots,
                        c.bind.mapped_core_count,
                        CORE_BONE_COUNT,
                        c.bind.mapped_extra_count,
                        PALETTE_LEN - CORE_BONE_COUNT,
                        c.bind.unmapped_part0_count(),
                    ));
                    self.local_cache = Some(c);
                    self.clothing_map_dirty = true;
                } else {
                    return;
                }
            }
        }

        // Periodically poll the local player's MetaPed looks (and eagerly before first spawn).
        if self.local_looks.is_none()
            || now.duration_since(self.last_looks_poll_at) >= MIRROR_LOOKS_POLL_INTERVAL
        {
            self.last_looks_poll_at = now;
            if let Some(reading) = read_ped_looks(gt, ctx, local_ped)
                && !reading.is_empty()
            {
                self.local_looks = Some(reading);
            }
        }

        let local_teleported = self
            .prev_local_pos
            .is_some_and(|prev| is_local_teleport_jump(prev, local_pos, [0.0; 3]));
        self.prev_local_pos = Some(local_pos);

        let mirror_pos = if self.teleport_offset_active {
            compute_mirror_teleport_pos(local_pos, local_heading_deg)
        } else {
            compute_mirror_spawn_pos(local_pos, local_heading_deg)
        };

        // 3. Ensure mirror copy is live AND has the desired model.
        let need_respawn = match self.copy.as_ref() {
            None => true,
            Some(c) => !c.is_live(ctx.ped_slab) || c.model_hash != desired_model,
        };
        let mut just_spawned = false;
        if need_respawn {
            if self.copy.is_some() {
                self.despawn_copy(gt, ctx, engine, logger, "model switch or despawned");
            }
            // Refresh looks right before spawning so same-model mirror starts in the player's outfit.
            if let Some(reading) = read_ped_looks(gt, ctx, local_ped)
                && !reading.is_empty()
            {
                self.local_looks = Some(reading);
            }
            let initial_outfit_hash = if desired_model == local_model {
                self.local_looks.as_ref().map_or(0, |l| l.outfit_hash)
            } else {
                0
            };
            let opts = CopySpawnOptions {
                tier: PedOrderTier::Friend,
                ai_lock: AiLockOptions::default(),
                invincibility: InvincibilityMode::Full,
                fallback_model_hash: 0,
                allow_fallback_while_loading: false,
                initial_outfit_hash,
            };
            match spawn_player_copy(
                gt,
                ctx,
                &mut self.models,
                desired_model,
                mirror_pos,
                local_heading_deg,
                opts,
                now_ms,
            ) {
                Ok(mut handle) => {
                    // Start cleanly in TaskOnly; the pose mode controller ramps into PoseDriven
                    // over 150 ms and applies physics overrides consistently with networked copies.
                    if let Some(sh) = handle.ensure_script_handle(gt, ctx) {
                        clear_ped_tasks_pub(gt, ctx, sh);
                    }
                    self.pose_mode.reset();
                    self.phys.clear_flags();
                    self.post_snap_hold_ticks = 0;
                    just_spawned = true;
                    logger.important(format!(
                        "[POSE-MIRROR] Spawned mirror ped=0x{:X} ent_id={} model=0x{:016X} (spec='{}', outfit=0x{:X}) at [{:.2},{:.2},{:.2}] hdg={:.1}",
                        handle.entity,
                        handle.entity_id,
                        handle.model_hash,
                        self.active_spec.label(),
                        initial_outfit_hash,
                        mirror_pos[0],
                        mirror_pos[1],
                        mirror_pos[2],
                        local_heading_deg,
                    ));
                    // Schedule MetaPed looks mirroring (outfit + mode 1 additive worn items).
                    self.applied_looks_entity = handle.entity;
                    self.applied_looks_snapshot = self.local_looks.clone();
                    self.looks_phase = if handle.model_hash == local_model {
                        let delay = if initial_outfit_hash != 0 {
                            MIRROR_OUTFIT_SETTLE_DELAY
                        } else {
                            MIRROR_POST_SPAWN_DELAY
                        };
                        MirrorLooksPhase::WaitBeforeItems {
                            at: now + delay,
                            round: 0,
                        }
                    } else {
                        MirrorLooksPhase::Done
                    };
                    self.copy = Some(handle);
                }
                Err(SpawnError::ModelLoading(_)) => {
                    self.record_timing(t0, profiler);
                    return;
                }
                Err(e) => {
                    if now.duration_since(self.last_spawn_log_at) >= Duration::from_secs(3) {
                        self.last_spawn_log_at = now;
                        logger.warn(format!(
                            "[POSE-MIRROR] Waiting/failed to spawn mirror model 0x{:016X}: {e:?}",
                            desired_model
                        ));
                    }
                    self.record_timing(t0, profiler);
                    return;
                }
            }
        }

        // 4. Detect snap / debug teleport (`End` key or > snap threshold) and run the exact same
        //    snap-reset + `CPed::TeleportInner` warp path as networked copies (`players.rs`).
        let Some(ref mut copy) = self.copy else {
            self.record_timing(t0, profiler);
            return;
        };
        let copy_ped = copy.entity;
        let copy_model = copy.model_hash;
        let copy_sh = copy.ensure_script_handle(gt, ctx);
        let copy_cur_pos = read_matrix_veh(copy_ped as usize, ctx.rvas).map(|t| t.pos);
        let err_m = copy_cur_pos.map_or(0.0, |c| dist_3d(c, mirror_pos));
        let snap_thresh = correction_threshold_m(0.0);
        let snap_reason: Option<&'static str> = if just_spawned {
            None
        } else if manual_teleport_requested {
            Some("mirror_teleport_key")
        } else if local_teleported {
            Some("local_teleport")
        } else if copy_cur_pos.is_some() && err_m > snap_thresh {
            Some("distance_exceeded")
        } else {
            None
        };
        if let Some(reason) = snap_reason {
            self.pose_mode.reset();
            self.copy_cache = None;
            self.copy_skel_set = PedSkeletonSet::default();
            self.clothing_map = ClothingBoneMap::default();
            self.clothing_map_dirty = true;
            self.exact_pose_scratch = LocalPoseFrame::default();
            self.copy_topo_gen = self.copy_topo_gen.wrapping_add(1).max(1);
            self.post_snap_hold_ticks = 1;

            let mut mirror_slot = Some(MIRROR_COPY_SLOT);
            let warp_report = execute_copy_snap_warp(
                gt,
                ctx,
                copy_ped,
                copy_sh,
                mirror_pos,
                local_heading_deg,
                [0.0; 3],
                false,
                Some(engine),
                &mut mirror_slot,
                false,
                &mut self.phys,
            );
            logger.important(format!(
                "[POSE-MIRROR] snap reset copy 0x{:X} reason={} err={:.2}m thresh={:.2}m dest=[{:.2},{:.2},{:.2}] actions=[mode->TaskOnly,cache_cleared,clothing_map_cleared,{}]",
                copy_ped,
                reason,
                err_m,
                snap_thresh,
                mirror_pos[0],
                mirror_pos[1],
                mirror_pos[2],
                warp_report.format_actions(),
            ));
            self.record_timing(t0, profiler);
            return;
        }

        // Advance `PoseModeController`: hold `TaskOnly` for one settle tick after a snap warp so
        // RAGE updates the post-warp skeleton/cloth, then ramp smoothly over the normal 150 ms
        // fade-in into `PoseDriven`.
        let has_valid_pose = self.post_snap_hold_ticks == 0;
        if self.post_snap_hold_ticks > 0 {
            self.post_snap_hold_ticks -= 1;
        }
        let pose_step = self.pose_mode.step(PoseModeInput {
            pose_sync_enabled: true,
            vehicle_blocked: false,
            remote_is_dead: false,
            has_valid_pose,
            pose_age_ms: has_valid_pose.then_some(0.0),
            dt_ms: dt_ms.clamp(0.0, 100.0),
        });
        if pose_step.use_kinematic_root() {
            if !self.phys.ragdoll_disabled && set_ped_can_ragdoll(gt, ctx, copy_ped, false) {
                self.phys.ragdoll_disabled = true;
            }
            if !self.phys.collision_disabled && set_entity_collision(gt, ctx, copy_ped, false) {
                self.phys.collision_disabled = true;
            }
            if !self.phys.phys_frozen && phys_freeze_entity(gt, ctx, copy_ped) {
                self.phys.phys_frozen = true;
            }
            let _ = place_ped_kinematic_root(
                gt,
                ctx,
                copy_ped,
                copy_sh,
                copy_cur_pos,
                mirror_pos,
                local_heading_deg,
            );
        } else {
            engine.unregister_copy_slot(MIRROR_COPY_SLOT);
        }

        // 4b. Sync player's MetaPed outfit & additive worn items onto the mirror copy.
        self.step_mirror_looks(gt, ctx, copy_ped, copy_model, local_model, engine, logger, now);

        // 5. Resolve & cache mirror copy's crSkeleton* set (`anim_skel` + `CPed::GetSkeleton()` /
        //    `fragInst` cloth aliases) keyed on `(primary_skel, part0_bones, model)`.
        let copy_skel_set = resolve_ped_skeleton_set(gt, ctx.base, ctx.rvas, copy_ped);
        if !copy_skel_set.is_valid() {
            self.record_timing(t0, profiler);
            return;
        }
        let copy_skel = copy_skel_set.primary;
        if copy_skel_set != self.copy_skel_set {
            self.copy_skel_set = copy_skel_set;
            logger.important(format!(
                "[POSE-MIRROR] Copy skeleton set ({} ptrs): primary=0x{:X} anim_chain=0x{:X} d8=0x{:X} entity_get_skel=0x{:X} frag_def=0x{:X} frag_cache=0x{:X} frag_alt=0x{:X} ped_f0=0x{:X}",
                copy_skel_set.count,
                copy_skel_set.primary,
                copy_skel_set.anim_chain_skel,
                copy_skel_set.d8_anim_skel,
                copy_skel_set.entity_skel,
                copy_skel_set.frag_default_skel,
                copy_skel_set.frag_cache_skel,
                copy_skel_set.frag_alt_skel,
                copy_skel_set.ped_f0_skel,
            ));
        }
        let copy_refresh = match self.copy_cache.as_mut() {
            Some(c) => refresh_skeleton_cache(c, copy_skel, copy_model),
            None => SkeletonRefresh::RebuildRequired,
        };
        let mut log_bone_groups_reason: Option<&'static str> = None;
        match copy_refresh {
            SkeletonRefresh::Unchanged => {}
            SkeletonRefresh::ClothingUpdated => {
                // Clothing parts changed; bump topo_gen and refresh clothing bone map.
                self.copy_topo_gen = self.copy_topo_gen.wrapping_add(1).max(1);
                self.clothing_map_dirty = true;
                log_bone_groups_reason = Some("clothing_updated");
            }
            SkeletonRefresh::RebuildRequired => {
                if let Some(c) =
                    build_skeleton_cache(gt, ctx.base, ctx.rvas, copy_skel, copy_model)
                {
                    self.copy_topo_gen = self.copy_topo_gen.wrapping_add(1).max(1);
                    self.clothing_map_dirty = true;
                    log_bone_groups_reason = Some("spawn");
                    if let Some(p) = probe.as_deref_mut() {
                        p.maybe_compare_r6(copy_model, &c.bind, "mirror_copy", logger);
                    }
                    self.copy_cache = Some(c);
                } else {
                    self.record_timing(t0, profiler);
                    return;
                }
            }
        }

        // 5b. Rebuild clothing map & log bone-group routing whenever spawn / clothing changed.
        if self.clothing_map_dirty
            && let (Some(lc), Some(cc)) = (self.local_cache.as_ref(), self.copy_cache.as_ref())
        {
            self.clothing_map_dirty = false;
            let same_model =
                lc.header.part0 == cc.header.part0 || part0_skeletons_match(&lc.bind, &cc.bind);
            self.clothing_map = if same_model {
                build_clothing_bone_map(&lc.bind, &cc.bind, None, None)
            } else {
                ClothingBoneMap {
                    dst_to_src: Vec::new(),
                    copied_clothing_bones: 0,
                    rigid_clothing_bones: cc.bind.clothing_bone_count(),
                    matched_parts: 0,
                    total_parts: cc.bind.part_count,
                }
            };
            let part0_path = if same_model {
                ActivePosePath::ExactSameModel
            } else {
                ActivePosePath::CrossModel(self.cross_model_mode)
            };
            let unmapped_part0 = if same_model {
                0
            } else {
                cc.bind.unmapped_part0_count()
            };
            let clothing_total = cc.bind.clothing_bone_count();
            let clothing_path = if clothing_total == 0 {
                "None".to_owned()
            } else if same_model {
                format!(
                    "LocalTrsCopy({})+LiveRelativeAttach({}) parts={}/{}",
                    self.clothing_map.copied_clothing_bones,
                    self.clothing_map.rigid_clothing_bones,
                    self.clothing_map.matched_parts,
                    self.clothing_map.total_parts,
                )
            } else {
                format!(
                    "LiveRelativeAttach({}) parts=0/{}",
                    clothing_total, cc.bind.part_count
                )
            };
            let reason = log_bone_groups_reason.unwrap_or("local_clothing_updated");
            logger.important(format!(
                "[POSE-MIRROR] Copy skeleton ({reason}): ped=0x{:X} skel=0x{:X} model=0x{:016X} bones={}/{} slots={} full_topo={} pal_topo={} palette_core={}/{} extra={}/{} humanoid={} | part0_path={} clothing_path={} unmapped_part0={} (pal_unmapped={}) unmapped_clothing={}",
                copy_ped,
                cc.header.skel,
                copy_model,
                cc.header.part0_bones,
                cc.header.total_bones,
                cc.header.n_slots,
                cc.bind.full_topo_entries.len(),
                cc.bind.topo_entries.len(),
                cc.bind.mapped_core_count,
                CORE_BONE_COUNT,
                cc.bind.mapped_extra_count,
                PALETTE_LEN - CORE_BONE_COUNT,
                cc.bind.is_humanoid(),
                part0_path.label(),
                clothing_path,
                unmapped_part0,
                cc.bind.unmapped_part0_count(),
                self.clothing_map.rigid_clothing_bones,
            ));
        }

        // 6. Capture local pose directly from `local_skel` (R4 confirmed `skin_mtx_ped` never
        //    fires, and `obj_base` reads cleanly on `MainTick`) and publish to `PoseHookEngine`.
        let (copy_skel_hdr, copy_mapped_core) = {
            let (Some(local_cache), Some(copy_cache)) =
                (self.local_cache.as_ref(), self.copy_cache.as_ref())
            else {
                self.record_timing(t0, profiler);
                return;
            };
            if !copy_cache.bind.is_humanoid() || !local_cache.bind.is_humanoid() {
                engine.unregister_copy_slot(MIRROR_COPY_SLOT);
                self.record_timing(t0, profiler);
                return;
            }

            if pose_step.is_pose_active() {
                // Keep all copy-ped crSkeleton* aliases registered (`anim_skel` + `CPed::GetSkeleton()`
                // / `fragInst` cloth uploaders) along with `part0` for unmatched diagnostics.
                engine.set_slot_skels(
                    MIRROR_COPY_SLOT,
                    copy_skel_set.as_slice(),
                    copy_cache.header.part0,
                );

                let root_tilt = entity_tilt_quat(local_tf.right, local_tf.forward, local_tf.up);
                let same_model = local_cache.header.part0 == copy_cache.header.part0
                    || part0_skeletons_match(&local_cache.bind, &copy_cache.bind);

                if same_model {
                    self.last_pose_path = ActivePosePath::ExactSameModel;
                    let populated = read_all_object_transforms_fast(
                        &local_cache.header,
                        &mut self.local_obj_scratch,
                        &mut self.local_valid_scratch,
                    );
                    if populated >= 12
                        && capture_exact_local_pose_for_dst_into(
                            &local_cache.bind,
                            &copy_cache.bind,
                            Some(&self.clothing_map),
                            &self.local_obj_scratch,
                            &self.local_valid_scratch,
                            root_tilt,
                            &mut self.exact_pose_scratch,
                        )
                    {
                        engine.publish_exact_local_pose(
                            MIRROR_COPY_SLOT,
                            copy_ped,
                            copy_cache.header.skel,
                            self.copy_topo_gen,
                            &copy_cache.bind,
                            &self.exact_pose_scratch,
                            pose_step.blend_weight,
                        );
                    }
                } else {
                    self.last_pose_path = ActivePosePath::CrossModel(self.cross_model_mode);
                    let populated = read_canonical_object_transforms(
                        &local_cache.header,
                        &local_cache.bind,
                        &mut self.local_obj_scratch,
                    );
                    if populated >= 12
                        && let Some(canonical) = capture_canonical_pose(
                            &local_cache.bind,
                            &self.local_obj_scratch,
                            root_tilt,
                            self.cross_model_mode,
                        )
                    {
                        let recon = reconstruct_canonical_rotations(&canonical, &copy_cache.bind);
                        engine.publish_copy_pose(
                            MIRROR_COPY_SLOT,
                            copy_ped,
                            copy_cache.header.skel,
                            self.copy_topo_gen,
                            &copy_cache.bind,
                            recon,
                            pose_step.blend_weight,
                        );
                    }
                }
            } else {
                engine.unregister_copy_slot(MIRROR_COPY_SLOT);
            }
            (copy_cache.header, copy_cache.bind.mapped_core_count)
        };

        // 7. Record frame timing into profiler & emit 5-second mirror diagnostics.
        self.record_timing(t0, profiler);
        if now.duration_since(self.last_stats_at) >= MIRROR_STATS_INTERVAL {
            let stats = engine.hit_stats();
            let d = stats.delta_since(self.last_stats_hits);
            self.last_stats_at = now;
            self.last_stats_hits = stats;
            let avg_ms = if self.window_frames > 0 {
                (self.window_us_sum as f64 / f64::from(self.window_frames)) * 0.001
            } else {
                0.0
            };
            let max_ms = f64::from(self.window_us_max) * 0.001;
            self.window_frames = 0;
            self.window_us_sum = 0;
            self.window_us_max = 0;

            let unmatched_samples = engine.take_unmatched_samples();
            let sample_summary = if unmatched_samples.is_empty() {
                "none".to_owned()
            } else {
                unmatched_samples
                    .iter()
                    .take(4)
                    .map(|s| {
                        format!(
                            "{}@0x{:X}(bones={},cnt={},remap={},same_p0={},hits={})",
                            s.group_label(),
                            s.skel,
                            s.total_bones,
                            s.count,
                            if s.remap_ptr != 0 { s.count } else { 0 },
                            u8::from(s.same_part0_as_copy),
                            s.hits,
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            };

            logger.info(format!(
                "[POSE-MIRROR] 5s: copy_ped=0x{:X} skel=0x{:X} (aliases={}) model=0x{:016X} ({}, {}) bones={}/{} pal={}/{} | matched(5s): ped={} base={} lod={} mp3x4={} mpdq={} alias={} applied={} (last_bones={}, last_remap={}) | unmatched(5s): base={} lod={} mp3x4={} mpdq={} ped={} same_p0={} [{}] | mirror_ms avg={:.3} max={:.3}",
                copy_ped,
                copy_skel_hdr.skel,
                self.copy_skel_set.count,
                copy_model,
                self.active_spec.label(),
                self.last_pose_path.label(),
                copy_skel_hdr.part0_bones,
                copy_skel_hdr.total_bones,
                copy_mapped_core,
                CORE_BONE_COUNT,
                d.copy_hits_ped,
                d.copy_hits_base,
                d.copy_hits_lod,
                d.copy_hits_mp_3x4,
                d.copy_hits_mp_dq,
                d.copy_alias_hits,
                d.applied_calls,
                d.last_applied_bones,
                d.last_remap_len,
                d.unmatched_base,
                d.unmatched_lod,
                d.unmatched_mp_3x4,
                d.unmatched_mp_dq,
                d.unmatched_ped,
                d.unmatched_same_part0,
                sample_summary,
                avg_ms,
                max_ms,
            ));
        }
    }

    /// Applies the local player's MetaPed outfit + additive (mode 1) clothing items onto the
    /// mirror copy whenever the copy spawns, switches model (`Delete`), or the player changes clothes.
    #[allow(clippy::too_many_arguments)]
    fn step_mirror_looks(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        copy_ped: u64,
        copy_model: u64,
        local_model: u64,
        engine: &PoseHookEngine,
        logger: &LogHandle,
        now: Instant,
    ) {
        // Step any in-flight additive item streaming queue (unregister skin_mtx slot during commit).
        if self.looks_queue.has_pending_for(copy_ped) {
            engine.unregister_copy_slot(MIRROR_COPY_SLOT);
            let _ = step_metaped_item_queue(gt, ctx, &mut self.looks_queue, self.tick_count);
        }

        // Only mirror MetaPed outfit + items when the copy wears the same model's catalog;
        // cross-model copies keep the valid outfit chosen by `spawn_player_copy`.
        if copy_model != local_model {
            return;
        }
        let Some(want) = self.local_looks.clone() else {
            return;
        };

        // Detect live player outfit/wardrobe change while mirror is already alive.
        if self.applied_looks_entity == copy_ped
            && self.applied_looks_snapshot.as_ref() != Some(&want)
        {
            self.applied_looks_snapshot = Some(want.clone());
            self.looks_queue.cancel_ped(copy_ped);
            if want.outfit_hash != 0 {
                engine.unregister_copy_slot(MIRROR_COPY_SLOT);
                let res = apply_ped_outfit(gt, ctx, copy_ped, want.outfit_hash);
                let delay = match res {
                    OutfitApplyResult::Applied(_) => MIRROR_OUTFIT_SETTLE_DELAY,
                    OutfitApplyResult::MissingRva(k) => {
                        if self.missing_rva_log.should_log(k) {
                            logger.warn(format!(
                                "[POSE-MIRROR] Outfit sync skipped: missing rvas key '{k}'"
                            ));
                        }
                        Duration::ZERO
                    }
                    _ => Duration::ZERO,
                };
                self.looks_phase = MirrorLooksPhase::WaitBeforeItems {
                    at: now + delay,
                    round: 0,
                };
            } else {
                self.looks_phase = MirrorLooksPhase::WaitBeforeItems { at: now, round: 0 };
            }
        }

        match self.looks_phase {
            MirrorLooksPhase::Idle | MirrorLooksPhase::Done => {}
            MirrorLooksPhase::WaitBeforeItems { at, round } => {
                if now < at {
                    return;
                }
                if want.items.is_empty() {
                    self.looks_phase = MirrorLooksPhase::Done;
                    return;
                }
                if let Some(missing) = check_item_rvas(ctx.rvas) {
                    if self.missing_rva_log.should_log(missing) {
                        logger.warn(format!(
                            "[POSE-MIRROR] Looks item sync skipped: missing rvas key '{missing}'"
                        ));
                    }
                    self.looks_phase = MirrorLooksPhase::Done;
                    return;
                }
                let Some(worn) = read_worn_items(gt, ctx, copy_ped) else {
                    if round == 0 {
                        self.looks_phase = MirrorLooksPhase::WaitBeforeItems {
                            at: now + Duration::from_secs(1),
                            round: 1,
                        };
                    } else {
                        self.looks_phase = MirrorLooksPhase::Done;
                    }
                    return;
                };
                let plan = plan_dress(&want, &worn);
                if plan.is_satisfied() {
                    logger.info(format!(
                        "[POSE-MIRROR] Mirror looks matched player ({}/{} items, outfit=0x{:X})",
                        plan.worn,
                        want.items.len(),
                        want.outfit_hash
                    ));
                    self.looks_phase = MirrorLooksPhase::Done;
                    return;
                }
                if !plan.take_off.is_empty() {
                    engine.unregister_copy_slot(MIRROR_COPY_SLOT);
                    let _ = remove_ped_categories(gt, ctx, copy_ped, &plan.take_off);
                }
                let mut queued = 0usize;
                for &(item_hash, var_hash) in &plan.put_on {
                    if self.looks_queue.enqueue(copy_ped, item_hash, var_hash)
                        == EnqueueResult::Queued
                    {
                        queued += 1;
                    }
                }
                logger.info(format!(
                    "[POSE-MIRROR] Applying player looks (round {round}): outfit=0x{:X} put_on={queued} take_off={} already_worn={}/{}",
                    want.outfit_hash,
                    plan.take_off.len(),
                    plan.worn,
                    want.items.len(),
                ));
                if queued > 0 {
                    self.looks_phase = MirrorLooksPhase::WaitQueueDrain {
                        round,
                        started_at: now,
                    };
                } else {
                    self.looks_phase = MirrorLooksPhase::Done;
                }
            }
            MirrorLooksPhase::WaitQueueDrain { round, started_at } => {
                if !self.looks_queue.has_pending_for(copy_ped)
                    || now.duration_since(started_at) >= MIRROR_ITEMS_TIMEOUT
                {
                    let _ = self.looks_queue.take_outcomes(copy_ped);
                    self.looks_phase = MirrorLooksPhase::WaitItemsSettle {
                        at: now + MIRROR_ITEMS_SETTLE_DELAY,
                        round,
                    };
                }
            }
            MirrorLooksPhase::WaitItemsSettle { at, round } => {
                if now < at {
                    return;
                }
                if round == 0 {
                    // Single verification pass in case base outfit finished streaming mid-round.
                    self.looks_phase = MirrorLooksPhase::WaitBeforeItems { at: now, round: 1 };
                } else {
                    self.looks_phase = MirrorLooksPhase::Done;
                }
            }
        }
    }

    fn cycle_mirror_model(&mut self, ctx: &PedContext<'_>, local_ped: u64, logger: &LogHandle) {
        let mut choices = vec![
            MirrorModelSpec::SameAsLocal,
            MirrorModelSpec::Lucia,
            MirrorModelSpec::Jason,
        ];
        if let Some(ref custom) = self.custom_ini_spec {
            choices.push(custom.clone());
        }
        if let Some(slab) = ctx.ped_slab
            && let Some(npc_hash) =
                find_live_non_protag_npc_hash(ctx, slab, local_ped, self.copy_ped_ptr())
        {
            choices.push(MirrorModelSpec::Hash(npc_hash));
        }
        self.cycle_index = (self.cycle_index + 1) % choices.len();
        self.active_spec = choices[self.cycle_index].clone();
        logger.important(format!(
            "[POSE-MIRROR] Cycled mirror model via key 0x{:02X} ({}) -> '{}'",
            self.cycle_key_vk,
            crate::config::vk_display_name(self.cycle_key_vk),
            self.active_spec.label()
        ));
    }

    #[inline]
    fn record_timing(&mut self, t0: Instant, profiler: &MpProfiler) {
        let us = t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
        self.window_frames = self.window_frames.saturating_add(1);
        self.window_us_sum = self.window_us_sum.saturating_add(u64::from(us));
        self.window_us_max = self.window_us_max.max(us);
        profiler.record_pose_mirror_us(us);
    }
}

/// Finds the first live non-protagonist NPC model hash in `ped_slab` so `Delete` cycling can also
/// test cross-model retargeting against an already-loaded ambient NPC model in the world.
fn find_live_non_protag_npc_hash(
    ctx: &PedContext<'_>,
    slab: &PoolSlab,
    local_ped: u64,
    copy_ped: Option<u64>,
) -> Option<u64> {
    let lucia = if ctx.rvas.protag_model_hash_0 != 0 {
        ctx.rvas.protag_model_hash_0
    } else {
        FALLBACK_LUCIA_HASH
    };
    let jason = if ctx.rvas.protag_model_hash_1 != 0 {
        ctx.rvas.protag_model_hash_1
    } else {
        FALLBACK_JASON_HASH
    };
    for slot in 0..slab.max_count {
        let Some(ent) = slab.entity_ptr(slot) else {
            continue;
        };
        let ent_u64 = ent as u64;
        if ent_u64 == local_ped || Some(ent_u64) == copy_ped {
            continue;
        }
        if slab.slot_if_live(ent, None).is_none() {
            continue;
        }
        let h = read_ped_model_hash64(ctx, ent_u64);
        if h != 0 && h != lucia && h != jason {
            return Some(h);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_model_spec_parses_names_and_hex_hashes() {
        let mut rvas = RvaTable::default();
        rvas.protag_model_hash_0 = 0x6B13_B6B4_3F95_9856;
        rvas.protag_model_hash_1 = 0xFBF1_DAE4_1545_B75D;

        assert_eq!(MirrorModelSpec::parse(""), MirrorModelSpec::SameAsLocal);
        assert_eq!(MirrorModelSpec::parse("same"), MirrorModelSpec::SameAsLocal);
        assert_eq!(MirrorModelSpec::parse("Lucia"), MirrorModelSpec::Lucia);
        assert_eq!(MirrorModelSpec::parse("jason"), MirrorModelSpec::Jason);
        assert_eq!(MirrorModelSpec::parse("other"), MirrorModelSpec::OtherProtag);
        assert_eq!(
            MirrorModelSpec::parse("0x1122334455667788"),
            MirrorModelSpec::Hash(0x1122_3344_5566_7788)
        );
        assert_eq!(
            MirrorModelSpec::OtherProtag.resolve_hash(rvas.protag_model_hash_1, &rvas),
            rvas.protag_model_hash_0
        );
        assert_eq!(
            MirrorModelSpec::OtherProtag.resolve_hash(rvas.protag_model_hash_0, &rvas),
            rvas.protag_model_hash_1
        );
    }

    #[test]
    fn spawn_guard_rejects_loading_origin_and_offsets_to_player_right() {
        // Loading-screen placeholder at [0, 0, 1] must be rejected!
        assert!(!is_valid_spawn_player_transform(
            [0.0, 0.0, 1.0],
            0.0,
            [0.0, 1.0, 0.0]
        ));
        assert!(!is_valid_spawn_player_transform(
            [0.0, 0.0, 0.0],
            0.0,
            [0.0, 1.0, 0.0]
        ));
        assert!(!is_valid_spawn_player_transform(
            [-2348.95, -5535.43, 7.0],
            f32::NAN,
            [0.0, 1.0, 0.0]
        ));

        // Real Leonida coordinates pass.
        let pos = [-2348.95f32, -5535.43, 7.0];
        assert!(is_valid_spawn_player_transform(pos, 0.0, [0.0, 1.0, 0.0]));

        // Heading 0 deg (facing +Y): right is +X -> pos.x + 1.5.
        let m0 = compute_mirror_spawn_pos(pos, 0.0);
        assert!((m0[0] - (pos[0] + MIRROR_RIGHT_OFFSET_M)).abs() < 1e-4);
        assert!((m0[1] - pos[1]).abs() < 1e-4);
        assert!((m0[2] - pos[2]).abs() < 1e-4);

        // Heading 90 deg (facing -X): right is +Y -> pos.y + 1.5.
        let m90 = compute_mirror_spawn_pos(pos, 90.0);
        assert!((m90[0] - pos[0]).abs() < 1e-4);
        assert!((m90[1] - (pos[1] + MIRROR_RIGHT_OFFSET_M)).abs() < 1e-4);
    }

    #[test]
    fn mirror_teleport_pos_is_15m_ahead_and_exceeds_snap_threshold() {
        let pos = [-2348.95f32, -5535.43, 7.0];

        // Heading 0 deg (facing +Y): 15 m ahead is +Y.
        let tp0 = compute_mirror_teleport_pos(pos, 0.0);
        assert!((tp0[0] - pos[0]).abs() < 1e-4);
        assert!((tp0[1] - (pos[1] + MIRROR_TELEPORT_OFFSET_M)).abs() < 1e-4);
        assert!((tp0[2] - pos[2]).abs() < 1e-4);
        assert!((dist_3d(pos, tp0) - MIRROR_TELEPORT_OFFSET_M).abs() < 1e-3);

        // Heading 90 deg (facing -X): 15 m ahead is -X.
        let tp90 = compute_mirror_teleport_pos(pos, 90.0);
        assert!((tp90[0] - (pos[0] - MIRROR_TELEPORT_OFFSET_M)).abs() < 1e-4);
        assert!((tp90[1] - pos[1]).abs() < 1e-4);

        // Toggling between default 1.5 m right and 15 m ahead always crosses the snap threshold.
        let spawn0 = compute_mirror_spawn_pos(pos, 0.0);
        assert!(dist_3d(spawn0, tp0) > correction_threshold_m(0.0));
    }
}
