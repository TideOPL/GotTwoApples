// SPDX-License-Identifier: GPL-3.0-or-later
//! Police in co-op: the pure parts of what `hook.rs` reads from the game
//! (docs/research/police/NOTES.md).
//!
//! - The siren state lives in the door-lock component byte +0x60, bits 3-5 ([`siren_state_of`]).
//! - The game's dispatched units are a 110-slot table of records holding the unit's ped-pool
//!   handle; [`pool_handle_index`] resolves a handle as the game's dispatch collector does.
//! - [`DispatchView`] says what is a dispatched unit's: a unit (a person in the table), a car with
//!   a unit in any seat, or a car a unit sat in lately. Those are never this game's traffic (the
//!   owner's scan leaves them out) and never swept (a follower keeps its own cops).
//! - A follower's game has no people of its own near the player (held at 0 and swept), and the
//!   owner's copies are inert: nobody reports a crime, and the game adds wanted points only for
//!   reported crimes (NOTES "Followers and wanted levels"). [`StandIn`] reports for them: a crime
//!   the player did to a copy ([`CopyCrime`], [`by_player`]) gives the stars the game would give
//!   once reported, unless the game's own wanted level already got there.
//! - [`Guard`]: if the follower is wanted and the game still sends no unit, the population hold
//!   is lifted until the stars are gone (and at once on later wanted levels if that helped).
//! - [`WantedCopy`] (any role, docs/research/leonida/NOTES.md proposal 5): a co-op friend within
//!   `[coop] wanted_share_m` (200 m) with more stars than you raises yours to theirs, the fallback
//!   for what the stand-in misses. Only ever raised, never from stars that were copied
//!   themselves, so two friends never keep each other wanted.
//!
//! Nothing here touches the game.

/// The door-lock component's siren bits (+0x60, bits 3-5).
pub const SIREN_BITS: u8 = 0x38;
/// The highest siren state the game takes (`_SET_EMERGENCY_VEHICLE_SIREN_STATE` clamps to it).
pub const MAX_SIREN_STATE: u8 = 5;

/// The siren state (0-5) from the door-lock component byte +0x60. A value above 5 (not one the
/// game writes) reads as 0.
pub fn siren_state_of(byte: u8) -> u8 {
    let s = (byte & SIREN_BITS) >> 3;
    if s > MAX_SIREN_STATE { 0 } else { s }
}

/// The slot index of a ped-pool handle, as `dispatch_collect_for_ped` (0x003F1544) checks it: index
/// in the low 17 bits (0x1FFFF = none), below the pool's size, its slot flags holding every bit of
/// the pool's live mask, and the slot's generation (flags bits 17-26) equal to the handle's upper
/// bits (which must fit in them). `slot_flags` reads a slot's flags word.
pub fn pool_handle_index(h: u32, max: u32, mask: u32, slot_flags: impl Fn(u32) -> Option<u32>) -> Option<u32> {
    let idx = h & 0x1_FFFF;
    if idx == 0x1_FFFF || idx >= max {
        return None;
    }
    let fl = slot_flags(idx)?;
    if fl & mask != mask || (fl & 0x07FE_0000) != (h & 0xFFFE_0000) {
        return None;
    }
    Some(idx)
}

/// What is this game's dispatched police: the units (people in the dispatch table) and the cars
/// they sat in lately (still theirs after the units got out to chase on foot).
#[derive(Clone, Debug, Default)]
pub struct DispatchView {
    units: Vec<u64>,
    cars: Vec<u64>,
}

impl DispatchView {
    pub fn new(mut units: Vec<u64>, mut cars: Vec<u64>) -> Self {
        units.sort_unstable();
        units.dedup();
        cars.sort_unstable();
        cars.dedup();
        Self { units, cars }
    }

    pub fn is_empty(&self) -> bool {
        self.units.is_empty() && self.cars.is_empty()
    }

    pub fn units(&self) -> &[u64] {
        &self.units
    }

    pub fn cars(&self) -> &[u64] {
        &self.cars
    }

    /// A person in the dispatch table.
    pub fn is_unit(&self, ped: u64) -> bool {
        self.units.binary_search(&ped).is_ok()
    }

    /// A unit sits in one of these seats (the car is to be remembered as theirs).
    pub fn manned(&self, occupants: &[u64]) -> bool {
        occupants.iter().any(|&o| self.is_unit(o))
    }

    /// A dispatched unit's car: a unit in any seat, or one lately.
    pub fn is_unit_car(&self, car: u64, occupants: &[u64]) -> bool {
        self.cars.binary_search(&car).is_ok() || self.manned(occupants)
    }

    /// For the owner's traffic scan: a car to leave out (it goes as a police unit).
    pub fn scan_skips_car(&self, car: u64, occupants: &[u64]) -> bool {
        self.is_unit_car(car, occupants)
    }

    /// For the owner's traffic scan: a person on foot to leave out.
    pub fn scan_skips_ped(&self, ped: u64) -> bool {
        self.is_unit(ped)
    }

    /// For a follower's sweep: what it must never remove, to add to its exclusions (units and
    /// their cars; a car with a unit in a seat is kept because its occupant is excluded).
    pub fn sweep_exclusions(&self) -> impl Iterator<Item = u64> + '_ {
        self.units.iter().chain(&self.cars).copied()
    }
}

/// Cars dispatched units sat in, and when (ms of any clock) they last did: kept for `keep_ms`
/// after the last unit got out, or until the car is gone.
#[derive(Clone, Debug, Default)]
pub struct UnitCars {
    seen: Vec<(u64, u64)>,
}

impl UnitCars {
    pub const fn new() -> Self {
        Self { seen: Vec::new() }
    }

    /// Car `car` had a unit in it at `now_ms`.
    pub fn note(&mut self, car: u64, now_ms: u64) {
        match self.seen.iter_mut().find(|c| c.0 == car) {
            Some(c) => c.1 = now_ms,
            None => self.seen.push((car, now_ms)),
        }
    }

    /// The cars still theirs at `now_ms` (`alive`: the car is still in the game).
    pub fn current(&mut self, now_ms: u64, keep_ms: u64, alive: impl Fn(u64) -> bool) -> Vec<u64> {
        self.seen.retain(|&(c, at)| now_ms.saturating_sub(at) < keep_ms && alive(c));
        self.seen.iter().map(|c| c.0).collect()
    }
}

/// What the player did to one of the copies (the owner's traffic, or another player's police).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyCrime {
    /// A person hurt (a health drop the owner's game did not do).
    Hurt,
    /// A person killed.
    Killed,
    /// The driver of a car killed.
    DriverKilled,
    /// A car blown up.
    CarBlownUp,
}

/// A crime on a copy, as `TrafficBook::observe` saw it (copy id, where, police or not).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CrimeSeen {
    pub what: CopyCrime,
    pub law: bool,
    pub id: u16,
    pub pos: [f32; 3],
}

impl CrimeSeen {
    /// The stars the game gives for it once reported (before a spree adds to it).
    pub fn stars(&self) -> i32 {
        match (self.what, self.law) {
            (CopyCrime::Hurt, _) => 1,
            (_, true) => 2,
            (_, false) => 1,
        }
    }

    /// For the log.
    pub fn describe(&self) -> String {
        let who = if self.law { "police officer" } else { "person" };
        match self.what {
            CopyCrime::Hurt => format!("you hurt {who} #{}", self.id),
            CopyCrime::Killed => format!("you killed {who} #{}", self.id),
            CopyCrime::DriverKilled => format!("you killed the driver of {} #{}", if self.law { "police car" } else { "car" }, self.id),
            CopyCrime::CarBlownUp => format!("you blew up {} #{}", if self.law { "police car" } else { "car" }, self.id),
        }
    }
}

/// The player when a crime on a copy was seen.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlayerNow {
    pub pos: [f32; 3],
    /// How long ago the player last shot (None: not lately, or unknown).
    pub shot_ms_ago: Option<u64>,
    pub in_car: bool,
}

/// The player fired within this long of the crime: theirs (at any range the copies are read at).
pub const SHOT_WINDOW_MS: u64 = 3_000;
/// Otherwise the player must be this close: on foot (hands, melee), in a car (run over), and to a
/// car that blew up (thrown explosives, fire).
pub const NEAR_ON_FOOT_M: f32 = 8.0;
pub const NEAR_IN_CAR_M: f32 = 15.0;
pub const NEAR_BLAST_M: f32 = 30.0;

/// Whether a crime on a copy is the player's: other players' copies (their cars, their shots)
/// can hurt copies too, so the player must have fired lately or be right there. A person hurt
/// by a car (a bump) is not a crime; killed by one is.
pub fn by_player(c: &CrimeSeen, p: &PlayerNow) -> bool {
    let d = crate::coop::interp::dist(c.pos, p.pos);
    let shot = p.shot_ms_ago.is_some_and(|ms| ms <= SHOT_WINDOW_MS);
    if shot {
        return d <= crate::coop::traffic::WATCH_M;
    }
    match c.what {
        CopyCrime::CarBlownUp => d <= NEAR_BLAST_M,
        CopyCrime::Hurt => !p.in_car && d <= NEAR_ON_FOOT_M,
        CopyCrime::Killed | CopyCrime::DriverKilled => d <= if p.in_car { NEAR_IN_CAR_M } else { NEAR_ON_FOOT_M },
    }
}

/// The game's own wanted level gets this long to come first (it may have seen the crime itself:
/// a dispatched unit, a person of its own).
pub const GRACE_MS: u64 = 1_500;
/// Crimes counted for a spree, and how many make one more star.
pub const SPREE_MS: u64 = 60_000;
pub const SPREE_STEP: usize = 5;
/// The most stars a stand-in report gives: more is the game's to give (its units see the rest).
pub const MAX_STAND_IN_STARS: i32 = 3;
/// At most one report this often.
pub const REPORT_GAP_MS: u64 = 2_000;

/// Stars to give, and the crime that brought them (for the log).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub stars: i32,
    pub why: String,
    /// Crimes in the report.
    pub crimes: usize,
}

/// Reports a follower's crimes on copies, which no one in its own game can (see the module notes).
#[derive(Clone, Debug, Default)]
pub struct StandIn {
    pending: Vec<(CrimeSeen, u64)>,
    /// Kills and blasts lately (ms), for a spree.
    recent: Vec<u64>,
    last_report: Option<u64>,
}

impl StandIn {
    pub const fn new() -> Self {
        Self { pending: Vec::new(), recent: Vec::new(), last_report: None }
    }

    /// A crime the player did ([`by_player`]) at `now_ms`.
    pub fn note(&mut self, c: CrimeSeen, now_ms: u64) {
        if c.what != CopyCrime::Hurt {
            self.recent.push(now_ms);
        }
        if self.pending.len() < 32 {
            self.pending.push((c, now_ms));
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Called once in a while: stars to give now, if the crimes waited [`GRACE_MS`] and the game's
    /// own wanted level (`wanted`) is still below what they bring. `allowed`: no "never wanted" or
    /// "ignored by all" option is on (crimes are then dropped).
    pub fn due(&mut self, wanted: i32, allowed: bool, now_ms: u64) -> Option<Report> {
        self.recent.retain(|&t| now_ms.saturating_sub(t) < SPREE_MS);
        if !allowed {
            self.pending.clear();
            return None;
        }
        // The oldest crime waited long enough (a spree goes on being reported, not put off).
        let oldest = self.pending.iter().map(|&(_, at)| at).min()?;
        if now_ms.saturating_sub(oldest) < GRACE_MS || self.last_report.is_some_and(|t| now_ms.saturating_sub(t) < REPORT_GAP_MS) {
            return None;
        }
        let worst = self.pending.iter().max_by_key(|(c, _)| (c.stars(), c.what != CopyCrime::Hurt)).map(|(c, _)| *c)?;
        let crimes = self.pending.len();
        self.pending.clear();
        let spree = if self.recent.is_empty() { 0 } else { 1 + (self.recent.len() / SPREE_STEP) as i32 };
        let stars = worst.stars().max(spree).min(MAX_STAND_IN_STARS);
        if stars <= wanted {
            return None;
        }
        self.last_report = Some(now_ms);
        Some(Report { stars, why: worst.describe(), crimes })
    }
}

/// No unit came this long after the follower got stars: the hold is lifted.
pub const LIFT_AFTER_MS: u64 = 8_000;
/// Held at 0 again this long after the stars are gone.
pub const REHOLD_AFTER_MS: u64 = 5_000;
/// Still no unit this long after a lift: it did not help (said once).
pub const LIFT_JUDGED_MS: u64 = 20_000;

/// What the guard saw and did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardEvent {
    /// Lift the hold now: no unit after `waited_ms` of stars, or at once (`learned`: a lift
    /// brought units before).
    Lift { waited_ms: u64, learned: bool },
    /// Hold at 0 again (stars gone for [`REHOLD_AFTER_MS`]).
    Rehold,
    /// More units in the dispatch table than so far in these stars (`since_lift_ms`: how long
    /// after a lift).
    Units { n: usize, since_lift_ms: Option<u64> },
    /// No unit [`LIFT_JUDGED_MS`] after the lift.
    LiftDidNotHelp,
}

/// Lifts a follower's population hold while it is wanted and its game sends no police (the
/// reversing found no dispatch path that reads the caps, so this is the fallback if it does).
#[derive(Clone, Debug, Default)]
pub struct Guard {
    wanted_since: Option<u64>,
    units_most: usize,
    lifted_at: Option<u64>,
    calm_since: Option<u64>,
    judged: bool,
    learned: bool,
}

impl Guard {
    pub const fn new() -> Self {
        Self { wanted_since: None, units_most: 0, lifted_at: None, calm_since: None, judged: false, learned: false }
    }

    /// The hold is lifted for the police now.
    pub fn lifted(&self) -> bool {
        self.lifted_at.is_some()
    }

    /// A step (about once a second): `held`: the follower's hold is on; `wanted`: stars now;
    /// `units`: people in the dispatch table now.
    pub fn step(&mut self, held: bool, wanted: i32, units: usize, now_ms: u64) -> Vec<GuardEvent> {
        let mut out = Vec::new();
        if !held {
            // Not following (any more): the hold's own end puts the caps back.
            let learned = self.learned;
            *self = Self { learned, ..Self::new() };
            return out;
        }
        if wanted <= 0 {
            self.wanted_since = None;
            self.units_most = 0;
            self.judged = false;
            if self.lifted_at.is_some() {
                let calm = *self.calm_since.get_or_insert(now_ms);
                if now_ms.saturating_sub(calm) >= REHOLD_AFTER_MS {
                    self.lifted_at = None;
                    self.calm_since = None;
                    out.push(GuardEvent::Rehold);
                }
            }
            return out;
        }
        self.calm_since = None;
        let since = *self.wanted_since.get_or_insert(now_ms);
        if units > self.units_most {
            self.units_most = units;
            let since_lift_ms = self.lifted_at.map(|t| now_ms.saturating_sub(t));
            if since_lift_ms.is_some() {
                self.learned = true;
            }
            out.push(GuardEvent::Units { n: units, since_lift_ms });
        }
        if self.lifted_at.is_none() && self.units_most == 0 {
            let waited_ms = now_ms.saturating_sub(since);
            if self.learned || waited_ms >= LIFT_AFTER_MS {
                self.lifted_at = Some(now_ms);
                out.push(GuardEvent::Lift { waited_ms, learned: self.learned });
            }
        } else if let Some(at) = self.lifted_at
            && self.units_most == 0
            && !self.judged
            && now_ms.saturating_sub(at) >= LIFT_JUDGED_MS
        {
            self.judged = true;
            out.push(GuardEvent::LiftDidNotHelp);
        }
        out
    }
}

/// A friend's stars are copied within this distance by default (m; `[coop] wanted_share_m`,
/// 0 = off), like ViceOnline's 200 m.
pub const DEFAULT_WANTED_SHARE_M: u16 = 200;
/// At most one copy (try) this often.
pub const WANTED_COPY_GAP_MS: u64 = 3_000;

/// A co-op friend as the copy sees them: player id, where they are drawn, their wanted level
/// (None: an older build that does not send it, unknown).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FriendWanted {
    pub id: u32,
    pub pos: [f32; 3],
    pub wanted: Option<gottwoapples_coop_proto::WantedLevel>,
}

/// Raise ours to `stars`, copied from player `from`, `dist_m` away.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CopyOrder {
    pub from: u32,
    pub stars: i32,
    pub dist_m: f32,
}

/// Copies a near friend's stars when they have more ([`WantedCopy::due`]), and says which of
/// ours were copied ([`WantedCopy::level`]).
#[derive(Clone, Debug, Default)]
pub struct WantedCopy {
    last_try: Option<u64>,
    /// The level ours was raised to from a friend, while ours is still no more than it.
    copied: Option<i32>,
}

impl WantedCopy {
    pub const fn new() -> Self {
        Self { last_try: None, copied: None }
    }

    /// Our level to send (`mine` stars as the game has them), flagged copied while it is no more
    /// than what was copied: stars of our own (more than that, or after losing them) are not.
    pub fn level(&mut self, mine: i32) -> gottwoapples_coop_proto::WantedLevel {
        if mine <= 0 || self.copied.is_some_and(|c| mine > c) {
            self.copied = None;
        }
        gottwoapples_coop_proto::WantedLevel { stars: mine.clamp(0, i32::from(gottwoapples_coop_proto::MAX_WANTED_STARS)) as u8, copied: self.copied.is_some() }
    }

    /// Called a few times a second: raise ours (`mine`) to the most stars of a friend within
    /// `share_m` of us (`me`) that has more, unless their stars were copied themselves, sharing is
    /// off (`share_m` 0), or `allowed` is false ("Never wanted", "Ignored by all", "No open-carry
    /// panic"). At most one try every [`WANTED_COPY_GAP_MS`].
    pub fn due(&mut self, mine: i32, me: [f32; 3], friends: &[FriendWanted], share_m: f32, allowed: bool, now_ms: u64) -> Option<CopyOrder> {
        if !allowed || share_m <= 0.0 || self.last_try.is_some_and(|t| now_ms.saturating_sub(t) < WANTED_COPY_GAP_MS) {
            return None;
        }
        let best = friends
            .iter()
            .filter_map(|f| {
                let l = f.wanted.filter(|l| !l.copied)?;
                let d = crate::coop::interp::dist(f.pos, me);
                (i32::from(l.stars) > mine && d <= share_m).then_some(CopyOrder { from: f.id, stars: i32::from(l.stars), dist_m: d })
            })
            .max_by(|a, b| a.stars.cmp(&b.stars).then(b.dist_m.total_cmp(&a.dist_m)))?;
        self.last_try = Some(now_ms);
        Some(best)
    }

    /// What the game's level is (`got`) after the order: copied when it took.
    pub fn done(&mut self, order: &CopyOrder, got: i32) {
        if got >= order.stars {
            self.copied = Some(got);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gottwoapples_coop_proto::WantedLevel;

    fn friend(id: u32, x: f32, stars: u8, copied: bool) -> FriendWanted {
        FriendWanted { id, pos: [x, 0.0, 0.0], wanted: Some(WantedLevel { stars, copied }) }
    }

    #[test]
    fn a_near_friend_with_more_stars_raises_ours_never_lowers_it() {
        let mut w = WantedCopy::new();
        let me = [0.0; 3];
        let share = f32::from(DEFAULT_WANTED_SHARE_M);
        // Nobody has more: nothing.
        assert_eq!(w.due(2, me, &[friend(1, 10.0, 2, false), friend(2, 10.0, 1, false)], share, true, 0), None);
        // The most stars within 200 m win (the nearer on a tie); further friends do not count.
        let fs = [friend(1, 150.0, 3, false), friend(2, 50.0, 3, false), friend(3, 250.0, 5, false), friend(4, 20.0, 1, false)];
        let o = w.due(1, me, &fs, share, true, 10_000).expect("a copy");
        assert_eq!((o.from, o.stars), (2, 3));
        assert!((o.dist_m - 50.0).abs() < 1e-3);
        // At most one try every WANTED_COPY_GAP_MS.
        assert_eq!(w.due(1, me, &fs, share, true, 10_000 + WANTED_COPY_GAP_MS - 1), None);
        w.done(&o, 3);
        // Ours are copied now: sent flagged, so the friend never copies them back.
        assert_eq!(w.level(3), WantedLevel { stars: 3, copied: true });
        // Already as many: nothing more.
        assert_eq!(w.due(3, me, &fs, share, true, 20_000), None);
        // Older builds (unknown stars) are never copied.
        let old = FriendWanted { id: 9, pos: [1.0, 0.0, 0.0], wanted: None };
        assert_eq!(w.due(0, me, &[old], share, true, 30_000), None);
    }

    #[test]
    fn copied_stars_are_not_copied_on_and_options_or_distance_turn_it_off() {
        let mut w = WantedCopy::new();
        let me = [0.0; 3];
        let share = f32::from(DEFAULT_WANTED_SHARE_M);
        // A friend whose stars were copied from someone (maybe us): left alone.
        assert_eq!(w.due(0, me, &[friend(1, 10.0, 4, true)], share, true, 0), None);
        // "Never wanted" / "Ignored by all" / "No open-carry panic", or sharing off (0 m).
        assert_eq!(w.due(0, me, &[friend(1, 10.0, 4, false)], share, false, 0), None);
        assert_eq!(w.due(0, me, &[friend(1, 10.0, 4, false)], 0.0, true, 0), None);
        assert_eq!(w.due(0, me, &[friend(1, 200.5, 4, false)], share, true, 0), None, "just past 200 m");
        assert!(w.due(0, me, &[friend(1, 199.5, 4, false)], share, true, 0).is_some());
    }

    #[test]
    fn our_own_stars_are_not_flagged_and_a_refused_copy_is_not_either() {
        let mut w = WantedCopy::new();
        let o = CopyOrder { from: 1, stars: 3, dist_m: 5.0 };
        // The game kept us lower (wanted levels capped): nothing copied.
        w.done(&o, 1);
        assert_eq!(w.level(1), WantedLevel { stars: 1, copied: false });
        w.done(&o, 3);
        assert_eq!(w.level(2), WantedLevel { stars: 2, copied: true }, "losing some of the copied stars");
        // Earning more than was copied: our own now.
        assert_eq!(w.level(4), WantedLevel { stars: 4, copied: false });
        assert_eq!(w.level(3), WantedLevel { stars: 3, copied: false });
        // Lost them all: a new start.
        w.done(&o, 3);
        assert_eq!(w.level(0), WantedLevel { stars: 0, copied: false });
        assert_eq!(w.level(3), WantedLevel { stars: 3, copied: false });
        // Nonsense levels are capped for the wire.
        assert_eq!(w.level(9).stars, gottwoapples_coop_proto::MAX_WANTED_STARS);
    }

    #[test]
    fn two_friends_never_keep_each_other_wanted() {
        // Ann earns 3 stars; Bob, near, copies them. Ann loses hers: Bob's are flagged copied, so
        // Ann does not copy them back; Bob keeps his until he loses them himself.
        let (mut ann, mut bob) = (WantedCopy::new(), WantedCopy::new());
        let share = f32::from(DEFAULT_WANTED_SHARE_M);
        let ann_level = ann.level(3);
        let o = bob.due(0, [0.0; 3], &[FriendWanted { id: 1, pos: [30.0, 0.0, 0.0], wanted: Some(ann_level) }], share, true, 0).expect("Bob copies");
        bob.done(&o, 3);
        let bob_level = bob.level(3);
        assert!(bob_level.copied);
        assert_eq!(ann.level(0), WantedLevel::default());
        assert_eq!(ann.due(0, [30.0, 0.0, 0.0], &[FriendWanted { id: 2, pos: [0.0; 3], wanted: Some(bob_level) }], share, true, 10_000), None);
    }

    #[test]
    fn siren_state_is_bits_3_to_5_of_the_door_lock_byte() {
        assert_eq!(siren_state_of(0x00), 0);
        // Headlight state (bits 0-2) does not count.
        assert_eq!(siren_state_of(0x07), 0);
        assert_eq!(siren_state_of(1 << 3), 1);
        assert_eq!(siren_state_of((3 << 3) | 0x05), 3);
        assert_eq!(siren_state_of((5 << 3) | 0xC0), 5);
        // 6 and 7 are not states the game writes.
        assert_eq!(siren_state_of(6 << 3), 0);
        assert_eq!(siren_state_of(7 << 3), 0);
        for s in 0..=MAX_SIREN_STATE {
            assert_eq!(siren_state_of(s << 3), s);
        }
    }

    #[test]
    fn pool_handles_resolve_as_the_dispatch_collector_does() {
        const MASK: u32 = 0x8000_0000 | 0x0001;
        // Slot 5, generation 3 (bits 17-26), live.
        let flags = |i: u32| -> Option<u32> {
            match i {
                5 => Some(MASK | (3 << 17)),
                6 => Some(3 << 17),        // not live
                7 => Some(MASK | (4 << 17)), // another generation
                _ => None,
            }
        };
        assert_eq!(pool_handle_index(5 | (3 << 17), 100, MASK, flags), Some(5));
        assert_eq!(pool_handle_index(0x1_FFFF, 100, MASK, flags), None, "none");
        assert_eq!(pool_handle_index(5 | (2 << 17), 100, MASK, flags), None, "stale generation");
        assert_eq!(pool_handle_index(6 | (3 << 17), 100, MASK, flags), None, "freed slot");
        assert_eq!(pool_handle_index(7 | (3 << 17), 100, MASK, flags), None, "reused slot");
        assert_eq!(pool_handle_index(5 | (3 << 17), 5, MASK, flags), None, "beyond the pool");
        assert_eq!(pool_handle_index(9 | (3 << 17), 100, MASK, flags), None, "unreadable flags");
        // Upper bits the slot cannot hold never match.
        assert_eq!(pool_handle_index(5 | (3 << 17) | 0x8000_0000, 100, MASK, flags), None);
    }

    #[test]
    fn dispatched_units_and_their_cars_are_never_traffic_and_never_swept() {
        let (cop, cop2, walker, driver) = (0x100, 0x110, 0x200, 0x300);
        let (patrol, parked_patrol, taxi) = (0xA00, 0xB00, 0xC00);
        let v = DispatchView::new(vec![cop2, cop, cop], vec![parked_patrol]);
        assert_eq!(v.units(), &[cop, cop2]);
        // Owner's scan: a car with a unit in any seat, or one they left, goes as police.
        assert!(v.scan_skips_car(patrol, &[driver, cop]));
        assert!(v.scan_skips_car(parked_patrol, &[]));
        assert!(!v.scan_skips_car(taxi, &[driver]));
        assert!(v.manned(&[cop2]) && !v.manned(&[driver]));
        // Units on foot too; ordinary people stay traffic.
        assert!(v.scan_skips_ped(cop) && v.scan_skips_ped(cop2));
        assert!(!v.scan_skips_ped(walker));
        // Follower's sweep: units and their cars join the exclusions; the sweep keeps every car
        // with an excluded person in it.
        let mut ex: Vec<u64> = v.sweep_exclusions().collect();
        ex.sort_unstable();
        assert_eq!(ex, vec![cop, cop2, parked_patrol]);
        let swept = |car: u64, occupants: &[u64]| !ex.contains(&car) && !occupants.iter().any(|o| ex.contains(o));
        assert!(!swept(patrol, &[driver, cop]), "a patrol car with a cop in it stays");
        assert!(!swept(parked_patrol, &[]), "their empty car stays");
        assert!(swept(taxi, &[driver]), "traffic is still swept");
        assert!(DispatchView::default().is_empty());
        assert!(!DispatchView::default().scan_skips_car(taxi, &[cop]), "no table read: nothing is police");
    }

    fn crime(what: CopyCrime, law: bool, x: f32) -> CrimeSeen {
        CrimeSeen { what, law, id: 7, pos: [x, 0.0, 0.0] }
    }

    #[test]
    fn crimes_on_copies_are_the_players_when_they_fired_or_were_right_there() {
        let on_foot = PlayerNow { pos: [0.0; 3], shot_ms_ago: None, in_car: false };
        let driving = PlayerNow { in_car: true, ..on_foot };
        let shooting = PlayerNow { shot_ms_ago: Some(500), ..on_foot };
        // Shot lately: anyone hit within the watched range.
        assert!(by_player(&crime(CopyCrime::Killed, false, 120.0), &shooting));
        assert!(!by_player(&crime(CopyCrime::Killed, false, 160.0), &shooting), "beyond the copies read");
        assert!(!by_player(&crime(CopyCrime::Killed, false, 120.0), &PlayerNow { shot_ms_ago: Some(SHOT_WINDOW_MS + 1), ..on_foot }));
        // Not shooting: only right there (another player's car or shot elsewhere is not yours).
        assert!(by_player(&crime(CopyCrime::Killed, false, 5.0), &on_foot), "melee");
        assert!(!by_player(&crime(CopyCrime::Killed, false, 12.0), &on_foot));
        assert!(by_player(&crime(CopyCrime::Killed, false, 12.0), &driving), "run over");
        assert!(by_player(&crime(CopyCrime::DriverKilled, false, 12.0), &driving));
        assert!(!by_player(&crime(CopyCrime::Killed, false, 40.0), &driving));
        assert!(by_player(&crime(CopyCrime::CarBlownUp, false, 25.0), &on_foot), "thrown explosive");
        assert!(!by_player(&crime(CopyCrime::CarBlownUp, false, 40.0), &on_foot));
        // A bump with a car hurts but is no crime; a punch is.
        assert!(!by_player(&crime(CopyCrime::Hurt, false, 3.0), &driving));
        assert!(by_player(&crime(CopyCrime::Hurt, false, 3.0), &on_foot));
        assert!(by_player(&crime(CopyCrime::Hurt, false, 60.0), &shooting));
    }

    #[test]
    fn the_stand_in_reports_what_the_game_would_once_it_had_a_witness() {
        let mut s = StandIn::new();
        // Nothing to report.
        assert_eq!(s.due(0, true, 10_000), None);
        // A kill: the game's own wanted level gets the grace first.
        s.note(crime(CopyCrime::Killed, false, 3.0), 10_000);
        assert_eq!(s.due(0, true, 10_000 + GRACE_MS - 1), None);
        let r = s.due(0, true, 10_000 + GRACE_MS).expect("a report");
        assert_eq!((r.stars, r.crimes, r.why.as_str()), (1, 1, "you killed person #7"));
        assert!(!s.has_pending());
        // The game already gave as many stars: nothing to add.
        s.note(crime(CopyCrime::Killed, false, 3.0), 20_000);
        assert_eq!(s.due(1, true, 22_000), None);
        assert!(!s.has_pending());
        // Police: two stars, and never below what the game gave already.
        s.note(crime(CopyCrime::Killed, true, 3.0), 30_000);
        s.note(crime(CopyCrime::Hurt, false, 3.0), 30_100);
        let r = s.due(1, true, 32_000).expect("police killed");
        assert_eq!((r.stars, r.crimes, r.why.as_str()), (2, 2, "you killed police officer #7"));
        // "Never wanted" / "Ignored by all": crimes are dropped, nothing is given.
        s.note(crime(CopyCrime::CarBlownUp, true, 3.0), 40_000);
        assert_eq!(s.due(0, false, 45_000), None);
        assert!(!s.has_pending());
        assert_eq!(s.due(0, true, 46_000), None);
    }

    #[test]
    fn a_spree_adds_stars_up_to_three_and_reports_are_spaced() {
        let mut s = StandIn::new();
        // A hurt alone gives one star and does not count for a spree.
        s.note(crime(CopyCrime::Hurt, false, 1.0), 0);
        assert_eq!(s.due(0, true, 2_000).map(|r| r.stars), Some(1));
        // Reports are spaced: a kill right after waits for REPORT_GAP_MS (its grace is over).
        s.note(crime(CopyCrime::Killed, false, 1.0), 2_100);
        assert_eq!(s.due(0, true, 3_700), None);
        assert_eq!(s.due(0, true, 4_000).map(|r| r.stars), Some(1));
        // Ten more kills within the minute (eleven): 1 + 11 / 5 = 3 stars.
        for i in 0..10 {
            s.note(crime(CopyCrime::Killed, false, 1.0), 6_000 + i * 100);
        }
        assert_eq!(s.due(1, true, 6_900), None, "grace");
        let r = s.due(1, true, 8_000).expect("spree");
        assert_eq!((r.stars, r.crimes), (3, 10));
        // Never more than MAX_STAND_IN_STARS: the rest is the game's to give.
        for i in 0..20 {
            s.note(crime(CopyCrime::CarBlownUp, true, 1.0), 9_000 + i);
        }
        assert_eq!(s.due(0, true, 11_000).map(|r| r.stars), Some(MAX_STAND_IN_STARS));
        // A minute later the spree is over: one kill is one star again.
        s.note(crime(CopyCrime::Killed, false, 1.0), 100_000);
        assert_eq!(s.due(0, true, 102_000).map(|r| r.stars), Some(1));
        // A crime that keeps coming does not put the report off.
        let mut s = StandIn::new();
        for t in (0..3_000).step_by(200) {
            s.note(crime(CopyCrime::Hurt, false, 1.0), t);
        }
        assert!(s.due(0, true, 3_000).is_some());
    }

    #[test]
    fn the_guard_lifts_the_hold_only_when_no_unit_comes_and_holds_again_after() {
        let mut g = Guard::new();
        // Wanted, units come in time: nothing is lifted.
        assert!(g.step(true, 1, 0, 0).is_empty());
        assert_eq!(g.step(true, 1, 2, 3_000), vec![GuardEvent::Units { n: 2, since_lift_ms: None }]);
        assert!(g.step(true, 1, 0, 20_000).is_empty(), "units left: still not lifted");
        assert!(!g.lifted());
        assert!(g.step(true, 0, 0, 21_000).is_empty());
        // Wanted again, no unit for LIFT_AFTER_MS: lifted.
        assert!(g.step(true, 2, 0, 30_000).is_empty());
        assert!(g.step(true, 2, 0, 30_000 + LIFT_AFTER_MS - 1).is_empty());
        assert_eq!(g.step(true, 2, 0, 30_000 + LIFT_AFTER_MS), vec![GuardEvent::Lift { waited_ms: LIFT_AFTER_MS, learned: false }]);
        assert!(g.lifted());
        // Units come 4 s later: learned.
        assert_eq!(g.step(true, 2, 1, 42_000), vec![GuardEvent::Units { n: 1, since_lift_ms: Some(4_000) }]);
        // Stars gone: held again after REHOLD_AFTER_MS, not before (stars back in between keep it).
        assert!(g.step(true, 0, 0, 50_000).is_empty());
        assert!(g.step(true, 1, 0, 52_000).is_empty());
        assert!(g.step(true, 0, 0, 53_000).is_empty());
        assert!(g.step(true, 0, 0, 53_000 + REHOLD_AFTER_MS - 1).is_empty());
        assert_eq!(g.step(true, 0, 0, 53_000 + REHOLD_AFTER_MS), vec![GuardEvent::Rehold]);
        assert!(!g.lifted());
        // Next stars: lifted at once (a lift brought units before), and that stays known after
        // following ends and starts again.
        assert!(g.step(false, 0, 0, 60_000).is_empty());
        assert_eq!(g.step(true, 1, 0, 70_000), vec![GuardEvent::Lift { waited_ms: 0, learned: true }]);
    }

    #[test]
    fn a_lift_that_brings_no_unit_is_said_once_and_not_learned() {
        let mut g = Guard::new();
        g.step(true, 1, 0, 0);
        assert!(matches!(g.step(true, 1, 0, LIFT_AFTER_MS)[..], [GuardEvent::Lift { learned: false, .. }]));
        assert!(g.step(true, 1, 0, LIFT_AFTER_MS + LIFT_JUDGED_MS - 1).is_empty());
        assert_eq!(g.step(true, 1, 0, LIFT_AFTER_MS + LIFT_JUDGED_MS), vec![GuardEvent::LiftDidNotHelp]);
        assert!(g.step(true, 1, 0, LIFT_AFTER_MS + LIFT_JUDGED_MS + 5_000).is_empty());
        // Following ends while lifted: reset (the hold's end restores the caps), nothing learned.
        assert!(g.step(false, 1, 0, 40_000).is_empty());
        assert!(!g.lifted());
        assert!(g.step(true, 1, 0, 41_000).is_empty(), "waits again, not at once");
    }

    #[test]
    fn unit_cars_stay_theirs_for_a_while_after_the_units_got_out() {
        let mut c = UnitCars::default();
        c.note(0xA00, 1_000);
        c.note(0xB00, 1_000);
        c.note(0xA00, 50_000);
        assert_eq!(c.current(60_000, 90_000, |_| true), vec![0xA00, 0xB00]);
        // B: 90 s since a unit sat in it; A: gone from the game.
        assert_eq!(c.current(91_000, 90_000, |car| car != 0xA00), Vec::<u64>::new());
    }
}
