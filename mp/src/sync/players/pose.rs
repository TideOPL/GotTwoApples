// SPDX-License-Identifier: GPL-3.0-or-later
//! Networked on-foot pose synchronization (Phase 3):
//! - [`PoseSender`]: 30 Hz moving / 10 Hz idle transmit cadence, sparse `part0` delta encoding
//!   with periodic keyframes every `POSE_KEYFRAME_INTERVAL` (15 frames / 0.5 s at 30 Hz).
//! - [`PoseTrack`]: per-remote-player ring buffer of assembled poses sampled on the exact same
//!   `t_play` clock as [`super::track::PlayerTrack`], using hemisphere-aligned NLERP between
//!   bracketing keyframes and bounded hold (never rotational extrapolation).
//! - [`PoseModeController`]: smooth `TaskOnly <-> PoseDriven <-> BlendingOut` state machine with
//!   a 150 ms cross-fade ramp and 250 ms stale timeout, falling back immediately to `TaskOnly`
//!   whenever the peer is in / entering / exiting a vehicle or pose sync is disabled.
//!
//! Pure Rust with zero game-memory dependencies so every path is unit-tested headlessly.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use gottwoapples_game::ped::pose::{
    BoneTransform, CanonicalPose, LocalPoseFrame, Part0BoneSet, Quat, SkeletonBindModel,
    capture_part0_sparse_rotations_into, decode_palette_wire_into_canonical_pose,
    decode_part0_sparse_into_local_pose, quat_angle_deg, quat_nlerp, quat_normalize, vec3_dist,
    vec3_lerp,
};
use gottwoapples_mp_proto::{
    BoneRotation, DEFAULT_BONE_DELTA_THRESHOLD_DEG, MAX_BONES_PER_PACKET, MAX_PACKET_SIZE,
    POSE_BONE_SET_PALETTE_V1, POSE_KEYFRAME_INTERVAL, PlayerDiscreteState, PlayerPoseMsg,
    PlayerState, RootPoseData, pflag, pose_flag, seq_newer,
};

/// Maximum buffered decoded pose keyframes retained per remote player (~0.53 s at 30 Hz).
pub const POSE_TRACK_HISTORY: usize = 16;
/// Active transmit interval while moving or animating (30 Hz ≈ 33.33 ms).
pub const POSE_ACTIVE_SEND_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 30);
/// Idle transmit interval when stationary and bones are unchanged (~10 Hz = 100 ms).
pub const POSE_IDLE_SEND_INTERVAL: Duration = Duration::from_millis(100);
/// Smooth cross-fade ramp duration (ms) when entering `PoseDriven` or fading out in `BlendingOut`.
pub const POSE_CROSSFADE_MS: f32 = 150.0;
/// Stale pose timeout (ms) without a valid incoming pose before transitioning to `BlendingOut`.
pub const POSE_STALE_TIMEOUT_MS: f64 = 250.0;
/// Pelvis displacement threshold (m) that counts as motion for 30 Hz active send cadence.
const PELVIS_CHANGE_THRESHOLD_M: f32 = 0.003;

// ---------------------------------------------------------------------------
// Vehicle-scope guard (Phase 3 keeps vehicles out of scope -> TaskOnly)
// ---------------------------------------------------------------------------

/// Returns `true` when `state` is in a vehicle or transitioning into/out of one (Phase 4 scope;
/// Phase 3 falls back to `TaskOnly` and stops pose transmission).
#[inline]
pub fn is_vehicle_pose_blocked(state: &PlayerState) -> bool {
    state.in_vehicle()
        || state.vehicle_net_id != 0
        || matches!(
            state.state_id,
            PlayerDiscreteState::InVehicle
                | PlayerDiscreteState::EnteringVehicle
                | PlayerDiscreteState::ExitingVehicle
        )
}

/// Returns `true` when `state` represents on-foot locomotion or dynamic action warranting 30 Hz
/// pose updates (vs. 10 Hz idle).
#[inline]
pub fn is_locomotion_active(state: &PlayerState) -> bool {
    let speed_sq = state.vel[0] * state.vel[0]
        + state.vel[1] * state.vel[1]
        + state.vel[2] * state.vel[2];
    speed_sq > 0.01
        || state.move_blend_ratio > 0.05
        || state.has_flag(pflag::IN_AIR)
        || state.has_flag(pflag::RAGDOLL)
        || state.has_flag(pflag::AIMING)
        || state.has_flag(pflag::SWIMMING)
        || matches!(
            state.state_id,
            PlayerDiscreteState::Walk
                | PlayerDiscreteState::Run
                | PlayerDiscreteState::Sprint
                | PlayerDiscreteState::Jumping
                | PlayerDiscreteState::Climbing
                | PlayerDiscreteState::Vaulting
                | PlayerDiscreteState::Falling
                | PlayerDiscreteState::Ragdoll
                | PlayerDiscreteState::Melee
                | PlayerDiscreteState::Reload
                | PlayerDiscreteState::Swimming
                | PlayerDiscreteState::Parachuting
                | PlayerDiscreteState::Aiming
        )
}

// ---------------------------------------------------------------------------
// Receiver Pose Mode State Machine (`TaskOnly <-> PoseDriven <-> BlendingOut`)
// ---------------------------------------------------------------------------

/// Active animation blending mode for a single remote player copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PoseMode {
    /// Existing task-based locomotion & discrete state sync only (`blend_weight == 0.0`).
    #[default]
    TaskOnly,
    /// Fresh networked poses are driving the copy's skeleton (`blend_weight` ramps `0.0 -> 1.0`
    /// over 150 ms) with kinematic root placement synchronized on `t_play`.
    PoseDriven,
    /// Incoming poses went stale (`> 250 ms`): smoothly cross-fading `blend_weight` from `1.0 ->
    /// 0.0` over 150 ms back into the copy's underlying live task animation.
    BlendingOut,
}

/// Inputs evaluated each tick by [`PoseModeController::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseModeInput {
    /// Whether `[sync] pose_sync` is enabled and `caps::PED_POSE` was negotiated.
    pub pose_sync_enabled: bool,
    /// `true` while the remote is in a vehicle, entering/exiting a vehicle, or hidden for vehicle.
    pub vehicle_blocked: bool,
    /// `true` while the remote player is dead.
    pub remote_is_dead: bool,
    /// `true` when we have a compatible, decoded pose ready for this humanoid copy.
    pub has_valid_pose: bool,
    /// Elapsed milliseconds since the newest valid `PlayerPoseMsg` arrived (`None` if never received).
    pub pose_age_ms: Option<f64>,
    /// Elapsed frame delta in milliseconds.
    pub dt_ms: f32,
}

/// Transition outcome returned by [`PoseModeController::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseModeStep {
    pub prev_mode: PoseMode,
    pub mode: PoseMode,
    pub blend_weight: f32,
}

impl PoseModeStep {
    /// `true` when `PoseHookEngine` should hold an active pose override (`blend_weight > 0.0`).
    #[inline]
    pub fn is_pose_active(&self) -> bool {
        self.mode != PoseMode::TaskOnly && self.blend_weight > 0.0
    }

    /// `true` when the copy's `CEntity` root should be placed kinematically on `t_play`.
    #[inline]
    pub fn use_kinematic_root(&self) -> bool {
        self.mode == PoseMode::PoseDriven && self.blend_weight > 0.0
    }

    /// `true` on the frame transitioning from `PoseDriven`/`BlendingOut` back to `TaskOnly`.
    #[inline]
    pub fn exited_pose_sync(&self) -> bool {
        self.prev_mode != PoseMode::TaskOnly && self.mode == PoseMode::TaskOnly
    }
}

/// Per-remote-copy `TaskOnly <-> PoseDriven <-> BlendingOut` state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PoseModeController {
    mode: PoseMode,
    blend_weight: f32,
}

impl PoseModeController {
    pub const fn new() -> Self {
        Self {
            mode: PoseMode::TaskOnly,
            blend_weight: 0.0,
        }
    }

    #[inline]
    pub const fn mode(&self) -> PoseMode {
        self.mode
    }

    #[inline]
    pub const fn blend_weight(&self) -> f32 {
        self.blend_weight
    }

    /// Resets immediately to `TaskOnly` (`blend_weight = 0.0`), e.g. on copy despawn or model swap.
    pub fn reset(&mut self) {
        self.mode = PoseMode::TaskOnly;
        self.blend_weight = 0.0;
    }

    /// Advances the mode and `blend_weight` by `input.dt_ms`.
    pub fn step(&mut self, input: PoseModeInput) -> PoseModeStep {
        let prev_mode = self.mode;

        if !input.pose_sync_enabled || input.vehicle_blocked || input.remote_is_dead {
            self.mode = PoseMode::TaskOnly;
            self.blend_weight = 0.0;
            return PoseModeStep {
                prev_mode,
                mode: self.mode,
                blend_weight: self.blend_weight,
            };
        }

        let fresh = input.has_valid_pose
            && input
                .pose_age_ms
                .is_some_and(|age| age.is_finite() && age <= POSE_STALE_TIMEOUT_MS);
        let step_w = if input.dt_ms.is_finite() && input.dt_ms > 0.0 {
            (input.dt_ms / POSE_CROSSFADE_MS).clamp(0.0, 1.0)
        } else {
            0.0
        };

        match self.mode {
            PoseMode::TaskOnly => {
                if fresh {
                    self.mode = PoseMode::PoseDriven;
                    // Guarantee non-zero progress even on a tiny first tick so hooks engage immediately.
                    let inc = if step_w > 0.0 { step_w } else { 1.0 / 150.0 };
                    self.blend_weight = (self.blend_weight + inc).min(1.0);
                } else {
                    self.blend_weight = 0.0;
                }
            }
            PoseMode::PoseDriven => {
                if fresh {
                    self.blend_weight = (self.blend_weight + step_w).min(1.0);
                } else {
                    self.mode = PoseMode::BlendingOut;
                    self.blend_weight = (self.blend_weight - step_w).max(0.0);
                    if self.blend_weight <= 0.0 {
                        self.mode = PoseMode::TaskOnly;
                    }
                }
            }
            PoseMode::BlendingOut => {
                if fresh {
                    self.mode = PoseMode::PoseDriven;
                    self.blend_weight = (self.blend_weight + step_w).min(1.0);
                } else {
                    self.blend_weight = (self.blend_weight - step_w).max(0.0);
                    if self.blend_weight <= 0.0 {
                        self.mode = PoseMode::TaskOnly;
                    }
                }
            }
        }

        PoseModeStep {
            prev_mode,
            mode: self.mode,
            blend_weight: self.blend_weight,
        }
    }
}

// ---------------------------------------------------------------------------
// Per-Player `PoseTrack` (Ring Buffer Synchronized to `PlayerTrack::t_play`)
// ---------------------------------------------------------------------------

/// Result of pushing one decoded [`PlayerPoseMsg`] into [`PoseTrack`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PosePushOutcome {
    Added,
    DroppedOld,
}

#[derive(Clone, Debug)]
struct PoseKeyframe {
    ts_ms: f64,
    model_hash: u64,
    bone_set_id: u32,
    flags: u8,
    root: RootPoseData,
    bones: Vec<BoneRotation>,
}

/// Interpolated pose sample produced by [`PoseTrack::sample_into`] at `t_play`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SampledPose {
    pub ts_ms: f64,
    pub model_hash: u64,
    pub bone_set_id: u32,
    pub flags: u8,
    pub root: RootPoseData,
    /// Strictly ascending `(bone_idx, local_quat)` pairs ready to decode into [`LocalPoseFrame`]
    /// or [`CanonicalPose`].
    pub bones: Vec<(u16, Quat)>,
    /// `true` when `t_play` moved past the newest buffered keyframe (holding newest pose; never
    /// extrapolating joint rotations).
    pub holding: bool,
}

impl SampledPose {
    #[inline]
    pub fn is_cross_model_palette(&self) -> bool {
        (self.flags & pose_flag::CROSS_MODEL_PALETTE) != 0
            || self.bone_set_id == POSE_BONE_SET_PALETTE_V1
    }

    #[inline]
    pub fn is_seated(&self) -> bool {
        (self.flags & pose_flag::SEATED) != 0
    }

    #[inline]
    pub fn is_ragdoll(&self) -> bool {
        (self.flags & pose_flag::RAGDOLL) != 0
    }

    #[inline]
    pub fn has_root_quat(&self) -> bool {
        (self.flags & pose_flag::HAS_ROOT_QUAT) != 0
    }

    /// Decodes this sampled pose into a same-model [`LocalPoseFrame`] when `dst_model_hash` and
    /// `dst_bone_set_id` match the sender's `part0` skeleton.
    pub fn decode_same_model_into(
        &self,
        dst_bind: &SkeletonBindModel,
        dst_model_hash: u64,
        dst_bone_set_id: u32,
        out: &mut LocalPoseFrame,
    ) -> bool {
        if self.is_cross_model_palette()
            || self.model_hash == 0
            || self.model_hash != dst_model_hash
            || self.bone_set_id != dst_bone_set_id
        {
            return false;
        }
        decode_part0_sparse_into_local_pose(
            dst_bind,
            self.root.pelvis_delta_m,
            self.root.root_quat,
            self.has_root_quat(),
            &self.bones,
            out,
        )
    }

    /// Decodes this sampled pose into a cross-model [`CanonicalPose`] (`RestNormalized`) when the
    /// sender transmitted the canonical 51-bone palette fallback.
    pub fn decode_cross_model(&self) -> Option<CanonicalPose> {
        if !self.is_cross_model_palette() || self.bones.is_empty() {
            return None;
        }
        Some(decode_palette_wire_into_canonical_pose(
            self.root.pelvis_bind_z_mm,
            self.root.pelvis_delta_m,
            self.root.root_quat,
            self.has_root_quat(),
            &self.bones,
        ))
    }
}

/// Per-remote-player ordered pose buffer sampled on the exact same `t_play` clock as
/// [`super::track::PlayerTrack`].
#[derive(Clone, Debug)]
pub struct PoseTrack {
    last_pose_seq: Option<u16>,
    last_raw_ts_ms: u32,
    last_unwrapped_ts_ms: f64,
    active_stream_key: Option<(u64, u32, bool)>,
    assembled_bones: Vec<BoneRotation>,
    hist: VecDeque<PoseKeyframe>,
    last_rx_at: Option<Instant>,
    /// Set by [`Self::reset_on_snap`] / [`Self::reset_on_snap_after`]: requires a full post-jump
    /// `KEYFRAME` before re-seeding `assembled_bones` so partial deltas never create half-posed
    /// skeletons across a teleport.
    awaiting_keyframe: bool,
    /// Optional unwrapped sender timestamp barrier `(barrier_ts_ms, drop_equal)` armed on snap:
    /// late-arriving pre-teleport poses (`ts_ms < barrier_ts_ms`, or `<=` when `drop_equal`) are
    /// dropped so the track never interpolates across a jump.
    snap_barrier: Option<(f64, bool)>,
}

impl Default for PoseTrack {
    fn default() -> Self {
        Self::new()
    }
}

impl PoseTrack {
    pub fn new() -> Self {
        Self {
            last_pose_seq: None,
            last_raw_ts_ms: 0,
            last_unwrapped_ts_ms: 0.0,
            active_stream_key: None,
            assembled_bones: Vec::with_capacity(MAX_BONES_PER_PACKET),
            hist: VecDeque::with_capacity(POSE_TRACK_HISTORY),
            last_rx_at: None,
            awaiting_keyframe: false,
            snap_barrier: None,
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
    pub fn last_pose_seq(&self) -> Option<u16> {
        self.last_pose_seq
    }

    #[inline]
    pub fn last_rx_at(&self) -> Option<Instant> {
        self.last_rx_at
    }

    /// Elapsed milliseconds since the most recent accepted `PlayerPoseMsg`.
    #[inline]
    pub fn age_ms(&self, now: Instant) -> Option<f64> {
        self.last_rx_at
            .map(|rx| now.saturating_duration_since(rx).as_secs_f64() * 1000.0)
    }

    /// Returns `true` while waiting for a fresh post-snap `KEYFRAME` after a teleport reset.
    #[inline]
    pub fn is_awaiting_keyframe(&self) -> bool {
        self.awaiting_keyframe
    }

    /// Clears all buffered poses and sequence history (e.g. on respawn or model swap).
    pub fn clear(&mut self) {
        self.last_pose_seq = None;
        self.last_raw_ts_ms = 0;
        self.last_unwrapped_ts_ms = 0.0;
        self.active_stream_key = None;
        self.assembled_bones.clear();
        self.hist.clear();
        self.last_rx_at = None;
        self.awaiting_keyframe = false;
        self.snap_barrier = None;
    }

    /// Fully resets buffered pose history and delta baseline after a position teleport snap so
    /// we never keep a pre-teleport pose, never interpolate across a jump, and only accept fresh
    /// post-jump keyframes.
    pub fn reset_on_snap(&mut self) {
        self.reset_on_snap_after(None);
    }

    /// Like [`Self::reset_on_snap`], with an optional unwrapped sender timestamp `min_ts_ms` of
    /// the teleporting `PlayerState`. Any late-arriving pose stamped strictly before `min_ts_ms`
    /// is dropped, and only a full `KEYFRAME` taken at or after the jump can re-seed the track.
    pub fn reset_on_snap_after(&mut self, min_ts_ms: Option<f64>) {
        self.hist.clear();
        self.assembled_bones.clear();
        self.last_rx_at = None;
        self.awaiting_keyframe = true;
        self.snap_barrier = match min_ts_ms {
            Some(ts) if ts.is_finite() => Some((ts, false)),
            _ => self
                .last_pose_seq
                .map(|_| (self.last_unwrapped_ts_ms, true)),
        };
    }

    /// Pushes one decoded [`PlayerPoseMsg`] with its wire header `raw_ts_ms` (sharing the exact
    /// same `mp-net` sender timeline as `PlayerState`), optional `ts_anchor` from `PlayerTrack`
    /// `(last_raw_ts_ms, last_unwrapped_ts_ms)`, and receive instant `rx_at`.
    pub fn push(
        &mut self,
        raw_ts_ms: u32,
        msg: &PlayerPoseMsg,
        rx_at: Instant,
        ts_anchor: Option<(u32, f64)>,
    ) -> PosePushOutcome {
        if let Some(prev_seq) = self.last_pose_seq
            && !seq_newer(msg.pose_seq, prev_seq)
        {
            return PosePushOutcome::DroppedOld;
        }

        let ts_ms = match self.last_pose_seq {
            None => match ts_anchor {
                Some((anchor_raw, anchor_unwrapped)) => {
                    let diff = raw_ts_ms.wrapping_sub(anchor_raw) as i32;
                    anchor_unwrapped + f64::from(diff)
                }
                None => f64::from(raw_ts_ms),
            },
            Some(_) => {
                let Some(unwrapped) =
                    unwrap_pose_u32_ms(self.last_raw_ts_ms, self.last_unwrapped_ts_ms, raw_ts_ms)
                else {
                    return PosePushOutcome::DroppedOld;
                };
                unwrapped
            }
        };

        if let Some((barrier_ts, drop_equal)) = self.snap_barrier {
            // Note: `unwrap_pose_u32_ms` adds `+0.5` ms on `raw_ts_ms == last_raw_ts_ms` to keep
            // timestamps strictly increasing; treat that synthetic `+0.5` tie-breaker as equal to
            // `barrier_ts` when `drop_equal` is set so same-millisecond pre-snap packets are dropped.
            let pre_jump = if drop_equal {
                ts_ms <= barrier_ts + 0.5
            } else {
                ts_ms < barrier_ts
            };
            if pre_jump {
                self.last_pose_seq = Some(msg.pose_seq);
                if raw_ts_ms != self.last_raw_ts_ms {
                    self.last_raw_ts_ms = raw_ts_ms;
                    self.last_unwrapped_ts_ms = ts_ms;
                }
                return PosePushOutcome::DroppedOld;
            }
        }

        if self.awaiting_keyframe && !msg.is_keyframe() {
            self.last_pose_seq = Some(msg.pose_seq);
            self.last_raw_ts_ms = raw_ts_ms;
            self.last_unwrapped_ts_ms = ts_ms;
            return PosePushOutcome::DroppedOld;
        }

        let is_cross = (msg.flags & pose_flag::CROSS_MODEL_PALETTE) != 0
            || msg.bone_set_id == POSE_BONE_SET_PALETTE_V1;
        let stream_key = (msg.model_hash, msg.bone_set_id, is_cross);
        if self.active_stream_key != Some(stream_key) {
            self.active_stream_key = Some(stream_key);
            self.assembled_bones.clear();
            self.hist.clear();
        }

        msg.apply_onto_bones(&mut self.assembled_bones);
        if self.assembled_bones.is_empty() {
            // Wait for a keyframe or non-empty baseline before inserting an empty frame.
            self.last_pose_seq = Some(msg.pose_seq);
            self.last_raw_ts_ms = raw_ts_ms;
            self.last_unwrapped_ts_ms = ts_ms;
            return PosePushOutcome::Added;
        }

        self.awaiting_keyframe = false;
        self.snap_barrier = None;
        self.last_pose_seq = Some(msg.pose_seq);
        self.last_raw_ts_ms = raw_ts_ms;
        self.last_unwrapped_ts_ms = ts_ms;
        self.last_rx_at = Some(rx_at);

        if self.hist.len() == POSE_TRACK_HISTORY {
            self.hist.pop_front();
        }
        self.hist.push_back(PoseKeyframe {
            ts_ms,
            model_hash: msg.model_hash,
            bone_set_id: msg.bone_set_id,
            flags: msg.flags,
            root: msg.root,
            bones: self.assembled_bones.clone(),
        });
        PosePushOutcome::Added
    }

    /// Samples this track at `t_play_ms` (from `PlayerTrack::sample(local_now_ms).at_ms`) into
    /// `out` with zero steady-state allocations.
    ///
    /// Performs hemisphere-aligned NLERP between the two bracketing pose keyframes and linear
    /// interpolation on `pelvis_delta_m`. When `t_play_ms` is past the newest keyframe, holds the
    /// newest pose (`holding = true`) rather than extrapolating rotations.
    pub fn sample_into(&self, t_play_ms: f64, out: &mut SampledPose) -> bool {
        let Some(first) = self.hist.front() else {
            return false;
        };
        let Some(last) = self.hist.back() else {
            return false;
        };

        if self.hist.len() == 1 || t_play_ms <= first.ts_ms {
            copy_keyframe_into(first, t_play_ms, false, out);
            return true;
        }

        for i in (1..self.hist.len()).rev() {
            let a = &self.hist[i - 1];
            let b = &self.hist[i];
            if t_play_ms < a.ts_ms || t_play_ms > b.ts_ms {
                continue;
            }
            let gap = b.ts_ms - a.ts_ms;
            let alpha = ((t_play_ms - a.ts_ms) / gap.max(1e-3)).clamp(0.0, 1.0) as f32;
            interpolate_keyframes_into(a, b, alpha, t_play_ms, out);
            return true;
        }

        // Past the newest buffered pose: hold newest (never extrapolate joint rotations).
        copy_keyframe_into(last, t_play_ms, true, out);
        true
    }

    /// Convenience allocating wrapper around [`Self::sample_into`].
    pub fn sample(&self, t_play_ms: f64) -> Option<SampledPose> {
        let mut out = SampledPose::default();
        self.sample_into(t_play_ms, &mut out).then_some(out)
    }
}

fn unwrap_pose_u32_ms(prev_raw: u32, prev_unwrapped: f64, raw: u32) -> Option<f64> {
    let diff = raw.wrapping_sub(prev_raw) as i32;
    if diff < 0 {
        None
    } else if diff == 0 {
        Some(prev_unwrapped + 0.5)
    } else {
        Some(prev_unwrapped + f64::from(diff))
    }
}

fn copy_keyframe_into(kf: &PoseKeyframe, ts_ms: f64, holding: bool, out: &mut SampledPose) {
    out.ts_ms = ts_ms;
    out.model_hash = kf.model_hash;
    out.bone_set_id = kf.bone_set_id;
    out.flags = kf.flags;
    out.root = kf.root;
    out.holding = holding;
    out.bones.clear();
    out.bones.extend(kf.bones.iter().map(|b| (b.bone_idx, b.quat)));
}

fn interpolate_keyframes_into(
    a: &PoseKeyframe,
    b: &PoseKeyframe,
    alpha: f32,
    ts_ms: f64,
    out: &mut SampledPose,
) {
    let t = alpha.clamp(0.0, 1.0);
    out.ts_ms = ts_ms;
    out.model_hash = b.model_hash;
    out.bone_set_id = b.bone_set_id;
    out.flags = if t < 0.5 { a.flags } else { b.flags };
    out.holding = false;
    out.root = RootPoseData {
        pelvis_bind_z_mm: b.root.pelvis_bind_z_mm,
        pelvis_delta_m: vec3_lerp(a.root.pelvis_delta_m, b.root.pelvis_delta_m, t),
        root_quat: quat_nlerp(a.root.root_quat, b.root.root_quat, t),
    };

    out.bones.clear();
    let mut ai = 0usize;
    let mut bi = 0usize;
    while ai < a.bones.len() && bi < b.bones.len() {
        let ba = a.bones[ai];
        let bb = b.bones[bi];
        match ba.bone_idx.cmp(&bb.bone_idx) {
            core::cmp::Ordering::Less => {
                out.bones.push((ba.bone_idx, ba.quat));
                ai += 1;
            }
            core::cmp::Ordering::Equal => {
                out.bones.push((ba.bone_idx, quat_nlerp(ba.quat, bb.quat, t)));
                ai += 1;
                bi += 1;
            }
            core::cmp::Ordering::Greater => {
                out.bones.push((bb.bone_idx, bb.quat));
                bi += 1;
            }
        }
    }
    while ai < a.bones.len() {
        out.bones.push((a.bones[ai].bone_idx, a.bones[ai].quat));
        ai += 1;
    }
    while bi < b.bones.len() {
        out.bones.push((b.bones[bi].bone_idx, b.bones[bi].quat));
        bi += 1;
    }
}

// ---------------------------------------------------------------------------
// Local Player `PoseSender` (30 Hz Moving / 10 Hz Idle + Keyframe / Delta)
// ---------------------------------------------------------------------------

/// Encodes local `part0` sparse bone rotations into MTU-safe [`PlayerPoseMsg`] packets at
/// 30 Hz while moving/animating and ~10 Hz when idle, with periodic keyframes every
/// [`POSE_KEYFRAME_INTERVAL`] (15) packets and stateless sparse deltas in between.
#[derive(Clone, Debug)]
pub struct PoseSender {
    pose_seq: u16,
    last_sent_at: Option<Instant>,
    last_model_hash: u64,
    last_bone_set_id: u32,
    frames_since_keyframe: u16,
    last_sent_bones: Vec<BoneRotation>,
    last_sent_root: Option<RootPoseData>,
    delta_threshold_deg: f32,
    scratch_raw: Vec<(u16, Quat)>,
    scratch_cur: Vec<BoneRotation>,
}

impl Default for PoseSender {
    fn default() -> Self {
        Self::new()
    }
}

impl PoseSender {
    pub fn new() -> Self {
        Self {
            pose_seq: 0,
            last_sent_at: None,
            last_model_hash: 0,
            last_bone_set_id: 0,
            frames_since_keyframe: 0,
            last_sent_bones: Vec::with_capacity(MAX_BONES_PER_PACKET),
            last_sent_root: None,
            delta_threshold_deg: DEFAULT_BONE_DELTA_THRESHOLD_DEG,
            scratch_raw: Vec::with_capacity(MAX_BONES_PER_PACKET),
            scratch_cur: Vec::with_capacity(MAX_BONES_PER_PACKET),
        }
    }

    /// Resets delta/keyframe state (called on session start/end, model swap, or entering vehicle).
    pub fn reset(&mut self) {
        self.last_sent_at = None;
        self.last_model_hash = 0;
        self.last_bone_set_id = 0;
        self.frames_since_keyframe = 0;
        self.last_sent_bones.clear();
        self.last_sent_root = None;
    }

    /// Resets only the delta baseline while preserving `pose_seq` monotonicity (used when
    /// resuming on-foot pose transmission after exiting a vehicle mid-session).
    pub fn reset_stream_baseline(&mut self) {
        self.last_sent_at = None;
        self.frames_since_keyframe = 0;
        self.last_sent_bones.clear();
        self.last_sent_root = None;
    }

    /// Returns `true` if enough time has elapsed since the previous send to consider capturing
    /// and potentially transmitting a new pose frame (at most 30 Hz).
    #[inline]
    pub fn capture_due(&self, now: Instant) -> bool {
        match self.last_sent_at {
            None => true,
            Some(prev) => now.saturating_duration_since(prev) >= POSE_ACTIVE_SEND_INTERVAL,
        }
    }

    /// Captures sparse `part0` local rotations from `src_obj_bones` and, if cadence allows
    /// (30 Hz when moving or bones changed, ~10 Hz when idle), builds the next MTU-safe
    /// [`PlayerPoseMsg`] (periodic `KEYFRAME` or stateless sparse `DELTA`).
    #[allow(clippy::too_many_arguments)]
    pub fn try_build_from_object_transforms(
        &mut self,
        now: Instant,
        sender_timestamp_ms: u32,
        model_hash: u64,
        is_moving: bool,
        is_ragdoll: bool,
        src_bind: &SkeletonBindModel,
        bone_set: &Part0BoneSet,
        src_obj_bones: &[BoneTransform],
        src_valid: &[bool],
        root_tilt: Quat,
    ) -> Option<PlayerPoseMsg> {
        if model_hash == 0 || bone_set.bone_indices.is_empty() {
            return None;
        }

        let (pelvis_bind_z_mm, pelvis_delta_m, root_quat) = capture_part0_sparse_rotations_into(
            src_bind,
            bone_set,
            src_obj_bones,
            src_valid,
            root_tilt,
            &mut self.scratch_raw,
        )?;

        let root = RootPoseData {
            pelvis_bind_z_mm,
            pelvis_delta_m,
            root_quat,
        };

        self.scratch_cur.clear();
        for &(bone_idx, quat) in &self.scratch_raw {
            self.scratch_cur.push(BoneRotation::new(bone_idx, quat));
        }

        let stream_changed = self.last_sent_at.is_none()
            || self.last_model_hash != model_hash
            || self.last_bone_set_id != bone_set.bone_set_id
            || self.last_sent_bones.is_empty();

        let root_changed = match self.last_sent_root {
            None => true,
            Some(prev_r) => {
                vec3_dist(prev_r.pelvis_delta_m, root.pelvis_delta_m) >= PELVIS_CHANGE_THRESHOLD_M
                    || quat_angle_deg(prev_r.root_quat, root.root_quat) >= self.delta_threshold_deg
            }
        };

        let delta_bones = if stream_changed {
            Vec::new()
        } else {
            PlayerPoseMsg::build_delta_bones(
                &self.last_sent_bones,
                &self.scratch_cur,
                self.delta_threshold_deg,
            )
        };
        let pose_changed = stream_changed || root_changed || !delta_bones.is_empty();

        // Enforce 30 Hz while moving/animating and ~10 Hz when idle.
        if let Some(last_at) = self.last_sent_at
            && !stream_changed
        {
            let elapsed = now.saturating_duration_since(last_at);
            if elapsed < POSE_ACTIVE_SEND_INTERVAL {
                return None;
            }
            if !(is_moving || pose_changed) && elapsed < POSE_IDLE_SEND_INTERVAL {
                return None;
            }
        }

        let send_keyframe = stream_changed || self.frames_since_keyframe >= POSE_KEYFRAME_INTERVAL;

        let (flags, bones) = if send_keyframe {
            let mut f = pose_flag::KEYFRAME | pose_flag::HAS_ROOT_QUAT;
            if is_ragdoll {
                f |= pose_flag::RAGDOLL;
            }
            (f, self.scratch_cur.clone())
        } else {
            let mut f = pose_flag::DELTA | pose_flag::HAS_ROOT_QUAT;
            if is_ragdoll {
                f |= pose_flag::RAGDOLL;
            }
            (f, delta_bones)
        };

        self.pose_seq = self.pose_seq.wrapping_add(1);
        if self.pose_seq == 0 {
            self.pose_seq = 1;
        }

        let mut msg = PlayerPoseMsg {
            player_id: 0,
            pose_seq: self.pose_seq,
            sender_timestamp_ms,
            model_hash,
            bone_set_id: bone_set.bone_set_id,
            flags,
            root,
            bones,
            clothing_parts: Vec::new(),
        };

        // Defensive MTU check (Part0BoneSet cap guarantees <= 1192 B, well inside 1200 B).
        while msg.wire_packet_size() > MAX_PACKET_SIZE && !msg.bones.is_empty() {
            msg.bones.pop();
        }

        // Update baseline strictly with the quantized rotations actually transmitted so gradual
        // bone drift always accumulates cleanly across subsequent sparse deltas.
        let sent_quantized = msg.quantized();
        sent_quantized.apply_onto_bones(&mut self.last_sent_bones);
        self.last_sent_root = Some(sent_quantized.root);
        self.last_sent_at = Some(now);
        self.last_model_hash = model_hash;
        self.last_bone_set_id = bone_set.bone_set_id;
        if send_keyframe {
            self.frames_since_keyframe = 1;
        } else {
            self.frames_since_keyframe = self.frames_since_keyframe.saturating_add(1);
        }

        Some(msg)
    }
}

/// Normalizes a bone quaternion for deterministic comparison in tests.
#[inline]
pub fn normalize_bone_quat(q: Quat) -> Quat {
    quat_normalize(q)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::FRAC_PI_2;
    use gottwoapples_game::ped::pose::{
        PALETTE_LEN, POSE_PALETTE_V1, QUAT_IDENTITY, Vec3, apply_exact_local_pose_pure,
        bind_pos_from_inv, bind_quat_from_inv, fk_from_local_trs, quat_from_axis_angle,
    };
    use gottwoapples_mp_proto::{Header, Packet, PacketType, Payload};
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn make_pose_msg(
        seq: u16,
        ts_ms: u32,
        is_keyframe: bool,
        pelvis_dz: f32,
        bones: Vec<BoneRotation>,
    ) -> PlayerPoseMsg {
        PlayerPoseMsg {
            player_id: 2,
            pose_seq: seq,
            sender_timestamp_ms: ts_ms,
            model_hash: 0xFBF1_DAE4_1545_B75D,
            bone_set_id: 0x1234_5678,
            flags: (if is_keyframe {
                pose_flag::KEYFRAME
            } else {
                pose_flag::DELTA
            }) | pose_flag::HAS_ROOT_QUAT,
            root: RootPoseData {
                pelvis_bind_z_mm: 960,
                pelvis_delta_m: [0.0, 0.0, pelvis_dz],
                root_quat: QUAT_IDENTITY,
            },
            bones,
            clothing_parts: Vec::new(),
        }
    }

    #[test]
    fn pose_track_nlerps_bracketing_keyframes_and_holds_past_newest() {
        let mut track = PoseTrack::new();
        let t0 = Instant::now();

        let q0 = QUAT_IDENTITY;
        let q1 = quat_from_axis_angle([0.0, 0.0, 1.0], FRAC_PI_2);
        let q_arm_0 = quat_from_axis_angle([1.0, 0.0, 0.0], 0.0);
        let q_arm_1 = quat_from_axis_angle([1.0, 0.0, 0.0], 1.0);

        // Keyframe at t = 1000 ms, sparse delta at t = 1040 ms (updating bone 2 only).
        let kf = make_pose_msg(
            1,
            1000,
            true,
            0.0,
            vec![BoneRotation::new(0, q0), BoneRotation::new(2, q_arm_0)],
        );
        let delta = make_pose_msg(
            2,
            1040,
            false,
            0.40,
            vec![BoneRotation::new(0, q1), BoneRotation::new(2, q_arm_1)],
        );

        assert_eq!(track.push(1000, &kf, t0, None), PosePushOutcome::Added);
        assert_eq!(
            track.push(1040, &delta, t0 + Duration::from_millis(40), None),
            PosePushOutcome::Added
        );
        // Out-of-order / duplicate seq is dropped.
        assert_eq!(
            track.push(1040, &delta, t0 + Duration::from_millis(41), None),
            PosePushOutcome::DroppedOld
        );

        // Midpoint t_play = 1020 ms -> alpha = 0.5 -> 45 deg around Z, 0.5 rad arm, pelvis_dz = 0.20 m.
        let mid = track.sample(1020.0).expect("sampled midpoint");
        assert!(!mid.holding);
        assert!((mid.root.pelvis_delta_m[2] - 0.20).abs() < 1e-4);
        let expected_q0 = quat_nlerp(q0, q1, 0.5);
        let expected_arm = quat_nlerp(q_arm_0, q_arm_1, 0.5);
        assert!(quat_angle_deg(mid.bones[0].1, expected_q0) < 0.05);
        assert!(quat_angle_deg(mid.bones[1].1, expected_arm) < 0.05);

        // Past newest keyframe (t_play = 1200 ms) -> holds newest pose (never extrapolates!).
        let held = track.sample(1200.0).expect("held newest");
        assert!(held.holding);
        assert!((held.root.pelvis_delta_m[2] - 0.40).abs() < 1e-4);
        assert!(quat_angle_deg(held.bones[0].1, q1) < 0.05);
        assert!(quat_angle_deg(held.bones[1].1, q_arm_1) < 0.05);
    }

    #[test]
    fn pose_track_merges_sparse_deltas_onto_keyframe_baseline() {
        let mut track = PoseTrack::new();
        let t0 = Instant::now();
        let q_spine = quat_from_axis_angle([0.0, 1.0, 0.0], 0.4);
        let q_leg_0 = quat_from_axis_angle([1.0, 0.0, 0.0], 0.1);
        let q_leg_1 = quat_from_axis_angle([1.0, 0.0, 0.0], 0.7);

        let kf = make_pose_msg(
            1,
            2000,
            true,
            0.0,
            vec![
                BoneRotation::new(1, q_spine),
                BoneRotation::new(5, q_leg_0),
            ],
        );
        // Delta omits bone 1 (unchanged) and updates only bone 5.
        let delta = make_pose_msg(2, 2033, false, 0.10, vec![BoneRotation::new(5, q_leg_1)]);

        assert_eq!(track.push(2000, &kf, t0, None), PosePushOutcome::Added);
        assert_eq!(track.push(2033, &delta, t0, None), PosePushOutcome::Added);

        let s = track.sample(2033.0).expect("sample");
        assert_eq!(s.bones.len(), 2, "unchanged bone 1 must be retained from keyframe");
        assert_eq!(s.bones[0].0, 1);
        assert!(quat_angle_deg(s.bones[0].1, q_spine) < 0.05);
        assert_eq!(s.bones[1].0, 5);
        assert!(quat_angle_deg(s.bones[1].1, q_leg_1) < 0.05);
    }

    #[test]
    fn pose_mode_transitions_crossfade_150ms_and_stale_timeout_250ms() {
        let mut ctrl = PoseModeController::new();
        assert_eq!(ctrl.mode(), PoseMode::TaskOnly);
        assert_eq!(ctrl.blend_weight(), 0.0);

        // 1. Enter PoseDriven on first valid fresh pose -> ramps 0 -> 1 over 150 ms.
        let s1 = ctrl.step(PoseModeInput {
            pose_sync_enabled: true,
            vehicle_blocked: false,
            remote_is_dead: false,
            has_valid_pose: true,
            pose_age_ms: Some(10.0),
            dt_ms: 75.0,
        });
        assert_eq!(s1.mode, PoseMode::PoseDriven);
        assert!((s1.blend_weight - 0.5).abs() < 1e-4);

        let s2 = ctrl.step(PoseModeInput {
            pose_sync_enabled: true,
            vehicle_blocked: false,
            remote_is_dead: false,
            has_valid_pose: true,
            pose_age_ms: Some(20.0),
            dt_ms: 75.0,
        });
        assert_eq!(s2.mode, PoseMode::PoseDriven);
        assert!((s2.blend_weight - 1.0).abs() < 1e-4);

        // 2. Idle 10 Hz gap (120 ms) and 250 ms boundary stay PoseDriven without flicker!
        let s_idle = ctrl.step(PoseModeInput {
            pose_sync_enabled: true,
            vehicle_blocked: false,
            remote_is_dead: false,
            has_valid_pose: true,
            pose_age_ms: Some(250.0),
            dt_ms: 16.0,
        });
        assert_eq!(s_idle.mode, PoseMode::PoseDriven);
        assert!((s_idle.blend_weight - 1.0).abs() < 1e-4);

        // 3. Past 250 ms stale timeout -> transitions to BlendingOut and ramps down over 150 ms.
        let s_out1 = ctrl.step(PoseModeInput {
            pose_sync_enabled: true,
            vehicle_blocked: false,
            remote_is_dead: false,
            has_valid_pose: true,
            pose_age_ms: Some(260.0),
            dt_ms: 75.0,
        });
        assert_eq!(s_out1.mode, PoseMode::BlendingOut);
        assert!((s_out1.blend_weight - 0.5).abs() < 1e-4);
        assert!(s_out1.is_pose_active());
        assert!(!s_out1.use_kinematic_root());

        // 4. Fresh pose arrives mid-fadeout -> immediately recovers back to PoseDriven from 0.5!
        let s_recover = ctrl.step(PoseModeInput {
            pose_sync_enabled: true,
            vehicle_blocked: false,
            remote_is_dead: false,
            has_valid_pose: true,
            pose_age_ms: Some(5.0),
            dt_ms: 30.0,
        });
        assert_eq!(s_recover.mode, PoseMode::PoseDriven);
        assert!((s_recover.blend_weight - 0.7).abs() < 1e-4);

        // 5. Go stale again all the way to TaskOnly (150 ms fadeout).
        let _ = ctrl.step(PoseModeInput {
            pose_sync_enabled: true,
            vehicle_blocked: false,
            remote_is_dead: false,
            has_valid_pose: true,
            pose_age_ms: Some(300.0),
            dt_ms: 75.0,
        });
        let s_done = ctrl.step(PoseModeInput {
            pose_sync_enabled: true,
            vehicle_blocked: false,
            remote_is_dead: false,
            has_valid_pose: true,
            pose_age_ms: Some(450.0),
            dt_ms: 100.0,
        });
        assert_eq!(s_done.mode, PoseMode::TaskOnly);
        assert_eq!(s_done.blend_weight, 0.0);
        assert!(s_done.exited_pose_sync());

        // 6. Vehicle entry immediately forces TaskOnly (vehicles out of scope in Phase 3).
        let _ = ctrl.step(PoseModeInput {
            pose_sync_enabled: true,
            vehicle_blocked: false,
            remote_is_dead: false,
            has_valid_pose: true,
            pose_age_ms: Some(10.0),
            dt_ms: 150.0,
        });
        assert_eq!(ctrl.mode(), PoseMode::PoseDriven);
        let s_veh = ctrl.step(PoseModeInput {
            pose_sync_enabled: true,
            vehicle_blocked: true,
            remote_is_dead: false,
            has_valid_pose: true,
            pose_age_ms: Some(10.0),
            dt_ms: 16.0,
        });
        assert_eq!(s_veh.mode, PoseMode::TaskOnly);
        assert_eq!(s_veh.blend_weight, 0.0);
    }

    #[test]
    fn pose_sender_enforces_30hz_moving_10hz_idle_and_keyframe_delta_cadence() {
        // Minimal 16-bone humanoid skeleton for sender cadence verification.
        let p0 = 16usize;
        let parents = vec![-1i16, 0, 1, 2, 3, 1, 5, 6, 0, 8, 9, 10, 11, 12, 10, 14];
        let rest_lq = vec![QUAT_IDENTITY; p0];
        let rest_lp: Vec<Vec3> = (0..p0).map(|i| [0.0, 0.0, i as f32 * 0.06]).collect();
        let rest_obj = fk_from_local_trs(&parents, &rest_lq, &rest_lp);
        let mut pal = [-1i16; PALETTE_LEN];
        for k in 0..16 {
            pal[k] = k as i16;
        }
        let bind = SkeletonBindModel::build_with_part0(
            p0,
            parents.clone(),
            rest_obj.iter().map(|t| t.quat).collect(),
            rest_obj.iter().map(|t| t.pos).collect(),
            pal,
        );
        let bone_set = Part0BoneSet::from_bind(&bind);
        let valid = vec![true; p0];
        let model = 0xFBF1_DAE4_1545_B75D;

        let mut sender = PoseSender::new();
        let t0 = Instant::now();

        // Frame 0: always sends a KEYFRAME.
        let m0 = sender
            .try_build_from_object_transforms(
                t0,
                0,
                model,
                false,
                false,
                &bind,
                &bone_set,
                &rest_obj,
                &valid,
                QUAT_IDENTITY,
            )
            .expect("first packet must be keyframe");
        assert!(m0.is_keyframe());
        assert_eq!(m0.bones.len(), p0);

        // Idle at +40 ms (< 100 ms) with unchanged pose -> suppressed!
        assert!(
            sender
                .try_build_from_object_transforms(
                    t0 + Duration::from_millis(40),
                    40,
                    model,
                    false,
                    false,
                    &bind,
                    &bone_set,
                    &rest_obj,
                    &valid,
                    QUAT_IDENTITY,
                )
                .is_none(),
            "idle unchanged pose must wait for 10 Hz (100 ms)"
        );

        // Idle at +100 ms -> sends sparse DELTA (0 changed bones).
        let m_idle = sender
            .try_build_from_object_transforms(
                t0 + Duration::from_millis(100),
                100,
                model,
                false,
                false,
                &bind,
                &bone_set,
                &rest_obj,
                &valid,
                QUAT_IDENTITY,
            )
            .expect("10 Hz idle heartbeat");
        assert!(m_idle.is_delta());
        assert_eq!(m_idle.bones.len(), 0);

        // Moving: rotate bone 10 by 15 deg at +134 ms (34 ms after last send) -> sends at 30 Hz!
        let mut moved_lq = rest_lq.clone();
        moved_lq[10] = quat_from_axis_angle([0.0, 0.0, 1.0], 15f32.to_radians());
        let moved_obj = fk_from_local_trs(&parents, &moved_lq, &rest_lp);
        let m_move = sender
            .try_build_from_object_transforms(
                t0 + Duration::from_millis(134),
                134,
                model,
                true,
                false,
                &bind,
                &bone_set,
                &moved_obj,
                &valid,
                QUAT_IDENTITY,
            )
            .expect("30 Hz moving delta");
        assert!(m_move.is_delta());
        assert_eq!(m_move.bones.len(), 1);
        assert_eq!(m_move.bones[0].bone_idx, 10);

        // Advance through POSE_KEYFRAME_INTERVAL sends -> periodic KEYFRAME fires automatically.
        let mut saw_periodic_kf = false;
        let mut cur_t = t0 + Duration::from_millis(134);
        for step in 0..POSE_KEYFRAME_INTERVAL {
            cur_t += Duration::from_millis(34);
            let mut lq = rest_lq.clone();
            lq[10] = quat_from_axis_angle([0.0, 0.0, 1.0], (20 + step * 3) as f32 * 0.01745);
            let obj = fk_from_local_trs(&parents, &lq, &rest_lp);
            let msg = sender
                .try_build_from_object_transforms(
                    cur_t,
                    134 + (step as u32 + 1) * 34,
                    model,
                    true,
                    false,
                    &bind,
                    &bone_set,
                    &obj,
                    &valid,
                    QUAT_IDENTITY,
                )
                .expect("30 Hz packet");
            if msg.is_keyframe() {
                saw_periodic_kf = true;
                assert_eq!(msg.bones.len(), p0);
                break;
            }
        }
        assert!(saw_periodic_kf, "expected periodic KEYFRAME within POSE_KEYFRAME_INTERVAL");
    }

    // Minimal JSON parser for loading the real Jason/Lucia dump fixtures into a full wire round-trip test.
    fn load_real_fixture_bind_and_pose(file_name: &str) -> (u64, SkeletonBindModel, Vec<BoneTransform>) {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("crates")
            .join("gottwoapples-game")
            .join("tests")
            .join("fixtures")
            .join(file_name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()));
        let v: serde_json::Value = serde_json::from_str(&text).expect("parse fixture json");
        let model_str = v["model_hash"].as_str().expect("model_hash");
        let model_hash = u64::from_str_radix(model_str.trim_start_matches("0x"), 16).expect("hex");
        let part0_bones = v["part0_bones"].as_u64().expect("part0_bones") as usize;
        let bones_arr = v["bones"].as_array().expect("bones");
        let nb = bones_arr.len();

        let mut parents = vec![-1i16; nb];
        let mut q_bind = vec![QUAT_IDENTITY; nb];
        let mut p_bind = vec![[0.0f32; 3]; nb];
        let mut bind_valid = vec![false; nb];
        let mut reg_b = vec![BoneTransform::default(); nb];

        let arr3 = |val: &serde_json::Value| -> Vec3 {
            let a = val.as_array().unwrap();
            [
                a[0].as_f64().unwrap() as f32,
                a[1].as_f64().unwrap() as f32,
                a[2].as_f64().unwrap() as f32,
            ]
        };
        let arr4 = |val: &serde_json::Value| -> Quat {
            let a = val.as_array().unwrap();
            [
                a[0].as_f64().unwrap() as f32,
                a[1].as_f64().unwrap() as f32,
                a[2].as_f64().unwrap() as f32,
                a[3].as_f64().unwrap() as f32,
            ]
        };

        for bval in bones_arr {
            let idx = bval["index"].as_u64().unwrap() as usize;
            parents[idx] = bval["parent"].as_i64().unwrap() as i16;
            if let Some(rb) = bval.get("reg_b").filter(|x| !x.is_null()) {
                reg_b[idx] = BoneTransform {
                    quat: quat_normalize(arr4(&rb["quat"])),
                    pos: arr3(&rb["pos"]),
                };
            }
            if let Some(ib) = bval.get("inv_bind").filter(|x| !x.is_null()) {
                let c0 = arr3(&ib["c0"]);
                let c1 = arr3(&ib["c1"]);
                let c2 = arr3(&ib["c2"]);
                let c3 = arr3(&ib["c3"]);
                q_bind[idx] = bind_quat_from_inv(c0, c1, c2);
                p_bind[idx] = bind_pos_from_inv(c0, c1, c2, c3);
                bind_valid[idx] = true;
            }
        }

        let mut tag_map = HashMap::new();
        for kt in v["known_tags"].as_array().expect("known_tags") {
            tag_map.insert(
                kt["name"].as_str().unwrap().to_owned(),
                kt["bone_idx"].as_u64().unwrap() as i16,
            );
        }
        let mut pal = [-1i16; PALETTE_LEN];
        for (k, spec) in POSE_PALETTE_V1.iter().enumerate() {
            if let Some(&idx) = tag_map.get(spec.name) {
                pal[k] = idx;
            }
        }
        let bind = SkeletonBindModel::build_with_part0_and_validity(
            part0_bones,
            parents,
            q_bind,
            p_bind,
            bind_valid,
            pal,
        );
        (model_hash, bind, reg_b)
    }

    #[test]
    fn real_dump_fixtures_bone_set_encode_wire_roundtrip_and_pose_track_apply() {
        for (stand_file, jump_file) in [
            ("jason_standing.json", "jason_midjump.json"),
            ("lucia_standing.json", "lucia_midjump.json"),
        ] {
            let (model_stand, bind_stand, obj_stand) = load_real_fixture_bind_and_pose(stand_file);
            let (model_jump, bind_jump, obj_jump) = load_real_fixture_bind_and_pose(jump_file);
            assert_eq!(model_stand, model_jump);

            let bone_set = Part0BoneSet::from_bind(&bind_stand);
            let valid_stand = vec![true; obj_stand.len()];
            let valid_jump = vec![true; obj_jump.len()];

            let mut sender = PoseSender::new();
            let t0 = Instant::now();

            // 1. Keyframe from real standing dump -> wire Packet::encode/decode -> <= 1200 B!
            let kf = sender
                .try_build_from_object_transforms(
                    t0,
                    1000,
                    model_stand,
                    true,
                    false,
                    &bind_stand,
                    &bone_set,
                    &obj_stand,
                    &valid_stand,
                    QUAT_IDENTITY,
                )
                .expect("standing keyframe");
            assert!(kf.is_keyframe());
            assert!(kf.wire_packet_size() <= MAX_PACKET_SIZE);
            let kf_bytes = Packet {
                header: Header::new(PacketType::PlayerPose, 1, 0, 0, 1000),
                payload: Payload::PlayerPose(kf),
            }
            .encode()
            .expect("encode keyframe");
            assert!(kf_bytes.len() <= MAX_PACKET_SIZE);
            let Payload::PlayerPose(kf_dec) = Packet::decode(&kf_bytes).expect("decode kf").payload
            else {
                panic!("expected PlayerPose");
            };

            // 2. Sparse delta from real mid-jump dump 33 ms later -> wire encode/decode!
            let delta = sender
                .try_build_from_object_transforms(
                    t0 + Duration::from_millis(34),
                    1034,
                    model_jump,
                    true,
                    false,
                    &bind_jump,
                    &bone_set,
                    &obj_jump,
                    &valid_jump,
                    QUAT_IDENTITY,
                )
                .expect("midjump delta");
            assert!(delta.is_delta());
            assert!(delta.wire_packet_size() <= MAX_PACKET_SIZE);
            assert!(
                delta.bones.len() < bone_set.bone_indices.len(),
                "{jump_file}: sparse delta should omit unchanged bones"
            );
            let d_bytes = Packet {
                header: Header::new(PacketType::PlayerPose, 2, 0, 0, 1034),
                payload: Payload::PlayerPose(delta),
            }
            .encode()
            .expect("encode delta");
            assert!(d_bytes.len() <= MAX_PACKET_SIZE);
            let Payload::PlayerPose(d_dec) = Packet::decode(&d_bytes).expect("decode delta").payload
            else {
                panic!("expected PlayerPose");
            };

            // 3. Push both into receiver PoseTrack, sample at 1034 ms (midjump) and 1017 ms (halfway).
            let mut track = PoseTrack::new();
            assert_eq!(track.push(1000, &kf_dec, t0, None), PosePushOutcome::Added);
            assert_eq!(
                track.push(1034, &d_dec, t0 + Duration::from_millis(34), None),
                PosePushOutcome::Added
            );

            let sampled_jump = track.sample(1034.0).expect("sample jump");
            let mut local_frame = LocalPoseFrame::default();
            assert!(sampled_jump.decode_same_model_into(
                &bind_stand,
                model_stand,
                bone_set.bone_set_id,
                &mut local_frame,
            ));
            let posed = apply_exact_local_pose_pure(&bind_stand, &local_frame, &obj_stand, 1.0);

            // Every core bone must reproduce the real midjump dump tightly!
            for k in 0..30 {
                let b_raw = bind_jump.palette_bone_idx[k];
                if b_raw < 0 {
                    continue;
                }
                let b = b_raw as usize;
                let q_err = quat_angle_deg(posed[b].quat, obj_jump[b].quat);
                assert!(
                    q_err < 0.6,
                    "{stand_file}->{jump_file} core bone {} ({b}) wire round-trip quat err {q_err:.3}°",
                    POSE_PALETTE_V1[k].name
                );
            }

            // Midpoint sample (t_play = 1017 ms) should have pelvis Z strictly between stand and jump.
            let sampled_mid = track.sample(1017.0).expect("sample mid");
            let stand_dz = kf_dec.root.pelvis_delta_m[2];
            let jump_dz = d_dec.root.pelvis_delta_m[2];
            assert!(
                sampled_mid.root.pelvis_delta_m[2] > stand_dz + 0.05
                    && sampled_mid.root.pelvis_delta_m[2] < jump_dz - 0.05,
                "{stand_file}: midpoint pelvis dz={:.3} not between {stand_dz:.3} and {jump_dz:.3}",
                sampled_mid.root.pelvis_delta_m[2]
            );
        }
    }

    #[test]
    fn pose_track_never_interpolates_across_snap_and_requires_post_jump_keyframe() {
        let mut track = PoseTrack::new();
        let t0 = Instant::now();

        let q_pre_a = quat_from_axis_angle([0.0, 0.0, 1.0], 1.4); // ~80 deg Z
        let q_pre_b = quat_from_axis_angle([0.0, 0.0, 1.0], 1.5); // ~86 deg Z
        let q_post = quat_from_axis_angle([1.0, 0.0, 0.0], 0.2); // ~11 deg X

        let make_msg = |seq: u16, ts: u32, keyframe: bool, q1: Quat| PlayerPoseMsg {
            player_id: 2,
            pose_seq: seq,
            sender_timestamp_ms: ts,
            model_hash: 0x6b13_b6b4_3f95_9856,
            bone_set_id: 0x1122_3344,
            flags: if keyframe { pose_flag::KEYFRAME } else { 0 },
            root: RootPoseData {
                pelvis_bind_z_mm: 950,
                pelvis_delta_m: [0.0, 0.0, 0.0],
                root_quat: QUAT_IDENTITY,
            },
            bones: vec![
                BoneRotation::new(0, QUAT_IDENTITY),
                BoneRotation::new(1, q1),
            ],
            clothing_parts: Vec::new(),
        };

        assert_eq!(
            track.push(1000, &make_msg(1, 1000, true, q_pre_a), t0, None),
            PosePushOutcome::Added
        );
        assert_eq!(
            track.push(
                1033,
                &make_msg(2, 1033, false, q_pre_b),
                t0 + Duration::from_millis(33),
                None,
            ),
            PosePushOutcome::Added
        );
        assert!(track.sample(1016.0).is_some());

        // Snap detected at teleport PlayerState timestamp 1050 ms.
        track.reset_on_snap_after(Some(1050.0));
        assert!(track.is_empty());
        assert!(track.is_awaiting_keyframe());
        assert!(track.last_rx_at().is_none());
        assert!(track.sample(1016.0).is_none());
        assert!(track.sample(1050.0).is_none());

        // Late pre-jump keyframe (1040 < 1050 barrier) MUST be rejected.
        assert_eq!(
            track.push(
                1040,
                &make_msg(3, 1040, true, q_pre_b),
                t0 + Duration::from_millis(55),
                None,
            ),
            PosePushOutcome::DroppedOld
        );
        assert!(track.is_empty());
        assert!(track.is_awaiting_keyframe());

        // Post-jump non-keyframe DELTA (1066 >= 1050) MUST be rejected until a fresh KEYFRAME arrives.
        assert_eq!(
            track.push(
                1066,
                &make_msg(4, 1066, false, q_post),
                t0 + Duration::from_millis(66),
                None,
            ),
            PosePushOutcome::DroppedOld
        );
        assert!(track.is_empty());
        assert!(track.is_awaiting_keyframe());

        // Fresh post-jump KEYFRAME (1080 >= 1050) is accepted and clears the snap barrier.
        assert_eq!(
            track.push(
                1080,
                &make_msg(5, 1080, true, q_post),
                t0 + Duration::from_millis(80),
                None,
            ),
            PosePushOutcome::Added
        );
        assert!(!track.is_awaiting_keyframe());

        // Sampling before, at, or after the post-jump keyframe NEVER interpolates with pre-jump pose.
        for t_play in [1055.0, 1080.0, 1095.0] {
            let s = track.sample(t_play).expect("post-jump sample");
            let (_, got_q1) = s.bones.iter().copied().find(|(b, _)| *b == 1).unwrap();
            assert!(
                quat_angle_deg(got_q1, q_post) < 0.25,
                "t_play={t_play}: expected pure post-jump rotation, got err={:.3}°",
                quat_angle_deg(got_q1, q_post)
            );
            assert!(
                quat_angle_deg(got_q1, q_pre_a) > 60.0,
                "t_play={t_play}: leaked pre-jump rotation across snap!"
            );
        }

        // Distance-based reset without a PlayerState timestamp uses last unwrapped ts inclusively.
        track.reset_on_snap();
        assert!(track.is_empty());
        assert!(track.is_awaiting_keyframe());
        assert_eq!(
            track.push(
                1080,
                &make_msg(6, 1080, true, q_pre_a),
                t0 + Duration::from_millis(90),
                None,
            ),
            PosePushOutcome::DroppedOld
        );
        assert_eq!(
            track.push(
                1115,
                &make_msg(7, 1115, true, q_post),
                t0 + Duration::from_millis(115),
                None,
            ),
            PosePushOutcome::Added
        );
        assert!(!track.is_awaiting_keyframe());
    }

    #[test]
    fn pose_sender_reset_stream_baseline_forces_keyframe_after_teleport() {
        let (model_hash, bind, obj_stand) = load_real_fixture_bind_and_pose("jason_standing.json");
        let bone_set = Part0BoneSet::from_bind(&bind);
        let valid = vec![true; obj_stand.len()];

        let mut sender = PoseSender::new();
        let t0 = Instant::now();

        let kf1 = sender
            .try_build_from_object_transforms(
                t0,
                1000,
                model_hash,
                true,
                false,
                &bind,
                &bone_set,
                &obj_stand,
                &valid,
                QUAT_IDENTITY,
            )
            .expect("initial keyframe");
        assert!(kf1.is_keyframe());

        // Simulate local teleport: reset stream baseline -> immediately due & emits a KEYFRAME
        // with strictly monotonic pose_seq (never a delta against the pre-teleport spot).
        sender.reset_stream_baseline();
        assert!(sender.capture_due(t0 + Duration::from_millis(5)));
        let kf2 = sender
            .try_build_from_object_transforms(
                t0 + Duration::from_millis(5),
                1005,
                model_hash,
                false,
                false,
                &bind,
                &bone_set,
                &obj_stand,
                &valid,
                QUAT_IDENTITY,
            )
            .expect("post-teleport keyframe");
        assert!(kf2.is_keyframe());
        assert!(!kf2.is_delta());
        assert_eq!(kf2.pose_seq, kf1.pose_seq.wrapping_add(1));
    }
}
