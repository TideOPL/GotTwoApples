// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared traffic, this game's side (the rules are in `gottwoapples_coop_proto`'s docs, "Traffic").
//!
//! The server says what this player is ([`TrafficRole`]):
//! - **solo**: its own traffic, nothing to do;
//! - **owner**: its own traffic, reported for its followers;
//! - **follower**: its own traffic is hidden (`hook.rs` holds the population at 0 and removes
//!   what is left) and copies of the owner's are shown, moved from the owner's lists the way
//!   other players' cars are ([`Track`]).
//!
//! With a server that knows round 2 ([`TrafficRole::round2`]):
//! - an owner sends whole sets (cars and people, [`Settings::set_hz`] a second) and, between
//!   them, updates of the cars near the group that moved ([`Settings::update_hz`] a second in
//!   all), with what each one has been through (wrecked, blown up, part health; dead, knocked
//!   over, health). Older servers get one whole list 10 times a second, as before;
//! - a follower spawns copies within [`Settings::show_cars_m`] / [`Settings::show_peds_m`] of
//!   itself and only loads the models of those further out (the "announce ring"), so they appear
//!   at once when they come in, where they are drawn ([`super::interp::Track::peek`]);
//! - a copy that leaves the owner's list stays [`Settings::grace_ms`] (it may come back);
//! - the owner's damage is put on the copies once ([`CarDraw`], [`PedDraw`]);
//! - what the player does to a copy here (shot, run over, blown up: `hook.rs` reads it,
//!   [`CopyReading`]) is sent to the owner as hits ([`TrafficBook::observe`],
//!   [`TrafficBook::take_hits`]); the owner's game applies them to its own traffic
//!   ([`TrafficBook::on_hits`]) and its next lists say how it went. A kill or wreck the owner never
//!   confirms is undone after [`CONFIRM`]: the copy is shown again as the owner has it.
//!
//! A follower that stops following (it became owner, or left the group) keeps its copies as its
//! own traffic ("adopted"): nothing vanishes in front of anyone. As owner it reports them with the
//! ids it was shown ([`tflag::ADOPTED`]), so the server keeps those ids and the other followers'
//! copies stay where they are. A copy the player gets into at the wheel leaves the traffic and
//! becomes the player's car ([`TrafficLink`] on its registration); a traffic car someone else got
//! into becomes that player's co-op car (its copy, or the owner's own car, is reused for it).
//!
//! Police (a server that knows it, [`TrafficRole::police`]; docs/research/police/NOTES.md):
//! - car records carry the siren state and, now and then, the car's look (kit, preset, parts): an
//!   owner sends a look with a car's first sets and every [`LOOK_EVERY_MS`] after; a copy gets
//!   the look (`hook.rs` applies the preset, then the parts) and then the siren state, each tried
//!   again a few times when the game did not take it ([`CarDraw::look`], [`CarDraw::siren`]);
//! - every sharing player reports the units its own wanted level brought ([`Self::build_dispatch`],
//!   keys from the same run as its traffic), whatever its role, and shows other players'
//!   ([`Self::on_dispatch`]): these copies ([`CarCopy::src`] = that player) are never adopted,
//!   kept or removed with the traffic, can be hurt in any role (hits go to that player), and go
//!   when that player's sets stop coming ([`DISPATCH_TIMEOUT`]).
//!
//! Nothing here touches the game: `hook.rs` reads and moves the entities.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use gottwoapples_coop_proto::traffic::{
    DEFAULT_CARS, DEFAULT_PEDS, LOOK_EVERY_MS, MAX_CARS, MAX_CARS_SET, MAX_DISPATCH_CARS, MAX_DISPATCH_PEDS, MAX_HITS, MAX_PEDS, MAX_PEDS_SET,
    NON_LAW_LOOK_EVERY_MS, SetAssembler, cstat, hit, nearest_first, pstat, tflag,
};
use gottwoapples_coop_proto::{
    ListKind, PlayerState, RoleKind, TrafficCar, TrafficCarStatus, TrafficHit, TrafficHits, TrafficLink, TrafficLook, TrafficMsg, TrafficPed, TrafficPedStatus,
    TrafficRole, VehicleState, health_from_u8, health_to_u8, seq_newer,
};

use super::interp::{Sampled, Track};
use super::police::{CopyCrime, CrimeSeen};

/// How often an owner reads and reports its traffic to an older server (pedestrians every
/// other time).
pub const REPORT_EVERY: Duration = Duration::from_millis(100);
/// Pedestrian copies spawned per tick at most (cars spawn one at a time anyway).
pub const PED_SPAWNS_PER_TICK: usize = 2;
/// A follower removes its own leftover traffic within this distance, this many per tick, twice a
/// second (drivers before their cars: the game deletes through a ring buffer that can overflow).
pub const SWEEP_RADIUS_M: f32 = 150.0;
pub const SWEEP_PER_TICK: usize = 8;
pub const SWEEP_EVERY: Duration = Duration::from_millis(500);
/// Right after it starts following, a player sweeps every tick this long: its own traffic goes
/// while the copies come, so the street never shows both.
pub const SWEEP_FAST_FOR: Duration = Duration::from_secs(3);
/// A car copy that left the owner's list waits at least this long (server ms) before it is
/// removed: a traffic car someone got into leaves the list as it becomes a co-op car, which
/// reuses the copy.
const LEAVING_MIN_MS: f64 = 1000.0;
/// Taken-over entities further than this from the player are removed (the game will not: they
/// were spawned as copies).
pub const ADOPTED_DROP_M: f32 = 200.0;
/// A copy that vanished from the game is spawned again after this long at the earliest.
const RESPAWN_AFTER_MS: f64 = 2000.0;
/// Copies the player got into, remembered for the registration's link this long.
const RELEASED_KEEP: Duration = Duration::from_secs(10);
/// Models of copies further out than the shown ring loaded at most this many at once.
const PRELOAD_MAX: usize = 24;
/// The same state again within this long (server ms) is not a new sample: it would stop the copy
/// for a moment (an update and a set can carry the same reading).
const SAME_STATE_MS: f64 = 400.0;
/// Copies within this of the player are read for hits (m).
pub const WATCH_M: f32 = 150.0;
/// How often `hook.rs` reads the copies near the player for hits.
pub const WATCH_EVERY: Duration = Duration::from_millis(100);
/// The owner's game has this long to say that a kill or wreck done here happened there too;
/// then the copy is shown as it is there again (spawned anew).
pub const CONFIRM: Duration = Duration::from_secs(5);
/// After a hit here, a healthier state from the owner (sent before the hit got there) is not put
/// back on the copy for this long.
const HIT_HOLD: Duration = Duration::from_millis(1500);
/// What a copy reads right after the owner's state was put on it is not a hit (it settles).
const SETTLE: Duration = Duration::from_millis(500);
/// Damage is sent at most this often per copy (collected meanwhile).
const DAMAGE_EVERY: Duration = Duration::from_millis(250);
/// Kills, wrecks and blasts are sent this many times, this far apart (one seq: applied once).
const REPEATS: u8 = 3;
const REPEAT_EVERY: Duration = Duration::from_millis(150);
/// New hits a second at most (kills, wrecks and blasts always go).
const HITS_PER_SEC: usize = 20;
/// A person knocked over here counts as a hit again only after this long.
const RAGDOLL_HIT_EVERY: Duration = Duration::from_millis(1500);
/// A copy the owner says is still down but that got up here is knocked over again after this.
const RAGDOLL_AGAIN: Duration = Duration::from_millis(1200);
/// Owner side: a car seen blowing up is reported as blown up this long (followers blow their
/// copy up once; a car that was a wreck already when first seen is never said to blow up).
const EXPLODED_FOR: Duration = Duration::from_secs(3);
/// Copies this near a blast the owner's game had (put on a copy here) are not read for hits for a
/// moment: the blast here hurts them as it did there.
const ECHO_M: f32 = 25.0;
const ECHO_FOR: Duration = Duration::from_secs(3);
/// Part health at or below this is gone (engine: wrecked; engine and petrol tank: blown up).
pub const DEAD_PART: f32 = 0.002;
/// Part health and health changes smaller than these are not worth a hit or a setter call.
const PART_STEP: f32 = 0.03;
const HEALTH_STEP: f32 = 0.04;
/// Traffic events logged at most this many per window; the rest are counted.
const LOG_WINDOW: Duration = Duration::from_secs(10);
const LOG_PER_WINDOW: u32 = 12;
/// How often a line on how sharing goes is logged.
const STATS_EVERY: Duration = Duration::from_secs(30);
/// Police: a copy's look as `hook.rs` fits it (its kit and preset, then the parts).
pub fn veh_looks_of(l: &TrafficLook) -> gottwoapples_coop_proto::VehLooks {
    crate::coop::cars::car_looks(Some(gottwoapples_coop_proto::VehKit { kit: l.kit, preset: l.preset }), l.parts().iter().copied())
}

/// Police: a player's dispatched units are read and sent this often while there are any, and
/// empty sets for this long after the last one went (so the others' copies go at once).
pub const DISPATCH_EVERY: Duration = Duration::from_millis(100);
const DISPATCH_TAIL: Duration = Duration::from_secs(1);
/// Police: another player's units whose sets stopped coming this long ago are removed.
pub const DISPATCH_TIMEOUT: Duration = Duration::from_secs(2);
/// Police: a police/emergency car flagged [`tflag::HAS_LOOK`] waits this long (server ms) for
/// its look before its copy is spawned without it.
const LOOK_WAIT_MS: f64 = 1500.0;
/// Non-police cars flagged [`tflag::HAS_LOOK`] wait at most this long (server ms) before spawning.
const NON_LAW_LOOK_WAIT_MS: f64 = 400.0;
/// Police: tries at fitting a look on a copy, and at setting its siren state, this far apart.
pub const LOOK_TRIES: u8 = 5;
const LOOK_RETRY: Duration = Duration::from_secs(2);
pub const SIREN_TRIES: u8 = 5;
const SIREN_RETRY: Duration = Duration::from_secs(1);
/// Owner side: a police car's look goes with its first this many sets, then every [`LOOK_EVERY_MS`].
const LOOK_FIRST_SETS: u8 = 3;
/// Owner side: non-police cars that carry a look send it with their first this many sets, then
/// every [`NON_LAW_LOOK_EVERY_MS`] (staggered).
const NON_LAW_LOOK_FIRST_SETS: u8 = 2;

/// Shared traffic settings (`[coop] traffic_*` in the config).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// How far an owner looks for its traffic (m from itself).
    pub radius_m: f32,
    /// A follower spawns car copies within this of itself (m); further out only their models
    /// are loaded, so they appear at once when they come in.
    pub show_cars_m: f32,
    /// The same for people.
    pub show_peds_m: f32,
    /// Most cars and people an owner shares (nearest to its group first).
    pub cars: usize,
    pub peds: usize,
    /// Whole sets an owner sends a second (with the people), and car sends a second in all
    /// (updates of the cars near the group in between). Servers that know round 2 only.
    pub set_hz: u32,
    pub update_hz: u32,
    /// Updates carry the cars within this of the group (m).
    pub near_m: f32,
    /// A copy that left the owner's list stays this long (ms), in case it comes back.
    pub grace_ms: u32,
    /// Copies can be hurt here and what is done to them is sent to their owner; hits from
    /// followers are applied to this game's traffic.
    pub hits: bool,
    /// A follower fades its own leftover traffic out over this long (ms) before removing it
    /// ([`FadeBook`]); 0 = removed at once, as before.
    pub fade_ms: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            radius_m: 320.0,
            show_cars_m: 260.0,
            show_peds_m: 150.0,
            cars: DEFAULT_CARS,
            peds: DEFAULT_PEDS,
            set_hz: 10,
            update_hz: 20,
            near_m: 150.0,
            grace_ms: 4000,
            hits: true,
            fade_ms: DEFAULT_FADE_MS,
        }
    }
}

impl Settings {
    pub const DEFAULT: Self = Self {
        radius_m: 320.0,
        show_cars_m: 260.0,
        show_peds_m: 150.0,
        cars: DEFAULT_CARS,
        peds: DEFAULT_PEDS,
        set_hz: 10,
        update_hz: 20,
        near_m: 150.0,
        grace_ms: 4000,
        hits: true,
        fade_ms: DEFAULT_FADE_MS,
    };

    /// Within what the protocol and the game allow.
    pub fn clamped(self) -> Self {
        let set_hz = self.set_hz.clamp(1, 20);
        Self {
            radius_m: self.radius_m.clamp(100.0, 400.0),
            show_cars_m: self.show_cars_m.clamp(50.0, 400.0),
            show_peds_m: self.show_peds_m.clamp(30.0, 300.0),
            cars: self.cars.min(MAX_CARS_SET),
            peds: self.peds.min(MAX_PEDS_SET),
            set_hz,
            update_hz: self.update_hz.clamp(set_hz, 20),
            near_m: self.near_m.clamp(30.0, 300.0),
            grace_ms: self.grace_ms.min(10_000),
            hits: self.hits,
            fade_ms: self.fade_ms.min(MAX_FADE_MS),
        }
    }

    /// The time between sends at `hz` (a tenth short of it: frames do not land exactly).
    fn every(hz: u32) -> Duration {
        Duration::from_micros(900_000 / u64::from(hz.clamp(1, 20)))
    }
}

/// Which traffic cars carry a [`TrafficLook`] (kit, preset, parts) on the wire.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LookPolicy {
    /// Police / emergency cars (`LAW`, `DISPATCHED`, or active siren), plus any ordinary car
    /// whose look differs from a registered model default ([`TrafficBook::register_model_default_look`]
    /// or [`TrafficBook::register_model_default_preset`]). Ordinary traffic cars without a known
    /// non-default variant skip the 201-byte look payload so sets stay compact.
    #[default]
    PoliceOrNonDefault,
    /// Police / emergency cars only (never ordinary traffic).
    PoliceOnly,
    /// Every car with a mod component (non-police looks refresh slowly and staggered).
    All,
}

impl LookPolicy {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "default" | "non_default" | "non-default" | "auto" => Some(Self::PoliceOrNonDefault),
            "police" | "emergency" => Some(Self::PoliceOnly),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::PoliceOrNonDefault => "non_default",
            Self::PoliceOnly => "police",
            Self::All => "all",
        }
    }
}

/// Owner-side sticky membership, distance hysteresis, and look policy for shared traffic
/// (`[coop] traffic_sticky_*`, `traffic_looks`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StickySettings {
    /// Incumbent cars within this distance of any group player (m) get doubled hysteresis margin.
    pub keep_m: f32,
    /// Minimum distance margin (m) a newcomer car must beat an incumbent by to evict it
    /// (doubled inside `keep_m`).
    pub car_hyst_m: f32,
    /// Minimum relative margin (fraction, e.g. `0.15` = 15%) a newcomer car must beat an
    /// incumbent by: `newcomer_dist + incumbent_dist * car_hyst_pct < incumbent_dist`.
    pub car_hyst_pct: f32,
    /// Extra distance margin (m) protecting parked incumbent cars so passing traffic does not
    /// knock parked cars out of the set.
    pub parked_bonus_m: f32,
    /// Minimum dwell time (ms) an incumbent car stays before a closer newcomer may evict it.
    pub car_dwell_ms: u32,
    /// Distance margin (m) and dwell time (ms) for pedestrian incumbents.
    pub ped_hyst_m: f32,
    pub ped_dwell_ms: u32,
    /// How long (ms) an owner keeps an entity's report key after it briefly drops out of the
    /// scan, so returning within this window reuses the same key (and server id).
    pub key_grace_ms: u32,
    /// Which cars carry a [`TrafficLook`] payload.
    pub look_policy: LookPolicy,
}

impl StickySettings {
    pub const DEFAULT: Self = Self {
        keep_m: 140.0,
        car_hyst_m: 35.0,
        car_hyst_pct: 0.15,
        parked_bonus_m: 25.0,
        car_dwell_ms: 6_000,
        ped_hyst_m: 20.0,
        ped_dwell_ms: 4_000,
        key_grace_ms: 6_000,
        look_policy: LookPolicy::PoliceOrNonDefault,
    };

    pub fn clamped(self) -> Self {
        let d = Self::DEFAULT;
        let f = |v: f32, lo: f32, hi: f32, def: f32| if v.is_finite() { v.clamp(lo, hi) } else { def };
        Self {
            keep_m: f(self.keep_m, 0.0, 320.0, d.keep_m),
            car_hyst_m: f(self.car_hyst_m, 0.0, 200.0, d.car_hyst_m),
            car_hyst_pct: f(self.car_hyst_pct, 0.0, 0.75, d.car_hyst_pct),
            parked_bonus_m: f(self.parked_bonus_m, 0.0, 200.0, d.parked_bonus_m),
            car_dwell_ms: self.car_dwell_ms.min(60_000),
            ped_hyst_m: f(self.ped_hyst_m, 0.0, 150.0, d.ped_hyst_m),
            ped_dwell_ms: self.ped_dwell_ms.min(60_000),
            key_grace_ms: self.key_grace_ms.min(30_000),
            look_policy: self.look_policy,
        }
    }
}

impl Default for StickySettings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

static STICKY_TUNING: Mutex<StickySettings> = Mutex::new(StickySettings::DEFAULT);

/// Sets the global sticky / hysteresis / looks tuning (config load and Ctrl+F7 reload).
pub fn set_sticky_tuning(s: StickySettings) {
    *STICKY_TUNING.lock().unwrap_or_else(|e| e.into_inner()) = s.clamped();
}

/// The global sticky / hysteresis / looks tuning in use.
pub fn sticky_tuning() -> StickySettings {
    *STICKY_TUNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A follower's own leftover traffic fades out over this long by default (ms), and at most.
pub const DEFAULT_FADE_MS: u32 = 1000;
pub const MAX_FADE_MS: u32 = 5000;

// ---- A follower's own traffic: faded out, then removed (docs/research/leonida/NOTES.md,
// proposal 6). The sweep in `hook.rs` decides what may go (never police units, other players'
// people, copies, cars with a player in them; every removal through its guarded remove); this
// book only says when.

/// How often `hook.rs` puts the fading alpha on (20 steps a second look smooth enough).
pub const FADE_STEP: Duration = Duration::from_millis(50);
/// Most of this game's own people and cars fading at once, and fades started per sweep.
pub const FADE_MAX: usize = 48;
pub const FADE_STARTS_PER_SWEEP: usize = 16;
/// A fade a sweep has not seen for this long (it went out of the sweep's reach, or the sweep
/// stopped) is called off: the entity is made solid again.
pub const FADE_STALE_MS: u64 = 3_000;

/// The alpha (255 solid, 0 unseen) `elapsed_ms` into a fade of `fade_ms`.
pub fn fade_alpha(elapsed_ms: u64, fade_ms: u32) -> u8 {
    if fade_ms == 0 {
        return 0;
    }
    let left = 1.0 - (elapsed_ms as f32 / fade_ms as f32).clamp(0.0, 1.0);
    (left * 255.0).round() as u8
}

/// One of this game's own people or cars fading out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fading {
    pub entity: u64,
    pub car: bool,
    /// Whoever sat in the car when its fade began (faded with it).
    pub riders: Vec<u64>,
    pub since_ms: u64,
    /// When a sweep last found it removable.
    seen_ms: u64,
}

/// What the sweep is to do with an entity it may remove ([`FadeBook::removable`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FadeStep {
    /// Its fade began now: leave it.
    Started,
    /// Still fading: leave it.
    Fading,
    /// Faded out (or fading is off): remove it now, within the sweep's limits.
    Remove,
    /// No room for another fade this sweep: leave it for a later one.
    Wait,
}

/// The follower's fades.
#[derive(Clone, Debug, Default)]
pub struct FadeBook {
    fading: Vec<Fading>,
    /// Fades started since the last [`FadeBook::take_counts`], and entities removed after one.
    started: u32,
    finished: u32,
}

impl FadeBook {
    pub const fn new() -> Self {
        Self { fading: Vec::new(), started: 0, finished: 0 }
    }

    pub fn len(&self) -> usize {
        self.fading.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fading.is_empty()
    }

    pub fn is_fading(&self, entity: u64) -> bool {
        self.fading.iter().any(|f| f.entity == entity || f.riders.contains(&entity))
    }

    /// A sweep found `entity` removable (`car`, with `riders` in it). `starts_left`: fades this
    /// sweep may still start (counted down). With `fade_ms` 0 everything goes at once.
    pub fn removable(&mut self, entity: u64, car: bool, riders: &[u64], now_ms: u64, fade_ms: u32, starts_left: &mut usize) -> FadeStep {
        if fade_ms == 0 {
            return FadeStep::Remove;
        }
        if let Some(f) = self.fading.iter_mut().find(|f| f.entity == entity) {
            f.seen_ms = now_ms;
            for r in riders {
                if !f.riders.contains(r) {
                    f.riders.push(*r);
                }
            }
            return if now_ms.saturating_sub(f.since_ms) >= u64::from(fade_ms) { FadeStep::Remove } else { FadeStep::Fading };
        }
        if *starts_left == 0 || self.fading.len() >= FADE_MAX {
            return FadeStep::Wait;
        }
        *starts_left -= 1;
        self.started += 1;
        self.fading.push(Fading { entity, car, riders: riders.to_vec(), since_ms: now_ms, seen_ms: now_ms });
        FadeStep::Started
    }

    /// `entity` was asked to go (it and its riders are forgotten).
    pub fn removed(&mut self, entity: u64) {
        let before = self.fading.len();
        self.fading.retain(|f| f.entity != entity);
        if self.fading.len() < before {
            self.finished += 1;
        }
    }

    /// A sweep found `entity` must stay after all (a cop while wanted, a player got in, ...): its
    /// fade is called off. Returns what to make solid again (it and its riders), if it was fading.
    pub fn keep(&mut self, entity: u64) -> Vec<u64> {
        match self.fading.iter().position(|f| f.entity == entity) {
            Some(i) => {
                let f = self.fading.swap_remove(i);
                std::iter::once(f.entity).chain(f.riders).collect()
            }
            None => Vec::new(),
        }
    }

    /// `entity` is gone from the game (removed by anyone): forgotten, as a fading entity or a rider.
    pub fn gone(&mut self, entity: u64) {
        self.fading.retain(|f| f.entity != entity);
        for f in &mut self.fading {
            f.riders.retain(|&r| r != entity);
        }
    }

    /// The alphas to put on now, every fading entity and its riders; fades no sweep has seen for
    /// [`FADE_STALE_MS`] are called off (returned second: make them solid again).
    pub fn alphas(&mut self, now_ms: u64, fade_ms: u32) -> (Vec<(u64, u8)>, Vec<u64>) {
        let mut solid = Vec::new();
        self.fading.retain(|f| {
            let stale = now_ms.saturating_sub(f.seen_ms) >= FADE_STALE_MS;
            if stale {
                solid.push(f.entity);
                solid.extend(&f.riders);
            }
            !stale
        });
        let alphas = self
            .fading
            .iter()
            .flat_map(|f| {
                let a = fade_alpha(now_ms.saturating_sub(f.since_ms), fade_ms);
                std::iter::once((f.entity, a)).chain(f.riders.iter().map(move |&r| (r, a)))
            })
            .collect();
        (alphas, solid)
    }

    /// Following ended: every fade is called off (returned: make them solid again).
    pub fn clear(&mut self) -> Vec<u64> {
        self.fading.drain(..).flat_map(|f| std::iter::once(f.entity).chain(f.riders)).collect()
    }

    /// (fades started, entities removed after one) since the last call.
    pub fn take_counts(&mut self) -> (u32, u32) {
        (std::mem::take(&mut self.started), std::mem::take(&mut self.finished))
    }
}

// ---- An owner's traffic, nearest to the nearest group player first (proposal 6).

/// An owner's scan reaches this much past its own radius at most, for group members further off.
pub const GROUP_REACH_MAX_M: f32 = 150.0;

/// How far from the owner (`me`) its traffic scan must look so that every group player
/// (`points`) has its `radius` around it covered (up to [`GROUP_REACH_MAX_M`] more).
pub fn group_scan_reach(me: [f32; 3], points: &[[f32; 3]], radius: f32) -> f32 {
    let far = points.iter().map(|p| dist2(me, *p).sqrt()).fold(0.0f32, f32::max);
    radius + far.min(GROUP_REACH_MAX_M)
}

/// Candidates within `radius` of any group player (`points`, the owner among them), nearest to
/// their nearest player first, at most `limit` (the closest are sent first).
pub fn rank_for_group<T>(items: &mut Vec<T>, pos: impl Fn(&T) -> [f32; 3], points: &[[f32; 3]], radius: f32, limit: usize) {
    let r2 = radius * radius;
    items.retain(|t| points.iter().any(|p| dist2(pos(t), *p) <= r2));
    nearest_first(items, pos, points, limit);
}

/// Sticky variant of [`rank_for_group`]: entities already in `incumbents` receive a `margin_m`
/// distance bonus when cutting to `limit`, then the kept candidates are returned nearest-first.
pub fn rank_for_group_sticky<T>(
    items: &mut Vec<T>,
    id: impl Fn(&T) -> u64,
    pos: impl Fn(&T) -> [f32; 3],
    incumbents: &[u64],
    points: &[[f32; 3]],
    radius: f32,
    margin_m: f32,
    limit: usize,
) {
    let r2 = radius * radius;
    items.retain(|t| points.iter().any(|p| dist2(pos(t), *p) <= r2));
    if limit == 0 {
        items.clear();
        return;
    }
    let d_of = |p: [f32; 3]| {
        if points.is_empty() {
            0.0
        } else {
            points.iter().map(|q| dist2(p, *q).sqrt()).fold(f32::INFINITY, f32::min)
        }
    };
    let mut keyed: Vec<(f32, f32, usize)> = items
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let d = d_of(pos(t));
            let eff = if incumbents.contains(&id(t)) { (d - margin_m).max(0.0) } else { d };
            (eff, d, i)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)).then(a.2.cmp(&b.2)));
    keyed.truncate(limit);
    keyed.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.2.cmp(&b.2)));
    let mut slots: Vec<Option<T>> = items.drain(..).map(Some).collect();
    items.extend(keyed.into_iter().filter_map(|(_, _, i)| slots[i].take()));
}

/// Selects up to `limit` entities from `items` with sticky membership and distance hysteresis:
/// 1. Live incumbents already in `active` stay first.
/// 2. Any free slots up to `limit` are filled with the nearest newcomers.
/// 3. Once full, a nearer newcomer only evicts an incumbent that has dwelled at least `dwell`
///    and is clearly farther by the hysteresis margin:
///    `max(base_m, incumbent_dist * hyst_pct) + parked_bonus`, where `base_m` is `2 * hyst_m`
///    when the incumbent is within `keep_m` (else `hyst_m`), and `parked_bonus` protects parked
///    cars. When multiple incumbents are eligible, the farthest effective (moving before parked)
///    incumbent is evicted first.
///
/// Updates `active` with the kept entities (preserving each incumbent's admission time) and leaves
/// `items` sorted nearest-first by true distance. Returns how many incumbents were evicted.
/// Like [`sticky_select`], also returning how many prior incumbents were kept in the final set:
/// `(evicted, sticky_kept)`.
#[allow(clippy::too_many_arguments)]
pub fn sticky_select_with_stats<T>(
    items: &mut Vec<T>,
    id_of: impl Fn(&T) -> u64,
    pos_of: impl Fn(&T) -> [f32; 3],
    parked_of: impl Fn(&T) -> bool,
    points: &[[f32; 3]],
    limit: usize,
    active: &mut Vec<(u64, Instant)>,
    now: Instant,
    keep_m: f32,
    hyst_m: f32,
    hyst_pct: f32,
    parked_bonus_m: f32,
    dwell: Duration,
) -> (usize, usize) {
    if limit == 0 || items.is_empty() {
        items.clear();
        active.clear();
        return (0, 0);
    }
    let dist_to_group = |p: [f32; 3]| {
        if points.is_empty() {
            0.0
        } else {
            points.iter().map(|q| dist2(p, *q).sqrt()).fold(f32::INFINITY, f32::min)
        }
    };
    #[derive(Clone, Copy)]
    struct Cand {
        idx: usize,
        entity: u64,
        dist: f32,
        parked: bool,
        admitted: Instant,
        was_incumbent: bool,
    }
    let mut incumbents: Vec<Cand> = Vec::new();
    let mut newcomers: Vec<Cand> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let entity = id_of(item);
        let dist = dist_to_group(pos_of(item));
        let parked = parked_of(item);
        if let Some(&(_, admitted)) = active.iter().find(|&&(e, _)| e == entity) {
            incumbents.push(Cand { idx, entity, dist, parked, admitted, was_incumbent: true });
        } else {
            newcomers.push(Cand { idx, entity, dist, parked, admitted: now, was_incumbent: false });
        }
    }
    let mut evicted = 0usize;
    // If cap shrank (or pre-seeded incumbents exceed limit), keep the nearest incumbents (favoring parked).
    if incumbents.len() > limit {
        incumbents.sort_by(|a, b| {
            let ea = a.dist - if a.parked { parked_bonus_m } else { 0.0 };
            let eb = b.dist - if b.parked { parked_bonus_m } else { 0.0 };
            ea.total_cmp(&eb).then(a.dist.total_cmp(&b.dist)).then(a.idx.cmp(&b.idx))
        });
        evicted += incumbents.len() - limit;
        incumbents.truncate(limit);
    }
    newcomers.sort_by(|a, b| a.dist.total_cmp(&b.dist).then(a.idx.cmp(&b.idx)));
    let free = limit.saturating_sub(incumbents.len());
    let mut rest = newcomers.into_iter();
    for c in rest.by_ref().take(free) {
        incumbents.push(c);
    }
    for cand in rest {
        let mut best: Option<(usize, f32)> = None;
        for (i, inc) in incumbents.iter().enumerate() {
            if now.saturating_duration_since(inc.admitted) < dwell {
                continue;
            }
            let base_m = if inc.dist <= keep_m { hyst_m * 2.0 } else { hyst_m };
            let extra_m = if inc.parked { parked_bonus_m } else { 0.0 };
            let need = base_m.max(inc.dist * hyst_pct) + extra_m;
            if cand.dist + need < inc.dist {
                // Evict the incumbent farthest out (moving cars before parked ones at similar range).
                let score = inc.dist - extra_m;
                if best.is_none_or(|(_, s)| score > s) {
                    best = Some((i, score));
                }
            }
        }
        if let Some((victim, _)) = best {
            incumbents[victim] = cand;
            evicted += 1;
        } else {
            // Remaining newcomers are no closer than `cand`, so none can beat any incumbent either.
            break;
        }
    }
    let sticky_kept = incumbents.iter().filter(|c| c.was_incumbent).count();
    incumbents.sort_by(|a, b| a.dist.total_cmp(&b.dist).then(a.idx.cmp(&b.idx)));
    active.clear();
    active.extend(incumbents.iter().map(|c| (c.entity, c.admitted)));
    let mut slots: Vec<Option<T>> = items.drain(..).map(Some).collect();
    items.extend(incumbents.into_iter().filter_map(|c| slots[c.idx].take()));
    (evicted, sticky_kept)
}

#[allow(clippy::too_many_arguments)]
pub fn sticky_select<T>(
    items: &mut Vec<T>,
    id_of: impl Fn(&T) -> u64,
    pos_of: impl Fn(&T) -> [f32; 3],
    parked_of: impl Fn(&T) -> bool,
    points: &[[f32; 3]],
    limit: usize,
    active: &mut Vec<(u64, Instant)>,
    now: Instant,
    keep_m: f32,
    hyst_m: f32,
    hyst_pct: f32,
    parked_bonus_m: f32,
    dwell: Duration,
) -> usize {
    sticky_select_with_stats(items, id_of, pos_of, parked_of, points, limit, active, now, keep_m, hyst_m, hyst_pct, parked_bonus_m, dwell).0
}

// ---- Kill / wreck events with a position (proposal 7): the fallback for players whose traffic
// is not shared. The sender reads its own people and cars near the player ([`LifeSeen`]) and
// tells what its player killed or wrecked; a receiver applies it to its own nearest one of that
// model ([`life_match`]).

/// How often `hook.rs` reads this game's own people and cars near the player for kills / wrecks.
pub const LIFE_WATCH_EVERY: Duration = Duration::from_millis(250);
/// Within this of the player (m).
pub const LIFE_WATCH_M: f32 = 80.0;
/// A receiver takes its nearest person / car of the model within this of the event (m).
pub const LIFE_MATCH_PED_M: f32 = 3.0;
pub const LIFE_MATCH_CAR_M: f32 = 5.0;
/// Each event goes this many times, this far apart (one id: applied once).
const LIFE_SENDS: u8 = 2;
const LIFE_RESEND_EVERY: Duration = Duration::from_millis(200);
/// Events taken in are remembered this long (a resend is not applied again).
const LIFE_SEEN_KEEP: Duration = Duration::from_secs(10);
/// An entity not read for this long is forgotten (out of reach, gone).
const LIFE_FORGET: Duration = Duration::from_secs(2);
/// At most this many events waiting to go.
const LIFE_QUEUE_MAX: usize = 32;

/// One of this game's own people or cars (not a copy, not a player's) as `hook.rs` read it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LifeSeen {
    pub entity: u64,
    pub car: bool,
    pub model: u64,
    pub pos: [f32; 3],
    /// A person: dead. A car: its engine is dead (wrecked).
    pub dead: bool,
    /// A car: blown up (engine and petrol tank gone).
    pub blown: bool,
}

impl LifeSeen {
    /// 0 fine, 1 dead / wrecked, 2 blown up.
    fn stage(&self) -> u8 {
        if self.car && self.blown {
            2
        } else {
            u8::from(self.dead)
        }
    }
}

/// The kill / wreck events of this game's player: what changed since the last reading, the
/// resends, and the events other players sent (each once).
#[derive(Clone, Debug, Default)]
pub struct LifeBook {
    /// (entity, model, stage, last read).
    known: Vec<(u64, u64, u8, Instant)>,
    next_id: u16,
    /// Events to send: (event, sends so far, last sent).
    out: Vec<(gottwoapples_coop_proto::LifeEvent, u8, Option<Instant>)>,
    /// (from, id, when) of events taken in.
    taken: Vec<(u16, u16, Instant)>,
    /// Counts for the log: events of ours, events taken in, events from players whose traffic we
    /// share (left out).
    pub told: u32,
    pub taken_in: u32,
    pub ignored: u32,
    last_scan: Option<Instant>,
    /// Entities another player's event was applied to here, and when: what happens to them is
    /// not ours to tell (it would go back as an event of ours).
    applied: Vec<(u64, Instant)>,
}

impl LifeBook {
    /// Whether `hook.rs` should read this game's people and cars now (every [`LIFE_WATCH_EVERY`]).
    pub fn scan_due(&mut self, now: Instant) -> bool {
        if self.last_scan.is_some_and(|t| now.saturating_duration_since(t) < LIFE_WATCH_EVERY) {
            return false;
        }
        self.last_scan = Some(now);
        true
    }

    /// What `hook.rs` read now. Returns the kills and wrecks since the last reading that
    /// `mine(kind, pos)` says the player did (they are queued to be sent). An entity seen for
    /// the first time already dead or wrecked brings nothing.
    pub fn observe(&mut self, seen: &[LifeSeen], mine: impl Fn(u8, [f32; 3]) -> bool, now: Instant) -> Vec<gottwoapples_coop_proto::LifeEvent> {
        use gottwoapples_coop_proto::life;
        let mut events = Vec::new();
        for s in seen {
            let stage = s.stage();
            let before = match self.known.iter_mut().find(|k| k.0 == s.entity) {
                Some(k) if k.1 == s.model => {
                    let b = k.2;
                    k.2 = k.2.max(stage);
                    k.3 = now;
                    Some(b)
                }
                Some(k) => {
                    // The slot holds another person / car now.
                    *k = (s.entity, s.model, stage, now);
                    None
                }
                None => {
                    self.known.push((s.entity, s.model, stage, now));
                    None
                }
            };
            let Some(before) = before else { continue };
            if stage <= before || self.applied.iter().any(|a| a.0 == s.entity) {
                continue;
            }
            let kind = match (s.car, stage) {
                (false, _) => life::KILLED,
                (true, 2) => life::EXPLODED,
                (true, _) => life::WRECKED,
            };
            if !mine(kind, s.pos) {
                continue;
            }
            self.next_id = self.next_id.wrapping_add(1).max(1);
            let e = gottwoapples_coop_proto::LifeEvent { id: self.next_id, kind, model: s.model, pos: s.pos };
            if self.out.len() < LIFE_QUEUE_MAX {
                self.out.push((e, 0, None));
            }
            self.told += 1;
            events.push(e);
        }
        self.known.retain(|k| now.saturating_duration_since(k.3) < LIFE_FORGET);
        self.applied.retain(|a| now.saturating_duration_since(a.1) < LIFE_SEEN_KEEP);
        events
    }

    /// Another player's event was applied to `entity` here: its death / wreck is not told back.
    pub fn applied_to(&mut self, entity: u64, now: Instant) {
        self.applied.retain(|a| a.0 != entity);
        self.applied.push((entity, now));
    }

    /// The events to send now (new ones, and resends [`LIFE_RESEND_EVERY`] apart).
    pub fn take_out(&mut self, now: Instant) -> Vec<gottwoapples_coop_proto::LifeEvent> {
        let mut v = Vec::new();
        for (e, n, last) in &mut self.out {
            if last.is_none_or(|t| now.saturating_duration_since(t) >= LIFE_RESEND_EVERY) {
                *n += 1;
                *last = Some(now);
                v.push(*e);
            }
        }
        self.out.retain(|(_, n, _)| *n < LIFE_SENDS);
        v
    }

    /// Events player `from` sent: the ones not taken in before. `shared`: we share traffic with
    /// them (their kills reach us as traffic), so none are taken.
    pub fn accept(&mut self, from: u16, events: &[gottwoapples_coop_proto::LifeEvent], shared: bool, now: Instant) -> Vec<gottwoapples_coop_proto::LifeEvent> {
        self.taken.retain(|t| now.saturating_duration_since(t.2) < LIFE_SEEN_KEEP);
        if shared {
            self.ignored += events.len() as u32;
            return Vec::new();
        }
        let mut v = Vec::new();
        for e in events {
            if self.taken.iter().any(|t| t.0 == from && t.1 == e.id) {
                continue;
            }
            self.taken.push((from, e.id, now));
            self.taken_in += 1;
            v.push(*e);
        }
        v
    }

    /// `entity` is gone from the game (its slot may hold someone else next).
    pub fn forget_entity(&mut self, entity: u64) {
        self.known.retain(|k| k.0 != entity);
    }
}

/// The receiver's pick for an event: its nearest person (or car, as the kind says) of the
/// event's model within [`LIFE_MATCH_PED_M`] / [`LIFE_MATCH_CAR_M`], that the event would still
/// change (alive; a car not yet wrecked, or not yet blown up).
pub fn life_match(ev: &gottwoapples_coop_proto::LifeEvent, candidates: &[LifeSeen]) -> Option<u64> {
    use gottwoapples_coop_proto::life;
    let car = life::is_car(ev.kind);
    let max = if car { LIFE_MATCH_CAR_M } else { LIFE_MATCH_PED_M };
    candidates
        .iter()
        .filter(|c| c.car == car && c.model == ev.model)
        .filter(|c| match ev.kind {
            life::EXPLODED => !c.blown,
            _ => !c.dead && !c.blown,
        })
        .map(|c| (dist2(c.pos, ev.pos), c.entity))
        .filter(|(d2, _)| *d2 <= max * max)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, e)| e)
}

/// A copy of one of the owner's cars.
#[derive(Clone, Debug)]
pub struct CarCopy {
    pub id: u16,
    pub model: u64,
    pub flags: u8,
    /// The model of the owner's driver (0 = none).
    pub driver_model: u64,
    /// What the owner's game says about it.
    pub status: TrafficCarStatus,
    pub track: Track<VehicleState>,
    /// The car in this game (0 = not spawned yet), and its cosmetic driver (0 = none yet).
    pub entity: u64,
    pub driver: u64,
    respawn_at_ms: f64,
    life: CarLife,
    /// Police: 0 for the traffic of the owner shown; else the player whose dispatched unit it is.
    pub src: u16,
    /// Police: the emergency light and siren state (0 = off), and the look (the last one sent).
    pub siren: u8,
    pub look: Option<TrafficLook>,
    /// When it was first listed (server ms): a car with a look to come waits a moment for it.
    first_ms: f64,
}

/// What was done to a car copy here, and read from it.
#[derive(Clone, Debug)]
struct CarLife {
    /// The owner's part health last put on it (engine, body, petrol tank), and when.
    applied: [f32; 3],
    applied_at: Option<Instant>,
    /// Part health last read here.
    seen: Option<[f32; 3]>,
    /// Blown up here (on the owner's word, or by the player here).
    exploded: bool,
    /// Wrecked or blown up by the player here: waiting for the owner's game to say so too.
    wrecked_here: Option<Instant>,
    driver_killed: bool,
    /// Damage done here not sent yet (part health after it), and when it may be.
    damage: Option<[f32; 3]>,
    damage_due: Option<Instant>,
    last_hit: Option<Instant>,
    /// Police: the version of the look being fitted, tries, the last one, and whether it fits.
    look_ver: u32,
    look_tries: u8,
    look_at: Option<Instant>,
    look_done: bool,
    /// Police: the siren state wanted, the one last set (None: not yet, or the game refused it),
    /// tries at it and the last one.
    siren_want: u8,
    siren_set: Option<u8>,
    siren_tries: u8,
    siren_at: Option<Instant>,
}

impl Default for CarLife {
    fn default() -> Self {
        Self {
            applied: [1.0; 3],
            applied_at: None,
            seen: None,
            exploded: false,
            wrecked_here: None,
            driver_killed: false,
            damage: None,
            damage_due: None,
            last_hit: None,
            look_ver: 0,
            look_tries: 0,
            look_at: None,
            look_done: false,
            siren_want: 0,
            siren_set: None,
            siren_tries: 0,
            siren_at: None,
        }
    }
}

/// A copy of one of the owner's pedestrians.
#[derive(Clone, Debug)]
pub struct PedCopy {
    pub id: u16,
    pub model: u64,
    pub flags: u8,
    /// What the owner's game says about them.
    pub status: TrafficPedStatus,
    pub track: Track<PlayerState>,
    pub entity: u64,
    respawn_at_ms: f64,
    life: PedLife,
    /// Police: 0 for traffic; else the player whose dispatched unit they are.
    pub src: u16,
}

impl PedCopy {
    /// Dead in the owner's game.
    fn owner_dead(&self) -> bool {
        self.flags & tflag::DEAD != 0 || self.status.has(pstat::DEAD)
    }
}

/// What was done to a person copy here, and read from them.
#[derive(Clone, Debug)]
struct PedLife {
    /// Killed on the owner's word.
    killed: bool,
    /// Killed by the player here: waiting for the owner's game to say so too.
    dead_here: Option<Instant>,
    /// The owner's health share last put on them, and when.
    applied_health: f32,
    applied_at: Option<Instant>,
    seen_health: Option<f32>,
    seen_ragdoll: bool,
    owner_ragdoll: bool,
    /// Last knocked over on the owner's word, and last said to be knocked over here.
    ragdoll_at: Option<Instant>,
    ragdoll_sent: Option<Instant>,
    /// Health share lost here not sent yet, and when it may be.
    damage: f32,
    damage_due: Option<Instant>,
    last_hit: Option<Instant>,
}

impl Default for PedLife {
    fn default() -> Self {
        Self {
            killed: false,
            dead_here: None,
            applied_health: 1.0,
            applied_at: None,
            seen_health: None,
            seen_ragdoll: false,
            owner_ragdoll: false,
            ragdoll_at: None,
            ragdoll_sent: None,
            damage: 0.0,
            damage_due: None,
            last_hit: None,
        }
    }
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
    /// Engine, body and petrol tank health (0..=1; None: not read).
    pub parts: Option<[f32; 3]>,
    /// Police: the emergency light and siren state (0 = off) and the look (None: not read).
    pub siren: u8,
    pub look: Option<TrafficLook>,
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
    /// Dead, knocked over, health (bits 0 when unhurt).
    pub status: TrafficPedStatus,
}

/// A car copy to move this frame, and what the owner's game did to it since the last frame.
#[derive(Clone, Debug)]
pub struct CarDraw {
    pub id: u16,
    pub entity: u64,
    pub driver: u64,
    pub flags: u8,
    pub sampled: Sampled<VehicleState>,
    /// Put this engine, body and petrol tank health on it.
    pub parts: Option<[f32; 3]>,
    /// Blow it up (once).
    pub explode: bool,
    /// Police: fit this look now (preset, then parts; tell [`TrafficBook::look_result`]), then
    /// set this siren state (after the look: the game refuses a state the car has no part for;
    /// tell [`TrafficBook::siren_result`]). `src`: whose dispatched unit it is (0 = traffic).
    pub look: Option<TrafficLook>,
    pub siren: Option<u8>,
    pub src: u16,
}

/// A pedestrian copy to move this frame, and what the owner's game did to them.
#[derive(Clone, Debug)]
pub struct PedDraw {
    pub id: u16,
    pub entity: u64,
    pub sampled: Sampled<PlayerState>,
    /// Do not walk them: dead, or knocked over (here or at the owner's).
    pub hold: bool,
    /// Dead at the owner's or killed locally (left lying where they fell).
    pub dead: bool,
    /// Owner currently reports `pstat::RAGDOLL`.
    pub owner_ragdoll: bool,
    /// Follower hit-watch last saw this copy ragdolling locally.
    pub local_ragdoll: bool,
    /// Wire [`tflag`] bits carried by the owner's [`TrafficPed`].
    pub flags: u8,
    /// Kill them (once), knock them over, set their health to this share of their maximum.
    pub kill: bool,
    pub ragdoll: bool,
    pub health: Option<f32>,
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

/// What a follower wants spawned this frame ([`TrafficBook::spawn_wants`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wants {
    /// Cars and people within the shown ring, nearest first (people a few per tick).
    pub cars: Vec<Spawn>,
    pub peds: Vec<Spawn>,
    /// Drivers for spawned cars that have one at the owner's: (car id, car entity, driver model).
    pub drivers: Vec<(u16, u64, u64)>,
    /// Models to load now: copies further out (the announce ring), and the drivers to come.
    pub preload: Vec<u64>,
}

/// What a role change means for the game.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoleChange {
    /// Entities to remove (taken-over traffic of a player who now follows someone).
    pub destroy: Vec<u64>,
    /// Copies that are this game's own traffic from now on: give them their own life back.
    pub adopt: Vec<Adopted>,
}

/// What `hook.rs` read from a copy here (followers, [`WATCH_EVERY`], copies within [`WATCH_M`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CopyReading {
    pub entity: u64,
    pub pos: [f32; 3],
    /// People: dead, knocked over, health share (None: not read).
    pub dead: bool,
    pub ragdoll: bool,
    pub health: Option<f32>,
    /// Cars: engine, body and petrol tank health (None: not read), and whether the copy's
    /// driver is dead.
    pub parts: Option<[f32; 3]>,
    pub driver_dead: bool,
}

/// A follower's hit on this game's traffic, for `hook.rs` to apply to the real entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HitOrder {
    pub entity: u64,
    pub car: bool,
    /// [`hit`] kind, with its value and parts as in [`TrafficHit`].
    pub kind: u8,
    pub value: u8,
    pub parts: [u8; 3],
    pub attacker: u16,
    /// The report key (for the log).
    pub key: u16,
}

/// Owner side: one of its cars, to tell when it blows up.
#[derive(Clone, Copy, Debug)]
struct OwnCar {
    entity: u64,
    blown: bool,
    blown_at: Option<Instant>,
}

/// Owner side: what was last sent about a car (updates carry only what changed).
#[derive(Clone, Copy, Debug)]
struct SentCar {
    entity: u64,
    pos: [f32; 3],
    rot: [f32; 4],
    flags: u8,
    status: TrafficCarStatus,
    siren: u8,
}

/// Owner side: a car's look as sent (version, sets it went with, when it last went).
#[derive(Clone, Copy, Debug)]
struct LookSent {
    entity: u64,
    version: u32,
    sends: u8,
    at: Instant,
}

/// Police: another player's dispatched units coming in (sets in parts).
#[derive(Clone, Debug)]
struct DispatchIn {
    src: u16,
    seq: Option<u16>,
    asm: SetAssembler,
    heard: Instant,
}

/// A hit waiting to be sent (again).
#[derive(Clone, Copy, Debug)]
struct Outgoing {
    hit: TrafficHit,
    left: u8,
    next: Instant,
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

/// Adds a car state, unless it is the same reading again shortly after (it would stop the copy).
fn push_car(track: &mut Track<VehicleState>, server_ms: f64, st: VehicleState, clock_now: Option<f64>) {
    let same = track.latest().is_some_and(|l| l.pos == st.pos && l.rot == st.rot);
    if same && track.newest_ms().is_some_and(|t| server_ms - t < SAME_STATE_MS) {
        return;
    }
    track.push(server_ms, st, clock_now);
}

fn push_ped(track: &mut Track<PlayerState>, server_ms: f64, st: PlayerState, clock_now: Option<f64>) {
    let same = track.latest().is_some_and(|l| l.pos == st.pos && l.heading_deg == st.heading_deg);
    if same && track.newest_ms().is_some_and(|t| server_ms - t < SAME_STATE_MS) {
        return;
    }
    track.push(server_ms, st, clock_now);
}

fn dead_part(v: f32) -> bool {
    v <= DEAD_PART
}

/// Wrecked (engine gone) and blown up (engine and petrol tank gone), from part health.
fn wreck_of(p: [f32; 3]) -> (bool, bool) {
    (dead_part(p[0]), dead_part(p[0]) && dead_part(p[2]))
}

fn since(t: Option<Instant>, now: Instant) -> Option<Duration> {
    t.map(|t| now.saturating_duration_since(t))
}

/// Owner side: a remembered report key for one of this game's own traffic entities, kept for
/// [`StickySettings::key_grace_ms`] after it briefly leaves the scan so returning reuses the same
/// key (and server id).
#[derive(Clone, Copy, Debug)]
struct KeyEntry {
    entity: u64,
    model: u64,
    key: u16,
    car: bool,
    last_seen: Instant,
}

/// Registered model default look used by [`LookPolicy::PoliceOrNonDefault`] to decide whether a
/// non-police car differs from its model's default look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DefaultLook {
    /// Full [`TrafficLook::version`] of a bare copy of this model.
    Full(u32),
    /// Default preset hash returned by `veh_default_preset_for_model`.
    Preset(u32),
}

/// Follower-side copy counts for the Traffic Debug Overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FollowerDebugCounts {
    pub listed_cars: usize,
    pub spawned_cars: usize,
    pub listed_peds: usize,
    pub spawned_peds: usize,
    pub waiting_look_cars: usize,
    pub outside_ring_cars: usize,
    pub respawn_cooldown_cars: usize,
    pub leaving_cars: usize,
    pub dispatch_cars_listed: usize,
    pub dispatch_cars_spawned: usize,
}

/// Why a listed traffic car has not spawned yet on the follower.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingCarReason {
    Queued,
    WaitingLook,
    OutsideRing,
    RespawnWait,
}

/// A listed-but-not-spawned traffic car, for optional 3D world debug markers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnspawnedCarInfo {
    pub id: u16,
    pub model: u64,
    pub pos: [f32; 3],
    pub reason: MissingCarReason,
}

/// This game's side of shared traffic.
#[derive(Debug, Default)]
pub struct TrafficBook {
    pub role: TrafficRole,
    pub settings: Settings,
    /// Owner-side sticky membership, distance hysteresis, and look policy.
    pub sticky: StickySettings,
    /// The owner whose copies are shown, and the seqs of the lists taken in.
    shown_owner: u16,
    car_seq: Option<u16>,
    ped_seq: Option<u16>,
    /// Round 2 sets coming in parts.
    sets: SetAssembler,
    pub cars: Vec<CarCopy>,
    pub peds: Vec<PedCopy>,
    pub adopted: Vec<Adopted>,
    /// Report keys of this game's own traffic (with short scan-drop grace).
    keys: Vec<KeyEntry>,
    next_key: u16,
    /// Owner side: currently selected sticky cars and pedestrians (entity, admitted_at).
    active_cars: Vec<(u64, Instant)>,
    active_peds: Vec<(u64, Instant)>,
    /// Registered model default looks for [`LookPolicy::PoliceOrNonDefault`].
    model_defaults: Vec<(u64, DefaultLook)>,
    /// Copies the player got into at the wheel: (entity, id, when).
    released: Vec<(u64, u16, Instant)>,
    last_report: Option<Instant>,
    last_set: Option<Instant>,
    reports: u64,
    last_sweep: Option<Instant>,
    /// When this player started following (fast sweeps first).
    follower_since: Option<Instant>,
    /// Copies that left the owner's list, removed at the server time given.
    leaving: Vec<(CarCopy, f64)>,
    leaving_peds: Vec<(PedCopy, f64)>,
    newest_ms: f64,
    /// The server clock the copies were last drawn at (spawned copies go where they are drawn).
    clock_ms: Option<f64>,
    /// Owner side: cars to tell when they blow up, and what was last sent about each.
    own_cars: Vec<OwnCar>,
    sent: Vec<SentCar>,
    /// Hits on copies waiting to be sent, their seq, and when the last ones were made.
    outbox: Vec<Outgoing>,
    hit_seq: u16,
    hit_times: Vec<Instant>,
    /// Hits applied to this game's traffic lately (attacker, seq): one sent again is applied once.
    hits_seen: Vec<(u16, u16)>,
    /// Blasts the owner's game had, put on copies here (where, when).
    echoes: Vec<([f32; 3], Instant)>,
    log: Vec<String>,
    log_window: Option<Instant>,
    log_count: u32,
    log_dropped: u32,
    /// Lists, sets and updates taken in, reports sent, hits sent and applied (status line, log).
    pub lists_in: u64,
    pub updates_in: u64,
    pub reports_out: u64,
    pub hits_out: u64,
    pub hits_in: u64,
    /// Pop-in diagnostic counters (follower leaves/rescues/culls, owner evictions/scan size).
    pub cars_left: u64,
    pub cars_rescued: u64,
    pub peds_left: u64,
    pub peds_rescued: u64,
    pub gone_cars: u64,
    pub gone_peds: u64,
    pub owner_evictions: u64,
    pub last_scanned_cars: usize,
    pub last_scanned_peds: usize,
    pub last_shared_cars: usize,
    pub last_shared_peds: usize,
    pub last_cap_dropped_cars: usize,
    pub last_cap_dropped_peds: usize,
    pub last_sticky_kept_cars: usize,
    pub last_sticky_kept_peds: usize,
    pub last_set_bytes: usize,
    pub last_set_packets: usize,
    /// The last stats line, and the counters then.
    stats_at: Option<Instant>,
    stats_base: [u64; 10],
    /// Owner side (police): the looks sent lately.
    looks_sent: Vec<LookSent>,
    /// Police: report keys of our own dispatched units (entity, key), when they were last read
    /// and sent, and when the last one went (empty sets follow for a moment).
    dispatch_keys: Vec<(u64, u16)>,
    last_dispatch: Option<Instant>,
    dispatch_last_unit: Option<Instant>,
    /// Police: other players' dispatched units coming in.
    dispatch_in: Vec<DispatchIn>,
    /// Police: dispatch sets sent and taken in, and looks fitted on copies (status line).
    pub dispatch_out: u64,
    pub dispatch_sets_in: u64,
    pub looks_fitted: u64,
    /// Followers: crimes on copies seen by [`Self::observe`] (no one in this game reports them:
    /// `police::StandIn` does), taken by [`Self::take_crimes`].
    crimes: Vec<CrimeSeen>,
}

impl TrafficBook {
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    /// A traffic event for the log, at most [`LOG_PER_WINDOW`] per [`LOG_WINDOW`] (the rest are
    /// counted and said once).
    fn note(&mut self, msg: String) {
        let now = Instant::now();
        if self.log_window.is_none_or(|t| now.saturating_duration_since(t) >= LOG_WINDOW) {
            if self.log_dropped > 0 {
                self.log.push(format!("traffic: {} more traffic events in the last {} s not logged", self.log_dropped, LOG_WINDOW.as_secs()));
            }
            self.log_window = Some(now);
            self.log_count = 0;
            self.log_dropped = 0;
        }
        if self.log_count < LOG_PER_WINDOW {
            self.log_count += 1;
            self.log.push(msg);
        } else {
            self.log_dropped += 1;
        }
    }

    /// Every [`STATS_EVERY`] while sharing: a line for the log on how it went.
    pub fn stats_due(&mut self, now: Instant) -> Option<String> {
        if self.role.role == RoleKind::Solo {
            self.stats_at = None;
            return None;
        }
        let counts = [
            self.lists_in,
            self.updates_in,
            self.reports_out,
            self.hits_out,
            self.hits_in,
            self.cars_left,
            self.cars_rescued,
            self.gone_cars,
            self.gone_peds,
            self.owner_evictions,
        ];
        let Some(at) = self.stats_at else {
            (self.stats_at, self.stats_base) = (Some(now), counts);
            return None;
        };
        let secs = now.saturating_duration_since(at).as_secs_f64();
        if secs < STATS_EVERY.as_secs_f64() {
            return None;
        }
        let du: Vec<u64> = counts.iter().zip(self.stats_base).map(|(c, b)| c.saturating_sub(b)).collect();
        let d: Vec<f64> = du.iter().map(|&v| v as f64).collect();
        (self.stats_at, self.stats_base) = (Some(now), counts);
        let rate = |n: f64| n / secs;
        let police = if self.dispatch_out + self.dispatch_sets_in + self.looks_fitted > 0 {
            format!(
                "; police: {} sets of your units sent, {} of other players' received ({} units shown), {} looks fitted on copies",
                self.dispatch_out,
                self.dispatch_sets_in,
                self.cars.iter().filter(|c| c.src != 0).count() + self.peds.iter().filter(|p| p.src != 0).count(),
                self.looks_fitted
            )
        } else {
            String::new()
        };
        let line = if self.is_follower() {
            let shown = |e: &[u64]| e.iter().filter(|&&e| e != 0).count();
            format!(
                "traffic: showing player #{}'s: {} cars listed ({} spawned), {} people ({} spawned); {:.1} lists/s of which {:.1} updates/s; {} hits sent in {:.0} s; left {} cars ({} rescued), culled {} cars / {} peds",
                self.role.owner,
                self.cars.len(),
                shown(&self.cars.iter().map(|c| c.entity).collect::<Vec<_>>()),
                self.peds.len(),
                shown(&self.peds.iter().map(|p| p.entity).collect::<Vec<_>>()),
                rate(d[0]),
                rate(d[1]),
                d[3],
                secs,
                du[5],
                du[6],
                du[7],
                du[8]
            )
        } else {
            format!(
                "traffic: owner: {:.1} sends/s ({} keys), {} hits from followers applied in {:.0} s; scanned {} cars ({} shared, {} evicted)",
                rate(d[2]),
                self.keys.len() + self.adopted.len(),
                d[4],
                secs,
                self.last_scanned_cars,
                self.last_shared_cars,
                du[9]
            )
        };
        Some(line + &police)
    }

    /// Registers the known default look of `model` (from a bare copy) so
    /// [`LookPolicy::PoliceOrNonDefault`] only sends looks that differ from it.
    pub fn register_model_default_look(&mut self, model: u64, look: &TrafficLook) {
        if model == 0 {
            return;
        }
        let d = DefaultLook::Full(look.version());
        match self.model_defaults.iter_mut().find(|(m, _)| *m == model) {
            Some(entry) => entry.1 = d,
            None => self.model_defaults.push((model, d)),
        }
    }

    /// Registers the default preset hash of `model` (from `veh_default_preset_for_model`) so
    /// [`LookPolicy::PoliceOrNonDefault`] sends looks whose preset differs from it.
    pub fn register_model_default_preset(&mut self, model: u64, preset: u32) {
        if model == 0 || preset == 0 {
            return;
        }
        let d = DefaultLook::Preset(preset);
        match self.model_defaults.iter_mut().find(|(m, _)| *m == model) {
            Some(entry) => entry.1 = d,
            None => self.model_defaults.push((model, d)),
        }
    }

    /// Entities currently selected in the owner's sticky car / pedestrian sets (for sticky scanning).
    pub fn active_car_entities(&self) -> Vec<u64> {
        self.active_cars.iter().map(|(e, _)| *e).collect()
    }

    pub fn active_ped_entities(&self) -> Vec<u64> {
        self.active_peds.iter().map(|(e, _)| *e).collect()
    }

    pub fn is_follower(&self) -> bool {
        self.role.role == RoleKind::Follower
    }

    /// Records the encoded wire size (bytes and packet count) of the owner's last whole set.
    pub fn note_owner_set_wire(&mut self, bytes: usize, packets: usize) {
        self.last_set_bytes = bytes;
        self.last_set_packets = packets;
    }

    /// Follower-side breakdown of listed, spawned, and waiting copies (traffic `src == 0` plus
    /// dispatch copies) for the Traffic Debug Overlay.
    pub fn follower_debug_counts(&self, me: [f32; 3]) -> FollowerDebugCounts {
        let now = self.newest_ms;
        let ring_cars = self.settings.show_cars_m.powi(2);
        let mut out = FollowerDebugCounts {
            leaving_cars: self.leaving.iter().filter(|(c, _)| c.src == 0 && c.entity != 0).count(),
            ..FollowerDebugCounts::default()
        };
        for c in &self.cars {
            if c.src != 0 {
                out.dispatch_cars_listed += 1;
                if c.entity != 0 {
                    out.dispatch_cars_spawned += 1;
                }
                continue;
            }
            out.listed_cars += 1;
            if c.entity != 0 {
                out.spawned_cars += 1;
                continue;
            }
            if now < c.respawn_at_ms {
                out.respawn_cooldown_cars += 1;
                continue;
            }
            let Some(s) = c.track.latest() else {
                continue;
            };
            let d = dist2(s.pos, me);
            if d > ring_cars {
                out.outside_ring_cars += 1;
                continue;
            }
            let wait_ms = if c.flags & (tflag::LAW | tflag::DISPATCHED) != 0 || c.siren != 0 {
                LOOK_WAIT_MS
            } else {
                NON_LAW_LOOK_WAIT_MS
            };
            if c.flags & tflag::HAS_LOOK != 0 && c.look.is_none() && now - c.first_ms < wait_ms {
                out.waiting_look_cars += 1;
            }
        }
        for p in self.peds.iter().filter(|p| p.src == 0) {
            out.listed_peds += 1;
            if p.entity != 0 {
                out.spawned_peds += 1;
            }
        }
        out
    }

    /// Listed-but-not-spawned traffic cars (`src == 0`, `entity == 0`) with their latest world
    /// position and why they have not spawned yet (for optional 3D missing-car markers).
    pub fn unspawned_cars(&self, me: [f32; 3]) -> Vec<UnspawnedCarInfo> {
        let now = self.newest_ms;
        let ring_cars = self.settings.show_cars_m.powi(2);
        let mut out = Vec::new();
        for c in self.cars.iter().filter(|c| c.src == 0 && c.entity == 0) {
            let Some(s) = c.track.latest() else { continue };
            let reason = if now < c.respawn_at_ms {
                MissingCarReason::RespawnWait
            } else if dist2(s.pos, me) > ring_cars {
                MissingCarReason::OutsideRing
            } else {
                let wait_ms = if c.flags & (tflag::LAW | tflag::DISPATCHED) != 0 || c.siren != 0 {
                    LOOK_WAIT_MS
                } else {
                    NON_LAW_LOOK_WAIT_MS
                };
                if c.flags & tflag::HAS_LOOK != 0 && c.look.is_none() && now - c.first_ms < wait_ms {
                    MissingCarReason::WaitingLook
                } else {
                    MissingCarReason::Queued
                }
            };
            out.push(UnspawnedCarInfo { id: c.id, model: c.model, pos: s.pos, reason });
        }
        out
    }

    /// Hits are on: the setting, and a server that passes them.
    pub fn hits_on(&self) -> bool {
        self.settings.hits && self.role.round2
    }

    /// A role from the server.
    pub fn on_role(&mut self, r: TrafficRole) -> RoleChange {
        let mut ch = RoleChange::default();
        let was = self.role.role;
        let (now, owner) = (r.role, r.owner);
        if was == RoleKind::Follower && now != RoleKind::Follower {
            // The copies become this game's own traffic (other players' police units stay theirs).
            let (traffic, police): (Vec<CarCopy>, Vec<CarCopy>) = self.cars.drain(..).partition(|c| c.src == 0);
            self.cars = police;
            for c in traffic {
                if c.entity != 0 {
                    ch.adopt.push(Adopted { entity: c.entity, driver: c.driver, id: c.id, car: true });
                } else if c.driver != 0 {
                    ch.destroy.push(c.driver);
                }
            }
            let (traffic, police): (Vec<PedCopy>, Vec<PedCopy>) = self.peds.drain(..).partition(|p| p.src == 0);
            self.peds = police;
            for p in traffic {
                if p.entity != 0 {
                    ch.adopt.push(Adopted { entity: p.entity, driver: 0, id: p.id, car: false });
                }
            }
            self.adopted.extend(ch.adopt.iter().copied());
            let adopted_at = Instant::now();
            for a in &ch.adopt {
                if a.car {
                    if !self.active_cars.iter().any(|(e, _)| *e == a.entity) {
                        self.active_cars.push((a.entity, adopted_at));
                    }
                } else if !self.active_peds.iter().any(|(e, _)| *e == a.entity) {
                    self.active_peds.push((a.entity, adopted_at));
                }
            }
            for (c, _) in self.leaving.extract_if(.., |(c, _)| c.src == 0) {
                ch.destroy.extend([c.driver, c.entity].into_iter().filter(|&e| e != 0));
            }
            for (p, _) in self.leaving_peds.extract_if(.., |(p, _)| p.src == 0) {
                if p.entity != 0 {
                    ch.destroy.push(p.entity);
                }
            }
            self.outbox.retain(|o| self.cars.iter().any(|c| c.id == o.hit.id) || self.peds.iter().any(|p| p.id == o.hit.id));
            self.follower_since = None;
            self.shown_owner = 0;
            self.car_seq = None;
            self.ped_seq = None;
            self.sets = SetAssembler::default();
            self.echoes.clear();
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
            self.active_cars.clear();
            self.active_peds.clear();
            self.own_cars.clear();
            self.sent.clear();
            self.follower_since = Some(Instant::now());
        }
        if (was, self.role.owner, self.role.round2) != (now, owner, r.round2) {
            let what = match now {
                RoleKind::Solo => "you keep your own traffic (nobody sharing near you)".to_owned(),
                RoleKind::Owner => format!("you own the traffic here: your cars and people are shown to {} more player(s)", r.members.len()),
                RoleKind::Follower => format!("you show player #{owner}'s traffic here (yours is hidden)"),
            };
            let adopted = if ch.adopt.is_empty() { String::new() } else { format!("; kept {} copies as your own traffic", ch.adopt.len()) };
            let older = if now != RoleKind::Solo && !r.round2 { " (an older server: at most 16 cars and 12 people, no hits)" } else { "" };
            self.log.push(format!("traffic: {what}{adopted}{older}"));
        }
        if now != RoleKind::Owner {
            self.last_report = None;
            self.last_set = None;
        }
        self.role = r;
        ch
    }

    /// An owner's list, set part or update. Returns entities to remove (copies that left it
    /// longer ago than the grace). Lists of anyone but our current owner are ignored, so the old
    /// copies stay until the new owner's first list.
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
            self.sets = SetAssembler::default();
        }
        self.lists_in += 1;
        self.drop_left(&mut destroy);
        match m.kind {
            ListKind::Whole => {
                if self.car_seq.is_none_or(|last| !seq_newer(last, m.seq)) {
                    self.car_seq = Some(m.seq);
                    self.keep_cars(&m.cars, 0, &mut destroy);
                    self.upsert_cars(&m.cars, 0, server_ms, clock_now);
                }
                if let Some(peds) = &m.peds
                    && self.ped_seq.is_none_or(|last| !seq_newer(last, m.seq))
                {
                    self.ped_seq = Some(m.seq);
                    self.keep_peds(peds, 0, &mut destroy);
                    self.upsert_peds(peds, 0, server_ms, clock_now);
                }
            }
            ListKind::Partial => {
                self.updates_in += 1;
                self.upsert_cars(&m.cars, 0, server_ms, clock_now);
                if let Some(peds) = &m.peds {
                    self.upsert_peds(peds, 0, server_ms, clock_now);
                }
            }
            ListKind::Part { part, parts } => {
                // What a part carries moves at once; only the whole set says what is gone.
                self.upsert_cars(&m.cars, 0, server_ms, clock_now);
                if let Some(peds) = &m.peds {
                    self.upsert_peds(peds, 0, server_ms, clock_now);
                }
                if let Some((cars, peds)) = self.sets.add(m.seq, part, parts, m.cars.clone(), m.peds.clone())
                    && self.car_seq.is_none_or(|last| !seq_newer(last, m.seq))
                {
                    self.car_seq = Some(m.seq);
                    self.keep_cars(&cars, 0, &mut destroy);
                    if let Some(peds) = &peds {
                        self.ped_seq = Some(m.seq);
                        self.keep_peds(peds, 0, &mut destroy);
                    }
                }
            }
        }
        destroy
    }

    /// Copies whose grace after leaving their list is over: removed.
    fn drop_left(&mut self, destroy: &mut Vec<u64>) {
        let now_ms = self.newest_ms;
        for (c, _) in self.leaving.extract_if(.., |(_, until)| *until <= now_ms) {
            destroy.extend([c.driver, c.entity].into_iter().filter(|&e| e != 0));
        }
        for (p, _) in self.leaving_peds.extract_if(.., |(_, until)| *until <= now_ms) {
            if p.entity != 0 {
                destroy.push(p.entity);
            }
        }
    }

    /// Police: a dispatch set part of another player's (`m.owner`): their units, shown in any
    /// role. Returns entities to remove (units that left their set longer ago than the grace).
    pub fn on_dispatch(&mut self, m: &TrafficMsg, server_ms: f64, clock_now: Option<f64>, now: Instant) -> Vec<u64> {
        let mut destroy = Vec::new();
        let ListKind::Part { part, parts } = m.kind else { return destroy };
        let src = m.owner;
        if src == 0 {
            return destroy;
        }
        self.newest_ms = self.newest_ms.max(server_ms);
        self.drop_left(&mut destroy);
        let i = match self.dispatch_in.iter().position(|d| d.src == src) {
            Some(i) => i,
            None => {
                self.note(format!(
                    "traffic: police: player #{src}'s wanted level has police units near you: shown here ({} cars, {} officers in the first part)",
                    m.cars.len(),
                    m.peds.as_ref().map_or(0, Vec::len)
                ));
                self.dispatch_in.push(DispatchIn { src, seq: None, asm: SetAssembler::default(), heard: now });
                self.dispatch_in.len() - 1
            }
        };
        let d = &mut self.dispatch_in[i];
        if d.seq.is_some_and(|last| seq_newer(last, m.seq)) {
            return destroy;
        }
        d.heard = now;
        let whole = d.asm.add(m.seq, part, parts, m.cars.clone(), m.peds.clone());
        self.upsert_cars(&m.cars, src, server_ms, clock_now);
        if let Some(peds) = &m.peds {
            self.upsert_peds(peds, src, server_ms, clock_now);
        }
        if let Some((cars, peds)) = whole {
            self.dispatch_in[i].seq = Some(m.seq);
            self.dispatch_sets_in += 1;
            self.keep_cars(&cars, src, &mut destroy);
            self.keep_peds(&peds.unwrap_or_default(), src, &mut destroy);
        }
        destroy
    }

    /// Police: the units of players whose sets stopped coming ([`DISPATCH_TIMEOUT`]) are removed.
    pub fn expire_dispatch(&mut self, now: Instant) -> Vec<u64> {
        let mut destroy = Vec::new();
        let gone: Vec<u16> = self.dispatch_in.iter().filter(|d| now.saturating_duration_since(d.heard) >= DISPATCH_TIMEOUT).map(|d| d.src).collect();
        for src in gone {
            self.dispatch_in.retain(|d| d.src != src);
            for c in self.cars.extract_if(.., |c| c.src == src) {
                destroy.extend([c.driver, c.entity].into_iter().filter(|&e| e != 0));
            }
            for (c, _) in self.leaving.extract_if(.., |(c, _)| c.src == src) {
                destroy.extend([c.driver, c.entity].into_iter().filter(|&e| e != 0));
            }
            for p in self.peds.extract_if(.., |p| p.src == src) {
                destroy.push(p.entity);
            }
            for (p, _) in self.leaving_peds.extract_if(.., |(p, _)| p.src == src) {
                destroy.push(p.entity);
            }
            destroy.retain(|&e| e != 0);
            self.note(format!("traffic: police: player #{src}'s police units are no longer sent here: removed"));
        }
        destroy
    }

    /// Police: copies of other players' dispatched units here.
    pub fn has_dispatch_copies(&self) -> bool {
        self.cars.iter().any(|c| c.src != 0) || self.peds.iter().any(|p| p.src != 0)
    }

    /// The car copies of `src` (0 = traffic) not in `list` leave: kept for the grace (at least a
    /// second), drivers of unspawned ones go now.
    fn keep_cars(&mut self, list: &[TrafficCar], src: u16, destroy: &mut Vec<u64>) {
        let until = self.newest_ms + f64::from(self.settings.grace_ms).max(LEAVING_MIN_MS);
        let keep = |c: &CarCopy| c.src != src || list.iter().any(|n| n.id == c.id && n.model == c.model);
        for c in self.cars.iter().filter(|c| !keep(c)) {
            if c.entity != 0 {
                if src == 0 {
                    self.cars_left += 1;
                }
                self.leaving.push((c.clone(), until));
            } else if c.driver != 0 {
                destroy.push(c.driver);
            }
        }
        self.cars.retain(keep);
    }

    fn keep_peds(&mut self, list: &[TrafficPed], src: u16, destroy: &mut Vec<u64>) {
        let grace = f64::from(self.settings.grace_ms);
        let until = self.newest_ms + grace;
        let keep = |p: &PedCopy| p.src != src || list.iter().any(|n| n.id == p.id && n.model == p.model);
        for p in self.peds.iter().filter(|p| !keep(p) && p.entity != 0) {
            if grace > 0.0 {
                if src == 0 {
                    self.peds_left += 1;
                }
                self.leaving_peds.push((p.clone(), until));
            } else {
                destroy.push(p.entity);
            }
        }
        self.peds.retain(keep);
    }

    /// Takes in car records of `src` (0 = traffic). A record without a look keeps the look the
    /// copy had (looks come now and then); a car no longer flagged with one loses it.
    fn upsert_cars(&mut self, list: &[TrafficCar], src: u16, server_ms: f64, clock_now: Option<f64>) {
        let refresh = |c: &mut CarCopy, n: &TrafficCar| {
            c.flags = n.flags;
            c.driver_model = n.driver_model;
            c.status = n.status;
            c.src = src;
            c.siren = n.siren;
            c.look = if n.flags & tflag::HAS_LOOK != 0 { n.look.or(c.look) } else { None };
        };
        for n in list {
            let st = car_state(n);
            if let Some(c) = self.cars.iter_mut().find(|c| c.id == n.id) {
                refresh(c, n);
                push_car(&mut c.track, server_ms, st, clock_now);
                continue;
            }
            if let Some(i) = self.leaving.iter().position(|(c, _)| c.id == n.id && c.model == n.model) {
                let (mut c, _) = self.leaving.remove(i);
                if src == 0 {
                    self.cars_rescued += 1;
                }
                refresh(&mut c, n);
                push_car(&mut c.track, server_ms, st, clock_now);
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
                status: n.status,
                track,
                entity: 0,
                driver: 0,
                respawn_at_ms: f64::MIN,
                life: CarLife::default(),
                src,
                siren: n.siren,
                look: n.look.filter(|_| n.flags & tflag::HAS_LOOK != 0),
                first_ms: server_ms,
            });
        }
    }

    fn upsert_peds(&mut self, list: &[TrafficPed], src: u16, server_ms: f64, clock_now: Option<f64>) {
        for n in list {
            let st = ped_state(n);
            if let Some(p) = self.peds.iter_mut().find(|p| p.id == n.id) {
                p.flags = n.flags;
                p.status = n.status;
                p.src = src;
                push_ped(&mut p.track, server_ms, st, clock_now);
                continue;
            }
            if let Some(i) = self.leaving_peds.iter().position(|(p, _)| p.id == n.id && p.model == n.model) {
                let (mut p, _) = self.leaving_peds.remove(i);
                if src == 0 {
                    self.peds_rescued += 1;
                }
                p.flags = n.flags;
                p.status = n.status;
                p.src = src;
                push_ped(&mut p.track, server_ms, st, clock_now);
                self.peds.push(p);
                continue;
            }
            let mut track = Track::default();
            track.push(server_ms, st, clock_now);
            self.peds.push(PedCopy {
                id: n.id,
                model: n.model,
                flags: n.flags,
                status: n.status,
                track,
                entity: 0,
                respawn_at_ms: f64::MIN,
                life: PedLife::default(),
                src,
            });
        }
    }

    /// Where every spawned copy is this frame, and what the owner's game did to it that the copy
    /// has not been through yet (each put on once).
    pub fn draws(&mut self, clock_now: f64, now: Instant) -> (Vec<CarDraw>, Vec<PedDraw>) {
        self.clock_ms = Some(clock_now);
        let owner = self.role.owner;
        let mut said: Vec<String> = Vec::new();
        let mut blasts: Vec<[f32; 3]> = Vec::new();
        let mut cars = Vec::new();
        for c in self.cars.iter_mut().filter(|c| c.entity != 0) {
            let Some(sampled) = c.track.sample(clock_now) else { continue };
            let owner = if c.src != 0 { c.src } else { owner };
            let l = &mut c.life;
            let mut d = CarDraw {
                id: c.id,
                entity: c.entity,
                driver: c.driver,
                flags: c.flags,
                sampled,
                parts: None,
                explode: false,
                look: None,
                siren: None,
                src: c.src,
            };
            // Police: the look first (tried again while it does not fit), then the siren state.
            if let Some(look) = c.look {
                let v = look.version();
                if l.look_ver != v {
                    (l.look_ver, l.look_tries, l.look_done, l.siren_set) = (v, 0, false, None);
                }
                if !l.look_done && l.look_tries < LOOK_TRIES && since(l.look_at, now).is_none_or(|d| d >= LOOK_RETRY) {
                    d.look = Some(look);
                    l.look_tries += 1;
                    l.look_at = Some(now);
                    l.siren_set = None;
                }
            }
            if l.siren_want != c.siren {
                (l.siren_want, l.siren_tries) = (c.siren, 0);
            }
            let look_first = c.look.is_some() && l.look_tries == 0;
            let differs = l.siren_set != Some(c.siren) && (c.siren != 0 || l.siren_set.is_some_and(|s| s != 0) || l.siren_tries > 0);
            if !look_first && differs && l.siren_tries < SIREN_TRIES && since(l.siren_at, now).is_none_or(|d| d >= SIREN_RETRY) {
                d.siren = Some(c.siren);
                l.siren_set = Some(c.siren);
                l.siren_at = Some(now);
                l.siren_tries += 1;
            }
            if c.status.has(cstat::WRECKED) || c.status.has(cstat::EXPLODED) {
                l.wrecked_here = None;
            }
            if c.status.has(cstat::EXPLODED) && !l.exploded {
                l.exploded = true;
                d.explode = true;
                blasts.push(d.sampled.state.pos);
                said.push(format!("traffic: car #{} blew up in player #{owner}'s game: blown up here too", c.id));
            }
            let target = if c.status.has(cstat::HAVE) { c.status.parts() } else { [1.0; 3] };
            let changed = target.iter().zip(l.applied).any(|(t, a)| (t - a).abs() >= PART_STEP);
            if changed {
                let seen = l.seen.unwrap_or(l.applied);
                let raises = target.iter().zip(seen).any(|(t, s)| *t > s + PART_STEP);
                let held = raises && since(l.last_hit, now).is_some_and(|d| d < HIT_HOLD);
                if !held {
                    d.parts = Some(target);
                    l.applied = target;
                    l.seen = Some(target);
                    l.applied_at = Some(now);
                }
            }
            cars.push(d);
        }
        // Keep copies in leaving grace smoothly extrapolated/held in place until they either return
        // or expire, without triggering new look/siren/damage actions.
        for (c, _) in self.leaving.iter_mut().filter(|(c, _)| c.entity != 0) {
            let Some(sampled) = c.track.sample(clock_now) else { continue };
            cars.push(CarDraw {
                id: c.id,
                entity: c.entity,
                driver: c.driver,
                flags: c.flags,
                sampled,
                parts: None,
                explode: false,
                look: None,
                siren: None,
                src: c.src,
            });
        }
        let mut peds = Vec::new();
        for p in self.peds.iter_mut().filter(|p| p.entity != 0) {
            let Some(sampled) = p.track.sample(clock_now) else { continue };
            let owner = if p.src != 0 { p.src } else { owner };
            let dead = p.owner_dead();
            let l = &mut p.life;
            let mut d = PedDraw {
                id: p.id,
                entity: p.entity,
                sampled,
                hold: false,
                dead: false,
                owner_ragdoll: false,
                local_ragdoll: false,
                flags: p.flags,
                kill: false,
                ragdoll: false,
                health: None,
            };
            if dead {
                if !l.killed && l.dead_here.is_none() {
                    d.kill = true;
                    said.push(format!("traffic: person #{} died in player #{owner}'s game: their copy dies here too", p.id));
                }
                l.killed = true;
                l.dead_here = None;
                d.dead = true;
                d.hold = true;
                peds.push(d);
                continue;
            }
            if l.dead_here.is_some() {
                // Killed here: lying there until the owner's game says so too, or the wait ends.
                d.dead = true;
                d.hold = true;
                peds.push(d);
                continue;
            }
            let owner_rag = p.status.has(pstat::RAGDOLL);
            let again = since(l.ragdoll_at, now).is_none_or(|d| d >= RAGDOLL_AGAIN);
            if owner_rag && again && (!l.owner_ragdoll || !l.seen_ragdoll) {
                d.ragdoll = true;
                l.ragdoll_at = Some(now);
            }
            l.owner_ragdoll = owner_rag;
            d.owner_ragdoll = owner_rag;
            d.local_ragdoll = l.seen_ragdoll;
            d.hold = owner_rag || l.seen_ragdoll;
            let target = if p.status.has(pstat::HAVE) { health_from_u8(p.status.health) } else { 1.0 };
            if (target - l.applied_health).abs() >= HEALTH_STEP {
                let seen = l.seen_health.unwrap_or(l.applied_health);
                let held = target > seen + HEALTH_STEP && since(l.last_hit, now).is_some_and(|d| d < HIT_HOLD);
                if !held && target > 0.0 {
                    d.health = Some(target);
                    l.applied_health = target;
                    l.seen_health = Some(target);
                    l.applied_at = Some(now);
                }
            }
            peds.push(d);
        }
        for (p, _) in self.leaving_peds.iter_mut().filter(|(p, _)| p.entity != 0) {
            let Some(sampled) = p.track.sample(clock_now) else { continue };
            let dead = p.owner_dead() || p.life.dead_here.is_some();
            let owner_ragdoll = !dead && p.status.has(pstat::RAGDOLL);
            let local_ragdoll = !dead && p.life.seen_ragdoll;
            let hold = dead || owner_ragdoll || local_ragdoll;
            peds.push(PedDraw {
                id: p.id,
                entity: p.entity,
                sampled,
                hold,
                dead,
                owner_ragdoll,
                local_ragdoll,
                flags: p.flags,
                kill: false,
                ragdoll: false,
                health: None,
            });
        }
        for s in said {
            self.note(s);
        }
        self.echoes.retain(|(_, t)| now.saturating_duration_since(*t) < ECHO_FOR);
        self.echoes.extend(blasts.into_iter().map(|p| (p, now)));
        (cars, peds)
    }

    /// Copies to spawn, nearest to `me` first, within the shown ring: cars, pedestrians (a few
    /// per tick, the living first), drivers for spawned cars that have one at the owner's; and the
    /// models to load for copies further out.
    pub fn spawn_wants(&self, me: [f32; 3]) -> Wants {
        let now = self.newest_ms;
        let (ring_cars, ring_peds) = (self.settings.show_cars_m.powi(2), self.settings.show_peds_m.powi(2));
        let mut w = Wants::default();
        let mut preload: Vec<(f32, u64)> = Vec::new();
        let mut cars: Vec<(f32, Spawn)> = Vec::new();
        for c in self.cars.iter().filter(|c| c.entity == 0 && now >= c.respawn_at_ms) {
            let Some(s) = c.track.latest() else { continue };
            let d = dist2(s.pos, me);
            // A car whose look is on its way waits a moment for it (police cars up to
            // LOOK_WAIT_MS so they never spawn as the model's default; non-police cars much less).
            let wait_ms = if c.flags & (tflag::LAW | tflag::DISPATCHED) != 0 || c.siren != 0 { LOOK_WAIT_MS } else { NON_LAW_LOOK_WAIT_MS };
            let look_coming = c.flags & tflag::HAS_LOOK != 0 && c.look.is_none() && now - c.first_ms < wait_ms;
            if d <= ring_cars && !look_coming {
                cars.push((d, Spawn { id: c.id, model: c.model, pos: s.pos, rot: s.rot, heading: 0.0 }));
            } else {
                preload.push((d, c.model));
            }
            if c.driver_model != 0 && c.flags & tflag::HAS_DRIVER != 0 && c.flags & tflag::PARKED == 0 {
                preload.push((d, c.driver_model));
            }
        }
        cars.sort_by(|a, b| a.0.total_cmp(&b.0));
        w.cars = cars.into_iter().map(|(_, s)| s).collect();
        let mut peds: Vec<(bool, f32, u16)> = Vec::new();
        for p in self.peds.iter().filter(|p| p.entity == 0 && now >= p.respawn_at_ms) {
            let Some(s) = p.track.latest() else { continue };
            let d = dist2(s.pos, me);
            if d <= ring_peds {
                peds.push((p.owner_dead(), d, p.id));
            } else if !p.owner_dead() {
                preload.push((d, p.model));
            }
        }
        peds.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        peds.truncate(PED_SPAWNS_PER_TICK);
        for (_, _, id) in peds {
            let Some(p) = self.peds.iter().find(|p| p.id == id) else { continue };
            // Where they are drawn now, not their newest state (which is ahead of it).
            let Some(st) = self.clock_ms.and_then(|t| p.track.peek(t)).or_else(|| p.track.latest().cloned()) else { continue };
            w.peds.push(Spawn { id, model: p.model, pos: st.pos, rot: [0.0, 0.0, 0.0, 1.0], heading: st.heading_deg });
        }
        w.drivers = self
            .cars
            .iter()
            .filter(|c| c.entity != 0 && c.driver == 0 && c.driver_model != 0 && c.flags & tflag::HAS_DRIVER != 0 && c.flags & tflag::PARKED == 0)
            .map(|c| (c.id, c.entity, c.driver_model))
            .collect();
        preload.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, m) in preload {
            if w.preload.len() >= PRELOAD_MAX {
                break;
            }
            if !w.preload.contains(&m) {
                w.preload.push(m);
            }
        }
        w
    }

    /// A car copy spawned: where to put it (where it is drawn now), or None when it is no longer
    /// wanted (remove it).
    pub fn bind_car(&mut self, id: u16, model: u64, entity: u64) -> Option<([f32; 3], [f32; 4])> {
        let clock = self.clock_ms;
        let c = self.cars.iter_mut().find(|c| c.id == id && c.model == model && c.entity == 0)?;
        c.entity = entity;
        c.life = CarLife::default();
        let s = clock.and_then(|t| c.track.peek(t)).or_else(|| c.track.latest().cloned())?;
        Some((s.pos, s.rot))
    }

    /// A pedestrian copy spawned: false when it is no longer wanted (remove it).
    pub fn bind_ped(&mut self, id: u16, entity: u64) -> bool {
        match self.peds.iter_mut().find(|p| p.id == id && p.entity == 0) {
            Some(p) => {
                p.entity = entity;
                p.life = PedLife::default();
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
                c.life.driver_killed = false;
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
                self.gone_cars += 1;
                c.entity = 0;
                c.driver = 0;
                c.respawn_at_ms = now + RESPAWN_AFTER_MS;
                c.life = CarLife::default();
            }
            if c.driver == entity {
                c.driver = 0;
            }
        }
        for p in self.peds.iter_mut().filter(|p| p.entity == entity) {
            self.gone_peds += 1;
            p.entity = 0;
            p.respawn_at_ms = now + RESPAWN_AFTER_MS;
            p.life = PedLife::default();
        }
        self.leaving.retain(|(c, _)| c.entity != entity);
        for (c, _) in &mut self.leaving {
            if c.driver == entity {
                c.driver = 0;
            }
        }
        self.leaving_peds.retain(|(p, _)| p.entity != entity);
        self.adopted.retain(|a| a.entity != entity);
        for a in &mut self.adopted {
            if a.driver == entity {
                a.driver = 0;
            }
        }
        self.keys.retain(|k| k.entity != entity);
        self.active_cars.retain(|(e, _)| *e != entity);
        self.active_peds.retain(|(e, _)| *e != entity);
    }

    /// Every copy entity (drivers before their cars, pedestrians): never this game's own traffic.
    pub fn copy_entities(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self
            .cars
            .iter()
            .chain(self.leaving.iter().map(|(c, _)| c))
            .flat_map(|c| [c.driver, c.entity])
            .chain(self.peds.iter().chain(self.leaving_peds.iter().map(|(p, _)| p)).map(|p| p.entity))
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
        self.keys.iter().find(|k| k.entity == entity && k.car).map(|k| TrafficLink::OwnKey(k.key))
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
                self.active_cars.retain(|(e, _)| *e != a.entity);
                out.push(((a.entity, a.driver), vid));
            } else if let Some(k) = self.keys.iter().position(|k| k.key == key && k.car) {
                let entity = self.keys.remove(k).entity;
                self.active_cars.retain(|(e, _)| *e != entity);
                out.push(((entity, 0), vid));
            }
        }
        out
    }

    /// For an owner: whether to read the traffic now, and whether it is a whole set (with the
    /// pedestrians) or, with a round 2 server, an update of the cars near the group.
    pub fn scan_due(&mut self, now: Instant) -> Option<bool> {
        if self.role.role != RoleKind::Owner {
            return None;
        }
        if !self.role.round2 {
            if self.last_report.is_some_and(|t| now.duration_since(t) < REPORT_EVERY) {
                return None;
            }
            self.last_report = Some(now);
            self.reports += 1;
            return Some(self.reports % 2 == 1);
        }
        let s = self.settings;
        if self.last_report.is_some_and(|t| now.duration_since(t) < Settings::every(s.update_hz)) {
            return None;
        }
        self.last_report = Some(now);
        let set = self.last_set.is_none_or(|t| now.duration_since(t) >= Settings::every(s.set_hz));
        if set {
            self.last_set = Some(now);
        }
        Some(set)
    }

    fn key_of(&mut self, entity: u64, model: u64, car: bool, now: Instant) -> (u16, u8) {
        if let Some(a) = self.adopted.iter().find(|a| a.entity == entity && a.car == car) {
            return (a.id, tflag::ADOPTED);
        }
        if let Some(i) = self.keys.iter().position(|k| k.entity == entity) {
            if self.keys[i].car == car && self.keys[i].model == model {
                self.keys[i].last_seen = now;
                return (self.keys[i].key, 0);
            }
            // Pool slot now holds a different entity/model: forget the old key.
            self.keys.remove(i);
        }
        if let Some(k) = self.dispatch_keys.iter().find(|k| k.0 == entity) {
            // A unit that is no longer dispatched keeps its key (and so its id on the server).
            let key = k.1;
            self.keys.push(KeyEntry { entity, model, key, car, last_seen: now });
            return (key, 0);
        }
        let key = self.fresh_key();
        self.keys.push(KeyEntry { entity, model, key, car, last_seen: now });
        (key, 0)
    }

    /// A report key no entity of ours has (traffic, taken over, or dispatched).
    fn fresh_key(&mut self) -> u16 {
        loop {
            self.next_key = self.next_key.wrapping_add(1);
            let k = self.next_key;
            if k != 0 && !self.keys.iter().any(|x| x.key == k) && !self.adopted.iter().any(|a| a.id == k) && !self.dispatch_keys.iter().any(|x| x.1 == k) {
                return k;
            }
        }
    }

    /// Police: the key of one of our dispatched units: the one it had as traffic (or as a copy we
    /// took over), so the server moves it with its id; else a fresh one.
    fn dispatch_key_of(&mut self, entity: u64) -> u16 {
        if let Some(k) = self.dispatch_keys.iter().find(|k| k.0 == entity) {
            return k.1;
        }
        let k = match self.keys.iter().position(|k| k.entity == entity) {
            Some(i) => self.keys.remove(i).key,
            None => match self.adopted.iter().position(|a| a.entity == entity) {
                Some(i) => self.adopted.remove(i).id,
                None => self.fresh_key(),
            },
        };
        self.active_cars.retain(|(e, _)| *e != entity);
        self.active_peds.retain(|(e, _)| *e != entity);
        self.dispatch_keys.push((entity, k));
        k
    }

    /// Whether `c`'s look should be sent on the wire under [`StickySettings::look_policy`].
    /// Police / emergency cars (`LAW`, `DISPATCHED`, or active siren) always keep their look.
    fn should_send_look(&self, c: &SeenCar, look: &TrafficLook, dispatched: bool) -> bool {
        if look.is_empty() {
            return false;
        }
        let emergency = dispatched || c.flags & (tflag::LAW | tflag::DISPATCHED) != 0 || c.siren != 0;
        if emergency {
            return true;
        }
        match self.sticky.look_policy {
            LookPolicy::PoliceOnly => false,
            LookPolicy::All => true,
            LookPolicy::PoliceOrNonDefault => match self.model_defaults.iter().find(|(m, _)| *m == c.model) {
                Some((_, DefaultLook::Full(ver))) => look.version() != *ver,
                Some((_, DefaultLook::Preset(preset))) => *preset != 0 && look.preset != *preset,
                None => false,
            },
        }
    }

    /// Owner side (police): whether `look` goes with this car's record now: its first sets after
    /// it is new or changed, then every [`LOOK_EVERY_MS`] (emergency) or staggered
    /// [`NON_LAW_LOOK_EVERY_MS`] (non-emergency).
    fn look_due(&mut self, entity: u64, look: &TrafficLook, emergency: bool, now: Instant) -> bool {
        let v = look.version();
        let first_sets = if emergency { LOOK_FIRST_SETS } else { NON_LAW_LOOK_FIRST_SETS };
        let every = if emergency {
            Duration::from_millis(LOOK_EVERY_MS)
        } else {
            Duration::from_millis(NON_LAW_LOOK_EVERY_MS + (entity % 20) * 100)
        };
        match self.looks_sent.iter_mut().find(|l| l.entity == entity) {
            Some(l) if l.version == v => {
                let due = l.sends < first_sets || now.saturating_duration_since(l.at) >= every;
                if due {
                    l.sends = l.sends.saturating_add(1);
                    l.at = now;
                }
                due
            }
            Some(l) => {
                *l = LookSent { entity, version: v, sends: 1, at: now };
                true
            }
            None => {
                self.looks_sent.push(LookSent { entity, version: v, sends: 1, at: now });
                true
            }
        }
    }

    /// The car record of one of our cars: siren always, its look when gated & due (`looks`: sets
    /// to a server that knows police, never in Partial updates) and [`tflag::HAS_LOOK`] only for
    /// cars whose look will be sent.
    fn police_fields(&mut self, c: &SeenCar, looks: bool, dispatched: bool, now: Instant) -> (u8, u8, Option<TrafficLook>) {
        if !self.role.police {
            return (0, 0, None);
        }
        let Some(l) = c.look else { return (0, c.siren, None) };
        if !self.should_send_look(c, &l, dispatched) {
            return (0, c.siren, None);
        }
        let emergency = dispatched || c.flags & (tflag::LAW | tflag::DISPATCHED) != 0 || c.siren != 0;
        let send = looks && self.look_due(c.entity, &l, emergency, now);
        (tflag::HAS_LOOK, c.siren, send.then_some(l))
    }

    /// Owner side: what to say about a car from its part health. A car that blows up while
    /// watched is said to have blown up for [`EXPLODED_FOR`]; unhurt cars say nothing (0 bytes).
    fn own_car_status(&mut self, c: &SeenCar, key: u16, now: Instant) -> TrafficCarStatus {
        let Some(p) = c.parts else { return TrafficCarStatus::default() };
        let (wrecked, blown) = wreck_of(p);
        let i = match self.own_cars.iter().position(|o| o.entity == c.entity) {
            Some(i) => i,
            None => {
                // First seen: a wreck that was one already never blows up now.
                self.own_cars.push(OwnCar { entity: c.entity, blown, blown_at: None });
                self.own_cars.len() - 1
            }
        };
        let o = &mut self.own_cars[i];
        let went_up = blown && !o.blown;
        if went_up {
            o.blown_at = Some(now);
        }
        o.blown = blown;
        let exploded = since(o.blown_at, now).is_some_and(|d| d < EXPLODED_FOR);
        if went_up {
            self.note(format!(
                "traffic: your traffic car #{key} blew up (engine {:.2}, body {:.2}, petrol tank {:.2}): your followers see it blow up",
                p[0], p[1], p[2]
            ));
        }
        if !wrecked && p.iter().all(|v| *v >= 0.995) {
            return TrafficCarStatus::default();
        }
        let mut bits = cstat::HAVE;
        if wrecked {
            bits |= cstat::WRECKED;
        }
        if exploded {
            bits |= cstat::EXPLODED;
        }
        TrafficCarStatus { bits, engine: health_to_u8(p[0]), body: health_to_u8(p[1]), petrol: health_to_u8(p[2]) }
    }

    fn report_car(&mut self, c: &SeenCar, looks: bool, now: Instant) -> TrafficCar {
        let (id, f) = self.key_of(c.entity, c.model, true, now);
        let status = self.own_car_status(c, id, now);
        let (lf, siren, look) = self.police_fields(c, looks, false, now);
        TrafficCar {
            id,
            model: c.model,
            pos: c.pos,
            rot: c.rot,
            vel: c.vel,
            steering: c.steering,
            flags: c.flags | f | lf,
            driver_model: c.driver_model,
            status,
            siren,
            look,
        }
    }

    fn remember_sent(&mut self, entity: u64, c: &TrafficCar) {
        let s = SentCar { entity, pos: c.pos, rot: c.rot, flags: c.flags, status: c.status, siren: c.siren };
        match self.sent.iter_mut().find(|x| x.entity == entity) {
            Some(x) => *x = s,
            None => self.sent.push(s),
        }
    }

    /// An owner's whole set (or, to an older server, its list) from what the game shows: keyed
    /// (taken-over copies by the id they were shown with), chosen with sticky membership and
    /// distance hysteresis ([`sticky_select`]) so parked and near cars stay put instead of
    /// flickering at the edge of the caps, then sorted nearest-first. `peds` is None when the
    /// pedestrians were not read this time.
    pub fn build_report(&mut self, cars: &[SeenCar], peds: Option<&[SeenPed]>, points: &[[f32; 3]], now: Instant) -> (Vec<TrafficCar>, Option<Vec<TrafficPed>>) {
        let (max_cars, max_peds) = if self.role.round2 { (self.settings.cars, self.settings.peds) } else { (MAX_CARS, MAX_PEDS) };
        let sticky = self.sticky.clamped();
        let mut seen: Vec<SeenCar> = cars.to_vec();
        let (evicted, sticky_kept_cars) = sticky_select_with_stats(
            &mut seen,
            |c| c.entity,
            |c| c.pos,
            |c| c.flags & tflag::PARKED != 0,
            points,
            max_cars,
            &mut self.active_cars,
            now,
            sticky.keep_m,
            sticky.car_hyst_m,
            sticky.car_hyst_pct,
            sticky.parked_bonus_m,
            Duration::from_millis(u64::from(sticky.car_dwell_ms)),
        );
        self.owner_evictions += evicted as u64;
        self.last_scanned_cars = cars.len();
        self.last_shared_cars = seen.len();
        self.last_cap_dropped_cars = cars.len().saturating_sub(seen.len());
        self.last_sticky_kept_cars = sticky_kept_cars;
        let looks = self.role.round2 && peds.is_some();
        let out_cars: Vec<TrafficCar> = seen.iter().map(|c| self.report_car(c, looks, now)).collect();
        for (c, t) in seen.iter().zip(&out_cars) {
            self.remember_sent(c.entity, t);
        }
        let out_peds = peds.map(|peds| {
            let mut seen_peds: Vec<SeenPed> = peds.to_vec();
            let (_, sticky_kept_peds) = sticky_select_with_stats(
                &mut seen_peds,
                |p| p.entity,
                |p| p.pos,
                |_| false,
                points,
                max_peds,
                &mut self.active_peds,
                now,
                0.0,
                sticky.ped_hyst_m,
                0.0,
                0.0,
                Duration::from_millis(u64::from(sticky.ped_dwell_ms)),
            );
            self.last_scanned_peds = peds.len();
            self.last_shared_peds = seen_peds.len();
            self.last_cap_dropped_peds = peds.len().saturating_sub(seen_peds.len());
            self.last_sticky_kept_peds = sticky_kept_peds;
            seen_peds
                .iter()
                .map(|p| {
                    let (id, f) = self.key_of(p.entity, p.model, false, now);
                    TrafficPed { id, model: p.model, pos: p.pos, heading: p.heading, vel: p.vel, flags: p.flags | f, status: p.status }
                })
                .collect()
        });
        // Refresh last_seen for every scanned entity (even those outside top-N) and keep keys for
        // `key_grace_ms` after leaving the scan so a brief scan drop reuses the same key & server id.
        let peds_read = peds.is_some();
        for k in &mut self.keys {
            if k.car {
                if cars.iter().any(|c| c.entity == k.entity && c.model == k.model) {
                    k.last_seen = now;
                }
            } else if let Some(peds) = peds
                && peds.iter().any(|p| p.entity == k.entity && p.model == k.model)
            {
                k.last_seen = now;
            }
        }
        let key_grace = Duration::from_millis(u64::from(sticky.key_grace_ms));
        self.keys.retain(|k| (!peds_read && !k.car) || now.saturating_duration_since(k.last_seen) <= key_grace);
        let keys = &self.keys;
        self.own_cars.retain(|o| cars.iter().any(|c| c.entity == o.entity) || keys.iter().any(|k| k.car && k.entity == o.entity));
        self.sent.retain(|s| cars.iter().any(|c| c.entity == s.entity) || keys.iter().any(|k| k.car && k.entity == s.entity));
        let adopted = &self.adopted;
        let dispatch = &self.dispatch_keys;
        self.looks_sent.retain(|l| keys.iter().any(|k| k.entity == l.entity) || adopted.iter().any(|a| a.entity == l.entity) || dispatch.iter().any(|k| k.0 == l.entity));
        self.reports_out += 1;
        (out_cars, out_peds)
    }

    /// An owner's update (round 2): the cars within [`Settings::near_m`] of the group that moved
    /// or changed since they were last sent, nearest first (never carrying [`TrafficLook`]).
    /// Once a sticky set exists, only updates cars in that active set so unshared cars are not
    /// pushed into mid-cycle `Partial` updates.
    pub fn build_update(&mut self, cars: &[SeenCar], points: &[[f32; 3]], now: Instant) -> Vec<TrafficCar> {
        let r2 = self.settings.near_m.powi(2);
        let has_active = !self.active_cars.is_empty();
        let mut near: Vec<SeenCar> = cars
            .iter()
            .filter(|c| (!has_active || self.active_cars.iter().any(|(e, _)| *e == c.entity)) && points.iter().any(|p| dist2(c.pos, *p) <= r2))
            .copied()
            .collect();
        nearest_first(&mut near, |c| c.pos, points, self.settings.cars);
        let mut out = Vec::new();
        for c in &near {
            let t = self.report_car(c, false, now);
            let changed = self.sent.iter().find(|s| s.entity == c.entity).is_none_or(|s| {
                dist2(s.pos, t.pos) > 0.0004
                    || s.rot.iter().zip(t.rot).any(|(a, b)| (a - b).abs() > 0.0005)
                    || s.flags != t.flags
                    || s.status != t.status
                    || s.siren != t.siren
            });
            if changed {
                self.remember_sent(c.entity, &t);
                out.push(t);
            }
        }
        if !out.is_empty() {
            self.reports_out += 1;
        }
        out
    }

    /// Police: whether to read our dispatched units now (a sharing player with a server that
    /// knows police, whatever its role): every [`DISPATCH_EVERY`].
    pub fn dispatch_scan_due(&mut self, sharing: bool, now: Instant) -> bool {
        if !sharing || !self.role.police {
            return false;
        }
        if self.last_dispatch.is_some_and(|t| now.saturating_duration_since(t) < DISPATCH_EVERY) {
            return false;
        }
        self.last_dispatch = Some(now);
        true
    }

    /// Police: the set of our own dispatched units to send (what the dispatch table says, as
    /// `hook.rs` read it: cars with a unit in them, units on foot), nearest to us first, within
    /// the caps; None when there is nothing to say (no units, and the empty sets that follow the
    /// last ones are done).
    pub fn build_dispatch(&mut self, cars: &[SeenCar], peds: &[SeenPed], me: [f32; 3], now: Instant) -> Option<(Vec<TrafficCar>, Vec<TrafficPed>)> {
        if cars.is_empty() && peds.is_empty() {
            self.dispatch_keys.clear();
            let tail = self.dispatch_last_unit.is_some_and(|t| now.saturating_duration_since(t) < DISPATCH_TAIL);
            if !tail {
                self.dispatch_last_unit = None;
                return None;
            }
            self.dispatch_out += 1;
            return Some((Vec::new(), Vec::new()));
        }
        if self.dispatch_last_unit.is_none() {
            self.note(format!("traffic: police: your wanted level brought {} police cars and {} officers on foot: shared with the players near you", cars.len(), peds.len()));
        }
        self.dispatch_last_unit = Some(now);
        let mut seen: Vec<SeenCar> = cars.to_vec();
        nearest_first(&mut seen, |c| c.pos, &[me], MAX_DISPATCH_CARS);
        let mut out_cars = Vec::with_capacity(seen.len());
        for c in &seen {
            let id = self.dispatch_key_of(c.entity);
            let status = self.own_car_status(c, id, now);
            let (lf, siren, look) = self.police_fields(c, true, true, now);
            out_cars.push(TrafficCar {
                id,
                model: c.model,
                pos: c.pos,
                rot: c.rot,
                vel: c.vel,
                steering: c.steering,
                flags: c.flags | lf | tflag::DISPATCHED,
                driver_model: c.driver_model,
                status,
                siren,
                look,
            });
        }
        let mut seen_peds: Vec<SeenPed> = peds.to_vec();
        nearest_first(&mut seen_peds, |p| p.pos, &[me], MAX_DISPATCH_PEDS);
        let mut out_peds = Vec::with_capacity(seen_peds.len());
        for p in &seen_peds {
            let id = self.dispatch_key_of(p.entity);
            out_peds.push(TrafficPed { id, model: p.model, pos: p.pos, heading: p.heading, vel: p.vel, flags: p.flags | tflag::DISPATCHED, status: p.status });
        }
        let all: Vec<u64> = seen.iter().map(|c| c.entity).chain(seen_peds.iter().map(|p| p.entity)).collect();
        self.dispatch_keys.retain(|k| all.contains(&k.0));
        self.dispatch_out += 1;
        Some((out_cars, out_peds))
    }

    /// Police: the entities of our own dispatched units (never swept, never our traffic).
    pub fn dispatch_entities(&self) -> Vec<u64> {
        self.dispatch_keys.iter().map(|k| k.0).collect()
    }

    /// Police: what fitting a look on copy `entity` did (`done`: it has the whole look now).
    pub fn look_result(&mut self, entity: u64, done: bool) {
        if let Some(c) = self.cars.iter_mut().find(|c| c.entity == entity) {
            if done && !c.life.look_done {
                self.looks_fitted += 1;
            }
            c.life.look_done = done;
        }
    }

    /// Police: whether the game took the siren state set on copy `entity` (it refuses a state
    /// the car has no part for; it is tried again a little later, a few times).
    pub fn siren_result(&mut self, entity: u64, took: bool) {
        if let Some(c) = self.cars.iter_mut().find(|c| c.entity == entity)
            && !took
        {
            c.life.siren_set = None;
        }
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

    /// A follower: what `hook.rs` read from the copies near the player. Damage, kills, knock-overs
    /// and blasts done here become hits for the owner ([`Self::take_hits`]); copies the owner's
    /// game never confirmed dead or wrecked within [`CONFIRM`] are removed to be spawned again
    /// as they are there (returned).
    pub fn observe(&mut self, readings: &[CopyReading], now: Instant) -> Vec<u64> {
        if !self.is_follower() && !self.has_dispatch_copies() {
            return Vec::new();
        }
        let shown = self.role.owner;
        self.echoes.retain(|(_, t)| now.saturating_duration_since(*t) < ECHO_FOR);
        let mut hits: Vec<(u16, bool, u8, u8, [u8; 3])> = Vec::new();
        let mut said: Vec<String> = Vec::new();
        let mut crimes: Vec<CrimeSeen> = Vec::new();
        for r in readings {
            let echo = self.echoes.iter().any(|(p, _)| dist2(*p, r.pos) <= ECHO_M * ECHO_M);
            if let Some(c) = self.cars.iter_mut().find(|c| c.entity == r.entity) {
                let (id, status) = (c.id, c.status);
                let owner = if c.src != 0 { c.src } else { shown };
                let law = c.flags & tflag::LAW != 0 || c.src != 0;
                let l = &mut c.life;
                let quiet = echo || since(l.applied_at, now).is_some_and(|d| d < SETTLE);
                let mut made = false;
                if let Some(p) = r.parts {
                    let prev = l.seen.unwrap_or(l.applied);
                    l.seen = Some(p);
                    if !quiet {
                        let (wrecked, blown) = wreck_of(p);
                        let (was_wrecked, was_blown) = wreck_of(prev);
                        if p.iter().zip(prev).any(|(n, o)| o - n >= PART_STEP) {
                            l.damage = Some(p);
                        }
                        if blown && !was_blown && !l.exploded && !status.has(cstat::EXPLODED) {
                            l.exploded = true;
                            l.wrecked_here = Some(now);
                            hits.push((id, true, hit::EXPLODED, 0, [0; 3]));
                            crimes.push(CrimeSeen { what: CopyCrime::CarBlownUp, law, id, pos: r.pos });
                            said.push(format!("traffic: you blew up car #{id}: told player #{owner}"));
                            made = true;
                        } else if wrecked && !was_wrecked && !status.has(cstat::WRECKED) {
                            l.wrecked_here = Some(now);
                            hits.push((id, true, hit::KILLED, 0, [0; 3]));
                            said.push(format!("traffic: you wrecked car #{id}: told player #{owner}"));
                            made = true;
                        }
                    }
                }
                if l.damage_due.is_none_or(|t| now >= t)
                    && let Some(p) = l.damage.take()
                {
                    hits.push((id, true, hit::DAMAGED, 0, p.map(health_to_u8)));
                    l.damage_due = Some(now + DAMAGE_EVERY);
                    made = true;
                }
                if r.driver_dead && c.driver != 0 && !l.driver_killed && !quiet {
                    l.driver_killed = true;
                    hits.push((id, true, hit::DRIVER_KILLED, 0, [0; 3]));
                    crimes.push(CrimeSeen { what: CopyCrime::DriverKilled, law, id, pos: r.pos });
                    said.push(format!("traffic: you killed the driver of car #{id}: told player #{owner}"));
                    made = true;
                }
                if made {
                    l.last_hit = Some(now);
                }
                continue;
            }
            let Some(p) = self.peds.iter_mut().find(|p| p.entity == r.entity) else { continue };
            let (id, dead_owner, owner_rag) = (p.id, p.owner_dead(), p.status.has(pstat::RAGDOLL));
            let owner = if p.src != 0 { p.src } else { shown };
            let law = p.flags & tflag::LAW != 0 || p.src != 0;
            let l = &mut p.life;
            let quiet = echo || since(l.applied_at, now).is_some_and(|d| d < SETTLE);
            if r.dead {
                if !dead_owner && !l.killed && l.dead_here.is_none() {
                    l.dead_here = Some(now);
                    if !quiet {
                        l.last_hit = Some(now);
                        hits.push((id, false, hit::KILLED, 0, [0; 3]));
                        crimes.push(CrimeSeen { what: CopyCrime::Killed, law, id, pos: r.pos });
                        said.push(format!("traffic: you killed person #{id}: told player #{owner}"));
                    }
                }
                l.seen_health = Some(0.0);
                continue;
            }
            let mut made = false;
            if let Some(h) = r.health {
                let prev = l.seen_health.unwrap_or(l.applied_health);
                l.seen_health = Some(h);
                if !quiet && prev - h >= HEALTH_STEP {
                    l.damage += prev - h;
                    crimes.push(CrimeSeen { what: CopyCrime::Hurt, law, id, pos: r.pos });
                }
            }
            if l.damage > 0.0 && l.damage_due.is_none_or(|t| now >= t) {
                hits.push((id, false, hit::DAMAGED, health_to_u8(l.damage.min(1.0)), [0; 3]));
                l.damage = 0.0;
                l.damage_due = Some(now + DAMAGE_EVERY);
                made = true;
            }
            let ours = since(l.ragdoll_at, now).is_some_and(|d| d < RAGDOLL_HIT_EVERY);
            if r.ragdoll && !l.seen_ragdoll && !quiet && !owner_rag && !ours && since(l.ragdoll_sent, now).is_none_or(|d| d >= RAGDOLL_HIT_EVERY) {
                l.ragdoll_sent = Some(now);
                hits.push((id, false, hit::RAGDOLL, 0, [0; 3]));
                made = true;
            }
            l.seen_ragdoll = r.ragdoll;
            if made {
                l.last_hit = Some(now);
            }
        }
        if self.hits_on() {
            for (id, car, kind, value, parts) in hits {
                self.queue_hit(id, car, kind, value, parts, now);
            }
        }
        for s in said {
            self.note(s);
        }
        // Only a follower's: its own people (the witnesses) are held at 0.
        if self.is_follower() {
            let room = 64usize.saturating_sub(self.crimes.len());
            self.crimes.extend(crimes.into_iter().take(room));
        }
        self.expire_unconfirmed(now)
    }

    /// Crimes on copies seen since the last call (followers).
    pub fn take_crimes(&mut self) -> Vec<CrimeSeen> {
        std::mem::take(&mut self.crimes)
    }

    /// Copies killed or wrecked here that the owner's game still has alive and well after
    /// [`CONFIRM`]: removed, to be spawned again as they are there.
    fn expire_unconfirmed(&mut self, now: Instant) -> Vec<u64> {
        let shown = self.role.owner;
        let at = self.newest_ms;
        let mut destroy = Vec::new();
        let mut said = Vec::new();
        for c in &mut self.cars {
            let owner = if c.src != 0 { c.src } else { shown };
            if since(c.life.wrecked_here, now).is_some_and(|d| d >= CONFIRM) && c.entity != 0 {
                destroy.extend([c.driver, c.entity].into_iter().filter(|&e| e != 0));
                said.push(format!("traffic: car #{} you wrecked is fine in player #{owner}'s game (the hit did not take there): shown as it is there", c.id));
                (c.entity, c.driver, c.respawn_at_ms, c.life) = (0, 0, at, CarLife::default());
            }
        }
        for p in &mut self.peds {
            let owner = if p.src != 0 { p.src } else { shown };
            if since(p.life.dead_here, now).is_some_and(|d| d >= CONFIRM) && p.entity != 0 && !p.owner_dead() {
                destroy.push(p.entity);
                said.push(format!("traffic: person #{} you killed is alive in player #{owner}'s game (the hit did not take there): shown alive again", p.id));
                (p.entity, p.respawn_at_ms, p.life) = (0, at, PedLife::default());
            }
        }
        for s in said {
            self.note(s);
        }
        destroy
    }

    fn queue_hit(&mut self, id: u16, car: bool, kind: u8, value: u8, parts: [u8; 3], now: Instant) {
        self.hit_times.retain(|t| now.saturating_duration_since(*t) < Duration::from_secs(1));
        let big = matches!(kind, hit::KILLED | hit::EXPLODED | hit::DRIVER_KILLED);
        if !big && self.hit_times.len() >= HITS_PER_SEC {
            return;
        }
        self.hit_times.push(now);
        self.hit_seq = self.hit_seq.wrapping_add(1);
        let hit = TrafficHit { id, car, kind, seq: self.hit_seq, value, parts, attacker: 0 };
        self.outbox.push(Outgoing { hit, left: if big { REPEATS } else { 1 }, next: now });
    }

    /// Hits to send now (kills, wrecks and blasts go [`REPEATS`] times with one seq).
    pub fn take_hits(&mut self, now: Instant) -> Vec<TrafficHit> {
        let mut out = Vec::new();
        for o in &mut self.outbox {
            if o.next <= now && out.len() < MAX_HITS {
                out.push(o.hit);
                o.left -= 1;
                o.next = now + REPEAT_EVERY;
            }
        }
        self.outbox.retain(|o| o.left > 0);
        self.hits_out += out.len() as u64;
        out
    }

    /// An owner: hits from followers on its traffic, for `hook.rs` to apply to the entities (each
    /// hit once, however many times it was sent).
    pub fn on_hits(&mut self, h: &TrafficHits) -> Vec<HitOrder> {
        let mut out = Vec::new();
        if !self.settings.hits {
            return out;
        }
        // Hits on our traffic come while we own it; hits on our police units in any role.
        let owner = self.role.role == RoleKind::Owner;
        for x in &h.hits {
            if self.hits_seen.contains(&(x.attacker, x.seq)) {
                continue;
            }
            self.hits_seen.push((x.attacker, x.seq));
            if self.hits_seen.len() > 256 {
                self.hits_seen.remove(0);
            }
            let police = self.dispatch_keys.iter().find(|k| k.1 == x.id).map(|k| k.0);
            let entity = police.or_else(|| {
                if !owner {
                    return None;
                }
                self.adopted.iter().find(|a| a.id == x.id && a.car == x.car).map(|a| a.entity).or_else(|| self.keys.iter().find(|k| k.key == x.id && k.car == x.car).map(|k| k.entity))
            });
            let Some(entity) = entity else { continue };
            self.hits_in += 1;
            let what = match (x.car, x.kind) {
                (false, hit::KILLED) if police.is_some() => Some(format!("killed police officer #{} sent for you", x.id)),
                (true, hit::KILLED | hit::EXPLODED) if police.is_some() => Some(format!("wrecked police car #{} sent for you", x.id)),
                (false, hit::KILLED) => Some(format!("killed your person #{}", x.id)),
                (true, hit::KILLED) => Some(format!("wrecked your car #{}", x.id)),
                (true, hit::EXPLODED) => Some(format!("blew up your car #{}", x.id)),
                (true, hit::DRIVER_KILLED) => Some(format!("killed the driver of your car #{}", x.id)),
                _ => None,
            };
            if let Some(w) = what {
                self.note(format!("traffic: player #{} {w}: done here too", x.attacker));
            }
            out.push(HitOrder { entity, car: x.car, kind: x.kind, value: x.value, parts: x.parts, attacker: x.attacker, key: x.id });
        }
        out
    }

    /// Ends sharing (the session ends): copies to remove; taken-over entities are left to
    /// [`ADOPTED_DROP_M`] (returned separately).
    pub fn clear(&mut self) -> (Vec<u64>, Vec<Adopted>) {
        let destroy = self.copy_entities().into_iter().filter(|e| !self.adopted.iter().any(|a| a.driver == *e)).collect();
        self.cars.clear();
        self.peds.clear();
        self.leaving.clear();
        self.leaving_peds.clear();
        self.keys.clear();
        self.active_cars.clear();
        self.active_peds.clear();
        self.own_cars.clear();
        self.sent.clear();
        self.outbox.clear();
        self.echoes.clear();
        self.sets = SetAssembler::default();
        self.dispatch_keys.clear();
        self.dispatch_in.clear();
        self.looks_sent.clear();
        self.dispatch_last_unit = None;
        self.role = TrafficRole::default();
        (destroy, std::mem::take(&mut self.adopted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(r: RoleKind, owner: u16) -> TrafficRole {
        TrafficRole { role: r, owner, members: vec![], taken: vec![], round2: false, police: false, server_stats: None }
    }

    fn role2(r: RoleKind, owner: u16) -> TrafficRole {
        TrafficRole { round2: true, police: true, ..role(r, owner) }
    }

    fn tc(id: u16, x: f32, flags: u8) -> TrafficCar {
        let driver_model = if flags & tflag::HAS_DRIVER != 0 { 0x300 + u64::from(id) } else { 0 };
        TrafficCar { id, model: 0x100 + u64::from(id), pos: [x, 0.0, 0.0], flags, driver_model, ..TrafficCar::default() }
    }

    fn tp(id: u16, x: f32) -> TrafficPed {
        TrafficPed { id, model: 0x200 + u64::from(id), pos: [x, 1.0, 0.0], ..TrafficPed::default() }
    }

    fn msg(owner: u16, seq: u16, cars: Vec<TrafficCar>, peds: Option<Vec<TrafficPed>>) -> TrafficMsg {
        TrafficMsg { server_time: 0, owner, seq, kind: ListKind::Whole, cars, peds }
    }

    fn part(seq: u16, part: u8, parts: u8, cars: Vec<TrafficCar>, peds: Option<Vec<TrafficPed>>) -> TrafficMsg {
        TrafficMsg { server_time: 0, owner: 2, seq, kind: ListKind::Part { part, parts }, cars, peds }
    }

    fn seen_car(entity: u64, x: f32, parts: Option<[f32; 3]>) -> SeenCar {
        SeenCar { entity, model: 0x555, pos: [x, 0.0, 0.0], rot: [0.0, 0.0, 0.0, 1.0], vel: [0.0; 3], steering: 0, flags: 0, driver_model: 0, parts, siren: 0, look: None }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The book of a follower that keeps no grace for people and the least for cars (1 s).
    fn follower(owner: u16) -> TrafficBook {
        let mut b = TrafficBook::default();
        b.settings.grace_ms = 0;
        b.on_role(role(RoleKind::Follower, owner));
        b
    }

    fn police_look() -> TrafficLook {
        TrafficLook::new(0x1111, 0x2222, &[(1, 0xAA), (2, 0xBB)])
    }

    /// A dispatch set (one part) of player 7's units.
    fn dmsg(seq: u16, cars: Vec<TrafficCar>, peds: Vec<TrafficPed>) -> TrafficMsg {
        TrafficMsg { server_time: 0, owner: 7, seq, kind: ListKind::Part { part: 0, parts: 1 }, cars, peds: Some(peds) }
    }

    fn cop(entity: u64, x: f32) -> SeenPed {
        SeenPed { entity, model: 0x214, pos: [x, 0.0, 0.0], heading: 0.0, vel: [0.0; 2], flags: tflag::LAW, status: TrafficPedStatus::default() }
    }

    #[test]
    fn police_copies_get_their_look_first_then_their_siren_tried_again_until_they_take() {
        let look = police_look();
        let mut b = TrafficBook::default();
        b.on_role(role2(RoleKind::Follower, 2));
        // First listed in an update: flagged with a look still to come; the copy waits for it.
        let mut car = TrafficCar { siren: 3, ..tc(10, 0.0, tflag::HAS_LOOK | tflag::LAW) };
        b.on_msg(&TrafficMsg { kind: ListKind::Partial, ..msg(2, 1, vec![car], None) }, 0.0, None);
        let w = b.spawn_wants([0.0; 3]);
        assert!(w.cars.is_empty(), "waits for its look");
        assert_eq!(w.preload, vec![0x10A], "its model loads meanwhile");
        car.look = Some(look);
        b.on_msg(&msg(2, 2, vec![car], None), 100.0, None);
        assert_eq!(b.spawn_wants([0.0; 3]).cars.iter().map(|s| s.id).collect::<Vec<_>>(), vec![10]);
        b.bind_car(10, 0x10A, 0xA000);
        let t0 = Instant::now();
        // The look, then (in the same frame, after it) the siren state.
        let (cars, _) = b.draws(100.0, t0);
        assert_eq!((cars[0].look, cars[0].siren, cars[0].src), (Some(look), Some(3), 0));
        let (cars, _) = b.draws(110.0, t0 + ms(10));
        assert!(cars[0].look.is_none() && cars[0].siren.is_none(), "once");
        // Neither took: the siren again after a second, the look after two (and the siren after it).
        b.look_result(0xA000, false);
        b.siren_result(0xA000, false);
        let (cars, _) = b.draws(120.0, t0 + ms(1100));
        assert_eq!((cars[0].look, cars[0].siren), (None, Some(3)));
        let (cars, _) = b.draws(130.0, t0 + ms(2100));
        assert_eq!((cars[0].look, cars[0].siren), (Some(look), Some(3)));
        b.look_result(0xA000, true);
        b.siren_result(0xA000, true);
        let (cars, _) = b.draws(140.0, t0 + ms(6000));
        assert!(cars[0].look.is_none() && cars[0].siren.is_none());
        assert_eq!(b.looks_fitted, 1);
        // Records without the look keep it; the siren off is set at once.
        car.look = None;
        car.siren = 0;
        b.on_msg(&msg(2, 3, vec![car], None), 200.0, None);
        assert_eq!(b.cars[0].look, Some(look));
        let (cars, _) = b.draws(200.0, t0 + ms(6100));
        assert_eq!((cars[0].look, cars[0].siren), (None, Some(0)));
        b.siren_result(0xA000, true);
        // No longer flagged: no look.
        car.flags = tflag::LAW;
        b.on_msg(&msg(2, 4, vec![car], None), 300.0, None);
        assert_eq!(b.cars[0].look, None);
        // A state the game never takes is tried a few times, then left.
        car.siren = 5;
        b.on_msg(&msg(2, 5, vec![car], None), 400.0, None);
        let mut tries = 0;
        for i in 0..20 {
            let (cars, _) = b.draws(400.0, t0 + ms(7000 + i * 1000));
            if cars[0].siren.is_some() {
                tries += 1;
                b.siren_result(0xA000, false);
            }
        }
        assert_eq!(tries, SIREN_TRIES);
        // A look that never comes: spawned as the model after a moment.
        let mut late = follower(2);
        late.on_msg(&msg(2, 1, vec![tc(11, 0.0, tflag::HAS_LOOK)], None), 0.0, None);
        assert!(late.spawn_wants([0.0; 3]).cars.is_empty());
        late.on_msg(&msg(2, 2, vec![tc(11, 0.0, tflag::HAS_LOOK)], None), LOOK_WAIT_MS, None);
        assert_eq!(late.spawn_wants([0.0; 3]).cars.len(), 1);
        // A look turns into what hook.rs fits: kit, preset, parts.
        let v = veh_looks_of(&look);
        assert_eq!(v.kit, Some(gottwoapples_coop_proto::VehKit { kit: 0x1111, preset: 0x2222 }));
        assert_eq!(v.mods.len(), 2);
    }

    #[test]
    fn an_owner_sends_looks_with_a_cars_first_sets_then_every_two_seconds() {
        let look = police_look();
        let mut o = TrafficBook::default();
        o.on_role(role2(RoleKind::Owner, 1));
        let police = SeenCar { siren: 2, look: Some(look), flags: tflag::LAW, ..seen_car(0xE000, 0.0, None) };
        let plain = seen_car(0xE100, 5.0, None);
        let none: &[SeenPed] = &[];
        let t0 = Instant::now();
        for i in 0..3 {
            let (cars, _) = o.build_report(&[police, plain], Some(none), &[[0.0; 3]], t0 + ms(i * 100));
            assert_eq!((cars[0].look, cars[0].siren), (Some(look), 2), "set {i}");
            assert_eq!(cars[0].flags & (tflag::HAS_LOOK | tflag::LAW), tflag::HAS_LOOK | tflag::LAW);
            assert_eq!((cars[1].look, cars[1].siren, cars[1].flags & tflag::HAS_LOOK), (None, 0, 0), "a car without a mod component");
        }
        let (cars, _) = o.build_report(&[police], Some(none), &[[0.0; 3]], t0 + ms(300));
        assert_eq!(cars[0].look, None, "then not every set");
        assert!(cars[0].flags & tflag::HAS_LOOK != 0, "but always flagged");
        let (cars, _) = o.build_report(&[police], Some(none), &[[0.0; 3]], t0 + ms(200) + Duration::from_millis(LOOK_EVERY_MS));
        assert_eq!(cars[0].look, Some(look), "again after two seconds");
        // A new look goes at once.
        let repainted = TrafficLook::new(0x1111, 0x3333, &[(1, 0xCC)]);
        let now = t0 + ms(2300);
        let (cars, _) = o.build_report(&[SeenCar { look: Some(repainted), ..police }], Some(none), &[[0.0; 3]], now);
        assert_eq!(cars[0].look, Some(repainted));
        // Updates between sets: never a look, but a siren change is a change.
        let off = SeenCar { siren: 0, look: Some(repainted), ..police };
        let up = o.build_update(&[off], &[[0.0; 3]], now + ms(50));
        assert_eq!(up.len(), 1);
        assert_eq!((up[0].siren, up[0].look), (0, None));
        assert!(o.build_update(&[off], &[[0.0; 3]], now + ms(100)).is_empty());
        // An older server: neither siren nor look (nor the flag that says one comes).
        let mut old = TrafficBook::default();
        old.on_role(role(RoleKind::Owner, 1));
        let (cars, _) = old.build_report(&[police], Some(none), &[[0.0; 3]], t0);
        assert_eq!((cars[0].siren, cars[0].look, cars[0].flags & tflag::HAS_LOOK), (0, None, 0));
    }

    #[test]
    fn other_players_police_units_are_shown_in_any_role_and_never_become_traffic() {
        let look = police_look();
        let mut b = TrafficBook::default();
        b.settings.grace_ms = 0;
        b.on_role(role2(RoleKind::Owner, 1));
        let t0 = Instant::now();
        let unit = TrafficCar { siren: 2, look: Some(look), ..tc(40, 10.0, tflag::DISPATCHED | tflag::LAW | tflag::HAS_DRIVER | tflag::HAS_LOOK) };
        let officer = TrafficPed { flags: tflag::DISPATCHED | tflag::LAW, ..tp(41, 12.0) };
        assert!(b.on_dispatch(&dmsg(1, vec![unit], vec![officer]), 0.0, None, t0).is_empty());
        assert!(b.has_dispatch_copies());
        assert_eq!((b.cars[0].src, b.peds[0].src), (7, 7));
        // An owner shows them though it shows no traffic: spawned, drawn with look and siren.
        let w = b.spawn_wants([0.0; 3]);
        assert_eq!((w.cars[0].id, w.peds[0].id), (40, 41));
        b.bind_car(40, 0x128, 0xA000);
        b.bind_ped(41, 0xC000);
        let (cars, peds) = b.draws(0.0, t0);
        assert_eq!((cars[0].src, cars[0].look, cars[0].siren, peds.len()), (7, Some(look), Some(2), 1));
        assert_eq!(b.copy_entities().len(), 2, "never this game's traffic: never swept or reported");
        // Following someone: their traffic lists do not touch the units.
        b.on_role(role2(RoleKind::Follower, 2));
        b.on_msg(&msg(2, 1, vec![tc(10, 0.0, 0)], Some(vec![tp(20, 1.0)])), 10.0, None);
        assert_eq!((b.cars.len(), b.peds.len()), (2, 2));
        b.on_msg(&msg(2, 2, vec![], Some(vec![])), 20.0, None);
        assert_eq!(b.cars.iter().map(|c| c.id).collect::<Vec<_>>(), vec![40]);
        assert_eq!(b.peds.iter().map(|p| p.id).collect::<Vec<_>>(), vec![41]);
        // Owning again: the units are not taken over as traffic.
        b.bind_car(10, 0x10A, 0xB000);
        let ch = b.on_role(role2(RoleKind::Owner, 1));
        assert!(ch.adopt.iter().all(|a| a.entity != 0xA000 && a.entity != 0xC000));
        assert!(b.cars.iter().any(|c| c.id == 40 && c.entity == 0xA000));
        // An older set is ignored; a set without the officer: they go.
        assert!(b.on_dispatch(&dmsg(0, vec![], vec![]), 25.0, None, t0 + ms(50)).is_empty());
        assert_eq!(b.peds.len(), 1);
        assert_eq!(b.on_dispatch(&dmsg(2, vec![unit], vec![]), 30.0, None, t0 + ms(100)), vec![0xC000]);
        // The sets stop coming (the player is no longer wanted, or left): the units go.
        assert!(b.expire_dispatch(t0 + ms(100) + DISPATCH_TIMEOUT - ms(1)).is_empty());
        assert_eq!(b.expire_dispatch(t0 + ms(100) + DISPATCH_TIMEOUT), vec![0xA000]);
        assert!(!b.has_dispatch_copies());
        // A dispatch set is never part of the traffic (no whole lists, other owners).
        assert!(b.on_dispatch(&TrafficMsg { kind: ListKind::Whole, ..dmsg(5, vec![unit], vec![]) }, 40.0, None, t0).is_empty());
        assert!(!b.has_dispatch_copies());
    }

    #[test]
    fn your_own_police_units_go_as_dispatch_sets_with_their_keys() {
        let look = police_look();
        let mut f = TrafficBook::default();
        f.on_role(role2(RoleKind::Follower, 2));
        let t0 = Instant::now();
        assert!(!f.dispatch_scan_due(false, t0), "sharing off");
        assert!(f.dispatch_scan_due(true, t0));
        assert!(!f.dispatch_scan_due(true, t0 + ms(50)));
        assert!(f.dispatch_scan_due(true, t0 + ms(100)));
        let mut old = TrafficBook::default();
        old.on_role(role(RoleKind::Follower, 2));
        assert!(!old.dispatch_scan_due(true, t0), "a server that takes no police sets");
        assert!(f.build_dispatch(&[], &[], [0.0; 3], t0).is_none(), "nothing dispatched: nothing sent");
        let car = SeenCar { siren: 3, look: Some(look), flags: tflag::LAW | tflag::HAS_DRIVER, driver_model: 0x333, ..seen_car(0xE000, 5.0, None) };
        let (cars, peds) = f.build_dispatch(&[car], &[cop(0xF000, 8.0)], [0.0; 3], t0).unwrap();
        assert!(cars[0].flags & tflag::DISPATCHED != 0 && peds[0].flags & tflag::DISPATCHED != 0);
        assert_eq!((cars[0].siren, cars[0].look, cars[0].driver_model), (3, Some(look), 0x333));
        assert_ne!(cars[0].id, peds[0].id);
        let mut mine = f.dispatch_entities();
        mine.sort_unstable();
        assert_eq!(mine, vec![0xE000, 0xF000]);
        let (again, _) = f.build_dispatch(&[car], &[cop(0xF000, 8.0)], [0.0; 3], t0 + ms(100)).unwrap();
        assert_eq!(again[0].id, cars[0].id, "the same key every set");
        // Within the caps, nearest first.
        let many: Vec<SeenCar> = (0..20).map(|i| seen_car(0xD000 + i, 100.0 - i as f32, None)).collect();
        let (capped, _) = f.build_dispatch(&many, &[], [0.0; 3], t0 + ms(200)).unwrap();
        assert_eq!(capped.len(), MAX_DISPATCH_CARS);
        assert_eq!(capped[0].pos[0], 81.0);
        // Gone: empty sets for a second (the others' copies go at once), then nothing.
        let empty = f.build_dispatch(&[], &[], [0.0; 3], t0 + ms(500));
        assert!(empty.is_some_and(|(c, p)| c.is_empty() && p.is_empty()));
        assert!(f.dispatch_entities().is_empty());
        assert!(f.build_dispatch(&[], &[], [0.0; 3], t0 + ms(200) + Duration::from_secs(1)).is_none());
        // An owner's traffic car the wanted level takes over keeps its key, which is no longer traffic's.
        let mut o = TrafficBook::default();
        o.on_role(role2(RoleKind::Owner, 1));
        let none: &[SeenPed] = &[];
        let (cars, _) = o.build_report(&[car], Some(none), &[[0.0; 3]], t0);
        let k = cars[0].id;
        let (units, _) = o.build_dispatch(&[car], &[], [0.0; 3], t0).unwrap();
        assert_eq!(units[0].id, k);
        let (cars, _) = o.build_report(&[seen_car(0xE100, 1.0, None)], Some(none), &[[0.0; 3]], t0 + ms(100));
        assert_ne!(cars[0].id, k, "never two things with one key");
    }

    #[test]
    fn hits_on_police_copies_go_to_their_player_and_are_applied_in_any_role() {
        let mut b = TrafficBook::default();
        b.on_role(role2(RoleKind::Owner, 1));
        let t0 = Instant::now();
        let unit = tc(40, 0.0, tflag::DISPATCHED | tflag::LAW);
        let officer = TrafficPed { flags: tflag::DISPATCHED | tflag::LAW, ..tp(41, 50.0) };
        b.on_dispatch(&dmsg(1, vec![unit], vec![officer]), 0.0, None, t0);
        b.bind_car(40, 0x128, 0xA000);
        b.bind_ped(41, 0xC000);
        b.draws(0.0, t0);
        // Shot dead here, and the car shot up: hits for player 7, though this game owns the traffic.
        let dead = CopyReading { entity: 0xC000, pos: [50.0, 1.0, 0.0], dead: true, health: Some(0.0), ..CopyReading::default() };
        let shot = CopyReading { entity: 0xA000, parts: Some([1.0, 0.5, 1.0]), ..CopyReading::default() };
        b.observe(&[dead, shot], t0 + ms(100));
        let hits = b.take_hits(t0 + ms(100));
        assert!(hits.iter().any(|h| h.id == 41 && !h.car && h.kind == hit::KILLED));
        assert!(hits.iter().any(|h| h.id == 40 && h.car && h.kind == hit::DAMAGED));
        // Player 7's side: a hit on its unit is applied whatever its role; on its traffic only
        // while it owns it.
        let mut w = TrafficBook::default();
        w.on_role(role2(RoleKind::Follower, 2));
        let (_, peds) = w.build_dispatch(&[], &[cop(0xF000, 8.0)], [0.0; 3], t0).unwrap();
        let h = |id: u16, seq: u16| TrafficHit { id, car: false, kind: hit::KILLED, seq, value: 0, parts: [0; 3], attacker: 3 };
        let orders = w.on_hits(&TrafficHits { session: 0, hits: vec![h(peds[0].id, 1), h(999, 2)] });
        assert_eq!(orders.len(), 1);
        assert_eq!((orders[0].entity, orders[0].kind, orders[0].attacker), (0xF000, hit::KILLED, 3));
    }

    #[test]
    fn a_follower_shows_its_owners_lists_and_drops_what_left_them() {
        let mut b = TrafficBook::default();
        b.settings.grace_ms = 0;
        assert!(b.on_msg(&msg(2, 1, vec![tc(10, 0.0, 0)], None), 0.0, None).is_empty());
        assert!(b.cars.is_empty(), "not a follower yet: ignored");
        b.on_role(role(RoleKind::Follower, 2));
        b.on_msg(&msg(2, 1, vec![tc(10, 5.0, tflag::HAS_DRIVER), tc(11, 50.0, tflag::PARKED)], Some(vec![tp(20, 3.0)])), 0.0, None);
        assert_eq!((b.cars.len(), b.peds.len()), (2, 1));
        // Spawn nearest first; the moving car with a driver gets one once spawned, the parked one never.
        let w = b.spawn_wants([0.0; 3]);
        assert_eq!(w.cars.iter().map(|s| s.id).collect::<Vec<_>>(), vec![10, 11]);
        assert_eq!(w.peds.len(), 1);
        assert!(w.drivers.is_empty());
        assert_eq!(w.preload, vec![0x30A], "the driver to come is loaded meanwhile");
        assert_eq!(b.bind_car(10, 0x10A, 0xA000), Some(([5.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0])));
        assert_eq!(b.bind_car(11, 0x999, 0xB000), None, "wrong model: not it");
        assert!(b.bind_car(11, 0x10B, 0xB000).is_some());
        assert!(b.bind_ped(20, 0xC000));
        assert_eq!(b.spawn_wants([0.0; 3]).drivers, vec![(10, 0xA000, 0x30A)]);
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
        let (draws, _) = b.draws(1150.0, Instant::now());
        assert_eq!(draws.len(), 1);
        assert_eq!((draws[0].entity, draws[0].driver), (0xA000, 0xD000));
    }

    #[test]
    fn a_new_owners_list_swaps_the_copies_keeping_the_same_ids() {
        let mut b = follower(2);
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
        let mut b = follower(2);
        b.on_msg(&msg(2, 1, vec![tc(10, 0.0, tflag::HAS_DRIVER), tc(11, 9.0, 0)], Some(vec![tp(20, 0.0)])), 0.0, None);
        b.bind_car(10, 0x10A, 0xA000);
        b.bind_driver(10, 0xD000);
        b.bind_ped(20, 0xC000);
        // 11 was never spawned: nothing to keep.
        let ch = b.on_role(TrafficRole { role: RoleKind::Owner, owner: 5, members: vec![3], taken: vec![], round2: false, police: false, server_stats: None });
        assert_eq!(ch.adopt.len(), 2);
        assert!(ch.destroy.is_empty());
        assert!(b.cars.is_empty() && b.peds.is_empty());
        assert_eq!(b.copy_entities(), vec![0xD000], "the kept car's driver is never reported as a pedestrian");
        // Reported: kept ones by their ids (flagged), the game's own with fresh keys that never clash.
        let now = Instant::now();
        assert_eq!(b.scan_due(now), Some(true));
        assert_eq!(b.scan_due(now), None, "10 a second");
        let seen = [
            SeenCar { flags: tflag::HAS_DRIVER, driver_model: 0x30A, model: 0x10A, ..seen_car(0xA000, 0.0, None) },
            seen_car(0xE000, 30.0, None),
        ];
        let peds = [SeenPed { entity: 0xC000, model: 0x214, pos: [1.0, 0.0, 0.0], heading: 0.0, vel: [0.0; 2], flags: 0, status: TrafficPedStatus::default() }];
        let (cars, peds_out) = b.build_report(&seen, Some(&peds), &[[0.0; 3]], now);
        assert_eq!((cars[0].id, cars[0].flags), (10, tflag::HAS_DRIVER | tflag::ADOPTED));
        assert_eq!(cars[1].flags, 0);
        assert!(cars[1].id != 10 && cars[1].id != 20);
        assert_eq!(peds_out.unwrap()[0].id, 20);
        // The same entity keeps its key.
        let (again, none) = b.build_report(&seen, None, &[[0.0; 3]], now);
        assert_eq!(again[1].id, cars[1].id);
        assert!(none.is_none());
        // Becoming a follower again: our own traffic (and what we kept) goes.
        let ch = b.on_role(role(RoleKind::Follower, 3));
        assert_eq!(ch.destroy, vec![0xD000, 0xA000, 0xC000], "drivers before their cars");
        assert!(b.adopted.is_empty());
    }

    #[test]
    fn taking_the_wheel_of_a_copy_makes_it_your_car_and_links_its_registration() {
        let mut b = follower(2);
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
        let mut b = follower(2);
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
        let (cars, _) = o.build_report(&[seen_car(0xE000, 0.0, None)], None, &[[0.0; 3]], Instant::now());
        assert_eq!(o.link_for(0xE000), Some(TrafficLink::OwnKey(cars[0].id)));
        o.on_role(TrafficRole { role: RoleKind::Owner, owner: 1, members: vec![2], taken: vec![(cars[0].id, 300)], round2: false, police: false, server_stats: None });
        assert_eq!(o.taken_own_cars(), vec![((0xE000, 0), 300)]);
        assert!(o.taken_own_cars().is_empty(), "once");
    }

    #[test]
    fn a_vanished_copy_comes_back_later_and_sweeps_are_twice_a_second() {
        let mut b = follower(2);
        b.on_msg(&msg(2, 1, vec![tc(10, 0.0, 0)], None), 1000.0, None);
        b.bind_car(10, 0x10A, 0xA000);
        b.entity_gone(0xA000);
        assert!(b.spawn_wants([0.0; 3]).cars.is_empty());
        b.on_msg(&msg(2, 2, vec![tc(10, 0.0, 0)], None), 1000.0 + RESPAWN_AFTER_MS, None);
        assert_eq!(b.spawn_wants([0.0; 3]).cars.len(), 1);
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

    #[test]
    fn round2_sets_in_parts_remove_only_when_whole_and_updates_never_remove() {
        let mut b = TrafficBook::default();
        b.settings.grace_ms = 0;
        b.on_role(role2(RoleKind::Follower, 2));
        // Set 1 in two parts, in any order: both cars and the person, as each part comes.
        b.on_msg(&part(1, 1, 2, vec![tc(11, 5.0, 0)], Some(vec![])), 0.0, None);
        assert_eq!(b.cars.len(), 1, "a part moves what it carries at once");
        b.on_msg(&part(1, 0, 2, vec![tc(10, 0.0, 0)], Some(vec![tp(20, 1.0)])), 0.0, None);
        assert_eq!((b.cars.len(), b.peds.len()), (2, 1));
        b.bind_car(10, 0x10A, 0xA000);
        b.bind_car(11, 0x10B, 0xB000);
        b.bind_ped(20, 0xC000);
        // Set 2 loses a part: nothing is removed.
        assert!(b.on_msg(&part(2, 0, 2, vec![tc(10, 1.0, 0)], Some(vec![])), 100.0, None).is_empty());
        assert_eq!((b.cars.len(), b.peds.len()), (2, 1), "a set with a part missing removes nothing");
        // An update moves car 11 and removes nothing.
        let upd = TrafficMsg { server_time: 0, owner: 2, seq: 3, kind: ListKind::Partial, cars: vec![tc(11, 6.0, 0)], peds: None };
        assert!(b.on_msg(&upd, 150.0, None).is_empty());
        assert_eq!(b.updates_in, 1);
        assert_eq!(b.cars.iter().find(|c| c.id == 11).unwrap().track.latest().unwrap().pos[0], 6.0);
        assert_eq!(b.cars.len(), 2);
        // Set 4, whole, without car 11 and the person: the person goes now (no grace here), the
        // car a second later.
        assert_eq!(b.on_msg(&part(4, 0, 1, vec![tc(10, 2.0, 0)], Some(vec![])), 200.0, None), vec![0xC000]);
        assert_eq!((b.cars.len(), b.peds.len()), (1, 0));
        assert_eq!(b.on_msg(&part(5, 0, 1, vec![tc(10, 3.0, 0)], Some(vec![])), 1200.0, None), vec![0xB000]);
        // A part of an older set changes nothing.
        assert!(b.on_msg(&part(4, 0, 1, vec![], Some(vec![])), 1300.0, None).is_empty());
        assert_eq!(b.cars.len(), 1);
        // The same reading again shortly after is not a new sample (the copy would stop); later it is.
        let same = TrafficMsg { kind: ListKind::Partial, seq: 6, cars: vec![tc(10, 3.0, 0)], ..upd.clone() };
        b.on_msg(&same, 1350.0, None);
        assert_eq!(b.cars[0].track.newest_ms(), Some(1200.0));
        b.on_msg(&TrafficMsg { seq: 7, ..same.clone() }, 1700.0, None);
        assert_eq!(b.cars[0].track.newest_ms(), Some(1700.0));
    }

    #[test]
    fn copies_stay_for_the_grace_and_far_ones_only_load_their_models() {
        let mut b = TrafficBook::default();
        b.settings.show_cars_m = 100.0;
        b.settings.show_peds_m = 50.0;
        b.on_role(role2(RoleKind::Follower, 2));
        b.on_msg(&msg(2, 1, vec![tc(10, 20.0, tflag::HAS_DRIVER), tc(11, 300.0, tflag::HAS_DRIVER)], Some(vec![tp(20, 10.0), tp(21, 80.0)])), 0.0, None);
        let w = b.spawn_wants([0.0; 3]);
        assert_eq!(w.cars.iter().map(|s| s.id).collect::<Vec<_>>(), vec![10], "car 11 is out of the shown ring");
        assert_eq!(w.peds.iter().map(|s| s.id).collect::<Vec<_>>(), vec![20]);
        assert_eq!(w.preload, vec![0x30A, 0x215, 0x10B, 0x30B], "nearest first: its driver, the far person, the far car and its driver");
        // Once it comes in, it is spawned (its model loaded already).
        b.on_msg(&msg(2, 2, vec![tc(10, 20.0, tflag::HAS_DRIVER), tc(11, 90.0, tflag::HAS_DRIVER)], Some(vec![tp(20, 10.0), tp(21, 80.0)])), 100.0, None);
        assert_eq!(b.spawn_wants([0.0; 3]).cars.len(), 2);
        // A copy that leaves the list stays for the grace (1.5 s) and comes back as it was.
        b.bind_car(10, 0x10A, 0xA000);
        b.bind_ped(20, 0xC000);
        assert!(b.on_msg(&msg(2, 3, vec![tc(11, 90.0, 0)], Some(vec![tp(21, 80.0)])), 200.0, None).is_empty());
        assert!(b.copy_entities().contains(&0xA000) && b.copy_entities().contains(&0xC000));
        assert!(b.on_msg(&msg(2, 4, vec![tc(10, 21.0, 0), tc(11, 90.0, 0)], Some(vec![tp(20, 11.0), tp(21, 80.0)])), 1000.0, None).is_empty());
        assert_eq!(b.cars.iter().find(|c| c.id == 10).unwrap().entity, 0xA000, "came back: the same copy");
        assert_eq!(b.peds.iter().find(|p| p.id == 20).unwrap().entity, 0xC000);
        // Gone for longer than the grace (4 s default): removed.
        assert!(b.on_msg(&msg(2, 5, vec![tc(11, 90.0, 0)], Some(vec![tp(21, 80.0)])), 1100.0, None).is_empty());
        let mut gone = b.on_msg(&msg(2, 6, vec![tc(11, 90.0, 0)], Some(vec![tp(21, 80.0)])), 5200.0, None);
        gone.sort_unstable();
        assert_eq!(gone, vec![0xA000, 0xC000]);
        // A copy spawns where it is drawn, not at its newest state (which is ahead of it).
        let mut f = follower(2);
        f.on_msg(&msg(2, 1, vec![tc(30, 0.0, 0)], None), 1000.0, None);
        f.on_msg(&msg(2, 2, vec![tc(30, 1.0, 0)], None), 1100.0, None);
        f.draws(1150.0, Instant::now());
        let (pos, _) = f.bind_car(30, 0x11E, 0xF000).unwrap();
        assert!(pos[0] > 0.0 && pos[0] < 1.0, "between its states: {pos:?}");
        assert!(Settings { cars: 99, set_hz: 0, update_hz: 50, ..Settings::default() }.clamped() == Settings { cars: MAX_CARS_SET, set_hz: 1, update_hz: 20, ..Settings::default() });
    }

    #[test]
    fn the_owners_damage_is_put_on_the_copies_once() {
        let mut b = TrafficBook::default();
        b.on_role(role2(RoleKind::Follower, 2));
        let mut car = tc(10, 0.0, 0);
        let mut ped = tp(20, 5.0);
        let mut near = tp(21, 10.0);
        b.on_msg(&msg(2, 1, vec![car], Some(vec![ped, near])), 0.0, None);
        b.bind_car(10, 0x10A, 0xA000);
        b.bind_ped(20, 0xC000);
        b.bind_ped(21, 0xC100);
        let t0 = Instant::now();
        let (cars, peds) = b.draws(0.0, t0);
        assert!(cars[0].parts.is_none() && !cars[0].explode, "unhurt: nothing to set");
        assert!(peds.iter().all(|p| !p.kill && !p.ragdoll && p.health.is_none() && !p.hold));
        // The owner's car is hurt; person 20 is knocked over, 21 hurt.
        car.status = TrafficCarStatus { bits: cstat::HAVE, engine: 128, body: 204, petrol: 255 };
        ped.status = TrafficPedStatus { bits: pstat::HAVE | pstat::RAGDOLL, health: 204 };
        near.status = TrafficPedStatus { bits: pstat::HAVE, health: 128 };
        b.on_msg(&msg(2, 2, vec![car], Some(vec![ped, near])), 100.0, None);
        let (cars, peds) = b.draws(100.0, t0 + ms(100));
        assert_eq!(cars[0].parts, Some([128.0 / 255.0, 0.8, 1.0]));
        let p20 = peds.iter().find(|p| p.id == 20).unwrap();
        assert!(p20.ragdoll && p20.hold && !p20.kill);
        assert_eq!(p20.health, Some(0.8));
        let p21 = peds.iter().find(|p| p.id == 21).unwrap();
        assert_eq!((p21.health, p21.hold), (Some(128.0 / 255.0), false));
        // Once: nothing the next frame.
        let (cars, peds) = b.draws(110.0, t0 + ms(110));
        assert!(cars[0].parts.is_none());
        assert!(peds.iter().all(|p| !p.ragdoll && p.health.is_none()));
        // Blown up, and dead.
        car.status = TrafficCarStatus { bits: cstat::HAVE | cstat::WRECKED | cstat::EXPLODED, engine: 0, body: 0, petrol: 0 };
        ped.status = TrafficPedStatus { bits: pstat::HAVE | pstat::DEAD, health: 0 };
        b.on_msg(&msg(2, 3, vec![car], Some(vec![ped, near])), 200.0, None);
        let (cars, peds) = b.draws(200.0, t0 + ms(200));
        assert!(cars[0].explode);
        assert_eq!(cars[0].parts, Some([0.0; 3]));
        let p20 = peds.iter().find(|p| p.id == 20).unwrap();
        assert!(p20.kill && p20.hold && p20.health.is_none());
        let (cars, peds) = b.draws(210.0, t0 + ms(210));
        assert!(!cars[0].explode);
        let p20 = peds.iter().find(|p| p.id == 20).unwrap();
        assert!(!p20.kill && p20.hold, "a body lies where it fell");
        // The blast here hurt person 21 next to it: not a hit (it happened at the owner's too).
        let r = CopyReading { entity: 0xC100, pos: [10.0, 1.0, 0.0], dead: true, ..CopyReading::default() };
        assert!(b.observe(&[r], t0 + ms(300)).is_empty());
        assert!(b.take_hits(t0 + ms(300)).is_empty());
        // The body stays until the owner's game removes it, then goes after the grace (4 s default).
        assert!(b.on_msg(&msg(2, 4, vec![car], Some(vec![near])), 300.0, None).is_empty());
        assert_eq!(b.on_msg(&msg(2, 5, vec![car], Some(vec![near])), 4400.0, None), vec![0xC000]);
        // A dead person further out is not spawned before the living.
        let mut f = follower(2);
        let mut body = tp(40, 1.0);
        body.status = TrafficPedStatus { bits: pstat::DEAD, health: 0 };
        f.on_msg(&msg(2, 1, vec![], Some(vec![body, tp(41, 30.0), tp(42, 20.0)])), 0.0, None);
        assert_eq!(f.spawn_wants([0.0; 3]).peds.iter().map(|s| s.id).collect::<Vec<_>>(), vec![42, 41]);
    }

    #[test]
    fn hits_here_go_to_the_owner_once_and_unconfirmed_kills_are_undone() {
        let mut b = TrafficBook::default();
        b.on_role(role2(RoleKind::Follower, 2));
        b.on_msg(&msg(2, 1, vec![tc(10, 0.0, tflag::HAS_DRIVER)], Some(vec![tp(20, 50.0), tp(21, 60.0)])), 0.0, None);
        b.bind_car(10, 0x10A, 0xA000);
        b.bind_driver(10, 0xD000);
        b.bind_ped(20, 0xC000);
        b.bind_ped(21, 0xC100);
        let t0 = Instant::now();
        b.draws(0.0, t0);
        let car = |parts: [f32; 3]| CopyReading { entity: 0xA000, parts: Some(parts), ..CopyReading::default() };
        let ped = |e: u64, health: f32, dead: bool, ragdoll: bool| CopyReading { entity: e, pos: [50.0, 1.0, 0.0], health: Some(health), dead, ragdoll, ..CopyReading::default() };
        assert!(b.observe(&[car([1.0; 3]), ped(0xC000, 1.0, false, false)], t0).is_empty());
        assert!(b.take_hits(t0).is_empty(), "unhurt: nothing");
        // Shot: the person loses 30 %, the car half its body.
        b.observe(&[car([1.0, 0.5, 1.0]), ped(0xC000, 0.7, false, false)], t0 + ms(100));
        let hits = b.take_hits(t0 + ms(100));
        assert_eq!(hits.len(), 2);
        assert_eq!((hits[0].id, hits[0].car, hits[0].kind, hits[0].parts), (10, true, hit::DAMAGED, [255, 128, 255]));
        assert_eq!((hits[1].id, hits[1].car, hits[1].kind, hits[1].value), (20, false, hit::DAMAGED, health_to_u8(0.3)));
        // More damage within a quarter second is collected and sent once.
        b.observe(&[ped(0xC000, 0.5, false, false)], t0 + ms(200));
        assert!(b.take_hits(t0 + ms(200)).is_empty());
        b.observe(&[ped(0xC000, 0.5, false, false)], t0 + ms(360));
        let hits = b.take_hits(t0 + ms(360));
        assert_eq!((hits.len(), hits[0].value), (1, health_to_u8(0.2)));
        // Knocked over by a car: once.
        b.observe(&[ped(0xC100, 1.0, false, true)], t0 + ms(370));
        b.observe(&[ped(0xC100, 1.0, false, true)], t0 + ms(470));
        let hits = b.take_hits(t0 + ms(470));
        assert_eq!((hits.len(), hits[0].kind, hits[0].id), (1, hit::RAGDOLL, 21));
        // Killed: sent three times with one seq (applied once).
        b.observe(&[ped(0xC000, 0.0, true, false)], t0 + ms(400));
        let k: Vec<TrafficHit> = [400, 550, 700, 850].iter().flat_map(|&t| b.take_hits(t0 + ms(t))).collect();
        assert_eq!(k.len(), 3);
        assert!(k.iter().all(|h| h.kind == hit::KILLED && h.id == 20 && h.seq == k[0].seq));
        // The car is blown up here, its driver dead.
        b.observe(&[CopyReading { driver_dead: true, ..car([0.0, 0.1, 0.0]) }], t0 + ms(500));
        let kinds: Vec<u8> = b.take_hits(t0 + ms(500)).iter().map(|h| h.kind).collect();
        assert!(kinds.contains(&hit::EXPLODED) && kinds.contains(&hit::DRIVER_KILLED) && kinds.contains(&hit::DAMAGED), "{kinds:?}");
        let (_, peds) = b.draws(500.0, t0 + ms(500));
        assert!(peds.iter().find(|p| p.id == 20).unwrap().hold, "lying there while the owner's game catches up");
        // The owner's game never says so: shown as it is there again (spawned anew).
        assert!(b.observe(&[], t0 + ms(4000)).is_empty());
        let mut gone = b.observe(&[], t0 + ms(400) + CONFIRM + ms(200));
        gone.sort_unstable();
        assert_eq!(gone, vec![0xA000, 0xC000, 0xD000]);
        let w = b.spawn_wants([0.0; 3]);
        assert_eq!((w.cars.len(), w.peds.len()), (1, 1));
        // With an older server (no hits passed), nothing is sent.
        let mut old = follower(2);
        old.on_msg(&msg(2, 1, vec![], Some(vec![tp(20, 5.0)])), 0.0, None);
        old.bind_ped(20, 0xC000);
        old.observe(&[ped(0xC000, 0.0, true, false)], t0);
        assert!(old.take_hits(t0).is_empty());
    }

    #[test]
    fn crimes_on_copies_are_kept_for_the_police_stand_in() {
        let mut b = TrafficBook::default();
        b.on_role(role2(RoleKind::Follower, 2));
        let cop = TrafficPed { flags: tflag::LAW, ..tp(22, 70.0) };
        b.on_msg(&msg(2, 1, vec![tc(10, 0.0, tflag::HAS_DRIVER)], Some(vec![tp(20, 50.0), cop])), 0.0, None);
        b.bind_car(10, 0x10A, 0xA000);
        b.bind_driver(10, 0xD000);
        b.bind_ped(20, 0xC000);
        b.bind_ped(22, 0xC200);
        let t0 = Instant::now();
        b.draws(0.0, t0);
        let ped = |e: u64, x: f32, health: f32, dead: bool| CopyReading { entity: e, pos: [x, 1.0, 0.0], health: Some(health), dead, ..CopyReading::default() };
        b.observe(&[ped(0xC000, 50.0, 1.0, false), ped(0xC200, 70.0, 1.0, false)], t0);
        assert!(b.take_crimes().is_empty(), "nothing done to them");
        // Shot, then killed; the officer killed; the car blown up with its driver.
        b.observe(&[ped(0xC000, 50.0, 0.6, false)], t0 + ms(100));
        b.observe(&[ped(0xC000, 50.0, 0.0, true), ped(0xC200, 70.0, 0.0, true)], t0 + ms(200));
        b.observe(&[CopyReading { entity: 0xA000, pos: [3.0, 0.0, 0.0], parts: Some([0.0, 0.1, 0.0]), driver_dead: true, ..CopyReading::default() }], t0 + ms(300));
        let c = b.take_crimes();
        let seen: Vec<(CopyCrime, bool, u16)> = c.iter().map(|c| (c.what, c.law, c.id)).collect();
        assert_eq!(
            seen,
            vec![
                (CopyCrime::Hurt, false, 20),
                (CopyCrime::Killed, false, 20),
                (CopyCrime::Killed, true, 22),
                (CopyCrime::CarBlownUp, false, 10),
                (CopyCrime::DriverKilled, false, 10),
            ]
        );
        assert_eq!(c[2].pos, [70.0, 1.0, 0.0]);
        assert!(b.take_crimes().is_empty(), "taken once");
        // An owner's people are its own game's witnesses: nothing kept.
        let mut o = TrafficBook::default();
        o.on_role(role2(RoleKind::Owner, 2));
        o.observe(&[ped(0xC000, 50.0, 0.0, true)], t0);
        assert!(o.take_crimes().is_empty());
    }

    #[test]
    fn an_owner_applies_each_hit_once_and_says_when_its_car_blew_up() {
        let mut o = TrafficBook::default();
        o.on_role(role2(RoleKind::Owner, 1));
        let now = Instant::now();
        let ped = SeenPed { entity: 0xF000, model: 0x214, pos: [1.0, 0.0, 0.0], heading: 0.0, vel: [0.0; 2], flags: 0, status: TrafficPedStatus::default() };
        let (cars, peds) = o.build_report(&[seen_car(0xE000, 0.0, Some([1.0; 3]))], Some(&[ped]), &[[0.0; 3]], now);
        assert_eq!(cars[0].status, TrafficCarStatus::default(), "unhurt: nothing said");
        let (ck, pk) = (cars[0].id, peds.unwrap()[0].id);
        let h = |id: u16, car: bool, kind: u8, seq: u16, attacker: u16| TrafficHit { id, car, kind, seq, value: 0, parts: [0; 3], attacker };
        let orders = o.on_hits(&TrafficHits { session: 0, hits: vec![h(pk, false, hit::KILLED, 7, 3), h(pk, false, hit::KILLED, 7, 3), h(ck, true, hit::EXPLODED, 8, 3), h(999, false, hit::KILLED, 9, 3)] });
        assert_eq!(orders.len(), 2, "a hit sent twice is applied once; an unknown key is dropped");
        assert_eq!((orders[0].entity, orders[0].car, orders[0].kind, orders[0].attacker), (0xF000, false, hit::KILLED, 3));
        assert_eq!((orders[1].entity, orders[1].kind), (0xE000, hit::EXPLODED));
        assert!(o.on_hits(&TrafficHits { session: 0, hits: vec![h(pk, false, hit::KILLED, 7, 3)] }).is_empty());
        assert_eq!(o.on_hits(&TrafficHits { session: 0, hits: vec![h(pk, false, hit::KILLED, 7, 4)] }).len(), 1, "another player's hit");
        // The car blows up: said for 3 s, wrecked after.
        let (cars, _) = o.build_report(&[seen_car(0xE000, 0.0, Some([0.0, 0.2, 0.0])), seen_car(0xE100, 5.0, Some([0.0; 3]))], None, &[[0.0; 3]], now + ms(100));
        assert!(cars[0].status.has(cstat::EXPLODED) && cars[0].status.has(cstat::WRECKED));
        assert_eq!((cars[0].status.engine, cars[0].status.body), (0, health_to_u8(0.2)));
        assert!(cars[1].status.has(cstat::WRECKED) && !cars[1].status.has(cstat::EXPLODED), "a wreck when first seen never blows up");
        let (cars, _) = o.build_report(&[seen_car(0xE000, 0.0, Some([0.0, 0.2, 0.0]))], None, &[[0.0; 3]], now + ms(100) + EXPLODED_FOR);
        assert!(cars[0].status.has(cstat::WRECKED) && !cars[0].status.has(cstat::EXPLODED));
        // Hits off in the settings, or not an owner: none applied.
        o.settings.hits = false;
        assert!(o.on_hits(&TrafficHits { session: 0, hits: vec![h(pk, false, hit::KILLED, 20, 3)] }).is_empty());
        let mut f = follower(2);
        assert!(f.on_hits(&TrafficHits { session: 0, hits: vec![h(1, false, hit::KILLED, 1, 3)] }).is_empty());
    }

    #[test]
    fn an_owner_sends_sets_and_updates_of_the_near_cars_that_moved() {
        let mut o = TrafficBook::default();
        o.on_role(role2(RoleKind::Owner, 1));
        let t0 = Instant::now();
        assert_eq!(o.scan_due(t0), Some(true), "a set first");
        assert_eq!(o.scan_due(t0 + ms(20)), None);
        assert_eq!(o.scan_due(t0 + ms(50)), Some(false), "an update between sets");
        assert_eq!(o.scan_due(t0 + ms(100)), Some(true));
        o.settings.cars = 2;
        o.settings.near_m = 50.0;
        let seen = [seen_car(1, 10.0, None), seen_car(2, 100.0, None), seen_car(3, 200.0, None)];
        let (set, _) = o.build_report(&seen, None, &[[0.0; 3]], t0);
        assert_eq!(set.len(), 2, "the nearest within the cap");
        assert!(o.build_update(&seen, &[[0.0; 3]], t0).is_empty(), "nothing moved");
        let moved = [seen_car(1, 11.0, None), seen_car(2, 101.0, None), seen_car(3, 210.0, None)];
        let upd = o.build_update(&moved, &[[0.0; 3]], t0 + ms(50));
        assert_eq!(upd.iter().map(|c| c.id).collect::<Vec<_>>(), vec![set[0].id], "only the near car that moved");
        assert!(o.build_update(&moved, &[[0.0; 3]], t0 + ms(100)).is_empty(), "sent already");
        // A near car that got hurt is sent although it did not move.
        let hurt = [seen_car(1, 11.0, Some([0.5, 1.0, 1.0]))];
        assert_eq!(o.build_update(&hurt, &[[0.0; 3]], t0 + ms(150)).len(), 1);
        // An older server: a whole list 10 times a second, 16 cars at most.
        let mut old = TrafficBook::default();
        old.on_role(role(RoleKind::Owner, 1));
        assert_eq!(old.scan_due(t0), Some(true));
        assert_eq!(old.scan_due(t0 + ms(50)), None);
        assert_eq!(old.scan_due(t0 + ms(100)), Some(false));
        let many: Vec<SeenCar> = (0..40).map(|i| seen_car(0x1000 + i, i as f32, None)).collect();
        assert_eq!(old.build_report(&many, None, &[[0.0; 3]], t0).0.len(), MAX_CARS);
    }

    #[test]
    fn a_followers_own_traffic_fades_out_over_a_second_before_it_is_removed() {
        let mut f = FadeBook::new();
        let (car, rider, walker) = (0xC00, 0xD00, 0xE00);
        let mut starts = FADE_STARTS_PER_SWEEP;
        // Fading off: removed at once, as before.
        assert_eq!(f.removable(car, true, &[rider], 0, 0, &mut starts), FadeStep::Remove);
        assert!(f.is_empty() && starts == FADE_STARTS_PER_SWEEP);
        // First sweep: the fade begins (the car with whoever sits in it).
        assert_eq!(f.removable(car, true, &[rider], 1_000, 1_000, &mut starts), FadeStep::Started);
        assert_eq!(f.removable(walker, false, &[], 1_000, 1_000, &mut starts), FadeStep::Started);
        assert_eq!(starts, FADE_STARTS_PER_SWEEP - 2);
        assert!(f.is_fading(car) && f.is_fading(rider) && f.is_fading(walker));
        // The alpha goes down over the second: solid, half, gone.
        assert_eq!(f.alphas(1_000, 1_000).0, vec![(car, 255), (rider, 255), (walker, 255)]);
        assert_eq!(f.alphas(1_500, 1_000).0[0], (car, 128));
        assert_eq!(fade_alpha(1_000, 1_000), 0);
        assert_eq!(fade_alpha(5_000, 1_000), 0);
        // Sweeps during the fade leave it; after it, it is removed (then forgotten).
        assert_eq!(f.removable(car, true, &[rider], 1_500, 1_000, &mut starts), FadeStep::Fading);
        assert_eq!(f.removable(car, true, &[rider], 2_000, 1_000, &mut starts), FadeStep::Remove);
        f.removed(car);
        assert!(!f.is_fading(car) && !f.is_fading(rider));
        assert_eq!(f.take_counts(), (2, 1));
        assert_eq!(f.take_counts(), (0, 0));
    }

    #[test]
    fn fades_respect_their_limits_and_what_must_stay_is_made_solid_again() {
        let mut f = FadeBook::new();
        // At most FADE_STARTS_PER_SWEEP new fades a sweep, FADE_MAX at once.
        let mut starts = FADE_STARTS_PER_SWEEP;
        let started = (0..40u64).filter(|&i| f.removable(0x1000 + i, false, &[], 0, 1_000, &mut starts) == FadeStep::Started).count();
        assert_eq!(started, FADE_STARTS_PER_SWEEP);
        assert_eq!(f.removable(0x9999, false, &[], 0, 1_000, &mut 0), FadeStep::Wait);
        for sweep in 0..10u64 {
            let mut starts = FADE_STARTS_PER_SWEEP;
            for i in 0..100u64 {
                let _ = f.removable(0x2000 + sweep * 100 + i, false, &[], 0, 1_000, &mut starts);
            }
        }
        assert_eq!(f.len(), FADE_MAX);
        // A cop while wanted, a car a player got into: the fade is called off, it and its riders
        // are made solid again.
        let mut f = FadeBook::new();
        let mut starts = 4;
        f.removable(0xA, true, &[0xB], 0, 1_000, &mut starts);
        f.removable(0xC, false, &[], 0, 1_000, &mut starts);
        assert_eq!(f.keep(0xA), vec![0xA, 0xB]);
        assert_eq!(f.keep(0xA), Vec::<u64>::new(), "once");
        // A rider gone from the game is dropped; a fade no sweep saw for FADE_STALE_MS is called off.
        f.removable(0xD, true, &[0xE, 0xF], 0, 1_000, &mut starts);
        f.gone(0xE);
        assert_eq!(f.alphas(500, 1_000).0.iter().map(|a| a.0).collect::<Vec<_>>(), vec![0xC, 0xD, 0xF]);
        let _ = f.removable(0xD, true, &[], 2_000, 1_000, &mut starts);
        let (alphas, solid) = f.alphas(FADE_STALE_MS + 100, 1_000);
        assert_eq!(solid, vec![0xC]);
        assert_eq!(alphas, vec![(0xD, 0), (0xF, 0)]);
        // Following ended: everything solid again.
        assert_eq!(f.clear(), vec![0xD, 0xF]);
        assert!(f.is_empty());
    }

    #[test]
    fn an_owner_sends_what_is_nearest_to_the_nearest_group_player_first() {
        let owner = [0.0, 0.0, 0.0];
        let follower = [200.0, 0.0, 0.0];
        // The scan reaches past the owner's radius to cover the follower's, up to 150 m more.
        assert_eq!(group_scan_reach(owner, &[], 320.0), 320.0);
        assert_eq!(group_scan_reach(owner, &[follower], 320.0), 470.0);
        assert_eq!(group_scan_reach(owner, &[[50.0, 0.0, 0.0]], 320.0), 370.0);
        // Cars at 10 m from the owner, 5 m from the follower, 100 m from both, and beyond both.
        let mut cars = vec![("mid", [100.0, 0.0, 0.0]), ("by owner", [10.0, 0.0, 0.0]), ("by follower", [205.0, 0.0, 0.0]), ("far", [600.0, 0.0, 0.0])];
        rank_for_group(&mut cars, |c| c.1, &[owner, follower], 320.0, 8);
        assert_eq!(cars.iter().map(|c| c.0).collect::<Vec<_>>(), vec!["by follower", "by owner", "mid"]);
        // Within the cap: the closest to anyone are kept, whoever is closest to them.
        let mut cars = vec![("a", [60.0, 0.0, 0.0]), ("b", [195.0, 0.0, 0.0]), ("c", [2.0, 0.0, 0.0])];
        rank_for_group(&mut cars, |c| c.1, &[owner, follower], 320.0, 2);
        assert_eq!(cars.iter().map(|c| c.0).collect::<Vec<_>>(), vec!["c", "b"]);
        // Alone: nearest to the owner, within its radius.
        let mut cars = vec![("a", [60.0, 0.0, 0.0]), ("b", [330.0, 0.0, 0.0]), ("c", [2.0, 0.0, 0.0])];
        rank_for_group(&mut cars, |c| c.1, &[owner], 320.0, 8);
        assert_eq!(cars.iter().map(|c| c.0).collect::<Vec<_>>(), vec!["c", "a"]);
    }

    fn person(entity: u64, x: f32, dead: bool) -> LifeSeen {
        LifeSeen { entity, car: false, model: 0xAB, pos: [x, 0.0, 0.0], dead, blown: false }
    }

    fn vehicle(entity: u64, x: f32, dead: bool, blown: bool) -> LifeSeen {
        LifeSeen { entity, car: true, model: 0xCA, pos: [x, 0.0, 0.0], dead, blown }
    }

    #[test]
    fn kills_and_wrecks_of_your_own_are_told_once_each_and_sent_twice() {
        use gottwoapples_coop_proto::life;
        let t0 = Instant::now();
        let mut b = LifeBook::default();
        let yours = |_: u8, _: [f32; 3]| true;
        // First reading: already dead people / wrecked cars bring nothing.
        assert!(b.observe(&[person(1, 5.0, false), person(2, 6.0, true), vehicle(3, 9.0, false, false), vehicle(4, 9.0, true, true)], yours, t0).is_empty());
        // Person 1 dies, car 3 is wrecked: two events with their own ids.
        let ev = b.observe(&[person(1, 5.5, true), vehicle(3, 9.0, true, false)], yours, t0 + ms(250));
        assert_eq!(ev.iter().map(|e| (e.id, e.kind, e.model)).collect::<Vec<_>>(), vec![(1, life::KILLED, 0xAB), (2, life::WRECKED, 0xCA)]);
        assert_eq!(ev[0].pos, [5.5, 0.0, 0.0]);
        // Then car 3 blows up: one more; the dead stay dead (nothing again).
        let ev = b.observe(&[person(1, 5.5, true), vehicle(3, 9.0, true, true)], yours, t0 + ms(500));
        assert_eq!(ev.iter().map(|e| (e.id, e.kind)).collect::<Vec<_>>(), vec![(3, life::EXPLODED)]);
        assert!(b.observe(&[person(1, 5.5, true), vehicle(3, 9.0, true, true)], yours, t0 + ms(750)).is_empty());
        assert_eq!(b.told, 3);
        // Each goes twice, 200 ms apart, then no more.
        assert_eq!(b.take_out(t0 + ms(750)).len(), 3);
        assert!(b.take_out(t0 + ms(800)).is_empty());
        assert_eq!(b.take_out(t0 + ms(960)).len(), 3);
        assert!(b.take_out(t0 + ms(2_000)).is_empty());
        // Not the player's (someone else's shot, far away): not told.
        assert!(b.observe(&[person(7, 50.0, false)], yours, t0 + ms(1_000)).is_empty());
        assert!(b.observe(&[person(7, 50.0, true)], |_, _| false, t0 + ms(1_250)).is_empty());
        // A slot that holds another person now is a new person (no event for the swap).
        assert!(b.observe(&[person(8, 1.0, false)], yours, t0 + ms(1_500)).is_empty());
        assert!(b.observe(&[LifeSeen { model: 0xEE, ..person(8, 1.0, true) }], yours, t0 + ms(1_750)).is_empty());
        // One another player's event was applied to: not told back.
        b.observe(&[person(9, 1.0, false)], yours, t0 + ms(2_000));
        b.applied_to(9, t0 + ms(2_100));
        assert!(b.observe(&[person(9, 1.0, true)], yours, t0 + ms(2_250)).is_empty());
        // Watched four times a second.
        assert!(b.scan_due(t0));
        assert!(!b.scan_due(t0 + ms(200)));
        assert!(b.scan_due(t0 + LIFE_WATCH_EVERY));
    }

    #[test]
    fn other_players_events_are_taken_once_unless_their_traffic_is_shared() {
        use gottwoapples_coop_proto::{LifeEvent, life};
        let t0 = Instant::now();
        let mut b = LifeBook::default();
        let e = |id: u16| LifeEvent { id, kind: life::KILLED, model: 0xAB, pos: [0.0; 3] };
        assert_eq!(b.accept(2, &[e(1), e(2)], false, t0), vec![e(1), e(2)]);
        // A resend, or the same ids again: once.
        assert!(b.accept(2, &[e(1), e(2)], false, t0 + ms(200)).is_empty());
        // Another player's ids are theirs.
        assert_eq!(b.accept(3, &[e(1)], false, t0 + ms(200)), vec![e(1)]);
        // A player whose traffic we share: their kills reach us as traffic.
        assert!(b.accept(4, &[e(5)], true, t0).is_empty());
        assert_eq!((b.taken_in, b.ignored), (3, 1));
        // Ids are remembered for a while, then may come again (the counter wrapped).
        assert_eq!(b.accept(2, &[e(1)], false, t0 + LIFE_SEEN_KEEP + ms(1)), vec![e(1)]);
    }

    #[test]
    fn an_event_is_applied_to_the_nearest_living_one_of_its_model_within_a_few_metres() {
        use gottwoapples_coop_proto::{LifeEvent, life};
        let kill = LifeEvent { id: 1, kind: life::KILLED, model: 0xAB, pos: [0.0; 3] };
        let people = [person(1, 2.5, false), person(2, 1.0, true), person(3, 1.5, false), LifeSeen { model: 0xEE, ..person(4, 0.2, false) }, vehicle(5, 0.1, false, false)];
        // The nearest living one of that model (not the dead one, not another model, not a car).
        assert_eq!(life_match(&kill, &people), Some(3));
        assert_eq!(life_match(&kill, &[person(1, LIFE_MATCH_PED_M + 0.1, false)]), None, "too far");
        assert_eq!(life_match(&kill, &[]), None);
        // Cars: a wreck needs a car still running, a blast one not yet blown up.
        let wreck = LifeEvent { kind: life::WRECKED, model: 0xCA, ..kill };
        let blast = LifeEvent { kind: life::EXPLODED, ..wreck };
        let cars = [vehicle(6, 1.0, true, false), vehicle(7, 4.0, false, false)];
        assert_eq!(life_match(&wreck, &cars), Some(7));
        assert_eq!(life_match(&blast, &cars), Some(6));
        assert_eq!(life_match(&blast, &[vehicle(8, 1.0, true, true)]), None);
        assert_eq!(life_match(&wreck, &[vehicle(9, LIFE_MATCH_CAR_M + 0.5, false, false)]), None);
    }

    #[test]
    fn owner_sticky_membership_and_hysteresis_keep_incumbents_and_parked_cars_stable() {
        let mut o = TrafficBook::default();
        o.on_role(role2(RoleKind::Owner, 1));
        o.settings.cars = 2;
        o.settings.peds = 2;
        o.settings.near_m = 150.0;
        let t0 = Instant::now();
        let none: &[SeenPed] = &[];
        let me = &[[0.0, 0.0, 0.0]];

        // Admit a parked car at 100 m and a moving car at 110 m (both inside keep_m = 140 m).
        let parked = SeenCar { flags: tflag::PARKED, ..seen_car(0xA1, 100.0, None) };
        let moving = seen_car(0xA2, 110.0, None);
        let (set0, _) = o.build_report(&[parked, moving], Some(none), me, t0);
        assert_eq!(set0.len(), 2);
        let (k_parked, k_moving) = (set0[0].id, set0[1].id);

        // Passing newcomer at 50 m arrives after 2 s (< 6 s dwell): neither incumbent evicted!
        let passer = seen_car(0xA3, 50.0, None);
        let (set1, _) = o.build_report(&[parked, moving, passer], Some(none), me, t0 + ms(2_000));
        assert_eq!(set1.iter().map(|c| c.id).collect::<Vec<_>>(), vec![k_parked, k_moving], "dwell protects both");
        assert_eq!(o.owner_evictions, 0);

        // build_update must ONLY emit updates for cars in the active sticky set (never passer 0xA3).
        let passer_moved = seen_car(0xA3, 45.0, None);
        assert!(o.build_update(&[parked, moving, passer_moved], me, t0 + ms(2_050)).is_empty(), "unshared newcomer is not sent in Partial");

        // After dwell (7 s): newcomer at 50 m still cannot beat moving car at 110 m inside keep_m (needs 70 m margin).
        let (set2, _) = o.build_report(&[parked, moving, passer], Some(none), me, t0 + ms(7_000));
        assert_eq!(set2.iter().map(|c| c.id).collect::<Vec<_>>(), vec![k_parked, k_moving], "keep_m doubles margin");

        // Newcomer drives right next to the player at 25 m (25 + 70 = 95 < 110):
        // evicts moving car at 110 m, while parked car at 100 m (margin 70 + 25 = 95) STAYS!
        let close = seen_car(0xA3, 25.0, None);
        let (set3, _) = o.build_report(&[parked, moving, close], Some(none), me, t0 + ms(7_100));
        assert!(set3.iter().any(|c| c.id == k_parked), "parked car stays stable");
        assert!(!set3.iter().any(|c| c.id == k_moving), "moving car evicted when clearly beaten");
        assert_eq!(o.owner_evictions, 1);

        // Outside keep_m (140 m): moving car at 200 m and parked car at 205 m.
        let mut o2 = TrafficBook::default();
        o2.on_role(role2(RoleKind::Owner, 1));
        o2.settings.cars = 2;
        let far_mov = seen_car(0xB1, 200.0, None);
        let far_park = SeenCar { flags: tflag::PARKED, ..seen_car(0xB2, 205.0, None) };
        let (s0, _) = o2.build_report(&[far_mov, far_park], Some(none), me, t0);
        let (km, kp) = (s0[0].id, s0[1].id);
        // Newcomer at 170 m (only 30 m closer than 200 m < 35 m margin) -> stays!
        let (s1, _) = o2.build_report(&[far_mov, far_park, seen_car(0xB3, 170.0, None)], Some(none), me, t0 + ms(7_000));
        assert_eq!(s1.iter().map(|c| c.id).collect::<Vec<_>>(), vec![km, kp]);
        // Newcomer at 130 m beats both -> moving car (200 m) evicted before parked car (205 m)!
        let (s2, _) = o2.build_report(&[far_mov, far_park, seen_car(0xB3, 130.0, None)], Some(none), me, t0 + ms(7_100));
        assert!(s2.iter().any(|c| c.id == kp) && !s2.iter().any(|c| c.id == km), "moving evicted before parked");

        // Owner key grace: car drops out of scan for 2 s and comes back -> SAME owner key!
        let (before, _) = o2.build_report(&[far_park], Some(none), me, t0 + ms(8_000));
        assert_eq!(before[0].id, kp);
        let _ = o2.build_report(&[], Some(none), me, t0 + ms(9_000));
        let (back, _) = o2.build_report(&[far_park], Some(none), me, t0 + ms(10_500));
        assert_eq!(back[0].id, kp, "same key reused within key_grace_ms");
        // After key_grace_ms (6 s), a returning car gets a fresh key.
        let _ = o2.build_report(&[], Some(none), me, t0 + ms(17_000));
        let (fresh, _) = o2.build_report(&[far_park], Some(none), me, t0 + ms(17_100));
        assert_ne!(fresh[0].id, kp, "past key_grace_ms allocates a new key");

        // Pedestrian sticky hysteresis + dwell.
        let p1 = SeenPed { entity: 0xC1, model: 1, pos: [40.0, 0.0, 0.0], heading: 0.0, vel: [0.0; 2], flags: 0, status: Default::default() };
        let p2 = SeenPed { entity: 0xC2, model: 1, pos: [60.0, 0.0, 0.0], heading: 0.0, vel: [0.0; 2], flags: 0, status: Default::default() };
        let p3 = SeenPed { entity: 0xC3, model: 1, pos: [45.0, 0.0, 0.0], heading: 0.0, vel: [0.0; 2], flags: 0, status: Default::default() };
        let (_, ps0) = o.build_report(&[], Some(&[p1, p2]), me, t0);
        let ids0: Vec<u16> = ps0.unwrap().iter().map(|p| p.id).collect();
        // Newcomer at 45 m is only 15 m closer than p2 at 60 m (< ped_hyst_m = 20 m): p2 stays!
        let (_, ps1) = o.build_report(&[], Some(&[p1, p2, p3]), me, t0 + ms(5_000));
        assert_eq!(ps1.unwrap().iter().map(|p| p.id).collect::<Vec<_>>(), ids0);
        // Newcomer at 35 m is 25 m closer (> 20 m) after dwell -> replaces p2!
        let p3_near = SeenPed { pos: [35.0, 0.0, 0.0], ..p3 };
        let (_, ps2) = o.build_report(&[], Some(&[p1, p2, p3_near]), me, t0 + ms(5_100));
        let ids2: Vec<u16> = ps2.unwrap().iter().map(|p| p.id).collect();
        assert!(ids2.contains(&ids0[0]) && !ids2.contains(&ids0[1]));

        // rank_for_group_sticky keeps incumbents within margin and outputs nearest-first.
        let mut group = vec![(1u64, [100.0, 0.0, 0.0]), (2, [85.0, 0.0, 0.0]), (3, [20.0, 0.0, 0.0])];
        rank_for_group_sticky(&mut group, |x| x.0, |x| x.1, &[1], me, 320.0, 30.0, 2);
        assert_eq!(group.iter().map(|x| x.0).collect::<Vec<_>>(), vec![3, 1], "incumbent 1 kept over 2 within 30 m margin, sorted nearest-first");

        // Follower leaving grace keeps drawing smoothly and counts rescues.
        let mut f = TrafficBook::default();
        f.on_role(role2(RoleKind::Follower, 2));
        f.on_msg(&msg(2, 1, vec![tc(10, 5.0, 0)], None), 0.0, None);
        f.bind_car(10, 0x10A, 0xA000);
        f.on_msg(&msg(2, 2, vec![], None), 100.0, None);
        assert_eq!(f.cars_left, 1);
        let (draws, _) = f.draws(150.0, t0);
        assert_eq!(draws.len(), 1, "leaving copy still drawn smoothly during grace");
        f.on_msg(&msg(2, 3, vec![tc(10, 6.0, 0)], None), 500.0, None);
        assert_eq!(f.cars_rescued, 1);
    }

    #[test]
    fn looks_gating_sends_police_and_non_default_only_never_in_partial() {
        let look_a = police_look();
        let look_b = TrafficLook::new(0x1111, 0x9999, &[(1, 0xDD)]);
        let empty_look = TrafficLook::new(0, 0, &[]);
        let mut o = TrafficBook::default();
        o.on_role(role2(RoleKind::Owner, 1));
        let t0 = Instant::now();
        let none: &[SeenPed] = &[];
        let me = &[[0.0; 3]];

        let cop = SeenCar { flags: tflag::LAW, siren: 1, look: Some(look_a), ..seen_car(0xE1, 5.0, None) };
        let ems = SeenCar { flags: 0, siren: 2, look: Some(look_a), ..seen_car(0xE2, 10.0, None) };
        let stock_civ = SeenCar { model: 0x777, look: Some(look_a), ..seen_car(0xE3, 15.0, None) };
        let custom_civ = SeenCar { model: 0x888, look: Some(look_b), ..seen_car(0xE4, 20.0, None) };
        let default_civ = SeenCar { model: 0x888, look: Some(look_a), ..seen_car(0xE5, 25.0, None) };
        let empty_cop = SeenCar { flags: tflag::LAW, look: Some(empty_look), ..seen_car(0xE6, 30.0, None) };

        // Register model 0x888's default look as `look_a`.
        o.register_model_default_look(0x888, &look_a);

        let (cars, _) = o.build_report(&[cop, ems, stock_civ, custom_civ, default_civ, empty_cop], Some(none), me, t0);
        // Police and siren cars carry looks + HAS_LOOK.
        assert_eq!((cars[0].look, cars[0].flags & tflag::HAS_LOOK), (Some(look_a), tflag::HAS_LOOK));
        assert_eq!((cars[1].look, cars[1].flags & tflag::HAS_LOOK), (Some(look_a), tflag::HAS_LOOK));
        // Ordinary car without known default: stripped (no 201 B bloat, no HAS_LOOK spawn stall).
        assert_eq!((cars[2].look, cars[2].flags & tflag::HAS_LOOK), (None, 0));
        // Ordinary car differing from registered model default: carries its look!
        assert_eq!((cars[3].look, cars[3].flags & tflag::HAS_LOOK), (Some(look_b), tflag::HAS_LOOK));
        // Ordinary car matching registered model default: stripped!
        assert_eq!((cars[4].look, cars[4].flags & tflag::HAS_LOOK), (None, 0));
        // Empty look is never sent even on police.
        assert_eq!((cars[5].look, cars[5].flags & tflag::HAS_LOOK), (None, 0));

        // Partial updates NEVER carry looks even when a car moves.
        let cop_moved = SeenCar { pos: [6.0, 0.0, 0.0], ..cop };
        let upd = o.build_update(&[cop_moved, custom_civ], me, t0 + ms(50));
        assert_eq!(upd.len(), 1);
        assert!(upd[0].look.is_none() && upd[0].flags & tflag::HAS_LOOK != 0);

        // Non-police look refreshes slowly (NON_LAW_LOOK_EVERY_MS + stagger), not at 2 s.
        let _ = o.build_report(&[custom_civ], Some(none), me, t0 + ms(100)); // 2nd initial send
        let (at_2s, _) = o.build_report(&[custom_civ], Some(none), me, t0 + ms(2_500));
        assert!(at_2s[0].look.is_none(), "non-police does not resend at 2 s");
        let (at_18s, _) = o.build_report(&[custom_civ], Some(none), me, t0 + ms(18_000));
        assert_eq!(at_18s[0].look, Some(look_b), "non-police refreshes after NON_LAW_LOOK_EVERY_MS");

        // PoliceOnly policy skips even non-default civilian cars, keeps police + dispatch.
        o.sticky.look_policy = LookPolicy::PoliceOnly;
        let (only_cop, _) = o.build_report(&[cop, custom_civ], Some(none), me, t0 + ms(25_000));
        assert_eq!(only_cop[0].flags & tflag::HAS_LOOK, tflag::HAS_LOOK);
        assert_eq!((only_cop[1].look, only_cop[1].flags & tflag::HAS_LOOK), (None, 0));
        // Dispatched car ALWAYS gets its look even without tflag::LAW.
        let disp = SeenCar { flags: 0, siren: 0, look: Some(look_a), ..seen_car(0xF9, 5.0, None) };
        let (dcars, _) = o.build_dispatch(&[disp], &[], [0.0; 3], t0 + ms(25_100)).unwrap();
        assert_eq!((dcars[0].look, dcars[0].flags & tflag::HAS_LOOK), (Some(look_a), tflag::HAS_LOOK));

        // Preset-based default registration also works.
        o.sticky.look_policy = LookPolicy::PoliceOrNonDefault;
        o.register_model_default_preset(0x999, 0x2222);
        let same_preset = SeenCar { model: 0x999, look: Some(look_a), ..seen_car(0xFA, 5.0, None) };
        let diff_preset = SeenCar { model: 0x999, look: Some(look_b), ..seen_car(0xFB, 10.0, None) };
        let (p_out, _) = o.build_report(&[same_preset, diff_preset], Some(none), me, t0 + ms(26_000));
        assert_eq!((p_out[0].look, p_out[0].flags & tflag::HAS_LOOK), (None, 0));
        assert_eq!((p_out[1].look, p_out[1].flags & tflag::HAS_LOOK), (Some(look_b), tflag::HAS_LOOK));

        // Follower spawn_wants: non-law HAS_LOOK waits only NON_LAW_LOOK_WAIT_MS (400 ms);
        // LAW HAS_LOOK still waits full LOOK_WAIT_MS (1500 ms).
        let mut f = follower(2);
        f.on_msg(&msg(2, 1, vec![tc(11, 0.0, tflag::HAS_LOOK), tc(12, 1.0, tflag::HAS_LOOK | tflag::LAW)], None), 0.0, None);
        assert!(f.spawn_wants([0.0; 3]).cars.is_empty());
        f.on_msg(&msg(2, 2, vec![tc(11, 0.0, tflag::HAS_LOOK), tc(12, 1.0, tflag::HAS_LOOK | tflag::LAW)], None), NON_LAW_LOOK_WAIT_MS, None);
        assert_eq!(f.spawn_wants([0.0; 3]).cars.iter().map(|s| s.id).collect::<Vec<_>>(), vec![11], "non-law spawns at 400 ms, police still waits");
        f.on_msg(&msg(2, 3, vec![tc(11, 0.0, tflag::HAS_LOOK), tc(12, 1.0, tflag::HAS_LOOK | tflag::LAW)], None), LOOK_WAIT_MS, None);
        assert_eq!(f.spawn_wants([0.0; 3]).cars.len(), 2);

        assert_eq!(LookPolicy::parse("police"), Some(LookPolicy::PoliceOnly));
        assert_eq!(LookPolicy::parse("all"), Some(LookPolicy::All));
        assert_eq!(LookPolicy::parse("non_default"), Some(LookPolicy::PoliceOrNonDefault));
        assert_eq!(LookPolicy::parse("bogus"), None);
    }

    #[test]
    fn ped_draw_distinguishes_dead_from_owner_and_local_ragdoll() {
        let mut f = follower(2);
        let t0 = Instant::now();
        let walking = TrafficPed { id: 1, model: 0xAA, pos: [1.0, 0.0, 0.0], heading: 0.0, vel: [0.0, 2.0], flags: tflag::LAW, status: Default::default() };
        let ragdolling = TrafficPed {
            id: 2,
            model: 0xBB,
            pos: [2.0, 0.0, 0.0],
            heading: 0.0,
            vel: [0.0, 10.0],
            flags: 0,
            status: TrafficPedStatus { bits: pstat::HAVE | pstat::RAGDOLL, health: 200 },
        };
        let dead = TrafficPed {
            id: 3,
            model: 0xCC,
            pos: [3.0, 0.0, 0.0],
            heading: 0.0,
            vel: [0.0, 0.0],
            flags: tflag::DEAD,
            status: TrafficPedStatus { bits: pstat::HAVE | pstat::DEAD, health: 0 },
        };
        f.on_msg(&msg(2, 1, vec![], Some(vec![walking, ragdolling, dead])), 0.0, None);
        assert!(f.bind_ped(1, 0x10001));
        assert!(f.bind_ped(2, 0x10002));
        assert!(f.bind_ped(3, 0x10003));
        let (_, draws) = f.draws(100.0, t0);
        let d1 = draws.iter().find(|d| d.id == 1).unwrap();
        assert!(!d1.dead && !d1.owner_ragdoll && !d1.local_ragdoll && !d1.hold && d1.flags == tflag::LAW);
        let d2 = draws.iter().find(|d| d.id == 2).unwrap();
        assert!(!d2.dead && d2.owner_ragdoll && !d2.local_ragdoll && d2.hold && d2.ragdoll);
        let d3 = draws.iter().find(|d| d.id == 3).unwrap();
        assert!(d3.dead && !d3.owner_ragdoll && !d3.local_ragdoll && d3.hold && d3.kill);

        // Local ragdoll observed on ped #1 sets local_ragdoll + hold without marking dead.
        f.observe(
            &[CopyReading { entity: 0x10001, pos: [1.0, 0.0, 0.0], dead: false, ragdoll: true, health: Some(1.0), ..Default::default() }],
            t0 + ms(600),
        );
        let (_, draws2) = f.draws(200.0, t0 + ms(600));
        let d1b = draws2.iter().find(|d| d.id == 1).unwrap();
        assert!(!d1b.dead && !d1b.owner_ragdoll && d1b.local_ragdoll && d1b.hold);
    }
}
