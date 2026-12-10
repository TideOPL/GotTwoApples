// SPDX-License-Identifier: GPL-3.0-or-later
//! Unreliable 30 Hz player state packet (`PlayerState`, `PlayerStateMsg`, `PlayerDiscreteState`).

use crate::wire::{Reader, Writer, valid_pos, valid_vel};
use crate::{DecodeError, EncodeError};

/// Maximum accepted value for [`PlayerState::move_blend_ratio`].
pub const MAX_MOVE_BLEND_RATIO: f32 = 10.0;

/// Bit flags for [`PlayerState::flags`].
pub mod pflag {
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
    /// Wire-only flag indicating an optional `aim_target` 3D world position follows.
    pub(crate) const HAS_AIM_TARGET: u16 = 1 << 15;
}

/// High-level discrete locomotion / task state of a player (`u16` on the wire).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum PlayerDiscreteState {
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

impl PlayerDiscreteState {
    /// Converts a wire `u16` into a [`PlayerDiscreteState`].
    pub fn from_u16(v: u16) -> Option<Self> {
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
}

/// Unreliable 30 Hz player kinematic & action state, relayed immediately by the server.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayerState {
    /// World position `(x, y, z)` in metres.
    pub pos: [f32; 3],
    /// Engine linear velocity `(vx, vy, vz)` in m/s (real engine velocity, not finite diff).
    pub vel: [f32; 3],
    /// Heading in degrees.
    pub heading_deg: f32,
    /// Move-blend ratio / gait (typically `0.0` idle, `1.0` walk, `2.0` run, `3.0` sprint).
    pub move_blend_ratio: f32,
    /// Ped model hash (64-bit game hash).
    pub model_hash: u64,
    /// Equipped weapon hash (`0` = unarmed).
    pub weapon_hash: u32,
    /// [`pflag`] bitmask (on foot, in vehicle, aiming, sprinting, swimming, ragdoll, dead, ...).
    pub flags: u16,
    /// Network id of the vehicle the player occupies (`0` = none).
    pub vehicle_net_id: u32,
    /// Seat index inside `vehicle_net_id` (`0` = driver/pilot, `1+` = passenger).
    pub seat: u8,
    /// High-level discrete locomotion / animation state.
    pub state_id: PlayerDiscreteState,
    /// Optional world-space aim target when aiming/shooting.
    pub aim_target: Option<[f32; 3]>,
}

impl PlayerState {
    /// Fixed wire size without `aim_target`.
    pub const BASE_SIZE: usize = 53;
    /// Wire size when `aim_target` is present.
    pub const MAX_SIZE: usize = Self::BASE_SIZE + 12;

    /// Returns `true` if the player state has all finite, in-bounds numbers.
    pub fn is_valid(&self) -> bool {
        valid_pos(&self.pos)
            && valid_vel(&self.vel)
            && self.heading_deg.is_finite()
            && self.move_blend_ratio.is_finite()
            && (0.0..=MAX_MOVE_BLEND_RATIO).contains(&self.move_blend_ratio)
            && self.aim_target.is_none_or(|t| valid_pos(&t))
    }

    /// Returns `true` if `bit` from [`pflag`] is set.
    #[inline]
    pub fn has_flag(&self, bit: u16) -> bool {
        self.flags & bit != 0
    }

    /// Returns `true` if the player is seated in a known vehicle.
    #[inline]
    pub fn in_vehicle(&self) -> bool {
        self.has_flag(pflag::IN_VEHICLE)
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if !self.is_valid() {
            return Err(EncodeError::InvalidValue("invalid player state fields"));
        }
        let wire_flags = (self.flags & !pflag::HAS_AIM_TARGET)
            | if self.aim_target.is_some() { pflag::HAS_AIM_TARGET } else { 0 };
        w.f32s(&self.pos)?;
        w.f32s(&self.vel)?;
        w.f32(self.heading_deg)?;
        w.f32(self.move_blend_ratio)?;
        w.u64(self.model_hash)
            .u32(self.weapon_hash)
            .u16(wire_flags)
            .u32(self.vehicle_net_id)
            .u8(self.seat)
            .u16(self.state_id as u16);
        if let Some(target) = &self.aim_target {
            w.f32s(target)?;
        }
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let pos = r.pos()?;
        let vel = r.vel()?;
        let heading_deg = r.f32()?;
        let move_blend_ratio = r.f32()?;
        if !(0.0..=MAX_MOVE_BLEND_RATIO).contains(&move_blend_ratio) {
            return Err(DecodeError::Malformed("move_blend_ratio out of bounds"));
        }
        let model_hash = r.u64()?;
        let weapon_hash = r.u32()?;
        let raw_flags = r.u16()?;
        let vehicle_net_id = r.u32()?;
        let seat = r.u8()?;
        let state_raw = r.u16()?;
        let state_id = PlayerDiscreteState::from_u16(state_raw)
            .ok_or(DecodeError::Malformed("unknown player discrete state"))?;
        let aim_target = if raw_flags & pflag::HAS_AIM_TARGET != 0 {
            Some(r.pos()?)
        } else {
            None
        };
        let flags = raw_flags & !pflag::HAS_AIM_TARGET;
        Ok(Self {
            pos,
            vel,
            heading_deg,
            move_blend_ratio,
            model_hash,
            weapon_hash,
            flags,
            vehicle_net_id,
            seat,
            state_id,
            aim_target,
        })
    }
}

/// Wire packet payload for `PKT_PLAYER_STATE`: identifies the player and their [`PlayerState`].
///
/// Clients send `player_id = 0` (or their assigned id); the server stamps the authoritative
/// sender `player_id` when relaying to other clients.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayerStateMsg {
    pub player_id: u16,
    pub state: PlayerState,
}

impl PlayerStateMsg {
    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        w.u16(self.player_id);
        self.state.write(w)
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let player_id = r.u16()?;
        let state = PlayerState::read(r)?;
        Ok(Self { player_id, state })
    }
}
