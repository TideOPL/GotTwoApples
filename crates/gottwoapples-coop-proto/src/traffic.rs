// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared traffic: players near each other see the same cars and pedestrians.
//!
//! The game only fills the streets around its own player, so the server groups players: the first
//! player in an area *owns* its traffic, and players who come within [`ENTER_M`] of the group
//! *follow* that owner (released at [`LEAVE_M`], so roles do not flicker). A follower hides its own
//! traffic and shows copies of the owner's, which the owner reports ([`TrafficReport`]) and the
//! server passes on ([`TrafficMsg`]) with ids of its own. [`TrafficRole`] tells every player what it
//! is. Only clients that put a [`crate::ext::TAG_TRAFFIC`] record in their `STATE` are sent these
//! packets: older builds count unknown packets against the connection.
//!
//! Records are written as `[len u8][fields]` and read field by field, so a record can grow at its
//! end without breaking builds that know fewer fields.
//!
//! # Round 2 (still protocol v2)
//!
//! Clients whose capability record has [`cap::ROUND2`] (every build from this one on) know more:
//!
//! - **Sets in parts** ([`ListKind::Part`]): an owner's whole traffic no longer has to fit one
//!   packet (up to [`MAX_CARS_SET`] cars and [`MAX_PEDS_SET`] pedestrians). The parts of one set
//!   share its seq; the set is the union of its parts, and only a *complete* set says that an
//!   entity missing from it is gone (a lost part never removes anything).
//! - **Updates** ([`ListKind::Partial`]): entries only, nothing removed. Owners send the cars near
//!   their group this way between two sets, so near cars move 20 times a second.
//! - **Status tails** on records ([`TrafficCarStatus`], [`TrafficPedStatus`]): wrecked, exploded,
//!   part health; dead, knocked over, health. Written only when there is something to say, and
//!   skipped by older readers as record growth.
//! - **Hits** ([`TrafficHits`], packet 12): a follower that damages, kills or blows up a copy says
//!   so; the server passes it to the owner (with the owner's own key), whose game applies it to the
//!   real entity. Only sent to clients with [`cap::ROUND2`].
//!
//! Older builds in the same session keep getting single whole lists of at most [`MAX_CARS`] cars
//! and [`MAX_PEDS`] pedestrians, as before.
//!
//! # Police (still protocol v2)
//!
//! Clients whose capability record has [`cap::POLICE`] know more again (docs/research/police):
//!
//! - **Looks** ([`TrafficLook`]): a car record can end with the car's mod kit, factory preset and
//!   fitted parts, so a copy gets the owner's variant (a police car's agency livery, light bar...)
//!   instead of its model's default preset. Owners send a car's look when it is new or changed and
//!   every [`LOOK_EVERY_MS`] after; the server keeps the last one and passes it to each player when
//!   that player has not had this version of it in the last [`LOOK_EVERY_MS`]. Builds that do not
//!   know police never get looks. [`tflag::HAS_LOOK`] on every record of a car with a look tells a
//!   follower to wait a moment for it before spawning the copy.
//! - **Sirens** ([`TrafficCar::siren`]): the emergency light and siren state 0..=5 (door-lock
//!   component byte +0x60, bits 3-5), in every record where it is not 0.
//! - **Dispatched units** ([`crate::PKT_DISPATCH_REPORT`], [`crate::PKT_DISPATCH`]): the cops each
//!   player's own wanted level brought are that player's, never traffic. Every player reports
//!   them (sets in parts, flagged [`tflag::DISPATCHED`]), whoever owns the traffic, and the server
//!   passes them to the sharing players within [`DISPATCH_RANGE_M`]. Hits on their copies go to
//!   the player they belong to.

use super::{MAX_COORD, R, W, finite3};

/// A player comes within this of a group member: joins the group.
pub const ENTER_M: f32 = 80.0;
/// A follower further than this from every other member leaves the group.
pub const LEAVE_M: f32 = 120.0;
/// Cars in one whole list (the only kind builds before round 2 know), nearest to the group first.
pub const MAX_CARS: usize = 16;
/// Pedestrians in one whole list.
pub const MAX_PEDS: usize = 12;
/// How often whole lists go to builds before round 2 (per second): cars, pedestrians.
pub const CAR_HZ: u32 = 10;
pub const PED_HZ: u32 = 5;
/// The most cars and pedestrians a set in parts may hold (configured caps are clamped to these).
pub const MAX_CARS_SET: usize = 64;
pub const MAX_PEDS_SET: usize = 48;
/// Default caps of a set: cars and pedestrians an owner shares, nearest to its group first.
pub const DEFAULT_CARS: usize = 48;
pub const DEFAULT_PEDS: usize = 24;
/// Hits in one [`TrafficHits`] packet at most.
pub const MAX_HITS: usize = 32;
/// Parts in one [`TrafficLook`] at most (a record holds 255 bytes: 46 + 4 + 1 + 9 + 24 × 8).
pub const MAX_LOOK_PARTS: usize = 24;
/// Owners send a police/emergency car's look again this often (ms), besides when it is new or changes.
pub const LOOK_EVERY_MS: u64 = 2000;
/// Non-police cars that carry a look refresh much less often (ms) so 32 ambient cars never spike
/// bandwidth in lockstep.
pub const NON_LAW_LOOK_EVERY_MS: u64 = 15_000;
/// The highest siren state ([`TrafficCar::siren`]).
pub const MAX_SIREN: u8 = 5;
/// Dispatched units one player may report: cars and people.
pub const MAX_DISPATCH_CARS: usize = 16;
pub const MAX_DISPATCH_PEDS: usize = 24;
/// A player's dispatched units are passed to the sharing players this near that player (m).
pub const DISPATCH_RANGE_M: f32 = 400.0;

/// Flags of a shared car or pedestrian.
pub mod tflag {
    /// A parked car (no driver, not moving on its own).
    pub const PARKED: u8 = 1 << 0;
    /// In a report: the key is the id the server gave this entity when it was someone else's
    /// (a copy this owner took over when it became owner), so the server keeps that id.
    pub const ADOPTED: u8 = 1 << 1;
    /// A car with someone at the wheel (the copy gets a driver).
    pub const HAS_DRIVER: u8 = 1 << 2;
    /// A wrecked car or a dead pedestrian.
    pub const DEAD: u8 = 1 << 3;
    /// Headlights on.
    pub const LIGHTS: u8 = 1 << 4;
    /// Police: the owner's game says it is a law enforcement car, or a cop.
    pub const LAW: u8 = 1 << 5;
    /// Sent by the wanted system of the player it belongs to (a dispatch list).
    pub const DISPATCHED: u8 = 1 << 6;
    /// A car with a [`crate::TrafficLook`]: the look rides on this record or comes soon.
    pub const HAS_LOOK: u8 = 1 << 7;
}

/// Capability bits of the [`crate::ext::TAG_TRAFFIC`] record.
pub mod cap {
    /// The player's "Share Traffic" setting.
    pub const SHARING: u8 = 1 << 0;
    /// Knows round 2: sets in parts, updates, status tails and hits.
    pub const ROUND2: u8 = 1 << 1;
    /// Knows police: looks and sirens on car records, dispatch reports and lists.
    pub const POLICE: u8 = 1 << 2;
}

/// A car's look ([`TrafficCar::look`]): its mod kit, factory preset and fitted parts as
/// `(slot, item)` pairs, paint and livery first. A copy gets the preset first, then the parts it
/// lacks, then loses the others (the looks of players' cars work the same way).
///
/// Wire: kit u32, preset u32, count u8 (low 7 bits: the parts that follow, at most
/// [`MAX_LOOK_PARTS`]; bit 7: the car had more and the list was cut), then the parts (slot u32,
/// item u32 each).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrafficLook {
    pub kit: u32,
    /// 0 = no preset.
    pub preset: u32,
    parts: [(u32, u32); MAX_LOOK_PARTS],
    n: u8,
    /// The car had more parts than fit: the list is not every part (nothing is taken off a copy).
    pub cut: bool,
}

impl TrafficLook {
    const HEAD: usize = 9;

    /// A look from what was read: the first [`MAX_LOOK_PARTS`] parts are kept (callers put the
    /// colours first), `cut` set when there were more.
    pub fn new(kit: u32, preset: u32, parts: &[(u32, u32)]) -> Self {
        let mut l = Self { kit, preset, parts: [(0, 0); MAX_LOOK_PARTS], n: 0, cut: parts.len() > MAX_LOOK_PARTS };
        for (dst, src) in l.parts.iter_mut().zip(parts) {
            *dst = *src;
        }
        l.n = parts.len().min(MAX_LOOK_PARTS) as u8;
        l
    }

    pub fn parts(&self) -> &[(u32, u32)] {
        &self.parts[..usize::from(self.n)]
    }

    /// True when the look carries no kit, preset, or fitted parts.
    pub fn is_empty(&self) -> bool {
        self.kit == 0 && self.preset == 0 && self.n == 0 && !self.cut
    }

    /// Changes whenever anything in the look changes (never 0).
    pub fn version(&self) -> u32 {
        crate::looks_version(
            [(u64::from(self.kit) << 32) | u64::from(self.preset), u64::from(self.cut)]
                .into_iter()
                .chain(self.parts().iter().map(|&(s, i)| (u64::from(s) << 32) | u64::from(i))),
        )
    }

    fn wire_len(&self) -> usize {
        Self::HEAD + 8 * usize::from(self.n)
    }

    fn write(&self, w: &mut W) {
        w.u32(self.kit).u32(self.preset).u8(self.n | if self.cut { 0x80 } else { 0 });
        for &(s, i) in self.parts() {
            w.u32(s).u32(i);
        }
    }

    fn read(r: &mut R) -> Option<Self> {
        let (kit, preset, count) = (r.u32()?, r.u32()?, r.u8()?);
        let n = usize::from(count & 0x7F);
        if n > MAX_LOOK_PARTS {
            return None;
        }
        let mut parts = [(0u32, 0u32); MAX_LOOK_PARTS];
        for p in parts.iter_mut().take(n) {
            *p = (r.u32()?, r.u32()?);
        }
        Some(Self { kit, preset, parts, n: n as u8, cut: count & 0x80 != 0 })
    }
}

/// [`TrafficCarStatus::bits`].
pub mod cstat {
    /// Engine, body and petrol tank health were read.
    pub const HAVE: u8 = 1 << 0;
    /// Wrecked (destroyed: it will not drive again).
    pub const WRECKED: u8 = 1 << 1;
    /// Burning.
    pub const ON_FIRE: u8 = 1 << 2;
    /// It blew up lately (set for a few seconds after it did, so a lost list does not lose it).
    pub const EXPLODED: u8 = 1 << 3;
}

/// [`TrafficPedStatus::bits`].
pub mod pstat {
    /// Health was read.
    pub const HAVE: u8 = 1 << 0;
    pub const DEAD: u8 = 1 << 1;
    /// Knocked over, flopping about.
    pub const RAGDOLL: u8 = 1 << 2;
}

/// What a shared car's owner game says about its state (4 bytes at the end of its record, only
/// when [`TrafficCarStatus::bits`] is not 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrafficCarStatus {
    /// [`cstat`] bits.
    pub bits: u8,
    /// Engine, body and petrol tank health, 0..=255 for 0..=1 (when [`cstat::HAVE`]).
    pub engine: u8,
    pub body: u8,
    pub petrol: u8,
}

impl Default for TrafficCarStatus {
    fn default() -> Self {
        Self { bits: 0, engine: 255, body: 255, petrol: 255 }
    }
}

impl TrafficCarStatus {
    pub fn has(&self, bit: u8) -> bool {
        self.bits & bit != 0
    }

    /// Engine, body and petrol tank health (0..=1).
    pub fn parts(&self) -> [f32; 3] {
        [self.engine, self.body, self.petrol].map(crate::health_from_u8)
    }
}

/// What a shared pedestrian's owner game says about them (2 bytes at the end of their record,
/// only when [`TrafficPedStatus::bits`] is not 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrafficPedStatus {
    /// [`pstat`] bits.
    pub bits: u8,
    /// Health as a share of their maximum, 0..=255 (when [`pstat::HAVE`]).
    pub health: u8,
}

impl Default for TrafficPedStatus {
    fn default() -> Self {
        Self { bits: 0, health: 255 }
    }
}

impl TrafficPedStatus {
    pub fn has(&self, bit: u8) -> bool {
        self.bits & bit != 0
    }
}

/// A shared car (46 bytes after its length byte, 50 with a status; with police, 51 with a siren
/// state and 60 + 8 per part with a look).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrafficCar {
    /// In a report, the owner's own key for it; from the server, the server's id.
    pub id: u16,
    pub model: u64,
    pub pos: [f32; 3],
    /// Rotation quaternion (x, y, z, w), sent as 4 × i16.
    pub rot: [f32; 4],
    /// Velocity, sent in centimetres per second (±327 m/s).
    pub vel: [f32; 3],
    /// Steering, ±1 × 127.
    pub steering: i8,
    /// [`tflag`] bits.
    pub flags: u8,
    /// The model of the person at its wheel (0 = nobody, or not read): followers put one like
    /// them there.
    pub driver_model: u64,
    /// Round 2: what its game says about its state (default: nothing read).
    pub status: TrafficCarStatus,
    /// Police: the emergency light and siren state, 0 (off) ..= [`MAX_SIREN`].
    pub siren: u8,
    /// Police: how it looks (only on some records: see the module docs).
    pub look: Option<TrafficLook>,
}

impl Default for TrafficCar {
    fn default() -> Self {
        Self {
            id: 0,
            model: 0,
            pos: [0.0; 3],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0; 3],
            steering: 0,
            flags: 0,
            driver_model: 0,
            status: TrafficCarStatus::default(),
            siren: 0,
            look: None,
        }
    }
}

/// A shared pedestrian (29 bytes after its length byte, 31 with a status).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrafficPed {
    pub id: u16,
    pub model: u64,
    pub pos: [f32; 3],
    /// Degrees, -180..180 (sent × 100).
    pub heading: f32,
    /// Horizontal velocity, sent in centimetres per second.
    pub vel: [f32; 2],
    pub flags: u8,
    /// Round 2: what their game says about them (default: nothing read).
    pub status: TrafficPedStatus,
}

const CAR_LEN: u8 = 46;
const CAR_STATUS_LEN: u8 = 4;
const PED_LEN: u8 = 29;
const PED_STATUS_LEN: u8 = 2;

fn q16(v: f32, scale: f32) -> u16 {
    if v.is_finite() { (v * scale).round().clamp(-32767.0, 32767.0) as i16 as u16 } else { 0 }
}

fn uq16(v: u16, scale: f32) -> f32 {
    f32::from(v as i16) / scale
}

/// A heading in degrees wrapped into -180..180.
pub fn wrap_heading(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let h = (deg + 180.0).rem_euclid(360.0) - 180.0;
    if h >= 180.0 { h - 360.0 } else { h }
}

impl TrafficCar {
    /// Whether this car is a police / emergency vehicle (`LAW`, `DISPATCHED`, or active siren).
    pub fn is_emergency(&self) -> bool {
        self.flags & (tflag::LAW | tflag::DISPATCHED) != 0 || self.siren != 0
    }

    /// The tails this record carries: 0 none, 1 the status, 2 and the siren, 3 and the look.
    fn tails(&self) -> u8 {
        if self.look.is_some() {
            3
        } else if self.siren != 0 {
            2
        } else {
            u8::from(self.status.bits != 0)
        }
    }

    /// Bytes after the length byte.
    fn body_len(&self) -> usize {
        let t = self.tails();
        usize::from(CAR_LEN)
            + if t >= 1 { usize::from(CAR_STATUS_LEN) } else { 0 }
            + if t >= 2 { 1 } else { 0 }
            + self.look.as_ref().map_or(0, TrafficLook::wire_len)
    }

    /// Bytes this record takes in a list (its length byte included).
    pub fn wire_len(&self) -> usize {
        1 + self.body_len()
    }

    pub(crate) fn write(&self, w: &mut W) {
        let t = self.tails();
        w.u8(self.body_len() as u8).u16(self.id).u64(self.model).f32s(&self.pos);
        for v in self.rot {
            w.u16(q16(v, 32767.0));
        }
        for v in self.vel {
            w.u16(q16(v, 100.0));
        }
        w.u8(self.steering as u8).u8(self.flags).u64(self.driver_model);
        if t >= 1 {
            let s = self.status;
            w.u8(s.bits).u8(s.engine).u8(s.body).u8(s.petrol);
        }
        if t >= 2 {
            w.u8(self.siren.min(MAX_SIREN));
        }
        if let Some(l) = &self.look {
            l.write(w);
        }
    }

    pub(crate) fn read(r: &mut R) -> Option<Self> {
        let len = usize::from(r.u8()?);
        let start = r.1;
        if len < usize::from(CAR_LEN) {
            return None;
        }
        let mut c = Self { id: r.u16()?, model: r.u64()?, pos: r.f32s()?, ..Self::default() };
        let mut rot = [0.0f32; 4];
        for v in &mut rot {
            *v = uq16(r.u16()?, 32767.0);
        }
        for v in &mut c.vel {
            *v = uq16(r.u16()?, 100.0);
        }
        c.steering = r.u8()? as i8;
        c.flags = r.u8()?;
        c.driver_model = r.u64()?;
        if len >= usize::from(CAR_LEN + CAR_STATUS_LEN) {
            c.status = TrafficCarStatus { bits: r.u8()?, engine: r.u8()?, body: r.u8()?, petrol: r.u8()? };
        }
        let at_siren = usize::from(CAR_LEN + CAR_STATUS_LEN);
        if len > at_siren {
            let s = r.u8()?;
            c.siren = if s <= MAX_SIREN { s } else { 0 };
        }
        if len >= at_siren + 1 + TrafficLook::HEAD {
            let l = TrafficLook::read(r)?;
            if r.1 > start + len {
                return None;
            }
            c.look = Some(l);
        }
        r.slice((start + len).checked_sub(r.1)?)?;
        let n = rot.iter().map(|v| v * v).sum::<f32>().sqrt();
        if !finite3(&c.pos, MAX_COORD) || !(0.5..1.5).contains(&n) {
            return None;
        }
        c.rot = rot.map(|v| v / n);
        Some(c)
    }
}

impl TrafficPed {
    /// Bytes this record takes in a list (its length byte included).
    pub fn wire_len(&self) -> usize {
        1 + usize::from(PED_LEN) + if self.status.bits != 0 { usize::from(PED_STATUS_LEN) } else { 0 }
    }

    pub(crate) fn write(&self, w: &mut W) {
        let with_status = self.status.bits != 0;
        w.u8(PED_LEN + if with_status { PED_STATUS_LEN } else { 0 }).u16(self.id).u64(self.model).f32s(&self.pos);
        w.u16(q16(wrap_heading(self.heading), 100.0));
        w.u16(q16(self.vel[0], 100.0)).u16(q16(self.vel[1], 100.0)).u8(self.flags);
        if with_status {
            w.u8(self.status.bits).u8(self.status.health);
        }
    }

    pub(crate) fn read(r: &mut R) -> Option<Self> {
        let len = usize::from(r.u8()?);
        let start = r.1;
        if len < usize::from(PED_LEN) {
            return None;
        }
        let mut p = Self {
            id: r.u16()?,
            model: r.u64()?,
            pos: r.f32s()?,
            heading: uq16(r.u16()?, 100.0),
            vel: [uq16(r.u16()?, 100.0), uq16(r.u16()?, 100.0)],
            flags: r.u8()?,
            status: TrafficPedStatus::default(),
        };
        if len >= usize::from(PED_LEN + PED_STATUS_LEN) {
            p.status = TrafficPedStatus { bits: r.u8()?, health: r.u8()? };
        }
        r.slice(start + len - r.1)?;
        finite3(&p.pos, MAX_COORD).then_some(p)
    }
}

/// What a list packet is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListKind {
    /// The whole set in one packet (the only kind builds before round 2 know): what it lacks is
    /// gone (the pedestrians only when it has a pedestrian list).
    #[default]
    Whole,
    /// Round 2: part `part` (0-based) of the `parts` packets of the set with this seq. The set is
    /// the union of its parts; only a complete set removes what it lacks.
    Part { part: u8, parts: u8 },
    /// Round 2: entries to update, nothing removed.
    Partial,
}

/// Lists flags byte.
mod lflag {
    pub const PEDS: u8 = 1 << 0;
    pub const PARTIAL: u8 = 1 << 1;
    pub const SPLIT: u8 = 1 << 2;
}

/// client → server: what an owner's game shows near its group. A whole list or set says what
/// exists (an entity missing from it is gone); updates only move what they carry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrafficReport {
    pub session: u32,
    pub seq: u16,
    pub kind: ListKind,
    pub cars: Vec<TrafficCar>,
    /// `None` when this report carries no pedestrian list (the last one still holds).
    pub peds: Option<Vec<TrafficPed>>,
}

/// server → client: the owner's traffic, for a follower.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrafficMsg {
    /// The server clock, as in snapshots.
    pub server_time: u32,
    /// The player whose traffic this is.
    pub owner: u16,
    /// The seq of this set (whole lists: the owner's report seq); drop a set older than the last
    /// one used.
    pub seq: u16,
    pub kind: ListKind,
    pub cars: Vec<TrafficCar>,
    /// `None` when this message carries no pedestrian list.
    pub peds: Option<Vec<TrafficPed>>,
}

/// What a player is in traffic sharing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RoleKind {
    /// Not sharing: keeps its own traffic, nobody else's.
    #[default]
    Solo = 0,
    /// Its game's traffic is the group's: report it.
    Owner = 1,
    /// Hides its own traffic and shows the owner's.
    Follower = 2,
}

/// Optional server-side traffic stats appended to [`TrafficRole`] (flagged by bit 2 of its
/// trailing capability byte; older clients ignore trailing bytes and older servers omit it).
/// Length-prefixed on the wire so future fields can be appended without breaking v2 clients.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrafficServerStats {
    /// Server `[traffic] traffic_cars` and `traffic_peds` caps in force.
    pub cap_cars: u16,
    pub cap_peds: u16,
    /// Server `[traffic] traffic_kbps` budget per follower in force.
    pub budget_kbps: u16,
    /// Live shared cars / peds currently held for this group's owner on the server.
    pub live_cars: u16,
    pub live_peds: u16,
    /// Entities currently held in server ID grace (`dormant`) for this group's owner.
    pub dormant: u16,
    /// Cumulative server-wide traffic counters (saturating u32).
    pub grace_rescues: u32,
    pub evictions: u32,
    pub cap_drops: u32,
    /// Cumulative server byte-budget drops (for this follower, or summed across an owner's followers).
    pub budget_drops: u32,
}

const SERVER_STATS_LEN: u8 = 28;

impl TrafficServerStats {
    fn write(&self, w: &mut W) {
        w.u8(SERVER_STATS_LEN)
            .u16(self.cap_cars)
            .u16(self.cap_peds)
            .u16(self.budget_kbps)
            .u16(self.live_cars)
            .u16(self.live_peds)
            .u16(self.dormant)
            .u32(self.grace_rescues)
            .u32(self.evictions)
            .u32(self.cap_drops)
            .u32(self.budget_drops);
    }

    fn read(r: &mut R) -> Option<Self> {
        let len = usize::from(r.u8()?);
        let start = r.1;
        if len < usize::from(SERVER_STATS_LEN) {
            return None;
        }
        let s = Self {
            cap_cars: r.u16()?,
            cap_peds: r.u16()?,
            budget_kbps: r.u16()?,
            live_cars: r.u16()?,
            live_peds: r.u16()?,
            dormant: r.u16()?,
            grace_rescues: r.u32()?,
            evictions: r.u32()?,
            cap_drops: r.u32()?,
            budget_drops: r.u32()?,
        };
        r.slice((start + len).checked_sub(r.1)?)?;
        Some(s)
    }
}

/// server → client: the player's role, sent when it changes and twice a second.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrafficRole {
    pub role: RoleKind,
    /// The group's owner (the player itself when it owns; 0 when solo).
    pub owner: u16,
    /// The other players in the group.
    pub members: Vec<u16>,
    /// For an owner: its traffic cars that a player took (its key, the vehicle id it is now). The
    /// owner turns its car into the copy of that vehicle. Repeated for a few seconds.
    pub taken: Vec<(u16, u16)>,
    /// The server knows round 2 (a trailing byte older builds skip): only then may this client
    /// report sets in parts and updates, and send hits.
    pub round2: bool,
    /// The server knows police (bit 1 of that byte): only then may this client send dispatch
    /// reports and looks.
    pub police: bool,
    /// Optional server traffic caps and counters (bit 2 of that byte; None from older servers).
    pub server_stats: Option<TrafficServerStats>,
}

impl TrafficRole {
    /// True when the role assignment itself (everything except live [`TrafficRole::server_stats`])
    /// matches `other`, so changing counters do not trigger immediate extra role packets.
    pub fn same_assignment(&self, other: &Self) -> bool {
        self.role == other.role
            && self.owner == other.owner
            && self.members == other.members
            && self.taken == other.taken
            && self.round2 == other.round2
            && self.police == other.police
    }
}

/// Bytes of the lists header: flags, part and parts, car count, pedestrian count.
const LISTS_HEAD: usize = 5;

/// Writes a whole list (builds before round 2 read only this): at most [`MAX_CARS`] cars and
/// [`MAX_PEDS`] pedestrians (callers sort nearest first), and only as many as fit `room` bytes, so
/// it always fits a packet.
pub(crate) fn write_lists(w: &mut W, cars: &[TrafficCar], peds: Option<&[TrafficPed]>, room: usize) {
    let mut left = room.saturating_sub(LISTS_HEAD);
    let take_cars = fit_count(cars.iter().take(MAX_CARS).map(TrafficCar::wire_len), &mut left);
    let take_peds = peds.map_or(0, |p| fit_count(p.iter().take(MAX_PEDS).map(TrafficPed::wire_len), &mut left));
    w.u8(if peds.is_some() { lflag::PEDS } else { 0 });
    w.u8(take_cars as u8);
    for c in &cars[..take_cars] {
        c.write(w);
    }
    if let Some(peds) = peds {
        w.u8(take_peds as u8);
        for p in &peds[..take_peds] {
            p.write(w);
        }
    }
}

/// How many of the leading lengths fit in `left` bytes (taken off it).
fn fit_count(lens: impl Iterator<Item = usize>, left: &mut usize) -> usize {
    let mut n = 0;
    for l in lens {
        if l > *left || n == 255 {
            break;
        }
        *left -= l;
        n += 1;
    }
    n
}

/// Writes the lists of a round 2 packet (any [`ListKind`]): only as many entries as fit `room`
/// bytes, cars first (callers split sets with [`split_set`], so nothing is left out of them).
pub(crate) fn write_lists_v2(w: &mut W, kind: ListKind, cars: &[TrafficCar], peds: Option<&[TrafficPed]>, room: usize) {
    let mut left = room.saturating_sub(LISTS_HEAD);
    let cars = &cars[..fit_count(cars.iter().map(TrafficCar::wire_len), &mut left)];
    let peds = peds.map(|p| &p[..fit_count(p.iter().map(TrafficPed::wire_len), &mut left)]);
    let mut flags = if peds.is_some() { lflag::PEDS } else { 0 };
    match kind {
        ListKind::Whole => {}
        ListKind::Part { .. } => flags |= lflag::SPLIT,
        ListKind::Partial => flags |= lflag::PARTIAL,
    }
    w.u8(flags);
    if let ListKind::Part { part, parts } = kind {
        w.u8(part).u8(parts);
    }
    w.u8(cars.len() as u8);
    for c in cars {
        c.write(w);
    }
    if let Some(peds) = peds {
        w.u8(peds.len() as u8);
        for p in peds {
            p.write(w);
        }
    }
}

pub(crate) type Lists = (ListKind, Vec<TrafficCar>, Option<Vec<TrafficPed>>);

pub(crate) fn read_lists(r: &mut R) -> Option<Lists> {
    let flags = r.u8()?;
    let kind = if flags & lflag::SPLIT != 0 {
        let (part, parts) = (r.u8()?, r.u8()?);
        if parts == 0 || part >= parts {
            return None;
        }
        ListKind::Part { part, parts }
    } else if flags & lflag::PARTIAL != 0 {
        ListKind::Partial
    } else {
        ListKind::Whole
    };
    let n = usize::from(r.u8()?);
    let mut cars = Vec::with_capacity(n);
    for _ in 0..n {
        cars.push(TrafficCar::read(r)?);
    }
    let peds = if flags & lflag::PEDS != 0 {
        let n = usize::from(r.u8()?);
        let mut peds = Vec::with_capacity(n);
        for _ in 0..n {
            peds.push(TrafficPed::read(r)?);
        }
        Some(peds)
    } else {
        None
    };
    Some((kind, cars, peds))
}

/// One part of a set: its cars, and its pedestrians when the set has a pedestrian list.
pub type SetPart = (Vec<TrafficCar>, Option<Vec<TrafficPed>>);

/// Splits a set into parts that each fit a packet whose fixed fields (header, session or time,
/// seq...) take `head` bytes. Cars first, then pedestrians; at least one part (an empty set is one
/// empty part), at most 255. When the set has pedestrians, every part carries a pedestrian list
/// (maybe empty), so each part says the set has one.
pub fn split_set(cars: &[TrafficCar], peds: Option<&[TrafficPed]>, head: usize) -> Vec<SetPart> {
    let room = crate::COOP_MAX_PACKET.saturating_sub(head + LISTS_HEAD);
    let mut parts: Vec<SetPart> = Vec::new();
    let mut cur: SetPart = (Vec::new(), peds.map(|_| Vec::new()));
    let mut used = 0usize;
    let push = |parts: &mut Vec<SetPart>, cur: &mut SetPart, used: &mut usize, len: usize| {
        if *used + len > room || cur.0.len() == 255 || cur.1.as_ref().is_some_and(|p| p.len() == 255) {
            parts.push(std::mem::replace(cur, (Vec::new(), peds.map(|_| Vec::new()))));
            *used = 0;
        }
        *used += len;
    };
    for c in cars {
        push(&mut parts, &mut cur, &mut used, c.wire_len());
        cur.0.push(*c);
    }
    for p in peds.into_iter().flatten() {
        push(&mut parts, &mut cur, &mut used, p.wire_len());
        if let Some(v) = cur.1.as_mut() {
            v.push(*p);
        }
    }
    parts.push(cur);
    parts.truncate(255);
    parts
}

/// The fixed bytes before the lists of a report (header, session, seq) and of a message (header,
/// server time, owner, seq).
pub const REPORT_HEAD: usize = crate::HEADER_SIZE + 6;
pub const MSG_HEAD: usize = crate::HEADER_SIZE + 8;

impl TrafficReport {
    /// A whole set as report packets (round 2): one per part, all with `seq`.
    pub fn encode_set(session: u32, seq: u16, cars: &[TrafficCar], peds: Option<&[TrafficPed]>) -> Vec<Vec<u8>> {
        Self::set_parts(session, seq, cars, peds).into_iter().map(|t| crate::Packet::TrafficReport(t).encode()).collect()
    }

    /// Police: the player's own dispatched units as [`crate::PKT_DISPATCH_REPORT`] packets, one
    /// per part (at most [`MAX_DISPATCH_CARS`] cars and [`MAX_DISPATCH_PEDS`] people: callers
    /// put the nearest first).
    pub fn encode_dispatch_set(session: u32, seq: u16, cars: &[TrafficCar], peds: &[TrafficPed]) -> Vec<Vec<u8>> {
        let cars = &cars[..cars.len().min(MAX_DISPATCH_CARS)];
        let peds = &peds[..peds.len().min(MAX_DISPATCH_PEDS)];
        Self::set_parts(session, seq, cars, Some(peds)).into_iter().map(|t| crate::Packet::DispatchReport(t).encode()).collect()
    }

    fn set_parts(session: u32, seq: u16, cars: &[TrafficCar], peds: Option<&[TrafficPed]>) -> Vec<Self> {
        let parts = split_set(cars, peds, REPORT_HEAD);
        let n = parts.len() as u8;
        parts
            .into_iter()
            .enumerate()
            .map(|(i, (cars, peds))| Self { session, seq, kind: ListKind::Part { part: i as u8, parts: n }, cars, peds })
            .collect()
    }
}

impl TrafficMsg {
    /// A whole set as message packets (round 2): one per part, all with `seq`.
    pub fn encode_set(server_time: u32, owner: u16, seq: u16, cars: &[TrafficCar], peds: Option<&[TrafficPed]>) -> Vec<Vec<u8>> {
        Self::set_parts(server_time, owner, seq, cars, peds).into_iter().map(|m| crate::Packet::Traffic(m).encode()).collect()
    }

    /// Police: a player's dispatched units as [`crate::PKT_DISPATCH`] packets, one per part.
    pub fn encode_dispatch_set(server_time: u32, owner: u16, seq: u16, cars: &[TrafficCar], peds: &[TrafficPed]) -> Vec<Vec<u8>> {
        Self::set_parts(server_time, owner, seq, cars, Some(peds)).into_iter().map(|m| crate::Packet::Dispatch(m).encode()).collect()
    }

    fn set_parts(server_time: u32, owner: u16, seq: u16, cars: &[TrafficCar], peds: Option<&[TrafficPed]>) -> Vec<Self> {
        let parts = split_set(cars, peds, MSG_HEAD);
        let n = parts.len() as u8;
        parts
            .into_iter()
            .enumerate()
            .map(|(i, (cars, peds))| Self { server_time, owner, seq, kind: ListKind::Part { part: i as u8, parts: n }, cars, peds })
            .collect()
    }
}

impl TrafficRole {
    pub(crate) fn write(&self, w: &mut W) {
        w.u8(self.role as u8).u16(self.owner);
        w.u8(self.members.len().min(255) as u8);
        for m in self.members.iter().take(255) {
            w.u16(*m);
        }
        w.u8(self.taken.len().min(64) as u8);
        for (k, v) in self.taken.iter().take(64) {
            w.u16(*k).u16(*v);
        }
        let mut tail = u8::from(self.round2) | (u8::from(self.police) << 1);
        if self.server_stats.is_some() {
            tail |= 1 << 2;
        }
        w.u8(tail);
        if let Some(stats) = &self.server_stats {
            stats.write(w);
        }
    }

    pub(crate) fn read(r: &mut R) -> Option<Self> {
        let role = match r.u8()? {
            0 => RoleKind::Solo,
            1 => RoleKind::Owner,
            2 => RoleKind::Follower,
            _ => return None,
        };
        let owner = r.u16()?;
        let mut members = Vec::new();
        for _ in 0..r.u8()? {
            members.push(r.u16()?);
        }
        let mut taken = Vec::new();
        for _ in 0..r.u8()? {
            taken.push((r.u16()?, r.u16()?));
        }
        // A server before round 2 ends here.
        let tail = r.u8().unwrap_or(0);
        let server_stats = if tail & 4 != 0 { TrafficServerStats::read(r) } else { None };
        Some(Self { role, owner, members, taken, round2: tail & 1 != 0, police: tail & 2 != 0, server_stats })
    }
}

/// The capability record a client puts in its `STATE` ([`crate::ext::TAG_TRAFFIC`]): `sharing`
/// is the player's "Share Traffic" setting. This build always says it knows round 2 and police.
pub fn capability(sharing: bool) -> [u8; 1] {
    [if sharing { cap::SHARING } else { 0 } | cap::ROUND2 | cap::POLICE]
}

/// The capability record of a round 2 build before police (for tests and bots).
pub fn capability_round2(sharing: bool) -> [u8; 1] {
    [if sharing { cap::SHARING } else { 0 } | cap::ROUND2]
}

/// Reads a [`crate::ext::TAG_TRAFFIC`] record: whether the player's build knows police.
pub fn read_police(body: &[u8]) -> bool {
    body.first().is_some_and(|b| b & cap::POLICE != 0)
}

/// The capability record of a build before round 2 (for tests and bots).
pub fn capability_round1(sharing: bool) -> [u8; 1] {
    [u8::from(sharing)]
}

/// Reads a [`crate::ext::TAG_TRAFFIC`] record: whether the player shares traffic.
pub fn read_capability(body: &[u8]) -> bool {
    body.first().is_some_and(|b| b & cap::SHARING != 0)
}

/// Reads a [`crate::ext::TAG_TRAFFIC`] record: whether the player's build knows round 2.
pub fn read_round2(body: &[u8]) -> bool {
    body.first().is_some_and(|b| b & cap::ROUND2 != 0)
}

/// What a car being registered was, in a [`crate::ext::TAG_TRAFFIC_LINK`] record on its
/// `VEHICLE_STATE`: the server turns that traffic car into the registered vehicle (same id).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrafficLink {
    /// One of the registering player's own traffic cars, by its report key.
    OwnKey(u16),
    /// A copy of the group's traffic, by the server's id.
    Copy(u16),
}

impl TrafficLink {
    pub fn to_bytes(self) -> [u8; 3] {
        let (k, v) = match self {
            Self::OwnKey(v) => (0u8, v),
            Self::Copy(v) => (1u8, v),
        };
        let b = v.to_le_bytes();
        [k, b[0], b[1]]
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let v = u16::from_le_bytes([*b.get(1)?, *b.get(2)?]);
        match b[0] {
            0 => Some(Self::OwnKey(v)),
            1 => Some(Self::Copy(v)),
            _ => None,
        }
    }
}

/// [`TrafficHit::kind`]. Kinds a build does not know are ignored.
pub mod hit {
    /// Hurt: a person's health share lost in [`crate::TrafficHit::value`] (×255), a car's part
    /// health after the hit in [`crate::TrafficHit::parts`].
    pub const DAMAGED: u8 = 1;
    /// A person killed, a car wrecked.
    pub const KILLED: u8 = 2;
    /// A car blown up.
    pub const EXPLODED: u8 = 3;
    /// A person knocked over.
    pub const RAGDOLL: u8 = 4;
    /// The person at a car's wheel killed.
    pub const DRIVER_KILLED: u8 = 5;
}

/// One hit on a shared car or pedestrian: what a follower did to its copy (12 bytes after its
/// length byte).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrafficHit {
    /// From a follower: the server's id. To the owner: the owner's own key.
    pub id: u16,
    pub car: bool,
    /// [`hit`] kind.
    pub kind: u8,
    /// Counts up per hit from one player: the same hit sent twice (kills and blasts are sent a
    /// few times, in case one is lost) is applied once.
    pub seq: u16,
    /// [`hit::DAMAGED`] on a person: health share lost (×255).
    pub value: u8,
    /// [`hit::DAMAGED`] on a car: engine, body and petrol tank health after the hit (×255).
    pub parts: [u8; 3],
    /// To the owner: the player who did it (the server fills it in).
    pub attacker: u16,
}

const HIT_LEN: u8 = 12;

impl TrafficHit {
    fn write(&self, w: &mut W) {
        w.u8(HIT_LEN).u16(self.id).u8(u8::from(self.car)).u8(self.kind).u16(self.seq).u8(self.value);
        w.u8(self.parts[0]).u8(self.parts[1]).u8(self.parts[2]).u16(self.attacker);
    }

    fn read(r: &mut R) -> Option<Self> {
        let len = usize::from(r.u8()?);
        let start = r.1;
        if len < usize::from(HIT_LEN) {
            return None;
        }
        let h = Self {
            id: r.u16()?,
            car: r.u8()? & 1 != 0,
            kind: r.u8()?,
            seq: r.u16()?,
            value: r.u8()?,
            parts: [r.u8()?, r.u8()?, r.u8()?],
            attacker: r.u16()?,
        };
        r.slice(start + len - r.1)?;
        Some(h)
    }
}

/// client ↔ server ([`crate::PKT_TRAFFIC_HIT`], round 2 only): a follower's hits on copies (with
/// its session), or the hits on an owner's traffic passed to that owner (session 0).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrafficHits {
    pub session: u32,
    pub hits: Vec<TrafficHit>,
}

impl TrafficHits {
    pub(crate) fn write(&self, w: &mut W) {
        w.u32(self.session).u8(self.hits.len().min(MAX_HITS) as u8);
        for h in self.hits.iter().take(MAX_HITS) {
            h.write(w);
        }
    }

    pub(crate) fn read(r: &mut R) -> Option<Self> {
        let session = r.u32()?;
        let n = usize::from(r.u8()?);
        let hits = (0..n).map(|_| TrafficHit::read(r)).collect::<Option<Vec<_>>>()?;
        Some(Self { session, hits })
    }
}

/// The `limit` entries nearest to any of `points`, nearest first (stable for equal distances).
pub fn nearest_first<T>(items: &mut Vec<T>, pos: impl Fn(&T) -> [f32; 3], points: &[[f32; 3]], limit: usize) {
    let d = |p: [f32; 3]| {
        points
            .iter()
            .map(|q| {
                let (dx, dy, dz) = (p[0] - q[0], p[1] - q[1], p[2] - q[2]);
                dx * dx + dy * dy + dz * dz
            })
            .fold(f32::INFINITY, f32::min)
    };
    let mut keyed: Vec<(f32, usize)> = items.iter().enumerate().map(|(i, t)| (d(pos(t)), i)).collect();
    keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    keyed.truncate(limit);
    let mut slots: Vec<Option<T>> = items.drain(..).map(Some).collect();
    items.extend(keyed.into_iter().filter_map(|(_, i)| slots[i].take()));
}

/// Assembles the parts of sets ([`ListKind::Part`]) as they come, in any order, over a lossy
/// network: a set is complete when every one of its parts has arrived. Only the newest set is
/// kept; parts of an older one are dropped.
#[derive(Clone, Debug, Default)]
pub struct SetAssembler {
    seq: Option<u16>,
    parts: Vec<Option<SetPart>>,
    /// The set has a pedestrian list.
    peds: bool,
}

impl SetAssembler {
    /// Takes a part in. Returns the whole set when this part completed it.
    pub fn add(&mut self, seq: u16, part: u8, parts: u8, cars: Vec<TrafficCar>, peds: Option<Vec<TrafficPed>>) -> Option<(Vec<TrafficCar>, Option<Vec<TrafficPed>>)> {
        if parts == 0 || part >= parts {
            return None;
        }
        match self.seq {
            Some(s) if s == seq => {
                if self.parts.len() != usize::from(parts) {
                    return None;
                }
            }
            Some(s) if !crate::seq_newer(seq, s) => return None,
            _ => {
                self.seq = Some(seq);
                self.parts = vec![None; usize::from(parts)];
                self.peds = false;
            }
        }
        self.peds |= peds.is_some();
        let slot = &mut self.parts[usize::from(part)];
        if slot.is_some() {
            return None;
        }
        *slot = Some((cars, peds));
        if self.parts.iter().any(Option::is_none) {
            return None;
        }
        let mut all_cars = Vec::new();
        let mut all_peds = self.peds.then(Vec::new);
        for (c, p) in self.parts.drain(..).flatten() {
            all_cars.extend(c);
            if let (Some(all), Some(p)) = (all_peds.as_mut(), p) {
                all.extend(p);
            }
        }
        Some((all_cars, all_peds))
    }

    /// The seq of the set being assembled or last completed.
    pub fn seq(&self) -> Option<u16> {
        self.seq
    }
}
