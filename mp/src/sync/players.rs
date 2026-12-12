// SPDX-License-Identifier: GPL-3.0-or-later
//! Built-in `players` sync module:
//! - Sends the local player's [`PlayerState`] at 30 Hz on change (and >= 5 Hz when idle),
//!   populating `vehicle_net_id` / `seat` from `world.local_vehicle` (or sending on-foot-less
//!   "in vehicle, unknown" flags when seated locally before the vehicle module assigns an id).
//! - Receives remote [`PlayerState`] packets per peer into a bounded, `seq`/`timestamp_ms`-ordered
//!   [`PlayerTrack`], dropping duplicates and out-of-order packets.
//! - Spawns at most one remote ped copy per player asynchronously across frames via
//!   `gottwoapples_game::ped`, registers it in `world.player_copies`, respawns it if it dies or
//!   vanishes, and despawns it on leave, 8-second timeout, or session end.
//! - Drives each remote copy within `FrameBudget` (friends always prioritized closest-first) using
//!   ~100 ms Hermite interpolation (`apply_copy_movement` + `apply_discrete_state`), or seats /
//!   hides the copy according to the vehicle seat decision table.
//! - Publishes each remote player's latest position/posture and copy handle through [`crate::sync::world::SyncWorld`]
//!   so `markers` can maintain map-wide player blips and simple nameplates.
//! - Emits 5-second `sync_players` counters to `profile.log` and event log lines for spawns,
//!   despawns, and teleports with reasons.

pub mod looks;
pub mod pose;
pub mod seat;
pub mod track;

use std::collections::HashMap;
use std::sync::Arc;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use gottwoapples_game::entity::{
    GameThread, read_matrix_in_slab, read_matrix_veh, read_position_in_slab, read_position_veh,
};
use gottwoapples_game::mem::{USER_MIN_ADDR, veh_read, veh_write};
use gottwoapples_game::ped::pose::{
    BoneTransform, CORE_BONE_COUNT, LocalPoseFrame, Part0BoneSet, entity_tilt_quat,
    reconstruct_canonical_rotations, vec3_lerp,
};
use gottwoapples_game::ped::skeleton::{
    PedSkeletonSet, SkeletonCache, SkeletonRefresh, build_skeleton_cache,
    read_selected_object_transforms, refresh_skeleton_cache, resolve_ped_skeleton_chain,
    resolve_ped_skeleton_set,
};
use gottwoapples_game::ped::{
    CopyHandle, CopySpawnOptions, DiscreteApplyOptions, DiscreteFlags, EnqueueResult,
    JumpEdgeStatus, LocalPlayerReader, MetaPedItemQueue, MissingRvaLogOnce, ModelRequestBook,
    OutfitApplyResult, PedContext, PedOrderBudget, PedOrderTier, RemotePedTarget, SpawnError,
    WalkHold, apply_copy_movement, apply_discrete_state, apply_ped_outfit, check_item_rvas,
    check_read_rvas, correction_threshold_m, despawn_player_copy, dist_3d, phys_freeze_entity,
    place_ped_kinematic_root, plan_dress, poll_or_request_ped_model, read_ped_looks,
    read_ped_outfit_hash, read_worn_items, reap_model_requests, release_all_model_requests,
    remove_ped_categories, rvas as ped_rvas, set_entity_collision, set_ped_can_ragdoll,
    spawn_player_copy, speed_xy, step_metaped_item_queue,
};
use gottwoapples_game::pools::WorldPools;
use gottwoapples_game::rva::RvaTable;
use gottwoapples_game::vehicle::{
    clear_vehicle_exclusive_drivers, read_vehicle_exclusive_driver_raw,
    set_vehicle_exclusive_driver,
};
use gottwoapples_mp_proto::{
    DEFAULT_PLAYER_TICK_HZ, EventPayload, PedLooksState, PlayerDiscreteState, PlayerPoseMsg,
    PlayerState, caps, pflag,
};

use crate::config::live_pose_sync;
use crate::logger::{LogHandle, format_local_hms};
use crate::net::InboundMsg;
use crate::pose::hooks::PoseHookEngine;
use crate::pose::{CopyPhysicsOverride, execute_copy_snap_warp};
use crate::session::{RosterChange, RosterPlayer};
use crate::sync::players::looks::{
    LocalLooksTracker, ModelSwapAction, ModelSwapTracker, RemoteLooksAction, RemoteLooksController,
    format_outcome_failures,
};
use crate::sync::players::pose::{
    PoseMode, PoseModeController, PoseModeInput, PosePushOutcome, PoseSender, PoseTrack,
    SampledPose, is_locomotion_active, is_vehicle_pose_blocked,
};
use crate::sync::players::seat::{
    SEAT_EXIT_GRACE, SEAT_LOST_GRACE, SEAT_RETRY_INTERVAL, SeatDecision, SeatInput,
    decide_vehicle_seat, detach_ped_from_vehicle, hide_ped_copy, is_vehicle_live,
    park_hidden_ped_near, unhide_ped_copy, warp_ped_into_vehicle_seat,
};
use crate::sync::players::track::{
    PlayerTrack, PushOutcome, SampledPlayerState, SendCadence, build_outbound_player_state,
    is_local_teleport_jump,
};
use crate::sync::world::{PlayerCopy, RemotePlayerPos, with_world};
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Timeout without incoming `PlayerState` packets before despawning a remote player's copy.
pub const REMOTE_PLAYER_TIMEOUT: Duration = Duration::from_secs(8);
/// Time to wait for a remote player's exact ped model to stream before allowing fallback model.
pub const MODEL_FALLBACK_AFTER: Duration = Duration::from_secs(5);
/// Backoff after a hard spawn failure (`CreateFailed` / `ModelInvalid`) before retrying.
pub const SPAWN_FAILURE_BACKOFF: Duration = Duration::from_millis(500);
/// Interval between 5-second `sync_players` counter flushes to `profile.log`.
pub const DIAG_FLUSH_INTERVAL: Duration = Duration::from_secs(5);
/// Minimum interval between jump-edge diagnostic log lines per remote player.
const JUMP_EDGE_LOG_COOLDOWN: Duration = Duration::from_millis(400);
/// Minimum interval between vehicle-lookup-miss diagnostic log lines per remote player.
const VEH_LOOKUP_MISS_LOG_COOLDOWN: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LocalJumpFlagsSnapshot {
    on_foot: bool,
    native_jumping: bool,
    inferred_jumping: bool,
    in_air: bool,
    falling: bool,
    climbing: bool,
    vaulting: bool,
}

impl LocalJumpFlagsSnapshot {
    fn from_local(local: &gottwoapples_game::ped::LocalPedState) -> Self {
        Self {
            on_foot: local.on_foot,
            native_jumping: local.native_jumping,
            inferred_jumping: local.inferred_jumping,
            in_air: local.discrete_flags.contains(DiscreteFlags::IN_AIR),
            falling: local.discrete_flags.contains(DiscreteFlags::FALLING),
            climbing: local.discrete_flags.contains(DiscreteFlags::CLIMBING),
            vaulting: local.discrete_flags.contains(DiscreteFlags::VAULTING),
        }
    }

    const fn any_air_flag(self) -> bool {
        self.native_jumping
            || self.inferred_jumping
            || self.in_air
            || self.falling
            || self.climbing
            || self.vaulting
    }
}

/// Per-5-second diagnostic counters for `sync_players`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerSyncDiag {
    pub states_in: u64,
    pub states_out: u64,
    pub dropped_old: u64,
    pub teleports: u64,
    pub spawns: u64,
    pub despawns: u64,
    pub poses_in: u64,
    pub poses_out: u64,
}

impl PlayerSyncDiag {
    /// Formats a single S5-style `profile.log` line for `sync_players`.
    pub fn format_profile_line(&self, ts_hms: &str, active_peers: usize, live_copies: usize) -> String {
        format!(
            "{ts_hms} | sync_players(5s): states_in {}, states_out {}, dropped_old {}, teleports {}, spawns {}, despawns {}, peers {}, live_copies {}\r\n",
            self.states_in,
            self.states_out,
            self.dropped_old,
            self.teleports,
            self.spawns,
            self.despawns,
            active_peers,
            live_copies,
        )
    }
}

enum CopySlot {
    PendingSpawn {
        first_requested_at: Instant,
        last_failure_at: Option<Instant>,
        last_failure_logged: Option<SpawnError>,
        reason: &'static str,
    },
    Live(CopyHandle),
}

/// Reason a remote copy triggered a full pose + physics + cloth snap reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapResetTrigger {
    /// Incoming `PlayerState` jumped past the teleport discontinuity threshold (`PushOutcome::Jumped`).
    TeleportPacket,
    /// Copy entity diverged past the speed-scaled snap threshold (`err_m > correction_threshold_m`).
    DistanceExceeded,
}

struct RemotePoseState {
    /// Per-remote-player pose ring buffer sampled on the exact same `t_play` clock as `track`.
    track: PoseTrack,
    /// `TaskOnly <-> PoseDriven <-> BlendingOut` mode & 150 ms cross-fade controller.
    mode: PoseModeController,
    /// Network copy slot (`1..32`) allocated in [`PoseHookEngine`] while pose-driven.
    slot: Option<usize>,
    /// Cached humanoid bind-pose & parent-chain model for this copy ped.
    cache: Option<SkeletonCache>,
    /// Deterministic `part0` skeleton fingerprint (`Part0BoneSet::fingerprint_part0`) for same-model matching.
    bone_set_id: u32,
    /// All live `crSkeleton*` aliases registered for this copy (primary + clothing sub-skeletons).
    skel_set: PedSkeletonSet,
    /// Monotonic topology generation incremented whenever `cache` rebuilds.
    topo_gen: u64,
    /// Active physics/ragdoll/collision overrides applied while pose-driven.
    phys: CopyPhysicsOverride,
    /// Pending snap-reset trigger armed on `PushOutcome::Jumped` and consumed on the next tick.
    pending_snap_reset: Option<SnapResetTrigger>,
    /// Last logged [`PoseMode`] to keep mode transition logs one-shot and readable.
    last_mode_logged: PoseMode,
}

impl RemotePoseState {
    fn new() -> Self {
        Self {
            track: PoseTrack::new(),
            mode: PoseModeController::new(),
            slot: None,
            cache: None,
            bone_set_id: 0,
            skel_set: PedSkeletonSet::default(),
            topo_gen: 0,
            phys: CopyPhysicsOverride::default(),
            pending_snap_reset: None,
            last_mode_logged: PoseMode::TaskOnly,
        }
    }

    fn release_slot_only(&mut self, engine: Option<&PoseHookEngine>) {
        if let Some(slot) = self.slot.take()
            && let Some(eng) = engine
        {
            eng.release_network_slot(slot);
        }
    }

    fn restore_physics(
        &mut self,
        entity: u64,
        hidden_for_vehicle: bool,
        gt: &GameThread,
        ped_ctx: &PedContext<'_>,
    ) {
        let _ = self.phys.restore(entity, hidden_for_vehicle, gt, ped_ctx);
    }

    /// Drops immediately to `TaskOnly`, releases any active `PoseHookEngine` slot, clears cached
    /// skeleton/clothing metadata, and resets `PoseTrack` with an optional post-jump timestamp barrier.
    fn reset_for_snap(&mut self, engine: Option<&PoseHookEngine>, min_ts_ms: Option<f64>) {
        self.release_slot_only(engine);
        self.mode.reset();
        self.last_mode_logged = PoseMode::TaskOnly;
        self.track.reset_on_snap_after(min_ts_ms);
        self.cache = None;
        self.bone_set_id = 0;
        self.skel_set = PedSkeletonSet::default();
        self.topo_gen = self.topo_gen.wrapping_add(1).max(1);
    }

    /// Unregisters this copy's slot from [`PoseHookEngine`] (blocking until `in_flight == 0`),
    /// invalidates its cached skeleton pointers, resets mode to `TaskOnly`, and optionally
    /// restores physics/ragdoll/collision state.
    fn unregister_and_invalidate(
        &mut self,
        engine: Option<&PoseHookEngine>,
        entity: u64,
        hidden_for_vehicle: bool,
        gt: Option<&GameThread>,
        ped_ctx: Option<&PedContext<'_>>,
        restore_physics: bool,
    ) {
        self.release_slot_only(engine);
        self.mode.reset();
        self.last_mode_logged = PoseMode::TaskOnly;
        self.cache = None;
        self.bone_set_id = 0;
        self.skel_set = PedSkeletonSet::default();
        if restore_physics
            && let (Some(gt), Some(ped_ctx)) = (gt, ped_ctx)
        {
            self.restore_physics(entity, hidden_for_vehicle, gt, ped_ctx);
        } else {
            self.phys.clear_flags();
        }
    }
}

struct RemotePlayer {
    name: String,
    track: PlayerTrack,
    last_sampled: Option<SampledPlayerState>,
    prev_target: Option<RemotePedTarget>,
    copy: CopySlot,
    hidden_for_vehicle: bool,
    last_seat_try: Option<Instant>,
    last_seat_target: Option<(u64, u8)>,
    /// Vehicle `net_id` this copy was last warped into (`None` when on foot).
    seated_net_id: Option<u32>,
    /// Live `CVehicle*` on which we set this copy as exclusive driver (`0` = none).
    exclusive_driver_veh: u64,
    /// Since when the remote's vehicle copy has been unresolved / not live while they drive.
    seat_lost_since: Option<Instant>,
    /// Since when `!remote_in_vehicle` has held while this copy is still seated in a live vehicle.
    seat_exit_since: Option<Instant>,
    /// Rate-limit timestamp for `[players] jump edge` logs.
    last_jump_edge_log: Option<Instant>,
    /// Rate-limit timestamp for vehicle lookup miss logs while staying seated.
    last_veh_miss_log: Option<Instant>,
    was_remote_dead: bool,
    /// Seamless mid-session model change pre-streaming tracker.
    model_swap: ModelSwapTracker,
    /// Per-copy MetaPed outfit & clothing item sync state machine.
    looks: RemoteLooksController,
    /// Per-copy networked on-foot pose sync state (track, mode, hook slot, skeleton cache).
    pose: RemotePoseState,
}

impl RemotePlayer {
    fn new(name: String, now: Instant) -> Self {
        Self {
            name,
            track: PlayerTrack::new(),
            last_sampled: None,
            prev_target: None,
            copy: CopySlot::PendingSpawn {
                first_requested_at: now,
                last_failure_at: None,
                last_failure_logged: None,
                reason: "first state",
            },
            hidden_for_vehicle: false,
            last_seat_try: None,
            last_seat_target: None,
            seated_net_id: None,
            exclusive_driver_veh: 0,
            seat_lost_since: None,
            seat_exit_since: None,
            last_jump_edge_log: None,
            last_veh_miss_log: None,
            was_remote_dead: false,
            model_swap: ModelSwapTracker::new(),
            looks: RemoteLooksController::new(),
            pose: RemotePoseState::new(),
        }
    }

    #[inline]
    fn live_entity(&self) -> u64 {
        match &self.copy {
            CopySlot::Live(h) if h.is_valid() => h.entity,
            _ => 0,
        }
    }
}

struct PendingDespawn {
    player_id: u16,
    name: String,
    copy: Option<CopyHandle>,
    exclusive_driver_veh: u64,
    reason: &'static str,
}

/// Built-in `players` [`SyncModule`] bridging `mp-net` and `gottwoapples_game::ped`.
pub struct PlayerSyncModule {
    logger: Option<LogHandle>,
    session_active: bool,
    local_player_id: u16,
    negotiated_caps: u32,
    session_epoch: Instant,
    last_tick_now: Option<Instant>,
    frame: u64,

    // Local player reading & send cadence
    local_reader: LocalPlayerReader,
    local_model_hash: u64,
    local_pos: [f32; 3],
    prev_local_pos: Option<[f32; 3]>,
    prev_local_entity: u64,
    local_pose_settle_ticks: u8,
    send_cadence: SendCadence,
    last_local_jump_flags: Option<LocalJumpFlagsSnapshot>,
    local_looks: LocalLooksTracker,
    // Local player networked pose capture & sparse encoder
    local_pose_cache: Option<SkeletonCache>,
    local_pose_bone_set: Option<Part0BoneSet>,
    local_pose_obj_scratch: Vec<BoneTransform>,
    local_pose_valid_scratch: Vec<bool>,
    pose_sender: PoseSender,

    // Remote players, async model book, per-frame order budget, looks queue, and pools
    remotes: HashMap<u16, RemotePlayer>,
    roster_names: HashMap<u16, String>,
    /// Cached `PedLooks` received before a peer's first `PlayerState` creates its `RemotePlayer`.
    pending_looks: HashMap<u16, PedLooksState>,
    /// Cached `PlayerPose` received before a peer's first `PlayerState` creates its `RemotePlayer`.
    pending_poses: HashMap<u16, (u32, PlayerPoseMsg, Instant)>,
    pending_despawns: Vec<PendingDespawn>,
    models: ModelRequestBook,
    looks_queue: MetaPedItemQueue,
    missing_rva_log: MissingRvaLogOnce,
    order_budget: PedOrderBudget,
    pools: WorldPools,
    // Shared lazy pose-hook engine (acquired only when the first pose-driven copy appears)
    pose_engine: Option<Arc<PoseHookEngine>>,
    pose_engine_hook_attempted: bool,
    sampled_pose_scratch: SampledPose,
    decoded_local_pose_scratch: LocalPoseFrame,

    // Game-thread context cached on first live tick so `on_session_end` can despawn cleanly.
    game_thread_id: Option<ThreadId>,
    cached_title_base: u64,
    cached_rvas: Option<RvaTable>,

    // Per-5-second diagnostics
    diag: PlayerSyncDiag,
    last_flushed_diag: PlayerSyncDiag,
    diag_window_start: Option<Instant>,
}

impl PlayerSyncModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self {
            logger,
            session_active: false,
            local_player_id: 0,
            negotiated_caps: 0,
            session_epoch: Instant::now(),
            last_tick_now: None,
            frame: 0,
            local_reader: LocalPlayerReader::new(),
            local_model_hash: 0,
            local_pos: [0.0; 3],
            prev_local_pos: None,
            prev_local_entity: 0,
            local_pose_settle_ticks: 0,
            send_cadence: SendCadence::new(DEFAULT_PLAYER_TICK_HZ),
            last_local_jump_flags: None,
            local_looks: LocalLooksTracker::default(),
            local_pose_cache: None,
            local_pose_bone_set: None,
            local_pose_obj_scratch: Vec::new(),
            local_pose_valid_scratch: Vec::new(),
            pose_sender: PoseSender::new(),
            remotes: HashMap::new(),
            roster_names: HashMap::new(),
            pending_looks: HashMap::new(),
            pending_poses: HashMap::new(),
            pending_despawns: Vec::new(),
            models: ModelRequestBook::default(),
            looks_queue: MetaPedItemQueue::default(),
            missing_rva_log: MissingRvaLogOnce::new(),
            order_budget: PedOrderBudget::default(),
            pools: WorldPools::new(),
            pose_engine: None,
            pose_engine_hook_attempted: false,
            sampled_pose_scratch: SampledPose::default(),
            decoded_local_pose_scratch: LocalPoseFrame::default(),
            game_thread_id: None,
            cached_title_base: 0,
            cached_rvas: None,
            diag: PlayerSyncDiag::default(),
            last_flushed_diag: PlayerSyncDiag::default(),
            diag_window_start: None,
        }
    }

    /// Number of currently tracked remote players.
    #[inline]
    pub fn remote_player_count(&self) -> usize {
        self.remotes.len()
    }

    /// Number of remote players currently holding a live spawned copy handle.
    pub fn live_copy_count(&self) -> usize {
        self.remotes
            .values()
            .filter(|r| matches!(r.copy, CopySlot::Live(ref h) if h.is_valid()))
            .count()
    }

    /// Returns the newest accepted raw [`PlayerState`] for `player_id`, if any.
    pub fn remote_latest_state(&self, player_id: u16) -> Option<PlayerState> {
        self.remotes
            .get(&player_id)
            .and_then(|r| r.track.latest().copied())
    }

    /// Returns the most recently sampled interpolated target for `player_id` (updated in `on_tick`).
    pub fn remote_sampled_target(&self, player_id: u16) -> Option<SampledPlayerState> {
        self.remotes.get(&player_id).and_then(|r| r.last_sampled)
    }

    /// Returns the latest received [`PedLooksState`] for `player_id`, if any.
    pub fn remote_looks(&self, player_id: u16) -> Option<&PedLooksState> {
        self.remotes
            .get(&player_id)
            .and_then(|r| r.looks.desired())
            .or_else(|| self.pending_looks.get(&player_id))
    }

    /// Returns the current [`PoseMode`] of `player_id`, if tracked.
    pub fn remote_pose_mode(&self, player_id: u16) -> Option<PoseMode> {
        self.remotes.get(&player_id).map(|r| r.pose.mode.mode())
    }

    /// Returns the current pose blend weight (`0.0..=1.0`) of `player_id`, if tracked.
    pub fn remote_pose_blend_weight(&self, player_id: u16) -> Option<f32> {
        self.remotes
            .get(&player_id)
            .map(|r| r.pose.mode.blend_weight())
    }

    /// Returns the active [`PoseHookEngine`] copy slot allocated to `player_id`, if any.
    pub fn remote_pose_slot(&self, player_id: u16) -> Option<usize> {
        self.remotes.get(&player_id).and_then(|r| r.pose.slot)
    }

    /// Number of remote copies currently driven by networked pose sync (`PoseDriven` or
    /// `BlendingOut`).
    pub fn active_pose_driven_copies(&self) -> u32 {
        self.remotes
            .values()
            .filter(|r| r.pose.mode.mode() != PoseMode::TaskOnly && r.pose.mode.blend_weight() > 0.0)
            .count() as u32
    }

    /// Returns `true` when this module has attached to a [`PoseHookEngine`] (i.e. hooks were
    /// lazily installed for at least one pose-driven copy, or a test engine was injected).
    #[inline]
    pub fn pose_engine_attached(&self) -> bool {
        self.pose_engine.is_some()
    }

    /// Injects an isolated [`PoseHookEngine`] for headless unit tests without installing
    /// process-wide `HookHub` stubs.
    pub fn set_test_pose_engine(&mut self, engine: Arc<PoseHookEngine>) {
        self.pose_engine = Some(engine);
        self.pose_engine_hook_attempted = true;
    }

    /// Current active 5-second window counters.
    #[inline]
    pub const fn diag(&self) -> PlayerSyncDiag {
        self.diag
    }

    /// Counters from the most recently flushed 5-second profiler window.
    #[inline]
    pub const fn last_flushed_diag(&self) -> PlayerSyncDiag {
        self.last_flushed_diag
    }

    #[inline]
    fn current_rx_time(&self) -> Instant {
        let wall = Instant::now();
        self.last_tick_now.map_or(wall, |t| t.max(wall))
    }

    #[inline]
    fn local_ms_of(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.session_epoch)
            .as_secs_f64()
            * 1000.0
    }

    fn log_info(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
            log.info(msg);
        }
    }

    fn player_display_name(&self, player_id: u16) -> String {
        self.roster_names
            .get(&player_id)
            .cloned()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Player #{player_id}"))
    }

    fn remove_remote_player(&mut self, player_id: u16, reason: &'static str, ctx_logger: Option<&LogHandle>) {
        with_world(|w| {
            w.player_copies.remove(&player_id);
            w.player_positions.remove(&player_id);
        });
        self.pending_looks.remove(&player_id);
        self.pending_poses.remove(&player_id);
        let Some(mut remote) = self.remotes.remove(&player_id) else {
            return;
        };
        // Unregister any active `PoseHookEngine` slot (blocking until `in_flight == 0`) BEFORE
        // the copy ped can be queued for despawn.
        let entity = remote.live_entity();
        remote.pose.unregister_and_invalidate(
            self.pose_engine.as_deref(),
            entity,
            remote.hidden_for_vehicle,
            None,
            None,
            false,
        );
        if entity != 0 {
            self.looks_queue.cancel_ped(entity);
        }
        let copy = match remote.copy {
            CopySlot::Live(h) => Some(h),
            CopySlot::PendingSpawn { .. } => None,
        };
        self.diag.despawns = self.diag.despawns.saturating_add(1);
        self.log_info(
            ctx_logger,
            format!(
                "[players] despawned copy {entity:#x} for '{}' (#{player_id}) ({reason})",
                remote.name
            ),
        );
        self.pending_despawns.push(PendingDespawn {
            player_id,
            name: remote.name,
            copy,
            exclusive_driver_veh: remote.exclusive_driver_veh,
            reason,
        });
    }

    fn drain_pending_despawns(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        ctx_logger: Option<&LogHandle>,
    ) {
        if self.pending_despawns.is_empty() {
            return;
        }
        let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
        let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
        let ped_ctx = PedContext::new(base, rvas, ped_slab, veh_slab);
        let items = std::mem::take(&mut self.pending_despawns);
        for mut item in items {
            if item.exclusive_driver_veh != 0 && is_vehicle_live(veh_slab, item.exclusive_driver_veh)
            {
                let _ = clear_vehicle_exclusive_drivers(
                    gt,
                    base,
                    rvas,
                    veh_slab,
                    item.exclusive_driver_veh,
                );
            }
            if let Some(ref mut handle) = item.copy {
                let outcome = despawn_player_copy(gt, &ped_ctx, handle);
                self.log_info(
                    ctx_logger,
                    format!(
                        "[players] finished ped despawn for '{}' (#{}): {outcome:?} ({})",
                        item.name, item.player_id, item.reason
                    ),
                );
            }
        }
    }

    fn flush_diag_if_due(&mut self, now: Instant, ctx_logger: Option<&LogHandle>) {
        let start = *self.diag_window_start.get_or_insert(now);
        if now.saturating_duration_since(start) < DIAG_FLUSH_INTERVAL {
            return;
        }
        let line = self.diag.format_profile_line(
            &format_local_hms(),
            self.remotes.len(),
            self.live_copy_count(),
        );
        if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
            log.profile(line);
        }
        self.last_flushed_diag = self.diag;
        self.diag = PlayerSyncDiag::default();
        self.diag_window_start = Some(now);
    }
}

/// The entity a remote player's `vehicle_net_id` refers to in our game: a vehicle copy, or our
/// own vehicle when the remote is a passenger in the car we are driving (our car has no copy
/// here, so without this their passenger copy could never be seated and stayed hidden).
fn resolve_seat_vehicle(w: &crate::sync::world::SyncWorld, net_id: u32) -> Option<u64> {
    if net_id == 0 {
        return None;
    }
    w.vehicle_entity(net_id).or_else(|| {
        (w.local_vehicle.map(|(id, _)| id) == Some(net_id) && w.local_vehicle_entity != 0)
            .then_some(w.local_vehicle_entity)
    })
}

#[cfg(test)]
mod seat_vehicle_tests {
    use super::resolve_seat_vehicle;
    use crate::sync::world::{SyncWorld, VehicleCopy};

    #[test]
    fn passenger_in_our_car_resolves_to_our_vehicle() {
        let mut w = SyncWorld::default();
        w.local_vehicle = Some((0x10001, 0));
        w.local_vehicle_entity = 0x2000_0100;
        w.vehicle_copies.insert(0x20001, VehicleCopy { entity: 0x2000_0200, owner_id: 2, model: 1 });
        assert_eq!(resolve_seat_vehicle(&w, 0x10001), Some(0x2000_0100), "our own car");
        assert_eq!(resolve_seat_vehicle(&w, 0x20001), Some(0x2000_0200), "a remote car copy");
        assert_eq!(resolve_seat_vehicle(&w, 0x30001), None, "unknown car");
        assert_eq!(resolve_seat_vehicle(&w, 0), None, "on foot");
        w.local_vehicle_entity = 0;
        assert_eq!(resolve_seat_vehicle(&w, 0x10001), None, "no entity known yet");
    }
}

impl SyncModule for PlayerSyncModule {
    fn name(&self) -> &'static str {
        "players"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, info: &SessionStartInfo) {
        let now = Instant::now();
        self.session_active = true;
        self.local_player_id = info.local_player_id;
        self.negotiated_caps = info.negotiated_caps;
        self.session_epoch = now;
        self.last_tick_now = Some(now);
        self.frame = 0;
        self.local_reader.invalidate();
        self.prev_local_pos = None;
        self.prev_local_entity = 0;
        self.local_pose_settle_ticks = 0;
        self.send_cadence.reset(info.player_tick_hz);
        self.last_local_jump_flags = None;
        self.local_looks.reset();
        self.prev_local_pos = None;
        self.prev_local_entity = 0;
        self.local_pose_settle_ticks = 0;
        self.local_pose_cache = None;
        self.local_pose_bone_set = None;
        self.pose_sender.reset();
        let old_ids: Vec<u16> = self.remotes.keys().copied().collect();
        for id in old_ids {
            if let Some(mut r) = self.remotes.remove(&id) {
                let ent = r.live_entity();
                r.pose.unregister_and_invalidate(
                    self.pose_engine.as_deref(),
                    ent,
                    r.hidden_for_vehicle,
                    None,
                    None,
                    false,
                );
            }
        }
        self.roster_names.clear();
        self.pending_looks.clear();
        self.pending_poses.clear();
        self.pending_despawns.clear();
        self.looks_queue.clear();
        self.pose_engine_hook_attempted = false;
        self.diag = PlayerSyncDiag::default();
        self.last_flushed_diag = PlayerSyncDiag::default();
        self.diag_window_start = Some(now);
        with_world(|w| {
            w.player_copies.clear();
            w.player_positions.clear();
        });
        self.log_info(
            None,
            format!(
                "[players] session started (local_id={}, tick_hz={})",
                info.local_player_id, info.player_tick_hz
            ),
        );
    }

    fn on_session_end(&mut self, reason: &str) {
        if !self.session_active && self.remotes.is_empty() && self.pending_despawns.is_empty() {
            with_world(|w| {
                w.player_copies.clear();
                w.player_positions.clear();
            });
            return;
        }
        self.session_active = false;
        self.local_reader.invalidate();

        let ids: Vec<u16> = self.remotes.keys().copied().collect();
        for id in ids {
            self.remove_remote_player(id, "session ended", None);
        }
        with_world(|w| {
            w.player_copies.clear();
            w.player_positions.clear();
        });

        // If we are on the same game thread that ran `on_tick`, tear down live engine entities
        // and streaming requests immediately so nothing lingers in single-player.
        let on_game_thread = self.game_thread_id == Some(std::thread::current().id())
            && self.cached_title_base != 0;
        if on_game_thread
            && let Some(rvas) = self.cached_rvas.clone()
        {
            let base = self.cached_title_base;
            // SAFETY: `self.game_thread_id` was recorded inside `on_tick` with `game: Some(&GameThread)`
            // and matches the current thread (`SessionDriver` is single-owner on `MainTick`).
            let gt = unsafe { GameThread::assert_current_thread() };
            self.pools.refresh_frame(base, &rvas);
            self.drain_pending_despawns(&gt, base, &rvas, None);
            let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
            let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
            let ped_ctx = PedContext::new(base, &rvas, ped_slab, veh_slab);
            let _ = release_all_model_requests(&gt, &ped_ctx, &mut self.models);
        } else {
            self.pending_despawns.clear();
        }

        self.roster_names.clear();
        self.pending_looks.clear();
        self.pending_poses.clear();
        self.looks_queue.clear();
        self.local_looks.reset();
        self.prev_local_pos = None;
        self.prev_local_entity = 0;
        self.local_pose_settle_ticks = 0;
        self.local_pose_cache = None;
        self.local_pose_bone_set = None;
        self.pose_sender.reset();
        self.pose_engine = None;
        self.pose_engine_hook_attempted = false;
        self.local_player_id = 0;
        self.negotiated_caps = 0;
        self.last_tick_now = None;
        self.last_local_jump_flags = None;
        self.log_info(None, format!("[players] session ended: {reason}"));
    }

    fn on_roster_change(&mut self, change: &RosterChange, roster: &[RosterPlayer]) {
        for p in roster {
            if p.id != 0 {
                self.roster_names.insert(p.id, p.name.clone());
                if let Some(remote) = self.remotes.get_mut(&p.id)
                    && !p.name.is_empty()
                {
                    remote.name = p.name.clone();
                }
            }
        }
        match change {
            RosterChange::Joined { player_id, name } => {
                if *player_id != 0 {
                    self.roster_names.insert(*player_id, name.clone());
                    if let Some(remote) = self.remotes.get_mut(player_id)
                        && !name.is_empty()
                    {
                        remote.name = name.clone();
                    }
                    if *player_id != self.local_player_id
                        && (self.negotiated_caps & caps::PED_LOOKS) != 0
                    {
                        let rx_at = self.current_rx_time();
                        self.local_looks.on_newcomer_joined(rx_at);
                    }
                }
            }
            RosterChange::Left {
                player_id, reason, ..
            } => {
                self.roster_names.remove(player_id);
                let label = match reason {
                    gottwoapples_mp_proto::ByeReason::Timeout => "roster timeout",
                    gottwoapples_mp_proto::ByeReason::Kicked => "player kicked",
                    _ => "player left",
                };
                self.remove_remote_player(*player_id, label, None);
            }
            RosterChange::Synced => {}
        }
    }

    fn on_message(&mut self, msg: &InboundMsg) {
        if !self.session_active {
            return;
        }
        match msg {
            InboundMsg::ReliableEvent(ev) => {
                if let EventPayload::PedLooks(looks) = &ev.payload {
                    let sender_id = ev.sender_id;
                    if sender_id == 0 || sender_id == self.local_player_id {
                        return;
                    }
                    if let Some(remote) = self.remotes.get_mut(&sender_id) {
                        let _ = remote.looks.on_received(looks.clone());
                    } else {
                        let should_store = self
                            .pending_looks
                            .get(&sender_id)
                            .is_none_or(|prev| looks.version >= prev.version);
                        if should_store {
                            self.pending_looks.insert(sender_id, looks.clone());
                        }
                    }
                }
                return;
            }
            InboundMsg::PlayerPose {
                timestamp_ms,
                msg,
                ..
            } => {
                if !live_pose_sync()
                    || (self.negotiated_caps & caps::PED_POSE) == 0
                    || msg.player_id == 0
                    || msg.player_id == self.local_player_id
                {
                    return;
                }
                let rx_at = self.current_rx_time();
                let player_id = msg.player_id;
                if let Some(remote) = self.remotes.get_mut(&player_id) {
                    let anchor = remote.track.timestamp_anchor();
                    if remote.pose.track.push(*timestamp_ms, msg, rx_at, anchor)
                        == PosePushOutcome::Added
                    {
                        self.diag.poses_in = self.diag.poses_in.saturating_add(1);
                    }
                } else {
                    self.pending_poses
                        .insert(player_id, (*timestamp_ms, msg.clone(), rx_at));
                }
                return;
            }
            InboundMsg::PlayerState { .. } => {}
            _ => return,
        }
        let InboundMsg::PlayerState {
            seq,
            timestamp_ms,
            msg,
        } = msg
        else {
            return;
        };
        if msg.player_id == 0
            || msg.player_id == self.local_player_id
            || !msg.state.is_valid()
        {
            return;
        }

        let rx_at = self.current_rx_time();
        let local_now_ms = self.local_ms_of(rx_at);
        let player_id = msg.player_id;
        let is_new = !self.remotes.contains_key(&player_id);
        let display_name = if is_new {
            Some(self.player_display_name(player_id))
        } else {
            None
        };
        let cached_looks = if is_new {
            self.pending_looks.remove(&player_id)
        } else {
            None
        };
        let cached_pose = if is_new {
            self.pending_poses.remove(&player_id)
        } else {
            None
        };

        let remote = self.remotes.entry(player_id).or_insert_with(|| {
            let mut r = RemotePlayer::new(
                display_name.unwrap_or_else(|| format!("Player #{player_id}")),
                rx_at,
            );
            if let Some(looks) = cached_looks {
                let _ = r.looks.on_received(looks);
            }
            r
        });

        match remote
            .track
            .push(*seq, *timestamp_ms, msg.state, local_now_ms, rx_at)
        {
            PushOutcome::Added => {
                self.diag.states_in = self.diag.states_in.saturating_add(1);
                if let Some((pose_ts_ms, pose_msg, pose_rx_at)) = cached_pose {
                    let anchor = remote.track.timestamp_anchor();
                    if remote
                        .pose
                        .track
                        .push(pose_ts_ms, &pose_msg, pose_rx_at, anchor)
                        == PosePushOutcome::Added
                    {
                        self.diag.poses_in = self.diag.poses_in.saturating_add(1);
                    }
                }
                let marker_pos = remote_pos_from_state(&msg.state);
                with_world(|w| {
                    if is_new {
                        w.player_copies
                            .entry(player_id)
                            .or_insert(PlayerCopy { entity: 0 });
                    }
                    w.player_positions.insert(player_id, marker_pos);
                });
            }
            PushOutcome::Jumped => {
                self.diag.states_in = self.diag.states_in.saturating_add(1);
                // Incoming PlayerState jumped past the teleport threshold: immediately drop to
                // TaskOnly, release the skinning slot, clear cached skeleton/clothing metadata,
                // and arm a post-jump timestamp + keyframe barrier on PoseTrack so no pre-jump
                // pose or delta can ever be interpolated across the jump.
                let jump_ts_ms = remote.track.latest_unwrapped_ts_ms();
                remote
                    .pose
                    .reset_for_snap(self.pose_engine.as_deref(), jump_ts_ms);
                remote.pose.pending_snap_reset = Some(SnapResetTrigger::TeleportPacket);
                let marker_pos = remote_pos_from_state(&msg.state);
                with_world(|w| {
                    if is_new {
                        w.player_copies
                            .entry(player_id)
                            .or_insert(PlayerCopy { entity: 0 });
                    }
                    w.player_positions.insert(player_id, marker_pos);
                });
            }
            PushOutcome::DroppedOld => {
                self.diag.dropped_old = self.diag.dropped_old.saturating_add(1);
                if is_new {
                    self.remotes.remove(&player_id);
                }
            }
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if !self.session_active {
            return;
        }
        self.frame = self.frame.saturating_add(1);
        self.last_tick_now = Some(ctx.now);
        let local_now_ms = self.local_ms_of(ctx.now);
        let mut pose_sync_us_total: u64 = 0;

        // Cache game-thread identity + RVAs once so `on_session_end` can safely tear down.
        if ctx.game.is_some() && ctx.title_base != 0 {
            self.game_thread_id = Some(std::thread::current().id());
            if self.cached_title_base != ctx.title_base || self.cached_rvas.is_none() {
                self.cached_title_base = ctx.title_base;
                self.cached_rvas = Some(ctx.rvas.clone());
            }
            self.pools.refresh_frame(ctx.title_base, ctx.rvas);
        }

        // 1. Drain any pending despawns first (WorkPriority::Despawn = 0).
        if let Some(gt) = ctx.game
            && ctx.title_base != 0
        {
            self.drain_pending_despawns(gt, ctx.title_base, ctx.rvas, ctx.logger);
        } else {
            self.pending_despawns.clear();
        }

        // 2. Read and send local player state at 30 Hz on change (>= 5 Hz idle).
        if let Some(gt) = ctx.game
            && ctx.title_base != 0
        {
            let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
            let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
            let ped_ctx = PedContext::new(ctx.title_base, ctx.rvas, ped_slab, veh_slab);
            if let Some(local) = self.local_reader.read(gt, &ped_ctx) {
                let local_jumped = self
                    .prev_local_pos
                    .is_some_and(|prev| is_local_teleport_jump(prev, local.pos, local.vel))
                    || (self.prev_local_entity != 0 && self.prev_local_entity != local.entity);
                if local_jumped {
                    let jump_m = self.prev_local_pos.map_or(0.0, |p| dist_3d(p, local.pos));
                    self.pose_sender.reset_stream_baseline();
                    self.local_pose_cache = None;
                    self.local_pose_bone_set = None;
                    // Skip capturing/sending on the exact teleport tick so RAGE runs a post-warp
                    // skeleton update before we emit the fresh post-teleport KEYFRAME.
                    self.local_pose_settle_ticks = 1;
                    self.log_info(
                        ctx.logger,
                        format!(
                            "[players] local teleport detected (jump={jump_m:.2}m): reset pose_sender baseline for fresh keyframe"
                        ),
                    );
                }
                self.prev_local_pos = Some(local.pos);
                self.prev_local_entity = local.entity;
                self.local_pos = local.pos;
                if local.model_hash != 0 {
                    if self.local_model_hash != 0 && local.model_hash != self.local_model_hash {
                        self.local_looks.trigger_immediate_poll(ctx.now);
                        self.local_pose_cache = None;
                        self.local_pose_bone_set = None;
                        self.pose_sender.reset();
                    }
                    self.local_model_hash = local.model_hash;
                }
                let jump_snap = LocalJumpFlagsSnapshot::from_local(&local);
                let log_jump_change = match self.last_local_jump_flags {
                    Some(prev) => prev != jump_snap && (prev.any_air_flag() || jump_snap.any_air_flag()),
                    None => jump_snap.any_air_flag(),
                };
                self.last_local_jump_flags = Some(jump_snap);
                if log_jump_change {
                    self.log_info(
                        ctx.logger,
                        format!(
                            "[players] local jump flags: on_foot={} native_jump={} inferred_jump={} in_air={} falling={} climb={} vault={} state={:?} speed={:.2} vz={:.2} mbr={:.2}",
                            jump_snap.on_foot,
                            jump_snap.native_jumping,
                            jump_snap.inferred_jumping,
                            jump_snap.in_air,
                            jump_snap.falling,
                            jump_snap.climbing,
                            jump_snap.vaulting,
                            local.state_id,
                            speed_xy(local.vel),
                            local.vel[2],
                            local.move_blend_ratio,
                        ),
                    );
                }
                let world_local_veh = with_world(|w| w.local_vehicle);
                let out_state = build_outbound_player_state(&local, world_local_veh);
                if self.send_cadence.should_send(ctx.now, &out_state) {
                    let _ = ctx.outbound.send_player_state(out_state);
                    self.send_cadence.mark_sent(ctx.now, out_state);
                    self.diag.states_out = self.diag.states_out.saturating_add(1);
                }

                // 2b. Poll local MetaPed looks (~500 ms, debounced) and send on join / change / newcomer.
                if (self.negotiated_caps & caps::PED_LOOKS) != 0 && !ctx.budget.overrun() {
                    if let Some(resend) = self.local_looks.take_newcomer_resend(ctx.now) {
                        if ctx
                            .outbound
                            .send_reliable_event(EventPayload::PedLooks(resend.clone()))
                        {
                            self.log_info(
                                ctx.logger,
                                format!(
                                    "[players] looks sent v{}: outfit={:#x} items={} (newcomer)",
                                    resend.version,
                                    resend.outfit_hash,
                                    resend.items.len()
                                ),
                            );
                        }
                    } else if self.local_looks.poll_due(ctx.now) {
                        if let Some(missing_key) = check_read_rvas(ctx.rvas) {
                            if self.missing_rva_log.should_log(missing_key) {
                                self.log_info(
                                    ctx.logger,
                                    format!(
                                        "[players] looks read skipped: missing rvas key '{missing_key}'"
                                    ),
                                );
                            }
                        } else if let Some(reading) = read_ped_looks(gt, &ped_ctx, local.entity)
                            && let Some(wire) = self.local_looks.observe(ctx.now, &reading)
                            && ctx
                                .outbound
                                .send_reliable_event(EventPayload::PedLooks(wire.clone()))
                        {
                            self.log_info(
                                ctx.logger,
                                format!(
                                    "[players] looks sent v{}: outfit={:#x} items={}",
                                    wire.version,
                                    wire.outfit_hash,
                                    wire.items.len()
                                ),
                            );
                        }
                    }
                }

                // 2c. Networked on-foot pose capture & send (30 Hz moving / ~10 Hz idle, sparse part0).
                if live_pose_sync()
                    && (self.negotiated_caps & caps::PED_POSE) != 0
                    && !ctx.budget.overrun()
                {
                    let local_dead = out_state.has_flag(pflag::DEAD)
                        || out_state.state_id == PlayerDiscreteState::Dead;
                    if is_vehicle_pose_blocked(&out_state) || local_dead {
                        self.pose_sender.reset_stream_baseline();
                    } else if self.local_pose_settle_ticks > 0 {
                        self.local_pose_settle_ticks -= 1;
                    } else if self.local_model_hash != 0 && self.pose_sender.capture_due(ctx.now) {
                        let t_pose_tx = Instant::now();
                        let chain = resolve_ped_skeleton_chain(
                            gt,
                            ctx.title_base,
                            ctx.rvas,
                            local.entity,
                        );
                        if chain.is_valid() {
                            let need_rebuild = match self.local_pose_cache.as_mut() {
                                Some(cache) => match refresh_skeleton_cache(
                                    cache,
                                    chain.skel,
                                    self.local_model_hash,
                                ) {
                                    SkeletonRefresh::Unchanged => false,
                                    SkeletonRefresh::ClothingUpdated => false,
                                    SkeletonRefresh::RebuildRequired => true,
                                },
                                None => true,
                            };
                            if need_rebuild {
                                self.local_pose_cache = build_skeleton_cache(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    chain.skel,
                                    self.local_model_hash,
                                );
                                self.local_pose_bone_set = self
                                    .local_pose_cache
                                    .as_ref()
                                    .map(|c| Part0BoneSet::from_bind(&c.bind));
                            }
                            if let (Some(cache), Some(bone_set)) = (
                                self.local_pose_cache.as_ref(),
                                self.local_pose_bone_set.as_ref(),
                            ) && cache.bind.mapped_core_count >= 10
                                && read_selected_object_transforms(
                                    &cache.header,
                                    &bone_set.bone_indices,
                                    &mut self.local_pose_obj_scratch,
                                    &mut self.local_pose_valid_scratch,
                                ) > 0
                            {
                                let root_tilt = read_matrix_veh(local.entity as usize, ctx.rvas)
                                    .map_or([0.0, 0.0, 0.0, 1.0], |tf| {
                                        entity_tilt_quat(tf.right, tf.forward, tf.up)
                                    });
                                let sender_ts_ms = (local_now_ms as u64) as u32;
                                let is_moving = is_locomotion_active(&out_state);
                                let is_ragdoll = out_state.has_flag(pflag::RAGDOLL)
                                    || out_state.state_id == PlayerDiscreteState::Ragdoll;
                                if let Some(pose_msg) = self
                                    .pose_sender
                                    .try_build_from_object_transforms(
                                        ctx.now,
                                        sender_ts_ms,
                                        self.local_model_hash,
                                        is_moving,
                                        is_ragdoll,
                                        &cache.bind,
                                        bone_set,
                                        &self.local_pose_obj_scratch,
                                        &self.local_pose_valid_scratch,
                                        root_tilt,
                                    )
                                    && ctx.outbound.send_player_pose(pose_msg)
                                {
                                    self.diag.poses_out = self.diag.poses_out.saturating_add(1);
                                }
                            }
                        }
                        pose_sync_us_total =
                            pose_sync_us_total.saturating_add(t_pose_tx.elapsed().as_micros() as u64);
                    }
                } else {
                    self.pose_sender.reset_stream_baseline();
                }
            }
        }

        // 3. Expire timed-out remote players (8 s without states).
        let timed_out_ids: Vec<u16> = self
            .remotes
            .iter()
            .filter_map(|(&id, r)| {
                let last_rx = r.track.last_rx_at()?;
                (ctx.now.saturating_duration_since(last_rx) >= REMOTE_PLAYER_TIMEOUT)
                    .then_some(id)
            })
            .collect();
        for id in timed_out_ids {
            self.remove_remote_player(id, "timeout (8s without states)", ctx.logger);
        }
        if let Some(gt) = ctx.game
            && ctx.title_base != 0
        {
            self.drain_pending_despawns(gt, ctx.title_base, ctx.rvas, ctx.logger);
        } else {
            self.pending_despawns.clear();
        }

        // 4. Reap async ped model streaming requests and advance MetaPed item streaming once per frame.
        if let Some(gt) = ctx.game
            && ctx.title_base != 0
        {
            let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
            let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
            let ped_ctx = PedContext::new(ctx.title_base, ctx.rvas, ped_slab, veh_slab);
            let _ = reap_model_requests(gt, &ped_ctx, &mut self.models, local_now_ms);
            if !self.looks_queue.is_empty() && !ctx.budget.overrun() {
                // Unregister any pose-driven copy whose MetaPed wardrobe is about to be mutated
                // so clothing sub-skeleton rebuilds never race `skin_mtx_*` hooks.
                for remote in self.remotes.values_mut() {
                    let ent = remote.live_entity();
                    if ent != 0 && self.looks_queue.has_pending_for(ent) {
                        remote.pose.unregister_and_invalidate(
                            self.pose_engine.as_deref(),
                            ent,
                            remote.hidden_for_vehicle,
                            Some(gt),
                            Some(&ped_ctx),
                            true,
                        );
                    }
                }
                let _ = step_metaped_item_queue(gt, &ped_ctx, &mut self.looks_queue, self.frame);
            }
        }

        // 5. Sort friends closest-first (friends always served first, deterministic tie-break).
        let local_pos = self.local_pos;
        let mut order: Vec<(u16, f32)> = self
            .remotes
            .iter()
            .map(|(&id, r)| {
                let d = r
                    .track
                    .latest()
                    .map_or(f32::MAX, |s| dist_3d(local_pos, s.pos));
                (id, d)
            })
            .collect();
        order.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

        self.order_budget.begin_frame(self.frame);
        let mut spawned_this_frame = false;

        // 6. Advance each remote player's track, copy lifecycle, vehicle seat, and on-foot motion.
        for (player_id, _) in order {
            if ctx.budget.overrun() {
                ctx.budget.record_deferred();
                break;
            }

            let sampled = {
                let Some(remote) = self.remotes.get_mut(&player_id) else {
                    continue;
                };
                let Some(s) = remote.track.sample(local_now_ms) else {
                    continue;
                };
                remote.last_sampled = Some(s);
                s
            };
            with_world(|w| {
                w.player_positions
                    .insert(player_id, remote_pos_from_state(&sampled.state));
            });

            let Some(gt) = ctx.game else {
                // Headless tick (no game thread): keep `PoseTrack` + `PoseModeController` in sync
                // on the exact `t_play` clock without installing any `HookHub` stubs.
                if let Some(remote) = self.remotes.get_mut(&player_id) {
                    if remote.pose.pending_snap_reset.take().is_some() {
                        // Drop immediately to TaskOnly on the snap tick itself (no blend through
                        // the jump); fresh post-jump keyframes re-enter PoseDriven on subsequent ticks.
                        remote.pose.mode.reset();
                        remote.pose.last_mode_logged = PoseMode::TaskOnly;
                        continue;
                    }
                    let pose_sync_enabled =
                        live_pose_sync() && (self.negotiated_caps & caps::PED_POSE) != 0;
                    let vehicle_blocked = is_vehicle_pose_blocked(&sampled.state);
                    let remote_is_dead = sampled.state.has_flag(pflag::DEAD)
                        || sampled.state.state_id == PlayerDiscreteState::Dead;
                    let has_valid_pose = !remote.pose.track.is_empty()
                        && remote
                            .pose
                            .track
                            .sample_into(sampled.at_ms, &mut self.sampled_pose_scratch)
                        && !self.sampled_pose_scratch.is_seated()
                        && !self.sampled_pose_scratch.bones.is_empty();
                    let _ = remote.pose.mode.step(PoseModeInput {
                        pose_sync_enabled,
                        vehicle_blocked,
                        remote_is_dead,
                        has_valid_pose,
                        pose_age_ms: remote.pose.track.age_ms(ctx.now),
                        dt_ms: ctx.dt_secs * 1000.0,
                    });
                }
                continue;
            };
            if ctx.title_base == 0 {
                continue;
            }

            let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);
            let veh_slab = self.pools.vehicles.as_ref().map(|v| &v.slab);
            let ped_ctx = PedContext::new(ctx.title_base, ctx.rvas, ped_slab, veh_slab);

            let remote_is_dead = sampled.state.has_flag(pflag::DEAD)
                || sampled.state.state_id == PlayerDiscreteState::Dead;

            // 6a. Check if existing live copy vanished, died locally, needs respawn on revive,
            //     or needs a seamless mid-session model swap.
            let mut just_spawned = false;
            let mut just_spawned_with_outfit = false;
            let mut preserved_seat_veh: Option<(u64, u8)> = None;

            let respawn_reason: Option<&'static str> = {
                let remote = self.remotes.get(&player_id).unwrap();
                match &remote.copy {
                    CopySlot::Live(copy) => {
                        if !copy.is_live(ped_slab) {
                            Some("copy vanished from ped pool")
                        } else if remote.was_remote_dead && !remote_is_dead {
                            Some("remote player revived")
                        } else if !remote_is_dead
                            && is_copy_ped_dead(
                                gt,
                                ctx.title_base,
                                ctx.rvas,
                                copy.entity,
                                copy.entity_id,
                            )
                        {
                            Some("copy died locally")
                        } else {
                            None
                        }
                    }
                    CopySlot::PendingSpawn { .. } => None,
                }
            };

            if let Some(reason) = respawn_reason {
                let (old_entity, name, old_copy, old_excl_veh) = {
                    let remote = self.remotes.get_mut(&player_id).unwrap();
                    let old_entity = remote.live_entity();
                    // Unregister pose hook slot (waits for `in_flight == 0`) BEFORE despawn.
                    remote.pose.unregister_and_invalidate(
                        self.pose_engine.as_deref(),
                        old_entity,
                        remote.hidden_for_vehicle,
                        Some(gt),
                        Some(&ped_ctx),
                        false,
                    );
                    let old_excl_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                    let old_slot = std::mem::replace(
                        &mut remote.copy,
                        CopySlot::PendingSpawn {
                            first_requested_at: ctx.now,
                            last_failure_at: None,
                            last_failure_logged: None,
                            reason,
                        },
                    );
                    remote.prev_target = None;
                    remote.hidden_for_vehicle = false;
                    remote.last_seat_try = None;
                    remote.last_seat_target = None;
                    remote.seated_net_id = None;
                    remote.seat_lost_since = None;
                    remote.seat_exit_since = None;
                    remote.model_swap.reset();
                    remote.looks.on_copy_replaced();
                    let old_copy = match old_slot {
                        CopySlot::Live(h) => Some(h),
                        CopySlot::PendingSpawn { .. } => None,
                    };
                    (old_entity, remote.name.clone(), old_copy, old_excl_veh)
                };
                if old_excl_veh != 0 && is_vehicle_live(veh_slab, old_excl_veh) {
                    let _ = clear_vehicle_exclusive_drivers(
                        gt,
                        ctx.title_base,
                        ctx.rvas,
                        veh_slab,
                        old_excl_veh,
                    );
                }
                if old_entity != 0 {
                    self.looks_queue.cancel_ped(old_entity);
                }
                if let Some(mut old_h) = old_copy {
                    let _ = despawn_player_copy(gt, &ped_ctx, &mut old_h);
                }
                with_world(|w| {
                    w.player_copies.insert(player_id, PlayerCopy { entity: 0 });
                });
                self.diag.despawns = self.diag.despawns.saturating_add(1);
                self.log_info(
                    ctx.logger,
                    format!(
                        "[players] despawned copy {old_entity:#x} for '{name}' (#{player_id}) ({reason}); scheduling respawn"
                    ),
                );
            } else {
                // 6a-swap. Seamless mid-session model change: pre-stream the new model while
                // keeping the existing copy visible, then swap in a single frame at the exact
                // same position/heading, preserving vehicle seat and re-applying looks.
                let swap_probe: Option<(u64, u64)> = {
                    let remote = self.remotes.get_mut(&player_id).unwrap();
                    if let CopySlot::Live(ref copy) = remote.copy {
                        match remote.model_swap.evaluate(
                            copy.model_hash,
                            sampled.state.model_hash,
                            None,
                            ctx.now,
                        ) {
                            ModelSwapAction::NeedPoll(target) => Some((copy.model_hash, target)),
                            _ => None,
                        }
                    } else {
                        None
                    }
                };
                if let Some((cur_model, target_model)) = swap_probe {
                    let poll = poll_or_request_ped_model(
                        gt,
                        &ped_ctx,
                        &mut self.models,
                        target_model,
                        local_now_ms,
                    );
                    let action = {
                        let remote = self.remotes.get_mut(&player_id).unwrap();
                        remote.model_swap.evaluate(cur_model, target_model, Some(poll), ctx.now)
                    };
                    match action {
                        ModelSwapAction::SwapNow {
                            from_model,
                            to_model,
                        } if !spawned_this_frame => {
                            let (
                                old_entity,
                                name,
                                old_copy,
                                swap_pos,
                                swap_heading,
                                old_seat_veh,
                                desired_outfit,
                            ) = {
                                let remote = self.remotes.get_mut(&player_id).unwrap();
                                let old_entity = remote.live_entity();
                                // Unregister pose hook slot BEFORE model swap despawn.
                                remote.pose.unregister_and_invalidate(
                                    self.pose_engine.as_deref(),
                                    old_entity,
                                    remote.hidden_for_vehicle,
                                    Some(gt),
                                    Some(&ped_ctx),
                                    false,
                                );
                                let (swap_pos, swap_heading) = read_copy_pose(
                                    ped_slab,
                                    old_entity,
                                    ctx.rvas,
                                )
                                .unwrap_or((sampled.state.pos, sampled.state.heading_deg));
                                let old_seat_veh = match &remote.copy {
                                    CopySlot::Live(h) if h.active_vehicle_ptr != 0 => {
                                        Some((h.active_vehicle_ptr, h.active_seat.unwrap_or(sampled.state.seat)))
                                    }
                                    _ => None,
                                };
                                let desired_outfit = remote.looks.desired_outfit_hash();
                                let old_slot = std::mem::replace(
                                    &mut remote.copy,
                                    CopySlot::PendingSpawn {
                                        first_requested_at: ctx.now,
                                        last_failure_at: None,
                                        last_failure_logged: None,
                                        reason: "model change",
                                    },
                                );
                                remote.prev_target = None;
                                remote.hidden_for_vehicle = false;
                                remote.last_seat_try = None;
                                remote.last_seat_target = None;
                                remote.seated_net_id = None;
                                remote.seat_lost_since = None;
                                remote.seat_exit_since = None;
                                remote.looks.on_copy_replaced();
                                let old_copy = match old_slot {
                                    CopySlot::Live(h) => Some(h),
                                    CopySlot::PendingSpawn { .. } => None,
                                };
                                (
                                    old_entity,
                                    remote.name.clone(),
                                    old_copy,
                                    swap_pos,
                                    swap_heading,
                                    old_seat_veh,
                                    desired_outfit,
                                )
                            };
                            if old_entity != 0 {
                                self.looks_queue.cancel_ped(old_entity);
                            }
                            if let Some(mut old_h) = old_copy {
                                let _ = despawn_player_copy(gt, &ped_ctx, &mut old_h);
                            }
                            self.diag.despawns = self.diag.despawns.saturating_add(1);

                            let swap_opts = CopySpawnOptions {
                                tier: PedOrderTier::Friend,
                                fallback_model_hash: from_model,
                                allow_fallback_while_loading: false,
                                initial_outfit_hash: desired_outfit,
                                ..CopySpawnOptions::default()
                            };
                            match spawn_player_copy(
                                gt,
                                &ped_ctx,
                                &mut self.models,
                                to_model,
                                swap_pos,
                                swap_heading,
                                swap_opts,
                                local_now_ms,
                            ) {
                                Ok(mut new_handle) => {
                                    let rel_grp = configure_friendly_copy_ped(gt, &ped_ctx, &mut new_handle);
                                    let new_entity = new_handle.entity;
                                    let actual_model = new_handle.model_hash;
                                    spawned_this_frame = true;
                                    just_spawned = true;
                                    just_spawned_with_outfit = desired_outfit != 0;
                                    preserved_seat_veh = old_seat_veh;
                                    let remote = self.remotes.get_mut(&player_id).unwrap();
                                    remote.copy = CopySlot::Live(new_handle);
                                    with_world(|w| {
                                        w.player_copies
                                            .insert(player_id, PlayerCopy { entity: new_entity });
                                    });
                                    self.diag.spawns = self.diag.spawns.saturating_add(1);
                                    self.log_info(
                                        ctx.logger,
                                        format!(
                                            "[players] swapped model for '{name}' (#{player_id}): {from_model:#x} -> {actual_model:#x} (copy {old_entity:#x} -> {new_entity:#x}, seated={}, rel_group={:#x})",
                                            old_seat_veh.is_some(),
                                            rel_grp.unwrap_or(0),
                                        ),
                                    );
                                }
                                Err(err) => {
                                    let old_excl_veh = self
                                        .remotes
                                        .get_mut(&player_id)
                                        .map_or(0, |r| std::mem::take(&mut r.exclusive_driver_veh));
                                    if old_excl_veh != 0 && is_vehicle_live(veh_slab, old_excl_veh)
                                    {
                                        let _ = clear_vehicle_exclusive_drivers(
                                            gt,
                                            ctx.title_base,
                                            ctx.rvas,
                                            veh_slab,
                                            old_excl_veh,
                                        );
                                    }
                                    with_world(|w| {
                                        w.player_copies
                                            .insert(player_id, PlayerCopy { entity: 0 });
                                    });
                                    self.log_info(
                                        ctx.logger,
                                        format!(
                                            "[players] model swap spawn failed for '{name}' (#{player_id}) {from_model:#x} -> {to_model:#x}: {err:?}; retrying via respawn"
                                        ),
                                    );
                                }
                            }
                        }
                        ModelSwapAction::Failed {
                            target_model,
                            reason,
                        } => {
                            let name = self.remotes.get(&player_id).map(|r| r.name.clone()).unwrap_or_default();
                            self.log_info(
                                ctx.logger,
                                format!(
                                    "[players] model change skipped for '{name}' (#{player_id}) target={target_model:#x} ({reason})"
                                ),
                            );
                        }
                        ModelSwapAction::SwapNow { .. }
                        | ModelSwapAction::Streaming
                        | ModelSwapAction::KeepCurrent
                        | ModelSwapAction::NeedPoll(_) => {}
                    }
                }
            }

            // 6b. Async across-frames spawn (at most 1 spawn per frame per S5 budget).
            let needs_spawn = matches!(
                self.remotes.get(&player_id).map(|r| &r.copy),
                Some(CopySlot::PendingSpawn { .. })
            );
            if needs_spawn {
                if spawned_this_frame {
                    continue;
                }
                let (allow_fallback, retry_ok, spawn_reason, name, desired_outfit) = {
                    let remote = self.remotes.get(&player_id).unwrap();
                    let CopySlot::PendingSpawn {
                        first_requested_at,
                        last_failure_at,
                        reason,
                        ..
                    } = remote.copy
                    else {
                        continue;
                    };
                    let allow_fb =
                        ctx.now.saturating_duration_since(first_requested_at) >= MODEL_FALLBACK_AFTER;
                    let retry_ok = last_failure_at.is_none_or(|t| {
                        ctx.now.saturating_duration_since(t) >= SPAWN_FAILURE_BACKOFF
                    });
                    (
                        allow_fb,
                        retry_ok,
                        reason,
                        remote.name.clone(),
                        remote.looks.desired_outfit_hash(),
                    )
                };
                if !retry_ok {
                    continue;
                }

                let fallback_hash = if self.local_model_hash != 0 {
                    self.local_model_hash
                } else {
                    ctx.rvas.protag_model_hash_0
                };
                let req_model = if sampled.state.model_hash != 0 {
                    sampled.state.model_hash
                } else {
                    fallback_hash
                };
                let spawn_opts = CopySpawnOptions {
                    tier: PedOrderTier::Friend,
                    fallback_model_hash: fallback_hash,
                    allow_fallback_while_loading: allow_fallback,
                    initial_outfit_hash: desired_outfit,
                    ..CopySpawnOptions::default()
                };

                match spawn_player_copy(
                    gt,
                    &ped_ctx,
                    &mut self.models,
                    req_model,
                    sampled.state.pos,
                    sampled.state.heading_deg,
                    spawn_opts,
                    local_now_ms,
                ) {
                    Ok(mut handle) => {
                        let rel_grp = configure_friendly_copy_ped(gt, &ped_ctx, &mut handle);
                        let entity = handle.entity;
                        let actual_model = handle.model_hash;
                        spawned_this_frame = true;
                        just_spawned = true;
                        just_spawned_with_outfit = desired_outfit != 0;
                        let remote = self.remotes.get_mut(&player_id).unwrap();
                        remote.copy = CopySlot::Live(handle);
                        remote.prev_target = None;
                        remote.pose.pending_snap_reset = None;
                        remote.hidden_for_vehicle = false;
                        remote.last_seat_try = None;
                        remote.last_seat_target = None;
                        remote.seated_net_id = None;
                        remote.seat_lost_since = None;
                        remote.seat_exit_since = None;
                        remote.model_swap.reset();
                        remote.looks.on_copy_replaced();
                        with_world(|w| {
                            w.player_copies.insert(player_id, PlayerCopy { entity });
                        });
                        self.diag.spawns = self.diag.spawns.saturating_add(1);
                        self.log_info(
                            ctx.logger,
                            format!(
                                "[players] spawned copy {entity:#x} for '{name}' (#{player_id}) model={actual_model:#x} ({spawn_reason}, rel_group={:#x})",
                                rel_grp.unwrap_or(0),
                            ),
                        );
                    }
                    Err(SpawnError::ModelLoading(_) | SpawnError::ModelQueueFull(_)) => {
                        // Async model streaming in progress; retry next frame without stalling.
                        continue;
                    }
                    Err(err) => {
                        let should_log = {
                            let remote = self.remotes.get_mut(&player_id).unwrap();
                            if let CopySlot::PendingSpawn {
                                ref mut last_failure_at,
                                ref mut last_failure_logged,
                                ..
                            } = remote.copy
                            {
                                *last_failure_at = Some(ctx.now);
                                let changed = *last_failure_logged != Some(err);
                                *last_failure_logged = Some(err);
                                changed
                            } else {
                                false
                            }
                        };
                        if should_log {
                            self.log_info(
                                ctx.logger,
                                format!(
                                    "[players] spawn deferred for '{name}' (#{player_id}) model={req_model:#x}: {err:?}"
                                ),
                            );
                        }
                        continue;
                    }
                }
            }

            // 6c. Drive the live copy: vehicle seat decision table + discrete edges + on-foot motion.
            let mut target = sampled.to_remote_target();
            if just_spawned {
                // Copy was just placed at `sampled.state.pos`; suppress the initial track snap flag
                // so spawn never triggers a redundant `(Jumped)` teleport on frame 0.
                target.snapped = false;
            }
            let remote_in_vehicle = !target.on_foot();
            let (mut resolved_veh, local_veh, world_veh_count) = with_world(|w| {
                let veh = resolve_seat_vehicle(w, target.vehicle_net_id);
                (veh, w.local_vehicle, w.vehicle_copies.len())
            });
            if resolved_veh.is_none()
                && remote_in_vehicle
                && let Some((prev_veh, prev_seat)) = preserved_seat_veh
                && is_vehicle_live(veh_slab, prev_veh)
            {
                resolved_veh = Some(prev_veh);
                if target.vehicle_net_id == 0 {
                    target.seat = prev_seat;
                }
            }
            let veh_live = resolved_veh.is_some_and(|v| is_vehicle_live(veh_slab, v));
            let local_same_seat = target.vehicle_net_id != 0
                && local_veh == Some((target.vehicle_net_id, target.seat));

            let mut teleport_log: Option<String> = None;
            let mut seat_log: Option<String> = None;
            let mut jump_log: Option<String> = None;
            let mut looks_log: Option<String> = None;
            let mut pose_log: Option<String> = None;

            if let Some(remote) = self.remotes.get_mut(&player_id)
                && let CopySlot::Live(ref mut copy) = remote.copy
            {
                let desired_seat_target = resolved_veh.filter(|_| remote_in_vehicle && veh_live).map(|v| (v, target.seat));
                if desired_seat_target != remote.last_seat_target {
                    remote.last_seat_try = None;
                    remote.last_seat_target = desired_seat_target;
                }
                let seat_retry_due = remote
                    .last_seat_try
                    .is_none_or(|t| ctx.now.saturating_duration_since(t) >= SEAT_RETRY_INTERVAL);

                if !remote_in_vehicle || veh_live {
                    remote.seat_lost_since = None;
                } else if remote.seat_lost_since.is_none() {
                    remote.seat_lost_since = Some(ctx.now);
                }
                let seat_lost_grace = remote
                    .seat_lost_since
                    .is_none_or(|t| ctx.now.saturating_duration_since(t) < SEAT_LOST_GRACE);

                if remote_in_vehicle || copy.active_vehicle_ptr == 0 {
                    remote.seat_exit_since = None;
                } else if remote.seat_exit_since.is_none() {
                    remote.seat_exit_since = Some(ctx.now);
                }
                let seat_exit_grace = remote
                    .seat_exit_since
                    .is_none_or(|t| ctx.now.saturating_duration_since(t) < SEAT_EXIT_GRACE);

                let seated_vehicle_live = copy.active_vehicle_ptr != 0
                    && is_vehicle_live(veh_slab, copy.active_vehicle_ptr);

                let seat_decision = decide_vehicle_seat(&SeatInput {
                    remote_in_vehicle,
                    vehicle_net_id: target.vehicle_net_id,
                    seat: target.seat,
                    resolved_vehicle_entity: resolved_veh,
                    vehicle_is_live: veh_live,
                    currently_seated_veh: copy.active_vehicle_ptr,
                    currently_seated_net_id: remote.seated_net_id,
                    currently_seated_seat: copy.active_seat,
                    currently_hidden: remote.hidden_for_vehicle,
                    local_occupies_same_seat: local_same_seat,
                    seat_retry_due,
                    target_pos: target.pos,
                    seated_vehicle_live,
                    seat_lost_grace,
                    seat_exit_grace,
                });

                match seat_decision {
                    SeatDecision::OnFoot => {
                        if remote.exclusive_driver_veh != 0 {
                            let old_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                            if is_vehicle_live(veh_slab, old_veh) {
                                let _ = clear_vehicle_exclusive_drivers(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    old_veh,
                                );
                            }
                        }
                    }
                    SeatDecision::DetachToOnFoot { unhide } => {
                        let old_veh = if remote.exclusive_driver_veh != 0 {
                            std::mem::take(&mut remote.exclusive_driver_veh)
                        } else if copy.active_seat == Some(0) {
                            copy.active_vehicle_ptr
                        } else {
                            0
                        };
                        if old_veh != 0 && is_vehicle_live(veh_slab, old_veh) {
                            let _ = clear_vehicle_exclusive_drivers(
                                gt,
                                ctx.title_base,
                                ctx.rvas,
                                veh_slab,
                                old_veh,
                            );
                        }
                        detach_ped_from_vehicle(gt, &ped_ctx, copy.entity);
                        if unhide {
                            unhide_ped_copy(gt, &ped_ctx, copy.entity);
                            remote.hidden_for_vehicle = false;
                        }
                        copy.active_vehicle_ptr = 0;
                        copy.active_seat = None;
                        remote.seated_net_id = None;
                        remote.seat_exit_since = None;
                        copy.walk_hold = WalkHold::Normal;
                        copy.walker.reset_handback();
                        remote.last_seat_try = None;
                        seat_log = Some(format!(
                            "[players] detached copy {:#x} for '{}' (#{player_id}) back to on-foot (cleared_excl={})",
                            copy.entity,
                            remote.name,
                            old_veh != 0,
                        ));
                    }
                    SeatDecision::UnhideToOnFoot => {
                        if remote.exclusive_driver_veh != 0 {
                            let old_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                            if is_vehicle_live(veh_slab, old_veh) {
                                let _ = clear_vehicle_exclusive_drivers(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    old_veh,
                                );
                            }
                        }
                        unhide_ped_copy(gt, &ped_ctx, copy.entity);
                        remote.hidden_for_vehicle = false;
                        remote.seated_net_id = None;
                        remote.seat_exit_since = None;
                        copy.walk_hold = WalkHold::Normal;
                        copy.walker.reset_handback();
                        remote.last_seat_try = None;
                    }
                    SeatDecision::WarpIntoSeat {
                        veh_entity,
                        seat,
                        unhide_first,
                    } => {
                        // Vehicles are Phase 4 scope: fall back to TaskOnly & unregister before warp.
                        remote.pose.unregister_and_invalidate(
                            self.pose_engine.as_deref(),
                            copy.entity,
                            remote.hidden_for_vehicle,
                            Some(gt),
                            Some(&ped_ctx),
                            true,
                        );
                        if unhide_first {
                            unhide_ped_copy(gt, &ped_ctx, copy.entity);
                            remote.hidden_for_vehicle = false;
                        }
                        remote.last_seat_try = Some(ctx.now);
                        if warp_ped_into_vehicle_seat(gt, &ped_ctx, copy.entity, veh_entity, seat) {
                            let mut excl_ok = false;
                            if seat == 0 {
                                let _ = configure_friendly_copy_ped(gt, &ped_ctx, copy);
                                if remote.exclusive_driver_veh != 0
                                    && remote.exclusive_driver_veh != veh_entity
                                    && is_vehicle_live(veh_slab, remote.exclusive_driver_veh)
                                {
                                    let _ = clear_vehicle_exclusive_drivers(
                                        gt,
                                        ctx.title_base,
                                        ctx.rvas,
                                        veh_slab,
                                        remote.exclusive_driver_veh,
                                    );
                                }
                                excl_ok = set_vehicle_exclusive_driver(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    veh_entity,
                                    copy.entity,
                                );
                                remote.exclusive_driver_veh = if excl_ok { veh_entity } else { 0 };
                            } else if remote.exclusive_driver_veh != 0 {
                                let old_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                                if is_vehicle_live(veh_slab, old_veh) {
                                    let _ = clear_vehicle_exclusive_drivers(
                                        gt,
                                        ctx.title_base,
                                        ctx.rvas,
                                        veh_slab,
                                        old_veh,
                                    );
                                }
                            }
                            copy.active_vehicle_ptr = veh_entity;
                            copy.active_seat = Some(seat);
                            remote.seated_net_id =
                                (target.vehicle_net_id != 0).then_some(target.vehicle_net_id);
                            remote.seat_exit_since = None;
                            copy.walk_hold = WalkHold::InVehicle;
                            copy.walker.forget();
                            seat_log = Some(format!(
                                "[players] seated copy {:#x} for '{}' (#{player_id}) in veh {veh_entity:#x} (net_id={}, seat={seat}, excl_driver={excl_ok})",
                                copy.entity, remote.name, target.vehicle_net_id
                            ));
                        } else {
                            // Warp failed: keep hidden near vehicle until next retry.
                            if !remote.hidden_for_vehicle {
                                hide_ped_copy(gt, &ped_ctx, copy.entity);
                                remote.hidden_for_vehicle = true;
                            }
                            copy.walk_hold = WalkHold::InVehicle;
                            copy.walker.forget();
                        }
                    }
                    SeatDecision::KeepInSeat { veh_entity, seat } => {
                        copy.walk_hold = WalkHold::InVehicle;
                        copy.walker.forget();
                        if seat == 0 && is_vehicle_live(veh_slab, veh_entity) {
                            let need_reassert = remote.exclusive_driver_veh != veh_entity
                                || (self.frame % 15 == 0
                                    && read_vehicle_exclusive_driver_raw(
                                        gt,
                                        ctx.title_base,
                                        ctx.rvas,
                                        veh_slab,
                                        veh_entity,
                                    )
                                    .is_none());
                            if need_reassert {
                                if set_vehicle_exclusive_driver(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    veh_entity,
                                    copy.entity,
                                ) {
                                    remote.exclusive_driver_veh = veh_entity;
                                }
                            }
                        } else if seat != 0 && remote.exclusive_driver_veh != 0 {
                            let old_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                            if is_vehicle_live(veh_slab, old_veh) {
                                let _ = clear_vehicle_exclusive_drivers(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    old_veh,
                                );
                            }
                        }
                        if remote_in_vehicle
                            && target.vehicle_net_id != 0
                            && resolved_veh.is_none()
                            && seated_vehicle_live
                            && remote.last_veh_miss_log.is_none_or(|t| {
                                ctx.now.saturating_duration_since(t) >= VEH_LOOKUP_MISS_LOG_COOLDOWN
                            })
                        {
                            remote.last_veh_miss_log = Some(ctx.now);
                            seat_log = Some(format!(
                                "[players] vehicle lookup miss for '{}' (#{player_id}) while seated in live veh {:#x} (net_id={}, seated_net_id={:?}, world_vehs={}, tid={:?}) -> staying seated",
                                remote.name,
                                copy.active_vehicle_ptr,
                                target.vehicle_net_id,
                                remote.seated_net_id,
                                world_veh_count,
                                std::thread::current().id(),
                            ));
                        }
                    }
                    SeatDecision::DetachAndHide { pos } => {
                        remote.pose.unregister_and_invalidate(
                            self.pose_engine.as_deref(),
                            copy.entity,
                            remote.hidden_for_vehicle,
                            Some(gt),
                            Some(&ped_ctx),
                            true,
                        );
                        let old_veh = if remote.exclusive_driver_veh != 0 {
                            std::mem::take(&mut remote.exclusive_driver_veh)
                        } else if copy.active_seat == Some(0) {
                            copy.active_vehicle_ptr
                        } else {
                            0
                        };
                        if old_veh != 0 && is_vehicle_live(veh_slab, old_veh) {
                            let _ = clear_vehicle_exclusive_drivers(
                                gt,
                                ctx.title_base,
                                ctx.rvas,
                                veh_slab,
                                old_veh,
                            );
                        }
                        seat_log = Some(format!(
                            "[players] pulled copy {:#x} for '{}' (#{player_id}) out of veh {:#x} and hid it (net_id={}, seated_net_id={:?}, resolved={}, live={veh_live}, seated_live={seated_vehicle_live}, world_vehs={world_veh_count})",
                            copy.entity, remote.name, copy.active_vehicle_ptr, target.vehicle_net_id,
                            remote.seated_net_id, resolved_veh.is_some()
                        ));
                        detach_ped_from_vehicle(gt, &ped_ctx, copy.entity);
                        copy.active_vehicle_ptr = 0;
                        copy.active_seat = None;
                        remote.seated_net_id = None;
                        remote.seat_exit_since = None;
                        if !remote.hidden_for_vehicle {
                            hide_ped_copy(gt, &ped_ctx, copy.entity);
                            remote.hidden_for_vehicle = true;
                        }
                        copy.walk_hold = WalkHold::InVehicle;
                        copy.walker.forget();
                        let here = read_copy_pos(ped_slab, copy.entity, ctx.rvas);
                        park_hidden_ped_near(gt, &ped_ctx, copy.entity, here, pos);
                    }
                    SeatDecision::HideNearPosition {
                        pos,
                        apply_hide_flags,
                    } => {
                        remote.pose.unregister_and_invalidate(
                            self.pose_engine.as_deref(),
                            copy.entity,
                            remote.hidden_for_vehicle,
                            Some(gt),
                            Some(&ped_ctx),
                            true,
                        );
                        if remote.exclusive_driver_veh != 0 {
                            let old_veh = std::mem::take(&mut remote.exclusive_driver_veh);
                            if is_vehicle_live(veh_slab, old_veh) {
                                let _ = clear_vehicle_exclusive_drivers(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    veh_slab,
                                    old_veh,
                                );
                            }
                        }
                        if apply_hide_flags {
                            hide_ped_copy(gt, &ped_ctx, copy.entity);
                            remote.hidden_for_vehicle = true;
                        }
                        copy.walk_hold = WalkHold::InVehicle;
                        copy.walker.forget();
                        let here = read_copy_pos(ped_slab, copy.entity, ctx.rvas);
                        park_hidden_ped_near(gt, &ped_ctx, copy.entity, here, pos);
                    }
                }

                // 6c-pose. Sample `PoseTrack` on the exact same `t_play = sampled.at_ms` clock,
                // decode same-model (`LocalPoseFrame`, LIVE-relative clothing reattach) or
                // cross-model (`RestNormalized`) fallback, lazily acquire `PoseHookEngine` on the
                // first pose-driven copy, and step `TaskOnly <-> PoseDriven <-> BlendingOut`.
                let t_pose_rx = Instant::now();
                let pose_sync_enabled =
                    live_pose_sync() && (self.negotiated_caps & caps::PED_POSE) != 0;
                let looks_busy = self.looks_queue.has_pending_for(copy.entity);
                let vehicle_blocked = !seat_decision.run_on_foot_movement()
                    || remote.hidden_for_vehicle
                    || copy.active_vehicle_ptr != 0
                    || remote_in_vehicle
                    || is_vehicle_pose_blocked(&sampled.state);

                // Detect any teleport/snap condition BEFORE applying poses or kinematic placement:
                // 1. Incoming `PlayerState` flagged/detected as a teleport (`PushOutcome::Jumped`).
                // 2. Live copy drifted past the speed-scaled snap threshold (`err_m > thresh`).
                let mut skip_pose_this_tick = false;
                if just_spawned || vehicle_blocked || remote_is_dead {
                    remote.pose.pending_snap_reset = None;
                } else {
                    let here_pos = read_copy_pos(ped_slab, copy.entity, ctx.rvas);
                    let err_m = here_pos.map_or(0.0, |h| dist_3d(h, target.pos));
                    let target_speed_3d = (target.vel[0] * target.vel[0]
                        + target.vel[1] * target.vel[1]
                        + target.vel[2] * target.vel[2])
                        .sqrt();
                    let snap_thresh = correction_threshold_m(target_speed_3d);
                    let snap_trigger = remote.pose.pending_snap_reset.take().or_else(|| {
                        (here_pos.is_some() && err_m > snap_thresh)
                            .then_some(SnapResetTrigger::DistanceExceeded)
                    });
                    if let Some(trigger) = snap_trigger {
                        // Drop immediately to TaskOnly, clear pose track (if not already reset on
                        // TeleportPacket arrival) and all cached skeleton/clothing state, restore
                        // physics BEFORE warping, then execute `CPed::TeleportInner` so cloth &
                        // physics restart cleanly at `target.pos`.
                        remote.pose.mode.reset();
                        remote.pose.last_mode_logged = PoseMode::TaskOnly;
                        if trigger != SnapResetTrigger::TeleportPacket {
                            remote.pose.track.reset_on_snap_after(None);
                        }
                        remote.pose.cache = None;
                        remote.pose.bone_set_id = 0;
                        remote.pose.skel_set = PedSkeletonSet::default();
                        remote.pose.topo_gen = remote.pose.topo_gen.wrapping_add(1).max(1);
                        self.decoded_local_pose_scratch = LocalPoseFrame::default();

                        let post_vel = if speed_xy(target.vel) >= 0.35 {
                            [target.vel[0], target.vel[1], 0.0]
                        } else {
                            [0.0, 0.0, 0.0]
                        };
                        let handle = copy.ensure_script_handle(gt, &ped_ctx);
                        let warp_report = execute_copy_snap_warp(
                            gt,
                            &ped_ctx,
                            copy.entity,
                            handle,
                            target.pos,
                            target.heading_deg,
                            post_vel,
                            remote.hidden_for_vehicle,
                            self.pose_engine.as_deref(),
                            &mut remote.pose.slot,
                            true,
                            &mut remote.pose.phys,
                        );
                        copy.walker.reset_handback();
                        copy.air.reset();
                        copy.aim.reset();
                        target.snapped = false;
                        skip_pose_this_tick = true;
                        self.diag.teleports = self.diag.teleports.saturating_add(1);
                        teleport_log = Some(format!(
                            "[players] snap reset copy {:#x} for '{}' (#{player_id}) reason={trigger:?} err={err_m:.2}m thresh={snap_thresh:.2}m actions=[mode->TaskOnly,pose_track_reset,cache_cleared,{}]",
                            copy.entity,
                            remote.name,
                            warp_report.format_actions(),
                        ));
                    }
                }

                let mut decoded_exact = false;
                let mut decoded_canon = None;
                let mut sampled_pose_ragdoll = false;
                let mut pose_path_label = "none";

                if !skip_pose_this_tick
                    && pose_sync_enabled
                    && !vehicle_blocked
                    && !remote_is_dead
                    && !looks_busy
                    && !remote.pose.track.is_empty()
                    && remote
                        .pose
                        .track
                        .sample_into(sampled.at_ms, &mut self.sampled_pose_scratch)
                    && !self.sampled_pose_scratch.is_seated()
                {
                    sampled_pose_ragdoll = self.sampled_pose_scratch.is_ragdoll();
                    let chain = resolve_ped_skeleton_chain(
                        gt,
                        ctx.title_base,
                        ctx.rvas,
                        copy.entity,
                    );
                    if chain.is_valid() {
                        let need_rebuild = match remote.pose.cache.as_mut() {
                            Some(cache) => match refresh_skeleton_cache(
                                cache,
                                chain.skel,
                                copy.model_hash,
                            ) {
                                SkeletonRefresh::Unchanged => false,
                                SkeletonRefresh::ClothingUpdated => {
                                    remote.pose.topo_gen = remote.pose.topo_gen.wrapping_add(1);
                                    remote.pose.skel_set = resolve_ped_skeleton_set(
                                        gt,
                                        ctx.title_base,
                                        ctx.rvas,
                                        copy.entity,
                                    );
                                    false
                                }
                                SkeletonRefresh::RebuildRequired => true,
                            },
                            None => true,
                        };
                        if need_rebuild {
                            remote.pose.cache = build_skeleton_cache(
                                gt,
                                ctx.title_base,
                                ctx.rvas,
                                chain.skel,
                                copy.model_hash,
                            );
                            if let Some(ref cache) = remote.pose.cache {
                                remote.pose.topo_gen = remote.pose.topo_gen.wrapping_add(1);
                                remote.pose.bone_set_id =
                                    Part0BoneSet::fingerprint_part0(&cache.bind);
                                remote.pose.skel_set = resolve_ped_skeleton_set(
                                    gt,
                                    ctx.title_base,
                                    ctx.rvas,
                                    copy.entity,
                                );
                            } else {
                                remote.pose.bone_set_id = 0;
                                remote.pose.skel_set = PedSkeletonSet::default();
                            }
                        } else if remote.pose.skel_set.count == 0 || self.frame % 30 == 0 {
                            let refreshed = resolve_ped_skeleton_set(
                                gt,
                                ctx.title_base,
                                ctx.rvas,
                                copy.entity,
                            );
                            if refreshed.count > 0 {
                                remote.pose.skel_set = refreshed;
                            }
                        }

                        if let Some(ref cache) = remote.pose.cache
                            && cache.bind.mapped_core_count >= 10
                            && cache.bind.part0_bones > 0
                        {
                            if self.sampled_pose_scratch.decode_same_model_into(
                                &cache.bind,
                                copy.model_hash,
                                remote.pose.bone_set_id,
                                &mut self.decoded_local_pose_scratch,
                            ) {
                                decoded_exact = true;
                                pose_path_label = "exact_local";
                            } else if let Some(canon) = self.sampled_pose_scratch.decode_cross_model()
                                && (canon.bone_mask & ((1u64 << CORE_BONE_COUNT) - 1)).count_ones() >= 10
                            {
                                decoded_canon = Some(reconstruct_canonical_rotations(
                                    &canon,
                                    &cache.bind,
                                ));
                                pose_path_label = "rest_normalized";
                            }
                        }
                    }
                }

                let has_valid_pose = !skip_pose_this_tick && (decoded_exact || decoded_canon.is_some());
                let mut pose_step = remote.pose.mode.step(PoseModeInput {
                    pose_sync_enabled: !skip_pose_this_tick && pose_sync_enabled && !looks_busy,
                    vehicle_blocked,
                    remote_is_dead,
                    has_valid_pose,
                    pose_age_ms: remote.pose.track.age_ms(ctx.now),
                    dt_ms: ctx.dt_secs * 1000.0,
                });

                if pose_step.is_pose_active() {
                    if self.pose_engine.is_none() && !self.pose_engine_hook_attempted {
                        self.pose_engine_hook_attempted = true;
                        self.pose_engine =
                            crate::pose::ensure_pose_hook_engine("networked pose sync");
                    }
                    if let (Some(eng), Some(cache)) =
                        (self.pose_engine.as_deref(), remote.pose.cache.as_ref())
                    {
                        let slot_opt = match remote.pose.slot {
                            Some(s) => Some(s),
                            None => {
                                let allocated = eng.alloc_network_slot();
                                remote.pose.slot = allocated;
                                allocated
                            }
                        };
                        if let Some(slot) = slot_opt {
                            if remote.pose.skel_set.count > 0 {
                                eng.set_slot_skels(
                                    slot,
                                    remote.pose.skel_set.as_slice(),
                                    cache.header.part0,
                                );
                            } else {
                                eng.set_slot_skels(slot, &[cache.header.skel], cache.header.part0);
                            }
                            if decoded_exact {
                                eng.publish_exact_local_pose(
                                    slot,
                                    copy.entity,
                                    cache.header.skel,
                                    remote.pose.topo_gen,
                                    &cache.bind,
                                    &self.decoded_local_pose_scratch,
                                    pose_step.blend_weight,
                                );
                            } else if let Some(recon) = decoded_canon {
                                eng.publish_copy_pose(
                                    slot,
                                    copy.entity,
                                    cache.header.skel,
                                    remote.pose.topo_gen,
                                    &cache.bind,
                                    recon,
                                    pose_step.blend_weight,
                                );
                            }
                        } else {
                            // All 31 network slots occupied: stay safely on TaskOnly.
                            remote.pose.mode.reset();
                            pose_step.mode = PoseMode::TaskOnly;
                            pose_step.blend_weight = 0.0;
                        }
                    } else {
                        // Hook engine unavailable: fall back cleanly to TaskOnly.
                        remote.pose.release_slot_only(self.pose_engine.as_deref());
                        remote.pose.mode.reset();
                        pose_step.mode = PoseMode::TaskOnly;
                        pose_step.blend_weight = 0.0;
                    }
                } else if remote.pose.slot.is_some() {
                    remote.pose.release_slot_only(self.pose_engine.as_deref());
                }

                if pose_step.mode != remote.pose.last_mode_logged {
                    let prev_logged = remote.pose.last_mode_logged;
                    remote.pose.last_mode_logged = pose_step.mode;
                    pose_log = Some(format!(
                        "[players] pose mode for '{}' (#{player_id}): {prev_logged:?} -> {:?} (path={pose_path_label}, w={:.2}, slot={:?}, skels={}, bones={}, core_min={})",
                        remote.name,
                        pose_step.mode,
                        pose_step.blend_weight,
                        remote.pose.slot,
                        remote.pose.skel_set.count,
                        self.sampled_pose_scratch.bones.len(),
                        CORE_BONE_COUNT,
                    ));
                }

                if pose_sync_enabled {
                    pose_sync_us_total =
                        pose_sync_us_total.saturating_add(t_pose_rx.elapsed().as_micros() as u64);
                }

                let use_kinematic_root = pose_step.use_kinematic_root()
                    && seat_decision.run_on_foot_movement()
                    && !remote_is_dead;

                // Discrete edges (jump/climb/vault/ragdoll/aim/stance/death); seat handled above.
                // On first live observation after spawn, baseline takeoff/air flags from `target`
                // so jumps/climbs that began before the copy spawned do not replay spuriously,
                // while still letting initial stance/emote/death apply cleanly.
                let prev = remote.prev_target.unwrap_or_else(|| RemotePedTarget {
                    takeoff: target.takeoff,
                    state_id: target.state_id,
                    discrete_flags: target.discrete_flags,
                    ..RemotePedTarget::default()
                });
                let disc_opts = DiscreteApplyOptions {
                    sync_jump: !use_kinematic_root,
                    sync_ragdoll: !use_kinematic_root,
                    sync_vehicle_seat: false,
                    enable_unverified_natives: false,
                    ..DiscreteApplyOptions::default()
                };
                let disc_out = apply_discrete_state(gt, &ped_ctx, copy, &prev, &target, disc_opts);
                let jump_diag = disc_out.jump_edge_status.or_else(|| {
                    disc_out
                        .air_entered_fallback
                        .then_some(JumpEdgeStatus::Fallback("did_not_engage_12f"))
                });
                if let Some(status) = jump_diag
                    && remote.last_jump_edge_log.is_none_or(|t| {
                        ctx.now.saturating_duration_since(t) >= JUMP_EDGE_LOG_COOLDOWN
                    })
                {
                    remote.last_jump_edge_log = Some(ctx.now);
                    let speed = speed_xy(target.vel);
                    let dist = disc_out.jump_edge_dist_m.unwrap_or_else(|| {
                        read_copy_pos(ped_slab, copy.entity, ctx.rvas)
                            .map_or(-1.0, |h| dist_3d(h, target.pos))
                    });
                    let verdict = match status {
                        JumpEdgeStatus::Triggered => "triggered".to_string(),
                        JumpEdgeStatus::Fallback(reason) => format!("fallback({reason})"),
                        JumpEdgeStatus::Blocked(reason) => format!("blocked({reason})"),
                    };
                    jump_log = Some(format!(
                        "[players] jump edge for '{}' (speed={speed:.2} dist={dist:.2}) -> {verdict}",
                        remote.name
                    ));
                }

                // On-foot root motion:
                // - `PoseDriven`: kinematic root placement on the exact same `t_play` target
                //   (with physics frozen so gravity never fights jumps/climbs/vaults/ragdolls,
                //   while `pelvis_delta_m` drives vertical hip shift inside the skeleton and the
                //   copy's underlying task animation stays alive underneath).
                // - `BlendingOut` / `TaskOnly`: unfreeze physics & hand straight back to
                //   `apply_copy_movement` so the copy walks/runs smoothly as bones blend out.
                if seat_decision.run_on_foot_movement() && !remote_is_dead {
                    if use_kinematic_root {
                        if !remote.pose.phys.ragdoll_disabled
                            && set_ped_can_ragdoll(gt, &ped_ctx, copy.entity, false)
                        {
                            remote.pose.phys.ragdoll_disabled = true;
                        }
                        if !remote.pose.phys.phys_frozen
                            && phys_freeze_entity(gt, &ped_ctx, copy.entity)
                        {
                            remote.pose.phys.phys_frozen = true;
                        }
                        let want_no_col = dist_3d(local_pos, target.pos) < 1.2
                            || target.discrete_flags.contains(DiscreteFlags::CLIMBING)
                            || target.discrete_flags.contains(DiscreteFlags::VAULTING)
                            || target.discrete_flags.contains(DiscreteFlags::RAGDOLL)
                            || sampled_pose_ragdoll;
                        if want_no_col != remote.pose.phys.collision_disabled
                            && set_entity_collision(gt, &ped_ctx, copy.entity, !want_no_col)
                        {
                            remote.pose.phys.collision_disabled = want_no_col;
                        }
                        let here_pose = read_copy_pose(ped_slab, copy.entity, ctx.rvas);
                        let w = pose_step.blend_weight.clamp(0.0, 1.0);
                        let (place_pos, place_hdg) = if w < 0.999 {
                            match here_pose {
                                Some((hp, hh)) => (
                                    vec3_lerp(hp, target.pos, w),
                                    lerp_heading_deg(hh, target.heading_deg, w),
                                ),
                                None => (target.pos, target.heading_deg),
                            }
                        } else {
                            (target.pos, target.heading_deg)
                        };
                        let handle = copy.ensure_script_handle(gt, &ped_ctx);
                        let _ = place_ped_kinematic_root(
                            gt,
                            &ped_ctx,
                            copy.entity,
                            handle,
                            here_pose.map(|(p, _)| p),
                            place_pos,
                            place_hdg,
                        );
                    } else {
                        if remote.pose.phys.any_active() {
                            remote.pose.restore_physics(
                                copy.entity,
                                remote.hidden_for_vehicle,
                                gt,
                                &ped_ctx,
                            );
                            copy.walker.reset_handback();
                        }
                        let mv = apply_copy_movement(
                            gt,
                            &ped_ctx,
                            copy,
                            &target,
                            &mut self.order_budget,
                            ctx.dt_secs,
                        );
                        if let Some(reason) = mv.snapped {
                            // Locomotion snapped (e.g. Stuck or Far): also drop pose state cleanly
                            // and run the game-native warp path so cloth and physics restart cleanly.
                            remote.pose.mode.reset();
                            remote.pose.last_mode_logged = PoseMode::TaskOnly;
                            remote.pose.track.reset_on_snap_after(None);
                            remote.pose.cache = None;
                            remote.pose.bone_set_id = 0;
                            remote.pose.skel_set = PedSkeletonSet::default();
                            remote.pose.topo_gen = remote.pose.topo_gen.wrapping_add(1).max(1);
                            self.decoded_local_pose_scratch = LocalPoseFrame::default();
                            let post_vel = if speed_xy(target.vel) >= 0.35 {
                                [target.vel[0], target.vel[1], 0.0]
                            } else {
                                [0.0, 0.0, 0.0]
                            };
                            let handle = copy.ensure_script_handle(gt, &ped_ctx);
                            let warp_report = execute_copy_snap_warp(
                                gt,
                                &ped_ctx,
                                copy.entity,
                                handle,
                                target.pos,
                                target.heading_deg,
                                post_vel,
                                remote.hidden_for_vehicle,
                                self.pose_engine.as_deref(),
                                &mut remote.pose.slot,
                                true,
                                &mut remote.pose.phys,
                            );
                            self.diag.teleports = self.diag.teleports.saturating_add(1);
                            teleport_log = Some(format!(
                                "[players] snap reset copy {:#x} for '{}' (#{player_id}) reason=Locomotion({reason:?}) err={:.2}m thresh={:.2}m actions=[mode->TaskOnly,pose_track_reset,cache_cleared,{}]",
                                copy.entity,
                                remote.name,
                                mv.err_m,
                                mv.snap_threshold_m,
                                warp_report.format_actions(),
                            ));
                        }
                    }
                } else if remote.pose.phys.any_active() {
                    remote.pose.restore_physics(
                        copy.entity,
                        remote.hidden_for_vehicle,
                        gt,
                        &ped_ctx,
                    );
                }

                remote.prev_target = Some(target);
                remote.was_remote_dead = remote_is_dead;

                // 6d. Apply & verify received MetaPed looks on the live copy (within frame budget).
                if !ctx.budget.overrun() {
                    let copy_entity = copy.entity;
                    let copy_ent_id = copy.entity_id;
                    let remote_name = remote.name.clone();
                    match remote
                        .looks
                        .poll_action(copy_entity, just_spawned_with_outfit, ctx.now)
                    {
                        RemoteLooksAction::None => {}
                        RemoteLooksAction::ApplyOutfit {
                            version,
                            outfit_hash,
                            item_count,
                        } => {
                            // Unregister pose slot & invalidate skeleton cache BEFORE outfit swap.
                            remote.pose.unregister_and_invalidate(
                                self.pose_engine.as_deref(),
                                copy_entity,
                                remote.hidden_for_vehicle,
                                Some(gt),
                                Some(&ped_ctx),
                                true,
                            );
                            let res = apply_ped_outfit(gt, &ped_ctx, copy_entity, outfit_hash);
                            match res {
                                OutfitApplyResult::Applied(_) => {
                                    remote.looks.on_outfit_applied(true, ctx.now);
                                    if item_count == 0 && remote.looks.allow_log(ctx.now) {
                                        looks_log = Some(format!(
                                            "[players] looks applied to player {player_id} ('{remote_name}') v{version}: outfit={outfit_hash:#x} 0/0 items"
                                        ));
                                    }
                                }
                                OutfitApplyResult::MissingRva(key) => {
                                    remote.looks.on_outfit_applied(false, ctx.now);
                                    if self.missing_rva_log.should_log(key) {
                                        looks_log = Some(format!(
                                            "[players] looks outfit skipped: missing rvas key '{key}'"
                                        ));
                                    }
                                }
                                other => {
                                    remote.looks.on_outfit_applied(false, ctx.now);
                                    if remote.looks.allow_log(ctx.now) {
                                        looks_log = Some(format!(
                                            "[players] looks outfit for player {player_id} ('{remote_name}') v{version} outfit={outfit_hash:#x} skipped ({other:?})"
                                        ));
                                    }
                                }
                            }
                        }
                        RemoteLooksAction::RunItemRound {
                            version,
                            round,
                            want,
                        } => {
                            if let Some(missing_key) = check_item_rvas(ctx.rvas) {
                                remote.looks.disable_items();
                                if self.missing_rva_log.should_log(missing_key) {
                                    looks_log = Some(format!(
                                        "[players] looks items skipped (outfit only): missing rvas key '{missing_key}'"
                                    ));
                                }
                            } else if let Some(worn) = read_worn_items(gt, &ped_ctx, copy_entity) {
                                let plan = plan_dress(&want, &worn);
                                if !plan.take_off.is_empty() || !plan.put_on.is_empty() {
                                    // Unregister pose slot BEFORE mutating MetaPed items / clothing skeletons.
                                    remote.pose.unregister_and_invalidate(
                                        self.pose_engine.as_deref(),
                                        copy_entity,
                                        remote.hidden_for_vehicle,
                                        Some(gt),
                                        Some(&ped_ctx),
                                        true,
                                    );
                                }
                                if !plan.take_off.is_empty()
                                    && let Err(reason) = remove_ped_categories(
                                        gt,
                                        &ped_ctx,
                                        copy_entity,
                                        &plan.take_off,
                                    )
                                    && reason == "metaped_remove_categories"
                                    && self.missing_rva_log.should_log(reason)
                                {
                                    looks_log = Some(format!(
                                        "[players] looks category removal skipped: missing rvas key '{reason}'"
                                    ));
                                }
                                let mut queued = 0usize;
                                let mut capped = 0usize;
                                for &(item_hash, var_hash) in &plan.put_on {
                                    match self.looks_queue.enqueue(copy_entity, item_hash, var_hash) {
                                        EnqueueResult::Queued => queued += 1,
                                        EnqueueResult::PedLimitReached
                                        | EnqueueResult::GlobalLimitReached => capped += 1,
                                        EnqueueResult::Duplicate | EnqueueResult::Invalid => {}
                                    }
                                }
                                remote.looks.on_round_queued(round, &plan, queued, ctx.now);
                                if queued == 0 && plan.take_off.is_empty() && remote.looks.allow_log(ctx.now) {
                                    looks_log = Some(format!(
                                        "[players] looks applied to player {player_id} ('{remote_name}') v{version}: {}/{} items",
                                        plan.worn,
                                        want.items.len()
                                    ));
                                } else if capped > 0 && remote.looks.allow_log(ctx.now) {
                                    looks_log = Some(format!(
                                        "[players] looks queue capped for player {player_id} ('{remote_name}') v{version}: queued={queued}, deferred={capped}"
                                    ));
                                }
                            } else {
                                remote.looks.on_round_no_metaped(round, ctx.now);
                                if round > 0 && remote.looks.allow_log(ctx.now) {
                                    looks_log = Some(format!(
                                        "[players] looks items failed for player {player_id} ('{remote_name}') v{version}: reason=no_metaped_data"
                                    ));
                                }
                            }
                        }
                        RemoteLooksAction::CheckItems {
                            version,
                            round,
                            settled,
                            timed_out,
                            queued_count,
                            want,
                        } => {
                            if !settled {
                                if self.looks_queue.has_pending_for(copy_entity) && !timed_out {
                                    remote.looks.on_items_still_pending(ctx.now);
                                } else {
                                    remote.looks.on_items_queue_drained(ctx.now);
                                }
                            } else {
                                let outcomes = self.looks_queue.take_outcomes(copy_entity);
                                let (applied_now, fail_summary) =
                                    format_outcome_failures(&outcomes);
                                let timeout_note = if timed_out { " (queue_timeout)" } else { "" };
                                if let Some(worn) = read_worn_items(gt, &ped_ctx, copy_entity) {
                                    let plan = plan_dress(&want, &worn);
                                    let fell_back = remote.looks.on_items_verified(
                                        round,
                                        applied_now,
                                        &plan,
                                        ctx.now,
                                    );
                                    if remote.looks.allow_log(ctx.now) {
                                        let fb_note = if fell_back {
                                            " (fallback: outfit only)"
                                        } else {
                                            ""
                                        };
                                        looks_log = Some(format!(
                                            "[players] looks applied to player {player_id} ('{remote_name}') v{version}: {}/{} items (queued={queued_count}, applied={applied_now}{fail_summary}{timeout_note}{fb_note})",
                                            plan.worn,
                                            want.items.len()
                                        ));
                                    }
                                } else {
                                    let empty_plan = plan_dress(&want, &[]);
                                    let _ = remote.looks.on_items_verified(
                                        round,
                                        applied_now,
                                        &empty_plan,
                                        ctx.now,
                                    );
                                    if remote.looks.allow_log(ctx.now) {
                                        looks_log = Some(format!(
                                            "[players] looks verify failed for player {player_id} ('{remote_name}') v{version}: reason=read_back_unavailable{fail_summary}{timeout_note}"
                                        ));
                                    }
                                }
                            }
                        }
                        RemoteLooksAction::DriftCheck { version, .. } => {
                            let cur_outfit = read_ped_outfit_hash(gt, &ped_ctx, copy_ent_id);
                            let cur_worn = read_worn_items(gt, &ped_ctx, copy_entity);
                            if remote
                                .looks
                                .on_drift_checked(cur_outfit, cur_worn.as_deref(), ctx.now)
                                && remote.looks.allow_log(ctx.now)
                            {
                                looks_log = Some(format!(
                                    "[players] looks drift detected on player {player_id} ('{remote_name}') v{version}; re-applying once"
                                ));
                            }
                        }
                    }
                }
            }

            if let Some(msg) = seat_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = jump_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = teleport_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = looks_log {
                self.log_info(ctx.logger, msg);
            }
            if let Some(msg) = pose_log {
                self.log_info(ctx.logger, msg);
            }
        }

        // 7. Publish pose sync telemetry to the shared 5-second profiler and emit `sync_players`.
        let copies_driven = self.active_pose_driven_copies();
        let skin_hits = self
            .pose_engine
            .as_ref()
            .map_or(0, |eng| eng.applied_calls());
        crate::profiler::publish_pose_sync_frame(
            pose_sync_us_total.min(u64::from(u32::MAX)) as u32,
            copies_driven,
            skin_hits,
        );
        self.flush_diag_if_due(ctx.now, ctx.logger);
    }
}

/// Shortest-arc heading interpolation in degrees (`0..360`).
#[inline]
fn lerp_heading_deg(from_deg: f32, to_deg: f32, t: f32) -> f32 {
    let mut delta = (to_deg - from_deg) % 360.0;
    if delta > 180.0 {
        delta -= 360.0;
    } else if delta < -180.0 {
        delta += 360.0;
    }
    (from_deg + delta * t.clamp(0.0, 1.0)).rem_euclid(360.0)
}

#[inline]
fn remote_pos_from_state(state: &PlayerState) -> RemotePlayerPos {
    RemotePlayerPos {
        pos: state.pos,
        in_vehicle: state.has_flag(pflag::IN_VEHICLE)
            || state.state_id == PlayerDiscreteState::InVehicle
            || state.vehicle_net_id != 0,
        crouched: state.has_flag(pflag::CROUCHING)
            || state.state_id == PlayerDiscreteState::Crouch,
        dead: state.has_flag(pflag::DEAD) || state.state_id == PlayerDiscreteState::Dead,
    }
}

/// Reads a live copy ped's world position via Tier 1 `PoolSlab` (or Tier 2 VEH fallback).
#[inline]
fn read_copy_pos(
    ped_slab: Option<&gottwoapples_game::mem::PoolSlab>,
    ped: u64,
    rvas: &RvaTable,
) -> Option<[f32; 3]> {
    match ped_slab {
        Some(slab) => read_position_in_slab(slab, ped as usize, rvas)
            .or_else(|| read_position_veh(ped as usize, rvas)),
        None => read_position_veh(ped as usize, rvas),
    }
}

/// Reads a live copy ped's exact `(position, heading_deg)` via Tier 1 `PoolSlab` (or Tier 2 VEH).
#[inline]
fn read_copy_pose(
    ped_slab: Option<&gottwoapples_game::mem::PoolSlab>,
    ped: u64,
    rvas: &RvaTable,
) -> Option<([f32; 3], f32)> {
    let tf = match ped_slab {
        Some(slab) => read_matrix_in_slab(slab, ped as usize, rvas)
            .or_else(|| read_matrix_veh(ped as usize, rvas)),
        None => read_matrix_veh(ped as usize, rvas),
    }?;
    Some((tf.pos, tf.heading_deg()))
}

/// Checks whether a live copy ped died locally using `fn_is_ped_dead(u32 ent_id) -> u8`
/// (never passing raw `CPed*` pointer!), falling back to `CHealthComponent` (`cur <= 0 && max > 0`).
fn is_copy_ped_dead(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped: u64,
    ent_id: u32,
) -> bool {
    if base == 0 {
        return false;
    }
    if rvas.fn_is_ped_dead != 0 && ent_id != 0 {
        // SAFETY: verified 1-arg `is_ped_dead(u32 ent_id) -> u8` on main thread (`src/hook.rs:43065`).
        let f: extern "system" fn(u32) -> u8 =
            unsafe { core::mem::transmute((base + rvas.fn_is_ped_dead) as usize) };
        return f(ent_id) != 0;
    }
    let r_hc = ped_rvas::resolve_rva(
        rvas,
        "get_ped_health_comp",
        ped_rvas::RVA_GET_PED_HEALTH_COMP,
    );
    if r_hc == 0
        || (ped as usize) < USER_MIN_ADDR
        || rvas.health_comp_cur_off == 0
        || rvas.health_comp_max_off == 0
    {
        return false;
    }
    // SAFETY: verified 2-arg `get_ped_health_comp(CPed*, u8 create=0) -> CHealthComponent*`.
    let get_hc: extern "system" fn(u64, u8) -> u64 =
        unsafe { core::mem::transmute((base + r_hc) as usize) };
    let hc = get_hc(ped, 0);
    if (hc as usize) < USER_MIN_ADDR {
        return false;
    }
    let Some(cur) = veh_read::<f32>((hc + rvas.health_comp_cur_off) as usize) else {
        return false;
    };
    let Some(max) = veh_read::<f32>((hc + rvas.health_comp_max_off) as usize) else {
        return false;
    };
    cur.is_finite() && max.is_finite() && max > 0.0 && cur <= 0.0
}

// ---------------------------------------------------------------------------
// Friendly relationship & anti-hostile config flags for remote player copies
// ---------------------------------------------------------------------------

/// Verified `PED::SET_PED_RELATIONSHIP_GROUP_HASH(*const ScriptHandle, u32)` impl RVA
/// (`docs/research/vise/NOTES.md:67`, `config/rvas.json:637`).
const RVA_SET_PED_REL_GROUP_HASH: u64 = 0x0174_2A40;
/// Verified `get_ped_config_flags_comp(u32 ent_id) -> comp*` (`config/rvas.json:539`).
const RVA_GET_PED_CONFIG_FLAGS_COMP: u64 = 0x04EF_6280;
/// Verified `CPedConfigFlags` base and override table offsets (`config/rvas.json:270-271`).
const OFF_PED_CONFIG_FLAGS_BASE: u64 = 0x10;
const OFF_PED_CONFIG_FLAGS_OVERRIDE: u64 = 0x9C;
/// Verified `PLAYER` relationship group hash (`config/rvas.json:66`).
const DEFAULT_REL_GROUP_PLAYER: u32 = 0x6F07_83F5;

/// Resolves the friendly relationship group hash applied to every remote player copy
/// (matches Jason/Lucia's `PLAYER` group, falling back to `COMPANION` if `PLAYER` is unset).
#[inline]
pub fn resolve_friendly_rel_group(rvas: &RvaTable) -> u32 {
    if rvas.rel_group_player != 0 {
        rvas.rel_group_player
    } else if rvas.rel_group_companion != 0 {
        rvas.rel_group_companion
    } else {
        DEFAULT_REL_GROUP_PLAYER
    }
}

#[inline]
fn resolve_optional_override_rva(rvas: &RvaTable, key: &str, fallback: u64) -> u64 {
    if rvas.get_raw(key) == Some(0) {
        0
    } else {
        rvas.get(key).unwrap_or(fallback)
    }
}

/// Sets a single verified `ePedScriptConfigFlags` bit on a live ped copy.
fn set_copy_ped_config_flag(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ent_id: u32,
    flag: u32,
    enable: bool,
) {
    if base == 0 || ent_id == 0 || flag >= 1120 {
        return;
    }
    let fn_comp = resolve_optional_override_rva(
        rvas,
        "get_ped_config_flags_comp",
        RVA_GET_PED_CONFIG_FLAGS_COMP,
    );
    if fn_comp == 0 {
        return;
    }
    // SAFETY: verified 1-arg `get_ped_config_flags_comp(u32 ent_id) -> comp*` (`src/hook.rs:14858`).
    let get_comp: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((base + fn_comp) as usize) };
    let comp = get_comp(ent_id);
    if (comp as usize) < USER_MIN_ADDR {
        return;
    }
    let base_off = rvas
        .get("ped_config_flags_base")
        .unwrap_or(OFF_PED_CONFIG_FLAGS_BASE);
    let override_off = rvas
        .get("ped_config_flags_override")
        .unwrap_or(OFF_PED_CONFIG_FLAGS_OVERRIDE);
    let word_off = u64::from(flag >> 5) * 4;
    let bit = 1u32 << (flag & 31);
    for table_off in [base_off, override_off] {
        let addr = (comp + table_off + word_off) as usize;
        if let Some(cur) = veh_read::<u32>(addr) {
            let next = if enable { cur | bit } else { cur & !bit };
            if next != cur {
                let _ = veh_write::<u32>(addr, next);
            }
        }
    }
}

/// Marks a newly spawned or model-swapped remote player copy as friendly to the local player
/// (same `PLAYER` relationship group as Jason/Lucia + non-enemy ped config flags), so GTA VI's
/// native vehicle entry treats non-story driver copies as friendly companions instead of
/// neutral/hostile NPCs to carjack.
fn configure_friendly_copy_ped(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    copy: &mut CopyHandle,
) -> Option<u32> {
    if ctx.base == 0 || !copy.is_valid() {
        return None;
    }

    // Clear hostile / enemy-to-player ped config flags on every remote copy model.
    // Verified `ePedScriptConfigFlags` (`src/hook.rs:18833-18835`):
    // 183 = PCF_PedIsEnemyToPlayer, 193 = PCF_DontAttackPlayerWithoutWantedLevel,
    // 464 = PCF_CanBeAttackedByFriendlyPed.
    if copy.entity_id != 0 {
        set_copy_ped_config_flag(gt, ctx.base, ctx.rvas, copy.entity_id, 183, false);
        set_copy_ped_config_flag(gt, ctx.base, ctx.rvas, copy.entity_id, 193, true);
        set_copy_ped_config_flag(gt, ctx.base, ctx.rvas, copy.entity_id, 464, false);
    }

    let grp = resolve_friendly_rel_group(ctx.rvas);
    let fn_set_rel = resolve_optional_override_rva(
        ctx.rvas,
        "set_ped_rel_group_hash",
        RVA_SET_PED_REL_GROUP_HASH,
    );
    if grp == 0 || fn_set_rel == 0 {
        return None;
    }
    let handle = copy.ensure_script_handle(gt, ctx)?;
    // SAFETY: verified `PED::SET_PED_RELATIONSHIP_GROUP_HASH(*const ScriptHandle, u32)` (`0x01742A40`).
    let set_rel: extern "system" fn(*const gottwoapples_game::entity::ScriptHandle, u32) =
        unsafe { core::mem::transmute((ctx.base + fn_set_rel) as usize) };
    set_rel(&handle, grp);
    Some(grp)
}

// ---------------------------------------------------------------------------
// Headless unit tests + in-process `mp-server` end-to-end test
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::SessionDriver;
    use crate::net::{NetClient, NetConfig, NetQueues};
    use crate::session::{SessionSnapshot, SessionState, parse_join_target};
    use crate::sync::players::track::{
        IDLE_SEND_INTERVAL, MIN_INTERP_DELAY_MS, PlayerTrack, PushOutcome, SendCadence,
        build_outbound_player_state,
    };
    use crate::sync::world::{self, VehicleCopy};
    use crate::sync::{SyncRegistry, modules};
    use gottwoapples_game::budget::FrameBudget;
    use gottwoapples_game::ped::{LocalPedState, PedDiscreteState};
    use gottwoapples_mp_proto::{ByeReason, PlayerStateMsg};
    use gottwoapples_mp_server::{Config as ServerConfig, start as start_server};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU16, Ordering};
    use tempfile::tempdir;

    static E2E_PORT_OFFSET: AtomicU16 = AtomicU16::new(10);

    fn alloc_e2e_port() -> u16 {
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
        let offset = E2E_PORT_OFFSET.fetch_add(1, Ordering::Relaxed) % count;
        base + offset
    }

    fn test_start_info(local_id: u16) -> SessionStartInfo {
        SessionStartInfo {
            local_player_id: local_id,
            local_player_name: format!("Player{local_id}"),
            server_name: "Test Lobby".into(),
            host_name: "Host".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: gottwoapples_mp_proto::caps::ALL_V3,
            is_hosting: local_id == 1,
        }
    }

    fn make_on_foot_state(pos: [f32; 3], vel: [f32; 3], heading_deg: f32) -> PlayerState {
        PlayerState {
            pos,
            vel,
            heading_deg,
            move_blend_ratio: 1.5,
            model_hash: 0x6b13_b6b4_3f95_9856,
            weapon_hash: 0,
            flags: pflag::ON_FOOT,
            vehicle_net_id: 0,
            seat: 0,
            state_id: PlayerDiscreteState::Run,
            aim_target: None,
        }
    }

    // -----------------------------------------------------------------------
    // 1. Send-rate logic (30 Hz on change, >= 5 Hz idle) & vehicle flag mapping
    // -----------------------------------------------------------------------

    #[test]
    fn send_cadence_enforces_30hz_on_change_and_5hz_when_idle() {
        let mut cadence = SendCadence::new(30);
        let t0 = Instant::now();
        let s0 = make_on_foot_state([10.0, 20.0, 5.0], [0.0; 3], 90.0);

        // First sample always sends immediately.
        assert!(cadence.should_send(t0, &s0));
        cadence.mark_sent(t0, s0);

        // Unchanged state at 34 ms (30 Hz period) does NOT send when idle.
        assert!(!cadence.should_send(t0 + Duration::from_millis(34), &s0));
        assert!(!cadence.should_send(t0 + Duration::from_millis(199), &s0));

        // Unchanged state at 200 ms (5 Hz heartbeat) DOES send.
        assert!(cadence.should_send(t0 + IDLE_SEND_INTERVAL, &s0));

        // Changed state before 33.3 ms is rate-limited (no 120 Hz flooding).
        let s_moved = make_on_foot_state([10.5, 20.0, 5.0], [3.0, 0.0, 0.0], 90.0);
        assert!(!cadence.should_send(t0 + Duration::from_millis(16), &s_moved));

        // Changed state at >= 34 ms sends immediately at 30 Hz.
        assert!(cadence.should_send(t0 + Duration::from_millis(34), &s_moved));
        cadence.mark_sent(t0 + Duration::from_millis(34), s_moved);

        // Flag / discrete state change also triggers at 30 Hz.
        let mut s_jump = s_moved;
        s_jump.state_id = PlayerDiscreteState::Jumping;
        s_jump.flags |= pflag::IN_AIR;
        assert!(cadence.should_send(t0 + Duration::from_millis(68), &s_jump));
    }

    #[test]
    fn outbound_player_state_populates_vehicle_net_id_and_unknown_vehicle_fallback() {
        let mut local = LocalPedState {
            pos: [100.0, 200.0, 10.0],
            heading_deg: 45.0,
            vel: [12.0, 0.0, 0.0],
            move_blend_ratio: 0.0,
            on_foot: true,
            vehicle_ptr: 0,
            seat: 0,
            flags: pflag::ON_FOOT,
            state_id: PedDiscreteState::Idle,
            model_hash: 0xABCD,
            ..LocalPedState::default()
        };

        // 1. On foot: ON_FOOT set, IN_VEHICLE clear, net_id=0, seat=0.
        let p_foot = build_outbound_player_state(&local, None);
        assert!(p_foot.has_flag(pflag::ON_FOOT));
        assert!(!p_foot.in_vehicle());
        assert_eq!(p_foot.vehicle_net_id, 0);
        assert_eq!(p_foot.seat, 0);

        // 2. Seated in a vehicle whose vehicle_net_id has been assigned by vehicles.rs.
        local.on_foot = false;
        local.vehicle_ptr = 0x2000_9000;
        local.seat = 2;
        let p_known = build_outbound_player_state(&local, Some((77, 1)));
        assert!(!p_known.has_flag(pflag::ON_FOOT));
        assert!(p_known.in_vehicle());
        assert_eq!(p_known.vehicle_net_id, 77);
        assert_eq!(p_known.seat, 1);
        assert_eq!(p_known.state_id, PlayerDiscreteState::InVehicle);
        assert!(p_known.is_valid());

        // 3. Seated in a vehicle BEFORE vehicles.rs assigns a net id -> on-foot-less "in vehicle, unknown".
        let p_unknown = build_outbound_player_state(&local, None);
        assert!(!p_unknown.has_flag(pflag::ON_FOOT));
        assert!(p_unknown.in_vehicle());
        assert_eq!(p_unknown.vehicle_net_id, 0);
        assert_eq!(p_unknown.seat, 2);
        assert_eq!(p_unknown.state_id, PlayerDiscreteState::InVehicle);
        assert!(p_unknown.is_valid());
    }

    // -----------------------------------------------------------------------
    // 2. Seq / timestamp ordering, drop-old, and ~100 ms Hermite interpolation
    // -----------------------------------------------------------------------

    #[test]
    fn track_orders_by_seq_and_timestamp_drops_old_and_interpolates_100ms_behind() {
        let mut track = PlayerTrack::new();
        let t0 = Instant::now();

        // Push 5 states at 30 Hz (0, 33, 66, 100, 133 ms) moving +X at 10 m/s.
        let times = [0u32, 33, 66, 100, 133];
        for (idx, &ts) in times.iter().enumerate() {
            let x = (ts as f32) * 0.01; // 10 m/s
            let st = make_on_foot_state([x, 0.0, 5.0], [10.0, 0.0, 0.0], 270.0);
            let res = track.push(
                (idx as u16) + 10,
                1000 + ts,
                st,
                f64::from(ts),
                t0 + Duration::from_millis(u64::from(ts)),
            );
            assert_eq!(res, PushOutcome::Added);
        }

        // Duplicate seq dropped.
        let dup = make_on_foot_state([99.0, 0.0, 5.0], [0.0; 3], 0.0);
        assert_eq!(
            track.push(14, 1133, dup, 133.0, t0 + Duration::from_millis(133)),
            PushOutcome::DroppedOld
        );

        // Out-of-order older seq dropped.
        assert_eq!(
            track.push(12, 1150, dup, 150.0, t0 + Duration::from_millis(150)),
            PushOutcome::DroppedOld
        );

        // Newer seq with backward timestamp dropped.
        assert_eq!(
            track.push(15, 1100, dup, 150.0, t0 + Duration::from_millis(150)),
            PushOutcome::DroppedOld
        );
        assert_eq!(track.last_seq(), Some(14));

        // Sample at local_now = 150 ms -> ~100 ms behind = sender time ~1050 ms -> x ≈ 0.50 m.
        assert!((track.delay_ms() - MIN_INTERP_DELAY_MS).abs() < 1e-3);
        let s = track.sample(150.0).expect("sampled");
        assert!(s.snapped, "first sample should mark snapped");
        assert!(!s.extrapolating);
        assert!((s.state.pos[0] - 0.50).abs() < 0.05, "pos={:?}", s.state.pos);
        assert!((s.state.vel[0] - 10.0).abs() < 0.2, "vel={:?}", s.state.vel);

        // Second sample advances smoothly without snapping.
        let s2 = track.sample(166.0).expect("sampled2");
        assert!(!s2.snapped);
        assert!(s2.state.pos[0] > s.state.pos[0]);

        // Wrapping u16 sequence number (65535 -> 0 -> 1) accepted cleanly.
        let mut wrap_track = PlayerTrack::new();
        let st_a = make_on_foot_state([0.0, 0.0, 0.0], [0.0; 3], 0.0);
        assert_eq!(wrap_track.push(65535, 100, st_a, 0.0, t0), PushOutcome::Added);
        assert_eq!(wrap_track.push(0, 133, st_a, 33.0, t0), PushOutcome::Added);
        assert_eq!(wrap_track.push(65535, 150, st_a, 50.0, t0), PushOutcome::DroppedOld);
        assert_eq!(wrap_track.push(1, 166, st_a, 66.0, t0), PushOutcome::Added);

        // Huge teleport resets history and signals Jumped + snapped on next sample.
        let far = make_on_foot_state([500.0, 500.0, 20.0], [0.0; 3], 0.0);
        assert_eq!(
            track.push(16, 1166, far, 166.0, t0 + Duration::from_millis(166)),
            PushOutcome::Jumped
        );
        let jumped = track.sample(200.0).expect("jumped sample");
        assert!(jumped.snapped);
        assert_eq!(jumped.state.pos, [500.0, 500.0, 20.0]);

        // Bounded extrapolation (> 250 ms past newest state holds with zero velocity) + jump edge capture.
        let mut jump_track = PlayerTrack::new();
        let run_st = make_on_foot_state([0.0, 0.0, 0.0], [4.0, 0.0, 0.0], 270.0);
        let mut jump_st = make_on_foot_state([0.4, 0.0, 0.0], [4.0, 0.0, 2.0], 270.0);
        jump_st.state_id = PlayerDiscreteState::Jumping;
        jump_st.flags |= pflag::IN_AIR;
        assert_eq!(jump_track.push(1, 100, run_st, 0.0, t0), PushOutcome::Added);
        assert_eq!(jump_track.push(2, 200, jump_st, 100.0, t0), PushOutcome::Added);
        let at_jump = jump_track.sample(200.0).expect("at jump");
        assert!(at_jump.takeoff.is_some(), "takeoff event should be captured");
        let held = jump_track.sample(800.0).expect("extrapolated past cap");
        assert!(held.extrapolating);
        assert_eq!(held.state.vel, [0.0, 0.0, 0.0]);
        assert!((held.state.pos[0] - (0.4 + 4.0 * 0.25)).abs() < 1e-3);
    }

    // -----------------------------------------------------------------------
    // 3. Copy lifecycle: spawn once, timeout despawn (8s), leave despawn, session end
    // -----------------------------------------------------------------------

    #[test]
    fn copy_lifecycle_spawn_once_timeout_leave_and_session_end_clears_world() {
        world::clear();
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp.log");
        let prof_path = dir.path().join("profile.log");
        let log = LogHandle::start(log_path.clone(), prof_path.clone());

        let mut module = PlayerSyncModule::new(Some(log.clone()));
        module.on_session_start(&test_start_info(1));

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let t0 = Instant::now();

        // Receive multiple states for player 2 -> registers ONCE in world.player_copies.
        for seq in 1..=5u16 {
            module.on_message(&InboundMsg::PlayerState {
                seq,
                timestamp_ms: u32::from(seq) * 33,
                msg: PlayerStateMsg {
                    player_id: 2,
                    state: make_on_foot_state([seq as f32, 0.0, 10.0], [1.0, 0.0, 0.0], 0.0),
                },
            });
        }
        // Own local_player_id (1) must be ignored.
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 33,
            msg: PlayerStateMsg {
                player_id: 1,
                state: make_on_foot_state([0.0; 3], [0.0; 3], 0.0),
            },
        });
        assert_eq!(module.remote_player_count(), 1);
        with_world(|w| {
            assert_eq!(w.player_copies.len(), 1);
            assert!(w.player_copies.contains_key(&2));
        });

        // Player 3 joins & sends state, then leaves via RosterChange::Left -> despawned immediately.
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 50,
            msg: PlayerStateMsg {
                player_id: 3,
                state: make_on_foot_state([20.0, 0.0, 10.0], [0.0; 3], 0.0),
            },
        });
        assert_eq!(module.remote_player_count(), 2);
        module.on_roster_change(
            &RosterChange::Left {
                player_id: 3,
                name: "Alex".into(),
                reason: ByeReason::Leaving,
            },
            &[],
        );
        assert_eq!(module.remote_player_count(), 1);
        with_world(|w| {
            assert!(!w.player_copies.contains_key(&3));
            assert!(w.player_copies.contains_key(&2));
        });

        // Tick at +4 s: player 2 is still alive (< 8 s timeout).
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &snap,
            now: t0 + Duration::from_secs(4),
            dt_secs: 0.016,
            logger: Some(&log),
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_player_count(), 1);
        assert!(module.remote_sampled_target(2).is_some());

        // Tick at +9 s: player 2 times out (>= 8 s without states) and profiler flushes 5 s line.
        let mut budget2 = FrameBudget::start_frame();
        let mut ctx2 = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget2,
            outbound: &outbound,
            session: &snap,
            now: t0 + Duration::from_secs(9),
            dt_secs: 0.016,
            logger: Some(&log),
        };
        module.on_tick(&mut ctx2);
        assert_eq!(module.remote_player_count(), 0);
        with_world(|w| assert!(w.player_copies.is_empty()));

        // Player 4 arrives, then session ends -> clears world.player_copies cleanly.
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 100,
            msg: PlayerStateMsg {
                player_id: 4,
                state: make_on_foot_state([50.0, 50.0, 10.0], [0.0; 3], 180.0),
            },
        });
        assert_eq!(module.remote_player_count(), 1);
        with_world(|w| assert!(w.player_copies.contains_key(&4)));

        module.on_session_end("Disconnected");
        assert_eq!(module.remote_player_count(), 0);
        with_world(|w| assert!(w.player_copies.is_empty()));

        log.shutdown();
        let main_log = std::fs::read_to_string(&log_path).expect("read mp.log");
        assert!(main_log.contains("player left"), "{main_log}");
        assert!(main_log.contains("timeout (8s without states)"), "{main_log}");
        assert!(main_log.contains("session ended"), "{main_log}");

        let prof_log = std::fs::read_to_string(&prof_path).expect("read profile.log");
        assert!(prof_log.contains("sync_players(5s):"), "{prof_log}");
        assert!(prof_log.contains("states_in 6"), "{prof_log}");
    }

    // -----------------------------------------------------------------------
    // 4. Seat / vehicle decision table
    // -----------------------------------------------------------------------

    #[test]
    fn seat_vehicle_decision_table_covers_all_transitions() {
        let pos = [10.0, 20.0, 5.0];
        let base = SeatInput {
            remote_in_vehicle: false,
            vehicle_net_id: 0,
            seat: 0,
            resolved_vehicle_entity: None,
            vehicle_is_live: false,
            currently_seated_veh: 0,
            currently_seated_net_id: None,
            currently_seated_seat: None,
            currently_hidden: false,
            local_occupies_same_seat: false,
            seat_retry_due: true,
            target_pos: pos,
            seated_vehicle_live: false,
            seat_lost_grace: false,
            seat_exit_grace: false,
        };

        // 1. Plain on foot.
        assert_eq!(decide_vehicle_seat(&base), SeatDecision::OnFoot);
        assert!(decide_vehicle_seat(&base).run_on_foot_movement());

        // 2. Remote enters vehicle whose copy IS spawned -> WarpIntoSeat immediately.
        let enter_live = SeatInput {
            remote_in_vehicle: true,
            vehicle_net_id: 42,
            seat: 0,
            resolved_vehicle_entity: Some(0x2000_5000),
            vehicle_is_live: true,
            ..base
        };
        assert_eq!(
            decide_vehicle_seat(&enter_live),
            SeatDecision::WarpIntoSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
                unhide_first: false,
            }
        );

        // 3. Already seated in same (veh, seat) -> KeepInSeat (skip on-foot walk).
        let keep = SeatInput {
            currently_seated_veh: 0x2000_5000,
            currently_seated_net_id: Some(42),
            currently_seated_seat: Some(0),
            ..enter_live
        };
        assert_eq!(
            decide_vehicle_seat(&keep),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );
        assert!(!decide_vehicle_seat(&keep).run_on_foot_movement());

        // 4. Switches seat inside same vehicle -> WarpIntoSeat to new seat.
        let switch_seat = SeatInput { seat: 1, ..keep };
        assert_eq!(
            decide_vehicle_seat(&switch_seat),
            SeatDecision::WarpIntoSeat {
                veh_entity: 0x2000_5000,
                seat: 1,
                unhide_first: false,
            }
        );

        // 5. Remote enters vehicle whose copy is NOT spawned yet -> HideNearPosition.
        let wait_car = SeatInput {
            remote_in_vehicle: true,
            vehicle_net_id: 99,
            seat: 0,
            resolved_vehicle_entity: None,
            vehicle_is_live: false,
            ..base
        };
        assert_eq!(
            decide_vehicle_seat(&wait_car),
            SeatDecision::HideNearPosition {
                pos,
                apply_hide_flags: true,
            }
        );

        // 6. Vehicle copy spawns while ped was hidden -> WarpIntoSeat with unhide_first = true.
        let car_arrived = SeatInput {
            resolved_vehicle_entity: Some(0x2000_6000),
            vehicle_is_live: true,
            currently_hidden: true,
            ..wait_car
        };
        assert_eq!(
            decide_vehicle_seat(&car_arrived),
            SeatDecision::WarpIntoSeat {
                veh_entity: 0x2000_6000,
                seat: 0,
                unhide_first: true,
            }
        );

        // 6b. Failed warp cooling down while hidden must NOT flicker visible every frame.
        let cooling_hidden = SeatInput {
            seat_retry_due: false,
            ..car_arrived
        };
        assert_eq!(
            decide_vehicle_seat(&cooling_hidden),
            SeatDecision::HideNearPosition {
                pos,
                apply_hide_flags: false,
            }
        );

        // 7. Vehicle copy despawns while ped was seated -> DetachAndHide.
        let car_gone = SeatInput {
            resolved_vehicle_entity: None,
            vehicle_is_live: false,
            ..keep
        };
        assert_eq!(
            decide_vehicle_seat(&car_gone),
            SeatDecision::DetachAndHide { pos }
        );

        // 7b. Lookup gap for the SAME live vehicle (even past 2 s SEAT_LOST_GRACE) -> stay seated!
        //     Fixes Andy blinking out of 0x262d82240 when world.vehicle_entity(65537) misses while
        //     the seated car itself is still live.
        let lookup_gap = SeatInput {
            seated_vehicle_live: true,
            seat_lost_grace: true,
            ..car_gone
        };
        assert_eq!(
            decide_vehicle_seat(&lookup_gap),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );
        let gap_past_grace_same_veh = SeatInput {
            seat_lost_grace: false,
            ..lookup_gap
        };
        assert_eq!(
            decide_vehicle_seat(&gap_past_grace_same_veh),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );

        // 7c. Remote still reports in_vehicle with net_id == 0 (briefly missing net_id) while
        //     the seated car is live -> stay seated even past SEAT_LOST_GRACE.
        let missing_net_id = SeatInput {
            vehicle_net_id: 0,
            seat_lost_grace: false,
            ..lookup_gap
        };
        assert_eq!(
            decide_vehicle_seat(&missing_net_id),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );

        // 7d. Remote switched to a DIFFERENT unresolved vehicle net_id -> stay seated during
        //     SEAT_LOST_GRACE, then DetachAndHide once grace expires.
        let switched_other_veh = SeatInput {
            vehicle_net_id: 99,
            currently_seated_net_id: Some(42),
            seated_vehicle_live: true,
            seat_lost_grace: true,
            ..car_gone
        };
        assert_eq!(
            decide_vehicle_seat(&switched_other_veh),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );
        let switched_other_expired = SeatInput {
            seat_lost_grace: false,
            ..switched_other_veh
        };
        assert_eq!(
            decide_vehicle_seat(&switched_other_expired),
            SeatDecision::DetachAndHide { pos }
        );

        // 7e. Brief `!remote_in_vehicle` packet flicker while the seated car is live -> stay seated
        //     during SEAT_EXIT_GRACE, then DetachToOnFoot once the remote really left the car.
        let brief_exit_flicker = SeatInput {
            remote_in_vehicle: false,
            currently_seated_veh: 0x2000_5000,
            currently_seated_net_id: Some(42),
            currently_seated_seat: Some(0),
            seated_vehicle_live: true,
            seat_exit_grace: true,
            ..base
        };
        assert_eq!(
            decide_vehicle_seat(&brief_exit_flicker),
            SeatDecision::KeepInSeat {
                veh_entity: 0x2000_5000,
                seat: 0,
            }
        );
        let real_exit_after_grace = SeatInput {
            seat_exit_grace: false,
            ..brief_exit_flicker
        };
        assert_eq!(
            decide_vehicle_seat(&real_exit_after_grace),
            SeatDecision::DetachToOnFoot { unhide: false }
        );

        // 7f. Local player occupies same seat while seated in live car with lookup miss -> DetachAndHide.
        let seated_conflict = SeatInput {
            local_occupies_same_seat: true,
            ..gap_past_grace_same_veh
        };
        assert_eq!(
            decide_vehicle_seat(&seated_conflict),
            SeatDecision::DetachAndHide { pos }
        );

        // 8. Remote exits vehicle from seated (no exit grace) -> DetachToOnFoot.
        let exit_car = SeatInput {
            remote_in_vehicle: false,
            currently_seated_veh: 0x2000_5000,
            currently_seated_net_id: Some(42),
            currently_seated_seat: Some(0),
            ..base
        };
        assert_eq!(
            decide_vehicle_seat(&exit_car),
            SeatDecision::DetachToOnFoot { unhide: false }
        );
        assert!(decide_vehicle_seat(&exit_car).run_on_foot_movement());

        // 9. Remote exits vehicle while hidden waiting for car -> UnhideToOnFoot.
        let exit_hidden = SeatInput {
            remote_in_vehicle: false,
            currently_hidden: true,
            ..base
        };
        assert_eq!(
            decide_vehicle_seat(&exit_hidden),
            SeatDecision::UnhideToOnFoot
        );

        // 10. Local player occupies same (net_id, seat) -> hide instead of ejecting local player.
        let conflict = SeatInput {
            local_occupies_same_seat: true,
            ..enter_live
        };
        assert_eq!(
            decide_vehicle_seat(&conflict),
            SeatDecision::HideNearPosition {
                pos,
                apply_hide_flags: true,
            }
        );

        // Sanity check world.vehicle_entity integration with VehicleCopy.
        world::clear();
        with_world(|w| {
            w.vehicle_copies.insert(
                42,
                VehicleCopy {
                    entity: 0x2000_5000,
                    owner_id: 2,
                    model: 0x1234,
                },
            );
            assert_eq!(w.vehicle_entity(42), Some(0x2000_5000));
            assert_eq!(w.vehicle_entity(99), None);
        });
        world::clear();
    }

    // -----------------------------------------------------------------------
    // 6. E2E test through in-process `mp-server`: two headless clients
    // -----------------------------------------------------------------------

    #[test]
    fn e2e_in_process_server_player_sync_module_tracks_remote_player() {
        world::clear();
        // Verify default `modules()` registers `players`.
        assert!(modules().iter().any(|m| m.name() == "players"));

        let port = alloc_e2e_port();
        let server = start_server(ServerConfig {
            name: "PlayerSync E2E".into(),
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

        // Shared probe inside a wrapper SyncModule so Bob's real `PlayerSyncModule` can be inspected.
        struct InspectablePlayers {
            inner: PlayerSyncModule,
            last_target: Arc<std::sync::Mutex<Option<SampledPlayerState>>>,
            remote_count: Arc<std::sync::Mutex<usize>>,
        }
        impl SyncModule for InspectablePlayers {
            fn name(&self) -> &'static str {
                self.inner.name()
            }
            fn on_session_start(&mut self, info: &SessionStartInfo) {
                self.inner.on_session_start(info);
            }
            fn on_session_end(&mut self, reason: &str) {
                self.inner.on_session_end(reason);
                *self.remote_count.lock().unwrap() = self.inner.remote_player_count();
            }
            fn on_message(&mut self, msg: &InboundMsg) {
                self.inner.on_message(msg);
            }
            fn on_roster_change(&mut self, change: &RosterChange, roster: &[RosterPlayer]) {
                self.inner.on_roster_change(change, roster);
            }
            fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
                self.inner.on_tick(ctx);
                *self.remote_count.lock().unwrap() = self.inner.remote_player_count();
                // Capture first remote player's sampled track target.
                if let Some((&id, _)) = self.inner.remotes.iter().next() {
                    *self.last_target.lock().unwrap() = self.inner.remote_sampled_target(id);
                }
            }
        }

        let target = parse_join_target(&addr).expect("parse addr");
        let alice_net = NetClient::connect(target.clone(), "Alice".into(), cfg.clone(), None, None)
            .expect("alice connect");
        let bob_net =
            NetClient::connect(target, "Bob".into(), cfg, None, None).expect("bob connect");

        let mut alice_driver = SessionDriver::new(SyncRegistry::with_defaults(None), None);
        alice_driver.attach_direct(Arc::clone(alice_net.queues()), &addr, "Alice", true);

        let bob_last_target = Arc::new(std::sync::Mutex::new(None));
        let bob_remote_count = Arc::new(std::sync::Mutex::new(0));
        let bob_reg = SyncRegistry::new(
            vec![Box::new(InspectablePlayers {
                inner: PlayerSyncModule::new(None),
                last_target: Arc::clone(&bob_last_target),
                remote_count: Arc::clone(&bob_remote_count),
            })],
            None,
        );
        let mut bob_driver = SessionDriver::new(bob_reg, None);
        bob_driver.attach_direct(Arc::clone(bob_net.queues()), &addr, "Bob", false);

        let rvas = RvaTable::default();

        // Wait for both clients to connect and see each other in the roster.
        let connect_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < connect_deadline {
            let now = Instant::now();
            let mut b1 = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b1, None, now);
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, now);
            if alice_driver.session().is_connected()
                && bob_driver.session().is_connected()
                && bob_driver.session().roster.len() == 2
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(alice_driver.session().state, SessionState::Connected);
        assert_eq!(bob_driver.session().state, SessionState::Connected);

        // Alice sends a stream of PlayerStates along +X at 30 Hz.
        let alice_out = alice_driver.outbound().unwrap().clone();
        for step in 0..6u32 {
            let x = 200.0 + (step as f32) * 0.4;
            let st = make_on_foot_state([x, -150.0, 14.0], [12.0, 0.0, 0.0], 270.0);
            assert!(alice_out.send_player_state(st));
            let now = Instant::now();
            let mut b1 = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b1, None, now);
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, now);
            std::thread::sleep(Duration::from_millis(33));
        }

        // Wait briefly for Bob's PlayerSyncModule to receive and sample Alice's track.
        let track_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < track_deadline {
            let now = Instant::now();
            let mut b1 = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b1, None, now);
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, now);
            if let Some(sampled) = *bob_last_target.lock().unwrap()
                && sampled.state.pos[0] >= 200.0
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let sampled = bob_last_target
            .lock()
            .unwrap()
            .expect("Bob's PlayerSyncModule must see Alice's sampled target track");
        let alice_id = alice_driver.session().local_player_id;
        assert_eq!(*bob_remote_count.lock().unwrap(), 1);
        with_world(|w| assert!(w.player_copies.contains_key(&alice_id)));
        assert!(
            (200.0..=206.0).contains(&sampled.state.pos[0]),
            "unexpected sampled pos: {:?}",
            sampled.state.pos
        );
        assert!((sampled.state.pos[1] - (-150.0)).abs() < 0.1);
        assert!((sampled.state.pos[2] - 14.0).abs() < 0.1);

        // Alice leaves cleanly -> Bob's PlayerSyncModule drops her track and clears world.player_copies.
        alice_net.leave();
        // Detach only after Bob observes PlayerLeft so we specifically test Bob's leave despawn path.
        let leave_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < leave_deadline {
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, Instant::now());
            if *bob_remote_count.lock().unwrap() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*bob_remote_count.lock().unwrap(), 0);
        with_world(|w| assert!(w.player_copies.is_empty()));

        alice_driver.detach_direct("Left");
        bob_net.leave();
        bob_driver.detach_direct("Left");
        server.stop().expect("stop server cleanly");
    }

    // -----------------------------------------------------------------------
    // 7. End-to-end recorded jump / climb / vault playback through PlayerTrack
    // -----------------------------------------------------------------------

    #[test]
    fn send_cadence_sends_takeoff_rising_edge_immediately_without_breaking_30hz_throttle() {
        let mut cadence = SendCadence::new(30);
        let t0 = Instant::now();
        let run = make_on_foot_state([10.0, 20.0, 5.0], [4.0, 0.0, 0.0], 270.0);
        assert!(cadence.should_send(t0, &run));
        cadence.mark_sent(t0, run);

        // Ordinary running motion inside 33 ms active interval is still throttled.
        let run2 = make_on_foot_state([10.1, 20.0, 5.0], [4.0, 0.0, 0.0], 270.0);
        assert!(!cadence.should_send(t0 + Duration::from_millis(16), &run2));

        // Jump rising edge inside 16 ms sends immediately to preserve exact take-off pose.
        let mut jump = run2;
        jump.state_id = PlayerDiscreteState::Jumping;
        jump.flags |= pflag::IN_AIR;
        assert!(cadence.should_send(t0 + Duration::from_millis(16), &jump));
        cadence.mark_sent(t0 + Duration::from_millis(16), jump);

        // Sustained Jumping on the very next frame (no longer a rising edge) respects 30 Hz.
        let mut jump2 = jump;
        jump2.pos[2] += 0.1;
        assert!(!cadence.should_send(t0 + Duration::from_millis(24), &jump2));

        // Climb / vault rising edge also sends immediately.
        let mut climb = jump2;
        climb.state_id = PlayerDiscreteState::Climbing;
        assert!(cadence.should_send(t0 + Duration::from_millis(24), &climb));
    }

    #[test]
    fn recorded_jump_and_climb_tracks_produce_one_task_and_zero_snaps() {
        use gottwoapples_game::ped::{
            AIR_TRIGGER_MAX_DIST_M, AirAction, AirInput, AirTracker, DEFAULT_DT_S, DiscreteEvent,
            LocoInput, LocoSettings, MovementDecision, PedOrderBudget, PedOrderTier,
            RemotePedTarget, WalkHold, Walker, detect_discrete_transitions, plan_copy_movement,
        };

        let t0 = Instant::now();

        // --- A. Recorded jump sequence: run -> take-off -> air -> land -> run ---
        let mut track = PlayerTrack::new();
        let mut seq = 1u16;
        // 30 Hz recorded packets across 0..=1200 ms:
        //   0..=264 ms  : running at 4.0 m/s
        // 297..=528 ms  : Jumping (take-off at 297 ms)
        // 561..=693 ms  : Falling (descending)
        // 726..=1200 ms : landed, running at 4.0 m/s
        for step in 0..=36u32 {
            let ts_ms = step * 33;
            let t_s = (ts_ms as f32) / 1000.0;
            let x = 4.0 * t_s;
            let (z, vz, state_id, flags) = if ts_ms < 297 {
                (10.0, 0.0, PlayerDiscreteState::Run, pflag::ON_FOOT)
            } else if ts_ms <= 528 {
                let at = ((ts_ms - 297) as f32) / 1000.0;
                (
                    10.0 + 4.0 * at - 4.9 * at * at,
                    4.0 - 9.8 * at,
                    PlayerDiscreteState::Jumping,
                    pflag::ON_FOOT | pflag::IN_AIR,
                )
            } else if ts_ms <= 693 {
                let at = ((ts_ms - 297) as f32) / 1000.0;
                (
                    (10.0 + 4.0 * at - 4.9 * at * at).max(10.0),
                    -2.5,
                    PlayerDiscreteState::Falling,
                    pflag::ON_FOOT | pflag::IN_AIR,
                )
            } else {
                (10.0, 0.0, PlayerDiscreteState::Run, pflag::ON_FOOT)
            };
            let st = PlayerState {
                pos: [x, 0.0, z],
                vel: [4.0, 0.0, vz],
                heading_deg: 270.0,
                move_blend_ratio: 2.0,
                model_hash: 0x6b13_b6b4_3f95_9856,
                weapon_hash: 0,
                flags,
                vehicle_net_id: 0,
                seat: 0,
                state_id,
                aim_target: None,
            };
            let outcome = track.push(
                seq,
                1000 + ts_ms,
                st,
                f64::from(ts_ms),
                t0 + Duration::from_millis(u64::from(ts_ms)),
            );
            assert_eq!(
                outcome,
                PushOutcome::Added,
                "recorded jump packet at {ts_ms} ms must never trigger PushOutcome::Jumped"
            );
            seq += 1;
        }

        // Play back at 60 Hz from local_now = 150 ms to 1250 ms (after initial spawn sample).
        let settings = LocoSettings::DEFAULT;
        let mut budget = PedOrderBudget::default();
        let mut walker = Walker::default();
        let mut air = AirTracker::default();
        let mut here = [0.2f32, 0.0, 10.0];
        let mut prev_target: Option<RemotePedTarget> = None;
        let mut jump_triggers = 0u32;
        let mut climb_triggers = 0u32;
        let mut snaps = 0u32;
        let mut jump_engaged_until_ms = 0.0f64;

        for frame in 1u64..=68 {
            let local_ms = 150.0 + (frame as f64) * (1000.0 / 60.0);
            let sampled = track.sample(local_ms).expect("sampled");
            let mut target = sampled.to_remote_target();
            if frame == 1 {
                // First spawn frame places the copy directly at target.pos.
                here = target.pos;
                target.snapped = false;
            }
            let prev = prev_target.unwrap_or_else(|| RemotePedTarget {
                takeoff: target.takeoff,
                state_id: target.state_id,
                discrete_flags: target.discrete_flags,
                ..RemotePedTarget::default()
            });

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

            let copy_air = jump_engaged_until_ms > 0.0 && target.timestamp_ms <= jump_engaged_until_ms;
            let air_plan = air.step(&AirInput {
                frame,
                now_ms: target.timestamp_ms,
                enabled: true,
                on_foot: true,
                blocked: false,
                jump_edge,
                climb_edge,
                remote_discrete: target.discrete_flags,
                here,
                copy_jumping: copy_air,
                copy_climbing_or_vaulting: false,
                copy_falling: false,
                copy_in_air: copy_air,
                has_task_jump: true,
                has_task_climb: true,
            });

            match air_plan.action {
                AirAction::TriggerJump { align_pos, .. } => {
                    jump_triggers += 1;
                    assert!(dist_3d(here, align_pos) <= AIR_TRIGGER_MAX_DIST_M);
                    here = align_pos;
                    jump_engaged_until_ms = target.timestamp_ms + 380.0;
                    walker.forget();
                }
                AirAction::TriggerClimb { .. } => {
                    climb_triggers += 1;
                }
                AirAction::Landed => {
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
                    snapped: target.snapped,
                    task_ended: false,
                    actual_speed_mps: Some(4.0),
                    actual_mbr: Some(2.0),
                },
                &mut walker,
                &mut budget,
                PedOrderTier::Friend,
            ) {
                MovementDecision::Hold(step) => {
                    if let Some((p, _)) = step.light_pos {
                        here = p;
                    } else {
                        here[0] += 4.0 * DEFAULT_DT_S;
                    }
                }
                MovementDecision::Walk(plan) => {
                    if plan.snap.is_some() {
                        snaps += 1;
                    }
                    here[0] += 4.0 * DEFAULT_DT_S;
                    here[2] = target.pos[2];
                }
            }
            prev_target = Some(target);
        }

        assert_eq!(jump_triggers, 1, "recorded jump track must fire TASK_JUMP exactly once");
        assert_eq!(climb_triggers, 0);
        assert_eq!(snaps, 0, "recorded jump track must produce zero snaps");

        // --- B. Recorded climb/vault sequence through PlayerTrack ---
        let mut climb_track = PlayerTrack::new();
        for step in 0..=30u32 {
            let ts_ms = step * 33;
            let (pos, vel, state_id, flags) = if ts_ms < 231 {
                let x = 2.0 * (ts_ms as f32) / 1000.0;
                ([x, 0.0, 5.0], [2.0, 0.0, 0.0], PlayerDiscreteState::Run, pflag::ON_FOOT)
            } else if ts_ms <= 594 {
                let frac = ((ts_ms - 231) as f32) / 363.0;
                (
                    [0.46 + frac * 1.1, 0.0, 5.0 + frac * 1.3],
                    [1.5, 0.0, 1.5],
                    PlayerDiscreteState::Vaulting,
                    pflag::ON_FOOT | pflag::IN_AIR,
                )
            } else if ts_ms == 627 {
                // Trailing Jumping packet at end of CTaskJump vault: must NOT emit a Jump!
                (
                    [1.6, 0.0, 6.3],
                    [2.0, 0.0, 0.0],
                    PlayerDiscreteState::Jumping,
                    pflag::ON_FOOT,
                )
            } else {
                let x = 1.6 + 2.0 * ((ts_ms - 627) as f32) / 1000.0;
                ([x, 0.0, 6.3], [2.0, 0.0, 0.0], PlayerDiscreteState::Run, pflag::ON_FOOT)
            };
            let st = PlayerState {
                pos,
                vel,
                heading_deg: 270.0,
                move_blend_ratio: 1.5,
                model_hash: 0x6b13_b6b4_3f95_9856,
                weapon_hash: 0,
                flags,
                vehicle_net_id: 0,
                seat: 0,
                state_id,
                aim_target: None,
            };
            assert_eq!(
                climb_track.push(
                    (step as u16) + 1,
                    2000 + ts_ms,
                    st,
                    f64::from(ts_ms),
                    t0 + Duration::from_millis(u64::from(ts_ms)),
                ),
                PushOutcome::Added
            );
        }

        let mut walker_c = Walker::default();
        let mut air_c = AirTracker::default();
        let mut here_c = [0.0f32, 0.0, 5.0];
        let mut prev_c: Option<RemotePedTarget> = None;
        let mut climb_count = 0u32;
        let mut jump_count = 0u32;
        let mut climb_snaps = 0u32;
        let mut climb_engaged_until_ms = 0.0f64;

        for frame in 1u64..=60 {
            let local_ms = 130.0 + (frame as f64) * (1000.0 / 60.0);
            let sampled = climb_track.sample(local_ms).expect("climb sampled");
            let mut target = sampled.to_remote_target();
            if frame == 1 {
                here_c = target.pos;
                target.snapped = false;
            }
            let prev = prev_c.unwrap_or_else(|| RemotePedTarget {
                takeoff: target.takeoff,
                state_id: target.state_id,
                discrete_flags: target.discrete_flags,
                ..RemotePedTarget::default()
            });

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

            let copy_climb =
                climb_engaged_until_ms > 0.0 && target.timestamp_ms <= climb_engaged_until_ms;
            let air_plan = air_c.step(&AirInput {
                frame,
                now_ms: target.timestamp_ms,
                enabled: true,
                on_foot: true,
                blocked: false,
                jump_edge,
                climb_edge,
                remote_discrete: target.discrete_flags,
                here: here_c,
                copy_jumping: false,
                copy_climbing_or_vaulting: copy_climb,
                copy_falling: false,
                copy_in_air: copy_climb,
                has_task_jump: true,
                has_task_climb: true,
            });

            match air_plan.action {
                AirAction::TriggerClimb { align_pos, .. } => {
                    climb_count += 1;
                    here_c = align_pos;
                    climb_engaged_until_ms = target.timestamp_ms + 340.0;
                    walker_c.forget();
                }
                AirAction::TriggerJump { .. } => {
                    jump_count += 1;
                }
                AirAction::Landed => {
                    here_c = target.pos;
                    walker_c.reset_handback();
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
                    here: here_c,
                    here_heading_deg: 270.0,
                    snapped: target.snapped,
                    task_ended: false,
                    actual_speed_mps: Some(2.0),
                    actual_mbr: Some(1.5),
                },
                &mut walker_c,
                &mut budget,
                PedOrderTier::Friend,
            ) {
                MovementDecision::Hold(step) => {
                    if let Some((p, _)) = step.light_pos {
                        here_c = p;
                    }
                }
                MovementDecision::Walk(plan) => {
                    if plan.snap.is_some() {
                        climb_snaps += 1;
                    }
                    here_c[0] += 2.0 * DEFAULT_DT_S;
                    here_c[2] = target.pos[2];
                }
            }
            prev_c = Some(target);
        }

        assert_eq!(climb_count, 1, "recorded vault/climb track must fire TASK_CLIMB exactly once");
        assert_eq!(jump_count, 0, "trailing CTaskJump Jumping bit must not fire a second TASK_JUMP");
        assert_eq!(climb_snaps, 0, "recorded vault/climb track must produce zero snaps");
    }

    #[test]
    fn standing_jump_through_player_track_fires_task_jump_once_and_holds_walker() {
        use gottwoapples_game::ped::{
            AirAction, AirInput, AirTracker, DEFAULT_DT_S, DiscreteEvent, JumpEdgeStatus,
            LocoInput, LocoSettings, MovementDecision, PedOrderBudget, PedOrderTier,
            RemotePedTarget, WalkHold, Walker, detect_discrete_transitions, plan_copy_movement,
        };

        let t0 = Instant::now();

        // Test both native `Jumping` state and `IN_AIR + vz > 1.2` without `Jumping`
        // after 5 Hz idle heartbeats (the exact standing-still cadence before a standing jump).
        for inferred_only in [false, true] {
            let mut cadence = SendCadence::new(30);
            let mut track = PlayerTrack::new();
            let mut seq = 1u16;

            // 1. Stand still at speed 0 for 1.2 s (5 Hz idle heartbeats every 200 ms).
            for beat in 0..=6u32 {
                let ts_ms = beat * 200;
                let st = PlayerState {
                    pos: [10.0, 20.0, 5.0],
                    vel: [0.0, 0.0, 0.0],
                    heading_deg: 45.0,
                    move_blend_ratio: 0.0,
                    model_hash: 0x6b13_b6b4_3f95_9856,
                    weapon_hash: 0,
                    flags: pflag::ON_FOOT,
                    vehicle_net_id: 0,
                    seat: 0,
                    state_id: PlayerDiscreteState::Idle,
                    aim_target: None,
                };
                let now = t0 + Duration::from_millis(u64::from(ts_ms));
                assert!(cadence.should_send(now, &st));
                cadence.mark_sent(now, st);
                assert_eq!(
                    track.push(seq, 5000 + ts_ms, st, f64::from(ts_ms), now),
                    PushOutcome::Added
                );
                seq += 1;
            }

            // 2. Standing jump take-off 16 ms after the last idle heartbeat (bypasses 30 Hz wait!).
            //    Total air time ~460 ms (1216..=1678 ms), then standing idle again.
            for step in 0..=26u32 {
                let ts_ms = 1216 + step * 33;
                let air_s = ((ts_ms - 1216) as f32) / 1000.0;
                let (z, vz, state_id, flags) = if ts_ms <= 1480 {
                    let z = 5.0 + 3.8 * air_s - 4.9 * air_s * air_s;
                    let vz = 3.8 - 9.8 * air_s;
                    let sid = if inferred_only {
                        PlayerDiscreteState::Idle
                    } else {
                        PlayerDiscreteState::Jumping
                    };
                    (z, vz, sid, pflag::ON_FOOT | pflag::IN_AIR)
                } else if ts_ms <= 1678 {
                    let z = (5.0 + 3.8 * air_s - 4.9 * air_s * air_s).max(5.0);
                    (
                        z,
                        -2.0,
                        PlayerDiscreteState::Falling,
                        pflag::ON_FOOT | pflag::IN_AIR,
                    )
                } else {
                    (5.0, 0.0, PlayerDiscreteState::Idle, pflag::ON_FOOT)
                };
                let st = PlayerState {
                    pos: [10.0, 20.0, z],
                    vel: [0.0, 0.0, vz],
                    heading_deg: 45.0,
                    move_blend_ratio: 0.0,
                    model_hash: 0x6b13_b6b4_3f95_9856,
                    weapon_hash: 0,
                    flags,
                    vehicle_net_id: 0,
                    seat: 0,
                    state_id,
                    aim_target: None,
                };
                let now = t0 + Duration::from_millis(u64::from(ts_ms));
                if step == 0 {
                    assert!(
                        cadence.should_send(now, &st),
                        "standing jump rising edge (inferred_only={inferred_only}) must bypass 30 Hz wait"
                    );
                }
                cadence.mark_sent(now, st);
                assert_eq!(
                    track.push(seq, 5000 + ts_ms, st, f64::from(ts_ms), now),
                    PushOutcome::Added
                );
                seq += 1;
            }

            // 3. Play back at 60 Hz across the standing jump and landing.
            let settings = LocoSettings::DEFAULT;
            let mut budget = PedOrderBudget::default();
            let mut walker = Walker::default();
            let mut air = AirTracker::default();
            let here = [10.0f32, 20.0, 5.0];
            let mut prev_target: Option<RemotePedTarget> = None;
            let mut jump_triggers = 0u32;
            let mut retasked_mid_jump = 0u32;
            let mut landed = false;
            let mut jump_engaged_until_ms = 0.0f64;

            for frame in 1u64..=105 {
                let local_ms = 900.0 + (frame as f64) * (1000.0 / 60.0);
                let sampled = track.sample(local_ms).expect("sampled standing jump");
                let mut target = sampled.to_remote_target();
                if frame == 1 {
                    target.snapped = false;
                }
                let prev = prev_target.unwrap_or_else(|| RemotePedTarget {
                    takeoff: target.takeoff,
                    state_id: target.state_id,
                    discrete_flags: target.discrete_flags,
                    ..RemotePedTarget::default()
                });

                let mut jump_edge = None;
                for ev in detect_discrete_transitions(&prev, &target) {
                    if let DiscreteEvent::Jump {
                        pos, heading_deg, ..
                    } = ev
                    {
                        jump_edge = Some((pos, heading_deg));
                    }
                }

                let copy_air =
                    jump_engaged_until_ms > 0.0 && target.timestamp_ms <= jump_engaged_until_ms;
                let air_plan = air.step(&AirInput {
                    frame,
                    now_ms: target.timestamp_ms,
                    enabled: true,
                    on_foot: true,
                    blocked: false,
                    jump_edge,
                    climb_edge: None,
                    remote_discrete: target.discrete_flags,
                    here,
                    copy_jumping: copy_air,
                    copy_climbing_or_vaulting: false,
                    copy_falling: false,
                    copy_in_air: copy_air,
                    has_task_jump: true,
                    has_task_climb: true,
                });

                match air_plan.action {
                    AirAction::TriggerJump { .. } => {
                        jump_triggers += 1;
                        assert_eq!(air_plan.jump_edge_status, Some(JumpEdgeStatus::Triggered));
                        jump_engaged_until_ms = target.timestamp_ms + 360.0;
                        walker.forget();
                    }
                    AirAction::Landed => {
                        landed = true;
                        walker.reset_handback();
                    }
                    AirAction::TriggerClimb { .. } => panic!("unexpected climb"),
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
                        here_heading_deg: 0.0, // 45 deg heading diff to stress standing turn escalation
                        snapped: target.snapped,
                        task_ended: false,
                        actual_speed_mps: Some(0.0),
                        actual_mbr: Some(0.0),
                    },
                    &mut walker,
                    &mut budget,
                    PedOrderTier::Friend,
                );

                if air.is_active() {
                    if let MovementDecision::Walk(plan) = decision
                        && (plan.go.is_some()
                            || plan.turn.is_some()
                            || plan.snap.is_some()
                            || plan.speed == Some(0.0))
                    {
                        retasked_mid_jump += 1;
                    }
                }

                prev_target = Some(target);
            }

            assert_eq!(
                jump_triggers, 1,
                "standing jump (inferred_only={inferred_only}) must fire TASK_JUMP exactly once"
            );
            assert_eq!(
                retasked_mid_jump, 0,
                "standing walker must never re-task copy during jump (inferred_only={inferred_only})"
            );
            assert!(
                landed,
                "standing jump (inferred_only={inferred_only}) must land cleanly"
            );
        }
    }

    #[test]
    fn looks_received_before_player_state_attaches_and_survives_model_swap() {
        use gottwoapples_game::ped::ModelPoll;
        use gottwoapples_mp_proto::{PedLooksItem, PedLooksState, ReliableEvent};

        world::clear();
        let mut module = PlayerSyncModule::new(None);
        module.on_session_start(&test_start_info(1));

        let looks_v1 = PedLooksState {
            version: 1,
            outfit_hash: 0x2F68_63DD,
            items: vec![
                PedLooksItem {
                    item_hash: 0x1111_AAAA,
                    var_hash: 0x44E2_1C90,
                    category_hash: 0xABCD_0001,
                },
                PedLooksItem {
                    item_hash: 0x2222_BBBB,
                    var_hash: 0x5555_0002,
                    category_hash: 0xABCD_0002,
                },
            ],
        };

        // Late-joiner ordering: PedLooks arrives BEFORE PlayerState for player 2.
        module.on_message(&InboundMsg::ReliableEvent(ReliableEvent {
            event_seq: 0,
            sender_id: 2,
            payload: EventPayload::PedLooks(looks_v1.clone()),
        }));
        assert_eq!(module.remote_looks(2), Some(&looks_v1));
        assert_eq!(module.remote_player_count(), 0);

        // First PlayerState creates RemotePlayer #2 and attaches the cached PedLooks.
        let model_a = 0x6b13_b6b4_3f95_9856u64;
        let model_b = 0xfbf1_dae4_1545_b75du64;
        let mut st = make_on_foot_state([10.0, 20.0, 5.0], [0.0; 3], 90.0);
        st.model_hash = model_a;
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 100,
            msg: PlayerStateMsg {
                player_id: 2,
                state: st,
            },
        });
        assert_eq!(module.remote_player_count(), 1);
        assert_eq!(module.remote_looks(2), Some(&looks_v1));

        // Drive RemotePlayer #2 through initial dress on copy A, then mid-session model change to model_b.
        let t0 = Instant::now();
        let remote = module.remotes.get_mut(&2).expect("remote #2");
        let copy_a = 0x4000_0010u64;
        let copy_b = 0x4000_0020u64;
        assert_eq!(remote.looks.desired_outfit_hash(), looks_v1.outfit_hash);
        assert!(matches!(
            remote.looks.poll_action(copy_a, false, t0),
            RemoteLooksAction::ApplyOutfit {
                version: 1,
                outfit_hash: 0x2F68_63DD,
                item_count: 2
            }
        ));
        remote.looks.on_outfit_applied(true, t0);

        // Model changes from model_a -> model_b: pre-streams, swaps, and re-applies looks v1 onto copy_b.
        assert_eq!(
            remote.model_swap.evaluate(model_a, model_b, None, t0),
            ModelSwapAction::NeedPoll(model_b)
        );
        assert_eq!(
            remote.model_swap.evaluate(
                model_a,
                model_b,
                Some(ModelPoll::Ready(99)),
                t0 + Duration::from_millis(100)
            ),
            ModelSwapAction::SwapNow {
                from_model: model_a,
                to_model: model_b
            }
        );
        remote.looks.on_copy_replaced();
        assert!(matches!(
            remote.looks.poll_action(copy_b, false, t0 + Duration::from_millis(100)),
            RemoteLooksAction::ApplyOutfit {
                version: 1,
                outfit_hash: 0x2F68_63DD,
                item_count: 2
            }
        ));
        world::clear();
    }

    #[test]
    fn e2e_late_joiner_receives_current_looks_and_live_updates_over_server() {
        use gottwoapples_mp_proto::{PedLooksItem, PedLooksState};

        world::clear();
        let port = alloc_e2e_port();
        let server = start_server(ServerConfig {
            name: "Looks E2E".into(),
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
        let target = parse_join_target(&addr).expect("parse addr");

        // 1. Alice joins first and sends her PedLooks v1.
        let alice_net = NetClient::connect(target.clone(), "Alice".into(), cfg.clone(), None, None)
            .expect("alice connect");
        let mut alice_driver = SessionDriver::new(SyncRegistry::with_defaults(None), None);
        alice_driver.attach_direct(Arc::clone(alice_net.queues()), &addr, "Alice", true);

        let rvas = RvaTable::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let mut b = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b, None, Instant::now());
            if alice_driver.session().is_connected() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(alice_driver.session().is_connected());
        let alice_id = alice_driver.session().local_player_id;

        let looks_v1 = PedLooksState {
            version: 1,
            outfit_hash: 0x2F68_63DD,
            items: vec![PedLooksItem {
                item_hash: 0xAA01_0001,
                var_hash: 0x44E2_1C90,
                category_hash: 0xBB01_0001,
            }],
        };
        let alice_out = alice_driver.outbound().unwrap().clone();
        assert!(alice_out.send_reliable_event(EventPayload::PedLooks(looks_v1.clone())));
        // Give mp-net + server a moment to receive and cache Alice's looks before Bob joins.
        for _ in 0..10 {
            let mut b = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b, None, Instant::now());
            std::thread::sleep(Duration::from_millis(15));
        }

        // 2. Late joiner Bob connects and probes PlayerSyncModule::remote_looks(alice_id).
        struct LooksProbe {
            inner: PlayerSyncModule,
            target_id: u16,
            seen_looks: Arc<std::sync::Mutex<Option<PedLooksState>>>,
        }
        impl SyncModule for LooksProbe {
            fn name(&self) -> &'static str {
                self.inner.name()
            }
            fn on_session_start(&mut self, info: &SessionStartInfo) {
                self.inner.on_session_start(info);
            }
            fn on_session_end(&mut self, reason: &str) {
                self.inner.on_session_end(reason);
            }
            fn on_message(&mut self, msg: &InboundMsg) {
                self.inner.on_message(msg);
                *self.seen_looks.lock().unwrap() = self.inner.remote_looks(self.target_id).cloned();
            }
            fn on_roster_change(&mut self, change: &RosterChange, roster: &[RosterPlayer]) {
                self.inner.on_roster_change(change, roster);
            }
            fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
                self.inner.on_tick(ctx);
                *self.seen_looks.lock().unwrap() = self.inner.remote_looks(self.target_id).cloned();
            }
        }

        let bob_seen = Arc::new(std::sync::Mutex::new(None));
        let bob_net = NetClient::connect(target, "Bob".into(), cfg, None, None).expect("bob connect");
        let bob_reg = SyncRegistry::new(
            vec![Box::new(LooksProbe {
                inner: PlayerSyncModule::new(None),
                target_id: alice_id,
                seen_looks: Arc::clone(&bob_seen),
            })],
            None,
        );
        let mut bob_driver = SessionDriver::new(bob_reg, None);
        bob_driver.attach_direct(Arc::clone(bob_net.queues()), &addr, "Bob", false);

        let late_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < late_deadline {
            let now = Instant::now();
            let mut b1 = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b1, None, now);
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, now);
            if bob_seen.lock().unwrap().as_ref() == Some(&looks_v1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            bob_seen.lock().unwrap().clone(),
            Some(looks_v1),
            "late joiner Bob must receive Alice's cached v1 PedLooks"
        );

        // 3. Alice changes clothes to v2 -> Bob receives v2 live!
        let looks_v2 = PedLooksState {
            version: 2,
            outfit_hash: 0x9999_8888,
            items: vec![
                PedLooksItem {
                    item_hash: 0xCC01_0001,
                    var_hash: 0xDD01_0001,
                    category_hash: 0xEE01_0001,
                },
                PedLooksItem {
                    item_hash: 0xCC02_0002,
                    var_hash: 0,
                    category_hash: 0xEE02_0002,
                },
            ],
        };
        assert!(alice_out.send_reliable_event(EventPayload::PedLooks(looks_v2.clone())));
        let update_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < update_deadline {
            let now = Instant::now();
            let mut b1 = FrameBudget::start_frame();
            alice_driver.tick(None, 0, &rvas, &mut b1, None, now);
            let mut b2 = FrameBudget::start_frame();
            bob_driver.tick(None, 0, &rvas, &mut b2, None, now);
            if bob_seen.lock().unwrap().as_ref() == Some(&looks_v2) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            bob_seen.lock().unwrap().clone(),
            Some(looks_v2),
            "Bob must receive Alice's live v2 looks update"
        );

        alice_driver.detach_direct("test end");
        bob_driver.detach_direct("test end");
        alice_net.leave();
        bob_net.leave();
        let _ = server.stop();
        world::clear();
    }

    #[test]
    fn friendly_rel_group_and_non_story_passenger_copy_seating() {
        // 1. Relationship group resolution prefers `rel_group_player` (same as Jason/Lucia),
        //    falling back to `rel_group_companion`, then verified `0x6F07_83F5`.
        let mut rvas = RvaTable::default();
        assert_eq!(resolve_friendly_rel_group(&rvas), DEFAULT_REL_GROUP_PLAYER);
        rvas.rel_group_companion = 0x880E_50D5;
        assert_eq!(resolve_friendly_rel_group(&rvas), 0x880E_50D5);
        rvas.rel_group_player = 0x6F07_83F5;
        assert_eq!(resolve_friendly_rel_group(&rvas), 0x6F07_83F5);

        // 2. Non-story-model remote passenger (model 0x95460bfdb3907738) in our own car
        //    resolves cleanly to our vehicle entity and seats into seat=1.
        let mut w = world::SyncWorld::default();
        w.local_vehicle = Some((0x20001, 0));
        w.local_vehicle_entity = 0x262D_6E140;
        assert_eq!(resolve_seat_vehicle(&w, 0x20001), Some(0x262D_6E140));

        let decision = decide_vehicle_seat(&SeatInput {
            remote_in_vehicle: true,
            vehicle_net_id: 0x20001,
            seat: 1,
            resolved_vehicle_entity: Some(0x262D_6E140),
            vehicle_is_live: true,
            currently_seated_veh: 0,
            currently_seated_net_id: None,
            currently_seated_seat: None,
            currently_hidden: false,
            local_occupies_same_seat: false,
            seat_retry_due: true,
            target_pos: [10.0, 20.0, 5.0],
            seated_vehicle_live: false,
            seat_lost_grace: false,
            seat_exit_grace: false,
        });
        assert_eq!(
            decision,
            SeatDecision::WarpIntoSeat {
                veh_entity: 0x262D_6E140,
                seat: 1,
                unhide_first: false,
            }
        );
    }

    #[test]
    fn player_sync_pose_rx_drives_mode_transitions_vehicle_fallback_and_stale_timeout() {
        use gottwoapples_mp_proto::{BoneRotation, RootPoseData, pose_flag};

        crate::config::set_live_pose_sync(true);
        let mut module = PlayerSyncModule::new(None);
        let info = test_start_info(1);
        module.on_session_start(&info);

        let rvas = RvaTable::default();
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let session = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Player1".into(),
            ..SessionSnapshot::default()
        };

        let make_pose = |pose_seq: u16, ts_ms: u32, seated: bool| PlayerPoseMsg {
            player_id: 2,
            pose_seq,
            sender_timestamp_ms: ts_ms,
            model_hash: 0x6b13_b6b4_3f95_9856,
            bone_set_id: 0x1234_5678,
            flags: pose_flag::KEYFRAME
                | if seated { pose_flag::SEATED } else { 0 },
            root: RootPoseData {
                pelvis_bind_z_mm: 950,
                pelvis_delta_m: [0.0, 0.0, 0.25],
                root_quat: [0.0, 0.0, 0.0, 1.0],
            },
            bones: vec![
                BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0]),
                BoneRotation::new(1, [0.0, 0.0, 0.1, 0.9949874]),
            ],
            clothing_parts: Vec::new(),
        };

        let t0 = Instant::now();
        // 1. Pose arrives even BEFORE first PlayerState -> buffered and attached on state arrival.
        module.on_message(&InboundMsg::PlayerPose {
            seq: 1,
            timestamp_ms: 1000,
            msg: make_pose(1, 1000, false),
        });
        assert_eq!(module.diag().poses_in, 0, "buffered until PlayerState creates remote");

        let on_foot = make_on_foot_state([10.0, 20.0, 5.0], [1.5, 0.0, 0.0], 90.0);
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 1000,
            msg: PlayerStateMsg {
                player_id: 2,
                state: on_foot,
            },
        });
        assert_eq!(module.diag().poses_in, 1, "buffered pose flushed into PoseTrack");

        // Tick 1 (dt = 75 ms): transitions TaskOnly -> PoseDriven at ~0.5 blend weight.
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t0 + Duration::from_millis(75),
            dt_secs: 0.075,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::PoseDriven));
        let w1 = module.remote_pose_blend_weight(2).unwrap();
        assert!((w1 - 0.5).abs() < 0.02, "expected ~0.5 ramp after 75 ms, got {w1}");
        assert!(!module.pose_engine_attached(), "headless tick must install zero hooks");

        // Tick 2 (+75 ms with fresh pose): reaches full 1.0 blend weight.
        module.on_message(&InboundMsg::PlayerPose {
            seq: 2,
            timestamp_ms: 1150,
            msg: make_pose(2, 1150, false),
        });
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t0 + Duration::from_millis(150),
            dt_secs: 0.075,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::PoseDriven));
        assert!((module.remote_pose_blend_weight(2).unwrap() - 1.0).abs() < 1e-4);

        // 2. Entering a vehicle immediately falls back to TaskOnly (Phase 4 out of scope).
        let mut entering_veh = on_foot;
        entering_veh.state_id = PlayerDiscreteState::EnteringVehicle;
        module.on_message(&InboundMsg::PlayerState {
            seq: 2,
            timestamp_ms: 1200,
            msg: PlayerStateMsg {
                player_id: 2,
                state: entering_veh,
            },
        });
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t0 + Duration::from_millis(200),
            dt_secs: 0.050,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::TaskOnly));
        assert_eq!(module.remote_pose_blend_weight(2), Some(0.0));

        // 3. Back on foot with fresh poses -> ramps back to PoseDriven, then > 250 ms silence
        //    transitions to BlendingOut and finishes back at TaskOnly.
        module.on_message(&InboundMsg::PlayerState {
            seq: 3,
            timestamp_ms: 1300,
            msg: PlayerStateMsg {
                player_id: 2,
                state: on_foot,
            },
        });
        module.on_message(&InboundMsg::PlayerPose {
            seq: 3,
            timestamp_ms: 1300,
            msg: make_pose(3, 1300, false),
        });
        let t_resume = module.last_tick_now.unwrap().max(Instant::now()) + Duration::from_millis(160);
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t_resume,
            dt_secs: 0.160,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::PoseDriven));

        // Wait 300 ms (> 250 ms stale timeout) with no new pose -> BlendingOut.
        let t_stale = t_resume + Duration::from_millis(300);
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t_stale,
            dt_secs: 0.075,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::BlendingOut));
        assert!(module.remote_pose_blend_weight(2).unwrap() < 0.6);

        // Another 100 ms -> fade finishes at TaskOnly.
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t_stale + Duration::from_millis(100),
            dt_secs: 0.100,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::TaskOnly));
        assert_eq!(module.remote_pose_blend_weight(2), Some(0.0));

        module.on_session_end("test done");
        world::clear();
    }

    #[test]
    fn player_sync_pose_disabled_installs_zero_hooks_and_ignores_pose_packets() {
        use gottwoapples_mp_proto::{BoneRotation, RootPoseData, pose_flag};

        crate::config::set_live_pose_sync(false);
        let mut module = PlayerSyncModule::new(None);
        let mut info = test_start_info(1);
        info.negotiated_caps &= !caps::PED_POSE;
        module.on_session_start(&info);

        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 1000,
            msg: PlayerStateMsg {
                player_id: 2,
                state: make_on_foot_state([10.0, 20.0, 5.0], [0.0; 3], 0.0),
            },
        });
        module.on_message(&InboundMsg::PlayerPose {
            seq: 1,
            timestamp_ms: 1000,
            msg: PlayerPoseMsg {
                player_id: 2,
                pose_seq: 1,
                sender_timestamp_ms: 1000,
                model_hash: 0x6b13_b6b4_3f95_9856,
                bone_set_id: 7,
                flags: pose_flag::KEYFRAME,
                root: RootPoseData::default(),
                bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
                clothing_parts: Vec::new(),
            },
        });

        assert_eq!(module.diag().poses_in, 0);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::TaskOnly));
        assert!(!module.pose_engine_attached());
        assert!(!crate::pose::has_installed_pose_hooks());

        crate::config::set_live_pose_sync(true);
        module.on_session_end("test done");
        world::clear();
    }

    #[test]
    fn player_sync_teleport_drops_to_task_only_and_fades_back_in_after_fresh_keyframe() {
        use gottwoapples_mp_proto::{BoneRotation, RootPoseData, pose_flag};

        crate::config::set_live_pose_sync(true);
        let mut module = PlayerSyncModule::new(None);
        let info = test_start_info(1);
        module.on_session_start(&info);

        let rvas = RvaTable::default();
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let session = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Player1".into(),
            ..SessionSnapshot::default()
        };

        let make_pose = |pose_seq: u16, ts_ms: u32, keyframe: bool| PlayerPoseMsg {
            player_id: 2,
            pose_seq,
            sender_timestamp_ms: ts_ms,
            model_hash: 0x6b13_b6b4_3f95_9856,
            bone_set_id: 0x1234_5678,
            flags: if keyframe { pose_flag::KEYFRAME } else { 0 },
            root: RootPoseData {
                pelvis_bind_z_mm: 950,
                pelvis_delta_m: [0.0, 0.0, 0.0],
                root_quat: [0.0, 0.0, 0.0, 1.0],
            },
            bones: vec![
                BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0]),
                BoneRotation::new(1, [0.0, 0.0, 0.1, 0.9949874]),
            ],
            clothing_parts: Vec::new(),
        };

        let t0 = Instant::now();
        // 1. Establish peer #2 on foot and ramp fully into PoseDriven (w = 1.0).
        module.on_message(&InboundMsg::PlayerState {
            seq: 1,
            timestamp_ms: 1000,
            msg: PlayerStateMsg {
                player_id: 2,
                state: make_on_foot_state([10.0, 20.0, 5.0], [0.0; 3], 0.0),
            },
        });
        module.on_message(&InboundMsg::PlayerPose {
            seq: 1,
            timestamp_ms: 1000,
            msg: make_pose(1, 1000, true),
        });
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t0 + Duration::from_millis(160),
            dt_secs: 0.160,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::PoseDriven));
        assert!((module.remote_pose_blend_weight(2).unwrap() - 1.0).abs() < 1e-4);

        // 2. Peer teleports 15 m away (past snap threshold -> PushOutcome::Jumped).
        //    Mode must drop IMMEDIATELY to TaskOnly (w = 0.0), NOT BlendingOut.
        module.on_message(&InboundMsg::PlayerState {
            seq: 2,
            timestamp_ms: 1100,
            msg: PlayerStateMsg {
                player_id: 2,
                state: make_on_foot_state([25.0, 20.0, 5.0], [0.0; 3], 0.0),
            },
        });
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::TaskOnly));
        assert_eq!(module.remote_pose_blend_weight(2), Some(0.0));

        // 3. Late pre-jump KEYFRAME (1050 < 1100) and post-jump DELTA (1120, non-keyframe)
        //    must BOTH be rejected, keeping mode in TaskOnly across the snap tick.
        module.on_message(&InboundMsg::PlayerPose {
            seq: 2,
            timestamp_ms: 1050,
            msg: make_pose(2, 1050, true),
        });
        module.on_message(&InboundMsg::PlayerPose {
            seq: 3,
            timestamp_ms: 1120,
            msg: make_pose(3, 1120, false),
        });
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t0 + Duration::from_millis(200),
            dt_secs: 0.040,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::TaskOnly));
        assert_eq!(module.remote_pose_blend_weight(2), Some(0.0));

        // 4. Fresh post-jump KEYFRAME (1150 >= 1100) arrives -> re-enters PoseDriven using the
        //    normal 150 ms fade-in (75 ms -> ~0.5, +75 ms -> 1.0).
        module.on_message(&InboundMsg::PlayerPose {
            seq: 4,
            timestamp_ms: 1150,
            msg: make_pose(4, 1150, true),
        });
        let t_post = module.last_tick_now.unwrap().max(Instant::now()) + Duration::from_millis(75);
        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t_post,
            dt_secs: 0.075,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::PoseDriven));
        let w_mid = module.remote_pose_blend_weight(2).unwrap();
        assert!(
            (w_mid - 0.5).abs() < 0.03,
            "expected ~0.5 fade-in after 75 ms post-teleport, got {w_mid}"
        );

        let mut budget = FrameBudget::start_frame();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &session,
            logger: None,
            now: t_post + Duration::from_millis(75),
            dt_secs: 0.075,
        };
        module.on_tick(&mut ctx);
        assert_eq!(module.remote_pose_mode(2), Some(PoseMode::PoseDriven));
        assert!((module.remote_pose_blend_weight(2).unwrap() - 1.0).abs() < 1e-4);

        module.on_session_end("test done");
        world::clear();
    }

    #[test]
    fn send_cadence_bypasses_interval_immediately_on_local_teleport_jump() {
        let mut cadence = SendCadence::new(30);
        let t0 = Instant::now();
        let st_a = make_on_foot_state([10.0, 20.0, 5.0], [0.0; 3], 0.0);
        assert!(cadence.should_send(t0, &st_a));
        cadence.mark_sent(t0, st_a);

        // 1 ms later, small motion waits for the 30 Hz interval.
        let st_small = make_on_foot_state([10.1, 20.0, 5.0], [0.0; 3], 0.0);
        assert!(!cadence.should_send(t0 + Duration::from_millis(1), &st_small));

        // 1 ms later, a 15 m teleport bypasses the 30 Hz wait immediately.
        let st_tp = make_on_foot_state([25.0, 20.0, 5.0], [0.0; 3], 0.0);
        assert!(cadence.should_send(t0 + Duration::from_millis(1), &st_tp));
    }
}
