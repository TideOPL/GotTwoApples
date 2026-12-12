// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only in-game research probe helpers for FT1 (population-type census) and
//! Phase R0 (store-robbery research).
//!
//! Every RVA and struct offset here is either already proven in `gottwoapples-game`
//! / `config/rvas.json` or statically verified against `game_scarlett_master.exe`
//! Xbox Series `1.0.2.1` (confidence levels noted inline). Zero unverified "db"
//! natives are called. Zero game memory is written except by
//! [`toggle_suppress_ambient_events`] (R0.6 mission-lock live toggle).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::entity::{
    GameThread, ScriptHandle, get_script_handle, read_heading_deg_in_slab, read_heading_rad_veh,
    read_position_in_slab, read_position_veh, read_velocity,
};
use crate::mem::{PoolSlab, USER_MAX_ADDR, USER_MIN_ADDR, veh_read};
use crate::missions::{
    RVA_GET_ACTIVE_MISSION_HASH, RVA_ON_MISSION_FLAG, RVA_SCR_THREADS,
    RVA_SET_SUPPRESS_AMBIENT_EVENTS, RVA_SUPPRESS_AMBIENT_EVENTS_FLAG,
};
use crate::ped::rvas::{
    OFF_LOCO_STANCE_CURRENT, OFF_LOCO_STANCE_TARGET, RVA_GET_PED_HEALTH_COMP,
    RVA_GET_PED_LOCO_COMP, RVA_GET_SCRIPT_TASK_STATUS_H, RVA_PED_DELETE_RECORD,
};
use crate::ped::{PedContext, PedStance, read_ped_model_hash64};
use crate::rva::RvaTable;
use crate::vehicle::{
    OFF_VEH_CLASS_BYTE, RVA_VEH_PARKED_COMP, VehicleClass, classify, read_model_hash64,
    read_vehicle_seats,
};

// ---------------------------------------------------------------------------
// Statically verified 1.0.2.1 RVAs & constants (`game_scarlett_master.exe`)
// ---------------------------------------------------------------------------

/// `INTERIOR::GET_INTERIOR_FROM_ENTITY` inner impl `fn(*const ScriptHandle) -> i32`.
///
/// **Confidence: high.** Disassembled from handler `0x03E85E00` (hash `0xA89B909E4BE89767`):
/// calls `0x007BA630` (`entity_from_script_handle`), reads `[ent + 0xA0]`/`[ent + 0xA4]`,
/// maps into `g_InteriorProxyPool` (`0x09E576C8`), lock-free and `scrThread`-free.
pub const RVA_GET_INTERIOR_FROM_ENTITY_IMPL: u64 = 0x007B_A550;

/// Global `CInteriorProxy` `fwBasePool*` (`g_InteriorProxyPool`).
///
/// **Confidence: high.** Verified from `INTERIOR::GET_INTERIOR_LOCATION_AND_NAMEHASH`
/// (`0x03EB14B0`), `INTERIOR::GET_INTERIOR_FROM_PRIMARY_VIEW` (`0x03EB1510`), and
/// `GET_INTERIOR_FROM_ENTITY` (`0x007BA550`). Note: `config/rvas.json` historically
/// labels `0x09E576C8` as `"blip_pool"`.
pub const RVA_INTERIOR_PROXY_POOL: u64 = 0x09E5_76C8;

/// Offset of the 64-bit interior name hash inside a `CInteriorProxy` pool element.
///
/// **Confidence: high.** Disassembled from `GET_INTERIOR_LOCATION_AND_NAMEHASH` (`0x03EB14F8`:
/// `mov r9, qword ptr [rcx + rax + 0x110]`).
pub const OFF_INTERIOR_PROXY_NAME_HASH: usize = 0x110;

/// `PED::_IS_PED_INTIMIDATED` inner impl `fn(CPed*) -> u8`.
///
/// **Confidence: high.** Disassembled from handler `0x04BD0D20` (hash `0x47C1D415A88864AA`):
/// reads `ent_id = [ped + 0x9C]`, calls ECS getter `0x04DA10F0(ent_id)`, tests
/// `[comp + 0x3C5] & 0x40`, then scans `[comp + 0x350]` (count `[comp + 0x3B8]`) for
/// `(entry & 0xFFFF0000) == 0x016E0000`. Lock-free, `scrThread`-free, read-only.
///
/// Note on `PED::_IS_PED_COWERING` (`0x04BCFFC0`, hash `0x0A8FE2EB4F79373F`): statically
/// verified to be a **no-op stub** in 1.0.2.1 (`mov qword ptr [rax], 0` unconditionally),
/// so it is intentionally never called; use [`CMD_ID_COWER`] with `GET_SCRIPT_TASK_STATUS`
/// and the `[comp + 0x350]` task/event ID list instead.
pub const RVA_IS_PED_INTIMIDATED_IMPL: u64 = 0x05E8_F0E0;

/// Ped task/event ECS component getter `fn(u32 ent_id) -> u64`.
///
/// **Confidence: high.** Called by `_IS_PED_INTIMIDATED` (`0x05E8F0EF`) and scenario helper
/// (`0x04FEB660`). Holds active task/event ID array at `+0x350`, `i32` count at `+0x3B8`,
/// and flags byte at `+0x3C5` (`0x40` = intimidated/active mask).
pub const RVA_PED_TASK_EVENT_COMP: u64 = 0x04DA_10F0;

/// Script task command ID for `TASK::TASK_HANDS_UP` (passed to `GET_SCRIPT_TASK_STATUS`).
///
/// **Confidence: high.** Disassembled from `TASK_HANDS_UP` impl `0x044E4910` (`0x044E4A02`:
/// `mov r8d, 0x61`).
pub const CMD_ID_HANDS_UP: u32 = 0x61;

/// Script task command ID for `TASK::TASK_COWER` (passed to `GET_SCRIPT_TASK_STATUS`).
///
/// **Confidence: high.** Disassembled from `TASK_COWER` impl `0x044EA840` (`0x044EA93F`:
/// `mov r8d, 0x1c`).
pub const CMD_ID_COWER: u32 = 0x1C;

/// `PED::IS_PED_USING_ANY_SCENARIO` inner impl `fn(CPed*, u8 include_exiting) -> u8`.
///
/// **Confidence: high.** Disassembled from handler `0x0445FC30` (hash `0x7F07AEBCA854B5CF`):
/// calls ECS scenario getter `0x04E23BB0([ped + 0x9C])` and checks bits 0..1 of `[comp + 0x10]`.
/// Lock-free, `scrThread`-free, read-only.
pub const RVA_IS_PED_USING_ANY_SCENARIO_IMPL: u64 = 0x020F_3240;

/// `TASK::_GET_SCENARIO_TYPE_OF_POINT_PED_IS_USING` inner impl `fn(CPed*) -> u32`.
///
/// **Confidence: high.** Disassembled from handler `0x0445F1E0` (hash `0xAA78625DD2FA8E44`):
/// calls `0x04E23BB0` -> `0x04FEB630` and maps the scenario index through `[0x0AB83D78]`
/// (returns [`SCENARIO_HASH_NONE`] when unused). Lock-free, `scrThread`-free; gated on
/// `IS_PED_USING_ANY_SCENARIO` for extra safety.
pub const RVA_GET_SCENARIO_TYPE_IMPL: u64 = 0x0448_3250;

/// Sentinel hash returned by [`RVA_GET_SCENARIO_TYPE_IMPL`] when no scenario is active.
///
/// **Confidence: high.** Disassembled at `0x044832B8: mov eax, 0x6c8555b7`.
pub const SCENARIO_HASH_NONE: u32 = 0x6C85_55B7;

/// Proven `CHealthComponent::IsDead(comp*) -> u8` (`config/rvas.json:932`).
pub const RVA_HEALTH_COMP_IS_DEAD: u64 = 0x007C_B350;

/// Proven `is_ped_a_player_by_id(u32 ent_id) -> u8` (`config/rvas.json:1013`).
pub const RVA_IS_PED_A_PLAYER_BY_ID: u64 = 0x04E5_2860;

/// Proven global RVA of `g_PlayerInteractionMgr` (`config/rvas.json:88`, `main:src/hook.rs`).
pub const RVA_PLAYER_INTERACTION_MGR: u64 = 0x092E_0468;

/// Proven cash slot hashes not listed separately in `config/rvas.json` (`main:src/hook.rs`
/// `refresh_cash_balances`).
pub const CASH_HOLDING_SLOT: u32 = 0x0606_76CB;
pub const CASH_SAFE_SLOT: u32 = 0xA176_8710;

/// Approximate `game_scarlett_master.exe` image size (`0x0B06D000`) used to format vtable RVAs.
const TITLE_IMAGE_SIZE_MAX: u64 = 0x0C00_0000;

/// `CEntity + 0xE8` mission-entity bit test verified from `ENTITY::IS_ENTITY_A_MISSION_ENTITY`
/// (`0x03C0D820` -> `0x020843F0`: `(word & 0x380000) == 0x180000`, i.e., internal pop 6 or 7).
const MISSION_ENTITY_MASK: u32 = 0x0038_0000;
const MISSION_ENTITY_VAL: u32 = 0x0018_0000;

/// Static `pop_internal -> pop_script` table verified at `0x06536C64` (`docs/research/traffic/NOTES.md` §1.2).
const POP_INTERNAL_TO_SCRIPT: [u8; 8] = [1, 3, 4, 5, 6, 7, 8, 9];

// ---------------------------------------------------------------------------
// Pure data types & decoders
// ---------------------------------------------------------------------------

/// Decoded `CEntity + 0xE8` population & mission-entity bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntityPopInfo {
    /// Raw 4-bit internal population type `(word >> 18) & 0xF`.
    pub pop_internal: u8,
    /// Script population type mapped via `pop_internal_to_script` (`0x06536C64`).
    pub pop_script: u8,
    /// Previous 4-bit population type `(word >> 22) & 0xF`.
    pub prev_pop: u8,
    /// Result of `IS_ENTITY_A_MISSION_ENTITY` (`(word & 0x380000) == 0x180000`, pop 6 or 7).
    pub is_mission: bool,
}

/// Maps internal 4-bit population type (`1..=8`) to the value returned by
/// `ENTITY::GET_ENTITY_POPULATION_TYPE` (`0x06536C64`). Returns `0` for `0` or `9..=15`.
#[inline]
pub const fn pop_internal_to_script(pop_internal: u8) -> u8 {
    if pop_internal >= 1 && pop_internal <= 8 {
        POP_INTERNAL_TO_SCRIPT[(pop_internal - 1) as usize]
    } else {
        0
    }
}

/// Evaluates `ENTITY::IS_ENTITY_A_MISSION_ENTITY` (`0x020843F0`) from `[entity + 0xE8]`.
#[inline]
pub const fn is_mission_entity_from_pop_word(pop_word: u32) -> bool {
    (pop_word & MISSION_ENTITY_MASK) == MISSION_ENTITY_VAL
}

/// Decodes all population/mission bits from `[entity + 0xE8]`.
#[inline]
pub const fn decode_entity_pop_info(pop_word: u32) -> EntityPopInfo {
    let pop_internal = ((pop_word >> 18) & 0xF) as u8;
    let prev_pop = ((pop_word >> 22) & 0xF) as u8;
    EntityPopInfo {
        pop_internal,
        pop_script: pop_internal_to_script(pop_internal),
        prev_pop,
        is_mission: is_mission_entity_from_pop_word(pop_word),
    }
}

/// Live interior identity for an entity (`handle = 0` means exterior / none).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InteriorInfo {
    pub handle: u32,
    pub name_hash: u64,
}

/// Live scenario state for a ped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PedScenarioInfo {
    pub using_scenario: bool,
    /// Active scenario hash (`0` when none / sentinel `0x6C8555B7`).
    pub scenario_hash: u32,
}

/// Live Story Mode cash balances (wallet+holding, bank+safe, pocket) read via
/// `CInventory::GetCurrencyBalance` (ported from `main:src/hook.rs` `refresh_cash_balances`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CashBalances {
    pub wallet: i64,
    pub bank: i64,
    pub pocket: i64,
}

/// Local wanted stars and police dispatch table counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WantedDispatchSnapshot {
    pub wanted_level: i32,
    /// `byte [dispatch_unit_count]` (`0x09999FF8`).
    pub dispatch_unit_count: u8,
    /// `byte [dispatch_unit_count + 1]` (`0x09999FF9`, active player records).
    pub dispatch_active_count: u8,
    /// Number of non-null record pointers in `dispatch_unit_table` (`0x09999C80`, 110 slots).
    pub dispatch_live_slots: u8,
}

/// Read-only summary of one entry in `g_PlayerInteractionMgr` (`[imgr + 0x40][i]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InteractionEntry {
    /// Entry vtable RVA (if inside the title image) or raw low 32 bits of `[entry + 0x00]`.
    pub entry_tag: u32,
    /// Object vtable RVA (if `[entry + 0x08]` points to a title-vtable object), else `0`.
    pub obj_vt_rva: u32,
    /// Flags word at `[entry + 0x10]` (`0x10` = ForceDisabled, `1<<29` = locked).
    pub flags: u32,
}

/// Read-only snapshot of `g_PlayerInteractionMgr` (`0x092E0468`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InteractionMgrSnapshot {
    pub total_count: u32,
    pub secondary_count: u32,
    pub entries: Vec<InteractionEntry>,
}

/// One active `GtaThread` entry read from `g_scr_threads` (`0x09DF7858`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScriptThreadEntry {
    pub tid: u32,
    pub script_hash: u32,
    pub state: u8,
}

/// Behaviour/state snapshot for the nearest ped within 8 m (store clerk probe).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClerkBehaviorState {
    pub intimidated: bool,
    pub hands_up_status: Option<i32>,
    pub cower_status: Option<i32>,
    pub stance: Option<PedStance>,
    pub is_dead: bool,
    pub is_cop: bool,
    pub scenario: PedScenarioInfo,
    /// High-16-bit task/event type IDs from `[comp(0x04DA10F0) + 0x350]` (e.g. `0x016E` = intimidated).
    pub active_task_ids: Vec<u16>,
}

/// One ped captured by the FT1 population census.
#[derive(Clone, Debug, PartialEq)]
pub struct CensusPed {
    pub entity: u64,
    pub dist_m: f32,
    pub pop: EntityPopInfo,
    pub model_hash: u64,
    pub in_vehicle: bool,
    pub seat_idx: Option<u8>,
    pub scenario: PedScenarioInfo,
    pub is_player: bool,
    pub is_cop: bool,
    pub is_dead: bool,
    pub is_copy: bool,
}

/// One vehicle captured by the FT1 population census.
#[derive(Clone, Debug, PartialEq)]
pub struct CensusVehicle {
    pub entity: u64,
    pub dist_m: f32,
    pub pop: EntityPopInfo,
    pub model_hash: u64,
    pub driver_present: bool,
    pub occupant_count: u8,
    pub speed_mps: Option<f32>,
    pub class: VehicleClass,
    pub raw_class_byte: Option<u8>,
    pub parked_flags: Option<u32>,
    pub is_copy: bool,
}

/// Full result of one FT1 population census within `radius_m` of the local player.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CensusSnapshot {
    pub local_pos: [f32; 3],
    pub local_interior: InteriorInfo,
    pub radius_m: f32,
    pub peds: Vec<CensusPed>,
    pub vehicles: Vec<CensusVehicle>,
    /// Histogram of `(pop_internal, pop_script) -> (ped_count, veh_count)`.
    pub pop_histogram: BTreeMap<(u8, u8), (u32, u32)>,
}

/// Nearest ped snapshot used by the robbery probe and store-marker key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NearestPedInfo {
    pub entity: u64,
    pub dist_m: f32,
    pub pos: [f32; 3],
    pub model_hash: u64,
    pub pop: EntityPopInfo,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

#[inline]
fn resolve_addr(base: u64, rva: u64) -> Option<usize> {
    if base < USER_MIN_ADDR as u64 || rva == 0 {
        return None;
    }
    let addr = base.checked_add(rva)?;
    let addr_u = usize::try_from(addr).ok()?;
    (USER_MIN_ADDR..USER_MAX_ADDR).contains(&addr_u).then_some(addr_u)
}

#[inline]
fn rva_or(rvas: &RvaTable, key: &str, fallback: u64) -> u64 {
    if rvas.get_raw(key) == Some(0) {
        return 0;
    }
    rvas.get(key).unwrap_or(fallback)
}

#[inline]
fn vtable_to_rva_or_lo(base: u64, ptr: u64) -> u32 {
    if ptr >= base && ptr - base < TITLE_IMAGE_SIZE_MAX {
        (ptr - base) as u32
    } else {
        ptr as u32
    }
}

#[inline]
fn read_entity_id_fast(slab: Option<&PoolSlab>, ent: u64, rvas: &RvaTable) -> Option<u32> {
    let off = rvas.ped_entity_id as usize;
    match slab {
        Some(s) => s.read_field_in_entity::<u32>(ent as usize, off),
        None => (ent as usize).checked_add(off).and_then(veh_read::<u32>),
    }
}

#[inline]
fn read_pop_word_fast(slab: Option<&PoolSlab>, ent: u64, rvas: &RvaTable) -> Option<u32> {
    let off = rvas.entity_pop_flags_off as usize;
    match slab {
        Some(s) => s.read_field_in_entity::<u32>(ent as usize, off),
        None => (ent as usize).checked_add(off).and_then(veh_read::<u32>),
    }
}

// ---------------------------------------------------------------------------
// Game-thread read-only probe functions
// ---------------------------------------------------------------------------

/// Reads live Story Mode wallet (+holding), bank (+safe), and pocket `CURRENCY_CASH` balances.
///
/// Ported directly from `main:src/hook.rs` (`refresh_cash_balances` / `read_local_ped_inventory_primary`).
pub fn read_cash_balances(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    local_ped: u64,
) -> Option<CashBalances> {
    if base < USER_MIN_ADDR as u64 || (local_ped as usize) < USER_MIN_ADDR {
        return None;
    }
    let fn_get_bal_rva = rvas.get("inv_get_currency_balance")?;
    let cash_hash = rvas.get("currency_cash_hash")? as u32;
    let ent_id = read_entity_id_fast(None, local_ped, rvas)?;

    let mut inv = 0u64;
    for key in ["get_ped_inventory", "get_ped_inv_alt"] {
        if let Some(fn_rva) = rvas.get(key)
            && let Some(fn_addr) = resolve_addr(base, fn_rva)
        {
            // SAFETY: verified 1-arg ECS component getter `(u32 ent_id) -> CPedInventory*`
            // (`config/rvas.json:557-558`, `main:src/hook.rs`), invoked on `&GameThread`.
            let get_inv: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(fn_addr) };
            let ptr = get_inv(ent_id);
            if (ptr as usize) >= USER_MIN_ADDR {
                inv = ptr;
                break;
            }
        }
    }
    if (inv as usize) < USER_MIN_ADDR {
        return None;
    }

    let get_bal_addr = resolve_addr(base, fn_get_bal_rva)?;
    // SAFETY: verified 3-arg `CInventory::GetCurrencyBalance(inv, currency_hash, slot_hash) -> i64`
    // (`config/rvas.json:600`, `main:src/hook.rs`), read-only, invoked on `&GameThread`.
    let get_bal: extern "system" fn(u64, u32, u32) -> i64 =
        unsafe { core::mem::transmute(get_bal_addr) };

    let wallet = rvas
        .get("cash_wallet_slot")
        .map(|slot| {
            get_bal(inv, cash_hash, slot as u32)
                .saturating_add(get_bal(inv, cash_hash, CASH_HOLDING_SLOT))
        })
        .unwrap_or(0);
    let bank = rvas
        .get("cash_bank_slot")
        .map(|slot| {
            get_bal(inv, cash_hash, slot as u32)
                .saturating_add(get_bal(inv, cash_hash, CASH_SAFE_SLOT))
        })
        .unwrap_or(0);
    let pocket = rvas
        .get("cash_pocket_slot")
        .map(|slot| get_bal(inv, cash_hash, slot as u32))
        .unwrap_or(0);

    Some(CashBalances {
        wallet,
        bank,
        pocket,
    })
}

/// Reads the local player's wanted level (`wanted_level_off` + net-player floor) and
/// police dispatch unit counters (`dispatch_unit_count` / `dispatch_unit_table`).
pub fn read_wanted_and_dispatch(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    local_ped: u64,
) -> WantedDispatchSnapshot {
    let mut snap = WantedDispatchSnapshot::default();
    if base < USER_MIN_ADDR as u64 {
        return snap;
    }

    if (local_ped as usize) >= USER_MIN_ADDR
        && let Some(ent_id) = read_entity_id_fast(None, local_ped, rvas)
    {
        let mut stars = 0i32;
        if let Some(wc_rva) = rvas.get("get_wanted_comp_ex")
            && let Some(w_off) = rvas.get("wanted_level_off")
            && let Some(wc_addr) = resolve_addr(base, wc_rva)
        {
            // SAFETY: verified 1-arg `get_wanted_comp_ex(u32 ent_id) -> CWantedComp*`
            // (`config/rvas.json:532`, `main:src/hook.rs`), read-only, `&GameThread`.
            let get_wc: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(wc_addr) };
            let wc = get_wc(ent_id);
            if (wc as usize) >= USER_MIN_ADDR
                && let Some(addr) = (wc as usize).checked_add(w_off as usize)
                && let Some(cur) = veh_read::<i32>(addr)
            {
                stars = stars.max(cur);
            }
        }
        if let Some(np_rva) = rvas.get("get_ped_net_player")
            && let Some(np_addr) = resolve_addr(base, np_rva)
        {
            // SAFETY: verified 3-arg `get_ped_net_player(u32 ent_id, 0, 0) -> CNetGamePlayer*`
            // (`config/rvas.json:533`, `main:src/hook.rs`), read-only, `&GameThread`.
            let get_np: extern "system" fn(u32, u8, u8) -> u64 =
                unsafe { core::mem::transmute(np_addr) };
            let np = get_np(ent_id, 0, 0);
            if (np as usize) >= USER_MIN_ADDR
                && let Some(addr) = (np as usize).checked_add(0xB224)
                && let Some(floor) = veh_read::<i32>(addr)
            {
                stars = stars.max(floor);
            }
        }
        snap.wanted_level = stars;
    }

    let count_rva = rva_or(rvas, "dispatch_unit_count", rvas.dispatch_unit_count);
    if let Some(addr) = resolve_addr(base, count_rva) {
        snap.dispatch_unit_count = veh_read::<u8>(addr).unwrap_or(0);
        if let Some(next_addr) = addr.checked_add(1) {
            snap.dispatch_active_count = veh_read::<u8>(next_addr).unwrap_or(0);
        }
    }

    let table_rva = rva_or(rvas, "dispatch_unit_table", rvas.dispatch_unit_table);
    if let Some(table_addr) = resolve_addr(base, table_rva) {
        let mut live = 0u8;
        for i in 0..110usize {
            let Some(slot_addr) = table_addr.checked_add(i * 8) else {
                break;
            };
            if let Some(rec) = veh_read::<u64>(slot_addr)
                && (rec as usize) >= USER_MIN_ADDR
            {
                live = live.saturating_add(1);
            }
        }
        snap.dispatch_live_slots = live;
    }

    snap
}

/// Reads an entity's interior handle (`GET_INTERIOR_FROM_ENTITY` `0x007BA550`) and resolves
/// its interior name hash directly from `g_InteriorProxyPool` (`0x09E576C8`, `+0x110`) via
/// read-only VEH reads.
pub fn read_entity_interior(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ent: u64,
) -> InteriorInfo {
    if base < USER_MIN_ADDR as u64 || (ent as usize) < USER_MIN_ADDR {
        return InteriorInfo::default();
    }
    let Some(handle) = get_script_handle(gt, base, rvas, ent) else {
        return InteriorInfo::default();
    };
    let fn_rva = rva_or(
        rvas,
        "get_interior_from_entity_h",
        RVA_GET_INTERIOR_FROM_ENTITY_IMPL,
    );
    let Some(fn_addr) = resolve_addr(base, fn_rva) else {
        return InteriorInfo::default();
    };
    // SAFETY: statically verified 1.0.2.1 `GET_INTERIOR_FROM_ENTITY` impl `0x007BA550`
    // (`fn(*const ScriptHandle) -> i32`, lock-free, `scrThread`-free, read-only).
    let get_int: extern "system" fn(*const ScriptHandle) -> i32 =
        unsafe { core::mem::transmute(fn_addr) };
    let raw_handle = get_int(&handle);
    if raw_handle <= 0 {
        return InteriorInfo::default();
    }
    let int_handle = raw_handle as u32;
    let name_hash = read_interior_name_hash_from_pool(base, rvas, int_handle).unwrap_or(0);
    InteriorInfo {
        handle: int_handle,
        name_hash,
    }
}

/// Pure read-only lookup of `CInteriorProxy + 0x110` (`name_hash`) in `g_InteriorProxyPool`
/// (`0x09E576C8`), mirroring `INTERIOR::GET_INTERIOR_LOCATION_AND_NAMEHASH` (`0x03EB14B0`).
fn read_interior_name_hash_from_pool(base: u64, rvas: &RvaTable, int_handle: u32) -> Option<u64> {
    if int_handle == 0 {
        return None;
    }
    let pool_rva = rva_or(rvas, "g_interior_proxy_pool", RVA_INTERIOR_PROXY_POOL);
    let pool_ptr_addr = resolve_addr(base, pool_rva)?;
    let pool = veh_read::<u64>(pool_ptr_addr)? as usize;
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&pool) {
        return None;
    }
    let storage = veh_read::<u64>(pool)? as usize;
    let elem_size = veh_read::<u32>(pool.checked_add(0x08)?)? as usize;
    let max_count = veh_read::<u32>(pool.checked_add(0x0C)?)? as usize;
    let flags_ptr = veh_read::<u64>(pool.checked_add(0x28)?)? as usize;
    let live_mask = veh_read::<u32>(pool.checked_add(0x30)?)?;
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&storage)
        || !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&flags_ptr)
        || elem_size < OFF_INTERIOR_PROXY_NAME_HASH + 8
    {
        return None;
    }
    let idx = (int_handle >> 8) as usize;
    if idx >= max_count {
        return None;
    }
    let fl = veh_read::<u32>(flags_ptr.checked_add(idx.checked_mul(4)?)?)?;
    if (!fl & live_mask) != 0 {
        return None;
    }
    if ((fl ^ (int_handle << 24)) & 0x7F00_0000) != 0 {
        return None;
    }
    let elem_addr = storage.checked_add(idx.checked_mul(elem_size)?)?;
    veh_read::<u64>(elem_addr.checked_add(OFF_INTERIOR_PROXY_NAME_HASH)?)
}

/// Reads whether `ped` is using a scenario and its scenario type hash (0 if none).
pub fn read_ped_scenario(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped: u64,
) -> PedScenarioInfo {
    if base < USER_MIN_ADDR as u64 || (ped as usize) < USER_MIN_ADDR {
        return PedScenarioInfo::default();
    }
    let fn_using_rva = rva_or(
        rvas,
        "is_ped_using_any_scenario_impl",
        RVA_IS_PED_USING_ANY_SCENARIO_IMPL,
    );
    let Some(fn_using_addr) = resolve_addr(base, fn_using_rva) else {
        return PedScenarioInfo::default();
    };
    // SAFETY: statically verified 1.0.2.1 `IS_PED_USING_ANY_SCENARIO` impl `0x020F3240`
    // (`fn(CPed*, u8 include_exiting) -> u8`, lock-free, `scrThread`-free, read-only).
    let is_using: extern "system" fn(u64, u8) -> u8 =
        unsafe { core::mem::transmute(fn_using_addr) };
    let using_scenario = is_using(ped, 1) != 0;
    if !using_scenario {
        return PedScenarioInfo {
            using_scenario: false,
            scenario_hash: 0,
        };
    }
    let fn_type_rva = rva_or(
        rvas,
        "get_scenario_type_ped_is_using_impl",
        RVA_GET_SCENARIO_TYPE_IMPL,
    );
    let scenario_hash = resolve_addr(base, fn_type_rva)
        .map(|addr| {
            // SAFETY: statically verified 1.0.2.1 `_GET_SCENARIO_TYPE_OF_POINT_PED_IS_USING`
            // impl `0x04483250` (`fn(CPed*) -> u32`, lock-free, `scrThread`-free, read-only).
            let get_type: extern "system" fn(u64) -> u32 = unsafe { core::mem::transmute(addr) };
            let h = get_type(ped);
            if h == SCENARIO_HASH_NONE { 0 } else { h }
        })
        .unwrap_or(0);
    PedScenarioInfo {
        using_scenario,
        scenario_hash,
    }
}

/// Reads whether `ped` is marked as a cop via `ped_delete_record` (`+0x3C` bit 0,
/// verified in `docs/research/police/NOTES.md` §Q1).
pub fn read_ped_is_cop(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped_slab: Option<&PoolSlab>,
    ped: u64,
) -> bool {
    let Some(ent_id) = read_entity_id_fast(ped_slab, ped, rvas) else {
        return false;
    };
    let fn_rva = rva_or(rvas, "ped_delete_record", RVA_PED_DELETE_RECORD);
    let Some(fn_addr) = resolve_addr(base, fn_rva) else {
        return false;
    };
    // SAFETY: verified ECS ped component getter `ped_delete_record(u32 ent_id) -> comp*`.
    let get_rec: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(fn_addr) };
    let comp = get_rec(ent_id) as usize;
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&comp) {
        return false;
    }
    comp.checked_add(0x3C)
        .and_then(veh_read::<u8>)
        .is_some_and(|b| (b & 1) != 0)
}

/// Reads whether `ped` is dead via proven `get_ped_health_comp` + `health_comp_is_dead`.
pub fn read_ped_is_dead(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped_slab: Option<&PoolSlab>,
    ped: u64,
) -> bool {
    let Some(ent_id) = read_entity_id_fast(ped_slab, ped, rvas) else {
        return false;
    };
    let get_hc_rva = rva_or(rvas, "get_ped_health_comp", RVA_GET_PED_HEALTH_COMP);
    let is_dead_rva = rva_or(rvas, "health_comp_is_dead", RVA_HEALTH_COMP_IS_DEAD);
    let (Some(get_hc_addr), Some(is_dead_addr)) =
        (resolve_addr(base, get_hc_rva), resolve_addr(base, is_dead_rva))
    else {
        return false;
    };
    // SAFETY: verified `get_ped_health_comp(u32) -> comp*` and `health_comp_is_dead(comp*) -> u8`.
    let get_hc: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(get_hc_addr) };
    let comp = get_hc(ent_id);
    if (comp as usize) < USER_MIN_ADDR {
        return false;
    }
    let is_dead: extern "system" fn(u64) -> u8 = unsafe { core::mem::transmute(is_dead_addr) };
    is_dead(comp) != 0
}

/// Reads whether `ped` is a player ped via proven `is_ped_a_player_by_id`.
pub fn read_ped_is_player(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped_slab: Option<&PoolSlab>,
    ped: u64,
) -> bool {
    let Some(ent_id) = read_entity_id_fast(ped_slab, ped, rvas) else {
        return false;
    };
    let fn_rva = rva_or(rvas, "is_ped_a_player_by_id", RVA_IS_PED_A_PLAYER_BY_ID);
    let Some(fn_addr) = resolve_addr(base, fn_rva) else {
        return false;
    };
    // SAFETY: verified `is_ped_a_player_by_id(u32 ent_id) -> u8`.
    let f: extern "system" fn(u32) -> u8 = unsafe { core::mem::transmute(fn_addr) };
    f(ent_id) != 0
}

/// Reads intimidation, hands-up/cower script task statuses, stance, scenario, and active
/// task/event type IDs for the nearest ped (clerk) within 8 m.
pub fn read_clerk_behavior(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped_slab: Option<&PoolSlab>,
    ped: u64,
) -> ClerkBehaviorState {
    let mut out = ClerkBehaviorState::default();
    if base < USER_MIN_ADDR as u64 || (ped as usize) < USER_MIN_ADDR {
        return out;
    }

    // 1. `_IS_PED_INTIMIDATED` (`0x05E8F0E0`, high confidence, verified in 1.0.2.1).
    let fn_intim_rva = rva_or(rvas, "is_ped_intimidated_impl", RVA_IS_PED_INTIMIDATED_IMPL);
    if let Some(fn_addr) = resolve_addr(base, fn_intim_rva) {
        // SAFETY: statically verified 1.0.2.1 `_IS_PED_INTIMIDATED` impl `0x05E8F0E0(CPed*) -> u8`.
        let f: extern "system" fn(u64) -> u8 = unsafe { core::mem::transmute(fn_addr) };
        out.intimidated = f(ped) != 0;
    }

    // 2. Active task/event type IDs from `[comp(0x04DA10F0) + 0x350]` (count at `+0x3B8`).
    if let Some(ent_id) = read_entity_id_fast(ped_slab, ped, rvas) {
        let fn_comp_rva = rva_or(rvas, "ped_task_event_comp", RVA_PED_TASK_EVENT_COMP);
        if let Some(fn_addr) = resolve_addr(base, fn_comp_rva) {
            // SAFETY: statically verified ECS getter `0x04DA10F0(u32 ent_id) -> comp*`
            // called by `_IS_PED_INTIMIDATED` (`0x05E8F0EF`).
            let get_comp: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(fn_addr) };
            let comp = get_comp(ent_id) as usize;
            if (USER_MIN_ADDR..USER_MAX_ADDR).contains(&comp)
                && let Some(cnt) = comp.checked_add(0x3B8).and_then(veh_read::<i32>)
                && cnt > 0
            {
                let limit = (cnt as usize).min(24);
                let mut ids = Vec::with_capacity(limit);
                for i in 0..limit {
                    if let Some(word) = comp.checked_add(0x350 + i * 4).and_then(veh_read::<u32>) {
                        let ty = (word >> 16) as u16;
                        if ty != 0 && !ids.contains(&ty) {
                            ids.push(ty);
                        }
                    }
                }
                ids.sort_unstable();
                out.active_task_ids = ids;
            }
        }

        // 3. Stance via proven `get_ped_loco_comp` (`+0x14` / `+0x18`).
        let fn_loco_rva = rva_or(rvas, "get_ped_loco_comp", RVA_GET_PED_LOCO_COMP);
        if let Some(fn_addr) = resolve_addr(base, fn_loco_rva) {
            // SAFETY: verified `get_ped_loco_comp(u32 ent_id) -> comp*`.
            let get_loco: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(fn_addr) };
            let loco = get_loco(ent_id) as usize;
            if (USER_MIN_ADDR..USER_MAX_ADDR).contains(&loco) {
                let cur = loco
                    .checked_add(OFF_LOCO_STANCE_CURRENT as usize)
                    .and_then(veh_read::<u32>)
                    .unwrap_or(u32::MAX);
                let tgt = loco
                    .checked_add(OFF_LOCO_STANCE_TARGET as usize)
                    .and_then(veh_read::<u32>)
                    .unwrap_or(u32::MAX);
                out.stance = PedStance::from_loco_words(cur, tgt);
            }
        }
    }

    // 4. Hands-up (`0x61`) & Cower (`0x1C`) via proven `GET_SCRIPT_TASK_STATUS` (`0x044F5070`).
    let fn_status_rva = rva_or(
        rvas,
        "get_script_task_status_h",
        RVA_GET_SCRIPT_TASK_STATUS_H,
    );
    if let Some(fn_addr) = resolve_addr(base, fn_status_rva)
        && let Some(handle) = get_script_handle(gt, base, rvas, ped)
    {
        // SAFETY: proven `TASK::GET_SCRIPT_TASK_STATUS(*const ScriptHandle, u32 cmd_id) -> i32`.
        let get_status: extern "system" fn(*const ScriptHandle, u32) -> i32 =
            unsafe { core::mem::transmute(fn_addr) };
        out.hands_up_status = Some(get_status(&handle, CMD_ID_HANDS_UP));
        out.cower_status = Some(get_status(&handle, CMD_ID_COWER));
    }

    out.is_dead = read_ped_is_dead(gt, base, rvas, ped_slab, ped);
    out.is_cop = read_ped_is_cop(gt, base, rvas, ped_slab, ped);
    out.scenario = read_ped_scenario(gt, base, rvas, ped);
    out
}

/// Pure read-only snapshot of `g_PlayerInteractionMgr` (`0x092E0468`).
pub fn read_interaction_mgr_snapshot(base: u64, rvas: &RvaTable) -> InteractionMgrSnapshot {
    let mut snap = InteractionMgrSnapshot::default();
    let imgr_rva = rva_or(rvas, "player_interaction_mgr", RVA_PLAYER_INTERACTION_MGR);
    let Some(imgr_ptr_addr) = resolve_addr(base, imgr_rva) else {
        return snap;
    };
    let Some(imgr_u64) = veh_read::<u64>(imgr_ptr_addr) else {
        return snap;
    };
    let imgr = imgr_u64 as usize;
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&imgr) {
        return snap;
    }

    let count = imgr
        .checked_add(0x3C)
        .and_then(veh_read::<u32>)
        .unwrap_or(0)
        .min(256);
    let secondary_count = imgr
        .checked_add(0x4C)
        .and_then(veh_read::<u32>)
        .unwrap_or(0);
    snap.total_count = count;
    snap.secondary_count = secondary_count;

    let Some(arr_u64) = imgr.checked_add(0x40).and_then(veh_read::<u64>) else {
        return snap;
    };
    let arr = arr_u64 as usize;
    if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&arr) || count == 0 {
        return snap;
    }

    let limit = (count as usize).min(32);
    snap.entries.reserve(limit);
    for i in 0..limit {
        let Some(slot_addr) = arr.checked_add(i * 8) else {
            break;
        };
        let Some(entry_u64) = veh_read::<u64>(slot_addr) else {
            break;
        };
        let entry = entry_u64 as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&entry) {
            continue;
        }
        let w0 = veh_read::<u64>(entry).unwrap_or(0);
        let obj_u64 = entry
            .checked_add(0x08)
            .and_then(veh_read::<u64>)
            .unwrap_or(0);
        let obj_vt_rva = if (USER_MIN_ADDR..USER_MAX_ADDR).contains(&(obj_u64 as usize)) {
            veh_read::<u64>(obj_u64 as usize)
                .map(|vt| vtable_to_rva_or_lo(base, vt))
                .unwrap_or(0)
        } else {
            0
        };
        let flags = entry
            .checked_add(0x10)
            .and_then(veh_read::<u32>)
            .unwrap_or(0);
        snap.entries.push(InteractionEntry {
            entry_tag: vtable_to_rva_or_lo(base, w0),
            obj_vt_rva,
            flags,
        });
    }
    snap
}

/// Pure read-only snapshot of active script threads from `g_scr_threads` (`0x09DF7858`).
pub fn read_active_script_threads(base: u64, rvas: &RvaTable) -> Vec<ScriptThreadEntry> {
    let mut out = Vec::new();
    let threads_rva = rva_or(rvas, "g_scr_threads", RVA_SCR_THREADS);
    let Some(threads_addr) = resolve_addr(base, threads_rva) else {
        return out;
    };
    let off_id = rvas.get("scr_thread_id").unwrap_or(0x348) as usize;
    let off_state = rvas.get("scr_thread_state").unwrap_or(0x344) as usize;
    let off_hash = rvas.get("scr_thread_script_hash").unwrap_or(0x2B8) as usize;

    let Some(arr_ptr_u64) = veh_read::<u64>(threads_addr) else {
        return out;
    };
    let Some(arr_cnt) = threads_addr.checked_add(8).and_then(veh_read::<u16>) else {
        return out;
    };
    let arr_ptr = arr_ptr_u64 as usize;
    if arr_cnt == 0 || !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&arr_ptr) {
        return out;
    }

    for i in 0..usize::from(arr_cnt).min(512) {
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
        let tid = tptr.checked_add(off_id).and_then(veh_read::<u32>).unwrap_or(0);
        if tid == 0 {
            continue;
        }
        let state = tptr
            .checked_add(off_state)
            .and_then(veh_read::<u8>)
            .unwrap_or(0xFF);
        if state >= 2 {
            continue;
        }
        let script_hash = tptr
            .checked_add(off_hash)
            .and_then(veh_read::<u32>)
            .unwrap_or(0);
        if script_hash == 0 {
            continue;
        }
        out.push(ScriptThreadEntry {
            tid,
            script_hash,
            state,
        });
    }
    out.sort_unstable_by_key(|e| (e.tid, e.script_hash));
    out
}

/// Cached `slot_low -> script_hash` index of `g_ScriptStore`, built once on probe start
/// so 100 ms diffs only scan the small `g_script_store_alloc_bitset` (~1 KiB).
#[derive(Clone, Debug, Default)]
pub struct ScriptStoreCache {
    /// Pairs `(slot_low, script_hash)` extracted from `g_script_store_entries`.
    slot_hashes: Vec<(u32, u32)>,
}

impl ScriptStoreCache {
    /// Reads `g_script_store_entries` once (read-only VEH reads) to map each slot to its hash.
    pub fn build_from_memory(base: u64, rvas: &RvaTable) -> Self {
        let mut slot_hashes = Vec::new();
        let (Some(entries_rva), Some(count_rva)) = (
            rvas.get("g_script_store_entries"),
            rvas.get("g_script_store_entry_count"),
        ) else {
            return Self { slot_hashes };
        };
        let (Some(entries_ptr_addr), Some(count_addr)) =
            (resolve_addr(base, entries_rva), resolve_addr(base, count_rva))
        else {
            return Self { slot_hashes };
        };
        let Some(entries_u64) = veh_read::<u64>(entries_ptr_addr) else {
            return Self { slot_hashes };
        };
        let entries = entries_u64 as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&entries) {
            return Self { slot_hashes };
        }
        let count = veh_read::<u32>(count_addr).unwrap_or(0).min(8192) as usize;
        slot_hashes.reserve(count);
        for i in 0..count {
            let Some(addr) = entries.checked_add(i * 12) else {
                break;
            };
            let Some(hash) = veh_read::<u32>(addr) else {
                break;
            };
            if hash == 0 {
                continue;
            }
            let Some(raw_slot) = addr.checked_add(4).and_then(veh_read::<u32>) else {
                break;
            };
            let slot_low = raw_slot & 0x003F_FFFF;
            if raw_slot != u32::MAX && slot_low != 0x003F_FFFF && slot_low < 65_536 {
                slot_hashes.push((slot_low, hash));
            }
        }
        slot_hashes.sort_unstable();
        slot_hashes.dedup();
        Self { slot_hashes }
    }

    /// Scans `g_script_store_alloc_bitset` and returns the set of currently loaded script hashes.
    pub fn read_loaded_hashes(&self, base: u64, rvas: &RvaTable) -> BTreeSet<u32> {
        let mut loaded = BTreeSet::new();
        if self.slot_hashes.is_empty() {
            return loaded;
        }
        let Some(bitset_rva) = rvas.get("g_script_store_alloc_bitset") else {
            return loaded;
        };
        let Some(bitset_ptr_addr) = resolve_addr(base, bitset_rva) else {
            return loaded;
        };
        let Some(bitset_u64) = veh_read::<u64>(bitset_ptr_addr) else {
            return loaded;
        };
        let bitset = bitset_u64 as usize;
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&bitset) {
            return loaded;
        }

        let mut cached_byte_idx = usize::MAX;
        let mut cached_byte = 0u8;
        for &(slot_low, hash) in &self.slot_hashes {
            let byte_idx = (slot_low >> 3) as usize;
            if byte_idx != cached_byte_idx {
                cached_byte_idx = byte_idx;
                cached_byte = bitset
                    .checked_add(byte_idx)
                    .and_then(veh_read::<u8>)
                    .unwrap_or(0);
            }
            if (cached_byte & (1u8 << (slot_low & 7))) != 0 {
                loaded.insert(hash);
            }
        }
        loaded
    }
}

/// Reads `(get_active_mission_hash(), g_bOnMission)` using proven RVAs from `missions::backend`.
pub fn read_active_mission_status(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
) -> (u32, Option<u8>) {
    let hash_rva = rva_or(rvas, "get_active_mission_hash", RVA_GET_ACTIVE_MISSION_HASH);
    let active_hash = resolve_addr(base, hash_rva)
        .map(|addr| {
            // SAFETY: proven 0-arg read-only `get_active_mission_hash() -> u32` (`0x0289E1E0`).
            let f: extern "system" fn() -> u32 = unsafe { core::mem::transmute(addr) };
            f()
        })
        .unwrap_or(0);
    let on_mission_rva = rva_or(rvas, "g_b_on_mission", RVA_ON_MISSION_FLAG);
    let on_mission = resolve_addr(base, on_mission_rva).and_then(veh_read::<u8>);
    (active_hash, on_mission)
}

/// Reads the live `suppress_ambient_events` byte (`0x092C740B`), flips it via proven
/// `EVENT::_SET_SUPPRESS_AMBIENT_EVENTS` (`0x03C23730`), and returns `Some((before, after))`.
///
/// This is the ONLY probe function that writes game state (explicitly authorized for R0.6).
pub fn toggle_suppress_ambient_events(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
) -> Option<(bool, bool)> {
    let flag_rva = rva_or(
        rvas,
        "g_suppress_ambient_events",
        RVA_SUPPRESS_AMBIENT_EVENTS_FLAG,
    );
    let fn_rva = rva_or(
        rvas,
        "set_suppress_ambient_events",
        RVA_SET_SUPPRESS_AMBIENT_EVENTS,
    );
    let flag_addr = resolve_addr(base, flag_rva)?;
    let fn_addr = resolve_addr(base, fn_rva)?;
    let before = veh_read::<u8>(flag_addr)? != 0;
    let target = !before;
    // SAFETY: proven `scrThread`-free `EVENT::_SET_SUPPRESS_AMBIENT_EVENTS(u8)` (`0x03C23730`).
    let set_fn: extern "system" fn(u8) = unsafe { core::mem::transmute(fn_addr) };
    set_fn(u8::from(target));
    let after = veh_read::<u8>(flag_addr).map_or(target, |b| b != 0);
    Some((before, after))
}

/// Finds the nearest live non-local ped within `max_radius_m` of `center`.
pub fn find_nearest_ped(
    ped_slab: &PoolSlab,
    rvas: &RvaTable,
    local_ped: u64,
    center: [f32; 3],
    max_radius_m: f32,
) -> Option<NearestPedInfo> {
    if !max_radius_m.is_finite() || max_radius_m <= 0.0 {
        return None;
    }
    let max_sq = max_radius_m * max_radius_m;
    let ped_ctx = PedContext::new(0, rvas, Some(ped_slab), None);
    let mut best: Option<(f32, NearestPedInfo)> = None;

    for slot in 0..ped_slab.max_count {
        let Some(fl) = ped_slab.read_slot_flags(slot) else {
            continue;
        };
        if !ped_slab.is_flags_live(fl) {
            continue;
        }
        let Some(ent_usize) = ped_slab.entity_ptr(slot) else {
            continue;
        };
        let ent = ent_usize as u64;
        if ent == local_ped {
            continue;
        }
        let Some(vt) = ped_slab.read_field_in_entity::<u64>(ent_usize, 0) else {
            continue;
        };
        if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&(vt as usize)) {
            continue;
        }
        let Some(pos) = read_position_in_slab(ped_slab, ent_usize, rvas) else {
            continue;
        };
        let dx = pos[0] - center[0];
        let dy = pos[1] - center[1];
        let dz = pos[2] - center[2];
        let dist_sq = dx * dx + dy * dy + dz * dz;
        if dist_sq > max_sq {
            continue;
        }
        if best.as_ref().is_none_or(|(b_sq, _)| dist_sq < *b_sq) {
            let pop_word = read_pop_word_fast(Some(ped_slab), ent, rvas).unwrap_or(0);
            let pop = decode_entity_pop_info(pop_word);
            let model_hash = read_ped_model_hash64(&ped_ctx, ent);
            best = Some((
                dist_sq,
                NearestPedInfo {
                    entity: ent,
                    dist_m: dist_sq.sqrt(),
                    pos,
                    model_hash,
                    pop,
                },
            ));
        }
    }

    best.map(|(_, info)| info)
}

/// Reads the local player's position and heading in degrees (`0.0..360.0`).
pub fn read_local_pos_and_heading(
    ped_slab: Option<&PoolSlab>,
    rvas: &RvaTable,
    local_ped: u64,
) -> Option<([f32; 3], f32)> {
    let ent_u = local_ped as usize;
    if ent_u < USER_MIN_ADDR {
        return None;
    }
    let pos = ped_slab
        .and_then(|s| read_position_in_slab(s, ent_u, rvas))
        .or_else(|| read_position_veh(ent_u, rvas))?;
    let heading_deg = ped_slab
        .and_then(|s| read_heading_deg_in_slab(s, ent_u, rvas))
        .or_else(|| {
            read_heading_rad_veh(ent_u, rvas).map(|r| r.to_degrees().rem_euclid(360.0))
        })
        .unwrap_or(0.0);
    Some((pos, heading_deg))
}

/// Runs the FT1 population census: walks every live ped and vehicle within `radius_m`
/// of `local_ped` using read-only pool/component queries.
#[allow(clippy::too_many_arguments)]
pub fn run_population_census(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped_slab: Option<&PoolSlab>,
    veh_slab: Option<&PoolSlab>,
    local_ped: u64,
    radius_m: f32,
    is_copy: impl Fn(u64) -> bool,
) -> Option<CensusSnapshot> {
    let (local_pos, _) = read_local_pos_and_heading(ped_slab, rvas, local_ped)?;
    let local_interior = read_entity_interior(gt, base, rvas, local_ped);
    let radius_sq = radius_m * radius_m;

    let mut snap = CensusSnapshot {
        local_pos,
        local_interior,
        radius_m,
        peds: Vec::new(),
        vehicles: Vec::new(),
        pop_histogram: BTreeMap::new(),
    };

    // Map `ped_ptr -> seat_idx` from live vehicles so every ped gets an exact `in_vehicle` flag.
    let mut seated_peds: HashMap<u64, u8> = HashMap::new();
    let fn_parked_rva = rva_or(rvas, "veh_parked_comp", RVA_VEH_PARKED_COMP);

    // 1. Walk vehicle pool.
    if let Some(vslab) = veh_slab {
        for slot in 0..vslab.max_count {
            let Some(fl) = vslab.read_slot_flags(slot) else {
                continue;
            };
            if !vslab.is_flags_live(fl) {
                continue;
            }
            let Some(ent_u) = vslab.entity_ptr(slot) else {
                continue;
            };
            let Some(vt) = vslab.read_field_in_entity::<u64>(ent_u, 0) else {
                continue;
            };
            if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&(vt as usize)) {
                continue;
            }
            let ent = ent_u as u64;
            let Some(pos) = read_position_in_slab(vslab, ent_u, rvas) else {
                continue;
            };
            let dx = pos[0] - local_pos[0];
            let dy = pos[1] - local_pos[1];
            let dz = pos[2] - local_pos[2];
            let dist_sq = dx * dx + dy * dy + dz * dz;
            if dist_sq > radius_sq {
                continue;
            }

            let seats = read_vehicle_seats(gt, base, rvas, Some(vslab), ped_slab, ent);
            let mut occ_count = 0u8;
            for (idx, occ) in seats.occupants.into_iter().enumerate() {
                if let Some(ped_ptr) = occ
                    && (ped_ptr as usize) >= USER_MIN_ADDR
                {
                    occ_count = occ_count.saturating_add(1);
                    seated_peds.insert(ped_ptr, idx as u8);
                }
            }
            let driver_present = seats.driver.is_some();

            let pop_word = read_pop_word_fast(Some(vslab), ent, rvas).unwrap_or(0);
            let pop = decode_entity_pop_info(pop_word);
            let model_hash = read_model_hash64(ent, Some(vslab), rvas).unwrap_or(0);
            let class = classify(ent, Some(vslab), rvas);
            let raw_class_byte =
                vslab.read_field_in_entity::<u8>(ent_u, OFF_VEH_CLASS_BYTE as usize);
            let speed_mps = read_velocity(gt, base, rvas, ent)
                .map(|v| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt());
            let parked_flags = read_entity_id_fast(Some(vslab), ent, rvas).and_then(|ent_id| {
                let fn_addr = resolve_addr(base, fn_parked_rva)?;
                // SAFETY: verified ECS component getter `veh_parked_comp(u32 ent_id) -> comp*`.
                let f: extern "system" fn(u32) -> u64 = unsafe { core::mem::transmute(fn_addr) };
                let comp = f(ent_id) as usize;
                if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&comp) {
                    return None;
                }
                comp.checked_add(rvas.veh_parked_comp_flags_off as usize)
                    .and_then(veh_read::<u32>)
            });

            snap.pop_histogram
                .entry((pop.pop_internal, pop.pop_script))
                .or_insert((0, 0))
                .1 += 1;

            snap.vehicles.push(CensusVehicle {
                entity: ent,
                dist_m: dist_sq.sqrt(),
                pop,
                model_hash,
                driver_present,
                occupant_count: occ_count,
                speed_mps,
                class,
                raw_class_byte,
                parked_flags,
                is_copy: is_copy(ent),
            });
        }
    }

    // Also record local player's current vehicle if seated.
    if let Some(cur_veh_addr) = resolve_addr(base, rvas.current_vehicle)
        && let Some(cur_veh) = veh_read::<u64>(cur_veh_addr)
        && (cur_veh as usize) >= USER_MIN_ADDR
    {
        seated_peds.entry(local_ped).or_insert(0);
    }

    // 2. Walk ped pool.
    if let Some(pslab) = ped_slab {
        let ped_ctx = PedContext::new(base, rvas, Some(pslab), veh_slab);
        for slot in 0..pslab.max_count {
            let Some(fl) = pslab.read_slot_flags(slot) else {
                continue;
            };
            if !pslab.is_flags_live(fl) {
                continue;
            }
            let Some(ent_u) = pslab.entity_ptr(slot) else {
                continue;
            };
            let Some(vt) = pslab.read_field_in_entity::<u64>(ent_u, 0) else {
                continue;
            };
            if !(USER_MIN_ADDR..USER_MAX_ADDR).contains(&(vt as usize)) {
                continue;
            }
            let ent = ent_u as u64;
            let Some(pos) = read_position_in_slab(pslab, ent_u, rvas) else {
                continue;
            };
            let dx = pos[0] - local_pos[0];
            let dy = pos[1] - local_pos[1];
            let dz = pos[2] - local_pos[2];
            let dist_sq = dx * dx + dy * dy + dz * dz;
            if dist_sq > radius_sq {
                continue;
            }

            let pop_word = read_pop_word_fast(Some(pslab), ent, rvas).unwrap_or(0);
            let pop = decode_entity_pop_info(pop_word);
            let model_hash = read_ped_model_hash64(&ped_ctx, ent);
            let seat_idx = seated_peds.get(&ent).copied();
            let in_vehicle = seat_idx.is_some();
            let scenario = read_ped_scenario(gt, base, rvas, ent);
            let is_player = ent == local_ped || read_ped_is_player(gt, base, rvas, Some(pslab), ent);
            let is_cop = read_ped_is_cop(gt, base, rvas, Some(pslab), ent);
            let is_dead = read_ped_is_dead(gt, base, rvas, Some(pslab), ent);

            snap.pop_histogram
                .entry((pop.pop_internal, pop.pop_script))
                .or_insert((0, 0))
                .0 += 1;

            snap.peds.push(CensusPed {
                entity: ent,
                dist_m: dist_sq.sqrt(),
                pop,
                model_hash,
                in_vehicle,
                seat_idx,
                scenario,
                is_player,
                is_cop,
                is_dead,
                is_copy: is_copy(ent),
            });
        }
    }

    snap.peds
        .sort_by(|a, b| a.dist_m.total_cmp(&b.dist_m));
    snap.vehicles
        .sort_by(|a, b| a.dist_m.total_cmp(&b.dist_m));

    Some(snap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pop_internal_to_script_matches_1021_table() {
        assert_eq!(pop_internal_to_script(0), 0);
        assert_eq!(pop_internal_to_script(1), 1);
        assert_eq!(pop_internal_to_script(2), 3);
        assert_eq!(pop_internal_to_script(3), 4);
        assert_eq!(pop_internal_to_script(4), 5);
        assert_eq!(pop_internal_to_script(5), 6);
        assert_eq!(pop_internal_to_script(6), 7);
        assert_eq!(pop_internal_to_script(7), 8);
        assert_eq!(pop_internal_to_script(8), 9);
        for v in 9..=15 {
            assert_eq!(pop_internal_to_script(v), 0);
        }
    }

    #[test]
    fn mission_entity_matches_internal_pop_6_and_7_only() {
        for pop_int in 0u32..16 {
            let word = (pop_int << 18) | (3 << 22) | 0xA000_0005;
            let info = decode_entity_pop_info(word);
            assert_eq!(info.pop_internal, pop_int as u8);
            assert_eq!(info.prev_pop, 3);
            assert_eq!(info.is_mission, pop_int == 6 || pop_int == 7);
            assert_eq!(
                is_mission_entity_from_pop_word(word),
                pop_int == 6 || pop_int == 7
            );
        }
    }

    #[test]
    fn vtable_to_rva_maps_in_image_and_preserves_lo_outside() {
        let base = 0x1_4000_0000u64;
        assert_eq!(vtable_to_rva_or_lo(base, base + 0x0654_1234), 0x0654_1234);
        assert_eq!(vtable_to_rva_or_lo(base, 0x0000_0000_DEAD_BEEF), 0xDEAD_BEEF);
    }
}
