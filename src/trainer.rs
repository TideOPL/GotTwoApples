// SPDX-License-Identifier: GPL-3.0-or-later
//! Cleanroom hot-reloadable RVA trainer engine, `Favourites.ini` persistence,
//! and bounded Live Memory Scanner for GotTwoApples.
//!
//! Zero game-specific RVAs or hashes are hardcoded in source: all addresses are
//! dynamically loaded (and hot-reloaded on `Ctrl+F7`) from `<GotTwoApples>/rvas.json`.
//! Every guest memory access is guarded by Win32 `VirtualQuery` protection checks.

use std::path::Path;

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOPY, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::config::MenyooConfig;
use super::menu::SavedCoord;

/// Named vehicle entry loaded dynamically from `rvas.json` or live RAM (kept strictly outside git).
#[derive(Clone, Debug)]
pub struct CheatVehicleEntry {
    pub name: String,
    pub model_name: String,
    pub category: String,
    pub has_display_name: bool,
    pub hash64: u64,
}

/// Live prop entry discovered from `g_ModelInfoHashTable` (`MI_TYPE_BASE == 1`).
#[derive(Clone, Debug)]
pub struct PropCatalogEntry {
    pub name: String,
    pub hash64: u64,
}

/// Live ped entry discovered from `g_ModelInfoHashTable` (`MI_TYPE_PED == 6`).
#[derive(Clone, Debug)]
pub struct PedCatalogEntry {
    pub name: String,
    pub display_name: String,
    pub model_name: String,
    pub category: crate::names::PedCatalogCategory,
    pub has_display_name: bool,
    pub is_loaded: bool,
    pub is_law: bool,
    pub hash64: u64,
}

/// Live weather type discovered from `g_Weather` (`CWeatherTypeFromXmlFile` array).
#[derive(Clone, Debug)]
pub struct WeatherCatalogEntry {
    pub id: i32,
    pub name: String,
    pub short_name: String,
}

/// Persistent custom vehicle preset saved to `GotTwoApples/Vehicles/<name>.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedCustomVehicle {
    pub name: String,
    pub hash64: u64,
    pub model_name: String,
    pub primary_rgb: [u8; 3],
    pub secondary_rgb: [u8; 3],
    pub paint_preset_idx: u16,
    pub mod_kit: u32,
    pub mod_items: Vec<(u32, u32)>,
    pub dirt_level: f32,
    pub invincible: bool,
    pub power_mult: f32,
    pub plate_text: String,
    pub window_tint: u8,
    pub neon_enabled: bool,
    pub neon_rgb: [u8; 3],
    pub neon_channels: u8,
    pub extras_mask: u32,
    pub gloss: f32,
    pub livery: u8,
    pub fuel_rate: f32,
    pub driving_style: u8,
    pub grip_mult: f32,
    pub disable_clone_key: bool,
    pub disable_tracker: bool,
}

/// Persistent Spooner entity entry inside `GotTwoApples/Spooner/<name>.json`.
/// Supports full 6-DOF Menya-Car parent-child attachment persistence, bone selection, alpha & scale.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedSpoonerEntity {
    /// 0 = Prop, 1 = Vehicle, 2 = Ped
    pub kind: u8,
    pub hash64: u64,
    pub pos: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    pub up: [f32; 3],
    pub frozen: bool,
    pub invincible: bool,
    /// 0 = Detached, 1 = Player Ped, 2 = Current Vehicle (Menya-Car), 3 = Prev Spooner Ent
    pub attach_target: u32,
    /// 0 = Root, 1 = Head, 2 = RHand, 3 = LHand, 4 = Spine, 5 = Roof, 6 = Hood, 7 = Bumper, 8 = Boot
    pub attach_bone: u8,
    pub attach_offset: [f32; 3],
    pub attach_rot: [f32; 3],
    pub alpha: u8,
    pub scale: f32,
    pub collision: bool,
}

/// Live weapon attachment/component entry discovered from `g_WeaponComponentInfoTable` & `CInventoryItemCatalog`.
#[derive(Clone, Debug)]
pub struct WeaponAttachmentEntry {
    pub name: String,
    pub slot_kind: String,
    pub item_hash32: u32,
    pub cat_hash32: u32,
    pub is_physical_comp: bool,
}

/// Live Story Mode `MetaPed` outfit preset discovered from `g_MetaPedOutfitStore` (`meta_ped_outfit_store`)
/// for the local player ped's `CPedModelInfo` (`[model_info + 0x21c]`).
#[derive(Clone, Debug)]
pub struct OutfitCatalogEntry {
    pub name: String,
    pub model_name: String,
    pub has_display_name: bool,
    pub handle: u32,
    pub preset_idx: u16,
    pub is_extended: bool,
}

/// Persistent Object Spooner scene saved to `GotTwoApples/Spooner/<name>.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedSpoonerScene {
    pub name: String,
    pub entities: Vec<SavedSpoonerEntity>,
}

/// Persistent Wardrobe outfit saved to `GotTwoApples/Outfits/<name>.json`.
/// Captures base outfit handle, active MetaPed type, stacked clothing/accessory `(item_hash, var_hash)` pairs,
/// body physique parameters, and granular body morphs with full backward compatibility.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedOutfit {
    pub name: String,
    pub seed: u32,
    pub outfit_handle: u32,
    pub metaped_type: u8,
    pub items: Vec<(u32, u32)>,
    pub body_fat: f32,
    pub body_muscle: f32,
    pub body_height_cm: u16,
    pub player_scale: f32,
    pub granular_morphs: Vec<(u32, f32)>,
}

/// Persistent custom teleport bookmark stored in `GotTwoApples/teleports.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct TeleportBookmark {
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub heading_deg: f32,
}

/// Live weapon entry discovered from `g_ItemInfoTable` / `g_WeaponInfoTable`
/// cross-checked against `CInventoryAwardDatabase` (`inv_item_db`) + `CInventoryItemCatalog` (`inv_catalog_db`).
#[derive(Clone, Debug)]
pub struct WeaponCatalogEntry {
    pub name: String,
    pub model_name: String,
    pub category: String,
    pub has_display_name: bool,
    pub hash32: u32,
    pub award_hash32: u32,
    pub ammo_hash32: u32,
    pub ammo_award_hash32: u32,
    pub ammo_types: u16,
    pub is_firearm: bool,
    pub in_inv_db: bool,
    pub free_award: bool,
    pub cat_direct_ok: bool,
    pub has_degradation: bool,
}

/// Weapon categories derived dynamically from localized names & weapon properties.
pub const WEAPON_CATEGORIES: &[&str] = &[
    "All Weapons",
    "Pistols & Sidearms",
    "SMGs",
    "Rifles & Snipers",
    "Shotguns",
    "Heavy & Throwables",
    "Melee",
];

/// Classifies any discovered weapon cleanly into a GotTwoApples arsenal category.
pub fn classify_weapon_category(name: &str, is_firearm: bool) -> &'static str {
    let lo = name.to_ascii_lowercase();
    if !is_firearm {
        if lo.contains("grenade")
            || lo.contains("molotov")
            || lo.contains("bomb")
            || lo.contains("mine")
            || lo.contains("flare")
            || lo.contains("smoke")
            || lo.contains("gas")
            || lo.contains("c4")
            || lo.contains("snowball")
            || lo.contains("brick")
            || lo.contains("bottle")
        {
            return "Heavy & Throwables";
        }
        return "Melee";
    }
    if lo.contains("shotgun") || lo.contains("sawed") || lo.contains("musket") || lo.contains("sweeper") {
        "Shotguns"
    } else if lo.contains("rpg")
        || lo.contains("launcher")
        || lo.contains("minigun")
        || lo.contains("railgun")
        || lo.contains("cannon")
        || lo.contains("homing")
        || lo.contains("flamethrower")
        || lo.contains("grenade")
        || lo.contains("firework")
    {
        "Heavy & Throwables"
    } else if lo.contains("smg")
        || lo.contains("submachine")
        || lo.contains("uzi")
        || lo.contains("micro")
        || lo.contains("mp5")
        || lo.contains("pdw")
        || lo.contains("machine pistol")
        || lo.contains("tec")
        || lo.contains("skorpion")
    {
        "SMGs"
    } else if lo.contains("rifle")
        || lo.contains("carbine")
        || lo.contains("sniper")
        || lo.contains("marksman")
        || lo.contains("ak")
        || lo.contains("m4")
        || lo.contains("m16")
        || lo.contains("bullpup")
        || lo.contains("mg")
        || lo.contains("lmg")
        || lo.contains("combat mg")
        || lo.contains("gusenberg")
        || lo.contains("ar ")
        || lo.ends_with(" ar")
    {
        "Rifles & Snipers"
    } else if lo.contains("pistol")
        || lo.contains("revolver")
        || lo.contains("deagle")
        || lo.contains("desert")
        || lo.contains("9mm")
        || lo.contains(".45")
        || lo.contains(".50")
        || lo.contains("glock")
        || lo.contains("beretta")
        || lo.contains("stun")
        || lo.contains("taser")
        || lo.contains("flare gun")
        || lo.contains("derringer")
    {
        "Pistols & Sidearms"
    } else {
        // Default remaining firearms cleanly into Rifles & Snipers so nothing is ever lost.
        "Rifles & Snipers"
    }
}

/// Builds a balanced multi-class Weapon Wheel loadout (up to `max_count` items spanning
/// Pistols, SMGs, Rifles, Shotguns, Heavy/Throwables & Melee) instead of taking the first N alphabetically.
pub fn select_balanced_loadout(
    weapons: &[WeaponCatalogEntry],
    max_count: usize,
) -> Vec<(u32, u32, u32)> {
    if weapons.is_empty() || max_count == 0 {
        return Vec::new();
    }
    let pool: Vec<&WeaponCatalogEntry> = {
        let mut v: Vec<_> = weapons.iter().filter(|w| w.cat_direct_ok).collect();
        if v.is_empty() {
            v = weapons.iter().filter(|w| w.in_inv_db).collect();
        }
        if v.is_empty() {
            v = weapons.iter().collect();
        }
        v
    };
    const CLASS_ORDER: &[&str] = &[
        "Pistols & Sidearms",
        "SMGs",
        "Rifles & Snipers",
        "Shotguns",
        "Heavy & Throwables",
        "Melee",
    ];
    let mut out: Vec<(u32, u32, u32)> = Vec::with_capacity(max_count);
    let mut used = std::collections::HashSet::<u32>::with_capacity(max_count);
    // Round-robin 1 item per class per pass so EVERY weapon class is guaranteed representation!
    for _round in 0..3 {
        let before = out.len();
        for &cat in CLASS_ORDER {
            if out.len() >= max_count {
                break;
            }
            if let Some(w) = pool
                .iter()
                .find(|w| w.category == cat && w.hash32 != 0 && !used.contains(&w.hash32))
            {
                used.insert(w.hash32);
                out.push((w.hash32, w.award_hash32, w.ammo_award_hash32));
            }
        }
        if out.len() >= max_count || out.len() == before {
            break;
        }
    }
    // Fill any remaining slots with firearms first, then any valid weapons.
    for pass_firearm in [true, false] {
        for w in &pool {
            if out.len() >= max_count {
                break;
            }
            if (!pass_firearm || w.is_firearm) && w.hash32 != 0 && used.insert(w.hash32) {
                out.push((w.hash32, w.award_hash32, w.ammo_award_hash32));
            }
        }
    }
    out
}

/// 48-byte `CLoadOutWeapon` descriptor passed directly to `CLoadOutWeapon::AddToTx`
/// (bypasses `CInventoryAwardDatabase` shop gating and grants weapon + max ammo into `CPedInventory`).
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default)]
pub struct LoadOutWeapon {
    pub vtable: u64,
    pub pad08: u64,
    pub condition: u64,
    pub pad18: u32,
    pub weapon_hash32: u32,
    pub alt_hash32: u32,
    pub ammo: u32,
    pub flags: u32,
    pub pad2c: u32,
}

/// 16-byte-aligned 4-float vector required by SSE/AVX `vmovaps` engine entrypoints.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default)]
pub struct Vec4A(pub [f32; 4]);

/// 16-byte-aligned entity script handle (`[u64; 2]`) required by `vmovdqa` task/relationship natives.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default)]
pub struct ScriptHandle(pub [u64; 2]);

impl ScriptHandle {
    /// Returns `true` when any 32-bit GUID lane is all-ones (`0xFFFF_FFFF`), matching unsettled
    /// half-built pool slots that fault `ENTITY::DOES_ENTITY_EXIST` (`0x00437490`) and `HandleTo*`.
    #[inline]
    pub fn has_unsettled_guid_lane(self) -> bool {
        let lanes = [
            self.0[0] as u32,
            (self.0[0] >> 32) as u32,
            self.0[1] as u32,
            (self.0[1] >> 32) as u32,
        ];
        lanes.contains(&u32::MAX)
    }

    #[inline]
    pub fn is_valid(self) -> bool {
        (self.0[0] != 0 || self.0[1] != 0) && !self.has_unsettled_guid_lane()
    }
}

/// 12-byte engine stat identifier (`(base_hash, perm_hash, prefix_hash)`) passed to `STAT_ID_*`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CStatId {
    pub base_hash: u32,
    pub perm_hash: u32,
    pub prefix_hash: u32,
}

/// 24-byte (`0x18`) SwissTable slot layout inside live `CStatMap` groups.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStatMapSlot {
    pub id: CStatId,
    pub _pad: u32,
    pub stat_ptr: u64,
}

const _: () = assert!(std::mem::size_of::<CStatId>() == 12);
const _: () = assert!(std::mem::size_of::<CStatMapSlot>() == 0x18);
const _: () = assert!(std::mem::align_of::<ScriptHandle>() == 16);

/// 12-byte chained hash-table node inside `g_ScriptStore` (`fwAssetStore`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScriptStoreEntry {
    pub hash: u32,
    pub raw_slot: u32,
    pub next: i32,
}

const _: () = assert!(std::mem::size_of::<ScriptStoreEntry>() == 12);

/// 24-byte payload dispatched to `dispatch_ui_script_event` for official Pause Menu mission replay.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct UiScriptEventPayload {
    pub event_type_hash: u32,
    pub int_param: u32,
    pub hash_param: u32,
    pub pad_0c: u32,
    pub data_hash: u32,
    pub pad_14: u32,
}

const _: () = assert!(std::mem::size_of::<UiScriptEventPayload>() == 24);

/// 12-byte entrypoint descriptor inside a loaded script program's entrypoint table.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ScriptProgramEntrypoint {
    pub hash: u32,
    pub pc: u32,
    pub expected_arg_qwords: u32,
}

const _: () = assert!(std::mem::size_of::<ScriptProgramEntrypoint>() == 12);

/// 32-byte launch parameter struct passed to `start_script_by_hash`.
/// On successful launch, the engine takes ownership of `arg_buf_ptr` and zeroes it.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ScriptThreadStartParams {
    pub mode: u32,
    pub pad_04: u32,
    pub entrypoint_hash: u32,
    pub pad_0c: u32,
    pub arg_buf_ptr: *mut u8,
    pub arg_qwords: u64,
}

const _: () = assert!(std::mem::size_of::<ScriptThreadStartParams>() == 32);

/// 16-byte category hash slice passed to `metaped_remove_categories` (atomic 1-call tattoo/slot removal).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MetaPedCatSlice {
    pub ptr: *const u32,
    pub count: u32,
    pub _pad: u32,
}

const _: () = assert!(std::mem::size_of::<MetaPedCatSlice>() == 16);

/// Generates deduplicated lowercase JOAAT32 candidate script hashes from a primary hash and
/// optional external mission identifier (`{id}`, `{id_flat}`, common prefixes/suffixes, and `{id_tail}`).
pub fn candidate_script_hashes(primary_hash32: u32, mission_id: Option<&str>) -> Vec<u32> {
    let mut out = Vec::with_capacity(38);
    let mut push_unique = |h: u32| {
        if h != 0 && !out.contains(&h) {
            out.push(h);
        }
    };
    push_unique(primary_hash32);
    if let Some(raw) = mission_id {
        let id = raw.trim().to_ascii_lowercase();
        if !id.is_empty() {
            let id_flat: String = id.chars().filter(|&c| c != '_').collect();
            let id_tail = id.split_once('_').map(|(_, t)| t).unwrap_or("");
            push_unique(joaat32_lower(&id));
            if !id_flat.is_empty() {
                push_unique(joaat32_lower(&id_flat));
            }
            const PREFIXES: &[&str] = &[
                "m_", "s_", "sc_", "sp_", "sm_", "st_", "ms_",
                "story_", "mission_",
                "ch1_", "ch2_", "ch3_", "ch4_", "ch5_",
                "rc_", "amb_",
            ];
            for pfx in PREFIXES {
                push_unique(joaat32_lower(&format!("{pfx}{id}")));
            }
            const SUFFIXES: &[&str] = &[
                "_m", "_sp", "_sc", "_main", "_01", "_1",
                "_story", "_mission", "_script", "_flow",
            ];
            for sfx in SUFFIXES {
                push_unique(joaat32_lower(&format!("{id}{sfx}")));
            }
            if !id_flat.is_empty() {
                for pfx in &["m_", "sc_", "sp_", "mission_"] {
                    push_unique(joaat32_lower(&format!("{pfx}{id_flat}")));
                }
            }
            if id_tail.len() >= 4 {
                push_unique(joaat32_lower(id_tail));
            }
        }
    }
    out
}

/// Loads optional `script_hash32 -> mission_id` hints from external `names.json` or
/// `missions_catalog.json` inside `stuff_dir` (zero hardcoded mission strings in binary).
pub fn load_mission_id_hints(stuff_dir: &Path) -> std::collections::HashMap<u32, String> {
    let mut out = std::collections::HashMap::new();
    let files = [
        stuff_dir.join("names.json"),
        stuff_dir.join("missions_catalog.json"),
    ];
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut cursor = 0usize;
        while let Some(rel) = text[cursor..].find("\"mission_id\"") {
            let abs = cursor + rel;
            let obj_start = text[..abs].rfind('{').unwrap_or(abs);
            let obj_end = text[abs..].find('}').map(|o| abs + o).unwrap_or(text.len());
            let slice = &text[obj_start..obj_end];
            if let Some(mid) = extract_json_str_field(slice, "mission_id") {
                let hash_opt = parse_json_hex(slice, "script_hash32")
                    .or_else(|| parse_json_hex(slice, "script_hash"));
                if let Some(h) = hash_opt
                    && h != 0
                    && !mid.is_empty()
                {
                    out.entry(h as u32).or_insert(mid);
                }
            }
            cursor = obj_end.saturating_add(1).min(text.len());
        }
    }
    out
}

fn extract_json_str_field(slice: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = slice.find(&needle)?;
    let rest = &slice[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    let after_q = after.strip_prefix('"')?;
    let end_q = after_q.find('"')?;
    Some(after_q[..end_q].trim().to_owned())
}

/// Deterministic Fisher-Yates shuffle bag ensuring every mission runs once before repeating.
#[derive(Clone, Debug, Default)]
pub struct MissionShuffleBag {
    order: Vec<usize>,
    cursor: usize,
    seed: u64,
}

impl MissionShuffleBag {
    pub fn new(seed: u64) -> Self {
        Self {
            order: Vec::new(),
            cursor: 0,
            seed: if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed },
        }
    }

    pub fn next_index(&mut self, len: usize) -> Option<usize> {
        if len == 0 {
            return None;
        }
        if self.order.len() != len || self.cursor >= len {
            self.order = (0..len).collect();
            for i in (1..len).rev() {
                self.seed = self
                    .seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let j = ((self.seed >> 33) as usize) % (i + 1);
                self.order.swap(i, j);
            }
            self.cursor = 0;
        }
        let idx = self.order[self.cursor];
        self.cursor += 1;
        Some(idx)
    }

    pub fn remaining(&self, len: usize) -> usize {
        if self.order.len() != len {
            len
        } else {
            len.saturating_sub(self.cursor)
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LiveStatCategory {
    Fitness,
    Relationship,
    Criminal,
    Other,
}

impl LiveStatCategory {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Fitness => "Fitness",
            Self::Relationship => "Relation",
            Self::Criminal => "Profile",
            Self::Other => "Stat",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LiveStatEntry {
    pub name: String,
    pub id: CStatId,
    pub stat_ptr: u64,
    pub base_type: u8,
    pub category: LiveStatCategory,
    pub int_val: i32,
    pub float_val: f32,
    pub bool_val: bool,
    pub is_set: bool,
}

/// Maps `CStat::GetBaseType()` (`vtable[+0xd8]`) to a concise type tag.
pub fn stat_base_type_tag(base_type: u8) -> &'static str {
    match base_type {
        1 => "INT",
        2 => "FLT",
        4 => "BOOL",
        5 => "U8",
        6 => "U16",
        7 => "U32",
        8 => "U64",
        9 => "PKD",
        0x11 => "UID",
        0x12 | 0x13 => "CMP",
        _ => "RAW",
    }
}

/// Generic cleanroom keyword classifier for live runtime-discovered engine stat names.
pub fn classify_live_stat_name(name: &str) -> LiveStatCategory {
    let up = name.to_ascii_uppercase();
    if [
        "STRENGTH",
        "CARDIO",
        "FOCUS",
        "MUSCLE",
        "BODY_FAT",
        "BODYFAT",
        "BODY_SHAPE",
        "BODYSHAPE",
        "CALORIE",
        "NUTRITION",
        "WORKOUT",
        "FITNESS",
        "STAMINA",
        "METABOLISM",
        "WEIGHT",
        "FAT_LEVEL",
    ]
    .iter()
    .any(|kw| up.contains(kw))
    {
        return LiveStatCategory::Fitness;
    }
    if [
        "RELATIONSHIP",
        "ROMANCE",
        "ROMANTIC",
        "PRAGMATIC",
        "INTIMACY",
        "TRUST",
        "BOND",
        "AFFINITY",
        "PARTNER",
        "TEMPERAMENT",
    ]
    .iter()
    .any(|kw| up.contains(kw))
    {
        return LiveStatCategory::Relationship;
    }
    if [
        "CRIMINAL",
        "REPUTATION",
        "HONOR",
        "NOTORIETY",
        "CHAOTIC",
        "PROFILE",
        "CRIME",
        "HEAT",
        "BOUNTY",
        "WANTED",
    ]
    .iter()
    .any(|kw| up.contains(kw))
    {
        return LiveStatCategory::Criminal;
    }
    LiveStatCategory::Other
}

/// Writes discovered live engine stats to `<stuff_dir>/live_stats_dump.tsv` for inspection.
pub fn save_live_stats_dump(
    stuff_dir: &Path,
    stats: &[LiveStatEntry],
) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(stuff_dir).map_err(|e| format!("create_dir_all: {e}"))?;
    let path = stuff_dir.join("live_stats_dump.tsv");
    let mut out = String::from(
        "name\tcategory\tbase_type\tbase_hash\tperm_hash\tprefix_hash\tis_set\tint_val\tfloat_val\tbool_val\n",
    );
    for s in stats {
        use std::fmt::Write;
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t0x{:08X}\t0x{:08X}\t0x{:08X}\t{}\t{}\t{:.4}\t{}",
            s.name,
            s.category.tag(),
            stat_base_type_tag(s.base_type),
            s.id.base_hash,
            s.id.perm_hash,
            s.id.prefix_hash,
            u8::from(s.is_set),
            s.int_val,
            s.float_val,
            u8::from(s.bool_val),
        );
    }
    std::fs::write(&path, out).map_err(|e| format!("write: {e}"))?;
    Ok(path)
}

#[derive(Copy, Clone, Debug)]
pub struct BodyShapePresetSpec {
    pub label: &'static str,
    pub fat: f32,
    pub belly: f32,
    pub muscle: f32,
}

/// All 16 official body shape preset weights (cleanroom labels + normalized morph scalars).
pub const OFFICIAL_BODY_SHAPE_PRESETS: [BodyShapePresetSpec; 16] = [
    BodyShapePresetSpec { label: "00: Thin", fat: -1.0, belly: 0.0, muscle: 0.0 },
    BodyShapePresetSpec { label: "01: Half Thin", fat: -0.5, belly: 0.0, muscle: 0.0 },
    BodyShapePresetSpec { label: "02: Regular (Default)", fat: 0.0, belly: 0.0, muscle: 0.0 },
    BodyShapePresetSpec { label: "03: Half Heavy", fat: 0.5, belly: 0.25, muscle: 0.0 },
    BodyShapePresetSpec { label: "04: Heavy", fat: 1.0, belly: 0.25, muscle: 0.0 },
    BodyShapePresetSpec { label: "05: Muscle Thin", fat: -1.0, belly: 0.0, muscle: 1.0 },
    BodyShapePresetSpec { label: "06: Muscle", fat: 0.0, belly: 0.0, muscle: 1.0 },
    BodyShapePresetSpec { label: "07: Muscle Heavy", fat: 0.5, belly: 0.0, muscle: 0.5 },
    BodyShapePresetSpec { label: "08: Belly Thin", fat: -1.0, belly: 0.75, muscle: 0.0 },
    BodyShapePresetSpec { label: "09: Belly", fat: 0.0, belly: 0.75, muscle: 0.0 },
    BodyShapePresetSpec { label: "10: Belly Muscle", fat: 0.0, belly: 0.75, muscle: 1.0 },
    BodyShapePresetSpec { label: "11: Heavy Belly", fat: 0.75, belly: 1.0, muscle: 0.0 },
    BodyShapePresetSpec { label: "12: Athletic / Lean Tone", fat: -0.25, belly: 0.25, muscle: 0.25 },
    BodyShapePresetSpec { label: "13: Linebacker / Power", fat: 0.75, belly: 0.75, muscle: 1.0 },
    BodyShapePresetSpec { label: "14: Mid Muscle", fat: 0.0, belly: 0.0, muscle: 0.5 },
    BodyShapePresetSpec { label: "15: Heavy Extreme", fat: 1.0, belly: 1.0, muscle: 0.0 },
];

/// 16-byte-aligned 64-byte `Mat34V` `[right, forward, up, sector_packed_pos]` for `CEntity::SetMatrix`.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default)]
pub struct Mat34V {
    pub right: [f32; 4],
    pub forward: [f32; 4],
    pub up: [f32; 4],
    pub pos_packed: [u32; 4],
}

/// 16-byte-aligned 64-byte inventory add-item request passed to `inv_add_item_by_hash`.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct InvAddItemRequest {
    pub raw: [u8; 0x40],
}

impl Default for InvAddItemRequest {
    fn default() -> Self {
        Self { raw: [0u8; 0x40] }
    }
}

/// 16-byte-aligned `0x90`-byte weapon-add descriptor passed to `inv_add_weapon`
/// (`CWeaponInventory::AddWeapon`), matching the title's own direct weapon grant path.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct WeaponAddDesc {
    pub raw: [u8; 0x90],
}

impl Default for WeaponAddDesc {
    fn default() -> Self {
        Self { raw: [0u8; 0x90] }
    }
}

/// 16-byte-aligned `0x110`-byte zeroed callback slot for inventory transactions.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct InvZeroCallback {
    pub raw: [u8; 0x110],
}

impl Default for InvZeroCallback {
    fn default() -> Self {
        Self { raw: [0u8; 0x110] }
    }
}

/// 16-byte-aligned `0x100`-byte `CObjectCreationParams` buffer for scrThread-free object spawning.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct ObjectCreationParams {
    pub raw: [u8; 0x100],
}

impl Default for ObjectCreationParams {
    fn default() -> Self {
        Self { raw: [0u8; 0x100] }
    }
}

/// 16-byte-aligned `0x180`-byte `CPedCreationParams` buffer for scrThread-free ped spawning.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct PedCreationParams {
    pub raw: [u8; 0x180],
}

impl Default for PedCreationParams {
    fn default() -> Self {
        Self { raw: [0u8; 0x180] }
    }
}

/// 16-byte-aligned `0x160`-byte `CExplosionArgs` layout verified for `AddExplosion`.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct ExplosionArgs {
    pub raw: [u8; 0x160],
}

impl Default for ExplosionArgs {
    fn default() -> Self {
        Self { raw: [0u8; 0x160] }
    }
}

impl ExplosionArgs {
    #[inline]
    fn put_u8(&mut self, off: usize, v: u8) {
        self.raw[off] = v;
    }
    #[inline]
    fn put_u32(&mut self, off: usize, v: u32) {
        self.raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn put_i32(&mut self, off: usize, v: i32) {
        self.raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn put_u64(&mut self, off: usize, v: u64) {
        self.raw[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    #[inline]
    fn put_f32(&mut self, off: usize, v: f32) {
        self.raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// Builds a verified 16-byte-aligned `CExplosionArgs` payload for `AddExplosion`.
/// When `base != 0` and `rvas.fn_expl_substruct_ctor != 0`, initializes the sub-struct at `+0x90`.
pub fn build_explosion_args(tag: i32, pos: [f32; 3], base: u64, rvas: &RvaTable) -> ExplosionArgs {
    build_explosion_args_scaled(tag, pos, 1.0, 0.75, base, rvas)
}

/// Builds a `CExplosionArgs` payload with explicit `damage_scale` (`+0x3C`) and `cam_shake` (`+0x40`).
pub fn build_explosion_args_scaled(
    tag: i32,
    pos: [f32; 3],
    damage_scale: f32,
    cam_shake: f32,
    base: u64,
    rvas: &RvaTable,
) -> ExplosionArgs {
    let mut a = ExplosionArgs::default();
    a.put_i32(0x00, tag);
    a.put_f32(0x10, pos[0]);
    a.put_f32(0x14, pos[1]);
    a.put_f32(0x18, pos[2]);
    a.put_f32(0x1c, 0.0);
    // Damage scale & camera shake
    let ds = if damage_scale.is_finite() { damage_scale.clamp(0.0, 10.0) } else { 1.0 };
    let cs = if cam_shake.is_finite() { cam_shake.clamp(0.0, 5.0) } else { 0.75 };
    a.put_f32(0x3c, ds);
    a.put_f32(0x40, cs);
    a.put_f32(0x48, -1.0);
    a.put_f32(0x4c, -1.0);
    // isAudible = 1, isInvisible = 0
    a.put_u64(0x50, 0x0000_0001_0000_0000);
    // Upward normal vector at +0x60
    a.put_f32(0x60, 0.0);
    a.put_f32(0x64, 0.0);
    a.put_f32(0x68, 1.0);
    a.put_f32(0x6c, 0.0);
    a.put_u64(0x84, 0x0000_0000_FFFF_FFFF);

    if base != 0 && rvas.fn_expl_substruct_ctor != 0 {
        // SAFETY: verified 1-arg initializer for `CExplosionArgs + 0x90` on main simulation thread.
        let ctor: extern "system" fn(*mut u8) =
            unsafe { std::mem::transmute((base + rvas.fn_expl_substruct_ctor) as usize) };
        unsafe { ctor(a.raw.as_mut_ptr().add(0x90)) };
    }

    a.put_u32(0xa8, 0xFFFC_FFFF);
    a.put_u32(0xb0, 0);
    a.put_u32(0xb4, 0xFFFF_FFFF);
    a.put_u32(0xb8, 0xFFFF_FFFF);
    a.put_u32(0xbc, 0xFFFF_FFFF);
    a.put_u32(0xc0, 0xFFFF_FFFF);
    a.put_u32(0xc4, 8);
    a.put_f32(0x10c, 1.0);
    a.put_f32(0x110, 1.0);
    a.put_f32(0x114, 1.0);
    a.put_u64(0x120, 0);
    a.put_u8(0x128, 0xFF);
    a.put_u32(0x13c, 0xFFFF_FFFF);
    a
}

/// Runtime RVA table dynamically loaded from `<GotTwoApples>/rvas.json`.
#[derive(Clone, Debug, Default)]
pub struct RvaTable {
    pub loaded: bool,
    pub source_label: String,
    // Global pointers / singletons (relative to `title_image_base`)
    pub local_player_ped: u64,
    pub current_vehicle: u64,
    pub cam_mat_base: u64,
    pub ped_pool: u64,
    pub vehicle_pool: u64,
    pub object_pool: u64,
    pub net_player_pool: u64,
    pub weather_struct: u64,
    pub world_gravity_scale: u64,
    pub clock_datetime: u64,
    pub clock_pause_flag: u64,
    pub clock_ms_per_minute: u64,
    pub cheat_vehicle_handle: u64,
    pub cheat_flags_base: u64,
    // Dynamic ModelInfo hash table & population density globals (Schema v4)
    pub model_info_bitset: u64,
    pub model_info_array: u64,
    pub model_info_stride: u64,
    pub model_info_buckets: u64,
    pub model_info_bucket_count: u64,
    pub ped_density_mult_1: u64,
    pub ped_density_mult_2: u64,
    pub ped_density_mult_3: u64,
    pub ped_density_mult_4: u64,
    pub ped_density_mult_5: u64,
    pub ped_density_mult_6: u64,
    /// Not vehicle densities (docs/research/traffic/NOTES.md 2.1: the script render-scale limit and
    /// the calmed-wave scaler): loaded for the key count only, never written.
    pub veh_density_mult_1: u64,
    pub veh_density_mult_2: u64,
    pub body_morph_table: u64,
    pub body_morph_count: u64,
    pub body_morph_axis_ids: u64,
    pub expr_slot_idx_global: u64,
    // Schema v5 globals: Waypoint, GPS, Item/Weapon catalogs
    pub waypoint_active: u64,
    pub waypoint_pos: u64,
    pub gps_waypoint_active: u64,
    pub gps_waypoint_pos: u64,
    pub item_info_table: u64,
    pub weapon_info_table: u64,
    pub item_info_base: u64,
    pub inv_item_db: u64,
    pub inv_catalog_db: u64,
    pub loadout_table_ptr: u64,
    pub loadout_table_count: u64,
    pub inv_add_item_req_vtable: u64,
    pub add_item_reason: u32,
    pub give_loadout_reason: u32,
    pub weapon_add_reason: u32,
    pub default_slot_hash: u32,
    pub weapon_category_hash: u32,
    pub weapon_category_hash2: u32,
    pub currency_cash_hash: u32,
    pub cash_wallet_slot: u32,
    pub cash_bank_slot: u32,
    pub cash_pocket_slot: u32,
    pub inv_system_mgr: u64,
    pub remove_weapon_reason: u32,
    pub wep_degradation_comp_hash: u32,
    pub wep_flashlight_comp_hash: u32,
    pub wep_comp_pool: u64,
    pub wep_deg_vtable: u64,
    // Schema v9 relationship group hashes (loaded from rvas.json)
    pub rel_group_player: u32,
    pub rel_group_companion: u32,
    pub rel_group_hates_player: u32,
    pub rel_group_cop: u32,
    // Schema v11 globals (6-star wanted uncap + live camera vertical FOV & FX/weather readbacks)
    pub max_wanted_level: u64,
    pub cam_fov_deg: u64,
    pub cam_director_ptr: u64,
    pub cam_manager_ptr: u64,
    pub cam_render_frames: u64,
    pub nightvision_fx_flag: u64,
    // Schema v12 globals (Physical 3D weapon component info table + MetaPed outfit store)
    pub weapon_comp_info_table: u64,
    pub meta_ped_outfit_store: u64,
    // Struct field offsets (`Mat34V`: +0x40 right, +0x50 forward, +0x60 up, +0x70 32m sector XYZ)
    pub entity_draw_handler: u64,
    pub entity_type: u64,
    pub entity_ph_inst: u64,
    pub ped_right_vec: u64,
    pub ped_forward_vec: u64,
    pub ped_up_vec: u64,
    pub ped_pos_packed: u64,
    pub ped_entity_id: u64,
    pub pool_storage: u64,
    pub pool_elem_size: u64,
    pub pool_max_count: u64,
    pub pool_active_count: u64,
    pub pool_flags: u64,
    pub clock_hour: u64,
    pub clock_minute: u64,
    pub clock_second: u64,
    pub weather_prev_type: u64,
    pub weather_next_type: u64,
    pub weather_interp: u64,
    pub weather_force_lock: u64,
    pub weather_types_ptr_off: u64,
    pub wanted_level_off: u64,
    pub veh_shader_rgb: u64,
    pub veh_mod_comp_off: u64,
    pub player_info_reset_flags: u64,
    pub model_info_type_byte: u64,
    pub model_info_veh_type: u64,
    // Schema v5 struct offsets
    pub ped_config_flags_base: u64,
    pub ped_config_flags_override: u64,
    pub ped_damage_mult_off: u64,
    pub ped_veh_damage_mult_off: u64,
    pub wep_mgr_active_slot: u64,
    pub wep_mgr_array: u64,
    pub wep_mgr_count: u64,
    pub wep_max_clip: u64,
    pub item_info_hash: u64,
    pub item_info_wep_ptr: u64,
    // Self-validating 5-byte `CALL rel32` main-thread tick, camera-FOV & skinning-matrix hook RVAs
    pub main_tick_callsite: u64,
    pub main_tick_orig_target: u64,
    pub cam_update_callsite: u64,
    pub cam_update_orig_target: u64,
    pub skin_mtx_callsite: u64,
    pub skin_mtx_orig_target: u64,
    pub skin_mtx_lod_callsite_1: u64,
    pub skin_mtx_lod_callsite_2: u64,
    pub skin_mtx_lod_orig_target: u64,
    pub skin_mtx_mp_callsite_1: u64,
    pub skin_mtx_mp_callsite_2: u64,
    pub skin_mtx_mp_callsite_3: u64,
    pub skin_mtx_mp_callsite_4: u64,
    pub skin_mtx_mp_callsite_5: u64,
    pub skin_mtx_mp_orig_target: u64,
    pub skin_mtx_ped_callsite: u64,
    pub skin_mtx_ped_orig_target: u64,
    // Function RVAs executed safely on the main simulation thread
    pub fn_get_model_id_from_hash64: u64,
    pub fn_spawn_cheat_vehicle: u64,
    pub fn_replenish_and_repair: u64,
    pub fn_ped_replenish_silent: u64,
    pub fn_ped_replenish_armor: u64,
    pub fn_vehicle_repair_silent: u64,
    pub fn_set_entity_damage_proof: u64,
    pub fn_get_damage_proof_comp: u64,
    pub fn_get_or_create_damage_proof_comp: u64,
    pub fn_set_damage_proof_comp_flag: u64,
    pub fn_get_player_info: u64,
    pub fn_phys_freeze: u64,
    pub fn_phys_unfreeze: u64,
    pub fn_get_phys_sync_comp: u64,
    pub fn_commit_phys_sync: u64,
    pub fn_ped_teleport: u64,
    pub fn_set_entity_velocity: u64,
    pub fn_get_ped_ragdoll_comp: u64,
    pub fn_get_veh_shader_effect: u64,
    pub fn_get_wanted_comp_ex: u64,
    pub fn_get_ped_net_player: u64,
    pub fn_get_entity_from_handle: u64,
    pub fn_commit_veh_color: u64,
    pub fn_cheat_wanted_up: u64,
    pub fn_cheat_wanted_down: u64,
    pub fn_cheat_cycle_weather: u64,
    pub fn_force_weather: u64,
    /// `(lock: u8)`: writes the `g_Weather` lock byte; script commands clear it before a set.
    pub fn_weather_set_lock: u64,
    /// `()`: clears the scripted weather that `force_weather` starts (it is re-applied every
    /// frame until cleared, which is what snapped the cycle cheat back).
    pub fn_weather_clear_scripted: u64,
    /// `(type: i32, flags: u32)`: the game's "set weather now and keep it" (any type). Flag 2
    /// re-reads the weather's settings block into the live rain/hail/fog values, which is the
    /// step direct writes to the type never did.
    pub fn_weather_set_persist: u64,
    /// `()`: clears the kept weather and the override target (the game's clear command).
    pub fn_weather_clear_persist: u64,
    /// `()`: puts the current weather back on the natural cycle after a clear.
    pub fn_weather_restore_cycle: u64,
    pub fn_set_wanted_level: u64,
    pub fn_clock_set_time: u64,
    pub fn_clock_set_ms_per_minute: u64,
    // Schema v5 functions
    pub fn_set_entity_alpha: u64,
    pub fn_reset_entity_alpha: u64,
    pub fn_get_ped_config_flags_comp: u64,
    pub fn_get_ped_damage_comp: u64,
    pub fn_get_net_player: u64,
    /// Inner of `LAW::_SET_WANTED_ALERT_SUPPRESSION_BLOCKED` (0x02F522C0): `(player object, bool)`,
    /// bit 32 of qword obj+0xB240. Key `set_wanted_alert_suppression_blocked`; older rvas.json
    /// files call it `set_police_ignore_player`, which it is not (docs/research/police Q3).
    pub fn_set_wanted_alert_suppression_blocked: u64,
    /// Inner of `PLAYER::SET_DISPATCH_COPS_FOR_PLAYER` (0x02F52320): `(player object, bool)`; 0 stops
    /// the wanted system sending cops for the player. Key `set_dispatch_cops_for_player`; older
    /// rvas.json files call it `set_everyone_ignore_player`, which it is not.
    pub fn_set_dispatch_cops_for_player: u64,
    pub fn_create_object: u64,
    pub fn_object_params_init: u64,
    pub fn_create_object_direct: u64,
    pub fn_destroy_entity: u64,
    pub fn_request_model_by_id: u64,
    pub fn_has_model_loaded: u64,
    pub fn_release_model_request: u64,
    pub fn_add_explosion: u64,
    pub fn_expl_substruct_ctor: u64,
    pub fn_get_weapon_info: u64,
    pub fn_get_ped_inventory: u64,
    pub fn_get_ped_inv_alt: u64,
    pub fn_get_ped_ammo_comp: u64,
    pub fn_get_ped_weapon_mgr: u64,
    pub fn_get_current_weapon: u64,
    pub fn_resolve_wep_from_slot: u64,
    pub fn_resolve_slot_weapon_obj: u64,
    pub fn_get_weapon_ammo_info: u64,
    pub fn_get_weapon_obj_comp: u64,
    pub fn_get_ped_held_weapon_obj: u64,
    pub fn_give_weapon_to_ped: u64,
    pub fn_give_weapon_inner: u64,
    pub fn_inv_create_batch_tx: u64,
    pub fn_loadout_weapon_add_to_tx: u64,
    pub fn_inv_submit_batch_tx: u64,
    pub fn_inv_add_weapon: u64,
    pub fn_inv_add_weapon_ammo: u64,
    pub fn_inv_add_item_direct_slot: u64,
    pub fn_get_text_by_hash: u64,
    pub fn_inv_add_item_by_hash: u64,
    pub fn_inv_add_item_direct: u64,
    pub fn_has_ped_got_weapon: u64,
    pub fn_equip_ped_weapon: u64,
    pub fn_set_weapon_infinite_ammo: u64,
    pub fn_set_ped_inf_ammo: u64,
    pub fn_set_ped_inf_clip: u64,
    pub fn_set_ammo_in_clip: u64,
    pub fn_refill_weapon_clip: u64,
    // Schema v6 functions (World Gravity, Weapons Remove, Direct Seat Warp, Doors, Dirt, Mods, Engine, Ped Spawner)
    pub fn_set_world_gravity: u64,
    pub fn_remove_all_ped_weapons: u64,
    pub fn_inv_remove_category: u64,
    pub fn_get_ped_seat_warp_comp: u64,
    pub fn_warp_ped_into_vehicle: u64,
    pub fn_veh_door_open: u64,
    pub fn_veh_door_shut: u64,
    pub fn_veh_door_break: u64,
    pub fn_get_veh_dirt_comp: u64,
    pub fn_set_veh_dirt_level: u64,
    pub fn_get_veh_variation_comp: u64,
    pub fn_veh_set_mod_kit: u64,
    pub fn_veh_apply_variation: u64,
    pub fn_veh_set_neon_flags: u64,
    pub fn_get_veh_engine_comp: u64,
    pub fn_inv_get_currency_balance: u64,
    pub fn_get_weapon_component: u64,
    pub fn_set_weapon_comp_flag: u64,
    pub fn_wep_get_owner_ped: u64,
    pub fn_ped_params_ctor: u64,
    pub fn_create_ped_direct: u64,
    pub fn_set_ped_random_variation: u64,
    pub fn_add_ped_to_world: u64,
    // Schema v8 functions (GTA Survival Cores/Stamina/Special/Clean/Bounty, Vehicle Fuel/Lights/Siren/Mods, Weapon Clean/Strip/AmmoType)
    pub fn_get_ped_metabolism_comp: u64,
    pub fn_get_ped_stamina_comp: u64,
    pub fn_ped_replenish_stamina: u64,
    pub fn_get_ped_cores_comp: u64,
    pub fn_replenish_core_full: u64,
    pub fn_ped_replenish_special_cores: u64,
    pub fn_get_ped_special_comp: u64,
    pub fn_ped_refill_special_bar: u64,
    pub fn_ped_clean_damage: u64,
    pub fn_clear_bounty_global: u64,
    pub fn_get_veh_fuel_comp: u64,
    pub fn_veh_refill_fuel_tank: u64,
    pub fn_veh_set_all_fuel_tanks: u64,
    pub fn_veh_set_lights_ex: u64,
    pub fn_veh_set_siren: u64,
    pub fn_veh_set_light_mult: u64,
    pub fn_veh_set_light_mode: u64,
    pub fn_get_veh_extra_comp: u64,
    pub fn_inv_remove_weapon_item: u64,
    pub fn_inv_remove_item_by_guid: u64,
    pub fn_set_weapon_ammo_type_idx: u64,
    // Schema v9 functions (Ped Combat/Follow/Guard/HandsUp AI Tasks, Relationship & Group, Vehicle Wheel/Tire/Drift/Grip)
    pub fn_get_script_handle_for_entity: u64,
    pub fn_get_ped_task_comp: u64,
    pub fn_clear_ped_tasks: u64,
    pub fn_task_combat_ped: u64,
    pub fn_task_follow_to_offset: u64,
    pub fn_task_hands_up: u64,
    pub fn_task_guard_pos: u64,
    pub fn_set_ped_rel_group_hash: u64,
    pub fn_set_ped_rel_group_default: u64,
    pub fn_add_ped_to_player_group: u64,
    pub fn_get_veh_wheel_comp: u64,
    pub fn_veh_set_tyres_can_burst: u64,
    pub fn_veh_set_reduce_grip: u64,
    pub fn_veh_set_grip_mult: u64,
    // Schema v10 functions (Auto-Pilot Driving, Vehicle Chase, World Scenarios, Deep Customs Gloss/Livery/Mods/FuelRate)
    pub fn_task_vehicle_chase: u64,
    pub fn_task_vehicle_drive_wander: u64,
    pub fn_task_vehicle_drive_to_coord: u64,
    pub fn_task_use_nearest_scenario_to_pos: u64,
    pub fn_veh_set_shader_wetness: u64,
    pub fn_veh_set_livery_byte: u64,
    pub fn_veh_get_livery_byte: u64,
    pub fn_veh_set_toggle_mod_bit: u64,
    pub fn_veh_set_fuel_rate: u64,
    // Schema v11 functions (Per-channel Neon, Native Primary RGB, Clear Mod/Extra Bits, Vehicle Gravity Float,
    // Engine/Lock/Door/Tint/Smoke, 3-Channel Weapon Wear + Lock, Native Weather Intensity & FX)
    pub fn_veh_set_neon_channels: u64,
    pub fn_veh_set_primary_rgb_native: u64,
    pub fn_veh_clear_toggle_mod_bit: u64,
    pub fn_veh_clear_extra_bit2: u64,
    pub fn_veh_set_mod_kit_handle: u64,
    pub fn_veh_set_gravity_enabled: u64,
    pub fn_veh_set_gravity_float: u64,
    pub fn_veh_set_engine_bit_224: u64,
    pub fn_veh_set_engine_bit_228: u64,
    pub fn_veh_set_engine_bit_220: u64,
    pub fn_veh_set_lock_flag: u64,
    pub fn_veh_lock_comp: u64,
    pub fn_veh_set_door_control: u64,
    pub fn_veh_set_shader_tint_param: u64,
    pub fn_veh_set_smoke_floats: u64,
    pub fn_wep_set_soot: u64,
    pub fn_wep_set_dirt: u64,
    pub fn_wep_set_rust: u64,
    pub fn_wep_set_never_degrade_native: u64,
    pub fn_weather_set_intensity: u64,
    pub fn_world_set_wind_or_scale: u64,
    pub fn_gfx_set_nightvision_fx: u64,
    pub fn_gfx_set_thermal_fx: u64,
    // Schema v12 functions (Live Waypoint Set/Clear, Physical 3D Weapon Attach/Detach,
    // Real MetaPed Outfits & Variation Commit, Vehicle Audio Radio Mute)
    pub fn_set_new_waypoint: u64,
    pub fn_set_waypoint_off: u64,
    pub fn_wep_get_attach_comp: u64,
    pub fn_wep_comp_list_add: u64,
    pub fn_wep_comp_list_remove: u64,
    pub fn_wep_comp_apply: u64,
    pub fn_get_ped_metaped_comp: u64,
    pub fn_lookup_metaped_outfit: u64,
    pub fn_pick_random_metaped_outfit: u64,
    pub fn_stream_and_apply_metaped_outfit: u64,
    pub fn_apply_metaped_outfit_direct: u64,
    pub fn_veh_get_audio_comp: u64,
    pub fn_veh_get_audio_comp_alt: u64,
    pub fn_veh_set_audio_flag_669: u64,
    pub fn_veh_set_audio_mode_630: u64,
    pub fn_veh_set_audio_flags_118: u64,
    // Schema v13 functions (Player Skin/Model Changer, Live LOD Scale, Body Fat/Muscle Morphs)
    pub fn_change_player_ped: u64,
    pub fn_ped_set_mission_owner: u64,
    pub fn_ped_refresh_post_swap: u64,
    pub fn_post_swap_flag: u64,
    pub fn_get_post_swap_mgr: u64,
    pub fn_post_swap_mgr_commit: u64,
    pub fn_override_lodscale_this_frame: u64,
    pub fn_set_ped_metaped_expr: u64,
    pub fn_apply_ped_metaped_exprs: u64,
    pub fn_ped_set_scale_metab: u64,
    pub fn_get_ped_expr_slot: u64,
    pub fn_get_ped_anim_owner: u64,
    pub fn_skel_bone_id_to_idx: u64,
    pub fn_get_world_height_at_xy: u64,
    // Schema v14 globals & functions (Pause Map Pins, Blip Pool, Dynamic MetaPed Strip,
    // Native Stances/NM Ragdoll/Restrain, Post-Swap Interaction Restore)
    pub waypoint_pin_active: u64,
    pub waypoint_pin_pos: u64,
    pub waypoint_blip_ptr: u64,
    pub gps_route_slot0: u64,
    pub gps_route_slot1: u64,
    pub blip_pool: u64,
    pub player_interaction_mgr: u64,
    pub nm_relax_task_hash: u32,
    pub strip_base_outfit_hash: u32,
    pub strip_underwear_outfit_hash: u32,
    pub default_outfit_hash: u32,
    pub hands_up_clip_dict_hash: u32,
    pub fn_get_ped_metaped_data: u64,
    pub fn_is_base_body_cat: u64,
    pub fn_metaped_remove_categories: u64,
    pub fn_set_ped_stance: u64,
    pub fn_give_ped_nm_message: u64,
    pub fn_set_ped_can_ragdoll: u64,
    pub fn_set_enable_handcuffs: u64,
    pub fn_set_enable_bound_ankles: u64,
    pub fn_task_cower: u64,
    pub fn_get_protag_mgr: u64,
    pub fn_activate_protag_interactions: u64,
    pub fn_refresh_protag_interactions: u64,
    pub fn_set_ped_into_vehicle_direct: u64,
    pub fn_ped_detach_from_vehicle: u64,
    pub fn_get_veh_seat_mgr: u64,
    pub fn_request_clip_dict_by_hash: u64,
    pub fn_is_clip_dict_loaded: u64,
    pub fn_release_clip_dict_by_hash: u64,
    // Schema v15 (Wave 2: Water/Sea Level, Gravity Gun & Car Launch, Zombie Apocalypse)
    pub water_manager: u64,
    pub water_height_offset: u64,
    pub rel_group_zombie: u32,
    pub zombie_ped_hash_1: u64,
    pub zombie_ped_hash_2: u64,
    pub zombie_ped_hash_3: u64,
    pub fn_set_water_sea_state: u64,
    pub fn_is_player_free_aiming: u64,
    pub fn_get_entity_player_is_free_aiming_at: u64,
    pub fn_get_player_target_entity: u64,
    pub fn_get_player_comp: u64,
    pub fn_get_ped_weapons: u64,
    pub fn_activate_physics: u64,
    pub fn_set_ped_combat_attributes: u64,
    pub fn_set_ped_combat_movement: u64,
    pub fn_apply_ped_damage_pack: u64,
    pub fn_vfx_ped_lookup_1: u64,
    pub fn_vfx_ped_lookup_2: u64,
    pub fn_vfx_ped_damage_events: u64,
    // Schema v16 (Wave 3: Play As Animals, Permanent Skin Override, Cross-Ped Wardrobe Parts, Animation Player)
    pub protag_model_hash_0: u64,
    pub protag_model_hash_1: u64,
    pub metaped_default_var_hash: u32,
    pub hands_up_anim_dict_male: u32,
    pub hands_up_anim_dict_female: u32,
    pub hands_up_anim_clip: u32,
    pub fn_get_player_swap_mgr: u64,
    pub fn_change_player_ped_mgr: u64,
    pub fn_ped_factory_create_ped: u64,
    pub fn_get_model_info_by_id: u64,
    pub fn_is_model_loaded_by_id: u64,
    pub fn_get_metaped_type: u64,
    pub fn_check_ped_has_metaped: u64,
    pub fn_metaped_lookup_item: u64,
    pub fn_metaped_validate_item_var: u64,
    pub fn_build_metaped_item_handle_12b: u64,
    pub fn_metaped_set_handle_lod_mask: u64,
    pub fn_request_metaped_handle_stream: u64,
    pub fn_is_metaped_handle_loaded: u64,
    pub fn_apply_metaped_item_direct: u64,
    pub fn_remove_shop_item_by_cat: u64,
    pub fn_task_play_anim: u64,
    pub fn_clear_ped_secondary_task: u64,
    pub fn_clear_ped_tasks_both: u64,
    pub fn_replenish_ped_health: u64,
    // Schema v17 (Wave 4: Live Engine Stats / Body & Nutrition / Profiles / Vehicle Tuning IDs / NPC Weapons)
    pub g_stats_interface: u64,
    pub veh_class_byte: u64,
    pub fn_stat_id_is_valid: u64,
    pub fn_stat_id_is_set: u64,
    pub fn_stat_id_get_int: u64,
    pub fn_stat_id_get_float: u64,
    pub fn_stat_id_get_bool: u64,
    pub fn_stat_id_set_int: u64,
    pub fn_stat_id_set_float: u64,
    pub fn_stat_id_set_bool: u64,
    pub fn_stat_id_inc_int: u64,
    pub fn_stat_id_inc_float: u64,
    pub fn_stat_id_set_u32_ext: u64,
    pub fn_set_ped_height_cm: u64,
    pub fn_ped_set_metab_3a4: u64,
    pub fn_get_veh_variation_comp_fast: u64,
    pub fn_veh_set_extra_bit1: u64,
    pub fn_is_ped_dead: u64,
    // MetaVehicle real body paint shop pipeline (Schema v17)
    pub g_veh_shop_item_store: u64,
    pub veh_paint_cat_primary: u32,
    pub veh_paint_cat_secondary: u32,
    pub veh_paint_cat_tertiary: u32,
    pub veh_paint_cat_trim: u32,
    pub fn_veh_add_mod_item_native: u64,
    pub fn_veh_remove_mod_item_native: u64,
    /// `get_veh_mod_comp(ecs_id) -> *mut ModComp` (null when the car has none). The mod natives
    /// use the component without a null check: call this first (docs/research/looks, E6).
    pub fn_get_veh_mod_comp: u64,
    /// `_APPLY_VEHICLE_PRESET_BY_HASH` inner: `fn(&ScriptHandle16, preset_hash)` (E14, E15).
    pub fn_veh_apply_preset_native: u64,
    /// Mod component fields: kit (u32), current preset (u32), fitted item count (u32), fitted
    /// item pointers; in a fitted item: its hash (u32) and its definition, whose slot hash (u32)
    /// is at `veh_mod_def_slot_off` (E9, E11, E12, E16). Built-in defaults for 1.0.2.1.
    pub veh_mod_comp_kit_hash_off: u64,
    pub veh_mod_comp_preset_off: u64,
    pub veh_mod_comp_installed_count_off: u64,
    pub veh_mod_comp_installed_arr_off: u64,
    pub veh_mod_item_hash_off: u64,
    pub veh_mod_item_def_off: u64,
    pub veh_mod_def_slot_off: u64,
    pub fn_veh_get_paint_item_rgb_native: u64,
    pub fn_veh_get_items_for_category: u64,
    pub fn_veh_get_available_categories: u64,
    pub fn_game_heap_free: u64,
    pub fn_veh_set_color_combo: u64,
    pub fn_veh_get_color_combo_count: u64,
    // Schema v18 (Wave 5: Async Mission Launcher & RAM-Safe Chaos Randomizer)
    pub g_script_store_mod_id: u64,
    pub g_script_store_slots: u64,
    pub g_script_store_slot_stride: u64,
    pub g_script_store_alloc_bitset: u64,
    pub g_script_store_entries: u64,
    pub g_script_store_entry_count: u64,
    pub g_script_store_buckets: u64,
    pub g_script_store_bucket_count: u64,
    pub g_scr_threads: u64,
    pub g_mission_mgr: u64,
    pub g_ui_script_event_mgr: u64,
    pub ui_event_channel_progress: u32,
    pub ui_event_type_item_select: u32,
    pub script_hash_main: u32,
    pub veh_model_info_flags0: u64,
    pub veh_model_info_flags3: u64,
    pub veh_model_info_flags4: u64,
    pub veh_siren_flags: u64,
    pub scr_thread_program_ptr: u64,
    pub scr_thread_script_hash: u64,
    pub scr_thread_state: u64,
    pub scr_thread_id: u64,
    pub scr_prog_ep_count: u64,
    pub scr_prog_ep_array: u64,
    pub fn_str_request_set: u64,
    pub fn_str_request_release: u64,
    pub fn_stream_has_object_loaded: u64,
    pub fn_start_script_by_hash: u64,
    pub fn_scr_gc_scope_enter: u64,
    pub fn_scr_gc_scope_exit: u64,
    pub fn_terminate_script_thread: u64,
    pub fn_get_active_mission_hash: u64,
    pub fn_dispatch_ui_script_event: u64,
    // Reconciled auxiliary schema fields (counted in `populated_count`)
    // Schema v19 (Wave 6: Clone Key / Immobilizer Bypass, Granular Body Morphs, Tattoos, Pause-Menu Mission Controls, Exact RelTempMgr)
    pub g_disable_veh_keyless: u64,
    pub g_rel_temp_mgr: u64,
    pub metaped_expr_ns_prefix: u32,
    pub ui_event_channel_pause: u32,
    pub ui_event_item_selected: u32,
    pub ui_event_skip_stage: u32,
    pub ui_event_restart_stage: u32,
    pub ui_event_restart_mission: u32,
    pub ui_event_quit_mission: u32,
    pub rel_temp_char_key_p0: u32,
    pub rel_temp_char_key_p1: u32,
    pub rel_thresh_t1: u32,
    pub rel_thresh_t2: u32,
    pub rel_thresh_t3: u32,
    pub veh_ign_flags_off: u64,
    pub veh_ign_cb_a_off: u64,
    pub veh_ign_cb_b_off: u64,
    pub veh_ign_cb_fn_off: u64,
    pub veh_seat_mgr_lock_off: u64,
    pub veh_door_lock_flags_off: u64,
    pub ped_cap_flags_off: u64,
    pub rel_score_off: u64,
    pub rel_frosty_off: u64,
    pub rel_frozen_off: u64,
    pub rel_tier_off: u64,
    pub temp_entry_char_key_off: u64,
    pub fn_set_disable_veh_keyless_global: u64,
    pub fn_get_veh_door_lock_comp: u64,
    pub fn_get_ped_cap_comp: u64,
    pub fn_set_relationship_score: u64,
    pub fn_set_relationship_tier: u64,
    pub fn_set_relationship_frosty: u64,
    pub fn_set_relationship_frozen: u64,
    pub fn_get_relationship_tier: u64,
    pub fn_get_relationship_score: u64,
    pub fn_set_relationship_max_cap: u64,
    pub fn_set_relationship_min_floor: u64,
    pub fn_get_rel_threshold: u64,
    pub fn_get_local_temp_entry: u64,
    pub fn_find_temp_entry_by_key: u64,
    pub fn_set_temperament_score: u64,
    pub fn_set_temperament_lock: u64,
    pub fn_get_temperament_score: u64,
    pub fn_get_temperament_tier: u64,
    pub fn_get_temperament_lock: u64,
    pub fn_get_temp_tier_from_score: u64,
    pub fn_temp_tier_to_hud: u64,
    // Schema v20 (Wave 8: Vehicle Tracker Removal, Live 3D Ghost Vehicle Preview)
    pub veh_tracker_cat_hash: u32,
    pub veh_tracker_flags_off: u64,
    pub veh_tracker_timer_off: u64,
    pub fn_get_veh_mod_by_cat: u64,
    pub fn_get_veh_tracker_comp: u64,
    pub fn_set_entity_collision: u64,
    // Schema v21 (Wave 9 Phase 2: TimeScale MaxMode, LSC Wash/Lights, WorldProbe Raycast,
    // Script Fire/Explosion, Weapon Rapid-Fire Offsets, MetaPed Variations/HairColor, Entity Attach)
    pub time_scale_max_mode: u64,
    pub fw_timer_time_scale: u64,
    pub metaped_cat_haircolor: u32,
    pub wep_item_info_off: u64,
    pub wep_holder_info_off: u64,
    pub wep_info_tbs_min_off: u64,
    pub wep_info_tbs_max_off: u64,
    pub wep_info_tbs_cache_off: u64,
    pub wep_info_spinup_off: u64,
    pub mp_item_parent_hash_off: u64,
    pub mp_item_var_count_off: u64,
    pub mp_item_var_ptr_off: u64,
    pub mp_item_var_stride: u64,
    pub fn_veh_wash_native: u64,
    pub fn_veh_set_headlights_native: u64,
    pub fn_veh_set_highbeams_native: u64,
    pub fn_add_explosion_native: u64,
    pub fn_start_script_fire_timed: u64,
    pub fn_stop_entity_fire: u64,
    pub fn_worldprobe_raycast_sync: u64,
    pub fn_wep_refill_instant_native: u64,
    pub fn_attach_entity_to_entity: u64,
    pub fn_detach_entity: u64,
    // Schema v22 (Wave 10D: TRUE Rainbomizer ambient-only callsite hooks & params offsets)
    pub rainbo_veh_callsite_1: u64,
    pub rainbo_veh_callsite_2: u64,
    pub rainbo_veh_callsite_3: u64,
    pub rainbo_veh_callsite_4: u64,
    pub rainbo_veh_orig_target: u64,
    pub rainbo_ped_street_callsite: u64,
    pub rainbo_ped_driver_callsite: u64,
    pub rainbo_ped_pass_callsite: u64,
    pub rainbo_ped_scen_callsite: u64,
    pub rainbo_ped_orig_target: u64,
    pub veh_create_model_id_off: u64,
    pub veh_create_pop_type_off: u64,
    // Schema v23 (Wave 10 Community: Waypoint/Pin, UIApps Mission Launcher, Melee/Voice, Gym 1-5, Bags, FOW, ClipSets, HD Outfit LOD)
    pub map_target_mode: u64,
    pub map_target_pos: u64,
    pub map_focus_pos: u64,
    pub map_focus_priority: u64,
    pub gps_route_slots_base: u64,
    pub primary_map_blip_ptr: u64,
    pub stat_prefix_protag_a: u32,
    pub stat_prefix_protag_b: u32,
    pub stat_base_current_level: u32,
    pub stat_base_attr_points: u32,
    pub stat_base_attr_rank: u32,
    pub stat_perm_muscle: u32,
    pub stat_perm_body_weight: u32,
    pub stat_perm_cardio: u32,
    pub stat_perm_focus: u32,
    pub stat_perm_health_max: u32,
    pub stat_perm_stamina_max: u32,
    pub stat_perm_focus_max: u32,
    pub stat_perm_special_max: u32,
    pub metaped_cat_duffel_bag: u32,
    pub item_hash_backpack: u32,
    pub item_hash_duffel_bag: u32,
    pub item_hash_stash_bag: u32,
    pub item_hash_explosives_bag: u32,
    pub item_hash_tote_bag: u32,
    pub item_hash_briefcase: u32,
    pub item_hash_cooler: u32,
    pub item_hash_crate: u32,
    pub item_hash_wallet: u32,
    pub fow_map_primary: u32,
    pub clipset_protag_a_move: u32,
    pub weapon_unarmed_human: u32,
    pub metaped_var_blacklist: u32,
    pub speech_params_force: u32,
    pub speech_params_standard: u32,
    pub speech_hash_greet: u32,
    pub speech_hash_greet_friendly: u32,
    pub speech_hash_taunt: u32,
    pub speech_hash_curse: u32,
    pub speech_hash_cheer: u32,
    pub speech_hash_thanks: u32,
    pub speech_hash_shocked: u32,
    pub speech_hash_insult: u32,
    pub speech_hash_bye: u32,
    pub animal_speech_comp_hash: u32,
    pub animal_vocal_bark: u32,
    pub animal_vocal_growl: u32,
    pub animal_vocal_roar: u32,
    pub animal_vocal_hiss: u32,
    pub animal_vocal_attack: u32,
    pub animal_vocal_call: u32,
    pub animal_vocal_warning: u32,
    pub animal_vocal_squawk: u32,
    pub animal_vocal_purr: u32,
    pub animal_vocal_scream: u32,
    pub animal_vocal_snort: u32,
    pub animal_vocal_idle: u32,
    pub animal_vocal_pain: u32,
    pub fn_get_uiapp_mgr: u64,
    pub fn_is_uiapp_running_by_hash: u64,
    pub fn_close_uiapp_by_hash: u64,
    pub fn_launch_uiapp_with_entry: u64,
    pub fn_launch_uiapp_direct: u64,
    pub fn_mission_mgr_clear: u64,
    pub fn_get_ped_default_unarmed_weapon: u64,
    pub fn_audio_is_ambient_speech_playing: u64,
    pub fn_ped_set_metabolism_full: u64,
    pub fn_inv_lookup_catalog_item: u64,
    pub fn_set_minimap_fow_enabled: u64,
    pub fn_fow_get_layer_enabled: u64,
    pub fn_reset_minimap_fow: u64,
    pub fn_get_fow_mgr: u64,
    pub fn_is_ped_protag_male: u64,
    pub fn_is_ped_protag_female: u64,
    pub fn_metaped_get_variations: u64,
    pub fn_speech_req_init: u64,
    pub fn_speech_req_set_params: u64,
    pub fn_speech_play_ped_direct: u64,
    pub fn_speech_req_dtor_inner: u64,
    pub fn_speech_req_heap_free: u64,
    pub fn_get_component_by_hash: u64,
    pub fn_play_animal_vocalization: u64,
    pub fn_play_pain_native: u64,
    pub fn_get_ped_pain_comp: u64,
    pub fn_pain_params_init: u64,
    pub fn_play_pain_direct: u64,
    pub fn_pain_params_free: u64,
    // Schema v24 (v3.0.1 Gap-Closure: Progress UIApp, Visible 3D Bags, Pause Map FOW Gate, Map Pin Markers, Motion/Speech Telemetry)
    pub uiapp_hash_progress: u32,
    pub uiapp_entry_progress_main: u32,
    pub uiapp_entry_from_pause: u32,
    pub metaped_cat_backpack: u32,
    pub metaped_bag_backpack_m: u32,
    pub metaped_bag_backpack_f: u32,
    pub metaped_bag_duffels: [u32; 8],
    pub map_marker_active_id: u64,
    pub map_marker_pos: u64,
    pub map_pin_alt_active: u64,
    pub map_pin_alt_pos: u64,
    pub g_speech_queue_count: u64,
    pub fow_mgr_hide_flag_off: u64,
    pub fow_mgr_hide_render_off: u64,
    pub fow_layer_revealed_all_off: u64,
    pub motion_active_clipset_off: u64,
    pub fn_launch_uiapp_by_hash_ret: u64,
    pub fn_fow_is_layer_revealed_all: u64,
    // Schema v25 (v3.0.1 Rev 2: Real 3D Bags CAT, Female Duffels/Totes, Inv GUID Offsets, Real LocoController API)
    pub metaped_cat_bags_3d: u32,
    pub metaped_cat_fannypack: u32,
    pub metaped_bag_duffels_f: [u32; 8],
    pub g_loco_manager: u64,
    pub loco_motion_type_table_groups: u64,
    pub loco_motion_type_table_ptr: u64,
    pub loco_mt_stairs: u32,
    pub loco_mt_style_a: u32,
    pub loco_mt_style_b: u32,
    pub loco_mt_style_c: u32,
    pub loco_mt_style_d: u32,
    pub inv_item_def_off: u64,
    pub inv_def_hash_off: u64,
    pub loco_ctrl_off: u64,
    pub loco_arch_hash_off: u64,
    pub loco_arch_ptr_off: u64,
    pub fn_get_ped_loco_comp: u64,
    pub fn_set_ped_movement_style: u64,
    pub fn_reset_ped_movement_style: u64,
    pub fn_get_ped_movement_style: u64,
    pub fn_loco_has_motion_type: u64,
    // Schema v26 (v3.0.1 Run 2 Final Fixes: Direct Player Melee, Animal Vocal Chain, Pause-Safe Tick + Mission DeepLink, Async Bag GUID)
    pub g_is_game_paused: u64,
    pub inv_invalid_tx_id: u64,
    pub uiapp_cat_missions_ch1: u32,
    pub uiapp_cat_missions_card: u32,
    pub uiapp_deeplink_flags: u32,
    pub ped_vtable_get_speech_off: u64,
    pub audio_ent_vtable_get_comp_mgr_off: u64,
    pub model_info_animal_audio_hash_off: u64,
    pub pause_safe_tick_callsite: u64,
    pub pause_safe_tick_orig_target: u64,
    pub fn_task_put_ped_into_melee: u64,
    pub fn_get_ped_speech_entity_direct: u64,
    pub fn_get_component_by_hash_alt: u64,
    pub fn_get_game_dat_mgr: u64,
    pub fn_game_dat_lookup_class: u64,
    pub fn_inv_lookup_item_db: u64,
    pub fn_is_game_paused: u64,
    // Schema v27 (v3.0.1 Run 3 Closure: Dual-Layer 3D Bag Bodies, Real CHealthComponent, 3-Tier Animal Vocal, 0-Arg Scripts)
    pub metaped_cat_back_gear: u32,
    pub metaped_bag_body_backpack_f: u32,
    pub metaped_bag_body_backpack_f_tank: u32,
    pub metaped_bag_body_backpack_m: u32,
    pub metaped_bag_body_loot: [u32; 5],
    pub animal_vocal_ctx_default: u32,
    pub animal_vocal_engine_call: u32,
    pub script_hash_standalone_0arg: u32,
    pub script_hash_photomode: u32,
    pub health_comp_cur_off: u64,
    pub health_comp_max_off: u64,
    pub fn_get_ped_health_comp: u64,
    pub fn_health_comp_set_health: u64,
    pub fn_health_comp_is_dead: u64,
    pub fn_get_ped_speech_ent_direct: u64,
    pub fn_speech_play_sound_hash: u64,
    // Schema v28 (v3.1.0: Character Appearance Swap, Full Base-Body Strip, 5-Layer Owned-Car Unlock,
    // Pause-Map POI Star Marker Swiss-Table, and True 6-Star Max Wanted API)
    pub metaped_cat_bodyuppers: u32,
    pub metaped_body_upper_root_m: u32,
    pub metaped_body_upper_root_f: u32,
    pub metaped_body_upper_protag_m: u32,
    pub metaped_body_upper_protag_f: u32,
    pub metaped_body_lower_root_m: u32,
    pub metaped_body_lower_root_f: u32,
    pub metaped_body_lower_bare_m: u32,
    pub metaped_body_lower_bare_f: u32,
    pub metaped_body_lower_protag_m: u32,
    pub metaped_body_lower_protag_f: u32,
    pub metaped_body_nipples_f: u32,
    pub metaped_body_nipples_f_base: u32,
    pub g_map_marker_mgr: u64,
    pub max_wanted_points: u64,
    pub wanted_max_points_cap: u64,
    pub entity_model_info_off: u64,
    pub model_info_hash64_off: u64,
    pub outfit_record_lod_off: u64,
    pub outfit_record_token_off: u64,
    pub veh_entry_state_off: u64,
    pub veh_door_lock_bitset_off: u64,
    pub veh_door_lock_override_off: u64,
    pub veh_door_lock_flags61_off: u64,
    pub veh_door_lock_flags63_off: u64,
    pub veh_seat_mgr_flags10_off: u64,
    pub veh_seat_mgr_flags14_off: u64,
    pub veh_seat_mgr_block_entry_off: u64,
    /// The seat list in a car's seat manager (`get_veh_seat_mgr`): last seat index byte at +2,
    /// occupant ids at +0x44 + 4 × seat. Co-op reads the local player's real seat from it
    /// (0 = feature off: co-op works the seat out).
    pub veh_seat_list_off: u64,
    pub veh_var_comp_flags_off: u64,
    pub veh_tracker_arr_count_off: u64,
    pub veh_tracker_arr_ptr_off: u64,
    pub veh_tracker_entry_stride: u64,
    pub veh_tracker_entry_flags_off: u64,
    pub map_marker_groups_count_off: u64,
    pub map_marker_groups_ptr_off: u64,
    pub map_marker_group_stride: u64,
    pub map_marker_bucket_stride: u64,
    pub map_marker_entries_off: u64,
    pub map_marker_entry_stride: u64,
    pub map_marker_count_off: u64,
    pub map_marker_max_entries: u64,
    pub ped_factory_callsite_1: u64,
    pub ped_factory_callsite_2: u64,
    pub ped_factory_orig_target: u64,
    pub dress_ped_callsite_1: u64,
    pub dress_ped_callsite_2: u64,
    pub dress_ped_callsite_3: u64,
    pub dress_ped_callsite_4: u64,
    pub dress_ped_callsite_5: u64,
    pub dress_ped_callsite_6: u64,
    pub dress_ped_orig_target: u64,
    pub session_reset_callsite_1: u64,
    pub session_reset_callsite_2: u64,
    pub session_reset_orig_target: u64,
    pub fn_get_model_look_appearance: u64,
    pub fn_is_model_and_look_loaded: u64,
    pub fn_request_model_and_look_async: u64,
    pub fn_is_stream_req_loaded: u64,
    pub fn_resolve_stream_req_look: u64,
    pub fn_pin_outfit_record: u64,
    pub fn_stream_req_dtor: u64,
    pub fn_lookup_outfit_record: u64,
    pub fn_dress_existing_ped: u64,
    pub fn_session_reset: u64,
    pub fn_veh_set_doors_locked_direct: u64,
    pub fn_veh_door_lock_set_state: u64,
    pub fn_veh_clear_exclusive_drivers: u64,
    pub fn_set_max_wanted_level: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (u32 entity id) -> ragdoll state component or 0; state u32 at +0x4AC (low nibble 6 = ragdolling).
    pub fn_ped_ragdoll_state_comp: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (CPed*) -> bool: swimming fully under water.
    pub fn_ped_is_swimming_under_water: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (CPed*) -> bool: the game's shooting flag.
    pub fn_ped_is_shooting: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (CPed*) -> bool: horn control pressed in the last 250 ms.
    pub fn_ped_is_pressing_horn: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle, u8 on, u8 instantly, u8 disable_autostart); the handle must be a live car.
    pub fn_veh_set_engine_on_h: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle, u8 on).
    pub fn_veh_set_siren_h: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle, i32 duration).
    pub fn_veh_play_horn_for_duration_h: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle).
    pub fn_veh_stop_horn_h: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (u32 entity id) -> steering component or 0.
    pub fn_veh_steer_comp: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (steering component) -> f32 steering angle.
    pub fn_veh_get_steering_from_comp: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle, f32); no null check on the steering component: check veh_steer_comp first.
    pub fn_veh_set_steer_bias_h: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle) -> f32 0..1.
    pub fn_veh_get_engine_health_h: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle) -> f32 0..1.
    pub fn_veh_get_body_health_h: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle) -> f32 0..1.
    pub fn_veh_get_petrol_tank_health_h: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle, f32 0..1).
    pub fn_veh_set_engine_health_h: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle, f32 0..1).
    pub fn_veh_set_body_health_h: u64,
    /// Co-op state sync (docs/research/sync-state/NOTES.md): (&ScriptHandle, f32 0..1).
    pub fn_veh_set_petrol_tank_health_h: u64,
    /// Car copies driven by their driver's controls (docs/research/carinput/NOTES.md §11.1):
    /// `(u32 vehicle id at CVehicle+0x9C, u64 joaat(key) << 32, const CiValue* /*16-aligned*/,
    /// u32 flags)`; finds the control-input component itself and does nothing without one.
    pub fn_veh_ci_store: u64,
    /// carinput: `(Comp*, u64 key64, const CiValue*, u32 flags, u32 hold_ms)`: the component-level
    /// store `veh_ci_store` calls (not used: kept for plugins and tests).
    pub fn_veh_ci_store_comp: u64,
    /// carinput: `(Comp*, CiValue* out8, u64 key64) -> CiValue*`: the value if latched or written
    /// in the last resolve, else the key's default (the read-back check).
    pub fn_veh_ci_fetch: u64,
    /// carinput: `(Comp*, u64 key64) -> KeyDef*` or null: +0 type, +4 default, +8 min, +0xC max,
    /// +0x10 mode, +0x14 flags (the definitions log, and the ranges of the read-back check).
    pub fn_veh_ci_def_of: u64,
    /// carinput: `(Comp*) -> f32`: the throttle (sender).
    pub fn_veh_get_throttle_from_comp: u64,
    /// carinput: `(Comp*) -> f32`: the brake (sender).
    pub fn_veh_get_brake_from_comp: u64,
    /// carinput: `(Comp*) -> bool`: the handbrake, value > 0 (sender).
    pub fn_veh_get_handbrake_from_comp: u64,
    /// carinput: `(&ScriptHandle, u64 hash /*joaat in the low 32 bits*/, f32, u32 flags)`: the
    /// `_SET_VEHICLE_CONTROL_INPUT_FLOAT` implementation (ORs 0x1000 in, then `veh_ci_store`);
    /// fallback 2 (`[coop] car_inputs_native`, or `veh_ci_store` missing).
    pub fn_veh_set_ci_float_h: u64,
    /// carinput: `(&ScriptHandle, u64 hash, bool)`: a disabled key refuses every write (fallback 1).
    pub fn_veh_set_ci_enabled_h: u64,
    /// carinput: `(&ScriptHandle, u64 hash, f32* out) -> bool` (not used: kept for plugins).
    pub fn_veh_tryget_ci_value_h: u64,
    /// carinput: `(&ScriptHandle, f32)` `SET_VEHICLE_BRAKE` (write flags 0; not used).
    pub fn_veh_set_brake_h: u64,
    /// carinput: `(&ScriptHandle, bool)` `SET_VEHICLE_HANDBRAKE` (write flags 0; not used).
    pub fn_veh_set_handbrake_h: u64,
    /// carinput: `(&ScriptHandle, bool)` `SET_VEHICLE_KEEP_ENGINE_ON_WHEN_ABANDONED`.
    pub fn_veh_keep_engine_on_abandoned_h: u64,
    /// carinput: `(Comp*, const DrivingInputs*, u32 flags)`: the composite writer AI tasks use
    /// (flags | 1; not used).
    pub fn_veh_set_driving_inputs: u64,
    /// Police in co-op (docs/research/police/NOTES.md, rvas-proposed.json): `(CPed*, bool)` inners of
    /// `PLAYER::SET_POLICE_IGNORE_PLAYER` and `PLAYER::SET_EVERYONE_IGNORE_PLAYER`.
    pub fn_set_police_ignore_player_h: u64,
    pub fn_set_everyone_ignore_player_h: u64,
    /// Police: `(&ScriptHandle, u32 state 0..5, u32 mode 0..2, u32 p3)`, the inner of
    /// `_SET_EMERGENCY_VEHICLE_SIREN_STATE`; refuses a state the car has no part for (set it after the preset).
    pub fn_veh_set_emergency_siren_state_h: u64,
    /// Police: `(&ScriptHandle, bool)`, inner of `AUDIO::SET_SIREN_WITH_NO_DRIVER`.
    pub fn_veh_set_siren_no_driver_h: u64,
    /// Police: `(&ScriptHandle) -> bool`, inner of `_IS_LAW_ENFORCEMENT_VEHICLE` (the "police" tag).
    pub fn_veh_is_law_enforcement_h: u64,
    /// Police: `(CPed*) -> bool`, inner of `_IS_PED_A_COP`.
    pub fn_ped_is_cop_h: u64,
    /// Police: the dispatched-unit table (110 record pointers), its live-record count byte, and the
    /// record offsets of the unit's ped-pool handle and of the player it was sent for.
    pub dispatch_unit_table: u64,
    pub dispatch_unit_count: u64,
    pub dispatch_rec_ped_off: u64,
    pub dispatch_rec_player_off: u64,
    // ---- Shared traffic and the real population switches (docs/research/traffic/NOTES.md).
    // Each is optional: a missing key (0) leaves out only what uses it.
    /// `(f32)`: this frame's random-vehicle density (the game keeps the lowest value set in a frame).
    pub fn_veh_density_set_random_this_frame: u64,
    /// `(f32)`: this frame's parked-vehicle density.
    pub fn_veh_density_set_parked_this_frame: u64,
    /// `(f32)`: this frame's on-roads vehicle density (`0x0A4A7D18` via `min(cur, mult)`).
    pub fn_veh_density_set_on_roads_this_frame: u64,
    /// `(f32)`: sets both random and parked vehicle densities for this frame.
    pub fn_veh_density_set_this_frame: u64,
    /// `(u32 0..=2)`: sets the ambient vehicle population budget (0 = none, 2 = normal).
    pub fn_veh_population_budget_set: u64,
    /// `() -> u64`: returns the vehicle population budget manager (`u32` budget at `+0xAC`).
    pub fn_veh_population_budget_mgr: u64,
    /// `(f32)`: persistent cap on random-vehicle density (until set again).
    pub fn_veh_density_cap_random_set: u64,
    /// `(f32)`: persistent cap on parked-vehicle density.
    pub fn_veh_density_cap_parked_set: u64,
    /// `(f32)`: this frame's pedestrian density.
    pub fn_ped_density_set_this_frame: u64,
    /// `(f32)`: this frame's wandering-pedestrian density (`min(cur, mult)`).
    pub fn_wandering_ped_density_set_this_frame: u64,
    /// `(f32)`: this frame's scenario-pedestrian density (`min(cur, mult)`).
    pub fn_scenario_ped_density_set_this_frame: u64,
    /// `(f32 0..=1)`: persistent maximum ambient pedestrian density.
    pub fn_max_ambient_ped_density_set: u64,
    /// `(u32 vehicle id) -> component or 0`: parked = `(u32[comp + veh_parked_comp_flags_off] & 0xA) != 0`.
    pub fn_veh_parked_comp: u64,
    /// `(u32 ped id) -> bool`: the ped is a player.
    pub fn_is_ped_a_player_by_id: u64,
    /// `(&ScriptHandle ped, &GoStraightParams)`: walk straight to a point (layout in hook.rs).
    pub fn_task_go_straight_to_coord_h: u64,
    /// `(CPed*, f32 0..=3)`: how fast the ped wants to move (1 walk, 2 run, 3 sprint).
    pub fn_set_ped_desired_move_blend_ratio: u64,
    /// `(&ScriptHandle ped, f32 heading in radians, i32 timeout ms)`: TASK_ACHIEVE_HEADING's
    /// implementation (handler 0x044C42E0 passes cells 0-1, 2 and 3; it wraps the heading with ±π).
    pub fn_task_achieve_heading_h: u64,
    /// `(CPed*, f32 mbr) -> f32 speed_mps`: `_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED` (handler 0x04BD3050).
    /// NOTE (docs/research/loco2/NOTES.md): converts MBR (unit 0) -> m/s (unit 2), NOT m/s -> MBR!
    /// Kept for plugin/table compatibility; co-op locomotion uses `update_ped_task_travel_speed` / `ped_speed_to_mbr_inner`.
    pub fn_ped_get_move_blend_ratio_for_speed: u64,
    /// `(CPed*, *const ScriptTravelSpeed)`: `TASK::_UPDATE_PED_TASK_TRAVEL_SPEED` (handler 0x044CBD10).
    /// Kept for plugin/table compatibility; co-op locomotion paces via `SET_PED_DESIRED_MOVE_BLEND_RATIO`
    /// (`0x044EDB50`) + `ped_speed_to_mbr_inner` (`0x051F7CD0`) because travel-speed omits `[+0x2741/+0x2742]`.
    pub fn_update_ped_task_travel_speed: u64,
    /// `(u32 ent_id, f32 speed_mps, *const c_void opt_override) -> f32 mbr (0..=3)`:
    /// engine `CTravelSpeed::SpeedToMBR` using the ped's 4-gait speed table (`loco+0x1424..0x1444`).
    pub fn_ped_speed_to_mbr_inner: u64,
    /// `(&ScriptHandle, &Vec4A pos, u8 keep_tasks, u8 clear_area, u8 flag6, f32 p5)`:
    /// `ENTITY::SET_ENTITY_COORDS_NO_OFFSET` (handler 0x03C136D0). `keep_tasks=1` sets bit `0x10`
    /// so `CPed::TeleportInner` (`0x01CAAD90`) preserves active tasks; `0` clears all ped tasks!
    pub fn_set_entity_coords_no_offset_h: u64,
    /// `(&ScriptHandle, &Vec4A pos, f32 heading_rad, u8 keep_tasks, u8 clear_area, f32 p5)`:
    /// `ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` (handler 0x03C135B0). Heading in radians;
    /// `keep_tasks=1` preserves active tasks (`0` calls `ClearAllPedTasksImmediately`).
    pub fn_set_entity_coords_heading_no_offset_h: u64,
    /// `(CPed*, f32 heading_rad)`: `PED::SET_PED_DESIRED_HEADING` (handler 0x04BD89B0). Radians.
    pub fn_set_ped_desired_heading: u64,
    /// `(&ScriptHandle, f32 heading_rad)`: `ENTITY::SET_ENTITY_HEADING` (handler 0x03C13B80). Radians.
    pub fn_set_entity_heading_h: u64,
    /// `(&ScriptHandle, u32 cmd_id) -> i32`: `TASK::GET_SCRIPT_TASK_STATUS` (handler 0x044BF470).
    /// `0=waiting, 1=performing, 7=not running` (`0x4E`=go_straight, `0x02`=achieve_heading).
    pub fn_get_script_task_status_h: u64,
    /// `(&ScriptHandle, u8 reset_loco, u8 clear_primary, u8 clear_secondary, u8 reset_motion)`:
    /// `TASK::_CLEAR_PED_TASKS_ADVANCED` (handler 0x044BD540).
    pub fn_clear_ped_tasks_advanced_h: u64,
    /// `(CPed*, *mut f32 out_x, *mut f32 out_y) -> u8`: `PED::GET_PED_CURRENT_MOVE_BLEND_RATIO`
    /// (handler 0x04BCC240, impl 0x04BE9FE0). Reads live current MBR vector from `loco+0x1490`.
    pub fn_get_ped_current_move_blend_ratio: u64,
    /// `(CPed*, bool)`: the ped keeps its task.
    pub fn_set_ped_keep_task: u64,
    /// `(&ScriptHandle ped, bool)`: the ped ignores what happens around it.
    pub fn_set_blocking_of_non_temporary_events_h: u64,
    /// `(&ScriptHandle ped, f32 heading, i32 flags)`: wander about like ambient people.
    pub fn_task_wander_standard_h: u64,
    /// `(u32 ped id) -> record or 0`: a person's delete record (NOTES 2.7); 0 = torn down.
    pub fn_ped_delete_record: u64,
    /// `(u32 vehicle id) -> record or 0`: a car's delete record (NOTES 2.7).
    pub fn_veh_delete_record: u64,
    /// `(CPed*, u8 can_ragdoll)`: inner of `PED::SET_PED_CAN_RAGDOLL` (0x04BD83B0); operates on
    /// `ped_ragdoll_state_comp` (+0x4AC state nibble: 0 = disabled, 2 = normal, 6 = ragdolling)
    /// and immediately exits any active ragdoll when passed `0`.
    pub fn_ped_set_can_ragdoll_direct: u64,
    /// `(CPed*) -> u8`: inner of `PED::IS_PED_JUMPING` (0x04BD0EA0).
    pub fn_ped_is_jumping: u64,
    /// `(CPed*) -> u8`: inner of `TASK::IS_PED_SPRINTING` (0x044C14B0).
    pub fn_ped_is_sprinting: u64,
    /// `(*mut Vec4A out, *const ScriptHandle, u8 relative)`: inner of `ENTITY::GET_ENTITY_SPEED_VECTOR` (0x03C0A880).
    pub fn_get_entity_speed_vector: u64,
    /// `(*const ScriptHandle, *const Vec4A vel)`: inner of `ENTITY::SET_ENTITY_VELOCITY` (0x03C14F10);
    /// resolves the universal entity physics component (`0x050BB780`) so it works on Peds, Vehicles, and Objects.
    pub fn_set_entity_velocity_h: u64,
    /// Globals: this frame's random, on-roads, and parked vehicle densities (reset to 1.0 by the game every frame).
    pub veh_density_random_frame: u64,
    pub veh_density_on_roads_frame: u64,
    pub veh_density_parked_frame: u64,
    /// Globals: the persistent caps (read to restore them after a hold).
    pub veh_density_cap_random: u64,
    pub veh_density_cap_parked: u64,
    pub max_ambient_ped_density: u64,
    /// Global: the size of the game's deferred-delete ring (u32), logged once.
    pub entity_delete_queue_cap: u64,
    /// Entity population bits: u32 at this offset, bits 18..=21.
    pub entity_pop_flags_off: u64,
    /// Vehicle creation params: the population type (low 4 bits; `veh_create_pop_type_off` 0x634 is not it).
    pub veh_create_pop_type_param_off: u64,
    /// Flags in the parked component (`fn_veh_parked_comp`).
    pub veh_parked_comp_flags_off: u64,
    // Co-op player map blips (scrThread-free CScriptResource_Blip / CBlipManager inner functions).
    /// Primary player blip style hash (fallback to `blip_style_coop_fallback` if 0 or rejected).
    pub blip_style_coop_player: u64,
    /// Fallback friend/companion blip style hash.
    pub blip_style_coop_fallback: u64,
    /// `(*mut ScriptResourceBlip, *const u32 style, u32 key, u64 entity, u32, *const Vec4A offset, u8) -> *mut ScriptResourceBlip`:
    /// inner entity-blip ctor of `MAP::BLIP_ADD_FOR_ENTITY` (0x044BC040 -> 0x044F8DE0), no scrThread TLS.
    pub fn_blip_add_for_entity_res: u64,
    /// `(*mut ScriptResourceBlip, *const u32 style, *const Vec4A pos) -> *mut ScriptResourceBlip`:
    /// inner coords-blip ctor of `MAP::BLIP_ADD_FOR_COORDS` (0x044BBFE0 -> 0x044F8F20), no scrThread TLS.
    pub fn_blip_add_for_coords_res: u64,
    /// `(*mut ScriptResourceBlip)`: `CScriptResource_Blip::Destroy` (removes entity or coords blip, zeroes handle), no scrThread TLS.
    pub fn_blip_destroy_res: u64,
    /// `(*mut ScriptResourceBlip)`: `CScriptResource_Blip::~CScriptResource_Blip` (unlinks entity weak-ref), no scrThread TLS.
    pub fn_blip_dtor_res: u64,
    /// `(u32 blip_handle) -> u64`: resolves `CBlip*` from `g_BlipManager` (0 if absent), no scrThread TLS.
    pub fn_blip_lookup_handle: u64,
    /// `(u32 blip_handle, *const Vec4A pos) -> u8`: impl of `MAP::SET_BLIP_COORDS` (0x044C28C0).
    pub fn_set_blip_coords: u64,
    /// `(u32 blip_handle, u32 sprite_hash, u8 flag)`: impl of `MAP::SET_BLIP_SPRITE` (0x044C29C0).
    pub fn_set_blip_sprite: u64,
    /// `(u32 blip_handle, f32 scale) -> u8`: impl of `HUD::SET_BLIP_SCALE` (0x044BCE30).
    pub fn_set_blip_scale: u64,
    /// `(*mut [u64; 4] out, *const i8 cstr, u8 keep_copy) -> *mut [u64; 4]`: text ctor used by `MAP::_BLIP_SET_TEXT` (0x044BC6E0 -> 0x044F85E0).
    pub fn_blip_text_ctor: u64,
    /// `(u64 cblip_ptr, *const [u64; 4] text)`: sets display text on `CBlip*` (called by `MAP::_BLIP_SET_TEXT`).
    pub fn_blip_set_text_direct: u64,
    /// `(*mut [u64; 4] text)`: destroys temporary text buffer after `fn_blip_set_text_direct`.
    pub fn_blip_text_dtor: u64,
    /// `(u32 blip_handle, u32 text_hash)`: impl of `MAP::_BLIP_SET_TEXT_BY_HASH` (0x044BC690).
    pub fn_blip_set_text_by_hash: u64,
    // Co-op car radio sync (docs/research/radio/NOTES.md; zero scrThread TLS).
    /// Global: `audRadioAudioEntity*` singleton pointer (`0x0AB5CDF8`).
    pub g_radio_audio_entity: u64,
    /// `(CVehicle*) -> u8`: true when the vehicle has an active radio player.
    pub fn_veh_has_radio_player: u64,
    /// `(CVehicle*) -> u64`: non-creating read of vehicle's `'RADIO'` emitter (`+0x70`).
    pub fn_veh_get_emitter_const: u64,
    /// `(CVehicle*) -> u64`: resolves or creates vehicle's `'RADIO'` emitter (`+0x70`).
    pub fn_veh_get_emitter_mut: u64,
    /// `(u64 radio_mgr, u32 station_hash) -> u64`: resolves `audRadioStation*` by hash.
    pub fn_radio_mgr_find_station_by_hash: u64,
    /// `(*mut u8 out_0x40) -> *mut u8`: initializes a `0x40`-byte `RadioOverride`.
    pub fn_radio_override_ctor: u64,
    /// `(u64 emitter, *const u8 ov_0x40) -> u8`: atomically applies station + on/off override.
    pub fn_radio_emitter_push_override: u64,
    /// `(u64 station) -> u64`: returns playing/prepared music `audRadioTrack*`, else 0.
    pub fn_station_get_current_track: u64,
    /// `(u64 track) -> f64`: current playback position in seconds.
    pub fn_track_get_current_time: u64,
    /// `(u64 track) -> f64`: track duration in seconds.
    pub fn_track_get_duration: u64,
    /// `(u16 station_id) -> *const f64`: station's `f64` clock in seconds.
    pub fn_station_clock_lookup: u64,
    /// `(u64 station, f64 target_s) -> u8`: seeks current track forward or backward when unfrozen.
    pub fn_station_skip_current_track_to_time: u64,
    /// `(u64 station, u32 list_hash, *const u32 sound_hash) -> u64`: resolves `audSound*` (`0x0F`).
    pub fn_station_find_sound: u64,
    /// `(u64 station)`: stops all queued tracks under `station+0x158` mutex.
    pub fn_station_clear_queue: u64,
    /// `(u64 station, *const u8 req_0x50) -> u64`: enqueues track under `station+0x158` mutex.
    pub fn_station_enqueue_track: u64,
    /// `(*mut u8 out_0x50) -> *mut u8`: initializes `0x50`-byte `RadioTrackRequest` (`[+0x08]=1`).
    pub fn_track_req_ctor: u64,
    /// `(u32 hash, *mut u32 out_slot, i32 type_id) -> u64`: audio metadata lookup fallback.
    pub fn_audio_meta_lookup_slot: u64,
    /// `(*mut VehicleCreateRequest /*0xC0 align 16*/, *const VehicleCreateCallbacks /*0x60*/, *mut u32 out_status) -> u32`:
    /// async scrThread-free vehicle creation (`0x04ABE250`), sets `POPTYPE_MISSION = 7` and owner `6` from birth.
    pub fn_submit_vehicle_create: u64,
    /// `(u32 blip_handle, u64 weak_ref, u8 enable, u32 color_hash) -> u8`: scrThread-free inner of
    /// `MAP::_BLIP_OVERRIDE_COLOUR` (`0x044BC410 -> 0x044F8A80 -> 0x029E9CB0`).
    pub fn_blip_override_colour_inner: u64,
    /// `(*mut ScriptHandle out_group, u64 ped_ptr)`: inner of `PED::GET_PED_GROUP_INDEX` (`0x04BCC890 -> 0x05E8F3B0`).
    pub fn_get_ped_group_index: u64,
    /// `(*const ScriptHandle) -> u64`: resolves 16-byte `ScriptHandle` to `CEntity*` (`0x007BA630`, no scrThread TLS).
    pub fn_entity_from_script_handle: u64,
    /// `TASK::TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` (`0x044E65E0`, cmd `0x54`; arg9 `rel_ent` must be non-null 16B-aligned zero handle).
    pub fn_task_go_to_coord_while_aiming_h: u64,
    /// `WEAPON::_SET_PED_INFINITE_AMMO_CLIP` (`0x04AA0800`): `(&ScriptHandle, u8 enable)`.
    pub fn_set_ped_infinite_ammo_clip_h: u64,
    /// `MISC::SHOOT_SINGLE_BULLET_BETWEEN_COORDS` (`0x03EB4010`; GTA VI ABI: `speed: f32` BEFORE `is_invisible: u8`).
    pub fn_shoot_single_bullet_between_coords_h: u64,
    /// `WEAPON::GET_CURRENT_PED_WEAPON_ENTITY_INDEX` (`0x0213CE40`): `(*mut ScriptHandle out, CPed*, i32 attach_point)`.
    pub fn_get_current_ped_weapon_entity_index: u64,
    /// `WEAPON::GET_PED_AMMO_BY_TYPE` (`0x05E8BEC0`): `(&ScriptHandle, u32 ammo_type) -> i32`.
    pub fn_get_ped_ammo_by_type_h: u64,
    /// `WEAPON::GET_PED_AMMO_TYPE_FROM_WEAPON` (`0x05A8C8D0`): `(&ScriptHandle, u32 weapon_hash) -> u32`.
    pub fn_get_ped_ammo_type_from_weapon_h: u64,
    /// `TASK::TASK_JUMP` (`0x044E3330`, cmd `0x70`): `(&ScriptHandle)`.
    pub fn_task_jump_h: u64,
    /// `TASK::TASK_CLIMB` (`0x044EB1D0`, cmd `0x13`): `(&ScriptHandle)`.
    pub fn_task_climb_h: u64,
    /// `PED::IS_PED_CLIMBING` (`0x02144F70`): `(CPed*) -> u8`.
    pub fn_ped_is_climbing: u64,
    /// `PED::IS_PED_VAULTING` (`0x00FC4250`): `(CPed*) -> u8`.
    pub fn_ped_is_vaulting: u64,
    /// `PED::IS_PED_FALLING` (`0x02144E40`): `(CPed*) -> u8`.
    pub fn_ped_is_falling: u64,
    /// Dynamic MetaVehicle mod category label -> hash pairs loaded from `veh_mod_categories`.
    pub veh_mod_categories: Vec<(String, u32)>,
    // Optional built-in cheat vehicle hashes loaded from `rvas.json`
    pub builtin_vehicles: Vec<CheatVehicleEntry>,
    /// Generic `key -> u64` RVA map parsed from `rvas.json` for `RvaTable::lookup_by_name`.
    pub raw_rvas: std::collections::HashMap<String, u64>,
}

impl RvaTable {
    pub fn load(stuff_dir: &Path) -> Self {
        let _ = crate::names::reload(stuff_dir);
        let mut candidates: Vec<std::path::PathBuf> = vec![stuff_dir.join("rvas.json")];
        if let Some(parent) = stuff_dir.parent() {
            candidates.push(parent.join("rvas.json"));
            candidates.push(parent.join("config").join("rvas.json"));
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(exe_dir) = exe.parent()
        {
            candidates.push(crate::config::stuff_dir_in(exe_dir).join("rvas.json"));
            candidates.push(exe_dir.join("config").join("rvas.json"));
            candidates.push(exe_dir.join("rvas.json"));
        }
        let mut best_empty: Option<(std::path::PathBuf, String)> = None;
        let mut chosen: Option<(std::path::PathBuf, String)> = None;
        for cand in candidates {
            if let Ok(text) = std::fs::read_to_string(&cand) {
                if parse_json_hex(&text, "main_tick_callsite").unwrap_or(0) != 0 {
                    chosen = Some((cand, text));
                    break;
                } else if best_empty.is_none() {
                    best_empty = Some((cand, text));
                }
            }
        }
        let Some((path, text)) = chosen.or(best_empty) else {
            return Self::default();
        };
        let mut t = Self {
            loaded: true,
            source_label: path
                .file_name()
                .map_or_else(|| "rvas.json".into(), |f| f.to_string_lossy().into_owned()),
            raw_rvas: parse_all_json_hex_pairs(&text),
            ..Self::default()
        };
        t.local_player_ped = parse_json_hex(&text, "local_player_ped").unwrap_or(0);
        t.current_vehicle = parse_json_hex(&text, "current_vehicle").unwrap_or(0);
        t.cam_mat_base = parse_json_hex(&text, "cam_mat_base").unwrap_or(0);
        t.ped_pool = parse_json_hex(&text, "ped_pool").unwrap_or(0);
        t.vehicle_pool = parse_json_hex(&text, "vehicle_pool").unwrap_or(0);
        t.object_pool = parse_json_hex(&text, "object_pool").unwrap_or(0);
        t.net_player_pool = parse_json_hex(&text, "net_player_pool").unwrap_or(0);
        t.weather_struct = parse_json_hex(&text, "weather_struct").unwrap_or(0);
        t.world_gravity_scale = parse_json_hex(&text, "world_gravity_scale").unwrap_or(0);
        t.clock_datetime = parse_json_hex(&text, "clock_datetime").unwrap_or(0);
        t.clock_pause_flag = parse_json_hex(&text, "clock_pause_flag").unwrap_or(0);
        t.clock_ms_per_minute = parse_json_hex(&text, "clock_ms_per_minute").unwrap_or(0);
        t.cheat_vehicle_handle = parse_json_hex(&text, "cheat_vehicle_handle").unwrap_or(0);
        t.cheat_flags_base = parse_json_hex(&text, "cheat_flags_base").unwrap_or(0);

        t.model_info_bitset = parse_json_hex(&text, "model_info_bitset").unwrap_or(0);
        t.model_info_array = parse_json_hex(&text, "model_info_array").unwrap_or(0);
        t.model_info_stride = parse_json_hex(&text, "model_info_stride").unwrap_or(0);
        t.model_info_buckets = parse_json_hex(&text, "model_info_buckets").unwrap_or(0);
        t.model_info_bucket_count = parse_json_hex(&text, "model_info_bucket_count").unwrap_or(0);
        t.ped_density_mult_1 = parse_json_hex(&text, "ped_density_mult_1").unwrap_or(0);
        t.ped_density_mult_2 = parse_json_hex(&text, "ped_density_mult_2").unwrap_or(0);
        t.ped_density_mult_3 = parse_json_hex(&text, "ped_density_mult_3").unwrap_or(0);
        t.ped_density_mult_4 = parse_json_hex(&text, "ped_density_mult_4").unwrap_or(0);
        t.ped_density_mult_5 = parse_json_hex(&text, "ped_density_mult_5").unwrap_or(0);
        t.ped_density_mult_6 = parse_json_hex(&text, "ped_density_mult_6").unwrap_or(0);
        t.veh_density_mult_1 = parse_json_hex(&text, "veh_density_mult_1").unwrap_or(0);
        t.veh_density_mult_2 = parse_json_hex(&text, "veh_density_mult_2").unwrap_or(0);
        t.body_morph_table = parse_json_hex(&text, "body_morph_table").unwrap_or(0);
        t.body_morph_count = parse_json_hex(&text, "body_morph_count").unwrap_or(0);
        t.body_morph_axis_ids = parse_json_hex(&text, "body_morph_axis_ids").unwrap_or(0);
        t.expr_slot_idx_global = parse_json_hex(&text, "expr_slot_idx_global").unwrap_or(0);

        t.waypoint_active = parse_json_hex(&text, "waypoint_active").unwrap_or(0);
        t.waypoint_pos = parse_json_hex(&text, "waypoint_pos").unwrap_or(0);
        t.gps_waypoint_active = parse_json_hex(&text, "gps_waypoint_active").unwrap_or(0);
        t.gps_waypoint_pos = parse_json_hex(&text, "gps_waypoint_pos").unwrap_or(0);
        t.item_info_table = parse_json_hex(&text, "item_info_table").unwrap_or(0);
        t.weapon_info_table = parse_json_hex(&text, "weapon_info_table").unwrap_or(0);
        t.item_info_base = parse_json_hex(&text, "item_info_base").unwrap_or(0);
        t.inv_item_db = parse_json_hex(&text, "inv_item_db").unwrap_or(0);
        t.inv_catalog_db = parse_json_hex(&text, "inv_catalog_db").unwrap_or(0);
        t.loadout_table_ptr = parse_json_hex(&text, "loadout_table_ptr").unwrap_or(0);
        t.loadout_table_count = parse_json_hex(&text, "loadout_table_count").unwrap_or(0);
        t.inv_add_item_req_vtable = parse_json_hex(&text, "inv_add_item_req_vtable").unwrap_or(0);
        t.add_item_reason = parse_json_hex(&text, "add_item_reason").unwrap_or(0) as u32;
        t.give_loadout_reason = parse_json_hex(&text, "give_loadout_reason").unwrap_or(0) as u32;
        t.weapon_add_reason = parse_json_hex(&text, "weapon_add_reason").unwrap_or(0) as u32;
        t.default_slot_hash = parse_json_hex(&text, "default_slot_hash").unwrap_or(0) as u32;
        t.weapon_category_hash = parse_json_hex(&text, "weapon_category_hash").unwrap_or(0) as u32;
        t.weapon_category_hash2 = parse_json_hex(&text, "weapon_category_hash2").unwrap_or(0) as u32;
        t.currency_cash_hash = parse_json_hex(&text, "currency_cash_hash").unwrap_or(0) as u32;
        t.cash_wallet_slot = parse_json_hex(&text, "cash_wallet_slot").unwrap_or(0) as u32;
        t.cash_bank_slot = parse_json_hex(&text, "cash_bank_slot").unwrap_or(0) as u32;
        t.cash_pocket_slot = parse_json_hex(&text, "cash_pocket_slot").unwrap_or(0) as u32;
        t.inv_system_mgr = parse_json_hex(&text, "inv_system_mgr").unwrap_or(0);
        t.remove_weapon_reason = parse_json_hex(&text, "remove_weapon_reason").unwrap_or(0) as u32;
        t.wep_degradation_comp_hash =
            parse_json_hex(&text, "wep_degradation_comp_hash").unwrap_or(0) as u32;
        t.wep_flashlight_comp_hash =
            parse_json_hex(&text, "wep_flashlight_comp_hash").unwrap_or(0) as u32;
        t.wep_comp_pool = parse_json_hex(&text, "wep_comp_pool").unwrap_or(0);
        t.wep_deg_vtable = parse_json_hex(&text, "wep_deg_vtable").unwrap_or(0);
        t.rel_group_player = parse_json_hex(&text, "rel_group_player").unwrap_or(0) as u32;
        t.rel_group_companion = parse_json_hex(&text, "rel_group_companion").unwrap_or(0) as u32;
        t.rel_group_hates_player =
            parse_json_hex(&text, "rel_group_hates_player").unwrap_or(0) as u32;
        t.rel_group_cop = parse_json_hex(&text, "rel_group_cop").unwrap_or(0) as u32;
        t.max_wanted_level = parse_json_hex(&text, "max_wanted_level").unwrap_or(0);
        t.cam_fov_deg = parse_json_hex(&text, "cam_fov_deg").unwrap_or(0);
        t.cam_director_ptr = parse_json_hex(&text, "cam_director_ptr").unwrap_or(0);
        t.cam_manager_ptr = parse_json_hex(&text, "cam_manager_ptr").unwrap_or(0);
        t.cam_render_frames = parse_json_hex(&text, "cam_render_frames").unwrap_or(0);
        t.nightvision_fx_flag = parse_json_hex(&text, "nightvision_fx_flag").unwrap_or(0);
        t.weapon_comp_info_table = parse_json_hex(&text, "weapon_comp_info_table").unwrap_or(0);
        t.meta_ped_outfit_store = parse_json_hex(&text, "meta_ped_outfit_store").unwrap_or(0);

        t.entity_draw_handler = parse_json_hex(&text, "entity_draw_handler").unwrap_or(0x28);
        t.entity_type = parse_json_hex(&text, "entity_type").unwrap_or(0x30);
        t.entity_ph_inst = parse_json_hex(&text, "entity_ph_inst").unwrap_or(0x38);
        t.ped_right_vec = parse_json_hex(&text, "ped_right_vec").unwrap_or(0x40);
        t.ped_forward_vec = parse_json_hex(&text, "ped_forward_vec").unwrap_or(0x50);
        t.ped_up_vec = parse_json_hex(&text, "ped_up_vec").unwrap_or(0x60);
        t.ped_pos_packed = parse_json_hex(&text, "ped_pos_packed").unwrap_or(0x70);
        t.ped_entity_id = parse_json_hex(&text, "ped_entity_id").unwrap_or(0x9c);
        t.pool_storage = parse_json_hex(&text, "pool_storage").unwrap_or(0x00);
        t.pool_elem_size = parse_json_hex(&text, "pool_elem_size").unwrap_or(0x08);
        t.pool_max_count = parse_json_hex(&text, "pool_max_count").unwrap_or(0x0c);
        t.pool_active_count = parse_json_hex(&text, "pool_active_count").unwrap_or(0x10);
        t.pool_flags = parse_json_hex(&text, "pool_flags").unwrap_or(0x28);
        t.clock_hour = parse_json_hex(&text, "clock_hour").unwrap_or(0x10);
        t.clock_minute = parse_json_hex(&text, "clock_minute").unwrap_or(0x14);
        t.clock_second = parse_json_hex(&text, "clock_second").unwrap_or(0x18);
        t.weather_prev_type = parse_json_hex(&text, "weather_prev_type").unwrap_or(0x310);
        t.weather_next_type = parse_json_hex(&text, "weather_next_type").unwrap_or(0x314);
        t.weather_interp = parse_json_hex(&text, "weather_interp").unwrap_or(0x318);
        t.weather_force_lock = parse_json_hex(&text, "weather_force_lock").unwrap_or(0x350);
        t.weather_types_ptr_off = parse_json_hex(&text, "weather_types_ptr_off").unwrap_or(0x38);
        t.wanted_level_off = parse_json_hex(&text, "wanted_level_off").unwrap_or(0x5f2c);
        t.veh_shader_rgb = parse_json_hex(&text, "veh_shader_rgb").unwrap_or(0x154);
        t.veh_mod_comp_off = parse_json_hex(&text, "veh_mod_comp_off").unwrap_or(0xcc8);
        t.player_info_reset_flags = parse_json_hex(&text, "player_info_reset_flags").unwrap_or(0x14);
        t.model_info_type_byte = parse_json_hex(&text, "model_info_type_byte").unwrap_or(0x99);
        t.model_info_veh_type = parse_json_hex(&text, "model_info_veh_type").unwrap_or(0x1dc);

        t.ped_config_flags_base = parse_json_hex(&text, "ped_config_flags_base").unwrap_or(0x10);
        t.ped_config_flags_override =
            parse_json_hex(&text, "ped_config_flags_override").unwrap_or(0x9c);
        t.ped_damage_mult_off = parse_json_hex(&text, "ped_damage_mult_off").unwrap_or(0xcb8);
        t.ped_veh_damage_mult_off =
            parse_json_hex(&text, "ped_veh_damage_mult_off").unwrap_or(0xcb4);
        t.wep_mgr_active_slot = parse_json_hex(&text, "wep_mgr_active_slot").unwrap_or(0x1410);
        t.wep_mgr_array = parse_json_hex(&text, "wep_mgr_array").unwrap_or(0x1488);
        t.wep_mgr_count = parse_json_hex(&text, "wep_mgr_count").unwrap_or(0x1490);
        t.wep_max_clip = parse_json_hex(&text, "wep_max_clip").unwrap_or(0x11a0);
        t.item_info_hash = parse_json_hex(&text, "item_info_hash").unwrap_or(0x20);
        t.item_info_wep_ptr = parse_json_hex(&text, "item_info_wep_ptr").unwrap_or(0x28);

        t.main_tick_callsite = parse_json_hex(&text, "main_tick_callsite").unwrap_or(0);
        t.main_tick_orig_target = parse_json_hex(&text, "main_tick_orig_target").unwrap_or(0);
        t.cam_update_callsite = parse_json_hex(&text, "cam_update_callsite").unwrap_or(0);
        t.cam_update_orig_target = parse_json_hex(&text, "cam_update_orig_target").unwrap_or(0);
        t.skin_mtx_callsite = parse_json_hex(&text, "skin_mtx_callsite").unwrap_or(0);
        t.skin_mtx_orig_target = parse_json_hex(&text, "skin_mtx_orig_target").unwrap_or(0);
        t.skin_mtx_lod_callsite_1 = parse_json_hex(&text, "skin_mtx_lod_callsite_1").unwrap_or(0);
        t.skin_mtx_lod_callsite_2 = parse_json_hex(&text, "skin_mtx_lod_callsite_2").unwrap_or(0);
        t.skin_mtx_lod_orig_target =
            parse_json_hex(&text, "skin_mtx_lod_orig_target").unwrap_or(0);
        t.skin_mtx_mp_callsite_1 = parse_json_hex(&text, "skin_mtx_mp_callsite_1").unwrap_or(0);
        t.skin_mtx_mp_callsite_2 = parse_json_hex(&text, "skin_mtx_mp_callsite_2").unwrap_or(0);
        t.skin_mtx_mp_callsite_3 = parse_json_hex(&text, "skin_mtx_mp_callsite_3").unwrap_or(0);
        t.skin_mtx_mp_callsite_4 = parse_json_hex(&text, "skin_mtx_mp_callsite_4").unwrap_or(0);
        t.skin_mtx_mp_callsite_5 = parse_json_hex(&text, "skin_mtx_mp_callsite_5").unwrap_or(0);
        t.skin_mtx_mp_orig_target = parse_json_hex(&text, "skin_mtx_mp_orig_target").unwrap_or(0);
        t.skin_mtx_ped_callsite = parse_json_hex(&text, "skin_mtx_ped_callsite").unwrap_or(0);
        t.skin_mtx_ped_orig_target =
            parse_json_hex(&text, "skin_mtx_ped_orig_target").unwrap_or(0);

        t.fn_get_model_id_from_hash64 =
            parse_json_hex(&text, "get_model_id_from_hash64").unwrap_or(0);
        t.fn_spawn_cheat_vehicle = parse_json_hex(&text, "spawn_cheat_vehicle").unwrap_or(0);
        t.fn_replenish_and_repair = parse_json_hex(&text, "cheat_replenish_and_repair").unwrap_or(0);
        t.fn_ped_replenish_silent = parse_json_hex(&text, "ped_replenish_silent").unwrap_or(0);
        t.fn_ped_replenish_armor = parse_json_hex(&text, "ped_replenish_armor").unwrap_or(0);
        t.fn_vehicle_repair_silent = parse_json_hex(&text, "vehicle_repair_silent").unwrap_or(0);
        t.fn_set_entity_damage_proof = parse_json_hex(&text, "set_entity_damage_proof").unwrap_or(0);
        t.fn_get_damage_proof_comp = parse_json_hex(&text, "get_damage_proof_comp").unwrap_or(0);
        t.fn_get_or_create_damage_proof_comp =
            parse_json_hex(&text, "get_or_create_damage_proof_comp").unwrap_or(0);
        t.fn_set_damage_proof_comp_flag =
            parse_json_hex(&text, "set_damage_proof_comp_flag").unwrap_or(0);
        t.fn_get_player_info = parse_json_hex(&text, "get_player_info").unwrap_or(0);
        t.fn_phys_freeze = parse_json_hex(&text, "phys_freeze").unwrap_or(0);
        t.fn_phys_unfreeze = parse_json_hex(&text, "phys_unfreeze").unwrap_or(0);
        t.fn_get_phys_sync_comp = parse_json_hex(&text, "get_phys_sync_comp").unwrap_or(0);
        t.fn_commit_phys_sync = parse_json_hex(&text, "commit_phys_sync").unwrap_or(0);
        t.fn_ped_teleport = parse_json_hex(&text, "ped_teleport").unwrap_or(0);
        t.fn_set_entity_velocity = parse_json_hex(&text, "set_entity_velocity").unwrap_or(0);
        t.fn_get_ped_ragdoll_comp = parse_json_hex(&text, "get_ped_ragdoll_comp").unwrap_or(0);
        t.fn_get_veh_shader_effect = parse_json_hex(&text, "get_veh_shader_effect").unwrap_or(0);
        t.fn_get_wanted_comp_ex = parse_json_hex(&text, "get_wanted_comp_ex").unwrap_or(0);
        t.fn_get_ped_net_player = parse_json_hex(&text, "get_ped_net_player").unwrap_or(0);
        t.fn_get_entity_from_handle = parse_json_hex(&text, "get_entity_from_handle").unwrap_or(0);
        t.fn_commit_veh_color = parse_json_hex(&text, "commit_veh_color").unwrap_or(0);
        t.fn_cheat_wanted_up = parse_json_hex(&text, "cheat_wanted_up").unwrap_or(0);
        t.fn_cheat_wanted_down = parse_json_hex(&text, "cheat_wanted_down").unwrap_or(0);
        t.fn_cheat_cycle_weather = parse_json_hex(&text, "cheat_cycle_weather").unwrap_or(0);
        t.fn_force_weather = parse_json_hex(&text, "force_weather").unwrap_or(0);
        t.fn_weather_set_lock = parse_json_hex(&text, "weather_set_lock").unwrap_or(0);
        t.fn_weather_clear_scripted = parse_json_hex(&text, "weather_clear_scripted").unwrap_or(0);
        t.fn_weather_set_persist = parse_json_hex(&text, "weather_set_persist").unwrap_or(0);
        t.fn_weather_clear_persist = parse_json_hex(&text, "weather_clear_persist").unwrap_or(0);
        t.fn_weather_restore_cycle = parse_json_hex(&text, "weather_restore_cycle").unwrap_or(0);
        t.fn_set_wanted_level = parse_json_hex(&text, "set_wanted_level").unwrap_or(0);
        t.fn_clock_set_time = parse_json_hex(&text, "clock_set_time").unwrap_or(0);
        t.fn_clock_set_ms_per_minute =
            parse_json_hex(&text, "clock_set_ms_per_minute").unwrap_or(0);

        t.fn_set_entity_alpha = parse_json_hex(&text, "set_entity_alpha").unwrap_or(0);
        t.fn_reset_entity_alpha = parse_json_hex(&text, "reset_entity_alpha").unwrap_or(0);
        t.fn_get_ped_config_flags_comp =
            parse_json_hex(&text, "get_ped_config_flags_comp").unwrap_or(0);
        t.fn_get_ped_damage_comp = parse_json_hex(&text, "get_ped_damage_comp").unwrap_or(0);
        t.fn_get_net_player = parse_json_hex(&text, "get_net_player").unwrap_or(0);
        // Renamed keys (docs/research/police Q3): the new name wins, the old one still loads.
        t.fn_set_wanted_alert_suppression_blocked = parse_json_hex_alias(&text, "set_wanted_alert_suppression_blocked", "set_police_ignore_player");
        t.fn_set_dispatch_cops_for_player = parse_json_hex_alias(&text, "set_dispatch_cops_for_player", "set_everyone_ignore_player");
        t.fn_create_object = parse_json_hex(&text, "create_object").unwrap_or(0);
        t.fn_object_params_init = parse_json_hex(&text, "object_params_init").unwrap_or(0);
        t.fn_create_object_direct = parse_json_hex(&text, "create_object_direct").unwrap_or(0);
        t.fn_destroy_entity = parse_json_hex(&text, "destroy_entity").unwrap_or(0);
        t.fn_request_model_by_id = parse_json_hex(&text, "request_model_by_id").unwrap_or(0);
        t.fn_has_model_loaded = parse_json_hex(&text, "has_model_loaded").unwrap_or(0);
        t.fn_release_model_request = parse_json_hex(&text, "release_model_request").unwrap_or(0);
        t.fn_add_explosion = parse_json_hex(&text, "add_explosion").unwrap_or(0);
        t.fn_expl_substruct_ctor = parse_json_hex(&text, "expl_substruct_ctor").unwrap_or(0);
        t.fn_get_weapon_info = parse_json_hex(&text, "get_weapon_info").unwrap_or(0);
        t.fn_get_ped_inventory = parse_json_hex(&text, "get_ped_inventory").unwrap_or(0);
        t.fn_get_ped_inv_alt = parse_json_hex(&text, "get_ped_inv_alt").unwrap_or(0);
        t.fn_get_ped_ammo_comp = parse_json_hex(&text, "get_ped_ammo_comp").unwrap_or(0);
        t.fn_get_ped_weapon_mgr = parse_json_hex(&text, "get_ped_weapon_mgr").unwrap_or(0);
        t.fn_get_current_weapon = parse_json_hex(&text, "get_current_weapon").unwrap_or(0);
        t.fn_resolve_wep_from_slot = parse_json_hex(&text, "resolve_wep_from_slot").unwrap_or(0);
        t.fn_resolve_slot_weapon_obj =
            parse_json_hex(&text, "resolve_slot_weapon_obj").unwrap_or(0);
        t.fn_get_weapon_ammo_info = parse_json_hex(&text, "get_weapon_ammo_info").unwrap_or(0);
        t.fn_get_weapon_obj_comp = parse_json_hex(&text, "get_weapon_obj_comp").unwrap_or(0);
        t.fn_get_ped_held_weapon_obj = parse_json_hex(&text, "get_ped_held_weapon_obj").unwrap_or(0);
        t.fn_give_weapon_to_ped = parse_json_hex(&text, "give_weapon_to_ped").unwrap_or(0);
        t.fn_give_weapon_inner = parse_json_hex(&text, "give_weapon_inner").unwrap_or(0);
        t.fn_inv_create_batch_tx = parse_json_hex(&text, "inv_create_batch_tx").unwrap_or(0);
        t.fn_loadout_weapon_add_to_tx =
            parse_json_hex(&text, "loadout_weapon_add_to_tx").unwrap_or(0);
        t.fn_inv_submit_batch_tx = parse_json_hex(&text, "inv_submit_batch_tx").unwrap_or(0);
        t.fn_inv_add_weapon = parse_json_hex(&text, "inv_add_weapon").unwrap_or(0);
        t.fn_inv_add_weapon_ammo = parse_json_hex(&text, "inv_add_weapon_ammo").unwrap_or(0);
        t.fn_inv_add_item_direct_slot =
            parse_json_hex(&text, "inv_add_item_direct_slot").unwrap_or(0);
        t.fn_get_text_by_hash = parse_json_hex(&text, "get_text_by_hash").unwrap_or(0);
        t.fn_inv_add_item_by_hash = parse_json_hex(&text, "inv_add_item_by_hash").unwrap_or(0);
        t.fn_inv_add_item_direct = parse_json_hex(&text, "inv_add_item_direct").unwrap_or(0);
        t.fn_has_ped_got_weapon = parse_json_hex(&text, "has_ped_got_weapon").unwrap_or(0);
        t.fn_equip_ped_weapon = parse_json_hex(&text, "equip_ped_weapon").unwrap_or(0);
        t.fn_set_weapon_infinite_ammo =
            parse_json_hex(&text, "set_weapon_infinite_ammo").unwrap_or(0);
        t.fn_set_ped_inf_ammo = parse_json_hex(&text, "set_ped_inf_ammo").unwrap_or(0);
        t.fn_set_ped_inf_clip = parse_json_hex(&text, "set_ped_inf_clip").unwrap_or(0);
        t.fn_set_ammo_in_clip = parse_json_hex(&text, "set_ammo_in_clip").unwrap_or(0);
        t.fn_refill_weapon_clip = parse_json_hex(&text, "refill_weapon_clip").unwrap_or(0);

        t.fn_set_world_gravity = parse_json_hex(&text, "set_world_gravity").unwrap_or(0);
        t.fn_remove_all_ped_weapons = parse_json_hex(&text, "remove_all_ped_weapons").unwrap_or(0);
        t.fn_inv_remove_category = parse_json_hex(&text, "inv_remove_category").unwrap_or(0);
        t.fn_get_ped_seat_warp_comp = parse_json_hex(&text, "get_ped_seat_warp_comp").unwrap_or(0);
        t.fn_warp_ped_into_vehicle = parse_json_hex(&text, "warp_ped_into_vehicle").unwrap_or(0);
        t.fn_veh_door_open = parse_json_hex(&text, "veh_door_open").unwrap_or(0);
        t.fn_veh_door_shut = parse_json_hex(&text, "veh_door_shut").unwrap_or(0);
        t.fn_veh_door_break = parse_json_hex(&text, "veh_door_break").unwrap_or(0);
        t.fn_get_veh_dirt_comp = parse_json_hex(&text, "get_veh_dirt_comp").unwrap_or(0);
        t.fn_set_veh_dirt_level = parse_json_hex(&text, "set_veh_dirt_level").unwrap_or(0);
        t.fn_get_veh_variation_comp = parse_json_hex(&text, "get_veh_variation_comp").unwrap_or(0);
        t.fn_veh_set_mod_kit = parse_json_hex(&text, "veh_set_mod_kit").unwrap_or(0);
        t.fn_veh_apply_variation = parse_json_hex(&text, "veh_apply_variation").unwrap_or(0);
        t.fn_veh_set_neon_flags = parse_json_hex(&text, "veh_set_neon_flags").unwrap_or(0);
        t.fn_get_veh_engine_comp = parse_json_hex(&text, "get_veh_engine_comp").unwrap_or(0);
        t.fn_inv_get_currency_balance =
            parse_json_hex(&text, "inv_get_currency_balance").unwrap_or(0);
        t.fn_get_weapon_component = parse_json_hex(&text, "get_weapon_component").unwrap_or(0);
        t.fn_set_weapon_comp_flag = parse_json_hex(&text, "set_weapon_comp_flag").unwrap_or(0);
        t.fn_wep_get_owner_ped = parse_json_hex(&text, "wep_get_owner_ped").unwrap_or(0);
        t.fn_ped_params_ctor = parse_json_hex(&text, "ped_params_ctor").unwrap_or(0);
        t.fn_create_ped_direct = parse_json_hex(&text, "create_ped_direct").unwrap_or(0);
        t.fn_set_ped_random_variation =
            parse_json_hex(&text, "set_ped_random_variation").unwrap_or(0);
        t.fn_add_ped_to_world = parse_json_hex(&text, "add_ped_to_world").unwrap_or(0);

        t.fn_get_ped_metabolism_comp =
            parse_json_hex(&text, "get_ped_metabolism_comp").unwrap_or(0);
        t.fn_get_ped_stamina_comp = parse_json_hex(&text, "get_ped_stamina_comp").unwrap_or(0);
        t.fn_ped_replenish_stamina = parse_json_hex(&text, "ped_replenish_stamina").unwrap_or(0);
        t.fn_get_ped_cores_comp = parse_json_hex(&text, "get_ped_cores_comp").unwrap_or(0);
        t.fn_replenish_core_full = parse_json_hex(&text, "replenish_core_full").unwrap_or(0);
        t.fn_ped_replenish_special_cores =
            parse_json_hex(&text, "ped_replenish_special_cores").unwrap_or(0);
        t.fn_get_ped_special_comp = parse_json_hex(&text, "get_ped_special_comp").unwrap_or(0);
        t.fn_ped_refill_special_bar = parse_json_hex(&text, "ped_refill_special_bar").unwrap_or(0);
        t.fn_ped_clean_damage = parse_json_hex(&text, "ped_clean_damage").unwrap_or(0);
        t.fn_clear_bounty_global = parse_json_hex(&text, "clear_bounty_global").unwrap_or(0);
        t.fn_get_veh_fuel_comp = parse_json_hex(&text, "get_veh_fuel_comp").unwrap_or(0);
        t.fn_veh_refill_fuel_tank = parse_json_hex(&text, "veh_refill_fuel_tank").unwrap_or(0);
        t.fn_veh_set_all_fuel_tanks = parse_json_hex(&text, "veh_set_all_fuel_tanks").unwrap_or(0);
        t.fn_veh_set_lights_ex = parse_json_hex(&text, "veh_set_lights_ex").unwrap_or(0);
        t.fn_veh_set_siren = parse_json_hex(&text, "veh_set_siren").unwrap_or(0);
        t.fn_veh_set_light_mult = parse_json_hex(&text, "veh_set_light_mult").unwrap_or(0);
        t.fn_veh_set_light_mode = parse_json_hex(&text, "veh_set_light_mode").unwrap_or(0);
        t.fn_get_veh_extra_comp = parse_json_hex(&text, "get_veh_extra_comp").unwrap_or(0);
        t.fn_inv_remove_weapon_item = parse_json_hex(&text, "inv_remove_weapon_item").unwrap_or(0);
        t.fn_inv_remove_item_by_guid =
            parse_json_hex(&text, "inv_remove_item_by_guid").unwrap_or(0);
        t.fn_set_weapon_ammo_type_idx =
            parse_json_hex(&text, "set_weapon_ammo_type_idx").unwrap_or(0);

        t.fn_get_script_handle_for_entity =
            parse_json_hex(&text, "get_script_handle_for_entity").unwrap_or(0);
        t.fn_get_ped_task_comp = parse_json_hex(&text, "get_ped_task_comp").unwrap_or(0);
        t.fn_clear_ped_tasks = parse_json_hex(&text, "clear_ped_tasks").unwrap_or(0);
        t.fn_task_combat_ped = parse_json_hex(&text, "task_combat_ped").unwrap_or(0);
        t.fn_task_follow_to_offset = parse_json_hex(&text, "task_follow_to_offset").unwrap_or(0);
        t.fn_task_hands_up = parse_json_hex(&text, "task_hands_up").unwrap_or(0);
        t.fn_task_guard_pos = parse_json_hex(&text, "task_guard_pos").unwrap_or(0);
        t.fn_set_ped_rel_group_hash = parse_json_hex(&text, "set_ped_rel_group_hash").unwrap_or(0);
        t.fn_set_ped_rel_group_default =
            parse_json_hex(&text, "set_ped_rel_group_default").unwrap_or(0);
        t.fn_add_ped_to_player_group =
            parse_json_hex(&text, "add_ped_to_player_group").unwrap_or(0);
        t.fn_get_veh_wheel_comp = parse_json_hex(&text, "get_veh_wheel_comp").unwrap_or(0);
        t.fn_veh_set_tyres_can_burst =
            parse_json_hex(&text, "veh_set_tyres_can_burst").unwrap_or(0);
        t.fn_veh_set_reduce_grip = parse_json_hex(&text, "veh_set_reduce_grip").unwrap_or(0);
        t.fn_veh_set_grip_mult = parse_json_hex(&text, "veh_set_grip_mult").unwrap_or(0);

        t.fn_task_vehicle_chase = parse_json_hex(&text, "task_vehicle_chase").unwrap_or(0);
        t.fn_task_vehicle_drive_wander =
            parse_json_hex(&text, "task_vehicle_drive_wander").unwrap_or(0);
        t.fn_task_vehicle_drive_to_coord =
            parse_json_hex(&text, "task_vehicle_drive_to_coord").unwrap_or(0);
        t.fn_task_use_nearest_scenario_to_pos =
            parse_json_hex(&text, "task_use_nearest_scenario_to_pos").unwrap_or(0);
        t.fn_veh_set_shader_wetness = parse_json_hex(&text, "veh_set_shader_wetness").unwrap_or(0);
        t.fn_veh_set_livery_byte = parse_json_hex(&text, "veh_set_livery_byte").unwrap_or(0);
        t.fn_veh_get_livery_byte = parse_json_hex(&text, "veh_get_livery_byte").unwrap_or(0);
        t.fn_veh_set_toggle_mod_bit = parse_json_hex(&text, "veh_set_toggle_mod_bit").unwrap_or(0);
        t.fn_veh_set_fuel_rate = parse_json_hex(&text, "veh_set_fuel_rate").unwrap_or(0);

        t.fn_veh_set_neon_channels = parse_json_hex(&text, "veh_set_neon_channels").unwrap_or(0);
        t.fn_veh_set_primary_rgb_native =
            parse_json_hex(&text, "veh_set_primary_rgb_native").unwrap_or(0);
        t.fn_veh_clear_toggle_mod_bit =
            parse_json_hex(&text, "veh_clear_toggle_mod_bit").unwrap_or(0);
        t.fn_veh_clear_extra_bit2 = parse_json_hex(&text, "veh_clear_extra_bit2").unwrap_or(0);
        t.fn_veh_set_mod_kit_handle = parse_json_hex(&text, "veh_set_mod_kit_handle").unwrap_or(0);
        t.fn_veh_set_gravity_enabled =
            parse_json_hex(&text, "veh_set_gravity_enabled").unwrap_or(0);
        t.fn_veh_set_gravity_float = parse_json_hex(&text, "veh_set_gravity_float").unwrap_or(0);
        t.fn_veh_set_engine_bit_224 = parse_json_hex(&text, "veh_set_engine_bit_224").unwrap_or(0);
        t.fn_veh_set_engine_bit_228 = parse_json_hex(&text, "veh_set_engine_bit_228").unwrap_or(0);
        t.fn_veh_set_engine_bit_220 = parse_json_hex(&text, "veh_set_engine_bit_220").unwrap_or(0);
        t.fn_veh_set_lock_flag = parse_json_hex(&text, "veh_set_lock_flag").unwrap_or(0);
        t.fn_veh_lock_comp = parse_json_hex(&text, "veh_lock_comp_fn").unwrap_or(0);
        t.fn_veh_set_door_control = parse_json_hex(&text, "veh_set_door_control").unwrap_or(0);
        t.fn_veh_set_shader_tint_param =
            parse_json_hex(&text, "veh_set_shader_tint_param").unwrap_or(0);
        t.fn_veh_set_smoke_floats = parse_json_hex(&text, "veh_set_smoke_floats").unwrap_or(0);
        t.fn_wep_set_soot = parse_json_hex(&text, "wep_set_soot").unwrap_or(0);
        t.fn_wep_set_dirt = parse_json_hex(&text, "wep_set_dirt").unwrap_or(0);
        t.fn_wep_set_rust = parse_json_hex(&text, "wep_set_rust").unwrap_or(0);
        t.fn_wep_set_never_degrade_native =
            parse_json_hex(&text, "wep_set_never_degrade_native").unwrap_or(0);
        t.fn_weather_set_intensity = parse_json_hex(&text, "weather_set_intensity").unwrap_or(0);
        t.fn_world_set_wind_or_scale =
            parse_json_hex(&text, "world_set_wind_or_scale").unwrap_or(0);
        t.fn_gfx_set_nightvision_fx = parse_json_hex(&text, "gfx_set_nightvision_fx").unwrap_or(0);
        t.fn_gfx_set_thermal_fx = parse_json_hex(&text, "gfx_set_thermal_fx").unwrap_or(0);

        t.fn_set_new_waypoint = parse_json_hex(&text, "set_new_waypoint").unwrap_or(0);
        t.fn_set_waypoint_off = parse_json_hex(&text, "set_waypoint_off").unwrap_or(0);
        t.fn_wep_get_attach_comp = parse_json_hex(&text, "wep_get_attach_comp").unwrap_or(0);
        t.fn_wep_comp_list_add = parse_json_hex(&text, "wep_comp_list_add").unwrap_or(0);
        t.fn_wep_comp_list_remove = parse_json_hex(&text, "wep_comp_list_remove").unwrap_or(0);
        t.fn_wep_comp_apply = parse_json_hex(&text, "wep_comp_apply").unwrap_or(0);
        t.fn_get_ped_metaped_comp = parse_json_hex(&text, "get_ped_metaped_comp").unwrap_or(0);
        t.fn_lookup_metaped_outfit = parse_json_hex(&text, "lookup_metaped_outfit").unwrap_or(0);
        t.fn_pick_random_metaped_outfit =
            parse_json_hex(&text, "pick_random_metaped_outfit").unwrap_or(0);
        t.fn_stream_and_apply_metaped_outfit =
            parse_json_hex(&text, "stream_and_apply_metaped_outfit").unwrap_or(0);
        t.fn_apply_metaped_outfit_direct =
            parse_json_hex(&text, "apply_metaped_outfit_direct").unwrap_or(0);
        t.fn_veh_get_audio_comp = parse_json_hex(&text, "veh_get_audio_comp").unwrap_or(0);
        t.fn_veh_get_audio_comp_alt = parse_json_hex(&text, "veh_get_audio_comp_alt").unwrap_or(0);
        t.fn_veh_set_audio_flag_669 = parse_json_hex(&text, "veh_set_audio_flag_669").unwrap_or(0);
        t.fn_veh_set_audio_mode_630 = parse_json_hex(&text, "veh_set_audio_mode_630").unwrap_or(0);
        t.fn_veh_set_audio_flags_118 =
            parse_json_hex(&text, "veh_set_audio_flags_118").unwrap_or(0);
        t.fn_change_player_ped = parse_json_hex(&text, "change_player_ped").unwrap_or(0);
        t.fn_ped_set_mission_owner = parse_json_hex(&text, "ped_set_mission_owner").unwrap_or(0);
        t.fn_ped_refresh_post_swap = parse_json_hex(&text, "ped_refresh_post_swap").unwrap_or(0);
        t.fn_post_swap_flag = parse_json_hex(&text, "post_swap_flag").unwrap_or(0);
        t.fn_get_post_swap_mgr = parse_json_hex(&text, "get_post_swap_mgr").unwrap_or(0);
        t.fn_post_swap_mgr_commit = parse_json_hex(&text, "post_swap_mgr_commit").unwrap_or(0);
        t.fn_override_lodscale_this_frame =
            parse_json_hex(&text, "override_lodscale_this_frame").unwrap_or(0);
        t.fn_set_ped_metaped_expr = parse_json_hex(&text, "set_ped_metaped_expr").unwrap_or(0);
        t.fn_apply_ped_metaped_exprs =
            parse_json_hex(&text, "apply_ped_metaped_exprs").unwrap_or(0);
        t.fn_ped_set_scale_metab = parse_json_hex(&text, "ped_set_scale_metab").unwrap_or(0);
        t.fn_get_ped_expr_slot = parse_json_hex(&text, "get_ped_expr_slot").unwrap_or(0);
        t.fn_get_ped_anim_owner = parse_json_hex(&text, "get_ped_anim_owner").unwrap_or(0);
        t.fn_skel_bone_id_to_idx = parse_json_hex(&text, "skel_bone_id_to_idx").unwrap_or(0);
        t.fn_get_world_height_at_xy = parse_json_hex(&text, "get_world_height_at_xy").unwrap_or(0);

        // Schema v14 globals & functions
        t.waypoint_pin_active = parse_json_hex(&text, "waypoint_pin_active").unwrap_or(0);
        t.waypoint_pin_pos = parse_json_hex(&text, "waypoint_pin_pos").unwrap_or(0);
        t.waypoint_blip_ptr = parse_json_hex(&text, "waypoint_blip_ptr").unwrap_or(0);
        t.gps_route_slot0 = parse_json_hex(&text, "gps_route_slot0").unwrap_or(0);
        t.gps_route_slot1 = parse_json_hex(&text, "gps_route_slot1").unwrap_or(0);
        t.blip_pool = parse_json_hex(&text, "blip_pool").unwrap_or(0);
        t.player_interaction_mgr = parse_json_hex(&text, "player_interaction_mgr").unwrap_or(0);
        t.nm_relax_task_hash = parse_json_hex(&text, "nm_relax_task_hash").unwrap_or(0) as u32;
        t.strip_base_outfit_hash =
            parse_json_hex(&text, "strip_base_outfit_hash").unwrap_or(0) as u32;
        t.strip_underwear_outfit_hash =
            parse_json_hex(&text, "strip_underwear_outfit_hash").unwrap_or(0) as u32;
        t.default_outfit_hash = parse_json_hex(&text, "default_outfit_hash").unwrap_or(0) as u32;
        t.hands_up_clip_dict_hash =
            parse_json_hex(&text, "hands_up_clip_dict_hash").unwrap_or(0) as u32;
        t.fn_get_ped_metaped_data = parse_json_hex(&text, "get_ped_metaped_data").unwrap_or(0);
        t.fn_is_base_body_cat = parse_json_hex(&text, "is_base_body_cat").unwrap_or(0);
        t.fn_metaped_remove_categories =
            parse_json_hex(&text, "metaped_remove_categories").unwrap_or(0);
        t.fn_set_ped_stance = parse_json_hex(&text, "set_ped_stance").unwrap_or(0);
        t.fn_give_ped_nm_message = parse_json_hex(&text, "give_ped_nm_message").unwrap_or(0);
        t.fn_set_ped_can_ragdoll = parse_json_hex(&text, "set_ped_can_ragdoll").unwrap_or(0);
        t.fn_set_enable_handcuffs = parse_json_hex(&text, "set_enable_handcuffs").unwrap_or(0);
        t.fn_set_enable_bound_ankles =
            parse_json_hex(&text, "set_enable_bound_ankles").unwrap_or(0);
        t.fn_task_cower = parse_json_hex(&text, "task_cower").unwrap_or(0);
        t.fn_get_protag_mgr = parse_json_hex(&text, "get_protag_mgr").unwrap_or(0);
        t.fn_activate_protag_interactions =
            parse_json_hex(&text, "activate_protag_interactions").unwrap_or(0);
        t.fn_refresh_protag_interactions =
            parse_json_hex(&text, "refresh_protag_interactions").unwrap_or(0);
        t.fn_set_ped_into_vehicle_direct =
            parse_json_hex(&text, "set_ped_into_vehicle_direct").unwrap_or(0);
        t.fn_ped_detach_from_vehicle =
            parse_json_hex(&text, "ped_detach_from_vehicle").unwrap_or(0);
        t.fn_get_veh_seat_mgr = parse_json_hex(&text, "get_veh_seat_mgr").unwrap_or(0);
        t.fn_request_clip_dict_by_hash =
            parse_json_hex(&text, "request_clip_dict_by_hash").unwrap_or(0);
        t.fn_is_clip_dict_loaded = parse_json_hex(&text, "is_clip_dict_loaded").unwrap_or(0);
        t.fn_release_clip_dict_by_hash =
            parse_json_hex(&text, "release_clip_dict_by_hash").unwrap_or(0);
        t.water_manager = parse_json_hex(&text, "water_manager").unwrap_or(0);
        t.water_height_offset = parse_json_hex(&text, "water_height_offset").unwrap_or(0);
        t.rel_group_zombie = parse_json_hex(&text, "rel_group_zombie").unwrap_or(0) as u32;
        t.zombie_ped_hash_1 = parse_json_hex(&text, "zombie_ped_hash_1").unwrap_or(0);
        t.zombie_ped_hash_2 = parse_json_hex(&text, "zombie_ped_hash_2").unwrap_or(0);
        t.zombie_ped_hash_3 = parse_json_hex(&text, "zombie_ped_hash_3").unwrap_or(0);
        t.fn_set_water_sea_state = parse_json_hex(&text, "set_water_sea_state").unwrap_or(0);
        t.fn_is_player_free_aiming = parse_json_hex(&text, "is_player_free_aiming").unwrap_or(0);
        t.fn_get_entity_player_is_free_aiming_at =
            parse_json_hex(&text, "get_entity_player_is_free_aiming_at").unwrap_or(0);
        t.fn_get_player_target_entity =
            parse_json_hex(&text, "get_player_target_entity").unwrap_or(0);
        t.fn_get_player_comp = parse_json_hex(&text, "get_player_comp").unwrap_or(0);
        t.fn_get_ped_weapons = parse_json_hex(&text, "get_ped_weapons").unwrap_or(0);
        t.fn_activate_physics = parse_json_hex(&text, "activate_physics").unwrap_or(0);
        t.fn_set_ped_combat_attributes =
            parse_json_hex(&text, "set_ped_combat_attributes").unwrap_or(0);
        t.fn_set_ped_combat_movement =
            parse_json_hex(&text, "set_ped_combat_movement").unwrap_or(0);
        t.fn_apply_ped_damage_pack = parse_json_hex(&text, "apply_ped_damage_pack").unwrap_or(0);
        t.fn_vfx_ped_lookup_1 = parse_json_hex(&text, "vfx_ped_lookup_1").unwrap_or(0);
        t.fn_vfx_ped_lookup_2 = parse_json_hex(&text, "vfx_ped_lookup_2").unwrap_or(0);
        t.fn_vfx_ped_damage_events = parse_json_hex(&text, "vfx_ped_damage_events").unwrap_or(0);
        t.protag_model_hash_0 = parse_json_hex(&text, "protag_model_hash_0").unwrap_or(0);
        t.protag_model_hash_1 = parse_json_hex(&text, "protag_model_hash_1").unwrap_or(0);
        t.metaped_default_var_hash =
            parse_json_hex(&text, "metaped_default_var_hash").unwrap_or(0) as u32;
        t.hands_up_anim_dict_male =
            parse_json_hex(&text, "hands_up_anim_dict_male").unwrap_or(0) as u32;
        t.hands_up_anim_dict_female =
            parse_json_hex(&text, "hands_up_anim_dict_female").unwrap_or(0) as u32;
        t.hands_up_anim_clip = parse_json_hex(&text, "hands_up_anim_clip").unwrap_or(0) as u32;
        t.fn_get_player_swap_mgr = parse_json_hex(&text, "get_player_swap_mgr").unwrap_or(0);
        t.fn_change_player_ped_mgr = parse_json_hex(&text, "change_player_ped_mgr").unwrap_or(0);
        t.fn_ped_factory_create_ped = parse_json_hex(&text, "ped_factory_create_ped").unwrap_or(0);
        t.fn_get_model_info_by_id = parse_json_hex(&text, "get_model_info_by_id").unwrap_or(0);
        t.fn_is_model_loaded_by_id = parse_json_hex(&text, "is_model_loaded_by_id").unwrap_or(0);
        t.fn_get_metaped_type = parse_json_hex(&text, "get_metaped_type").unwrap_or(0);
        t.fn_check_ped_has_metaped = parse_json_hex(&text, "check_ped_has_metaped").unwrap_or(0);
        t.fn_metaped_lookup_item = parse_json_hex(&text, "metaped_lookup_item").unwrap_or(0);
        t.fn_metaped_validate_item_var =
            parse_json_hex(&text, "metaped_validate_item_var").unwrap_or(0);
        t.fn_build_metaped_item_handle_12b =
            parse_json_hex(&text, "build_metaped_item_handle_12b").unwrap_or(0);
        t.fn_metaped_set_handle_lod_mask =
            parse_json_hex(&text, "metaped_set_handle_lod_mask").unwrap_or(0);
        t.fn_request_metaped_handle_stream =
            parse_json_hex(&text, "request_metaped_handle_stream").unwrap_or(0);
        t.fn_is_metaped_handle_loaded =
            parse_json_hex(&text, "is_metaped_handle_loaded").unwrap_or(0);
        t.fn_apply_metaped_item_direct =
            parse_json_hex(&text, "apply_metaped_item_direct").unwrap_or(0);
        t.fn_remove_shop_item_by_cat =
            parse_json_hex(&text, "remove_shop_item_by_cat").unwrap_or(0);
        t.fn_task_play_anim = parse_json_hex(&text, "task_play_anim").unwrap_or(0);
        t.fn_clear_ped_secondary_task =
            parse_json_hex(&text, "clear_ped_secondary_task").unwrap_or(0);
        t.fn_clear_ped_tasks_both = parse_json_hex(&text, "clear_ped_tasks_both").unwrap_or(0);
        t.fn_replenish_ped_health = parse_json_hex(&text, "replenish_ped_health").unwrap_or(0);
        t.g_stats_interface = parse_json_hex(&text, "g_stats_interface").unwrap_or(0);
        t.veh_class_byte = parse_json_hex(&text, "veh_class_byte").unwrap_or(0);
        t.fn_stat_id_is_valid = parse_json_hex(&text, "stat_id_is_valid").unwrap_or(0);
        t.fn_stat_id_is_set = parse_json_hex(&text, "stat_id_is_set").unwrap_or(0);
        t.fn_stat_id_get_int = parse_json_hex(&text, "stat_id_get_int").unwrap_or(0);
        t.fn_stat_id_get_float = parse_json_hex(&text, "stat_id_get_float").unwrap_or(0);
        t.fn_stat_id_get_bool = parse_json_hex(&text, "stat_id_get_bool").unwrap_or(0);
        t.fn_stat_id_set_int = parse_json_hex(&text, "stat_id_set_int").unwrap_or(0);
        t.fn_stat_id_set_float = parse_json_hex(&text, "stat_id_set_float").unwrap_or(0);
        t.fn_stat_id_set_bool = parse_json_hex(&text, "stat_id_set_bool").unwrap_or(0);
        t.fn_stat_id_inc_int = parse_json_hex(&text, "stat_id_inc_int").unwrap_or(0);
        t.fn_stat_id_inc_float = parse_json_hex(&text, "stat_id_inc_float").unwrap_or(0);
        t.fn_stat_id_set_u32_ext = parse_json_hex(&text, "stat_id_set_u32_ext").unwrap_or(0);
        t.fn_set_ped_height_cm = parse_json_hex(&text, "set_ped_height_cm").unwrap_or(0);
        t.fn_ped_set_metab_3a4 = parse_json_hex(&text, "ped_set_metab_3a4").unwrap_or(0);
        t.fn_get_veh_variation_comp_fast =
            parse_json_hex(&text, "get_veh_variation_comp_fast").unwrap_or(0);
        t.fn_veh_set_extra_bit1 = parse_json_hex(&text, "veh_set_extra_bit1").unwrap_or(0);
        t.fn_is_ped_dead = parse_json_hex(&text, "is_ped_dead").unwrap_or(0);
        t.g_veh_shop_item_store = parse_json_hex(&text, "g_veh_shop_item_store").unwrap_or(0);
        t.veh_paint_cat_primary =
            parse_json_hex(&text, "veh_paint_cat_primary").unwrap_or(0) as u32;
        t.veh_paint_cat_secondary =
            parse_json_hex(&text, "veh_paint_cat_secondary").unwrap_or(0) as u32;
        t.veh_paint_cat_tertiary =
            parse_json_hex(&text, "veh_paint_cat_tertiary").unwrap_or(0) as u32;
        t.veh_paint_cat_trim = parse_json_hex(&text, "veh_paint_cat_trim").unwrap_or(0) as u32;
        t.fn_veh_add_mod_item_native =
            parse_json_hex(&text, "veh_add_mod_item_native").unwrap_or(0);
        t.fn_veh_remove_mod_item_native =
            parse_json_hex(&text, "veh_remove_mod_item_native").unwrap_or(0);
        t.fn_get_veh_mod_comp = parse_json_hex(&text, "get_veh_mod_comp").unwrap_or(0);
        t.fn_veh_apply_preset_native = parse_json_hex(&text, "veh_apply_preset_native").unwrap_or(0);
        // Offsets: a missing key, or the template's "0x0", keeps the verified 1.0.2.1 value.
        let off = |key: &str, default: u64| parse_json_hex(&text, key).filter(|&v| v != 0).unwrap_or(default);
        t.veh_mod_comp_kit_hash_off = off("veh_mod_comp_kit_hash_off", 0x2E0);
        t.veh_mod_comp_preset_off = off("veh_mod_comp_preset_off", 0x2E4);
        t.veh_mod_comp_installed_count_off = off("veh_mod_comp_installed_count_off", 0x304);
        t.veh_mod_comp_installed_arr_off = off("veh_mod_comp_installed_arr_off", 0x308);
        t.veh_mod_item_hash_off = off("veh_mod_item_hash_off", 0x20);
        t.veh_mod_item_def_off = off("veh_mod_item_def_off", 0x10);
        t.veh_mod_def_slot_off = off("veh_mod_def_slot_off", 0x0C);
        t.fn_veh_get_paint_item_rgb_native =
            parse_json_hex(&text, "veh_get_paint_item_rgb_native").unwrap_or(0);
        t.fn_veh_get_items_for_category =
            parse_json_hex(&text, "veh_get_items_for_category").unwrap_or(0);
        t.fn_veh_get_available_categories =
            parse_json_hex(&text, "veh_get_available_categories").unwrap_or(0);
        t.fn_game_heap_free = parse_json_hex(&text, "game_heap_free").unwrap_or(0);
        t.fn_veh_set_color_combo = parse_json_hex(&text, "veh_set_color_combo").unwrap_or(0);
        t.fn_veh_get_color_combo_count =
            parse_json_hex(&text, "veh_get_color_combo_count").unwrap_or(0);
        t.g_script_store_mod_id = parse_json_hex(&text, "g_script_store_mod_id").unwrap_or(0);
        t.g_script_store_slots = parse_json_hex(&text, "g_script_store_slots").unwrap_or(0);
        t.g_script_store_slot_stride =
            parse_json_hex(&text, "g_script_store_slot_stride").unwrap_or(0);
        t.g_script_store_alloc_bitset =
            parse_json_hex(&text, "g_script_store_alloc_bitset").unwrap_or(0);
        t.g_script_store_entries = parse_json_hex(&text, "g_script_store_entries").unwrap_or(0);
        t.g_script_store_entry_count =
            parse_json_hex(&text, "g_script_store_entry_count").unwrap_or(0);
        t.g_script_store_buckets = parse_json_hex(&text, "g_script_store_buckets").unwrap_or(0);
        t.g_script_store_bucket_count =
            parse_json_hex(&text, "g_script_store_bucket_count").unwrap_or(0);
        t.g_scr_threads = parse_json_hex(&text, "g_scr_threads").unwrap_or(0);
        t.g_mission_mgr = parse_json_hex(&text, "g_mission_mgr").unwrap_or(0);
        t.g_ui_script_event_mgr = parse_json_hex(&text, "g_ui_script_event_mgr").unwrap_or(0);
        t.ui_event_channel_progress =
            parse_json_hex(&text, "ui_event_channel_progress").unwrap_or(0) as u32;
        t.ui_event_type_item_select =
            parse_json_hex(&text, "ui_event_type_item_select").unwrap_or(0) as u32;
        t.script_hash_main = parse_json_hex(&text, "script_hash_main").unwrap_or(0) as u32;
        t.veh_model_info_flags0 = parse_json_hex(&text, "veh_model_info_flags0").unwrap_or(0);
        t.veh_model_info_flags3 = parse_json_hex(&text, "veh_model_info_flags3").unwrap_or(0);
        t.veh_model_info_flags4 = parse_json_hex(&text, "veh_model_info_flags4").unwrap_or(0);
        t.veh_siren_flags = parse_json_hex(&text, "veh_siren_flags").unwrap_or(0);
        t.scr_thread_program_ptr = parse_json_hex(&text, "scr_thread_program_ptr").unwrap_or(0);
        t.scr_thread_script_hash = parse_json_hex(&text, "scr_thread_script_hash").unwrap_or(0);
        t.scr_thread_state = parse_json_hex(&text, "scr_thread_state").unwrap_or(0);
        t.scr_thread_id = parse_json_hex(&text, "scr_thread_id").unwrap_or(0);
        t.scr_prog_ep_count = parse_json_hex(&text, "scr_prog_ep_count").unwrap_or(0);
        t.scr_prog_ep_array = parse_json_hex(&text, "scr_prog_ep_array").unwrap_or(0);
        t.fn_str_request_set = parse_json_hex(&text, "str_request_set").unwrap_or(0);
        t.fn_str_request_release = parse_json_hex(&text, "str_request_release").unwrap_or(0);
        t.fn_stream_has_object_loaded =
            parse_json_hex(&text, "stream_has_object_loaded").unwrap_or(0);
        t.fn_start_script_by_hash = parse_json_hex(&text, "start_script_by_hash").unwrap_or(0);
        t.fn_scr_gc_scope_enter = parse_json_hex(&text, "scr_gc_scope_enter").unwrap_or(0);
        t.fn_scr_gc_scope_exit = parse_json_hex(&text, "scr_gc_scope_exit").unwrap_or(0);
        t.fn_terminate_script_thread =
            parse_json_hex(&text, "terminate_script_thread").unwrap_or(0);
        t.fn_get_active_mission_hash =
            parse_json_hex(&text, "get_active_mission_hash").unwrap_or(0);
        t.fn_dispatch_ui_script_event =
            parse_json_hex(&text, "dispatch_ui_script_event").unwrap_or(0);
        // Schema v19 (Wave 6)
        t.g_disable_veh_keyless = parse_json_hex(&text, "g_disable_veh_keyless").unwrap_or(0);
        t.g_rel_temp_mgr = parse_json_hex(&text, "g_rel_temp_mgr").unwrap_or(0);
        t.metaped_expr_ns_prefix =
            parse_json_hex(&text, "metaped_expr_ns_prefix").unwrap_or(0) as u32;
        t.ui_event_channel_pause =
            parse_json_hex(&text, "ui_event_channel_pause").unwrap_or(0) as u32;
        t.ui_event_item_selected =
            parse_json_hex(&text, "ui_event_item_selected").unwrap_or(0) as u32;
        t.ui_event_skip_stage = parse_json_hex(&text, "ui_event_skip_stage").unwrap_or(0) as u32;
        t.ui_event_restart_stage =
            parse_json_hex(&text, "ui_event_restart_stage").unwrap_or(0) as u32;
        t.ui_event_restart_mission =
            parse_json_hex(&text, "ui_event_restart_mission").unwrap_or(0) as u32;
        t.ui_event_quit_mission =
            parse_json_hex(&text, "ui_event_quit_mission").unwrap_or(0) as u32;
        t.rel_temp_char_key_p0 =
            parse_json_hex(&text, "rel_temp_char_key_p0").unwrap_or(0) as u32;
        t.rel_temp_char_key_p1 =
            parse_json_hex(&text, "rel_temp_char_key_p1").unwrap_or(0) as u32;
        t.rel_thresh_t1 = parse_json_hex(&text, "rel_thresh_t1").unwrap_or(0) as u32;
        t.rel_thresh_t2 = parse_json_hex(&text, "rel_thresh_t2").unwrap_or(0) as u32;
        t.rel_thresh_t3 = parse_json_hex(&text, "rel_thresh_t3").unwrap_or(0) as u32;
        t.veh_ign_flags_off = parse_json_hex(&text, "veh_ign_flags_off").unwrap_or(0);
        t.veh_ign_cb_a_off = parse_json_hex(&text, "veh_ign_cb_a_off").unwrap_or(0);
        t.veh_ign_cb_b_off = parse_json_hex(&text, "veh_ign_cb_b_off").unwrap_or(0);
        t.veh_ign_cb_fn_off = parse_json_hex(&text, "veh_ign_cb_fn_off").unwrap_or(0);
        t.veh_seat_mgr_lock_off = parse_json_hex(&text, "veh_seat_mgr_lock_off").unwrap_or(0);
        t.veh_door_lock_flags_off = parse_json_hex(&text, "veh_door_lock_flags_off").unwrap_or(0);
        t.ped_cap_flags_off = parse_json_hex(&text, "ped_cap_flags_off").unwrap_or(0);
        t.rel_score_off = parse_json_hex(&text, "rel_score_off").unwrap_or(0);
        t.rel_frosty_off = parse_json_hex(&text, "rel_frosty_off").unwrap_or(0);
        t.rel_frozen_off = parse_json_hex(&text, "rel_frozen_off").unwrap_or(0);
        t.rel_tier_off = parse_json_hex(&text, "rel_tier_off").unwrap_or(0);
        t.temp_entry_char_key_off = parse_json_hex(&text, "temp_entry_char_key_off").unwrap_or(0);
        t.fn_set_disable_veh_keyless_global =
            parse_json_hex(&text, "set_disable_veh_keyless_global").unwrap_or(0);
        t.fn_get_veh_door_lock_comp = parse_json_hex(&text, "get_veh_door_lock_comp").unwrap_or(0);
        t.fn_get_ped_cap_comp = parse_json_hex(&text, "get_ped_cap_comp").unwrap_or(0);
        t.fn_set_relationship_score = parse_json_hex(&text, "set_relationship_score").unwrap_or(0);
        t.fn_set_relationship_tier = parse_json_hex(&text, "set_relationship_tier").unwrap_or(0);
        t.fn_set_relationship_frosty =
            parse_json_hex(&text, "set_relationship_frosty").unwrap_or(0);
        t.fn_set_relationship_frozen =
            parse_json_hex(&text, "set_relationship_frozen").unwrap_or(0);
        t.fn_get_relationship_tier = parse_json_hex(&text, "get_relationship_tier").unwrap_or(0);
        t.fn_get_relationship_score = parse_json_hex(&text, "get_relationship_score").unwrap_or(0);
        t.fn_set_relationship_max_cap =
            parse_json_hex(&text, "set_relationship_max_cap").unwrap_or(0);
        t.fn_set_relationship_min_floor =
            parse_json_hex(&text, "set_relationship_min_floor").unwrap_or(0);
        t.fn_get_rel_threshold = parse_json_hex(&text, "get_rel_threshold").unwrap_or(0);
        t.fn_get_local_temp_entry = parse_json_hex(&text, "get_local_temp_entry").unwrap_or(0);
        t.fn_find_temp_entry_by_key = parse_json_hex(&text, "find_temp_entry_by_key").unwrap_or(0);
        t.fn_set_temperament_score = parse_json_hex(&text, "set_temperament_score").unwrap_or(0);
        t.fn_set_temperament_lock = parse_json_hex(&text, "set_temperament_lock").unwrap_or(0);
        t.fn_get_temperament_score = parse_json_hex(&text, "get_temperament_score").unwrap_or(0);
        t.fn_get_temperament_tier = parse_json_hex(&text, "get_temperament_tier").unwrap_or(0);
        t.fn_get_temperament_lock = parse_json_hex(&text, "get_temperament_lock").unwrap_or(0);
        t.fn_get_temp_tier_from_score =
            parse_json_hex(&text, "get_temp_tier_from_score").unwrap_or(0);
        t.fn_temp_tier_to_hud = parse_json_hex(&text, "temp_tier_to_hud").unwrap_or(0);
        // Schema v20 (Wave 8)
        t.veh_tracker_cat_hash =
            parse_json_hex(&text, "veh_tracker_cat_hash").unwrap_or(0) as u32;
        t.veh_tracker_flags_off = parse_json_hex(&text, "veh_tracker_flags_off").unwrap_or(0);
        t.veh_tracker_timer_off = parse_json_hex(&text, "veh_tracker_timer_off").unwrap_or(0);
        t.fn_get_veh_mod_by_cat = parse_json_hex(&text, "get_veh_mod_by_cat").unwrap_or(0);
        t.fn_get_veh_tracker_comp = parse_json_hex(&text, "get_veh_tracker_comp").unwrap_or(0);
        t.fn_set_entity_collision = parse_json_hex(&text, "set_entity_collision").unwrap_or(0);
        // Schema v21 (Wave 9 Phase 2 + W10 Entity Attach)
        t.time_scale_max_mode = parse_json_hex(&text, "time_scale_max_mode").unwrap_or(0);
        t.fw_timer_time_scale = parse_json_hex(&text, "fw_timer_time_scale").unwrap_or(0);
        t.metaped_cat_haircolor =
            parse_json_hex(&text, "metaped_cat_haircolor").unwrap_or(0) as u32;
        t.wep_item_info_off = parse_json_hex(&text, "wep_item_info_off").unwrap_or(0);
        t.wep_holder_info_off = parse_json_hex(&text, "wep_holder_info_off").unwrap_or(0);
        t.wep_info_tbs_min_off = parse_json_hex(&text, "wep_info_tbs_min_off").unwrap_or(0);
        t.wep_info_tbs_max_off = parse_json_hex(&text, "wep_info_tbs_max_off").unwrap_or(0);
        t.wep_info_tbs_cache_off = parse_json_hex(&text, "wep_info_tbs_cache_off").unwrap_or(0);
        t.wep_info_spinup_off = parse_json_hex(&text, "wep_info_spinup_off").unwrap_or(0);
        t.mp_item_parent_hash_off = parse_json_hex(&text, "mp_item_parent_hash_off").unwrap_or(0);
        t.mp_item_var_count_off = parse_json_hex(&text, "mp_item_var_count_off").unwrap_or(0);
        t.mp_item_var_ptr_off = parse_json_hex(&text, "mp_item_var_ptr_off").unwrap_or(0);
        t.mp_item_var_stride = parse_json_hex(&text, "mp_item_var_stride").unwrap_or(0);
        t.fn_veh_wash_native = parse_json_hex(&text, "veh_wash_native").unwrap_or(0);
        t.fn_veh_set_headlights_native =
            parse_json_hex(&text, "veh_set_headlights_native").unwrap_or(0);
        t.fn_veh_set_highbeams_native =
            parse_json_hex(&text, "veh_set_highbeams_native").unwrap_or(0);
        t.fn_add_explosion_native = parse_json_hex(&text, "add_explosion_native").unwrap_or(0);
        t.fn_start_script_fire_timed =
            parse_json_hex(&text, "start_script_fire_timed").unwrap_or(0);
        t.fn_stop_entity_fire = parse_json_hex(&text, "stop_entity_fire").unwrap_or(0);
        t.fn_worldprobe_raycast_sync =
            parse_json_hex(&text, "worldprobe_raycast_sync").unwrap_or(0);
        t.fn_wep_refill_instant_native =
            parse_json_hex(&text, "wep_refill_instant_native").unwrap_or(0);
        t.fn_attach_entity_to_entity =
            parse_json_hex(&text, "attach_entity_to_entity").unwrap_or(0);
        t.fn_detach_entity = parse_json_hex(&text, "detach_entity").unwrap_or(0);
        // Schema v22 (Wave 10D TRUE Rainbomizer)
        t.rainbo_veh_callsite_1 = parse_json_hex(&text, "rainbo_veh_callsite_1").unwrap_or(0);
        t.rainbo_veh_callsite_2 = parse_json_hex(&text, "rainbo_veh_callsite_2").unwrap_or(0);
        t.rainbo_veh_callsite_3 = parse_json_hex(&text, "rainbo_veh_callsite_3").unwrap_or(0);
        t.rainbo_veh_callsite_4 = parse_json_hex(&text, "rainbo_veh_callsite_4").unwrap_or(0);
        t.rainbo_veh_orig_target = parse_json_hex(&text, "rainbo_veh_orig_target").unwrap_or(0);
        t.rainbo_ped_street_callsite =
            parse_json_hex(&text, "rainbo_ped_street_callsite").unwrap_or(0);
        t.rainbo_ped_driver_callsite =
            parse_json_hex(&text, "rainbo_ped_driver_callsite").unwrap_or(0);
        t.rainbo_ped_pass_callsite =
            parse_json_hex(&text, "rainbo_ped_pass_callsite").unwrap_or(0);
        t.rainbo_ped_scen_callsite =
            parse_json_hex(&text, "rainbo_ped_scen_callsite").unwrap_or(0);
        t.rainbo_ped_orig_target = parse_json_hex(&text, "rainbo_ped_orig_target").unwrap_or(0);
        t.veh_create_model_id_off = parse_json_hex(&text, "veh_create_model_id_off").unwrap_or(0);
        t.veh_create_pop_type_off = parse_json_hex(&text, "veh_create_pop_type_off").unwrap_or(0);
        // Schema v23 (Wave 10 Community RE upgrades)
        t.map_target_mode = parse_json_hex(&text, "map_target_mode").unwrap_or(0);
        t.map_target_pos = parse_json_hex(&text, "map_target_pos").unwrap_or(0);
        t.map_focus_pos = parse_json_hex(&text, "map_focus_pos").unwrap_or(0);
        t.map_focus_priority = parse_json_hex(&text, "map_focus_priority").unwrap_or(0);
        t.gps_route_slots_base = parse_json_hex(&text, "gps_route_slots_base").unwrap_or(0);
        t.primary_map_blip_ptr = parse_json_hex(&text, "primary_map_blip_ptr").unwrap_or(0);
        t.stat_prefix_protag_a = parse_json_hex(&text, "stat_prefix_protag_a").unwrap_or(0) as u32;
        t.stat_prefix_protag_b = parse_json_hex(&text, "stat_prefix_protag_b").unwrap_or(0) as u32;
        t.stat_base_current_level =
            parse_json_hex(&text, "stat_base_current_level").unwrap_or(0) as u32;
        t.stat_base_attr_points = parse_json_hex(&text, "stat_base_attr_points").unwrap_or(0) as u32;
        t.stat_base_attr_rank = parse_json_hex(&text, "stat_base_attr_rank").unwrap_or(0) as u32;
        t.stat_perm_muscle = parse_json_hex(&text, "stat_perm_muscle").unwrap_or(0) as u32;
        t.stat_perm_body_weight = parse_json_hex(&text, "stat_perm_body_weight").unwrap_or(0) as u32;
        t.stat_perm_cardio = parse_json_hex(&text, "stat_perm_cardio").unwrap_or(0) as u32;
        t.stat_perm_focus = parse_json_hex(&text, "stat_perm_focus").unwrap_or(0) as u32;
        t.stat_perm_health_max = parse_json_hex(&text, "stat_perm_health_max").unwrap_or(0) as u32;
        t.stat_perm_stamina_max = parse_json_hex(&text, "stat_perm_stamina_max").unwrap_or(0) as u32;
        t.stat_perm_focus_max = parse_json_hex(&text, "stat_perm_focus_max").unwrap_or(0) as u32;
        t.stat_perm_special_max = parse_json_hex(&text, "stat_perm_special_max").unwrap_or(0) as u32;
        t.metaped_cat_duffel_bag =
            parse_json_hex(&text, "metaped_cat_duffel_bag").unwrap_or(0) as u32;
        t.item_hash_backpack = parse_json_hex(&text, "item_hash_backpack").unwrap_or(0) as u32;
        t.item_hash_duffel_bag = parse_json_hex(&text, "item_hash_duffel_bag").unwrap_or(0) as u32;
        t.item_hash_stash_bag = parse_json_hex(&text, "item_hash_stash_bag").unwrap_or(0) as u32;
        t.item_hash_explosives_bag =
            parse_json_hex(&text, "item_hash_explosives_bag").unwrap_or(0) as u32;
        t.item_hash_tote_bag = parse_json_hex(&text, "item_hash_tote_bag").unwrap_or(0) as u32;
        t.item_hash_briefcase = parse_json_hex(&text, "item_hash_briefcase").unwrap_or(0) as u32;
        t.item_hash_cooler = parse_json_hex(&text, "item_hash_cooler").unwrap_or(0) as u32;
        t.item_hash_crate = parse_json_hex(&text, "item_hash_crate").unwrap_or(0) as u32;
        t.item_hash_wallet = parse_json_hex(&text, "item_hash_wallet").unwrap_or(0) as u32;
        t.fow_map_primary = parse_json_hex(&text, "fow_map_primary").unwrap_or(0) as u32;
        t.clipset_protag_a_move = parse_json_hex(&text, "clipset_protag_a_move").unwrap_or(0) as u32;
        t.weapon_unarmed_human = parse_json_hex(&text, "weapon_unarmed_human").unwrap_or(0) as u32;
        t.metaped_var_blacklist = parse_json_hex(&text, "metaped_var_blacklist").unwrap_or(0) as u32;
        t.speech_params_force = parse_json_hex(&text, "speech_params_force").unwrap_or(0) as u32;
        t.speech_params_standard =
            parse_json_hex(&text, "speech_params_standard").unwrap_or(0) as u32;
        t.speech_hash_greet = parse_json_hex(&text, "speech_hash_greet").unwrap_or(0) as u32;
        t.speech_hash_greet_friendly =
            parse_json_hex(&text, "speech_hash_greet_friendly").unwrap_or(0) as u32;
        t.speech_hash_taunt = parse_json_hex(&text, "speech_hash_taunt").unwrap_or(0) as u32;
        t.speech_hash_curse = parse_json_hex(&text, "speech_hash_curse").unwrap_or(0) as u32;
        t.speech_hash_cheer = parse_json_hex(&text, "speech_hash_cheer").unwrap_or(0) as u32;
        t.speech_hash_thanks = parse_json_hex(&text, "speech_hash_thanks").unwrap_or(0) as u32;
        t.speech_hash_shocked = parse_json_hex(&text, "speech_hash_shocked").unwrap_or(0) as u32;
        t.speech_hash_insult = parse_json_hex(&text, "speech_hash_insult").unwrap_or(0) as u32;
        t.speech_hash_bye = parse_json_hex(&text, "speech_hash_bye").unwrap_or(0) as u32;
        t.animal_speech_comp_hash =
            parse_json_hex(&text, "animal_speech_comp_hash").unwrap_or(0) as u32;
        t.animal_vocal_bark = parse_json_hex(&text, "animal_vocal_bark").unwrap_or(0) as u32;
        t.animal_vocal_growl = parse_json_hex(&text, "animal_vocal_growl").unwrap_or(0) as u32;
        t.animal_vocal_roar = parse_json_hex(&text, "animal_vocal_roar").unwrap_or(0) as u32;
        t.animal_vocal_hiss = parse_json_hex(&text, "animal_vocal_hiss").unwrap_or(0) as u32;
        t.animal_vocal_attack = parse_json_hex(&text, "animal_vocal_attack").unwrap_or(0) as u32;
        t.animal_vocal_call = parse_json_hex(&text, "animal_vocal_call").unwrap_or(0) as u32;
        t.animal_vocal_warning = parse_json_hex(&text, "animal_vocal_warning").unwrap_or(0) as u32;
        t.animal_vocal_squawk = parse_json_hex(&text, "animal_vocal_squawk").unwrap_or(0) as u32;
        t.animal_vocal_purr = parse_json_hex(&text, "animal_vocal_purr").unwrap_or(0) as u32;
        t.animal_vocal_scream = parse_json_hex(&text, "animal_vocal_scream").unwrap_or(0) as u32;
        t.animal_vocal_snort = parse_json_hex(&text, "animal_vocal_snort").unwrap_or(0) as u32;
        t.animal_vocal_idle = parse_json_hex(&text, "animal_vocal_idle").unwrap_or(0) as u32;
        t.animal_vocal_pain = parse_json_hex(&text, "animal_vocal_pain").unwrap_or(0) as u32;
        t.fn_get_uiapp_mgr = parse_json_hex(&text, "get_uiapp_mgr").unwrap_or(0);
        t.fn_is_uiapp_running_by_hash =
            parse_json_hex(&text, "is_uiapp_running_by_hash").unwrap_or(0);
        t.fn_close_uiapp_by_hash = parse_json_hex(&text, "close_uiapp_by_hash").unwrap_or(0);
        t.fn_launch_uiapp_with_entry =
            parse_json_hex(&text, "launch_uiapp_with_entry").unwrap_or(0);
        t.fn_launch_uiapp_direct = parse_json_hex(&text, "launch_uiapp_direct").unwrap_or(0);
        t.fn_mission_mgr_clear = parse_json_hex(&text, "mission_mgr_clear").unwrap_or(0);
        t.fn_get_ped_default_unarmed_weapon =
            parse_json_hex(&text, "get_ped_default_unarmed_weapon").unwrap_or(0);
        t.fn_audio_is_ambient_speech_playing =
            parse_json_hex(&text, "audio_is_ambient_speech_playing").unwrap_or(0);
        t.fn_ped_set_metabolism_full =
            parse_json_hex(&text, "ped_set_metabolism_full").unwrap_or(0);
        t.fn_inv_lookup_catalog_item =
            parse_json_hex(&text, "inv_lookup_catalog_item").unwrap_or(0);
        t.fn_set_minimap_fow_enabled =
            parse_json_hex(&text, "set_minimap_fow_enabled").unwrap_or(0);
        t.fn_fow_get_layer_enabled = parse_json_hex(&text, "fow_get_layer_enabled").unwrap_or(0);
        t.fn_reset_minimap_fow = parse_json_hex(&text, "reset_minimap_fow").unwrap_or(0);
        t.fn_get_fow_mgr = parse_json_hex(&text, "get_fow_mgr").unwrap_or(0);
        t.fn_is_ped_protag_male = parse_json_hex(&text, "is_ped_protag_male").unwrap_or(0);
        t.fn_is_ped_protag_female = parse_json_hex(&text, "is_ped_protag_female").unwrap_or(0);
        t.fn_metaped_get_variations = parse_json_hex(&text, "metaped_get_variations").unwrap_or(0);
        t.fn_speech_req_init = parse_json_hex(&text, "speech_req_init").unwrap_or(0);
        t.fn_speech_req_set_params = parse_json_hex(&text, "speech_req_set_params").unwrap_or(0);
        t.fn_speech_play_ped_direct = parse_json_hex(&text, "speech_play_ped_direct").unwrap_or(0);
        t.fn_speech_req_dtor_inner = parse_json_hex(&text, "speech_req_dtor_inner").unwrap_or(0);
        t.fn_speech_req_heap_free = parse_json_hex(&text, "speech_req_heap_free").unwrap_or(0);
        t.fn_get_component_by_hash = parse_json_hex(&text, "get_component_by_hash").unwrap_or(0);
        t.fn_play_animal_vocalization =
            parse_json_hex(&text, "play_animal_vocalization").unwrap_or(0);
        t.fn_play_pain_native = parse_json_hex(&text, "play_pain_native").unwrap_or(0);
        t.fn_get_ped_pain_comp = parse_json_hex(&text, "get_ped_pain_comp").unwrap_or(0);
        t.fn_pain_params_init = parse_json_hex(&text, "pain_params_init").unwrap_or(0);
        t.fn_play_pain_direct = parse_json_hex(&text, "play_pain_direct").unwrap_or(0);
        t.fn_pain_params_free = parse_json_hex(&text, "pain_params_free").unwrap_or(0);
        // Schema v24 (v3.0.1 Gap-Closure)
        t.uiapp_hash_progress = parse_json_hex(&text, "uiapp_hash_progress").unwrap_or(0) as u32;
        t.uiapp_entry_progress_main =
            parse_json_hex(&text, "uiapp_entry_progress_main").unwrap_or(0) as u32;
        t.uiapp_entry_from_pause =
            parse_json_hex(&text, "uiapp_entry_from_pause").unwrap_or(0) as u32;
        t.metaped_cat_backpack = parse_json_hex(&text, "metaped_cat_backpack").unwrap_or(0) as u32;
        t.metaped_bag_backpack_m =
            parse_json_hex(&text, "metaped_bag_backpack_m").unwrap_or(0) as u32;
        t.metaped_bag_backpack_f =
            parse_json_hex(&text, "metaped_bag_backpack_f").unwrap_or(0) as u32;
        t.metaped_bag_duffels = [
            parse_json_hex(&text, "metaped_bag_duffel_0").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_1").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_2").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_3").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_4").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_5").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_6").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_7").unwrap_or(0) as u32,
        ];
        t.map_marker_active_id = parse_json_hex(&text, "map_marker_active_id").unwrap_or(0);
        t.map_marker_pos = parse_json_hex(&text, "map_marker_pos").unwrap_or(0);
        t.map_pin_alt_active = parse_json_hex(&text, "map_pin_alt_active").unwrap_or(0);
        t.map_pin_alt_pos = parse_json_hex(&text, "map_pin_alt_pos").unwrap_or(0);
        t.g_speech_queue_count = parse_json_hex(&text, "g_speech_queue_count").unwrap_or(0);
        t.fow_mgr_hide_flag_off = parse_json_hex(&text, "fow_mgr_hide_flag_off").unwrap_or(0);
        t.fow_mgr_hide_render_off = parse_json_hex(&text, "fow_mgr_hide_render_off").unwrap_or(0);
        t.fow_layer_revealed_all_off =
            parse_json_hex(&text, "fow_layer_revealed_all_off").unwrap_or(0);
        t.motion_active_clipset_off =
            parse_json_hex(&text, "motion_active_clipset_off").unwrap_or(0);
        t.fn_launch_uiapp_by_hash_ret =
            parse_json_hex(&text, "launch_uiapp_by_hash_ret").unwrap_or(0);
        t.fn_fow_is_layer_revealed_all =
            parse_json_hex(&text, "fow_is_layer_revealed_all").unwrap_or(0);
        // Schema v25: 3D Bags CAT + Female Duffels/Totes + Inv GUID Offsets + Real LocoController
        t.metaped_cat_bags_3d = parse_json_hex(&text, "metaped_cat_bags_3d").unwrap_or(0) as u32;
        t.metaped_cat_fannypack =
            parse_json_hex(&text, "metaped_cat_fannypack").unwrap_or(0) as u32;
        t.metaped_bag_duffels_f = [
            parse_json_hex(&text, "metaped_bag_duffel_f_0").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_f_1").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_f_2").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_f_3").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_f_4").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_f_5").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_f_6").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_duffel_f_7").unwrap_or(0) as u32,
        ];
        t.g_loco_manager = parse_json_hex(&text, "g_loco_manager").unwrap_or(0);
        t.loco_motion_type_table_groups =
            parse_json_hex(&text, "loco_motion_type_table_groups").unwrap_or(0);
        t.loco_motion_type_table_ptr =
            parse_json_hex(&text, "loco_motion_type_table_ptr").unwrap_or(0);
        t.loco_mt_stairs = parse_json_hex(&text, "loco_mt_stairs").unwrap_or(0) as u32;
        t.loco_mt_style_a = parse_json_hex(&text, "loco_mt_style_a").unwrap_or(0) as u32;
        t.loco_mt_style_b = parse_json_hex(&text, "loco_mt_style_b").unwrap_or(0) as u32;
        t.loco_mt_style_c = parse_json_hex(&text, "loco_mt_style_c").unwrap_or(0) as u32;
        t.loco_mt_style_d = parse_json_hex(&text, "loco_mt_style_d").unwrap_or(0) as u32;
        t.inv_item_def_off = parse_json_hex(&text, "inv_item_def_off").unwrap_or(0);
        t.inv_def_hash_off = parse_json_hex(&text, "inv_def_hash_off").unwrap_or(0);
        t.loco_ctrl_off = parse_json_hex(&text, "loco_ctrl_off").unwrap_or(0);
        t.loco_arch_hash_off = parse_json_hex(&text, "loco_arch_hash_off").unwrap_or(0);
        t.loco_arch_ptr_off = parse_json_hex(&text, "loco_arch_ptr_off").unwrap_or(0);
        t.fn_get_ped_loco_comp = parse_json_hex(&text, "get_ped_loco_comp").unwrap_or(0);
        t.fn_set_ped_movement_style = parse_json_hex(&text, "set_ped_movement_style").unwrap_or(0);
        t.fn_reset_ped_movement_style =
            parse_json_hex(&text, "reset_ped_movement_style").unwrap_or(0);
        t.fn_get_ped_movement_style = parse_json_hex(&text, "get_ped_movement_style").unwrap_or(0);
        t.fn_loco_has_motion_type = parse_json_hex(&text, "loco_has_motion_type").unwrap_or(0);
        // Schema v26: Direct Melee, Animal Vocal Chain, Pause-Safe Tick + DeepLink, Async Bag GUID
        t.g_is_game_paused = parse_json_hex(&text, "g_is_game_paused").unwrap_or(0);
        t.inv_invalid_tx_id = parse_json_hex(&text, "inv_invalid_tx_id").unwrap_or(0);
        t.uiapp_cat_missions_ch1 =
            parse_json_hex(&text, "uiapp_cat_missions_ch1").unwrap_or(0) as u32;
        t.uiapp_cat_missions_card =
            parse_json_hex(&text, "uiapp_cat_missions_card").unwrap_or(0) as u32;
        t.uiapp_deeplink_flags = parse_json_hex(&text, "uiapp_deeplink_flags").unwrap_or(0) as u32;
        t.ped_vtable_get_speech_off =
            parse_json_hex(&text, "ped_vtable_get_speech_off").unwrap_or(0);
        t.audio_ent_vtable_get_comp_mgr_off =
            parse_json_hex(&text, "audio_ent_vtable_get_comp_mgr_off").unwrap_or(0);
        t.model_info_animal_audio_hash_off =
            parse_json_hex(&text, "model_info_animal_audio_hash_off").unwrap_or(0);
        t.pause_safe_tick_callsite = parse_json_hex(&text, "pause_safe_tick_callsite").unwrap_or(0);
        t.pause_safe_tick_orig_target =
            parse_json_hex(&text, "pause_safe_tick_orig_target").unwrap_or(0);
        t.fn_task_put_ped_into_melee =
            parse_json_hex(&text, "task_put_ped_into_melee").unwrap_or(0);
        t.fn_get_ped_speech_entity_direct =
            parse_json_hex(&text, "get_ped_speech_entity_direct").unwrap_or(0);
        t.fn_get_component_by_hash_alt =
            parse_json_hex(&text, "get_component_by_hash_alt").unwrap_or(0);
        t.fn_get_game_dat_mgr = parse_json_hex(&text, "get_game_dat_mgr").unwrap_or(0);
        t.fn_game_dat_lookup_class = parse_json_hex(&text, "game_dat_lookup_class").unwrap_or(0);
        t.fn_inv_lookup_item_db = parse_json_hex(&text, "inv_lookup_item_db").unwrap_or(0);
        t.fn_is_game_paused = parse_json_hex(&text, "is_game_paused").unwrap_or(0);
        // Schema v27: Dual-Layer 3D Bag Bodies, CHealthComponent, 3-Tier Animal Vocal, 0-Arg Scripts
        t.metaped_cat_back_gear = parse_json_hex(&text, "metaped_cat_back_gear").unwrap_or(0) as u32;
        t.metaped_bag_body_backpack_f =
            parse_json_hex(&text, "metaped_bag_body_backpack_f").unwrap_or(0) as u32;
        t.metaped_bag_body_backpack_f_tank =
            parse_json_hex(&text, "metaped_bag_body_backpack_f_tank").unwrap_or(0) as u32;
        t.metaped_bag_body_backpack_m =
            parse_json_hex(&text, "metaped_bag_body_backpack_m").unwrap_or(0) as u32;
        t.metaped_bag_body_loot = [
            parse_json_hex(&text, "metaped_bag_body_loot_0").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_body_loot_1").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_body_loot_2").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_body_loot_3").unwrap_or(0) as u32,
            parse_json_hex(&text, "metaped_bag_body_loot_4").unwrap_or(0) as u32,
        ];
        t.animal_vocal_ctx_default =
            parse_json_hex(&text, "animal_vocal_ctx_default").unwrap_or(0) as u32;
        t.animal_vocal_engine_call =
            parse_json_hex(&text, "animal_vocal_engine_call").unwrap_or(0) as u32;
        t.script_hash_standalone_0arg =
            parse_json_hex(&text, "script_hash_standalone_0arg").unwrap_or(0) as u32;
        t.script_hash_photomode =
            parse_json_hex(&text, "script_hash_photomode").unwrap_or(0xe1b6_886f) as u32;
        t.health_comp_cur_off = parse_json_hex(&text, "health_comp_cur_off").unwrap_or(0);
        t.health_comp_max_off = parse_json_hex(&text, "health_comp_max_off").unwrap_or(0);
        t.fn_get_ped_health_comp = parse_json_hex(&text, "get_ped_health_comp").unwrap_or(0);
        t.fn_health_comp_set_health = parse_json_hex(&text, "health_comp_set_health").unwrap_or(0);
        t.fn_health_comp_is_dead = parse_json_hex(&text, "health_comp_is_dead").unwrap_or(0);
        t.fn_get_ped_speech_ent_direct =
            parse_json_hex(&text, "get_ped_speech_ent_direct").unwrap_or(0);
        t.fn_speech_play_sound_hash = parse_json_hex(&text, "speech_play_sound_hash").unwrap_or(0);
        // Schema v28: Character Appearance Swap, Full Base-Body Strip, 5-Layer Owned-Car Unlock,
        // Pause-Map POI Star Marker Swiss-Table, and True 6-Star Max Wanted API
        t.metaped_cat_bodyuppers =
            parse_json_hex(&text, "metaped_cat_bodyuppers").unwrap_or(0) as u32;
        t.metaped_body_upper_root_m =
            parse_json_hex(&text, "metaped_body_upper_root_m").unwrap_or(0) as u32;
        t.metaped_body_upper_root_f =
            parse_json_hex(&text, "metaped_body_upper_root_f").unwrap_or(0) as u32;
        t.metaped_body_upper_protag_m =
            parse_json_hex(&text, "metaped_body_upper_protag_m").unwrap_or(0) as u32;
        t.metaped_body_upper_protag_f =
            parse_json_hex(&text, "metaped_body_upper_protag_f").unwrap_or(0) as u32;
        t.metaped_body_lower_root_m =
            parse_json_hex(&text, "metaped_body_lower_root_m").unwrap_or(0) as u32;
        t.metaped_body_lower_root_f =
            parse_json_hex(&text, "metaped_body_lower_root_f").unwrap_or(0) as u32;
        t.metaped_body_lower_bare_m =
            parse_json_hex(&text, "metaped_body_lower_bare_m").unwrap_or(0) as u32;
        t.metaped_body_lower_bare_f =
            parse_json_hex(&text, "metaped_body_lower_bare_f").unwrap_or(0) as u32;
        t.metaped_body_lower_protag_m =
            parse_json_hex(&text, "metaped_body_lower_protag_m").unwrap_or(0) as u32;
        t.metaped_body_lower_protag_f =
            parse_json_hex(&text, "metaped_body_lower_protag_f").unwrap_or(0) as u32;
        t.metaped_body_nipples_f =
            parse_json_hex(&text, "metaped_body_nipples_f").unwrap_or(0) as u32;
        t.metaped_body_nipples_f_base =
            parse_json_hex(&text, "metaped_body_nipples_f_base").unwrap_or(0) as u32;
        t.g_map_marker_mgr = parse_json_hex(&text, "g_map_marker_mgr").unwrap_or(0);
        t.max_wanted_points = parse_json_hex(&text, "max_wanted_points").unwrap_or(0);
        t.wanted_max_points_cap = parse_json_hex(&text, "wanted_max_points_cap").unwrap_or(0);
        t.entity_model_info_off = parse_json_hex(&text, "entity_model_info_off").unwrap_or(0);
        t.model_info_hash64_off = parse_json_hex(&text, "model_info_hash64_off").unwrap_or(0);
        t.outfit_record_lod_off = parse_json_hex(&text, "outfit_record_lod_off").unwrap_or(0);
        t.outfit_record_token_off = parse_json_hex(&text, "outfit_record_token_off").unwrap_or(0);
        t.veh_entry_state_off = parse_json_hex(&text, "veh_entry_state_off").unwrap_or(0);
        t.veh_door_lock_bitset_off =
            parse_json_hex(&text, "veh_door_lock_bitset_off").unwrap_or(0);
        t.veh_door_lock_override_off =
            parse_json_hex(&text, "veh_door_lock_override_off").unwrap_or(0);
        t.veh_door_lock_flags61_off =
            parse_json_hex(&text, "veh_door_lock_flags61_off").unwrap_or(0);
        t.veh_door_lock_flags63_off =
            parse_json_hex(&text, "veh_door_lock_flags63_off").unwrap_or(0);
        t.veh_seat_mgr_flags10_off =
            parse_json_hex(&text, "veh_seat_mgr_flags10_off").unwrap_or(0);
        t.veh_seat_mgr_flags14_off =
            parse_json_hex(&text, "veh_seat_mgr_flags14_off").unwrap_or(0);
        t.veh_seat_mgr_block_entry_off =
            parse_json_hex(&text, "veh_seat_mgr_block_entry_off").unwrap_or(0);
        t.veh_seat_list_off = parse_json_hex(&text, "veh_seat_list_off").unwrap_or(0);
        t.veh_var_comp_flags_off = parse_json_hex(&text, "veh_var_comp_flags_off").unwrap_or(0);
        t.veh_tracker_arr_count_off =
            parse_json_hex(&text, "veh_tracker_arr_count_off").unwrap_or(0);
        t.veh_tracker_arr_ptr_off = parse_json_hex(&text, "veh_tracker_arr_ptr_off").unwrap_or(0);
        t.veh_tracker_entry_stride =
            parse_json_hex(&text, "veh_tracker_entry_stride").unwrap_or(0);
        t.veh_tracker_entry_flags_off =
            parse_json_hex(&text, "veh_tracker_entry_flags_off").unwrap_or(0);
        t.map_marker_groups_count_off =
            parse_json_hex(&text, "map_marker_groups_count_off").unwrap_or(0);
        t.map_marker_groups_ptr_off =
            parse_json_hex(&text, "map_marker_groups_ptr_off").unwrap_or(0);
        t.map_marker_group_stride = parse_json_hex(&text, "map_marker_group_stride").unwrap_or(0);
        t.map_marker_bucket_stride =
            parse_json_hex(&text, "map_marker_bucket_stride").unwrap_or(0);
        t.map_marker_entries_off = parse_json_hex(&text, "map_marker_entries_off").unwrap_or(0);
        t.map_marker_entry_stride = parse_json_hex(&text, "map_marker_entry_stride").unwrap_or(0);
        t.map_marker_count_off = parse_json_hex(&text, "map_marker_count_off").unwrap_or(0);
        t.map_marker_max_entries = parse_json_hex(&text, "map_marker_max_entries").unwrap_or(0);
        t.ped_factory_callsite_1 = parse_json_hex(&text, "ped_factory_callsite_1").unwrap_or(0);
        t.ped_factory_callsite_2 = parse_json_hex(&text, "ped_factory_callsite_2").unwrap_or(0);
        t.ped_factory_orig_target = parse_json_hex(&text, "ped_factory_orig_target").unwrap_or(0);
        t.dress_ped_callsite_1 = parse_json_hex(&text, "dress_ped_callsite_1").unwrap_or(0);
        t.dress_ped_callsite_2 = parse_json_hex(&text, "dress_ped_callsite_2").unwrap_or(0);
        t.dress_ped_callsite_3 = parse_json_hex(&text, "dress_ped_callsite_3").unwrap_or(0);
        t.dress_ped_callsite_4 = parse_json_hex(&text, "dress_ped_callsite_4").unwrap_or(0);
        t.dress_ped_callsite_5 = parse_json_hex(&text, "dress_ped_callsite_5").unwrap_or(0);
        t.dress_ped_callsite_6 = parse_json_hex(&text, "dress_ped_callsite_6").unwrap_or(0);
        t.dress_ped_orig_target = parse_json_hex(&text, "dress_ped_orig_target").unwrap_or(0);
        t.session_reset_callsite_1 =
            parse_json_hex(&text, "session_reset_callsite_1").unwrap_or(0);
        t.session_reset_callsite_2 =
            parse_json_hex(&text, "session_reset_callsite_2").unwrap_or(0);
        t.session_reset_orig_target =
            parse_json_hex(&text, "session_reset_orig_target").unwrap_or(0);
        t.fn_get_model_look_appearance =
            parse_json_hex(&text, "get_model_look_appearance").unwrap_or(0);
        t.fn_is_model_and_look_loaded =
            parse_json_hex(&text, "is_model_and_look_loaded").unwrap_or(0);
        t.fn_request_model_and_look_async =
            parse_json_hex(&text, "request_model_and_look_async").unwrap_or(0);
        t.fn_is_stream_req_loaded = parse_json_hex(&text, "is_stream_req_loaded").unwrap_or(0);
        t.fn_resolve_stream_req_look =
            parse_json_hex(&text, "resolve_stream_req_look").unwrap_or(0);
        t.fn_pin_outfit_record = parse_json_hex(&text, "pin_outfit_record").unwrap_or(0);
        t.fn_stream_req_dtor = parse_json_hex(&text, "stream_req_dtor").unwrap_or(0);
        t.fn_lookup_outfit_record = parse_json_hex(&text, "lookup_outfit_record").unwrap_or(0);
        t.fn_dress_existing_ped = parse_json_hex(&text, "dress_existing_ped").unwrap_or(0);
        t.fn_session_reset = parse_json_hex(&text, "session_reset").unwrap_or(0);
        t.fn_veh_set_doors_locked_direct =
            parse_json_hex(&text, "veh_set_doors_locked_direct").unwrap_or(0);
        t.fn_veh_door_lock_set_state =
            parse_json_hex(&text, "veh_door_lock_set_state").unwrap_or(0);
        t.fn_veh_clear_exclusive_drivers =
            parse_json_hex(&text, "veh_clear_exclusive_drivers").unwrap_or(0);
        t.fn_set_max_wanted_level = parse_json_hex(&text, "set_max_wanted_level").unwrap_or(0);
        // Co-op state sync (stance, ragdoll, swimming, health, shooting, car switches and damage).
        t.fn_ped_ragdoll_state_comp = parse_json_hex(&text, "ped_ragdoll_state_comp").unwrap_or(0);
        t.fn_ped_is_swimming_under_water = parse_json_hex(&text, "ped_is_swimming_under_water").unwrap_or(0);
        t.fn_ped_is_shooting = parse_json_hex(&text, "ped_is_shooting").unwrap_or(0);
        t.fn_ped_is_pressing_horn = parse_json_hex(&text, "ped_is_pressing_horn").unwrap_or(0);
        t.fn_veh_set_engine_on_h = parse_json_hex(&text, "veh_set_engine_on_h").unwrap_or(0);
        t.fn_veh_set_siren_h = parse_json_hex(&text, "veh_set_siren_h").unwrap_or(0);
        t.fn_veh_play_horn_for_duration_h = parse_json_hex(&text, "veh_play_horn_for_duration_h").unwrap_or(0);
        t.fn_veh_stop_horn_h = parse_json_hex(&text, "veh_stop_horn_h").unwrap_or(0);
        t.fn_veh_steer_comp = parse_json_hex(&text, "veh_steer_comp").unwrap_or(0);
        t.fn_veh_get_steering_from_comp = parse_json_hex(&text, "veh_get_steering_from_comp").unwrap_or(0);
        t.fn_veh_set_steer_bias_h = parse_json_hex(&text, "veh_set_steer_bias_h").unwrap_or(0);
        t.fn_veh_get_engine_health_h = parse_json_hex(&text, "veh_get_engine_health_h").unwrap_or(0);
        t.fn_veh_get_body_health_h = parse_json_hex(&text, "veh_get_body_health_h").unwrap_or(0);
        t.fn_veh_get_petrol_tank_health_h = parse_json_hex(&text, "veh_get_petrol_tank_health_h").unwrap_or(0);
        t.fn_veh_set_engine_health_h = parse_json_hex(&text, "veh_set_engine_health_h").unwrap_or(0);
        t.fn_veh_set_body_health_h = parse_json_hex(&text, "veh_set_body_health_h").unwrap_or(0);
        t.fn_veh_set_petrol_tank_health_h = parse_json_hex(&text, "veh_set_petrol_tank_health_h").unwrap_or(0);
        // Car copies driven by their driver's controls (docs/research/carinput): each missing key
        // turns off only its own part; without a writer copies are moved by velocity as before.
        t.fn_veh_ci_store = parse_json_hex(&text, "veh_ci_store").unwrap_or(0);
        t.fn_veh_ci_store_comp = parse_json_hex(&text, "veh_ci_store_comp").unwrap_or(0);
        t.fn_veh_ci_fetch = parse_json_hex(&text, "veh_ci_fetch").unwrap_or(0);
        t.fn_veh_ci_def_of = parse_json_hex(&text, "veh_ci_def_of").unwrap_or(0);
        t.fn_veh_get_throttle_from_comp = parse_json_hex(&text, "veh_get_throttle_from_comp").unwrap_or(0);
        t.fn_veh_get_brake_from_comp = parse_json_hex(&text, "veh_get_brake_from_comp").unwrap_or(0);
        t.fn_veh_get_handbrake_from_comp = parse_json_hex(&text, "veh_get_handbrake_from_comp").unwrap_or(0);
        t.fn_veh_set_ci_float_h = parse_json_hex(&text, "veh_set_ci_float_h").unwrap_or(0);
        t.fn_veh_set_ci_enabled_h = parse_json_hex(&text, "veh_set_ci_enabled_h").unwrap_or(0);
        t.fn_veh_tryget_ci_value_h = parse_json_hex(&text, "veh_tryget_ci_value_h").unwrap_or(0);
        t.fn_veh_set_brake_h = parse_json_hex(&text, "veh_set_brake_h").unwrap_or(0);
        t.fn_veh_set_handbrake_h = parse_json_hex(&text, "veh_set_handbrake_h").unwrap_or(0);
        t.fn_veh_keep_engine_on_abandoned_h = parse_json_hex(&text, "veh_keep_engine_on_abandoned_h").unwrap_or(0);
        t.fn_veh_set_driving_inputs = parse_json_hex(&text, "veh_set_driving_inputs").unwrap_or(0);
        // Police in co-op (docs/research/police): each missing key turns off only its own part.
        t.fn_set_police_ignore_player_h = parse_json_hex(&text, "set_police_ignore_player_h").unwrap_or(0);
        t.fn_set_everyone_ignore_player_h = parse_json_hex(&text, "set_everyone_ignore_player_h").unwrap_or(0);
        t.fn_veh_set_emergency_siren_state_h = parse_json_hex(&text, "veh_set_emergency_siren_state_h").unwrap_or(0);
        t.fn_veh_set_siren_no_driver_h = parse_json_hex(&text, "veh_set_siren_no_driver_h").unwrap_or(0);
        t.fn_veh_is_law_enforcement_h = parse_json_hex(&text, "veh_is_law_enforcement_h").unwrap_or(0);
        t.fn_ped_is_cop_h = parse_json_hex(&text, "ped_is_cop_h").unwrap_or(0);
        t.dispatch_unit_table = parse_json_hex(&text, "dispatch_unit_table").unwrap_or(0);
        t.dispatch_unit_count = parse_json_hex(&text, "dispatch_unit_count").unwrap_or(0);
        t.dispatch_rec_ped_off = parse_json_hex(&text, "dispatch_rec_ped_off").unwrap_or(0);
        t.dispatch_rec_player_off = parse_json_hex(&text, "dispatch_rec_player_off").unwrap_or(0);
        // Shared traffic and population switches (docs/research/traffic/NOTES.md).
        t.fn_veh_density_set_random_this_frame = parse_json_hex(&text, "veh_density_set_random_this_frame").unwrap_or(0);
        t.fn_veh_density_set_parked_this_frame = parse_json_hex(&text, "veh_density_set_parked_this_frame").unwrap_or(0);
        t.fn_veh_density_set_on_roads_this_frame =
            parse_json_hex(&text, "veh_density_set_on_roads_this_frame").unwrap_or(0);
        t.fn_veh_density_set_this_frame = parse_json_hex(&text, "veh_density_set_this_frame").unwrap_or(0);
        t.fn_veh_population_budget_set = parse_json_hex(&text, "veh_population_budget_set").unwrap_or(0);
        t.fn_veh_population_budget_mgr = parse_json_hex(&text, "veh_population_budget_mgr").unwrap_or(0);
        t.fn_veh_density_cap_random_set = parse_json_hex(&text, "veh_density_cap_random_set").unwrap_or(0);
        t.fn_veh_density_cap_parked_set = parse_json_hex(&text, "veh_density_cap_parked_set").unwrap_or(0);
        t.fn_ped_density_set_this_frame = parse_json_hex(&text, "ped_density_set_this_frame").unwrap_or(0);
        t.fn_wandering_ped_density_set_this_frame =
            parse_json_hex(&text, "wandering_ped_density_set_this_frame").unwrap_or(0);
        t.fn_scenario_ped_density_set_this_frame =
            parse_json_hex(&text, "scenario_ped_density_set_this_frame").unwrap_or(0);
        t.fn_max_ambient_ped_density_set = parse_json_hex(&text, "max_ambient_ped_density_set").unwrap_or(0);
        t.fn_veh_parked_comp = parse_json_hex(&text, "veh_parked_comp").unwrap_or(0);
        t.fn_is_ped_a_player_by_id = parse_json_hex(&text, "is_ped_a_player_by_id").unwrap_or(0);
        t.fn_task_go_straight_to_coord_h = parse_json_hex(&text, "task_go_straight_to_coord_h").unwrap_or(0);
        t.fn_set_ped_desired_move_blend_ratio = parse_json_hex(&text, "set_ped_desired_move_blend_ratio").unwrap_or(0);
        t.fn_task_achieve_heading_h = parse_json_hex(&text, "task_achieve_heading_h").unwrap_or(0);
        t.fn_ped_get_move_blend_ratio_for_speed = parse_json_hex(&text, "ped_get_move_blend_ratio_for_speed").unwrap_or(0);
        // Co-op on-foot locomotion overhaul (docs/research/loco2/NOTES.md Phase 1).
        t.fn_update_ped_task_travel_speed = parse_json_hex(&text, "update_ped_task_travel_speed").unwrap_or(0);
        t.fn_ped_speed_to_mbr_inner = parse_json_hex(&text, "ped_speed_to_mbr_inner").unwrap_or(0);
        t.fn_set_entity_coords_no_offset_h = parse_json_hex(&text, "set_entity_coords_no_offset_h").unwrap_or(0);
        t.fn_set_entity_coords_heading_no_offset_h =
            parse_json_hex(&text, "set_entity_coords_heading_no_offset_h").unwrap_or(0);
        t.fn_set_ped_desired_heading = parse_json_hex(&text, "set_ped_desired_heading").unwrap_or(0);
        t.fn_set_entity_heading_h = parse_json_hex(&text, "set_entity_heading_h").unwrap_or(0);
        t.fn_get_script_task_status_h = parse_json_hex(&text, "get_script_task_status_h").unwrap_or(0);
        t.fn_clear_ped_tasks_advanced_h = parse_json_hex(&text, "clear_ped_tasks_advanced_h").unwrap_or(0);
        t.fn_get_ped_current_move_blend_ratio =
            parse_json_hex(&text, "get_ped_current_move_blend_ratio").unwrap_or(0);
        t.fn_set_ped_keep_task = parse_json_hex(&text, "set_ped_keep_task").unwrap_or(0);
        t.fn_set_blocking_of_non_temporary_events_h =
            parse_json_hex(&text, "set_blocking_of_non_temporary_events_h").unwrap_or(0);
        t.fn_task_wander_standard_h = parse_json_hex(&text, "task_wander_standard_h").unwrap_or(0);
        t.fn_ped_delete_record = parse_json_hex(&text, "ped_delete_record").unwrap_or(0);
        t.fn_veh_delete_record = parse_json_hex(&text, "veh_delete_record").unwrap_or(0);
        t.fn_ped_set_can_ragdoll_direct =
            parse_json_hex(&text, "ped_set_can_ragdoll_direct").unwrap_or(0);
        t.fn_ped_is_jumping = parse_json_hex(&text, "ped_is_jumping").unwrap_or(0);
        t.fn_ped_is_sprinting = parse_json_hex(&text, "ped_is_sprinting").unwrap_or(0);
        t.fn_get_entity_speed_vector =
            parse_json_hex(&text, "get_entity_speed_vector").unwrap_or(0);
        t.fn_set_entity_velocity_h = parse_json_hex(&text, "set_entity_velocity_h").unwrap_or(0);
        t.veh_density_random_frame = parse_json_hex(&text, "veh_density_random_frame").unwrap_or(0);
        t.veh_density_on_roads_frame = parse_json_hex(&text, "veh_density_on_roads_frame").unwrap_or(0);
        t.veh_density_parked_frame = parse_json_hex(&text, "veh_density_parked_frame").unwrap_or(0);
        t.veh_density_cap_random = parse_json_hex(&text, "veh_density_cap_random").unwrap_or(0);
        t.veh_density_cap_parked = parse_json_hex(&text, "veh_density_cap_parked").unwrap_or(0);
        t.max_ambient_ped_density = parse_json_hex(&text, "max_ambient_ped_density").unwrap_or(0);
        t.entity_delete_queue_cap = parse_json_hex(&text, "entity_delete_queue_cap").unwrap_or(0);
        t.entity_pop_flags_off = parse_json_hex(&text, "entity_pop_flags_off").unwrap_or(0);
        t.veh_create_pop_type_param_off = parse_json_hex(&text, "veh_create_pop_type_param_off").unwrap_or(0);
        t.veh_parked_comp_flags_off = parse_json_hex(&text, "veh_parked_comp_flags_off").unwrap_or(0);
        // Co-op player map blips.
        t.blip_style_coop_player = parse_json_hex(&text, "blip_style_coop_player").unwrap_or(0);
        t.blip_style_coop_fallback = parse_json_hex(&text, "blip_style_coop_fallback").unwrap_or(0);
        t.fn_blip_add_for_entity_res = parse_json_hex(&text, "blip_add_for_entity_res").unwrap_or(0);
        t.fn_blip_add_for_coords_res = parse_json_hex(&text, "blip_add_for_coords_res").unwrap_or(0);
        t.fn_blip_destroy_res = parse_json_hex(&text, "blip_destroy_res").unwrap_or(0);
        t.fn_blip_dtor_res = parse_json_hex(&text, "blip_dtor_res").unwrap_or(0);
        t.fn_blip_lookup_handle = parse_json_hex(&text, "blip_lookup_handle").unwrap_or(0);
        t.fn_set_blip_coords = parse_json_hex(&text, "set_blip_coords").unwrap_or(0);
        t.fn_set_blip_sprite = parse_json_hex(&text, "set_blip_sprite").unwrap_or(0);
        t.fn_set_blip_scale = parse_json_hex(&text, "set_blip_scale").unwrap_or(0);
        t.fn_blip_text_ctor = parse_json_hex(&text, "blip_text_ctor").unwrap_or(0);
        t.fn_blip_set_text_direct = parse_json_hex(&text, "blip_set_text_direct").unwrap_or(0);
        t.fn_blip_text_dtor = parse_json_hex(&text, "blip_text_dtor").unwrap_or(0);
        t.fn_blip_set_text_by_hash = parse_json_hex(&text, "blip_set_text_by_hash").unwrap_or(0);
        // Co-op car radio sync.
        t.g_radio_audio_entity = parse_json_hex(&text, "g_radio_audio_entity").unwrap_or(0);
        t.fn_veh_has_radio_player = parse_json_hex(&text, "veh_has_radio_player").unwrap_or(0);
        t.fn_veh_get_emitter_const = parse_json_hex(&text, "veh_get_emitter_const").unwrap_or(0);
        t.fn_veh_get_emitter_mut = parse_json_hex(&text, "veh_get_emitter_mut").unwrap_or(0);
        t.fn_radio_mgr_find_station_by_hash = parse_json_hex(&text, "radio_mgr_find_station_by_hash").unwrap_or(0);
        t.fn_radio_override_ctor = parse_json_hex(&text, "radio_override_ctor").unwrap_or(0);
        t.fn_radio_emitter_push_override = parse_json_hex(&text, "radio_emitter_push_override").unwrap_or(0);
        t.fn_station_get_current_track = parse_json_hex(&text, "station_get_current_track").unwrap_or(0);
        t.fn_track_get_current_time = parse_json_hex(&text, "track_get_current_time").unwrap_or(0);
        t.fn_track_get_duration = parse_json_hex(&text, "track_get_duration").unwrap_or(0);
        t.fn_station_clock_lookup = parse_json_hex(&text, "station_clock_lookup").unwrap_or(0);
        t.fn_station_skip_current_track_to_time = parse_json_hex(&text, "station_skip_current_track_to_time").unwrap_or(0);
        t.fn_station_find_sound = parse_json_hex(&text, "station_find_sound").unwrap_or(0);
        t.fn_station_clear_queue = parse_json_hex(&text, "station_clear_queue").unwrap_or(0);
        t.fn_station_enqueue_track = parse_json_hex(&text, "station_enqueue_track").unwrap_or(0);
        t.fn_track_req_ctor = parse_json_hex(&text, "track_req_ctor").unwrap_or(0);
        t.fn_audio_meta_lookup_slot = parse_json_hex(&text, "audio_meta_lookup_slot").unwrap_or(0);
        t.fn_submit_vehicle_create = parse_json_hex(&text, "submit_vehicle_create").unwrap_or(0);
        t.fn_blip_override_colour_inner = parse_json_hex(&text, "blip_override_colour_inner").unwrap_or(0);
        t.fn_get_ped_group_index = parse_json_hex(&text, "get_ped_group_index").unwrap_or(0);
        t.fn_entity_from_script_handle = parse_json_hex(&text, "entity_from_script_handle").unwrap_or(0);
        t.fn_task_go_to_coord_while_aiming_h = parse_json_hex(&text, "task_go_to_coord_while_aiming_h").unwrap_or(0);
        t.fn_set_ped_infinite_ammo_clip_h = parse_json_hex(&text, "set_ped_infinite_ammo_clip_h").unwrap_or(0);
        t.fn_shoot_single_bullet_between_coords_h = parse_json_hex(&text, "shoot_single_bullet_between_coords_h").unwrap_or(0);
        t.fn_get_current_ped_weapon_entity_index = parse_json_hex(&text, "get_current_ped_weapon_entity_index").unwrap_or(0);
        t.fn_get_ped_ammo_by_type_h = parse_json_hex(&text, "get_ped_ammo_by_type_h").unwrap_or(0);
        t.fn_get_ped_ammo_type_from_weapon_h = parse_json_hex(&text, "get_ped_ammo_type_from_weapon_h").unwrap_or(0);
        t.fn_task_jump_h = parse_json_hex(&text, "task_jump_h").unwrap_or(0);
        t.fn_task_climb_h = parse_json_hex(&text, "task_climb_h").unwrap_or(0);
        t.fn_ped_is_climbing = parse_json_hex(&text, "ped_is_climbing").unwrap_or(0);
        t.fn_ped_is_vaulting = parse_json_hex(&text, "ped_is_vaulting").unwrap_or(0);
        t.fn_ped_is_falling = parse_json_hex(&text, "ped_is_falling").unwrap_or(0);
        t.veh_mod_categories = parse_veh_mod_categories(&text);

        t.builtin_vehicles = parse_builtin_vehicles(&text);
        t
    }

    /// Resolves a human-readable vehicle mod category label from `veh_mod_categories` by hash.
    pub fn veh_mod_category_label(&self, cat_hash: u32) -> Option<&str> {
        if cat_hash == 0 {
            return None;
        }
        self.veh_mod_categories
            .iter()
            .find(|(_, h)| *h == cat_hash)
            .map(|(label, _)| label.as_str())
    }

    /// Resolves a vehicle mod category hash from `veh_mod_categories` by case-insensitive label.
    pub fn veh_mod_category_hash(&self, label: &str) -> u32 {
        self.veh_mod_categories
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(label))
            .map_or(0, |(_, h)| *h)
    }

    /// Looks up any named RVA from `rvas.json` (with fallback to core struct fields so
    /// programmatically populated `RvaTable` instances also resolve cleanly).
    pub fn lookup_by_name(&self, key: &str) -> Option<u64> {
        let k = key.trim();
        if k.is_empty() {
            return None;
        }
        if let Some(&v) = self.raw_rvas.get(k)
            && v != 0
        {
            return Some(v);
        }
        let v = match k {
            "local_player_ped" => self.local_player_ped,
            "current_vehicle" => self.current_vehicle,
            "cam_mat_base" => self.cam_mat_base,
            "ped_pool" => self.ped_pool,
            "vehicle_pool" => self.vehicle_pool,
            "object_pool" => self.object_pool,
            "net_player_pool" => self.net_player_pool,
            "weather_struct" => self.weather_struct,
            "world_gravity_scale" => self.world_gravity_scale,
            "clock_datetime" => self.clock_datetime,
            "clock_pause_flag" => self.clock_pause_flag,
            "clock_ms_per_minute" => self.clock_ms_per_minute,
            "main_tick_callsite" => self.main_tick_callsite,
            "ped_pos_packed" => self.ped_pos_packed,
            "ped_forward_vec" => self.ped_forward_vec,
            "ped_right_vec" => self.ped_right_vec,
            "ped_up_vec" => self.ped_up_vec,
            "ped_entity_id" => self.ped_entity_id,
            "max_wanted_level" => self.max_wanted_level,
            "set_wanted_level" => self.fn_set_wanted_level,
            "get_text_by_hash" => self.fn_get_text_by_hash,
            _ => 0,
        };
        (v != 0).then_some(v)
    }

    pub fn populated_count(&self) -> usize {
        [
            self.local_player_ped,
            self.current_vehicle,
            self.ped_pool,
            self.vehicle_pool,
            self.object_pool,
            self.net_player_pool,
            self.weather_struct,
            self.clock_datetime,
            self.clock_pause_flag,
            self.clock_ms_per_minute,
            self.cheat_flags_base,
            self.model_info_bitset,
            self.model_info_array,
            self.model_info_buckets,
            self.ped_density_mult_1,
            self.veh_density_mult_1,
            self.waypoint_active,
            self.waypoint_pos,
            self.gps_waypoint_active,
            self.gps_waypoint_pos,
            self.item_info_table,
            self.weapon_info_table,
            self.item_info_base,
            self.inv_item_db,
            self.loadout_table_ptr,
            self.loadout_table_count,
            self.inv_add_item_req_vtable,
            self.main_tick_callsite,
            self.main_tick_orig_target,
            self.cam_update_callsite,
            self.cam_update_orig_target,
            self.skin_mtx_callsite,
            self.skin_mtx_orig_target,
            self.skin_mtx_lod_callsite_1,
            self.skin_mtx_lod_callsite_2,
            self.skin_mtx_lod_orig_target,
            self.skin_mtx_mp_callsite_1,
            self.skin_mtx_mp_callsite_2,
            self.skin_mtx_mp_callsite_3,
            self.skin_mtx_mp_callsite_4,
            self.skin_mtx_mp_callsite_5,
            self.skin_mtx_mp_orig_target,
            self.skin_mtx_ped_callsite,
            self.skin_mtx_ped_orig_target,
            self.fn_get_model_id_from_hash64,
            self.fn_spawn_cheat_vehicle,
            self.fn_replenish_and_repair,
            self.fn_ped_replenish_silent,
            self.fn_ped_replenish_armor,
            self.fn_vehicle_repair_silent,
            self.fn_set_entity_damage_proof,
            self.fn_get_player_info,
            self.fn_phys_freeze,
            self.fn_phys_unfreeze,
            self.fn_ped_teleport,
            self.fn_set_entity_velocity,
            self.fn_get_ped_ragdoll_comp,
            self.fn_get_veh_shader_effect,
            self.fn_get_wanted_comp_ex,
            self.fn_get_ped_net_player,
            self.fn_get_entity_from_handle,
            self.fn_commit_veh_color,
            self.fn_force_weather,
            self.fn_weather_set_lock,
            self.fn_weather_clear_scripted,
            self.fn_weather_set_persist,
            self.fn_weather_clear_persist,
            self.fn_weather_restore_cycle,
            self.fn_set_wanted_level,
            self.fn_clock_set_time,
            self.fn_clock_set_ms_per_minute,
            self.fn_set_entity_alpha,
            self.fn_reset_entity_alpha,
            self.fn_get_ped_config_flags_comp,
            self.fn_get_ped_damage_comp,
            self.fn_get_net_player,
            self.fn_set_wanted_alert_suppression_blocked,
            self.fn_set_dispatch_cops_for_player,
            self.fn_create_object,
            self.fn_object_params_init,
            self.fn_create_object_direct,
            self.fn_destroy_entity,
            self.fn_request_model_by_id,
            self.fn_has_model_loaded,
            self.fn_release_model_request,
            self.fn_add_explosion,
            self.fn_expl_substruct_ctor,
            self.fn_get_weapon_info,
            self.fn_get_ped_inventory,
            self.fn_get_ped_inv_alt,
            self.fn_get_ped_ammo_comp,
            self.fn_get_ped_weapon_mgr,
            self.fn_get_current_weapon,
            self.fn_get_weapon_obj_comp,
            self.fn_give_weapon_to_ped,
            self.fn_give_weapon_inner,
            self.fn_inv_add_weapon,
            self.fn_inv_add_weapon_ammo,
            self.fn_inv_add_item_direct_slot,
            self.fn_inv_add_item_by_hash,
            self.fn_inv_add_item_direct,
            self.fn_has_ped_got_weapon,
            self.fn_equip_ped_weapon,
            self.fn_set_weapon_infinite_ammo,
            self.fn_set_ped_inf_ammo,
            self.fn_set_ped_inf_clip,
            self.fn_set_ammo_in_clip,
            self.fn_refill_weapon_clip,
            self.world_gravity_scale,
            self.fn_set_world_gravity,
            self.fn_remove_all_ped_weapons,
            self.fn_get_ped_seat_warp_comp,
            self.fn_warp_ped_into_vehicle,
            self.fn_veh_door_open,
            self.fn_veh_door_shut,
            self.fn_veh_door_break,
            self.fn_get_veh_dirt_comp,
            self.fn_set_veh_dirt_level,
            self.fn_get_veh_variation_comp,
            self.fn_veh_set_mod_kit,
            self.fn_veh_apply_variation,
            self.fn_veh_set_neon_flags,
            self.fn_get_veh_engine_comp,
            self.fn_inv_get_currency_balance,
            self.fn_get_weapon_component,
            self.fn_set_weapon_comp_flag,
            self.cam_mat_base,
            self.fn_ped_params_ctor,
            self.fn_create_ped_direct,
            self.fn_set_ped_random_variation,
            self.fn_add_ped_to_world,
            self.fn_get_ped_metabolism_comp,
            self.fn_get_ped_stamina_comp,
            self.fn_ped_replenish_stamina,
            self.fn_get_ped_cores_comp,
            self.fn_replenish_core_full,
            self.fn_ped_replenish_special_cores,
            self.fn_get_ped_special_comp,
            self.fn_ped_refill_special_bar,
            self.fn_ped_clean_damage,
            self.fn_clear_bounty_global,
            self.fn_get_veh_fuel_comp,
            self.fn_veh_refill_fuel_tank,
            self.fn_veh_set_all_fuel_tanks,
            self.fn_veh_set_lights_ex,
            self.fn_veh_set_siren,
            self.fn_veh_set_light_mult,
            self.fn_veh_set_light_mode,
            self.fn_get_veh_extra_comp,
            self.fn_inv_remove_weapon_item,
            self.fn_inv_remove_item_by_guid,
            self.fn_set_weapon_ammo_type_idx,
            self.fn_get_script_handle_for_entity,
            self.fn_get_ped_task_comp,
            self.fn_clear_ped_tasks,
            self.fn_task_combat_ped,
            self.fn_task_follow_to_offset,
            self.fn_task_hands_up,
            self.fn_task_guard_pos,
            self.fn_set_ped_rel_group_hash,
            self.fn_set_ped_rel_group_default,
            self.fn_add_ped_to_player_group,
            self.fn_get_veh_wheel_comp,
            self.fn_veh_set_tyres_can_burst,
            self.fn_veh_set_reduce_grip,
            self.fn_veh_set_grip_mult,
            self.fn_task_vehicle_chase,
            self.fn_task_vehicle_drive_wander,
            self.fn_task_vehicle_drive_to_coord,
            self.fn_task_use_nearest_scenario_to_pos,
            self.fn_veh_set_shader_wetness,
            self.fn_veh_set_livery_byte,
            self.fn_veh_get_livery_byte,
            self.fn_veh_set_toggle_mod_bit,
            self.fn_veh_set_fuel_rate,
            self.max_wanted_level,
            self.cam_fov_deg,
            self.fn_veh_set_neon_channels,
            self.fn_veh_set_primary_rgb_native,
            self.fn_veh_clear_toggle_mod_bit,
            self.fn_veh_clear_extra_bit2,
            self.fn_veh_set_mod_kit_handle,
            self.fn_veh_set_gravity_enabled,
            self.fn_veh_set_gravity_float,
            self.fn_veh_set_engine_bit_224,
            self.fn_veh_set_engine_bit_228,
            self.fn_veh_set_engine_bit_220,
            self.fn_veh_set_lock_flag,
            self.fn_veh_set_door_control,
            self.fn_veh_set_shader_tint_param,
            self.fn_veh_set_smoke_floats,
            self.fn_wep_set_soot,
            self.fn_wep_set_dirt,
            self.fn_wep_set_rust,
            self.fn_wep_set_never_degrade_native,
            self.fn_weather_set_intensity,
            self.fn_world_set_wind_or_scale,
            self.fn_gfx_set_nightvision_fx,
            self.fn_gfx_set_thermal_fx,
            self.weapon_comp_info_table,
            self.meta_ped_outfit_store,
            self.fn_set_new_waypoint,
            self.fn_set_waypoint_off,
            self.fn_wep_get_attach_comp,
            self.fn_wep_comp_list_add,
            self.fn_wep_comp_list_remove,
            self.fn_wep_comp_apply,
            self.fn_get_ped_metaped_comp,
            self.fn_lookup_metaped_outfit,
            self.fn_pick_random_metaped_outfit,
            self.fn_stream_and_apply_metaped_outfit,
            self.fn_apply_metaped_outfit_direct,
            self.fn_veh_get_audio_comp,
            self.fn_veh_get_audio_comp_alt,
            self.fn_veh_set_audio_flag_669,
            self.fn_veh_set_audio_mode_630,
            self.fn_veh_set_audio_flags_118,
            self.ped_density_mult_4,
            self.ped_density_mult_5,
            self.ped_density_mult_6,
            self.body_morph_table,
            self.body_morph_count,
            self.body_morph_axis_ids,
            self.expr_slot_idx_global,
            self.fn_change_player_ped,
            self.fn_ped_set_mission_owner,
            self.fn_ped_refresh_post_swap,
            self.fn_post_swap_flag,
            self.fn_get_post_swap_mgr,
            self.fn_post_swap_mgr_commit,
            self.fn_override_lodscale_this_frame,
            self.fn_set_ped_metaped_expr,
            self.fn_apply_ped_metaped_exprs,
            self.fn_ped_set_scale_metab,
            self.fn_get_ped_expr_slot,
            self.fn_get_ped_anim_owner,
            self.fn_skel_bone_id_to_idx,
            self.fn_get_world_height_at_xy,
            self.waypoint_pin_active,
            self.waypoint_pin_pos,
            self.waypoint_blip_ptr,
            self.gps_route_slot0,
            self.gps_route_slot1,
            self.blip_pool,
            self.player_interaction_mgr,
            u64::from(self.nm_relax_task_hash),
            u64::from(self.strip_base_outfit_hash),
            u64::from(self.strip_underwear_outfit_hash),
            u64::from(self.default_outfit_hash),
            u64::from(self.hands_up_clip_dict_hash),
            self.fn_get_ped_metaped_data,
            self.fn_is_base_body_cat,
            self.fn_metaped_remove_categories,
            self.fn_set_ped_stance,
            self.fn_give_ped_nm_message,
            self.fn_set_ped_can_ragdoll,
            self.fn_set_enable_handcuffs,
            self.fn_set_enable_bound_ankles,
            self.fn_task_cower,
            self.fn_get_protag_mgr,
            self.fn_activate_protag_interactions,
            self.fn_refresh_protag_interactions,
            self.fn_set_ped_into_vehicle_direct,
            self.fn_ped_detach_from_vehicle,
            self.fn_get_veh_seat_mgr,
            self.fn_request_clip_dict_by_hash,
            self.fn_is_clip_dict_loaded,
            self.fn_release_clip_dict_by_hash,
            self.water_manager,
            self.water_height_offset,
            u64::from(self.rel_group_zombie),
            self.zombie_ped_hash_1,
            self.zombie_ped_hash_2,
            self.zombie_ped_hash_3,
            self.fn_set_water_sea_state,
            self.fn_is_player_free_aiming,
            self.fn_get_entity_player_is_free_aiming_at,
            self.fn_get_player_target_entity,
            self.fn_get_player_comp,
            self.fn_get_ped_weapons,
            self.fn_activate_physics,
            self.fn_set_ped_combat_attributes,
            self.fn_set_ped_combat_movement,
            self.fn_apply_ped_damage_pack,
            self.fn_vfx_ped_lookup_1,
            self.fn_vfx_ped_lookup_2,
            self.fn_vfx_ped_damage_events,
            self.protag_model_hash_0,
            self.protag_model_hash_1,
            u64::from(self.metaped_default_var_hash),
            u64::from(self.hands_up_anim_dict_male),
            u64::from(self.hands_up_anim_dict_female),
            u64::from(self.hands_up_anim_clip),
            self.fn_get_player_swap_mgr,
            self.fn_change_player_ped_mgr,
            self.fn_ped_factory_create_ped,
            self.fn_get_model_info_by_id,
            self.fn_is_model_loaded_by_id,
            self.fn_get_metaped_type,
            self.fn_check_ped_has_metaped,
            self.fn_metaped_lookup_item,
            self.fn_metaped_validate_item_var,
            self.fn_build_metaped_item_handle_12b,
            self.fn_metaped_set_handle_lod_mask,
            self.fn_request_metaped_handle_stream,
            self.fn_is_metaped_handle_loaded,
            self.fn_apply_metaped_item_direct,
            self.fn_remove_shop_item_by_cat,
            self.fn_task_play_anim,
            self.fn_clear_ped_secondary_task,
            self.fn_clear_ped_tasks_both,
            self.fn_replenish_ped_health,
            self.g_stats_interface,
            self.veh_class_byte,
            self.fn_stat_id_is_valid,
            self.fn_stat_id_is_set,
            self.fn_stat_id_get_int,
            self.fn_stat_id_get_float,
            self.fn_stat_id_get_bool,
            self.fn_stat_id_set_int,
            self.fn_stat_id_set_float,
            self.fn_stat_id_set_bool,
            self.fn_stat_id_inc_int,
            self.fn_stat_id_inc_float,
            self.fn_stat_id_set_u32_ext,
            self.fn_set_ped_height_cm,
            self.fn_ped_set_metab_3a4,
            self.fn_get_veh_variation_comp_fast,
            self.fn_veh_set_extra_bit1,
            self.fn_is_ped_dead,
            self.g_veh_shop_item_store,
            u64::from(self.veh_paint_cat_primary),
            u64::from(self.veh_paint_cat_secondary),
            u64::from(self.veh_paint_cat_tertiary),
            u64::from(self.veh_paint_cat_trim),
            self.fn_veh_add_mod_item_native,
            self.fn_veh_remove_mod_item_native,
            self.fn_get_veh_mod_comp,
            self.fn_veh_apply_preset_native,
            self.fn_veh_get_paint_item_rgb_native,
            self.fn_veh_get_items_for_category,
            self.fn_veh_get_available_categories,
            self.fn_game_heap_free,
            self.fn_veh_set_color_combo,
            self.fn_veh_get_color_combo_count,
            self.g_script_store_mod_id,
            self.g_script_store_slots,
            self.g_script_store_slot_stride,
            self.g_script_store_alloc_bitset,
            self.g_script_store_entries,
            self.g_script_store_entry_count,
            self.g_script_store_buckets,
            self.g_script_store_bucket_count,
            self.g_scr_threads,
            self.g_mission_mgr,
            self.g_ui_script_event_mgr,
            u64::from(self.ui_event_channel_progress),
            u64::from(self.ui_event_type_item_select),
            u64::from(self.script_hash_main),
            self.veh_model_info_flags0,
            self.veh_model_info_flags3,
            self.veh_model_info_flags4,
            self.veh_siren_flags,
            self.scr_thread_program_ptr,
            self.scr_thread_script_hash,
            self.scr_thread_state,
            self.scr_thread_id,
            self.scr_prog_ep_count,
            self.scr_prog_ep_array,
            self.fn_str_request_set,
            self.fn_str_request_release,
            self.fn_stream_has_object_loaded,
            self.fn_start_script_by_hash,
            self.fn_scr_gc_scope_enter,
            self.fn_scr_gc_scope_exit,
            self.fn_terminate_script_thread,
            self.fn_get_active_mission_hash,
            self.fn_dispatch_ui_script_event,
            self.cheat_vehicle_handle,
            self.model_info_stride,
            self.model_info_bucket_count,
            self.ped_density_mult_2,
            self.ped_density_mult_3,
            self.veh_density_mult_2,
            self.inv_catalog_db,
            u64::from(self.add_item_reason),
            u64::from(self.give_loadout_reason),
            u64::from(self.weapon_add_reason),
            u64::from(self.default_slot_hash),
            u64::from(self.weapon_category_hash),
            u64::from(self.weapon_category_hash2),
            u64::from(self.currency_cash_hash),
            u64::from(self.cash_wallet_slot),
            u64::from(self.cash_bank_slot),
            u64::from(self.cash_pocket_slot),
            self.inv_system_mgr,
            u64::from(self.remove_weapon_reason),
            u64::from(self.wep_degradation_comp_hash),
            u64::from(self.wep_flashlight_comp_hash),
            self.wep_comp_pool,
            self.wep_deg_vtable,
            u64::from(self.rel_group_player),
            u64::from(self.rel_group_companion),
            u64::from(self.rel_group_hates_player),
            u64::from(self.rel_group_cop),
            self.cam_director_ptr,
            self.cam_manager_ptr,
            self.cam_render_frames,
            self.nightvision_fx_flag,
            self.entity_draw_handler,
            self.entity_type,
            self.entity_ph_inst,
            self.ped_right_vec,
            self.ped_forward_vec,
            self.ped_up_vec,
            self.ped_pos_packed,
            self.ped_entity_id,
            self.pool_storage,
            self.pool_elem_size,
            self.pool_max_count,
            self.pool_active_count,
            self.pool_flags,
            self.clock_hour,
            self.clock_minute,
            self.clock_second,
            self.weather_prev_type,
            self.weather_next_type,
            self.weather_interp,
            self.weather_force_lock,
            self.weather_types_ptr_off,
            self.wanted_level_off,
            self.veh_shader_rgb,
            self.veh_mod_comp_off,
            self.player_info_reset_flags,
            self.model_info_type_byte,
            self.model_info_veh_type,
            self.ped_config_flags_base,
            self.ped_config_flags_override,
            self.ped_damage_mult_off,
            self.ped_veh_damage_mult_off,
            self.wep_mgr_active_slot,
            self.wep_mgr_array,
            self.wep_mgr_count,
            self.wep_max_clip,
            self.item_info_hash,
            self.item_info_wep_ptr,
            self.fn_get_damage_proof_comp,
            self.fn_get_or_create_damage_proof_comp,
            self.fn_set_damage_proof_comp_flag,
            self.fn_get_phys_sync_comp,
            self.fn_commit_phys_sync,
            self.fn_cheat_wanted_up,
            self.fn_cheat_wanted_down,
            self.fn_cheat_cycle_weather,
            self.fn_resolve_wep_from_slot,
            self.fn_resolve_slot_weapon_obj,
            self.fn_get_weapon_ammo_info,
            self.fn_get_ped_held_weapon_obj,
            self.fn_inv_create_batch_tx,
            self.fn_loadout_weapon_add_to_tx,
            self.fn_inv_submit_batch_tx,
            self.fn_get_text_by_hash,
            self.fn_inv_remove_category,
            self.fn_wep_get_owner_ped,
            self.fn_veh_lock_comp,
            self.g_disable_veh_keyless,
            self.g_rel_temp_mgr,
            u64::from(self.metaped_expr_ns_prefix),
            u64::from(self.ui_event_channel_pause),
            u64::from(self.ui_event_item_selected),
            u64::from(self.ui_event_skip_stage),
            u64::from(self.ui_event_restart_stage),
            u64::from(self.ui_event_restart_mission),
            u64::from(self.ui_event_quit_mission),
            u64::from(self.rel_temp_char_key_p0),
            u64::from(self.rel_temp_char_key_p1),
            u64::from(self.rel_thresh_t1),
            u64::from(self.rel_thresh_t2),
            u64::from(self.rel_thresh_t3),
            self.veh_ign_flags_off,
            self.veh_ign_cb_a_off,
            self.veh_ign_cb_b_off,
            self.veh_ign_cb_fn_off,
            self.veh_seat_mgr_lock_off,
            self.veh_door_lock_flags_off,
            self.ped_cap_flags_off,
            self.rel_score_off,
            self.rel_frosty_off,
            self.rel_frozen_off,
            self.rel_tier_off,
            self.temp_entry_char_key_off,
            self.fn_set_disable_veh_keyless_global,
            self.fn_get_veh_door_lock_comp,
            self.fn_get_ped_cap_comp,
            self.fn_set_relationship_score,
            self.fn_set_relationship_tier,
            self.fn_set_relationship_frosty,
            self.fn_set_relationship_frozen,
            self.fn_get_relationship_tier,
            self.fn_get_relationship_score,
            self.fn_set_relationship_max_cap,
            self.fn_set_relationship_min_floor,
            self.fn_get_rel_threshold,
            self.fn_get_local_temp_entry,
            self.fn_find_temp_entry_by_key,
            self.fn_set_temperament_score,
            self.fn_set_temperament_lock,
            self.fn_get_temperament_score,
            self.fn_get_temperament_tier,
            self.fn_get_temperament_lock,
            self.fn_get_temp_tier_from_score,
            self.fn_temp_tier_to_hud,
            u64::from(self.veh_tracker_cat_hash),
            self.veh_tracker_flags_off,
            self.veh_tracker_timer_off,
            self.fn_get_veh_mod_by_cat,
            self.fn_get_veh_tracker_comp,
            self.fn_set_entity_collision,
            self.time_scale_max_mode,
            self.fw_timer_time_scale,
            u64::from(self.metaped_cat_haircolor),
            self.wep_item_info_off,
            self.wep_holder_info_off,
            self.wep_info_tbs_min_off,
            self.wep_info_tbs_max_off,
            self.wep_info_tbs_cache_off,
            self.wep_info_spinup_off,
            self.mp_item_parent_hash_off,
            self.mp_item_var_count_off,
            self.mp_item_var_ptr_off,
            self.mp_item_var_stride,
            self.fn_veh_wash_native,
            self.fn_veh_set_headlights_native,
            self.fn_veh_set_highbeams_native,
            self.fn_add_explosion_native,
            self.fn_start_script_fire_timed,
            self.fn_stop_entity_fire,
            self.fn_worldprobe_raycast_sync,
            self.fn_wep_refill_instant_native,
            self.fn_attach_entity_to_entity,
            self.fn_detach_entity,
            self.rainbo_veh_callsite_1,
            self.rainbo_veh_callsite_2,
            self.rainbo_veh_callsite_3,
            self.rainbo_veh_callsite_4,
            self.rainbo_veh_orig_target,
            self.rainbo_ped_street_callsite,
            self.rainbo_ped_driver_callsite,
            self.rainbo_ped_pass_callsite,
            self.rainbo_ped_scen_callsite,
            self.rainbo_ped_orig_target,
            self.veh_create_model_id_off,
            self.veh_create_pop_type_off,
            self.map_target_mode,
            self.map_target_pos,
            self.map_focus_pos,
            self.map_focus_priority,
            self.gps_route_slots_base,
            self.primary_map_blip_ptr,
            u64::from(self.stat_prefix_protag_a),
            u64::from(self.stat_prefix_protag_b),
            u64::from(self.stat_base_current_level),
            u64::from(self.stat_base_attr_points),
            u64::from(self.stat_base_attr_rank),
            u64::from(self.stat_perm_muscle),
            u64::from(self.stat_perm_body_weight),
            u64::from(self.stat_perm_cardio),
            u64::from(self.stat_perm_focus),
            u64::from(self.stat_perm_health_max),
            u64::from(self.stat_perm_stamina_max),
            u64::from(self.stat_perm_focus_max),
            u64::from(self.stat_perm_special_max),
            u64::from(self.metaped_cat_duffel_bag),
            u64::from(self.item_hash_backpack),
            u64::from(self.item_hash_duffel_bag),
            u64::from(self.item_hash_stash_bag),
            u64::from(self.item_hash_explosives_bag),
            u64::from(self.item_hash_tote_bag),
            u64::from(self.item_hash_briefcase),
            u64::from(self.item_hash_cooler),
            u64::from(self.item_hash_crate),
            u64::from(self.item_hash_wallet),
            u64::from(self.fow_map_primary),
            u64::from(self.clipset_protag_a_move),
            u64::from(self.weapon_unarmed_human),
            u64::from(self.metaped_var_blacklist),
            u64::from(self.speech_params_force),
            u64::from(self.speech_params_standard),
            u64::from(self.speech_hash_greet),
            u64::from(self.speech_hash_greet_friendly),
            u64::from(self.speech_hash_taunt),
            u64::from(self.speech_hash_curse),
            u64::from(self.speech_hash_cheer),
            u64::from(self.speech_hash_thanks),
            u64::from(self.speech_hash_shocked),
            u64::from(self.speech_hash_insult),
            u64::from(self.speech_hash_bye),
            u64::from(self.animal_speech_comp_hash),
            u64::from(self.animal_vocal_bark),
            u64::from(self.animal_vocal_growl),
            u64::from(self.animal_vocal_roar),
            u64::from(self.animal_vocal_hiss),
            u64::from(self.animal_vocal_attack),
            u64::from(self.animal_vocal_call),
            u64::from(self.animal_vocal_warning),
            u64::from(self.animal_vocal_squawk),
            u64::from(self.animal_vocal_purr),
            u64::from(self.animal_vocal_scream),
            u64::from(self.animal_vocal_snort),
            u64::from(self.animal_vocal_idle),
            u64::from(self.animal_vocal_pain),
            self.fn_get_uiapp_mgr,
            self.fn_is_uiapp_running_by_hash,
            self.fn_close_uiapp_by_hash,
            self.fn_launch_uiapp_with_entry,
            self.fn_launch_uiapp_direct,
            self.fn_mission_mgr_clear,
            self.fn_get_ped_default_unarmed_weapon,
            self.fn_audio_is_ambient_speech_playing,
            self.fn_ped_set_metabolism_full,
            self.fn_inv_lookup_catalog_item,
            self.fn_set_minimap_fow_enabled,
            self.fn_fow_get_layer_enabled,
            self.fn_reset_minimap_fow,
            self.fn_get_fow_mgr,
            self.fn_is_ped_protag_male,
            self.fn_is_ped_protag_female,
            self.fn_metaped_get_variations,
            self.fn_speech_req_init,
            self.fn_speech_req_set_params,
            self.fn_speech_play_ped_direct,
            self.fn_speech_req_dtor_inner,
            self.fn_speech_req_heap_free,
            self.fn_get_component_by_hash,
            self.fn_play_animal_vocalization,
            self.fn_play_pain_native,
            self.fn_get_ped_pain_comp,
            self.fn_pain_params_init,
            self.fn_play_pain_direct,
            self.fn_pain_params_free,
            u64::from(self.uiapp_hash_progress),
            u64::from(self.uiapp_entry_progress_main),
            u64::from(self.uiapp_entry_from_pause),
            u64::from(self.metaped_cat_backpack),
            u64::from(self.metaped_bag_backpack_m),
            u64::from(self.metaped_bag_backpack_f),
            u64::from(self.metaped_bag_duffels[0]),
            u64::from(self.metaped_bag_duffels[1]),
            u64::from(self.metaped_bag_duffels[2]),
            u64::from(self.metaped_bag_duffels[3]),
            u64::from(self.metaped_bag_duffels[4]),
            u64::from(self.metaped_bag_duffels[5]),
            u64::from(self.metaped_bag_duffels[6]),
            u64::from(self.metaped_bag_duffels[7]),
            self.map_marker_active_id,
            self.map_marker_pos,
            self.map_pin_alt_active,
            self.map_pin_alt_pos,
            self.g_speech_queue_count,
            self.fow_mgr_hide_flag_off,
            self.fow_mgr_hide_render_off,
            self.fow_layer_revealed_all_off,
            self.motion_active_clipset_off,
            self.fn_launch_uiapp_by_hash_ret,
            self.fn_fow_is_layer_revealed_all,
            u64::from(self.metaped_cat_bags_3d),
            u64::from(self.metaped_cat_fannypack),
            u64::from(self.metaped_bag_duffels_f[0]),
            u64::from(self.metaped_bag_duffels_f[1]),
            u64::from(self.metaped_bag_duffels_f[2]),
            u64::from(self.metaped_bag_duffels_f[3]),
            u64::from(self.metaped_bag_duffels_f[4]),
            u64::from(self.metaped_bag_duffels_f[5]),
            u64::from(self.metaped_bag_duffels_f[6]),
            u64::from(self.metaped_bag_duffels_f[7]),
            self.g_loco_manager,
            self.loco_motion_type_table_groups,
            self.loco_motion_type_table_ptr,
            u64::from(self.loco_mt_stairs),
            u64::from(self.loco_mt_style_a),
            u64::from(self.loco_mt_style_b),
            u64::from(self.loco_mt_style_c),
            u64::from(self.loco_mt_style_d),
            self.inv_item_def_off,
            self.inv_def_hash_off,
            self.loco_ctrl_off,
            self.loco_arch_hash_off,
            self.loco_arch_ptr_off,
            self.fn_get_ped_loco_comp,
            self.fn_set_ped_movement_style,
            self.fn_reset_ped_movement_style,
            self.fn_get_ped_movement_style,
            self.fn_loco_has_motion_type,
            self.g_is_game_paused,
            self.inv_invalid_tx_id,
            u64::from(self.uiapp_cat_missions_ch1),
            u64::from(self.uiapp_cat_missions_card),
            u64::from(self.uiapp_deeplink_flags),
            self.ped_vtable_get_speech_off,
            self.audio_ent_vtable_get_comp_mgr_off,
            self.model_info_animal_audio_hash_off,
            self.pause_safe_tick_callsite,
            self.pause_safe_tick_orig_target,
            self.fn_task_put_ped_into_melee,
            self.fn_get_ped_speech_entity_direct,
            self.fn_get_component_by_hash_alt,
            self.fn_get_game_dat_mgr,
            self.fn_game_dat_lookup_class,
            self.fn_inv_lookup_item_db,
            self.fn_is_game_paused,
            u64::from(self.metaped_cat_back_gear),
            u64::from(self.metaped_bag_body_backpack_f),
            u64::from(self.metaped_bag_body_backpack_f_tank),
            u64::from(self.metaped_bag_body_backpack_m),
            u64::from(self.metaped_bag_body_loot[0]),
            u64::from(self.metaped_bag_body_loot[1]),
            u64::from(self.metaped_bag_body_loot[2]),
            u64::from(self.metaped_bag_body_loot[3]),
            u64::from(self.metaped_bag_body_loot[4]),
            u64::from(self.animal_vocal_ctx_default),
            u64::from(self.animal_vocal_engine_call),
            u64::from(self.script_hash_standalone_0arg),
            u64::from(self.script_hash_photomode),
            self.health_comp_cur_off,
            self.health_comp_max_off,
            self.fn_get_ped_health_comp,
            self.fn_health_comp_set_health,
            self.fn_health_comp_is_dead,
            self.fn_get_ped_speech_ent_direct,
            self.fn_speech_play_sound_hash,
            u64::from(self.metaped_cat_bodyuppers),
            u64::from(self.metaped_body_upper_root_m),
            u64::from(self.metaped_body_upper_root_f),
            u64::from(self.metaped_body_upper_protag_m),
            u64::from(self.metaped_body_upper_protag_f),
            u64::from(self.metaped_body_lower_root_m),
            u64::from(self.metaped_body_lower_root_f),
            u64::from(self.metaped_body_lower_bare_m),
            u64::from(self.metaped_body_lower_bare_f),
            u64::from(self.metaped_body_lower_protag_m),
            u64::from(self.metaped_body_lower_protag_f),
            u64::from(self.metaped_body_nipples_f),
            u64::from(self.metaped_body_nipples_f_base),
            self.g_map_marker_mgr,
            self.max_wanted_points,
            self.wanted_max_points_cap,
            self.entity_model_info_off,
            self.model_info_hash64_off,
            self.outfit_record_lod_off,
            self.outfit_record_token_off,
            self.veh_entry_state_off,
            self.veh_door_lock_bitset_off,
            self.veh_door_lock_override_off,
            self.veh_door_lock_flags61_off,
            self.veh_door_lock_flags63_off,
            self.veh_seat_mgr_flags10_off,
            self.veh_seat_mgr_flags14_off,
            self.veh_seat_mgr_block_entry_off,
            self.veh_seat_list_off,
            self.veh_var_comp_flags_off,
            self.veh_tracker_arr_count_off,
            self.veh_tracker_arr_ptr_off,
            self.veh_tracker_entry_stride,
            self.veh_tracker_entry_flags_off,
            self.map_marker_groups_count_off,
            self.map_marker_groups_ptr_off,
            self.map_marker_group_stride,
            self.map_marker_bucket_stride,
            self.map_marker_entries_off,
            self.map_marker_entry_stride,
            self.map_marker_count_off,
            self.map_marker_max_entries,
            self.ped_factory_callsite_1,
            self.ped_factory_callsite_2,
            self.ped_factory_orig_target,
            self.dress_ped_callsite_1,
            self.dress_ped_callsite_2,
            self.dress_ped_callsite_3,
            self.dress_ped_callsite_4,
            self.dress_ped_callsite_5,
            self.dress_ped_callsite_6,
            self.dress_ped_orig_target,
            self.session_reset_callsite_1,
            self.session_reset_callsite_2,
            self.session_reset_orig_target,
            self.fn_get_model_look_appearance,
            self.fn_is_model_and_look_loaded,
            self.fn_request_model_and_look_async,
            self.fn_is_stream_req_loaded,
            self.fn_resolve_stream_req_look,
            self.fn_pin_outfit_record,
            self.fn_stream_req_dtor,
            self.fn_lookup_outfit_record,
            self.fn_dress_existing_ped,
            self.fn_session_reset,
            self.fn_veh_set_doors_locked_direct,
            self.fn_veh_door_lock_set_state,
            self.fn_veh_clear_exclusive_drivers,
            self.fn_set_max_wanted_level,
            self.fn_ped_ragdoll_state_comp,
            self.fn_ped_is_swimming_under_water,
            self.fn_ped_is_shooting,
            self.fn_ped_is_pressing_horn,
            self.fn_veh_set_engine_on_h,
            self.fn_veh_set_siren_h,
            self.fn_veh_play_horn_for_duration_h,
            self.fn_veh_stop_horn_h,
            self.fn_veh_steer_comp,
            self.fn_veh_get_steering_from_comp,
            self.fn_veh_set_steer_bias_h,
            self.fn_veh_get_engine_health_h,
            self.fn_veh_get_body_health_h,
            self.fn_veh_get_petrol_tank_health_h,
            self.fn_veh_set_engine_health_h,
            self.fn_veh_set_body_health_h,
            self.fn_veh_set_petrol_tank_health_h,
            self.fn_veh_ci_store,
            self.fn_veh_ci_store_comp,
            self.fn_veh_ci_fetch,
            self.fn_veh_ci_def_of,
            self.fn_veh_get_throttle_from_comp,
            self.fn_veh_get_brake_from_comp,
            self.fn_veh_get_handbrake_from_comp,
            self.fn_veh_set_ci_float_h,
            self.fn_veh_set_ci_enabled_h,
            self.fn_veh_tryget_ci_value_h,
            self.fn_veh_set_brake_h,
            self.fn_veh_set_handbrake_h,
            self.fn_veh_keep_engine_on_abandoned_h,
            self.fn_veh_set_driving_inputs,
            self.fn_set_police_ignore_player_h,
            self.fn_set_everyone_ignore_player_h,
            self.fn_veh_set_emergency_siren_state_h,
            self.fn_veh_set_siren_no_driver_h,
            self.fn_veh_is_law_enforcement_h,
            self.fn_ped_is_cop_h,
            self.dispatch_unit_table,
            self.dispatch_unit_count,
            self.dispatch_rec_ped_off,
            self.dispatch_rec_player_off,
            self.fn_veh_density_set_random_this_frame,
            self.fn_veh_density_set_parked_this_frame,
            self.fn_veh_density_set_on_roads_this_frame,
            self.fn_veh_density_set_this_frame,
            self.fn_veh_population_budget_set,
            self.fn_veh_population_budget_mgr,
            self.fn_veh_density_cap_random_set,
            self.fn_veh_density_cap_parked_set,
            self.fn_ped_density_set_this_frame,
            self.fn_wandering_ped_density_set_this_frame,
            self.fn_scenario_ped_density_set_this_frame,
            self.fn_max_ambient_ped_density_set,
            self.fn_veh_parked_comp,
            self.fn_is_ped_a_player_by_id,
            self.fn_task_go_straight_to_coord_h,
            self.fn_set_ped_desired_move_blend_ratio,
            self.fn_task_achieve_heading_h,
            self.fn_ped_get_move_blend_ratio_for_speed,
            self.fn_update_ped_task_travel_speed,
            self.fn_ped_speed_to_mbr_inner,
            self.fn_set_entity_coords_no_offset_h,
            self.fn_set_entity_coords_heading_no_offset_h,
            self.fn_set_ped_desired_heading,
            self.fn_set_entity_heading_h,
            self.fn_get_script_task_status_h,
            self.fn_clear_ped_tasks_advanced_h,
            self.fn_get_ped_current_move_blend_ratio,
            self.fn_set_ped_keep_task,
            self.fn_set_blocking_of_non_temporary_events_h,
            self.fn_task_wander_standard_h,
            self.fn_ped_delete_record,
            self.fn_veh_delete_record,
            self.fn_ped_set_can_ragdoll_direct,
            self.fn_ped_is_jumping,
            self.fn_ped_is_sprinting,
            self.fn_get_entity_speed_vector,
            self.fn_set_entity_velocity_h,
            self.veh_density_random_frame,
            self.veh_density_on_roads_frame,
            self.veh_density_parked_frame,
            self.veh_density_cap_random,
            self.veh_density_cap_parked,
            self.max_ambient_ped_density,
            self.entity_delete_queue_cap,
            self.entity_pop_flags_off,
            self.veh_create_pop_type_param_off,
            self.veh_parked_comp_flags_off,
            self.blip_style_coop_player,
            self.blip_style_coop_fallback,
            self.fn_blip_add_for_entity_res,
            self.fn_blip_add_for_coords_res,
            self.fn_blip_destroy_res,
            self.fn_blip_dtor_res,
            self.fn_blip_lookup_handle,
            self.fn_set_blip_coords,
            self.fn_set_blip_sprite,
            self.fn_set_blip_scale,
            self.fn_blip_text_ctor,
            self.fn_blip_set_text_direct,
            self.fn_blip_text_dtor,
            self.fn_blip_set_text_by_hash,
            self.g_radio_audio_entity,
            self.fn_veh_has_radio_player,
            self.fn_veh_get_emitter_const,
            self.fn_veh_get_emitter_mut,
            self.fn_radio_mgr_find_station_by_hash,
            self.fn_radio_override_ctor,
            self.fn_radio_emitter_push_override,
            self.fn_station_get_current_track,
            self.fn_track_get_current_time,
            self.fn_track_get_duration,
            self.fn_station_clock_lookup,
            self.fn_station_skip_current_track_to_time,
            self.fn_station_find_sound,
            self.fn_station_clear_queue,
            self.fn_station_enqueue_track,
            self.fn_track_req_ctor,
            self.fn_audio_meta_lookup_slot,
            self.fn_submit_vehicle_create,
            self.fn_blip_override_colour_inner,
            self.fn_get_ped_group_index,
            self.fn_entity_from_script_handle,
            self.fn_task_go_to_coord_while_aiming_h,
            self.fn_set_ped_infinite_ammo_clip_h,
            self.fn_shoot_single_bullet_between_coords_h,
            self.fn_get_current_ped_weapon_entity_index,
            self.fn_get_ped_ammo_by_type_h,
            self.fn_get_ped_ammo_type_from_weapon_h,
            self.fn_task_jump_h,
            self.fn_task_climb_h,
            self.fn_ped_is_climbing,
            self.fn_ped_is_vaulting,
            self.fn_ped_is_falling,
        ]
        .into_iter()
        .filter(|&v| v != 0)
        .count()
    }
}

fn parse_all_json_hex_pairs(text: &str) -> std::collections::HashMap<String, u64> {
    let mut map = std::collections::HashMap::with_capacity(512);
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }
        let key_start = i + 1;
        i += 1;
        while i < bytes.len() && bytes[i] != b'"' {
            if bytes[i] == b'\\' {
                i += 1;
            }
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key = &text[key_start..i];
        i += 1;
        // Skip whitespace after key
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b':' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'{' || bytes[i] == b'[' {
            continue;
        }
        let tok_slice = if bytes[i] == b'"' {
            let vs = i + 1;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let s = &text[vs..i];
            i += 1;
            s.trim()
        } else {
            let vs = i;
            while i < bytes.len()
                && !matches!(bytes[i], b',' | b'}' | b']' | b'\n' | b'\r' | b' ' | b'\t')
            {
                i += 1;
            }
            text[vs..i].trim()
        };
        let parsed = if let Some(hex) = tok_slice
            .strip_prefix("0x")
            .or_else(|| tok_slice.strip_prefix("0X"))
        {
            u64::from_str_radix(hex, 16).ok()
        } else {
            tok_slice.parse::<u64>().ok()
        };
        if let Some(val) = parsed
            && val != 0
            && !key.is_empty()
        {
            map.entry(key.to_owned()).or_insert(val);
        }
    }
    map
}

fn parse_json_hex(text: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let pos = text.find(&needle)?;
    let rest = &text[pos + needle.len()..];
    let colon = rest.find(':')?;
    let val_str = rest[colon + 1..].trim_start();
    let tok = if let Some(s) = val_str.strip_prefix('"') {
        let end = s.find('"')?;
        s[..end].trim()
    } else {
        val_str
            .split(|c: char| c == ',' || c == '}' || c == '\n' || c == '\r')
            .next()?
            .trim()
    };
    if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        tok.parse::<u64>().ok()
    }
}

/// A renamed key: `key` when it is there and not 0, else the old name it had (`old`), else 0.
fn parse_json_hex_alias(text: &str, key: &str, old: &str) -> u64 {
    parse_json_hex(text, key).filter(|&v| v != 0).or_else(|| parse_json_hex(text, old)).unwrap_or(0)
}

fn parse_veh_mod_categories(text: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let Some(start) = text.find("\"veh_mod_categories\"") else {
        return out;
    };
    let rest = &text[start..];
    let Some(open) = rest.find('{') else {
        return out;
    };
    let Some(close) = rest[open..].find('}') else {
        return out;
    };
    let slice = &rest[open + 1..open + close];
    for line in slice.split(',') {
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key_part = line[..colon].trim();
        let val_part = line[colon + 1..].trim();
        let Some(k) = key_part
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
        else {
            continue;
        };
        let v_str = val_part
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(val_part);
        let parsed = if let Some(hex) = v_str.strip_prefix("0x").or_else(|| v_str.strip_prefix("0X"))
        {
            u32::from_str_radix(hex.trim(), 16).ok()
        } else {
            v_str.trim().parse::<u32>().ok()
        };
        if let Some(h) = parsed
            && h != 0
            && !k.is_empty()
        {
            out.push((k.to_owned(), h));
        }
    }
    out
}

fn parse_builtin_vehicles(text: &str) -> Vec<CheatVehicleEntry> {
    let mut out = Vec::new();
    let Some(arr_start) = text.find("\"builtin_cheat_vehicles\"") else {
        return out;
    };
    let rest = &text[arr_start..];
    let Some(open) = rest.find('[') else { return out };
    let Some(close) = rest[open..].find(']') else { return out };
    let slice = &rest[open + 1..open + close];
    for entry in slice.split('{').skip(1) {
        let Some(body) = entry.split('}').next() else { continue };
        let raw_name = extract_json_str(body, "name").unwrap_or_else(|| "Vehicle".into());
        let category = extract_json_str(body, "category").unwrap_or_else(|| "Built-In Cheats".into());
        if let Some(hash64) = parse_json_hex(body, "hash64") {
            let db_name = crate::names::lookup_vehicle(hash64);
            let name = if raw_name.contains("[0x") || raw_name.eq_ignore_ascii_case("vehicle") {
                db_name.clone().unwrap_or(raw_name)
            } else {
                raw_name
            };
            let has_display_name = !name.contains("[0x") && !name.eq_ignore_ascii_case("vehicle");
            let model_name = db_name.unwrap_or_default();
            out.push(CheatVehicleEntry {
                name,
                model_name,
                category,
                has_display_name,
                hash64,
            });
        }
    }
    out
}

fn extract_json_str(body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = body.find(&needle)?;
    let rest = &body[pos + needle.len()..];
    let colon = rest.find(':')?;
    let s = rest[colon + 1..].trim_start().strip_prefix('"')?;
    let end = s.find('"')?;
    Some(s[..end].to_owned())
}

// ---------------------------------------------------------------------------
// Persistent `GotTwoApples/Favourites.ini`
// ---------------------------------------------------------------------------

pub fn load_favourites(stuff_dir: &Path) -> Vec<SavedCoord> {
    let path = stuff_dir.join("Favourites.ini");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return vec![SavedCoord {
            name: "Oceanfront Beach Sunset Spot".into(),
            coords: [1420.0, -1840.0, 12.5],
        }];
    };
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((name, val)) = line.split_once('=') else {
            continue;
        };
        let parts: Vec<f32> = val
            .split(',')
            .filter_map(|s| s.trim().parse::<f32>().ok())
            .collect();
        if let [x, y, z] = parts[..]
            && x.is_finite()
            && y.is_finite()
            && z.is_finite()
        {
            out.push(SavedCoord {
                name: name.trim().to_owned(),
                coords: [x, y, z],
            });
        }
    }
    if out.is_empty() {
        out.push(SavedCoord {
            name: "Oceanfront Beach Sunset Spot".into(),
            coords: [1420.0, -1840.0, 12.5],
        });
    }
    out
}

pub fn save_favourites(stuff_dir: &Path, favs: &[SavedCoord]) -> std::io::Result<()> {
    std::fs::create_dir_all(stuff_dir)?;
    let mut text = String::from("; GotTwoApples — Saved Teleport Favourites\n[favourites]\n");
    for fav in favs {
        let clean_name = fav.name.replace('=', "-").replace('\n', " ");
        text.push_str(&format!(
            "{clean_name} = {:.2}, {:.2}, {:.2}\n",
            fav.coords[0], fav.coords[1], fav.coords[2]
        ));
    }
    std::fs::write(stuff_dir.join("Favourites.ini"), text)
}

// ---------------------------------------------------------------------------
// Custom Theme Presets (`GotTwoApples/Themes/*.ini`)
// ---------------------------------------------------------------------------

pub fn list_custom_themes(stuff_dir: &Path) -> Vec<String> {
    let dir = stuff_dir.join("Themes");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension()?.eq_ignore_ascii_case("ini") {
                Some(p.file_stem()?.to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

pub fn save_custom_theme(stuff_dir: &Path, name: &str, cfg: &MenyooConfig) -> std::io::Result<()> {
    let dir = stuff_dir.join("Themes");
    std::fs::create_dir_all(&dir)?;
    let safe: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .collect();
    let stem = safe.trim();
    if stem.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty theme name",
        ));
    }
    // Reuse `MenyooConfig::save` format into `<Themes>/<name>.ini`!
    let tmp = dir.join(format!("{stem}.ini"));
    let backup_dir = dir.join("_tmp_theme");
    let saved = cfg.save(&backup_dir)?;
    let content = std::fs::read_to_string(&saved)?;
    let _ = std::fs::remove_dir_all(&backup_dir);
    std::fs::write(&tmp, content)
}

pub fn load_custom_theme(stuff_dir: &Path, name: &str, cfg: &mut MenyooConfig) -> bool {
    let path = stuff_dir.join("Themes").join(format!("{name}.ini"));
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    let tmp_dir = stuff_dir.join("Themes").join("_tmp_load");
    if std::fs::create_dir_all(&tmp_dir).is_err() {
        return false;
    }
    if std::fs::write(tmp_dir.join(crate::config::CONFIG_FILE_NAME), text).is_err() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return false;
    }
    let loaded = MenyooConfig::load(&tmp_dir);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    // Apply only visual appearance fields (preserving user's keybind & HUD toggles!)
    cfg.gradients = loaded.gradients;
    cfg.rainbow_mode = loaded.rainbow_mode;
    cfg.thin_line_over_footer = loaded.thin_line_over_footer;
    cfg.titlebox = loaded.titlebox;
    cfg.bg = loaded.bg;
    cfg.titletext = loaded.titletext;
    cfg.optiontext = loaded.optiontext;
    cfg.selectedtext = loaded.selectedtext;
    cfg.optionbreaks = loaded.optionbreaks;
    cfg.optioncount = loaded.optioncount;
    cfg.selectionhi = loaded.selectionhi;
    cfg.accent = loaded.accent;
    cfg.font_title = loaded.font_title;
    cfg.font_options = loaded.font_options;
    cfg.font_selection = loaded.font_selection;
    cfg.font_breaks = loaded.font_breaks;
    cfg.category_banners = loaded.category_banners;
    true
}

// ---------------------------------------------------------------------------
// Safe Win32 `VirtualQuery`-guarded guest memory inspection & writes
// ---------------------------------------------------------------------------

/// One memory region's access, as `VirtualQuery` reported it.
#[derive(Clone, Copy)]
struct RegionInfo {
    start: usize,
    end: usize,
    readable: bool,
    writable: bool,
}

/// Recent `VirtualQuery` answers, per thread. Under larp a `VirtualQuery` costs a fraction of a
/// millisecond (measured: co-op's few hundred reads a frame took 25-45 ms), and the trainer reads
/// the same few objects again and again, so each answer is reused for a short while.
#[derive(Clone, Copy)]
struct RegionCacheEntry {
    info: RegionInfo,
    at: std::time::Instant,
}

const REGION_CACHE_SLOTS: usize = 64;
const REGION_CACHE_TTL: std::time::Duration = std::time::Duration::from_millis(50);

thread_local! {
    static REGION_CACHE: std::cell::RefCell<(Vec<RegionCacheEntry>, usize)> =
        const { std::cell::RefCell::new((Vec::new(), 0)) };
}

fn query_region_uncached(addr: usize) -> Option<RegionInfo> {
    let _prof = crate::profiler::scope(crate::profiler::Sect::MemoryChecks);
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: `VirtualQuery` only inspects VM page metadata without dereferencing `addr`.
    let n = unsafe { VirtualQuery(addr as *const _, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
    if n == 0 {
        return None;
    }
    let start = mbi.BaseAddress as usize;
    let end = start.saturating_add(mbi.RegionSize);
    if end <= addr {
        return None;
    }
    let prot = mbi.Protect;
    let usable = mbi.State == MEM_COMMIT && prot & (PAGE_NOACCESS | PAGE_GUARD) == 0;
    let readable = usable
        && prot
            & (PAGE_READONLY
                | PAGE_READWRITE
                | PAGE_WRITECOPY
                | PAGE_EXECUTE_READ
                | PAGE_EXECUTE_READWRITE
                | PAGE_EXECUTE_WRITECOPY)
            != 0;
    let writable = usable
        && prot & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0;
    Some(RegionInfo { start, end, readable, writable })
}

/// The region holding `addr`, from the cache when it was asked about in the last 50 ms.
fn query_region(addr: usize) -> Option<RegionInfo> {
    let now = std::time::Instant::now();
    let hit = REGION_CACHE.with(|c| {
        let c = c.borrow();
        c.0.iter()
            .find(|e| e.info.start <= addr && addr < e.info.end && now.duration_since(e.at) < REGION_CACHE_TTL)
            .map(|e| e.info)
    });
    if hit.is_some() {
        return hit;
    }
    let info = query_region_uncached(addr)?;
    // Only usable regions are remembered: an unusable one may become usable any moment.
    if info.readable {
        REGION_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            let (entries, next) = &mut *c;
            let e = RegionCacheEntry { info, at: now };
            if entries.len() < REGION_CACHE_SLOTS {
                entries.push(e);
            } else {
                entries[*next] = e;
                *next = (*next + 1) % REGION_CACHE_SLOTS;
            }
        });
    }
    Some(info)
}

fn region_range_ok(addr: usize, len: usize, need_write: bool) -> bool {
    if addr < 0x10000 || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    let mut cur = addr;
    while cur < end {
        let Some(r) = query_region(cur) else {
            return false;
        };
        if !(if need_write { r.writable } else { r.readable }) {
            return false;
        }
        cur = r.end;
    }
    true
}

fn is_readable_range(addr: usize, len: usize) -> bool {
    region_range_ok(addr, len, false)
}

pub fn is_writable_range(addr: usize, len: usize) -> bool {
    region_range_ok(addr, len, true)
}

/// Reads a `T` from the game's memory, or `None` if any of it is not readable.
///
/// The kernel copies it (`ReadProcessMemory` on our own process) and reports a bad address
/// instead of faulting. This replaced asking `VirtualQuery` before each read: under larp a
/// `VirtualQuery` took 0.1-2 ms (its cost grows with the size of the memory block, and the
/// game's blocks are huge), which made co-op alone cost 30-45 ms a frame.
pub fn safe_read<T: Copy>(addr: usize) -> Option<T> {
    let len = size_of::<T>();
    if addr < 0x10000 || len == 0 || addr.checked_add(len).is_none() {
        return None;
    }
    let _prof = crate::profiler::scope(crate::profiler::Sect::MemoryChecks);
    let mut out = std::mem::MaybeUninit::<T>::uninit();
    let mut got = 0usize;
    // SAFETY: the kernel validates the source range; `out` is a writable buffer of `len` bytes.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), addr as *const _, out.as_mut_ptr() as *mut _, len, &mut got)
    };
    // SAFETY: fully written when the call reports all `len` bytes copied; `T: Copy` (plain data).
    (ok != 0 && got == len).then(|| unsafe { out.assume_init() })
}

pub fn safe_write<T: Copy>(addr: usize, val: T) -> bool {
    if !is_writable_range(addr, size_of::<T>()) {
        return false;
    }
    // SAFETY: verified committed + writable across `[addr, addr + size_of::<T>())`.
    unsafe { std::ptr::write_unaligned(addr as *mut T, val) };
    true
}

/// Page-validated raw byte read (`VirtualQuery` across the entire slice; never faults on bad addresses).
pub fn safe_read_bytes(addr: usize, dst: &mut [u8]) -> bool {
    if dst.is_empty() || addr < 0x10000 || addr.checked_add(dst.len()).is_none() {
        return false;
    }
    let _prof = crate::profiler::scope(crate::profiler::Sect::MemoryChecks);
    let mut got = 0usize;
    // SAFETY: the kernel validates the source range; `dst` is our own writable slice.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), addr as *const _, dst.as_mut_ptr() as *mut _, dst.len(), &mut got)
    };
    ok != 0 && got == dst.len()
}

/// Page-validated raw byte write (`VirtualQuery` across the entire slice; never faults on bad addresses).
pub fn safe_write_bytes(addr: usize, src: &[u8]) -> bool {
    if src.is_empty() || !is_writable_range(addr, src.len()) {
        return false;
    }
    // SAFETY: `[addr, addr + src.len())` verified committed & writable.
    unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), addr as *mut u8, src.len()) };
    true
}

/// Unpacks an engine 16-byte sector-packed world position (`entity + 0x70`):
/// `[f32 local_x, f32 local_y, f32 world_z, i16 sector_x, i16 sector_y]` ->
/// `[local_x + sector_x * 32.0, local_y + sector_y * 32.0, world_z]`.
pub fn unpack_sector_pos(raw: [u32; 4]) -> [f32; 3] {
    let lx = f32::from_bits(raw[0]);
    let ly = f32::from_bits(raw[1]);
    let z = f32::from_bits(raw[2]);
    let sec_x = (raw[3] & 0xFFFF) as u16 as i16;
    let sec_y = ((raw[3] >> 16) & 0xFFFF) as u16 as i16;
    [lx + f32::from(sec_x) * 32.0, ly + f32::from(sec_y) * 32.0, z]
}

/// Packs `[world_x, world_y, world_z]` into the exact 16-byte 32m sector format.
pub fn pack_sector_pos(world: [f32; 3]) -> [u32; 4] {
    let sec_x = (world[0] / 32.0).floor().clamp(-32000.0, 32000.0) as i16;
    let sec_y = (world[1] / 32.0).floor().clamp(-32000.0, 32000.0) as i16;
    let lx = world[0] - f32::from(sec_x) * 32.0;
    let ly = world[1] - f32::from(sec_y) * 32.0;
    let packed_sec = u32::from(sec_x as u16) | (u32::from(sec_y as u16) << 16);
    [lx.to_bits(), ly.to_bits(), world[2].to_bits(), packed_sec]
}

/// Live world telemetry safely polled from guest memory via `rvas.json`.
#[derive(Clone, Copy, Debug, Default)]
pub struct WorldTelemetry {
    pub ped_ptr: u64,
    pub player_xyz: Option<[f32; 3]>,
    pub forward_xy: Option<[f32; 2]>,
    pub speed_mps: f32,
    pub heading_deg: f32,
    pub in_vehicle: bool,
    pub current_veh_ptr: u64,
    pub gravity_scale: Option<f32>,
    pub peds_active: u32,
    pub peds_max: u32,
    pub vehs_active: u32,
    pub vehs_max: u32,
    pub objs_active: u32,
    pub objs_max: u32,
    pub waypoint_xyz: Option<[f32; 3]>,
    pub waypoint_source: Option<&'static str>,
    pub weather_prev: Option<i32>,
    pub weather_next: Option<i32>,
    pub weather_locked: bool,
    pub clock_hms: Option<(i32, i32, i32)>,
    pub clock_paused: bool,
    pub clock_ms_per_min: u32,
}

impl WorldTelemetry {
    pub fn speed_mph(&self) -> f32 {
        self.speed_mps * 2.236_936
    }

    pub fn speed_kph(&self) -> f32 {
        self.speed_mps * 3.6
    }

    pub fn compass_cardinal(&self) -> &'static str {
        let deg = self.heading_deg.rem_euclid(360.0);
        const DIRS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
        DIRS[((deg + 22.5) / 45.0) as usize % 8]
    }
}

/// Polls safe read-only world telemetry when running inside DX12 Host (`base != 0`).
pub fn poll_world_telemetry(base: u64, rvas: &RvaTable) -> WorldTelemetry {
    let mut out = WorldTelemetry::default();
    if base == 0 || !rvas.loaded {
        return out;
    }
    let mut reader = FastSafeReader::new();
    if rvas.local_player_ped != 0
        && let Some(ped) = reader.read::<u64>((base + rvas.local_player_ped) as usize)
        && ped > 0x10000
    {
        out.ped_ptr = ped;
        if let Some(raw_pos) = reader.read::<[u32; 4]>((ped + rvas.ped_pos_packed) as usize) {
            let pos = unpack_sector_pos(raw_pos);
            if pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
                out.player_xyz = Some(pos);
            }
        }
        if let Some(fwd) = reader.read::<[f32; 3]>((ped + rvas.ped_forward_vec) as usize) {
            let len = fwd[0].hypot(fwd[1]);
            if fwd[0].is_finite() && fwd[1].is_finite() && len > 0.05 && len < 2.0 {
                let fx = fwd[0] / len;
                let fy = fwd[1] / len;
                out.forward_xy = Some([fx, fy]);
                out.heading_deg = fx.atan2(fy).to_degrees().rem_euclid(360.0);
            }
        }
    }
    if rvas.current_vehicle != 0
        && let Some(veh) = reader.read::<u64>((base + rvas.current_vehicle) as usize)
    {
        out.in_vehicle = veh > 0x10000;
        if veh > 0x10000 {
            out.current_veh_ptr = veh;
        }
    }
    if rvas.world_gravity_scale != 0
        && let Some(g) = reader.read::<f32>((base + rvas.world_gravity_scale) as usize)
        && g.is_finite()
        && (-10.0..=10.0).contains(&g)
    {
        out.gravity_scale = Some(g);
    }
    if rvas.ped_pool != 0
        && let Some(pool) = reader.read::<u64>((base + rvas.ped_pool) as usize)
        && pool > 0x10000
    {
        out.peds_max = reader.read::<u32>((pool + rvas.pool_max_count) as usize).unwrap_or(0);
        out.peds_active = reader.read::<u32>((pool + rvas.pool_active_count) as usize).unwrap_or(0);
    }
    if rvas.vehicle_pool != 0
        && let Some(pool) = reader.read::<u64>((base + rvas.vehicle_pool) as usize)
        && pool > 0x10000
    {
        out.vehs_max = reader.read::<u32>((pool + rvas.pool_max_count) as usize).unwrap_or(0);
        out.vehs_active = reader.read::<u32>((pool + rvas.pool_active_count) as usize).unwrap_or(0);
    }
    if rvas.object_pool != 0
        && let Some(pool) = reader.read::<u64>((base + rvas.object_pool) as usize)
        && pool > 0x10000
    {
        out.objs_max = reader.read::<u32>((pool + rvas.pool_max_count) as usize).unwrap_or(0);
        out.objs_active = reader.read::<u32>((pool + rvas.pool_active_count) as usize).unwrap_or(0);
    }
    if let Some(sel) = read_active_waypoint_detailed(base, rvas) {
        out.waypoint_xyz = Some(sel.pos);
        out.waypoint_source = Some(sel.source.label());
    }
    if rvas.weather_struct != 0 {
        let wb = base + rvas.weather_struct;
        if let Some(prev) = reader.read::<i32>((wb + rvas.weather_prev_type) as usize)
            && (0..96).contains(&prev)
        {
            out.weather_prev = Some(prev);
        }
        if let Some(next) = reader.read::<i32>((wb + rvas.weather_next_type) as usize)
            && (0..96).contains(&next)
        {
            out.weather_next = Some(next);
        }
        out.weather_locked =
            reader.read::<u8>((wb + rvas.weather_force_lock) as usize).unwrap_or(0) != 0;
    }
    if rvas.clock_datetime != 0 {
        let cb = base + rvas.clock_datetime;
        if let (Some(h), Some(m), Some(s)) = (
            reader.read::<i32>((cb + rvas.clock_hour) as usize),
            reader.read::<i32>((cb + rvas.clock_minute) as usize),
            reader.read::<i32>((cb + rvas.clock_second) as usize),
        ) && (0..24).contains(&h)
            && (0..60).contains(&m)
            && (0..60).contains(&s)
        {
            out.clock_hms = Some((h, m, s));
        }
    }
    if rvas.clock_pause_flag != 0 {
        out.clock_paused =
            (reader.read::<u8>((base + rvas.clock_pause_flag) as usize).unwrap_or(0) & 1) != 0;
    }
    if rvas.clock_ms_per_minute != 0 {
        out.clock_ms_per_min =
            reader.read::<u32>((base + rvas.clock_ms_per_minute) as usize).unwrap_or(0);
    }
    out
}

/// Safely teleports the local player ped (and active vehicle if inside one!) by writing
/// the exact 32m sector-packed `[lx, ly, z, sec_x, sec_y]` to `entity + ped_pos_packed`.
pub fn direct_teleport(base: u64, rvas: &RvaTable, coords: [f32; 3]) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode (launch game to teleport)");
    }
    if !rvas.loaded || rvas.local_player_ped == 0 {
        return Err("local_player_ped RVA missing in rvas.json");
    }
    let Some(ped) = safe_read::<u64>((base + rvas.local_player_ped) as usize) else {
        return Err("Player pointer unreadable");
    };
    if ped < 0x10000 {
        return Err("Local player ped not spawned yet");
    }
    let packed = pack_sector_pos(coords);
    // If player is inside a vehicle, move the vehicle alongside the ped!
    if rvas.current_vehicle != 0
        && let Some(veh) = safe_read::<u64>((base + rvas.current_vehicle) as usize)
        && veh > 0x10000
    {
        let _ = safe_write::<[u32; 4]>((veh + rvas.ped_pos_packed) as usize, packed);
    }
    if safe_write::<[u32; 4]>((ped + rvas.ped_pos_packed) as usize, packed) {
        Ok(())
    } else {
        Err("Player position page not writable")
    }
}

/// Safely writes hour/minute/second directly into `g_Clock::ms_dateTime` (fallback if hook off).
pub fn direct_set_clock_time(
    base: u64,
    rvas: &RvaTable,
    hour: i32,
    minute: i32,
    second: i32,
) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded || rvas.clock_datetime == 0 {
        return Err("clock_datetime RVA missing in rvas.json");
    }
    let cb = base + rvas.clock_datetime;
    let ok1 = safe_write::<i32>((cb + rvas.clock_hour) as usize, hour.rem_euclid(24));
    let ok2 = safe_write::<i32>((cb + rvas.clock_minute) as usize, minute.rem_euclid(60));
    let ok3 = safe_write::<i32>((cb + rvas.clock_second) as usize, second.rem_euclid(60));
    if ok1 && ok2 && ok3 {
        Ok(())
    } else {
        Err("Clock memory not writable")
    }
}

/// Safely pauses or resumes the world clock via `clock_pause_flag` (bit 0).
pub fn direct_set_clock_paused(
    base: u64,
    rvas: &RvaTable,
    paused: bool,
) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded || rvas.clock_pause_flag == 0 {
        return Err("clock_pause_flag RVA missing in rvas.json");
    }
    let addr = (base + rvas.clock_pause_flag) as usize;
    let cur = safe_read::<u8>(addr).unwrap_or(0);
    let next = if paused { cur | 1 } else { cur & !1 };
    if safe_write::<u8>(addr, next) {
        Ok(())
    } else {
        Err("Clock pause flag not writable")
    }
}

/// Detaches the tracked last spawned cheat vehicle handle (`|= 0x1FFFF`) so spawning
/// another vehicle will NOT despawn your previously spawned car!
pub fn detach_last_spawned_vehicle(base: u64, rvas: &RvaTable) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded || rvas.cheat_vehicle_handle == 0 {
        return Err("cheat_vehicle_handle RVA missing in rvas.json");
    }
    let addr = (base + rvas.cheat_vehicle_handle) as usize;
    let cur = safe_read::<u32>(addr).ok_or("Vehicle handle unreadable")?;
    if safe_write::<u32>(addr, cur | 0x1_FFFF) {
        Ok(())
    } else {
        Err("Vehicle handle not writable")
    }
}

/// Safely writes a weather type override directly into `g_Weather` (`CWeather`).
pub fn direct_set_weather(
    base: u64,
    rvas: &RvaTable,
    weather_id: i32,
    lock: bool,
) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode (launch game for engine weather)");
    }
    if !rvas.loaded || rvas.weather_struct == 0 {
        return Err("weather_struct RVA missing in rvas.json");
    }
    let wb = base + rvas.weather_struct;
    let ok1 = safe_write::<i32>((wb + rvas.weather_prev_type) as usize, weather_id);
    let ok2 = safe_write::<i32>((wb + rvas.weather_next_type) as usize, weather_id);
    let ok3 = safe_write::<f32>((wb + rvas.weather_interp) as usize, 0.0);
    let ok4 = safe_write::<u8>((wb + rvas.weather_force_lock) as usize, u8::from(lock));
    if ok1 && ok2 && ok3 && ok4 {
        Ok(())
    } else {
        Err("Weather struct memory not writable")
    }
}

/// What some unnamed composite weathers turned out to be, in the retail Series master build
/// (found in play on 2026-12-06, then grouped by shared components: each weather comes in
/// three copies, one per region). #161-163 hold component values no other weather uses.
pub fn composite_weather_label(idx: usize) -> Option<&'static str> {
    Some(match idx {
        44 | 118 | 147 => "rain + thunder",
        45 | 148 => "hurricane storm",
        161 => "rare, snow test",
        162 | 163 => "rare",
        _ => return None,
    })
}

/// The weather type the game is heading to (`g_Weather` next type), if the table is live.
pub fn current_weather_type(base: u64, rvas: &RvaTable) -> Option<i32> {
    if base == 0 || !rvas.loaded || rvas.weather_struct == 0 {
        return None;
    }
    let wb = base + rvas.weather_struct;
    let count = safe_read::<u32>(wb as usize)?;
    let next = safe_read::<i32>((wb + rvas.weather_next_type) as usize)?;
    (next >= 0 && (next as u32) < count).then_some(next)
}

/// Safely reads an entity's `Mat34V` `[right, forward, up, world_pos]` via `VirtualQuery`.
pub fn read_entity_basis_and_pos(
    entity: u64,
    rvas: &RvaTable,
) -> Option<([f32; 3], [f32; 3], [f32; 3], [f32; 3])> {
    if entity < 0x10000 {
        return None;
    }
    let right = safe_read::<[f32; 3]>((entity + rvas.ped_right_vec) as usize)?;
    let fwd = safe_read::<[f32; 3]>((entity + rvas.ped_forward_vec) as usize)?;
    let up = safe_read::<[f32; 3]>((entity + rvas.ped_up_vec) as usize)?;
    let raw_pos = safe_read::<[u32; 4]>((entity + rvas.ped_pos_packed) as usize)?;
    let pos = unpack_sector_pos(raw_pos);
    if !pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0)
        || !fwd.iter().all(|v| v.is_finite() && v.abs() <= 2.0)
        || !right.iter().all(|v| v.is_finite() && v.abs() <= 2.0)
    {
        return None;
    }
    Some((right, fwd, up, pos))
}

/// Safely updates all live pedestrian population density multiplier globals (`0.0..=3.0`).
pub fn direct_set_ped_density(base: u64, rvas: &RvaTable, mult: f32) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded {
        return Err("rvas.json not loaded");
    }
    let v = mult.clamp(0.0, 3.0);
    let mut wrote = 0usize;
    for rva in [
        rvas.ped_density_mult_1,
        rvas.ped_density_mult_2,
        rvas.ped_density_mult_3,
        rvas.ped_density_mult_4,
        rvas.ped_density_mult_5,
        rvas.ped_density_mult_6,
    ] {
        if rva != 0 && safe_write::<f32>((base + rva) as usize, v) {
            wrote += 1;
        }
    }
    if wrote > 0 {
        Ok(())
    } else {
        Err("Ped density globals missing or not writable")
    }
}

/// Sets this frame's random and parked vehicle densities (`0.0..=3.0`): the per-frame values the
/// game resets to 1.0 every frame (docs/research/traffic/NOTES.md 2.2), so this is called every
/// tick while a density is held. Written directly (callable from any thread, like the ped
/// densities). `veh_density_mult_1/2` are no longer written: they are the script render-scale
/// limit and the calmed-wave scaler, not traffic (NOTES 2.1). Holding traffic at 0 for good (the
/// persistent caps) is done on the game's thread by `hook.rs`.
pub fn direct_set_veh_density(base: u64, rvas: &RvaTable, mult: f32) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded {
        return Err("rvas.json not loaded");
    }
    let v = if mult.is_finite() { mult.clamp(0.0, 3.0) } else { 1.0 };
    let mut wrote = 0usize;
    for rva in [
        rvas.veh_density_random_frame,
        rvas.veh_density_on_roads_frame,
        rvas.veh_density_parked_frame,
    ] {
        if rva != 0 && safe_write::<f32>((base + rva) as usize, v) {
            wrote += 1;
        }
    }
    if wrote > 0 {
        Ok(())
    } else {
        Err("Vehicle density globals missing or not writable")
    }
}

/// One live body-morph preset entry from `body_morph_table` (`stride = 0x48`).
#[derive(Clone, Debug)]
pub struct BodyMorphPreset {
    pub preset_hash: u32,
    /// `(expr_id32, values)` across unisex + male + female lists (channel 0=unisex, 1=male, 2=female).
    pub morphs: Vec<(u8, u32, Vec<f32>)>,
}

/// Scans all body-morph presets from `body_morph_table` / `body_morph_count` (100% read-only).
pub fn read_body_morph_presets(base: u64, rvas: &RvaTable) -> Vec<BodyMorphPreset> {
    let mut out = Vec::new();
    if base == 0 || rvas.body_morph_table == 0 || rvas.body_morph_count == 0 {
        return out;
    }
    let tbl = safe_read::<u64>((base + rvas.body_morph_table) as usize).unwrap_or(0);
    let cnt = safe_read::<u16>((base + rvas.body_morph_count) as usize).unwrap_or(0);
    if tbl < 0x10000 || cnt == 0 {
        return out;
    }
    for g in 0..u64::from(cnt.min(64)) {
        let entry = tbl + g * 0x48;
        let preset_hash = safe_read::<u32>(entry as usize).unwrap_or(0);
        let mut morphs = Vec::new();
        for (ch, arr_off) in [0x08u64, 0x18, 0x28].into_iter().enumerate() {
            let acnt = safe_read::<u32>((entry + arr_off + 4) as usize).unwrap_or(0);
            let aptr = safe_read::<u64>((entry + arr_off + 8) as usize).unwrap_or(0);
            if aptr > 0x10000 && acnt > 0 && acnt < 128 {
                for k in 0..u64::from(acnt) {
                    let item = aptr + k * 0x18;
                    let id = safe_read::<u32>(item as usize).unwrap_or(0);
                    let vcnt = safe_read::<u32>((item + 0x0c) as usize).unwrap_or(0);
                    let vptr = safe_read::<u64>((item + 0x10) as usize).unwrap_or(0);
                    let mut vals = Vec::new();
                    if vptr > 0x10000 && vcnt > 0 && vcnt < 32 {
                        for vi in 0..u64::from(vcnt) {
                            if let Some(fv) = safe_read::<f32>((vptr + vi * 4) as usize) {
                                vals.push(fv);
                            }
                        }
                    }
                    if id != 0 {
                        morphs.push((ch as u8, id, vals));
                    }
                }
            }
        }
        out.push(BodyMorphPreset { preset_hash, morphs });
    }
    out
}

/// Runtime-discovered body physique morph groups partitioned cleanly from `body_morph_table`:
/// - `fat_ids`: signed body-weight / fat axes (`-1.5` skinny .. `0.0` normal .. `+2.0` super fat).
/// - `belly_ids`: positive-only torso/belly volume axes (`0.0` flat .. `+2.0` max belly).
/// - `muscle_ids`: brawniness / muscle definition axes (`-0.5` lean .. `0.0` normal .. `+2.0` hulk).
/// - `all_ids`: every unique body morph ID discovered in channel 0.
#[derive(Clone, Debug, Default)]
pub struct BodyMorphAxes {
    pub fat_ids: Vec<u32>,
    pub belly_ids: Vec<u32>,
    pub muscle_ids: Vec<u32>,
    pub all_ids: Vec<u32>,
    pub presets: Vec<BodyMorphPreset>,
}

/// Dynamically partitions `body_morph_table` presets into Fat, Belly, and Muscle morph groups
/// with zero hardcoded hashes.
pub fn classify_body_morph_axes(base: u64, rvas: &RvaTable) -> BodyMorphAxes {
    let presets = read_body_morph_presets(base, rvas);
    let mut axes = BodyMorphAxes::default();
    if presets.is_empty() {
        return axes;
    }
    // Track (id, min_val, max_val, max_vals_len) across all live presets.
    let mut stats: Vec<(u32, f32, f32, usize)> = Vec::new();
    for pr in &presets {
        for (ch, id, vals) in &pr.morphs {
            if *ch != 0 || *id == 0 {
                continue;
            }
            let (mut mn, mut mx) = (f32::INFINITY, f32::NEG_INFINITY);
            for &v in vals {
                if v < mn {
                    mn = v;
                }
                if v > mx {
                    mx = v;
                }
            }
            if !mn.is_finite() {
                mn = 0.0;
                mx = 0.0;
            }
            if let Some(entry) = stats.iter_mut().find(|e| e.0 == *id) {
                if mn < entry.1 {
                    entry.1 = mn;
                }
                if mx > entry.2 {
                    entry.2 = mx;
                }
                if vals.len() > entry.3 {
                    entry.3 = vals.len();
                }
            } else {
                stats.push((*id, mn, mx, vals.len()));
            }
        }
    }
    for (id, mn, mx, max_len) in stats {
        axes.all_ids.push(id);
        if max_len > 1 {
            axes.belly_ids.push(id);
        } else if mn <= -0.90 && mx >= 0.90 {
            axes.fat_ids.push(id);
        } else if mn >= -0.05 && mx >= 0.90 {
            axes.muscle_ids.push(id);
        }
    }
    axes.presets = presets;
    axes
}

/// Parses an outfit ID or hash string typed by the user:
/// - `#15` or decimal integer `< outfits.len()` -> `Ok((Some(idx), outfits[idx].handle))`
/// - `0x...` hex hash -> `Ok((matched_idx, hash32))`
/// - larger decimal integer (`<= u32::MAX`) -> `Ok((matched_idx, hash32))`
/// - arbitrary string name -> hashed via `joaat32_lower` -> `Ok((matched_idx, hash32))`
pub fn resolve_outfit_id_input(
    raw: &str,
    outfits: &[OutfitCatalogEntry],
) -> Option<(Option<usize>, u32)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))
        && let Ok(h) = u32::from_str_radix(hex.trim(), 16)
        && h != 0
    {
        let idx = outfits.iter().position(|o| o.handle == h);
        return Some((idx, h));
    }
    let idx_str = s.strip_prefix('#').unwrap_or(s);
    if let Ok(num) = idx_str.parse::<u64>() {
        if let Some(o) = outfits.get(num as usize) {
            return Some((Some(num as usize), o.handle));
        }
        if num > 0 && num <= u64::from(u32::MAX) {
            let h = num as u32;
            let idx = outfits.iter().position(|o| o.handle == h);
            return Some((idx, h));
        }
        return None;
    }
    let h = joaat32_lower(s);
    if h != 0 {
        if let Some(idx) = outfits.iter().position(|o| o.handle == h) {
            return Some((Some(idx), h));
        }
    }
    let lo = s.to_ascii_lowercase();
    if let Some((idx, o)) = outfits.iter().enumerate().find(|(_, o)| {
        o.name.to_ascii_lowercase().contains(&lo)
            || (!o.model_name.is_empty() && o.model_name.to_ascii_lowercase().contains(&lo))
    }) {
        return Some((Some(idx), o.handle));
    }
    if h == 0 {
        return None;
    }
    Some((None, h))
}

/// Converts `(hue_deg: 0..360, s: 0..1, v: 0..1)` to normalized `[r, g, b]` in `0.0..=1.0`.
pub fn hsv_to_rgb_f32(h: f32, s: f32, v: f32) -> [f32; 3] {
    let c = v * s;
    let h_mod = h.rem_euclid(360.0);
    let x = c * (1.0 - ((h_mod / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h_mod as i32) / 60 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [
        (r + m).clamp(0.0, 1.0),
        (g + m).clamp(0.0, 1.0),
        (b + m).clamp(0.0, 1.0),
    ]
}

fn vehicle_type_category(vt: u8) -> &'static str {
    match vt {
        0 => "Cars",
        1 => "Planes",
        2 | 7 | 8 => "Bikes & Cycles",
        5 | 6 => "Helicopters & Blimps",
        9 | 10 | 11 => "Boats & Watercraft",
        12 | 13 | 14 => "Trains",
        _ => "Special Vehicles",
    }
}

/// Fast page-cached `VirtualQuery` reader for bulk read-only table walks.
/// Uses a 4-slot L1 hot ring + sorted VM region cache (up to 1,024 committed readable regions)
/// with a SINGLE `VirtualQuery` per cold region — eliminating 8-slot cache thrashing and
/// collapsing 1,000,000+ kernel VAD-lock syscalls during model-table scans down to ~30!
pub struct FastSafeReader {
    hot: [(usize, usize); 4],
    next_hot: usize,
    regions: Vec<(usize, usize)>,
}

impl FastSafeReader {
    pub fn new() -> Self {
        Self {
            hot: [(0, 0); 4],
            next_hot: 0,
            regions: Vec::with_capacity(64),
        }
    }

    #[inline]
    fn remember_region(&mut self, lo: usize, hi: usize) {
        self.hot[self.next_hot] = (lo, hi);
        self.next_hot = (self.next_hot + 1) & 3;
        if self.regions.len() < 1024 {
            let pos = self.regions.partition_point(|&(rlo, _)| rlo < lo);
            if self.regions.get(pos).copied() != Some((lo, hi)) {
                self.regions.insert(pos, (lo, hi));
            }
        }
    }

    #[inline]
    fn ensure_readable(&mut self, addr: usize, len: usize) -> bool {
        if addr < 0x10000 || len == 0 {
            return false;
        }
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        for &(lo, hi) in &self.hot {
            if addr >= lo && end <= hi {
                return true;
            }
        }
        if !self.regions.is_empty() {
            let pos = self.regions.partition_point(|&(rlo, _)| rlo <= addr);
            if pos > 0 {
                let (lo, hi) = self.regions[pos - 1];
                if addr >= lo && end <= hi {
                    self.hot[self.next_hot] = (lo, hi);
                    self.next_hot = (self.next_hot + 1) & 3;
                    return true;
                }
            }
        }
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: querying VM metadata only without dereferencing `addr`.
        let n = unsafe {
            VirtualQuery(
                addr as *const _,
                &mut mbi,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n == 0 || mbi.State != MEM_COMMIT || mbi.RegionSize == 0 {
            return false;
        }
        let prot = mbi.Protect;
        if prot & (PAGE_NOACCESS | PAGE_GUARD) != 0 {
            return false;
        }
        let ok = prot
            & (PAGE_READONLY
                | PAGE_READWRITE
                | PAGE_WRITECOPY
                | PAGE_EXECUTE_READ
                | PAGE_EXECUTE_READWRITE
                | PAGE_EXECUTE_WRITECOPY)
            != 0;
        if !ok {
            return false;
        }
        let lo = mbi.BaseAddress as usize;
        let hi = lo.saturating_add(mbi.RegionSize);
        if hi <= addr {
            return false;
        }
        self.remember_region(lo, hi);
        if end <= hi {
            return true;
        }
        // Rare straddle across two adjacent committed regions: validate tail cleanly.
        is_readable_range(hi, end - hi)
    }

    #[inline]
    pub fn read<T: Copy>(&mut self, addr: usize) -> Option<T> {
        if !self.ensure_readable(addr, size_of::<T>()) {
            return None;
        }
        // SAFETY: `[addr, addr + size_of::<T>())` verified committed + readable.
        Some(unsafe { std::ptr::read_unaligned(addr as *const T) })
    }
}

/// Probes a `CVehicleModelInfo` struct safely (read-only) for an inline null-terminated
/// ASCII vehicle identifier (e.g. `SPORTS01`, `POLICE`, `JETSKI`), returning a nicely
/// title-cased display name if found.
fn try_read_inline_vehicle_name(reader: &mut FastSafeReader, mi: u64) -> Option<String> {
    let buf = reader.read::<[u8; 0x140]>((mi + 0x100) as usize)?;
    // Scan 4-byte-aligned slots inside `mi + 0x100..+0x230` for a clean ASCII vehicle name.
    for off in (0..0x120usize).step_by(4) {
        let first = buf[off];
        if !first.is_ascii_alphabetic() {
            continue;
        }
        let mut len = 0usize;
        let mut ok = true;
        let mut has_alpha = false;
        while off + len < buf.len() && len < 22 {
            let b = buf[off + len];
            if b == 0 {
                break;
            }
            if b.is_ascii_alphanumeric() || b == b'_' || b == b' ' || b == b'-' {
                if b.is_ascii_alphabetic() {
                    has_alpha = true;
                }
                len += 1;
            } else {
                ok = false;
                break;
            }
        }
        if ok && has_alpha && (3..=20).contains(&len) && off + len < buf.len() && buf[off + len] == 0
        {
            let raw = std::str::from_utf8(&buf[off..off + len]).ok()?.trim();
            if raw.len() >= 3 && !raw.eq_ignore_ascii_case("null") {
                return Some(title_case_vehicle_name(raw));
            }
        }
    }
    None
}

fn title_case_vehicle_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut cap_next = true;
    for ch in raw.chars() {
        if ch == '_' || ch == '-' {
            out.push(' ');
            cap_next = true;
        } else if ch == ' ' {
            out.push(' ');
            cap_next = true;
        } else if cap_next {
            out.push(ch.to_ascii_uppercase());
            cap_next = false;
        } else {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

/// Safely reads a null-terminated localized display name from guest memory (up to 64 bytes)
/// using a caller-supplied page-cached `FastSafeReader`, strips engine `~...~` color/control tags,
/// and filters out placeholders or printf format strings.
pub fn read_clean_cstr_name_fast(reader: &mut FastSafeReader, ptr: u64) -> Option<String> {
    if ptr < 0x10000 {
        return None;
    }
    let mut raw = [0u8; 64];
    let mut len = 0usize;
    if let Some(chunk) = reader.read::<[u8; 64]>(ptr as usize) {
        while len < chunk.len() && chunk[len] != 0 {
            raw[len] = chunk[len];
            len += 1;
        }
    } else {
        while len < raw.len() {
            let b = reader.read::<u8>((ptr as usize).wrapping_add(len))?;
            if b == 0 {
                break;
            }
            raw[len] = b;
            len += 1;
        }
    }
    clean_localized_cstr_bytes(&raw[..len])
}

fn clean_localized_cstr_bytes(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?;
    // Strip inline `~x~` / `~HUD_COLOUR_...~` formatting tags cleanly.
    let mut stripped = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        if ch == '~' {
            in_tag = !in_tag;
            continue;
        }
        if !in_tag {
            stripped.push(ch);
        }
    }
    let cleaned: String = stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = cleaned.trim();
    if !(2..=40).contains(&trimmed.len()) {
        return None;
    }
    let mut alpha_count = 0usize;
    for ch in trimmed.chars() {
        if ch.is_control()
            || matches!(ch, '%' | '{' | '}' | '|' | '\\' | '<' | '>' | '[' | ']' | '$' | '^')
        {
            return None;
        }
        if ch.is_ascii_alphabetic() {
            alpha_count += 1;
        }
    }
    if alpha_count < 2 {
        return None;
    }
    let lo = trimmed.to_ascii_lowercase();
    if matches!(
        lo.as_str(),
        "null"
            | "none"
            | "invalid"
            | "default"
            | "blank"
            | "unknown"
            | "empty"
            | "n/a"
            | "error"
            | "yes"
            | "no"
            | "on"
            | "off"
            | "ok"
            | "carnotfound"
    ) {
        return None;
    }
    Some(trimmed.to_owned())
}

#[inline]
fn is_plausible_text_hash(h: u32) -> bool {
    if h < 0x0001_0000 || h == 0xFFFF_FFFF {
        return false;
    }
    // Skip common IEEE-754 positive/negative small floats (0.01 .. 1000.0) & ASCII tag patterns.
    let top = h & 0x7F80_0000;
    if (0x3B80_0000..=0x4480_0000).contains(&top) && (h & 0x0000_FFFF) == 0 {
        return false;
    }
    true
}

static LAST_NAME_SCAN_DIAG: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

fn append_name_scan_diag(part: &str) {
    if let Ok(mut s) = LAST_NAME_SCAN_DIAG.lock() {
        if !s.is_empty() {
            s.push_str(" | ");
        }
        s.push_str(part);
        if s.len() > 600 {
            let keep = s.len() - 600;
            s.drain(..keep);
        }
    }
}

/// Auto-calibrates which 4-byte-aligned field offsets within a repeating engine struct (such as
/// `CVehicleModelInfo`, `CInventoryItemCatalog`, or `CItemInfo`) store live `.gxt2` display-name
/// hashes, returning up to 2 offsets sorted by `(more_distinct_names_first)` along with hit counts.
fn calibrate_struct_text_offsets(
    reader: &mut FastSafeReader,
    ptrs: &[u64],
    byte_len: usize,
) -> Vec<(usize, usize, usize)> {
    if ptrs.is_empty() || byte_len < 4 || !super::hook::is_installed() {
        return Vec::new();
    }
    let sample_n = ptrs.len().min(16);
    let mut probe_hashes: Vec<u32> = Vec::with_capacity(sample_n * (byte_len / 4));
    let mut per_obj: Vec<Vec<(usize, u32)>> = Vec::with_capacity(sample_n);
    for &p in &ptrs[..sample_n] {
        let mut fields = Vec::new();
        for off in (0..byte_len).step_by(4) {
            if let Some(h) = reader.read::<u32>((p + off as u64) as usize)
                && is_plausible_text_hash(h)
            {
                fields.push((off, h));
                probe_hashes.push(h);
            }
        }
        per_obj.push(fields);
    }
    let resolved = super::hook::resolve_text_hashes_blocking(&probe_hashes);
    if resolved.is_empty() {
        return Vec::new();
    }
    let mut hits_by_off = std::collections::HashMap::<usize, (usize, std::collections::HashSet<String>)>::new();
    for fields in &per_obj {
        for &(off, h) in fields {
            if let Some(name) = resolved.get(&h) {
                let entry = hits_by_off.entry(off).or_default();
                entry.0 += 1;
                entry.1.insert(name.clone());
            }
        }
    }
    let mut ranked: Vec<(usize, usize, usize)> = hits_by_off
        .into_iter()
        .map(|(off, (hits, uniq))| (off, hits, uniq.len()))
        .filter(|&(_, hits, uniq)| hits >= 2 || (sample_n <= 4 && uniq >= 1))
        .collect();
    ranked.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(3);
    ranked
}

/// 100% safe, read-only, page-cached `VirtualQuery` walk of the live `g_ModelInfoHashTable`
/// to discover every registered vehicle in memory (`< 2 ms`), grouped by real `VehicleType`
/// and dynamically named via the title's live `.gxt2` localization table (`theText::GetByHash`)!
pub fn scan_live_vehicle_catalog(base: u64, rvas: &RvaTable) -> Vec<CheatVehicleEntry> {
    if base == 0
        || !rvas.loaded
        || rvas.model_info_bitset == 0
        || rvas.model_info_array == 0
        || rvas.model_info_stride == 0
        || rvas.model_info_buckets == 0
        || rvas.model_info_bucket_count == 0
    {
        return Vec::new();
    }

    let mut reader = FastSafeReader::new();
    let Some(bucket_count) = reader.read::<u32>((base + rvas.model_info_bucket_count) as usize)
    else {
        return Vec::new();
    };
    let Some(bitset_ptr) = reader.read::<u64>((base + rvas.model_info_bitset) as usize) else {
        return Vec::new();
    };
    let Some(array_ptr) = reader.read::<u64>((base + rvas.model_info_array) as usize) else {
        return Vec::new();
    };
    let Some(stride) = reader.read::<u32>((base + rvas.model_info_stride) as usize) else {
        return Vec::new();
    };
    if bucket_count == 0
        || bucket_count > 16_384
        || bitset_ptr < 0x10000
        || array_ptr < 0x10000
        || !(8..=128).contains(&stride)
    {
        return Vec::new();
    }

    let mut seen_hashes = std::collections::HashSet::<u64>::with_capacity(1024);
    let mut raw_vehs: Vec<(u64, u64, u8)> = Vec::with_capacity(512);
    let buckets_base = base + rvas.model_info_buckets;
    let mut visited = 0usize;

    for b in 0..bucket_count as u64 {
        let b_addr = buckets_base + b * 0x58;
        let Some(cnt) = reader.read::<u32>((b_addr + 0x0c) as usize) else {
            continue;
        };
        if cnt == 0 || cnt > 65_536 {
            continue;
        }
        let Some(hashes_ptr) = reader.read::<u64>((b_addr + 0x10) as usize) else {
            continue;
        };
        let Some(ids_ptr) = reader.read::<u64>((b_addr + 0x20) as usize) else {
            continue;
        };
        if hashes_ptr < 0x10000 || ids_ptr < 0x10000 {
            continue;
        }

        for i in 0..cnt as u64 {
            visited += 1;
            if visited > 2_000_000 {
                break;
            }
            let Some(hash64) = reader.read::<u64>((hashes_ptr + i * 8) as usize) else {
                break;
            };
            if hash64 == 0 || !seen_hashes.insert(hash64) {
                continue;
            }
            let Some(raw_id) = reader.read::<u32>((ids_ptr + i * 4) as usize) else {
                break;
            };
            let idx = raw_id & 0x3F_FFFF;
            if idx == 0x3F_FFFF {
                continue;
            }
            let Some(bbyte) = reader.read::<u8>((bitset_ptr + u64::from(idx >> 3)) as usize) else {
                continue;
            };
            if (bbyte & (1u8 << (idx & 7))) == 0 {
                continue;
            }
            let Some(mi) =
                reader.read::<u64>((array_ptr + u64::from(idx) * u64::from(stride)) as usize)
            else {
                continue;
            };
            if mi < 0x10000 {
                continue;
            }
            let Some(type_byte) = reader.read::<u8>((mi + rvas.model_info_type_byte) as usize)
            else {
                continue;
            };
            // `MI_TYPE_VEHICLE == 5` (low 3 bits of `CBaseModelInfo + 0x99`).
            if (type_byte & 7) != 5 {
                continue;
            }
            let veh_type = reader
                .read::<u8>((mi + rvas.model_info_veh_type) as usize)
                .unwrap_or(0);
            raw_vehs.push((mi, hash64, veh_type));
            if raw_vehs.len() >= 4096 {
                break;
            }
        }
        if raw_vehs.len() >= 4096 || visited > 2_000_000 {
            break;
        }
    }

    // Dynamically resolve real vehicle Make + Model names via live `theText::GetByHash`!
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    let mut cal_offs: Vec<(usize, usize, usize)> = Vec::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() && !raw_vehs.is_empty() {
        let sample_ptrs: Vec<u64> = raw_vehs.iter().take(16).map(|&(mi, _, _)| mi).collect();
        cal_offs = calibrate_struct_text_offsets(&mut reader, &sample_ptrs, 0x380);
        let mut batch_hashes: Vec<u32> = Vec::with_capacity(raw_vehs.len() * 4);
        for &(mi, hash64, _) in &raw_vehs {
            let lo32 = hash64 as u32;
            let hi32 = (hash64 >> 32) as u32;
            if is_plausible_text_hash(lo32) {
                batch_hashes.push(lo32);
            }
            if is_plausible_text_hash(hi32) {
                batch_hashes.push(hi32);
            }
            for &(off, _, _) in &cal_offs {
                if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    batch_hashes.push(h);
                }
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&batch_hashes);
    }

    let mut named_count = 0usize;
    let mut out = Vec::<CheatVehicleEntry>::with_capacity(raw_vehs.len());
    for (mi, hash64, veh_type) in raw_vehs {
        let category = vehicle_type_category(veh_type).to_owned();
        let builtin_match = rvas
            .builtin_vehicles
            .iter()
            .find(|v| v.hash64 == hash64)
            .map(|v| v.name.clone());

        // Prefer calibrated `(model, make)` text hashes from `CVehicleModelInfo`, then hash64 halves!
        let mut resolved_parts: Vec<String> = Vec::new();
        for &(off, _, _) in &cal_offs {
            if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                && let Some(s) = text_map.get(&h)
                && !resolved_parts.iter().any(|p| p.eq_ignore_ascii_case(s))
            {
                resolved_parts.push(s.clone());
            }
        }
        let live_name = if resolved_parts.len() >= 2 {
            // Put shorter/manufacturer name first (`Make Model`), keeping model name prominent.
            let model = &resolved_parts[0];
            let make = &resolved_parts[1];
            if model.to_ascii_lowercase().contains(&make.to_ascii_lowercase()) {
                Some(model.clone())
            } else if make.to_ascii_lowercase().contains(&model.to_ascii_lowercase()) {
                Some(make.clone())
            } else {
                Some(format!("{make} {model}"))
            }
        } else if let Some(single) = resolved_parts.into_iter().next() {
            Some(single)
        } else {
            text_map
                .get(&(hash64 as u32))
                .or_else(|| text_map.get(&((hash64 >> 32) as u32)))
                .cloned()
        };

        let db_name = crate::names::lookup_vehicle(hash64);
        let (name, has_display_name) = if let Some(real_name) = live_name {
            named_count += 1;
            (real_name, true)
        } else if let Some(db) = db_name.clone() {
            named_count += 1;
            (db, true)
        } else if let Some(inline) = try_read_inline_vehicle_name(&mut reader, mi) {
            named_count += 1;
            (inline, true)
        } else if let Some(bname) = builtin_match {
            let named = !bname.contains("[0x");
            if named {
                named_count += 1;
            }
            (bname, named)
        } else {
            let short = match veh_type {
                0 => "Car",
                1 => "Plane",
                2 => "Quad",
                5 => "Heli",
                6 => "Blimp",
                7 => "Bike",
                8 => "Cycle",
                9..=11 => "Boat",
                12..=14 => "Train",
                _ => "Vehicle",
            };
            (
                format!("{short} #{:03} [0x{:08X}]", out.len() + 1, (hash64 >> 32) as u32),
                false,
            )
        };
        let model_name = db_name
            .filter(|d| !d.eq_ignore_ascii_case(&name))
            .unwrap_or_default();
        out.push(CheatVehicleEntry {
            name,
            model_name,
            category,
            has_display_name,
            hash64,
        });
    }

    let offs_desc: Vec<String> = cal_offs
        .iter()
        .map(|&(o, h, u)| format!("+0x{o:x}({h}h/{u}u)"))
        .collect();
    append_name_scan_diag(&format!(
        "veh_named={named_count}/{} offs=[{}]",
        out.len(),
        offs_desc.join(",")
    ));

    out.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then_with(|| b.has_display_name.cmp(&a.has_display_name))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.hash64.cmp(&b.hash64))
    });
    out
}

/// Pure helper validating a `CBlip` raw struct buffer using disassembly-verified offsets:
/// - `+0x20`: `[f32; 4]` world position `(x, y, z, w)`
/// - `+0xb0`: `u16` route/waypoint flags (`0x0400` = active GPS/waypoint route)
/// - `+0xc1`: `u8` `eBlipState` (`> 3` = active/valid blip)
/// - `+0x110`: `u64` attached `CEntity*` (`0` = unattached map pin / waypoint)
#[inline]
pub fn read_cblip_pos_and_flags(blip_addr: usize) -> Option<([f32; 3], u16, bool)> {
    if blip_addr < 0x10000 {
        return None;
    }
    let state = safe_read::<u8>(blip_addr + 0xc1)?;
    if state <= 3 {
        return None;
    }
    let v = safe_read::<[f32; 4]>(blip_addr + 0x20)?;
    if !v[0].is_finite()
        || !v[1].is_finite()
        || !v[2].is_finite()
        || v[0].abs() >= 20_000.0
        || v[1].abs() >= 20_000.0
        || (v[0].abs() <= 1.0 && v[1].abs() <= 1.0)
    {
        return None;
    }
    let bflags = safe_read::<u16>(blip_addr + 0xb0).unwrap_or(0);
    let attached = safe_read::<u64>(blip_addr + 0x110).unwrap_or(0) > 0x10000;
    Some(([v[0], v[1], v[2]], bflags, attached))
}

/// Reads all valid Pause-Map Point-of-Interest markers (`ADD MARKER`) from the read-only
/// `g_map_marker_mgr` Swiss-table using `FastSafeReader` (works identically paused or unpaused!).
/// Scans every `0..count` entry in every occupied bucket so newly added markers with recycled
/// lower `blip_id`s are never shadowed by older markers.
pub fn read_pausemap_poi_markers_all(base: u64, rvas: &RvaTable) -> Vec<(u32, [f32; 3])> {
    let mut out = Vec::new();
    if !rvas.loaded
        || rvas.g_map_marker_mgr == 0
        || rvas.map_marker_groups_count_off == 0
        || rvas.map_marker_groups_ptr_off == 0
        || rvas.map_marker_group_stride == 0
        || rvas.map_marker_bucket_stride == 0
        || rvas.map_marker_entry_stride < 20
        || rvas.map_marker_count_off == 0
        || rvas.map_marker_max_entries == 0
    {
        return out;
    }
    let mut reader = FastSafeReader::new();
    let Some(mgr_addr) = base.checked_add(rvas.g_map_marker_mgr) else {
        return out;
    };
    let Some(mgr) = reader.read::<u64>(mgr_addr as usize) else {
        return out;
    };
    if mgr <= 0x10000 {
        return out;
    }
    let Some(group_count) =
        reader.read::<u32>((mgr.wrapping_add(rvas.map_marker_groups_count_off)) as usize)
    else {
        return out;
    };
    let Some(groups_ptr) =
        reader.read::<u64>((mgr.wrapping_add(rvas.map_marker_groups_ptr_off)) as usize)
    else {
        return out;
    };
    if group_count == 0 || group_count > 256 || groups_ptr <= 0x10000 {
        return out;
    }
    let g_stride = rvas.map_marker_group_stride;
    let b_stride = rvas.map_marker_bucket_stride;
    let e_off = rvas.map_marker_entries_off;
    let e_stride = rvas.map_marker_entry_stride;
    let cnt_off = rvas.map_marker_count_off;
    let max_cnt = rvas.map_marker_max_entries.min(256) as i32;

    for g in 0..u64::from(group_count) {
        let Some(group) = groups_ptr.checked_add(g.checked_mul(g_stride).unwrap_or(u64::MAX)) else {
            break;
        };
        let Some(ctrl) = reader.read::<[u8; 16]>(group as usize) else {
            continue;
        };
        for j in 0..16u64 {
            if (ctrl[j as usize] & 0x80) != 0 {
                continue; // empty or deleted Swiss-table slot
            }
            let Some(bucket) = group
                .checked_add(16)
                .and_then(|p| p.checked_add(j.checked_mul(b_stride)?))
            else {
                continue;
            };
            let Some(count) = reader.read::<i32>((bucket.wrapping_add(cnt_off)) as usize) else {
                continue;
            };
            if count <= 0 || count > max_cnt {
                continue;
            }
            for idx in 0..(count as u64) {
                let Some(entry) = bucket
                    .checked_add(e_off)
                    .and_then(|p| p.checked_add(idx.checked_mul(e_stride)?))
                else {
                    continue;
                };
                let Some(v) = reader.read::<[f32; 4]>(entry as usize) else {
                    continue;
                };
                let Some(blip_id) = reader.read::<u32>((entry.wrapping_add(16)) as usize) else {
                    continue;
                };
                if v[0].is_finite()
                    && v[1].is_finite()
                    && v[2].is_finite()
                    && (v[0].abs() > 1.0 || v[1].abs() > 1.0)
                    && v[0].abs() < 20_000.0
                    && v[1].abs() < 20_000.0
                {
                    out.push((blip_id, [v[0], v[1], v[2]]));
                }
            }
        }
    }
    out
}

/// Reads the highest-ID Pause-Map Point-of-Interest marker (`ADD MARKER`) from `g_map_marker_mgr`.
/// Returns `Some((blip_id, [x, y, z]))` for telemetry & live verification.
pub fn read_pausemap_poi_marker_diag(base: u64, rvas: &RvaTable) -> Option<(u32, [f32; 3])> {
    let mut best: Option<(u32, [f32; 3])> = None;
    for (blip_id, pos) in read_pausemap_poi_markers_all(base, rvas) {
        if best.is_none_or(|(prev_id, _)| blip_id >= prev_id) {
            best = Some((blip_id, pos));
        }
    }
    best
}

/// Convenience wrapper returning only the `[x, y, z]` world coordinates of the newest Pause-Map POI pin.
pub fn read_pausemap_poi_marker(base: u64, rvas: &RvaTable) -> Option<[f32; 3]> {
    read_pausemap_poi_marker_diag(base, rvas).map(|(_, pos)| pos)
}

/// Accepts non-zero active flag bytes (`1..=0xFE`), tolerating multi-state engine routing flags
/// (e.g., `2` = route calculated) while rejecting `0` (inactive) and `0xFF` sentinel bytes.
#[inline]
pub fn is_active_flag_byte(v: u8) -> bool {
    v != 0 && v != 0xFF
}

/// Distinct memory source contributing a live waypoint/pin candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WaypointSource {
    PrimaryWaypoint,
    WaypointBlipPtr,
    MapMarker,
    PoiMarker(u32),
    WaypointPin,
    GpsRouteSlot(u8),
    MapPinAlt,
    GpsWaypoint,
    BlipPoolUnattached(u32),
    PrimaryMapBlip,
    BlipPoolAttached(u32),
    MapFocus,
    MapTarget,
}

impl WaypointSource {
    /// Human-readable source label shown in Teleport Options / Waypoint Manager.
    pub const fn label(self) -> &'static str {
        match self {
            Self::PrimaryWaypoint => "Map Waypoint",
            Self::WaypointBlipPtr => "Waypoint Blip",
            Self::MapMarker => "Map Marker",
            Self::PoiMarker(_) => "POI Marker",
            Self::WaypointPin | Self::MapPinAlt => "Map Pin",
            Self::GpsRouteSlot(_) => "GPS Route",
            Self::GpsWaypoint => "GPS Objective",
            Self::BlipPoolUnattached(_) => "Map Blip",
            Self::PrimaryMapBlip => "Primary Blip",
            Self::BlipPoolAttached(_) => "GPS Target",
            Self::MapFocus => "Map Focus",
            Self::MapTarget => "Map Cursor",
        }
    }

    /// True for explicit player/GPS waypoints & markers (false for cursor/focus hover fallbacks).
    pub const fn is_explicit(self) -> bool {
        !matches!(self, Self::MapFocus | Self::MapTarget)
    }

    /// True when this source represents a player-placed map waypoint/pin rather than a scripted objective.
    pub const fn is_player_map(self) -> bool {
        !matches!(self, Self::GpsWaypoint | Self::BlipPoolAttached(_))
    }

    /// Canonical tie-breaking priority (lower = higher priority when multiple slots change together).
    const fn priority(self) -> u8 {
        match self {
            Self::PrimaryWaypoint => 0,
            Self::WaypointBlipPtr => 1,
            Self::MapMarker => 2,
            Self::PoiMarker(_) => 3,
            Self::WaypointPin => 4,
            Self::GpsRouteSlot(_) => 5,
            Self::MapPinAlt => 6,
            Self::GpsWaypoint => 7,
            Self::BlipPoolUnattached(_) => 8,
            Self::PrimaryMapBlip => 9,
            Self::BlipPoolAttached(_) => 10,
            Self::MapFocus => 11,
            Self::MapTarget => 12,
        }
    }

    /// Secondary deterministic tie-breaker for initial uninitialized reads (higher wins for POI IDs).
    const fn tie_id(self) -> u32 {
        match self {
            Self::PoiMarker(id) => id,
            _ => 0,
        }
    }
}

/// One live waypoint candidate read from game memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaypointCandidate {
    pub source: WaypointSource,
    pub pos: [f32; 3],
}

/// Selected active waypoint with its originating source metadata.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaypointSelection {
    pub pos: [f32; 3],
    pub is_player_map: bool,
    pub source: WaypointSource,
}

/// Pure, recency-aware multi-source waypoint resolver.
///
/// Tracks `(pos, changed_seq)` for every active memory source across polls so a newly placed or
/// moved waypoint in ANY source immediately wins over stale coordinates left behind in a
/// higher-priority slot (or left sitting at a previously teleported coordinate).
#[derive(Default)]
pub struct WaypointTracker {
    base: u64,
    seq: u64,
    initialized: bool,
    seen: std::collections::HashMap<WaypointSource, ([f32; 3], u64)>,
    last_teleported_xy: Option<[f32; 2]>,
}

impl WaypointTracker {
    pub fn reset(&mut self) {
        self.base = 0;
        self.seq = 0;
        self.initialized = false;
        self.seen.clear();
        self.last_teleported_xy = None;
    }

    pub fn mark_teleported(&mut self, xy: [f32; 2]) {
        if xy[0].is_finite() && xy[1].is_finite() {
            self.last_teleported_xy = Some(xy);
        }
    }

    pub fn update(
        &mut self,
        base: u64,
        candidates: &[WaypointCandidate],
        _player_xy: Option<[f32; 2]>,
    ) -> Option<WaypointSelection> {
        if self.base != base {
            self.reset();
            self.base = base;
        }
        self.seq = self.seq.wrapping_add(1).max(1);
        let cur_seq = self.seq;

        let mut next_seen = std::collections::HashMap::with_capacity(candidates.len());
        let mut any_explicit_changed = false;
        for c in candidates {
            let changed_seq = if !self.initialized {
                cur_seq
            } else if let Some(&(prev_pos, prev_seq)) = self.seen.get(&c.source) {
                let moved = (c.pos[0] - prev_pos[0]).hypot(c.pos[1] - prev_pos[1]) > 2.0;
                if moved {
                    if c.source.is_explicit() {
                        any_explicit_changed = true;
                    }
                    cur_seq
                } else {
                    prev_seq
                }
            } else {
                if c.source.is_explicit() {
                    any_explicit_changed = true;
                }
                cur_seq
            };
            next_seen.insert(c.source, (c.pos, changed_seq));
        }

        // If the user placed/moved an explicit waypoint far from the last teleported spot,
        // keep `last_teleported_xy` strictly to deprioritize any stale slot still stuck there;
        // if no slot remains near `last_teleported_xy`, clear the latch cleanly.
        if let Some([tx, ty]) = self.last_teleported_xy {
            let any_near_tp = candidates
                .iter()
                .filter(|c| c.source.is_explicit())
                .any(|c| (c.pos[0] - tx).hypot(c.pos[1] - ty) < 15.0);
            if !any_near_tp {
                self.last_teleported_xy = None;
            }
        }
        let _ = any_explicit_changed;

        self.seen = next_seen;
        self.initialized = true;

        let is_stale_tp = |pos: [f32; 3]| -> bool {
            self.last_teleported_xy
                .is_some_and(|[tx, ty]| (pos[0] - tx).hypot(pos[1] - ty) < 15.0)
        };

        let pick_best = |want_explicit: bool| -> Option<WaypointSelection> {
            let mut best: Option<(WaypointCandidate, bool, u64)> = None;
            for &c in candidates {
                if c.source.is_explicit() != want_explicit {
                    continue;
                }
                let stale = is_stale_tp(c.pos);
                let c_seq = self.seen.get(&c.source).map_or(0, |&(_, s)| s);
                let better = match best {
                    None => true,
                    Some((b, b_stale, b_seq)) => {
                        // 1. Fresh (not stuck at last-teleported spot) beats stale.
                        if stale != b_stale {
                            !stale
                        // 2. Most recently placed or moved source beats older static sources.
                        } else if c_seq != b_seq {
                            c_seq > b_seq
                        // 3. Same-tick tie-breaker: canonical source priority (PrimaryWaypoint first).
                        } else if c.source.priority() != b.source.priority() {
                            c.source.priority() < b.source.priority()
                        // 4. Initial-read tie-breaker for POI markers: higher blip_id first.
                        } else {
                            c.source.tie_id() > b.source.tie_id()
                        }
                    }
                };
                if better {
                    best = Some((c, stale, c_seq));
                }
            }
            best.map(|(c, _, _)| WaypointSelection {
                pos: c.pos,
                is_player_map: c.source.is_player_map(),
                source: c.source,
            })
        };

        pick_best(true).or_else(|| pick_best(false))
    }
}

static WAYPOINT_TRACKER: std::sync::Mutex<Option<WaypointTracker>> = std::sync::Mutex::new(None);

/// Records that the player just teleported to `xy` so any stale memory slot stuck at that
/// coordinate automatically yields to newly placed waypoints in other slots.
pub fn mark_waypoint_teleported(xy: [f32; 2]) {
    if let Ok(mut g) = WAYPOINT_TRACKER.lock() {
        g.get_or_insert_with(WaypointTracker::default).mark_teleported(xy);
    }
}

/// Resets the global waypoint recency tracker (called on Clear Waypoint or in tests).
pub fn reset_waypoint_tracker() {
    if let Ok(mut g) = WAYPOINT_TRACKER.lock()
        && let Some(t) = g.as_mut()
    {
        t.reset();
    }
}

/// Collects all currently active waypoint/pin/POI/GPS/blip candidates from game memory.
fn collect_waypoint_candidates(
    base: u64,
    rvas: &RvaTable,
) -> (Vec<WaypointCandidate>, Option<[f32; 2]>) {
    let mut out = Vec::with_capacity(12);
    let valid_xy = |v: [f32; 4]| -> bool {
        v[0].is_finite()
            && v[1].is_finite()
            && v[2].is_finite()
            && v[0].abs() < 20_000.0
            && v[1].abs() < 20_000.0
            && (v[0].abs() > 1.0 || v[1].abs() > 1.0)
    };
    let player_xy = if rvas.local_player_ped != 0
        && let Some(ped) = safe_read::<u64>((base + rvas.local_player_ped) as usize)
        && ped > 0x10000
    {
        read_entity_basis_and_pos(ped, rvas).map(|(_, _, _, p)| [p[0], p[1]])
    } else {
        None
    };

    // 1. Primary Pause Map Waypoint (`waypoint_active` != 0/0xFF -> `waypoint_pos`)
    if rvas.waypoint_active != 0
        && rvas.waypoint_pos != 0
        && safe_read::<u8>((base + rvas.waypoint_active) as usize).is_some_and(is_active_flag_byte)
        && let Some(v) = safe_read::<[f32; 4]>((base + rvas.waypoint_pos) as usize)
        && valid_xy(v)
    {
        out.push(WaypointCandidate {
            source: WaypointSource::PrimaryWaypoint,
            pos: [v[0], v[1], v[2]],
        });
    }
    // 2. Active Waypoint Blip Pointer (`eBlipState[+0xc1] > 3` -> coords at `+0x20`)
    if rvas.waypoint_blip_ptr != 0
        && let Some(blip) = safe_read::<u64>((base + rvas.waypoint_blip_ptr) as usize)
        && let Some((pos, _, _)) = read_cblip_pos_and_flags(blip as usize)
    {
        out.push(WaypointCandidate {
            source: WaypointSource::WaypointBlipPtr,
            pos,
        });
    }
    // 3. Pause Menu Map Marker / PlayerMarker Pin (`map_marker_active_id != 0` -> `map_marker_pos`)
    if rvas.map_marker_active_id != 0
        && rvas.map_marker_pos != 0
        && safe_read::<u32>((base + rvas.map_marker_active_id) as usize).unwrap_or(0) != 0
        && let Some(v) = safe_read::<[f32; 4]>((base + rvas.map_marker_pos) as usize)
        && valid_xy(v)
    {
        out.push(WaypointCandidate {
            source: WaypointSource::MapMarker,
            pos: [v[0], v[1], v[2]],
        });
    }
    // 4. All Pause-Map `ADD MARKER (X)` POI entries from `g_map_marker_mgr` Swiss-table
    for (blip_id, pos) in read_pausemap_poi_markers_all(base, rvas) {
        out.push(WaypointCandidate {
            source: WaypointSource::PoiMarker(blip_id),
            pos,
        });
    }
    // 5. Portal / Secondary User-Placed Map Pin (`waypoint_pin_active` -> `waypoint_pin_pos`)
    if rvas.waypoint_pin_active != 0
        && rvas.waypoint_pin_pos != 0
        && safe_read::<u8>((base + rvas.waypoint_pin_active) as usize)
            .is_some_and(is_active_flag_byte)
        && let Some(v) = safe_read::<[f32; 4]>((base + rvas.waypoint_pin_pos) as usize)
        && valid_xy(v)
    {
        out.push(WaypointCandidate {
            source: WaypointSource::WaypointPin,
            pos: [v[0], v[1], v[2]],
        });
    }
    // 6. GPS Route Slots 0 & 1 (`gps_route_slots_base`, `+0x1d0`, `gps_route_slot0/1`)
    let slot1_derived = if rvas.gps_route_slots_base != 0 {
        rvas.gps_route_slots_base.saturating_add(0x1d0)
    } else {
        0
    };
    let mut seen_slot_rvas = [0u64; 4];
    let mut seen_slot_n = 0usize;
    for (slot_idx, slot_rva) in [
        rvas.gps_route_slots_base,
        slot1_derived,
        rvas.gps_route_slot0,
        rvas.gps_route_slot1,
    ]
    .into_iter()
    .enumerate()
    {
        if slot_rva == 0 || seen_slot_rvas[..seen_slot_n].contains(&slot_rva) {
            continue;
        }
        seen_slot_rvas[seen_slot_n] = slot_rva;
        seen_slot_n += 1;
        if safe_read::<u8>((base + slot_rva) as usize).is_some_and(is_active_flag_byte) {
            for off in [0x10u64, 0x20] {
                if let Some(v) = safe_read::<[f32; 4]>((base + slot_rva + off) as usize)
                    && valid_xy(v)
                {
                    out.push(WaypointCandidate {
                        source: WaypointSource::GpsRouteSlot(slot_idx as u8),
                        pos: [v[0], v[1], v[2]],
                    });
                    break;
                }
            }
        }
    }
    // 7. Alternate Map Menu Pin (`map_pin_alt_active`) & Legacy / Scripted GPS Waypoint
    if rvas.map_pin_alt_active != 0
        && rvas.map_pin_alt_pos != 0
        && safe_read::<u8>((base + rvas.map_pin_alt_active) as usize)
            .is_some_and(is_active_flag_byte)
        && let Some(v) = safe_read::<[f32; 4]>((base + rvas.map_pin_alt_pos) as usize)
        && valid_xy(v)
    {
        out.push(WaypointCandidate {
            source: WaypointSource::MapPinAlt,
            pos: [v[0], v[1], v[2]],
        });
    }
    if rvas.gps_waypoint_active != 0
        && rvas.gps_waypoint_pos != 0
        && safe_read::<u8>((base + rvas.gps_waypoint_active) as usize)
            .is_some_and(is_active_flag_byte)
        && let Some(v) = safe_read::<[f32; 4]>((base + rvas.gps_waypoint_pos) as usize)
        && valid_xy(v)
    {
        out.push(WaypointCandidate {
            source: WaypointSource::GpsWaypoint,
            pos: [v[0], v[1], v[2]],
        });
    }
    // 8. Live `g_BlipPool` route-tagged scan: collect ALL valid unattached & attached routed blips
    if rvas.blip_pool != 0
        && let Some(pool) = safe_read::<u64>((base + rvas.blip_pool) as usize)
        && pool > 0x10000
    {
        let mut reader = FastSafeReader::new();
        if let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
            reader.read::<u64>((pool + rvas.pool_storage) as usize),
            reader.read::<u32>((pool + rvas.pool_elem_size) as usize),
            reader.read::<u32>((pool + rvas.pool_max_count) as usize),
            reader.read::<u64>((pool + rvas.pool_flags) as usize),
        ) && storage > 0x10000
            && flags_ptr > 0x10000
            && (0xA0..=4096).contains(&elem_size)
            && (1..=16_384).contains(&max_count)
        {
            let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
            for i in 0..u64::from(max_count) {
                let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
                    break;
                };
                if valid_mask != 0 {
                    if (fl & valid_mask) != valid_mask {
                        continue;
                    }
                } else if fl == 0 {
                    continue;
                }
                let blip = storage + i * u64::from(elem_size);
                let state = reader.read::<u8>((blip + 0xc1) as usize).unwrap_or(0);
                if state <= 3 {
                    continue;
                }
                let bflags = reader.read::<u16>((blip + 0xb0) as usize).unwrap_or(0);
                if (bflags & 0x0400) == 0 {
                    continue;
                }
                if let Some(v) = reader.read::<[f32; 4]>((blip + 0x20) as usize)
                    && valid_xy(v)
                {
                    let attached =
                        reader.read::<u64>((blip + 0x110) as usize).unwrap_or(0) > 0x10000;
                    out.push(WaypointCandidate {
                        source: if attached {
                            WaypointSource::BlipPoolAttached(i as u32)
                        } else {
                            WaypointSource::BlipPoolUnattached(i as u32)
                        },
                        pos: [v[0], v[1], v[2]],
                    });
                }
            }
        }
    }
    // 9. Primary Map Blip Pointer (`+0x20`)
    if rvas.primary_map_blip_ptr != 0
        && let Some(blip) = safe_read::<u64>((base + rvas.primary_map_blip_ptr) as usize)
        && let Some((pos, _, _)) = read_cblip_pos_and_flags(blip as usize)
    {
        out.push(WaypointCandidate {
            source: WaypointSource::PrimaryMapBlip,
            pos,
        });
    }
    // 10. Pause Map Focus / Target Cursor (fallback only when no explicit waypoint/pin exists!)
    let far_from_player = |v: [f32; 4]| -> bool {
        if let Some([px, py]) = player_xy {
            (v[0] - px).hypot(v[1] - py) > 5.0
        } else {
            true
        }
    };
    if rvas.map_focus_priority != 0
        && rvas.map_focus_pos != 0
        && safe_read::<i32>((base + rvas.map_focus_priority) as usize).unwrap_or(0) > 0
        && let Some(v) = safe_read::<[f32; 4]>((base + rvas.map_focus_pos) as usize)
        && valid_xy(v)
        && far_from_player(v)
    {
        out.push(WaypointCandidate {
            source: WaypointSource::MapFocus,
            pos: [v[0], v[1], v[2]],
        });
    }
    if rvas.map_target_mode != 0
        && rvas.map_target_pos != 0
        && safe_read::<i32>((base + rvas.map_target_mode) as usize) == Some(2)
        && let Some(v) = safe_read::<[f32; 4]>((base + rvas.map_target_pos) as usize)
        && valid_xy(v)
        && far_from_player(v)
    {
        out.push(WaypointCandidate {
            source: WaypointSource::MapTarget,
            pos: [v[0], v[1], v[2]],
        });
    }
    (out, player_xy)
}

/// Safely reads the player's most recently placed/moved active waypoint across all 11 engine
/// memory sources, returning both coordinates and source metadata.
pub fn read_active_waypoint_detailed(base: u64, rvas: &RvaTable) -> Option<WaypointSelection> {
    if base == 0 || !rvas.loaded {
        return None;
    }
    let (candidates, player_xy) = collect_waypoint_candidates(base, rvas);
    let mut g = WAYPOINT_TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(WaypointTracker::default)
        .update(base, &candidates, player_xy)
}

/// Safely reads the player's active Pause Map Waypoint, Map Pin, GPS route slot,
/// scripted GPS objective, or live `g_BlipPool` route-tagged blip using the recency-aware tracker.
/// Returns `(world_xyz, is_player_map_waypoint)`.
pub fn read_active_waypoint(base: u64, rvas: &RvaTable) -> Option<([f32; 3], bool)> {
    read_active_waypoint_detailed(base, rvas).map(|sel| (sel.pos, sel.is_player_map))
}

/// Scans `g_BlipPool` for the nearest active world Map Blip / Venue POI (skipping blips right on
/// top of the player `< 25m` and route-tagged waypoint blips `(flags & 0x0400) != 0`).
pub fn find_nearest_poi_blip(base: u64, rvas: &RvaTable, origin: [f32; 3]) -> Option<[f32; 3]> {
    if base == 0 || !rvas.loaded || rvas.blip_pool == 0 {
        return None;
    }
    let pool = safe_read::<u64>((base + rvas.blip_pool) as usize)?;
    if pool < 0x10000 {
        return None;
    }
    let mut reader = FastSafeReader::new();
    let (storage, elem_size, max_count, flags_ptr) = (
        reader.read::<u64>((pool + rvas.pool_storage) as usize)?,
        reader.read::<u32>((pool + rvas.pool_elem_size) as usize)?,
        reader.read::<u32>((pool + rvas.pool_max_count) as usize)?,
        reader.read::<u64>((pool + rvas.pool_flags) as usize)?,
    );
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(0xA0..=4096).contains(&elem_size)
        || !(1..=16_384).contains(&max_count)
    {
        return None;
    }
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    let mut best: Option<(f32, [f32; 3])> = None;
    for i in 0..u64::from(max_count) {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let blip = storage + i * u64::from(elem_size);
        let state = reader.read::<u8>((blip + 0xc1) as usize).unwrap_or(0);
        if state <= 3 {
            continue;
        }
        let bflags = reader.read::<u16>((blip + 0xb0) as usize).unwrap_or(0);
        if (bflags & 0x0400) != 0 {
            continue;
        }
        let Some(v) = reader.read::<[f32; 4]>((blip + 0x20) as usize) else {
            continue;
        };
        if !v[0].is_finite()
            || !v[1].is_finite()
            || !v[2].is_finite()
            || v[0].abs() >= 20_000.0
            || v[1].abs() >= 20_000.0
            || (v[0].abs() <= 1.0 && v[1].abs() <= 1.0)
        {
            continue;
        }
        let dist = (v[0] - origin[0]).hypot(v[1] - origin[1]);
        if dist < 25.0 || dist > 15_000.0 {
            continue;
        }
        if best.is_none_or(|(bd, _)| dist < bd) {
            best = Some((dist, [v[0], v[1], v[2]]));
        }
    }
    best.map(|(_, p)| p)
}

/// Queries the title's lock-free World HeightMap (streamed high-res tile with always-resident
/// low-res global fallback) for the exact terrain/surface height at any `(x, y)` on the map.
pub fn query_world_height_at_xy(base: u64, rvas: &RvaTable, x: f32, y: f32) -> Option<f32> {
    if base == 0 || !rvas.loaded || rvas.fn_get_world_height_at_xy == 0 {
        return None;
    }
    if !x.is_finite() || !y.is_finite() || x.abs() >= 60_000.0 || y.abs() >= 60_000.0 {
        return None;
    }
    // SAFETY: verified pure 2-float Win64 ABI `(x: f32, y: f32) -> f32` heightmap sampler.
    let get_h: extern "system" fn(f32, f32) -> f32 =
        unsafe { std::mem::transmute((base + rvas.fn_get_world_height_at_xy) as usize) };
    let h = get_h(x, y);
    if h.is_finite() && (-30.0..=1500.0).contains(&h) {
        Some(h)
    } else {
        None
    }
}

/// Resolves a guaranteed-safe above-ground Z elevation for any 2D/3D waypoint `(x, y, z)`.
/// Rejects negative/sentinel Z values (e.g. `0.0` or `-200.0` from 2D pause-map pins) and
/// combines the always-resident World HeightMap with nearby streamed ground entities.
pub fn resolve_safe_waypoint_z(base: u64, rvas: &RvaTable, wp: [f32; 3], fallback_z: f32) -> f32 {
    let hm_z = query_world_height_at_xy(base, rvas, wp[0], wp[1]);
    let probe_ref_z = hm_z.unwrap_or(fallback_z);
    let local_z = probe_ground_z_near_xy_opt(base, rvas, wp[0], wp[1], probe_ref_z);

    // If the waypoint carries an explicit positive 3D elevation (e.g. landmark or mission objective)
    // that isn't buried under the world heightmap, honor it directly with small clearance.
    if (2.0..=800.0).contains(&wp[2]) {
        if let Some(hz) = hm_z {
            if wp[2] >= hz - 2.0 {
                return wp[2] + 1.2;
            }
            return hz.max(1.5) + 2.2;
        }
        return wp[2] + 1.2;
    }

    // 2D pause-map waypoint (Z == 0.0 or negative sentinel): prefer live ground entities if
    // already streamed near (x, y), floored by the global World HeightMap so we NEVER clip underground!
    match (local_z, hm_z) {
        (Some(lz), Some(hz)) => {
            if lz >= hz - 3.5 {
                lz.max(1.5)
            } else {
                hz.max(1.5) + 2.2
            }
        }
        (None, Some(hz)) => hz.max(1.5) + 2.2,
        (Some(lz), None) => lz.max(1.5),
        (None, None) => fallback_z.clamp(15.0, 90.0),
    }
}

/// 100% safe, read-only, page-cached `VirtualQuery` walk of `g_ModelInfoHashTable` to discover
/// real `MI_TYPE_BASE` (`(type_byte & 7) == 1`) props for the live Object Spooner!
pub fn scan_live_prop_catalog(base: u64, rvas: &RvaTable) -> Vec<PropCatalogEntry> {
    if base == 0
        || !rvas.loaded
        || rvas.model_info_bitset == 0
        || rvas.model_info_array == 0
        || rvas.model_info_stride == 0
        || rvas.model_info_buckets == 0
        || rvas.model_info_bucket_count == 0
    {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let Some(bucket_count) = reader.read::<u32>((base + rvas.model_info_bucket_count) as usize)
    else {
        return Vec::new();
    };
    let Some(bitset_ptr) = reader.read::<u64>((base + rvas.model_info_bitset) as usize) else {
        return Vec::new();
    };
    let Some(array_ptr) = reader.read::<u64>((base + rvas.model_info_array) as usize) else {
        return Vec::new();
    };
    let Some(stride) = reader.read::<u32>((base + rvas.model_info_stride) as usize) else {
        return Vec::new();
    };
    if bucket_count == 0
        || bucket_count > 16_384
        || bitset_ptr < 0x10000
        || array_ptr < 0x10000
        || !(8..=128).contains(&stride)
    {
        return Vec::new();
    }

    let mut seen = std::collections::HashSet::<u64>::with_capacity(512);
    // Track `(mi_ptr, hash64, is_world, inline_name, aabb_extents)` so we can calibrate `.gxt2`
    // text offsets and classify spawnable props by human-scale bounding box!
    let mut loaded_raw: Vec<(u64, u64, bool, Option<String>, Option<[f32; 3]>)> =
        Vec::with_capacity(64);
    let mut table_raw: Vec<(u64, u64, bool, Option<String>, Option<[f32; 3]>)> =
        Vec::with_capacity(256);

    let read_model_extents = |reader: &mut FastSafeReader, mi: u64| -> Option<[f32; 3]> {
        let bmin = reader.read::<[f32; 4]>((mi + 0x30) as usize)?;
        let bmax = reader.read::<[f32; 4]>((mi + 0x40) as usize)?;
        let dx = bmax[0] - bmin[0];
        let dy = bmax[1] - bmin[1];
        let dz = bmax[2] - bmin[2];
        if dx.is_finite()
            && dy.is_finite()
            && dz.is_finite()
            && dx > 0.02
            && dy > 0.02
            && dz > 0.02
            && dx < 500.0
            && dy < 500.0
            && dz < 500.0
        {
            Some([dx, dy, dz])
        } else {
            None
        }
    };

    // 1. Prioritize ALREADY-LOADED live `CObject*` models from `g_ObjectPool` (`[obj+0x20] -> CBaseModelInfo* -> [+0x60] = hash64`).
    // These are guaranteed valid, stream-ready dynamic/world props rather than static map buildings!
    if rvas.object_pool != 0
        && let Some(pool) = reader.read::<u64>((base + rvas.object_pool) as usize)
        && pool > 0x10000
        && let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
            reader.read::<u64>((pool + rvas.pool_storage) as usize),
            reader.read::<u32>((pool + rvas.pool_elem_size) as usize),
            reader.read::<u32>((pool + rvas.pool_max_count) as usize),
            reader.read::<u64>((pool + rvas.pool_flags) as usize),
        )
        && storage > 0x10000
        && flags_ptr > 0x10000
        && (64..=8192).contains(&elem_size)
        && (1..=32_768).contains(&max_count)
    {
        let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
        for i in 0..max_count as u64 {
            let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
                break;
            };
            if valid_mask != 0 {
                if (fl & valid_mask) != valid_mask {
                    continue;
                }
            } else if fl == 0 {
                continue;
            }
            let obj = storage + i * u64::from(elem_size);
            // Only prioritize live world `CObject*` instances that actually have an active drawable
            // (`draw_handler != 0`) so Spooner never picks invisible script/collision markers first!
            if rvas.entity_draw_handler != 0
                && reader
                    .read::<u64>((obj + rvas.entity_draw_handler) as usize)
                    .unwrap_or(0)
                    <= 0x10000
            {
                continue;
            }
            let Some(mi) = reader.read::<u64>((obj + 0x20) as usize) else {
                continue;
            };
            if mi < 0x10000 {
                continue;
            }
            let Some(type_byte) = reader.read::<u8>((mi + rvas.model_info_type_byte) as usize)
            else {
                continue;
            };
            if (type_byte & 7) != 1 {
                continue;
            }
            let Some(hash64) = reader.read::<u64>((mi + 0x60) as usize) else {
                continue;
            };
            if hash64 == 0 || !seen.insert(hash64) {
                continue;
            }
            let inline_name = try_read_inline_vehicle_name(&mut reader, mi);
            let extents = read_model_extents(&mut reader, mi);
            // Skip gigantic building shells (`> 14m`) from the top of the Spooner list.
            if let Some(ext) = extents
                && ext[0].max(ext[1]).max(ext[2]) > 14.0
            {
                continue;
            }
            loaded_raw.push((mi, hash64, true, inline_name, extents));
            if loaded_raw.len() >= 128 {
                break;
            }
        }
        // Sort live drawable world props so clearly visible human-scale solid props (furniture,
        // crates, planters, tables, barrels: 0.65m..4.5m max dim & >= 0.15m thickness) always
        // appear first in Spooner instead of tiny clutter or zero-AABB helper props!
        loaded_raw.sort_by(|a, b| {
            let score = |ext: Option<[f32; 3]>| -> (u8, i32) {
                match ext {
                    Some(e) => {
                        let max_d = e[0].max(e[1]).max(e[2]);
                        let min_d = e[0].min(e[1]).min(e[2]);
                        if (0.65..=4.5).contains(&max_d) && min_d >= 0.15 {
                            // Ideal visible prop around ~1.6m tall/wide first!
                            (0, ((max_d - 1.6).abs() * 100.0) as i32)
                        } else if (0.35..=8.0).contains(&max_d) && min_d >= 0.08 {
                            (1, ((max_d - 1.6).abs() * 100.0) as i32)
                        } else {
                            (2, (max_d * 100.0) as i32)
                        }
                    }
                    None => (3, 0),
                }
            };
            score(a.4).cmp(&score(b.4))
        });
    }

    let buckets_base = base + rvas.model_info_buckets;
    let mut visited = 0usize;

    for b in 0..bucket_count as u64 {
        let b_addr = buckets_base + b * 0x58;
        let Some(cnt) = reader.read::<u32>((b_addr + 0x0c) as usize) else {
            continue;
        };
        if cnt == 0 || cnt > 65_536 {
            continue;
        }
        let Some(hashes_ptr) = reader.read::<u64>((b_addr + 0x10) as usize) else {
            continue;
        };
        let Some(ids_ptr) = reader.read::<u64>((b_addr + 0x20) as usize) else {
            continue;
        };
        if hashes_ptr < 0x10000 || ids_ptr < 0x10000 {
            continue;
        }

        for i in 0..cnt as u64 {
            visited += 1;
            if visited > 250_000 {
                break;
            }
            let Some(hash64) = reader.read::<u64>((hashes_ptr + i * 8) as usize) else {
                break;
            };
            if hash64 == 0 || !seen.insert(hash64) {
                continue;
            }
            let Some(raw_id) = reader.read::<u32>((ids_ptr + i * 4) as usize) else {
                break;
            };
            let idx = raw_id & 0x3F_FFFF;
            if idx == 0x3F_FFFF {
                continue;
            }
            let Some(bbyte) = reader.read::<u8>((bitset_ptr + u64::from(idx >> 3)) as usize) else {
                continue;
            };
            if (bbyte & (1u8 << (idx & 7))) == 0 {
                continue;
            }
            let Some(mi) =
                reader.read::<u64>((array_ptr + u64::from(idx) * u64::from(stride)) as usize)
            else {
                continue;
            };
            if mi < 0x10000 {
                continue;
            }
            let Some(type_byte) = reader.read::<u8>((mi + rvas.model_info_type_byte) as usize)
            else {
                continue;
            };
            // `MI_TYPE_BASE == 1` (low 3 bits of `CBaseModelInfo + 0x99`).
            if (type_byte & 7) != 1 {
                continue;
            }
            let extents = read_model_extents(&mut reader, mi);
            // Filter out gigantic static building/terrain chunks (`> 18m`) so Spooner lists spawnable props!
            if let Some(ext) = extents
                && ext[0].max(ext[1]).max(ext[2]) > 18.0
            {
                continue;
            }
            let inline_name = try_read_inline_vehicle_name(&mut reader, mi).filter(|s| {
                let lo = s.to_ascii_lowercase();
                s.len() >= 6
                    && (lo.starts_with("prop")
                        || lo.starts_with("p ")
                        || lo.starts_with("v ")
                        || lo.starts_with("xm ")
                        || lo.starts_with("hei ")
                        || lo.starts_with("stt ")
                        || lo.contains(' '))
            });
            table_raw.push((mi, hash64, false, inline_name, extents));
            if table_raw.len() >= 256 {
                break;
            }
        }
        if table_raw.len() >= 256 || visited > 250_000 {
            break;
        }
    }

    loaded_raw.extend(table_raw);
    loaded_raw.truncate(256);

    // Calibrate any `.gxt2` text hash offsets inside `CBaseModelInfo` + probe `hash64` halves!
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    let mut cal_offs: Vec<usize> = Vec::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() && !loaded_raw.is_empty() {
        let sample_ptrs: Vec<u64> = loaded_raw.iter().take(16).map(|r| r.0).collect();
        let cal = calibrate_struct_text_offsets(&mut reader, &sample_ptrs, 0x180);
        cal_offs = cal.into_iter().map(|(off, _, _)| off).collect();
        let mut hashes = Vec::with_capacity(loaded_raw.len() * (2 + cal_offs.len()));
        for &(mi, hash64, _, _, _) in &loaded_raw {
            for &off in &cal_offs {
                if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    hashes.push(h);
                }
            }
            let lo = hash64 as u32;
            let hi = (hash64 >> 32) as u32;
            if is_plausible_text_hash(lo) {
                hashes.push(lo);
            }
            if is_plausible_text_hash(hi) {
                hashes.push(hi);
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&hashes);
    }

    let mut prop_named = 0usize;
    let mut loaded_world = Vec::<PropCatalogEntry>::with_capacity(loaded_raw.len());
    for (idx, (mi, hash64, is_world, inline_name, extents)) in loaded_raw.into_iter().enumerate() {
        let suffix = if is_world { " [World]" } else { "" };
        let mut gxt_name: Option<String> = None;
        for &off in &cal_offs {
            if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                && let Some(s) = text_map.get(&h)
            {
                gxt_name = Some(s.clone());
                break;
            }
        }
        if gxt_name.is_none() {
            gxt_name = text_map
                .get(&(hash64 as u32))
                .or_else(|| text_map.get(&((hash64 >> 32) as u32)))
                .cloned();
        }
        let name = if let Some(real) = gxt_name {
            prop_named += 1;
            format!("{real}{suffix}")
        } else if let Some(n) = inline_name {
            prop_named += 1;
            format!("{n}{suffix}")
        } else if let Some(ext) = extents {
            let max_d = ext[0].max(ext[1]).max(ext[2]);
            let cls = if max_d < 0.65 {
                "Small Prop"
            } else if max_d < 1.85 {
                "Medium Prop"
            } else if max_d < 4.5 {
                "Furniture / Fixture"
            } else {
                "Large Object"
            };
            format!(
                "{cls} ({:.1}x{:.1}m){suffix} [0x{:08X}]",
                ext[0].max(ext[1]),
                ext[2],
                (hash64 >> 32) as u32
            )
        } else if is_world {
            format!("World Prop #{:02} [0x{:08X}]", idx + 1, (hash64 >> 32) as u32)
        } else {
            format!("Prop #{:03} [0x{:08X}]", idx + 1, (hash64 >> 32) as u32)
        };
        loaded_world.push(PropCatalogEntry { name, hash64 });
    }
    append_name_scan_diag(&format!("prop_named={prop_named}/{}", loaded_world.len()));
    loaded_world
}

/// Probes a `CItemInfo` / `CWeaponInfo` block for an inline ASCII identifier name if present.
fn try_read_inline_weapon_name(reader: &mut FastSafeReader, ptr: u64) -> Option<String> {
    let buf = reader.read::<[u8; 0x90]>(ptr as usize)?;
    for off in (0..0x78usize).step_by(4) {
        if !buf[off].is_ascii_alphabetic() {
            continue;
        }
        let mut len = 0usize;
        let mut ok = true;
        while off + len < buf.len() && len < 26 {
            let b = buf[off + len];
            if b == 0 {
                break;
            }
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                len += 1;
            } else {
                ok = false;
                break;
            }
        }
        if ok && (4..=24).contains(&len) && off + len < buf.len() && buf[off + len] == 0 {
            let s = std::str::from_utf8(&buf[off..off + len]).ok()?;
            if s.to_ascii_uppercase().starts_with("WEAPON_")
                || s.to_ascii_uppercase().starts_with("W_")
            {
                return Some(title_case_vehicle_name(s.trim_start_matches("WEAPON_")));
            }
        }
    }
    None
}

/// Safely walks `CInventoryItemCatalog` (`inv_catalog_db`, stride `0x68`) +
/// `CInventoryAwardDatabase` (`inv_item_db`, stride `0x70`) to build a map from
/// `CItemInfo`/`CWeaponInfo` `hash32` -> `(award_hash32, is_free_unconditional)` (`< 2 ms`).
/// Strictly ranks FREE, zero-prerequisite, unconditional, positive-quantity Story Mode awards
/// ahead of paid shop-purchase awards (`cost_cnt > 0` or `prereq_cnt > 0`)!
/// Returns `(award_db_count, catalog_db_count, item_info_hash_to_award)`.
pub fn scan_inv_award_map(
    base: u64,
    rvas: &RvaTable,
) -> (usize, usize, std::collections::HashMap<u32, (u32, bool)>) {
    // Score tuple (lower is better!): (prereq_cnt>0, cost_cnt>0, cond!=0, qty<=0, sub_cnt)
    let mut map = std::collections::HashMap::<u32, (u32, (u8, u8, u8, u8, u16))>::new();
    if base == 0 || !rvas.loaded || rvas.inv_item_db == 0 {
        return (0, 0, std::collections::HashMap::new());
    }
    let mut reader = FastSafeReader::new();

    // 1. Walk `CInventoryItemCatalog` (`[inv_catalog_db]`: array at `+0x58`, count u16 at `+0x60`, stride `0x68`):
    //    `+0x00` = catalog item hash32, `+0x10` = `CItemInfo`/`CWeaponInfo` hash32!
    let mut cat_direct_ok = std::collections::HashSet::<u32>::new();
    let mut item_to_cat_addr = std::collections::HashMap::<u32, u64>::new();
    let mut cat_to_item = std::collections::HashMap::<u32, u32>::new();
    if rvas.inv_catalog_db != 0
        && let Some(cat_db) = reader.read::<u64>((base + rvas.inv_catalog_db) as usize)
        && cat_db > 0x10000
        && let (Some(cat_arr), Some(cat_cnt)) = (
            reader.read::<u64>((cat_db + 0x58) as usize),
            reader.read::<u16>((cat_db + 0x60) as usize),
        )
        && cat_arr > 0x10000
        && cat_cnt > 0
    {
        cat_to_item.reserve(usize::from(cat_cnt));
        for i in 0..u64::from(cat_cnt) {
            let entry = cat_arr + i * 0x68;
            let Some(cat_hash) = reader.read::<u32>(entry as usize) else {
                break;
            };
            let Some(item_info_hash) = reader.read::<u32>((entry + 0x10) as usize) else {
                break;
            };
            let flags18 = reader.read::<u8>((entry + 0x18) as usize).unwrap_or(1);
            if cat_hash != 0 {
                if (flags18 & 1) == 0 {
                    cat_direct_ok.insert(cat_hash);
                }
                item_to_cat_addr.entry(cat_hash).or_insert(entry);
            }
            if cat_hash != 0 && item_info_hash != 0 {
                cat_to_item.insert(cat_hash, item_info_hash);
                item_to_cat_addr.entry(item_info_hash).or_insert(entry);
            }
        }
    }
    let _ = (&cat_direct_ok, &item_to_cat_addr);

    // 2. Walk `CInventoryAwardDatabase` (`[inv_item_db]`: array at `+0x18`, count u16 at `+0x20`, stride `0x70`):
    //    `+0x00` = `award_hash32`, `+0x20` = `sub_records*` (stride `0x30`), `+0x28` = `u16 sub_count`,
    //    `+0x38` = `u16 cost_count`, `+0x58` = `u16 prereq_count`.
    //    Inside each `sub_record`: `+0x00` = `cat_item_hash32`, `+0x08` = `i32 qty`, `+0x0c` = `u32 cond_hash`.
    let mut award_db_count = 0usize;
    if let Some(db_ptr) = reader.read::<u64>((base + rvas.inv_item_db) as usize)
        && db_ptr > 0x10000
        && let (Some(arr_ptr), Some(count)) = (
            reader.read::<u64>((db_ptr + 0x18) as usize),
            reader.read::<u16>((db_ptr + 0x20) as usize),
        )
        && arr_ptr > 0x10000
        && count > 0
    {
        award_db_count = usize::from(count);
        for i in 0..u64::from(count) {
            let entry = arr_ptr + i * 0x70;
            let Some(award_hash) = reader.read::<u32>(entry as usize) else {
                break;
            };
            if award_hash == 0 {
                continue;
            }
            let sub_ptr = reader.read::<u64>((entry + 0x20) as usize).unwrap_or(0);
            let sub_cnt = reader.read::<u16>((entry + 0x28) as usize).unwrap_or(0);
            let cost_cnt = reader.read::<u16>((entry + 0x38) as usize).unwrap_or(0);
            let prereq_cnt = reader.read::<u16>((entry + 0x58) as usize).unwrap_or(0);
            if sub_ptr > 0x10000 && sub_cnt > 0 && sub_cnt <= 32 {
                for j in 0..u64::from(sub_cnt) {
                    let sub_addr = sub_ptr + j * 0x30;
                    let Some(sub_hash) = reader.read::<u32>(sub_addr as usize) else {
                        break;
                    };
                    if sub_hash == 0 {
                        continue;
                    }
                    let sub_qty = reader.read::<i32>((sub_addr + 0x08) as usize).unwrap_or(0);
                    let sub_cond = reader.read::<u32>((sub_addr + 0x0c) as usize).unwrap_or(0);
                    let score = (
                        u8::from(prereq_cnt != 0),
                        u8::from(cost_cnt != 0),
                        u8::from(sub_cond != 0),
                        u8::from(sub_qty <= 0),
                        sub_cnt,
                    );
                    let target_hash = cat_to_item.get(&sub_hash).copied().unwrap_or(sub_hash);
                    let replace = match map.get(&target_hash) {
                        None => true,
                        Some(&(_, prev_score)) => score < prev_score,
                    };
                    if replace {
                        map.insert(target_hash, (award_hash, score));
                    }
                }
            }
            // Low-priority fallback for direct hash match.
            map.entry(award_hash)
                .or_insert((award_hash, (1, 1, 1, 1, u16::MAX)));
        }
    }

    let out: std::collections::HashMap<u32, (u32, bool)> = map
        .into_iter()
        .map(|(k, (award, sc))| {
            let free_uncond = sc.0 == 0 && sc.1 == 0 && sc.2 == 0 && sc.3 == 0;
            (k, (award, free_uncond))
        })
        .collect();
    (award_db_count, cat_to_item.len(), out)
}

/// 100% safe, read-only, page-cached walk of `g_ItemInfoTable` & `g_WeaponInfoTable`
/// cross-referenced against `CInventoryItemCatalog` (`inv_catalog_db`) + `CInventoryAwardDatabase` (`inv_item_db`)
/// and dynamically named via the title's live `.gxt2` localization table (`theText::GetByHash`)!
pub fn scan_live_weapon_catalog(base: u64, rvas: &RvaTable) -> Vec<WeaponCatalogEntry> {
    if base == 0 || !rvas.loaded || rvas.item_info_base == 0 {
        return Vec::new();
    }
    let (_award_cnt, _cat_cnt, award_map) = scan_inv_award_map(base, rvas);
    let mut reader = FastSafeReader::new();

    // Build direct catalog lookup (`cat_entry + 0x00`, `(cat_entry + 0x18 & 1) == 0`, matching `CLoadOutWeapon::AddToTx`!)
    // plus `hash32 -> cat_entry_ptr` so we can extract real UI weapon display names from `CInventoryItemCatalog`!
    let mut cat_direct_ok = std::collections::HashSet::<u32>::new();
    let mut hash_to_cat_ptr = std::collections::HashMap::<u32, u64>::new();
    if rvas.inv_catalog_db != 0
        && let Some(cat_db) = reader.read::<u64>((base + rvas.inv_catalog_db) as usize)
        && cat_db > 0x10000
        && let (Some(cat_arr), Some(cat_cnt)) = (
            reader.read::<u64>((cat_db + 0x58) as usize),
            reader.read::<u16>((cat_db + 0x60) as usize),
        )
        && cat_arr > 0x10000
        && cat_cnt > 0
    {
        for i in 0..u64::from(cat_cnt) {
            let entry = cat_arr + i * 0x68;
            let Some(cat_hash) = reader.read::<u32>(entry as usize) else {
                break;
            };
            let item_hash = reader.read::<u32>((entry + 0x10) as usize).unwrap_or(0);
            let flags18 = reader.read::<u8>((entry + 0x18) as usize).unwrap_or(1);
            if cat_hash != 0 {
                if (flags18 & 1) == 0 {
                    cat_direct_ok.insert(cat_hash);
                }
                hash_to_cat_ptr.entry(cat_hash).or_insert(entry);
            }
            if item_hash != 0 {
                hash_to_cat_ptr.entry(item_hash).or_insert(entry);
            }
        }
    }

    let Some(rel_base) = reader.read::<u64>((base + rvas.item_info_base) as usize) else {
        return Vec::new();
    };
    if rel_base < 0x10000 {
        return Vec::new();
    }

    struct RawWep {
        item_info: u64,
        wep_ptr: u64,
        cat_ptr: u64,
        hash32: u32,
        award_hash32: u32,
        ammo_hash32: u32,
        ammo_award_hash32: u32,
        ammo_types: u16,
        is_firearm: bool,
        in_inv_db: bool,
        free_award: bool,
        cat_direct_ok: bool,
        has_degradation: bool,
    }

    let mut seen = std::collections::HashSet::<u32>::with_capacity(256);
    let mut raw_weps = Vec::<RawWep>::with_capacity(160);

    // Walk `weapon_info_table` FIRST (checked directly by `CLoadOutWeapon::AddToTx`!), then `item_info_table`.
    for table_rva in [rvas.weapon_info_table, rvas.item_info_table] {
        if table_rva == 0 {
            continue;
        }
        let Some(tbl_ptr) = reader.read::<u64>((base + table_rva) as usize) else {
            continue;
        };
        if tbl_ptr < 0x10000 {
            continue;
        }
        let Some(count) = reader.read::<u32>((tbl_ptr + 0x14) as usize) else {
            continue;
        };
        let Some(offsets_ptr) = reader.read::<u64>((tbl_ptr + 0x18) as usize) else {
            continue;
        };
        if count == 0 || count > 32_768 || offsets_ptr < 0x10000 {
            continue;
        }

        for i in 0..count as u64 {
            let Some(off) = reader.read::<u32>((offsets_ptr + i * 4) as usize) else {
                break;
            };
            if off == 0 {
                continue;
            }
            let item_info = rel_base.wrapping_add(u64::from(off));
            if item_info < 0x10000 {
                continue;
            }
            let Some(hash32) = reader.read::<u32>((item_info + rvas.item_info_hash) as usize)
            else {
                continue;
            };
            if hash32 == 0 || !seen.insert(hash32) {
                continue;
            }
            let wep_ptr = reader
                .read::<u64>((item_info + rvas.item_info_wep_ptr) as usize)
                .unwrap_or(0);
            if wep_ptr < 0x10000 {
                continue;
            }
            let ammo_types = reader.read::<u16>((wep_ptr + 0x118) as usize).unwrap_or(0);
            let mut ammo_hash32 = 0u32;
            let mut is_firearm = false;
            if (1..=32).contains(&ammo_types)
                && let Some(arr_ptr) = reader.read::<u64>((wep_ptr + 0x110) as usize)
                && arr_ptr > 0x10000
                && let Some(slot0) = reader.read::<u64>(arr_ptr as usize)
                && slot0 > 0x10000
                && let Some(ammo_info) = reader.read::<u64>((slot0 + 0x30) as usize)
                && ammo_info > 0x10000
                && let Some(ah) = reader.read::<u32>((ammo_info + 0x20) as usize)
                && ah != 0
            {
                ammo_hash32 = ah;
                is_firearm = true;
            }
            let sub = reader.read::<u64>((wep_ptr + 0x10) as usize).unwrap_or(0);
            let has_degradation = reader.read::<u32>((wep_ptr + 0x18c) as usize).unwrap_or(0) != 0
                || (sub > 0x10000
                    && reader.read::<u32>((sub + 0x18c) as usize).unwrap_or(0) != 0);
            if !is_firearm {
                let valid_dmg = sub > 0x10000
                    && matches!(reader.read::<u32>((sub + 0x28) as usize).unwrap_or(0), 1..=64);
                let in_wep_table_and_inv = table_rva == rvas.weapon_info_table
                    && (cat_direct_ok.contains(&hash32) || award_map.contains_key(&hash32));
                if !valid_dmg && !in_wep_table_and_inv {
                    continue;
                }
            }
            let (award_hash32, free_award) = award_map.get(&hash32).copied().unwrap_or((0, false));
            let ammo_award_hash32 = if ammo_hash32 != 0 {
                award_map.get(&ammo_hash32).map(|&(a, _)| a).unwrap_or(0)
            } else {
                0
            };
            let direct_ok = cat_direct_ok.contains(&hash32);
            let in_inv_db = direct_ok || award_hash32 != 0;
            let cat_ptr = hash_to_cat_ptr.get(&hash32).copied().unwrap_or(0);
            raw_weps.push(RawWep {
                item_info,
                wep_ptr,
                cat_ptr,
                hash32,
                award_hash32,
                ammo_hash32,
                ammo_award_hash32,
                ammo_types,
                is_firearm,
                in_inv_db,
                free_award,
                cat_direct_ok: direct_ok,
                has_degradation,
            });
            if raw_weps.len() >= 2048 {
                break;
            }
        }
        if raw_weps.len() >= 2048 {
            break;
        }
    }

    // Dynamically resolve real weapon display names via live `theText::GetByHash`!
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    let mut cat_offs: Vec<(usize, usize, usize)> = Vec::new();
    let mut item_offs: Vec<(usize, usize, usize)> = Vec::new();
    let mut wep_offs: Vec<(usize, usize, usize)> = Vec::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() && !raw_weps.is_empty() {
        let cat_ptrs: Vec<u64> = raw_weps
            .iter()
            .filter(|w| w.cat_ptr > 0x10000)
            .take(16)
            .map(|w| w.cat_ptr)
            .collect();
        let item_ptrs: Vec<u64> = raw_weps.iter().take(16).map(|w| w.item_info).collect();
        let wep_ptrs: Vec<u64> = raw_weps.iter().take(16).map(|w| w.wep_ptr).collect();
        cat_offs = calibrate_struct_text_offsets(&mut reader, &cat_ptrs, 0x68);
        item_offs = calibrate_struct_text_offsets(&mut reader, &item_ptrs, 0xa0);
        wep_offs = calibrate_struct_text_offsets(&mut reader, &wep_ptrs, 0xa0);

        let mut batch_hashes: Vec<u32> = Vec::with_capacity(raw_weps.len() * 6);
        for w in &raw_weps {
            if is_plausible_text_hash(w.hash32) {
                batch_hashes.push(w.hash32);
            }
            if w.cat_ptr > 0x10000 {
                for &(off, _, _) in &cat_offs {
                    if let Some(h) = reader.read::<u32>((w.cat_ptr + off as u64) as usize)
                        && is_plausible_text_hash(h)
                    {
                        batch_hashes.push(h);
                    }
                }
            }
            for &(off, _, _) in &item_offs {
                if let Some(h) = reader.read::<u32>((w.item_info + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    batch_hashes.push(h);
                }
            }
            for &(off, _, _) in &wep_offs {
                if let Some(h) = reader.read::<u32>((w.wep_ptr + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    batch_hashes.push(h);
                }
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&batch_hashes);
    }

    let mut named_count = 0usize;
    let mut out = Vec::<WeaponCatalogEntry>::with_capacity(raw_weps.len());
    for w in raw_weps {
        let mut live_name: Option<String> = None;
        if w.cat_ptr > 0x10000 {
            for &(off, _, _) in &cat_offs {
                if let Some(h) = reader.read::<u32>((w.cat_ptr + off as u64) as usize)
                    && let Some(s) = text_map.get(&h)
                {
                    live_name = Some(s.clone());
                    break;
                }
            }
        }
        if live_name.is_none() {
            for &(off, _, _) in &item_offs {
                if let Some(h) = reader.read::<u32>((w.item_info + off as u64) as usize)
                    && let Some(s) = text_map.get(&h)
                {
                    live_name = Some(s.clone());
                    break;
                }
            }
        }
        if live_name.is_none() {
            for &(off, _, _) in &wep_offs {
                if let Some(h) = reader.read::<u32>((w.wep_ptr + off as u64) as usize)
                    && let Some(s) = text_map.get(&h)
                {
                    live_name = Some(s.clone());
                    break;
                }
            }
        }
        if live_name.is_none() {
            live_name = text_map.get(&w.hash32).cloned();
        }

        let db_name = crate::names::lookup_weapon(w.hash32);
        let (name, has_display_name) = if let Some(real) = live_name {
            named_count += 1;
            (real, true)
        } else if let Some(db) = db_name.clone() {
            named_count += 1;
            (db, true)
        } else if let Some(inline) = try_read_inline_weapon_name(&mut reader, w.item_info)
            .or_else(|| try_read_inline_weapon_name(&mut reader, w.wep_ptr))
        {
            named_count += 1;
            (inline, true)
        } else {
            let kind = match (w.cat_direct_ok, w.free_award, w.in_inv_db, w.is_firearm) {
                (true, _, _, true) => "Gun [Wheel]",
                (true, _, _, false) => "Weapon [Wheel]",
                (false, true, _, true) => "Gun [Free]",
                (false, true, _, false) => "Weapon [Free]",
                (false, false, true, true) => "Gun [Inv]",
                (false, false, true, false) => "Weapon [Inv]",
                (false, false, false, true) => "Firearm",
                (false, false, false, false) => "Weapon",
            };
            (format!("{kind} #{:02} [0x{:08X}]", out.len() + 1, w.hash32), false)
        };
        let model_name = db_name
            .filter(|d| !d.eq_ignore_ascii_case(&name))
            .unwrap_or_default();
        let category = classify_weapon_category(&name, w.is_firearm).to_owned();
        out.push(WeaponCatalogEntry {
            name,
            model_name,
            category,
            has_display_name,
            hash32: w.hash32,
            award_hash32: w.award_hash32,
            ammo_hash32: w.ammo_hash32,
            ammo_award_hash32: w.ammo_award_hash32,
            ammo_types: w.ammo_types,
            is_firearm: w.is_firearm,
            in_inv_db: w.in_inv_db,
            free_award: w.free_award,
            cat_direct_ok: w.cat_direct_ok,
            has_degradation: w.has_degradation,
        });
    }

    let fmt_offs = |v: &[(usize, usize, usize)]| -> String {
        v.iter()
            .map(|&(o, h, u)| format!("+0x{o:x}({h}h/{u}u)"))
            .collect::<Vec<_>>()
            .join(",")
    };
    append_name_scan_diag(&format!(
        "wep_named={named_count}/{} cat_offs=[{}] item_offs=[{}] wep_offs=[{}]",
        out.len(),
        fmt_offs(&cat_offs),
        fmt_offs(&item_offs),
        fmt_offs(&wep_offs)
    ));

    // Prioritize directly grantable `CInventoryItemCatalog` named firearms FIRST, then unnamed hex at bottom!
    out.sort_by(|a, b| {
        b.cat_direct_ok
            .cmp(&a.cat_direct_ok)
            .then_with(|| b.has_display_name.cmp(&a.has_display_name))
            .then_with(|| b.is_firearm.cmp(&a.is_firearm))
            .then_with(|| b.free_award.cmp(&a.free_award))
            .then_with(|| b.in_inv_db.cmp(&a.in_inv_db))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.hash32.cmp(&b.hash32))
    });
    out
}

/// Safely scans `g_WeaponComponentInfoTable` (`weapon_comp_info_table`, verified physical 3D
/// attachable components with `[info + 0x19] != 0`), `CInventoryItemCatalog` (`inv_catalog_db`),
/// and `g_ItemInfoTable` for weapon attachments, optics, suppressors, magazines, grips & finishes!
pub fn scan_live_weapon_attachments(base: u64, rvas: &RvaTable) -> Vec<WeaponAttachmentEntry> {
    if base == 0 || !rvas.loaded || rvas.fn_get_text_by_hash == 0 || !super::hook::is_installed() {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();

    // Collect full weapon hashes from `weapon_info_table` so we don't list base guns as attachments.
    let mut base_weapon_hashes = std::collections::HashSet::<u32>::new();
    let rel_base = if rvas.item_info_base != 0 {
        reader.read::<u64>((base + rvas.item_info_base) as usize).unwrap_or(0)
    } else {
        0
    };
    if rvas.weapon_info_table != 0
        && rel_base > 0x10000
        && let Some(tbl_ptr) = reader.read::<u64>((base + rvas.weapon_info_table) as usize)
        && tbl_ptr > 0x10000
        && let (Some(cnt), Some(offs_ptr)) = (
            reader.read::<u32>((tbl_ptr + 0x14) as usize),
            reader.read::<u64>((tbl_ptr + 0x18) as usize),
        )
        && offs_ptr > 0x10000
    {
        for i in 0..cnt.min(4096) as u64 {
            if let Some(off) = reader.read::<u32>((offs_ptr + i * 4) as usize)
                && off != 0
                && let Some(h) = reader.read::<u32>(
                    (rel_base.wrapping_add(u64::from(off)) + rvas.item_info_hash) as usize,
                )
                && h != 0
            {
                base_weapon_hashes.insert(h);
            }
        }
    }

    let classify_slot = |lo: &str| -> Option<&'static str> {
        if lo.contains("suppressor")
            || lo.contains("silencer")
            || lo.contains("muzzle")
            || lo.contains("compensator")
            || lo.contains("flash hider")
            || lo.contains("choke")
            || lo.contains("brake")
        {
            Some("Suppressor / Muzzle")
        } else if lo.contains("scope")
            || lo.contains("optic")
            || lo.contains("holo")
            || lo.contains("reflex")
            || lo.contains("red dot")
            || lo.contains("iron sight")
            || lo.contains("sight")
            || lo.contains("acog")
        {
            Some("Scope / Optic")
        } else if lo.contains("extended")
            || lo.contains("drum")
            || lo.contains("magazine")
            || lo.contains("mag ")
            || lo.ends_with(" mag")
            || lo.contains("clip")
            || lo.contains("speedloader")
            || lo.contains("box mag")
        {
            Some("Magazine / Clip")
        } else if lo.contains("foregrip")
            || lo.contains("grip")
            || lo.contains("bipod")
            || lo.contains("barrel")
            || lo.contains("stock")
            || lo.contains("rail")
            || lo.contains("picatinny")
            || lo.contains("sling")
            || lo.contains("handguard")
        {
            Some("Grip / Barrel")
        } else if lo.contains("flashlight")
            || lo.contains("laser")
            || lo.contains("tactical light")
            || lo.contains("weapon light")
            || lo.contains("peq")
        {
            Some("Flashlight / Laser")
        } else if lo.contains("tint")
            || lo.contains("finish")
            || lo.contains("camo")
            || lo.contains("engraving")
            || lo.contains("wrap")
        {
            Some("Finish / Tint")
        } else if lo.contains("ammo")
            || lo.contains("rounds")
            || lo.contains("shells")
            || lo.contains("slug")
            || lo.contains("buckshot")
            || lo.contains("hollow point")
            || lo.contains("armor piercing")
            || lo.contains("incendiary")
            || lo.contains("tracer")
            || lo.contains("fmj")
            || lo.contains("express")
        {
            Some("Special Ammo / Mod")
        } else {
            None
        }
    };

    // 0. Walk `g_WeaponComponentInfoTable` (`weapon_comp_info_table`, verified `[info + 0x19] != 0`)
    //    for real physical 3D attachable weapon components!
    let mut phys_raw: Vec<(u64, u32)> = Vec::new();
    let mut phys_hashes = std::collections::HashSet::<u32>::new();
    let mut text_hashes: Vec<u32> = Vec::new();
    if rvas.weapon_comp_info_table != 0
        && rel_base > 0x10000
        && let Some(tbl_ptr) = reader.read::<u64>((base + rvas.weapon_comp_info_table) as usize)
        && tbl_ptr > 0x10000
        && let (Some(cnt), Some(offs_ptr)) = (
            reader.read::<u32>((tbl_ptr + 0x14) as usize),
            reader.read::<u64>((tbl_ptr + 0x18) as usize),
        )
        && offs_ptr > 0x10000
    {
        for i in 0..cnt.min(8192) as u64 {
            let Some(off) = reader.read::<u32>((offs_ptr + i * 4) as usize) else {
                break;
            };
            if off == 0 {
                continue;
            }
            let info = rel_base.wrapping_add(u64::from(off));
            let Some(valid_flag) = reader.read::<u8>((info + 0x19) as usize) else {
                continue;
            };
            if valid_flag == 0 {
                continue;
            }
            let Some(comp_h) = reader.read::<u32>((info + rvas.item_info_hash) as usize) else {
                continue;
            };
            if comp_h == 0 || base_weapon_hashes.contains(&comp_h) || !phys_hashes.insert(comp_h) {
                continue;
            }
            phys_raw.push((info, comp_h));
            if is_plausible_text_hash(comp_h) {
                text_hashes.push(comp_h);
            }
        }
    }
    let phys_cal_offs: Vec<usize> = if !phys_raw.is_empty() {
        let sample: Vec<u64> = phys_raw.iter().take(16).map(|r| r.0).collect();
        let cal = calibrate_struct_text_offsets(&mut reader, &sample, 0x140);
        let offs: Vec<usize> = cal.into_iter().map(|(off, _, _)| off).collect();
        for &(info, _) in &phys_raw {
            for &off in &offs {
                if let Some(h) = reader.read::<u32>((info + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    text_hashes.push(h);
                }
            }
        }
        offs
    } else {
        Vec::new()
    };

    // 1. Walk `CInventoryItemCatalog` (`[inv_catalog_db]`: array at `+0x58`, count u16 at `+0x60`, stride `0x68`):
    //    verified layout: `+0x00 = cat_hash`, `+0x10 = item_info_hash` (also primary `.gxt2` text hash!), `+0x18 = flags`.
    let mut raw: Vec<(u32, u32)> = Vec::new();
    let mut seen_cand = std::collections::HashSet::<u32>::new();
    if rvas.inv_catalog_db != 0
        && let Some(cat_db) = reader.read::<u64>((base + rvas.inv_catalog_db) as usize)
        && cat_db > 0x10000
        && let (Some(cat_arr), Some(cat_cnt)) = (
            reader.read::<u64>((cat_db + 0x58) as usize),
            reader.read::<u16>((cat_db + 0x60) as usize),
        )
        && cat_arr > 0x10000
        && cat_cnt > 0
    {
        let cap = usize::from(cat_cnt).min(12_000);
        for i in 0..cap {
            let entry = cat_arr + (i as u64) * 0x68;
            let (Some(cat_h), Some(item_h)) = (
                reader.read::<u32>(entry as usize),
                reader.read::<u32>((entry + 0x10) as usize),
            ) else {
                break;
            };
            if cat_h == 0 || base_weapon_hashes.contains(&cat_h) || base_weapon_hashes.contains(&item_h) {
                continue;
            }
            if seen_cand.insert(cat_h) {
                raw.push((cat_h, item_h));
                if is_plausible_text_hash(cat_h) {
                    text_hashes.push(cat_h);
                }
                if item_h != 0 && item_h != cat_h && is_plausible_text_hash(item_h) {
                    text_hashes.push(item_h);
                }
            }
        }
    }

    // 2. Also walk `g_ItemInfoTable` (`item_info + 0x20`) for any weapon components not yet in `raw`.
    if rvas.item_info_table != 0
        && rel_base > 0x10000
        && let Some(tbl_ptr) = reader.read::<u64>((base + rvas.item_info_table) as usize)
        && tbl_ptr > 0x10000
        && let (Some(cnt), Some(offs_ptr)) = (
            reader.read::<u32>((tbl_ptr + 0x14) as usize),
            reader.read::<u64>((tbl_ptr + 0x18) as usize),
        )
        && offs_ptr > 0x10000
    {
        for i in 0..cnt.min(12_000) as u64 {
            let Some(off) = reader.read::<u32>((offs_ptr + i * 4) as usize) else {
                break;
            };
            if off == 0 {
                continue;
            }
            let item_info = rel_base.wrapping_add(u64::from(off));
            let Some(h) = reader.read::<u32>((item_info + rvas.item_info_hash) as usize) else {
                continue;
            };
            if h == 0 || base_weapon_hashes.contains(&h) || !seen_cand.insert(h) {
                continue;
            }
            raw.push((h, h));
            if is_plausible_text_hash(h) {
                text_hashes.push(h);
            }
        }
    }

    if phys_raw.is_empty() && (raw.is_empty() || text_hashes.is_empty()) {
        return Vec::new();
    }
    let text_map = super::hook::resolve_text_hashes_blocking(&text_hashes);
    let mut seen = std::collections::HashSet::<u32>::new();
    let mut out = Vec::new();

    // Emit verified physical 3D weapon components FIRST (named first, plus up to 48 fallback 3D entries).
    let mut phys_unnamed = 0usize;
    let mut phys_named = 0usize;
    for (info, comp_h) in phys_raw {
        let mut gxt_name: Option<String> = text_map.get(&comp_h).cloned();
        if gxt_name.is_none() {
            for &off in &phys_cal_offs {
                if let Some(h) = reader.read::<u32>((info + off as u64) as usize)
                    && let Some(s) = text_map.get(&h)
                {
                    gxt_name = Some(s.clone());
                    break;
                }
            }
        }
        let name = if let Some(n) = gxt_name {
            phys_named += 1;
            n
        } else if let Some(n) = try_read_inline_weapon_name(&mut reader, info) {
            phys_named += 1;
            n
        } else {
            if phys_unnamed >= 48 {
                continue;
            }
            phys_unnamed += 1;
            format!("3D Weapon Component [0x{comp_h:08X}]")
        };
        let lo = name.to_ascii_lowercase();
        let slot_kind = classify_slot(&lo).unwrap_or("3D Component");
        if seen.insert(comp_h) {
            out.push(WeaponAttachmentEntry {
                name,
                slot_kind: slot_kind.to_owned(),
                item_hash32: comp_h,
                cat_hash32: comp_h,
                is_physical_comp: true,
            });
            if out.len() >= 140 {
                break;
            }
        }
    }

    // Emit inventory/catalog weapon mods, finishes & special ammo items.
    for (cat_h, item_h) in raw {
        let Some(name) = text_map.get(&item_h).or_else(|| text_map.get(&cat_h)) else {
            continue;
        };
        let lo = name.to_ascii_lowercase();
        // Exclude wildlife, collectibles, clothing & jewelry so ONLY real weapon attachments/ammo/mods appear!
        if lo.contains("goldfinch")
            || lo.contains("pristine")
            || lo.contains("ruined")
            || lo.contains("(good)")
            || lo.contains("(poor)")
            || lo.contains("card")
            || lo.contains("balls")
            || lo.contains("fish")
            || lo.contains("bird")
            || lo.contains("pelt")
            || lo.contains("feather")
            || lo.contains("meat")
            || lo.contains("watch")
            || lo.contains("ring")
            || lo.contains("necklace")
            || lo.contains("bracelet")
            || lo.contains("earring")
            || lo.contains("pendant")
            || lo.contains("shirt")
            || lo.contains("pants")
            || lo.contains("jacket")
            || lo.contains("shorts")
            || lo.contains("shoe")
            || lo.contains("boot")
            || lo.contains("hat")
            || lo.contains("glasses")
            || lo.contains("bikini")
            || lo.contains("dress")
            || lo.contains("hoodie")
            || lo.contains("bottle")
            || lo.contains("cigar")
            || lo.contains("trailer")
            || lo.contains("stockade")
            || lo.contains("truck")
            || lo.contains("boat")
            || lo.contains("van")
            || lo.contains("sedan")
            || lo.contains("coupe")
            || lo.contains("clipboard")
            || lo.contains(" - gold")
            || lo.contains(" - silver")
        {
            continue;
        }
        let Some(slot_kind) = classify_slot(&lo) else {
            continue;
        };
        let grant_h = if cat_h != 0 { cat_h } else { item_h };
        let is_phys = phys_hashes.contains(&grant_h) || phys_hashes.contains(&item_h);
        if seen.insert(grant_h) {
            out.push(WeaponAttachmentEntry {
                name: name.clone(),
                slot_kind: slot_kind.to_owned(),
                item_hash32: if is_phys && phys_hashes.contains(&item_h) { item_h } else { grant_h },
                cat_hash32: item_h,
                is_physical_comp: is_phys,
            });
            if out.len() >= 240 {
                break;
            }
        }
    }
    append_name_scan_diag(&format!(
        "phys_attach={}(named={}),total_attach={}",
        out.iter().filter(|a| a.is_physical_comp).count(),
        phys_named,
        out.len()
    ));
    out.sort_by(|a, b| {
        b.is_physical_comp
            .cmp(&a.is_physical_comp)
            .then_with(|| a.slot_kind.cmp(&b.slot_kind))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// 100% safe, read-only walk of the local player ped's real `MetaPed` outfit table in
/// `g_MetaPedOutfitStore` (`meta_ped_outfit_store`, verified in the configured RVA & the configured RVA).
/// Looks up the first valid `outfit_hash` in `g_MetaPedOutfitStore` for any ped's `metaped_key`
/// (`[CPedModelInfo + 0x21c]`), ensuring newly spawned MetaPed NPCs/bodyguards always receive
/// a real drawable outfit instead of spawning invisible!
pub fn first_metaped_outfit_for_key(base: u64, rvas: &RvaTable, metaped_key: u32) -> Option<u32> {
    if base == 0 || !rvas.loaded || rvas.meta_ped_outfit_store == 0 || metaped_key == 0 {
        return None;
    }
    let mut reader = FastSafeReader::new();
    let store = reader.read::<u64>((base + rvas.meta_ped_outfit_store) as usize)?;
    if store < 0x10000 {
        return None;
    }
    let cap = reader.read::<u32>(store as usize)?;
    let buckets = reader.read::<u64>((store + 0x08) as usize)?;
    if cap == 0 || !cap.is_power_of_two() || cap > 65_536 || buckets < 0x10000 {
        return None;
    }
    let mask = cap - 1;
    let mut idx = metaped_key & mask;
    let mut bucket_addr = None;
    for _ in 0..cap.min(4096) {
        let b = buckets + u64::from(idx) * 0x18;
        let k = reader.read::<u32>(b as usize)?;
        if k == 0 {
            break;
        }
        if k == metaped_key {
            bucket_addr = Some(b);
            break;
        }
        idx = (idx + 1) & mask;
    }
    let b = bucket_addr?;
    let count = reader.read::<u32>((b + 0x0c) as usize)?;
    let arr = reader.read::<u64>((b + 0x10) as usize)?;
    if count == 0 || arr < 0x10000 {
        return None;
    }
    let mut fallback: Option<u32> = None;
    for k in 0..count.min(128) {
        let entry = arr + u64::from(k) * 0x20;
        let Some(oh) = reader.read::<u32>(entry as usize) else {
            break;
        };
        if oh == 0 {
            continue;
        }
        let selectable = reader.read::<u8>((entry + 0x18) as usize).unwrap_or(0) != 0;
        if selectable {
            return Some(oh);
        }
        if fallback.is_none() {
            fallback = Some(oh);
        }
    }
    fallback
}

/// Fast, main-thread-safe `FastSafeReader` lookup of one live player outfit hash by deterministic
/// `seed` directly from `g_MetaPedOutfitStore` (ZERO text-resolution blocking, `< 0.05 ms`).
pub fn pick_live_player_outfit_hash_by_seed(
    base: u64,
    rvas: &RvaTable,
    seed: u32,
) -> Option<u32> {
    if base == 0 || !rvas.loaded || rvas.local_player_ped == 0 || rvas.meta_ped_outfit_store == 0 {
        return None;
    }
    let mut reader = FastSafeReader::new();
    let ped = reader.read::<u64>((base + rvas.local_player_ped) as usize)?;
    if ped < 0x10000 {
        return None;
    }
    let model_info = reader.read::<u64>((ped + 0x20) as usize)?;
    if model_info < 0x10000 {
        return None;
    }
    let metaped_key = reader.read::<u32>((model_info + 0x21c) as usize)?;
    if metaped_key == 0 {
        return None;
    }
    let store = reader.read::<u64>((base + rvas.meta_ped_outfit_store) as usize)?;
    if store < 0x10000 {
        return None;
    }
    let cap = reader.read::<u32>(store as usize)?;
    let buckets = reader.read::<u64>((store + 0x08) as usize)?;
    if cap == 0 || !cap.is_power_of_two() || cap > 65_536 || buckets < 0x10000 {
        return None;
    }
    let mask = cap - 1;
    let mut idx = metaped_key & mask;
    let mut bucket_addr = None;
    for _ in 0..cap.min(4096) {
        let b = buckets + u64::from(idx) * 0x18;
        let k = reader.read::<u32>(b as usize)?;
        if k == 0 {
            break;
        }
        if k == metaped_key {
            bucket_addr = Some(b);
            break;
        }
        idx = (idx + 1) & mask;
    }
    let b = bucket_addr?;
    let count = reader.read::<u32>((b + 0x0c) as usize)?.min(4096);
    let arr = reader.read::<u64>((b + 0x10) as usize)?;
    if count == 0 || arr < 0x10000 {
        return None;
    }
    let start = seed % count;
    for step in 0..count.min(32) {
        let k = (start + step) % count;
        let entry = arr + u64::from(k) * 0x20;
        if let Some(oh) = reader.read::<u32>(entry as usize)
            && oh != 0
        {
            return Some(oh);
        }
    }
    None
}

/// Looks up `[CPed + 0x20]` -> `[CPedModelInfo + 0x21c]` (`metaped_key`) in the open-addressing
/// bucket table (stride `0x18`), enumerates every `0x20`-byte outfit entry (`+0x00 outfit_hash`,
/// `+0x04 catalog_hash`, `+0x18 selectable_flag`), and resolves localized `.gxt2` names.
pub fn scan_live_player_outfits(base: u64, rvas: &RvaTable) -> Vec<OutfitCatalogEntry> {
    if base == 0 || !rvas.loaded || rvas.local_player_ped == 0 || rvas.meta_ped_outfit_store == 0 {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let Some(ped) = reader.read::<u64>((base + rvas.local_player_ped) as usize) else {
        return Vec::new();
    };
    if ped < 0x10000 {
        return Vec::new();
    }
    let Some(model_info) = reader.read::<u64>((ped + 0x20) as usize) else {
        return Vec::new();
    };
    if model_info < 0x10000 {
        return Vec::new();
    }
    let Some(metaped_key) = reader.read::<u32>((model_info + 0x21c) as usize) else {
        return Vec::new();
    };
    if metaped_key == 0 {
        return Vec::new();
    }
    let Some(store) = reader.read::<u64>((base + rvas.meta_ped_outfit_store) as usize) else {
        return Vec::new();
    };
    if store < 0x10000 {
        return Vec::new();
    }
    let (Some(cap), Some(buckets)) = (
        reader.read::<u32>(store as usize),
        reader.read::<u64>((store + 0x08) as usize),
    ) else {
        return Vec::new();
    };
    if cap == 0 || !cap.is_power_of_two() || cap > 65_536 || buckets < 0x10000 {
        return Vec::new();
    }

    // Open-addressing linear probe matching the configured RVA / the configured RVA (`stride = 0x18` bytes per bucket).
    let mask = cap - 1;
    let mut bucket_addr: Option<u64> = None;
    let mut idx = metaped_key & mask;
    for _ in 0..cap.min(65_536) {
        let b = buckets + u64::from(idx) * 0x18;
        let Some(k) = reader.read::<u32>(b as usize) else {
            break;
        };
        if k == 0 {
            break;
        }
        if k == metaped_key {
            bucket_addr = Some(b);
            break;
        }
        idx = (idx + 1) & mask;
    }
    let Some(b) = bucket_addr else {
        return Vec::new();
    };

    let (Some(count), Some(arr)) = (
        reader.read::<u32>((b + 0x0c) as usize),
        reader.read::<u64>((b + 0x10) as usize),
    ) else {
        return Vec::new();
    };
    if count == 0 || arr < 0x10000 {
        return Vec::new();
    }

    // Read all `0x20`-byte outfit records (`+0x00 outfit_hash`, `+0x04 catalog_hash`, `+0x18 selectable`).
    let mut raw: Vec<(u32, u32, u16, bool, u64)> = Vec::new();
    let mut seen = std::collections::HashSet::<u32>::new();
    for k in 0..count.min(4096) {
        let entry = arr + u64::from(k) * 0x20;
        let Some(outfit_hash) = reader.read::<u32>(entry as usize) else {
            break;
        };
        if outfit_hash == 0 || !seen.insert(outfit_hash) {
            continue;
        }
        let cat_hash = reader.read::<u32>((entry + 0x04) as usize).unwrap_or(0);
        let selectable = reader.read::<u8>((entry + 0x18) as usize).unwrap_or(0) != 0;
        raw.push((outfit_hash, cat_hash, k as u16, !selectable, entry));
    }
    if raw.is_empty() {
        return Vec::new();
    }

    // Resolve human-readable `.gxt2` names directly from `outfit_hash` / `cat_hash` and via `CInventoryItemCatalog`.
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    let mut hash_to_cat_label = std::collections::HashMap::<u32, u32>::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() {
        let mut wanted_cat: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut hashes: Vec<u32> = Vec::with_capacity(raw.len() * 3);
        for &(oh, ch, _, _, _) in &raw {
            if is_plausible_text_hash(oh) {
                hashes.push(oh);
                wanted_cat.insert(oh);
            }
            if is_plausible_text_hash(ch) {
                hashes.push(ch);
                wanted_cat.insert(ch);
            }
        }
        if rvas.inv_catalog_db != 0
            && let Some(cat_db) = reader.read::<u64>((base + rvas.inv_catalog_db) as usize)
            && cat_db > 0x10000
            && let (Some(cat_arr), Some(cat_cnt)) = (
                reader.read::<u64>((cat_db + 0x58) as usize),
                reader.read::<u16>((cat_db + 0x60) as usize),
            )
            && cat_arr > 0x10000
            && cat_cnt > 0
        {
            for i in 0..u64::from(cat_cnt) {
                let ce = cat_arr + i * 0x68;
                let Some(c0) = reader.read::<u32>(ce as usize) else {
                    break;
                };
                let c10 = reader.read::<u32>((ce + 0x10) as usize).unwrap_or(0);
                if wanted_cat.contains(&c0) || wanted_cat.contains(&c10) {
                    // Check typical UI text hash slots on `CInventoryItemCatalog` (`+0x28`, `+0x2c`, `+0x30`, `+0x34`).
                    for off in [0x28u64, 0x2c, 0x30, 0x34, 0x38] {
                        if let Some(th) = reader.read::<u32>((ce + off) as usize)
                            && is_plausible_text_hash(th)
                        {
                            hashes.push(th);
                            if wanted_cat.contains(&c0) {
                                hash_to_cat_label.entry(c0).or_insert(th);
                            }
                            if wanted_cat.contains(&c10) {
                                hash_to_cat_label.entry(c10).or_insert(th);
                            }
                        }
                    }
                }
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&hashes);
    }

    // Put named outfits first (alphabetical), followed by unnamed presets in preset index order.
    let mut out = Vec::with_capacity(raw.len());
    for (outfit_hash, cat_hash, k, is_ext, _entry) in raw {
        let gxt_name = text_map
            .get(&outfit_hash)
            .or_else(|| text_map.get(&cat_hash))
            .or_else(|| hash_to_cat_label.get(&outfit_hash).and_then(|h| text_map.get(h)))
            .or_else(|| hash_to_cat_label.get(&cat_hash).and_then(|h| text_map.get(h)))
            .cloned();
        let db_name = crate::names::lookup_outfit(outfit_hash)
            .or_else(|| crate::names::lookup_outfit(cat_hash));
        let (name, has_display_name) = if let Some(real) = gxt_name {
            (real, true)
        } else if let Some(db) = db_name.clone() {
            (db, true)
        } else if is_ext {
            (format!("Story Outfit #{:02} ({outfit_hash:#010X})", k + 1), false)
        } else {
            (format!("Wardrobe Outfit #{:02} ({outfit_hash:#010X})", k + 1), false)
        };
        let model_name = db_name
            .filter(|d| !d.eq_ignore_ascii_case(&name))
            .unwrap_or_default();
        out.push(OutfitCatalogEntry {
            name,
            model_name,
            has_display_name,
            handle: outfit_hash,
            preset_idx: k,
            is_extended: is_ext,
        });
    }
    out.sort_by(|a, b| {
        b.has_display_name
            .cmp(&a.has_display_name)
            .then_with(|| {
                if a.has_display_name {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                        .then_with(|| a.preset_idx.cmp(&b.preset_idx))
                } else {
                    a.is_extended
                        .cmp(&b.is_extended)
                        .then_with(|| a.preset_idx.cmp(&b.preset_idx))
                }
            })
    });
    out
}

/// Safely walks `g_ObjectPool` (read-only) to find the closest live `CObject*` to `target`
/// within `max_dist` metres. Used for Spooner prop grabbing & spawn pointer verification.
pub fn find_nearest_object_in_pool(
    base: u64,
    rvas: &RvaTable,
    target: [f32; 3],
    max_dist: f32,
    exclude: &[u64],
) -> Option<u64> {
    find_nearest_object_in_pool_by_hash(base, rvas, target, max_dist, exclude, 0)
}

pub fn find_nearest_object_in_pool_by_hash(
    base: u64,
    rvas: &RvaTable,
    target: [f32; 3],
    max_dist: f32,
    exclude: &[u64],
    required_hash64: u64,
) -> Option<u64> {
    if base == 0 || !rvas.loaded || rvas.object_pool == 0 {
        return None;
    }
    let mut reader = FastSafeReader::new();
    let pool = reader.read::<u64>((base + rvas.object_pool) as usize)?;
    if pool < 0x10000 {
        return None;
    }
    let storage = reader.read::<u64>((pool + rvas.pool_storage) as usize)?;
    let elem_size = reader.read::<u32>((pool + rvas.pool_elem_size) as usize)?;
    let max_count = reader.read::<u32>((pool + rvas.pool_max_count) as usize)?;
    let flags_ptr = reader.read::<u64>((pool + rvas.pool_flags) as usize)?;
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(64..=8192).contains(&elem_size)
        || max_count == 0
        || max_count > 32_768
    {
        return None;
    }

    let mut best: Option<(f32, u64)> = None;
    let max_d2 = max_dist * max_dist;
    for i in 0..max_count as u64 {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        // Verified `fwBasePool` slot validity (`andn r10d, fl, [pool+0x30]; jne invalid`):
        // a live slot has every bit of `valid_mask` set!
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let ent = storage + i * u64::from(elem_size);
        if exclude.contains(&ent) {
            continue;
        }
        let Some(vtable) = reader.read::<u64>(ent as usize) else {
            continue;
        };
        if vtable < 0x10000 {
            continue;
        }
        if required_hash64 != 0 {
            let Some(mi) = reader.read::<u64>((ent + 0x20) as usize) else {
                continue;
            };
            if mi < 0x10000 || reader.read::<u64>((mi + 0x60) as usize) != Some(required_hash64) {
                continue;
            }
        }
        let Some(raw_pos) = reader.read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize) else {
            continue;
        };
        let pos = unpack_sector_pos(raw_pos);
        if !pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0) {
            continue;
        }
        let dx = pos[0] - target[0];
        let dy = pos[1] - target[1];
        let dz = pos[2] - target[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 <= max_d2 && best.is_none_or(|(bd2, _)| d2 < bd2) {
            best = Some((d2, ent));
        }
    }
    best.map(|(_, ptr)| ptr)
}

/// Collects all existing live `CObject*` pointers matching `required_hash64` within `max_dist`
/// of `target` so Spooner prop spawning never mistakes a pre-existing world prop for a newly
/// created one.
pub fn collect_objects_in_pool_by_hash(
    base: u64,
    rvas: &RvaTable,
    target: [f32; 3],
    max_dist: f32,
    required_hash64: u64,
) -> Vec<u64> {
    let mut out = Vec::new();
    if base == 0 || !rvas.loaded || rvas.object_pool == 0 {
        return out;
    }
    let mut reader = FastSafeReader::new();
    let Some(pool) = reader.read::<u64>((base + rvas.object_pool) as usize) else {
        return out;
    };
    if pool < 0x10000 {
        return out;
    }
    let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
        reader.read::<u64>((pool + rvas.pool_storage) as usize),
        reader.read::<u32>((pool + rvas.pool_elem_size) as usize),
        reader.read::<u32>((pool + rvas.pool_max_count) as usize),
        reader.read::<u64>((pool + rvas.pool_flags) as usize),
    ) else {
        return out;
    };
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(64..=8192).contains(&elem_size)
        || max_count == 0
        || max_count > 32_768
    {
        return out;
    }
    let max_d2 = max_dist * max_dist;
    for i in 0..max_count as u64 {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let ent = storage + i * u64::from(elem_size);
        if required_hash64 != 0 {
            let Some(mi) = reader.read::<u64>((ent + 0x20) as usize) else {
                continue;
            };
            if mi < 0x10000 || reader.read::<u64>((mi + 0x60) as usize) != Some(required_hash64) {
                continue;
            }
        }
        let Some(raw_pos) = reader.read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize) else {
            continue;
        };
        let pos = unpack_sector_pos(raw_pos);
        if !pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0) {
            continue;
        }
        let dx = pos[0] - target[0];
        let dy = pos[1] - target[1];
        let dz = pos[2] - target[2];
        if dx * dx + dy * dy + dz * dz <= max_d2 {
            out.push(ent);
        }
    }
    out
}

/// Safely walks `g_NetPlayerPool` (read-only) to locate the active local `CNetGamePlayer*`
/// entry (`[entry + 0x2b58] == 1`) in Story Mode even when its player index isn't 0.
pub fn find_local_net_player_in_pool(base: u64, rvas: &RvaTable) -> Option<u64> {
    if base == 0 || !rvas.loaded || rvas.net_player_pool == 0 {
        return None;
    }
    let mut reader = FastSafeReader::new();
    let pool = reader.read::<u64>((base + rvas.net_player_pool) as usize)?;
    if pool < 0x10000 {
        return None;
    }
    let storage = reader.read::<u64>((pool + rvas.pool_storage) as usize)?;
    let elem_size = reader.read::<u32>((pool + rvas.pool_elem_size) as usize)?;
    let max_count = reader.read::<u32>((pool + rvas.pool_max_count) as usize)?;
    let flags_ptr = reader.read::<u64>((pool + rvas.pool_flags) as usize)?;
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(0x3000..=0x40000).contains(&elem_size)
        || max_count == 0
        || max_count > 1024
    {
        return None;
    }
    let mut fallback = None;
    for i in 0..max_count as u64 {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let ent = storage + i * u64::from(elem_size);
        let Some(vtable) = reader.read::<u64>(ent as usize) else {
            continue;
        };
        if vtable < 0x10000 {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(ent);
        }
        if reader.read::<u32>((ent + 0x2b58) as usize) == Some(1) {
            return Some(ent);
        }
    }
    fallback
}

// ---------------------------------------------------------------------------
// Built-in Live Memory Scanner (bounded, safe, zero stall)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanType {
    Float32,
    Int32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanFilter {
    Equal,
    Changed,
    Unchanged,
    Increased,
    Decreased,
}

#[derive(Clone, Copy, Debug)]
pub struct ScanHit {
    pub addr: usize,
    pub prev_bits: u32,
}

pub struct MemScanner {
    pub scan_type: ScanType,
    pub target_float: f32,
    pub target_int: i32,
    pub hits: Vec<ScanHit>,
    pub last_status: String,
}

impl Default for MemScanner {
    fn default() -> Self {
        Self {
            scan_type: ScanType::Float32,
            target_float: 100.0,
            target_int: 100,
            hits: Vec::new(),
            last_status: "Ready (scan .data/BSS around title image)".into(),
        }
    }
}

impl MemScanner {
    const MAX_HITS: usize = 256;
    /// Scans writable committed `.data`/`.bss` pages inside the target PE image (dynamically
    /// sized from `OptionalHeader.SizeOfImage`) plus private writable heap pages when needed
    /// (bounded to <= 48 MB total read so it completes in <25 ms on any DX12 title).
    pub fn first_scan(&mut self, base: u64) {
        self.hits.clear();
        if base == 0 {
            self.last_status = "Preview mode: launch title to scan live RAM".into();
            return;
        }
        let base_usize = base as usize;
        // Dynamically inspect PE SizeOfImage so this works on ANY Windows .exe size.
        let image_size: usize = if safe_read::<u16>(base_usize) == Some(0x5A4D)
            && let Some(e_lfanew) = safe_read::<u32>(base_usize + 0x3C)
            && (0x40..0x4000).contains(&e_lfanew)
            && safe_read::<u32>(base_usize + e_lfanew as usize) == Some(0x0000_4550)
            && let Some(sz) = safe_read::<u32>(base_usize + e_lfanew as usize + 0x50)
            && sz >= 0x10000
        {
            (sz as usize).min(0x2000_0000)
        } else {
            0x0B00_0000
        };

        let mut scanned_bytes = 0usize;
        const MAX_SCAN_BYTES: usize = 48 * 1024 * 1024;

        let mut scan_range = |start: usize, limit: usize, only_private: bool| {
            let mut cur = start;
            let mut probes = 0usize;
            while cur < limit
                && scanned_bytes < MAX_SCAN_BYTES
                && self.hits.len() < Self::MAX_HITS
                && probes < 16_384
            {
                probes += 1;
                let mut mbi = MEMORY_BASIC_INFORMATION::default();
                // SAFETY: VM region query only.
                let n = unsafe {
                    VirtualQuery(
                        cur as *const _,
                        &mut mbi,
                        size_of::<MEMORY_BASIC_INFORMATION>(),
                    )
                };
                if n == 0 || mbi.RegionSize == 0 {
                    break;
                }
                let reg_end = (mbi.BaseAddress as usize)
                    .saturating_add(mbi.RegionSize)
                    .min(limit);
                let type_ok = !only_private || mbi.Type == 0x20000; // MEM_PRIVATE
                let writable = type_ok
                    && mbi.State == MEM_COMMIT
                    && (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0)
                    && (mbi.Protect & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE) != 0);
                if writable && reg_end > cur {
                    let len = (reg_end - cur).min(MAX_SCAN_BYTES - scanned_bytes);
                    // Use kernel-guarded chunked `ReadProcessMemory` so concurrent heap deallocs
                    // on other threads can NEVER trigger `0xc0000005` while scanning `MEM_PRIVATE`.
                    let mut buf = vec![0u32; 16_384]; // 64 KiB chunk
                    let proc_h = unsafe { GetCurrentProcess() };
                    let mut off = 0usize;
                    while off < len && self.hits.len() < Self::MAX_HITS {
                        let chunk_bytes = (len - off).min(buf.len() * 4) & !3;
                        if chunk_bytes == 0 {
                            break;
                        }
                        let mut read_bytes = 0usize;
                        let ok = unsafe {
                            ReadProcessMemory(
                                proc_h,
                                (cur + off) as *const _,
                                buf.as_mut_ptr() as *mut _,
                                chunk_bytes,
                                &mut read_bytes,
                            )
                        };
                        if ok != 0 && read_bytes >= 4 {
                            let words = read_bytes / 4;
                            for (i, &bits) in buf[..words].iter().enumerate() {
                                let matched = match self.scan_type {
                                    ScanType::Float32 => {
                                        let v = f32::from_bits(bits);
                                        v.is_finite() && (v - self.target_float).abs() < 0.05
                                    }
                                    ScanType::Int32 => (bits as i32) == self.target_int,
                                };
                                if matched {
                                    self.hits.push(ScanHit {
                                        addr: cur + off + i * 4,
                                        prev_bits: bits,
                                    });
                                    if self.hits.len() >= Self::MAX_HITS {
                                        break;
                                    }
                                }
                            }
                        }
                        off += chunk_bytes;
                    }
                    scanned_bytes += len;
                }
                if reg_end <= cur {
                    break;
                }
                cur = reg_end;
            }
        };

        // Pass 1: writable `.data`/`.bss` inside the title's own PE image.
        scan_range(base_usize, base_usize.saturating_add(image_size), false);
        // Pass 2: if still under budget & hits, scan private writable heap regions (works on any game).
        scan_range(0x0001_0000, 0x0000_7FFF_0000_0000, true);
        drop(scan_range);
        self.last_status = format!(
            "First scan: {} hits ({:.1} MB scanned)",
            self.hits.len(),
            scanned_bytes as f64 / (1024.0 * 1024.0)
        );
    }

    pub fn refine(&mut self, filter: ScanFilter) {
        if self.hits.is_empty() {
            self.last_status = "No hits to refine (run First Scan first)".into();
            return;
        }
        let ty = self.scan_type;
        let tf = self.target_float;
        let ti = self.target_int;
        self.hits.retain_mut(|h| {
            let Some(cur_bits) = safe_read::<u32>(h.addr) else {
                return false;
            };
            let keep = match (ty, filter) {
                (ScanType::Float32, ScanFilter::Equal) => {
                    let v = f32::from_bits(cur_bits);
                    v.is_finite() && (v - tf).abs() < 0.05
                }
                (ScanType::Int32, ScanFilter::Equal) => (cur_bits as i32) == ti,
                (_, ScanFilter::Changed) => cur_bits != h.prev_bits,
                (_, ScanFilter::Unchanged) => cur_bits == h.prev_bits,
                (ScanType::Float32, ScanFilter::Increased) => {
                    f32::from_bits(cur_bits) > f32::from_bits(h.prev_bits)
                }
                (ScanType::Float32, ScanFilter::Decreased) => {
                    f32::from_bits(cur_bits) < f32::from_bits(h.prev_bits)
                }
                (ScanType::Int32, ScanFilter::Increased) => {
                    (cur_bits as i32) > (h.prev_bits as i32)
                }
                (ScanType::Int32, ScanFilter::Decreased) => {
                    (cur_bits as i32) < (h.prev_bits as i32)
                }
            };
            h.prev_bits = cur_bits;
            keep
        });
        self.last_status = format!("Refined ({filter:?}): {} hits remaining", self.hits.len());
    }

    pub fn format_hit_value(&self, hit: ScanHit) -> String {
        let bits = safe_read::<u32>(hit.addr).unwrap_or(hit.prev_bits);
        match self.scan_type {
            ScanType::Float32 => format!("{:.2}", f32::from_bits(bits)),
            ScanType::Int32 => format!("{}", bits as i32),
        }
    }

    pub fn write_hit_target(&self, idx: usize) -> bool {
        let Some(hit) = self.hits.get(idx) else {
            return false;
        };
        let bits = match self.scan_type {
            ScanType::Float32 => self.target_float.to_bits(),
            ScanType::Int32 => self.target_int as u32,
        };
        safe_write::<u32>(hit.addr, bits)
    }
}

// ---------------------------------------------------------------------------
// Schema v6 Live Catalogs, Universal Pool Queries & Save/Load Persistence
// ---------------------------------------------------------------------------

/// Safely writes the global world gravity scale (`1.0` = normal, `0.25` = Moon Gravity).
pub fn direct_set_world_gravity(base: u64, rvas: &RvaTable, scale: f32) -> Result<(), &'static str> {
    if base == 0 {
        return Err("Offline preview mode");
    }
    if !rvas.loaded || rvas.world_gravity_scale == 0 {
        return Err("world_gravity_scale RVA missing in rvas.json");
    }
    let v = scale.clamp(0.02, 3.0);
    if safe_write::<f32>((base + rvas.world_gravity_scale) as usize, v) {
        Ok(())
    } else {
        Err("World gravity global not writable")
    }
}

/// Lowercase Jenkins one-at-a-time 32-bit hash for matching labels, outfit IDs & model names.
pub fn joaat32_lower(s: &str) -> u32 {
    let mut h = 0u32;
    for b in s.bytes() {
        let c = if b.is_ascii_uppercase() { b + 32 } else { b };
        h = h.wrapping_add(u32::from(c));
        h = h.wrapping_add(h.wrapping_shl(10));
        h ^= h.wrapping_shr(6);
    }
    h = h.wrapping_add(h.wrapping_shl(3));
    h ^= h.wrapping_shr(11);
    h = h.wrapping_add(h.wrapping_shl(15));
    h
}

/// Safely walks `g_Weather` (`+0x00 u32 count`, `+weather_types_ptr_off u64 array`, stride `0x38`,
/// entry `+0x00 = u32 name_hash32`) to dynamically discover ALL live engine weather slots and
/// match real human-readable names via live localization + standard meteorological vocabulary.
pub fn scan_live_weather_catalog(base: u64, rvas: &RvaTable) -> Vec<WeatherCatalogEntry> {
    if base == 0 || !rvas.loaded || rvas.weather_struct == 0 || rvas.weather_types_ptr_off == 0 {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let wb = base + rvas.weather_struct;
    let Some(count) = reader.read::<u32>(wb as usize) else {
        return Vec::new();
    };
    let Some(arr_ptr) = reader.read::<u64>((wb + rvas.weather_types_ptr_off) as usize) else {
        return Vec::new();
    };
    if count == 0 || count > 512 || arr_ptr < 0x10000 {
        return Vec::new();
    }
    const VOCAB: &[(&str, &str)] = &[
        ("EXTRASUNNY", "Extra Sunny"),
        ("CLEAR", "Clear"),
        ("SUNNY", "Sunny"),
        ("CLOUDS", "Clouds"),
        ("CLOUDY", "Cloudy"),
        ("PARTLYCLOUDY", "Partly Cloudy"),
        ("PARTLY_CLOUDY", "Partly Cloudy"),
        ("MOSTLYCLOUDY", "Mostly Cloudy"),
        ("MOSTLY_CLOUDY", "Mostly Cloudy"),
        ("LIGHTCLOUDS", "Light Clouds"),
        ("HEAVYCLOUDS", "Heavy Clouds"),
        ("SMOG", "Smog"),
        ("FOGGY", "Foggy"),
        ("FOG", "Fog"),
        ("MISTY", "Misty"),
        ("MIST", "Mist"),
        ("HAZE", "Haze"),
        ("HAZY", "Hazy"),
        ("OVERCAST", "Overcast"),
        ("OVERCASTDARK", "Overcast Dark"),
        ("CLEARING", "Clearing"),
        ("DRIZZLE", "Drizzle"),
        ("LIGHTRAIN", "Light Rain"),
        ("LIGHT_RAIN", "Light Rain"),
        ("RAIN", "Rain"),
        ("RAINY", "Rainy"),
        ("HEAVYRAIN", "Heavy Rain"),
        ("HEAVY_RAIN", "Heavy Rain"),
        ("SHOWER", "Shower"),
        ("SHOWERS", "Showers"),
        ("THUNDER", "Thunder"),
        ("THUNDERSTORM", "Thunderstorm"),
        ("STORM", "Storm"),
        ("STORMY", "Stormy"),
        ("TROPICALSTORM", "Tropical Storm"),
        ("TROPICAL_STORM", "Tropical Storm"),
        ("HURRICANE", "Hurricane"),
        ("SQUALL", "Squall"),
        ("MONSOON", "Monsoon"),
        ("SANDSTORM", "Sandstorm"),
        ("HEATWAVE", "Heatwave"),
        ("HIGHPRESSURE", "High Pressure"),
        ("LOWPRESSURE", "Low Pressure"),
        ("WINDY", "Windy"),
        ("SUNNYWINDY", "Sunny & Windy"),
        ("BREEZY", "Breezy"),
        ("HUMID", "Humid"),
        ("DRY", "Dry"),
        ("NEUTRAL", "Neutral"),
        ("SNOW", "Snow"),
        ("SNOWLIGHT", "Snowlight"),
        ("LIGHTSNOW", "Light Snow"),
        ("BLIZZARD", "Blizzard"),
        ("XMAS", "Xmas"),
        ("HALLOWEEN", "Halloween"),
        ("SLEET", "Sleet"),
        ("HAIL", "Hail"),
        ("GROUNDBLIZZARD", "Ground Blizzard"),
        ("SNOWY", "Snowy"),
        ("SNOWING", "Snowing"),
        ("SNOWSTORM", "Snowstorm"),
        ("SNOW_STORM", "Snowstorm"),
        ("HEAVYSNOW", "Heavy Snow"),
        ("HEAVY_SNOW", "Heavy Snow"),
        ("LIGHT_SNOW", "Light Snow"),
        ("SNOW_LIGHT", "Snowlight"),
        ("FLURRIES", "Flurries"),
        ("SNOWFLURRIES", "Snow Flurries"),
        ("WINTER", "Winter"),
        ("FROST", "Frost"),
        ("FROSTY", "Frosty"),
        ("FREEZING", "Freezing"),
        ("FREEZINGRAIN", "Freezing Rain"),
        ("ICE", "Ice"),
        ("ICY", "Icy"),
        ("ICESTORM", "Ice Storm"),
        ("CHRISTMAS", "Christmas"),
        ("XMAS_SNOW", "Xmas Snow"),
        ("WHITEOUT", "Whiteout"),
        ("UNDERWATER", "Underwater"),
        ("UNDERWATERDEEP", "Underwater Deep"),
        ("SUNSET", "Sunset"),
        ("SUNRISE", "Sunrise"),
        ("DUSK", "Dusk"),
        ("DAWN", "Dawn"),
        ("SMOKE", "Smoke"),
        ("ASH", "Ash"),
        ("CLEAR_SKY", "Clear Sky"),
        ("EXTRA_SUNNY", "Extra Sunny"),
        ("SUNNY_CLEAR", "Sunny Clear"),
        ("BRIGHT", "Bright"),
        ("FAIR", "Fair"),
        ("WARM", "Warm"),
        ("HOT", "Hot"),
        ("MILD", "Mild"),
        ("COOL", "Cool"),
        ("COLD", "Cold"),
        ("TROPICAL", "Tropical"),
        ("COASTAL", "Coastal"),
        ("OCEAN", "Ocean"),
        ("BEACH", "Beach"),
        ("SWAMP", "Swamp"),
        ("MARSH", "Marsh"),
        ("BAYOU", "Bayou"),
        ("CITY", "City"),
        ("URBAN", "Urban"),
        ("MORNING", "Morning"),
        ("AFTERNOON", "Afternoon"),
        ("EVENING", "Evening"),
        ("NIGHT", "Night"),
        ("MIDNIGHT", "Midnight"),
        ("TWILIGHT", "Twilight"),
        ("GOLDEN", "Golden Hour"),
        ("GOLDENHOUR", "Golden Hour"),
        ("SUNSHINE", "Sunshine"),
        ("DOWNPOUR", "Downpour"),
        ("DELUGE", "Deluge"),
        ("SPRINKLE", "Sprinkle"),
        ("GALE", "Gale"),
        ("CYCLONE", "Cyclone"),
        ("TYPHOON", "Typhoon"),
        ("TORNADO", "Tornado"),
        ("WATERSPOUT", "Waterspout"),
        ("SCATTERED", "Scattered Clouds"),
        ("BROKEN", "Broken Clouds"),
        ("CUMULUS", "Cumulus"),
        ("CIRRUS", "Cirrus"),
        ("STRATUS", "Stratus"),
        ("NIMBUS", "Nimbus"),
        ("CLEAR_NIGHT", "Clear Night"),
        ("CLOUDY_NIGHT", "Cloudy Night"),
        ("RAINY_NIGHT", "Rainy Night"),
        ("FOGGY_NIGHT", "Foggy Night"),
        ("STORMY_NIGHT", "Stormy Night"),
        ("HEAT_HAZE", "Heat Haze"),
        ("SMOGGY", "Smoggy"),
        ("DUST", "Dust"),
        ("DUSTSTORM", "Dust Storm"),
        ("INTERIOR", "Interior"),
        ("CUTSCENE", "Cutscene"),
        ("CINEMATIC", "Cinematic"),
        ("TRANSITION", "Transition"),
        ("DEFAULT", "Default"),
        ("DEBUG", "Debug"),
    ];
    let mut vocab_map = std::collections::HashMap::<u32, (&'static str, &'static str)>::with_capacity(
        VOCAB.len(),
    );
    for &(key, label) in VOCAB {
        vocab_map.insert(joaat32_lower(key), (key, label));
    }

    let mut hashes = Vec::with_capacity(count as usize);
    let mut raw: Vec<[u32; 14]> = Vec::with_capacity(count as usize);
    for i in 0..count as u64 {
        let entry = arr_ptr + i * 0x38;
        let words = reader.read::<[u32; 14]>(entry as usize).unwrap_or([0; 14]);
        hashes.push(words[0]);
        raw.push(words);
    }
    let resolved_text = super::hook::resolve_text_hashes_blocking(&hashes);

    // Every scan writes what the game's table holds, named or not, so a weather the
    // vocabulary misses (snow under an unexpected name, say) can still be found and tried.
    let mut listing = format!(
        "Weather types in the game's live table ({count}), as of the last scan.\n\
         Apply one from GotTwoApples: Weather & Lighting > Live Sandbox Engine Weathers.\n\
         index  hash        name  | the entry's 13 words after the hash, as floats where they look like one\n"
    );
    let mut out = Vec::with_capacity(count as usize);
    for (idx, h) in hashes.into_iter().enumerate() {
        let (name, short_name) = if let Some(&(key, label)) = vocab_map.get(&h) {
            (label.to_owned(), key.to_owned())
        } else if let Some(txt) = resolved_text.get(&h) {
            let clean = title_case_vehicle_name(txt);
            (clean, format!("W{idx}"))
        } else {
            match composite_weather_label(idx) {
                Some(label) => (format!("Weather #{idx} ({label})"), format!("W{idx}")),
                None => (format!("Weather #{idx}"), format!("W{idx}")),
            }
        };
        let fields: Vec<String> = raw[idx][1..]
            .iter()
            .map(|&w| {
                let f = f32::from_bits(w);
                if w == 0 {
                    "0".into()
                } else if f.is_finite() && f.abs() >= 1e-6 && f.abs() < 1e6 {
                    format!("{f:.3}")
                } else {
                    format!("0x{w:08X}")
                }
            })
            .collect();
        listing.push_str(&format!("{idx:>5}  0x{h:08X}  {name}  | {}\n", fields.join(" ")));
        out.push(WeatherCatalogEntry {
            id: idx as i32,
            name,
            short_name,
        });
    }
    if !cfg!(test) {
        let dir = crate::config::resolve_stuff_dir();
        let _ = std::fs::write(dir.join("weathers_found.txt"), listing);
        let _ = std::fs::write(
            dir.join("weather_objects.txt"),
            dump_weather_objects(&mut reader, &raw),
        );
    }
    out
}

/// Dumps the objects the weather entries point at (words 10/11 and 12/13 of an entry, as
/// 64-bit pointers): the per-weather settings blocks (0x170 bytes apart) and the second table
/// (0x28 apart), as hex, floats and text, following any pointer in them that leads to text.
fn dump_weather_objects(reader: &mut FastSafeReader, raw: &[[u32; 14]]) -> String {
    use std::fmt::Write as _;
    let ptr = |lo: u32, hi: u32| u64::from(lo) | (u64::from(hi) << 32);
    let mut out = String::new();
    for (label, lo_word, len) in [("settings", 10usize, 0x170usize), ("second", 12usize, 0x28usize)] {
        let mut users: std::collections::BTreeMap<u64, Vec<usize>> = std::collections::BTreeMap::new();
        for (idx, w) in raw.iter().enumerate() {
            let p = ptr(w[lo_word], w[lo_word + 1]);
            if p >= 0x10000 && p < 0x7FFF_FFFF_FFFF {
                users.entry(p).or_default().push(idx);
            }
        }
        let _ = writeln!(out, "==== {label} objects: {} distinct", users.len());
        for (n, (p, idxs)) in users.iter().enumerate() {
            let _ = writeln!(out, "\n--- {label} #{n} at 0x{p:X}, used by weather entries {idxs:?}");
            let mut bytes = vec![0u8; len];
            let mut ok = true;
            for (i, chunk) in bytes.chunks_mut(8).enumerate() {
                match reader.read::<[u8; 8]>(*p as usize + i * 8) {
                    Some(b) => chunk.copy_from_slice(&b[..chunk.len()]),
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                let _ = writeln!(out, "    (not readable)");
                continue;
            }
            for (row, line) in bytes.chunks(16).enumerate() {
                let words: Vec<u32> = line
                    .chunks(4)
                    .map(|c| u32::from_le_bytes(c.try_into().unwrap_or([0; 4])))
                    .collect();
                let hex: Vec<String> = words.iter().map(|w| format!("{w:08X}")).collect();
                let floats: Vec<String> = words
                    .iter()
                    .map(|&w| {
                        let f = f32::from_bits(w);
                        if w != 0 && f.is_finite() && f.abs() >= 1e-4 && f.abs() < 1e5 {
                            format!("{f:.3}")
                        } else {
                            "-".into()
                        }
                    })
                    .collect();
                let text: String = line
                    .iter()
                    .map(|&b| if (0x20..0x7F).contains(&b) { b as char } else { '.' })
                    .collect();
                let _ = writeln!(
                    out,
                    "  +{:03X}  {}  | {}  | {}",
                    row * 16,
                    hex.join(" "),
                    floats.join(" "),
                    text
                );
            }
            for (i, q) in bytes.chunks(8).enumerate() {
                let q = u64::from_le_bytes(q.try_into().unwrap_or([0; 8]));
                if !(0x10000..0x7FFF_FFFF_FFFF).contains(&q) {
                    continue;
                }
                if let Some(s) = reader.read::<[u8; 64]>(q as usize) {
                    let end = s.iter().position(|&b| b == 0).unwrap_or(0);
                    if end >= 3 && s[..end].iter().all(|b| (0x20..0x7F).contains(b)) {
                        let _ = writeln!(
                            out,
                            "  +{:03X} -> 0x{q:X} \"{}\"",
                            i * 8,
                            String::from_utf8_lossy(&s[..end])
                        );
                    }
                }
            }
        }
    }
    out
}

/// Safely walks `g_PedPool` + `g_ModelInfoHashTable` (`MI_TYPE_PED == 6`) to discover
/// live Story Mode peds for the Ped / Bodyguard Spawner.
pub fn scan_live_ped_catalog(base: u64, rvas: &RvaTable) -> Vec<PedCatalogEntry> {
    if base == 0
        || !rvas.loaded
        || rvas.model_info_bitset == 0
        || rvas.model_info_array == 0
        || rvas.model_info_stride == 0
        || rvas.model_info_buckets == 0
        || rvas.model_info_bucket_count == 0
    {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let mut seen = std::collections::HashSet::<u64>::with_capacity(512);
    // Track `(mi_ptr, hash64, is_loaded, inline_name, aabb_extents, is_law)` for `.gxt2` calibration & classification!
    let mut world_raw: Vec<(u64, u64, bool, Option<String>, Option<[f32; 3]>, bool)> =
        Vec::with_capacity(64);
    let mut table_raw: Vec<(u64, u64, bool, Option<String>, Option<[f32; 3]>, bool)> =
        Vec::with_capacity(256);

    let inspect_ped_mi = |reader: &mut FastSafeReader, mi: u64| -> (Option<[f32; 3]>, bool) {
        let ext = (|| {
            let bmin = reader.read::<[f32; 4]>((mi + 0x30) as usize)?;
            let bmax = reader.read::<[f32; 4]>((mi + 0x40) as usize)?;
            let dx = bmax[0] - bmin[0];
            let dy = bmax[1] - bmin[1];
            let dz = bmax[2] - bmin[2];
            if dx.is_finite()
                && dy.is_finite()
                && dz.is_finite()
                && dx > 0.05
                && dy > 0.05
                && dz > 0.05
                && dx < 20.0
                && dy < 20.0
                && dz < 20.0
            {
                Some([dx, dy, dz])
            } else {
                None
            }
        })();
        let mut is_law = false;
        if rvas.rel_group_cop != 0 {
            for off in (0x100u64..0x240).step_by(4) {
                if reader.read::<u32>((mi + off) as usize) == Some(rvas.rel_group_cop) {
                    is_law = true;
                    break;
                }
            }
        }
        (ext, is_law)
    };

    // 1. Prioritize already-loaded live world peds from `g_PedPool` (stream-ready & guaranteed valid!).
    if rvas.ped_pool != 0
        && let Some(pool) = reader.read::<u64>((base + rvas.ped_pool) as usize)
        && pool > 0x10000
        && let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
            reader.read::<u64>((pool + rvas.pool_storage) as usize),
            reader.read::<u32>((pool + rvas.pool_elem_size) as usize),
            reader.read::<u32>((pool + rvas.pool_max_count) as usize),
            reader.read::<u64>((pool + rvas.pool_flags) as usize),
        )
        && storage > 0x10000
        && flags_ptr > 0x10000
        && (64..=16_384).contains(&elem_size)
        && (1..=8192).contains(&max_count)
    {
        let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
        for i in 0..max_count as u64 {
            let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
                break;
            };
            if valid_mask != 0 {
                if (fl & valid_mask) != valid_mask {
                    continue;
                }
            } else if fl == 0 {
                continue;
            }
            let ped = storage + i * u64::from(elem_size);
            let Some(mi) = reader.read::<u64>((ped + 0x20) as usize) else {
                continue;
            };
            if mi < 0x10000 {
                continue;
            }
            let Some(tb) = reader.read::<u8>((mi + rvas.model_info_type_byte) as usize) else {
                continue;
            };
            if (tb & 7) != 6 {
                continue;
            }
            let Some(hash64) = reader.read::<u64>((mi + 0x60) as usize) else {
                continue;
            };
            if hash64 == 0 || !seen.insert(hash64) {
                continue;
            }
            let inline: Option<String> = None;
            let (ext, is_law) = inspect_ped_mi(&mut reader, mi);
            world_raw.push((mi, hash64, true, inline, ext, is_law));
            if world_raw.len() >= 256 {
                break;
            }
        }
    }

    // 2. Walk `g_ModelInfoHashTable` for additional `MI_TYPE_PED == 6` entries.
    if let (Some(bucket_count), Some(bitset_ptr), Some(array_ptr), Some(stride)) = (
        reader.read::<u32>((base + rvas.model_info_bucket_count) as usize),
        reader.read::<u64>((base + rvas.model_info_bitset) as usize),
        reader.read::<u64>((base + rvas.model_info_array) as usize),
        reader.read::<u32>((base + rvas.model_info_stride) as usize),
    ) && (1..=16_384).contains(&bucket_count)
        && bitset_ptr > 0x10000
        && array_ptr > 0x10000
        && (8..=128).contains(&stride)
    {
        let buckets_base = base + rvas.model_info_buckets;
        let mut visited = 0usize;
        for b in 0..bucket_count as u64 {
            let b_addr = buckets_base + b * 0x58;
            let Some(cnt) = reader.read::<u32>((b_addr + 0x0c) as usize) else {
                continue;
            };
            if cnt == 0 || cnt > 65_536 {
                continue;
            }
            let (Some(hashes_ptr), Some(ids_ptr)) = (
                reader.read::<u64>((b_addr + 0x10) as usize),
                reader.read::<u64>((b_addr + 0x20) as usize),
            ) else {
                continue;
            };
            if hashes_ptr < 0x10000 || ids_ptr < 0x10000 {
                continue;
            }
            for i in 0..cnt as u64 {
                visited += 1;
                if visited > 2_000_000 || table_raw.len() >= 8192 {
                    break;
                }
                let Some(hash64) = reader.read::<u64>((hashes_ptr + i * 8) as usize) else {
                    break;
                };
                if hash64 == 0 || !seen.insert(hash64) {
                    continue;
                }
                let Some(raw_id) = reader.read::<u32>((ids_ptr + i * 4) as usize) else {
                    break;
                };
                let idx = raw_id & 0x3F_FFFF;
                if idx == 0x3F_FFFF {
                    continue;
                }
                let Some(bbyte) = reader.read::<u8>((bitset_ptr + u64::from(idx >> 3)) as usize)
                else {
                    continue;
                };
                if (bbyte & (1u8 << (idx & 7))) == 0 {
                    continue;
                }
                let Some(mi) =
                    reader.read::<u64>((array_ptr + u64::from(idx) * u64::from(stride)) as usize)
                else {
                    continue;
                };
                if mi < 0x10000 {
                    continue;
                }
                let Some(tb) = reader.read::<u8>((mi + rvas.model_info_type_byte) as usize) else {
                    continue;
                };
                if (tb & 7) != 6 {
                    continue;
                }
                let inline: Option<String> = None;
                let (ext, is_law) = inspect_ped_mi(&mut reader, mi);
                table_raw.push((mi, hash64, false, inline, ext, is_law));
            }
            if table_raw.len() >= 8192 || visited > 2_000_000 {
                break;
            }
        }
    }

    world_raw.extend(table_raw);
    world_raw.truncate(8192);

    // Calibrate any `.gxt2` text hash offsets inside `CPedModelInfo` (`0x260` bytes) + `hash64` halves!
    let mut text_map = std::collections::HashMap::<u32, String>::new();
    let mut cal_offs: Vec<usize> = Vec::new();
    if rvas.fn_get_text_by_hash != 0 && super::hook::is_installed() && !world_raw.is_empty() {
        let sample_ptrs: Vec<u64> = world_raw.iter().take(16).map(|r| r.0).collect();
        let cal = calibrate_struct_text_offsets(&mut reader, &sample_ptrs, 0x260);
        cal_offs = cal.into_iter().map(|(off, _, _)| off).collect();
        let mut hashes = Vec::with_capacity(world_raw.len() * (2 + cal_offs.len()));
        for &(mi, hash64, _, _, _, _) in &world_raw {
            for &off in &cal_offs {
                if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                    && is_plausible_text_hash(h)
                {
                    hashes.push(h);
                }
            }
            let lo = hash64 as u32;
            let hi = (hash64 >> 32) as u32;
            if is_plausible_text_hash(lo) {
                hashes.push(lo);
            }
            if is_plausible_text_hash(hi) {
                hashes.push(hi);
            }
        }
        text_map = super::hook::resolve_text_hashes_blocking(&hashes);
    }

    let mut ped_named = 0usize;
    let mut world_peds = Vec::<PedCatalogEntry>::with_capacity(world_raw.len());
    for (mi, hash64, is_loaded, inline, ext, is_law) in world_raw {
        let mut gxt_name: Option<String> = None;
        for &off in &cal_offs {
            if let Some(h) = reader.read::<u32>((mi + off as u64) as usize)
                && let Some(s) = text_map.get(&h)
                && !crate::names::is_generic_ped_name(s)
            {
                gxt_name = Some(s.clone());
                break;
            }
        }
        if gxt_name.is_none() {
            gxt_name = text_map
                .get(&(hash64 as u32))
                .or_else(|| text_map.get(&((hash64 >> 32) as u32)))
                .filter(|s| !crate::names::is_generic_ped_name(s))
                .cloned();
        }
        let inline_real = inline.filter(|s| !crate::names::is_generic_ped_name(s));
        let ext_is_animal = ext.is_some_and(|e| {
            let horiz = e[0].max(e[1]);
            let dz = e[2];
            dz < 0.85 || (horiz > dz * 1.35 && dz < 1.55)
        });

        let (display_name, model_name, category, has_display_name) =
            if let Some(entry) = crate::names::lookup_ped(hash64) {
                ped_named += 1;
                (entry.name, entry.model, entry.category, true)
            } else if let Some(real) = gxt_name {
                ped_named += 1;
                let mut cat = crate::names::infer_ped_category(&real);
                if cat == crate::names::PedCatalogCategory::Npc && ext_is_animal {
                    cat = crate::names::PedCatalogCategory::Animal;
                }
                (real, String::new(), cat, true)
            } else if let Some(n) = inline_real {
                ped_named += 1;
                let mut cat = crate::names::infer_ped_category(&n);
                if cat == crate::names::PedCatalogCategory::Npc && ext_is_animal {
                    cat = crate::names::PedCatalogCategory::Animal;
                }
                (n, String::new(), cat, true)
            } else if ext.is_some() {
                let cat = if ext_is_animal {
                    crate::names::PedCatalogCategory::Animal
                } else {
                    crate::names::PedCatalogCategory::Npc
                };
                (
                    crate::names::format_unnamed_ped_fallback(cat, is_law, is_loaded, hash64),
                    String::new(),
                    cat,
                    false,
                )
            } else {
                let cat = crate::names::PedCatalogCategory::Npc;
                (
                    crate::names::format_unnamed_ped_fallback(cat, is_law, is_loaded, hash64),
                    String::new(),
                    cat,
                    false,
                )
            };

        let dlo = display_name.to_ascii_lowercase();
        let cat_tag = match category {
            crate::names::PedCatalogCategory::Player if has_display_name => " [Player]",
            crate::names::PedCatalogCategory::Animal
                if !dlo.contains("animal") && !dlo.contains("wildlife") =>
            {
                " [Animal]"
            }
            _ => "",
        };
        let law_tag = if is_law && !dlo.contains("law") { " [Law]" } else { "" };
        let loaded_tag = if is_loaded { " [Loaded]" } else { "" };
        let name = format!("{display_name}{cat_tag}{law_tag}{loaded_tag}");

        world_peds.push(PedCatalogEntry {
            name,
            display_name,
            model_name,
            category,
            has_display_name,
            is_loaded,
            is_law,
            hash64,
        });
    }
    // Named-First sort: all named skins alphabetical at the top, followed by unnamed hex entries
    // prioritized by loaded humanoid NPCs ahead of wildlife/unloaded!
    let local_player_h64 = (rvas.local_player_ped != 0)
        .then(|| reader.read::<u64>((base + rvas.local_player_ped) as usize))
        .flatten()
        .filter(|&p| p > 0x10000)
        .and_then(|p| reader.read::<u64>((p + 0x20) as usize))
        .filter(|&mi| mi > 0x10000)
        .and_then(|mi| reader.read::<u64>((mi + 0x60) as usize))
        .unwrap_or(0);
    world_peds.sort_by(|a, b| {
        b.has_display_name
            .cmp(&a.has_display_name)
            .then_with(|| {
                if a.has_display_name {
                    a.display_name
                        .to_ascii_lowercase()
                        .cmp(&b.display_name.to_ascii_lowercase())
                        .then_with(|| a.hash64.cmp(&b.hash64))
                } else {
                    let rank = |p: &PedCatalogEntry| -> u8 {
                        let is_animal = p.category == crate::names::PedCatalogCategory::Animal;
                        let is_self = local_player_h64 != 0 && p.hash64 == local_player_h64;
                        match (p.is_loaded, is_animal, is_self, p.is_law) {
                            (true, false, false, true) => 0,
                            (true, false, false, false) => 1,
                            (true, false, true, _) => 2,
                            (false, false, false, true) => 3,
                            (false, false, false, false) => 4,
                            (false, false, true, _) => 5,
                            (true, true, _, _) => 6,
                            (false, true, _, _) => 7,
                        }
                    };
                    rank(a).cmp(&rank(b)).then_with(|| a.hash64.cmp(&b.hash64))
                }
            })
    });
    append_name_scan_diag(&format!("ped_named={ped_named}/{}", world_peds.len()));
    world_peds
}

/// Safely reads the live rendered 3D camera `Mat34V` (`[right, forward, up, world_pos]`)
/// from `base + rvas.cam_mat_base` (`+0x00` right, `+0x10` fwd, `+0x20` up, `+0x30` sector-packed pos).
pub fn read_camera_mat34(
    base: u64,
    rvas: &RvaTable,
) -> Option<([f32; 3], [f32; 3], [f32; 3], [f32; 3])> {
    if base == 0 || !rvas.loaded || rvas.cam_mat_base == 0 {
        return None;
    }
    let addr = (base + rvas.cam_mat_base) as usize;
    let r = safe_read::<[f32; 4]>(addr)?;
    let f = safe_read::<[f32; 4]>(addr + 0x10)?;
    let u = safe_read::<[f32; 4]>(addr + 0x20)?;
    let p_raw = safe_read::<[u32; 4]>(addr + 0x30)?;
    let pos = unpack_sector_pos(p_raw);
    let flen = (f[0] * f[0] + f[1] * f[1] + f[2] * f[2]).sqrt();
    if !(0.5..=1.5).contains(&flen)
        || !pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0)
        || !r[..3].iter().all(|v| v.is_finite())
        || !u[..3].iter().all(|v| v.is_finite())
    {
        return None;
    }
    Some((
        [r[0], r[1], r[2]],
        [f[0] / flen, f[1] / flen, f[2] / flen],
        [u[0], u[1], u[2]],
        pos,
    ))
}

/// Safe read-only 3D camera-ray entity picker across any pool (`vehicle_pool`, `object_pool`, `ped_pool`).
/// Returns the best matching `(forward_dist_m, entity_ptr)` closest to the crosshair ray `(origin, dir)`.
pub fn find_entity_along_ray(
    base: u64,
    rvas: &RvaTable,
    pool_rva: u64,
    origin: [f32; 3],
    dir: [f32; 3],
    max_dist: f32,
    max_perp_dist: f32,
    exclude: &[u64],
) -> Option<(f32, u64)> {
    if base == 0 || !rvas.loaded || pool_rva == 0 {
        return None;
    }
    let dlen = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if dlen < 0.001 {
        return None;
    }
    let dn = [dir[0] / dlen, dir[1] / dlen, dir[2] / dlen];
    let mut reader = FastSafeReader::new();
    let pool = reader.read::<u64>((base + pool_rva) as usize)?;
    if pool < 0x10000 {
        return None;
    }
    let (storage, elem_size, max_count, flags_ptr) = (
        reader.read::<u64>((pool + rvas.pool_storage) as usize)?,
        reader.read::<u32>((pool + rvas.pool_elem_size) as usize)?,
        reader.read::<u32>((pool + rvas.pool_max_count) as usize)?,
        reader.read::<u64>((pool + rvas.pool_flags) as usize)?,
    );
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(64..=32_768).contains(&elem_size)
        || max_count == 0
        || max_count > 32_768
    {
        return None;
    }
    let mut best: Option<(f32, f32, u64)> = None; // (score, t, ent)
    for i in 0..max_count as u64 {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let ent = storage + i * u64::from(elem_size);
        if exclude.contains(&ent) {
            continue;
        }
        let Some(vtable) = reader.read::<u64>(ent as usize) else {
            continue;
        };
        if vtable < 0x10000 {
            continue;
        }
        let Some(raw_pos) = reader.read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize) else {
            continue;
        };
        let pos = unpack_sector_pos(raw_pos);
        if !pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0) {
            continue;
        }
        let vx = pos[0] - origin[0];
        let vy = pos[1] - origin[1];
        let vz = pos[2] - origin[2];
        let t = vx * dn[0] + vy * dn[1] + vz * dn[2];
        if !(1.5..=max_dist).contains(&t) {
            continue;
        }
        let v2 = vx * vx + vy * vy + vz * vz;
        let perp2 = (v2 - t * t).max(0.0);
        let allowed = max_perp_dist + t * 0.045;
        if perp2 <= allowed * allowed {
            let score = perp2.sqrt() + t * 0.03;
            if best.is_none_or(|b| score < b.0) {
                best = Some((score, t, ent));
            }
        }
    }
    best.map(|(_, t, ent)| (t, ent))
}

/// O(1) live-slot check verifying `ent` is still an active, non-freed entity inside `pool_rva`.
/// Prevents ever passing a despawned or deleted cached pointer (e.g. `LAST_SPAWNED_VEH`) into native hooks!
pub fn is_entity_live_in_pool(base: u64, rvas: &RvaTable, pool_rva: u64, ent: u64) -> bool {
    if base == 0 || !rvas.loaded || pool_rva == 0 || ent < 0x10000 {
        return false;
    }
    let Some(pool) = safe_read::<u64>((base + pool_rva) as usize) else {
        return false;
    };
    if pool < 0x10000 {
        return false;
    }
    let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
        safe_read::<u64>((pool + rvas.pool_storage) as usize),
        safe_read::<u32>((pool + rvas.pool_elem_size) as usize),
        safe_read::<u32>((pool + rvas.pool_max_count) as usize),
        safe_read::<u64>((pool + rvas.pool_flags) as usize),
    ) else {
        return false;
    };
    let elem = u64::from(elem_size);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(64..=32_768).contains(&elem_size)
        || max_count == 0
        || max_count > 32_768
        || ent < storage
    {
        return false;
    }
    let off = ent - storage;
    if off % elem != 0 {
        return false;
    }
    let idx = off / elem;
    if idx >= u64::from(max_count) {
        return false;
    }
    let valid_mask = safe_read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    let Some(fl) = safe_read::<u32>((flags_ptr + idx * 4) as usize) else {
        return false;
    };
    let slot_live = if valid_mask != 0 {
        (fl & valid_mask) == valid_mask
    } else {
        fl != 0
    };
    if !slot_live {
        return false;
    }
    safe_read::<u64>(ent as usize).is_some_and(|vt| {
        vt > 0x10000
            && vt < 0x0000_8000_0000_0000
            && safe_read::<u64>((vt + 8) as usize)
                .is_some_and(|fn_ptr| fn_ptr > 0x10000 && fn_ptr < 0x0000_8000_0000_0000)
    })
}

/// O(1) liveness validation across vehicle, ped, and object pools so cached pointers can never UAF.
pub fn is_entity_live_any(base: u64, rvas: &RvaTable, ent: u64) -> bool {
    ent > 0x10000
        && (is_entity_live_in_pool(base, rvas, rvas.vehicle_pool, ent)
            || is_entity_live_in_pool(base, rvas, rvas.ped_pool, ent)
            || is_entity_live_in_pool(base, rvas, rvas.object_pool, ent))
}

/// Universal safe read-only pool query returning active `(dist_m, entity_ptr)` sorted nearest-first.
/// Works identically across `vehicle_pool`, `ped_pool`, and `object_pool`.
pub fn find_nearby_entities_in_pool(
    base: u64,
    rvas: &RvaTable,
    pool_rva: u64,
    center: [f32; 3],
    max_dist: f32,
    exclude: &[u64],
    limit: usize,
) -> Vec<(f32, u64)> {
    if base == 0 || !rvas.loaded || pool_rva == 0 || limit == 0 {
        return Vec::new();
    }
    let mut reader = FastSafeReader::new();
    let Some(pool) = reader.read::<u64>((base + pool_rva) as usize) else {
        return Vec::new();
    };
    if pool < 0x10000 {
        return Vec::new();
    }
    let (Some(storage), Some(elem_size), Some(max_count), Some(flags_ptr)) = (
        reader.read::<u64>((pool + rvas.pool_storage) as usize),
        reader.read::<u32>((pool + rvas.pool_elem_size) as usize),
        reader.read::<u32>((pool + rvas.pool_max_count) as usize),
        reader.read::<u64>((pool + rvas.pool_flags) as usize),
    ) else {
        return Vec::new();
    };
    let valid_mask = reader.read::<u32>((pool + 0x30) as usize).unwrap_or(0);
    if storage < 0x10000
        || flags_ptr < 0x10000
        || !(64..=32_768).contains(&elem_size)
        || max_count == 0
        || max_count > 32_768
    {
        return Vec::new();
    }
    let max_d2 = max_dist * max_dist;
    let mut hits = Vec::<(f32, u64)>::new();
    for i in 0..max_count as u64 {
        let Some(fl) = reader.read::<u32>((flags_ptr + i * 4) as usize) else {
            break;
        };
        if valid_mask != 0 {
            if (fl & valid_mask) != valid_mask {
                continue;
            }
        } else if fl == 0 {
            continue;
        }
        let ent = storage + i * u64::from(elem_size);
        if exclude.contains(&ent) {
            continue;
        }
        let Some(vtable) = reader.read::<u64>(ent as usize) else {
            continue;
        };
        if vtable < 0x10000 {
            continue;
        }
        let Some(raw_pos) = reader.read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize) else {
            continue;
        };
        let pos = unpack_sector_pos(raw_pos);
        if !pos.iter().all(|v| v.is_finite() && v.abs() < 80_000.0) {
            continue;
        }
        let dx = pos[0] - center[0];
        let dy = pos[1] - center[1];
        let dz = pos[2] - center[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 <= max_d2 {
            hits.push((d2.sqrt(), ent));
        }
    }
    hits.sort_by(|a, b| a.0.total_cmp(&b.0));
    hits.truncate(limit);
    hits
}

/// Probes nearby streamed vehicles/peds/objects within 120m of `(x, y)` for a valid ground Z.
pub fn probe_ground_z_near_xy_opt(
    base: u64,
    rvas: &RvaTable,
    x: f32,
    y: f32,
    ref_z: f32,
) -> Option<f32> {
    if base == 0 || !rvas.loaded {
        return None;
    }
    let mut best_d2 = 120.0f32 * 120.0;
    let mut best_z = None;
    for pool_rva in [rvas.vehicle_pool, rvas.ped_pool, rvas.object_pool] {
        for &(_d, ent) in &find_nearby_entities_in_pool(
            base,
            rvas,
            pool_rva,
            [x, y, ref_z],
            250.0,
            &[],
            12,
        ) {
            if let Some(raw) = safe_read::<[u32; 4]>((ent + rvas.ped_pos_packed) as usize) {
                let p = unpack_sector_pos(raw);
                let d2 = (p[0] - x) * (p[0] - x) + (p[1] - y) * (p[1] - y);
                if d2 < best_d2 && p[2].is_finite() && (-50.0..=1500.0).contains(&p[2]) {
                    best_d2 = d2;
                    best_z = Some(p[2] + 1.2);
                }
            }
        }
    }
    best_z
}

/// Estimates safe ground Z near `(x, y)` by checking active world vehicles/peds/objects within 120m
/// of `(x, y)` before falling back to `fallback_z`.
pub fn probe_ground_z_near_xy(
    base: u64,
    rvas: &RvaTable,
    x: f32,
    y: f32,
    fallback_z: f32,
) -> f32 {
    probe_ground_z_near_xy_opt(base, rvas, x, y, fallback_z).unwrap_or(fallback_z)
}

fn sanitize_filename(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .collect();
    clean.trim().to_owned()
}

fn list_json_stems(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension()?.eq_ignore_ascii_case("json") {
                Some(p.file_stem()?.to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

fn parse_json_f32(body: &str, key: &str) -> Option<f32> {
    let needle = format!("\"{key}\"");
    let pos = body.find(&needle)?;
    let rest = &body[pos + needle.len()..];
    let colon = rest.find(':')?;
    let tok = rest[colon + 1..]
        .trim_start()
        .split(|c: char| c == ',' || c == '}' || c == '\n' || c == '\r')
        .next()?
        .trim();
    tok.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn parse_json_bool(body: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let pos = body.find(&needle)?;
    let rest = &body[pos + needle.len()..];
    let colon = rest.find(':')?;
    let tok = rest[colon + 1..]
        .trim_start()
        .split(|c: char| c == ',' || c == '}' || c == '\n' || c == '\r')
        .next()?
        .trim();
    match tok {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_json_vec3(body: &str, key: &str) -> Option<[f32; 3]> {
    let needle = format!("\"{key}\"");
    let pos = body.find(&needle)?;
    let rest = &body[pos + needle.len()..];
    let open = rest.find('[')?;
    let close = rest[open..].find(']')?;
    let nums: Vec<f32> = rest[open + 1..open + close]
        .split(',')
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .collect();
    if let [a, b, c] = nums[..]
        && a.is_finite()
        && b.is_finite()
        && c.is_finite()
    {
        Some([a, b, c])
    } else {
        None
    }
}

fn parse_json_rgb(body: &str, key: &str) -> Option<[u8; 3]> {
    let v = parse_json_vec3(body, key)?;
    Some([
        v[0].clamp(0.0, 255.0).round() as u8,
        v[1].clamp(0.0, 255.0).round() as u8,
        v[2].clamp(0.0, 255.0).round() as u8,
    ])
}

/// Lists saved custom vehicle preset names in `GotTwoApples/Vehicles/*.json`.
pub fn list_saved_vehicles(stuff_dir: &Path) -> Vec<String> {
    list_json_stems(&stuff_dir.join("Vehicles"))
}

/// Saves a custom vehicle preset cleanly to `GotTwoApples/Vehicles/<name>.json`.
pub fn save_custom_vehicle(stuff_dir: &Path, veh: &SavedCustomVehicle) -> std::io::Result<()> {
    let stem = sanitize_filename(&veh.name);
    if stem.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty vehicle preset name",
        ));
    }
    let dir = stuff_dir.join("Vehicles");
    std::fs::create_dir_all(&dir)?;
    let plate: String = veh
        .plate_text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-')
        .take(8)
        .collect();
    let model_esc = escape_json_str(&veh.model_name);
    let mut mods_json = String::from("[");
    for (i, &(cat, item)) in veh.mod_items.iter().enumerate() {
        if i > 0 {
            mods_json.push_str(", ");
        }
        mods_json.push_str(&format!(
            "{{\"cat\": \"0x{cat:08x}\", \"item\": \"0x{item:08x}\"}}"
        ));
    }
    mods_json.push(']');
    let json = format!(
        "{{\n  \"name\": \"{}\",\n  \"hash64\": \"0x{:016x}\",\n  \"model_name\": \"{}\",\n  \"primary_rgb\": [{}, {}, {}],\n  \"secondary_rgb\": [{}, {}, {}],\n  \"paint_preset_idx\": {},\n  \"mod_kit\": {},\n  \"mod_items\": {},\n  \"dirt_level\": {:.3},\n  \"invincible\": {},\n  \"power_mult\": {:.2},\n  \"plate_text\": \"{}\",\n  \"window_tint\": {},\n  \"neon_enabled\": {},\n  \"neon_rgb\": [{}, {}, {}],\n  \"neon_channels\": {},\n  \"extras_mask\": \"0x{:08x}\",\n  \"gloss\": {:.2},\n  \"livery\": {},\n  \"fuel_rate\": {:.2},\n  \"driving_style\": {},\n  \"grip_mult\": {:.2},\n  \"disable_clone_key\": {},\n  \"disable_tracker\": {}\n}}\n",
        stem,
        veh.hash64,
        model_esc,
        veh.primary_rgb[0],
        veh.primary_rgb[1],
        veh.primary_rgb[2],
        veh.secondary_rgb[0],
        veh.secondary_rgb[1],
        veh.secondary_rgb[2],
        veh.paint_preset_idx,
        veh.mod_kit,
        mods_json,
        veh.dirt_level.clamp(0.0, 1.0),
        veh.invincible,
        veh.power_mult.clamp(0.5, 10.0),
        plate,
        veh.window_tint,
        veh.neon_enabled,
        veh.neon_rgb[0],
        veh.neon_rgb[1],
        veh.neon_rgb[2],
        veh.neon_channels,
        veh.extras_mask,
        veh.gloss.clamp(0.0, 1.0),
        veh.livery,
        veh.fuel_rate.clamp(0.0, 5.0),
        veh.driving_style,
        veh.grip_mult.clamp(0.25, 2.50),
        veh.disable_clone_key,
        veh.disable_tracker,
    );
    std::fs::write(dir.join(format!("{stem}.json")), json)
}

/// Deletes a saved custom vehicle preset from `GotTwoApples/Vehicles/<name>.json`.
pub fn delete_custom_vehicle(stuff_dir: &Path, name: &str) -> bool {
    let stem = sanitize_filename(name);
    if stem.is_empty() {
        return false;
    }
    let path = stuff_dir.join("Vehicles").join(format!("{stem}.json"));
    std::fs::remove_file(path).is_ok()
}

fn parse_u32_pair_array(text: &str, key: &str, k1: &str, k2: &str) -> Vec<(u32, u32)> {
    let needle = format!("\"{key}\"");
    let Some(pos) = text.find(&needle) else {
        return Vec::new();
    };
    let rest = &text[pos + needle.len()..];
    let Some(open) = rest.find('[') else {
        return Vec::new();
    };
    let Some(close) = rest[open..].find(']') else {
        return Vec::new();
    };
    let slice = &rest[open + 1..open + close];
    let mut out = Vec::new();
    for entry in slice.split('{').skip(1) {
        let Some(body) = entry.split('}').next() else {
            continue;
        };
        let a = parse_json_hex(body, k1).unwrap_or(0) as u32;
        let b = parse_json_hex(body, k2).unwrap_or(0) as u32;
        if a != 0 || b != 0 {
            out.push((a, b));
        }
    }
    out
}

fn parse_u32_f32_pair_array(text: &str, key: &str, k1: &str, k2: &str) -> Vec<(u32, f32)> {
    let needle = format!("\"{key}\"");
    let Some(pos) = text.find(&needle) else {
        return Vec::new();
    };
    let rest = &text[pos + needle.len()..];
    let Some(open) = rest.find('[') else {
        return Vec::new();
    };
    let Some(close) = rest[open..].find(']') else {
        return Vec::new();
    };
    let slice = &rest[open + 1..open + close];
    let mut out = Vec::new();
    for entry in slice.split('{').skip(1) {
        let Some(body) = entry.split('}').next() else {
            continue;
        };
        let a = parse_json_hex(body, k1).unwrap_or(0) as u32;
        let b = parse_json_f32(body, k2).unwrap_or(0.0);
        if a != 0 && b.is_finite() {
            out.push((a, b));
        }
    }
    out
}

/// Loads a custom vehicle preset from `GotTwoApples/Vehicles/<name>.json`.
pub fn load_custom_vehicle(stuff_dir: &Path, name: &str) -> Option<SavedCustomVehicle> {
    let text = std::fs::read_to_string(stuff_dir.join("Vehicles").join(format!("{name}.json"))).ok()?;
    let neon_channels = parse_json_hex(&text, "neon_channels").unwrap_or(0x0F) as u8;
    Some(SavedCustomVehicle {
        name: extract_json_str(&text, "name").unwrap_or_else(|| name.to_owned()),
        hash64: parse_json_hex(&text, "hash64").unwrap_or(0),
        model_name: extract_json_str(&text, "model_name").unwrap_or_default(),
        primary_rgb: parse_json_rgb(&text, "primary_rgb").unwrap_or([0, 210, 255]),
        secondary_rgb: parse_json_rgb(&text, "secondary_rgb").unwrap_or([255, 68, 168]),
        paint_preset_idx: parse_json_hex(&text, "paint_preset_idx").unwrap_or(0) as u16,
        mod_kit: parse_json_hex(&text, "mod_kit").unwrap_or(0) as u32,
        mod_items: parse_u32_pair_array(&text, "mod_items", "cat", "item"),
        dirt_level: parse_json_f32(&text, "dirt_level").unwrap_or(0.0).clamp(0.0, 1.0),
        invincible: parse_json_bool(&text, "invincible").unwrap_or(false),
        power_mult: parse_json_f32(&text, "power_mult").unwrap_or(1.0).clamp(0.5, 10.0),
        plate_text: extract_json_str(&text, "plate_text").unwrap_or_else(|| "TIDE".into()),
        window_tint: parse_json_hex(&text, "window_tint").unwrap_or(0) as u8,
        neon_enabled: parse_json_bool(&text, "neon_enabled").unwrap_or(neon_channels != 0),
        neon_rgb: parse_json_rgb(&text, "neon_rgb").unwrap_or([0, 210, 255]),
        neon_channels,
        extras_mask: parse_json_hex(&text, "extras_mask").unwrap_or(0) as u32,
        gloss: parse_json_f32(&text, "gloss").unwrap_or(0.5).clamp(0.0, 1.0),
        livery: parse_json_hex(&text, "livery").unwrap_or(0) as u8,
        fuel_rate: parse_json_f32(&text, "fuel_rate").unwrap_or(1.0).clamp(0.0, 5.0),
        driving_style: parse_json_hex(&text, "driving_style").unwrap_or(0) as u8,
        grip_mult: parse_json_f32(&text, "grip_mult").unwrap_or(1.0).clamp(0.25, 2.50),
        disable_clone_key: parse_json_bool(&text, "disable_clone_key").unwrap_or(false),
        disable_tracker: parse_json_bool(&text, "disable_tracker").unwrap_or(false),
    })
}

/// Lists saved Object Spooner scene names in `GotTwoApples/Spooner/*.json`.
pub fn list_spooner_scenes(stuff_dir: &Path) -> Vec<String> {
    list_json_stems(&stuff_dir.join("Spooner"))
}

/// W10A: Lists saved Stunt/Spooner Maps stored in `GotTwoApples/Maps/*.json`.
pub fn list_spooner_maps(stuff_dir: &Path) -> Vec<String> {
    list_json_stems(&stuff_dir.join("Maps"))
}

/// W10A: Saves a Spooner/Stunt Map (full 6-DOF transforms, freeze/god/alpha/scale/collision &
/// attachments) into `GotTwoApples/Maps/<name>.json`.
pub fn save_spooner_map(stuff_dir: &Path, map: &SavedSpoonerScene) -> std::io::Result<()> {
    save_spooner_scene_in_folder(stuff_dir, "Maps", map)
}

/// W10A: Loads a saved Spooner/Stunt Map from `GotTwoApples/Maps/<name>.json`.
pub fn load_spooner_map(stuff_dir: &Path, name: &str) -> Option<SavedSpoonerScene> {
    load_spooner_scene_in_folder(stuff_dir, "Maps", name)
}

/// W10A: Deletes a saved Spooner/Stunt Map from `GotTwoApples/Maps/<name>.json`.
pub fn delete_spooner_map(stuff_dir: &Path, name: &str) -> bool {
    let stem = sanitize_filename(name);
    if stem.is_empty() {
        return false;
    }
    std::fs::remove_file(stuff_dir.join("Maps").join(format!("{stem}.json"))).is_ok()
}

/// Saves an Object Spooner scene (including 6-DOF Menya-Car attachments, bones, alpha & scale) to `GotTwoApples/Spooner/<name>.json`.
pub fn save_spooner_scene(stuff_dir: &Path, scene: &SavedSpoonerScene) -> std::io::Result<()> {
    save_spooner_scene_in_folder(stuff_dir, "Spooner", scene)
}

fn save_spooner_scene_in_folder(
    stuff_dir: &Path,
    folder: &str,
    scene: &SavedSpoonerScene,
) -> std::io::Result<()> {
    let stem = sanitize_filename(&scene.name);
    if stem.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty scene name",
        ));
    }
    let dir = stuff_dir.join(folder);
    std::fs::create_dir_all(&dir)?;
    let mut json = format!("{{\n  \"name\": \"{stem}\",\n  \"entities\": [\n");
    for (i, e) in scene.entities.iter().enumerate() {
        let comma = if i + 1 < scene.entities.len() { "," } else { "" };
        json.push_str(&format!(
            "    {{\"kind\": {}, \"hash64\": \"0x{:016x}\", \"pos\": [{:.3}, {:.3}, {:.3}], \"right\": [{:.4}, {:.4}, {:.4}], \"forward\": [{:.4}, {:.4}, {:.4}], \"up\": [{:.4}, {:.4}, {:.4}], \"frozen\": {}, \"invincible\": {}, \"attach_target\": {}, \"attach_bone\": {}, \"attach_offset\": [{:.3}, {:.3}, {:.3}], \"attach_rot\": [{:.2}, {:.2}, {:.2}], \"alpha\": {}, \"scale\": {:.3}, \"collision\": {}}}{comma}\n",
            e.kind,
            e.hash64,
            e.pos[0], e.pos[1], e.pos[2],
            e.right[0], e.right[1], e.right[2],
            e.forward[0], e.forward[1], e.forward[2],
            e.up[0], e.up[1], e.up[2],
            e.frozen,
            e.invincible,
            e.attach_target,
            e.attach_bone,
            e.attach_offset[0], e.attach_offset[1], e.attach_offset[2],
            e.attach_rot[0], e.attach_rot[1], e.attach_rot[2],
            e.alpha,
            e.scale.clamp(0.2, 5.0),
            e.collision,
        ));
    }
    json.push_str("  ]\n}\n");
    std::fs::write(dir.join(format!("{stem}.json")), json)
}

/// Loads an Object Spooner scene (including 6-DOF Menya-Car attachments) from `GotTwoApples/Spooner/<name>.json`.
pub fn load_spooner_scene(stuff_dir: &Path, name: &str) -> Option<SavedSpoonerScene> {
    load_spooner_scene_in_folder(stuff_dir, "Spooner", name)
}

fn load_spooner_scene_in_folder(
    stuff_dir: &Path,
    folder: &str,
    name: &str,
) -> Option<SavedSpoonerScene> {
    let text =
        std::fs::read_to_string(stuff_dir.join(folder).join(format!("{name}.json"))).ok()?;
    let scene_name = extract_json_str(&text, "name").unwrap_or_else(|| name.to_owned());
    let arr_pos = text.find("\"entities\"")?;
    let rest = &text[arr_pos..];
    let open = rest.find('[')?;
    let close = rest.rfind(']')?;
    let slice = &rest[open + 1..close];
    let mut entities = Vec::new();
    for entry in slice.split('{').skip(1) {
        let Some(body) = entry.split('}').next() else {
            continue;
        };
        let hash64 = parse_json_hex(body, "hash64").unwrap_or(0);
        let pos = parse_json_vec3(body, "pos").unwrap_or([0.0; 3]);
        if hash64 == 0 {
            continue;
        }
        entities.push(SavedSpoonerEntity {
            kind: parse_json_hex(body, "kind").unwrap_or(0) as u8,
            hash64,
            pos,
            right: parse_json_vec3(body, "right").unwrap_or([1.0, 0.0, 0.0]),
            forward: parse_json_vec3(body, "forward").unwrap_or([0.0, 1.0, 0.0]),
            up: parse_json_vec3(body, "up").unwrap_or([0.0, 0.0, 1.0]),
            frozen: parse_json_bool(body, "frozen").unwrap_or(false),
            invincible: parse_json_bool(body, "invincible").unwrap_or(false),
            attach_target: parse_json_hex(body, "attach_target").unwrap_or(0) as u32,
            attach_bone: parse_json_hex(body, "attach_bone").unwrap_or(0) as u8,
            attach_offset: parse_json_vec3(body, "attach_offset").unwrap_or([0.0, 1.8, 0.5]),
            attach_rot: parse_json_vec3(body, "attach_rot").unwrap_or([0.0; 3]),
            alpha: parse_json_hex(body, "alpha").unwrap_or(255) as u8,
            scale: parse_json_f32(body, "scale").unwrap_or(1.0).clamp(0.2, 5.0),
            collision: parse_json_bool(body, "collision").unwrap_or(true),
        });
    }
    Some(SavedSpoonerScene {
        name: scene_name,
        entities,
    })
}

/// Lists saved deterministic Wardrobe outfit names in `GotTwoApples/Outfits/*.json`.
pub fn list_saved_outfits(stuff_dir: &Path) -> Vec<String> {
    list_json_stems(&stuff_dir.join("Outfits"))
}

/// Saves a full Wardrobe outfit preset (base outfit handle, stacked MetaPed items, physique & morphs)
/// cleanly to `GotTwoApples/Outfits/<name>.json`.
pub fn save_outfit(stuff_dir: &Path, outfit: &SavedOutfit) -> std::io::Result<()> {
    let stem = sanitize_filename(&outfit.name);
    if stem.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty outfit name",
        ));
    }
    let dir = stuff_dir.join("Outfits");
    std::fs::create_dir_all(&dir)?;
    let mut items_json = String::from("[");
    for (i, &(item_h, var_h)) in outfit.items.iter().enumerate() {
        if i > 0 {
            items_json.push_str(", ");
        }
        items_json.push_str(&format!(
            "{{\"item\": \"0x{item_h:08x}\", \"var\": \"0x{var_h:08x}\"}}"
        ));
    }
    items_json.push(']');
    let mut morphs_json = String::from("[");
    for (i, &(expr_h, val)) in outfit.granular_morphs.iter().enumerate() {
        if i > 0 {
            morphs_json.push_str(", ");
        }
        morphs_json.push_str(&format!(
            "{{\"expr\": \"0x{expr_h:08x}\", \"val\": {:.3}}}",
            val.clamp(-2.0, 2.5)
        ));
    }
    morphs_json.push(']');
    let json = format!(
        "{{\n  \"name\": \"{stem}\",\n  \"seed\": {},\n  \"outfit_handle\": \"0x{:08x}\",\n  \"base_outfit_hash\": \"0x{:08x}\",\n  \"metaped_type\": {},\n  \"items\": {},\n  \"body_fat\": {:.3},\n  \"body_muscle\": {:.3},\n  \"body_height_cm\": {},\n  \"player_scale\": {:.3},\n  \"granular_morphs\": {}\n}}\n",
        outfit.seed,
        outfit.outfit_handle,
        outfit.outfit_handle,
        outfit.metaped_type,
        items_json,
        outfit.body_fat.clamp(0.0, 1.0),
        outfit.body_muscle.clamp(0.0, 1.0),
        outfit.body_height_cm.clamp(120, 240),
        outfit.player_scale.clamp(0.45, 2.00),
        morphs_json,
    );
    std::fs::write(dir.join(format!("{stem}.json")), json)
}

/// Deletes a saved Wardrobe outfit preset from `GotTwoApples/Outfits/<name>.json`.
pub fn delete_outfit(stuff_dir: &Path, name: &str) -> bool {
    let stem = sanitize_filename(name);
    if stem.is_empty() {
        return false;
    }
    let path = stuff_dir.join("Outfits").join(format!("{stem}.json"));
    std::fs::remove_file(path).is_ok()
}

/// Loads a saved Wardrobe outfit preset from `GotTwoApples/Outfits/<name>.json`.
pub fn load_outfit(stuff_dir: &Path, name: &str) -> Option<SavedOutfit> {
    let text = std::fs::read_to_string(stuff_dir.join("Outfits").join(format!("{name}.json"))).ok()?;
    let handle = parse_json_hex(&text, "base_outfit_hash")
        .or_else(|| parse_json_hex(&text, "outfit_handle"))
        .unwrap_or(0) as u32;
    Some(SavedOutfit {
        name: extract_json_str(&text, "name").unwrap_or_else(|| name.to_owned()),
        seed: parse_json_hex(&text, "seed").unwrap_or(0) as u32,
        outfit_handle: handle,
        metaped_type: parse_json_hex(&text, "metaped_type").unwrap_or(0xFF) as u8,
        items: parse_u32_pair_array(&text, "items", "item", "var"),
        body_fat: parse_json_f32(&text, "body_fat").unwrap_or(0.0).clamp(0.0, 1.0),
        body_muscle: parse_json_f32(&text, "body_muscle").unwrap_or(0.0).clamp(0.0, 1.0),
        body_height_cm: parse_json_hex(&text, "body_height_cm").unwrap_or(180).clamp(120, 240) as u16,
        player_scale: parse_json_f32(&text, "player_scale").unwrap_or(1.0).clamp(0.45, 2.00),
        granular_morphs: parse_u32_f32_pair_array(&text, "granular_morphs", "expr", "val"),
    })
}

/// Loads custom teleport bookmarks from `GotTwoApples/teleports.json`.
pub fn load_teleport_bookmarks(stuff_dir: &Path) -> Vec<TeleportBookmark> {
    let path = stuff_dir.join("teleports.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Some(arr_pos) = text.find("\"bookmarks\"") else {
        return Vec::new();
    };
    let rest = &text[arr_pos..];
    let Some(open) = rest.find('[') else {
        return Vec::new();
    };
    let Some(close) = rest.rfind(']') else {
        return Vec::new();
    };
    let slice = &rest[open + 1..close];
    let mut out = Vec::new();
    for entry in slice.split('{').skip(1) {
        let Some(body) = entry.split('}').next() else {
            continue;
        };
        let name = extract_json_str(body, "name").unwrap_or_default();
        if name.trim().is_empty() {
            continue;
        }
        let x = parse_json_f32(body, "x").unwrap_or(0.0);
        let y = parse_json_f32(body, "y").unwrap_or(0.0);
        let z = parse_json_f32(body, "z").unwrap_or(0.0);
        let heading_deg = parse_json_f32(body, "heading_deg").unwrap_or(0.0);
        if x.is_finite() && y.is_finite() && z.is_finite() {
            out.push(TeleportBookmark {
                name,
                x,
                y,
                z,
                heading_deg: heading_deg.rem_euclid(360.0),
            });
        }
    }
    out
}

/// Persists custom teleport bookmarks cleanly to `GotTwoApples/teleports.json`.
pub fn save_teleport_bookmarks(
    stuff_dir: &Path,
    bookmarks: &[TeleportBookmark],
) -> std::io::Result<()> {
    std::fs::create_dir_all(stuff_dir)?;
    let mut json = String::from("{\n  \"bookmarks\": [\n");
    for (i, bm) in bookmarks.iter().enumerate() {
        let comma = if i + 1 < bookmarks.len() { "," } else { "" };
        let name_esc = escape_json_str(bm.name.trim());
        json.push_str(&format!(
            "    {{\"name\": \"{name_esc}\", \"x\": {:.3}, \"y\": {:.3}, \"z\": {:.3}, \"heading_deg\": {:.1}}}{comma}\n",
            bm.x,
            bm.y,
            bm.z,
            bm.heading_deg.rem_euclid(360.0),
        ));
    }
    json.push_str("  ]\n}\n");
    std::fs::write(stuff_dir.join("teleports.json"), json)
}

/// Appends or updates a custom teleport bookmark in `GotTwoApples/teleports.json`.
pub fn add_teleport_bookmark(
    stuff_dir: &Path,
    bm: TeleportBookmark,
) -> std::io::Result<Vec<TeleportBookmark>> {
    let mut list = load_teleport_bookmarks(stuff_dir);
    if let Some(slot) = list
        .iter_mut()
        .find(|existing| existing.name.eq_ignore_ascii_case(&bm.name))
    {
        *slot = bm;
    } else {
        list.push(bm);
    }
    save_teleport_bookmarks(stuff_dir, &list)?;
    Ok(list)
}

/// Deletes a custom teleport bookmark by index from `GotTwoApples/teleports.json`.
pub fn delete_teleport_bookmark(
    stuff_dir: &Path,
    idx: usize,
) -> std::io::Result<Vec<TeleportBookmark>> {
    let mut list = load_teleport_bookmarks(stuff_dir);
    if idx < list.len() {
        list.remove(idx);
        save_teleport_bookmarks(stuff_dir, &list)?;
    }
    Ok(list)
}

/// One live equipped MetaPed clothing/hair/accessory part read from `mp_data` (`+0x50`/`+0x54`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedMetaPedPart {
    pub category_hash: u32,
    pub item_hash: u32,
    pub var_hash: u32,
}

/// Named collection of MetaPed clothing parts persisted in `<stuff_dir>/saved_outfits.json` for
/// cross-ped wardrobe part transfer (Player <-> Custom Skin <-> World NPCs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedWardrobePartPreset {
    pub name: String,
    pub mp_type: u8, // 0=Male, 1=Female
    pub parts: Vec<SavedMetaPedPart>,
}

fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

fn format_saved_part_presets_json(presets: &[SavedWardrobePartPreset]) -> String {
    let mut out = String::from("{\n  \"presets\": [\n");
    for (pi, p) in presets.iter().enumerate() {
        out.push_str(&format!(
            "    {{\n      \"name\": \"{}\",\n      \"mp_type\": {},\n      \"parts\": [\n",
            escape_json_str(&p.name),
            p.mp_type
        ));
        for (i, part) in p.parts.iter().enumerate() {
            let comma = if i + 1 < p.parts.len() { "," } else { "" };
            out.push_str(&format!(
                "        {{\"cat\": \"0x{:08X}\", \"item\": \"0x{:08X}\", \"var\": \"0x{:08X}\"}}{comma}\n",
                part.category_hash, part.item_hash, part.var_hash
            ));
        }
        let pcomma = if pi + 1 < presets.len() { "," } else { "" };
        out.push_str(&format!("      ]\n    }}{pcomma}\n"));
    }
    out.push_str("  ]\n}\n");
    out
}

fn parse_saved_part_presets_json(text: &str) -> Vec<SavedWardrobePartPreset> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(name_key) = rest.find("\"name\"") {
        let after_key = &rest[name_key + 6..];
        let Some(colon) = after_key.find(':') else {
            break;
        };
        let after_colon = after_key[colon + 1..].trim_start();
        let Some(stripped) = after_colon.strip_prefix('"') else {
            rest = after_colon;
            continue;
        };
        let mut name = String::new();
        let mut chars = stripped.char_indices();
        let mut end_idx = stripped.len();
        let mut esc = false;
        while let Some((idx, ch)) = chars.next() {
            if esc {
                name.push(ch);
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                end_idx = idx + 1;
                break;
            } else {
                name.push(ch);
            }
        }
        let body = &stripped[end_idx..];
        let Some(parts_pos) = body.find("\"parts\"") else {
            break;
        };
        let header = &body[..parts_pos];
        let mp_type = parse_json_hex(header, "mp_type").unwrap_or(0) as u8;
        let after_parts = &body[parts_pos + 7..];
        let Some(arr_open) = after_parts.find('[') else {
            break;
        };
        let arr_tail = &after_parts[arr_open + 1..];
        let Some(arr_close) = arr_tail.find(']') else {
            break;
        };
        let arr_body = &arr_tail[..arr_close];
        let mut parts = Vec::new();
        for chunk in arr_body.split('{').skip(1) {
            let entry = chunk.split('}').next().unwrap_or(chunk);
            let cat = parse_json_hex(entry, "cat").unwrap_or(0) as u32;
            let item = parse_json_hex(entry, "item").unwrap_or(0) as u32;
            let var = parse_json_hex(entry, "var").unwrap_or(0) as u32;
            if item != 0 {
                parts.push(SavedMetaPedPart {
                    category_hash: cat,
                    item_hash: item,
                    var_hash: var,
                });
            }
        }
        if !name.is_empty() && !parts.is_empty() {
            out.push(SavedWardrobePartPreset {
                name,
                mp_type,
                parts,
            });
        }
        rest = &arr_tail[arr_close + 1..];
    }
    out
}

/// Loads cross-ped wardrobe part presets from `<stuff_dir>/saved_outfits.json`.
pub fn load_saved_part_presets(stuff_dir: &Path) -> Vec<SavedWardrobePartPreset> {
    let path = stuff_dir.join("saved_outfits.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    parse_saved_part_presets_json(&text)
}

/// Saves or updates a named wardrobe part preset inside `<stuff_dir>/saved_outfits.json`.
pub fn save_part_preset(
    stuff_dir: &Path,
    preset: SavedWardrobePartPreset,
) -> std::io::Result<Vec<SavedWardrobePartPreset>> {
    std::fs::create_dir_all(stuff_dir)?;
    let mut presets = load_saved_part_presets(stuff_dir);
    if let Some(existing) = presets
        .iter_mut()
        .find(|p| p.name.eq_ignore_ascii_case(&preset.name))
    {
        *existing = preset;
    } else {
        presets.push(preset);
    }
    let path = stuff_dir.join("saved_outfits.json");
    std::fs::write(&path, format_saved_part_presets_json(&presets))?;
    Ok(presets)
}

#[cfg(test)]
mod tests {
    #[test]
    fn cached_memory_checks_still_allow_good_reads_and_refuse_bad_ones() {
        let data: Vec<u64> = (0..4096).collect();
        let addr = data.as_ptr() as usize;
        for _ in 0..3 {
            assert_eq!(safe_read::<u64>(addr + 8 * 100), Some(100));
        }
        assert_eq!(safe_read::<u64>(0x20), None);
        // Reserved but never committed: refused, and refused again (not remembered as usable).
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        // SAFETY: plain reserve, released below.
        let p = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert!(p != 0);
        assert_eq!(safe_read::<u64>(p), None);
        assert_eq!(safe_read::<u64>(p), None);
        assert!(!safe_write::<u64>(p, 1));
        // SAFETY: releasing our own reservation.
        assert_ne!(unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) }, 0);
        let mut w = 0u64;
        assert!(safe_write::<u64>(&mut w as *mut u64 as usize, 7));
        assert_eq!(w, 7);
    }

    use super::*;

    #[test]
    fn weapon_categories_and_balanced_loadout() {
        let mk = |name: &str, h: u32, firearm: bool| WeaponCatalogEntry {
            name: name.to_owned(),
            model_name: String::new(),
            category: classify_weapon_category(name, firearm).to_owned(),
            has_display_name: true,
            hash32: h,
            award_hash32: 0,
            ammo_hash32: 0,
            ammo_award_hash32: 0,
            ammo_types: u16::from(firearm),
            is_firearm: firearm,
            in_inv_db: true,
            free_award: true,
            cat_direct_ok: true,
            has_degradation: firearm,
        };
        let catalog = vec![
            mk("Combat Pistol", 0x1001, true),
            mk("Heavy Revolver", 0x1002, true),
            mk("Micro SMG", 0x2001, true),
            mk("Carbine Rifle", 0x3001, true),
            mk("Heavy Sniper", 0x3002, true),
            mk("Pump Shotgun", 0x4001, true),
            mk("RPG Launcher", 0x5001, true),
            mk("Frag Grenade", 0x5002, false),
            mk("Baseball Bat", 0x6001, false),
        ];
        assert_eq!(catalog[0].category, "Pistols & Sidearms");
        assert_eq!(catalog[2].category, "SMGs");
        assert_eq!(catalog[3].category, "Rifles & Snipers");
        assert_eq!(catalog[5].category, "Shotguns");
        assert_eq!(catalog[6].category, "Heavy & Throwables");
        assert_eq!(catalog[7].category, "Heavy & Throwables");
        assert_eq!(catalog[8].category, "Melee");

        let loadout = select_balanced_loadout(&catalog, 8);
        assert_eq!(loadout.len(), 8);
        // Must span pistols, SMGs, rifles, shotguns, heavy/throwables, and melee!
        let hashes: Vec<u32> = loadout.iter().map(|&(h, _, _)| h).collect();
        assert!(hashes.contains(&0x1001));
        assert!(hashes.contains(&0x2001));
        assert!(hashes.contains(&0x3001));
        assert!(hashes.contains(&0x4001));
        assert!(hashes.contains(&0x5001));
        assert!(hashes.contains(&0x6001));
    }

    #[test]
    fn custom_vehicle_and_spooner_scene_roundtrip() {
        let dir = std::env::temp_dir().join(format!("host_menyoo_v6_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let veh = SavedCustomVehicle {
            name: "Neon Coupe Build".into(),
            hash64: 0x1122_3344_5566_7788,
            model_name: "coupe_turbo".into(),
            primary_rgb: [0, 240, 255],
            secondary_rgb: [255, 64, 180],
            paint_preset_idx: 4,
            mod_kit: 3,
            mod_items: vec![(0x1111_0001, 0x2222_0002), (0x3333_0003, 0x4444_0004)],
            dirt_level: 0.125,
            invincible: true,
            power_mult: 2.25,
            plate_text: "TIDE99".into(),
            window_tint: 2,
            neon_enabled: true,
            neon_rgb: [12, 220, 255],
            neon_channels: 0x0F,
            extras_mask: 0x05,
            gloss: 0.9,
            livery: 2,
            fuel_rate: 0.0,
            driving_style: 7,
            grip_mult: 1.65,
            disable_clone_key: true,
            disable_tracker: true,
        };
        save_custom_vehicle(&dir, &veh).expect("save custom vehicle");
        assert_eq!(list_saved_vehicles(&dir), vec!["Neon Coupe Build"]);
        let loaded_v = load_custom_vehicle(&dir, "Neon Coupe Build").expect("load custom vehicle");
        assert_eq!(loaded_v.hash64, veh.hash64);
        assert_eq!(loaded_v.model_name, "coupe_turbo");
        assert_eq!(loaded_v.primary_rgb, veh.primary_rgb);
        assert_eq!(loaded_v.secondary_rgb, veh.secondary_rgb);
        assert_eq!(loaded_v.paint_preset_idx, 4);
        assert_eq!(loaded_v.mod_kit, 3);
        assert_eq!(loaded_v.mod_items, veh.mod_items);
        assert!((loaded_v.dirt_level - 0.125).abs() < 0.005);
        assert!(loaded_v.invincible);
        assert!((loaded_v.power_mult - 2.25).abs() < 0.01);
        assert_eq!(loaded_v.plate_text, "TIDE99");
        assert_eq!(loaded_v.window_tint, 2);
        assert!(loaded_v.neon_enabled);
        assert_eq!(loaded_v.neon_rgb, [12, 220, 255]);
        assert_eq!(loaded_v.neon_channels, 0x0F);
        assert_eq!(loaded_v.extras_mask, 0x05);
        assert_eq!(loaded_v.driving_style, 7);
        assert!((loaded_v.grip_mult - 1.65).abs() < 0.01);
        assert!(loaded_v.disable_clone_key);
        assert!(loaded_v.disable_tracker);
        assert!(delete_custom_vehicle(&dir, "Neon Coupe Build"));
        assert!(list_saved_vehicles(&dir).is_empty());

        let scene = SavedSpoonerScene {
            name: "Metro Stunt Park".into(),
            entities: vec![
                SavedSpoonerEntity {
                    kind: 0,
                    hash64: 0xAAAA_BBBB_CCCC_DDDD,
                    pos: [1420.5, -1840.25, 13.0],
                    right: [1.0, 0.0, 0.0],
                    forward: [0.0, 1.0, 0.0],
                    up: [0.0, 0.0, 1.0],
                    frozen: true,
                    invincible: true,
                    attach_target: 2,
                    attach_bone: 5,
                    attach_offset: [0.0, 1.2, 1.4],
                    attach_rot: [0.0, 0.0, 90.0],
                    alpha: 220,
                    scale: 1.25,
                    collision: true,
                },
                SavedSpoonerEntity {
                    kind: 1,
                    hash64: 0x1234_5678_9ABC_DEF0,
                    pos: [1425.0, -1835.0, 12.5],
                    right: [0.0, 1.0, 0.0],
                    forward: [-1.0, 0.0, 0.0],
                    up: [0.0, 0.0, 1.0],
                    frozen: false,
                    invincible: true,
                    attach_target: 0,
                    attach_bone: 0,
                    attach_offset: [0.0, 1.8, 0.5],
                    attach_rot: [0.0, 0.0, 0.0],
                    alpha: 255,
                    scale: 1.0,
                    collision: true,
                },
            ],
        };
        save_spooner_scene(&dir, &scene).expect("save spooner scene");
        assert_eq!(list_spooner_scenes(&dir), vec!["Metro Stunt Park"]);
        let loaded_s = load_spooner_scene(&dir, "Metro Stunt Park").expect("load spooner scene");
        assert_eq!(loaded_s.entities.len(), 2);
        assert_eq!(loaded_s.entities[0].hash64, 0xAAAA_BBBB_CCCC_DDDD);
        assert_eq!(loaded_s.entities[0].attach_target, 2);
        assert_eq!(loaded_s.entities[0].attach_bone, 5);
        assert_eq!(loaded_s.entities[0].alpha, 220);
        assert_eq!(loaded_s.entities[1].kind, 1);
        assert!((loaded_s.entities[1].pos[0] - 1425.0).abs() < 0.01);
        assert!(loaded_s.entities[0].frozen);

        let outfit = SavedOutfit {
            name: "Oceanfront Beach Linen".into(),
            seed: 42,
            outfit_handle: 0x0008_0003,
            metaped_type: 0,
            items: vec![(0x1111_AAAA, 0x2222_BBBB), (0x3333_CCCC, 0)],
            body_fat: 0.25,
            body_muscle: 0.75,
            body_height_cm: 185,
            player_scale: 1.05,
            granular_morphs: vec![(0x5555_0001, 0.4), (0x5555_0002, -0.3)],
        };
        save_outfit(&dir, &outfit).expect("save outfit");
        assert_eq!(list_saved_outfits(&dir), vec!["Oceanfront Beach Linen"]);
        let loaded_o = load_outfit(&dir, "Oceanfront Beach Linen").expect("load outfit");
        assert_eq!(loaded_o.outfit_handle, 0x0008_0003);
        assert_eq!(loaded_o.metaped_type, 0);
        assert_eq!(loaded_o.items, outfit.items);
        assert!((loaded_o.body_fat - 0.25).abs() < 0.01);
        assert!((loaded_o.body_muscle - 0.75).abs() < 0.01);
        assert_eq!(loaded_o.body_height_cm, 185);
        assert!((loaded_o.player_scale - 1.05).abs() < 0.01);
        assert_eq!(loaded_o.granular_morphs.len(), 2);
        assert!(delete_outfit(&dir, "Oceanfront Beach Linen"));
        assert!(list_saved_outfits(&dir).is_empty());

        // W9D: Teleport Bookmarks roundtrip & delete
        let bm1 = TeleportBookmark {
            name: "Pier Overlook".into(),
            x: 120.5,
            y: -450.25,
            z: 18.75,
            heading_deg: 215.0,
        };
        let bm2 = TeleportBookmark {
            name: "Downtown Heliport".into(),
            x: -880.0,
            y: 310.5,
            z: 92.0,
            heading_deg: 45.0,
        };
        let after1 = add_teleport_bookmark(&dir, bm1.clone()).expect("add bm1");
        assert_eq!(after1.len(), 1);
        let after2 = add_teleport_bookmark(&dir, bm2.clone()).expect("add bm2");
        assert_eq!(after2.len(), 2);
        let reloaded = load_teleport_bookmarks(&dir);
        assert_eq!(reloaded.len(), 2);
        assert_eq!(reloaded[0].name, "Pier Overlook");
        assert!((reloaded[1].z - 92.0).abs() < 0.01);
        let after_del = delete_teleport_bookmark(&dir, 0).expect("delete bm0");
        assert_eq!(after_del.len(), 1);
        assert_eq!(after_del[0].name, "Downtown Heliport");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outfit_id_and_hash_input_resolution() {
        let outfits = vec![
            OutfitCatalogEntry {
                name: "Outfit A".into(),
                model_name: String::new(),
                has_display_name: true,
                handle: 0x1111_2222,
                preset_idx: 0,
                is_extended: false,
            },
            OutfitCatalogEntry {
                name: "Outfit B".into(),
                model_name: String::new(),
                has_display_name: true,
                handle: 0x9859_C3DD,
                preset_idx: 1,
                is_extended: false,
            },
        ];
        assert_eq!(resolve_outfit_id_input("1", &outfits), Some((Some(1), 0x9859_C3DD)));
        assert_eq!(resolve_outfit_id_input("#0", &outfits), Some((Some(0), 0x1111_2222)));
        assert_eq!(resolve_outfit_id_input("0x9859C3DD", &outfits), Some((Some(1), 0x9859_C3DD)));
        assert_eq!(resolve_outfit_id_input("0xDEADBEEF", &outfits), Some((None, 0xDEAD_BEEF)));
        assert_eq!(resolve_outfit_id_input("beach_casual", &outfits), Some((None, joaat32_lower("beach_casual"))));
        assert_eq!(resolve_outfit_id_input("   ", &outfits), None);
    }

    #[test]
    fn saved_wardrobe_part_presets_roundtrip() {
        let dir = std::env::temp_dir().join(format!("menyoo_parts_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p1 = SavedWardrobePartPreset {
            name: "Beach Floral Set".into(),
            mp_type: 0,
            parts: vec![
                SavedMetaPedPart {
                    category_hash: 0x1111_0001,
                    item_hash: 0x2222_0002,
                    var_hash: 0x3333_0003,
                },
                SavedMetaPedPart {
                    category_hash: 0x4444_0004,
                    item_hash: 0x5555_0005,
                    var_hash: 0x6666_0006,
                },
            ],
        };
        let saved = save_part_preset(&dir, p1.clone()).expect("save part preset");
        assert_eq!(saved.len(), 1);
        let loaded = load_saved_part_presets(&dir);
        assert_eq!(loaded, vec![p1]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn c_stat_id_and_live_stats_classifier_and_dump() {
        assert_eq!(std::mem::size_of::<CStatId>(), 12);
        assert_eq!(std::mem::size_of::<CStatMapSlot>(), 0x18);
        assert_eq!(std::mem::align_of::<ScriptHandle>(), 16);
        assert_eq!(classify_live_stat_name("SP_STRENGTH_LEVEL"), LiveStatCategory::Fitness);
        assert_eq!(classify_live_stat_name("CALORIE_INTAKE"), LiveStatCategory::Fitness);
        assert_eq!(classify_live_stat_name("RELATIONSHIP_ROMANTIC"), LiveStatCategory::Relationship);
        assert_eq!(classify_live_stat_name("CRIMINAL_REPUTATION_TIER"), LiveStatCategory::Criminal);
        assert_eq!(classify_live_stat_name("MISC_COUNTER_01"), LiveStatCategory::Other);
        assert_eq!(OFFICIAL_BODY_SHAPE_PRESETS.len(), 16);

        let dir = std::env::temp_dir().join(format!("menyoo_stats_dump_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sample = vec![LiveStatEntry {
            name: "SP_STRENGTH_LEVEL".into(),
            id: CStatId { base_hash: 0x1234_5678, perm_hash: 0, prefix_hash: 0x5555_6666 },
            stat_ptr: 0x1000_2000,
            base_type: 1,
            category: LiveStatCategory::Fitness,
            int_val: 4,
            float_val: 100.0,
            bool_val: true,
            is_set: true,
        }];
        let p = save_live_stats_dump(&dir, &sample).expect("dump live stats");
        let text = std::fs::read_to_string(&p).expect("read dump");
        assert!(text.contains("SP_STRENGTH_LEVEL\tFitness\tINT\t0x12345678"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wave5_script_store_entry_and_shuffle_bag_exhausts_without_repeat() {
        assert_eq!(std::mem::size_of::<ScriptStoreEntry>(), 12);
        assert_eq!(std::mem::size_of::<UiScriptEventPayload>(), 24);
        assert_eq!(std::mem::size_of::<ScriptProgramEntrypoint>(), 12);
        assert_eq!(std::mem::size_of::<ScriptThreadStartParams>(), 32);
        let cands = candidate_script_hashes(0x1234_5678, Some("AB_TEST01"));
        assert_eq!(cands[0], 0x1234_5678);
        assert!(cands.contains(&joaat32_lower("ab_test01")));
        assert!(cands.contains(&joaat32_lower("abtest01")));
        assert!(cands.contains(&joaat32_lower("m_ab_test01")));
        assert!(cands.contains(&joaat32_lower("story_ab_test01")));
        assert!(cands.contains(&joaat32_lower("test01")));
        let mut bag = MissionShuffleBag::new(0xCAFE_BABE_1234_5678);
        let n = 145usize;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..n {
            let idx = bag.next_index(n).expect("next idx");
            assert!(idx < n);
            assert!(seen.insert(idx), "duplicate index {idx} before bag exhausted");
        }
        assert_eq!(seen.len(), n);
        assert_eq!(bag.remaining(n), 0);
        // Next pull seamlessly reshuffles a fresh cycle
        let next = bag.next_index(n).expect("reshuffled next");
        assert!(next < n);
        assert_eq!(bag.remaining(n), n - 1);
    }

    #[test]
    fn fast_safe_reader_caches_many_regions_and_rejects_null() {
        let mut reader = FastSafeReader::new();
        assert_eq!(reader.read::<u64>(0), None);
        assert_eq!(reader.read::<u64>(0x1000), None);
        let buffers: Vec<Box<[u64; 8]>> = (0..24)
            .map(|i| Box::new([i as u64 + 0x100; 8]))
            .collect();
        for (i, b) in buffers.iter().enumerate() {
            let ptr = b.as_ptr() as usize;
            assert_eq!(reader.read::<u64>(ptr), Some(i as u64 + 0x100));
            assert_eq!(reader.read::<u64>(ptr + 56), Some(i as u64 + 0x100));
        }
        assert!(!reader.regions.is_empty());
        let label = b"~y~Sports Coupe~s~\0";
        let cleaned = read_clean_cstr_name_fast(&mut reader, label.as_ptr() as u64);
        assert_eq!(cleaned.as_deref(), Some("Sports Coupe"));
    }

    #[test]
    fn walk_keys_load_from_the_shipped_files() {
        // Co-op copies' walking (coop::loco): the turn order and the game's speed-to-blend map.
        let shipped = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.json")).expect("config/rvas.json");
        assert_eq!(parse_json_hex(&shipped, "task_achieve_heading_h"), Some(0x5e5_3090));
        assert_eq!(parse_json_hex(&shipped, "ped_get_move_blend_ratio_for_speed"), Some(0x4be_6210));
        let example = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.example.json")).expect("config/rvas.example.json");
        for key in ["task_achieve_heading_h", "ped_get_move_blend_ratio_for_speed"] {
            assert_eq!(parse_json_hex(&example, key), Some(0), "{key} in rvas.example.json");
        }
        let dir = std::env::temp_dir().join(format!("menyoo_rva_walk_keys_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::fs::write(dir.join("rvas.json"), &shipped).expect("write rvas");
        let t = RvaTable::load(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((t.fn_task_achieve_heading_h, t.fn_ped_get_move_blend_ratio_for_speed), (0x5e5_3090, 0x4be_6210));
        assert_eq!((t.fn_task_go_straight_to_coord_h, t.fn_set_ped_desired_move_blend_ratio), (0x44e_7260, 0x44e_db50));
        // Phase 1 loco2 keys (docs/research/loco2/rvas-proposed.json) + current MBR getter.
        let loco2_keys: [(&str, u64); 9] = [
            ("update_ped_task_travel_speed", 0x044D_2180),
            ("ped_speed_to_mbr_inner", 0x051F_7CD0),
            ("set_entity_coords_no_offset_h", 0x0587_2C60),
            ("set_entity_coords_heading_no_offset_h", 0x01B7_4350),
            ("set_ped_desired_heading", 0x04BE_1470),
            ("set_entity_heading_h", 0x03C2_7550),
            ("get_script_task_status_h", 0x044F_5070),
            ("clear_ped_tasks_advanced_h", 0x044F_74C0),
            ("get_ped_current_move_blend_ratio", 0x04BE_9FE0),
        ];
        for (key, rva) in loco2_keys {
            assert_eq!(parse_json_hex(&shipped, key), Some(rva), "{key} in rvas.json");
            assert_eq!(parse_json_hex(&example, key), Some(0), "{key} in rvas.example.json");
        }
        assert_eq!(t.fn_update_ped_task_travel_speed, 0x044D_2180);
        assert_eq!(t.fn_ped_speed_to_mbr_inner, 0x051F_7CD0);
        assert_eq!(t.fn_set_entity_coords_no_offset_h, 0x0587_2C60);
        assert_eq!(t.fn_set_entity_coords_heading_no_offset_h, 0x01B7_4350);
        assert_eq!(t.fn_set_ped_desired_heading, 0x04BE_1470);
        assert_eq!(t.fn_set_entity_heading_h, 0x03C2_7550);
        assert_eq!(t.fn_get_script_task_status_h, 0x044F_5070);
        assert_eq!(t.fn_clear_ped_tasks_advanced_h, 0x044F_74C0);
        assert_eq!(t.fn_get_ped_current_move_blend_ratio, 0x04BE_9FE0);
    }

    #[test]
    fn population_suppression_keys_load_from_the_shipped_files() {
        // Fix 6 (docs/research/popin/NOTES.md): close follower vehicle & ped population leaks.
        let keys: [(&str, u64); 7] = [
            ("veh_density_on_roads_frame", 0x0A4A_7D18),
            ("veh_density_set_on_roads_this_frame", 0x04A9_E390),
            ("veh_density_set_this_frame", 0x04A9_E360),
            ("veh_population_budget_set", 0x03CD_C750),
            ("veh_population_budget_mgr", 0x0510_C780),
            ("wandering_ped_density_set_this_frame", 0x04BD_F080),
            ("scenario_ped_density_set_this_frame", 0x04BD_F5B0),
        ];
        let shipped = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.json"))
            .expect("config/rvas.json");
        let example = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.example.json"))
            .expect("config/rvas.example.json");
        for (key, rva) in keys {
            assert_eq!(parse_json_hex(&shipped, key), Some(rva), "{key} in rvas.json");
            assert_eq!(parse_json_hex(&example, key), Some(0), "{key} in rvas.example.json");
        }
        let dir = std::env::temp_dir().join(format!("menyoo_rva_pop_suppression_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::fs::write(dir.join("rvas.json"), &shipped).expect("write rvas");
        let t = RvaTable::load(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(t.veh_density_on_roads_frame, 0x0A4A_7D18);
        assert_eq!(t.fn_veh_density_set_on_roads_this_frame, 0x04A9_E390);
        assert_eq!(t.fn_veh_density_set_this_frame, 0x04A9_E360);
        assert_eq!(t.fn_veh_population_budget_set, 0x03CD_C750);
        assert_eq!(t.fn_veh_population_budget_mgr, 0x0510_C780);
        assert_eq!(t.fn_wandering_ped_density_set_this_frame, 0x04BD_F080);
        assert_eq!(t.fn_scenario_ped_density_set_this_frame, 0x04BD_F5B0);
    }

    #[test]
    fn blip_keys_load_from_the_shipped_files() {
        let keys: [(&str, u64); 14] = [
            ("blip_style_coop_player", 0x4849_ba91),
            ("blip_style_coop_fallback", 0xfaab_68a9),
            ("blip_add_for_entity_res", 0x029e_97c0),
            ("blip_add_for_coords_res", 0x029e_9930),
            ("blip_destroy_res", 0x058e_f0b0),
            ("blip_dtor_res", 0x01aa_ef80),
            ("blip_lookup_handle", 0x0154_46d0),
            ("set_blip_coords", 0x044e_f2d0),
            ("set_blip_sprite", 0x0154_4690),
            ("set_blip_scale", 0x044f_7db0),
            ("blip_text_ctor", 0x0375_e010),
            ("blip_set_text_direct", 0x00c1_b770),
            ("blip_text_dtor", 0x00c1_b950),
            ("blip_set_text_by_hash", 0x020f_47f0),
        ];
        let shipped = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.json")).expect("config/rvas.json");
        let example = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.example.json")).expect("config/rvas.example.json");
        for (key, rva) in keys {
            assert_eq!(parse_json_hex(&shipped, key), Some(rva), "{key} in rvas.json");
            assert_eq!(parse_json_hex(&example, key), Some(0), "{key} in rvas.example.json");
        }
        let dir = std::env::temp_dir().join(format!("menyoo_rva_blip_keys_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::fs::write(dir.join("rvas.json"), &shipped).expect("write rvas");
        let t = RvaTable::load(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((t.blip_style_coop_player, t.blip_style_coop_fallback), (0x4849_ba91, 0xfaab_68a9));
        assert_eq!((t.fn_blip_add_for_entity_res, t.fn_blip_add_for_coords_res), (0x029e_97c0, 0x029e_9930));
        assert_eq!((t.fn_blip_destroy_res, t.fn_blip_dtor_res, t.fn_blip_lookup_handle), (0x058e_f0b0, 0x01aa_ef80, 0x0154_46d0));
        assert_eq!((t.fn_set_blip_coords, t.fn_set_blip_sprite, t.fn_set_blip_scale), (0x044e_f2d0, 0x0154_4690, 0x044f_7db0));
        assert_eq!((t.fn_blip_text_ctor, t.fn_blip_set_text_direct, t.fn_blip_text_dtor, t.fn_blip_set_text_by_hash), (0x0375_e010, 0x00c1_b770, 0x00c1_b950, 0x020f_47f0));
    }

    #[test]
    fn radio_keys_load_from_the_shipped_files() {
        let keys: [(&str, u64); 17] = [
            ("g_radio_audio_entity", 0x0AB5_CDF8),
            ("veh_has_radio_player", 0x0512_3680),
            ("veh_get_emitter_const", 0x04FD_45C0),
            ("veh_get_emitter_mut", 0x0183_B510),
            ("radio_mgr_find_station_by_hash", 0x009C_9040),
            ("radio_override_ctor", 0x014E_4890),
            ("radio_emitter_push_override", 0x014E_4FC0),
            ("station_get_current_track", 0x0510_3000),
            ("track_get_current_time", 0x051D_3B90),
            ("track_get_duration", 0x04FC_4550),
            ("station_clock_lookup", 0x051D_3C40),
            ("station_skip_current_track_to_time", 0x0246_0B30),
            ("station_find_sound", 0x0246_07A0),
            ("station_clear_queue", 0x0243_03A0),
            ("station_enqueue_track", 0x0245_E150),
            ("track_req_ctor", 0x009B_2EC0),
            ("audio_meta_lookup_slot", 0x0508_6440),
        ];
        let shipped = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.json")).expect("config/rvas.json");
        let example = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.example.json")).expect("config/rvas.example.json");
        for (key, rva) in keys {
            assert_eq!(parse_json_hex(&shipped, key), Some(rva), "{key} in rvas.json");
            assert_eq!(parse_json_hex(&example, key), Some(0), "{key} in rvas.example.json");
        }
        let dir = std::env::temp_dir().join(format!("menyoo_rva_radio_keys_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::fs::write(dir.join("rvas.json"), &shipped).expect("write rvas");
        let t = RvaTable::load(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(t.g_radio_audio_entity, 0x0AB5_CDF8);
        assert_eq!((t.fn_veh_has_radio_player, t.fn_veh_get_emitter_const, t.fn_veh_get_emitter_mut), (0x0512_3680, 0x04FD_45C0, 0x0183_B510));
        assert_eq!((t.fn_radio_mgr_find_station_by_hash, t.fn_radio_override_ctor, t.fn_radio_emitter_push_override), (0x009C_9040, 0x014E_4890, 0x014E_4FC0));
        assert_eq!((t.fn_station_get_current_track, t.fn_track_get_current_time, t.fn_track_get_duration, t.fn_station_clock_lookup), (0x0510_3000, 0x051D_3B90, 0x04FC_4550, 0x051D_3C40));
        assert_eq!((t.fn_station_skip_current_track_to_time, t.fn_station_find_sound, t.fn_station_clear_queue, t.fn_station_enqueue_track, t.fn_track_req_ctor, t.fn_audio_meta_lookup_slot), (0x0246_0B30, 0x0246_07A0, 0x0243_03A0, 0x0245_E150, 0x009B_2EC0, 0x0508_6440));
    }

    #[test]
    fn car_input_keys_load_from_the_shipped_files() {
        // Car copies driven by their driver's controls (docs/research/carinput/rvas-proposed.json).
        let keys: [(&str, u64); 14] = [
            ("veh_ci_store", 0x163_1990),
            ("veh_ci_store_comp", 0x529_9a50),
            ("veh_ci_fetch", 0x4ec_2da0),
            ("veh_ci_def_of", 0x4ec_2f60),
            ("veh_get_throttle_from_comp", 0x4ec_2d60),
            ("veh_get_brake_from_comp", 0x4ec_2f00),
            ("veh_get_handbrake_from_comp", 0x4fc_f9d0),
            ("veh_set_ci_float_h", 0x5d9_6b10),
            ("veh_set_ci_enabled_h", 0x382_6c90),
            ("veh_tryget_ci_value_h", 0x382_6d90),
            ("veh_set_brake_h", 0x4a9_edb0),
            ("veh_set_handbrake_h", 0x5e8_b6b0),
            ("veh_keep_engine_on_abandoned_h", 0x4a9_cf60),
            ("veh_set_driving_inputs", 0x185_dac0),
        ];
        let shipped = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.json")).expect("config/rvas.json");
        let example = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.example.json")).expect("config/rvas.example.json");
        for (key, rva) in keys {
            assert_eq!(parse_json_hex(&shipped, key), Some(rva), "{key} in rvas.json");
            assert_eq!(parse_json_hex(&example, key), Some(0), "{key} in rvas.example.json");
        }
        let dir = std::env::temp_dir().join(format!("menyoo_rva_carinput_keys_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::fs::write(dir.join("rvas.json"), &shipped).expect("write rvas");
        let t = RvaTable::load(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((t.fn_veh_ci_store, t.fn_veh_ci_fetch, t.fn_veh_ci_def_of), (0x163_1990, 0x4ec_2da0, 0x4ec_2f60));
        assert_eq!(
            (t.fn_veh_get_throttle_from_comp, t.fn_veh_get_brake_from_comp, t.fn_veh_get_handbrake_from_comp),
            (0x4ec_2d60, 0x4ec_2f00, 0x4fc_f9d0)
        );
        assert_eq!((t.fn_veh_set_ci_float_h, t.fn_veh_set_ci_enabled_h, t.fn_veh_keep_engine_on_abandoned_h), (0x5d9_6b10, 0x382_6c90, 0x4a9_cf60));
        assert_eq!((t.fn_veh_ci_store_comp, t.fn_veh_tryget_ci_value_h, t.fn_veh_set_driving_inputs), (0x529_9a50, 0x382_6d90, 0x185_dac0));
        assert_eq!((t.fn_veh_set_brake_h, t.fn_veh_set_handbrake_h), (0x4a9_edb0, 0x5e8_b6b0));
        // Already there and used with them.
        assert_eq!((t.fn_veh_steer_comp, t.fn_veh_get_steering_from_comp), (0x4ec_2d10, 0x549_43e0));
    }

    #[test]
    fn misnamed_police_keys_load_under_their_real_names() {
        // Older rvas.json files call the dispatch and alert-suppression inners by the names of
        // natives they are not (docs/research/police Q3): they still load, into the right fields,
        // and the new names win when both are there.
        let old = r#"{ "set_police_ignore_player": "0x2f522c0", "set_everyone_ignore_player": "0x2f52320" }"#;
        assert_eq!(parse_json_hex_alias(old, "set_wanted_alert_suppression_blocked", "set_police_ignore_player"), 0x2f5_22c0);
        assert_eq!(parse_json_hex_alias(old, "set_dispatch_cops_for_player", "set_everyone_ignore_player"), 0x2f5_2320);
        let both = r#"{ "set_dispatch_cops_for_player": "0x1234", "set_everyone_ignore_player": "0x2f52320", "set_police_ignore_player_h": "0x3e95c70" }"#;
        assert_eq!(parse_json_hex_alias(both, "set_dispatch_cops_for_player", "set_everyone_ignore_player"), 0x1234);
        // A zero new key (the example file) falls back to the old one; neither: 0.
        let zero = r#"{ "set_dispatch_cops_for_player": "0x0", "set_everyone_ignore_player": "0x2f52320" }"#;
        assert_eq!(parse_json_hex_alias(zero, "set_dispatch_cops_for_player", "set_everyone_ignore_player"), 0x2f5_2320);
        assert_eq!(parse_json_hex_alias("{}", "set_dispatch_cops_for_player", "set_everyone_ignore_player"), 0);
        // The real natives' keys are not mistaken for the old names.
        assert_eq!(parse_json_hex(both, "set_police_ignore_player"), None);
        // Through the loader, with the shipped files: every police key is there.
        let dir = std::env::temp_dir().join(format!("menyoo_rva_police_keys_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let shipped = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.json")).expect("config/rvas.json");
        std::fs::write(dir.join("rvas.json"), &shipped).expect("write rvas");
        let t = RvaTable::load(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((t.fn_set_wanted_alert_suppression_blocked, t.fn_set_dispatch_cops_for_player), (0x2f5_22c0, 0x2f5_2320));
        assert_eq!((t.fn_set_police_ignore_player_h, t.fn_set_everyone_ignore_player_h), (0x3e9_5c70, 0x3e9_6610));
        assert_eq!((t.fn_veh_set_emergency_siren_state_h, t.fn_veh_set_siren_no_driver_h), (0x4aa_26a0, 0x5e8_f9c0));
        assert_eq!((t.fn_veh_is_law_enforcement_h, t.fn_ped_is_cop_h), (0x4aa_8490, 0x5dc_3680));
        assert_eq!((t.dispatch_unit_table, t.dispatch_unit_count, t.dispatch_rec_ped_off, t.dispatch_rec_player_off), (0x999_9c80, 0x999_9ff8, 0x58, 0x88));
        let example = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config/rvas.example.json")).expect("config/rvas.example.json");
        for key in [
            "set_wanted_alert_suppression_blocked",
            "set_dispatch_cops_for_player",
            "set_police_ignore_player_h",
            "set_everyone_ignore_player_h",
            "veh_set_emergency_siren_state_h",
            "veh_set_siren_no_driver_h",
            "veh_is_law_enforcement_h",
            "ped_is_cop_h",
            "dispatch_unit_table",
            "dispatch_unit_count",
            "dispatch_rec_ped_off",
            "dispatch_rec_player_off",
        ] {
            assert_eq!(parse_json_hex(&example, key), Some(0), "{key} in rvas.example.json");
        }
    }

    #[test]
    fn rva_table_load_accepts_keys_it_no_longer_parses() {
        // Installed rvas.json files still carry keys the trainer stopped reading in the
        // 2026-12-08 cleanup: they must load as before and stay reachable by name (plugins).
        let dir = std::env::temp_dir().join(format!("menyoo_rva_extra_keys_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let json = r#"{
            "schema_version": 28,
            "globals": { "local_player_ped": "0x01234560", "cheat_table": "0x00C0FFEE" },
            "functions": {
                "main_tick_callsite": "0x00100000",
                "wake_physics": "0x00200000",
                "audio_play_pain": "0x00300000"
            }
        }"#;
        std::fs::write(dir.join("rvas.json"), json).expect("write rvas");
        let t = RvaTable::load(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(t.loaded);
        assert_eq!(t.local_player_ped, 0x0123_4560);
        assert_eq!(t.main_tick_callsite, 0x0010_0000);
        assert_eq!(t.lookup_by_name("cheat_table"), Some(0x00C0_FFEE));
        assert_eq!(t.lookup_by_name("wake_physics"), Some(0x0020_0000));
    }

    #[test]
    fn rva_table_lookup_by_name_and_safe_bytes_roundtrip() {
        let json = r#"{
            "schema_version": 19,
            "globals": {
                "local_player_ped": "0x01234560",
                "current_vehicle": "0x02345670",
                "zero_entry": "0x0"
            },
            "functions": {
                "custom_wave7_fn": "0x00ABCDEF"
            }
        }"#;
        let mut t = RvaTable::default();
        t.raw_rvas = parse_all_json_hex_pairs(json);
        t.ped_pool = 0x0555_0000;
        assert_eq!(t.lookup_by_name("local_player_ped"), Some(0x0123_4560));
        assert_eq!(t.lookup_by_name("current_vehicle"), Some(0x0234_5670));
        assert_eq!(t.lookup_by_name("custom_wave7_fn"), Some(0x00AB_CDEF));
        assert_eq!(t.lookup_by_name("ped_pool"), Some(0x0555_0000));
        assert_eq!(t.lookup_by_name("zero_entry"), None);
        assert_eq!(t.lookup_by_name("nonexistent_key"), None);

        let mut buf = [0xAAu8, 0xBB, 0xCC, 0xDD];
        let mut out = [0u8; 4];
        assert!(safe_read_bytes(buf.as_ptr() as usize, &mut out));
        assert_eq!(out, [0xAA, 0xBB, 0xCC, 0xDD]);
        assert!(safe_write_bytes(buf.as_mut_ptr() as usize, &[1, 2, 3, 4]));
        assert_eq!(buf, [1, 2, 3, 4]);
        assert!(!safe_read_bytes(0x100, &mut out));
        assert!(!safe_write_bytes(0x100, &[1, 2, 3, 4]));

        // Schema v20 (Wave 8) RVA/offset/global parsing & populated_count coverage
        let dir = std::env::temp_dir().join(format!("menyoo_rva_v20_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let v20_json = r#"{
            "schema_version": 20,
            "globals": { "veh_tracker_cat_hash": "0x11223344" },
            "offsets": { "veh_tracker_flags_off": "0x10", "veh_tracker_timer_off": "0x20" },
            "functions": {
                "get_veh_mod_by_cat": "0x00100000",
                "get_veh_tracker_comp": "0x00200000",
                "set_entity_collision": "0x00300000"
            }
        }"#;
        std::fs::write(dir.join("rvas.json"), "{}").expect("write empty rvas");
        let base_count = RvaTable::load(&dir).populated_count();
        std::fs::write(dir.join("rvas.json"), v20_json).expect("write v20 rvas");
        let parsed = RvaTable::load(&dir);
        assert_eq!(parsed.veh_tracker_cat_hash, 0x1122_3344);
        assert_eq!(parsed.veh_tracker_flags_off, 0x10);
        assert_eq!(parsed.veh_tracker_timer_off, 0x20);
        assert_eq!(parsed.fn_get_veh_mod_by_cat, 0x0010_0000);
        assert_eq!(parsed.fn_get_veh_tracker_comp, 0x0020_0000);
        assert_eq!(parsed.fn_set_entity_collision, 0x0030_0000);
        assert_eq!(parsed.populated_count(), base_count + 6);

        // Schema v21 (Wave 9 Phase 2 + W10 Entity Attach + veh_mod_categories)
        let v21_json = r#"{
            "schema_version": 21,
            "globals": {
                "time_scale_max_mode": "0x00400010",
                "fw_timer_time_scale": "0x00400020",
                "metaped_cat_haircolor": "0x12345678"
            },
            "offsets": {
                "wep_item_info_off": "0x28",
                "wep_holder_info_off": "0x10",
                "wep_info_tbs_min_off": "0x160",
                "wep_info_tbs_max_off": "0x164",
                "wep_info_tbs_cache_off": "0x168",
                "wep_info_spinup_off": "0x16c",
                "mp_item_parent_hash_off": "0x04",
                "mp_item_var_count_off": "0x0c",
                "mp_item_var_ptr_off": "0x10",
                "mp_item_var_stride": "0xb8"
            },
            "functions": {
                "veh_wash_native": "0x00500001",
                "worldprobe_raycast_sync": "0x00500002",
                "start_script_fire_timed": "0x00500003",
                "attach_entity_to_entity": "0x00500004",
                "detach_entity": "0x00500005"
            },
            "veh_mod_categories": {
                "Spoiler": "0xAABBCC01",
                "Engine": "0xAABBCC02",
                "EmptyZero": "0x0"
            }
        }"#;
        std::fs::write(dir.join("rvas.json"), v21_json).expect("write v21 rvas");
        let parsed21 = RvaTable::load(&dir);
        assert_eq!(parsed21.time_scale_max_mode, 0x0040_0010);
        assert_eq!(parsed21.fw_timer_time_scale, 0x0040_0020);
        assert_eq!(parsed21.metaped_cat_haircolor, 0x1234_5678);
        assert_eq!(parsed21.wep_info_tbs_min_off, 0x160);
        assert_eq!(parsed21.mp_item_var_stride, 0xb8);
        assert_eq!(parsed21.fn_worldprobe_raycast_sync, 0x0050_0002);
        assert_eq!(parsed21.fn_attach_entity_to_entity, 0x0050_0004);
        assert_eq!(parsed21.fn_detach_entity, 0x0050_0005);
        assert_eq!(parsed21.veh_mod_categories.len(), 2);
        assert_eq!(parsed21.veh_mod_category_label(0xAABB_CC01), Some("Spoiler"));
        assert_eq!(parsed21.veh_mod_category_hash("engine"), 0xAABB_CC02);

        // Schema v23 parsing + CBlip +0x20 / eBlipState > 3 verification (strictly cleanroom dummy values)
        let v23_json = r#"{
            "schema_version": 23,
            "globals": {
                "map_target_mode": "0x00600001",
                "fow_map_primary": "0x11223344",
                "clipset_protag_a_move": "0x22334455",
                "item_hash_backpack": "0x33445566"
            },
            "functions": {
                "set_minimap_fow_enabled": "0x00700001",
                "metaped_get_variations": "0x00700002",
                "ped_set_metabolism_full": "0x00700003"
            }
        }"#;
        std::fs::write(dir.join("rvas.json"), v23_json).expect("write v23 rvas");
        let parsed23 = RvaTable::load(&dir);
        assert_eq!(parsed23.map_target_mode, 0x0060_0001);
        assert_eq!(parsed23.fow_map_primary, 0x1122_3344);
        assert_eq!(parsed23.clipset_protag_a_move, 0x2233_4455);
        assert_eq!(parsed23.item_hash_backpack, 0x3344_5566);
        assert_eq!(parsed23.fn_set_minimap_fow_enabled, 0x0070_0001);
        assert_eq!(parsed23.fn_metaped_get_variations, 0x0070_0002);
        assert_eq!(parsed23.fn_ped_set_metabolism_full, 0x0070_0003);

        // Schema v24 parsing verification (strictly cleanroom dummy values)
        let v24_json = r#"{
            "schema_version": 24,
            "globals": {
                "uiapp_hash_progress": "0x44556677",
                "metaped_cat_backpack": "0x55667788",
                "metaped_bag_duffel_7": "0x66778899",
                "map_marker_active_id": "0x00800001",
                "g_speech_queue_count": "0x00800002"
            },
            "offsets": {
                "fow_mgr_hide_flag_off": "0xf1",
                "fow_mgr_hide_render_off": "0x110",
                "fow_layer_revealed_all_off": "0xdd",
                "motion_active_clipset_off": "0xe4"
            },
            "functions": {
                "launch_uiapp_by_hash_ret": "0x00900001",
                "fow_is_layer_revealed_all": "0x00900002"
            }
        }"#;
        std::fs::write(dir.join("rvas.json"), v24_json).expect("write v24 rvas");
        let parsed24 = RvaTable::load(&dir);
        assert_eq!(parsed24.uiapp_hash_progress, 0x4455_6677);
        assert_eq!(parsed24.metaped_cat_backpack, 0x5566_7788);
        assert_eq!(parsed24.metaped_bag_duffels[7], 0x6677_8899);
        assert_eq!(parsed24.map_marker_active_id, 0x0080_0001);
        assert_eq!(parsed24.g_speech_queue_count, 0x0080_0002);
        assert_eq!(parsed24.fow_mgr_hide_flag_off, 0xf1);
        assert_eq!(parsed24.fow_mgr_hide_render_off, 0x110);
        assert_eq!(parsed24.fow_layer_revealed_all_off, 0xdd);
        assert_eq!(parsed24.motion_active_clipset_off, 0xe4);
        assert_eq!(parsed24.fn_launch_uiapp_by_hash_ret, 0x0090_0001);
        assert_eq!(parsed24.fn_fow_is_layer_revealed_all, 0x0090_0002);

        // Schema v25 parsing verification (strictly cleanroom dummy values)
        let v25_json = r#"{
            "schema_version": 25,
            "globals": {
                "metaped_cat_bags_3d": "0x11223344",
                "metaped_cat_fannypack": "0x22334455",
                "metaped_bag_duffel_f_7": "0x33445566",
                "g_loco_manager": "0x00810001",
                "loco_motion_type_table_groups": "0x00810002",
                "loco_motion_type_table_ptr": "0x00810003",
                "loco_mt_stairs": "0x778899aa"
            },
            "offsets": {
                "inv_item_def_off": "0x38",
                "inv_def_hash_off": "0x08",
                "loco_ctrl_off": "0x1000",
                "loco_arch_hash_off": "0x1100",
                "loco_arch_ptr_off": "0x1108"
            },
            "functions": {
                "get_ped_loco_comp": "0x00910001",
                "set_ped_movement_style": "0x00910002",
                "reset_ped_movement_style": "0x00910003",
                "get_ped_movement_style": "0x00910004",
                "loco_has_motion_type": "0x00910005"
            }
        }"#;
        std::fs::write(dir.join("rvas.json"), v25_json).expect("write v25 rvas");
        let parsed25 = RvaTable::load(&dir);
        assert_eq!(parsed25.metaped_cat_bags_3d, 0x1122_3344);
        assert_eq!(parsed25.metaped_cat_fannypack, 0x2233_4455);
        assert_eq!(parsed25.metaped_bag_duffels_f[7], 0x3344_5566);
        assert_eq!(parsed25.g_loco_manager, 0x0081_0001);
        assert_eq!(parsed25.loco_motion_type_table_groups, 0x0081_0002);
        assert_eq!(parsed25.loco_motion_type_table_ptr, 0x0081_0003);
        assert_eq!(parsed25.loco_mt_stairs, 0x7788_99aa);
        assert_eq!(parsed25.inv_item_def_off, 0x38);
        assert_eq!(parsed25.inv_def_hash_off, 0x08);
        assert_eq!(parsed25.loco_ctrl_off, 0x1000);
        assert_eq!(parsed25.loco_arch_hash_off, 0x1100);
        assert_eq!(parsed25.loco_arch_ptr_off, 0x1108);
        assert_eq!(parsed25.fn_get_ped_loco_comp, 0x0091_0001);
        assert_eq!(parsed25.fn_set_ped_movement_style, 0x0091_0002);
        assert_eq!(parsed25.fn_reset_ped_movement_style, 0x0091_0003);
        assert_eq!(parsed25.fn_get_ped_movement_style, 0x0091_0004);
        assert_eq!(parsed25.fn_loco_has_motion_type, 0x0091_0005);

        // Schema v26 parsing verification (strictly cleanroom dummy values)
        let v26_json = r#"{
            "schema_version": 26,
            "globals": {
                "g_is_game_paused": "0x00820001",
                "inv_invalid_tx_id": "0x00820002",
                "uiapp_cat_missions_ch1": "0x44556601",
                "uiapp_cat_missions_card": "0x44556602",
                "uiapp_deeplink_flags": "0x44556603"
            },
            "offsets": {
                "ped_vtable_get_speech_off": "0x168",
                "audio_ent_vtable_get_comp_mgr_off": "0x160",
                "model_info_animal_audio_hash_off": "0x194"
            },
            "hooks": {
                "pause_safe_tick_callsite": "0x00830001",
                "pause_safe_tick_orig_target": "0x00830002"
            },
            "functions": {
                "task_put_ped_into_melee": "0x00920001",
                "get_ped_speech_entity_direct": "0x00920002",
                "get_component_by_hash_alt": "0x00920003",
                "get_game_dat_mgr": "0x00920004",
                "game_dat_lookup_class": "0x00920005",
                "inv_lookup_item_db": "0x00920006",
                "is_game_paused": "0x00920007"
            }
        }"#;
        std::fs::write(dir.join("rvas.json"), v26_json).expect("write v26 rvas");
        let parsed26 = RvaTable::load(&dir);
        assert_eq!(parsed26.g_is_game_paused, 0x0082_0001);
        assert_eq!(parsed26.inv_invalid_tx_id, 0x0082_0002);
        assert_eq!(parsed26.uiapp_cat_missions_ch1, 0x4455_6601);
        assert_eq!(parsed26.uiapp_cat_missions_card, 0x4455_6602);
        assert_eq!(parsed26.uiapp_deeplink_flags, 0x4455_6603);
        assert_eq!(parsed26.ped_vtable_get_speech_off, 0x168);
        assert_eq!(parsed26.audio_ent_vtable_get_comp_mgr_off, 0x160);
        assert_eq!(parsed26.model_info_animal_audio_hash_off, 0x194);
        assert_eq!(parsed26.pause_safe_tick_callsite, 0x0083_0001);
        assert_eq!(parsed26.pause_safe_tick_orig_target, 0x0083_0002);
        assert_eq!(parsed26.fn_task_put_ped_into_melee, 0x0092_0001);
        assert_eq!(parsed26.fn_get_ped_speech_entity_direct, 0x0092_0002);
        assert_eq!(parsed26.fn_get_component_by_hash_alt, 0x0092_0003);
        assert_eq!(parsed26.fn_get_game_dat_mgr, 0x0092_0004);
        assert_eq!(parsed26.fn_game_dat_lookup_class, 0x0092_0005);
        assert_eq!(parsed26.fn_inv_lookup_item_db, 0x0092_0006);
        assert_eq!(parsed26.fn_is_game_paused, 0x0092_0007);

        // Schema v27 parsing verification (strictly cleanroom dummy values)
        let v27_json = r#"{
            "schema_version": 27,
            "globals": {
                "metaped_cat_back_gear": "0x55000001",
                "metaped_bag_body_backpack_f": "0x55000002",
                "metaped_bag_body_backpack_m": "0x55000003",
                "metaped_bag_body_loot_4": "0x55000004",
                "animal_vocal_ctx_default": "0x55000005",
                "script_hash_standalone_0arg": "0x55000006"
            },
            "offsets": {
                "health_comp_cur_off": "0x38",
                "health_comp_max_off": "0x40"
            },
            "functions": {
                "get_ped_health_comp": "0x00930001",
                "health_comp_set_health": "0x00930002",
                "health_comp_is_dead": "0x00930003",
                "get_ped_speech_ent_direct": "0x00930004",
                "speech_play_sound_hash": "0x00930005"
            }
        }"#;
        std::fs::write(dir.join("rvas.json"), v27_json).expect("write v27 rvas");
        let parsed27 = RvaTable::load(&dir);
        assert_eq!(parsed27.metaped_cat_back_gear, 0x5500_0001);
        assert_eq!(parsed27.metaped_bag_body_backpack_f, 0x5500_0002);
        assert_eq!(parsed27.metaped_bag_body_backpack_m, 0x5500_0003);
        assert_eq!(parsed27.metaped_bag_body_loot[4], 0x5500_0004);
        assert_eq!(parsed27.animal_vocal_ctx_default, 0x5500_0005);
        assert_eq!(parsed27.script_hash_standalone_0arg, 0x5500_0006);
        assert_eq!(parsed27.health_comp_cur_off, 0x38);
        assert_eq!(parsed27.health_comp_max_off, 0x40);
        assert_eq!(parsed27.fn_get_ped_health_comp, 0x0093_0001);
        assert_eq!(parsed27.fn_health_comp_set_health, 0x0093_0002);
        assert_eq!(parsed27.fn_health_comp_is_dead, 0x0093_0003);
        assert_eq!(parsed27.fn_get_ped_speech_ent_direct, 0x0093_0004);
        assert_eq!(parsed27.fn_speech_play_sound_hash, 0x0093_0005);

        // Synthetic CBlip buffer: coords at +0x20, flags at +0xb0, eBlipState at +0xc1, attached at +0x110
        #[repr(align(16))]
        struct DummyBlip([u8; 0x140]);
        let mut blip = DummyBlip([0u8; 0x140]);
        let coords = [123.5f32, -456.25f32, 18.0f32, 0.0f32];
        for (i, f) in coords.iter().enumerate() {
            blip.0[0x20 + i * 4..0x24 + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        blip.0[0xb0..0xb2].copy_from_slice(&0x0400u16.to_le_bytes());
        blip.0[0xc1] = 2; // inactive eBlipState <= 3 -> rejected!
        assert!(read_cblip_pos_and_flags(blip.0.as_ptr() as usize).is_none());
        blip.0[0xc1] = 4; // active eBlipState > 3 -> accepted!
        let (pos, fl, attached) =
            read_cblip_pos_and_flags(blip.0.as_ptr() as usize).expect("active blip");
        assert_eq!(pos, [123.5, -456.25, 18.0]);
        assert_eq!(fl, 0x0400);
        assert!(!attached);

        // Schema v28 parsing + read-only Pause-Map POI Swiss-Table walker unit test (strictly synthetic!)
        let v28_json = r#"{
            "schema_version": 28,
            "globals": {
                "metaped_cat_bodyuppers": "0x61000001",
                "metaped_body_upper_protag_f": "0x61000002",
                "metaped_body_nipples_f": "0x61000003",
                "g_map_marker_mgr": "0x00000100",
                "max_wanted_points": "0x00000108",
                "wanted_max_points_cap": "0x0000010c"
            },
            "offsets": {
                "entity_model_info_off": "0x10",
                "model_info_hash64_off": "0x18",
                "outfit_record_lod_off": "0x22",
                "outfit_record_token_off": "0x100",
                "map_marker_groups_count_off": "0x10",
                "map_marker_groups_ptr_off": "0x18",
                "map_marker_group_stride": "0x510",
                "map_marker_bucket_stride": "0x50",
                "map_marker_entries_off": "0x08",
                "map_marker_entry_stride": "0x20",
                "map_marker_count_off": "0x48",
                "map_marker_max_entries": "0x02"
            },
            "hooks": {
                "ped_factory_callsite_1": "0x00940001",
                "dress_ped_callsite_1": "0x00940002",
                "session_reset_callsite_1": "0x00940003"
            },
            "functions": {
                "get_model_look_appearance": "0x00950001",
                "request_model_and_look_async": "0x00950002",
                "dress_existing_ped": "0x00950003",
                "veh_set_doors_locked_direct": "0x00950004",
                "veh_door_lock_set_state": "0x00950005",
                "veh_clear_exclusive_drivers": "0x00950006",
                "set_max_wanted_level": "0x00950007"
            }
        }"#;
        std::fs::write(dir.join("rvas.json"), v28_json).expect("write v28 rvas");
        let mut parsed28 = RvaTable::load(&dir);
        assert_eq!(parsed28.metaped_cat_bodyuppers, 0x6100_0001);
        assert_eq!(parsed28.metaped_body_upper_protag_f, 0x6100_0002);
        assert_eq!(parsed28.metaped_body_nipples_f, 0x6100_0003);
        assert_eq!(parsed28.dress_ped_callsite_1, 0x0094_0002);
        assert_eq!(parsed28.fn_set_max_wanted_level, 0x0095_0007);

        // Synthetic 1-group Swiss-table with 16 buckets (stride 0x50, max 2 entries each @ +0x08, count @ +0x48):
        let mut group_buf = vec![0u8; 0x510];
        group_buf[0..16].fill(0x80); // all empty
        group_buf[2] = 0x05; // slot 2 occupied (older blip_id=100, 1 entry)
        group_buf[7] = 0x11; // slot 7 occupied (newer blip_id=250, 2 entries -> picks index 1!)
        let b2 = 16 + 2 * 0x50;
        group_buf[b2 + 0x48..b2 + 0x4c].copy_from_slice(&1i32.to_le_bytes());
        for (i, f) in [100.0f32, 200.0, 10.0, 0.0].iter().enumerate() {
            group_buf[b2 + 0x08 + i * 4..b2 + 0x0c + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        group_buf[b2 + 0x08 + 16..b2 + 0x08 + 20].copy_from_slice(&100u32.to_le_bytes());

        let b7 = 16 + 7 * 0x50;
        group_buf[b7 + 0x48..b7 + 0x4c].copy_from_slice(&2i32.to_le_bytes());
        // entry 0 (older)
        for (i, f) in [10.0f32, 20.0, 1.0, 0.0].iter().enumerate() {
            group_buf[b7 + 0x08 + i * 4..b7 + 0x0c + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        group_buf[b7 + 0x08 + 16..b7 + 0x08 + 20].copy_from_slice(&150u32.to_le_bytes());
        // entry 1 (newest = count - 1)
        for (i, f) in [-777.5f32, 1234.25, 0.0, 0.0].iter().enumerate() {
            group_buf[b7 + 0x28 + i * 4..b7 + 0x2c + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        group_buf[b7 + 0x28 + 16..b7 + 0x28 + 20].copy_from_slice(&250u32.to_le_bytes());

        let mut mgr_buf = [0u8; 0x30];
        mgr_buf[0x10..0x14].copy_from_slice(&1u32.to_le_bytes());
        mgr_buf[0x18..0x20].copy_from_slice(&(group_buf.as_ptr() as u64).to_le_bytes());
        let mgr_ptr: u64 = mgr_buf.as_ptr() as u64;
        let fake_base: u64 = 0x1000;
        parsed28.g_map_marker_mgr = ((&mgr_ptr as *const u64) as u64) - fake_base;
        let poi = read_pausemap_poi_marker_diag(fake_base, &parsed28).expect("poi marker");
        assert_eq!(poi.0, 250);
        assert_eq!(poi.1, [-777.5, 1234.25, 0.0]);
        let wp = read_active_waypoint(fake_base, &parsed28).expect("waypoint via poi");
        assert_eq!(wp, ([-777.5, 1234.25, 0.0], true));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn script_hash_photomode_parses_and_has_default() {
        let dir = std::env::temp_dir().join(format!("menyoo_photomode_rva_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");

        // Explicit script_hash_photomode override in rvas.json.
        std::fs::write(
            dir.join("rvas.json"),
            r#"{"schema_version": 28, "globals": {"script_hash_photomode": "0x12345678"}}"#,
        )
        .expect("write custom");
        let parsed = RvaTable::load(&dir);
        assert_eq!(parsed.script_hash_photomode, 0x1234_5678);

        // Missing key falls back to canonical joaat("photomode") = 0xe1b6886f.
        std::fs::write(dir.join("rvas.json"), r#"{"schema_version": 28, "globals": {}}"#)
            .expect("write default");
        let fallback = RvaTable::load(&dir);
        assert_eq!(fallback.script_hash_photomode, 0xe1b6_886f);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shipped_rvas_include_ped_ragdoll_jump_sprint_and_velocity_natives() {
        let cfg_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config");
        let rvas = RvaTable::load(&cfg_dir);
        assert!(rvas.loaded, "config/rvas.json failed to load");
        assert_eq!(rvas.fn_ped_set_can_ragdoll_direct, 0x04BE_1B40);
        assert_eq!(rvas.fn_ped_is_jumping, 0x04BE_7660);
        assert_eq!(rvas.fn_ped_is_sprinting, 0x020F_4420);
        assert_eq!(rvas.fn_get_entity_speed_vector, 0x0208_4AF0);
        assert_eq!(rvas.fn_set_entity_velocity_h, 0x05DA_A7E0);
    }

    #[test]
    fn waypoint_active_flag_byte_accepts_multistate_and_rejects_sentinels() {
        assert!(!is_active_flag_byte(0));
        assert!(!is_active_flag_byte(0xFF));
        assert!(is_active_flag_byte(1));
        assert!(is_active_flag_byte(2));
        assert!(is_active_flag_byte(3));
    }

    #[test]
    fn waypoint_tracker_recency_beats_stale_higher_priority_source() {
        let mut tracker = WaypointTracker::default();
        let base = 0x7FF6_0000_0000;

        // Poll 1: PrimaryWaypoint placed at (100, 200).
        let sel1 = tracker
            .update(
                base,
                &[WaypointCandidate {
                    source: WaypointSource::PrimaryWaypoint,
                    pos: [100.0, 200.0, 10.0],
                }],
                None,
            )
            .expect("initial primary waypoint");
        assert_eq!(sel1.source, WaypointSource::PrimaryWaypoint);
        assert_eq!(sel1.pos, [100.0, 200.0, 10.0]);

        // Poll 2: PrimaryWaypoint stays stale at (100, 200), new GPS route appears at (900, -400).
        let sel2 = tracker
            .update(
                base,
                &[
                    WaypointCandidate {
                        source: WaypointSource::PrimaryWaypoint,
                        pos: [100.0, 200.0, 10.0],
                    },
                    WaypointCandidate {
                        source: WaypointSource::GpsRouteSlot(0),
                        pos: [900.0, -400.0, 15.0],
                    },
                ],
                None,
            )
            .expect("newer gps route should win");
        assert_eq!(sel2.source, WaypointSource::GpsRouteSlot(0));
        assert_eq!(sel2.pos, [900.0, -400.0, 15.0]);

        // Poll 3: Unchanged -> GpsRouteSlot(0) stays selected.
        let sel3 = tracker
            .update(
                base,
                &[
                    WaypointCandidate {
                        source: WaypointSource::PrimaryWaypoint,
                        pos: [100.0, 200.0, 10.0],
                    },
                    WaypointCandidate {
                        source: WaypointSource::GpsRouteSlot(0),
                        pos: [900.0, -400.0, 15.0],
                    },
                ],
                None,
            )
            .expect("sticky selection");
        assert_eq!(sel3.source, WaypointSource::GpsRouteSlot(0));

        // Poll 4: PrimaryWaypoint moves to (2500, 1200) -> it becomes freshest again.
        let sel4 = tracker
            .update(
                base,
                &[
                    WaypointCandidate {
                        source: WaypointSource::PrimaryWaypoint,
                        pos: [2500.0, 1200.0, 20.0],
                    },
                    WaypointCandidate {
                        source: WaypointSource::GpsRouteSlot(0),
                        pos: [900.0, -400.0, 15.0],
                    },
                ],
                None,
            )
            .expect("moved primary waypoint wins");
        assert_eq!(sel4.source, WaypointSource::PrimaryWaypoint);
        assert_eq!(sel4.pos, [2500.0, 1200.0, 20.0]);

        // Poll 5: BlipPoolUnattached(7) appears -> wins over untouched PrimaryWaypoint.
        let sel5 = tracker
            .update(
                base,
                &[
                    WaypointCandidate {
                        source: WaypointSource::PrimaryWaypoint,
                        pos: [2500.0, 1200.0, 20.0],
                    },
                    WaypointCandidate {
                        source: WaypointSource::BlipPoolUnattached(7),
                        pos: [-1400.0, 800.0, 5.0],
                    },
                ],
                None,
            )
            .expect("new blip pool slot wins");
        assert_eq!(sel5.source, WaypointSource::BlipPoolUnattached(7));

        // Poll 6: Recycled lower pool index BlipPoolUnattached(3) appears -> wins over slot 7.
        let sel6 = tracker
            .update(
                base,
                &[
                    WaypointCandidate {
                        source: WaypointSource::PrimaryWaypoint,
                        pos: [2500.0, 1200.0, 20.0],
                    },
                    WaypointCandidate {
                        source: WaypointSource::BlipPoolUnattached(3),
                        pos: [-2000.0, -1500.0, 8.0],
                    },
                    WaypointCandidate {
                        source: WaypointSource::BlipPoolUnattached(7),
                        pos: [-1400.0, 800.0, 5.0],
                    },
                ],
                None,
            )
            .expect("newer lower-index pool blip wins");
        assert_eq!(sel6.source, WaypointSource::BlipPoolUnattached(3));
        assert_eq!(sel6.pos, [-2000.0, -1500.0, 8.0]);
    }

    #[test]
    fn waypoint_tracker_recycled_lower_blip_id_and_full_poi_bucket_scan() {
        let mut tracker = WaypointTracker::default();
        let base = 0x7FF6_1000_0000;

        // First poll sees existing PoiMarker(250).
        let sel1 = tracker
            .update(
                base,
                &[WaypointCandidate {
                    source: WaypointSource::PoiMarker(250),
                    pos: [-777.5, 1234.25, 0.0],
                }],
                None,
            )
            .expect("initial poi 250");
        assert_eq!(sel1.source, WaypointSource::PoiMarker(250));

        // Second poll adds a newly placed POI with a recycled lower blip_id (40).
        let sel2 = tracker
            .update(
                base,
                &[
                    WaypointCandidate {
                        source: WaypointSource::PoiMarker(40),
                        pos: [410.0, -920.0, 0.0],
                    },
                    WaypointCandidate {
                        source: WaypointSource::PoiMarker(250),
                        pos: [-777.5, 1234.25, 0.0],
                    },
                ],
                None,
            )
            .expect("recycled lower blip_id poi should win");
        assert_eq!(sel2.source, WaypointSource::PoiMarker(40));
        assert_eq!(sel2.pos, [410.0, -920.0, 0.0]);

        // Also verify full bucket scan returns all entries (both index 0 and index 1) from synthetic Swiss-table.
        let mut rvas = RvaTable::default();
        rvas.loaded = true;
        rvas.map_marker_groups_count_off = 0x10;
        rvas.map_marker_groups_ptr_off = 0x18;
        rvas.map_marker_group_stride = 0x510;
        rvas.map_marker_bucket_stride = 0x50;
        rvas.map_marker_entries_off = 0x08;
        rvas.map_marker_entry_stride = 0x20;
        rvas.map_marker_count_off = 0x48;
        rvas.map_marker_max_entries = 2;

        let mut group_buf = vec![0u8; 0x510];
        group_buf[0..16].fill(0x80);
        group_buf[4] = 0x09;
        let b4 = 16 + 4 * 0x50;
        group_buf[b4 + 0x48..b4 + 0x4c].copy_from_slice(&2i32.to_le_bytes());
        // Entry 0: blip_id 40
        for (i, f) in [410.0f32, -920.0, 0.0, 0.0].iter().enumerate() {
            group_buf[b4 + 0x08 + i * 4..b4 + 0x0c + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        group_buf[b4 + 0x08 + 16..b4 + 0x08 + 20].copy_from_slice(&40u32.to_le_bytes());
        // Entry 1: blip_id 250
        for (i, f) in [-777.5f32, 1234.25, 0.0, 0.0].iter().enumerate() {
            group_buf[b4 + 0x28 + i * 4..b4 + 0x2c + i * 4].copy_from_slice(&f.to_le_bytes());
        }
        group_buf[b4 + 0x28 + 16..b4 + 0x28 + 20].copy_from_slice(&250u32.to_le_bytes());

        let mut mgr_buf = [0u8; 0x30];
        mgr_buf[0x10..0x14].copy_from_slice(&1u32.to_le_bytes());
        mgr_buf[0x18..0x20].copy_from_slice(&(group_buf.as_ptr() as u64).to_le_bytes());
        let mgr_ptr: u64 = mgr_buf.as_ptr() as u64;
        let fake_base: u64 = 0x2000;
        rvas.g_map_marker_mgr = ((&mgr_ptr as *const u64) as u64) - fake_base;

        let all = read_pausemap_poi_markers_all(fake_base, &rvas);
        assert_eq!(all.len(), 2);
        assert!(all.contains(&(40, [410.0, -920.0, 0.0])));
        assert!(all.contains(&(250, [-777.5, 1234.25, 0.0])));
    }

    #[test]
    fn waypoint_tracker_post_teleport_deprioritization_and_clean_clear() {
        let mut tracker = WaypointTracker::default();
        let base = 0x7FF6_2000_0000;

        // Poll 1: Two simultaneous waypoints exist; PrimaryWaypoint wins initial static tie-break.
        let both = [
            WaypointCandidate {
                source: WaypointSource::PrimaryWaypoint,
                pos: [500.0, 500.0, 20.0],
            },
            WaypointCandidate {
                source: WaypointSource::WaypointPin,
                pos: [1200.0, -900.0, 25.0],
            },
        ];
        let sel1 = tracker.update(base, &both, Some([0.0, 0.0])).expect("first");
        assert_eq!(sel1.source, WaypointSource::PrimaryWaypoint);

        // User teleports to PrimaryWaypoint (500, 500). PrimaryWaypoint stays stale in memory.
        tracker.mark_teleported([500.0, 500.0]);

        // Poll 2: PrimaryWaypoint is now deprioritized as already teleported; WaypointPin wins!
        let sel2 = tracker
            .update(base, &both, Some([500.0, 500.0]))
            .expect("fresh pin should win over teleported slot");
        assert_eq!(sel2.source, WaypointSource::WaypointPin);
        assert_eq!(sel2.pos, [1200.0, -900.0, 25.0]);

        // Poll 3: All waypoints cleared -> returns None with zero stale ghosts.
        assert!(tracker.update(base, &[], Some([1200.0, -900.0])).is_none());

        // Poll 4: Placing a brand-new waypoint back at (500, 500) works again cleanly.
        let sel4 = tracker
            .update(
                base,
                &[WaypointCandidate {
                    source: WaypointSource::PrimaryWaypoint,
                    pos: [500.0, 500.0, 20.0],
                }],
                Some([1200.0, -900.0]),
            )
            .expect("re-placed waypoint should work");
        assert_eq!(sel4.source, WaypointSource::PrimaryWaypoint);
        assert_eq!(sel4.pos, [500.0, 500.0, 20.0]);
    }

    #[test]
    fn waypoint_tracker_cursor_fallback_never_overrides_explicit_waypoint() {
        let mut tracker = WaypointTracker::default();
        let base = 0x7FF6_3000_0000;

        // Poll 1: Explicit waypoint placed at (300, 400).
        let sel1 = tracker
            .update(
                base,
                &[WaypointCandidate {
                    source: WaypointSource::PrimaryWaypoint,
                    pos: [300.0, 400.0, 12.0],
                }],
                Some([0.0, 0.0]),
            )
            .expect("explicit waypoint");
        assert_eq!(sel1.source, WaypointSource::PrimaryWaypoint);

        // Poll 2: MapFocus cursor moves around -> must NOT override explicit PrimaryWaypoint.
        let sel2 = tracker
            .update(
                base,
                &[
                    WaypointCandidate {
                        source: WaypointSource::PrimaryWaypoint,
                        pos: [300.0, 400.0, 12.0],
                    },
                    WaypointCandidate {
                        source: WaypointSource::MapFocus,
                        pos: [1000.0, 1000.0, 0.0],
                    },
                ],
                Some([0.0, 0.0]),
            )
            .expect("explicit must beat cursor fallback");
        assert_eq!(sel2.source, WaypointSource::PrimaryWaypoint);
        assert_eq!(sel2.pos, [300.0, 400.0, 12.0]);

        // Poll 3: Explicit waypoint cleared -> MapFocus fallback activates.
        let sel3 = tracker
            .update(
                base,
                &[WaypointCandidate {
                    source: WaypointSource::MapFocus,
                    pos: [1000.0, 1000.0, 0.0],
                }],
                Some([0.0, 0.0]),
            )
            .expect("cursor fallback when no explicit waypoint exists");
        assert_eq!(sel3.source, WaypointSource::MapFocus);

        // Poll 4: MapTarget moves more recently than MapFocus -> MapTarget wins among fallbacks.
        let sel4 = tracker
            .update(
                base,
                &[
                    WaypointCandidate {
                        source: WaypointSource::MapFocus,
                        pos: [1000.0, 1000.0, 0.0],
                    },
                    WaypointCandidate {
                        source: WaypointSource::MapTarget,
                        pos: [1500.0, -500.0, 0.0],
                    },
                ],
                Some([0.0, 0.0]),
            )
            .expect("newer cursor fallback");
        assert_eq!(sel4.source, WaypointSource::MapTarget);
        assert_eq!(sel4.pos, [1500.0, -500.0, 0.0]);
    }

    #[test]
    fn script_handle_rejects_zero_and_unsettled_all_ones_guid_lanes() {
        assert!(!ScriptHandle([0, 0]).is_valid());
        assert!(!ScriptHandle([u64::MAX, u64::MAX]).is_valid());
        assert!(!ScriptHandle([u64::MAX, 0]).is_valid());
        assert!(!ScriptHandle([0xFFFF_FFFF, 0]).is_valid());
        assert!(!ScriptHandle([0xFFFF_FFFF_0000_0001, 0]).is_valid());
        assert!(!ScriptHandle([0x0000_0001_0000_0002, 0xFFFF_FFFF]).is_valid());
        assert!(!ScriptHandle([0x0000_0001_0000_0002, 0xFFFF_FFFF_0000_0000]).is_valid());
        assert!(ScriptHandle([0x0000_0001_0000_0002, 0]).is_valid());
        assert!(ScriptHandle([0x1234_5678_9ABC_DEF0, 0x0000_0000_0000_0001]).is_valid());
    }

    #[test]
    fn rvas_json_contains_verified_vise_fixes_and_new_keys() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config");
        let rvas = RvaTable::load(&dir);
        assert_eq!(rvas.fn_clear_ped_tasks, 0x044F_7490);
        assert_eq!(rvas.fn_clear_ped_secondary_task, 0x044F_75D0);
        assert_eq!(rvas.fn_set_ped_rel_group_hash, 0x0174_2A40);
        assert_eq!(rvas.fn_set_ped_rel_group_default, 0);
        assert_eq!(rvas.fn_add_ped_to_player_group, 0x04BE_21E0);
        assert_eq!(rvas.fn_get_ped_group_index, 0x05E8_F3B0);
        assert_eq!(rvas.fn_set_ped_can_ragdoll, 0x04BE_1B40);
        assert_eq!(rvas.fn_get_entity_player_is_free_aiming_at, 0x0451_88C0);
        assert_eq!(rvas.fn_get_player_target_entity, 0x0451_6C90);
        assert_eq!(rvas.fn_entity_from_script_handle, 0x007B_A630);
        assert_eq!(rvas.fn_create_object, 0x04C2_1710);
        assert_eq!(rvas.fn_stop_entity_fire, 0x03C2_26A0);
        assert_eq!(rvas.fn_start_script_fire_timed, 0);
        assert_eq!(rvas.fn_wep_set_soot, 0);
        assert_eq!(rvas.fn_wep_set_dirt, 0);
        assert_eq!(rvas.fn_wep_set_rust, 0);
        assert_eq!(rvas.fn_wep_set_never_degrade_native, 0);
        assert_eq!(rvas.fn_veh_set_headlights_native, 0);
        assert_eq!(rvas.fn_veh_set_highbeams_native, 0);
        assert_eq!(rvas.fn_veh_set_lock_flag, 0x00FC_4FD0);
        assert_eq!(rvas.fn_audio_is_ambient_speech_playing, 0);
        assert_eq!(rvas.fn_submit_vehicle_create, 0x04AB_E250);
        assert_eq!(rvas.fn_blip_override_colour_inner, 0x029E_9CB0);
        // loco2 Phases 2-4 verified RVAs:
        assert_eq!(rvas.fn_task_go_to_coord_while_aiming_h, 0x044E_65E0);
        assert_eq!(rvas.fn_set_ped_infinite_ammo_clip_h, 0x04AA_0800);
        assert_eq!(rvas.fn_shoot_single_bullet_between_coords_h, 0x03EB_4010);
        assert_eq!(rvas.fn_get_current_ped_weapon_entity_index, 0x0213_CE40);
        assert_eq!(rvas.fn_get_ped_ammo_by_type_h, 0x05E8_BEC0);
        assert_eq!(rvas.fn_get_ped_ammo_type_from_weapon_h, 0x05A8_C8D0);
        assert_eq!(rvas.fn_task_jump_h, 0x044E_3330);
        assert_eq!(rvas.fn_task_climb_h, 0x044E_B1D0);
        assert_eq!(rvas.fn_ped_is_climbing, 0x0214_4F70);
        assert_eq!(rvas.fn_ped_is_vaulting, 0x00FC_4250);
        assert_eq!(rvas.fn_ped_is_falling, 0x0214_4E40);
        let example = std::fs::read_to_string(dir.join("rvas.example.json")).expect("read rvas.example.json");
        for key in [
            "task_go_to_coord_while_aiming_h",
            "set_ped_infinite_ammo_clip_h",
            "shoot_single_bullet_between_coords_h",
            "get_current_ped_weapon_entity_index",
            "get_ped_ammo_by_type_h",
            "get_ped_ammo_type_from_weapon_h",
            "task_jump_h",
            "task_climb_h",
            "ped_is_climbing",
            "ped_is_vaulting",
            "ped_is_falling",
        ] {
            assert!(example.contains(&format!("\"{key}\": \"0x0\"")), "rvas.example.json missing {key}");
        }
    }
}
