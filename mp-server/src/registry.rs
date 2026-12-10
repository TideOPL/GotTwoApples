// SPDX-License-Identifier: GPL-3.0-or-later
//! Server-authoritative traffic entity registry seam (`EntityRegistry`).
//!
//! Tracks server-assigned traffic entity net ids, simulation owners, models, and last compact
//! states using the v3 wire types from [`gottwoapples_mp_proto::traffic`]. Includes ownership
//! transfer and despawn logic when an owning player leaves; the game-side traffic driver arrives
//! in a later milestone.

use std::collections::HashMap;
use std::time::Instant;

use gottwoapples_mp_proto::math::vec3_dist;
use gottwoapples_mp_proto::{
    CompactEntityState, DespawnReason, EntityAdmitRequest, EntityAdmitted, EntityDespawn,
    EntityKind, EntityListDigest, EntityOwnerChange, EntityStateEntry, EntityStateMsg,
};

/// Default maximum tracked traffic entities in the registry.
pub const DEFAULT_MAX_ENTITIES: usize = 256;

/// One traffic vehicle or pedestrian tracked by [`EntityRegistry`].
#[derive(Clone, Debug, PartialEq)]
pub struct TrackedEntity {
    pub net_id: u32,
    /// Player id currently simulating this entity (`0` = unowned).
    pub owner_id: u16,
    pub kind: EntityKind,
    pub model: u64,
    pub last_state: CompactEntityState,
    pub last_updated: Instant,
}

impl TrackedEntity {
    /// Returns the entity's last reported world position.
    #[inline]
    pub fn pos(&self) -> [f32; 3] {
        match self.last_state {
            CompactEntityState::Vehicle(c) => c.pos,
            CompactEntityState::Ped(p) => p.pos,
        }
    }
}

/// Ownership transfers and despawns produced when a player leaves the session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeaveTransferOutcome {
    pub owner_changes: Vec<EntityOwnerChange>,
    pub despawns: Vec<EntityDespawn>,
}

/// Server-side authoritative traffic registry.
#[derive(Clone, Debug)]
pub struct EntityRegistry {
    entities: HashMap<u32, TrackedEntity>,
    next_net_id: u32,
    generation: u32,
    max_entities: usize,
    /// Optional maximum distance (metres) for transferring ownership on leave.
    /// When `None`, the nearest remaining player (or lowest id if positions are unknown) takes over.
    max_transfer_radius_m: Option<f32>,
}

impl Default for EntityRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl EntityRegistry {
    /// Creates an empty registry with [`DEFAULT_MAX_ENTITIES`] capacity and no radius limit.
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_ENTITIES, None)
    }

    /// Creates an empty registry with an explicit capacity cap and optional transfer radius.
    pub fn with_limits(max_entities: usize, max_transfer_radius_m: Option<f32>) -> Self {
        Self {
            entities: HashMap::new(),
            next_net_id: 1,
            generation: 0,
            max_entities,
            max_transfer_radius_m,
        }
    }

    pub fn len(&self) -> usize {
        self.entities.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn get(&self, net_id: u32) -> Option<&TrackedEntity> {
        self.entities.get(&net_id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &TrackedEntity> {
        self.entities.values()
    }

    /// Returns all net ids currently owned by `owner_id`, sorted ascending.
    pub fn entities_owned_by(&self, owner_id: u16) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .entities
            .values()
            .filter(|e| e.owner_id == owner_id)
            .map(|e| e.net_id)
            .collect();
        ids.sort_unstable();
        ids
    }

    fn alloc_net_id(&mut self) -> u32 {
        loop {
            let id = self.next_net_id;
            self.next_net_id = self.next_net_id.wrapping_add(1);
            if self.next_net_id == 0 {
                self.next_net_id = 1;
            }
            if id != 0 && !self.entities.contains_key(&id) {
                return id;
            }
        }
    }

    /// Admits a new traffic entity proposed by `owner_id`, assigning a stable non-zero `net_id`.
    /// Returns `None` if `owner_id == 0` or the registry is at capacity.
    pub fn admit(
        &mut self,
        owner_id: u16,
        req: EntityAdmitRequest,
        now: Instant,
    ) -> Option<EntityAdmitted> {
        if owner_id == 0 || self.entities.len() >= self.max_entities {
            return None;
        }
        let net_id = self.alloc_net_id();
        self.generation = self.generation.wrapping_add(1);
        let kind = req.kind();
        self.entities.insert(
            net_id,
            TrackedEntity {
                net_id,
                owner_id,
                kind,
                model: req.model,
                last_state: req.state,
                last_updated: now,
            },
        );
        Some(EntityAdmitted {
            local_token: req.local_token,
            net_id,
            owner_id,
            kind,
            model: req.model,
            generation: self.generation,
        })
    }

    /// Applies batched compact states from `sender_id`. Only entries owned by `sender_id` with
    /// a matching [`EntityKind`] are accepted and returned for relay.
    pub fn update_states(
        &mut self,
        sender_id: u16,
        msg: &EntityStateMsg,
        now: Instant,
    ) -> Vec<EntityStateEntry> {
        if sender_id == 0 {
            return Vec::new();
        }
        let mut accepted = Vec::with_capacity(msg.entries.len());
        for &entry in &msg.entries {
            if let Some(ent) = self.entities.get_mut(&entry.net_id)
                && ent.owner_id == sender_id
                && ent.kind == entry.state.kind()
            {
                ent.last_state = entry.state;
                ent.last_updated = now;
                accepted.push(entry);
            }
        }
        accepted
    }

    /// Explicitly transfers simulation ownership of `net_id` to `new_owner_id`.
    pub fn transfer_owner(&mut self, net_id: u32, new_owner_id: u16) -> Option<EntityOwnerChange> {
        let ent = self.entities.get_mut(&net_id)?;
        if ent.owner_id == new_owner_id {
            return None;
        }
        ent.owner_id = new_owner_id;
        self.generation = self.generation.wrapping_add(1);
        Some(EntityOwnerChange {
            net_id,
            new_owner_id,
            generation: self.generation,
        })
    }

    /// Removes `net_id` from the registry with `reason`.
    pub fn despawn(&mut self, net_id: u32, reason: DespawnReason) -> Option<EntityDespawn> {
        self.entities.remove(&net_id)?;
        self.generation = self.generation.wrapping_add(1);
        Some(EntityDespawn {
            net_id,
            reason,
            generation: self.generation,
        })
    }

    /// Transfers every entity owned by `leaving_player_id` to the best remaining player, or
    /// despawns it with [`DespawnReason::OwnerLeft`] if no eligible player remains.
    ///
    /// `remaining_players` lists `(player_id, last_known_pos)` for players still in the session.
    pub fn on_player_leave(
        &mut self,
        leaving_player_id: u16,
        remaining_players: &[(u16, Option<[f32; 3]>)],
    ) -> LeaveTransferOutcome {
        let affected = self.entities_owned_by(leaving_player_id);
        let mut outcome = LeaveTransferOutcome::default();

        for net_id in affected {
            let entity_pos = match self.entities.get(&net_id) {
                Some(ent) => ent.pos(),
                None => continue,
            };

            let next_owner = pick_next_owner(
                leaving_player_id,
                entity_pos,
                remaining_players,
                self.max_transfer_radius_m,
            );

            if let Some(new_owner_id) = next_owner {
                if let Some(change) = self.transfer_owner(net_id, new_owner_id) {
                    outcome.owner_changes.push(change);
                }
            } else if let Some(despawn) = self.despawn(net_id, DespawnReason::OwnerLeft) {
                outcome.despawns.push(despawn);
            }
        }

        outcome
    }

    /// Builds sorted [`EntityListDigest`] packets for periodic client resynchronization.
    pub fn digest(&self) -> Vec<EntityListDigest> {
        let mut ids: Vec<u32> = self.entities.keys().copied().collect();
        ids.sort_unstable();
        EntityListDigest::split(self.generation, &ids)
    }

    /// Clears all tracked entities (e.g. on server shutdown).
    pub fn clear(&mut self) {
        if !self.entities.is_empty() {
            self.entities.clear();
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

fn pick_next_owner(
    leaving_id: u16,
    entity_pos: [f32; 3],
    remaining_players: &[(u16, Option<[f32; 3]>)],
    max_radius_m: Option<f32>,
) -> Option<u16> {
    let mut best_with_pos: Option<(u16, f32)> = None;
    let mut best_no_pos: Option<u16> = None;

    for &(pid, pos_opt) in remaining_players {
        if pid == 0 || pid == leaving_id {
            continue;
        }
        match pos_opt {
            Some(pos) => {
                let d = vec3_dist(pos, entity_pos);
                if let Some(max_r) = max_radius_m
                    && d > max_r
                {
                    continue;
                }
                let better = match best_with_pos {
                    None => true,
                    Some((best_id, best_d)) => d < best_d || (d == best_d && pid < best_id),
                };
                if better {
                    best_with_pos = Some((pid, d));
                }
            }
            None => {
                if max_radius_m.is_none() && best_no_pos.is_none_or(|b| pid < b) {
                    best_no_pos = Some(pid);
                }
            }
        }
    }

    best_with_pos.map(|(id, _)| id).or(best_no_pos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gottwoapples_mp_proto::{CompactCarState, CompactPedState};

    fn car_req(local_token: u32, pos: [f32; 3]) -> EntityAdmitRequest {
        EntityAdmitRequest {
            local_token,
            model: 0xDEAD_BEEF_1234_5678,
            state: CompactEntityState::Vehicle(CompactCarState {
                pos,
                ..CompactCarState::default()
            }),
        }
    }

    fn ped_req(local_token: u32, pos: [f32; 3]) -> EntityAdmitRequest {
        EntityAdmitRequest {
            local_token,
            model: 0xCAFE_BABE_0000_0001,
            state: CompactEntityState::Ped(CompactPedState {
                pos,
                ..CompactPedState::default()
            }),
        }
    }

    #[test]
    fn admit_update_and_owner_validation() {
        let now = Instant::now();
        let mut reg = EntityRegistry::new();

        let adm = reg.admit(1, car_req(10, [10.0, 20.0, 3.0]), now).unwrap();
        assert_eq!(adm.net_id, 1);
        assert_eq!(adm.owner_id, 1);
        assert_eq!(adm.generation, 1);

        // Non-owner update is rejected.
        let rejected = reg.update_states(
            2,
            &EntityStateMsg {
                entries: vec![EntityStateEntry {
                    net_id: adm.net_id,
                    state: CompactEntityState::Vehicle(CompactCarState {
                        pos: [99.0, 99.0, 0.0],
                        ..CompactCarState::default()
                    }),
                }],
            },
            now,
        );
        assert!(rejected.is_empty());
        assert_eq!(reg.get(adm.net_id).unwrap().pos(), [10.0, 20.0, 3.0]);

        // Wrong kind from owner is rejected.
        let wrong_kind = reg.update_states(
            1,
            &EntityStateMsg {
                entries: vec![EntityStateEntry {
                    net_id: adm.net_id,
                    state: CompactEntityState::Ped(CompactPedState::default()),
                }],
            },
            now,
        );
        assert!(wrong_kind.is_empty());

        // Valid owner update is accepted.
        let ok = reg.update_states(
            1,
            &EntityStateMsg {
                entries: vec![EntityStateEntry {
                    net_id: adm.net_id,
                    state: CompactEntityState::Vehicle(CompactCarState {
                        pos: [50.0, 60.0, 4.0],
                        ..CompactCarState::default()
                    }),
                }],
            },
            now,
        );
        assert_eq!(ok.len(), 1);
        assert_eq!(reg.get(adm.net_id).unwrap().pos(), [50.0, 60.0, 4.0]);
    }

    #[test]
    fn on_player_leave_transfers_to_nearest_player_and_despawns_when_alone() {
        let now = Instant::now();
        let mut reg = EntityRegistry::new();

        let car_near_p2 = reg.admit(1, car_req(1, [100.0, 0.0, 0.0]), now).unwrap();
        let ped_near_p3 = reg.admit(1, ped_req(2, [500.0, 0.0, 0.0]), now).unwrap();
        let p2_own = reg.admit(2, car_req(3, [120.0, 0.0, 0.0]), now).unwrap();

        // Player 1 leaves; player 2 is at x=110 and player 3 is at x=490.
        let outcome = reg.on_player_leave(
            1,
            &[(2, Some([110.0, 0.0, 0.0])), (3, Some([490.0, 0.0, 0.0]))],
        );
        assert!(outcome.despawns.is_empty());
        assert_eq!(outcome.owner_changes.len(), 2);
        assert_eq!(outcome.owner_changes[0].net_id, car_near_p2.net_id);
        assert_eq!(outcome.owner_changes[0].new_owner_id, 2);
        assert_eq!(outcome.owner_changes[1].net_id, ped_near_p3.net_id);
        assert_eq!(outcome.owner_changes[1].new_owner_id, 3);
        assert_eq!(reg.get(p2_own.net_id).unwrap().owner_id, 2);

        // Player 3 leaves with nobody left -> ped despawns with OwnerLeft.
        let last_out = reg.on_player_leave(3, &[]);
        assert!(last_out.owner_changes.is_empty());
        assert_eq!(last_out.despawns.len(), 1);
        assert_eq!(last_out.despawns[0].net_id, ped_near_p3.net_id);
        assert_eq!(last_out.despawns[0].reason, DespawnReason::OwnerLeft);
        assert!(reg.get(ped_near_p3.net_id).is_none());
    }

    #[test]
    fn on_player_leave_respects_transfer_radius_and_despawns_far_entities() {
        let now = Instant::now();
        let mut reg = EntityRegistry::with_limits(64, Some(200.0));
        let near = reg.admit(1, car_req(1, [50.0, 0.0, 0.0]), now).unwrap();
        let far = reg.admit(1, car_req(2, [900.0, 0.0, 0.0]), now).unwrap();

        let outcome = reg.on_player_leave(1, &[(2, Some([0.0, 0.0, 0.0]))]);
        assert_eq!(outcome.owner_changes.len(), 1);
        assert_eq!(outcome.owner_changes[0].net_id, near.net_id);
        assert_eq!(outcome.owner_changes[0].new_owner_id, 2);
        assert_eq!(outcome.despawns.len(), 1);
        assert_eq!(outcome.despawns[0].net_id, far.net_id);
        assert_eq!(outcome.despawns[0].reason, DespawnReason::OwnerLeft);
    }

    #[test]
    fn digest_lists_sorted_active_ids_and_generation() {
        let now = Instant::now();
        let mut reg = EntityRegistry::new();
        let a = reg.admit(1, car_req(1, [0.0; 3]), now).unwrap();
        let b = reg.admit(1, ped_req(2, [1.0; 3]), now).unwrap();
        let digests = reg.digest();
        assert_eq!(digests.len(), 1);
        assert_eq!(digests[0].generation, reg.generation());
        assert_eq!(digests[0].net_ids, vec![a.net_id, b.net_id]);
    }
}
