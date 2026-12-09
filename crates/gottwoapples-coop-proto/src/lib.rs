// SPDX-License-Identifier: GPL-3.0-or-later
//! The co-op wire format (protocol **v2**), shared by the trainer, `gottwoapples-server` and test bots, so
//! they can never disagree about a packet. The design follows ProjectVI's player sync (MIT,
//! github.com/Tronkster/ProjectVI, `docs/protocol.md`): the server owns every car, sends each
//! player a snapshot of what is near them 20 times a second, and stamps it with its own clock so
//! clients can draw everyone smoothly. Players' own states also go out the moment they arrive
//! (30 a second by default) to clients that ask, so a friend can be drawn where they are now
//! ([`PKT_PLAYER_UPDATE`], docs/research/leonida/NOTES.md, proposal 3).
//!
//! # Packets
//!
//! UDP, little-endian, floats are `f32`, every packet at most [`COOP_MAX_PACKET`] (1200) bytes.
//! Every packet starts with the same 6 bytes:
//!
//! | offset | field |
//! | --- | --- |
//! | 0 | magic `MYCP` |
//! | 4 | protocol version ([`COOP_PROTO_VER`], 2). v1 has it at the same place, so every build can tell the generations apart |
//! | 5 | kind |
//!
//! | kind | direction | after the 6-byte header |
//! | --- | --- | --- |
//! | [`PKT_HELLO`] 1 | client → server | nonce u32 (random, non-zero, the same for every resend), name (u8 length + UTF-8), capabilities u8 ([`caps`]; builds before it end at the name) |
//! | [`PKT_STATE`] 2 | client → server | session u32, seq u16, own world (hour u8, minute u8, weather i32), [`PlayerState`], then extension records to the end |
//! | [`PKT_BYE`] 3 | client → server | session u32 |
//! | [`PKT_VEHICLE_STATE`] 4 | client → server | session u32, seq u16, vehicle id u16 (0 = register), local id u16, [`VehicleState`], then extension records to the end |
//! | [`PKT_WELCOME`] 5 | server → client | nonce u32, session u32, player id u16, tick rate u8, server time u32, players u8, max players u8, stream radius u16 (m), server name (u8 length + UTF-8), capabilities u8 ([`caps`]), player rate u8 (states a second to send; servers before these end at the name) |
//! | [`PKT_KICK`] 6 | server → client | reason u8 ([`DisconnectReason`]): a refused `HELLO`, a kick, a ban, a timeout, the server stopping |
//! | [`PKT_SNAPSHOT`] 7 | server → client | tick u32, server time u32, part u8, parts u8, players u8, max players u8, world flags u8 (1 = apply), hour u8, minute u8, weather i32, then a u8 count of player entries, the entries, a u8 count of vehicle entries, the entries |
//! | [`PKT_VEHICLE_ASSIGN`] 8 | server → client | local id u16, vehicle id u16 |
//! | [`PKT_TRAFFIC_REPORT`] 9 | client → server | session u32, seq u16, then the traffic lists (below) |
//! | [`PKT_TRAFFIC`] 10 | server → client | server time u32, owner (player id) u16, seq u16 (the owner's report seq), then the traffic lists |
//! | [`PKT_TRAFFIC_ROLE`] 11 | server → client | role u8 (0 solo, 1 owner, 2 follower), owner u16, u8 count + other members' player ids u16, u8 count + (key u16, vehicle id u16) of the owner's traffic cars a player took |
//! | [`PKT_TRAFFIC_HIT`] 12 | both (round 2 only) | session u32 (0 from the server), u8 count of [`TrafficHit`]s (length u8, id u16, flags u8 (1 = car), kind u8, seq u16, value u8, part health 3×u8, attacker u16: 12 bytes) |
//! | [`PKT_DISPATCH_REPORT`] 13 | client → server (police only) | session u32, seq u16, then the traffic lists of the player's own dispatched units (sets in parts) |
//! | [`PKT_DISPATCH`] 14 | server → client (police only) | server time u32, the player the units were sent for u16, seq u16, then their traffic lists (sets in parts) |
//! | [`PKT_PLAYER_UPDATE`] 15 | server → client (only to clients whose `HELLO` has [`caps::PLAYER_UPDATES`]) | server time u32 (when the state arrived), player id u16, seq u16, [`PlayerState`], then extension records to the end |
//! | [`PKT_LIFE`] 16 | both (only clients whose `HELLO` has [`caps::LIFE_EVENTS`], to a server whose `WELCOME` has it) | session u32 (0 from the server), player id u16 (who saw it; 0 from a client), u8 count of [`LifeEvent`]s (id u16, kind u8, model u64, position 3×f32: 23 bytes) |
//!
//! Records:
//!
//! - [`PlayerState`] (45 bytes): position 3×f32, velocity 3×f32, heading f32 (degrees), ped model
//!   u64, weapon hash u32, flags u16 ([`pflag`]), vehicle id u16 (0 = none), seat u8 (0 = driver,
//!   1 and up passengers). In a car the server does not know yet: [`pflag::IN_VEHICLE`] with vehicle
//!   id 0 (others draw the player where they are).
//! - [`VehicleState`] (52 bytes): model u64 (the hash the game uses), position 3×f32, rotation
//!   quaternion 4×f32 (x, y, z, w), velocity 3×f32, health i16 (engine health × 1000: 1000 new, 0
//!   broken), steering i8 (the steering as a fraction of the car's full lock, −1..=1, × 127), flags
//!   u8 ([`vflag`]: engine, headlights, siren, horn, destroyed, high beams). Which of these were
//!   read from the game (and not left at their defaults) is in the car's [`VehStatus`] record:
//!   without one, receivers apply none of them. The driver's throttle, brake and handbrake ride in
//!   that record too ([`vstat::INPUTS`], [`VehInputs`]), so copies can be driven by them.
//! - Snapshot player entry: player id u16, seq u16 (their last accepted `STATE`), name (u8 length +
//!   UTF-8), [`PlayerState`], extension records (u16 length + bytes).
//! - Snapshot vehicle entry: vehicle id u16, controller u16 (the player who simulates it, 0 =
//!   nobody), seq u16 (the controller's last accepted `VEHICLE_STATE`), [`VehicleState`],
//!   extension records (u16 length + bytes).
//! - Extension records ([`ext`]): `[tag u8][len u8][len bytes]`, unknown tags skipped. Tags:
//!   [`ActionState`] (every `STATE`; builds that read the wanted level add it at the end,
//!   [`WantedLevel`]), [`PedLooks`] (about once a second, on `STATE`), [`VehLooks`]
//!   (about once a second, on `VEHICLE_STATE`; its optional kit and preset at the end are read only
//!   by builds that know them), [`PedStatus`] (every `STATE` whose health could be read) and
//!   [`VehStatus`] (every `VEHICLE_STATE`). At most [`MAX_EXT`] bytes per state, cut at a record.
//!   Records are read field by field and bytes after the known fields are ignored, so a record can
//!   grow at its end (like the kit tail of [`VehLooks`]) without breaking any v2 build.
//!
//! - Traffic lists ([`traffic`]): flags u8 (1 = a pedestrian list follows; round 2: 2 = an
//!   update, 4 = part of a set, then part u8 and parts u8), u8 count of
//!   [`TrafficCar`]s (length u8, id u16, model u64, position 3×f32, rotation 4×i16 (/32767),
//!   velocity 3×i16 (cm/s), steering i8, flags u8, driver model u64 (0 = none): 46 bytes; round 2
//!   adds, when there is one, a status: bits u8, engine, body and petrol tank health u8 each: 50
//!   bytes), then if flagged a u8 count of [`TrafficPed`]s (length u8, id u16, model u64, position
//!   3×f32, heading i16 (degrees × 100), horizontal velocity 2×i16 (cm/s), flags u8: 29 bytes;
//!   round 2 status: bits u8, health u8: 31 bytes). A whole list is the whole set; see
//!   [`traffic`] for sets in parts and updates.
//! - Extension tags [`ext::TAG_TRAFFIC`] (on `STATE`: the client knows traffic packets, and
//!   whether it shares) and [`ext::TAG_TRAFFIC_LINK`] (on a registering `VEHICLE_STATE`: the car
//!   was traffic) are read by the server and not relayed.
//!
//! A snapshot too big for one packet is split into `parts` packets with the same tick, each a
//! complete packet with some of the entries ([`Snapshot::encode_split`]); every part can be used on
//! its own. At least one packet is sent each tick, so an empty snapshot is the server's heartbeat.
//!
//! # Server rules
//!
//! - `HELLO` gets `WELCOME` (a resend with the same nonce from the same address gets the same
//!   session), or `KICK` (full, banned). Fields added at the end of `HELLO` and `WELCOME`
//!   ([`caps`]) are read as 0 when missing, so every v2 build still joins every v2 server. After that, packets must carry the session and come from
//!   the address that joined; anything else is ignored.
//! - A packet with `MYCP` and another version is refused, at most once a second per address: a v1
//!   `HELLO`/`STATE` with a v1 server `BYE` (reason [`DisconnectReason::VersionMismatch`]), which old
//!   builds show as a disconnect; any other version with a v2 `KICK`, whose version byte tells
//!   that client which version the server runs.
//! - States whose seq is not newer than the last accepted one (16-bit, wrapping: [`seq_newer`]) are
//!   dropped, and so are non-finite or out-of-range numbers and rotations that are not close to a
//!   unit quaternion (those that are get normalised).
//! - Cars: a client registers a car it got into with a `VEHICLE_STATE` of vehicle id 0 and a local
//!   id of its own (1-65535). Every such packet is answered with `VEHICLE_ASSIGN`, so a lost answer
//!   is fixed by the next one; the client switches to the vehicle id once it has it. The same local
//!   id with another model is a new car. At most 8 registered cars per player
//!   ([`MAX_VEHICLES_PER_PLAYER`]). Vehicle ids count up and wrap, skipping ids in use.
//! - Each car has one controller, the only player whose `VEHICLE_STATE`s for it are accepted.
//!   Vehicle seqs are per car and start over when the controller changes. A `STATE` in the driver's
//!   seat (vehicle id, seat 0) claims the car: the first claim of a free seat wins and the driver
//!   controls the car. A claim of a taken seat, or of a car the server does not know, is relayed as
//!   on foot; a connected driver keeps their seat whatever anyone else claims, and for 1 s after
//!   they leave it (a driver whose game said "on foot" for a moment gets it back). An empty car stays
//!   with its controller while they are within 150 m of it; out to 250 m it goes to someone else
//!   only if they are within 150 m and at least 50 m nearer; further, to the nearest player within
//!   150 m, else to nobody (it stands where it was left). So two players at the same spot never
//!   pass a car back and forth. A car nobody has been within the stream radius of for 60 s is
//!   removed.
//! - Every tick (20 Hz) each player gets a snapshot: the server time (ms since the server started),
//!   the world (time and weather, when theirs is to be set), the other players within the stream
//!   radius (500 m by default) and the cars within it, plus every car they control.
//! - Extension records are relayed as they came. The newest [`ActionState`] and [`PedStatus`] of a
//!   player and the newest [`VehStatus`] of a car go in every snapshot (they are states); looks go
//!   out once each time they arrive.
//! - Player updates (server [`caps::PLAYER_UPDATES`], on by default): `WELCOME` says so and asks for
//!   `STATE`s at [`Welcome::player_rate`] a second ([`DEFAULT_PLAYER_RATE`], at most
//!   [`MAX_PLAYER_RATE`]). Each accepted `STATE` is passed on at once as a `PLAYER_UPDATE` (the
//!   state as accepted, a refused seat claim on foot, with the extension records it carried less
//!   [`ext::TAG_TRAFFIC`]) to every other player within the stream radius whose `HELLO` asked for
//!   it; a player's states closer together than half the asked interval are not passed on (the
//!   next snapshot has them). Snapshots are unchanged: they still carry every player, for every
//!   client, 20 times a second.
//! - A player silent for 10 s is dropped and sent `KICK` (timed out).
//! - Kill / wreck events ([`PKT_LIFE`], server [`caps::LIFE_EVENTS`]): a client tells what its
//!   player killed or wrecked of its own game's people and cars (not copies of shared traffic) with
//!   the model and where; the server passes each event (at most [`LIFE_EVENTS_PER_SECOND`] a
//!   second per player) to every other player whose `HELLO` asked for them and who is within
//!   [`LIFE_RANGE_M`] of it, stamped with the sender's id. The receiver applies it to its own nearest
//!   person or car of that model within a few metres (the fallback when traffic is not shared
//!   between them, docs/research/leonida/NOTES.md proposal 7).
//! - Traffic ([`traffic`]), only for clients whose `STATE` carries [`ext::TAG_TRAFFIC`] (older
//!   builds never get the new packets). Sharing players are grouped: a sharing player within 80 m
//!   of a group member (or of another sharing player) joins that group; a follower further than
//!   120 m from every other member leaves it (a group split in two keeps its owner in one part and
//!   the other part gets its own). When groups meet, the owner who has been in its area longest
//!   (moved least far lately) owns the merged group. When an owner leaves (moves away, stops
//!   sharing, disconnects), the member nearest the group's centre owns what is left. Roles go out
//!   on change and twice a second. Owners' reports are passed to their followers at most 10 times
//!   a second (pedestrians 5), at most 16 cars and 12 pedestrians, nearest to the follower first,
//!   with server ids from the vehicle id space; a report entry flagged [`traffic::tflag::ADOPTED`]
//!   keeps the id it carries when that id was the group's previous owner's. A new owner's
//!   followers of builds before round 2 get nothing until its first whole list or complete set
//!   is in (a list of its first set's first parts would leave out the copies they show). A registering
//!   `VEHICLE_STATE` with a [`ext::TAG_TRAFFIC_LINK`] turns that traffic car into a vehicle with
//!   the same id; its owner is told in its role ([`TrafficRole::taken`]).
//! - Traffic, round 2 (clients whose capability has [`traffic::cap::ROUND2`]): owners report sets
//!   in parts (up to the server's caps, 32 cars and 24 pedestrians by default) and updates of the
//!   cars near their group in between; followers get the same, nearest to them first, every set
//!   (10 a second) and every update (up to 20 a second), within a byte budget per follower
//!   (updates are dropped first). Hits from a follower on its owner's traffic go to that owner
//!   with the owner's own key and the attacker's id, at most 30 a second per follower.
//! - Police (clients whose capability has [`traffic::cap::POLICE`], and a server that says so in
//!   [`TrafficRole::police`]): car records may end with a siren state u8 and a look (kit u32,
//!   preset u32, count u8 with bit 7 = cut, count × (slot u32, item u32)); see the [`traffic`]
//!   module. Every sharing player reports the units its own wanted level brought in
//!   `DISPATCH_REPORT` sets (flagged [`traffic::tflag::DISPATCHED`], never in its traffic
//!   reports), whatever its role; the server gives them ids from the same id space and passes
//!   each player's sets in `DISPATCH` to the other sharing police clients within
//!   [`traffic::DISPATCH_RANGE_M`] of that player. Hits on these copies (from anyone) go to the
//!   player they were sent for, like hits on traffic go to its owner.
//!
//! # Client rules
//!
//! [`client::Client`] does the bookkeeping below; [`client::Interpolator`] and
//! [`client::ServerClock`] the drawing side.
//!
//! - Resend `HELLO` every 500 ms, up to 10 times, with the same nonce. After 3 unanswered, also send
//!   a v1 `HELLO` ([`v1::probe_hello`]): a v1 server answers it in v1, which means "the server runs
//!   an older version" (then send [`v1::probe_bye`]). A v1 `BYE` with reason
//!   [`DisconnectReason::VersionMismatch`] is a newer server turning the probe away: ignore it.
//! - [`Packet::decode`] returns [`DecodeError::Version`] for a packet of another version: before
//!   joining, that is the server's version, to show the player.
//! - Report the seat the player really sits in; when the game cannot say, follow [`seat`]: a
//!   passenger stays a passenger until they leave the car, and never claims seat 0 of a car
//!   another player drives.
//! - Send `STATE` with a seq one higher each time: at [`Welcome::player_rate`] a second when the
//!   server's `WELCOME` has [`caps::PLAYER_UPDATES`], else every tick. Send a `VEHICLE_STATE` every
//!   tick (20 a second) for every car the snapshots say you control (and for a car you got into as
//!   driver, with vehicle id 0 until it is assigned). Don't spawn a copy of a car you registered:
//!   `VEHICLE_ASSIGN` says which id it is.
//! - Ask for player updates in `HELLO` ([`client::Client`] does). A `PLAYER_UPDATE` is a player's
//!   state stamped with the server time it arrived: take it like that player's entry in a snapshot
//!   of that time (a seq not newer than one already taken is a repeat). Only clients that asked
//!   get them, so builds before them never see the kind.
//! - Draw others about two snapshot intervals (100 ms) in the past (the trainer draws players
//!   where they are now instead: their newest state carried forward along its velocity by its
//!   age, at most 250 ms, and keeps this for cars). Estimate the server clock as
//!   local time plus the largest (snapshot server time − local arrival time) of the last 40
//!   snapshots: the snapshot that waited least ([`client::ServerClock`]). Push a player's state
//!   into its history only when its seq changes, a car's when its seq or controller changes.
//!   Blend car rotations the short way round (flip one quaternion when their dot product is
//!   negative, [`client::nlerp`]) and hold the rotation when extrapolating.
//! - Simulate and report the cars whose controller is you; draw the rest. A known vehicle id that
//!   arrives with another model is a different car: remove the old one, spawn the new one.
//! - Drop a player or car missing from snapshots for 1 s (out of range or gone). Give up on the
//!   server after 10 s without a packet. Send `BYE` when leaving.
//! - Kill / wreck events: send them only when the server's `WELCOME` has [`caps::LIFE_EVENTS`];
//!   each event has an id of the sender's (the same id for a resend), so a receiver applies it once.
//!   Ignore events from players whose traffic you share (their kills reach you as traffic).
//! - Traffic: a follower hides its own traffic and shows the newest list of its current owner
//!   (lists of another owner are ignored, so the old copies stay until the new owner's first list
//!   arrives); an owner reports every 100 ms. A follower that becomes owner or solo keeps its
//!   copies as its own traffic and reports them flagged [`traffic::tflag::ADOPTED`] with the ids it
//!   was shown, so nobody's copies change.

pub mod client;
pub mod seat;
pub mod traffic;
pub mod v1;

pub use traffic::{
    ListKind, RoleKind, TrafficCar, TrafficCarStatus, TrafficHit, TrafficHits, TrafficLink, TrafficLook, TrafficMsg, TrafficPed,
    TrafficPedStatus, TrafficReport, TrafficRole, TrafficServerStats,
};

/// Packet magic (`MYCP`), the same in every protocol version.
pub const COOP_MAGIC: [u8; 4] = *b"MYCP";
/// Protocol version `2`.
pub const COOP_PROTO_VER: u8 = 2;
/// Magic, version and kind.
pub const HEADER_SIZE: usize = 6;
/// Largest packet sent or accepted.
pub const COOP_MAX_PACKET: usize = 1200;
/// Most extension-record bytes carried with one state.
pub const MAX_EXT: usize = 900;
/// Longest name on the wire, in bytes (the server keeps 12 characters).
pub const MAX_NAME_BYTES: usize = 32;
/// Players a trainer can show at once (the server's default and largest `max_players`).
pub const MAX_COOP_PEERS: usize = 8;
/// Default UDP port.
pub const DEFAULT_COOP_PORT: u16 = 7788;
/// Snapshots a second, and how often clients send their cars' states (and their own, to a server
/// that does not pass player states on at once: [`caps::PLAYER_UPDATES`]).
pub const TICK_RATE: u8 = 20;
/// Player states a second a server that passes them on at once asks for by default
/// ([`Welcome::player_rate`]).
pub const DEFAULT_PLAYER_RATE: u8 = 30;
/// The most player states a second a server may ask for.
pub const MAX_PLAYER_RATE: u8 = 60;
/// Default stream radius (m): players and cars farther away are not sent.
pub const DEFAULT_STREAM_RADIUS: u16 = 500;
/// Cars one player can register.
pub const MAX_VEHICLES_PER_PLAYER: usize = 8;
/// Positions beyond this (m, on any axis) are refused.
pub const MAX_COORD: f32 = 100_000.0;
/// Velocities beyond this (m/s, on any axis) are refused.
pub const MAX_SPEED: f32 = 1_000.0;

pub const PKT_HELLO: u8 = 1;
pub const PKT_STATE: u8 = 2;
pub const PKT_BYE: u8 = 3;
pub const PKT_VEHICLE_STATE: u8 = 4;
pub const PKT_WELCOME: u8 = 5;
pub const PKT_KICK: u8 = 6;
pub const PKT_SNAPSHOT: u8 = 7;
pub const PKT_VEHICLE_ASSIGN: u8 = 8;
/// client → server: an owner's traffic ([`TrafficReport`]).
pub const PKT_TRAFFIC_REPORT: u8 = 9;
/// server → client: the group owner's traffic, for a follower ([`TrafficMsg`]).
pub const PKT_TRAFFIC: u8 = 10;
/// server → client: the player's traffic role ([`TrafficRole`]).
pub const PKT_TRAFFIC_ROLE: u8 = 11;
/// Both ways, round 2 only: hits on shared traffic ([`TrafficHits`]).
pub const PKT_TRAFFIC_HIT: u8 = 12;
/// client → server, police only: the player's own dispatched units ([`TrafficReport`], sets).
pub const PKT_DISPATCH_REPORT: u8 = 13;
/// server → client, police only: a player's dispatched units ([`TrafficMsg`], sets; `owner` is the
/// player they were sent for).
pub const PKT_DISPATCH: u8 = 14;
/// server → client, only to clients whose `HELLO` asked for it ([`caps::PLAYER_UPDATES`]): another
/// player's state, passed on the moment it arrived ([`PlayerUpdate`]).
pub const PKT_PLAYER_UPDATE: u8 = 15;
/// both: kill / wreck events with a position ([`LifeEvents`]).
pub const PKT_LIFE: u8 = 16;
/// Kill / wreck events at most this many in one packet.
pub const MAX_LIFE_EVENTS: usize = 16;
/// The server passes a kill / wreck event to the players within this distance of it (m).
pub const LIFE_RANGE_M: f32 = 300.0;
/// Kill / wreck events a second the server takes from one player (resends included).
pub const LIFE_EVENTS_PER_SECOND: u32 = 30;
/// The most stars a wanted level has ([`WantedLevel`]).
pub const MAX_WANTED_STARS: u8 = 6;

/// Capability bits of the byte at the end of `HELLO` ([`Hello::caps`]: what the client asks for)
/// and of `WELCOME` ([`Welcome::caps`]: what the server does). Builds before them neither send
/// nor read that byte, which reads as 0: nothing asked, nothing offered.
pub mod caps {
    /// `HELLO`: send me other players' states as they arrive ([`crate::PKT_PLAYER_UPDATE`]).
    /// `WELCOME`: this server passes player states on at once, so send yours at
    /// [`crate::Welcome::player_rate`] a second.
    pub const PLAYER_UPDATES: u8 = 1 << 0;
    /// `HELLO`: send me other players' kill / wreck events ([`crate::PKT_LIFE`]). `WELCOME`: this
    /// server passes them on, so send yours.
    pub const LIFE_EVENTS: u8 = 1 << 1;
}

/// [`PlayerState::flags`] bits.
pub mod pflag {
    /// Sitting in a car: [`crate::PlayerState::vehicle_id`] (0 = one the server does not know yet)
    /// at [`crate::PlayerState::seat`].
    pub const IN_VEHICLE: u16 = 1 << 0;
}

/// [`VehicleState::flags`] bits.
pub mod vflag {
    pub const ENGINE_ON: u8 = 1 << 0;
    /// Headlights on.
    pub const LIGHTS: u8 = 1 << 1;
    pub const SIREN: u8 = 1 << 2;
    /// The driver is pressing the horn.
    pub const HORN: u8 = 1 << 3;
    pub const DESTROYED: u8 = 1 << 4;
    /// High beams on (builds before it never set it).
    pub const HIGH_BEAMS: u8 = 1 << 5;
}

/// True if sequence number `a` is newer than `b`, allowing for the 16-bit counter wrapping.
pub fn seq_newer(a: u16, b: u16) -> bool {
    let d = a.wrapping_sub(b);
    d != 0 && d < 0x8000
}

/// Player count and limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerInfo {
    pub players: u8,
    pub max_players: u8,
}

impl ServerInfo {
    /// Packed as v1 servers did, `players | max << 8`.
    pub fn pack(self) -> u32 {
        u32::from(self.players) | (u32::from(self.max_players) << 8)
    }

    pub fn unpack(v: u32) -> Self {
        Self { players: (v & 0xFF) as u8, max_players: ((v >> 8) & 0xFF) as u8 }
    }
}

/// Why the server turned a player away or disconnected them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum DisconnectReason {
    /// A reason this build does not know.
    Unknown = 0,
    ServerStopped = 1,
    Kicked = 2,
    ServerFull = 3,
    Banned = 4,
    /// The player's trainer speaks another protocol version than the server.
    VersionMismatch = 5,
    /// Nothing heard from the player for 10 s.
    TimedOut = 6,
}

impl DisconnectReason {
    /// The reason for a known code (None for 0 and unknown codes).
    pub fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            1 => Self::ServerStopped,
            2 => Self::Kicked,
            3 => Self::ServerFull,
            4 => Self::Banned,
            5 => Self::VersionMismatch,
            6 => Self::TimedOut,
            _ => return None,
        })
    }

    /// Plain text for the player.
    pub fn message(self) -> &'static str {
        match self {
            Self::Unknown => "Disconnected by the server",
            Self::ServerStopped => "The server was shut down",
            Self::Kicked => "You were kicked from the server",
            Self::ServerFull => "The server is full",
            Self::Banned => "You are banned from this server",
            Self::VersionMismatch => "The server runs a different version of GotTwoApples: update both to the same build",
            Self::TimedOut => "The server stopped hearing from you (timed out)",
        }
    }
}

/// What to tell a player whose trainer speaks `ours` and whose server speaks `theirs`.
pub fn version_mismatch_message(ours: u8, theirs: u8) -> String {
    if theirs > ours {
        format!("The server runs a newer GotTwoApples (co-op v{theirs}, yours is v{ours}): update your trainer to join.")
    } else {
        format!("The server runs an older GotTwoApples (co-op v{theirs}, yours is v{ours}): the server needs updating.")
    }
}

/// Minutes from `a` to `b` around the clock, the shorter way (0..=720).
pub fn clock_gap_minutes(a: (u8, u8), b: (u8, u8)) -> u32 {
    let am = u32::from(a.0) * 60 + u32::from(a.1);
    let bm = u32::from(b.0) * 60 + u32::from(b.1);
    let d = am.abs_diff(bm);
    d.min(1440 - d)
}

/// A time of day and weather (`weather` -1 = leave it alone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct World {
    pub hour: u8,
    pub minute: u8,
    pub weather: i32,
}

impl Default for World {
    fn default() -> Self {
        Self { hour: 12, minute: 0, weather: -1 }
    }
}

fn finite3(v: &[f32; 3], max: f32) -> bool {
    v.iter().all(|x| x.is_finite() && x.abs() < max)
}

/// Where a player is and what they hold (45 bytes on the wire).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayerState {
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading_deg: f32,
    pub ped_model: u64,
    pub weapon_hash: u32,
    /// [`pflag`] bits.
    pub flags: u16,
    /// The car they sit in (0 = none, or one not registered yet).
    pub vehicle_id: u16,
    /// 0 = driver, 1 and up = passengers.
    pub seat: u8,
}

impl PlayerState {
    pub const SIZE: usize = 45;

    pub fn in_vehicle(&self) -> bool {
        (self.flags & pflag::IN_VEHICLE) != 0
    }

    /// In the driver's seat of a car the server knows.
    pub fn is_driving(&self) -> bool {
        self.in_vehicle() && self.vehicle_id != 0 && self.seat == 0
    }

    /// The same state on foot (a seat claim that was refused).
    pub fn on_foot(mut self) -> Self {
        self.flags &= !pflag::IN_VEHICLE;
        self.vehicle_id = 0;
        self.seat = 0;
        self
    }

    pub fn is_valid(&self) -> bool {
        finite3(&self.pos, MAX_COORD) && finite3(&self.vel, MAX_SPEED) && self.heading_deg.is_finite()
    }

    fn write(&self, w: &mut W) {
        w.f32s(&self.pos).f32s(&self.vel).f32(self.heading_deg);
        w.u64(self.ped_model).u32(self.weapon_hash).u16(self.flags).u16(self.vehicle_id).u8(self.seat);
    }

    fn read(r: &mut R) -> Option<Self> {
        let s = Self {
            pos: r.f32s()?,
            vel: r.f32s()?,
            heading_deg: r.f32()?,
            ped_model: r.u64()?,
            weapon_hash: r.u32()?,
            flags: r.u16()?,
            vehicle_id: r.u16()?,
            seat: r.u8()?,
        };
        s.is_valid().then_some(s)
    }
}

/// A car (52 bytes on the wire).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VehicleState {
    /// The model hash, as the game uses it.
    pub model: u64,
    pub pos: [f32; 3],
    /// Rotation quaternion (x, y, z, w).
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    /// Engine health × 1000 (1000 new, 0 broken): [`engine_health_to_i16`].
    pub health: i16,
    /// The steering, a fraction of the car's full lock (−1..=1), × 127 ([`steering_to_i8`]); the
    /// exact value is in [`VehStatus::steer`], the driver's other controls in [`VehStatus`] too
    /// ([`vstat::INPUTS`]).
    pub steering: i8,
    /// [`vflag`] bits.
    pub flags: u8,
}

impl Default for VehicleState {
    fn default() -> Self {
        Self { model: 0, pos: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0], vel: [0.0; 3], health: 1000, steering: 0, flags: 0 }
    }
}

impl VehicleState {
    pub const SIZE: usize = 52;

    /// Finite numbers in range and a rotation close to a unit quaternion.
    pub fn is_valid(&self) -> bool {
        let len = self.rot.iter().map(|v| v * v).sum::<f32>().sqrt();
        finite3(&self.pos, MAX_COORD) && finite3(&self.vel, MAX_SPEED) && len.is_finite() && (0.5..1.5).contains(&len)
    }

    /// The same state with its rotation scaled to unit length (left as it is when it already is).
    pub fn normalised(mut self) -> Self {
        let len = self.rot.iter().map(|v| v * v).sum::<f32>().sqrt();
        if len > 0.0 && (len - 1.0).abs() > 1e-4 {
            self.rot = self.rot.map(|v| v / len);
        }
        self
    }

    fn write(&self, w: &mut W) {
        w.u64(self.model).f32s(&self.pos);
        for v in self.rot {
            w.f32(v);
        }
        w.f32s(&self.vel).u16(self.health as u16).u8(self.steering as u8).u8(self.flags);
    }

    fn read(r: &mut R) -> Option<Self> {
        let s = Self {
            model: r.u64()?,
            pos: r.f32s()?,
            rot: [r.f32()?, r.f32()?, r.f32()?, r.f32()?],
            vel: r.f32s()?,
            health: r.u16()? as i16,
            steering: r.u8()? as i8,
            flags: r.u8()?,
        };
        s.is_valid().then(|| s.normalised())
    }
}

/// client → server: join.
#[derive(Clone, Debug, PartialEq)]
pub struct Hello {
    pub nonce: u32,
    pub name: String,
    /// [`caps`] bits: what this client asks for (0 from builds before it).
    pub caps: u8,
}

/// server → client: joined.
#[derive(Clone, Debug, PartialEq)]
pub struct Welcome {
    pub nonce: u32,
    pub session: u32,
    pub player_id: u16,
    pub tick_rate: u8,
    pub server_time: u32,
    pub info: ServerInfo,
    pub stream_radius: u16,
    pub server_name: String,
    /// [`caps`] bits: what this server does (0 from servers before it).
    pub caps: u8,
    /// With [`caps::PLAYER_UPDATES`]: player states a second to send (0 from servers before it:
    /// send at `tick_rate`).
    pub player_rate: u8,
}

/// server → client ([`PKT_PLAYER_UPDATE`]): one other player's state, sent the moment the server
/// accepted it, only to clients that asked ([`caps::PLAYER_UPDATES`]) and are within the stream
/// radius. The same state also goes in the next snapshot, as for every client.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerUpdate {
    /// The server time it arrived (and was passed on) at.
    pub server_time: u32,
    pub id: u16,
    /// The seq of the `STATE` it came in.
    pub seq: u16,
    pub state: PlayerState,
    /// The extension records that `STATE` carried (less what only the server reads).
    pub ext: Vec<u8>,
}

/// What a kill / wreck event says happened ([`LifeEvent::kind`]).
pub mod life {
    /// A person killed.
    pub const KILLED: u8 = 1;
    /// A car wrecked (its engine dead).
    pub const WRECKED: u8 = 2;
    /// A car blown up.
    pub const EXPLODED: u8 = 3;

    /// A kind this build knows (others are dropped by readers, so kinds can be added).
    pub fn known(kind: u8) -> bool {
        matches!(kind, KILLED | WRECKED | EXPLODED)
    }

    /// The kind is about a car.
    pub fn is_car(kind: u8) -> bool {
        matches!(kind, WRECKED | EXPLODED)
    }
}

/// One kill or wreck the sender's player did to its own game's people or cars (not copies of
/// shared traffic): what, of which model, where.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LifeEvent {
    /// The sender's id for it, the same in a resend (receivers apply each id once).
    pub id: u16,
    /// [`life`] kind.
    pub kind: u8,
    /// The person's or car's model hash.
    pub model: u64,
    pub pos: [f32; 3],
}

impl LifeEvent {
    pub const SIZE: usize = 23;

    /// A kind this build knows, a model, and a finite position in range.
    pub fn is_valid(&self) -> bool {
        life::known(self.kind) && self.model != 0 && self.pos.iter().all(|v| v.is_finite() && v.abs() <= MAX_COORD)
    }

    fn write(&self, w: &mut W) {
        w.u16(self.id).u8(self.kind).u64(self.model).f32s(&self.pos);
    }

    fn read(r: &mut R) -> Option<Self> {
        Some(Self { id: r.u16()?, kind: r.u8()?, model: r.u64()?, pos: r.f32s()? })
    }
}

/// [`PKT_LIFE`]: kill / wreck events. From a client: its session and `from` 0; from the server:
/// session 0 and `from` = the player who saw them.
#[derive(Clone, Debug, PartialEq)]
pub struct LifeEvents {
    pub session: u32,
    pub from: u16,
    pub events: Vec<LifeEvent>,
}

impl LifeEvents {
    fn write(&self, w: &mut W) {
        let n = self.events.len().min(MAX_LIFE_EVENTS);
        w.u32(self.session).u16(self.from).u8(n as u8);
        for e in &self.events[..n] {
            e.write(w);
        }
    }

    /// Events of kinds this build does not know, or with impossible numbers, are left out.
    fn read(r: &mut R) -> Option<Self> {
        let (session, from, n) = (r.u32()?, r.u16()?, usize::from(r.u8()?));
        if n > MAX_LIFE_EVENTS {
            return None;
        }
        let mut events = Vec::with_capacity(n);
        for _ in 0..n {
            // Not `?` on the position alone: a non-finite float ends the read (malformed).
            let e = LifeEvent::read(r)?;
            if e.is_valid() {
                events.push(e);
            }
        }
        Some(Self { session, from, events })
    }
}

/// client → server: the player's state, every tick.
#[derive(Clone, Debug, PartialEq)]
pub struct StateMsg {
    pub session: u32,
    pub seq: u16,
    /// The player's own time and weather (the server uses the lead player's in `world = lead`).
    pub world: World,
    pub state: PlayerState,
    /// Extension records ([`ext`]).
    pub ext: Vec<u8>,
}

/// client → server: a car this client controls (or registers, with `vehicle_id` 0), every tick.
#[derive(Clone, Debug, PartialEq)]
pub struct VehicleMsg {
    pub session: u32,
    pub seq: u16,
    pub vehicle_id: u16,
    /// The client's own id for the car (1-65535), for registering it.
    pub local_id: u16,
    pub state: VehicleState,
    pub ext: Vec<u8>,
}

/// Another player in a snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerEntry {
    pub id: u16,
    /// Their last accepted `STATE` seq: a new state only when it changes.
    pub seq: u16,
    pub name: String,
    pub state: PlayerState,
    pub ext: Vec<u8>,
}

/// A car in a snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct VehicleEntry {
    pub id: u16,
    /// Who simulates it (0 = nobody). A client simulates the cars whose controller is itself.
    pub controller: u16,
    /// The controller's last accepted seq for it.
    pub seq: u16,
    pub state: VehicleState,
    pub ext: Vec<u8>,
}

/// server → client: one tick of what is near the player (one part of it, when split).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub tick: u32,
    /// Milliseconds since the server started (wraps after 49 days).
    pub server_time: u32,
    /// This packet's index among `parts` packets of the same tick.
    pub part: u8,
    pub parts: u8,
    pub info: ServerInfo,
    /// The time and weather to apply, when the server sets this player's world.
    pub world: Option<World>,
    pub players: Vec<PlayerEntry>,
    pub vehicles: Vec<VehicleEntry>,
}

/// Bytes before the entries of a snapshot packet (header, fields, two counts).
const SNAPSHOT_HEAD: usize = HEADER_SIZE + 19 + 2;

impl Snapshot {
    /// The cars in this snapshot that `player_id` controls.
    pub fn controlled_by(&self, player_id: u16) -> impl Iterator<Item = &VehicleEntry> {
        self.vehicles.iter().filter(move |v| player_id != 0 && v.controller == player_id)
    }

    fn write_head(&self, w: &mut W, part: u8, parts: u8) {
        w.header(PKT_SNAPSHOT).u32(self.tick).u32(self.server_time).u8(part).u8(parts);
        w.u8(self.info.players).u8(self.info.max_players);
        let world = self.world.unwrap_or(World { hour: 0, minute: 0, weather: -1 });
        w.u8(u8::from(self.world.is_some())).u8(world.hour).u8(world.minute).i32(world.weather);
    }

    fn player_bytes(e: &PlayerEntry) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(64 + e.ext.len()));
        w.u16(e.id).u16(e.seq).name(&e.name);
        e.state.write(&mut w);
        w.ext16(&e.ext);
        w.0
    }

    fn vehicle_bytes(e: &VehicleEntry) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(64 + e.ext.len()));
        w.u16(e.id).u16(e.controller).u16(e.seq);
        e.state.write(&mut w);
        w.ext16(&e.ext);
        w.0
    }

    /// The whole snapshot as packets of at most [`COOP_MAX_PACKET`] bytes (at least one), each
    /// with its `part` and the number of `parts`. `self.part` and `self.parts` are ignored.
    pub fn encode_split(&self) -> Vec<Vec<u8>> {
        let players: Vec<Vec<u8>> = self.players.iter().map(Self::player_bytes).collect();
        let vehicles: Vec<Vec<u8>> = self.vehicles.iter().map(Self::vehicle_bytes).collect();
        // Fill packets in order: players first, then cars. Every entry fits an empty packet,
        // because names and extension records are capped.
        let mut cuts: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> = Vec::new();
        let (mut p, mut v) = (0usize, 0usize);
        loop {
            let (p0, v0) = (p, v);
            let mut size = SNAPSHOT_HEAD;
            while p < players.len() && p - p0 < 255 && size + players[p].len() <= COOP_MAX_PACKET {
                size += players[p].len();
                p += 1;
            }
            if p == players.len() {
                while v < vehicles.len() && v - v0 < 255 && size + vehicles[v].len() <= COOP_MAX_PACKET {
                    size += vehicles[v].len();
                    v += 1;
                }
            }
            cuts.push((p0..p, v0..v));
            if (p == players.len() && v == vehicles.len()) || cuts.len() == 255 {
                break;
            }
        }
        let parts = cuts.len() as u8;
        cuts.into_iter()
            .enumerate()
            .map(|(i, (pr, vr))| {
                let mut w = W(Vec::with_capacity(COOP_MAX_PACKET));
                self.write_head(&mut w, i as u8, parts);
                w.u8(pr.len() as u8);
                for b in &players[pr] {
                    w.bytes(b);
                }
                w.u8(vr.len() as u8);
                for b in &vehicles[vr] {
                    w.bytes(b);
                }
                w.0
            })
            .collect()
    }

    fn read(r: &mut R) -> Option<Self> {
        let mut s = Self {
            tick: r.u32()?,
            server_time: r.u32()?,
            part: r.u8()?,
            parts: r.u8()?,
            info: ServerInfo { players: r.u8()?, max_players: r.u8()? },
            ..Self::default()
        };
        let (flags, hour, minute, weather) = (r.u8()?, r.u8()?, r.u8()?, r.i32()?);
        if flags & 1 != 0 {
            s.world = Some(World { hour: hour.min(23), minute: minute.min(59), weather });
        }
        for _ in 0..r.u8()? {
            let (id, seq, name) = (r.u16()?, r.u16()?, r.name()?);
            let state = PlayerState::read(r)?;
            s.players.push(PlayerEntry { id, seq, name, state, ext: r.ext16()? });
        }
        for _ in 0..r.u8()? {
            let (id, controller, seq) = (r.u16()?, r.u16()?, r.u16()?);
            let state = VehicleState::read(r)?;
            s.vehicles.push(VehicleEntry { id, controller, seq, state, ext: r.ext16()? });
        }
        Some(s)
    }
}

/// Why a buffer is not a packet this build can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Not a co-op packet at all.
    NotOurs,
    /// A co-op packet of another protocol version (the version it carries).
    Version(u8),
    /// Ours, but cut short, of an unknown kind, or with impossible numbers.
    Malformed,
}

/// Every v2 packet.
#[derive(Clone, Debug, PartialEq)]
pub enum Packet {
    Hello(Hello),
    State(StateMsg),
    Bye { session: u32 },
    VehicleState(VehicleMsg),
    Welcome(Welcome),
    Kick(DisconnectReason),
    /// One snapshot packet. To send a whole snapshot, use [`Snapshot::encode_split`].
    Snapshot(Snapshot),
    VehicleAssign { local_id: u16, vehicle_id: u16 },
    TrafficReport(TrafficReport),
    Traffic(TrafficMsg),
    TrafficRole(TrafficRole),
    TrafficHits(TrafficHits),
    /// Police: the sender's dispatched units (same layout as a traffic report).
    DispatchReport(TrafficReport),
    /// Police: a player's dispatched units (same layout as traffic; `owner` = that player).
    Dispatch(TrafficMsg),
    /// Another player's state, passed on at once (to clients that asked).
    PlayerUpdate(PlayerUpdate),
    /// Kill / wreck events (both ways, only with [`caps::LIFE_EVENTS`]).
    Life(LifeEvents),
}

/// The version byte of a `MYCP` packet of any version.
pub fn peek_version(buf: &[u8]) -> Option<u8> {
    (buf.len() >= HEADER_SIZE && buf[0..4] == COOP_MAGIC).then(|| buf[4])
}

impl Packet {
    pub fn kind(&self) -> u8 {
        match self {
            Self::Hello(_) => PKT_HELLO,
            Self::State(_) => PKT_STATE,
            Self::Bye { .. } => PKT_BYE,
            Self::VehicleState(_) => PKT_VEHICLE_STATE,
            Self::Welcome(_) => PKT_WELCOME,
            Self::Kick(_) => PKT_KICK,
            Self::Snapshot(_) => PKT_SNAPSHOT,
            Self::VehicleAssign { .. } => PKT_VEHICLE_ASSIGN,
            Self::TrafficReport(_) => PKT_TRAFFIC_REPORT,
            Self::Traffic(_) => PKT_TRAFFIC,
            Self::TrafficRole(_) => PKT_TRAFFIC_ROLE,
            Self::TrafficHits(_) => PKT_TRAFFIC_HIT,
            Self::DispatchReport(_) => PKT_DISPATCH_REPORT,
            Self::Dispatch(_) => PKT_DISPATCH,
            Self::PlayerUpdate(_) => PKT_PLAYER_UPDATE,
            Self::Life(_) => PKT_LIFE,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(128));
        match self {
            Self::Snapshot(s) => {
                s.write_head(&mut w, s.part, s.parts);
                w.u8(s.players.len().min(255) as u8);
                for e in s.players.iter().take(255) {
                    w.bytes(&Snapshot::player_bytes(e));
                }
                w.u8(s.vehicles.len().min(255) as u8);
                for e in s.vehicles.iter().take(255) {
                    w.bytes(&Snapshot::vehicle_bytes(e));
                }
                return w.0;
            }
            _ => {
                w.header(self.kind());
            }
        }
        match self {
            Self::Hello(h) => {
                // The capability byte goes last: builds before it stop reading at the name.
                w.u32(h.nonce).name(&h.name).u8(h.caps);
            }
            Self::State(s) => {
                w.u32(s.session).u16(s.seq).u8(s.world.hour).u8(s.world.minute).i32(s.world.weather);
                s.state.write(&mut w);
                w.bytes(ext::fit(&s.ext, MAX_EXT));
            }
            Self::Bye { session } => {
                w.u32(*session);
            }
            Self::VehicleState(v) => {
                w.u32(v.session).u16(v.seq).u16(v.vehicle_id).u16(v.local_id);
                v.state.write(&mut w);
                w.bytes(ext::fit(&v.ext, MAX_EXT));
            }
            Self::Welcome(m) => {
                w.u32(m.nonce).u32(m.session).u16(m.player_id).u8(m.tick_rate).u32(m.server_time);
                w.u8(m.info.players).u8(m.info.max_players).u16(m.stream_radius).name(&m.server_name);
                // Builds before these stop reading at the name.
                w.u8(m.caps).u8(m.player_rate);
            }
            Self::Kick(reason) => {
                w.u8(*reason as u8);
            }
            Self::VehicleAssign { local_id, vehicle_id } => {
                w.u16(*local_id).u16(*vehicle_id);
            }
            Self::TrafficReport(t) | Self::DispatchReport(t) => {
                w.u32(t.session).u16(t.seq);
                match t.kind {
                    ListKind::Whole => traffic::write_lists(&mut w, &t.cars, t.peds.as_deref(), COOP_MAX_PACKET - traffic::REPORT_HEAD),
                    k => traffic::write_lists_v2(&mut w, k, &t.cars, t.peds.as_deref(), COOP_MAX_PACKET - traffic::REPORT_HEAD),
                }
            }
            Self::Traffic(t) | Self::Dispatch(t) => {
                w.u32(t.server_time).u16(t.owner).u16(t.seq);
                match t.kind {
                    ListKind::Whole => traffic::write_lists(&mut w, &t.cars, t.peds.as_deref(), COOP_MAX_PACKET - traffic::MSG_HEAD),
                    k => traffic::write_lists_v2(&mut w, k, &t.cars, t.peds.as_deref(), COOP_MAX_PACKET - traffic::MSG_HEAD),
                }
            }
            Self::TrafficRole(t) => t.write(&mut w),
            Self::TrafficHits(h) => h.write(&mut w),
            Self::PlayerUpdate(u) => {
                w.u32(u.server_time).u16(u.id).u16(u.seq);
                u.state.write(&mut w);
                w.bytes(ext::fit(&u.ext, MAX_EXT));
            }
            Self::Life(l) => l.write(&mut w),
            Self::Snapshot(_) => unreachable!(),
        }
        w.0
    }

    /// Reads a packet of this protocol version. Fields added after the known ones are ignored.
    pub fn decode(buf: &[u8]) -> Result<Self, DecodeError> {
        let version = peek_version(buf).ok_or(DecodeError::NotOurs)?;
        if version != COOP_PROTO_VER {
            return Err(DecodeError::Version(version));
        }
        if buf.len() > COOP_MAX_PACKET {
            return Err(DecodeError::Malformed);
        }
        let mut r = R(buf, HEADER_SIZE);
        let rest = |r: &R| buf[r.1..].to_vec();
        let p = (|| {
            Some(match buf[5] {
                // A missing capability byte is a build before it: nothing asked.
                PKT_HELLO => Self::Hello(Hello { nonce: r.u32()?, name: r.name()?, caps: r.u8().unwrap_or(0) }),
                PKT_STATE => {
                    let (session, seq) = (r.u32()?, r.u16()?);
                    let world = World { hour: r.u8()?.min(23), minute: r.u8()?.min(59), weather: r.i32()? };
                    let state = PlayerState::read(&mut r)?;
                    Self::State(StateMsg { session, seq, world, state, ext: rest(&r) })
                }
                PKT_BYE => Self::Bye { session: r.u32()? },
                PKT_VEHICLE_STATE => {
                    let (session, seq, vehicle_id, local_id) = (r.u32()?, r.u16()?, r.u16()?, r.u16()?);
                    let state = VehicleState::read(&mut r)?;
                    Self::VehicleState(VehicleMsg { session, seq, vehicle_id, local_id, state, ext: rest(&r) })
                }
                PKT_WELCOME => Self::Welcome(Welcome {
                    nonce: r.u32()?,
                    session: r.u32()?,
                    player_id: r.u16()?,
                    tick_rate: r.u8()?,
                    server_time: r.u32()?,
                    info: ServerInfo { players: r.u8()?, max_players: r.u8()? },
                    stream_radius: r.u16()?,
                    server_name: r.name()?,
                    // Missing from servers before them: nothing offered.
                    caps: r.u8().unwrap_or(0),
                    player_rate: r.u8().unwrap_or(0),
                }),
                PKT_KICK => Self::Kick(DisconnectReason::from_u32(u32::from(r.u8()?)).unwrap_or(DisconnectReason::Unknown)),
                PKT_SNAPSHOT => Self::Snapshot(Snapshot::read(&mut r)?),
                PKT_VEHICLE_ASSIGN => Self::VehicleAssign { local_id: r.u16()?, vehicle_id: r.u16()? },
                PKT_TRAFFIC_REPORT => {
                    let (session, seq) = (r.u32()?, r.u16()?);
                    let (kind, cars, peds) = traffic::read_lists(&mut r)?;
                    Self::TrafficReport(TrafficReport { session, seq, kind, cars, peds })
                }
                PKT_TRAFFIC => {
                    let (server_time, owner, seq) = (r.u32()?, r.u16()?, r.u16()?);
                    let (kind, cars, peds) = traffic::read_lists(&mut r)?;
                    Self::Traffic(TrafficMsg { server_time, owner, seq, kind, cars, peds })
                }
                PKT_DISPATCH_REPORT => {
                    let (session, seq) = (r.u32()?, r.u16()?);
                    let (kind, cars, peds) = traffic::read_lists(&mut r)?;
                    Self::DispatchReport(TrafficReport { session, seq, kind, cars, peds })
                }
                PKT_DISPATCH => {
                    let (server_time, owner, seq) = (r.u32()?, r.u16()?, r.u16()?);
                    let (kind, cars, peds) = traffic::read_lists(&mut r)?;
                    Self::Dispatch(TrafficMsg { server_time, owner, seq, kind, cars, peds })
                }
                PKT_TRAFFIC_ROLE => Self::TrafficRole(TrafficRole::read(&mut r)?),
                PKT_TRAFFIC_HIT => Self::TrafficHits(TrafficHits::read(&mut r)?),
                PKT_PLAYER_UPDATE => {
                    let (server_time, id, seq) = (r.u32()?, r.u16()?, r.u16()?);
                    let state = PlayerState::read(&mut r)?;
                    Self::PlayerUpdate(PlayerUpdate { server_time, id, seq, state, ext: rest(&r) })
                }
                PKT_LIFE => Self::Life(LifeEvents::read(&mut r)?),
                _ => return None,
            })
        })();
        p.ok_or(DecodeError::Malformed)
    }
}

/// Extension records: a run of `[tag: u8][len: u8][len bytes]`. Unknown tags are skipped, so new
/// kinds of data can be added without breaking builds of the same protocol version.
pub mod ext {
    /// What the player is doing: [`crate::ActionState`] (every `STATE`).
    pub const TAG_ACTIONS: u8 = 1;
    /// How the player's character looks: [`crate::PedLooks`].
    pub const TAG_PED_LOOKS: u8 = 2;
    /// How a car looks: [`crate::VehLooks`] (on `VEHICLE_STATE`).
    pub const TAG_VEH_LOOKS: u8 = 3;
    /// The player's health: [`crate::PedStatus`] (every `STATE`).
    pub const TAG_PED_STATUS: u8 = 4;
    /// What was read from a car's game state: [`crate::VehStatus`] (every `VEHICLE_STATE`).
    pub const TAG_VEH_STATUS: u8 = 5;
    /// On `STATE`: the client knows the traffic packets ([`crate::traffic::capability`]: whether
    /// the player shares traffic). Not relayed.
    pub const TAG_TRAFFIC: u8 = 6;
    /// On a registering `VEHICLE_STATE`: the car was traffic ([`crate::TrafficLink`]). Not relayed.
    pub const TAG_TRAFFIC_LINK: u8 = 7;
    /// A car's radio state: [`crate::VehRadio`] (on `VEHICLE_STATE`).
    pub const TAG_VEH_RADIO: u8 = 8;
    /// Extra on-foot action state (vault/climb takeoff alignment): [`crate::ActionExtra`] (on `STATE`).
    pub const TAG_ACTION_EXTRA: u8 = 9;

    /// `ext` without the records of `tag`.
    pub fn without(ext: &[u8], tag: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(ext.len());
        for (t, b) in records(ext).filter(|(t, _)| *t != tag) {
            push(&mut out, t, b);
        }
        out
    }

    /// Appends one record (payloads over 255 bytes are not allowed and are dropped).
    pub fn push(ext: &mut Vec<u8>, tag: u8, payload: &[u8]) {
        if let Ok(len) = u8::try_from(payload.len()) {
            ext.push(tag);
            ext.push(len);
            ext.extend_from_slice(payload);
        }
    }

    /// Every complete record, in order.
    pub fn records(ext: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
        let mut i = 0usize;
        std::iter::from_fn(move || {
            let tag = *ext.get(i)?;
            let len = usize::from(*ext.get(i + 1)?);
            let body = ext.get(i + 2..i + 2 + len)?;
            i += 2 + len;
            Some((tag, body))
        })
    }

    /// The first record with `tag`.
    pub fn find(ext: &[u8], tag: u8) -> Option<&[u8]> {
        records(ext).find(|(t, _)| *t == tag).map(|(_, b)| b)
    }

    /// The leading whole records of `ext` that fit in `max` bytes.
    pub fn fit(ext: &[u8], max: usize) -> &[u8] {
        let mut end = 0usize;
        for (_, body) in records(ext) {
            let next = end + 2 + body.len();
            if next > max {
                break;
            }
            end = next;
        }
        &ext[..end]
    }

    /// `into` with every record of `newer` added, replacing records of the same tag (records are
    /// kept in tag order). Used by the server to keep the newest of each kind between snapshots.
    pub fn merge(into: &mut Vec<u8>, newer: &[u8]) {
        let mut all: Vec<(u8, Vec<u8>)> = records(into).map(|(t, b)| (t, b.to_vec())).collect();
        for (t, b) in records(newer) {
            match all.iter_mut().find(|(at, _)| *at == t) {
                Some(slot) => slot.1 = b.to_vec(),
                None => all.push((t, b.to_vec())),
            }
        }
        all.sort_by_key(|(t, _)| *t);
        into.clear();
        for (t, b) in all {
            push(into, t, &b);
        }
    }
}

/// Little-endian field writer.
struct W(Vec<u8>);
impl W {
    fn header(&mut self, kind: u8) -> &mut Self {
        self.0.extend_from_slice(&COOP_MAGIC);
        self.0.push(COOP_PROTO_VER);
        self.0.push(kind);
        self
    }
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn i32(&mut self, v: i32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn f32(&mut self, v: f32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn f32s(&mut self, v: &[f32; 3]) -> &mut Self {
        for x in v {
            self.f32(*x);
        }
        self
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }
    /// A u8 length and up to [`MAX_NAME_BYTES`] bytes of UTF-8 (cut at a character).
    fn name(&mut self, s: &str) -> &mut Self {
        let mut end = s.len().min(MAX_NAME_BYTES);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.u8(end as u8).bytes(&s.as_bytes()[..end])
    }
    /// A u16 length and the extension records that fit [`MAX_EXT`].
    fn ext16(&mut self, ext: &[u8]) -> &mut Self {
        let e = ext::fit(ext, MAX_EXT);
        self.u16(e.len() as u16).bytes(e)
    }
}

/// Little-endian field reader: `None` when the buffer runs out (or a float is not finite).
struct R<'a>(&'a [u8], usize);
impl R<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let b = self.0.get(self.1..self.1 + N)?;
        self.1 += N;
        b.try_into().ok()
    }
    fn slice(&mut self, n: usize) -> Option<&[u8]> {
        let b = self.0.get(self.1..self.1 + n)?;
        self.1 += n;
        Some(b)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    fn i32(&mut self) -> Option<i32> {
        self.take().map(i32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }
    fn f32(&mut self) -> Option<f32> {
        self.take().map(f32::from_le_bytes).filter(|v| v.is_finite())
    }
    fn f32s(&mut self) -> Option<[f32; 3]> {
        Some([self.f32()?, self.f32()?, self.f32()?])
    }
    fn name(&mut self) -> Option<String> {
        let n = usize::from(self.u8()?);
        Some(String::from_utf8_lossy(self.slice(n)?).into_owned())
    }
    fn ext16(&mut self) -> Option<Vec<u8>> {
        let n = usize::from(self.u16()?);
        self.slice(n).map(<[u8]>::to_vec)
    }
}

/// Action bits in [`ActionState::flags`]. Builds that do not know a bit ignore it.
pub mod act {
    /// Aiming a weapon (at [`crate::ActionState::aim_at`]).
    pub const AIMING: u32 = 1 << 0;
    /// Knocked over and flopping about (the game's own ragdoll state, in builds that read it).
    pub const RAGDOLL: u32 = 1 << 1;
    /// In the air after a jump.
    pub const IN_AIR: u32 = 1 << 2;
    /// The game says the player is firing (held for as long as its shooting flag is).
    pub const SHOOTING: u32 = 1 << 3;
    /// Swimming (on the surface or under water).
    pub const SWIMMING: u32 = 1 << 4;
    /// Swimming under water.
    pub const UNDER_WATER: u32 = 1 << 5;
    /// Dead (until they respawn).
    pub const DEAD: u32 = 1 << 6;
    /// Native `PED::IS_PED_JUMPING`.
    pub const JUMPING: u32 = 1 << 7;
    /// Native `PED::IS_PED_CLIMBING`.
    pub const CLIMBING: u32 = 1 << 8;
    /// Native `PED::IS_PED_VAULTING`.
    pub const VAULTING: u32 = 1 << 9;
    /// Native `PED::IS_PED_FALLING`.
    pub const FALLING: u32 = 1 << 10;
    /// Native `TASK::IS_PED_SPRINTING`.
    pub const SPRINTING: u32 = 1 << 11;
    /// Native `PED::IS_PED_RELOADING`.
    pub const RELOADING: u32 = 1 << 12;
    /// [`crate::ActionState::aim_at`] came from a live camera raycast hit (not the far fallback).
    pub const AIM_HIT: u32 = 1 << 13;
}

/// Emote bits in [`ActionState::anim_flags`].
pub mod anim {
    pub const LOOP: u8 = 1 << 0;
    pub const UPPER_BODY: u8 = 1 << 1;
    pub const HOLD_LAST: u8 = 1 << 2;
}

/// What a player is doing right now (sent in every `STATE`). One-off moves (a shot, a jump, a
/// punch, falling over) are counters that go up by one each time, so a lost packet loses none.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionState {
    /// [`act`] bits.
    pub flags: u32,
    /// Where they aim (world position), while aiming.
    pub aim_at: [f32; 3],
    /// Shots fired (the game's shooting flag coming on, or the weapon's next-shot timer moving on).
    pub shots: u16,
    pub jumps: u8,
    /// Times they fell over (the game's ragdoll state coming on).
    pub ragdolls: u8,
    pub melees: u8,
    /// 0 standing, 1 crouched, 2 low stealth, 3 alert, 4 prone (the stance the game's locomotion
    /// is in or going to, in builds that read it).
    pub stance: u8,
    /// Emote playing: clip dictionary and clip (0 = none), [`anim`] bits, and a counter that
    /// changes each time one is started (so the same emote twice plays twice).
    pub anim_dict: u32,
    pub anim_clip: u32,
    pub anim_flags: u8,
    pub anim_seq: u8,
    /// Walk style (movement style hash), 0 = the character's own.
    pub walk_style: u32,
    /// The player's wanted level, from builds that read it (None: an older build, or not read:
    /// unknown, never "not wanted"). Sent as one byte after the fields above, which builds before
    /// it never read.
    pub wanted: Option<WantedLevel>,
}

/// A player's wanted level as sent in [`ActionState::wanted`]: one byte, the stars (0 to
/// [`MAX_WANTED_STARS`]) in bits 0-6 and [`WantedLevel::COPIED`] in bit 7.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WantedLevel {
    pub stars: u8,
    /// These stars were copied from a friend (not earned in the sender's own game): others do
    /// not copy them on, so two friends never keep each other wanted.
    pub copied: bool,
}

impl WantedLevel {
    pub const COPIED: u8 = 0x80;

    pub fn to_byte(self) -> u8 {
        self.stars.min(MAX_WANTED_STARS) | if self.copied { Self::COPIED } else { 0 }
    }

    pub fn from_byte(b: u8) -> Self {
        Self { stars: (b & !Self::COPIED).min(MAX_WANTED_STARS), copied: b & Self::COPIED != 0 }
    }
}

impl ActionState {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(36));
        w.u32(self.flags).f32(self.aim_at[0]).f32(self.aim_at[1]).f32(self.aim_at[2]);
        w.u16(self.shots).u8(self.jumps).u8(self.ragdolls).u8(self.melees).u8(self.stance);
        w.u32(self.anim_dict).u32(self.anim_clip).u8(self.anim_flags).u8(self.anim_seq).u32(self.walk_style);
        if let Some(l) = self.wanted {
            w.u8(l.to_byte());
        }
        w.0
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = R(b, 0);
        Some(Self {
            flags: r.u32()?,
            aim_at: [r.f32()?, r.f32()?, r.f32()?],
            shots: r.u16()?,
            jumps: r.u8()?,
            ragdolls: r.u8()?,
            melees: r.u8()?,
            stance: r.u8()?,
            anim_dict: r.u32()?,
            anim_clip: r.u32()?,
            anim_flags: r.u8()?,
            anim_seq: r.u8()?,
            walk_style: r.u32()?,
            // Missing from builds before it: unknown.
            wanted: r.u8().map(WantedLevel::from_byte),
        })
    }
}

/// [`ActionExtra::have`] bits: which optional groups in [`ActionExtra`] are populated.
pub mod aextra {
    /// `climbs`, `climb_kind`, `climb_pos` and `climb_heading_deg` are valid.
    pub const CLIMB: u8 = 1 << 0;
}

/// Climb/vault kind carried in [`ActionExtra::climb_kind`].
pub mod climb_kind {
    pub const NONE: u8 = 0;
    pub const VAULT: u8 = 1;
    pub const CLIMB: u8 = 2;
}

/// Extra on-foot action data sent in [`ext::TAG_ACTION_EXTRA`] (`9`) on `STATE` so older v2
/// builds skip it cleanly while newer builds get exact vault/climb takeoff alignment.
///
/// Wire layout (19 bytes, little-endian, extensible at end via `have`):
/// `have u8`, `climbs u8`, `climb_kind u8`, `climb_pos [f32; 3]`, `climb_heading_deg f32`.
/// Trailing bytes are ignored by [`ActionExtra::from_bytes`] for forward compatibility.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionExtra {
    /// [`aextra`] bits.
    pub have: u8,
    /// Wrapping counter incremented on each `IS_PED_CLIMBING || IS_PED_VAULTING` rising edge.
    pub climbs: u8,
    /// [`climb_kind`] (`0 = none, 1 = vault, 2 = climb`).
    pub climb_kind: u8,
    /// World XYZ where the climb/vault started (for pre-climb ledge alignment).
    pub climb_pos: [f32; 3],
    /// Heading (degrees) facing the obstacle at climb/vault start.
    pub climb_heading_deg: f32,
}

impl ActionExtra {
    pub const SIZE: usize = 19;

    pub fn has(&self, bit: u8) -> bool {
        self.have & bit != 0
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(Self::SIZE));
        w.u8(self.have)
            .u8(self.climbs)
            .u8(self.climb_kind)
            .f32s(&self.climb_pos)
            .f32(self.climb_heading_deg);
        w.0
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = R(b, 0);
        Some(Self {
            have: r.u8()?,
            climbs: r.u8()?,
            climb_kind: r.u8()?,
            climb_pos: r.f32s()?,
            climb_heading_deg: r.f32()?,
        })
    }
}

/// How a player's character looks: the outfit, then the clothing items worn on top of it, each
/// packed as `item << 32 | variation`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PedLooks {
    /// Changes whenever the look changes, so others only re-dress on a change.
    pub version: u32,
    pub outfit: u32,
    pub items: Vec<u64>,
}

impl PedLooks {
    /// Items beyond this many are not sent (a record holds 255 bytes).
    pub const MAX_ITEMS: usize = 30;

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        let n = self.items.len().min(Self::MAX_ITEMS);
        w.u32(self.version).u32(self.outfit).u8(n as u8);
        for &i in &self.items[..n] {
            w.u64(i);
        }
        w.0
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = R(b, 0);
        let version = r.u32()?;
        let outfit = r.u32()?;
        let n = usize::from(r.u8()?);
        let items = (0..n).map(|_| r.u64()).collect::<Option<Vec<_>>>()?;
        Some(Self { version, outfit, items })
    }
}

/// How a car looks: every fitted part as `(slot, item)` pairs (paint and livery are parts too, in
/// their own slots), and, from builds that read the car's mod component, its mod kit and factory
/// preset.
///
/// Layout: version u32, livery i16, part count u8, the parts (slot u32, item u32 each), then
/// optionally [`VehKit`] (kit u32, preset u32). Readers from before the kit stop after the parts
/// and never see it, so the record stays readable by every v2 build both ways.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VehLooks {
    /// Changes whenever the look changes.
    pub version: u32,
    /// -1 = leave it alone. Builds that send [`VehLooks::kit`] always send -1: the byte older
    /// builds sent here turned out not to be the livery (the livery is the part in its slot).
    pub livery: i16,
    pub mods: Vec<(u32, u32)>,
    /// The car's mod kit and factory preset. `None` from builds before it (or for a car without
    /// a mod component). When it is set, `mods` is every part fitted to the car (up to
    /// [`VehLooks::MAX_MODS`]), so parts missing from it can be taken off a copy.
    pub kit: Option<VehKit>,
}

/// A car's mod kit and factory preset (a preset is a kit, parts and paint the game ships).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VehKit {
    pub kit: u32,
    /// 0 = no preset.
    pub preset: u32,
}

impl VehLooks {
    /// Parts beyond this many are not sent (a record holds 255 bytes: 7 + 30 × 8 + 8).
    pub const MAX_MODS: usize = 30;

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        let n = self.mods.len().min(Self::MAX_MODS);
        w.u32(self.version).u16(self.livery as u16).u8(n as u8);
        for &(c, i) in &self.mods[..n] {
            w.u32(c).u32(i);
        }
        if let Some(k) = self.kit {
            w.u32(k.kit).u32(k.preset);
        }
        w.0
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = R(b, 0);
        let version = r.u32()?;
        let livery = r.u16()? as i16;
        let n = usize::from(r.u8()?);
        let mods = (0..n).map(|_| Some((r.u32()?, r.u32()?))).collect::<Option<Vec<_>>>()?;
        // Optional, and only whole: a cut-off kit is no kit.
        let kit = match (r.u32(), r.u32()) {
            (Some(kit), Some(preset)) => Some(VehKit { kit, preset }),
            _ => None,
        };
        Some(Self { version, livery, mods, kit })
    }

    /// True when `mods` is known to be every part on the car: sent with the kit, and not cut at
    /// [`VehLooks::MAX_MODS`].
    pub fn parts_complete(&self) -> bool {
        self.kit.is_some() && self.mods.len() < Self::MAX_MODS
    }
}

/// A player's health as the game has it (sent with every `STATE` whose health could be read; no
/// record means "not read", never "dead").
///
/// Layout: health f32, max health f32. Bytes after them are ignored, so fields can be added at
/// the end.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PedStatus {
    pub health: f32,
    pub max_health: f32,
}

impl PedStatus {
    pub const SIZE: usize = 8;

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(Self::SIZE));
        w.f32(self.health).f32(self.max_health);
        w.0
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = R(b, 0);
        Some(Self { health: r.f32()?, max_health: r.f32()? })
    }

    /// Health as a share of the maximum (0..=1); None when the maximum is not positive.
    pub fn fraction(&self) -> Option<f32> {
        (self.max_health > 0.0).then(|| (self.health / self.max_health).clamp(0.0, 1.0))
    }
}

/// [`VehStatus::have`] bits: what the sender read from the game.
pub mod vstat {
    /// [`crate::vflag::ENGINE_ON`] is the engine's real state.
    pub const ENGINE: u8 = 1 << 0;
    /// [`crate::vflag::LIGHTS`], [`crate::vflag::HIGH_BEAMS`] and the raw light state were read.
    pub const LIGHTS: u8 = 1 << 1;
    /// [`crate::vflag::SIREN`] was read.
    pub const SIREN: u8 = 1 << 2;
    /// [`crate::vflag::HORN`] was read (only for a car with the sender at the wheel).
    pub const HORN: u8 = 1 << 3;
    /// The steering angle was read.
    pub const STEER: u8 = 1 << 4;
    /// Engine, body and petrol tank health were read.
    pub const DAMAGE: u8 = 1 << 5;
    /// [`crate::VehStatus::siren_state`] was read (police: the emergency light and siren state).
    pub const SIREN_STATE: u8 = 1 << 6;
    /// The driver's controls were read: [`crate::VehStatus::throttle`], `brake` and `handbrake`,
    /// with the steering in `steer` ([`STEER`] is always set with it). Only for a car with the
    /// sender at the wheel; builds before it never set it, and a record too short to hold the
    /// controls reads without it ([`crate::VehStatus::inputs`]).
    pub const INPUTS: u8 = 1 << 7;
}

/// A driver's controls, as the car's control-input component holds them
/// (docs/research/carinput/NOTES.md §2): steering as a fraction of full lock (−1 left .. 1),
/// throttle (−1..=1; cars that reverse on the brake keep it 0..=1), brake (0..=1) and handbrake.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VehInputs {
    pub steer: f32,
    pub throttle: f32,
    pub brake: f32,
    pub handbrake: bool,
}

impl VehInputs {
    /// Nothing pressed, wheel straight.
    pub const NEUTRAL: Self = Self { steer: 0.0, throttle: 0.0, brake: 0.0, handbrake: false };

    /// The same as it goes on the wire and comes back ([`VehStatus::set_inputs`]): steering
    /// exact (an f32) but within ±1, throttle in 1/127 steps (±1), brake in 1/255 steps (0..=1);
    /// not a number reads as 0.
    pub fn quantised(self) -> Self {
        Self {
            steer: if self.steer.is_finite() { self.steer.clamp(-1.0, 1.0) } else { 0.0 },
            throttle: unit_from_i8(steering_to_i8(self.throttle)),
            brake: health_from_u8(health_to_u8(self.brake)),
            handbrake: self.handbrake,
        }
    }
}

/// What a car's sender read from the game (sent with every `VEHICLE_STATE`): which parts of the
/// [`VehicleState`] are real, and what does not fit in it.
///
/// Layout: have u8 ([`vstat`] bits), steering f32 (a fraction of the car's full lock, as the game
/// gives it, not clamped), engine, body and petrol tank health u8 each (0..=255 for 0..=1), raw
/// headlight state u8 (the game's 3-bit value), then the siren state u8 (0-5; police builds,
/// [`vstat::SIREN_STATE`]; a 9-byte record from an older build reads as 0), then the driver's
/// controls ([`vstat::INPUTS`]): throttle i8 (−1..=1 × 127), brake u8 (0..=1 × 255), handbrake u8
/// (bit 0; the other bits are 0); a 10-byte record from an older build reads without them. Bytes
/// after them are ignored, so fields can be added at the end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VehStatus {
    pub have: u8,
    pub steer: f32,
    pub engine: u8,
    pub body: u8,
    pub petrol: u8,
    pub light_state: u8,
    /// The emergency light and siren state (0 = off, up to 5), as the game has it.
    pub siren_state: u8,
    /// The driver's throttle × 127 ([`vstat::INPUTS`]; 0 without it).
    pub throttle: i8,
    /// The driver's brake × 255 ([`vstat::INPUTS`]; 0 without it).
    pub brake: u8,
    /// The driver's handbrake is on ([`vstat::INPUTS`]; off without it).
    pub handbrake: bool,
}

impl Default for VehStatus {
    fn default() -> Self {
        Self {
            have: 0,
            steer: 0.0,
            engine: 255,
            body: 255,
            petrol: 255,
            light_state: 0,
            siren_state: 0,
            throttle: 0,
            brake: 0,
            handbrake: false,
        }
    }
}

impl VehStatus {
    pub const SIZE: usize = 13;

    pub fn has(&self, bit: u8) -> bool {
        self.have & bit != 0
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(Self::SIZE));
        w.u8(self.have).f32(self.steer).u8(self.engine).u8(self.body).u8(self.petrol).u8(self.light_state).u8(self.siren_state);
        w.u8(self.throttle as u8).u8(self.brake).u8(u8::from(self.handbrake));
        w.0
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = R(b, 0);
        let mut st = Self {
            have: r.u8()?,
            steer: r.f32()?,
            engine: r.u8()?,
            body: r.u8()?,
            petrol: r.u8()?,
            light_state: r.u8()?,
            ..Self::default()
        };
        st.siren_state = r.u8().unwrap_or(0);
        // The controls only count with their bit, and only whole: a record cut before them (an
        // older build) has none.
        match (r.u8(), r.u8(), r.u8()) {
            (Some(t), Some(b), Some(h)) if st.has(vstat::INPUTS) => (st.throttle, st.brake, st.handbrake) = (t as i8, b, h & 1 != 0),
            _ => st.have &= !vstat::INPUTS,
        }
        Some(st)
    }

    /// Sets the driver's controls: the steering in `steer` (with [`vstat::STEER`]) and the rest
    /// quantised, with [`vstat::INPUTS`].
    pub fn set_inputs(&mut self, i: VehInputs) {
        let q = i.quantised();
        self.have |= vstat::STEER | vstat::INPUTS;
        self.steer = q.steer;
        self.throttle = steering_to_i8(q.throttle);
        self.brake = health_to_u8(q.brake);
        self.handbrake = q.handbrake;
    }

    /// The driver's controls, when the sender read them ([`vstat::INPUTS`] and [`vstat::STEER`]):
    /// steering within ±1, throttle −1..=1, brake 0..=1.
    pub fn inputs(&self) -> Option<VehInputs> {
        (self.has(vstat::INPUTS) && self.has(vstat::STEER)).then(|| VehInputs {
            steer: if self.steer.is_finite() { self.steer.clamp(-1.0, 1.0) } else { 0.0 },
            throttle: unit_from_i8(self.throttle),
            brake: health_from_u8(self.brake),
            handbrake: self.handbrake,
        })
    }

    /// Engine, body and petrol tank health (0..=1).
    pub fn damage(&self) -> [f32; 3] {
        [self.engine, self.body, self.petrol].map(health_from_u8)
    }
}

/// [`VehRadio::flags`] bit: car radio is powered on.
pub const RADIO_ENABLED: u8 = 1 << 0;
/// [`VehRadio::flags`] bit: music track fields (`track_list_hash`, `track_sound_hash`,
/// `track_time_ms`) are valid.
pub const RADIO_HAS_TRACK: u8 = 1 << 1;

/// A car's radio state (sent in [`ext::TAG_VEH_RADIO`] on `VEHICLE_STATE`, on change and
/// periodically).
///
/// Layout (21 bytes, little-endian): `flags u8`, `station_hash u32`, `track_list_hash u32`,
/// `track_sound_hash u32`, `track_time_ms u32`, `sent_server_ms u32`. Bytes after the 21-byte
/// header are ignored by [`VehRadio::from_bytes`] for forward compatibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VehRadio {
    /// [`RADIO_ENABLED`] | [`RADIO_HAS_TRACK`].
    pub flags: u8,
    /// Active station JOAAT hash (`0` or `0x077E9145` `"OFF"` when off).
    pub station_hash: u32,
    /// Track list metadata hash (`[[track+0x2F0]+0x08]`, type `0x1C`), `0` if `!has_track()`.
    pub track_list_hash: u32,
    /// Track sound metadata hash (`[[track+0x2F8]+0x08]`, type `0x0F`), `0` if `!has_track()`.
    pub track_sound_hash: u32,
    /// Current playback position on the music track in milliseconds.
    pub track_time_ms: u32,
    /// Estimated server clock milliseconds when sampled (for latency compensation).
    pub sent_server_ms: u32,
}

impl VehRadio {
    pub const SIZE: usize = 21;

    pub fn enabled(&self) -> bool {
        self.flags & RADIO_ENABLED != 0
    }

    pub fn has_track(&self) -> bool {
        self.flags & RADIO_HAS_TRACK != 0
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(Self::SIZE));
        w.u8(self.flags)
            .u32(self.station_hash)
            .u32(self.track_list_hash)
            .u32(self.track_sound_hash)
            .u32(self.track_time_ms)
            .u32(self.sent_server_ms);
        w.0
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = R(b, 0);
        Some(Self {
            flags: r.u8()?,
            station_hash: r.u32()?,
            track_list_hash: r.u32()?,
            track_sound_hash: r.u32()?,
            track_time_ms: r.u32()?,
            sent_server_ms: r.u32()?,
        })
    }
}

/// A health share (0..=1) as one byte.
pub fn health_to_u8(h: f32) -> u8 {
    if h.is_finite() { (h.clamp(0.0, 1.0) * 255.0).round() as u8 } else { 0 }
}

/// One byte back to a health share (0..=1).
pub fn health_from_u8(b: u8) -> f32 {
    f32::from(b) / 255.0
}

/// The steering (a fraction of full lock), or any −1..=1 control such as the throttle, as one
/// byte ([`VehicleState::steering`], [`VehStatus::throttle`]): clamped to ±1, × 127.
pub fn steering_to_i8(angle: f32) -> i8 {
    if angle.is_finite() { (angle.clamp(-1.0, 1.0) * 127.0).round() as i8 } else { 0 }
}

/// One byte of [`steering_to_i8`] back to −1..=1 (−128, never sent, reads as −1).
pub fn unit_from_i8(v: i8) -> f32 {
    (f32::from(v) / 127.0).clamp(-1.0, 1.0)
}

/// An engine health share (0..=1) as [`VehicleState::health`] (0..=1000).
pub fn engine_health_to_i16(h: f32) -> i16 {
    if h.is_finite() { (h.clamp(0.0, 1.0) * 1000.0).round() as i16 } else { 0 }
}

/// A version number for a look: changes when anything in it changes (never 0).
pub fn looks_version(parts: impl IntoIterator<Item = u64>) -> u32 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.to_le_bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    ((h >> 32) as u32 ^ h as u32).max(1)
}

#[cfg(test)]
mod tests;
