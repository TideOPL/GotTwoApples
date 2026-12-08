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

use super::{R, W, finite3, MAX_COORD};

/// A player comes within this of a group member: joins the group.
pub const ENTER_M: f32 = 80.0;
/// A follower further than this from every other member leaves the group.
pub const LEAVE_M: f32 = 120.0;
/// Cars an owner shares, nearest to the group first.
pub const MAX_CARS: usize = 16;
/// Pedestrians an owner shares, nearest to the group first.
pub const MAX_PEDS: usize = 12;
/// How often cars are reported and passed on (per second).
pub const CAR_HZ: u32 = 10;
/// How often pedestrians are reported and passed on (per second).
pub const PED_HZ: u32 = 5;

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
}

/// A shared car (46 bytes after its length byte).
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
}

impl Default for TrafficCar {
    fn default() -> Self {
        Self { id: 0, model: 0, pos: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0], vel: [0.0; 3], steering: 0, flags: 0, driver_model: 0 }
    }
}

/// A shared pedestrian (29 bytes after its length byte).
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
}

const CAR_LEN: u8 = 46;
const PED_LEN: u8 = 29;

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
    pub(crate) fn write(&self, w: &mut W) {
        w.u8(CAR_LEN).u16(self.id).u64(self.model).f32s(&self.pos);
        for v in self.rot {
            w.u16(q16(v, 32767.0));
        }
        for v in self.vel {
            w.u16(q16(v, 100.0));
        }
        w.u8(self.steering as u8).u8(self.flags).u64(self.driver_model);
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
        r.slice(start + len - r.1)?;
        let n = rot.iter().map(|v| v * v).sum::<f32>().sqrt();
        if !finite3(&c.pos, MAX_COORD) || !(0.5..1.5).contains(&n) {
            return None;
        }
        c.rot = rot.map(|v| v / n);
        Some(c)
    }
}

impl TrafficPed {
    pub(crate) fn write(&self, w: &mut W) {
        w.u8(PED_LEN).u16(self.id).u64(self.model).f32s(&self.pos);
        w.u16(q16(wrap_heading(self.heading), 100.0));
        w.u16(q16(self.vel[0], 100.0)).u16(q16(self.vel[1], 100.0)).u8(self.flags);
    }

    pub(crate) fn read(r: &mut R) -> Option<Self> {
        let len = usize::from(r.u8()?);
        let start = r.1;
        if len < usize::from(PED_LEN) {
            return None;
        }
        let p = Self {
            id: r.u16()?,
            model: r.u64()?,
            pos: r.f32s()?,
            heading: uq16(r.u16()?, 100.0),
            vel: [uq16(r.u16()?, 100.0), uq16(r.u16()?, 100.0)],
            flags: r.u8()?,
        };
        r.slice(start + len - r.1)?;
        finite3(&p.pos, MAX_COORD).then_some(p)
    }
}

/// client → server: what an owner's game shows near its group, every 100 ms (pedestrians every
/// other report). Each list is the whole set: an entity missing from it is gone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrafficReport {
    pub session: u32,
    pub seq: u16,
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
    /// The owner's report seq: drop a list older than the last one used.
    pub seq: u16,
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
}

/// Writes the lists, at most [`MAX_CARS`] cars and [`MAX_PEDS`] pedestrians (the rest are left
/// out: callers sort nearest first), which always fits a packet.
pub(crate) fn write_lists(w: &mut W, cars: &[TrafficCar], peds: Option<&[TrafficPed]>) {
    w.u8(u8::from(peds.is_some()));
    w.u8(cars.len().min(MAX_CARS) as u8);
    for c in cars.iter().take(MAX_CARS) {
        c.write(w);
    }
    if let Some(peds) = peds {
        w.u8(peds.len().min(MAX_PEDS) as u8);
        for p in peds.iter().take(MAX_PEDS) {
            p.write(w);
        }
    }
}

pub(crate) fn read_lists(r: &mut R) -> Option<(Vec<TrafficCar>, Option<Vec<TrafficPed>>)> {
    let has_peds = r.u8()? & 1 != 0;
    let n = usize::from(r.u8()?);
    let mut cars = Vec::with_capacity(n);
    for _ in 0..n {
        cars.push(TrafficCar::read(r)?);
    }
    let peds = if has_peds {
        let n = usize::from(r.u8()?);
        let mut peds = Vec::with_capacity(n);
        for _ in 0..n {
            peds.push(TrafficPed::read(r)?);
        }
        Some(peds)
    } else {
        None
    };
    Some((cars, peds))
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
        Some(Self { role, owner, members, taken })
    }
}

/// The capability record a client puts in its `STATE` ([`crate::ext::TAG_TRAFFIC`]): `sharing`
/// is the player's "Share Traffic" setting.
pub fn capability(sharing: bool) -> [u8; 1] {
    [u8::from(sharing)]
}

/// Reads a [`crate::ext::TAG_TRAFFIC`] record: whether the player shares traffic.
pub fn read_capability(body: &[u8]) -> bool {
    body.first().is_some_and(|b| b & 1 != 0)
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
