// SPDX-License-Identifier: GPL-3.0-or-later
//! The cars of a co-op session (protocol v2): which car in this game is which car on the server,
//! who simulates each one, and what to do when that changes hands.
//!
//! The server owns every car and gives each one a controller, the player whose game simulates
//! it. Here every server car (vehicle id) has at most one [`Car`] entry, and every entry at most
//! one entity in this game, so a car is never shown twice:
//!
//! - **Draw**: someone else simulates it; it is moved to its interpolated state every frame (a
//!   copy is spawned when the car first comes near).
//! - **Claiming**: you sat in its driver's seat; it is no longer moved from the network, and is
//!   reported, while the server hands it over (or turns the claim down).
//! - **Control**: you simulate it and report it every tick.
//!
//! A car you drive that the server does not know yet is registered under a local id of your own
//! ([`Pending`]) until `VEHICLE_ASSIGN` says which vehicle id it got. Nothing here touches the
//! game: hook.rs spawns, moves and reads the entities.
//!
//! Copies are spawned like the trainer's own cars and then let go of, so the game removes them
//! when the player is far from them (the first two-player test lost every copy that way, again and
//! again, while the players rode together hundreds of metres from a parked car). So a copy is
//! spawned only within [`COPY_SPAWN_M`] of the player and removed beyond [`COPY_KEEP_M`]; one that
//! vanishes anyway is spawned again only after a growing wait, with its distance in the log; and
//! the car the player sits in is never taken for gone.

use std::sync::Mutex;

pub use gottwoapples_coop_proto::VehInputs;
use gottwoapples_coop_proto::{VehKit, VehLooks, VehRadio, VehStatus, VehicleEntry, VehicleState, ext, seq_newer};

use super::interp::{Sampled, Track};

/// A car missing from snapshots this long (server time) is gone: out of range or removed.
pub const CAR_TIMEOUT_MS: f64 = 1000.0;
/// A driver's-seat claim the server has not granted after this long is given up.
pub const CLAIM_TIMEOUT_MS: f64 = 1500.0;
/// After a turned-down claim, the same car is not claimed again for this long.
pub const CLAIM_RETRY_MS: f64 = 5000.0;
/// A registration for a car you no longer drive is dropped after this long without an answer.
pub const PENDING_FORGET_MS: f64 = 3000.0;
/// A car the server says you simulate, but that is not in this game, is spawned only after this
/// long (its `VEHICLE_ASSIGN` may still be on the way).
pub const REGISTER_GRACE_MS: f64 = 2000.0;
/// Cars you got out of before the server answered are remembered this long to be found again.
const ORPHAN_KEEP_MS: f64 = 10_000.0;
/// A copy of a car is spawned only this close to the player (m).
pub const COPY_SPAWN_M: f32 = 150.0;
/// A copy of a drawn car this far from the player (m) is removed (spawned again within
/// [`COPY_SPAWN_M`]). Beyond the server's 250 m an empty car is no longer kept with its controller.
pub const COPY_KEEP_M: f32 = 250.0;
/// After a copy vanished from the game, the next is spawned only after this long (ms), doubled for
/// each vanish in a row up to [`VANISH_WAIT_MAX_MS`].
pub const VANISH_WAIT_MS: f64 = 2000.0;
pub const VANISH_WAIT_MAX_MS: f64 = 30_000.0;
/// A copy that lasted this long (ms) ends a run of vanishes.
const COPY_STABLE_MS: f64 = 10_000.0;
/// "Looked gone but you sit in it" is logged at most this often per car (ms).
const SEATED_GONE_LOG_MS: f64 = 10_000.0;
/// Periodic car radio heartbeat while radio is ON (ms).
pub const RADIO_HEARTBEAT_ON_MS: f64 = 2500.0;
/// Periodic car radio heartbeat while radio is OFF (ms).
pub const RADIO_HEARTBEAT_OFF_MS: f64 = 5000.0;
/// Song timestamp discontinuity that triggers an immediate radio send (ms).
pub const RADIO_TIME_JUMP_MS: i64 = 1500;

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Someone else simulates it: drawn from the snapshots.
    Draw,
    /// You took its driver's seat: not drawn any more, reported, until the server decides.
    Claiming,
    /// You simulate it and report it.
    Control,
}

/// One server car as this game knows it.
#[derive(Clone, Debug)]
pub struct Car {
    pub id: u16,
    pub model: u64,
    /// The car in this game (0 = none yet).
    pub entity: u64,
    /// `entity` is a copy spawned for the session (removed when the car goes).
    pub spawned_here: bool,
    /// Your local id for it when you registered it (0 otherwise).
    pub local_id: u16,
    pub role: Role,
    /// Who simulates it (0 = nobody).
    pub controller: u16,
    pub track: Track<VehicleState>,
    /// Its look (from the snapshots when drawn, read from the car when you drive it).
    pub looks: Option<VehLooks>,
    /// Version and server time of the look last sent for it.
    pub looks_sent: Option<(u32, f64)>,
    /// What its controller read from the game (from the snapshots when drawn): which parts of
    /// its state are real, the exact steering angle and the damage.
    pub status: Option<VehStatus>,
    /// Car radio state (from the snapshots when drawn, or last sampled when controlled).
    pub radio: Option<VehRadio>,
    /// Last radio state sent and server time (ms) when it was sent.
    pub radio_sent: Option<(VehRadio, f64)>,
    /// Yours, but gone from your game: not reported and not spawned again. Its local id is used
    /// again for your next car, which tells the server it is gone.
    pub lost: bool,
    /// The (controller, seq) of the newest state taken in.
    seq: Option<(u16, u16)>,
    first_ms: f64,
    last_ms: f64,
    claim_since: Option<f64>,
    no_claim_until: f64,
    /// When the copy was spawned (server time).
    spawned_ms: f64,
    /// Copies that vanished in a row, and no new copy before this (server time).
    vanished: u32,
    respawn_at_ms: f64,
    seated_gone_logged_ms: f64,
}

impl Car {
    fn new(id: u16, model: u64, role: Role, controller: u16, now_ms: f64) -> Self {
        Self {
            id,
            model,
            entity: 0,
            spawned_here: false,
            local_id: 0,
            role,
            controller,
            track: Track::default(),
            looks: None,
            looks_sent: None,
            status: None,
            radio: None,
            radio_sent: None,
            lost: false,
            seq: None,
            first_ms: now_ms,
            last_ms: now_ms,
            claim_since: None,
            no_claim_until: f64::MIN,
            spawned_ms: now_ms,
            vanished: 0,
            respawn_at_ms: f64::MIN,
            seated_gone_logged_ms: f64::MIN,
        }
    }
}

/// A car you drive that is being registered with the server.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pending {
    pub local_id: u16,
    pub entity: u64,
    pub model: u64,
    last_ms: f64,
}

/// The car the local player sits in this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalSeat {
    pub entity: u64,
    pub model: u64,
    pub driver: bool,
}

/// A car to send a `VEHICLE_STATE` for this tick (`vehicle_id` 0 = registering it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub vehicle_id: u16,
    pub local_id: u16,
    pub entity: u64,
}

/// A car to draw this frame.
#[derive(Clone, Debug)]
pub struct CarDraw {
    pub id: u16,
    pub model: u64,
    pub entity: u64,
    pub sampled: Sampled<VehicleState>,
    pub looks: Option<VehLooks>,
    pub status: Option<VehStatus>,
    /// Its driver's radio state (None when the controller does not send it or has no radio).
    pub radio: Option<VehRadio>,
    /// Its driver's controls, sent with its newest state, and that state's age (ms of server
    /// time): None when its controller sent none (nobody at its wheel, or an older build).
    pub inputs: Option<(VehInputs, f64)>,
    /// With `inputs`: where a copy driven by them should be now ([`Track::now_target`]).
    pub now: Option<VehicleState>,
}

/// Every car of the session.
#[derive(Debug, Default)]
pub struct CarBook {
    pub cars: Vec<Car>,
    pub pending: Vec<Pending>,
    /// Your player id (0 before joining).
    me: u16,
    next_local: u16,
    /// Local ids of your cars that left your game, used again first.
    free_local: Vec<u16>,
    /// Local ids the client must forget (`Client::forget_vehicle`) before they are used again.
    forget: Vec<u16>,
    /// Cars you got out of while their registration was unanswered: (entity, model, local id, when).
    orphans: Vec<(u64, u64, u16, f64)>,
    seat: Option<LocalSeat>,
    /// Where the local player is (None: not known, no distance limits).
    local_pos: Option<[f32; 3]>,
    newest_ms: f64,
    /// What happened, for the log ("Co-op: ..."), taken with [`CarBook::take_log`].
    log: Vec<String>,
}

fn who(id: u16, me: u16) -> String {
    match id {
        0 => "nobody".to_owned(),
        i if i == me => "you".to_owned(),
        i => format!("player #{i}"),
    }
}

impl CarBook {
    pub fn new(me: u16) -> Self {
        Self { me, next_local: 0, ..Self::default() }
    }

    pub fn me(&self) -> u16 {
        self.me
    }

    pub fn car(&self, id: u16) -> Option<&Car> {
        self.cars.iter().find(|c| c.id == id)
    }

    pub fn car_by_entity(&self, entity: u64) -> Option<&Car> {
        (entity != 0).then(|| self.cars.iter().find(|c| c.entity == entity)).flatten()
    }

    /// Cars you simulate (and still have).
    pub fn controlled(&self) -> usize {
        self.cars.iter().filter(|c| c.role == Role::Control && !c.lost).count()
    }

    /// Cars drawn from the network.
    pub fn drawn(&self) -> usize {
        self.cars.iter().filter(|c| c.role == Role::Draw).count()
    }

    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    /// Where the local player is now (copies are spawned and kept by distance from here).
    pub fn set_local_pos(&mut self, pos: [f32; 3]) {
        self.local_pos = Some(pos).filter(|p| p.iter().all(|v| v.is_finite()));
    }

    /// How far car `c` (its newest state) is from the local player, if both are known.
    fn dist_to_me(&self, c: &Car) -> Option<f32> {
        Some(dist(self.local_pos?, c.track.latest()?.pos))
    }

    /// Whether the local player sits in `entity`.
    pub fn sitting_in(&self, entity: u64) -> bool {
        entity != 0 && self.seat.is_some_and(|s| s.entity == entity)
    }

    /// Local ids the client must forget before they are used again.
    pub fn take_forget(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.forget)
    }

    fn role_for(&self, controller: u16) -> Role {
        if self.me != 0 && controller == self.me { Role::Control } else { Role::Draw }
    }

    /// The entity to remove for a car leaving the book (None = keep it: yours, or you sit in it).
    fn release(&mut self, c: &Car) -> Option<u64> {
        if c.local_id != 0 {
            self.forget.push(c.local_id);
        }
        let sitting_in = self.seat.is_some_and(|s| s.entity == c.entity);
        (c.entity != 0 && !sitting_in && (c.spawned_here || c.role == Role::Draw)).then_some(c.entity)
    }

    fn alloc_local(&mut self) -> u16 {
        if let Some(l) = self.free_local.pop() {
            return l;
        }
        loop {
            self.next_local = self.next_local.wrapping_add(1);
            let l = self.next_local;
            if l != 0 && !self.cars.iter().any(|c| c.local_id == l) && !self.pending.iter().any(|p| p.local_id == l) {
                return l;
            }
        }
    }

    /// Takes in the cars of one snapshot (or one part of it), stamped `server_ms`; `clock_now` is
    /// the estimated server time when it arrived. Returns entities to remove.
    pub fn on_snapshot(&mut self, server_ms: f64, clock_now: Option<f64>, entries: &[VehicleEntry]) -> Vec<u64> {
        let mut destroy = Vec::new();
        self.newest_ms = self.newest_ms.max(server_ms);
        let me = self.me;
        for e in entries {
            let mut idx = self.cars.iter().position(|c| c.id == e.id);
            if let Some(i) = idx
                && self.cars[i].model != e.state.model
            {
                if server_ms < self.cars[i].last_ms {
                    // A late snapshot about the car the id belonged to before.
                    continue;
                }
                // The same id with another model is another car: the old one goes.
                let old = self.cars.remove(i);
                self.log.push(format!(
                    "car #{} is now a different car (model {:#x}, was {:#x}): replacing it",
                    e.id, e.state.model, old.model
                ));
                destroy.extend(self.release(&old));
                idx = None;
            }
            let i = match idx {
                Some(i) => i,
                None => {
                    let mut car = Car::new(e.id, e.state.model, self.role_for(e.controller), e.controller, server_ms);
                    // A car of yours whose registration answer was lost: found again.
                    if e.controller == me
                        && me != 0
                        && let Some(o) = self
                            .orphans
                            .iter()
                            .position(|&(ent, model, _, _)| model == e.state.model && !self.cars.iter().any(|c| c.entity == ent))
                    {
                        let (ent, _, local_id, _) = self.orphans.remove(o);
                        car.entity = ent;
                        car.local_id = local_id;
                        self.log.push(format!("found your car again: it is car #{} on the server", e.id));
                    }
                    self.log.push(format!("car #{} (model {:#x}) is near, simulated by {}", e.id, e.state.model, who(e.controller, me)));
                    self.cars.push(car);
                    self.cars.len() - 1
                }
            };
            let c = &mut self.cars[i];
            if server_ms < c.last_ms {
                // Reordered: older than what is known.
                continue;
            }
            c.last_ms = server_ms;
            let ours = me != 0 && e.controller == me;
            if e.controller != c.controller || (ours && c.role != Role::Control) {
                let before = c.role;
                if e.controller != c.controller {
                    c.radio = None;
                    c.radio_sent = None;
                }
                c.controller = e.controller;
                if ours {
                    c.role = Role::Control;
                    c.claim_since = None;
                    c.radio_sent = None;
                    if before != Role::Control {
                        self.log.push(format!("you now simulate car #{} (was {:?})", e.id, before));
                    }
                } else if before != Role::Draw {
                    c.role = Role::Draw;
                    c.claim_since = None;
                    self.log.push(format!("car #{} is now simulated by {}: drawing it", e.id, who(e.controller, me)));
                }
            }
            let c = &mut self.cars[i];
            let newer = match c.seq {
                None => true,
                Some((ctrl, seq)) => ctrl != e.controller || seq_newer(e.seq, seq),
            };
            if newer {
                c.track.push(server_ms, e.state, clock_now);
                c.seq = Some((e.controller, e.seq));
            }
            if c.role == Role::Draw
                && let Some(l) = ext::find(&e.ext, ext::TAG_VEH_LOOKS).and_then(VehLooks::from_bytes)
            {
                c.looks = Some(l);
            }
            // The status that came with the newest state (servers repeat it in later snapshots
            // of the same state). A new state without one: its controller does not send it (an
            // older build), so nothing is set on the copy from its state.
            if c.role == Role::Draw {
                let status = ext::find(&e.ext, ext::TAG_VEH_STATUS).and_then(VehStatus::from_bytes);
                if newer {
                    c.status = status;
                } else if status.is_some() && c.seq == Some((e.controller, e.seq)) {
                    c.status = status;
                }
                if let Some(rad) = ext::find(&e.ext, ext::TAG_VEH_RADIO).and_then(VehRadio::from_bytes) {
                    c.radio = Some(rad);
                }
            }
        }
        destroy
    }

    /// The server's answer to a registration: the car with `local_id` is `vehicle_id`. Returns
    /// entities to remove (a copy spawned for it before the answer came).
    pub fn on_assign(&mut self, local_id: u16, vehicle_id: u16) -> Vec<u64> {
        let mut destroy = Vec::new();
        let Some(pi) = self.pending.iter().position(|p| p.local_id == local_id) else {
            return destroy;
        };
        let p = self.pending.remove(pi);
        // Whatever else was bound to this entity is not it.
        for c in self.cars.iter_mut().filter(|c| c.entity == p.entity && c.id != vehicle_id) {
            c.entity = 0;
            c.spawned_here = false;
        }
        let me = self.me;
        let now = self.newest_ms;
        match self.cars.iter_mut().find(|c| c.id == vehicle_id) {
            Some(c) => {
                if c.entity != 0 && c.entity != p.entity && c.spawned_here {
                    destroy.push(c.entity);
                }
                c.entity = p.entity;
                c.spawned_here = false;
                c.local_id = local_id;
                c.lost = false;
                c.role = Role::Control;
                c.controller = me;
            }
            None => {
                let mut c = Car::new(vehicle_id, p.model, Role::Control, me, now);
                c.entity = p.entity;
                c.local_id = local_id;
                self.cars.push(c);
            }
        }
        self.log.push(format!("your car (model {:#x}) is car #{vehicle_id} on the server", p.model));
        destroy
    }

    /// Where the local player sits this tick (`now_ms`: estimated server time). Starts a claim
    /// when they take the wheel of a drawn car, a registration when they drive a car the server
    /// does not know, and ends claims they gave up. Returns the vehicle id of their car (0 =
    /// on foot, or a car without one yet).
    pub fn local_tick(&mut self, now_ms: f64, seat: Option<LocalSeat>) -> u16 {
        self.seat = seat;
        let me = self.me;
        let mut log = Vec::new();
        for c in &mut self.cars {
            if c.role != Role::Claiming {
                continue;
            }
            let still = seat.is_some_and(|s| s.entity == c.entity && s.driver);
            if !still {
                c.role = Role::Draw;
                c.claim_since = None;
                log.push(format!("you left the wheel of car #{} before the server handed it over", c.id));
            } else if c.claim_since.is_some_and(|t| now_ms - t > CLAIM_TIMEOUT_MS) {
                c.role = Role::Draw;
                c.claim_since = None;
                c.no_claim_until = now_ms + CLAIM_RETRY_MS;
                log.push(format!("the server did not hand car #{} over to you ({} still has it)", c.id, who(c.controller, me)));
            }
        }
        self.log.extend(log);
        // Registrations for cars you no longer drive: dropped after a while, remembered as
        // orphans in case the server's answer was lost.
        let mut i = 0;
        while i < self.pending.len() {
            let p = self.pending[i];
            let driving = seat.is_some_and(|s| s.driver && s.entity == p.entity);
            if !driving && now_ms - p.last_ms > PENDING_FORGET_MS {
                self.pending.remove(i);
                self.forget.push(p.local_id);
                self.orphans.push((p.entity, p.model, p.local_id, now_ms));
            } else {
                i += 1;
            }
        }
        self.orphans.retain(|o| now_ms - o.3 < ORPHAN_KEEP_MS);
        if self.orphans.len() > 8 {
            self.orphans.remove(0);
        }
        let Some(s) = seat.filter(|s| s.entity != 0) else {
            return 0;
        };
        if let Some(c) = self.cars.iter_mut().find(|c| c.entity == s.entity) {
            if s.driver && c.role == Role::Draw && now_ms >= c.no_claim_until {
                c.role = Role::Claiming;
                c.claim_since = Some(now_ms);
                self.log.push(format!("you took the wheel of car #{}: asking the server for it", c.id));
            }
            return c.id;
        }
        if s.driver {
            match self.pending.iter().position(|p| p.entity == s.entity) {
                Some(pi) if self.pending[pi].model == s.model => self.pending[pi].last_ms = now_ms,
                found => {
                    if let Some(pi) = found {
                        // The same entity is another car now.
                        let old = self.pending.remove(pi);
                        self.forget.push(old.local_id);
                    }
                    let local_id = self.alloc_local();
                    self.orphans.retain(|o| o.0 != s.entity);
                    self.pending.push(Pending { local_id, entity: s.entity, model: s.model, last_ms: now_ms });
                    self.log.push(format!("registering your car (model {:#x}) with the server as local car {local_id}", s.model));
                }
            }
        }
        0
    }

    /// The cars to send a `VEHICLE_STATE` for this tick.
    pub fn reports(&self) -> Vec<Report> {
        let mut out: Vec<Report> = self
            .cars
            .iter()
            .filter(|c| matches!(c.role, Role::Control | Role::Claiming) && c.entity != 0 && !c.lost)
            .map(|c| Report { vehicle_id: c.id, local_id: c.local_id, entity: c.entity })
            .collect();
        if let Some(s) = self.seat.filter(|s| s.driver)
            && let Some(p) = self.pending.iter().find(|p| p.entity == s.entity)
        {
            out.push(Report { vehicle_id: 0, local_id: p.local_id, entity: p.entity });
        }
        out
    }

    /// The entities [`CarBook::reports`] will need states for.
    pub fn report_entities(&self) -> Vec<u64> {
        self.reports().into_iter().map(|r| r.entity).collect()
    }

    /// Cars that need an entity in this game: drawn cars not spawned yet, and cars you are to
    /// simulate that are not here (after [`REGISTER_GRACE_MS`], and never while a registration
    /// is unanswered, as it may be that very car). Only within [`COPY_SPAWN_M`] of the player,
    /// and not while waiting after a vanished copy. Nearest first, with where to put them.
    pub fn spawn_wants(&self) -> Vec<(u16, u64, VehicleState)> {
        let mut out: Vec<(f32, (u16, u64, VehicleState))> = self
            .cars
            .iter()
            .filter(|c| c.entity == 0 && !c.lost && self.newest_ms >= c.respawn_at_ms)
            .filter(|c| match c.role {
                Role::Draw => true,
                Role::Claiming => false,
                Role::Control => self.pending.is_empty() && self.newest_ms - c.first_ms >= REGISTER_GRACE_MS,
            })
            .filter_map(|c| {
                let d = self.dist_to_me(c).unwrap_or(0.0);
                (d <= COPY_SPAWN_M).then_some((d, (c.id, c.model, *c.track.latest()?)))
            })
            .collect();
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.into_iter().map(|(_, w)| w).collect()
    }

    /// Removes the copies of drawn cars further than [`COPY_KEEP_M`] from the player (never the
    /// car they sit in). Returns the entities to remove.
    pub fn drop_far(&mut self) -> Vec<u64> {
        let mut out = Vec::new();
        for i in 0..self.cars.len() {
            let c = &self.cars[i];
            if c.role != Role::Draw || !c.spawned_here || c.entity == 0 || self.sitting_in(c.entity) {
                continue;
            }
            let Some(d) = self.dist_to_me(c).filter(|&d| d > COPY_KEEP_M) else { continue };
            let c = &mut self.cars[i];
            out.push(c.entity);
            c.entity = 0;
            c.spawned_here = false;
            self.log.push(format!(
                "car #{} is {d:.0} m from you: removing its copy (shown again within {COPY_SPAWN_M:.0} m)",
                c.id
            ));
        }
        out
    }

    fn entity_free(&self, entity: u64) -> bool {
        entity != 0 && !self.cars.iter().any(|c| c.entity == entity) && !self.pending.iter().any(|p| p.entity == entity)
    }

    /// A copy spawned for car `id`: bound to it if it is still wanted (false: remove the copy).
    pub fn bind_spawned(&mut self, id: u16, model: u64, entity: u64) -> bool {
        if !self.entity_free(entity) {
            return false;
        }
        match self.cars.iter_mut().find(|c| c.id == id) {
            Some(c) if c.entity == 0 && c.model == model && !c.lost => {
                c.entity = entity;
                c.spawned_here = true;
                c.spawned_ms = self.newest_ms;
                true
            }
            _ => false,
        }
    }

    /// A car already in this game (checked by the caller: same model, same place) is car `id`.
    pub fn adopt(&mut self, id: u16, entity: u64) -> bool {
        if !self.entity_free(entity) {
            return false;
        }
        match self.cars.iter_mut().find(|c| c.id == id) {
            Some(c) if c.entity == 0 && !c.lost => {
                c.entity = entity;
                c.spawned_here = false;
                self.log.push(format!("car #{id} is the car you are in: using it"));
                true
            }
            _ => false,
        }
    }

    /// The entity of a car disappeared from this game. Never the car the player sits in: that one
    /// the game has, whatever the check said (logged, at most every 10 s).
    pub fn entity_gone(&mut self, entity: u64) {
        self.entity_gone_while(entity, false);
    }

    /// [`CarBook::entity_gone`], where `seated` says the game has the player in that car right now
    /// (newer than the seat of the last tick).
    pub fn entity_gone_while(&mut self, entity: u64, seated: bool) {
        if entity == 0 {
            return;
        }
        let now = self.newest_ms;
        if seated || self.sitting_in(entity) {
            if let Some(c) = self.cars.iter_mut().find(|c| c.entity == entity)
                && now - c.seated_gone_logged_ms >= SEATED_GONE_LOG_MS
            {
                c.seated_gone_logged_ms = now;
                self.log.push(format!("car #{} looked gone from your game, but you sit in it: keeping it", c.id));
            }
            return;
        }
        let mut log = None;
        if let Some(i) = self.cars.iter().position(|c| c.entity == entity) {
            let far = self.dist_to_me(&self.cars[i]).map_or_else(|| "distance not known".to_owned(), |d| format!("{d:.0} m from you"));
            let c = &mut self.cars[i];
            if !c.spawned_here && c.local_id != 0 && c.role == Role::Control {
                // Your own car left your game (replaced, cleaned up): the next car you register
                // takes its local id, which tells the server.
                c.lost = true;
                self.free_local.push(c.local_id);
                self.forget.push(c.local_id);
                log = Some(format!("your car #{} is gone from your game ({far})", c.id));
            } else {
                let age_ms = now - c.spawned_ms;
                if !c.spawned_here || age_ms >= COPY_STABLE_MS {
                    c.vanished = 0;
                }
                c.vanished += 1;
                let wait = (VANISH_WAIT_MS * 2f64.powi(c.vanished.min(16) as i32 - 1)).min(VANISH_WAIT_MAX_MS);
                c.respawn_at_ms = now + wait;
                let what = if c.spawned_here { format!("its copy was {:.1} s old", age_ms.max(0.0) / 1000.0) } else { "not a copy".to_owned() };
                log = Some(format!(
                    "car #{} vanished from your game ({far}, {:?}, {what}, {} in a row): shown again in {:.0} s if within {COPY_SPAWN_M:.0} m",
                    c.id,
                    c.role,
                    c.vanished,
                    wait / 1000.0
                ));
                c.spawned_here = false;
            }
            c.entity = 0;
        }
        self.pending.retain(|p| p.entity != entity);
        self.log.extend(log);
    }

    /// Drops cars missing from the snapshots for [`CAR_TIMEOUT_MS`] (only counting time during
    /// which snapshots kept coming). Returns entities to remove.
    pub fn drop_missing(&mut self) -> Vec<u64> {
        let cutoff = self.newest_ms - CAR_TIMEOUT_MS;
        let mut destroy = Vec::new();
        let mut i = 0;
        while i < self.cars.len() {
            if self.cars[i].last_ms < cutoff {
                let c = self.cars.remove(i);
                self.log.push(format!("car #{} is gone (out of range or removed)", c.id));
                destroy.extend(self.release(&c));
            } else {
                i += 1;
            }
        }
        destroy
    }

    /// Every entity to remove when the session ends (copies and drawn cars; never the car the
    /// player sits in, nor their own cars).
    pub fn clear(&mut self) -> Vec<u64> {
        let cars = std::mem::take(&mut self.cars);
        let out = cars.iter().filter_map(|c| self.release(c)).collect();
        self.pending.clear();
        self.orphans.clear();
        out
    }

    /// What to draw now (estimated server time `clock_now`): every drawn car with a state. Only
    /// cars someone else simulates are drawn (never one you simulate, or whose wheel you took and
    /// asked the server for), so only those can be driven by their driver's controls.
    pub fn draws(&mut self, clock_now: f64) -> Vec<CarDraw> {
        self.cars
            .iter_mut()
            .filter(|c| c.role == Role::Draw)
            .filter_map(|c| {
                let sampled = c.track.sample(clock_now)?;
                let inputs = c.status.and_then(|s| s.inputs()).zip(c.track.newest_ms()).map(|(i, t)| (i, (clock_now - t).max(0.0)));
                let now = inputs.and_then(|_| c.track.now_target(clock_now, INPUTS_STALE_MS));
                Some(CarDraw { id: c.id, model: c.model, entity: c.entity, sampled, looks: c.looks.clone(), status: c.status, radio: c.radio, inputs, now })
            })
            .collect()
    }

    /// Sets the look of a car you report, and returns it when it is due to be sent (on a change,
    /// or once a second).
    pub fn looks_to_send(&mut self, vehicle_id: u16, read: Option<&VehLooks>, now_ms: f64) -> Option<VehLooks> {
        let c = self.cars.iter_mut().find(|c| c.id == vehicle_id)?;
        if let Some(l) = read {
            c.looks = Some(l.clone());
        }
        let l = c.looks.as_ref()?;
        let due = c.looks_sent.is_none_or(|(v, t)| v != l.version || now_ms - t >= 1000.0);
        if due {
            c.looks_sent = Some((l.version, now_ms));
            Some(l.clone())
        } else {
            None
        }
    }

    /// Updates a controlled car's sampled radio state and returns it when due to be sent:
    /// immediately on any state/station/track change or `> 1500 ms` track-time jump, otherwise
    /// every `2500 ms` while ON (`5000 ms` while OFF).
    pub fn radio_to_send(&mut self, vehicle_id: u16, read: Option<VehRadio>, now_ms: f64) -> Option<VehRadio> {
        let r = read?;
        let c = self.cars.iter_mut().find(|c| c.id == vehicle_id)?;
        c.radio = Some(r);
        let due = match c.radio_sent {
            None => true,
            Some((prev, prev_t)) => {
                let changed = r.enabled() != prev.enabled()
                    || r.station_hash != prev.station_hash
                    || r.has_track() != prev.has_track()
                    || r.track_sound_hash != prev.track_sound_hash
                    || r.track_list_hash != prev.track_list_hash;
                let elapsed_ms = (now_ms - prev_t).max(0.0);
                let time_jumped = r.has_track() && prev.has_track() && {
                    let expected = i64::from(prev.track_time_ms) + elapsed_ms.round() as i64;
                    (i64::from(r.track_time_ms) - expected).abs() > RADIO_TIME_JUMP_MS
                };
                let heartbeat = if r.enabled() { RADIO_HEARTBEAT_ON_MS } else { RADIO_HEARTBEAT_OFF_MS };
                changed || time_jumped || elapsed_ms >= heartbeat
            }
        };
        if due {
            c.radio_sent = Some((r, now_ms));
            Some(r)
        } else {
            None
        }
    }

    /// True if no two cars share an entity (the "never two copies" rule).
    pub fn entities_unique(&self) -> bool {
        let mut seen: Vec<u64> = self.cars.iter().map(|c| c.entity).filter(|&e| e != 0).collect();
        let n = seen.len();
        seen.sort_unstable();
        seen.dedup();
        seen.len() == n
            && !self.pending.iter().any(|p| self.cars.iter().any(|c| c.entity == p.entity))
            && {
                let mut ids: Vec<u16> = self.cars.iter().map(|c| c.id).collect();
                ids.sort_unstable();
                ids.dedup();
                ids.len() == self.cars.len()
            }
    }
}

// ---- Looks ----------------------------------------------------------------------------------
//
// A car's whole look lives in its mod component (docs/research/looks/NOTES.md, Q2): the kit, the
// factory preset, and the fitted parts, paint and livery included (each is the part fitted in its
// slot). The sender reads those and sends them; the copy gets the preset first, then the parts it
// lacks, then loses the parts the car does not have. hook.rs reads and calls the game; what to
// send and what to change is worked out here.

/// Slot of the primary paint.
pub const SLOT_PAINT_PRIMARY: u32 = 0xFDB5_08CB;
/// Slot of the secondary paint.
pub const SLOT_PAINT_SECONDARY: u32 = 0x9685_3611;
/// Slot of the tertiary paint.
pub const SLOT_PAINT_TERTIARY: u32 = 0x5A3D_8325;
/// Slot of the trim colour.
pub const SLOT_PAINT_TRIM: u32 = 0x32A8_7BF6;
/// Slot of the livery.
pub const SLOT_LIVERY: u32 = 0x805D_8F10;
/// The colour slots, sent first so a car with more parts than fit never loses its colours.
pub const COLOUR_SLOTS: [u32; 5] = [SLOT_PAINT_PRIMARY, SLOT_PAINT_SECONDARY, SLOT_PAINT_TERTIARY, SLOT_PAINT_TRIM, SLOT_LIVERY];

/// The parts as they are sent: no empty or repeated items, the colour slots first (in
/// [`COLOUR_SLOTS`] order), then the rest by slot and item (so the same car always gives the same
/// list, and the same version), at most [`VehLooks::MAX_MODS`].
pub fn order_parts(parts: impl IntoIterator<Item = (u32, u32)>) -> Vec<(u32, u32)> {
    let mut all: Vec<(u32, u32)> = Vec::new();
    for (slot, item) in parts {
        if item != 0 && !all.iter().any(|&(_, i)| i == item) {
            all.push((slot, item));
        }
    }
    let rank = |slot: u32| COLOUR_SLOTS.iter().position(|&s| s == slot).unwrap_or(COLOUR_SLOTS.len());
    all.sort_by_key(|&(slot, item)| (rank(slot), slot, item));
    all.truncate(VehLooks::MAX_MODS);
    all
}

/// A car's look as read from its mod component (`kit` `None` when it has none).
pub fn car_looks(kit: Option<VehKit>, parts: impl IntoIterator<Item = (u32, u32)>) -> VehLooks {
    let mods = order_parts(parts);
    let head = kit.map_or(0, |k| (u64::from(k.kit) << 32) | u64::from(k.preset));
    let version = gottwoapples_coop_proto::looks_version(
        std::iter::once(head).chain(mods.iter().map(|&(s, i)| (u64::from(s) << 32) | u64::from(i))),
    );
    // The livery travels as the part in its slot; the old livery byte is not sent.
    VehLooks { version, livery: -1, mods, kit }
}

/// The paint and livery items of a look, for the log: primary, secondary, tertiary, trim, livery
/// (0 = none sent).
pub fn colours_of(l: &VehLooks) -> [u32; 5] {
    COLOUR_SLOTS.map(|s| l.mods.iter().find(|&&(slot, _)| slot == s).map_or(0, |&(_, i)| i))
}

/// What to change on a copy so it looks like the car.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FitPlan {
    /// Preset to apply first (it sets the kit, so parts outside the copy's kit fit).
    pub preset: Option<u32>,
    /// Parts to fit (each replaces whatever is in its slot).
    pub add: Vec<u32>,
    /// Parts to take off: on the copy, not on the car, in a slot the car has nothing in.
    pub remove: Vec<u32>,
}

impl FitPlan {
    /// The copy has every part the car has, and no other.
    pub fn done(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty()
    }
}

/// What to do to a copy whose preset is `have_preset` and whose fitted parts are `have` (slot,
/// item), so it looks like `want`.
///
/// - The preset is applied only when parts differ (the same parts are the same look) and only a
///   look sent with its kit has one.
/// - Parts are taken off only when `want` is every part on the car
///   ([`VehLooks::parts_complete`]): an older build's list, or one cut short, only adds.
pub fn plan_fit(want: &VehLooks, have_preset: u32, have: &[(u32, u32)]) -> FitPlan {
    let mut add: Vec<u32> = Vec::new();
    for &(_, item) in &want.mods {
        if item != 0 && !have.iter().any(|&(_, i)| i == item) && !add.contains(&item) {
            add.push(item);
        }
    }
    let mut remove: Vec<u32> = Vec::new();
    if want.parts_complete() {
        for &(slot, item) in have {
            let car_has_it = want.mods.iter().any(|&(s, i)| i == item || (slot != 0 && s == slot));
            if item != 0 && !car_has_it && !remove.contains(&item) {
                remove.push(item);
            }
        }
    }
    let preset = match want.kit {
        Some(k) if k.preset != 0 && k.preset != have_preset && !(add.is_empty() && remove.is_empty()) => Some(k.preset),
        _ => None,
    };
    FitPlan { preset, add, remove }
}

// ---- Driving copies with their driver's own controls ------------------------------------------
//
// docs/research/carinput/NOTES.md: every car has a control-input component (steering, throttle,
// brake, handbrake, ... keyed by `joaat(name) << 32`) that whatever drives it writes and its
// physics reads. A copy of a car someone else drives gets their controls written into it every
// frame with the "forced" write flag (0x20000, which beats every other writer), so the game's own
// physics moves it like theirs; a light velocity correction keeps it on their track, and it is put
// there only past a few metres or after a jump. Writes last one frame, so they are made every
// frame, and once more with neutral values when the copy stops being driven (a component nobody
// writes to keeps its last values). Any key missing from rvas.json, or `[coop] car_inputs =
// false`, leaves a copy moved by velocity as before. hook.rs calls the game; what to write and when
// is worked out here.

/// The "forced" write flag: wins against every other writer of the key that frame (NOTES §4).
pub const CI_FORCED: u32 = 0x20000;
/// The keys written, by name and joaat hash, in [`input_values`] order.
pub const CI_KEYS: [(&str, u32); 4] = [("steering", 0x74D5_E091), ("throttle", 0xEA01_51DC), ("brake", 0x0E83_633C), ("handbrake", 0x281E_61A5)];

/// A key as the component takes it: the joaat hash in the high 32 bits.
pub fn ci_key64(hash: u32) -> u64 {
    u64::from(hash) << 32
}

/// Controls that came with a state older than this (ms of server time) are not used: the copy is
/// released and moved by velocity again, so a stalled connection never leaves it flooring it.
pub const INPUTS_STALE_MS: f64 = 500.0;
/// The correction leaves a copy to its wheels within this distance of its track (m) ...
pub const CORR_DEADBAND_M: f32 = 0.25;
/// ... when its velocity is also within this of the one wanted (m/s).
pub const CORR_DEADBAND_MPS: f32 = 0.75;
/// Share of the vertical error pulled at (the suspension does the rest).
pub const CORR_Z_SCALE: f32 = 0.5;
/// The copy's heading is set right only when further off than this (degrees): smaller errors are
/// the steering's to take out.
pub const YAW_FIX_DEG: f32 = 10.0;
/// Share of the way the heading is turned when it is set right.
pub const YAW_FIX_SHARE: f32 = 0.3;
/// Upside down (while the car is not) this long (ms): put where the car is.
pub const FLIPPED_SNAP_MS: f64 = 1000.0;
/// A value read back within this of what was written counts as written.
pub const READBACK_TOLERANCE: f32 = 0.01;
/// The want/got line is logged this often per copy (ms).
pub const INPUT_LOG_MS: f64 = 1000.0;

/// `[coop] car_inputs*`: whether copies are driven by their driver's controls, and how the
/// velocity correction pulls them onto their track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputTuning {
    /// `car_inputs`: drive copies with their driver's controls (off: moved by velocity as before).
    pub enabled: bool,
    /// `car_inputs_k`: m/s of correction per metre off the track.
    pub k: f32,
    /// `car_inputs_cap`: the most correction (m/s).
    pub cap_mps: f32,
    /// `car_inputs_blend`: share of the way from the copy's velocity to the wanted one set each
    /// frame (the wheels and engine do the rest).
    pub blend: f32,
    /// `car_inputs_snap`: put the copy on its track past this error (m).
    pub snap_m: f32,
    /// `car_inputs_native`: write through the script native's implementation
    /// (`veh_set_ci_float_h`, flags 0x20000 | 0x1000) instead of `veh_ci_store` (fallback 2).
    pub native: bool,
}

impl InputTuning {
    pub const DEFAULT: Self = Self { enabled: true, k: 1.5, cap_mps: 4.0, blend: 0.3, snap_m: 6.0, native: false };

    /// Every value in its range (out of range: the nearest end; not a number: the default).
    pub fn clamped(self) -> Self {
        let d = Self::DEFAULT;
        let f = |v: f32, lo: f32, hi: f32, def: f32| if v.is_finite() { v.clamp(lo, hi) } else { def };
        Self {
            k: f(self.k, 0.0, 10.0, d.k),
            cap_mps: f(self.cap_mps, 0.0, 30.0, d.cap_mps),
            blend: f(self.blend, 0.0, 1.0, d.blend),
            snap_m: f(self.snap_m, 1.0, 50.0, d.snap_m),
            ..self
        }
    }
}

impl Default for InputTuning {
    fn default() -> Self {
        Self::DEFAULT
    }
}

static INPUT_TUNING: Mutex<InputTuning> = Mutex::new(InputTuning::DEFAULT);

/// Sets the tuning (config load and Ctrl+F7 reload: takes effect on the next frame).
pub fn set_input_tuning(t: InputTuning) {
    *INPUT_TUNING.lock().unwrap_or_else(|e| e.into_inner()) = t.clamped();
}

/// The tuning in use.
pub fn input_tuning() -> InputTuning {
    *INPUT_TUNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why a copy is not (or no longer) driven by its driver's controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputsOff {
    /// `[coop] car_inputs = false`.
    TurnedOff,
    /// No way to write them: `veh_ci_store` (and `veh_set_ci_float_h`) missing from rvas.json.
    NoWriter,
    /// Its controller sends none: nobody at its wheel (they got out), or an older build.
    NoDriver,
    /// The newest controls are older than [`INPUTS_STALE_MS`] (the connection stalled).
    Stale,
    /// You sit at its wheel.
    YouDrive,
    /// Not drawn any more: you simulate it now (or asked for it), or it went out of range.
    NotDrawn,
    /// The copy is gone from the game.
    Removed,
}

impl InputsOff {
    /// What is written once when a copy stops being driven, so it does not keep the last
    /// controls (None: nothing, the copy is gone). A copy whose driver got out is parked as their
    /// game parks it, handbrake on; otherwise everything is let go.
    pub fn release_write(self) -> Option<VehInputs> {
        match self {
            Self::Removed => None,
            Self::NoDriver => Some(VehInputs { handbrake: true, ..VehInputs::NEUTRAL }),
            _ => Some(VehInputs::NEUTRAL),
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::TurnedOff => "car_inputs turned off",
            Self::NoWriter => "no way to write them",
            Self::NoDriver => "nobody at its wheel any more",
            Self::Stale => "their controls stopped coming",
            Self::YouDrive => "you are at its wheel",
            Self::NotDrawn => "not drawn any more (yours now, or out of range)",
            Self::Removed => "the copy is gone",
        }
    }
}

/// The controls to drive a drawn copy with this frame, or why not. `writer`: a way to write them
/// is in rvas.json; `inputs`: what came with its newest state and that state's age
/// ([`CarDraw::inputs`]); `you_drive`: the local player sits at its wheel. Cars you simulate are
/// never drawn ([`CarBook::draws`]), so never driven this way.
pub fn inputs_wanted(t: &InputTuning, writer: bool, inputs: Option<(VehInputs, f64)>, you_drive: bool) -> Result<VehInputs, InputsOff> {
    if !t.enabled {
        return Err(InputsOff::TurnedOff);
    }
    if !writer {
        return Err(InputsOff::NoWriter);
    }
    if you_drive {
        return Err(InputsOff::YouDrive);
    }
    let (i, age_ms) = inputs.ok_or(InputsOff::NoDriver)?;
    if !age_ms.is_finite() || age_ms > INPUTS_STALE_MS {
        return Err(InputsOff::Stale);
    }
    Ok(i.quantised())
}

/// The four values written, in [`CI_KEYS`] order (handbrake 1.0 on, 0.0 off).
pub fn input_values(i: &VehInputs) -> [f32; 4] {
    [i.steer, i.throttle, i.brake, if i.handbrake { 1.0 } else { 0.0 }]
}

/// What a copy does this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputStep {
    /// It starts being driven by its driver's controls: engine on, log, write these.
    Start(VehInputs),
    /// Write these, and correct its velocity.
    Drive(VehInputs),
    /// It stops: write this once (None: nothing, it is gone), log, then move it by velocity as
    /// before.
    Release(Option<VehInputs>, InputsOff),
    /// Moved by velocity as before.
    Off,
}

/// The ranges of the four keys on a copy ([`CI_KEYS`] order), as its key definitions say (the
/// store clamps every write to them): None until read.
pub type KeyRanges = [Option<(f32, f32)>; 4];

/// One copy's drive by its driver's controls, frame to frame.
#[derive(Clone, Debug, Default)]
pub struct InputDrive {
    on: bool,
    /// What was written last frame, compared with what the game reads back this frame.
    written: Option<[f32; 4]>,
    pub stats: InputStats,
    flipped_since: Option<f64>,
    /// The copy's position and time last frame, and its velocity measured from how it moves.
    motion: Option<([f32; 3], f64)>,
    vel: [f32; 3],
}

impl InputDrive {
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// Steps on with this frame's wish ([`inputs_wanted`]).
    pub fn step(&mut self, want: Result<VehInputs, InputsOff>) -> InputStep {
        match (want, self.on) {
            (Ok(i), false) => {
                *self = Self { on: true, ..Self::default() };
                InputStep::Start(i)
            }
            (Ok(i), true) => InputStep::Drive(i),
            (Err(why), true) => {
                self.on = false;
                self.written = None;
                self.flipped_since = None;
                self.motion = None;
                InputStep::Release(why.release_write(), why)
            }
            (Err(_), false) => InputStep::Off,
        }
    }

    /// The values written this frame (checked against the read-back next frame).
    pub fn wrote(&mut self, i: &VehInputs) {
        self.written = Some(input_values(i));
        self.stats.frames += 1;
        self.stats.w_frames += 1;
        self.stats.want = Some(input_values(i));
    }

    /// What the game reads back before this frame's write (None: could not read): the frame
    /// counts as won when every key holds what was written last frame, clamped to its range.
    pub fn check_readback(&mut self, got: Option<[f32; 4]>, ranges: &KeyRanges) {
        self.stats.got = got;
        let (Some(got), Some(want)) = (got, self.written) else { return };
        self.stats.checked += 1;
        self.stats.w_checked += 1;
        if readback_matches(&want, &got, ranges) {
            self.stats.won += 1;
            self.stats.w_won += 1;
        }
    }

    /// The copy's velocity from how it moved since last frame (smoothed over about 50 ms); None
    /// the first frame, or right after it was put somewhere.
    pub fn measure(&mut self, pos: [f32; 3], now_ms: f64) -> Option<[f32; 3]> {
        let out = match self.motion {
            Some((p, t)) if now_ms - t > 1.0 => {
                let dt = ((now_ms - t) / 1000.0) as f32;
                let k = (dt / 0.05).clamp(0.25, 1.0);
                for (i, v) in self.vel.iter_mut().enumerate() {
                    let m = ((pos[i] - p[i]) / dt).clamp(-150.0, 150.0);
                    *v += (m - *v) * k;
                }
                Some(self.vel)
            }
            Some(_) => return Some(self.vel),
            None => None,
        };
        self.motion = Some((pos, now_ms));
        out
    }

    /// It was put at `pos` moving at `vel`: measured from there on.
    pub fn moved_to(&mut self, pos: [f32; 3], vel: [f32; 3], now_ms: f64) {
        self.motion = Some((pos, now_ms));
        self.vel = vel;
    }

    /// Whether the copy has lain upside down (its up axis pointing down) while the car does not
    /// for [`FLIPPED_SNAP_MS`]: then it is put where the car is.
    pub fn flipped_too_long(&mut self, copy_up_z: f32, their_up_z: f32, now_ms: f64) -> bool {
        if copy_up_z < 0.0 && their_up_z > 0.3 {
            let since = *self.flipped_since.get_or_insert(now_ms);
            if now_ms - since >= FLIPPED_SNAP_MS {
                self.flipped_since = None;
                return true;
            }
        } else {
            self.flipped_since = None;
        }
        false
    }
}

/// Whether what was read back is what was written, each key clamped to its range first.
pub fn readback_matches(want: &[f32; 4], got: &[f32; 4], ranges: &KeyRanges) -> bool {
    want.iter().zip(got).zip(ranges).all(|((&w, &g), r)| {
        let w = r.map_or(w, |(lo, hi)| if lo <= hi { w.clamp(lo, hi) } else { w });
        (w - g).abs() <= READBACK_TOLERANCE
    })
}

/// What the velocity correction does to a copy this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Correction {
    /// Close enough and moving right: left to its wheels.
    Hold,
    /// Set this velocity.
    Velocity([f32; 3]),
    /// Put it on its track, moving at its velocity.
    Snap,
}

/// A [`Correction`] with how far off the copy was (m) and how much its velocity changes (m/s).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Corrected {
    pub action: Correction,
    pub err_m: f32,
    pub change_mps: f32,
}

fn len3(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// The correction for a copy driven by its driver's controls (NOTES §11.3): with `e` the error
/// from the copy to its track, the wanted velocity is theirs plus `k·e` (at most `cap_mps`, the
/// vertical part halved); it is set only when the copy is more than [`CORR_DEADBAND_M`] off or
/// moving more than [`CORR_DEADBAND_MPS`] wrong, and then only `blend` of the way from the copy's
/// own velocity, so the wheels and engine do most of the work. Past `snap_m`, after a jump in the
/// track (`jumped`), or with numbers that are not, it is put there.
pub fn correct(t: &InputTuning, target: [f32; 3], target_vel: [f32; 3], copy: [f32; 3], copy_vel: [f32; 3], jumped: bool) -> Corrected {
    let finite = target.iter().chain(&target_vel).chain(&copy).chain(&copy_vel).all(|v| v.is_finite());
    let e = [target[0] - copy[0], target[1] - copy[1], target[2] - copy[2]];
    let err_m = if finite { len3(e) } else { f32::INFINITY };
    if jumped || !finite || err_m > t.snap_m {
        return Corrected { action: Correction::Snap, err_m, change_mps: 0.0 };
    }
    let mut pull = [e[0] * t.k, e[1] * t.k, e[2] * t.k * CORR_Z_SCALE];
    let n = len3(pull);
    if n > t.cap_mps && n > 0.0 {
        pull = pull.map(|v| v * t.cap_mps / n);
    }
    let want = [target_vel[0] + pull[0], target_vel[1] + pull[1], target_vel[2] + pull[2]];
    let off = [want[0] - copy_vel[0], want[1] - copy_vel[1], want[2] - copy_vel[2]];
    if err_m <= CORR_DEADBAND_M && len3(off) <= CORR_DEADBAND_MPS {
        return Corrected { action: Correction::Hold, err_m, change_mps: 0.0 };
    }
    let step = off.map(|v| v * t.blend);
    let vel = [copy_vel[0] + step[0], copy_vel[1] + step[1], copy_vel[2] + step[2]];
    Corrected { action: Correction::Velocity(vel), err_m, change_mps: len3(step) }
}

/// What happened to a copy driven by its driver's controls: in all (for the release line) and
/// since the last want/got line (`w_*`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputStats {
    /// Frames written, frames whose read-back could be checked, and those that read back as
    /// written.
    pub frames: u32,
    pub checked: u32,
    pub won: u32,
    pub w_frames: u32,
    pub w_checked: u32,
    pub w_won: u32,
    /// Errors from the track (m): sum and largest, over `w_n` frames.
    pub w_err_sum: f32,
    pub w_err_max: f32,
    pub w_n: u32,
    /// Velocity changes made by the correction (m/s), over `w_corrected` frames.
    pub w_change_sum: f32,
    pub w_corrected: u32,
    /// Speeds of the copy and of the car (m/s), summed over `w_n` frames.
    pub w_speed_copy: f32,
    pub w_speed_theirs: f32,
    pub snaps: u32,
    pub w_snaps: u32,
    /// The last values written and read back ([`CI_KEYS`] order).
    pub want: Option<[f32; 4]>,
    pub got: Option<[f32; 4]>,
    /// When the last want/got line was logged (ms).
    pub logged_ms: Option<f64>,
}

impl InputStats {
    /// Adds a frame's correction.
    pub fn note(&mut self, c: &Corrected, speed_copy: f32, speed_theirs: f32) {
        if c.err_m.is_finite() {
            self.w_err_sum += c.err_m;
            self.w_err_max = self.w_err_max.max(c.err_m);
        }
        self.w_n += 1;
        self.w_speed_copy += speed_copy;
        self.w_speed_theirs += speed_theirs;
        match c.action {
            Correction::Velocity(_) => {
                self.w_change_sum += c.change_mps;
                self.w_corrected += 1;
            }
            Correction::Snap => {
                self.snaps += 1;
                self.w_snaps += 1;
            }
            Correction::Hold => {}
        }
    }

    /// The want/got line when one is due (every [`INPUT_LOG_MS`]), starting a new window.
    pub fn line_due(&mut self, id: u16, now_ms: f64) -> Option<String> {
        if self.logged_ms.is_some_and(|t| now_ms - t < INPUT_LOG_MS) {
            return None;
        }
        if self.logged_ms.is_none() {
            // The first second starts now.
            self.logged_ms = Some(now_ms);
            return None;
        }
        self.logged_ms = Some(now_ms);
        let line = self.line(id);
        *self = Self { frames: self.frames, checked: self.checked, won: self.won, snaps: self.snaps, logged_ms: self.logged_ms, ..Self::default() };
        Some(line)
    }

    /// `carinput: copy #{id} want/got steer {w}/{g} thr {w}/{g} brk {w}/{g} hb {w}/{g} (x100) won
    /// {n}/{m} frames, err {cm} cm (max {cm}), corr {cm/s} cm/s on {k} frames, speed
    /// {copy}/{theirs} cm/s, snaps {k}` (NOTES §12): the values ×100, the rest over the window.
    pub fn line(&self, id: u16) -> String {
        let x100 = |v: Option<f32>| v.map_or_else(|| "?".to_owned(), |v| format!("{:.0}", v * 100.0));
        let pair = |k: usize| format!("{}/{}", x100(self.want.map(|w| w[k])), x100(self.got.map(|g| g[k])));
        let n = self.w_n.max(1) as f32;
        let avg_change = if self.w_corrected > 0 { self.w_change_sum / self.w_corrected as f32 } else { 0.0 };
        format!(
            "carinput: copy #{id} want/got steer {} thr {} brk {} hb {} (x100) won {}/{} frames ({} written), err {:.0} cm (max {:.0}), corr {:.0} cm/s on {} frames, speed {:.0}/{:.0} cm/s, snaps {}",
            pair(0),
            pair(1),
            pair(2),
            pair(3),
            self.w_won,
            self.w_checked,
            self.w_frames,
            self.w_err_sum / n * 100.0,
            self.w_err_max * 100.0,
            avg_change * 100.0,
            self.w_corrected,
            self.w_speed_copy / n * 100.0,
            self.w_speed_theirs / n * 100.0,
            self.w_snaps
        )
    }

    /// `carinput: copy #{id} inputs released ({n} of {m} frames read back as written)` (NOTES §12).
    pub fn release_line(&self, id: u16, why: InputsOff) -> String {
        format!(
            "carinput: copy #{id} inputs released ({} of {} frames read back as written; {} written, {} snaps): {}",
            self.won,
            self.checked,
            self.frames,
            self.snaps,
            why.describe()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u16 = 1;
    const ANN: u16 = 2;
    const MODEL: u64 = 0xFA57;

    fn entry(id: u16, controller: u16, seq: u16, x: f32) -> VehicleEntry {
        VehicleEntry { id, controller, seq, state: VehicleState { model: MODEL, pos: [x, 0.0, 0.0], ..VehicleState::default() }, ext: Vec::new() }
    }

    /// Plays the hook's part: spawns what is wanted, binding it.
    fn spawn_wanted(book: &mut CarBook, next_entity: &mut u64) -> usize {
        let mut n = 0;
        for (id, model, _) in book.spawn_wants() {
            *next_entity += 0x100;
            assert!(book.bind_spawned(id, model, *next_entity));
            n += 1;
        }
        n
    }

    fn copies_of(book: &CarBook, id: u16) -> usize {
        book.cars.iter().filter(|c| c.id == id && c.entity != 0).count()
    }

    #[test]
    fn a_car_goes_from_drawn_to_yours_and_back_with_one_copy() {
        let mut book = CarBook::new(ME);
        let mut ent = 0xA000u64;
        // Ann drives car 5 near you: drawn, one copy spawned.
        assert!(book.on_snapshot(0.0, None, &[entry(5, ANN, 1, 0.0)]).is_empty());
        assert_eq!(book.car(5).unwrap().role, Role::Draw);
        assert_eq!(spawn_wanted(&mut book, &mut ent), 1);
        let copy = book.car(5).unwrap().entity;
        assert!(book.spawn_wants().is_empty());
        for t in 1..10u16 {
            book.on_snapshot(f64::from(t) * 50.0, None, &[entry(5, ANN, t + 1, f32::from(t))]);
            assert_eq!(book.local_tick(f64::from(t) * 50.0, None), 0);
        }
        assert_eq!(book.draws(400.0).len(), 1);
        assert!(book.reports().is_empty());

        // Ann gets out; you take the wheel of the copy: claiming, no longer drawn, reported.
        let seat = Some(LocalSeat { entity: copy, model: MODEL, driver: true });
        assert_eq!(book.local_tick(500.0, seat), 5);
        assert_eq!(book.car(5).unwrap().role, Role::Claiming);
        assert!(book.draws(500.0).is_empty());
        assert_eq!(book.reports(), vec![Report { vehicle_id: 5, local_id: 0, entity: copy }]);
        // The server hands it over.
        book.on_snapshot(550.0, None, &[entry(5, ME, 1, 10.0)]);
        assert_eq!(book.car(5).unwrap().role, Role::Control);
        assert_eq!(book.local_tick(550.0, seat), 5);
        assert_eq!(book.reports().len(), 1);
        assert!(book.spawn_wants().is_empty(), "no second copy of a car you simulate");
        assert_eq!(copies_of(&book, 5), 1);
        assert!(book.pending.is_empty(), "a car the server knows is never registered again");

        // You get out and walk away; the server gives it back to Ann: drawn again, same copy.
        book.local_tick(600.0, None);
        book.on_snapshot(600.0, None, &[entry(5, ME, 2, 10.0)]);
        assert_eq!(book.car(5).unwrap().role, Role::Control, "still yours while you are near");
        book.on_snapshot(650.0, None, &[entry(5, ANN, 40, 11.0)]);
        assert_eq!(book.car(5).unwrap().role, Role::Draw);
        assert_eq!(book.car(5).unwrap().entity, copy);
        assert!(book.reports().is_empty());
        assert!(book.spawn_wants().is_empty());
        assert_eq!(book.draws(700.0).len(), 1);
        assert!(book.entities_unique());
    }

    #[test]
    fn your_own_car_is_registered_once_and_never_copied() {
        let mut book = CarBook::new(ME);
        let mine = 0xB000u64;
        let seat = Some(LocalSeat { entity: mine, model: MODEL, driver: true });
        assert_eq!(book.local_tick(0.0, seat), 0);
        let r = book.reports();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].vehicle_id, 0);
        let local = r[0].local_id;
        assert_ne!(local, 0);
        // The snapshot with the new car comes before the assign: not spawned (it is yours).
        book.on_snapshot(50.0, None, &[entry(7, ME, 1, 0.0)]);
        assert!(book.spawn_wants().is_empty());
        book.local_tick(50.0, seat);
        assert_eq!(book.reports()[0].vehicle_id, 0, "still registering");
        // The answer.
        assert!(book.on_assign(local, 7).is_empty());
        assert_eq!(book.local_tick(100.0, seat), 7);
        let c = book.car(7).unwrap();
        assert_eq!((c.entity, c.role, c.spawned_here, c.local_id), (mine, Role::Control, false, local));
        assert_eq!(book.reports(), vec![Report { vehicle_id: 7, local_id: local, entity: mine }]);
        // A repeated answer changes nothing.
        assert!(book.on_assign(local, 7).is_empty());
        for t in 3..60 {
            book.on_snapshot(f64::from(t) * 50.0, None, &[entry(7, ME, t as u16, 0.0)]);
            book.local_tick(f64::from(t) * 50.0, seat);
            assert!(book.spawn_wants().is_empty());
        }
        assert_eq!(book.cars.len(), 1);
        assert!(book.entities_unique());
    }

    #[test]
    fn a_known_id_with_another_model_is_replaced() {
        let mut book = CarBook::new(ME);
        let mut ent = 0xC000u64;
        book.on_snapshot(0.0, None, &[entry(3, ANN, 1, 0.0)]);
        spawn_wanted(&mut book, &mut ent);
        let old = book.car(3).unwrap().entity;
        let mut other = entry(3, ANN, 9, 0.0);
        other.state.model = 0xBEEF;
        assert_eq!(book.on_snapshot(50.0, None, &[other.clone()]), vec![old]);
        assert_eq!(book.car(3).unwrap().model, 0xBEEF);
        assert_eq!(book.car(3).unwrap().entity, 0);
        assert_eq!(spawn_wanted(&mut book, &mut ent), 1);
        // A late snapshot about the old car changes nothing.
        assert!(book.on_snapshot(25.0, None, &[entry(3, ANN, 1, 0.0)]).is_empty());
        assert_eq!(book.car(3).unwrap().model, 0xBEEF);
        assert!(book.entities_unique());
    }

    #[test]
    fn reordered_and_repeated_car_states_are_ignored() {
        let mut book = CarBook::new(ME);
        book.on_snapshot(100.0, None, &[entry(4, ANN, 10, 10.0)]);
        book.on_snapshot(50.0, None, &[entry(4, ANN, 9, 9.0)]);
        book.on_snapshot(150.0, None, &[entry(4, ANN, 10, 99.0)]);
        assert_eq!(book.car(4).unwrap().track.latest().unwrap().pos[0], 10.0);
        // A new controller starts its own numbering: taken even though the seq is lower.
        book.on_snapshot(200.0, None, &[entry(4, 3, 1, 12.0)]);
        assert_eq!(book.car(4).unwrap().track.latest().unwrap().pos[0], 12.0);
        // A late snapshot does not hand the car back to the old controller.
        book.on_snapshot(120.0, None, &[entry(4, ANN, 11, 11.0)]);
        assert_eq!(book.car(4).unwrap().controller, 3);
    }

    #[test]
    fn a_turned_down_claim_goes_back_to_drawing() {
        let mut book = CarBook::new(ME);
        let mut ent = 0xD000u64;
        book.on_snapshot(0.0, None, &[entry(6, ANN, 1, 0.0)]);
        spawn_wanted(&mut book, &mut ent);
        let copy = book.car(6).unwrap().entity;
        let seat = Some(LocalSeat { entity: copy, model: MODEL, driver: true });
        book.local_tick(0.0, seat);
        assert_eq!(book.car(6).unwrap().role, Role::Claiming);
        for t in 1..40u16 {
            book.on_snapshot(f64::from(t) * 50.0, None, &[entry(6, ANN, t + 1, 0.0)]);
            book.local_tick(f64::from(t) * 50.0, seat);
        }
        assert_eq!(book.car(6).unwrap().role, Role::Draw, "Ann kept it");
        assert_eq!(copies_of(&book, 6), 1);
        // A passenger never claims.
        let mut b2 = CarBook::new(ME);
        b2.on_snapshot(0.0, None, &[entry(6, ANN, 1, 0.0)]);
        spawn_wanted(&mut b2, &mut ent);
        let e2 = b2.car(6).unwrap().entity;
        assert_eq!(b2.local_tick(0.0, Some(LocalSeat { entity: e2, model: MODEL, driver: false })), 6);
        assert_eq!(b2.car(6).unwrap().role, Role::Draw);
        assert!(b2.reports().is_empty());
    }

    #[test]
    fn cars_out_of_range_go_and_their_copies_are_removed() {
        let mut book = CarBook::new(ME);
        let mut ent = 0xE000u64;
        book.on_snapshot(0.0, None, &[entry(8, ANN, 1, 0.0), entry(9, ANN, 1, 5.0)]);
        spawn_wanted(&mut book, &mut ent);
        let e8 = book.car(8).unwrap().entity;
        // No snapshots at all for a while: nothing is dropped.
        assert!(book.drop_missing().is_empty());
        for t in 1..=25u16 {
            book.on_snapshot(f64::from(t) * 50.0, None, &[entry(9, ANN, t + 1, 5.0)]);
        }
        assert_eq!(book.drop_missing(), vec![e8]);
        assert!(book.car(8).is_none());
        assert!(book.car(9).is_some());
        // Leaving removes the rest, but never the car you sit in.
        let e9 = book.car(9).unwrap().entity;
        book.local_tick(1300.0, Some(LocalSeat { entity: e9, model: MODEL, driver: false }));
        assert!(book.clear().is_empty());
    }

    #[test]
    fn your_lost_car_hands_its_local_id_to_your_next_car() {
        let mut book = CarBook::new(ME);
        let (a, b) = (0xF000u64, 0xF100u64);
        book.local_tick(0.0, Some(LocalSeat { entity: a, model: MODEL, driver: true }));
        let la = book.reports()[0].local_id;
        book.on_assign(la, 11);
        book.on_snapshot(50.0, None, &[entry(11, ME, 1, 0.0)]);
        book.local_tick(60.0, None);
        // The game removed it (you spawned another): not respawned, not reported.
        book.entity_gone(a);
        assert!(book.car(11).unwrap().lost);
        assert!(book.spawn_wants().is_empty());
        assert!(book.reports().is_empty());
        assert_eq!(book.take_forget(), vec![la], "the client forgets the old answer");
        // Your next car registers with the same local id.
        book.local_tick(100.0, Some(LocalSeat { entity: b, model: MODEL, driver: true }));
        assert_eq!(book.reports(), vec![Report { vehicle_id: 0, local_id: la, entity: b }]);
        // Same model: the server says it is car 11 still, which moves to where your car is.
        book.on_assign(la, 11);
        let c = book.car(11).unwrap();
        assert_eq!((c.entity, c.lost, c.role), (b, false, Role::Control));
        assert!(book.entities_unique());
    }

    #[test]
    fn a_lost_registration_answer_finds_your_car_again() {
        let mut book = CarBook::new(ME);
        let mine = 0x1_2000u64;
        book.local_tick(0.0, Some(LocalSeat { entity: mine, model: MODEL, driver: true }));
        // You get out before any answer arrives, and every answer is lost.
        for t in 1..100u16 {
            book.local_tick(f64::from(t) * 50.0, None);
        }
        assert!(book.pending.is_empty());
        // The server lists the car as yours: it is your car, not a new copy.
        book.on_snapshot(5_000.0, None, &[entry(12, ME, 3, 0.0)]);
        assert_eq!(book.car(12).unwrap().entity, mine);
        for t in 101..200u16 {
            book.on_snapshot(f64::from(t) * 50.0, None, &[entry(12, ME, t, 0.0)]);
        }
        assert!(book.spawn_wants().is_empty());
        assert_eq!(book.reports().len(), 1);
    }

    #[test]
    fn a_car_handed_to_you_that_is_not_here_is_spawned_after_a_grace() {
        let mut book = CarBook::new(ME);
        book.on_snapshot(0.0, None, &[entry(13, ME, 1, 0.0)]);
        assert!(book.spawn_wants().is_empty());
        book.on_snapshot(REGISTER_GRACE_MS + 50.0, None, &[entry(13, ME, 2, 0.0)]);
        assert_eq!(book.spawn_wants().len(), 1);
        assert!(book.bind_spawned(13, MODEL, 0x9900));
        assert!(!book.bind_spawned(13, MODEL, 0x9A00), "a second copy is refused");
        assert_eq!(book.reports().len(), 1, "then simulated and reported");
    }

    #[test]
    fn copies_are_spawned_near_you_and_removed_far_away() {
        let mut book = CarBook::new(ME);
        let mut ent = 0x2_0000u64;
        book.set_local_pos([0.0, 0.0, 0.0]);
        // Two parked cars: one 120 m away, one 400 m away (in the server's 500 m, not in ours).
        book.on_snapshot(0.0, None, &[entry(20, ANN, 1, 400.0), entry(21, ANN, 1, 120.0)]);
        let wants: Vec<u16> = book.spawn_wants().iter().map(|w| w.0).collect();
        assert_eq!(wants, [21], "only the near one");
        assert_eq!(spawn_wanted(&mut book, &mut ent), 1);
        // You walk towards the far one: it comes within 150 m and is spawned, nearest first.
        book.set_local_pos([260.0, 0.0, 0.0]);
        assert_eq!(book.spawn_wants().iter().map(|w| w.0).collect::<Vec<_>>(), [20]);
        assert_eq!(spawn_wanted(&mut book, &mut ent), 1);
        // The near one is now 140 m behind you: kept (it goes beyond 250 m).
        assert!(book.drop_far().is_empty());
        book.set_local_pos([380.0, 0.0, 0.0]);
        let far = book.car(21).unwrap().entity;
        assert_eq!(book.drop_far(), vec![far]);
        assert_eq!(book.car(21).unwrap().entity, 0);
        assert!(book.take_log().iter().any(|l| l.contains("car #21 is 260 m from you: removing its copy")));
        assert!(book.spawn_wants().is_empty(), "not spawned again until you come back");
        // A car that drives off with you inside is never removed, however far it gets.
        let e20 = book.car(20).unwrap().entity;
        book.local_tick(100.0, Some(LocalSeat { entity: e20, model: MODEL, driver: false }));
        book.set_local_pos([5000.0, 0.0, 0.0]);
        assert!(book.drop_far().is_empty());
        assert_eq!(book.car(20).unwrap().entity, e20);
        // Your own car is never a copy and never removed for being far.
        let mut b2 = CarBook::new(ME);
        b2.local_tick(0.0, Some(LocalSeat { entity: 0xB0B0, model: MODEL, driver: true }));
        let l = b2.reports()[0].local_id;
        b2.on_assign(l, 22);
        b2.on_snapshot(50.0, None, &[entry(22, ANN, 1, 0.0)]);
        b2.local_tick(60.0, None);
        b2.set_local_pos([9000.0, 0.0, 0.0]);
        assert!(b2.drop_far().is_empty());
    }

    #[test]
    fn a_vanished_copy_waits_longer_each_time_and_the_car_you_sit_in_is_never_gone() {
        let mut book = CarBook::new(ME);
        let mut ent = 0x3_0000u64;
        book.set_local_pos([0.0, 0.0, 0.0]);
        let mut t = 0.0;
        let mut seq = 1u16;
        let mut snap = |book: &mut CarBook, t: f64| {
            seq += 1;
            book.on_snapshot(t, None, &[entry(30, ANN, seq, 100.0)]);
        };
        snap(&mut book, t);
        assert_eq!(spawn_wanted(&mut book, &mut ent), 1);
        // The game removes the copy at once, again and again: 2 s, 4 s, 8 s... up to 30 s between.
        let mut waits = Vec::new();
        for _ in 0..6 {
            let e = book.car(30).unwrap().entity;
            book.entity_gone(e);
            let since = t;
            loop {
                t += 50.0;
                snap(&mut book, t);
                if !book.spawn_wants().is_empty() {
                    break;
                }
            }
            waits.push(((t - since) / 1000.0).round() as u32);
            assert_eq!(spawn_wanted(&mut book, &mut ent), 1);
        }
        assert_eq!(waits, [2, 4, 8, 16, 30, 30]);
        let log = book.take_log();
        assert!(log.iter().any(|l| l.contains("car #30 vanished from your game (100 m from you, Draw, its copy was 0.0 s old, 1 in a row): shown again in 2 s")), "{log:?}");
        // A copy that lasted ends the run.
        t += COPY_STABLE_MS + 50.0;
        snap(&mut book, t);
        book.entity_gone(book.car(30).unwrap().entity);
        assert!(book.take_log().iter().any(|l| l.contains("1 in a row")));
        t += VANISH_WAIT_MS + 50.0;
        snap(&mut book, t);
        assert_eq!(spawn_wanted(&mut book, &mut ent), 1);

        // You ride in it: a check that says it is gone is wrong, and it stays (logged once in 10 s).
        let e = book.car(30).unwrap().entity;
        book.local_tick(t, Some(LocalSeat { entity: e, model: MODEL, driver: false }));
        for _ in 0..50 {
            book.entity_gone(e);
        }
        assert_eq!(book.car(30).unwrap().entity, e);
        assert_eq!(book.take_log().iter().filter(|l| l.contains("you sit in it: keeping it")).count(), 1);
        assert!(book.spawn_wants().is_empty());
        assert!(book.entities_unique());
    }

    const KIT: u32 = 0x4B17;
    const PRESET_RED: u32 = 0x9E51;
    const RED: u32 = 0x00EE_0001;
    const BLUE: u32 = 0x00EE_0002;
    const STRIPES: u32 = 0x00EE_0010;
    const SPOILER: u32 = 0x00EE_0020;
    const SLOT_SPOILER: u32 = 0x5B01;
    const SLOT_EXHAUST: u32 = 0x5B02;
    const EXHAUST: u32 = 0x00EE_0030;

    #[test]
    fn a_cars_look_sends_its_colours_first_in_a_stable_order() {
        let kit = Some(VehKit { kit: KIT, preset: PRESET_RED });
        // Read in whatever order the component lists them, with an empty slot and a repeat.
        let read = [(SLOT_SPOILER, SPOILER), (SLOT_LIVERY, STRIPES), (0x1, 0), (SLOT_PAINT_PRIMARY, RED), (SLOT_SPOILER, SPOILER)];
        let l = car_looks(kit, read);
        assert_eq!(l.mods, [(SLOT_PAINT_PRIMARY, RED), (SLOT_LIVERY, STRIPES), (SLOT_SPOILER, SPOILER)]);
        assert_eq!((l.kit, l.livery), (kit, -1), "the old livery byte is never sent");
        assert_eq!(colours_of(&l), [RED, 0, 0, 0, STRIPES]);
        // Same parts in another order: same look, same version. A change: a new version.
        let again = car_looks(kit, read.iter().rev().copied());
        assert_eq!(again, l);
        assert_ne!(car_looks(kit, [(SLOT_PAINT_PRIMARY, BLUE)]).version, car_looks(kit, [(SLOT_PAINT_PRIMARY, RED)]).version);
        assert_ne!(car_looks(Some(VehKit { kit: KIT, preset: 0 }), read).version, l.version, "the preset counts");
        // More parts than fit: the colours are kept, the last of the rest is cut.
        let many = (0..40u32).map(|i| (0x7000 + i, 0x8000 + i)).chain([(SLOT_PAINT_TRIM, 0xC0), (SLOT_PAINT_SECONDARY, 0xC1)]);
        let cut = car_looks(kit, many);
        assert_eq!(cut.mods.len(), VehLooks::MAX_MODS);
        assert_eq!(&cut.mods[..2], &[(SLOT_PAINT_SECONDARY, 0xC1), (SLOT_PAINT_TRIM, 0xC0)]);
        assert!(!cut.parts_complete());
        // The record a look makes reads back the same.
        assert_eq!(VehLooks::from_bytes(&l.to_bytes()), Some(l));
    }

    #[test]
    fn a_copy_gets_the_preset_then_the_parts_it_lacks_and_loses_the_others() {
        let want = car_looks(Some(VehKit { kit: KIT, preset: PRESET_RED }), [(SLOT_PAINT_PRIMARY, RED), (SLOT_SPOILER, SPOILER)]);
        // A fresh copy: another preset, blue paint, an exhaust the car does not have.
        let have = [(SLOT_PAINT_PRIMARY, BLUE), (SLOT_EXHAUST, EXHAUST)];
        let p = plan_fit(&want, 0x0123, &have);
        assert_eq!(p.preset, Some(PRESET_RED));
        assert_eq!(p.add, [RED, SPOILER]);
        // Blue goes when red is fitted in its slot; the exhaust has to be taken off.
        assert_eq!(p.remove, [EXHAUST]);
        assert!(!p.done());
        // After the preset: the copy has the preset's parts; only the difference is left.
        let p = plan_fit(&want, PRESET_RED, &[(SLOT_PAINT_PRIMARY, RED), (SLOT_EXHAUST, EXHAUST)]);
        assert_eq!(p, FitPlan { preset: None, add: vec![SPOILER], remove: vec![EXHAUST] });
        // Same parts: done, whatever the copy's preset says (the parts are the look).
        let p = plan_fit(&want, 0x0123, &[(SLOT_SPOILER, SPOILER), (SLOT_PAINT_PRIMARY, RED)]);
        assert!(p.done());
        assert_eq!(p.preset, None);
    }

    #[test]
    fn a_partial_or_old_look_only_adds_parts() {
        let have = [(SLOT_PAINT_PRIMARY, BLUE), (SLOT_EXHAUST, EXHAUST)];
        // From a build before the kit: no preset, nothing taken off.
        let old = VehLooks { version: 1, livery: 3, mods: vec![(SLOT_PAINT_PRIMARY, RED)], kit: None };
        assert_eq!(plan_fit(&old, 0, &have), FitPlan { preset: None, add: vec![RED], remove: vec![] });
        // Cut at MAX_MODS: the parts not sent may be on the car, so nothing is taken off.
        let full = car_looks(Some(VehKit { kit: KIT, preset: PRESET_RED }), (0..40u32).map(|i| (0x7000 + i, 0x8000 + i)));
        let p = plan_fit(&full, PRESET_RED, &have);
        assert!(p.remove.is_empty());
        assert_eq!(p.add.len(), VehLooks::MAX_MODS);
        // No preset on the car: none applied, parts still fitted and taken off.
        let plain = car_looks(Some(VehKit { kit: KIT, preset: 0 }), [(SLOT_PAINT_PRIMARY, RED)]);
        assert_eq!(plan_fit(&plain, PRESET_RED, &have), FitPlan { preset: None, add: vec![RED], remove: vec![EXHAUST] });
    }

    // ---- Driving copies with their driver's controls ----------------------------------------

    const DRIVING: VehInputs = VehInputs { steer: -0.42, throttle: 0.8, brake: 0.0, handbrake: false };

    /// A car state with its driver's controls in its status record (None: a status without them).
    fn entry_driven(id: u16, controller: u16, seq: u16, x: f32, inputs: Option<VehInputs>) -> VehicleEntry {
        let mut e = entry(id, controller, seq, x);
        e.state.vel = [20.0, 0.0, 0.0];
        let mut st = VehStatus { have: gottwoapples_coop_proto::vstat::ENGINE | gottwoapples_coop_proto::vstat::STEER, ..VehStatus::default() };
        if let Some(i) = inputs {
            st.set_inputs(i);
        }
        ext::push(&mut e.ext, ext::TAG_VEH_STATUS, &st.to_bytes());
        e
    }

    #[test]
    fn the_keys_are_the_joaat_of_their_names() {
        for (name, hash) in CI_KEYS {
            assert_eq!(crate::trainer::joaat32_lower(name), hash, "{name}");
        }
        assert_eq!(ci_key64(CI_KEYS[0].1), 0x74D5_E091_0000_0000);
        assert_eq!(ci_key64(CI_KEYS[2].1), 0x0E83_633C_0000_0000);
        assert_eq!(CI_FORCED, 0x20000);
        assert_eq!(input_values(&VehInputs { handbrake: true, ..DRIVING }), [-0.42, 0.8, 0.0, 1.0]);
    }

    #[test]
    fn only_a_car_someone_else_drives_is_driven_by_their_controls() {
        let t = InputTuning::DEFAULT;
        let mut book = CarBook::new(ME);
        let mut ent = 0x5_0000u64;
        book.on_snapshot(0.0, None, &[entry_driven(5, ANN, 1, 0.0, Some(DRIVING))]);
        spawn_wanted(&mut book, &mut ent);
        let copy = book.car(5).unwrap().entity;
        book.on_snapshot(50.0, None, &[entry_driven(5, ANN, 2, 1.0, Some(DRIVING))]);
        let d = &book.draws(80.0)[0];
        let (i, age) = d.inputs.unwrap();
        assert_eq!((i, age), (DRIVING.quantised(), 30.0));
        assert!(d.now.is_some(), "and where a copy driven by them should be");
        assert_eq!(inputs_wanted(&t, true, d.inputs, false), Ok(DRIVING.quantised()));
        // Off, or no way to write them, or you at its wheel this very frame: not driven.
        assert_eq!(inputs_wanted(&InputTuning { enabled: false, ..t }, true, d.inputs, false), Err(InputsOff::TurnedOff));
        assert_eq!(inputs_wanted(&t, false, d.inputs, false), Err(InputsOff::NoWriter));
        assert_eq!(inputs_wanted(&t, true, d.inputs, true), Err(InputsOff::YouDrive));
        // Old controls (a stalled connection): not used.
        let d = &book.draws(50.0 + INPUTS_STALE_MS + 1.0)[0];
        assert_eq!(inputs_wanted(&t, true, d.inputs, false), Err(InputsOff::Stale));
        // You ride along as a passenger: still theirs, still driven by their controls.
        book.local_tick(100.0, Some(LocalSeat { entity: copy, model: MODEL, driver: false }));
        book.on_snapshot(100.0, None, &[entry_driven(5, ANN, 3, 2.0, Some(DRIVING))]);
        assert_eq!(book.car(5).unwrap().role, Role::Draw);
        assert!(book.draws(110.0)[0].inputs.is_some());
        // They get out: the status comes without controls.
        book.on_snapshot(150.0, None, &[entry_driven(5, ANN, 4, 2.0, None)]);
        let d = &book.draws(160.0)[0];
        assert_eq!((d.inputs, d.now), (None, None));
        assert_eq!(inputs_wanted(&t, true, d.inputs, false), Err(InputsOff::NoDriver));
        // A build before the controls (no status record at all): the same.
        let mut old = entry(5, ANN, 5, 2.0);
        old.ext.clear();
        book.on_snapshot(200.0, None, &[old]);
        assert!(book.draws(210.0)[0].inputs.is_none());
        // You take the wheel: claiming, not drawn, never driven by someone else's controls; and
        // once the server hands it over it is yours.
        book.on_snapshot(250.0, None, &[entry_driven(5, ANN, 6, 2.0, Some(DRIVING))]);
        book.local_tick(260.0, Some(LocalSeat { entity: copy, model: MODEL, driver: true }));
        assert!(book.draws(270.0).is_empty());
        book.on_snapshot(300.0, None, &[entry_driven(5, ME, 1, 2.0, Some(DRIVING))]);
        assert_eq!(book.car(5).unwrap().role, Role::Control);
        assert!(book.draws(310.0).is_empty());
    }

    #[test]
    fn a_copy_is_released_once_with_neutral_controls() {
        let mut d = InputDrive::default();
        assert_eq!(d.step(Err(InputsOff::NoDriver)), InputStep::Off, "never driven: nothing to release");
        assert_eq!(d.step(Ok(DRIVING)), InputStep::Start(DRIVING));
        assert!(d.is_on());
        assert_eq!(d.step(Ok(DRIVING)), InputStep::Drive(DRIVING));
        // The driver gets out: parked like their game parks it, once.
        let parked = VehInputs { handbrake: true, ..VehInputs::NEUTRAL };
        assert_eq!(d.step(Err(InputsOff::NoDriver)), InputStep::Release(Some(parked), InputsOff::NoDriver));
        assert_eq!(d.step(Err(InputsOff::NoDriver)), InputStep::Off);
        assert!(!d.is_on());
        // Back at the wheel, then the copy goes from the game: nothing to write to.
        assert_eq!(d.step(Ok(DRIVING)), InputStep::Start(DRIVING));
        assert_eq!(d.step(Err(InputsOff::Removed)), InputStep::Release(None, InputsOff::Removed));
        // Every other end lets go of everything.
        for why in [InputsOff::TurnedOff, InputsOff::NoWriter, InputsOff::Stale, InputsOff::YouDrive, InputsOff::NotDrawn] {
            assert_eq!(d.step(Ok(DRIVING)), InputStep::Start(DRIVING));
            assert_eq!(d.step(Err(why)), InputStep::Release(Some(VehInputs::NEUTRAL), why), "{why:?}");
            assert!(!why.describe().is_empty());
        }
    }

    #[test]
    fn the_correction_pulls_by_velocity_caps_blends_and_snaps() {
        let t = InputTuning::DEFAULT;
        let v = [10.0, 0.0, 0.0];
        // On its track, moving right: left to its wheels.
        let c = correct(&t, [5.0, 0.0, 0.0], v, [5.1, 0.0, 0.0], [10.3, 0.0, 0.0], false);
        assert_eq!(c.action, Correction::Hold);
        assert!((c.err_m - 0.1).abs() < 1e-5);
        // 1 m behind: wanted 10 + 1.5 m/s, 30 % of the way from its own 10 m/s.
        let c = correct(&t, [5.0, 0.0, 0.0], v, [4.0, 0.0, 0.0], v, false);
        let Correction::Velocity(nv) = c.action else { panic!("{c:?}") };
        assert!((nv[0] - 10.45).abs() < 1e-4 && nv[1] == 0.0, "{nv:?}");
        assert!((c.change_mps - 0.45).abs() < 1e-4);
        // 3 m behind: the pull is capped at 4 m/s.
        let Correction::Velocity(nv) = correct(&t, [5.0, 0.0, 0.0], v, [2.0, 0.0, 0.0], v, false).action else { panic!() };
        assert!((nv[0] - (10.0 + 0.3 * 4.0)).abs() < 1e-4, "{nv:?}");
        // Vertical errors pull half as hard.
        let Correction::Velocity(nv) = correct(&t, [0.0, 0.0, 2.0], [0.0; 3], [0.0; 3], [0.0; 3], false).action else { panic!() };
        assert!((nv[2] - 0.3 * 1.5).abs() < 1e-4, "{nv:?}");
        // In place but moving wrong (it drives slower than they do): its velocity is set.
        assert!(matches!(correct(&t, [0.0; 3], v, [0.1, 0.0, 0.0], [8.0, 0.0, 0.0], false).action, Correction::Velocity(_)));
        // Past 6 m, after a jump, or nonsense: put there.
        assert_eq!(correct(&t, [6.5, 0.0, 0.0], v, [0.0; 3], v, false).action, Correction::Snap);
        assert_eq!(correct(&t, [0.0; 3], v, [0.0; 3], v, true).action, Correction::Snap);
        assert_eq!(correct(&t, [f32::NAN, 0.0, 0.0], v, [0.0; 3], v, false).action, Correction::Snap);
        // Tuned: a wider snap keeps it driving.
        assert!(matches!(correct(&InputTuning { snap_m: 8.0, ..t }, [6.5, 0.0, 0.0], v, [0.0; 3], v, false).action, Correction::Velocity(_)));
    }

    #[test]
    fn a_copy_left_behind_catches_up_smoothly() {
        // A copy whose wheels hold whatever velocity it is given, starting 3 m behind and 2 m/s
        // slow, frames of 16 ms: it closes on the car without overshooting or jumping.
        let t = InputTuning::DEFAULT;
        let (vel, dt) = ([15.0f32, 0.0, 0.0], 0.016f32);
        let (mut target, mut copy, mut cv) = ([0.0f32, 0.0, 0.0], [-3.0f32, 0.0, 0.0], [13.0f32, 0.0, 0.0]);
        let mut errs = Vec::new();
        for _ in 0..400 {
            let c = correct(&t, target, vel, copy, cv, false);
            assert_ne!(c.action, Correction::Snap);
            if let Correction::Velocity(v) = c.action {
                assert!((v[0] - cv[0]).abs() <= 0.3 * (4.0 + 2.0) + 1e-3, "a gentle change: {} -> {}", cv[0], v[0]);
                cv = v;
            }
            copy = std::array::from_fn(|i| copy[i] + cv[i] * dt);
            target = std::array::from_fn(|i| target[i] + vel[i] * dt);
            errs.push(target[0] - copy[0]);
        }
        assert!(errs[300..].iter().all(|e| e.abs() < CORR_DEADBAND_M + 0.05), "{:?}", &errs[300..]);
        assert!(errs.iter().all(|&e| e > -0.5), "no big overshoot: {:?}", errs.iter().copied().fold(f32::MAX, f32::min));
    }

    #[test]
    fn readback_counts_the_frames_that_held_what_was_written() {
        let mut d = InputDrive::default();
        d.step(Ok(DRIVING));
        let none: KeyRanges = [None; 4];
        // Nothing written yet: nothing to check.
        d.check_readback(Some(input_values(&DRIVING)), &none);
        assert_eq!((d.stats.checked, d.stats.won), (0, 0));
        d.wrote(&DRIVING);
        d.check_readback(Some(input_values(&DRIVING)), &none);
        d.wrote(&DRIVING);
        // Another writer won (or the key is off): read back as its default.
        d.check_readback(Some([0.0, 0.0, 0.0, 0.0]), &none);
        d.wrote(&DRIVING);
        // Could not read: not counted.
        d.check_readback(None, &none);
        assert_eq!((d.stats.frames, d.stats.checked, d.stats.won), (3, 2, 1));
        // A throttle beyond the car's range is clamped by the game: still written as asked.
        let reverse = VehInputs { throttle: -0.5, ..DRIVING };
        let ranges: KeyRanges = [Some((-1.0, 1.0)), Some((0.0, 1.0)), Some((0.0, 1.0)), Some((0.0, 1.0))];
        assert!(readback_matches(&input_values(&reverse), &[-0.42, 0.0, 0.0, 0.0], &ranges));
        assert!(!readback_matches(&input_values(&reverse), &[-0.42, 0.0, 0.0, 0.0], &none));
        assert!(readback_matches(&[0.5; 4], &[0.505, 0.495, 0.5, 0.5], &none), "within 0.01");
    }

    #[test]
    fn the_carinput_lines_read_as_the_notes_say() {
        let mut d = InputDrive::default();
        d.step(Ok(DRIVING));
        assert_eq!(d.stats.line_due(5, 0.0), None, "the first second starts");
        d.wrote(&DRIVING);
        d.check_readback(Some(input_values(&DRIVING)), &[None; 4]);
        let c = correct(&InputTuning::DEFAULT, [1.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.6, 0.0, 0.0], [10.0, 0.0, 0.0], false);
        d.stats.note(&c, 10.0, 10.2);
        assert_eq!(d.stats.line_due(5, 500.0), None, "once a second");
        let line = d.stats.line_due(5, 1000.0).unwrap();
        assert!(line.starts_with("carinput: copy #5 want/got steer -42/-42 thr 80/80 brk 0/0 hb 0/0 (x100) won 1/1 frames (1 written), err 40 cm (max 40), corr 18 cm/s on 1 frames, speed 1000/1020 cm/s, snaps 0"), "{line}");
        // A new window, the totals kept for the release line.
        assert_eq!((d.stats.w_frames, d.stats.w_n, d.stats.frames, d.stats.won), (0, 0, 1, 1));
        let r = d.stats.release_line(5, InputsOff::NoDriver);
        assert!(r.starts_with("carinput: copy #5 inputs released (1 of 1 frames read back as written"), "{r}");
        assert!(r.ends_with("nobody at its wheel any more"), "{r}");
        // A read-back not available: shown as '?'.
        let s = InputStats { want: Some([0.0; 4]), ..InputStats::default() };
        assert!(s.line(2).contains("steer 0/? thr 0/?"), "{}", s.line(2));
    }

    #[test]
    fn a_copy_upside_down_for_a_second_is_put_right_and_its_speed_is_measured() {
        let mut d = InputDrive::default();
        assert!(!d.flipped_too_long(-0.9, 0.95, 0.0));
        assert!(!d.flipped_too_long(-0.9, 0.95, 900.0));
        assert!(d.flipped_too_long(-0.9, 0.95, 1000.0));
        assert!(!d.flipped_too_long(-0.9, 0.95, 1100.0), "the clock starts again");
        // The car is upside down too (it rolled at theirs): left alone.
        assert!(!d.flipped_too_long(-0.9, -0.9, 5000.0));
        // Speed from how it moves: none the first frame, then about right.
        assert_eq!(d.measure([0.0; 3], 0.0), None);
        let mut v = [0.0; 3];
        for f in 1..20 {
            v = d.measure([0.16 * f as f32, 0.0, 0.0], 16.0 * f64::from(f)).unwrap();
        }
        assert!((v[0] - 10.0).abs() < 0.05, "{v:?}");
        // Put somewhere: measured from there, at the speed it was given.
        d.moved_to([100.0, 0.0, 0.0], [3.0, 0.0, 0.0], 400.0);
        let v = d.measure([100.048, 0.0, 0.0], 416.0).unwrap();
        assert!((v[0] - 3.0).abs() < 0.01, "{v:?}");
    }

    #[test]
    fn input_tuning_is_kept_in_range() {
        let t = InputTuning { enabled: false, k: 99.0, cap_mps: -1.0, blend: f32::NAN, snap_m: 0.1, native: true }.clamped();
        assert_eq!(t, InputTuning { enabled: false, k: 10.0, cap_mps: 0.0, blend: 0.3, snap_m: 1.0, native: true });
        assert_eq!(InputTuning::default(), InputTuning::DEFAULT);
        set_input_tuning(InputTuning { k: 50.0, ..InputTuning::DEFAULT });
        assert_eq!(input_tuning().k, 10.0);
        set_input_tuning(InputTuning::DEFAULT);
    }

    #[test]
    fn radio_send_scheduler_emits_on_change_time_jump_and_heartbeat() {
        use gottwoapples_coop_proto::{RADIO_ENABLED, RADIO_HAS_TRACK, VehRadio};
        let mut book = CarBook::new(1);
        let entry = VehicleEntry {
            id: 7,
            controller: 1,
            seq: 1,
            state: VehicleState { model: 0xAA, ..VehicleState::default() },
            ext: Vec::new(),
        };
        book.on_snapshot(1000.0, Some(1000.0), &[entry]);

        let on_song = |time_ms: u32, sent_ms: u32| VehRadio {
            flags: RADIO_ENABLED | RADIO_HAS_TRACK,
            station_hash: 0x1111,
            track_list_hash: 0x2222,
            track_sound_hash: 0x3333,
            track_time_ms: time_ms,
            sent_server_ms: sent_ms,
        };

        // First read sends immediately.
        let r0 = on_song(10_000, 1000);
        assert_eq!(book.radio_to_send(7, Some(r0), 1000.0), Some(r0));
        // Normal playback advancement within heartbeat: suppressed.
        assert_eq!(book.radio_to_send(7, Some(on_song(11_000, 2000)), 2000.0), None);
        assert_eq!(book.radio_to_send(7, Some(on_song(12_400, 3400)), 3400.0), None);
        // Periodic ON heartbeat at 2500 ms.
        let r_hb = on_song(12_500, 3500);
        assert_eq!(book.radio_to_send(7, Some(r_hb), 3500.0), Some(r_hb));
        // Song time jump > 1500 ms triggers immediate send.
        let r_jump = on_song(16_000, 4000);
        assert_eq!(book.radio_to_send(7, Some(r_jump), 4000.0), Some(r_jump));
        // Station change triggers immediate send.
        let r_st = VehRadio { station_hash: 0x9999, ..r_jump };
        assert_eq!(book.radio_to_send(7, Some(r_st), 4100.0), Some(r_st));
        // Track change triggers immediate send.
        let r_trk = VehRadio { track_sound_hash: 0x4444, ..r_st };
        assert_eq!(book.radio_to_send(7, Some(r_trk), 4200.0), Some(r_trk));
        // Power off triggers immediate send, then waits 5000 ms for OFF heartbeat.
        let r_off = VehRadio { flags: 0, station_hash: 0, ..VehRadio::default() };
        assert_eq!(book.radio_to_send(7, Some(r_off), 4300.0), Some(r_off));
        assert_eq!(book.radio_to_send(7, Some(r_off), 8000.0), None);
        assert_eq!(book.radio_to_send(7, Some(r_off), 9300.0), Some(r_off));
    }

    #[test]
    fn car_book_receives_veh_radio_from_snapshot_for_drawn_cars() {
        use gottwoapples_coop_proto::{RADIO_ENABLED, RADIO_HAS_TRACK, VehRadio};
        let mut book = CarBook::new(1);
        let rad = VehRadio {
            flags: RADIO_ENABLED | RADIO_HAS_TRACK,
            station_hash: 0xABCD,
            track_list_hash: 0x1234,
            track_sound_hash: 0x5678,
            track_time_ms: 33_000,
            sent_server_ms: 500,
        };
        let mut ext_bytes = Vec::new();
        ext::push(&mut ext_bytes, ext::TAG_VEH_RADIO, &rad.to_bytes());
        let entry = VehicleEntry {
            id: 4,
            controller: 2,
            seq: 1,
            state: VehicleState { model: 0xBB, ..VehicleState::default() },
            ext: ext_bytes,
        };
        book.on_snapshot(500.0, Some(500.0), &[entry]);
        assert!(book.bind_spawned(4, 0xBB, 0x20000));
        let draws = book.draws(500.0);
        assert_eq!(draws.len(), 1);
        assert_eq!(draws[0].radio, Some(rad));
    }
}
