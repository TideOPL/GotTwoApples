// SPDX-License-Identifier: GPL-3.0-or-later
//! In-game research probe for FT1 (population-type census) and Phase R0 (store robbery research).
//!
//! Completely dormant when `[debug] research_probe = false` (the default): zero HookHub
//! `MainTick` callbacks, zero polling, and zero per-frame overhead.
//!
//! When `[debug] research_probe = true` in `mp.ini`, provides four configurable keys
//! (defaults chosen off LarpCity F5/F7–F10, Insert/Home/Delete/End, and Trainer numpad arrows):
//! 1. **Census (`census_key`, default `PageUp`)**: logs every ped and vehicle within 100 m
//!    (population type internal + script, mission-entity flag, model hash, distance, ped
//!    in-vehicle/scenario, vehicle driver/speed/class/parked).
//! 2. **Robbery probe (`robbery_probe_key`, default `PageDown`)**: start/stop toggle; while on,
//!    samples every 100 ms and logs **only changes**, compactly: `player_interaction_mgr` prompts,
//!    `g_scr_threads` + `g_script_store` diffs, `get_active_mission_hash` / `g_bOnMission`,
//!    nearest ped within 8 m (clerk pop/mission/model/intimidated/hands-up/cower/stance/tasks),
//!    cash wallet/bank/pocket, wanted level + dispatch unit count, local position + interior hash.
//! 3. **Store marker (`store_marker_key`, default `Num7`)**: appends
//!    `{interior, pos, heading, nearest_ped_model, nearest_ped_pos}` to
//!    `mods/GotTwoApplesMP/stores-marked.json`.
//! 4. **Mission-lock toggle (`mission_lock_toggle_key`, default `Num9`)**: flips
//!    `suppress_ambient_events` live via `EVENT::_SET_SUPPRESS_AMBIENT_EVENTS` and logs it (R0.6).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use gottwoapples_game::entity::GameThread;
use gottwoapples_game::mem::{USER_MIN_ADDR, veh_read};
use gottwoapples_game::pools::WorldPools;
use gottwoapples_game::probe::{
    CashBalances, CensusSnapshot, ClerkBehaviorState, EntityPopInfo, InteractionMgrSnapshot,
    InteriorInfo, ScriptStoreCache, ScriptThreadEntry, WantedDispatchSnapshot, find_nearest_ped,
    read_active_mission_status, read_active_script_threads, read_cash_balances,
    read_clerk_behavior, read_entity_interior, read_interaction_mgr_snapshot,
    read_local_pos_and_heading, read_wanted_and_dispatch, run_population_census,
    toggle_suppress_ambient_events,
};
use gottwoapples_game::rva::RvaTable;
use gottwoapples_hookhub::{CallsiteKind, CallsiteSpec, HookHub, PRIORITY_MP, TickToken};
use serde::{Deserialize, Serialize};

use crate::config::{MpConfig, vk_display_name};
use crate::logger::LogHandle;
use crate::sync::mission_lock::set_live_suppress_ambient_override;
use crate::sync::world;

/// Radius (metres) scanned by the FT1 population census key.
pub const CENSUS_RADIUS_M: f32 = 100.0;
/// Radius (metres) scanned for the nearest ped (clerk) during the R0 robbery probe.
pub const CLERK_RADIUS_M: f32 = 8.0;
/// Radius (metres) scanned for the nearest ped when pressing the store-marker key.
pub const STORE_MARKER_PED_RADIUS_M: f32 = 15.0;
/// Sampling cadence for the active Phase R0 robbery probe.
pub const ROBBERY_PROBE_INTERVAL: Duration = Duration::from_millis(100);
/// Minimum player displacement (metres) required to emit a position-only change line
/// (interior changes always emit immediately regardless of distance).
pub const POS_CHANGE_THRESHOLD_M: f32 = 1.0;
/// File name inside `<dll dir>\GotTwoApplesMP\` for R0.8 marked store locations.
pub const STORES_MARKED_FILENAME: &str = "stores-marked.json";

/// Configuration slice extracted from [`MpConfig`] for [`ResearchProbeRuntime`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResearchProbeConfig {
    pub enabled: bool,
    pub census_key: u32,
    pub robbery_probe_key: u32,
    pub store_marker_key: u32,
    pub mission_lock_toggle_key: u32,
}

impl ResearchProbeConfig {
    pub const fn from_mp_config(cfg: &MpConfig) -> Self {
        Self {
            enabled: cfg.research_probe,
            census_key: cfg.census_key,
            robbery_probe_key: cfg.robbery_probe_key,
            store_marker_key: cfg.store_marker_key,
            mission_lock_toggle_key: cfg.mission_lock_toggle_key,
        }
    }
}

// ---------------------------------------------------------------------------
// Store marker JSON schema & file appender (R0.8)
// ---------------------------------------------------------------------------

/// One store counter marker appended to `mods/GotTwoApplesMP/stores-marked.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoreMarker {
    /// Interior name hash as hex string (`"0x..."`, `"0x00000000"` when exterior).
    pub interior: String,
    /// Interior proxy pool handle (`0` when exterior).
    #[serde(default)]
    pub interior_handle: u32,
    /// Local player world position `[x, y, z]` in metres.
    pub pos: [f32; 3],
    /// Local player heading in degrees `[0.0, 360.0)` (CCW from +Y).
    pub heading: f32,
    /// Nearest ped's 64-bit model hash (`"0x..."`), or `null` if none within 15 m.
    pub nearest_ped_model: Option<String>,
    /// Nearest ped's world position `[x, y, z]`, or `null` if none within 15 m.
    pub nearest_ped_pos: Option<[f32; 3]>,
}

/// Formats an interior hash concisely as hex (`0x{:08X}` when 32-bit, else `0x{:016X}`).
pub fn format_hash_hex(hash: u64) -> String {
    if hash <= u64::from(u32::MAX) {
        format!("0x{hash:08X}")
    } else {
        format!("0x{hash:016X}")
    }
}

/// Appends `marker` to a JSON array file at `path` (creating parent directories and the
/// array if missing or empty). Returns the new total marker count.
pub fn append_store_marker(path: &Path, marker: &StoreMarker) -> io::Result<usize> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let mut markers: Vec<StoreMarker> = match std::fs::read_to_string(path) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                serde_json::from_str(trimmed).map_err(|e| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("failed to parse existing {}: {e}", path.display()),
                    )
                })?
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };

    markers.push(marker.clone());
    let json = serde_json::to_string_pretty(&markers).map_err(io::Error::other)?;
    std::fs::write(path, format!("{json}\n"))?;
    Ok(markers.len())
}

// ---------------------------------------------------------------------------
// Robbery probe snapshot & pure change-only differ (R0.1–R0.5)
// ---------------------------------------------------------------------------

/// Clerk snapshot captured for the nearest ped within [`CLERK_RADIUS_M`].
#[derive(Clone, Debug, PartialEq)]
pub struct RobberyClerkSnapshot {
    pub entity: u64,
    pub dist_m: f32,
    pub model_hash: u64,
    pub pop: EntityPopInfo,
    pub behavior: ClerkBehaviorState,
}

impl RobberyClerkSnapshot {
    /// Discrete identity/behaviour equality (ignores small distance jitter so standing/aiming
    /// steps do not spam logs).
    fn discrete_eq(&self, other: &Self) -> bool {
        self.entity == other.entity
            && self.model_hash == other.model_hash
            && self.pop == other.pop
            && self.behavior == other.behavior
    }
}

/// Full point-in-time state sampled every 100 ms while the robbery probe is active.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RobberyProbeSnapshot {
    pub interaction: InteractionMgrSnapshot,
    pub threads: Vec<ScriptThreadEntry>,
    pub loaded_store_scripts: BTreeSet<u32>,
    pub active_mission_hash: u32,
    pub on_mission_flag: Option<u8>,
    pub clerk: Option<RobberyClerkSnapshot>,
    pub cash: Option<CashBalances>,
    pub wanted: WantedDispatchSnapshot,
    pub player_pos: [f32; 3],
    pub player_interior: InteriorInfo,
}

/// Pure, stateful change-only differ for the Phase R0 robbery probe.
///
/// The first [`Self::diff`] call emits a compact baseline summary; subsequent calls emit
/// **only** the subsystems whose state changed since the previous sample.
#[derive(Clone, Debug, Default)]
pub struct RobberyProbeDiffer {
    prev: Option<RobberyProbeSnapshot>,
    last_logged_pos: Option<[f32; 3]>,
}

impl RobberyProbeDiffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.prev = None;
        self.last_logged_pos = None;
    }

    /// Computes compact log lines for all changes between the previous snapshot and `curr`.
    /// Returns an empty `Vec` when nothing changed.
    pub fn diff(&mut self, elapsed_ms: u64, curr: &RobberyProbeSnapshot) -> Vec<String> {
        let tag = format_elapsed_tag(elapsed_ms);
        let mut lines = Vec::new();

        let Some(prev) = self.prev.as_ref() else {
            // Initial baseline on probe start.
            lines.push(format!(
                "[PROBE][R0]{tag} BASELINE loc=({:.1},{:.1},{:.1}) interior={} (h={}) mission=0x{:08X} on_mission={} threads={} store_loaded={} imgr={}",
                curr.player_pos[0],
                curr.player_pos[1],
                curr.player_pos[2],
                format_hash_hex(curr.player_interior.name_hash),
                curr.player_interior.handle,
                curr.active_mission_hash,
                fmt_opt_u8(curr.on_mission_flag),
                curr.threads.len(),
                curr.loaded_store_scripts.len(),
                format_interaction_compact(&curr.interaction),
            ));
            lines.push(format!(
                "[PROBE][R0]{tag} BASELINE cash={} wanted=stars:{} disp:{}/act:{}/slots:{} clerk={}",
                format_cash_opt(curr.cash),
                curr.wanted.wanted_level,
                curr.wanted.dispatch_unit_count,
                curr.wanted.dispatch_active_count,
                curr.wanted.dispatch_live_slots,
                format_clerk_opt(curr.clerk.as_ref()),
            ));
            self.last_logged_pos = Some(curr.player_pos);
            self.prev = Some(curr.clone());
            return lines;
        };

        // 1. Interaction manager prompts.
        if curr.interaction != prev.interaction {
            lines.push(format!(
                "[PROBE][R0]{tag} imgr {}",
                format_interaction_compact(&curr.interaction)
            ));
        }

        // 2. Script threads started / ended / state changed.
        if let Some(delta) = format_thread_diff(&prev.threads, &curr.threads) {
            lines.push(format!("[PROBE][R0]{tag} threads {delta}"));
        }

        // 3. g_script_store loaded scripts added / removed.
        if curr.loaded_store_scripts != prev.loaded_store_scripts {
            let added: Vec<u32> = curr
                .loaded_store_scripts
                .difference(&prev.loaded_store_scripts)
                .copied()
                .collect();
            let removed: Vec<u32> = prev
                .loaded_store_scripts
                .difference(&curr.loaded_store_scripts)
                .copied()
                .collect();
            if !added.is_empty() || !removed.is_empty() {
                let mut s = String::new();
                if !added.is_empty() {
                    s.push('+');
                    append_hash_list(&mut s, &added, 12);
                }
                if !removed.is_empty() {
                    if !s.is_empty() {
                        s.push(' ');
                    }
                    s.push('-');
                    append_hash_list(&mut s, &removed, 12);
                }
                lines.push(format!("[PROBE][R0]{tag} script_store {s}"));
            }
        }

        // 4. Active mission hash & g_bOnMission.
        if curr.active_mission_hash != prev.active_mission_hash
            || curr.on_mission_flag != prev.on_mission_flag
        {
            lines.push(format!(
                "[PROBE][R0]{tag} mission hash=0x{:08X}->0x{:08X} on_mission={}->{}",
                prev.active_mission_hash,
                curr.active_mission_hash,
                fmt_opt_u8(prev.on_mission_flag),
                fmt_opt_u8(curr.on_mission_flag),
            ));
        }

        // 5. Nearest ped within 8 m (clerk).
        let clerk_changed = match (&prev.clerk, &curr.clerk) {
            (None, None) => false,
            (Some(a), Some(b)) => !a.discrete_eq(b),
            _ => true,
        };
        if clerk_changed {
            lines.push(format!(
                "[PROBE][R0]{tag} clerk {}",
                format_clerk_opt(curr.clerk.as_ref())
            ));
        }

        // 6. Cash balances (wallet / bank / pocket).
        if curr.cash != prev.cash {
            lines.push(format!(
                "[PROBE][R0]{tag} cash {} -> {}",
                format_cash_opt(prev.cash),
                format_cash_opt(curr.cash),
            ));
        }

        // 7. Wanted level & dispatch unit counts.
        if curr.wanted != prev.wanted {
            lines.push(format!(
                "[PROBE][R0]{tag} wanted stars:{}->{} disp:{}->{} act:{}->{} slots:{}->{}",
                prev.wanted.wanted_level,
                curr.wanted.wanted_level,
                prev.wanted.dispatch_unit_count,
                curr.wanted.dispatch_unit_count,
                prev.wanted.dispatch_active_count,
                curr.wanted.dispatch_active_count,
                prev.wanted.dispatch_live_slots,
                curr.wanted.dispatch_live_slots,
            ));
        }

        // 8. Local player position (>= 1 m displacement) and interior hash.
        let interior_changed = curr.player_interior != prev.player_interior;
        let moved_enough = self.last_logged_pos.is_none_or(|p| {
            let dx = curr.player_pos[0] - p[0];
            let dy = curr.player_pos[1] - p[1];
            let dz = curr.player_pos[2] - p[2];
            dx * dx + dy * dy + dz * dz >= POS_CHANGE_THRESHOLD_M * POS_CHANGE_THRESHOLD_M
        });
        if interior_changed || moved_enough {
            self.last_logged_pos = Some(curr.player_pos);
            if interior_changed {
                lines.push(format!(
                    "[PROBE][R0]{tag} loc pos=({:.1},{:.1},{:.1}) interior={} (h={}) -> {} (h={})",
                    curr.player_pos[0],
                    curr.player_pos[1],
                    curr.player_pos[2],
                    format_hash_hex(prev.player_interior.name_hash),
                    prev.player_interior.handle,
                    format_hash_hex(curr.player_interior.name_hash),
                    curr.player_interior.handle,
                ));
            } else {
                lines.push(format!(
                    "[PROBE][R0]{tag} loc pos=({:.1},{:.1},{:.1}) interior={}",
                    curr.player_pos[0],
                    curr.player_pos[1],
                    curr.player_pos[2],
                    format_hash_hex(curr.player_interior.name_hash),
                ));
            }
        }

        self.prev = Some(curr.clone());
        lines
    }
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

fn format_elapsed_tag(elapsed_ms: u64) -> String {
    let secs = elapsed_ms / 1000;
    let ms = elapsed_ms % 1000;
    format!("[+{secs}.{ms:03}s]")
}

fn fmt_opt_u8(v: Option<u8>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |b| b.to_string())
}

fn format_cash_opt(cash: Option<CashBalances>) -> String {
    match cash {
        Some(c) => format!("w={} b={} p={}", c.wallet, c.bank, c.pocket),
        None => "n/a".to_owned(),
    }
}

fn format_interaction_compact(snap: &InteractionMgrSnapshot) -> String {
    let mut s = format!("cnt={} sec={}", snap.total_count, snap.secondary_count);
    if !snap.entries.is_empty() {
        s.push_str(" [");
        for (i, e) in snap.entries.iter().take(8).enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(
                s,
                "{:X}/{:X}/fl:{:X}",
                e.entry_tag, e.obj_vt_rva, e.flags
            );
        }
        if snap.entries.len() > 8 {
            let _ = write!(s, ",+{}", snap.entries.len() - 8);
        }
        s.push(']');
    }
    s
}

fn format_thread_diff(
    prev: &[ScriptThreadEntry],
    curr: &[ScriptThreadEntry],
) -> Option<String> {
    let prev_map: BTreeMap<u32, (u32, u8)> = prev
        .iter()
        .map(|t| (t.tid, (t.script_hash, t.state)))
        .collect();
    let curr_map: BTreeMap<u32, (u32, u8)> = curr
        .iter()
        .map(|t| (t.tid, (t.script_hash, t.state)))
        .collect();

    let mut started = Vec::new();
    let mut changed = Vec::new();
    let mut ended = Vec::new();

    for (&tid, &(hash, st)) in &curr_map {
        match prev_map.get(&tid) {
            None => started.push((tid, hash, st)),
            Some(&(ph, pst)) if ph != hash || pst != st => changed.push((tid, hash, pst, st)),
            _ => {}
        }
    }
    for (&tid, &(hash, _)) in &prev_map {
        if !curr_map.contains_key(&tid) {
            ended.push((tid, hash));
        }
    }

    if started.is_empty() && changed.is_empty() && ended.is_empty() {
        return None;
    }

    let mut out = String::new();
    for (tid, hash, st) in started {
        if !out.is_empty() {
            out.push(' ');
        }
        let _ = write!(out, "+{tid}:0x{hash:08X}(s{st})");
    }
    for (tid, hash, old_st, new_st) in changed {
        if !out.is_empty() {
            out.push(' ');
        }
        let _ = write!(out, "~{tid}:0x{hash:08X}(s{old_st}->s{new_st})");
    }
    for (tid, hash) in ended {
        if !out.is_empty() {
            out.push(' ');
        }
        let _ = write!(out, "-{tid}:0x{hash:08X}");
    }
    Some(out)
}

fn append_hash_list(out: &mut String, hashes: &[u32], limit: usize) {
    out.push('[');
    for (i, h) in hashes.iter().take(limit).enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "0x{h:08X}");
    }
    if hashes.len() > limit {
        let _ = write!(out, ",+{}", hashes.len() - limit);
    }
    out.push(']');
}

fn format_clerk_opt(clerk: Option<&RobberyClerkSnapshot>) -> String {
    let Some(c) = clerk else {
        return "none".to_owned();
    };
    let b = &c.behavior;
    let mut s = format!(
        "ent=0x{:X} d={:.1}m pop={}/{} mission={} model=0x{:016X} intim={} hands={:?} cower={:?} stance={:?} dead={} cop={}",
        c.entity,
        c.dist_m,
        c.pop.pop_internal,
        c.pop.pop_script,
        u8::from(c.pop.is_mission),
        c.model_hash,
        u8::from(b.intimidated),
        b.hands_up_status,
        b.cower_status,
        b.stance,
        u8::from(b.is_dead),
        u8::from(b.is_cop),
    );
    if b.scenario.using_scenario {
        let _ = write!(s, " scen=0x{:08X}", b.scenario.scenario_hash);
    }
    if !b.active_task_ids.is_empty() {
        s.push_str(" tasks=[");
        for (i, id) in b.active_task_ids.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(s, "0x{id:X}");
        }
        s.push(']');
    }
    s
}

/// Formats a complete FT1 population census into compact, greppable log lines.
pub fn format_census_lines(snap: &CensusSnapshot) -> Vec<String> {
    let mut out = Vec::with_capacity(snap.peds.len() + snap.vehicles.len() + 4);
    out.push(format!(
        "[PROBE][FT1] ===== Population Census (r={:.0}m) pos=({:.1},{:.1},{:.1}) interior={} (h={}) peds={} vehs={} =====",
        snap.radius_m,
        snap.local_pos[0],
        snap.local_pos[1],
        snap.local_pos[2],
        format_hash_hex(snap.local_interior.name_hash),
        snap.local_interior.handle,
        snap.peds.len(),
        snap.vehicles.len(),
    ));

    let mut hist = String::from("[PROBE][FT1] histogram(pop_int/pop_scr:peds/vehs):");
    for (&(pop_i, pop_s), &(p_cnt, v_cnt)) in &snap.pop_histogram {
        let _ = write!(hist, " {pop_i}/{pop_s}:{p_cnt}p/{v_cnt}v");
    }
    out.push(hist);

    for p in &snap.peds {
        let scen = if p.scenario.using_scenario {
            format!("0x{:08X}", p.scenario.scenario_hash)
        } else {
            "none".to_owned()
        };
        let veh_str = match p.seat_idx {
            Some(seat) => format!("yes(s{seat})"),
            None => "no".to_owned(),
        };
        out.push(format!(
            "[PROBE][FT1][PED] d={:.1}m pop={}/{} (prev={}) mission={} model=0x{:016X} in_veh={} scen={} player={} cop={} dead={} copy={} ent=0x{:X}",
            p.dist_m,
            p.pop.pop_internal,
            p.pop.pop_script,
            p.pop.prev_pop,
            u8::from(p.pop.is_mission),
            p.model_hash,
            veh_str,
            scen,
            u8::from(p.is_player),
            u8::from(p.is_cop),
            u8::from(p.is_dead),
            u8::from(p.is_copy),
            p.entity,
        ));
    }

    for v in &snap.vehicles {
        let spd = v
            .speed_mps
            .map_or_else(|| "n/a".to_owned(), |s| format!("{s:.2}"));
        let raw_cls = v
            .raw_class_byte
            .map_or_else(|| "n/a".to_owned(), |b| format!("0x{b:02X}"));
        let parked = v
            .parked_flags
            .map_or_else(|| "n/a".to_owned(), |f| format!("0x{f:X}"));
        out.push(format!(
            "[PROBE][FT1][VEH] d={:.1}m pop={}/{} (prev={}) mission={} model=0x{:016X} driver={} occ={} speed={}m/s class={:?}({raw_cls}) parked={parked} copy={} ent=0x{:X}",
            v.dist_m,
            v.pop.pop_internal,
            v.pop.pop_script,
            v.pop.prev_pop,
            u8::from(v.pop.is_mission),
            v.model_hash,
            u8::from(v.driver_present),
            v.occupant_count,
            spd,
            v.class,
            u8::from(v.is_copy),
            v.entity,
        ));
    }

    out.push("[PROBE][FT1] ===== End Census =====".to_owned());
    out
}

// ---------------------------------------------------------------------------
// Game-thread runtime (HookHub MainTick callback, ONLY installed when enabled)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct KeyEdges {
    census: bool,
    robbery: bool,
    store_marker: bool,
    mission_lock: bool,
}

struct ProbeTickState {
    pools: WorldPools,
    edges: KeyEdges,
    robbery_active: bool,
    robbery_started_at: Option<Instant>,
    last_robbery_sample: Option<Instant>,
    differ: RobberyProbeDiffer,
    script_store_cache: Option<ScriptStoreCache>,
}

impl ProbeTickState {
    fn new() -> Self {
        Self {
            pools: WorldPools::new(),
            edges: KeyEdges::default(),
            robbery_active: false,
            robbery_started_at: None,
            last_robbery_sample: None,
            differ: RobberyProbeDiffer::new(),
            script_store_cache: None,
        }
    }
}

struct ResearchProbeTickCtx {
    title_base: u64,
    rvas: RvaTable,
    cfg: ResearchProbeConfig,
    stores_marked_path: PathBuf,
    logger: LogHandle,
    state: Mutex<ProbeTickState>,
}

impl ResearchProbeTickCtx {
    fn poll_rising_edge(vk: u32, was_down: &mut bool, focused: bool) -> bool {
        if vk == 0 {
            *was_down = false;
            return false;
        }
        let down = focused && crate::input::key_down(vk as i32);
        let fired = down && !*was_down;
        *was_down = down;
        fired
    }

    fn on_main_tick(&self) {
        if self.title_base < USER_MIN_ADDR as u64 || self.rvas.local_player_ped == 0 {
            return;
        }
        let Some(ped_ptr_addr) =
            (self.title_base as usize).checked_add(self.rvas.local_player_ped as usize)
        else {
            return;
        };
        let Some(local_ped) = veh_read::<u64>(ped_ptr_addr) else {
            return;
        };
        if (local_ped as usize) < USER_MIN_ADDR {
            return;
        }

        // SAFETY: invoked exclusively from HookHub's `MainTick` trampoline on the game thread.
        let gt = unsafe { GameThread::assert_current_thread() };
        let Ok(mut st) = self.state.try_lock() else {
            return;
        };

        let focused = crate::input::foreground_is_our_process();
        let census_pressed =
            Self::poll_rising_edge(self.cfg.census_key, &mut st.edges.census, focused);
        let robbery_pressed =
            Self::poll_rising_edge(self.cfg.robbery_probe_key, &mut st.edges.robbery, focused);
        let marker_pressed = Self::poll_rising_edge(
            self.cfg.store_marker_key,
            &mut st.edges.store_marker,
            focused,
        );
        let lock_toggle_pressed = Self::poll_rising_edge(
            self.cfg.mission_lock_toggle_key,
            &mut st.edges.mission_lock,
            focused,
        );

        let now = Instant::now();
        let need_robbery_sample = st.robbery_active
            && st
                .last_robbery_sample
                .is_none_or(|t| now.saturating_duration_since(t) >= ROBBERY_PROBE_INTERVAL);

        if !(census_pressed
            || robbery_pressed
            || marker_pressed
            || lock_toggle_pressed
            || need_robbery_sample)
        {
            return;
        }

        // Refresh pool slabs only on frames where an action or 100 ms sample actually runs.
        st.pools.refresh_frame(self.title_base, &self.rvas);
        let ped_slab = st.pools.peds.as_ref().map(|p| p.slab);
        let veh_slab = st.pools.vehicles.as_ref().map(|v| v.slab);

        // 1. FT1 Population Census key.
        if census_pressed {
            if let Some(snap) = run_population_census(
                &gt,
                self.title_base,
                &self.rvas,
                ped_slab.as_ref(),
                veh_slab.as_ref(),
                local_ped,
                CENSUS_RADIUS_M,
                |ent| world::with_world(|w| w.is_copy(ent)),
            ) {
                for line in format_census_lines(&snap) {
                    self.logger.info(line);
                }
            } else {
                self.logger
                    .warn("[PROBE][FT1] Population census failed: local player position unreadable");
            }
        }

        // 2. Phase R0 Robbery Probe start/stop toggle.
        if robbery_pressed {
            st.robbery_active = !st.robbery_active;
            if st.robbery_active {
                st.differ.reset();
                st.robbery_started_at = Some(now);
                st.last_robbery_sample = None;
                if st.script_store_cache.is_none() {
                    st.script_store_cache = Some(ScriptStoreCache::build_from_memory(
                        self.title_base,
                        &self.rvas,
                    ));
                }
                self.logger.important(format!(
                    "[PROBE][R0] Robbery probe STARTED (key={}, 100 ms change-only logging)",
                    vk_display_name(self.cfg.robbery_probe_key)
                ));
            } else {
                let dur_s = st
                    .robbery_started_at
                    .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32());
                st.robbery_started_at = None;
                st.last_robbery_sample = None;
                st.differ.reset();
                self.logger.important(format!(
                    "[PROBE][R0] Robbery probe STOPPED after {dur_s:.1}s"
                ));
            }
        }

        // 2b. Sample robbery probe every 100 ms while active (including immediately on start).
        if st.robbery_active
            && st
                .last_robbery_sample
                .is_none_or(|t| now.saturating_duration_since(t) >= ROBBERY_PROBE_INTERVAL)
        {
            st.last_robbery_sample = Some(now);
            let elapsed_ms = st
                .robbery_started_at
                .map_or(0, |t| now.saturating_duration_since(t).as_millis() as u64);
            let snapshot = self.collect_robbery_snapshot(
                &gt,
                ped_slab.as_ref(),
                local_ped,
                st.script_store_cache.as_ref(),
            );
            for line in st.differ.diff(elapsed_ms, &snapshot) {
                self.logger.info(line);
            }
        }

        // 3. R0.8 Store marker key.
        if marker_pressed {
            self.record_store_marker(&gt, ped_slab.as_ref(), local_ped);
        }

        // 4. R0.6 Mission-lock suppress_ambient_events live toggle key.
        if lock_toggle_pressed {
            match toggle_suppress_ambient_events(&gt, self.title_base, &self.rvas) {
                Some((before, after)) => {
                    set_live_suppress_ambient_override(Some(after));
                    self.logger.important(format!(
                        "[PROBE][R0.6] Toggled suppress_ambient_events: {before} -> {after}"
                    ));
                }
                None => {
                    self.logger.warn(
                        "[PROBE][R0.6] Failed to toggle suppress_ambient_events (flag/fn RVA unreadable)",
                    );
                }
            }
        }
    }

    fn collect_robbery_snapshot(
        &self,
        gt: &GameThread,
        ped_slab: Option<&gottwoapples_game::mem::PoolSlab>,
        local_ped: u64,
        script_store_cache: Option<&ScriptStoreCache>,
    ) -> RobberyProbeSnapshot {
        let (player_pos, _) =
            read_local_pos_and_heading(ped_slab, &self.rvas, local_ped).unwrap_or(([0.0; 3], 0.0));
        let player_interior = read_entity_interior(gt, self.title_base, &self.rvas, local_ped);
        let interaction = read_interaction_mgr_snapshot(self.title_base, &self.rvas);
        let threads = read_active_script_threads(self.title_base, &self.rvas);
        let loaded_store_scripts = script_store_cache
            .map(|c| c.read_loaded_hashes(self.title_base, &self.rvas))
            .unwrap_or_default();
        let (active_mission_hash, on_mission_flag) =
            read_active_mission_status(gt, self.title_base, &self.rvas);
        let cash = read_cash_balances(gt, self.title_base, &self.rvas, local_ped);
        let wanted = read_wanted_and_dispatch(gt, self.title_base, &self.rvas, local_ped);

        let clerk = ped_slab
            .and_then(|slab| {
                find_nearest_ped(slab, &self.rvas, local_ped, player_pos, CLERK_RADIUS_M)
            })
            .map(|nearest| {
                let behavior = read_clerk_behavior(
                    gt,
                    self.title_base,
                    &self.rvas,
                    ped_slab,
                    nearest.entity,
                );
                RobberyClerkSnapshot {
                    entity: nearest.entity,
                    dist_m: nearest.dist_m,
                    model_hash: nearest.model_hash,
                    pop: nearest.pop,
                    behavior,
                }
            });

        RobberyProbeSnapshot {
            interaction,
            threads,
            loaded_store_scripts,
            active_mission_hash,
            on_mission_flag,
            clerk,
            cash,
            wanted,
            player_pos,
            player_interior,
        }
    }

    fn record_store_marker(
        &self,
        gt: &GameThread,
        ped_slab: Option<&gottwoapples_game::mem::PoolSlab>,
        local_ped: u64,
    ) {
        let Some((pos, heading)) = read_local_pos_and_heading(ped_slab, &self.rvas, local_ped)
        else {
            self.logger
                .warn("[PROBE][STORE] Store marker skipped: local player position unreadable");
            return;
        };
        let interior = read_entity_interior(gt, self.title_base, &self.rvas, local_ped);
        let nearest = ped_slab.and_then(|slab| {
            find_nearest_ped(
                slab,
                &self.rvas,
                local_ped,
                pos,
                STORE_MARKER_PED_RADIUS_M,
            )
        });
        let marker = StoreMarker {
            interior: format_hash_hex(interior.name_hash),
            interior_handle: interior.handle,
            pos,
            heading,
            nearest_ped_model: nearest.map(|p| format!("0x{:016X}", p.model_hash)),
            nearest_ped_pos: nearest.map(|p| p.pos),
        };
        match append_store_marker(&self.stores_marked_path, &marker) {
            Ok(total) => {
                self.logger.important(format!(
                    "[PROBE][STORE] Marked store #{total}: interior={} (h={}) pos=({:.2},{:.2},{:.2}) hdg={:.1} nearest_ped={} -> {}",
                    marker.interior,
                    marker.interior_handle,
                    marker.pos[0],
                    marker.pos[1],
                    marker.pos[2],
                    marker.heading,
                    marker.nearest_ped_model.as_deref().unwrap_or("none"),
                    self.stores_marked_path.display(),
                ));
            }
            Err(e) => {
                self.logger.error(format!(
                    "[PROBE][STORE] Failed writing {}: {e}",
                    self.stores_marked_path.display()
                ));
            }
        }
    }
}

unsafe extern "system" fn research_probe_tick_trampoline(user_data: usize) {
    if user_data == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `user_data` points to `ResearchProbeRuntime::_tick_ctx`, alive until
        // `tick_token` drops and `in_flight == 0`.
        let ctx = unsafe { &*(user_data as *const ResearchProbeTickCtx) };
        ctx.on_main_tick();
    }));
}

/// Owned HookHub `MainTick` handle for the in-game research probe.
///
/// Only constructed when `[debug] research_probe = true`. Dropping cleanly unregisters the
/// `MainTick` callback and waits for any in-flight tick before freeing context memory.
pub struct ResearchProbeRuntime {
    tick_token: Option<TickToken>,
    _tick_ctx: Box<ResearchProbeTickCtx>,
}

impl ResearchProbeRuntime {
    /// Starts the research probe if and only if `cfg.enabled == true`.
    ///
    /// Returns `None` with **zero HookHub callbacks and zero allocations** when disabled.
    pub fn try_start(
        hub: &HookHub,
        title_base: u64,
        rvas: RvaTable,
        cfg: ResearchProbeConfig,
        data_dir: PathBuf,
        logger: LogHandle,
    ) -> Option<Self> {
        if !cfg.enabled {
            return None;
        }
        let stores_marked_path = data_dir.join(STORES_MARKED_FILENAME);
        let tick_ctx = Box::new(ResearchProbeTickCtx {
            title_base,
            rvas: rvas.clone(),
            cfg,
            stores_marked_path: stores_marked_path.clone(),
            logger: logger.clone(),
            state: Mutex::new(ProbeTickState::new()),
        });

        let spec = CallsiteSpec {
            kind: CallsiteKind::MainTick,
            callsite_addr: (title_base as usize).wrapping_add(rvas.main_tick_callsite as usize),
            expected_orig_target: (title_base as usize)
                .wrapping_add(rvas.main_tick_orig_target as usize),
            allow_foreign_e8_chain: true,
        };
        let tick_token = match hub.register_callsite(
            spec,
            PRIORITY_MP + 12,
            research_probe_tick_trampoline,
            &*tick_ctx as *const ResearchProbeTickCtx as usize,
        ) {
            Ok(tok) => {
                logger.important(format!(
                    "[PROBE] Research probe ENABLED: census={} robbery_toggle={} store_marker={} mission_lock_toggle={} stores_file={}",
                    vk_display_name(cfg.census_key),
                    vk_display_name(cfg.robbery_probe_key),
                    vk_display_name(cfg.store_marker_key),
                    vk_display_name(cfg.mission_lock_toggle_key),
                    stores_marked_path.display(),
                ));
                Some(tok)
            }
            Err(e) => {
                logger.error(format!(
                    "[PROBE] Failed to register MainTick callback for research probe: {e}"
                ));
                None
            }
        };

        Some(Self {
            tick_token,
            _tick_ctx: tick_ctx,
        })
    }
}

impl Drop for ResearchProbeRuntime {
    fn drop(&mut self) {
        // Stop new MainTick invocations and wait for any in-flight callback to drain first.
        self.tick_token = None;
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use gottwoapples_game::ped::PedStance;
    use gottwoapples_game::probe::{InteractionEntry, PedScenarioInfo, decode_entity_pop_info};
    use tempfile::tempdir;

    fn sample_snapshot() -> RobberyProbeSnapshot {
        RobberyProbeSnapshot {
            interaction: InteractionMgrSnapshot {
                total_count: 1,
                secondary_count: 2,
                entries: vec![InteractionEntry {
                    entry_tag: 0x1234,
                    obj_vt_rva: 0x5678,
                    flags: 0x01,
                }],
            },
            threads: vec![
                ScriptThreadEntry {
                    tid: 1,
                    script_hash: 0x5B5E_EFFE,
                    state: 0,
                },
                ScriptThreadEntry {
                    tid: 7,
                    script_hash: 0x1111_2222,
                    state: 1,
                },
            ],
            loaded_store_scripts: BTreeSet::from([0x5B5E_EFFE, 0xAAAA_BBBB]),
            active_mission_hash: 0,
            on_mission_flag: Some(0),
            clerk: Some(RobberyClerkSnapshot {
                entity: 0x2000_1000,
                dist_m: 2.3,
                model_hash: 0xDEAD_BEEF_1234_5678,
                pop: decode_entity_pop_info(3 << 18),
                behavior: ClerkBehaviorState {
                    intimidated: false,
                    hands_up_status: Some(7),
                    cower_status: Some(7),
                    stance: Some(PedStance::Standing),
                    is_dead: false,
                    is_cop: false,
                    scenario: PedScenarioInfo {
                        using_scenario: true,
                        scenario_hash: 0xCAFE_BABE,
                    },
                    active_task_ids: vec![0x42],
                },
            }),
            cash: Some(CashBalances {
                wallet: 500,
                bank: 2500,
                pocket: 120,
            }),
            wanted: WantedDispatchSnapshot {
                wanted_level: 0,
                dispatch_unit_count: 0,
                dispatch_active_count: 0,
                dispatch_live_slots: 0,
            },
            player_pos: [100.0, 200.0, 10.0],
            player_interior: InteriorInfo {
                handle: 42,
                name_hash: 0xABCD_1234,
            },
        }
    }

    #[test]
    fn default_config_installs_zero_probe_callbacks() {
        let dir = tempdir().expect("tempdir");
        let log = LogHandle::start(dir.path().join("mp.log"), dir.path().join("profile.log"));
        let pid = std::process::id();
        let hub = HookHub::attach_or_create_named(
            &format!("Local\\G2A_ResearchProbeOff_{pid}"),
            &format!("Local\\G2A_ResearchProbeOffMtx_{pid}"),
        )
        .expect("isolated hub");

        let cfg = ResearchProbeConfig::from_mp_config(&MpConfig::default());
        assert!(!cfg.enabled);
        let rt = ResearchProbeRuntime::try_start(
            &hub,
            0x1_4000_0000,
            RvaTable::default(),
            cfg,
            dir.path().to_path_buf(),
            log.clone(),
        );
        assert!(rt.is_none(), "disabled research_probe must return None");
        log.shutdown();
    }

    #[test]
    fn robbery_differ_emits_baseline_once_and_silence_when_unchanged() {
        let mut differ = RobberyProbeDiffer::new();
        let snap = sample_snapshot();

        let first = differ.diff(0, &snap);
        assert_eq!(first.len(), 2, "baseline emits 2 compact summary lines");
        assert!(first[0].contains("BASELINE"));
        assert!(first[0].contains("0xABCD1234"));
        assert!(first[1].contains("w=500 b=2500 p=120"));

        // Identical sample produces ZERO lines.
        assert!(differ.diff(100, &snap).is_empty());

        // Tiny sub-1m player step and small clerk distance wobble produce ZERO lines.
        let mut jittered = snap.clone();
        jittered.player_pos = [100.4, 200.3, 10.0];
        jittered.clerk.as_mut().unwrap().dist_m = 2.6;
        assert!(
            differ.diff(200, &jittered).is_empty(),
            "sub-threshold position/distance jitter must not spam logs"
        );
    }

    #[test]
    fn robbery_differ_logs_only_changed_subsystems_compactly() {
        let mut differ = RobberyProbeDiffer::new();
        let mut snap = sample_snapshot();
        let _ = differ.diff(0, &snap);

        // 1. Interaction prompt changes alone -> only `imgr` line emitted.
        snap.interaction.entries[0].flags = 0x11;
        let lines = differ.diff(100, &snap);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("[+0.100s] imgr"));
        assert!(lines[0].contains("fl:11"));

        // 2. Script thread starts, one ends, one changes state, and store loads a script.
        snap.threads.retain(|t| t.tid != 7);
        snap.threads[0].state = 1;
        snap.threads.push(ScriptThreadEntry {
            tid: 99,
            script_hash: 0xB0B0_C0C0,
            state: 0,
        });
        snap.loaded_store_scripts.insert(0xB0B0_C0C0);
        snap.loaded_store_scripts.remove(&0xAAAA_BBBB);
        let lines = differ.diff(200, &snap);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("threads"));
        assert!(lines[0].contains("+99:0xB0B0C0C0(s0)"));
        assert!(lines[0].contains("~1:0x5B5EEFFE(s0->s1)"));
        assert!(lines[0].contains("-7:0x11112222"));
        assert!(lines[1].contains("script_store +[0xB0B0C0C0] -[0xAAAABBBB]"));

        // 3. Clerk becomes intimidated and raises hands.
        {
            let clerk = snap.clerk.as_mut().unwrap();
            clerk.behavior.intimidated = true;
            clerk.behavior.hands_up_status = Some(1);
            clerk.behavior.active_task_ids.push(0x16E);
        }
        let lines = differ.diff(300, &snap);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("clerk"));
        assert!(lines[0].contains("intim=1"));
        assert!(lines[0].contains("hands=Some(1)"));
        assert!(lines[0].contains("0x16E"));

        // 4. Cash payout + wanted stars + dispatch units arrive.
        snap.cash.as_mut().unwrap().pocket += 450;
        snap.wanted.wanted_level = 2;
        snap.wanted.dispatch_unit_count = 3;
        snap.wanted.dispatch_live_slots = 3;
        let lines = differ.diff(400, &snap);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("cash w=500 b=2500 p=120 -> w=500 b=2500 p=570"));
        assert!(lines[1].contains("wanted stars:0->2 disp:0->3 act:0->0 slots:0->3"));

        // 5. Mission flag changes & player exits interior.
        snap.active_mission_hash = 0x1234_5678;
        snap.on_mission_flag = Some(1);
        snap.player_interior = InteriorInfo {
            handle: 0,
            name_hash: 0,
        };
        let lines = differ.diff(500, &snap);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("mission hash=0x00000000->0x12345678 on_mission=0->1"));
        assert!(lines[1].contains("interior=0xABCD1234 (h=42) -> 0x00000000 (h=0)"));

        // 6. Clerk leaves 8 m range -> logs `clerk none`.
        snap.clerk = None;
        let lines = differ.diff(600, &snap);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("clerk none"));

        // 7. Moving >= 1 m logs updated position.
        snap.player_pos = [102.0, 200.0, 10.0];
        let lines = differ.diff(700, &snap);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("loc pos=(102.0,200.0,10.0)"));
    }

    #[test]
    fn store_marker_writer_creates_appends_and_preserves_json_schema() {
        let dir = tempdir().expect("tempdir");
        let path = dir
            .path()
            .join("mods")
            .join("GotTwoApplesMP")
            .join(STORES_MARKED_FILENAME);
        assert!(!path.exists());

        let m1 = StoreMarker {
            interior: "0x1A2B3C4D".into(),
            interior_handle: 11,
            pos: [123.5, -456.25, 14.0],
            heading: 90.5,
            nearest_ped_model: Some("0x0102030405060708".into()),
            nearest_ped_pos: Some([124.5, -455.0, 14.0]),
        };
        assert_eq!(append_store_marker(&path, &m1).expect("append m1"), 1);

        let m2 = StoreMarker {
            interior: "0x00000000".into(),
            interior_handle: 0,
            pos: [10.0, 20.0, 30.0],
            heading: 270.0,
            nearest_ped_model: None,
            nearest_ped_pos: None,
        };
        assert_eq!(append_store_marker(&path, &m2).expect("append m2"), 2);

        let raw = std::fs::read_to_string(&path).expect("read json");
        let parsed: Vec<StoreMarker> = serde_json::from_str(&raw).expect("valid JSON array");
        assert_eq!(parsed, vec![m1, m2]);

        // Verify exact required JSON field names exist in the raw output.
        let val: serde_json::Value = serde_json::from_str(&raw).expect("parse value");
        let first_obj = val[0].as_object().expect("first object");
        for key in [
            "interior",
            "pos",
            "heading",
            "nearest_ped_model",
            "nearest_ped_pos",
        ] {
            assert!(first_obj.contains_key(key), "missing required JSON key {key}");
        }
    }

    #[test]
    fn store_marker_writer_handles_empty_file_and_rejects_corrupt_json() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join(STORES_MARKED_FILENAME);
        std::fs::write(&path, "   \n").expect("write empty");

        let m = StoreMarker {
            interior: "0xDEADBEEF".into(),
            interior_handle: 3,
            pos: [1.0, 2.0, 3.0],
            heading: 0.0,
            nearest_ped_model: None,
            nearest_ped_pos: None,
        };
        assert_eq!(append_store_marker(&path, &m).expect("append empty"), 1);

        std::fs::write(&path, "{not valid json").expect("write corrupt");
        let err = append_store_marker(&path, &m).expect_err("corrupt file must error");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
