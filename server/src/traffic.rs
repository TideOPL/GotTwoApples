//! Shared traffic on the server: who owns the traffic where ([`regroup`]), the owners' cars and
//! pedestrians with server ids ([`TrafficEnt`]), and what each follower is sent.
//!
//! The rules are in the protocol crate's docs (`tides_coop_proto`, "Traffic").

use std::time::{Duration, Instant};

use tides_coop_proto::traffic::{ENTER_M, LEAVE_M, MAX_CARS, MAX_PEDS, nearest_first, tflag};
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

    fn is_car(&self) -> bool {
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
#[derive(Clone, Debug, Default)]
pub struct Traffic {
    pub ents: Vec<TrafficEnt>,
    pub taken: Vec<Taken>,
}

impl Traffic {
    /// Takes in an owner's lists (`cars`, and `peds` when the report has them): entries keep
    /// their server ids from report to report; an entry flagged [`tflag::ADOPTED`] keeps the id it
    /// carries when that id is someone else's; what a list no longer has is gone. `alloc` gives a
    /// fresh id. Cars a player took are skipped while their owner still reports them.
    pub fn take_report(
        &mut self,
        owner: u16,
        cars: &[TrafficCar],
        peds: Option<&[TrafficPed]>,
        now: Instant,
        mut alloc: impl FnMut(&Self) -> u16,
    ) {
        let mut incoming: Vec<(u16, u8, Body)> = cars.iter().take(MAX_CARS).map(|c| (c.id, c.flags, Body::Car(*c))).collect();
        if let Some(peds) = peds {
            incoming.extend(peds.iter().take(MAX_PEDS).map(|p| (p.id, p.flags, Body::Ped(*p))));
        }
        let mut kept: Vec<u16> = Vec::new();
        for (key, flags, body) in incoming {
            if let Some(t) = self.taken.iter_mut().find(|t| t.owner == owner && t.key == key && body.is_car()) {
                t.at = now;
                continue;
            }
            let at = self.ents.iter().position(|e| e.owner == owner && e.key == key && e.body.is_car() == body.is_car());
            let at = at.or_else(|| {
                (flags & tflag::ADOPTED != 0)
                    .then(|| self.ents.iter().position(|e| e.id == key && e.owner != owner && e.body.is_car() == body.is_car()))
                    .flatten()
            });
            let i = match at {
                Some(i) => i,
                None => {
                    let id = alloc(self);
                    self.ents.push(TrafficEnt { id, owner, key, body, seen: now });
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
            e.body = match body {
                Body::Car(c) => Body::Car(TrafficCar { id: e.id, flags: c.flags & !tflag::ADOPTED, ..c }),
                Body::Ped(p) => Body::Ped(TrafficPed { id: e.id, flags: p.flags & !tflag::ADOPTED, ..p }),
            };
            kept.push(e.id);
        }
        let has_peds = peds.is_some();
        self.ents.retain(|e| e.owner != owner || kept.contains(&e.id) || (!e.body.is_car() && !has_peds));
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
    pub fn expire(&mut self, now: Instant, owning: impl Fn(u16) -> bool) {
        self.ents.retain(|e| owning(e.owner) || now.saturating_duration_since(e.seen) <= TRAFFIC_GRACE);
        self.taken.retain(|t| now.saturating_duration_since(t.at) <= TAKEN_KEEP);
    }

    /// Whether `id` is a traffic id.
    pub fn has(&self, id: u16) -> bool {
        self.ents.iter().any(|e| e.id == id)
    }

    /// An owner's cars and pedestrians for a follower at `at`: nearest first, within budget.
    pub fn lists_for(&self, owner: u16, at: [f32; 3], with_peds: bool) -> (Vec<TrafficCar>, Option<Vec<TrafficPed>>) {
        let mut cars: Vec<TrafficCar> = self
            .ents
            .iter()
            .filter(|e| e.owner == owner)
            .filter_map(|e| match e.body {
                Body::Car(c) => Some(c),
                Body::Ped(_) => None,
            })
            .collect();
        nearest_first(&mut cars, |c| c.pos, &[at], MAX_CARS);
        let peds = with_peds.then(|| {
            let mut peds: Vec<TrafficPed> = self
                .ents
                .iter()
                .filter(|e| e.owner == owner)
                .filter_map(|e| match e.body {
                    Body::Ped(p) => Some(p),
                    Body::Car(_) => None,
                })
                .collect();
            nearest_first(&mut peds, |p| p.pos, &[at], MAX_PEDS);
            peds
        });
        (cars, peds)
    }

    /// The (key, vehicle id) of an owner's cars that players took lately.
    pub fn taken_from(&self, owner: u16) -> Vec<(u16, u16)> {
        self.taken.iter().filter(|t| t.owner == owner).map(|t| (t.key, t.vehicle_id)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let (c, p) = t.lists_for(1, [160.0, 0.0, 0.0], true);
        assert_eq!(c.len(), MAX_CARS);
        assert_eq!(c[0].pos[0], 160.0, "nearest to the follower first");
        assert_eq!(p.unwrap().len(), MAX_PEDS);
        assert!(t.lists_for(1, [0.0; 3], false).1.is_none());
        assert!(t.lists_for(2, [0.0; 3], true).0.is_empty());
    }
}
