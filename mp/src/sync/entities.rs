// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared-world entity book (`sync_entities`, Foundation plan F10).
//!
//! Manages authoritative server-assigned `net_id`s for ambient vehicles and pedestrians:
//! - Bidirectional `net_id <-> local_entity` table ([`EntityBook`]);
//! - Local admit tokens (`EntityAdmitRequest` -> `EntityAdmitted`) with 5 s timeout;
//! - Generation checks rejecting stale `EntityOwnerChange` and `EntityDespawn` events;
//! - 4 s ID grace (`ENTITY_ID_GRACE`) for both owner-side missing entities and silent remote copies;
//! - Multi-part `EntityListDigest` reassembly and pure digest repair planning/execution;
//! - Synchronization of live remote copies into [`crate::sync::world::SyncWorld::entity_copies`]
//!   (exempting them from `protect.rs`, `mission_lock.rs`, and `empty_world.rs`).
//!
//! ## Wire seam
//! Reliable event tags `17..=22` (`PopulationRole`, `EntityAdmitted`, `EntityOwnerChange`,
//! `EntityDespawn`, `EntityHit`, `EntityLooks`) are represented by small local types
//! ([`EntityEventIn`], [`EntityEventOut`]) and the [`EntityEventTransport`] trait so wiring to
//! `gottwoapples-mp-proto` after the server/protocol branch merges is a thin adapter.

use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use gottwoapples_mp_proto::{
    CompactEntityState, DespawnReason, EntityAdmitRequest, EntityAdmitted, EntityDespawn,
    EntityKind, EntityListDigest, EntityOwnerChange, EntityStateEntry, EntityStateMsg, tflag,
};

use crate::config::{WorldMode, live_world_mode};
use crate::logger::LogHandle;
use crate::net::{InboundMsg, OutboundSender};
use crate::sync::population::Role;
use crate::sync::world::{self, EntityCopy, EntityWorldHint};
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

// ---------------------------------------------------------------------------
// Foundation wire-seam constants & local event types (tags 17..=22)
// ---------------------------------------------------------------------------

/// Reliable event tag for `PopulationRole` (server -> client).
pub const EVENT_TAG_POPULATION_ROLE: u8 = 17;
/// Reliable event tag for `EntityAdmitted` (server -> clients in interest).
pub const EVENT_TAG_ENTITY_ADMITTED: u8 = 18;
/// Reliable event tag for `EntityOwnerChange` (server -> clients).
pub const EVENT_TAG_ENTITY_OWNER_CHANGE: u8 = 19;
/// Reliable event tag for `EntityDespawn` (server <-> owner/clients).
pub const EVENT_TAG_ENTITY_DESPAWN: u8 = 20;
/// Reliable event tag for `EntityHit` (follower -> server -> owner).
pub const EVENT_TAG_ENTITY_HIT: u8 = 21;
/// Reliable event tag for `EntityLooks` (owner -> server cache -> clients).
pub const EVENT_TAG_ENTITY_LOOKS: u8 = 22;

/// First server-issued registry entity net id (`0x8000_0000+`, disjoint from player vehicle ids).
pub const REGISTRY_NET_ID_BASE: u32 = 0x8000_0000;

/// Grace period (4 s) an entity keeps its `net_id` when missing from an owner's scan or before a
/// silent remote copy expires (Foundation plan & `docs/research/popin/NOTES.md`).
pub const ENTITY_ID_GRACE: Duration = Duration::from_secs(4);

/// Maximum wait for an unanswered `EntityAdmitRequest` local token before pruning it.
pub const ADMIT_TOKEN_TIMEOUT: Duration = Duration::from_secs(5);

/// Discrete damage/interaction kind carried by reliable event tag 21 (`EntityHit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum EntityHitKind {
    Damaged = 0,
    Killed = 1,
    Ragdoll = 2,
    Exploded = 3,
    DriverKilled = 4,
}

impl EntityHitKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Damaged,
            1 => Self::Killed,
            2 => Self::Ragdoll,
            3 => Self::Exploded,
            4 => Self::DriverKilled,
            _ => return None,
        })
    }
}

/// Thin local representation of inbound shared-world entity events (wired from `InboundMsg` today
/// and from reliable events 18..=22 once the protocol branch merges).
#[derive(Clone, Debug, PartialEq)]
pub enum EntityEventIn {
    Admitted(EntityAdmitted),
    OwnerChange(EntityOwnerChange),
    Despawn(EntityDespawn),
    State {
        seq: u16,
        timestamp_ms: u32,
        msg: EntityStateMsg,
    },
    Digest(EntityListDigest),
    Hit {
        net_id: u32,
        kind: EntityHitKind,
        amount: u8,
        attacker: u16,
        at: [f32; 3],
    },
    Looks {
        net_id: u32,
        payload: Vec<u8>,
    },
}

/// Thin local representation of outbound shared-world entity events.
#[derive(Clone, Debug, PartialEq)]
pub enum EntityEventOut {
    AdmitRequest(EntityAdmitRequest),
    State(EntityStateMsg),
    Despawn {
        net_id: u32,
        reason: DespawnReason,
        generation: u32,
    },
    Hit {
        net_id: u32,
        kind: EntityHitKind,
        amount: u8,
        attacker: u16,
        at: [f32; 3],
    },
    Looks {
        net_id: u32,
        payload: Vec<u8>,
    },
}

/// Thin send/receive seam for shared-world entity events.
///
/// Implemented by [`LiveEntityTransport`] (which forwards `AdmitRequest` / `State` over
/// [`OutboundSender`] today and holds the clear post-merge hook for reliable events 18..=22) and
/// by fakes in unit tests.
pub trait EntityEventTransport: Send {
    fn send_event(&mut self, outbound: Option<&OutboundSender>, ev: EntityEventOut);

    /// Optional extra inbound events queued outside `SyncModule::on_message` (tests & reliable
    /// event adapter seam).
    fn drain_inbound(&mut self) -> Vec<EntityEventIn> {
        Vec::new()
    }
}

/// Production [`EntityEventTransport`] delegating packet-backed ops to [`OutboundSender`].
#[derive(Default)]
pub struct LiveEntityTransport;

impl EntityEventTransport for LiveEntityTransport {
    fn send_event(&mut self, outbound: Option<&OutboundSender>, ev: EntityEventOut) {
        let Some(tx) = outbound else {
            return;
        };
        match ev {
            EntityEventOut::AdmitRequest(req) => {
                tx.send_entity_admit_request(req);
            }
            EntityEventOut::State(msg) => {
                tx.send_entity_state(msg);
            }
            EntityEventOut::Despawn { .. }
            | EntityEventOut::Hit { .. }
            | EntityEventOut::Looks { .. } => {
                // Wire hook: forward to `tx.send_reliable_event(EventPayload::EntityDespawn/Hit/Looks)`
                // once foundation reliable event tags 20..=22 land in `gottwoapples-mp-proto`.
            }
        }
    }
}

/// Game-thread cleanup backend for [`EntitiesModule`] (destroying retired remote copies).
pub trait EntityCopyBackend: Send {
    /// Destroys a remote copy entity (occupants first if vehicle) when despawned, expired, or
    /// leaving Follower role.
    fn destroy_copy(&mut self, ctx: &mut TickCtx<'_>, net_id: u32, kind: EntityKind, entity: u64);
}

/// Default production backend: delegates destruction to [`gottwoapples_game::population`] checked
/// delete once traffic/ped copy spawning is active.
#[derive(Default)]
pub struct LiveEntityCopyBackend;

impl EntityCopyBackend for LiveEntityCopyBackend {
    fn destroy_copy(
        &mut self,
        ctx: &mut TickCtx<'_>,
        _net_id: u32,
        kind: EntityKind,
        entity: u64,
    ) {
        let Some(gt) = ctx.game else {
            return;
        };
        if entity == 0 {
            return;
        }
        // Safe checked delete through the game crate's pool-validated destroy path.
        let _ = gottwoapples_game::population::try_destroy_leftover_checked(
            gt,
            ctx.title_base,
            ctx.rvas,
            entity,
            0,
            // Model already verified by book ownership; look up live model hash if readable.
            read_live_model_for_destroy(ctx, kind, entity).unwrap_or(0),
            kind == EntityKind::Vehicle,
        );
    }
}

fn read_live_model_for_destroy(ctx: &TickCtx<'_>, kind: EntityKind, entity: u64) -> Option<u64> {
    let base = ctx.title_base;
    if base < gottwoapples_game::mem::USER_MIN_ADDR as u64 {
        return None;
    }
    let mi = gottwoapples_game::mem::veh_read::<u64>(
        (entity as usize).checked_add(ctx.rvas.entity_model_info_off as usize)?,
    )? as usize;
    if !(gottwoapples_game::mem::USER_MIN_ADDR..gottwoapples_game::mem::USER_MAX_ADDR)
        .contains(&mi)
    {
        return None;
    }
    let _ = kind;
    gottwoapples_game::mem::veh_read::<u64>(
        mi.checked_add(ctx.rvas.model_info_hash64_off as usize)?,
    )
}

// ---------------------------------------------------------------------------
// Pure EntityBook + DigestAssembler (unit-tested, zero game dependencies)
// ---------------------------------------------------------------------------

/// Returns `true` if `incoming` is strictly older than `current` (wrapping-aware).
#[inline]
pub const fn is_generation_stale(incoming: u32, current: u32) -> bool {
    (incoming.wrapping_sub(current) as i32) < 0
}

/// Pending `EntityAdmitRequest` awaiting server confirmation via `EntityAdmitted`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingAdmit {
    pub local_token: u32,
    pub local_entity: u64,
    pub kind: EntityKind,
    pub model: u64,
    pub requested_at: Instant,
}

/// One entity tracked in [`EntityBook`].
#[derive(Clone, Debug, PartialEq)]
pub struct BookEntry {
    pub net_id: u32,
    /// Bound game entity pointer (`0` for a remote copy not yet spawned/bound).
    pub local_entity: u64,
    pub owner_id: u16,
    pub kind: EntityKind,
    pub model: u64,
    /// Generation at which this entity was originally admitted (used to avoid digest races).
    pub admitted_generation: u32,
    /// Latest generation seen for this entity (admit / owner-change).
    pub generation: u32,
    /// Latest compact state received or sent.
    pub last_state: Option<CompactEntityState>,
    /// Timestamp of last state update (or admit/owner-change).
    pub last_state_at: Instant,
    /// For owned entities: timestamp when the local entity went missing from our pool scan
    /// (starts the 4 s [`ENTITY_ID_GRACE`] timer).
    pub missing_since: Option<Instant>,
}

impl BookEntry {
    /// Extracts `[x, y, z]`, `parked`, and `dead` flags from `last_state`.
    pub fn state_summary(&self) -> ([f32; 3], bool, bool) {
        match self.last_state {
            Some(CompactEntityState::Vehicle(c)) => (
                c.pos,
                (c.flags & tflag::PARKED) != 0,
                (c.flags & (tflag::DEAD | tflag::EXPLODED_OR_FLEEING)) != 0,
            ),
            Some(CompactEntityState::Ped(p)) => (
                p.pos,
                false,
                (p.flags & tflag::DEAD) != 0,
            ),
            None => ([0.0; 3], false, false),
        }
    }
}

/// Outcome of [`EntityBook::on_admitted`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmitOutcome {
    /// Invalid (`net_id == 0`) or mismatched pending token.
    Ignored,
    /// Local owner request matched and bound to `local_entity`.
    BoundOwned { net_id: u32, local_entity: u64 },
    /// Remote entity admitted into book (awaiting copy spawn/bind).
    AddedRemote { net_id: u32, owner_id: u16 },
    /// Already tracked; updated metadata/generation if newer.
    UpdatedExisting { net_id: u32 },
}

/// Outcome of [`EntityBook::on_owner_change`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerChangeOutcome {
    Unknown,
    StaleGeneration,
    BecameOwner { net_id: u32, local_entity: u64 },
    BecameRemote { net_id: u32, local_entity: u64, new_owner_id: u16 },
    RemoteOwnerUpdated { net_id: u32, new_owner_id: u16 },
}

/// Removed entity descriptor returned on despawn, expiry, digest repair, or follower teardown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovedEntity {
    pub net_id: u32,
    pub local_entity: u64,
    pub kind: EntityKind,
    pub was_remote: bool,
}

/// Outcome of [`EntityBook::on_despawn`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DespawnOutcome {
    Unknown,
    StaleGeneration,
    Removed(RemovedEntity),
}

/// Entities expired during a 4 s grace sweep ([`EntityBook::expire_grace`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraceExpiry {
    pub timed_out_tokens: Vec<PendingAdmit>,
    pub expired_remote_copies: Vec<RemovedEntity>,
    pub expired_owned_ids: Vec<(u32, u32)>, // (net_id, generation)
}

/// Complete authoritative digest assembled from one or more [`EntityListDigest`] parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssembledDigest {
    pub generation: u32,
    pub net_ids: HashSet<u32>,
}

/// Pure repair plan computed by comparing an [`AssembledDigest`] against [`EntityBook`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DigestRepairPlan {
    pub generation: u32,
    /// Remote copies in our book absent from the authoritative digest (with `admitted_gen <= digest_gen`).
    pub stale_remote_ids: Vec<u32>,
    /// Owned entities in our book absent from the authoritative digest (with `admitted_gen <= digest_gen`).
    pub stale_owned_ids: Vec<u32>,
    /// Authoritative `net_id`s in the digest that are not present in our book yet.
    pub missing_from_book: Vec<u32>,
}

impl DigestRepairPlan {
    #[inline]
    pub fn is_clean(&self) -> bool {
        self.stale_remote_ids.is_empty()
            && self.stale_owned_ids.is_empty()
            && self.missing_from_book.is_empty()
    }
}

/// Stateful reassembler for multi-part [`EntityListDigest`] packets.
#[derive(Clone, Debug, Default)]
pub struct DigestAssembler {
    in_flight_gen: Option<u32>,
    expected_parts: u8,
    received_parts: Vec<bool>,
    collected_ids: HashSet<u32>,
    last_completed_gen: Option<u32>,
}

impl DigestAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.in_flight_gen = None;
        self.expected_parts = 0;
        self.received_parts.clear();
        self.collected_ids.clear();
        self.last_completed_gen = None;
    }

    /// Feeds one [`EntityListDigest`] part; returns `Some(AssembledDigest)` once all `0..parts`
    /// for a generation have arrived.
    pub fn push(&mut self, msg: &EntityListDigest) -> Option<AssembledDigest> {
        if msg.parts == 0 || msg.part >= msg.parts {
            return None;
        }
        if let Some(done) = self.last_completed_gen
            && (msg.generation == done || is_generation_stale(msg.generation, done))
        {
            return None;
        }
        if let Some(cur) = self.in_flight_gen {
            if is_generation_stale(msg.generation, cur) {
                return None;
            }
            if msg.generation != cur || msg.parts != self.expected_parts {
                self.reset_for(msg.generation, msg.parts);
            }
        } else {
            self.reset_for(msg.generation, msg.parts);
        }

        let idx = usize::from(msg.part);
        if !self.received_parts[idx] {
            self.received_parts[idx] = true;
            for &id in &msg.net_ids {
                if id != 0 {
                    self.collected_ids.insert(id);
                }
            }
        }

        if self.received_parts.iter().all(|&got| got) {
            let generation = msg.generation;
            let net_ids = std::mem::take(&mut self.collected_ids);
            self.in_flight_gen = None;
            self.expected_parts = 0;
            self.received_parts.clear();
            self.last_completed_gen = Some(generation);
            Some(AssembledDigest {
                generation,
                net_ids,
            })
        } else {
            None
        }
    }

    fn reset_for(&mut self, generation: u32, parts: u8) {
        self.in_flight_gen = Some(generation);
        self.expected_parts = parts;
        self.received_parts.clear();
        self.received_parts.resize(usize::from(parts), false);
        self.collected_ids.clear();
    }
}

/// Pure, deterministic client-side shared entity book (`net_id <-> local_entity`).
#[derive(Clone, Debug)]
pub struct EntityBook {
    by_net_id: HashMap<u32, BookEntry>,
    by_local: HashMap<u64, u32>,
    pending_admits: HashMap<u32, PendingAdmit>,
    pending_by_local: HashMap<u64, u32>,
    next_token: u32,
    highest_generation: u32,
    grace: Duration,
    admit_timeout: Duration,
}

impl Default for EntityBook {
    fn default() -> Self {
        Self::new()
    }
}

impl EntityBook {
    pub fn new() -> Self {
        Self::with_timings(ENTITY_ID_GRACE, ADMIT_TOKEN_TIMEOUT)
    }

    pub fn with_timings(grace: Duration, admit_timeout: Duration) -> Self {
        Self {
            by_net_id: HashMap::new(),
            by_local: HashMap::new(),
            pending_admits: HashMap::new(),
            pending_by_local: HashMap::new(),
            next_token: 1,
            highest_generation: 0,
            grace,
            admit_timeout,
        }
    }

    pub fn clear(&mut self) {
        self.by_net_id.clear();
        self.by_local.clear();
        self.pending_admits.clear();
        self.pending_by_local.clear();
        self.highest_generation = 0;
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.by_net_id.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.by_net_id.is_empty()
    }

    #[inline]
    pub fn pending_count(&self) -> usize {
        self.pending_admits.len()
    }

    #[inline]
    pub const fn highest_generation(&self) -> u32 {
        self.highest_generation
    }

    #[inline]
    pub fn get(&self, net_id: u32) -> Option<&BookEntry> {
        self.by_net_id.get(&net_id)
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = &BookEntry> {
        self.by_net_id.values()
    }

    /// Resolves `net_id -> local_entity` (`None` when unknown or unbound `0`).
    #[inline]
    pub fn local_of(&self, net_id: u32) -> Option<u64> {
        self.by_net_id
            .get(&net_id)
            .map(|e| e.local_entity)
            .filter(|&ptr| ptr != 0)
    }

    /// Resolves `local_entity -> net_id`.
    #[inline]
    pub fn net_id_of(&self, local_entity: u64) -> Option<u32> {
        (local_entity != 0)
            .then(|| self.by_local.get(&local_entity).copied())
            .flatten()
    }

    /// Returns `true` if `local_entity` is already admitted or has an in-flight admit token.
    #[inline]
    pub fn is_tracked_or_pending(&self, local_entity: u64) -> bool {
        local_entity != 0
            && (self.by_local.contains_key(&local_entity)
                || self.pending_by_local.contains_key(&local_entity))
    }

    fn alloc_token(&mut self) -> u32 {
        loop {
            let tok = self.next_token;
            self.next_token = self.next_token.wrapping_add(1).max(1);
            if tok != 0 && !self.pending_admits.contains_key(&tok) {
                return tok;
            }
        }
    }

    fn bump_highest_gen(&mut self, generation: u32) {
        if self.highest_generation == 0 || !is_generation_stale(generation, self.highest_generation)
        {
            self.highest_generation = generation;
        }
    }

    /// Creates a pending admit token for a local ambient entity and returns the outbound
    /// [`EntityAdmitRequest`]. Returns `None` if `local_entity == 0`, `model == 0`, or the entity
    /// is already tracked or pending.
    pub fn request_admit(
        &mut self,
        local_entity: u64,
        model: u64,
        state: CompactEntityState,
        now: Instant,
    ) -> Option<EntityAdmitRequest> {
        if local_entity == 0 || model == 0 || self.is_tracked_or_pending(local_entity) {
            return None;
        }
        let local_token = self.alloc_token();
        let kind = state.kind();
        self.pending_admits.insert(
            local_token,
            PendingAdmit {
                local_token,
                local_entity,
                kind,
                model,
                requested_at: now,
            },
        );
        self.pending_by_local.insert(local_entity, local_token);
        Some(EntityAdmitRequest {
            local_token,
            model,
            state,
        })
    }

    /// Applies an authoritative [`EntityAdmitted`] event.
    pub fn on_admitted(
        &mut self,
        msg: EntityAdmitted,
        local_player_id: u16,
        now: Instant,
    ) -> AdmitOutcome {
        if msg.net_id == 0 {
            return AdmitOutcome::Ignored;
        }
        self.bump_highest_gen(msg.generation);

        // If this net_id is already present, only update if generation is not stale.
        if let Some(existing) = self.by_net_id.get_mut(&msg.net_id) {
            if is_generation_stale(msg.generation, existing.generation) {
                return AdmitOutcome::Ignored;
            }
            existing.owner_id = msg.owner_id;
            existing.generation = msg.generation;
            existing.last_state_at = now;
            return AdmitOutcome::UpdatedExisting {
                net_id: msg.net_id,
            };
        }

        // Owner echo path: match our pending local_token.
        if msg.owner_id == local_player_id && msg.local_token != 0 {
            let Some(pending) = self.pending_admits.remove(&msg.local_token) else {
                return AdmitOutcome::Ignored;
            };
            self.pending_by_local.remove(&pending.local_entity);
            if pending.kind != msg.kind || pending.model != msg.model {
                return AdmitOutcome::Ignored;
            }
            let local_entity = pending.local_entity;
            self.by_net_id.insert(
                msg.net_id,
                BookEntry {
                    net_id: msg.net_id,
                    local_entity,
                    owner_id: msg.owner_id,
                    kind: msg.kind,
                    model: msg.model,
                    admitted_generation: msg.generation,
                    generation: msg.generation,
                    last_state: None,
                    last_state_at: now,
                    missing_since: None,
                },
            );
            self.by_local.insert(local_entity, msg.net_id);
            return AdmitOutcome::BoundOwned {
                net_id: msg.net_id,
                local_entity,
            };
        }

        // Remote copy path (or server-replayed admit for an entity we don't have locally yet).
        self.by_net_id.insert(
            msg.net_id,
            BookEntry {
                net_id: msg.net_id,
                local_entity: 0,
                owner_id: msg.owner_id,
                kind: msg.kind,
                model: msg.model,
                admitted_generation: msg.generation,
                generation: msg.generation,
                last_state: None,
                last_state_at: now,
                missing_since: None,
            },
        );
        AdmitOutcome::AddedRemote {
            net_id: msg.net_id,
            owner_id: msg.owner_id,
        }
    }

    /// Binds a newly spawned local game copy pointer to an existing `net_id`.
    pub fn bind_copy(&mut self, net_id: u32, local_entity: u64) -> bool {
        if local_entity == 0 {
            return false;
        }
        if let Some(&existing_net) = self.by_local.get(&local_entity)
            && existing_net != net_id
        {
            return false;
        }
        let Some(entry) = self.by_net_id.get_mut(&net_id) else {
            return false;
        };
        if entry.local_entity != 0 && entry.local_entity != local_entity {
            self.by_local.remove(&entry.local_entity);
        }
        entry.local_entity = local_entity;
        self.by_local.insert(local_entity, net_id);
        true
    }

    /// Unbinds `local_entity` from `net_id` (leaving the `net_id` entry in the book).
    pub fn unbind_local(&mut self, net_id: u32) -> Option<u64> {
        let entry = self.by_net_id.get_mut(&net_id)?;
        let prev = std::mem::replace(&mut entry.local_entity, 0);
        if prev != 0 {
            self.by_local.remove(&prev);
            Some(prev)
        } else {
            None
        }
    }

    /// Applies an authoritative [`EntityOwnerChange`] event, enforcing generation ordering.
    pub fn on_owner_change(
        &mut self,
        msg: EntityOwnerChange,
        local_player_id: u16,
        now: Instant,
    ) -> OwnerChangeOutcome {
        let Some(entry) = self.by_net_id.get_mut(&msg.net_id) else {
            return OwnerChangeOutcome::Unknown;
        };
        if is_generation_stale(msg.generation, entry.generation) {
            return OwnerChangeOutcome::StaleGeneration;
        }
        let was_ours = entry.owner_id == local_player_id;
        let now_ours = msg.new_owner_id == local_player_id;
        entry.owner_id = msg.new_owner_id;
        entry.generation = msg.generation;
        entry.last_state_at = now;
        entry.missing_since = None;
        let local_entity = entry.local_entity;
        self.bump_highest_gen(msg.generation);

        if !was_ours && now_ours {
            OwnerChangeOutcome::BecameOwner {
                net_id: msg.net_id,
                local_entity,
            }
        } else if was_ours && !now_ours {
            OwnerChangeOutcome::BecameRemote {
                net_id: msg.net_id,
                local_entity,
                new_owner_id: msg.new_owner_id,
            }
        } else {
            OwnerChangeOutcome::RemoteOwnerUpdated {
                net_id: msg.net_id,
                new_owner_id: msg.new_owner_id,
            }
        }
    }

    /// Applies an authoritative [`EntityDespawn`] event, enforcing generation ordering.
    pub fn on_despawn(
        &mut self,
        msg: EntityDespawn,
        local_player_id: u16,
    ) -> DespawnOutcome {
        let Some(entry) = self.by_net_id.get(&msg.net_id) else {
            return DespawnOutcome::Unknown;
        };
        if is_generation_stale(msg.generation, entry.generation) {
            return DespawnOutcome::StaleGeneration;
        }
        let removed = self.remove_net_id(msg.net_id, local_player_id).unwrap();
        self.bump_highest_gen(msg.generation);
        DespawnOutcome::Removed(removed)
    }

    /// Updates compact state and refreshes `last_state_at` for an entry.
    pub fn on_entity_state(&mut self, update: EntityStateEntry, now: Instant) -> bool {
        let Some(entry) = self.by_net_id.get_mut(&update.net_id) else {
            return false;
        };
        if entry.kind != update.state.kind() {
            return false;
        }
        entry.last_state = Some(update.state);
        entry.last_state_at = now;
        entry.missing_since = None;
        true
    }

    /// Marks an owned entity as observed live on this frame (cancels any active 4 s grace timer).
    pub fn mark_owned_seen(&mut self, net_id: u32, state: CompactEntityState, now: Instant) -> bool {
        let Some(entry) = self.by_net_id.get_mut(&net_id) else {
            return false;
        };
        entry.last_state = Some(state);
        entry.last_state_at = now;
        entry.missing_since = None;
        true
    }

    /// Marks an owned entity as missing from our local pool scan (starts the 4 s ID grace timer
    /// if not already started).
    pub fn mark_owned_missing(&mut self, net_id: u32, now: Instant) -> bool {
        let Some(entry) = self.by_net_id.get_mut(&net_id) else {
            return false;
        };
        entry.missing_since.get_or_insert(now);
        true
    }

    /// Sweeps timed-out admit tokens, silent remote copies (`>= 4 s`), and missing owned entities
    /// (`>= 4 s`).
    pub fn expire_grace(&mut self, local_player_id: u16, now: Instant) -> GraceExpiry {
        let mut out = GraceExpiry::default();

        // 1. Timed-out pending admit tokens.
        let expired_tokens: Vec<u32> = self
            .pending_admits
            .iter()
            .filter(|(_, p)| now.saturating_duration_since(p.requested_at) >= self.admit_timeout)
            .map(|(&tok, _)| tok)
            .collect();
        for tok in expired_tokens {
            if let Some(p) = self.pending_admits.remove(&tok) {
                self.pending_by_local.remove(&p.local_entity);
                out.timed_out_tokens.push(p);
            }
        }

        // 2. Remote copies silent >= 4 s & owned entities missing >= 4 s.
        let mut remote_to_remove = Vec::new();
        let mut owned_to_remove = Vec::new();
        for entry in self.by_net_id.values() {
            if entry.owner_id == local_player_id {
                if let Some(since) = entry.missing_since
                    && now.saturating_duration_since(since) >= self.grace
                {
                    owned_to_remove.push((entry.net_id, entry.generation));
                }
            } else if now.saturating_duration_since(entry.last_state_at) >= self.grace {
                remote_to_remove.push(entry.net_id);
            }
        }

        remote_to_remove.sort_unstable();
        for id in remote_to_remove {
            if let Some(rem) = self.remove_net_id(id, local_player_id) {
                out.expired_remote_copies.push(rem);
            }
        }

        owned_to_remove.sort_unstable();
        for (id, generation) in owned_to_remove {
            let _ = self.remove_net_id(id, local_player_id);
            out.expired_owned_ids.push((id, generation));
        }

        out
    }

    /// Pure digest reconciliation: compares `digest` against the current book without mutating it.
    ///
    /// Entities admitted at a generation strictly newer than `digest.generation` are spared so an
    /// in-flight digest can never race with a fresher `EntityAdmitted`.
    pub fn plan_digest_repair(
        &self,
        digest: &AssembledDigest,
        local_player_id: u16,
    ) -> DigestRepairPlan {
        let mut plan = DigestRepairPlan {
            generation: digest.generation,
            ..DigestRepairPlan::default()
        };

        for entry in self.by_net_id.values() {
            if digest.net_ids.contains(&entry.net_id) {
                continue;
            }
            // Spare entities admitted strictly after the digest snapshot was produced.
            if is_generation_stale(digest.generation, entry.admitted_generation) {
                continue;
            }
            if entry.owner_id == local_player_id {
                plan.stale_owned_ids.push(entry.net_id);
            } else {
                plan.stale_remote_ids.push(entry.net_id);
            }
        }

        for &id in &digest.net_ids {
            if !self.by_net_id.contains_key(&id) {
                plan.missing_from_book.push(id);
            }
        }

        plan.stale_remote_ids.sort_unstable();
        plan.stale_owned_ids.sort_unstable();
        plan.missing_from_book.sort_unstable();
        plan
    }

    /// Applies a [`DigestRepairPlan`], removing stale remote and owned IDs from the book and
    /// returning removed entries so callers can destroy stale game copies.
    pub fn apply_digest_repair(
        &mut self,
        plan: &DigestRepairPlan,
        local_player_id: u16,
    ) -> Vec<RemovedEntity> {
        let mut removed = Vec::new();
        for &id in &plan.stale_remote_ids {
            if let Some(r) = self.remove_net_id(id, local_player_id) {
                removed.push(r);
            }
        }
        for &id in &plan.stale_owned_ids {
            if let Some(r) = self.remove_net_id(id, local_player_id) {
                removed.push(r);
            }
        }
        removed
    }

    /// Removes and returns all remote copies currently in the book (e.g. on leaving Follower mode).
    pub fn drain_remote_copies(&mut self, local_player_id: u16) -> Vec<RemovedEntity> {
        let mut remote_ids: Vec<u32> = self
            .by_net_id
            .values()
            .filter(|e| e.owner_id != local_player_id)
            .map(|e| e.net_id)
            .collect();
        remote_ids.sort_unstable();
        remote_ids
            .into_iter()
            .filter_map(|id| self.remove_net_id(id, local_player_id))
            .collect()
    }

    fn remove_net_id(&mut self, net_id: u32, local_player_id: u16) -> Option<RemovedEntity> {
        let entry = self.by_net_id.remove(&net_id)?;
        if entry.local_entity != 0 {
            self.by_local.remove(&entry.local_entity);
        }
        Some(RemovedEntity {
            net_id: entry.net_id,
            local_entity: entry.local_entity,
            kind: entry.kind,
            was_remote: entry.owner_id != local_player_id,
        })
    }
}

// ---------------------------------------------------------------------------
// `EntitiesModule` (`SyncModule`)
// ---------------------------------------------------------------------------

enum ModeSource {
    LiveConfig,
    #[cfg(test)]
    Override(Arc<AtomicU8>),
}

impl ModeSource {
    #[inline]
    fn mode(&self) -> WorldMode {
        match self {
            Self::LiveConfig => live_world_mode(),
            #[cfg(test)]
            Self::Override(v) => WorldMode::from_u8(v.load(Ordering::Acquire)),
        }
    }
}

/// Shared-world entity book [`SyncModule`] (`sync_entities`).
///
/// Registered after `vehicles`/`players` and before `protect`, so new copies published into
/// [`world::SyncWorld::entity_copies`] reach HookHub's protected table on the same tick.
pub struct EntitiesModule {
    book: EntityBook,
    digest: DigestAssembler,
    mode_source: ModeSource,
    transport: Box<dyn EntityEventTransport>,
    backend: Box<dyn EntityCopyBackend>,
    logger: Option<LogHandle>,
    local_player_id: u16,
    session_active: bool,
    was_follower: bool,
    world_dirty: bool,
    pending_destroys: Vec<RemovedEntity>,
}

impl EntitiesModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self::new_inner(
            ModeSource::LiveConfig,
            Box::new(LiveEntityTransport),
            Box::new(LiveEntityCopyBackend),
            logger,
        )
    }

    #[cfg(test)]
    pub fn with_backends(
        mode: Arc<AtomicU8>,
        transport: Box<dyn EntityEventTransport>,
        backend: Box<dyn EntityCopyBackend>,
        logger: Option<LogHandle>,
    ) -> Self {
        Self::new_inner(ModeSource::Override(mode), transport, backend, logger)
    }

    fn new_inner(
        mode_source: ModeSource,
        transport: Box<dyn EntityEventTransport>,
        backend: Box<dyn EntityCopyBackend>,
        logger: Option<LogHandle>,
    ) -> Self {
        Self {
            book: EntityBook::new(),
            digest: DigestAssembler::new(),
            mode_source,
            transport,
            backend,
            logger,
            local_player_id: 0,
            session_active: false,
            was_follower: false,
            world_dirty: false,
            pending_destroys: Vec::new(),
        }
    }

    #[inline]
    pub fn book(&self) -> &EntityBook {
        &self.book
    }

    #[inline]
    pub fn book_mut(&mut self) -> &mut EntityBook {
        self.world_dirty = true;
        &mut self.book
    }

    /// Processes a single [`EntityEventIn`] directly (also called from [`SyncModule::on_message`]).
    pub fn handle_event(&mut self, ev: EntityEventIn, now: Instant) {
        if self.mode_source.mode() != WorldMode::Shared {
            return;
        }
        match ev {
            EntityEventIn::Admitted(msg) => {
                let outcome = self.book.on_admitted(msg, self.local_player_id, now);
                if !matches!(outcome, AdmitOutcome::Ignored) {
                    self.world_dirty = true;
                }
            }
            EntityEventIn::OwnerChange(msg) => {
                let outcome = self.book.on_owner_change(msg, self.local_player_id, now);
                if !matches!(
                    outcome,
                    OwnerChangeOutcome::Unknown | OwnerChangeOutcome::StaleGeneration
                ) {
                    self.world_dirty = true;
                }
            }
            EntityEventIn::Despawn(msg) => {
                if let DespawnOutcome::Removed(rem) =
                    self.book.on_despawn(msg, self.local_player_id)
                {
                    if rem.was_remote && rem.local_entity != 0 {
                        self.pending_destroys.push(rem);
                    }
                    self.world_dirty = true;
                }
            }
            EntityEventIn::State { msg, .. } => {
                let mut any = false;
                for entry in msg.entries {
                    any |= self.book.on_entity_state(entry, now);
                }
                if any {
                    self.world_dirty = true;
                }
            }
            EntityEventIn::Digest(msg) => {
                if let Some(assembled) = self.digest.push(&msg) {
                    let plan = self
                        .book
                        .plan_digest_repair(&assembled, self.local_player_id);
                    if !plan.is_clean() {
                        let removed = self
                            .book
                            .apply_digest_repair(&plan, self.local_player_id);
                        for rem in removed {
                            if rem.was_remote && rem.local_entity != 0 {
                                self.pending_destroys.push(rem);
                            }
                        }
                        self.world_dirty = true;
                    }
                }
            }
            EntityEventIn::Hit { .. } | EntityEventIn::Looks { .. } => {
                // Consumed by ped/traffic layers built atop Foundation.
            }
        }
    }

    fn publish_to_world(&mut self) {
        let local_id = self.local_player_id;
        world::with_world(|w| {
            w.entity_copies.clear();
            w.entity_hints.clear();
            for entry in self.book.iter() {
                let (pos, parked, dead) = entry.state_summary();
                w.entity_hints.insert(
                    entry.net_id,
                    EntityWorldHint {
                        owner_id: entry.owner_id,
                        kind: entry.kind,
                        model: entry.model,
                        pos,
                        parked,
                        dead,
                        entity: entry.local_entity,
                    },
                );
                if entry.owner_id != local_id {
                    w.entity_copies.insert(
                        entry.net_id,
                        EntityCopy {
                            entity: entry.local_entity,
                            kind: entry.kind,
                            owner_id: entry.owner_id,
                            model: entry.model,
                        },
                    );
                }
            }
        });
        self.world_dirty = false;
    }

    fn clear_world_entries(&mut self) {
        world::with_world(|w| {
            w.entity_copies.clear();
            w.entity_hints.clear();
        });
        self.world_dirty = false;
    }

    fn flush_pending_destroys(&mut self, ctx: &mut TickCtx<'_>) {
        // Destroy peds (occupants) before vehicles for safety.
        let mut peds = Vec::new();
        let mut vehs = Vec::new();
        for rem in self.pending_destroys.drain(..) {
            if rem.local_entity == 0 {
                continue;
            }
            match rem.kind {
                EntityKind::Ped => peds.push(rem),
                EntityKind::Vehicle => vehs.push(rem),
            }
        }
        for rem in peds.into_iter().chain(vehs) {
            self.backend
                .destroy_copy(ctx, rem.net_id, rem.kind, rem.local_entity);
        }
    }
}

impl SyncModule for EntitiesModule {
    fn name(&self) -> &'static str {
        "entities"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, info: &SessionStartInfo) {
        self.local_player_id = info.local_player_id;
        self.session_active = true;
        self.was_follower = false;
        self.book.clear();
        self.digest.clear();
        self.pending_destroys.clear();
        self.clear_world_entries();
    }

    fn on_session_end(&mut self, _reason: &str) {
        self.session_active = false;
        self.was_follower = false;
        self.book.clear();
        self.digest.clear();
        self.pending_destroys.clear();
        self.clear_world_entries();
    }

    fn on_message(&mut self, msg: &InboundMsg) {
        if !self.session_active || self.mode_source.mode() != WorldMode::Shared {
            return;
        }
        let now = Instant::now();
        match msg {
            InboundMsg::EntityAdmitted(m) => self.handle_event(EntityEventIn::Admitted(*m), now),
            InboundMsg::EntityOwnerChange(m) => {
                self.handle_event(EntityEventIn::OwnerChange(*m), now)
            }
            InboundMsg::EntityDespawn(m) => self.handle_event(EntityEventIn::Despawn(*m), now),
            InboundMsg::EntityState {
                seq,
                timestamp_ms,
                msg,
            } => self.handle_event(
                EntityEventIn::State {
                    seq: *seq,
                    timestamp_ms: *timestamp_ms,
                    msg: msg.clone(),
                },
                now,
            ),
            InboundMsg::EntityListDigest(m) => {
                self.handle_event(EntityEventIn::Digest(m.clone()), now)
            }
            _ => {}
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if !self.session_active {
            return;
        }
        if self.mode_source.mode() != WorldMode::Shared {
            if !self.book.is_empty() || self.world_dirty {
                self.book.clear();
                self.digest.clear();
                self.clear_world_entries();
            }
            self.was_follower = false;
            return;
        }

        // Drain any transport-adapter inbound events.
        let extra = self.transport.drain_inbound();
        for ev in extra {
            self.handle_event(ev, ctx.now);
        }

        // On leaving Follower mode, destroy all remote copies (occupants first).
        let is_follower = world::with_world(|w| w.population_role.role == Role::Follower);
        if self.was_follower && !is_follower {
            let drained = self.book.drain_remote_copies(self.local_player_id);
            for rem in drained {
                if rem.local_entity != 0 {
                    self.pending_destroys.push(rem);
                }
            }
            self.world_dirty = true;
        }
        self.was_follower = is_follower;

        // Expire 4 s grace timers.
        let expiry = self.book.expire_grace(self.local_player_id, ctx.now);
        for rem in expiry.expired_remote_copies {
            if rem.local_entity != 0 {
                self.pending_destroys.push(rem);
            }
            self.world_dirty = true;
        }
        for (net_id, generation) in expiry.expired_owned_ids {
            self.transport.send_event(
                Some(ctx.outbound),
                EntityEventOut::Despawn {
                    net_id,
                    reason: DespawnReason::OutOfRange,
                    generation,
                },
            );
            self.world_dirty = true;
        }

        // Execute queued remote copy destructions (peds before vehicles).
        if !self.pending_destroys.is_empty() {
            self.flush_pending_destroys(ctx);
        }

        // Sync live copies & hints to SyncWorld so `protect`, `mission_lock`, `population`, and
        // `empty_world` see them in the same tick.
        if self.world_dirty {
            self.publish_to_world();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::NetQueues;
    use crate::session::SessionSnapshot;
    use crate::sync::population::PopulationRole;
    use gottwoapples_game::budget::FrameBudget;
    use gottwoapples_game::rva::RvaTable;
    use gottwoapples_mp_proto::{CompactCarState, CompactPedState};
    use std::sync::Mutex;

    fn sample_car_state(pos: [f32; 3], parked: bool) -> CompactEntityState {
        CompactEntityState::Vehicle(CompactCarState {
            pos,
            flags: if parked { tflag::PARKED } else { 0 },
            ..CompactCarState::default()
        })
    }

    fn sample_ped_state(pos: [f32; 3]) -> CompactEntityState {
        CompactEntityState::Ped(CompactPedState {
            pos,
            ..CompactPedState::default()
        })
    }

    #[test]
    fn admit_tokens_bidirectional_binding_and_dedup() {
        let mut book = EntityBook::new();
        let t0 = Instant::now();

        let req = book
            .request_admit(0x1000_0001, 0xCAFE, sample_car_state([1.0, 2.0, 3.0], false), t0)
            .expect("admit request");
        assert_ne!(req.local_token, 0);
        assert!(book.is_tracked_or_pending(0x1000_0001));
        assert!(
            book.request_admit(0x1000_0001, 0xCAFE, sample_car_state([1.0, 2.0, 3.0], false), t0)
                .is_none(),
            "duplicate pending entity must be refused"
        );

        // Wrong model echoed -> ignored.
        let bad = EntityAdmitted {
            local_token: req.local_token,
            net_id: REGISTRY_NET_ID_BASE + 1,
            owner_id: 1,
            kind: EntityKind::Vehicle,
            model: 0xDEAD,
            generation: 1,
        };
        // Note: bad removes the pending token and rejects mismatched model.
        assert_eq!(book.on_admitted(bad, 1, t0), AdmitOutcome::Ignored);

        // Request again and admit properly.
        let req2 = book
            .request_admit(0x1000_0001, 0xCAFE, sample_car_state([1.0, 2.0, 3.0], false), t0)
            .expect("second admit request");
        let ok = EntityAdmitted {
            local_token: req2.local_token,
            net_id: REGISTRY_NET_ID_BASE + 2,
            owner_id: 1,
            kind: EntityKind::Vehicle,
            model: 0xCAFE,
            generation: 2,
        };
        assert_eq!(
            book.on_admitted(ok, 1, t0),
            AdmitOutcome::BoundOwned {
                net_id: REGISTRY_NET_ID_BASE + 2,
                local_entity: 0x1000_0001,
            }
        );
        assert_eq!(book.local_of(REGISTRY_NET_ID_BASE + 2), Some(0x1000_0001));
        assert_eq!(book.net_id_of(0x1000_0001), Some(REGISTRY_NET_ID_BASE + 2));

        // Remote admit + bind_copy.
        let remote = EntityAdmitted {
            local_token: 0,
            net_id: REGISTRY_NET_ID_BASE + 3,
            owner_id: 2,
            kind: EntityKind::Ped,
            model: 0xBEEF,
            generation: 3,
        };
        assert_eq!(
            book.on_admitted(remote, 1, t0),
            AdmitOutcome::AddedRemote {
                net_id: REGISTRY_NET_ID_BASE + 3,
                owner_id: 2,
            }
        );
        assert_eq!(book.local_of(REGISTRY_NET_ID_BASE + 3), None);
        assert!(book.bind_copy(REGISTRY_NET_ID_BASE + 3, 0x2000_0003));
        assert_eq!(book.local_of(REGISTRY_NET_ID_BASE + 3), Some(0x2000_0003));
        assert_eq!(book.net_id_of(0x2000_0003), Some(REGISTRY_NET_ID_BASE + 3));
    }

    #[test]
    fn generation_checks_reject_stale_owner_change_and_despawn() {
        let mut book = EntityBook::new();
        let t0 = Instant::now();
        let id = REGISTRY_NET_ID_BASE + 10;

        book.on_admitted(
            EntityAdmitted {
                local_token: 0,
                net_id: id,
                owner_id: 2,
                kind: EntityKind::Vehicle,
                model: 0x123,
                generation: 10,
            },
            1,
            t0,
        );
        assert!(book.bind_copy(id, 0x3000_0010));

        // Stale owner change (gen 9 < 10) -> ignored.
        assert_eq!(
            book.on_owner_change(
                EntityOwnerChange {
                    net_id: id,
                    new_owner_id: 1,
                    generation: 9,
                },
                1,
                t0,
            ),
            OwnerChangeOutcome::StaleGeneration
        );
        assert_eq!(book.get(id).unwrap().owner_id, 2);

        // Fresh owner change (gen 11) -> becomes owner!
        assert_eq!(
            book.on_owner_change(
                EntityOwnerChange {
                    net_id: id,
                    new_owner_id: 1,
                    generation: 11,
                },
                1,
                t0,
            ),
            OwnerChangeOutcome::BecameOwner {
                net_id: id,
                local_entity: 0x3000_0010,
            }
        );

        // Stale despawn (gen 10 < 11) -> ignored!
        assert_eq!(
            book.on_despawn(
                EntityDespawn {
                    net_id: id,
                    reason: DespawnReason::OwnerLeft,
                    generation: 10,
                },
                1,
            ),
            DespawnOutcome::StaleGeneration
        );
        assert!(book.get(id).is_some());

        // Fresh despawn (gen 12) -> removed cleanly from both maps.
        assert_eq!(
            book.on_despawn(
                EntityDespawn {
                    net_id: id,
                    reason: DespawnReason::Destroyed,
                    generation: 12,
                },
                1,
            ),
            DespawnOutcome::Removed(RemovedEntity {
                net_id: id,
                local_entity: 0x3000_0010,
                kind: EntityKind::Vehicle,
                was_remote: false,
            })
        );
        assert!(book.get(id).is_none());
        assert_eq!(book.net_id_of(0x3000_0010), None);
    }

    #[test]
    fn four_second_grace_expires_silent_remote_and_missing_owned_entities() {
        let mut book = EntityBook::new();
        let t0 = Instant::now();

        // Remote entity
        let rem_id = REGISTRY_NET_ID_BASE + 20;
        book.on_admitted(
            EntityAdmitted {
                local_token: 0,
                net_id: rem_id,
                owner_id: 2,
                kind: EntityKind::Ped,
                model: 0xAA,
                generation: 1,
            },
            1,
            t0,
        );
        book.bind_copy(rem_id, 0x4000_0020);

        // Owned entity
        let req = book
            .request_admit(0x4000_0021, 0xBB, sample_car_state([5.0, 5.0, 0.0], false), t0)
            .unwrap();
        let own_id = REGISTRY_NET_ID_BASE + 21;
        book.on_admitted(
            EntityAdmitted {
                local_token: req.local_token,
                net_id: own_id,
                owner_id: 1,
                kind: EntityKind::Vehicle,
                model: 0xBB,
                generation: 2,
            },
            1,
            t0,
        );
        // Mark owned entity missing at t0 + 1 s.
        book.mark_owned_missing(own_id, t0 + Duration::from_secs(1));

        // At t0 + 3.9 s: neither has expired.
        let exp1 = book.expire_grace(1, t0 + Duration::from_millis(3900));
        assert!(exp1.expired_remote_copies.is_empty());
        assert!(exp1.expired_owned_ids.is_empty());

        // At t0 + 4.0 s: remote copy expires, owned entity still has 1 s grace left.
        let exp2 = book.expire_grace(1, t0 + Duration::from_secs(4));
        assert_eq!(exp2.expired_remote_copies.len(), 1);
        assert_eq!(exp2.expired_remote_copies[0].net_id, rem_id);
        assert!(exp2.expired_owned_ids.is_empty());

        // At t0 + 5.0 s: owned entity's 4 s missing grace expires.
        let exp3 = book.expire_grace(1, t0 + Duration::from_secs(5));
        assert_eq!(exp3.expired_owned_ids, vec![(own_id, 2)]);
        assert!(book.is_empty());
    }

    #[test]
    fn multipart_digest_repair_removes_stale_and_spares_newer_admits() {
        let mut book = EntityBook::new();
        let mut asm = DigestAssembler::new();
        let t0 = Instant::now();

        let id_keep = REGISTRY_NET_ID_BASE + 1;
        let id_stale_remote = REGISTRY_NET_ID_BASE + 2;
        let id_fresh_admit = REGISTRY_NET_ID_BASE + 3;
        let id_missing_from_book = REGISTRY_NET_ID_BASE + 99;

        for (id, generation) in [(id_keep, 5), (id_stale_remote, 6), (id_fresh_admit, 20)] {
            book.on_admitted(
                EntityAdmitted {
                    local_token: 0,
                    net_id: id,
                    owner_id: 2,
                    kind: EntityKind::Vehicle,
                    model: 0x55,
                    generation,
                },
                1,
                t0,
            );
            book.bind_copy(id, 0x5000_0000 + u64::from(id & 0xFF));
        }

        // Multi-part digest at generation 10 containing [id_keep, id_missing_from_book].
        let part0 = EntityListDigest {
            generation: 10,
            part: 0,
            parts: 2,
            net_ids: vec![id_keep],
        };
        let part1 = EntityListDigest {
            generation: 10,
            part: 1,
            parts: 2,
            net_ids: vec![id_missing_from_book],
        };
        assert!(asm.push(&part0).is_none());
        let assembled = asm.push(&part1).expect("complete digest");
        assert_eq!(assembled.generation, 10);

        let plan = book.plan_digest_repair(&assembled, 1);
        assert_eq!(plan.stale_remote_ids, vec![id_stale_remote]);
        assert!(plan.stale_owned_ids.is_empty());
        assert_eq!(plan.missing_from_book, vec![id_missing_from_book]);

        let removed = book.apply_digest_repair(&plan, 1);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].net_id, id_stale_remote);
        assert!(book.get(id_keep).is_some());
        assert!(book.get(id_stale_remote).is_none());
        assert!(
            book.get(id_fresh_admit).is_some(),
            "entity admitted at gen 20 must survive digest at gen 10"
        );
    }

    struct FakeTransport {
        sent: Arc<Mutex<Vec<EntityEventOut>>>,
        inbox: Arc<Mutex<Vec<EntityEventIn>>>,
    }

    impl EntityEventTransport for FakeTransport {
        fn send_event(&mut self, _outbound: Option<&OutboundSender>, ev: EntityEventOut) {
            self.sent.lock().unwrap().push(ev);
        }
        fn drain_inbound(&mut self) -> Vec<EntityEventIn> {
            std::mem::take(&mut *self.inbox.lock().unwrap())
        }
    }

    struct FakeCopyBackend {
        destroyed: Arc<Mutex<Vec<(u32, EntityKind, u64)>>>,
    }

    impl EntityCopyBackend for FakeCopyBackend {
        fn destroy_copy(
            &mut self,
            _ctx: &mut TickCtx<'_>,
            net_id: u32,
            kind: EntityKind,
            entity: u64,
        ) {
            self.destroyed.lock().unwrap().push((net_id, kind, entity));
        }
    }

    #[test]
    fn entities_module_publishes_to_sync_world_and_clears_on_leaving_follower() {
        world::clear();
        let mode = Arc::new(AtomicU8::new(WorldMode::Shared as u8));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let destroyed = Arc::new(Mutex::new(Vec::new()));

        let mut module = EntitiesModule::with_backends(
            Arc::clone(&mode),
            Box::new(FakeTransport {
                sent: Arc::clone(&sent),
                inbox: Arc::clone(&inbox),
            }),
            Box::new(FakeCopyBackend {
                destroyed: Arc::clone(&destroyed),
            }),
            None,
        );
        let info = SessionStartInfo {
            local_player_id: 1,
            local_player_name: "Wren".into(),
            server_name: "Test".into(),
            host_name: "Host".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: gottwoapples_mp_proto::caps::ALL_V3,
            is_hosting: false,
        };
        module.on_session_start(&info);

        world::with_world(|w| {
            w.population_role = PopulationRole {
                group_id: 1,
                role: Role::Follower,
                owner_id: 2,
            };
        });

        let t0 = Instant::now();
        let car_id = REGISTRY_NET_ID_BASE + 1;
        let ped_id = REGISTRY_NET_ID_BASE + 2;
        module.handle_event(
            EntityEventIn::Admitted(EntityAdmitted {
                local_token: 0,
                net_id: car_id,
                owner_id: 2,
                kind: EntityKind::Vehicle,
                model: 0xAA,
                generation: 1,
            }),
            t0,
        );
        module.handle_event(
            EntityEventIn::Admitted(EntityAdmitted {
                local_token: 0,
                net_id: ped_id,
                owner_id: 2,
                kind: EntityKind::Ped,
                model: 0xBB,
                generation: 2,
            }),
            t0,
        );
        module.book_mut().bind_copy(car_id, 0x7000_0001);
        module.book_mut().bind_copy(ped_id, 0x7000_0002);
        module.handle_event(
            EntityEventIn::State {
                seq: 1,
                timestamp_ms: 100,
                msg: EntityStateMsg {
                    entries: vec![
                        EntityStateEntry {
                            net_id: car_id,
                            state: sample_car_state([10.0, 20.0, 5.0], false),
                        },
                        EntityStateEntry {
                            net_id: ped_id,
                            state: sample_ped_state([12.0, 20.0, 5.0]),
                        },
                    ],
                },
            },
            t0,
        );

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let mut tick = |now: Instant| {
            let mut budget = FrameBudget::start_frame();
            let mut ctx = TickCtx {
                game: None,
                title_base: 0,
                rvas: &rvas,
                budget: &mut budget,
                outbound: &outbound,
                session: &snap,
                now,
                dt_secs: 0.016,
                logger: None,
            };
            module.on_tick(&mut ctx);
        };

        tick(t0);
        world::with_world(|w| {
            assert!(w.is_copy(0x7000_0001));
            assert!(w.is_copy(0x7000_0002));
            assert_eq!(w.entity_copies.len(), 2);
        });

        // Leave Follower -> Solo: copies must be destroyed with Peds BEFORE Vehicles!
        world::with_world(|w| {
            w.population_role = PopulationRole::solo();
        });
        tick(t0 + Duration::from_millis(50));
        let dest = destroyed.lock().unwrap().clone();
        assert_eq!(
            dest,
            vec![
                (ped_id, EntityKind::Ped, 0x7000_0002),
                (car_id, EntityKind::Vehicle, 0x7000_0001),
            ],
            "occupants/peds must be destroyed before vehicles"
        );
        world::with_world(|w| {
            assert!(w.entity_copies.is_empty());
        });
        world::clear();
    }
}
