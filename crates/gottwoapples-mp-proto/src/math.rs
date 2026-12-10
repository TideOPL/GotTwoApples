// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure shared math helpers for MP v3 clients:
//! - Speed-scaled position snap threshold: `max(6.0, speed * 0.3)`
//! - Projective velocity blending (Murphy's dead-reckoning blend) for smooth convergence
//!   without high-speed hopping
//! - Quaternion & heading interpolation utilities

/// Minimum snap distance in metres for stationary or slow entities.
pub const MIN_SNAP_THRESHOLD_M: f32 = 6.0;
/// Speed scaling factor (seconds of travel) for the snap threshold.
pub const SNAP_THRESHOLD_SPEED_FACTOR: f32 = 0.3;

/// Euclidean length of a 3D vector.
#[inline]
pub fn vec3_len(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// Euclidean distance between two 3D points.
#[inline]
pub fn vec3_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    vec3_len([b[0] - a[0], b[1] - a[1], b[2] - a[2]])
}

/// Computes the speed-scaled position snap threshold: `max(6.0, speed * 0.3)` metres.
///
/// When a remote entity's displayed position diverges from its authoritative target by more
/// than this distance, clients snap directly instead of blending. Scaling with speed prevents
/// fast cars and aircraft from falsely snapping under minor jitter.
///
/// Non-finite or negative speeds return [`MIN_SNAP_THRESHOLD_M`].
#[inline]
pub fn snap_threshold(speed_mps: f32) -> f32 {
    if !speed_mps.is_finite() || speed_mps <= 0.0 {
        MIN_SNAP_THRESHOLD_M
    } else {
        MIN_SNAP_THRESHOLD_M.max(speed_mps * SNAP_THRESHOLD_SPEED_FACTOR)
    }
}

/// Convenience wrapper over [`snap_threshold`] taking a 3D velocity vector (m/s).
#[inline]
pub fn snap_threshold_from_vel(vel: [f32; 3]) -> f32 {
    snap_threshold(vec3_len(vel))
}

/// Result of a projective velocity blend at a given elapsed time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlendedMotion {
    /// Blended world position `(x, y, z)`.
    pub pos: [f32; 3],
    /// Blended linear velocity `(vx, vy, vz)`.
    pub vel: [f32; 3],
}

/// Projective velocity blending (constant-velocity form) from a previously displayed motion
/// `(p0, v0)` to a newly received authoritative motion `(p1, v1)`.
///
/// At `elapsed_s = 0`, the result matches `(p0, v0)` (C0 and C1 continuous, no visual pop).
/// As `elapsed_s` progresses from `0` to `blend_duration_s`, the blended velocity interpolates
/// linearly from `v0` to `v1`, and the projected old position smoothly converges onto the
/// projected new trajectory `p1 + v1 * elapsed_s`. For `elapsed_s >= blend_duration_s`, it
/// continues dead reckoning cleanly along `(p1, v1)`.
///
/// If `blend_duration_s <= 0.0`, snaps immediately to the projected new trajectory at `elapsed_s`.
/// Negative `elapsed_s` is clamped to `0.0`.
pub fn projective_velocity_blend(
    p0: [f32; 3],
    v0: [f32; 3],
    p1: [f32; 3],
    v1: [f32; 3],
    elapsed_s: f32,
    blend_duration_s: f32,
) -> BlendedMotion {
    projective_velocity_blend_accel(p0, v0, p1, v1, [0.0; 3], elapsed_s, blend_duration_s)
}

/// Projective velocity blending with an explicit acceleration term `accel` (m/s²).
///
/// Formula (Murphy, *Believable Dead Reckoning for Networked Games*):
/// - `t_hat = clamp(elapsed_s / blend_duration_s, 0.0, 1.0)`
/// - `v_b   = v0 + (v1 - v0) * t_hat`
/// - `p_old = p0 + v_b * t + 0.5 * accel * t²`
/// - `p_new = p1 + v1  * t + 0.5 * accel * t²`
/// - `pos   = p_old + (p_new - p_old) * t_hat`
/// - `vel   = v_b + accel * t`
pub fn projective_velocity_blend_accel(
    p0: [f32; 3],
    v0: [f32; 3],
    p1: [f32; 3],
    v1: [f32; 3],
    accel: [f32; 3],
    elapsed_s: f32,
    blend_duration_s: f32,
) -> BlendedMotion {
    let t = if elapsed_s.is_finite() { elapsed_s.max(0.0) } else { 0.0 };
    let t_hat = if !blend_duration_s.is_finite() || blend_duration_s <= 0.0 {
        1.0
    } else {
        (t / blend_duration_s).clamp(0.0, 1.0)
    };
    let half_t2 = 0.5 * t * t;
    let mut pos = [0.0f32; 3];
    let mut vel = [0.0f32; 3];
    for i in 0..3 {
        let vb = v0[i] + (v1[i] - v0[i]) * t_hat;
        let p_old = p0[i] + vb * t + accel[i] * half_t2;
        let p_new = p1[i] + v1[i] * t + accel[i] * half_t2;
        pos[i] = p_old + (p_new - p_old) * t_hat;
        vel[i] = vb + accel[i] * t;
    }
    BlendedMotion { pos, vel }
}

/// Normalizes a quaternion `(x, y, z, w)`, returning identity `[0, 0, 0, 1]` on zero/non-finite input.
pub fn normalize_quat(q: [f32; 4]) -> [f32; 4] {
    let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if len.is_finite() && len > 0.0 {
        q.map(|v| v / len)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// Shortest-arc normalized linear interpolation between two quaternions `(x, y, z, w)`.
pub fn nlerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    let dot: f32 = (0..4).map(|i| a[i] * b[i]).sum();
    let sign = if dot < 0.0 { -1.0 } else { 1.0 };
    let q: [f32; 4] = core::array::from_fn(|i| a[i] + (b[i] * sign - a[i]) * t);
    normalize_quat(q)
}

/// Angular distance in degrees between two unit quaternions (in `[0.0, 180.0]`).
///
/// Uses the half-chord formula `4 * asin(||a - sign * b|| / 2)` to avoid `acos(1 - eps)`
/// precision loss near zero angle in `f32`.
pub fn quat_angle_deg(a: [f32; 4], b: [f32; 4]) -> f32 {
    let a = normalize_quat(a);
    let b = normalize_quat(b);
    let dot: f32 = (0..4).map(|i| a[i] * b[i]).sum();
    let sign = if dot < 0.0 { -1.0 } else { 1.0 };
    let diff_sq: f32 = (0..4).map(|i| (a[i] - b[i] * sign).powi(2)).sum();
    let half_chord = (0.5 * diff_sq.sqrt()).clamp(0.0, 1.0);
    (4.0 * half_chord.asin()).to_degrees()
}

/// Shortest-arc heading interpolation in degrees; output is wrapped into `[0.0, 360.0)`.
pub fn lerp_heading(a_deg: f32, b_deg: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let diff = ((b_deg - a_deg) % 360.0 + 540.0) % 360.0 - 180.0;
    (a_deg + diff * t).rem_euclid(360.0)
}

/// Shortest signed angular difference `b - a` in degrees within `[-180.0, 180.0)`.
pub fn heading_diff_deg(a_deg: f32, b_deg: f32) -> f32 {
    ((b_deg - a_deg) % 360.0 + 540.0) % 360.0 - 180.0
}

/// Unit quaternion representing a Z-up heading in degrees.
pub fn quat_from_heading(deg: f32) -> [f32; 4] {
    let half = deg.to_radians() * 0.5;
    [0.0, 0.0, half.sin(), half.cos()]
}

/// Heading in degrees (`[0.0, 360.0)`) extracted from a quaternion `(x, y, z, w)`.
pub fn heading_from_quat(q: [f32; 4]) -> f32 {
    let [x, y, z, w] = q;
    let yaw = (2.0 * (w * z + x * y)).atan2(1.0 - 2.0 * (y * y + z * z));
    yaw.to_degrees().rem_euclid(360.0)
}
