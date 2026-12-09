// SPDX-License-Identifier: GPL-3.0-or-later
//! FreeCam flight model: turns stick, trigger and key input into smooth camera motion.
//!
//! Pure maths, no game access, so it can be tested. `hook.rs` gathers the input each game tick,
//! calls [`FlightState::step`], and moves the camera (or, in No-Clip, the player) by the result.
//!
//! Controls:
//! - Controller: left stick moves, right stick looks, RT rises, LT sinks, hold L3 to go fast,
//!   hold R3 to go slow.
//! - Keyboard and mouse: WASD moves, mouse looks, E rises, Q sinks, Shift fast, Ctrl slow (keys
//!   can be changed in FreeCam Keys).

/// Input for one tick. Axes are `-1.0..=1.0` after the dead zone.
#[derive(Clone, Copy, Debug, Default)]
pub struct FlightInput {
    /// Forward (+) / back (-).
    pub forward: f32,
    /// Right (+) / left (-).
    pub right: f32,
    /// Up (+) / down (-), straight up in the world.
    pub up: f32,
    /// Right-stick look: right (+) / left (-).
    pub look_x: f32,
    /// Right-stick look: up (+) / down (-).
    pub look_y: f32,
    pub fast: bool,
    pub slow: bool,
}

/// Speed at the default speed setting, in metres a second.
pub const BASE_SPEED: f32 = 10.0;
pub const FAST_MULT: f32 = 5.0;
pub const SLOW_MULT: f32 = 0.2;
/// How quickly speed follows the sticks (per second); higher is snappier.
const ACCEL: f32 = 9.0;
/// Full right-stick turn rate, radians a second.
const LOOK_RATE: f32 = 2.4;
/// Highest and lowest the camera can look (radians from level).
pub const PITCH_LIMIT: f32 = 1.45;

/// Base per-tick Grapple FreeCam distance on foot and inside a vehicle at `1.0x` Fly Speed.
pub const GRAPPLE_FOOT_STEP: f32 = 0.85;
pub const GRAPPLE_VEH_STEP: f32 = 1.15;
pub const GRAPPLE_FAST_MULT: f32 = 2.5;
pub const GRAPPLE_SLOW_MULT: f32 = 0.25;
pub const GRAPPLE_BASE_VEL: f32 = 26.0;

/// Computes per-tick `(delta_pos, velocity)` for Grapple FreeCam along camera forward `cf`.
///
/// - When `noclip` is `true`, moves strictly along `cf` (no upward bias) and returns zero
///   velocity so the player hovers cleanly in place on release without falling through floors.
/// - When `noclip` is `false`, applies slight anti-gravity lift and forward glide velocity.
pub fn compute_grapple_step(
    cf: [f32; 3],
    speed_setting: f32,
    fast: bool,
    slow: bool,
    in_vehicle: bool,
    noclip: bool,
) -> ([f32; 3], [f32; 3]) {
    let mut mult = if speed_setting.is_finite() {
        speed_setting.clamp(0.25, 5.0)
    } else {
        1.0
    };
    if fast {
        mult *= GRAPPLE_FAST_MULT;
    }
    if slow {
        mult *= GRAPPLE_SLOW_MULT;
    }
    let base_step = if in_vehicle { GRAPPLE_VEH_STEP } else { GRAPPLE_FOOT_STEP };
    let step = base_step * mult;
    let max_axis = 18.0;
    if noclip {
        let delta = [
            (cf[0] * step).clamp(-max_axis, max_axis),
            (cf[1] * step).clamp(-max_axis, max_axis),
            (cf[2] * step).clamp(-max_axis, max_axis),
        ];
        (delta, [0.0, 0.0, 0.0])
    } else {
        let lift = 0.18 * mult.min(1.5);
        let delta = [
            (cf[0] * step).clamp(-max_axis, max_axis),
            (cf[1] * step).clamp(-max_axis, max_axis),
            (cf[2] * step + lift).clamp(-max_axis, max_axis),
        ];
        let vel_scale = GRAPPLE_BASE_VEL * mult.clamp(0.25, 4.0);
        let vel = [
            cf[0] * vel_scale,
            cf[1] * vel_scale,
            (cf[2] * vel_scale + 5.5).clamp(-45.0, 65.0),
        ];
        (delta, vel)
    }
}

/// Carried between ticks: the current velocity, so starts and stops ease in and out.
#[derive(Clone, Copy, Debug, Default)]
pub struct FlightState {
    pub vel: [f32; 3],
}

impl FlightState {
    /// Advances by `dt` seconds. `right` and `fwd` are the camera's axes (forward may point up or
    /// down, so flying forward follows the view). `speed_setting` is the menu's speed (1.0 =
    /// default). Returns how far to move this tick.
    pub fn step(
        &mut self,
        input: &FlightInput,
        right: [f32; 3],
        fwd: [f32; 3],
        speed_setting: f32,
        dt: f32,
    ) -> [f32; 3] {
        let dt = dt.clamp(0.0, 0.1);
        let mut speed = BASE_SPEED * speed_setting.clamp(0.05, 20.0);
        if input.fast {
            speed *= FAST_MULT;
        }
        if input.slow {
            speed *= SLOW_MULT;
        }
        let (f, r, u) = (
            input.forward.clamp(-1.0, 1.0),
            input.right.clamp(-1.0, 1.0),
            input.up.clamp(-1.0, 1.0),
        );
        let mut want = [
            fwd[0] * f + right[0] * r,
            fwd[1] * f + right[1] * r,
            fwd[2] * f + right[2] * r + u,
        ];
        // Diagonal input isn't faster than straight input.
        let len = (want[0] * want[0] + want[1] * want[1] + want[2] * want[2]).sqrt();
        if len > 1.0 {
            for v in &mut want {
                *v /= len;
            }
        }
        let k = 1.0 - (-ACCEL * dt).exp();
        for i in 0..3 {
            self.vel[i] += (want[i] * speed - self.vel[i]) * k;
            if self.vel[i].abs() < 0.01 && want[i] == 0.0 {
                self.vel[i] = 0.0;
            }
        }
        [self.vel[0] * dt, self.vel[1] * dt, self.vel[2] * dt]
    }

    pub fn stop(&mut self) {
        self.vel = [0.0; 3];
    }
}

/// Right-stick look: the change in `(yaw, pitch)` over `dt` seconds. Small deflections turn
/// slowly for aiming shots; full deflection turns quickly. `sens` is the menu sensitivity.
pub fn stick_look(look_x: f32, look_y: f32, sens: f32, dt: f32) -> (f32, f32) {
    let curve = |v: f32| v.clamp(-1.0, 1.0).abs().powf(1.8).copysign(v);
    let rate = LOOK_RATE * sens.clamp(0.2, 3.0) * dt.clamp(0.0, 0.1);
    // Yaw grows to the left (counter-clockwise from above), so stick right turns negative.
    (-curve(look_x) * rate, curve(look_y) * rate)
}

/// Advances an unrestricted Photo Mode camera position by one tick using [`FlightState::step`].
///
/// Enforces no distance tether around the player, no height cap, and no collision clamp — only
/// finite sanity checks and a world-coordinate safety envelope (`±75,000 m`).
pub fn step_unrestricted_photo_cam(
    pos: [f32; 3],
    input: &FlightInput,
    right: [f32; 3],
    fwd: [f32; 3],
    speed_setting: f32,
    dt: f32,
    flight: &mut FlightState,
) -> [f32; 3] {
    if !pos.iter().all(|v| v.is_finite())
        || !right.iter().all(|v| v.is_finite())
        || !fwd.iter().all(|v| v.is_finite())
        || !dt.is_finite()
    {
        flight.stop();
        return pos;
    }
    let speed = if speed_setting.is_finite() {
        speed_setting
    } else {
        1.0
    };
    let d = flight.step(input, right, fwd, speed, dt);
    const MAX_WORLD_COORD: f32 = 75_000.0;
    [
        (pos[0] + d[0]).clamp(-MAX_WORLD_COORD, MAX_WORLD_COORD),
        (pos[1] + d[1]).clamp(-MAX_WORLD_COORD, MAX_WORLD_COORD),
        (pos[2] + d[2]).clamp(-MAX_WORLD_COORD, MAX_WORLD_COORD),
    ]
}

/// Adds a look change to `(yaw, pitch)`, wrapping yaw and stopping pitch short of straight up/down.
pub fn apply_look(yaw: f32, pitch: f32, d_yaw: f32, d_pitch: f32) -> (f32, f32) {
    use std::f32::consts::{PI, TAU};
    let mut y = yaw + d_yaw;
    if y > PI {
        y -= TAU;
    } else if y < -PI {
        y += TAU;
    }
    (y, (pitch + d_pitch).clamp(-PITCH_LIMIT, PITCH_LIMIT))
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: [f32; 3] = [1.0, 0.0, 0.0];
    const F: [f32; 3] = [0.0, 1.0, 0.0];

    fn run(st: &mut FlightState, input: &FlightInput, secs: f32) -> [f32; 3] {
        let mut total = [0.0; 3];
        let steps = (secs * 60.0) as usize;
        for _ in 0..steps {
            let d = st.step(input, R, F, 1.0, 1.0 / 60.0);
            for i in 0..3 {
                total[i] += d[i];
            }
        }
        total
    }

    #[test]
    fn full_forward_reaches_base_speed() {
        let mut st = FlightState::default();
        run(&mut st, &FlightInput { forward: 1.0, ..Default::default() }, 1.0);
        assert!((st.vel[1] - BASE_SPEED).abs() < 0.05, "{:?}", st.vel);
        assert!(st.vel[0].abs() < 1e-4 && st.vel[2].abs() < 1e-4);
    }

    #[test]
    fn eases_out_and_stops() {
        let mut st = FlightState::default();
        run(&mut st, &FlightInput { forward: 1.0, ..Default::default() }, 1.0);
        let coast = run(&mut st, &FlightInput::default(), 1.0);
        assert!(coast[1] > 0.3 && coast[1] < 2.0, "coasts a little: {coast:?}");
        assert_eq!(st.vel, [0.0; 3]);
    }

    #[test]
    fn fast_and_slow_scale_speed_and_diagonals_are_capped() {
        let mut st = FlightState::default();
        run(&mut st, &FlightInput { forward: 1.0, right: 1.0, fast: true, ..Default::default() }, 2.0);
        let v = (st.vel[0].powi(2) + st.vel[1].powi(2)).sqrt();
        assert!((v - BASE_SPEED * FAST_MULT).abs() < 0.2, "{v}");
        let mut st = FlightState::default();
        run(&mut st, &FlightInput { up: -1.0, slow: true, ..Default::default() }, 2.0);
        assert!((st.vel[2] + BASE_SPEED * SLOW_MULT).abs() < 0.05, "{:?}", st.vel);
    }

    #[test]
    fn stick_look_turns_right_and_clamps_pitch() {
        let (dy, dp) = stick_look(1.0, 0.0, 1.0, 0.1);
        assert!(dy < -0.2 && dp == 0.0, "{dy}");
        let (small, _) = stick_look(0.2, 0.0, 1.0, 0.1);
        assert!(small.abs() < dy.abs() * 0.1, "small deflection turns slowly");
        let (_, p) = apply_look(0.0, 1.4, 0.0, 1.0);
        assert_eq!(p, PITCH_LIMIT);
        let (y, _) = apply_look(3.1, 0.0, 0.2, 0.0);
        assert!(y < 0.0, "yaw wraps: {y}");
    }

    #[test]
    fn grapple_step_scales_speed_and_handles_noclip_mode() {
        // Default 1.0x on foot with No-Clip ON follows exact 3D aim with zero velocity.
        let (d_nc, v_nc) = compute_grapple_step([0.0, 0.0, -1.0], 1.0, false, false, false, true);
        assert!((d_nc[2] + GRAPPLE_FOOT_STEP).abs() < 1e-5, "{d_nc:?}");
        assert_eq!(v_nc, [0.0, 0.0, 0.0]);

        // Speed slider scales proportionally and Shift/Ctrl multiply by fast/slow factors.
        let (d_fast, _) = compute_grapple_step([0.0, 1.0, 0.0], 2.0, true, false, false, true);
        assert!((d_fast[1] - GRAPPLE_FOOT_STEP * 2.0 * GRAPPLE_FAST_MULT).abs() < 1e-4);
        let (d_slow, _) = compute_grapple_step([0.0, 1.0, 0.0], 1.0, false, true, true, true);
        assert!((d_slow[1] - GRAPPLE_VEH_STEP * GRAPPLE_SLOW_MULT).abs() < 1e-4);

        // No-Clip OFF preserves slight upward lift and forward velocity, without the old 1.2m cap.
        let (d_up, v_up) = compute_grapple_step([0.0, 0.0, 1.0], 4.0, false, false, false, false);
        assert!(d_up[2] > 3.0, "high-speed vertical grapple should not cap at 1.2: {d_up:?}");
        assert!(v_up[2] > 40.0, "{v_up:?}");
    }

    #[test]
    fn unrestricted_photo_cam_flies_past_tether_and_guards_non_finite() {
        let mut st = FlightState::default();
        let mut pos = [0.0f32, 0.0, 20.0];
        let fast_fwd = FlightInput {
            forward: 1.0,
            up: 0.5,
            fast: true,
            ..Default::default()
        };
        // Fly for 4 seconds at 1.0x fast (50 m/s): must travel well past the native ~15m sphere tether.
        for _ in 0..240 {
            pos = step_unrestricted_photo_cam(pos, &fast_fwd, R, F, 1.0, 1.0 / 60.0, &mut st);
        }
        assert!(pos[1] > 120.0, "expected unrestricted flight > 120m, got {pos:?}");
        assert!(pos[2] > 70.0, "expected unrestricted elevation > 70m, got {pos:?}");

        // Release controls -> eases smoothly to rest with zero velocity.
        let idle = FlightInput::default();
        for _ in 0..120 {
            pos = step_unrestricted_photo_cam(pos, &idle, R, F, 1.0, 1.0 / 60.0, &mut st);
        }
        assert_eq!(st.vel, [0.0; 3]);

        // Non-finite inputs return original position cleanly and stop velocity.
        let bad = step_unrestricted_photo_cam(pos, &fast_fwd, [f32::NAN, 0.0, 0.0], F, 1.0, 1.0 / 60.0, &mut st);
        assert_eq!(bad, pos);
        assert_eq!(st.vel, [0.0; 3]);
    }
}
