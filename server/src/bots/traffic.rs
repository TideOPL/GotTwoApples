//! The bots' shared-traffic scenario (`--traffic`): every bot shares traffic. A bot the server
//! makes an owner reports a made-up street around it (cars driving circles, parked cars, people
//! walking), more than the budget, nearest to its group first; followers keep what arrives and
//! check it against what the owner sent. A follower that becomes owner takes its copies over (as
//! the trainer does) and reports them with the ids it was shown, so the others' copies keep their
//! ids. Partway through, the owner walks away (teleports 1 km off) and later comes back.
//!
//! Checks: what a follower gets is what the owner sent (model, position, rotation, speed, flags),
//! within the budget and at most 10 lists a second; never two owners within 80 m of each other for
//! long, never a follower of someone who is not an owner for long; when the owner leaves, another
//! bot takes over and the followers keep most of their copies' ids; the owner who comes back
//! follows the new owner.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use tides_coop_proto::traffic::{ENTER_M, MAX_CARS, MAX_PEDS, nearest_first, tflag};
use tides_coop_proto::{RoleKind, TrafficCar, TrafficMsg, TrafficPed, TrafficRole, client::Client, client::quat_from_heading};

/// How long a bot's view of the roles may disagree with the rules (a role packet lost, or still on
/// its way) before it is a problem.
pub const ROLE_SLACK: Duration = Duration::from_millis(2500);
/// Own made-up traffic: more than the budget, so the cut is exercised.
const OWN_CARS: u16 = 20;
const OWN_PEDS: u16 = 14;
/// Own keys start here, clear of the server ids taken-over copies are reported with.
const OWN_KEY_BASE: u16 = 50_000;
const REPORT_EVERY: Duration = Duration::from_millis(100);

/// A bot's side of shared traffic.
#[derive(Default)]
pub struct BotTraffic {
    pub role: TrafficRole,
    /// Owner: where its made-up street is, and since when.
    street: Option<([f32; 3], Instant)>,
    /// Owner: copies it took over when it became owner (keyed by the id it was shown), moved on by
    /// their speed.
    adopted: Vec<(TrafficCar, Instant)>,
    adopted_peds: Vec<(TrafficPed, Instant)>,
    next_report: Option<Instant>,
    reports: u64,
    /// Follower: whose copies it shows, the newest seq used, and the copies.
    shown_owner: u16,
    last_seq: Option<u16>,
    pub cars: HashMap<u16, TrafficCar>,
    pub peds: HashMap<u16, TrafficPed>,
    /// When the copies were last updated.
    copies_at: Option<Instant>,
    /// Lists received (with cars), and records checked against what their owner sent.
    pub lists: u64,
    pub checked: u64,
    /// Time spent as a follower, for the rate check.
    pub follower_since: Option<Instant>,
    pub follower_secs: f64,
    /// Walked away (the leaver), until when.
    pub away: bool,
}

/// A made-up car of owner bot `idx`: drives a circle, or stands parked.
fn own_car(idx: usize, key: u16, centre: [f32; 3], t: f32) -> TrafficCar {
    let k = f32::from(key);
    let model = 0x7AF0_0000_0000 | ((idx as u64) << 16) | u64::from(key);
    let r = 15.0 + k * 9.0;
    let c = [centre[0] + (k * 1.7).sin() * 20.0, centre[1] + (k * 2.3).cos() * 20.0, centre[2]];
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
        flags: tflag::HAS_DRIVER | if key % 2 == 0 { tflag::LIGHTS } else { 0 },
        driver_model: 0xD7_0000 | u64::from(key),
    }
}

/// A made-up pedestrian of owner bot `idx`: walks a small circle.
fn own_ped(idx: usize, key: u16, centre: [f32; 3], t: f32) -> TrafficPed {
    let k = f32::from(key);
    let r = 3.0 + k;
    let c = [centre[0] - 10.0 + k * 4.0, centre[1] + (k * 1.3).sin() * 25.0, centre[2]];
    let w = 1.4 / r;
    let a = w * t + k;
    let vel = [-r * w * a.sin(), r * w * a.cos()];
    TrafficPed {
        id: OWN_KEY_BASE + key,
        model: 0x7AE0_0000_0000 | ((idx as u64) << 16) | u64::from(key),
        pos: [c[0] + r * a.cos(), c[1] + r * a.sin(), c[2]],
        heading: tides_coop_proto::traffic::wrap_heading((-vel[0]).atan2(vel[1]).to_degrees()),
        vel,
        flags: 0,
    }
}

fn moved(p: [f32; 3], v: [f32; 3], dt: f32) -> [f32; 3] {
    [p[0] + v[0] * dt, p[1] + v[1] * dt, p[2] + v[2] * dt]
}

impl BotTraffic {
    /// A new role from the server.
    pub fn on_role(&mut self, r: TrafficRole, now: Instant, my_pos: [f32; 3]) {
        let was = self.role.role;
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
        }
        if r.role == RoleKind::Owner && self.street.is_none() {
            self.street = Some((my_pos, now));
        }
        if r.role == RoleKind::Solo {
            self.street = None;
            self.adopted.clear();
            self.adopted_peds.clear();
        }
        self.role = r;
    }

    /// A list from the server: kept when it is our owner's and not older than the last one.
    /// Returns the copies' ids before (of the kinds this list carries), when it starts a new
    /// owner's.
    pub fn on_msg(&mut self, m: &TrafficMsg, now: Instant) -> Option<(u16, Vec<u16>)> {
        if self.role.role != RoleKind::Follower || m.owner != self.role.owner {
            return None;
        }
        let mut swapped = None;
        if m.owner != self.shown_owner {
            let peds = m.peds.is_some().then_some(&self.peds).into_iter().flat_map(HashMap::keys);
            let before: Vec<u16> = self.cars.keys().chain(peds).copied().collect();
            swapped = Some((self.shown_owner, before));
            self.shown_owner = m.owner;
            self.last_seq = None;
        } else if self.last_seq.is_some_and(|l| tides_coop_proto::seq_newer(l, m.seq)) {
            return None;
        }
        self.last_seq = Some(m.seq);
        self.lists += 1;
        self.cars = m.cars.iter().map(|c| (c.id, *c)).collect();
        if let Some(peds) = &m.peds {
            self.peds = peds.iter().map(|p| (p.id, *p)).collect();
        }
        self.copies_at = Some(now);
        swapped
    }

    /// The report to send now, when we own a group: own street and taken-over copies, nearest to
    /// the group (`points`) first.
    pub fn report(&mut self, idx: usize, now: Instant, points: &[[f32; 3]], client: &mut Client) -> Option<(Vec<u8>, Vec<TrafficCar>, Option<Vec<TrafficPed>>)> {
        if self.role.role != RoleKind::Owner || self.away {
            self.next_report = None;
            return None;
        }
        if self.next_report.is_some_and(|t| now < t) {
            return None;
        }
        self.next_report = Some(now + REPORT_EVERY);
        let (centre, since) = self.street?;
        let t = now.duration_since(since).as_secs_f32();
        // Taken-over copies first (a new owner's game fills in around them only later), then the
        // own street.
        let mut cars: Vec<TrafficCar> =
            self.adopted.iter().map(|(c, at)| TrafficCar { pos: moved(c.pos, c.vel, now.duration_since(*at).as_secs_f32()), flags: c.flags | tflag::ADOPTED, ..*c }).collect();
        nearest_first(&mut cars, |c| c.pos, points, MAX_CARS);
        let mut own: Vec<TrafficCar> = (1..=OWN_CARS).map(|k| own_car(idx, k, centre, t)).collect();
        nearest_first(&mut own, |c| c.pos, points, MAX_CARS - cars.len());
        cars.extend(own);
        self.reports += 1;
        let peds = (self.reports % 2 == 1).then(|| {
            let mut peds: Vec<TrafficPed> = self
                .adopted_peds
                .iter()
                .map(|(p, at)| TrafficPed {
                    pos: moved(p.pos, [p.vel[0], p.vel[1], 0.0], now.duration_since(*at).as_secs_f32()),
                    flags: p.flags | tflag::ADOPTED,
                    ..*p
                })
                .collect();
            nearest_first(&mut peds, |p| p.pos, points, MAX_PEDS);
            let mut own: Vec<TrafficPed> = (1..=OWN_PEDS).map(|k| own_ped(idx, k, centre, t)).collect();
            nearest_first(&mut own, |p| p.pos, points, MAX_PEDS - peds.len());
            peds.extend(own);
            peds
        });
        let bytes = client.traffic_report(&cars, peds.as_deref())?;
        Some((bytes, cars, peds))
    }
}

/// What the bots share about traffic.
#[derive(Default)]
pub struct SharedTraffic {
    /// Each owner's recent reports (player id → (seq, cars, peds)).
    sent: HashMap<u16, VecDeque<(u16, Vec<TrafficCar>, Option<Vec<TrafficPed>>)>>,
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
}

fn close(a: [f32; 3], b: [f32; 3], tol: f32) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() <= tol)
}

impl SharedTraffic {
    pub fn log_report(&mut self, owner: u16, seq: u16, cars: Vec<TrafficCar>, peds: Option<Vec<TrafficPed>>) {
        let q = self.sent.entry(owner).or_default();
        if q.len() >= 64 {
            q.pop_front();
        }
        q.push_back((seq, cars, peds));
    }

    /// Checks a list a follower got against what its owner sent: Err(what differs).
    pub fn check(&self, m: &TrafficMsg) -> Result<u64, String> {
        if m.cars.len() > MAX_CARS || m.peds.as_ref().is_some_and(|p| p.len() > MAX_PEDS) {
            return Err(format!("a list from player {} had {} cars and {:?} pedestrians, over the budget", m.owner, m.cars.len(), m.peds.as_ref().map(Vec::len)));
        }
        let Some(q) = self.sent.get(&m.owner) else { return Ok(0) };
        let Some((_, cars, _)) = q.iter().rev().find(|(s, _, _)| *s == m.seq) else { return Ok(0) };
        let mut n = 0;
        for c in &m.cars {
            let Some(s) = cars.iter().find(|s| s.model == c.model) else {
                return Err(format!("car {} (model {:#x}) came with player {}'s list {} but was not in it", c.id, c.model, m.owner, m.seq));
            };
            let rot_ok = (0..4).all(|i| (s.rot[i] - c.rot[i]).abs() < 2e-3) || (0..4).all(|i| (s.rot[i] + c.rot[i]).abs() < 2e-3);
            if s.pos != c.pos || !rot_ok || !close(s.vel, c.vel, 0.006) || s.flags & !tflag::ADOPTED != c.flags || s.steering != c.steering || s.driver_model != c.driver_model {
                return Err(format!("car {} of player {} arrived changed: sent {s:?}, got {c:?}", c.id, m.owner));
            }
            n += 1;
        }
        for p in m.peds.iter().flatten() {
            let found = q.iter().rev().filter_map(|(_, _, peds)| peds.as_ref()).take(6).flatten().find(|s| s.model == p.model && s.pos == p.pos);
            match found {
                Some(s) if (s.heading - p.heading).abs() < 0.006 && s.flags & !tflag::ADOPTED == p.flags => n += 1,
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
