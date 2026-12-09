// SPDX-License-Identifier: GPL-3.0-or-later
//! The bots' shared-traffic scenario (`--traffic`): every bot shares traffic. A bot the server
//! makes an owner reports a made-up street around it (cars driving circles, parked cars, people
//! walking), more than the caps, nearest to its group first; followers keep what arrives and
//! check it against what the owner sent. A follower that becomes owner takes its copies over (as
//! the trainer does) and reports them with the ids it was shown, so the others' copies keep their
//! ids. Partway through, the owner walks away (teleports 1 km off) and later comes back.
//!
//! Round 2 (every bot but each fourth, which plays a build before round 2): owners report whole
//! sets in parts 10 times a second and updates of the cars near their group in between;
//! followers put the parts together, and now and then "kill" the person copy nearest to them
//! (a hit, sent three times in case one is lost). The owner marks that person dead in its
//! reports, so the follower sees the kill come back.
//!
//! Checks: what a follower gets is what the owner sent (model, position, rotation, speed, flags,
//! status), within the caps (16 + 12 for the older build, 48 + 24 for round 2), the older build
//! only whole lists and at most 10 a second, round 2 sets and updates at most 10 and 20 a second;
//! never two owners within 80 m of each other for long, never a follower of someone who is not
//! an owner for long; when the owner leaves, another bot takes over and the followers keep most of
//! their copies' ids; the owner who comes back follows the new owner; hits reach the owner with
//! the follower as attacker, and kills come back.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use gottwoapples_coop_proto::traffic::{
    DEFAULT_CARS, DEFAULT_PEDS, ENTER_M, MAX_CARS, MAX_PEDS, SetAssembler, hit, nearest_first, pstat, tflag,
};
use gottwoapples_coop_proto::{
    ListKind, RoleKind, TrafficCar, TrafficHit, TrafficHits, TrafficMsg, TrafficPed, TrafficPedStatus, TrafficRole, client::Client,
    client::quat_from_heading, seq_newer,
};

/// How long a bot's view of the roles may disagree with the rules (a role packet lost, or still on
/// its way) before it is a problem.
pub const ROLE_SLACK: Duration = Duration::from_millis(2500);
/// Own made-up traffic: more than the caps, so the cut is exercised.
const OWN_CARS: u16 = 56;
const OWN_PEDS: u16 = 30;
/// Own keys start here, clear of the server ids taken-over copies are reported with.
const OWN_KEY_BASE: u16 = 50_000;
const REPORT_EVERY: Duration = Duration::from_millis(100);
/// Round 2 owners: updates of the cars this near the group, half-way between two sets.
const UPDATE_NEAR_M: f32 = 120.0;
/// Round 2 followers: a kill this often, sent this many times this far apart.
const HIT_EVERY: Duration = Duration::from_millis(1500);
const HIT_REPEATS: u32 = 3;
const HIT_REPEAT_EVERY: Duration = Duration::from_millis(100);
/// Hits the server passed on while we still owned the group may arrive after the role change
/// (both are on their way at once, each with its own delay): this long after it they are late,
/// not wrong. The trainer drops them (`TrafficBook::on_hits` takes hits only as an owner).
const LATE_HITS: Duration = Duration::from_millis(1000);

/// A bot's side of shared traffic.
#[derive(Default)]
pub struct BotTraffic {
    pub role: TrafficRole,
    /// Plays a build before round 2: whole lists only, no hits.
    pub round1: bool,
    /// Owner: where its made-up street is, and since when.
    street: Option<([f32; 3], Instant)>,
    /// Owner: copies it took over when it became owner (keyed by the id it was shown), moved on by
    /// their speed.
    adopted: Vec<(TrafficCar, Instant)>,
    adopted_peds: Vec<(TrafficPed, Instant)>,
    next_report: Option<Instant>,
    next_update: Option<Instant>,
    reports: u64,
    /// Owner: keys of its people followers killed (own ones: the street time they died at).
    dead: HashMap<u16, f32>,
    /// Owner: hits it got (each once: kills are sent three times), by (attacker, seq).
    pub hits_got: u64,
    hits_seen: HashSet<(u16, u16)>,
    /// Was an owner until then, with these followers: their hits still on their way are late.
    owned_until: Option<(Instant, Vec<u16>)>,
    /// Follower: patrol cars whose look arrived (by model).
    pub looks_got: HashSet<u64>,
    /// Follower: whose copies it shows, the newest seq used, and the copies.
    shown_owner: u16,
    last_seq: Option<u16>,
    asm: SetAssembler,
    /// Follower: the copies (car ids, pedestrian ids) before a new owner's traffic came, until
    /// its first whole set.
    before: Option<(u16, Vec<u16>, Vec<u16>)>,
    pub cars: HashMap<u16, TrafficCar>,
    pub peds: HashMap<u16, TrafficPed>,
    /// When the copies were last updated.
    copies_at: Option<Instant>,
    /// Whole lists or complete sets received, updates, parts, and records checked against what
    /// their owner sent.
    pub lists: u64,
    pub updates: u64,
    pub parts: u64,
    pub checked: u64,
    /// Time spent as a follower, for the rate check.
    pub follower_since: Option<Instant>,
    pub follower_secs: f64,
    /// Walked away (the leaver), until when.
    pub away: bool,
    /// Follower: hits sent, the next hit's seq, the kill being sent ((hit, sends left, next send)),
    /// kills waiting to come back (id, since), and kills that came back.
    pub hits_sent: u64,
    hit_seq: u16,
    sending: Option<(TrafficHit, u32, Instant)>,
    next_hit: Option<Instant>,
    waiting_kills: Vec<(u16, Instant)>,
    pub kills_seen: u64,
}

/// A made-up car of owner bot `idx`: drives a circle, or stands parked.
fn own_car(idx: usize, key: u16, centre: [f32; 3], t: f32) -> TrafficCar {
    let k = f32::from(key);
    let model = 0x7AF0_0000_0000 | ((idx as u64) << 16) | u64::from(key);
    let r = 15.0 + k * 4.5;
    let c = [centre[0] + (k * 1.7).sin() * 20.0, centre[1] + (k * 2.3).cos() * 20.0, centre[2]];
    // Each seventh car is a police patrol of the traffic: its siren on, a look of its own.
    let law = if key % 7 == 0 { tflag::LAW | tflag::HAS_LOOK } else { 0 };
    let siren = if key % 7 == 0 { 1 } else { 0 };
    if key % 5 == 0 {
        let heading = k * 40.0;
        return TrafficCar { id: OWN_KEY_BASE + key, model, pos: [c[0] + r, c[1], c[2]], rot: quat_from_heading(heading), flags: tflag::PARKED, ..TrafficCar::default() };
    }
    let w = 8.0 / r;
    let a = w * t + k;
    let pos = [c[0] + r * a.cos(), c[1] + r * a.sin(), c[2]];
    let vel = [-r * w * a.sin(), r * w * a.cos(), 0.0];
    let heading = (-vel[0]).atan2(vel[1]).to_degrees();
    TrafficCar {
        id: OWN_KEY_BASE + key,
        model,
        pos,
        rot: quat_from_heading(heading),
        vel,
        steering: 20,
        flags: tflag::HAS_DRIVER | law | if key % 2 == 0 { tflag::LIGHTS } else { 0 },
        driver_model: 0xD7_0000 | u64::from(key),
        siren,
        ..TrafficCar::default()
    }
}

/// The look of a patrol car of the traffic (model `model`).
pub fn patrol_look(model: u64) -> gottwoapples_coop_proto::TrafficLook {
    let parts: Vec<(u32, u32)> = (0..4u32).map(|i| (0x7A00 + i, (model as u32) ^ (0x1000 + i))).collect();
    gottwoapples_coop_proto::TrafficLook::new(0x0BAD_0001, model as u32 | 1, &parts)
}

/// A made-up pedestrian of owner bot `idx`: walks a small circle.
fn own_ped(idx: usize, key: u16, centre: [f32; 3], t: f32) -> TrafficPed {
    let k = f32::from(key);
    let r = 3.0 + k * 0.5;
    let c = [centre[0] - 10.0 + k * 2.0, centre[1] + (k * 1.3).sin() * 25.0, centre[2]];
    let w = 1.4 / r;
    let a = w * t + k;
    let vel = [-r * w * a.sin(), r * w * a.cos()];
    TrafficPed {
        id: OWN_KEY_BASE + key,
        model: 0x7AE0_0000_0000 | ((idx as u64) << 16) | u64::from(key),
        pos: [c[0] + r * a.cos(), c[1] + r * a.sin(), c[2]],
        heading: gottwoapples_coop_proto::traffic::wrap_heading((-vel[0]).atan2(vel[1]).to_degrees()),
        vel,
        flags: 0,
        status: TrafficPedStatus::default(),
    }
}

fn moved(p: [f32; 3], v: [f32; 3], dt: f32) -> [f32; 3] {
    [p[0] + v[0] * dt, p[1] + v[1] * dt, p[2] + v[2] * dt]
}

fn dead_ped(p: TrafficPed) -> TrafficPed {
    TrafficPed { vel: [0.0; 2], flags: p.flags | tflag::DEAD, status: TrafficPedStatus { bits: pstat::HAVE | pstat::DEAD, health: 0 }, ..p }
}

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

/// What a report from a bot owner was, for the followers' checks.
pub struct Sent {
    pub packets: Vec<Vec<u8>>,
    pub cars: Vec<TrafficCar>,
    pub peds: Option<Vec<TrafficPed>>,
}

/// What a message did to a follower's copies.
#[derive(Default)]
pub struct Taken {
    /// A whole list or set of a new owner came: the previous owner, the copies' ids before (of
    /// the kinds it carries), and the ids now.
    pub swapped: Option<(u16, Vec<u16>, Vec<u16>)>,
    /// A whole set came in: its car and pedestrian counts.
    pub set: Option<(usize, usize)>,
}

impl BotTraffic {
    /// A bot's traffic side; `round1`: it plays a build before round 2.
    pub fn new(round1: bool) -> Self {
        Self { round1, ..Self::default() }
    }

    /// A new role from the server.
    pub fn on_role(&mut self, r: TrafficRole, now: Instant, my_pos: [f32; 3]) {
        let was = self.role.role;
        if was == RoleKind::Owner && r.role != RoleKind::Owner {
            self.owned_until = Some((now, self.role.members.clone()));
        }
        if r.role != RoleKind::Follower {
            if let Some(t) = self.follower_since.take() {
                self.follower_secs += now.duration_since(t).as_secs_f64();
            }
        } else if self.follower_since.is_none() {
            self.follower_since = Some(now);
        }
        if was == RoleKind::Follower && r.role != RoleKind::Follower && !self.away {
            // Takes its copies over as its own traffic (moved on to now), as the trainer does.
            let dt = self.copies_at.map_or(0.0, |t| now.duration_since(t).as_secs_f32());
            self.adopted = self.cars.values().map(|c| (TrafficCar { pos: moved(c.pos, c.vel, dt), ..*c }, now)).collect();
            self.adopted_peds = self
                .peds
                .values()
                .map(|p| (TrafficPed { pos: moved(p.pos, [p.vel[0], p.vel[1], 0.0], dt), ..*p }, now))
                .collect();
        }
        if r.role != RoleKind::Follower {
            self.cars.clear();
            self.peds.clear();
            self.shown_owner = 0;
            self.last_seq = None;
            self.asm = SetAssembler::default();
            self.before = None;
            self.sending = None;
            self.waiting_kills.clear();
        }
        if r.role == RoleKind::Owner && self.street.is_none() {
            self.street = Some((my_pos, now));
        }
        if r.role == RoleKind::Solo {
            self.street = None;
            self.adopted.clear();
            self.adopted_peds.clear();
            self.dead.clear();
        }
        self.role = r;
    }

    fn take_cars(&mut self, cars: &[TrafficCar]) {
        for c in cars {
            if c.look.is_some() {
                self.looks_got.insert(c.model);
            }
            self.cars.insert(c.id, *c);
        }
    }

    fn take_peds(&mut self, peds: &[TrafficPed]) {
        for p in peds {
            self.peds.insert(p.id, *p);
        }
        // A kill that came back.
        let (peds_now, mut seen) = (&self.peds, 0);
        self.waiting_kills.retain(|(id, _)| {
            let back = peds_now.get(id).is_some_and(|p| p.status.has(pstat::DEAD) && p.flags & tflag::DEAD != 0);
            seen += u64::from(back);
            !back
        });
        self.kills_seen += seen;
    }

    /// A message from the server: kept when it is our owner's and newer than what we used.
    pub fn on_msg(&mut self, m: &TrafficMsg, now: Instant) -> Taken {
        let mut out = Taken::default();
        if self.role.role != RoleKind::Follower || m.owner != self.role.owner {
            return out;
        }
        if m.owner != self.shown_owner {
            self.before = Some((self.shown_owner, self.cars.keys().copied().collect(), self.peds.keys().copied().collect()));
            self.shown_owner = m.owner;
            self.last_seq = None;
            self.asm = SetAssembler::default();
        }
        let whole = match m.kind {
            ListKind::Whole => {
                if self.last_seq.is_some_and(|l| !seq_newer(m.seq, l)) {
                    return out;
                }
                self.last_seq = Some(m.seq);
                Some((m.cars.clone(), m.peds.clone()))
            }
            ListKind::Partial => {
                if self.last_seq.is_some_and(|l| !seq_newer(m.seq, l)) {
                    return out;
                }
                self.last_seq = Some(m.seq);
                self.updates += 1;
                self.take_cars(&m.cars);
                if let Some(p) = &m.peds {
                    self.take_peds(p);
                }
                None
            }
            ListKind::Part { part, parts } => {
                self.parts += 1;
                if self.last_seq.is_some_and(|l| seq_newer(l, m.seq)) {
                    return out;
                }
                self.last_seq = Some(m.seq);
                // Each part moves what it has at once; the whole set says what is left.
                self.take_cars(&m.cars);
                if let Some(p) = &m.peds {
                    self.take_peds(p);
                }
                self.asm.add(m.seq, part, parts, m.cars.clone(), m.peds.clone())
            }
        };
        self.copies_at = Some(now);
        let Some((cars, peds)) = whole else { return out };
        self.lists += 1;
        out.set = Some((cars.len(), peds.as_ref().map_or(0, Vec::len)));
        self.cars = cars.iter().map(|c| (c.id, *c)).collect();
        if let Some(peds) = &peds {
            self.peds.clear();
            self.take_peds(peds);
        }
        if let Some((owner, mut before, before_peds)) = self.before.take() {
            if peds.is_some() {
                before.extend(before_peds);
            }
            out.swapped = Some((owner, before, self.cars.keys().chain(self.peds.keys()).copied().collect()));
        }
        out
    }

    /// Round 2 followers: the hit to send now, if any (a kill of the person copy nearest to `me`,
    /// three times).
    pub fn hit_due(&mut self, now: Instant, me: [f32; 3], client: &mut Client) -> Option<Vec<u8>> {
        if self.round1 || self.role.role != RoleKind::Follower || !self.role.round2 || self.lists == 0 {
            return None;
        }
        if let Some((h, left, at)) = self.sending
            && now >= at
        {
            self.sending = (left > 1).then(|| (h, left - 1, now + HIT_REPEAT_EVERY));
            return client.traffic_hits(&[h]);
        }
        if self.sending.is_some() || self.next_hit.is_some_and(|t| now < t) {
            return None;
        }
        self.next_hit = Some(now + HIT_EVERY);
        let target = self
            .peds
            .values()
            .filter(|p| p.flags & tflag::DEAD == 0 && !self.waiting_kills.iter().any(|w| w.0 == p.id))
            .min_by(|a, b| dist2(a.pos, me).total_cmp(&dist2(b.pos, me)))?;
        self.hit_seq = self.hit_seq.wrapping_add(1);
        let h = TrafficHit { id: target.id, car: false, kind: hit::KILLED, seq: self.hit_seq, ..TrafficHit::default() };
        self.waiting_kills.push((target.id, now));
        self.hits_sent += 1;
        self.sending = Some((h, HIT_REPEATS - 1, now + HIT_REPEAT_EVERY));
        client.traffic_hits(&[h])
    }

    /// Owners: hits on our traffic (the server passes on only what our followers did: players
    /// our role names, or `following`, those whose own role says they follow us while ours is a
    /// packet behind). Returns problems.
    pub fn on_hits(&mut self, h: &TrafficHits, me: u16, following: &[u16], now: Instant) -> Vec<String> {
        let mut problems = Vec::new();
        if self.role.role != RoleKind::Owner || self.round1 {
            let late = !self.round1
                && self.owned_until.as_ref().is_some_and(|(at, members)| {
                    now.duration_since(*at) <= LATE_HITS && h.hits.iter().all(|x| members.contains(&x.attacker))
                });
            if !late {
                problems.push(format!("player {me} got hits on its traffic while {:?} (round 1 build: {})", self.role.role, self.round1));
            }
            return problems;
        }
        let t = self.street.map_or(0.0, |(_, since)| now.duration_since(since).as_secs_f32());
        for hit in &h.hits {
            if hit.attacker == 0 || hit.attacker == me || !(self.role.members.contains(&hit.attacker) || following.contains(&hit.attacker)) {
                problems.push(format!("a hit on player {me}'s traffic came from player {}, not one of its followers {:?}", hit.attacker, self.role.members));
            }
            if hit.car || hit.kind != hit::KILLED || !self.hits_seen.insert((hit.attacker, hit.seq)) {
                continue;
            }
            let own = hit.id >= OWN_KEY_BASE && hit.id - OWN_KEY_BASE <= OWN_PEDS;
            let adopted = self.adopted_peds.iter().any(|(p, _)| p.id == hit.id);
            if !own && !adopted {
                problems.push(format!("a hit on player {me}'s traffic named key {}, which it never reported", hit.id));
                continue;
            }
            self.hits_got += 1;
            self.dead.entry(hit.id).or_insert(t);
        }
        problems
    }

    /// The reports to send now, when we own a group: own street and taken-over copies, nearest to
    /// the group (`points`) first. Round 2: a whole set in parts every 100 ms, and an update of
    /// the cars near the group half-way between; the older build: a whole list every 100 ms.
    pub fn report(&mut self, idx: usize, now: Instant, points: &[[f32; 3]], client: &mut Client) -> Option<Sent> {
        if self.role.role != RoleKind::Owner || self.away {
            self.next_report = None;
            self.next_update = None;
            return None;
        }
        let round2 = self.role.round2 && !self.round1;
        let set_due = self.next_report.is_none_or(|t| now >= t);
        let update_due = round2 && !set_due && self.next_update.is_some_and(|t| now >= t);
        if !set_due && !update_due {
            return None;
        }
        let (centre, since) = self.street?;
        let t = now.duration_since(since).as_secs_f32();
        let (max_cars, max_peds) = if round2 { (DEFAULT_CARS, DEFAULT_PEDS) } else { (MAX_CARS, MAX_PEDS) };
        // Taken-over copies first (a new owner's game fills in around them only later), then the
        // own street.
        let mut cars: Vec<TrafficCar> =
            self.adopted.iter().map(|(c, at)| TrafficCar { pos: moved(c.pos, c.vel, now.duration_since(*at).as_secs_f32()), flags: c.flags | tflag::ADOPTED, ..*c }).collect();
        nearest_first(&mut cars, |c| c.pos, points, max_cars);
        let mut own: Vec<TrafficCar> = (1..=OWN_CARS).map(|k| own_car(idx, k, centre, t)).collect();
        nearest_first(&mut own, |c| c.pos, points, max_cars - cars.len());
        cars.extend(own);
        if update_due {
            self.next_update = None;
            let near: Vec<TrafficCar> = cars.into_iter().filter(|c| points.iter().any(|p| dist2(c.pos, *p) <= UPDATE_NEAR_M * UPDATE_NEAR_M)).collect();
            let bytes = client.traffic_update(&near, None)?;
            return Some(Sent { packets: vec![bytes], cars: near, peds: None });
        }
        self.next_report = Some(now + REPORT_EVERY);
        self.next_update = Some(now + REPORT_EVERY / 2);
        // Looks of own patrol cars: with the first sets and every 2 s, as the trainer sends them
        // (copies taken over carry none: the server keeps theirs).
        if round2 && (self.reports < 3 || self.reports % 20 == 0) {
            for c in &mut cars {
                if c.flags & tflag::HAS_LOOK != 0 && c.flags & tflag::ADOPTED == 0 {
                    c.look = Some(patrol_look(c.model));
                }
            }
        }
        if !round2 {
            for c in &mut cars {
                c.look = None;
            }
        }
        self.reports += 1;
        let peds = (round2 || self.reports % 2 == 1).then(|| {
            let dead = &self.dead;
            let mut peds: Vec<TrafficPed> = self
                .adopted_peds
                .iter()
                .map(|(p, at)| {
                    let p = TrafficPed { flags: p.flags | tflag::ADOPTED, ..*p };
                    if dead.contains_key(&p.id) {
                        return dead_ped(p);
                    }
                    TrafficPed { pos: moved(p.pos, [p.vel[0], p.vel[1], 0.0], now.duration_since(*at).as_secs_f32()), ..p }
                })
                .collect();
            nearest_first(&mut peds, |p| p.pos, points, max_peds);
            let mut own: Vec<TrafficPed> = (1..=OWN_PEDS)
                .map(|k| match dead.get(&(OWN_KEY_BASE + k)) {
                    Some(&died) => dead_ped(own_ped(idx, k, centre, died)),
                    None => own_ped(idx, k, centre, t),
                })
                .collect();
            nearest_first(&mut own, |p| p.pos, points, max_peds - peds.len());
            peds.extend(own);
            peds
        });
        // Dead people the owner's game shows still are kept still while it moves on: freeze
        // taken-over ones where they fell.
        for (p, at) in &mut self.adopted_peds {
            if self.dead.contains_key(&p.id) && p.vel != [0.0; 2] {
                p.pos = moved(p.pos, [p.vel[0], p.vel[1], 0.0], now.duration_since(*at).as_secs_f32());
                p.vel = [0.0; 2];
                *at = now;
            }
        }
        let packets = if round2 {
            client.traffic_report_set(&cars, peds.as_deref())
        } else {
            client.traffic_report(&cars, peds.as_deref()).into_iter().collect()
        };
        (!packets.is_empty()).then_some(Sent { packets, cars, peds })
    }
}

/// What the bots share about traffic.
#[derive(Default)]
pub struct SharedTraffic {
    /// Each owner's recent reports (player id → (cars, peds)): sets, lists and updates.
    sent: HashMap<u16, VecDeque<(Vec<TrafficCar>, Option<Vec<TrafficPed>>)>>,
    /// Since when a pair of bots (lower id, higher id) both said they own within 80 m.
    two_owners: HashMap<(u16, u16), Instant>,
    /// Since when a bot follows someone who does not say they own.
    bad_follow: HashMap<u16, Instant>,
    /// The bot that walked away, when it left and came back, and who owned before.
    pub leaver: Option<usize>,
    pub left_at: Option<Instant>,
    pub back_at: Option<Instant>,
    pub old_owner: u16,
    /// Followers' share of copies whose ids carried over to the new owner, when it took over.
    pub kept_on_handover: Vec<(u16, f32)>,
    /// A new owner took over the leaver's group.
    pub new_owner: Option<u16>,
    /// Players that play a build before round 2.
    pub round1: HashSet<u16>,
    /// Each bot that follows someone's traffic, by its own latest role (follower → owner), as of
    /// the last [`SharedTraffic::check_roles`]: when a player joins a group the server tells both
    /// at once, and the owner's role can arrive a resend (500 ms) after the follower's first hit.
    pub followers: HashMap<u16, u16>,
}

/// Whether `l` is the look patrol car `model` was sent with.
fn look_ok(model: u64, l: &gottwoapples_coop_proto::TrafficLook) -> bool {
    patrol_look(model) == *l
}

fn close(a: [f32; 3], b: [f32; 3], tol: f32) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() <= tol)
}

fn heading_close(a: f32, b: f32, tol: f32) -> bool {
    let mut d = (a - b).rem_euclid(360.0);
    if d > 180.0 {
        d = 360.0 - d;
    }
    d < tol
}

impl SharedTraffic {
    pub fn log_report(&mut self, owner: u16, cars: Vec<TrafficCar>, peds: Option<Vec<TrafficPed>>) {
        let q = self.sent.entry(owner).or_default();
        if q.len() >= 64 {
            q.pop_front();
        }
        q.push_back((cars, peds));
    }

    /// Checks a message a follower (`to`) got against what its owner sent: Ok(records checked),
    /// Err(what differs).
    pub fn check(&self, to: u16, m: &TrafficMsg) -> Result<u64, String> {
        let round1 = self.round1.contains(&to);
        if round1 != (m.kind == ListKind::Whole) {
            return Err(format!("player {to} (round 1 build: {round1}) was sent a {:?} list", m.kind));
        }
        let (max_cars, max_peds) = if round1 { (MAX_CARS, MAX_PEDS) } else { (DEFAULT_CARS, DEFAULT_PEDS) };
        if m.cars.len() > max_cars || m.peds.as_ref().is_some_and(|p| p.len() > max_peds) {
            return Err(format!("a list from player {} had {} cars and {:?} pedestrians, over the caps", m.owner, m.cars.len(), m.peds.as_ref().map(Vec::len)));
        }
        let Some(q) = self.sent.get(&m.owner) else { return Ok(0) };
        let mut n = 0;
        for c in &m.cars {
            if let Some(l) = &c.look
                && (round1 || !look_ok(c.model, l))
            {
                return Err(format!("car {} of player {} came with a look it was never sent with (round 1 build: {round1})", c.id, m.owner));
            }
            if !q.iter().any(|(cars, _)| cars.iter().any(|s| s.model == c.model)) {
                return Err(format!("car {} (model {:#x}) came with player {}'s traffic but was never in it", c.id, c.model, m.owner));
            }
            let Some(s) = q.iter().rev().find_map(|(cars, _)| cars.iter().find(|s| s.model == c.model && s.pos == c.pos)) else { continue };
            let rot_ok = (0..4).all(|i| (s.rot[i] - c.rot[i]).abs() < 2e-3) || (0..4).all(|i| (s.rot[i] + c.rot[i]).abs() < 2e-3);
            if !rot_ok
                || !close(s.vel, c.vel, 0.006)
                || s.flags & !tflag::ADOPTED != c.flags
                || s.steering != c.steering
                || s.driver_model != c.driver_model
                || s.status != c.status
                || s.siren != c.siren
            {
                return Err(format!("car {} of player {} arrived changed: sent {s:?}, got {c:?}", c.id, m.owner));
            }
            n += 1;
        }
        for p in m.peds.iter().flatten() {
            let found = q.iter().rev().filter_map(|(_, peds)| peds.as_ref()).take(6).flatten().find(|s| s.model == p.model && s.pos == p.pos);
            match found {
                Some(s) if heading_close(s.heading, p.heading, 0.006) && s.flags & !tflag::ADOPTED == p.flags && s.status == p.status => n += 1,
                Some(s) => return Err(format!("pedestrian {} of player {} arrived changed: sent {s:?}, got {p:?}", p.id, m.owner)),
                None => {}
            }
        }
        Ok(n)
    }

    /// The roles the bots believe (player id, role, position) at `now`: two owners near each
    /// other, or a follower of a non-owner, for longer than [`ROLE_SLACK`] are problems.
    pub fn check_roles(&mut self, roles: &[(u16, TrafficRole, [f32; 3])], now: Instant) -> Vec<(String, String)> {
        let mut out = Vec::new();
        self.followers = roles.iter().filter(|(_, r, _)| r.role == RoleKind::Follower).map(|(id, r, _)| (*id, r.owner)).collect();
        let owners: Vec<&(u16, TrafficRole, [f32; 3])> = roles.iter().filter(|(_, r, _)| r.role == RoleKind::Owner).collect();
        let mut pairs = Vec::new();
        for (i, a) in owners.iter().enumerate() {
            for b in &owners[i + 1..] {
                let d = ((a.2[0] - b.2[0]).powi(2) + (a.2[1] - b.2[1]).powi(2)).sqrt();
                if d <= ENTER_M {
                    pairs.push((a.0.min(b.0), a.0.max(b.0)));
                }
            }
        }
        self.two_owners.retain(|k, _| pairs.contains(k));
        for k in pairs {
            let since = *self.two_owners.entry(k).or_insert(now);
            if now.duration_since(since) > ROLE_SLACK {
                out.push(("two-owners".into(), format!("players {} and {} both owned the traffic within 80 m of each other for over {:.1} s", k.0, k.1, ROLE_SLACK.as_secs_f32())));
            }
        }
        let mut bad = Vec::new();
        for (id, r, _) in roles {
            if r.role == RoleKind::Follower && !roles.iter().any(|(o, or, _)| *o == r.owner && or.role == RoleKind::Owner) {
                bad.push(*id);
            }
        }
        self.bad_follow.retain(|k, _| bad.contains(k));
        for id in bad {
            let since = *self.bad_follow.entry(id).or_insert(now);
            if now.duration_since(since) > ROLE_SLACK {
                out.push(("follows-non-owner".into(), format!("player {id} followed a player who did not own any traffic, for over {:.1} s", ROLE_SLACK.as_secs_f32())));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hits_count_from_followers_by_either_sides_latest_role() {
        let t0 = Instant::now();
        let mut b = BotTraffic::new(false);
        let role = |members: Vec<u16>| TrafficRole { role: RoleKind::Owner, owner: 1, members, taken: vec![], round2: true, police: true, server_stats: None };
        b.on_role(role(vec![3, 4]), t0, [0.0; 3]);
        let kill = |attacker: u16, seq: u16| TrafficHits {
            session: 0,
            hits: vec![TrafficHit { id: OWN_KEY_BASE + 1, car: false, kind: hit::KILLED, seq, attacker, ..TrafficHit::default() }],
        };
        // A follower our role names: fine.
        assert!(b.on_hits(&kill(3, 1), 1, &[], t0).is_empty());
        // Player 2 just joined: its role says it follows us, ours is a packet behind. Fine.
        assert!(b.on_hits(&kill(2, 1), 1, &[2], t0).is_empty());
        // A player neither side says follows us: the server passed on what it should not have.
        let p = b.on_hits(&kill(5, 1), 1, &[2], t0);
        assert!(p.len() == 1 && p[0].contains("from player 5"), "{p:?}");
        assert_eq!(b.hits_got, 3, "applied all the same: the problem is what fails the run");
        // And the rules on roles: Ann (2) follows a player who owns, Cat (6) someone who does not.
        let mut sh = SharedTraffic::default();
        let r = |role: RoleKind, owner: u16| TrafficRole { role, owner, members: vec![], taken: vec![], round2: true, police: true, server_stats: None };
        sh.check_roles(&[(1, r(RoleKind::Owner, 1), [0.0; 3]), (2, r(RoleKind::Follower, 1), [0.0; 3]), (6, r(RoleKind::Follower, 9), [0.0; 3])], t0);
        assert_eq!(sh.followers.get(&2), Some(&1));
        assert_eq!(sh.followers.get(&6), Some(&9));
        assert!(!sh.followers.contains_key(&1));
    }
}
