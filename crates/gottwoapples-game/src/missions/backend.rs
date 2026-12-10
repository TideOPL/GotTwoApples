//! Verified 1.0.2.1 RVA constants, low-level engine memory walkers, and the
//! [`MissionBackend`] abstraction for [`crate::missions::MissionLock`].
//!
//! All addresses and struct layouts are sourced from
//! `docs/research/mp2/s3-missions-blips.md` (GTA VI Xbox Series `1.0.2.1`,
//! `game_scarlett_master.exe`) and resolved via
//! `rvas.get("key").unwrap_or(CONST)` without modifying `config/rvas.json`.

use std::collections::HashMap;

use crate::entity::{GameThread, Vec4A, read_position_veh};
use crate::mem::{
    PoolLoadError, PoolLoadFailureKind, PoolSlab, PoolSlabDiscovery, USER_MAX_ADDR, USER_MIN_ADDR,
    veh_read, veh_write,
};
use crate::pools::FxBuildHasher;
use crate::rva::RvaTable;

// ---------------------------------------------------------------------------
// Verified 1.0.2.1 RVAs (source: docs/research/mp2/s3-missions-blips.md)
// ---------------------------------------------------------------------------

/// Real `CBlip` `fwBasePool*` (`g_CBlipPool`).
///
/// Source: S3 §1.1 & §4.3A (`CBlipPool_lookup` `0x00C1A900`, `CBlip_ctor` `0x02A58430`).
/// **CRITICAL:** Do NOT use `config/rvas.json`'s `"blip_pool"` (`0x09E576C8`),
/// which is a spatial map-entity/route structure rather than the `CBlip` pool.
pub const RVA_CBLIP_POOL: u64 = 0x07BC_6828;

/// Global `CBlipManager*` (`+0xB38` active radar blip bitset).
/// Source: S3 §4.3A (`0x00C1A840`, `0x05856CF6`).
pub const RVA_BLIP_MANAGER: u64 = 0x0999_ABD0;

/// Global radar category map `SwissTable<u32, atArray<u32>>*` (16-slot groups,
/// stride `0x190`). Source: S3 §1.3 & §4.3A (`0x044F5143`, `0x01B962C0`).
pub const RVA_BLIP_CATEGORY_MAP: u64 = 0x09E2_4DC0;

/// `blip_lookup_handle(handle: u32) -> *mut CBlip` (`scrThread`-free).
/// Source: S3 §1.1 & §4.3A (`config/rvas.json:1032`).
pub const RVA_BLIP_LOOKUP_HANDLE: u64 = 0x0154_46D0;

/// `MAP::BLIP_ADD_MODIFIER` impl `fn(handle: u32, mod_hash: u32) -> u8`
/// (`scrThread`-free; handles entity `CBlipComponent` and coords/area blips).
/// Source: S3 §2.2 & §4.3A (called by handler `0x044BC2F0` at `0x044BC316`).
pub const RVA_BLIP_ADD_MODIFIER_IMPL: u64 = 0x044F_8BA0;

/// `MAP::BLIP_REMOVE_MODIFIER` impl `fn(handle: u32, mod_hash: u32) -> u8`.
/// **CRITICAL:** `scrThread`-free ONLY when `mod_hash != 0`! Passing `0`
/// branches to `GetCurrentGtaScriptHandler` (`0x00A54D90`) and reads TLS.
/// Source: S3 §2.2 & §4.3A (called by handler `0x044BC550` at `0x044BC576`).
pub const RVA_BLIP_REMOVE_MODIFIER_IMPL: u64 = 0x044F_88B0;

/// `CBlipTarget` entity RTTI check `fn(target: u64) -> u64` (`scrThread`-free).
/// Source: S3 §1.2 & §4.3A (called by `0x044F8974` before `0x0534B3E0`).
pub const RVA_CBLIP_TARGET_IS_ENTITY: u64 = 0x05E5_38F0;

/// `CBlipTargetEntity` entity resolver `fn(target: u64) -> *mut CEntity`
/// (`scrThread`-free). Source: S3 §1.2 & §4.3A (13 E8 callers).
pub const RVA_CBLIP_TARGET_GET_ENTITY: u64 = 0x0534_B3E0;

/// Local player `CPed*` global. Source: `config/rvas.json:5`, S3 §1.5.
pub const RVA_LOCAL_PLAYER_PED: u64 = 0x0AB5_6E38;

/// Active waypoint `CBlip*` pointer global. Source: `config/rvas.json:84`, S3 §1.5.
pub const RVA_WAYPOINT_BLIP_PTR: u64 = 0x09DD_7D80;

/// Primary pause-map waypoint active byte (`!= 0 && != 0xFF`). Source: `config/rvas.json:38`.
pub const RVA_WAYPOINT_ACTIVE: u64 = 0x09DD_7D4D;

/// Primary pause-map waypoint `[f32; 4]` world coords. Source: `config/rvas.json:39`, S3 §1.5.
pub const RVA_WAYPOINT_POS: u64 = 0x09DD_7D60;

/// User-placed waypoint pin active byte. Source: `config/rvas.json:82`.
pub const RVA_WAYPOINT_PIN_ACTIVE: u64 = 0x09DD_7D8D;

/// User-placed waypoint pin `[f32; 4]` world coords. Source: `config/rvas.json:83`, S3 §1.5.
pub const RVA_WAYPOINT_PIN_POS: u64 = 0x09DD_7DC0;

/// Pause-map marker active ID (`u32 != 0`). Source: `config/rvas.json:161`.
pub const RVA_MAP_MARKER_ACTIVE_ID: u64 = 0x076C_FF60;

/// Pause-map marker `[f32; 4]` world coords. Source: `config/rvas.json:162`, S3 §1.5.
pub const RVA_MAP_MARKER_POS: u64 = 0x076C_FF70;

/// Alternate map pin active byte. Source: `config/rvas.json:163`.
pub const RVA_MAP_PIN_ALT_ACTIVE: u64 = 0x076D_4D40;

/// Alternate map pin `[f32; 4]` world coords. Source: `config/rvas.json:164`, S3 §1.5.
pub const RVA_MAP_PIN_ALT_POS: u64 = 0x076D_4D50;

/// Global `atArray<GtaThread*>` (`g_scr_threads`). Source: `config/rvas.json:123`, S3 §1.4.
pub const RVA_SCR_THREADS: u64 = 0x09DF_7858;

/// Read-only active mission stat hash getter `fn() -> u32`.
/// Source: `config/rvas.json:805`, `src/hook.rs:28615`.
pub const RVA_GET_ACTIVE_MISSION_HASH: u64 = 0x0289_E1E0;

/// Autosave blocker byte (`1` = autosave blocked). Checked by
/// `MISC::_REQUEST_AUTO_SAVE` (`0x04481C60`) and `autosave_check` (`0x044817F0`).
/// Source: S3 §3.1C & §4.3B.
pub const RVA_AUTOSAVE_BLOCKED: u64 = 0x09DF_77C0;

/// Global `CScriptInstanceManager` enabled activity-type bitset (`u32[]`).
/// Toggleable bits are masked by [`ACTIVITY_TYPE_TOGGLEABLE_MASK`] (`0x1EFC`).
/// Source: S3 §3.1A & §4.3B.
pub const RVA_ACTIVITY_TYPE_ENABLED_BITS: u64 = 0x07BD_6178;

/// `get_activity_type_enabled(activity_type: u8) -> u8` (`scrThread`-free).
/// Source: S3 §3.1A & §4.2 (`0x004DA930`).
pub const RVA_GET_ACTIVITY_TYPE_ENABLED: u64 = 0x004D_A930;

/// `MISC::_SET_ACTIVITY_TYPE_ENABLED(activity_type: u8, enabled: u8)`
/// (`scrThread`-free; rejects `activity_type < 2`).
/// Source: S3 §3.1A & §4.3B (`0x01E44FB0`).
pub const RVA_SET_ACTIVITY_TYPE_ENABLED: u64 = 0x01E4_4FB0;

/// Global `fwBasePool*` of active script-launcher instances (`inst+0x50` = enabled).
/// Source: S3 §3.1A & §4.3B (`0x0A922EC8`).
pub const RVA_SCRIPT_INSTANCE_POOL: u64 = 0x0A92_2EC8;

/// `MISC::_SET_INSTANCE_ENABLED(inst_handle: u32, enabled: u8)` (`scrThread`-free).
/// Source: S3 §3.1A & §4.3B (`0x015A47D0`).
pub const RVA_SET_INSTANCE_ENABLED: u64 = 0x015A_47D0;

/// Global `g_bOnMission` byte (`1` = on mission). Written by `MISC::SET_MISSION_FLAG`.
/// Source: S3 §3.1B & §4.3B (`0x09E40E38`).
pub const RVA_ON_MISSION_FLAG: u64 = 0x09E4_0E38;

/// `MISC::SET_MISSION_FLAG(on_mission: u8)` (`scrThread`-free).
/// Source: S3 §3.1B & §4.3B (`0x03E95DE0`).
pub const RVA_SET_MISSION_FLAG: u64 = 0x03E9_5DE0;

/// Global ambient-events suppression byte written by `0x03C23730`.
/// Source: S3 §3.1D & §4.3B (`0x092C740B`).
pub const RVA_SUPPRESS_AMBIENT_EVENTS_FLAG: u64 = 0x092C_740B;

/// `EVENT::_SET_SUPPRESS_AMBIENT_EVENTS(suppress: u8)` (`scrThread`-free).
/// Source: S3 §3.1D & §4.3B (`0x03C23730`).
pub const RVA_SET_SUPPRESS_AMBIENT_EVENTS: u64 = 0x03C2_3730;

/// Global manager holding player activity block flags at `[+0x178]` (`g_rel_temp_mgr`).
/// Source: `config/rvas.json:130`, S3 §3.1D & §4.3B (`0x0A94B7A8`).
pub const RVA_REL_TEMP_MGR: u64 = 0x0A94_B7A8;

/// `PLAYER::_BLOCK_PLAYER_ACTIVITY_FLAGS(mask: u32)` (`scrThread`-free).
/// ORs `mask` into `[0x0A94B7A8]+0x178`. Source: S3 §3.1D & §4.3B (`0x028535D0`).
pub const RVA_BLOCK_PLAYER_ACTIVITY_FLAGS: u64 = 0x0285_35D0;

/// `PLAYER::_UNLOCK_PLAYER_ACTIVITY_FLAGS(mask: u32)` (`scrThread`-free).
/// ANDs `!mask` into `[0x0A94B7A8]+0x178`. Source: S3 §3.1D & §4.3B (`0x028535F0`).
pub const RVA_UNLOCK_PLAYER_ACTIVITY_FLAGS: u64 = 0x0285_35F0;

/// Global `g_bAllScriptAreasDisabled` byte (fallback only).
/// Source: S3 §3.1E & §4.3B (`0x0751AA90`).
pub const RVA_ALL_SCRIPT_AREAS_DISABLED: u64 = 0x0751_AA90;

/// `MISC::_SET_ALL_SCRIPT_AREAS_DISABLED(disabled: u8)` (`scrThread`-free, fallback only).
/// Source: S3 §3.1E & §4.3B (`0x03C1DC60`).
pub const RVA_SET_ALL_SCRIPT_AREAS_DISABLED: u64 = 0x03C1_DC60;

// ---------------------------------------------------------------------------
// Verified Hashes, Bitmasks, and Struct Offsets (source: S3 §1–§3)
// ---------------------------------------------------------------------------

/// `joaat("BLIP_MODIFIER_HIDDEN")`, hardcoded in `game_scarlett_master.exe`
/// (`0x055BE6D0`, `0x052C6F90`, `0x039839BE`, `0x05A6EDCD`). Source: S3 §2.2.
pub const BLIP_MODIFIER_HIDDEN: u32 = 0xB946_AEF0;

/// `BLIP_STYLE_WAYPOINT` (`primary_style_hash` for player waypoints). Source: S3 §1.2, §1.5.
pub const BLIP_STYLE_WAYPOINT: u32 = 0x85C4_987B;

/// `BLIP_STYLE_OBJECTIVE` (`primary_style_hash` for mission objectives). Source: S3 §1.2, §1.5.
pub const BLIP_STYLE_OBJECTIVE: u32 = 0x1857_A152;

/// `BLIP_STYLE_ENEMY` (`primary_style_hash`). Source: S3 §1.2.
pub const BLIP_STYLE_ENEMY: u32 = 0x318C_617C;

/// `BLIP_STYLE_PICKUP` (`primary_style_hash`). Source: S3 §1.2.
pub const BLIP_STYLE_PICKUP: u32 = 0xEC97_2124;

/// `BLIP_STYLE_RADIUS` (`primary_style_hash`). Source: S3 §1.2.
pub const BLIP_STYLE_RADIUS: u32 = 0xB38A_23C0;

/// Co-op player blip style hash. Source: `config/rvas.json:231`, S3 §1.2, §1.5.
pub const BLIP_STYLE_COOP_PLAYER: u32 = 0x4849_BA91;

/// Co-op fallback blip style hash. Source: `config/rvas.json:232`, S3 §1.5.
pub const BLIP_STYLE_COOP_FALLBACK: u32 = 0xFAAB_68A9;

/// Exact toggleable `activity_type` mask verified at `0x052D2E40`:
/// bits `{2, 3, 4, 5, 6, 7, 9, 10, 11, 12}`. Source: S3 §3.1A.
pub const ACTIVITY_TYPE_TOGGLEABLE_MASK: u32 = 0x1EFC;

/// Exact 8 radar category IDs queried by `MAP::_GET_RADAR_BLIPS_BY_CATEGORY`
/// (`0x044F5130`). Source: S3 §1.3.
pub const RADAR_CATEGORY_IDS: [u32; 8] = [0, 1, 2, 3, 4, 5, 6, 0xC];

/// `CBlip` struct offsets inside `g_CBlipPool` (`0x07BC6828`). Source: S3 §1.2.
pub const OFF_CBLIP_APPLIED_HASHES_CAP: usize = 0x40;
pub const OFF_CBLIP_APPLIED_HASHES_COUNT: usize = 0x44;
pub const OFF_CBLIP_APPLIED_HASHES_DATA: usize = 0x48;
pub const OFF_CBLIP_PRIMARY_STYLE_HASH: usize = 0x88;
pub const OFF_CBLIP_TARGET: usize = 0xB0;
pub const OFF_CBLIP_PRIORITY_TYPE_HASH: usize = 0x110;
pub const OFF_CBLIP_VISUAL_FLAGS: usize = 0x114;
pub const OFF_CBLIP_PRIORITY_RANK: usize = 0x119;
pub const OFF_CBLIP_LAYER_INDEX: usize = 0x11A;
pub const OFF_CBLIP_SPRITE_OVERRIDE: usize = 0x128;
pub const OFF_CBLIP_HANDLE: usize = 0x140;
pub const OFF_CBLIP_POOL_INDEX: usize = 0x144;
pub const OFF_CBLIP_PENDING_DELETE: usize = 0x14A;
pub const OFF_CBLIP_IS_INITIALIZED: usize = 0x14B;

/// Minimum `CBlip` element size covering all read fields (`+0x00..+0x14C`).
pub const CBLIP_MIN_ELEM_SIZE: usize = 0x14C;

/// `CBlipSpriteOverride` sprite hash offset (`{ vtable, u32 sprite_hash }`). Source: S3 §1.2.
pub const OFF_SPRITE_OVERRIDE_HASH: usize = 0x08;

/// `CBlipTarget` virtual `GetCoords` vtable slot offset (`0x05E53670`). Source: S3 §1.2.
pub const OFF_CBLIP_TARGET_VT_GET_COORDS: usize = 0x28;

/// 7-bit generation shift/mask inside `g_CBlipPool` and `g_ScriptInstancePool`
/// `flags[idx]` words (`handle = (idx << 8) | ((flags[idx] >> 24) & 0x7F)`).
/// Source: S3 §1.1 & §3.1A.
pub const BLIP_GEN_SHIFT: u32 = 24;
pub const BLIP_GEN_MASK: u32 = 0x7F;

/// Maximum applied style/modifier hashes scanned per `CBlip` (`CBlip+0x44/+0x48`).
/// Source: S3 §2.4.
pub const MAX_APPLIED_HASHES_SCAN: usize = 64;

/// `GtaThread` / `CGameScriptHandler` offsets for exact blip ownership mapping.
/// Source: S3 §1.4 & `config/rvas.json:288-289`.
pub const OFF_THREAD_SCRIPT_HASH: usize = 0x2B8;
pub const OFF_THREAD_STATE: usize = 0x344;
pub const OFF_THREAD_HANDLER: usize = 0x378;
pub const OFF_HANDLER_RESOURCE_LIST: usize = 0x30;
pub const OFF_RESOURCE_TYPE: usize = 0x08;
pub const OFF_RESOURCE_BLIP_HANDLE: usize = 0x10;
pub const OFF_RESOURCE_NEXT: usize = 0x28;
pub const SCRIPT_RESOURCE_TYPE_BLIP: u16 = 0x0010;

/// `g_BlipCategoryMap` (`[0x09E24DC0]`) SwissTable group geometry. Source: S3 §1.3.
pub const CATEGORY_SWISS_GROUP_STRIDE: usize = 0x190;
pub const CATEGORY_SWISS_SLOT_STRIDE: usize = 0x18;

/// `g_ScriptInstancePool` (`[0x0A922EC8]`) `enabled` byte offset. Source: S3 §3.1A.
pub const OFF_SCRIPT_INSTANCE_ENABLED: usize = 0x50;

/// Player activity block flags offset inside `[g_rel_temp_mgr]`. Source: S3 §3.1D.
pub const OFF_PLAYER_ACTIVITY_BLOCK_FLAGS: usize = 0x178;

/// Encodes a `g_CBlipPool` / `g_ScriptInstancePool` handle from `(pool_idx, gen)`.
/// Verified in `CBlip_ctor` (`0x02A58430..0x02A58495`, S3 §1.1).
#[inline]
pub const fn encode_blip_handle(pool_idx: usize, gen7: u8) -> u32 {
    ((pool_idx as u32) << 8) | ((gen7 as u32) & BLIP_GEN_MASK)
}

/// Decodes `(pool_idx, gen7)` from a 32-bit `CBlip` or script-instance handle.
#[inline]
pub const fn decode_blip_handle(handle: u32) -> (usize, u8) {
    ((handle >> 8) as usize, (handle & BLIP_GEN_MASK) as u8)
}

/// Extracts the 7-bit `CBlip` / script-instance generation byte from `flags[idx]`.
#[inline]
pub const fn extract_blip_gen(flags: u32) -> u8 {
    ((flags >> BLIP_GEN_SHIFT) & BLIP_GEN_MASK) as u8
}

/// Packs a 7-bit generation byte into the high byte of a pool `flags[idx]` word.
#[inline]
pub const fn pack_blip_gen(gen7: u8) -> u32 {
    ((gen7 as u32) & BLIP_GEN_MASK) << BLIP_GEN_SHIFT
}

// ---------------------------------------------------------------------------
// Resolved RVA bundle (all read via `rvas.get("key").unwrap_or(CONST)`)
// ---------------------------------------------------------------------------

/// Resolved mission/blip RVAs and struct offsets for [`LiveGameBackend`].
///
/// Every entry is populated via `rvas.get("key").unwrap_or(CONST)` so runtime
/// `rvas.json` overrides work automatically without editing `config/rvas.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MissionRvas {
    pub g_cblip_pool: u64,
    pub g_blip_manager: u64,
    pub g_blip_category_map: u64,
    pub fn_blip_lookup_handle: u64,
    pub fn_blip_add_modifier_impl: u64,
    pub fn_blip_remove_modifier_impl: u64,
    pub fn_cblip_target_is_entity: u64,
    pub fn_cblip_target_get_entity: u64,
    pub local_player_ped: u64,
    pub waypoint_blip_ptr: u64,
    pub waypoint_active: u64,
    pub waypoint_pos: u64,
    pub waypoint_pin_active: u64,
    pub waypoint_pin_pos: u64,
    pub map_marker_active_id: u64,
    pub map_marker_pos: u64,
    pub map_pin_alt_active: u64,
    pub map_pin_alt_pos: u64,
    pub g_scr_threads: u64,
    pub off_thread_script_hash: usize,
    pub off_thread_state: usize,
    pub fn_get_active_mission_hash: u64,
    pub g_autosave_blocked: u64,
    pub g_activity_type_enabled_bits: u64,
    pub fn_get_activity_type_enabled: u64,
    pub fn_set_activity_type_enabled: u64,
    pub g_script_instance_pool: u64,
    pub fn_set_instance_enabled: u64,
    pub g_b_on_mission: u64,
    pub fn_set_mission_flag: u64,
    pub g_suppress_ambient_events: u64,
    pub fn_set_suppress_ambient_events: u64,
    pub g_rel_temp_mgr: u64,
    pub fn_block_player_activity_flags: u64,
    pub fn_unlock_player_activity_flags: u64,
    pub g_all_script_areas_disabled: u64,
    pub fn_set_all_script_areas_disabled: u64,
    pub off_pool_storage: usize,
    pub off_pool_elem_size: usize,
    pub off_pool_max_count: usize,
    pub off_pool_flags: usize,
    pub off_ped_pos_packed: usize,
}

impl Default for MissionRvas {
    fn default() -> Self {
        Self::from_table(&RvaTable::default())
    }
}

impl MissionRvas {
    /// Resolves every mission/blip RVA from `rvas`, falling back to verified
    /// 1.0.2.1 constants from `docs/research/mp2/s3-missions-blips.md`.
    pub fn from_table(rvas: &RvaTable) -> Self {
        Self {
            g_cblip_pool: rvas.get("g_cblip_pool").unwrap_or(RVA_CBLIP_POOL),
            g_blip_manager: rvas.get("g_blip_manager").unwrap_or(RVA_BLIP_MANAGER),
            g_blip_category_map: rvas
                .get("g_blip_category_map")
                .unwrap_or(RVA_BLIP_CATEGORY_MAP),
            fn_blip_lookup_handle: rvas
                .get("blip_lookup_handle")
                .unwrap_or(RVA_BLIP_LOOKUP_HANDLE),
            fn_blip_add_modifier_impl: rvas
                .get("blip_add_modifier_impl")
                .unwrap_or(RVA_BLIP_ADD_MODIFIER_IMPL),
            fn_blip_remove_modifier_impl: rvas
                .get("blip_remove_modifier_impl")
                .unwrap_or(RVA_BLIP_REMOVE_MODIFIER_IMPL),
            fn_cblip_target_is_entity: rvas
                .get("cblip_target_is_entity")
                .unwrap_or(RVA_CBLIP_TARGET_IS_ENTITY),
            fn_cblip_target_get_entity: rvas
                .get("cblip_target_get_entity")
                .unwrap_or(RVA_CBLIP_TARGET_GET_ENTITY),
            local_player_ped: rvas.get("local_player_ped").unwrap_or(RVA_LOCAL_PLAYER_PED),
            waypoint_blip_ptr: rvas
                .get("waypoint_blip_ptr")
                .unwrap_or(RVA_WAYPOINT_BLIP_PTR),
            waypoint_active: rvas.get("waypoint_active").unwrap_or(RVA_WAYPOINT_ACTIVE),
            waypoint_pos: rvas.get("waypoint_pos").unwrap_or(RVA_WAYPOINT_POS),
            waypoint_pin_active: rvas
                .get("waypoint_pin_active")
                .unwrap_or(RVA_WAYPOINT_PIN_ACTIVE),
            waypoint_pin_pos: rvas.get("waypoint_pin_pos").unwrap_or(RVA_WAYPOINT_PIN_POS),
            map_marker_active_id: rvas
                .get("map_marker_active_id")
                .unwrap_or(RVA_MAP_MARKER_ACTIVE_ID),
            map_marker_pos: rvas.get("map_marker_pos").unwrap_or(RVA_MAP_MARKER_POS),
            map_pin_alt_active: rvas
                .get("map_pin_alt_active")
                .unwrap_or(RVA_MAP_PIN_ALT_ACTIVE),
            map_pin_alt_pos: rvas.get("map_pin_alt_pos").unwrap_or(RVA_MAP_PIN_ALT_POS),
            g_scr_threads: rvas.get("g_scr_threads").unwrap_or(RVA_SCR_THREADS),
            off_thread_script_hash: rvas
                .get("scr_thread_script_hash")
                .unwrap_or(OFF_THREAD_SCRIPT_HASH as u64) as usize,
            off_thread_state: rvas
                .get("scr_thread_state")
                .unwrap_or(OFF_THREAD_STATE as u64) as usize,
            fn_get_active_mission_hash: rvas
                .get("get_active_mission_hash")
                .unwrap_or(RVA_GET_ACTIVE_MISSION_HASH),
            g_autosave_blocked: rvas
                .get("g_autosave_blocked")
                .unwrap_or(RVA_AUTOSAVE_BLOCKED),
            g_activity_type_enabled_bits: rvas
                .get("g_activity_type_enabled_bits")
                .unwrap_or(RVA_ACTIVITY_TYPE_ENABLED_BITS),
            fn_get_activity_type_enabled: rvas
                .get("get_activity_type_enabled")
                .unwrap_or(RVA_GET_ACTIVITY_TYPE_ENABLED),
            fn_set_activity_type_enabled: rvas
                .get("set_activity_type_enabled")
                .unwrap_or(RVA_SET_ACTIVITY_TYPE_ENABLED),
            g_script_instance_pool: rvas
                .get("g_script_instance_pool")
                .unwrap_or(RVA_SCRIPT_INSTANCE_POOL),
            fn_set_instance_enabled: rvas
                .get("set_instance_enabled")
                .unwrap_or(RVA_SET_INSTANCE_ENABLED),
            g_b_on_mission: rvas.get("g_b_on_mission").unwrap_or(RVA_ON_MISSION_FLAG),
            fn_set_mission_flag: rvas.get("set_mission_flag").unwrap_or(RVA_SET_MISSION_FLAG),
            g_suppress_ambient_events: rvas
                .get("g_suppress_ambient_events")
                .unwrap_or(RVA_SUPPRESS_AMBIENT_EVENTS_FLAG),
            fn_set_suppress_ambient_events: rvas
                .get("set_suppress_ambient_events")
                .unwrap_or(RVA_SET_SUPPRESS_AMBIENT_EVENTS),
            g_rel_temp_mgr: rvas.get("g_rel_temp_mgr").unwrap_or(RVA_REL_TEMP_MGR),
            fn_block_player_activity_flags: rvas
                .get("block_player_activity_flags")
                .unwrap_or(RVA_BLOCK_PLAYER_ACTIVITY_FLAGS),
            fn_unlock_player_activity_flags: rvas
                .get("unlock_player_activity_flags")
                .unwrap_or(RVA_UNLOCK_PLAYER_ACTIVITY_FLAGS),
            g_all_script_areas_disabled: rvas
                .get("g_all_script_areas_disabled")
                .unwrap_or(RVA_ALL_SCRIPT_AREAS_DISABLED),
            fn_set_all_script_areas_disabled: rvas
                .get("set_all_script_areas_disabled")
                .unwrap_or(RVA_SET_ALL_SCRIPT_AREAS_DISABLED),
            off_pool_storage: rvas.pool_storage as usize,
            off_pool_elem_size: rvas.pool_elem_size as usize,
            off_pool_max_count: rvas.pool_max_count as usize,
            off_pool_flags: rvas.pool_flags as usize,
            off_ped_pos_packed: rvas.ped_pos_packed as usize,
        }
    }
}

// ---------------------------------------------------------------------------
// Backend trait (thin game boundary, mockable in unit tests)
// ---------------------------------------------------------------------------

/// Lightweight metadata for a live `g_ScriptInstancePool` slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptInstanceSlot {
    pub handle: u32,
    pub enabled: u8,
}

/// Abstract game interface used by [`crate::missions::MissionLock`].
///
/// Production code uses [`LiveGameBackend`] (thin `GameThread`-guarded engine
/// calls + zero-syscall `PoolSlab`/`veh_read` memory access); unit tests plug
/// in a fake heap blip pool and fake setter/getter functions.
pub trait MissionBackend {
    // -- Pre-join mission detection --
    fn read_on_mission_flag(&self) -> Option<u8>;
    fn get_active_mission_hash(&self, gt: &GameThread) -> u32;

    // -- Autosave guard (mandatory save protection) --
    fn read_autosave_blocked(&self) -> Option<u8>;
    fn write_autosave_blocked(&mut self, blocked: u8) -> bool;

    // -- Activity-type bitset (`0x07BD6178` / `0x01E44FB0`) --
    fn read_activity_type_bits(&self, gt: &GameThread) -> Option<u32>;
    fn set_activity_type_enabled(&mut self, gt: &GameThread, activity_type: u8, enabled: bool);

    // -- Optional per-instance toggle (`g_ScriptInstancePool` / `0x015A47D0`) --
    fn collect_enabled_script_instances(&self, out: &mut Vec<ScriptInstanceSlot>);
    fn set_instance_enabled(&mut self, gt: &GameThread, inst_handle: u32, enabled: bool);

    // -- Ambient events suppression (`0x092C740B` / `0x03C23730`) --
    fn read_suppress_ambient_events(&self) -> Option<u8>;
    fn set_suppress_ambient_events(&mut self, gt: &GameThread, suppress: bool);

    // -- Optional secondary gates (default OFF) --
    fn set_mission_flag(&mut self, gt: &GameThread, on_mission: bool);
    fn read_player_activity_flags(&self) -> Option<u32>;
    fn block_player_activity_flags(&mut self, gt: &GameThread, mask: u32);
    fn unlock_player_activity_flags(&mut self, gt: &GameThread, mask: u32);
    fn read_all_script_areas_disabled(&self) -> Option<u8>;
    fn set_all_script_areas_disabled(&mut self, gt: &GameThread, disabled: bool);

    // -- Blip pool slab & world context snapshots --
    fn revalidate_blip_slab(&mut self) -> Option<PoolSlab>;
    fn read_local_player_ped(&self) -> u64;
    fn read_waypoint_blip_ptr(&self) -> u64;
    fn read_player_pin_positions(&self, out: &mut Vec<[f32; 3]>);
    fn snapshot_category_map(&self, out: &mut HashMap<u32, u32, FxBuildHasher>);
    fn snapshot_script_blip_owners(&self, out: &mut HashMap<u32, u32, FxBuildHasher>);

    // -- Per-blip entity/coord/modifier operations --
    fn resolve_target_entity(&self, gt: &GameThread, target_ptr: u64) -> u64;
    fn read_blip_world_pos(
        &self,
        gt: &GameThread,
        target_ptr: u64,
        attached_entity: u64,
        query_non_entity_vtable: bool,
    ) -> Option<[f32; 3]>;
    fn is_blip_handle_live(&self, gt: &GameThread, handle: u32) -> bool;
    fn blip_add_modifier(&mut self, gt: &GameThread, handle: u32, mod_hash: u32) -> bool;
    fn blip_remove_modifier(&mut self, gt: &GameThread, handle: u32, mod_hash: u32) -> bool;
}

// ---------------------------------------------------------------------------
// Pure memory-walker helpers (shared by LiveGameBackend and unit tests)
// ---------------------------------------------------------------------------

#[inline]
fn is_active_flag_byte(b: u8) -> bool {
    b != 0 && b != 0xFF
}

#[inline]
fn valid_world_xyz(v: [f32; 4]) -> bool {
    v[0].is_finite()
        && v[1].is_finite()
        && v[2].is_finite()
        && v[0].abs() < 100_000.0
        && v[1].abs() < 100_000.0
        && v[2].abs() < 100_000.0
        && (v[0].abs() > 1e-3 || v[1].abs() > 1e-3)
}

/// Checks whether `CBlip + 0x44/+0x48` (`applied_hashes`) currently contains
/// `target_hash` using Tier 1 (`PoolSlab`) + Tier 2 (`veh_read`), zero syscalls.
pub fn cblip_has_applied_hash(slab: &PoolSlab, slot: usize, target_hash: u32) -> bool {
    let Some(count) = slab.read_field_at_slot::<u32>(slot, OFF_CBLIP_APPLIED_HASHES_COUNT) else {
        return false;
    };
    if count == 0 {
        return false;
    }
    let Some(data_ptr) = slab.read_field_at_slot::<u64>(slot, OFF_CBLIP_APPLIED_HASHES_DATA) else {
        return false;
    };
    let base = data_ptr as usize;
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&base) {
        return false;
    }
    let n = (count as usize).min(MAX_APPLIED_HASHES_SCAN);
    for i in 0..n {
        let Some(addr) = base.checked_add(i * 4) else {
            break;
        };
        if veh_read::<u32>(addr) == Some(target_hash) {
            return true;
        }
    }
    false
}

/// Reads up to [`MAX_APPLIED_HASHES_SCAN`] currently applied style/modifier
/// hashes from `CBlip + 0x44/+0x48` via Tier 1 + Tier 2 reads (zero syscalls).
pub fn cblip_read_applied_hashes(slab: &PoolSlab, slot: usize) -> Vec<u32> {
    let Some(count) = slab.read_field_at_slot::<u32>(slot, OFF_CBLIP_APPLIED_HASHES_COUNT) else {
        return Vec::new();
    };
    if count == 0 {
        return Vec::new();
    }
    let Some(data_ptr) = slab.read_field_at_slot::<u64>(slot, OFF_CBLIP_APPLIED_HASHES_DATA) else {
        return Vec::new();
    };
    let base = data_ptr as usize;
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&base) {
        return Vec::new();
    }
    let n = (count as usize).min(MAX_APPLIED_HASHES_SCAN);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let Some(addr) = base.checked_add(i * 4) else {
            break;
        };
        let Some(h) = veh_read::<u32>(addr) else {
            break;
        };
        out.push(h);
    }
    out
}

/// Reads the optional sprite override hash from `[[CBlip + 0x128] + 0x08]`.
pub fn cblip_read_sprite_hash(slab: &PoolSlab, slot: usize) -> u32 {
    let Some(ptr) = slab.read_field_at_slot::<u64>(slot, OFF_CBLIP_SPRITE_OVERRIDE) else {
        return 0;
    };
    let ptr_u = ptr as usize;
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&ptr_u) {
        return 0;
    }
    ptr_u
        .checked_add(OFF_SPRITE_OVERRIDE_HASH)
        .and_then(veh_read::<u32>)
        .unwrap_or(0)
}

/// Checks whether a 32-bit `CBlip` handle is currently live in `slab` with a
/// matching 7-bit generation byte and `pending_delete == 0` (mirrors
/// `CBlipPool_lookup` `0x00C1A900`, zero syscalls).
#[inline]
pub fn slab_is_blip_handle_live(slab: &PoolSlab, handle: u32) -> bool {
    if handle == 0 {
        return false;
    }
    let (idx, gen7) = decode_blip_handle(handle);
    let Some(fl) = slab.read_slot_flags(idx) else {
        return false;
    };
    if !slab.is_flags_live(fl) || extract_blip_gen(fl) != gen7 {
        return false;
    }
    if slab.read_field_at_slot::<u8>(idx, OFF_CBLIP_PENDING_DELETE) != Some(0) {
        return false;
    }
    slab.read_field_at_slot::<u32>(idx, OFF_CBLIP_HANDLE) == Some(handle)
}

/// Reads a RAGE `g_BlipCategoryMap` SwissTable (`[0x09E24DC0]`, 16-slot groups,
/// stride `0x190`) into `out: handle -> category_id` using Tier 2 VEH reads.
///
/// Supports both RAGE `atArray<u32>` layouts (`{ data: u64, count: u16, cap: u16 }`
/// and `{ cap: u32, count: u32, data: u64 }`) and strictly bounds-checks every
/// group, slot, and array length so malformed memory can never fault or stall.
pub fn walk_blip_category_swiss_table(
    table_ptr: usize,
    out: &mut HashMap<u32, u32, FxBuildHasher>,
) {
    out.clear();
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&table_ptr) {
        return;
    }

    let Some(group_count) = veh_read::<u32>(table_ptr) else {
        return;
    };
    let Some(groups_ptr_u64) = table_ptr.checked_add(0x08).and_then(veh_read::<u64>) else {
        return;
    };
    let groups_ptr = groups_ptr_u64 as usize;
    if group_count == 0
        || group_count > 256
        || !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&groups_ptr)
    {
        return;
    }

    for g in 0..(group_count as usize) {
        let Some(g_addr) = groups_ptr.checked_add(g * CATEGORY_SWISS_GROUP_STRIDE) else {
            break;
        };
        let Some(ctrls) = veh_read::<[u8; 16]>(g_addr) else {
            break;
        };
        for (s, &ctrl) in ctrls.iter().enumerate() {
            // In SwissTable, top bit set (0x80 empty, 0xFE deleted) means unoccupied.
            if (ctrl & 0x80) != 0 {
                continue;
            }
            let Some(slot_addr) = g_addr.checked_add(0x10 + s * CATEGORY_SWISS_SLOT_STRIDE) else {
                continue;
            };
            let Some(cat_id) = veh_read::<u32>(slot_addr) else {
                continue;
            };
            if !RADAR_CATEGORY_IDS.contains(&cat_id) {
                continue;
            }

            // Read the 16-byte value (`atArray<u32>` at `slot_addr + 0x08`).
            let Some(arr_addr) = slot_addr.checked_add(0x08) else {
                continue;
            };
            let Some(w0) = veh_read::<u64>(arr_addr) else {
                continue;
            };
            let Some(w1) = arr_addr.checked_add(8).and_then(veh_read::<u64>) else {
                continue;
            };

            // Try Layout B first when `w1` is a valid aligned pointer and `w0` is `(cap, cnt)`,
            // otherwise try Layout A (`w0` is aligned pointer, `w1` is `(cnt: u16, cap: u16)`).
            let try_layout_b = |lo: u64, hi: u64| -> Option<(usize, usize)> {
                if !(USER_MIN_ADDR as u64..USER_MAX_ADDR as u64).contains(&hi) || (hi & 3) != 0 {
                    return None;
                }
                let cap = (lo & 0xFFFF_FFFF) as usize;
                let cnt = ((lo >> 32) & 0xFFFF_FFFF) as usize;
                (cap > 0 && cnt <= cap && cnt <= 2048).then_some((hi as usize, cnt))
            };
            let try_layout_a = |lo: u64, hi: u64| -> Option<(usize, usize)> {
                if !(USER_MIN_ADDR as u64..USER_MAX_ADDR as u64).contains(&lo) || (lo & 3) != 0 {
                    return None;
                }
                let cnt = (hi & 0xFFFF) as usize;
                let cap = ((hi >> 16) & 0xFFFF) as usize;
                (cap > 0 && cnt <= cap && cnt <= 2048).then_some((lo as usize, cnt))
            };

            let Some((data_ptr, count)) = try_layout_b(w0, w1).or_else(|| try_layout_a(w0, w1))
            else {
                continue;
            };

            for i in 0..count {
                let Some(h_addr) = data_ptr.checked_add(i * 4) else {
                    break;
                };
                let Some(handle) = veh_read::<u32>(h_addr) else {
                    break;
                };
                if handle != 0 {
                    out.insert(handle, cat_id);
                }
            }
        }
    }
}

/// Walks `g_scr_threads` (`atArray<GtaThread*>`: `{ data: u64, count: u16 }`)
/// -> `GtaThread+0x378` (`CGameScriptHandler*`) -> `handler+0x30` singly-linked
/// resource list (`type == 0x0010` `SCRIPT_RESOURCE_BLIP`) into
/// `out: blip_handle -> owner_script_hash`.
///
/// 100% read-only via Tier 2 VEH reads (zero syscalls). Source: S3 §1.4.
pub fn walk_script_thread_blip_owners(
    scr_threads_addr: usize,
    off_script_hash: usize,
    out: &mut HashMap<u32, u32, FxBuildHasher>,
) {
    out.clear();
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&scr_threads_addr) {
        return;
    }
    let Some(arr_ptr_u64) = veh_read::<u64>(scr_threads_addr) else {
        return;
    };
    let Some(arr_cnt) = scr_threads_addr.checked_add(8).and_then(veh_read::<u16>) else {
        return;
    };
    let arr_ptr = arr_ptr_u64 as usize;
    if arr_cnt == 0 || !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&arr_ptr) {
        return;
    }

    let thread_limit = usize::from(arr_cnt).min(512);
    for i in 0..thread_limit {
        let Some(slot_addr) = arr_ptr.checked_add(i * 8) else {
            break;
        };
        let Some(tptr_u64) = veh_read::<u64>(slot_addr) else {
            continue;
        };
        let tptr = tptr_u64 as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&tptr) {
            continue;
        }
        let Some(script_hash) = tptr.checked_add(off_script_hash).and_then(veh_read::<u32>) else {
            continue;
        };
        if script_hash == 0 {
            continue;
        }
        let Some(handler_u64) = tptr
            .checked_add(OFF_THREAD_HANDLER)
            .and_then(veh_read::<u64>)
        else {
            continue;
        };
        let handler = handler_u64 as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&handler) {
            continue;
        }
        let Some(mut node_u64) = handler
            .checked_add(OFF_HANDLER_RESOURCE_LIST)
            .and_then(veh_read::<u64>)
        else {
            continue;
        };

        // Bound walk length to prevent infinite loops on transient list mutation.
        for _ in 0..1024 {
            let node = node_u64 as usize;
            if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&node) {
                break;
            }
            if let Some(res_type) = node.checked_add(OFF_RESOURCE_TYPE).and_then(veh_read::<u16>)
                && res_type == SCRIPT_RESOURCE_TYPE_BLIP
                && let Some(handle) = node
                    .checked_add(OFF_RESOURCE_BLIP_HANDLE)
                    .and_then(veh_read::<u32>)
                && handle != 0
            {
                out.insert(handle, script_hash);
            }
            let Some(next) = node.checked_add(OFF_RESOURCE_NEXT).and_then(veh_read::<u64>) else {
                break;
            };
            if next == node_u64 {
                break;
            }
            node_u64 = next;
        }
    }
}

// ---------------------------------------------------------------------------
// LiveGameBackend (thin, GameThread-guarded production implementation)
// ---------------------------------------------------------------------------

/// Production [`MissionBackend`] talking directly to `game_scarlett_master.exe`
/// using Tier 1 [`PoolSlab`] / Tier 2 [`veh_read`] memory access (zero syscalls)
/// and thin `scrThread`-free engine calls guarded by [`GameThread`].
#[derive(Clone, Debug)]
pub struct LiveGameBackend {
    base: u64,
    rvas: MissionRvas,
    rva_table: RvaTable,
    blip_slab: Option<PoolSlab>,
    last_blip_slab_discovery: Option<PoolSlabDiscovery>,
}

impl LiveGameBackend {
    /// Creates a new live backend anchored at `base` with RVAs resolved from `rvas`.
    pub fn new(base: u64, rvas: &RvaTable) -> Self {
        Self {
            base,
            rvas: MissionRvas::from_table(rvas),
            rva_table: rvas.clone(),
            blip_slab: None,
            last_blip_slab_discovery: None,
        }
    }

    /// Updates `base` and re-resolves RVAs (e.g. after hot-reloading `rvas.json`).
    pub fn update_rvas(&mut self, base: u64, rvas: &RvaTable) {
        self.base = base;
        self.rvas = MissionRvas::from_table(rvas);
        self.rva_table = rvas.clone();
        self.blip_slab = None;
        self.last_blip_slab_discovery = None;
    }

    /// Returns the most recent `g_cblip_pool` slab discovery outcome (for once-per-session logging).
    #[inline]
    pub const fn last_blip_slab_discovery(&self) -> Option<PoolSlabDiscovery> {
        self.last_blip_slab_discovery
    }

    /// Returns the resolved [`MissionRvas`] snapshot.
    #[inline]
    pub const fn mission_rvas(&self) -> &MissionRvas {
        &self.rvas
    }

    /// Returns the configured title image base.
    #[inline]
    pub const fn title_base(&self) -> u64 {
        self.base
    }

    #[inline]
    fn addr(&self, rva: u64) -> Option<usize> {
        if self.base < USER_MIN_ADDR as u64 || rva == 0 {
            return None;
        }
        let a = self.base.checked_add(rva)?;
        usize::try_from(a).ok().filter(|&u| u >= USER_MIN_ADDR)
    }
}

impl MissionBackend for LiveGameBackend {
    fn read_on_mission_flag(&self) -> Option<u8> {
        veh_read::<u8>(self.addr(self.rvas.g_b_on_mission)?)
    }

    fn get_active_mission_hash(&self, _gt: &GameThread) -> u32 {
        let Some(fn_addr) = self.addr(self.rvas.fn_get_active_mission_hash) else {
            return 0;
        };
        // SAFETY: verified 0-arg read-only `get_active_mission_hash() -> u32`
        // (`0x0289E1E0`, `src/hook.rs:28615`), invoked strictly on `&GameThread`.
        let f: extern "system" fn() -> u32 = unsafe { core::mem::transmute(fn_addr) };
        f()
    }

    fn read_autosave_blocked(&self) -> Option<u8> {
        veh_read::<u8>(self.addr(self.rvas.g_autosave_blocked)?)
    }

    fn write_autosave_blocked(&mut self, blocked: u8) -> bool {
        let Some(a) = self.addr(self.rvas.g_autosave_blocked) else {
            return false;
        };
        veh_write::<u8>(a, blocked)
    }

    fn read_activity_type_bits(&self, _gt: &GameThread) -> Option<u32> {
        if let Some(a) = self.addr(self.rvas.g_activity_type_enabled_bits)
            && let Some(bits) = veh_read::<u32>(a)
        {
            return Some(bits);
        }
        // Fallback via `get_activity_type_enabled(t)` (`0x004DA930`).
        let fn_addr = self.addr(self.rvas.fn_get_activity_type_enabled)?;
        let get_fn: extern "system" fn(u8) -> u8 = unsafe { core::mem::transmute(fn_addr) };
        let mut bits = 0u32;
        for t in 2u8..=12u8 {
            if (ACTIVITY_TYPE_TOGGLEABLE_MASK & (1u32 << t)) != 0 && get_fn(t) != 0 {
                bits |= 1u32 << t;
            }
        }
        Some(bits)
    }

    fn set_activity_type_enabled(&mut self, _gt: &GameThread, activity_type: u8, enabled: bool) {
        if (ACTIVITY_TYPE_TOGGLEABLE_MASK & (1u32.checked_shl(u32::from(activity_type)).unwrap_or(0)))
            == 0
        {
            return;
        }
        let Some(fn_addr) = self.addr(self.rvas.fn_set_activity_type_enabled) else {
            return;
        };
        // SAFETY: verified `scrThread`-free `MISC::_SET_ACTIVITY_TYPE_ENABLED`
        // (`0x01E44FB0`, S3 §3.1A & §4.3B), `activity_type` validated against `0x1EFC`.
        let f: extern "system" fn(u8, u8) = unsafe { core::mem::transmute(fn_addr) };
        f(activity_type, u8::from(enabled));
    }

    fn collect_enabled_script_instances(&self, out: &mut Vec<ScriptInstanceSlot>) {
        out.clear();
        let Some(pool_ptr_addr) = self.addr(self.rvas.g_script_instance_pool) else {
            return;
        };
        let Some(slab) = PoolSlab::load(
            pool_ptr_addr,
            self.rvas.off_pool_storage,
            self.rvas.off_pool_elem_size,
            self.rvas.off_pool_max_count,
            self.rvas.off_pool_flags,
        ) else {
            return;
        };
        if slab.elem_size <= OFF_SCRIPT_INSTANCE_ENABLED {
            return;
        }
        for i in 0..slab.max_count {
            let Some(fl) = slab.read_slot_flags(i) else {
                continue;
            };
            if !slab.is_flags_live(fl) {
                continue;
            }
            let Some(enabled) = slab.read_field_at_slot::<u8>(i, OFF_SCRIPT_INSTANCE_ENABLED)
            else {
                continue;
            };
            if enabled != 0 {
                let handle = encode_blip_handle(i, extract_blip_gen(fl));
                out.push(ScriptInstanceSlot { handle, enabled });
            }
        }
    }

    fn set_instance_enabled(&mut self, _gt: &GameThread, inst_handle: u32, enabled: bool) {
        if inst_handle == 0 {
            return;
        }
        let Some(fn_addr) = self.addr(self.rvas.fn_set_instance_enabled) else {
            return;
        };
        // SAFETY: verified `scrThread`-free `MISC::_SET_INSTANCE_ENABLED`
        // (`0x015A47D0`, S3 §3.1A & §4.3B).
        let f: extern "system" fn(u32, u8) = unsafe { core::mem::transmute(fn_addr) };
        f(inst_handle, u8::from(enabled));
    }

    fn read_suppress_ambient_events(&self) -> Option<u8> {
        veh_read::<u8>(self.addr(self.rvas.g_suppress_ambient_events)?)
    }

    fn set_suppress_ambient_events(&mut self, _gt: &GameThread, suppress: bool) {
        let Some(fn_addr) = self.addr(self.rvas.fn_set_suppress_ambient_events) else {
            return;
        };
        // SAFETY: verified `scrThread`-free `EVENT::_SET_SUPPRESS_AMBIENT_EVENTS`
        // (`0x03C23730`, S3 §3.1D & §4.3B).
        let f: extern "system" fn(u8) = unsafe { core::mem::transmute(fn_addr) };
        f(u8::from(suppress));
    }

    fn set_mission_flag(&mut self, _gt: &GameThread, on_mission: bool) {
        let Some(fn_addr) = self.addr(self.rvas.fn_set_mission_flag) else {
            return;
        };
        // SAFETY: verified `scrThread`-free `MISC::SET_MISSION_FLAG`
        // (`0x03E95DE0`, S3 §3.1B & §4.3B).
        let f: extern "system" fn(u8) = unsafe { core::mem::transmute(fn_addr) };
        f(u8::from(on_mission));
    }

    fn read_player_activity_flags(&self) -> Option<u32> {
        let mgr_ptr_addr = self.addr(self.rvas.g_rel_temp_mgr)?;
        let mgr = veh_read::<u64>(mgr_ptr_addr)? as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&mgr) {
            return None;
        }
        veh_read::<u32>(mgr.checked_add(OFF_PLAYER_ACTIVITY_BLOCK_FLAGS)?)
    }

    fn block_player_activity_flags(&mut self, _gt: &GameThread, mask: u32) {
        if mask == 0 {
            return;
        }
        let Some(fn_addr) = self.addr(self.rvas.fn_block_player_activity_flags) else {
            return;
        };
        // SAFETY: verified `scrThread`-free `PLAYER::_BLOCK_PLAYER_ACTIVITY_FLAGS`
        // (`0x028535D0`, S3 §3.1D & §4.3B).
        let f: extern "system" fn(u32) = unsafe { core::mem::transmute(fn_addr) };
        f(mask);
    }

    fn unlock_player_activity_flags(&mut self, _gt: &GameThread, mask: u32) {
        if mask == 0 {
            return;
        }
        let Some(fn_addr) = self.addr(self.rvas.fn_unlock_player_activity_flags) else {
            return;
        };
        // SAFETY: verified `scrThread`-free `PLAYER::_UNLOCK_PLAYER_ACTIVITY_FLAGS`
        // (`0x028535F0`, S3 §3.1D & §4.3B).
        let f: extern "system" fn(u32) = unsafe { core::mem::transmute(fn_addr) };
        f(mask);
    }

    fn read_all_script_areas_disabled(&self) -> Option<u8> {
        veh_read::<u8>(self.addr(self.rvas.g_all_script_areas_disabled)?)
    }

    fn set_all_script_areas_disabled(&mut self, _gt: &GameThread, disabled: bool) {
        let Some(fn_addr) = self.addr(self.rvas.fn_set_all_script_areas_disabled) else {
            return;
        };
        // SAFETY: verified `scrThread`-free `MISC::_SET_ALL_SCRIPT_AREAS_DISABLED`
        // (`0x03C1DC60`, S3 §3.1E & §4.3B, fallback only).
        let f: extern "system" fn(u8) = unsafe { core::mem::transmute(fn_addr) };
        f(u8::from(disabled));
    }

    fn revalidate_blip_slab(&mut self) -> Option<PoolSlab> {
        if self.rvas.g_cblip_pool == 0 {
            self.blip_slab = None;
            self.last_blip_slab_discovery = Some(PoolSlabDiscovery::MissingRva);
            return None;
        }
        let Some(pool_ptr_addr) = self.addr(self.rvas.g_cblip_pool) else {
            self.blip_slab = None;
            self.last_blip_slab_discovery = Some(PoolSlabDiscovery::InvalidBase);
            return None;
        };
        if let Some(slab) = self.blip_slab
            && slab.revalidate(pool_ptr_addr, self.rvas.off_pool_storage)
        {
            self.last_blip_slab_discovery = Some(PoolSlabDiscovery::Loaded(slab));
            return Some(slab);
        }
        match PoolSlab::load_diagnosed(
            pool_ptr_addr,
            self.rvas.off_pool_storage,
            self.rvas.off_pool_elem_size,
            self.rvas.off_pool_max_count,
            self.rvas.off_pool_flags,
        ) {
            Ok(slab) if slab.elem_size >= CBLIP_MIN_ELEM_SIZE => {
                self.blip_slab = Some(slab);
                self.last_blip_slab_discovery = Some(PoolSlabDiscovery::Loaded(slab));
                Some(slab)
            }
            Ok(slab) => {
                self.blip_slab = None;
                self.last_blip_slab_discovery = Some(PoolSlabDiscovery::Failed(PoolLoadError {
                    kind: PoolLoadFailureKind::InvalidHeaderMetadata,
                    probe_addr: slab.pool_ptr,
                    pool_ptr: slab.pool_ptr,
                    storage: slab.storage,
                    elem_size: slab.elem_size,
                    max_count: slab.max_count,
                    flags_ptr: slab.flags_ptr,
                    valid_mask: slab.valid_mask,
                }));
                None
            }
            Err(err) => {
                self.blip_slab = None;
                self.last_blip_slab_discovery = Some(PoolSlabDiscovery::Failed(err));
                None
            }
        }
    }

    fn read_local_player_ped(&self) -> u64 {
        let Some(a) = self.addr(self.rvas.local_player_ped) else {
            return 0;
        };
        veh_read::<u64>(a)
            .filter(|&p| (p as usize) >= USER_MIN_ADDR)
            .unwrap_or(0)
    }

    fn read_waypoint_blip_ptr(&self) -> u64 {
        let Some(a) = self.addr(self.rvas.waypoint_blip_ptr) else {
            return 0;
        };
        veh_read::<u64>(a)
            .filter(|&p| (p as usize) >= USER_MIN_ADDR)
            .unwrap_or(0)
    }

    fn read_player_pin_positions(&self, out: &mut Vec<[f32; 3]>) {
        out.clear();
        // 1. Primary waypoint (`waypoint_active` -> `waypoint_pos`)
        if let (Some(a_act), Some(a_pos)) = (
            self.addr(self.rvas.waypoint_active),
            self.addr(self.rvas.waypoint_pos),
        ) && veh_read::<u8>(a_act).is_some_and(is_active_flag_byte)
            && let Some(v) = veh_read::<[f32; 4]>(a_pos)
            && valid_world_xyz(v)
        {
            out.push([v[0], v[1], v[2]]);
        }
        // 2. Waypoint pin (`waypoint_pin_active` -> `waypoint_pin_pos`)
        if let (Some(a_act), Some(a_pos)) = (
            self.addr(self.rvas.waypoint_pin_active),
            self.addr(self.rvas.waypoint_pin_pos),
        ) && veh_read::<u8>(a_act).is_some_and(is_active_flag_byte)
            && let Some(v) = veh_read::<[f32; 4]>(a_pos)
            && valid_world_xyz(v)
        {
            out.push([v[0], v[1], v[2]]);
        }
        // 3. Pause-map marker (`map_marker_active_id != 0` -> `map_marker_pos`)
        if let (Some(a_act), Some(a_pos)) = (
            self.addr(self.rvas.map_marker_active_id),
            self.addr(self.rvas.map_marker_pos),
        ) && veh_read::<u32>(a_act).is_some_and(|id| id != 0)
            && let Some(v) = veh_read::<[f32; 4]>(a_pos)
            && valid_world_xyz(v)
        {
            out.push([v[0], v[1], v[2]]);
        }
        // 4. Alternate map pin (`map_pin_alt_active` -> `map_pin_alt_pos`)
        if let (Some(a_act), Some(a_pos)) = (
            self.addr(self.rvas.map_pin_alt_active),
            self.addr(self.rvas.map_pin_alt_pos),
        ) && veh_read::<u8>(a_act).is_some_and(is_active_flag_byte)
            && let Some(v) = veh_read::<[f32; 4]>(a_pos)
            && valid_world_xyz(v)
        {
            out.push([v[0], v[1], v[2]]);
        }
    }

    fn snapshot_category_map(&self, out: &mut HashMap<u32, u32, FxBuildHasher>) {
        out.clear();
        let Some(ptr_addr) = self.addr(self.rvas.g_blip_category_map) else {
            return;
        };
        let Some(table_ptr) = veh_read::<u64>(ptr_addr).map(|p| p as usize) else {
            return;
        };
        walk_blip_category_swiss_table(table_ptr, out);
    }

    fn snapshot_script_blip_owners(&self, out: &mut HashMap<u32, u32, FxBuildHasher>) {
        out.clear();
        let Some(threads_addr) = self.addr(self.rvas.g_scr_threads) else {
            return;
        };
        walk_script_thread_blip_owners(threads_addr, self.rvas.off_thread_script_hash, out);
    }

    fn resolve_target_entity(&self, _gt: &GameThread, target_ptr: u64) -> u64 {
        let target_u = target_ptr as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&target_u) {
            return 0;
        }
        let (Some(is_ent_addr), Some(get_ent_addr)) = (
            self.addr(self.rvas.fn_cblip_target_is_entity),
            self.addr(self.rvas.fn_cblip_target_get_entity),
        ) else {
            return 0;
        };
        // SAFETY: verified `scrThread`-free `CBlipTarget_is_entity` (`0x05E538F0`)
        // followed by `CBlipTarget_get_entity` (`0x0534B3E0`), S3 §1.2 & §4.3A.
        let is_entity: extern "system" fn(u64) -> u64 = unsafe { core::mem::transmute(is_ent_addr) };
        if is_entity(target_ptr) == 0 {
            return 0;
        }
        let get_entity: extern "system" fn(u64) -> u64 =
            unsafe { core::mem::transmute(get_ent_addr) };
        let ent = get_entity(target_ptr);
        if (ent as usize) >= USER_MIN_ADDR {
            ent
        } else {
            0
        }
    }

    fn read_blip_world_pos(
        &self,
        _gt: &GameThread,
        target_ptr: u64,
        attached_entity: u64,
        query_non_entity_vtable: bool,
    ) -> Option<[f32; 3]> {
        // Fast zero-native path for entity-attached blips.
        if (attached_entity as usize) >= USER_MIN_ADDR {
            return read_position_veh(attached_entity as usize, &self.rva_table);
        }
        if !query_non_entity_vtable {
            return None;
        }
        let target_u = target_ptr as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&target_u) {
            return None;
        }
        let vt = veh_read::<u64>(target_u)? as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&vt) {
            return None;
        }
        let get_coords_addr = veh_read::<u64>(vt.checked_add(OFF_CBLIP_TARGET_VT_GET_COORDS)?)? as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&get_coords_addr) {
            return None;
        }
        let mut out = Vec4A([0.0; 4]);
        // SAFETY: Win64 MSVC virtual `Vec3V CBlipTarget::GetCoords(this)` at
        // `vtable+0x28` (S3 §1.2, `0x05E53670`) takes `(this, *mut Vec4A)`.
        let get_coords: extern "system" fn(u64, *mut Vec4A) -> *mut Vec4A =
            unsafe { core::mem::transmute(get_coords_addr) };
        let _ = get_coords(target_ptr, &mut out);
        if valid_world_xyz(out.0) {
            Some([out.0[0], out.0[1], out.0[2]])
        } else {
            None
        }
    }

    fn is_blip_handle_live(&self, _gt: &GameThread, handle: u32) -> bool {
        if handle == 0 {
            return false;
        }
        // Fast zero-call rejection against cached PoolSlab if available.
        if let Some(slab) = self.blip_slab
            && !slab_is_blip_handle_live(&slab, handle)
        {
            return false;
        }
        let Some(fn_addr) = self.addr(self.rvas.fn_blip_lookup_handle) else {
            return self
                .blip_slab
                .is_some_and(|s| slab_is_blip_handle_live(&s, handle));
        };
        // SAFETY: verified `scrThread`-free `blip_lookup_handle` (`0x015446D0`, S3 §4.3A).
        let lookup: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(fn_addr) };
        lookup(handle) != 0
    }

    fn blip_add_modifier(&mut self, _gt: &GameThread, handle: u32, mod_hash: u32) -> bool {
        if handle == 0 || mod_hash == 0 {
            return false;
        }
        let Some(fn_addr) = self.addr(self.rvas.fn_blip_add_modifier_impl) else {
            return false;
        };
        // SAFETY: verified `scrThread`-free `MAP::BLIP_ADD_MODIFIER` impl
        // (`0x044F8BA0`, S3 §2.2 & §4.3A).
        let add_fn: extern "system" fn(u32, u32) -> u8 = unsafe { core::mem::transmute(fn_addr) };
        add_fn(handle, mod_hash) != 0
    }

    fn blip_remove_modifier(&mut self, _gt: &GameThread, handle: u32, mod_hash: u32) -> bool {
        // CRITICAL: `0x044F88B0` is ONLY `scrThread`-free when `mod_hash != 0`!
        if handle == 0 || mod_hash == 0 {
            return false;
        }
        let Some(fn_addr) = self.addr(self.rvas.fn_blip_remove_modifier_impl) else {
            return false;
        };
        // SAFETY: verified `scrThread`-free `MAP::BLIP_REMOVE_MODIFIER` impl
        // (`0x044F88B0`, S3 §2.2 & §4.3A), guarded by `mod_hash != 0`.
        let rem_fn: extern "system" fn(u32, u32) -> u8 = unsafe { core::mem::transmute(fn_addr) };
        rem_fn(handle, mod_hash) != 0
    }
}
