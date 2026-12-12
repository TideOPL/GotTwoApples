// SPDX-License-Identifier: GPL-3.0-or-later
//! Multiplayer mission & blip lock [`SyncModule`] (`sync_mission_lock`).
//!
//! Wires [`gottwoapples_game::missions::MissionLock`] into the GotTwoApples MP session lifecycle:
//! - On [`SyncModule::on_session_start`], arms a pending enter for the next game tick (because
//!   `MissionLock::can_join` and `MissionLock::enter` require `&GameThread`).
//! - On the first game tick:
//!   - Runs [`LockEngine::detect_mission`] to evaluate **both** the legacy check
//!     (`MissionLock::can_join`) and the new story-mission signal (`g_bOnMission` / optional
//!     `mission_flow_active_flag`), and **always logs** both signals plus raw game diagnostics
//!     (`on_mission_flag`, `flow_flag`, `active_hash`, `activity_bits`, `player_act_flags`).
//!   - Refusal is split from detection: controlled by `refuse_mid_mission` (OFF by default;
//!     switchable via `mp.ini` `[mission_lock] refuse_mid_mission = true` or env var
//!     `GOTTWOAPPLES_MP_REFUSE_MID_MISSION=1`) and gated **exclusively** on the new signal.
//!     When refusing, requests a clean session leave via [`OutboundSender::send_leave`] and
//!     displays the HUD notice `"Finish or quit your mission before joining MP"`.
//!   - Otherwise calls `enter` with `live_lock_config()`, exempting blips whose target
//!     entity is a remote player or vehicle copy registered in [`crate::sync::world::SyncWorld`]
//!     (`world.is_copy(entity)`), so friends' blips remain visible.
//!   - If `mp.ini` sets `[debug] dump_blips = true`, logs `dump_blips` once on enter (S3 Test T1).
//! - On each subsequent game tick, runs `MissionLock::tick_with_budget` (via `tick_with_exempt`)
//!   strictly within `ctx.budget`.
//! - On [`SyncModule::on_session_end`]:
//!   - If invoked on the game thread (the normal `MainTick` path for user Leave and server
//!     disconnect, detected via the `ThreadId` recorded while holding `&GameThread`), restores
//!     blips, activities, and autosave immediately via `MissionLock::leave`.
//!   - If invoked off the game thread, **never** calls `MissionLock::leave` off-thread; instead
//!     defers restoration to the next game tick.
//!   - On process exit / unload (`Drop`), if no further game tick ever runs (LarpCity never
//!     `FreeLibrary`'s mods, and on process exit the game process's memory dies with it), logs one
//!     diagnostic line and skips game-thread restore rather than touching RAGE state off-thread.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use gottwoapples_game::budget::FrameBudget;
use gottwoapples_game::entity::GameThread;
use gottwoapples_game::mem::{PoolSlab, PoolSlabDiscovery, USER_MAX_ADDR, USER_MIN_ADDR, veh_read};
use gottwoapples_game::missions::{
    ACTIVITY_TYPE_TOGGLEABLE_MASK, BlipInfo, LiveGameBackend, MissionBackend, MissionLock,
    MissionLockConfig, MissionLockCounters, OFF_CBLIP_TARGET, decode_blip_handle,
    slab_is_blip_handle_live,
};
use gottwoapples_game::rva::RvaTable;

use crate::config::parse_bool;
use crate::logger::LogHandle;
use crate::paths::MpPaths;
use crate::runtime::DLL_HMODULE;
use crate::sync::world;
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// HUD notice shown when a player attempts to enter MP while an SP mission is active.
pub const MID_MISSION_REFUSAL_NOTICE: &str = "Finish or quit your mission before joining MP";

/// How long the mid-mission refusal HUD notice remains visible after requesting Leave.
pub const MISSION_LOCK_NOTICE_DURATION: Duration = Duration::from_secs(6);

/// Environment variable fallback for enabling mid-mission refusal when `[mission_lock]
/// refuse_mid_mission` is not set in `mp.ini`.
pub const ENV_REFUSE_MID_MISSION: &str = "GOTTWOAPPLES_MP_REFUSE_MID_MISSION";

/// Optional `rvas.json` key for a stricter mission-flow active byte.
///
/// Degrades gracefully to `None` when absent from `rvas.json`, falling back to `g_bOnMission`
/// (`0x09E40E38`, `MISC::SET_MISSION_FLAG`).
pub const RVA_KEY_MISSION_FLOW_ACTIVE_FLAG: &str = "mission_flow_active_flag";

/// Structured mid-mission detection snapshot collected on every MP session start.
///
/// Splits **detection** (always evaluated and logged on every session start) from **refusal**
/// (controlled by `refuse_mid_mission` and gated strictly on [`Self::new_signal`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MissionCheckReport {
    /// Legacy check outcome from [`MissionLock::can_join`] (`g_bOnMission != 0` OR
    /// `get_active_mission_hash() != 0` without a free-roam baseline).
    pub old_result: Result<(), &'static str>,
    /// New story-mission signal: `true` only when the active mission flag is set
    /// (`mission_flow_flag` if configured in `rvas.json`, otherwise `g_bOnMission` alone —
    /// never the sticky `get_active_mission_hash()` profile stat).
    pub new_signal: bool,
    /// Raw `g_bOnMission` byte (`0x09E40E38`, written by `MISC::SET_MISSION_FLAG`).
    pub on_mission_flag: Option<u8>,
    /// Raw byte from optional `rvas.json` key `mission_flow_active_flag` (`None` when absent).
    pub mission_flow_flag: Option<u8>,
    /// Raw `u32` returned by `get_active_mission_hash()` (`0x0289E1E0`).
    pub active_mission_hash: u32,
    /// Pre-enter `g_ActivityTypeEnabledBits` (`0x07BD6178`, observed as `0x00000090` in free roam).
    pub activity_bits: Option<u32>,
    /// Pre-enter `[g_rel_temp_mgr + 0x178]` player activity block flags (`0x0A94B7A8`).
    pub player_activity_flags: Option<u32>,
}

impl Default for MissionCheckReport {
    fn default() -> Self {
        Self {
            old_result: Ok(()),
            new_signal: false,
            on_mission_flag: None,
            mission_flow_flag: None,
            active_mission_hash: 0,
            activity_bits: None,
            player_activity_flags: None,
        }
    }
}

impl MissionCheckReport {
    /// Evaluates the new story-mission signal from raw flag bytes.
    ///
    /// Uses `mission_flow_flag` when an optional `mission_flow_active_flag` RVA is present and
    /// readable; otherwise falls back to `on_mission_flag` (`g_bOnMission`, `0x09E40E38`).
    /// Degrades gracefully to `false` when neither flag is readable.
    #[inline]
    pub const fn evaluate_new_signal(
        on_mission_flag: Option<u8>,
        mission_flow_flag: Option<u8>,
    ) -> bool {
        match mission_flow_flag {
            Some(v) => v != 0,
            None => matches!(on_mission_flag, Some(v) if v != 0),
        }
    }

    /// Returns `true` if the legacy `can_join` check reported an active mission.
    #[inline]
    pub const fn old_signal(&self) -> bool {
        self.old_result.is_err()
    }

    /// Returns `true` if the new story-mission signal reported an active mission.
    #[inline]
    pub const fn new_signal(&self) -> bool {
        self.new_signal
    }

    /// Returns `true` if and only if refusal is enabled AND the new signal says mid-mission.
    #[inline]
    pub const fn should_refuse(&self, refuse_enabled: bool) -> bool {
        refuse_enabled && self.new_signal
    }

    /// Formats a single-line diagnostic summary logged on every session start.
    pub fn format_log_line(&self, refuse_enabled: bool) -> String {
        let old_err = self.old_result.err().unwrap_or("none");
        let action = if self.should_refuse(refuse_enabled) {
            "refuse"
        } else if self.new_signal {
            "enter (refuse off)"
        } else if self.old_signal() {
            "enter (old-only)"
        } else {
            "enter"
        };
        format!(
            "[mission_lock] mission check: old={} (err='{}') new={} (on_mission_flag={}, flow_flag={}, active_hash=0x{:08X}, activity_bits={}, player_act_flags={}) refuse_mid_mission={} -> {}",
            self.old_signal(),
            old_err,
            self.new_signal,
            fmt_opt_u8(self.on_mission_flag),
            fmt_opt_u8(self.mission_flow_flag),
            self.active_mission_hash,
            fmt_opt_hex(self.activity_bits),
            fmt_opt_hex(self.player_activity_flags),
            refuse_enabled,
            action,
        )
    }
}

/// Safely reads an optional `u8` flag at `title_base + rvas.get(key)`, degrading gracefully to
/// `None` when the key is missing, zero, or outside canonical user-mode memory.
fn read_optional_flag_rva(title_base: u64, rvas: &RvaTable, key: &str) -> Option<u8> {
    if title_base < USER_MIN_ADDR as u64 {
        return None;
    }
    let rva = rvas.get(key).filter(|&v| v != 0)?;
    let addr = title_base.checked_add(rva)?;
    let addr_u = usize::try_from(addr).ok()?;
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&addr_u) {
        return None;
    }
    veh_read::<u8>(addr_u)
}

/// Explicit lifecycle state of [`MissionLockModule`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockPhase {
    /// Not in a session; no lock active and nothing pending.
    Idle,
    /// `on_session_start` fired; waiting for a game tick (`&GameThread`) to check `can_join` and
    /// enter `MissionLock`.
    EnterPending,
    /// `MissionLock::enter` succeeded and is currently active.
    Active,
    /// `can_join` refused entry mid-mission; `OutboundEvent::Leave` has been queued and the HUD
    /// notice is active while waiting for session teardown.
    RefusedMidMission,
    /// `on_session_end` ran off the game thread while `Active`; `MissionLock::leave` is deferred
    /// to the next game tick (or skipped on drop if no game tick ever runs).
    LeavePending { reenter_after_leave: bool },
}

/// Structured diagnostics captured across a [`MissionLock::enter`] call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnterReport {
    pub counters: MissionLockCounters,
    pub activities_disabled: u32,
    pub saved_activity_bits: Option<u32>,
    pub autosave_before: Option<u8>,
    pub autosave_after: Option<u8>,
}

/// Structured diagnostics captured across a [`MissionLock::leave`] call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeaveReport {
    pub counters: MissionLockCounters,
    pub restored_now: u64,
    pub activities_restored: u32,
    pub autosave_before: Option<u8>,
    pub autosave_after: Option<u8>,
}

/// Thin wrapper around [`MissionLock<B>`] that is [`Send`] because we never store a non-`Send`
/// callback via [`MissionLock::set_exempt_callback`] (all exempt checks are passed per call via
/// `*_with_exempt`).
struct SendMissionLock<B: MissionBackend + Send>(MissionLock<B>);

// SAFETY: Every field of `MissionLock<B>` is `Send` when `B: Send`, except
// `exempt_cb: Option<Box<dyn Fn(u32) -> bool>>`. `SendMissionLock` never exposes or calls
// `set_exempt_callback`, so `exempt_cb` is unconditionally `None`.
unsafe impl<B: MissionBackend + Send> Send for SendMissionLock<B> {}

/// Engine boundary driven by [`MissionLockModule`], implemented by [`LiveLockEngine`] in
/// production and replaceable in headless (`game: None`) unit tests.
pub trait LockEngine: Send {
    /// Returns `true` only for test fakes that can execute without `&GameThread` / `title_base`.
    fn allows_headless(&self) -> bool {
        false
    }

    fn can_join(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> Result<(), &'static str>;

    /// Evaluates both the legacy `can_join` check and the new story-mission signal alongside raw
    /// game diagnostics (always called once per session start).
    fn detect_mission(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> MissionCheckReport {
        MissionCheckReport {
            old_result: self.can_join(gt, title_base, rvas),
            ..MissionCheckReport::default()
        }
    }

    fn enter(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        now: Instant,
    ) -> EnterReport;

    fn dump_blips(&mut self, gt: Option<&GameThread>) -> Vec<BlipInfo>;

    fn tick(&mut self, gt: Option<&GameThread>, now: Instant, budget: &mut FrameBudget);

    fn leave(&mut self, gt: Option<&GameThread>) -> LeaveReport;

    /// Returns the most recent `g_cblip_pool` slab discovery outcome, if any.
    fn blip_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
        None
    }
}

/// Resolves the attached `CEntity*` for a live `CBlip` handle using Tier 1 [`PoolSlab`] reads and
/// `CBlipTarget_is_entity` / `CBlipTarget_get_entity` (`scrThread`-free).
fn resolve_blip_handle_entity<B: MissionBackend>(
    backend: &B,
    gt: &GameThread,
    slab: &PoolSlab,
    handle: u32,
) -> u64 {
    if !slab_is_blip_handle_live(slab, handle) {
        return 0;
    }
    let (slot, _) = decode_blip_handle(handle);
    let target_ptr = slab
        .read_field_at_slot::<u64>(slot, OFF_CBLIP_TARGET)
        .unwrap_or(0);
    if (target_ptr as usize) < USER_MIN_ADDR {
        return 0;
    }
    backend.resolve_target_entity(gt, target_ptr)
}

/// Returns `true` when `handle` belongs to a blip attached to any remote player or vehicle copy
/// tracked in [`crate::sync::world::SyncWorld`].
fn is_blip_on_remote_copy<B: MissionBackend>(
    backend: &B,
    gt: &GameThread,
    slab: Option<PoolSlab>,
    has_copies: bool,
    handle: u32,
) -> bool {
    if !has_copies {
        return false;
    }
    let Some(slab) = slab else {
        return false;
    };
    let entity = resolve_blip_handle_entity(backend, gt, &slab, handle);
    entity != 0 && world::with_world(|w| w.is_copy(entity))
}

/// Returns `true` when `handle` is exempt from mission-lock hiding: either explicitly registered
/// in [`crate::sync::world::SyncWorld::marker_blips`] (covers both entity and far-player coords
/// blips) or attached to any remote player/vehicle copy entity.
fn is_blip_exempt<B: MissionBackend>(
    backend: &B,
    gt: &GameThread,
    slab: Option<PoolSlab>,
    has_copies: bool,
    marker_blips: &HashSet<u32>,
    handle: u32,
) -> bool {
    if handle != 0 && marker_blips.contains(&handle) {
        return true;
    }
    is_blip_on_remote_copy(backend, gt, slab, has_copies, handle)
}

/// Production [`LockEngine`] backed by [`MissionLock<LiveGameBackend>`].
pub struct LiveLockEngine {
    lock: Option<SendMissionLock<LiveGameBackend>>,
    resolver: Option<LiveGameBackend>,
    bound_base: u64,
    activities_disabled: u32,
}

impl LiveLockEngine {
    pub fn new() -> Self {
        Self {
            lock: None,
            resolver: None,
            bound_base: 0,
            activities_disabled: 0,
        }
    }

    fn ensure_initialized(&mut self, title_base: u64, rvas: &RvaTable) -> bool {
        if title_base < USER_MIN_ADDR as u64 {
            return false;
        }
        if self.lock.is_none() {
            let lock = MissionLock::new(title_base, rvas, live_lock_config());
            let resolver = LiveGameBackend::new(title_base, rvas);
            self.lock = Some(SendMissionLock(lock));
            self.resolver = Some(resolver);
            self.bound_base = title_base;
        } else if self.bound_base != title_base {
            if let Some(ref mut lock) = self.lock {
                lock.0.update_rvas(title_base, rvas);
            }
            if let Some(ref mut resolver) = self.resolver {
                resolver.update_rvas(title_base, rvas);
            }
            self.bound_base = title_base;
        }
        true
    }
}

impl Default for LiveLockEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl LockEngine for LiveLockEngine {
    fn can_join(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> Result<(), &'static str> {
        let Some(gt) = gt else {
            return Ok(());
        };
        if !self.ensure_initialized(title_base, rvas) {
            return Ok(());
        }
        match self.lock.as_ref() {
            Some(lock) => lock.0.can_join(gt),
            None => Ok(()),
        }
    }

    fn detect_mission(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
    ) -> MissionCheckReport {
        let Some(gt) = gt else {
            return MissionCheckReport::default();
        };
        if !self.ensure_initialized(title_base, rvas) {
            return MissionCheckReport::default();
        }
        let Some(lock) = self.lock.as_ref() else {
            return MissionCheckReport::default();
        };
        let old_result = lock.0.can_join(gt);
        let backend = lock.0.backend();
        let on_mission_flag = backend.read_on_mission_flag();
        let mission_flow_flag =
            read_optional_flag_rva(title_base, rvas, RVA_KEY_MISSION_FLOW_ACTIVE_FLAG);
        let active_mission_hash = backend.get_active_mission_hash(gt);
        let activity_bits = backend.read_activity_type_bits(gt);
        let player_activity_flags = backend.read_player_activity_flags();
        let new_signal = MissionCheckReport::evaluate_new_signal(on_mission_flag, mission_flow_flag);
        MissionCheckReport {
            old_result,
            new_signal,
            on_mission_flag,
            mission_flow_flag,
            active_mission_hash,
            activity_bits,
            player_activity_flags,
        }
    }

    fn enter(
        &mut self,
        gt: Option<&GameThread>,
        title_base: u64,
        rvas: &RvaTable,
        now: Instant,
    ) -> EnterReport {
        let Some(gt) = gt else {
            return EnterReport::default();
        };
        if !self.ensure_initialized(title_base, rvas) {
            return EnterReport::default();
        }
        let (Some(lock), Some(resolver)) = (self.lock.as_mut(), self.resolver.as_mut()) else {
            return EnterReport::default();
        };

        let autosave_before = lock.0.backend().read_autosave_blocked();
        let (has_copies, marker_blips) = world::with_world(|w| {
            (
                !w.player_copies.is_empty() || !w.vehicle_copies.is_empty(),
                w.marker_blips.clone(),
            )
        });
        let slab = if has_copies {
            resolver.revalidate_blip_slab()
        } else {
            None
        };

        lock.0.enter_with_exempt(gt, now, |handle| {
            is_blip_exempt(resolver, gt, slab, has_copies, &marker_blips, handle)
        });

        let saved_activity_bits = lock.0.saved_activity_type_bits();
        let blocked_mask =
            lock.0.config().blocked_activity_type_mask & ACTIVITY_TYPE_TOGGLEABLE_MASK;
        let activities_disabled =
            saved_activity_bits.map_or(0, |bits| (bits & blocked_mask).count_ones());
        self.activities_disabled = activities_disabled;

        let autosave_after = lock.0.backend().read_autosave_blocked();
        EnterReport {
            counters: lock.0.counters(),
            activities_disabled,
            saved_activity_bits,
            autosave_before,
            autosave_after,
        }
    }

    fn dump_blips(&mut self, gt: Option<&GameThread>) -> Vec<BlipInfo> {
        let (Some(gt), Some(lock), Some(resolver)) = (gt, self.lock.as_mut(), self.resolver.as_mut())
        else {
            return Vec::new();
        };
        let (has_copies, marker_blips) = world::with_world(|w| {
            (
                !w.player_copies.is_empty() || !w.vehicle_copies.is_empty(),
                w.marker_blips.clone(),
            )
        });
        let slab = if has_copies {
            resolver.revalidate_blip_slab()
        } else {
            None
        };
        lock.0.dump_blips_with_exempt(gt, |handle| {
            is_blip_exempt(resolver, gt, slab, has_copies, &marker_blips, handle)
        })
    }

    fn tick(&mut self, gt: Option<&GameThread>, now: Instant, budget: &mut FrameBudget) {
        let (Some(gt), Some(lock), Some(resolver)) = (gt, self.lock.as_mut(), self.resolver.as_mut())
        else {
            return;
        };
        let (has_copies, marker_blips) = world::with_world(|w| {
            (
                !w.player_copies.is_empty() || !w.vehicle_copies.is_empty(),
                w.marker_blips.clone(),
            )
        });
        let slab = if has_copies {
            resolver.revalidate_blip_slab()
        } else {
            None
        };
        lock.0.tick_with_exempt(gt, now, budget, |handle| {
            is_blip_exempt(resolver, gt, slab, has_copies, &marker_blips, handle)
        });
    }

    fn leave(&mut self, gt: Option<&GameThread>) -> LeaveReport {
        let (Some(gt), Some(lock)) = (gt, self.lock.as_mut()) else {
            return LeaveReport::default();
        };
        let autosave_before = lock.0.backend().read_autosave_blocked();
        let before = lock.0.counters();

        lock.0.leave(gt);

        let autosave_after = lock.0.backend().read_autosave_blocked();
        let after = lock.0.counters();
        let restored_now = after.restored.saturating_sub(before.restored);
        let activities_restored = std::mem::take(&mut self.activities_disabled);
        LeaveReport {
            counters: after,
            restored_now,
            activities_restored,
            autosave_before,
            autosave_after,
        }
    }

    fn blip_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
        self.lock
            .as_ref()
            .and_then(|l| l.0.backend().last_blip_slab_discovery())
    }
}

/// Mission lock settings from `mp.ini` `[mission_lock]` (see [`parse_mission_lock_ini`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MissionLockIni {
    /// Activity types switched off via `_SET_ACTIVITY_TYPE_ENABLED` (bitmask, masked with
    /// `0x1EFC`). Default `0`: at Gate 2 the default `0x1EFC` (which disabled types 4 and 7)
    /// also killed the map, the phone and the wanted-level HUD. Which type is "missions" is
    /// still to be found (S3 Test T3), one bit at a time.
    pub block_activity_types: u32,
    /// `_SET_SUPPRESS_AMBIENT_EVENTS` while in MP. Default `true`.
    pub suppress_ambient_events: bool,
    /// Refuse starting/joining MP when the new mid-mission signal reports an active story
    /// mission. `None` when omitted from `mp.ini` (falls back to `GOTTWOAPPLES_MP_REFUSE_MID_MISSION`
    /// env var, then `false`).
    pub refuse_mid_mission: Option<bool>,
}

impl Default for MissionLockIni {
    fn default() -> Self {
        Self {
            block_activity_types: 0,
            suppress_ambient_events: true,
            refuse_mid_mission: None,
        }
    }
}

/// Resolves the effective `refuse_mid_mission` setting using strict precedence:
/// explicit test/builder override > `mp.ini` `[mission_lock] refuse_mid_mission` >
/// `GOTTWOAPPLES_MP_REFUSE_MID_MISSION` env var > default `false`.
pub fn resolve_refuse_mid_mission(
    override_val: Option<bool>,
    ini_val: Option<bool>,
    env_val: Option<&str>,
) -> bool {
    if let Some(b) = override_val {
        return b;
    }
    if let Some(b) = ini_val {
        return b;
    }
    if let Some(raw) = env_val
        && let Some(b) = parse_bool(raw)
    {
        return b;
    }
    false
}

/// Parses `[mission_lock]` settings (`block_activity_types`, `suppress_ambient_events`,
/// `refuse_mid_mission`) from `mp.ini` text.
pub fn parse_mission_lock_ini(ini_text: &str) -> MissionLockIni {
    let mut out = MissionLockIni::default();
    let mut in_section = false;
    for raw_line in ini_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line[1..line.len() - 1].trim().eq_ignore_ascii_case("mission_lock");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), strip_inline_comment(v).trim());
        if k.eq_ignore_ascii_case("block_activity_types") {
            let parsed = match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => v.parse::<u32>().ok(),
            };
            if let Some(m) = parsed {
                out.block_activity_types = m & ACTIVITY_TYPE_TOGGLEABLE_MASK;
            }
        } else if k.eq_ignore_ascii_case("suppress_ambient_events")
            && let Some(b) = parse_bool(v)
        {
            out.suppress_ambient_events = b;
        } else if k.eq_ignore_ascii_case("refuse_mid_mission")
            && let Some(b) = parse_bool(v)
        {
            out.refuse_mid_mission = Some(b);
        }
    }
    out
}

/// Live override for `[mission_lock] suppress_ambient_events` flipped by the R0.6 research probe
/// toggle key (`0` = unset / use `mp.ini`, `1` = force `false`, `2` = force `true`).
static LIVE_SUPPRESS_AMBIENT_OVERRIDE: AtomicU8 = AtomicU8::new(0);

/// Sets or clears the live `suppress_ambient_events` override used by `live_lock_config()`.
#[inline]
pub fn set_live_suppress_ambient_override(val: Option<bool>) {
    let encoded = match val {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    LIVE_SUPPRESS_AMBIENT_OVERRIDE.store(encoded, Ordering::Release);
}

/// Reads the live `suppress_ambient_events` override, if set.
#[inline]
pub fn live_suppress_ambient_override() -> Option<bool> {
    match LIVE_SUPPRESS_AMBIENT_OVERRIDE.load(Ordering::Acquire) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// Live [`MissionLockConfig`]: defaults plus `mp.ini` `[mission_lock]` overrides.
fn live_lock_config() -> MissionLockConfig {
    let hmod = DLL_HMODULE.load(Ordering::Acquire);
    let ini = MpPaths::resolve_from_hmodule(hmod)
        .and_then(|p| std::fs::read_to_string(&p.ini_path).ok())
        .map(|t| parse_mission_lock_ini(&t))
        .unwrap_or_default();
    MissionLockConfig {
        blocked_activity_type_mask: ini.block_activity_types,
        suppress_ambient_events: live_suppress_ambient_override()
            .unwrap_or(ini.suppress_ambient_events),
        ..MissionLockConfig::default()
    }
}

/// Parses `[debug] dump_blips = true|false` from `mp.ini` text.
///
/// Only keys inside a `[debug]` section are recognized. Inline `;` / `#` comments preceded by
/// whitespace (matching `crate::config`) are stripped.
pub fn parse_debug_dump_blips(ini_text: &str) -> bool {
    let mut in_debug = false;
    let mut result = false;

    for raw_line in ini_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = line[1..line.len() - 1].trim();
            in_debug = section.eq_ignore_ascii_case("debug");
            continue;
        }
        if !in_debug {
            continue;
        }
        let Some((raw_k, raw_v)) = line.split_once('=') else {
            continue;
        };
        if !raw_k.trim().eq_ignore_ascii_case("dump_blips") {
            continue;
        }
        let val = strip_inline_comment(raw_v).trim();
        if let Some(b) = parse_bool(val) {
            result = b;
        }
    }

    result
}

fn strip_inline_comment(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if (b == b';' || b == b'#') && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &raw[..i];
        }
    }
    raw
}

fn fmt_opt_u8(v: Option<u8>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |b| b.to_string())
}

fn fmt_opt_hex(v: Option<u32>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |bits| format!("0x{bits:08X}"))
}

/// Built-in `mission_lock` [`SyncModule`].
pub struct MissionLockModule {
    engine: Box<dyn LockEngine>,
    phase: LockPhase,
    game_thread_id: Option<ThreadId>,
    logger: Option<LogHandle>,
    notice: Option<(String, Instant)>,
    notice_duration: Duration,
    dump_blips_override: Option<bool>,
    ini_path_override: Option<PathBuf>,
    dump_blips_on_enter: bool,
    blip_slab_logged: bool,
    /// Explicit override for `refuse_mid_mission` (used by unit tests). When `None`, resolved on
    /// session start from `mp.ini` `[mission_lock] refuse_mid_mission` or
    /// `GOTTWOAPPLES_MP_REFUSE_MID_MISSION` (default `false`).
    refuse_mid_mission_override: Option<bool>,
    /// Effective `refuse_mid_mission` value for the current session attempt. OFF by default until
    /// the new signal is verified in game; refusal is gated strictly on `MissionCheckReport::new_signal`.
    refuse_mid_mission_active: bool,
}

impl MissionLockModule {
    /// Creates a production [`MissionLockModule`] backed by [`LiveLockEngine`].
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self::with_engine(Box::new(LiveLockEngine::new()), logger)
    }

    /// Creates a [`MissionLockModule`] with a custom [`LockEngine`] (used by headless tests).
    pub fn with_engine(engine: Box<dyn LockEngine>, logger: Option<LogHandle>) -> Self {
        Self {
            engine,
            phase: LockPhase::Idle,
            game_thread_id: None,
            logger,
            notice: None,
            notice_duration: MISSION_LOCK_NOTICE_DURATION,
            refuse_mid_mission_override: None,
            refuse_mid_mission_active: false,
            dump_blips_override: None,
            ini_path_override: None,
            dump_blips_on_enter: false,
            blip_slab_logged: false,
        }
    }

    /// Directly forces mid-mission refusal on or off without reading disk/env (handy for tests).
    pub fn with_refuse_mid_mission(mut self, refuse: bool) -> Self {
        self.refuse_mid_mission_override = Some(refuse);
        self.refuse_mid_mission_active = refuse;
        self
    }

    /// Overrides the HUD notice duration (handy for deterministic unit tests).
    pub fn with_notice_duration(mut self, duration: Duration) -> Self {
        self.notice_duration = duration;
        self
    }

    /// Overrides the `mp.ini` path queried for `[debug] dump_blips = true` (handy for unit tests).
    pub fn with_ini_path(mut self, path: PathBuf) -> Self {
        self.ini_path_override = Some(path);
        self
    }

    /// Directly forces `[debug] dump_blips` on or off without reading disk (handy for unit tests).
    pub fn with_dump_blips(mut self, enabled: bool) -> Self {
        self.dump_blips_override = Some(enabled);
        self
    }

    /// Returns the current lifecycle phase.
    #[inline]
    pub const fn phase(&self) -> LockPhase {
        self.phase
    }

    #[inline]
    fn can_run_game_ops(&self, ctx: &TickCtx<'_>) -> bool {
        self.engine.allows_headless() || (ctx.game.is_some() && ctx.title_base >= USER_MIN_ADDR as u64)
    }

    #[inline]
    fn is_on_game_thread(&self) -> bool {
        self.game_thread_id == Some(std::thread::current().id())
    }

    fn resolve_ini_path(&self) -> Option<PathBuf> {
        if let Some(ref p) = self.ini_path_override {
            return Some(p.clone());
        }
        let hmod = DLL_HMODULE.load(Ordering::Acquire);
        MpPaths::resolve_from_hmodule(hmod).map(|paths| paths.ini_path)
    }

    fn resolve_dump_blips_setting(&self) -> bool {
        if let Some(override_val) = self.dump_blips_override {
            return override_val;
        }
        let Some(ini_path) = self.resolve_ini_path() else {
            return false;
        };
        std::fs::read_to_string(&ini_path)
            .map(|text| parse_debug_dump_blips(&text))
            .unwrap_or(false)
    }

    fn resolve_refuse_mid_mission_setting(&self) -> bool {
        if let Some(override_val) = self.refuse_mid_mission_override {
            return override_val;
        }
        let ini_val = self
            .resolve_ini_path()
            .and_then(|p| std::fs::read_to_string(&p).ok())
            .and_then(|text| parse_mission_lock_ini(&text).refuse_mid_mission);
        let env_val = std::env::var(ENV_REFUSE_MID_MISSION).ok();
        resolve_refuse_mid_mission(None, ini_val, env_val.as_deref())
    }

    fn log_info(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = self.logger.as_ref().or(ctx_logger) {
            log.info(msg);
        }
    }

    fn log_important(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = self.logger.as_ref().or(ctx_logger) {
            log.important(msg);
        }
    }

    fn log_warn(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = self.logger.as_ref().or(ctx_logger) {
            log.warn(msg);
        }
    }

    fn maybe_log_blip_slab_discovery(&mut self, ctx_logger: Option<&LogHandle>) {
        if self.blip_slab_logged {
            return;
        }
        let Some(diag) = self.engine.blip_slab_discovery() else {
            return;
        };
        self.blip_slab_logged = true;
        let msg = format!("[mission_lock] blip_pool slab: {diag}");
        if diag.is_ok() {
            self.log_info(ctx_logger, msg);
        } else {
            self.log_warn(ctx_logger, msg);
        }
    }

    fn log_enter(&self, ctx_logger: Option<&LogHandle>, report: &EnterReport) {
        self.log_important(
            ctx_logger,
            format!(
                "[mission_lock] entered: hidden={} (tracked={}, skipped={}, already_hidden={}), activities_disabled={} (saved_bits={}), autosave={}->{}",
                report.counters.hidden,
                report.counters.currently_hidden,
                report.counters.skipped,
                report.counters.skipped_already_hidden,
                report.activities_disabled,
                fmt_opt_hex(report.saved_activity_bits),
                fmt_opt_u8(report.autosave_before),
                fmt_opt_u8(report.autosave_after),
            ),
        );
    }

    fn log_leave(&self, ctx_logger: Option<&LogHandle>, reason: &str, report: &LeaveReport) {
        self.log_important(
            ctx_logger,
            format!(
                "[mission_lock] left ({reason}): restored={} (total_restored={}, hidden={}, pruned={}), activities_restored={}, autosave={}->{}",
                report.restored_now,
                report.counters.restored,
                report.counters.hidden,
                report.counters.pruned,
                report.activities_restored,
                fmt_opt_u8(report.autosave_before),
                fmt_opt_u8(report.autosave_after),
            ),
        );
    }

    fn perform_enter(&mut self, ctx: &mut TickCtx<'_>) {
        let check = self
            .engine
            .detect_mission(ctx.game, ctx.title_base, ctx.rvas);
        let refuse_enabled = self.refuse_mid_mission_active;
        let line = check.format_log_line(refuse_enabled);
        if check.new_signal() {
            self.log_warn(ctx.logger, line);
        } else {
            self.log_important(ctx.logger, line);
        }

        if check.should_refuse(refuse_enabled) {
            let queued = ctx.outbound.send_leave();
            self.notice = Some((
                MID_MISSION_REFUSAL_NOTICE.to_owned(),
                ctx.now + self.notice_duration,
            ));
            self.phase = LockPhase::RefusedMidMission;
            self.log_warn(
                ctx.logger,
                format!(
                    "[mission_lock] refusing MP session (new signal mid-mission; on_mission_flag={}, flow_flag={}, active_hash=0x{:08X}); leave_queued={queued}",
                    fmt_opt_u8(check.on_mission_flag),
                    fmt_opt_u8(check.mission_flow_flag),
                    check.active_mission_hash,
                ),
            );
            return;
        }

        let report = self
            .engine
            .enter(ctx.game, ctx.title_base, ctx.rvas, ctx.now);
        self.phase = LockPhase::Active;
        self.maybe_log_blip_slab_discovery(ctx.logger);
        self.log_enter(ctx.logger, &report);

        if self.dump_blips_on_enter {
            self.dump_blips_on_enter = false;
            let blips = self.engine.dump_blips(ctx.game);
            self.log_important(
                ctx.logger,
                format!(
                    "[mission_lock] dump_blips (S3 T1): {} live blips",
                    blips.len()
                ),
            );
            for blip in &blips {
                self.log_info(
                    ctx.logger,
                    format!("[mission_lock] blip {}", blip.format_log_line()),
                );
            }
        }
    }
}

impl SyncModule for MissionLockModule {
    fn name(&self) -> &'static str {
        "mission_lock"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, _info: &SessionStartInfo) {
        // Clear any expired/stale refusal notice when starting a fresh session attempt.
        self.notice = None;
        self.blip_slab_logged = false;
        self.dump_blips_on_enter = self.resolve_dump_blips_setting();
        self.refuse_mid_mission_active = self.resolve_refuse_mid_mission_setting();
        self.phase = match self.phase {
            LockPhase::Active => LockPhase::Active,
            LockPhase::LeavePending { .. } => LockPhase::LeavePending {
                reenter_after_leave: true,
            },
            LockPhase::Idle | LockPhase::EnterPending | LockPhase::RefusedMidMission => {
                LockPhase::EnterPending
            }
        };
    }

    fn on_session_end(&mut self, reason: &str) {
        self.dump_blips_on_enter = false;
        match self.phase {
            LockPhase::Idle => {}
            LockPhase::EnterPending => {
                self.phase = LockPhase::Idle;
                self.log_info(
                    None,
                    format!("[mission_lock] session ended ({reason}) before enter ran; no-op"),
                );
            }
            LockPhase::RefusedMidMission => {
                // Keep the refusal HUD notice visible until its expiry timestamp so the player
                // sees why the session was left.
                self.phase = LockPhase::Idle;
                self.log_info(
                    None,
                    format!("[mission_lock] session ended ({reason}) after mid-mission refusal"),
                );
            }
            LockPhase::Active | LockPhase::LeavePending { .. } => {
                if self.is_on_game_thread() {
                    let report = if self.engine.allows_headless() {
                        self.engine.leave(None)
                    } else {
                        // SAFETY: `self.game_thread_id` was recorded inside `on_tick` while
                        // holding `ctx.game: Some(&GameThread)`. `SessionDriver` invokes
                        // `on_session_end` synchronously from `GameTickContext::on_main_tick` on
                        // that same game simulation thread.
                        let gt = unsafe { GameThread::assert_current_thread() };
                        self.engine.leave(Some(&gt))
                    };
                    self.phase = LockPhase::Idle;
                    self.log_leave(None, reason, &report);
                } else {
                    self.phase = LockPhase::LeavePending {
                        reenter_after_leave: false,
                    };
                    self.log_info(
                        None,
                        format!(
                            "[mission_lock] on_session_end ({reason}) called off game thread; deferring leave to next game tick"
                        ),
                    );
                }
            }
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if let Some((_, expires_at)) = &self.notice
            && ctx.now >= *expires_at
        {
            self.notice = None;
        }

        if !self.can_run_game_ops(ctx) {
            return;
        }

        self.game_thread_id = Some(std::thread::current().id());
        crate::profiler::publish_title_base(ctx.title_base);

        if let LockPhase::LeavePending {
            reenter_after_leave,
        } = self.phase
        {
            let report = self.engine.leave(ctx.game);
            self.log_leave(ctx.logger, "deferred", &report);
            if reenter_after_leave {
                self.phase = LockPhase::EnterPending;
            } else {
                self.phase = LockPhase::Idle;
                return;
            }
        }

        match self.phase {
            LockPhase::EnterPending => {
                self.perform_enter(ctx);
            }
            LockPhase::Active => {
                self.engine.tick(ctx.game, ctx.now, ctx.budget);
                self.maybe_log_blip_slab_discovery(ctx.logger);
            }
            LockPhase::Idle | LockPhase::RefusedMidMission | LockPhase::LeavePending { .. } => {}
        }
    }

    fn hud_notice(&self, now: Instant) -> Option<&str> {
        self.notice
            .as_ref()
            .and_then(|(text, expires_at)| (now < *expires_at).then_some(text.as_str()))
    }
}

impl Drop for MissionLockModule {
    fn drop(&mut self) {
        if matches!(
            self.phase,
            LockPhase::Active | LockPhase::LeavePending { .. }
        ) {
            // Never call `MissionLock::leave` off the game thread: on process exit the game's
            // memory dies with the process, and LarpCity never `FreeLibrary`'s mods.
            self.log_info(
                None,
                "[mission_lock] dropped while lock active/leave-pending without another game tick (unload/exit); skipping game-thread restore",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{NetQueues, OutboundEvent};
    use crate::profiler::MpProfiler;
    use crate::session::SessionSnapshot;
    use crate::sync::{SyncRegistry, modules};
    use gottwoapples_game::missions::{
        BlipDecision, BlipHideReason, CBLIP_MIN_ELEM_SIZE, ERR_MISSION_ACTIVE, OFF_CBLIP_HANDLE,
        OFF_CBLIP_PENDING_DELETE, ScriptInstanceSlot, encode_blip_handle, pack_blip_gen,
    };
    use gottwoapples_game::pools::FxBuildHasher;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tempfile::tempdir;

    fn sample_start_info() -> SessionStartInfo {
        SessionStartInfo {
            local_player_id: 1,
            local_player_name: "Tide".into(),
            server_name: "Vice Lobby".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            negotiated_caps: gottwoapples_mp_proto::caps::ALL_V3,
            is_hosting: true,
        }
    }

    fn make_tick_ctx<'a>(
        rvas: &'a RvaTable,
        budget: &'a mut FrameBudget,
        outbound: &'a crate::net::OutboundSender,
        session: &'a SessionSnapshot,
        now: Instant,
        logger: Option<&'a LogHandle>,
    ) -> TickCtx<'a> {
        TickCtx {
            game: None,
            title_base: 0,
            rvas,
            budget,
            outbound,
            session,
            now,
            dt_secs: 0.016,
            logger,
        }
    }

    #[derive(Default, Clone, Debug)]
    struct FakeStats {
        can_join_calls: usize,
        detect_calls: usize,
        enter_calls: usize,
        tick_calls: usize,
        leave_calls: usize,
        dump_calls: usize,
    }

    struct FakeEngine {
        report: MissionCheckReport,
        stats: Arc<Mutex<FakeStats>>,
        dump_items: Vec<BlipInfo>,
        blip_slab_diag: Arc<Mutex<Option<PoolSlabDiscovery>>>,
    }

    impl FakeEngine {
        fn new(can_join_res: Result<(), &'static str>) -> (Self, Arc<Mutex<FakeStats>>) {
            Self::with_report(MissionCheckReport {
                old_result: can_join_res,
                new_signal: false,
                on_mission_flag: Some(0),
                mission_flow_flag: None,
                active_mission_hash: if can_join_res.is_err() { 0x1234_5678 } else { 0 },
                activity_bits: Some(0x0000_0090),
                player_activity_flags: Some(0),
            })
        }

        fn with_report(report: MissionCheckReport) -> (Self, Arc<Mutex<FakeStats>>) {
            let stats = Arc::new(Mutex::new(FakeStats::default()));
            (
                Self {
                    report,
                    stats: Arc::clone(&stats),
                    dump_items: Vec::new(),
                    blip_slab_diag: Arc::new(Mutex::new(None)),
                },
                stats,
            )
        }

        fn with_dump_items(mut self, items: Vec<BlipInfo>) -> Self {
            self.dump_items = items;
            self
        }

        fn with_blip_slab_diag(
            mut self,
            diag: Arc<Mutex<Option<PoolSlabDiscovery>>>,
        ) -> Self {
            self.blip_slab_diag = diag;
            self
        }
    }

    impl LockEngine for FakeEngine {
        fn allows_headless(&self) -> bool {
            true
        }

        fn can_join(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
        ) -> Result<(), &'static str> {
            self.stats.lock().unwrap().can_join_calls += 1;
            self.report.old_result
        }

        fn detect_mission(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
        ) -> MissionCheckReport {
            let mut s = self.stats.lock().unwrap();
            s.can_join_calls += 1;
            s.detect_calls += 1;
            self.report
        }

        fn enter(
            &mut self,
            _gt: Option<&GameThread>,
            _title_base: u64,
            _rvas: &RvaTable,
            _now: Instant,
        ) -> EnterReport {
            self.stats.lock().unwrap().enter_calls += 1;
            EnterReport {
                counters: MissionLockCounters {
                    hidden: 12,
                    currently_hidden: 12,
                    skipped: 3,
                    skipped_already_hidden: 1,
                    ..MissionLockCounters::default()
                },
                activities_disabled: 10,
                saved_activity_bits: Some(0x1EFC),
                autosave_before: Some(0),
                autosave_after: Some(1),
            }
        }

        fn dump_blips(&mut self, _gt: Option<&GameThread>) -> Vec<BlipInfo> {
            self.stats.lock().unwrap().dump_calls += 1;
            self.dump_items.clone()
        }

        fn tick(&mut self, _gt: Option<&GameThread>, _now: Instant, _budget: &mut FrameBudget) {
            self.stats.lock().unwrap().tick_calls += 1;
        }

        fn leave(&mut self, _gt: Option<&GameThread>) -> LeaveReport {
            self.stats.lock().unwrap().leave_calls += 1;
            LeaveReport {
                counters: MissionLockCounters {
                    hidden: 12,
                    restored: 12,
                    currently_hidden: 0,
                    ..MissionLockCounters::default()
                },
                restored_now: 12,
                activities_restored: 10,
                autosave_before: Some(1),
                autosave_after: Some(0),
            }
        }

        fn blip_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
            *self.blip_slab_diag.lock().unwrap()
        }
    }

    #[test]
    fn headless_live_lifecycle_defers_enter_until_game_tick_and_handles_noop_leaves() {
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let now = Instant::now();

        let mut m = MissionLockModule::new(None).with_dump_blips(false);
        assert_eq!(m.phase(), LockPhase::Idle);

        // Leave without enter is a safe no-op.
        m.on_session_end("never entered");
        assert_eq!(m.phase(), LockPhase::Idle);

        // Double leave without enter is also safe.
        m.on_session_end("second leave");
        assert_eq!(m.phase(), LockPhase::Idle);

        // Session start marks enter pending until a real game tick (`game: Some(&GameThread)`).
        m.on_session_start(&sample_start_info());
        assert_eq!(m.phase(), LockPhase::EnterPending);

        // Tick with `game: None` keeps enter pending and never emits Leave.
        let mut budget = FrameBudget::start_frame();
        let mut ctx = make_tick_ctx(&rvas, &mut budget, &outbound, &snap, now, None);
        m.on_tick(&mut ctx);
        assert_eq!(m.phase(), LockPhase::EnterPending);
        assert_eq!(queues.outbound_events.len(), 0);

        // Session ending before enter ran cancels back to Idle cleanly.
        m.on_session_end("disconnected before game tick");
        assert_eq!(m.phase(), LockPhase::Idle);

        // Double leave after cancelled enter is safe.
        m.on_session_end("extra leave");
        assert_eq!(m.phase(), LockPhase::Idle);
    }

    #[test]
    fn mission_lock_ini_defaults_to_no_activity_blocking() {
        assert_eq!(parse_mission_lock_ini(""), MissionLockIni::default());
        assert_eq!(MissionLockIni::default().block_activity_types, 0);
        let ini = "[mission_lock]\nblock_activity_types = 0x90 ; types 4 and 7\nsuppress_ambient_events = false\n";
        let got = parse_mission_lock_ini(ini);
        assert_eq!(got.block_activity_types, 0x90);
        assert!(!got.suppress_ambient_events);
        assert_eq!(parse_mission_lock_ini("[mission_lock]\nblock_activity_types = 3\n").block_activity_types, 0);
        assert_eq!(parse_mission_lock_ini("[other]\nblock_activity_types = 0x90\n").block_activity_types, 0);
    }

    #[test]
    fn unverified_mid_mission_check_is_logged_but_does_not_refuse_by_default() {
        let (engine, stats) = FakeEngine::new(Err(ERR_MISSION_ACTIVE));
        let mut m = MissionLockModule::with_engine(Box::new(engine), None).with_dump_blips(false);
        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        m.on_session_start(&sample_start_info());
        let mut budget = FrameBudget::start_frame();
        let mut ctx = make_tick_ctx(&rvas, &mut budget, &outbound, &snap, Instant::now(), None);
        m.on_tick(&mut ctx);
        assert_eq!(m.phase(), LockPhase::Active, "session must not be refused");
        assert_eq!(stats.lock().unwrap().enter_calls, 1);
        let mut drained = Vec::new();
        queues.outbound_events.drain_into(&mut drained, 16);
        assert!(drained.is_empty(), "no Leave may be queued");
    }

    #[test]
    fn mid_mission_refusal_sends_leave_and_shows_hud_notice() {
        let (engine, stats) = FakeEngine::with_report(MissionCheckReport {
            old_result: Err(ERR_MISSION_ACTIVE),
            new_signal: true,
            on_mission_flag: Some(1),
            mission_flow_flag: None,
            active_mission_hash: 0xABCD_1234,
            activity_bits: Some(0x0000_0000),
            player_activity_flags: Some(0),
        });
        let mut m = MissionLockModule::with_engine(Box::new(engine), None)
            .with_notice_duration(Duration::from_secs(6))
            .with_dump_blips(false)
            .with_refuse_mid_mission(true);

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let t0 = Instant::now();

        m.on_session_start(&sample_start_info());
        assert_eq!(m.phase(), LockPhase::EnterPending);

        let mut budget = FrameBudget::start_frame();
        let mut ctx = make_tick_ctx(&rvas, &mut budget, &outbound, &snap, t0, None);
        m.on_tick(&mut ctx);

        assert_eq!(m.phase(), LockPhase::RefusedMidMission);
        assert_eq!(
            m.hud_notice(t0 + Duration::from_secs(1)),
            Some(MID_MISSION_REFUSAL_NOTICE)
        );
        {
            let s = stats.lock().unwrap();
            assert_eq!(s.can_join_calls, 1);
            assert_eq!(s.enter_calls, 0);
            assert_eq!(s.leave_calls, 0);
        }

        // Verify `OutboundEvent::Leave` was queued exactly once.
        let mut drained = Vec::new();
        queues.outbound_events.drain_into(&mut drained, 8);
        assert_eq!(drained.len(), 1);
        assert!(matches!(drained[0], OutboundEvent::Leave));

        // Additional ticks while RefusedMidMission do not spam Leave or call enter/tick.
        let mut budget2 = FrameBudget::start_frame();
        let mut ctx2 = make_tick_ctx(
            &rvas,
            &mut budget2,
            &outbound,
            &snap,
            t0 + Duration::from_millis(16),
            None,
        );
        m.on_tick(&mut ctx2);
        assert_eq!(queues.outbound_events.len(), 0);
        assert_eq!(stats.lock().unwrap().enter_calls, 0);

        // When session ends from the refusal Leave, `leave()` is NOT called (never entered),
        // and the HUD notice stays visible until its duration expires.
        m.on_session_end("Left the session");
        assert_eq!(m.phase(), LockPhase::Idle);
        assert_eq!(stats.lock().unwrap().leave_calls, 0);
        assert_eq!(
            m.hud_notice(t0 + Duration::from_secs(2)),
            Some(MID_MISSION_REFUSAL_NOTICE)
        );
        assert_eq!(m.hud_notice(t0 + Duration::from_secs(7)), None);
    }

    #[test]
    fn full_enter_tick_leave_logs_counters_and_double_leave_is_idempotent() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp.log");
        let prof_path = dir.path().join("profile.log");
        let log = LogHandle::start(log_path.clone(), prof_path);

        let (engine, stats) = FakeEngine::new(Ok(()));
        let mut m =
            MissionLockModule::with_engine(Box::new(engine), Some(log.clone())).with_dump_blips(false);

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let t0 = Instant::now();

        m.on_session_start(&sample_start_info());
        assert_eq!(m.phase(), LockPhase::EnterPending);

        // First tick enters.
        let mut budget = FrameBudget::start_frame();
        let mut ctx = make_tick_ctx(&rvas, &mut budget, &outbound, &snap, t0, Some(&log));
        m.on_tick(&mut ctx);
        assert_eq!(m.phase(), LockPhase::Active);
        assert_eq!(queues.outbound_events.len(), 0);

        // Second tick drives `tick`, not `enter`.
        let mut budget2 = FrameBudget::start_frame();
        let mut ctx2 = make_tick_ctx(
            &rvas,
            &mut budget2,
            &outbound,
            &snap,
            t0 + Duration::from_millis(16),
            Some(&log),
        );
        m.on_tick(&mut ctx2);
        {
            let s = stats.lock().unwrap();
            assert_eq!(s.can_join_calls, 1);
            assert_eq!(s.enter_calls, 1);
            assert_eq!(s.tick_calls, 1);
            assert_eq!(s.leave_calls, 0);
        }

        // Same-thread `on_session_end` runs `leave` immediately.
        m.on_session_end("Left session");
        assert_eq!(m.phase(), LockPhase::Idle);
        assert_eq!(stats.lock().unwrap().leave_calls, 1);

        // Second `on_session_end` is a safe no-op.
        m.on_session_end("duplicate end");
        assert_eq!(m.phase(), LockPhase::Idle);
        assert_eq!(stats.lock().unwrap().leave_calls, 1);

        log.shutdown();
        let logged = std::fs::read_to_string(&log_path).expect("read log");
        assert!(logged.contains("[mission_lock] entered: hidden=12"), "{logged}");
        assert!(logged.contains("activities_disabled=10"), "{logged}");
        assert!(logged.contains("autosave=0->1"), "{logged}");
        assert!(
            logged.contains("[mission_lock] left (Left session): restored=12"),
            "{logged}"
        );
        assert!(logged.contains("activities_restored=10"), "{logged}");
        assert!(logged.contains("autosave=1->0"), "{logged}");
    }

    #[test]
    fn off_thread_session_end_defers_leave_and_drop_skips_off_thread_restore() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp.log");
        let prof_path = dir.path().join("profile.log");
        let log = LogHandle::start(log_path.clone(), prof_path);

        let (engine, stats) = FakeEngine::new(Ok(()));
        let mut m =
            MissionLockModule::with_engine(Box::new(engine), Some(log.clone())).with_dump_blips(false);

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let t0 = Instant::now();

        m.on_session_start(&sample_start_info());
        let mut budget = FrameBudget::start_frame();
        let mut ctx = make_tick_ctx(&rvas, &mut budget, &outbound, &snap, t0, Some(&log));
        m.on_tick(&mut ctx);
        assert_eq!(m.phase(), LockPhase::Active);

        // Move module to another thread and call `on_session_end`: must defer, NOT call leave.
        let m = std::thread::spawn(move || {
            m.on_session_end("Driver stopped");
            assert_eq!(
                m.phase(),
                LockPhase::LeavePending {
                    reenter_after_leave: false
                }
            );
            // Double off-thread leave stays deferred without calling leave.
            m.on_session_end("Driver stopped again");
            m
        })
        .join()
        .expect("join thread");
        assert_eq!(stats.lock().unwrap().leave_calls, 0);

        // Dropping while LeavePending skips off-thread restore and logs one line.
        drop(m);
        assert_eq!(stats.lock().unwrap().leave_calls, 0);

        log.shutdown();
        let logged = std::fs::read_to_string(&log_path).expect("read log");
        assert!(logged.contains("deferring leave to next game tick"), "{logged}");
        assert!(logged.contains("skipping game-thread restore"), "{logged}");
    }

    #[test]
    fn deferred_leave_executes_on_next_game_tick_and_supports_reenter() {
        let (engine, stats) = FakeEngine::new(Ok(()));
        let mut m = MissionLockModule::with_engine(Box::new(engine), None).with_dump_blips(false);

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let t0 = Instant::now();

        m.on_session_start(&sample_start_info());
        let mut budget = FrameBudget::start_frame();
        let mut ctx = make_tick_ctx(&rvas, &mut budget, &outbound, &snap, t0, None);
        m.on_tick(&mut ctx);
        assert_eq!(m.phase(), LockPhase::Active);

        // Simulate off-thread `on_session_end`, then a new `on_session_start` before a tick runs.
        let mut m = std::thread::spawn(move || {
            m.on_session_end("off-thread end");
            m.on_session_start(&sample_start_info());
            assert_eq!(
                m.phase(),
                LockPhase::LeavePending {
                    reenter_after_leave: true
                }
            );
            m
        })
        .join()
        .expect("join thread");

        // Next game tick performs the deferred leave, then immediately enters the new session.
        let mut budget2 = FrameBudget::start_frame();
        let mut ctx2 = make_tick_ctx(
            &rvas,
            &mut budget2,
            &outbound,
            &snap,
            t0 + Duration::from_millis(32),
            None,
        );
        m.on_tick(&mut ctx2);
        assert_eq!(m.phase(), LockPhase::Active);
        {
            let s = stats.lock().unwrap();
            assert_eq!(s.leave_calls, 1);
            assert_eq!(s.enter_calls, 2);
        }
    }

    #[test]
    fn parse_debug_dump_blips_handles_sections_comments_and_booleans() {
        assert!(!parse_debug_dump_blips(""));
        assert!(!parse_debug_dump_blips("[mp]\ndump_blips = true\n"));
        assert!(parse_debug_dump_blips("[debug]\ndump_blips = true\n"));
        assert!(parse_debug_dump_blips(
            "[mp]\nprofile = false\n\n[DEBUG]\n  dump_blips = yes ; S3 T1\n"
        ));
        assert!(parse_debug_dump_blips("[debug]\ndump_blips = 1 # enable\n[mp]\nshow_hud = 1\n"));
        assert!(!parse_debug_dump_blips("[debug]\n# dump_blips = true\n"));
        assert!(!parse_debug_dump_blips(
            "[debug]\ndump_blips = true\ndump_blips = false\n"
        ));
    }

    #[test]
    fn debug_dump_blips_from_mp_ini_logs_once_on_enter() {
        let dir = tempdir().expect("tempdir");
        let ini_path = dir.path().join("mp.ini");
        std::fs::write(&ini_path, "[mp]\nplayer_name = Tide\n\n[debug]\ndump_blips = true\n")
            .expect("write mp.ini");
        let log_path = dir.path().join("mp.log");
        let prof_path = dir.path().join("profile.log");
        let log = LogHandle::start(log_path.clone(), prof_path);

        let sample_blip = BlipInfo {
            handle: 0x0000_0503,
            pool_index: 5,
            generation: 3,
            cblip_ptr: 0x1000_0000,
            category_id: Some(2),
            primary_style_hash: 0x1857_A152,
            priority_type_hash: 0x1234_5678,
            visual_flags: 1,
            priority_rank: 4,
            layer_index: 1,
            sprite_hash: 0xABCD_0001,
            owner_script_hash: 0x5555_6666,
            attached_entity: 0,
            world_pos: Some([10.0, 20.0, 30.0]),
            applied_hashes: vec![0x1857_A152],
            has_hidden_modifier: true,
            hidden_by_mp: true,
            decision: BlipDecision::Hide(BlipHideReason::HideStyleHash(0x1857_A152)),
        };

        let (engine, stats) = FakeEngine::new(Ok(()));
        let engine = engine.with_dump_items(vec![sample_blip]);
        let mut m = MissionLockModule::with_engine(Box::new(engine), Some(log.clone()))
            .with_ini_path(ini_path);

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let t0 = Instant::now();

        m.on_session_start(&sample_start_info());
        let mut budget = FrameBudget::start_frame();
        let mut ctx = make_tick_ctx(&rvas, &mut budget, &outbound, &snap, t0, Some(&log));
        m.on_tick(&mut ctx);

        // Second tick must NOT re-dump blips.
        let mut budget2 = FrameBudget::start_frame();
        let mut ctx2 = make_tick_ctx(
            &rvas,
            &mut budget2,
            &outbound,
            &snap,
            t0 + Duration::from_millis(16),
            Some(&log),
        );
        m.on_tick(&mut ctx2);
        assert_eq!(stats.lock().unwrap().dump_calls, 1);

        log.shutdown();
        let logged = std::fs::read_to_string(&log_path).expect("read log");
        assert!(logged.contains("dump_blips (S3 T1): 1 live blips"), "{logged}");
        assert!(logged.contains("handle=0x00000503"), "{logged}");
    }

    struct TargetResolverStub {
        targets: HashMap<u64, u64>,
    }

    impl MissionBackend for TargetResolverStub {
        fn read_on_mission_flag(&self) -> Option<u8> { None }
        fn get_active_mission_hash(&self, _gt: &GameThread) -> u32 { 0 }
        fn read_autosave_blocked(&self) -> Option<u8> { None }
        fn write_autosave_blocked(&mut self, _blocked: u8) -> bool { false }
        fn read_activity_type_bits(&self, _gt: &GameThread) -> Option<u32> { None }
        fn set_activity_type_enabled(&mut self, _gt: &GameThread, _t: u8, _e: bool) {}
        fn collect_enabled_script_instances(&self, _out: &mut Vec<ScriptInstanceSlot>) {}
        fn set_instance_enabled(&mut self, _gt: &GameThread, _h: u32, _e: bool) {}
        fn read_suppress_ambient_events(&self) -> Option<u8> { None }
        fn set_suppress_ambient_events(&mut self, _gt: &GameThread, _s: bool) {}
        fn set_mission_flag(&mut self, _gt: &GameThread, _o: bool) {}
        fn read_player_activity_flags(&self) -> Option<u32> { None }
        fn block_player_activity_flags(&mut self, _gt: &GameThread, _m: u32) {}
        fn unlock_player_activity_flags(&mut self, _gt: &GameThread, _m: u32) {}
        fn read_all_script_areas_disabled(&self) -> Option<u8> { None }
        fn set_all_script_areas_disabled(&mut self, _gt: &GameThread, _d: bool) {}
        fn revalidate_blip_slab(&mut self) -> Option<PoolSlab> { None }
        fn read_local_player_ped(&self) -> u64 { 0 }
        fn read_waypoint_blip_ptr(&self) -> u64 { 0 }
        fn read_player_pin_positions(&self, out: &mut Vec<[f32; 3]>) { out.clear(); }
        fn snapshot_category_map(&self, out: &mut HashMap<u32, u32, FxBuildHasher>) { out.clear(); }
        fn snapshot_script_blip_owners(&self, out: &mut HashMap<u32, u32, FxBuildHasher>) { out.clear(); }
        fn resolve_target_entity(&self, _gt: &GameThread, target_ptr: u64) -> u64 {
            self.targets.get(&target_ptr).copied().unwrap_or(0)
        }
        fn read_blip_world_pos(&self, _gt: &GameThread, _t: u64, _e: u64, _q: bool) -> Option<[f32; 3]> { None }
        fn is_blip_handle_live(&self, _gt: &GameThread, _h: u32) -> bool { false }
        fn blip_add_modifier(&mut self, _gt: &GameThread, _h: u32, _m: u32) -> bool { false }
        fn blip_remove_modifier(&mut self, _gt: &GameThread, _h: u32, _m: u32) -> bool { false }
    }

    #[test]
    fn exempt_check_keeps_blips_attached_to_remote_world_copies() {
        world::clear();
        let elem_size = CBLIP_MIN_ELEM_SIZE + 0x14;
        let mut storage = vec![0u8; elem_size * 4];
        let mut flags = vec![0u32; 4];

        let friend_ent: u64 = 0x0000_0001_5000_1000;
        let mission_ent: u64 = 0x0000_0001_5000_2000;
        let target_friend: u64 = 0x0000_0001_6000_1000;
        let target_mission: u64 = 0x0000_0001_6000_2000;

        let friend_handle = encode_blip_handle(1, 5);
        let mission_handle = encode_blip_handle(2, 9);

        flags[1] = pack_blip_gen(5) | 1;
        flags[2] = pack_blip_gen(9) | 1;

        let write_slot = |buf: &mut [u8], slot: usize, handle: u32, target: u64| {
            let base = slot * elem_size;
            buf[base + OFF_CBLIP_HANDLE..base + OFF_CBLIP_HANDLE + 4]
                .copy_from_slice(&handle.to_le_bytes());
            buf[base + OFF_CBLIP_TARGET..base + OFF_CBLIP_TARGET + 8]
                .copy_from_slice(&target.to_le_bytes());
            buf[base + OFF_CBLIP_PENDING_DELETE] = 0;
        };
        write_slot(&mut storage, 1, friend_handle, target_friend);
        write_slot(&mut storage, 2, mission_handle, target_mission);

        let slab = PoolSlab::from_raw(
            0x10000,
            storage.as_ptr() as usize,
            elem_size,
            4,
            flags.as_ptr() as usize,
            1,
        )
        .expect("valid test blip slab");

        let mut targets = HashMap::new();
        targets.insert(target_friend, friend_ent);
        targets.insert(target_mission, mission_ent);
        let backend = TargetResolverStub { targets };

        world::with_world(|w| {
            w.player_copies
                .insert(2, world::PlayerCopy { entity: friend_ent });
        });

        // SAFETY: `TargetResolverStub` performs no RAGE engine/TLS calls; token is used only for
        // testing the pure `PoolSlab` + `world.is_copy` lookup.
        let gt = unsafe { GameThread::assert_current_thread() };
        assert!(is_blip_on_remote_copy(
            &backend,
            &gt,
            Some(slab),
            true,
            friend_handle
        ));
        assert!(!is_blip_on_remote_copy(
            &backend,
            &gt,
            Some(slab),
            true,
            mission_handle
        ));
        assert!(!is_blip_on_remote_copy(
            &backend,
            &gt,
            Some(slab),
            false,
            friend_handle
        ));

        // Coords / marker blips registered in `world.marker_blips` are exempt even when
        // `has_copies == false` and no blip pool slab is available.
        let coords_blip_handle = encode_blip_handle(3, 11);
        let mut marker_blips = HashSet::new();
        marker_blips.insert(coords_blip_handle);
        assert!(is_blip_exempt(
            &backend,
            &gt,
            None,
            false,
            &marker_blips,
            coords_blip_handle
        ));
        assert!(!is_blip_exempt(
            &backend,
            &gt,
            None,
            false,
            &marker_blips,
            mission_handle
        ));
        assert!(is_blip_exempt(
            &backend,
            &gt,
            Some(slab),
            true,
            &marker_blips,
            friend_handle
        ));

        world::clear();
    }

    #[test]
    fn registry_registers_mission_lock_and_emits_sync_mission_lock_profiler_section() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp.log");
        let prof_path = dir.path().join("profile.log");
        let log = LogHandle::start(log_path, prof_path.clone());

        let defaults = modules();
        assert!(
            defaults.iter().any(|m| m.name() == "mission_lock"),
            "modules() must register mission_lock"
        );

        let mut reg = SyncRegistry::with_defaults(Some(log.clone()));
        let prof = MpProfiler::new(true);
        reg.register_profiler_sections(&prof);

        let t0 = Instant::now();
        reg.on_session_start(&sample_start_info());

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let mut budget = FrameBudget::start_frame();
        let snap = SessionSnapshot::default();
        let mut ctx = make_tick_ctx(&rvas, &mut budget, &outbound, &snap, t0, Some(&log));
        reg.on_tick(&mut ctx, Some(&prof));

        prof.maybe_flush(t0 + Duration::from_secs(6), &log);
        reg.on_session_end("Done");
        log.shutdown();

        let text = std::fs::read_to_string(&prof_path).expect("read profile.log");
        assert!(text.contains("sync_mission_lock "), "{text}");
    }

    #[test]
    fn session_driver_propagates_mid_mission_refusal_leave_and_hud_notice() {
        use crate::driver::{SessionDriver, SharedSessionBridge};
        use crate::net::NetEvent;
        use crate::session::{SessionState, WelcomeInfo};

        let (engine, stats) = FakeEngine::with_report(MissionCheckReport {
            old_result: Err(ERR_MISSION_ACTIVE),
            new_signal: true,
            on_mission_flag: Some(1),
            mission_flow_flag: None,
            active_mission_hash: 0xDEAD_BEEF,
            activity_bits: Some(0),
            player_activity_flags: Some(0),
        });
        let mod_lock = MissionLockModule::with_engine(Box::new(engine), None)
            .with_notice_duration(Duration::from_secs(6))
            .with_dump_blips(false)
            .with_refuse_mid_mission(true);
        let reg = SyncRegistry::new(vec![Box::new(mod_lock)], None);
        let mut driver = SessionDriver::new(reg, None);
        let bridge = SharedSessionBridge::new();

        let queues = Arc::new(NetQueues::new());
        driver.attach_direct(Arc::clone(&queues), "127.0.0.1:27460", "Tide", false);

        // Simulate receiving Welcome -> Connected -> on_session_start -> on_tick refusal.
        let _ = queues.inbound_events.try_push(NetEvent::Connected(WelcomeInfo {
            player_id: 2,
            session_token: 99,
            server_name: "Vice Lobby".into(),
            host_name: "Host".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            server_time_ms: 1000,
            negotiated_caps: gottwoapples_mp_proto::caps::ALL_V3,
        }));

        let rvas = RvaTable::default();
        let mut budget = FrameBudget::start_frame();
        let t0 = Instant::now();
        driver.tick(None, 0, &rvas, &mut budget, None, t0);
        driver.publish_if_changed(&bridge, t0);

        // Verify OutboundEvent::Leave was queued and HUD notice published to UI bridge.
        let mut out_evs = Vec::new();
        queues.outbound_events.drain_into(&mut out_evs, 8);
        assert_eq!(out_evs.len(), 1);
        assert!(matches!(out_evs[0], OutboundEvent::Leave));
        assert_eq!(
            bridge.read_ui_snapshot().hud_notice.as_deref(),
            Some(MID_MISSION_REFUSAL_NOTICE)
        );

        // Simulate mp-net reporting Disconnected after sending Bye.
        let _ = queues
            .inbound_events
            .try_push(NetEvent::Disconnected("Left the session".into()));
        let mut budget2 = FrameBudget::start_frame();
        let t1 = t0 + Duration::from_millis(50);
        driver.tick(None, 0, &rvas, &mut budget2, None, t1);
        driver.publish_if_changed(&bridge, t1);

        assert!(matches!(
            driver.session().state,
            SessionState::Disconnected { .. }
        ));
        assert_eq!(stats.lock().unwrap().leave_calls, 0);
        // HUD notice remains visible after disconnect so the player sees why they left.
        assert_eq!(
            bridge.read_ui_snapshot().hud_notice.as_deref(),
            Some(MID_MISSION_REFUSAL_NOTICE)
        );
    }

    #[test]
    fn logs_blip_slab_discovery_once_per_session_and_resets_next_session() {
        use gottwoapples_game::mem::{PoolLoadError, PoolLoadFailureKind};

        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("mp.log");
        let prof_path = dir.path().join("profile.log");
        let log = LogHandle::start(log_path.clone(), prof_path);

        let slab = PoolSlab::from_raw(0x1000_0000, 0x2000_0000, 0x150, 2000, 0x3000_0000, 0x8000_0000)
            .expect("valid test slab");
        let diag = Arc::new(Mutex::new(Some(PoolSlabDiscovery::Loaded(slab))));
        let (engine, _stats) = FakeEngine::new(Ok(()));
        let engine = engine.with_blip_slab_diag(Arc::clone(&diag));
        let mut m = MissionLockModule::with_engine(Box::new(engine), Some(log.clone()))
            .with_dump_blips(false);

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let t0 = Instant::now();

        // Session 1: ok discovery logged once despite multiple ticks.
        m.on_session_start(&sample_start_info());
        for i in 0..3 {
            let mut budget = FrameBudget::start_frame();
            let mut ctx = make_tick_ctx(
                &rvas,
                &mut budget,
                &outbound,
                &snap,
                t0 + Duration::from_millis(i * 16),
                Some(&log),
            );
            m.on_tick(&mut ctx);
        }
        m.on_session_end("End 1");

        // Session 2: failed discovery logged once with reason.
        *diag.lock().unwrap() = Some(PoolSlabDiscovery::Failed(PoolLoadError {
            kind: PoolLoadFailureKind::FlagsHeadUnreadable,
            probe_addr: 0x3000_0000,
            pool_ptr: 0x1000_0000,
            storage: 0x2000_0000,
            elem_size: 0x150,
            max_count: 2000,
            flags_ptr: 0x3000_0000,
            valid_mask: 0x8000_0000,
        }));
        m.on_session_start(&sample_start_info());
        for i in 0..3 {
            let mut budget = FrameBudget::start_frame();
            let mut ctx = make_tick_ctx(
                &rvas,
                &mut budget,
                &outbound,
                &snap,
                t0 + Duration::from_millis(100 + i * 16),
                Some(&log),
            );
            m.on_tick(&mut ctx);
        }
        m.on_session_end("End 2");
        log.shutdown();

        let text = std::fs::read_to_string(&log_path).expect("read log");
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("[mission_lock] blip_pool slab:"))
            .collect();
        assert_eq!(lines.len(), 2, "expected exactly 1 log per session:\n{text}");
        assert!(lines[0].contains("ok (") && lines[0].contains("max_count=2000"), "{}", lines[0]);
        assert!(
            lines[1].contains("failed (flags_head_unreadable"),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn detect_refuse_matrix_covers_all_old_and_new_signal_combinations() {
        let cases = [
            // (old_active, new_active, refuse_enabled, expect_refuse, expect_action)
            (false, false, false, false, "-> enter"),
            (false, false, true, false, "-> enter"),
            // Classic free-roam misfire: old check fires on sticky hash, new signal is false.
            // Must NOT refuse even when refuse_mid_mission = true!
            (true, false, false, false, "-> enter (old-only)"),
            (true, false, true, false, "-> enter (old-only)"),
            // Real mission detected by new signal, refusal OFF by default -> log + enter.
            (false, true, false, false, "-> enter (refuse off)"),
            (true, true, false, false, "-> enter (refuse off)"),
            // Real mission detected by new signal, refusal ON -> refuse!
            (false, true, true, true, "-> refuse"),
            (true, true, true, true, "-> refuse"),
        ];

        for (old_active, new_active, refuse_enabled, expect_refuse, expect_action) in cases {
            let dir = tempdir().expect("tempdir");
            let log_path = dir.path().join("mp.log");
            let prof_path = dir.path().join("profile.log");
            let log = LogHandle::start(log_path.clone(), prof_path);

            let report = MissionCheckReport {
                old_result: if old_active {
                    Err(ERR_MISSION_ACTIVE)
                } else {
                    Ok(())
                },
                new_signal: new_active,
                on_mission_flag: Some(u8::from(new_active)),
                mission_flow_flag: None,
                active_mission_hash: if old_active { 0xB16B_00B5 } else { 0 },
                activity_bits: Some(if new_active { 0x0000_0000 } else { 0x0000_0090 }),
                player_activity_flags: Some(0x0000_0000),
            };
            let (engine, stats) = FakeEngine::with_report(report);
            let mut m = MissionLockModule::with_engine(Box::new(engine), Some(log.clone()))
                .with_dump_blips(false)
                .with_refuse_mid_mission(refuse_enabled);

            let queues = Arc::new(NetQueues::new());
            let outbound = queues.outbound_sender();
            let rvas = RvaTable::default();
            let snap = SessionSnapshot::default();
            let t0 = Instant::now();

            m.on_session_start(&sample_start_info());
            let mut budget = FrameBudget::start_frame();
            let mut ctx = make_tick_ctx(&rvas, &mut budget, &outbound, &snap, t0, Some(&log));
            m.on_tick(&mut ctx);

            let mut drained = Vec::new();
            queues.outbound_events.drain_into(&mut drained, 8);

            let s = stats.lock().unwrap().clone();
            assert_eq!(s.detect_calls, 1, "case ({old_active}, {new_active}, {refuse_enabled})");

            if expect_refuse {
                assert_eq!(
                    m.phase(),
                    LockPhase::RefusedMidMission,
                    "must refuse for ({old_active}, {new_active}, {refuse_enabled})"
                );
                assert_eq!(s.enter_calls, 0);
                assert_eq!(drained.len(), 1);
                assert!(matches!(drained[0], OutboundEvent::Leave));
                assert_eq!(
                    m.hud_notice(t0 + Duration::from_secs(1)),
                    Some(MID_MISSION_REFUSAL_NOTICE)
                );
            } else {
                assert_eq!(
                    m.phase(),
                    LockPhase::Active,
                    "must NOT refuse for ({old_active}, {new_active}, {refuse_enabled})"
                );
                assert_eq!(s.enter_calls, 1);
                assert!(drained.is_empty(), "no Leave queued when not refusing");
                assert_eq!(m.hud_notice(t0 + Duration::from_secs(1)), None);
            }

            m.on_session_end("test end");
            log.shutdown();

            let logged = std::fs::read_to_string(&log_path).expect("read log");
            let check_lines: Vec<&str> = logged
                .lines()
                .filter(|l| l.contains("[mission_lock] mission check:"))
                .collect();
            assert_eq!(
                check_lines.len(),
                1,
                "expected exactly one mission check log line per session start:\n{logged}"
            );
            let line = check_lines[0];
            assert!(
                line.contains(&format!("old={old_active}")),
                "missing old signal in: {line}"
            );
            assert!(
                line.contains(&format!("new={new_active}")),
                "missing new signal in: {line}"
            );
            assert!(
                line.contains(&format!("refuse_mid_mission={refuse_enabled}")),
                "missing refuse flag in: {line}"
            );
            assert!(
                line.contains(expect_action),
                "expected '{expect_action}' in: {line}"
            );
            assert!(line.contains("on_mission_flag="), "{line}");
            assert!(line.contains("flow_flag=n/a"), "{line}");
            assert!(line.contains("active_hash=0x"), "{line}");
            assert!(line.contains("activity_bits=0x"), "{line}");
        }
    }

    #[test]
    fn evaluate_new_signal_and_optional_rva_degrade_gracefully() {
        // Without optional flow flag, relies on `g_bOnMission`.
        assert!(!MissionCheckReport::evaluate_new_signal(None, None));
        assert!(!MissionCheckReport::evaluate_new_signal(Some(0), None));
        assert!(MissionCheckReport::evaluate_new_signal(Some(1), None));

        // Optional `mission_flow_active_flag` takes precedence when present and readable.
        assert!(!MissionCheckReport::evaluate_new_signal(Some(1), Some(0)));
        assert!(MissionCheckReport::evaluate_new_signal(Some(0), Some(1)));
        assert!(MissionCheckReport::evaluate_new_signal(None, Some(1)));

        // Missing or zero key in `RvaTable` degrades cleanly to `None` (no fault).
        let empty_rvas = RvaTable::default();
        assert_eq!(
            read_optional_flag_rva(0, &empty_rvas, RVA_KEY_MISSION_FLOW_ACTIVE_FLAG),
            None
        );
        assert_eq!(
            read_optional_flag_rva(
                0x0000_7FF0_0000_0000,
                &empty_rvas,
                RVA_KEY_MISSION_FLOW_ACTIVE_FLAG
            ),
            None
        );
    }

    #[test]
    fn refuse_mid_mission_parses_from_mp_ini_and_respects_precedence() {
        // Default: unset in ini -> false.
        assert_eq!(parse_mission_lock_ini("").refuse_mid_mission, None);
        assert_eq!(
            parse_mission_lock_ini("[mp]\nrefuse_mid_mission = true\n").refuse_mid_mission,
            None
        );
        assert_eq!(
            parse_mission_lock_ini("[mission_lock]\nrefuse_mid_mission = true ; opt-in\n")
                .refuse_mid_mission,
            Some(true)
        );
        assert_eq!(
            parse_mission_lock_ini("[mission_lock]\nrefuse_mid_mission = false\n")
                .refuse_mid_mission,
            Some(false)
        );
        assert_eq!(
            parse_mission_lock_ini("[mission_lock]\nrefuse_mid_mission = bogus\n")
                .refuse_mid_mission,
            None
        );

        // Precedence: explicit override > mp.ini > env var > default false.
        assert!(!resolve_refuse_mid_mission(None, None, None));
        assert!(resolve_refuse_mid_mission(None, None, Some("1")));
        assert!(resolve_refuse_mid_mission(None, None, Some("true")));
        assert!(!resolve_refuse_mid_mission(None, None, Some("0")));
        assert!(!resolve_refuse_mid_mission(None, None, Some("garbage")));
        assert!(!resolve_refuse_mid_mission(None, Some(false), Some("1")));
        assert!(resolve_refuse_mid_mission(None, Some(true), Some("0")));
        assert!(!resolve_refuse_mid_mission(Some(false), Some(true), Some("1")));
        assert!(resolve_refuse_mid_mission(Some(true), Some(false), Some("0")));

        // End-to-end: mp.ini `[mission_lock] refuse_mid_mission = true` refuses ONLY on new_signal.
        let dir = tempdir().expect("tempdir");
        let ini_path = dir.path().join("mp.ini");
        std::fs::write(
            &ini_path,
            "[mp]\nplayer_name = Tide\n\n[mission_lock]\nrefuse_mid_mission = true\n",
        )
        .expect("write mp.ini");

        let queues = Arc::new(NetQueues::new());
        let outbound = queues.outbound_sender();
        let rvas = RvaTable::default();
        let snap = SessionSnapshot::default();
        let t0 = Instant::now();

        // Case A: old misfires, new is false -> must enter even with mp.ini refuse_mid_mission = true.
        let (eng_freeroam, stats_fr) = FakeEngine::with_report(MissionCheckReport {
            old_result: Err(ERR_MISSION_ACTIVE),
            new_signal: false,
            on_mission_flag: Some(0),
            mission_flow_flag: None,
            active_mission_hash: 0xDEAD_BEEF,
            activity_bits: Some(0x0000_0090),
            player_activity_flags: Some(0),
        });
        let mut mod_fr = MissionLockModule::with_engine(Box::new(eng_freeroam), None)
            .with_ini_path(ini_path.clone())
            .with_dump_blips(false);
        mod_fr.on_session_start(&sample_start_info());
        let mut budget = FrameBudget::start_frame();
        let mut ctx = make_tick_ctx(&rvas, &mut budget, &outbound, &snap, t0, None);
        mod_fr.on_tick(&mut ctx);
        assert_eq!(mod_fr.phase(), LockPhase::Active);
        assert_eq!(stats_fr.lock().unwrap().enter_calls, 1);

        // Case B: new is true -> mp.ini refuse_mid_mission = true refuses cleanly.
        let (eng_mission, stats_m) = FakeEngine::with_report(MissionCheckReport {
            old_result: Err(ERR_MISSION_ACTIVE),
            new_signal: true,
            on_mission_flag: Some(1),
            mission_flow_flag: None,
            active_mission_hash: 0xCAFE_BABE,
            activity_bits: Some(0),
            player_activity_flags: Some(0),
        });
        let mut mod_m = MissionLockModule::with_engine(Box::new(eng_mission), None)
            .with_ini_path(ini_path)
            .with_dump_blips(false);
        mod_m.on_session_start(&sample_start_info());
        let mut budget2 = FrameBudget::start_frame();
        let mut ctx2 = make_tick_ctx(&rvas, &mut budget2, &outbound, &snap, t0, None);
        mod_m.on_tick(&mut ctx2);
        assert_eq!(mod_m.phase(), LockPhase::RefusedMidMission);
        assert_eq!(stats_m.lock().unwrap().enter_calls, 0);
        let mut drained = Vec::new();
        queues.outbound_events.drain_into(&mut drained, 8);
        assert_eq!(drained.len(), 1);
        assert!(matches!(drained[0], OutboundEvent::Leave));
    }
}
