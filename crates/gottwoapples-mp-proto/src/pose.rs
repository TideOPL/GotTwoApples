// SPDX-License-Identifier: GPL-3.0-or-later
//! Unreliable 30 Hz `PlayerPose` wire packet (`PacketType::PlayerPose = 19`, gated by `caps::PED_POSE`).
//!
//! Designed for the exact same-model skeleton path proven in Phase 1 (streaming a sender-chosen
//! sparse set of `part0` local bone rotations with periodic keyframes + stateless sparse deltas,
//! plus optional MetaPed clothing-part local rotations when they fit the 1200 B datagram budget),
//! while also supporting the canonical 51-bone `POSE_PALETTE_V1` cross-model fallback via
//! [`POSE_BONE_SET_PALETTE_V1`] and [`pose_flag::CROSS_MODEL_PALETTE`].
//!
//! # Wire Layout (`<= MAX_PACKET_SIZE = 1200` bytes)
//!
//! | Offset | Size | Field |
//! | --- | --- | --- |
//! | `0` | `18 B` | G2MP v3 common [`crate::Header`] (`packet_type = 19`) |
//! | `18` | `2 B` | `player_id: u16` (server-stamped on relay) |
//! | `20` | `2 B` | `pose_seq: u16` (monotonic per-sender pose sequence, wrapping) |
//! | `22` | `4 B` | `sender_timestamp_ms: u32` (sender capture timestamp in ms) |
//! | `26` | `8 B` | `model_hash: u64` (ped model hash) |
//! | `34` | `4 B` | `bone_set_id: u32` (canonical bone ordering id agreed per `model_hash`) |
//! | `38` | `1 B` | `flags: u8` ([`pose_flag`]) |
//! | `39` | `2 B` | `root.pelvis_bind_z_mm: u16` (neutral standing pelvis height in mm) |
//! | `41` | `6 B` | `root.pelvis_delta_q16: [i16; 3]` (`0.5 mm` ticks, `±16.3835 m`) |
//! | `47` | `6 B` | `root.root_quat_48: [u8; 6]` (48-bit smallest-three, `< 0.009°` max error) |
//! | `53` | `var` | `part0` bones encoded automatically as compact `IndexList` (`0`) or `Bitmask` (`1`) |
//! | `end` | `opt` | Optional clothing parts section (present iff wire `HAS_CLOTHING` bit is set) |

use crate::math::quat_angle_deg;
use crate::wire::{
    Reader, Writer, dequantize_quat_48, quantize_quat_48, validate_and_normalize_quat,
};
use crate::{DecodeError, EncodeError, HEADER_SIZE, MAX_PACKET_SIZE};

/// Reserved [`PlayerPoseMsg::bone_set_id`] identifying the cross-model `POSE_PALETTE_V1`
/// canonical 51-bone fallback ordering.
pub const POSE_BONE_SET_PALETTE_V1: u32 = 1;

/// Recommended periodic full-keyframe cadence in pose frames (`15` frames = `0.5 s` at 30 Hz).
pub const POSE_KEYFRAME_INTERVAL: u16 = 15;

/// Default angular change threshold in degrees for omitting unchanged bones in sparse deltas.
pub const DEFAULT_BONE_DELTA_THRESHOLD_DEG: f32 = 0.5;

/// Exclusive upper bound on canonical bone indices carried in `PlayerPoseMsg` (`0..1024`,
/// matching GTA VI `1.0.2.1` `MAX_PART0_BONES = 1024`).
pub const MAX_POSE_BONE_INDEX: u16 = 1024;

/// Maximum number of 48-bit quantized `part0` bone rotations that can fit inside a single
/// [`MAX_PACKET_SIZE`] (1200 B) datagram using bitmask encoding (`53 + 3 + 24 + 186 * 6 = 1196 B`).
pub const MAX_BONES_PER_PACKET: usize = 186;

/// Maximum number of optional MetaPed clothing sub-skeleton parts carried in one datagram.
pub const MAX_CLOTHING_PARTS: usize = 16;

/// Maximum number of local bone rotations carried per optional clothing part.
pub const MAX_CLOTHING_BONES_PER_PART: usize = 128;

/// Fixed payload byte size of [`PlayerPoseMsg`] before the variable bone and clothing sections
/// (`player_id[2] + pose_seq[2] + sender_ts[4] + model_hash[8] + bone_set_id[4] + flags[1] + root[14]`).
pub const PLAYER_POSE_FIXED_SIZE: usize = 35;

/// Quantization scale for [`RootPoseData::pelvis_delta_m`]: `2000 ticks/metre` (`0.5 mm` resolution,
/// worst-case error `<= 0.25 mm`).
pub const PELVIS_DELTA_SCALE: f32 = 2000.0;

/// Maximum representable absolute pelvis delta on each axis in metres (`32767 / 2000 = 16.3835 m`).
pub const MAX_PELVIS_DELTA_M: f32 = 32767.0 / PELVIS_DELTA_SCALE;

/// Wire encoding tag for `part0` bone index lists (`u8` count + sorted `u16` indices + 48-bit quats).
const BONE_ENC_INDEX_LIST: u8 = 0;
/// Wire encoding tag for `part0` bone bitmasks (`base_byte` + `len_bytes` + LSB-first mask + 48-bit quats).
const BONE_ENC_BITMASK: u8 = 1;
/// Maximum byte length of a bitmask covering `0..MAX_POSE_BONE_INDEX` (`1024 / 8 = 128`).
const MAX_MASK_BYTES: usize = (MAX_POSE_BONE_INDEX as usize) / 8;

/// Bit flags for [`PlayerPoseMsg::flags`].
pub mod pose_flag {
    /// Full keyframe carrying the sender's entire active bone set for `bone_set_id`.
    /// Mutually exclusive with [`DELTA`].
    pub const KEYFRAME: u8 = 1 << 0;
    /// Sparse delta update carrying only bones that changed beyond threshold since the previous
    /// frame (still absolute local rotations for 100% UDP packet-loss self-healing).
    /// Mutually exclusive with [`KEYFRAME`].
    pub const DELTA: u8 = 1 << 1;
    /// Bone indices refer to the canonical cross-model `POSE_PALETTE_V1` fallback instead of
    /// a same-model `part0` bone ordering.
    pub const CROSS_MODEL_PALETTE: u8 = 1 << 2;
    /// Sender ped is seated inside a vehicle (receiver preserves seat attachment).
    pub const SEATED: u8 = 1 << 3;
    /// Sender ped is ragdolling (receiver disables local ragdoll and renders streamed pose).
    pub const RAGDOLL: u8 = 1 << 4;
    /// `root.root_quat` carries an explicit entity/root orientation (e.g. non-upright tilt).
    pub const HAS_ROOT_QUAT: u8 = 1 << 5;
    /// Wire-only flag indicating an optional trailing clothing-parts section follows.
    pub(crate) const HAS_CLOTHING: u8 = 1 << 7;
    /// Mask of all caller-visible flags accepted on [`PlayerPoseMsg::flags`].
    pub(crate) const PUBLIC_MASK: u8 =
        KEYFRAME | DELTA | CROSS_MODEL_PALETTE | SEATED | RAGDOLL | HAS_ROOT_QUAT;
}

/// Quantizes a pelvis offset `[dx, dy, dz]` in metres into `[i16; 3]` at `0.5 mm` resolution.
pub fn quantize_pelvis_delta(delta_m: [f32; 3]) -> Result<[i16; 3], EncodeError> {
    let mut out = [0i16; 3];
    for (dst, &v) in out.iter_mut().zip(&delta_m) {
        if !v.is_finite() {
            return Err(EncodeError::NonFiniteFloat);
        }
        if v.abs() > MAX_PELVIS_DELTA_M {
            return Err(EncodeError::InvalidValue("pelvis_delta_m out of range"));
        }
        *dst = (v * PELVIS_DELTA_SCALE).round().clamp(-32767.0, 32767.0) as i16;
    }
    Ok(out)
}

/// Dequantizes a `[i16; 3]` pelvis offset (`0.5 mm` units) back into metres.
#[inline]
pub fn dequantize_pelvis_delta(q: [i16; 3]) -> [f32; 3] {
    [
        f32::from(q[0]) / PELVIS_DELTA_SCALE,
        f32::from(q[1]) / PELVIS_DELTA_SCALE,
        f32::from(q[2]) / PELVIS_DELTA_SCALE,
    ]
}

/// Root and pelvis spatial data carried in every [`PlayerPoseMsg`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RootPoseData {
    /// Sender's neutral standing pelvis height in millimetres (e.g. `960` for ~0.96 m).
    pub pelvis_bind_z_mm: u16,
    /// Root / pelvis translation delta from bind pose in entity-local metres (`±16.3835 m`).
    pub pelvis_delta_m: [f32; 3],
    /// Unit quaternion `[x, y, z, w]` for root/pelvis orientation (folding any `CEntity` tilt).
    pub root_quat: [f32; 4],
}

impl Default for RootPoseData {
    fn default() -> Self {
        Self {
            pelvis_bind_z_mm: 960,
            pelvis_delta_m: [0.0; 3],
            root_quat: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

impl RootPoseData {
    /// Returns the wire-quantized equivalent of this [`RootPoseData`].
    pub fn quantized(&self) -> Self {
        let q_delta = quantize_pelvis_delta(self.pelvis_delta_m).unwrap_or([0; 3]);
        let q_rot = dequantize_quat_48(quantize_quat_48(self.root_quat));
        Self {
            pelvis_bind_z_mm: self.pelvis_bind_z_mm,
            pelvis_delta_m: dequantize_pelvis_delta(q_delta),
            root_quat: q_rot,
        }
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        let delta_q16 = quantize_pelvis_delta(self.pelvis_delta_m)?;
        let root_q = validate_and_normalize_quat(self.root_quat)
            .ok_or(EncodeError::InvalidValue("root_quat not near unit length"))?;
        let root_48 = quantize_quat_48(root_q);
        w.u16(self.pelvis_bind_z_mm)
            .i16(delta_q16[0])
            .i16(delta_q16[1])
            .i16(delta_q16[2])
            .bytes(&root_48);
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let pelvis_bind_z_mm = r.u16()?;
        let dx = r.i16()?;
        let dy = r.i16()?;
        let dz = r.i16()?;
        let root_48 = r.take::<6>()?;
        Ok(Self {
            pelvis_bind_z_mm,
            pelvis_delta_m: dequantize_pelvis_delta([dx, dy, dz]),
            root_quat: dequantize_quat_48(root_48),
        })
    }
}

/// One sparse parent-relative local bone rotation entry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoneRotation {
    /// Index in the sender-chosen canonical ordering (`0..MAX_POSE_BONE_INDEX`).
    pub bone_idx: u16,
    /// Parent-relative local Hamilton unit quaternion `[x, y, z, w]`.
    pub quat: [f32; 4],
}

impl BoneRotation {
    /// Constructs a new [`BoneRotation`].
    #[inline]
    pub const fn new(bone_idx: u16, quat: [f32; 4]) -> Self {
        Self { bone_idx, quat }
    }

    /// Returns the wire-quantized equivalent (48-bit smallest-three round-trip).
    #[inline]
    pub fn quantized(&self) -> Self {
        Self {
            bone_idx: self.bone_idx,
            quat: dequantize_quat_48(quantize_quat_48(self.quat)),
        }
    }
}

/// Optional local bone rotations for one attached MetaPed clothing/hair sub-skeleton part.
///
/// Senders include clothing parts only when they fit inside the 1200 B datagram budget;
/// omitted clothing parts fall back to the receiver's rigid-follow against their `part0` attach bone.
#[derive(Clone, Debug, PartialEq)]
pub struct ClothingPartPose {
    /// Stable topology/signature hash identifying this clothing part across sender and receiver.
    pub part_hash: u32,
    /// Strictly ascending part-local bone rotations (`1..=MAX_CLOTHING_BONES_PER_PART`).
    pub bones: Vec<BoneRotation>,
}

impl ClothingPartPose {
    /// Wire byte size of this clothing part entry (`part_hash[4] + count[1] + count * (2 + 6)`).
    #[inline]
    pub fn wire_size(&self) -> usize {
        5 + self.bones.len() * 8
    }

    /// Returns the wire-quantized equivalent of this clothing part.
    pub fn quantized(&self) -> Self {
        Self {
            part_hash: self.part_hash,
            bones: self.bones.iter().map(BoneRotation::quantized).collect(),
        }
    }
}

/// Unreliable 30 Hz skeleton pose packet payload (`PacketType::PlayerPose = 19`).
///
/// Clients send `player_id = 0` (or their assigned id); `mp-server` stamps the authoritative
/// sender `player_id` on relay and forwards only to peers that negotiated [`crate::caps::PED_POSE`].
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerPoseMsg {
    /// Authoritative sender player id (stamped by server on relay).
    pub player_id: u16,
    /// Monotonic per-sender pose sequence number (wrapping `u16`, independent of `PlayerState`).
    pub pose_seq: u16,
    /// Sender pose capture timestamp in milliseconds (wrapping `u32`).
    pub sender_timestamp_ms: u32,
    /// Ped model hash (`PlayerState::model_hash`) for exact same-model skeleton matching.
    pub model_hash: u64,
    /// Canonical bone ordering identifier agreed per `model_hash` (or [`POSE_BONE_SET_PALETTE_V1`]
    /// for the 51-bone cross-model fallback).
    pub bone_set_id: u32,
    /// [`pose_flag`] bitmask (`KEYFRAME` vs `DELTA`, `CROSS_MODEL_PALETTE`, `SEATED`, `RAGDOLL`,
    /// `HAS_ROOT_QUAT`).
    pub flags: u8,
    /// Root / pelvis spatial and tilt data.
    pub root: RootPoseData,
    /// Sparse `part0` (or canonical palette) local rotations, strictly sorted ascending by
    /// `bone_idx` (`< MAX_POSE_BONE_INDEX`), up to [`MAX_BONES_PER_PACKET`] (186) bones.
    pub bones: Vec<BoneRotation>,
    /// Optional MetaPed clothing-part local rotations included only when they fit the byte budget.
    pub clothing_parts: Vec<ClothingPartPose>,
}

impl Default for PlayerPoseMsg {
    fn default() -> Self {
        Self {
            player_id: 0,
            pose_seq: 0,
            sender_timestamp_ms: 0,
            model_hash: 0,
            bone_set_id: POSE_BONE_SET_PALETTE_V1,
            flags: pose_flag::KEYFRAME,
            root: RootPoseData::default(),
            bones: Vec::new(),
            clothing_parts: Vec::new(),
        }
    }
}

impl PlayerPoseMsg {
    /// Returns `true` if this message is marked as a full [`pose_flag::KEYFRAME`].
    #[inline]
    pub fn is_keyframe(&self) -> bool {
        (self.flags & pose_flag::KEYFRAME) != 0
    }

    /// Returns `true` if this message is marked as a sparse [`pose_flag::DELTA`].
    #[inline]
    pub fn is_delta(&self) -> bool {
        (self.flags & pose_flag::DELTA) != 0
    }

    /// Returns `true` if this message carries any optional clothing-part local rotations.
    #[inline]
    pub fn has_clothing(&self) -> bool {
        !self.clothing_parts.is_empty()
    }

    /// Removes all optional clothing-part rotations (used by server mid/far relay tiers and
    /// senders when falling back to receiver rigid-follow).
    #[inline]
    pub fn strip_clothing(&mut self) {
        self.clothing_parts.clear();
    }

    /// Returns the wire-quantized equivalent of this [`PlayerPoseMsg`] (useful for exact
    /// round-trip comparison tests).
    pub fn quantized(&self) -> Self {
        Self {
            player_id: self.player_id,
            pose_seq: self.pose_seq,
            sender_timestamp_ms: self.sender_timestamp_ms,
            model_hash: self.model_hash,
            bone_set_id: self.bone_set_id,
            flags: self.flags & pose_flag::PUBLIC_MASK,
            root: self.root.quantized(),
            bones: self.bones.iter().map(BoneRotation::quantized).collect(),
            clothing_parts: self
                .clothing_parts
                .iter()
                .map(ClothingPartPose::quantized)
                .collect(),
        }
    }

    /// Computes the exact byte length of the `part0` bones section under the automatic
    /// `IndexList` vs `Bitmask` wire selector.
    pub fn part0_bones_wire_size(&self) -> usize {
        match choose_bone_encoding(&self.bones) {
            BoneWireChoice::IndexList => 2 + self.bones.len() * 8,
            BoneWireChoice::Bitmask { len_bytes, .. } => 3 + len_bytes + self.bones.len() * 6,
        }
    }

    /// Computes the exact byte length of the optional clothing-parts section (`0` when empty).
    pub fn clothing_wire_size(&self) -> usize {
        if self.clothing_parts.is_empty() {
            0
        } else {
            1 + self.clothing_parts.iter().map(ClothingPartPose::wire_size).sum::<usize>()
        }
    }

    /// Computes the exact encoded payload size (excluding the 18-byte common header).
    pub fn wire_payload_size(&self) -> usize {
        PLAYER_POSE_FIXED_SIZE + self.part0_bones_wire_size() + self.clothing_wire_size()
    }

    /// Computes the exact total UDP datagram size (including the 18-byte common header).
    pub fn wire_packet_size(&self) -> usize {
        HEADER_SIZE + self.wire_payload_size()
    }

    /// Trims optional [`Self::clothing_parts`] (dropping empty parts, then trailing clothing parts
    /// or trailing bones of the last part) until [`Self::wire_packet_size`] fits inside
    /// `max_packet_bytes` (clamped to [`MAX_PACKET_SIZE`]).
    ///
    /// Returns the total number of clothing bone rotations kept. Never drops `part0` [`Self::bones`].
    pub fn trim_clothing_to_budget(&mut self, max_packet_bytes: usize) -> usize {
        let cap = max_packet_bytes.min(MAX_PACKET_SIZE);
        self.clothing_parts.retain(|p| !p.bones.is_empty());
        if self.clothing_parts.len() > MAX_CLOTHING_PARTS {
            self.clothing_parts.truncate(MAX_CLOTHING_PARTS);
        }
        for part in &mut self.clothing_parts {
            if part.bones.len() > MAX_CLOTHING_BONES_PER_PART {
                part.bones.truncate(MAX_CLOTHING_BONES_PER_PART);
            }
        }

        let base_size = HEADER_SIZE + PLAYER_POSE_FIXED_SIZE + self.part0_bones_wire_size();
        if base_size >= cap {
            self.clothing_parts.clear();
            return 0;
        }
        let mut remaining = cap - base_size;
        if remaining < 1 {
            self.clothing_parts.clear();
            return 0;
        }
        remaining -= 1; // `part_count: u8`

        let mut kept_parts = Vec::with_capacity(self.clothing_parts.len());
        let mut total_kept_bones = 0usize;
        for mut part in self.clothing_parts.drain(..) {
            // Need at least 5 B part header + 8 B for 1 bone.
            if remaining < 13 {
                break;
            }
            let max_bones_here = ((remaining - 5) / 8).min(MAX_CLOTHING_BONES_PER_PART);
            if max_bones_here == 0 {
                break;
            }
            if part.bones.len() > max_bones_here {
                part.bones.truncate(max_bones_here);
            }
            remaining -= part.wire_size();
            total_kept_bones += part.bones.len();
            kept_parts.push(part);
        }
        self.clothing_parts = kept_parts;
        total_kept_bones
    }

    /// Computes a stateless sparse delta bone list from two strictly-sorted bone slices,
    /// keeping every bone present in `cur` that was absent in `prev` or rotated by at least
    /// `threshold_deg` degrees (carrying absolute local rotations for UDP loss resilience).
    pub fn build_delta_bones(
        prev: &[BoneRotation],
        cur: &[BoneRotation],
        threshold_deg: f32,
    ) -> Vec<BoneRotation> {
        let thresh = if threshold_deg.is_finite() && threshold_deg >= 0.0 {
            threshold_deg
        } else {
            DEFAULT_BONE_DELTA_THRESHOLD_DEG
        };
        let mut out = Vec::with_capacity(cur.len());
        let mut pi = 0usize;
        for &b in cur {
            while pi < prev.len() && prev[pi].bone_idx < b.bone_idx {
                pi += 1;
            }
            let changed = match prev.get(pi) {
                Some(p) if p.bone_idx == b.bone_idx => quat_angle_deg(p.quat, b.quat) >= thresh,
                _ => true,
            };
            if changed {
                out.push(b);
            }
        }
        out
    }

    /// Applies this pose's `part0` bone rotations onto a receiver's sorted bone-state vector:
    /// - If [`Self::is_keyframe`], replaces `state` with `self.bones`.
    /// - Otherwise (sparse delta), merges `self.bones` into `state` in ascending `bone_idx` order.
    pub fn apply_onto_bones(&self, state: &mut Vec<BoneRotation>) {
        if self.is_keyframe() {
            state.clear();
            state.extend_from_slice(&self.bones);
            return;
        }
        if self.bones.is_empty() {
            return;
        }
        let mut merged = Vec::with_capacity(state.len() + self.bones.len());
        let mut si = 0usize;
        let mut di = 0usize;
        while si < state.len() && di < self.bones.len() {
            match state[si].bone_idx.cmp(&self.bones[di].bone_idx) {
                core::cmp::Ordering::Less => {
                    merged.push(state[si]);
                    si += 1;
                }
                core::cmp::Ordering::Equal => {
                    merged.push(self.bones[di]);
                    si += 1;
                    di += 1;
                }
                core::cmp::Ordering::Greater => {
                    merged.push(self.bones[di]);
                    di += 1;
                }
            }
        }
        merged.extend_from_slice(&state[si..]);
        merged.extend_from_slice(&self.bones[di..]);
        *state = merged;
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if (self.flags & !pose_flag::PUBLIC_MASK) != 0 {
            return Err(EncodeError::InvalidValue("unknown PlayerPose flags"));
        }
        if self.is_keyframe() && self.is_delta() {
            return Err(EncodeError::InvalidValue(
                "PlayerPose cannot set both KEYFRAME and DELTA",
            ));
        }
        if self.bones.len() > MAX_BONES_PER_PACKET {
            return Err(EncodeError::TooManyItems {
                count: self.bones.len(),
                max: MAX_BONES_PER_PACKET,
            });
        }
        validate_bone_slice(&self.bones)?;

        if self.clothing_parts.len() > MAX_CLOTHING_PARTS {
            return Err(EncodeError::TooManyItems {
                count: self.clothing_parts.len(),
                max: MAX_CLOTHING_PARTS,
            });
        }
        for part in &self.clothing_parts {
            if part.bones.is_empty() {
                return Err(EncodeError::InvalidValue("empty clothing part in PlayerPose"));
            }
            if part.bones.len() > MAX_CLOTHING_BONES_PER_PART {
                return Err(EncodeError::TooManyItems {
                    count: part.bones.len(),
                    max: MAX_CLOTHING_BONES_PER_PART,
                });
            }
            validate_bone_slice(&part.bones)?;
        }

        let total_size = self.wire_packet_size();
        if total_size > MAX_PACKET_SIZE {
            return Err(EncodeError::Oversize { len: total_size, max: MAX_PACKET_SIZE });
        }

        let wire_flags = (self.flags & pose_flag::PUBLIC_MASK)
            | if self.clothing_parts.is_empty() { 0 } else { pose_flag::HAS_CLOTHING };

        w.u16(self.player_id)
            .u16(self.pose_seq)
            .u32(self.sender_timestamp_ms)
            .u64(self.model_hash)
            .u32(self.bone_set_id)
            .u8(wire_flags);
        self.root.write(w)?;

        // Encode `part0` bones using whichever of IndexList or Bitmask is strictly more compact.
        match choose_bone_encoding(&self.bones) {
            BoneWireChoice::IndexList => {
                w.u8(BONE_ENC_INDEX_LIST).u8(self.bones.len() as u8);
                for b in &self.bones {
                    w.u16(b.bone_idx);
                }
                for b in &self.bones {
                    let q = validate_and_normalize_quat(b.quat)
                        .ok_or(EncodeError::InvalidValue("bone quat not near unit length"))?;
                    w.bytes(&quantize_quat_48(q));
                }
            }
            BoneWireChoice::Bitmask { base_byte, len_bytes } => {
                let mut mask = [0u8; MAX_MASK_BYTES];
                for b in &self.bones {
                    let byte_idx = (b.bone_idx as usize) / 8 - base_byte;
                    let bit_idx = (b.bone_idx as usize) % 8;
                    mask[byte_idx] |= 1u8 << bit_idx;
                }
                w.u8(BONE_ENC_BITMASK)
                    .u8(base_byte as u8)
                    .u8(len_bytes as u8)
                    .bytes(&mask[..len_bytes]);
                for b in &self.bones {
                    let q = validate_and_normalize_quat(b.quat)
                        .ok_or(EncodeError::InvalidValue("bone quat not near unit length"))?;
                    w.bytes(&quantize_quat_48(q));
                }
            }
        }

        if !self.clothing_parts.is_empty() {
            w.u8(self.clothing_parts.len() as u8);
            for part in &self.clothing_parts {
                w.u32(part.part_hash).u8(part.bones.len() as u8);
                for b in &part.bones {
                    w.u16(b.bone_idx);
                }
                for b in &part.bones {
                    let q = validate_and_normalize_quat(b.quat)
                        .ok_or(EncodeError::InvalidValue("clothing quat not near unit length"))?;
                    w.bytes(&quantize_quat_48(q));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let player_id = r.u16()?;
        let pose_seq = r.u16()?;
        let sender_timestamp_ms = r.u32()?;
        let model_hash = r.u64()?;
        let bone_set_id = r.u32()?;
        let wire_flags = r.u8()?;

        let allowed_wire_mask = pose_flag::PUBLIC_MASK | pose_flag::HAS_CLOTHING;
        if (wire_flags & !allowed_wire_mask) != 0 {
            return Err(DecodeError::Malformed("unknown PlayerPose flags"));
        }
        if (wire_flags & pose_flag::KEYFRAME) != 0 && (wire_flags & pose_flag::DELTA) != 0 {
            return Err(DecodeError::Malformed(
                "PlayerPose sets both KEYFRAME and DELTA",
            ));
        }

        let root = RootPoseData::read(r)?;
        let bone_encoding = r.u8()?;
        let bones = match bone_encoding {
            BONE_ENC_INDEX_LIST => {
                let count = usize::from(r.u8()?);
                if count > MAX_BONES_PER_PACKET {
                    return Err(DecodeError::Malformed("PlayerPose bone count exceeds limit"));
                }
                if r.remaining() < count * 8 {
                    return Err(DecodeError::Truncated);
                }
                let mut indices = Vec::with_capacity(count);
                let mut prev: Option<u16> = None;
                for _ in 0..count {
                    let idx = r.u16()?;
                    if idx >= MAX_POSE_BONE_INDEX {
                        return Err(DecodeError::Malformed("PlayerPose bone index out of range"));
                    }
                    if let Some(p) = prev
                        && idx <= p
                    {
                        return Err(DecodeError::Malformed(
                            "PlayerPose bone indices must be strictly ascending",
                        ));
                    }
                    prev = Some(idx);
                    indices.push(idx);
                }
                let mut out = Vec::with_capacity(count);
                for idx in indices {
                    let q48 = r.take::<6>()?;
                    out.push(BoneRotation { bone_idx: idx, quat: dequantize_quat_48(q48) });
                }
                out
            }
            BONE_ENC_BITMASK => {
                let base_byte = usize::from(r.u8()?);
                let len_bytes = usize::from(r.u8()?);
                if len_bytes == 0 || base_byte + len_bytes > MAX_MASK_BYTES {
                    return Err(DecodeError::Malformed("PlayerPose bitmask bounds invalid"));
                }
                let mask = r.slice(len_bytes)?;
                let count: usize = mask.iter().map(|b| b.count_ones() as usize).sum();
                if count > MAX_BONES_PER_PACKET {
                    return Err(DecodeError::Malformed("PlayerPose bitmask popcount exceeds limit"));
                }
                if r.remaining() < count * 6 {
                    return Err(DecodeError::Truncated);
                }
                let mut out = Vec::with_capacity(count);
                for (offset, &byte) in mask.iter().enumerate() {
                    if byte == 0 {
                        continue;
                    }
                    let base_idx = (base_byte + offset) * 8;
                    let mut bits = byte;
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let q48 = r.take::<6>()?;
                        out.push(BoneRotation {
                            bone_idx: (base_idx + bit) as u16,
                            quat: dequantize_quat_48(q48),
                        });
                    }
                }
                out
            }
            _ => return Err(DecodeError::Malformed("unknown PlayerPose bone encoding")),
        };

        let clothing_parts = if (wire_flags & pose_flag::HAS_CLOTHING) != 0 {
            let part_count = usize::from(r.u8()?);
            if part_count == 0 || part_count > MAX_CLOTHING_PARTS {
                return Err(DecodeError::Malformed("invalid PlayerPose clothing part count"));
            }
            let mut parts = Vec::with_capacity(part_count);
            for _ in 0..part_count {
                let part_hash = r.u32()?;
                let bone_count = usize::from(r.u8()?);
                if bone_count == 0 || bone_count > MAX_CLOTHING_BONES_PER_PART {
                    return Err(DecodeError::Malformed(
                        "invalid PlayerPose clothing bone count",
                    ));
                }
                if r.remaining() < bone_count * 8 {
                    return Err(DecodeError::Truncated);
                }
                let mut indices = Vec::with_capacity(bone_count);
                let mut prev: Option<u16> = None;
                for _ in 0..bone_count {
                    let idx = r.u16()?;
                    if idx >= MAX_POSE_BONE_INDEX {
                        return Err(DecodeError::Malformed(
                            "PlayerPose clothing bone index out of range",
                        ));
                    }
                    if let Some(p) = prev
                        && idx <= p
                    {
                        return Err(DecodeError::Malformed(
                            "PlayerPose clothing bone indices must be strictly ascending",
                        ));
                    }
                    prev = Some(idx);
                    indices.push(idx);
                }
                let mut part_bones = Vec::with_capacity(bone_count);
                for idx in indices {
                    let q48 = r.take::<6>()?;
                    part_bones.push(BoneRotation {
                        bone_idx: idx,
                        quat: dequantize_quat_48(q48),
                    });
                }
                parts.push(ClothingPartPose { part_hash, bones: part_bones });
            }
            parts
        } else {
            Vec::new()
        };

        Ok(Self {
            player_id,
            pose_seq,
            sender_timestamp_ms,
            model_hash,
            bone_set_id,
            flags: wire_flags & pose_flag::PUBLIC_MASK,
            root,
            bones,
            clothing_parts,
        })
    }
}

enum BoneWireChoice {
    IndexList,
    Bitmask { base_byte: usize, len_bytes: usize },
}

fn choose_bone_encoding(bones: &[BoneRotation]) -> BoneWireChoice {
    let n = bones.len();
    if n == 0 {
        return BoneWireChoice::IndexList;
    }
    let min_idx = bones.first().map_or(0, |b| b.bone_idx as usize);
    let max_idx = bones.last().map_or(0, |b| b.bone_idx as usize);
    if max_idx >= MAX_POSE_BONE_INDEX as usize {
        return BoneWireChoice::IndexList;
    }
    let base_byte = min_idx / 8;
    let end_byte = max_idx / 8;
    let len_bytes = end_byte - base_byte + 1;
    let index_list_bytes = 2 + n * 8;
    let bitmask_bytes = 3 + len_bytes + n * 6;
    if bitmask_bytes < index_list_bytes {
        BoneWireChoice::Bitmask { base_byte, len_bytes }
    } else {
        BoneWireChoice::IndexList
    }
}

fn validate_bone_slice(bones: &[BoneRotation]) -> Result<(), EncodeError> {
    let mut prev: Option<u16> = None;
    for b in bones {
        if b.bone_idx >= MAX_POSE_BONE_INDEX {
            return Err(EncodeError::InvalidValue("bone index exceeds MAX_POSE_BONE_INDEX"));
        }
        if let Some(p) = prev
            && b.bone_idx <= p
        {
            return Err(EncodeError::InvalidValue(
                "bone indices must be strictly ascending without duplicates",
            ));
        }
        if validate_and_normalize_quat(b.quat).is_none() {
            return Err(EncodeError::InvalidValue("bone quaternion not near unit length"));
        }
        prev = Some(b.bone_idx);
    }
    Ok(())
}
