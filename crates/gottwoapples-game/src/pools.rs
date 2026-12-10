//! Entity pool slabs, O(1) slot-indexed tables, bitsets, and incremental
//! generation-aware pool scanning.
//!
//! Implements the architecture from `docs/research/mp2/s5-perf.md` (§3.2–§3.3):
//!
//! - Pool headers (`vehicle_pool`, `ped_pool`, `object_pool`) are loaded once
//!   into a [`PoolSlab`] and re-validated once per frame via a single pointer
//!   check (`revalidate_or_reload`).
//! - [`PoolIndex::scan_slice`] walks a bounded slice of `N` slots per frame
//!   (e.g. `N = 64`), comparing the 32-bit `flags[i]` word and its 10-bit
//!   engine generation counter (`0x07FE_0000`) against the previous scan to
//!   detect spawns, ABA slot recycling, and despawns without reading immutable
//!   metadata more than once per entity lifetime.
//! - [`SlotBitset`] replaces `O(N)` `Vec::contains` exclusion checks with a
//!   1 ns bit test.

use core::hash::{BuildHasher, Hasher};
use std::collections::HashMap;

use crate::entity::unpack_sector_pos;
use crate::mem::{GEN_MASK, GEN_SHIFT, PoolSlab, USER_MAX_ADDR, USER_MIN_ADDR, veh_read};
use crate::rva::RvaTable;

/// Identifies one of the three primary RAGE world entity pools.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PoolKind {
    Vehicle,
    Ped,
    Object,
}

/// Extracts the 10-bit engine generation counter (`0..1024`) from a pool
/// slot's 32-bit `flags[i]` word.
#[inline]
pub const fn extract_gen(flags: u32) -> u16 {
    ((flags & GEN_MASK) >> GEN_SHIFT) as u16
}

/// Packs a 10-bit generation counter back into the `GEN_MASK` bit position.
#[inline]
pub const fn pack_gen_bits(generation: u16) -> u32 {
    ((generation as u32) << GEN_SHIFT) & GEN_MASK
}

/// Fast zero-dependency Fx-style integer hasher for small `HashMap` lookups
/// (e.g. `net_id: u16 -> EntityKey`).
#[derive(Clone, Copy, Debug, Default)]
pub struct FxHasher {
    hash: u64,
}

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

impl FxHasher {
    #[inline]
    fn add_word(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add_word(u64::from_ne_bytes(chunk.try_into().unwrap()));
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut tail = [0u8; 8];
            tail[..rem.len()].copy_from_slice(rem);
            self.add_word(u64::from_ne_bytes(tail));
        }
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add_word(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_word(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_word(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_word(i as u64);
    }
}

/// [`BuildHasher`] producing [`FxHasher`] instances.
#[derive(Clone, Copy, Debug, Default)]
pub struct FxBuildHasher;

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;

    #[inline]
    fn build_hasher(&self) -> FxHasher {
        FxHasher::default()
    }
}

/// Compact bitset indexed by pool slot (`max_count <= 4096` fits in 512 bytes /
/// 8 cache lines).
///
/// Replaces `O(N)` `exclude.contains(&ent)` and `in_cars.contains(&ped)` scans
/// with an O(1) bounds-checked bit test.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlotBitset {
    max_count: usize,
    words: Vec<u64>,
}

impl SlotBitset {
    /// Creates an empty bitset sized for `max_count` slots.
    pub fn new(max_count: usize) -> Self {
        Self {
            max_count,
            words: vec![0; max_count.div_ceil(64)],
        }
    }

    /// Returns the number of addressable slots.
    #[inline]
    pub const fn len(&self) -> usize {
        self.max_count
    }

    /// Returns `true` if `len() == 0`.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.max_count == 0
    }

    /// Clears all bits to `0`.
    #[inline]
    pub fn clear(&mut self) {
        self.words.fill(0);
    }

    /// Resizes for a new pool `max_count` and clears all bits.
    pub fn resize_and_clear(&mut self, max_count: usize) {
        self.max_count = max_count;
        self.words.clear();
        self.words.resize(max_count.div_ceil(64), 0);
    }

    /// Marks `slot` as present (no-op if `slot >= self.len()`).
    #[inline]
    pub fn set(&mut self, slot: usize) {
        if slot < self.max_count {
            self.words[slot >> 6] |= 1u64 << (slot & 63);
        }
    }

    /// Marks `slot` as absent (no-op if `slot >= self.len()`).
    #[inline]
    pub fn unset(&mut self, slot: usize) {
        if slot < self.max_count {
            self.words[slot >> 6] &= !(1u64 << (slot & 63));
        }
    }

    /// Returns `true` if `slot` is set (`false` if out of range).
    #[inline]
    pub fn test(&self, slot: usize) -> bool {
        slot < self.max_count && (self.words[slot >> 6] & (1u64 << (slot & 63))) != 0
    }

    /// Returns the number of set bits in this bitset.
    pub fn count_ones(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }
}

/// Stable handle to a tracked pool entity: `(slot, generation)` is immune to ABA
/// pointer reuse when the engine frees a slot and spawns a new entity into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EntityKey {
    /// Zero-based pool slot index.
    pub slot: u16,
    /// 10-bit engine generation counter (`(flags & GEN_MASK) >> 17`).
    pub generation: u16,
}

/// Cached per-slot entity snapshot maintained by [`PoolIndex`].
///
/// Immutable metadata (`entity_id`, `model_hash64`, `pop_type`) is read once
/// when the slot becomes live or its generation changes.
#[derive(Clone, Copy, Debug)]
pub struct IndexedEntity {
    /// ABA-safe `(slot, gen)` key.
    pub key: EntityKey,
    /// Entity base pointer (`storage + slot * elem_size`).
    pub ptr: usize,
    /// Engine entity ID (`[ent + ped_entity_id]`).
    pub entity_id: u32,
    /// 64-bit model hash (`[[ent + entity_model_info_off] + model_info_hash64_off]`).
    pub model_hash64: u64,
    /// 4-bit population type (`(pop_word >> 18) & 0xF`).
    pub pop_type: u8,
    /// Optional lazily-populated law-enforcement flag.
    pub is_law: bool,
    /// Last sampled world position `[x, y, z]`.
    pub last_pos: [f32; 3],
    /// Smoothed finite-difference velocity estimate `[vx, vy, vz]` in m/s.
    pub last_vel: [f32; 3],
    /// Timestamp (ms) of `last_pos`.
    pub last_pos_ms: f64,
}

/// Lifecycle transition observed by [`PoolIndex::scan_slice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolEvent {
    /// Previously empty slot became live.
    Spawned { key: EntityKey, ptr: usize },
    /// Live slot's generation counter changed (old entity despawned and new
    /// entity reused the same slot between visits).
    Recycled {
        prev_key: EntityKey,
        new_key: EntityKey,
        ptr: usize,
    },
    /// Previously live slot became dead.
    Despawned { key: EntityKey, ptr: usize },
}

/// Entity struct field offsets used by [`PoolIndex::scan_slice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolOffsets {
    /// Packed 32m-sector position offset (`ped_pos_packed`, default `0x70`).
    pub off_pos: usize,
    /// Entity pool ID offset (`ped_entity_id`, default `0x9C`).
    pub off_ent_id: usize,
    /// Population flags word offset (`entity_pop_flags_off`, default `0xE8`).
    pub off_pop: usize,
    /// `CBaseModelInfo*` pointer offset inside `CEntity` (`0x20`).
    pub off_model_info: usize,
    /// 64-bit model hash offset inside `CBaseModelInfo` (`0x60`).
    pub off_model_hash64: usize,
}

impl Default for PoolOffsets {
    fn default() -> Self {
        Self {
            off_pos: 0x70,
            off_ent_id: 0x9C,
            off_pop: 0xE8,
            off_model_info: 0x20,
            off_model_hash64: 0x60,
        }
    }
}

impl PoolOffsets {
    /// Constructs [`PoolOffsets`] from a loaded [`RvaTable`].
    pub fn from_rvas(rvas: &RvaTable) -> Self {
        Self {
            off_pos: rvas.ped_pos_packed as usize,
            off_ent_id: rvas.ped_entity_id as usize,
            off_pop: rvas.entity_pop_flags_off as usize,
            off_model_info: rvas.entity_model_info_off as usize,
            off_model_hash64: rvas.model_info_hash64_off as usize,
        }
    }
}

/// Primary O(1) mirror of a single RAGE entity pool (`vehicle_pool`,
/// `ped_pool`, or `object_pool`).
///
/// Combines:
/// - A validated Tier 1 [`PoolSlab`] for zero-syscall reads.
/// - An incremental cursor scanner (`scan_slice`) using the engine's 10-bit
///   slot generation counter.
/// - A flat slot-indexed table (`slots[slot]`) for O(1) pointer lookups.
/// - [`SlotBitset`] bitmasks (`live_bits`, `excluded`, `seated_in_car`) for
///   O(1) membership checks.
/// - A secondary `net_id: u16 -> EntityKey` map backed by [`FxBuildHasher`].
pub struct PoolIndex {
    /// Validated Tier 1 pool slab backing this index.
    pub slab: PoolSlab,
    cursor: usize,
    prev_flags: Vec<u32>,
    slots: Vec<Option<IndexedEntity>>,
    /// Bitset of slots currently believed live by the incremental scanner.
    pub live_bits: SlotBitset,
    /// Bitset of excluded slots (local player, remote peers, copies, trainer spawns).
    pub excluded: SlotBitset,
    /// Bitset of ped slots currently seated inside vehicles.
    pub seated_in_car: SlotBitset,
    by_net_id: HashMap<u16, EntityKey, FxBuildHasher>,
}

impl PoolIndex {
    /// Creates an empty `PoolIndex` over an already-validated [`PoolSlab`].
    pub fn new(slab: PoolSlab) -> Self {
        let max = slab.max_count;
        Self {
            slab,
            cursor: 0,
            prev_flags: vec![0; max],
            slots: vec![None; max],
            live_bits: SlotBitset::new(max),
            excluded: SlotBitset::new(max),
            seated_in_car: SlotBitset::new(max),
            by_net_id: HashMap::with_capacity_and_hasher(128, FxBuildHasher),
        }
    }

    /// Loads a pool slab from `base + pool_rva` via Tier 2 [`veh_read`] and
    /// initializes a fresh [`PoolIndex`].
    pub fn load(base: u64, rvas: &RvaTable, pool_rva: u64) -> Option<Self> {
        if base == 0 || pool_rva == 0 {
            return None;
        }
        let pool_ptr_addr = usize::try_from(base.checked_add(pool_rva)?).ok()?;
        let slab = PoolSlab::load(
            pool_ptr_addr,
            rvas.pool_storage as usize,
            rvas.pool_elem_size as usize,
            rvas.pool_max_count as usize,
            rvas.pool_flags as usize,
        )?;
        Some(Self::new(slab))
    }

    /// Re-validates the live pool pointer once per frame (~6 ns, 0 syscalls).
    ///
    /// If the pool pointer and `storage` base are unchanged, returns `true`
    /// immediately. If the pool was reallocated (e.g. map/session reload),
    /// reloads the slab and resets cached slot state. Returns `false` if the
    /// pool is currently unmapped or null.
    pub fn revalidate_or_reload(&mut self, base: u64, rvas: &RvaTable, pool_rva: u64) -> bool {
        if base == 0 || pool_rva == 0 {
            return false;
        }
        let Some(pool_ptr_addr) = base
            .checked_add(pool_rva)
            .and_then(|a| usize::try_from(a).ok())
        else {
            return false;
        };
        if self.slab.revalidate(pool_ptr_addr, rvas.pool_storage as usize) {
            return true;
        }
        let Some(new_slab) = PoolSlab::load(
            pool_ptr_addr,
            rvas.pool_storage as usize,
            rvas.pool_elem_size as usize,
            rvas.pool_max_count as usize,
            rvas.pool_flags as usize,
        ) else {
            return false;
        };
        self.reset_with_slab(new_slab);
        true
    }

    /// Replaces the backing slab and clears all cached slot state.
    pub fn reset_with_slab(&mut self, slab: PoolSlab) {
        let max = slab.max_count;
        self.slab = slab;
        self.cursor = 0;
        self.prev_flags.clear();
        self.prev_flags.resize(max, 0);
        self.slots.clear();
        self.slots.resize(max, None);
        self.live_bits.resize_and_clear(max);
        self.excluded.resize_and_clear(max);
        self.seated_in_car.resize_and_clear(max);
        self.by_net_id.clear();
    }

    /// Current incremental scan cursor (`0..slab.max_count`).
    #[inline]
    pub const fn cursor(&self) -> usize {
        self.cursor
    }

    /// Number of slots currently marked live in `live_bits`.
    #[inline]
    pub fn live_count(&self) -> usize {
        self.live_bits.count_ones()
    }

    /// Returns the slot index for `ent` if it is a valid aligned pointer inside
    /// this pool slab.
    #[inline]
    pub fn slot_of_ptr(&self, ent: usize) -> Option<usize> {
        self.slab.slot_of_ptr(ent)
    }

    /// O(1), zero-syscall liveness check directly against the pool slab's
    /// `flags[slot]` word.
    #[inline]
    pub fn is_live(&self, ent: usize) -> bool {
        self.slab.slot_if_live(ent, None).is_some()
    }

    /// O(1) liveness check plus Tier 2 vtable + `vtable[1]` pointer sanity
    /// verification (syscall-free equivalent of `trainer::is_entity_live_in_pool`).
    #[inline]
    pub fn is_live_with_vtable(&self, ent: usize, expected_gen: Option<u32>) -> bool {
        if self.slab.slot_if_live(ent, expected_gen).is_none() {
            return false;
        }
        let Some(vt) = self.slab.read_field_in_entity::<u64>(ent, 0) else {
            return false;
        };
        let vt_usize = vt as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&vt_usize) {
            return false;
        }
        veh_read::<u64>(vt_usize + 8).is_some_and(|fn_ptr| {
            let p = fn_ptr as usize;
            (USER_MIN_ADDR..USER_MAX_ADDR).contains(&p)
        })
    }

    /// O(1), zero-syscall liveness + generation check for an [`EntityKey`].
    #[inline]
    pub fn is_key_live(&self, key: EntityKey) -> bool {
        let Some(fl) = self.slab.read_slot_flags(usize::from(key.slot)) else {
            return false;
        };
        self.slab.is_flags_live(fl) && extract_gen(fl) == key.generation
    }

    /// Incrementally scans `budget_slots` (e.g. 64) slots starting from the
    /// saved cursor (~1–5 µs, zero syscalls).
    ///
    /// - Unchanged dead slots are skipped in one branch.
    /// - Despawned slots are cleared from `slots` and `live_bits`.
    /// - Newly live or generation-recycled slots read immutable metadata
    ///   (`entity_id`, `pop_type`, `model_hash64`) once.
    /// - Still-live slots with unchanged generation skip immutable metadata
    ///   reads and only update `last_pos` and smoothed `last_vel`.
    ///
    /// Returns the number of live slots visited in this slice.
    pub fn scan_slice(
        &mut self,
        budget_slots: usize,
        offsets: &PoolOffsets,
        now_ms: f64,
        mut events: Option<&mut Vec<PoolEvent>>,
    ) -> usize {
        let max = self.slab.max_count;
        if max == 0 || budget_slots == 0 {
            return 0;
        }
        let n = budget_slots.min(max);
        let mut live_touched = 0usize;

        for _ in 0..n {
            let i = self.cursor;
            self.cursor = if i + 1 == max { 0 } else { i + 1 };

            let Some(fl) = self.slab.read_slot_flags(i) else {
                continue;
            };
            let prev = self.prev_flags[i];
            let live = self.slab.is_flags_live(fl);
            let was_live = self.slab.is_flags_live(prev);
            self.prev_flags[i] = fl;

            let ent = self.slab.storage + i * self.slab.elem_size;

            if !live {
                if was_live {
                    let prev_key = self.slots[i]
                        .map(|e| e.key)
                        .unwrap_or(EntityKey {
                            slot: i as u16,
                            generation: extract_gen(prev),
                        });
                    self.slots[i] = None;
                    self.live_bits.unset(i);
                    if let Some(ev) = events.as_deref_mut() {
                        ev.push(PoolEvent::Despawned {
                            key: prev_key,
                            ptr: ent,
                        });
                    }
                }
                continue;
            }

            live_touched += 1;
            let generation = extract_gen(fl);
            let gen_changed = ((fl ^ prev) & GEN_MASK) != 0;
            let needs_init = !was_live || gen_changed || self.slots[i].is_none();

            let Some(raw_pos) = self.slab.read_field_in_entity::<[u32; 4]>(ent, offsets.off_pos)
            else {
                continue;
            };
            let pos = unpack_sector_pos(raw_pos);
            if !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
                continue;
            }

            if needs_init {
                let prev_key = self.slots[i].map(|e| e.key);
                let entity_id = self
                    .slab
                    .read_field_in_entity::<u32>(ent, offsets.off_ent_id)
                    .unwrap_or(0);
                let pop_word = self
                    .slab
                    .read_field_in_entity::<u32>(ent, offsets.off_pop)
                    .unwrap_or(0);
                // Pointer chase `[ent + off_model_info] -> [mi + off_model_hash64]`
                // via Tier 2 VEH read (only once per entity lifetime!).
                let model_hash64 = self
                    .slab
                    .read_field_in_entity::<u64>(ent, offsets.off_model_info)
                    .and_then(|mi| {
                        let mi_addr = usize::try_from(mi).ok()?;
                        let hash_addr = mi_addr.checked_add(offsets.off_model_hash64)?;
                        veh_read::<u64>(hash_addr)
                    })
                    .unwrap_or(0);

                let new_key = EntityKey {
                    slot: i as u16,
                    generation,
                };
                self.slots[i] = Some(IndexedEntity {
                    key: new_key,
                    ptr: ent,
                    entity_id,
                    model_hash64,
                    pop_type: ((pop_word >> 18) & 0xF) as u8,
                    is_law: false,
                    last_pos: pos,
                    last_vel: [0.0; 3],
                    last_pos_ms: now_ms,
                });
                self.live_bits.set(i);

                if let Some(ev) = events.as_deref_mut() {
                    if was_live && let Some(pk) = prev_key {
                        ev.push(PoolEvent::Recycled {
                            prev_key: pk,
                            new_key,
                            ptr: ent,
                        });
                    } else {
                        ev.push(PoolEvent::Spawned {
                            key: new_key,
                            ptr: ent,
                        });
                    }
                }
            } else if let Some(entry) = &mut self.slots[i] {
                let dt = ((now_ms - entry.last_pos_ms) * 0.001) as f32;
                if dt > 0.005 {
                    let k = (dt / 0.1).clamp(0.05, 1.0);
                    for a in 0..3 {
                        let v = ((pos[a] - entry.last_pos[a]) / dt).clamp(-120.0, 120.0);
                        entry.last_vel[a] += (v - entry.last_vel[a]) * k;
                    }
                    entry.last_pos = pos;
                    entry.last_pos_ms = now_ms;
                }
            }
        }

        live_touched
    }

    /// O(1) lookup by slot index.
    #[inline]
    pub fn get(&self, slot: usize) -> Option<&IndexedEntity> {
        self.slots.get(slot)?.as_ref()
    }

    /// O(1) mutable lookup by slot index.
    #[inline]
    pub fn get_mut(&mut self, slot: usize) -> Option<&mut IndexedEntity> {
        self.slots.get_mut(slot)?.as_mut()
    }

    /// O(1) ABA-safe lookup by [`EntityKey`]: returns `None` if the slot is
    /// empty or was recycled to a newer generation.
    #[inline]
    pub fn get_by_key(&self, key: EntityKey) -> Option<&IndexedEntity> {
        self.slots
            .get(usize::from(key.slot))?
            .as_ref()
            .filter(|e| e.key == key)
    }

    /// O(1) lookup by entity pointer with zero hashing or syscalls.
    #[inline]
    pub fn get_by_ptr(&self, ent: usize) -> Option<&IndexedEntity> {
        let idx = self.slab.slot_of_ptr(ent)?;
        self.slots[idx].as_ref()
    }

    /// Marks the slot corresponding to `ent` in the `excluded` bitset.
    /// Returns `true` if `ent` belonged to this pool.
    #[inline]
    pub fn exclude_ptr(&mut self, ent: usize) -> bool {
        if let Some(idx) = self.slab.slot_of_ptr(ent) {
            self.excluded.set(idx);
            true
        } else {
            false
        }
    }

    /// O(1) check whether `ent` is marked in `excluded`.
    #[inline]
    pub fn is_excluded_ptr(&self, ent: usize) -> bool {
        self.slab
            .slot_of_ptr(ent)
            .is_some_and(|idx| self.excluded.test(idx))
    }

    /// Associates a network ID (`net_id`) with an ABA-safe [`EntityKey`].
    #[inline]
    pub fn bind_net_id(&mut self, net_id: u16, key: EntityKey) {
        self.by_net_id.insert(net_id, key);
    }

    /// Removes any mapping for `net_id`.
    #[inline]
    pub fn unbind_net_id(&mut self, net_id: u16) -> Option<EntityKey> {
        self.by_net_id.remove(&net_id)
    }

    /// O(1) lookup by `net_id`, automatically rejecting stale/recycled keys.
    #[inline]
    pub fn get_by_net_id(&self, net_id: u16) -> Option<&IndexedEntity> {
        let &key = self.by_net_id.get(&net_id)?;
        self.get_by_key(key)
    }

    /// Iterates over all currently indexed live entities.
    pub fn iter_live(&self) -> impl Iterator<Item = &IndexedEntity> {
        self.slots.iter().filter_map(Option::as_ref)
    }
}

/// Convenience container holding the vehicle, ped, and object [`PoolIndex`]es
/// with one-call per-frame re-validation.
#[derive(Default)]
pub struct WorldPools {
    /// Vehicle entity pool index (`vehicle_pool`).
    pub vehicles: Option<PoolIndex>,
    /// Ped entity pool index (`ped_pool`).
    pub peds: Option<PoolIndex>,
    /// Object entity pool index (`object_pool`).
    pub objects: Option<PoolIndex>,
}

impl WorldPools {
    /// Creates an empty `WorldPools` container (pools load lazily on the first
    /// [`WorldPools::refresh_frame`] call).
    pub fn new() -> Self {
        Self::default()
    }

    /// Re-validates all three pool pointers once per frame (~18 ns total, zero
    /// syscalls). Lazily loads pools that are not yet initialized and rebuilds
    /// any pool whose pointer or storage changed across a reload.
    pub fn refresh_frame(&mut self, base: u64, rvas: &RvaTable) {
        if base == 0 || !rvas.loaded {
            self.vehicles = None;
            self.peds = None;
            self.objects = None;
            return;
        }
        Self::refresh_one(&mut self.vehicles, base, rvas, rvas.vehicle_pool);
        Self::refresh_one(&mut self.peds, base, rvas, rvas.ped_pool);
        Self::refresh_one(&mut self.objects, base, rvas, rvas.object_pool);
    }

    fn refresh_one(slot: &mut Option<PoolIndex>, base: u64, rvas: &RvaTable, pool_rva: u64) {
        if pool_rva == 0 {
            *slot = None;
            return;
        }
        match slot {
            Some(idx) => {
                if !idx.revalidate_or_reload(base, rvas, pool_rva) {
                    *slot = None;
                }
            }
            None => {
                *slot = PoolIndex::load(base, rvas, pool_rva);
            }
        }
    }

    /// Returns a reference to the requested pool index, if loaded.
    #[inline]
    pub fn get(&self, kind: PoolKind) -> Option<&PoolIndex> {
        match kind {
            PoolKind::Vehicle => self.vehicles.as_ref(),
            PoolKind::Ped => self.peds.as_ref(),
            PoolKind::Object => self.objects.as_ref(),
        }
    }

    /// Returns a mutable reference to the requested pool index, if loaded.
    #[inline]
    pub fn get_mut(&mut self, kind: PoolKind) -> Option<&mut PoolIndex> {
        match kind {
            PoolKind::Vehicle => self.vehicles.as_mut(),
            PoolKind::Ped => self.peds.as_mut(),
            PoolKind::Object => self.objects.as_mut(),
        }
    }

    /// O(1), zero-syscall liveness check across vehicle, ped, and object slabs.
    ///
    /// Returns `Some((kind, slot_idx, flags))` for the first matching live slab.
    #[inline]
    pub fn is_entity_live_any(&self, ent: usize) -> Option<(PoolKind, u32, u32)> {
        if ent < USER_MIN_ADDR {
            return None;
        }
        if let Some(p) = &self.vehicles
            && let Some((idx, fl)) = p.slab.slot_if_live(ent, None)
        {
            return Some((PoolKind::Vehicle, idx, fl));
        }
        if let Some(p) = &self.peds
            && let Some((idx, fl)) = p.slab.slot_if_live(ent, None)
        {
            return Some((PoolKind::Ped, idx, fl));
        }
        if let Some(p) = &self.objects
            && let Some((idx, fl)) = p.slab.slot_if_live(ent, None)
        {
            return Some((PoolKind::Object, idx, fl));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::pack_sector_pos;
    use crate::mem::VehGuard;

    struct FakePool {
        storage: Vec<u8>,
        flags: Vec<u32>,
        elem_size: usize,
        max_count: usize,
        valid_mask: u32,
        header: [u8; 0x40],
    }

    impl FakePool {
        fn new(max_count: usize, elem_size: usize, valid_mask: u32) -> Box<Self> {
            let mut p = Box::new(Self {
                storage: vec![0u8; max_count * elem_size],
                flags: vec![0u32; max_count],
                elem_size,
                max_count,
                valid_mask,
                header: [0u8; 0x40],
            });
            let s_ptr = p.storage.as_mut_ptr() as u64;
            let f_ptr = p.flags.as_mut_ptr() as u64;
            p.header[0x00..0x08].copy_from_slice(&s_ptr.to_le_bytes());
            p.header[0x08..0x0C].copy_from_slice(&(elem_size as u32).to_le_bytes());
            p.header[0x0C..0x10].copy_from_slice(&(max_count as u32).to_le_bytes());
            p.header[0x28..0x30].copy_from_slice(&f_ptr.to_le_bytes());
            p.header[0x30..0x34].copy_from_slice(&valid_mask.to_le_bytes());
            p
        }

        fn slab(&self) -> PoolSlab {
            PoolSlab::from_raw(
                self.header.as_ptr() as usize,
                self.storage.as_ptr() as usize,
                self.elem_size,
                self.max_count,
                self.flags.as_ptr() as usize,
                self.valid_mask,
            )
            .expect("valid fake slab")
        }

        fn set_entity(
            &mut self,
            slot: usize,
            generation: u16,
            pos: [f32; 3],
            ent_id: u32,
            pop_type: u8,
            model_info_ptr: u64,
        ) {
            let base = slot * self.elem_size;
            let packed = pack_sector_pos(pos);
            for (k, w) in packed.iter().enumerate() {
                let off = base + 0x70 + k * 4;
                self.storage[off..off + 4].copy_from_slice(&w.to_le_bytes());
            }
            self.storage[base + 0x9C..base + 0xA0].copy_from_slice(&ent_id.to_le_bytes());
            let pop_word = u32::from(pop_type & 0xF) << 18;
            self.storage[base + 0xE8..base + 0xEC].copy_from_slice(&pop_word.to_le_bytes());
            self.storage[base + 0x20..base + 0x28].copy_from_slice(&model_info_ptr.to_le_bytes());
            self.flags[slot] = self.valid_mask | pack_gen_bits(generation);
        }

        fn kill_slot(&mut self, slot: usize) {
            self.flags[slot] = 0;
        }
    }

    #[test]
    fn slot_bitset_operations() {
        let mut bs = SlotBitset::new(130);
        assert_eq!(bs.len(), 130);
        assert_eq!(bs.count_ones(), 0);
        bs.set(0);
        bs.set(63);
        bs.set(64);
        bs.set(129);
        bs.set(130); // OOB ignored safely
        assert!(bs.test(0));
        assert!(bs.test(63));
        assert!(bs.test(64));
        assert!(bs.test(129));
        assert!(!bs.test(130));
        assert!(!bs.test(5));
        assert_eq!(bs.count_ones(), 4);
        bs.unset(63);
        assert!(!bs.test(63));
        assert_eq!(bs.count_ones(), 3);
        bs.clear();
        assert_eq!(bs.count_ones(), 0);
    }

    #[test]
    fn incremental_scanner_spawn_update_recycle_despawn() {
        let _veh = VehGuard::install().expect("install VEH");

        let mut model_info = [0u8; 0x80];
        let hash_a: u64 = 0x1111_2222_3333_4444;
        let hash_b: u64 = 0x5555_6666_7777_8888;
        model_info[0x60..0x68].copy_from_slice(&hash_a.to_le_bytes());
        let mi_ptr = model_info.as_ptr() as u64;

        let mut pool = FakePool::new(128, 256, 0x8000_0000);
        pool.set_entity(3, 5, [100.0, 200.0, 10.0], 1003, 4, mi_ptr);
        pool.set_entity(70, 9, [-50.0, 40.0, 5.0], 1070, 2, mi_ptr);

        let mut idx = PoolIndex::new(pool.slab());
        let offs = PoolOffsets::default();
        let mut events = Vec::new();

        // Slice 1: slots 0..32 -> discovers slot 3, NOT slot 70 yet.
        let touched1 = idx.scan_slice(32, &offs, 1000.0, Some(&mut events));
        assert_eq!(touched1, 1);
        assert_eq!(idx.cursor(), 32);
        assert_eq!(idx.live_count(), 1);
        assert_eq!(events.len(), 1);
        let e3 = *idx.get(3).expect("slot 3 indexed");
        assert_eq!(e3.key, EntityKey { slot: 3, generation: 5 });
        assert_eq!(e3.entity_id, 1003);
        assert_eq!(e3.pop_type, 4);
        assert_eq!(e3.model_hash64, hash_a);
        assert!((e3.last_pos[0] - 100.0).abs() < 1e-3);
        assert!(idx.get(70).is_none());

        // Bind net_id and test O(1) lookup & exclusion bitset.
        idx.bind_net_id(42, e3.key);
        assert_eq!(idx.get_by_net_id(42).unwrap().entity_id, 1003);
        assert!(idx.exclude_ptr(e3.ptr));
        assert!(idx.is_excluded_ptr(e3.ptr));

        // Slices 2..4 finish the full 128-slot sweep and wrap cursor to 0.
        events.clear();
        assert_eq!(idx.scan_slice(32, &offs, 1016.0, Some(&mut events)), 0);
        assert_eq!(idx.scan_slice(32, &offs, 1032.0, Some(&mut events)), 1); // slot 70
        assert_eq!(idx.scan_slice(32, &offs, 1048.0, Some(&mut events)), 0);
        assert_eq!(idx.cursor(), 0);
        assert_eq!(idx.live_count(), 2);
        assert_eq!(events.len(), 1);
        assert_eq!(idx.get(70).unwrap().entity_id, 1070);

        // Move slot 3 without changing generation -> metadata must NOT be re-read,
        // while position & velocity update.
        pool.set_entity(3, 5, [110.0, 200.0, 10.0], 9999, 7, mi_ptr);
        events.clear();
        assert_eq!(idx.scan_slice(32, &offs, 1500.0, Some(&mut events)), 1);
        assert!(events.is_empty(), "same gen emits no lifecycle event");
        let e3_after = idx.get(3).unwrap();
        assert_eq!(e3_after.entity_id, 1003, "immutable metadata skipped on same gen");
        assert!((e3_after.last_pos[0] - 110.0).abs() < 1e-3);
        assert!(e3_after.last_vel[0] > 15.0, "velocity estimated from pos delta");

        // Recycle slot 3 with a new generation (6) and new model hash -> emits Recycled
        // and refreshes immutable metadata; old net_id binding (gen 5) becomes stale.
        model_info[0x60..0x68].copy_from_slice(&hash_b.to_le_bytes());
        pool.set_entity(3, 6, [120.0, 210.0, 12.0], 2003, 1, mi_ptr);
        // Advance back to slot 0 first.
        idx.scan_slice(96, &offs, 1600.0, None);
        events.clear();
        idx.scan_slice(32, &offs, 1700.0, Some(&mut events));
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            PoolEvent::Recycled {
                prev_key: EntityKey { slot: 3, generation: 5 },
                new_key: EntityKey { slot: 3, generation: 6 },
                ..
            }
        ));
        assert_eq!(idx.get(3).unwrap().entity_id, 2003);
        assert_eq!(idx.get(3).unwrap().model_hash64, hash_b);
        assert!(idx.get_by_net_id(42).is_none(), "ABA-stale net_id rejected");
        assert!(!idx.is_key_live(EntityKey { slot: 3, generation: 5 }));
        assert!(idx.is_key_live(EntityKey { slot: 3, generation: 6 }));

        // Despawn slot 3 -> emits Despawned and clears slot + live_bits.
        pool.kill_slot(3);
        idx.scan_slice(96, &offs, 1800.0, None);
        events.clear();
        idx.scan_slice(32, &offs, 1900.0, Some(&mut events));
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            PoolEvent::Despawned {
                key: EntityKey { slot: 3, generation: 6 },
                ..
            }
        ));
        assert!(idx.get(3).is_none());
        assert!(!idx.live_bits.test(3));
        assert_eq!(idx.live_count(), 1);
    }

    #[test]
    fn world_pools_refresh_and_reload_on_pointer_change() {
        let _veh = VehGuard::install().expect("install VEH");

        let mut fake_image = vec![0u8; 0x200];
        let base = fake_image.as_mut_ptr() as u64;

        let mut veh_pool_a = FakePool::new(16, 128, 0x8000_0000);
        let ped_pool = FakePool::new(16, 128, 0x8000_0000);
        veh_pool_a.set_entity(2, 1, [1.0, 2.0, 3.0], 77, 1, 0);

        fake_image[0x10..0x18].copy_from_slice(&(veh_pool_a.header.as_ptr() as u64).to_le_bytes());
        fake_image[0x20..0x28].copy_from_slice(&(ped_pool.header.as_ptr() as u64).to_le_bytes());

        let mut rvas = RvaTable::default();
        rvas.loaded = true;
        rvas.vehicle_pool = 0x10;
        rvas.ped_pool = 0x20;

        let mut world = WorldPools::new();
        world.refresh_frame(base, &rvas);
        assert!(world.vehicles.is_some());
        assert!(world.peds.is_some());
        assert!(world.objects.is_none());

        let ent2 = world.vehicles.as_ref().unwrap().slab.entity_ptr(2).unwrap();
        let live = world.is_entity_live_any(ent2).expect("ent2 live");
        assert_eq!(live.0, PoolKind::Vehicle);
        assert_eq!(live.1, 2);

        // Swap vehicle pool pointer to a brand-new allocation -> refresh_frame reloads slab.
        let veh_pool_b = FakePool::new(32, 128, 0x8000_0000);
        fake_image[0x10..0x18].copy_from_slice(&(veh_pool_b.header.as_ptr() as u64).to_le_bytes());
        world.refresh_frame(base, &rvas);
        assert_eq!(world.vehicles.as_ref().unwrap().slab.max_count, 32);
    }
}
