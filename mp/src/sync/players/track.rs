// SPDX-License-Identifier: GPL-3.0-or-later
//! Send-rate cadence and per-remote-player packet ordering + interpolation tracks.
//!
//! Pure Rust logic with zero game-memory dependencies so send cadence, seq/timestamp
//! ordering, drop-old, Hermite interpolation (~100 ms behind), bounded extrapolation,
//! jump/teleport detection, and takeoff edge capture are exhaustively unit-tested headlessly.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use gottwoapples_game::ped::{
    INFERRED_JUMP_MIN_VZ_MPS, LocalPedState, PedDiscreteState, RemotePedTarget, TakeoffEvent,
    TakeoffKind, WirePlayerState, correction_threshold_m, dist_3d, heading_delta_deg, hermite,
    lerp_heading_deg,
};
use gottwoapples_mp_proto::{
    DEFAULT_PLAYER_TICK_HZ, PlayerDiscreteState, PlayerState, pflag, seq_newer,
};

/// Minimum interpolation playback delay behind estimated sender time (ms).
pub const MIN_INTERP_DELAY_MS: f64 = 100.0;
/// Maximum interpolation playback delay under heavy jitter (ms).
pub const MAX_INTERP_DELAY_MS: f64 = 300.0;
/// Maximum extrapolation window past the newest received state (ms).
pub const MAX_EXTRAPOLATE_MS: f64 = 250.0;
/// Maximum buffered states retained per remote player (~1.06 s at 30 Hz).
pub const TRACK_HISTORY: usize = 32;
/// Maximum segment gap (ms) for cubic Hermite curving; wider gaps use linear interpolation.
const CURVE_MAX_GAP_MS: f64 = 1000.0;
/// Idle heartbeat interval (5 Hz = 200 ms) when local player state has not changed.
pub const IDLE_SEND_INTERVAL: Duration = Duration::from_millis(200);
/// Default active send interval (30 Hz ≈ 33.33 ms).
pub const DEFAULT_ACTIVE_SEND_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 30);

/// Converts `gottwoapples_game::ped::PedDiscreteState` 1:1 into wire [`PlayerDiscreteState`].
#[inline]
pub fn ped_to_proto_discrete(s: PedDiscreteState) -> PlayerDiscreteState {
    PlayerDiscreteState::from_u16(s.as_u16()).unwrap_or(PlayerDiscreteState::Idle)
}

/// Converts wire [`PlayerDiscreteState`] 1:1 into `gottwoapples_game::ped::PedDiscreteState`.
#[inline]
pub fn proto_to_ped_discrete(s: PlayerDiscreteState) -> PedDiscreteState {
    PedDiscreteState::from_u16(s as u16).unwrap_or(PedDiscreteState::Idle)
}

/// Converts `gottwoapples_game::ped::WirePlayerState` into `gottwoapples_mp_proto::PlayerState`.
#[inline]
pub fn wire_to_proto(w: &WirePlayerState) -> PlayerState {
    PlayerState {
        pos: w.pos,
        vel: w.vel,
        heading_deg: w.heading_deg,
        move_blend_ratio: w.move_blend_ratio,
        model_hash: w.model_hash,
        weapon_hash: w.weapon_hash,
        flags: w.flags,
        vehicle_net_id: w.vehicle_net_id,
        seat: w.seat,
        state_id: ped_to_proto_discrete(w.state_id),
        aim_target: w.aim_target,
    }
}

/// Converts `gottwoapples_mp_proto::PlayerState` into `gottwoapples_game::ped::WirePlayerState`.
#[inline]
pub fn proto_to_wire(p: &PlayerState) -> WirePlayerState {
    WirePlayerState {
        pos: p.pos,
        vel: p.vel,
        heading_deg: p.heading_deg,
        move_blend_ratio: p.move_blend_ratio,
        model_hash: p.model_hash,
        weapon_hash: p.weapon_hash,
        flags: p.flags,
        vehicle_net_id: p.vehicle_net_id,
        seat: p.seat,
        state_id: proto_to_ped_discrete(p.state_id),
        aim_target: p.aim_target,
    }
}

/// Builds the outbound wire [`PlayerState`] from a live [`LocalPedState`] and the shared
/// `world.local_vehicle` assignment `(vehicle_net_id, seat)` written by the vehicle module.
///
/// Vehicle handling rules:
/// - If `world_local_vehicle` is `Some((net_id, seat))` with `net_id != 0`, stamps
///   `IN_VEHICLE` (clearing `ON_FOOT`), `vehicle_net_id = net_id`, and `seat`.
/// - Else if `!local.on_foot` (local ped is in a vehicle, but the vehicle module has not
///   assigned a `vehicle_net_id` yet), sends on-foot-less "in vehicle, unknown" flags
///   (`IN_VEHICLE` set, `ON_FOOT` cleared, `vehicle_net_id = 0`, `seat = local.seat`).
/// - Else (on foot), stamps `ON_FOOT` (clearing `IN_VEHICLE`) with `vehicle_net_id = 0, seat = 0`.
pub fn build_outbound_player_state(
    local: &LocalPedState,
    world_local_vehicle: Option<(u32, u8)>,
) -> PlayerState {
    let mut state = match world_local_vehicle.filter(|&(net_id, _)| net_id != 0) {
        Some((net_id, seat)) => {
            let mut p = wire_to_proto(&local.to_wire_state(net_id));
            p.flags = (p.flags & !pflag::ON_FOOT) | pflag::IN_VEHICLE;
            p.vehicle_net_id = net_id;
            p.seat = seat;
            if !matches!(
                p.state_id,
                PlayerDiscreteState::Dead
                    | PlayerDiscreteState::Ragdoll
                    | PlayerDiscreteState::EnteringVehicle
                    | PlayerDiscreteState::ExitingVehicle
            ) {
                p.state_id = PlayerDiscreteState::InVehicle;
            }
            p
        }
        None if !local.on_foot => {
            let mut p = wire_to_proto(&local.to_wire_state(0));
            p.flags = (p.flags & !pflag::ON_FOOT) | pflag::IN_VEHICLE;
            p.vehicle_net_id = 0;
            p.seat = local.seat;
            if !matches!(
                p.state_id,
                PlayerDiscreteState::Dead
                    | PlayerDiscreteState::Ragdoll
                    | PlayerDiscreteState::EnteringVehicle
                    | PlayerDiscreteState::ExitingVehicle
            ) {
                p.state_id = PlayerDiscreteState::InVehicle;
            }
            p
        }
        None => {
            let mut p = wire_to_proto(&local.to_wire_state(0));
            p.flags = (p.flags & !pflag::IN_VEHICLE) | pflag::ON_FOOT;
            p.vehicle_net_id = 0;
            p.seat = 0;
            p
        }
    };

    // Guard non-finite readings before wire serialization.
    if !state.heading_deg.is_finite() {
        state.heading_deg = 0.0;
    } else {
        state.heading_deg = state.heading_deg.rem_euclid(360.0);
    }
    if !state.move_blend_ratio.is_finite() {
        state.move_blend_ratio = 0.0;
    } else {
        state.move_blend_ratio = state
            .move_blend_ratio
            .clamp(0.0, gottwoapples_mp_proto::MAX_MOVE_BLEND_RATIO);
    }
    state
}

// ---------------------------------------------------------------------------
// Outbound send-rate controller (30 Hz on change, >= 5 Hz when idle)
// ---------------------------------------------------------------------------

/// Controls local [`PlayerState`] transmit cadence: up to `player_tick_hz` (default 30 Hz)
/// whenever state changes meaningfully, and at least 5 Hz (`200 ms`) when idle.
#[derive(Clone, Debug)]
pub struct SendCadence {
    active_interval: Duration,
    idle_interval: Duration,
    last_sent_at: Option<Instant>,
    last_sent_state: Option<PlayerState>,
}

impl Default for SendCadence {
    fn default() -> Self {
        Self::new(DEFAULT_PLAYER_TICK_HZ)
    }
}

impl SendCadence {
    /// Creates a cadence controller for `player_tick_hz` (clamped to `1..=60`, default `30`).
    pub fn new(player_tick_hz: u8) -> Self {
        let hz = if player_tick_hz == 0 {
            u64::from(DEFAULT_PLAYER_TICK_HZ)
        } else {
            u64::from(player_tick_hz.clamp(1, 60))
        };
        let active_interval = Duration::from_nanos(1_000_000_000 / hz);
        Self {
            active_interval,
            idle_interval: IDLE_SEND_INTERVAL.max(active_interval),
            last_sent_at: None,
            last_sent_state: None,
        }
    }

    /// Resets cadence state on session start / end.
    pub fn reset(&mut self, player_tick_hz: u8) {
        *self = Self::new(player_tick_hz);
    }

    #[inline]
    pub const fn active_interval(&self) -> Duration {
        self.active_interval
    }

    #[inline]
    pub const fn idle_interval(&self) -> Duration {
        self.idle_interval
    }

    /// Returns `true` if `candidate` should be sent at `now` (does not advance internal state
    /// until [`Self::mark_sent`] is called).
    ///
    /// Jump / climb / vault rising edges bypass the 30 Hz interval once so the exact
    /// take-off pose and discrete state are transmitted immediately without dropping
    /// short pulses between 30 Hz ticks.
    pub fn should_send(&self, now: Instant, candidate: &PlayerState) -> bool {
        let (Some(last_at), Some(last_state)) = (self.last_sent_at, self.last_sent_state.as_ref())
        else {
            return true;
        };
        let elapsed = now.saturating_duration_since(last_at);
        if elapsed >= self.idle_interval {
            return true;
        }
        if is_takeoff_rising_edge(last_state, candidate) {
            return true;
        }
        // Teleport rising edge: send immediately so peers see the jump before the post-jump pose keyframe.
        if is_local_teleport_jump(last_state.pos, candidate.pos, candidate.vel) {
            return true;
        }
        elapsed >= self.active_interval && player_state_changed(last_state, candidate)
    }

    /// Records that `state` was transmitted at `now`.
    pub fn mark_sent(&mut self, now: Instant, state: PlayerState) {
        self.last_sent_at = Some(now);
        self.last_sent_state = Some(state);
    }
}

/// Returns `true` when `next` represents a rising-edge on-foot jump, climb, or vault takeoff
/// relative to `prev`.
#[inline]
pub fn is_takeoff_rising_edge(prev: &PlayerState, next: &PlayerState) -> bool {
    detect_raw_takeoff(prev, next, 0.0).is_some()
}

/// Returns `true` when `next` differs meaningfully from `prev` (position, velocity, heading,
/// gait/MBR, flags, discrete state, vehicle/seat, weapon, model, or aim target).
pub fn player_state_changed(prev: &PlayerState, next: &PlayerState) -> bool {
    if prev.flags != next.flags
        || prev.state_id != next.state_id
        || prev.vehicle_net_id != next.vehicle_net_id
        || prev.seat != next.seat
        || prev.weapon_hash != next.weapon_hash
        || prev.model_hash != next.model_hash
    {
        return true;
    }
    if dist_3d(prev.pos, next.pos) > 0.01 {
        return true;
    }
    if dist_3d(prev.vel, next.vel) > 0.05 {
        return true;
    }
    if heading_delta_deg(prev.heading_deg, next.heading_deg).abs() > 0.5 {
        return true;
    }
    if (prev.move_blend_ratio - next.move_blend_ratio).abs() > 0.05 {
        return true;
    }
    match (prev.aim_target, next.aim_target) {
        (None, None) => false,
        (Some(a), Some(b)) => dist_3d(a, b) > 0.1,
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Inbound packet ordering + ~100 ms Hermite interpolation track
// ---------------------------------------------------------------------------

/// Result of pushing one decoded inbound `PlayerState` into [`PlayerTrack`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    /// Accepted in order and appended to the interpolation history.
    Added,
    /// Accepted, but a large teleport/jump discontinuity reset the history (`snapped = true`).
    Jumped,
    /// Dropped because `seq` was duplicate/older or `timestamp_ms` went backward.
    DroppedOld,
}

/// One interpolated (or bounded-extrapolated) sample ready to drive a remote player copy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SampledPlayerState {
    pub state: PlayerState,
    /// `true` on the first sample or right after a large teleport discontinuity.
    pub snapped: bool,
    /// `true` when sampling past the newest buffered packet.
    pub extrapolating: bool,
    /// Estimated sender playback timestamp (ms).
    pub at_ms: f64,
    /// Age of the newest packet at sample time (seconds).
    pub state_age_s: f32,
    /// Optional one-shot jump/climb/vault takeoff event captured at push time.
    pub takeoff: Option<TakeoffEvent>,
}

impl SampledPlayerState {
    /// Builds a [`RemotePedTarget`] consumable by `gottwoapples_game::ped`.
    pub fn to_remote_target(&self) -> RemotePedTarget {
        let wire = proto_to_wire(&self.state);
        let mut target = RemotePedTarget::from_wire_state(&wire, self.at_ms);
        target.snapped = self.snapped;
        target.state_age_s = self.state_age_s;
        target.takeoff = self.takeoff;
        target
    }
}

/// Ordered state buffer and ~100 ms Hermite interpolator for one remote player.
#[derive(Clone, Debug)]
pub struct PlayerTrack {
    last_seq: Option<u16>,
    last_raw_ts_ms: u32,
    last_unwrapped_ts_ms: f64,
    hist: VecDeque<(f64, PlayerState)>,
    interval_ms: f64,
    late_ms: f64,
    /// Estimated `local_ms - sender_unwrapped_ts_ms` anchoring sender timestamps onto our clock.
    peer_clock_offset_ms: Option<f64>,
    snap: bool,
    last_target_ms: Option<f64>,
    last_rx_at: Option<Instant>,
    /// Recent jump/climb/vault rising-edge takeoffs captured from raw packets so short
    /// 1-packet jumps and back-to-back parkour moves (e.g. jump -> climb) are never skipped.
    takeoffs: VecDeque<TakeoffEvent>,
}

/// Maximum buffered takeoff events retained per remote track.
const TAKEOFF_HISTORY: usize = 8;
/// Window (ms) a captured takeoff remains visible after playback reaches it.
const TAKEOFF_EXPIRE_MS: f64 = 500.0;

impl Default for PlayerTrack {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerTrack {
    pub fn new() -> Self {
        Self {
            last_seq: None,
            last_raw_ts_ms: 0,
            last_unwrapped_ts_ms: 0.0,
            hist: VecDeque::with_capacity(TRACK_HISTORY),
            interval_ms: 1000.0 / f64::from(DEFAULT_PLAYER_TICK_HZ),
            late_ms: 0.0,
            peer_clock_offset_ms: None,
            snap: true,
            last_target_ms: None,
            last_rx_at: None,
            takeoffs: VecDeque::with_capacity(TAKEOFF_HISTORY),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.hist.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.hist.len()
    }

    #[inline]
    pub fn last_seq(&self) -> Option<u16> {
        self.last_seq
    }

    #[inline]
    pub fn last_rx_at(&self) -> Option<Instant> {
        self.last_rx_at
    }

    /// Returns `(last_raw_ts_ms, last_unwrapped_ts_ms)` once at least one packet has been pushed,
    /// allowing [`super::pose::PoseTrack`] to anchor its unwrapped timeline onto the exact same
    /// sender clock.
    #[inline]
    pub fn timestamp_anchor(&self) -> Option<(u32, f64)> {
        self.last_seq
            .map(|_| (self.last_raw_ts_ms, self.last_unwrapped_ts_ms))
    }

    /// Returns the newest accepted [`PlayerState`], if any.
    #[inline]
    pub fn latest(&self) -> Option<&PlayerState> {
        self.hist.back().map(|(_, s)| s)
    }

    /// Returns the unwrapped sender timestamp (ms) of the newest accepted [`PlayerState`], if any.
    #[inline]
    pub fn latest_unwrapped_ts_ms(&self) -> Option<f64> {
        self.hist.back().map(|(ts, _)| *ts)
    }

    /// Current adaptive playback delay behind estimated sender time (ms), clamped to
    /// `[MIN_INTERP_DELAY_MS, MAX_INTERP_DELAY_MS]` (`100..=300 ms`).
    #[inline]
    pub fn delay_ms(&self) -> f64 {
        (2.0 * self.interval_ms)
            .max(self.interval_ms + 2.0 * self.late_ms)
            .clamp(MIN_INTERP_DELAY_MS, MAX_INTERP_DELAY_MS)
    }

    /// Pushes one decoded `PlayerState` packet with its wire `seq` and `timestamp_ms`, stamped
    /// with our local monotonic receive time (`local_now_ms`, `rx_at`).
    ///
    /// Drops duplicate, out-of-order (`!seq_newer`), or backward-timestamp packets.
    pub fn push(
        &mut self,
        seq: u16,
        raw_ts_ms: u32,
        state: PlayerState,
        local_now_ms: f64,
        rx_at: Instant,
    ) -> PushOutcome {
        if !state.is_valid() {
            return PushOutcome::DroppedOld;
        }

        let ts_ms = match self.last_seq {
            None => f64::from(raw_ts_ms),
            Some(prev_seq) => {
                if !seq_newer(seq, prev_seq) {
                    return PushOutcome::DroppedOld;
                }
                let Some(unwrapped) =
                    unwrap_u32_ms(self.last_raw_ts_ms, self.last_unwrapped_ts_ms, raw_ts_ms)
                else {
                    return PushOutcome::DroppedOld;
                };
                unwrapped
            }
        };

        let mut outcome = PushOutcome::Added;
        if let Some((prev_ms, prev_state)) = self.hist.back().copied() {
            let gap = ts_ms - prev_ms;
            let dt_s = (gap / 1000.0) as f32;
            if is_position_jump(&prev_state, &state, dt_s) {
                self.hist.clear();
                self.takeoffs.clear();
                self.snap = true;
                self.last_target_ms = None;
                outcome = PushOutcome::Jumped;
            } else {
                // Detect one-shot jump / climb / vault rising edges at raw packet granularity.
                if let Some(ev) = detect_raw_takeoff(&prev_state, &state, ts_ms) {
                    if self.takeoffs.len() == TAKEOFF_HISTORY {
                        self.takeoffs.pop_front();
                    }
                    self.takeoffs.push_back(ev);
                }
                if gap > 0.0 && gap < 500.0 {
                    self.interval_ms += (gap - self.interval_ms) * 0.1;
                }
            }
        }

        // Anchor / gently track the per-peer clock offset (`local_now_ms - ts_ms`).
        let sample_offset = local_now_ms - ts_ms;
        match self.peer_clock_offset_ms {
            None => {
                self.peer_clock_offset_ms = Some(sample_offset);
            }
            Some(ref mut offset) => {
                let late = sample_offset - *offset;
                if late < 0.0 {
                    // Faster packet arrived (less network delay than baseline): pull baseline down.
                    *offset += late * 0.5;
                } else {
                    let clamped_late = late.clamp(0.0, 500.0);
                    let k = if clamped_late > self.late_ms { 0.25 } else { 0.02 };
                    self.late_ms += (clamped_late - self.late_ms) * k;
                    // Slowly follow clock skew so drift never accumulates over long sessions.
                    *offset += late.min(50.0) * 0.005;
                }
            }
        }

        self.last_seq = Some(seq);
        self.last_raw_ts_ms = raw_ts_ms;
        self.last_unwrapped_ts_ms = ts_ms;
        self.last_rx_at = Some(rx_at);

        if self.hist.len() == TRACK_HISTORY {
            self.hist.pop_front();
        }
        self.hist.push_back((ts_ms, state));
        outcome
    }

    /// Samples the track at local monotonic time `local_now_ms`, playing back `delay_ms()`
    /// (~100 ms) behind estimated sender time with cubic Hermite position/velocity curves
    /// and bounded extrapolation.
    pub fn sample(&mut self, local_now_ms: f64) -> Option<SampledPlayerState> {
        let offset = self.peer_clock_offset_ms?;
        let sender_now_ms = local_now_ms - offset;
        let mut target_ms = sender_now_ms - self.delay_ms();

        // Guard against tiny backward playback steps when jitter/offset adjusts.
        if let Some(prev) = self.last_target_ms
            && target_ms < prev
            && prev - target_ms < 500.0
        {
            target_ms = prev;
        }
        self.last_target_ms = Some(target_ms);

        let (first_ms, first) = *self.hist.front()?;
        let (last_ms, last) = *self.hist.back()?;
        let snapped = std::mem::take(&mut self.snap);
        let age_s = ((sender_now_ms - last_ms).max(0.0) / 1000.0) as f32;

        // Prune expired takeoffs once playback has moved well past them.
        while let Some(front) = self.takeoffs.front() {
            if target_ms - front.timestamp_ms > TAKEOFF_EXPIRE_MS {
                self.takeoffs.pop_front();
            } else {
                break;
            }
        }

        // Expose the newest captured takeoff synchronized with the discrete-state
        // boundary (`near_ms`) so `takeoff` and interpolated `state_id` flip on the
        // exact same frame and never double-fire.
        let takeoff_at = |near_ms: f64| -> Option<TakeoffEvent> {
            self.takeoffs
                .iter()
                .rev()
                .find(|ev| {
                    ev.timestamp_ms <= near_ms && target_ms - ev.timestamp_ms <= TAKEOFF_EXPIRE_MS
                })
                .copied()
        };

        if self.hist.len() == 1 || target_ms <= first_ms {
            let takeoff = takeoff_at(first_ms);
            return Some(SampledPlayerState {
                state: first,
                snapped,
                extrapolating: false,
                at_ms: target_ms,
                state_age_s: age_s,
                takeoff,
            });
        }

        for i in (1..self.hist.len()).rev() {
            let (ta, a) = self.hist[i - 1];
            let (tb, b) = self.hist[i];
            if target_ms < ta || target_ms > tb {
                continue;
            }
            let gap = tb - ta;
            let t = ((target_ms - ta) / gap.max(1e-3)).clamp(0.0, 1.0) as f32;
            let dt_s = (gap / 1000.0) as f32;
            let vehicle_switch =
                a.in_vehicle() != b.in_vehicle() || a.vehicle_net_id != b.vehicle_net_id;

            let (pos, vel) = if vehicle_switch || gap > CURVE_MAX_GAP_MS || dt_s < 1e-3 {
                let pos = core::array::from_fn(|k| a.pos[k] + (b.pos[k] - a.pos[k]) * t);
                let vel = if vehicle_switch {
                    if t < 0.5 { a.vel } else { b.vel }
                } else {
                    core::array::from_fn(|k| (b.pos[k] - a.pos[k]) / dt_s.max(1e-3))
                };
                (pos, vel)
            } else {
                // Guard against noisy velocity tangents that disagree with chord motion.
                let chord = core::array::from_fn(|k| (b.pos[k] - a.pos[k]) / dt_s);
                let chord_len = vec3_len(chord);
                let tol = 2.0 + 0.5 * chord_len;
                let tangent = |v: [f32; 3]| {
                    if dist_3d(v, chord) <= tol { v } else { chord }
                };
                hermite(a.pos, tangent(a.vel), b.pos, tangent(b.vel), dt_s, t)
            };

            let (near_ms, near) = if t < 0.5 { (ta, a) } else { (tb, b) };
            let takeoff = takeoff_at(near_ms);
            let heading_deg = lerp_heading_deg(a.heading_deg, b.heading_deg, t);
            let move_blend_ratio =
                a.move_blend_ratio + (b.move_blend_ratio - a.move_blend_ratio) * t;
            let state = PlayerState {
                pos,
                vel,
                heading_deg,
                move_blend_ratio,
                ..near
            };
            return Some(SampledPlayerState {
                state,
                snapped,
                extrapolating: false,
                at_ms: target_ms,
                state_age_s: age_s,
                takeoff,
            });
        }

        // Past the newest sample: extrapolate along velocity up to `MAX_EXTRAPOLATE_MS`, then hold.
        let takeoff = takeoff_at(last_ms);
        let ahead_ms = (target_ms - last_ms).max(0.0);
        let (pos, vel, mbr) = if ahead_ms <= MAX_EXTRAPOLATE_MS {
            let s = (ahead_ms / 1000.0) as f32;
            (
                core::array::from_fn(|k| last.pos[k] + last.vel[k] * s),
                last.vel,
                last.move_blend_ratio,
            )
        } else {
            let s = (MAX_EXTRAPOLATE_MS / 1000.0) as f32;
            (
                core::array::from_fn(|k| last.pos[k] + last.vel[k] * s),
                [0.0; 3],
                0.0,
            )
        };
        Some(SampledPlayerState {
            state: PlayerState {
                pos,
                vel,
                move_blend_ratio: mbr,
                ..last
            },
            snapped,
            extrapolating: true,
            at_ms: target_ms,
            state_age_s: age_s,
            takeoff,
        })
    }
}

#[inline]
fn vec3_len(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// Unwraps a 32-bit monotonic millisecond timestamp. Returns `None` if `raw` went backwards.
fn unwrap_u32_ms(prev_raw: u32, prev_unwrapped: f64, raw: u32) -> Option<f64> {
    let diff = raw.wrapping_sub(prev_raw) as i32;
    if diff < 0 {
        None
    } else if diff == 0 {
        // Two packets within the same millisecond with strictly newer `seq`: advance slightly
        // so consecutive Hermite segments keep positive `dt`.
        Some(prev_unwrapped + 0.5)
    } else {
        Some(prev_unwrapped + f64::from(diff))
    }
}

#[inline]
fn is_air_or_parkour(s: &PlayerState) -> bool {
    s.has_flag(pflag::IN_AIR)
        || matches!(
            s.state_id,
            PlayerDiscreteState::Jumping
                | PlayerDiscreteState::Climbing
                | PlayerDiscreteState::Vaulting
                | PlayerDiscreteState::Falling
        )
}

/// Returns `true` when a single-tick local position delta exceeds the on-foot snap threshold
/// (`max(4.5 m, speed * 0.3 s)`), indicating a teleport (`/tp`, waypoint, or big warp).
#[inline]
pub fn is_local_teleport_jump(prev_pos: [f32; 3], next_pos: [f32; 3], vel: [f32; 3]) -> bool {
    let thresh = correction_threshold_m(vec3_len(vel));
    dist_3d(prev_pos, next_pos) > thresh
}

/// Returns `true` if the transition from `a` to `b` over `dt_s` cannot be explained by velocity
/// (e.g. teleport / respawn / map jump) and should reset interpolation history.
///
/// Jump, climb, vault, and airborne segments receive a wider floor so take-offs, ledge
/// root motion, and normal air arcs are never misclassified as teleport discontinuities.
pub fn is_position_jump(a: &PlayerState, b: &PlayerState, dt_s: f32) -> bool {
    let dt = dt_s.max(0.0);
    let avg_speed = ((vec3_len(a.vel) + vec3_len(b.vel)) * 0.5).min(150.0);
    let limit = if is_air_or_parkour(a) || is_air_or_parkour(b) {
        (avg_speed * dt * 2.5 + 8.0).max(20.0)
    } else if a.in_vehicle() || b.in_vehicle() {
        (avg_speed * dt * 2.0 + 5.0).max(10.0)
    } else {
        // On-foot non-air: align teleport detection with the speed-scaled snap threshold
        // (`max(4.5 m, speed * 0.3 s)`) while tolerating normal packet-loss bursts (`2 * v * dt + 3 m`).
        (avg_speed * dt * 2.0 + 3.0).max(correction_threshold_m(avg_speed))
    };
    dist_3d(a.pos, b.pos) > limit
}

/// Captures a rising-edge jump/climb/vault takeoff event from raw sequential wire states.
fn detect_raw_takeoff(prev: &PlayerState, next: &PlayerState, ts_ms: f64) -> Option<TakeoffEvent> {
    if next.in_vehicle() || next.has_flag(pflag::RAGDOLL) || next.has_flag(pflag::DEAD) {
        return None;
    }
    let prev_climb = matches!(
        prev.state_id,
        PlayerDiscreteState::Climbing | PlayerDiscreteState::Vaulting
    );
    match next.state_id {
        PlayerDiscreteState::Vaulting if !prev_climb => Some(TakeoffEvent {
            kind: TakeoffKind::Vault,
            pos: next.pos,
            heading_deg: next.heading_deg,
            timestamp_ms: ts_ms,
        }),
        PlayerDiscreteState::Climbing if !prev_climb => Some(TakeoffEvent {
            kind: TakeoffKind::Climb,
            pos: next.pos,
            heading_deg: next.heading_deg,
            timestamp_ms: ts_ms,
        }),
        // Ignore `Climb/Vault -> Jumping` because RAGE shares `CTaskJump` across both.
        PlayerDiscreteState::Jumping
            if !prev_climb && prev.state_id != PlayerDiscreteState::Jumping =>
        {
            Some(TakeoffEvent {
                kind: TakeoffKind::Jump,
                pos: next.pos,
                heading_deg: next.heading_deg,
                timestamp_ms: ts_ms,
            })
        }
        _ => {
            // Standing-jump fallback: if a sender reports `IN_AIR` + strong upward velocity
            // (`vel[2] > INFERRED_JUMP_MIN_VZ_MPS`) without setting `PlayerDiscreteState::Jumping`,
            // still capture a one-shot jump takeoff edge without double-firing.
            let prev_jump = prev.state_id == PlayerDiscreteState::Jumping;
            let prev_fall = prev.state_id == PlayerDiscreteState::Falling;
            let prev_upward_air = prev.has_flag(pflag::IN_AIR)
                && prev.vel[2].is_finite()
                && prev.vel[2] > INFERRED_JUMP_MIN_VZ_MPS;
            let next_upward_air = !next.has_flag(pflag::SWIMMING)
                && !next.has_flag(pflag::UNDER_WATER)
                && next.has_flag(pflag::IN_AIR)
                && next.vel[2].is_finite()
                && next.vel[2] > INFERRED_JUMP_MIN_VZ_MPS;
            if next_upward_air && !prev_upward_air && !prev_jump && !prev_climb && !prev_fall {
                Some(TakeoffEvent {
                    kind: TakeoffKind::Jump,
                    pos: next.pos,
                    heading_deg: next.heading_deg,
                    timestamp_ms: ts_ms,
                })
            } else {
                None
            }
        }
    }
}
