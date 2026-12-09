// SPDX-License-Identifier: GPL-3.0-or-later
//! Locomotion for co-op copies: walk friends' and traffic people's copies with game tasks
//! (far-horizon go-straight with `40000.0` no-heading sentinel while moving, `SET_PED_DESIRED_MOVE_BLEND_RATIO`
//! pacing via verified engine `SpeedToMBR` (`0x051F7CD0`) or our 3-point map, bounded sprint
//! move-rate override catch-up, tiny animating-only light position trim, immediate post-snap recovery,
//! and 3-step standing heading escalation).
//! Pure logic only; game calls stay in `hook.rs`.
//!
//! Per frame and copy, [`Walker::plan`] says what to do:
//! - **snap** only when they jumped, the copy is more than `snap_m` off, or it made no progress for
//!   `stuck_frames` frames while at least [`STUCK_MIN_M`] off — and if moving, immediately issues a
//!   fresh moving go-straight order and preserves speed on the very same frame (no snap-freeze loop);
//! - a **go-straight order** projected `max(horizon_s * v, horizon_min_m)` ahead along a smoothed
//!   travel direction (`final_heading = None` -> `40000.0` sentinel while moving; real heading only
//!   when stopping), renewed only on direction turn (`> renew_deg`), remaining forward projection
//!   `< 0.5 * horizon`, lateral cross-track drift (`> renew_m`), confirmed task interruption
//!   (`GET_SCRIPT_TASK_STATUS >= 3` for [`TASK_ENDED_CONFIRM_FRAMES`] frames), or start/stop transitions;
//! - the **speed** (`m/s`) the copy should move at this frame (`clamp(v + catchup * along, 0.5*v,
//!   min(9.5, 1.4*v + 1.0))`), converted to MoveBlendRatio (`0..=3`) via engine `SpeedToMBR`
//!   (`0x051F7CD0`) or our piecewise blend map ([`blend_for_speed`] / [`pick_blend`]) and applied
//!   through `TASK::SET_PED_DESIRED_MOVE_BLEND_RATIO`, plus bounded sprint move-rate catch-up
//!   (`SET_PED_MOVE_RATE_OVERRIDE`, `<= 1.15x`);
//! - **tiny animating-only position trim** (`<= converge_base_m <= 0.05 m/f`, applied via light
//!   `CEntity::SetPosition(..., bWarp=0)`), gated to active settled orders while the copy is actually
//!   moving/animating — never while idle, restarting, or stuck;
//! - **standing**: clean stop (`0.0 m/s`) without an extra step when already within [`ARRIVE_M`],
//!   and 3-step standing turn escalation (`SET_PED_DESIRED_HEADING` -> `TASK_ACHIEVE_HEADING` ->
//!   slewed `SET_ENTITY_HEADING`).
//!
//! Orders are rationed across all copies by [`Budget`]; [`Stats`] makes the `"Co-op: walk:"` lines.

use std::sync::Mutex;

/// Standing: this close (m, flat) to where they stand counts as there.
pub const ARRIVE_M: f32 = 0.45;
/// They start walking above this speed (m/s) and stand again below [`MOVING_OFF_MPS`].
pub const MOVING_ON_MPS: f32 = 0.35;
pub const MOVING_OFF_MPS: f32 = 0.25;
/// "No progress" only counts this far (m) off them, and once the copy's order is `stuck_frames` old.
pub const STUCK_MIN_M: f32 = 2.0;
/// Moving less than this (m) over `stuck_frames` frames is no progress.
pub const STUCK_MOVE_M: f32 = 0.1;
/// Standing further off than this (m): the copy runs there instead of walking.
pub const RUN_TO_STAND_M: f32 = 3.0;
/// Verified "no final heading" sentinel for `TASK_GO_STRAIGHT_TO_COORD` (`0x0615B728`).
pub const GO_STRAIGHT_NO_HEADING: f32 = 40000.0;
/// Verified `GET_SCRIPT_TASK_STATUS` command IDs (`1-locomotion.txt`).
pub const CMD_ID_GO_STRAIGHT: u32 = 0x4E;
pub const CMD_ID_ACHIEVE_HEADING: u32 = 0x02;
/// Exponential smoothing factor for moving travel direction (NOTES §1.2 Cause 4).
pub const DIR_EMA_ALPHA: f32 = 0.4;
/// Minimum effective error (m) before soft convergence writes a position nudge.
pub const CONVERGE_MIN_M: f32 = 0.05;
/// Hard per-frame cap (m) on soft position convergence: convergence trims drift, never drags a copy.
pub const CONVERGE_MAX_STEP_M: f32 = 0.05;
/// Vertical error below this (m) is left to the game's own ground IK/physics.
pub const CONVERGE_Z_DEADBAND_M: f32 = 0.25;
/// Minimum age (frames) of an active order before soft convergence may nudge position.
pub const CONVERGE_MIN_ORDER_AGE_FRAMES: u64 = 2;
/// Live entity speed (m/s) or current MBR floor proving the copy is actually moving/animating.
pub const CONVERGE_MIN_ACTUAL_SPEED_MPS: f32 = 0.25;
pub const CONVERGE_MIN_MBR: f32 = 0.25;
/// Consecutive frames of `GET_SCRIPT_TASK_STATUS >= 3` required to treat a task as interrupted.
pub const TASK_ENDED_CONFIRM_FRAMES: u8 = 2;
/// Maximum snap distance (m) for which `SET_ENTITY_COORDS_NO_OFFSET` (`keep_tasks = 1`) preserves tasks.
pub const NO_OFFSET_SNAP_MAX_M: f32 = 20.0;
/// Lag along track (m) above which sprint move-rate boost begins ramping in.
pub const SPRINT_RATE_ALONG_M: f32 = 0.8;
/// Verified engine ceiling for `PED::SET_PED_MOVE_RATE_OVERRIDE` (`0x04BE35C0`, `.rdata` `0x0616264C`).
pub const SPRINT_RATE_ENGINE_MAX: f32 = 1.15;
/// Upper ceiling for target catch-up speed (m/s) fed to travel speed.
pub const MAX_TARGET_SPEED_MPS: f32 = 9.5;
/// Achieve-heading: the game gives up after this long (ms, NOTES §1.2 Cause 7).
pub const TURN_TIMEOUT_MS: i32 = 1000;
/// After a stopping go-straight order (which aligns heading on arrival), wait this many frames
/// before running standalone standing heading correction.
pub const TURN_AFTER_GO_FRAMES: u64 = 15;
/// Step 1 (`TASK_ACHIEVE_HEADING`): escalate after this many frames if still > [`TURN_STEP1_DEG`] off.
pub const TURN_STEP1_FRAMES: u64 = 10;
pub const TURN_STEP1_DEG: f32 = 15.0;
/// Step 2 (`SET_ENTITY_HEADING` slew): escalate after this many frames if still > `turn_deg` off.
pub const TURN_STEP2_FRAMES: u64 = 25;
/// Minimum frames between `TASK_ACHIEVE_HEADING` retries for the same target heading.
pub const TURN_RETRY_FRAMES: u64 = 30;
/// Step 2 smooth yaw slew rate (rad/s, ~230 deg/s).
pub const TURN_SLEW_RAD_PER_S: f32 = 4.0;
/// Go-straight's float at +0x1C, as ViceOnline passes it.
pub const SLIDE_M: f32 = 0.25;
/// Default frame delta time (60 Hz) when not measured.
pub const DEFAULT_DT_S: f32 = 1.0 / 60.0;

// ---- Traffic pedestrian classification & smooth non-walking drive (pure logic) ----

/// Horizontal speed (m/s) above which a traffic ped cannot be followed by walking tasks
/// and enters [`TrafficPedClass::FastMoving`].
pub const TRAFFIC_FAST_ENTER_MPS: f32 = 7.5;
/// Horizontal speed (m/s) at or below which a [`TrafficPedClass::FastMoving`] ped may hand back
/// to [`TrafficPedClass::Walking`] after [`TRAFFIC_SLOW_CONFIRM_FRAMES`] calm frames.
pub const TRAFFIC_FAST_EXIT_MPS: f32 = 6.2;
/// Vertical speed (m/s) indicating an airborne, falling, or launched traffic ped.
pub const TRAFFIC_AIR_ENTER_VZ_MPS: f32 = 3.5;
/// Vertical speed (m/s) at or below which an airborne ped is back on the ground.
pub const TRAFFIC_AIR_EXIT_VZ_MPS: f32 = 1.5;
/// Sudden horizontal acceleration (m/s^2) + speed floor (m/s) indicating a thrown / car-struck ped.
pub const TRAFFIC_THROWN_ACCEL_MPS2: f32 = 45.0;
pub const TRAFFIC_THROWN_MIN_MPS: f32 = 6.5;
/// Consecutive calm frames required before handing a fast-moving traffic ped back to the walker.
pub const TRAFFIC_SLOW_CONFIRM_FRAMES: u8 = 4;
/// Panicked fleeing runner horizontal speed floor (m/s) within [`TrafficPedClass::Walking`].
pub const TRAFFIC_PANIC_RUN_MPS: f32 = 4.5;
/// Calmer traffic-only renewal floors so 25+ traffic copies do not churn orders unnecessarily.
pub const TRAFFIC_MIN_FRAMES: u32 = 12;
pub const TRAFFIC_PANIC_MIN_FRAMES: u32 = 14;
pub const TRAFFIC_RENEW_DEG: f32 = 25.0;
pub const TRAFFIC_RENEW_M: f32 = 2.0;
/// Panicked runner snap floor (m) when actively fleeing so obstacle detours do not snap early.
pub const TRAFFIC_PANIC_SNAP_M: f32 = 8.0;
/// Panicked runner lag threshold (m) where bounded sprint move-rate boost begins ramping in.
pub const TRAFFIC_PANIC_RATE_ALONG_M: f32 = 0.4;
/// Emergency snap ceilings (m) for smoothly-driven fast-moving and ragdolling traffic copies.
pub const TRAFFIC_FAST_SNAP_M: f32 = 18.0;
pub const TRAFFIC_RAGDOLL_SNAP_M: f32 = 20.0;
/// Spawn placement tolerance (m): a newly spawned copy already within this of target skips `Snap::Jumped`.
pub const TRAFFIC_SPAWN_SNAP_IGNORE_M: f32 = 2.0;
/// Live-vehicle correlation thresholds for detecting traffic peds riding inside a vehicle.
pub const TRAFFIC_VEH_MATCH_XY_M: f32 = 2.6;
pub const TRAFFIC_VEH_MATCH_Z_M: f32 = 2.0;
pub const TRAFFIC_VEH_KEEP_XY_M: f32 = 3.2;
pub const TRAFFIC_VEH_MIN_SPEED_MPS: f32 = 2.5;
pub const TRAFFIC_VEH_PED_MIN_MPS: f32 = 2.0;
/// Sustained smooth car-like speed (m/s) for this many frames without a matched vehicle still
/// classifies a non-ragdolling level-moving ped as riding a vehicle (e.g. car outside ring).
pub const TRAFFIC_VEH_SUSTAINED_MPS: f32 = 11.5;
pub const TRAFFIC_VEH_SUSTAINED_FRAMES: u8 = 24;
pub const TRAFFIC_VEH_EXIT_MPS: f32 = 5.0;
pub const TRAFFIC_VEH_EXIT_FRAMES: u8 = 5;
/// Fast-moving exponential position-follow time constants (s): tighter when far to avoid lag snaps.
pub const TRAFFIC_FAST_TAU_NEAR_S: f32 = 0.08;
pub const TRAFFIC_FAST_TAU_FAR_S: f32 = 0.05;
/// Heading slew rate (rad/s) while smoothly driving an upright fast-moving traffic ped.
pub const TRAFFIC_FAST_TURN_RAD_PER_S: f32 = 8.0;

/// Tuning, from `[coop] loco*` in `GotTwoApples.ini` (read again on Ctrl+F7).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Walk copies with go-straight orders and continuous pace (`false`: friends follow a hidden
    /// leader and traffic people get the older walk orders, as before).
    pub enabled: bool,
    /// Predicted base lead time (ms) plus per-(m/s) term.
    pub lead_ms: u32,
    pub lead_speed_ms: u32,
    /// Moving go-straight target horizon multiplier: `max(horizon_s * v, horizon_min_m)`.
    pub horizon_s: f32,
    /// Minimum moving waypoint distance ahead (m) so the ped never brakes for arrival.
    pub horizon_min_m: f32,
    /// Renew moving order when predicted position drifts laterally farther than this (m) from the ordered ray.
    pub renew_m: f32,
    /// Renew moving order when travel direction turns more than this (degrees).
    pub renew_deg: f32,
    /// Minimum frames between normal task renewals for the same copy.
    pub min_frames: u32,
    /// Standing: heading deadband (degrees) past which the 3-step turn escalation engages.
    pub turn_deg: f32,
    /// Put the copy where they are past this error (m) ...
    pub snap_m: f32,
    /// ... or after this many frames without progress.
    pub stuck_frames: u32,
    /// Task orders for all copies together in one frame (friends may use all, traffic all but a quarter).
    pub orders_per_frame: u32,
    /// Fallback walk, run and sprint speeds (m/s) for the 1 / 2 / 3 blend map.
    pub walk_mps: f32,
    pub run_mps: f32,
    pub sprint_mps: f32,
    /// Catch-up along their way: m/s faster per metre behind (slower per metre ahead).
    pub catchup: f32,
    /// Soft per-frame light position-trim gain (`0` disables soft convergence).
    pub converge_gain: f32,
    /// Hard max soft convergence step per frame (m, capped at [`CONVERGE_MAX_STEP_M`]).
    pub converge_base_m: f32,
    /// Max locomotion move-rate boost while sprinting & lagging (`1.0` disables; engine cap `1.15`).
    pub sprint_rate_max: f32,
    /// Convert m/s -> MoveBlendRatio via verified engine `SpeedToMBR` (`0x051F7CD0`, guarded by
    /// [`pick_blend`] fallback) instead of our 3-point walk/run/sprint map. Both paths pace through
    /// `TASK::SET_PED_DESIRED_MOVE_BLEND_RATIO`.
    pub game_blend: bool,
}

impl Settings {
    pub const DEFAULT: Settings = Settings {
        enabled: true,
        lead_ms: 120,
        lead_speed_ms: 25,
        horizon_s: 2.0,
        horizon_min_m: 8.0,
        renew_m: 1.5,
        renew_deg: 20.0,
        min_frames: 8,
        turn_deg: 12.0,
        snap_m: 6.0,
        stuck_frames: 16,
        orders_per_frame: 6,
        walk_mps: 1.5,
        run_mps: 4.0,
        sprint_mps: 7.0,
        catchup: 0.6,
        converge_gain: 0.05,
        converge_base_m: 0.03,
        sprint_rate_max: 1.12,
        game_blend: true,
    };

    /// Every value inside its sane range (out of range: the nearest end; not a number: the
    /// default), `walk_mps < run_mps < sprint_mps`.
    pub fn clamped(self) -> Self {
        let d = Self::DEFAULT;
        let f = |v: f32, lo: f32, hi: f32, def: f32| if v.is_finite() { v.clamp(lo, hi) } else { def };
        let walk_mps = f(self.walk_mps, 0.5, 3.0, d.walk_mps);
        let run_mps = f(self.run_mps, 2.0, 8.0, d.run_mps).max(walk_mps + 0.5);
        let sprint_mps = f(self.sprint_mps, 4.0, 12.0, d.sprint_mps).max(run_mps + 0.5);
        Settings {
            enabled: self.enabled,
            lead_ms: self.lead_ms.min(1000),
            lead_speed_ms: self.lead_speed_ms.min(500),
            horizon_s: f(self.horizon_s, 0.8, 4.0, d.horizon_s),
            horizon_min_m: f(self.horizon_min_m, 3.0, 16.0, d.horizon_min_m),
            renew_m: f(self.renew_m, 0.25, 10.0, d.renew_m),
            renew_deg: f(self.renew_deg, 2.0, 90.0, d.renew_deg),
            min_frames: self.min_frames.clamp(1, 60),
            turn_deg: f(self.turn_deg, 5.0, 45.0, d.turn_deg),
            snap_m: f(self.snap_m, 2.0, 50.0, d.snap_m),
            stuck_frames: self.stuck_frames.clamp(4, 240),
            orders_per_frame: self.orders_per_frame.clamp(1, 64),
            walk_mps,
            run_mps,
            sprint_mps,
            catchup: f(self.catchup, 0.0, 1.5, d.catchup),
            converge_gain: f(self.converge_gain, 0.0, 0.15, d.converge_gain),
            converge_base_m: f(self.converge_base_m, 0.0, CONVERGE_MAX_STEP_M, d.converge_base_m),
            sprint_rate_max: f(self.sprint_rate_max, 1.0, SPRINT_RATE_ENGINE_MAX, d.sprint_rate_max),
            game_blend: self.game_blend,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

static SETTINGS: Mutex<Settings> = Mutex::new(Settings::DEFAULT);

/// Sets the tuning (config load and Ctrl+F7 reload).
pub fn set_settings(s: Settings) {
    *SETTINGS.lock().unwrap_or_else(|e| e.into_inner()) = s.clamped();
}

/// The tuning in use.
pub fn settings() -> Settings {
    *SETTINGS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Flat speed (m/s).
pub fn speed_xy(v: [f32; 3]) -> f32 {
    v[0].hypot(v[1])
}

/// The game heading (degrees) of a flat direction: heading `h` faces `(-sin h, cos h)`.
pub fn heading_of(dir: [f32; 2]) -> f32 {
    (-dir[0]).atan2(dir[1]).to_degrees()
}

/// Smallest signed difference `to - from` between two headings, in degrees.
pub fn heading_delta_deg(from: f32, to: f32) -> f32 {
    (to - from + 540.0).rem_euclid(360.0) - 180.0
}

fn dist_xy(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn sanitize_dt(dt_s: f32) -> f32 {
    if dt_s.is_finite() && dt_s > 0.0 {
        dt_s.clamp(1.0 / 240.0, 0.1)
    } else {
        DEFAULT_DT_S
    }
}

/// How far ahead (s) of them the predicted lead point is at this speed.
pub fn lead_time_s(s: &Settings, speed: f32) -> f32 {
    (s.lead_ms as f32 + s.lead_speed_ms as f32 * speed.max(0.0)) / 1000.0
}

/// Where they will be a moment from now: their position carried along their flat velocity.
pub fn lead_point(s: &Settings, pos: [f32; 3], vel: [f32; 3]) -> [f32; 3] {
    let t = lead_time_s(s, speed_xy(vel));
    [pos[0] + vel[0] * t, pos[1] + vel[1] * t, pos[2]]
}

/// Moving waypoint horizon distance (m) ahead of the predicted position.
pub fn horizon_m(s: &Settings, speed: f32) -> f32 {
    let v = if speed.is_finite() { speed.max(0.0) } else { 0.0 };
    (s.horizon_s * v).max(s.horizon_min_m)
}

/// Target speed (m/s) with along-track catch-up headroom (NOTES §1.2 Cause 2 & §1.3):
/// `clamp(v + catchup * along, 0.5 * v, min(9.5, 1.4 * v + 1.0))`.
pub fn target_speed_mps(s: &Settings, speed: f32, along: f32) -> f32 {
    let v = if speed.is_finite() { speed.max(0.0) } else { 0.0 };
    if v <= 0.0 {
        return 0.0;
    }
    let along = if along.is_finite() { along } else { 0.0 };
    let lo = 0.5 * v;
    let hi = (1.4 * v + 1.0).min(MAX_TARGET_SPEED_MPS).max(lo);
    (v + s.catchup * along).clamp(lo, hi)
}

/// Bounded sprint locomotion move-rate catch-up when lagging `> SPRINT_RATE_ALONG_M` near/above
/// sprint speed (where `SET_PED_DESIRED_MOVE_BLEND_RATIO` saturates at `3.0`).
pub fn sprint_move_rate(s: &Settings, target_speed: f32, along: f32) -> Option<f32> {
    if s.sprint_rate_max <= 1.0
        || !along.is_finite()
        || !target_speed.is_finite()
        || along <= SPRINT_RATE_ALONG_M
        || target_speed < s.sprint_mps * 0.85
    {
        return None;
    }
    let t = ((along - SPRINT_RATE_ALONG_M) / 2.0).clamp(0.0, 1.0);
    let max_rate = s.sprint_rate_max.min(SPRINT_RATE_ENGINE_MAX);
    Some(1.0 + (max_rate - 1.0) * t)
}

/// True when live telemetry confirms the copy is actually moving or animating (never push blind!).
pub fn is_copy_animating(actual_speed_mps: Option<f32>, actual_mbr: Option<f32>) -> bool {
    actual_mbr.is_some_and(|m| m.is_finite() && m >= CONVERGE_MIN_MBR)
        || actual_speed_mps.is_some_and(|v| v.is_finite() && v >= CONVERGE_MIN_ACTUAL_SPEED_MPS)
}

/// Strictly bounded per-frame soft position trim (applied via light `CEntity::SetPosition(..., bWarp=0)`
/// ONLY while the copy is actively moving/animating). Always capped at `converge_base_m <= 0.05 m/f`
/// regardless of frame rate or error size so convergence can never drag an idle copy across the ground.
pub fn soft_converge(s: &Settings, here: [f32; 3], pos: [f32; 3], dt_s: f32) -> Option<Converge> {
    if s.converge_gain <= 0.0 || s.converge_base_m <= 0.0 {
        return None;
    }
    let err = [pos[0] - here[0], pos[1] - here[1], pos[2] - here[2]];
    if !err.iter().all(|v| v.is_finite()) {
        return None;
    }
    let dz = if err[2].abs() >= CONVERGE_Z_DEADBAND_M { err[2] } else { 0.0 };
    let eff_err = (err[0] * err[0] + err[1] * err[1] + dz * dz).sqrt();
    if eff_err <= CONVERGE_MIN_M {
        return None;
    }
    let dt_scale = (sanitize_dt(dt_s) * 60.0).clamp(0.25, 2.0);
    let max_step = s.converge_base_m.min(CONVERGE_MAX_STEP_M);
    let step = (eff_err * s.converge_gain * dt_scale).min(max_step).min(eff_err * 0.5);
    if step <= 1e-4 {
        return None;
    }
    let frac = step / eff_err;
    Some(Converge {
        pos: [here[0] + err[0] * frac, here[1] + err[1] * frac, here[2] + dz * frac],
        step_m: step,
    })
}

/// Continuous move blend ratio for a speed (m/s): 0-1 up to walking, 1-2 up to running, 2-3 up
/// to sprinting, 3 above (piecewise linear between the gait speeds).
pub fn blend_for_speed(s: &Settings, v: f32) -> f32 {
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

/// The MoveBlendRatio to use for `speed` (m/s): engine `SpeedToMBR_inner` (`game`) when sane,
/// else our piecewise map [`blend_for_speed`]. Rejects NaN, out-of-range, zeroed blends at moving
/// speeds, and spurious high/sprint-floor blends (`> 1.8`, e.g. `SpeedToMBR`'s `2.001` null-loco
/// fallback) at slow walking speeds. Returns `(blend, from_game)`.
pub fn pick_blend(s: &Settings, speed: f32, game: Option<f32>) -> (f32, bool) {
    if !speed.is_finite() || speed <= 0.0 {
        return match game {
            Some(g) if g.is_finite() && (0.0..=0.05).contains(&g) => (0.0, true),
            _ => (0.0, false),
        };
    }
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
}

/// Task orders given this frame, for all copies together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Budget {
    frame: u64,
    used: u32,
}

impl Budget {
    pub const fn new() -> Self {
        Budget { frame: 0, used: 0 }
    }

    /// One order more this frame? Friends' copies may use all `cap`, traffic all but a quarter
    /// (they are walked first in a frame and must leave room for friends).
    pub fn take(&mut self, frame: u64, cap: u32, friend: bool) -> bool {
        if frame != self.frame {
            self.frame = frame;
            self.used = 0;
        }
        let cap = cap.max(1);
        let limit = if friend { cap } else { (cap - cap / 4).max(1) };
        if self.used < limit {
            self.used += 1;
            true
        } else {
            false
        }
    }
}

/// What one copy should follow this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Input {
    /// Frame counter (one step per game frame).
    pub frame: u64,
    /// Elapsed seconds since the previous frame (clamped in [`Walker::plan`]).
    pub dt_s: f32,
    /// Where they are, how they move and which way they face (the drawn state).
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading_deg: f32,
    /// Where the copy is and which way it faces.
    pub here: [f32; 3],
    pub here_heading_deg: f32,
    /// They jumped (a teleport) or just appeared.
    pub snapped: bool,
    /// `GET_SCRIPT_TASK_STATUS(&h, 0x4E) >= 3`: the go-straight task ended or was hijacked.
    pub task_ended: bool,
    /// Copy's live flat entity speed (m/s) from `GET_ENTITY_SPEED_VECTOR` (used to gate convergence & log diagnostics).
    pub actual_speed_mps: Option<f32>,
    /// Copy's live current MoveBlendRatio (`0..=3`) from `GET_PED_CURRENT_MOVE_BLEND_RATIO`.
    pub actual_mbr: Option<f32>,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            frame: 0,
            dt_s: DEFAULT_DT_S,
            pos: [0.0; 3],
            vel: [0.0; 3],
            heading_deg: 0.0,
            here: [0.0; 3],
            here_heading_deg: 0.0,
            snapped: false,
            task_ended: false,
            actual_speed_mps: None,
            actual_mbr: None,
        }
    }
}

/// Why a copy is put where they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snap {
    Jumped,
    Far,
    Stuck,
}

impl Snap {
    pub fn word(self) -> &'static str {
        match self {
            Snap::Jumped => "they jumped",
            Snap::Far => "too far off",
            Snap::Stuck => "no progress",
        }
    }
}

/// A go-straight order: to `target`, optionally turning to `heading_deg` on arrival
/// (`None` while moving -> passes the engine's `40000.0` no-heading sentinel).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Go {
    pub target: [f32; 3],
    pub heading_deg: Option<f32>,
}

/// Bounded soft position trim (light `CEntity::SetPosition`, never `CPed::TeleportInner`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Converge {
    pub pos: [f32; 3],
    pub step_m: f32,
}

/// 3-step standing heading escalation (NOTES §1.2 Cause 7, all headings in degrees here).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Turn {
    /// Step 0 (immediate): `PED::SET_PED_DESIRED_HEADING` — smooth upper/lower body turn, zero task churn.
    Desired(f32),
    /// Step 1 (after 10 frames if still > 15 deg off): `TASK::TASK_ACHIEVE_HEADING` (1000 ms).
    Achieve(f32),
    /// Step 2 (after 25 frames if still > `turn_deg` off): slewed `ENTITY::SET_ENTITY_HEADING` at 4 rad/s.
    Slew(f32),
}

/// What to do to one copy this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Plan {
    /// Put it where they are (if moving, `go` and `speed` are ALSO set for immediate same-frame recovery).
    pub snap: Option<Snap>,
    pub go: Option<Go>,
    /// Standing heading correction (3-step escalation).
    pub turn: Option<Turn>,
    /// Desired speed (m/s) for this frame (`None`: leave it).
    pub speed: Option<f32>,
    /// Bounded soft position correction (`None` on a snap frame or when within deadband).
    pub converge: Option<Converge>,
    /// Optional sprint locomotion move-rate boost (`1.0..=sprint_rate_max`).
    pub move_rate: Option<f32>,
    /// A script task order was due but the frame's budget was spent: asked again next frame.
    pub deferred: bool,
    /// 3D distance between the copy and them (m).
    pub err_m: f32,
    /// True if an interrupted go-straight task (`Input::task_ended`) was cleared this frame.
    pub task_restarted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Order {
    frame: u64,
    /// Ray origin (predicted lead point when moving, or stand point when standing).
    origin: [f32; 3],
    /// Where the copy was sent (far horizon when moving, or stand point when standing).
    target: [f32; 3],
    /// Unit flat travel direction of the ordered ray.
    dir: [f32; 2],
    dir_deg: f32,
    moving: bool,
}

/// The walk state of one copy.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Walker {
    moving: bool,
    order: Option<Order>,
    /// Smoothed moving travel direction unit vector (`alpha = 0.4`).
    dir_ema: Option<[f32; 2]>,
    /// Frame of the copy's last script task order (`Go` or `Turn::Achieve`).
    last_task: Option<u64>,
    /// Standing turn escalation start: `(frame_started, target_heading_deg)`.
    turn_since: Option<(u64, f32)>,
    /// Last `TASK_ACHIEVE_HEADING` order: `(frame, target_heading_deg)`.
    turn_achieve: Option<(u64, f32)>,
    stuck_ref: Option<[f32; 3]>,
    stuck_frames: u32,
    /// Consecutive frames reporting `GET_SCRIPT_TASK_STATUS >= 3` on the current active order.
    task_ended_streak: u8,
}

impl Walker {
    /// Its task was replaced (a shot, an emote, a fall, a snap): the next frame orders afresh.
    /// Keeps `last_task` so an engine-rejected task cannot spam every single frame.
    pub fn forget(&mut self) {
        self.order = None;
        self.dir_ema = None;
        self.turn_since = None;
        self.turn_achieve = None;
        self.stuck_ref = None;
        self.stuck_frames = 0;
        self.task_ended_streak = 0;
    }

    /// Hands control back to the walker after a non-walking class (`FastMoving`, `Ragdoll`,
    /// `Vehicle`): clears stale orders and unlocks immediate ordering on the handback frame.
    pub fn reset_handback(&mut self) {
        self.forget();
        self.last_task = None;
    }

    /// A go-straight order of ours is in place.
    pub fn has_order(&self) -> bool {
        self.order.is_some()
    }

    /// Whether the active go-straight order is a moving order.
    pub fn is_moving_order(&self) -> bool {
        self.order.is_some_and(|o| o.moving)
    }

    /// Frames elapsed since the active order was issued (`0` if none).
    pub fn order_age(&self, frame: u64) -> u64 {
        self.order.map_or(0, |o| frame.saturating_sub(o.frame))
    }

    /// True when `hook.rs` should query `GET_SCRIPT_TASK_STATUS(&h, 0x4E)` to detect task interruption:
    /// only after the order is at least 2 frames old, and only when moving or not yet arrived while
    /// standing (a finished standing arrival is expected to report status `7`).
    pub fn needs_liveness_check(&self, frame: u64, off_xy: f32) -> bool {
        self.order
            .is_some_and(|o| frame.saturating_sub(o.frame) >= 2 && (o.moving || off_xy > ARRIVE_M + 0.2))
    }

    fn update_dir_ema(&mut self, raw_dir: [f32; 2]) -> [f32; 2] {
        let dir = match self.dir_ema {
            Some(prev) => {
                // Sharp >90 deg reversal: snap direction immediately instead of lagging backward.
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

    /// No progress: wanted somewhere at least [`STUCK_MIN_M`] off, with an order at least
    /// `stuck_frames` old, and it moved less than [`STUCK_MOVE_M`] in `stuck_frames` frames.
    fn stuck(&mut self, s: &Settings, i: &Input, err_m: f32, off_xy: f32) -> bool {
        let wants = self.moving || off_xy > ARRIVE_M;
        let settled = self.order.is_some_and(|o| i.frame.saturating_sub(o.frame) >= u64::from(s.stuck_frames));
        if !wants || !settled || err_m < STUCK_MIN_M {
            self.stuck_ref = None;
            self.stuck_frames = 0;
            return false;
        }
        match self.stuck_ref {
            Some(r) if (r[0] - i.here[0]).hypot(r[1] - i.here[1]).hypot(r[2] - i.here[2]) < STUCK_MOVE_M => self.stuck_frames += 1,
            _ => {
                self.stuck_ref = Some(i.here);
                self.stuck_frames = 0;
            }
        }
        self.stuck_frames >= s.stuck_frames
    }

    /// This frame's plan. Orders are counted against `budget` (friends' copies: `friend`) and
    /// taken as given: if `hook.rs` cannot give one, it calls [`Walker::forget`].
    pub fn plan(&mut self, s: &Settings, i: &Input, budget: &mut Budget, friend: bool) -> Plan {
        let err = [i.pos[0] - i.here[0], i.pos[1] - i.here[1], i.pos[2] - i.here[2]];
        let err_m = (err[0] * err[0] + err[1] * err[1] + err[2] * err[2]).sqrt();
        let off_xy = err[0].hypot(err[1]);
        let v = speed_xy(i.vel);
        let dt_s = sanitize_dt(i.dt_s);
        self.moving = if self.moving { v >= MOVING_OFF_MPS } else { v >= MOVING_ON_MPS };
        let mut plan = Plan { err_m, ..Plan::default() };

        // Confirmed interrupted task recovery (`GET_SCRIPT_TASK_STATUS(&h, 0x4E) >= 3` on
        // `TASK_ENDED_CONFIRM_FRAMES` consecutive frames): drop stale order without wiping `last_task`.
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
            Some(Snap::Jumped)
        } else if !err_m.is_finite() || err_m > s.snap_m {
            Some(Snap::Far)
        } else if self.stuck(s, i, err_m, off_xy) {
            Some(Snap::Stuck)
        } else {
            None
        };
        if let Some(why) = snap {
            self.forget();
            // CRITICAL (Cause 3 fix): never lock out the next order after a snap!
            self.last_task = None;
            plan.snap = Some(why);
            if self.moving {
                let raw_dir = [i.vel[0] / v, i.vel[1] / v];
                self.dir_ema = Some(raw_dir);
                let dir_deg = heading_of(raw_dir);
                let lead = lead_point(s, i.pos, i.vel);
                let horiz = horizon_m(s, v);
                let target = [lead[0] + raw_dir[0] * horiz, lead[1] + raw_dir[1] * horiz, lead[2]];
                plan.speed = Some(v);
                if budget.take(i.frame, s.orders_per_frame, friend) {
                    self.order = Some(Order { frame: i.frame, origin: lead, target, dir: raw_dir, dir_deg, moving: true });
                    self.last_task = Some(i.frame);
                    plan.go = Some(Go { target, heading_deg: None });
                } else {
                    plan.deferred = true;
                }
            } else {
                plan.speed = Some(0.0);
            }
            return plan;
        }

        let free = self.last_task.is_none_or(|f| i.frame.saturating_sub(f) >= u64::from(s.min_frames));
        let copy_animating = is_copy_animating(i.actual_speed_mps, i.actual_mbr);

        if self.moving {
            self.turn_since = None;
            self.turn_achieve = None;
            let raw_dir = [i.vel[0] / v, i.vel[1] / v];
            let dir_xy = self.update_dir_ema(raw_dir);
            let dir_deg = heading_of(dir_xy);
            // Along-track lag (> 0: behind them; < 0: ahead of them) along their actual velocity.
            let along = err[0] * raw_dir[0] + err[1] * raw_dir[1];
            let spd = target_speed_mps(s, v, along);
            plan.speed = Some(spd);
            plan.move_rate = sprint_move_rate(s, spd, along);

            let lead = lead_point(s, i.pos, i.vel);
            let horiz = horizon_m(s, v);
            let renew = match self.order {
                None => true,
                Some(o) if !o.moving => true,
                Some(o) => {
                    let turned = heading_delta_deg(o.dir_deg, dir_deg).abs() > s.renew_deg;
                    let remaining_proj = (o.target[0] - i.here[0]) * o.dir[0] + (o.target[1] - i.here[1]) * o.dir[1];
                    let half_horizon = remaining_proj < 0.5 * horiz;
                    let dx = lead[0] - o.origin[0];
                    let dy = lead[1] - o.origin[1];
                    let lateral_err = (dx * (-o.dir[1]) + dy * o.dir[0]).abs();
                    turned || half_horizon || lateral_err > s.renew_m
                }
            };
            if renew && free {
                if budget.take(i.frame, s.orders_per_frame, friend) {
                    // Project far along `dir_xy` from `lead` so the copy never approaches the
                    // waypoint and brakes; keep at least `horiz` ahead even if copy is ahead of lead.
                    let ahead = (lead[0] - i.here[0]) * dir_xy[0] + (lead[1] - i.here[1]) * dir_xy[1];
                    let dist_from_lead = horiz + (-ahead).max(0.0);
                    let target = [lead[0] + dir_xy[0] * dist_from_lead, lead[1] + dir_xy[1] * dist_from_lead, lead[2]];
                    self.order = Some(Order { frame: i.frame, origin: lead, target, dir: dir_xy, dir_deg, moving: true });
                    self.last_task = Some(i.frame);
                    self.task_ended_streak = 0;
                    // `None` -> `40000.0` sentinel while moving (no arrival heading brake).
                    plan.go = Some(Go { target, heading_deg: None });
                } else {
                    plan.deferred = true;
                }
            }
            // Soft convergence ONLY trims tiny drift while an active settled order is actually animating.
            let settled_order = self.order.is_some_and(|o| i.frame.saturating_sub(o.frame) >= CONVERGE_MIN_ORDER_AGE_FRAMES);
            if copy_animating && settled_order && plan.go.is_none() && !plan.task_restarted && !i.task_ended {
                plan.converge = soft_converge(s, i.here, i.pos, dt_s);
            }
            return plan;
        }

        // Standing: clear moving direction EMA.
        self.dir_ema = None;
        let walking_order = self.order.is_some_and(|o| o.moving);

        // Clean stop transition when already within `ARRIVE_M`: halt immediately at 0.0 m/s
        // without issuing a new `walk_mps` go-straight order that forces an extra step.
        if off_xy <= ARRIVE_M {
            if walking_order {
                self.order = None;
                self.task_ended_streak = 0;
                self.turn_since = None;
                self.turn_achieve = None;
                plan.speed = Some(0.0);
            }
        } else {
            // Farther than `ARRIVE_M`: walk or run to where they stand, passing their real final heading.
            let stop_speed = if off_xy > RUN_TO_STAND_M { s.run_mps } else { s.walk_mps };
            plan.speed = Some(stop_speed);
            let renew = match self.order {
                None => true,
                Some(o) if o.moving => true,
                Some(o) => dist_xy(i.pos, o.origin) > ARRIVE_M,
            };
            if renew {
                // Moving -> standing stop bypasses `min_frames` so sharp cut + sudden stop brakes immediately.
                if !free && !walking_order {
                    return plan;
                }
                if budget.take(i.frame, s.orders_per_frame, friend) {
                    let rad = i.heading_deg.to_radians();
                    let dir = [-rad.sin(), rad.cos()];
                    self.order = Some(Order {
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
                    plan.go = Some(Go { target: i.pos, heading_deg: Some(i.heading_deg) });
                } else {
                    plan.deferred = true;
                }
                return plan;
            }
            // Actively walking to stand point on a settled order: tiny trim only if actually animating.
            let settled_order = self.order.is_some_and(|o| i.frame.saturating_sub(o.frame) >= CONVERGE_MIN_ORDER_AGE_FRAMES);
            if copy_animating && settled_order && !plan.task_restarted && !i.task_ended {
                plan.converge = soft_converge(s, i.here, i.pos, dt_s);
            }
        }

        // Standing & arrived: 3-step heading escalation (NOTES §1.2 Cause 7).
        if off_xy <= ARRIVE_M + 0.4 {
            let delta_deg = heading_delta_deg(i.here_heading_deg, i.heading_deg);
            let off_deg = delta_deg.abs();
            let since_go = self.order.map_or(u64::MAX, |o| i.frame.saturating_sub(o.frame));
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
                Some((f, target_h)) if heading_delta_deg(target_h, i.heading_deg).abs() <= s.turn_deg => f,
                _ => {
                    self.turn_since = Some((i.frame, i.heading_deg));
                    self.turn_achieve = None;
                    i.frame
                }
            };
            let elapsed = i.frame.saturating_sub(started);
            if elapsed >= TURN_STEP2_FRAMES {
                // Step 2 (after 25 frames still > turn_deg): smoothly slew heading at 4.0 rad/s.
                let max_step_deg = (TURN_SLEW_RAD_PER_S * dt_s).to_degrees();
                let step_deg = delta_deg.clamp(-max_step_deg, max_step_deg);
                let next_deg = (i.here_heading_deg + step_deg).rem_euclid(360.0);
                plan.turn = Some(Turn::Slew(next_deg));
            } else if elapsed >= TURN_STEP1_FRAMES && off_deg > TURN_STEP1_DEG.max(s.turn_deg) {
                // Step 1 (after 10 frames if > 15 deg): TASK_ACHIEVE_HEADING (1000 ms).
                let again = self.turn_achieve.is_none_or(|(f, h)| {
                    i.frame.saturating_sub(f) >= TURN_RETRY_FRAMES || heading_delta_deg(h, i.heading_deg).abs() > s.turn_deg
                });
                if again && free {
                    if budget.take(i.frame, s.orders_per_frame, friend) {
                        self.turn_achieve = Some((i.frame, i.heading_deg));
                        self.last_task = Some(i.frame);
                        plan.turn = Some(Turn::Achieve(i.heading_deg));
                    } else {
                        plan.deferred = true;
                    }
                }
            } else {
                // Step 0 (immediate, frames 0..9, or 10..24 when within 12..=15 deg): SET_PED_DESIRED_HEADING.
                plan.turn = Some(Turn::Desired(i.heading_deg));
            }
        }
        plan
    }
}

/// Motion / state class of a living traffic pedestrian copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrafficPedClass {
    /// Normal on-foot locomotion (standing, walking, running, sprinting / panicked fleeing <= ~7.5 m/s).
    #[default]
    Walking,
    /// Moving faster than a human sprint (> ~7.5 m/s), airborne/falling fast, or thrown/launched:
    /// no walk orders, driven smoothly and handed back to the walker once slowed down.
    FastMoving,
    /// Ragdolling (owner `pstat::RAGDOLL` or local copy ragdolling): no walk orders, smoothly
    /// tracked only if flying/drifting far, handed back to walker when back on feet.
    Ragdoll,
    /// Inside or riding a vehicle (correlated with a live car or sustained vehicle cruise):
    /// no walk orders, hidden and co-located until back on foot.
    Vehicle,
}

/// Minimal live car pose/velocity used to detect traffic peds riding inside a vehicle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NearbyCar {
    pub entity: u64,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
}

/// Returns the nearest live car that `ped_pos`/`ped_vel` is riding in, if any.
/// Uses wider hysteresis bounds when `was_in_vehicle` is true so a slowing car does not
/// flicker a seated ped out of [`TrafficPedClass::Vehicle`].
pub fn match_ped_vehicle(
    ped_pos: [f32; 3],
    ped_vel: [f32; 3],
    cars: &[NearbyCar],
    was_in_vehicle: bool,
) -> Option<u64> {
    if !ped_pos.iter().all(|v| v.is_finite()) || !ped_vel.iter().all(|v| v.is_finite()) {
        return None;
    }
    let ped_spd = speed_xy(ped_vel);
    let mut best: Option<(f32, u64)> = None;
    for car in cars {
        if car.entity == 0 || !car.pos.iter().all(|v| v.is_finite()) || !car.vel.iter().all(|v| v.is_finite()) {
            continue;
        }
        let dxy = (ped_pos[0] - car.pos[0]).hypot(ped_pos[1] - car.pos[1]);
        let dz = (ped_pos[2] - car.pos[2]).abs();
        let car_spd = speed_xy(car.vel);
        let dv_xy = (ped_vel[0] - car.vel[0]).hypot(ped_vel[1] - car.vel[1]);
        let matched = if !was_in_vehicle {
            dxy <= TRAFFIC_VEH_MATCH_XY_M
                && dz <= TRAFFIC_VEH_MATCH_Z_M
                && car_spd >= TRAFFIC_VEH_MIN_SPEED_MPS
                && ped_spd >= TRAFFIC_VEH_PED_MIN_MPS
                && dv_xy <= 3.0 + 0.25 * car_spd
        } else if car_spd >= 1.5 {
            dxy <= TRAFFIC_VEH_KEEP_XY_M
                && dz <= TRAFFIC_VEH_MATCH_Z_M + 0.3
                && dv_xy <= 3.5 + 0.30 * car_spd
        } else {
            // Car stopped at a light/curb: stay matched only while still inside the cabin and not walking away.
            dxy <= 1.6 && dz <= TRAFFIC_VEH_MATCH_Z_M && ped_spd < 1.0
        };
        if matched && best.is_none_or(|(bd, _)| dxy < bd) {
            best = Some((dxy, car.entity));
        }
    }
    best.map(|(_, e)| e)
}

/// Per-frame observation fed to [`TrafficPedClassifier::classify`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrafficPedSample {
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub dt_s: f32,
    /// Owner reports `pstat::RAGDOLL`.
    pub owner_ragdoll: bool,
    /// Follower observed the copy ragdolling locally.
    pub local_ragdoll: bool,
    /// Sampled track reported a discontinuity/teleport this frame.
    pub snapped: bool,
    /// Live vehicle matched by [`match_ped_vehicle`] (or direct seat read).
    pub matched_vehicle: Option<u64>,
}

/// Output of [`TrafficPedClassifier::classify`] for one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrafficPedDecision {
    pub class: TrafficPedClass,
    /// True when `class == Walking` and speed is in panicked fleeing range (`>= TRAFFIC_PANIC_RUN_MPS`).
    pub panicked: bool,
    /// Effective horizontal speed (m/s).
    pub speed_xy: f32,
    /// Effective vertical speed (m/s, signed).
    pub vel_z: f32,
    /// True when `FastMoving` was triggered by airborne vertical motion or sudden throw impulse.
    pub thrown_or_airborne: bool,
}

/// Stateful per-copy classifier with hysteresis so traffic peds do not chatter across classes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrafficPedClassifier {
    class: TrafficPedClass,
    prev_pos: Option<[f32; 3]>,
    ema_vel_xy: Option<[f32; 2]>,
    ema_vz: f32,
    calm_frames: u8,
    veh_speed_frames: u8,
    matched_vehicle: Option<u64>,
}

impl TrafficPedClassifier {
    pub fn class(&self) -> TrafficPedClass {
        self.class
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn classify(&mut self, sample: &TrafficPedSample) -> TrafficPedDecision {
        let dt = sanitize_dt(sample.dt_s);
        let vx = if sample.vel[0].is_finite() { sample.vel[0] } else { 0.0 };
        let vy = if sample.vel[1].is_finite() { sample.vel[1] } else { 0.0 };
        let vz_raw = if sample.vel[2].is_finite() { sample.vel[2] } else { 0.0 };
        let speed_xy = vx.hypot(vy);

        // Estimate vertical velocity: prefer interpolated vel[2], fall back to EMA of dz/dt.
        let vel_z = if sample.snapped {
            self.ema_vz = vz_raw;
            vz_raw
        } else {
            let disp_vz = self
                .prev_pos
                .filter(|p| p[2].is_finite() && sample.pos[2].is_finite())
                .map_or(0.0, |p| ((sample.pos[2] - p[2]) / dt).clamp(-60.0, 60.0));
            let vz_sample = if vz_raw.abs() > 0.05 { vz_raw } else { disp_vz };
            self.ema_vz += (vz_sample - self.ema_vz) * 0.35;
            if vz_raw.abs() > 0.05 { vz_raw } else { self.ema_vz }
        };

        // Estimate ~100 ms horizontal acceleration for thrown/struck-by-car detection.
        let accel_xy = if sample.snapped {
            self.ema_vel_xy = Some([vx, vy]);
            0.0
        } else {
            let prev = self.ema_vel_xy.unwrap_or([vx, vy]);
            let dv = (vx - prev[0]).hypot(vy - prev[1]);
            let alpha = (dt / 0.10).clamp(0.1, 0.5);
            self.ema_vel_xy = Some([prev[0] + (vx - prev[0]) * alpha, prev[1] + (vy - prev[1]) * alpha]);
            dv / 0.10
        };
        if sample.pos.iter().all(|v| v.is_finite()) {
            self.prev_pos = Some(sample.pos);
        }

        // 1. Ragdoll (owner flag or local physics ragdoll).
        if sample.owner_ragdoll || sample.local_ragdoll {
            self.class = TrafficPedClass::Ragdoll;
            self.calm_frames = 0;
            self.veh_speed_frames = 0;
            self.matched_vehicle = None;
            return TrafficPedDecision {
                class: TrafficPedClass::Ragdoll,
                panicked: false,
                speed_xy,
                vel_z,
                thrown_or_airborne: false,
            };
        }

        // Track sustained smooth car-like cruise for unmatched vehicles (car outside follower ring).
        if speed_xy >= TRAFFIC_VEH_SUSTAINED_MPS && vel_z.abs() < 2.0 {
            self.veh_speed_frames = self.veh_speed_frames.saturating_add(1);
        } else if speed_xy < TRAFFIC_VEH_EXIT_MPS {
            self.veh_speed_frames = 0;
        } else {
            self.veh_speed_frames = self.veh_speed_frames.saturating_sub(1);
        }

        // 2. Vehicle: directly correlated with a live car, or sustained smooth car cruise.
        if sample.matched_vehicle.is_some() {
            self.class = TrafficPedClass::Vehicle;
            self.matched_vehicle = sample.matched_vehicle;
            self.calm_frames = 0;
            return TrafficPedDecision {
                class: TrafficPedClass::Vehicle,
                panicked: false,
                speed_xy,
                vel_z,
                thrown_or_airborne: false,
            };
        }
        if self.veh_speed_frames >= TRAFFIC_VEH_SUSTAINED_FRAMES {
            self.class = TrafficPedClass::Vehicle;
            self.matched_vehicle = None;
            self.calm_frames = 0;
            return TrafficPedDecision {
                class: TrafficPedClass::Vehicle,
                panicked: false,
                speed_xy,
                vel_z,
                thrown_or_airborne: false,
            };
        }
        if self.class == TrafficPedClass::Vehicle {
            if vel_z.abs() >= TRAFFIC_AIR_ENTER_VZ_MPS {
                // Ejected/launched vertically out of a vehicle -> FastMoving immediately.
                self.class = TrafficPedClass::FastMoving;
                self.matched_vehicle = None;
                self.calm_frames = 0;
                return TrafficPedDecision {
                    class: TrafficPedClass::FastMoving,
                    panicked: false,
                    speed_xy,
                    vel_z,
                    thrown_or_airborne: true,
                };
            }
            if speed_xy > TRAFFIC_VEH_EXIT_MPS {
                self.calm_frames = 0;
                return TrafficPedDecision {
                    class: TrafficPedClass::Vehicle,
                    panicked: false,
                    speed_xy,
                    vel_z,
                    thrown_or_airborne: false,
                };
            }
            self.calm_frames = self.calm_frames.saturating_add(1);
            if self.calm_frames < TRAFFIC_VEH_EXIT_FRAMES {
                return TrafficPedDecision {
                    class: TrafficPedClass::Vehicle,
                    panicked: false,
                    speed_xy,
                    vel_z,
                    thrown_or_airborne: false,
                };
            }
            // Exited vehicle and slowed down: fall through to Walking/FastMoving check cleanly.
            self.class = TrafficPedClass::Walking;
            self.matched_vehicle = None;
            self.calm_frames = 0;
        }

        // 3. FastMoving: faster than sprint, airborne/falling, or thrown/car-struck impulse.
        let too_fast = speed_xy > TRAFFIC_FAST_ENTER_MPS;
        let airborne = vel_z.abs() > TRAFFIC_AIR_ENTER_VZ_MPS;
        let thrown = accel_xy >= TRAFFIC_THROWN_ACCEL_MPS2 && speed_xy >= TRAFFIC_THROWN_MIN_MPS;
        if too_fast || airborne || thrown {
            self.class = TrafficPedClass::FastMoving;
            self.calm_frames = 0;
            return TrafficPedDecision {
                class: TrafficPedClass::FastMoving,
                panicked: false,
                speed_xy,
                vel_z,
                thrown_or_airborne: airborne || thrown,
            };
        }
        if self.class == TrafficPedClass::FastMoving {
            if speed_xy <= TRAFFIC_FAST_EXIT_MPS && vel_z.abs() <= TRAFFIC_AIR_EXIT_VZ_MPS {
                self.calm_frames = self.calm_frames.saturating_add(1);
                if self.calm_frames >= TRAFFIC_SLOW_CONFIRM_FRAMES {
                    self.class = TrafficPedClass::Walking;
                    self.calm_frames = 0;
                } else {
                    return TrafficPedDecision {
                        class: TrafficPedClass::FastMoving,
                        panicked: false,
                        speed_xy,
                        vel_z,
                        thrown_or_airborne: false,
                    };
                }
            } else {
                self.calm_frames = 0;
                return TrafficPedDecision {
                    class: TrafficPedClass::FastMoving,
                    panicked: false,
                    speed_xy,
                    vel_z,
                    thrown_or_airborne: false,
                };
            }
        }

        // 4. Walking: normal walk / run / sprint / panicked runner (<= ~7.5 m/s).
        self.class = TrafficPedClass::Walking;
        self.calm_frames = 0;
        TrafficPedDecision {
            class: TrafficPedClass::Walking,
            panicked: speed_xy >= TRAFFIC_PANIC_RUN_MPS,
            speed_xy,
            vel_z,
            thrown_or_airborne: false,
        }
    }
}

/// Smooth position/velocity/heading action for [`TrafficPedClass::FastMoving`] and
/// [`TrafficPedClass::Ragdoll`] copies (no walk orders; snaps only when truly needed).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FastTrackPlan {
    pub snap: Option<Snap>,
    pub pos: Option<[f32; 3]>,
    pub vel: Option<[f32; 3]>,
    pub heading_deg: Option<f32>,
    pub err_m: f32,
}

/// Computes smooth light-position + velocity tracking for a fast-moving or ragdolling traffic copy.
/// Never issues walk orders and only snaps on true discontinuities or extreme error (`> 18 / 20 m`).
#[allow(clippy::too_many_arguments)]
pub fn plan_fast_track(
    here: [f32; 3],
    here_heading_deg: f32,
    pos: [f32; 3],
    vel: [f32; 3],
    heading_deg: f32,
    dt_s: f32,
    snapped: bool,
    ragdoll: bool,
) -> FastTrackPlan {
    let err = [pos[0] - here[0], pos[1] - here[1], pos[2] - here[2]];
    let err_m = (err[0] * err[0] + err[1] * err[1] + err[2] * err[2]).sqrt();
    let dt = sanitize_dt(dt_s);
    let snap_limit = if ragdoll { TRAFFIC_RAGDOLL_SNAP_M } else { TRAFFIC_FAST_SNAP_M };
    let clean_vel = [
        if vel[0].is_finite() { vel[0] } else { 0.0 },
        if vel[1].is_finite() { vel[1] } else { 0.0 },
        if vel[2].is_finite() { vel[2] } else { 0.0 },
    ];
    if !err_m.is_finite() || err_m > snap_limit {
        return FastTrackPlan { snap: Some(Snap::Far), pos: None, vel: Some(clean_vel), heading_deg: None, err_m };
    }
    if snapped && err_m > TRAFFIC_SPAWN_SNAP_IGNORE_M {
        return FastTrackPlan { snap: Some(Snap::Jumped), pos: None, vel: Some(clean_vel), heading_deg: None, err_m };
    }
    if ragdoll {
        let spd = speed_xy(clean_vel);
        if spd <= 1.5 && clean_vel[2].abs() <= 1.5 && err_m <= 4.0 {
            // Settled ragdoll on the ground: leave NM ragdoll physics undisturbed.
            return FastTrackPlan { snap: None, pos: None, vel: None, heading_deg: None, err_m };
        }
        let tau = if err_m > 4.0 { 0.08 } else { 0.14 };
        let alpha = (1.0 - (-dt / tau).exp()).clamp(0.05, 0.55);
        let next_pos = [here[0] + err[0] * alpha, here[1] + err[1] * alpha, here[2] + err[2] * alpha];
        let apply_vel = (spd > 2.5 || clean_vel[2].abs() > 2.5).then_some(clean_vel);
        return FastTrackPlan { snap: None, pos: Some(next_pos), vel: apply_vel, heading_deg: None, err_m };
    }
    let tau = if err_m > 2.0 { TRAFFIC_FAST_TAU_FAR_S } else { TRAFFIC_FAST_TAU_NEAR_S };
    let alpha = (1.0 - (-dt / tau).exp()).clamp(0.05, 0.65);
    let next_pos = (err_m > 0.05).then_some([here[0] + err[0] * alpha, here[1] + err[1] * alpha, here[2] + err[2] * alpha]);
    let next_heading = if here_heading_deg.is_finite() && heading_deg.is_finite() {
        let delta = heading_delta_deg(here_heading_deg, heading_deg);
        if delta.abs() > 5.0 {
            let max_step = (TRAFFIC_FAST_TURN_RAD_PER_S * dt).to_degrees();
            Some((here_heading_deg + delta.clamp(-max_step, max_step)).rem_euclid(360.0))
        } else {
            None
        }
    } else {
        None
    };
    FastTrackPlan { snap: None, pos: next_pos, vel: Some(clean_vel), heading_deg: next_heading, err_m }
}

/// Traffic-only walker settings overlay: keeps order renewal calmer for 25+ traffic copies
/// and gives panicked runners slightly more detour headroom without touching players' copies.
pub fn traffic_walk_settings(base: &Settings, panicked: bool) -> Settings {
    let mut s = base.clamped();
    s.min_frames = s.min_frames.max(if panicked { TRAFFIC_PANIC_MIN_FRAMES } else { TRAFFIC_MIN_FRAMES });
    s.renew_deg = s.renew_deg.max(TRAFFIC_RENEW_DEG);
    s.renew_m = s.renew_m.max(TRAFFIC_RENEW_M);
    if panicked {
        s.snap_m = s.snap_m.max(TRAFFIC_PANIC_SNAP_M);
    }
    s
}

/// Applies sprint pace + bounded move-rate boost (`<= SPRINT_RATE_ENGINE_MAX`) for panicked
/// fleeing traffic runners (`4.5..=7.5 m/s`) so inert copies keep up with fleeing AI peds.
pub fn boost_panicked_plan(s: &Settings, plan: &mut Plan, along: f32) {
    if plan.snap.is_some() || !along.is_finite() {
        return;
    }
    if let Some(spd) = plan.speed.as_mut()
        && *spd > 0.0
        && along >= -0.3
    {
        *spd = (*spd).max(s.sprint_mps).min(MAX_TARGET_SPEED_MPS);
    }
    if s.sprint_rate_max > 1.0 && along > TRAFFIC_PANIC_RATE_ALONG_M {
        let t = ((along - TRAFFIC_PANIC_RATE_ALONG_M) / 1.8).clamp(0.0, 1.0);
        let max_rate = s.sprint_rate_max.min(SPRINT_RATE_ENGINE_MAX);
        let rate = 1.0 + (max_rate - 1.0) * t;
        plan.move_rate = Some(plan.move_rate.map_or(rate, |r| r.max(rate)).min(max_rate));
    }
}

/// Per-class traffic pedestrian counts over a 5 s diagnostic window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClassCounts {
    /// Peak copies seen in a single frame per class.
    pub walking_max: u32,
    pub fast_max: u32,
    pub ragdoll_max: u32,
    pub vehicle_max: u32,
    /// Total copy-frames spent in each class over the window.
    pub walking_frames: u32,
    pub fast_frames: u32,
    pub ragdoll_frames: u32,
    pub vehicle_frames: u32,
}

impl ClassCounts {
    pub fn total_frames(&self) -> u32 {
        self.walking_frames
            .saturating_add(self.fast_frames)
            .saturating_add(self.ragdoll_frames)
            .saturating_add(self.vehicle_frames)
    }
}

/// Which MoveBlendRatio source fed `TASK::SET_PED_DESIRED_MOVE_BLEND_RATIO`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceKind {
    /// Engine `SpeedToMBR_inner` (`0x051F7CD0`) -> `SET_PED_DESIRED_MOVE_BLEND_RATIO`.
    EngineMbr,
    /// Piecewise 3-point map [`blend_for_speed`] -> `SET_PED_DESIRED_MOVE_BLEND_RATIO`.
    MapMbr,
}

/// Counts for the `"Co-op: walk:"` lines (one set for friends' copies, one for traffic people).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub go: u32,
    pub turn: u32,
    pub deferred: u32,
    pub snap_jumped: u32,
    pub snap_far: u32,
    pub snap_stuck: u32,
    /// Largest error (m) a snap put right.
    pub snap_max_m: f32,
    /// Error samples across all walked frames (`err mean / max`).
    pub err_samples: u32,
    pub err_sum_m: f64,
    pub err_max_m: f32,
    /// Soft convergence nudges actually applied via light `CEntity::SetPosition`.
    pub converge_frames: u32,
    pub converge_max_m: f32,
    /// Sprint move-rate boosts applied (`1.0..=sprint_rate_max`).
    pub rate_boost_frames: u32,
    pub rate_boost_max: f32,
    /// Interrupted go-straight tasks recovered via `GET_SCRIPT_TASK_STATUS`.
    pub task_restarts: u32,
    /// Requested moving speed vs live entity speed & current MBR diagnostics (distinguishes animating vs pushed).
    pub req_speed_samples: u32,
    pub req_speed_sum: f64,
    pub req_speed_max: f32,
    pub actual_speed_samples: u32,
    pub actual_speed_sum: f64,
    pub actual_speed_max: f32,
    pub actual_mbr_samples: u32,
    pub actual_mbr_sum: f64,
    pub actual_mbr_max: f32,
    /// MBR blend updates (`PaceKind::EngineMbr` / `PaceKind::MapMbr`).
    pub blends: u32,
    pub blend_min: f32,
    pub blend_max: f32,
    pub game_blends: u32,
    pub map_blends: u32,
    /// Most copies walked in one frame.
    pub copies: u32,
    /// Per-class counts for traffic people (`walking / fast-moving / ragdoll / vehicle`).
    pub classes: ClassCounts,
}

impl Stats {
    /// Counts what a plan asked for (as given).
    pub fn note(&mut self, p: &Plan) {
        self.go += u32::from(p.go.is_some());
        self.turn += u32::from(matches!(p.turn, Some(Turn::Achieve(_))));
        self.deferred += u32::from(p.deferred);
        self.task_restarts += u32::from(p.task_restarted);
        if p.err_m.is_finite() {
            self.err_samples += 1;
            self.err_sum_m += f64::from(p.err_m);
            self.err_max_m = self.err_max_m.max(p.err_m);
        }
        match p.snap {
            Some(Snap::Jumped) => self.snap_jumped += 1,
            Some(Snap::Far) => self.snap_far += 1,
            Some(Snap::Stuck) => self.snap_stuck += 1,
            None => {}
        }
        if p.snap.is_some() && p.err_m.is_finite() {
            self.snap_max_m = self.snap_max_m.max(p.err_m);
        }
    }

    /// Counts a soft convergence step actually applied to a copy.
    pub fn note_converge(&mut self, step_m: f32) {
        if step_m.is_finite() && step_m > 0.0 {
            self.converge_frames += 1;
            self.converge_max_m = self.converge_max_m.max(step_m);
        }
    }

    /// Counts a sprint move-rate boost applied to a copy.
    pub fn note_rate_boost(&mut self, rate: f32) {
        if rate.is_finite() && rate > 1.0 {
            self.rate_boost_frames += 1;
            self.rate_boost_max = self.rate_boost_max.max(rate);
        }
    }

    /// Records requested moving speed vs live entity speed and live current MBR for the 5 s diagnostic line.
    pub fn note_motion(&mut self, req_speed: Option<f32>, actual_speed: Option<f32>, actual_mbr: Option<f32>) {
        let Some(req) = req_speed.filter(|r| r.is_finite() && *r > 0.0) else {
            return;
        };
        self.req_speed_samples += 1;
        self.req_speed_sum += f64::from(req);
        self.req_speed_max = self.req_speed_max.max(req);
        if let Some(act) = actual_speed.filter(|a| a.is_finite() && *a >= 0.0) {
            self.actual_speed_samples += 1;
            self.actual_speed_sum += f64::from(act);
            self.actual_speed_max = self.actual_speed_max.max(act);
        }
        if let Some(mbr) = actual_mbr.filter(|m| m.is_finite() && *m >= 0.0) {
            self.actual_mbr_samples += 1;
            self.actual_mbr_sum += f64::from(mbr);
            self.actual_mbr_max = self.actual_mbr_max.max(mbr);
        }
    }

    /// Counts a pace update (`SET_PED_DESIRED_MOVE_BLEND_RATIO`).
    pub fn note_pace(&mut self, val: f32, kind: PaceKind) {
        if !val.is_finite() {
            return;
        }
        self.blend(val, kind == PaceKind::EngineMbr);
    }

    /// Counts a MoveBlendRatio set on a copy.
    pub fn blend(&mut self, b: f32, from_game: bool) {
        if self.blends == 0 {
            (self.blend_min, self.blend_max) = (b, b);
        } else {
            self.blend_min = self.blend_min.min(b);
            self.blend_max = self.blend_max.max(b);
        }
        self.blends += 1;
        if from_game {
            self.game_blends += 1;
        } else {
            self.map_blends += 1;
        }
    }

    /// Counts a smoothly-driven non-walking traffic frame (error sample + any emergency snap).
    pub fn note_fast_track(&mut self, ft: &FastTrackPlan) {
        if ft.err_m.is_finite() {
            self.err_samples += 1;
            self.err_sum_m += f64::from(ft.err_m);
            self.err_max_m = self.err_max_m.max(ft.err_m);
        }
        match ft.snap {
            Some(Snap::Jumped) => self.snap_jumped += 1,
            Some(Snap::Far) => self.snap_far += 1,
            Some(Snap::Stuck) => self.snap_stuck += 1,
            None => {}
        }
        if ft.snap.is_some() && ft.err_m.is_finite() {
            self.snap_max_m = self.snap_max_m.max(ft.err_m);
        }
    }

    /// Records one frame's per-class counts for traffic people (`walking / fast-moving / ragdoll / vehicle`).
    pub fn note_traffic_classes(&mut self, walking: u32, fast: u32, ragdoll: u32, vehicle: u32) {
        self.classes.walking_max = self.classes.walking_max.max(walking);
        self.classes.fast_max = self.classes.fast_max.max(fast);
        self.classes.ragdoll_max = self.classes.ragdoll_max.max(ragdoll);
        self.classes.vehicle_max = self.classes.vehicle_max.max(vehicle);
        self.classes.walking_frames = self.classes.walking_frames.saturating_add(walking);
        self.classes.fast_frames = self.classes.fast_frames.saturating_add(fast);
        self.classes.ragdoll_frames = self.classes.ragdoll_frames.saturating_add(ragdoll);
        self.classes.vehicle_frames = self.classes.vehicle_frames.saturating_add(vehicle);
        let total = walking.saturating_add(fast).saturating_add(ragdoll).saturating_add(vehicle);
        self.copies = self.copies.max(total);
    }

    /// The log line for `secs` seconds of counts (`None` when nothing was walked).
    pub fn line(&self, who: &str, secs: f32) -> Option<String> {
        let snaps = self.snap_jumped + self.snap_far + self.snap_stuck;
        if self.go + self.turn + snaps + self.blends + self.deferred + self.err_samples + self.classes.total_frames() == 0 {
            return None;
        }
        let secs = secs.max(0.001);
        let rate = |n: u32| n as f32 / secs;
        let pace = if self.blends > 0 {
            let src = match (self.game_blends, self.map_blends) {
                (_, 0) => "engine SpeedToMBR",
                (0, _) => "our map",
                _ => "engine SpeedToMBR, ours when not sane",
            };
            format!("blend {:.2}-{:.2} ({src})", self.blend_min, self.blend_max)
        } else {
            "no pace set".to_owned()
        };
        let speed_part = if self.req_speed_samples > 0 {
            let req_mean = (self.req_speed_sum / f64::from(self.req_speed_samples)) as f32;
            if self.actual_speed_samples > 0 {
                let act_mean = (self.actual_speed_sum / f64::from(self.actual_speed_samples)) as f32;
                format!(
                    ", speed act/req mean {act_mean:.1}/{req_mean:.1} m/s (max {:.1}/{:.1})",
                    self.actual_speed_max, self.req_speed_max
                )
            } else {
                format!(", speed req mean {req_mean:.1} m/s (max {:.1}, actual n/a)", self.req_speed_max)
            }
        } else {
            String::new()
        };
        let mbr_part = if self.actual_mbr_samples > 0 {
            let mbr_mean = (self.actual_mbr_sum / f64::from(self.actual_mbr_samples)) as f32;
            format!(", cur mbr mean {mbr_mean:.2} (max {:.2})", self.actual_mbr_max)
        } else {
            String::new()
        };
        let snap_max = if snaps > 0 { format!(", up to {:.1} m", self.snap_max_m) } else { String::new() };
        let err_part = if self.err_samples > 0 {
            let mean = (self.err_sum_m / f64::from(self.err_samples)) as f32;
            format!(", err mean {mean:.2} m / max {:.2} m", self.err_max_m)
        } else {
            String::new()
        };
        let conv_part = format!(", converge {}f (max {:.3} m/f)", self.converge_frames, self.converge_max_m);
        let boost_part = if self.rate_boost_frames > 0 {
            format!(", rate boost {}f (max {:.2}x)", self.rate_boost_frames, self.rate_boost_max)
        } else {
            String::new()
        };
        let restart_part = if self.task_restarts > 0 {
            format!(", task restarts {}", self.task_restarts)
        } else {
            String::new()
        };
        let class_part = if self.classes.total_frames() > 0 {
            format!(
                ", classes (walking {}/{}f, fast-moving {}/{}f, ragdoll {}/{}f, vehicle {}/{}f)",
                self.classes.walking_max,
                self.classes.walking_frames,
                self.classes.fast_max,
                self.classes.fast_frames,
                self.classes.ragdoll_max,
                self.classes.ragdoll_frames,
                self.classes.vehicle_max,
                self.classes.vehicle_frames,
            )
        } else {
            String::new()
        };
        Some(format!(
            "walk: {who}: up to {} copies{class_part}, {:.1} orders/s (go-straight {:.1}, turn {:.1}), {} held back by the budget, {snaps} snaps (too far {}, no progress {}, jumped {}{snap_max}){err_part}{conv_part}{speed_part}{mbr_part}, {pace}{boost_part}{restart_part}",
            self.copies,
            rate(self.go + self.turn),
            rate(self.go),
            rate(self.turn),
            self.deferred,
            self.snap_far,
            self.snap_stuck,
            self.snap_jumped,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Settings = Settings::DEFAULT;

    fn input(frame: u64, pos: [f32; 3], vel: [f32; 3], here: [f32; 3]) -> Input {
        let spd = speed_xy(vel);
        Input {
            frame,
            dt_s: DEFAULT_DT_S,
            pos,
            vel,
            heading_deg: heading_of([vel[0], vel[1]]),
            here,
            here_heading_deg: heading_of([vel[0], vel[1]]),
            snapped: false,
            task_ended: false,
            actual_speed_mps: (spd > 0.0).then_some(spd),
            actual_mbr: (spd > 0.0).then_some(blend_for_speed(&S, spd)),
        }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn blend_map_is_continuous_and_hits_the_gaits() {
        assert_eq!(blend_for_speed(&S, 0.0), 0.0);
        assert_eq!(blend_for_speed(&S, -1.0), 0.0);
        assert_eq!(blend_for_speed(&S, f32::NAN), 0.0);
        assert!(close(blend_for_speed(&S, 0.75), 0.5));
        assert!(close(blend_for_speed(&S, S.walk_mps), 1.0));
        assert!(close(blend_for_speed(&S, 2.75), 1.5));
        assert!(close(blend_for_speed(&S, S.run_mps), 2.0));
        assert!(close(blend_for_speed(&S, 5.5), 2.5));
        assert!(close(blend_for_speed(&S, S.sprint_mps), 3.0));
        assert_eq!(blend_for_speed(&S, 20.0), 3.0);
        let mut prev = 0.0;
        for n in 1..=900 {
            let b = blend_for_speed(&S, n as f32 * 0.01);
            assert!(b >= prev && b - prev < 0.01, "at {} m/s: {prev} -> {b}", n as f32 * 0.01);
            prev = b;
        }
    }

    #[test]
    fn pick_blend_accepts_sane_engine_mbr_and_rejects_inverted_or_null_loco_values() {
        assert_eq!(pick_blend(&S, 0.0, Some(0.0)), (0.0, true));
        assert_eq!(pick_blend(&S, 0.0, Some(2.0)), (0.0, false));
        assert_eq!(pick_blend(&S, 1.5, Some(1.1)), (1.1, true));
        assert_eq!(pick_blend(&S, 0.2, Some(0.1)), (0.1, true));
        assert_eq!(pick_blend(&S, 9.0, Some(3.02)), (3.0, true));
        // Slow walking or normal walking speed with null-loco fallback (2.001) or inverted MBR->m/s (>1.8): rejected!
        assert_eq!(pick_blend(&S, 0.5, Some(2.001)), (blend_for_speed(&S, 0.5), false));
        assert_eq!(pick_blend(&S, 1.5, Some(2.001)), (blend_for_speed(&S, 1.5), false));
        assert_eq!(pick_blend(&S, 1.0, Some(2.4)), (blend_for_speed(&S, 1.0), false));
        // Missing, NaN, out of range, or 0 at running speed: our map.
        for g in [None, Some(f32::NAN), Some(-0.5), Some(4.0), Some(0.0)] {
            assert_eq!(pick_blend(&S, 4.0, g), (2.0, false), "{g:?}");
        }
    }

    #[test]
    fn target_speed_gives_sprint_headroom_and_move_rate_boost() {
        // Run 4 m/s, 1 m behind: 4.0 + 0.6*1.0 = 4.6 m/s.
        assert!(close(target_speed_mps(&S, 4.0, 1.0), 4.6));
        // Run 4 m/s, 5 m ahead: clamped to 0.5*v = 2.0 m/s (never halts dead while friend runs).
        assert!(close(target_speed_mps(&S, 4.0, -5.0), 2.0));
        // Full sprint 7 m/s, 2.5 m behind: 7.0 + 1.5 = 8.5 m/s.
        assert!(close(target_speed_mps(&S, 7.0, 2.5), 8.5));
        // Extreme lag clamped at MAX_TARGET_SPEED_MPS (9.5).
        assert!(close(target_speed_mps(&S, 7.5, 6.0), MAX_TARGET_SPEED_MPS));
        // Sprint move-rate boost: off when walking or when along <= SPRINT_RATE_ALONG_M (0.8 m), ramps up to 1.12x at sprint.
        assert_eq!(sprint_move_rate(&S, 4.0, 3.0), None);
        assert_eq!(sprint_move_rate(&S, 7.5, 0.7), None);
        let mid = sprint_move_rate(&S, 7.5, 1.8).expect("boost at 1.8 m lag");
        assert!(close(mid, 1.06), "mid boost {mid}");
        let max = sprint_move_rate(&S, 8.5, 4.0).expect("max boost");
        assert!(close(max, S.sprint_rate_max), "max boost {max}");
        // Engine cap 1.15 enforced even if an unclamped Settings passes a larger sprint_rate_max.
        let over = Settings { sprint_rate_max: 2.0, ..S };
        assert!(close(sprint_move_rate(&over, 8.5, 4.0).unwrap(), SPRINT_RATE_ENGINE_MAX));
    }

    #[test]
    fn lead_point_uses_reduced_lead_time_and_far_horizon() {
        assert!(close(lead_time_s(&S, 0.0), 0.12));
        assert!(close(lead_time_s(&S, 4.0), 0.22));
        let p = lead_point(&S, [10.0, 20.0, 5.0], [0.0, 2.0, -3.0]);
        // 2 m/s: 0.12 + 0.05 = 0.17 s -> +0.34 m along Y only.
        assert!(close(p[0], 10.0) && close(p[1], 20.34) && close(p[2], 5.0), "{p:?}");
        // Horizon: 8 m floor at walk, 14 m at 7 m/s sprint.
        assert!(close(horizon_m(&S, 1.5), 8.0));
        assert!(close(horizon_m(&S, 7.0), 14.0));
    }

    #[test]
    fn headings_follow_the_game_convention() {
        assert!(close(heading_of([0.0, 1.0]), 0.0));
        assert!(close(heading_of([-1.0, 0.0]), 90.0));
        assert!(close(heading_of([1.0, 0.0]), -90.0));
        assert!(close(heading_delta_deg(350.0, 10.0), 20.0));
        assert!(close(heading_delta_deg(10.0, 350.0), -20.0));
    }

    #[test]
    fn moving_go_straight_uses_far_horizon_no_heading_sentinel_and_low_churn() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        let vel = [0.0, 7.0, 0.0]; // 7 m/s straight sprint
        // First order: 14 m horizon beyond lead, final heading = None (40000.0 sentinel).
        let p0 = w.plan(&S, &input(0, [0.0, 0.0, 0.0], vel, [0.0, 0.0, 0.0]), &mut b, true);
        let go0 = p0.go.expect("first moving order");
        assert_eq!(go0.heading_deg, None, "moving order must use no-heading sentinel");
        assert!(go0.target[1] >= 14.0, "far horizon at 7 m/s sprint: {go0:?}");
        assert!(p0.speed.is_some_and(|v| close(v, 7.0)));

        // Straight sprint for 3 seconds (180 frames at 60 Hz = 21 m): renewals should stay <= ~1/s!
        let mut renews = 0u32;
        for f in 1..=180u64 {
            let y = f as f32 * 7.0 / 60.0;
            let p = w.plan(&S, &input(f, [0.0, y, 0.0], vel, [0.0, y, 0.0]), &mut b, true);
            assert!(p.snap.is_none());
            assert!(p.speed.is_some());
            if let Some(go) = p.go {
                assert_eq!(go.heading_deg, None);
                renews += 1;
            }
        }
        // At 14 m horizon renewed at 50% (7 m), 21 m takes only 2-3 renewals (~0.7-1.0/s vs 2.4/s before!).
        assert!((2..=3).contains(&renews), "expected 2..=3 renewals over 3 s straight sprint, got {renews}");
    }

    #[test]
    fn moving_order_renews_on_angle_lateral_drift_and_task_interruption() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        let vel = [0.0, 4.0, 0.0];
        assert!(w.plan(&S, &input(0, [0.0; 3], vel, [0.0; 3]), &mut b, true).go.is_some());

        // Small 10-deg drift without lateral > 1.5 m: no renewal.
        let (sn, cs) = 10f32.to_radians().sin_cos();
        let slight = [-4.0 * sn, 4.0 * cs, 0.0];
        assert!(w.plan(&S, &input(12, [0.3, 1.0, 0.0], slight, [0.3, 1.0, 0.0]), &mut b, true).go.is_none());

        // Lateral cross-track error > 1.5 m from original ray even while going straight north: renews!
        let p_lat = w.plan(&S, &input(24, [1.8, 2.0, 0.0], vel, [1.8, 2.0, 0.0]), &mut b, true);
        assert!(p_lat.go.is_some(), "lateral drift > renew_m must renew: {p_lat:?}");

        // Sharp 90-deg turn right after: held for min_frames (8), then ordered!
        let side = [4.0, 0.0, 0.0];
        for f in 25..32u64 {
            assert!(w.plan(&S, &input(f, [1.8, 2.0, 0.0], side, [1.8, 2.0, 0.0]), &mut b, true).go.is_none(), "frame {f}");
        }
        let p_turn = w.plan(&S, &input(32, [1.8, 2.0, 0.0], side, [1.8, 2.0, 0.0]), &mut b, true);
        assert!(p_turn.go.is_some(), "sharp turn must renew after min_frames");

        // Single transient `task_ended` frame does not churn; 2 consecutive frames recovers immediately!
        let mut interrupted = input(45, [3.0, 2.0, 0.0], side, [3.0, 2.0, 0.0]);
        interrupted.task_ended = true;
        let p_first = w.plan(&S, &interrupted, &mut b, true);
        assert!(!p_first.task_restarted && p_first.go.is_none() && p_first.converge.is_none(), "single glitch must not restart or converge: {p_first:?}");
        interrupted.frame = 46;
        let p_rec = w.plan(&S, &interrupted, &mut b, true);
        assert!(p_rec.task_restarted && p_rec.go.is_some() && p_rec.converge.is_none(), "confirmed interrupted task must recover without converging: {p_rec:?}");
    }

    #[test]
    fn snap_while_moving_issues_immediate_order_without_eight_frame_lockout() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        let vel = [0.0, 7.0, 0.0];
        // 5.9 m: walked (not snapped).
        let p = w.plan(&S, &input(0, [0.0, 5.9, 0.0], vel, [0.0; 3]), &mut b, true);
        assert!(p.snap.is_none() && p.go.is_some());

        // 6.5 m: snapped AND immediately issues a moving Go order on the exact same frame!
        let p_snap = w.plan(&S, &input(1, [0.0, 6.5, 0.0], vel, [0.0; 3]), &mut b, true);
        assert_eq!(p_snap.snap, Some(Snap::Far));
        let go = p_snap.go.expect("moving snap must issue Go immediately on the same frame");
        assert_eq!(go.heading_deg, None);
        assert!(go.target[1] >= 6.5 + 14.0, "post-snap target projected from new pos: {go:?}");
        assert!(p_snap.speed.is_some_and(|v| close(v, 7.0)));
        assert!(p_snap.converge.is_none(), "no soft convergence on snap frame");

        // If budget was exhausted on the snap frame, next frame (NOT 8 frames later!) orders immediately!
        let one = Settings { orders_per_frame: 1, ..S };
        let mut w2 = Walker::default();
        let mut b2 = Budget::default();
        assert!(b2.take(10, 1, true)); // spend frame 10's budget
        let p_def = w2.plan(&one, &input(10, [0.0, 7.0, 0.0], vel, [0.0; 3]), &mut b2, true);
        assert_eq!(p_def.snap, Some(Snap::Far));
        assert!(p_def.go.is_none() && p_def.deferred);
        // Frame 11 (1 frame later!): NOT locked out for 8 frames!
        let p_next = w2.plan(&one, &input(11, [0.0, 7.1, 0.0], vel, [0.0, 7.0, 0.0]), &mut b2, true);
        assert!(p_next.snap.is_none() && p_next.go.is_some(), "no lockout after snap: {p_next:?}");
    }

    #[test]
    fn soft_convergence_is_strictly_capped_and_gated_to_animating_copies() {
        // Within 5 cm flat and 25 cm vertical: skipped.
        assert_eq!(soft_converge(&S, [0.0, 0.0, 0.0], [0.03, 0.02, 0.15], DEFAULT_DT_S), None);
        // Vertical diff >= 25 cm engages Z convergence (stairs/hills), strictly <= converge_base_m.
        let zc = soft_converge(&S, [0.0, 0.0, 0.0], [0.0, 0.0, 0.50], DEFAULT_DT_S).expect("z converge");
        assert!(zc.pos[2] > 0.0 && zc.step_m <= S.converge_base_m + 1e-4, "{zc:?}");
        // 0.4 m flat error at 60 Hz: 0.4 * 0.05 = 0.02 m (below 0.03 m cap).
        let c60 = soft_converge(&S, [0.0, 0.0, 0.0], [0.4, 0.0, 0.0], 1.0 / 60.0).expect("60 Hz");
        assert!(close(c60.step_m, 0.02) && close(c60.pos[0], 0.02), "{c60:?}");
        // Same error at 120 Hz: half per frame -> same closing speed!
        let c120 = soft_converge(&S, [0.0, 0.0, 0.0], [0.4, 0.0, 0.0], 1.0 / 120.0).expect("120 Hz");
        assert!(close(c120.step_m, 0.01), "{c120:?}");
        // Even at large 4.0 m error AND low 20 FPS (dt = 0.05 s): NEVER exceeds converge_base_m (0.03 m)!
        let c_big = soft_converge(&S, [0.0, 0.0, 0.0], [4.0, 0.0, 0.0], 1.0 / 20.0).expect("big err low fps");
        assert!(close(c_big.step_m, S.converge_base_m), "must stay capped at 0.03 m/f, got {c_big:?}");
        // Even with unclamped converge_base_m = 0.5 m, hard cap CONVERGE_MAX_STEP_M (0.05 m) holds!
        let loud = Settings { converge_base_m: 0.5, converge_gain: 0.3, ..S };
        let c_hard = soft_converge(&loud, [0.0; 3], [4.0, 0.0, 0.0], 1.0 / 20.0).expect("hard cap");
        assert!(close(c_hard.step_m, CONVERGE_MAX_STEP_M), "{c_hard:?}");
        // Disabled when converge_gain == 0 or converge_base_m == 0.
        let off = Settings { converge_gain: 0.0, ..S };
        assert_eq!(soft_converge(&off, [0.0; 3], [2.0, 0.0, 0.0], DEFAULT_DT_S), None);
        let zero_cap = Settings { converge_base_m: 0.0, ..S };
        assert_eq!(soft_converge(&zero_cap, [0.0; 3], [2.0, 0.0, 0.0], DEFAULT_DT_S), None);

        // Walker::plan convergence gate: NEVER moves an idle, freshly ordered, or non-animating copy!
        let mut w = Walker::default();
        let mut b = Budget::default();
        let vel = [0.0, 4.0, 0.0];
        // Frame 0: issues Go order -> NO convergence on order frame.
        let p0 = w.plan(&S, &input(0, [0.0, 1.5, 0.0], vel, [0.0; 3]), &mut b, true);
        assert!(p0.go.is_some() && p0.converge.is_none(), "{p0:?}");
        // Frame 1: order age < CONVERGE_MIN_ORDER_AGE_FRAMES (2) -> NO convergence yet.
        let p1 = w.plan(&S, &input(1, [0.0, 1.6, 0.0], vel, [0.0; 3]), &mut b, true);
        assert!(p1.go.is_none() && p1.converge.is_none(), "{p1:?}");
        // Frame 2: order settled, but copy is NOT moving/animating (actual_speed = 0, actual_mbr = 0) -> NO convergence!
        let mut dead_idle = input(2, [0.0, 1.7, 0.0], vel, [0.0; 3]);
        dead_idle.actual_speed_mps = Some(0.0);
        dead_idle.actual_mbr = Some(0.0);
        let p2_idle = w.plan(&S, &dead_idle, &mut b, true);
        assert!(p2_idle.converge.is_none(), "must NEVER push a non-animating ped: {p2_idle:?}");
        // Frame 2 with unknown telemetry (None, None): also NEVER pushes blind!
        let mut blind = input(2, [0.0, 1.7, 0.0], vel, [0.0; 3]);
        blind.actual_speed_mps = None;
        blind.actual_mbr = None;
        assert!(w.plan(&S, &blind, &mut b, true).converge.is_none());
        // Frame 3: order settled AND copy is actually animating -> tiny <= 0.03 m trim allowed!
        let p3 = w.plan(&S, &input(3, [0.0, 1.8, 0.0], vel, [0.0; 3]), &mut b, true);
        let c = p3.converge.expect("animating copy gets tiny trim");
        assert!(c.step_m <= S.converge_base_m + 1e-4, "{c:?}");
    }

    #[test]
    fn stopping_close_halts_cleanly_without_extra_step_and_escalates_turns_in_three_steps() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        // Moving north.
        assert!(w.plan(&S, &input(0, [0.0; 3], [0.0, 4.0, 0.0], [0.0; 3]), &mut b, true).go.is_some());

        // Friend stops while copy is 0.25 m away (<= ARRIVE_M = 0.45 m), facing east (-90):
        // must halt cleanly (speed 0.0, NO walk_mps go-straight order!), and start Step 0 Desired heading immediately!
        let mut i = input(20, [0.0, 1.0, 0.0], [0.0; 3], [0.0, 0.75, 0.0]);
        i.heading_deg = -90.0;
        i.here_heading_deg = 0.0;
        let p = w.plan(&S, &i, &mut b, true);
        assert!(p.go.is_none(), "must NOT force an extra walk step within ARRIVE_M: {p:?}");
        assert_eq!(p.speed, Some(0.0));
        assert_eq!(p.turn, Some(Turn::Desired(-90.0)));

        // Frames 21..29: Step 0 Desired heading continues without spending task budget.
        for f in 21..30u64 {
            i.frame = f;
            let p = w.plan(&S, &i, &mut b, true);
            assert_eq!(p.turn, Some(Turn::Desired(-90.0)), "frame {f}");
        }
        // Frame 30 (10 frames later, still 90 deg off > 15 deg): escalates to Step 1 Achieve!
        i.frame = 30;
        assert_eq!(w.plan(&S, &i, &mut b, true).turn, Some(Turn::Achieve(-90.0)));
        // Frames 31..44: lets TASK_ACHIEVE_HEADING run without re-issuing.
        i.frame = 35;
        assert_eq!(w.plan(&S, &i, &mut b, true).turn, None);
        // Frame 45 (25 frames after turn started, still 90 deg off): escalates to Step 2 Slew!
        i.frame = 45;
        let slew = w.plan(&S, &i, &mut b, true).turn;
        match slew {
            Some(Turn::Slew(deg)) => {
                // Slewed clockwise toward -90 (270 deg) by ~4 rad/s * 1/60 s = ~3.82 deg.
                let moved = heading_delta_deg(0.0, deg);
                assert!(moved < -3.0 && moved > -5.0, "expected ~-3.82 deg slew, got {moved} (deg={deg})");
            }
            other => panic!("expected Turn::Slew at frame 45, got {other:?}"),
        }
        // Once within turn_deg (12 deg): aligned, no turn.
        i.here_heading_deg = -82.0;
        i.frame = 50;
        assert_eq!(w.plan(&S, &i, &mut b, true).turn, None);
    }

    #[test]
    fn stopping_far_issues_real_final_heading_and_waits_before_turn_escalation() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        assert!(w.plan(&S, &input(0, [0.0; 3], [0.0, 4.0, 0.0], [0.0; 3]), &mut b, true).go.is_some());
        // Friend stops 1.0 m ahead (> ARRIVE_M) facing east (-90): real heading passed on arrival order.
        let mut i = input(3, [0.0, 1.0, 0.0], [0.0; 3], [0.0, 0.0, 0.0]);
        i.heading_deg = -90.0;
        let p = w.plan(&S, &i, &mut b, true);
        let go = p.go.expect("stop order fires immediately even within min_frames");
        assert_eq!(go.target, [0.0, 1.0, 0.0]);
        assert_eq!(go.heading_deg, Some(-90.0));
        assert_eq!(p.speed, Some(S.walk_mps));
        // Arrived at frame 10, still facing north: waits TURN_AFTER_GO_FRAMES (15) before Step 0.
        let mut i = input(10, [0.0, 1.0, 0.0], [0.0; 3], [0.0, 1.0, 0.0]);
        i.heading_deg = -90.0;
        assert_eq!(w.plan(&S, &i, &mut b, true).turn, None);
        i.frame = 3 + TURN_AFTER_GO_FRAMES;
        assert_eq!(w.plan(&S, &i, &mut b, true).turn, Some(Turn::Desired(-90.0)));
    }

    #[test]
    fn standing_shuffles_and_drift_get_a_walk_order() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        // Standing, copy 0.3 m off (<= ARRIVE_M = 0.45 m): idle at rest, NO walk order and NO position push.
        let p = w.plan(&S, &input(0, [0.0; 3], [0.0; 3], [0.3, 0.0, 0.0]), &mut b, true);
        assert!(p.go.is_none() && p.speed.is_none() && p.converge.is_none(), "{p:?}");
        // 2 m off: walk there; 4 m off: run there.
        let p = w.plan(&S, &input(10, [0.0; 3], [0.0; 3], [2.0, 0.0, 0.0]), &mut b, true);
        assert!(p.go.is_some() && p.speed == Some(S.walk_mps), "{p:?}");
        let mut w2 = Walker::default();
        let p = w2.plan(&S, &input(10, [0.0; 3], [0.0; 3], [4.0, 0.0, 0.0]), &mut b, true);
        assert!(p.go.is_some() && p.speed == Some(S.run_mps), "{p:?}");
        // Same stand point: no new order while the copy walks there.
        let p = w.plan(&S, &input(30, [0.0; 3], [0.0; 3], [1.5, 0.0, 0.0]), &mut b, true);
        assert!(p.go.is_none() && p.speed == Some(S.walk_mps), "{p:?}");
        // They step 1 m aside: a new order.
        assert!(w.plan(&S, &input(40, [0.0, 1.0, 0.0], [0.0; 3], [1.0, 0.0, 0.0]), &mut b, true).go.is_some());
    }

    #[test]
    fn a_copy_that_does_not_move_is_put_there_after_stuck_frames() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        let here = [3.0, 0.0, 0.0];
        assert!(w.plan(&S, &input(0, [0.0; 3], [0.0; 3], here), &mut b, true).go.is_some());
        let mut snapped_at = None;
        for f in 1..200u64 {
            if w.plan(&S, &input(f, [0.0; 3], [0.0; 3], here), &mut b, true).snap == Some(Snap::Stuck) {
                snapped_at = Some(f);
                break;
            }
        }
        assert_eq!(snapped_at, Some(2 * u64::from(S.stuck_frames)));
        // A copy that moves (slowly) is never stuck.
        let mut w = Walker::default();
        let mut stuck = false;
        for f in 0..300u64 {
            let x = 3.0 - f as f32 * 0.008;
            stuck |= w.plan(&S, &input(f, [0.0; 3], [0.0; 3], [x.max(2.0), 0.0, 0.0]), &mut b, true).snap.is_some() && x > 2.0;
        }
        assert!(!stuck);
        // Close by (under STUCK_MIN_M): never put there for lack of progress.
        let mut w = Walker::default();
        for f in 0..300u64 {
            assert!(w.plan(&S, &input(f, [0.0; 3], [0.0; 3], [1.5, 0.0, 0.0]), &mut b, true).snap.is_none(), "frame {f}");
        }
    }

    #[test]
    fn budget_rations_orders_per_frame_and_keeps_room_for_friends() {
        let mut b = Budget::default();
        let cap = 4;
        assert!((0..3).all(|_| b.take(7, cap, false)));
        assert!(!b.take(7, cap, false));
        assert!(b.take(7, cap, true));
        assert!(!b.take(7, cap, true));
        assert!(b.take(8, cap, false));
        let mut b = Budget::default();
        assert!(b.take(1, 1, false));
        assert!(!b.take(1, 1, true));
    }

    #[test]
    fn a_deferred_order_is_given_next_frame() {
        let mut b = Budget::default();
        let one = Settings { orders_per_frame: 1, ..S };
        let vel = [0.0, 1.5, 0.0];
        let mut a = Walker::default();
        let mut c = Walker::default();
        assert!(a.plan(&one, &input(5, [0.0; 3], vel, [0.0; 3]), &mut b, true).go.is_some());
        let p = c.plan(&one, &input(5, [9.0, 0.0, 0.0], vel, [9.0, 0.0, 0.0]), &mut b, true);
        assert!(p.go.is_none() && p.deferred && p.speed.is_some(), "{p:?}");
        assert!(c.plan(&one, &input(6, [9.0, 0.0, 0.0], vel, [9.0, 0.0, 0.0]), &mut b, true).go.is_some());
    }

    #[test]
    fn forget_makes_the_next_frame_order_again_and_liveness_check_respects_standing_arrival() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        let vel = [0.0, 1.5, 0.0];
        assert!(w.plan(&S, &input(0, [0.0; 3], vel, [0.0; 3]), &mut b, true).go.is_some());
        assert!(w.has_order() && w.is_moving_order());
        assert!(!w.needs_liveness_check(1, 0.0), "wait 2 frames after issue");
        assert!(w.needs_liveness_check(2, 0.0), "moving order checked after 2 frames");
        w.forget();
        assert!(!w.has_order());
        assert!(w.plan(&S, &input(8, [0.0, 0.2, 0.0], vel, [0.0, 0.2, 0.0]), &mut b, true).go.is_some());
        // Standing arrival within ARRIVE_M does not trigger liveness check (status 7 is expected).
        let mut ws = Walker::default();
        assert!(ws.plan(&S, &input(0, [0.0; 3], [0.0; 3], [1.5, 0.0, 0.0]), &mut b, true).go.is_some());
        assert!(ws.needs_liveness_check(5, 1.0));
        assert!(!ws.needs_liveness_check(5, 0.2));
    }

    #[test]
    fn settings_are_clamped_and_ordered() {
        assert_eq!(Settings::default().clamped(), Settings::DEFAULT);
        let bad = Settings {
            lead_ms: 99_999,
            horizon_s: 99.0,
            horizon_min_m: 0.1,
            renew_m: f32::NAN,
            min_frames: 0,
            turn_deg: 90.0,
            snap_m: 0.5,
            orders_per_frame: 0,
            walk_mps: 2.5,
            run_mps: 2.0,
            sprint_mps: f32::INFINITY,
            catchup: 9.0,
            converge_gain: 5.0,
            converge_base_m: -1.0,
            sprint_rate_max: 0.5,
            ..S
        }
        .clamped();
        assert_eq!(
            (bad.lead_ms, bad.horizon_s, bad.horizon_min_m, bad.renew_m, bad.min_frames, bad.turn_deg, bad.snap_m, bad.orders_per_frame),
            (1000, 4.0, 3.0, S.renew_m, 1, 45.0, 2.0, 1)
        );
        assert_eq!((bad.catchup, bad.converge_gain, bad.converge_base_m, bad.sprint_rate_max), (1.5, 0.15, 0.0, 1.0));
        let hi = Settings { converge_base_m: 0.9, sprint_rate_max: 2.0, ..S }.clamped();
        assert_eq!((hi.converge_base_m, hi.sprint_rate_max), (CONVERGE_MAX_STEP_M, SPRINT_RATE_ENGINE_MAX));
        assert!(bad.walk_mps < bad.run_mps && bad.run_mps < bad.sprint_mps, "{bad:?}");
    }

    #[test]
    fn stats_include_snap_reasons_error_convergence_motion_and_pace_source() {
        let mut st = Stats::default();
        assert_eq!(st.line("friends", 5.0), None);
        st.note(&Plan { go: Some(Go { target: [0.0; 3], heading_deg: None }), err_m: 0.20, ..Plan::default() });
        st.note(&Plan { turn: Some(Turn::Achieve(0.0)), err_m: 0.40, ..Plan::default() });
        st.note(&Plan { turn: Some(Turn::Desired(0.0)), err_m: 0.30, ..Plan::default() }); // not a task order
        st.note(&Plan { deferred: true, err_m: 0.30, ..Plan::default() });
        st.note(&Plan { snap: Some(Snap::Far), err_m: 6.4, ..Plan::default() });
        st.note_converge(0.025);
        st.note_motion(Some(4.0), Some(3.8), Some(1.90));
        st.note_motion(Some(7.0), Some(6.8), Some(2.90));
        st.note_motion(Some(0.0), Some(0.0), Some(0.0)); // standing halt excluded from moving speed mean
        st.note_pace(1.9, PaceKind::EngineMbr);
        st.note_pace(2.9, PaceKind::EngineMbr);
        st.note_rate_boost(1.08);
        st.copies = 2;
        let line = st.line("friends", 2.0).expect("line");
        assert!(line.starts_with("walk: friends: up to 2 copies, 1.0 orders/s (go-straight 0.5, turn 0.5), 1 held back"), "{line}");
        assert!(line.contains("1 snaps (too far 1, no progress 0, jumped 0, up to 6.4 m)"), "{line}");
        assert!(line.contains("err mean 1.52 m / max 6.40 m"), "{line}");
        assert!(line.contains("converge 1f (max 0.025 m/f)"), "{line}");
        assert!(line.contains("speed act/req mean 5.3/5.5 m/s (max 6.8/7.0)"), "{line}");
        assert!(line.contains("cur mbr mean 2.40 (max 2.90)"), "{line}");
        assert!(line.contains("blend 1.90-2.90 (engine SpeedToMBR)"), "{line}");
        assert!(line.contains("rate boost 1f (max 1.08x)"), "{line}");

        let mut st2 = Stats::default();
        st2.note_motion(Some(3.0), Some(0.0), None); // no MBR getter -> cur mbr omitted, actual speed still shown
        st2.note_pace(1.1, PaceKind::EngineMbr);
        st2.note_pace(2.0, PaceKind::MapMbr);
        let l2 = st2.line("traffic", 1.0).expect("line 2");
        assert!(l2.contains("speed act/req mean 0.0/3.0 m/s (max 0.0/3.0)"), "{l2}");
        assert!(!l2.contains("cur mbr"), "{l2}");
        assert!(l2.contains("blend 1.10-2.00 (engine SpeedToMBR, ours when not sane)"), "{l2}");
    }

    #[test]
    fn traffic_classifier_distinguishes_walking_panicked_fast_ragdoll_and_hands_back() {
        let mut c = TrafficPedClassifier::default();
        // Normal walk (1.5 m/s) and run (4.0 m/s): Walking, not panicked.
        let d_walk = c.classify(&TrafficPedSample { pos: [0.0, 0.0, 0.0], vel: [0.0, 1.5, 0.0], dt_s: DEFAULT_DT_S, ..Default::default() });
        assert_eq!(d_walk.class, TrafficPedClass::Walking);
        assert!(!d_walk.panicked);

        // Smooth ramp into panicked fleeing sprint (6.5 m/s <= 7.5 m/s): stays Walking + panicked.
        for step in 1..=25u32 {
            let v = 1.5 + (step as f32 / 25.0) * 5.0; // ramps to 6.5 m/s over 0.42 s
            let d = c.classify(&TrafficPedSample {
                pos: [0.0, step as f32 * 0.08, 0.0],
                vel: [0.0, v, 0.0],
                dt_s: DEFAULT_DT_S,
                ..Default::default()
            });
            assert_eq!(d.class, TrafficPedClass::Walking, "step {step} v={v}");
            assert_eq!(d.panicked, v >= TRAFFIC_PANIC_RUN_MPS, "step {step} v={v}");
        }

        // Faster than sprint (12 m/s): immediately FastMoving.
        let d_fast = c.classify(&TrafficPedSample { pos: [0.0, 3.0, 0.0], vel: [0.0, 12.0, 0.0], dt_s: DEFAULT_DT_S, ..Default::default() });
        assert_eq!(d_fast.class, TrafficPedClass::FastMoving);
        assert!(!d_fast.panicked);

        // Brief dip to 6.8 m/s (above TRAFFIC_FAST_EXIT_MPS = 6.2) stays FastMoving (hysteresis).
        let d_hyst = c.classify(&TrafficPedSample { pos: [0.0, 3.1, 0.0], vel: [0.0, 6.8, 0.0], dt_s: DEFAULT_DT_S, ..Default::default() });
        assert_eq!(d_hyst.class, TrafficPedClass::FastMoving);

        // Slowing down to 4.0 m/s requires TRAFFIC_SLOW_CONFIRM_FRAMES consecutive calm frames to hand back.
        for f in 1..TRAFFIC_SLOW_CONFIRM_FRAMES {
            let d = c.classify(&TrafficPedSample { pos: [0.0, 3.2 + f as f32 * 0.06, 0.0], vel: [0.0, 4.0, 0.0], dt_s: DEFAULT_DT_S, ..Default::default() });
            assert_eq!(d.class, TrafficPedClass::FastMoving, "still confirming slow frame {f}");
        }
        let d_back = c.classify(&TrafficPedSample { pos: [0.0, 3.5, 0.0], vel: [0.0, 4.0, 0.0], dt_s: DEFAULT_DT_S, ..Default::default() });
        assert_eq!(d_back.class, TrafficPedClass::Walking);

        // Owner ragdoll flag immediately classifies as Ragdoll and hands back when cleared.
        let d_rag = c.classify(&TrafficPedSample {
            pos: [0.0, 3.6, 0.0],
            vel: [0.0, 9.0, -2.0],
            dt_s: DEFAULT_DT_S,
            owner_ragdoll: true,
            ..Default::default()
        });
        assert_eq!(d_rag.class, TrafficPedClass::Ragdoll);
        let d_local_rag = c.classify(&TrafficPedSample {
            pos: [0.0, 3.6, 0.0],
            vel: [0.0, 0.5, 0.0],
            dt_s: DEFAULT_DT_S,
            local_ragdoll: true,
            ..Default::default()
        });
        assert_eq!(d_local_rag.class, TrafficPedClass::Ragdoll);
        let d_stand = c.classify(&TrafficPedSample { pos: [0.0, 3.6, 0.0], vel: [0.0, 0.5, 0.0], dt_s: DEFAULT_DT_S, ..Default::default() });
        assert_eq!(d_stand.class, TrafficPedClass::Walking);
    }

    #[test]
    fn traffic_classifier_detects_airborne_and_thrown_impulse_below_fast_threshold() {
        // Falling fast vertically while moving slowly horizontally -> FastMoving (airborne).
        let mut c_air = TrafficPedClassifier::default();
        let d_air = c_air.classify(&TrafficPedSample {
            pos: [0.0, 0.0, 10.0],
            vel: [0.0, 2.0, -6.5],
            dt_s: DEFAULT_DT_S,
            ..Default::default()
        });
        assert_eq!(d_air.class, TrafficPedClass::FastMoving);
        assert!(d_air.thrown_or_airborne);

        // Standing ped suddenly struck/launched to 7.0 m/s in one frame (high impulse accel) -> FastMoving.
        let mut c_hit = TrafficPedClassifier::default();
        assert_eq!(
            c_hit.classify(&TrafficPedSample { pos: [0.0; 3], vel: [0.0; 3], dt_s: DEFAULT_DT_S, ..Default::default() }).class,
            TrafficPedClass::Walking
        );
        let d_hit = c_hit.classify(&TrafficPedSample {
            pos: [0.1, 0.0, 0.0],
            vel: [7.0, 0.0, 0.0],
            dt_s: DEFAULT_DT_S,
            ..Default::default()
        });
        assert_eq!(d_hit.class, TrafficPedClass::FastMoving);
        assert!(d_hit.thrown_or_airborne);

        // Teleport (`snapped = true`) resets EMA so it does not invent fake thrown acceleration.
        let mut c_snap = TrafficPedClassifier::default();
        c_snap.classify(&TrafficPedSample { pos: [0.0; 3], vel: [0.0; 3], dt_s: DEFAULT_DT_S, ..Default::default() });
        let d_snap = c_snap.classify(&TrafficPedSample {
            pos: [50.0, 0.0, 0.0],
            vel: [6.8, 0.0, 0.0],
            dt_s: DEFAULT_DT_S,
            snapped: true,
            ..Default::default()
        });
        assert_eq!(d_snap.class, TrafficPedClass::Walking);
        assert!(d_snap.panicked);
    }

    #[test]
    fn traffic_vehicle_matching_and_sustained_cruise_fallback() {
        let car = NearbyCar { entity: 0xABCD, pos: [10.0, 20.0, 1.0], vel: [0.0, 14.0, 0.0] };
        // Sidewalk pedestrian walking slowly next to moving car: NOT matched.
        assert_eq!(match_ped_vehicle([12.0, 20.0, 1.0], [0.0, 1.4, 0.0], &[car], false), None);
        // Pedestrian sitting inside the moving car matching its speed: matched!
        assert_eq!(match_ped_vehicle([10.5, 20.2, 1.3], [0.2, 13.8, 0.0], &[car], false), Some(0xABCD));
        // Stopped car at a red light: while already in vehicle and still inside cabin, stays matched.
        let stopped_car = NearbyCar { entity: 0xABCD, pos: [10.0, 40.0, 1.0], vel: [0.0, 0.0, 0.0] };
        assert_eq!(match_ped_vehicle([10.4, 40.0, 1.2], [0.0, 0.0, 0.0], &[stopped_car], true), Some(0xABCD));
        // Steps out and walks away from stopped car: exits Vehicle!
        assert_eq!(match_ped_vehicle([12.2, 40.0, 1.0], [1.5, 0.0, 0.0], &[stopped_car], true), None);

        // Sustained smooth 15 m/s level motion without a matched car promotes to Vehicle.
        let mut c = TrafficPedClassifier::default();
        for f in 0..TRAFFIC_VEH_SUSTAINED_FRAMES {
            let d = c.classify(&TrafficPedSample {
                pos: [0.0, f as f32 * 0.25, 1.0],
                vel: [0.0, 15.0, 0.0],
                dt_s: DEFAULT_DT_S,
                ..Default::default()
            });
            if f + 1 < TRAFFIC_VEH_SUSTAINED_FRAMES {
                assert_eq!(d.class, TrafficPedClass::FastMoving, "frame {f}");
            } else {
                assert_eq!(d.class, TrafficPedClass::Vehicle, "promoted on frame {f}");
            }
        }
        // Slows down to 1.5 m/s after getting out -> exits Vehicle back to Walking after TRAFFIC_VEH_EXIT_FRAMES.
        let mut exited = false;
        for f in 0..(TRAFFIC_VEH_EXIT_FRAMES + 2) {
            let d = c.classify(&TrafficPedSample {
                pos: [0.0, 10.0 + f as f32 * 0.02, 1.0],
                vel: [0.0, 1.5, 0.0],
                dt_s: DEFAULT_DT_S,
                ..Default::default()
            });
            if d.class == TrafficPedClass::Walking {
                exited = true;
                break;
            }
        }
        assert!(exited, "should hand back to Walking after slowing down");
    }

    #[test]
    fn fast_track_smoothly_follows_without_snapping_and_handles_ragdoll() {
        // 16 m/s fast-moving copy 3 m behind: smooth light position + velocity, NO snap.
        let ft = plan_fast_track([0.0, 0.0, 0.0], 0.0, [0.0, 3.0, 0.0], [0.0, 16.0, 0.0], 0.0, DEFAULT_DT_S, false, false);
        assert!(ft.snap.is_none(), "{ft:?}");
        let next = ft.pos.expect("smooth position step");
        assert!(next[1] > 0.5 && next[1] < 2.5, "{next:?}");
        assert_eq!(ft.vel, Some([0.0, 16.0, 0.0]));

        // Simulate 3 s (180 frames) of chasing a 18 m/s target even if entity velocity is fully damped to 0:
        // steady-state error stays well under TRAFFIC_FAST_SNAP_M -> ZERO snaps!
        let mut here = [0.0, 0.0, 0.0];
        let mut snaps = 0u32;
        for f in 1..=180u32 {
            let target = [0.0, f as f32 * 18.0 * DEFAULT_DT_S, 0.0];
            let p = plan_fast_track(here, 0.0, target, [0.0, 18.0, 0.0], 0.0, DEFAULT_DT_S, false, false);
            if p.snap.is_some() {
                snaps += 1;
                here = target;
            } else if let Some(np) = p.pos {
                here = np;
            }
        }
        assert_eq!(snaps, 0, "smooth fast tracking must eliminate lag snaps");

        // Emergency snap only beyond TRAFFIC_FAST_SNAP_M (18 m).
        let far = plan_fast_track([0.0; 3], 0.0, [0.0, 22.0, 0.0], [0.0, 18.0, 0.0], 0.0, DEFAULT_DT_S, false, false);
        assert_eq!(far.snap, Some(Snap::Far));

        // Settled ragdoll on the ground (within 4 m, low speed): physics left untouched.
        let settled = plan_fast_track([0.0; 3], 0.0, [1.5, 0.0, 0.0], [0.2, 0.0, 0.0], 0.0, DEFAULT_DT_S, false, true);
        assert!(settled.snap.is_none() && settled.pos.is_none() && settled.vel.is_none(), "{settled:?}");

        // Flying ragdoll (10 m/s): smoothly tracked without walk orders or heading fights.
        let flying = plan_fast_track([0.0; 3], 0.0, [0.0, 5.0, 2.0], [0.0, 10.0, 3.0], 45.0, DEFAULT_DT_S, false, true);
        assert!(flying.snap.is_none() && flying.pos.is_some() && flying.vel.is_some() && flying.heading_deg.is_none(), "{flying:?}");
    }

    #[test]
    fn panicked_runner_uses_sprint_pace_bounded_boost_and_calm_order_gating() {
        let ts = traffic_walk_settings(&S, true);
        assert!(ts.min_frames >= TRAFFIC_PANIC_MIN_FRAMES);
        assert!(ts.renew_deg >= TRAFFIC_RENEW_DEG);
        assert!(ts.renew_m >= TRAFFIC_RENEW_M);
        assert!(ts.snap_m >= TRAFFIC_PANIC_SNAP_M);

        // Panicked civilian at 5.2 m/s lagging 1.2 m behind gets sprint pace + bounded move-rate boost.
        let mut plan = Plan { speed: Some(5.9), ..Plan::default() };
        boost_panicked_plan(&ts, &mut plan, 1.2);
        assert!(plan.speed.is_some_and(|v| v >= ts.sprint_mps), "{plan:?}");
        let rate = plan.move_rate.expect("bounded move rate boost");
        assert!(rate > 1.0 && rate <= SPRINT_RATE_ENGINE_MAX, "rate {rate}");

        // Engine cap 1.15 holds even if settings had a higher value.
        let over = Settings { sprint_rate_max: 2.0, ..S };
        let mut p2 = Plan { speed: Some(6.0), ..Plan::default() };
        boost_panicked_plan(&over, &mut p2, 5.0);
        assert!(close(p2.move_rate.unwrap(), SPRINT_RATE_ENGINE_MAX));
    }

    #[test]
    fn stats_report_per_class_traffic_people_counts() {
        let mut st = Stats::default();
        st.note_traffic_classes(18, 3, 1, 2);
        st.note_traffic_classes(20, 2, 1, 2);
        st.note_fast_track(&FastTrackPlan { err_m: 1.2, ..Default::default() });
        let line = st.line("traffic people", 5.0).expect("line");
        assert!(
            line.contains("up to 25 copies, classes (walking 20/38f, fast-moving 3/5f, ragdoll 1/2f, vehicle 2/4f)"),
            "{line}"
        );
        // Even with 0 walking orders (e.g. only fast-moving/vehicle peds), the line still emits.
        let mut st_nonwalk = Stats::default();
        st_nonwalk.note_traffic_classes(0, 2, 0, 1);
        let l2 = st_nonwalk.line("traffic people", 5.0).expect("line when only non-walking");
        assert!(l2.contains("classes (walking 0/0f, fast-moving 2/2f, ragdoll 0/0f, vehicle 1/1f)"), "{l2}");
    }
}
