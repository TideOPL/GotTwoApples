// SPDX-License-Identifier: GPL-3.0-or-later
//! Game-thread shared state between sync modules.
//!
//! The player module and the vehicle module each own their copies, but they need to find each
//! other's: a remote player sitting in a remote car must be seated in that car's copy, and the
//! local player's `PlayerState.vehicle_net_id` must name the id the vehicle module gave our car.
//!
//! Everything here lives on the game thread only (thread-local), so access is lock-free and
//! cannot be touched from `mp-net`. Modules must clear what they own in `on_session_end`
//! ([`clear`] wipes everything, for the registry's own session teardown).

use std::cell::RefCell;
use std::collections::HashMap;

/// A remote vehicle's copy in our game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VehicleCopy {
    /// Game entity pointer of the copy (`0` while its spawn is still pending).
    pub entity: u64,
    /// Player id that owns (drives) the vehicle and sends its `VehicleState`.
    pub owner_id: u16,
    /// Model hash of the vehicle.
    pub model: u64,
}

/// A remote player's ped copy in our game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayerCopy {
    /// Game entity pointer of the ped copy (`0` while its spawn is still pending).
    pub entity: u64,
}

/// Shared lookup tables, written by the module that owns each kind of copy.
#[derive(Debug, Default)]
pub struct SyncWorld {
    /// Remote vehicle copies by `vehicle_net_id`. Written by the vehicle module only.
    pub vehicle_copies: HashMap<u32, VehicleCopy>,
    /// Remote player ped copies by player id. Written by the player module only.
    pub player_copies: HashMap<u16, PlayerCopy>,
    /// The `vehicle_net_id` the vehicle module assigned to the vehicle the LOCAL player is in,
    /// with our seat (`0` = driver). `None` on foot. Written by the vehicle module only; the
    /// player module copies it into the outgoing `PlayerState`.
    pub local_vehicle: Option<(u32, u8)>,
    /// Entity pointer of the vehicle the local player is in (`0` on foot), as read this frame.
    /// Written by the vehicle module only.
    pub local_vehicle_entity: u64,
}

impl SyncWorld {
    /// The copy entity for a remote vehicle id, if spawned.
    pub fn vehicle_entity(&self, net_id: u32) -> Option<u64> {
        self.vehicle_copies
            .get(&net_id)
            .map(|c| c.entity)
            .filter(|&e| e != 0)
    }

    /// The ped copy entity for a remote player, if spawned.
    pub fn player_entity(&self, player_id: u16) -> Option<u64> {
        self.player_copies
            .get(&player_id)
            .map(|c| c.entity)
            .filter(|&e| e != 0)
    }

    /// True when `entity` is any of our remote copies (players or vehicles). Used by the
    /// mission lock to exempt copy blips, and by readers to skip copies.
    pub fn is_copy(&self, entity: u64) -> bool {
        entity != 0
            && (self.vehicle_copies.values().any(|c| c.entity == entity)
                || self.player_copies.values().any(|c| c.entity == entity))
    }
}

thread_local! {
    static WORLD: RefCell<SyncWorld> = RefCell::new(SyncWorld::default());
}

/// Runs `f` with shared access to the game-thread [`SyncWorld`].
///
/// Do not call `with_world` again from inside `f` (it would panic on the re-borrow).
pub fn with_world<R>(f: impl FnOnce(&mut SyncWorld) -> R) -> R {
    WORLD.with(|w| f(&mut w.borrow_mut()))
}

/// Clears every table (session teardown).
pub fn clear() {
    with_world(|w| *w = SyncWorld::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_skip_pending_spawns_and_clear_resets() {
        clear();
        with_world(|w| {
            w.vehicle_copies.insert(7, VehicleCopy { entity: 0, owner_id: 2, model: 1 });
            w.player_copies.insert(2, PlayerCopy { entity: 0xABC });
        });
        with_world(|w| {
            assert_eq!(w.vehicle_entity(7), None, "pending spawn is not an entity yet");
            assert_eq!(w.player_entity(2), Some(0xABC));
            assert!(w.is_copy(0xABC));
            assert!(!w.is_copy(0));
        });
        clear();
        with_world(|w| assert!(w.player_copies.is_empty() && w.local_vehicle.is_none()));
    }
}
