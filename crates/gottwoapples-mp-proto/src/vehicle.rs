// SPDX-License-Identifier: GPL-3.0-or-later
//! Unreliable 30 Hz vehicle & aircraft state packet (`VehicleState`, `VehicleClass`,
//! `DriverInputs`, `AircraftControls`, and ported v2 `VehicleRadio`).

use crate::wire::{Reader, Writer, finite3, valid_pos, valid_vel, validate_and_normalize_quat};
use crate::{DecodeError, EncodeError, MAX_ANG_SPEED};

/// Periodic car radio heartbeat while radio is ON (ms), ported from v2 (`src/coop/cars.rs:59-64`).
pub const RADIO_HEARTBEAT_ON_MS: f64 = 2500.0;
/// Periodic car radio heartbeat while radio is OFF (ms), ported from v2 (`src/coop/cars.rs:59-64`).
pub const RADIO_HEARTBEAT_OFF_MS: f64 = 5000.0;
/// Song timestamp discontinuity that triggers an immediate radio send (ms), ported from v2.
pub const RADIO_TIME_JUMP_MS: i64 = 1500;

/// [`VehicleRadio::flags`] bit: car radio is powered on.
pub const RADIO_ENABLED: u8 = 1 << 0;
/// [`VehicleRadio::flags`] bit: music track fields (`track_list_hash`, `track_sound_hash`,
/// `track_time_ms`) are valid.
pub const RADIO_HAS_TRACK: u8 = 1 << 1;

/// Highest valid siren state level (`0` = off, `1..=5` = active emergency patterns).
pub const MAX_SIREN_STATE: u8 = 5;

/// Bit flags for [`VehicleState::flags`].
pub mod vflag {
    /// Engine is running.
    pub const ENGINE_ON: u16 = 1 << 0;
    /// Low-beam headlights are on.
    pub const LIGHTS: u16 = 1 << 1;
    /// High-beam headlights are on.
    pub const HIGH_BEAMS: u16 = 1 << 2;
    /// Emergency lights / siren active.
    pub const SIREN: u16 = 1 << 3;
    /// Driver is sounding the horn.
    pub const HORN: u16 = 1 << 4;
    /// Vehicle is wrecked / destroyed.
    pub const DESTROYED: u16 = 1 << 5;
    /// Vehicle is on fire.
    pub const ON_FIRE: u16 = 1 << 6;
    /// Brake lights are lit.
    pub const BRAKE_LIGHTS: u16 = 1 << 7;
    /// Left turn indicator is active (set with [`INDICATOR_RIGHT`] for hazards).
    pub const INDICATOR_LEFT: u16 = 1 << 8;
    /// Right turn indicator is active (set with [`INDICATOR_LEFT`] for hazards).
    pub const INDICATOR_RIGHT: u16 = 1 << 9;
    /// Wire-only bit: 1-byte [`crate::VehicleState::doors_open`] bitmask follows.
    pub(crate) const HAS_DOORS: u16 = 1 << 13;
    /// Wire-only bit: class-specific control sub-record follows.
    pub(crate) const HAS_CONTROLS: u16 = 1 << 14;
    /// Wire-only bit: optional [`crate::VehicleRadio`] sub-record follows.
    pub(crate) const HAS_RADIO: u16 = 1 << 15;
    /// Mask of wire-managed presence bits stripped from [`crate::VehicleState::flags`].
    pub(crate) const WIRE_MASK: u16 = HAS_DOORS | HAS_CONTROLS | HAS_RADIO;
}

/// Bitmask constants for [`VehicleState::doors_open`] (doors `0..=5` plus 2 extra slots).
pub mod vdoor {
    /// Door 0: Front Left (driver).
    pub const FRONT_LEFT: u8 = 1 << 0;
    /// Door 1: Front Right (passenger).
    pub const FRONT_RIGHT: u8 = 1 << 1;
    /// Door 2: Rear Left.
    pub const REAR_LEFT: u8 = 1 << 2;
    /// Door 3: Rear Right.
    pub const REAR_RIGHT: u8 = 1 << 3;
    /// Door 4: Hood / Bonnet.
    pub const HOOD: u8 = 1 << 4;
    /// Door 5: Trunk / Boot.
    pub const TRUNK: u8 = 1 << 5;
    /// Door 6: Extra rear / tailgate door if present.
    pub const EXTRA_1: u8 = 1 << 6;
    /// Door 7: Second extra door if present.
    pub const EXTRA_2: u8 = 1 << 7;
    /// Mask covering the 6 standard doors (`0..=5`, including hood/bonnet and trunk/boot).
    pub const STANDARD_MASK: u8 = FRONT_LEFT | FRONT_RIGHT | REAR_LEFT | REAR_RIGHT | HOOD | TRUNK;

    /// Returns the bit for door index `0..=7`, or `0` if out of range.
    #[inline]
    pub const fn bit(door_idx: u8) -> u8 {
        if door_idx < 8 { 1u8 << door_idx } else { 0 }
    }
}

/// High-level vehicle locomotion class determining which control sub-record may be carried.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum VehicleClass {
    #[default]
    Wheeled = 0,
    Bike = 1,
    Boat = 2,
    Plane = 3,
    Heli = 4,
    Other = 5,
}

impl VehicleClass {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Wheeled,
            1 => Self::Bike,
            2 => Self::Boat,
            3 => Self::Plane,
            4 => Self::Heli,
            5 => Self::Other,
            _ => return None,
        })
    }

    /// Returns `true` for wheeled cars and bikes (classes that carry [`DriverInputs`]).
    #[inline]
    pub fn is_ground_wheeled(self) -> bool {
        matches!(self, Self::Wheeled | Self::Bike)
    }

    /// Returns `true` for planes and helicopters (classes that carry [`AircraftControls`]).
    #[inline]
    pub fn is_aircraft(self) -> bool {
        matches!(self, Self::Plane | Self::Heli)
    }
}

/// Driver controls for [`VehicleClass::Wheeled`] and [`VehicleClass::Bike`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DriverInputs {
    /// Steering angle as fraction of full lock (`-1.0..=1.0`, left..right).
    pub steer: f32,
    /// Throttle (`-1.0..=1.0`, reverse..forward).
    pub throttle: f32,
    /// Brake pedal (`0.0..=1.0`).
    pub brake: f32,
    /// Handbrake engaged.
    pub handbrake: bool,
}

impl DriverInputs {
    pub const SIZE: usize = 13;

    pub fn is_valid(&self) -> bool {
        self.steer.is_finite()
            && (-1.0..=1.0).contains(&self.steer)
            && self.throttle.is_finite()
            && (-1.0..=1.0).contains(&self.throttle)
            && self.brake.is_finite()
            && (0.0..=1.0).contains(&self.brake)
    }

    fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if !self.is_valid() {
            return Err(EncodeError::InvalidValue("driver inputs out of range"));
        }
        w.f32(self.steer)?;
        w.f32(self.throttle)?;
        w.f32(self.brake)?;
        w.u8(u8::from(self.handbrake));
        Ok(())
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let steer = r.f32()?;
        let throttle = r.f32()?;
        let brake = r.f32()?;
        let handbrake_byte = r.u8()?;
        if handbrake_byte > 1 {
            return Err(DecodeError::Malformed("invalid handbrake bool"));
        }
        let inputs = Self { steer, throttle, brake, handbrake: handbrake_byte != 0 };
        if !inputs.is_valid() {
            return Err(DecodeError::Malformed("driver inputs out of range"));
        }
        Ok(inputs)
    }
}

/// Landing gear position for aircraft ([`AircraftControls::landing_gear`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LandingGearState {
    #[default]
    Deployed = 0,
    Retracting = 1,
    Retracted = 2,
    Deploying = 3,
    Broken = 4,
}

impl LandingGearState {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Deployed,
            1 => Self::Retracting,
            2 => Self::Retracted,
            3 => Self::Deploying,
            4 => Self::Broken,
            _ => return None,
        })
    }
}

/// Flight controls for [`VehicleClass::Plane`] and [`VehicleClass::Heli`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AircraftControls {
    /// Pitch elevator / cyclic (`-1.0..=1.0`).
    pub pitch: f32,
    /// Roll aileron / cyclic (`-1.0..=1.0`).
    pub roll: f32,
    /// Yaw rudder / tail rotor (`-1.0..=1.0`).
    pub yaw: f32,
    /// Engine throttle / collective (`-1.0..=1.0`).
    pub throttle: f32,
    /// Landing gear state.
    pub landing_gear: LandingGearState,
}

impl AircraftControls {
    pub const SIZE: usize = 17;

    pub fn is_valid(&self) -> bool {
        [self.pitch, self.roll, self.yaw, self.throttle]
            .iter()
            .all(|v| v.is_finite() && (-1.0..=1.0).contains(v))
    }

    fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if !self.is_valid() {
            return Err(EncodeError::InvalidValue("aircraft controls out of range"));
        }
        w.f32(self.pitch)?;
        w.f32(self.roll)?;
        w.f32(self.yaw)?;
        w.f32(self.throttle)?;
        w.u8(self.landing_gear as u8);
        Ok(())
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let pitch = r.f32()?;
        let roll = r.f32()?;
        let yaw = r.f32()?;
        let throttle = r.f32()?;
        let gear_raw = r.u8()?;
        let landing_gear = LandingGearState::from_u8(gear_raw)
            .ok_or(DecodeError::Malformed("unknown landing gear state"))?;
        let ctrl = Self { pitch, roll, yaw, throttle, landing_gear };
        if !ctrl.is_valid() {
            return Err(DecodeError::Malformed("aircraft controls out of range"));
        }
        Ok(ctrl)
    }
}

/// Class-specific control payload carried in [`VehicleState`].
///
/// - [`VehicleControls::Driver`] is only permitted for [`VehicleClass::Wheeled`] and [`VehicleClass::Bike`].
/// - [`VehicleControls::Aircraft`] is only permitted for [`VehicleClass::Plane`] and [`VehicleClass::Heli`].
/// - [`VehicleControls::None`] is permitted for any class (e.g., parked cars, boats, other).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum VehicleControls {
    #[default]
    None,
    Driver(DriverInputs),
    Aircraft(AircraftControls),
}

impl VehicleControls {
    /// Returns `true` if this control variant is legal for `class`.
    pub fn matches_class(self, class: VehicleClass) -> bool {
        match self {
            Self::None => true,
            Self::Driver(_) => class.is_ground_wheeled(),
            Self::Aircraft(_) => class.is_aircraft(),
        }
    }
}

/// Vehicle radio sub-record ported as-is from protocol v2 (`VehRadio`, 21 bytes on the wire).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VehicleRadio {
    /// [`RADIO_ENABLED`] | [`RADIO_HAS_TRACK`].
    pub flags: u8,
    /// Active station JOAAT hash (`0` or `0x077E9145` `"OFF"` when off).
    pub station_hash: u32,
    /// Track list metadata hash (`0` if `!has_track()`).
    pub track_list_hash: u32,
    /// Track sound metadata hash (`0` if `!has_track()`).
    pub track_sound_hash: u32,
    /// Current playback position on the music track in milliseconds.
    pub track_time_ms: u32,
    /// Estimated server clock milliseconds when sampled (for latency compensation).
    pub sent_server_ms: u32,
}

impl VehicleRadio {
    pub const SIZE: usize = 21;

    #[inline]
    pub fn enabled(&self) -> bool {
        self.flags & RADIO_ENABLED != 0
    }

    #[inline]
    pub fn has_track(&self) -> bool {
        self.flags & RADIO_HAS_TRACK != 0
    }

    pub(crate) fn write(&self, w: &mut Writer) {
        w.u8(self.flags)
            .u32(self.station_hash)
            .u32(self.track_list_hash)
            .u32(self.track_sound_hash)
            .u32(self.track_time_ms)
            .u32(self.sent_server_ms);
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            flags: r.u8()?,
            station_hash: r.u32()?,
            track_list_hash: r.u32()?,
            track_sound_hash: r.u32()?,
            track_time_ms: r.u32()?,
            sent_server_ms: r.u32()?,
        })
    }
}

/// Unreliable 30 Hz vehicle & aircraft state, relayed immediately by the server.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VehicleState {
    /// Stable network id of the vehicle (`0` = unregistered/local).
    pub net_id: u32,
    /// Player id currently simulating this vehicle (`0` = unowned).
    pub owner_id: u16,
    /// Vehicle model hash (64-bit game hash).
    pub model: u64,
    /// Vehicle class determining valid control sub-records.
    pub class: VehicleClass,
    /// World position `(x, y, z)` in metres.
    pub pos: [f32; 3],
    /// Unit rotation quaternion `(x, y, z, w)`.
    pub rot: [f32; 4],
    /// Linear velocity `(vx, vy, vz)` in m/s.
    pub lin_vel: [f32; 3],
    /// Angular velocity `(wx, wy, wz)` in rad/s.
    pub ang_vel: [f32; 3],
    /// [`vflag`] bitmask (engine, lights, high beams, siren, horn, destroyed, on fire, ...).
    pub flags: u16,
    /// Emergency siren / lightbar state (`0..=5`).
    pub siren_state: u8,
    /// Engine health (`1000` = new, `0` = broken, negative = burning/wrecked).
    pub health: i16,
    /// Optional class-specific controls (driver inputs for wheeled/bike; aircraft controls for plane/heli).
    pub controls: VehicleControls,
    /// Optional radio sync sub-record.
    pub radio: Option<VehicleRadio>,
    /// Bitmask of open doors (`vdoor`: bit `i` = door `i` open, `0..=5` incl. bonnet/boot).
    /// Wire-compatible within protocol v3: omitted when `0`, carried as 1 trailing byte when non-zero.
    pub doors_open: u8,
}

impl Default for VehicleState {
    fn default() -> Self {
        Self {
            net_id: 0,
            owner_id: 0,
            model: 0,
            class: VehicleClass::Wheeled,
            pos: [0.0; 3],
            rot: [0.0, 0.0, 0.0, 1.0],
            lin_vel: [0.0; 3],
            ang_vel: [0.0; 3],
            flags: 0,
            siren_state: 0,
            health: 1000,
            controls: VehicleControls::None,
            radio: None,
            doors_open: 0,
        }
    }
}

impl VehicleState {
    /// Fixed wire size without controls, radio, or doors sub-record.
    pub const BASE_SIZE: usize = 72;
    /// Maximum possible wire size (aircraft controls + radio + doors bitmask byte).
    pub const MAX_SIZE: usize = Self::BASE_SIZE + AircraftControls::SIZE + VehicleRadio::SIZE + 1;

    /// Returns `true` if all numeric fields are finite/in-bounds and `controls` matches `class`.
    pub fn is_valid(&self) -> bool {
        let controls_ok = self.controls.matches_class(self.class)
            && match self.controls {
                VehicleControls::None => true,
                VehicleControls::Driver(d) => d.is_valid(),
                VehicleControls::Aircraft(a) => a.is_valid(),
            };
        valid_pos(&self.pos)
            && validate_and_normalize_quat(self.rot).is_some()
            && valid_vel(&self.lin_vel)
            && finite3(&self.ang_vel, MAX_ANG_SPEED)
            && self.siren_state <= MAX_SIREN_STATE
            && controls_ok
    }

    #[inline]
    pub fn has_flag(&self, bit: u16) -> bool {
        self.flags & bit != 0
    }

    /// Returns `true` if door `door_idx` (`0..=7`) is marked open in [`Self::doors_open`].
    #[inline]
    pub fn door_open(&self, door_idx: u8) -> bool {
        self.doors_open & vdoor::bit(door_idx) != 0
    }

    /// Sets or clears door `door_idx` (`0..=7`) in [`Self::doors_open`].
    #[inline]
    pub fn set_door_open(&mut self, door_idx: u8, open: bool) {
        let mask = vdoor::bit(door_idx);
        if open {
            self.doors_open |= mask;
        } else {
            self.doors_open &= !mask;
        }
    }

    /// Returns `true` when both left and right indicators are active (hazard flashers).
    #[inline]
    pub fn hazards(&self) -> bool {
        self.has_flag(vflag::INDICATOR_LEFT) && self.has_flag(vflag::INDICATOR_RIGHT)
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), EncodeError> {
        if !self.controls.matches_class(self.class) {
            return Err(EncodeError::InvalidValue("vehicle controls do not match vehicle class"));
        }
        if !self.is_valid() {
            return Err(EncodeError::InvalidValue("invalid vehicle state fields"));
        }
        let mut wire_flags = self.flags & !vflag::WIRE_MASK;
        if !matches!(self.controls, VehicleControls::None) {
            wire_flags |= vflag::HAS_CONTROLS;
        }
        if self.radio.is_some() {
            wire_flags |= vflag::HAS_RADIO;
        }
        if self.doors_open != 0 {
            wire_flags |= vflag::HAS_DOORS;
        }
        w.u32(self.net_id)
            .u16(self.owner_id)
            .u64(self.model)
            .u8(self.class as u8);
        w.f32s(&self.pos)?;
        w.quat(&self.rot)?;
        w.f32s(&self.lin_vel)?;
        w.f32s(&self.ang_vel)?;
        w.u16(wire_flags).u8(self.siren_state).i16(self.health);
        match self.controls {
            VehicleControls::None => {}
            VehicleControls::Driver(d) => d.write(w)?,
            VehicleControls::Aircraft(a) => a.write(w)?,
        }
        if let Some(radio) = &self.radio {
            radio.write(w);
        }
        if self.doors_open != 0 {
            w.u8(self.doors_open);
        }
        Ok(())
    }

    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let net_id = r.u32()?;
        let owner_id = r.u16()?;
        let model = r.u64()?;
        let class_raw = r.u8()?;
        let class = VehicleClass::from_u8(class_raw)
            .ok_or(DecodeError::Malformed("unknown vehicle class"))?;
        let pos = r.pos()?;
        let rot = r.quat()?;
        let lin_vel = r.vel()?;
        let ang_vel = r.f32s()?;
        if !finite3(&ang_vel, MAX_ANG_SPEED) {
            return Err(DecodeError::Malformed("angular velocity out of bounds"));
        }
        let raw_flags = r.u16()?;
        let siren_state = r.u8()?;
        if siren_state > MAX_SIREN_STATE {
            return Err(DecodeError::Malformed("siren state out of range"));
        }
        let health = r.i16()?;
        let has_controls = raw_flags & vflag::HAS_CONTROLS != 0;
        let has_radio = raw_flags & vflag::HAS_RADIO != 0;
        let has_doors = raw_flags & vflag::HAS_DOORS != 0;
        let controls = if has_controls {
            if class.is_ground_wheeled() {
                VehicleControls::Driver(DriverInputs::read(r)?)
            } else if class.is_aircraft() {
                VehicleControls::Aircraft(AircraftControls::read(r)?)
            } else {
                return Err(DecodeError::Malformed("controls present for class without controls"));
            }
        } else {
            VehicleControls::None
        };
        let radio = if has_radio {
            Some(VehicleRadio::read(r)?)
        } else {
            None
        };
        let doors_open = if has_doors {
            r.u8()?
        } else {
            0
        };
        Ok(Self {
            net_id,
            owner_id,
            model,
            class,
            pos,
            rot,
            lin_vel,
            ang_vel,
            flags: raw_flags & !vflag::WIRE_MASK,
            siren_state,
            health,
            controls,
            radio,
            doors_open,
        })
    }
}
