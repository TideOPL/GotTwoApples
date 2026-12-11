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

/// Game-thread teleport request queued from a `/tp <username>` chat command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeleportRequest {
    pub player_id: u16,
    pub player_name: String,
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
    has_teleport: AtomicBool,
    pending_teleport: Mutex<Option<TeleportRequest>>,
}

impl SharedSessionBridge {
    pub fn new() -> Self {
        Self {
            active_gen: AtomicU64::new(0),
            active_conn: Mutex::new(None),
            ui_snap: Mutex::new(UiSessionSnapshot::default()),
            main_tick_active: AtomicBool::new(false),
            has_teleport: AtomicBool::new(false),
            pending_teleport: Mutex::new(None),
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

        self.has_teleport.store(false, Ordering::Release);
        *self
            .pending_teleport
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        next_gen
    }

    /// Queues a `/tp <username>` request from the UI thread to run safely on `MainTick`.
    pub fn request_teleport(&self, player_id: u16, player_name: String) {
        let mut guard = self
            .pending_teleport
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(TeleportRequest {
            player_id,
            player_name,
        });
        self.has_teleport.store(true, Ordering::Release);
    }

    /// Lock-free fast-path drain of a queued `/tp` request from `MainTick`.
    pub fn take_teleport_request(&self) -> Option<TeleportRequest> {
        if !self.has_teleport.load(Ordering::Acquire) {
            return None;
        }
        let mut guard = self
            .pending_teleport
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.has_teleport.store(false, Ordering::Release);
        guard.take()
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
    pending_teleport: Option<TeleportRequest>,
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
            pending_teleport: None,
            logger,
        }
    }

    /// Queues a `/tp` request directly on this driver (used in headless unit tests).
    pub fn request_teleport(&mut self, player_id: u16, player_name: impl Into<String>) {
        self.pending_teleport = Some(TeleportRequest {
            player_id,
            player_name: player_name.into(),
        });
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
        self.pending_teleport = None;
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
        if let Some(req) = bridge.take_teleport_request() {
            self.pending_teleport = Some(req);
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
        self.pending_teleport = None;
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

            if let Some(req) = self.pending_teleport.take() {
                self.execute_teleport_request(req, game, title_base, rvas, now);
            }
        } else {
            self.state_scratch.clear();
            self.pending_teleport = None;
        }
    }

    fn execute_teleport_request(
        &self,
        req: TeleportRequest,
        game: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        now: Instant,
    ) {
        if req.player_id == 0 || req.player_id == self.session.local_player_id {
            crate::chat::push_system_line("You cannot teleport to yourself.", now);
            return;
        }
        let Some(roster_entry) = self.session.roster.iter().find(|p| p.id == req.player_id) else {
            crate::chat::push_system_line(
                &format!("Player '{}' is no longer in the session.", req.player_name),
                now,
            );
            return;
        };
        let target_name = roster_entry.name.clone();

        let (copy_ped, synced_pos, local_veh, local_veh_ent) =
            crate::sync::world::with_world(|w| {
                (
                    w.player_entity(req.player_id),
                    w.player_positions.get(&req.player_id).map(|p| p.pos),
                    w.local_vehicle,
                    w.local_vehicle_entity,
                )
            });

        let live_copy_pos = copy_ped
            .and_then(|ped| read_position_veh(ped as usize, rvas))
            .filter(|&p| p[0] != 0.0 || p[1] != 0.0 || p[2] != 0.0);
        let Some(raw_target_pos) = live_copy_pos.or(synced_pos) else {
            crate::chat::push_system_line(
                &format!("Waiting for {target_name}'s position \u{2014} try again in a moment."),
                now,
            );
            return;
        };

        let in_driven_vehicle =
            matches!(local_veh, Some((_, 0))) && (local_veh_ent as usize) >= USER_MIN_ADDR;
        let Some(dest) = compute_teleport_destination(raw_target_pos, in_driven_vehicle) else {
            crate::chat::push_system_line(
                &format!("Waiting for {target_name}'s position \u{2014} try again in a moment."),
                now,
            );
            return;
        };

        let Some(gt) = game else {
            crate::chat::push_system_line(
                "Cannot teleport right now (game world not ready).",
                now,
            );
            return;
        };
        if title_base < USER_MIN_ADDR as u64 || rvas.local_player_ped == 0 {
            crate::chat::push_system_line(
                "Cannot teleport right now (game world not ready).",
                now,
            );
            return;
        }

        let local_ped = (title_base as usize)
            .checked_add(rvas.local_player_ped as usize)
            .and_then(veh_read::<u64>)
            .unwrap_or(0);
        if (local_ped as usize) < USER_MIN_ADDR {
            crate::chat::push_system_line(
                "Cannot teleport right now (player ped unavailable).",
                now,
            );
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

        if ok {
            crate::chat::push_system_line(&format!("Teleported to {target_name}."), now);
            if let Some(log) = &self.logger {
                log.info(format!(
                    "Teleported to '{target_name}' (id={}) at ({:.1}, {:.1}, {:.1})",
                    req.player_id, dest[0], dest[1], dest[2]
                ));
            }
        } else {
            crate::chat::push_system_line(&format!("Failed to teleport to {target_name}."), now);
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
