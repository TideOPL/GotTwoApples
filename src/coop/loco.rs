//! Locomotion for co-op copies: walk friends' and traffic people's copies with game tasks
//! (go-straight to a point slightly ahead, continuous move blend, achieve-heading when standing),
//! as in docs/research/leonida/NOTES.md section 7 (proposals 1-2). Pure logic only; game calls stay in hook.rs.
//!
//! Per frame and copy, [`Walker::plan`] says what to do (LeonidaMenu's "ViceOnline" rules, NOTES 2.3):
//! - **snap** (put the copy where they are) only when they jumped, the copy is more than `snap_m`
//!   off, or it made no progress for `stuck_frames` frames while at least [`STUCK_MIN_M`] off;
//! - a **go-straight order** towards their lead point (where they are + velocity × (lead time +
//!   speed term)), only when that point moved more than `renew_m`, their direction turned more than
//!   `renew_deg`, the copy nears the ordered point, or they start / stop, and never sooner than
//!   `min_frames` after the copy's last order;
//! - the **speed** the copy should move at this frame (theirs, plus a catch-up along their way),
//!   which hook.rs sets as a continuous move blend ratio every frame ([`blend_for_speed`], or the
//!   game's own speed-to-blend map checked by [`pick_blend`]); never a position write;
//! - standing: a **turn** (achieve-heading) order when the copy faces more than `turn_deg` off.
//!
//! Orders are rationed across all copies by [`Budget`]; [`Stats`] makes the "Co-op: walk:" lines.

use std::sync::Mutex;

/// Standing: this close (m, flat) to where they stand counts as there.
pub const ARRIVE_M: f32 = 0.6;
/// They start walking above this speed (m/s) and stand again below [`MOVING_OFF_MPS`].
pub const MOVING_ON_MPS: f32 = 0.35;
pub const MOVING_OFF_MPS: f32 = 0.25;
/// "No progress" only counts this far (m) off them, and once the copy's order is `stuck_frames` old.
pub const STUCK_MIN_M: f32 = 2.0;
/// Moving less than this (m) over `stuck_frames` frames is no progress.
pub const STUCK_MOVE_M: f32 = 0.1;
/// Walking: a copy this close (m, flat) to the point it was sent to gets a fresh order.
pub const NEAR_TARGET_M: f32 = 1.0;
/// Walking: the point a copy is sent to is at least `renew_m` + this (m) ahead of it, so it never
/// arrives (and slows to a stop) between two orders.
pub const AHEAD_EXTRA_M: f32 = 1.5;
/// The catch-up along their way changes the copy's speed by at most this (m/s).
pub const MAX_CATCHUP_MPS: f32 = 1.5;
/// Standing further off than this (m): the copy runs there instead of walking.
pub const RUN_TO_STAND_M: f32 = 3.0;
/// Achieve-heading: the game gives up after this long (ms, as ViceOnline's 1500).
pub const TURN_TIMEOUT_MS: i32 = 1500;
/// A turn is ordered again after this many frames (the timeout) when the copy still faces off.
pub const TURN_RETRY_FRAMES: u64 = 90;
/// After a go-straight order (it turns the copy to their heading on arrival), wait this many
/// frames before a separate turn order.
pub const TURN_AFTER_GO_FRAMES: u64 = 45;
/// Go-straight's float at +0x1C, as ViceOnline passes it (its meaning is not confirmed: a slide or
/// arrival distance).
pub const SLIDE_M: f32 = 0.25;

/// Tuning, from `[coop] loco*` in TidesTrainer.ini (read again on Ctrl+F7).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Walk copies with go-straight orders and a continuous pace (false: friends follow a hidden
    /// leader and traffic people get the older walk orders, as before).
    pub enabled: bool,
    /// The lead point is where they are + velocity × (lead_ms + lead_speed_ms × speed in m/s).
    pub lead_ms: u32,
    pub lead_speed_ms: u32,
    /// A new go-straight order when the lead point moved more than this (m) from the last one ...
    pub renew_m: f32,
    /// ... or their direction turned more than this (degrees) ...
    pub renew_deg: f32,
    /// ... and at least this many frames after the copy's last order.
    pub min_frames: u32,
    /// Standing: a turn order when the copy faces more than this (degrees) off.
    pub turn_deg: f32,
    /// Put the copy where they are past this error (m) ...
    pub snap_m: f32,
    /// ... or after this many frames without progress.
    pub stuck_frames: u32,
    /// Task orders for all copies together in one frame (friends may use all, traffic all but a quarter).
    pub orders_per_frame: u32,
    /// Walk, run and sprint speeds (m/s) of the blend map 1 / 2 / 3.
    pub walk_mps: f32,
    pub run_mps: f32,
    pub sprint_mps: f32,
    /// Catch-up along their way: m/s faster per metre behind (slower per metre ahead).
    pub catchup: f32,
    /// Use the game's own speed-to-blend map (respects the walk style) when its key is there.
    pub game_blend: bool,
}

impl Settings {
    pub const DEFAULT: Settings = Settings {
        enabled: true,
        lead_ms: 250,
        lead_speed_ms: 50,
        renew_m: 1.5,
        renew_deg: 20.0,
        min_frames: 8,
        turn_deg: 25.0,
        snap_m: 6.0,
        stuck_frames: 16,
        orders_per_frame: 6,
        walk_mps: 1.5,
        run_mps: 4.0,
        sprint_mps: 7.0,
        catchup: 0.5,
        game_blend: true,
    };

    /// Every value inside its sane range (out of range: the nearest end; not a number: the
    /// default), walk < run < sprint.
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
            renew_m: f(self.renew_m, 0.25, 10.0, d.renew_m),
            renew_deg: f(self.renew_deg, 2.0, 90.0, d.renew_deg),
            min_frames: self.min_frames.clamp(1, 60),
            turn_deg: f(self.turn_deg, 5.0, 90.0, d.turn_deg),
            snap_m: f(self.snap_m, 2.0, 50.0, d.snap_m),
            stuck_frames: self.stuck_frames.clamp(4, 240),
            orders_per_frame: self.orders_per_frame.clamp(1, 64),
            walk_mps,
            run_mps,
            sprint_mps,
            catchup: f(self.catchup, 0.0, 3.0, d.catchup),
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

/// The game heading (degrees) of a flat direction: heading h faces (-sin h, cos h).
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

/// How far ahead (s) of them the lead point is at this speed: `lead_ms` plus the speed term.
pub fn lead_time_s(s: &Settings, speed: f32) -> f32 {
    (s.lead_ms as f32 + s.lead_speed_ms as f32 * speed.max(0.0)) / 1000.0
}

/// Where they will be a moment from now: their position carried along their flat velocity.
pub fn lead_point(s: &Settings, pos: [f32; 3], vel: [f32; 3]) -> [f32; 3] {
    let t = lead_time_s(s, speed_xy(vel));
    [pos[0] + vel[0] * t, pos[1] + vel[1] * t, pos[2]]
}

/// Continuous move blend ratio for a speed (m/s): 0-1 up to walking, 1-2 up to running, 2-3 up
/// to sprinting, 3 above (piecewise linear between the gait speeds, NOTES 2.3).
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

/// The blend to set for `speed`: the game's answer (`game`) when it is sane, else our map's.
/// Returns it and whether the game's was used.
pub fn pick_blend(s: &Settings, speed: f32, game: Option<f32>) -> (f32, bool) {
    match game {
        Some(g) if g.is_finite() && (0.0..=3.05).contains(&g) && (speed < s.walk_mps * 0.8 || g >= 0.5) => (g.min(3.0), true),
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
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Input {
    /// Frame counter (one step per game frame).
    pub frame: u64,
    /// Where they are, how they move and which way they face (the drawn state).
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading_deg: f32,
    /// Where the copy is and which way it faces.
    pub here: [f32; 3],
    pub here_heading_deg: f32,
    /// They jumped (a teleport) or just appeared.
    pub snapped: bool,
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

/// A go-straight order: to `target`, turning to `heading_deg` on arrival.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Go {
    pub target: [f32; 3],
    pub heading_deg: f32,
}

/// What to do to one copy this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Plan {
    /// Put it where they are (nothing else this frame).
    pub snap: Option<Snap>,
    pub go: Option<Go>,
    /// Achieve-heading order to this heading (degrees).
    pub turn: Option<f32>,
    /// The speed (m/s) it should move at: set as a move blend ratio every frame (None: leave it).
    /// Always set with `go`.
    pub speed: Option<f32>,
    /// An order was due but the frame's budget was spent: asked again next frame.
    pub deferred: bool,
    /// Distance between the copy and them (m).
    pub err_m: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Order {
    frame: u64,
    /// Their lead point (walking) or where they stood, when ordered.
    lead: [f32; 3],
    /// Where the copy was sent (walking: the lead point carried further along their way).
    target: [f32; 3],
    dir_deg: f32,
    moving: bool,
}

/// The walk state of one copy.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Walker {
    moving: bool,
    order: Option<Order>,
    /// Frame of the copy's last order of any kind.
    last_task: Option<u64>,
    /// Last turn order: frame and heading.
    turn: Option<(u64, f32)>,
    stuck_ref: Option<[f32; 3]>,
    stuck_frames: u32,
}

impl Walker {
    /// Its task was replaced (a shot, an emote, a fall, a snap): the next frame orders afresh.
    pub fn forget(&mut self) {
        self.order = None;
        self.turn = None;
        self.stuck_ref = None;
        self.stuck_frames = 0;
    }

    /// A go-straight order of ours is in place.
    pub fn has_order(&self) -> bool {
        self.order.is_some()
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
    /// taken as given: if hook.rs cannot give one, it calls [`Walker::forget`].
    pub fn plan(&mut self, s: &Settings, i: &Input, budget: &mut Budget, friend: bool) -> Plan {
        let err = [i.pos[0] - i.here[0], i.pos[1] - i.here[1], i.pos[2] - i.here[2]];
        let err_m = (err[0] * err[0] + err[1] * err[1] + err[2] * err[2]).sqrt();
        let off_xy = err[0].hypot(err[1]);
        let v = speed_xy(i.vel);
        self.moving = if self.moving { v >= MOVING_OFF_MPS } else { v >= MOVING_ON_MPS };
        let mut plan = Plan { err_m, ..Plan::default() };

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
            self.last_task = Some(i.frame);
            plan.snap = Some(why);
            return plan;
        }
        let free = self.last_task.is_none_or(|f| i.frame.saturating_sub(f) >= u64::from(s.min_frames));

        if self.moving {
            let fwd = [i.vel[0] / v, i.vel[1] / v];
            // Behind them along their way (> 0) or ahead (< 0): faster or slower, never a push.
            let along = err[0] * fwd[0] + err[1] * fwd[1];
            plan.speed = Some((v + (s.catchup * along).clamp(-MAX_CATCHUP_MPS, MAX_CATCHUP_MPS)).max(0.0));
            let lead = lead_point(s, i.pos, i.vel);
            let dir = heading_of(fwd);
            let renew = match self.order {
                None => true,
                Some(o) if !o.moving => true,
                Some(o) => {
                    dist_xy(lead, o.lead) > s.renew_m
                        || heading_delta_deg(o.dir_deg, dir).abs() > s.renew_deg
                        || dist_xy(i.here, o.target) < NEAR_TARGET_M
                }
            };
            if renew && free {
                if budget.take(i.frame, s.orders_per_frame, friend) {
                    let ahead = (lead[0] - i.here[0]) * fwd[0] + (lead[1] - i.here[1]) * fwd[1];
                    let extra = (s.renew_m + AHEAD_EXTRA_M - ahead).max(0.0);
                    let target = [lead[0] + fwd[0] * extra, lead[1] + fwd[1] * extra, lead[2]];
                    self.order = Some(Order { frame: i.frame, lead, target, dir_deg: dir, moving: true });
                    self.last_task = Some(i.frame);
                    plan.go = Some(Go { target, heading_deg: i.heading_deg });
                } else {
                    plan.deferred = true;
                }
            }
            return plan;
        }

        // Standing: walk (or run) to where they stand; stop a copy still walking.
        let walking_order = self.order.is_some_and(|o| o.moving);
        plan.speed = if off_xy > RUN_TO_STAND_M {
            Some(s.run_mps)
        } else if off_xy > ARRIVE_M {
            Some(s.walk_mps)
        } else if walking_order {
            Some(0.0)
        } else {
            None
        };
        let renew = match self.order {
            None => off_xy > ARRIVE_M,
            Some(o) if o.moving => true,
            Some(o) => off_xy > ARRIVE_M && dist_xy(i.pos, o.lead) > ARRIVE_M,
        };
        if renew {
            if !free {
                return plan;
            }
            if budget.take(i.frame, s.orders_per_frame, friend) {
                self.order = Some(Order { frame: i.frame, lead: i.pos, target: i.pos, dir_deg: i.heading_deg, moving: false });
                self.last_task = Some(i.frame);
                self.turn = None;
                plan.go = Some(Go { target: i.pos, heading_deg: i.heading_deg });
                plan.speed = Some(plan.speed.unwrap_or(s.walk_mps).max(s.walk_mps));
            } else {
                plan.deferred = true;
            }
            return plan;
        }

        // There: turn to face their way when clearly off.
        let off_deg = heading_delta_deg(i.here_heading_deg, i.heading_deg).abs();
        let since_go = self.order.map_or(u64::MAX, |o| i.frame.saturating_sub(o.frame));
        let again = self.turn.is_none_or(|(f, h)| {
            i.frame.saturating_sub(f) >= TURN_RETRY_FRAMES || heading_delta_deg(h, i.heading_deg).abs() > s.turn_deg
        });
        if off_xy <= ARRIVE_M + 0.4 && off_deg > s.turn_deg && since_go >= TURN_AFTER_GO_FRAMES && again && free {
            if budget.take(i.frame, s.orders_per_frame, friend) {
                self.turn = Some((i.frame, i.heading_deg));
                self.last_task = Some(i.frame);
                plan.turn = Some(i.heading_deg);
            } else {
                plan.deferred = true;
            }
        }
        plan
    }
}

/// Counts for the "Co-op: walk:" lines (one set for friends' copies, one for traffic people).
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
    pub blends: u32,
    pub blend_min: f32,
    pub blend_max: f32,
    /// Blends from the game's map / from ours (the game's was missing or not sane).
    pub game_blends: u32,
    pub map_blends: u32,
    /// Most copies walked in one frame.
    pub copies: u32,
}

impl Stats {
    /// Counts what a plan asked for (as given).
    pub fn note(&mut self, p: &Plan) {
        self.go += u32::from(p.go.is_some());
        self.turn += u32::from(p.turn.is_some());
        self.deferred += u32::from(p.deferred);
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

    /// Counts a blend set on a copy.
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

    /// The log line for `secs` seconds of counts (None when nothing was walked).
    pub fn line(&self, who: &str, secs: f32) -> Option<String> {
        let snaps = self.snap_jumped + self.snap_far + self.snap_stuck;
        if self.go + self.turn + snaps + self.blends + self.deferred == 0 {
            return None;
        }
        let secs = secs.max(0.001);
        let rate = |n: u32| n as f32 / secs;
        let blend = if self.blends == 0 {
            "no blend set".to_owned()
        } else {
            let src = match (self.game_blends, self.map_blends) {
                (_, 0) => "game's map",
                (0, _) => "our map",
                _ => "game's map, ours when it was not sane",
            };
            format!("blend {:.2}-{:.2} ({src})", self.blend_min, self.blend_max)
        };
        let snap_max = if snaps > 0 { format!(", up to {:.1} m", self.snap_max_m) } else { String::new() };
        Some(format!(
            "walk: {who}: up to {} copies, {:.1} orders/s (go-straight {:.1}, turn {:.1}), {} held back by the budget, {snaps} snaps (too far {}, no progress {}, jumped {}{snap_max}), {blend}",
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
        Input { frame, pos, vel, heading_deg: heading_of([vel[0], vel[1]]), here, here_heading_deg: heading_of([vel[0], vel[1]]), snapped: false }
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
        // No pops: small speed steps give small blend steps, always rising.
        let mut prev = 0.0;
        for n in 1..=900 {
            let b = blend_for_speed(&S, n as f32 * 0.01);
            assert!(b >= prev && b - prev < 0.01, "at {} m/s: {prev} -> {b}", n as f32 * 0.01);
            prev = b;
        }
    }

    #[test]
    fn game_blend_is_used_only_when_sane() {
        assert_eq!(pick_blend(&S, 1.5, Some(1.1)), (1.1, true));
        assert_eq!(pick_blend(&S, 0.2, Some(0.1)), (0.1, true));
        assert_eq!(pick_blend(&S, 9.0, Some(3.02)), (3.0, true));
        // Missing, not a number, out of range, or 0 for a walking speed: our map.
        for g in [None, Some(f32::NAN), Some(-0.5), Some(4.0), Some(0.0)] {
            assert_eq!(pick_blend(&S, 4.0, g), (2.0, false), "{g:?}");
        }
    }

    #[test]
    fn lead_point_is_a_quarter_second_plus_the_speed_term() {
        assert!(close(lead_time_s(&S, 0.0), 0.25));
        assert!(close(lead_time_s(&S, 4.0), 0.45));
        let p = lead_point(&S, [10.0, 20.0, 5.0], [0.0, 2.0, -3.0]);
        // 2 m/s: 0.25 + 0.1 s ahead, along the flat velocity only.
        assert!(close(p[0], 10.0) && close(p[1], 20.7) && close(p[2], 5.0), "{p:?}");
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
    fn walking_orders_are_renewed_on_change_with_an_eight_frame_floor() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        let vel = [0.0, 1.5, 0.0];
        // First frame: an order at once, ahead of the copy.
        let p = w.plan(&S, &input(100, [0.0, 0.0, 0.0], vel, [0.0, 0.0, 0.0]), &mut b, true);
        let go = p.go.expect("first order");
        assert!(go.target[1] >= S.renew_m + AHEAD_EXTRA_M - 1e-3, "carried ahead of the copy: {go:?}");
        assert!(close(go.target[0], 0.0));
        assert!(p.speed.is_some_and(|v| close(v, 1.5)));
        // Walking on, a little at a time: no new order (the point moved less than renew_m).
        for f in 101..150u64 {
            let y = (f - 100) as f32 * 1.5 / 60.0;
            let p = w.plan(&S, &input(f, [0.0, y, 0.0], vel, [0.0, y, 0.0]), &mut b, true);
            assert!(p.go.is_none(), "frame {f}: {p:?}");
            assert!(p.speed.is_some(), "the pace is set every frame");
        }
        // Moved more than renew_m since the order: a new one.
        let p = w.plan(&S, &input(170, [0.0, 1.8, 0.0], vel, [0.0, 1.8, 0.0]), &mut b, true);
        assert!(p.go.is_some());
        // A sharp turn right after: held for 8 frames, then ordered.
        let side = [1.5, 0.0, 0.0];
        for f in 171..178u64 {
            assert!(w.plan(&S, &input(f, [0.0, 1.8, 0.0], side, [0.0, 1.8, 0.0]), &mut b, true).go.is_none(), "frame {f}");
        }
        let p = w.plan(&S, &input(178, [0.0, 1.8, 0.0], side, [0.0, 1.8, 0.0]), &mut b, true);
        assert!(p.go.is_some(), "turned more than renew_deg, 8 frames later");
        // A small turn (10 degrees) is no reason for an order.
        let (sn, cs) = 10f32.to_radians().sin_cos();
        let slight = [1.5 * cs, -1.5 * sn, 0.0];
        assert!(w.plan(&S, &input(200, [0.1, 1.8, 0.0], slight, [0.1, 1.8, 0.0]), &mut b, true).go.is_none());
    }

    #[test]
    fn a_copy_near_its_point_gets_a_fresh_order() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        let vel = [0.0, 1.5, 0.0];
        let go = w.plan(&S, &input(0, [0.0; 3], vel, [0.0; 3]), &mut b, true).go.expect("order");
        // The copy ran ahead to near its point while they barely moved.
        let near = [go.target[0], go.target[1] - 0.5, 0.0];
        let p = w.plan(&S, &input(20, [0.0, 0.5, 0.0], vel, near), &mut b, true);
        assert!(p.go.is_some(), "{p:?}");
        // It is ahead of them: slower than their pace.
        assert!(p.speed.is_some_and(|v| v < 1.5), "{p:?}");
    }

    #[test]
    fn the_pace_catches_up_without_pushing() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        let vel = [0.0, 4.0, 0.0];
        // 1 m behind: 0.5 m/s faster; 10 m would be clamped (but that is a snap, so test 3 m ahead).
        let p = w.plan(&S, &input(0, [0.0, 1.0, 0.0], vel, [0.0; 3]), &mut b, true);
        assert!(p.speed.is_some_and(|v| close(v, 4.5)), "{p:?}");
        let p = w.plan(&S, &input(1, [0.0, 0.0, 0.0], vel, [0.0, 4.0, 0.0]), &mut b, true);
        assert!(p.speed.is_some_and(|v| close(v, 4.0 - MAX_CATCHUP_MPS)), "{p:?}");
        // Off to the side only: no change of pace.
        let p = w.plan(&S, &input(2, [0.0, 0.0, 0.0], vel, [1.0, 0.0, 0.0]), &mut b, true);
        assert!(p.speed.is_some_and(|v| close(v, 4.0)), "{p:?}");
        assert!(p.snap.is_none());
    }

    #[test]
    fn stopping_sends_the_copy_to_where_they_stand_then_turns_it() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        assert!(w.plan(&S, &input(0, [0.0; 3], [0.0, 1.5, 0.0], [0.0; 3]), &mut b, true).go.is_some());
        // They stopped 1 m on, facing east (-90).
        let mut i = input(20, [0.0, 1.0, 0.0], [0.0; 3], [0.0, 0.8, 0.0]);
        i.heading_deg = -90.0;
        let p = w.plan(&S, &i, &mut b, true);
        let go = p.go.expect("stop order");
        assert_eq!(go.target, [0.0, 1.0, 0.0]);
        assert_eq!(go.heading_deg, -90.0);
        assert!(p.speed.is_some_and(|v| v >= S.walk_mps));
        // Arrived but still facing north: the go order turns it on arrival, so a separate turn
        // waits TURN_AFTER_GO_FRAMES.
        let mut i = input(30, [0.0, 1.0, 0.0], [0.0; 3], [0.0, 1.0, 0.0]);
        i.heading_deg = -90.0;
        let p = w.plan(&S, &i, &mut b, true);
        assert!(p.go.is_none() && p.turn.is_none() && p.speed.is_none(), "{p:?}");
        i.frame = 20 + TURN_AFTER_GO_FRAMES;
        assert_eq!(w.plan(&S, &i, &mut b, true).turn, Some(-90.0));
        // Not again until the timeout, unless they turn further.
        i.frame += 10;
        assert!(w.plan(&S, &i, &mut b, true).turn.is_none());
        i.heading_deg = 180.0;
        i.frame += 10;
        assert_eq!(w.plan(&S, &i, &mut b, true).turn, Some(180.0));
        // Facing their way (within turn_deg): nothing.
        i.here_heading_deg = 170.0;
        i.frame += 200;
        let p = w.plan(&S, &i, &mut b, true);
        assert_eq!(p, Plan { err_m: 0.0, ..Plan::default() });
    }

    #[test]
    fn standing_shuffles_and_drift_get_a_walk_order() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        // Standing, copy 0.3 m off: nothing.
        let p = w.plan(&S, &input(0, [0.0; 3], [0.0; 3], [0.3, 0.0, 0.0]), &mut b, true);
        assert!(p.go.is_none() && p.speed.is_none(), "{p:?}");
        // 2 m off: walk there; 4 m off: run there.
        let p = w.plan(&S, &input(10, [0.0; 3], [0.0; 3], [2.0, 0.0, 0.0]), &mut b, true);
        assert!(p.go.is_some() && p.speed == Some(S.walk_mps), "{p:?}");
        let mut w2 = Walker::default();
        let p = w2.plan(&S, &input(10, [0.0; 3], [0.0; 3], [4.0, 0.0, 0.0]), &mut b, true);
        assert!(p.go.is_some() && p.speed == Some(S.run_mps), "{p:?}");
        // The same stand point: no new order while the copy walks there.
        let p = w.plan(&S, &input(30, [0.0; 3], [0.0; 3], [1.5, 0.0, 0.0]), &mut b, true);
        assert!(p.go.is_none() && p.speed == Some(S.walk_mps), "{p:?}");
        // They step 1 m aside: a new order.
        assert!(w.plan(&S, &input(40, [0.0, 1.0, 0.0], [0.0; 3], [1.0, 0.0, 0.0]), &mut b, true).go.is_some());
    }

    #[test]
    fn snaps_only_far_off_after_a_jump_or_without_progress() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        let vel = [0.0, 1.5, 0.0];
        let p = w.plan(&S, &input(0, [0.0, 5.9, 0.0], vel, [0.0; 3]), &mut b, true);
        assert!(p.snap.is_none() && p.go.is_some(), "5.9 m: walked, not put there");
        let p = w.plan(&S, &input(1, [0.0, 6.1, 0.0], vel, [0.0; 3]), &mut b, true);
        assert_eq!(p.snap, Some(Snap::Far));
        assert!(p.go.is_none() && p.speed.is_none());
        let mut i = input(2, [0.0; 3], vel, [0.0; 3]);
        i.snapped = true;
        assert_eq!(w.plan(&S, &i, &mut b, true).snap, Some(Snap::Jumped));
        // After a snap: a fresh order on the next frame past the floor.
        let p = w.plan(&S, &input(10, [0.0; 3], vel, [0.0; 3]), &mut b, true);
        assert!(p.go.is_some(), "{p:?}");
    }

    #[test]
    fn a_copy_that_does_not_move_is_put_there_after_stuck_frames() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        // Standing 3 m off: walk order at frame 0; the copy never moves.
        let here = [3.0, 0.0, 0.0];
        assert!(w.plan(&S, &input(0, [0.0; 3], [0.0; 3], here), &mut b, true).go.is_some());
        let mut snapped_at = None;
        for f in 1..200u64 {
            if w.plan(&S, &input(f, [0.0; 3], [0.0; 3], here), &mut b, true).snap == Some(Snap::Stuck) {
                snapped_at = Some(f);
                break;
            }
        }
        // The order gets stuck_frames to start the copy, then stuck_frames without progress.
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
        // Traffic may take 3 of 4, friends the last one.
        assert!((0..3).all(|_| b.take(7, cap, false)));
        assert!(!b.take(7, cap, false));
        assert!(b.take(7, cap, true));
        assert!(!b.take(7, cap, true));
        // A new frame: all free again.
        assert!(b.take(8, cap, false));
        // A cap of 1: traffic still gets one.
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
    fn forget_makes_the_next_frame_order_again() {
        let mut w = Walker::default();
        let mut b = Budget::default();
        let vel = [0.0, 1.5, 0.0];
        assert!(w.plan(&S, &input(0, [0.0; 3], vel, [0.0; 3]), &mut b, true).go.is_some());
        assert!(w.has_order());
        w.forget();
        assert!(!w.has_order());
        assert!(w.plan(&S, &input(8, [0.0, 0.2, 0.0], vel, [0.0, 0.2, 0.0]), &mut b, true).go.is_some());
    }

    #[test]
    fn settings_are_clamped_and_ordered() {
        assert_eq!(Settings::default().clamped(), Settings::DEFAULT);
        let bad = Settings {
            lead_ms: 99_999,
            renew_m: f32::NAN,
            min_frames: 0,
            snap_m: 0.5,
            orders_per_frame: 0,
            walk_mps: 2.5,
            run_mps: 2.0,
            sprint_mps: f32::INFINITY,
            ..S
        }
        .clamped();
        assert_eq!((bad.lead_ms, bad.renew_m, bad.min_frames, bad.snap_m, bad.orders_per_frame), (1000, S.renew_m, 1, 2.0, 1));
        assert!(bad.walk_mps < bad.run_mps && bad.run_mps < bad.sprint_mps, "{bad:?}");
    }

    #[test]
    fn stats_make_one_line_per_period() {
        let mut st = Stats::default();
        assert_eq!(st.line("friends", 5.0), None);
        st.note(&Plan { go: Some(Go { target: [0.0; 3], heading_deg: 0.0 }), ..Plan::default() });
        st.note(&Plan { turn: Some(0.0), ..Plan::default() });
        st.note(&Plan { deferred: true, ..Plan::default() });
        st.note(&Plan { snap: Some(Snap::Far), err_m: 6.4, ..Plan::default() });
        st.blend(0.4, true);
        st.blend(2.6, true);
        st.copies = 2;
        let line = st.line("friends", 2.0).expect("line");
        assert!(line.starts_with("walk: friends: up to 2 copies, 1.0 orders/s (go-straight 0.5, turn 0.5), 1 held back"), "{line}");
        assert!(line.contains("1 snaps (too far 1, no progress 0, jumped 0, up to 6.4 m)"), "{line}");
        assert!(line.ends_with("blend 0.40-2.60 (game's map)"), "{line}");
        st.blend(1.0, false);
        assert!(st.line("traffic", 1.0).is_some_and(|l| l.ends_with("(game's map, ours when it was not sane)")));
    }
}
