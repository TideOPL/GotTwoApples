// SPDX-License-Identifier: GPL-3.0-or-later
// Portions ported from sixm (https://github.com/traidy2222/sixm, mods/sixm/src/leftovers.rs, mods/sixm/src/unload_release.rs @ 1be8424), GPL-3.0-or-later, sixm contributors.
//! Cross-reload leftover copy ledger (`mods/GotTwoApplesMP/released.txt`, Foundation plan F12).
//!
//! When the MP DLL unloads or crashes mid-session, no game ticks remain to retire its spawned
//! copies. On unload, live copies tracked in [`crate::sync::world::SyncWorld`] (plus any unretired
//! leftovers from an earlier load) are written to `mods/GotTwoApplesMP/released.txt` tagged with
//! the current game process PID. On the next load in the **same** game process, up to
//! [`LEFTOVERS_PER_BATCH`] (4) entries are retired every [`LEFTOVERS_BATCH_INTERVAL`] (500 ms)
//! after verifying that each entity still exists in the pool with the exact same model, is not
//! currently owned by this load, and has clear occupancy.

use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use gottwoapples_game::entity::GameThread;
use gottwoapples_game::mem::USER_MIN_ADDR;
use gottwoapples_game::population::try_destroy_leftover_checked;
use gottwoapples_game::rva::RvaTable;
use gottwoapples_mp_proto::EntityKind;

use crate::logger::LogHandle;
use crate::sync::world;

/// Filename inside `<dll dir>\GotTwoApplesMP\` (`mods/GotTwoApplesMP/released.txt`).
pub const LEFTOVERS_FILE_NAME: &str = "released.txt";

/// Maximum leftover copies retired in a single batch (sixm `leftovers.rs::EACH`).
pub const LEFTOVERS_PER_BATCH: usize = 4;

/// Minimum interval between leftover retirement batches (sixm `leftovers.rs::EVERY`).
pub const LEFTOVERS_BATCH_INTERVAL: Duration = Duration::from_millis(500);

/// One released copy entry persisted to `released.txt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeftoverEntry {
    /// Game entity pointer (`CEntity*`) at the time of release.
    pub entity: u64,
    /// Pool entity ID (`0` if unavailable; verified when non-zero).
    pub entity_id: u32,
    /// 64-bit model hash of the released copy.
    pub model: u64,
    /// `true` for a vehicle, `false` for a ped.
    pub is_vehicle: bool,
}

/// Sixm unload-release rule (`unload_release.rs::allowed`): only a positively identified entity
/// with matching model and clear occupancy may be retired/released.
#[inline]
pub const fn unload_release_allowed(
    expected_model: u64,
    observed_model: Option<u64>,
    occupancy_clear: bool,
) -> bool {
    expected_model != 0 && matches!(observed_model, Some(m) if m == expected_model) && occupancy_clear
}

/// Serializes `entries` tagged with `pid` for `mods/GotTwoApplesMP/released.txt`.
pub fn render_ledger(pid: u32, entries: &[LeftoverEntry]) -> String {
    let mut out = format!("pid {pid}\n");
    for e in entries {
        out.push_str(&format!(
            "{:x} {:x} {:x} {}\n",
            e.entity,
            e.entity_id,
            e.model,
            u8::from(e.is_vehicle)
        ));
    }
    out
}

/// Parses a `released.txt` ledger only if its `pid` header matches `current_pid`.
pub fn parse_ledger(text: &str, current_pid: u32) -> Vec<LeftoverEntry> {
    let mut lines = text.lines();
    let header_pid = lines
        .next()
        .and_then(|l| l.trim().strip_prefix("pid "))
        .and_then(|p| p.trim().parse::<u32>().ok());
    if header_pid != Some(current_pid) {
        return Vec::new();
    }
    lines
        .filter_map(|line| {
            let mut w = line.split_whitespace();
            let entity = u64::from_str_radix(w.next()?, 16).ok()?;
            let entity_id = u32::from_str_radix(w.next()?, 16).ok()?;
            let model = u64::from_str_radix(w.next()?, 16).ok()?;
            let is_vehicle = match w.next()? {
                "1" => true,
                "0" => false,
                _ => return None,
            };
            if entity == 0 || model == 0 {
                return None;
            }
            Some(LeftoverEntry {
                entity,
                entity_id,
                model,
                is_vehicle,
            })
        })
        .collect()
}

/// Game-thread retirement backend for [`LeftoversManager`], replaceable with a fake in unit tests.
pub trait LeftoversBackend {
    /// Returns `true` if `entity` is owned by the current load (e.g. in `SyncWorld` copies).
    fn is_ours(&self, entity: u64) -> bool;

    /// Validates liveness, matching model, and clear occupancy, then submits a checked delete.
    /// Returns `true` if the entity was submitted for destruction.
    fn retire_entry(&mut self, entry: LeftoverEntry) -> bool;
}

/// Production [`LeftoversBackend`] calling [`try_destroy_leftover_checked`].
pub struct LiveLeftoversBackend<'a> {
    pub gt: &'a GameThread,
    pub title_base: u64,
    pub rvas: &'a RvaTable,
}

impl LeftoversBackend for LiveLeftoversBackend<'_> {
    fn is_ours(&self, entity: u64) -> bool {
        world::with_world(|w| w.is_copy(entity) || w.local_vehicle_entity == entity)
    }

    fn retire_entry(&mut self, entry: LeftoverEntry) -> bool {
        if self.title_base < USER_MIN_ADDR as u64 {
            return false;
        }
        try_destroy_leftover_checked(
            self.gt,
            self.title_base,
            self.rvas,
            entry.entity,
            entry.entity_id,
            entry.model,
            entry.is_vehicle,
        )
    }
}

/// Counters for a single [`LeftoversManager::tick`] batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeftoverTickReport {
    pub retired: u32,
    pub skipped_ours: u32,
    pub skipped_other: u32,
    pub remaining: usize,
}

/// Pure, deterministic manager for reload leftover retirement (up to 4 every 500 ms).
#[derive(Clone, Debug, Default)]
pub struct LeftoversManager {
    noted: Vec<LeftoverEntry>,
    todo: Vec<LeftoverEntry>,
    last_batch: Option<Instant>,
    total_found: u32,
    total_retired: u32,
}

impl LeftoversManager {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn has_pending(&self) -> bool {
        !self.todo.is_empty()
    }

    #[inline]
    pub fn pending_len(&self) -> usize {
        self.todo.len()
    }

    #[inline]
    pub const fn total_found(&self) -> u32 {
        self.total_found
    }

    #[inline]
    pub const fn total_retired(&self) -> u32 {
        self.total_retired
    }

    /// Records a copy released during this load's shutdown.
    pub fn note_released(&mut self, entry: LeftoverEntry) {
        if entry.entity == 0 || entry.model == 0 {
            return;
        }
        if !self.noted.iter().any(|e| e.entity == entry.entity) {
            self.noted.push(entry);
        }
    }

    /// Loads and removes `path` (`mods/GotTwoApplesMP/released.txt`), queuing entries if the file
    /// was written by `current_pid`.
    pub fn load_from_path(&mut self, path: &Path, current_pid: u32) -> usize {
        let Ok(text) = std::fs::read_to_string(path) else {
            return 0;
        };
        let _ = std::fs::remove_file(path);
        let found = parse_ledger(&text, current_pid);
        let count = found.len();
        self.total_found = self.total_found.saturating_add(count as u32);
        self.todo.extend(found);
        count
    }

    /// Merges noted releases and any still-pending leftovers, writing `path` (or removing it if
    /// nothing remains).
    pub fn save_to_path(&mut self, path: &Path, current_pid: u32) -> std::io::Result<usize> {
        let mut all = std::mem::take(&mut self.noted);
        all.extend(self.todo.drain(..));
        if all.is_empty() {
            let _ = std::fs::remove_file(path);
            return Ok(0);
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let count = all.len();
        std::fs::write(path, render_ledger(current_pid, &all))?;
        Ok(count)
    }

    /// Retires up to [`LEFTOVERS_PER_BATCH`] (4) pending leftovers once every
    /// [`LEFTOVERS_BATCH_INTERVAL`] (500 ms).
    pub fn tick(
        &mut self,
        now: Instant,
        backend: &mut dyn LeftoversBackend,
    ) -> LeftoverTickReport {
        if self.todo.is_empty() {
            return LeftoverTickReport::default();
        }
        if self
            .last_batch
            .is_some_and(|t| now.saturating_duration_since(t) < LEFTOVERS_BATCH_INTERVAL)
        {
            return LeftoverTickReport {
                remaining: self.todo.len(),
                ..LeftoverTickReport::default()
            };
        }
        self.last_batch = Some(now);

        let n = self.todo.len().min(LEFTOVERS_PER_BATCH);
        let batch: Vec<LeftoverEntry> = self.todo.drain(..n).collect();
        let mut report = LeftoverTickReport::default();
        for entry in batch {
            if backend.is_ours(entry.entity) {
                report.skipped_ours += 1;
                continue;
            }
            if backend.retire_entry(entry) {
                report.retired += 1;
                self.total_retired = self.total_retired.saturating_add(1);
            } else {
                report.skipped_other += 1;
            }
        }
        report.remaining = self.todo.len();
        report
    }
}

// ---------------------------------------------------------------------------
// Process-wide hooks used by `runtime.rs` (load / unload) and `game_bridge.rs`
// ---------------------------------------------------------------------------

static GLOBAL_LEFTOVERS: LazyLock<Mutex<LeftoversManager>> =
    LazyLock::new(|| Mutex::new(LeftoversManager::new()));

/// Loads `mods/GotTwoApplesMP/released.txt` on DLL startup.
pub fn load_on_startup(path: &Path, logger: Option<&LogHandle>) -> usize {
    let Ok(mut mgr) = GLOBAL_LEFTOVERS.lock() else {
        return 0;
    };
    let count = mgr.load_from_path(path, std::process::id());
    if count > 0
        && let Some(log) = logger
    {
        log.info(format!(
            "[leftovers] queued {count} released copies from previous load for retirement"
        ));
    }
    count
}

/// Snapshots any live copies remaining in [`world::SyncWorld`] and saves `released.txt` on unload.
pub fn save_on_unload(path: &Path) -> usize {
    let Ok(mut mgr) = GLOBAL_LEFTOVERS.lock() else {
        return 0;
    };
    world::with_world(|w| {
        for vc in w.vehicle_copies.values() {
            if vc.entity != 0 && vc.model != 0 {
                mgr.note_released(LeftoverEntry {
                    entity: vc.entity,
                    entity_id: 0,
                    model: vc.model,
                    is_vehicle: true,
                });
            }
        }
        for ec in w.entity_copies.values() {
            if ec.entity != 0 && ec.model != 0 {
                mgr.note_released(LeftoverEntry {
                    entity: ec.entity,
                    entity_id: 0,
                    model: ec.model,
                    is_vehicle: ec.kind == EntityKind::Vehicle,
                });
            }
        }
    });
    mgr.save_to_path(path, std::process::id()).unwrap_or(0)
}

/// Ticks global leftover retirement on the game thread (fast-path no-op when empty).
pub fn tick_on_main_thread(
    gt: &GameThread,
    title_base: u64,
    rvas: &RvaTable,
    now: Instant,
) -> Option<LeftoverTickReport> {
    let Ok(mut mgr) = GLOBAL_LEFTOVERS.try_lock() else {
        return None;
    };
    if !mgr.has_pending() {
        return None;
    }
    let mut backend = LiveLeftoversBackend {
        gt,
        title_base,
        rvas,
    };
    Some(mgr.tick(now, &mut backend))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use tempfile::tempdir;

    #[test]
    fn ledger_roundtrips_for_same_pid_only_and_rejects_malformed() {
        let entries = [
            LeftoverEntry {
                entity: 0x2000_1000,
                entity_id: 0x40001,
                model: 0xFBF1_DAE4_1545_B75D,
                is_vehicle: false,
            },
            LeftoverEntry {
                entity: 0x2000_2000,
                entity_id: 0x60002,
                model: 0xA445_99A2_25B9_44EE,
                is_vehicle: true,
            },
        ];
        let text = render_ledger(77, &entries);
        assert_eq!(parse_ledger(&text, 77), entries);
        assert!(parse_ledger(&text, 78).is_empty(), "different PID must be ignored");
        assert!(parse_ledger("", 77).is_empty());
        assert!(parse_ledger("pid 77\nnot valid hex\n", 77).is_empty());
    }

    #[test]
    fn unload_release_requires_matching_model_and_clear_occupancy() {
        assert!(unload_release_allowed(7, Some(7), true));
        assert!(!unload_release_allowed(7, Some(7), false));
        assert!(!unload_release_allowed(7, Some(8), true));
        assert!(!unload_release_allowed(7, None, true));
        assert!(!unload_release_allowed(0, Some(0), true));
    }

    struct FakeLeftoversBackend {
        ours: HashSet<u64>,
        retired: Vec<u64>,
    }

    impl LeftoversBackend for FakeLeftoversBackend {
        fn is_ours(&self, entity: u64) -> bool {
            self.ours.contains(&entity)
        }
        fn retire_entry(&mut self, entry: LeftoverEntry) -> bool {
            self.retired.push(entry.entity);
            true
        }
    }

    #[test]
    fn file_roundtrip_and_rate_limited_batches_of_4_every_500ms() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join(LEFTOVERS_FILE_NAME);
        let pid = 4242;

        let mut writer = LeftoversManager::new();
        for i in 1..=6u64 {
            writer.note_released(LeftoverEntry {
                entity: 0x1000_0000 + i,
                entity_id: i as u32,
                model: 0xBEEF + i,
                is_vehicle: i % 2 == 0,
            });
        }
        assert_eq!(writer.save_to_path(&path, pid).expect("save"), 6);
        assert!(path.exists());

        let mut reader = LeftoversManager::new();
        assert_eq!(reader.load_from_path(&path, pid), 6);
        assert!(!path.exists(), "ledger file removed on load");

        let mut backend = FakeLeftoversBackend {
            ours: HashSet::from([0x1000_0002]),
            retired: Vec::new(),
        };
        let t0 = Instant::now();

        // Batch 1 at t0: processes 4 entries (1 skipped as ours, 3 retired), 2 remaining.
        let r1 = reader.tick(t0, &mut backend);
        assert_eq!(r1.retired, 3);
        assert_eq!(r1.skipped_ours, 1);
        assert_eq!(r1.remaining, 2);

        // Before 500 ms: rate limited (no work).
        let r_early = reader.tick(t0 + Duration::from_millis(499), &mut backend);
        assert_eq!(r_early.retired, 0);
        assert_eq!(r_early.remaining, 2);

        // At 500 ms: processes remaining 2 entries.
        let r2 = reader.tick(t0 + Duration::from_millis(500), &mut backend);
        assert_eq!(r2.retired, 2);
        assert_eq!(r2.remaining, 0);
        assert!(!reader.has_pending());
        assert_eq!(backend.retired.len(), 5);
    }
}
