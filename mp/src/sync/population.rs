// SPDX-License-Identifier: GPL-3.0-or-later
// Portions ported from sixm (https://github.com/traidy2222/sixm, mods/sixm/src/npcs.rs @ 1be8424), GPL-3.0-or-later, sixm contributors.
//! Shared-world population role handling and coverage-gated lane suppression
//! (`sync_population`, Foundation plan F11).
//!
//! Responsibilities in `[world] mode = shared`:
//! - Receives server-elected [`PopulationRole`] (`Solo | Owner | Follower`) via the thin wire
//!   seam (reliable event tag 17 once the server/protocol branch merges) and publishes it to
//!   [`crate::sync::world::SyncWorld::population_role`].
//! - For `Solo` and `Owner`: keeps vanilla population running (densities `1.0`).
//! - For `Follower`: evaluates per-lane coverage (foot, moving, parked) within [`COVERAGE_RADIUS_M`]
//!   (60 m) using the sixm [`lane_covered`] rule (`ready >= 2 && ready >= expected - expected / 4`),
//!   holding coverage continuously for [`COVERAGE_HOLD`] (2 s) before suppressing each lane via
//!   [`gottwoapples_game::population`] density writes.
//! - On leaving `Follower` or leaving the session: restores any suppressed lane densities back to
//!   `1.0` once (deferring to the next game tick if `on_session_end` runs off the game thread).
//!
//! Default-off: when `[world] mode = empty` or `solo`, this module never touches densities.

use std::collections::HashMap;
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicU8, Ordering};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use gottwoapples_game::entity::GameThread;
use gottwoapples_game::mem::USER_MIN_ADDR;
use gottwoapples_game::population::{
    set_moving_vehicle_density, set_parked_vehicle_density, set_ped_density,
};
use gottwoapples_game::rva::RvaTable;
use gottwoapples_mp_proto::EntityKind;

use crate::config::{WorldMode, live_world_mode};
use crate::game_bridge::read_local_player_pos;
use crate::logger::LogHandle;
use crate::net::InboundMsg;
use crate::sync::world::{self, EntityWorldHint};
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Radius (m) around the local player within which owner entities are counted for coverage.
pub const COVERAGE_RADIUS_M: f32 = 60.0;

/// Continuous duration coverage must hold before suppressing local density for a lane.
pub const COVERAGE_HOLD: Duration = Duration::from_secs(2);

/// Population authority role assigned by the server's population-group election.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Role {
    #[default]
    Solo = 0,
    Owner = 1,
    Follower = 2,
}

impl Role {
    pub const fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Solo,
            1 => Self::Owner,
            2 => Self::Follower,
            _ => return None,
        })
    }
}

/// Thin local mirror of server reliable event tag 17 (`PopulationRole`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PopulationRole {
    pub group_id: u16,
    pub role: Role,
    pub owner_id: u16,
}

impl PopulationRole {
    #[inline]
    pub const fn solo() -> Self {
        Self {
            group_id: 0,
            role: Role::Solo,
            owner_id: 0,
        }
    }

    #[inline]
    pub const fn from_wire(group_id: u16, role_u8: u8, owner_id: u16) -> Option<Self> {
        let Some(role) = Role::from_u8(role_u8) else {
            return None;
        };
        Some(Self {
            group_id,
            role,
            owner_id,
        })
    }
}

/// Independent ambient population density lanes suppressed per coverage gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum PopulationLane {
    Foot = 0,
    Moving = 1,
    Parked = 2,
}

pub const NUM_LANES: usize = 3;

impl PopulationLane {
    pub const ALL: [Self; NUM_LANES] = [Self::Foot, Self::Moving, Self::Parked];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Sixm coverage rule (`npcs.rs` `lane_covered`): a lane is covered when the owner has at least 2
/// expected entities within 60 m and at least `max(2, ceil(3/4 * expected))` are bound locally.
#[inline]
pub const fn lane_covered(expected: usize, ready: usize) -> bool {
    expected >= 2 && ready >= 2 && ready >= expected - expected / 4
}

/// Counts `(expected, ready)` per [`PopulationLane`] for `owner_id`'s live entities within
/// [`COVERAGE_RADIUS_M`] of `local_pos`.
pub fn count_lane_coverage(
    owner_id: u16,
    local_pos: [f32; 3],
    hints: &HashMap<u32, EntityWorldHint>,
) -> ([usize; NUM_LANES], [usize; NUM_LANES]) {
    let mut expected = [0usize; NUM_LANES];
    let mut ready = [0usize; NUM_LANES];
    if owner_id == 0 || !local_pos.iter().all(|v| v.is_finite()) {
        return (expected, ready);
    }
    let radius_sq = COVERAGE_RADIUS_M * COVERAGE_RADIUS_M;

    for hint in hints.values() {
        if hint.owner_id != owner_id || hint.dead {
            continue;
        }
        if !hint.pos.iter().all(|v| v.is_finite()) {
            continue;
        }
        let dx = hint.pos[0] - local_pos[0];
        let dy = hint.pos[1] - local_pos[1];
        let dz = hint.pos[2] - local_pos[2];
        if dx * dx + dy * dy + dz * dz > radius_sq {
            continue;
        }
        let lane = match hint.kind {
            EntityKind::Ped => PopulationLane::Foot,
            EntityKind::Vehicle if hint.parked => PopulationLane::Parked,
            EntityKind::Vehicle => PopulationLane::Moving,
        };
        let i = lane.index();
        expected[i] += 1;
        if hint.entity != 0 {
            ready[i] += 1;
        }
    }

    (expected, ready)
}

/// Per-lane coverage hold timer (2 s continuous coverage per lane before suppressing density).
#[derive(Clone, Debug)]
pub struct CoverageGate {
    hold: Duration,
    owner_id: u16,
    group_id: u16,
    covered_since: [Option<Instant>; NUM_LANES],
}

impl Default for CoverageGate {
    fn default() -> Self {
        Self::new(COVERAGE_HOLD)
    }
}

impl CoverageGate {
    pub const fn new(hold: Duration) -> Self {
        Self {
            hold,
            owner_id: 0,
            group_id: 0,
            covered_since: [None; NUM_LANES],
        }
    }

    pub fn reset(&mut self) {
        self.owner_id = 0;
        self.group_id = 0;
        self.covered_since = [None; NUM_LANES];
    }

    /// Updates coverage timers for all three lanes and returns `[foot, moving, parked]` suppression
    /// flags (`true` = suppress this lane to `0.0`).
    pub fn update(
        &mut self,
        now: Instant,
        role: PopulationRole,
        expected: [usize; NUM_LANES],
        ready: [usize; NUM_LANES],
    ) -> [bool; NUM_LANES] {
        if role.role != Role::Follower || role.owner_id == 0 {
            self.reset();
            return [false; NUM_LANES];
        }
        if self.owner_id != role.owner_id || self.group_id != role.group_id {
            self.owner_id = role.owner_id;
            self.group_id = role.group_id;
            self.covered_since = [None; NUM_LANES];
        }

        let mut suppress = [false; NUM_LANES];
        for lane in PopulationLane::ALL {
            let i = lane.index();
            if lane_covered(expected[i], ready[i]) {
                let since = *self.covered_since[i].get_or_insert(now);
                suppress[i] = now.saturating_duration_since(since) >= self.hold;
            } else {
                self.covered_since[i] = None;
                suppress[i] = false;
            }
        }
        suppress
    }
}

/// Game-thread density & local-position backend driven by [`PopulationModule`].
pub trait PopulationSuppressionBackend: Send {
    fn allows_headless(&self) -> bool {
        false
    }

    fn local_player_pos(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> Option<[f32; 3]>;

    fn set_lane_density(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        lane: PopulationLane,
        mult: f32,
    ) -> bool;
}

/// Production backend writing per-lane densities through [`gottwoapples_game::population`].
#[derive(Default)]
pub struct LivePopulationSuppressionBackend;

impl PopulationSuppressionBackend for LivePopulationSuppressionBackend {
    fn local_player_pos(
        &mut self,
        _gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> Option<[f32; 3]> {
        let (pos, _) = read_local_player_pos(title_base, rvas);
        pos
    }

    fn set_lane_density(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        lane: PopulationLane,
        mult: f32,
    ) -> bool {
        let Some(gt) = gt else {
            return false;
        };
        match lane {
            PopulationLane::Foot => set_ped_density(gt, title_base, rvas, mult),
            PopulationLane::Moving => set_moving_vehicle_density(gt, title_base, rvas, mult),
            PopulationLane::Parked => set_parked_vehicle_density(gt, title_base, rvas, mult),
        }
    }
}

enum ModeSource {
    LiveConfig,
    #[cfg(test)]
    Override(Arc<AtomicU8>),
}

impl ModeSource {
    #[inline]
    fn mode(&self) -> WorldMode {
        match self {
            Self::LiveConfig => live_world_mode(),
            #[cfg(test)]
            Self::Override(v) => WorldMode::from_u8(v.load(Ordering::Acquire)),
        }
    }
}

/// Shared-world population role & coverage-gated suppression [`SyncModule`] (`sync_population`).
pub struct PopulationModule {
    backend: Box<dyn PopulationSuppressionBackend>,
    mode_source: ModeSource,
    logger: Option<LogHandle>,
    session_active: bool,
    role: PopulationRole,
    gate: CoverageGate,
    suppressed_lanes: [bool; NUM_LANES],
    restore_pending: bool,
    game_thread_id: Option<ThreadId>,
    cached_title_base: u64,
    cached_rvas: Option<RvaTable>,
}

impl PopulationModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self::new_inner(
            Box::new(LivePopulationSuppressionBackend),
            ModeSource::LiveConfig,
            logger,
        )
    }

    #[cfg(test)]
    pub fn with_backend(
        backend: Box<dyn PopulationSuppressionBackend>,
        mode: Arc<AtomicU8>,
        logger: Option<LogHandle>,
    ) -> Self {
        Self::new_inner(backend, ModeSource::Override(mode), logger)
    }

    fn new_inner(
        backend: Box<dyn PopulationSuppressionBackend>,
        mode_source: ModeSource,
        logger: Option<LogHandle>,
    ) -> Self {
        Self {
            backend,
            mode_source,
            logger,
            session_active: false,
            role: PopulationRole::solo(),
            gate: CoverageGate::default(),
            suppressed_lanes: [false; NUM_LANES],
            restore_pending: false,
            game_thread_id: None,
            cached_title_base: 0,
            cached_rvas: None,
        }
    }

    /// Current population role.
    #[inline]
    pub const fn role(&self) -> PopulationRole {
        self.role
    }

    /// Per-lane suppression flags `[foot, moving, parked]`.
    #[inline]
    pub const fn suppressed_lanes(&self) -> [bool; NUM_LANES] {
        self.suppressed_lanes
    }

    #[inline]
    pub fn any_lane_suppressed(&self) -> bool {
        self.suppressed_lanes.iter().any(|&s| s)
    }

    #[inline]
    pub const fn is_restore_pending(&self) -> bool {
        self.restore_pending
    }

    /// Thin seam for delivering server `PopulationRole` reliable event (tag 17).
    pub fn on_population_role(&mut self, role: PopulationRole) {
        if self.role == role {
            return;
        }
        self.role = role;
        if role.role != Role::Follower {
            self.gate.reset();
        }
        world::with_world(|w| w.population_role = role);
        if let Some(ref log) = self.logger {
            log.info(format!(
                "[population] role -> {:?} (group={}, owner={})",
                role.role, role.group_id, role.owner_id
            ));
        }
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

    fn restore_suppressed_lanes(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) {
        for lane in PopulationLane::ALL {
            let i = lane.index();
            if self.suppressed_lanes[i] {
                let _ = self
                    .backend
                    .set_lane_density(gt, title_base, rvas, lane, 1.0);
                self.suppressed_lanes[i] = false;
            }
        }
        self.restore_pending = false;
    }
}

impl SyncModule for PopulationModule {
    fn name(&self) -> &'static str {
        "population"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, _info: &SessionStartInfo) {
        self.session_active = true;
        self.role = PopulationRole::solo();
        self.gate.reset();
        world::with_world(|w| w.population_role = PopulationRole::solo());
    }

    fn on_session_end(&mut self, reason: &str) {
        let had_suppressed = self.any_lane_suppressed();
        if !self.session_active && !had_suppressed {
            return;
        }
        self.session_active = false;
        self.role = PopulationRole::solo();
        self.gate.reset();
        world::with_world(|w| w.population_role = PopulationRole::solo());

        if had_suppressed {
            let can_restore_now = self.is_on_game_thread()
                && (self.backend.allows_headless()
                    || self.cached_title_base >= USER_MIN_ADDR as u64);
            if can_restore_now {
                let rvas = self.cached_rvas.clone().unwrap_or_default();
                let base = self.cached_title_base;
                if self.backend.allows_headless() {
                    self.restore_suppressed_lanes(None, base, &rvas);
                } else {
                    // SAFETY: Verified we are on the recorded game thread.
                    let gt = unsafe { GameThread::assert_current_thread() };
                    self.restore_suppressed_lanes(Some(&gt), base, &rvas);
                }
                if let Some(ref log) = self.logger {
                    log.info(format!(
                        "[population] left session ({reason}): restored suppressed lanes to 1.0"
                    ));
                }
            } else {
                self.restore_pending = true;
                if let Some(ref log) = self.logger {
                    log.info(format!(
                        "[population] left session ({reason}): off game thread, deferring density restore"
                    ));
                }
            }
        } else {
            self.restore_pending = false;
        }
    }

    fn on_message(&mut self, msg: &InboundMsg) {
        if !self.session_active || self.mode_source.mode() != WorldMode::Shared {
            return;
        }
        // Thin wire hook: once reliable event tag 17 (`PopulationRole`) lands in
        // `gottwoapples-mp-proto::EventPayload`, decode it here and call `self.on_population_role(...)`.
        // Also support decoding raw `EventPayload::Unknown { tag: 17, data }` if present.
        if let InboundMsg::ReliableEvent(ev) = msg
            && let gottwoapples_mp_proto::EventPayload::Unknown { tag, ref data } = ev.payload
            && tag == crate::sync::entities::EVENT_TAG_POPULATION_ROLE
            && data.len() >= 5
        {
            let group_id = u16::from_le_bytes([data[0], data[1]]);
            let role_u8 = data[2];
            let owner_id = u16::from_le_bytes([data[3], data[4]]);
            if let Some(role) = PopulationRole::from_wire(group_id, role_u8, owner_id) {
                self.on_population_role(role);
            }
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if !self.can_run_game_ops(ctx) {
            return;
        }
        self.game_thread_id = Some(std::thread::current().id());
        if self.cached_rvas.is_none() || self.cached_title_base != ctx.title_base {
            self.cached_title_base = ctx.title_base;
            self.cached_rvas = Some(ctx.rvas.clone());
        }

        let mode = self.mode_source.mode();

        // Handle deferred restore from an off-thread `on_session_end`.
        if self.restore_pending {
            if !self.session_active || mode != WorldMode::Shared {
                self.restore_suppressed_lanes(ctx.game, ctx.title_base, ctx.rvas);
                if !self.session_active {
                    return;
                }
            } else {
                self.restore_pending = false;
            }
        }

        if !self.session_active {
            return;
        }

        // Default-off: do nothing in `empty` or `solo` mode (restore if switched away from `shared`).
        if mode != WorldMode::Shared {
            if self.any_lane_suppressed() {
                self.restore_suppressed_lanes(ctx.game, ctx.title_base, ctx.rvas);
            }
            self.gate.reset();
            return;
        }

        // Keep SyncWorld role published.
        world::with_world(|w| w.population_role = self.role);

        if self.role.role != Role::Follower {
            if self.any_lane_suppressed() {
                self.restore_suppressed_lanes(ctx.game, ctx.title_base, ctx.rvas);
            }
            self.gate.reset();
            return;
        }

        let Some(local_pos) = self
            .backend
            .local_player_pos(ctx.game, ctx.title_base, ctx.rvas)
        else {
            return;
        };

        let (expected, ready) = world::with_world(|w| {
            count_lane_coverage(self.role.owner_id, local_pos, &w.entity_hints)
        });
        let want_suppress = self.gate.update(ctx.now, self.role, expected, ready);

        for lane in PopulationLane::ALL {
            let i = lane.index();
            if want_suppress[i] {
                let _ = self
                    .backend
                    .set_lane_density(ctx.game, ctx.title_base, ctx.rvas, lane, 0.0);
                self.suppressed_lanes[i] = true;
            } else if self.suppressed_lanes[i] {
                let _ = self
                    .backend
                    .set_lane_density(ctx.game, ctx.title_base, ctx.rvas, lane, 1.0);
                self.suppressed_lanes[i] = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetQueues;
    use crate::session::SessionSnapshot;
    use gottwoapples_game::budget::FrameBudget;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeSuppressState {
        local_pos: Option<[f32; 3]>,
        writes: Vec<(PopulationLane, f32)>,
    }

    struct FakeSuppressBackend {
        state: Arc<Mutex<FakeSuppressState>>,
    }

    impl FakeSuppressBackend {
        fn new(pos: [f32; 3]) -> (Self, Arc<Mutex<FakeSuppressState>>) {
            let state = Arc::new(Mutex::new(FakeSuppressState {
                local_pos: Some(pos),
                writes: Vec::new(),
            }));
            (
                Self {
                    state: Arc::clone(&state),
                },
                state,
            )
        }
    }

    impl PopulationSuppressionBackend for FakeSuppressBackend {
        fn allows_headless(&self) -> bool {
            true
        }

        fn local_player_pos(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
        ) -> Option<[f32; 3]> {
            self.state.lock().unwrap().local_pos
        }

        fn set_lane_density(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
            lane: PopulationLane,
            mult: f32,
        ) -> bool {
            self.state.lock().unwrap().writes.push((lane, mult));
            true
        }
    }

    fn start_info() -> SessionStartInfo {
        SessionStartInfo {
            local_player_id: 1,
            local_player_name: "Wren".into(),
            server_name: "Test".into(),
            host_name: "Host".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: gottwoapples_mp_proto::caps::ALL_V3,
            is_hosting: false,
        }
    }

    fn tick_mod(module: &mut PopulationModule, now: Instant) {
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
            logger: None,
        };
        module.on_tick(&mut ctx);
    }

    #[test]
    fn lane_covered_matches_sixm_threshold() {
        assert!(!lane_covered(0, 0));
        assert!(!lane_covered(1, 1));
        assert!(!lane_covered(2, 1));
        assert!(lane_covered(2, 2));
        assert!(lane_covered(4, 3)); // 4 - 4/4 = 3
        assert!(!lane_covered(4, 2));
        assert!(lane_covered(8, 6)); // 8 - 8/4 = 6
        assert!(!lane_covered(8, 5));
    }

    #[test]
    fn coverage_gate_requires_2s_hold_per_lane_and_restores_on_leave() {
        world::clear();
        let mode = Arc::new(AtomicU8::new(WorldMode::Shared as u8));
        let (backend, state) = FakeSuppressBackend::new([0.0, 0.0, 0.0]);
        let mut module = PopulationModule::with_backend(Box::new(backend), Arc::clone(&mode), None);
        module.on_session_start(&start_info());

        // Assign Follower of owner 2.
        module.on_population_role(PopulationRole {
            group_id: 1,
            role: Role::Follower,
            owner_id: 2,
        });

        // Populate 2 bound foot peds within 60 m (covered), 1 moving car (not covered: <2),
        // and 2 parked cars where only 1 is bound (not covered).
        world::with_world(|w| {
            w.entity_hints.insert(
                1,
                EntityWorldHint {
                    owner_id: 2,
                    kind: EntityKind::Ped,
                    model: 0xA,
                    pos: [10.0, 0.0, 0.0],
                    parked: false,
                    dead: false,
                    entity: 0x1001,
                },
            );
            w.entity_hints.insert(
                2,
                EntityWorldHint {
                    owner_id: 2,
                    kind: EntityKind::Ped,
                    model: 0xA,
                    pos: [20.0, 0.0, 0.0],
                    parked: false,
                    dead: false,
                    entity: 0x1002,
                },
            );
            w.entity_hints.insert(
                3,
                EntityWorldHint {
                    owner_id: 2,
                    kind: EntityKind::Vehicle,
                    model: 0xB,
                    pos: [15.0, 0.0, 0.0],
                    parked: false,
                    dead: false,
                    entity: 0x2001,
                },
            );
            w.entity_hints.insert(
                4,
                EntityWorldHint {
                    owner_id: 2,
                    kind: EntityKind::Vehicle,
                    model: 0xC,
                    pos: [25.0, 0.0, 0.0],
                    parked: true,
                    dead: false,
                    entity: 0x3001,
                },
            );
            w.entity_hints.insert(
                5,
                EntityWorldHint {
                    owner_id: 2,
                    kind: EntityKind::Vehicle,
                    model: 0xC,
                    pos: [30.0, 0.0, 0.0],
                    parked: true,
                    dead: false,
                    entity: 0, // not bound yet
                },
            );
        });

        let t0 = Instant::now();
        // t = 0 s and t = 1.9 s: hold not met yet -> ZERO density writes!
        tick_mod(&mut module, t0);
        tick_mod(&mut module, t0 + Duration::from_millis(1900));
        assert_eq!(module.suppressed_lanes(), [false, false, false]);
        assert!(state.lock().unwrap().writes.is_empty());

        // t = 2.0 s: Foot lane crosses 2 s hold -> ONLY Foot suppressed!
        tick_mod(&mut module, t0 + Duration::from_secs(2));
        assert_eq!(module.suppressed_lanes(), [true, false, false]);
        assert_eq!(state.lock().unwrap().writes, vec![(PopulationLane::Foot, 0.0)]);

        // Bind second parked car at t = 2.0 s -> Parked starts its own 2 s hold.
        world::with_world(|w| {
            w.entity_hints.get_mut(&5).unwrap().entity = 0x3002;
        });
        tick_mod(&mut module, t0 + Duration::from_secs(2));
        assert_eq!(module.suppressed_lanes(), [true, false, false]);

        // At t = 4.0 s: both Foot and Parked are suppressed; Moving still untouched.
        tick_mod(&mut module, t0 + Duration::from_secs(4));
        assert_eq!(module.suppressed_lanes(), [true, false, true]);

        // Leave session on game thread: both suppressed lanes restore to 1.0 once.
        state.lock().unwrap().writes.clear();
        module.on_session_end("Done");
        assert_eq!(module.suppressed_lanes(), [false, false, false]);
        assert_eq!(
            state.lock().unwrap().writes,
            vec![(PopulationLane::Foot, 1.0), (PopulationLane::Parked, 1.0)]
        );
        world::clear();
    }

    #[test]
    fn empty_and_solo_modes_never_write_densities() {
        world::clear();
        for m in [WorldMode::Empty, WorldMode::Solo] {
            let mode = Arc::new(AtomicU8::new(m as u8));
            let (backend, state) = FakeSuppressBackend::new([0.0, 0.0, 0.0]);
            let mut module =
                PopulationModule::with_backend(Box::new(backend), Arc::clone(&mode), None);
            module.on_session_start(&start_info());
            module.on_population_role(PopulationRole {
                group_id: 1,
                role: Role::Follower,
                owner_id: 2,
            });
            let t0 = Instant::now();
            tick_mod(&mut module, t0);
            tick_mod(&mut module, t0 + Duration::from_secs(5));
            assert!(state.lock().unwrap().writes.is_empty(), "mode {m:?} must not suppress");
        }
        world::clear();
    }
}
