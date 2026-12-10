// SPDX-License-Identifier: GPL-3.0-or-later
//! Server-authoritative traffic registry packets with compact quantized encodings:
//! - [`EntityAdmitRequest`] (owner -> server: propose a new car or ped)
//! - [`EntityAdmitted`] (server -> clients: assign stable net id)
//! - [`EntityStateMsg`] (owner -> server -> others: compact batched car/ped state)
//! - [`EntityOwnerChange`] (server -> clients: transfer simulation ownership)
//! - [`EntityDespawn`] (server -> clients: despawn with reason)
//! - [`EntityListDigest`] (server -> clients: periodic net id list + generation for resync)

use crate::wire::{
    Reader, Writer, dequantize_heading_u16, dequantize_pos_i24, dequantize_quat_48,
    dequantize_unit_i8, dequantize_vel_i16, quantize_heading_u16, quantize_pos_i24,
    quantize_quat_48, quantize_unit_i8, quantize_vel_i16, valid_pos, valid_vel,
    validate_and_normalize_quat,
};
use crate::{DecodeError, EncodeError, HEADER_SIZE, MAX_PACKET_SIZE};

/// Maximum net ids carried in a single [`EntityListDigest`] packet
/// (`18 + 8 + 256 * 4 = 1050 <= 1200` bytes).
pub const MAX_DIGEST_IDS_PER_PACKET: usize = 256;

/// Maximum compact entity state entries carried in a single [`EntityStateMsg`] packet.
/// Even if all entries are cars (`4 + 1 + 24 = 29` bytes each), `18 + 1 + 40 * 29 = 1179 <= 1200`.
pub const MAX_ENTITY_STATES_PER_PACKET: usize = 40;

/// Kind of entity tracked by the traffic registry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum EntityKind {
    #[default]
    Vehicle = 0,
    Ped = 1,
}

impl EntityKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Vehicle,
            1 => Self::Ped,
            _ => return None,
        })
    }
}

/// Bit flags for compact traffic vehicles and pedestrians.
pub mod tflag {
    /// Vehicle is parked (stationary, no active driver) / ped is stationary.
    pub const PARKED: u8 = 1 << 0;
    /// Vehicle has a driver ped / ped is inside a vehicle.
    pub const HAS_DRIVER: u8 = 1 << 1;
    /// Wrecked vehicle or dead pedestrian.
    pub const DEAD: u8 = 1 << 2;
    /// Headlights on (vehicles) or ragdolling (peds).
    pub const LIGHTS_OR_RAGDOLL: u8 = 1 << 3;
    /// Emergency siren active (vehicles) or in combat (peds).
    pub const SIREN_OR_COMBAT: u8 = 1 << 4;
    /// Law enforcement vehicle or cop ped.
    pub const LAW: u8 = 1 << 5;
    /// Burning / on fire.
    pub const ON_FIRE: u8 = 1 << 6;
    /// Exploded (vehicles) or fleeing (peds).
    pub const EXPLODED_OR_FLEEING: u8 = 1 << 7;
}

/// Compact quantized state of a traffic vehicle (**24 bytes** on the wire).
///
/// Quantization precision bounds:
/// - `pos`: 3 x signed 24-bit at `1/64 m` -> error `<= 0.0078125 m` (< 8 mm), range `±100,000 m`
/// - `rot`: 48-bit smallest-three quaternion (15 bits/comp) -> angular error `<= 0.009°`
/// - `vel`: 3 x `i16` at `0.01 m/s` (cm/s) -> error `<= 0.005 m/s`, range `±327.67 m/s`
/// - `steer`: `i8` (`-127..=127` for `-1.0..=1.0`) -> error `<= 0.004`
/// - `flags`: `u8` ([`tflag`])
/// - `health`: `u8` (`0..=255` for `0.0..=1.0`)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompactCarState {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub vel: [f32; 3],
    /// Steering fraction `-1.0..=1.0`.
    pub steer: f32,
    /// [`tflag`] bits.
    pub flags: u8,
    /// Normalized health `0..=255`.
    pub health: u8,
}

impl Default for CompactCarState {
    fn default() -> Self {
        Self {
            pos: [0.0; 3],
            rot: [0.0, 0.0, 0.0, 1.0],
            vel: [0.0; 3],
            steer: 0.0,
            flags: 0,
            health: 255,
        }
    }
}

impl CompactCarState {
    pub const WIRE_SIZE: usize = 24;

    /// Returns `true` if all floating-point fields are finite and in range.
    pub fn is_valid(&self) -> bool {
        valid_pos(&self.pos)
            && validate_and_normalize_quat(self.rot).is_some()
            && valid_vel(&self.vel)
            && self.steer.is_finite()
    }

    /// Returns the quantized/dequantized form that actually travels on the wire.
    pub fn quantized(self) -> Self {
        let pos = dequantize_pos_i24(quantize_pos_i24(self.pos));
        let rot = dequantize_quat_48(quantize_quat_48(self.rot));
        let vel = self.vel.map(|v| dequantize_vel_i16(quantize_vel_i16(v)));
        let steer = dequantize_unit_i8(quantize_unit_i8(self.steer));
        Self { pos, rot, vel, steer, flags: self.flags, health: self.health }
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if !self.is_valid() {
            return Err(EncodeError::InvalidValue("invalid compact car state"));
        }
        for c in quantize_pos_i24(self.pos) {
            w.i24(c);
        }
        w.bytes(&quantize_quat_48(self.rot));
        for v in self.vel {
            w.i16(quantize_vel_i16(v));
        }
        w.i8(quantize_unit_i8(self.steer))
            .u8(self.flags)
            .u8(self.health);
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let pos = dequantize_pos_i24([r.i24()?, r.i24()?, r.i24()?]);
        if !valid_pos(&pos) {
            return Err(DecodeError::Malformed("compact car position out of bounds"));
        }
        let rot = dequantize_quat_48(r.take::<6>()?);
        let vel = [
            dequantize_vel_i16(r.i16()?),
            dequantize_vel_i16(r.i16()?),
            dequantize_vel_i16(r.i16()?),
        ];
        let steer = dequantize_unit_i8(r.i8()?);
        let flags = r.u8()?;
        let health = r.u8()?;
        Ok(Self { pos, rot, vel, steer, flags, health })
    }
}

/// Compact quantized state of a traffic pedestrian (**19 bytes** on the wire).
///
/// Quantization precision bounds:
/// - `pos`: 3 x signed 24-bit at `1/64 m` -> error `<= 0.0078125 m` (< 8 mm), range `±100,000 m`
/// - `vel`: 3 x `i16` at `0.01 m/s` (cm/s) -> error `<= 0.005 m/s`, range `±327.67 m/s`
/// - `heading_deg`: `u16` (`360/65536°` step) -> angular error `<= 0.00275°`
/// - `flags`: `u8` ([`tflag`])
/// - `health`: `u8` (`0..=255` for `0.0..=1.0`)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompactPedState {
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    /// Heading in degrees (`[0.0, 360.0)` after quantization).
    pub heading_deg: f32,
    /// [`tflag`] bits.
    pub flags: u8,
    /// Normalized health `0..=255`.
    pub health: u8,
}

impl Default for CompactPedState {
    fn default() -> Self {
        Self { pos: [0.0; 3], vel: [0.0; 3], heading_deg: 0.0, flags: 0, health: 255 }
    }
}

impl CompactPedState {
    pub const WIRE_SIZE: usize = 19;

    pub fn is_valid(&self) -> bool {
        valid_pos(&self.pos) && valid_vel(&self.vel) && self.heading_deg.is_finite()
    }

    /// Returns the quantized/dequantized form that actually travels on the wire.
    pub fn quantized(self) -> Self {
        let pos = dequantize_pos_i24(quantize_pos_i24(self.pos));
        let vel = self.vel.map(|v| dequantize_vel_i16(quantize_vel_i16(v)));
        let heading_deg = dequantize_heading_u16(quantize_heading_u16(self.heading_deg));
        Self { pos, vel, heading_deg, flags: self.flags, health: self.health }
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if !self.is_valid() {
            return Err(EncodeError::InvalidValue("invalid compact ped state"));
        }
        for c in quantize_pos_i24(self.pos) {
            w.i24(c);
        }
        for v in self.vel {
            w.i16(quantize_vel_i16(v));
        }
        w.u16(quantize_heading_u16(self.heading_deg))
            .u8(self.flags)
            .u8(self.health);
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let pos = dequantize_pos_i24([r.i24()?, r.i24()?, r.i24()?]);
        if !valid_pos(&pos) {
            return Err(DecodeError::Malformed("compact ped position out of bounds"));
        }
        let vel = [
            dequantize_vel_i16(r.i16()?),
            dequantize_vel_i16(r.i16()?),
            dequantize_vel_i16(r.i16()?),
        ];
        let heading_deg = dequantize_heading_u16(r.u16()?);
        let flags = r.u8()?;
        let health = r.u8()?;
        Ok(Self { pos, vel, heading_deg, flags, health })
    }
}

/// Tagged union of compact car and pedestrian states.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CompactEntityState {
    Vehicle(CompactCarState),
    Ped(CompactPedState),
}

impl CompactEntityState {
    #[inline]
    pub fn kind(&self) -> EntityKind {
        match self {
            Self::Vehicle(_) => EntityKind::Vehicle,
            Self::Ped(_) => EntityKind::Ped,
        }
    }

    /// Serialized size including the 1-byte [`EntityKind`] discriminant.
    #[inline]
    pub fn wire_size(&self) -> usize {
        1 + match self {
            Self::Vehicle(_) => CompactCarState::WIRE_SIZE,
            Self::Ped(_) => CompactPedState::WIRE_SIZE,
        }
    }

    pub fn quantized(self) -> Self {
        match self {
            Self::Vehicle(c) => Self::Vehicle(c.quantized()),
            Self::Ped(p) => Self::Ped(p.quantized()),
        }
    }

    fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        match self {
            Self::Vehicle(c) => {
                w.u8(EntityKind::Vehicle as u8);
                c.write(w)
            }
            Self::Ped(p) => {
                w.u8(EntityKind::Ped as u8);
                p.write(w)
            }
        }
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let kind_raw = r.u8()?;
        let kind = EntityKind::from_u8(kind_raw)
            .ok_or(DecodeError::Malformed("unknown entity kind"))?;
        match kind {
            EntityKind::Vehicle => Ok(Self::Vehicle(CompactCarState::read(r)?)),
            EntityKind::Ped => Ok(Self::Ped(CompactPedState::read(r)?)),
        }
    }
}

/// Client -> Server (`ENTITY_ADMIT_REQUEST`): owner proposes a new traffic car or ped.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EntityAdmitRequest {
    /// Client-local handle/token echoed in [`EntityAdmitted`] so the client can bind the net id.
    pub local_token: u32,
    /// Model hash (64-bit game hash).
    pub model: u64,
    /// Initial compact state (also carries [`EntityKind`]).
    pub state: CompactEntityState,
}

impl EntityAdmitRequest {
    pub fn kind(&self) -> EntityKind {
        self.state.kind()
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        w.u32(self.local_token).u64(self.model);
        self.state.write(w)
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let local_token = r.u32()?;
        let model = r.u64()?;
        let state = CompactEntityState::read(r)?;
        Ok(Self { local_token, model, state })
    }
}

/// Server -> Clients (`ENTITY_ADMITTED`): server assigns a stable network id to a traffic entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityAdmitted {
    /// Echoed [`EntityAdmitRequest::local_token`] for the proposing owner (`0` for others).
    pub local_token: u32,
    /// Stable authoritative network id (non-zero).
    pub net_id: u32,
    /// Player id currently owning/simulating this entity (`0` = server/unowned).
    pub owner_id: u16,
    /// Entity kind (`Vehicle` or `Ped`).
    pub kind: EntityKind,
    /// Model hash.
    pub model: u64,
    /// Registry generation counter for digest synchronization.
    pub generation: u32,
}

impl EntityAdmitted {
    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if self.net_id == 0 {
            return Err(EncodeError::InvalidValue("admitted entity net_id must be non-zero"));
        }
        w.u32(self.local_token)
            .u32(self.net_id)
            .u16(self.owner_id)
            .u8(self.kind as u8)
            .u64(self.model)
            .u32(self.generation);
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let local_token = r.u32()?;
        let net_id = r.u32()?;
        if net_id == 0 {
            return Err(DecodeError::Malformed("admitted entity net_id cannot be 0"));
        }
        let owner_id = r.u16()?;
        let kind_raw = r.u8()?;
        let kind = EntityKind::from_u8(kind_raw)
            .ok_or(DecodeError::Malformed("unknown admitted entity kind"))?;
        let model = r.u64()?;
        let generation = r.u32()?;
        Ok(Self { local_token, net_id, owner_id, kind, model, generation })
    }
}

/// One entity update inside [`EntityStateMsg`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EntityStateEntry {
    pub net_id: u32,
    pub state: CompactEntityState,
}

impl EntityStateEntry {
    #[inline]
    pub fn wire_size(&self) -> usize {
        4 + self.state.wire_size()
    }
}

/// Owner -> Server -> Others (`ENTITY_STATE`): batched compact traffic car/ped updates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntityStateMsg {
    pub entries: Vec<EntityStateEntry>,
}

impl EntityStateMsg {
    /// Splits an arbitrary slice of entity state entries into packets guaranteed to fit
    /// within [`MAX_PACKET_SIZE`].
    pub fn split(entries: &[EntityStateEntry]) -> Vec<Self> {
        let max_bytes = MAX_PACKET_SIZE - HEADER_SIZE - 1;
        let mut out = Vec::new();
        let mut cur = Vec::new();
        let mut used = 0usize;
        for &entry in entries {
            let sz = entry.wire_size();
            if !cur.is_empty()
                && (used + sz > max_bytes || cur.len() >= MAX_ENTITY_STATES_PER_PACKET)
            {
                out.push(Self { entries: cur });
                cur = Vec::new();
                used = 0;
            }
            cur.push(entry);
            used += sz;
        }
        if !cur.is_empty() || out.is_empty() {
            out.push(Self { entries: cur });
        }
        out
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if self.entries.len() > MAX_ENTITY_STATES_PER_PACKET {
            return Err(EncodeError::TooManyItems {
                count: self.entries.len(),
                max: MAX_ENTITY_STATES_PER_PACKET,
            });
        }
        w.u8(self.entries.len() as u8);
        for entry in &self.entries {
            if entry.net_id == 0 {
                return Err(EncodeError::InvalidValue("entity state net_id must be non-zero"));
            }
            w.u32(entry.net_id);
            entry.state.write(w)?;
        }
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let n = usize::from(r.u8()?);
        if n > MAX_ENTITY_STATES_PER_PACKET {
            return Err(DecodeError::Malformed("too many entity state entries"));
        }
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            let net_id = r.u32()?;
            if net_id == 0 {
                return Err(DecodeError::Malformed("entity state net_id cannot be 0"));
            }
            let state = CompactEntityState::read(r)?;
            entries.push(EntityStateEntry { net_id, state });
        }
        Ok(Self { entries })
    }
}

/// Server -> Clients (`ENTITY_OWNER_CHANGE`): transfers simulation ownership of a traffic entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityOwnerChange {
    pub net_id: u32,
    /// New simulating player id (`0` = unowned).
    pub new_owner_id: u16,
    /// Registry generation counter.
    pub generation: u32,
}

impl EntityOwnerChange {
    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if self.net_id == 0 {
            return Err(EncodeError::InvalidValue("owner change net_id must be non-zero"));
        }
        w.u32(self.net_id).u16(self.new_owner_id).u32(self.generation);
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let net_id = r.u32()?;
        if net_id == 0 {
            return Err(DecodeError::Malformed("owner change net_id cannot be 0"));
        }
        let new_owner_id = r.u16()?;
        let generation = r.u32()?;
        Ok(Self { net_id, new_owner_id, generation })
    }
}

/// Why the server despawned a traffic registry entity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DespawnReason {
    #[default]
    OutOfRange = 0,
    Destroyed = 1,
    OwnerLeft = 2,
    CapEvicted = 3,
    /// Traffic car was entered by a player and promoted to a player-controlled vehicle.
    PromotedToVehicle = 4,
    ServerRemoved = 5,
}

impl DespawnReason {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::OutOfRange,
            1 => Self::Destroyed,
            2 => Self::OwnerLeft,
            3 => Self::CapEvicted,
            4 => Self::PromotedToVehicle,
            5 => Self::ServerRemoved,
            _ => return None,
        })
    }
}

/// Server -> Clients (`ENTITY_DESPAWN`): instructs clients to remove a traffic entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityDespawn {
    pub net_id: u32,
    pub reason: DespawnReason,
    /// Registry generation counter.
    pub generation: u32,
}

impl EntityDespawn {
    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if self.net_id == 0 {
            return Err(EncodeError::InvalidValue("despawn net_id must be non-zero"));
        }
        w.u32(self.net_id).u8(self.reason as u8).u32(self.generation);
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let net_id = r.u32()?;
        if net_id == 0 {
            return Err(DecodeError::Malformed("despawn net_id cannot be 0"));
        }
        let reason_raw = r.u8()?;
        let reason = DespawnReason::from_u8(reason_raw)
            .ok_or(DecodeError::Malformed("unknown despawn reason"))?;
        let generation = r.u32()?;
        Ok(Self { net_id, reason, generation })
    }
}

/// Server -> Clients (`ENTITY_LIST_DIGEST`): periodic authoritative net id list + generation
/// so clients can detect missing or stale entities and resync cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityListDigest {
    /// Registry generation counter incremented on admit/despawn/owner-change.
    pub generation: u32,
    /// 0-based part index (`0..parts`).
    pub part: u8,
    /// Total parts in this digest (`>= 1`).
    pub parts: u8,
    /// Active entity net ids in this part (at most [`MAX_DIGEST_IDS_PER_PACKET`]).
    pub net_ids: Vec<u32>,
}

impl EntityListDigest {
    /// Splits a full list of active entity net ids into one or more [`EntityListDigest`] parts,
    /// each guaranteed to fit within [`MAX_PACKET_SIZE`].
    pub fn split(generation: u32, net_ids: &[u32]) -> Vec<Self> {
        if net_ids.is_empty() {
            return vec![Self { generation, part: 0, parts: 1, net_ids: Vec::new() }];
        }
        let chunks: Vec<&[u32]> = net_ids.chunks(MAX_DIGEST_IDS_PER_PACKET).take(255).collect();
        let parts = chunks.len() as u8;
        chunks
            .into_iter()
            .enumerate()
            .map(|(i, chunk)| Self {
                generation,
                part: i as u8,
                parts,
                net_ids: chunk.to_vec(),
            })
            .collect()
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if self.parts == 0 || self.part >= self.parts {
            return Err(EncodeError::InvalidValue("invalid entity digest part/parts"));
        }
        if self.net_ids.len() > MAX_DIGEST_IDS_PER_PACKET {
            return Err(EncodeError::TooManyItems {
                count: self.net_ids.len(),
                max: MAX_DIGEST_IDS_PER_PACKET,
            });
        }
        w.u32(self.generation)
            .u8(self.part)
            .u8(self.parts)
            .u16(self.net_ids.len() as u16);
        for &id in &self.net_ids {
            if id == 0 {
                return Err(EncodeError::InvalidValue("digest net_id must be non-zero"));
            }
            w.u32(id);
        }
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let generation = r.u32()?;
        let part = r.u8()?;
        let parts = r.u8()?;
        if parts == 0 || part >= parts {
            return Err(DecodeError::Malformed("invalid entity digest part/parts"));
        }
        let count = usize::from(r.u16()?);
        if count > MAX_DIGEST_IDS_PER_PACKET {
            return Err(DecodeError::Malformed("too many net ids in entity digest"));
        }
        let mut net_ids = Vec::with_capacity(count);
        for _ in 0..count {
            let id = r.u32()?;
            if id == 0 {
                return Err(DecodeError::Malformed("digest net_id cannot be 0"));
            }
            net_ids.push(id);
        }
        Ok(Self { generation, part, parts, net_ids })
    }
}
