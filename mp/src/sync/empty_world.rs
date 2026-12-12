// SPDX-License-Identifier: GPL-3.0-or-later
//! Built-in Empty World [`SyncModule`] (`sync_empty_world`).
//!
//! Forces zero ambient traffic and pedestrians while in an MP session (hosting or joined) so
//! GotTwoApples MP works standalone without requiring the trainer menu:
//! - While a session is active and `empty_world` is enabled in MP Settings (`mp.ini`, default `on`):
//!   - Writes ped and vehicle population densities to `0.0` every game tick (cheap VEH writes).
//!   - Runs [`gottwoapples_game::population::AmbientClearer`] incrementally (`radius = 150 m`),
//!     excluding all live MP copies (`sync::world::with_world`: `vehicle_copies[*].entity`,
//!     `player_copies[*].entity`) and `local_vehicle_entity` (in addition to `AmbientClearer`'s
//!     built-in skips for local ped, local vehicle + occupants, dead slots, and player peds).
//! - Turning the setting off mid-session restores density to `1.0` once on the next game tick and
//!   stops clearing immediately.
//! - On [`SyncModule::on_session_end`], restores density to `1.0` once: immediately when invoked on
//!   the game thread, or deferred to the next game tick when invoked off the game thread (matching
//!   [`crate::sync::world_env`] and [`crate::sync::mission_lock`]).
//! - Logs one line on session enter, one line on session leave, and a 30-second summary of removed
//!   ambient entities.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use gottwoapples_game::budget::FrameBudget;
use gottwoapples_game::entity::GameThread;
use gottwoapples_game::mem::{PoolSlabDiscovery, USER_MIN_ADDR};
use gottwoapples_game::population::{
    AmbientClearer, ClearConfig, ClearEarlyReturn, ClearStepReport, DEFAULT_CLEAR_RADIUS_M,
    ReplicaHint, set_ped_density, set_vehicle_density,
};
use gottwoapples_game::rva::RvaTable;
use gottwoapples_mp_proto::EntityKind;

use crate::config::{WorldMode, live_empty_world, live_world_mode};
use crate::logger::LogHandle;
use crate::sync::population::Role;
use crate::sync::world;
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Periodic summary logging cadence while Empty World is active.
pub const SUMMARY_INTERVAL: Duration = Duration::from_secs(30);

/// Clear radius (meters) around the local player used by [`EmptyWorldModule`].
pub const EMPTY_WORLD_CLEAR_RADIUS_M: f32 = DEFAULT_CLEAR_RADIUS_M;

/// Game-thread population backend driven by [`EmptyWorldModule`].
///
/// Implemented by [`LivePopulationBackend`] in production and replaceable in headless unit tests.
pub trait PopulationBackend: Send {
    /// Returns `true` only for test backends that can execute without `&GameThread` / `title_base`.
    fn allows_headless(&self) -> bool {
        false
    }

    fn set_ped_density(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        mult: f32,
    ) -> bool;

    fn set_vehicle_density(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        mult: f32,
    ) -> bool;

    fn clear_ambient_step(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        radius_m: f32,
        exclude: &[u64],
        budget: &mut FrameBudget,
    ) -> ClearStepReport;

    /// Shared-world Follower double sweep: retires only positively matched local ambient doubles
    /// (same model within 1.8 m ped / 3.5 m car, no passengers, at most 8 per tick).
    #[allow(clippy::too_many_arguments)]
    fn sweep_doubles_step(
        &mut self,
        _gt: Option<&GameThread>,
        _title_base: u64,
        _rvas: &RvaTable,
        _radius_m: f32,
        _exclude: &[u64],
        _ped_replicas: &[ReplicaHint],
        _car_replicas: &[ReplicaHint],
        _budget: &mut FrameBudget,
    ) -> ClearStepReport {
        ClearStepReport::default()
    }

    fn reset_clearer(&mut self) {}

    /// Most recent `vehicle_pool` slab discovery outcome from the clearer, if any.
    fn last_veh_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
        None
    }

    /// Most recent `ped_pool` slab discovery outcome from the clearer, if any.
    fn last_ped_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
        None
    }
}

/// Production [`PopulationBackend`] delegating to [`gottwoapples_game::population`].
#[derive(Default)]
pub struct LivePopulationBackend {
    clearer: AmbientClearer,
}

impl LivePopulationBackend {
    pub fn new() -> Self {
        Self {
            clearer: AmbientClearer::new(ClearConfig::default()),
        }
    }
}

impl PopulationBackend for LivePopulationBackend {
    fn set_ped_density(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        mult: f32,
    ) -> bool {
        let Some(gt) = gt else {
            return false;
        };
        set_ped_density(gt, title_base, rvas, mult)
    }

    fn set_vehicle_density(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        mult: f32,
    ) -> bool {
        let Some(gt) = gt else {
            return false;
        };
        set_vehicle_density(gt, title_base, rvas, mult)
    }

    fn clear_ambient_step(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        radius_m: f32,
        exclude: &[u64],
        budget: &mut FrameBudget,
    ) -> ClearStepReport {
        let Some(gt) = gt else {
            return ClearStepReport::default();
        };
        self.clearer
            .step(gt, title_base, rvas, radius_m, exclude, budget)
    }

    fn sweep_doubles_step(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        radius_m: f32,
        exclude: &[u64],
        ped_replicas: &[ReplicaHint],
        car_replicas: &[ReplicaHint],
        budget: &mut FrameBudget,
    ) -> ClearStepReport {
        let Some(gt) = gt else {
            return ClearStepReport::default();
        };
        self.clearer.sweep_doubles(
            gt,
            title_base,
            rvas,
            radius_m,
            exclude,
            ped_replicas,
            car_replicas,
            budget,
        )
    }

    fn reset_clearer(&mut self) {
        self.clearer.reset();
    }

    fn last_veh_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
        self.clearer.last_veh_slab_discovery()
    }

    fn last_ped_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
        self.clearer.last_ped_slab_discovery()
    }
}

enum EnabledSource {
    /// Reads the process-wide setting published by `mp.ini` and the MP Settings menu.
    LiveConfig,
    /// Isolated atomic flag for deterministic headless unit tests.
    Override(Arc<AtomicBool>),
}

impl EnabledSource {
    #[inline]
    fn is_enabled(&self) -> bool {
        match self {
            Self::LiveConfig => live_empty_world(),
            Self::Override(flag) => flag.load(Ordering::Acquire),
        }
    }
}

enum WorldModeSource {
    LiveConfig,
    Override(Arc<AtomicU8>),
}

impl WorldModeSource {
    #[inline]
    fn mode(&self) -> WorldMode {
        match self {
            Self::LiveConfig => live_world_mode(),
            Self::Override(v) => WorldMode::from_u8(v.load(Ordering::Acquire)),
        }
    }
}

/// Built-in `empty_world` [`SyncModule`].
pub struct EmptyWorldModule {
    backend: Box<dyn PopulationBackend>,
    enabled_source: EnabledSource,
    mode_source: WorldModeSource,
    logger: Option<LogHandle>,
    clear_radius_m: f32,
    session_active: bool,
    density_suppressed: bool,
    restore_pending: bool,
    // Game-thread context cached for synchronous restore on `on_session_end`.
    game_thread_id: Option<ThreadId>,
    cached_title_base: u64,
    cached_rvas: Option<RvaTable>,
    // Reusable scratch buffers (zero per-frame allocs).
    exclude_scratch: Vec<u64>,
    ped_replicas_scratch: Vec<ReplicaHint>,
    car_replicas_scratch: Vec<ReplicaHint>,
    // The local player's most recent vehicles (newest last), kept so a car you just got out of
    // is not cleared as ambient traffic.
    recent_local_vehicles: Vec<u64>,
    // Summary telemetry counters.
    summary_window_start: Option<Instant>,
    window_peds_removed: u64,
    window_vehs_removed: u64,
    session_peds_removed: u64,
    session_vehs_removed: u64,
    // Once-per-session pool slab discovery & first-time-per-reason early-return diagnostics.
    veh_slab_logged: bool,
    ped_slab_logged: bool,
    early_return_logged_mask: u32,
}

impl EmptyWorldModule {
    /// Creates a production [`EmptyWorldModule`] backed by [`LivePopulationBackend`].
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self::new_inner(
            Box::new(LivePopulationBackend::new()),
            EnabledSource::LiveConfig,
            WorldModeSource::LiveConfig,
            logger,
        )
    }

    /// Creates an [`EmptyWorldModule`] with a custom [`PopulationBackend`] and an isolated
    /// `enabled` toggle (defaults to `WorldMode::Empty`, used by headless unit tests).
    pub fn with_backend(
        backend: Box<dyn PopulationBackend>,
        enabled: Arc<AtomicBool>,
        logger: Option<LogHandle>,
    ) -> Self {
        Self::new_inner(
            backend,
            EnabledSource::Override(enabled),
            WorldModeSource::Override(Arc::new(AtomicU8::new(WorldMode::Empty as u8))),
            logger,
        )
    }

    /// Creates an [`EmptyWorldModule`] with isolated `enabled` and `WorldMode` overrides (tests).
    pub fn with_backend_and_mode(
        backend: Box<dyn PopulationBackend>,
        enabled: Arc<AtomicBool>,
        mode: Arc<AtomicU8>,
        logger: Option<LogHandle>,
    ) -> Self {
        Self::new_inner(
            backend,
            EnabledSource::Override(enabled),
            WorldModeSource::Override(mode),
            logger,
        )
    }

    fn new_inner(
        backend: Box<dyn PopulationBackend>,
        enabled_source: EnabledSource,
        mode_source: WorldModeSource,
        logger: Option<LogHandle>,
    ) -> Self {
        Self {
            backend,
            enabled_source,
            mode_source,
            logger,
            clear_radius_m: EMPTY_WORLD_CLEAR_RADIUS_M,
            session_active: false,
            density_suppressed: false,
            restore_pending: false,
            game_thread_id: None,
            cached_title_base: 0,
            cached_rvas: None,
            exclude_scratch: Vec::with_capacity(64),
            ped_replicas_scratch: Vec::with_capacity(64),
            car_replicas_scratch: Vec::with_capacity(64),
            recent_local_vehicles: Vec::with_capacity(RECENT_LOCAL_VEHICLES),
            summary_window_start: None,
            window_peds_removed: 0,
            window_vehs_removed: 0,
            session_peds_removed: 0,
            session_vehs_removed: 0,
            veh_slab_logged: false,
            ped_slab_logged: false,
            early_return_logged_mask: 0,
        }
    }

    /// Returns `true` when Empty World currently has density suppressed (`0.0`).
    #[inline]
    pub const fn is_density_suppressed(&self) -> bool {
        self.density_suppressed
    }

    /// Returns `true` when an off-thread `on_session_end` deferred density restoration to the next
    /// game tick.
    #[inline]
    pub const fn is_restore_pending(&self) -> bool {
        self.restore_pending
    }

    #[inline]
    fn is_enabled(&self) -> bool {
        self.enabled_source.is_enabled()
    }

    #[inline]
    fn can_run_game_ops(&self, ctx: &TickCtx<'_>) -> bool {
        self.backend.allows_headless()
            || (ctx.game.is_some() && ctx.title_base >= USER_MIN_ADDR as u64)
    }

    #[inline]
    fn is_on_game_thread(&self) -> bool {
        self.game_thread_id == Some(std::thread::current().id())
    }

    fn log_info(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = self.logger.as_ref().or(ctx_logger) {
            log.info(msg);
        }
    }

    fn log_warn(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = self.logger.as_ref().or(ctx_logger) {
            log.warn(msg);
        }
    }

    fn maybe_log_slab_discoveries(&mut self, ctx_logger: Option<&LogHandle>) {
        if !self.veh_slab_logged
            && let Some(diag) = self.backend.last_veh_slab_discovery()
        {
            self.veh_slab_logged = true;
            let msg = format!("[empty_world] vehicle_pool slab: {diag}");
            if diag.is_ok() {
                self.log_info(ctx_logger, msg);
            } else {
                self.log_warn(ctx_logger, msg);
            }
        }
        if !self.ped_slab_logged
            && let Some(diag) = self.backend.last_ped_slab_discovery()
        {
            self.ped_slab_logged = true;
            let msg = format!("[empty_world] ped_pool slab: {diag}");
            if diag.is_ok() {
                self.log_info(ctx_logger, msg);
            } else {
                self.log_warn(ctx_logger, msg);
            }
        }
    }

    fn maybe_log_early_return(&mut self, ctx_logger: Option<&LogHandle>, reason: ClearEarlyReturn) {
        let bit = reason.bit();
        if (self.early_return_logged_mask & bit) != 0 {
            return;
        }
        self.early_return_logged_mask |= bit;
        self.log_warn(
            ctx_logger,
            format!(
                "[empty_world] clear step returned early: {}",
                reason.as_str()
            ),
        );
    }

    fn restore_density_once(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> (bool, bool) {
        let ped_ok = self.backend.set_ped_density(gt, title_base, rvas, 1.0);
        let veh_ok = self.backend.set_vehicle_density(gt, title_base, rvas, 1.0);
        self.density_suppressed = false;
        self.restore_pending = false;
        self.backend.reset_clearer();
        (ped_ok, veh_ok)
    }

    fn collect_world_exclusions(&mut self) {
        self.exclude_scratch.clear();
        world::with_world(|w| {
            for vc in w.vehicle_copies.values() {
                if vc.entity != 0 {
                    self.exclude_scratch.push(vc.entity);
                }
            }
            for pc in w.player_copies.values() {
                if pc.entity != 0 {
                    self.exclude_scratch.push(pc.entity);
                }
            }
            for ec in w.entity_copies.values() {
                if ec.entity != 0 {
                    self.exclude_scratch.push(ec.entity);
                }
            }
            if w.local_vehicle_entity != 0 {
                self.exclude_scratch.push(w.local_vehicle_entity);
            }
        });
        let cur = world::with_world(|w| w.local_vehicle_entity);
        remember_local_vehicle(&mut self.recent_local_vehicles, cur);
        for &v in &self.recent_local_vehicles {
            if !self.exclude_scratch.contains(&v) {
                self.exclude_scratch.push(v);
            }
        }
    }

    fn collect_follower_replicas(&mut self) -> Role {
        self.ped_replicas_scratch.clear();
        self.car_replicas_scratch.clear();
        world::with_world(|w| {
            let role = w.population_role.role;
            if role == Role::Follower {
                for (net_id, hint) in &w.entity_hints {
                    if hint.entity == 0 || hint.dead || !w.entity_copies.contains_key(net_id) {
                        continue;
                    }
                    let spot = ReplicaHint {
                        model: hint.model,
                        pos: hint.pos,
                    };
                    match hint.kind {
                        EntityKind::Ped => self.ped_replicas_scratch.push(spot),
                        EntityKind::Vehicle => self.car_replicas_scratch.push(spot),
                    }
                }
            }
            role
        })
    }
}

/// How many of the local player's recent vehicles Empty World never clears.
pub const RECENT_LOCAL_VEHICLES: usize = 3;

/// Records `cur` (the local player's vehicle this frame, `0` on foot) as most recent, keeping
/// at most [`RECENT_LOCAL_VEHICLES`] distinct entries.
fn remember_local_vehicle(recent: &mut Vec<u64>, cur: u64) {
    if cur == 0 || recent.last() == Some(&cur) {
        return;
    }
    recent.retain(|&v| v != cur);
    recent.push(cur);
    if recent.len() > RECENT_LOCAL_VEHICLES {
        recent.remove(0);
    }
}

#[cfg(test)]
mod recent_vehicle_tests {
    use super::{RECENT_LOCAL_VEHICLES, remember_local_vehicle};

    #[test]
    fn keeps_last_three_distinct_vehicles() {
        let mut r = Vec::new();
        for v in [0, 10, 10, 0, 20, 30, 10, 40] {
            remember_local_vehicle(&mut r, v);
        }
        assert_eq!(r, vec![30, 10, 40]);
        assert_eq!(r.len(), RECENT_LOCAL_VEHICLES);
    }
}

impl SyncModule for EmptyWorldModule {
    fn name(&self) -> &'static str {
        "empty_world"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, _info: &SessionStartInfo) {
        self.session_active = true;
        self.summary_window_start = None;
        self.window_peds_removed = 0;
        self.window_vehs_removed = 0;
        self.session_peds_removed = 0;
        self.session_vehs_removed = 0;
        self.veh_slab_logged = false;
        self.ped_slab_logged = false;
        self.early_return_logged_mask = 0;
        let enabled = self.is_enabled();
        self.log_info(
            None,
            format!(
                "[empty_world] entered session (enabled={enabled}, radius={:.0}m)",
                self.clear_radius_m
            ),
        );
    }

    fn on_session_end(&mut self, reason: &str) {
        if !self.session_active && !self.density_suppressed {
            return;
        }
        let total_peds = self.session_peds_removed;
        let total_vehs = self.session_vehs_removed;
        self.session_active = false;
        self.summary_window_start = None;
        self.window_peds_removed = 0;
        self.window_vehs_removed = 0;
        self.session_peds_removed = 0;
        self.session_vehs_removed = 0;
        self.veh_slab_logged = false;
        self.ped_slab_logged = false;
        self.early_return_logged_mask = 0;

        if self.density_suppressed {
            let can_restore_now = self.is_on_game_thread()
                && (self.backend.allows_headless()
                    || self.cached_title_base >= USER_MIN_ADDR as u64);
            if can_restore_now {
                let rvas = self.cached_rvas.clone().unwrap_or_default();
                let base = self.cached_title_base;
                let (ped_ok, veh_ok) = if self.backend.allows_headless() {
                    self.restore_density_once(None, base, &rvas)
                } else {
                    // SAFETY: `self.game_thread_id` was recorded inside `on_tick` while holding
                    // `ctx.game: Some(&GameThread)`, and we verified we are still on that exact
                    // game simulation thread.
                    let gt = unsafe { GameThread::assert_current_thread() };
                    self.restore_density_once(Some(&gt), base, &rvas)
                };
                self.log_info(
                    None,
                    format!(
                        "[empty_world] left session ({reason}): restored density to 1.0 (ped_ok={ped_ok}, veh_ok={veh_ok}, removed peds={total_peds}, vehs={total_vehs})"
                    ),
                );
            } else {
                self.restore_pending = true;
                self.log_info(
                    None,
                    format!(
                        "[empty_world] left session ({reason}): off game thread, deferring density restore to next game tick (removed peds={total_peds}, vehs={total_vehs})"
                    ),
                );
            }
        } else {
            self.restore_pending = false;
            self.backend.reset_clearer();
            self.log_info(
                None,
                format!(
                    "[empty_world] left session ({reason}): density unchanged (removed peds={total_peds}, vehs={total_vehs})"
                ),
            );
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if !self.can_run_game_ops(ctx) {
            return;
        }
        self.game_thread_id = Some(std::thread::current().id());
        crate::profiler::publish_title_base(ctx.title_base);
        if self.cached_rvas.is_none() || self.cached_title_base != ctx.title_base {
            self.cached_title_base = ctx.title_base;
            self.cached_rvas = Some(ctx.rvas.clone());
        }

        let world_mode = self.mode_source.mode();
        let enabled = self.is_enabled();

        // Handle a deferred density restore from an earlier off-thread `on_session_end`.
        if self.restore_pending {
            if !self.session_active || world_mode != WorldMode::Empty || !enabled {
                if self.density_suppressed {
                    let (ped_ok, veh_ok) =
                        self.restore_density_once(ctx.game, ctx.title_base, ctx.rvas);
                    self.log_info(
                        ctx.logger,
                        format!(
                            "[empty_world] completed deferred density restore to 1.0 (ped_ok={ped_ok}, veh_ok={veh_ok})"
                        ),
                    );
                } else {
                    self.restore_pending = false;
                }
                if !self.session_active {
                    return;
                }
            } else {
                // Re-entered a session with Empty World enabled before deferred restore ran;
                // stay suppressed without bouncing 1.0 -> 0.0.
                self.restore_pending = false;
            }
        }

        if !self.session_active {
            return;
        }

        match world_mode {
            WorldMode::Solo => {
                if self.density_suppressed {
                    let _ = self.restore_density_once(ctx.game, ctx.title_base, ctx.rvas);
                }
                return;
            }
            WorldMode::Shared => {
                // In Shared World mode, `PopulationModule` owns per-lane density suppression.
                // Restore any legacy Empty World density suppression once, do nothing for
                // Solo/Owner, and run ONLY the follower double sweep for Followers.
                if self.density_suppressed {
                    let _ = self.restore_density_once(ctx.game, ctx.title_base, ctx.rvas);
                }
                let role = self.collect_follower_replicas();
                if role != Role::Follower {
                    return;
                }
                if self.ped_replicas_scratch.is_empty() && self.car_replicas_scratch.is_empty() {
                    return;
                }
                if ctx.budget.overrun() {
                    self.maybe_log_early_return(ctx.logger, ClearEarlyReturn::BudgetOverrun);
                } else {
                    self.collect_world_exclusions();
                    let report = self.backend.sweep_doubles_step(
                        ctx.game,
                        ctx.title_base,
                        ctx.rvas,
                        self.clear_radius_m,
                        &self.exclude_scratch,
                        &self.ped_replicas_scratch,
                        &self.car_replicas_scratch,
                        ctx.budget,
                    );
                    self.maybe_log_slab_discoveries(ctx.logger);
                    if let Some(reason) = report.early_return {
                        self.maybe_log_early_return(ctx.logger, reason);
                    }
                    let p = u64::from(report.peds_removed);
                    let v = u64::from(report.vehicles_removed);
                    self.window_peds_removed += p;
                    self.window_vehs_removed += v;
                    self.session_peds_removed += p;
                    self.session_vehs_removed += v;
                }
                return;
            }
            WorldMode::Empty => {}
        }

        if !enabled {
            if self.density_suppressed {
                let (ped_ok, veh_ok) =
                    self.restore_density_once(ctx.game, ctx.title_base, ctx.rvas);
                self.summary_window_start = None;
                self.window_peds_removed = 0;
                self.window_vehs_removed = 0;
                self.log_info(
                    ctx.logger,
                    format!(
                        "[empty_world] disabled mid-session: restored density to 1.0 (ped_ok={ped_ok}, veh_ok={veh_ok})"
                    ),
                );
            }
            return;
        }

        // Session active & Empty World enabled: keep density at 0.0 every frame (cheap).
        let _ = self
            .backend
            .set_ped_density(ctx.game, ctx.title_base, ctx.rvas, 0.0);
        let _ = self
            .backend
            .set_vehicle_density(ctx.game, ctx.title_base, ctx.rvas, 0.0);

        if !self.density_suppressed {
            self.density_suppressed = true;
            self.summary_window_start = Some(ctx.now);
        }

        // Budgeted incremental clear around local player, excluding all MP copies & local vehicle.
        if ctx.budget.overrun() {
            self.maybe_log_early_return(ctx.logger, ClearEarlyReturn::BudgetOverrun);
        } else {
            self.collect_world_exclusions();
            let report = self.backend.clear_ambient_step(
                ctx.game,
                ctx.title_base,
                ctx.rvas,
                self.clear_radius_m,
                &self.exclude_scratch,
                ctx.budget,
            );
            self.maybe_log_slab_discoveries(ctx.logger);
            if let Some(reason) = report.early_return {
                self.maybe_log_early_return(ctx.logger, reason);
            }
            let p = u64::from(report.peds_removed);
            let v = u64::from(report.vehicles_removed);
            self.window_peds_removed += p;
            self.window_vehs_removed += v;
            self.session_peds_removed += p;
            self.session_vehs_removed += v;
        }

        // 30-second periodic summary log.
        let window_start = *self.summary_window_start.get_or_insert(ctx.now);
        if ctx.now.saturating_duration_since(window_start) >= SUMMARY_INTERVAL {
            let win_total = self.window_peds_removed + self.window_vehs_removed;
            let ses_total = self.session_peds_removed + self.session_vehs_removed;
            self.log_info(
                ctx.logger,
                format!(
                    "[empty_world] 30s summary: removed {win_total} entities (peds={}, vehs={}; session total={ses_total})",
                    self.window_peds_removed, self.window_vehs_removed,
                ),
            );
            self.window_peds_removed = 0;
            self.window_vehs_removed = 0;
            self.summary_window_start = Some(ctx.now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetQueues;
    use crate::session::SessionSnapshot;
    use crate::sync::world::{PlayerCopy, VehicleCopy};
    use std::sync::Mutex;
    use tempfile::tempdir;

    #[derive(Clone, Debug, Default)]
    struct FakePopState {
        ped_densities: Vec<f32>,
        veh_densities: Vec<f32>,
        clear_calls: Vec<(f32, Vec<u64>)>,
        double_sweep_calls: Vec<(usize, usize)>,
        next_report: ClearStepReport,
        resets: u32,
        veh_slab_diag: Option<PoolSlabDiscovery>,
        ped_slab_diag: Option<PoolSlabDiscovery>,
    }

    struct FakePopBackend {
        state: Arc<Mutex<FakePopState>>,
    }

    impl FakePopBackend {
        fn new(next_report: ClearStepReport) -> (Self, Arc<Mutex<FakePopState>>) {
            let state = Arc::new(Mutex::new(FakePopState {
                next_report,
                ..FakePopState::default()
            }));
            (
                Self {
                    state: Arc::clone(&state),
                },
                state,
            )
        }
    }

    impl PopulationBackend for FakePopBackend {
        fn allows_headless(&self) -> bool {
            true
        }

        fn set_ped_density(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
            mult: f32,
        ) -> bool {
            self.state.lock().unwrap().ped_densities.push(mult);
            true
        }

        fn set_vehicle_density(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
            mult: f32,
        ) -> bool {
            self.state.lock().unwrap().veh_densities.push(mult);
            true
        }

        fn clear_ambient_step(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
            radius_m: f32,
            exclude: &[u64],
            _budget: &mut FrameBudget,
        ) -> ClearStepReport {
            let mut st = self.state.lock().unwrap();
            let mut sorted = exclude.to_vec();
            sorted.sort_unstable();
            st.clear_calls.push((radius_m, sorted));
            st.next_report
        }

        fn sweep_doubles_step(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
            _radius_m: f32,
            _exclude: &[u64],
            ped_replicas: &[ReplicaHint],
            car_replicas: &[ReplicaHint],
            _budget: &mut FrameBudget,
        ) -> ClearStepReport {
            let mut st = self.state.lock().unwrap();
            st.double_sweep_calls
                .push((ped_replicas.len(), car_replicas.len()));
            st.next_report
        }

        fn reset_clearer(&mut self) {
            self.state.lock().unwrap().resets += 1;
        }

        fn last_veh_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
            self.state.lock().unwrap().veh_slab_diag
        }

        fn last_ped_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
            self.state.lock().unwrap().ped_slab_diag
        }
    }

    fn sample_start_info() -> SessionStartInfo {
        SessionStartInfo {
            local_player_id: 1,
            local_player_name: "Tide".into(),
            server_name: "Empty World Test".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: gottwoapples_mp_proto::caps::ALL_V3,
            is_hosting: true,
        }
    }

    fn run_tick(module: &mut EmptyWorldModule, now: Instant, logger: Option<&LogHandle>) {
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let mut budget = FrameBudget::start_frame();
        let snap = SessionSnapshot::default();
        let mut ctx = TickCtx {
            game: None,
            title_base: 0,
            rvas: &rvas,
            budget: &mut budget,
            outbound: &outbound,
            session: &snap,
            now,
            dt_secs: 0.016,
            logger,
        };
        module.on_tick(&mut ctx);
    }

    #[test]
    fn enter_tick_leave_restores_density_once_and_passes_world_exclusions() {
        world::clear();
        world::with_world(|w| {
            w.vehicle_copies.insert(
                10,
                VehicleCopy {
                    entity: 0x2000_0010,
                    owner_id: 2,
                    model: 0xAA,
                },
            );
            w.vehicle_copies.insert(
                11,
                VehicleCopy {
                    entity: 0, // pending spawn -> skipped
                    owner_id: 3,
                    model: 0xBB,
                },
            );
            w.player_copies.insert(2, PlayerCopy { entity: 0x2000_0020 });
            w.local_vehicle_entity = 0x2000_0030;
        });

        let enabled = Arc::new(AtomicBool::new(true));
        let (backend, state) = FakePopBackend::new(ClearStepReport {
            peds_removed: 2,
            vehicles_removed: 1,
            slots_scanned: 96,
            early_return: None,
        });
        let mut m = EmptyWorldModule::with_backend(Box::new(backend), Arc::clone(&enabled), None);

        let t0 = Instant::now();
        // Idle ticks before session start must do nothing.
        run_tick(&mut m, t0, None);
        assert!(state.lock().unwrap().ped_densities.is_empty());

        // Enter session and run 2 ticks.
        m.on_session_start(&sample_start_info());
        run_tick(&mut m, t0, None);
        run_tick(&mut m, t0 + Duration::from_millis(16), None);
        assert!(m.is_density_suppressed());

        {
            let st = state.lock().unwrap();
            assert_eq!(st.ped_densities, vec![0.0, 0.0]);
            assert_eq!(st.veh_densities, vec![0.0, 0.0]);
            assert_eq!(st.clear_calls.len(), 2);
            assert_eq!(st.clear_calls[0].0, EMPTY_WORLD_CLEAR_RADIUS_M);
            assert_eq!(
                st.clear_calls[0].1,
                vec![0x2000_0010, 0x2000_0020, 0x2000_0030]
            );
        }

        // Leave session on same (game) thread -> restores density to 1.0 ONCE.
        m.on_session_end("Left session");
        assert!(!m.is_density_suppressed());
        assert!(!m.is_restore_pending());

        // Duplicate leave and subsequent ticks after leave must NOT write density again.
        m.on_session_end("Duplicate leave");
        run_tick(&mut m, t0 + Duration::from_millis(32), None);
        run_tick(&mut m, t0 + Duration::from_millis(48), None);

        let st = state.lock().unwrap();
        assert_eq!(st.ped_densities, vec![0.0, 0.0, 1.0]);
        assert_eq!(st.veh_densities, vec![0.0, 0.0, 1.0]);
        assert_eq!(st.clear_calls.len(), 2);
        world::clear();
    }

    #[test]
    fn mid_session_toggle_off_restores_once_and_toggle_on_resumes() {
        world::clear();
        let enabled = Arc::new(AtomicBool::new(true));
        let (backend, state) = FakePopBackend::new(ClearStepReport::default());
        let mut m = EmptyWorldModule::with_backend(Box::new(backend), Arc::clone(&enabled), None);

        let t0 = Instant::now();
        m.on_session_start(&sample_start_info());
        run_tick(&mut m, t0, None);
        assert!(m.is_density_suppressed());

        // Turn OFF mid-session -> next tick restores 1.0 ONCE; ticks after stay quiet.
        enabled.store(false, Ordering::Release);
        run_tick(&mut m, t0 + Duration::from_millis(16), None);
        assert!(!m.is_density_suppressed());
        run_tick(&mut m, t0 + Duration::from_millis(32), None);
        run_tick(&mut m, t0 + Duration::from_millis(48), None);

        {
            let st = state.lock().unwrap();
            assert_eq!(st.ped_densities, vec![0.0, 1.0]);
            assert_eq!(st.veh_densities, vec![0.0, 1.0]);
            assert_eq!(st.clear_calls.len(), 1);
        }

        // Leaving while already disabled does NOT emit a duplicate restore.
        m.on_session_end("Left while off");
        assert_eq!(state.lock().unwrap().ped_densities, vec![0.0, 1.0]);

        // Start a new session with setting OFF -> zero density calls.
        m.on_session_start(&sample_start_info());
        run_tick(&mut m, t0 + Duration::from_millis(64), None);
        assert_eq!(state.lock().unwrap().ped_densities, vec![0.0, 1.0]);

        // Toggle ON mid-session -> immediately suppresses density & clears.
        enabled.store(true, Ordering::Release);
        run_tick(&mut m, t0 + Duration::from_millis(80), None);
        assert!(m.is_density_suppressed());
        assert_eq!(state.lock().unwrap().ped_densities, vec![0.0, 1.0, 0.0]);
        assert_eq!(state.lock().unwrap().clear_calls.len(), 2);

        // Leave session -> restores 1.0 ONCE.
        m.on_session_end("Done");
        assert_eq!(state.lock().unwrap().ped_densities, vec![0.0, 1.0, 0.0, 1.0]);
        assert_eq!(state.lock().unwrap().veh_densities, vec![0.0, 1.0, 0.0, 1.0]);
    }

    #[test]
    fn off_thread_session_end_defers_restore_to_next_game_tick() {
        world::clear();
        let enabled = Arc::new(AtomicBool::new(true));
        let (backend, state) = FakePopBackend::new(ClearStepReport::default());
        let mut m = EmptyWorldModule::with_backend(Box::new(backend), Arc::clone(&enabled), None);

        let t0 = Instant::now();
        m.on_session_start(&sample_start_info());
        run_tick(&mut m, t0, None);
        assert!(m.is_density_suppressed());

        // Move to another thread and end session -> must defer, NOT call restore off-thread.
        let mut m = std::thread::spawn(move || {
            m.on_session_end("Driver stopped off-thread");
            assert!(m.is_restore_pending());
            assert!(m.is_density_suppressed());
            m
        })
        .join()
        .expect("join thread");

        assert_eq!(state.lock().unwrap().ped_densities, vec![0.0]);
        assert_eq!(state.lock().unwrap().veh_densities, vec![0.0]);

        // Next game tick performs the deferred restore ONCE.
        run_tick(&mut m, t0 + Duration::from_millis(16), None);
        assert!(!m.is_restore_pending());
        assert!(!m.is_density_suppressed());
        assert_eq!(state.lock().unwrap().ped_densities, vec![0.0, 1.0]);
        assert_eq!(state.lock().unwrap().veh_densities, vec![0.0, 1.0]);

        // Subsequent idle ticks do nothing.
        run_tick(&mut m, t0 + Duration::from_millis(32), None);
        run_tick(&mut m, t0 + Duration::from_millis(48), None);
        assert_eq!(state.lock().unwrap().ped_densities, vec![0.0, 1.0]);
        assert_eq!(state.lock().unwrap().veh_densities, vec![0.0, 1.0]);
    }

    #[test]
    fn logs_enter_leave_and_30s_summary() {
        world::clear();
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp.log");
        let prof_path = dir.path().join("profile.log");
        let log = LogHandle::start(log_path.clone(), prof_path);

        let enabled = Arc::new(AtomicBool::new(true));
        let (backend, _state) = FakePopBackend::new(ClearStepReport {
            peds_removed: 3,
            vehicles_removed: 2,
            slots_scanned: 96,
            early_return: None,
        });
        let mut m = EmptyWorldModule::with_backend(
            Box::new(backend),
            Arc::clone(&enabled),
            Some(log.clone()),
        );

        let t0 = Instant::now();
        m.on_session_start(&sample_start_info());
        run_tick(&mut m, t0, Some(&log));
        run_tick(&mut m, t0 + Duration::from_secs(15), Some(&log));
        run_tick(&mut m, t0 + Duration::from_secs(30), Some(&log));
        m.on_session_end("Done");

        log.shutdown();
        let text = std::fs::read_to_string(&log_path).expect("read log");
        assert!(text.contains("[empty_world] entered session"), "{text}");
        assert!(
            text.contains("[empty_world] 30s summary: removed 15 entities (peds=9, vehs=6; session total=15)"),
            "{text}"
        );
        assert!(
            text.contains("[empty_world] left session (Done): restored density to 1.0"),
            "{text}"
        );
    }

    #[test]
    fn modules_registry_registers_empty_world_after_copies_and_protect() {
        let names: Vec<&'static str> = crate::sync::modules().iter().map(|m| m.name()).collect();
        let veh_idx = names.iter().position(|&n| n == "vehicles").expect("vehicles");
        let ped_idx = names.iter().position(|&n| n == "players").expect("players");
        let prot_idx = names.iter().position(|&n| n == "protect").expect("protect");
        let ew_idx = names
            .iter()
            .position(|&n| n == "empty_world")
            .expect("empty_world");
        assert!(ew_idx > veh_idx && ew_idx > ped_idx && ew_idx > prot_idx, "{names:?}");
    }

    #[test]
    fn logs_pool_slab_discovery_once_and_early_return_first_time_per_reason() {
        use gottwoapples_game::mem::{PoolLoadError, PoolLoadFailureKind, PoolSlab};

        world::clear();
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp.log");
        let prof_path = dir.path().join("profile.log");
        let log = LogHandle::start(log_path.clone(), prof_path);

        let veh_slab =
            PoolSlab::from_raw(0x1000_0000, 0x2000_0000, 0x1800, 512, 0x3000_0000, 0x8000_0000)
                .expect("veh slab");
        let ped_err = PoolLoadError {
            kind: PoolLoadFailureKind::FlagsHeadUnreadable,
            probe_addr: 0x4000_0000,
            pool_ptr: 0x1100_0000,
            storage: 0x2100_0000,
            elem_size: 0x2000,
            max_count: 256,
            flags_ptr: 0x4000_0000,
            valid_mask: 0x8000_0000,
        };

        let enabled = Arc::new(AtomicBool::new(true));
        let (backend, state) = FakePopBackend::new(ClearStepReport::early(
            ClearEarlyReturn::BothPoolSlabsUnavailable,
        ));
        {
            let mut st = state.lock().unwrap();
            st.veh_slab_diag = Some(PoolSlabDiscovery::Loaded(veh_slab));
            st.ped_slab_diag = Some(PoolSlabDiscovery::Failed(ped_err));
        }

        let mut m = EmptyWorldModule::with_backend(
            Box::new(backend),
            Arc::clone(&enabled),
            Some(log.clone()),
        );

        let t0 = Instant::now();
        // Session 1: repeat same early-return reason 3 times -> logged once; then switch reason -> logged once.
        m.on_session_start(&sample_start_info());
        for i in 0..3 {
            run_tick(&mut m, t0 + Duration::from_millis(i * 16), Some(&log));
        }
        state.lock().unwrap().next_report =
            ClearStepReport::early(ClearEarlyReturn::LocalPedNullOrLow);
        for i in 3..5 {
            run_tick(&mut m, t0 + Duration::from_millis(i * 16), Some(&log));
        }
        m.on_session_end("Done 1");

        // Session 2: slab discovery and early-return logs reset for the new session.
        m.on_session_start(&sample_start_info());
        run_tick(&mut m, t0 + Duration::from_millis(100), Some(&log));
        m.on_session_end("Done 2");

        log.shutdown();
        let text = std::fs::read_to_string(&log_path).expect("read log");
        assert_eq!(
            text.matches("[empty_world] vehicle_pool slab: ok (").count(),
            2,
            "expected once per session:\n{text}"
        );
        assert_eq!(
            text.matches("[empty_world] ped_pool slab: failed (flags_head_unreadable").count(),
            2,
            "expected once per session:\n{text}"
        );
        assert_eq!(
            text.matches("[empty_world] clear step returned early: both_pool_slabs_unavailable")
                .count(),
            1,
            "expected first-time-per-reason in session 1:\n{text}"
        );
        assert_eq!(
            text.matches("[empty_world] clear step returned early: local_ped_null_or_low")
                .count(),
            2,
            "expected once in session 1 + once in session 2:\n{text}"
        );
    }

    #[test]
    fn shared_mode_does_nothing_for_solo_or_owner_and_only_double_sweeps_for_follower() {
        use crate::sync::population::PopulationRole;
        use crate::sync::world::{EntityCopy, EntityWorldHint};

        world::clear();
        let enabled = Arc::new(AtomicBool::new(true));
        let mode = Arc::new(AtomicU8::new(WorldMode::Shared as u8));
        let (backend, state) = FakePopBackend::new(ClearStepReport {
            peds_removed: 1,
            vehicles_removed: 1,
            slots_scanned: 32,
            early_return: None,
        });
        let mut m = EmptyWorldModule::with_backend_and_mode(
            Box::new(backend),
            Arc::clone(&enabled),
            Arc::clone(&mode),
            None,
        );
        m.on_session_start(&sample_start_info());

        // Populate one bound remote ped and one bound remote car copy.
        world::with_world(|w| {
            w.entity_copies.insert(
                10,
                EntityCopy {
                    entity: 0x9000_0001,
                    kind: EntityKind::Ped,
                    owner_id: 2,
                    model: 0xAA,
                },
            );
            w.entity_hints.insert(
                10,
                EntityWorldHint {
                    owner_id: 2,
                    kind: EntityKind::Ped,
                    model: 0xAA,
                    pos: [10.0, 0.0, 0.0],
                    parked: false,
                    dead: false,
                    entity: 0x9000_0001,
                },
            );
            w.entity_copies.insert(
                11,
                EntityCopy {
                    entity: 0x9000_0002,
                    kind: EntityKind::Vehicle,
                    owner_id: 2,
                    model: 0xBB,
                },
            );
            w.entity_hints.insert(
                11,
                EntityWorldHint {
                    owner_id: 2,
                    kind: EntityKind::Vehicle,
                    model: 0xBB,
                    pos: [20.0, 0.0, 0.0],
                    parked: false,
                    dead: false,
                    entity: 0x9000_0002,
                },
            );
        });

        let t0 = Instant::now();
        // Solo -> no-op
        world::with_world(|w| w.population_role = PopulationRole::solo());
        run_tick(&mut m, t0, None);
        // Owner -> no-op
        world::with_world(|w| {
            w.population_role = PopulationRole {
                group_id: 1,
                role: Role::Owner,
                owner_id: 1,
            };
        });
        run_tick(&mut m, t0 + Duration::from_millis(16), None);
        {
            let st = state.lock().unwrap();
            assert!(st.ped_densities.is_empty());
            assert!(st.veh_densities.is_empty());
            assert!(st.clear_calls.is_empty());
            assert!(st.double_sweep_calls.is_empty());
        }

        // Follower -> ONLY double sweep, zero density writes, zero full clear.
        world::with_world(|w| {
            w.population_role = PopulationRole {
                group_id: 1,
                role: Role::Follower,
                owner_id: 2,
            };
        });
        run_tick(&mut m, t0 + Duration::from_millis(32), None);
        {
            let st = state.lock().unwrap();
            assert!(st.ped_densities.is_empty());
            assert!(st.veh_densities.is_empty());
            assert!(st.clear_calls.is_empty());
            assert_eq!(st.double_sweep_calls, vec![(1, 1)]);
        }

        // Solo world mode -> no-op even if role were Follower.
        mode.store(WorldMode::Solo as u8, Ordering::Release);
        run_tick(&mut m, t0 + Duration::from_millis(48), None);
        assert_eq!(state.lock().unwrap().double_sweep_calls.len(), 1);
        world::clear();
    }
}
