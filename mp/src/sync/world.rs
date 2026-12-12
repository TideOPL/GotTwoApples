// SPDX-License-Identifier: GPL-3.0-or-later
//! Game-thread shared state between sync modules.
//!
//! The player module and the vehicle module each own their copies, but they need to find each
//! other's: a remote player sitting in a remote car must be seated in that car's copy, and the
//! local player's `PlayerState.vehicle_net_id` must name the id the vehicle module gave our car.
//!
//! One process-wide table behind a mutex. It used to be thread-local, but `on_session_end` runs on
//! the `mp-net` thread, so its clears never reached the game thread's copy and stale entries
//! survived a reconnect. Modules must clear what they own in `on_session_end` ([`clear`] wipes
//! everything, for the registry's own session teardown). Tests keep a per-thread table so
//! parallel test threads don't share state.

use std::collections::{HashMap, HashSet};

use gottwoapples_mp_proto::EntityKind;

use crate::sync::population::PopulationRole;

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

/// A shared ambient entity copy (vehicle or ped) owned by another player in our game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityCopy {
    /// Game entity pointer of the copy (`0` while its spawn is still pending).
    pub entity: u64,
    /// Vehicle or Ped.
    pub kind: EntityKind,
    /// Player id currently simulating this entity.
    pub owner_id: u16,
    /// 64-bit model hash of the entity.
    pub model: u64,
}

/// Latest position/lane metadata for a shared entity tracked in [`crate::sync::entities`],
/// consumed by [`crate::sync::population`] (coverage gate) and [`crate::sync::empty_world`]
/// (follower double sweep).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EntityWorldHint {
    pub owner_id: u16,
    pub kind: EntityKind,
    pub model: u64,
    pub pos: [f32; 3],
    pub parked: bool,
    pub dead: bool,
    /// Live bound game entity pointer (`0` when admitted but not yet spawned/bound).
    pub entity: u64,
}

/// Latest known world position and posture of a remote player, published by the
/// player module for `markers` (far-player coords blips and nameplate anchors).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RemotePlayerPos {
    pub pos: [f32; 3],
    pub in_vehicle: bool,
    pub crouched: bool,
    pub dead: bool,
}

/// Shared lookup tables, written by the module that owns each kind of copy.
#[derive(Debug, Default)]
pub struct SyncWorld {
    /// Remote vehicle copies by `vehicle_net_id`. Written by the vehicle module only.
    pub vehicle_copies: HashMap<u32, VehicleCopy>,
    /// Remote player ped copies by player id. Written by the player module only.
    pub player_copies: HashMap<u16, PlayerCopy>,
    /// Shared ambient entity copies (traffic cars & peds) by `net_id`. Written by the entities module.
    pub entity_copies: HashMap<u32, EntityCopy>,
    /// Latest state/binding hints per tracked shared `net_id` for coverage gating and double sweep.
    pub entity_hints: HashMap<u32, EntityWorldHint>,
    /// Current server-assigned population group role (published by `population` module).
    pub population_role: PopulationRole,
    /// Latest known world position & posture per remote player id. Written by the player module only.
    pub player_positions: HashMap<u16, RemotePlayerPos>,
    /// Live `CBlip` handles owned by the `markers` module (both entity-attached and far-player
    /// coords blips). Written by the markers module; read by `mission_lock` so our player blips
    /// are never hidden.
    pub marker_blips: HashSet<u32>,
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

    /// The copy entity for a shared ambient entity id, if spawned.
    pub fn entity_copy_ptr(&self, net_id: u32) -> Option<u64> {
        self.entity_copies
            .get(&net_id)
            .map(|c| c.entity)
            .filter(|&e| e != 0)
    }

    /// True when any remote player, vehicle, or shared ambient entity copy is currently tracked.
    #[inline]
    pub fn has_any_copy(&self) -> bool {
        !self.player_copies.is_empty()
            || !self.vehicle_copies.is_empty()
            || !self.entity_copies.is_empty()
    }

    /// True when `entity` is any of our remote copies (players, vehicles, or shared ambient
    /// entities). Used by `protect`, `mission_lock`, and `empty_world` to exempt them.
    pub fn is_copy(&self, entity: u64) -> bool {
        entity != 0
            && (self.vehicle_copies.values().any(|c| c.entity == entity)
                || self.player_copies.values().any(|c| c.entity == entity)
                || self.entity_copies.values().any(|c| c.entity == entity))
    }

    /// True when `handle` is one of our MP player marker blips (entity-attached or coords).
    pub fn is_marker_blip(&self, handle: u32) -> bool {
        handle != 0 && self.marker_blips.contains(&handle)
    }
}

#[cfg(not(test))]
static WORLD: std::sync::LazyLock<std::sync::Mutex<SyncWorld>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(SyncWorld::default()));

#[cfg(test)]
thread_local! {
    static WORLD: std::cell::RefCell<SyncWorld> = std::cell::RefCell::new(SyncWorld::default());
}

/// Runs `f` with shared access to the [`SyncWorld`].
///
/// Do not call `with_world` again from inside `f` (it would deadlock, or panic in tests).
#[cfg(not(test))]
pub fn with_world<R>(f: impl FnOnce(&mut SyncWorld) -> R) -> R {
    let mut w = WORLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut w)
}

/// Runs `f` with shared access to the [`SyncWorld`] (per test thread).
#[cfg(test)]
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
            w.entity_copies.insert(
                0x8000_0001,
                EntityCopy {
                    entity: 0xDEF,
                    kind: EntityKind::Vehicle,
                    owner_id: 2,
                    model: 0x555,
                },
            );
            w.entity_copies.insert(
                0x8000_0002,
                EntityCopy {
                    entity: 0,
                    kind: EntityKind::Ped,
                    owner_id: 2,
                    model: 0x666,
                },
            );
            w.player_positions.insert(
                2,
                RemotePlayerPos {
                    pos: [10.0, 20.0, 30.0],
                    in_vehicle: false,
                    crouched: false,
                    dead: false,
                },
            );
            w.marker_blips.insert(0x0105);
        });
        with_world(|w| {
            assert_eq!(w.vehicle_entity(7), None, "pending spawn is not an entity yet");
            assert_eq!(w.player_entity(2), Some(0xABC));
            assert_eq!(w.entity_copy_ptr(0x8000_0001), Some(0xDEF));
            assert_eq!(w.entity_copy_ptr(0x8000_0002), None);
            assert!(w.is_copy(0xABC));
            assert!(w.is_copy(0xDEF));
            assert!(w.has_any_copy());
            assert!(!w.is_copy(0));
            assert!(w.is_marker_blip(0x0105));
            assert!(!w.is_marker_blip(0));
            assert!(!w.is_marker_blip(0x0205));
            assert_eq!(w.player_positions.get(&2).map(|p| p.pos), Some([10.0, 20.0, 30.0]));
        });
        clear();
        with_world(|w| {
            assert!(w.player_copies.is_empty());
            assert!(w.player_positions.is_empty());
            assert!(w.marker_blips.is_empty());
            assert!(w.local_vehicle.is_none());
        });
    }
}
