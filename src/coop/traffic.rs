//! Shared traffic, this game's side (the rules are in `tides_coop_proto`'s docs, "Traffic").
//!
//! The server says what this player is ([`TrafficRole`]):
//! - **solo**: its own traffic, nothing to do;
//! - **owner**: its own traffic, reported 10 times a second (pedestrians 5) for its followers;
//! - **follower**: its own traffic is hidden (`hook.rs` holds the population at 0 and removes
//!   what is left) and copies of the owner's are shown, moved from the owner's lists the way
//!   other players' cars are ([`Track`]).
//!
//! A follower that stops following (it became owner, or left the group) keeps its copies as its
//! own traffic ("adopted"): nothing vanishes in front of anyone. As owner it reports them with the
//! ids it was shown ([`tflag::ADOPTED`]), so the server keeps those ids and the other followers'
//! copies stay where they are. A copy the player gets into at the wheel leaves the traffic and
//! becomes the player's car ([`TrafficLink`] on its registration); a traffic car someone else got
//! into becomes that player's co-op car (its copy, or the owner's own car, is reused for it).
//!
//! Nothing here touches the game: `hook.rs` reads and moves the entities.

use std::time::{Duration, Instant};

use tides_coop_proto::traffic::{MAX_CARS, MAX_PEDS, nearest_first, tflag};
use tides_coop_proto::{PlayerState, RoleKind, TrafficCar, TrafficLink, TrafficMsg, TrafficPed, TrafficRole, VehicleState, seq_newer};

use super::interp::{Sampled, Track};

/// How often an owner reads and reports its traffic (pedestrians every other time).
pub const REPORT_EVERY: Duration = Duration::from_millis(100);
/// Pedestrian copies spawned per tick at most (cars spawn one at a time anyway).
pub const PED_SPAWNS_PER_TICK: usize = 2;
/// How far an owner looks for its traffic (m from itself; followers are within 120 m).
pub const SCAN_RADIUS_M: f32 = 220.0;
/// A follower removes its own leftover traffic within this distance, this many per tick, twice a
/// second (drivers before their cars: the game deletes through a ring buffer that can overflow).
pub const SWEEP_RADIUS_M: f32 = 150.0;
pub const SWEEP_PER_TICK: usize = 8;
pub const SWEEP_EVERY: Duration = Duration::from_millis(500);
/// Right after it starts following, a player sweeps every tick this long: its own traffic goes
/// while the copies come, so the street never shows both.
pub const SWEEP_FAST_FOR: Duration = Duration::from_secs(3);
/// A car copy that left the owner's list waits this long (server ms) before it is removed: a
/// traffic car someone got into leaves the list as it becomes a co-op car, which reuses the copy.
const LEAVING_GRACE_MS: f64 = 1000.0;
/// Taken-over entities further than this from the player are removed (the game will not: they
/// were spawned as copies).
pub const ADOPTED_DROP_M: f32 = 200.0;
/// A copy that vanished from the game is spawned again after this long at the earliest.
const RESPAWN_AFTER_MS: f64 = 2000.0;
/// Copies the player got into, remembered for the registration's link this long.
const RELEASED_KEEP: Duration = Duration::from_secs(10);

/// A copy of one of the owner's cars.
#[derive(Clone, Debug)]
pub struct CarCopy {
    pub id: u16,
    pub model: u64,
    pub flags: u8,
    /// The model of the owner's driver (0 = none).
    pub driver_model: u64,
    pub track: Track<VehicleState>,
    /// The car in this game (0 = not spawned yet), and its cosmetic driver (0 = none yet).
    pub entity: u64,
    pub driver: u64,
    respawn_at_ms: f64,
}

/// A copy of one of the owner's pedestrians.
#[derive(Clone, Debug)]
pub struct PedCopy {
    pub id: u16,
    pub model: u64,
    pub flags: u8,
    pub track: Track<PlayerState>,
    pub entity: u64,
    respawn_at_ms: f64,
}

/// A former copy that is this game's own traffic now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Adopted {
    pub entity: u64,
    /// Its driver (cars), 0 = none.
    pub driver: u64,
    /// The server id it was shown with (its report key now, flagged adopted).
    pub id: u16,
    pub car: bool,
}

/// One of this game's cars, as `hook.rs` read it for the owner's report.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeenCar {
    pub entity: u64,
    pub model: u64,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    pub steering: i8,
    /// [`tflag`] bits (parked, has a driver, ...).
    pub flags: u8,
    pub driver_model: u64,
}

/// One of this game's pedestrians, as `hook.rs` read it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeenPed {
    pub entity: u64,
    pub model: u64,
    pub pos: [f32; 3],
    pub heading: f32,
    pub vel: [f32; 2],
    pub flags: u8,
}

/// A car copy to move this frame.
#[derive(Clone, Debug)]
pub struct CarDraw {
    pub id: u16,
    pub entity: u64,
    pub driver: u64,
    pub flags: u8,
    pub sampled: Sampled<VehicleState>,
}

/// A pedestrian copy to move this frame.
#[derive(Clone, Debug)]
pub struct PedDraw {
    pub id: u16,
    pub entity: u64,
    pub sampled: Sampled<PlayerState>,
}

/// A copy to spawn: car (`rot`) or pedestrian (`heading`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spawn {
    pub id: u16,
    pub model: u64,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub heading: f32,
}

/// What a role change means for the game.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoleChange {
    /// Entities to remove (taken-over traffic of a player who now follows someone).
    pub destroy: Vec<u64>,
    /// Copies that are this game's own traffic from now on: give them their own life back.
    pub adopt: Vec<Adopted>,
}

fn car_state(c: &TrafficCar) -> VehicleState {
    VehicleState { model: c.model, pos: c.pos, rot: c.rot, vel: c.vel, health: 1000, steering: c.steering, flags: 0 }
}

fn ped_state(p: &TrafficPed) -> PlayerState {
    PlayerState { pos: p.pos, vel: [p.vel[0], p.vel[1], 0.0], heading_deg: p.heading, ped_model: p.model, ..PlayerState::default() }
}

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

/// This game's side of shared traffic.
#[derive(Debug, Default)]
pub struct TrafficBook {
    pub role: TrafficRole,
    /// The owner whose copies are shown, and the seqs of the lists taken in.
    shown_owner: u16,
    car_seq: Option<u16>,
    ped_seq: Option<u16>,
    pub cars: Vec<CarCopy>,
    pub peds: Vec<PedCopy>,
    pub adopted: Vec<Adopted>,
    /// Report keys of this game's own traffic (entity, key).
    keys: Vec<(u64, u16)>,
    next_key: u16,
    /// Copies the player got into at the wheel: (entity, id, when).
    released: Vec<(u64, u16, Instant)>,
    last_report: Option<Instant>,
    reports: u64,
    last_sweep: Option<Instant>,
    /// When this player started following (fast sweeps first).
    follower_since: Option<Instant>,
    /// Car copies that left the owner's list, removed at the server time given.
    leaving: Vec<(CarCopy, f64)>,
    newest_ms: f64,
    log: Vec<String>,
    /// Lists taken in, and reports sent (for the status line).
    pub lists_in: u64,
    pub reports_out: u64,
}

impl TrafficBook {
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    pub fn is_follower(&self) -> bool {
        self.role.role == RoleKind::Follower
    }

    /// A role from the server.
    pub fn on_role(&mut self, r: TrafficRole) -> RoleChange {
        let mut ch = RoleChange::default();
        let was = self.role.role;
        let (now, owner) = (r.role, r.owner);
        if was == RoleKind::Follower && now != RoleKind::Follower {
            // The copies become this game's own traffic.
            for c in self.cars.drain(..) {
                if c.entity != 0 {
                    ch.adopt.push(Adopted { entity: c.entity, driver: c.driver, id: c.id, car: true });
                } else if c.driver != 0 {
                    ch.destroy.push(c.driver);
                }
            }
            for p in self.peds.drain(..) {
                if p.entity != 0 {
                    ch.adopt.push(Adopted { entity: p.entity, driver: 0, id: p.id, car: false });
                }
            }
            self.adopted.extend(ch.adopt.iter().copied());
            for (c, _) in self.leaving.drain(..) {
                ch.destroy.extend([c.driver, c.entity].into_iter().filter(|&e| e != 0));
            }
            self.follower_since = None;
            self.shown_owner = 0;
            self.car_seq = None;
            self.ped_seq = None;
        }
        if now == RoleKind::Follower && was != RoleKind::Follower {
            // Our own traffic is hidden from now on: what we took over goes with it.
            for a in self.adopted.drain(..) {
                if a.driver != 0 {
                    ch.destroy.push(a.driver);
                }
                ch.destroy.push(a.entity);
            }
            self.keys.clear();
            self.follower_since = Some(Instant::now());
        }
        if (was, self.role.owner) != (now, owner) {
            let what = match now {
                RoleKind::Solo => "you keep your own traffic (nobody sharing near you)".to_owned(),
                RoleKind::Owner => format!("you own the traffic here: your cars and people are shown to {} more player(s)", r.members.len()),
                RoleKind::Follower => format!("you show player #{owner}'s traffic here (yours is hidden)"),
            };
            let adopted = if ch.adopt.is_empty() { String::new() } else { format!("; kept {} copies as your own traffic", ch.adopt.len()) };
            self.log.push(format!("traffic: {what}{adopted}"));
        }
        if now != RoleKind::Owner {
            self.last_report = None;
        }
        self.role = r;
        ch
    }

    /// An owner's list. Returns entities to remove (copies no longer in it). Lists of anyone but
    /// our current owner are ignored, so the old copies stay until the new owner's first list.
    pub fn on_msg(&mut self, m: &TrafficMsg, server_ms: f64, clock_now: Option<f64>) -> Vec<u64> {
        let mut destroy = Vec::new();
        if self.role.role != RoleKind::Follower || m.owner != self.role.owner {
            return destroy;
        }
        self.newest_ms = self.newest_ms.max(server_ms);
        if m.owner != self.shown_owner {
            self.log.push(format!(
                "traffic: showing player #{}'s traffic ({} cars, {} people in the first list)",
                m.owner,
                m.cars.len(),
                m.peds.as_ref().map_or(0, Vec::len)
            ));
            self.shown_owner = m.owner;
            self.car_seq = None;
            self.ped_seq = None;
        }
        self.lists_in += 1;
        let now_ms = self.newest_ms;
        for (c, _) in self.leaving.extract_if(.., |(_, until)| *until <= now_ms) {
            destroy.extend([c.driver, c.entity].into_iter().filter(|&e| e != 0));
        }
        if self.car_seq.is_none_or(|last| !seq_newer(last, m.seq)) {
            self.car_seq = Some(m.seq);
            let keep = |c: &CarCopy| m.cars.iter().any(|n| n.id == c.id && n.model == c.model);
            let until = self.newest_ms + LEAVING_GRACE_MS;
            for c in self.cars.iter().filter(|c| !keep(c)) {
                if c.entity != 0 {
                    self.leaving.push((c.clone(), until));
                } else if c.driver != 0 {
                    destroy.push(c.driver);
                }
            }
            self.cars.retain(keep);
            for n in &m.cars {
                let st = car_state(n);
                match self.cars.iter_mut().find(|c| c.id == n.id) {
                    Some(c) => {
                        c.flags = n.flags;
                        c.driver_model = n.driver_model;
                        c.track.push(server_ms, st, clock_now);
                    }
                    None => {
                        if let Some(i) = self.leaving.iter().position(|(c, _)| c.id == n.id && c.model == n.model) {
                            let (mut c, _) = self.leaving.remove(i);
                            c.flags = n.flags;
                            c.track.push(server_ms, st, clock_now);
                            self.cars.push(c);
                            continue;
                        }
                        let mut track = Track::default();
                        track.push(server_ms, st, clock_now);
                        self.cars.push(CarCopy {
                            id: n.id,
                            model: n.model,
                            flags: n.flags,
                            driver_model: n.driver_model,
                            track,
                            entity: 0,
                            driver: 0,
                            respawn_at_ms: f64::MIN,
                        });
                    }
                }
            }
        }
        if let Some(peds) = &m.peds
            && self.ped_seq.is_none_or(|last| !seq_newer(last, m.seq))
        {
            self.ped_seq = Some(m.seq);
            let keep = |p: &PedCopy| peds.iter().any(|n| n.id == p.id && n.model == p.model);
            destroy.extend(self.peds.iter().filter(|p| !keep(p) && p.entity != 0).map(|p| p.entity));
            self.peds.retain(keep);
            for n in peds {
                let st = ped_state(n);
                match self.peds.iter_mut().find(|p| p.id == n.id) {
                    Some(p) => {
                        p.flags = n.flags;
                        p.track.push(server_ms, st, clock_now);
                    }
                    None => {
                        let mut track = Track::default();
                        track.push(server_ms, st, clock_now);
                        self.peds.push(PedCopy { id: n.id, model: n.model, flags: n.flags, track, entity: 0, respawn_at_ms: f64::MIN });
                    }
                }
            }
        }
        destroy
    }

    /// Where every spawned copy is this frame.
    pub fn draws(&mut self, clock_now: f64) -> (Vec<CarDraw>, Vec<PedDraw>) {
        let cars = self
            .cars
            .iter_mut()
            .filter(|c| c.entity != 0)
            .filter_map(|c| Some(CarDraw { id: c.id, entity: c.entity, driver: c.driver, flags: c.flags, sampled: c.track.sample(clock_now)? }))
            .collect();
        let peds = self
            .peds
            .iter_mut()
            .filter(|p| p.entity != 0)
            .filter_map(|p| Some(PedDraw { id: p.id, entity: p.entity, sampled: p.track.sample(clock_now)? }))
            .collect();
        (cars, peds)
    }

    /// Copies to spawn, nearest to `me` first: cars, pedestrians (a few per tick), and drivers for
    /// spawned cars that have one at the owner's (car id, car entity, driver model).
    pub fn spawn_wants(&self, me: [f32; 3]) -> (Vec<Spawn>, Vec<Spawn>, Vec<(u16, u64, u64)>) {
        let now = self.newest_ms;
        let mut cars: Vec<Spawn> = self
            .cars
            .iter()
            .filter(|c| c.entity == 0 && now >= c.respawn_at_ms)
            .filter_map(|c| {
                let s = c.track.latest()?;
                Some(Spawn { id: c.id, model: c.model, pos: s.pos, rot: s.rot, heading: 0.0 })
            })
            .collect();
        cars.sort_by(|a, b| dist2(a.pos, me).total_cmp(&dist2(b.pos, me)));
        let mut peds: Vec<Spawn> = self
            .peds
            .iter()
            .filter(|p| p.entity == 0 && now >= p.respawn_at_ms && p.flags & tflag::DEAD == 0)
            .filter_map(|p| {
                let s = p.track.latest()?;
                Some(Spawn { id: p.id, model: p.model, pos: s.pos, rot: [0.0, 0.0, 0.0, 1.0], heading: s.heading_deg })
            })
            .collect();
        peds.sort_by(|a, b| dist2(a.pos, me).total_cmp(&dist2(b.pos, me)));
        peds.truncate(PED_SPAWNS_PER_TICK);
        let drivers = self
            .cars
            .iter()
            .filter(|c| c.entity != 0 && c.driver == 0 && c.driver_model != 0 && c.flags & tflag::HAS_DRIVER != 0 && c.flags & tflag::PARKED == 0)
            .map(|c| (c.id, c.entity, c.driver_model))
            .collect();
        (cars, peds, drivers)
    }

    /// A car copy spawned: where to put it, or None when it is no longer wanted (remove it).
    pub fn bind_car(&mut self, id: u16, model: u64, entity: u64) -> Option<([f32; 3], [f32; 4])> {
        let c = self.cars.iter_mut().find(|c| c.id == id && c.model == model && c.entity == 0)?;
        c.entity = entity;
        let s = c.track.latest()?;
        Some((s.pos, s.rot))
    }

    /// A pedestrian copy spawned: false when it is no longer wanted (remove it).
    pub fn bind_ped(&mut self, id: u16, entity: u64) -> bool {
        match self.peds.iter_mut().find(|p| p.id == id && p.entity == 0) {
            Some(p) => {
                p.entity = entity;
                true
            }
            None => false,
        }
    }

    /// A driver spawned for car copy `id`: false when it is no longer wanted (remove it).
    pub fn bind_driver(&mut self, id: u16, ped: u64) -> bool {
        match self.cars.iter_mut().find(|c| c.id == id && c.entity != 0 && c.driver == 0) {
            Some(c) => {
                c.driver = ped;
                true
            }
            None => false,
        }
    }

    /// An entity of ours is gone from the game: a copy is spawned again later, a driver or a
    /// taken-over entity is forgotten.
    pub fn entity_gone(&mut self, entity: u64) {
        if entity == 0 {
            return;
        }
        let now = self.newest_ms;
        for c in &mut self.cars {
            if c.entity == entity {
                c.entity = 0;
                c.driver = 0;
                c.respawn_at_ms = now + RESPAWN_AFTER_MS;
            }
            if c.driver == entity {
                c.driver = 0;
            }
        }
        for p in self.peds.iter_mut().filter(|p| p.entity == entity) {
            p.entity = 0;
            p.respawn_at_ms = now + RESPAWN_AFTER_MS;
        }
        self.leaving.retain(|(c, _)| c.entity != entity);
        for (c, _) in &mut self.leaving {
            if c.driver == entity {
                c.driver = 0;
            }
        }
        self.adopted.retain(|a| a.entity != entity);
        for a in &mut self.adopted {
            if a.driver == entity {
                a.driver = 0;
            }
        }
        self.keys.retain(|k| k.0 != entity);
    }

    /// Every copy entity (drivers before their cars, pedestrians): never this game's own traffic.
    pub fn copy_entities(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self
            .cars
            .iter()
            .chain(self.leaving.iter().map(|(c, _)| c))
            .flat_map(|c| [c.driver, c.entity])
            .chain(self.peds.iter().map(|p| p.entity))
            .filter(|&e| e != 0)
            .collect();
        v.extend(self.adopted.iter().filter(|a| a.driver != 0).map(|a| a.driver));
        v
    }

    /// The player sits at the wheel of `entity`: if it is a copy, it leaves the traffic (not
    /// removed: it is their car now). Returns its cosmetic driver to remove (0 = none).
    pub fn release_seat(&mut self, entity: u64, now: Instant) -> Option<u64> {
        if entity == 0 {
            return None;
        }
        let c = match self.cars.iter().position(|c| c.entity == entity) {
            Some(i) => self.cars.remove(i),
            None => {
                let i = self.leaving.iter().position(|(c, _)| c.entity == entity)?;
                self.leaving.remove(i).0
            }
        };
        self.released.retain(|r| now.duration_since(r.2) < RELEASED_KEEP && r.0 != entity);
        self.released.push((entity, c.id, now));
        self.log.push(format!("traffic: you took the wheel of traffic car #{} (model {:#x}): it is your car now", c.id, c.model));
        Some(c.driver)
    }

    /// What the car being registered was, for its [`TrafficLink`] record.
    pub fn link_for(&self, entity: u64) -> Option<TrafficLink> {
        if entity == 0 {
            return None;
        }
        if let Some(r) = self.released.iter().find(|r| r.0 == entity) {
            return Some(TrafficLink::Copy(r.1));
        }
        if let Some(a) = self.adopted.iter().find(|a| a.entity == entity && a.car) {
            return Some(TrafficLink::OwnKey(a.id));
        }
        self.keys.iter().find(|k| k.0 == entity).map(|k| TrafficLink::OwnKey(k.1))
    }

    /// Vehicle `id` showed up among the co-op cars: if it was a traffic copy (someone got into
    /// it), the copy is handed over to show it. Returns (car entity, driver to remove).
    pub fn take_copy_for_car(&mut self, id: u16) -> Option<(u64, u64)> {
        let c = match self.cars.iter().position(|c| c.id == id && c.entity != 0) {
            Some(i) => self.cars.remove(i),
            None => {
                let i = self.leaving.iter().position(|(c, _)| c.id == id)?;
                self.leaving.remove(i).0
            }
        };
        self.log.push(format!("traffic: traffic car #{id} was taken by a player: it is a co-op car now"));
        Some((c.entity, c.driver))
    }

    /// For an owner: own traffic cars someone took ((entity, driver), vehicle id), from the role.
    pub fn taken_own_cars(&mut self) -> Vec<((u64, u64), u16)> {
        let taken = self.role.taken.clone();
        let mut out = Vec::new();
        for (key, vid) in taken {
            if let Some(a) = self.adopted.iter().position(|a| a.id == key && a.car) {
                let a = self.adopted.remove(a);
                out.push(((a.entity, a.driver), vid));
            } else if let Some(k) = self.keys.iter().position(|k| k.1 == key) {
                let (entity, _) = self.keys.remove(k);
                out.push(((entity, 0), vid));
            }
        }
        out
    }

    /// For an owner: whether to read the traffic now, and whether with the pedestrians.
    pub fn scan_due(&mut self, now: Instant) -> Option<bool> {
        if self.role.role != RoleKind::Owner || self.last_report.is_some_and(|t| now.duration_since(t) < REPORT_EVERY) {
            return None;
        }
        self.last_report = Some(now);
        self.reports += 1;
        Some(self.reports % 2 == 1)
    }

    fn key_of(&mut self, entity: u64) -> (u16, u8) {
        if let Some(a) = self.adopted.iter().find(|a| a.entity == entity) {
            return (a.id, tflag::ADOPTED);
        }
        if let Some(k) = self.keys.iter().find(|k| k.0 == entity) {
            return (k.1, 0);
        }
        loop {
            self.next_key = self.next_key.wrapping_add(1);
            let k = self.next_key;
            if k != 0 && !self.keys.iter().any(|x| x.1 == k) && !self.adopted.iter().any(|a| a.id == k) {
                self.keys.push((entity, k));
                return (k, 0);
            }
        }
    }

    /// An owner's report from what the game shows: keyed (taken-over copies by the id they were
    /// shown with), nearest to the group (`points`) first, within the budget. `peds` is None when
    /// the pedestrians were not read this time.
    pub fn build_report(&mut self, cars: &[SeenCar], peds: Option<&[SeenPed]>, points: &[[f32; 3]]) -> (Vec<TrafficCar>, Option<Vec<TrafficPed>>) {
        let mut out_cars: Vec<TrafficCar> = cars
            .iter()
            .map(|c| {
                let (id, f) = self.key_of(c.entity);
                TrafficCar { id, model: c.model, pos: c.pos, rot: c.rot, vel: c.vel, steering: c.steering, flags: c.flags | f, driver_model: c.driver_model }
            })
            .collect();
        nearest_first(&mut out_cars, |c| c.pos, points, MAX_CARS);
        let out_peds = peds.map(|peds| {
            let mut v: Vec<TrafficPed> = peds
                .iter()
                .map(|p| {
                    let (id, f) = self.key_of(p.entity);
                    TrafficPed { id, model: p.model, pos: p.pos, heading: p.heading, vel: p.vel, flags: p.flags | f }
                })
                .collect();
            nearest_first(&mut v, |p| p.pos, points, MAX_PEDS);
            v
        });
        // Keys of what was not seen this time are forgotten (cars every report, pedestrians when read).
        let seen: Vec<u64> = cars.iter().map(|c| c.entity).chain(peds.into_iter().flatten().map(|p| p.entity)).collect();
        let peds_read = peds.is_some();
        let ped_entities: Vec<u64> = self.keys.iter().map(|k| k.0).filter(|e| !cars.iter().any(|c| c.entity == *e)).collect();
        self.keys.retain(|k| seen.contains(&k.0) || (!peds_read && ped_entities.contains(&k.0)));
        self.reports_out += 1;
        (out_cars, out_peds)
    }

    /// Whether a sweep of leftover own traffic is due (followers, twice a second).
    pub fn sweep_due(&mut self, now: Instant) -> bool {
        let fast = self.follower_since.is_some_and(|t| now.saturating_duration_since(t) < SWEEP_FAST_FOR);
        if self.role.role != RoleKind::Follower || (!fast && self.last_sweep.is_some_and(|t| now.duration_since(t) < SWEEP_EVERY)) {
            return false;
        }
        self.last_sweep = Some(now);
        true
    }

    /// Ends sharing (the session ends): copies to remove; taken-over entities are left to
    /// [`ADOPTED_DROP_M`] (returned separately).
    pub fn clear(&mut self) -> (Vec<u64>, Vec<Adopted>) {
        let destroy = self.copy_entities().into_iter().filter(|e| !self.adopted.iter().any(|a| a.driver == *e)).collect();
        self.cars.clear();
        self.peds.clear();
        self.leaving.clear();
        self.keys.clear();
        self.role = TrafficRole::default();
        (destroy, std::mem::take(&mut self.adopted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(r: RoleKind, owner: u16) -> TrafficRole {
        TrafficRole { role: r, owner, members: vec![], taken: vec![] }
    }

    fn tc(id: u16, x: f32, flags: u8) -> TrafficCar {
        let driver_model = if flags & tflag::HAS_DRIVER != 0 { 0x300 + u64::from(id) } else { 0 };
        TrafficCar { id, model: 0x100 + u64::from(id), pos: [x, 0.0, 0.0], flags, driver_model, ..TrafficCar::default() }
    }

    fn tp(id: u16, x: f32) -> TrafficPed {
        TrafficPed { id, model: 0x200 + u64::from(id), pos: [x, 1.0, 0.0], ..TrafficPed::default() }
    }

    fn msg(owner: u16, seq: u16, cars: Vec<TrafficCar>, peds: Option<Vec<TrafficPed>>) -> TrafficMsg {
        TrafficMsg { server_time: 0, owner, seq, cars, peds }
    }

    #[test]
    fn a_follower_shows_its_owners_lists_and_drops_what_left_them() {
        let mut b = TrafficBook::default();
        assert!(b.on_msg(&msg(2, 1, vec![tc(10, 0.0, 0)], None), 0.0, None).is_empty());
        assert!(b.cars.is_empty(), "not a follower yet: ignored");
        b.on_role(role(RoleKind::Follower, 2));
        b.on_msg(&msg(2, 1, vec![tc(10, 5.0, tflag::HAS_DRIVER), tc(11, 50.0, tflag::PARKED)], Some(vec![tp(20, 3.0)])), 0.0, None);
        assert_eq!((b.cars.len(), b.peds.len()), (2, 1));
        // Spawn nearest first; the moving car with a driver gets one once spawned, the parked one never.
        let (cars, peds, drivers) = b.spawn_wants([0.0; 3]);
        assert_eq!(cars.iter().map(|s| s.id).collect::<Vec<_>>(), vec![10, 11]);
        assert_eq!(peds.len(), 1);
        assert!(drivers.is_empty());
        assert_eq!(b.bind_car(10, 0x10A, 0xA000), Some(([5.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0])));
        assert_eq!(b.bind_car(11, 0x999, 0xB000), None, "wrong model: not it");
        assert!(b.bind_car(11, 0x10B, 0xB000).is_some());
        assert!(b.bind_ped(20, 0xC000));
        assert_eq!(b.spawn_wants([0.0; 3]).2, vec![(10, 0xA000, 0x30A)]);
        assert!(b.bind_driver(10, 0xD000));
        assert_eq!(b.copy_entities().len(), 4);
        // An older list is ignored; a newer one without car 11: it goes, a second later (a car
        // that someone got into may still become a co-op car).
        assert!(b.on_msg(&msg(2, 0, vec![], None), 50.0, None).is_empty());
        assert_eq!(b.cars.len(), 2);
        assert!(b.on_msg(&msg(2, 2, vec![tc(10, 6.0, tflag::HAS_DRIVER)], None), 100.0, None).is_empty());
        assert_eq!(b.cars.len(), 1);
        assert!(b.copy_entities().contains(&0xB000), "still not this game's traffic");
        assert!(b.on_msg(&msg(2, 3, vec![tc(10, 6.0, tflag::HAS_DRIVER)], None), 900.0, None).is_empty());
        let gone = b.on_msg(&msg(2, 4, vec![tc(10, 6.0, tflag::HAS_DRIVER)], None), 1100.0, None);
        assert_eq!(gone, vec![0xB000]);
        assert_eq!(b.peds.len(), 1, "no pedestrian list: the pedestrians stay");
        assert_eq!(b.copy_entities(), vec![0xD000, 0xA000, 0xC000], "drivers before their cars");
        let gone = b.on_msg(&msg(2, 5, vec![tc(10, 7.0, tflag::HAS_DRIVER)], Some(vec![])), 1150.0, None);
        assert_eq!(gone, vec![0xC000]);
        // Another player's list is not ours.
        assert!(b.on_msg(&msg(9, 6, vec![], Some(vec![])), 1200.0, None).is_empty());
        assert_eq!(b.cars.len(), 1);
        let (draws, _) = b.draws(1150.0);
        assert_eq!(draws.len(), 1);
        assert_eq!((draws[0].entity, draws[0].driver), (0xA000, 0xD000));
    }

    #[test]
    fn a_new_owners_list_swaps_the_copies_keeping_the_same_ids() {
        let mut b = TrafficBook::default();
        b.on_role(role(RoleKind::Follower, 2));
        b.on_msg(&msg(2, 7, vec![tc(10, 0.0, 0), tc(11, 9.0, 0)], Some(vec![tp(20, 0.0)])), 0.0, None);
        b.bind_car(10, 0x10A, 0xA000);
        b.bind_car(11, 0x10B, 0xB000);
        b.bind_ped(20, 0xC000);
        // Owner 2 left; 3 owns now. Until 3's first list, the copies stay (and 2's lists are ignored).
        assert_eq!(b.on_role(role(RoleKind::Follower, 3)), RoleChange::default());
        assert!(b.on_msg(&msg(2, 8, vec![], Some(vec![])), 50.0, None).is_empty());
        assert_eq!((b.cars.len(), b.peds.len()), (2, 1));
        // 3's first list (seq starting low): the ids it kept stay, the rest go (cars a second later).
        let gone = b.on_msg(&msg(3, 1, vec![tc(10, 1.0, 0), tc(12, 3.0, 0)], Some(vec![tp(20, 0.5)])), 100.0, None);
        assert!(gone.is_empty());
        let gone = b.on_msg(&msg(3, 2, vec![tc(10, 1.0, 0), tc(12, 3.0, 0)], None), 1100.0, None);
        assert_eq!(gone, vec![0xB000]);
        assert_eq!(b.cars.iter().find(|c| c.id == 10).unwrap().entity, 0xA000);
        assert_eq!(b.peds[0].entity, 0xC000);
    }

    #[test]
    fn a_follower_that_takes_over_keeps_its_copies_and_reports_them_with_their_ids() {
        let mut b = TrafficBook::default();
        b.on_role(role(RoleKind::Follower, 2));
        b.on_msg(&msg(2, 1, vec![tc(10, 0.0, tflag::HAS_DRIVER), tc(11, 9.0, 0)], Some(vec![tp(20, 0.0)])), 0.0, None);
        b.bind_car(10, 0x10A, 0xA000);
        b.bind_driver(10, 0xD000);
        b.bind_ped(20, 0xC000);
        // 11 was never spawned: nothing to keep.
        let ch = b.on_role(TrafficRole { role: RoleKind::Owner, owner: 5, members: vec![3], taken: vec![] });
        assert_eq!(ch.adopt.len(), 2);
        assert!(ch.destroy.is_empty());
        assert!(b.cars.is_empty() && b.peds.is_empty());
        assert_eq!(b.copy_entities(), vec![0xD000], "the kept car's driver is never reported as a pedestrian");
        // Reported: kept ones by their ids (flagged), the game's own with fresh keys that never clash.
        let now = Instant::now();
        assert_eq!(b.scan_due(now), Some(true));
        assert_eq!(b.scan_due(now), None, "10 a second");
        let seen = [
            SeenCar { entity: 0xA000, model: 0x10A, pos: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0], vel: [0.0; 3], steering: 0, flags: tflag::HAS_DRIVER, driver_model: 0x30A },
            SeenCar { entity: 0xE000, model: 0x555, pos: [30.0, 0.0, 0.0], rot: [0.0, 0.0, 0.0, 1.0], vel: [0.0; 3], steering: 0, flags: 0, driver_model: 0 },
        ];
        let peds = [SeenPed { entity: 0xC000, model: 0x214, pos: [1.0, 0.0, 0.0], heading: 0.0, vel: [0.0; 2], flags: 0 }];
        let (cars, peds_out) = b.build_report(&seen, Some(&peds), &[[0.0; 3]]);
        assert_eq!((cars[0].id, cars[0].flags), (10, tflag::HAS_DRIVER | tflag::ADOPTED));
        assert_eq!(cars[1].flags, 0);
        assert!(cars[1].id != 10 && cars[1].id != 20);
        assert_eq!(peds_out.unwrap()[0].id, 20);
        // The same entity keeps its key.
        let (again, none) = b.build_report(&seen, None, &[[0.0; 3]]);
        assert_eq!(again[1].id, cars[1].id);
        assert!(none.is_none());
        // Becoming a follower again: our own traffic (and what we kept) goes.
        let ch = b.on_role(role(RoleKind::Follower, 3));
        assert_eq!(ch.destroy, vec![0xD000, 0xA000, 0xC000], "drivers before their cars");
        assert!(b.adopted.is_empty());
    }

    #[test]
    fn taking_the_wheel_of_a_copy_makes_it_your_car_and_links_its_registration() {
        let mut b = TrafficBook::default();
        b.on_role(role(RoleKind::Follower, 2));
        b.on_msg(&msg(2, 1, vec![tc(10, 0.0, tflag::HAS_DRIVER)], None), 0.0, None);
        b.bind_car(10, 0x10A, 0xA000);
        b.bind_driver(10, 0xD000);
        let now = Instant::now();
        assert_eq!(b.release_seat(0xBEEF, now), None, "not a copy");
        assert_eq!(b.release_seat(0xA000, now), Some(0xD000));
        assert!(b.cars.is_empty());
        assert_eq!(b.link_for(0xA000), Some(TrafficLink::Copy(10)));
        // Its list still has it for a moment: it is not spawned again for a while, and when the
        // server makes it a co-op car the copy is gone already.
        assert!(b.take_copy_for_car(10).is_none());
    }

    #[test]
    fn a_car_someone_else_took_is_handed_to_the_co_op_cars() {
        let mut b = TrafficBook::default();
        b.on_role(role(RoleKind::Follower, 2));
        b.on_msg(&msg(2, 1, vec![tc(10, 0.0, tflag::HAS_DRIVER)], None), 0.0, None);
        b.bind_car(10, 0x10A, 0xA000);
        b.bind_driver(10, 0xD000);
        // It left the list a moment before it showed up among the co-op cars: still handed over.
        assert!(b.on_msg(&msg(2, 2, vec![], None), 100.0, None).is_empty());
        assert_eq!(b.take_copy_for_car(10), Some((0xA000, 0xD000)));
        assert!(b.on_msg(&msg(2, 3, vec![], None), 2000.0, None).is_empty(), "handed over: not removed");
        // Owner side: its own car (by key) or a kept copy (by id) someone took.
        let mut o = TrafficBook::default();
        o.on_role(role(RoleKind::Owner, 1));
        let seen = [SeenCar { entity: 0xE000, model: 0x555, pos: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0], vel: [0.0; 3], steering: 0, flags: 0, driver_model: 0 }];
        let (cars, _) = o.build_report(&seen, None, &[[0.0; 3]]);
        assert_eq!(o.link_for(0xE000), Some(TrafficLink::OwnKey(cars[0].id)));
        o.on_role(TrafficRole { role: RoleKind::Owner, owner: 1, members: vec![2], taken: vec![(cars[0].id, 300)] });
        assert_eq!(o.taken_own_cars(), vec![((0xE000, 0), 300)]);
        assert!(o.taken_own_cars().is_empty(), "once");
    }

    #[test]
    fn a_vanished_copy_comes_back_later_and_sweeps_are_twice_a_second() {
        let mut b = TrafficBook::default();
        b.on_role(role(RoleKind::Follower, 2));
        b.on_msg(&msg(2, 1, vec![tc(10, 0.0, 0)], None), 1000.0, None);
        b.bind_car(10, 0x10A, 0xA000);
        b.entity_gone(0xA000);
        assert!(b.spawn_wants([0.0; 3]).0.is_empty());
        b.on_msg(&msg(2, 2, vec![tc(10, 0.0, 0)], None), 1000.0 + RESPAWN_AFTER_MS, None);
        assert_eq!(b.spawn_wants([0.0; 3]).0.len(), 1);
        // Every tick right after starting to follow, then twice a second.
        let t0 = b.follower_since.expect("following");
        assert!(b.sweep_due(t0 + Duration::from_millis(1000)));
        assert!(b.sweep_due(t0 + Duration::from_millis(1010)));
        let t = t0 + SWEEP_FAST_FOR;
        assert!(b.sweep_due(t));
        assert!(!b.sweep_due(t + Duration::from_millis(100)));
        assert!(b.sweep_due(t + SWEEP_EVERY));
        let (destroy, kept) = b.clear();
        assert!(destroy.is_empty() && kept.is_empty());
    }
}
