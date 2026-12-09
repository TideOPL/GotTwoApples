// SPDX-License-Identifier: GPL-3.0-or-later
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
//! Players can instead be drawn where they are **now** ([`Track::dead_reckon`], "dead
//! reckoning", what LeonidaMenu's ViceOnline does: docs/research/leonida/NOTES.md, proposal 3):
//! their newest state carried along its velocity by its age, at most [`MAX_PREDICT_MS`], then
//! held. When a newer state shows the prediction was off, the difference is blended out over
//! about [`BLEND_MS`] instead of jumping (a difference over [`SNAP_ERROR_M`] is snapped). Cars
//! and traffic keep the interpolation above; a car copy driven by its driver's controls is pulled
//! towards [`Track::now_target`] instead (the newest state carried to the copy's own timeline).
//!
//! Nothing here touches the game, so it is all unit-tested (jitter, loss, reordering).

use std::collections::VecDeque;

use gottwoapples_coop_proto::client::lerp_heading;
use gottwoapples_coop_proto::{PlayerState, VehicleState};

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
/// Dead reckoning: the most a player's newest state is carried forward (ms); past it, it is held.
pub const MAX_PREDICT_MS: f64 = 250.0;
/// Dead reckoning: the time constant (ms) of the blend that takes out a prediction error (what is
/// left shrinks to about a third every this many ms).
pub const BLEND_MS: f64 = 120.0;
/// Dead reckoning: a prediction error farther than this (m) is not blended but snapped.
pub const SNAP_ERROR_M: f32 = 5.0;

/// How [`Track::dead_reckon_with`] carries players forward.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prediction {
    /// The most the newest state is carried forward (ms); past it, it is held there.
    pub max_ms: f64,
    /// Time constant (ms) of the blend that takes out a prediction error; 0 = put right at once.
    pub blend_ms: f64,
    /// A prediction error farther than this (m) is snapped instead of blended.
    pub snap_m: f32,
}

impl Default for Prediction {
    fn default() -> Self {
        Self { max_ms: MAX_PREDICT_MS, blend_ms: BLEND_MS, snap_m: SNAP_ERROR_M }
    }
}

/// What dead reckoning keeps from frame to frame: the state the prediction starts from (with its
/// server time), the prediction error still being blended out, and the last frame's time.
#[derive(Clone, Debug)]
struct Reckoning<T> {
    base: Option<(f64, T)>,
    offset: [f32; 3],
    heading_offset: f32,
    last_now: Option<f64>,
}

impl<T> Default for Reckoning<T> {
    fn default() -> Self {
        Self { base: None, offset: [0.0; 3], heading_offset: 0.0, last_now: None }
    }
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn len(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

/// The short way from heading `from` to heading `to` (degrees, -180..180).
fn heading_diff(from: f32, to: f32) -> f32 {
    ((to - from) % 360.0 + 540.0) % 360.0 - 180.0
}

/// `s`, stamped `base_ms`, carried along its velocity to `now` (at most `max_ms`): position,
/// velocity (zero once held) and how far it was carried (ms).
fn carry<T: Motion>(base_ms: f64, s: &T, now: f64, max_ms: f64) -> ([f32; 3], [f32; 3], f64) {
    let age = (now - base_ms).max(0.0);
    let max_ms = max_ms.max(0.0);
    let (ms, vel) = if age <= max_ms { (age, s.vel()) } else { (max_ms, [0.0; 3]) };
    let (p, v, k) = (s.pos(), s.vel(), (ms / 1000.0) as f32);
    ([p[0] + v[0] * k, p[1] + v[1] * k, p[2] + v[2] * k], vel, ms)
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
    /// Dead reckoning ([`Track::dead_reckon`]), reset whenever it is drawn in the past instead.
    reckon: Reckoning<T>,
    /// What was drawn last, either way (switching to dead reckoning starts from it, not a jump).
    last_drawn: Option<T>,
}

impl<T: Motion> Default for Track<T> {
    fn default() -> Self {
        Self {
            hist: VecDeque::with_capacity(HISTORY),
            interval_ms: 50.0,
            late_ms: 0.0,
            snap: true,
            last_target: None,
            reckon: Reckoning::default(),
            last_drawn: None,
        }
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

    /// Where a copy driven by the controls that came with the newest state should be when the
    /// estimated server clock reads `clock_now` (coop::cars: car copies driven by their driver's
    /// controls). Those controls are about one trip old, not the ~100 ms in the past
    /// [`Track::sample`] draws, so the target is the newest state carried along its velocity by
    /// the time since it arrived here: `clock_now` less its server time less the usual lateness of
    /// states (how long after their server time they reach here, by the estimated clock), at most
    /// `max_ms`, then held (velocity zero). Rotation and the rest as the newest state has them.
    /// Does not move the track on.
    pub fn now_target(&self, clock_now: f64, max_ms: f64) -> Option<T> {
        let (t, s) = self.hist.back()?;
        let since = (clock_now - t - self.late_ms).max(0.0);
        let (pos, vel, _) = carry(*t, s, t + since, max_ms);
        Some(s.moved(pos, vel))
    }

    /// Where it would be drawn when the estimated server clock reads `clock_now`, without moving
    /// the track on (a copy about to be spawned goes where it is drawn, not where it will be).
    pub fn peek(&self, clock_now: f64) -> Option<T> {
        self.clone().sample(clock_now).map(|s| s.state)
    }

    /// What to draw when the estimated server clock reads `clock_now` (None before any state).
    pub fn sample(&mut self, clock_now: f64) -> Option<Sampled<T>> {
        self.reckon = Reckoning::default();
        let s = self.sample_past(clock_now)?;
        self.last_drawn = Some(s.state.clone());
        Some(s)
    }

    fn sample_past(&mut self, clock_now: f64) -> Option<Sampled<T>> {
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

impl Track<PlayerState> {
    /// Where a player is **now**, with the default [`Prediction`]: see [`Track::dead_reckon_with`].
    pub fn dead_reckon(&mut self, now: f64) -> Option<Sampled<PlayerState>> {
        self.dead_reckon_with(now, &Prediction::default())
    }

    /// Where a player is at server time `now` (the estimated server clock, plus however much of
    /// the trip to here the caller wants to make up for): their newest state carried along its
    /// velocity by its age, at most `p.max_ms` (then held, velocity zero). Players only: cars and
    /// traffic are drawn in the past with [`Track::sample`].
    ///
    /// When a newer state arrives, the difference between what was being drawn and what the newer
    /// state says is kept as an offset and shrunk every frame (`p.blend_ms`), position and
    /// heading, so a prediction error is blended out instead of jumped. A teleport (see
    /// [`Track::push`]), the first frame, or an error over `p.snap_m` is snapped
    /// ([`Sampled::snapped`]). Switching here from [`Track::sample`] starts from what it drew last.
    pub fn dead_reckon_with(&mut self, now: f64, p: &Prediction) -> Option<Sampled<PlayerState>> {
        let (newest_ms, newest) = self.hist.back().map(|(t, s)| (*t, *s))?;
        let mut snapped = std::mem::take(&mut self.snap);
        self.last_target = None;
        let r = &mut self.reckon;
        // Never step back in time by a little (the clock estimate or the lead wobbling).
        let now = match r.last_now {
            Some(last) if now < last && last - now < 500.0 => last,
            _ => now,
        };
        let dt = r.last_now.map_or(0.0, |last| (now - last).max(0.0));
        r.last_now = Some(now);
        let keep = if p.blend_ms > 0.0 { (-dt / p.blend_ms).exp() as f32 } else { 0.0 };
        r.offset = r.offset.map(|v| v * keep);
        r.heading_offset *= keep;
        let (pos, vel, carried) = carry(newest_ms, &newest, now, p.max_ms);
        if r.base.is_none_or(|(t, _)| t != newest_ms) {
            // A newer state: what was being drawn (the state before, carried on to now, with
            // what was left of its own error; or the last frame drawn in the past) against what
            // the newer one says. That difference is the error to blend out.
            let before = match &r.base {
                Some((t, b)) => Some((add(carry(*t, b, now, p.max_ms).0, r.offset), b.heading_deg + r.heading_offset)),
                None => self.last_drawn.map(|d| (d.pos, d.heading_deg)),
            };
            (r.offset, r.heading_offset) = match before {
                Some((bp, bh)) if !snapped && p.blend_ms > 0.0 => (sub(bp, pos), heading_diff(newest.heading_deg, bh)),
                _ => ([0.0; 3], 0.0),
            };
            r.base = Some((newest_ms, newest));
        }
        if len(r.offset) > p.snap_m {
            snapped = true;
        }
        if snapped {
            r.offset = [0.0; 3];
            r.heading_offset = 0.0;
        }
        let heading_deg = (newest.heading_deg + r.heading_offset).rem_euclid(360.0);
        let state = PlayerState { pos: add(pos, r.offset), vel, heading_deg, ..newest };
        self.last_drawn = Some(state);
        Some(Sampled { state, snapped, extrapolating: carried > 0.0, at_ms: newest_ms + carried })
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
    use gottwoapples_coop_proto::client::{ServerClock, quat_from_heading};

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
    fn now_target_carries_the_newest_car_state_by_the_time_since_it_arrived() {
        let mut t: Track<VehicleState> = Track::default();
        assert!(t.now_target(0.0, 500.0).is_none());
        // A car at 20 m/s, a state every 50 ms, each arriving 30 ms after its server time.
        for i in 0..20 {
            let ms = f64::from(i) * 50.0;
            t.push(ms, car_at([(ms / 50.0) as f32, 0.0, 0.0], [20.0, 0.0, 0.0], 270.0), Some(ms + 30.0));
        }
        let late = t.late_ms;
        assert!((late - 30.0).abs() < 1.0, "{late}");
        // 50 ms after the newest state's server time, it has been here 50 - 30 = 20 ms: 0.4 m on.
        let n = t.now_target(1000.0, 500.0).unwrap();
        let want = 19.0 + 20.0 * ((50.0 - late) / 1000.0) as f32;
        assert!((n.pos[0] - want).abs() < 1e-3, "{} vs {want}", n.pos[0]);
        assert_eq!((n.vel, n.rot), ([20.0, 0.0, 0.0], quat_from_heading(270.0)));
        // Well ahead of what interpolation draws (about 110 ms in the past here) ...
        let drawn = t.clone().sample(1000.0).unwrap().state;
        assert!(n.pos[0] > drawn.pos[0] + 1.5, "{} vs {}", n.pos[0], drawn.pos[0]);
        // ... and the track is not moved on by it.
        assert_eq!(t.now_target(1000.0, 500.0).unwrap().pos, n.pos);
        // Carried at most max_ms, then held standing.
        let h = t.now_target(950.0 + late + 2000.0, 500.0).unwrap();
        assert!((h.pos[0] - 29.0).abs() < 1e-3 && h.vel == [0.0; 3], "{h:?}");
        // A clock that has not caught up with the newest state: never carried backwards.
        assert_eq!(t.now_target(900.0, 500.0).unwrap().pos, [19.0, 0.0, 0.0]);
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

    // ---- Dead reckoning (players drawn where they are now) ------------------------------------

    fn walker(pos: [f32; 3], vel: [f32; 3], heading_deg: f32) -> PlayerState {
        PlayerState { pos, vel, heading_deg, ped_model: 9, ..PlayerState::default() }
    }

    /// A player running round a 12 m circle at 6 m/s, then (after 5 s) along a straight line, and
    /// (after 7 s) standing still.
    fn runner(t_ms: f64) -> PlayerState {
        let (r, w) = (12.0f64, 0.5f64);
        let t = t_ms / 1000.0;
        let at = |t: f64| {
            let a = w * t;
            ([r * a.cos(), r * a.sin()], [-r * w * a.sin(), r * w * a.cos()])
        };
        let (p, v) = if t < 5.0 {
            at(t)
        } else {
            let (p0, v0) = at(5.0);
            let s = t.min(7.0) - 5.0;
            let p = [p0[0] + v0[0] * s, p0[1] + v0[1] * s];
            (p, if t < 7.0 { v0 } else { [0.0, 0.0] })
        };
        let vel = [v[0] as f32, v[1] as f32, 0.0];
        let heading = if t < 7.0 { heading_of(vel) } else { heading_of([v_end()[0], v_end()[1], 0.0]) };
        walker([p[0] as f32, p[1] as f32, 2.0], vel, heading)
    }

    fn v_end() -> [f32; 2] {
        let a = 0.5f64 * 5.0;
        [(-6.0 * a.sin()) as f32, (6.0 * a.cos()) as f32]
    }

    struct NowRun {
        mean_err: f32,
        max_err: f32,
        /// The longest step between two frames that were not snapped.
        max_step: f32,
        frames: usize,
    }

    /// The runner's states sent `hz` times a second, each passed on by the server as it arrives
    /// (stamped then) after 20 ms plus up to `jitter_ms`, and reaching here after another 20 ms
    /// plus up to `jitter_ms`; `loss` of them lost. Snapshots (for the clock) every 50 ms take the
    /// same way. A frame every 16 ms draws the runner, by dead reckoning (40 ms ahead of the
    /// clock: the trip both ways) or by interpolation; the error is against where they are NOW.
    fn simulate_now(dead_reckoning: bool, hz: f64, jitter_ms: f64, loss: f64, seed: u64) -> NowRun {
        enum Ev {
            Clock(u32),
            State(u32, PlayerState),
        }
        let mut rng = Rng(seed);
        let base = Instant::now();
        let mut evs: Vec<(f64, Ev)> = Vec::new();
        let every = 1000.0 / hz;
        let mut t = 0.0f64;
        while t < 9_500.0 {
            let at_server = t + 20.0 + rng.next() * jitter_ms;
            let arrive = at_server + 20.0 + rng.next() * jitter_ms;
            if rng.next() >= loss {
                evs.push((arrive, Ev::State(at_server.round() as u32, runner(t))));
            }
            t += every;
        }
        for k in 0..190u32 {
            let s = k * 50;
            if rng.next() >= loss {
                evs.push((f64::from(s) + 20.0 + rng.next() * jitter_ms, Ev::Clock(s)));
            }
        }
        evs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut clock = ServerClock::new(base);
        let mut track: Track<PlayerState> = Track::default();
        let p = Prediction::default();
        let (mut next, mut frame_ms, mut sum) = (0usize, 0.0f64, 0.0f32);
        let mut run = NowRun { mean_err: 0.0, max_err: 0.0, max_step: 0.0, frames: 0 };
        let mut last: Option<[f32; 3]> = None;
        while frame_ms < 9_400.0 {
            while next < evs.len() && evs[next].0 <= frame_ms {
                let at = base + Duration::from_micros((evs[next].0 * 1000.0) as u64);
                match &evs[next].1 {
                    Ev::Clock(s) => clock.on_snapshot(*s, at),
                    Ev::State(s, st) => {
                        let ms = clock.unwrap(*s) as f64;
                        let now = clock.now(at).map(|v| v as f64);
                        track.push(ms, *st, now);
                    }
                }
                next += 1;
            }
            let at = base + Duration::from_micros((frame_ms * 1000.0) as u64);
            if let Some(now) = clock.now(at).map(|v| v as f64) {
                let s = if dead_reckoning { track.dead_reckon_with(now + 40.0, &p) } else { track.sample(now) };
                if let Some(s) = s {
                    if let Some(l) = last
                        && !s.snapped
                        && frame_ms > 500.0
                    {
                        run.max_step = run.max_step.max(dist(l, s.state.pos));
                    }
                    last = Some(s.state.pos);
                    if frame_ms > 1_000.0 {
                        let err = dist(s.state.pos, runner(frame_ms).pos);
                        run.max_err = run.max_err.max(err);
                        sum += err;
                        run.frames += 1;
                    }
                }
            }
            frame_ms += 16.0;
        }
        run.mean_err = sum / run.frames.max(1) as f32;
        run
    }

    #[test]
    fn dead_reckoning_draws_players_where_they_are_now() {
        for (hz, jitter, loss, seed) in [(30.0, 0.0, 0.0, 1), (30.0, 30.0, 0.1, 2), (60.0, 30.0, 0.1, 3), (20.0, 30.0, 0.1, 4)] {
            let dr = simulate_now(true, hz, jitter, loss, seed);
            let past = simulate_now(false, hz, jitter, loss, seed);
            eprintln!(
                "{hz} Hz, jitter {jitter} ms, loss {loss}: now {:.2} m mean, {:.2} max, {:.3} m step; interpolated {:.2} m mean",
                dr.mean_err, dr.max_err, dr.max_step, past.mean_err
            );
            assert!(dr.frames > 400 && past.frames > 400);
            // Interpolation is right about the past: about 120 ms behind a runner, 0.7 m.
            assert!(past.mean_err > 0.4, "{hz} Hz: interpolated {} m from now", past.mean_err);
            assert!(dr.mean_err < 0.5 * past.mean_err, "{hz} Hz, jitter {jitter}: now {} m vs {} m in the past", dr.mean_err, past.mean_err);
            assert!(dr.mean_err < 0.3, "{hz} Hz: {} m", dr.mean_err);
            // Stopping dead is only seen when the state says so: a short overshoot, put right.
            assert!(dr.max_err < 1.5, "{hz} Hz: worst {} m", dr.max_err);
            // And never a jump from frame to frame (6 m/s is 0.1 m a frame).
            assert!(dr.max_step < 0.3, "{hz} Hz: a {} m step", dr.max_step);
        }
        // Sent more often, drawn closer.
        assert!(simulate_now(true, 60.0, 30.0, 0.1, 5).mean_err < simulate_now(true, 20.0, 30.0, 0.1, 5).mean_err);
    }

    #[test]
    fn dead_reckoning_carries_the_newest_state_then_holds() {
        let mut t: Track<PlayerState> = Track::default();
        assert!(t.dead_reckon(0.0).is_none(), "nothing yet");
        t.push(1000.0, walker([0.0, 0.0, 1.0], [5.0, 0.0, 0.0], 90.0), None);
        let s = t.dead_reckon(1000.0).unwrap();
        assert!(s.snapped, "the first frame puts them there");
        assert_eq!((s.state.pos, s.extrapolating), ([0.0, 0.0, 1.0], false));
        let s = t.dead_reckon(1100.0).unwrap();
        assert!(!s.snapped && s.extrapolating && (s.state.pos[0] - 0.5).abs() < 1e-4 && s.state.vel == [5.0, 0.0, 0.0]);
        assert_eq!(s.at_ms, 1100.0);
        // Carried at most MAX_PREDICT_MS, then held there standing still.
        let s = t.dead_reckon(1000.0 + MAX_PREDICT_MS).unwrap();
        assert!((s.state.pos[0] - 1.25).abs() < 1e-4);
        for now in [1400.0, 2000.0, 5000.0] {
            let s = t.dead_reckon(now).unwrap();
            assert!((s.state.pos[0] - 1.25).abs() < 1e-4 && s.state.vel == [0.0; 3], "{now}: {:?}", s.state);
            assert_eq!((s.at_ms, s.state.ped_model, s.state.heading_deg), (1250.0, 9, 90.0));
        }
        // A frame a little in the past (the clock estimate moved back) does not step back.
        let mut t: Track<PlayerState> = Track::default();
        t.push(0.0, walker([0.0; 3], [5.0, 0.0, 0.0], 90.0), None);
        let a = t.dead_reckon(100.0).unwrap().state.pos[0];
        let b = t.dead_reckon(90.0).unwrap().state.pos[0];
        assert!(b >= a, "{b} < {a}");
        // Other settings: carried less far.
        let s = t.dead_reckon_with(400.0, &Prediction { max_ms: 50.0, ..Prediction::default() }).unwrap();
        assert!((s.state.pos[0] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn a_wrong_prediction_is_blended_out_not_jumped() {
        let mut t: Track<PlayerState> = Track::default();
        t.push(0.0, walker([0.0; 3], [5.0, 0.0, 0.0], 90.0), None);
        let mut frames = Vec::new();
        let mut now = 0.0;
        while now < 100.0 {
            frames.push(t.dead_reckon(now).unwrap().state.pos);
            now += 16.0;
        }
        // They turned left: by the next frame (112 ms) the newer state says they are 0.37 m from
        // where the older one carried them.
        t.push(100.0, walker([0.3, 0.2, 0.0], [0.0, 5.0, 0.0], 0.0), None);
        let mut steps: Vec<f32> = Vec::new();
        let mut errs = Vec::new();
        while now < 1000.0 {
            let s = t.dead_reckon(now).unwrap();
            assert!(!s.snapped);
            steps.push(dist(*frames.last().unwrap(), s.state.pos));
            frames.push(s.state.pos);
            let (want, _, _) = carry(100.0, &walker([0.3, 0.2, 0.0], [0.0, 5.0, 0.0], 0.0), now, MAX_PREDICT_MS);
            errs.push(dist(s.state.pos, want));
            now += 16.0;
        }
        // No jump: every step about what 5 m/s covers in a frame (0.08 m), plus a little blend.
        assert!(steps.iter().all(|s| *s < 0.13), "{steps:?}");
        // The error starts at those 0.37 m and only shrinks, to nothing.
        assert!(errs[0] > 0.3 && errs[0] < 0.4, "{}", errs[0]);
        assert!(errs.windows(2).all(|w| w[1] <= w[0] + 1e-4), "{errs:?}");
        assert!(*errs.last().unwrap() < 0.002, "{errs:?}");
        // About a third left after BLEND_MS.
        let i = (BLEND_MS / 16.0).round() as usize;
        assert!((errs[i] / errs[0] - (-1.0f32).exp()).abs() < 0.1, "{} of {}", errs[i], errs[0]);
        // blend_ms 0: put right at once.
        let mut t: Track<PlayerState> = Track::default();
        t.push(0.0, walker([0.0; 3], [5.0, 0.0, 0.0], 90.0), None);
        t.dead_reckon(0.0);
        t.dead_reckon(84.0);
        t.push(100.0, walker([0.3, 0.2, 0.0], [0.0, 5.0, 0.0], 0.0), None);
        let s = t.dead_reckon_with(100.0, &Prediction { blend_ms: 0.0, ..Prediction::default() }).unwrap();
        assert!(dist(s.state.pos, [0.3, 0.2, 0.0]) < 1e-4);
    }

    #[test]
    fn a_big_error_or_a_teleport_is_snapped() {
        let mut t: Track<PlayerState> = Track::default();
        t.push(0.0, walker([0.0; 3], [0.0; 3], 0.0), None);
        t.dead_reckon(0.0);
        assert!(!t.dead_reckon(16.0).unwrap().snapped);
        // 7 m off: not a teleport (under 10 m), but too far to slide them.
        assert_eq!(t.push(100.0, walker([7.0, 0.0, 0.0], [0.0; 3], 0.0), None), Pushed::Added);
        let s = t.dead_reckon(100.0).unwrap();
        assert!(s.snapped && s.state.pos == [7.0, 0.0, 0.0], "{s:?}");
        assert!(!t.dead_reckon(116.0).unwrap().snapped);
        // 4 m off: slid (blended), not snapped.
        t.push(200.0, walker([11.0, 0.0, 0.0], [0.0; 3], 0.0), None);
        let s = t.dead_reckon(200.0).unwrap();
        assert!(!s.snapped && s.state.pos == [7.0, 0.0, 0.0], "{s:?}");
        // A teleport: there at once.
        assert_eq!(t.push(300.0, walker([500.0, 0.0, 0.0], [0.0; 3], 0.0), None), Pushed::Jumped);
        let s = t.dead_reckon(300.0).unwrap();
        assert!(s.snapped && s.state.pos == [500.0, 0.0, 0.0], "{s:?}");
    }

    #[test]
    fn heading_errors_are_blended_the_short_way() {
        let mut t: Track<PlayerState> = Track::default();
        t.push(0.0, walker([0.0; 3], [0.0; 3], 350.0), None);
        t.dead_reckon(0.0);
        t.push(50.0, walker([0.0; 3], [0.0; 3], 10.0), None);
        let mut now = 50.0;
        let mut last = 350.0f32;
        while now < 800.0 {
            let h = t.dead_reckon(now).unwrap().state.heading_deg;
            assert!((0.0..360.0).contains(&h));
            // From 350 to 10 through 0, never back through 180, never turning back.
            let turned = heading_diff(350.0, h);
            assert!((-0.01..=20.01).contains(&turned), "{now}: {h}");
            assert!(heading_diff(last, h) >= -0.01, "{now}: {last} -> {h}");
            last = h;
            now += 16.0;
        }
        assert!(heading_diff(last, 10.0).abs() < 0.1, "{last}");
    }

    #[test]
    fn switching_from_interpolation_to_dead_reckoning_does_not_jump() {
        let mut t: Track<PlayerState> = Track::default();
        let mut ms = 0.0;
        while ms <= 1000.0 {
            t.push(ms, walker([(ms / 200.0) as f32, 0.0, 0.0], [5.0, 0.0, 0.0], 90.0), Some(ms));
            ms += 1000.0 / 30.0;
        }
        let drawn = t.sample(1000.0).unwrap().state.pos;
        assert!(drawn[0] < 4.6, "drawn in the past: {drawn:?}");
        // Switched on: it starts from what was drawn and slides to where they are now.
        let s = t.dead_reckon(1016.0).unwrap();
        assert!(!s.snapped && dist(s.state.pos, drawn) < 0.2, "{drawn:?} -> {:?}", s.state.pos);
        let mut now = 1016.0;
        let mut prev = s.state.pos;
        while now < 1240.0 {
            now += 16.0;
            let p = t.dead_reckon(now).unwrap().state.pos;
            assert!(dist(prev, p) < 0.2, "{prev:?} -> {p:?}");
            prev = p;
        }
        // Back to the past: it is interpolation again (the switch resets the prediction).
        let s = t.sample(1240.0).unwrap();
        assert!(s.state.pos[0] < prev[0]);
    }
}
