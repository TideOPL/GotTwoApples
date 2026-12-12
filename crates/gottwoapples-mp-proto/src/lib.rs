// SPDX-License-Identifier: GPL-3.0-or-later
//! Wire protocol **v3** for **GotTwoApples MP** (`1.0.0`), shared by the game DLL, the dedicated
//! server, and the server browser / list service.
//!
//! Pure Rust with zero game or platform dependencies.
//!
//! # Wire Overview
//!
//! Every datagram is little-endian, at most [`MAX_PACKET_SIZE`] (1200) bytes, and starts with
//! the fixed 18-byte [`Header`]:
//!
//! | Offset | Size | Field |
//! | --- | --- | --- |
//! | 0 | 4 | Magic [`MAGIC`] (`G2MP`) |
//! | 4 | 1 | Protocol version ([`PROTO_VERSION`] = `3`) |
//! | 5 | 1 | [`PacketType`] discriminant |
//! | 6 | 2 | `seq`: wrapping `u16` sender packet sequence number |
//! | 8 | 2 | `ack`: latest received packet sequence number from peer |
//! | 10 | 4 | `ack_bits`: 32-bit ack bitfield (`bit i` = `ack - 1 - i` received) |
//! | 14 | 4 | `timestamp_ms`: sender monotonic timestamp in milliseconds |
//!
//! Packets carrying legacy v1/v2 magic (`MYCP`) or any other protocol version byte are rejected
//! with [`DecodeError::VersionMismatch`] and a human-readable diagnostic message.
//!
//! # Channels & Subsystems
//!
//! - **Connection & Browser** ([`conn`]): `Hello`, `Welcome`, `Refuse`, `Ping`, `Pong`, `Bye`,
//!   and unconnected `InfoRequest` / `InfoResponse` with 64-bit anti-spoof nonce.
//! - **Unreliable 30 Hz State** ([`player`], [`vehicle`]): immediate-relay [`PlayerState`]
//!   (with engine velocity, move-blend ratio, flags, discrete state enum) and [`VehicleState`]
//!   (with linear/angular velocity, class-gated [`DriverInputs`] or [`AircraftControls`], lights/siren/horn,
//!   and optional v2-compatible [`VehicleRadio`]).
//! - **Reliable Ordered Events** ([`events`]): [`ReliableChannel`] providing packet-level acks,
//!   RTT-based resends, sequence deduplication, and per-sender ordering for one-off gameplay events.
//! - **Authoritative Traffic Registry** ([`traffic`]): server-assigned stable net ids, ownership
//!   transfers, despawns, periodic generation digests, and compact quantized car/ped states.
//! - **Shared Client Math** ([`math`]): speed-scaled snap threshold `max(6.0, speed * 0.3)` and
//!   projective velocity blending.

pub mod conn;
pub mod events;
pub mod math;
pub mod player;
pub mod pose;
pub mod traffic;
pub mod vehicle;
pub mod wire;

use std::fmt;

pub use conn::{
    Bye, ByeReason, ClockSample, Hello, InfoRequest, InfoResponse, Ping, Pong, Refuse, RefuseReason,
    Welcome,
};
pub use events::{
    AdminCommand, EventPayload, INITIAL_RTO_MS, MAX_CHAT_BYTES, MAX_EVENTS_PER_PACKET,
    MAX_KICK_REASON_BYTES, MAX_PED_LOOKS_BYTES, MAX_PED_LOOKS_ITEMS, MAX_REORDER_WINDOW,
    MAX_RTO_MS, MAX_UNKNOWN_EVENT_BYTES, MAX_VEHICLE_LOOKS_BYTES, MAX_VEHICLE_LOOKS_PARTS,
    MAX_WEAPON_FIRE_BATCH, MIN_RTO_MS, PedLooksItem, PedLooksState, ReliableChannel, ReliableEvent,
    ReliableEventsMsg, VehicleLooksPart, VehicleLooksState, WeaponFireEntry, WorldState, anim,
    is_seq_acked, vlook_flag, wflag,
};
pub use math::{
    BlendedMotion, MIN_SNAP_THRESHOLD_M, SNAP_THRESHOLD_SPEED_FACTOR, heading_diff_deg,
    heading_from_quat, lerp_heading, nlerp, normalize_quat, projective_velocity_blend,
    projective_velocity_blend_accel, quat_angle_deg, quat_from_heading, snap_threshold,
    snap_threshold_from_vel, vec3_dist, vec3_len,
};
pub use player::{MAX_MOVE_BLEND_RATIO, PlayerDiscreteState, PlayerState, PlayerStateMsg, pflag};
pub use pose::{
    BoneRotation, ClothingPartPose, DEFAULT_BONE_DELTA_THRESHOLD_DEG, MAX_BONES_PER_PACKET,
    MAX_CLOTHING_BONES_PER_PART, MAX_CLOTHING_PARTS, MAX_PELVIS_DELTA_M, MAX_POSE_BONE_INDEX,
    PELVIS_DELTA_SCALE, PLAYER_POSE_FIXED_SIZE, POSE_BONE_SET_PALETTE_V1, POSE_KEYFRAME_INTERVAL,
    PlayerPoseMsg, RootPoseData, dequantize_pelvis_delta, pose_flag, quantize_pelvis_delta,
};
pub use traffic::{
    CompactCarState, CompactEntityState, CompactPedState, DespawnReason, EntityAdmitRequest,
    EntityAdmitted, EntityDespawn, EntityKind, EntityListDigest, EntityOwnerChange,
    EntityStateEntry, EntityStateMsg, MAX_DIGEST_IDS_PER_PACKET, MAX_ENTITY_STATES_PER_PACKET,
    tflag,
};
pub use vehicle::{
    AircraftControls, DriverInputs, LandingGearState, MAX_SIREN_STATE, RADIO_ENABLED,
    RADIO_HAS_TRACK, RADIO_HEARTBEAT_OFF_MS, RADIO_HEARTBEAT_ON_MS, RADIO_TIME_JUMP_MS,
    VehicleClass, VehicleControls, VehicleRadio, VehicleState, vflag,
};

/// Wire magic bytes for GotTwoApples MP v3 (`G2MP`).
pub const MAGIC: [u8; 4] = *b"G2MP";
/// Legacy v1/v2 co-op wire magic (`MYCP`), recognized so v3 peers emit a clear version-mismatch error.
pub const LEGACY_V2_MAGIC: [u8; 4] = *b"MYCP";
/// Protocol version number for GotTwoApples MP 1.0.0.
pub const PROTO_VERSION: u8 = 3;
/// Human-readable MP release version string.
pub const MP_VERSION: &str = "1.0.2";
/// Fixed header length in bytes (`magic[4] + ver[1] + type[1] + seq[2] + ack[2] + ack_bits[4] + ts[4]`).
pub const HEADER_SIZE: usize = 18;
/// Maximum UDP datagram size produced or accepted (MTU-safe).
pub const MAX_PACKET_SIZE: usize = 1200;

/// Default player state update rate (Hz).
pub const DEFAULT_PLAYER_TICK_HZ: u8 = 30;
/// Default vehicle state update rate (Hz).
pub const DEFAULT_VEHICLE_TICK_HZ: u8 = 30;
/// Default traffic entity state update rate (Hz).
pub const DEFAULT_TRAFFIC_TICK_HZ: u8 = 20;

/// Maximum UTF-8 byte length for player / host names.
pub const MAX_NAME_BYTES: usize = 32;
/// Maximum UTF-8 byte length for server names.
pub const MAX_SERVER_NAME_BYTES: usize = 64;
/// Maximum UTF-8 byte length for version strings.
pub const MAX_VERSION_BYTES: usize = 32;
/// Maximum UTF-8 byte length for refuse reason messages.
pub const MAX_REASON_BYTES: usize = 128;

/// Maximum allowed absolute coordinate on any world axis (metres).
pub const MAX_COORD: f32 = 100_000.0;
/// Maximum allowed linear velocity component on any axis (m/s).
pub const MAX_SPEED: f32 = 1_000.0;
/// Maximum allowed angular velocity component on any axis (rad/s).
pub const MAX_ANG_SPEED: f32 = 100.0;

/// Capability bitmask (`u32`) negotiated during `HELLO` / `WELCOME`.
pub mod caps {
    /// Reliable ordered event channel (`ReliableEvents`).
    pub const RELIABLE_EVENTS: u32 = 1 << 0;
    /// Server-authoritative traffic registry (`EntityAdmit*`, `EntityState`, `EntityOwnerChange`, `EntityDespawn`, `EntityListDigest`).
    pub const TRAFFIC_REGISTRY: u32 = 1 << 1;
    /// Aircraft control surface & landing gear sync in `VehicleState`.
    pub const AIRCRAFT_SYNC: u32 = 1 << 2;
    /// Vehicle radio sub-record sync in `VehicleState`.
    pub const VEHICLE_RADIO: u32 = 1 << 3;
    /// Text chat events over the reliable channel.
    pub const CHAT: u32 = 1 << 4;
    /// Authoritative world time/weather sync over the reliable channel.
    pub const WORLD_SYNC: u32 = 1 << 5;
    /// Real-time player MetaPed outfit & clothing sync over the reliable channel.
    pub const PED_LOOKS: u32 = 1 << 6;
    /// Real-time vehicle variant, livery, preset, and visual mod sync over the reliable channel.
    pub const VEHICLE_LOOKS: u32 = 1 << 7;
    /// Real-time 1:1 ped skeleton pose streaming (`PacketType::PlayerPose`).
    pub const PED_POSE: u32 = 1 << 8;
    /// Host/operator chat commands (`EventPayload::Admin`) handled by the server.
    pub const CHAT_COMMANDS: u32 = 1 << 9;
    /// All capabilities supported by MP v3 (backward-compatible with 1.0.1 via capability bits).
    pub const ALL_V3: u32 = RELIABLE_EVENTS
        | TRAFFIC_REGISTRY
        | AIRCRAFT_SYNC
        | VEHICLE_RADIO
        | CHAT
        | WORLD_SYNC
        | PED_LOOKS
        | VEHICLE_LOOKS
        | PED_POSE
        | CHAT_COMMANDS;
}

/// Returns `true` if wrapping 16-bit sequence `a` is strictly newer than `b`.
#[inline]
pub fn seq_newer(a: u16, b: u16) -> bool {
    let diff = a.wrapping_sub(b);
    diff != 0 && diff < 0x8000
}

/// Returns `true` if wrapping 16-bit sequence `a` is strictly older than `b`.
#[inline]
pub fn seq_older(a: u16, b: u16) -> bool {
    seq_newer(b, a)
}

/// Human-readable version mismatch message comparing our protocol version against a remote peer's.
pub fn version_mismatch_message(ours: u8, theirs: u8) -> String {
    if theirs > ours {
        format!(
            "Protocol version mismatch: remote speaks GotTwoApples MP v{theirs}, but this build speaks v{ours}. Update your build to connect."
        )
    } else if theirs < ours {
        format!(
            "Protocol version mismatch: remote speaks older protocol v{theirs}, but this build requires GotTwoApples MP v{ours}. Update the remote side."
        )
    } else {
        format!("Protocol versions match (v{ours}).")
    }
}

/// Peeks the protocol version byte of any `G2MP` (or legacy `MYCP`) datagram without decoding it.
pub fn peek_version(buf: &[u8]) -> Option<u8> {
    if buf.len() >= 5 && (buf[0..4] == MAGIC || buf[0..4] == LEGACY_V2_MAGIC) {
        Some(buf[4])
    } else {
        None
    }
}

/// Wire packet type discriminants carried in [`Header::packet_type`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PacketType {
    Hello = 1,
    Welcome = 2,
    Refuse = 3,
    Ping = 4,
    Pong = 5,
    Bye = 6,
    InfoRequest = 7,
    InfoResponse = 8,
    PlayerState = 9,
    VehicleState = 10,
    ReliableEvents = 11,
    EntityAdmitRequest = 12,
    EntityAdmitted = 13,
    EntityState = 14,
    EntityOwnerChange = 15,
    EntityDespawn = 16,
    EntityListDigest = 17,
    AckOnly = 18,
    PlayerPose = 19,
}

impl PacketType {
    /// Converts a wire byte into a [`PacketType`].
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => Self::Hello,
            2 => Self::Welcome,
            3 => Self::Refuse,
            4 => Self::Ping,
            5 => Self::Pong,
            6 => Self::Bye,
            7 => Self::InfoRequest,
            8 => Self::InfoResponse,
            9 => Self::PlayerState,
            10 => Self::VehicleState,
            11 => Self::ReliableEvents,
            12 => Self::EntityAdmitRequest,
            13 => Self::EntityAdmitted,
            14 => Self::EntityState,
            15 => Self::EntityOwnerChange,
            16 => Self::EntityDespawn,
            17 => Self::EntityListDigest,
            18 => Self::AckOnly,
            19 => Self::PlayerPose,
            _ => return None,
        })
    }
}

/// Fixed 18-byte common header present on every protocol v3 datagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// Protocol version byte (always [`PROTO_VERSION`] = 3 for v3 packets).
    pub version: u8,
    /// Packet payload type discriminant.
    pub packet_type: PacketType,
    /// Wrapping 16-bit sender packet sequence number.
    pub seq: u16,
    /// Latest packet sequence number received from the peer.
    pub ack: u16,
    /// 32-bit ack bitfield (`bit i` = `ack.wrapping_sub(1 + i)` received).
    pub ack_bits: u32,
    /// Sender's monotonic timestamp in milliseconds (wrapping `u32`).
    pub timestamp_ms: u32,
}

impl Header {
    /// Constructs a v3 header with [`PROTO_VERSION`].
    pub const fn new(
        packet_type: PacketType,
        seq: u16,
        ack: u16,
        ack_bits: u32,
        timestamp_ms: u32,
    ) -> Self {
        Self { version: PROTO_VERSION, packet_type, seq, ack, ack_bits, timestamp_ms }
    }

    pub(crate) fn write(&self, w: &mut wire::Writer) -> Result<(), EncodeError> {
        if self.version != PROTO_VERSION {
            return Err(EncodeError::InvalidValue("header version must be PROTO_VERSION (3)"));
        }
        w.bytes(&MAGIC)
            .u8(self.version)
            .u8(self.packet_type as u8)
            .u16(self.seq)
            .u16(self.ack)
            .u32(self.ack_bits)
            .u32(self.timestamp_ms);
        Ok(())
    }

    pub(crate) fn read(buf: &[u8]) -> Result<Self, DecodeError> {
        if buf.len() > MAX_PACKET_SIZE {
            return Err(DecodeError::Oversize { len: buf.len(), max: MAX_PACKET_SIZE });
        }
        if buf.len() < 5 {
            return Err(DecodeError::NotOurs);
        }
        if buf[0..4] == LEGACY_V2_MAGIC {
            return Err(DecodeError::VersionMismatch { found: buf[4], expected: PROTO_VERSION });
        }
        if buf[0..4] != MAGIC {
            return Err(DecodeError::NotOurs);
        }
        let version = buf[4];
        if version != PROTO_VERSION {
            return Err(DecodeError::VersionMismatch { found: version, expected: PROTO_VERSION });
        }
        if buf.len() < HEADER_SIZE {
            return Err(DecodeError::Truncated);
        }
        let packet_type = PacketType::from_u8(buf[5]).ok_or(DecodeError::UnknownPacketType(buf[5]))?;
        let seq = u16::from_le_bytes([buf[6], buf[7]]);
        let ack = u16::from_le_bytes([buf[8], buf[9]]);
        let ack_bits = u32::from_le_bytes([buf[10], buf[11], buf[12], buf[13]]);
        let timestamp_ms = u32::from_le_bytes([buf[14], buf[15], buf[16], buf[17]]);
        Ok(Self { version, packet_type, seq, ack, ack_bits, timestamp_ms })
    }
}

/// Errors returned when encoding a [`Packet`] fails validation or exceeds [`MAX_PACKET_SIZE`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncodeError {
    /// Encoded datagram would exceed [`MAX_PACKET_SIZE`] (1200 bytes).
    Oversize { len: usize, max: usize },
    /// A floating-point field is `NaN` or infinite.
    NonFiniteFloat,
    /// A string exceeds its maximum allowed byte length.
    StringTooLong { len: usize, max: usize },
    /// A batch contains more items than the protocol limit.
    TooManyItems { count: usize, max: usize },
    /// A field violates a protocol invariant (e.g. control/class mismatch, zero net id).
    InvalidValue(&'static str),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oversize { len, max } => {
                write!(f, "encoded packet is {len} bytes, exceeding max {max} bytes")
            }
            Self::NonFiniteFloat => write!(f, "cannot encode non-finite float (NaN/inf)"),
            Self::StringTooLong { len, max } => {
                write!(f, "string is {len} bytes, exceeding max {max} bytes")
            }
            Self::TooManyItems { count, max } => {
                write!(f, "batch has {count} items, exceeding max {max}")
            }
            Self::InvalidValue(msg) => write!(f, "invalid value: {msg}"),
        }
    }
}

impl std::error::Error for EncodeError {}

/// Errors returned when decoding raw bytes into a [`Packet`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Buffer does not carry our magic prefix (or is shorter than 5 bytes).
    NotOurs,
    /// Packet is a GotTwoApples packet of a different protocol version.
    VersionMismatch { found: u8, expected: u8 },
    /// Buffer exceeds [`MAX_PACKET_SIZE`] (1200 bytes).
    Oversize { len: usize, max: usize },
    /// Buffer ended unexpectedly before all fields could be read.
    Truncated,
    /// Packet type discriminant is not recognized in v3.
    UnknownPacketType(u8),
    /// Field data failed validation (non-finite float, out-of-range value, bad UTF-8, etc.).
    Malformed(&'static str),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOurs => write!(f, "datagram does not match GotTwoApples MP magic"),
            Self::VersionMismatch { found, expected } => {
                f.write_str(&version_mismatch_message(*expected, *found))
            }
            Self::Oversize { len, max } => {
                write!(f, "datagram is {len} bytes, exceeding max {max} bytes")
            }
            Self::Truncated => write!(f, "datagram truncated before end of packet"),
            Self::UnknownPacketType(t) => write!(f, "unknown MP v3 packet type {t}"),
            Self::Malformed(msg) => write!(f, "malformed MP v3 packet: {msg}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Typed payload of a protocol v3 [`Packet`].
#[derive(Clone, Debug, PartialEq)]
pub enum Payload {
    Hello(Hello),
    Welcome(Welcome),
    Refuse(Refuse),
    Ping(Ping),
    Pong(Pong),
    Bye(Bye),
    InfoRequest(InfoRequest),
    InfoResponse(InfoResponse),
    PlayerState(PlayerStateMsg),
    VehicleState(VehicleState),
    ReliableEvents(ReliableEventsMsg),
    EntityAdmitRequest(EntityAdmitRequest),
    EntityAdmitted(EntityAdmitted),
    EntityState(EntityStateMsg),
    EntityOwnerChange(EntityOwnerChange),
    EntityDespawn(EntityDespawn),
    EntityListDigest(EntityListDigest),
    AckOnly,
    PlayerPose(PlayerPoseMsg),
}

impl Payload {
    /// Returns the matching [`PacketType`] discriminant for this payload variant.
    pub fn packet_type(&self) -> PacketType {
        match self {
            Self::Hello(_) => PacketType::Hello,
            Self::Welcome(_) => PacketType::Welcome,
            Self::Refuse(_) => PacketType::Refuse,
            Self::Ping(_) => PacketType::Ping,
            Self::Pong(_) => PacketType::Pong,
            Self::Bye(_) => PacketType::Bye,
            Self::InfoRequest(_) => PacketType::InfoRequest,
            Self::InfoResponse(_) => PacketType::InfoResponse,
            Self::PlayerState(_) => PacketType::PlayerState,
            Self::VehicleState(_) => PacketType::VehicleState,
            Self::ReliableEvents(_) => PacketType::ReliableEvents,
            Self::EntityAdmitRequest(_) => PacketType::EntityAdmitRequest,
            Self::EntityAdmitted(_) => PacketType::EntityAdmitted,
            Self::EntityState(_) => PacketType::EntityState,
            Self::EntityOwnerChange(_) => PacketType::EntityOwnerChange,
            Self::EntityDespawn(_) => PacketType::EntityDespawn,
            Self::EntityListDigest(_) => PacketType::EntityListDigest,
            Self::AckOnly => PacketType::AckOnly,
            Self::PlayerPose(_) => PacketType::PlayerPose,
        }
    }
}

/// Complete protocol v3 datagram: 18-byte [`Header`] plus typed [`Payload`].
#[derive(Clone, Debug, PartialEq)]
pub struct Packet {
    pub header: Header,
    pub payload: Payload,
}

impl Packet {
    /// Creates a new v3 packet whose header `version` and `packet_type` match `payload`.
    pub fn new(seq: u16, ack: u16, ack_bits: u32, timestamp_ms: u32, payload: Payload) -> Self {
        let header = Header::new(payload.packet_type(), seq, ack, ack_bits, timestamp_ms);
        Self { header, payload }
    }

    /// Encodes the packet into little-endian wire bytes, verifying all invariants and enforcing
    /// `bytes.len() <= MAX_PACKET_SIZE` (1200 bytes).
    pub fn encode(&self) -> Result<Vec<u8>, EncodeError> {
        if self.header.packet_type != self.payload.packet_type() {
            return Err(EncodeError::InvalidValue("header packet_type does not match payload"));
        }
        let mut w = wire::Writer::with_capacity(128);
        self.header.write(&mut w)?;
        match &self.payload {
            Payload::Hello(m) => m.write(&mut w)?,
            Payload::Welcome(m) => m.write(&mut w)?,
            Payload::Refuse(m) => m.write(&mut w)?,
            Payload::Ping(m) => m.write(&mut w),
            Payload::Pong(m) => m.write(&mut w),
            Payload::Bye(m) => m.write(&mut w),
            Payload::InfoRequest(m) => m.write(&mut w),
            Payload::InfoResponse(m) => m.write(&mut w)?,
            Payload::PlayerState(m) => m.write(&mut w)?,
            Payload::VehicleState(m) => m.write(&mut w)?,
            Payload::ReliableEvents(m) => m.write(&mut w)?,
            Payload::EntityAdmitRequest(m) => m.write(&mut w)?,
            Payload::EntityAdmitted(m) => m.write(&mut w)?,
            Payload::EntityState(m) => m.write(&mut w)?,
            Payload::EntityOwnerChange(m) => m.write(&mut w)?,
            Payload::EntityDespawn(m) => m.write(&mut w)?,
            Payload::EntityListDigest(m) => m.write(&mut w)?,
            Payload::AckOnly => {}
            Payload::PlayerPose(m) => m.write(&mut w)?,
        }
        w.into_bytes()
    }

    /// Decodes a protocol v3 packet from raw datagram bytes. Never panics on untrusted input.
    pub fn decode(buf: &[u8]) -> Result<Self, DecodeError> {
        let header = Header::read(buf)?;
        let mut r = wire::Reader::new(buf, HEADER_SIZE);
        let payload = match header.packet_type {
            PacketType::Hello => Payload::Hello(Hello::read(&mut r)?),
            PacketType::Welcome => Payload::Welcome(Welcome::read(&mut r)?),
            PacketType::Refuse => Payload::Refuse(Refuse::read(&mut r)?),
            PacketType::Ping => Payload::Ping(Ping::read(&mut r)?),
            PacketType::Pong => Payload::Pong(Pong::read(&mut r)?),
            PacketType::Bye => Payload::Bye(Bye::read(&mut r)?),
            PacketType::InfoRequest => Payload::InfoRequest(InfoRequest::read(&mut r)?),
            PacketType::InfoResponse => Payload::InfoResponse(InfoResponse::read(&mut r)?),
            PacketType::PlayerState => Payload::PlayerState(PlayerStateMsg::read(&mut r)?),
            PacketType::VehicleState => Payload::VehicleState(VehicleState::read(&mut r)?),
            PacketType::ReliableEvents => Payload::ReliableEvents(ReliableEventsMsg::read(&mut r)?),
            PacketType::EntityAdmitRequest => {
                Payload::EntityAdmitRequest(EntityAdmitRequest::read(&mut r)?)
            }
            PacketType::EntityAdmitted => Payload::EntityAdmitted(EntityAdmitted::read(&mut r)?),
            PacketType::EntityState => Payload::EntityState(EntityStateMsg::read(&mut r)?),
            PacketType::EntityOwnerChange => {
                Payload::EntityOwnerChange(EntityOwnerChange::read(&mut r)?)
            }
            PacketType::EntityDespawn => Payload::EntityDespawn(EntityDespawn::read(&mut r)?),
            PacketType::EntityListDigest => {
                Payload::EntityListDigest(EntityListDigest::read(&mut r)?)
            }
            PacketType::AckOnly => Payload::AckOnly,
            PacketType::PlayerPose => Payload::PlayerPose(PlayerPoseMsg::read(&mut r)?),
        };
        r.finish()?;
        Ok(Self { header, payload })
    }
}

#[cfg(test)]
mod tests;
