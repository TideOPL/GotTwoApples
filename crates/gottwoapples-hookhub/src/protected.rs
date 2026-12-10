// SPDX-License-Identifier: GPL-3.0-or-later
//! Cross-DLL lock-free (seqlock) table of protected entity pointers shared between
//! `GotTwoApplesMP.dll` (writer) and `bin\dxgi.dll` (reader).
//!
//! Protects GotTwoApples MP remote player and vehicle copies from being deleted or disrupted by
//! menu clear-area / Empty World / nearby-destroy loops.

use std::sync::atomic::{Ordering, fence};

use crate::shared::{
    MAX_PROTECTED_ENTITIES, PROTECTED_ENTITIES_MIN_STRUCT_SIZE, SharedMapping,
};

/// Maximum seqlock reader retries before yielding an empty snapshot (prevents an infinite spin on
/// the game thread if a foreign writer ever crashed mid-update).
const SEQLOCK_MAX_RETRIES: usize = 32;

/// Returns `true` if the attached shared mapping's `struct_size` includes `protected_entities`
/// (HookHub ABI v1.1+). Older v1.0 mappings return `false` and degrade cleanly to an empty set.
#[inline]
pub(crate) fn has_table(mapping: &SharedMapping) -> bool {
    (mapping.shared().struct_size as usize) >= PROTECTED_ENTITIES_MIN_STRUCT_SIZE
}

/// Replaces the entire protected entity set atomically with respect to lock-free readers.
///
/// - Zero pointers (`0`) are skipped.
/// - Inputs longer than [`MAX_PROTECTED_ENTITIES`] are safely truncated to capacity.
/// - Serializes concurrent writers via HookHub's cross-DLL mutex.
/// - Returns the number of entity pointers stored (`0` on older ABI mappings without the table).
pub(crate) fn replace_all(mapping: &SharedMapping, entities: &[u64]) -> usize {
    if !has_table(mapping) {
        return 0;
    }
    let _guard = mapping.lock();
    let tbl = &mapping.shared().protected_entities;
    let prev_count = (tbl.count.load(Ordering::Relaxed) as usize).min(MAX_PROTECTED_ENTITIES);

    // Transition seqlock to an odd value before mutating slots/count.
    let cur_seq = tbl.seq.load(Ordering::Relaxed);
    let odd_seq = cur_seq.wrapping_add(1) | 1;
    tbl.seq.store(odd_seq, Ordering::SeqCst);

    let mut written = 0usize;
    for &ent in entities {
        if ent == 0 {
            continue;
        }
        if written >= MAX_PROTECTED_ENTITIES {
            break;
        }
        tbl.entities[written].store(ent, Ordering::Relaxed);
        written += 1;
    }
    for idx in written..prev_count {
        tbl.entities[idx].store(0, Ordering::Relaxed);
    }
    tbl.count.store(written as u32, Ordering::Relaxed);
    tbl.generation.fetch_add(1, Ordering::Relaxed);

    // Publish by advancing seqlock to the next even value.
    tbl.seq.store(odd_seq.wrapping_add(1), Ordering::Release);
    written
}

/// Clears all entries in the protected entity table (e.g. on MP session end).
pub(crate) fn clear(mapping: &SharedMapping) {
    let _ = replace_all(mapping, &[]);
}

/// Appends a consistent lock-free snapshot of all protected entity pointers into `out`.
///
/// On older ABI mappings without the table, `out` is left unchanged.
pub(crate) fn extend_snapshot(mapping: &SharedMapping, out: &mut Vec<u64>) {
    if !has_table(mapping) {
        return;
    }
    let tbl = &mapping.shared().protected_entities;
    let base_len = out.len();

    for _ in 0..SEQLOCK_MAX_RETRIES {
        let s1 = tbl.seq.load(Ordering::Acquire);
        if (s1 & 1) != 0 {
            std::hint::spin_loop();
            continue;
        }
        out.truncate(base_len);
        let count = (tbl.count.load(Ordering::Relaxed) as usize).min(MAX_PROTECTED_ENTITIES);
        out.reserve(count);
        for slot in &tbl.entities[..count] {
            let ptr = slot.load(Ordering::Relaxed);
            if ptr != 0 {
                out.push(ptr);
            }
        }
        fence(Ordering::Acquire);
        let s2 = tbl.seq.load(Ordering::Acquire);
        if s1 == s2 {
            return;
        }
        std::hint::spin_loop();
    }
    out.truncate(base_len);
}

/// Lock-free membership check without heap allocation.
///
/// Returns `false` for `0` or on older ABI mappings without the table.
pub(crate) fn contains(mapping: &SharedMapping, entity: u64) -> bool {
    if entity == 0 || !has_table(mapping) {
        return false;
    }
    let tbl = &mapping.shared().protected_entities;

    for _ in 0..SEQLOCK_MAX_RETRIES {
        let s1 = tbl.seq.load(Ordering::Acquire);
        if (s1 & 1) != 0 {
            std::hint::spin_loop();
            continue;
        }
        let count = (tbl.count.load(Ordering::Relaxed) as usize).min(MAX_PROTECTED_ENTITIES);
        let mut found = false;
        for slot in &tbl.entities[..count] {
            if slot.load(Ordering::Relaxed) == entity {
                found = true;
                break;
            }
        }
        fence(Ordering::Acquire);
        let s2 = tbl.seq.load(Ordering::Acquire);
        if s1 == s2 {
            return found;
        }
        std::hint::spin_loop();
    }
    false
}

/// Returns the monotonic generation counter of the protected entity table (`0` if unsupported).
#[inline]
pub(crate) fn generation(mapping: &SharedMapping) -> u64 {
    if !has_table(mapping) {
        return 0;
    }
    mapping
        .shared()
        .protected_entities
        .generation
        .load(Ordering::Acquire)
}
