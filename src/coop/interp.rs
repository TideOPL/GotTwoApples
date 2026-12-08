//! Drawing other players and cars smoothly from the server's snapshots (protocol v2).
//!
//! Every player and car gets a [`Track`]: a short buffer of its states, each stamped with the
//! server time of the snapshot that brought it. They are drawn a little in the past (about two
//! snapshot intervals, never less than [`MIN_DELAY_MS`]) so there is nearly always a state on
//! each side of the moment drawn:
//!
//! - positions follow a cubic (Hermite) curve through the two states around that moment, using
//!   each state's own velocity, so a car going round a bend is drawn round the bend rather than
//!   along the chord (a velocity that disagrees with the movement is ignored for that stretch);
//! - car rotations are blended with a spherical blend the short way round ([`slerp`]);
//! - when the states run out, the newest one is carried along its velocity for at most
//!   [`MAX_EXTRAPOLATE_MS`], then held;
//! - a jump no velocity explains (a teleport) is not swept through: the track restarts at the
//!   new place and says so ([`Sampled::snapped`]), so the caller puts the entity there at once.
//!
//! Nothing here touches the game, so it is all unit-tested (jitter, loss, reordering).

use std::collections::VecDeque;

use tides_coop_proto::client::lerp_heading;
use tides_coop_proto::{PlayerState, VehicleState};

/// Never draw closer to the present than this (ms): two snapshot intervals at 20 Hz.
pub const MIN_DELAY_MS: f64 = 100.0;
/// Never draw further in the past than this (ms), however bad the connection.
pub const MAX_DELAY_MS: f64 = 300.0;
/// How long the newest state is carried along its velocity when no newer one comes (ms).
pub const MAX_EXTRAPOLATE_MS: f64 = 250.0;
/// States kept per player or car (1.6 s at 20 Hz).
const HISTORY: usize = 32;
/// A gap between two states longer than this is drawn as a straight line.
const CURVE_MAX_GAP_MS: f64 = 1000.0;

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn len(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// Distance between two points (m).
pub fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    len(sub(a, b))
}

/// A state that can be drawn between two of its samples.
pub trait Motion: Clone {
    fn pos(&self) -> [f32; 3];
    fn vel(&self) -> [f32; 3];
    /// The state a fraction `t` of the way from `self` to `to`, placed at `pos` moving at `vel`
    /// (the caller works those out; this blends the rest: heading, rotation, ...).
    fn between(&self, to: &Self, t: f32, pos: [f32; 3], vel: [f32; 3]) -> Self;
    /// The same state at `pos` moving at `vel` (orientation held).
    fn moved(&self, pos: [f32; 3], vel: [f32; 3]) -> Self;
}

impl Motion for PlayerState {
    fn pos(&self) -> [f32; 3] {
        self.pos
    }

    fn vel(&self) -> [f32; 3] {
        self.vel
    }

    fn between(&self, to: &Self, t: f32, pos: [f32; 3], vel: [f32; 3]) -> Self {
        // Weapon, seat and the like switch at the nearer of the two states.
        let near = if t < 0.5 { self } else { to };
        Self { pos, vel, heading_deg: lerp_heading(self.heading_deg, to.heading_deg, t), ..*near }
    }

    fn moved(&self, pos: [f32; 3], vel: [f32; 3]) -> Self {
        Self { pos, vel, ..*self }
    }
}

impl Motion for VehicleState {
    fn pos(&self) -> [f32; 3] {
        self.pos
    }

    fn vel(&self) -> [f32; 3] {
        self.vel
    }

    fn between(&self, to: &Self, t: f32, pos: [f32; 3], vel: [f32; 3]) -> Self {
        let near = if t < 0.5 { self } else { to };
        let steering = (f32::from(self.steering) + (f32::from(to.steering) - f32::from(self.steering)) * t).round() as i8;
        Self { pos, vel, rot: slerp(self.rot, to.rot, t), steering, ..*near }
    }

    fn moved(&self, pos: [f32; 3], vel: [f32; 3]) -> Self {
        Self { pos, vel, ..*self }
    }
}

/// What to draw for one player or car this frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Sampled<T> {
    pub state: T,
    /// It jumped (a teleport, or first seen) since the last frame: put it there, don't move it.
    pub snapped: bool,
    /// Past the newest state: being carried along its velocity, or held.
    pub extrapolating: bool,
    /// The server time drawn (ms).
    pub at_ms: f64,
}

/// What [`Track::push`] did with a state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    Added,
    /// Restarted at this state: it is too far from the last one to have got there.
    Jumped,
    /// Not newer than the newest state: ignored.
    Old,
}

/// The states of one player or car, and how far in the past to draw it.
#[derive(Clone, Debug)]
pub struct Track<T> {
    hist: VecDeque<(f64, T)>,
    /// Average time between states (ms).
    interval_ms: f64,
    /// Average lateness of states against the estimated server clock when they arrived (ms).
    late_ms: f64,
    snap: bool,
    last_target: Option<f64>,
}

impl<T: Motion> Default for Track<T> {
    fn default() -> Self {
        Self { hist: VecDeque::with_capacity(HISTORY), interval_ms: 50.0, late_ms: 0.0, snap: true, last_target: None }
    }
}

/// Whether going from `a` to `b` in `dt_s` seconds needs a teleport: farther than twice the
/// distance their speeds cover, and never less than 10 m.
fn is_jump(a: [f32; 3], va: [f32; 3], b: [f32; 3], vb: [f32; 3], dt_s: f32) -> bool {
    let speed = ((len(va) + len(vb)) * 0.5).min(150.0);
    let limit = (speed * dt_s * 2.0 + 5.0).max(10.0);
    dist(a, b) > limit
}

/// Position and velocity a fraction `t` along a cubic through `p0` (velocity `v0`) and `p1`
/// (velocity `v1`), `dt_s` seconds apart.
pub fn hermite(p0: [f32; 3], v0: [f32; 3], p1: [f32; 3], v1: [f32; 3], dt_s: f32, t: f32) -> ([f32; 3], [f32; 3]) {
    let (t2, t3) = (t * t, t * t * t);
    let (h00, h10, h01, h11) = (2.0 * t3 - 3.0 * t2 + 1.0, t3 - 2.0 * t2 + t, -2.0 * t3 + 3.0 * t2, t3 - t2);
    let (d00, d10, d01, d11) = (6.0 * t2 - 6.0 * t, 3.0 * t2 - 4.0 * t + 1.0, -6.0 * t2 + 6.0 * t, 3.0 * t2 - 2.0 * t);
    let pos = std::array::from_fn(|i| h00 * p0[i] + h10 * dt_s * v0[i] + h01 * p1[i] + h11 * dt_s * v1[i]);
    let vel = std::array::from_fn(|i| (d00 * p0[i] + d10 * dt_s * v0[i] + d01 * p1[i] + d11 * dt_s * v1[i]) / dt_s);
    (pos, vel)
}

impl<T: Motion> Track<T> {
    /// Adds a state stamped `server_ms` (the snapshot's server time, unwrapped). `clock_now` is
    /// the estimated server time when it arrived, which tunes how far back to draw.
    pub fn push(&mut self, server_ms: f64, state: T, clock_now: Option<f64>) -> Pushed {
        let mut out = Pushed::Added;
        if let Some((last_ms, last)) = self.hist.back() {
            if server_ms <= *last_ms {
                return Pushed::Old;
            }
            let gap = server_ms - last_ms;
            if is_jump(last.pos(), last.vel(), state.pos(), state.vel(), (gap / 1000.0) as f32) {
                self.hist.clear();
                self.snap = true;
                out = Pushed::Jumped;
            } else if gap < 500.0 {
                self.interval_ms += (gap - self.interval_ms) * 0.1;
            }
        }
        if let Some(now) = clock_now {
            let late = (now - server_ms).clamp(0.0, 500.0);
            // Rises quickly, falls slowly: a burst of late packets is remembered for a while.
            let k = if late > self.late_ms { 0.25 } else { 0.02 };
            self.late_ms += (late - self.late_ms) * k;
        }
        if self.hist.len() == HISTORY {
            self.hist.pop_front();
        }
        self.hist.push_back((server_ms, state));
        out
    }

    /// How far in the past it is drawn (ms): about two state intervals, more on a jittery
    /// connection, between [`MIN_DELAY_MS`] and [`MAX_DELAY_MS`].
    pub fn delay_ms(&self) -> f64 {
        (2.0 * self.interval_ms).max(self.interval_ms + 2.0 * self.late_ms).clamp(MIN_DELAY_MS, MAX_DELAY_MS)
    }

    /// The newest state.
    pub fn latest(&self) -> Option<&T> {
        self.hist.back().map(|(_, s)| s)
    }

    /// The server time of the newest state.
    pub fn newest_ms(&self) -> Option<f64> {
        self.hist.back().map(|(t, _)| *t)
    }

    pub fn is_empty(&self) -> bool {
        self.hist.is_empty()
    }

    /// Where it would be drawn when the estimated server clock reads `clock_now`, without moving
    /// the track on (a copy about to be spawned goes where it is drawn, not where it will be).
    pub fn peek(&self, clock_now: f64) -> Option<T> {
        self.clone().sample(clock_now).map(|s| s.state)
    }

    /// What to draw when the estimated server clock reads `clock_now` (None before any state).
    pub fn sample(&mut self, clock_now: f64) -> Option<Sampled<T>> {
        let mut target = clock_now - self.delay_ms();
        // Never step back in time by a little (the delay or the clock estimate wobbling).
        if let Some(prev) = self.last_target
            && target < prev
            && prev - target < 500.0
        {
            target = prev;
        }
        self.last_target = Some(target);
        let (first_ms, first) = self.hist.front()?;
        let snapped = std::mem::take(&mut self.snap);
        if target <= *first_ms {
            return Some(Sampled { state: first.clone(), snapped, extrapolating: false, at_ms: target });
        }
        for i in (1..self.hist.len()).rev() {
            let (ta, a) = &self.hist[i - 1];
            let (tb, b) = &self.hist[i];
            if target < *ta || target > *tb {
                continue;
            }
            let gap = tb - ta;
            let t = ((target - ta) / gap.max(1e-3)) as f32;
            let dt_s = (gap / 1000.0) as f32;
            let (pos, vel) = if gap > CURVE_MAX_GAP_MS || dt_s < 1e-3 {
                let chord = sub(b.pos(), a.pos()).map(|d| d / dt_s.max(1e-3));
                (std::array::from_fn(|k| a.pos()[k] + (b.pos()[k] - a.pos()[k]) * t), chord)
            } else {
                // A velocity that does not fit the movement (a stale or noisy reading) is
                // replaced by the straight line between the two states.
                let chord = sub(b.pos(), a.pos()).map(|d| d / dt_s);
                let tol = 2.0 + 0.5 * len(chord);
                let tangent = |v: [f32; 3]| if len(sub(v, chord)) <= tol { v } else { chord };
                hermite(a.pos(), tangent(a.vel()), b.pos(), tangent(b.vel()), dt_s, t)
            };
            return Some(Sampled { state: a.between(b, t, pos, vel), snapped, extrapolating: false, at_ms: target });
        }
        let (last_ms, last) = self.hist.back()?;
        let ahead = target - last_ms;
        let (pos, vel) = if ahead <= MAX_EXTRAPOLATE_MS {
            let s = (ahead / 1000.0) as f32;
            (std::array::from_fn(|k| last.pos()[k] + last.vel()[k] * s), last.vel())
        } else {
            // Out of states for too long: hold it where the carrying stopped.
            let s = (MAX_EXTRAPOLATE_MS / 1000.0) as f32;
            (std::array::from_fn(|k| last.pos()[k] + last.vel()[k] * s), [0.0; 3])
        };
        Some(Sampled { state: last.moved(pos, vel), snapped, extrapolating: true, at_ms: target })
    }
}

/// Spherical blend of two rotations (x, y, z, w) the short way round: `q` and `-q` are the same
/// rotation, so one is flipped when they point apart, or the car would spin the long way.
pub fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let mut dot: f32 = (0..4).map(|i| a[i] * b[i]).sum();
    let mut b = b;
    if dot < 0.0 {
        dot = -dot;
        b = b.map(|v| -v);
    }
    let q: [f32; 4] = if dot > 0.9995 {
        std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
    } else {
        let theta = dot.clamp(-1.0, 1.0).acos();
        let s = theta.sin();
        let (wa, wb) = (((1.0 - t) * theta).sin() / s, (t * theta).sin() / s);
        std::array::from_fn(|i| a[i] * wa + b[i] * wb)
    };
    let n = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if n > 1e-6 { q.map(|v| v / n) } else { b }
}

/// The angle between two rotations (degrees, 0..=180).
pub fn quat_angle_deg(a: [f32; 4], b: [f32; 4]) -> f32 {
    let dot: f32 = (0..4).map(|i| a[i] * b[i]).sum::<f32>().abs().min(1.0);
    (2.0 * dot.acos()).to_degrees()
}

/// The rotation (x, y, z, w) of an entity whose local x, y and z axes point along `right`,
/// `fwd` and `up` in the world (the game's matrix rows). The axes are made square first.
pub fn quat_from_basis(right: [f32; 3], fwd: [f32; 3], up: [f32; 3]) -> [f32; 4] {
    let norm = |v: [f32; 3]| {
        let l = len(v);
        if l > 1e-6 { v.map(|x| x / l) } else { v }
    };
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let f = norm(fwd);
    let mut r = norm(cross(f, up));
    if len(r) < 0.5 {
        r = norm(right);
    }
    let u = cross(r, f);
    // Rotation matrix with columns r, f, u.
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
    let n = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if n > 1e-6 && n.is_finite() { q.map(|v| v / n) } else { [0.0, 0.0, 0.0, 1.0] }
}

/// The world directions of an entity's right, forward and up axes for a rotation (x, y, z, w).
pub fn basis_from_quat(q: [f32; 4]) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let n = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    let [x, y, z, w] = if n > 1e-6 { q.map(|v| v / n) } else { [0.0, 0.0, 0.0, 1.0] };
    let right = [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + w * z), 2.0 * (x * z - w * y)];
    let fwd = [2.0 * (x * y - w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + w * x)];
    let up = [2.0 * (x * z + w * y), 2.0 * (y * z - w * x), 1.0 - 2.0 * (x * x + y * y)];
    (right, fwd, up)
}

/// The heading (degrees, 0 = north, counter-clockwise, 0..360) of a forward axis, as the trainer
/// measures it everywhere else.
pub fn heading_of(fwd: [f32; 3]) -> f32 {
    (-fwd[0]).atan2(fwd[1]).to_degrees().rem_euclid(360.0)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use tides_coop_proto::client::{ServerClock, quat_from_heading};

    /// Deterministic numbers in 0..1.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    fn car_at(pos: [f32; 3], vel: [f32; 3], heading: f32) -> VehicleState {
        VehicleState { model: 7, pos, rot: quat_from_heading(heading), vel, ..VehicleState::default() }
    }

    /// A car going round a 40 m circle at 15 m/s, then (after 6 s) along a straight road.
    fn truth(t_ms: f64) -> VehicleState {
        let t = t_ms / 1000.0;
        let (r, w) = (40.0f64, 15.0f64 / 40.0);
        if t < 6.0 {
            let a = w * t;
            let pos = [(r * a.cos()) as f32, (r * a.sin()) as f32, 3.0];
            let vel = [(-r * w * a.sin()) as f32, (r * w * a.cos()) as f32, 0.0];
            car_at(pos, vel, heading_of([vel[0], vel[1], 0.0]))
        } else {
            let a = w * 6.0;
            let p0 = [r * a.cos(), r * a.sin()];
            let v = [-r * w * a.sin(), r * w * a.cos()];
            let s = t - 6.0;
            car_at([(p0[0] + v[0] * s) as f32, (p0[1] + v[1] * s) as f32, 3.0], [v[0] as f32, v[1] as f32, 0.0], heading_of([v[0] as f32, v[1] as f32, 0.0]))
        }
    }

    struct Run {
        max_err: f32,
        mean_err: f32,
        max_angle: f32,
        extrapolated_frames: usize,
        frames: usize,
    }

    /// Snapshots every 50 ms of server time carrying the true state, delivered after 40 ms plus
    /// up to `jitter_ms`, `loss` of them lost, `reorder` of them held back a further 70 ms (so
    /// they arrive after newer ones). The client draws a frame every 16 ms; the error is against
    /// the true path at the server time drawn.
    fn simulate(jitter_ms: f64, loss: f64, reorder: f64, seed: u64) -> Run {
        let mut rng = Rng(seed);
        let base = Instant::now();
        let mut deliveries: Vec<(f64, u32)> = Vec::new();
        for k in 0..200u32 {
            let server_ms = f64::from(k) * 50.0;
            if rng.next() < loss {
                continue;
            }
            let mut arrive = server_ms + 40.0 + rng.next() * jitter_ms;
            if rng.next() < reorder {
                arrive += 70.0;
            }
            deliveries.push((arrive, k));
        }
        deliveries.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut clock = ServerClock::new(base);
        let mut track: Track<VehicleState> = Track::default();
        let mut next = 0usize;
        let mut run = Run { max_err: 0.0, mean_err: 0.0, max_angle: 0.0, extrapolated_frames: 0, frames: 0 };
        let mut sum = 0.0f32;
        let mut frame_ms = 0.0f64;
        while frame_ms < 9_800.0 {
            while next < deliveries.len() && deliveries[next].0 <= frame_ms {
                let (arrive, k) = deliveries[next];
                let at = base + Duration::from_micros((arrive * 1000.0) as u64);
                let server_time = k * 50;
                clock.on_snapshot(server_time, at);
                let ms = clock.unwrap(server_time) as f64;
                let now = clock.now(at).map(|v| v as f64);
                track.push(ms, truth(ms), now);
                next += 1;
            }
            let at = base + Duration::from_micros((frame_ms * 1000.0) as u64);
            if let Some(now) = clock.now(at).map(|v| v as f64)
                && let Some(s) = track.sample(now)
                && now > 1_000.0
            {
                let want = truth(s.at_ms.max(0.0));
                let err = dist(s.state.pos, want.pos);
                run.max_err = run.max_err.max(err);
                run.max_angle = run.max_angle.max(quat_angle_deg(s.state.rot, want.rot));
                sum += err;
                run.frames += 1;
                if s.extrapolating {
                    run.extrapolated_frames += 1;
                }
            }
            frame_ms += 16.0;
        }
        run.mean_err = sum / run.frames.max(1) as f32;
        run
    }

    #[test]
    fn interpolation_follows_the_true_path_with_loss_and_jitter() {
        for seed in [1u64, 2, 3, 0xC0FFEE] {
            let r = simulate(30.0, 0.10, 0.0, seed);
            assert!(r.frames > 400, "frames {}", r.frames);
            assert!(r.mean_err < 0.05, "seed {seed}: mean error {} m", r.mean_err);
            assert!(r.max_err < 0.35, "seed {seed}: max error {} m", r.max_err);
            assert!(r.max_angle < 4.0, "seed {seed}: rotation off by {} degrees", r.max_angle);
            // The render delay keeps it between states nearly all the time.
            assert!(r.extrapolated_frames * 10 < r.frames, "seed {seed}: extrapolated {} of {}", r.extrapolated_frames, r.frames);
        }
    }

    #[test]
    fn interpolation_survives_reordered_snapshots() {
        for seed in [7u64, 8] {
            let r = simulate(30.0, 0.10, 0.15, seed);
            assert!(r.mean_err < 0.08, "seed {seed}: mean error {} m", r.mean_err);
            assert!(r.max_err < 0.6, "seed {seed}: max error {} m", r.max_err);
        }
    }

    #[test]
    fn older_or_repeated_states_are_ignored() {
        let mut t: Track<PlayerState> = Track::default();
        let at = |x: f32| PlayerState { pos: [x, 0.0, 0.0], vel: [1.0, 0.0, 0.0], ..PlayerState::default() };
        assert_eq!(t.push(100.0, at(0.1), None), Pushed::Added);
        assert_eq!(t.push(150.0, at(0.15), None), Pushed::Added);
        assert_eq!(t.push(150.0, at(9.0), None), Pushed::Old, "same time again");
        assert_eq!(t.push(120.0, at(9.0), None), Pushed::Old, "arrived late");
        assert_eq!(t.latest().unwrap().pos[0], 0.15);
    }

    #[test]
    fn a_teleport_snaps_instead_of_sweeping() {
        let mut t: Track<PlayerState> = Track::default();
        let at = |x: f32| PlayerState { pos: [x, 0.0, 0.0], vel: [1.5, 0.0, 0.0], ..PlayerState::default() };
        for i in 0..10 {
            t.push(f64::from(i) * 50.0, at(i as f32 * 0.075), None);
        }
        let first = t.sample(500.0).unwrap();
        assert!(first.snapped, "the first frame places it");
        assert!(!t.sample(510.0).unwrap().snapped);
        assert_eq!(t.push(500.0, at(800.0), None), Pushed::Jumped);
        let s = t.sample(520.0).unwrap();
        assert!(s.snapped);
        assert!((s.state.pos[0] - 800.0).abs() < 1.0, "drawn at the new place, not on the way: {:?}", s.state.pos);
        // A fast car moving its normal distance is not a jump.
        let mut c: Track<VehicleState> = Track::default();
        c.push(0.0, car_at([0.0; 3], [60.0, 0.0, 0.0], 270.0), None);
        assert_eq!(c.push(200.0, car_at([12.0, 0.0, 0.0], [60.0, 0.0, 0.0], 270.0), None), Pushed::Added);
    }

    #[test]
    fn extrapolation_stops_after_a_quarter_second() {
        let mut t: Track<PlayerState> = Track::default();
        let at = |x: f32| PlayerState { pos: [x, 0.0, 0.0], vel: [4.0, 0.0, 0.0], ..PlayerState::default() };
        t.push(0.0, at(0.0), None);
        t.push(50.0, at(0.2), None);
        let delay = t.delay_ms();
        let s = t.sample(50.0 + delay + 100.0).unwrap();
        assert!(s.extrapolating);
        assert!((s.state.pos[0] - 0.6).abs() < 0.01, "{:?}", s.state.pos);
        let s = t.sample(50.0 + delay + 2_000.0).unwrap();
        assert!((s.state.pos[0] - (0.2 + 4.0 * 0.25)).abs() < 0.01, "held after 250 ms: {:?}", s.state.pos);
        assert_eq!(s.state.vel, [0.0; 3]);
    }

    #[test]
    fn render_delay_is_two_intervals_never_under_100ms() {
        let mut t: Track<PlayerState> = Track::default();
        for i in 0..100 {
            t.push(f64::from(i) * 50.0, PlayerState::default(), Some(f64::from(i) * 50.0 + 5.0));
        }
        assert!((t.delay_ms() - 100.0).abs() < 1.0, "{}", t.delay_ms());
        let mut slow: Track<PlayerState> = Track::default();
        for i in 0..100 {
            slow.push(f64::from(i) * 100.0, PlayerState::default(), None);
        }
        assert!(slow.delay_ms() > 190.0, "{}", slow.delay_ms());
        let mut jittery: Track<PlayerState> = Track::default();
        for i in 0..100 {
            jittery.push(f64::from(i) * 50.0, PlayerState::default(), Some(f64::from(i) * 50.0 + 60.0));
        }
        assert!(jittery.delay_ms() > 150.0, "late packets push it back: {}", jittery.delay_ms());
        assert!(jittery.delay_ms() <= MAX_DELAY_MS);
    }

    #[test]
    fn quaternion_blend_takes_the_short_way() {
        let a = quat_from_heading(170.0);
        // 190 degrees written the other way: the two quaternions point apart.
        let b = quat_from_heading(-170.0);
        assert!((0..4).map(|i| a[i] * b[i]).sum::<f32>() < 0.0);
        let mid = slerp(a, b, 0.5);
        let (_, f, _) = basis_from_quat(mid);
        let h = heading_of(f);
        assert!((h - 180.0).abs() < 0.5, "half way from 170 to 190 is 180, got {h}");
        assert!(quat_angle_deg(a, mid) < 10.5);
        // The same with the other sign.
        let mid2 = slerp(a, quat_from_heading(190.0), 0.5);
        assert!((heading_of(basis_from_quat(mid2).1) - 180.0).abs() < 0.5);
        // Pitch is blended too, not only the heading.
        let pitch = |deg: f32| {
            let h = deg.to_radians() / 2.0;
            [h.sin(), 0.0, 0.0, h.cos()]
        };
        let m = slerp(pitch(0.0), pitch(30.0), 0.5);
        assert!((quat_angle_deg(m, pitch(15.0))) < 0.1);
    }

    #[test]
    fn basis_and_quaternion_round_trip() {
        for (h, p, r) in [(0.0f32, 0.0f32, 0.0f32), (90.0, 0.0, 0.0), (215.0, 12.0, -7.0), (359.0, -30.0, 40.0)] {
            let yaw = quat_from_heading(h);
            let (hp, hr) = (p.to_radians() / 2.0, r.to_radians() / 2.0);
            let pitch = [hp.sin(), 0.0, 0.0, hp.cos()];
            let roll = [0.0, hr.sin(), 0.0, hr.cos()];
            let mul = |a: [f32; 4], b: [f32; 4]| {
                let [ax, ay, az, aw] = a;
                let [bx, by, bz, bw] = b;
                [
                    aw * bx + ax * bw + ay * bz - az * by,
                    aw * by - ax * bz + ay * bw + az * bx,
                    aw * bz + ax * by - ay * bx + az * bw,
                    aw * bw - ax * bx - ay * by - az * bz,
                ]
            };
            let q = mul(mul(yaw, pitch), roll);
            let (rt, f, u) = basis_from_quat(q);
            let back = quat_from_basis(rt, f, u);
            assert!(quat_angle_deg(q, back) < 0.05, "{h} {p} {r}");
            if p == 0.0 && r == 0.0 {
                assert!((heading_of(f) - h).abs() < 0.05 || (heading_of(f) - h).abs() > 359.9, "heading {h} -> {}", heading_of(f));
                // The trainer's own convention: right = (cos h, sin h, 0), forward = (-sin h, cos h, 0).
                let (s, c) = h.to_radians().sin_cos();
                assert!(dist(rt, [c, s, 0.0]) < 1e-4 && dist(f, [-s, c, 0.0]) < 1e-4);
            }
        }
    }
}
