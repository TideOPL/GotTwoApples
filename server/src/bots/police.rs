// SPDX-License-Identifier: GPL-3.0-or-later
//! The bots' police scenario (`--police`, with `--traffic`): one bot is wanted. Like the trainer,
//! it reports the units its own wanted level brought (three patrol cars circling it with their
//! siren on and their look, four officers on foot) in dispatch sets ten times a second, whatever
//! its traffic role: it joins after the first bot, so it follows that bot's traffic most of the
//! run, and its cops must still be shared (never swept, never the owner's traffic). Looks ride on
//! the first reports and every two seconds, as the trainer sends them.
//!
//! The other bots that know police check every unit that arrives against what the wanted bot
//! sent (model, position, flags, siren, look), that each of them got every car's look, and now
//! and then "shoot" the officer copy nearest to them (a kill, sent three times): the hit must
//! reach the wanted bot, which marks the officer dead in its next sets, so the kill comes back.
//! The older build (each fourth bot) must never get a dispatch packet, nobody may get their own
//! units back, and dispatched units must never show up in anyone's traffic.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use gottwoapples_coop_proto::traffic::{DISPATCH_RANGE_M, MAX_DISPATCH_CARS, MAX_DISPATCH_PEDS, SetAssembler, hit, pstat, tflag};
use gottwoapples_coop_proto::{
    ListKind, RoleKind, TrafficCar, TrafficHit, TrafficHits, TrafficLook, TrafficMsg, TrafficPed, TrafficPedStatus, client::Client,
    client::quat_from_heading, seq_newer,
};

/// The wanted bot's unit keys start here (clear of its traffic keys, which start at 50 000, and
/// of the server ids it is shown).
pub const KEY_BASE: u16 = 40_000;
const CARS: u16 = 3;
const OFFICERS: u16 = 4;
const REPORT_EVERY: Duration = Duration::from_millis(100);
/// Looks go with the first reports and then every this many.
const LOOK_FIRST: u64 = 3;
const LOOK_EVERY_REPORTS: u64 = 20;
/// Shooters: a kill this often, sent this many times this far apart.
const HIT_EVERY: Duration = Duration::from_millis(1200);
const HIT_REPEATS: u32 = 3;
const HIT_REPEAT_EVERY: Duration = Duration::from_millis(100);

/// The look of the wanted bot's patrol car `k` (a kit, a preset and a few parts: livery, light
/// bar, push bar...).
pub fn unit_look(k: u16) -> TrafficLook {
    let parts: Vec<(u32, u32)> = (0..6u32).map(|i| (0x51A0 + i, 0x0C0B_0000 + u32::from(k) * 16 + i)).collect();
    TrafficLook::new(0x0B0C_0001, 0x9E5E_7000 + u32::from(k), &parts)
}

fn unit_car(idx: usize, k: u16, centre: [f32; 3], t: f32) -> TrafficCar {
    let r = 25.0 + f32::from(k) * 6.0;
    let w = 9.0 / r;
    let a = w * t + f32::from(k) * 2.1;
    let vel = [-r * w * a.sin(), r * w * a.cos(), 0.0];
    TrafficCar {
        id: KEY_BASE + k,
        model: 0x0C0B_0000_0000 | ((idx as u64) << 16) | u64::from(k),
        pos: [centre[0] + r * a.cos(), centre[1] + r * a.sin(), centre[2]],
        rot: quat_from_heading((-vel[0]).atan2(vel[1]).to_degrees()),
        vel,
        steering: -15,
        flags: tflag::HAS_DRIVER | tflag::LAW | tflag::DISPATCHED | tflag::HAS_LOOK | tflag::LIGHTS,
        driver_model: 0x0C0B_D000 | u64::from(k),
        siren: 1 + (k % 3) as u8,
        ..TrafficCar::default()
    }
}

fn officer(idx: usize, k: u16, centre: [f32; 3], t: f32) -> TrafficPed {
    let r = 6.0 + f32::from(k);
    let w = 1.2 / r;
    let a = w * t + f32::from(k);
    let vel = [-r * w * a.sin(), r * w * a.cos()];
    TrafficPed {
        id: KEY_BASE + 100 + k,
        model: 0x0C0F_0000_0000 | ((idx as u64) << 16) | u64::from(k),
        pos: [centre[0] + r * a.cos(), centre[1] + r * a.sin(), centre[2]],
        heading: gottwoapples_coop_proto::traffic::wrap_heading((-vel[0]).atan2(vel[1]).to_degrees()),
        vel,
        flags: tflag::LAW | tflag::DISPATCHED,
        status: TrafficPedStatus::default(),
    }
}

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

/// A bot's side of the police scenario.
#[derive(Default)]
pub struct BotPolice {
    /// This bot is wanted: it reports its units.
    pub wanted: bool,
    /// Plays a build without police.
    pub old_build: bool,
    next_report: Option<Instant>,
    pub reports: u64,
    /// Dispatch reports sent while it followed someone's traffic.
    pub reports_as_follower: u64,
    /// Wanted bot: officers killed (key → time on its clock they died at), hits got (once each).
    dead: HashMap<u16, f32>,
    hits_seen: HashSet<(u16, u16)>,
    pub hits_got: u64,
    /// Receivers: per wanted player, the newest seq used, the parts, and the units shown.
    last_seq: HashMap<u16, u16>,
    asm: HashMap<u16, SetAssembler>,
    pub cars: HashMap<u16, TrafficCar>,
    pub peds: HashMap<u16, TrafficPed>,
    pub sets: u64,
    pub parts: u64,
    pub checked: u64,
    /// Receivers: the units whose look arrived.
    pub looks_got: HashSet<u16>,
    /// Receivers: when it was last within range of the wanted bot, and for how long in all.
    pub near_secs: f64,
    near_since: Option<Instant>,
    /// Shooters: kills sent, the next one's seq, the kill being sent, kills waiting to come back,
    /// and kills that came back.
    pub hits_sent: u64,
    hit_seq: u16,
    sending: Option<(TrafficHit, u32, Instant)>,
    next_hit: Option<Instant>,
    waiting_kills: Vec<(u16, Instant)>,
    pub kills_seen: u64,
    started: Option<Instant>,
}

impl BotPolice {
    pub fn new(wanted: bool, old_build: bool) -> Self {
        Self { wanted: wanted && !old_build, old_build, ..Self::default() }
    }

    /// Wanted bot: its dispatch set to send now (every 100 ms), units around `me`.
    pub fn report(&mut self, idx: usize, now: Instant, me: [f32; 3], role: RoleKind, client: &mut Client) -> Option<(Vec<Vec<u8>>, Vec<TrafficCar>, Vec<TrafficPed>)> {
        if !self.wanted || self.next_report.is_some_and(|t| now < t) || !client.is_joined() {
            return None;
        }
        self.next_report = Some(now + REPORT_EVERY);
        let t = now.duration_since(*self.started.get_or_insert(now)).as_secs_f32();
        let with_look = self.reports < LOOK_FIRST || self.reports % LOOK_EVERY_REPORTS == 0;
        self.reports += 1;
        if role == RoleKind::Follower {
            self.reports_as_follower += 1;
        }
        let cars: Vec<TrafficCar> = (1..=CARS)
            .map(|k| TrafficCar { look: with_look.then(|| unit_look(k)), ..unit_car(idx, k, me, t) })
            .collect();
        let dead = &self.dead;
        let peds: Vec<TrafficPed> = (1..=OFFICERS)
            .map(|k| match dead.get(&(KEY_BASE + 100 + k)) {
                Some(&died) => {
                    let p = officer(idx, k, me, died);
                    TrafficPed { vel: [0.0; 2], flags: p.flags | tflag::DEAD, status: TrafficPedStatus { bits: pstat::HAVE | pstat::DEAD, health: 0 }, ..p }
                }
                None => officer(idx, k, me, t),
            })
            .collect();
        let packets = client.dispatch_report_set(&cars, &peds);
        (!packets.is_empty()).then_some((packets, cars, peds))
    }

    /// Wanted bot: hits on its units. Returns problems.
    pub fn on_hits(&mut self, h: &[TrafficHit], me: u16) -> Vec<String> {
        let mut problems = Vec::new();
        if !self.wanted {
            problems.push(format!("player {me} got hits on police units it never reported"));
            return problems;
        }
        let t = self.started.map_or(0.0, |s| s.elapsed().as_secs_f32());
        for x in h {
            if x.attacker == 0 || x.attacker == me {
                problems.push(format!("a hit on player {me}'s police came from player {}", x.attacker));
            }
            if x.car || x.kind != hit::KILLED || !self.hits_seen.insert((x.attacker, x.seq)) {
                continue;
            }
            if !(KEY_BASE + 101..=KEY_BASE + 100 + OFFICERS).contains(&x.id) {
                problems.push(format!("a hit on player {me}'s police named key {}, not one of its officers", x.id));
                continue;
            }
            self.hits_got += 1;
            self.dead.entry(x.id).or_insert(t);
        }
        problems
    }

    /// Receivers: a dispatch set part. Returns problems.
    pub fn on_dispatch(&mut self, m: &TrafficMsg, me: u16) -> Vec<String> {
        let mut problems = Vec::new();
        if self.old_build {
            problems.push(format!("player {me} plays a build without police but was sent a dispatch list"));
            return problems;
        }
        if m.owner == me {
            problems.push(format!("player {me} was sent its own police units back"));
            return problems;
        }
        let ListKind::Part { part, parts } = m.kind else {
            problems.push(format!("player {me} was sent a dispatch list of kind {:?}, not a part of a set", m.kind));
            return problems;
        };
        self.parts += 1;
        if self.last_seq.get(&m.owner).is_some_and(|&l| seq_newer(l, m.seq)) {
            return problems;
        }
        self.last_seq.insert(m.owner, m.seq);
        for c in &m.cars {
            if c.look.is_some() {
                self.looks_got.insert(c.id);
            }
            self.cars.insert(c.id, *c);
        }
        for p in m.peds.iter().flatten() {
            self.peds.insert(p.id, *p);
        }
        let (peds_now, mut seen) = (&self.peds, 0);
        self.waiting_kills.retain(|(id, _)| {
            let back = peds_now.get(id).is_some_and(|p| p.flags & tflag::DEAD != 0 && p.status.has(pstat::DEAD));
            seen += u64::from(back);
            !back
        });
        self.kills_seen += seen;
        if let Some((cars, peds)) = self.asm.entry(m.owner).or_default().add(m.seq, part, parts, m.cars.clone(), m.peds.clone()) {
            self.sets += 1;
            if cars.len() > MAX_DISPATCH_CARS || peds.as_ref().is_some_and(|p| p.len() > MAX_DISPATCH_PEDS) {
                problems.push(format!("player {me} was sent a dispatch set of {} cars, over the cap", cars.len()));
            }
            self.cars.retain(|id, _| cars.iter().any(|c| c.id == *id));
            if let Some(peds) = peds {
                self.peds.retain(|id, _| peds.iter().any(|p| p.id == *id));
            }
        }
        problems
    }

    /// Receivers: time spent near the wanted bot (for the end checks).
    pub fn track_near(&mut self, near: bool, now: Instant) {
        match (near, self.near_since) {
            (true, None) => self.near_since = Some(now),
            (false, Some(t)) => {
                self.near_secs += now.duration_since(t).as_secs_f64();
                self.near_since = None;
            }
            _ => {}
        }
    }

    pub fn near_total(&self, end: Instant) -> f64 {
        self.near_secs + self.near_since.map_or(0.0, |t| end.duration_since(t).as_secs_f64())
    }

    /// Shooters: the kill to send now, if any (the officer copy nearest to `me`, three times).
    pub fn hit_due(&mut self, now: Instant, me: [f32; 3], client: &mut Client) -> Option<Vec<u8>> {
        if self.wanted || self.old_build || self.sets == 0 {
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
}

/// Splits hits a bot got into (traffic hits, police hits): police keys are the wanted bot's.
pub fn split_hits(h: &TrafficHits) -> (TrafficHits, Vec<TrafficHit>) {
    let (police, traffic): (Vec<TrafficHit>, Vec<TrafficHit>) = h.hits.iter().partition(|x| (KEY_BASE..KEY_BASE + 1000).contains(&x.id));
    (TrafficHits { session: h.session, hits: traffic }, police)
}

/// What the bots share about police.
#[derive(Default)]
pub struct SharedPolice {
    /// The wanted player, and its recent sets.
    pub wanted: Option<u16>,
    sent: VecDeque<(Vec<TrafficCar>, Vec<TrafficPed>)>,
    /// Unit models, to spot them in traffic.
    pub models: HashSet<u64>,
}

impl SharedPolice {
    pub fn log_report(&mut self, wanted: u16, cars: Vec<TrafficCar>, peds: Vec<TrafficPed>) {
        self.wanted = Some(wanted);
        self.models.extend(cars.iter().map(|c| c.model).chain(peds.iter().map(|p| p.model)));
        if self.sent.len() >= 64 {
            self.sent.pop_front();
        }
        self.sent.push_back((cars, peds));
    }

    /// Checks a dispatch part against what the wanted bot sent: Ok(records checked).
    pub fn check(&self, m: &TrafficMsg) -> Result<u64, String> {
        if self.wanted != Some(m.owner) {
            return Err(format!("a dispatch list came for player {}, who is not the wanted bot", m.owner));
        }
        let mut n = 0;
        for c in &m.cars {
            if c.flags & tflag::DISPATCHED == 0 {
                return Err(format!("dispatched car {} arrived without the dispatched flag", c.id));
            }
            if let Some(l) = c.look
                && (1..=CARS).all(|k| unit_look(k) != l)
            {
                return Err(format!("dispatched car {} arrived with a look the wanted bot never sent: {l:?}", c.id));
            }
            let Some(s) = self.sent.iter().rev().find_map(|(cars, _)| cars.iter().find(|s| s.model == c.model && s.pos == c.pos)) else { continue };
            if s.flags != c.flags || s.siren != c.siren || s.driver_model != c.driver_model || c.look.is_some_and(|l| Some(l) != Some(unit_look((s.model & 0xFFFF) as u16))) {
                return Err(format!("dispatched car {} arrived changed: sent {s:?}, got {c:?}", c.id));
            }
            n += 1;
        }
        for p in m.peds.iter().flatten() {
            if let Some(s) = self.sent.iter().rev().take(8).find_map(|(_, peds)| peds.iter().find(|s| s.model == p.model && s.pos == p.pos)) {
                if s.flags != p.flags || s.status != p.status {
                    return Err(format!("officer {} arrived changed: sent {s:?}, got {p:?}", p.id));
                }
                n += 1;
            }
        }
        Ok(n)
    }

    /// A traffic message must never carry dispatched units.
    pub fn check_traffic(&self, m: &TrafficMsg) -> Result<(), String> {
        let bad = m.cars.iter().find(|c| c.flags & tflag::DISPATCHED != 0 || self.models.contains(&c.model)).map(|c| c.model);
        let bad = bad.or_else(|| m.peds.iter().flatten().find(|p| p.flags & tflag::DISPATCHED != 0 || self.models.contains(&p.model)).map(|p| p.model));
        match bad {
            Some(model) => Err(format!("a dispatched unit (model {model:#x}) came in player {}'s traffic", m.owner)),
            None => Ok(()),
        }
    }
}

/// Whether a receiver at `me` is near enough the wanted bot at `wanted` to be sent its units.
pub fn in_range(me: [f32; 3], wanted: [f32; 3]) -> bool {
    dist2(me, wanted) <= (DISPATCH_RANGE_M * 0.9).powi(2)
}
