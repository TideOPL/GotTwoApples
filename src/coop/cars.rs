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

use tides_coop_proto::{VehKit, VehLooks, VehStatus, VehicleEntry, VehicleState, ext, seq_newer};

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
                c.controller = e.controller;
                if ours {
                    c.role = Role::Control;
                    c.claim_since = None;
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

    /// What to draw now (estimated server time `clock_now`): every drawn car with a state.
    pub fn draws(&mut self, clock_now: f64) -> Vec<CarDraw> {
        self.cars
            .iter_mut()
            .filter(|c| c.role == Role::Draw)
            .filter_map(|c| {
                let sampled = c.track.sample(clock_now)?;
                Some(CarDraw { id: c.id, model: c.model, entity: c.entity, sampled, looks: c.looks.clone(), status: c.status })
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
    let version = tides_coop_proto::looks_version(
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
}
