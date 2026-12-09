// SPDX-License-Identifier: GPL-3.0-or-later
//! Cleanroom external catalog name database (`<GotTwoApples>/names.json`).
//!
//! Zero game-specific names or hashes are embedded in source: all human-readable
//! labels for peds, vehicles, weapons, and outfits are loaded dynamically (and
//! hot-reloaded on `Ctrl+F7`) from `<GotTwoApples>/names.json`.
//!
//! Uses a small self-contained std-only JSON parser so compile times stay fast
//! and zero extra crate dependencies are required.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

/// Broad catalog category used for filtering and badging ped entries in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PedCatalogCategory {
    Player,
    Npc,
    Animal,
}

impl PedCatalogCategory {
    /// Short human-readable label for UI tags and filters.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Player => "Player",
            Self::Npc => "NPC",
            Self::Animal => "Animal",
        }
    }

    /// Parses a category string from `names.json` (case-insensitive; defaults to `Npc`).
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "player" | "protagonist" | "story" | "main" => Self::Player,
            "animal" | "wildlife" | "creature" | "pet" | "bird" | "fish" | "reptile" | "mammal"
            | "amphibian" => Self::Animal,
            _ => Self::Npc,
        }
    }
}

/// Resolved name metadata for a ped model hash (`hash64`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PedNameEntry {
    /// Canonical model identifier (e.g. `example_ped_01`), if known.
    pub model: String,
    /// Human-readable display name shown in the menu.
    pub name: String,
    /// Catalog category (`Player`, `Npc`, or `Animal`).
    pub category: PedCatalogCategory,
}

/// Resolved name & gender metadata for a wardrobe outfit (`hash32`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutfitNameEntry {
    pub name: String,
    /// Normalized engine gender code: `"M"` (Male), `"F"` (Female), or `"U"` (Unisex/Shared).
    pub gender: String,
}

/// Verified animation clip entry loaded from external `names.json` (`"animations"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnimCatalogEntry {
    pub category: String,
    pub name: String,
    pub dict_hash: u32,
    pub clip_hash: u32,
    pub looped: bool,
    pub upper_body: bool,
}

/// Verified individual clothing/hair/accessory catalog entry loaded from external `names.json` (`"wardrobe_items"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WardrobeItemEntry {
    pub slot: String,
    pub name: String,
    pub item_hash: u32,
    pub cat_hash: u32,
    /// Normalized engine gender code: `"M"` (Male), `"F"` (Female), or `"U"` (Unisex/Any).
    pub gender: String,
    /// `true` for hairstyle and facial-hair grooming slots (`hair`, `beard`, `mustache`, `stubble`).
    pub grooming: bool,
}

/// Verified inventory consumable / buff / tool / valuable entry loaded from external `names.json` (`"items"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InventoryItemEntry {
    pub category: String,
    pub name: String,
    pub desc: String,
    pub item_hash: u32,
    pub default_qty: u32,
}

/// Verified world atlas / landmark / interior coordinate entry loaded from external `names.json` (`"locations"`).
#[derive(Clone, Debug, PartialEq)]
pub struct LocationEntry {
    pub category: String,
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub desc: String,
}

/// Verified mission script entry loaded from external `names.json` (`"missions"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissionCatalogEntry {
    pub chapter: String,
    pub name: String,
    pub description: String,
    pub script_hash: u32,
}

/// Verified body morph expression entry loaded from external `names.json` (`"body_morphs"`).
#[derive(Clone, Debug, PartialEq)]
pub struct BodyMorphEntry {
    pub region: String,
    pub name: String,
    pub expr_hash: u32,
    pub min: f32,
    pub max: f32,
}

/// Verified tattoo catalog entry loaded from external `names.json` (`"tattoos"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TattooEntry {
    pub zone: String,
    pub slot: String,
    pub name: String,
    pub item_hash: u32,
    pub cat_hash: u32,
    pub gender: String,
}

#[derive(Clone, Debug, Default)]
struct NameTable {
    peds: HashMap<u64, PedNameEntry>,
    vehicles: HashMap<u64, String>,
    weapons: HashMap<u32, String>,
    outfits: HashMap<u32, OutfitNameEntry>,
    animations: Vec<AnimCatalogEntry>,
    wardrobe_items: Vec<WardrobeItemEntry>,
    wardrobe_by_hash: HashMap<u32, usize>,
    missions: Vec<MissionCatalogEntry>,
    stats_map: HashMap<u32, (String, String)>,
    body_morphs: Vec<BodyMorphEntry>,
    tattoos: Vec<TattooEntry>,
    tattoos_by_hash: HashMap<u32, usize>,
    tattoo_cat_hashes: Vec<u32>,
    items: Vec<InventoryItemEntry>,
    items_by_hash: HashMap<u32, usize>,
    locations: Vec<LocationEntry>,
}

impl NameTable {
    fn total(&self) -> usize {
        self.peds.len()
            + self.vehicles.len()
            + self.weapons.len()
            + self.outfits.len()
            + self.animations.len()
            + self.wardrobe_items.len()
            + self.missions.len()
            + self.stats_map.len()
            + self.body_morphs.len()
            + self.tattoos.len()
            + self.items.len()
            + self.locations.len()
    }

    fn parse_json(raw: &str) -> Self {
        let mut table = Self::default();
        let trimmed = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
        let Some(JsonValue::Object(root)) = JsonParser::new(trimmed).parse() else {
            return table;
        };

        for (section, value) in root {
            match section.as_str() {
                "peds" => parse_peds_section(value, &mut table.peds),
                "vehicles" => parse_u64_name_section(value, &mut table.vehicles),
                "weapons" => parse_u32_name_section(value, &mut table.weapons),
                "outfits" => parse_outfits_section(value, &mut table.outfits),
                "animations" => parse_animations_section(value, &mut table.animations),
                "wardrobe_items" => parse_wardrobe_items_section(
                    value,
                    &mut table.wardrobe_items,
                    &mut table.wardrobe_by_hash,
                ),
                "missions" => parse_missions_section(value, &mut table.missions),
                "stats" => parse_stats_section(value, &mut table.stats_map),
                "body_morphs" => parse_body_morphs_section(value, &mut table.body_morphs),
                "tattoos" => parse_tattoos_section(
                    value,
                    &mut table.tattoos,
                    &mut table.tattoos_by_hash,
                    &mut table.tattoo_cat_hashes,
                ),
                "items" | "inventory_items" => parse_inventory_items_section(
                    value,
                    &mut table.items,
                    &mut table.items_by_hash,
                ),
                "locations" => parse_locations_section(value, &mut table.locations),
                _ => {}
            }
        }
        table
    }
}

static NAME_TABLE: OnceLock<RwLock<NameTable>> = OnceLock::new();

fn global_table() -> &'static RwLock<NameTable> {
    NAME_TABLE.get_or_init(|| RwLock::new(NameTable::default()))
}

/// Loads (or hot-reloads) `<dir>/names.json` into the global lookup cache.
///
/// Mirrors `RvaTable::load` search fallbacks (`<dir>/names.json`, sibling
/// `config/names.json`, and executable-relative `GotTwoApples/names.json`),
/// preferring the first candidate containing at least one non-zero entry.
/// Returns the total number of loaded entries (`peds + vehicles + weapons + outfits`).
pub fn reload(dir: &Path) -> usize {
    let mut candidates: Vec<PathBuf> = vec![dir.join("names.json")];
    if let Some(parent) = dir.parent() {
        candidates.push(parent.join("names.json"));
        candidates.push(parent.join("config").join("names.json"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(crate::config::stuff_dir_in(exe_dir).join("names.json"));
        candidates.push(exe_dir.join("config").join("names.json"));
        candidates.push(exe_dir.join("names.json"));
    }

    let mut chosen = NameTable::default();
    for cand in candidates {
        if let Ok(text) = std::fs::read_to_string(&cand) {
            let parsed = NameTable::parse_json(&text);
            if parsed.total() > 0 {
                chosen = parsed;
                break;
            }
        }
    }

    let total = chosen.total();
    let mut guard = global_table().write().unwrap_or_else(|e| e.into_inner());
    *guard = chosen;
    total
}

/// Looks up a ped model entry by its 64-bit model hash.
pub fn lookup_ped(hash64: u64) -> Option<PedNameEntry> {
    if hash64 == 0 {
        return None;
    }
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.peds.get(&hash64).cloned()
}

/// Looks up a vehicle display name by its 64-bit model hash.
pub fn lookup_vehicle(hash64: u64) -> Option<String> {
    if hash64 == 0 {
        return None;
    }
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.vehicles.get(&hash64).cloned()
}

/// Looks up a weapon display name by its 32-bit hash.
pub fn lookup_weapon(hash32: u32) -> Option<String> {
    if hash32 == 0 {
        return None;
    }
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.weapons.get(&hash32).cloned()
}

/// Looks up a wardrobe outfit display name by its 32-bit outfit handle/hash.
pub fn lookup_outfit(hash32: u32) -> Option<String> {
    if hash32 == 0 {
        return None;
    }
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.outfits.get(&hash32).map(|e| e.name.clone())
}

/// Looks up a wardrobe outfit's full `(name, gender)` metadata (`"M"` / `"F"` / `"U"`).
pub fn lookup_outfit_entry(hash32: u32) -> Option<OutfitNameEntry> {
    if hash32 == 0 {
        return None;
    }
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.outfits.get(&hash32).cloned()
}

/// Looks up a wardrobe outfit's normalized gender code (`"M"`, `"F"`, or `"U"`) by its 32-bit hash.
pub fn lookup_outfit_gender(hash32: u32) -> Option<String> {
    if hash32 == 0 {
        return None;
    }
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.outfits.get(&hash32).map(|e| e.gender.clone())
}

/// Returns loaded entry counts as `(peds, vehicles, weapons, outfits)`.
pub fn stats() -> (usize, usize, usize, usize) {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    (
        guard.peds.len(),
        guard.vehicles.len(),
        guard.weapons.len(),
        guard.outfits.len(),
    )
}

/// Returns all loaded animation clips from external `names.json` (`"animations"`).
pub fn animations() -> Vec<AnimCatalogEntry> {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.animations.clone()
}

/// Returns all loaded individual wardrobe items from external `names.json` (`"wardrobe_items"`).
pub fn wardrobe_items() -> Vec<WardrobeItemEntry> {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.wardrobe_items.clone()
}

/// Looks up a wardrobe item's metadata (slot, display name, category hash, gender) by `item_hash`.
pub fn lookup_wardrobe_item(item_hash: u32) -> Option<WardrobeItemEntry> {
    if item_hash == 0 {
        return None;
    }
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    let &idx = guard.wardrobe_by_hash.get(&item_hash)?;
    guard.wardrobe_items.get(idx).cloned()
}

/// Returns loaded extended catalog counts as `(animations, wardrobe_items)`.
pub fn extended_stats() -> (usize, usize) {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    (guard.animations.len(), guard.wardrobe_items.len())
}

/// Returns all loaded mission entries from external `names.json` (`"missions"`).
pub fn missions() -> Vec<MissionCatalogEntry> {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.missions.clone()
}

/// Returns the number of loaded mission entries from external `names.json`.
pub fn mission_count() -> usize {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.missions.len()
}

/// Looks up a stat's human-readable `(name, category)` by its 32-bit base/stat hash
/// from external `names.json` (`"stats"` section). Category is one of
/// `"fitness"`, `"relationship"`, `"criminal"`, or `"other"`.
pub fn lookup_stat(hash32: u32) -> Option<(String, String)> {
    if hash32 == 0 {
        return None;
    }
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.stats_map.get(&hash32).cloned()
}

/// Returns the number of loaded stat name entries from external `names.json`.
pub fn stat_count() -> usize {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.stats_map.len()
}

/// Returns all loaded body morph expression entries from external `names.json` (`"body_morphs"`).
pub fn body_morphs() -> Vec<BodyMorphEntry> {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.body_morphs.clone()
}

/// Returns all loaded tattoo catalog entries from external `names.json` (`"tattoos"`).
pub fn tattoos() -> Vec<TattooEntry> {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.tattoos.clone()
}

/// Returns a deduplicated, sorted list of all non-zero tattoo category hashes (`cat_hash`)
/// loaded from external `names.json`, for one-click removal of all equipped tattoos.
pub fn tattoo_category_hashes() -> Vec<u32> {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.tattoo_cat_hashes.clone()
}

/// Looks up a tattoo entry's metadata (zone, slot, display name, category hash, gender) by `item_hash`.
pub fn lookup_tattoo(item_hash: u32) -> Option<TattooEntry> {
    if item_hash == 0 {
        return None;
    }
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    let &idx = guard.tattoos_by_hash.get(&item_hash)?;
    guard.tattoos.get(idx).cloned()
}

/// Returns loaded Schema v4 catalog counts as `(body_morphs, tattoos)`.
pub fn wave6_stats() -> (usize, usize) {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    (guard.body_morphs.len(), guard.tattoos.len())
}

/// Normalizes any gender string (`"M"`, `"male"`, `"F"`, `"female"`, `"U"`, `"unisex"`, `"any"`)
/// into the canonical Schema v5 code (`"M"`, `"F"`, or `"U"`).
pub fn normalize_gender_code(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "m" | "male" => "M",
        "f" | "female" => "F",
        _ => "U",
    }
}

/// Returns a clean human-readable gender label (`"Male"`, `"Female"`, or `"Unisex"`).
pub fn gender_label(raw: &str) -> &'static str {
    match normalize_gender_code(raw) {
        "M" => "Male",
        "F" => "Female",
        _ => "Unisex",
    }
}

/// Returns `true` when `slot` is a hairstyle, hair color, or facial-hair grooming category.
pub fn is_grooming_slot(slot: &str) -> bool {
    matches!(
        slot.trim().to_ascii_lowercase().as_str(),
        "hair" | "haircolor" | "beard" | "mustache" | "stubble"
    )
}

/// Tests whether an item/outfit gender (`"M"`/`"F"`/`"U"` or legacy `"male"`/`"female"`/`"any"`)
/// matches a UI filter (`"all"`, `"M"`/`"male"`, `"F"`/`"female"`, `"U"`/`"unisex"`/`"any"`,
/// or ped-auto filters `"M+U"`/`"F+U"` which include unisex items for that ped).
pub fn gender_matches(entry_gender: &str, filter: &str) -> bool {
    let f = filter.trim().to_ascii_lowercase();
    if f.is_empty() || f == "all" {
        return true;
    }
    let g = normalize_gender_code(entry_gender);
    match f.as_str() {
        "m" | "male" => g == "M",
        "f" | "female" => g == "F",
        "u" | "unisex" | "any" | "shared" => g == "U",
        "m+u" | "auto_m" => g == "M" || g == "U",
        "f+u" | "auto_f" => g == "F" || g == "U",
        _ => true,
    }
}

/// Returns wardrobe items filtered by gender (`"all"`, `"M"`, `"F"`, `"U"`, `"M+U"`, `"F+U"`)
/// and optional `grooming_only` flag (`hair`/`beard`/`mustache`/`stubble`).
pub fn wardrobe_items_filtered(gender_filter: &str, grooming_only: bool) -> Vec<WardrobeItemEntry> {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard
        .wardrobe_items
        .iter()
        .filter(|it| {
            (!grooming_only || it.grooming) && gender_matches(&it.gender, gender_filter)
        })
        .cloned()
        .collect()
}

/// Returns all loaded inventory consumable / buff / tool / valuable items from external `names.json` (`"items"`).
pub fn inventory_items() -> Vec<InventoryItemEntry> {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.items.clone()
}

/// Returns inventory items filtered by category (case-insensitive; `"all"` or `""` returns every item).
pub fn inventory_items_by_category(category: &str) -> Vec<InventoryItemEntry> {
    let cat = category.trim();
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    if cat.is_empty() || cat.eq_ignore_ascii_case("all") {
        return guard.items.clone();
    }
    guard
        .items
        .iter()
        .filter(|it| it.category.eq_ignore_ascii_case(cat))
        .cloned()
        .collect()
}

/// Looks up an inventory item entry by its 32-bit `item_hash`.
pub fn lookup_inventory_item(item_hash: u32) -> Option<InventoryItemEntry> {
    if item_hash == 0 {
        return None;
    }
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    let &idx = guard.items_by_hash.get(&item_hash)?;
    guard.items.get(idx).cloned()
}

/// Returns the number of loaded inventory item entries from external `names.json` (`"items"`).
pub fn inventory_item_count() -> usize {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.items.len()
}

/// Returns all loaded world atlas / secret location entries from external `names.json` (`"locations"`).
pub fn locations() -> Vec<LocationEntry> {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.locations.clone()
}

/// Returns world atlas locations filtered by category (case-insensitive; `"all"` or `""` returns every location).
pub fn locations_by_category(category: &str) -> Vec<LocationEntry> {
    let cat = category.trim();
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    if cat.is_empty() || cat.eq_ignore_ascii_case("all") {
        return guard.locations.clone();
    }
    guard
        .locations
        .iter()
        .filter(|loc| loc.category.eq_ignore_ascii_case(cat))
        .cloned()
        .collect()
}

/// Returns the number of loaded world atlas location entries from external `names.json` (`"locations"`).
pub fn location_count() -> usize {
    let guard = global_table().read().unwrap_or_else(|e| e.into_inner());
    guard.locations.len()
}

/// Returns `true` when `name` is an unhelpful generic placeholder (such as `"Player"`,
/// `"Ped"`, `"NPC"`, `"Civilian"`, `"Unknown"`, or a raw hex identifier) rather than
/// a meaningful character or creature name.
pub fn is_generic_ped_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return true;
    }
    if looks_like_bare_hex(trimmed) {
        return true;
    }

    // Strip inline formatting codes (`~x~`, `~s~`, etc.) and bracketed tags (`[Loaded]`, `[Law]`, `[0x12345678]`).
    let mut cleaned = String::with_capacity(trimmed.len());
    let mut depth = 0u32;
    let mut in_tilde = false;
    for ch in trimmed.chars() {
        match ch {
            '~' if depth == 0 => in_tilde = !in_tilde,
            '[' if !in_tilde => depth = depth.saturating_add(1),
            ']' if !in_tilde => depth = depth.saturating_sub(1),
            _ if depth == 0 && !in_tilde => cleaned.push(ch),
            _ => {}
        }
    }

    let cleaned = cleaned.trim();
    if cleaned.is_empty() || !cleaned.chars().any(char::is_alphabetic) {
        return true;
    }

    // Strip trailing `#123` or bare numeric suffixes (e.g. `"Ped #001"` -> `"ped"`).
    let core = strip_trailing_index(cleaned).trim();
    if core.is_empty() || looks_like_bare_hex(core) {
        return true;
    }

    let lower = core.to_ascii_lowercase();
    if lower.starts_with("player_")
        || lower.starts_with("player-")
        || lower.starts_with("ped_")
        || lower.starts_with("npc_")
    {
        return true;
    }
    matches!(
        lower.as_str(),
        "player"
            | "player ped"
            | "player character"
            | "player model"
            | "player skin"
            | "local player"
            | "main player"
            | "story player"
            | "default player"
            | "mp player"
            | "freemode player"
            | "online player"
            | "single player"
            | "network player"
            | "ai player"
            | "npc player"
            | "ped player"
            | "protagonist"
            | "hero"
            | "avatar"
            | "ped"
            | "ped model"
            | "pedestrian"
            | "human ped"
            | "generic ped"
            | "ambient ped"
            | "unnamed ped"
            | "default ped"
            | "story ped"
            | "npc"
            | "ambient npc"
            | "metro npc"
            | "civilian"
            | "metro civilian"
            | "civ"
            | "citizen"
            | "bystander"
            | "crowd"
            | "ambient"
            | "animal"
            | "wildlife"
            | "wildlife / animal"
            | "creature"
            | "character"
            | "char"
            | "human"
            | "person"
            | "actor"
            | "model"
            | "skin"
            | "body"
            | "base"
            | "default"
            | "unknown"
            | "unnamed"
            | "generic"
            | "placeholder"
            | "none"
            | "null"
            | "nil"
            | "na"
            | "n/a"
            | "test"
            | "dummy"
            | "temp"
            | "male"
            | "female"
            | "man"
            | "woman"
            | "guy"
            | "girl"
            | "boy"
            | "lady"
            | "gentleman"
            | "stranger"
            | "enemy"
            | "hostile"
            | "ally"
            | "friend"
            | "companion"
            | "guard"
            | "cop"
            | "police"
            | "officer"
            | "law"
            | "law officer"
            | "missing"
            | "invalid"
            | "error"
            | "undefined"
            | "unassigned"
            | "unlabeled"
            | "tbd"
            | "wip"
    )
}

/// Formats a deterministic, non-`"Player"` fallback label for an unnamed ped model hash
/// using its catalog category, law flag, loaded state, and upper 32-bit hex ID.
pub fn format_unnamed_ped_fallback(
    category: PedCatalogCategory,
    is_law: bool,
    is_loaded: bool,
    hash64: u64,
) -> String {
    let cls = if is_law {
        "Law Officer"
    } else {
        match category {
            PedCatalogCategory::Animal => "Wildlife",
            PedCatalogCategory::Player => "Lead Character",
            PedCatalogCategory::Npc => {
                if is_loaded {
                    "Loaded NPC"
                } else {
                    "NPC Ped"
                }
            }
        }
    };
    format!("{cls} [0x{:08X}]", (hash64 >> 32) as u32)
}

/// Infers a ped's catalog category from its model identifier or display name using
/// generic naming heuristics (`player_` -> `Player`, `a_c_` / animal terms -> `Animal`,
/// otherwise `Npc`).
pub fn infer_ped_category(model_or_name: &str) -> PedCatalogCategory {
    let lower = model_or_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return PedCatalogCategory::Npc;
    }
    if lower.starts_with("player_")
        || lower == "player"
        || lower.contains("protagonist")
        || lower.starts_with("mp_m_freemode")
        || lower.starts_with("mp_f_freemode")
    {
        return PedCatalogCategory::Player;
    }
    if lower.starts_with("a_c_") {
        return PedCatalogCategory::Animal;
    }

    // Whole-token animal keyword check avoids false positives (e.g. "pirate" != "rat").
    for tok in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if tok.is_empty() {
            continue;
        }
        if is_animal_token(tok) {
            return PedCatalogCategory::Animal;
        }
    }
    PedCatalogCategory::Npc
}

fn is_animal_token(tok: &str) -> bool {
    const EXACT_ANIMALS: &[&str] = &[
        "animal",
        "animals",
        "wildlife",
        "creature",
        "dog",
        "dogs",
        "puppy",
        "hound",
        "terrier",
        "shepherd",
        "retriever",
        "spaniel",
        "poodle",
        "pinscher",
        "doberman",
        "rottweiler",
        "husky",
        "chihuahua",
        "pug",
        "bulldog",
        "pitbull",
        "dachshund",
        "beagle",
        "boxer",
        "collie",
        "corgi",
        "maltese",
        "dalmatian",
        "cat",
        "cats",
        "kitten",
        "panther",
        "cougar",
        "puma",
        "bobcat",
        "lynx",
        "lion",
        "tiger",
        "jaguar",
        "leopard",
        "wolf",
        "coyote",
        "fox",
        "bear",
        "deer",
        "buck",
        "doe",
        "elk",
        "moose",
        "boar",
        "pig",
        "hog",
        "cow",
        "bull",
        "calf",
        "horse",
        "pony",
        "donkey",
        "mule",
        "goat",
        "sheep",
        "ram",
        "lamb",
        "rabbit",
        "hare",
        "squirrel",
        "raccoon",
        "opossum",
        "possum",
        "skunk",
        "otter",
        "beaver",
        "badger",
        "armadillo",
        "bat",
        "rat",
        "mouse",
        "monkey",
        "chimp",
        "gorilla",
        "ape",
        "bird",
        "birds",
        "eagle",
        "hawk",
        "falcon",
        "osprey",
        "owl",
        "vulture",
        "crow",
        "raven",
        "pigeon",
        "dove",
        "seagull",
        "gull",
        "pelican",
        "heron",
        "egret",
        "crane",
        "stork",
        "ibis",
        "flamingo",
        "duck",
        "goose",
        "swan",
        "chicken",
        "hen",
        "rooster",
        "turkey",
        "parrot",
        "macaw",
        "toucan",
        "woodpecker",
        "oriole",
        "cardinal",
        "sparrow",
        "robin",
        "jay",
        "finch",
        "swallow",
        "cormorant",
        "anhinga",
        "spoonbill",
        "sandpiper",
        "sanderling",
        "killdeer",
        "plover",
        "tern",
        "alligator",
        "gator",
        "crocodile",
        "croc",
        "caiman",
        "snake",
        "python",
        "boa",
        "viper",
        "cobra",
        "rattlesnake",
        "cottonmouth",
        "lizard",
        "iguana",
        "gecko",
        "monitor",
        "anole",
        "skink",
        "turtle",
        "tortoise",
        "terrapin",
        "frog",
        "toad",
        "salamander",
        "newt",
        "fish",
        "shark",
        "whale",
        "orca",
        "dolphin",
        "porpoise",
        "manatee",
        "seal",
        "walrus",
        "stingray",
        "manta",
        "ray",
        "barracuda",
        "tarpon",
        "marlin",
        "sailfish",
        "tuna",
        "snapper",
        "grouper",
        "bass",
        "trout",
        "salmon",
        "catfish",
        "gar",
        "snook",
        "cobia",
        "mackerel",
        "mullet",
        "perch",
        "pike",
        "pickerel",
        "pickeral",
        "eel",
        "crab",
        "lobster",
        "shrimp",
        "crawfish",
        "octopus",
        "squid",
        "jellyfish",
        "starfish",
        "clam",
        "oyster",
        "insect",
        "spider",
        "beetle",
        "butterfly",
        "moth",
        "dragonfly",
        "bee",
        "wasp",
    ];
    if EXACT_ANIMALS.contains(&tok) {
        return true;
    }
    const COMPOUND_SUFFIXES: &[&str] = &[
        "fish",
        "bird",
        "shark",
        "snake",
        "whale",
        "hound",
        "terrier",
        "shepherd",
        "retriever",
        "spaniel",
        "poodle",
        "pinscher",
        "gator",
        "alligator",
        "crocodile",
        "turtle",
        "lizard",
        "iguana",
        "frog",
        "toad",
        "crab",
        "duck",
        "goose",
        "gull",
        "hawk",
        "eagle",
        "owl",
        "heron",
        "egret",
        "crane",
        "deer",
        "rabbit",
        "squirrel",
        "panther",
        "dolphin",
        "stingray",
    ];
    tok.len() >= 6 && COMPOUND_SUFFIXES.iter().any(|suf| tok.ends_with(suf))
}

fn looks_like_bare_hex(s: &str) -> bool {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    (s.len() == 8 || s.len() == 16) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn strip_trailing_index(s: &str) -> &str {
    let mut cur = s.trim_end();
    loop {
        if let Some(idx) = cur.rfind('#') {
            let after = cur[idx + 1..].trim();
            if !after.is_empty() && after.bytes().all(|b| b.is_ascii_digit()) {
                cur = cur[..idx].trim_end();
                continue;
            }
        }
        if let Some(idx) = cur.rfind(char::is_whitespace) {
            let after = cur[idx..].trim();
            if !after.is_empty() && after.bytes().all(|b| b.is_ascii_digit()) {
                cur = cur[..idx].trim_end();
                continue;
            }
        }
        break;
    }
    cur
}

// ---------------------------------------------------------------------------
// Section decoders (supports both map `{ "0xHASH": ... }` and array `[...]`)
// ---------------------------------------------------------------------------

fn parse_hex_u64(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let hex = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u64::from_str_radix(hex, 16).ok().filter(|&v| v != 0)
}

fn parse_hex_u32(raw: &str) -> Option<u32> {
    let v = parse_hex_u64(raw)?;
    u32::try_from(v).ok().filter(|&x| x != 0)
}

fn parse_peds_section(val: JsonValue, out: &mut HashMap<u64, PedNameEntry>) {
    match val {
        JsonValue::Object(entries) => {
            for (key, entry_val) in entries {
                let Some(hash) = parse_hex_u64(&key) else {
                    continue;
                };
                if let Some(entry) = decode_ped_entry(entry_val) {
                    out.insert(hash, entry);
                }
            }
        }
        JsonValue::Array(items) => {
            for item in items {
                let JsonValue::Object(fields) = item else {
                    continue;
                };
                let mut hash = None;
                let mut model = String::new();
                let mut name = String::new();
                let mut cat_str: Option<String> = None;
                for (k, v) in fields {
                    match k.as_str() {
                        "hash64" | "hash" => {
                            if let JsonValue::String(s) = v {
                                hash = parse_hex_u64(&s);
                            }
                        }
                        "model" => {
                            if let JsonValue::String(s) = v {
                                model = s;
                            }
                        }
                        "name" | "display_name" => {
                            if let JsonValue::String(s) = v {
                                name = s;
                            }
                        }
                        "category" => {
                            if let JsonValue::String(s) = v {
                                cat_str = Some(s);
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(h) = hash
                    && let Some(entry) = build_ped_entry(model, name, cat_str)
                {
                    out.insert(h, entry);
                }
            }
        }
        _ => {}
    }
}

fn decode_ped_entry(val: JsonValue) -> Option<PedNameEntry> {
    match val {
        JsonValue::String(s) => {
            let t = s.trim().to_owned();
            if t.is_empty() {
                return None;
            }
            let cat = infer_ped_category(&t);
            Some(PedNameEntry {
                model: String::new(),
                name: t,
                category: cat,
            })
        }
        JsonValue::Object(fields) => {
            let mut model = String::new();
            let mut name = String::new();
            let mut cat_str: Option<String> = None;
            for (k, v) in fields {
                match k.as_str() {
                    "model" => {
                        if let JsonValue::String(s) = v {
                            model = s;
                        }
                    }
                    "name" | "display_name" => {
                        if let JsonValue::String(s) = v {
                            name = s;
                        }
                    }
                    "category" => {
                        if let JsonValue::String(s) = v {
                            cat_str = Some(s);
                        }
                    }
                    _ => {}
                }
            }
            build_ped_entry(model, name, cat_str)
        }
        _ => None,
    }
}

fn build_ped_entry(
    model: String,
    name: String,
    cat_str: Option<String>,
) -> Option<PedNameEntry> {
    let model = model.trim().to_owned();
    let mut name = name.trim().to_owned();
    if name.is_empty() {
        if model.is_empty() {
            return None;
        }
        name = model.clone();
    }
    let category = match cat_str {
        Some(c) if !c.trim().is_empty() => PedCatalogCategory::parse(&c),
        _ => {
            let probe = if !model.is_empty() { &model } else { &name };
            let c = infer_ped_category(probe);
            if c == PedCatalogCategory::Npc && !model.is_empty() && name != model {
                infer_ped_category(&name)
            } else {
                c
            }
        }
    };
    Some(PedNameEntry {
        model,
        name,
        category,
    })
}

fn parse_u64_name_section(val: JsonValue, out: &mut HashMap<u64, String>) {
    match val {
        JsonValue::Object(entries) => {
            for (key, entry_val) in entries {
                let Some(hash) = parse_hex_u64(&key) else {
                    continue;
                };
                if let Some(name) = extract_display_string(entry_val) {
                    out.insert(hash, name);
                }
            }
        }
        JsonValue::Array(items) => {
            for item in items {
                let JsonValue::Object(fields) = item else {
                    continue;
                };
                let mut hash = None;
                let mut name = None;
                for (k, v) in fields {
                    match k.as_str() {
                        "hash64" | "hash" => {
                            if let JsonValue::String(s) = v {
                                hash = parse_hex_u64(&s);
                            }
                        }
                        "name" | "display_name" => {
                            if let JsonValue::String(s) = v {
                                let t = s.trim().to_owned();
                                if !t.is_empty() {
                                    name = Some(t);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let (Some(h), Some(n)) = (hash, name) {
                    out.insert(h, n);
                }
            }
        }
        _ => {}
    }
}

fn parse_u32_name_section(val: JsonValue, out: &mut HashMap<u32, String>) {
    match val {
        JsonValue::Object(entries) => {
            for (key, entry_val) in entries {
                let Some(hash) = parse_hex_u32(&key) else {
                    continue;
                };
                if let Some(name) = extract_display_string(entry_val) {
                    out.insert(hash, name);
                }
            }
        }
        JsonValue::Array(items) => {
            for item in items {
                let JsonValue::Object(fields) = item else {
                    continue;
                };
                let mut hash = None;
                let mut name = None;
                for (k, v) in fields {
                    match k.as_str() {
                        "hash32" | "handle" | "hash" => {
                            if let JsonValue::String(s) = v {
                                hash = parse_hex_u32(&s);
                            }
                        }
                        "name" | "display_name" => {
                            if let JsonValue::String(s) = v {
                                let t = s.trim().to_owned();
                                if !t.is_empty() {
                                    name = Some(t);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let (Some(h), Some(n)) = (hash, name) {
                    out.insert(h, n);
                }
            }
        }
        _ => {}
    }
}

fn extract_display_string(val: JsonValue) -> Option<String> {
    match val {
        JsonValue::String(s) => {
            let t = s.trim().to_owned();
            (!t.is_empty()).then_some(t)
        }
        JsonValue::Object(fields) => {
            let mut fallback = None;
            for (k, v) in fields {
                if let JsonValue::String(s) = v {
                    let t = s.trim().to_owned();
                    if t.is_empty() {
                        continue;
                    }
                    if k == "name" || k == "display_name" {
                        return Some(t);
                    }
                    if k == "model" && fallback.is_none() {
                        fallback = Some(t);
                    }
                }
            }
            fallback
        }
        _ => None,
    }
}

fn parse_animations_section(val: JsonValue, out: &mut Vec<AnimCatalogEntry>) {
    let JsonValue::Array(items) = val else {
        return;
    };
    out.reserve(items.len());
    for item in items {
        let JsonValue::Object(fields) = item else {
            continue;
        };
        let mut category = String::new();
        let mut name = String::new();
        let mut dict_hash = 0u32;
        let mut clip_hash = 0u32;
        let mut looped = false;
        let mut upper_body = false;

        for (k, v) in fields {
            match k.as_str() {
                "category" => {
                    if let JsonValue::String(s) = v {
                        category = s.trim().to_owned();
                    }
                }
                "name" | "display_name" => {
                    if let JsonValue::String(s) = v {
                        name = s.trim().to_owned();
                    }
                }
                "dict_hash" | "dict_hash32" => {
                    if let JsonValue::String(s) = v
                        && let Some(h) = parse_hex_u32(&s)
                    {
                        dict_hash = h;
                    }
                }
                "clip_hash" | "clip_hash32" => {
                    if let JsonValue::String(s) = v
                        && let Some(h) = parse_hex_u32(&s)
                    {
                        clip_hash = h;
                    }
                }
                "looped" | "loop" => {
                    if let JsonValue::Bool(b) = v {
                        looped = b;
                    }
                }
                "upper_body" => {
                    if let JsonValue::Bool(b) = v {
                        upper_body = b;
                    }
                }
                _ => {}
            }
        }
        if dict_hash == 0 || clip_hash == 0 || name.is_empty() {
            continue;
        }
        if category.is_empty() {
            category = "General".to_owned();
        }
        out.push(AnimCatalogEntry {
            category,
            name,
            dict_hash,
            clip_hash,
            looped,
            upper_body,
        });
    }
}

fn parse_outfits_section(val: JsonValue, out: &mut HashMap<u32, OutfitNameEntry>) {
    match val {
        JsonValue::Object(entries) => {
            for (key, entry_val) in entries {
                let Some(hash) = parse_hex_u32(&key) else {
                    continue;
                };
                match entry_val {
                    JsonValue::String(s) => {
                        let t = s.trim().to_owned();
                        if !t.is_empty() {
                            out.insert(
                                hash,
                                OutfitNameEntry {
                                    name: t,
                                    gender: "U".to_owned(),
                                },
                            );
                        }
                    }
                    JsonValue::Object(fields) => {
                        let mut name = String::new();
                        let mut gender = "U".to_owned();
                        for (k, v) in fields {
                            if let JsonValue::String(s) = v {
                                match k.as_str() {
                                    "name" | "display_name" => name = s.trim().to_owned(),
                                    "gender" => gender = normalize_gender_code(&s).to_owned(),
                                    _ => {}
                                }
                            }
                        }
                        if !name.is_empty() {
                            out.insert(hash, OutfitNameEntry { name, gender });
                        }
                    }
                    _ => {}
                }
            }
        }
        JsonValue::Array(items) => {
            for item in items {
                let JsonValue::Object(fields) = item else {
                    continue;
                };
                let mut hash = None;
                let mut name = String::new();
                let mut gender = "U".to_owned();
                for (k, v) in fields {
                    if let JsonValue::String(s) = v {
                        match k.as_str() {
                            "hash32" | "handle" | "hash" => hash = parse_hex_u32(&s),
                            "name" | "display_name" => name = s.trim().to_owned(),
                            "gender" => gender = normalize_gender_code(&s).to_owned(),
                            _ => {}
                        }
                    }
                }
                if let Some(h) = hash
                    && !name.is_empty()
                {
                    out.insert(h, OutfitNameEntry { name, gender });
                }
            }
        }
        _ => {}
    }
}

fn parse_wardrobe_items_section(
    val: JsonValue,
    out: &mut Vec<WardrobeItemEntry>,
    by_hash: &mut HashMap<u32, usize>,
) {
    let JsonValue::Array(items) = val else {
        return;
    };
    out.reserve(items.len());
    by_hash.reserve(items.len());
    for item in items {
        let JsonValue::Object(fields) = item else {
            continue;
        };
        let mut slot = String::new();
        let mut name = String::new();
        let mut item_hash = 0u32;
        let mut cat_hash = 0u32;
        let mut gender = String::new();
        let mut grooming_explicit: Option<bool> = None;

        for (k, v) in fields {
            match k.as_str() {
                "slot" | "category" => {
                    if let JsonValue::String(s) = v {
                        slot = s.trim().to_owned();
                    }
                }
                "name" | "display_name" => {
                    if let JsonValue::String(s) = v {
                        name = s.trim().to_owned();
                    }
                }
                "item_hash" | "hash32" | "hash" => {
                    if let JsonValue::String(s) = v
                        && let Some(h) = parse_hex_u32(&s)
                    {
                        item_hash = h;
                    }
                }
                "cat_hash" | "category_hash" => {
                    if let JsonValue::String(s) = v
                        && let Some(h) = parse_hex_u32(&s)
                    {
                        cat_hash = h;
                    }
                }
                "gender" => {
                    if let JsonValue::String(s) = v {
                        gender = normalize_gender_code(&s).to_owned();
                    }
                }
                "grooming" => {
                    if let JsonValue::Bool(b) = v {
                        grooming_explicit = Some(b);
                    }
                }
                _ => {}
            }
        }
        if item_hash == 0 || name.is_empty() {
            continue;
        }
        if slot.is_empty() {
            slot = "misc".to_owned();
        }
        if gender.is_empty() {
            gender = "U".to_owned();
        }
        let grooming = grooming_explicit.unwrap_or_else(|| is_grooming_slot(&slot));
        let idx = out.len();
        out.push(WardrobeItemEntry {
            slot,
            name,
            item_hash,
            cat_hash,
            gender,
            grooming,
        });
        by_hash.entry(item_hash).or_insert(idx);
    }
}

fn parse_u32_json(val: &JsonValue) -> Option<u32> {
    match val {
        JsonValue::Number(n) if n.is_finite() && *n >= 0.0 => Some(n.round() as u32),
        JsonValue::String(s) => s.trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn parse_inventory_items_section(
    val: JsonValue,
    out: &mut Vec<InventoryItemEntry>,
    by_hash: &mut HashMap<u32, usize>,
) {
    let JsonValue::Array(items) = val else {
        return;
    };
    out.reserve(items.len());
    by_hash.reserve(items.len());
    for item in items {
        let JsonValue::Object(fields) = item else {
            continue;
        };
        let mut category = String::new();
        let mut name = String::new();
        let mut desc = String::new();
        let mut item_hash = 0u32;
        let mut default_qty = 1u32;

        for (k, v) in fields {
            match k.as_str() {
                "category" | "group" => {
                    if let JsonValue::String(s) = v {
                        category = s.trim().to_owned();
                    }
                }
                "name" | "display_name" => {
                    if let JsonValue::String(s) = v {
                        name = s.trim().to_owned();
                    }
                }
                "desc" | "description" => {
                    if let JsonValue::String(s) = v {
                        desc = s.trim().to_owned();
                    }
                }
                "hash" | "item_hash" | "hash32" => {
                    if let JsonValue::String(s) = v
                        && let Some(h) = parse_hex_u32(&s)
                    {
                        item_hash = h;
                    }
                }
                "default_qty" | "qty" | "quantity" => {
                    if let Some(q) = parse_u32_json(&v) {
                        default_qty = q.max(1);
                    }
                }
                _ => {}
            }
        }
        if item_hash == 0 || name.is_empty() {
            continue;
        }
        if category.is_empty() {
            category = "General".to_owned();
        }
        if by_hash.contains_key(&item_hash) {
            continue;
        }
        let idx = out.len();
        out.push(InventoryItemEntry {
            category,
            name,
            desc,
            item_hash,
            default_qty,
        });
        by_hash.insert(item_hash, idx);
    }
}

fn parse_locations_section(val: JsonValue, out: &mut Vec<LocationEntry>) {
    let JsonValue::Array(items) = val else {
        return;
    };
    out.reserve(items.len());
    for item in items {
        let JsonValue::Object(fields) = item else {
            continue;
        };
        let mut category = String::new();
        let mut name = String::new();
        let mut desc = String::new();
        let mut x: Option<f32> = None;
        let mut y: Option<f32> = None;
        let mut z: Option<f32> = None;

        for (k, v) in fields {
            match k.as_str() {
                "category" | "group" => {
                    if let JsonValue::String(s) = v {
                        category = s.trim().to_owned();
                    }
                }
                "name" | "display_name" | "title" => {
                    if let JsonValue::String(s) = v {
                        name = s.trim().to_owned();
                    }
                }
                "desc" | "description" => {
                    if let JsonValue::String(s) = v {
                        desc = s.trim().to_owned();
                    }
                }
                "x" => x = parse_f32_json(&v),
                "y" => y = parse_f32_json(&v),
                "z" => z = parse_f32_json(&v),
                _ => {}
            }
        }
        let (Some(x), Some(y), Some(z)) = (x, y, z) else {
            continue;
        };
        if name.is_empty() || (x == 0.0 && y == 0.0 && z == 0.0) {
            continue;
        }
        if category.is_empty() {
            category = "Landmarks".to_owned();
        }
        out.push(LocationEntry {
            category,
            name,
            x,
            y,
            z,
            desc,
        });
    }
}

fn parse_missions_section(val: JsonValue, out: &mut Vec<MissionCatalogEntry>) {
    let JsonValue::Array(items) = val else {
        return;
    };
    out.reserve(items.len());
    for item in items {
        let JsonValue::Object(fields) = item else {
            continue;
        };
        let mut chapter = String::new();
        let mut name = String::new();
        let mut description = String::new();
        let mut script_hash = 0u32;

        for (k, v) in fields {
            match k.as_str() {
                "chapter" | "category" => {
                    if let JsonValue::String(s) = v {
                        chapter = s.trim().to_owned();
                    }
                }
                "name" | "title" | "display_name" => {
                    if let JsonValue::String(s) = v {
                        name = s.trim().to_owned();
                    }
                }
                "description" | "desc" => {
                    if let JsonValue::String(s) = v {
                        description = s.trim().to_owned();
                    }
                }
                "script_hash" | "script_hash32" | "hash32" | "hash" => {
                    if let JsonValue::String(s) = v
                        && let Some(h) = parse_hex_u32(&s)
                    {
                        script_hash = h;
                    }
                }
                _ => {}
            }
        }
        if script_hash == 0 || name.is_empty() {
            continue;
        }
        if chapter.is_empty() {
            chapter = "Story".to_owned();
        }
        out.push(MissionCatalogEntry {
            chapter,
            name,
            description,
            script_hash,
        });
    }
}

fn parse_stats_section(val: JsonValue, out: &mut HashMap<u32, (String, String)>) {
    let normalize_cat = |raw: &str| -> String {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fitness" | "body" | "nutrition" | "workout" => "fitness".to_owned(),
            "relationship" | "bond" | "trust" | "romance" => "relationship".to_owned(),
            "criminal" | "profile" | "reputation" | "crime" => "criminal".to_owned(),
            _ => "other".to_owned(),
        }
    };
    match val {
        JsonValue::Object(entries) => {
            for (key, entry_val) in entries {
                let Some(hash) = parse_hex_u32(&key) else {
                    continue;
                };
                match entry_val {
                    JsonValue::String(s) => {
                        let nm = s.trim().to_owned();
                        if !nm.is_empty() {
                            out.insert(hash, (nm, "other".to_owned()));
                        }
                    }
                    JsonValue::Object(fields) => {
                        let mut name = String::new();
                        let mut category = "other".to_owned();
                        for (k, v) in fields {
                            if let JsonValue::String(s) = v {
                                match k.as_str() {
                                    "name" | "display_name" => name = s.trim().to_owned(),
                                    "category" | "group" => category = normalize_cat(&s),
                                    _ => {}
                                }
                            }
                        }
                        if !name.is_empty() {
                            out.insert(hash, (name, category));
                        }
                    }
                    _ => {}
                }
            }
        }
        JsonValue::Array(items) => {
            for item in items {
                let JsonValue::Object(fields) = item else {
                    continue;
                };
                let mut hash = None;
                let mut name = String::new();
                let mut category = "other".to_owned();
                for (k, v) in fields {
                    if let JsonValue::String(s) = v {
                        match k.as_str() {
                            "hash32" | "hash" | "stat_hash" => hash = parse_hex_u32(&s),
                            "name" | "display_name" => name = s.trim().to_owned(),
                            "category" | "group" => category = normalize_cat(&s),
                            _ => {}
                        }
                    }
                }
                if let Some(h) = hash
                    && !name.is_empty()
                {
                    out.insert(h, (name, category));
                }
            }
        }
        _ => {}
    }
}

fn parse_f32_json(val: &JsonValue) -> Option<f32> {
    match val {
        JsonValue::Number(n) if n.is_finite() => {
            let f = *n as f32;
            f.is_finite().then_some(f)
        }
        JsonValue::String(s) => {
            let f = s.trim().parse::<f32>().ok()?;
            f.is_finite().then_some(f)
        }
        _ => None,
    }
}

fn parse_body_morphs_section(val: JsonValue, out: &mut Vec<BodyMorphEntry>) {
    let JsonValue::Array(items) = val else {
        return;
    };
    out.reserve(items.len());
    for item in items {
        let JsonValue::Object(fields) = item else {
            continue;
        };
        let mut region = String::new();
        let mut name = String::new();
        let mut expr_hash = 0u32;
        let mut min = -1.0f32;
        let mut max = 1.5f32;

        for (k, v) in fields {
            match k.as_str() {
                "region" | "group" | "category" => {
                    if let JsonValue::String(s) = v {
                        region = s.trim().to_owned();
                    }
                }
                "name" | "display_name" => {
                    if let JsonValue::String(s) = v {
                        name = s.trim().to_owned();
                    }
                }
                "expr_hash" | "hash32" | "hash" => {
                    if let JsonValue::String(s) = v
                        && let Some(h) = parse_hex_u32(&s)
                    {
                        expr_hash = h;
                    }
                }
                "min" | "min_val" | "recommended_slider_min" => {
                    if let Some(f) = parse_f32_json(&v) {
                        min = f;
                    }
                }
                "max" | "max_val" | "recommended_slider_max" => {
                    if let Some(f) = parse_f32_json(&v) {
                        max = f;
                    }
                }
                _ => {}
            }
        }
        if expr_hash == 0 || name.is_empty() {
            continue;
        }
        if region.is_empty() {
            region = "Body".to_owned();
        }
        if min > max {
            std::mem::swap(&mut min, &mut max);
        } else if (max - min).abs() < f32::EPSILON {
            min = -1.0;
            max = 1.5;
        }
        out.push(BodyMorphEntry {
            region,
            name,
            expr_hash,
            min,
            max,
        });
    }
}

fn parse_tattoos_section(
    val: JsonValue,
    out: &mut Vec<TattooEntry>,
    by_hash: &mut HashMap<u32, usize>,
    cat_hashes: &mut Vec<u32>,
) {
    let JsonValue::Array(items) = val else {
        return;
    };
    out.reserve(items.len());
    by_hash.reserve(items.len());
    for item in items {
        let JsonValue::Object(fields) = item else {
            continue;
        };
        let mut zone = String::new();
        let mut slot = String::new();
        let mut name = String::new();
        let mut item_hash = 0u32;
        let mut cat_hash = 0u32;
        let mut gender = String::new();

        for (k, v) in fields {
            match k.as_str() {
                "zone" | "region" | "body_zone" => {
                    if let JsonValue::String(s) = v {
                        zone = s.trim().to_owned();
                    }
                }
                "slot" | "slot_raw" | "category" => {
                    if let JsonValue::String(s) = v {
                        slot = s.trim().to_owned();
                    }
                }
                "name" | "display_name" => {
                    if let JsonValue::String(s) = v {
                        name = s.trim().to_owned();
                    }
                }
                "item_hash" | "hash32" | "hash" => {
                    if let JsonValue::String(s) = v
                        && let Some(h) = parse_hex_u32(&s)
                    {
                        item_hash = h;
                    }
                }
                "cat_hash" | "category_hash" | "slot_hash" => {
                    if let JsonValue::String(s) = v
                        && let Some(h) = parse_hex_u32(&s)
                    {
                        cat_hash = h;
                    }
                }
                "gender" => {
                    if let JsonValue::String(s) = v {
                        gender = match s.trim().to_ascii_lowercase().as_str() {
                            "male" | "m" => "male".to_owned(),
                            "female" | "f" => "female".to_owned(),
                            _ => "any".to_owned(),
                        };
                    }
                }
                _ => {}
            }
        }
        if item_hash == 0 || name.is_empty() {
            continue;
        }
        if zone.is_empty() {
            zone = "Other".to_owned();
        }
        if slot.is_empty() {
            slot = zone.to_ascii_lowercase();
        }
        if gender.is_empty() {
            gender = "any".to_owned();
        }
        if cat_hash != 0 {
            cat_hashes.push(cat_hash);
        }
        let idx = out.len();
        out.push(TattooEntry {
            zone,
            slot,
            name,
            item_hash,
            cat_hash,
            gender,
        });
        by_hash.entry(item_hash).or_insert(idx);
    }
    cat_hashes.sort_unstable();
    cat_hashes.dedup();
}

// ---------------------------------------------------------------------------
// Minimal std-only recursive-descent JSON parser (UTF-8 + \uXXXX safe)
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    const MAX_DEPTH: usize = 32;

    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn parse(&mut self) -> Option<JsonValue> {
        self.skip_ws();
        let val = self.parse_value()?;
        self.skip_ws();
        (self.pos == self.bytes.len()).then_some(val)
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Option<JsonValue> {
        self.skip_ws();
        match self.peek()? {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.consume_lit(b"true").then_some(JsonValue::Bool(true)),
            b'f' => self.consume_lit(b"false").then_some(JsonValue::Bool(false)),
            b'n' => self.consume_lit(b"null").then_some(JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number().map(JsonValue::Number),
            _ => None,
        }
    }

    fn consume_lit(&mut self, lit: &[u8]) -> bool {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_number(&mut self) -> Option<f64> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            self.pos = start;
            return None;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return None;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return None;
            }
        }
        self.src[start..self.pos].parse::<f64>().ok()
    }

    fn parse_object(&mut self) -> Option<JsonValue> {
        if self.depth >= Self::MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Some(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            let val = self.parse_value()?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek()? {
                b',' => {
                    self.pos += 1;
                }
                b'}' => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Some(JsonValue::Object(entries));
                }
                _ => return None,
            }
        }
    }

    fn parse_array(&mut self) -> Option<JsonValue> {
        if self.depth >= Self::MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Some(JsonValue::Array(items));
        }
        loop {
            let val = self.parse_value()?;
            items.push(val);
            self.skip_ws();
            match self.peek()? {
                b',' => {
                    self.pos += 1;
                }
                b']' => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Some(JsonValue::Array(items));
                }
                _ => return None,
            }
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        let mut seg_start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            match b {
                b'"' => {
                    out.push_str(&self.src[seg_start..self.pos]);
                    self.pos += 1;
                    return Some(out);
                }
                b'\\' => {
                    out.push_str(&self.src[seg_start..self.pos]);
                    self.pos += 1;
                    let esc = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                // High surrogate: require matching \uXXXX low surrogate.
                                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                    return None;
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return None;
                                }
                                let cp = 0x10000
                                    + (((u32::from(code) - 0xD800) << 10)
                                        | (u32::from(low) - 0xDC00));
                                out.push(char::from_u32(cp)?);
                            } else {
                                out.push(char::from_u32(u32::from(code))?);
                            }
                        }
                        _ => return None,
                    }
                    seg_start = self.pos;
                }
                0x00..=0x1F => return None,
                _ => {
                    self.pos += 1;
                }
            }
        }
        None
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        let slice = self.src.get(self.pos..self.pos + 4)?;
        if !slice.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        self.pos += 4;
        u16::from_str_radix(slice, 16).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static GLOBAL_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn category_parse_and_label() {
        assert_eq!(PedCatalogCategory::parse("player"), PedCatalogCategory::Player);
        assert_eq!(PedCatalogCategory::parse("PROTAGONIST"), PedCatalogCategory::Player);
        assert_eq!(PedCatalogCategory::parse("animal"), PedCatalogCategory::Animal);
        assert_eq!(PedCatalogCategory::parse("wildlife"), PedCatalogCategory::Animal);
        assert_eq!(PedCatalogCategory::parse("npc"), PedCatalogCategory::Npc);
        assert_eq!(PedCatalogCategory::parse("other"), PedCatalogCategory::Npc);
        assert_eq!(PedCatalogCategory::Player.label(), "Player");
        assert_eq!(PedCatalogCategory::Npc.label(), "NPC");
        assert_eq!(PedCatalogCategory::Animal.label(), "Animal");
    }

    #[test]
    fn infer_category_heuristics() {
        assert_eq!(infer_ped_category("player_zero"), PedCatalogCategory::Player);
        assert_eq!(infer_ped_category("a_c_wolf_01"), PedCatalogCategory::Animal);
        assert_eq!(infer_ped_category("German Shepherd"), PedCatalogCategory::Animal);
        assert_eq!(infer_ped_category("Atlantic Sailfish"), PedCatalogCategory::Animal);
        assert_eq!(infer_ped_category("Patrol Officer"), PedCatalogCategory::Npc);
        // Must NOT trigger false positives on substrings like "rat" in "pirate" or "cat" in "caterer".
        assert_eq!(infer_ped_category("Pirate Captain"), PedCatalogCategory::Npc);
        assert_eq!(infer_ped_category("Event Caterer"), PedCatalogCategory::Npc);
    }

    #[test]
    fn generic_ped_name_filter() {
        for generic in [
            "",
            "   ",
            "Player",
            "Player [Loaded]",
            "PED",
            "NPC",
            "Civilian",
            "Animal",
            "Character",
            "Human",
            "Default",
            "Unknown",
            "Ped #042 [0x12345678]",
            "Metro NPC #03 [Loaded]",
            "Wildlife / Animal #09",
            "0xDEADBEEF",
            "0123456789abcdef",
        ] {
            assert!(
                is_generic_ped_name(generic),
                "expected {generic:?} to be treated as generic"
            );
        }

        for real in [
            "Alex",
            "M\u{00E9}ndez",
            "German Shepherd",
            "Harbor Captain",
            "Street Musician",
            "Red Fox",
        ] {
            assert!(
                !is_generic_ped_name(real),
                "expected {real:?} to be kept as a real name"
            );
        }
    }

    #[test]
    fn parse_map_schema_with_unicode_and_zero_filtering() {
        let json = "\u{FEFF}{\n\
            \"schema_version\": 1,\n\
            \"notes\": \"template \\\"quoted\\\" text\",\n\
            \"peds\": {\n\
                \"0x0\": { \"model\": \"zero\", \"name\": \"Ignored\", \"category\": \"npc\" },\n\
                \"0x1111222233334444\": { \"model\": \"player_alpha\", \"name\": \"Alpha\", \"category\": \"player\" },\n\
                \"0x2222333344445555\": { \"model\": \"a_c_wolf_01\", \"name\": \"Gray Wolf\", \"category\": \"animal\" },\n\
                \"3333444455556666\": { \"model\": \"npc_chef_01\", \"name\": \"M\\u00e9ndez\" }\n\
            },\n\
            \"vehicles\": {\n\
                \"0x0\": \"Ignored\",\n\
                \"0xaaaa0000bbbb0001\": \"\\u00dcber Touring\"\n\
            },\n\
            \"weapons\": {\n\
                \"0x0\": \"Ignored\",\n\
                \"0x12345678\": \"Compact Carbine\"\n\
            },\n\
            \"outfits\": {\n\
                \"0x0\": \"Ignored\",\n\
                \"0x87654321\": \"Beach Casual\"\n\
            }\n\
        }";

        let tbl = NameTable::parse_json(json);
        assert_eq!(tbl.peds.len(), 3);
        assert_eq!(tbl.vehicles.len(), 1);
        assert_eq!(tbl.weapons.len(), 1);
        assert_eq!(tbl.outfits.len(), 1);

        let p1 = tbl.peds.get(&0x1111_2222_3333_4444).expect("p1");
        assert_eq!(p1.model, "player_alpha");
        assert_eq!(p1.name, "Alpha");
        assert_eq!(p1.category, PedCatalogCategory::Player);

        let p2 = tbl.peds.get(&0x2222_3333_4444_5555).expect("p2");
        assert_eq!(p2.category, PedCatalogCategory::Animal);

        let p3 = tbl.peds.get(&0x3333_4444_5555_6666).expect("p3");
        assert_eq!(p3.name, "M\u{00E9}ndez");
        assert_eq!(p3.category, PedCatalogCategory::Npc);

        assert_eq!(
            tbl.vehicles.get(&0xAAAA_0000_BBBB_0001).map(String::as_str),
            Some("\u{00DC}ber Touring")
        );
        assert_eq!(
            tbl.weapons.get(&0x1234_5678).map(String::as_str),
            Some("Compact Carbine")
        );
        assert_eq!(
            tbl.outfits.get(&0x8765_4321).map(|e| e.name.as_str()),
            Some("Beach Casual")
        );
    }

    #[test]
    fn global_reload_and_lookup_roundtrip() {
        let _lock = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "menyoo_names_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let payload = r#"{
            "schema_version": 1,
            "peds": {
                "0x00000000000000a1": { "model": "a_c_fox_01", "name": "Red Fox", "category": "animal" }
            },
            "vehicles": {
                "0x00000000000000b2": "Sport Coupe"
            },
            "weapons": {
                "0x000000c3": "Service Pistol"
            },
            "outfits": {
                "0x000000d4": "Evening Suit"
            }
        }"#;
        std::fs::write(dir.join("names.json"), payload).expect("write names.json");

        let count = reload(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count, 4);
        assert_eq!(stats(), (1, 1, 1, 1));
        assert_eq!(
            lookup_ped(0xA1),
            Some(PedNameEntry {
                model: "a_c_fox_01".into(),
                name: "Red Fox".into(),
                category: PedCatalogCategory::Animal,
            })
        );
        assert_eq!(lookup_vehicle(0xB2).as_deref(), Some("Sport Coupe"));
        assert_eq!(lookup_weapon(0xC3).as_deref(), Some("Service Pistol"));
        assert_eq!(lookup_outfit(0xD4).as_deref(), Some("Evening Suit"));
        assert_eq!(lookup_ped(0), None);
        assert_eq!(lookup_vehicle(0), None);
        assert_eq!(lookup_weapon(0), None);
        assert_eq!(lookup_outfit(0), None);
    }

    #[test]
    fn malformed_json_fails_gracefully() {
        let tbl = NameTable::parse_json("{ not valid json");
        assert_eq!(tbl.total(), 0);
        let deep = "[".repeat(64) + &"]".repeat(64);
        assert_eq!(NameTable::parse_json(&deep).total(), 0);
    }

    #[test]
    fn animations_and_wardrobe_items_roundtrip_and_zero_filter() {
        let _lock = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "menyoo_names_ext_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let payload = r#"{
            "schema_version": 2,
            "animations": [
                { "category": "Dances", "name": "Ignored Zero", "dict_hash": "0x0", "clip_hash": "0x1", "looped": true, "upper_body": false },
                { "category": "Dances", "name": "Club Groove", "dict_hash": "0x11223344", "clip_hash": "0x55667788", "looped": true, "upper_body": false },
                { "category": "Gestures", "name": "Friendly Wave", "dict_hash32": "0x99aabbcc", "clip_hash32": "0xddeeff01", "loop": false, "upper_body": true }
            ],
            "wardrobe_items": [
                { "slot": "hair", "name": "Ignored Zero", "item_hash": "0x0", "cat_hash": "0x0", "gender": "any" },
                { "slot": "hair", "name": "Short Fade #01", "item_hash": "0x1234abcd", "cat_hash": "0x11112222", "gender": "male" },
                { "slot": "shirts", "name": "Floral Resort Shirt #01", "item_hash": "0x5678ef01", "cat_hash": "0x33334444", "gender": "any" }
            ]
        }"#;
        std::fs::write(dir.join("names.json"), payload).expect("write names.json");

        let count = reload(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count, 4);
        assert_eq!(extended_stats(), (2, 2));

        let anims = animations();
        assert_eq!(anims.len(), 2);
        assert_eq!(anims[0].name, "Club Groove");
        assert_eq!(anims[0].dict_hash, 0x1122_3344);
        assert_eq!(anims[0].clip_hash, 0x5566_7788);
        assert!(anims[0].looped);
        assert!(!anims[0].upper_body);
        assert_eq!(anims[1].name, "Friendly Wave");
        assert!(!anims[1].looped);
        assert!(anims[1].upper_body);

        let items = wardrobe_items();
        assert_eq!(items.len(), 2);
        assert_eq!(
            lookup_wardrobe_item(0x1234_ABCD),
            Some(WardrobeItemEntry {
                slot: "hair".into(),
                name: "Short Fade #01".into(),
                item_hash: 0x1234_ABCD,
                cat_hash: 0x1111_2222,
                gender: "M".into(),
                grooming: true,
            })
        );
        assert_eq!(lookup_wardrobe_item(0), None);
        assert_eq!(lookup_wardrobe_item(0xDEAD_BEEF), None);
    }

    #[test]
    fn missions_section_roundtrip_and_zero_filter() {
        let _lock = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "menyoo_names_missions_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let payload = r#"{
            "schema_version": 3,
            "missions": [
                { "chapter": "Chapter 1", "name": "Ignored Zero", "description": "Skip me", "script_hash": "0x0" },
                { "chapter": "Chapter 1", "name": "Opening Run", "description": "Introductory objective.", "script_hash": "0x11223344" },
                { "chapter": "Chapter 2", "title": "Harbor Heist", "desc": "Cross-dock extraction.", "script_hash32": "0x55667788" }
            ]
        }"#;
        std::fs::write(dir.join("names.json"), payload).expect("write names.json");

        let count = reload(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count, 2);
        assert_eq!(mission_count(), 2);

        let list = missions();
        assert_eq!(list.len(), 2);
        assert_eq!(
            list[0],
            MissionCatalogEntry {
                chapter: "Chapter 1".into(),
                name: "Opening Run".into(),
                description: "Introductory objective.".into(),
                script_hash: 0x1122_3344,
            }
        );
        assert_eq!(
            list[1],
            MissionCatalogEntry {
                chapter: "Chapter 2".into(),
                name: "Harbor Heist".into(),
                description: "Cross-dock extraction.".into(),
                script_hash: 0x5566_7788,
            }
        );
    }

    #[test]
    fn stats_section_roundtrip_and_zero_filter() {
        let _lock = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "menyoo_names_stats_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let payload = r#"{
            "schema_version": 3,
            "stats": {
                "0x0": { "name": "Ignored Zero", "category": "fitness" },
                "0x11223344": { "name": "Cardio Level", "category": "fitness" },
                "0x55667788": { "name": "Partner Trust", "category": "relationship" },
                "0x99aabbcc": { "name": "Street Notoriety", "category": "criminal" },
                "0xddeeff01": "Total Distance Driven"
            }
        }"#;
        std::fs::write(dir.join("names.json"), payload).expect("write names.json");

        let count = reload(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count, 4);
        assert_eq!(stat_count(), 4);
        assert_eq!(
            lookup_stat(0x1122_3344),
            Some(("Cardio Level".into(), "fitness".into()))
        );
        assert_eq!(
            lookup_stat(0x5566_7788),
            Some(("Partner Trust".into(), "relationship".into()))
        );
        assert_eq!(
            lookup_stat(0x99AA_BBCC),
            Some(("Street Notoriety".into(), "criminal".into()))
        );
        assert_eq!(
            lookup_stat(0xDDEE_FF01),
            Some(("Total Distance Driven".into(), "other".into()))
        );
        assert_eq!(lookup_stat(0), None);
    }

    #[test]
    fn body_morphs_and_tattoos_schema_v4_roundtrip_and_zero_filter() {
        let _lock = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "menyoo_names_v4_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let payload = r#"{
            "schema_version": 4,
            "body_morphs": [
                { "region": "Weight", "name": "Ignored Zero", "expr_hash": "0x0", "min": -1.0, "max": 1.5 },
                { "region": "Body Shape", "name": "Torso Build", "expr_hash": "0x11223344", "min": -1.0, "max": 1.5 },
                { "region": "Muscle", "name": "Upper Arms Muscle", "expr_hash": "0x55667788", "min": -0.5, "max": 1.5 }
            ],
            "tattoos": [
                { "zone": "Back", "slot": "back_full", "name": "Ignored Zero", "item_hash": "0x0", "cat_hash": "0x1", "gender": "any" },
                { "zone": "Back", "slot": "back_full", "name": "Compass Rose #01", "item_hash": "0x10101010", "cat_hash": "0x0000bbbb", "gender": "any" },
                { "zone": "Left Arm", "slot": "arm_upper_left", "name": "Anchor Motif #01", "item_hash": "0x20202020", "cat_hash": "0x0000aaaa", "gender": "male" },
                { "zone": "Back", "slot": "back_full", "name": "Palm Silhouette #02", "item_hash": "0x30303030", "cat_hash": "0x0000bbbb", "gender": "female" }
            ]
        }"#;
        std::fs::write(dir.join("names.json"), payload).expect("write names.json");

        let count = reload(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count, 5);
        assert_eq!(wave6_stats(), (2, 3));

        let morphs = body_morphs();
        assert_eq!(morphs.len(), 2);
        assert_eq!(
            morphs[0],
            BodyMorphEntry {
                region: "Body Shape".into(),
                name: "Torso Build".into(),
                expr_hash: 0x1122_3344,
                min: -1.0,
                max: 1.5,
            }
        );
        assert_eq!(morphs[1].region, "Muscle");
        assert_eq!(morphs[1].expr_hash, 0x5566_7788);
        assert!((morphs[1].min - (-0.5)).abs() < 1e-6);
        assert!((morphs[1].max - 1.5).abs() < 1e-6);

        let tat_list = tattoos();
        assert_eq!(tat_list.len(), 3);
        assert_eq!(
            lookup_tattoo(0x2020_2020),
            Some(TattooEntry {
                zone: "Left Arm".into(),
                slot: "arm_upper_left".into(),
                name: "Anchor Motif #01".into(),
                item_hash: 0x2020_2020,
                cat_hash: 0x0000_AAAA,
                gender: "male".into(),
            })
        );
        assert_eq!(lookup_tattoo(0), None);
        assert_eq!(lookup_tattoo(0xDEAD_BEEF), None);

        // Deduplicated and sorted tattoo category hashes for 1-click removal.
        assert_eq!(tattoo_category_hashes(), vec![0x0000_AAAA, 0x0000_BBBB]);
    }

    #[test]
    fn schema_v5_gender_grooming_outfits_and_inventory_items_roundtrip() {
        let _lock = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "menyoo_names_v5_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let payload = r#"{
            "schema_version": 5,
            "outfits": {
                "0x0": { "name": "Ignored Zero", "gender": "M" },
                "0x11111111": { "name": "Tactical Gear", "gender": "M" },
                "0x22222222": { "name": "Evening Dress", "gender": "F" },
                "0x33333333": "Legacy Plain Outfit"
            },
            "wardrobe_items": [
                { "slot": "hair", "name": "Classic Fade", "item_hash": "0xaaaa0001", "cat_hash": "0x10000001", "gender": "M", "grooming": true },
                { "slot": "shades", "name": "Aviator Shades", "item_hash": "0xaaaa0002", "cat_hash": "0x10000002", "gender": "F", "grooming": false },
                { "slot": "bags", "name": "Utility Pack", "item_hash": "0xaaaa0003", "cat_hash": "0x10000003", "gender": "U" }
            ],
            "items": [
                { "category": "Medical & Buffs", "name": "Ignored Zero", "desc": "Skip", "hash": "0x0", "default_qty": 1 },
                { "category": "Medical & Buffs", "name": "Field Medkit", "desc": "Restores health.", "hash": "0xbbbb0001", "default_qty": 10 },
                { "category": "Tools & Gear", "name": "Signal Jammer", "desc": "Blocks trackers.", "hash": "0xbbbb0002", "default_qty": 1 }
            ]
        }"#;
        std::fs::write(dir.join("names.json"), payload).expect("write names.json");

        let count = reload(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count, 8);
        assert_eq!(inventory_item_count(), 2);

        // Outfits: both v5 object and v1-v4 legacy string work seamlessly!
        assert_eq!(lookup_outfit(0x1111_1111).as_deref(), Some("Tactical Gear"));
        assert_eq!(lookup_outfit_gender(0x1111_1111).as_deref(), Some("M"));
        assert_eq!(lookup_outfit_gender(0x2222_2222).as_deref(), Some("F"));
        assert_eq!(lookup_outfit(0x3333_3333).as_deref(), Some("Legacy Plain Outfit"));
        assert_eq!(lookup_outfit_gender(0x3333_3333).as_deref(), Some("U"));
        assert_eq!(
            lookup_outfit_entry(0x2222_2222),
            Some(OutfitNameEntry {
                name: "Evening Dress".into(),
                gender: "F".into(),
            })
        );

        // Wardrobe gender & grooming filters:
        assert_eq!(wardrobe_items_filtered("M", false).len(), 1);
        assert_eq!(wardrobe_items_filtered("M+U", false).len(), 2);
        assert_eq!(wardrobe_items_filtered("all", true).len(), 1);
        assert_eq!(wardrobe_items_filtered("F", true).len(), 0);
        assert_eq!(gender_label("M"), "Male");
        assert_eq!(gender_label("female"), "Female");
        assert_eq!(gender_label("any"), "Unisex");

        // Inventory items lookup & category filter:
        let all_inv = inventory_items();
        assert_eq!(all_inv.len(), 2);
        assert_eq!(
            lookup_inventory_item(0xBBBB_0001),
            Some(InventoryItemEntry {
                category: "Medical & Buffs".into(),
                name: "Field Medkit".into(),
                desc: "Restores health.".into(),
                item_hash: 0xBBBB_0001,
                default_qty: 10,
            })
        );
        assert_eq!(inventory_items_by_category("Tools & Gear").len(), 1);
        assert_eq!(inventory_items_by_category("All").len(), 2);
        assert_eq!(lookup_inventory_item(0), None);
    }

    #[test]
    fn schema_v6_locations_atlas_roundtrip_and_zero_filter() {
        let _lock = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "menyoo_names_v6_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let payload = r#"{
            "schema_version": 6,
            "locations": [
                { "category": "Landmarks", "name": "Ignored Origin", "x": 0.0, "y": 0.0, "z": 0.0, "desc": "Template placeholder" },
                { "category": "Gyms", "name": "Downtown Fitness", "x": 125.5, "y": -430.25, "z": 12.0, "desc": "Outdoor training spot." },
                { "category": "Meditation", "name": "Coastal Overlook", "x": -910.0, "y": 240.0, "z": 48.5, "desc": "Scenic ridge vista." }
            ]
        }"#;
        std::fs::write(dir.join("names.json"), payload).expect("write names.json");

        let count = reload(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count, 2);
        assert_eq!(location_count(), 2);

        let all = locations();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].category, "Gyms");
        assert_eq!(all[0].name, "Downtown Fitness");
        assert!((all[0].x - 125.5).abs() < 1e-5);
        assert!((all[0].y - (-430.25)).abs() < 1e-5);
        assert!((all[0].z - 12.0).abs() < 1e-5);
        assert_eq!(locations_by_category("meditation").len(), 1);
        assert_eq!(locations_by_category("all").len(), 2);
        assert_eq!(locations_by_category("missing").len(), 0);
    }

    #[test]
    fn generic_ped_name_rejects_formatted_player_variants_and_preserves_descriptive_names() {
        for bad in [
            "Player",
            "player",
            "~r~Player~s~",
            "~s~Player [Loaded]",
            "Player 1",
            "Player #002",
            "Player Ped",
            "Player Character",
            "Player Model",
            "Default Player",
            "Freemode Player",
            "MP Player",
            "player_00",
            "player-default",
            "Pedestrian",
            "Ambient NPC",
            "Unnamed Ped",
        ] {
            assert!(is_generic_ped_name(bad), "expected generic rejection for {bad:?}");
        }
        for good in [
            "Tennis Player",
            "Guitar Player",
            "Basketball Player",
            "Tactical Officer (F)",
            "Patrol Police Officer (F)",
            "Harbor Security Guard (M)",
            "Red Fox",
        ] {
            assert!(!is_generic_ped_name(good), "unexpected generic rejection for {good:?}");
        }
        let law_fb = format_unnamed_ped_fallback(PedCatalogCategory::Npc, true, false, 0xABCD_1234_0000_0001);
        assert_eq!(law_fb, "Law Officer [0xABCD1234]");
        assert!(!law_fb.to_ascii_lowercase().contains("player"));
        let npc_fb = format_unnamed_ped_fallback(PedCatalogCategory::Npc, false, false, 0x1122_3344_5566_7788);
        assert_eq!(npc_fb, "NPC Ped [0x11223344]");
        assert!(!npc_fb.to_ascii_lowercase().contains("player"));
        let anim_fb = format_unnamed_ped_fallback(PedCatalogCategory::Animal, false, true, 0x5566_7788_0000_0000);
        assert_eq!(anim_fb, "Wildlife [0x55667788]");
    }
}
