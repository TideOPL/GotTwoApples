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
    bone("SKEL_ROOT", None, true),            // 0
    bone("SKEL_Pelvis", Some(0), true),       // 1
    bone("SKEL_Spine_Root", Some(1), true),   // 2
    bone("SKEL_Spine0", Some(2), true),       // 3
    bone("SKEL_Spine1", Some(3), true),       // 4
    bone("SKEL_Spine2", Some(4), true),       // 5
    bone("SKEL_Spine3", Some(5), true),       // 6
    bone("SKEL_Spine4", Some(6), true),       // 7
    bone("SKEL_Spine5", Some(7), true),       // 8
    bone("SKEL_Spine6", Some(8), true),       // 9
    bone("SKEL_Neck0", Some(9), true),        // 10
    bone("SKEL_Head", Some(10), true),        // 11
    bone("SKEL_L_Clavicle", Some(8), true),   // 12
    bone("SKEL_L_UpperArm", Some(12), true),  // 13
    bone("SKEL_L_Forearm", Some(13), true),   // 14
    bone("SKEL_L_Hand", Some(14), true),      // 15
    bone("SKEL_R_Clavicle", Some(8), true),   // 16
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
    /// Raw parent-relative local rotations `q_local[k] = conj(q_obj[cp]) * q_obj[k]`,
    /// reconstructed as `q_obj_dst[k] = q_obj_dst[cp] * q_local[k]`.
    ///
    /// Default for cross-model / network retargeting: never depends on `invBindPose` axes and
    /// applies palette rotations cleanly on top of the receiver's own live local pose for
    /// unmapped twist, corrective, and clothing bones.
    #[default]
    DirectLocal,
    /// Rest-normalized deformation relative to each bone's `invBindPose` orientation:
    /// `D_obj[k] = q_obj[k] * conj(q_bind_obj[k])`, `D_rel[k] = conj(D_obj[cp]) * D_obj[k]`,
    /// reconstructed as `q_obj_dst[k] = (D_obj_dst[cp] * D_rel[k]) * q_bind_obj_dst[k]`.
    ///
    /// Opt-in behind `[debug] pose_rest_normalized = true` until validated against real dumps.
    RestNormalized,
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
    /// Bind-pose offset from real parent `p` expressed in parent `p`'s bind-local frame:
    /// `v_bind_local = quat_rot_inv(q_bind_obj[p], p_bind_obj[b] - p_bind_obj[p])`.
    pub v_bind_local: Vec3,
}

/// Cached bind geometry, canonical palette mapping, and topological propagation order for one
/// skeleton (`(skel, part0_bones, model_hash)`). Built once per spawn / model swap; clothing
/// sub-skeleton entries (`part0_bones..total_bones`) can be refreshed cheaply via
/// [`SkeletonBindModel::update_sub_skeleton`] without rebuilding `part0`.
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
    /// clamped `>= 0.4 m`. Used to scale `pelvis_delta` proportionally across models even when
    /// `CEntity` origin sits near pelvis height (`z ≈ 0.05 m` in GTA VI).
    pub pelvis_bind_z: f32,
    /// Neutral pelvis bind position in object space.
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
    /// (`part0_bones..total_bones`).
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
                (lf >= 0 && (lf as usize) < nb).then(|| p_bind_obj[lf as usize][2]),
                (rf >= 0 && (rf as usize) < nb).then(|| p_bind_obj[rf as usize][2]),
            ) {
                (Some(lz), Some(rz)) => p[2] - lz.min(rz),
                (Some(fz), None) | (None, Some(fz)) => p[2] - fz,
                (None, None) => p[2],
            };
            let z_scale = if leg_z.is_finite() && leg_z > 0.3 {
                leg_z
            } else {
                p[2].max(0.4)
            };
            (p, z_scale)
        } else {
            ([0.0, 0.0, 0.96], 0.96)
        };

        let mut model = Self {
            part0_bones: p0_nb,
            total_bones: nb,
            parents: parents[..nb].to_vec(),
            q_bind_obj: q_bind_obj[..nb].to_vec(),
            p_bind_obj: p_bind_obj[..nb].to_vec(),
            palette_bone_idx: clean_palette,
            root_bone_idx,
            pelvis_bone_idx,
            mapped_core_count,
            mapped_extra_count,
            pelvis_bind_z,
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
        let p0 = self.part0_bones;
        let max_sub = MAX_SKELETON_BONES.saturating_sub(p0);
        let sub_len = sub_parents.len().min(max_sub);
        let new_nb = p0 + sub_len;

        self.parents.truncate(p0);
        self.parents.extend_from_slice(&sub_parents[..sub_len]);
        self.q_bind_obj.resize(new_nb, QUAT_IDENTITY);
        self.p_bind_obj.resize(new_nb, [0.0; 3]);
        self.total_bones = new_nb;
        self.rebuild_topologies();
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
                // Propagate rigidly to all descendants of any mapped body bone (pelvis & above),
                // but do NOT drag unmapped IK siblings attached directly to SKEL_ROOT in canonical mode.
                if bone_to_palette[p as usize] >= 0 && p != root_b {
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
                let parent_entry = if p >= 0 && (p as usize) < nb {
                    bone_to_entry[p as usize]
                } else {
                    -1
                };
                let v_bind_local = if p >= 0 && (p as usize) < nb {
                    let pu = p as usize;
                    quat_rot_inv(
                        self.q_bind_obj[pu],
                        vec3_sub(self.p_bind_obj[b], self.p_bind_obj[pu]),
                    )
                } else {
                    self.p_bind_obj[b]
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

/// Captured full-`part0` local-space pose for exact 1:1 same-model mirroring.
///
/// Stores the source's parent-relative local rotation for EVERY bone in `0..part0_bones`
/// (not only the 51-bone palette) plus the root/pelvis translation delta, while leaving all
/// non-root/non-pelvis local translations to the copy's own skeleton.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalPoseFrame {
    pub part0_bones: usize,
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
    /// Parent-relative local rotation for every bone `0..part0_bones` (`tilt * q_obj[b]` for root
    /// bones, `conj(q_obj[p]) * q_obj[b]` for children).
    pub local_quats: Vec<Quat>,
    /// Bitset marking which `part0` bones (`0..MAX_PART0_BONES`) have a valid captured rotation.
    pub valid_bits: [u64; MAX_PART0_BONES / 64],
}

impl Default for LocalPoseFrame {
    fn default() -> Self {
        Self {
            part0_bones: 0,
            root_bone_idx: -1,
            pelvis_bone_idx: -1,
            root_pos: [0.0; 3],
            has_root_pos: false,
            pelvis_pos: [0.0; 3],
            pelvis_local_pos: [0.0; 3],
            has_pelvis_local_pos: false,
            local_quats: Vec::new(),
            valid_bits: [0u64; MAX_PART0_BONES / 64],
        }
    }
}

impl LocalPoseFrame {
    #[inline]
    pub fn is_valid(&self, bone_idx: usize) -> bool {
        bone_idx < self.part0_bones
            && bone_idx < self.local_quats.len()
            && bone_idx < MAX_PART0_BONES
            && (self.valid_bits[bone_idx >> 6] & (1u64 << (bone_idx & 63))) != 0
    }

    #[inline]
    pub fn set_valid(&mut self, bone_idx: usize) {
        if bone_idx < MAX_PART0_BONES {
            self.valid_bits[bone_idx >> 6] |= 1u64 << (bone_idx & 63);
        }
    }

    /// Copies contents into `dst` without reallocating `dst.local_quats` when capacity suffices.
    pub fn copy_into(&self, dst: &mut Self) {
        dst.part0_bones = self.part0_bones;
        dst.root_bone_idx = self.root_bone_idx;
        dst.pelvis_bone_idx = self.pelvis_bone_idx;
        dst.root_pos = self.root_pos;
        dst.has_root_pos = self.has_root_pos;
        dst.pelvis_pos = self.pelvis_pos;
        dst.pelvis_local_pos = self.pelvis_local_pos;
        dst.has_pelvis_local_pos = self.has_pelvis_local_pos;
        dst.valid_bits = self.valid_bits;
        dst.local_quats.clear();
        dst.local_quats.extend_from_slice(&self.local_quats);
    }
}

/// Captures a full-`part0` [`LocalPoseFrame`] into `out` (reusing its buffer with zero heap
/// allocations on steady-state frames). Returns `true` if at least 12 valid `part0` bones were
/// captured.
pub fn capture_exact_local_pose_into(
    src_bind: &SkeletonBindModel,
    src_obj_bones: &[BoneTransform],
    src_valid: &[bool],
    root_tilt: Quat,
    out: &mut LocalPoseFrame,
) -> bool {
    let p0 = src_bind
        .part0_bones
        .min(src_obj_bones.len())
        .min(src_valid.len())
        .min(src_bind.parents.len())
        .min(MAX_PART0_BONES);
    if p0 < 12 {
        return false;
    }

    let tilt = quat_normalize(root_tilt);
    out.part0_bones = p0;
    out.root_bone_idx = src_bind.root_bone_idx;
    out.pelvis_bone_idx = src_bind.pelvis_bone_idx;
    out.root_pos = [0.0; 3];
    out.has_root_pos = false;
    out.pelvis_pos = [0.0; 3];
    out.pelvis_local_pos = [0.0; 3];
    out.has_pelvis_local_pos = false;
    out.valid_bits = [0u64; MAX_PART0_BONES / 64];
    out.local_quats.clear();
    out.local_quats.resize(p0, QUAT_IDENTITY);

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
            out.local_quats[b] = quat_normalize(quat_mul(quat_conj(qp), qb));
            if b as i16 == src_bind.pelvis_bone_idx {
                out.pelvis_pos = quat_rot(tilt, src_obj_bones[b].pos);
                out.pelvis_local_pos =
                    quat_rot_inv(qp, vec3_sub(src_obj_bones[b].pos, src_obj_bones[pu].pos));
                out.has_pelvis_local_pos = true;
            }
        } else {
            out.local_quats[b] = quat_normalize(quat_mul(tilt, qb));
            if b as i16 == src_bind.root_bone_idx {
                out.root_pos = quat_rot(tilt, src_obj_bones[b].pos);
                out.has_root_pos = true;
            } else if b as i16 == src_bind.pelvis_bone_idx {
                out.pelvis_pos = quat_rot(tilt, src_obj_bones[b].pos);
                out.has_pelvis_local_pos = true;
            }
        }
        out.set_valid(b);
        valid_count += 1;
    }

    valid_count >= 12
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

/// Applies a [`LocalPoseFrame`] onto a same-model receiver's live object-space bone buffer
/// (`orig_bones`) using the verified RAGE FK convention:
/// - Writes source local rotations for every matched `part0` bone.
/// - Preserves the copy's own live local translations for every non-root/non-pelvis bone.
/// - Applies the source's root/pelvis position delta so jumps, crouches, climbs, and ragdolls
///   match 1:1.
/// - Propagates rigidly via FK to all unmapped and MetaPed clothing sub-skeleton bones
///   (`part0_bones..total_bones`).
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
                } else {
                    op
                };
                (q, p)
            }
        } else if has_parent {
            let pi = pe as usize;
            let copy_lq = quat_mul(quat_conj(orig_q[pi]), oq);
            let copy_lp = quat_rot_inv(orig_q[pi], vec3_sub(op, orig_pos[pi]));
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
    /// Sender's neutral pelvis bind height in metres (used to scale `pelvis_delta` proportionally).
    pub pelvis_bind_z: f32,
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
            mode: RetargetMode::DirectLocal,
            bone_mask: 0,
            pelvis_bind_z: 0.96,
            pelvis_delta: [0.0; 3],
            pelvis_root_quat: QUAT_IDENTITY,
            q_local: [QUAT_IDENTITY; PALETTE_LEN],
        }
    }
}

/// Captures a [`CanonicalPose`] from a sender's live object-space bone transforms (`obj_bones`)
/// and cached [`SkeletonBindModel`], folding any non-upright `CEntity` pitch/roll (`root_tilt`)
/// into the root orientation and pelvis offset.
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
        pelvis_delta: [0.0; 3],
        pelvis_root_quat: QUAT_IDENTITY,
        q_local: [QUAT_IDENTITY; PALETTE_LEN],
    };

    // Per-palette object-space rotation (or rest-normalized deformation D_obj) for parent lookup.
    let mut frame_obj = [QUAT_IDENTITY; PALETTE_LEN];
    let mut present = [false; PALETTE_LEN];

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
/// linear pelvis delta interpolation.
pub fn interpolate_canonical_pose(a: &CanonicalPose, b: &CanonicalPose, alpha: f32) -> CanonicalPose {
    let t = alpha.clamp(0.0, 1.0);
    let mut out = CanonicalPose {
        mode: b.mode,
        bone_mask: a.bone_mask & b.bone_mask,
        pelvis_bind_z: a.pelvis_bind_z + (b.pelvis_bind_z - a.pelvis_bind_z) * t,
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

/// Pre-computed canonical bone orientations & scaled pelvis position ready to publish into a
/// copy ped's lock-free triple buffer on `MainTick`.
#[derive(Clone, Debug)]
pub struct ReconstructedCanonical {
    /// Target object-space unit quaternion for each canonical bone `0..PALETTE_LEN`.
    pub q_obj: [Quat; PALETTE_LEN],
    /// Bit `k` is set when `q_obj[k]` is valid and should be applied to the receiver.
    pub valid_mask: u64,
    /// Height-scaled target object-space position for `SKEL_Pelvis`.
    pub pelvis_pos: Vec3,
}

impl Default for ReconstructedCanonical {
    fn default() -> Self {
        Self {
            q_obj: [QUAT_IDENTITY; PALETTE_LEN],
            valid_mask: 0,
            pelvis_pos: [0.0; 3],
        }
    }
}

/// Reconstructs target object-space rotations for all canonical bones on receiver `dst_bind`,
/// composing any intermediate missing canonical bones automatically and scaling `pelvis_delta`
/// by `dst_pelvis_bind_z / src_pelvis_bind_z`.
pub fn reconstruct_canonical_rotations(
    pose: &CanonicalPose,
    dst_bind: &SkeletonBindModel,
) -> ReconstructedCanonical {
    let mut out = ReconstructedCanonical::default();
    let height_ratio = (dst_bind.pelvis_bind_z / pose.pelvis_bind_z.max(0.4)).clamp(0.75, 1.35);
    out.pelvis_pos = vec3_add(
        dst_bind.pelvis_bind_pos,
        vec3_scale(pose.pelvis_delta, height_ratio),
    );

    // Virtual chain: holds `D_obj_virtual[k]` (RestNormalized) or `q_obj_virtual[k]` (DirectLocal)
    // for EVERY canonical bone k (even if k is missing on `dst_bind`), so missing intermediate
    // bones (e.g. `SKEL_Spine5`, `SKEL_Spine6` on a lighter NPC) compose cleanly into descendants!
    let mut virtual_chain = [QUAT_IDENTITY; PALETTE_LEN];
    let mut virtual_valid = [false; PALETTE_LEN];

    // Anchor root & pelvis.
    if (pose.bone_mask & (1u64 << PALETTE_IDX_ROOT)) != 0 {
        virtual_chain[PALETTE_IDX_ROOT] = pose.q_local[PALETTE_IDX_ROOT];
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
        // Only apply SKEL_ROOT if sender explicitly supplied it; normally SKEL_Pelvis anchors the body.
        if k == PALETTE_IDX_ROOT {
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
/// (`orig_bones`) using topological FK for mapped bones and rigid parent-relative propagation
/// for ALL unmapped twist/corrective/facial/MetaPed clothing sub-skeleton bones.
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
            let p = if entry.is_pelvis {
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
            let q_rel = quat_mul(quat_conj(orig_q[pi]), oq);
            let v_rel = quat_rot_inv(orig_q[pi], vec3_sub(op, orig_pos[pi]));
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
    fn default_retarget_mode_is_direct_local() {
        assert_eq!(RetargetMode::default(), RetargetMode::DirectLocal);
        assert_eq!(CanonicalPose::default().mode, RetargetMode::DirectLocal);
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
}
