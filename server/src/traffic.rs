//! Shared traffic on the server: who owns the traffic where ([`regroup`]), the owners' cars and
//! pedestrians with server ids ([`TrafficEnt`]), and what each follower is sent. Police: each
//! player's dispatched units live in the same store (flagged [`TrafficEnt::dispatched`]), and
//! [`LookLedger`] keeps car looks from being sent to a player more often than needed.
//!
//! The rules are in the protocol crate's docs (`tides_coop_proto`, "Traffic" and "Police").

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tides_coop_proto::traffic::{
    DEFAULT_CARS, DEFAULT_PEDS, ENTER_M, LEAVE_M, LOOK_EVERY_MS, MAX_CARS_SET, MAX_DISPATCH_CARS, MAX_DISPATCH_PEDS, MAX_PEDS_SET,
    SetAssembler, nearest_first, tflag,
};
use tides_coop_proto::{RoleKind, TrafficCar, TrafficLink, TrafficPed, TrafficRole};

/// How long an owner's traffic is kept after it stops owning (so the next owner can take the
/// copies over with the same ids), and after its last report.
pub const TRAFFIC_GRACE: Duration = Duration::from_secs(3);
/// How long a traffic car a player took is remembered after its owner last reported it.
pub const TAKEN_KEEP: Duration = Duration::from_secs(5);
/// Roles are sent again this often (and at once when they change).
pub const ROLE_EVERY: Duration = Duration::from_millis(500);
/// Cars are passed on at most this often per owner (10 Hz, a little early for tick jitter).
pub const CARS_EVERY: Duration = Duration::from_millis(95);
/// Pedestrians are passed on at most this often per owner (5 Hz).
pub const PEDS_EVERY: Duration = Duration::from_millis(195);
/// A follower's hit on a copy further than this from it is dropped (m).
pub const HIT_RANGE_M: f32 = 250.0;
/// Hits a follower may send a second; packets of traffic reports an owner may send a second.
pub const HITS_PER_SECOND: u32 = 30;
pub const REPORTS_PER_SECOND: u32 = 120;

/// What round 2 followers are sent (the server's `traffic_*` settings).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// Cars and pedestrians an owner may share, and a follower is sent (nearest to it first).
    pub cars: usize,
    pub peds: usize,
    /// Whole sets (every car and pedestrian) at most this often per owner.
    pub set_every: Duration,
    /// Updates (cars that moved, near the follower) at most this often per owner.
    pub update_every: Duration,
    /// Updates carry the cars within this of the follower (m).
    pub near_m: f32,
    /// Bytes a second each follower may be sent at most (updates are dropped first).
    pub bytes_per_sec: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            cars: DEFAULT_CARS,
            peds: DEFAULT_PEDS,
            set_every: Duration::from_millis(95),
            update_every: Duration::from_millis(45),
            near_m: 150.0,
            bytes_per_sec: 48_000,
        }
    }
}

impl Limits {
    /// From settings: caps (clamped to what a set may hold), sets and updates a second, KB/s.
    pub fn new(cars: usize, peds: usize, set_hz: u32, update_hz: u32, kbps: u32) -> Self {
        let every = |hz: u32| Duration::from_micros(950_000 / u64::from(hz.clamp(1, 20)));
        Self {
            cars: cars.min(MAX_CARS_SET),
            peds: peds.min(MAX_PEDS_SET),
            set_every: every(set_hz),
            update_every: every(update_hz),
            near_m: Self::default().near_m,
            bytes_per_sec: kbps.clamp(4, 1000) * 1000,
        }
    }
}

/// A byte budget that fills continuously (one follower's traffic stream), holding at most a
/// second's worth (never less than [`ByteBudget::MIN_HOLD`], so one whole set always fits).
#[derive(Clone, Copy, Debug, Default)]
pub struct ByteBudget {
    tokens: f64,
    at: Option<Instant>,
}

impl ByteBudget {
    pub const MIN_HOLD: f64 = 16_000.0;

    /// Whether `n` bytes may be sent now with `reserve` bytes still left after them; taken off
    /// when so.
    pub fn take(&mut self, now: Instant, rate: u32, n: usize, reserve: usize) -> bool {
        let rate = f64::from(rate);
        let hold = rate.max(Self::MIN_HOLD);
        self.tokens = match self.at {
            Some(t) => (self.tokens + now.saturating_duration_since(t).as_secs_f64() * rate).min(hold),
            None => hold,
        };
        self.at = Some(now);
        if self.tokens >= (n + reserve) as f64 {
            self.tokens -= n as f64;
            true
        } else {
            false
        }
    }
}

/// A sharing player, for [`regroup`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub id: u16,
    pub pos: [f32; 3],
    /// When they arrived in the area they are in (smaller = earlier): the first arrival owns.
    pub since: u64,
    /// Their group's owner so far (0 = none yet).
    pub owner: u16,
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// The owner of each player's group from now on (same order as `slots`; a player who owns its
/// group, alone or not, gets its own id).
///
/// 1. Each group so far is split into parts whose members are linked by gaps of at most
///    [`LEAVE_M`]. The part with the owner keeps it; any other part (or every part, when the owner
///    is gone) is owned by its member nearest the part's centre.
/// 2. Groups with members within [`ENTER_M`] of each other merge, owned by whichever owner arrived
///    in its area first (lower id on a tie).
pub fn regroup(slots: &[Slot]) -> Vec<u16> {
    let n = slots.len();
    let d = |a: usize, b: usize| dist(slots[a].pos, slots[b].pos);
    let key: Vec<u16> = slots.iter().map(|s| if s.owner != 0 { s.owner } else { s.id }).collect();
    let mut owner = vec![0u16; n];
    let mut done = vec![false; n];
    for i in 0..n {
        if done[i] {
            continue;
        }
        let mut left: Vec<usize> = (0..n).filter(|&j| !done[j] && key[j] == key[i]).collect();
        left.reverse();
        while let Some(start) = left.pop() {
            let mut part = vec![start];
            let mut k = 0;
            while k < part.len() {
                let c = part[k];
                let mut m = 0;
                while m < left.len() {
                    if d(c, left[m]) <= LEAVE_M {
                        part.push(left.remove(m));
                    } else {
                        m += 1;
                    }
                }
                k += 1;
            }
            let own = match part.iter().find(|&&j| slots[j].id == key[i]) {
                Some(&j) => slots[j].id,
                None => {
                    let len = part.len() as f32;
                    let mut c = [0.0f32; 3];
                    for &j in &part {
                        for (a, v) in c.iter_mut().zip(slots[j].pos) {
                            *a += v / len;
                        }
                    }
                    let best = part
                        .iter()
                        .min_by(|&&a, &&b| dist(slots[a].pos, c).total_cmp(&dist(slots[b].pos, c)).then(slots[a].id.cmp(&slots[b].id)))
                        .copied()
                        .unwrap_or(start);
                    slots[best].id
                }
            };
            for &j in &part {
                owner[j] = own;
                done[j] = true;
            }
        }
    }
    let since_of = |id: u16| slots.iter().find(|s| s.id == id).map_or(u64::MAX, |s| s.since);
    loop {
        let mut pair = None;
        'find: for a in 0..n {
            for b in a + 1..n {
                if owner[a] != owner[b] && d(a, b) <= ENTER_M {
                    pair = Some((owner[a], owner[b]));
                    break 'find;
                }
            }
        }
        let Some((oa, ob)) = pair else { break };
        let (win, lose) = if (since_of(oa), oa) <= (since_of(ob), ob) { (oa, ob) } else { (ob, oa) };
        for o in &mut owner {
            if *o == lose {
                *o = win;
            }
        }
    }
    owner
}

/// A player's part in traffic sharing.
#[derive(Clone, Debug, Default)]
pub struct PlayerTraffic {
    /// Their client knows the traffic packets (it sent a capability record).
    pub capable: bool,
    /// Their "Share Traffic" setting.
    pub sharing: bool,
    /// Where their current area started, and when they got there.
    pub anchor: Option<([f32; 3], Instant)>,
    /// Their group's owner (themselves when they own it; 0 = not in a group).
    pub owner: u16,
    pub role: RoleKind,
    /// The other players of their group.
    pub members: Vec<u16>,
    /// The role last sent, and when.
    pub sent: Option<(TrafficRole, Instant)>,
    /// The last accepted report's seq (owners).
    pub report_seq: Option<u16>,
    /// A car list / pedestrian list came in that followers have not been sent yet.
    pub cars_fresh: bool,
    pub peds_fresh: bool,
    pub last_cars: Option<Instant>,
    pub last_peds: Option<Instant>,
    /// Their client knows round 2 (sets in parts, updates, status, hits).
    pub round2: bool,
    /// Owner: the parts of its sets as they come.
    pub asm: SetAssembler,
    /// Owner: a whole list or a complete set came in since it became the owner. Until then
    /// followers of builds before round 2 are sent nothing: a list made from the first parts of
    /// a new owner's first set would leave out the copies they show (they keep those meanwhile).
    pub whole_in: bool,
    /// Owner: a whole set came in that round 2 followers have not been sent yet, and entries
    /// moved since the last set or update they were sent.
    pub set_fresh: bool,
    pub moved_fresh: bool,
    /// Owner: when its last set, and its last set or update, went to round 2 followers (and
    /// [`Traffic::rev`] then).
    pub last_set: Option<Instant>,
    pub last_pass: Option<Instant>,
    pub pass_rev: Option<u64>,
    /// Owner: seq of the sets and updates passed on to round 2 followers (one run for good).
    pub out_seq: u16,
    /// Follower: what it may still be sent, and the size of the last set made for it.
    pub bytes: ByteBudget,
    pub set_bytes: usize,
    /// Follower: bytes it was sent, and sets / updates left out for want of budget.
    pub sent_bytes: u64,
    pub dropped_sets: u64,
    pub dropped_updates: u64,
    /// Follower: hits it sent that went to the owner, and that were dropped.
    pub hits_passed: u64,
    pub hits_dropped: u64,
    /// Their client knows police (looks, sirens, dispatch).
    pub police: bool,
    /// The looks they were sent lately.
    pub looks: LookLedger,
    /// Their dispatch reports: the last seq, the parts of sets as they come, a complete set that
    /// others have not been sent yet, when it last went out, and the seq of what went out.
    pub dispatch_seq: Option<u16>,
    pub dispatch_asm: SetAssembler,
    pub dispatch_fresh: bool,
    pub last_dispatch: Option<Instant>,
    pub dispatch_out_seq: u16,
    /// Dispatch sets they were sent, and left out for want of budget.
    pub dispatch_sent: u64,
    pub dispatch_dropped: u64,
}

/// The car looks one player was sent lately: a look goes again only when its version changed or
/// [`LOOK_EVERY_MS`] passed (so a lost one comes again).
#[derive(Clone, Debug, Default)]
pub struct LookLedger {
    sent: HashMap<u16, (u32, Instant)>,
}

impl LookLedger {
    /// Takes off `cars` the looks this player had lately (the cars keep [`tflag::HAS_LOOK`]).
    /// Returns the (id, version) of the looks left on, to [`LookLedger::note`] once they are sent.
    pub fn gate(&self, cars: &mut [TrafficCar], now: Instant) -> Vec<(u16, u32)> {
        let every = Duration::from_millis(LOOK_EVERY_MS);
        let mut out = Vec::new();
        for c in cars {
            let Some(l) = c.look else { continue };
            let v = l.version();
            match self.sent.get(&c.id) {
                Some(&(had, at)) if had == v && now.saturating_duration_since(at) < every => c.look = None,
                _ => out.push((c.id, v)),
            }
        }
        out
    }

    /// These looks went out.
    pub fn note(&mut self, sent: &[(u16, u32)], now: Instant) {
        for &(id, v) in sent {
            self.sent.insert(id, (v, now));
        }
        if self.sent.len() > 512 {
            self.sent.retain(|_, (_, at)| now.saturating_duration_since(*at) < Duration::from_secs(10));
        }
    }
}

/// Looks off every car (for builds that do not know them).
pub fn strip_looks(cars: &mut [TrafficCar]) {
    for c in cars {
        c.look = None;
    }
}

/// A car or pedestrian of an owner's game.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Body {
    Car(TrafficCar),
    Ped(TrafficPed),
}

impl Body {
    pub fn pos(&self) -> [f32; 3] {
        match self {
            Self::Car(c) => c.pos,
            Self::Ped(p) => p.pos,
        }
    }

    pub fn is_car(&self) -> bool {
        matches!(self, Self::Car(_))
    }
}

/// One shared car or pedestrian.
#[derive(Clone, Debug)]
pub struct TrafficEnt {
    /// Its server id (from the vehicle id space, so a car a player takes keeps it).
    pub id: u16,
    /// The player whose game it is in.
    pub owner: u16,
    /// That player's own key for it.
    pub key: u16,
    /// As last reported (the id field holds the server id).
    pub body: Body,
    /// The last report that had it.
    pub seen: Instant,
    /// [`Traffic::rev`] when a report last had it.
    pub rev: u64,
    /// Police: one of its owner's dispatched units (sent to everyone near, not traffic).
    pub dispatched: bool,
}

/// A traffic car a player took (got into and registered).
#[derive(Clone, Copy, Debug)]
pub struct Taken {
    pub owner: u16,
    pub key: u16,
    pub vehicle_id: u16,
    pub at: Instant,
}

/// All shared traffic.
#[derive(Clone, Debug)]
pub struct Traffic {
    pub ents: Vec<TrafficEnt>,
    pub taken: Vec<Taken>,
    /// The most cars and pedestrians kept per owner (nearest to its group first, as reported).
    pub caps: (usize, usize),
    /// Counts the reports taken in (what moved since a given one is passed on as an update).
    pub rev: u64,
}

impl Default for Traffic {
    fn default() -> Self {
        Self { ents: Vec::new(), taken: Vec::new(), caps: (DEFAULT_CARS, DEFAULT_PEDS), rev: 0 }
    }
}

impl Traffic {
    /// Takes in a whole set of an owner's (`cars`, and `peds` when the report has them): see
    /// [`Traffic::upsert`]; then what the set no longer has is gone (pedestrians only when it
    /// has a pedestrian list).
    pub fn take_report(
        &mut self,
        owner: u16,
        cars: &[TrafficCar],
        peds: Option<&[TrafficPed]>,
        now: Instant,
        alloc: impl FnMut(&Self) -> u16,
    ) {
        let kept = self.upsert(owner, cars, peds, now, alloc);
        let has_peds = peds.is_some();
        self.ents.retain(|e| e.owner != owner || e.dispatched || kept.contains(&e.id) || (!e.body.is_car() && !has_peds));
    }

    /// Police: takes in a whole set of a player's dispatched units: like [`Traffic::take_report`]
    /// (ids kept from set to set, a unit that was the player's traffic keeps its id), at most
    /// [`MAX_DISPATCH_CARS`] cars and [`MAX_DISPATCH_PEDS`] people; what the set lacks is gone.
    pub fn take_dispatch(&mut self, owner: u16, cars: &[TrafficCar], peds: &[TrafficPed], now: Instant, alloc: impl FnMut(&Self) -> u16) {
        let kept = self.upsert_in(owner, true, cars, Some(peds), now, alloc);
        self.ents.retain(|e| e.owner != owner || !e.dispatched || kept.contains(&e.id));
    }

    /// Takes in entries of an owner's (an update, or a part of a set): entries keep their server
    /// ids from report to report; an entry flagged [`tflag::ADOPTED`] keeps the id it carries
    /// when that id is someone else's; nothing is removed. `alloc` gives a fresh id; new entries
    /// past the caps are left out. Cars a player took are skipped while their owner still
    /// reports them. Returns the server ids of the entries taken in.
    pub fn upsert(
        &mut self,
        owner: u16,
        cars: &[TrafficCar],
        peds: Option<&[TrafficPed]>,
        now: Instant,
        alloc: impl FnMut(&Self) -> u16,
    ) -> Vec<u16> {
        self.upsert_in(owner, false, cars, peds, now, alloc)
    }

    /// [`Traffic::upsert`] into the owner's traffic, or into its dispatched units. An entry moves
    /// between the two with its id. A car's look stays from report to report (reports carry it
    /// only now and then) while the car says it has one.
    fn upsert_in(
        &mut self,
        owner: u16,
        dispatched: bool,
        cars: &[TrafficCar],
        peds: Option<&[TrafficPed]>,
        now: Instant,
        mut alloc: impl FnMut(&Self) -> u16,
    ) -> Vec<u16> {
        let (max_cars, max_peds) = if dispatched { (MAX_DISPATCH_CARS, MAX_DISPATCH_PEDS) } else { (MAX_CARS_SET, MAX_PEDS_SET) };
        let caps = if dispatched { (MAX_DISPATCH_CARS, MAX_DISPATCH_PEDS) } else { self.caps };
        let mut incoming: Vec<(u16, u8, Body)> = cars.iter().take(max_cars).map(|c| (c.id, c.flags, Body::Car(*c))).collect();
        if let Some(peds) = peds {
            incoming.extend(peds.iter().take(max_peds).map(|p| (p.id, p.flags, Body::Ped(*p))));
        }
        let count = |car: bool| self.ents.iter().filter(|e| e.owner == owner && e.body.is_car() == car && e.dispatched == dispatched).count();
        let mut have = [count(false), count(true)];
        self.rev += 1;
        let rev = self.rev;
        let mut kept: Vec<u16> = Vec::new();
        for (key, flags, body) in incoming {
            if let Some(t) = self.taken.iter_mut().find(|t| t.owner == owner && t.key == key && body.is_car()) {
                t.at = now;
                continue;
            }
            let at = self.ents.iter().position(|e| e.owner == owner && e.key == key && e.body.is_car() == body.is_car());
            let at = at.or_else(|| {
                (flags & tflag::ADOPTED != 0 && !dispatched)
                    .then(|| self.ents.iter().position(|e| e.id == key && e.owner != owner && e.body.is_car() == body.is_car() && !e.dispatched))
                    .flatten()
            });
            let i = match at {
                Some(i) => i,
                None => {
                    let car = body.is_car();
                    if have[usize::from(car)] >= if car { caps.0 } else { caps.1 } {
                        continue;
                    }
                    have[usize::from(car)] += 1;
                    let id = alloc(self);
                    self.ents.push(TrafficEnt { id, owner, key, body, seen: now, rev, dispatched });
                    self.ents.len() - 1
                }
            };
            let e = &mut self.ents[i];
            if kept.contains(&e.id) {
                continue;
            }
            e.owner = owner;
            e.key = key;
            e.seen = now;
            e.rev = rev;
            e.dispatched = dispatched;
            let old_look = match e.body {
                Body::Car(c) => c.look,
                Body::Ped(_) => None,
            };
            e.body = match body {
                Body::Car(c) => Body::Car(TrafficCar {
                    id: e.id,
                    flags: c.flags & !tflag::ADOPTED,
                    look: if c.flags & tflag::HAS_LOOK != 0 { c.look.or(old_look) } else { None },
                    ..c
                }),
                Body::Ped(p) => Body::Ped(TrafficPed { id: e.id, flags: p.flags & !tflag::ADOPTED, ..p }),
            };
            kept.push(e.id);
        }
        kept
    }

    /// A traffic car a player gets into and registers: the id the vehicle takes (the car leaves
    /// the traffic), or None when `link` names no traffic car that player may take. A copy can be
    /// taken by a member of its owner's group (`group_owner`), an owner's own car by that owner.
    pub fn take_car(&mut self, player: u16, group_owner: u16, link: TrafficLink, now: Instant) -> Option<u16> {
        let i = self.ents.iter().position(|e| {
            e.body.is_car()
                && match link {
                    TrafficLink::OwnKey(k) => e.owner == player && e.key == k,
                    TrafficLink::Copy(id) => e.id == id && e.owner == group_owner && e.owner != player,
                }
        })?;
        let e = self.ents.remove(i);
        self.taken.push(Taken { owner: e.owner, key: e.key, vehicle_id: e.id, at: now });
        Some(e.id)
    }

    /// Drops what has outlived [`TRAFFIC_GRACE`] since its owner stopped owning (`owning(id)`)
    /// or last reported it, and old taken cars.
    /// Dispatched units go [`TRAFFIC_GRACE`] after their last report, whatever the role.
    pub fn expire(&mut self, now: Instant, owning: impl Fn(u16) -> bool) {
        self.ents.retain(|e| (owning(e.owner) && !e.dispatched) || now.saturating_duration_since(e.seen) <= TRAFFIC_GRACE);
        self.taken.retain(|t| now.saturating_duration_since(t.at) <= TAKEN_KEEP);
    }

    /// Whether `id` is a traffic id.
    pub fn has(&self, id: u16) -> bool {
        self.ents.iter().any(|e| e.id == id)
    }

    /// An owner's cars and pedestrians for a follower at `at`: nearest first, at most
    /// `max_cars` and `max_peds`.
    pub fn lists_for(&self, owner: u16, at: [f32; 3], with_peds: bool, max_cars: usize, max_peds: usize) -> (Vec<TrafficCar>, Option<Vec<TrafficPed>>) {
        let mut cars: Vec<TrafficCar> = self
            .ents
            .iter()
            .filter(|e| e.owner == owner && !e.dispatched)
            .filter_map(|e| match e.body {
                Body::Car(c) => Some(c),
                Body::Ped(_) => None,
            })
            .collect();
        nearest_first(&mut cars, |c| c.pos, &[at], max_cars);
        let peds = with_peds.then(|| {
            let mut peds: Vec<TrafficPed> = self
                .ents
                .iter()
                .filter(|e| e.owner == owner && !e.dispatched)
                .filter_map(|e| match e.body {
                    Body::Ped(p) => Some(p),
                    Body::Car(_) => None,
                })
                .collect();
            nearest_first(&mut peds, |p| p.pos, &[at], max_peds);
            peds
        });
        (cars, peds)
    }

    /// An owner's cars within `radius` of a follower at `at` that its reports moved after
    /// [`Traffic::rev`] was `since` (all of them when None), nearest first, at most `max`.
    pub fn near_for(&self, owner: u16, at: [f32; 3], radius: f32, since: Option<u64>, max: usize) -> Vec<TrafficCar> {
        let r2 = radius * radius;
        let mut cars: Vec<TrafficCar> = self
            .ents
            .iter()
            .filter(|e| e.owner == owner && !e.dispatched && since.is_none_or(|r| e.rev > r))
            .filter_map(|e| match e.body {
                Body::Car(c) if dist(c.pos, at).powi(2) <= r2 => Some(c),
                _ => None,
            })
            .collect();
        nearest_first(&mut cars, |c| c.pos, &[at], max);
        cars
    }

    /// The owner's key of shared entity `id` (a car when `car`) of `owner`, and where it is.
    pub fn target(&self, owner: u16, id: u16, car: bool) -> Option<(u16, [f32; 3])> {
        self.ents
            .iter()
            .find(|e| e.id == id && e.owner == owner && e.body.is_car() == car && !e.dispatched)
            .map(|e| (e.key, e.body.pos()))
    }

    /// Police: the player a dispatched unit `id` (a car when `car`) belongs to, their key for it,
    /// and where it is.
    pub fn dispatch_target(&self, id: u16, car: bool) -> Option<(u16, u16, [f32; 3])> {
        self.ents.iter().find(|e| e.id == id && e.dispatched && e.body.is_car() == car).map(|e| (e.owner, e.key, e.body.pos()))
    }

    /// Police: a player's dispatched units, nearest to `at` first.
    pub fn dispatch_for(&self, owner: u16, at: [f32; 3]) -> (Vec<TrafficCar>, Vec<TrafficPed>) {
        let mine = || self.ents.iter().filter(move |e| e.owner == owner && e.dispatched);
        let mut cars: Vec<TrafficCar> = mine()
            .filter_map(|e| match e.body {
                Body::Car(c) => Some(c),
                Body::Ped(_) => None,
            })
            .collect();
        nearest_first(&mut cars, |c| c.pos, &[at], MAX_DISPATCH_CARS);
        let mut peds: Vec<TrafficPed> = mine()
            .filter_map(|e| match e.body {
                Body::Ped(p) => Some(p),
                Body::Car(_) => None,
            })
            .collect();
        nearest_first(&mut peds, |p| p.pos, &[at], MAX_DISPATCH_PEDS);
        (cars, peds)
    }

    /// How many dispatched units a player has here.
    pub fn dispatch_count(&self, owner: u16) -> usize {
        self.ents.iter().filter(|e| e.owner == owner && e.dispatched).count()
    }

    /// The (key, vehicle id) of an owner's cars that players took lately.
    pub fn taken_from(&self, owner: u16) -> Vec<(u16, u16)> {
        self.taken.iter().filter(|t| t.owner == owner).map(|t| (t.key, t.vehicle_id)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tides_coop_proto::traffic::{MAX_CARS, MAX_PEDS};

    fn slot(id: u16, x: f32, since: u64, owner: u16) -> Slot {
        Slot { id, pos: [x, 0.0, 0.0], since, owner }
    }

    #[test]
    fn the_first_arrival_owns_and_others_follow_within_80m() {
        // 2 arrived first; 1 joins it, 3 is too far.
        let s = [slot(1, 0.0, 50, 0), slot(2, 70.0, 10, 0), slot(3, 300.0, 0, 0)];
        assert_eq!(regroup(&s), vec![2, 2, 3]);
        // Same time: the lower id.
        let s = [slot(5, 0.0, 7, 0), slot(4, 10.0, 7, 0)];
        assert_eq!(regroup(&s), vec![4, 4]);
        // 81 m: not yet.
        let s = [slot(1, 0.0, 0, 0), slot(2, 81.0, 0, 0)];
        assert_eq!(regroup(&s), vec![1, 2]);
    }

    #[test]
    fn hysteresis_keeps_a_group_until_120m() {
        let s = [slot(1, 0.0, 0, 1), slot(2, 110.0, 9, 1)];
        assert_eq!(regroup(&s), vec![1, 1], "between 80 and 120 m the group holds");
        let s = [slot(1, 0.0, 0, 1), slot(2, 121.0, 9, 1)];
        assert_eq!(regroup(&s), vec![1, 2], "past 120 m the follower leaves");
        // And does not come back until 80 m.
        let s = [slot(1, 0.0, 0, 1), slot(2, 100.0, 9, 2)];
        assert_eq!(regroup(&s), vec![1, 2]);
    }

    #[test]
    fn chains_follow_the_groups_first_arrival() {
        // 3 is 140 m from the owner but 70 m from 2: one group, owned by 1.
        let s = [slot(1, 0.0, 0, 0), slot(2, 70.0, 5, 0), slot(3, 140.0, 9, 0)];
        assert_eq!(regroup(&s), vec![1, 1, 1]);
        // The link breaks (2 leaves the middle): 3 is on its own.
        let s = [slot(1, 0.0, 0, 1), slot(2, -50.0, 5, 1), slot(3, 140.0, 9, 1)];
        assert_eq!(regroup(&s), vec![1, 1, 3]);
    }

    #[test]
    fn when_the_owner_leaves_the_member_nearest_the_centre_takes_over() {
        // Owner 1 is gone; 2, 3, 4 stay together: 3 is nearest their centre.
        let s = [slot(2, 0.0, 5, 1), slot(3, 40.0, 9, 1), slot(4, 90.0, 1, 1)];
        assert_eq!(regroup(&s), vec![3, 3, 3]);
        // Owner 1 drives away: it keeps its own traffic, the others hand over.
        let s = [slot(1, 500.0, 0, 1), slot(2, 0.0, 5, 1), slot(3, 40.0, 9, 1), slot(4, 90.0, 1, 1)];
        assert_eq!(regroup(&s), vec![1, 3, 3, 3]);
        // A follower of a departed owner, alone: owns itself.
        let s = [slot(2, 0.0, 5, 1)];
        assert_eq!(regroup(&s), vec![2]);
    }

    #[test]
    fn groups_that_meet_merge_under_the_earliest_owner() {
        // Group A (1 owns, 2) and group B (3 owns, 4); 2 and 4 come within 80 m. 3 was in its
        // area first, so it owns all four.
        let s = [slot(1, 0.0, 20, 1), slot(2, 60.0, 30, 1), slot(3, 200.0, 10, 3), slot(4, 130.0, 40, 3)];
        assert_eq!(regroup(&s), vec![3, 3, 3, 3]);
        // Stable: run again with the result.
        let again: Vec<Slot> = s.iter().map(|x| Slot { owner: 3, ..*x }).collect();
        assert_eq!(regroup(&again), vec![3, 3, 3, 3]);
    }

    #[test]
    fn there_is_only_ever_one_owner_per_group() {
        // A crowd on a line, 30 m apart, arriving in a random order: one group, one owner.
        let mut s: Vec<Slot> = (1..=8).map(|i| slot(i, f32::from(i) * 30.0, u64::from((i * 37) % 11), 0)).collect();
        let o = regroup(&s);
        assert!(o.iter().all(|&x| x == o[0]));
        let first = s.iter().min_by_key(|x| (x.since, x.id)).unwrap().id;
        assert_eq!(o[0], first);
        // The owner of a group is always a member of it, and owns itself.
        for (i, x) in s.iter_mut().enumerate() {
            x.owner = o[i];
            x.pos[0] *= 3.0;
        }
        let o = regroup(&s);
        for (i, x) in s.iter().enumerate() {
            let j = s.iter().position(|y| y.id == o[i]).unwrap();
            assert_eq!(o[j], s[j].id, "{} follows {} who follows {}", x.id, o[i], o[j]);
        }
    }

    fn tc(key: u16, x: f32, flags: u8) -> TrafficCar {
        TrafficCar { id: key, model: 7, pos: [x, 0.0, 0.0], flags, ..TrafficCar::default() }
    }

    fn tp(key: u16, x: f32) -> TrafficPed {
        TrafficPed { id: key, model: 9, pos: [x, 0.0, 0.0], ..TrafficPed::default() }
    }

    fn counter() -> impl FnMut(&Traffic) -> u16 {
        let mut n = 100u16;
        move |t: &Traffic| loop {
            n += 1;
            if !t.has(n) {
                return n;
            }
        }
    }

    #[test]
    fn reports_keep_ids_and_drop_what_is_gone() {
        let t0 = Instant::now();
        let mut t = Traffic::default();
        let mut alloc = counter();
        t.take_report(1, &[tc(5, 0.0, 0), tc(6, 1.0, 0)], Some(&[tp(5, 2.0)]), t0, &mut alloc);
        let id5 = t.ents.iter().find(|e| e.key == 5 && e.body.is_car()).unwrap().id;
        assert_eq!(t.ents.len(), 3, "a car and a pedestrian may share a key");
        // Next report: car 6 gone, no pedestrian list (the pedestrian stays).
        t.take_report(1, &[tc(5, 3.0, 0)], None, t0, &mut alloc);
        assert_eq!(t.ents.len(), 2);
        let e = t.ents.iter().find(|e| e.key == 5 && e.body.is_car()).unwrap();
        assert_eq!((e.id, e.body.pos()[0]), (id5, 3.0));
        let Body::Car(c) = e.body else { panic!() };
        assert_eq!(c.id, id5, "the body carries the server id");
        // An empty pedestrian list: gone.
        t.take_report(1, &[tc(5, 3.0, 0)], Some(&[]), t0, &mut alloc);
        assert_eq!(t.ents.len(), 1);
        // Another owner's keys are another owner's.
        t.take_report(2, &[tc(5, 50.0, 0)], None, t0, &mut alloc);
        assert_eq!(t.ents.len(), 2);
        assert_ne!(t.ents[0].id, t.ents[1].id);
    }

    #[test]
    fn a_new_owner_keeps_the_ids_of_the_copies_it_took_over() {
        let t0 = Instant::now();
        let mut t = Traffic::default();
        let mut alloc = counter();
        t.take_report(1, &[tc(5, 0.0, 0), tc(6, 10.0, 0)], Some(&[tp(9, 1.0)]), t0, &mut alloc);
        let ids: Vec<u16> = t.ents.iter().map(|e| e.id).collect();
        // 2 owns now: it reports the copies it showed, by their server ids, plus a car of its own.
        let adopted: Vec<TrafficCar> = t
            .ents
            .iter()
            .filter_map(|e| match e.body {
                Body::Car(c) => Some(tc(c.id, c.pos[0], tflag::ADOPTED)),
                Body::Ped(_) => None,
            })
            .chain([tc(1, 30.0, 0)])
            .collect();
        let ped = t.ents.iter().find(|e| !e.body.is_car()).unwrap().id;
        let peds = [TrafficPed { flags: tflag::ADOPTED, ..tp(ped, 1.0) }];
        t.take_report(2, &adopted, Some(&peds), t0, &mut alloc);
        assert_eq!(t.ents.len(), 4);
        for id in &ids {
            let e = t.ents.iter().find(|e| e.id == *id).unwrap();
            assert_eq!(e.owner, 2, "id {id} moved to the new owner");
        }
        // The flag is not passed on.
        assert!(t.ents.iter().all(|e| match e.body {
            Body::Car(c) => c.flags & tflag::ADOPTED == 0,
            Body::Ped(p) => p.flags & tflag::ADOPTED == 0,
        }));
        // An adopted id that is no one's gets a fresh one.
        t.take_report(2, &[tc(999, 0.0, tflag::ADOPTED)], None, t0, &mut alloc);
        assert!(t.ents.iter().any(|e| e.key == 999 && e.id != 999));
    }

    #[test]
    fn a_taken_car_leaves_the_traffic_and_is_not_reported_back() {
        let t0 = Instant::now();
        let mut t = Traffic::default();
        let mut alloc = counter();
        t.take_report(1, &[tc(5, 0.0, 0), tc(6, 10.0, 0)], None, t0, &mut alloc);
        let id6 = t.ents.iter().find(|e| e.key == 6).unwrap().id;
        // Someone outside the group cannot take it; a follower of 1 can.
        assert_eq!(t.take_car(3, 3, TrafficLink::Copy(id6), t0), None);
        assert_eq!(t.take_car(2, 1, TrafficLink::Copy(id6), t0), Some(id6));
        assert!(!t.has(id6));
        assert_eq!(t.taken_from(1), vec![(6, id6)]);
        // The owner still reports it for a moment: skipped.
        t.take_report(1, &[tc(5, 0.0, 0), tc(6, 10.0, 0)], None, t0, &mut alloc);
        assert_eq!(t.ents.len(), 1);
        // The owner takes its own car 5 by key.
        let id5 = t.ents[0].id;
        assert_eq!(t.take_car(1, 1, TrafficLink::OwnKey(5), t0), Some(id5));
        assert_eq!(t.take_car(1, 1, TrafficLink::OwnKey(5), t0), None);
        // Remembered while reported, forgotten 5 s after.
        t.expire(t0 + TAKEN_KEEP + Duration::from_millis(1), |_| true);
        assert!(t.taken.is_empty());
    }

    #[test]
    fn traffic_outlives_its_owner_for_the_grace_time_only() {
        let t0 = Instant::now();
        let mut t = Traffic::default();
        let mut alloc = counter();
        t.take_report(1, &[tc(5, 0.0, 0)], None, t0, &mut alloc);
        t.expire(t0 + TRAFFIC_GRACE, |_| false);
        assert_eq!(t.ents.len(), 1);
        t.expire(t0 + TRAFFIC_GRACE + Duration::from_millis(1), |o| o == 1);
        assert_eq!(t.ents.len(), 1, "kept while its owner owns");
        t.expire(t0 + TRAFFIC_GRACE + Duration::from_millis(1), |_| false);
        assert!(t.ents.is_empty());
    }

    #[test]
    fn followers_get_the_nearest_within_budget() {
        let t0 = Instant::now();
        let mut t = Traffic::default();
        let mut alloc = counter();
        let cars: Vec<TrafficCar> = (1..=16).map(|i| tc(i, f32::from(i) * 10.0, 0)).collect();
        let peds: Vec<TrafficPed> = (1..=12).map(|i| tp(i, f32::from(i) * -10.0)).collect();
        t.take_report(1, &cars, Some(&peds), t0, &mut alloc);
        let (c, p) = t.lists_for(1, [160.0, 0.0, 0.0], true, MAX_CARS, MAX_PEDS);
        assert_eq!(c.len(), MAX_CARS);
        assert_eq!(c[0].pos[0], 160.0, "nearest to the follower first");
        assert_eq!(p.unwrap().len(), MAX_PEDS);
        assert!(t.lists_for(1, [0.0; 3], false, MAX_CARS, MAX_PEDS).1.is_none());
        assert!(t.lists_for(2, [0.0; 3], true, MAX_CARS, MAX_PEDS).0.is_empty());
        let (c, _) = t.lists_for(1, [0.0; 3], false, 4, 0);
        assert_eq!(c.iter().map(|c| c.pos[0]).collect::<Vec<_>>(), vec![10.0, 20.0, 30.0, 40.0]);
    }

    #[test]
    fn updates_move_without_removing_and_caps_hold_per_owner() {
        let t0 = Instant::now();
        let mut t = Traffic { caps: (3, 2), ..Traffic::default() };
        let mut alloc = counter();
        let cars: Vec<TrafficCar> = (1..=5).map(|i| tc(i, f32::from(i), 0)).collect();
        t.take_report(1, &cars, Some(&[tp(1, 0.0), tp(2, 0.0), tp(3, 0.0)]), t0, &mut alloc);
        let n = |t: &Traffic, car: bool| t.ents.iter().filter(|e| e.owner == 1 && e.body.is_car() == car).count();
        assert_eq!((n(&t, true), n(&t, false)), (3, 2), "the nearest first, the rest left out");
        assert!(t.ents.iter().all(|e| e.key <= 3));
        // An update moves car 2 and brings nothing new past the cap; car 1 and 3 stay.
        let t1 = t0 + Duration::from_millis(50);
        let kept = t.upsert(1, &[tc(2, 40.0, 0), tc(9, 1.0, 0)], None, t1, &mut alloc);
        assert_eq!(kept.len(), 1);
        assert_eq!(n(&t, true), 3);
        assert_eq!(t.ents.iter().find(|e| e.key == 2 && e.body.is_car()).unwrap().body.pos()[0], 40.0);
        // Only what the update moved is near and new since t0; everything when asked for all.
        let moved = t.near_for(1, [40.0, 0.0, 0.0], 10.0, Some(t.rev - 1), 8);
        assert_eq!(moved.len(), 1);
        assert_eq!(t.near_for(1, [0.0; 3], 100.0, None, 8).len(), 3);
        assert_eq!(t.near_for(1, [0.0; 3], 100.0, None, 2).len(), 2);
        assert!(t.near_for(1, [0.0; 3], 100.0, Some(t.rev), 8).is_empty());
        // Hits find their target by server id and kind, with the owner's key.
        let id2 = moved[0].id;
        assert_eq!(t.target(1, id2, true), Some((2, [40.0, 0.0, 0.0])));
        assert_eq!(t.target(1, id2, false), None);
        assert_eq!(t.target(2, id2, true), None);
    }

    #[test]
    fn byte_budget_fills_over_time_and_keeps_a_reserve() {
        let t0 = Instant::now();
        let mut b = ByteBudget::default();
        // Starts full (16 000 at least); a set of 10 000 goes, a second one does not.
        assert!(b.take(t0, 8_000, 10_000, 0));
        assert!(!b.take(t0, 8_000, 10_000, 0));
        // Half a second later 4 000 more: 10 000 now, enough for the set but not with a reserve.
        let t1 = t0 + Duration::from_millis(500);
        assert!(!b.take(t1, 8_000, 1_000, 9_500));
        assert!(b.take(t1, 8_000, 10_000, 0));
        // It never holds more than its cap.
        let t2 = t1 + Duration::from_secs(60);
        assert!(b.take(t2, 8_000, 16_000, 0));
        assert!(!b.take(t2, 8_000, 1, 0));
        let l = Limits::new(100, 10, 10, 20, 48);
        assert_eq!((l.cars, l.peds, l.bytes_per_sec), (MAX_CARS_SET, 10, 48_000));
        assert_eq!((l.set_every, l.update_every), (Duration::from_millis(95), Duration::from_micros(47_500)));
        assert_eq!(Limits::new(32, 24, 0, 99, 0).set_every, Duration::from_millis(950));
    }

    fn look(n: u32) -> tides_coop_proto::TrafficLook {
        let parts: Vec<(u32, u32)> = (0..n).map(|i| (i, 0x100 + i)).collect();
        tides_coop_proto::TrafficLook::new(0xB0B, 0xC0C, &parts)
    }

    #[test]
    fn dispatched_units_are_their_own_list_and_never_traffic() {
        let t0 = Instant::now();
        let mut t = Traffic::default();
        let mut alloc = counter();
        // 1 owns the traffic; its patrol car 5 is traffic, then joins its dispatch (same key).
        t.take_report(1, &[tc(5, 0.0, 0), tc(6, 10.0, 0)], Some(&[]), t0, &mut alloc);
        let id5 = t.ents.iter().find(|e| e.key == 5).unwrap().id;
        let cop = TrafficCar { flags: tflag::DISPATCHED | tflag::LAW, ..tc(5, 1.0, 0) };
        t.take_dispatch(1, &[cop], &[TrafficPed { flags: tflag::DISPATCHED, ..tp(40, 1.0) }], t0, &mut alloc);
        let e = t.ents.iter().find(|e| e.key == 5).unwrap();
        assert!(e.dispatched && e.id == id5, "the car keeps its id as it moves to the dispatch list");
        assert_eq!(t.lists_for(1, [0.0; 3], true, 32, 24).0.len(), 1, "traffic lists leave dispatched units out");
        assert_eq!(t.near_for(1, [0.0; 3], 500.0, None, 32).len(), 1);
        assert_eq!(t.target(1, id5, true), None, "a traffic hit cannot reach a dispatched unit");
        assert_eq!(t.dispatch_target(id5, true), Some((1, 5, [1.0, 0.0, 0.0])));
        // The next traffic set (without car 5) does not take the dispatched unit away.
        t.take_report(1, &[tc(6, 10.0, 0)], Some(&[]), t0, &mut alloc);
        let (cars, peds) = t.dispatch_for(1, [0.0; 3]);
        assert_eq!((cars.len(), peds.len()), (1, 1));
        // Another player's dispatch: its own list, any role, ids from the same space.
        t.take_dispatch(2, &[TrafficCar { flags: tflag::DISPATCHED, ..tc(5, 300.0, 0) }], &[], t0, &mut alloc);
        assert_eq!(t.dispatch_count(2), 1);
        assert_ne!(t.dispatch_for(2, [0.0; 3]).0[0].id, id5);
        // An empty set clears a player's units; caps hold.
        t.take_dispatch(2, &[], &[], t0, &mut alloc);
        assert_eq!(t.dispatch_count(2), 0);
        let many: Vec<TrafficCar> = (1..=30).map(|i| TrafficCar { flags: tflag::DISPATCHED, ..tc(100 + i, f32::from(i), 0) }).collect();
        t.take_dispatch(3, &many, &[], t0, &mut alloc);
        assert_eq!(t.dispatch_count(3), MAX_DISPATCH_CARS);
        // Dispatched units go after the grace time, even when their player owns the traffic.
        t.expire(t0 + TRAFFIC_GRACE + Duration::from_millis(1), |_| true);
        assert!(t.ents.iter().all(|e| !e.dispatched));
        assert!(!t.ents.is_empty(), "traffic stays while its owner owns");
    }

    #[test]
    fn looks_stay_with_the_car_and_go_to_each_player_now_and_then() {
        let t0 = Instant::now();
        let mut t = Traffic::default();
        let mut alloc = counter();
        let with_look = TrafficCar { flags: tflag::HAS_LOOK, look: Some(look(3)), ..tc(5, 0.0, 0) };
        t.take_report(1, &[with_look], None, t0, &mut alloc);
        // Later reports carry no look: the one kept stays.
        t.take_report(1, &[TrafficCar { flags: tflag::HAS_LOOK, ..tc(5, 1.0, 0) }], None, t0, &mut alloc);
        let (mut cars, _) = t.lists_for(1, [0.0; 3], false, 32, 24);
        assert_eq!(cars[0].look, Some(look(3)));
        // A player gets it once, then not again within 2 s, then again.
        let mut ledger = LookLedger::default();
        let noted = ledger.gate(&mut cars, t0);
        assert_eq!(noted.len(), 1);
        assert!(cars[0].look.is_some());
        ledger.note(&noted, t0);
        let (mut again, _) = t.lists_for(1, [0.0; 3], false, 32, 24);
        assert!(ledger.gate(&mut again, t0 + Duration::from_millis(500)).is_empty());
        assert!(again[0].look.is_none() && again[0].flags & tflag::HAS_LOOK != 0);
        let (mut later, _) = t.lists_for(1, [0.0; 3], false, 32, 24);
        assert_eq!(ledger.gate(&mut later, t0 + Duration::from_millis(LOOK_EVERY_MS)).len(), 1);
        // A new look goes at once; a car without the flag loses its look.
        t.take_report(1, &[TrafficCar { flags: tflag::HAS_LOOK, look: Some(look(4)), ..tc(5, 1.0, 0) }], None, t0, &mut alloc);
        let (mut changed, _) = t.lists_for(1, [0.0; 3], false, 32, 24);
        assert_eq!(ledger.gate(&mut changed, t0 + Duration::from_millis(600)).len(), 1);
        t.take_report(1, &[tc(5, 1.0, 0)], None, t0, &mut alloc);
        assert_eq!(t.lists_for(1, [0.0; 3], false, 32, 24).0[0].look, None);
        // Builds that do not know looks get none.
        let mut old = vec![with_look];
        strip_looks(&mut old);
        assert!(old[0].look.is_none());
    }
}
