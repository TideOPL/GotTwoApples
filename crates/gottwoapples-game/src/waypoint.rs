// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the local player's map waypoint for `/tp` (teleport to waypoint).
//!
//! Uses the same verified globals as the mission blip filter
//! ([`crate::missions::backend`]): the primary pause-map waypoint (`waypoint_active` ->
//! `waypoint_pos`), then the user-placed waypoint pin (`waypoint_pin_active` ->
//! `waypoint_pin_pos`). Both store `[f32; 4]` world coordinates.

use crate::entity::GameThread;
use crate::mem::{USER_MIN_ADDR, veh_read};
use crate::missions::backend::{
    RVA_WAYPOINT_ACTIVE, RVA_WAYPOINT_PIN_ACTIVE, RVA_WAYPOINT_PIN_POS, RVA_WAYPOINT_POS,
};
use crate::rva::RvaTable;

/// Where the waypoint was read from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Waypoint {
    /// World position as stored by the game. The height (`pos[2]`) may be `0` when the game
    /// has not resolved the ground under the marker; see [`Waypoint::has_height`].
    pub pos: [f32; 3],
}

impl Waypoint {
    /// Whether the stored height looks like a real ground height rather than an unset `0`.
    pub fn has_height(&self) -> bool {
        self.pos[2].abs() > 0.5
    }
}

#[inline]
fn is_active_flag_byte(b: u8) -> bool {
    b != 0 && b != 0xFF
}

/// Whether `v` holds a finite, in-world position that is not the origin.
pub fn valid_waypoint_xyz(v: [f32; 4]) -> bool {
    v[..3].iter().all(|c| c.is_finite() && c.abs() < 100_000.0)
        && (v[0].abs() > 1e-3 || v[1].abs() > 1e-3)
}

fn addr(title_base: u64, rva: u64) -> Option<usize> {
    if title_base < USER_MIN_ADDR as u64 || rva == 0 {
        return None;
    }
    usize::try_from(title_base.checked_add(rva)?).ok()
}

fn read_slot(title_base: u64, active_rva: u64, pos_rva: u64) -> Option<Waypoint> {
    let active = veh_read::<u8>(addr(title_base, active_rva)?)?;
    if !is_active_flag_byte(active) {
        return None;
    }
    let v = veh_read::<[f32; 4]>(addr(title_base, pos_rva)?)?;
    valid_waypoint_xyz(v).then_some(Waypoint {
        pos: [v[0], v[1], v[2]],
    })
}

/// Reads the active map waypoint on the game thread, or `None` if no waypoint is set.
pub fn read_waypoint(_gt: &GameThread, title_base: u64, rvas: &RvaTable) -> Option<Waypoint> {
    let get = |key: &str, fallback: u64| rvas.get(key).unwrap_or(fallback);
    read_slot(
        title_base,
        get("waypoint_active", RVA_WAYPOINT_ACTIVE),
        get("waypoint_pos", RVA_WAYPOINT_POS),
    )
    .or_else(|| {
        read_slot(
            title_base,
            get("waypoint_pin_active", RVA_WAYPOINT_PIN_ACTIVE),
            get("waypoint_pin_pos", RVA_WAYPOINT_PIN_POS),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waypoint_validation_rejects_origin_nan_and_far_values() {
        assert!(valid_waypoint_xyz([120.0, -340.0, 12.0, 0.0]));
        assert!(valid_waypoint_xyz([120.0, -340.0, 0.0, 0.0]));
        assert!(!valid_waypoint_xyz([0.0, 0.0, 15.0, 0.0]));
        assert!(!valid_waypoint_xyz([f32::NAN, 1.0, 1.0, 0.0]));
        assert!(!valid_waypoint_xyz([200_000.0, 1.0, 1.0, 0.0]));
        assert!(
            Waypoint {
                pos: [1.0, 2.0, 14.0]
            }
            .has_height()
        );
        assert!(
            !Waypoint {
                pos: [1.0, 2.0, 0.0]
            }
            .has_height()
        );
    }
}
