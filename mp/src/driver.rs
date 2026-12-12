// SPDX-License-Identifier: GPL-3.0-or-later
//! Single-owner game-thread (or headless) session driver and lock-minimal UI bridge.
//!
//! Design invariant (S5 §4):
//! - `SessionDriver` is owned exclusively by the ticking thread (`MainTick` in-game, or the test
//!   loop in headless tests).
//! - **Zero shared locks** are held while draining queues or calling `SyncModule::on_tick`.
//! - Reusable scratch buffers (`ev_scratch`, `state_scratch`) avoid per-frame allocations.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gottwoapples_game::budget::FrameBudget;
use gottwoapples_game::entity::{GameThread, read_position_veh, teleport_entity};
use gottwoapples_game::mem::{USER_MIN_ADDR, veh_read};
use gottwoapples_game::ped::PedContext;
use gottwoapples_game::rva::RvaTable;

use crate::logger::LogHandle;
use crate::net::{InboundMsg, NetEvent, NetQueues, OutboundSender};
use crate::profiler::MpProfiler;
use crate::session::{Session, SessionSnapshot};
use crate::sync::{SessionStartInfo, SyncRegistry, TickCtx};

const MAX_EVENTS_PER_TICK: usize = 128;
const MAX_STATES_PER_TICK: usize = 128;
/// Duration a disconnect reason (e.g. kicked by host) remains visible on the corner HUD.
pub const DISCONNECT_NOTICE_DURATION: Duration = Duration::from_secs(6);

/// Connection descriptor published from the UI thread when starting Host or Join.
#[derive(Clone)]
pub struct ActiveConnection {
    pub generation: u64,
    pub queues: Arc<NetQueues>,
    pub target_display: String,
    pub player_name: String,
    pub is_hosting: bool,
}

/// Session + presence HUD notice snapshot read by the UI thread (~125 Hz, tiny lock).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiSessionSnapshot {
    pub session: SessionSnapshot,
    pub hud_notice: Option<String>,
}

/// Where a queued teleport goes.
#[derive(Clone, Debug, PartialEq)]
pub enum TeleportTarget {
    /// Beside a player in the session (`/tp <name>`, or a server order from `/tp A B`).
    Player { player_id: u16, player_name: String },
    /// A world position sent by the server (`/tp @a` to someone's waypoint).
    Position { pos: [f32; 3] },
    /// The local player's own map waypoint (`/tp`).
    Waypoint,
}

/// Work queued from the UI thread (chat commands) or from server orders, run on `MainTick`.
#[derive(Clone, Debug, PartialEq)]
pub enum GameCommand {
    Teleport(TeleportTarget),
    /// Host only (sent by the server): set the clock; world sync then broadcasts it.
    SetTime {
        hour: u8,
        minute: u8,
    },
    /// Host only (sent by the server): set the weather ID, or `-1` for the natural cycle.
    SetWeather {
        weather: i32,
    },
    /// `/time`: print the current game time.
    ShowTime,
    /// `/weather`: print the current weather.
    ShowWeather,
    /// `/weather <name>` (host/OP): find the name in our weather table and ask the server to set
    /// that weather ID.
    SetWeatherNamed {
        name: String,
    },
    /// `/tp @a` with no player: read our waypoint and ask the server to move everyone there.
    TeleportAllToWaypoint,
    /// `/changemodel <word>`: a model, a category (random pick) or `restore`.
    ChangeModel {
        word: String,
    },
    /// `/vehicle <word>`: a vehicle or a category (random pick).
    SpawnVehicle {
        word: String,
    },
}

/// Most other models tried when a random `/changemodel <category>` pick isn't in this build.
const MAX_RANDOM_MODEL_TRIES: u8 = 6;
/// How long a borrowed ped stays dead before the player gets their own character back.
const DEAD_RESTORE_DELAY: Duration = Duration::from_millis(2500);

/// A model change in progress, for its chat message (and retries of random picks).
#[derive(Clone, Debug)]
struct ModelChangeJob {
    /// `None` for `restore`.
    model: Option<&'static str>,
    shown: String,
    random: Option<(gottwoapples_game::model_names::PedCategory, u8)>,
}

/// A seed for random picks.
fn random_seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

/// `"cs_mandy (Story)"`, or just the name for an unlisted model.
fn describe_ped(model: &str) -> String {
    match gottwoapples_game::model_names::ped_category(model) {
        Some(c) => format!("{model} ({})", c.label()),
        None => model.to_owned(),
    }
}

fn random_ped(cat: gottwoapples_game::model_names::PedCategory, seed: u64) -> Option<&'static str> {
    let all: Vec<&'static str> = gottwoapples_game::model_names::peds_in(cat).collect();
    all.get(gottwoapples_game::model_names::pick_index(seed, all.len()))
        .copied()
}

/// Turns a `/vehicle` word into a spawn request, or the chat text explaining why not.
fn vehicle_request(word: &str, seed: u64) -> Result<crate::sync::vehicles::local_spawn::LocalSpawnRequest, String> {
    use gottwoapples_game::model_names::{VehicleModel, VehiclePick, pick_index, resolve_vehicle, vehicles_in};
    use crate::sync::vehicles::local_spawn::LocalSpawnRequest;
    let from = |v: &VehicleModel| LocalSpawnRequest {
        model: v.key,
        label: v.label.to_owned(),
        preset: v
            .presets
            .get(pick_index(seed.rotate_left(17), v.presets.len()))
            .copied()
            .unwrap_or(0),
    };
    match resolve_vehicle(word) {
        VehiclePick::Model(v) => Ok(from(&v)),
        VehiclePick::Category(c) => {
            let all: Vec<&VehicleModel> = vehicles_in(c).collect();
            all.get(pick_index(seed, all.len()))
                .map(|v| from(v))
                .ok_or_else(|| format!("No {} vehicles listed.", c.label()))
        }
        VehiclePick::Unlisted { name, key } => Ok(LocalSpawnRequest {
            model: key,
            label: name,
            preset: 0,
        }),
        VehiclePick::Ambiguous(names) => Err(format!(
            "Several vehicles match '{word}': {} \u{2014} press Tab to pick one.",
            names.join(", ")
        )),
        VehiclePick::Unknown => Err(format!(
            "No vehicle called '{word}'. Type /help vehicle for categories."
        )),
    }
}

/// `"Rain (36)"`, or `"weather 15"` when the type isn't a known name.
fn describe_weather_short(id: i32, hash: Option<u32>) -> String {
    match hash.and_then(gottwoapples_game::weather_names::label_for_hash) {
        Some(label) => format!("{label} ({id})"),
        None => format!("weather {id}"),
    }
}

/// The `/weather` readout: name, ID and the keyword to type for it.
fn describe_weather(id: i32, hash: Option<u32>) -> String {
    let what = describe_weather_short(id, hash);
    match hash.and_then(gottwoapples_game::weather_names::keyword_for_hash) {
        Some(k) => format!("Current weather: {what} \u{2014} /weather {k}."),
        None => format!("Current weather: {what}."),
    }
}

/// Most queued game commands kept at once (extra ones are dropped).
const MAX_PENDING_GAME_COMMANDS: usize = 16;

fn push_command(queue: &mut Vec<GameCommand>, cmd: GameCommand) {
    if queue.len() < MAX_PENDING_GAME_COMMANDS {
        queue.push(cmd);
    }
}

/// Ticks (~30 Hz) to watch the player after a waypoint teleport while ground collision loads.
const LANDING_SETTLE_TICKS: u8 = 18;
/// Falling this far below the landing height during the settle counts as falling through.
const LANDING_SINK_RESCUE_M: f32 = 3.5;

/// Watches the player briefly after a waypoint teleport (like Tide's Trainer
/// `step_waypoint_settle`) and puts them back on top, once, if they start falling through
/// terrain that hasn't loaded yet.
#[derive(Clone, Copy, Debug)]
struct LandingSettle {
    target: [f32; 3],
    ticks_left: u8,
}

/// Validates a server/waypoint position and spreads players around it (by player id) so several
/// players teleported to the same spot don't land inside each other. The height is left as
/// given; the caller picks a safe landing height for the spread spot.
pub fn compute_position_destination(
    pos: [f32; 3],
    in_driven_vehicle: bool,
    spread_index: u16,
) -> Option<[f32; 3]> {
    if !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0)
        || (pos[0].abs() < 1e-3 && pos[1].abs() < 1e-3)
    {
        return None;
    }
    let radius = if in_driven_vehicle { 4.0 } else { 1.5 };
    let angle = f32::from(spread_index % 12) * (std::f32::consts::TAU / 12.0);
    Some([
        pos[0] + radius * angle.cos(),
        pos[1] + radius * angle.sin(),
        pos[2],
    ])
}

/// Validates `target_pos` and computes a safe arrival offset beside `target_pos` so teleported
/// peds or driven vehicles do not clip directly inside the target player's capsule/vehicle.
pub fn compute_teleport_destination(
    target_pos: [f32; 3],
    in_driven_vehicle: bool,
) -> Option<[f32; 3]> {
    if !target_pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0)
        || (target_pos[0] == 0.0 && target_pos[1] == 0.0 && target_pos[2] == 0.0)
    {
        return None;
    }
    if in_driven_vehicle {
        Some([
            target_pos[0] + 3.5,
            target_pos[1] + 1.5,
            target_pos[2] + 0.35,
        ])
    } else {
        Some([
            target_pos[0] + 1.8,
            target_pos[1] + 0.6,
            target_pos[2] + 0.15,
        ])
    }
}

/// Lock-minimal bridge between the UI/input thread and the game-thread `SessionDriver`.
pub struct SharedSessionBridge {
    active_gen: AtomicU64,
    active_conn: Mutex<Option<ActiveConnection>>,
    ui_snap: Mutex<UiSessionSnapshot>,
    main_tick_active: AtomicBool,
    has_commands: AtomicBool,
    pending_commands: Mutex<Vec<GameCommand>>,
}

impl SharedSessionBridge {
    pub fn new() -> Self {
        Self {
            active_gen: AtomicU64::new(0),
            active_conn: Mutex::new(None),
            ui_snap: Mutex::new(UiSessionSnapshot::default()),
            main_tick_active: AtomicBool::new(false),
            has_commands: AtomicBool::new(false),
            pending_commands: Mutex::new(Vec::new()),
        }
    }

    /// Marks whether HookHub `MainTick` has taken ownership of driving the session.
    pub fn set_main_tick_active(&self, active: bool) {
        self.main_tick_active.store(active, Ordering::Release);
    }

    #[inline]
    pub fn is_main_tick_active(&self) -> bool {
        self.main_tick_active.load(Ordering::Acquire)
    }

    /// Publishes a newly started `NetClient`'s queues for the driver to attach on its next tick.
    pub fn publish_connection(
        &self,
        queues: Arc<NetQueues>,
        target_display: String,
        player_name: String,
        is_hosting: bool,
    ) -> u64 {
        let mut guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
        let next_gen = self.active_gen.load(Ordering::Relaxed).wrapping_add(1).max(1);
        *guard = Some(ActiveConnection {
            generation: next_gen,
            queues,
            target_display: target_display.clone(),
            player_name: player_name.clone(),
            is_hosting,
        });
        self.active_gen.store(next_gen, Ordering::Release);
        drop(guard);

        // Immediately reflect Connecting state for responsive menu feedback.
        let mut ui = self.ui_snap.lock().unwrap_or_else(|e| e.into_inner());
        ui.session = SessionSnapshot {
            state: crate::session::SessionState::Connecting {
                target: target_display.clone(),
            },
            local_player_name: player_name,
            is_hosting,
            target_display,
            ..SessionSnapshot::default()
        };
        ui.hud_notice = None;
        next_gen
    }

    /// Clears the active connection (user Leave / Stop Hosting).
    pub fn clear_connection(&self) -> u64 {
        let mut guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
        let next_gen = self.active_gen.load(Ordering::Relaxed).wrapping_add(1).max(1);
        *guard = None;
        self.active_gen.store(next_gen, Ordering::Release);
        drop(guard);

        let mut ui = self.ui_snap.lock().unwrap_or_else(|e| e.into_inner());
        *ui = UiSessionSnapshot::default();
        drop(ui);

        self.has_commands.store(false, Ordering::Release);
        self.pending_commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        next_gen
    }

    /// Queues a chat-command action from the UI thread to run safely on `MainTick`.
    pub fn request_game_command(&self, cmd: GameCommand) {
        let mut guard = self
            .pending_commands
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.len() < MAX_PENDING_GAME_COMMANDS {
            guard.push(cmd);
        }
        self.has_commands.store(true, Ordering::Release);
    }

    /// Queues a `/tp <username>` request from the UI thread to run safely on `MainTick`.
    pub fn request_teleport(&self, player_id: u16, player_name: String) {
        self.request_game_command(GameCommand::Teleport(TeleportTarget::Player {
            player_id,
            player_name,
        }));
    }

    /// Lock-free fast-path drain of queued chat-command actions from `MainTick`.
    pub fn take_game_commands(&self) -> Vec<GameCommand> {
        if !self.has_commands.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut guard = self
            .pending_commands
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.has_commands.store(false, Ordering::Release);
        std::mem::take(&mut *guard)
    }

    /// Queues a reliable event on the active connection from any thread (chat from the UI
    /// thread). Returns `false` when not connected or the queue is full.
    pub fn send_reliable_event(&self, payload: gottwoapples_mp_proto::EventPayload) -> bool {
        let queues = {
            let guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(c) => c.queues.clone(),
                None => return false,
            }
        };
        let ok = queues
            .outbound_events
            .try_push(crate::net::OutboundEvent::Reliable(payload))
            .is_ok();
        if ok {
            queues.wake_net();
        }
        ok
    }

    /// Reads the latest published session & HUD notice snapshot for the UI thread.
    pub fn read_ui_snapshot(&self) -> UiSessionSnapshot {
        self.ui_snap
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Fast lock-free generation check used on every game frame.
    #[inline]
    pub fn current_generation(&self) -> u64 {
        self.active_gen.load(Ordering::Acquire)
    }

    fn take_connection_snapshot(&self) -> (u64, Option<ActiveConnection>) {
        let guard = self.active_conn.lock().unwrap_or_else(|e| e.into_inner());
        let generation = self.active_gen.load(Ordering::Acquire);
        (generation, guard.clone())
    }

    fn write_ui_snapshot(&self, snap: UiSessionSnapshot) {
        if let Ok(mut guard) = self.ui_snap.try_lock() {
            *guard = snap;
        }
    }
}

impl Default for SharedSessionBridge {
    fn default() -> Self {
        Self::new()
    }
}

/// Exclusive owner of [`Session`] and [`SyncRegistry`] driven from `MainTick` (or headless tests).
pub struct SessionDriver {
    session: Session,
    registry: SyncRegistry,
    attached_gen: u64,
    queues: Option<Arc<NetQueues>>,
    outbound: Option<OutboundSender>,
    ev_scratch: Vec<NetEvent>,
    state_scratch: Vec<InboundMsg>,
    last_tick_at: Option<Instant>,
    last_published: UiSessionSnapshot,
    disconnect_notice: Option<(String, Instant)>,
    pending_commands: Vec<GameCommand>,
    landing_settle: Option<LandingSettle>,
    /// `/changemodel`: the swap state machine, the job it runs, and when a borrowed ped died.
    player_swap: gottwoapples_game::ped::player_swap::PlayerSwap,
    model_job: Option<ModelChangeJob>,
    borrowed_dead_since: Option<Instant>,
    swap_clock: Instant,
    logger: Option<LogHandle>,
}

impl SessionDriver {
    pub fn new(registry: SyncRegistry, logger: Option<LogHandle>) -> Self {
        Self {
            session: Session::new(),
            registry,
            attached_gen: 0,
            queues: None,
            outbound: None,
            ev_scratch: Vec::with_capacity(MAX_EVENTS_PER_TICK),
            state_scratch: Vec::with_capacity(MAX_STATES_PER_TICK),
            last_tick_at: None,
            last_published: UiSessionSnapshot::default(),
            disconnect_notice: None,
            pending_commands: Vec::new(),
            landing_settle: None,
            player_swap: gottwoapples_game::ped::player_swap::PlayerSwap::new(),
            model_job: None,
            borrowed_dead_since: None,
            swap_clock: Instant::now(),
            logger,
        }
    }

    /// Queues a `/tp` request directly on this driver (used in headless unit tests).
    pub fn request_teleport(&mut self, player_id: u16, player_name: impl Into<String>) {
        self.queue_command(GameCommand::Teleport(TeleportTarget::Player {
            player_id,
            player_name: player_name.into(),
        }));
    }

    fn queue_command(&mut self, cmd: GameCommand) {
        push_command(&mut self.pending_commands, cmd);
    }

    /// Registers all sync modules' `sync_<name>` profiler rings ahead of time.
    pub fn register_profiler_sections(&self, profiler: &MpProfiler) {
        self.registry.register_profiler_sections(profiler);
    }

    #[inline]
    pub fn session(&self) -> &Session {
        &self.session
    }

    #[inline]
    pub fn registry(&self) -> &SyncRegistry {
        &self.registry
    }

    #[inline]
    pub fn outbound(&self) -> Option<&OutboundSender> {
        self.outbound.as_ref()
    }

    /// Directly attaches `queues` without a [`SharedSessionBridge`] (ideal for headless tests).
    pub fn attach_direct(
        &mut self,
        queues: Arc<NetQueues>,
        target_display: impl Into<String>,
        player_name: impl Into<String>,
        is_hosting: bool,
    ) {
        if self.registry.is_session_active() {
            self.registry.on_session_end("Switching session");
        }
        let target = target_display.into();
        let name = player_name.into();
        self.session.start_connecting(target, name, is_hosting);
        self.disconnect_notice = None;
        self.outbound = Some(queues.outbound_sender());
        self.queues = Some(queues);
    }

    /// Detaches the active connection cleanly (invokes `SyncModule::on_session_end`).
    pub fn detach_direct(&mut self, reason: &str) {
        if self.registry.is_session_active() {
            self.registry.on_session_end(reason);
        }
        self.session.leave();
        self.disconnect_notice = None;
        self.pending_commands.clear();
        self.queues = None;
        self.outbound = None;
    }

    /// Checks [`SharedSessionBridge`] with a single atomic load; only locks when the user starts
    /// or stops a session (or issues a `/tp` command).
    pub fn sync_from_bridge(
        &mut self,
        bridge: &SharedSessionBridge,
        profiler: Option<&MpProfiler>,
    ) {
        for cmd in bridge.take_game_commands() {
            self.queue_command(cmd);
        }
        let generation = bridge.current_generation();
        if generation == self.attached_gen {
            return;
        }
        let (latest_gen, conn) = bridge.take_connection_snapshot();
        self.attached_gen = latest_gen;

        if self.registry.is_session_active() {
            self.registry.on_session_end("Left session");
        }

        self.disconnect_notice = None;
        self.pending_commands.clear();
        match conn {
            Some(c) => {
                if let Some(prof) = profiler {
                    prof.set_net_queues(Some(Arc::clone(&c.queues)));
                    prof.set_scene_meta(if c.is_hosting { "host" } else { "client" }, 0);
                }
                self.session
                    .start_connecting(c.target_display, c.player_name, c.is_hosting);
                self.outbound = Some(c.queues.outbound_sender());
                self.queues = Some(c.queues);
            }
            None => {
                if let Some(prof) = profiler {
                    prof.set_net_queues(None);
                    prof.set_scene_meta("idle", 0);
                }
                self.session.leave();
                self.queues = None;
                self.outbound = None;
            }
        }
    }

    /// Executes one game-thread (or headless) tick:
    /// 1. Drains bounded inbound queues from `mp-net` into reusable scratch Vecs (zero allocations).
    /// 2. Advances [`Session`] state & roster and dispatches lifecycle/roster/gameplay messages to
    ///    all registered [`SyncModule`]s.
    /// 3. Drives `SyncModule::on_tick(&mut TickCtx)` within `budget`, recording each `sync_<name>`
    ///    profiler section, with **zero shared locks held**.
    pub fn tick(
        &mut self,
        game: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        budget: &mut FrameBudget,
        profiler: Option<&MpProfiler>,
        now: Instant,
    ) {
        let dt_secs = self
            .last_tick_at
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32().clamp(0.0, 0.25))
            .unwrap_or(0.0);
        self.last_tick_at = Some(now);

        let Some(queues) = self.queues.as_ref() else {
            return;
        };

        // 1. Drain inbound events & states into reusable scratch buffers (time `net_xfer`).
        let prof_on = profiler.is_some_and(MpProfiler::is_enabled);
        let t_xfer = prof_on.then(Instant::now);

        self.ev_scratch.clear();
        self.state_scratch.clear();
        let ev_count = queues
            .inbound_events
            .drain_into(&mut self.ev_scratch, MAX_EVENTS_PER_TICK);
        let st_count = queues
            .inbound_states
            .drain_into(&mut self.state_scratch, MAX_STATES_PER_TICK);

        if let (Some(prof), Some(t0)) = (profiler, t_xfer)
            && (ev_count > 0 || st_count > 0)
        {
            let us = t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
            prof.record_net_xfer_us(us);
        }

        // 2. Apply drained session events & dispatch to SyncRegistry.
        let mut disconnected_now = false;
        for ev in self.ev_scratch.drain(..) {
            match ev {
                NetEvent::Connected(welcome) => {
                    if self.session.on_connected(&welcome) {
                        self.disconnect_notice = None;
                        crate::chat::clear();
                        let start_info = SessionStartInfo::from_welcome(
                            &welcome,
                            self.session.local_player_name.clone(),
                            self.session.is_hosting,
                        );
                        self.registry.on_session_start(&start_info);
                        if let Some(prof) = profiler {
                            let role = if self.session.is_hosting {
                                "host"
                            } else {
                                "client"
                            };
                            prof.set_scene_meta(role, self.session.player_count().saturating_sub(1));
                        }
                    }
                }
                NetEvent::Disconnected(reason) => {
                    if self.session.on_disconnected(reason.clone()) {
                        self.registry.on_session_end(&reason);
                        if !reason.is_empty() {
                            self.disconnect_notice =
                                Some((reason, now + DISCONNECT_NOTICE_DURATION));
                        }
                        if let Some(prof) = profiler {
                            prof.set_scene_meta("idle", 0);
                        }
                        disconnected_now = true;
                    }
                }
                NetEvent::RttUpdated {
                    rtt_ms,
                    clock_offset_ms,
                } => {
                    self.session.on_rtt_sample(rtt_ms, clock_offset_ms);
                }
                NetEvent::PlayerJoined { player_id, name } => {
                    if let Some(change) = self.session.on_player_joined(player_id, name) {
                        self.registry.on_roster_change(&change, &self.session.roster);
                        if let Some(prof) = profiler {
                            let role = if self.session.is_hosting {
                                "host"
                            } else {
                                "client"
                            };
                            prof.set_scene_meta(role, self.session.player_count().saturating_sub(1));
                        }
                    }
                }
                NetEvent::PlayerLeft {
                    player_id,
                    name,
                    reason,
                } => {
                    if let Some(change) = self.session.on_player_left(player_id, name, reason) {
                        self.registry.on_roster_change(&change, &self.session.roster);
                        if let Some(prof) = profiler {
                            let role = if self.session.is_hosting {
                                "host"
                            } else {
                                "client"
                            };
                            prof.set_scene_meta(role, self.session.player_count().saturating_sub(1));
                        }
                    }
                }
                NetEvent::RosterUpdated(entries) => {
                    if let Some(change) = self.session.on_roster(entries) {
                        self.registry.on_roster_change(&change, &self.session.roster);
                        if let Some(prof) = profiler {
                            let role = if self.session.is_hosting {
                                "host"
                            } else {
                                "client"
                            };
                            prof.set_scene_meta(role, self.session.player_count().saturating_sub(1));
                        }
                    }
                }
                NetEvent::OpList { host_id, op_ids } => {
                    self.session.op_ids = op_ids;
                    self.session.server_host_id = (host_id != 0).then_some(host_id);
                    self.registry
                        .on_host_changed(self.session.server_host_id, &self.session.roster);
                }
                NetEvent::Notice(text) => {
                    crate::chat::push_system_line(&text, now);
                }
                NetEvent::TeleportToPlayer(target_id) => {
                    let player_name = self
                        .session
                        .roster
                        .iter()
                        .find(|p| p.id == target_id)
                        .map_or_else(|| format!("Player {target_id}"), |p| p.name.clone());
                    push_command(
                        &mut self.pending_commands,
                        GameCommand::Teleport(TeleportTarget::Player {
                            player_id: target_id,
                            player_name,
                        }),
                    );
                }
                NetEvent::TeleportToPos(pos) => {
                    push_command(
                        &mut self.pending_commands,
                        GameCommand::Teleport(TeleportTarget::Position { pos }),
                    );
                }
                NetEvent::SetTime { hour, minute } => {
                    push_command(
                        &mut self.pending_commands,
                        GameCommand::SetTime { hour, minute },
                    );
                }
                NetEvent::SetWeather(weather) => {
                    push_command(
                        &mut self.pending_commands,
                        GameCommand::SetWeather { weather },
                    );
                }
                NetEvent::Message(msg) => {
                    if let InboundMsg::ReliableEvent(ev) = &msg
                        && let gottwoapples_mp_proto::EventPayload::Chat { text } = &ev.payload
                        && ev.sender_id != 0
                        && ev.sender_id != self.session.local_player_id
                    {
                        let name = self
                            .session
                            .roster
                            .iter()
                            .find(|p| p.id == ev.sender_id)
                            .map_or_else(|| format!("Player {}", ev.sender_id), |p| p.name.clone());
                        crate::chat::push_line(&name, text, now);
                    }
                    self.registry.on_message(&msg);
                }
            }
        }

        if disconnected_now {
            self.state_scratch.clear();
            return;
        }

        // 3. Dispatch unreliable decoded state messages to SyncRegistry.
        if self.session.is_connected() {
            for msg in self.state_scratch.drain(..) {
                self.registry.on_message(&msg);
            }

            // 4. Drive SyncModule::on_tick within FrameBudget (no shared locks held!).
            if let Some(ref outbound) = self.outbound {
                let snap = self.session.snapshot();
                let mut ctx = TickCtx {
                    game,
                    title_base,
                    rvas,
                    budget,
                    outbound,
                    session: &snap,
                    now,
                    dt_secs,
                    logger: self.logger.as_ref(),
                };
                self.registry.on_tick(&mut ctx, profiler);
            }

            for cmd in std::mem::take(&mut self.pending_commands) {
                self.execute_game_command(cmd, game, title_base, rvas, now);
            }
            self.step_landing_settle(game, title_base, rvas);
            self.step_model_change(game, title_base, rvas, now);
        } else {
            self.state_scratch.clear();
            self.pending_commands.clear();
            self.landing_settle = None;
            self.player_swap.drop_pending();
            self.model_job = None;
            self.borrowed_dead_since = None;
        }
    }

    /// The local player's entity to move: the driven vehicle, else the player ped.
    fn local_mover(title_base: u64, rvas: &RvaTable) -> Option<u64> {
        let (local_veh, local_veh_ent) =
            crate::sync::world::with_world(|w| (w.local_vehicle, w.local_vehicle_entity));
        if matches!(local_veh, Some((_, 0))) && (local_veh_ent as usize) >= USER_MIN_ADDR {
            return Some(local_veh_ent);
        }
        (title_base as usize)
            .checked_add(rvas.local_player_ped as usize)
            .and_then(veh_read::<u64>)
            .filter(|&p| (p as usize) >= USER_MIN_ADDR)
    }

    /// Starts `/changemodel <word>` (or explains why it can't).
    fn start_model_change(&mut self, word: &str, gt: &GameThread, ctx: &PedContext<'_>) {
        use gottwoapples_game::model_names::{PedPick, resolve_ped};
        let say = |text: &str| crate::chat::push_system_line(text, Instant::now());
        if self.player_swap.is_busy() {
            say("A model change is already loading.");
            return;
        }
        let now_ms = self.swap_clock.elapsed().as_secs_f64() * 1000.0;
        let w = word.trim().to_ascii_lowercase();
        if matches!(w.as_str(), "restore" | "reset" | "default" | "me") {
            match self.player_swap.start_restore(gt, ctx, now_ms, false) {
                Ok(()) => {
                    self.model_job = Some(ModelChangeJob {
                        model: None,
                        shown: "your own character".into(),
                        random: None,
                    });
                }
                Err(e) => say(e.message()),
            }
            return;
        }
        let (name, random) = match resolve_ped(&w) {
            PedPick::Model { name, .. } => (name, None),
            PedPick::Category(c) => match random_ped(c, random_seed()) {
                Some(m) => (m.to_owned(), Some((c, 0u8))),
                None => {
                    say(&format!("No {} models listed.", c.label()));
                    return;
                }
            },
            PedPick::Ambiguous(names) => {
                say(&format!(
                    "Several models match '{w}': {} \u{2014} press Tab to pick one.",
                    names.join(", ")
                ));
                return;
            }
            PedPick::Unknown => {
                say(&format!(
                    "No model called '{w}'. Type /help changemodel for categories."
                ));
                return;
            }
        };
        self.begin_model(gt, ctx, name, random, now_ms);
    }

    fn begin_model(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        name: String,
        random: Option<(gottwoapples_game::model_names::PedCategory, u8)>,
        now_ms: f64,
    ) {
        let key = gottwoapples_game::model_names::model_key(&name);
        match self.player_swap.start(gt, ctx, key, now_ms) {
            Ok(()) => {
                let listed = gottwoapples_game::model_names::ped_models()
                    .iter()
                    .find(|(m, _)| *m == name)
                    .map(|&(m, _)| m);
                self.model_job = Some(ModelChangeJob {
                    model: listed,
                    shown: describe_ped(&name),
                    random,
                });
            }
            Err(e) => crate::chat::push_system_line(e.message(), Instant::now()),
        }
    }

    /// Advances a pending model change and switches a dead borrowed ped back to the player's own.
    fn step_model_change(&mut self, game: Option<&GameThread>, title_base: u64, rvas: &RvaTable, now: Instant) {
        use gottwoapples_game::ped::player_swap::SwapError;
        let Some(gt) = game else { return };
        if title_base < USER_MIN_ADDR as u64 {
            return;
        }
        let ctx = PedContext::new(title_base, rvas, None, None);
        let now_ms = self.swap_clock.elapsed().as_secs_f64() * 1000.0;
        let say = |text: &str| crate::chat::push_system_line(text, Instant::now());

        if let Some(result) = self.player_swap.poll(gt, &ctx, now_ms) {
            let job = self.model_job.take();
            match (result, job) {
                (Ok(_), Some(job)) => {
                    self.borrowed_dead_since = None;
                    say(&format!("You're now {}.", job.shown));
                    if let Some(log) = &self.logger {
                        log.info(format!("/changemodel -> {}", job.shown));
                    }
                }
                (Ok(_), None) => {}
                (Err(SwapError::ModelInvalid), Some(job))
                    if job.random.is_some_and(|(_, n)| n < MAX_RANDOM_MODEL_TRIES) =>
                {
                    // A listed model this build doesn't have: pick another from the category.
                    let (cat, n) = job.random.unwrap_or((gottwoapples_game::model_names::PedCategory::Other, 0));
                    let next = random_ped(cat, random_seed().wrapping_add(u64::from(n)))
                        .unwrap_or(job.model.unwrap_or_default());
                    self.begin_model(gt, &ctx, next.to_owned(), Some((cat, n + 1)), now_ms);
                }
                (Err(e), job) => {
                    let what = job.map_or(String::new(), |j| format!(" ({})", j.shown));
                    say(&format!("{}{what}", e.message()));
                }
            }
            return;
        }
        if self.player_swap.is_busy() || self.player_swap.original().is_none() {
            return;
        }
        // A borrowed ped that dies would leave the player in a stranger's death flow: after a
        // moment, switch back to their own character (as Kerosene does).
        let dead_borrowed = gottwoapples_game::ped::read_local_player(gt, &ctx).is_some_and(|p| {
            p.max_health > 0.0
                && p.health <= 0.0
                && self.player_swap.original().is_some_and(|o| o.model_key != p.model_hash)
        });
        if !dead_borrowed {
            self.borrowed_dead_since = None;
            return;
        }
        let since = *self.borrowed_dead_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= DEAD_RESTORE_DELAY
            && self.player_swap.start_restore(gt, &ctx, now_ms, true).is_ok()
        {
            self.borrowed_dead_since = None;
            self.model_job = Some(ModelChangeJob {
                model: None,
                shown: "your own character".into(),
                random: None,
            });
        }
    }

    fn step_landing_settle(&mut self, game: Option<&GameThread>, title_base: u64, rvas: &RvaTable) {
        let Some(mut settle) = self.landing_settle.take() else {
            return;
        };
        let Some(gt) = game else { return };
        if settle.ticks_left == 0 || title_base < USER_MIN_ADDR as u64 {
            return;
        }
        settle.ticks_left -= 1;
        let Some(ent) = Self::local_mover(title_base, rvas) else {
            return;
        };
        let Some(live) = read_position_veh(ent as usize, rvas) else {
            return;
        };
        if live[2] < settle.target[2] - LANDING_SINK_RESCUE_M {
            let rescue = [settle.target[0], settle.target[1], settle.target[2] + 0.5];
            teleport_entity(gt, None, title_base, rvas, ent, rescue, None, true);
            if let Some(log) = &self.logger {
                log.info(format!(
                    "Waypoint landing: fell to z={:.1}, put back at z={:.1}",
                    live[2], rescue[2]
                ));
            }
            // Only once: a second drop means the target itself is wrong, and bouncing the
            // player back up would just make them fall again.
            return;
        }
        self.landing_settle = Some(settle);
    }

    fn execute_game_command(
        &mut self,
        cmd: GameCommand,
        game: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        now: Instant,
    ) {
        let say = |text: &str| crate::chat::push_system_line(text, now);
        let world_ready = game.is_some() && title_base >= USER_MIN_ADDR as u64;
        match cmd {
            GameCommand::ChangeModel { word } => {
                let Some(gt) = game.filter(|_| world_ready) else {
                    say("Can't change model right now (game world not ready).");
                    return;
                };
                let ctx = PedContext::new(title_base, rvas, None, None);
                self.start_model_change(&word, gt, &ctx);
            }
            GameCommand::SpawnVehicle { word } => {
                if !world_ready {
                    say("Can't spawn a vehicle right now (game world not ready).");
                    return;
                }
                match vehicle_request(&word, random_seed()) {
                    Ok(req) => {
                        if let Some(log) = &self.logger {
                            log.info(format!("/vehicle {word} -> {} {:#x}", req.label, req.model));
                        }
                        crate::sync::vehicles::local_spawn::request(req);
                    }
                    Err(text) => say(&text),
                }
            }
            GameCommand::Teleport(target) => {
                self.execute_teleport(target, game, title_base, rvas, now);
            }
            GameCommand::TeleportAllToWaypoint => {
                let Some(gt) = game.filter(|_| world_ready) else {
                    say("Cannot read your waypoint right now (game world not ready).");
                    return;
                };
                match gottwoapples_game::waypoint::read_waypoint(gt, title_base, rvas) {
                    None => {
                        self.log_no_waypoint();
                        say("Set a waypoint on the map first.");
                    }
                    Some(wp) => {
                        self.log_waypoint(&wp);
                        let sent = self.outbound.as_ref().is_some_and(|o| {
                            o.send_reliable_event(gottwoapples_mp_proto::EventPayload::Admin(
                                gottwoapples_mp_proto::AdminCommand::TeleportAllToPos {
                                    pos: wp.pos,
                                },
                            ))
                        });
                        if !sent {
                            say("Could not send the command (not connected).");
                        }
                    }
                }
            }
            GameCommand::SetTime { hour, minute } => {
                let ok = game.filter(|_| world_ready).is_some_and(|gt| {
                    gottwoapples_game::env::set_clock(gt, title_base, rvas, hour, minute, 0)
                });
                if let Some(log) = &self.logger {
                    log.info(format!("/time set {hour:02}:{minute:02} applied={ok}"));
                }
                if !ok {
                    say("Could not change the time on the host's game.");
                }
            }
            GameCommand::SetWeather { weather } => {
                let ok = game.filter(|_| world_ready).is_some_and(|gt| {
                    if weather < 0 {
                        gottwoapples_game::env::release_weather(gt, title_base, rvas)
                    } else {
                        gottwoapples_game::env::set_weather_persist(gt, title_base, rvas, weather)
                    }
                });
                if let Some(log) = &self.logger {
                    log.info(format!("/weather {weather} applied={ok}"));
                }
                if !ok {
                    say(&format!(
                        "Could not set weather {weather} (valid IDs are about 17\u{2013}167)."
                    ));
                }
            }
            GameCommand::ShowTime => {
                match game
                    .filter(|_| world_ready)
                    .and_then(|gt| gottwoapples_game::env::read_clock(gt, title_base, rvas))
                {
                    Some((h, m)) => say(&format!("The time is {h:02}:{m:02}.")),
                    None => say("Cannot read the game time right now."),
                }
            }
            GameCommand::ShowWeather => {
                let Some(gt) = game.filter(|_| world_ready) else {
                    say("Cannot read the weather right now.");
                    return;
                };
                let Some(w) = gottwoapples_game::env::read_weather(gt, title_base, rvas) else {
                    say("Cannot read the weather right now.");
                    return;
                };
                let hash = gottwoapples_game::env::read_weather_type_hashes(gt, title_base, rvas)
                    .and_then(|t| t.get(w as usize).copied());
                say(&describe_weather(w, hash));
            }
            GameCommand::SetWeatherNamed { name } => {
                let Some(gt) = game.filter(|_| world_ready) else {
                    say("Cannot read the weather list right now (game world not ready).");
                    return;
                };
                let Some(table) =
                    gottwoapples_game::env::read_weather_type_hashes(gt, title_base, rvas)
                else {
                    say("Cannot read the game's weather list; use /weather <17-167> instead.");
                    return;
                };
                let Some(id) =
                    gottwoapples_game::weather_names::resolve_weather_id(&table, &name)
                else {
                    say(&format!(
                        "No weather called '{name}'. Press Tab after /weather for names."
                    ));
                    return;
                };
                if let Some(log) = &self.logger {
                    log.info(format!("/weather {name} -> ID {id}"));
                }
                let sent = self.outbound.as_ref().is_some_and(|o| {
                    o.send_reliable_event(gottwoapples_mp_proto::EventPayload::Admin(
                        gottwoapples_mp_proto::AdminCommand::SetWeather { weather: id },
                    ))
                });
                if sent {
                    let what = describe_weather_short(id, table.get(id as usize).copied());
                    say(&format!("Setting the weather to {what}."));
                } else {
                    say("Could not send the command (not connected).");
                }
            }
        }
    }

    fn log_waypoint(&self, wp: &gottwoapples_game::waypoint::Waypoint) {
        if let Some(log) = &self.logger {
            log.info(format!(
                "Waypoint read from {} at ({:.1}, {:.1}, {:.1})",
                wp.source, wp.pos[0], wp.pos[1], wp.pos[2]
            ));
        }
    }

    fn log_no_waypoint(&self) {
        if let Some(log) = &self.logger {
            log.info("/tp: no waypoint found in any known waypoint, pin, marker or GPS slot");
        }
    }

    /// `spot` with a safe landing height: the heightmap ground (or a real stored height), falling
    /// back near the player's current height.
    fn landing_spot(&self, gt: &GameThread, title_base: u64, rvas: &RvaTable, spot: [f32; 3]) -> [f32; 3] {
        let fallback = Self::local_mover(title_base, rvas)
            .and_then(|e| read_position_veh(e as usize, rvas))
            .map_or(25.0, |p| (p[2] + 2.0).clamp(15.0, 60.0));
        let z = gottwoapples_game::waypoint::landing_z(gt, title_base, rvas, spot, fallback);
        [spot[0], spot[1], z]
    }

    fn execute_teleport(
        &mut self,
        target: TeleportTarget,
        game: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        now: Instant,
    ) {
        let say = |text: &str| crate::chat::push_system_line(text, now);
        let (local_veh, local_veh_ent) =
            crate::sync::world::with_world(|w| (w.local_vehicle, w.local_vehicle_entity));
        let in_driven_vehicle =
            matches!(local_veh, Some((_, 0))) && (local_veh_ent as usize) >= USER_MIN_ADDR;

        let Some(gt) = game else {
            say("Cannot teleport right now (game world not ready).");
            return;
        };
        if title_base < USER_MIN_ADDR as u64 || rvas.local_player_ped == 0 {
            say("Cannot teleport right now (game world not ready).");
            return;
        }

        // Watch the landing only when the height came from the waypoint itself: a heightmap
        // estimate can be high, and a normal drop from it would look like falling through.
        let mut landing = false;
        let (dest, label) = match target {
            TeleportTarget::Player {
                player_id,
                player_name,
            } => {
                if player_id == 0 || player_id == self.session.local_player_id {
                    say("You cannot teleport to yourself.");
                    return;
                }
                let Some(roster_entry) = self.session.roster.iter().find(|p| p.id == player_id)
                else {
                    say(&format!(
                        "Player '{player_name}' is no longer in the session."
                    ));
                    return;
                };
                let target_name = roster_entry.name.clone();
                let (copy_ped, synced_pos) = crate::sync::world::with_world(|w| {
                    (
                        w.player_entity(player_id),
                        w.player_positions.get(&player_id).map(|p| p.pos),
                    )
                });
                let live_copy_pos = copy_ped
                    .and_then(|ped| read_position_veh(ped as usize, rvas))
                    .filter(|&p| p[0] != 0.0 || p[1] != 0.0 || p[2] != 0.0);
                let Some(dest) = live_copy_pos
                    .or(synced_pos)
                    .and_then(|p| compute_teleport_destination(p, in_driven_vehicle))
                else {
                    say(&format!(
                        "Waiting for {target_name}'s position \u{2014} try again in a moment."
                    ));
                    return;
                };
                (dest, target_name)
            }
            TeleportTarget::Position { pos } => {
                let Some(spot) = compute_position_destination(
                    pos,
                    in_driven_vehicle,
                    self.session.local_player_id,
                ) else {
                    say("That teleport position is not valid.");
                    return;
                };
                landing = gottwoapples_game::waypoint::has_real_height(spot[2]);
                (self.landing_spot(gt, title_base, rvas, spot), "the waypoint".to_owned())
            }
            TeleportTarget::Waypoint => {
                let Some(wp) = gottwoapples_game::waypoint::read_waypoint(gt, title_base, rvas)
                else {
                    self.log_no_waypoint();
                    say("Set a waypoint on the map first.");
                    return;
                };
                self.log_waypoint(&wp);
                let Some(spot) = compute_position_destination(wp.pos, in_driven_vehicle, 0) else {
                    say("Your waypoint position is not valid.");
                    return;
                };
                landing = gottwoapples_game::waypoint::has_real_height(spot[2]);
                (self.landing_spot(gt, title_base, rvas, spot), "your waypoint".to_owned())
            }
        };

        let local_ped = (title_base as usize)
            .checked_add(rvas.local_player_ped as usize)
            .and_then(veh_read::<u64>)
            .unwrap_or(0);
        if (local_ped as usize) < USER_MIN_ADDR {
            say("Cannot teleport right now (player ped unavailable).");
            return;
        }

        let ok = if in_driven_vehicle {
            teleport_entity(gt, None, title_base, rvas, local_veh_ent, dest, None, true)
        } else {
            if matches!(local_veh, Some((_, seat)) if seat > 0) {
                let ped_ctx = PedContext::new(title_base, rvas, None, None);
                crate::sync::players::seat::detach_ped_from_vehicle(gt, &ped_ctx, local_ped);
            }
            teleport_entity(gt, None, title_base, rvas, local_ped, dest, None, true)
        };

        if ok && landing {
            self.landing_settle =
                Some(LandingSettle { target: dest, ticks_left: LANDING_SETTLE_TICKS });
        }
        if ok {
            say(&format!("Teleported to {label}."));
            if let Some(log) = &self.logger {
                log.info(format!(
                    "Teleported to {label} at ({:.1}, {:.1}, {:.1})",
                    dest[0], dest[1], dest[2]
                ));
            }
        } else {
            say(&format!("Failed to teleport to {label}."));
        }
    }

    /// Publishes an updated [`UiSessionSnapshot`] to `bridge` only if anything changed.
    pub fn publish_if_changed(&mut self, bridge: &SharedSessionBridge, now: Instant) {
        if let Some((_, expires_at)) = &self.disconnect_notice
            && now >= *expires_at
        {
            self.disconnect_notice = None;
        }
        let hud_notice = self
            .registry
            .active_hud_notice(now)
            .or_else(|| self.disconnect_notice.as_ref().map(|(text, _)| text.clone()));
        let current = UiSessionSnapshot {
            session: self.session.snapshot(),
            hud_notice,
        };
        if current != self.last_published {
            self.last_published = current.clone();
            bridge.write_ui_snapshot(current);
        }
    }
}

impl Drop for SessionDriver {
    fn drop(&mut self) {
        if self.registry.is_session_active() {
            self.registry.on_session_end("Driver stopped");
        }
    }
}

#[cfg(test)]
mod weather_text_tests {
    use gottwoapples_game::weather_names::joaat_lower;

    #[test]
    fn weather_readout_names_the_weather() {
        assert_eq!(
            super::describe_weather(36, Some(joaat_lower("am_rain"))),
            "Current weather: Rain (36) \u{2014} /weather rain."
        );
        assert_eq!(
            super::describe_weather(61, Some(joaat_lower("am_shower_w"))),
            "Current weather: Showers (winter) (61)."
        );
        assert_eq!(
            super::describe_weather(15, Some(0xA528_5968)),
            "Current weather: weather 15."
        );
        assert_eq!(super::describe_weather_short(44, None), "weather 44");
    }
}
