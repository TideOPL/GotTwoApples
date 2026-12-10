//! Ped state types, 1:1 wire mapping to `gottwoapples-mp-proto::player::PlayerState`,
//! discrete-state transition/edge detection, and action state machines (air, aim, shots).
//!
//! Pure Rust logic with zero game memory access so every mapping, priority rule,
//! and edge detector is exhaustively unit-tested outside the game.

/// Maximum accepted value for `move_blend_ratio` (matches
/// `gottwoapples_mp_proto::player::MAX_MOVE_BLEND_RATIO`).
pub const MAX_MOVE_BLEND_RATIO: f32 = 10.0;

/// 1:1 mirror of `gottwoapples_mp_proto::player::pflag` bitmask constants.
pub mod ped_flag {
    /// Player is on foot.
    pub const ON_FOOT: u16 = 1 << 0;
    /// Player is inside a vehicle (`vehicle_net_id` and `seat` apply).
    pub const IN_VEHICLE: u16 = 1 << 1;
    /// Player is aiming a weapon.
    pub const AIMING: u16 = 1 << 2;
    /// Player is sprinting.
    pub const SPRINTING: u16 = 1 << 3;
    /// Player is swimming (surface or underwater).
    pub const SWIMMING: u16 = 1 << 4;
    /// Player is ragdolling.
    pub const RAGDOLL: u16 = 1 << 5;
    /// Player is dead.
    pub const DEAD: u16 = 1 << 6;
    /// Player is crouching / stealth stance.
    pub const CROUCHING: u16 = 1 << 7;
    /// Player is actively firing a weapon.
    pub const SHOOTING: u16 = 1 << 8;
    /// Player is airborne (jumping / falling).
    pub const IN_AIR: u16 = 1 << 9;
    /// Player is submerged underwater.
    pub const UNDER_WATER: u16 = 1 << 10;
}

/// Extended compact bitflags for all S4 B.3 P0/P1 discrete predicates read from
/// the local player ped or received for a remote player copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DiscreteFlags(pub u32);

impl DiscreteFlags {
    pub const JUMPING: u32 = 1 << 0;
    pub const FALLING: u32 = 1 << 1;
    pub const CLIMBING: u32 = 1 << 2;
    pub const VAULTING: u32 = 1 << 3;
    pub const RAGDOLL: u32 = 1 << 4;
    pub const AIMING: u32 = 1 << 5;
    pub const SHOOTING: u32 = 1 << 6;
    pub const RELOADING: u32 = 1 << 7;
    pub const MELEE: u32 = 1 << 8;
    pub const IN_COVER: u32 = 1 << 9;
    pub const COVER_FACING_LEFT: u32 = 1 << 10;
    pub const ENTERING_VEHICLE: u32 = 1 << 11;
    pub const EXITING_VEHICLE: u32 = 1 << 12;
    pub const SWIMMING: u32 = 1 << 13;
    pub const UNDER_WATER: u32 = 1 << 14;
    pub const SPRINTING: u32 = 1 << 15;
    pub const IN_AIR: u32 = 1 << 16;
    pub const DEAD: u32 = 1 << 17;
    pub const EMOTE: u32 = 1 << 18;
    pub const PARACHUTING: u32 = 1 << 19;

    /// Empty flag set.
    pub const EMPTY: Self = Self(0);

    #[inline]
    pub const fn contains(self, bit: u32) -> bool {
        (self.0 & bit) != 0
    }

    #[inline]
    pub fn set(&mut self, bit: u32, on: bool) {
        if on {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }

    #[inline]
    pub const fn with(self, bit: u32) -> Self {
        Self(self.0 | bit)
    }

    /// Reconstructs [`DiscreteFlags`] from wire `pflag` bits and a
    /// [`PedDiscreteState`].
    pub const fn from_wire(flags: u16, state: PedDiscreteState) -> Self {
        let mut bits = 0u32;
        if flags & ped_flag::RAGDOLL != 0 {
            bits |= Self::RAGDOLL;
        }
        if flags & ped_flag::AIMING != 0 {
            bits |= Self::AIMING;
        }
        if flags & ped_flag::SHOOTING != 0 {
            bits |= Self::SHOOTING;
        }
        if flags & ped_flag::SWIMMING != 0 {
            bits |= Self::SWIMMING;
        }
        if flags & ped_flag::UNDER_WATER != 0 {
            bits |= Self::UNDER_WATER;
        }
        if flags & ped_flag::SPRINTING != 0 {
            bits |= Self::SPRINTING;
        }
        if flags & ped_flag::IN_AIR != 0 {
            bits |= Self::IN_AIR;
        }
        if flags & ped_flag::DEAD != 0 {
            bits |= Self::DEAD;
        }
        bits |= match state {
            PedDiscreteState::Cover => Self::IN_COVER,
            PedDiscreteState::Melee => Self::MELEE,
            PedDiscreteState::Reload => Self::RELOADING,
            PedDiscreteState::Climbing => Self::CLIMBING,
            PedDiscreteState::Vaulting => Self::VAULTING,
            PedDiscreteState::Jumping => Self::JUMPING,
            PedDiscreteState::Falling => Self::FALLING,
            PedDiscreteState::Swimming => Self::SWIMMING,
            PedDiscreteState::EnteringVehicle => Self::ENTERING_VEHICLE,
            PedDiscreteState::ExitingVehicle => Self::EXITING_VEHICLE,
            PedDiscreteState::Emote => Self::EMOTE,
            PedDiscreteState::Ragdoll => Self::RAGDOLL,
            PedDiscreteState::Dead => Self::DEAD,
            PedDiscreteState::Aiming => Self::AIMING,
            PedDiscreteState::Parachuting => Self::PARACHUTING,
            PedDiscreteState::Idle
            | PedDiscreteState::Walk
            | PedDiscreteState::Run
            | PedDiscreteState::Sprint
            | PedDiscreteState::Crouch
            | PedDiscreteState::InVehicle => 0,
        };
        Self(bits)
    }
}

/// 1:1 mirror of `gottwoapples_mp_proto::player::PlayerDiscreteState` (`u16` on the wire).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum PedDiscreteState {
    #[default]
    Idle = 0,
    Walk = 1,
    Run = 2,
    Sprint = 3,
    Crouch = 4,
    Cover = 5,
    Melee = 6,
    Reload = 7,
    Climbing = 8,
    Vaulting = 9,
    Jumping = 10,
    Falling = 11,
    Swimming = 12,
    EnteringVehicle = 13,
    ExitingVehicle = 14,
    InVehicle = 15,
    Emote = 16,
    Ragdoll = 17,
    Dead = 18,
    Aiming = 19,
    Parachuting = 20,
}

impl PedDiscreteState {
    /// Converts a wire `u16` discriminant into [`PedDiscreteState`].
    pub const fn from_u16(v: u16) -> Option<Self> {
        Some(match v {
            0 => Self::Idle,
            1 => Self::Walk,
            2 => Self::Run,
            3 => Self::Sprint,
            4 => Self::Crouch,
            5 => Self::Cover,
            6 => Self::Melee,
            7 => Self::Reload,
            8 => Self::Climbing,
            9 => Self::Vaulting,
            10 => Self::Jumping,
            11 => Self::Falling,
            12 => Self::Swimming,
            13 => Self::EnteringVehicle,
            14 => Self::ExitingVehicle,
            15 => Self::InVehicle,
            16 => Self::Emote,
            17 => Self::Ragdoll,
            18 => Self::Dead,
            19 => Self::Aiming,
            20 => Self::Parachuting,
            _ => return None,
        })
    }

    /// Wire `u16` discriminant matching `PlayerDiscreteState as u16`.
    #[inline]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }
}

/// Verified 1.0.2.1 4-gait MoveBlendRatio classification (S4 B.3 / `loco2/rvas-proposed.json`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PedGait {
    #[default]
    Idle = 0,
    /// `0.101..=1.0`
    Walk = 1,
    /// `1.001..=1.5`
    Brisk = 2,
    /// `1.501..=2.0`
    Run = 3,
    /// `2.001..=3.0`
    Sprint = 4,
}

impl PedGait {
    /// Verified engine MBR threshold constants (`loco2/rvas-proposed.json:114-118`).
    pub const WALK_MIN_MBR: f32 = 0.101;
    pub const BRISK_MIN_MBR: f32 = 1.001;
    pub const RUN_MIN_MBR: f32 = 1.501;
    pub const SPRINT_MIN_MBR: f32 = 2.001;
    pub const MAX_MBR: f32 = 3.0;

    /// Classifies a live MoveBlendRatio (`0.0..=3.0`) into its engine gait band.
    #[inline]
    pub fn from_mbr(mbr: f32) -> Self {
        if !mbr.is_finite() || mbr < Self::WALK_MIN_MBR {
            Self::Idle
        } else if mbr < Self::BRISK_MIN_MBR {
            Self::Walk
        } else if mbr < Self::RUN_MIN_MBR {
            Self::Brisk
        } else if mbr < Self::SPRINT_MIN_MBR {
            Self::Run
        } else {
            Self::Sprint
        }
    }

    /// Canonical representative MoveBlendRatio for this gait.
    #[inline]
    pub const fn representative_mbr(self) -> f32 {
        match self {
            Self::Idle => 0.0,
            Self::Walk => 1.0,
            Self::Brisk => 1.25,
            Self::Run => 2.0,
            Self::Sprint => 3.0,
        }
    }
}

/// Verified 1.0.2.1 locomotion stance (`get_ped_loco_comp` `+0x14` / `+0x18`, S4 B.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PedStance {
    #[default]
    Standing = 0,
    Crouch = 1,
    Stealth = 2,
    Alert = 3,
    Prone = 4,
}

impl PedStance {
    /// Resolves stance from locomotion `(current, target)` words (`target` leads).
    pub fn from_loco_words(current: u32, target: u32) -> Option<Self> {
        [target, current].into_iter().find_map(Self::from_u32)
    }

    pub const fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            0 => Self::Standing,
            1 => Self::Crouch,
            2 => Self::Stealth,
            3 => Self::Alert,
            4 => Self::Prone,
            _ => return None,
        })
    }

    #[inline]
    pub const fn is_crouching(self) -> bool {
        matches!(self, Self::Crouch | Self::Stealth | Self::Prone)
    }
}

/// Optional emote / scripted animation playback descriptor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct EmoteState {
    pub clip_dict_hash: u32,
    pub clip_hash: u32,
    pub looped: bool,
    pub upper_body: bool,
    pub hold_last: bool,
    pub seq: u8,
}

impl EmoteState {
    #[inline]
    pub const fn is_active(&self) -> bool {
        self.clip_dict_hash != 0 && self.clip_hash != 0
    }
}

/// Kind of climb/vault takeoff event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ClimbKind {
    #[default]
    Climb = 0,
    Vault = 1,
}

/// Timestamped one-shot takeoff snapshot for jump / climb / vault playback at
/// the remote player's exact take-off position and heading.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TakeoffEvent {
    pub kind: TakeoffKind,
    /// Take-off world position `[x, y, z]` in metres.
    pub pos: [f32; 3],
    /// Take-off heading in degrees.
    pub heading_deg: f32,
    /// Monotonic event timestamp (ms) used to deduplicate one-shot playback.
    pub timestamp_ms: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TakeoffKind {
    Jump,
    Climb,
    Vault,
}

/// 1:1 field-for-field mirror of `gottwoapples_mp_proto::player::PlayerState`.
///
/// `gottwoapples-game` stays dependency-free from `gottwoapples-mp-proto`, so
/// callers that link both crates map directly between `WirePlayerState` and
/// `PlayerState` with zero loss or guesswork.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WirePlayerState {
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading_deg: f32,
    pub move_blend_ratio: f32,
    pub model_hash: u64,
    pub weapon_hash: u32,
    pub flags: u16,
    pub vehicle_net_id: u32,
    pub seat: u8,
    pub state_id: PedDiscreteState,
    pub aim_target: Option<[f32; 3]>,
}

impl WirePlayerState {
    /// Mirrors `gottwoapples_mp_proto::player::PlayerState::is_valid`.
    pub fn is_valid(&self) -> bool {
        let valid_pos = |p: &[f32; 3]| p.iter().all(|v| v.is_finite() && v.abs() <= 100_000.0);
        let valid_vel = |v: &[f32; 3]| v.iter().all(|c| c.is_finite() && c.abs() <= 1_000.0);
        valid_pos(&self.pos)
            && valid_vel(&self.vel)
            && self.heading_deg.is_finite()
            && self.move_blend_ratio.is_finite()
            && (0.0..=MAX_MOVE_BLEND_RATIO).contains(&self.move_blend_ratio)
            && self.aim_target.is_none_or(|t| valid_pos(&t))
    }

    #[inline]
    pub const fn has_flag(&self, bit: u16) -> bool {
        (self.flags & bit) != 0
    }

    #[inline]
    pub const fn in_vehicle(&self) -> bool {
        self.has_flag(ped_flag::IN_VEHICLE)
    }
}

/// Derives the single highest-priority [`PedDiscreteState`] from live flags,
/// gait/MBR, vehicle occupancy, and stance.
pub fn derive_discrete_state(
    discrete: DiscreteFlags,
    on_foot: bool,
    mbr: f32,
    stance: PedStance,
) -> PedDiscreteState {
    if discrete.contains(DiscreteFlags::DEAD) {
        return PedDiscreteState::Dead;
    }
    if discrete.contains(DiscreteFlags::RAGDOLL) {
        return PedDiscreteState::Ragdoll;
    }
    if discrete.contains(DiscreteFlags::ENTERING_VEHICLE) {
        return PedDiscreteState::EnteringVehicle;
    }
    if discrete.contains(DiscreteFlags::EXITING_VEHICLE) {
        return PedDiscreteState::ExitingVehicle;
    }
    if !on_foot {
        return PedDiscreteState::InVehicle;
    }
    if discrete.contains(DiscreteFlags::PARACHUTING) {
        return PedDiscreteState::Parachuting;
    }
    if discrete.contains(DiscreteFlags::VAULTING) {
        return PedDiscreteState::Vaulting;
    }
    if discrete.contains(DiscreteFlags::CLIMBING) {
        return PedDiscreteState::Climbing;
    }
    if discrete.contains(DiscreteFlags::JUMPING) {
        return PedDiscreteState::Jumping;
    }
    if discrete.contains(DiscreteFlags::FALLING) {
        return PedDiscreteState::Falling;
    }
    if discrete.contains(DiscreteFlags::SWIMMING) || discrete.contains(DiscreteFlags::UNDER_WATER) {
        return PedDiscreteState::Swimming;
    }
    if discrete.contains(DiscreteFlags::RELOADING) {
        return PedDiscreteState::Reload;
    }
    if discrete.contains(DiscreteFlags::MELEE) {
        return PedDiscreteState::Melee;
    }
    if discrete.contains(DiscreteFlags::IN_COVER) {
        return PedDiscreteState::Cover;
    }
    if discrete.contains(DiscreteFlags::AIMING) || discrete.contains(DiscreteFlags::SHOOTING) {
        return PedDiscreteState::Aiming;
    }
    if discrete.contains(DiscreteFlags::EMOTE) {
        return PedDiscreteState::Emote;
    }
    if stance.is_crouching() {
        return PedDiscreteState::Crouch;
    }
    if discrete.contains(DiscreteFlags::SPRINTING) {
        return PedDiscreteState::Sprint;
    }
    match PedGait::from_mbr(mbr) {
        PedGait::Idle => PedDiscreteState::Idle,
        PedGait::Walk | PedGait::Brisk => PedDiscreteState::Walk,
        PedGait::Run => PedDiscreteState::Run,
        PedGait::Sprint => PedDiscreteState::Sprint,
    }
}

/// Builds the compact 16-bit wire `pflag` mask from live local ped fields.
pub const fn build_wire_flags(
    on_foot: bool,
    discrete: DiscreteFlags,
    stance: PedStance,
) -> u16 {
    let mut f = if on_foot {
        ped_flag::ON_FOOT
    } else {
        ped_flag::IN_VEHICLE
    };
    if discrete.contains(DiscreteFlags::AIMING) {
        f |= ped_flag::AIMING;
    }
    if discrete.contains(DiscreteFlags::SPRINTING) {
        f |= ped_flag::SPRINTING;
    }
    if discrete.contains(DiscreteFlags::SWIMMING) {
        f |= ped_flag::SWIMMING;
    }
    if discrete.contains(DiscreteFlags::RAGDOLL) {
        f |= ped_flag::RAGDOLL;
    }
    if discrete.contains(DiscreteFlags::DEAD) {
        f |= ped_flag::DEAD;
    }
    if stance.is_crouching() {
        f |= ped_flag::CROUCHING;
    }
    if discrete.contains(DiscreteFlags::SHOOTING) {
        f |= ped_flag::SHOOTING;
    }
    if discrete.contains(DiscreteFlags::IN_AIR)
        || discrete.contains(DiscreteFlags::JUMPING)
        || discrete.contains(DiscreteFlags::FALLING)
    {
        f |= ped_flag::IN_AIR;
    }
    if discrete.contains(DiscreteFlags::UNDER_WATER) {
        f |= ped_flag::UNDER_WATER;
    }
    f
}

/// Minimum upward vertical velocity (m/s) while `IN_AIR` on foot that proves a jump
/// take-off even if `PED::IS_PED_JUMPING` stays false (e.g., standing jumps in-game).
pub const INFERRED_JUMP_MIN_VZ_MPS: f32 = 1.2;

/// Returns `true` when an on-foot ped is airborne with clear upward take-off velocity
/// and is not climbing, vaulting, ragdolling, swimming, or dead.
#[inline]
pub fn is_upward_air_jump(on_foot: bool, discrete: DiscreteFlags, vel_z: f32) -> bool {
    on_foot
        && discrete.contains(DiscreteFlags::IN_AIR)
        && vel_z.is_finite()
        && vel_z > INFERRED_JUMP_MIN_VZ_MPS
        && !discrete.contains(DiscreteFlags::CLIMBING)
        && !discrete.contains(DiscreteFlags::VAULTING)
        && !discrete.contains(DiscreteFlags::RAGDOLL)
        && !discrete.contains(DiscreteFlags::SWIMMING)
        && !discrete.contains(DiscreteFlags::UNDER_WATER)
        && !discrete.contains(DiscreteFlags::DEAD)
}

/// Snapshot of the local player ped read by [`crate::ped::read_local_player`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LocalPedState {
    /// Raw `CPed*` pointer.
    pub entity: u64,
    /// Engine ECS entity ID (`[ped + 0x9C]`).
    pub entity_id: u32,
    /// World position `[x, y, z]` in metres.
    pub pos: [f32; 3],
    /// RAGE heading in degrees `[0.0, 360.0)` (CCW from +Y).
    pub heading_deg: f32,
    /// Engine world-space velocity `[vx, vy, vz]` in m/s (`GET_ENTITY_SPEED_VECTOR`,
    /// never a finite difference).
    pub vel: [f32; 3],
    /// Live MoveBlendRatio (`0.0..=3.0`).
    pub move_blend_ratio: f32,
    /// Classified gait band derived from `move_blend_ratio`.
    pub gait: PedGait,
    /// `true` when on foot; `false` when seated in `vehicle_ptr`.
    pub on_foot: bool,
    /// Live `CVehicle*` pointer when seated (`0` on foot).
    pub vehicle_ptr: u64,
    /// Normalized seat index (`0` = driver/pilot, `1+` = passenger).
    pub seat: u8,
    /// Current health (`CHealthComponent + 0x40`).
    pub health: f32,
    /// Max health (`CHealthComponent + 0x38`).
    pub max_health: f32,
    /// Total armour across zones (`PED::_GET_PED_TOTAL_ARMOUR`, `0.0` if unread).
    pub armour: f32,
    /// Current/target locomotion stance (`0..=4`).
    pub stance: PedStance,
    /// Wire-compatible `pflag` bitmask.
    pub flags: u16,
    /// Full S4 B.3 P0/P1 discrete predicate bitmask.
    pub discrete_flags: DiscreteFlags,
    /// Raw result of `PED::IS_PED_JUMPING` before upward-air inference (for diagnostics).
    pub native_jumping: bool,
    /// `true` when `DiscreteFlags::JUMPING` was inferred from `IN_AIR` + upward `vel[2]`.
    pub inferred_jumping: bool,
    /// Highest-priority wire [`PedDiscreteState`].
    pub state_id: PedDiscreteState,
    /// 64-bit ped appearance model hash (`[[ped + 0x20] + 0x60]`).
    pub model_hash: u64,
    /// Equipped weapon hash (`0` = unarmed / normalized human unarmed).
    pub weapon_hash: u32,
    /// Optional world-space aim target when aiming or firing.
    pub aim_target: Option<[f32; 3]>,
    /// Optional emote state (when supplied or tracked by the caller).
    pub emote: Option<EmoteState>,
}

impl LocalPedState {
    /// Health fraction in `0.0..=1.0`, or `None` if `max_health <= 0`.
    #[inline]
    pub fn health_fraction(&self) -> Option<f32> {
        (self.max_health.is_finite() && self.max_health > 0.0 && self.health.is_finite())
            .then(|| (self.health / self.max_health).clamp(0.0, 1.0))
    }

    /// Maps this local game reading 1:1 into a [`WirePlayerState`] (matching
    /// `gottwoapples_mp_proto::player::PlayerState`).
    pub fn to_wire_state(&self, vehicle_net_id: u32) -> WirePlayerState {
        let clamped_mbr = if self.move_blend_ratio.is_finite() {
            self.move_blend_ratio.clamp(0.0, MAX_MOVE_BLEND_RATIO)
        } else {
            0.0
        };
        let heading_deg = if self.heading_deg.is_finite() {
            self.heading_deg.rem_euclid(360.0)
        } else {
            0.0
        };
        WirePlayerState {
            pos: self.pos,
            vel: self.vel,
            heading_deg,
            move_blend_ratio: clamped_mbr,
            model_hash: self.model_hash,
            weapon_hash: self.weapon_hash,
            flags: self.flags,
            vehicle_net_id: if self.on_foot { 0 } else { vehicle_net_id },
            seat: if self.on_foot { 0 } else { self.seat },
            state_id: self.state_id,
            aim_target: self.aim_target,
        }
    }
}

/// Target state applied to a remote player's copy ped by
/// [`crate::ped::apply_copy_movement`] and [`crate::ped::apply_discrete_state`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RemotePedTarget {
    /// Target world position `[x, y, z]` in metres.
    pub pos: [f32; 3],
    /// Remote engine velocity `[vx, vy, vz]` in m/s.
    pub vel: [f32; 3],
    /// Target heading in degrees `[0.0, 360.0)`.
    pub heading_deg: f32,
    /// Remote MoveBlendRatio (`0.0..=3.0`).
    pub move_blend_ratio: f32,
    /// Ped appearance model hash.
    pub model_hash: u64,
    /// Equipped weapon hash (`0` = unarmed).
    pub weapon_hash: u32,
    /// Wire `pflag` bitmask.
    pub flags: u16,
    /// Full S4 B.3 discrete flags.
    pub discrete_flags: DiscreteFlags,
    /// High-level wire discrete state.
    pub state_id: PedDiscreteState,
    /// Desired stance.
    pub stance: PedStance,
    /// Local copy `CVehicle*` pointer when entering or seated in a vehicle (`0` = none).
    pub vehicle_ptr: u64,
    /// Vehicle network ID from the wire packet (`0` = none).
    pub vehicle_net_id: u32,
    /// Target seat index (`0` = driver/pilot, `1+` = passenger).
    pub seat: u8,
    /// World-space aim target when aiming/shooting.
    pub aim_target: Option<[f32; 3]>,
    /// Optional health fraction (`0.0..=1.0`) to mirror onto the copy.
    pub health_fraction: Option<f32>,
    /// Optional emote state to play/stop.
    pub emote: Option<EmoteState>,
    /// True if the interpolation layer detected a remote teleport/spawn jump.
    pub snapped: bool,
    /// Optional explicit timestamped take-off event for jump/climb/vault.
    pub takeoff: Option<TakeoffEvent>,
    /// Monotonic wrapping shot counter (for mirrored `damage = 0` bullet replay).
    pub shot_count: u16,
    /// Monotonic frame / sample timestamp in milliseconds.
    pub timestamp_ms: f64,
    /// Age of this remote sample in seconds (guards stale shot replay).
    pub state_age_s: f32,
}

impl RemotePedTarget {
    /// Constructs a [`RemotePedTarget`] 1:1 from a wire [`WirePlayerState`].
    pub fn from_wire_state(w: &WirePlayerState, timestamp_ms: f64) -> Self {
        let discrete_flags = DiscreteFlags::from_wire(w.flags, w.state_id);
        let stance = if w.has_flag(ped_flag::CROUCHING) || w.state_id == PedDiscreteState::Crouch {
            PedStance::Crouch
        } else {
            PedStance::Standing
        };
        Self {
            pos: w.pos,
            vel: w.vel,
            heading_deg: w.heading_deg,
            move_blend_ratio: w.move_blend_ratio,
            model_hash: w.model_hash,
            weapon_hash: w.weapon_hash,
            flags: w.flags,
            discrete_flags,
            state_id: w.state_id,
            stance,
            vehicle_ptr: 0,
            vehicle_net_id: w.vehicle_net_id,
            seat: w.seat,
            aim_target: w.aim_target,
            health_fraction: None,
            emote: None,
            snapped: false,
            takeoff: None,
            shot_count: 0,
            timestamp_ms,
            state_age_s: 0.0,
        }
    }

    /// Maps back into a [`WirePlayerState`] (round-trip invariant).
    pub fn to_wire_state(&self) -> WirePlayerState {
        WirePlayerState {
            pos: self.pos,
            vel: self.vel,
            heading_deg: self.heading_deg,
            move_blend_ratio: self.move_blend_ratio,
            model_hash: self.model_hash,
            weapon_hash: self.weapon_hash,
            flags: self.flags,
            vehicle_net_id: self.vehicle_net_id,
            seat: self.seat,
            state_id: self.state_id,
            aim_target: self.aim_target,
        }
    }

    #[inline]
    pub const fn on_foot(&self) -> bool {
        (self.flags & ped_flag::IN_VEHICLE) == 0
            && !matches!(self.state_id, PedDiscreteState::InVehicle)
    }
}

// ---------------------------------------------------------------------------
// Pure discrete-state transition & one-shot event detection
// ---------------------------------------------------------------------------

/// Discrete action/state transition detected between `prev` and `next`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiscreteEvent {
    /// One-shot jump triggered at the take-off position and heading.
    Jump {
        pos: [f32; 3],
        heading_deg: f32,
        timestamp_ms: f64,
    },
    /// One-shot climb or vault triggered at the ledge take-off position and heading.
    Climb {
        kind: ClimbKind,
        pos: [f32; 3],
        heading_deg: f32,
        timestamp_ms: f64,
    },
    /// Entered ragdoll state.
    RagdollStart { timestamp_ms: f64 },
    /// Exited ragdoll state.
    RagdollEnd,
    /// Entered reload state (edge).
    ReloadStart,
    /// Melee swing / combat attack edge.
    MeleeStart,
    /// Entered cover.
    CoverEnter {
        facing_left: bool,
        pos: [f32; 3],
        heading_deg: f32,
    },
    /// Exited cover.
    CoverExit,
    /// Started entering a vehicle or snapped directly into a seat.
    VehicleEnter {
        vehicle_ptr: u64,
        seat: u8,
        animated: bool,
    },
    /// Changed seat inside the same vehicle.
    VehicleSeatChange { vehicle_ptr: u64, seat: u8 },
    /// Started exiting or exited a vehicle.
    VehicleExit { animated: bool },
    /// Stance changed (stand/crouch/stealth/alert/prone).
    StanceChanged(PedStance),
    /// Emote started or updated.
    EmoteStart(EmoteState),
    /// Active emote stopped.
    EmoteStop,
    /// Player died.
    Died,
    /// Player revived / respawned alive.
    Revived,
}

/// Pure edge & one-shot event detector comparing `prev` and `next`.
///
/// Handles both flag edges (`DiscreteFlags` / `state_id`) and explicit
/// timestamped [`TakeoffEvent`]s (so a jump/climb/vault with a new timestamp is
/// emitted exactly once at its recorded take-off position & heading, never
/// re-fired on subsequent frames with the same timestamp).
pub fn detect_discrete_transitions(
    prev: &RemotePedTarget,
    next: &RemotePedTarget,
) -> Vec<DiscreteEvent> {
    let mut events = Vec::new();

    let prev_dead = prev.discrete_flags.contains(DiscreteFlags::DEAD)
        || (prev.flags & ped_flag::DEAD) != 0
        || prev.state_id == PedDiscreteState::Dead;
    let next_dead = next.discrete_flags.contains(DiscreteFlags::DEAD)
        || (next.flags & ped_flag::DEAD) != 0
        || next.state_id == PedDiscreteState::Dead;

    if next_dead && !prev_dead {
        events.push(DiscreteEvent::Died);
        return events;
    }
    if !next_dead && prev_dead {
        events.push(DiscreteEvent::Revived);
    }

    // Ragdoll rising/falling edge.
    let prev_rag = prev.discrete_flags.contains(DiscreteFlags::RAGDOLL)
        || (prev.flags & ped_flag::RAGDOLL) != 0
        || prev.state_id == PedDiscreteState::Ragdoll;
    let next_rag = next.discrete_flags.contains(DiscreteFlags::RAGDOLL)
        || (next.flags & ped_flag::RAGDOLL) != 0
        || next.state_id == PedDiscreteState::Ragdoll;
    if next_rag && !prev_rag {
        events.push(DiscreteEvent::RagdollStart {
            timestamp_ms: next.timestamp_ms,
        });
    } else if !next_rag && prev_rag {
        events.push(DiscreteEvent::RagdollEnd);
    }

    // Vehicle enter / exit / seat change.
    let prev_entering = prev.discrete_flags.contains(DiscreteFlags::ENTERING_VEHICLE)
        || prev.state_id == PedDiscreteState::EnteringVehicle;
    let next_entering = next.discrete_flags.contains(DiscreteFlags::ENTERING_VEHICLE)
        || next.state_id == PedDiscreteState::EnteringVehicle;
    let prev_exiting = prev.discrete_flags.contains(DiscreteFlags::EXITING_VEHICLE)
        || prev.state_id == PedDiscreteState::ExitingVehicle;
    let next_exiting = next.discrete_flags.contains(DiscreteFlags::EXITING_VEHICLE)
        || next.state_id == PedDiscreteState::ExitingVehicle;
    let prev_in_veh = !prev.on_foot();
    let next_in_veh = !next.on_foot();

    if next_entering && !prev_entering && next.vehicle_ptr != 0 {
        events.push(DiscreteEvent::VehicleEnter {
            vehicle_ptr: next.vehicle_ptr,
            seat: next.seat,
            animated: true,
        });
    } else if next_in_veh && !prev_in_veh && next.vehicle_ptr != 0 {
        events.push(DiscreteEvent::VehicleEnter {
            vehicle_ptr: next.vehicle_ptr,
            seat: next.seat,
            animated: false,
        });
    } else if next_in_veh && prev_in_veh && next.vehicle_ptr != 0 {
        if next.vehicle_ptr != prev.vehicle_ptr {
            events.push(DiscreteEvent::VehicleEnter {
                vehicle_ptr: next.vehicle_ptr,
                seat: next.seat,
                animated: false,
            });
        } else if next.seat != prev.seat {
            events.push(DiscreteEvent::VehicleSeatChange {
                vehicle_ptr: next.vehicle_ptr,
                seat: next.seat,
            });
        }
    }

    if next_exiting && !prev_exiting {
        events.push(DiscreteEvent::VehicleExit { animated: true });
    } else if !next_in_veh && prev_in_veh && !next_exiting {
        events.push(DiscreteEvent::VehicleExit { animated: false });
    }

    if !next.on_foot() {
        return events;
    }

    // Timestamped one-shot jump / climb / vault events (takeoff pos/heading).
    // When `next.takeoff` is present, its kind is already owned by the timestamped
    // one-shot path so the fallback flag-edge detector below cannot double-fire on
    // the frame where interpolated `state_id` catches up to the takeoff event.
    let explicit_takeoff_kind = next.takeoff.map(|to| to.kind);
    let explicit_takeoff_emitted = if let Some(to) = next.takeoff {
        let is_new = prev
            .takeoff
            .is_none_or(|p| (p.timestamp_ms - to.timestamp_ms).abs() > 1e-3 || p.kind != to.kind);
        if is_new && !next_rag {
            match to.kind {
                TakeoffKind::Jump => events.push(DiscreteEvent::Jump {
                    pos: to.pos,
                    heading_deg: to.heading_deg,
                    timestamp_ms: to.timestamp_ms,
                }),
                TakeoffKind::Climb => events.push(DiscreteEvent::Climb {
                    kind: ClimbKind::Climb,
                    pos: to.pos,
                    heading_deg: to.heading_deg,
                    timestamp_ms: to.timestamp_ms,
                }),
                TakeoffKind::Vault => events.push(DiscreteEvent::Climb {
                    kind: ClimbKind::Vault,
                    pos: to.pos,
                    heading_deg: to.heading_deg,
                    timestamp_ms: to.timestamp_ms,
                }),
            }
            true
        } else {
            false
        }
    } else {
        false
    };

    if !explicit_takeoff_emitted && !next_rag {
        let prev_climb = prev.discrete_flags.contains(DiscreteFlags::CLIMBING)
            || prev.discrete_flags.contains(DiscreteFlags::VAULTING)
            || matches!(
                prev.state_id,
                PedDiscreteState::Climbing | PedDiscreteState::Vaulting
            );
        let next_vault = next.discrete_flags.contains(DiscreteFlags::VAULTING)
            || next.state_id == PedDiscreteState::Vaulting;
        let next_climb = next.discrete_flags.contains(DiscreteFlags::CLIMBING)
            || next.state_id == PedDiscreteState::Climbing;
        let next_any_climb = next_climb || next_vault;

        let climb_owned_by_takeoff = matches!(
            explicit_takeoff_kind,
            Some(TakeoffKind::Climb | TakeoffKind::Vault)
        );
        let jump_owned_by_takeoff = matches!(explicit_takeoff_kind, Some(TakeoffKind::Jump));

        if next_any_climb && !prev_climb && !climb_owned_by_takeoff {
            events.push(DiscreteEvent::Climb {
                kind: if next_vault {
                    ClimbKind::Vault
                } else {
                    ClimbKind::Climb
                },
                pos: next.pos,
                heading_deg: next.heading_deg,
                timestamp_ms: next.timestamp_ms,
            });
        } else if !next_any_climb {
            let prev_jump = prev.discrete_flags.contains(DiscreteFlags::JUMPING)
                || prev.state_id == PedDiscreteState::Jumping;
            let next_jump = next.discrete_flags.contains(DiscreteFlags::JUMPING)
                || next.state_id == PedDiscreteState::Jumping;
            let prev_fall = prev.discrete_flags.contains(DiscreteFlags::FALLING)
                || prev.state_id == PedDiscreteState::Falling;
            let prev_upward_air =
                is_upward_air_jump(prev.on_foot(), prev.discrete_flags, prev.vel[2]);
            let next_upward_air =
                is_upward_air_jump(next.on_foot(), next.discrete_flags, next.vel[2]);
            // In RAGE, `TASK_CLIMB` shares `CTaskJump`, so `IS_PED_CLIMBING`/`IS_PED_VAULTING`
            // can clear a frame before `IS_PED_JUMPING`; ignore `Climb/Vault -> Jumping`.
            let explicit_jump_edge = next_jump && !prev_jump && !prev_climb;
            let inferred_jump_edge =
                next_upward_air && !prev_upward_air && !prev_jump && !prev_climb && !prev_fall;
            if (explicit_jump_edge || inferred_jump_edge) && !jump_owned_by_takeoff {
                events.push(DiscreteEvent::Jump {
                    pos: next.pos,
                    heading_deg: next.heading_deg,
                    timestamp_ms: next.timestamp_ms,
                });
            }
        }
    }

    // Reload edge.
    let prev_reload = prev.discrete_flags.contains(DiscreteFlags::RELOADING)
        || prev.state_id == PedDiscreteState::Reload;
    let next_reload = next.discrete_flags.contains(DiscreteFlags::RELOADING)
        || next.state_id == PedDiscreteState::Reload;
    if next_reload && !prev_reload && !next_rag {
        events.push(DiscreteEvent::ReloadStart);
    }

    // Melee edge.
    let prev_melee = prev.discrete_flags.contains(DiscreteFlags::MELEE)
        || prev.state_id == PedDiscreteState::Melee;
    let next_melee = next.discrete_flags.contains(DiscreteFlags::MELEE)
        || next.state_id == PedDiscreteState::Melee;
    if next_melee && !prev_melee && !next_rag {
        events.push(DiscreteEvent::MeleeStart);
    }

    // Cover enter / exit.
    let prev_cover = prev.discrete_flags.contains(DiscreteFlags::IN_COVER)
        || prev.state_id == PedDiscreteState::Cover;
    let next_cover = next.discrete_flags.contains(DiscreteFlags::IN_COVER)
        || next.state_id == PedDiscreteState::Cover;
    if next_cover && !prev_cover && !next_rag {
        events.push(DiscreteEvent::CoverEnter {
            facing_left: next.discrete_flags.contains(DiscreteFlags::COVER_FACING_LEFT),
            pos: next.pos,
            heading_deg: next.heading_deg,
        });
    } else if !next_cover && prev_cover {
        events.push(DiscreteEvent::CoverExit);
    }

    // Stance change.
    if next.stance != prev.stance {
        events.push(DiscreteEvent::StanceChanged(next.stance));
    }

    // Emote start / change / stop.
    match (prev.emote.filter(EmoteState::is_active), next.emote.filter(EmoteState::is_active)) {
        (None, Some(e)) => events.push(DiscreteEvent::EmoteStart(e)),
        (Some(p), Some(n))
            if p.seq != n.seq || p.clip_dict_hash != n.clip_dict_hash || p.clip_hash != n.clip_hash =>
        {
            events.push(DiscreteEvent::EmoteStart(n));
        }
        (Some(_), None) => events.push(DiscreteEvent::EmoteStop),
        _ => {}
    }

    events
}

// ---------------------------------------------------------------------------
// Ragdoll retrigger, shot planning, aiming SM, and air tracker (ported from sync.rs)
// ---------------------------------------------------------------------------

/// Minimum interval (ms) between ragdoll retriggers when remote stays ragdolled.
pub const RAGDOLL_RETRIGGER_MS: f64 = 1200.0;

/// Returns `true` if the copy should be knocked back into ragdoll while the
/// remote player is still ragdolling and the copy recovered too early.
#[inline]
pub fn should_retrigger_ragdoll(
    sender_ragdoll: bool,
    copy_ragdoll: Option<bool>,
    since_trigger_ms: Option<f64>,
) -> bool {
    sender_ragdoll
        && copy_ragdoll == Some(false)
        && since_trigger_ms.is_none_or(|t| t >= RAGDOLL_RETRIGGER_MS)
}

/// Normalizes a weapon hash so `0` and human-unarmed (`0x5595784F`) both map to `0`.
#[inline]
pub const fn normalize_weapon_hash(hash: u32, unarmed_hash: u32) -> u32 {
    let u = if unarmed_hash != 0 {
        unarmed_hash
    } else {
        crate::ped::rvas::HASH_WEAPON_UNARMED_HUMAN
    };
    if hash == 0 || hash == u { 0 } else { hash }
}

pub const MAX_SHOT_BURST_DROP: u16 = 8;
pub const MAX_SHOTS_PER_FRAME: u16 = 4;
pub const MAX_SHOT_AGE_S: f32 = 1.0;
pub const MIN_BULLET_LEN_M: f32 = 1.0;
pub const EXTENDED_BULLET_LEN_M: f32 = 20.0;
pub const WEAPON_MUZZLE_OFFSET_M: f32 = 0.35;
pub const FALLBACK_MUZZLE_UP_M: f32 = 0.45;
pub const FALLBACK_MUZZLE_FWD_M: f32 = 0.80;
pub const MAX_MUZZLE_PED_DIST_M: f32 = 3.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShotBatch {
    pub spawn: u16,
    pub dropped: u16,
}

/// Decides how many mirrored (`damage = 0`) bullets to spawn this frame.
pub fn plan_peer_shots(prev_shots: u16, cur_shots: u16, state_age_s: f32, armed: bool) -> ShotBatch {
    let delta = cur_shots.wrapping_sub(prev_shots);
    if delta == 0 {
        return ShotBatch::default();
    }
    if !armed
        || !state_age_s.is_finite()
        || state_age_s > MAX_SHOT_AGE_S
        || delta > MAX_SHOT_BURST_DROP
    {
        return ShotBatch {
            spawn: 0,
            dropped: delta,
        };
    }
    let spawn = delta.min(MAX_SHOTS_PER_FRAME);
    ShotBatch {
        spawn,
        dropped: delta - spawn,
    }
}

/// Computes `(start, end, used_weapon_entity)` for `SHOOT_SINGLE_BULLET_BETWEEN_COORDS`.
pub fn compute_bullet_segment(
    muzzle_opt: Option<[f32; 3]>,
    copy_pos: [f32; 3],
    copy_up: [f32; 3],
    copy_fwd: [f32; 2],
    aim_at: [f32; 3],
) -> Option<([f32; 3], [f32; 3], bool)> {
    if !copy_pos.iter().all(|v| v.is_finite())
        || !copy_up.iter().all(|v| v.is_finite())
        || !aim_at.iter().all(|v| v.is_finite())
    {
        return None;
    }
    let valid_muzzle = muzzle_opt.filter(|m| {
        m.iter().all(|v| v.is_finite())
            && ((m[0] - copy_pos[0]).powi(2)
                + (m[1] - copy_pos[1]).powi(2)
                + (m[2] - copy_pos[2]).powi(2))
            .sqrt()
                <= MAX_MUZZLE_PED_DIST_M
    });
    let fallback_dir = {
        let len = copy_fwd[0].hypot(copy_fwd[1]);
        if len > 1e-4 {
            [copy_fwd[0] / len, copy_fwd[1] / len, 0.0]
        } else {
            [0.0, 1.0, 0.0]
        }
    };
    let (start, dir, used_wep) = if let Some(wep) = valid_muzzle {
        let dx = aim_at[0] - wep[0];
        let dy = aim_at[1] - wep[1];
        let dz = aim_at[2] - wep[2];
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        let dir = if len > 1e-3 {
            [dx / len, dy / len, dz / len]
        } else {
            fallback_dir
        };
        let start = [
            wep[0] + dir[0] * WEAPON_MUZZLE_OFFSET_M,
            wep[1] + dir[1] * WEAPON_MUZZLE_OFFSET_M,
            wep[2] + dir[2] * WEAPON_MUZZLE_OFFSET_M,
        ];
        (start, dir, true)
    } else {
        let base = [
            copy_pos[0] + copy_up[0] * FALLBACK_MUZZLE_UP_M,
            copy_pos[1] + copy_up[1] * FALLBACK_MUZZLE_UP_M,
            copy_pos[2] + copy_up[2] * FALLBACK_MUZZLE_UP_M,
        ];
        let dx = aim_at[0] - base[0];
        let dy = aim_at[1] - base[1];
        let dz = aim_at[2] - base[2];
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        let dir = if len > 1e-3 {
            [dx / len, dy / len, dz / len]
        } else {
            fallback_dir
        };
        let start = [
            base[0] + dir[0] * FALLBACK_MUZZLE_FWD_M,
            base[1] + dir[1] * FALLBACK_MUZZLE_FWD_M,
            base[2] + dir[2] * FALLBACK_MUZZLE_FWD_M,
        ];
        (start, dir, false)
    };
    let seg_len = ((aim_at[0] - start[0]).powi(2)
        + (aim_at[1] - start[1]).powi(2)
        + (aim_at[2] - start[2]).powi(2))
    .sqrt();
    let end = if seg_len < MIN_BULLET_LEN_M {
        [
            start[0] + dir[0] * EXTENDED_BULLET_LEN_M,
            start[1] + dir[1] * EXTENDED_BULLET_LEN_M,
            start[2] + dir[2] * EXTENDED_BULLET_LEN_M,
        ]
    } else {
        aim_at
    };
    Some((start, end, used_wep))
}

// ---------------------------------------------------------------------------
// Aiming state machine (`TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD`, cmd 0x54)
// ---------------------------------------------------------------------------

pub const CMD_ID_GO_WHILE_AIMING: u32 = 0x54;
pub const AIM_RELEASE_GRACE_FRAMES: u8 = 12;
pub const AIM_FIRE_HOLD_MS: f64 = 350.0;
pub const AIM_RENEW_MIN_FRAMES: u64 = 6;
pub const AIM_STATUS_MIN_AGE_FRAMES: u64 = 2;
pub const AIM_DIR_COS_THRESH: f32 = 0.94;
pub const AIM_MOVE_DIR_COS_THRESH: f32 = 0.906;
pub const AIM_STAND_SPEED_MPS: f32 = 0.35;
pub const AIM_RUN_SPEED_MPS: f32 = 2.4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AimInput {
    pub frame: u64,
    pub now_ms: f64,
    pub enabled: bool,
    pub on_foot: bool,
    pub armed: bool,
    pub blocked: bool,
    pub remote_aiming: bool,
    pub just_fired: bool,
    pub here: [f32; 3],
    pub target_pos: [f32; 3],
    pub vel: [f32; 3],
    pub aim_at: [f32; 3],
    pub task_ended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AimAction {
    None,
    Hold,
    Issue {
        go_coord: [f32; 3],
        aim_coord: [f32; 3],
        move_blend: f32,
        target_speed_mps: f32,
    },
    ClearToWalk,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AimPlan {
    pub action: AimAction,
    pub active: bool,
    pub live_speed_mps: Option<f32>,
    pub standing: bool,
    pub status_restart: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AimStateMachine {
    active: bool,
    grace_left: u8,
    fire_hold_until_ms: f64,
    last_issue_frame: u64,
    last_aim_dir: [f32; 3],
    last_move_dir: [f32; 2],
    last_move_class: u8,
    stand_nudge: bool,
}

impl AimStateMachine {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub const fn needs_status_check(&self, frame: u64) -> bool {
        self.active && frame.saturating_sub(self.last_issue_frame) >= AIM_STATUS_MIN_AGE_FRAMES
    }

    pub fn step(&mut self, i: &AimInput) -> AimPlan {
        let in_grace = if i.remote_aiming {
            self.grace_left = AIM_RELEASE_GRACE_FRAMES;
            true
        } else if self.grace_left > 0 {
            self.grace_left -= 1;
            true
        } else {
            false
        };
        if i.just_fired && i.armed && i.on_foot && !i.blocked {
            self.fire_hold_until_ms = i.now_ms + AIM_FIRE_HOLD_MS;
        }

        let want_aim = i.enabled
            && i.on_foot
            && i.armed
            && !i.blocked
            && (in_grace || i.now_ms < self.fire_hold_until_ms)
            && i.aim_at.iter().all(|v| v.is_finite());

        if !want_aim {
            let was = self.active;
            self.active = false;
            self.stand_nudge = false;
            if !i.on_foot || i.blocked || !i.enabled {
                self.grace_left = 0;
                self.fire_hold_until_ms = 0.0;
            }
            let action = if was && i.on_foot && !i.blocked {
                AimAction::ClearToWalk
            } else {
                AimAction::None
            };
            return AimPlan {
                action,
                active: false,
                live_speed_mps: None,
                standing: false,
                status_restart: false,
            };
        }

        let speed = i.vel[0].hypot(i.vel[1]);
        let move_class: u8 = if speed < AIM_STAND_SPEED_MPS {
            0
        } else if speed < AIM_RUN_SPEED_MPS {
            1
        } else {
            2
        };
        let standing = move_class == 0;

        let aim_dir = {
            let dx = i.aim_at[0] - i.here[0];
            let dy = i.aim_at[1] - i.here[1];
            let dz = i.aim_at[2] - i.here[2];
            let len = (dx * dx + dy * dy + dz * dz).sqrt();
            if len > 1e-3 {
                [dx / len, dy / len, dz / len]
            } else {
                [0.0, 1.0, 0.0]
            }
        };
        let move_dir = if !standing && speed > 1e-3 {
            [i.vel[0] / speed, i.vel[1] / speed]
        } else {
            [0.0, 0.0]
        };

        let age = i.frame.saturating_sub(self.last_issue_frame);
        let status_restart = self.active && i.task_ended && age >= AIM_STATUS_MIN_AGE_FRAMES;
        let aim_dot = self.last_aim_dir[0] * aim_dir[0]
            + self.last_aim_dir[1] * aim_dir[1]
            + self.last_aim_dir[2] * aim_dir[2];
        let move_dot = self.last_move_dir[0] * move_dir[0] + self.last_move_dir[1] * move_dir[1];
        let changed = aim_dot < AIM_DIR_COS_THRESH
            || move_class != self.last_move_class
            || (!standing && self.last_move_class != 0 && move_dot < AIM_MOVE_DIR_COS_THRESH);
        let need_issue = !self.active || status_restart || (age >= AIM_RENEW_MIN_FRAMES && changed);

        if need_issue {
            if standing && status_restart {
                self.stand_nudge = !self.stand_nudge;
            } else if !standing {
                self.stand_nudge = false;
            }
            let (go_coord, move_blend) = if standing {
                let go = if self.stand_nudge {
                    let xy = aim_dir[0].hypot(aim_dir[1]);
                    let (ax, ay) = if xy > 1e-3 {
                        (aim_dir[0] / xy, aim_dir[1] / xy)
                    } else {
                        (0.0, 1.0)
                    };
                    [i.here[0] + ax * 0.5, i.here[1] + ay * 0.5, i.here[2]]
                } else {
                    i.here
                };
                (go, 0.0)
            } else {
                let lead = (1.5 * speed).max(3.0);
                let go = [
                    i.target_pos[0] + move_dir[0] * lead,
                    i.target_pos[1] + move_dir[1] * lead,
                    i.target_pos[2],
                ];
                (go, if move_class == 1 { 1.0 } else { 2.0 })
            };
            self.active = true;
            self.last_issue_frame = i.frame;
            self.last_aim_dir = aim_dir;
            self.last_move_dir = move_dir;
            self.last_move_class = move_class;
            AimPlan {
                action: AimAction::Issue {
                    go_coord,
                    aim_coord: i.aim_at,
                    move_blend,
                    target_speed_mps: if standing { 0.0 } else { speed },
                },
                active: true,
                live_speed_mps: Some(if standing { 0.0 } else { speed }),
                standing,
                status_restart,
            }
        } else {
            AimPlan {
                action: AimAction::Hold,
                active: true,
                live_speed_mps: Some(if standing { 0.0 } else { speed }),
                standing,
                status_restart: false,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Jump / climb / vault / fall tracker (`TASK_JUMP` 0x70, `TASK_CLIMB` 0x13)
// ---------------------------------------------------------------------------

pub const CMD_ID_JUMP: u32 = 0x70;
pub const CMD_ID_CLIMB: u32 = 0x13;
pub const AIR_ENGAGE_FRAMES: u64 = 12;
pub const AIR_TRIGGER_MAX_DIST_M: f32 = 2.5;
pub const AIR_TIMEOUT_MS: f64 = 1800.0;
pub const AIR_FALL_TIMEOUT_MS: f64 = 4000.0;
pub const AIR_XY_CONVERGE_MIN_M: f32 = 0.8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AirInput {
    pub frame: u64,
    pub now_ms: f64,
    pub enabled: bool,
    pub on_foot: bool,
    pub blocked: bool,
    pub jump_edge: Option<([f32; 3], f32)>,
    pub climb_edge: Option<(ClimbKind, [f32; 3], f32)>,
    pub remote_discrete: DiscreteFlags,
    pub here: [f32; 3],
    pub copy_jumping: bool,
    pub copy_climbing_or_vaulting: bool,
    pub copy_falling: bool,
    pub copy_in_air: bool,
    pub has_task_jump: bool,
    pub has_task_climb: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AirAction {
    None,
    TriggerJump {
        align_pos: [f32; 3],
        align_heading_deg: f32,
    },
    TriggerClimb {
        align_pos: [f32; 3],
        align_heading_deg: f32,
        kind: ClimbKind,
    },
    TrackXyOnly,
    FallbackXyz,
    Landed,
}

/// Outcome recorded on a frame that carried a `jump_edge` (for receiver jump diagnostics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JumpEdgeStatus {
    /// `TASK_JUMP` was selected (`AirAction::TriggerJump`).
    Triggered,
    /// Fell back to smooth XYZ air tracking instead of `TASK_JUMP` (with reason).
    Fallback(&'static str),
    /// Jump edge was blocked / ignored (with reason).
    Blocked(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AirPlan {
    pub action: AirAction,
    pub entered_fallback: bool,
    /// Diagnostic disposition when `AirInput::jump_edge` was `Some(..)`.
    pub jump_edge_status: Option<JumpEdgeStatus>,
    /// Distance (m) between `here` and `align_pos` when `AirInput::jump_edge` was `Some(..)`.
    pub jump_edge_dist_m: Option<f32>,
}

impl AirPlan {
    #[inline]
    pub const fn active(&self) -> bool {
        !matches!(self.action, AirAction::None | AirAction::Landed)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum AirMode {
    #[default]
    Grounded,
    Jump {
        started_frame: u64,
        started_ms: f64,
        engaged: bool,
        fallback: bool,
    },
    Climb {
        started_frame: u64,
        started_ms: f64,
        kind: ClimbKind,
        engaged: bool,
        fallback: bool,
    },
    Fall {
        started_frame: u64,
        started_ms: f64,
        engaged: bool,
        fallback: bool,
    },
}

/// Per-copy receiver state machine driving `TASK_JUMP` / `TASK_CLIMB` at
/// take-off pose, engagement monitoring, 12-frame fallback, and clean landing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AirTracker {
    mode: AirMode,
}

impl AirTracker {
    pub fn reset(&mut self) {
        self.mode = AirMode::Grounded;
    }

    #[inline]
    pub const fn is_active(&self) -> bool {
        !matches!(self.mode, AirMode::Grounded)
    }

    fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    }

    pub fn step(&mut self, i: &AirInput) -> AirPlan {
        let jump_dist = i.jump_edge.map(|(p, _)| Self::dist3(i.here, p));
        let mut jump_edge_status: Option<JumpEdgeStatus> = None;
        if !i.enabled || !i.on_foot || i.blocked {
            self.mode = AirMode::Grounded;
            if i.jump_edge.is_some() {
                let reason = if !i.on_foot {
                    "not_on_foot"
                } else if i.blocked {
                    "ragdoll_or_busy"
                } else {
                    "disabled_or_swimming"
                };
                jump_edge_status = Some(JumpEdgeStatus::Blocked(reason));
            }
            return AirPlan {
                action: AirAction::None,
                entered_fallback: false,
                jump_edge_status,
                jump_edge_dist_m: jump_dist,
            };
        }

        // 1. Climb / vault trigger takes priority over plain jump (can interrupt Jump/Fall,
        //    but never re-triggers while an active Climb/Vault is already running).
        if let Some((kind, align_pos, align_heading_deg)) = i.climb_edge
            && !matches!(self.mode, AirMode::Climb { .. })
        {
            let climb_jump_status = i
                .jump_edge
                .map(|_| JumpEdgeStatus::Blocked("climb_priority"));
            let dist = Self::dist3(i.here, align_pos);
            if i.has_task_climb
                && dist <= AIR_TRIGGER_MAX_DIST_M
                && align_pos.iter().all(|v| v.is_finite())
                && align_heading_deg.is_finite()
            {
                self.mode = AirMode::Climb {
                    started_frame: i.frame,
                    started_ms: i.now_ms,
                    kind,
                    engaged: false,
                    fallback: false,
                };
                return AirPlan {
                    action: AirAction::TriggerClimb {
                        align_pos,
                        align_heading_deg,
                        kind,
                    },
                    entered_fallback: false,
                    jump_edge_status: climb_jump_status,
                    jump_edge_dist_m: jump_dist,
                };
            }
            self.mode = AirMode::Climb {
                started_frame: i.frame,
                started_ms: i.now_ms,
                kind,
                engaged: false,
                fallback: true,
            };
            return AirPlan {
                action: AirAction::FallbackXyz,
                entered_fallback: true,
                jump_edge_status: climb_jump_status,
                jump_edge_dist_m: jump_dist,
            };
        }

        // 2. Jump trigger at take-off pos/heading (once per jump; never re-triggers mid-jump).
        if let Some((align_pos, align_heading_deg)) = i.jump_edge {
            match self.mode {
                AirMode::Climb { .. } => {
                    jump_edge_status = Some(JumpEdgeStatus::Blocked("in_climb_mode"));
                }
                AirMode::Jump { .. } => {
                    jump_edge_status = Some(JumpEdgeStatus::Blocked("in_jump_mode"));
                }
                AirMode::Grounded | AirMode::Fall { .. } => {
                    let dist = jump_dist.unwrap_or_else(|| Self::dist3(i.here, align_pos));
                    let finite =
                        align_pos.iter().all(|v| v.is_finite()) && align_heading_deg.is_finite();
                    if !i.has_task_jump {
                        self.mode = AirMode::Jump {
                            started_frame: i.frame,
                            started_ms: i.now_ms,
                            engaged: false,
                            fallback: true,
                        };
                        return AirPlan {
                            action: AirAction::FallbackXyz,
                            entered_fallback: true,
                            jump_edge_status: Some(JumpEdgeStatus::Fallback("no_task_jump_rva")),
                            jump_edge_dist_m: Some(dist),
                        };
                    }
                    if !finite {
                        jump_edge_status = Some(JumpEdgeStatus::Blocked("non_finite"));
                    } else if dist > AIR_TRIGGER_MAX_DIST_M {
                        self.mode = AirMode::Jump {
                            started_frame: i.frame,
                            started_ms: i.now_ms,
                            engaged: false,
                            fallback: true,
                        };
                        return AirPlan {
                            action: AirAction::FallbackXyz,
                            entered_fallback: false,
                            jump_edge_status: Some(JumpEdgeStatus::Fallback("too_far")),
                            jump_edge_dist_m: Some(dist),
                        };
                    } else if i.copy_jumping {
                        jump_edge_status = Some(JumpEdgeStatus::Blocked("copy_jumping"));
                    } else if i.copy_in_air {
                        jump_edge_status = Some(JumpEdgeStatus::Blocked("copy_in_air"));
                    } else {
                        self.mode = AirMode::Jump {
                            started_frame: i.frame,
                            started_ms: i.now_ms,
                            engaged: false,
                            fallback: false,
                        };
                        return AirPlan {
                            action: AirAction::TriggerJump {
                                align_pos,
                                align_heading_deg,
                            },
                            entered_fallback: false,
                            jump_edge_status: Some(JumpEdgeStatus::Triggered),
                            jump_edge_dist_m: Some(dist),
                        };
                    }
                }
            }
        }

        // 3. Passive fall (stepped off a ledge/roof without jumping or climbing).
        if matches!(self.mode, AirMode::Grounded)
            && i.remote_discrete.contains(DiscreteFlags::FALLING)
            && !i.remote_discrete.contains(DiscreteFlags::JUMPING)
            && !i.remote_discrete.contains(DiscreteFlags::CLIMBING)
            && !i.remote_discrete.contains(DiscreteFlags::VAULTING)
        {
            self.mode = AirMode::Fall {
                started_frame: i.frame,
                started_ms: i.now_ms,
                engaged: i.copy_falling || i.copy_in_air,
                fallback: false,
            };
        }

        // 4. Monitor active air mode.
        match self.mode {
            AirMode::Grounded => AirPlan {
                action: AirAction::None,
                entered_fallback: false,
                jump_edge_status,
                jump_edge_dist_m: jump_dist,
            },
            AirMode::Jump {
                started_frame,
                started_ms,
                mut engaged,
                mut fallback,
            } => {
                let copy_air = i.copy_jumping || i.copy_in_air;
                let remote_air = i.remote_discrete.contains(DiscreteFlags::JUMPING)
                    || i.remote_discrete.contains(DiscreteFlags::IN_AIR)
                    || i.remote_discrete.contains(DiscreteFlags::FALLING);
                if copy_air {
                    engaged = true;
                }
                let elapsed_f = i.frame.saturating_sub(started_frame);
                let elapsed_ms = i.now_ms - started_ms;
                if elapsed_ms >= AIR_TIMEOUT_MS
                    || (engaged && !copy_air && !remote_air)
                    || (fallback && !remote_air)
                    || (!engaged && !fallback && elapsed_f >= AIR_ENGAGE_FRAMES && !remote_air)
                {
                    self.mode = AirMode::Grounded;
                    return AirPlan {
                        action: AirAction::Landed,
                        entered_fallback: false,
                        jump_edge_status,
                        jump_edge_dist_m: jump_dist,
                    };
                }
                let mut entered_fallback = false;
                if !engaged && !fallback && elapsed_f >= AIR_ENGAGE_FRAMES && remote_air {
                    fallback = true;
                    entered_fallback = true;
                }
                self.mode = AirMode::Jump {
                    started_frame,
                    started_ms,
                    engaged,
                    fallback,
                };
                AirPlan {
                    action: if fallback {
                        AirAction::FallbackXyz
                    } else {
                        AirAction::TrackXyOnly
                    },
                    entered_fallback,
                    jump_edge_status,
                    jump_edge_dist_m: jump_dist,
                }
            }
            AirMode::Climb {
                started_frame,
                started_ms,
                kind,
                mut engaged,
                mut fallback,
            } => {
                let copy_climb = i.copy_climbing_or_vaulting || i.copy_in_air;
                let remote_climb = i.remote_discrete.contains(DiscreteFlags::CLIMBING)
                    || i.remote_discrete.contains(DiscreteFlags::VAULTING)
                    || i.remote_discrete.contains(DiscreteFlags::IN_AIR);
                if copy_climb {
                    engaged = true;
                }
                let elapsed_f = i.frame.saturating_sub(started_frame);
                let elapsed_ms = i.now_ms - started_ms;
                if elapsed_ms >= AIR_TIMEOUT_MS
                    || (engaged && !copy_climb && !remote_climb)
                    || (fallback && !remote_climb)
                    || (!engaged && !fallback && elapsed_f >= AIR_ENGAGE_FRAMES && !remote_climb)
                {
                    self.mode = AirMode::Grounded;
                    return AirPlan {
                        action: AirAction::Landed,
                        entered_fallback: false,
                        jump_edge_status,
                        jump_edge_dist_m: jump_dist,
                    };
                }
                let mut entered_fallback = false;
                if !engaged && !fallback && elapsed_f >= AIR_ENGAGE_FRAMES && remote_climb {
                    fallback = true;
                    entered_fallback = true;
                }
                self.mode = AirMode::Climb {
                    started_frame,
                    started_ms,
                    kind,
                    engaged,
                    fallback,
                };
                AirPlan {
                    action: if fallback {
                        AirAction::FallbackXyz
                    } else {
                        AirAction::TrackXyOnly
                    },
                    entered_fallback,
                    jump_edge_status,
                    jump_edge_dist_m: jump_dist,
                }
            }
            AirMode::Fall {
                started_frame,
                started_ms,
                mut engaged,
                mut fallback,
            } => {
                let copy_fall = i.copy_falling || i.copy_in_air;
                let remote_fall = i.remote_discrete.contains(DiscreteFlags::FALLING)
                    || i.remote_discrete.contains(DiscreteFlags::IN_AIR);
                if copy_fall {
                    engaged = true;
                }
                let elapsed_f = i.frame.saturating_sub(started_frame);
                let elapsed_ms = i.now_ms - started_ms;
                if elapsed_ms >= AIR_FALL_TIMEOUT_MS || (!remote_fall && !copy_fall) {
                    self.mode = AirMode::Grounded;
                    return AirPlan {
                        action: AirAction::Landed,
                        entered_fallback: false,
                        jump_edge_status,
                        jump_edge_dist_m: jump_dist,
                    };
                }
                let mut entered_fallback = false;
                if !engaged && !fallback && elapsed_f >= AIR_ENGAGE_FRAMES && remote_fall {
                    fallback = true;
                    entered_fallback = true;
                }
                self.mode = AirMode::Fall {
                    started_frame,
                    started_ms,
                    engaged,
                    fallback,
                };
                AirPlan {
                    action: if fallback {
                        AirAction::FallbackXyz
                    } else {
                        AirAction::TrackXyOnly
                    },
                    entered_fallback,
                    jump_edge_status,
                    jump_edge_dist_m: jump_dist,
                }
            }
        }
    }
}
