//! Pure quaternion, projective velocity blending, and speed-scaled threshold math
//! for remote vehicle & aircraft synchronization.
//!
//! Eliminates the high-speed hopping and airborne snapping bugs of v2 co-op
//! (`docs/research/mp2/s4-aircraft-anim-ai.md` Part A Rank 3):
//! - Speed-scaled snap threshold: `max(6.0 m, speed * 0.3 s)` (matches
//!   `gottwoapples-mp-proto::math::snap_threshold`).
//! - Speed-scaled velocity correction cap instead of v2's fixed 4 m/s ceiling.
//! - Murphy projective velocity blending with smooth convergence and zero overshoot.
//! - Exact angular-velocity quaternion integration and shortest-arc SLERP (full 3D
//!   for aircraft, yaw-gated for road vehicles driven by `carinput`).

use crate::vehicle::VehicleClass;

/// Minimum position snap threshold in metres for stationary or slow vehicles.
pub const MIN_SNAP_THRESHOLD_M: f32 = 6.0;
/// Speed multiplier (seconds of travel) for the position snap threshold.
pub const SNAP_THRESHOLD_SPEED_FACTOR: f32 = 0.3;

/// Maximum duration (seconds) a remote state is extrapolated forward from its
/// send timestamp before velocity is held at zero.
pub const MAX_EXTRAPOLATE_S: f32 = 0.25;

/// Deadband position error (metres) below which a `carinput`-driven road copy
/// is left to its own wheels and engine when velocity error is also small.
pub const INPUT_CORR_DEADBAND_M: f32 = 0.25;
/// Deadband velocity error (m/s) for `carinput`-driven road copies.
pub const INPUT_CORR_DEADBAND_MPS: f32 = 0.75;
/// Vertical pull damping factor for ground vehicles (leaves suspension natural).
pub const GROUND_Z_SCALE: f32 = 0.5;
/// Yaw error threshold (degrees) before nudging orientation of a `carinput`-driven
/// road vehicle (smaller heading errors are left to steering).
pub const ROAD_INPUT_YAW_FIX_DEG: f32 = 10.0;
/// Pitch/roll error threshold (degrees) before nudging orientation of a
/// `carinput`-driven road vehicle.
pub const ROAD_INPUT_TILT_FIX_DEG: f32 = 15.0;
/// Orientation error threshold (degrees) before slerping a kinematic ground/boat copy.
pub const KINEMATIC_ROT_FIX_DEG: f32 = 2.0;
/// Orientation error threshold (degrees) before slerping an aircraft copy (full 3D).
pub const AIRCRAFT_ROT_FIX_DEG: f32 = 0.25;
/// Ground-only warp distance threshold (metres): `bWarp = 1` is NEVER used for
/// airborne updates or routine snaps (`CPortalTracker` 64-slot ring overflow risk).
pub const GROUND_FAR_WARP_M: f32 = 100.0;

/// Below this target speed (m/s, ~22 km/h) road/bike copies use "low-speed ground" handling:
/// only heading is corrected (pitch/roll left to suspension), vertical velocity is left to
/// gravity unless far off, and pitch/roll angular velocity is not written. Gate 2: writing
/// the remote's tilt, vertical pull and full angular velocity every frame made slow cars hop.
pub const GROUND_LOW_SPEED_MPS: f32 = 6.0;
/// Vertical error (m) under which a low-speed ground copy's vertical velocity is untouched.
pub const GROUND_Z_DEADBAND_M: f32 = 1.0;
/// Tilt difference (deg) above which a low-speed ground copy gets a full (non yaw-only) fix.
pub const GROUND_TILT_FULL_FIX_DEG: f32 = 25.0;
/// Heading error (deg) under which a low-speed ground copy's heading is left alone.
pub const GROUND_LOW_SPEED_YAW_FIX_DEG: f32 = 3.0;
/// Standstill: target and copy slower than this (m/s) with small error -> no writes at all.
pub const GROUND_STANDSTILL_MPS: f32 = 0.5;
/// Standstill position error (m) under which a parked copy is left to rest on its wheels.
pub const GROUND_STANDSTILL_ERR_M: f32 = 0.6;

/// `cur` turned about world Z so its heading matches `target`, keeping `cur`'s pitch/roll.
pub fn yaw_only_target(cur: [f32; 4], target: [f32; 4]) -> [f32; 4] {
    let cur = normalize_quat(cur);
    let (_, cf, _) = basis_from_quat(cur);
    let (_, tf, _) = basis_from_quat(normalize_quat(target));
    let half = 0.5 * yaw_diff_deg(cf, tf).to_radians();
    let (s, c) = half.sin_cos();
    normalize_quat(quat_mul([0.0, 0.0, s, c], cur))
}

/// Angle (deg) between the up axes of two rotations (pitch/roll difference).
pub fn tilt_diff_deg(a: [f32; 4], b: [f32; 4]) -> f32 {
    let (_, _, ua) = basis_from_quat(normalize_quat(a));
    let (_, _, ub) = basis_from_quat(normalize_quat(b));
    let d = (ua[0] * ub[0] + ua[1] * ub[1] + ua[2] * ub[2]).clamp(-1.0, 1.0);
    d.acos().to_degrees()
}

// ---------------------------------------------------------------------------
// Basic 3D vector helpers
// ---------------------------------------------------------------------------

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

#[inline]
pub fn vec3_add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub fn vec3_sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn vec3_scale(v: [f32; 3], s: f32) -> [f32; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

#[inline]
pub fn vec3_cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub fn vec3_finite(v: [f32; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

// ---------------------------------------------------------------------------
// Quaternion & orientation helpers (`[x, y, z, w]`)
// ---------------------------------------------------------------------------

/// Identity unit quaternion `[0, 0, 0, 1]`.
pub const QUAT_IDENTITY: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Normalizes a quaternion `(x, y, z, w)`, returning [`QUAT_IDENTITY`] on zero
/// or non-finite input.
#[inline]
pub fn normalize_quat(q: [f32; 4]) -> [f32; 4] {
    if !q.iter().all(|v| v.is_finite()) {
        return QUAT_IDENTITY;
    }
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n > 1e-6 && n.is_finite() {
        [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
    } else {
        QUAT_IDENTITY
    }
}

/// Hamilton product `a * b` for quaternions `(x, y, z, w)`.
#[inline]
pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

/// Shortest-arc spherical linear interpolation between two unit quaternions
/// `(x, y, z, w)` at fraction `t` (clamped to `0.0..=1.0`).
pub fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let a = normalize_quat(a);
    let mut b = normalize_quat(b);
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    let mut dot: f32 = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if dot < 0.0 {
        dot = -dot;
        b = [-b[0], -b[1], -b[2], -b[3]];
    }
    let q = if dot > 0.9995 {
        [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
            a[3] + (b[3] - a[3]) * t,
        ]
    } else {
        let theta = dot.clamp(-1.0, 1.0).acos();
        let sin_theta = theta.sin();
        if sin_theta.abs() < 1e-6 {
            return b;
        }
        let wa = ((1.0 - t) * theta).sin() / sin_theta;
        let wb = (t * theta).sin() / sin_theta;
        [
            a[0] * wa + b[0] * wb,
            a[1] * wa + b[1] * wb,
            a[2] * wa + b[2] * wb,
            a[3] * wa + b[3] * wb,
        ]
    };
    normalize_quat(q)
}

/// Angular distance in degrees (`0.0..=180.0`) between two quaternions, using
/// the half-chord formula `4 * asin(||a - sign * b|| / 2)` for `f32` precision
/// near zero angle.
pub fn quat_angle_deg(a: [f32; 4], b: [f32; 4]) -> f32 {
    let a = normalize_quat(a);
    let b = normalize_quat(b);
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let sign = if dot < 0.0 { -1.0 } else { 1.0 };
    let diff_sq = (a[0] - b[0] * sign).powi(2)
        + (a[1] - b[1] * sign).powi(2)
        + (a[2] - b[2] * sign).powi(2)
        + (a[3] - b[3] * sign).powi(2);
    let half_chord = (0.5 * diff_sq.sqrt()).clamp(0.0, 1.0);
    (4.0 * half_chord.asin()).to_degrees()
}

/// Integrates a unit quaternion `rot` forward by a world-space angular velocity
/// vector `ang_vel` (rad/s) over `dt_s` seconds using the exact exponential map.
pub fn quat_integrate_ang_vel(rot: [f32; 4], ang_vel: [f32; 3], dt_s: f32) -> [f32; 4] {
    let rot = normalize_quat(rot);
    if !dt_s.is_finite() || dt_s == 0.0 || !vec3_finite(ang_vel) {
        return rot;
    }
    let omega = vec3_len(ang_vel);
    if omega < 1e-6 {
        return rot;
    }
    let half_angle = 0.5 * omega * dt_s;
    let (s, c) = half_angle.sin_cos();
    let inv = s / omega;
    let dq = [ang_vel[0] * inv, ang_vel[1] * inv, ang_vel[2] * inv, c];
    normalize_quat(quat_mul(dq, rot))
}

/// Converts orthonormal world basis vectors `(right, fwd, up)` (matching RAGE
/// `Mat34V` rows) into a unit quaternion `(x, y, z, w)`. Orthonormalizes input
/// axes first.
pub fn quat_from_basis(right: [f32; 3], fwd: [f32; 3], up: [f32; 3]) -> [f32; 4] {
    if !vec3_finite(right) || !vec3_finite(fwd) || !vec3_finite(up) {
        return QUAT_IDENTITY;
    }
    let norm = |v: [f32; 3]| {
        let l = vec3_len(v);
        if l > 1e-6 { vec3_scale(v, 1.0 / l) } else { v }
    };
    let f = norm(fwd);
    let mut r = norm(vec3_cross(f, up));
    if vec3_len(r) < 0.5 {
        r = norm(right);
    }
    if vec3_len(f) < 0.5 || vec3_len(r) < 0.5 {
        return QUAT_IDENTITY;
    }
    let u = norm(vec3_cross(r, f));

    let (m00, m01, m02) = (r[0], f[0], u[0]);
    let (m10, m11, m12) = (r[1], f[1], u[1]);
    let (m20, m21, m22) = (r[2], f[2], u[2]);
    let trace = m00 + m11 + m22;

    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s]
    };
    normalize_quat(q)
}

/// Converts a unit quaternion `(x, y, z, w)` into world basis vectors
/// `(right, forward, up)` matching RAGE `Mat34V`.
pub fn basis_from_quat(q: [f32; 4]) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let [x, y, z, w] = normalize_quat(q);
    let right = [
        1.0 - 2.0 * (y * y + z * z),
        2.0 * (x * y + w * z),
        2.0 * (x * z - w * y),
    ];
    let fwd = [
        2.0 * (x * y - w * z),
        1.0 - 2.0 * (x * x + z * z),
        2.0 * (y * z + w * x),
    ];
    let up = [
        2.0 * (x * z + w * y),
        2.0 * (y * z - w * x),
        1.0 - 2.0 * (x * x + y * y),
    ];
    (right, fwd, up)
}

/// Builds a unit quaternion for a Z-up RAGE heading in degrees (0 = +Y North,
/// CCW positive).
#[inline]
pub fn quat_from_heading_deg(deg: f32) -> [f32; 4] {
    if !deg.is_finite() {
        return QUAT_IDENTITY;
    }
    let half = deg.to_radians() * 0.5;
    [0.0, 0.0, half.sin(), half.cos()]
}

/// Extracts RAGE yaw heading in radians (`(-fwd.x).atan2(fwd.y)`) from a
/// quaternion, returning `fallback_rad` if degenerate or non-finite.
pub fn heading_rad_from_quat(rot: [f32; 4], fallback_rad: f32) -> f32 {
    let fb = if fallback_rad.is_finite() { fallback_rad } else { 0.0 };
    if !rot.iter().all(|v| v.is_finite()) {
        return fb;
    }
    let norm2 = rot[0] * rot[0] + rot[1] * rot[1] + rot[2] * rot[2] + rot[3] * rot[3];
    if norm2 < 1e-6 {
        return fb;
    }
    let (_, f, _) = basis_from_quat(rot);
    if f[0].hypot(f[1]) < 1e-4 {
        return fb;
    }
    (-f[0]).atan2(f[1])
}

/// Extracts RAGE yaw heading in degrees (`[0.0, 360.0)`) from a quaternion.
#[inline]
pub fn heading_deg_from_quat(rot: [f32; 4]) -> f32 {
    heading_rad_from_quat(rot, 0.0).to_degrees().rem_euclid(360.0)
}

/// Shortest signed yaw difference between two forward vectors in degrees
/// (`-180.0..=180.0`).
#[inline]
pub fn yaw_diff_deg(cur_fwd: [f32; 3], target_fwd: [f32; 3]) -> f32 {
    let h = cur_fwd[1].atan2(cur_fwd[0]).to_degrees();
    let t = target_fwd[1].atan2(target_fwd[0]).to_degrees();
    (t - h + 540.0).rem_euclid(360.0) - 180.0
}

// ---------------------------------------------------------------------------
// Speed-scaled thresholds & projective velocity blending
// ---------------------------------------------------------------------------

/// Speed-scaled position snap threshold: `max(6.0 m, speed * 0.3 s)`.
///
/// Prevents fast cars and aircraft from falsely teleporting under normal
/// network jitter while keeping slow/parked cars tight at `6.0 m`.
#[inline]
pub fn snap_threshold(speed_mps: f32) -> f32 {
    if !speed_mps.is_finite() || speed_mps <= 0.0 {
        MIN_SNAP_THRESHOLD_M
    } else {
        MIN_SNAP_THRESHOLD_M.max(speed_mps * SNAP_THRESHOLD_SPEED_FACTOR)
    }
}

/// Speed-scaled correction velocity cap (m/s).
///
/// Replaces v2's hard 4 m/s ceiling (which caused high-speed highway/supercar
/// copies to fall behind and repeatedly teleport).
///
/// - For road/bike copies driven by `carinput`: `(4.0 + speed * 0.30).clamp(4.0, 60.0)`
/// - For aircraft / kinematic copies: `(12.0 + speed * 0.40).clamp(12.0, 150.0)`
#[inline]
pub fn correction_cap_mps(speed_mps: f32, is_aircraft_or_kinematic: bool) -> f32 {
    let s = if speed_mps.is_finite() && speed_mps > 0.0 {
        speed_mps
    } else {
        0.0
    };
    if is_aircraft_or_kinematic {
        (12.0 + s * 0.40).clamp(12.0, 150.0)
    } else {
        (4.0 + s * 0.30).clamp(4.0, 60.0)
    }
}

/// Result of a pure projective velocity blend evaluation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlendedMotion {
    pub pos: [f32; 3],
    pub vel: [f32; 3],
}

/// Murphy projective velocity blending from `(p0, v0)` to `(p1, v1)` over
/// `elapsed_s` with horizon `blend_duration_s`.
///
/// Matches `gottwoapples-mp-proto::math::projective_velocity_blend`:
/// - `t_hat = clamp(elapsed_s / blend_duration_s, 0.0, 1.0)`
/// - `v_b   = v0 + (v1 - v0) * t_hat`
/// - `p_old = p0 + v_b * t`
/// - `p_new = p1 + v1  * t`
/// - `pos   = p_old + (p_new - p_old) * t_hat`
/// - `vel   = v_b`
pub fn projective_velocity_blend(
    p0: [f32; 3],
    v0: [f32; 3],
    p1: [f32; 3],
    v1: [f32; 3],
    elapsed_s: f32,
    blend_duration_s: f32,
) -> BlendedMotion {
    let t = if elapsed_s.is_finite() { elapsed_s.max(0.0) } else { 0.0 };
    let t_hat = if !blend_duration_s.is_finite() || blend_duration_s <= 0.0 {
        1.0
    } else {
        (t / blend_duration_s).clamp(0.0, 1.0)
    };
    let mut pos = [0.0f32; 3];
    let mut vel = [0.0f32; 3];
    for i in 0..3 {
        let vb = v0[i] + (v1[i] - v0[i]) * t_hat;
        let p_old = p0[i] + vb * t;
        let p_new = p1[i] + v1[i] * t;
        pos[i] = p_old + (p_new - p_old) * t_hat;
        vel[i] = vb;
    }
    BlendedMotion { pos, vel }
}

/// Projects an authoritative remote pose `(pos, rot, lin_vel, ang_vel)` forward
/// by `age_s` seconds (clamped to `[0.0, max_extrapolate_s]`).
///
/// Past `max_extrapolate_s`, position holds at the clamped extrapolation point
/// and linear/angular velocities drop to zero so a stalled connection never
/// launches a copy into the horizon.
pub fn project_remote_pose(
    pos: [f32; 3],
    rot: [f32; 4],
    lin_vel: [f32; 3],
    ang_vel: [f32; 3],
    age_s: f32,
    max_extrapolate_s: f32,
) -> ([f32; 3], [f32; 4], [f32; 3], [f32; 3]) {
    let max_ex = if max_extrapolate_s.is_finite() && max_extrapolate_s > 0.0 {
        max_extrapolate_s
    } else {
        0.0
    };
    let raw_age = if age_s.is_finite() { age_s.max(0.0) } else { 0.0 };
    let clamped_age = raw_age.min(max_ex);
    let timed_out = raw_age > max_ex;
    let proj_pos = vec3_add(pos, vec3_scale(lin_vel, clamped_age));
    let proj_rot = quat_integrate_ang_vel(rot, ang_vel, clamped_age);
    if timed_out {
        (proj_pos, proj_rot, [0.0; 3], [0.0; 3])
    } else {
        (proj_pos, proj_rot, lin_vel, ang_vel)
    }
}

/// Tuning parameters for per-frame projective velocity blending in [`compute_vehicle_blend`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlendConfig {
    /// Time horizon (seconds) over which position & velocity errors converge.
    /// Larger = softer convergence; smaller = tighter tracking. Default `0.20 s`.
    pub blend_horizon_s: f32,
    /// Maximum extrapolation time (seconds) beyond `send_timestamp_ms`. Default `0.25 s`.
    pub max_extrapolate_s: f32,
    /// Fraction of the velocity delta applied per frame when `carinput` drives
    /// the wheels (lets engine/wheels do most of the work). Default `0.35`.
    pub input_vel_blend: f32,
    /// Orientation SLERP time constant (seconds) for aircraft. Default `0.08 s`.
    pub aircraft_rot_horizon_s: f32,
    /// Orientation SLERP time constant (seconds) for kinematic ground/boat copies. Default `0.12 s`.
    pub kinematic_rot_horizon_s: f32,
}

impl Default for BlendConfig {
    fn default() -> Self {
        Self {
            blend_horizon_s: 0.20,
            max_extrapolate_s: MAX_EXTRAPOLATE_S,
            input_vel_blend: 0.35,
            aircraft_rot_horizon_s: 0.08,
            kinematic_rot_horizon_s: 0.12,
        }
    }
}

/// Concrete motion action computed by [`compute_vehicle_blend`] for one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MotionCommand {
    /// Within deadband (only emitted for `carinput`-driven road copies): leave
    /// physics entirely to wheels and engine.
    Hold { err_m: f32 },
    /// Apply smooth projective velocity (and optional orientation SLERP).
    Blend {
        /// Velocity `[vx, vy, vz]` to write via `SET_ENTITY_VELOCITY`.
        vel: [f32; 3],
        /// Optional slerped rotation quaternion to commit via `CEntity::SetMatrix`
        /// at the current position (`bWarp = 0`).
        rot: Option<[f32; 4]>,
        /// Optional angular velocity to write if engine native is available.
        ang_vel: Option<[f32; 3]>,
        /// Position error (metres) before this frame's correction.
        err_m: f32,
        /// Magnitude of velocity correction pull (m/s).
        pull_mps: f32,
    },
    /// Exceeded speed-scaled snap threshold or explicit jump: place directly at
    /// projected pose and match velocity.
    Snap {
        pos: [f32; 3],
        rot: [f32; 4],
        vel: [f32; 3],
        ang_vel: [f32; 3],
        /// `bWarp` flag for `CEntity::SetMatrix`: ALWAYS `false` for aircraft
        /// and routine snaps so `CPortalTracker` never overflows.
        warp: bool,
        err_m: f32,
    },
}

/// Pure per-frame projective velocity blending & orientation solver for any
/// vehicle class (road/bike with or without `carinput`, boat, heli, plane).
#[allow(clippy::too_many_arguments)]
pub fn compute_vehicle_blend(
    cfg: &BlendConfig,
    class: VehicleClass,
    using_driver_inputs: bool,
    cur_pos: [f32; 3],
    cur_rot: [f32; 4],
    cur_vel: [f32; 3],
    remote_pos: [f32; 3],
    remote_rot: [f32; 4],
    remote_lin_vel: [f32; 3],
    remote_ang_vel: [f32; 3],
    age_s: f32,
    dt_s: f32,
    forced_snap: bool,
) -> MotionCommand {
    let all_finite = vec3_finite(cur_pos)
        && vec3_finite(cur_vel)
        && vec3_finite(remote_pos)
        && vec3_finite(remote_lin_vel)
        && vec3_finite(remote_ang_vel)
        && cur_rot.iter().all(|v| v.is_finite())
        && remote_rot.iter().all(|v| v.is_finite());

    let (proj_pos, proj_rot, proj_vel, proj_ang_vel) = if all_finite {
        project_remote_pose(
            remote_pos,
            remote_rot,
            remote_lin_vel,
            remote_ang_vel,
            age_s,
            cfg.max_extrapolate_s,
        )
    } else {
        (
            if vec3_finite(remote_pos) { remote_pos } else { cur_pos },
            normalize_quat(remote_rot),
            if vec3_finite(remote_lin_vel) { remote_lin_vel } else { [0.0; 3] },
            [0.0; 3],
        )
    };

    let err = vec3_sub(proj_pos, cur_pos);
    let err_m = if all_finite { vec3_len(err) } else { f32::INFINITY };
    let target_speed = vec3_len(proj_vel);
    let snap_m = snap_threshold(target_speed);

    if forced_snap || !all_finite || err_m > snap_m {
        // S4 Rank 3: NEVER pass `bWarp = true` for aircraft or normal snaps.
        let warp = !class.is_aircraft() && err_m.is_finite() && err_m > GROUND_FAR_WARP_M;
        return MotionCommand::Snap {
            pos: proj_pos,
            rot: proj_rot,
            vel: proj_vel,
            ang_vel: proj_ang_vel,
            warp,
            err_m,
        };
    }

    let dt = if dt_s.is_finite() { dt_s.clamp(0.001, 0.25) } else { 1.0 / 60.0 };
    let horizon = cfg.blend_horizon_s.max(dt).max(0.05);

    // Low-speed ground handling (see GROUND_LOW_SPEED_MPS).
    let low_speed_ground = class.is_road_or_bike() && target_speed < GROUND_LOW_SPEED_MPS;
    let (low_rot_target, low_tilt, low_yaw_off) = if low_speed_ground {
        let cur_q = normalize_quat(cur_rot);
        let (_, cf, _) = basis_from_quat(cur_q);
        let (_, tf, _) = basis_from_quat(proj_rot);
        let tilt = tilt_diff_deg(cur_q, proj_rot);
        let target = if tilt > GROUND_TILT_FULL_FIX_DEG {
            proj_rot
        } else {
            yaw_only_target(cur_q, proj_rot)
        };
        (target, tilt, yaw_diff_deg(cf, tf).abs())
    } else {
        (proj_rot, 0.0, 0.0)
    };
    if low_speed_ground
        && target_speed < GROUND_STANDSTILL_MPS
        && vec3_len(cur_vel) < GROUND_STANDSTILL_MPS
        && err_m < GROUND_STANDSTILL_ERR_M
        && low_yaw_off < GROUND_LOW_SPEED_YAW_FIX_DEG
        && low_tilt <= GROUND_TILT_FULL_FIX_DEG
    {
        // Parked: let it rest on its suspension, no velocity/matrix writes.
        return MotionCommand::Hold { err_m };
    }

    // Critically damped / monotonic exponential convergence onto the projected
    // remote trajectory `(proj_pos, proj_vel)`:
    // - `alpha = 1 - exp(-dt / horizon)` -> exact gain `k = alpha / dt` so
    //   `e(t + dt) = e(t) * (1 - alpha)` with zero overshoot.
    // - In `carinput` blended-velocity mode (`v += blend_k * (v_want - v)`),
    //   capping `k <= blend_k / (4 * dt)` keeps the 2nd-order loop damping ratio
    //   `zeta = sqrt(blend_k / (4 * k * dt)) >= 1.0` (overdamped, zero overshoot).
    let is_air = class.is_aircraft();
    let z_scale = if is_air || class == VehicleClass::Boat {
        1.0
    } else {
        GROUND_Z_SCALE
    };
    let alpha = 1.0 - (-dt / horizon).exp();
    let mut gain = alpha / dt;
    let blend_k = cfg.input_vel_blend.clamp(0.05, 1.0);
    if using_driver_inputs && !is_air {
        // Exact discrete-time non-oscillating critical damping bound:
        // `k <= (1 - sqrt(1 - b))^2 / (b * dt)` guarantees real positive
        // eigenvalues and zero overshoot in the blended-velocity loop.
        let one_minus_sqrt = 1.0 - (1.0 - blend_k).max(0.0).sqrt();
        let crit_gain = if blend_k < 1.0 {
            (one_minus_sqrt * one_minus_sqrt) / (blend_k * dt)
        } else {
            1.0 / dt
        };
        gain = gain.min(crit_gain);
    }

    let mut pull = [err[0] * gain, err[1] * gain, err[2] * gain * z_scale];
    let cap = correction_cap_mps(target_speed, is_air || !using_driver_inputs);
    let pull_len = vec3_len(pull);
    if pull_len > cap && pull_len > 1e-6 {
        pull = vec3_scale(pull, cap / pull_len);
    }
    let mut want_vel = vec3_add(proj_vel, pull);
    if low_speed_ground && err[2].abs() < GROUND_Z_DEADBAND_M {
        // Leave vertical motion to gravity and suspension.
        want_vel[2] = cur_vel[2];
    }

    // Compute orientation SLERP target according to vehicle class & drive mode.
    let cur_q = normalize_quat(cur_rot);
    let angle_off = quat_angle_deg(cur_q, proj_rot);
    let next_rot = if low_speed_ground {
        if low_tilt > GROUND_TILT_FULL_FIX_DEG {
            Some(slerp(cur_q, proj_rot, 0.30))
        } else if low_yaw_off > GROUND_LOW_SPEED_YAW_FIX_DEG {
            let t = (dt / cfg.kinematic_rot_horizon_s.max(0.03)).clamp(0.10, 0.35);
            Some(slerp(cur_q, low_rot_target, t))
        } else {
            None
        }
    } else if is_air {
        // Aircraft ALWAYS get full 3D quaternion SLERP (pitch + roll + yaw).
        if angle_off > AIRCRAFT_ROT_FIX_DEG {
            let t = (dt / cfg.aircraft_rot_horizon_s.max(0.02)).clamp(0.15, 0.65);
            Some(slerp(cur_q, proj_rot, t))
        } else {
            None
        }
    } else if using_driver_inputs {
        // Road/Bike under carinput: leave small yaw errors to the wheels, only
        // nudge when yaw > 10° or pitch/roll tilt > 15°.
        let (_, cur_f, _) = basis_from_quat(cur_q);
        let (_, tgt_f, _) = basis_from_quat(proj_rot);
        let yaw_off = yaw_diff_deg(cur_f, tgt_f).abs();
        if yaw_off > ROAD_INPUT_YAW_FIX_DEG || angle_off > ROAD_INPUT_TILT_FIX_DEG {
            Some(slerp(cur_q, proj_rot, 0.30))
        } else {
            None
        }
    } else if angle_off > KINEMATIC_ROT_FIX_DEG {
        let t = if angle_off > 20.0 {
            0.50
        } else {
            (dt / cfg.kinematic_rot_horizon_s.max(0.03)).clamp(0.15, 0.45)
        };
        Some(slerp(cur_q, proj_rot, t))
    } else {
        None
    };

    if using_driver_inputs && !is_air {
        let vel_off = vec3_sub(want_vel, cur_vel);
        let vel_off_len = vec3_len(vel_off);
        let target_vel_off = vec3_len(vec3_sub(proj_vel, cur_vel));
        if err_m <= INPUT_CORR_DEADBAND_M
            && vel_off_len <= INPUT_CORR_DEADBAND_MPS
            && target_vel_off <= INPUT_CORR_DEADBAND_MPS
            && next_rot.is_none()
        {
            return MotionCommand::Hold { err_m };
        }
        let mut stepped_vel = vec3_add(cur_vel, vec3_scale(vel_off, blend_k));
        if low_speed_ground && err[2].abs() < GROUND_Z_DEADBAND_M {
            stepped_vel[2] = cur_vel[2];
        }
        return MotionCommand::Blend {
            vel: stepped_vel,
            rot: next_rot,
            ang_vel: None,
            err_m,
            pull_mps: vec3_len(pull),
        };
    }

    let ang_opt = if low_speed_ground {
        // Yaw rate only: pitch/roll belong to the copy's own suspension.
        (target_speed >= GROUND_STANDSTILL_MPS && proj_ang_vel[2].abs() > 1e-4)
            .then_some([0.0, 0.0, proj_ang_vel[2]])
    } else {
        (is_air || vec3_len(proj_ang_vel) > 1e-4).then_some(proj_ang_vel)
    };
    MotionCommand::Blend {
        vel: want_vel,
        rot: next_rot,
        ang_vel: ang_opt,
        err_m,
        pull_mps: vec3_len(pull),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kmh_to_mps(kmh: f32) -> f32 {
        kmh / 3.6
    }

    #[test]
    fn low_speed_ground_copy_is_left_on_its_suspension() {
        let cfg = BlendConfig::default();
        let level = quat_from_heading_deg(0.0);
        // Remote is pitched 8 degrees (going over a kerb) at 2 m/s; copy level, slight z error.
        let pitched = normalize_quat(quat_mul([0.0698, 0.0, 0.0, 0.9976], level));
        let cmd = compute_vehicle_blend(
            &cfg,
            VehicleClass::Road,
            false,
            [0.0, 0.0, 0.0],
            level,
            [0.0, 2.0, -0.3],
            [0.0, 0.2, 0.15],
            pitched,
            [0.0, 2.0, 0.4],
            [1.0, 0.0, 0.3],
            0.0,
            1.0 / 60.0,
            false,
        );
        match cmd {
            MotionCommand::Blend { vel, rot, ang_vel, .. } => {
                assert_eq!(vel[2], -0.3, "vertical velocity must be left to gravity");
                assert!(rot.is_none(), "no pitch fix for small tilt: {rot:?}");
                let w = ang_vel.expect("yaw rate");
                assert_eq!((w[0], w[1]), (0.0, 0.0));
                assert!((w[2] - 0.3).abs() < 1e-6);
            }
            other => panic!("expected Blend, got {other:?}"),
        }

        // Parked within tolerance: no writes at all.
        let parked = compute_vehicle_blend(
            &cfg,
            VehicleClass::Road,
            true,
            [0.0, 0.0, 0.0],
            level,
            [0.0, 0.0, 0.0],
            [0.3, 0.2, 0.1],
            pitched,
            [0.0, 0.0, 0.0],
            [0.2, 0.0, 0.0],
            0.0,
            1.0 / 60.0,
            false,
        );
        assert!(matches!(parked, MotionCommand::Hold { .. }), "{parked:?}");

        // Heading off by 30 degrees at low speed: yaw-only fix keeps the copy's pitch/roll.
        let turned = quat_from_heading_deg(30.0);
        let cmd = compute_vehicle_blend(
            &cfg,
            VehicleClass::Road,
            false,
            [0.0, 0.0, 0.0],
            level,
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0],
            normalize_quat(quat_mul([0.0698, 0.0, 0.0, 0.9976], turned)),
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0],
            0.0,
            1.0 / 60.0,
            false,
        );
        let MotionCommand::Blend { rot: Some(q), .. } = cmd else {
            panic!("expected heading fix, got {cmd:?}");
        };
        assert!(tilt_diff_deg(q, level) < 0.5, "pitch/roll must stay the copy's own");
        assert!(quat_angle_deg(q, level) > 1.0, "heading must move toward target");
    }

    #[test]
    fn snap_thresholds_at_0_50_100_200_300_kmh() {
        // 0 km/h -> 6.0 m floor
        assert!((snap_threshold(kmh_to_mps(0.0)) - 6.0).abs() < 1e-4);
        // 50 km/h (13.89 m/s * 0.3 = 4.17 m) -> 6.0 m floor
        assert!((snap_threshold(kmh_to_mps(50.0)) - 6.0).abs() < 1e-4);
        // 100 km/h (27.78 m/s * 0.3 = 8.333 m)
        let s100 = snap_threshold(kmh_to_mps(100.0));
        assert!((s100 - 100.0 / 3.6 * 0.3).abs() < 1e-3, "100 km/h snap = {s100}");
        // 200 km/h (55.56 m/s * 0.3 = 16.667 m)
        let s200 = snap_threshold(kmh_to_mps(200.0));
        assert!((s200 - 200.0 / 3.6 * 0.3).abs() < 1e-3, "200 km/h snap = {s200}");
        // 300 km/h (83.33 m/s * 0.3 = 25.0 m)
        let s300 = snap_threshold(kmh_to_mps(300.0));
        assert!((s300 - 25.0).abs() < 1e-3, "300 km/h snap = {s300}");
        // Non-finite / negative -> safe floor 6.0 m
        assert_eq!(snap_threshold(-50.0), 6.0);
        assert_eq!(snap_threshold(f32::NAN), 6.0);
        assert_eq!(snap_threshold(f32::INFINITY), 6.0);
    }

    #[test]
    fn correction_cap_scales_with_speed() {
        let slow_road = correction_cap_mps(0.0, false);
        let fast_road = correction_cap_mps(kmh_to_mps(200.0), false);
        let jet_air = correction_cap_mps(kmh_to_mps(300.0), true);
        assert!((slow_road - 4.0).abs() < 1e-4);
        assert!(fast_road > 18.0, "200 km/h road cap should exceed 4 m/s: {fast_road}");
        assert!(jet_air > fast_road && jet_air > 40.0, "jet cap = {jet_air}");
    }

    #[test]
    fn projective_blend_converges_without_overshoot_at_highway_speed() {
        let cfg = BlendConfig::default();
        let dt = 1.0 / 60.0;
        let v_true = [kmh_to_mps(200.0), 0.0, 0.0]; // ~55.56 m/s
        // Copy lags 4.0 m behind the remote car at 200 km/h (well under 16.67 m snap threshold).
        let mut copy_pos = [0.0, 0.0, 0.0];
        let mut copy_vel = [kmh_to_mps(180.0), 0.0, 0.0];
        let mut remote_pos = [4.0, 0.0, 0.0];

        let mut prev_err = remote_pos[0] - copy_pos[0];
        for frame in 0..120 {
            let cmd = compute_vehicle_blend(
                &cfg,
                VehicleClass::Road,
                false,
                copy_pos,
                QUAT_IDENTITY,
                copy_vel,
                remote_pos,
                QUAT_IDENTITY,
                v_true,
                [0.0; 3],
                0.0,
                dt,
                false,
            );
            match cmd {
                MotionCommand::Blend { vel, .. } => {
                    copy_vel = vel;
                    copy_pos = vec3_add(copy_pos, vec3_scale(copy_vel, dt));
                }
                other => panic!("unexpected {other:?} on frame {frame}"),
            }
            remote_pos = vec3_add(remote_pos, vec3_scale(v_true, dt));
            let err = remote_pos[0] - copy_pos[0];
            assert!(
                err >= -0.05,
                "frame {frame}: overshot remote car (err = {err} m)"
            );
            assert!(
                err <= prev_err + 1e-3,
                "frame {frame}: error grew ({prev_err} -> {err})"
            );
            prev_err = err;
        }
        assert!(
            prev_err.abs() < 0.05,
            "did not converge within 2 s: remaining err = {prev_err} m"
        );
    }

    #[test]
    fn carinput_blended_mode_converges_without_overshoot_at_highway_speed() {
        let cfg = BlendConfig::default();
        let dt = 1.0 / 60.0;
        let v_true = [kmh_to_mps(200.0), 0.0, 0.0];
        let mut copy_pos = [0.0, 0.0, 0.0];
        let mut copy_vel = v_true;
        let mut remote_pos = [5.0, 0.0, 0.0]; // 5 m behind at 200 km/h (under 16.67 m snap)
        let mut saw_hold = false;

        for frame in 0..180 {
            let cmd = compute_vehicle_blend(
                &cfg,
                VehicleClass::Road,
                true,
                copy_pos,
                QUAT_IDENTITY,
                copy_vel,
                remote_pos,
                QUAT_IDENTITY,
                v_true,
                [0.0; 3],
                0.0,
                dt,
                false,
            );
            match cmd {
                MotionCommand::Blend { vel, .. } => {
                    copy_vel = vel;
                }
                MotionCommand::Hold { .. } => {
                    saw_hold = true;
                    // Inside Hold deadband, the vehicle's own wheels/engine (driven by
                    // matched DriverInputs) naturally relax speed toward v_true.
                    copy_vel = vec3_add(copy_vel, vec3_scale(vec3_sub(v_true, copy_vel), 0.25));
                }
                MotionCommand::Snap { .. } => panic!("unexpected snap on frame {frame}"),
            }
            copy_pos = vec3_add(copy_pos, vec3_scale(copy_vel, dt));
            remote_pos = vec3_add(remote_pos, vec3_scale(v_true, dt));
            let err = remote_pos[0] - copy_pos[0];
            assert!(
                err >= -0.05,
                "carinput frame {frame}: overshot remote car (err = {err} m)"
            );
        }
        let final_err = (remote_pos[0] - copy_pos[0]).abs();
        assert!(final_err < 0.30, "carinput did not converge: err = {final_err} m");
        assert!(saw_hold, "carinput should enter Hold deadband once converged");
    }

    #[test]
    fn murphy_projective_velocity_blend_is_continuous_and_converges() {
        let p0 = [0.0, 0.0, 0.0];
        let v0 = [20.0, 0.0, 0.0];
        let p1 = [3.0, 0.0, 0.0];
        let v1 = [30.0, 0.0, 0.0];
        let horizon = 0.25;

        // t = 0: exact C0/C1 continuity with old state
        let b0 = projective_velocity_blend(p0, v0, p1, v1, 0.0, horizon);
        assert_eq!(b0.pos, p0);
        assert_eq!(b0.vel, v0);

        // t = horizon: lands exactly on projected new trajectory
        let b1 = projective_velocity_blend(p0, v0, p1, v1, horizon, horizon);
        assert!((b1.pos[0] - (p1[0] + v1[0] * horizon)).abs() < 1e-4);
        assert!((b1.vel[0] - v1[0]).abs() < 1e-4);

        // Monotonic progress towards new trajectory (zero overshoot)
        for step in 0..=20 {
            let t = horizon * (step as f32 / 20.0);
            let b = projective_velocity_blend(p0, v0, p1, v1, t, horizon);
            let target_x = p1[0] + v1[0] * t;
            assert!(b.pos[0] <= target_x + 1e-4, "overshot at t={t}: {} > {target_x}", b.pos[0]);
        }
    }

    #[test]
    fn aircraft_blend_tracks_3d_pitch_roll_yaw_and_never_sets_bwarp() {
        let cfg = BlendConfig::default();
        let dt = 1.0 / 60.0;
        // Steep bank + climb at 300 km/h
        let pitch = [0.25f32.sin(), 0.0, 0.0, 0.25f32.cos()];
        let roll = [0.0, 0.40f32.sin(), 0.0, 0.40f32.cos()];
        let target_rot = normalize_quat(quat_mul(pitch, roll));
        let vel = [0.0, kmh_to_mps(300.0), 20.0];

        // 1. Within 25 m snap threshold -> smooth 3D blend with Z pull = 1.0 and 3D SLERP
        let cmd = compute_vehicle_blend(
            &cfg,
            VehicleClass::Plane,
            false,
            [0.0, 0.0, 500.0],
            QUAT_IDENTITY,
            [0.0, kmh_to_mps(290.0), 15.0],
            [0.0, 5.0, 504.0],
            target_rot,
            vel,
            [0.1, 0.2, 0.05],
            0.03,
            dt,
            false,
        );
        match cmd {
            MotionCommand::Blend { vel: v, rot, ang_vel, .. } => {
                assert!(v[2] > vel[2], "aircraft must pull full Z error: {v:?}");
                let r = rot.expect("aircraft must SLERP 3D orientation");
                assert!(quat_angle_deg(r, target_rot) < quat_angle_deg(QUAT_IDENTITY, target_rot));
                assert!(ang_vel.is_some());
            }
            other => panic!("expected Blend for plane within 25 m snap, got {other:?}"),
        }

        // 2. Far jump (200 m) on aircraft -> Snap with warp == false (CPortalTracker safety!)
        let snap = compute_vehicle_blend(
            &cfg,
            VehicleClass::Plane,
            false,
            [0.0, 0.0, 500.0],
            QUAT_IDENTITY,
            vel,
            [200.0, 0.0, 600.0],
            target_rot,
            vel,
            [0.0; 3],
            0.0,
            dt,
            false,
        );
        match snap {
            MotionCommand::Snap { warp, .. } => {
                assert!(!warp, "aircraft snap must NEVER pass bWarp=1");
            }
            other => panic!("expected Snap, got {other:?}"),
        }
    }

    #[test]
    fn quaternion_helpers_round_trip_slerp_and_ang_vel() {
        // Basis <-> quaternion round trip across full 3D orientations
        for (h, p, r) in [
            (0.0f32, 0.0f32, 0.0f32),
            (90.0, 0.0, 0.0),
            (215.0, 18.0, -25.0),
            (359.0, -35.0, 45.0),
        ] {
            let qy = quat_from_heading_deg(h);
            let qp = [(p.to_radians() * 0.5).sin(), 0.0, 0.0, (p.to_radians() * 0.5).cos()];
            let qr = [0.0, (r.to_radians() * 0.5).sin(), 0.0, (r.to_radians() * 0.5).cos()];
            let q = normalize_quat(quat_mul(quat_mul(qy, qp), qr));
            let (rt, fw, up) = basis_from_quat(q);
            let back = quat_from_basis(rt, fw, up);
            assert!(
                quat_angle_deg(q, back) < 0.05,
                "round-trip error for ({h},{p},{r}): {}",
                quat_angle_deg(q, back)
            );
        }

        // Shortest-arc SLERP across the antipodal boundary (170° -> -170° goes through 180°)
        let a = quat_from_heading_deg(170.0);
        let b = quat_from_heading_deg(-170.0);
        let mid = slerp(a, b, 0.5);
        let h_mid = heading_deg_from_quat(mid);
        assert!((h_mid - 180.0).abs() < 0.5, "expected 180°, got {h_mid}");

        // Angular velocity integration: 90°/s around +Z for 1 s = 90° CCW heading
        let q90 = quat_integrate_ang_vel(QUAT_IDENTITY, [0.0, 0.0, core::f32::consts::FRAC_PI_2], 1.0);
        let h90 = heading_deg_from_quat(q90);
        assert!((h90 - 90.0).abs() < 0.1, "expected 90°, got {h90}");
    }
}
