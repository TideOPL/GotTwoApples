// SPDX-License-Identifier: GPL-3.0-or-later
//! Local Phase 0 (`skeleton_probe`) and Phase 1 (`mirror_ped`) animation-sync prototype.
//!
//! Completely dormant when both `[debug] skeleton_probe` and `[debug] mirror_ped` are `false`
//! (the default): zero HookHub `skin_mtx_*` hooks, zero `MainTick` callbacks, and zero per-frame
//! overhead.

pub mod dump;
pub mod hooks;
pub mod mirror;
pub mod probe;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use gottwoapples_game::entity::{
    GameThread, ScriptHandle, set_velocity_with_handle, teleport_entity,
};
use gottwoapples_game::mem::{USER_MIN_ADDR, veh_read};
use gottwoapples_game::ped::{
    PedContext, phys_unfreeze_entity, set_entity_collision, set_ped_can_ragdoll,
};
use gottwoapples_game::pools::WorldPools;
use gottwoapples_game::rva::RvaTable;
use gottwoapples_hookhub::{
    CallsiteKind, CallsiteSpec, HookHub, PRIORITY_MP, SkinMtxToken, TickToken,
};

use crate::config::MpConfig;
use crate::logger::LogHandle;
use crate::paths::MpPaths;
use crate::pose::dump::SkeletonDumper;
use crate::pose::hooks::{PoseHookEngine, install_skin_mtx_hooks};
use crate::pose::mirror::MirrorPedController;
use crate::pose::probe::SkeletonProbe;
use crate::profiler::MpProfiler;

/// Deferred context registered once `game_scarlett_master.exe` image base is discovered,
/// allowing `skin_mtx_*` hooks to be installed lazily on demand (either when a `[debug]` flag is
/// set OR when the first pose-driven networked remote copy appears).
struct DeferredPoseHookCtx {
    hub: &'static HookHub,
    title_base: u64,
    rvas: RvaTable,
    logger: LogHandle,
}

struct SharedPoseHooksState {
    deferred: Option<DeferredPoseHookCtx>,
    engine: Option<Arc<PoseHookEngine>>,
    skin_mtx_tokens: Vec<SkinMtxToken>,
}

static SHARED_POSE_HOOKS: OnceLock<Mutex<SharedPoseHooksState>> = OnceLock::new();
static POSE_HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);
static POSE_HOOKS_INSTALL_FAILED: AtomicBool = AtomicBool::new(false);

fn shared_pose_hooks() -> &'static Mutex<SharedPoseHooksState> {
    SHARED_POSE_HOOKS.get_or_init(|| {
        Mutex::new(SharedPoseHooksState {
            deferred: None,
            engine: None,
            skin_mtx_tokens: Vec::new(),
        })
    })
}

/// Registers the HookHub + title-base context for on-demand `skin_mtx_*` hook installation.
///
/// Installs **zero hooks** itself: with `pose_sync` off and no pose-driven copies (and debug flags
/// off), zero `skin_mtx_*` hooks are ever patched and runtime cost is zero.
pub fn register_pose_hook_context(
    hub: &'static HookHub,
    title_base: u64,
    rvas: RvaTable,
    logger: LogHandle,
) {
    POSE_HOOKS_INSTALL_FAILED.store(false, Ordering::Release);
    if let Ok(mut g) = shared_pose_hooks().lock() {
        g.deferred = Some(DeferredPoseHookCtx {
            hub,
            title_base,
            rvas,
            logger,
        });
    }
}

/// Returns `true` if shared `skin_mtx_*` pose hooks have been installed in this process.
#[inline]
pub fn has_installed_pose_hooks() -> bool {
    POSE_HOOKS_INSTALLED.load(Ordering::Acquire)
}

/// Returns the shared [`PoseHookEngine`] ONLY if hooks are already installed (never installs hooks).
pub fn current_pose_hook_engine() -> Option<Arc<PoseHookEngine>> {
    if !POSE_HOOKS_INSTALLED.load(Ordering::Acquire) {
        return None;
    }
    shared_pose_hooks()
        .lock()
        .ok()
        .and_then(|g| g.engine.clone())
}

/// Lazily installs the 4 HookHub `skin_mtx_*` hook groups on first demand (e.g. when the first
/// pose-driven remote copy appears, or when `[debug] skeleton_probe/mirror_ped` starts) and
/// returns the shared [`PoseHookEngine`].
///
/// Returns `None` without installing anything when no live HookHub context has been registered
/// (headless tests) or when HookHub predates ABI v1.2 `skin_mtx`.
pub fn ensure_pose_hook_engine(reason: &str) -> Option<Arc<PoseHookEngine>> {
    if POSE_HOOKS_INSTALL_FAILED.load(Ordering::Acquire) {
        return None;
    }
    let mut g = shared_pose_hooks().lock().ok()?;
    if let Some(ref eng) = g.engine {
        return Some(Arc::clone(eng));
    }
    let ctx = g.deferred.as_ref()?;
    if !ctx.hub.has_skin_mtx() {
        ctx.logger.warn(
            "[POSE] HookHub shared mapping predates ABI v1.2 (no skin_mtx table); falling back to TaskOnly",
        );
        POSE_HOOKS_INSTALL_FAILED.store(true, Ordering::Release);
        return None;
    }

    let engine = PoseHookEngine::new();
    let (tokens, report) = install_skin_mtx_hooks(ctx.hub, ctx.title_base, &ctx.rvas, &engine);
    if tokens.is_empty() || report.total_callsites() == 0 {
        ctx.logger.warn(format!(
            "[POSE] Failed to install any skin_mtx hooks ({reason}); errors={:?}; falling back to TaskOnly",
            report.errors
        ));
        POSE_HOOKS_INSTALL_FAILED.store(true, Ordering::Release);
        return None;
    }
    ctx.logger.important(format!(
        "[POSE] Installed HookHub skin_mtx hooks ({reason}; total={} callsites: ped={}, base={}, lod={}, mp={})",
        report.total_callsites(),
        report.ped_callsites,
        report.base_callsites,
        report.lod_callsites,
        report.mp_callsites,
    ));
    for err in &report.errors {
        ctx.logger
            .warn(format!("[POSE] skin_mtx group install note: {err}"));
    }
    g.skin_mtx_tokens = tokens;
    g.engine = Some(Arc::clone(&engine));
    POSE_HOOKS_INSTALLED.store(true, Ordering::Release);
    Some(engine)
}

/// Tears down all shared `skin_mtx_*` pose hooks and drains in-flight workers cleanly on unload.
pub fn shutdown_shared_pose_hooks() {
    POSE_HOOKS_INSTALLED.store(false, Ordering::Release);
    POSE_HOOKS_INSTALL_FAILED.store(false, Ordering::Release);
    if let Ok(mut g) = shared_pose_hooks().lock() {
        if let Some(ref eng) = g.engine {
            eng.clear_all();
        }
        g.skin_mtx_tokens.clear();
        g.engine = None;
        g.deferred = None;
    }
}

/// Tracks physics/ragdoll/collision overrides applied while a copy ped is pose-driven,
/// shared between networked remote copies (`players.rs`) and the local mirror ped (`mirror.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopyPhysicsOverride {
    pub phys_frozen: bool,
    pub ragdoll_disabled: bool,
    pub collision_disabled: bool,
}

impl CopyPhysicsOverride {
    /// Returns `true` when any pose-driven physics/ragdoll/collision override is active.
    #[inline]
    pub const fn any_active(&self) -> bool {
        self.phys_frozen || self.ragdoll_disabled || self.collision_disabled
    }

    /// Clears local tracking flags without invoking game natives (used on despawn/headless teardown).
    #[inline]
    pub fn clear_flags(&mut self) {
        self.phys_frozen = false;
        self.ragdoll_disabled = false;
        self.collision_disabled = false;
    }

    /// Restores every active physics/ragdoll/collision override on `entity` on the game thread.
    /// Returns `(phys_unfrozen, ragdoll_restored, collision_restored)`.
    pub fn restore(
        &mut self,
        entity: u64,
        hidden_for_vehicle: bool,
        gt: &GameThread,
        ped_ctx: &PedContext<'_>,
    ) -> (bool, bool, bool) {
        if entity == 0 {
            self.clear_flags();
            return (false, false, false);
        }
        let mut unfrozen = false;
        let mut ragdoll_restored = false;
        let mut collision_restored = false;
        if self.phys_frozen {
            if !hidden_for_vehicle {
                unfrozen = phys_unfreeze_entity(gt, ped_ctx, entity);
            }
            self.phys_frozen = false;
        }
        if self.ragdoll_disabled {
            ragdoll_restored = set_ped_can_ragdoll(gt, ped_ctx, entity, true);
            self.ragdoll_disabled = false;
        }
        if self.collision_disabled {
            if !hidden_for_vehicle {
                collision_restored = set_entity_collision(gt, ped_ctx, entity, true);
            }
            self.collision_disabled = false;
        }
        (unfrozen, ragdoll_restored, collision_restored)
    }
}

/// Summary of actions executed by [`execute_copy_snap_warp`], formatted into the snap-reset log line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopySnapWarpReport {
    pub slot_unregistered: bool,
    pub phys_unfrozen: bool,
    pub ragdoll_restored: bool,
    pub collision_restored: bool,
    pub warped_entity: bool,
    pub vel_applied: bool,
}

impl CopySnapWarpReport {
    /// Formats a concise comma-separated summary of the concrete actions executed.
    pub fn format_actions(&self) -> String {
        let mut parts: Vec<&'static str> = Vec::with_capacity(6);
        if self.slot_unregistered {
            parts.push("slot_unregistered");
        }
        if self.phys_unfrozen {
            parts.push("phys_unfrozen");
        }
        if self.ragdoll_restored {
            parts.push("ragdoll_restored");
        }
        if self.collision_restored {
            parts.push("collision_restored");
        }
        if self.warped_entity {
            parts.push("warp_teleport_inner");
        }
        if self.vel_applied {
            parts.push("vel_applied");
        }
        if parts.is_empty() {
            "none".into()
        } else {
            parts.join(",")
        }
    }
}

/// Shared copy snap-reset + game-native ped warp path used by BOTH networked remote copies
/// (`players.rs`) and the local debug mirror ped (`mirror.rs`).
///
/// Order of operations is strict so world-space cloth simulation, physics capsule, and skeleton
/// restart cleanly at `target_pos`:
/// 1. Unregister/release the copy's `PoseHookEngine` slot (drains `in_flight == 0` and clears
///    triple-buffered cached frames) so no skinning worker touches `obj_base` during the warp.
/// 2. Restore physics (`phys_unfreeze_entity`, `set_ped_can_ragdoll(true)`,
///    `set_entity_collision(true)`) BEFORE warping so `CPed::TeleportInner` resets an active,
///    unfrozen physics and cloth instance.
/// 3. Warp the copy via `teleport_entity` (`CPed::TeleportInner` `0x01CAAD90` with `bWarp=1,
///    bFlag6=1, bResetCamPortal=1`) regardless of jump distance, restarting cloth & IK cleanly.
/// 4. Set post-warp linear velocity (`post_vel`) via `set_velocity_with_handle`.
#[allow(clippy::too_many_arguments)]
pub fn execute_copy_snap_warp(
    gt: &GameThread,
    ped_ctx: &PedContext<'_>,
    entity: u64,
    handle: Option<ScriptHandle>,
    target_pos: [f32; 3],
    target_heading_deg: f32,
    post_vel: [f32; 3],
    hidden_for_vehicle: bool,
    engine: Option<&PoseHookEngine>,
    slot: &mut Option<usize>,
    release_network_slot: bool,
    phys: &mut CopyPhysicsOverride,
) -> CopySnapWarpReport {
    let mut report = CopySnapWarpReport::default();

    // 1. Stop skinning overwrites & clear cached triple-buffered frames BEFORE touching physics/pos.
    if let Some(slot_idx) = if release_network_slot {
        slot.take()
    } else {
        *slot
    } && let Some(eng) = engine
    {
        if release_network_slot {
            eng.release_network_slot(slot_idx);
        } else {
            eng.unregister_copy_slot(slot_idx);
        }
        report.slot_unregistered = true;
    }

    // 2. Unfreeze physics & restore ragdoll/collision BEFORE `CPed::TeleportInner`.
    let (unfrozen, ragdoll_restored, collision_restored) =
        phys.restore(entity, hidden_for_vehicle, gt, ped_ctx);
    report.phys_unfrozen = unfrozen;
    report.ragdoll_restored = ragdoll_restored;
    report.collision_restored = collision_restored;

    // 3. Always use the game's own ped warp path (`CPed::TeleportInner`, `bWarp=1, 1, 1`)
    //    so cloth vertices, IK anchors, and physics restart at `target_pos`.
    if (entity as usize) >= USER_MIN_ADDR
        && target_pos.iter().all(|v| v.is_finite() && v.abs() < 32_768.0)
        && target_heading_deg.is_finite()
    {
        let (sn, cs) = target_heading_deg.to_radians().sin_cos();
        report.warped_entity = teleport_entity(
            gt,
            ped_ctx.ped_slab,
            ped_ctx.base,
            ped_ctx.rvas,
            entity,
            target_pos,
            Some(([cs, sn, 0.0], [-sn, cs, 0.0])),
            false,
        );
    }

    // 4. Apply clean post-warp velocity.
    if let Some(h) = handle.filter(|h| h.is_valid()) {
        report.vel_applied = set_velocity_with_handle(gt, ped_ctx.base, ped_ctx.rvas, h, post_vel);
    }

    report
}

/// Configuration slice extracted from [`MpConfig`] for the Phase 0/1 pose debug runtime.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PoseDebugConfig {
    pub skeleton_probe: bool,
    pub mirror_ped: bool,
    pub mirror_model: String,
    pub skeleton_probe_key: u32,
    pub mirror_model_key: u32,
    pub mirror_teleport_key: u32,
    pub skeleton_dump_key: u32,
    pub pose_direct_local: bool,
}

impl PoseDebugConfig {
    pub fn from_mp_config(cfg: &MpConfig) -> Self {
        Self {
            skeleton_probe: cfg.skeleton_probe,
            mirror_ped: cfg.mirror_ped,
            mirror_model: cfg.mirror_model.clone(),
            skeleton_probe_key: cfg.skeleton_probe_key,
            mirror_model_key: cfg.mirror_model_key,
            mirror_teleport_key: cfg.mirror_teleport_key,
            skeleton_dump_key: cfg.skeleton_dump_key,
            pose_direct_local: cfg.pose_direct_local,
        }
    }

    #[inline]
    pub const fn any_enabled(&self) -> bool {
        self.skeleton_probe || self.mirror_ped
    }
}

struct PoseTickState {
    pools: WorldPools,
    probe: SkeletonProbe,
    mirror: MirrorPedController,
    dumper: SkeletonDumper,
}

struct PoseTickContext {
    title_base: u64,
    rvas: RvaTable,
    engine: Arc<PoseHookEngine>,
    profiler: &'static MpProfiler,
    logger: LogHandle,
    state: Mutex<PoseTickState>,
}

impl PoseTickContext {
    fn on_main_tick(&self) {
        if self.title_base == 0 || self.rvas.local_player_ped == 0 {
            return;
        }
        let Some(ped_ptr_addr) =
            (self.title_base as usize).checked_add(self.rvas.local_player_ped as usize)
        else {
            return;
        };
        let Some(local_ped) = veh_read::<u64>(ped_ptr_addr) else {
            return;
        };
        if (local_ped as usize) < USER_MIN_ADDR {
            return;
        }

        // SAFETY: invoked exclusively from HookHub's `MainTick` trampoline on the game's main
        // simulation thread.
        let gt = unsafe { GameThread::assert_current_thread() };
        let Ok(mut st) = self.state.try_lock() else {
            return;
        };
        let now = Instant::now();
        let PoseTickState {
            ref mut pools,
            ref mut probe,
            ref mut mirror,
            ref mut dumper,
        } = *st;
        pools.refresh_frame(self.title_base, &self.rvas);
        let ped_slab = pools.peds.as_ref().map(|p| &p.slab);
        let veh_slab = pools.vehicles.as_ref().map(|v| &v.slab);
        let ctx = PedContext::new(self.title_base, &self.rvas, ped_slab, veh_slab);

        // Run Phase 1 mirror first so its newly spawned copy ped is immediately visible to Phase 0 checks.
        mirror.tick(
            &gt,
            &ctx,
            local_ped,
            &self.engine,
            Some(probe),
            self.profiler,
            &self.logger,
            now,
        );

        let copy_ped = mirror.copy_ped_ptr();
        probe.tick(
            &gt,
            &ctx,
            local_ped,
            copy_ped,
            &self.engine,
            &self.logger,
            now,
        );

        dumper.tick(&gt, &ctx, local_ped, &self.logger);
    }
}

unsafe extern "system" fn pose_main_tick_trampoline(user_data: usize) {
    if user_data == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `user_data` points to `PoseDebugRuntime::tick_ctx`, valid until `tick_token`
        // is dropped and `in_flight == 0`.
        let ctx = unsafe { &*(user_data as *const PoseTickContext) };
        ctx.on_main_tick();
    }));
}

/// Owned runtime handles for Phase 0 (`skeleton_probe`) and Phase 1 (`mirror_ped`).
///
/// Dropping this handle cleanly unregisters `MainTick`, drains all copy override slots, and
/// unregisters all `skin_mtx_*` HookHub slots before freeing context memory.
pub struct PoseDebugRuntime {
    tick_token: Option<TickToken>,
    skin_mtx_tokens: Vec<SkinMtxToken>,
    engine: Arc<PoseHookEngine>,
    _tick_ctx: Box<PoseTickContext>,
}

impl PoseDebugRuntime {
    /// Starts the Phase 0/1 pose debug runtime using the process-wide shared [`PoseHookEngine`]
    /// (installed lazily via [`ensure_pose_hook_engine`]) so local mirror (slot 0) and networked
    /// remote copies (slots `1..32`) share one set of HookHub `skin_mtx_*` wrappers.
    pub fn try_start_shared(
        hub: &HookHub,
        title_base: u64,
        rvas: RvaTable,
        cfg: &PoseDebugConfig,
        profiler: &'static MpProfiler,
        logger: LogHandle,
    ) -> Option<Self> {
        if !cfg.any_enabled() {
            return None;
        }
        let engine = ensure_pose_hook_engine("debug skeleton_probe/mirror_ped")?;
        Self::start_with_engine(hub, title_base, rvas, cfg, profiler, logger, engine, Vec::new())
    }

    /// Starts the Phase 0/1 pose debug runtime when at least one `[debug]` flag is enabled.
    ///
    /// Returns `None` with **zero hooks installed** when both `skeleton_probe` and `mirror_ped`
    /// are `false`.
    pub fn try_start(
        hub: &HookHub,
        title_base: u64,
        rvas: RvaTable,
        cfg: &PoseDebugConfig,
        profiler: &'static MpProfiler,
        logger: LogHandle,
    ) -> Option<Self> {
        if !cfg.any_enabled() {
            return None;
        }
        if !hub.has_skin_mtx() {
            logger.warn(
                "[POSE] HookHub shared mapping predates ABI v1.2 (no skin_mtx table); skipping pose hooks",
            );
            return None;
        }

        let engine = PoseHookEngine::new();
        let (skin_mtx_tokens, report) = install_skin_mtx_hooks(hub, title_base, &rvas, &engine);
        logger.important(format!(
            "[POSE] Installed HookHub skin_mtx hooks (total={} callsites: ped={}, base={}, lod={}, mp={}; skeleton_probe={}, mirror_ped={}, mirror_model='{}')",
            report.total_callsites(),
            report.ped_callsites,
            report.base_callsites,
            report.lod_callsites,
            report.mp_callsites,
            cfg.skeleton_probe,
            cfg.mirror_ped,
            if cfg.mirror_model.is_empty() {
                "same"
            } else {
                cfg.mirror_model.as_str()
            },
        ));
        for err in &report.errors {
            logger.warn(format!("[POSE] skin_mtx group install note: {err}"));
        }

        Self::start_with_engine(
            hub,
            title_base,
            rvas,
            cfg,
            profiler,
            logger,
            engine,
            skin_mtx_tokens,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with_engine(
        hub: &HookHub,
        title_base: u64,
        rvas: RvaTable,
        cfg: &PoseDebugConfig,
        profiler: &'static MpProfiler,
        logger: LogHandle,
        engine: Arc<PoseHookEngine>,
        skin_mtx_tokens: Vec<SkinMtxToken>,
    ) -> Option<Self> {
        let dump_dir = MpPaths::resolve_from_hmodule(crate::runtime::DLL_HMODULE.load(Ordering::Acquire))
            .map(|p| p.data_dir)
            .unwrap_or_else(|| PathBuf::from("GotTwoApplesMP"));

        let tick_ctx = Box::new(PoseTickContext {
            title_base,
            rvas: rvas.clone(),
            engine: Arc::clone(&engine),
            profiler,
            logger: logger.clone(),
            state: Mutex::new(PoseTickState {
                pools: WorldPools::new(),
                probe: SkeletonProbe::new(cfg.skeleton_probe, cfg.skeleton_probe_key),
                mirror: MirrorPedController::new(
                    cfg.mirror_ped,
                    &cfg.mirror_model,
                    cfg.mirror_model_key,
                    cfg.mirror_teleport_key,
                    cfg.pose_direct_local,
                ),
                dumper: SkeletonDumper::new(cfg.skeleton_dump_key, dump_dir),
            }),
        });

        let spec = CallsiteSpec {
            kind: CallsiteKind::MainTick,
            callsite_addr: (title_base as usize).wrapping_add(rvas.main_tick_callsite as usize),
            expected_orig_target: (title_base as usize)
                .wrapping_add(rvas.main_tick_orig_target as usize),
            allow_foreign_e8_chain: true,
        };
        let tick_token = match hub.register_callsite(
            spec,
            PRIORITY_MP + 10,
            pose_main_tick_trampoline,
            &*tick_ctx as *const PoseTickContext as usize,
        ) {
            Ok(tok) => {
                logger.info("[POSE] Registered HookHub MainTick callback for pose debug prototype");
                Some(tok)
            }
            Err(e) => {
                logger.error(format!("[POSE] Failed to register MainTick callback: {e}"));
                None
            }
        };

        Some(Self {
            tick_token,
            skin_mtx_tokens,
            engine,
            _tick_ctx: tick_ctx,
        })
    }
}

impl Drop for PoseDebugRuntime {
    fn drop(&mut self) {
        // 1. Stop new MainTick invocations and wait for any in-flight tick to finish.
        self.tick_token = None;
        // 2. Unregister mirror slot 0 & local capture (only clear all slots when owning private tokens).
        if self.skin_mtx_tokens.is_empty() {
            self.engine.unregister_copy_slot(0);
        } else {
            self.engine.clear_all();
        }
        // 3. Unregister any private HookHub `skin_mtx_*` wrapper slots (waits for stub `in_flight == 0`).
        self.skin_mtx_tokens.clear();
        // 4. `_tick_ctx` and `engine` drop safely after all callbacks have drained.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gottwoapples_hookhub::SkinMtxGroup;
    use tempfile::tempdir;

    #[test]
    fn default_config_installs_zero_pose_hooks() {
        let dir = tempdir().expect("tempdir");
        let log = LogHandle::start(dir.path().join("mp.log"), dir.path().join("profile.log"));
        let prof: &'static MpProfiler = Box::leak(Box::new(MpProfiler::new(false)));

        let pid = std::process::id();
        let hub = HookHub::attach_or_create_named(
            &format!("Local\\G2A_PoseDefaultOff_{pid}"),
            &format!("Local\\G2A_PoseDefaultOffMtx_{pid}"),
        )
        .expect("isolated hub");

        let cfg = PoseDebugConfig::from_mp_config(&MpConfig::default());
        assert!(!cfg.any_enabled());

        let rt = PoseDebugRuntime::try_start(&hub, 0x1_4000_0000, RvaTable::default(), &cfg, prof, log.clone());
        assert!(rt.is_none(), "default config must not start PoseDebugRuntime");
        assert!(hub.skin_mtx_stub(SkinMtxGroup::Ped).is_none());
        assert!(hub.skin_mtx_stub(SkinMtxGroup::Base).is_none());
        assert!(hub.skin_mtx_stub(SkinMtxGroup::Lod).is_none());
        assert!(hub.skin_mtx_stub(SkinMtxGroup::Mp).is_none());

        log.shutdown();
    }

    #[test]
    fn shared_pose_hook_context_stays_uninstalled_until_first_copy() {
        let dir = tempdir().expect("tempdir");
        let log = LogHandle::start(dir.path().join("mp.log"), dir.path().join("profile.log"));

        let pid = std::process::id();
        let hub: &'static HookHub = Box::leak(Box::new(
            HookHub::attach_or_create_named(
                &format!("Local\\G2A_PoseLazyOff_{pid}"),
                &format!("Local\\G2A_PoseLazyOffMtx_{pid}"),
            )
            .expect("isolated hub"),
        ));

        // Registering context alone installs ZERO hooks and creates NO engine.
        register_pose_hook_context(hub, 0x1_4000_0000, RvaTable::default(), log.clone());
        assert!(!has_installed_pose_hooks());
        assert!(current_pose_hook_engine().is_none());

        shutdown_shared_pose_hooks();
        assert!(!has_installed_pose_hooks());
        assert!(current_pose_hook_engine().is_none());
        log.shutdown();
    }
}
