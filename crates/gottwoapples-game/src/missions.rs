//! Multiplayer mission & blip suppression ([`MissionLock`]).
//!
//! Built from the verified GTA VI Xbox Series `1.0.2.1` design in
//! `docs/research/mp2/s3-missions-blips.md` and the zero-syscall performance
//! constraints in `docs/research/mp2/s5-perf.md`.
//!
//! # Lifecycle (Game Thread Only)
//! All mutating and native-calling methods require a `&`[`GameThread`] proof
//! token. Call from the MP DLL's game-tick hook:
//! 1. [`MissionLock::can_join`] before joining a session (blocks entry while a
//!    single-player mission is active).
//! 2. [`MissionLock::enter`] when entering MP: locks autosave first, saves and
//!    disables mission/activity types, suppresses ambient events, and runs an
//!    initial blip-hiding sweep.
//! 3. [`MissionLock::tick`] (or [`MissionLock::tick_with_budget`]) every frame:
//!    re-asserts autosave protection and runs incremental slice-per-frame blip
//!    sweeps every ~300 ms within [`FrameBudget`], pruning stale/recycled
//!    handles via the 7-bit pool generation byte.
//! 4. [`MissionLock::leave`] when leaving MP **and** on DLL unload (before
//!    unhooking the game thread): removes **only** the `BLIP_MODIFIER_HIDDEN`
//!    modifiers added by `MissionLock`, restores activity types and saved flags,
//!    and restores `g_autosave_blocked` last. Idempotent: double `leave()` or
//!    `leave()` without `enter()` is a safe no-op.
//!
//! # Save & Script Safety
//! - Never calls `SCRIPT::TERMINATE_THREAD` on story/launcher scripts.
//! - Never passes `mod_hash == 0` to `MAP::BLIP_REMOVE_MODIFIER` (`0x044F88B0`).
//! - Pre-checks `CBlip + 0x44/+0x48` for `BLIP_MODIFIER_HIDDEN` (`0xB946AEF0`)
//!   before hiding so blips already hidden by the game stay hidden on `leave()`.

pub mod backend;

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::budget::FrameBudget;
use crate::entity::GameThread;
use crate::mem::{PoolSlab, USER_MIN_ADDR};
use crate::pools::FxBuildHasher;
use crate::rva::RvaTable;

pub use backend::{
    ACTIVITY_TYPE_TOGGLEABLE_MASK, BLIP_GEN_MASK, BLIP_GEN_SHIFT, BLIP_MODIFIER_HIDDEN,
    BLIP_STYLE_COOP_FALLBACK, BLIP_STYLE_COOP_PLAYER, BLIP_STYLE_ENEMY, BLIP_STYLE_OBJECTIVE,
    BLIP_STYLE_PICKUP, BLIP_STYLE_RADIUS, BLIP_STYLE_WAYPOINT, CATEGORY_SWISS_GROUP_STRIDE,
    CATEGORY_SWISS_SLOT_STRIDE, CBLIP_MIN_ELEM_SIZE, LiveGameBackend, MAX_APPLIED_HASHES_SCAN,
    MissionBackend, MissionRvas, OFF_CBLIP_APPLIED_HASHES_CAP, OFF_CBLIP_APPLIED_HASHES_COUNT,
    OFF_CBLIP_APPLIED_HASHES_DATA, OFF_CBLIP_HANDLE, OFF_CBLIP_IS_INITIALIZED,
    OFF_CBLIP_LAYER_INDEX, OFF_CBLIP_PENDING_DELETE, OFF_CBLIP_POOL_INDEX,
    OFF_CBLIP_PRIMARY_STYLE_HASH, OFF_CBLIP_PRIORITY_RANK, OFF_CBLIP_PRIORITY_TYPE_HASH,
    OFF_CBLIP_SPRITE_OVERRIDE, OFF_CBLIP_TARGET, OFF_CBLIP_TARGET_VT_GET_COORDS,
    OFF_CBLIP_VISUAL_FLAGS, OFF_HANDLER_RESOURCE_LIST, OFF_PLAYER_ACTIVITY_BLOCK_FLAGS,
    OFF_RESOURCE_BLIP_HANDLE, OFF_RESOURCE_NEXT, OFF_RESOURCE_TYPE, OFF_SCRIPT_INSTANCE_ENABLED,
    OFF_SPRITE_OVERRIDE_HASH, OFF_THREAD_HANDLER, OFF_THREAD_SCRIPT_HASH, OFF_THREAD_STATE,
    RADAR_CATEGORY_IDS, RVA_ACTIVITY_TYPE_ENABLED_BITS, RVA_ALL_SCRIPT_AREAS_DISABLED,
    RVA_AUTOSAVE_BLOCKED, RVA_BLIP_ADD_MODIFIER_IMPL, RVA_BLIP_CATEGORY_MAP,
    RVA_BLIP_LOOKUP_HANDLE, RVA_BLIP_MANAGER, RVA_BLIP_REMOVE_MODIFIER_IMPL,
    RVA_BLOCK_PLAYER_ACTIVITY_FLAGS, RVA_CBLIP_POOL, RVA_CBLIP_TARGET_GET_ENTITY,
    RVA_CBLIP_TARGET_IS_ENTITY, RVA_GET_ACTIVE_MISSION_HASH, RVA_GET_ACTIVITY_TYPE_ENABLED,
    RVA_LOCAL_PLAYER_PED, RVA_MAP_MARKER_ACTIVE_ID, RVA_MAP_MARKER_POS, RVA_MAP_PIN_ALT_ACTIVE,
    RVA_MAP_PIN_ALT_POS, RVA_ON_MISSION_FLAG, RVA_REL_TEMP_MGR, RVA_SCR_THREADS,
    RVA_SCRIPT_INSTANCE_POOL, RVA_SET_ACTIVITY_TYPE_ENABLED, RVA_SET_ALL_SCRIPT_AREAS_DISABLED,
    RVA_SET_INSTANCE_ENABLED, RVA_SET_MISSION_FLAG, RVA_SET_SUPPRESS_AMBIENT_EVENTS,
    RVA_SUPPRESS_AMBIENT_EVENTS_FLAG, RVA_UNLOCK_PLAYER_ACTIVITY_FLAGS, RVA_WAYPOINT_ACTIVE,
    RVA_WAYPOINT_BLIP_PTR, RVA_WAYPOINT_PIN_ACTIVE, RVA_WAYPOINT_PIN_POS, RVA_WAYPOINT_POS,
    SCRIPT_RESOURCE_TYPE_BLIP, ScriptInstanceSlot, cblip_has_applied_hash,
    cblip_read_applied_hashes, cblip_read_sprite_hash, decode_blip_handle, encode_blip_handle,
    extract_blip_gen, pack_blip_gen, slab_is_blip_handle_live, walk_blip_category_swiss_table,
    walk_script_thread_blip_owners,
};

/// Human-readable message returned by [`MissionLock::can_join`] when a mission
/// is currently active.
pub const ERR_MISSION_ACTIVE: &str = "Finish or quit your mission first.";

/// Default interval between incremental blip sweep passes (~300 ms, S3 §2.4).
pub const DEFAULT_SWEEP_INTERVAL: Duration = Duration::from_millis(300);

/// Default number of `g_CBlipPool` slots visited per frame during an
/// incremental sweep (matches S5 §3.2 64-slot slicing).
pub const DEFAULT_SLOTS_PER_FRAME: usize = 64;

/// Default cap on native `blip_add_modifier_impl` calls per frame during
/// incremental sweeps so burst spawns remain well inside [`FrameBudget`].
pub const DEFAULT_MAX_HIDE_OPS_PER_FRAME: usize = 16;

/// Squared 2D/3D distance threshold (`1.0 m` radius -> `1.0 m^2`) used to match
/// a blip's coordinates against active player waypoints/pins (S3 §1.5).
pub const PIN_MATCH_RADIUS_SQ: f32 = 1.0;

// ---------------------------------------------------------------------------
// Configuration & Diagnostics Types
// ---------------------------------------------------------------------------

/// Policy and feature toggles for [`MissionLock`].
///
/// Secondary engine gates marked by S3 as requiring in-game verification
/// (`use_set_mission_flag`, `block_player_activity_flags_mask`,
/// `disable_script_instances`, `use_disable_all_script_areas_fallback`) all
/// default to **OFF** (`false` / `0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissionLockConfig {
    /// When `true` (default), hides every non-player, non-waypoint/pin,
    /// non-exempt blip except those explicitly listed in `keep_categories`.
    ///
    /// When `false`, hides only blips matching `hide_categories`,
    /// `hide_style_hashes`, `hide_priority_hashes`, or `hide_script_hashes`.
    pub hide_all_non_player_blips: bool,

    /// Radar category IDs (subset of `{0..6, 0xC}` from `[0x09E24DC0]`) to keep
    /// visible (e.g., shops/services once mapped by S3 Test T1), unless owned
    /// by a script in `hide_script_hashes`.
    pub keep_categories: Vec<u32>,

    /// Radar category IDs to hide (story missions, side activities; populated
    /// from S3 Test T1).
    pub hide_categories: Vec<u32>,

    /// `CBlip + 0x88` (`primary_style_hash`) values to hide. Defaults to
    /// `[BLIP_STYLE_OBJECTIVE]` (`0x1857A152`).
    pub hide_style_hashes: Vec<u32>,

    /// `CBlip + 0x110` (`priority_type_hash`) values to hide (from S3 Test T1).
    pub hide_priority_hashes: Vec<u32>,

    /// Owning `GtaThread + 0x2B8` script hashes whose blips must always be
    /// hidden (from S3 Test T1).
    pub hide_script_hashes: Vec<u32>,

    /// Bitmask of `CScriptInstanceManager` `activity_type` IDs to disable via
    /// `MISC::_SET_ACTIVITY_TYPE_ENABLED` (`0x01E44FB0`). Automatically masked
    /// with [`ACTIVITY_TYPE_TOGGLEABLE_MASK`] (`0x1EFC`).
    pub blocked_activity_type_mask: u32,

    /// Whether to suppress random ambient world events via
    /// `EVENT::_SET_SUPPRESS_AMBIENT_EVENTS` (`0x03C23730`). Default: `true`.
    pub suppress_ambient_events: bool,

    /// Companion per-instance disable via `MISC::_SET_INSTANCE_ENABLED`
    /// (`0x015A47D0`) over `g_ScriptInstancePool` (`0x0A922EC8`).
    /// Default: `false` (enable if S3 Test T3 calls for per-instance gating).
    pub disable_script_instances: bool,

    /// Optional secondary gate: `MISC::SET_MISSION_FLAG(true)` (`0x03E95DE0`).
    /// Default: `false` (S3 marks as needing in-game Tests T3 & T5).
    pub use_set_mission_flag: bool,

    /// Optional secondary gate: bitmask passed to
    /// `PLAYER::_BLOCK_PLAYER_ACTIVITY_FLAGS` (`0x028535D0`) and unlocked on
    /// leave (`0x028535F0`). Default: `0` (OFF; S3 marks as needing Test T3).
    pub block_player_activity_flags_mask: u32,

    /// Last-resort fallback: `MISC::_SET_ALL_SCRIPT_AREAS_DISABLED(true)`
    /// (`0x03C1DC60`). Default: `false` (high collateral impact on shops).
    pub use_disable_all_script_areas_fallback: bool,

    /// Hold `0x09DF77C0` = 1 while in MP. Default `false`: that byte is the game's
    /// "autosave in progress" flag (its only reader besides the save code is the native at
    /// `0x04461D70` returning it, i.e. `IS_AUTO_SAVE_IN_PROGRESS`), so holding it made the game
    /// switch off the phone, map, weapon wheel and wanted HUD for the whole session (Gate 2).
    pub block_autosave: bool,

    /// Interval between incremental pool sweeps (default: 300 ms).
    pub sweep_interval: Duration,

    /// Maximum `g_CBlipPool` slots visited per frame during an incremental
    /// sweep (default: 64).
    pub slots_per_frame: usize,

    /// Maximum `blip_add_modifier_impl` calls per frame during an incremental
    /// sweep (default: 16).
    pub max_hide_ops_per_frame: usize,

    /// Whether to invoke `CBlipTarget::GetCoords` (`vtable+0x28`) for
    /// non-entity blips during pin matching and [`MissionLock::dump_blips`].
    /// Default: `true`.
    pub query_non_entity_blip_coords: bool,
}

impl Default for MissionLockConfig {
    fn default() -> Self {
        Self {
            hide_all_non_player_blips: true,
            keep_categories: Vec::new(),
            hide_categories: Vec::new(),
            hide_style_hashes: vec![BLIP_STYLE_OBJECTIVE],
            hide_priority_hashes: Vec::new(),
            hide_script_hashes: Vec::new(),
            blocked_activity_type_mask: ACTIVITY_TYPE_TOGGLEABLE_MASK,
            suppress_ambient_events: true,
            disable_script_instances: false,
            use_set_mission_flag: false,
            block_player_activity_flags_mask: 0,
            use_disable_all_script_areas_fallback: false,
            block_autosave: false,
            sweep_interval: DEFAULT_SWEEP_INTERVAL,
            slots_per_frame: DEFAULT_SLOTS_PER_FRAME,
            max_hide_ops_per_frame: DEFAULT_MAX_HIDE_OPS_PER_FRAME,
            query_non_entity_blip_coords: true,
        }
    }
}

/// Reason a blip was kept visible during classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlipKeepReason {
    /// Matched the caller-supplied `exempt` callback (e.g., MP peer blips).
    ExemptCallback,
    /// Attached entity matches `local_player_ped`.
    LocalPlayer,
    /// Matched `BLIP_STYLE_WAYPOINT`, `waypoint_blip_ptr`, or an active pin coordinate.
    WaypointOrPin,
    /// Radar category is in `config.keep_categories` (and not owned by a hidden script).
    KeepCategory(u32),
    /// Did not match any mission/activity rule when `hide_all_non_player_blips == false`.
    NotMissionOrActivity,
}

/// Reason a blip was selected for hiding during classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlipHideReason {
    /// Radar category matched `config.hide_categories`.
    HideCategory(u32),
    /// `primary_style_hash` matched `config.hide_style_hashes`.
    HideStyleHash(u32),
    /// `priority_type_hash` matched `config.hide_priority_hashes`.
    HidePriorityHash(u32),
    /// Owning script hash matched `config.hide_script_hashes`.
    HideScriptHash(u32),
    /// Broad fallback policy (`hide_all_non_player_blips == true`).
    NonPlayerPolicy,
}

/// Classification outcome for a single `CBlip`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlipDecision {
    Keep(BlipKeepReason),
    Hide(BlipHideReason),
}

impl BlipDecision {
    #[inline]
    pub const fn should_hide(self) -> bool {
        matches!(self, Self::Hide(_))
    }

    #[inline]
    pub const fn should_keep(self) -> bool {
        matches!(self, Self::Keep(_))
    }
}

/// Inputs extracted for classifying one live `CBlip`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BlipClassificationInput {
    pub handle: u32,
    pub cblip_ptr: u64,
    pub primary_style_hash: u32,
    pub priority_type_hash: u32,
    pub category_id: Option<u32>,
    pub owner_script_hash: u32,
    pub attached_entity: u64,
    pub world_pos: Option<[f32; 3]>,
}

/// Per-sweep world context used by [`classify_blip`].
#[derive(Clone, Copy, Debug, Default)]
pub struct BlipClassificationContext<'a> {
    pub local_player_ped: u64,
    pub waypoint_blip_ptr: u64,
    pub player_pin_positions: &'a [[f32; 3]],
}

/// Deterministic, order-preserving blip classifier matching S3 §1.5.
///
/// Evaluation order:
/// 1. Caller `exempt` callback (MP peer blips) -> **KEEP**.
/// 2. Local player's own blip (`attached_entity == local_player_ped`) -> **KEEP**.
/// 3. Waypoint & player pins (`BLIP_STYLE_WAYPOINT`, `waypoint_blip_ptr`, or
///    coords within 1.0 m of an active waypoint/pin) -> **KEEP**.
/// 4. Explicit hidden script hash (`config.hide_script_hashes`) -> **HIDE**.
/// 5. Explicit keep category (`config.keep_categories`, e.g. shops/services) -> **KEEP**.
/// 6. Explicit mission/activity rules (`hide_categories`, `hide_style_hashes`,
///    `hide_priority_hashes`) -> **HIDE**.
/// 7. Fallback policy: `config.hide_all_non_player_blips` -> **HIDE** if `true`,
///    otherwise **KEEP**.
pub fn classify_blip(
    input: &BlipClassificationInput,
    ctx: &BlipClassificationContext<'_>,
    config: &MissionLockConfig,
    is_exempt: bool,
) -> BlipDecision {
    // 1. Caller-supplied exempt callback (co-op peer blips).
    if is_exempt {
        return BlipDecision::Keep(BlipKeepReason::ExemptCallback);
    }

    // 2. Local player's own blip.
    if ctx.local_player_ped != 0 && input.attached_entity == ctx.local_player_ped {
        return BlipDecision::Keep(BlipKeepReason::LocalPlayer);
    }

    // 3. Player waypoint & map pins.
    if input.primary_style_hash == BLIP_STYLE_WAYPOINT
        || (ctx.waypoint_blip_ptr != 0 && input.cblip_ptr == ctx.waypoint_blip_ptr)
    {
        return BlipDecision::Keep(BlipKeepReason::WaypointOrPin);
    }
    if let Some(pos) = input.world_pos
        && matches_any_pin(pos, ctx.player_pin_positions)
    {
        return BlipDecision::Keep(BlipKeepReason::WaypointOrPin);
    }

    // 4. Explicit mission/activity owner script override (takes precedence over
    // broad shop/service categories per S3 §1.5 row 6).
    if input.owner_script_hash != 0
        && config.hide_script_hashes.contains(&input.owner_script_hash)
    {
        return BlipDecision::Hide(BlipHideReason::HideScriptHash(input.owner_script_hash));
    }

    // 5. Known keep-listed radar categories (shops/services once mapped by T1).
    if let Some(cat) = input.category_id
        && config.keep_categories.contains(&cat)
    {
        return BlipDecision::Keep(BlipKeepReason::KeepCategory(cat));
    }

    // 6. Explicit mission/activity hide lists.
    if let Some(cat) = input.category_id
        && config.hide_categories.contains(&cat)
    {
        return BlipDecision::Hide(BlipHideReason::HideCategory(cat));
    }
    if input.primary_style_hash != 0
        && config.hide_style_hashes.contains(&input.primary_style_hash)
    {
        return BlipDecision::Hide(BlipHideReason::HideStyleHash(input.primary_style_hash));
    }
    if input.priority_type_hash != 0
        && config
            .hide_priority_hashes
            .contains(&input.priority_type_hash)
    {
        return BlipDecision::Hide(BlipHideReason::HidePriorityHash(input.priority_type_hash));
    }

    // 7. Policy fallback.
    if config.hide_all_non_player_blips {
        BlipDecision::Hide(BlipHideReason::NonPlayerPolicy)
    } else {
        BlipDecision::Keep(BlipKeepReason::NotMissionOrActivity)
    }
}

#[inline]
fn matches_any_pin(pos: [f32; 3], pins: &[[f32; 3]]) -> bool {
    for pin in pins {
        let dx = pos[0] - pin[0];
        let dy = pos[1] - pin[1];
        // Match XY within 1.0 m (pause map pins often store z=0 while blip z is ground height).
        if dx * dx + dy * dy <= PIN_MATCH_RADIUS_SQ {
            return true;
        }
    }
    false
}

/// Complete diagnostic snapshot of one live `CBlip` for S3 Test T1 logging.
#[derive(Clone, Debug, PartialEq)]
pub struct BlipInfo {
    /// 32-bit blip handle `(pool_index << 8) | generation`.
    pub handle: u32,
    /// Pool slot index in `g_CBlipPool`.
    pub pool_index: u32,
    /// 7-bit slot generation byte `(flags[idx] >> 24) & 0x7F`.
    pub generation: u8,
    /// Raw `CBlip*` address inside `g_CBlipPool`.
    pub cblip_ptr: u64,
    /// Radar category ID from `g_BlipCategoryMap` (`[0x09E24DC0]`), if indexed.
    pub category_id: Option<u32>,
    /// `CBlip + 0x88` (`primary_style_hash`).
    pub primary_style_hash: u32,
    /// `CBlip + 0x110` (`priority_type_hash`).
    pub priority_type_hash: u32,
    /// `CBlip + 0x114` (`visual_flags`).
    pub visual_flags: u16,
    /// `CBlip + 0x119` (`priority_rank`).
    pub priority_rank: u8,
    /// `CBlip + 0x11A` (`layer_index`).
    pub layer_index: u8,
    /// Sprite override hash from `[[CBlip + 0x128] + 0x08]` (`0` if none).
    pub sprite_hash: u32,
    /// Owning script hash (`GtaThread + 0x2B8`) from `g_scr_threads` `0x0010`
    /// resources (`0` for engine/world/co-op blips).
    pub owner_script_hash: u32,
    /// Attached `CEntity*` resolved from `CBlip + 0xB0` (`0` if non-entity).
    pub attached_entity: u64,
    /// World coordinates `[x, y, z]`, if readable.
    pub world_pos: Option<[f32; 3]>,
    /// Currently applied style/modifier hashes from `CBlip + 0x44/+0x48`.
    pub applied_hashes: Vec<u32>,
    /// Whether `BLIP_MODIFIER_HIDDEN` (`0xB946AEF0`) is currently applied.
    pub has_hidden_modifier: bool,
    /// Whether this handle is currently tracked as hidden by `MissionLock`.
    pub hidden_by_mp: bool,
    /// Classification result under the current config & context.
    pub decision: BlipDecision,
}

impl BlipInfo {
    /// Formats a compact, greppable single-line summary for S3 Test T1 logs.
    pub fn format_log_line(&self) -> String {
        let mut s = String::with_capacity(192);
        let _ = write!(
            s,
            "handle=0x{:08X} slot={} gen={} cat={} style=0x{:08X} prio=0x{:08X} rank={} layer={} sprite=0x{:08X} script=0x{:08X} ent=0x{:X}",
            self.handle,
            self.pool_index,
            self.generation,
            self.category_id
                .map_or_else(|| "-".to_string(), |c| format!("{c}")),
            self.primary_style_hash,
            self.priority_type_hash,
            self.priority_rank,
            self.layer_index,
            self.sprite_hash,
            self.owner_script_hash,
            self.attached_entity,
        );
        if let Some([x, y, z]) = self.world_pos {
            let _ = write!(s, " pos=({x:.1},{y:.1},{z:.1})");
        } else {
            s.push_str(" pos=none");
        }
        let _ = write!(
            s,
            " hidden_mod={} by_mp={} decision={:?}",
            u8::from(self.has_hidden_modifier),
            u8::from(self.hidden_by_mp),
            self.decision
        );
        s
    }
}

/// Cumulative operational counters exposed by [`MissionLock::counters`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MissionLockCounters {
    /// Total `BLIP_MODIFIER_HIDDEN` additions applied by `MissionLock`.
    pub hidden: u64,
    /// Total `BLIP_MODIFIER_HIDDEN` removals applied on `leave()`.
    pub restored: u64,
    /// Total blips skipped (kept by classification OR already hidden by the game).
    pub skipped: u64,
    /// Subset of `skipped` where `BLIP_MODIFIER_HIDDEN` was already present
    /// before `MissionLock` touched the blip (game-hidden).
    pub skipped_already_hidden: u64,
    /// Subset of `hidden` where a tracked blip had its hidden modifier stripped
    /// externally during MP and was re-hidden by a sweep.
    pub rehidden: u64,
    /// Stale, destroyed, or generation-recycled handles pruned from tracking.
    pub pruned: u64,
    /// Completed full-pool sweep passes.
    pub sweeps_completed: u64,
    /// Number of blip handles currently tracked as hidden by `MissionLock`.
    pub currently_hidden: usize,
}

// ---------------------------------------------------------------------------
// MissionLock
// ---------------------------------------------------------------------------

type StoredExemptFn = Box<dyn Fn(u32) -> bool>;

/// Self-contained multiplayer mission & blip suppression controller.
///
/// Generic over [`MissionBackend`] (defaulting to [`LiveGameBackend`]) so the
/// full lifecycle, pool slicing, generation pruning, and bitset save/restore
/// logic can be unit-tested deterministically over heap buffers.
pub struct MissionLock<B: MissionBackend = LiveGameBackend> {
    backend: B,
    config: MissionLockConfig,
    exempt_cb: Option<StoredExemptFn>,

    active: bool,
    baseline_mission_hash: Option<u32>,

    // Saved pre-MP state for exact restoration on `leave()`.
    saved_autosave_blocked: Option<u8>,
    saved_activity_type_bits: Option<u32>,
    disabled_activity_types: Vec<u8>,
    disabled_instances: Vec<(u32, u8)>,
    saved_suppress_ambient: u8,
    applied_suppress_ambient: bool,
    saved_mission_flag: u8,
    applied_mission_flag: bool,
    added_player_activity_flags: u32,
    saved_all_script_areas_disabled: u8,
    applied_all_script_areas_disabled: bool,

    // Exact tracked set of 32-bit blip handles `(pool_idx << 8) | gen7` that
    // WE applied `BLIP_MODIFIER_HIDDEN` to.
    hidden_by_mp: HashSet<u32, FxBuildHasher>,

    // Incremental sweep scheduler & reused scratch buffers (zero steady-state allocs).
    last_sweep_start: Option<Instant>,
    sweep_active: bool,
    sweep_cursor: usize,
    cached_local_ped: u64,
    cached_waypoint_ptr: u64,
    cached_pin_positions: Vec<[f32; 3]>,
    cached_cat_by_handle: HashMap<u32, u32, FxBuildHasher>,
    cached_owner_by_handle: HashMap<u32, u32, FxBuildHasher>,
    scratch_instances: Vec<ScriptInstanceSlot>,

    counters: MissionLockCounters,
}

impl MissionLock<LiveGameBackend> {
    /// Creates a new `MissionLock` bound to the live game at `base` using RVAs
    /// resolved from `rvas` (falling back to S3 verified 1.0.2.1 constants).
    pub fn new(base: u64, rvas: &RvaTable, config: MissionLockConfig) -> Self {
        Self::with_backend(LiveGameBackend::new(base, rvas), config)
    }

    /// Updates `title_base` and re-resolves RVAs (e.g. after hot-reloading `rvas.json`).
    pub fn update_rvas(&mut self, base: u64, rvas: &RvaTable) {
        self.backend.update_rvas(base, rvas);
    }
}

impl<B: MissionBackend> MissionLock<B> {
    /// Creates a new `MissionLock` over a custom [`MissionBackend`].
    pub fn with_backend(backend: B, config: MissionLockConfig) -> Self {
        Self {
            backend,
            config,
            exempt_cb: None,
            active: false,
            baseline_mission_hash: None,
            saved_autosave_blocked: None,
            saved_activity_type_bits: None,
            disabled_activity_types: Vec::with_capacity(12),
            disabled_instances: Vec::new(),
            saved_suppress_ambient: 0,
            applied_suppress_ambient: false,
            saved_mission_flag: 0,
            applied_mission_flag: false,
            added_player_activity_flags: 0,
            saved_all_script_areas_disabled: 0,
            applied_all_script_areas_disabled: false,
            hidden_by_mp: HashSet::with_capacity_and_hasher(128, FxBuildHasher),
            last_sweep_start: None,
            sweep_active: false,
            sweep_cursor: 0,
            cached_local_ped: 0,
            cached_waypoint_ptr: 0,
            cached_pin_positions: Vec::with_capacity(8),
            cached_cat_by_handle: HashMap::with_capacity_and_hasher(256, FxBuildHasher),
            cached_owner_by_handle: HashMap::with_capacity_and_hasher(256, FxBuildHasher),
            scratch_instances: Vec::new(),
            counters: MissionLockCounters::default(),
        }
    }

    /// Registers a stored `exempt` callback (e.g. checking MP peer blip handles)
    /// used automatically by [`Self::enter`], [`Self::tick`], and [`Self::dump_blips`].
    pub fn set_exempt_callback(&mut self, cb: impl Fn(u32) -> bool + 'static) {
        self.exempt_cb = Some(Box::new(cb));
    }

    /// Removes any stored `exempt` callback.
    pub fn clear_exempt_callback(&mut self) {
        self.exempt_cb = None;
    }

    /// Returns `true` while MP mission lock is currently entered and active.
    #[inline]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Returns current diagnostic counters (hidden, restored, skipped, etc.).
    #[inline]
    pub fn counters(&self) -> MissionLockCounters {
        let mut c = self.counters;
        c.currently_hidden = self.hidden_by_mp.len();
        c
    }

    /// Resets cumulative diagnostic counters (does not affect tracked hidden handles).
    pub fn reset_counters(&mut self) {
        self.counters = MissionLockCounters::default();
    }

    /// Returns `true` if `handle` is currently tracked as hidden by `MissionLock`.
    #[inline]
    pub fn is_handle_hidden_by_mp(&self, handle: u32) -> bool {
        self.hidden_by_mp.contains(&handle)
    }

    /// Returns the number of handles currently tracked as hidden by `MissionLock`.
    #[inline]
    pub fn hidden_handles_len(&self) -> usize {
        self.hidden_by_mp.len()
    }

    /// Returns the saved pre-MP activity-type bitset (`0x07BD6178`), if entered.
    #[inline]
    pub const fn saved_activity_type_bits(&self) -> Option<u32> {
        self.saved_activity_type_bits
    }

    /// Returns the current incremental sweep slot cursor.
    #[inline]
    pub const fn sweep_cursor(&self) -> usize {
        self.sweep_cursor
    }

    /// Returns `true` if an incremental sweep pass is currently in flight.
    #[inline]
    pub const fn is_sweep_in_progress(&self) -> bool {
        self.sweep_active
    }

    /// Returns a reference to the active configuration.
    #[inline]
    pub const fn config(&self) -> &MissionLockConfig {
        &self.config
    }

    /// Returns a mutable reference to the active configuration.
    #[inline]
    pub fn config_mut(&mut self) -> &mut MissionLockConfig {
        &mut self.config
    }

    /// Returns a reference to the underlying backend.
    #[inline]
    pub const fn backend(&self) -> &B {
        &self.backend
    }

    /// Returns a mutable reference to the underlying backend.
    #[inline]
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Captures the free-roam baseline value returned by
    /// `get_active_mission_hash()` once at boot so a stale completed-mission
    /// profile stat hash does not falsely block [`Self::can_join`] (mirrors
    /// `src/hook.rs:28614-28639`).
    pub fn capture_mission_baseline(&mut self, gt: &GameThread) -> u32 {
        let h = self.backend.get_active_mission_hash(gt);
        self.baseline_mission_hash = Some(h);
        h
    }

    /// Pre-join guard (S3 §4.2 Phase 0): refuses MP join while a single-player
    /// mission is actively running.
    ///
    /// Checks both `g_bOnMission` (`0x09E40E38`, when not already set by this
    /// `MissionLock`) and `get_active_mission_hash()` (`0x0289E1E0`, accounting
    /// for any baseline captured via [`Self::capture_mission_baseline`]).
    pub fn can_join(&self, gt: &GameThread) -> Result<(), &'static str> {
        if !self.applied_mission_flag && self.backend.read_on_mission_flag().unwrap_or(0) != 0 {
            return Err(ERR_MISSION_ACTIVE);
        }
        let active_hash = self.backend.get_active_mission_hash(gt);
        if active_hash != 0 {
            let matches_freeroam_baseline = matches!(
                self.baseline_mission_hash,
                Some(base_h) if base_h != 0 && base_h == active_hash
            );
            if !matches_freeroam_baseline {
                return Err(ERR_MISSION_ACTIVE);
            }
        }
        Ok(())
    }

    /// Enters MP mission lock (S3 §4.2 Phase 1) using the stored exempt
    /// callback (if any) and `Instant::now()`.
    ///
    /// Idempotent: calling `enter()` when already active is a safe no-op that
    /// preserves all originally saved pre-MP values.
    pub fn enter(&mut self, gt: &GameThread) {
        self.enter_at(gt, Instant::now());
    }

    /// Enters MP mission lock anchored at an explicit timestamp `now`
    /// (useful for deterministic timing in tests).
    pub fn enter_at(&mut self, gt: &GameThread, now: Instant) {
        let cb = self.exempt_cb.take();
        self.enter_with_exempt(gt, now, |h| cb.as_ref().is_some_and(|f| f(h)));
        self.exempt_cb = cb;
    }

    /// Enters MP mission lock with a per-call non-`'static` `exempt` predicate.
    pub fn enter_with_exempt<F>(&mut self, gt: &GameThread, now: Instant, mut exempt: F)
    where
        F: FnMut(u32) -> bool,
    {
        if self.active {
            return;
        }

        // 1. Lock autosave FIRST so no SP save can be written while MP state is active.
        self.saved_autosave_blocked = None;
        if self.config.block_autosave {
            self.saved_autosave_blocked = self.backend.read_autosave_blocked();
            let _ = self.backend.write_autosave_blocked(1);
        }

        // 2. Save activity-type bitset (`0x07BD6178`) and disable only the
        // currently-enabled bits in `blocked_activity_type_mask & 0x1EFC`.
        let cur_bits = self.backend.read_activity_type_bits(gt);
        self.saved_activity_type_bits = cur_bits;
        self.disabled_activity_types.clear();
        let target_mask = self.config.blocked_activity_type_mask & ACTIVITY_TYPE_TOGGLEABLE_MASK;
        if let Some(bits) = cur_bits {
            for t in 2u8..=12u8 {
                let bit = 1u32 << t;
                if (target_mask & bit) != 0 && (bits & bit) != 0 {
                    self.backend.set_activity_type_enabled(gt, t, false);
                    self.disabled_activity_types.push(t);
                }
            }
        }

        // 2b. Optional companion: per-instance disable on `g_ScriptInstancePool`.
        self.disabled_instances.clear();
        if self.config.disable_script_instances {
            self.disable_active_script_instances(gt);
        }

        // 3. Suppress ambient events (`EVENT::_SET_SUPPRESS_AMBIENT_EVENTS`).
        self.applied_suppress_ambient = false;
        if self.config.suppress_ambient_events {
            self.saved_suppress_ambient = self.backend.read_suppress_ambient_events().unwrap_or(0);
            self.backend.set_suppress_ambient_events(gt, true);
            self.applied_suppress_ambient = true;
        }

        // 4. Optional secondary gates (all OFF by default until verified in S3 T3/T5).
        self.applied_mission_flag = false;
        if self.config.use_set_mission_flag {
            self.saved_mission_flag = self.backend.read_on_mission_flag().unwrap_or(0);
            self.backend.set_mission_flag(gt, true);
            self.applied_mission_flag = true;
        }

        self.added_player_activity_flags = 0;
        if self.config.block_player_activity_flags_mask != 0 {
            let prev = self.backend.read_player_activity_flags().unwrap_or(0);
            let added = self.config.block_player_activity_flags_mask & !prev;
            if added != 0 {
                self.backend.block_player_activity_flags(gt, added);
                self.added_player_activity_flags = added;
            }
        }

        self.applied_all_script_areas_disabled = false;
        if self.config.use_disable_all_script_areas_fallback {
            self.saved_all_script_areas_disabled = self
                .backend
                .read_all_script_areas_disabled()
                .unwrap_or(0);
            self.backend.set_all_script_areas_disabled(gt, true);
            self.applied_all_script_areas_disabled = true;
        }

        // 5. Mark active and run an immediate full blip sweep so mission blips
        // vanish on the very first MP frame (S3 §4.2 Phase 1 step 3).
        self.active = true;
        self.sweep_active = false;
        self.sweep_cursor = 0;
        self.last_sweep_start = Some(now);

        if let Some(slab) = self.backend.revalidate_blip_slab() {
            self.refresh_sweep_snapshots();
            self.prune_hidden_against_slab(&slab);
            for slot in 0..slab.max_count {
                let _ = self.process_blip_slot(gt, &slab, slot, &mut exempt);
            }
            self.counters.sweeps_completed += 1;
        }
    }

    /// Per-frame MP tick using a fresh default [`FrameBudget`] and any stored
    /// exempt callback. Schedules incremental blip sweeps every
    /// `config.sweep_interval` (~300 ms).
    pub fn tick(&mut self, gt: &GameThread, now: Instant) {
        let mut budget = FrameBudget::start_frame();
        self.tick_with_budget(gt, now, &mut budget);
    }

    /// Per-frame MP tick bounded by the caller's [`FrameBudget`], using any
    /// stored exempt callback.
    pub fn tick_with_budget(
        &mut self,
        gt: &GameThread,
        now: Instant,
        budget: &mut FrameBudget,
    ) {
        let cb = self.exempt_cb.take();
        self.tick_with_exempt(gt, now, budget, |h| cb.as_ref().is_some_and(|f| f(h)));
        self.exempt_cb = cb;
    }

    /// Per-frame MP tick bounded by `budget` with a per-call non-`'static`
    /// `exempt` predicate.
    pub fn tick_with_exempt<F>(
        &mut self,
        gt: &GameThread,
        now: Instant,
        budget: &mut FrameBudget,
        mut exempt: F,
    ) where
        F: FnMut(u32) -> bool,
    {
        if !self.active {
            return;
        }

        // P0 (~3 ns): Re-assert autosave guard if any script cleared it.
        if self.config.block_autosave && self.backend.read_autosave_blocked() == Some(0) {
            let _ = self.backend.write_autosave_blocked(1);
        }

        // Respect P1 frame budget before starting or continuing a sweep slice.
        if !budget.allow_p1() || budget.overrun() {
            budget.record_deferred();
            return;
        }

        if !self.sweep_active {
            let due = match self.last_sweep_start {
                None => true,
                Some(last) => now.saturating_duration_since(last) >= self.config.sweep_interval,
            };
            if !due {
                return;
            }

            self.last_sweep_start = Some(now);
            let Some(slab) = self.backend.revalidate_blip_slab() else {
                // Pool unavailable: still prune via fallback lookup if needed.
                self.prune_hidden_via_lookup(gt);
                return;
            };
            self.prune_hidden_against_slab(&slab);
            self.refresh_sweep_snapshots();
            self.sweep_cursor = 0;
            self.sweep_active = true;
        }

        let Some(slab) = self.backend.revalidate_blip_slab() else {
            self.sweep_active = false;
            self.sweep_cursor = 0;
            return;
        };

        let slots_budget = self.config.slots_per_frame.max(1);
        let hide_cap = self.config.max_hide_ops_per_frame.max(1);
        let mut slots_visited = 0usize;
        let mut hide_ops = 0usize;

        while self.sweep_cursor < slab.max_count
            && slots_visited < slots_budget
            && hide_ops < hide_cap
        {
            if !budget.allow_p1() || budget.overrun() {
                budget.record_deferred();
                return;
            }
            let slot = self.sweep_cursor;
            self.sweep_cursor += 1;
            slots_visited += 1;

            if self.process_blip_slot(gt, &slab, slot, &mut exempt) {
                hide_ops += 1;
            }
        }

        if self.sweep_cursor >= slab.max_count {
            self.sweep_active = false;
            self.sweep_cursor = 0;
            self.counters.sweeps_completed += 1;
            if self.config.disable_script_instances && budget.allow_p1() {
                self.disable_active_script_instances(gt);
            }
        }
    }

    /// Leaves MP mission lock (S3 §4.2 Phase 3), restoring ONLY the modifiers
    /// we added and every saved engine flag/bitset.
    ///
    /// Idempotent: double `leave()` is safe; `leave()` without `enter()` is a
    /// complete no-op.
    pub fn leave(&mut self, gt: &GameThread) {
        if !self.active {
            return;
        }

        // Revalidate slab once so liveness/generation checks during restore are fast.
        let _ = self.backend.revalidate_blip_slab();

        // 1. Remove ONLY the `BLIP_MODIFIER_HIDDEN` modifiers we added (skipping
        // destroyed or generation-recycled handles).
        for handle in self.hidden_by_mp.drain() {
            if self.backend.is_blip_handle_live(gt, handle) {
                let _ = self
                    .backend
                    .blip_remove_modifier(gt, handle, BLIP_MODIFIER_HIDDEN);
                self.counters.restored += 1;
            } else {
                self.counters.pruned += 1;
            }
        }

        // 2. Restore per-instance disables (if enabled).
        for (inst_handle, prev_enabled) in self.disabled_instances.drain(..) {
            self.backend
                .set_instance_enabled(gt, inst_handle, prev_enabled != 0);
        }

        // 3. Re-enable ONLY the activity types we actually disabled.
        for t in self.disabled_activity_types.drain(..) {
            self.backend.set_activity_type_enabled(gt, t, true);
        }
        self.saved_activity_type_bits = None;

        // 4. Restore ambient events suppression.
        if self.applied_suppress_ambient {
            self.backend
                .set_suppress_ambient_events(gt, self.saved_suppress_ambient != 0);
            self.applied_suppress_ambient = false;
        }

        // 5. Restore optional secondary gates (only if we applied them).
        if self.applied_mission_flag {
            self.backend
                .set_mission_flag(gt, self.saved_mission_flag != 0);
            self.applied_mission_flag = false;
        }
        if self.added_player_activity_flags != 0 {
            self.backend
                .unlock_player_activity_flags(gt, self.added_player_activity_flags);
            self.added_player_activity_flags = 0;
        }
        if self.applied_all_script_areas_disabled {
            self.backend
                .set_all_script_areas_disabled(gt, self.saved_all_script_areas_disabled != 0);
            self.applied_all_script_areas_disabled = false;
        }

        // 6. Restore `g_autosave_blocked` LAST (after all game state is restored).
        if let Some(prev) = self.saved_autosave_blocked.take() {
            let _ = self.backend.write_autosave_blocked(prev);
        }

        self.sweep_active = false;
        self.sweep_cursor = 0;
        self.last_sweep_start = None;
        self.active = false;
    }

    /// Dumps every live, non-`pending_delete` blip in `g_CBlipPool` with its
    /// radar category, style/priority/sprite hashes, owning script hash,
    /// attached entity, coordinates, and classification decision (for S3 Test T1).
    pub fn dump_blips(&mut self, gt: &GameThread) -> Vec<BlipInfo> {
        let cb = self.exempt_cb.take();
        let out = self.dump_blips_with_exempt(gt, |h| cb.as_ref().is_some_and(|f| f(h)));
        self.exempt_cb = cb;
        out
    }

    /// Variant of [`Self::dump_blips`] taking a per-call non-`'static` `exempt`
    /// predicate.
    pub fn dump_blips_with_exempt<F>(&mut self, gt: &GameThread, mut exempt: F) -> Vec<BlipInfo>
    where
        F: FnMut(u32) -> bool,
    {
        let Some(slab) = self.backend.revalidate_blip_slab() else {
            return Vec::new();
        };

        let local_ped = self.backend.read_local_player_ped();
        let waypoint_ptr = self.backend.read_waypoint_blip_ptr();
        let mut pins = Vec::with_capacity(8);
        self.backend.read_player_pin_positions(&mut pins);
        let mut cats = HashMap::with_capacity_and_hasher(128, FxBuildHasher);
        self.backend.snapshot_category_map(&mut cats);
        let mut owners = HashMap::with_capacity_and_hasher(128, FxBuildHasher);
        self.backend.snapshot_script_blip_owners(&mut owners);

        let ctx = BlipClassificationContext {
            local_player_ped: local_ped,
            waypoint_blip_ptr: waypoint_ptr,
            player_pin_positions: &pins,
        };

        let mut out = Vec::new();
        for slot in 0..slab.max_count {
            let Some(fl) = slab.read_slot_flags(slot) else {
                continue;
            };
            if !slab.is_flags_live(fl) {
                continue;
            }
            if slab.read_field_at_slot::<u8>(slot, OFF_CBLIP_PENDING_DELETE) != Some(0) {
                continue;
            }
            let Some(cblip_ptr) = slab.entity_ptr(slot).map(|p| p as u64) else {
                continue;
            };
            let handle = slab
                .read_field_at_slot::<u32>(slot, OFF_CBLIP_HANDLE)
                .unwrap_or(0);
            if handle == 0 {
                continue;
            }
            let generation = extract_blip_gen(fl);
            let primary_style_hash = slab
                .read_field_at_slot::<u32>(slot, OFF_CBLIP_PRIMARY_STYLE_HASH)
                .unwrap_or(0);
            let priority_type_hash = slab
                .read_field_at_slot::<u32>(slot, OFF_CBLIP_PRIORITY_TYPE_HASH)
                .unwrap_or(0);
            let visual_flags = slab
                .read_field_at_slot::<u16>(slot, OFF_CBLIP_VISUAL_FLAGS)
                .unwrap_or(0);
            let priority_rank = slab
                .read_field_at_slot::<u8>(slot, OFF_CBLIP_PRIORITY_RANK)
                .unwrap_or(0);
            let layer_index = slab
                .read_field_at_slot::<u8>(slot, OFF_CBLIP_LAYER_INDEX)
                .unwrap_or(0);
            let target_ptr = slab
                .read_field_at_slot::<u64>(slot, OFF_CBLIP_TARGET)
                .unwrap_or(0);

            let sprite_hash = cblip_read_sprite_hash(&slab, slot);
            let applied_hashes = cblip_read_applied_hashes(&slab, slot);
            let has_hidden_modifier = applied_hashes.contains(&BLIP_MODIFIER_HIDDEN);

            let attached_entity = if (target_ptr as usize) >= USER_MIN_ADDR {
                self.backend.resolve_target_entity(gt, target_ptr)
            } else {
                0
            };
            let world_pos = self.backend.read_blip_world_pos(
                gt,
                target_ptr,
                attached_entity,
                self.config.query_non_entity_blip_coords,
            );
            let category_id = cats.get(&handle).copied();
            let owner_script_hash = owners.get(&handle).copied().unwrap_or(0);

            let input = BlipClassificationInput {
                handle,
                cblip_ptr,
                primary_style_hash,
                priority_type_hash,
                category_id,
                owner_script_hash,
                attached_entity,
                world_pos,
            };
            let decision = classify_blip(&input, &ctx, &self.config, exempt(handle));

            out.push(BlipInfo {
                handle,
                pool_index: slot as u32,
                generation,
                cblip_ptr,
                category_id,
                primary_style_hash,
                priority_type_hash,
                visual_flags,
                priority_rank,
                layer_index,
                sprite_hash,
                owner_script_hash,
                attached_entity,
                world_pos,
                applied_hashes,
                has_hidden_modifier,
                hidden_by_mp: self.hidden_by_mp.contains(&handle),
                decision,
            });
        }
        out
    }

    // -----------------------------------------------------------------------
    // Internal sweep helpers
    // -----------------------------------------------------------------------

    fn refresh_sweep_snapshots(&mut self) {
        self.cached_local_ped = self.backend.read_local_player_ped();
        self.cached_waypoint_ptr = self.backend.read_waypoint_blip_ptr();
        self.backend
            .read_player_pin_positions(&mut self.cached_pin_positions);
        self.backend
            .snapshot_category_map(&mut self.cached_cat_by_handle);
        self.backend
            .snapshot_script_blip_owners(&mut self.cached_owner_by_handle);
    }

    fn prune_hidden_against_slab(&mut self, slab: &PoolSlab) {
        let before = self.hidden_by_mp.len();
        self.hidden_by_mp
            .retain(|&h| slab_is_blip_handle_live(slab, h));
        let removed = before.saturating_sub(self.hidden_by_mp.len());
        self.counters.pruned += removed as u64;
    }

    fn prune_hidden_via_lookup(&mut self, gt: &GameThread) {
        let before = self.hidden_by_mp.len();
        let backend = &self.backend;
        self.hidden_by_mp
            .retain(|&h| backend.is_blip_handle_live(gt, h));
        let removed = before.saturating_sub(self.hidden_by_mp.len());
        self.counters.pruned += removed as u64;
    }

    fn disable_active_script_instances(&mut self, gt: &GameThread) {
        self.backend
            .collect_enabled_script_instances(&mut self.scratch_instances);
        for i in 0..self.scratch_instances.len() {
            let slot = self.scratch_instances[i];
            if slot.enabled == 0 {
                continue;
            }
            if !self
                .disabled_instances
                .iter()
                .any(|&(h, _)| h == slot.handle)
            {
                self.backend.set_instance_enabled(gt, slot.handle, false);
                self.disabled_instances.push((slot.handle, slot.enabled));
            }
        }
    }

    /// Inspects one `g_CBlipPool` slot and applies `BLIP_MODIFIER_HIDDEN` if
    /// classified as `Hide`. Returns `true` if a native hide call was issued.
    fn process_blip_slot<F>(
        &mut self,
        gt: &GameThread,
        slab: &PoolSlab,
        slot: usize,
        exempt: &mut F,
    ) -> bool
    where
        F: FnMut(u32) -> bool,
    {
        let Some(fl) = slab.read_slot_flags(slot) else {
            return false;
        };
        if !slab.is_flags_live(fl) {
            return false;
        }
        if slab.read_field_at_slot::<u8>(slot, OFF_CBLIP_PENDING_DELETE) != Some(0) {
            return false;
        }
        let handle = slab
            .read_field_at_slot::<u32>(slot, OFF_CBLIP_HANDLE)
            .unwrap_or(0);
        if handle == 0 {
            return false;
        }
        // Reject inconsistent slot/generation encoding (mid-construction slot).
        let (h_idx, h_gen) = decode_blip_handle(handle);
        if h_idx != slot || h_gen != extract_blip_gen(fl) {
            return false;
        }
        let Some(cblip_ptr) = slab.entity_ptr(slot).map(|p| p as u64) else {
            return false;
        };

        // Fast-path exempt check before reading additional fields.
        let is_exempt = exempt(handle);
        if is_exempt {
            self.counters.skipped += 1;
            return false;
        }

        let primary_style_hash = slab
            .read_field_at_slot::<u32>(slot, OFF_CBLIP_PRIMARY_STYLE_HASH)
            .unwrap_or(0);
        let priority_type_hash = slab
            .read_field_at_slot::<u32>(slot, OFF_CBLIP_PRIORITY_TYPE_HASH)
            .unwrap_or(0);
        let target_ptr = slab
            .read_field_at_slot::<u64>(slot, OFF_CBLIP_TARGET)
            .unwrap_or(0);
        let attached_entity = if (target_ptr as usize) >= USER_MIN_ADDR {
            self.backend.resolve_target_entity(gt, target_ptr)
        } else {
            0
        };

        // Only query world coordinates if active pins exist AND the blip isn't
        // already kept by local-player / waypoint-style / waypoint-ptr checks.
        let already_known_keep = (self.cached_local_ped != 0
            && attached_entity == self.cached_local_ped)
            || primary_style_hash == BLIP_STYLE_WAYPOINT
            || (self.cached_waypoint_ptr != 0 && cblip_ptr == self.cached_waypoint_ptr);
        let world_pos = if !already_known_keep && !self.cached_pin_positions.is_empty() {
            self.backend.read_blip_world_pos(
                gt,
                target_ptr,
                attached_entity,
                self.config.query_non_entity_blip_coords,
            )
        } else {
            None
        };

        let input = BlipClassificationInput {
            handle,
            cblip_ptr,
            primary_style_hash,
            priority_type_hash,
            category_id: self.cached_cat_by_handle.get(&handle).copied(),
            owner_script_hash: self
                .cached_owner_by_handle
                .get(&handle)
                .copied()
                .unwrap_or(0),
            attached_entity,
            world_pos,
        };
        let ctx = BlipClassificationContext {
            local_player_ped: self.cached_local_ped,
            waypoint_blip_ptr: self.cached_waypoint_ptr,
            player_pin_positions: &self.cached_pin_positions,
        };

        if classify_blip(&input, &ctx, &self.config, false).should_keep() {
            self.counters.skipped += 1;
            return false;
        }

        // Pre-check `CBlip + 0x44/+0x48` for `BLIP_MODIFIER_HIDDEN` (`0xB946AEF0`).
        let already_hidden_in_engine = cblip_has_applied_hash(slab, slot, BLIP_MODIFIER_HIDDEN);
        let already_tracked = self.hidden_by_mp.contains(&handle);

        if already_hidden_in_engine {
            if !already_tracked {
                // The game itself hid this blip — do NOT record it in `hidden_by_mp`
                // so `leave()` leaves it hidden!
                self.counters.skipped += 1;
                self.counters.skipped_already_hidden += 1;
            }
            return false;
        }

        // Apply `BLIP_MODIFIER_HIDDEN` (`0xB946AEF0`) via `0x044F8BA0`.
        let ok = self
            .backend
            .blip_add_modifier(gt, handle, BLIP_MODIFIER_HIDDEN);
        if ok || cblip_has_applied_hash(slab, slot, BLIP_MODIFIER_HIDDEN) {
            if already_tracked {
                self.counters.rehidden += 1;
            } else {
                self.hidden_by_mp.insert(handle);
            }
            self.counters.hidden += 1;
        }
        true
    }
}

#[cfg(test)]
mod tests;
