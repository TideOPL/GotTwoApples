//! Pure on-foot locomotion, interpolation math (Hermite / SLERP), speed-scaled
//! correction thresholds, soft convergence, and separate friend/traffic order
//! budgeting ported from `src/coop/loco.rs` and `src/coop/interp.rs`.
//!
//! Key MP2 improvements over v1 co-op:
//! 1. **Speed-scaled teleport threshold:** teleport only beyond
//!    `max(3.0 m, speed * 0.3 s)` on foot ([`correction_threshold_m`]) rather
//!    than a fixed 6 m cap.
//! 2. **Sender MBR support:** honors remote `move_blend_ratio` when provided so
//!    analog-stick walk/jog/run gait transitions match 1:1.
//! 3. **Separate friend/traffic order budget ([`PedOrderBudget`]):** friends
//!    have their own dedicated order budget and are always served first; traffic
//!    can never starve remote players.

/// Minimum on-foot teleport threshold in metres (`max(4.5 m, speed * 0.3 s)`).
/// Gate 2: at 3.0 m a sprinting copy, which trails ~3 m behind, teleported every ~0.5 s.
pub const ON_FOOT_SNAP_MIN_M: f32 = 4.5;
/// Velocity lookahead multiplier (seconds) for on-foot teleport threshold.
pub const ON_FOOT_SNAP_SPEED_S: f32 = 0.3;

/// Standing arrival tolerance (m, flat).
pub const ARRIVE_M: f32 = 0.45;
/// Hysteresis speeds (m/s) for moving vs standing transitions.
pub const MOVING_ON_MPS: f32 = 0.35;
pub const MOVING_OFF_MPS: f32 = 0.25;
/// Minimum error (m) and progress threshold (m) for stuck detection.
pub const STUCK_MIN_M: f32 = 2.0;
pub const STUCK_MOVE_M: f32 = 0.1;
/// Standing distance above which copy runs back to stand spot.
pub const RUN_TO_STAND_M: f32 = 3.0;
/// Verified "no final heading" sentinel for `TASK_GO_STRAIGHT_TO_COORD` (`0x0615B728`).
pub const GO_STRAIGHT_NO_HEADING: f32 = 40000.0;
/// Verified `GET_SCRIPT_TASK_STATUS` command IDs (`loco2/rvas-proposed.json`).
pub const CMD_ID_GO_STRAIGHT: u32 = 0x4E;
pub const CMD_ID_ACHIEVE_HEADING: u32 = 0x02;
/// Exponential smoothing factor for moving travel direction.
pub const DIR_EMA_ALPHA: f32 = 0.4;
/// Soft convergence bounds (m).
pub const CONVERGE_MIN_M: f32 = 0.05;
pub const CONVERGE_MAX_STEP_M: f32 = 0.05;
pub const CONVERGE_Z_DEADBAND_M: f32 = 0.25;
pub const CONVERGE_MIN_ORDER_AGE_FRAMES: u64 = 2;
pub const CONVERGE_MIN_ACTUAL_SPEED_MPS: f32 = 0.25;
pub const CONVERGE_MIN_MBR: f32 = 0.25;
/// Consecutive frames of `GET_SCRIPT_TASK_STATUS >= 3` confirming interruption.
pub const TASK_ENDED_CONFIRM_FRAMES: u8 = 2;
/// Maximum snap distance (m) for which `SET_ENTITY_COORDS_NO_OFFSET` (`keep_tasks = 1`) preserves tasks.
pub const NO_OFFSET_SNAP_MAX_M: f32 = 20.0;
/// Lag along track (m) above which sprint move-rate boost ramps in.
pub const SPRINT_RATE_ALONG_M: f32 = 0.8;
/// Verified engine ceiling for `PED::SET_PED_MOVE_RATE_OVERRIDE` (`0x04BE35C0`).
pub const SPRINT_RATE_ENGINE_MAX: f32 = 1.15;
/// Upper ceiling for target catch-up speed (m/s).
pub const MAX_TARGET_SPEED_MPS: f32 = 9.5;
/// Standing 3-step heading escalation parameters.
pub const TURN_TIMEOUT_MS: i32 = 1000;
pub const TURN_AFTER_GO_FRAMES: u64 = 15;
pub const TURN_STEP1_FRAMES: u64 = 10;
pub const TURN_STEP1_DEG: f32 = 15.0;
pub const TURN_STEP2_FRAMES: u64 = 25;
pub const TURN_RETRY_FRAMES: u64 = 30;
pub const TURN_SLEW_RAD_PER_S: f32 = 4.0;
/// Go-straight's slide float at `+0x1C`.
pub const SLIDE_M: f32 = 0.25;
/// Default frame delta time (60 Hz).
pub const DEFAULT_DT_S: f32 = 1.0 / 60.0;

/// Speed-scaled on-foot correction threshold (m): teleport ONLY beyond
/// `max(4.5 m, speed * 0.3 s)`.
///
/// Non-finite or negative speeds clamp cleanly to `4.5 m`.
#[inline]
pub fn correction_threshold_m(speed_mps: f32) -> f32 {
    if !speed_mps.is_finite() || speed_mps <= 0.0 {
        return ON_FOOT_SNAP_MIN_M;
    }
    (speed_mps * ON_FOOT_SNAP_SPEED_S).max(ON_FOOT_SNAP_MIN_M)
}

/// Tuning parameters for on-foot copy locomotion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocoSettings {
    pub lead_ms: u32,
    pub lead_speed_ms: u32,
    pub horizon_s: f32,
    pub horizon_min_m: f32,
    pub renew_m: f32,
    pub renew_deg: f32,
    pub min_frames: u32,
    pub turn_deg: f32,
    pub stuck_frames: u32,
    pub walk_mps: f32,
    pub run_mps: f32,
    pub sprint_mps: f32,
    pub catchup: f32,
    pub converge_gain: f32,
    pub converge_base_m: f32,
    pub sprint_rate_max: f32,
    pub game_blend: bool,
}

impl LocoSettings {
    pub const DEFAULT: Self = Self {
        lead_ms: 120,
        lead_speed_ms: 25,
        horizon_s: 2.0,
        horizon_min_m: 8.0,
        renew_m: 1.5,
        renew_deg: 20.0,
        min_frames: 8,
        turn_deg: 12.0,
        stuck_frames: 30,
        walk_mps: 1.5,
        run_mps: 4.0,
        sprint_mps: 7.0,
        catchup: 0.6,
        converge_gain: 0.05,
        converge_base_m: 0.04,
        sprint_rate_max: SPRINT_RATE_ENGINE_MAX,
        game_blend: true,
    };

    /// Clamps every parameter to a safe range with `walk_mps < run_mps < sprint_mps`.
    pub fn clamped(self) -> Self {
        let d = Self::DEFAULT;
        let f = |v: f32, lo: f32, hi: f32, def: f32| {
            if v.is_finite() { v.clamp(lo, hi) } else { def }
        };
        let walk_mps = f(self.walk_mps, 0.5, 3.0, d.walk_mps);
        let run_mps = f(self.run_mps, 2.0, 8.0, d.run_mps).max(walk_mps + 0.5);
        let sprint_mps = f(self.sprint_mps, 4.0, 12.0, d.sprint_mps).max(run_mps + 0.5);
        Self {
            lead_ms: self.lead_ms.min(1000),
            lead_speed_ms: self.lead_speed_ms.min(500),
            horizon_s: f(self.horizon_s, 0.8, 4.0, d.horizon_s),
            horizon_min_m: f(self.horizon_min_m, 3.0, 16.0, d.horizon_min_m),
            renew_m: f(self.renew_m, 0.25, 10.0, d.renew_m),
            renew_deg: f(self.renew_deg, 2.0, 90.0, d.renew_deg),
            min_frames: self.min_frames.clamp(1, 60),
            turn_deg: f(self.turn_deg, 5.0, 45.0, d.turn_deg),
            stuck_frames: self.stuck_frames.clamp(4, 240),
            walk_mps,
            run_mps,
            sprint_mps,
            catchup: f(self.catchup, 0.0, 1.5, d.catchup),
            converge_gain: f(self.converge_gain, 0.0, 0.15, d.converge_gain),
            converge_base_m: f(
                self.converge_base_m,
                0.0,
                CONVERGE_MAX_STEP_M,
                d.converge_base_m,
            ),
            sprint_rate_max: f(
                self.sprint_rate_max,
                1.0,
                SPRINT_RATE_ENGINE_MAX,
                d.sprint_rate_max,
            ),
            game_blend: self.game_blend,
        }
    }
}

impl Default for LocoSettings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

// ---------------------------------------------------------------------------
// Separate per-frame order budget: friends ALWAYS served first, separate from traffic
// ---------------------------------------------------------------------------

/// Default per-frame task order cap reserved exclusively for remote friends.
pub const DEFAULT_FRIEND_ORDERS_PER_FRAME: u32 = 16;
/// Default per-frame task order cap reserved exclusively for traffic peds.
pub const DEFAULT_TRAFFIC_ORDERS_PER_FRAME: u32 = 6;

/// Priority class of a ped copy requesting a movement task order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PedOrderTier {
    /// Remote player copies — dedicated budget, always served before traffic.
    Friend = 0,
    /// Shared ambient traffic ped copies — independent budget that cannot starve friends.
    Traffic = 1,
}

/// Per-frame movement task order budget with strictly separate pools for
/// remote friends and ambient traffic peds.
///
/// Friends have their own guaranteed per-frame cap (`friend_cap`) completely
/// isolated from `traffic_cap`, so 24+ traffic peds can never consume a friend's
/// order slots. Use [`prioritize_ped_indices`] when iterating mixed slices to
/// ensure friends are always processed first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PedOrderBudget {
    frame: u64,
    friend_cap: u32,
    traffic_cap: u32,
    friend_used: u32,
    traffic_used: u32,
    friend_deferred: u32,
    traffic_deferred: u32,
}

impl Default for PedOrderBudget {
    fn default() -> Self {
        Self::new(
            DEFAULT_FRIEND_ORDERS_PER_FRAME,
            DEFAULT_TRAFFIC_ORDERS_PER_FRAME,
        )
    }
}

impl PedOrderBudget {
    /// Creates a budget with independent per-frame friend and traffic order caps.
    pub const fn new(friend_cap: u32, traffic_cap: u32) -> Self {
        Self {
            frame: 0,
            friend_cap: if friend_cap == 0 { 1 } else { friend_cap },
            traffic_cap: if traffic_cap == 0 { 1 } else { traffic_cap },
            friend_used: 0,
            traffic_used: 0,
            friend_deferred: 0,
            traffic_deferred: 0,
        }
    }

    /// Resets per-frame counters if `frame` advanced.
    #[inline]
    pub fn begin_frame(&mut self, frame: u64) {
        if frame != self.frame {
            self.frame = frame;
            self.friend_used = 0;
            self.traffic_used = 0;
            self.friend_deferred = 0;
            self.traffic_deferred = 0;
        }
    }

    /// Requests one task order slot for `tier` on `frame`.
    pub fn take(&mut self, frame: u64, tier: PedOrderTier) -> bool {
        self.begin_frame(frame);
        match tier {
            PedOrderTier::Friend => {
                if self.friend_used < self.friend_cap {
                    self.friend_used += 1;
                    true
                } else {
                    self.friend_deferred += 1;
                    false
                }
            }
            PedOrderTier::Traffic => {
                if self.traffic_used < self.traffic_cap {
                    self.traffic_used += 1;
                    true
                } else {
                    self.traffic_deferred += 1;
                    false
                }
            }
        }
    }

    /// Convenience helper for requesting a friend order slot.
    #[inline]
    pub fn take_friend(&mut self, frame: u64) -> bool {
        self.take(frame, PedOrderTier::Friend)
    }

    /// Convenience helper for requesting a traffic ped order slot.
    #[inline]
    pub fn take_traffic(&mut self, frame: u64) -> bool {
        self.take(frame, PedOrderTier::Traffic)
    }

    #[inline]
    pub const fn friend_remaining(&self) -> u32 {
        self.friend_cap.saturating_sub(self.friend_used)
    }

    #[inline]
    pub const fn traffic_remaining(&self) -> u32 {
        self.traffic_cap.saturating_sub(self.traffic_used)
    }

    #[inline]
    pub const fn friend_used(&self) -> u32 {
        self.friend_used
    }

    #[inline]
    pub const fn traffic_used(&self) -> u32 {
        self.traffic_used
    }

    #[inline]
    pub const fn friend_deferred(&self) -> u32 {
        self.friend_deferred
    }

    #[inline]
    pub const fn traffic_deferred(&self) -> u32 {
        self.traffic_deferred
    }
}

/// Returns indices into `items` stably partitioned so every [`PedOrderTier::Friend`]
/// precedes every [`PedOrderTier::Traffic`].
pub fn prioritize_ped_indices<T>(
    items: &[T],
    tier_of: impl Fn(&T) -> PedOrderTier,
) -> Vec<usize> {
    let mut order = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        if tier_of(item) == PedOrderTier::Friend {
            order.push(idx);
        }
    }
    for (idx, item) in items.iter().enumerate() {
        if tier_of(item) == PedOrderTier::Traffic {
            order.push(idx);
        }
    }
    order
}

// ---------------------------------------------------------------------------
// Math & interpolation helpers (ported from loco.rs & interp.rs)
// ---------------------------------------------------------------------------

/// Flat horizontal speed in m/s.
#[inline]
pub fn speed_xy(v: [f32; 3]) -> f32 {
    v[0].hypot(v[1])
}

/// 3D Euclidean distance in metres.
#[inline]
pub fn dist_3d(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Flat 2D distance in metres.
#[inline]
pub fn dist_xy(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// RAGE heading in degrees for a flat direction (`h` faces `(-sin h, cos h)`).
#[inline]
pub fn heading_of(dir: [f32; 2]) -> f32 {
    (-dir[0]).atan2(dir[1]).to_degrees()
}

/// Smallest signed angle `to - from` in degrees (`-180..=180`).
#[inline]
pub fn heading_delta_deg(from: f32, to: f32) -> f32 {
    (to - from + 540.0).rem_euclid(360.0) - 180.0
}

/// Interpolates heading along the shortest arc (degrees in `[0, 360)`).
#[inline]
pub fn lerp_heading_deg(from: f32, to: f32, t: f32) -> f32 {
    (from + heading_delta_deg(from, to) * t).rem_euclid(360.0)
}

#[inline]
pub fn sanitize_dt(dt_s: f32) -> f32 {
    if dt_s.is_finite() && dt_s > 0.0 {
        dt_s.clamp(1.0 / 240.0, 0.1)
    } else {
        DEFAULT_DT_S
    }
}

/// Cubic Hermite interpolation of `(pos, vel)` at fraction `t` along a segment
/// of duration `dt_s` seconds (ported from `src/coop/interp.rs`).
pub fn hermite(
    p0: [f32; 3],
    v0: [f32; 3],
    p1: [f32; 3],
    v1: [f32; 3],
    dt_s: f32,
    t: f32,
) -> ([f32; 3], [f32; 3]) {
    let dt = dt_s.max(1e-4);
    let t2 = t * t;
    let t3 = t2 * t;
    let (h00, h10, h01, h11) = (
        2.0 * t3 - 3.0 * t2 + 1.0,
        t3 - 2.0 * t2 + t,
        -2.0 * t3 + 3.0 * t2,
        t3 - t2,
    );
    let (d00, d10, d01, d11) = (
        6.0 * t2 - 6.0 * t,
        3.0 * t2 - 4.0 * t + 1.0,
        -6.0 * t2 + 6.0 * t,
        3.0 * t2 - 2.0 * t,
    );
    let pos = core::array::from_fn(|i| {
        h00 * p0[i] + h10 * dt * v0[i] + h01 * p1[i] + h11 * dt * v1[i]
    });
    let vel = core::array::from_fn(|i| {
        (d00 * p0[i] + d10 * dt * v0[i] + d01 * p1[i] + d11 * dt * v1[i]) / dt
    });
    (pos, vel)
}

/// Shortest-arc spherical linear interpolation of unit quaternions `(x, y, z, w)`
/// (ported from `src/coop/interp.rs`).
pub fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let mut dot: f32 = (0..4).map(|i| a[i] * b[i]).sum();
    let mut b = b;
    if dot < 0.0 {
        dot = -dot;
        b = b.map(|v| -v);
    }
    let q: [f32; 4] = if dot > 0.9995 {
        core::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
    } else {
        let theta = dot.clamp(-1.0, 1.0).acos();
        let s = theta.sin();
        let (wa, wb) = (((1.0 - t) * theta).sin() / s, (t * theta).sin() / s);
        core::array::from_fn(|i| a[i] * wa + b[i] * wb)
    };
    let n = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if n > 1e-6 { q.map(|v| v / n) } else { b }
}

/// Lead time in seconds ahead of target at `speed` m/s.
#[inline]
pub fn lead_time_s(s: &LocoSettings, speed: f32) -> f32 {
    (s.lead_ms as f32 + s.lead_speed_ms as f32 * speed.max(0.0)) / 1000.0
}

/// Predicted lead position along flat velocity.
#[inline]
pub fn lead_point(s: &LocoSettings, pos: [f32; 3], vel: [f32; 3]) -> [f32; 3] {
    let t = lead_time_s(s, speed_xy(vel));
    [pos[0] + vel[0] * t, pos[1] + vel[1] * t, pos[2]]
}

/// Moving waypoint horizon distance ahead of predicted lead point.
#[inline]
pub fn horizon_m(s: &LocoSettings, speed: f32) -> f32 {
    let v = if speed.is_finite() { speed.max(0.0) } else { 0.0 };
    (s.horizon_s * v).max(s.horizon_min_m)
}

/// Target catch-up speed in m/s along track.
pub fn target_speed_mps(s: &LocoSettings, speed: f32, along: f32) -> f32 {
    let v = if speed.is_finite() { speed.max(0.0) } else { 0.0 };
    if v <= 0.0 {
        return 0.0;
    }
    let along = if along.is_finite() { along } else { 0.0 };
    let lo = 0.5 * v;
    let hi = (1.4 * v + 1.0).min(MAX_TARGET_SPEED_MPS).max(lo);
    (v + s.catchup * along).clamp(lo, hi)
}

/// Bounded sprint locomotion move-rate override (`1.0..=1.15`) when lagging at run/sprint speed.
pub fn sprint_move_rate(s: &LocoSettings, target_speed: f32, along: f32) -> Option<f32> {
    if s.sprint_rate_max <= 1.0
        || !along.is_finite()
        || !target_speed.is_finite()
        || along <= SPRINT_RATE_ALONG_M
        || target_speed < s.sprint_mps * 0.80
    {
        return None;
    }
    let t = ((along - SPRINT_RATE_ALONG_M) / 1.5).clamp(0.0, 1.0);
    let max_rate = s.sprint_rate_max.min(SPRINT_RATE_ENGINE_MAX);
    Some(1.0 + (max_rate - 1.0) * t)
}

/// True when live telemetry confirms the copy is actually moving/animating.
#[inline]
pub fn is_copy_animating(actual_speed_mps: Option<f32>, actual_mbr: Option<f32>) -> bool {
    actual_mbr.is_some_and(|m| m.is_finite() && m >= CONVERGE_MIN_MBR)
        || actual_speed_mps.is_some_and(|v| v.is_finite() && v >= CONVERGE_MIN_ACTUAL_SPEED_MPS)
}

/// Bounded soft position convergence step (applied via light `CEntity::SetPosition(..., bWarp=0)`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConvergeStep {
    pub pos: [f32; 3],
    pub step_m: f32,
}

/// Computes a bounded per-frame soft position trim (`<= 0.05 m/f`).
pub fn soft_converge(
    s: &LocoSettings,
    here: [f32; 3],
    pos: [f32; 3],
    dt_s: f32,
) -> Option<ConvergeStep> {
    if s.converge_gain <= 0.0 || s.converge_base_m <= 0.0 {
        return None;
    }
    let err = [pos[0] - here[0], pos[1] - here[1], pos[2] - here[2]];
    if !err.iter().all(|v| v.is_finite()) {
        return None;
    }
    let dz = if err[2].abs() >= CONVERGE_Z_DEADBAND_M {
        err[2]
    } else {
        0.0
    };
    let eff_err = (err[0] * err[0] + err[1] * err[1] + dz * dz).sqrt();
    if eff_err <= CONVERGE_MIN_M {
        return None;
    }
    let dt_scale = (sanitize_dt(dt_s) * 60.0).clamp(0.25, 2.0);
    let max_step = s.converge_base_m.min(CONVERGE_MAX_STEP_M);
    let step = (eff_err * s.converge_gain * dt_scale)
        .min(max_step)
        .min(eff_err * 0.5);
    if step <= 1e-4 {
        return None;
    }
    let frac = step / eff_err;
    Some(ConvergeStep {
        pos: [
            here[0] + err[0] * frac,
            here[1] + err[1] * frac,
            here[2] + dz * frac,
        ],
        step_m: step,
    })
}

/// Piecewise linear MoveBlendRatio (`0..=3`) for a given speed in m/s.
pub fn blend_for_speed(s: &LocoSettings, v: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 {
        0.0
    } else if v < s.walk_mps {
        v / s.walk_mps
    } else if v < s.run_mps {
        1.0 + (v - s.walk_mps) / (s.run_mps - s.walk_mps)
    } else if v < s.sprint_mps {
        2.0 + (v - s.run_mps) / (s.sprint_mps - s.run_mps)
    } else {
        3.0
    }
}

/// Chooses the best MoveBlendRatio (`0..=3`) given target speed, optional engine
/// `SpeedToMBR` result, and optional sender-reported remote MBR.
///
/// Priority:
/// 1. When `remote_mbr` is sane (`0..=3`) and consistent with moving/standing,
///    blend with any catch-up speed boost so analog gait transitions match 1:1.
/// 2. Else use validated engine `SpeedToMBR` (`game`), rejecting the known
///    `2.001` null-loco fallback at slow walk speeds.
/// 3. Else fall back to [`blend_for_speed`].
pub fn pick_blend(
    s: &LocoSettings,
    speed: f32,
    game: Option<f32>,
    remote_mbr: Option<f32>,
) -> (f32, bool) {
    if !speed.is_finite() || speed <= 0.0 {
        return match game {
            Some(g) if g.is_finite() && (0.0..=0.05).contains(&g) => (0.0, true),
            _ => (0.0, false),
        };
    }
    let base_from_engine = {
        let slow_walk = speed <= s.walk_mps * 0.8;
        match game {
            Some(g)
                if g.is_finite()
                    && (0.0..=3.05).contains(&g)
                    && (slow_walk || g >= 0.5)
                    && (!slow_walk || g <= 1.8)
                    && !((g - 2.001).abs() < 5e-3 && speed < s.run_mps * 0.85) =>
            {
                (g.min(3.0), true)
            }
            _ => (blend_for_speed(s, speed), false),
        }
    };
    if let Some(rm) = remote_mbr
        && rm.is_finite()
        && (0.05..=3.0).contains(&rm)
    {
        // Honor sender's analog gait floor while letting catch-up speed reach full sprint (3.0).
        return (rm.max(base_from_engine.0).clamp(0.0, 3.0), base_from_engine.1);
    }
    base_from_engine
}

// ---------------------------------------------------------------------------
// Walker state machine (ported from loco.rs with speed-scaled snap threshold)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocoInput {
    pub frame: u64,
    pub dt_s: f32,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading_deg: f32,
    /// Remote sender's live MoveBlendRatio (`0..=3`), if known.
    pub remote_mbr: Option<f32>,
    pub here: [f32; 3],
    pub here_heading_deg: f32,
    pub snapped: bool,
    pub task_ended: bool,
    pub actual_speed_mps: Option<f32>,
    pub actual_mbr: Option<f32>,
}

impl Default for LocoInput {
    fn default() -> Self {
        Self {
            frame: 0,
            dt_s: DEFAULT_DT_S,
            pos: [0.0; 3],
            vel: [0.0; 3],
            heading_deg: 0.0,
            remote_mbr: None,
            here: [0.0; 3],
            here_heading_deg: 0.0,
            snapped: false,
            task_ended: false,
            actual_speed_mps: None,
            actual_mbr: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapReason {
    Jumped,
    Far,
    Stuck,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GoOrder {
    pub target: [f32; 3],
    pub heading_deg: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TurnOrder {
    Desired(f32),
    Achieve(f32),
    Slew(f32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LocoPlan {
    pub snap: Option<SnapReason>,
    pub snap_threshold_m: f32,
    pub go: Option<GoOrder>,
    pub turn: Option<TurnOrder>,
    pub speed: Option<f32>,
    pub remote_mbr: Option<f32>,
    pub converge: Option<ConvergeStep>,
    pub move_rate: Option<f32>,
    pub deferred: bool,
    pub err_m: f32,
    pub task_restarted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ActiveOrder {
    frame: u64,
    origin: [f32; 3],
    target: [f32; 3],
    dir: [f32; 2],
    dir_deg: f32,
    moving: bool,
}

/// Per-copy on-foot movement planner.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Walker {
    moving: bool,
    order: Option<ActiveOrder>,
    dir_ema: Option<[f32; 2]>,
    last_task: Option<u64>,
    turn_since: Option<(u64, f32)>,
    turn_achieve: Option<(u64, f32)>,
    stuck_ref: Option<[f32; 3]>,
    stuck_frames: u32,
    task_ended_streak: u8,
}

impl Walker {
    /// Drops the current order (keeps `last_task` to avoid per-frame spam).
    pub fn forget(&mut self) {
        self.order = None;
        self.dir_ema = None;
        self.turn_since = None;
        self.turn_achieve = None;
        self.stuck_ref = None;
        self.stuck_frames = 0;
        self.task_ended_streak = 0;
    }

    /// Full reset when handing control back from ragdoll / vehicle / air mode.
    pub fn reset_handback(&mut self) {
        self.forget();
        self.last_task = None;
    }

    #[inline]
    pub const fn has_order(&self) -> bool {
        self.order.is_some()
    }

    #[inline]
    pub fn is_moving_order(&self) -> bool {
        self.order.is_some_and(|o| o.moving)
    }

    #[inline]
    pub fn needs_liveness_check(&self, frame: u64, off_xy: f32) -> bool {
        self.order
            .is_some_and(|o| frame.saturating_sub(o.frame) >= 2 && (o.moving || off_xy > ARRIVE_M + 0.2))
    }

    fn update_dir_ema(&mut self, raw_dir: [f32; 2]) -> [f32; 2] {
        let dir = match self.dir_ema {
            Some(prev) => {
                if prev[0] * raw_dir[0] + prev[1] * raw_dir[1] < 0.0 {
                    raw_dir
                } else {
                    let bx = prev[0] + (raw_dir[0] - prev[0]) * DIR_EMA_ALPHA;
                    let by = prev[1] + (raw_dir[1] - prev[1]) * DIR_EMA_ALPHA;
                    let len = bx.hypot(by);
                    if len > 1e-3 { [bx / len, by / len] } else { raw_dir }
                }
            }
            None => raw_dir,
        };
        self.dir_ema = Some(dir);
        dir
    }

    fn stuck(&mut self, s: &LocoSettings, i: &LocoInput, err_m: f32, off_xy: f32) -> bool {
        let wants = self.moving || off_xy > ARRIVE_M;
        let settled = self
            .order
            .is_some_and(|o| i.frame.saturating_sub(o.frame) >= u64::from(s.stuck_frames));
        // A copy actively moving at >= 0.5 m/s is trailing/catching up, not stuck against geometry.
        let actively_moving = i
            .actual_speed_mps
            .is_some_and(|v| v.is_finite() && v >= 0.5);
        if !wants || !settled || err_m < STUCK_MIN_M || actively_moving {
            self.stuck_ref = None;
            self.stuck_frames = 0;
            return false;
        }
        match self.stuck_ref {
            Some(r) if dist_3d(r, i.here) < STUCK_MOVE_M => self.stuck_frames += 1,
            _ => {
                self.stuck_ref = Some(i.here);
                self.stuck_frames = 0;
            }
        }
        self.stuck_frames >= s.stuck_frames
    }

    /// Computes this frame's movement plan using the speed-scaled correction
    /// threshold `max(4.5 m, speed * 0.3 s)` and separate [`PedOrderBudget`].
    pub fn plan(
        &mut self,
        s: &LocoSettings,
        i: &LocoInput,
        budget: &mut PedOrderBudget,
        tier: PedOrderTier,
    ) -> LocoPlan {
        let err = [
            i.pos[0] - i.here[0],
            i.pos[1] - i.here[1],
            i.pos[2] - i.here[2],
        ];
        let err_m = (err[0] * err[0] + err[1] * err[1] + err[2] * err[2]).sqrt();
        let off_xy = err[0].hypot(err[1]);
        let v = speed_xy(i.vel);
        let speed_3d = (i.vel[0] * i.vel[0] + i.vel[1] * i.vel[1] + i.vel[2] * i.vel[2]).sqrt();
        let snap_threshold_m = correction_threshold_m(speed_3d);
        let dt_s = sanitize_dt(i.dt_s);

        let mbr_moving = i
            .remote_mbr
            .is_some_and(|m| m.is_finite() && m >= crate::ped::state::PedGait::WALK_MIN_MBR);
        self.moving = if self.moving {
            v >= MOVING_OFF_MPS || (v >= 0.15 && mbr_moving)
        } else {
            v >= MOVING_ON_MPS
        };

        let mut plan = LocoPlan {
            err_m,
            snap_threshold_m,
            remote_mbr: i.remote_mbr,
            ..LocoPlan::default()
        };

        if i.task_ended && self.order.is_some() && (self.moving || off_xy > ARRIVE_M) {
            self.task_ended_streak = self.task_ended_streak.saturating_add(1);
            if self.task_ended_streak >= TASK_ENDED_CONFIRM_FRAMES {
                self.order = None;
                self.task_ended_streak = 0;
                plan.task_restarted = true;
            }
        } else {
            self.task_ended_streak = 0;
        }

        let snap = if i.snapped {
            Some(SnapReason::Jumped)
        } else if !err_m.is_finite() || err_m > snap_threshold_m {
            Some(SnapReason::Far)
        } else if self.stuck(s, i, err_m, off_xy) {
            Some(SnapReason::Stuck)
        } else {
            None
        };

        if let Some(why) = snap {
            self.forget();
            self.last_task = None;
            plan.snap = Some(why);
            if self.moving && v > 1e-3 {
                let raw_dir = [i.vel[0] / v, i.vel[1] / v];
                self.dir_ema = Some(raw_dir);
                let dir_deg = heading_of(raw_dir);
                let lead = lead_point(s, i.pos, i.vel);
                let horiz = horizon_m(s, v);
                let target = [
                    lead[0] + raw_dir[0] * horiz,
                    lead[1] + raw_dir[1] * horiz,
                    lead[2],
                ];
                plan.speed = Some(v);
                if budget.take(i.frame, tier) {
                    self.order = Some(ActiveOrder {
                        frame: i.frame,
                        origin: lead,
                        target,
                        dir: raw_dir,
                        dir_deg,
                        moving: true,
                    });
                    self.last_task = Some(i.frame);
                    plan.go = Some(GoOrder {
                        target,
                        heading_deg: None,
                    });
                } else {
                    plan.deferred = true;
                }
            } else {
                plan.speed = Some(0.0);
            }
            return plan;
        }

        let free = self
            .last_task
            .is_none_or(|f| i.frame.saturating_sub(f) >= u64::from(s.min_frames));
        let copy_animating = is_copy_animating(i.actual_speed_mps, i.actual_mbr);

        if self.moving && v > 1e-3 {
            self.turn_since = None;
            self.turn_achieve = None;
            let raw_dir = [i.vel[0] / v, i.vel[1] / v];
            let dir_xy = self.update_dir_ema(raw_dir);
            let dir_deg = heading_of(dir_xy);
            let along = err[0] * raw_dir[0] + err[1] * raw_dir[1];
            let spd = target_speed_mps(s, v, along);
            plan.speed = Some(spd);
            // Boost locomotion move rate when lagging at sprint speed, or whenever live telemetry
            // shows the copy moving slower than a running/sprinting remote while trailing.
            let trailing_slower = along > SPRINT_RATE_ALONG_M
                && v >= s.run_mps
                && i.actual_speed_mps
                    .is_some_and(|actual| actual.is_finite() && actual < v * 0.92);
            let rate_speed = if trailing_slower {
                spd.max(s.sprint_mps)
            } else {
                spd
            };
            plan.move_rate = sprint_move_rate(s, rate_speed, along);

            let lead = lead_point(s, i.pos, i.vel);
            let horiz = horizon_m(s, v);
            let renew = match self.order {
                None => true,
                Some(o) if !o.moving => true,
                Some(o) => {
                    let turned = heading_delta_deg(o.dir_deg, dir_deg).abs() > s.renew_deg;
                    let remaining_proj =
                        (o.target[0] - i.here[0]) * o.dir[0] + (o.target[1] - i.here[1]) * o.dir[1];
                    let half_horizon = remaining_proj < 0.5 * horiz;
                    let dx = lead[0] - o.origin[0];
                    let dy = lead[1] - o.origin[1];
                    let lateral_err = (dx * (-o.dir[1]) + dy * o.dir[0]).abs();
                    turned || half_horizon || lateral_err > s.renew_m
                }
            };
            if renew && free {
                if budget.take(i.frame, tier) {
                    let ahead =
                        (lead[0] - i.here[0]) * dir_xy[0] + (lead[1] - i.here[1]) * dir_xy[1];
                    let dist_from_lead = horiz + (-ahead).max(0.0);
                    let target = [
                        lead[0] + dir_xy[0] * dist_from_lead,
                        lead[1] + dir_xy[1] * dist_from_lead,
                        lead[2],
                    ];
                    self.order = Some(ActiveOrder {
                        frame: i.frame,
                        origin: lead,
                        target,
                        dir: dir_xy,
                        dir_deg,
                        moving: true,
                    });
                    self.last_task = Some(i.frame);
                    self.task_ended_streak = 0;
                    plan.go = Some(GoOrder {
                        target,
                        heading_deg: None,
                    });
                } else {
                    plan.deferred = true;
                }
            }
            let settled_order = self
                .order
                .is_some_and(|o| i.frame.saturating_sub(o.frame) >= CONVERGE_MIN_ORDER_AGE_FRAMES);
            if copy_animating
                && settled_order
                && plan.go.is_none()
                && !plan.task_restarted
                && !i.task_ended
            {
                plan.converge = soft_converge(s, i.here, i.pos, dt_s);
            }
            return plan;
        }

        // Standing path.
        self.dir_ema = None;
        let walking_order = self.order.is_some_and(|o| o.moving);

        if off_xy <= ARRIVE_M {
            if walking_order {
                self.order = None;
                self.task_ended_streak = 0;
                self.turn_since = None;
                self.turn_achieve = None;
                plan.speed = Some(0.0);
            }
        } else {
            let stop_speed = if off_xy > RUN_TO_STAND_M {
                s.run_mps
            } else {
                s.walk_mps
            };
            plan.speed = Some(stop_speed);
            let renew = match self.order {
                None => true,
                Some(o) if o.moving => true,
                Some(o) => dist_xy(i.pos, o.origin) > ARRIVE_M,
            };
            if renew {
                if !free && !walking_order {
                    return plan;
                }
                if budget.take(i.frame, tier) {
                    let rad = i.heading_deg.to_radians();
                    let dir = [-rad.sin(), rad.cos()];
                    self.order = Some(ActiveOrder {
                        frame: i.frame,
                        origin: i.pos,
                        target: i.pos,
                        dir,
                        dir_deg: i.heading_deg,
                        moving: false,
                    });
                    self.last_task = Some(i.frame);
                    self.task_ended_streak = 0;
                    self.turn_since = None;
                    self.turn_achieve = None;
                    plan.go = Some(GoOrder {
                        target: i.pos,
                        heading_deg: Some(i.heading_deg),
                    });
                } else {
                    plan.deferred = true;
                }
                return plan;
            }
            let settled_order = self
                .order
                .is_some_and(|o| i.frame.saturating_sub(o.frame) >= CONVERGE_MIN_ORDER_AGE_FRAMES);
            if copy_animating && settled_order && !plan.task_restarted && !i.task_ended {
                plan.converge = soft_converge(s, i.here, i.pos, dt_s);
            }
        }

        // Standing 3-step heading escalation.
        if off_xy <= ARRIVE_M + 0.4 {
            let delta_deg = heading_delta_deg(i.here_heading_deg, i.heading_deg);
            let off_deg = delta_deg.abs();
            let since_go = self
                .order
                .map_or(u64::MAX, |o| i.frame.saturating_sub(o.frame));
            if off_deg <= s.turn_deg {
                self.turn_since = None;
                self.turn_achieve = None;
                return plan;
            }
            if since_go < TURN_AFTER_GO_FRAMES {
                self.turn_since = None;
                return plan;
            }
            let started = match self.turn_since {
                Some((f, target_h))
                    if heading_delta_deg(target_h, i.heading_deg).abs() <= s.turn_deg =>
                {
                    f
                }
                _ => {
                    self.turn_since = Some((i.frame, i.heading_deg));
                    self.turn_achieve = None;
                    i.frame
                }
            };
            let elapsed = i.frame.saturating_sub(started);
            if elapsed >= TURN_STEP2_FRAMES {
                let max_step_deg = (TURN_SLEW_RAD_PER_S * dt_s).to_degrees();
                let step_deg = delta_deg.clamp(-max_step_deg, max_step_deg);
                let next_deg = (i.here_heading_deg + step_deg).rem_euclid(360.0);
                plan.turn = Some(TurnOrder::Slew(next_deg));
            } else if elapsed >= TURN_STEP1_FRAMES && off_deg > TURN_STEP1_DEG.max(s.turn_deg) {
                let again = self.turn_achieve.is_none_or(|(f, h)| {
                    i.frame.saturating_sub(f) >= TURN_RETRY_FRAMES
                        || heading_delta_deg(h, i.heading_deg).abs() > s.turn_deg
                });
                if again && free {
                    if budget.take(i.frame, tier) {
                        self.turn_achieve = Some((i.frame, i.heading_deg));
                        self.last_task = Some(i.frame);
                        plan.turn = Some(TurnOrder::Achieve(i.heading_deg));
                    } else {
                        plan.deferred = true;
                    }
                }
            } else {
                plan.turn = Some(TurnOrder::Desired(i.heading_deg));
            }
        }
        plan
    }
}
