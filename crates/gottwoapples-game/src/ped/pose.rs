// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure headless pose math, smallest-three quaternion quantisation, canonical bone palette
//! (`POSE_PALETTE_V1`), cross-model FK retargeting, and unmapped sub-bone propagation for
//! GotTwoApples MP 1:1 animation sync.
//!
//! Zero game-memory dereferences and zero OS calls — 100% unit-testable headlessly.

/// Unit quaternion stored in Hamilton `[x, y, z, w]` order (matching RAGE `crSkeleton` `obj_base`).
pub type Quat = [f32; 4];

/// 3D vector `[x, y, z]` in metres.
pub type Vec3 = [f32; 3];

/// Identity unit quaternion `[0, 0, 0, 1]`.
pub const QUAT_IDENTITY: Quat = [0.0, 0.0, 0.0, 1.0];

/// Canonical bone-tag palette version (`POSE_PALETTE_V1`).
pub const POSE_PALETTE_VERSION: u8 = 1;

/// Number of Tier-1 core body bones (bits `0..30` of `bone_mask: u64`).
pub const CORE_BONE_COUNT: usize = 30;

/// Bit index where optional Tier-2 extra/finger bones begin in `bone_mask: u64`.
pub const EXTRA_BONE_START: usize = 30;

/// Minimum number of matched Tier-1 core bones required to treat a skeleton as humanoid
/// (animals / non-humanoids fall back automatically to task sync).
pub const MIN_HUMANOID_CORE_BONES: usize = 12;

/// Canonical palette index of `SKEL_ROOT`.
pub const PALETTE_IDX_ROOT: usize = 0;

/// Canonical palette index of `SKEL_Pelvis`.
pub const PALETTE_IDX_PELVIS: usize = 1;

/// Maximum bones processed per skeleton in topological FK / sub-bone propagation (matches
/// GTA VI `1.0.2.1` `total_bones <= 1536`).
pub const MAX_SKELETON_BONES: usize = 1536;

/// Maximum base-body (`part0`) bone count supported by [`LocalPoseFrame`] (`part0_bones <= 1024`).
pub const MAX_PART0_BONES: usize = 1024;

/// Maximum number of sparse `part0` bones selected for networked same-model `PlayerPoseMsg`
/// transmission. Chosen so even a full keyframe on a worst-case 1024-bone skeleton (128 B
/// bitmask) fits inside `MAX_PACKET_SIZE = 1200 B`: `53 + 3 + 128 + 168 * 6 = 1192 B <= 1200 B`.
pub const MAX_NETWORK_PART0_BONES: usize = 168;

/// Canonical palette index of `SKEL_Head`.
pub const PALETTE_IDX_HEAD: usize = 11;

/// Canonical palette index of `SKEL_L_Foot`.
pub const PALETTE_IDX_L_FOOT: usize = 22;

/// Canonical palette index of `SKEL_R_Foot`.
pub const PALETTE_IDX_R_FOOT: usize = 26;

/// `1.0 / sqrt(2.0)` — tight bound on the 3 non-largest components of any unit quaternion.
const INV_SQRT_2: f32 = core::f32::consts::FRAC_1_SQRT_2;

/// Maximum signed magnitude for 15-bit smallest-three components (`[-16383, +16383]`).
const Q48_MAX_SIGNED: f32 = 16_383.0;

/// Maximum signed magnitude for 10-bit smallest-three components (`[-511, +511]`).
const Q32_MAX_SIGNED: f32 = 511.0;

// ---------------------------------------------------------------------------
// Lowercase JOAAT bone-tag hash (GTA VI 1.0.2.1 `skel_bone_id_to_idx`)
// ---------------------------------------------------------------------------

/// Jenkins One-At-A-Time hash over ASCII-lowercased bytes.
///
/// GTA VI `1.0.2.1` (`skel_bone_id_to_idx`, RVA `0x000746E0`) keys skeleton bones by the
/// 32-bit lowercase JOAAT hash of their bone name (e.g. `b"SKEL_Pelvis"`).
#[inline]
pub const fn joaat_lower_const(s: &[u8]) -> u32 {
    let mut h = 0u32;
    let mut i = 0usize;
    while i < s.len() {
        let b = s[i];
        let c = if b >= b'A' && b <= b'Z' { b + 32 } else { b };
        h = h.wrapping_add(c as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h = h.wrapping_add(h << 15);
    h
}

// ---------------------------------------------------------------------------
// Vector & Quaternion Math
// ---------------------------------------------------------------------------

#[inline]
pub fn vec3_add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub fn vec3_sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn vec3_scale(v: Vec3, s: f32) -> Vec3 {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
pub fn vec3_lerp(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
pub fn vec3_dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub fn vec3_len(v: Vec3) -> f32 {
    vec3_dot(v, v).sqrt()
}

#[inline]
pub fn vec3_dist(a: Vec3, b: Vec3) -> f32 {
    vec3_len(vec3_sub(a, b))
}

#[inline]
pub fn quat_dot(a: Quat, b: Quat) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

/// Normalizes `q` into a unit quaternion, returning [`QUAT_IDENTITY`] for degenerate/non-finite inputs.
#[inline]
pub fn quat_normalize(q: Quat) -> Quat {
    let n2 = quat_dot(q, q);
    if !n2.is_finite() || n2 < 1e-12 {
        return QUAT_IDENTITY;
    }
    let inv = n2.sqrt().recip();
    [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
}

/// Unit quaternion conjugate (inverse for unit quaternions).
#[inline]
pub const fn quat_conj(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

/// Hamilton quaternion product `a * b` (applies rotation `b` first, then `a`).
#[inline]
pub fn quat_mul(a: Quat, b: Quat) -> Quat {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Rotates `v` by unit quaternion `q` (matches RAGE / `GotTwoApples-public/src/hook.rs:8875`).
#[inline]
pub fn quat_rot(q: Quat, v: Vec3) -> Vec3 {
    let tx = 2.0 * (q[1] * v[2] - q[2] * v[1]);
    let ty = 2.0 * (q[2] * v[0] - q[0] * v[2]);
    let tz = 2.0 * (q[0] * v[1] - q[1] * v[0]);
    [
        v[0] + q[3] * tx + (q[1] * tz - q[2] * ty),
        v[1] + q[3] * ty + (q[2] * tx - q[0] * tz),
        v[2] + q[3] * tz + (q[0] * ty - q[1] * tx),
    ]
}

/// Rotates `v` by `conj(q)` (inverse rotation for unit quaternion `q`).
#[inline]
pub fn quat_rot_inv(q: Quat, v: Vec3) -> Vec3 {
    quat_rot(quat_conj(q), v)
}

/// Hemisphere-aligned normalized linear interpolation (NLERP) between `a` and `b`.
#[inline]
pub fn quat_nlerp(a: Quat, b: Quat, alpha: f32) -> Quat {
    let t = alpha.clamp(0.0, 1.0);
    let sign = if quat_dot(a, b) < 0.0 { -1.0 } else { 1.0 };
    quat_normalize([
        a[0] + (sign * b[0] - a[0]) * t,
        a[1] + (sign * b[1] - a[1]) * t,
        a[2] + (sign * b[2] - a[2]) * t,
        a[3] + (sign * b[3] - a[3]) * t,
    ])
}

/// Geodesic angular distance in degrees (`0.0..=180.0`) between two unit quaternions,
/// invariant to sign (`q` and `-q` have `0.0°` distance).
///
/// Uses `2 * atan2(|(conj(a) * b).xyz|, |(conj(a) * b).w|)` instead of `acos(dot)` so small
/// angles (`< 0.05°`) keep full `f32` precision instead of suffering catastrophic cancellation.
#[inline]
pub fn quat_angle_deg(a: Quat, b: Quat) -> f32 {
    let q_err = quat_mul(quat_conj(quat_normalize(a)), quat_normalize(b));
    let sin_half = vec3_len([q_err[0], q_err[1], q_err[2]]);
    let cos_half = q_err[3].abs();
    (2.0 * sin_half.atan2(cos_half)).to_degrees()
}

/// Builds a unit quaternion rotating by `angle_rad` around `axis` (normalized internally).
#[inline]
pub fn quat_from_axis_angle(axis: Vec3, angle_rad: f32) -> Quat {
    let len = vec3_len(axis);
    if !len.is_finite() || len < 1e-8 || !angle_rad.is_finite() {
        return QUAT_IDENTITY;
    }
    let (s, c) = (angle_rad * 0.5).sin_cos();
    let inv = s / len;
    quat_normalize([axis[0] * inv, axis[1] * inv, axis[2] * inv, c])
}

/// Builds a pure upright yaw quaternion around `+Z` matching GTA/RAGE `heading_rad`
/// (`right = [cos h, sin h, 0]`, `forward = [-sin h, cos h, 0]`, `up = [0, 0, 1]`).
#[inline]
pub fn quat_from_heading_rad(heading_rad: f32) -> Quat {
    if !heading_rad.is_finite() {
        return QUAT_IDENTITY;
    }
    let (s, c) = (heading_rad * 0.5).sin_cos();
    [0.0, 0.0, s, c]
}

/// Converts a right-handed orthonormal 3x3 rotation matrix given by its 3 **columns**
/// `(c0, c1, c2)` into a unit quaternion (Shepperd's method).
pub fn quat_from_mat3_cols(c0: Vec3, c1: Vec3, c2: Vec3) -> Quat {
    // Matrix entries m[row][col]:
    let m00 = c0[0];
    let m10 = c0[1];
    let m20 = c0[2];
    let m01 = c1[0];
    let m11 = c1[1];
    let m21 = c1[2];
    let m02 = c2[0];
    let m12 = c2[1];
    let m22 = c2[2];

    let trace = m00 + m11 + m22;
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).max(1e-12).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).max(1e-12).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).max(1e-12).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s]
    };
    quat_normalize(q)
}

/// Extracts bind-pose object-space position from a RAGE column-major `invBindPose` 4x4 matrix
/// `(c0@+0x00, c1@+0x10, c2@+0x20, c3@+0x30)`.
///
/// Exact match with `GotTwoApples-public/src/hook.rs:14376` (`p_bind = -R_inv^T * c3`).
#[inline]
pub fn bind_pos_from_inv(c0: Vec3, c1: Vec3, c2: Vec3, c3: Vec3) -> Vec3 {
    [
        -(c0[0] * c3[0] + c0[1] * c3[1] + c0[2] * c3[2]),
        -(c1[0] * c3[0] + c1[1] * c3[1] + c1[2] * c3[2]),
        -(c2[0] * c3[0] + c2[1] * c3[1] + c2[2] * c3[2]),
    ]
}

/// Extracts bind-pose object-space unit quaternion from a RAGE column-major `invBindPose` matrix
/// `(c0, c1, c2)`.
///
/// Since `R_inv` has columns `(c0, c1, c2)`, `R_bind = R_inv^T` has rows `(c0, c1, c2)`, i.e.
/// columns `([c0[0], c1[0], c2[0]], [c0[1], c1[1], c2[1]], [c0[2], c1[2], c2[2]])`.
#[inline]
pub fn bind_quat_from_inv(c0: Vec3, c1: Vec3, c2: Vec3) -> Quat {
    quat_from_mat3_cols(
        [c0[0], c1[0], c2[0]],
        [c0[1], c1[1], c2[1]],
        [c0[2], c1[2], c2[2]],
    )
}

/// Computes the non-upright pitch/roll tilt quaternion `q_tilt = conj(q_yaw) * q_entity` from a
/// ped's `CEntity` basis `(right, forward, up)`.
///
/// Returns [`QUAT_IDENTITY`] when the entity is already upright (`up[2] >= 0.9995`), avoiding
/// noise on normal walking/running frames while accurately folding full 3D pitch/roll during
/// ragdolls, dives, swimming, or skydiving.
#[inline]
pub fn entity_tilt_quat(right: Vec3, forward: Vec3, up: Vec3) -> Quat {
    if !up[2].is_finite() || up[2] >= 0.9995 {
        return QUAT_IDENTITY;
    }
    let heading_rad = (-forward[0]).atan2(forward[1]);
    let q_yaw = quat_from_heading_rad(heading_rad);
    let q_ent = quat_from_mat3_cols(right, forward, up);
    quat_normalize(quat_mul(quat_conj(q_yaw), q_ent))
}

// ---------------------------------------------------------------------------
// Smallest-Three Quaternion Quantisation (Phase 2 wire prep)
// ---------------------------------------------------------------------------

/// Packs a unit quaternion into 48 bits (`[u8; 6]`) using smallest-three encoding:
/// - bits `0..2`: `max_idx` (`0..=3`, largest-magnitude component omitted)
/// - bits `2..17`, `17..32`, `32..47`: 3 × 15-bit signed values in `[-16383, +16383]`
/// - bit `47`: spare `0`
///
/// Maximum angular reconstruction error is `~0.005°` (`< 0.01°`).
pub fn pack_quat_48(q: Quat) -> [u8; 6] {
    let q = quat_normalize(q);
    let mut max_idx = 0usize;
    let mut max_abs = q[0].abs();
    for i in 1..4 {
        let a = q[i].abs();
        if a > max_abs {
            max_abs = a;
            max_idx = i;
        }
    }
    let sign = if q[max_idx] < 0.0 { -1.0 } else { 1.0 };

    let mut comps = [0u64; 3];
    let mut dst = 0usize;
    for i in 0..4 {
        if i == max_idx {
            continue;
        }
        let v = (q[i] * sign / INV_SQRT_2).clamp(-1.0, 1.0);
        let qi = (v * Q48_MAX_SIGNED).round() as i32;
        // Offset-binary encode [-16383, +16383] into [0, 32766] (fits in 15 bits: 0..=32767).
        let encoded = (qi.clamp(-16_383, 16_383) + 16_383) as u64;
        comps[dst] = encoded & 0x7FFF;
        dst += 1;
    }

    let packed: u64 = (max_idx as u64)
        | (comps[0] << 2)
        | (comps[1] << 17)
        | (comps[2] << 32);
    let le = packed.to_le_bytes();
    [le[0], le[1], le[2], le[3], le[4], le[5]]
}

/// Unpacks a 48-bit smallest-three quaternion encoded by [`pack_quat_48`].
pub fn unpack_quat_48(bytes: [u8; 6]) -> Quat {
    let packed = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], 0, 0,
    ]);
    let max_idx = (packed & 0x3) as usize;
    let raw = [
        ((packed >> 2) & 0x7FFF) as i32,
        ((packed >> 17) & 0x7FFF) as i32,
        ((packed >> 32) & 0x7FFF) as i32,
    ];

    let mut q = [0.0f32; 4];
    let mut sum_sq = 0.0f32;
    let mut src = 0usize;
    for i in 0..4 {
        if i == max_idx {
            continue;
        }
        let signed = (raw[src] - 16_383).clamp(-16_383, 16_383) as f32;
        let v = (signed / Q48_MAX_SIGNED) * INV_SQRT_2;
        q[i] = v;
        sum_sq += v * v;
        src += 1;
    }
    q[max_idx] = (1.0 - sum_sq).max(0.0).sqrt();
    quat_normalize(q)
}

/// Packs a unit quaternion into 32 bits (`u32`) using smallest-three encoding:
/// - bits `0..2`: `max_idx` (`0..=3`)
/// - bits `2..12`, `12..22`, `22..32`: 3 × 10-bit signed values in `[-511, +511]`
///
/// Maximum angular reconstruction error is `~0.16°` (suited for close-range fingers / far LOD).
pub fn pack_quat_32(q: Quat) -> u32 {
    let q = quat_normalize(q);
    let mut max_idx = 0usize;
    let mut max_abs = q[0].abs();
    for i in 1..4 {
        let a = q[i].abs();
        if a > max_abs {
            max_abs = a;
            max_idx = i;
        }
    }
    let sign = if q[max_idx] < 0.0 { -1.0 } else { 1.0 };

    let mut comps = [0u32; 3];
    let mut dst = 0usize;
    for i in 0..4 {
        if i == max_idx {
            continue;
        }
        let v = (q[i] * sign / INV_SQRT_2).clamp(-1.0, 1.0);
        let qi = (v * Q32_MAX_SIGNED).round() as i32;
        comps[dst] = ((qi.clamp(-511, 511) + 511) as u32) & 0x3FF;
        dst += 1;
    }

    (max_idx as u32) | (comps[0] << 2) | (comps[1] << 12) | (comps[2] << 22)
}

/// Unpacks a 32-bit smallest-three quaternion encoded by [`pack_quat_32`].
pub fn unpack_quat_32(packed: u32) -> Quat {
    let max_idx = (packed & 0x3) as usize;
    let raw = [
        ((packed >> 2) & 0x3FF) as i32,
        ((packed >> 12) & 0x3FF) as i32,
        ((packed >> 22) & 0x3FF) as i32,
    ];

    let mut q = [0.0f32; 4];
    let mut sum_sq = 0.0f32;
    let mut src = 0usize;
    for i in 0..4 {
        if i == max_idx {
            continue;
        }
        let signed = (raw[src] - 511).clamp(-511, 511) as f32;
        let v = (signed / Q32_MAX_SIGNED) * INV_SQRT_2;
        q[i] = v;
        sum_sq += v * v;
        src += 1;
    }
    q[max_idx] = (1.0 - sum_sq).max(0.0).sqrt();
    quat_normalize(q)
}

// ---------------------------------------------------------------------------
// Canonical Bone-Tag Palette (`POSE_PALETTE_V1`)
// ---------------------------------------------------------------------------

/// One entry in the canonical versioned bone palette (`POSE_PALETTE_V1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteBoneSpec {
    pub name: &'static str,
    pub tag_hash: u32,
    /// Canonical parent palette index (`None` for `SKEL_ROOT`). Guaranteed `< self_index` so
    /// iterating `0..PALETTE_LEN` is strictly topological.
    pub parent: Option<u8>,
    /// `true` for Tier-1 core body bones (`0..CORE_BONE_COUNT`), `false` for Tier-2 extras/fingers.
    pub is_core: bool,
}

const fn bone(name: &'static str, parent: Option<u8>, is_core: bool) -> PaletteBoneSpec {
    PaletteBoneSpec {
        name,
        tag_hash: joaat_lower_const(name.as_bytes()),
        parent,
        is_core,
    }
}

/// Canonical bone palette (`POSE_PALETTE_V1`, 51 entries: 30 Tier-1 core + 21 Tier-2 neck/fingers).
///
/// Every entry's `parent` strictly precedes it in array order.
pub const POSE_PALETTE_V1: [PaletteBoneSpec; 51] = [
    // Tier 1: Core Full-Body (0..30)
    // Parent links match verified GTA VI 1.0.2.1 dumps (Jason 0xFBF1DAE41545B75D & Lucia 0x7993ED5CA8978529):
    // - `SKEL_Pelvis` and `SKEL_Spine_Root` are siblings both parented to `SKEL_ROOT` (0).
    // - `SKEL_L_Clavicle` and `SKEL_R_Clavicle` are parented to `SKEL_Spine6` (9).
    bone("SKEL_ROOT", None, true),            // 0
    bone("SKEL_Pelvis", Some(0), true),       // 1
    bone("SKEL_Spine_Root", Some(0), true),   // 2
    bone("SKEL_Spine0", Some(2), true),       // 3
    bone("SKEL_Spine1", Some(3), true),       // 4
    bone("SKEL_Spine2", Some(4), true),       // 5
    bone("SKEL_Spine3", Some(5), true),       // 6
    bone("SKEL_Spine4", Some(6), true),       // 7
    bone("SKEL_Spine5", Some(7), true),       // 8
    bone("SKEL_Spine6", Some(8), true),       // 9
    bone("SKEL_Neck0", Some(9), true),        // 10
    bone("SKEL_Head", Some(10), true),        // 11
    bone("SKEL_L_Clavicle", Some(9), true),   // 12
    bone("SKEL_L_UpperArm", Some(12), true),  // 13
    bone("SKEL_L_Forearm", Some(13), true),   // 14
    bone("SKEL_L_Hand", Some(14), true),      // 15
    bone("SKEL_R_Clavicle", Some(9), true),   // 16
    bone("SKEL_R_UpperArm", Some(16), true),  // 17
    bone("SKEL_R_Forearm", Some(17), true),   // 18
    bone("SKEL_R_Hand", Some(18), true),      // 19
    bone("SKEL_L_Thigh", Some(1), true),      // 20
    bone("SKEL_L_Calf", Some(20), true),      // 21
    bone("SKEL_L_Foot", Some(21), true),      // 22
    bone("SKEL_L_Toe0", Some(22), true),      // 23
    bone("SKEL_R_Thigh", Some(1), true),      // 24
    bone("SKEL_R_Calf", Some(24), true),      // 25
    bone("SKEL_R_Foot", Some(25), true),      // 26
    bone("SKEL_R_Toe0", Some(26), true),      // 27
    bone("PH_L_Hand", Some(15), true),        // 28
    bone("PH_R_Hand", Some(19), true),        // 29
    // Tier 2: Optional Neck1 + Proximal/Middle Fingers (30..51)
    bone("SKEL_Neck1", Some(10), false),      // 30
    bone("SKEL_L_Finger00", Some(15), false), // 31
    bone("SKEL_L_Finger01", Some(31), false), // 32
    bone("SKEL_L_Finger10", Some(15), false), // 33
    bone("SKEL_L_Finger11", Some(33), false), // 34
    bone("SKEL_L_Finger20", Some(15), false), // 35
    bone("SKEL_L_Finger21", Some(35), false), // 36
    bone("SKEL_L_Finger30", Some(15), false), // 37
    bone("SKEL_L_Finger31", Some(37), false), // 38
    bone("SKEL_L_Finger40", Some(15), false), // 39
    bone("SKEL_L_Finger41", Some(39), false), // 40
    bone("SKEL_R_Finger00", Some(19), false), // 41
    bone("SKEL_R_Finger01", Some(41), false), // 42
    bone("SKEL_R_Finger10", Some(19), false), // 43
    bone("SKEL_R_Finger11", Some(43), false), // 44
    bone("SKEL_R_Finger20", Some(19), false), // 45
    bone("SKEL_R_Finger21", Some(45), false), // 46
    bone("SKEL_R_Finger30", Some(19), false), // 47
    bone("SKEL_R_Finger31", Some(47), false), // 48
    bone("SKEL_R_Finger40", Some(19), false), // 49
    bone("SKEL_R_Finger41", Some(49), false), // 50
];

/// Total number of entries in [`POSE_PALETTE_V1`].
pub const PALETTE_LEN: usize = POSE_PALETTE_V1.len();

/// Bitmask covering all Tier-1 core body bones (`0..CORE_BONE_COUNT`).
pub const CORE_BONE_MASK: u64 = (1u64 << CORE_BONE_COUNT) - 1;

// ---------------------------------------------------------------------------
// Retargeting Mode, Bind-Pose Model & Canonical Pose Sample
// ---------------------------------------------------------------------------

/// How parent-relative rotations are encoded and reconstructed across models.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RetargetMode {
    /// Rest-relative deformation relative to each bone's `invBindPose` orientation (default):
    /// - per canonical bone, take the source's object-space rotation delta from its own bind pose:
    ///   `D_obj[k] = q_obj[k] * conj(q_bind_obj[k])`, `D_rel[k] = conj(D_obj[cp]) * D_obj[k]`;
    /// - apply onto the destination's bind pose: `q_obj_dst[k] = D_obj_virtual[k] * q_bind_obj_dst[k]`;
    /// - walk the destination's real parent chain so extra/unmapped intermediate bones receive
    ///   identity rotation deltas (`q_dst[u] = q_dst[p] * q_bind_local_dst[u]`);
    /// - scale root/pelvis height delta by the bind pelvis-height ratio.
    #[default]
    RestNormalized,
    /// Legacy raw parent-relative local rotations `q_local[k] = conj(q_obj[cp]) * q_obj[k]`,
    /// reconstructed as `q_obj_dst[k] = q_obj_dst[cp] * q_local[k]`.
    ///
    /// Kept behind `[debug] pose_direct_local = true` for A/B diagnostics.
    DirectLocal,
}

/// One bone's live object-space TRS transform (as stored in `obj_base[slot]`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoneTransform {
    pub quat: Quat,
    pub pos: Vec3,
}

impl Default for BoneTransform {
    fn default() -> Self {
        Self {
            quat: QUAT_IDENTITY,
            pos: [0.0; 3],
        }
    }
}

/// One entry in a skeleton's pre-sorted topological FK / sub-bone propagation plan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TopoBoneEntry {
    /// Raw bone index (`0..total_bones`) in the skeleton.
    pub bone_idx: u16,
    /// Index of this bone's real parent inside the same topological entry list (`-1` if root or outside subtree).
    pub parent_entry: i16,
    /// Index into [`POSE_PALETTE_V1`] (`-1` if unmapped twist/corrective/clothing sub-bone).
    pub palette_idx: i16,
    /// `true` for the root anchor bone (`SKEL_ROOT`).
    pub is_root: bool,
    /// `true` for the pelvis anchor bone (`SKEL_Pelvis`).
    pub is_pelvis: bool,
    /// `true` for MetaPed clothing / accessory sub-skeleton bones (`bone_idx >= part0_bones`).
    pub is_clothing: bool,
    /// `true` when both this bone and its real parent (if any) have valid `invBindPose` data.
    pub has_valid_bind: bool,
    /// Sub-skeleton part index (`0` = `part0` base body, `1..=N` = MetaPed clothing sub-skeleton parts).
    pub part_index: u16,
    /// Nearest `part0` attach bone index (`bone_idx` for `part0` bones, or `-1` if detached).
    pub attach_bone: i16,
    /// Bind-pose local rotation relative to real parent `p`:
    /// `q_bind_local = conj(q_bind_obj[p]) * q_bind_obj[b]` (or `q_bind_obj[b]` if root).
    pub q_bind_local: Quat,
    /// Bind-pose offset from real parent `p` expressed in parent `p`'s bind-local frame:
    /// `v_bind_local = quat_rot_inv(q_bind_obj[p], p_bind_obj[b] - p_bind_obj[p])`.
    pub v_bind_local: Vec3,
}

/// Cached bind geometry, canonical palette mapping, and topological propagation order for one
/// skeleton (`(skel, part0_bones, model_hash)`). Built once per spawn / model swap; clothing
/// sub-skeleton entries (`part0_bones..total_bones`) can be refreshed cheaply via
/// [`SkeletonBindModel::update_sub_skeleton_with_bind`] without rebuilding `part0`.
#[derive(Clone, Debug)]
pub struct SkeletonBindModel {
    /// Base body (`part0`) bone count (`<= total_bones`).
    pub part0_bones: usize,
    pub total_bones: usize,
    /// Raw parent bone index (`-1` = root) for every bone `0..total_bones`.
    pub parents: Vec<i16>,
    /// Bind-pose object-space orientation for every bone `0..total_bones`.
    pub q_bind_obj: Vec<Quat>,
    /// Bind-pose object-space position for every bone `0..total_bones`.
    pub p_bind_obj: Vec<Vec3>,
    /// `true` for each bone `0..total_bones` whose `invBindPose` matrix was valid and readable.
    pub bind_valid: Vec<bool>,
    /// Per-bone part index (`0` = `part0`, `1..=part_count` = MetaPed clothing sub-skeletons).
    pub part_indices: Vec<u16>,
    /// Number of MetaPed clothing sub-skeleton parts (`0` when `total_bones == part0_bones`).
    pub part_count: u16,
    /// Nearest `part0` ancestor attach bone for every bone `0..total_bones` (`b` for `part0`, `-1` if detached).
    pub attach_bones: Vec<i16>,
    /// `palette_bone_idx[k]` = raw `bone_idx` (`0..total_bones`) for canonical bone `k`, or `-1`.
    pub palette_bone_idx: [i16; PALETTE_LEN],
    /// Raw bone index of `SKEL_ROOT` (`-1` if absent).
    pub root_bone_idx: i16,
    /// Raw bone index of `SKEL_Pelvis` (`-1` if absent).
    pub pelvis_bone_idx: i16,
    /// Number of matched Tier-1 core bones (`0..=CORE_BONE_COUNT`).
    pub mapped_core_count: usize,
    /// Number of matched Tier-2 extra/finger bones.
    pub mapped_extra_count: usize,
    /// Neutral standing leg height (pelvis-to-foot Z distance in bind pose, or `pelvis_bind_pos[2]`),
    /// clamped `>= 0.4 m`. Used to scale `root_delta`/`pelvis_delta` proportionally across models
    /// even when `CEntity` origin sits near pelvis height (`z ≈ -0.03..+0.06 m` in GTA VI).
    pub pelvis_bind_z: f32,
    /// Neutral `SKEL_ROOT` bind position in object space (falls back to `pelvis_bind_pos` if absent).
    pub root_bind_pos: Vec3,
    /// Neutral `SKEL_Pelvis` bind position in object space.
    pub pelvis_bind_pos: Vec3,
    /// Pre-sorted topological list of bones that are mapped in `POSE_PALETTE_V1` or descend from
    /// a mapped body bone (used by cross-model canonical retargeting).
    pub topo_entries: Vec<TopoBoneEntry>,
    /// Pre-sorted topological list of ALL `0..total_bones` (`part0` + MetaPed clothing sub-skeletons,
    /// with `part0` bones ordered before sub-skeleton bones at equal depth so `part0` wins slot
    /// deduplication). Used by exact same-model local-rotation FK.
    pub full_topo_entries: Vec<TopoBoneEntry>,
}

impl SkeletonBindModel {
    /// Builds a [`SkeletonBindModel`] treating all `parents.len()` bones as `part0`.
    pub fn build(
        parents: Vec<i16>,
        q_bind_obj: Vec<Quat>,
        p_bind_obj: Vec<Vec3>,
        palette_bone_idx: [i16; PALETTE_LEN],
    ) -> Self {
        let nb = parents
            .len()
            .min(q_bind_obj.len())
            .min(p_bind_obj.len())
            .min(MAX_SKELETON_BONES);
        Self::build_with_part0(nb, parents, q_bind_obj, p_bind_obj, palette_bone_idx)
    }

    /// Builds a [`SkeletonBindModel`] with explicit `part0_bones` separating base-body bones
    /// (`0..part0_bones`) from attached MetaPed clothing sub-skeleton bones
    /// (`part0_bones..total_bones`), treating all supplied bind transforms as valid.
    pub fn build_with_part0(
        part0_bones: usize,
        parents: Vec<i16>,
        q_bind_obj: Vec<Quat>,
        p_bind_obj: Vec<Vec3>,
        palette_bone_idx: [i16; PALETTE_LEN],
    ) -> Self {
        let nb = parents
            .len()
            .min(q_bind_obj.len())
            .min(p_bind_obj.len())
            .min(MAX_SKELETON_BONES);
        Self::build_with_part0_and_validity(
            part0_bones,
            parents,
            q_bind_obj,
            p_bind_obj,
            vec![true; nb],
            palette_bone_idx,
        )
    }

    /// Builds a [`SkeletonBindModel`] with explicit per-bone `invBindPose` validity flags.
    pub fn build_with_part0_and_validity(
        part0_bones: usize,
        parents: Vec<i16>,
        q_bind_obj: Vec<Quat>,
        p_bind_obj: Vec<Vec3>,
        bind_valid: Vec<bool>,
        palette_bone_idx: [i16; PALETTE_LEN],
    ) -> Self {
        let nb = parents
            .len()
            .min(q_bind_obj.len())
            .min(p_bind_obj.len())
            .min(bind_valid.len())
            .min(MAX_SKELETON_BONES);
        let p0_nb = part0_bones.min(nb);

        let mut clean_palette = [-1i16; PALETTE_LEN];
        let mut mapped_core_count = 0usize;
        let mut mapped_extra_count = 0usize;
        for (k, &b_raw) in palette_bone_idx.iter().enumerate() {
            if b_raw >= 0 && (b_raw as usize) < nb {
                clean_palette[k] = b_raw;
                if POSE_PALETTE_V1[k].is_core {
                    mapped_core_count += 1;
                } else {
                    mapped_extra_count += 1;
                }
            }
        }

        let root_bone_idx = clean_palette[PALETTE_IDX_ROOT];
        let pelvis_bone_idx = clean_palette[PALETTE_IDX_PELVIS];
        let (pelvis_bind_pos, pelvis_bind_z) = if pelvis_bone_idx >= 0 {
            let p = p_bind_obj[pelvis_bone_idx as usize];
            let lf = clean_palette[PALETTE_IDX_L_FOOT];
            let rf = clean_palette[PALETTE_IDX_R_FOOT];
            let leg_z = match (
                (lf >= 0 && (lf as usize) < nb && bind_valid[lf as usize])
                    .then(|| p_bind_obj[lf as usize][2]),
                (rf >= 0 && (rf as usize) < nb && bind_valid[rf as usize])
                    .then(|| p_bind_obj[rf as usize][2]),
            ) {
                (Some(lz), Some(rz)) => p[2] - lz.min(rz),
                (Some(fz), None) | (None, Some(fz)) => p[2] - fz,
                (None, None) => {
                    // Fallback when feet aren't in the palette (some ambient NPCs): estimate
                    // standing leg height from the lowest valid `part0` bind bone.
                    let mut min_z = f32::INFINITY;
                    for b in 0..p0_nb {
                        if bind_valid[b] && p_bind_obj[b][2].is_finite() {
                            min_z = min_z.min(p_bind_obj[b][2]);
                        }
                    }
                    if min_z.is_finite() && (p[2] - min_z) > 0.35 && (p[2] - min_z) < 2.2 {
                        p[2] - min_z
                    } else {
                        p[2]
                    }
                }
            };
            let z_scale = if leg_z.is_finite() && leg_z > 0.3 {
                leg_z
            } else if p[2].is_finite() && p[2] >= 0.4 {
                p[2]
            } else {
                0.95
            };
            (p, z_scale)
        } else {
            ([0.0, 0.0, 0.96], 0.96)
        };
        let root_bind_pos = if root_bone_idx >= 0
            && (root_bone_idx as usize) < nb
            && bind_valid[root_bone_idx as usize]
        {
            p_bind_obj[root_bone_idx as usize]
        } else {
            pelvis_bind_pos
        };

        let mut model = Self {
            part0_bones: p0_nb,
            total_bones: nb,
            parents: parents[..nb].to_vec(),
            q_bind_obj: q_bind_obj[..nb].to_vec(),
            p_bind_obj: p_bind_obj[..nb].to_vec(),
            bind_valid: bind_valid[..nb].to_vec(),
            part_indices: Vec::new(),
            part_count: 0,
            attach_bones: Vec::new(),
            palette_bone_idx: clean_palette,
            root_bone_idx,
            pelvis_bone_idx,
            mapped_core_count,
            mapped_extra_count,
            pelvis_bind_z,
            root_bind_pos,
            pelvis_bind_pos,
            topo_entries: Vec::new(),
            full_topo_entries: Vec::new(),
        };
        model.rebuild_topologies();
        model
    }

    /// Cheaply refreshes the MetaPed clothing sub-skeleton (`part0_bones..total_bones`) when
    /// clothing parts stream or fluctuate, preserving all cached `part0` bind data and palette tags.
    pub fn update_sub_skeleton(&mut self, sub_parents: &[i16]) {
        let len = sub_parents.len();
        let q = vec![QUAT_IDENTITY; len];
        let p = vec![[0.0f32; 3]; len];
        let v = vec![false; len];
        self.update_sub_skeleton_with_bind(sub_parents, &q, &p, &v);
    }

    /// Cheaply refreshes the MetaPed clothing sub-skeleton (`part0_bones..total_bones`) including
    /// real `invBindPose` rest transforms (`skel + 0x1A0`) so unmatched clothing bones can follow
    /// their `part0` attach bone rigidly via `obj_attach_new * inv(obj_attach_rest) * obj_clothing_rest`.
    pub fn update_sub_skeleton_with_bind(
        &mut self,
        sub_parents: &[i16],
        sub_q_bind: &[Quat],
        sub_p_bind: &[Vec3],
        sub_bind_valid: &[bool],
    ) {
        let p0 = self.part0_bones;
        let max_sub = MAX_SKELETON_BONES.saturating_sub(p0);
        let sub_len = sub_parents
            .len()
            .min(sub_q_bind.len())
            .min(sub_p_bind.len())
            .min(sub_bind_valid.len())
            .min(max_sub);
        let new_nb = p0 + sub_len;

        self.parents.truncate(p0);
        self.parents.extend_from_slice(&sub_parents[..sub_len]);
        self.q_bind_obj.truncate(p0);
        self.q_bind_obj.extend_from_slice(&sub_q_bind[..sub_len]);
        self.p_bind_obj.truncate(p0);
        self.p_bind_obj.extend_from_slice(&sub_p_bind[..sub_len]);
        self.bind_valid.truncate(p0);
        self.bind_valid.extend_from_slice(&sub_bind_valid[..sub_len]);
        self.total_bones = new_nb;
        self.rebuild_topologies();
    }

    /// Count of `part0` bones that are NOT mapped in `POSE_PALETTE_V1`.
    #[inline]
    pub fn unmapped_part0_count(&self) -> usize {
        self.part0_bones
            .saturating_sub(self.mapped_core_count + self.mapped_extra_count)
    }

    /// Count of MetaPed clothing sub-skeleton bones (`total_bones - part0_bones`).
    #[inline]
    pub fn clothing_bone_count(&self) -> usize {
        self.total_bones.saturating_sub(self.part0_bones)
    }

    fn rebuild_topologies(&mut self) {
        let nb = self.total_bones;
        let p0 = self.part0_bones;
        let mut bone_to_palette = vec![-1i16; nb];
        for (k, &b_raw) in self.palette_bone_idx.iter().enumerate() {
            if b_raw >= 0 && (b_raw as usize) < nb {
                let bu = b_raw as usize;
                if bone_to_palette[bu] < 0 {
                    bone_to_palette[bu] = k as i16;
                }
            }
        }

        // Partition `part0_bones..total_bones` into connected clothing sub-trees (`part_index >= 1`)
        // and resolve each clothing bone's `part0` attach bone.
        let mut part_indices = vec![0u16; nb];
        let mut attach_bones = vec![-1i16; nb];
        for (b, slot) in attach_bones.iter_mut().enumerate().take(p0) {
            *slot = b as i16;
        }
        let mut sub_root_to_part: Vec<(usize, u16)> = Vec::new();
        let mut next_part = 1u16;
        for b in p0..nb {
            let mut cur = b;
            let mut sub_root = b;
            let mut attach = -1i16;
            for _ in 0..64 {
                let p = self.parents[cur] as i32;
                if p < 0 || (p as usize) >= nb || p == cur as i32 {
                    break;
                }
                let pu = p as usize;
                if pu < p0 {
                    attach = pu as i16;
                    break;
                }
                sub_root = pu;
                cur = pu;
            }
            attach_bones[b] = attach;
            let part_id = if let Some(&(_, pid)) =
                sub_root_to_part.iter().find(|&&(sr, _)| sr == sub_root)
            {
                pid
            } else {
                let pid = next_part;
                next_part = next_part.saturating_add(1);
                sub_root_to_part.push((sub_root, pid));
                pid
            };
            part_indices[b] = part_id;
        }
        self.part_indices = part_indices;
        self.part_count = next_part.saturating_sub(1);
        self.attach_bones = attach_bones;

        let mut depth = vec![0u16; nb];
        let mut include_canonical = vec![false; nb];
        let root_b = self.root_bone_idx as i32;
        for b in 0..nb {
            let mut cur = b as i32;
            let mut d = 0u16;
            let mut inc = bone_to_palette[b] >= 0;
            for _ in 0..48 {
                let p = self.parents[cur as usize] as i32;
                if p < 0 || (p as usize) >= nb || p == cur {
                    break;
                }
                d += 1;
                // Propagate rigidly to all descendants of any mapped body bone (pelvis, spine,
                // limbs, head, and all MetaPed clothing sub-skeletons), while avoiding dragging
                // unmapped `part0` IK siblings attached directly to `SKEL_ROOT`.
                if bone_to_palette[p as usize] >= 0 && (p != root_b || b >= p0) {
                    inc = true;
                }
                cur = p;
            }
            depth[b] = d;
            include_canonical[b] = inc;
        }

        let build_entries = |order: &[usize]| -> Vec<TopoBoneEntry> {
            let mut bone_to_entry = vec![-1i16; nb];
            let mut entries = Vec::with_capacity(order.len());
            for &b in order {
                let p = self.parents[b] as i32;
                let has_raw_parent = p >= 0 && (p as usize) < nb && p != b as i32;
                let parent_entry = if has_raw_parent {
                    bone_to_entry[p as usize]
                } else {
                    -1
                };
                let (q_bind_local, v_bind_local, has_valid_bind) = if has_raw_parent {
                    let pu = p as usize;
                    let valid = self.bind_valid[b] && self.bind_valid[pu];
                    let qb_loc = quat_normalize(quat_mul(
                        quat_conj(self.q_bind_obj[pu]),
                        self.q_bind_obj[b],
                    ));
                    let vb_loc = quat_rot_inv(
                        self.q_bind_obj[pu],
                        vec3_sub(self.p_bind_obj[b], self.p_bind_obj[pu]),
                    );
                    (qb_loc, vb_loc, valid)
                } else {
                    (self.q_bind_obj[b], self.p_bind_obj[b], self.bind_valid[b])
                };
                let idx = entries.len() as i16;
                bone_to_entry[b] = idx;
                let pal = bone_to_palette[b];
                entries.push(TopoBoneEntry {
                    bone_idx: b as u16,
                    parent_entry,
                    palette_idx: pal,
                    is_root: b as i16 == self.root_bone_idx,
                    is_pelvis: pal == PALETTE_IDX_PELVIS as i16,
                    is_clothing: b >= p0,
                    has_valid_bind,
                    part_index: self.part_indices[b],
                    attach_bone: self.attach_bones[b],
                    q_bind_local,
                    v_bind_local,
                });
            }
            entries
        };

        let mut canonical_order: Vec<usize> = (0..nb).filter(|&b| include_canonical[b]).collect();
        canonical_order.sort_by_key(|&b| (depth[b], b >= p0, b));
        self.topo_entries = build_entries(&canonical_order);

        let mut full_order: Vec<usize> = (0..nb).collect();
        full_order.sort_by_key(|&b| (depth[b], b >= p0, b));
        self.full_topo_entries = build_entries(&full_order);
    }

    /// Returns `true` when enough Tier-1 core bones matched for humanoid pose retargeting.
    #[inline]
    pub const fn is_humanoid(&self) -> bool {
        self.mapped_core_count >= MIN_HUMANOID_CORE_BONES
    }

    /// Computes bind-pose parent-relative local orientation `conj(q_bind_obj[cp]) * q_bind_obj[k]`
    /// for canonical bone `k` (used by Phase 0 Check R6 to compare rest-pose bone axes across models).
    pub fn canonical_bind_local(&self, k: usize) -> Option<Quat> {
        if k >= PALETTE_LEN {
            return None;
        }
        let b = self.palette_bone_idx[k];
        if b < 0 {
            return None;
        }
        let q_b = self.q_bind_obj[b as usize];
        let mut p_opt = POSE_PALETTE_V1[k].parent;
        while let Some(p_idx) = p_opt {
            let pb = self.palette_bone_idx[p_idx as usize];
            if pb >= 0 {
                let q_p = self.q_bind_obj[pb as usize];
                return Some(quat_normalize(quat_mul(quat_conj(q_p), q_b)));
            }
            p_opt = POSE_PALETTE_V1[p_idx as usize].parent;
        }
        Some(q_b)
    }
}

// ---------------------------------------------------------------------------
// Verified RAGE FK & Exact Same-Model Local-Rotation Path
// ---------------------------------------------------------------------------

/// Runs forward kinematics from local-space TRS `(local_q, local_p)` over `parents[]` using the
/// in-game verified RAGE `crSkeleton` convention (Check R2):
/// - quaternions are Hamilton `[x, y, z, w]`;
/// - `obj[child].q = obj[parent].q * local[child].q`;
/// - `obj[child].p = obj[parent].p + quat_rot(obj[parent].q, local[child].p)`.
///
/// Sorts into topological depth order internally so arbitrary bone index ordering is supported.
pub fn fk_from_local_trs(
    parents: &[i16],
    local_q: &[Quat],
    local_p: &[Vec3],
) -> Vec<BoneTransform> {
    let nb = parents.len().min(local_q.len()).min(local_p.len());
    let mut depth = vec![0u16; nb];
    for b in 0..nb {
        let mut cur = b as i32;
        let mut d = 0u16;
        for _ in 0..64 {
            let p = parents[cur as usize] as i32;
            if p < 0 || (p as usize) >= nb || p == cur {
                break;
            }
            d += 1;
            cur = p;
        }
        depth[b] = d;
    }
    let mut order: Vec<usize> = (0..nb).collect();
    order.sort_by_key(|&b| (depth[b], b));

    let mut out = vec![BoneTransform::default(); nb];
    for b in order {
        let p = parents[b] as i32;
        let lq = quat_normalize(local_q[b]);
        let lp = local_p[b];
        if p >= 0 && (p as usize) < nb && p != b as i32 {
            let pt = out[p as usize];
            out[b] = BoneTransform {
                quat: quat_normalize(quat_mul(pt.quat, lq)),
                pos: vec3_add(pt.pos, quat_rot(pt.quat, lp)),
            };
        } else {
            out[b] = BoneTransform { quat: lq, pos: lp };
        }
    }
    out
}

/// Runs forward kinematics from local-space TRS `(local_q, local_p, local_scale)` over `parents[]`
/// using the in-game verified RAGE `crSkeleton` convention with per-bone scale propagation:
/// - `obj[child].q = obj[parent].q * local[child].q`;
/// - `obj[child].p = obj[parent].p + quat_rot(obj[parent].q, obj[parent].scale * local[child].p)`;
/// - `obj[child].scale = obj[parent].scale * local[child].scale`.
pub fn fk_from_local_trs_scaled(
    parents: &[i16],
    local_q: &[Quat],
    local_p: &[Vec3],
    local_scale: &[Vec3],
) -> Vec<BoneTransform> {
    let nb = parents
        .len()
        .min(local_q.len())
        .min(local_p.len())
        .min(local_scale.len());
    let mut depth = vec![0u16; nb];
    for b in 0..nb {
        let mut cur = b as i32;
        let mut d = 0u16;
        for _ in 0..64 {
            let p = parents[cur as usize] as i32;
            if p < 0 || (p as usize) >= nb || p == cur {
                break;
            }
            d += 1;
            cur = p;
        }
        depth[b] = d;
    }
    let mut order: Vec<usize> = (0..nb).collect();
    order.sort_by_key(|&b| (depth[b], b));

    let mut out = vec![BoneTransform::default(); nb];
    let mut obj_scale = vec![[1.0f32; 3]; nb];
    for b in order {
        let p = parents[b] as i32;
        let lq = quat_normalize(local_q[b]);
        let lp = local_p[b];
        let ls = local_scale[b];
        if p >= 0 && (p as usize) < nb && p != b as i32 {
            let pu = p as usize;
            let pt = out[pu];
            let ps = obj_scale[pu];
            let scaled_lp = [lp[0] * ps[0], lp[1] * ps[1], lp[2] * ps[2]];
            out[b] = BoneTransform {
                quat: quat_normalize(quat_mul(pt.quat, lq)),
                pos: vec3_add(pt.pos, quat_rot(pt.quat, scaled_lp)),
            };
            obj_scale[b] = [ps[0] * ls[0], ps[1] * ls[1], ps[2] * ls[2]];
        } else {
            out[b] = BoneTransform { quat: lq, pos: lp };
            obj_scale[b] = ls;
        }
    }
    out
}

/// Returns `true` when `src` and `dst` have identical base-body (`part0`) skeleton structure and
/// bone tags (exact 1:1 same-model match), allowing full-`part0` local rotation mirroring.
pub fn part0_skeletons_match(src: &SkeletonBindModel, dst: &SkeletonBindModel) -> bool {
    let p0 = src.part0_bones;
    p0 >= 16
        && p0 == dst.part0_bones
        && p0 <= src.parents.len()
        && p0 <= dst.parents.len()
        && src.parents[..p0] == dst.parents[..p0]
        && src.palette_bone_idx == dst.palette_bone_idx
}

/// Maps each destination bone index `d` in `0..dst_tags.len()` to the matching source bone index
/// with the same 32-bit bone tag hash, or `-1` if absent.
pub fn build_tag_bone_map(src_tags: &[u32], dst_tags: &[u32]) -> Vec<i16> {
    let mut out = vec![-1i16; dst_tags.len()];
    for (d, &dt) in dst_tags.iter().enumerate() {
        if dt == 0 {
            continue;
        }
        if let Some(s) = src_tags.iter().position(|&st| st == dt)
            && s <= i16::MAX as usize
        {
            out[d] = s as i16;
        }
    }
    out
}

/// Precomputed mapping from destination MetaPed clothing sub-skeleton bones
/// (`dst.part0_bones..dst.total_bones`) to matching source clothing bones
/// (`src.part0_bones..src.total_bones`).
///
/// Built once on spawn / clothing change so steady-state frame capture performs zero allocations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClothingBoneMap {
    /// Length = `dst.total_bones`. For `d < dst.part0_bones`, maps matching `part0` bone (`d` when
    /// same-model, or palette-matched `src` bone); for `d >= dst.part0_bones`, holds the matched
    /// source clothing bone index `s` (`>= src.part0_bones`) when both peds wear the same part,
    /// or `-1` when the destination bone should follow its `part0` attach bone rigidly.
    pub dst_to_src: Vec<i16>,
    /// Number of destination clothing bones (`>= dst.part0_bones`) matched to source clothing bones
    /// for direct local TRS copy.
    pub copied_clothing_bones: usize,
    /// Number of destination clothing bones (`>= dst.part0_bones`) that will follow their `part0`
    /// attach bone rigidly (`obj_attach_new * inv(obj_attach_rest) * obj_clothing_rest`).
    pub rigid_clothing_bones: usize,
    /// Number of destination MetaPed clothing parts that matched a source part.
    pub matched_parts: u16,
    /// Total destination MetaPed clothing parts (`dst.part_count`).
    pub total_parts: u16,
}

/// Builds a [`ClothingBoneMap`] mapping destination MetaPed clothing sub-skeleton bones
/// (`dst.part0_bones..dst.total_bones`) to source clothing bones.
///
/// **Safety rule (default LIVE-relative reattach):**
/// - Every clothing bone defaults to `dst_to_src[d] = -1` so the pose applier reattaches it from
///   the copy's own pre-override pose (`rel = inv(copy_orig_obj[parent]) * copy_orig_obj[bone]`,
///   re-applied under the overridden parent). This works cleanly regardless of clothing part load
///   order, slot aliasing, or collapsed parent bones.
/// - Source clothing local TRS is ONLY copied when BOTH `src_tags` and `dst_tags` are provided
///   **and** the bone's entire parent tag chain up to its matched `part0` attach bone is verified
///   identical (with `>= 80%` verified coverage across the part and no cross-part mixing).
pub fn build_clothing_bone_map(
    src: &SkeletonBindModel,
    dst: &SkeletonBindModel,
    src_tags: Option<&[u32]>,
    dst_tags: Option<&[u32]>,
) -> ClothingBoneMap {
    let dst_nb = dst.total_bones;
    let src_nb = src.total_bones;
    let dst_p0 = dst.part0_bones;
    let src_p0 = src.part0_bones;

    let mut dst_to_src = vec![-1i16; dst_nb];
    if part0_skeletons_match(src, dst) {
        for (b, slot) in dst_to_src.iter_mut().enumerate().take(dst_p0) {
            *slot = b as i16;
        }
    } else {
        for k in 0..PALETTE_LEN {
            let db = dst.palette_bone_idx[k];
            let sb = src.palette_bone_idx[k];
            if db >= 0 && sb >= 0 && (db as usize) < dst_p0 && (sb as usize) < src_p0 {
                dst_to_src[db as usize] = sb;
            }
        }
    }

    let dst_cloth_total = dst_nb.saturating_sub(dst_p0);
    let (Some(stags), Some(dtags)) = (src_tags, dst_tags) else {
        // Without verified bone tags on both skeletons, default EVERY clothing bone to
        // LIVE-relative reattach (`dst_to_src[d] = -1`).
        return ClothingBoneMap {
            dst_to_src,
            copied_clothing_bones: 0,
            rigid_clothing_bones: dst_cloth_total,
            matched_parts: 0,
            total_parts: dst.part_count,
        };
    };

    if dst_cloth_total == 0 || src_nb <= src_p0 {
        return ClothingBoneMap {
            dst_to_src,
            copied_clothing_bones: 0,
            rigid_clothing_bones: dst_cloth_total,
            matched_parts: 0,
            total_parts: dst.part_count,
        };
    }

    let mut src_claimed = vec![false; src_nb];

    // Track which source clothing part each destination clothing part has bound to, so `(part, tag)`
    // matches never cross-match a generic tag name from a different clothing part.
    let dst_pc = dst.part_count as usize;
    let mut dst_part_to_src_part = vec![0u16; dst_pc + 1];

    // Verify that walking `(d -> parent -> ... -> part0 attach)` and `(s -> parent -> ... -> part0
    // attach)` produces an identical non-zero clothing tag chain terminating at the exact same
    // matched `part0` attach bone.
    let parent_tag_chain_identical =
        |mut cur_d: usize, mut cur_s: usize, map: &[i16]| -> bool {
            for _ in 0..64 {
                let d_in_cloth = cur_d >= dst_p0;
                let s_in_cloth = cur_s >= src_p0;
                if d_in_cloth != s_in_cloth {
                    return false;
                }
                if !d_in_cloth {
                    // Reached `part0` attach bone: must be the matched `part0` bone, and if both
                    // tag slices provide a non-zero tag for it, those tags must also match.
                    if map.get(cur_d).copied().unwrap_or(-1) != cur_s as i16 {
                        return false;
                    }
                    let dt = dtags.get(cur_d).copied().unwrap_or(0);
                    let st = stags.get(cur_s).copied().unwrap_or(0);
                    if dt != 0 && st != 0 && dt != st {
                        return false;
                    }
                    return true;
                }
                let dt = dtags.get(cur_d).copied().unwrap_or(0);
                let st = stags.get(cur_s).copied().unwrap_or(0);
                if dt == 0 || dt != st {
                    return false;
                }
                let dp = dst.parents[cur_d] as i32;
                let sp = src.parents[cur_s] as i32;
                if dp < 0
                    || (dp as usize) >= dst_nb
                    || dp == cur_d as i32
                    || sp < 0
                    || (sp as usize) >= src_nb
                    || sp == cur_s as i32
                {
                    return false;
                }
                cur_d = dp as usize;
                cur_s = sp as usize;
            }
            false
        };

    // Walk destination bones in topological order so every clothing bone's parent is already
    // resolved in `dst_to_src`.
    for entry in &dst.full_topo_entries {
        if !entry.is_clothing {
            continue;
        }
        let d = entry.bone_idx as usize;
        let dp = dst.parents[d] as i32;
        if dp < 0 || (dp as usize) >= dst_nb || dp == d as i32 {
            continue;
        }
        let sp_i16 = dst_to_src[dp as usize];
        if sp_i16 < 0 || (sp_i16 as usize) >= src_nb {
            continue;
        }
        let sp = sp_i16;
        let d_pid = dst.part_indices[d] as usize;
        let bound_src_part = dst_part_to_src_part.get(d_pid).copied().unwrap_or(0);

        let d_tag = dtags.get(d).copied().unwrap_or(0);
        if d_tag == 0 {
            continue;
        }

        // Source local TRS is ONLY allowed when the entire parent tag chain up to the matched
        // `part0` attach bone is verified identical within the bound clothing part.
        if let Some(s) = (src_p0..src_nb).find(|&s| {
            !src_claimed[s]
                && src.parents[s] == sp
                && (bound_src_part == 0 || src.part_indices[s] == bound_src_part)
                && stags.get(s).copied().unwrap_or(0) == d_tag
                && parent_tag_chain_identical(d, s, &dst_to_src)
        }) {
            src_claimed[s] = true;
            dst_to_src[d] = s as i16;
            if d_pid > 0 && d_pid <= dst_pc && dst_part_to_src_part[d_pid] == 0 {
                dst_part_to_src_part[d_pid] = src.part_indices[s];
            }
        }
    }

    // Enforce part-level consistency: if a destination clothing part matched < 80% of its bones,
    // clear its partial matches so the entire part falls back cleanly to LIVE-relative reattach.
    let pc = dst.part_count as usize;
    let mut part_total = vec![0usize; pc + 1];
    let mut part_matched = vec![0usize; pc + 1];
    for d in dst_p0..dst_nb {
        let pid = dst.part_indices[d] as usize;
        if pid > 0 && pid <= pc {
            part_total[pid] += 1;
            if dst_to_src[d] >= 0 {
                part_matched[pid] += 1;
            }
        }
    }
    let mut part_accepted = vec![false; pc + 1];
    let mut matched_parts = 0u16;
    for pid in 1..=pc {
        if part_total[pid] > 0 && part_matched[pid] * 100 >= part_total[pid] * 80 {
            part_accepted[pid] = true;
            matched_parts = matched_parts.saturating_add(1);
        }
    }
    let mut copied_clothing_bones = 0usize;
    for d in dst_p0..dst_nb {
        let pid = dst.part_indices[d] as usize;
        if pid == 0 || pid > pc || !part_accepted[pid] {
            dst_to_src[d] = -1;
        } else if dst_to_src[d] >= 0 {
            copied_clothing_bones += 1;
        }
    }

    ClothingBoneMap {
        dst_to_src,
        copied_clothing_bones,
        rigid_clothing_bones: dst_cloth_total.saturating_sub(copied_clothing_bones),
        matched_parts,
        total_parts: dst.part_count,
    }
}

/// Captured full-skeleton (`part0` + matched MetaPed clothing sub-skeletons) local-space pose for
/// exact same-model mirroring.
///
/// Stores the source's parent-relative local rotation for every matched bone in `0..total_bones`
/// (up to [`MAX_SKELETON_BONES`]), plus local translations for `SKEL_ROOT`, `SKEL_Pelvis`, and
/// every matched MetaPed clothing bone (preserving cloth/hair physics offsets 1:1).
#[derive(Clone, Debug, PartialEq)]
pub struct LocalPoseFrame {
    pub part0_bones: usize,
    pub total_bones: usize,
    pub root_bone_idx: i16,
    pub pelvis_bone_idx: i16,
    /// Tilted source object-space position of `SKEL_ROOT` (applied to the root bone).
    pub root_pos: Vec3,
    pub has_root_pos: bool,
    /// Tilted source object-space position of `SKEL_Pelvis` (used if pelvis itself has no parent).
    pub pelvis_pos: Vec3,
    /// Source `SKEL_Pelvis` local translation in its parent's frame (preserves jump/crouch/climb
    /// delta whether root motion is authored on `SKEL_ROOT` or `SKEL_Pelvis`).
    pub pelvis_local_pos: Vec3,
    pub has_pelvis_local_pos: bool,
    /// Parent-relative local rotation for every bone `0..total_bones` (`tilt * q_obj[b]` for root
    /// bones, `conj(q_obj[p]) * q_obj[b]` for children). Indexed by destination bone index.
    pub local_quats: Vec<Quat>,
    /// Parent-relative local translation for bones where `is_pos_valid(b)` is `true` (used by
    /// matched MetaPed clothing bones to preserve cloth/hair simulation translations).
    pub local_pos: Vec<Vec3>,
    /// Bitset marking which bones (`0..MAX_SKELETON_BONES`) have a valid captured local rotation.
    pub valid_bits: [u64; MAX_SKELETON_BONES / 64],
    /// Bitset marking which bones (`0..MAX_SKELETON_BONES`) have a valid captured local position.
    pub pos_valid_bits: [u64; MAX_SKELETON_BONES / 64],
}

impl Default for LocalPoseFrame {
    fn default() -> Self {
        Self {
            part0_bones: 0,
            total_bones: 0,
            root_bone_idx: -1,
            pelvis_bone_idx: -1,
            root_pos: [0.0; 3],
            has_root_pos: false,
            pelvis_pos: [0.0; 3],
            pelvis_local_pos: [0.0; 3],
            has_pelvis_local_pos: false,
            local_quats: Vec::new(),
            local_pos: Vec::new(),
            valid_bits: [0u64; MAX_SKELETON_BONES / 64],
            pos_valid_bits: [0u64; MAX_SKELETON_BONES / 64],
        }
    }
}

impl LocalPoseFrame {
    #[inline]
    pub fn is_valid(&self, bone_idx: usize) -> bool {
        bone_idx < self.total_bones
            && bone_idx < self.local_quats.len()
            && bone_idx < MAX_SKELETON_BONES
            && (self.valid_bits[bone_idx >> 6] & (1u64 << (bone_idx & 63))) != 0
    }

    #[inline]
    pub fn set_valid(&mut self, bone_idx: usize) {
        if bone_idx < MAX_SKELETON_BONES {
            self.valid_bits[bone_idx >> 6] |= 1u64 << (bone_idx & 63);
        }
    }

    #[inline]
    pub fn is_pos_valid(&self, bone_idx: usize) -> bool {
        bone_idx < self.total_bones
            && bone_idx < self.local_pos.len()
            && bone_idx < MAX_SKELETON_BONES
            && (self.pos_valid_bits[bone_idx >> 6] & (1u64 << (bone_idx & 63))) != 0
    }

    #[inline]
    pub fn set_pos_valid(&mut self, bone_idx: usize) {
        if bone_idx < MAX_SKELETON_BONES {
            self.pos_valid_bits[bone_idx >> 6] |= 1u64 << (bone_idx & 63);
        }
    }

    /// Copies contents into `dst` without reallocating `dst.local_quats`/`local_pos` when capacity suffices.
    pub fn copy_into(&self, dst: &mut Self) {
        dst.part0_bones = self.part0_bones;
        dst.total_bones = self.total_bones;
        dst.root_bone_idx = self.root_bone_idx;
        dst.pelvis_bone_idx = self.pelvis_bone_idx;
        dst.root_pos = self.root_pos;
        dst.has_root_pos = self.has_root_pos;
        dst.pelvis_pos = self.pelvis_pos;
        dst.pelvis_local_pos = self.pelvis_local_pos;
        dst.has_pelvis_local_pos = self.has_pelvis_local_pos;
        dst.valid_bits = self.valid_bits;
        dst.pos_valid_bits = self.pos_valid_bits;
        dst.local_quats.clear();
        dst.local_quats.extend_from_slice(&self.local_quats);
        dst.local_pos.clear();
        dst.local_pos.extend_from_slice(&self.local_pos);
    }
}

// ---------------------------------------------------------------------------
// Networked Sparse `part0` Bone-Set Selection & Wire Encode/Decode Helpers
// ---------------------------------------------------------------------------

/// Deterministic, ancestor-closed sparse subset of `part0` bone indices (`< 1024`) selected from
/// a [`SkeletonBindModel`] for networked same-model `PlayerPoseMsg` streaming.
///
/// - Both sender and receiver on the same model derive the exact same [`Self::bone_set_id`] from
///   their `part0` skeleton topology (`part0_bones`, `parents[..part0_bones]`, `palette_bone_idx`).
/// - [`Self::bone_indices`] is sorted strictly ascending and ancestor-closed (every selected bone's
///   parent is also selected), guaranteeing single-pass capture of `<= MAX_NETWORK_PART0_BONES`
///   bones with zero missing intermediate links in spine, neck, limb, or finger chains.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part0BoneSet {
    /// Deterministic FNV-1a fingerprint of the `part0` topology (`>= 2`, never `0` or
    /// `POSE_BONE_SET_PALETTE_V1 = 1`).
    pub bone_set_id: u32,
    /// Strictly ascending raw `part0` bone indices (`len <= MAX_NETWORK_PART0_BONES`).
    pub bone_indices: Vec<u16>,
}

impl Part0BoneSet {
    /// Computes the deterministic `part0` topology fingerprint (`>= 2`).
    pub fn fingerprint_part0(bind: &SkeletonBindModel) -> u32 {
        let p0 = bind.part0_bones.min(bind.parents.len()).min(MAX_PART0_BONES);
        let mut h: u32 = 0x811C_9DC5;
        let mix = |h: &mut u32, bytes: &[u8]| {
            for &b in bytes {
                *h ^= u32::from(b);
                *h = h.wrapping_mul(0x0100_0193);
            }
        };
        mix(&mut h, b"G2A_PART0_V1");
        mix(&mut h, &(p0 as u32).to_le_bytes());
        for &p in &bind.parents[..p0] {
            mix(&mut h, &p.to_le_bytes());
        }
        for &pal in &bind.palette_bone_idx {
            mix(&mut h, &pal.to_le_bytes());
        }
        // Reserve `0` (unset) and `1` (`POSE_BONE_SET_PALETTE_V1`).
        if h <= 1 { 2 } else { h }
    }

    /// Deterministically selects an ancestor-closed sparse subset of `part0` bones up to
    /// `max_bones.min(MAX_NETWORK_PART0_BONES)`:
    /// 1. All mapped `POSE_PALETTE_V1` bones (core body + neck + fingers) + all their ancestors.
    /// 2. Non-leaf body bones (bones with at least one `part0` child, excluding strict descendants
    ///    of `SKEL_Head` so facial rig bones do not displace body/limb twist & corrective joints).
    /// 3. Remaining shallow non-head body bones until the budget is reached.
    pub fn from_bind_with_cap(bind: &SkeletonBindModel, max_bones: usize) -> Self {
        let p0 = bind.part0_bones.min(bind.parents.len()).min(MAX_PART0_BONES);
        let cap = max_bones.min(MAX_NETWORK_PART0_BONES).min(p0);
        let bone_set_id = Self::fingerprint_part0(bind);
        if p0 == 0 || cap == 0 {
            return Self {
                bone_set_id,
                bone_indices: Vec::new(),
            };
        }

        let mut selected = vec![false; p0];
        let mut count = 0usize;

        let collect_chain = |start: usize, selected: &[bool], out: &mut Vec<usize>| {
            out.clear();
            let mut cur = start;
            for _ in 0..64 {
                if cur >= p0 || selected[cur] || out.contains(&cur) {
                    break;
                }
                out.push(cur);
                let p = bind.parents[cur] as i32;
                if p < 0 || (p as usize) >= p0 || p == cur as i32 {
                    break;
                }
                cur = p as usize;
            }
        };

        let mut chain = Vec::with_capacity(32);

        // Priority 1: all mapped canonical palette bones + every ancestor along their chain.
        for &b_raw in &bind.palette_bone_idx {
            if b_raw >= 0 && (b_raw as usize) < p0 {
                collect_chain(b_raw as usize, &selected, &mut chain);
                if count + chain.len() <= cap {
                    for &b in &chain {
                        selected[b] = true;
                        count += 1;
                    }
                }
            }
        }

        // Precompute depth, head-descendant flag, and non-leaf flag over `0..p0`.
        let head_idx = bind.palette_bone_idx[PALETTE_IDX_HEAD];
        let mut depth = vec![0u16; p0];
        let mut is_head_desc = vec![false; p0];
        let mut has_child = vec![false; p0];
        for b in 0..p0 {
            let p = bind.parents[b] as i32;
            if p >= 0 && (p as usize) < p0 && p != b as i32 {
                has_child[p as usize] = true;
            }
            let mut cur = b;
            let mut d = 0u16;
            for _ in 0..64 {
                let cp = bind.parents[cur] as i32;
                if cp < 0 || (cp as usize) >= p0 || cp == cur as i32 {
                    break;
                }
                d += 1;
                if head_idx >= 0 && cp == head_idx as i32 {
                    is_head_desc[b] = true;
                }
                cur = cp as usize;
            }
            depth[b] = d;
        }

        // Priority 2: non-leaf body bones (excluding strict facial descendants of SKEL_Head).
        let mut prio2: Vec<usize> = (0..p0)
            .filter(|&b| !selected[b] && !is_head_desc[b] && has_child[b])
            .collect();
        prio2.sort_by_key(|&b| (depth[b], b));
        for b in prio2 {
            if count >= cap {
                break;
            }
            collect_chain(b, &selected, &mut chain);
            if !chain.is_empty() && count + chain.len() <= cap {
                for &idx in &chain {
                    selected[idx] = true;
                    count += 1;
                }
            }
        }

        // Priority 3: remaining shallow non-head body bones.
        if count < cap {
            let mut prio3: Vec<usize> = (0..p0)
                .filter(|&b| !selected[b] && !is_head_desc[b])
                .collect();
            prio3.sort_by_key(|&b| (depth[b], b));
            for b in prio3 {
                if count >= cap {
                    break;
                }
                collect_chain(b, &selected, &mut chain);
                if !chain.is_empty() && count + chain.len() <= cap {
                    for &idx in &chain {
                        selected[idx] = true;
                        count += 1;
                    }
                }
            }
        }

        let bone_indices: Vec<u16> = (0..p0)
            .filter(|&b| selected[b])
            .map(|b| b as u16)
            .collect();

        Self {
            bone_set_id,
            bone_indices,
        }
    }

    /// Selects the default sparse `part0` bone set (up to [`MAX_NETWORK_PART0_BONES`]).
    #[inline]
    pub fn from_bind(bind: &SkeletonBindModel) -> Self {
        Self::from_bind_with_cap(bind, MAX_NETWORK_PART0_BONES)
    }
}

/// Captures sparse parent-relative local rotations for `bone_set` plus `(pelvis_bind_z_mm,
/// pelvis_delta_m, root_quat)` from live object-space transforms (`src_obj_bones`, `src_valid`),
/// reusing `out_bones` with zero steady-state allocations.
///
/// Root tilt (`root_tilt`) is folded into root-level bone rotations and `pelvis_delta_m` so
/// ragdolls, swims, dives, and climbs reproduce 3D orientation accurately while `CEntity` remains
/// upright at interpolated `(pos, heading)`.
pub fn capture_part0_sparse_rotations_into(
    src_bind: &SkeletonBindModel,
    bone_set: &Part0BoneSet,
    src_obj_bones: &[BoneTransform],
    src_valid: &[bool],
    root_tilt: Quat,
    out_bones: &mut Vec<(u16, Quat)>,
) -> Option<(u16, Vec3, Quat)> {
    let p0 = src_bind
        .part0_bones
        .min(src_obj_bones.len())
        .min(src_valid.len())
        .min(src_bind.parents.len())
        .min(MAX_PART0_BONES);
    if p0 < MIN_HUMANOID_CORE_BONES {
        return None;
    }

    let tilt = quat_normalize(root_tilt);
    out_bones.clear();
    if out_bones.capacity() < bone_set.bone_indices.len() {
        out_bones.reserve(bone_set.bone_indices.len() - out_bones.capacity());
    }

    for &b_u16 in &bone_set.bone_indices {
        let b = b_u16 as usize;
        if b >= p0 || !src_valid[b] {
            continue;
        }
        let qb = quat_normalize(src_obj_bones[b].quat);
        let p = src_bind.parents[b] as i32;
        let lq = if p >= 0 && (p as usize) < p0 && p != b as i32 {
            let pu = p as usize;
            if !src_valid[pu] {
                continue;
            }
            let qp = quat_normalize(src_obj_bones[pu].quat);
            quat_normalize(quat_mul(quat_conj(qp), qb))
        } else {
            quat_normalize(quat_mul(tilt, qb))
        };
        out_bones.push((b_u16, lq));
    }

    if out_bones.len() < MIN_HUMANOID_CORE_BONES {
        return None;
    }

    let pelvis_bind_z_mm = (src_bind.pelvis_bind_z * 1000.0)
        .round()
        .clamp(400.0, 3000.0) as u16;

    // Prefer `SKEL_ROOT` for `pelvis_delta_m` because in GTA VI `SKEL_Pelvis` and `SKEL_Spine_Root`
    // are siblings both parented to `SKEL_ROOT` with `local_pos = [0, 0, 0]`.
    let root_b = src_bind.root_bone_idx;
    let pelvis_b = src_bind.pelvis_bone_idx;
    let (raw_delta, root_quat) = if root_b >= 0
        && (root_b as usize) < p0
        && src_valid[root_b as usize]
    {
        let ru = root_b as usize;
        let rp = quat_rot(tilt, src_obj_bones[ru].pos);
        let rq = quat_normalize(quat_mul(tilt, quat_normalize(src_obj_bones[ru].quat)));
        (vec3_sub(rp, src_bind.root_bind_pos), rq)
    } else if pelvis_b >= 0 && (pelvis_b as usize) < p0 && src_valid[pelvis_b as usize] {
        let pu = pelvis_b as usize;
        let pp = quat_rot(tilt, src_obj_bones[pu].pos);
        let pq = quat_normalize(quat_mul(tilt, quat_normalize(src_obj_bones[pu].quat)));
        (vec3_sub(pp, src_bind.pelvis_bind_pos), pq)
    } else {
        return None;
    };

    let pelvis_delta_m = [
        if raw_delta[0].is_finite() { raw_delta[0].clamp(-16.0, 16.0) } else { 0.0 },
        if raw_delta[1].is_finite() { raw_delta[1].clamp(-16.0, 16.0) } else { 0.0 },
        if raw_delta[2].is_finite() { raw_delta[2].clamp(-16.0, 16.0) } else { 0.0 },
    ];

    Some((pelvis_bind_z_mm, pelvis_delta_m, root_quat))
}

/// Decodes a same-model sparse `part0` bone list + `pelvis_delta_m` + `root_quat` into a reusable
/// [`LocalPoseFrame`] for [`apply_exact_local_pose_pure`] / `PoseHookEngine::publish_exact_local_pose`.
///
/// All MetaPed clothing bones (`part0_bones..total_bones`) and any omitted `part0` bones remain
/// unset (`valid == false`), so the applier automatically drives them via LIVE-relative reattach
/// (`rel = inv(copy_orig_obj[parent]) * copy_orig_obj[bone]` re-applied under the overridden parent).
pub fn decode_part0_sparse_into_local_pose(
    dst_bind: &SkeletonBindModel,
    pelvis_delta_m: Vec3,
    root_quat: Quat,
    has_root_quat: bool,
    bones: &[(u16, Quat)],
    out: &mut LocalPoseFrame,
) -> bool {
    let p0 = dst_bind.part0_bones.min(MAX_PART0_BONES);
    if p0 < MIN_HUMANOID_CORE_BONES || bones.is_empty() {
        return false;
    }
    let dst_nb = dst_bind.total_bones.min(MAX_SKELETON_BONES).max(p0);

    out.part0_bones = p0;
    out.total_bones = dst_nb;
    out.root_bone_idx = dst_bind.root_bone_idx;
    out.pelvis_bone_idx = dst_bind.pelvis_bone_idx;
    out.root_pos = vec3_add(dst_bind.root_bind_pos, pelvis_delta_m);
    out.has_root_pos = dst_bind.root_bone_idx >= 0;
    out.pelvis_pos = vec3_add(dst_bind.pelvis_bind_pos, pelvis_delta_m);
    out.pelvis_local_pos = [0.0; 3];
    // When `SKEL_ROOT` is present, `SKEL_Pelvis` inherits `root_pos` cleanly via its live local
    // offset (`[0, 0, 0]`); only apply `pelvis_pos` directly when `SKEL_ROOT` is absent.
    out.has_pelvis_local_pos = dst_bind.root_bone_idx < 0;
    out.valid_bits = [0u64; MAX_SKELETON_BONES / 64];
    out.pos_valid_bits = [0u64; MAX_SKELETON_BONES / 64];
    out.local_quats.clear();
    out.local_quats.resize(dst_nb, QUAT_IDENTITY);
    out.local_pos.clear();
    out.local_pos.resize(dst_nb, [0.0; 3]);

    let mut valid_count = 0usize;
    for &(b_u16, q) in bones {
        let b = b_u16 as usize;
        if b < p0 {
            out.local_quats[b] = quat_normalize(q);
            out.set_valid(b);
            valid_count += 1;
        }
    }

    if has_root_quat
        && dst_bind.root_bone_idx >= 0
        && (dst_bind.root_bone_idx as usize) < p0
        && !out.is_valid(dst_bind.root_bone_idx as usize)
    {
        let ru = dst_bind.root_bone_idx as usize;
        out.local_quats[ru] = quat_normalize(root_quat);
        out.set_valid(ru);
        valid_count += 1;
    }

    valid_count >= MIN_HUMANOID_CORE_BONES
}

/// Encodes a [`CanonicalPose`] into a sorted `(palette_idx, quat)` wire bone list for the
/// cross-model `POSE_BONE_SET_PALETTE_V1` fallback format.
pub fn encode_canonical_to_wire_bones(pose: &CanonicalPose, out: &mut Vec<(u16, Quat)>) {
    out.clear();
    for k in 0..PALETTE_LEN {
        if (pose.bone_mask & (1u64 << k)) != 0 {
            out.push((k as u16, quat_normalize(pose.q_local[k])));
        }
    }
}

/// Decodes a cross-model `POSE_BONE_SET_PALETTE_V1` wire bone list into a [`CanonicalPose`]
/// (`RetargetMode::RestNormalized`) ready for [`reconstruct_canonical_rotations`].
pub fn decode_palette_wire_into_canonical_pose(
    pelvis_bind_z_mm: u16,
    pelvis_delta_m: Vec3,
    root_quat: Quat,
    has_root_quat: bool,
    bones: &[(u16, Quat)],
) -> CanonicalPose {
    let mut pose = CanonicalPose {
        mode: RetargetMode::RestNormalized,
        bone_mask: 0,
        pelvis_bind_z: (f32::from(pelvis_bind_z_mm) / 1000.0).max(0.4),
        root_delta: pelvis_delta_m,
        has_root_delta: true,
        pelvis_delta: pelvis_delta_m,
        pelvis_root_quat: if has_root_quat {
            quat_normalize(root_quat)
        } else {
            QUAT_IDENTITY
        },
        q_local: [QUAT_IDENTITY; PALETTE_LEN],
    };
    for &(k_u16, q) in bones {
        let k = k_u16 as usize;
        if k < PALETTE_LEN {
            let nq = quat_normalize(q);
            pose.q_local[k] = nq;
            pose.bone_mask |= 1u64 << k;
            if k == PALETTE_IDX_PELVIS {
                pose.pelvis_root_quat = nq;
            }
        }
    }
    pose
}

/// Captures a full-skeleton [`LocalPoseFrame`] mapped onto destination `dst_bind` using
/// `clothing_map` (reusing `out`'s buffers with zero heap allocations on steady-state frames).
///
/// - Captures local rotations for all `part0` bones (`0..part0_bones`) plus root/pelvis position.
/// - Captures full local TRS (`local_quats` + `local_pos`) for every destination MetaPed clothing
///   bone (`part0_bones..dst_bind.total_bones`) matched in `clothing_map`.
/// - Leaves unmatched destination clothing bones unset so the applier drives them rigidly from
///   their `part0` attach bone via `obj_attach_new * inv(obj_attach_rest) * obj_clothing_rest`.
pub fn capture_exact_local_pose_for_dst_into(
    src_bind: &SkeletonBindModel,
    dst_bind: &SkeletonBindModel,
    clothing_map: Option<&ClothingBoneMap>,
    src_obj_bones: &[BoneTransform],
    src_valid: &[bool],
    root_tilt: Quat,
    out: &mut LocalPoseFrame,
) -> bool {
    let p0 = src_bind
        .part0_bones
        .min(dst_bind.part0_bones)
        .min(src_obj_bones.len())
        .min(src_valid.len())
        .min(src_bind.parents.len())
        .min(MAX_PART0_BONES);
    if p0 < 12 {
        return false;
    }

    let dst_nb = dst_bind.total_bones.min(MAX_SKELETON_BONES).max(p0);
    let src_nb = src_bind
        .total_bones
        .min(src_obj_bones.len())
        .min(src_valid.len())
        .min(src_bind.parents.len())
        .min(MAX_SKELETON_BONES);

    let tilt = quat_normalize(root_tilt);
    out.part0_bones = p0;
    out.total_bones = dst_nb;
    out.root_bone_idx = src_bind.root_bone_idx;
    out.pelvis_bone_idx = src_bind.pelvis_bone_idx;
    out.root_pos = [0.0; 3];
    out.has_root_pos = false;
    out.pelvis_pos = [0.0; 3];
    out.pelvis_local_pos = [0.0; 3];
    out.has_pelvis_local_pos = false;
    out.valid_bits = [0u64; MAX_SKELETON_BONES / 64];
    out.pos_valid_bits = [0u64; MAX_SKELETON_BONES / 64];
    out.local_quats.clear();
    out.local_quats.resize(dst_nb, QUAT_IDENTITY);
    out.local_pos.clear();
    out.local_pos.resize(dst_nb, [0.0; 3]);

    let mut valid_count = 0usize;
    for b in 0..p0 {
        if !src_valid[b] {
            continue;
        }
        let qb = quat_normalize(src_obj_bones[b].quat);
        let p = src_bind.parents[b] as i32;
        if p >= 0 && (p as usize) < p0 && p != b as i32 {
            let pu = p as usize;
            if !src_valid[pu] {
                continue;
            }
            let qp = quat_normalize(src_obj_bones[pu].quat);
            let lp = quat_rot_inv(qp, vec3_sub(src_obj_bones[b].pos, src_obj_bones[pu].pos));
            out.local_quats[b] = quat_normalize(quat_mul(quat_conj(qp), qb));
            out.local_pos[b] = lp;
            out.set_pos_valid(b);
            if b as i16 == src_bind.pelvis_bone_idx {
                out.pelvis_pos = quat_rot(tilt, src_obj_bones[b].pos);
                out.pelvis_local_pos = lp;
                out.has_pelvis_local_pos = true;
            }
        } else {
            let rp = quat_rot(tilt, src_obj_bones[b].pos);
            out.local_quats[b] = quat_normalize(quat_mul(tilt, qb));
            out.local_pos[b] = rp;
            out.set_pos_valid(b);
            if b as i16 == src_bind.root_bone_idx {
                out.root_pos = rp;
                out.has_root_pos = true;
            } else if b as i16 == src_bind.pelvis_bone_idx {
                out.pelvis_pos = rp;
                out.has_pelvis_local_pos = true;
            }
        }
        out.set_valid(b);
        valid_count += 1;
    }

    // Capture full local TRS `(local_q, local_p)` for matched MetaPed clothing bones.
    if let Some(cmap) = clothing_map {
        let map_len = cmap.dst_to_src.len().min(dst_nb);
        for d in p0..map_len {
            let s_raw = cmap.dst_to_src[d];
            if s_raw < 0 {
                continue;
            }
            let su = s_raw as usize;
            if su >= src_nb || !src_valid[su] {
                continue;
            }
            let sp = src_bind.parents[su] as i32;
            if sp < 0 || (sp as usize) >= src_nb || sp == su as i32 {
                continue;
            }
            let spu = sp as usize;
            if !src_valid[spu] {
                continue;
            }
            let qs = quat_normalize(src_obj_bones[su].quat);
            let qp = quat_normalize(src_obj_bones[spu].quat);
            out.local_quats[d] = quat_normalize(quat_mul(quat_conj(qp), qs));
            out.local_pos[d] =
                quat_rot_inv(qp, vec3_sub(src_obj_bones[su].pos, src_obj_bones[spu].pos));
            out.set_valid(d);
            out.set_pos_valid(d);
        }
    }

    valid_count >= 12
}

/// Captures a [`LocalPoseFrame`] for an identical skeleton (1:1 `part0` + all `src_bind` clothing
/// bones when `src_obj_bones` covers them) into `out` with zero heap allocations on steady state.
pub fn capture_exact_local_pose_into(
    src_bind: &SkeletonBindModel,
    src_obj_bones: &[BoneTransform],
    src_valid: &[bool],
    root_tilt: Quat,
    out: &mut LocalPoseFrame,
) -> bool {
    let cmap = if src_bind.total_bones > src_bind.part0_bones
        && src_obj_bones.len() > src_bind.part0_bones
    {
        Some(build_clothing_bone_map(src_bind, src_bind, None, None))
    } else {
        None
    };
    capture_exact_local_pose_for_dst_into(
        src_bind,
        src_bind,
        cmap.as_ref(),
        src_obj_bones,
        src_valid,
        root_tilt,
        out,
    )
}

/// Convenience allocating wrapper around [`capture_exact_local_pose_into`].
pub fn capture_exact_local_pose(
    src_bind: &SkeletonBindModel,
    src_obj_bones: &[BoneTransform],
    src_valid: &[bool],
    root_tilt: Quat,
) -> Option<LocalPoseFrame> {
    let mut frame = LocalPoseFrame::default();
    capture_exact_local_pose_into(src_bind, src_obj_bones, src_valid, root_tilt, &mut frame)
        .then_some(frame)
}

/// Maximum sane parent-to-child live offset (m) for a MetaPed clothing sub-skeleton bone during
/// LIVE-relative reattach. Real draped clothing bones sit within ~0.01..0.5 m of their parent;
/// larger offsets indicate un-reset world-space cloth lag (e.g. across a teleport) and fall back
/// cleanly to the bone's bind-local offset instead of stretching across the ground.
pub const MAX_LIVE_CLOTH_BONE_OFFSET_M: f32 = 1.5;

/// Computes the parent-relative `(q_rel, v_rel)` transform for a clothing sub-skeleton bone from
/// its live `orig` pose, falling back to `(entry.q_bind_local, entry.v_bind_local)` (or zero
/// offset if bind data is unavailable) whenever the live offset is non-finite or exceeds
/// [`MAX_LIVE_CLOTH_BONE_OFFSET_M`].
#[inline]
pub fn live_clothing_rel_or_bind(
    entry: &TopoBoneEntry,
    parent_orig_q: Quat,
    parent_orig_pos: Vec3,
    bone_orig_q: Quat,
    bone_orig_pos: Vec3,
) -> (Quat, Vec3) {
    let live_v = quat_rot_inv(parent_orig_q, vec3_sub(bone_orig_pos, parent_orig_pos));
    let v_len = vec3_len(live_v);
    if !v_len.is_finite() || v_len > MAX_LIVE_CLOTH_BONE_OFFSET_M {
        if entry.has_valid_bind {
            return (entry.q_bind_local, entry.v_bind_local);
        }
        return (QUAT_IDENTITY, [0.0; 3]);
    }
    let live_q = quat_mul(quat_conj(parent_orig_q), bone_orig_q);
    (live_q, live_v)
}

/// Applies a [`LocalPoseFrame`] onto a same-model receiver's live object-space bone buffer
/// (`orig_bones`) using the verified RAGE FK convention:
/// - Writes source local rotations for every matched `part0` bone.
/// - Copies full local TRS `(local_q, local_p)` for every matched MetaPed clothing bone.
/// - Applies the source's root/pelvis position delta so jumps, crouches, climbs, and ragdolls
///   match 1:1.
/// - Drives every unmatched MetaPed clothing bone rigidly from its parent/attach bone's **live**
///   pose (`obj_new = obj_parent_new * inv(obj_parent_live) * obj_clothing_live`), preserving live
///   drape and animation offsets rather than freezing cloth at bind pose.
///
/// Pure reference matching the in-game `skin_mtx_*` 2-pass `ExactLocal` overwrite loop.
pub fn apply_exact_local_pose_pure(
    dst_bind: &SkeletonBindModel,
    frame: &LocalPoseFrame,
    orig_bones: &[BoneTransform],
    blend_weight: f32,
) -> Vec<BoneTransform> {
    let mut out = orig_bones.to_vec();
    let w = blend_weight.clamp(0.0, 1.0);
    if w <= 0.0 || dst_bind.full_topo_entries.is_empty() {
        return out;
    }

    let n = dst_bind.full_topo_entries.len();
    let mut orig_q = vec![QUAT_IDENTITY; n];
    let mut orig_pos = vec![[0.0f32; 3]; n];
    let mut new_q = vec![QUAT_IDENTITY; n];
    let mut new_pos = vec![[0.0f32; 3]; n];
    let mut valid = vec![false; n];

    // Pass 1 (read-only on `orig_bones`): compute FK in topological order.
    for (i, entry) in dst_bind.full_topo_entries.iter().enumerate() {
        let bu = entry.bone_idx as usize;
        if bu >= orig_bones.len() {
            continue;
        }
        let oq = quat_normalize(orig_bones[bu].quat);
        let op = orig_bones[bu].pos;
        orig_q[i] = oq;
        orig_pos[i] = op;

        let pe = entry.parent_entry;
        let has_parent = pe >= 0 && (pe as usize) < i && valid[pe as usize];

        let (nq, np) = if frame.is_valid(bu) {
            let src_lq = frame.local_quats[bu];
            if has_parent {
                let pi = pe as usize;
                let copy_lq = quat_normalize(quat_mul(quat_conj(orig_q[pi]), oq));
                let copy_lp = quat_rot_inv(orig_q[pi], vec3_sub(op, orig_pos[pi]));
                let eff_lq = if w >= 0.999 {
                    src_lq
                } else {
                    quat_nlerp(copy_lq, src_lq, w)
                };
                let eff_lp = if entry.is_pelvis && frame.has_pelvis_local_pos {
                    if w >= 0.999 {
                        frame.pelvis_local_pos
                    } else {
                        vec3_lerp(copy_lp, frame.pelvis_local_pos, w)
                    }
                } else if frame.is_pos_valid(bu) {
                    let src_lp = frame.local_pos[bu];
                    if w >= 0.999 {
                        src_lp
                    } else {
                        vec3_lerp(copy_lp, src_lp, w)
                    }
                } else {
                    copy_lp
                };
                (
                    quat_normalize(quat_mul(new_q[pi], eff_lq)),
                    vec3_add(new_pos[pi], quat_rot(new_q[pi], eff_lp)),
                )
            } else {
                let q = if w >= 0.999 {
                    src_lq
                } else {
                    quat_nlerp(oq, src_lq, w)
                };
                let p = if entry.is_root && frame.has_root_pos {
                    if w >= 0.999 {
                        frame.root_pos
                    } else {
                        vec3_lerp(op, frame.root_pos, w)
                    }
                } else if entry.is_pelvis && frame.has_pelvis_local_pos {
                    if w >= 0.999 {
                        frame.pelvis_pos
                    } else {
                        vec3_lerp(op, frame.pelvis_pos, w)
                    }
                } else if frame.is_pos_valid(bu) {
                    let src_rp = frame.local_pos[bu];
                    if w >= 0.999 {
                        src_rp
                    } else {
                        vec3_lerp(op, src_rp, w)
                    }
                } else {
                    op
                };
                (q, p)
            }
        } else if has_parent {
            let pi = pe as usize;
            // Unmatched bone (including unmatched MetaPed clothing parts): rigid-follow of the
            // parent/attach bone's LIVE pose (`obj_parent_new * inv(obj_parent_live) * obj_live`),
            // preserving live cloth drape/offsets instead of freezing at bind pose, while
            // guarding against exploded cloth offsets (> MAX_LIVE_CLOTH_BONE_OFFSET_M).
            let (copy_lq, copy_lp) = if entry.is_clothing {
                live_clothing_rel_or_bind(entry, orig_q[pi], orig_pos[pi], oq, op)
            } else {
                (
                    quat_mul(quat_conj(orig_q[pi]), oq),
                    quat_rot_inv(orig_q[pi], vec3_sub(op, orig_pos[pi])),
                )
            };
            (
                quat_normalize(quat_mul(new_q[pi], copy_lq)),
                vec3_add(new_pos[pi], quat_rot(new_q[pi], copy_lp)),
            )
        } else {
            (oq, op)
        };

        new_q[i] = nq;
        new_pos[i] = np;
        valid[i] = true;
    }

    // Pass 2: write back to `out`.
    for (i, entry) in dst_bind.full_topo_entries.iter().enumerate() {
        if valid[i] {
            let bu = entry.bone_idx as usize;
            out[bu] = BoneTransform {
                quat: new_q[i],
                pos: new_pos[i],
            };
        }
    }
    out
}

/// Captured canonical humanoid pose (model-independent, ready for local mirror OR Phase 2 wire).
#[derive(Clone, Debug, PartialEq)]
pub struct CanonicalPose {
    pub mode: RetargetMode,
    /// Bit `k` is set if canonical bone `k` was present on the sender and populated in `q_local[k]`.
    pub bone_mask: u64,
    /// Sender's neutral pelvis bind height in metres (used to scale `root_delta`/`pelvis_delta` proportionally).
    pub pelvis_bind_z: f32,
    /// `SKEL_ROOT` object-space displacement from sender's bind root position (with root tilt applied).
    /// Critical in GTA VI where `SKEL_Pelvis` and `SKEL_Spine_Root` are siblings both parented to `SKEL_ROOT`.
    pub root_delta: Vec3,
    pub has_root_delta: bool,
    /// Pelvis object-space displacement from sender's bind pelvis position (with root tilt applied).
    pub pelvis_delta: Vec3,
    /// Root/pelvis world-tilt-folded orientation (in [`RetargetMode::RestNormalized`], this is
    /// `D_obj[pelvis] = q_tilt * q_obj[pelvis] * conj(q_bind_obj[pelvis])`; in
    /// [`RetargetMode::DirectLocal`], this is `q_tilt * q_obj[pelvis]`).
    pub pelvis_root_quat: Quat,
    /// Parent-relative local rotations (or rest-normalized deformations) per canonical bone `0..PALETTE_LEN`.
    pub q_local: [Quat; PALETTE_LEN],
}

impl Default for CanonicalPose {
    fn default() -> Self {
        Self {
            mode: RetargetMode::default(),
            bone_mask: 0,
            pelvis_bind_z: 0.96,
            root_delta: [0.0; 3],
            has_root_delta: false,
            pelvis_delta: [0.0; 3],
            pelvis_root_quat: QUAT_IDENTITY,
            q_local: [QUAT_IDENTITY; PALETTE_LEN],
        }
    }
}

/// Captures a [`CanonicalPose`] from a sender's live object-space bone transforms (`obj_bones`)
/// and cached [`SkeletonBindModel`], folding any non-upright `CEntity` pitch/roll (`root_tilt`)
/// into the root orientation and root/pelvis offset.
pub fn capture_canonical_pose(
    bind: &SkeletonBindModel,
    obj_bones: &[BoneTransform],
    root_tilt: Quat,
    mode: RetargetMode,
) -> Option<CanonicalPose> {
    if !bind.is_humanoid() {
        return None;
    }
    let pelvis_b = bind.palette_bone_idx[PALETTE_IDX_PELVIS];
    if pelvis_b < 0 || (pelvis_b as usize) >= obj_bones.len() {
        return None;
    }

    let tilt = quat_normalize(root_tilt);
    let mut pose = CanonicalPose {
        mode,
        bone_mask: 0,
        pelvis_bind_z: bind.pelvis_bind_z,
        root_delta: [0.0; 3],
        has_root_delta: false,
        pelvis_delta: [0.0; 3],
        pelvis_root_quat: QUAT_IDENTITY,
        q_local: [QUAT_IDENTITY; PALETTE_LEN],
    };

    // Per-palette object-space rotation (or rest-normalized deformation D_obj) for parent lookup.
    let mut frame_obj = [QUAT_IDENTITY; PALETTE_LEN];
    let mut present = [false; PALETTE_LEN];

    let root_b = bind.palette_bone_idx[PALETTE_IDX_ROOT];
    if root_b >= 0 && (root_b as usize) < obj_bones.len() {
        let root_pos_tilted = quat_rot(tilt, obj_bones[root_b as usize].pos);
        pose.root_delta = vec3_sub(root_pos_tilted, bind.root_bind_pos);
        pose.has_root_delta = true;
    }

    let pelvis_t = obj_bones[pelvis_b as usize];
    let pelvis_q_tilted = quat_normalize(quat_mul(tilt, quat_normalize(pelvis_t.quat)));
    let pelvis_pos_tilted = quat_rot(tilt, pelvis_t.pos);
    pose.pelvis_delta = vec3_sub(pelvis_pos_tilted, bind.pelvis_bind_pos);

    for k in 0..PALETTE_LEN {
        let b_raw = bind.palette_bone_idx[k];
        if b_raw < 0 || (b_raw as usize) >= obj_bones.len() {
            continue;
        }
        let bu = b_raw as usize;
        let q_raw = quat_normalize(obj_bones[bu].quat);
        let q_tilted = quat_normalize(quat_mul(tilt, q_raw));

        let q_cur = match mode {
            RetargetMode::RestNormalized => {
                // D_obj[k] = q_tilted[k] * conj(q_bind_obj[k])
                quat_normalize(quat_mul(q_tilted, quat_conj(bind.q_bind_obj[bu])))
            }
            RetargetMode::DirectLocal => q_tilted,
        };

        frame_obj[k] = q_cur;
        present[k] = true;
        pose.bone_mask |= 1u64 << k;

        if k == PALETTE_IDX_PELVIS {
            pose.pelvis_root_quat = q_cur;
            pose.q_local[k] = q_cur;
            continue;
        }
        if k == PALETTE_IDX_ROOT {
            pose.q_local[k] = q_cur;
            continue;
        }

        // Find nearest present canonical ancestor (`parent` strictly < k).
        let mut anc_q = pelvis_q_tilted;
        if mode == RetargetMode::RestNormalized {
            anc_q = pose.pelvis_root_quat;
        }
        let mut p_opt = POSE_PALETTE_V1[k].parent;
        while let Some(p_idx) = p_opt {
            let pu = p_idx as usize;
            if present[pu] {
                anc_q = frame_obj[pu];
                break;
            }
            p_opt = POSE_PALETTE_V1[pu].parent;
        }

        pose.q_local[k] = quat_normalize(quat_mul(quat_conj(anc_q), q_cur));
    }

    Some(pose)
}

/// Interpolates between two [`CanonicalPose`] keyframes using hemisphere-aligned NLERP and
/// linear root/pelvis delta interpolation.
pub fn interpolate_canonical_pose(a: &CanonicalPose, b: &CanonicalPose, alpha: f32) -> CanonicalPose {
    let t = alpha.clamp(0.0, 1.0);
    let mut out = CanonicalPose {
        mode: b.mode,
        bone_mask: a.bone_mask & b.bone_mask,
        pelvis_bind_z: a.pelvis_bind_z + (b.pelvis_bind_z - a.pelvis_bind_z) * t,
        root_delta: vec3_lerp(a.root_delta, b.root_delta, t),
        has_root_delta: a.has_root_delta && b.has_root_delta,
        pelvis_delta: vec3_lerp(a.pelvis_delta, b.pelvis_delta, t),
        pelvis_root_quat: quat_nlerp(a.pelvis_root_quat, b.pelvis_root_quat, t),
        q_local: [QUAT_IDENTITY; PALETTE_LEN],
    };
    for k in 0..PALETTE_LEN {
        let bit = 1u64 << k;
        if (out.bone_mask & bit) != 0 {
            out.q_local[k] = quat_nlerp(a.q_local[k], b.q_local[k], t);
        } else if (b.bone_mask & bit) != 0 {
            out.bone_mask |= bit;
            out.q_local[k] = b.q_local[k];
        } else if (a.bone_mask & bit) != 0 {
            out.bone_mask |= bit;
            out.q_local[k] = a.q_local[k];
        }
    }
    out
}

/// Pre-computed canonical bone orientations & scaled root/pelvis positions ready to publish into a
/// copy ped's lock-free triple buffer on `MainTick`.
#[derive(Clone, Debug)]
pub struct ReconstructedCanonical {
    /// Retarget mode that produced this frame (controls unmapped bone delta handling in appliers).
    pub mode: RetargetMode,
    /// Target object-space unit quaternion for each canonical bone `0..PALETTE_LEN`.
    pub q_obj: [Quat; PALETTE_LEN],
    /// Bit `k` is set when `q_obj[k]` is valid and should be applied to the receiver.
    pub valid_mask: u64,
    /// Height-scaled target object-space position for `SKEL_ROOT`.
    pub root_pos: Vec3,
    pub has_root_pos: bool,
    /// Height-scaled target object-space position for `SKEL_Pelvis`.
    pub pelvis_pos: Vec3,
}

impl Default for ReconstructedCanonical {
    fn default() -> Self {
        Self {
            mode: RetargetMode::default(),
            q_obj: [QUAT_IDENTITY; PALETTE_LEN],
            valid_mask: 0,
            root_pos: [0.0; 3],
            has_root_pos: false,
            pelvis_pos: [0.0; 3],
        }
    }
}

/// Reconstructs target object-space rotations for all canonical bones on receiver `dst_bind`,
/// composing any intermediate missing canonical bones automatically and scaling `root_delta` and
/// `pelvis_delta` by `dst_pelvis_bind_z / src_pelvis_bind_z`.
pub fn reconstruct_canonical_rotations(
    pose: &CanonicalPose,
    dst_bind: &SkeletonBindModel,
) -> ReconstructedCanonical {
    let mut out = ReconstructedCanonical {
        mode: pose.mode,
        ..ReconstructedCanonical::default()
    };
    let height_ratio = (dst_bind.pelvis_bind_z / pose.pelvis_bind_z.max(0.4)).clamp(0.75, 1.35);
    out.pelvis_pos = vec3_add(
        dst_bind.pelvis_bind_pos,
        vec3_scale(pose.pelvis_delta, height_ratio),
    );
    if pose.has_root_delta {
        out.root_pos = vec3_add(
            dst_bind.root_bind_pos,
            vec3_scale(pose.root_delta, height_ratio),
        );
        out.has_root_pos = true;
    }

    // Virtual chain: holds `D_obj_virtual[k]` (RestNormalized) or `q_obj_virtual[k]` (DirectLocal)
    // for EVERY canonical bone k (even if k is missing on `dst_bind`), so missing intermediate
    // bones (e.g. `SKEL_Spine5`, `SKEL_Spine6` on a lighter NPC) compose cleanly into descendants!
    let mut virtual_chain = [QUAT_IDENTITY; PALETTE_LEN];
    let mut virtual_valid = [false; PALETTE_LEN];

    // Anchor root & pelvis.
    if (pose.bone_mask & (1u64 << PALETTE_IDX_ROOT)) != 0 {
        virtual_chain[PALETTE_IDX_ROOT] = pose.q_local[PALETTE_IDX_ROOT];
        virtual_valid[PALETTE_IDX_ROOT] = true;
    } else {
        virtual_chain[PALETTE_IDX_ROOT] = pose.pelvis_root_quat;
        virtual_valid[PALETTE_IDX_ROOT] = true;
    }
    virtual_chain[PALETTE_IDX_PELVIS] = pose.pelvis_root_quat;
    virtual_valid[PALETTE_IDX_PELVIS] = true;

    for k in 0..PALETTE_LEN {
        if k != PALETTE_IDX_ROOT && k != PALETTE_IDX_PELVIS {
            let parent_q = match POSE_PALETTE_V1[k].parent {
                Some(p) if virtual_valid[p as usize] => virtual_chain[p as usize],
                _ => pose.pelvis_root_quat,
            };
            if (pose.bone_mask & (1u64 << k)) != 0 {
                virtual_chain[k] = quat_normalize(quat_mul(parent_q, pose.q_local[k]));
                virtual_valid[k] = true;
            } else {
                // Sender didn't have bone k (or sparse omitted): carry parent's frame forward.
                virtual_chain[k] = parent_q;
                virtual_valid[k] = true;
            }
        }

        let b_raw = dst_bind.palette_bone_idx[k];
        if b_raw < 0 || !virtual_valid[k] {
            continue;
        }
        // Only apply SKEL_ROOT when sender supplied it.
        if k == PALETTE_IDX_ROOT && (pose.bone_mask & (1u64 << PALETTE_IDX_ROOT)) == 0 {
            continue;
        }
        let bu = b_raw as usize;
        let q_dst = match pose.mode {
            RetargetMode::RestNormalized => {
                // q_obj_dst[k] = D_obj_virtual[k] * q_bind_obj_dst[k]
                quat_normalize(quat_mul(virtual_chain[k], dst_bind.q_bind_obj[bu]))
            }
            RetargetMode::DirectLocal => virtual_chain[k],
        };
        out.q_obj[k] = q_dst;
        out.valid_mask |= 1u64 << k;
    }

    out
}

/// Applies a [`ReconstructedCanonical`] pose onto a receiver's live object-space bone buffer
/// (`orig_bones`) using topological FK over the receiver's real parent chain:
/// - Mapped canonical bones take `recon.q_obj[k]`, with `SKEL_ROOT` at `recon.root_pos` and
///   `SKEL_Pelvis` at `recon.pelvis_pos`.
/// - In [`RetargetMode::RestNormalized`], extra/unmapped intermediate bones receive identity
///   deltas relative to their bind pose (`new_q[p] * q_bind_local`), so extra bones in the
///   destination's chain (e.g. `SKEL_Neck2`) never carry stale idle rotations.
/// - MetaPed clothing sub-skeleton bones (`is_clothing`) rigidly follow their parent/attach bone's
///   **live** pose (`obj_new = obj_parent_new * inv(obj_parent_live) * obj_clothing_live`),
///   preserving live cloth drape/offsets instead of freezing cloth at bind pose.
///
/// Pure reference implementation matching the in-game `skin_mtx_*` 2-pass overwrite loop.
/// Returns a `Vec<BoneTransform>` of the same length as `orig_bones`.
pub fn apply_reconstructed_pose_pure(
    dst_bind: &SkeletonBindModel,
    recon: &ReconstructedCanonical,
    orig_bones: &[BoneTransform],
    blend_weight: f32,
) -> Vec<BoneTransform> {
    let mut out = orig_bones.to_vec();
    let w = blend_weight.clamp(0.0, 1.0);
    if w <= 0.0 || dst_bind.topo_entries.is_empty() {
        return out;
    }

    let n = dst_bind.topo_entries.len();
    let mut orig_q = vec![QUAT_IDENTITY; n];
    let mut orig_pos = vec![[0.0f32; 3]; n];
    let mut new_q = vec![QUAT_IDENTITY; n];
    let mut new_pos = vec![[0.0f32; 3]; n];
    let mut valid = vec![false; n];

    // Pass 1 (read-only on `orig_bones`): compute all new transforms without aliasing hazards.
    for (i, entry) in dst_bind.topo_entries.iter().enumerate() {
        let bu = entry.bone_idx as usize;
        if bu >= orig_bones.len() {
            continue;
        }
        let oq = quat_normalize(orig_bones[bu].quat);
        let op = orig_bones[bu].pos;
        orig_q[i] = oq;
        orig_pos[i] = op;

        let pe = entry.parent_entry;
        let has_parent = pe >= 0 && (pe as usize) < i && valid[pe as usize];

        let (nq, np) = if entry.palette_idx >= 0
            && (recon.valid_mask & (1u64 << (entry.palette_idx as usize))) != 0
        {
            let target_q = recon.q_obj[entry.palette_idx as usize];
            let q = if w >= 0.999 {
                target_q
            } else {
                quat_nlerp(oq, target_q, w)
            };
            let p = if entry.is_root && recon.has_root_pos {
                if w >= 0.999 {
                    recon.root_pos
                } else {
                    vec3_lerp(op, recon.root_pos, w)
                }
            } else if entry.is_pelvis {
                if w >= 0.999 {
                    recon.pelvis_pos
                } else {
                    vec3_lerp(op, recon.pelvis_pos, w)
                }
            } else if has_parent {
                let pi = pe as usize;
                let v_rel = quat_rot_inv(orig_q[pi], vec3_sub(op, orig_pos[pi]));
                vec3_add(new_pos[pi], quat_rot(new_q[pi], v_rel))
            } else {
                op
            };
            (q, p)
        } else if has_parent {
            let pi = pe as usize;
            let (q_rel, v_rel) = if entry.is_clothing {
                // Unmatched clothing sub-skeleton bone: rigid-follow of the parent/attach bone's
                // LIVE pose (`obj_parent_new * inv(obj_parent_live) * obj_clothing_live`), with
                // bind fallback if live cloth offset is exploded across a teleport.
                live_clothing_rel_or_bind(entry, orig_q[pi], orig_pos[pi], oq, op)
            } else if recon.mode == RetargetMode::RestNormalized && entry.has_valid_bind {
                // Extra/unmapped intermediate part0 bone: identity delta from bind pose
                // (`new_q = new_q[p] * q_bind_local`), preserving live scaled bone offset `v_rel`.
                let live_v = quat_rot_inv(orig_q[pi], vec3_sub(op, orig_pos[pi]));
                (entry.q_bind_local, live_v)
            } else {
                let live_q = quat_mul(quat_conj(orig_q[pi]), oq);
                let live_v = quat_rot_inv(orig_q[pi], vec3_sub(op, orig_pos[pi]));
                (live_q, live_v)
            };
            (
                quat_normalize(quat_mul(new_q[pi], q_rel)),
                vec3_add(new_pos[pi], quat_rot(new_q[pi], v_rel)),
            )
        } else {
            (oq, op)
        };

        new_q[i] = nq;
        new_pos[i] = np;
        valid[i] = true;
    }

    // Pass 2: write back to `out`.
    for (i, entry) in dst_bind.topo_entries.iter().enumerate() {
        if valid[i] {
            let bu = entry.bone_idx as usize;
            out[bu] = BoneTransform {
                quat: new_q[i],
                pos: new_pos[i],
            };
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Unit Tests (Headless)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::FRAC_PI_2;

    /// Builds a realistic synthetic humanoid skeleton with configurable scale, optional missing
    /// spine vertebrae, optional rotated local bone rest axes, and unmapped clothing/twist children.
    fn make_synthetic_humanoid(
        height_scale: f32,
        include_spine56: bool,
        rotate_arm_rest_axes: bool,
    ) -> (SkeletonBindModel, Vec<BoneTransform>) {
        // Bone layout:
        // 0: SKEL_ROOT
        // 1: SKEL_Pelvis
        // 2: SKEL_Spine_Root
        // 3..=7: SKEL_Spine0..4
        // 8, 9: SKEL_Spine5, SKEL_Spine6 (optional)
        // 10: SKEL_Neck0
        // 11: SKEL_Head
        // 12..15: L Arm (Clavicle, UpperArm, Forearm, Hand)
        // 16..19: R Arm
        // 20..23: L Leg (Thigh, Calf, Foot, Toe0)
        // 24..27: R Leg
        // 28: PH_L_Hand, 29: PH_R_Hand
        // 30: unmapped forearm twist bone (child of L_Forearm)
        // 31: unmapped shirt sub-skeleton bone (child of Spine4)
        let mut parents = vec![-1i16; 32];
        let mut q_bind = vec![QUAT_IDENTITY; 32];
        let mut p_bind = vec![[0.0f32; 3]; 32];
        let mut pal = [-1i16; PALETTE_LEN];

        let s = height_scale;
        let set = |parents: &mut [i16],
                   p_bind: &mut [Vec3],
                   pal: &mut [i16; PALETTE_LEN],
                   b: usize,
                   parent: i16,
                   pos: Vec3,
                   pal_idx: Option<usize>| {
            parents[b] = parent;
            p_bind[b] = [pos[0] * s, pos[1] * s, pos[2] * s];
            if let Some(k) = pal_idx {
                pal[k] = b as i16;
            }
        };

        set(&mut parents, &mut p_bind, &mut pal, 0, -1, [0.0, 0.0, 0.0], Some(0));
        set(&mut parents, &mut p_bind, &mut pal, 1, 0, [0.0, 0.0, 0.96], Some(1));
        set(&mut parents, &mut p_bind, &mut pal, 2, 1, [0.0, 0.0, 1.02], Some(2));
        set(&mut parents, &mut p_bind, &mut pal, 3, 2, [0.0, 0.0, 1.08], Some(3));
        set(&mut parents, &mut p_bind, &mut pal, 4, 3, [0.0, 0.0, 1.15], Some(4));
        set(&mut parents, &mut p_bind, &mut pal, 5, 4, [0.0, 0.0, 1.22], Some(5));
        set(&mut parents, &mut p_bind, &mut pal, 6, 5, [0.0, 0.0, 1.30], Some(6));
        set(&mut parents, &mut p_bind, &mut pal, 7, 6, [0.0, 0.0, 1.38], Some(7));
        if include_spine56 {
            set(&mut parents, &mut p_bind, &mut pal, 8, 7, [0.0, 0.0, 1.44], Some(8));
            set(&mut parents, &mut p_bind, &mut pal, 9, 8, [0.0, 0.0, 1.50], Some(9));
            set(&mut parents, &mut p_bind, &mut pal, 10, 9, [0.0, 0.0, 1.56], Some(10));
        } else {
            // Keep bone slots 8, 9 unmapped and wire Neck0 directly to Spine4.
            parents[8] = 7;
            p_bind[8] = [0.0, 0.0, 1.44 * s];
            parents[9] = 8;
            p_bind[9] = [0.0, 0.0, 1.50 * s];
            set(&mut parents, &mut p_bind, &mut pal, 10, 7, [0.0, 0.0, 1.56], Some(10));
        }
        set(&mut parents, &mut p_bind, &mut pal, 11, 10, [0.0, 0.0, 1.66], Some(11));

        let arm_parent = if include_spine56 { 8 } else { 7 };
        set(&mut parents, &mut p_bind, &mut pal, 12, arm_parent, [0.10, 0.0, 1.46], Some(12));
        set(&mut parents, &mut p_bind, &mut pal, 13, 12, [0.22, 0.0, 1.44], Some(13));
        set(&mut parents, &mut p_bind, &mut pal, 14, 13, [0.50, 0.0, 1.44], Some(14));
        set(&mut parents, &mut p_bind, &mut pal, 15, 14, [0.76, 0.0, 1.44], Some(15));
        set(&mut parents, &mut p_bind, &mut pal, 16, arm_parent, [-0.10, 0.0, 1.46], Some(16));
        set(&mut parents, &mut p_bind, &mut pal, 17, 16, [-0.22, 0.0, 1.44], Some(17));
        set(&mut parents, &mut p_bind, &mut pal, 18, 17, [-0.50, 0.0, 1.44], Some(18));
        set(&mut parents, &mut p_bind, &mut pal, 19, 18, [-0.76, 0.0, 1.44], Some(19));

        set(&mut parents, &mut p_bind, &mut pal, 20, 1, [0.10, 0.0, 0.90], Some(20));
        set(&mut parents, &mut p_bind, &mut pal, 21, 20, [0.10, 0.0, 0.48], Some(21));
        set(&mut parents, &mut p_bind, &mut pal, 22, 21, [0.10, 0.0, 0.08], Some(22));
        set(&mut parents, &mut p_bind, &mut pal, 23, 22, [0.10, 0.14, 0.02], Some(23));
        set(&mut parents, &mut p_bind, &mut pal, 24, 1, [-0.10, 0.0, 0.90], Some(24));
        set(&mut parents, &mut p_bind, &mut pal, 25, 24, [-0.10, 0.0, 0.48], Some(25));
        set(&mut parents, &mut p_bind, &mut pal, 26, 25, [-0.10, 0.0, 0.08], Some(26));
        set(&mut parents, &mut p_bind, &mut pal, 27, 26, [-0.10, 0.14, 0.02], Some(27));

        set(&mut parents, &mut p_bind, &mut pal, 28, 15, [0.80, 0.02, 1.44], Some(28));
        set(&mut parents, &mut p_bind, &mut pal, 29, 19, [-0.80, 0.02, 1.44], Some(29));

        // Unmapped twist & MetaPed clothing sub-bones.
        set(&mut parents, &mut p_bind, &mut pal, 30, 14, [0.63, 0.0, 1.44], None);
        set(&mut parents, &mut p_bind, &mut pal, 31, 7, [0.0, 0.12, 1.36], None);

        if rotate_arm_rest_axes {
            let axis_rot = quat_from_axis_angle([0.0, 0.0, 1.0], FRAC_PI_2);
            for b in 12..=19 {
                q_bind[b] = axis_rot;
            }
            q_bind[30] = axis_rot;
        }

        let bind = SkeletonBindModel::build(parents, q_bind.clone(), p_bind.clone(), pal);
        let neutral: Vec<BoneTransform> = (0..32)
            .map(|b| BoneTransform {
                quat: q_bind[b],
                pos: p_bind[b],
            })
            .collect();
        (bind, neutral)
    }

    /// Applies local deformations onto a synthetic skeleton to generate a valid posed `obj_bones`.
    fn pose_skeleton_by_deformations(
        bind: &SkeletonBindModel,
        pelvis_offset: Vec3,
        deforms: &[(usize, Quat)],
    ) -> Vec<BoneTransform> {
        let mut d_local = vec![QUAT_IDENTITY; bind.total_bones];
        for &(b, q) in deforms {
            d_local[b] = quat_normalize(q);
        }
        let mut d_obj = vec![QUAT_IDENTITY; bind.total_bones];
        let mut out = vec![BoneTransform::default(); bind.total_bones];
        for entry in &bind.topo_entries {
            let b = entry.bone_idx as usize;
            let p = bind.parents[b];
            if p < 0 {
                d_obj[b] = d_local[b];
                out[b] = BoneTransform {
                    quat: quat_normalize(quat_mul(d_obj[b], bind.q_bind_obj[b])),
                    pos: bind.p_bind_obj[b],
                };
            } else {
                let pu = p as usize;
                d_obj[b] = quat_normalize(quat_mul(d_obj[pu], d_local[b]));
                let q = quat_normalize(quat_mul(d_obj[b], bind.q_bind_obj[b]));
                let pos = if entry.is_pelvis {
                    vec3_add(bind.p_bind_obj[b], pelvis_offset)
                } else {
                    vec3_add(out[pu].pos, quat_rot(out[pu].quat, entry.v_bind_local))
                };
                out[b] = BoneTransform { quat: q, pos };
            }
        }
        out
    }

    #[test]
    fn quaternion_math_identities_rotation_and_nlerp() {
        let qx = quat_from_axis_angle([1.0, 0.0, 0.0], FRAC_PI_2);
        let qz = quat_from_axis_angle([0.0, 0.0, 1.0], FRAC_PI_2);

        // Rotate +Y by +90 deg around X -> +Z.
        let ry = quat_rot(qx, [0.0, 1.0, 0.0]);
        assert!(vec3_dist(ry, [0.0, 0.0, 1.0]) < 1e-5, "{ry:?}");

        // Inverse rotation recovers original vector.
        let back = quat_rot_inv(qx, ry);
        assert!(vec3_dist(back, [0.0, 1.0, 0.0]) < 1e-5, "{back:?}");

        // Composition qz * qx matches sequential rotation.
        let v = [0.3, -0.7, 0.5];
        let seq = quat_rot(qz, quat_rot(qx, v));
        let comp = quat_rot(quat_mul(qz, qx), v);
        assert!(vec3_dist(seq, comp) < 1e-5);

        // q * conj(q) == identity.
        let id = quat_mul(qx, quat_conj(qx));
        assert!(quat_angle_deg(id, QUAT_IDENTITY) < 1e-4);

        // Hemisphere-aligned NLERP handles antipodal sign `-b` smoothly (takes short arc).
        let neg_qx = [-qx[0], -qx[1], -qx[2], -qx[3]];
        let mid = quat_nlerp(QUAT_IDENTITY, neg_qx, 0.5);
        assert!((quat_angle_deg(mid, QUAT_IDENTITY) - 45.0).abs() < 0.05);
        assert!((quat_angle_deg(mid, qx) - 45.0).abs() < 0.05);
    }

    #[test]
    fn inv_bind_pose_matrix_round_trips_exact_quat_and_position() {
        let q_bind = quat_normalize(quat_mul(
            quat_from_axis_angle([0.0, 0.0, 1.0], 0.7),
            quat_from_axis_angle([1.0, 0.3, -0.2], 1.1),
        ));
        let p_bind = [0.35, -0.18, 1.42];

        // Columns of R_bind = quat_rot(q_bind, basis).
        let bx = quat_rot(q_bind, [1.0, 0.0, 0.0]);
        let by = quat_rot(q_bind, [0.0, 1.0, 0.0]);
        let bz = quat_rot(q_bind, [0.0, 0.0, 1.0]);

        // R_inv = R_bind^T -> columns of R_inv are rows of R_bind.
        let c0 = [bx[0], by[0], bz[0]];
        let c1 = [bx[1], by[1], bz[1]];
        let c2 = [bx[2], by[2], bz[2]];
        // c3 = -R_inv * p_bind.
        let c3 = [
            -(c0[0] * p_bind[0] + c1[0] * p_bind[1] + c2[0] * p_bind[2]),
            -(c0[1] * p_bind[0] + c1[1] * p_bind[1] + c2[1] * p_bind[2]),
            -(c0[2] * p_bind[0] + c1[2] * p_bind[1] + c2[2] * p_bind[2]),
        ];

        let rec_pos = bind_pos_from_inv(c0, c1, c2, c3);
        let rec_quat = bind_quat_from_inv(c0, c1, c2);
        assert!(vec3_dist(rec_pos, p_bind) < 1e-5, "pos {rec_pos:?} vs {p_bind:?}");
        assert!(
            quat_angle_deg(rec_quat, q_bind) < 1e-3,
            "quat err {}",
            quat_angle_deg(rec_quat, q_bind)
        );
    }

    #[test]
    fn entity_tilt_folds_pitch_and_roll_into_root_frame() {
        // Upright ped at heading 42 deg -> identity tilt.
        let h = 42.0f32.to_radians();
        let (s, c) = h.sin_cos();
        let tilt_up = entity_tilt_quat([c, s, 0.0], [-s, c, 0.0], [0.0, 0.0, 1.0]);
        assert!(quat_angle_deg(tilt_up, QUAT_IDENTITY) < 1e-4);

        // Tilted ped (ragdoll / dive: yaw 60 deg, pitch 35 deg, roll -25 deg).
        let q_yaw = quat_from_heading_rad(60.0f32.to_radians());
        let q_pitch_roll = quat_mul(
            quat_from_axis_angle([1.0, 0.0, 0.0], 35.0f32.to_radians()),
            quat_from_axis_angle([0.0, 1.0, 0.0], -25.0f32.to_radians()),
        );
        let q_ent = quat_normalize(quat_mul(q_yaw, q_pitch_roll));
        let right = quat_rot(q_ent, [1.0, 0.0, 0.0]);
        let fwd = quat_rot(q_ent, [0.0, 1.0, 0.0]);
        let up = quat_rot(q_ent, [0.0, 0.0, 1.0]);

        let tilt = entity_tilt_quat(right, fwd, up);
        let eff_yaw = quat_from_heading_rad((-fwd[0]).atan2(fwd[1]));
        let reconstructed = quat_mul(eff_yaw, tilt);
        assert!(
            quat_angle_deg(reconstructed, q_ent) < 0.01,
            "reconstructed world orientation mismatch: {} deg",
            quat_angle_deg(reconstructed, q_ent)
        );
    }

    #[test]
    fn smallest_three_quantisation_48bit_and_32bit_round_trip() {
        let mut max_err_48 = 0.0f32;
        let mut max_err_32 = 0.0f32;

        // Deterministic sweep covering all 4 max-component quadrants, edge axes, and signs.
        let axes = [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 1.0, 0.0],
            [1.0, -2.0, 3.0],
            [-0.5, 0.8, -0.3],
        ];
        for &axis in &axes {
            for deg in (0..=360).step_by(7) {
                let q = quat_from_axis_angle(axis, (deg as f32).to_radians());
                for sign in [1.0f32, -1.0f32] {
                    let qs = [q[0] * sign, q[1] * sign, q[2] * sign, q[3] * sign];

                    let b48 = pack_quat_48(qs);
                    let u48 = unpack_quat_48(b48);
                    let e48 = quat_angle_deg(qs, u48);
                    max_err_48 = max_err_48.max(e48);
                    assert!(e48 < 0.01, "48-bit error {e48}° exceeded 0.01° for {qs:?}");

                    let b32 = pack_quat_32(qs);
                    let u32_q = unpack_quat_32(b32);
                    let e32 = quat_angle_deg(qs, u32_q);
                    max_err_32 = max_err_32.max(e32);
                    assert!(e32 < 0.25, "32-bit error {e32}° exceeded 0.25° for {qs:?}");
                }
            }
        }
        assert!(max_err_48 < 0.008, "max 48-bit err = {max_err_48}°");
        assert!(max_err_32 < 0.20, "max 32-bit err = {max_err_32}°");
    }

    #[test]
    fn palette_hashes_are_unique_and_parents_are_topological() {
        let mut hashes = std::collections::HashSet::new();
        let mut core_count = 0usize;
        for (idx, spec) in POSE_PALETTE_V1.iter().enumerate() {
            assert!(
                hashes.insert(spec.tag_hash),
                "duplicate bone hash for {}",
                spec.name
            );
            if let Some(p) = spec.parent {
                assert!(
                    (p as usize) < idx,
                    "palette parent {} >= idx {} for {}",
                    p,
                    idx,
                    spec.name
                );
            } else {
                assert_eq!(idx, 0);
            }
            if spec.is_core {
                core_count += 1;
            }
        }
        assert_eq!(core_count, CORE_BONE_COUNT);
        assert!(PALETTE_LEN <= 64, "palette must fit in u64 bone_mask");
        // Verify case-insensitivity of joaat_lower_const.
        assert_eq!(
            joaat_lower_const(b"SKEL_Pelvis"),
            joaat_lower_const(b"skel_pelvis")
        );
    }

    #[test]
    fn same_model_capture_and_fk_reconstruction_is_exact_one_to_one() {
        let (bind, neutral) = make_synthetic_humanoid(1.0, true, false);
        assert!(bind.is_humanoid());
        assert_eq!(bind.mapped_core_count, CORE_BONE_COUNT);

        let deforms = [
            (1, quat_from_axis_angle([0.0, 0.0, 1.0], 0.2)),
            (4, quat_from_axis_angle([1.0, 0.0, 0.0], 0.35)),
            (13, quat_from_axis_angle([0.0, 1.0, 0.0], -0.8)),
            (14, quat_from_axis_angle([0.0, 0.0, 1.0], 1.1)),
            (20, quat_from_axis_angle([1.0, 0.0, 0.0], 0.6)),
            (21, quat_from_axis_angle([1.0, 0.0, 0.0], -0.9)),
        ];
        let src_posed = pose_skeleton_by_deformations(&bind, [0.05, -0.02, -0.18], &deforms);

        for mode in [RetargetMode::RestNormalized, RetargetMode::DirectLocal] {
            let cap = capture_canonical_pose(&bind, &src_posed, QUAT_IDENTITY, mode)
                .expect("capture humanoid");
            let recon = reconstruct_canonical_rotations(&cap, &bind);
            let dst_posed = apply_reconstructed_pose_pure(&bind, &recon, &neutral, 1.0);

            for b in 1..bind.total_bones {
                let q_err = quat_angle_deg(src_posed[b].quat, dst_posed[b].quat);
                let p_err = vec3_dist(src_posed[b].pos, dst_posed[b].pos);
                assert!(
                    q_err < 0.01,
                    "mode {mode:?} bone {b} quat err {q_err}°"
                );
                assert!(
                    p_err < 1e-4,
                    "mode {mode:?} bone {b} pos err {p_err} m"
                );
            }
        }
    }

    #[test]
    fn cross_model_retargeting_scales_pelvis_composes_missing_spine_and_handles_rotated_axes() {
        // Tall story model (1.0x, has Spine5 & Spine6, standard axes).
        let (src_bind, _) = make_synthetic_humanoid(1.0, true, false);
        // Shorter NPC model (0.85x, MISSING Spine5 & Spine6, rotated arm rest axes!).
        let (dst_bind, dst_neutral) = make_synthetic_humanoid(0.85, false, true);

        let deforms = [
            // Split spine bend across Spine5 and Spine6 (both absent on dst!).
            (8, quat_from_axis_angle([1.0, 0.0, 0.0], 0.25)),
            (9, quat_from_axis_angle([1.0, 0.0, 0.0], 0.25)),
            // Raise left arm forward + bend elbow by 90 deg.
            (13, quat_from_axis_angle([1.0, 0.0, 0.0], 0.6)),
            (14, quat_from_axis_angle([0.0, 1.0, 0.0], 0.9)),
        ];
        let src_posed = pose_skeleton_by_deformations(&src_bind, [0.0, 0.0, -0.20], &deforms);

        let cap = capture_canonical_pose(
            &src_bind,
            &src_posed,
            QUAT_IDENTITY,
            RetargetMode::RestNormalized,
        )
        .expect("capture");
        let recon = reconstruct_canonical_rotations(&cap, &dst_bind);
        let dst_posed = apply_reconstructed_pose_pure(&dst_bind, &recon, &dst_neutral, 1.0);

        // 1. Pelvis crouch delta is scaled proportionally by 0.85!
        let expected_pelvis_z = dst_bind.pelvis_bind_pos[2] + (-0.20 * 0.85);
        assert!(
            (dst_posed[1].pos[2] - expected_pelvis_z).abs() < 1e-4,
            "pelvis z {} vs {expected_pelvis_z}",
            dst_posed[1].pos[2]
        );

        // 2. Missing Spine5+Spine6 bend (0.50 rad total) is composed cleanly into Neck0 & Head!
        let head_angle_err = quat_angle_deg(dst_posed[11].quat, src_posed[11].quat);
        assert!(
            head_angle_err < 0.02,
            "missing intermediate spine bend lost: head err {head_angle_err}°"
        );

        // 3. Receiver's forearm length stays strictly equal to dst_bind's own bone length (0.85x)!
        let expected_forearm_len = vec3_dist(dst_bind.p_bind_obj[15], dst_bind.p_bind_obj[14]);
        let actual_forearm_len = vec3_dist(dst_posed[15].pos, dst_posed[14].pos);
        assert!(
            (actual_forearm_len - expected_forearm_len).abs() < 1e-4,
            "forearm stretched: {actual_forearm_len} vs {expected_forearm_len}"
        );

        // 4. Even with rotated rest axes on dst arms, the forearm bends in the EXACT same
        //    ped-space direction as src (comparing normalized bone direction vectors)!
        let src_dir = vec3_sub(src_posed[15].pos, src_posed[14].pos);
        let dst_dir = vec3_sub(dst_posed[15].pos, dst_posed[14].pos);
        let cos_dir = vec3_dot(src_dir, dst_dir) / (vec3_len(src_dir) * vec3_len(dst_dir));
        assert!(
            cos_dir > 0.9999,
            "rotated rest-axis arm bent wrong direction: cos={cos_dir}"
        );

        // 5. Unmapped forearm twist bone (30) & MetaPed shirt bone (31) stay rigidly attached
        //    to their posed parents with exact bind distances!
        let expected_twist_dist = vec3_dist(dst_bind.p_bind_obj[30], dst_bind.p_bind_obj[14]);
        let actual_twist_dist = vec3_dist(dst_posed[30].pos, dst_posed[14].pos);
        assert!((actual_twist_dist - expected_twist_dist).abs() < 1e-4);

        let expected_shirt_dist = vec3_dist(dst_bind.p_bind_obj[31], dst_bind.p_bind_obj[7]);
        let actual_shirt_dist = vec3_dist(dst_posed[31].pos, dst_posed[7].pos);
        assert!((actual_shirt_dist - expected_shirt_dist).abs() < 1e-4);
    }

    #[test]
    fn non_humanoid_skeleton_is_rejected() {
        let parents = vec![-1, 0, 1, 2];
        let q_bind = vec![QUAT_IDENTITY; 4];
        let p_bind = vec![[0.0; 3]; 4];
        let mut pal = [-1i16; PALETTE_LEN];
        pal[0] = 0;
        pal[1] = 1;
        let bind = SkeletonBindModel::build(parents, q_bind, p_bind, pal);
        assert!(!bind.is_humanoid());
        let bones = vec![BoneTransform::default(); 4];
        assert!(
            capture_canonical_pose(&bind, &bones, QUAT_IDENTITY, RetargetMode::RestNormalized)
                .is_none()
        );
    }

    #[test]
    fn default_retarget_mode_is_rest_normalized() {
        assert_eq!(RetargetMode::default(), RetargetMode::RestNormalized);
        assert_eq!(CanonicalPose::default().mode, RetargetMode::RestNormalized);
        assert_eq!(
            ReconstructedCanonical::default().mode,
            RetargetMode::RestNormalized
        );
    }

    /// Real-data fixture from GTA VI 1.0.2.1 live Phase 0 Check R2 log
    /// (`GotTwoApplesMP.log` session 15:48:53, line 15:49:26.618, model `0xB7B4FC806678D5D2`).
    /// Proves that FK over Region A (`local-space TRS`) reproduces Region B (`obj_base`) using
    /// Hamilton xyzw product `obj[c].q = obj[p].q * local[c].q` and
    /// `obj[c].p = obj[p].p + rotate(obj[p].q, local[c].p)`.
    #[test]
    fn r2_logged_region_a_fk_reproduces_region_b() {
        let parents = [-1i16, 0, 1, 2];
        let reg_a_q: [Quat; 4] = [
            [0.000, 0.000, 1.000, 0.000],
            [0.000, 0.707, -0.000, 0.707],
            [-0.023, 0.039, -0.016, 0.999],
            [0.000, 0.000, -0.050, 0.999],
        ];
        let reg_a_p: [Vec3; 4] = [
            [0.000, 0.012, 0.056],
            [0.000, 0.000, 0.000],
            [0.094, 0.020, -0.093],
            [0.446, 0.000, 0.000],
        ];
        let logged_obj_b_q: [Quat; 4] = [
            [0.000, 0.000, 1.000, 0.000],
            [-0.707, 0.000, 0.707, 0.000],
            [-0.734, -0.027, 0.679, -0.005],
            [-0.732, -0.064, 0.678, 0.029],
        ];
        let logged_obj_b_p: [Vec3; 4] = [
            [0.000, 0.012, 0.056],
            [0.000, 0.012, 0.056],
            [0.093, -0.008, -0.038],
            [0.128, 0.006, -0.482],
        ];

        let fk = fk_from_local_trs(&parents, &reg_a_q, &reg_a_p);
        for i in 0..4 {
            let q_err = quat_angle_deg(fk[i].quat, logged_obj_b_q[i]);
            let p_err = vec3_dist(fk[i].pos, logged_obj_b_p[i]);
            // Logged values were printed with {:.3} (~0.0005 rounding per component).
            assert!(
                q_err < 0.25,
                "R2 fixture slot[{i}] quat err {q_err}° (got {:?} vs logged {:?})",
                fk[i].quat,
                logged_obj_b_q[i]
            );
            assert!(
                p_err < 0.002,
                "R2 fixture slot[{i}] pos err {p_err} m (got {:?} vs logged {:?})",
                fk[i].pos,
                logged_obj_b_p[i]
            );
        }
    }

    #[test]
    fn same_model_exact_local_round_trip_within_half_deg_and_1mm() {
        // Build a realistic RAGE-convention skeleton matching R2's SKEL_ROOT -> SKEL_Pelvis ->
        // Thigh -> Calf chain, plus spine, arms, non-palette twist/corrective bones, and
        // MetaPed clothing sub-skeleton bones (`part0_bones..total_bones`).
        //
        // part0 (16 bones, indices 0..16):
        //   0: SKEL_ROOT (parent -1)
        //   1: SKEL_Pelvis (parent 0)
        //   2: SKEL_L_Thigh (parent 1)
        //   3: SKEL_L_Calf (parent 2)
        //   4: SKEL_L_Foot (parent 3)
        //   5: SKEL_R_Thigh (parent 1)
        //   6: SKEL_R_Calf (parent 5)
        //   7: SKEL_R_Foot (parent 6)
        //   8: SKEL_Spine_Root (parent 1)
        //   9: SKEL_Spine0 (parent 8)
        //  10: SKEL_Spine1 (parent 9)
        //  11: SKEL_Neck0 (parent 10)
        //  12: SKEL_Neck2 (UNMAPPED non-palette intermediate bone! parent 11)
        //  13: SKEL_Head (parent 12)
        //  14: SKEL_L_UpperArm (parent 10)
        //  15: RB_L_ArmRoll (UNMAPPED non-palette twist bone! parent 14)
        // clothing sub-skeleton (2 bones, indices 16..18):
        //  16: MetaPed jacket collar (parent 10)
        //  17: MetaPed jacket hem (parent 16)
        let part0_bones = 16usize;
        let parents = vec![
            -1i16, 0, 1, 2, 3, 1, 5, 6, 1, 8, 9, 10, 11, 12, 10, 14, // part0
            10, 16, // MetaPed clothing
        ];
        let rest_local_q: Vec<Quat> = vec![
            [0.0, 0.0, 1.0, 0.0],                              // 0 SKEL_ROOT (R2 exact)
            quat_normalize([0.0, 0.70710677, 0.0, 0.70710677]), // 1 SKEL_Pelvis (R2 exact)
            quat_normalize([-0.023, 0.039, -0.016, 0.999]),     // 2 L_Thigh (R2 exact)
            quat_normalize([0.0, 0.0, -0.050, 0.999]),          // 3 L_Calf (R2 exact)
            QUAT_IDENTITY,                                      // 4 L_Foot
            quat_normalize([0.023, 0.039, 0.016, 0.999]),       // 5 R_Thigh
            quat_normalize([0.0, 0.0, -0.050, 0.999]),          // 6 R_Calf
            QUAT_IDENTITY,                                      // 7 R_Foot
            quat_from_axis_angle([0.0, 1.0, 0.0], -0.1),        // 8 Spine_Root
            QUAT_IDENTITY,                                      // 9 Spine0
            QUAT_IDENTITY,                                      // 10 Spine1
            QUAT_IDENTITY,                                      // 11 Neck0
            quat_from_axis_angle([0.0, 0.0, 1.0], 0.05),        // 12 Neck2 (non-palette)
            QUAT_IDENTITY,                                      // 13 Head
            quat_from_axis_angle([1.0, 0.0, 0.0], 0.3),         // 14 L_UpperArm
            quat_from_axis_angle([1.0, 0.0, 0.0], 0.1),         // 15 RB_L_ArmRoll (non-palette)
            quat_from_axis_angle([0.0, 1.0, 0.0], 0.15),        // 16 clothing collar
            quat_from_axis_angle([1.0, 0.0, 0.0], -0.08),       // 17 clothing hem
        ];
        let rest_local_p: Vec<Vec3> = vec![
            [0.000, 0.012, 0.056],  // 0 SKEL_ROOT (R2 exact)
            [0.000, 0.000, 0.000],  // 1 SKEL_Pelvis (R2 exact)
            [0.094, 0.020, -0.093], // 2 L_Thigh (R2 exact)
            [0.446, 0.000, 0.000],  // 3 L_Calf (R2 exact)
            [0.420, 0.000, 0.000],  // 4 L_Foot
            [0.094, 0.020, 0.093],  // 5 R_Thigh
            [0.446, 0.000, 0.000],  // 6 R_Calf
            [0.420, 0.000, 0.000],  // 7 R_Foot
            [-0.08, 0.0, 0.0],      // 8 Spine_Root
            [-0.12, 0.0, 0.0],      // 9 Spine0
            [-0.15, 0.0, 0.0],      // 10 Spine1
            [-0.14, 0.0, 0.0],      // 11 Neck0
            [-0.06, 0.0, 0.0],      // 12 Neck2
            [-0.07, 0.0, 0.0],      // 13 Head
            [-0.04, 0.0, -0.18],    // 14 L_UpperArm
            [0.14, 0.0, 0.0],       // 15 RB_L_ArmRoll
            [-0.02, 0.08, 0.0],     // 16 clothing collar
            [0.20, 0.02, 0.0],      // 17 clothing hem
        ];
        let rest_obj = fk_from_local_trs(&parents, &rest_local_q, &rest_local_p);

        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;
        pal[20] = 2; // L_Thigh
        pal[21] = 3; // L_Calf
        pal[22] = 4; // L_Foot
        pal[24] = 5; // R_Thigh
        pal[25] = 6; // R_Calf
        pal[26] = 7; // R_Foot
        pal[2] = 8;  // Spine_Root
        pal[3] = 9;  // Spine0
        pal[4] = 10; // Spine1
        pal[10] = 11; // Neck0
        pal[11] = 13; // Head (note: Neck2=12 is NOT in palette!)
        pal[13] = 14; // L_UpperArm

        let q_bind: Vec<Quat> = rest_obj.iter().map(|t| t.quat).collect();
        let p_bind: Vec<Vec3> = rest_obj.iter().map(|t| t.pos).collect();

        // Source has only part0 (16 bones), copy has part0 + 2 MetaPed clothing bones (18 bones).
        let src_bind = SkeletonBindModel::build_with_part0(
            part0_bones,
            parents[..part0_bones].to_vec(),
            q_bind[..part0_bones].to_vec(),
            p_bind[..part0_bones].to_vec(),
            pal,
        );
        let dst_bind =
            SkeletonBindModel::build_with_part0(part0_bones, parents.clone(), q_bind, p_bind, pal);
        assert!(part0_skeletons_match(&src_bind, &dst_bind));

        // Pose the source in a dynamic jump + twist + tilt (including non-palette Neck2 & ArmRoll!).
        let mut src_lq = rest_local_q[..part0_bones].to_vec();
        let mut src_lp = rest_local_p[..part0_bones].to_vec();
        src_lp[0] = [0.04, -0.05, 0.42]; // jumped upward
        src_lp[1] = [0.01, 0.02, -0.03]; // extra pelvis animation offset
        src_lq[1] = quat_mul(src_lq[1], quat_from_axis_angle([0.0, 1.0, 0.0], 0.35));
        src_lq[2] = quat_mul(src_lq[2], quat_from_axis_angle([0.0, 0.0, 1.0], 0.95));
        src_lq[3] = quat_mul(src_lq[3], quat_from_axis_angle([0.0, 0.0, 1.0], -1.40));
        src_lq[10] = quat_mul(src_lq[10], quat_from_axis_angle([1.0, 0.0, 0.0], 0.40));
        src_lq[12] = quat_mul(src_lq[12], quat_from_axis_angle([0.0, 1.0, 0.0], -0.55)); // non-palette Neck2!
        src_lq[14] = quat_mul(src_lq[14], quat_from_axis_angle([0.0, 1.0, 0.0], 1.15));
        src_lq[15] = quat_mul(src_lq[15], quat_from_axis_angle([1.0, 0.0, 0.0], 0.80)); // non-palette ArmRoll!
        let src_obj = fk_from_local_trs(&parents[..part0_bones], &src_lq, &src_lp);
        let src_valid = vec![true; part0_bones];

        // Put copy in an unrelated idle pose (different rotations, same bone lengths).
        let mut copy_lq = rest_local_q.clone();
        copy_lq[2] = quat_mul(copy_lq[2], quat_from_axis_angle([0.0, 0.0, 1.0], -0.25));
        copy_lq[14] = quat_mul(copy_lq[14], quat_from_axis_angle([0.0, 1.0, 0.0], -0.45));
        let copy_idle_obj = fk_from_local_trs(&parents, &copy_lq, &rest_local_p);

        let tilt = quat_from_axis_angle([1.0, 0.2, 0.0], 0.22);
        let captured = capture_exact_local_pose(&src_bind, &src_obj, &src_valid, tilt)
            .expect("capture exact local pose");
        let applied = apply_exact_local_pose_pure(&dst_bind, &captured, &copy_idle_obj, 1.0);

        // Every single part0 bone (including non-palette Neck2=12 and RB_L_ArmRoll=15!) must
        // round-trip to `tilt * src_obj[b]` within 0.5 deg / 1 mm.
        for b in 0..part0_bones {
            let want_q = quat_normalize(quat_mul(tilt, src_obj[b].quat));
            let want_p = quat_rot(tilt, src_obj[b].pos);
            let q_err = quat_angle_deg(applied[b].quat, want_q);
            let p_err = vec3_dist(applied[b].pos, want_p);
            assert!(
                q_err < 0.5,
                "same-model part0 bone {b} quat err {q_err}° exceeded 0.5°"
            );
            assert!(
                p_err < 0.001,
                "same-model part0 bone {b} pos err {p_err} m exceeded 1 mm"
            );
        }

        // MetaPed clothing sub-skeleton bones (16, 17) must stay rigidly attached to posed Spine1 (10).
        let want_collar_q = quat_normalize(quat_mul(applied[10].quat, copy_lq[16]));
        let want_collar_p = vec3_add(applied[10].pos, quat_rot(applied[10].quat, rest_local_p[16]));
        assert!(quat_angle_deg(applied[16].quat, want_collar_q) < 0.05);
        assert!(vec3_dist(applied[16].pos, want_collar_p) < 1e-4);

        let want_hem_q = quat_normalize(quat_mul(applied[16].quat, copy_lq[17]));
        let want_hem_p = vec3_add(applied[16].pos, quat_rot(applied[16].quat, rest_local_p[17]));
        assert!(quat_angle_deg(applied[17].quat, want_hem_q) < 0.05);
        assert!(vec3_dist(applied[17].pos, want_hem_p) < 1e-4);
    }

    #[test]
    fn cross_model_direct_local_preserves_copy_live_unmapped_pose_and_bone_lengths() {
        let (src_bind, _) = make_synthetic_humanoid(1.0, true, false);
        let (dst_bind, _) = make_synthetic_humanoid(0.85, false, false);

        // Give the copy a live non-rest twist rotation on unmapped forearm twist bone (30) and
        // unmapped shirt bone (31) to prove they are NOT frozen at rest.
        let live_twist = quat_from_axis_angle([1.0, 0.0, 0.0], 0.72);
        let live_shirt = quat_from_axis_angle([0.0, 1.0, 0.0], -0.35);
        let dst_live =
            pose_skeleton_by_deformations(&dst_bind, [0.0; 3], &[(30, live_twist), (31, live_shirt)]);

        let src_posed = pose_skeleton_by_deformations(
            &src_bind,
            [0.0, 0.0, -0.20],
            &[
                (8, quat_from_axis_angle([1.0, 0.0, 0.0], 0.25)),
                (9, quat_from_axis_angle([1.0, 0.0, 0.0], 0.25)),
                (13, quat_from_axis_angle([1.0, 0.0, 0.0], 0.6)),
                (14, quat_from_axis_angle([0.0, 1.0, 0.0], 0.9)),
            ],
        );

        let cap = capture_canonical_pose(
            &src_bind,
            &src_posed,
            QUAT_IDENTITY,
            RetargetMode::DirectLocal,
        )
        .expect("capture DirectLocal");
        let recon = reconstruct_canonical_rotations(&cap, &dst_bind);
        let dst_posed = apply_reconstructed_pose_pure(&dst_bind, &recon, &dst_live, 1.0);

        // 1. Copy's live twist bone (30) preserves its 0.72 rad local rotation relative to L_Forearm (14)!
        let q_rel_twist = quat_mul(quat_conj(dst_posed[14].quat), dst_posed[30].quat);
        assert!(
            quat_angle_deg(q_rel_twist, live_twist) < 0.05,
            "twist bone was frozen/altered: err={}°",
            quat_angle_deg(q_rel_twist, live_twist)
        );

        // 2. Copy's live shirt bone (31) preserves its -0.35 rad local rotation relative to Spine4 (7)!
        let q_rel_shirt = quat_mul(quat_conj(dst_posed[7].quat), dst_posed[31].quat);
        assert!(
            quat_angle_deg(q_rel_shirt, live_shirt) < 0.05,
            "shirt bone was frozen/altered: err={}°",
            quat_angle_deg(q_rel_shirt, live_shirt)
        );

        // 3. Copy's own bone lengths remain intact (0.85x forearm length) and pelvis scales by 0.85x.
        let expected_forearm_len = vec3_dist(dst_bind.p_bind_obj[15], dst_bind.p_bind_obj[14]);
        let actual_forearm_len = vec3_dist(dst_posed[15].pos, dst_posed[14].pos);
        assert!((actual_forearm_len - expected_forearm_len).abs() < 1e-4);

        let expected_pelvis_z = dst_bind.pelvis_bind_pos[2] + (-0.20 * 0.85);
        assert!((dst_posed[1].pos[2] - expected_pelvis_z).abs() < 1e-4);
    }

    #[test]
    fn update_sub_skeleton_and_tag_bone_map() {
        let (mut bind, _) = make_synthetic_humanoid(1.0, true, false);
        let orig_p0 = bind.part0_bones;
        assert_eq!(orig_p0, 32);

        // Attach 3 clothing sub-skeleton bones descending from Spine4 (7).
        bind.update_sub_skeleton(&[7, 32, 33]);
        assert_eq!(bind.part0_bones, 32);
        assert_eq!(bind.total_bones, 35);
        assert_eq!(bind.full_topo_entries.len(), 35);
        assert!(bind.topo_entries.iter().any(|e| e.bone_idx == 34));

        // Shrink clothing sub-skeleton to 1 bone.
        bind.update_sub_skeleton(&[7]);
        assert_eq!(bind.total_bones, 33);
        assert_eq!(bind.full_topo_entries.len(), 33);

        // Tag bone map maps reordered bone tag hashes cleanly.
        let src_tags = [10u32, 20, 30, 40];
        let dst_tags = [30u32, 10, 99, 40];
        assert_eq!(build_tag_bone_map(&src_tags, &dst_tags), vec![2, 0, -1, 3]);
    }

    #[test]
    fn clothing_bone_map_copies_same_part_trs_and_rigidly_attaches_unmatched_parts() {
        // Build a 16-bone part0 + two clothing parts:
        // - Part 1 (shirt, 2 bones): attached to Spine1 (10)
        // - Part 2 (pants/hat, 2 bones): attached to Pelvis (1) on src, Head (13) on dst (different!)
        let part0 = 16usize;
        let base_parents = vec![-1i16, 0, 1, 2, 3, 1, 5, 6, 0, 8, 9, 10, 11, 12, 10, 14];
        let mut base_lq = vec![QUAT_IDENTITY; part0];
        base_lq[0] = [0.0, 0.0, 1.0, 0.0];
        base_lq[1] = quat_normalize([0.0, 0.70710677, 0.0, 0.70710677]);
        let base_lp: Vec<Vec3> = vec![
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.10, 0.0, -0.10],
            [0.44, 0.0, 0.0],
            [0.42, 0.0, 0.0],
            [0.10, 0.0, 0.10],
            [0.44, 0.0, 0.0],
            [0.42, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.15],
            [0.0, 0.0, 0.15],
            [0.0, 0.0, 0.15],
            [0.0, 0.0, 0.08],
            [0.0, 0.0, 0.10],
            [-0.15, 0.0, 0.05],
            [0.14, 0.0, 0.0],
        ];
        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;
        pal[2] = 8;
        pal[3] = 9;
        pal[4] = 10;
        pal[10] = 11;
        pal[11] = 13;
        pal[13] = 14;
        pal[20] = 2;
        pal[21] = 3;
        pal[22] = 4;
        pal[24] = 5;
        pal[25] = 6;
        pal[26] = 7;

        // Source wears Part A (shorts at 16..18) + Part B (shirt at 18..20).
        let mut src_parents = base_parents.clone();
        src_parents.extend_from_slice(&[1, 16, 10, 18]);
        let mut src_rest_lq = base_lq.clone();
        src_rest_lq.extend_from_slice(&[
            quat_from_axis_angle([1.0, 0.0, 0.0], 0.12),
            quat_from_axis_angle([0.0, 1.0, 0.0], -0.07),
            quat_from_axis_angle([0.0, 1.0, 0.0], 0.18),
            quat_from_axis_angle([1.0, 0.0, 0.0], -0.14),
        ]);
        let mut src_rest_lp = base_lp.clone();
        src_rest_lp.extend_from_slice(&[
            [0.05, 0.02, 0.08],
            [0.18, 0.0, 0.02],
            [0.0, 0.10, -0.02],
            [0.0, 0.02, -0.22],
        ]);
        let src_rest = fk_from_local_trs(&src_parents, &src_rest_lq, &src_rest_lp);
        let src_bind = SkeletonBindModel::build_with_part0(
            part0,
            src_parents.clone(),
            src_rest.iter().map(|t| t.quat).collect(),
            src_rest.iter().map(|t| t.pos).collect(),
            pal,
        );

        // Destination wears Part B (SAME shirt, reordered to 16..18!) + Part C (UNMATCHED hat at 18..20!).
        let mut dst_parents = base_parents;
        dst_parents.extend_from_slice(&[10, 16, 13, 18]);
        let mut dst_rest_lq = base_lq;
        dst_rest_lq.extend_from_slice(&[
            quat_from_axis_angle([0.0, 1.0, 0.0], 0.18),
            quat_from_axis_angle([1.0, 0.0, 0.0], -0.14),
            quat_from_axis_angle([0.0, 0.0, 1.0], 0.25),
            quat_from_axis_angle([1.0, 0.0, 0.0], 0.05),
        ]);
        let mut dst_rest_lp = base_lp;
        dst_rest_lp.extend_from_slice(&[
            [0.0, 0.10, -0.02],
            [0.0, 0.02, -0.22],
            [0.0, 0.0, 0.12],
            [0.0, 0.08, 0.03],
        ]);
        let dst_rest = fk_from_local_trs(&dst_parents, &dst_rest_lq, &dst_rest_lp);
        let dst_bind = SkeletonBindModel::build_with_part0(
            part0,
            dst_parents.clone(),
            dst_rest.iter().map(|t| t.quat).collect(),
            dst_rest.iter().map(|t| t.pos).collect(),
            pal,
        );

        // Supply verified parent tag chains for the shirt (`0xAA01 -> 0xAA02` on Spine1=10),
        // while shorts (`0xBB01..`) and hat (`0xCC01..`) do not match.
        let mut src_tags = vec![0u32; 20];
        src_tags[16] = 0xBB01;
        src_tags[17] = 0xBB02;
        src_tags[18] = 0xAA01;
        src_tags[19] = 0xAA02;

        let mut dst_tags = vec![0u32; 20];
        dst_tags[16] = 0xAA01;
        dst_tags[17] = 0xAA02;
        dst_tags[18] = 0xCC01;
        dst_tags[19] = 0xCC02;

        // Without verified tags, EVERY clothing bone defaults to LIVE-relative reattach.
        let cmap_unverified = build_clothing_bone_map(&src_bind, &dst_bind, None, None);
        assert_eq!(cmap_unverified.matched_parts, 0);
        assert_eq!(cmap_unverified.copied_clothing_bones, 0);
        assert_eq!(cmap_unverified.rigid_clothing_bones, 4);
        assert!(cmap_unverified.dst_to_src[16..20].iter().all(|&m| m == -1));

        let cmap = build_clothing_bone_map(&src_bind, &dst_bind, Some(&src_tags), Some(&dst_tags));
        assert_eq!(cmap.matched_parts, 1);
        assert_eq!(cmap.total_parts, 2);
        assert_eq!(cmap.copied_clothing_bones, 2);
        assert_eq!(cmap.rigid_clothing_bones, 2);
        // Reordered shirt maps dst[16..18] -> src[18..20]; unmatched hat stays -1.
        assert_eq!(cmap.dst_to_src[16], 18);
        assert_eq!(cmap.dst_to_src[17], 19);
        assert_eq!(cmap.dst_to_src[18], -1);
        assert_eq!(cmap.dst_to_src[19], -1);

        // Animate source: jump + torso twist + dynamic cloth flutter on shirt hem (src[19]).
        let mut src_live_lq = src_rest_lq.clone();
        let mut src_live_lp = src_rest_lp.clone();
        src_live_lp[0] = [0.0, 0.0, 0.45];
        src_live_lq[10] = quat_mul(src_live_lq[10], quat_from_axis_angle([0.0, 0.0, 1.0], 0.5));
        src_live_lq[13] = quat_mul(src_live_lq[13], quat_from_axis_angle([1.0, 0.0, 0.0], -0.4));
        src_live_lq[18] = quat_mul(src_live_lq[18], quat_from_axis_angle([1.0, 0.0, 0.0], 0.65));
        src_live_lp[19] = [0.04, 0.09, -0.18]; // cloth flutter translation!
        let src_live = fk_from_local_trs(&src_parents, &src_live_lq, &src_live_lp);
        let src_valid = vec![true; src_live.len()];

        // Give destination a live non-bind drape/offset on its unmatched hat (different from rest!)
        // to prove unmatched clothing rigidly follows the attach bone's LIVE pose (NOT frozen at bind!).
        let mut dst_live_lq = dst_rest_lq.clone();
        let mut dst_live_lp = dst_rest_lp.clone();
        dst_live_lq[18] = quat_from_axis_angle([0.0, 1.0, 0.0], 1.2); // live hat tilt != bind
        dst_live_lp[19] = [0.02, 0.11, 0.06]; // live brim offset != bind
        let dst_live = fk_from_local_trs(&dst_parents, &dst_live_lq, &dst_live_lp);

        let mut frame = LocalPoseFrame::default();
        assert!(capture_exact_local_pose_for_dst_into(
            &src_bind,
            &dst_bind,
            Some(&cmap),
            &src_live,
            &src_valid,
            QUAT_IDENTITY,
            &mut frame,
        ));
        let applied = apply_exact_local_pose_pure(&dst_bind, &frame, &dst_live, 1.0);

        // Matched shirt (dst[16], dst[17]) matches source shirt (src[18], src[19]) 1:1 (including flutter translation!).
        for &(d, s) in &[(16usize, 18usize), (17, 19)] {
            assert!(
                quat_angle_deg(applied[d].quat, src_live[s].quat) < 0.05,
                "shirt bone {d} quat mismatch"
            );
            assert!(
                vec3_dist(applied[d].pos, src_live[s].pos) < 1e-4,
                "shirt bone {d} pos mismatch"
            );
        }

        // Unmatched hat (dst[18], dst[19]) follows posed Head (13) rigidly from its LIVE pose
        // (`obj_attach_new * inv(obj_attach_live) * obj_clothing_live`), NOT frozen at bind!
        let attach_live_delta_q = quat_mul(applied[13].quat, quat_conj(dst_live[13].quat));
        for d in 18..20 {
            let want_q = quat_normalize(quat_mul(attach_live_delta_q, dst_live[d].quat));
            let want_p = vec3_add(
                applied[13].pos,
                quat_rot(attach_live_delta_q, vec3_sub(dst_live[d].pos, dst_live[13].pos)),
            );
            assert!(
                quat_angle_deg(applied[d].quat, want_q) < 0.05,
                "hat bone {d} live rigid quat err"
            );
            assert!(
                vec3_dist(applied[d].pos, want_p) < 1e-4,
                "hat bone {d} live rigid pos err"
            );
        }
        // Explicitly verify hat bone 18 kept its live 1.2 rad rotation rather than snapping to bind (0.25 rad).
        let hat_local_q = quat_normalize(quat_mul(quat_conj(applied[13].quat), applied[18].quat));
        assert!(
            quat_angle_deg(hat_local_q, dst_live_lq[18]) < 0.05,
            "hat bone 18 did not preserve live pose relative to Head"
        );
        assert!(
            quat_angle_deg(hat_local_q, dst_rest_lq[18]) > 20.0,
            "hat bone 18 was frozen at bind pose!"
        );
    }

    #[test]
    fn clothing_bone_map_matches_by_part_and_tag_without_cross_part_collision() {
        // Two distinct clothing parts (Part 1 on Spine1=10, Part 2 on Pelvis=1) that share
        // identical bone tag hashes (`0x1111`, `0x2222`), stored in swapped order between src & dst!
        let part0 = 16usize;
        let base_parents = vec![-1i16, 0, 1, 2, 3, 1, 5, 6, 0, 8, 9, 10, 11, 12, 10, 14];
        let base_lq = vec![QUAT_IDENTITY; part0];
        let base_lp: Vec<Vec3> = (0..part0).map(|i| [0.0, 0.0, i as f32 * 0.05]).collect();
        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;

        // Src: 16..18 = Part 1 (attached to Pelvis=1), 18..20 = Part 2 (attached to Spine1=10).
        let mut src_parents = base_parents.clone();
        src_parents.extend_from_slice(&[1, 16, 10, 18]);
        let mut src_lq = base_lq.clone();
        src_lq.extend_from_slice(&[QUAT_IDENTITY; 4]);
        let mut src_lp = base_lp.clone();
        src_lp.extend_from_slice(&[
            [0.10, 0.0, 0.0],
            [0.20, 0.0, 0.0],
            [0.0, 0.15, 0.0],
            [0.0, 0.25, 0.0],
        ]);
        let src_rest = fk_from_local_trs(&src_parents, &src_lq, &src_lp);
        let src_bind = SkeletonBindModel::build_with_part0(
            part0,
            src_parents,
            src_rest.iter().map(|t| t.quat).collect(),
            src_rest.iter().map(|t| t.pos).collect(),
            pal,
        );
        let mut src_tags = vec![0u32; 20];
        src_tags[16] = 0x1111;
        src_tags[17] = 0x2222;
        src_tags[18] = 0x1111;
        src_tags[19] = 0x2222;

        // Dst: 16..18 = Part on Spine1=10 (slightly shifted bind so ONLY `(part, tag)` matches!),
        //      18..20 = Part on Pelvis=1.
        let mut dst_parents = base_parents;
        dst_parents.extend_from_slice(&[10, 16, 1, 18]);
        let mut dst_lq = base_lq;
        dst_lq.extend_from_slice(&[QUAT_IDENTITY; 4]);
        let mut dst_lp = base_lp;
        dst_lp.extend_from_slice(&[
            [0.0, 0.18, 0.0], // differs >5mm from src bind so bind-TRS won't match
            [0.0, 0.28, 0.0],
            [0.14, 0.0, 0.0],
            [0.24, 0.0, 0.0],
        ]);
        let dst_rest = fk_from_local_trs(&dst_parents, &dst_lq, &dst_lp);
        let dst_bind = SkeletonBindModel::build_with_part0(
            part0,
            dst_parents,
            dst_rest.iter().map(|t| t.quat).collect(),
            dst_rest.iter().map(|t| t.pos).collect(),
            pal,
        );
        let mut dst_tags = vec![0u32; 20];
        dst_tags[16] = 0x1111;
        dst_tags[17] = 0x2222;
        dst_tags[18] = 0x1111;
        dst_tags[19] = 0x2222;

        let cmap = build_clothing_bone_map(&src_bind, &dst_bind, Some(&src_tags), Some(&dst_tags));
        assert_eq!(cmap.matched_parts, 2);
        assert_eq!(cmap.copied_clothing_bones, 4);
        assert_eq!(cmap.dst_to_src[16], 18);
        assert_eq!(cmap.dst_to_src[17], 19);
        assert_eq!(cmap.dst_to_src[18], 16);
        assert_eq!(cmap.dst_to_src[19], 17);
    }

    #[test]
    fn clothing_defaults_to_live_relative_reattach_when_part_orders_differ() {
        // Regression test for Beta 12 same-model clothing misalignment:
        // Source wears [Shorts (16..18 on Pelvis=1), Shirt (18..20 on Spine1=10)].
        // Copy wears [Shirt (16..18 on Spine1=10), Shorts (18..20 on Pelvis=1)] — swapped order,
        // AND even if bone slots share similar bind geometry, without verified identical parent tag
        // chains EVERY clothing bone must default to LIVE-relative reattach:
        //   rel = inv(copy_orig_obj[parent]) * copy_orig_obj[bone]
        // re-applied under the overridden parent!
        let part0 = 16usize;
        let base_parents = vec![-1i16, 0, 1, 2, 3, 1, 5, 6, 0, 8, 9, 10, 11, 12, 10, 14];
        let base_lq = vec![QUAT_IDENTITY; part0];
        let base_lp: Vec<Vec3> = (0..part0).map(|i| [0.0, 0.0, i as f32 * 0.05]).collect();
        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;
        pal[2] = 8;
        pal[3] = 9;
        pal[4] = 10;

        // Source: 16..18 = Shorts (parent 1, rotated differently), 18..20 = Shirt (parent 10).
        let mut src_parents = base_parents.clone();
        src_parents.extend_from_slice(&[1, 16, 10, 18]);
        let mut src_lq = base_lq.clone();
        src_lq.extend_from_slice(&[
            quat_from_axis_angle([0.0, 0.0, 1.0], 0.9),
            quat_from_axis_angle([1.0, 0.0, 0.0], 0.3),
            quat_from_axis_angle([0.0, 1.0, 0.0], -0.7),
            quat_from_axis_angle([0.0, 0.0, 1.0], 0.4),
        ]);
        let mut src_lp = base_lp.clone();
        src_lp.extend_from_slice(&[
            [0.12, -0.04, -0.05],
            [0.0, 0.0, -0.22],
            [0.0, 0.14, -0.02],
            [0.02, 0.03, -0.25],
        ]);
        let src_rest = fk_from_local_trs(&src_parents, &src_lq, &src_lp);
        let src_bind = SkeletonBindModel::build_with_part0(
            part0,
            src_parents.clone(),
            src_rest.iter().map(|t| t.quat).collect(),
            src_rest.iter().map(|t| t.pos).collect(),
            pal,
        );

        // Copy: swapped part order — 16..18 = Shirt (parent 10), 18..20 = Shorts (parent 1).
        let mut dst_parents = base_parents;
        dst_parents.extend_from_slice(&[10, 16, 1, 18]);
        let mut dst_lq = base_lq;
        dst_lq.extend_from_slice(&[
            quat_from_axis_angle([1.0, 0.0, 0.0], 0.25),
            quat_from_axis_angle([0.0, 1.0, 0.0], -0.15),
            quat_from_axis_angle([0.0, 0.0, 1.0], -0.35),
            quat_from_axis_angle([1.0, 0.0, 0.0], 0.10),
        ]);
        let mut dst_lp = base_lp;
        dst_lp.extend_from_slice(&[
            [0.0, 0.11, -0.03],
            [0.0, 0.02, -0.20],
            [0.08, 0.01, -0.04],
            [0.0, 0.0, -0.18],
        ]);
        let dst_rest = fk_from_local_trs(&dst_parents, &dst_lq, &dst_lp);
        let dst_bind = SkeletonBindModel::build_with_part0(
            part0,
            dst_parents.clone(),
            dst_rest.iter().map(|t| t.quat).collect(),
            dst_rest.iter().map(|t| t.pos).collect(),
            pal,
        );

        // 1) Without tags -> every clothing bone defaults to LIVE-relative reattach.
        let cmap_none = build_clothing_bone_map(&src_bind, &dst_bind, None, None);
        assert_eq!(cmap_none.copied_clothing_bones, 0);
        assert_eq!(cmap_none.rigid_clothing_bones, 4);
        assert_eq!(cmap_none.matched_parts, 0);

        // Animate source torso twist + jump; keep copy in its own live idle pose.
        let mut src_live_lq = src_lq.clone();
        let mut src_live_lp = src_lp.clone();
        src_live_lp[0] = [0.0, 0.0, 0.35];
        src_live_lq[1] = quat_from_axis_angle([0.0, 0.0, 1.0], 0.4);
        src_live_lq[10] = quat_from_axis_angle([0.0, 1.0, 0.0], 0.55);
        let src_live = fk_from_local_trs(&src_parents, &src_live_lq, &src_live_lp);
        let dst_live = dst_rest.clone();

        let src_valid = vec![true; src_live.len()];
        let mut frame = LocalPoseFrame::default();
        assert!(capture_exact_local_pose_for_dst_into(
            &src_bind,
            &dst_bind,
            Some(&cmap_none),
            &src_live,
            &src_valid,
            QUAT_IDENTITY,
            &mut frame,
        ));
        let applied = apply_exact_local_pose_pure(&dst_bind, &frame, &dst_live, 1.0);

        // Verify EVERY clothing bone (shirt 16..18 on Spine1=10, shorts 18..20 on Pelvis=1)
        // preserved its exact copy-side LIVE-relative transform under its overridden parent!
        for &(d, attach) in &[(16usize, 10usize), (17, 10), (18, 1), (19, 1)] {
            let delta_q = quat_mul(applied[attach].quat, quat_conj(dst_live[attach].quat));
            let want_q = quat_normalize(quat_mul(delta_q, dst_live[d].quat));
            let want_p = vec3_add(
                applied[attach].pos,
                quat_rot(delta_q, vec3_sub(dst_live[d].pos, dst_live[attach].pos)),
            );
            assert!(
                quat_angle_deg(applied[d].quat, want_q) < 0.05,
                "clothing bone {d} live-relative quat err"
            );
            assert!(
                vec3_dist(applied[d].pos, want_p) < 1e-4,
                "clothing bone {d} live-relative pos err"
            );
        }

        // 2) With mismatched parent tag chain (child tag matches, but parent tag differs) ->
        //    must STILL refuse LocalTrsCopy and fall back to LIVE-relative reattach!
        let mut src_tags = vec![0u32; 20];
        let mut dst_tags = vec![0u32; 20];
        src_tags[18] = 0x1001;
        src_tags[19] = 0x1002;
        dst_tags[16] = 0x9999; // different parent tag!
        dst_tags[17] = 0x1002; // same child tag, but broken parent tag chain!
        let cmap_bad_chain =
            build_clothing_bone_map(&src_bind, &dst_bind, Some(&src_tags), Some(&dst_tags));
        assert_eq!(cmap_bad_chain.copied_clothing_bones, 0);
        assert_eq!(cmap_bad_chain.dst_to_src[16], -1);
        assert_eq!(cmap_bad_chain.dst_to_src[17], -1);
    }

    #[test]
    fn live_clothing_rel_falls_back_to_bind_when_exploded_across_teleport() {
        // Build a simple 12-bone part0 + 1 clothing bone (12, attached to bone 2) skeleton.
        let part0 = 12usize;
        let parents = vec![-1i16, 0, 1, 2, 3, 2, 5, 2, 7, 1, 9, 1, 2];
        let rest_lq = vec![QUAT_IDENTITY; 13];
        let rest_lp: Vec<Vec3> = (0..13)
            .map(|i| match i {
                0 => [0.0, 0.0, 0.0],
                1 => [0.0, 0.0, 0.96],
                2 => [0.0, 0.0, 0.14],
                12 => [0.0, 0.12, -0.05], // bind clothing offset
                _ => [0.0, 0.0, 0.10],
            })
            .collect();
        let rest_obj = fk_from_local_trs(&parents, &rest_lq, &rest_lp);

        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;
        pal[2] = 2;
        let bind = SkeletonBindModel::build_with_part0(
            part0,
            parents,
            rest_obj.iter().map(|t| t.quat).collect(),
            rest_obj.iter().map(|t| t.pos).collect(),
            pal,
        );
        let cloth_entry = bind
            .full_topo_entries
            .iter()
            .find(|e| e.bone_idx == 12)
            .expect("clothing topo entry");
        assert!(cloth_entry.is_clothing);
        assert!(cloth_entry.has_valid_bind);

        // 1. Normal draped offset (~0.25 m <= MAX_LIVE_CLOTH_BONE_OFFSET_M): preserved verbatim.
        let drape_q = quat_from_axis_angle([1.0, 0.0, 0.0], 0.4);
        let drape_p = vec3_add(rest_obj[2].pos, [0.05, 0.22, -0.10]);
        let (got_q, got_v) = live_clothing_rel_or_bind(
            cloth_entry,
            rest_obj[2].quat,
            rest_obj[2].pos,
            drape_q,
            drape_p,
        );
        assert!(quat_angle_deg(got_q, drape_q) < 0.05);
        assert!(vec3_dist(got_v, [0.05, 0.22, -0.10]) < 1e-4);

        // 2. Stretched post-teleport offset (15 m away > MAX_LIVE_CLOTH_BONE_OFFSET_M):
        //    must fall back to bind-local offset so the coat never stretches across the map!
        let stretched_p = vec3_add(rest_obj[2].pos, [15.0, 0.0, -0.5]);
        let (fb_q, fb_v) = live_clothing_rel_or_bind(
            cloth_entry,
            rest_obj[2].quat,
            rest_obj[2].pos,
            drape_q,
            stretched_p,
        );
        assert!(quat_angle_deg(fb_q, cloth_entry.q_bind_local) < 0.05);
        assert!(vec3_dist(fb_v, cloth_entry.v_bind_local) < 1e-4);

        // 3. End-to-end pure applier (`apply_exact_local_pose_pure`): stretched copy clothing
        //    snaps back to bind-relative position under overridden parent rather than 15 m away.
        let mut stretched_live = rest_obj.clone();
        stretched_live[12].pos = stretched_p;
        let src_valid = vec![true; part0];
        let frame = capture_exact_local_pose(&bind, &rest_obj[..part0], &src_valid, QUAT_IDENTITY)
            .expect("capture exact");
        let applied = apply_exact_local_pose_pure(&bind, &frame, &stretched_live, 1.0);
        let dist_from_attach = vec3_dist(applied[12].pos, applied[2].pos);
        assert!(
            dist_from_attach < MAX_LIVE_CLOTH_BONE_OFFSET_M,
            "cloth bone remained stretched at {dist_from_attach:.2}m!"
        );
        assert!(vec3_dist(applied[12].pos, rest_obj[12].pos) < 1e-4);
    }
}
