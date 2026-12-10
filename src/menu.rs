// SPDX-License-Identifier: GPL-3.0-or-later
//! Complete GotTwoApples — Universal DirectX 12 Overlay menu tree, submenu stack,
//! rainbow fader, bottom-left feed notifications, and live Host runtime bridge.
//!
//! Menu layout, navigation rules (`MENU_MAXOP = 14`, `MENU_SCROLLOP = 8`,
//! `MENU_BETOP = 6`, `LOOCsub`, auto-skip breaks, wrap-around scrolling), and
//! option taxonomy follow MAFINS's original MenyooSP (GPL-3.0).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::config::{
    FREECAM_CYCLE_KEYS, MenuFont, MenyooConfig, OPEN_KEYS, PRESET_COLOURS, Rgba, StartupPreset,
    THEMES, resolve_stuff_dir, vk_name,
};
use super::hook::{self, MainThreadCmd};
use super::postfx::PostFxParams;
use super::previews::{
    PreviewKind, PreviewSpec, slugify, vehicle_category_slug, weapon_category_slug,
    weather_category_slug,
};
use super::trainer::{
    self, CheatVehicleEntry, MemScanner, OutfitCatalogEntry, PedCatalogEntry, PropCatalogEntry,
    RvaTable, ScanFilter, ScanType, WEAPON_CATEGORIES, WeaponAttachmentEntry, WeaponCatalogEntry,
    WeatherCatalogEntry, WorldTelemetry,
};

/// Original MenyooSP viewport scroll constants (`Menu.h` lines 45-47).
pub const MENU_SCROLLOP: usize = 8;
pub const MENU_BETOP: usize = 6;
pub const MENU_MAXOP: usize = 14;

/// Truncates a long browser row label cleanly with ASCII `...` so it stays inside the menu column.
fn truncate_menu_label(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = text.chars().take(keep).collect();
    while out.ends_with(' ') {
        out.pop();
    }
    out.push_str("...");
    out
}

/// Detects aquatic animal models (sharks, dolphins, whales, fish, rays, turtles) so
/// `Play As Animals` can enable dry-land survival safeguards automatically.
fn is_aquatic_animal_name(name: &str, model_name: &str) -> bool {
    let lo = format!("{} {}", name.to_ascii_lowercase(), model_name.to_ascii_lowercase());
    [
        "shark", "dolphin", "whale", "fish", "orca", "stingray", "manta", "turtle", "octopus",
        "squid", "jellyfish", "manatee", "crab", "lobster", "barracuda", "marlin", "tarpon",
        "tuna", "eel", "seal", "otter",
    ]
    .iter()
    .any(|kw| lo.contains(kw))
}

/// Global live controls read on hot paths by `ambient.rs`, `host.rs`, `perfmon.rs`,
/// `gameinput.rs`, and `pc_kbm.rs` with zero lock contention.
pub struct LiveBridge {
    /// True while GotTwoApples is open (tells `gameinput.rs` to suppress menu keys/buttons).
    pub menu_open: AtomicBool,
    /// Active open/close virtual key (`VK_F8` = 0x77 by default).
    pub open_vk: AtomicU32,
    /// Live FPS cap (0 = uncapped, else 30/45/60/90/120).
    pub fps_cap: AtomicU32,
    /// Title PE base address (set from `run.rs`) for live Engine Inspector.
    pub title_image_base: AtomicU64,
    /// Title total presented frame counter.
    pub frame_count: AtomicU64,
    /// Connected gamepad flag & live button bitmask (updated by `gameinput.rs` / native poller).
    pub pad_connected: AtomicBool,
    /// Detected active controller family (`0` = Xbox/XInput, `1` = PlayStation PS5/PS4, `2` = Generic DirectInput).
    pub pad_kind: AtomicU8,
    pub pad_buttons: AtomicU32,
    /// Live XInput analog triggers (`0..=255`) & left-stick axes (`f32::to_bits`, `-1.0..=1.0`).
    pub pad_lt_u8: AtomicU32,
    pub pad_rt_u8: AtomicU32,
    pub pad_lx_bits: AtomicU32,
    pub pad_ly_bits: AtomicU32,
    /// Right-stick axes (`f32::to_bits`, `-1.0..=1.0`, up = +Y).
    pub pad_rx_bits: AtomicU32,
    pub pad_ry_bits: AtomicU32,
    /// Lock-free visibility bit (`0.00 ms` bypass in `host.rs` when false!).
    pub overlay_active: AtomicBool,
    /// Vision Hax preset, strength & color grading for D3D12 HLSL post-FX pass.
    pub vision_preset: AtomicUsize,
    pub vision_strength_bits: AtomicU32,
    pub postfx_exposure_bits: AtomicU32,
    pub postfx_contrast_bits: AtomicU32,
    pub postfx_saturation_bits: AtomicU32,
    /// Customizable FreeCam / No-Clip Win32 VK codes (0 = unbound).
    pub fc_fwd_vk: AtomicU32,
    pub fc_back_vk: AtomicU32,
    pub fc_left_vk: AtomicU32,
    pub fc_right_vk: AtomicU32,
    pub fc_up_vk: AtomicU32,
    pub fc_down_vk: AtomicU32,
    pub fc_turbo_vk: AtomicU32,
    pub fc_toggle_vk: AtomicU32,
    pub fc_grapple_vk: AtomicU32,
    /// True while `<Press Key...>` FreeCam rebind capture is active (swallows all keys from game!).
    pub awaiting_rebind: AtomicBool,
    /// True while an in-menu keyboard text prompt (Search / Hash / Coords / Name) is open.
    pub text_prompt_active: AtomicBool,
    /// Mirrors `GotTwoApples.ini` `[settings] proxy_log_enabled` lock-free for `dxgi.dll`.
    pub proxy_log_enabled: AtomicBool,
    /// Mirrors `GotTwoApples.ini` `[hud] display_telemetry` lock-free for OS VRAM/RAM query gating.
    pub display_telemetry: AtomicBool,
    /// Cinema FreeCam Roll input (`-1` = roll left Q/LB/L1, `0` = neutral, `+1` = roll right E/RB/R1).
    pub freecam_roll_input: AtomicI8,
    /// Lock-free 1 Hz gameplay flags published by `hook.rs` for Discord Rich Presence.
    pub player_spawned: AtomicBool,
    pub player_in_vehicle: AtomicBool,
}

impl LiveBridge {
    pub const fn new() -> Self {
        Self {
            menu_open: AtomicBool::new(false),
            open_vk: AtomicU32::new(0x76), // VK_F7
            fps_cap: AtomicU32::new(0),
            title_image_base: AtomicU64::new(0),
            frame_count: AtomicU64::new(0),
            pad_connected: AtomicBool::new(false),
            pad_kind: AtomicU8::new(0),
            pad_buttons: AtomicU32::new(0),
            pad_lt_u8: AtomicU32::new(0),
            pad_rt_u8: AtomicU32::new(0),
            pad_lx_bits: AtomicU32::new(0.0f32.to_bits()),
            pad_ly_bits: AtomicU32::new(0.0f32.to_bits()),
            pad_rx_bits: AtomicU32::new(0.0f32.to_bits()),
            pad_ry_bits: AtomicU32::new(0.0f32.to_bits()),
            overlay_active: AtomicBool::new(true),
            vision_preset: AtomicUsize::new(0),
            vision_strength_bits: AtomicU32::new(0.75f32.to_bits()),
            postfx_exposure_bits: AtomicU32::new(0.0f32.to_bits()),
            postfx_contrast_bits: AtomicU32::new(1.0f32.to_bits()),
            postfx_saturation_bits: AtomicU32::new(1.0f32.to_bits()),
            fc_fwd_vk: AtomicU32::new(0x57),
            fc_back_vk: AtomicU32::new(0x53),
            fc_left_vk: AtomicU32::new(0x41),
            fc_right_vk: AtomicU32::new(0x44),
            fc_up_vk: AtomicU32::new(0x20),
            fc_down_vk: AtomicU32::new(0x11),
            fc_turbo_vk: AtomicU32::new(0x10),
            fc_toggle_vk: AtomicU32::new(0x00),
            fc_grapple_vk: AtomicU32::new(0x47),
            awaiting_rebind: AtomicBool::new(false),
            text_prompt_active: AtomicBool::new(false),
            proxy_log_enabled: AtomicBool::new(true),
            display_telemetry: AtomicBool::new(false),
            freecam_roll_input: AtomicI8::new(0),
            player_spawned: AtomicBool::new(false),
            player_in_vehicle: AtomicBool::new(false),
        }
    }
}

pub static BRIDGE: LiveBridge = LiveBridge::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CatalogScanKind {
    Vehicles,
    Peds,
    Props,
    Weapons { give_all_after: bool },
    Attachments,
    Outfits,
    Weathers,
}

impl CatalogScanKind {
    fn tag(self) -> u8 {
        match self {
            Self::Vehicles => 1,
            Self::Peds => 2,
            Self::Props => 3,
            Self::Weapons { .. } => 4,
            Self::Attachments => 5,
            Self::Outfits => 6,
            Self::Weathers => 7,
        }
    }

    fn same_catalog(self, other: Self) -> bool {
        self.tag() == other.tag()
    }
}

struct CatalogScanJob {
    kind: CatalogScanKind,
    base: u64,
    rvas: Arc<RvaTable>,
    silent: bool,
}

enum CatalogScanResult {
    Vehicles {
        items: Vec<CheatVehicleEntry>,
        silent: bool,
    },
    Peds {
        items: Vec<PedCatalogEntry>,
        silent: bool,
    },
    Props {
        items: Vec<PropCatalogEntry>,
        silent: bool,
    },
    Weapons {
        items: Vec<WeaponCatalogEntry>,
        give_items: Vec<(u32, u32, u32)>,
        silent: bool,
        give_all_after: bool,
    },
    Attachments {
        items: Vec<WeaponAttachmentEntry>,
        silent: bool,
    },
    Outfits {
        items: Vec<OutfitCatalogEntry>,
        silent: bool,
    },
    Weathers {
        items: Vec<WeatherCatalogEntry>,
        silent: bool,
    },
}

static CATALOG_WORKER_RUNNING: AtomicBool = AtomicBool::new(false);
static CATALOG_HAS_RESULTS: AtomicBool = AtomicBool::new(false);
static CATALOG_ACTIVE_KIND: AtomicU8 = AtomicU8::new(0);
static CATALOG_JOB_QUEUE: Mutex<VecDeque<CatalogScanJob>> = Mutex::new(VecDeque::new());
static CATALOG_RESULT_QUEUE: Mutex<VecDeque<CatalogScanResult>> = Mutex::new(VecDeque::new());

/// Queues a catalog scan onto a SINGLE serialized background worker thread so neither first-open
/// nor manual rescans ever stall `Present()` or flood Windows VAD locks with parallel threads.
fn enqueue_catalog_scan(kind: CatalogScanKind, base: u64, rvas: &RvaTable, silent: bool) -> bool {
    let mut queued = false;
    {
        let mut q = CATALOG_JOB_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = q.iter_mut().find(|j| j.kind.same_catalog(kind)) {
            if !silent {
                existing.silent = false;
            }
            if let (
                CatalogScanKind::Weapons {
                    give_all_after: existing_give,
                },
                CatalogScanKind::Weapons {
                    give_all_after: true,
                },
            ) = (&mut existing.kind, kind)
            {
                *existing_give = true;
            }
        } else {
            q.push_back(CatalogScanJob {
                kind,
                base,
                rvas: Arc::new(rvas.clone()),
                silent,
            });
            queued = true;
        }
    }
    if !CATALOG_WORKER_RUNNING.swap(true, Ordering::AcqRel) {
        let _ = std::thread::Builder::new()
            .name("menyoo-dx12-catalog-worker".into())
            .spawn(catalog_worker_loop);
    }
    queued
}

fn catalog_worker_loop() {
    loop {
        let job_opt = {
            let mut q = CATALOG_JOB_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            q.pop_front()
        };
        let Some(job) = job_opt else {
            CATALOG_ACTIVE_KIND.store(0, Ordering::Release);
            CATALOG_WORKER_RUNNING.store(false, Ordering::Release);
            // Guard against lost wakeup if a job arrived right before clearing RUNNING.
            let has_more = {
                let q = CATALOG_JOB_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                !q.is_empty()
            };
            if has_more && !CATALOG_WORKER_RUNNING.swap(true, Ordering::AcqRel) {
                continue;
            }
            break;
        };

        CATALOG_ACTIVE_KIND.store(job.kind.tag(), Ordering::Release);
        let res = match job.kind {
            CatalogScanKind::Vehicles => CatalogScanResult::Vehicles {
                items: trainer::scan_live_vehicle_catalog(job.base, &job.rvas),
                silent: job.silent,
            },
            CatalogScanKind::Peds => CatalogScanResult::Peds {
                items: trainer::scan_live_ped_catalog(job.base, &job.rvas),
                silent: job.silent,
            },
            CatalogScanKind::Props => CatalogScanResult::Props {
                items: trainer::scan_live_prop_catalog(job.base, &job.rvas),
                silent: job.silent,
            },
            CatalogScanKind::Weapons { give_all_after } => {
                let scanned = trainer::scan_live_weapon_catalog(job.base, &job.rvas);
                let direct_items: Vec<(u32, u32, u32)> = scanned
                    .iter()
                    .filter(|w| w.cat_direct_ok)
                    .map(|w| (w.hash32, w.award_hash32, w.ammo_award_hash32))
                    .collect();
                let give_items: Vec<(u32, u32, u32)> = if !direct_items.is_empty() {
                    direct_items
                } else {
                    scanned
                        .iter()
                        .filter(|w| w.in_inv_db)
                        .map(|w| (w.hash32, w.award_hash32, w.ammo_award_hash32))
                        .collect()
                };
                CatalogScanResult::Weapons {
                    items: scanned,
                    give_items,
                    silent: job.silent,
                    give_all_after,
                }
            }
            CatalogScanKind::Attachments => CatalogScanResult::Attachments {
                items: trainer::scan_live_weapon_attachments(job.base, &job.rvas),
                silent: job.silent,
            },
            CatalogScanKind::Outfits => CatalogScanResult::Outfits {
                items: trainer::scan_live_player_outfits(job.base, &job.rvas),
                silent: job.silent,
            },
            CatalogScanKind::Weathers => CatalogScanResult::Weathers {
                items: trainer::scan_live_weather_catalog(job.base, &job.rvas),
                silent: job.silent,
            },
        };
        {
            let mut out = CATALOG_RESULT_QUEUE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            out.push_back(res);
            CATALOG_HAS_RESULTS.store(true, Ordering::Release);
        }
        // Brief breather between serialized scans so back-to-back initial scans never crowd frames.
        let more_queued = {
            let q = CATALOG_JOB_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            !q.is_empty()
        };
        if more_queued {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmenuId {
    MainMenu,
    Favorites,
    Players,
    PlayerOptions,
    InventoryItems,
    SurvivalCores,
    CashEditor,
    /// FiveM-style wardrobe: one row per clothing category.
    Wardrobe,
    /// The items of the category picked in `Wardrobe` (`wardrobe_cat`).
    WardrobeCategory,
    WardrobeOutfits,
    SavedOutfits,
    WardrobePartTransfer,
    WardrobeItemsBrowser,
    TattooStudio,
    PlayerModelChanger,
    PlayAsAnimals,
    PlayerBodyPhysique,
    BodyProfiles,
    BodyMorphs,
    LiveStatsBrowser,
    PlayerAnimations,
    AnimationPlayer,
    PlayerProofs,
    PedSpawner,
    NpcWeaponAssign,
    PlayerControls,
    VehicleOptions,
    VehicleTechSystems,
    VehicleSpawner,
    VehicleCustoms,
    VehicleLscMods,
    VehicleTuningIds,
    VehicleExtras,
    VehicleDoors,
    SavedVehicles,
    TeleportOptions,
    WaypointManager,
    WaypointLandmarks,
    WaypointFavourites,
    TeleportMetro,
    TeleportCustomCoords,
    TeleportFavourites,
    TeleportBookmarks,
    WeaponOptions,
    WeaponAttachments,
    GravityGun,
    VehicleLaunchGun,
    WeatherLighting,
    TimeOptions,
    ObjectSpooner,
    SpoonerDatabase,
    SpoonerSettings,
    SpoonerScenes,
    SpoonerMaps,
    MiscOptions,
    FunChaos,
    Testing,
    TestingPlayer,
    TestingVehicles,
    TestingWeapons,
    TestingCamera,
    TestingWorld,
    Rainbomizer,
    WaterSeaLevel,
    ZombieApocalypse,
    MissionLauncher,
    ChaosRandomizer,
    StudioPresets,
    VisionHax,
    HudOptions,
    EngineTools,
    MemoryScanner,
    RvaInspector,
    Settings,
    SettingsThemes,
    SettingsColours,
    SettingsColourEdit(ColourTarget),
    SettingsFonts,
    SettingsFontEdit(FontTarget),
    SettingsMenuPos,
    SettingsFreeCamBinds,
    Plugins,
    PluginCustom(u32),
    Scripts,
    CoopOnline,
}

impl SubmenuId {
    /// Stable string key persisted inside `GotTwoApples/favorites.json`.
    pub fn key_name(self) -> String {
        format!("{self:?}")
    }

    /// Parses a key previously produced by [`Self::key_name`].
    pub fn from_key_name(key: &str) -> Option<Self> {
        let s = key.trim();
        if let Some(inner) = s.strip_prefix("SettingsColourEdit(").and_then(|v| v.strip_suffix(')')) {
            let t = match inner {
                "TitleBox" => ColourTarget::TitleBox,
                "Background" => ColourTarget::Background,
                "TitleText" => ColourTarget::TitleText,
                "OptionText" => ColourTarget::OptionText,
                "SelectedText" => ColourTarget::SelectedText,
                "OptionBreaks" => ColourTarget::OptionBreaks,
                "OptionCount" => ColourTarget::OptionCount,
                "SelectionBox" => ColourTarget::SelectionBox,
                "Accent" => ColourTarget::Accent,
                _ => return None,
            };
            return Some(Self::SettingsColourEdit(t));
        }
        if let Some(inner) = s.strip_prefix("SettingsFontEdit(").and_then(|v| v.strip_suffix(')')) {
            let t = match inner {
                "Title" => FontTarget::Title,
                "Options" => FontTarget::Options,
                "Selection" => FontTarget::Selection,
                "Breaks" => FontTarget::Breaks,
                _ => return None,
            };
            return Some(Self::SettingsFontEdit(t));
        }
        if let Some(inner) = s.strip_prefix("PluginCustom(").and_then(|v| v.strip_suffix(')')) {
            return inner.parse::<u32>().ok().map(Self::PluginCustom);
        }
        Some(match s {
            "MainMenu" => Self::MainMenu,
            "Favorites" => Self::Favorites,
            "Players" => Self::Players,
            "PlayerOptions" => Self::PlayerOptions,
            "InventoryItems" => Self::InventoryItems,
            "SurvivalCores" => Self::SurvivalCores,
            "CashEditor" => Self::CashEditor,
            "Wardrobe" => Self::Wardrobe,
            "WardrobeCategory" => Self::WardrobeCategory,
            "WardrobeOutfits" => Self::WardrobeOutfits,
            "SavedOutfits" => Self::SavedOutfits,
            "WardrobePartTransfer" => Self::WardrobePartTransfer,
            "WardrobeItemsBrowser" => Self::WardrobeItemsBrowser,
            "TattooStudio" => Self::TattooStudio,
            "PlayerModelChanger" => Self::PlayerModelChanger,
            "PlayAsAnimals" => Self::PlayAsAnimals,
            "PlayerBodyPhysique" => Self::PlayerBodyPhysique,
            "BodyProfiles" => Self::BodyProfiles,
            "BodyMorphs" => Self::BodyMorphs,
            "LiveStatsBrowser" => Self::LiveStatsBrowser,
            "PlayerAnimations" => Self::PlayerAnimations,
            "AnimationPlayer" => Self::AnimationPlayer,
            "PlayerProofs" => Self::PlayerProofs,
            "PedSpawner" => Self::PedSpawner,
            "NpcWeaponAssign" => Self::NpcWeaponAssign,
            "PlayerControls" => Self::PlayerControls,
            "VehicleOptions" => Self::VehicleOptions,
            "VehicleTechSystems" => Self::VehicleTechSystems,
            "VehicleSpawner" => Self::VehicleSpawner,
            "VehicleCustoms" => Self::VehicleCustoms,
            "VehicleLscMods" => Self::VehicleLscMods,
            "VehicleTuningIds" => Self::VehicleTuningIds,
            "VehicleExtras" => Self::VehicleExtras,
            "VehicleDoors" => Self::VehicleDoors,
            "SavedVehicles" => Self::SavedVehicles,
            "TeleportOptions" => Self::TeleportOptions,
            "WaypointManager" => Self::WaypointManager,
            "WaypointLandmarks" => Self::WaypointLandmarks,
            "WaypointFavourites" => Self::WaypointFavourites,
            "TeleportMetro" => Self::TeleportMetro,
            "TeleportCustomCoords" => Self::TeleportCustomCoords,
            "TeleportFavourites" => Self::TeleportFavourites,
            "TeleportBookmarks" => Self::TeleportBookmarks,
            "WeaponOptions" => Self::WeaponOptions,
            "WeaponAttachments" => Self::WeaponAttachments,
            "GravityGun" => Self::GravityGun,
            "VehicleLaunchGun" => Self::VehicleLaunchGun,
            "WeatherLighting" => Self::WeatherLighting,
            "TimeOptions" => Self::TimeOptions,
            "ObjectSpooner" => Self::ObjectSpooner,
            "SpoonerDatabase" => Self::SpoonerDatabase,
            "SpoonerSettings" => Self::SpoonerSettings,
            "SpoonerScenes" => Self::SpoonerScenes,
            "SpoonerMaps" => Self::SpoonerMaps,
            "MiscOptions" => Self::MiscOptions,
            "FunChaos" => Self::FunChaos,
            "Testing" => Self::Testing,
            "Rainbomizer" => Self::Rainbomizer,
            "WaterSeaLevel" => Self::WaterSeaLevel,
            "ZombieApocalypse" => Self::ZombieApocalypse,
            "MissionLauncher" => Self::MissionLauncher,
            "ChaosRandomizer" => Self::ChaosRandomizer,
            "StudioPresets" => Self::StudioPresets,
            "VisionHax" => Self::VisionHax,
            "HudOptions" => Self::HudOptions,
            "EngineTools" => Self::EngineTools,
            "MemoryScanner" => Self::MemoryScanner,
            "RvaInspector" => Self::RvaInspector,
            "Settings" => Self::Settings,
            "SettingsThemes" => Self::SettingsThemes,
            "SettingsColours" => Self::SettingsColours,
            "SettingsFonts" => Self::SettingsFonts,
            "SettingsMenuPos" => Self::SettingsMenuPos,
            "SettingsFreeCamBinds" => Self::SettingsFreeCamBinds,
            "Plugins" => Self::Plugins,
            "Scripts" => Self::Scripts,
            "CoopOnline" => Self::CoopOnline,
            _ => return None,
        })
    }
}

/// One user-starred favorite item persisted in `GotTwoApples/favorites.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FavoriteEntry {
    pub sub_key: String,
    pub action_key: String,
    pub label: String,
}

const FAVORITES_FILE_NAME: &str = "favorites.json";

fn escape_fav_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Parses a JSON string literal starting at `bytes[start] == b'"'`, returning `(unescaped, next_index)`.
fn parse_json_str_at(s: &str, start: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 1;
                if i >= bytes.len() {
                    return None;
                }
                match bytes[i] {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    other => out.push(other as char),
                }
                i += 1;
            }
            b'"' => return Some((out, i + 1)),
            _ => {
                let ch = s[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    None
}

pub fn load_favorites(stuff_dir: &Path) -> Vec<FavoriteEntry> {
    let path = stuff_dir.join(FAVORITES_FILE_NAME);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut in_obj = false;
    let mut cur_sub = String::new();
    let mut cur_act = String::new();
    let mut cur_lbl = String::new();
    let mut pending_key: Option<String> = None;

    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                in_obj = true;
                cur_sub.clear();
                cur_act.clear();
                cur_lbl.clear();
                pending_key = None;
                i += 1;
            }
            b'}' => {
                if in_obj && !cur_sub.is_empty() && !cur_act.is_empty() {
                    let entry = FavoriteEntry {
                        sub_key: std::mem::take(&mut cur_sub),
                        action_key: std::mem::take(&mut cur_act),
                        label: std::mem::take(&mut cur_lbl),
                    };
                    if !out
                        .iter()
                        .any(|e: &FavoriteEntry| e.sub_key == entry.sub_key && e.action_key == entry.action_key)
                    {
                        out.push(entry);
                    }
                }
                in_obj = false;
                pending_key = None;
                i += 1;
            }
            b'"' => {
                if let Some((val, next)) = parse_json_str_at(&text, i) {
                    if in_obj {
                        if let Some(k) = pending_key.take() {
                            match k.as_str() {
                                "sub" => cur_sub = val,
                                "action" => cur_act = val,
                                "label" => cur_lbl = val,
                                _ => {}
                            }
                        } else {
                            let mut j = next;
                            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                                j += 1;
                            }
                            if bytes.get(j) == Some(&b':') {
                                pending_key = Some(val);
                                i = j + 1;
                                continue;
                            }
                        }
                    }
                    i = next;
                } else {
                    break;
                }
            }
            _ => i += 1,
        }
    }
    out
}

pub fn save_favorites(stuff_dir: &Path, favs: &[FavoriteEntry]) -> std::io::Result<()> {
    std::fs::create_dir_all(stuff_dir)?;
    let mut json = String::from("{\n  \"favorites\": [\n");
    for (idx, f) in favs.iter().enumerate() {
        let comma = if idx + 1 < favs.len() { "," } else { "" };
        json.push_str(&format!(
            "    {{\"sub\": \"{}\", \"action\": \"{}\", \"label\": \"{}\"}}{comma}\n",
            escape_fav_json(&f.sub_key),
            escape_fav_json(&f.action_key),
            escape_fav_json(&f.label),
        ));
    }
    json.push_str("  ]\n}\n");
    std::fs::write(stuff_dir.join(FAVORITES_FILE_NAME), json)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColourTarget {
    TitleBox,
    Background,
    TitleText,
    OptionText,
    SelectedText,
    OptionBreaks,
    OptionCount,
    SelectionBox,
    Accent,
}

impl ColourTarget {
    pub const fn title(self) -> &'static str {
        match self {
            Self::TitleBox => "Title Box",
            Self::Background => "Background",
            Self::TitleText => "Title Text",
            Self::OptionText => "Option Text",
            Self::SelectedText => "Selected Text",
            Self::OptionBreaks => "Option Breaks",
            Self::OptionCount => "Option Count",
            Self::SelectionBox => "Selection Box",
            Self::Accent => "Sandbox Engine Accent",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontTarget {
    Title,
    Options,
    Selection,
    Breaks,
}

impl FontTarget {
    pub const fn title(self) -> &'static str {
        match self {
            Self::Title => "Title Font",
            Self::Options => "Options Font",
            Self::Selection => "Selected Font",
            Self::Breaks => "Breaks Font",
        }
    }
}

/// Visual kind rendered on the right side of a menu option row.
#[derive(Clone, Debug)]
pub enum ItemRight {
    None,
    SubmenuArrow,
    /// GotTwoApples's iconic circular green/red `rankglobe_21x21_colour` ON/OFF dot!
    ToggleGlobe(bool),
    /// Checkmark / blank box (`TICKOL::TICK` / `TICKOL::BOXTICK`).
    Tick(bool),
    /// `< value >` adjustable slider/number or texter.
    Slider { text: String, adjustable: bool },
    /// Static right-aligned status tag.
    Tag(String),
}

/// Kind of in-menu keyboard text input modal (`TextPrompt`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextPromptKind {
    VehicleSearch,
    WeaponSearch,
    PropSearch,
    PedSearch,
    SpawnHash64,
    SpoonerPropHash64,
    CustomCoords,
    FavouriteName,
    SaveCustomTheme,
    SaveCustomVehicle,
    SaveSpoonerScene,
    SaveSpoonerMapName,
    SaveOutfit,
    CustomPlate,
    ApplyOutfitById,
    OutfitSearch,
    SkinSearch,
    CustomSkinHash,
    WaypointCoords,
    WaypointFavName,
    AnimalSearch,
    WardrobeItemSearch,
    AnimSearch,
    SavePartPreset,
    LiveStatSearch,
    MissionSearch,
    TattooSearch,
    InventorySearch,
    SaveBookmarkName,
    CoopJoinAddr,
    CoopJoinServer,
    CoopPlayerName,
}

#[derive(Clone, Debug)]
pub struct TextPrompt {
    pub kind: TextPromptKind,
    pub title: String,
    pub hint: String,
    pub buffer: String,
}

/// Action identifier executed when the user presses Select / Left / Right.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    None,
    OpenSub(SubmenuId),
    OpenTextPrompt(TextPromptKind),
    // Player & Input
    ReplenishPlayer,
    TogglePlayerInvincible,
    TogglePlayerInvisible,
    ToggleNoRagdoll,
    ToggleSeatbelt,
    ToggleSuperRun,
    AdjustSuperRunSpeed,
    ToggleSuperJump,
    AdjustSuperJumpHeight,
    ToggleNeverWanted,
    AdjustWantedLevel,
    ToggleAutoClean,
    ToggleIgnored,
    ToggleFreeCam,
    TogglePlayerNoclip,
    AdjustNoclipSpeed,
    TogglePlayerProof(u32),
    ToggleInfStamina,
    ForcePlayerSkyfall,
    RandomizeWardrobe,
    AddStoryCash { amount: i64, bank: bool },
    RefreshCashBalances,
    AdjustWardrobeSeed,
    ApplyWardrobeSeed,
    LoadSavedOutfit(usize),
    ScanLivePeds,
    ClearPedSearch,
    SpawnLivePed { idx: usize, bodyguard: bool },
    ToggleBodyguardFollow,
    ClearBodyguards,
    // Vehicle
    SpawnBuiltInVehicle(usize),
    SpawnLiveVehicle(usize),
    ScanLiveVehicles,
    CycleVehicleCategory,
    ToggleKeepSpawnedVehicles,
    ToggleSpawnInsideVehicle,
    WarpIntoLastVehicle,
    ClearVehicleSearch,
    VehicleRepair,
    FlipVehicleUpright,
    DeleteCurrentVehicle,
    ToggleVehicleEngine,
    VehicleDoorsAll(u8),
    VehicleDoorSingle(u8, i32),
    ToggleVehInvincible,
    ToggleVehAutoRepair,
    ToggleVehRainbow,
    ToggleVehHornBoost,
    ToggleVehFly,
    ToggleVehWeapons,
    AdjustVehPowerMult,
    AdjustVehCustomR,
    AdjustVehCustomG,
    AdjustVehCustomB,
    ApplyVehPaintPreset(usize),
    AdjustVehSecR,
    AdjustVehSecG,
    AdjustVehSecB,
    ApplyVehSecPreset(usize),
    ToggleVehNeon,
    AdjustVehNeonR,
    AdjustVehNeonG,
    AdjustVehNeonB,
    ApplyVehNeonPreset(usize),
    AdjustVehDirtLevel,
    AdjustVehModKit,
    MaxUpgradeVehicle,
    LoadSavedVehicle(usize),
    // Teleport
    TeleportForward,
    TeleportWaypoint,
    TeleportNearestVehicle,
    TeleportPreset(usize),
    AdjustCoordX,
    AdjustCoordY,
    AdjustCoordZ,
    ApplyCustomCoords,
    GrabLiveCoords,
    SaveFavouriteCoord,
    ApplyFavouriteCoord(usize),
    // Weapon
    GiveTacticalLoadout,
    RemoveAllWeapons,
    RefillAllAmmo,
    ScanLiveWeapons,
    CycleWeaponCategory,
    ClearWeaponSearch,
    GiveLiveWeapon(usize),
    CycleFunGunMode,
    ToggleInfAmmo,
    ToggleNoReload,
    ToggleExplosiveBullets,
    ToggleFireAmmo,
    ToggleExplosiveMelee,
    ToggleOneHitKill,
    AdjustWeaponDamage,
    // Weather & Lighting (LIVE!)
    ScanLiveWeathers,
    ApplyLiveWeather(usize),
    AdjustEngineWeatherId,
    ToggleEngineWeatherLock,
    ApplyEngineWeatherNow,
    CycleEngineWeatherLive,
    // Time & Game Speed (LIVE!)
    AdjustTimeHour,
    AdjustTimeMinute,
    ApplyTimePreset(i32, i32),
    CycleDayCycleSpeed,
    TogglePauseClock,
    ToggleSyncClock,
    // Object Spooner
    ToggleSpoonerMode,
    ScanLiveProps,
    ClearPropSearch,
    SpoonerSpawn(usize),
    SpoonerSpawnLiveProp(usize),
    SpoonerTrackLastVehicle,
    SpoonerGrabNearest,
    SpoonerGrabAimed,
    SpoonerSelectProp,
    SpoonerNudgeX,
    SpoonerNudgeY,
    SpoonerNudgeZ,
    SpoonerRotateYaw,
    SpoonerRotatePitch,
    SpoonerRotateRoll,
    SpoonerCloneSelected,
    SpoonerToggleAttach,
    SpoonerToggleFreeze,
    SpoonerToggleGod,
    SpoonerDeleteSelected,
    SpoonerClearAll,
    LoadSpoonerScene(usize),
    ToggleSpoonerDynamic,
    ToggleSpoonerInvincible,
    ToggleSpoonerBox,
    // Misc / World / Vision / HUD / Engine / Memory Scanner (LIVE!)
    ToggleMoonGravity,
    AdjustWorldGravity,
    ResetWorldGravity,
    ClearNearbyVehicles,
    ClearNearbyPeds,
    ClearNearbyProps,
    ClearAreaAll,
    ExplodeNearbyVehicles,
    LaunchNearbyPeds,
    TriggerExplosionAhead,
    SelectVisionPreset(usize),
    AdjustVisionStrength,
    AdjustVisionExposure,
    AdjustVisionContrast,
    AdjustVisionSaturation,
    ResetVisionGrading,
    ToggleDisplayFps,
    ToggleProfiler,
    ToggleProfilerOnScreen,
    ToggleDisplayTelemetry,
    ToggleDisplayClock,
    ToggleAnalogueClock,
    ToggleDisplaySpeedo,
    ToggleSpeedoKph,
    ToggleCompass,
    ToggleDisplayXyzh,
    ToggleClock24h,
    ToggleCinematicBars,
    CycleCrosshair,
    ToggleShowNotifications,
    ToggleShowInstructional,
    ToggleShowDescriptionBar,
    // Funny DirectX 12 / Metro Quirks
    QuirkVice1986Mode,
    QuirkPanicButton,
    SaveOverlayScreenshot,
    RebindFreeCam(u8),
    ApplyFreeCamPreset(u8),
    ResetFreeCamBinds,
    ToggleFirstPerson,
    ToggleFpHidePed,
    AdjustFpEyeZ,
    AdjustFpFwdOff,
    AdjustFpFov,
    CycleFpVehMode,
    ResetFirstPersonSettings,
    ToggleDetachedCam,
    TeleportPlayerToPhotoCam,
    ToggleMayhemTraffic,
    LaunchLookedAtVehicle,
    ExplodeLookedAtVehicle,
    StealNearestVehicle,
    HulkGroundSlamNow,
    ToggleHulkSlamLoop,
    ToggleRedHulk,
    ToggleSuperPunch,
    ToggleGrapplePull,
    OrbitalStrikeAtCrosshair,
    ToggleFreezeWorldPhoto,
    TogglePhotoModeUnrestricted,
    CycleFpsCap,
    HotReloadAll,
    ToggleMainHook,
    UnlockBuiltinCheats,
    ScanCycleType,
    ScanAdjustTarget,
    ScanFirst,
    ScanRefine(ScanFilter),
    ScanWriteHit(usize),
    ScanClear,
    AdjustPedDensity,
    AdjustVehDensity,
    ToggleJumpAround,
    ToggleMeteorShower,
    // Schema v8.0 Survival & Cores, Vehicle Fuel/Lights/Mods & Weapon Maintenance
    ReplenishAllCores,
    CleanPedDamage,
    ClearBountyAndHeat,
    ToggleInfCoresSpecial,
    ToggleNoWitnesses,
    ToggleOneShotNpcs,
    ToggleNeverDrown,
    ToggleBulletproofInVeh,
    TogglePedConfigFlag(u32),
    RefillVehicleFuel,
    ToggleVehInfFuel,
    SuperWashVehicle,
    ToggleVehHeadlights,
    ToggleVehHighBeams,
    ToggleVehAuxLights,
    ToggleVehSiren,
    AdjustVehLightMult,
    AdjustVehLightMode,
    ToggleVehModBit(u32),
    AdjustVehSmokeR,
    AdjustVehSmokeG,
    AdjustVehSmokeB,
    ToggleVehCarJump,
    ToggleVehSuperBrake,
    ToggleVehStickyTires,
    VehicleHopNow,
    VehicleInstantStop,
    ToggleNoWepDegradation,
    CleanActiveWeapon,
    ToggleFastReloadFlag,
    CycleWeaponAmmoType,
    // Schema v9.0 Full GotTwoApples Remake: Armed Defenders/Attackers, Gang Wars, Vehicle Wheel/Stunts, World Chaos & Spooner DB
    CyclePedSpawnRole,
    CyclePedWeapon,
    TogglePedSpawnInvincible,
    SpawnArmedDefender,
    SpawnArmedAttacker,
    SpawnGangWar3v3,
    ClonePlayerPed(u8),
    CommandDefenders(u8),
    ArmAllBodyguards,
    ClearAttackers,
    TogglePedRiot,
    ForcePlayerRagdoll,
    ClearPlayerTasks,
    ToggleVehInvisible,
    ToggleVehFrozen,
    ToggleVehRainbowNeon,
    ToggleVehAutoFlip,
    ToggleVehBulletproofTires,
    ToggleVehDriftMode,
    AdjustVehGripMult,
    VehicleStunt(u8),
    ForcePushShockwave,
    ToggleBlackHole,
    FreezeNearbyVehicles(bool),
    FreezeNearbyPeds(bool),
    LaunchNearbyVehicles,
    MakeNearbyPedsSurrender,
    SpoonerSelectIndex(usize),
    SpoonerTeleportToSelected,
    SpoonerBringSelected,
    SpoonerTaskSelectedPed(u8),
    SpoonerAdjustAttachX,
    SpoonerAdjustAttachY,
    SpoonerAdjustAttachZ,
    // Schema v10.0 Complete MenyooSP + Sandbox Engine Parity actions
    UseNearestScenario,
    ToggleDrunkMode,
    ToggleSuperSwim,
    SpawnEscortConvoy,
    AutoPilotDriveToWaypoint,
    AutoPilotDriveWander,
    AutoPilotStop,
    AdjustAutoPilotSpeed,
    CycleAutoPilotStyle,
    ToggleVehDriveOnWater,
    AdjustWaterPlaneZ,
    ToggleVehSuperDownforce,
    ToggleVehRampPlow,
    AdjustVehGloss,
    AdjustVehLivery,
    AdjustVehFuelRate,
    ToggleAimbot,
    ToggleWeaponFlashlight,
    ToggleAntiGravTraffic,
    ToggleRainbowTraffic,
    SpoonerCycleAttachTarget,
    SpoonerAdjustAttachPitch,
    SpoonerAdjustAttachRoll,
    SpoonerAdjustAttachYaw,
    SpoonerResetAttachTransform,
    // Schema v11.0 Complete Master Edition actions
    WipeAllCrimeHeat,
    ToggleCctvStealthShield,
    ToggleNoOpenCarryPanic,
    ToggleBreatheFire,
    ToggleGhostRider,
    TogglePlayerForcefield,
    AdjustPlayerScale,
    AdjustPlayerAlpha,
    IgniteSelfOrNearby(bool),
    SkyLaunchParachute,
    ToggleParachuteGlide,
    ToggleScubaDive,
    ToggleEagleEye,
    ToggleHandFlamePtfx,
    MaxAllPlayerStats,
    PlayerEmoteAction(u8),
    RestrainNearestPed,
    UnrestrainNearestPed,
    ToggleCarryNearestPed,
    SummonPetCompanion,
    ToggleRideNearestPed,
    WarpToNearestTrain,
    ToggleVehNeonChannel(usize),
    ToggleVehExtra(u32),
    AdjustVehGravity,
    AdjustVehMaxSpeed,
    AdjustVehSlamZ,
    ToggleVehSlipstream,
    ToggleVehWheelFirePtfx,
    ToggleVehTowMagnet,
    ToggleVehLockState,
    ToggleVehEnginePower,
    ToggleVehAlarm,
    ToggleVehRadioMute,
    AdjustVehTintParam,
    AdjustVehAlpha,
    VehicleDoorLatch(i32, bool),
    IgniteVehicleEngine,
    CycleExplosionTag,
    ToggleTriggerbot,
    ToggleTranqRounds,
    AdjustWeaponSoot,
    AdjustWeaponDirt,
    AdjustWeaponRust,
    ScanLiveAttachments,
    EquipLiveAttachment(usize),
    RemoveLiveAttachment(usize),
    // Schema v12.0 Live Waypoint Setter/Clearer & Real MetaPed Outfits
    SetWaypointAhead,
    SetWaypointAhead500,
    SetWaypointPreset(usize),
    SetWaypointFavourite(usize),
    ClearWaypoint,
    ToggleAutoTpWaypoint,
    ToggleWaypointHotkey,
    ScanLiveOutfits,
    ApplyLiveOutfit(usize),
    CycleLiveOutfit,
    ClearOutfitSearch,
    CyclePedFilter,
    StripPlayerClothes,
    ApplyPlayerUnderwearPreset,
    RestoreDefaultOutfit,
    StripNearbyNpcsClothes,
    ToggleStripWorldNpcs,
    TeleportNearestPoiBlip,
    // Wave 2: Water & Sea Level, Gravity Gun, Vehicle Launch Gun, Zombie Apocalypse Mode
    AdjustSeaLevelOffset,
    SetSeaLevelPreset(i32),
    CycleWaterSeaState,
    ResetWaterAndSeaLevel,
    ToggleGravityGun,
    AdjustGravityGunDist,
    AdjustGravityGunForce,
    ToggleGravityGunProps,
    ToggleCarLaunchGun,
    AdjustCarLaunchSpeed,
    ToggleCarLaunchRandom,
    ClearLaunchedVehicles,
    ToggleZombieApocalypse,
    SpawnZombieHorde,
    ClearZombieHorde,
    // Wave 3 (Schema v16): Play As Animals, Permanent Skin Override, Cross-Ped Wardrobe Parts, Animation Player
    ClearAnimalSearch,
    BecomeAnimalSkin(usize),
    RandomizePedVariation,
    TeleportToOcean,
    ToggleBirdFlightBoost,
    TogglePermanentSkin,
    LockCurrentSkinPermanently,
    ClearPermanentSkin,
    InspectPedParts(bool),
    CopyAllInspectedParts,
    TogglePartClickMode,
    InteractInspectedPart(usize),
    ApplyClipboardParts(bool),
    ApplySavedPartPreset(usize),
    CycleWardrobeItemSlot,
    ClearWardrobeItemSearch,
    ToggleWardrobeTargetNpc,
    RemoveActiveWardrobeSlot,
    EquipWardrobeCatalogItem(usize),
    CycleAnimCategory,
    ClearAnimSearch,
    ToggleAnimLooped,
    ToggleAnimUpperBody,
    ToggleAnimHoldLast,
    ToggleAnimTargetNpc,
    PlayCatalogAnim(usize),
    StopCatalogAnim(bool),
    SnapVehicleThumbnail,
    /// Photograph vehicles in the white studio: `true` = every vehicle, `false` = only those without a photo.
    StartPhotoStudio(bool),
    /// Opens a Wardrobe category (index into `WARDROBE_CATEGORIES`).
    OpenWardrobeCategory(usize),
    /// Takes off whatever is worn in the open Wardrobe category.
    RemoveWardrobeCategory,
    // Wave 4 (`v2.4.0`): Body/Nutrition/Profiles, Live Engine Stats Browser, Vehicle Tuning IDs, NPC Weapons
    ScanLiveStats,
    DumpLiveStatsTsv,
    CycleCalorieBalance,
    AdjustStrengthLevel,
    AdjustCardioLevel,
    AdjustFocusLevel,
    AdjustBodyHeightCm,
    CycleOfficialBodyShape,
    ApplyOfficialBodyShape,
    SyncBodyNutritionNow,
    AdjustRelationshipTier,
    AdjustRelationshipScore,
    ApplyRelationshipProfile,
    AdjustCriminalTier,
    AdjustCriminalScore,
    ApplyCriminalProfile,
    CycleLiveStatFilter,
    ClearLiveStatSearch,
    CycleLiveStatStep,
    EditLiveStat(usize),
    AdjustVehBf1Slot,
    ToggleVehBf1Selected,
    AdjustVehBf2Slot,
    ToggleVehBf2Selected,
    AdjustVehWheelTypeId,
    AdjustVehPaintId(u8),
    CycleVehSmokePreset,
    CycleNpcWeaponRadius,
    AssignSelectedWeaponNearestNpc,
    AssignSelectedWeaponNearbyNpcs,
    DisarmNearestNpc,
    DisarmNearbyNpcs,
    // Wave 5 (`v2.5.0`): Non-Blocking Async Mission Launcher & RAM-Safe Chaos Randomizer
    CycleMissionChapter,
    ClearMissionSearch,
    LaunchCatalogMission(usize),
    LaunchNextShuffledMission,
    AbortActiveMission,
    RefreshMissionStatus,
    DumpScriptStoreDiag,
    ToggleChaosMaster,
    ToggleChaosStreetVehs,
    CycleChaosStreetInterval,
    TriggerChaosStreetVehNow,
    ToggleChaosNpcWeapons,
    TriggerChaosNpcWeaponsNow,
    ToggleChaosPoliceVehs,
    TriggerChaosPoliceSwapNow,
    ToggleChaosAutoMission,
    ClearChaosVehiclesAndReset,
    // Schema v13: Skin Changer, Body Fat/Muscle, LOD Scale, Disable NPCs/Traffic
    BecomePlayerSkin(usize),
    RestoreOriginalSkin,
    CycleSkinFilter,
    ClearSkinSearch,
    AdjustBodyFat,
    AdjustBodyMuscle,
    AdjustBodyPhysiqueScale,
    ToggleLockPhysique,
    ApplyPhysiqueQuickPreset(u8),
    CycleNativeBodyPreset,
    ApplyNativeBodyPreset,
    ResetBodyPhysique,
    ToggleDisableAllNpcs,
    ToggleDisableAllTraffic,
    AdjustLodScale,
    AdjustWeatherIntensity,
    ToggleNativeNightVision,
    ToggleNativeThermalVision,
    LaunchFireworkShow,
    AdjustCameraFov,
    ResetCameraFov,
    SpoonerCycleAttachBone,
    SpoonerAdjustSelectedAlpha,
    SpoonerAdjustSelectedScale,
    SpoonerToggleSelectedCollision,
    SpoonerDropPortal(u8),
    SpoonerCycleTaskSeq,
    // Settings
    ApplyTheme(usize),
    ApplyCustomTheme(usize),
    AdjustColourR(ColourTarget),
    AdjustColourG(ColourTarget),
    AdjustColourB(ColourTarget),
    AdjustColourA(ColourTarget),
    ApplyPresetColour(ColourTarget, usize),
    ToggleRainbow,
    SetFont(FontTarget, MenuFont),
    AdjustMenuPosX,
    AdjustMenuPosY,
    ResetMenuPos,
    ToggleModernUi,
    ToggleGradients,
    ToggleTitleboxGlobe,
    ToggleThinLine,
    ToggleCentreTitle,
    ToggleCentreOptions,
    ToggleCentreBreaks,
    ToggleMouseSupport,
    ToggleCategoryBanners,
    ToggleShowPreviews,
    ToggleQuickHotkeys,
    CycleOpenKey,
    ToggleSyncConfig,
    ToggleProxyLog,
    ToggleDiscordRpc,
    SaveConfigNow,
    ResetMenuSettings,
    // Wave 6 (`v2.6.0`): Clone Key Bypass, Granular Body Morphs, Tattoo Studio, Pause Mission Controls, Exact RelTempMgr
    ToggleDisableCloneKey,
    BypassCurrentOrNearestVehCloneKey,
    GrantPedKeyCloner,
    CycleBodyMorphRegion,
    AdjustBodyMorph(usize),
    ToggleBodyMorphOverdrive,
    ToggleBodyMorphTargetNpc,
    ResetAllBodyMorphs,
    CycleTattooZone,
    ClearTattooSearch,
    ToggleTattooTargetNpc,
    ApplyCatalogTattoo(usize),
    RemoveAllTattoos,
    RemoveCurrentZoneTattoos,
    DispatchPauseMissionAction(u8),
    ToggleRelationshipLock,
    CycleTemperamentTarget,
    ToggleTemperamentLock,
    RefreshWave6Status,
    ToggleStartupToast,
    FixWorldPrompts,
    ReloadPlugins,
    UnloadAllPlugins,
    PluginInvokeItem(u32),
    // Wave 8 (`v2.8.0`): Controller Glyphs, Startup Presets, Tracker Removal, Inventory Items,
    // Gender/Grooming Wardrobe Filters + Multi-Accessory Stacking, and Live 3D Ghost Vehicle Preview
    CycleControllerGlyphs,
    SaveStartupPreset,
    LoadStartupPreset,
    ToggleStartupPresetAutoApply,
    ClearStartupPreset,
    ToggleDisableVehTracker,
    DisableCurrentVehTracker,
    CycleInventoryCategory,
    ClearInventorySearch,
    CycleInventoryQuantity,
    GiveCatalogInventoryItem(usize),
    GiveInventoryBuffsPack,
    GiveInventoryToolsKit,
    GiveInventoryCurrentCategory,
    CycleWardrobeGenderFilter,
    CycleOutfitGenderFilter,
    ToggleWardrobeGroomingOnly,
    ToggleWardrobeStackMode,
    ToggleVehGhostPreview,
    // Wave 9 (`v2.9.0`): Full Outfit/Vehicle Garage Delete, Teleport Bookmarks & World Atlas,
    // Cinema FreeCam Roll, Keyframe Dolly Cam & Wave Survival Arena
    ToggleSavedOutfitDeleteMode,
    DeleteSavedOutfit(usize),
    ToggleSavedVehicleDeleteMode,
    DeleteSavedVehicle(usize),
    ToggleBookmarkDeleteMode,
    TeleportToBookmark(usize),
    DeleteTeleportBookmark(usize),
    CycleAtlasCategory,
    TeleportToAtlasLocation(usize),
    AdjustCamRollDeg,
    ResetCamRollDeg,
    DollyAddKeyframe,
    ToggleDollyPlay,
    ToggleDollyLoop,
    AdjustDollySegSecs,
    DollyClearKeyframes,
    StartWaveSurvival,
    AdvanceWaveSurvival,
    StopWaveSurvival,
    // Wave 9 Phase 2 (`v2.9.0`): World TimeScale, Dynamic LSC Vehicle Mods, WorldProbe Fun Guns,
    // CWeaponInfo Rapid Fire, MetaPed HairColor/Texture Variants, and W10 Bonus Native Attach/Detach
    AdjustWorldTimeScale,
    ApplyWorldTimeScalePreset(u16),
    ScanVehicleLscMods,
    MaxOutVehicleLscMods,
    CycleVehicleLscCatItem(usize),
    ApplyWindowTintPreset(u8),
    WashVehicleNative,
    ToggleEngineRapidFire,
    AdjustEngineRapidFireMult,
    InstantRefillWeaponAmmo,
    ExtinguishNearbyFire,
    StartWorldFireCrosshair,
    CycleLastWardrobeItemVariant,
    CycleEquippedOutfitTextures,
    RandomizeEquippedOutfitTextures,
    SpoonerNativeAttachPlayer,
    SpoonerNativeAttachVehicle,
    SpoonerNativeDetach,
    // Wave 10 (`v3.0.0`): Spooner Maps/Quick-Attach, Scripts Runner, i18n Language & TRUE Rainbomizer
    ToggleSpoonerMapDeleteMode,
    LoadSpoonerMap(usize),
    DeleteSpoonerMap(usize),
    SpoonerQuickAttachPreset(u8),
    SpoonerDetachAll,
    RunScript(usize),
    StopAllScripts,
    ReloadScripts,
    CycleMenuLanguage,
    ReloadLanguages,
    ToggleRainboTraffic,
    ToggleRainboTrafficAll,
    ToggleRainboPeds,
    ToggleRainboPedsAnimals,
    ToggleRainboTrafficColors,
    StopAllRainbomizer,
    // Wave 10 Community Upgrades: Keep Weapons on Swap, TRUE Rainbomizer v2 & P2P Co-Op
    ToggleKeepWeaponsOnSwap,
    ToggleRainboInPlace,
    RainboSwapStreetNow,
    CoopHostLobby,
    CoopLeaveLobby,
    CoopJoinSavedServer,
    CoopStartLocalServer,
    CoopToggleTunnel,
    CoopCopyAddress,
    CoopToggleEmptyWorld,
    CoopToggleSyncWorld,
    CoopToggleNametags,
    CoopTogglePlayerBlips,
    CoopToggleSyncRadio,
    CoopToggleServerHud,
    CoopToggleShareTraffic,
    CoopToggleTrafficDebug,
    CoopToggleTrafficDebugMarkers,
    CoopTeleportToPeer,
    CoopToggleLoopbackPeer,
    // Wave 10 Community Part 2 (Schema v23 verified RE features)
    TriggerTransformedMeleeAttack,
    ToggleNpcAnimalAttackHotkey,
    PedVocalizeNow,
    CycleVocalizeStyle,
    AdjustVocalizePainType,
    AdjustGymFatLevel,
    MaxAllGymStats,
    EquipFunctionalBag(u8),
    RemoveFunctionalBag,
    ToggleRevealFullMap,
    ResetMapFogOfWar,
    CycleMovementClipSet,
    // v3.1.0 Community Part 3: Animal Jump, FreeCam Mouse-Look & Character Appearance Swap
    ToggleAnimalJump,
    TriggerAnimalJump,
    ToggleFreeCamMouseLook,
    AdjustFreeCamMouseSens,
    ToggleWearAppearanceMode,
    AdjustAppearanceVariant,
    RevertCharacterAppearance,
}

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub label: String,
    pub is_break: bool,
    pub right: ItemRight,
    pub description: String,
    pub is_live: bool,
    pub preview_colour: Option<Rgba>,
    pub preview_spec: Option<PreviewSpec>,
    pub label_colour: Option<Rgba>,
    pub action: Action,
}

impl MenuItem {
    fn submenu(label: &str, sub: SubmenuId, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::SubmenuArrow,
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            label_colour: None,
            action: Action::OpenSub(sub),
        }
    }

    fn option(label: &str, action: Action, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::None,
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            label_colour: None,
            action,
        }
    }

    fn toggle(label: &str, on: bool, action: Action, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::ToggleGlobe(on),
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            label_colour: None,
            action,
        }
    }

    fn tick(label: &str, active: bool, action: Action, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::Tick(active),
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            label_colour: None,
            action,
        }
    }

    fn slider(label: &str, value: String, action: Action, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::Slider {
                text: value,
                adjustable: true,
            },
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            label_colour: None,
            action,
        }
    }

    fn tag(label: &str, tag: String, desc: &str, is_live: bool) -> Self {
        Self {
            label: label.to_owned(),
            is_break: false,
            right: ItemRight::Tag(tag),
            description: desc.to_owned(),
            is_live,
            preview_colour: None,
            preview_spec: None,
            label_colour: None,
            action: Action::None,
        }
    }

    fn sep(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            is_break: true,
            right: ItemRight::None,
            description: String::new(),
            is_live: false,
            preview_colour: None,
            preview_spec: None,
            label_colour: None,
            action: Action::None,
        }
    }

    fn with_action(mut self, action: Action) -> Self {
        self.action = action;
        self
    }

    fn with_preview(mut self, c: Rgba) -> Self {
        self.preview_colour = Some(c);
        self
    }

    fn with_preview_spec(mut self, spec: PreviewSpec) -> Self {
        self.preview_spec = Some(spec);
        self
    }

    fn with_label_colour(mut self, c: Rgba) -> Self {
        self.label_colour = Some(c);
        self
    }
}

/// Bottom-left Sandbox feed notification toast (`Game::Print::PrintBottomLeft`).
#[derive(Clone, Debug)]
pub struct FeedToast {
    pub sender: String,
    pub subtitle: String,
    pub body: String,
    pub created_at: Instant,
    pub duration: Duration,
}

impl FeedToast {
    pub fn alpha(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.created_at).as_secs_f32();
        let total = self.duration.as_secs_f32();
        if elapsed >= total {
            return 0.0;
        }
        let fade_in = (0.85 + elapsed / 0.08).min(1.0);
        let fade_out = ((total - elapsed) / 0.45).min(1.0);
        fade_in.min(fade_out).clamp(0.0, 1.0)
    }
}

pub const VISION_PRESETS: &[(&str, &str)] = &[
    ("None (Stock)", "No GPU Post-FX filter (0.00 ms bypass)"),
    ("Night Vision (NVG)", "HLSL green phosphor gain + grain + scanlines + binocular vignette"),
    ("FLIR Thermal Vision", "HLSL Ironbow luminance-to-heat palette + thermal grid"),
    ("Vice 80s Neon", "HLSL electric cyan shadows & hot Vice pink highlights"),
    ("Metro Golden Hour", "HLSL warm coastal sunset amber highlights & teal shadows"),
    ("Miami Noir (B&W)", "HLSL crisp silver-halide high-contrast monochrome + vignette"),
    ("Cyberpunk Magenta", "HLSL electric violet-magenta mids & cyan speculars"),
    ("EMP Darken", "HLSL nocturnal blackout atmospheric grade"),
    ("Drunk Warp", "HLSL sinusoidal wave distortion + RGB chromatic aberration"),
];

pub const CROSSHAIR_STYLES: &[&str] = &["Off", "Classic Dot", "Tactical Cross", "Vice Neon Ring"];
pub const FPS_CAPS: &[(u32, &str)] = &[
    (0, "Uncapped"),
    (30, "30 FPS (Console)"),
    (45, "45 FPS"),
    (60, "60 FPS"),
    (90, "90 FPS"),
    (120, "120 FPS"),
];

pub const FUN_GUN_MODES: &[&str] = &[
    "Off",
    "Teleport Gun (Aim Ray)",
    "Explosive Impact Gun",
    "Delete Gun (Aim Ray)",
    "Vehicle Launcher Gun",
    "Gravity / Magnet Gun",
    "Airstrike Barrage Gun",
    "Slingshot / Launch Gun",
    "Bodyguard Spawner Gun",
    "Attacker Spawner Gun",
    "Flame Stream Gun",
    "Grapple Hook Gun",
    "Freeze Entity Gun",
    "Vehicle Hijack Gun",
    "Soul-Switch Gun",
    "Revive / Heal Gun",
    "Rope / Tow Tether Gun",
    "Paintball Recolor Gun",
    "World Fire Impact Gun",
    "Lightning Strike Gun",
    "Water Hydrant Blast Gun",
    "Firework Bullet Gun",
];

pub const EXPLOSION_TAGS: &[(i32, &str)] = &[
    (4, "Hi-Octane (4)"),
    (0, "Grenade (0)"),
    (1, "Sticky Bomb (1)"),
    (2, "Molotov (2)"),
    (9, "Dir Flame (9)"),
    (10, "Water Hydrant (10)"),
    (13, "Smoke Grenade (13)"),
    (14, "BZ Gas (14)"),
    (16, "Extinguisher (16)"),
    (20, "Bird Crap (20)"),
    (21, "Firework (21)"),
    (22, "Torpedo (22)"),
    (25, "Dynamite (25)"),
    (32, "Phosphorous (32)"),
    (33, "Lightning Strike (33)"),
    (39, "Tanker Blast (39)"),
];

pub const SPOONER_ATTACH_BONES: &[&str] = &[
    "Root (Center)",
    "Ped Head",
    "Ped Right Hand",
    "Ped Left Hand",
    "Ped Spine / Back",
    "Vehicle Roof",
    "Vehicle Hood",
    "Vehicle Front Bumper",
    "Vehicle Trunk",
];

pub const SPOONER_TASK_SEQS: &[&str] = &[
    "Off",
    "Patrol & Scenario Loop",
    "Guard & Defend Loop",
    "Drive & Cruise Loop",
    "Scenario & HandsUp Loop",
];

pub const VEH_GRAVITY_PRESETS: &[(f32, &str)] = &[
    (0.0, "Zero-G (0.0)"),
    (2.45, "Moon (2.45)"),
    (5.0, "Low (5.0)"),
    (9.8, "Earth (9.8)"),
    (18.0, "Heavy (18.0)"),
    (29.4, "Super-Glue (29.4)"),
];

pub const AUTOPILOT_STYLES: &[&str] = &[
    "Normal Cruise",
    "Careful Obey",
    "Rush / Avoid",
    "Ignore Lights",
];

pub const SPOONER_ATTACH_TARGETS: &[&str] = &[
    "Detached (Free)",
    "Player Ped",
    "Current Vehicle",
    "Prev Spooner Ent",
];

pub const PED_SPAWN_ROLES: &[&str] = &[
    "Neutral NPC",
    "Armed Defender",
    "Armed Attacker",
];

pub const MOVEMENT_STYLE_LABELS: &[&str] = &[
    "Default",
    "Style 1 (Stairs / Step)",
    "Style 2",
    "Style 3",
    "Style 4",
    "Style 5",
    "Style 6",
    "Style 7",
    "Style 8",
];

pub const VOCALIZE_STYLE_LABELS: &[&str] = &[
    "Pain / Grunt (0..13)",
    "Greet",
    "Friendly Greet",
    "Taunt / Threaten",
    "Curse",
    "Cheer / Agree",
    "Thanks",
    "Shocked",
    "Insult",
    "Bye",
    "Animal Vocal (Auto)",
];

pub const PED_CATEGORY_FILTERS: &[&str] = &[
    "All",
    "Named Only",
    "Story / Players",
    "NPCs",
    "Animals",
];

pub const METRO_LOCATIONS: &[(&str, [f32; 3])] = &[
    ("Coastal Harbor Pier", [-2432.8, -5869.0, 4.6]),
    ("Oceanfront Boardwalk", [1420.0, -1840.0, 12.0]),
    ("Downtown Financial Plaza", [620.0, -1120.0, 28.0]),
    ("South Bay Marina", [1640.0, -2450.0, 8.0]),
    ("Metro International Runway", [-480.0, -2950.0, 14.0]),
    ("East Coast Causeway", [1150.0, -680.0, 16.0]),
    ("Northern Bay Overpass", [210.0, 1240.0, 32.0]),
    ("Palm Strip Boulevard", [1520.0, -1420.0, 10.0]),
    ("Harbor Container Terminal", [-920.0, -2640.0, 11.0]),
    ("Westside Industrial Yard", [-1680.0, -1140.0, 18.0]),
    ("Wetlands Airboat Dock", [-2150.0, 420.0, 5.5]),
    ("Cypress Marsh Overlook", [-2840.0, 1180.0, 7.0]),
    ("Central Agricultural Basin", [-850.0, 2450.0, 22.0]),
    ("North Ridge National Park", [420.0, 4120.0, 145.0]),
    ("Alpine Summit Lookout", [780.0, 4680.0, 290.0]),
    ("Pine Valley Airstrip", [-340.0, 3220.0, 48.0]),
    ("Coral Archipelago Bridge", [-1890.0, -4920.0, 14.0]),
    ("Southern Lighthouse Point", [-3120.0, -6410.0, 12.0]),
    ("Lagoon Boat Launch", [-1420.0, -4180.0, 5.0]),
    ("Metro Racing Speedway", [940.0, 1820.0, 26.0]),
    ("Sunset Beach Promenade", [1710.0, -1980.0, 8.5]),
    ("Midtown Neon District", [880.0, -1350.0, 19.0]),
    ("Riverfront Amphitheater", [310.0, -780.0, 15.0]),
    ("Eastside Cargo Docks", [1280.0, -2810.0, 9.0]),
    ("Regional Correctional Facility", [-1480.0, 1960.0, 24.0]),
    ("Coastal Golf and Country Club", [1190.0, -150.0, 18.0]),
    ("High-Altitude Launch (500m)", [1420.0, -1840.0, 500.0]),
    ("Stratosphere Skydive (1200m)", [620.0, -1120.0, 1200.0]),
    ("Island Chain Skydive (800m)", [-2432.8, -5869.0, 800.0]),
    ("Mountain Peak Jump (900m)", [780.0, 4680.0, 900.0]),
    ("Open Ocean Offshore", [2650.0, -2200.0, 15.0]),
    ("Beachside Club Strip", [1585.0, -1690.0, 10.0]),
    ("Downtown Nightclub Plaza", [740.0, -980.0, 22.0]),
    ("Midtown Neon Club Lounge", [920.0, -1420.0, 18.0]),
    ("Harbor District Nightclub", [-1180.0, -2420.0, 12.0]),
];

pub const VEHICLE_CATEGORIES: &[&str] = &[
    "All Vehicles",
    "Built-In Cheats",
    "Cars",
    "Bikes & Cycles",
    "Boats & Watercraft",
    "Helicopters & Blimps",
    "Planes",
    "Trains",
    "Special Vehicles",
];

pub const SPOONER_PROPS: &[&str] = &[
    "Stunt Ramp (Large)",
    "Vice Neon Palm Tree",
    "Beach Parasol & Chair",
    "Concrete Road Barrier",
    "Floodlight Rig",
    "Shipping Container (Blue)",
];

#[derive(Clone, Debug)]
pub struct SavedCoord {
    pub name: String,
    pub coords: [f32; 3],
}

/// Complete GotTwoApples menu runtime state.
pub struct MenyooState {
    pub stuff_dir: PathBuf,
    pub cfg: MenyooConfig,
    pub is_open: bool,
    pub first_open_done: bool,
    /// The photo studio was running at the last tick (to report when it finishes).
    pub photo_studio_was_running: bool,
    pub current_sub: SubmenuId,
    /// Last open submenu (`Menu::LOOCsub` in MenyooSP!).
    pub looc_sub: SubmenuId,
    pub current_op: usize,
    pub stack: Vec<(SubmenuId, usize)>,
    pub using_controller: bool,

    /// Rainbow fader phase (0..360 deg).
    pub rainbow_hue: f32,
    pub last_rainbow_tick: Instant,
    /// Throttled glare animation (`<= 6 Hz`) and HUD widget (`4..8 Hz`) redraw timers.
    pub last_glare_tick: Instant,
    pub last_hud_tick: Instant,
    /// Animated header glare sweep phase (seconds).
    pub start_time: Instant,
    /// Bottom-left Sandbox feed notifications (up to 3 stacked).
    pub toasts: Vec<FeedToast>,
    /// Dirty flag for zero-waste GPU texture uploads.
    pub dirty: bool,
    pub last_auto_save: Instant,


    // Classic GotTwoApples trainer toggles (persisted & bridge-ready for Engine scrNative)
    pub player_invincible: bool,
    pub player_invisible: bool,
    pub player_no_ragdoll: bool,
    pub player_seatbelt: bool,
    pub player_super_run: bool,
    pub player_super_jump: bool,
    pub player_never_wanted: bool,
    pub player_wanted_level: i32,
    pub player_auto_clean: bool,
    pub player_ignored: bool,
    pub player_inf_stamina: bool,
    pub player_inf_cores_special: bool,
    pub player_no_witnesses: bool,
    pub player_one_shot_npcs: bool,
    pub player_never_drown: bool,
    pub player_bulletproof_in_veh: bool,
    pub player_no_melee_ko: bool,
    pub player_keep_props: bool,
    pub player_leave_engine_on: bool,
    pub player_no_auto_holster: bool,
    pub player_stealth_stance: bool,
    pub player_zero_g_ragdoll: bool,
    /// Bitmask of individually toggled `eDamageProofFlags` (0=Bullet, 1=Fire, 2=Collision, 3=Melee, 6=Explosion, 11=Projectile).
    pub player_proofs_mask: u32,
    pub wardrobe_seed: u32,
    pub bodyguard_follow: bool,
    pub ped_spawn_role: u8,
    pub ped_spawn_invincible: bool,
    pub ped_weapon_idx: usize,
    pub ped_riot_mode: bool,
    pub player_drunk_mode: bool,
    pub player_super_swim: bool,
    pub freecam_enabled: bool,
    pub player_noclip: bool,
    pub noclip_speed: f32,

    pub veh_invincible: bool,
    pub veh_invisible: bool,
    pub veh_frozen: bool,
    pub veh_auto_repair: bool,
    pub veh_rainbow: bool,
    pub veh_rainbow_neon: bool,
    pub veh_auto_flip: bool,
    pub veh_bulletproof_tires: bool,
    pub veh_drift_mode: bool,
    pub veh_grip_mult: f32,
    pub veh_drive_on_water: bool,
    pub water_plane_z: f32,
    pub veh_super_downforce: bool,
    pub veh_ramp_plow: bool,
    pub autopilot_speed: f32,
    pub autopilot_style: u32,
    pub veh_gloss: f32,
    pub veh_livery: u8,
    pub veh_fuel_rate: f32,
    pub veh_horn_boost: bool,
    pub veh_fly: bool,
    pub veh_weapons: bool,
    pub veh_power_mult: f32,
    pub veh_inf_fuel: bool,
    pub veh_headlights: bool,
    pub veh_high_beams: bool,
    pub veh_aux_lights: bool,
    pub veh_siren: bool,
    pub veh_light_mult: f32,
    pub veh_light_mode: u32,
    pub veh_mod_bits_mask: u64,
    pub veh_smoke_rgb: [u8; 3],
    pub veh_car_jump: bool,
    pub veh_super_brake: bool,
    pub veh_sticky_tires: bool,
    pub veh_custom_rgb: [u8; 3],
    pub veh_sec_rgb: [u8; 3],
    pub veh_neon_enabled: bool,
    pub veh_neon_rgb: [u8; 3],
    pub veh_dirt_level: f32,
    pub veh_mod_kit: u32,
    pub veh_category_idx: usize,
    pub live_vehicles: Vec<CheatVehicleEntry>,
    pub live_vehicles_scanned: bool,
    pub live_vehicles_named: bool,
    pub live_props: Vec<PropCatalogEntry>,
    pub live_props_scanned: bool,
    pub live_peds: Vec<PedCatalogEntry>,
    pub live_peds_scanned: bool,
    pub live_weapons: Vec<WeaponCatalogEntry>,
    pub live_weapons_scanned: bool,
    pub live_weapons_named: bool,
    pub live_weathers: Vec<WeatherCatalogEntry>,
    pub live_weathers_scanned: bool,

    pub wep_category_idx: usize,
    pub fun_gun_mode: usize,
    pub wep_inf_ammo: bool,
    pub wep_no_reload: bool,
    pub wep_explosive: bool,
    pub wep_fire: bool,
    pub wep_explosive_melee: bool,
    pub wep_one_hit: bool,
    pub wep_damage_mult: f32,
    pub wep_no_degradation: bool,
    pub wep_fast_reload: bool,
    pub wep_aimbot: bool,
    pub wep_flashlight: bool,

    pub world_gravity: f32,
    pub moon_gravity: bool,

    pub time_hour: i32,
    pub time_minute: i32,
    pub time_paused: bool,
    pub time_sync_system: bool,
    pub clock_speed_idx: usize,
    pub last_clock_sync: Instant,

    pub custom_coords: [f32; 3],
    pub favourite_coords: Vec<SavedCoord>,

    pub spooner_mode: bool,
    pub spooner_dynamic: bool,
    pub spooner_invincible: bool,
    pub spooner_box: bool,

    pub decrease_peds: bool,
    pub decrease_vehs: bool,
    pub ped_density: f32,
    pub veh_density: f32,
    pub jump_around: bool,
    pub meteor_shower: bool,
    pub black_hole_mode: bool,
    pub anti_grav_traffic: bool,
    pub rainbow_traffic: bool,


    // Cleanroom hot-reloadable RVA table, live world telemetry & memory scanner
    pub rvas: RvaTable,
    pub world: WorldTelemetry,
    pub prev_world_xyz: Option<([f32; 3], Instant)>,
    pub scanner: MemScanner,
    pub engine_weather_id: i32,
    pub engine_weather_locked: bool,
    pub last_world_poll: Instant,

    // Search, custom themes, saved vehicles/scenes & in-menu keyboard text prompt
    pub vehicle_search: String,
    pub weapon_search: String,
    pub prop_search: String,
    pub ped_search: String,
    pub custom_themes: Vec<String>,
    pub saved_vehicles: Vec<String>,
    pub spooner_scenes: Vec<String>,
    pub saved_outfits: Vec<String>,
    pub text_prompt: Option<TextPrompt>,


    // Schema v11.0 Complete Master Edition state
    pub player_cctv_shield: bool,
    pub player_no_open_carry_panic: bool,
    pub player_breathe_fire: bool,
    pub player_ghost_rider: bool,
    pub player_forcefield: bool,
    pub player_scale: f32,
    pub player_alpha: u8,
    pub player_parachute_glide: bool,
    pub player_scuba_dive: bool,
    pub player_eagle_eye: bool,
    pub player_hand_flame_ptfx: bool,
    pub veh_neon_channels: [bool; 4],
    pub veh_extras_mask: u32,
    pub veh_gravity_idx: usize,
    pub veh_max_speed: f32,
    pub veh_slam_z: f32,
    pub veh_slipstream: bool,
    pub veh_wheel_fire_ptfx: bool,
    pub veh_locked: bool,
    pub veh_engine_on: bool,
    pub veh_alarm_on: bool,
    pub veh_radio_muted: bool,
    pub veh_tint_param: f32,
    pub veh_alpha: u8,
    pub veh_plate_text: String,
    pub explosion_tag_idx: usize,
    pub wep_triggerbot: bool,
    pub wep_tranq_rounds: bool,
    pub wep_soot: f32,
    pub wep_dirt: f32,
    pub wep_rust: f32,
    pub live_attachments: Vec<WeaponAttachmentEntry>,
    pub live_attachments_scanned: bool,
    pub last_equipped_att_hash: u32,
    pub live_outfits: Vec<OutfitCatalogEntry>,
    pub live_outfits_scanned: bool,
    pub active_outfit_idx: usize,
    pub weather_intensity: f32,
    pub native_nightvision: bool,
    pub native_thermalvision: bool,
    pub cam_fov_deg: f32,
    pub spooner_sel_alpha: u8,
    pub spooner_sel_scale: f32,
    pub spooner_sel_collision: bool,
    pub spooner_task_seq_idx: usize,
    /// When `Some(slot)` (`0..=7`), the input thread captures the next pressed key to rebind FreeCam!
    pub pending_rebind: Option<u8>,
    pub first_person_mode: bool,
    pub fp_eye_z: f32,
    pub fp_fwd_off: f32,
    pub fp_fov_deg: f32,
    pub fp_hide_ped: bool,
    pub fp_veh_mode: u32,
    pub detached_cam_mode: bool,
    pub mayhem_traffic: bool,
    pub hulk_slam_loop: bool,
    pub red_hulk_mode: bool,
    pub super_punch_mode: bool,
    red_hulk_prev_skin_label: Option<String>,
    pub grapple_pull_mode: bool,
    pub freeze_world_photo: bool,
    // Schema v13 community features: Skin Changer, Body Fat/Muscle, LOD Scale, Disable NPCs/Traffic
    pub disable_all_npcs: bool,
    pub disable_all_traffic: bool,
    pub lod_scale: f32,
    pub body_fat: f32,
    pub body_muscle: f32,
    pub body_physique_scale: f32,
    pub lock_body_physique: bool,
    pub body_preset_idx: usize,
    pub skin_filter_idx: usize,
    pub skin_search: String,
    pub active_skin_label: String,
    pub seen_skin_swap_seq: u64,
    // Waypoint Manager & quick hotkeys
    pub auto_tp_waypoint: bool,
    pub waypoint_hotkey_f6: bool,
    pub seen_auto_wp_count: u64,
    // Wardrobe / World NPC continuous clothing strip
    pub strip_world_npcs: bool,
    // Wave 2: Water & Sea Level, Gravity Gun, Vehicle Launch Gun, Zombie Apocalypse Mode
    pub sea_level_offset: f32,
    pub water_sea_state_idx: usize,
    pub gravity_gun_mode: bool,
    pub gravity_gun_dist: f32,
    pub gravity_gun_force: f32,
    pub gravity_gun_include_props: bool,
    pub car_launch_gun_mode: bool,
    pub car_launch_speed: f32,
    pub car_launch_random: bool,
    pub zombie_apocalypse_mode: bool,
    // Wave 3: Play As Animals, Permanent Skin Override, Cross-Ped Wardrobe Parts, Animation Player
    pub animal_search: String,
    pub filtered_animal_indices: Vec<usize>,
    pub bird_flight_boost: bool,
    pub permanent_skin_enabled: bool,
    pub permanent_skin_hash64: u64,
    pub part_clipboard: Vec<trainer::SavedMetaPedPart>,
    pub part_clipboard_mp_type: u8,
    pub part_click_remove_mode: bool,
    pub wardrobe_inspect_nearest_npc: bool,
    pub saved_part_presets: Vec<trainer::SavedWardrobePartPreset>,
    pub wardrobe_items_catalog: Vec<crate::names::WardrobeItemEntry>,
    pub wardrobe_item_slot_idx: usize,
    pub wardrobe_item_search: String,
    /// The open Wardrobe category and its items (indices into `wardrobe_items_catalog`).
    pub wardrobe_cat: usize,
    pub wardrobe_cat_items: Vec<usize>,
    /// Item count per Wardrobe category for the current character (refreshed on opening it).
    pub wardrobe_cat_counts: Vec<usize>,
    /// Item under the cursor in a Wardrobe category and since when (tried on after a short pause).
    pub wardrobe_hover: Option<(usize, Instant)>,
    /// Row last tried on by hovering (so it isn't sent again); `WARDROBE_NONE_ROW` = "None".
    pub wardrobe_tried: Option<usize>,
    /// What A picked in the open category (`None` = nothing picked: leaving restores the old clothes).
    pub wardrobe_choice: Option<hook::WardrobeEnd>,
    /// A Wardrobe category is open and must be finished when it's left.
    pub wardrobe_session: bool,
    pub wardrobe_target_npc: bool,
    pub filtered_wardrobe_item_indices: Vec<usize>,
    pub anim_catalog: Vec<crate::names::AnimCatalogEntry>,
    pub anim_categories: Vec<String>,
    pub anim_category_idx: usize,
    pub anim_search: String,
    pub anim_looped: bool,
    pub anim_upper_body: bool,
    pub anim_hold_last: bool,
    pub anim_target_npc: bool,
    pub filtered_anim_indices: Vec<usize>,
    // Wave 4: Body & Nutrition / Workout / Profiles / Live Engine Stats / Vehicle Tuning IDs / NPC Weapons
    pub calorie_balance_mode: i32,
    pub strength_level: i32,
    pub cardio_level: i32,
    pub focus_level: i32,
    pub body_height_cm: u32,
    pub official_body_shape_idx: usize,
    pub relationship_tier: i32,
    pub relationship_score: i32,
    pub criminal_tier: i32,
    pub criminal_score: i32,
    pub live_stat_search: String,
    pub live_stat_filter_idx: usize,
    pub live_stat_step_idx: usize,
    pub veh_bf1_slot: u32,
    pub veh_bf1_mask: u32,
    pub veh_bf2_slot: u32,
    pub veh_bf2_mask: u32,
    pub veh_wheel_type_id: u32,
    pub veh_paint_ids: [u8; 4],
    pub veh_tint_id: u8,
    pub veh_smoke_preset_idx: usize,
    pub npc_weapon_radius_idx: usize,
    // Wave 5: Non-Blocking Async Mission Launcher & RAM-Safe Chaos Randomizer
    pub mission_catalog: Vec<crate::names::MissionCatalogEntry>,
    pub mission_id_hints: std::collections::HashMap<u32, String>,
    pub mission_chapters: Vec<String>,
    pub mission_chapter_idx: usize,
    pub mission_search: String,
    pub filtered_mission_indices: Vec<usize>,
    pub mission_shuffle_bag: trainer::MissionShuffleBag,
    pub last_mission_label: String,
    pub chaos_master: bool,
    pub chaos_street_vehs: bool,
    pub chaos_street_interval_idx: usize,
    pub chaos_npc_weapons: bool,
    pub chaos_police_vehs: bool,
    pub chaos_auto_mission: bool,
    // Wave 6 (`v2.6.0`): Clone Key Bypass, Granular Body Morphs, Tattoo Studio, Exact RelTempMgr
    pub disable_clone_key: bool,
    pub body_morph_catalog: Vec<crate::names::BodyMorphEntry>,
    pub body_morph_regions: Vec<String>,
    pub body_morph_region_idx: usize,
    pub body_morph_values: Vec<f32>,
    pub body_morph_overdrive: bool,
    pub body_morph_target_npc: bool,
    pub filtered_body_morph_indices: Vec<usize>,
    pub tattoo_catalog: Vec<crate::names::TattooEntry>,
    pub tattoo_zones: Vec<String>,
    pub tattoo_zone_idx: usize,
    pub tattoo_search: String,
    pub tattoo_target_npc: bool,
    pub filtered_tattoo_indices: Vec<usize>,
    pub rel_locked: bool,
    pub temp_target_idx: u8,
    pub temp_raw_score: f32,
    pub temp_locked: bool,
    // Cached search & category filter indices (rebuilt only on catalog scan or search/filter change!)
    pub outfit_search: String,
    pub ped_filter_idx: usize,
    pub filtered_skin_indices: Vec<usize>,
    pub filtered_ped_indices: Vec<usize>,
    pub filtered_veh_indices: Vec<usize>,
    pub filtered_wep_indices: Vec<usize>,
    pub filtered_outfit_indices: Vec<usize>,
    /// Last observed mouse canvas coordinates so stationary parked cursors never override D-Pad/arrows.
    pub last_mouse_pos: Option<(i32, i32)>,
    /// Ensures `startup_preset.ini` auto-applies at most once after live local player ped spawns.
    pub startup_preset_applied: bool,
    /// Wave 8D toggle state for disabling vehicle tracker / sell lock.
    pub disable_veh_tracker: bool,
    /// Wave 8E inventory consumables / drugs / buffs / tools catalog state.
    pub inventory_catalog: Vec<crate::names::InventoryItemEntry>,
    pub inventory_categories: Vec<String>,
    pub inventory_category_idx: usize,
    pub inventory_search: String,
    pub inventory_qty_idx: usize,
    pub filtered_inventory_indices: Vec<usize>,
    /// Wave 8F gender & grooming filter + multi-accessory stack mode state.
    /// `0 = Auto (Current Ped)`, `1 = Male`, `2 = Female`, `3 = Unisex`, `4 = All`.
    pub wardrobe_gender_filter_idx: usize,
    pub outfit_gender_filter_idx: usize,
    pub wardrobe_grooming_only: bool,
    pub wardrobe_stack_mode: bool,
    pub last_observed_metaped_type: u8,
    /// Wave 8G opt-in live 3D ghost vehicle preview (default OFF!).
    pub veh_ghost_preview: bool,
    pub last_ghost_preview_hash64: u64,
    /// Wave 9A/9D/9E state: Saved Outfit/Vehicle delete modes, Teleport Bookmarks + Atlas, Cinema Roll & Dolly Cam.
    pub saved_outfit_delete_mode: bool,
    pub saved_vehicle_delete_mode: bool,
    pub teleport_bookmarks: Vec<trainer::TeleportBookmark>,
    pub bookmark_delete_mode: bool,
    pub atlas_locations: Vec<crate::names::LocationEntry>,
    pub atlas_categories: Vec<String>,
    pub atlas_category_idx: usize,
    pub cam_roll_deg: f32,
    pub dolly_looped: bool,
    pub dolly_seg_secs: f32,
    // Wave 9 Phase 2 (`v2.9.0`) state: World TimeScale, Dynamic LSC Mods, Native Lights & Engine Rapid Fire
    pub world_time_scale: f32,
    pub lsc_cat_item_indices: Vec<usize>,
    pub wep_engine_rapid_fire: bool,
    pub wep_engine_rapid_fire_mult: f32,
    // Wave 10 (`v3.0.0`) state: Stunt Maps (Maps/*.json) & TRUE Rainbomizer toggles
    pub spooner_maps: Vec<String>,
    pub spooner_map_delete_mode: bool,
    pub rainbo_traffic_on: bool,
    pub rainbo_traffic_all: bool,
    pub rainbo_peds_on: bool,
    pub rainbo_peds_animals: bool,
    pub rainbo_traffic_colors: bool,
    pub rainbo_in_place_on: bool,
    // Wave 10 Community Part 2 (Schema v23) & v3.1.0 UI state
    pub gym_fat_level: i32,
    pub vocalize_style_idx: u8,
    pub vocalize_pain_type: u32,
    pub movement_clipset_style: u8,
    pub wear_appearance_mode: bool,
    pub appearance_variant_idx: u32,
    /// User-starred favorite items persisted in `GotTwoApples/favorites.json`.
    pub favorites: Vec<FavoriteEntry>,
    /// Show subtle top-left co-op server info HUD while connected (default on;
    /// proposed `[coop] server_hud = true` key once wired into `config.rs`).
    pub coop_server_hud: bool,
    /// Show live co-op traffic debug overlay (`[coop] traffic_debug = false`, hot-reloaded).
    pub coop_traffic_debug: bool,
    /// Show 3D world markers for listed-but-not-spawned traffic cars (`[coop] traffic_debug_markers = false`).
    pub coop_traffic_debug_markers: bool,
    /// Cached pause/loading suppression flag for the co-op server info HUD
    /// (polled at ~400 ms only while co-op is active).
    pub coop_hud_game_hidden: bool,
    pub last_coop_hud_check: Instant,
    /// Last 4 Hz dirty-trigger tick for the Traffic Debug Overlay.
    pub last_traffic_debug_poll: Instant,
}

impl MenyooState {
    pub fn new() -> Self {
        Self::new_in_dir(resolve_stuff_dir())
    }

    fn new_in_dir(stuff_dir: PathBuf) -> Self {
        let cfg = MenyooConfig::load(&stuff_dir);
        let rvas = RvaTable::load(&stuff_dir);
        let favourite_coords = trainer::load_favourites(&stuff_dir);
        let custom_themes = trainer::list_custom_themes(&stuff_dir);
        let saved_vehicles = trainer::list_saved_vehicles(&stuff_dir);
        let spooner_scenes = trainer::list_spooner_scenes(&stuff_dir);
        let spooner_maps = trainer::list_spooner_maps(&stuff_dir);
        let saved_outfits = trainer::list_saved_outfits(&stuff_dir);
        let teleport_bookmarks = trainer::load_teleport_bookmarks(&stuff_dir);


        let disable_all_npcs = cfg.disable_all_npcs;
        let disable_all_traffic = cfg.disable_all_traffic;
        let ped_density = if disable_all_npcs {
            0.0
        } else {
            cfg.ped_density.clamp(0.0, 3.0)
        };
        let veh_density = if disable_all_traffic {
            0.0
        } else {
            cfg.veh_density.clamp(0.0, 3.0)
        };
        let decrease_peds = disable_all_npcs || ped_density < 0.5;
        let decrease_vehs = disable_all_traffic || veh_density < 0.5;
        let gravity_gun_dist = cfg.gravity_gun_dist.clamp(4.0, 25.0);
        let gravity_gun_force = cfg.gravity_gun_force.clamp(25.0, 150.0);
        let gravity_gun_include_props = cfg.gravity_gun_include_props;
        let car_launch_speed = cfg.car_launch_speed.clamp(40.0, 150.0);
        let car_launch_random = cfg.car_launch_random;
        let permanent_skin_enabled = cfg.permanent_skin_enabled;
        let permanent_skin_hash64 = cfg.permanent_skin_hash64;
        let disable_clone_key = cfg.disable_clone_key;
        let saved_part_presets = trainer::load_saved_part_presets(&stuff_dir);
        let favorites = load_favorites(&stuff_dir);
        let wardrobe_items_catalog = crate::names::wardrobe_items();
        let anim_catalog = crate::names::animations();
        let mut anim_categories = vec!["All".to_string()];
        for a in &anim_catalog {
            if !a.category.is_empty() && !anim_categories.iter().any(|c| c == &a.category) {
                anim_categories.push(a.category.clone());
            }
        }
        let mission_catalog = crate::names::missions();
        let mission_id_hints = trainer::load_mission_id_hints(&stuff_dir);
        let mut mission_chapters = vec!["All".to_string()];
        for m in &mission_catalog {
            if !m.chapter.is_empty() && !mission_chapters.iter().any(|c| c == &m.chapter) {
                mission_chapters.push(m.chapter.clone());
            }
        }
        let shuffle_seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x5A17_2500_0000_0001u64, |d| (d.as_nanos() as u64) | 1);
        let init_coop_server_hud = cfg.coop_server_hud;
        let init_coop_traffic_debug = cfg.coop_traffic_debug;
        let init_coop_traffic_debug_markers = cfg.coop_traffic_debug_markers;

        let mut state = Self {
            stuff_dir,
            cfg,
            is_open: false,
            first_open_done: false,
            photo_studio_was_running: false,
            current_sub: SubmenuId::MainMenu,
            looc_sub: SubmenuId::MainMenu,
            current_op: 0,
            stack: Vec::new(),
            using_controller: false,
            rainbow_hue: 180.0,
            last_rainbow_tick: Instant::now(),
            last_glare_tick: Instant::now(),
            last_hud_tick: Instant::now(),
            start_time: Instant::now(),
            toasts: Vec::new(),
            dirty: true,
            last_auto_save: Instant::now(),
            player_invincible: false,
            player_invisible: false,
            player_no_ragdoll: false,
            player_seatbelt: false,
            player_super_run: false,
            player_super_jump: false,
            player_never_wanted: false,
            player_wanted_level: 0,
            player_auto_clean: false,
            player_ignored: false,
            player_inf_stamina: false,
            player_inf_cores_special: false,
            player_no_witnesses: false,
            player_one_shot_npcs: false,
            player_never_drown: false,
            player_bulletproof_in_veh: false,
            player_no_melee_ko: false,
            player_keep_props: false,
            player_leave_engine_on: false,
            player_no_auto_holster: false,
            player_stealth_stance: false,
            player_zero_g_ragdoll: false,
            player_proofs_mask: 0,
            wardrobe_seed: 0,
            bodyguard_follow: true,
            ped_spawn_role: 1,
            ped_spawn_invincible: true,
            ped_weapon_idx: 0,
            ped_riot_mode: false,
            player_drunk_mode: false,
            player_super_swim: false,
            freecam_enabled: false,
            player_noclip: false,
            noclip_speed: 1.0,
            veh_invincible: false,
            veh_invisible: false,
            veh_frozen: false,
            veh_auto_repair: false,
            veh_rainbow: false,
            veh_rainbow_neon: false,
            veh_auto_flip: false,
            veh_bulletproof_tires: false,
            veh_drift_mode: false,
            veh_grip_mult: 1.0,
            veh_drive_on_water: false,
            water_plane_z: 0.45,
            veh_super_downforce: false,
            veh_ramp_plow: false,
            autopilot_speed: 28.0,
            autopilot_style: 0,
            veh_gloss: 0.5,
            veh_livery: 0,
            veh_fuel_rate: 1.0,
            veh_horn_boost: false,
            veh_fly: false,
            veh_weapons: false,
            veh_power_mult: 1.0,
            veh_inf_fuel: false,
            veh_headlights: false,
            veh_high_beams: false,
            veh_aux_lights: false,
            veh_siren: false,
            veh_light_mult: 1.0,
            veh_light_mode: 0,
            veh_mod_bits_mask: 0,
            veh_smoke_rgb: [0, 255, 220],
            veh_car_jump: false,
            veh_super_brake: false,
            veh_sticky_tires: false,
            veh_custom_rgb: [0, 210, 255],
            veh_sec_rgb: [255, 68, 168],
            veh_neon_enabled: false,
            veh_neon_rgb: [0, 255, 220],
            veh_dirt_level: 0.0,
            veh_mod_kit: 0,
            veh_category_idx: 0,
            live_vehicles: Vec::new(),
            live_vehicles_scanned: false,
            live_vehicles_named: false,
            live_props: Vec::new(),
            live_props_scanned: false,
            live_peds: Vec::new(),
            live_peds_scanned: false,
            live_weapons: Vec::new(),
            live_weapons_scanned: false,
            live_weapons_named: false,
            live_weathers: Vec::new(),
            live_weathers_scanned: false,
            wep_category_idx: 0,
            fun_gun_mode: 0,
            wep_inf_ammo: false,
            wep_no_reload: false,
            wep_explosive: false,
            wep_fire: false,
            wep_explosive_melee: false,
            wep_one_hit: false,
            wep_damage_mult: 1.0,
            wep_no_degradation: false,
            wep_fast_reload: false,
            wep_aimbot: false,
            wep_flashlight: false,
            world_gravity: 1.0,
            moon_gravity: false,
            time_hour: 16,
            time_minute: 20,
            time_paused: false,
            time_sync_system: false,
            clock_speed_idx: 0,
            last_clock_sync: Instant::now() - Duration::from_secs(10),
            custom_coords: [-2353.66, -5527.43, 6.40],
            favourite_coords,
            spooner_mode: false,
            spooner_dynamic: true,
            spooner_invincible: true,
            spooner_box: true,
            decrease_peds,
            decrease_vehs,
            ped_density,
            veh_density,
            jump_around: false,
            meteor_shower: false,
            black_hole_mode: false,
            anti_grav_traffic: false,
            rainbow_traffic: false,
            rvas,
            world: WorldTelemetry::default(),
            prev_world_xyz: None,
            scanner: MemScanner::default(),
            engine_weather_id: 0,
            engine_weather_locked: false,
            last_world_poll: Instant::now() - Duration::from_secs(1),
            vehicle_search: String::new(),
            weapon_search: String::new(),
            prop_search: String::new(),
            ped_search: String::new(),
            custom_themes,
            saved_vehicles,
            spooner_scenes,
            saved_outfits,
            text_prompt: None,
            player_cctv_shield: false,
            player_no_open_carry_panic: false,
            player_breathe_fire: false,
            player_ghost_rider: false,
            player_forcefield: false,
            player_scale: 1.0,
            player_alpha: 255,
            player_parachute_glide: false,
            player_scuba_dive: false,
            player_eagle_eye: false,
            player_hand_flame_ptfx: false,
            veh_neon_channels: [false; 4],
            veh_extras_mask: 0,
            veh_gravity_idx: 3, // Earth 9.8
            veh_max_speed: 90.0,
            veh_slam_z: 0.0,
            veh_slipstream: false,
            veh_wheel_fire_ptfx: false,
            veh_locked: false,
            veh_engine_on: true,
            veh_alarm_on: true,
            veh_radio_muted: false,
            veh_tint_param: 0.0,
            veh_alpha: 255,
            veh_plate_text: "TIDE".into(),
            explosion_tag_idx: 0,
            wep_triggerbot: false,
            wep_tranq_rounds: false,
            wep_soot: 0.0,
            wep_dirt: 0.0,
            wep_rust: 0.0,
            live_attachments: Vec::new(),
            live_attachments_scanned: false,
            last_equipped_att_hash: 0,
            live_outfits: Vec::new(),
            live_outfits_scanned: false,
            active_outfit_idx: 0,
            weather_intensity: 0.5,
            native_nightvision: false,
            native_thermalvision: false,
            cam_fov_deg: 0.0,
            spooner_sel_alpha: 255,
            spooner_sel_scale: 1.0,
            spooner_sel_collision: true,
            spooner_task_seq_idx: 0,
            pending_rebind: None,
            first_person_mode: false,
            fp_eye_z: 0.66,
            fp_fwd_off: 0.14,
            fp_fov_deg: 82.0,
            fp_hide_ped: true,
            fp_veh_mode: 0,
            detached_cam_mode: false,
            mayhem_traffic: false,
            hulk_slam_loop: false,
            red_hulk_mode: false,
            super_punch_mode: false,
            red_hulk_prev_skin_label: None,
            grapple_pull_mode: false,
            freeze_world_photo: false,
            disable_all_npcs,
            disable_all_traffic,
            lod_scale: 1.0,
            body_fat: 0.0,
            body_muscle: 0.0,
            body_physique_scale: 1.0,
            lock_body_physique: false,
            body_preset_idx: 0,
            skin_filter_idx: 0,
            skin_search: String::new(),
            active_skin_label: "Original Story Character".into(),
            seen_skin_swap_seq: 0,
            auto_tp_waypoint: false,
            waypoint_hotkey_f6: true,
            seen_auto_wp_count: 0,
            strip_world_npcs: false,
            sea_level_offset: 0.0,
            water_sea_state_idx: 0,
            gravity_gun_mode: false,
            gravity_gun_dist,
            gravity_gun_force,
            gravity_gun_include_props,
            car_launch_gun_mode: false,
            car_launch_speed,
            car_launch_random,
            zombie_apocalypse_mode: false,
            animal_search: String::new(),
            filtered_animal_indices: Vec::new(),
            bird_flight_boost: false,
            permanent_skin_enabled,
            permanent_skin_hash64,
            part_clipboard: Vec::new(),
            part_clipboard_mp_type: 0,
            part_click_remove_mode: false,
            wardrobe_inspect_nearest_npc: false,
            saved_part_presets,
            wardrobe_items_catalog,
            wardrobe_item_slot_idx: 0,
            wardrobe_item_search: String::new(),
            wardrobe_cat: 0,
            wardrobe_cat_items: Vec::new(),
            wardrobe_cat_counts: Vec::new(),
            wardrobe_hover: None,
            wardrobe_tried: None,
            wardrobe_choice: None,
            wardrobe_session: false,
            wardrobe_target_npc: false,
            filtered_wardrobe_item_indices: Vec::new(),
            anim_catalog,
            anim_categories,
            anim_category_idx: 0,
            anim_search: String::new(),
            anim_looped: true,
            anim_upper_body: false,
            anim_hold_last: false,
            anim_target_npc: false,
            filtered_anim_indices: Vec::new(),
            calorie_balance_mode: 0,
            strength_level: 2,
            cardio_level: 2,
            focus_level: 2,
            body_height_cm: 180,
            official_body_shape_idx: 2,
            relationship_tier: 2,
            relationship_score: -1,
            criminal_tier: 3,
            criminal_score: 50,
            live_stat_search: String::new(),
            live_stat_filter_idx: 0,
            live_stat_step_idx: 0,
            veh_bf1_slot: 1,
            veh_bf1_mask: 0,
            veh_bf2_slot: 24,
            veh_bf2_mask: 0,
            veh_wheel_type_id: 0,
            veh_paint_ids: [0, 0, 0, 0],
            veh_tint_id: 0,
            veh_smoke_preset_idx: 0,
            npc_weapon_radius_idx: 2,
            mission_catalog,
            mission_id_hints,
            mission_chapters,
            mission_chapter_idx: 0,
            mission_search: String::new(),
            filtered_mission_indices: Vec::new(),
            mission_shuffle_bag: trainer::MissionShuffleBag::new(shuffle_seed),
            last_mission_label: String::new(),
            chaos_master: false,
            chaos_street_vehs: false,
            chaos_street_interval_idx: 1,
            chaos_npc_weapons: false,
            chaos_police_vehs: false,
            chaos_auto_mission: false,
            disable_clone_key,
            body_morph_catalog: Vec::new(),
            body_morph_regions: vec!["All".to_string()],
            body_morph_region_idx: 0,
            body_morph_values: Vec::new(),
            body_morph_overdrive: false,
            body_morph_target_npc: false,
            filtered_body_morph_indices: Vec::new(),
            tattoo_catalog: Vec::new(),
            tattoo_zones: vec!["All".to_string()],
            tattoo_zone_idx: 0,
            tattoo_search: String::new(),
            tattoo_target_npc: false,
            filtered_tattoo_indices: Vec::new(),
            rel_locked: false,
            temp_target_idx: 0,
            temp_raw_score: -25.0,
            temp_locked: false,
            outfit_search: String::new(),
            ped_filter_idx: 0,
            filtered_skin_indices: Vec::new(),
            filtered_ped_indices: Vec::new(),
            filtered_veh_indices: Vec::new(),
            filtered_wep_indices: Vec::new(),
            filtered_outfit_indices: Vec::new(),
            last_mouse_pos: None,
            startup_preset_applied: false,
            disable_veh_tracker: false,
            inventory_catalog: Vec::new(),
            inventory_categories: vec!["All".to_string()],
            inventory_category_idx: 0,
            inventory_search: String::new(),
            inventory_qty_idx: 0,
            filtered_inventory_indices: Vec::new(),
            wardrobe_gender_filter_idx: 0,
            outfit_gender_filter_idx: 0,
            wardrobe_grooming_only: false,
            wardrobe_stack_mode: true,
            last_observed_metaped_type: 0xFF,
            veh_ghost_preview: false,
            last_ghost_preview_hash64: 0,
            saved_outfit_delete_mode: false,
            saved_vehicle_delete_mode: false,
            teleport_bookmarks,
            bookmark_delete_mode: false,
            atlas_locations: Vec::new(),
            atlas_categories: vec!["All".to_string()],
            atlas_category_idx: 0,
            cam_roll_deg: 0.0,
            dolly_looped: true,
            dolly_seg_secs: 3.0,
            world_time_scale: 1.0,
            lsc_cat_item_indices: Vec::new(),
            wep_engine_rapid_fire: false,
            wep_engine_rapid_fire_mult: 4.0,
            spooner_maps,
            spooner_map_delete_mode: false,
            rainbo_traffic_on: false,
            rainbo_traffic_all: false,
            rainbo_peds_on: false,
            rainbo_peds_animals: false,
            rainbo_traffic_colors: false,
            rainbo_in_place_on: false,
            gym_fat_level: 3,
            vocalize_style_idx: 0,
            vocalize_pain_type: 0,
            movement_clipset_style: 0,
            wear_appearance_mode: false,
            appearance_variant_idx: 0,
            favorites,
            coop_server_hud: init_coop_server_hud,
            coop_traffic_debug: init_coop_traffic_debug,
            coop_traffic_debug_markers: init_coop_traffic_debug_markers,
            coop_hud_game_hidden: false,
            last_coop_hud_check: Instant::now() - Duration::from_secs(1),
            last_traffic_debug_poll: Instant::now() - Duration::from_secs(1),
        };
        hook::set_keep_weapons_on_swap(state.cfg.keep_weapons_on_model_change);
        crate::coop::set_traffic_settings(
            state.cfg.coop_share_traffic,
            state.cfg.coop_traffic_copy_pop,
            state.cfg.coop_traffic_skip_pop,
        );
        crate::coop::set_traffic_tuning(state.cfg.traffic_tuning());
        crate::coop::set_player_blips(state.cfg.coop_player_blips);
        crate::coop::set_sync_radio(state.cfg.coop_sync_radio);
        hook::set_npc_animal_attack_hotkey(state.cfg.npc_animal_attack_hotkey);
        hook::set_animal_jump(state.cfg.animal_jump);
        hook::set_super_run_mult(state.cfg.super_run_mult);
        hook::set_super_jump_mult(state.cfg.super_jump_mult);
        hook::set_freecam_mouse_look(state.cfg.freecam_mouse_look, state.cfg.freecam_mouse_sens);
        if state.cfg.reveal_full_map {
            let _ = hook::enqueue(MainThreadCmd::SetRevealFullMap(true));
        }
        hook::set_metaped_stack_mode(state.wardrobe_stack_mode);
        hook::set_initial_population(state.ped_density, state.veh_density);
        hook::set_gravity_gun_params(
            state.gravity_gun_dist,
            state.gravity_gun_force,
            state.gravity_gun_include_props,
        );
        hook::set_car_launch_params(state.car_launch_speed, state.car_launch_random, 0);
        state.rebuild_wardrobe_item_filter();
        state.rebuild_anim_filter();
        state.rebuild_mission_filter();
        state.refresh_wave6_catalogs();
        state.refresh_wave8_catalogs();
        hook::set_mission_id_hints(state.mission_id_hints.clone());
        state.sync_chaos_catalogs();
        if state.permanent_skin_enabled && state.permanent_skin_hash64 != 0 {
            let _ = hook::enqueue(MainThreadCmd::SetPermanentSkin {
                enabled: true,
                hash64: state.permanent_skin_hash64,
                cutscene_hook: true,
            });
        }
        if state.disable_clone_key {
            let _ = hook::enqueue(MainThreadCmd::SetDisableCloneKey(true));
        }
        state.sync_bridge();
        state.sync_hook_loops();
        crate::plugins::sync_rvas(&state.rvas);
        crate::discord::sync_config(&state.cfg);
        // Authentic Routine.cpp:94 compact Sandbox bottom-left load ticker (optional for zero frame-0 submits).
        if state.cfg.startup_toast {
            let key = state.cfg.open_key_short().to_owned();
            state.push_toast(
                "",
                "",
                &format!("GotTwoApples loaded. Press {key} or RB + D-Pad Left."),
                Duration::from_secs(7),
                false,
            );
        }
        state
    }

    pub fn sync_bridge(&self) {
        BRIDGE.menu_open.store(self.is_open, Ordering::Release);
        BRIDGE
            .open_vk
            .store(u32::from(self.cfg.open_key_vk), Ordering::Relaxed);
        BRIDGE.fc_fwd_vk.store(u32::from(self.cfg.freecam_fwd_vk), Ordering::Relaxed);
        BRIDGE.fc_back_vk.store(u32::from(self.cfg.freecam_back_vk), Ordering::Relaxed);
        BRIDGE.fc_left_vk.store(u32::from(self.cfg.freecam_left_vk), Ordering::Relaxed);
        BRIDGE.fc_right_vk.store(u32::from(self.cfg.freecam_right_vk), Ordering::Relaxed);
        BRIDGE.fc_up_vk.store(u32::from(self.cfg.freecam_up_vk), Ordering::Relaxed);
        BRIDGE.fc_down_vk.store(u32::from(self.cfg.freecam_down_vk), Ordering::Relaxed);
        BRIDGE.fc_turbo_vk.store(u32::from(self.cfg.freecam_turbo_vk), Ordering::Relaxed);
        BRIDGE.fc_toggle_vk.store(u32::from(self.cfg.freecam_toggle_vk), Ordering::Relaxed);
        BRIDGE.fc_grapple_vk.store(u32::from(self.cfg.freecam_grapple_vk), Ordering::Relaxed);
        BRIDGE.awaiting_rebind.store(self.pending_rebind.is_some(), Ordering::Relaxed);
        BRIDGE.text_prompt_active.store(self.text_prompt.is_some(), Ordering::Release);
        BRIDGE.proxy_log_enabled.store(self.cfg.proxy_log_enabled, Ordering::Relaxed);
        BRIDGE
            .display_telemetry
            .store(self.cfg.display_telemetry, Ordering::Relaxed);
        let cap = FPS_CAPS
            .get(self.cfg.fps_cap_idx)
            .map_or(0, |&(fps, _)| fps);
        BRIDGE.fps_cap.store(cap, Ordering::Relaxed);
        BRIDGE
            .vision_preset
            .store(self.cfg.vision_preset, Ordering::Relaxed);
        BRIDGE
            .vision_strength_bits
            .store(self.cfg.vision_strength.to_bits(), Ordering::Relaxed);
        BRIDGE
            .postfx_exposure_bits
            .store(self.cfg.vision_exposure.to_bits(), Ordering::Relaxed);
        BRIDGE
            .postfx_contrast_bits
            .store(self.cfg.vision_contrast.to_bits(), Ordering::Relaxed);
        BRIDGE
            .postfx_saturation_bits
            .store(self.cfg.vision_saturation.to_bits(), Ordering::Relaxed);
        BRIDGE
            .overlay_active
            .store(self.has_visible_hud(), Ordering::Release);
    }

    pub fn current_postfx(&self) -> PostFxParams {
        PostFxParams {
            mode: self.cfg.vision_preset as u32,
            strength: self.cfg.vision_strength,
            exposure: self.cfg.vision_exposure,
            contrast: self.cfg.vision_contrast,
            saturation: self.cfg.vision_saturation,
            time_sec: self.start_time.elapsed().as_secs_f32(),
            _pad0: 0.0,
            _pad1: 0.0,
        }
    }

    /// Hot-reloads `GotTwoApples.ini`, `rvas.json`, and `Favourites.ini`
    /// without restarting the game (`Ctrl+F7`).
    pub fn hot_reload_all(&mut self) {
        self.cfg = MenyooConfig::load(&self.stuff_dir);
        self.rvas = RvaTable::load(&self.stuff_dir);
        crate::coop::set_traffic_settings(self.cfg.coop_share_traffic, self.cfg.coop_traffic_copy_pop, self.cfg.coop_traffic_skip_pop);
        crate::coop::set_traffic_tuning(self.cfg.traffic_tuning());
        crate::coop::set_player_blips(self.cfg.coop_player_blips);
        crate::coop::set_sync_radio(self.cfg.coop_sync_radio);
        self.coop_server_hud = self.cfg.coop_server_hud;
        self.coop_traffic_debug = self.cfg.coop_traffic_debug;
        self.coop_traffic_debug_markers = self.cfg.coop_traffic_debug_markers;
        self.disable_all_npcs = self.cfg.disable_all_npcs;
        self.disable_all_traffic = self.cfg.disable_all_traffic;
        self.ped_density = if self.disable_all_npcs {
            0.0
        } else {
            self.cfg.ped_density.clamp(0.0, 3.0)
        };
        self.veh_density = if self.disable_all_traffic {
            0.0
        } else {
            self.cfg.veh_density.clamp(0.0, 3.0)
        };
        self.decrease_peds = self.disable_all_npcs || self.ped_density < 0.5;
        self.decrease_vehs = self.disable_all_traffic || self.veh_density < 0.5;
        hook::set_initial_population(self.ped_density, self.veh_density);
        self.gravity_gun_dist = self.cfg.gravity_gun_dist.clamp(4.0, 25.0);
        self.gravity_gun_force = self.cfg.gravity_gun_force.clamp(25.0, 150.0);
        self.gravity_gun_include_props = self.cfg.gravity_gun_include_props;
        self.car_launch_speed = self.cfg.car_launch_speed.clamp(40.0, 150.0);
        self.car_launch_random = self.cfg.car_launch_random;
        hook::set_gravity_gun_params(
            self.gravity_gun_dist,
            self.gravity_gun_force,
            self.gravity_gun_include_props,
        );
        hook::set_car_launch_params(self.car_launch_speed, self.car_launch_random, 0);
        self.permanent_skin_enabled = self.cfg.permanent_skin_enabled;
        self.permanent_skin_hash64 = self.cfg.permanent_skin_hash64;
        self.disable_clone_key = self.cfg.disable_clone_key;
        self.saved_part_presets = trainer::load_saved_part_presets(&self.stuff_dir);
        self.refresh_wave3_catalogs();
        self.refresh_wave5_catalogs();
        self.refresh_wave6_catalogs();
        self.refresh_wave8_catalogs();
        if self.permanent_skin_enabled && self.permanent_skin_hash64 != 0 {
            let _ = hook::enqueue(MainThreadCmd::SetPermanentSkin {
                enabled: true,
                hash64: self.permanent_skin_hash64,
                cutscene_hook: true,
            });
        }
        let _ = hook::enqueue(MainThreadCmd::SetDisableCloneKey(self.disable_clone_key));
        hook::refresh_rvas(&self.rvas);
        crate::plugins::sync_rvas(&self.rvas);
        if !hook::is_installed()
            && self.rvas.loaded
            && self.rvas.main_tick_callsite != 0
            && let Some(base) = crate::auto_detect_title_image_base(&self.rvas)
        {
            crate::set_title_image_base(base);
        }
        self.live_vehicles_scanned = false;
        self.live_vehicles_named = false;
        self.live_props_scanned = false;
        self.live_peds_scanned = false;
        self.live_weapons_scanned = false;
        self.live_weapons_named = false;
        self.live_attachments_scanned = false;
        self.live_outfits_scanned = false;
        self.live_weathers_scanned = false;
        self.favourite_coords = trainer::load_favourites(&self.stuff_dir);
        self.custom_themes = trainer::list_custom_themes(&self.stuff_dir);
        self.saved_vehicles = trainer::list_saved_vehicles(&self.stuff_dir);
        self.spooner_scenes = trainer::list_spooner_scenes(&self.stuff_dir);
        self.saved_outfits = trainer::list_saved_outfits(&self.stuff_dir);
        self.teleport_bookmarks = trainer::load_teleport_bookmarks(&self.stuff_dir);
        self.sync_bridge();
        self.sync_hook_loops();
        crate::discord::sync_config(&self.cfg);
        let n = self.rvas.populated_count();
        let (np, nv, nw, no) = crate::names::stats();
        let names_tot = np + nv + nw + no;
        self.push_toast(
            "Hot-Reload",
            "Ctrl+F7 Reload",
            &format!("Reloaded INI, Favourites, {n} RVAs & {names_tot} Names."),
            Duration::from_secs(4),
            true,
        );
    }

    /// Synchronizes all active continuous main-thread trainer loops into a single lock-free `u64` mask.
    pub fn sync_hook_loops(&self) {
        let mut mask = 0u64;
        if self.player_invincible { mask |= hook::LOOP_PLAYER_GOD; }
        if self.player_never_wanted { mask |= hook::LOOP_NEVER_WANTED; }
        if self.veh_auto_repair { mask |= hook::LOOP_VEH_AUTO_REPAIR; }
        if self.veh_invincible { mask |= hook::LOOP_VEH_GOD; }
        if self.veh_rainbow { mask |= hook::LOOP_VEH_RAINBOW; }
        if self.wep_explosive { mask |= hook::LOOP_EXPLOSIVE_AMMO; }
        if self.wep_fire { mask |= hook::LOOP_FIRE_AMMO; }
        if self.wep_explosive_melee { mask |= hook::LOOP_EXPLOSIVE_MELEE; }
        if self.player_super_jump { mask |= hook::LOOP_SUPER_JUMP; }
        if self.player_no_ragdoll { mask |= hook::LOOP_NO_RAGDOLL; }
        if self.player_super_run { mask |= hook::LOOP_SUPER_RUN; }
        if self.veh_horn_boost { mask |= hook::LOOP_VEH_HORN_BOOST; }
        if self.veh_fly { mask |= hook::LOOP_VEH_FLY; }
        if self.player_auto_clean { mask |= hook::LOOP_AUTO_CLEAN; }
        if self.jump_around { mask |= hook::LOOP_JUMP_AROUND; }
        if self.player_invisible { mask |= hook::LOOP_INVISIBLE; }
        if self.player_seatbelt { mask |= hook::LOOP_SEATBELT; }
        if self.player_ignored { mask |= hook::LOOP_IGNORED_BY_ALL; }
        if self.wep_inf_ammo { mask |= hook::LOOP_INF_AMMO; }
        if self.wep_no_reload { mask |= hook::LOOP_NO_RELOAD; }
        if self.wep_one_hit { mask |= hook::LOOP_ONE_HIT_KILL; }
        if (self.wep_damage_mult - 1.0).abs() > 0.05 { mask |= hook::LOOP_DAMAGE_MULT; }
        if self.meteor_shower { mask |= hook::LOOP_METEOR_SHOWER; }
        if self.spooner_mode { mask |= hook::LOOP_SPOONER_MODE; }
        if self.player_inf_stamina { mask |= hook::LOOP_INF_STAMINA; }
        if self.veh_weapons { mask |= hook::LOOP_VEH_WEAPONS; }
        if self.veh_power_mult > 1.05 { mask |= hook::LOOP_VEH_POWER; }
        if self.fun_gun_mode != 0 { mask |= hook::LOOP_FUN_GUN; }
        if self.bodyguard_follow && hook::bodyguard_count() > 0 { mask |= hook::LOOP_BODYGUARD_FOLLOW; }
        if hook::spooner_hud_snapshot().attached { mask |= hook::LOOP_SPOONER_ATTACH; }
        if self.player_inf_cores_special { mask |= hook::LOOP_INF_CORES_SPECIAL; }
        if self.veh_inf_fuel { mask |= hook::LOOP_VEH_INF_FUEL; }
        if self.player_no_witnesses { mask |= hook::LOOP_NO_WITNESSES; }
        if self.player_one_shot_npcs { mask |= hook::LOOP_ONE_SHOT_NPCS; }
        if self.wep_no_degradation { mask |= hook::LOOP_NO_WEP_DEGRADATION; }
        if self.player_never_drown { mask |= hook::LOOP_NEVER_DROWN; }
        if self.player_bulletproof_in_veh { mask |= hook::LOOP_BULLETPROOF_IN_VEH; }
        if self.veh_car_jump { mask |= hook::LOOP_VEH_CAR_JUMP; }
        if self.veh_super_brake { mask |= hook::LOOP_VEH_SUPER_BRAKE; }
        if self.veh_sticky_tires { mask |= hook::LOOP_VEH_STICKY_TIRES; }
        if self.veh_rainbow_neon { mask |= hook::LOOP_VEH_RAINBOW_NEON; }
        if self.veh_auto_flip { mask |= hook::LOOP_VEH_AUTO_FLIP; }
        if self.veh_invisible { mask |= hook::LOOP_VEH_INVISIBLE; }
        if hook::bodyguard_count() > 0 || hook::attacker_count() > 0 { mask |= hook::LOOP_PED_SQUAD_AI; }
        if self.ped_riot_mode { mask |= hook::LOOP_PED_RIOT; }
        if self.black_hole_mode { mask |= hook::LOOP_BLACK_HOLE; }
        if self.veh_drive_on_water { mask |= hook::LOOP_VEH_DRIVE_ON_WATER; }
        if self.veh_super_downforce { mask |= hook::LOOP_VEH_SUPER_DOWNFORCE; }
        if self.veh_ramp_plow { mask |= hook::LOOP_VEH_RAMP_PLOW; }
        if self.wep_aimbot { mask |= hook::LOOP_AIMBOT; }
        if self.player_drunk_mode { mask |= hook::LOOP_DRUNK_MODE; }
        if self.player_super_swim { mask |= hook::LOOP_SUPER_SWIM; }
        if self.anti_grav_traffic { mask |= hook::LOOP_ANTI_GRAV_TRAFFIC; }
        if self.rainbow_traffic { mask |= hook::LOOP_RAINBOW_TRAFFIC; }
        hook::set_loop_mask(mask);

        // Preserve runtime-toggled dynamic extended bits (Carry/Ride/Tow/Portal/FOV/Rope/TaskSeq) while syncing UI bits!
        const DYNAMIC_EX_BITS: u64 = hook::LOOP_EX_CARRY_PED
            | hook::LOOP_EX_ANIMAL_RIDE
            | hook::LOOP_EX_VEH_TOW_MAGNET
            | hook::LOOP_EX_PORTAL_TELEPORT
            | hook::LOOP_EX_CAM_FOV_LOCK
            | hook::LOOP_EX_ROPE_TETHER
            | hook::LOOP_EX_SPOONER_TASK_SEQ
            | hook::LOOP_EX_SIX_STAR_LOCK;
        let mut mask_ex = hook::active_loop_mask_ex() & DYNAMIC_EX_BITS;
        if hook::player_scale_is_active() {
            mask_ex |= hook::LOOP_EX_PLAYER_SCALE;
        }
        if self.player_breathe_fire { mask_ex |= hook::LOOP_EX_BREATHE_FIRE; }
        if self.player_ghost_rider { mask_ex |= hook::LOOP_EX_GHOST_RIDER; }
        if self.player_forcefield { mask_ex |= hook::LOOP_EX_FORCEFIELD; }
        if self.player_parachute_glide { mask_ex |= hook::LOOP_EX_PARACHUTE_GLIDE; }
        if self.player_scuba_dive { mask_ex |= hook::LOOP_EX_SCUBA_DIVE; }
        if self.player_eagle_eye { mask_ex |= hook::LOOP_EX_EAGLE_EYE; }
        if self.veh_slam_z.abs() > 0.01 { mask_ex |= hook::LOOP_EX_VEH_SLAM_STANCE; }
        if self.wep_triggerbot { mask_ex |= hook::LOOP_EX_TRIGGERBOT; }
        if self.wep_tranq_rounds { mask_ex |= hook::LOOP_EX_TRANQ_ROUNDS; }
        if self.player_hand_flame_ptfx { mask_ex |= hook::LOOP_EX_PTFX_HAND_FLAME; }
        if self.veh_wheel_fire_ptfx { mask_ex |= hook::LOOP_EX_PTFX_WHEEL_FIRE; }
        if self.veh_slipstream { mask_ex |= hook::LOOP_EX_VEH_SLIPSTREAM; }
        if self.player_no_open_carry_panic { mask_ex |= hook::LOOP_EX_NO_OPEN_CARRY_PANIC; }
        if self.cam_fov_deg > 10.0 { mask_ex |= hook::LOOP_EX_CAM_FOV_LOCK; }
        if self.first_person_mode { mask_ex |= hook::LOOP_EX_FIRST_PERSON; }
        if self.detached_cam_mode { mask_ex |= hook::LOOP_EX_DETACHED_CAM; }
        if self.mayhem_traffic { mask_ex |= hook::LOOP_EX_MAYHEM_TRAFFIC; }
        if self.hulk_slam_loop { mask_ex |= hook::LOOP_EX_HULK_SLAM; }
        if self.red_hulk_mode { mask_ex |= hook::LOOP_EX_RED_HULK; }
        if self.super_punch_mode { mask_ex |= hook::LOOP_EX_SUPER_PUNCH; }
        if self.freecam_enabled || self.grapple_pull_mode { mask_ex |= hook::LOOP_EX_GRAPPLE_PULL; }
        if self.freecam_enabled && self.player_noclip { mask_ex |= hook::LOOP_EX_PLAYER_NOCLIP; }
        if self.freeze_world_photo { mask_ex |= hook::LOOP_EX_FREEZE_WORLD; }
        if self.cfg.photo_mode_unrestricted { mask_ex |= hook::LOOP_EX_PHOTO_MODE_UNRESTRICTED; }
        if self.disable_all_npcs { mask_ex |= hook::LOOP_EX_DISABLE_NPCS; }
        if self.disable_all_traffic { mask_ex |= hook::LOOP_EX_DISABLE_TRAFFIC; }
        if self.lock_body_physique { mask_ex |= hook::LOOP_EX_LOCK_PHYSIQUE; }
        if self.auto_tp_waypoint { mask_ex |= hook::LOOP_EX_AUTO_TP_WAYPOINT; }
        if self.strip_world_npcs { mask_ex |= hook::LOOP_EX_STRIP_WORLD_NPCS; }
        if self.gravity_gun_mode { mask_ex |= hook::LOOP_EX_GRAVITY_GUN; }
        if self.car_launch_gun_mode { mask_ex |= hook::LOOP_EX_CAR_LAUNCH_GUN; }
        if self.zombie_apocalypse_mode { mask_ex |= hook::LOOP_EX_ZOMBIE_MODE; }
        if self.bird_flight_boost { mask_ex |= hook::LOOP_EX_BIRD_FLIGHT_BOOST; }
        if self.permanent_skin_enabled && self.permanent_skin_hash64 != 0 {
            mask_ex |= hook::LOOP_EX_PERMANENT_SKIN;
        }
        if self.chaos_street_vehs { mask_ex |= hook::LOOP_EX_CHAOS_STREET_VEHS; }
        if self.chaos_npc_weapons { mask_ex |= hook::LOOP_EX_CHAOS_NPC_WEAPONS; }
        if self.chaos_police_vehs { mask_ex |= hook::LOOP_EX_CHAOS_POLICE_VEHS; }
        if self.chaos_auto_mission { mask_ex |= hook::LOOP_EX_CHAOS_AUTO_MISSION; }
        if self.disable_clone_key { mask_ex |= hook::LOOP_EX_DISABLE_CLONE_KEY; }
        if self.rel_locked { mask_ex |= hook::LOOP_EX_LOCK_RELATIONSHIP; }
        if self.temp_locked { mask_ex |= hook::LOOP_EX_LOCK_TEMPERAMENT; }
        if self.disable_veh_tracker { mask_ex |= hook::LOOP_EX_DISABLE_TRACKER; }
        hook::set_loop_mask_ex(mask_ex);
        hook::set_first_person_params(
            self.fp_eye_z,
            self.fp_fwd_off,
            self.fp_fov_deg,
            self.fp_hide_ped,
            self.fp_veh_mode,
        );

        hook::set_explosion_tag(EXPLOSION_TAGS[self.explosion_tag_idx % EXPLOSION_TAGS.len()].0);
        hook::set_veh_max_speed(self.veh_max_speed);
        hook::set_veh_slam_z(self.veh_slam_z);
        hook::set_noclip_speed(self.noclip_speed);
        hook::set_super_run_mult(self.cfg.super_run_mult);
        hook::set_super_jump_mult(self.cfg.super_jump_mult);
        hook::set_weapon_damage_mult(self.wep_damage_mult);
        hook::set_veh_power_mult(self.veh_power_mult);
        hook::set_fun_gun_mode(self.fun_gun_mode as u32);
        hook::set_water_plane_z(self.water_plane_z);
        hook::set_autopilot_speed(self.autopilot_speed);
        hook::set_autopilot_style(self.autopilot_style);
        self.sync_default_ped_gear();
    }

    fn drain_catalog_scan_results(&mut self) {
        let mut drained = Vec::new();
        if let Ok(mut q) = CATALOG_RESULT_QUEUE.try_lock() {
            while let Some(r) = q.pop_front() {
                drained.push(r);
            }
            CATALOG_HAS_RESULTS.store(!q.is_empty(), Ordering::Release);
        }
        if drained.is_empty() {
            return;
        }
        for res in drained {
            match res {
                CatalogScanResult::Vehicles { items, silent } => {
                    let n = items.len();
                    let named = items.iter().any(|v| v.has_display_name);
                    self.live_vehicles = items;
                    self.live_vehicles_scanned = n > 0;
                    self.live_vehicles_named = named;
                    self.sync_builtin_vehicle_names();
                    self.rebuild_veh_filter();
                    if !silent {
                        self.push_toast(
                            "Vehicle Spawner",
                            "Catalog",
                            &format!("Found {n} vehicles in background"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                }
                CatalogScanResult::Peds { items, silent } => {
                    let n = items.len();
                    self.live_peds = items;
                    self.live_peds_scanned = n > 0;
                    self.rebuild_skin_filter();
                    self.rebuild_ped_filter();
                    self.sync_default_ped_gear();
                    if !silent {
                        self.push_toast(
                            "Ped & Bodyguard Spawner",
                            "Ped Catalog",
                            &format!("Found {n} ped models in background"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                }
                CatalogScanResult::Props { items, silent } => {
                    let n = items.len();
                    self.live_props = items;
                    self.live_props_scanned = n > 0;
                    if !silent {
                        self.push_toast(
                            "Object Spooner",
                            "Prop Catalog",
                            &format!("Found {n} props in background"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                }
                CatalogScanResult::Weapons {
                    items,
                    give_items,
                    silent,
                    give_all_after,
                } => {
                    let n = items.len();
                    let named = items.iter().any(|w| w.has_display_name);
                    self.live_weapons = items;
                    self.live_weapons_scanned = n > 0;
                    self.live_weapons_named = named;
                    self.rebuild_wep_filter();
                    self.sync_default_ped_gear();
                    if give_all_after && !give_items.is_empty() {
                        if hook::enqueue_give_weapon_list(&give_items) {
                            self.push_toast(
                                "Armory",
                                "Give All Weapons",
                                &format!("Granting {n} discovered Sandbox Engine weapons smoothly"),
                                Duration::from_secs(4),
                                true,
                            );
                        } else {
                            self.push_toast(
                                "Weapon Options",
                                "Hook Off",
                                "Enable Main-Thread Hook in RVA Inspector first.",
                                Duration::from_secs(4),
                                false,
                            );
                        }
                    } else if !silent {
                        self.push_toast(
                            "Armory",
                            "Weapon Catalog",
                            &format!("Found {n} weapons in background"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                }
                CatalogScanResult::Attachments { items, silent } => {
                    let n = items.len();
                    self.live_attachments = items;
                    self.live_attachments_scanned = n > 0;
                    if !silent {
                        self.push_toast(
                            "Armory",
                            "Attachments",
                            &format!("Found {n} weapon attachments in background"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                }
                CatalogScanResult::Outfits { items, silent } => {
                    let n = items.len();
                    self.live_outfits = items;
                    self.live_outfits_scanned = n > 0;
                    self.rebuild_outfit_filter();
                    if !silent {
                        self.push_toast(
                            "Wardrobe",
                            "MetaPed Outfits",
                            &format!("Found {n} Story Mode outfits in background"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                }
                CatalogScanResult::Weathers { items, silent } => {
                    let n = items.len();
                    self.live_weathers = items;
                    self.live_weathers_scanned = n > 0;
                    if !silent {
                        self.push_toast(
                            "Weather Options",
                            "Weather Catalog",
                            &format!("Found {n} weather types in background"),
                            Duration::from_secs(4),
                            n > 0,
                        );
                    }
                }
            }
        }
        self.dirty = true;
    }

    fn rescan_live_attachments(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Weapon Attachments", "Preview Mode", "Launch game to scan Sandbox Engine attachments.", Duration::from_secs(3), false);
            }
            return;
        }
        self.live_attachments_scanned = true;
        enqueue_catalog_scan(CatalogScanKind::Attachments, base, &self.rvas, silent);
        if !silent {
            self.push_toast("Armory", "Background Scan", "Scanning weapon attachments in background...", Duration::from_secs(2), false);
        }
    }

    fn rescan_live_outfits(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Wardrobe", "Preview Mode", "Launch game to scan MetaPed Story outfits.", Duration::from_secs(3), false);
            }
            return;
        }
        self.live_outfits_scanned = true;
        enqueue_catalog_scan(CatalogScanKind::Outfits, base, &self.rvas, silent);
        if !silent {
            self.push_toast("Wardrobe", "Background Scan", "Scanning Story outfits in background...", Duration::from_secs(2), false);
        }
    }

    /// Returns `(hash32, name)` for the currently selected firearm used to arm Defenders, Attackers & Gang Wars.
    pub fn selected_ped_weapon(&self) -> (u32, String) {
        let mut firearms: Vec<&WeaponCatalogEntry> = self
            .live_weapons
            .iter()
            .filter(|w| w.is_firearm && w.cat_direct_ok)
            .collect();
        if firearms.is_empty() {
            firearms = self.live_weapons.iter().filter(|w| w.is_firearm).collect();
        }
        if firearms.is_empty() {
            firearms = self.live_weapons.iter().collect();
        }
        if let Some(w) = firearms.get(self.ped_weapon_idx % firearms.len().max(1)) {
            (w.hash32, w.name.clone())
        } else {
            (0, "Default Firearm".into())
        }
    }

    /// Syncs the active default NPC weapon & ped model hash into `hook.rs` (for Fun Gun Ped Spawners!).
    pub fn sync_default_ped_gear(&self) {
        let (wep_hash, _) = self.selected_ped_weapon();
        if wep_hash != 0 {
            hook::set_default_ped_weapon(wep_hash);
        }
        let default_ped = self
            .live_peds
            .iter()
            .find(|p| p.is_loaded && p.category == crate::names::PedCatalogCategory::Npc)
            .or_else(|| {
                self.live_peds
                    .iter()
                    .find(|p| p.category == crate::names::PedCatalogCategory::Npc)
            })
            .or_else(|| self.live_peds.first());
        if let Some(p) = default_ped {
            hook::set_default_ped_model(p.hash64);
        }
        if !self.live_peds.is_empty() {
            let humanoids: Vec<u64> = self
                .live_peds
                .iter()
                .filter(|p| p.category != crate::names::PedCatalogCategory::Animal)
                .map(|p| p.hash64)
                .take(512)
                .collect();
            hook::update_humanoid_ped_pool(&humanoids);
        }
    }

    pub fn rebuild_skin_filter(&mut self) {
        self.filtered_skin_indices =
            filter_ped_indices(&self.live_peds, self.skin_filter_idx, &self.skin_search);
        self.rebuild_animal_filter();
    }

    pub fn rebuild_animal_filter(&mut self) {
        // Filter index 4 = `Animals` in `PED_CATEGORY_FILTERS`.
        self.filtered_animal_indices =
            filter_ped_indices(&self.live_peds, 4, &self.animal_search);
    }

    pub fn refresh_wave3_catalogs(&mut self) {
        self.wardrobe_items_catalog = crate::names::wardrobe_items();
        self.anim_catalog = crate::names::animations();
        let mut cats = vec!["All".to_string()];
        for a in &self.anim_catalog {
            if !a.category.is_empty() && !cats.iter().any(|c| c == &a.category) {
                cats.push(a.category.clone());
            }
        }
        self.anim_categories = cats;
        if self.anim_category_idx >= self.anim_categories.len() {
            self.anim_category_idx = 0;
        }
        self.rebuild_wardrobe_item_filter();
        self.rebuild_anim_filter();
    }

    pub fn refresh_wave5_catalogs(&mut self) {
        self.mission_catalog = crate::names::missions();
        self.mission_id_hints = trainer::load_mission_id_hints(&self.stuff_dir);
        hook::set_mission_id_hints(self.mission_id_hints.clone());
        let mut chapters = vec!["All".to_string()];
        for m in &self.mission_catalog {
            if !m.chapter.is_empty() && !chapters.iter().any(|c| c == &m.chapter) {
                chapters.push(m.chapter.clone());
            }
        }
        self.mission_chapters = chapters;
        if self.mission_chapter_idx >= self.mission_chapters.len() {
            self.mission_chapter_idx = 0;
        }
        self.rebuild_mission_filter();
        self.sync_chaos_catalogs();
    }

    pub fn refresh_wave6_catalogs(&mut self) {
        self.body_morph_catalog = crate::names::body_morphs();
        let mut regions = vec!["All".to_string()];
        for m in &self.body_morph_catalog {
            if !m.region.is_empty() && !regions.iter().any(|r| r == &m.region) {
                regions.push(m.region.clone());
            }
        }
        self.body_morph_regions = regions;
        if self.body_morph_region_idx >= self.body_morph_regions.len() {
            self.body_morph_region_idx = 0;
        }
        if self.body_morph_values.len() != self.body_morph_catalog.len() {
            self.body_morph_values = vec![0.0; self.body_morph_catalog.len()];
        }
        self.rebuild_body_morph_filter();

        self.tattoo_catalog = crate::names::tattoos();
        let mut sorted_zones: Vec<String> = Vec::new();
        for t in &self.tattoo_catalog {
            if !t.zone.is_empty() && !sorted_zones.iter().any(|z| z == &t.zone) {
                sorted_zones.push(t.zone.clone());
            }
        }
        sorted_zones.sort();
        let mut zones = Vec::with_capacity(sorted_zones.len() + 1);
        zones.push("All".to_string());
        zones.extend(sorted_zones);
        self.tattoo_zones = zones;
        if self.tattoo_zone_idx >= self.tattoo_zones.len() {
            self.tattoo_zone_idx = 0;
        }
        self.rebuild_tattoo_filter();
    }

    pub fn refresh_wave8_catalogs(&mut self) {
        self.inventory_catalog = crate::names::inventory_items();
        let mut cats = vec!["All".to_string()];
        for it in &self.inventory_catalog {
            if !it.category.is_empty() && !cats.iter().any(|c| c == &it.category) {
                cats.push(it.category.clone());
            }
        }
        self.inventory_categories = cats;
        if self.inventory_category_idx >= self.inventory_categories.len() {
            self.inventory_category_idx = 0;
        }
        self.rebuild_inventory_filter();
        self.rebuild_wardrobe_item_filter();
        self.rebuild_outfit_filter();
        self.refresh_wave9_catalogs();
    }

    pub fn refresh_wave9_catalogs(&mut self) {
        self.atlas_locations = crate::names::locations();
        let mut cats = vec!["All".to_string()];
        for loc in &self.atlas_locations {
            if !loc.category.is_empty() && !cats.iter().any(|c| c == &loc.category) {
                cats.push(loc.category.clone());
            }
        }
        self.atlas_categories = cats;
        if self.atlas_category_idx >= self.atlas_categories.len() {
            self.atlas_category_idx = 0;
        }
    }

    pub fn rebuild_inventory_filter(&mut self) {
        let cat = self
            .inventory_categories
            .get(self.inventory_category_idx)
            .map(String::as_str)
            .unwrap_or("All");
        self.filtered_inventory_indices =
            filter_inventory_item_indices(&self.inventory_catalog, cat, &self.inventory_search);
    }

    fn effective_active_metaped_type(&self) -> u8 {
        let cached = hook::active_player_metaped_type();
        if cached <= 1 {
            return cached;
        }
        0xFF
    }

    fn gender_filter_display_label(&self, filter_idx: usize) -> String {
        match filter_idx % 5 {
            0 => match self.effective_active_metaped_type() {
                0 => "Auto (Male)".into(),
                1 => "Auto (Female)".into(),
                _ => "Auto (Current Ped)".into(),
            },
            1 => "Male".into(),
            2 => "Female".into(),
            3 => "Unisex".into(),
            _ => "All".into(),
        }
    }

    pub fn rebuild_body_morph_filter(&mut self) {
        let region = self
            .body_morph_regions
            .get(self.body_morph_region_idx)
            .map(String::as_str)
            .unwrap_or("All");
        self.filtered_body_morph_indices =
            filter_body_morph_indices(&self.body_morph_catalog, region);
    }

    pub fn rebuild_tattoo_filter(&mut self) {
        let zone = self
            .tattoo_zones
            .get(self.tattoo_zone_idx)
            .map(String::as_str)
            .unwrap_or("All");
        self.filtered_tattoo_indices =
            filter_tattoo_indices(&self.tattoo_catalog, zone, &self.tattoo_search);
    }

    pub fn rebuild_mission_filter(&mut self) {
        let chapter = self
            .mission_chapters
            .get(self.mission_chapter_idx)
            .map(String::as_str)
            .unwrap_or("All");
        self.filtered_mission_indices =
            filter_mission_indices(&self.mission_catalog, chapter, &self.mission_search);
    }

    pub fn sync_chaos_catalogs(&self) {
        let veh_hashes: Vec<u64> = self
            .live_vehicles
            .iter()
            .filter(|v| v.hash64 != 0 && v.category != "Trains")
            .map(|v| v.hash64)
            .take(512)
            .collect();
        let wep_hashes: Vec<u32> = self
            .live_weapons
            .iter()
            .filter(|w| w.hash32 != 0)
            .map(|w| w.hash32)
            .take(512)
            .collect();
        let mission_hashes: Vec<u32> = self
            .mission_catalog
            .iter()
            .filter(|m| m.script_hash != 0)
            .map(|m| m.script_hash)
            .collect();
        hook::update_chaos_catalogs(&veh_hashes, &wep_hashes, &mission_hashes);
    }

    pub fn rebuild_wardrobe_item_filter(&mut self) {
        let slot_key = WARDROBE_SLOT_DEFS[self.wardrobe_item_slot_idx % WARDROBE_SLOT_DEFS.len()].1;
        let mp = self.effective_active_metaped_type();
        self.filtered_wardrobe_item_indices = filter_wardrobe_item_indices(
            &self.wardrobe_items_catalog,
            slot_key,
            self.wardrobe_gender_filter_idx,
            self.wardrobe_grooming_only,
            mp,
            &self.wardrobe_item_search,
        );
    }

    pub fn rebuild_anim_filter(&mut self) {
        let cat = self
            .anim_categories
            .get(self.anim_category_idx)
            .map(String::as_str)
            .unwrap_or("All");
        let needle = self.anim_search.trim().to_ascii_lowercase();
        let hex_needle = needle.strip_prefix("0x").unwrap_or(&needle);
        let mut out = Vec::with_capacity(self.anim_catalog.len());
        for (idx, a) in self.anim_catalog.iter().enumerate() {
            if cat != "All" && a.category != cat {
                continue;
            }
            if !needle.is_empty()
                && !a.name.to_ascii_lowercase().contains(&needle)
                && !a.category.to_ascii_lowercase().contains(&needle)
                && (hex_needle.is_empty()
                    || (!format!("{:08x}", a.dict_hash).contains(hex_needle)
                        && !format!("{:08x}", a.clip_hash).contains(hex_needle)))
            {
                continue;
            }
            out.push(idx);
        }
        self.filtered_anim_indices = out;
    }

    pub fn rebuild_ped_filter(&mut self) {
        self.filtered_ped_indices =
            filter_ped_indices(&self.live_peds, self.ped_filter_idx, &self.ped_search);
    }

    pub fn rebuild_veh_filter(&mut self) {
        let needle = self.vehicle_search.trim().to_ascii_lowercase();
        let hex_needle = needle.strip_prefix("0x").unwrap_or(&needle);
        let cat_lbl = VEHICLE_CATEGORIES[self.veh_category_idx % VEHICLE_CATEGORIES.len()];
        let show_all = self.veh_category_idx == 0;
        let mut out = Vec::with_capacity(self.live_vehicles.len());
        if cat_lbl != "Built-In Cheats" {
            for (idx, v) in self.live_vehicles.iter().enumerate() {
                if !show_all && v.category != cat_lbl {
                    continue;
                }
                if !needle.is_empty()
                    && !v.name.to_ascii_lowercase().contains(&needle)
                    && (v.model_name.is_empty()
                        || !v.model_name.to_ascii_lowercase().contains(&needle))
                    && !v.category.to_ascii_lowercase().contains(&needle)
                    && (hex_needle.is_empty()
                        || !format!("{:016x}", v.hash64).contains(hex_needle))
                {
                    continue;
                }
                out.push(idx);
            }
        }
        self.filtered_veh_indices = out;
        if !self.live_vehicles.is_empty() {
            let road_hashes: Vec<u64> = self
                .live_vehicles
                .iter()
                .filter(|v| {
                    !matches!(
                        v.category.as_str(),
                        "Boats" | "Planes" | "Helicopters" | "Trains"
                    )
                })
                .map(|v| v.hash64)
                .take(512)
                .collect();
            if !road_hashes.is_empty() {
                hook::update_launch_vehicle_pool(&road_hashes);
            }
            self.sync_chaos_catalogs();
        }
    }

    pub fn rebuild_wep_filter(&mut self) {
        let needle = self.weapon_search.trim().to_ascii_lowercase();
        let hex_needle = needle.strip_prefix("0x").unwrap_or(&needle);
        let wcat_lbl = WEAPON_CATEGORIES[self.wep_category_idx % WEAPON_CATEGORIES.len()];
        let show_all = self.wep_category_idx == 0;
        let mut out = Vec::with_capacity(self.live_weapons.len());
        for (idx, w) in self.live_weapons.iter().enumerate() {
            if !show_all && w.category != wcat_lbl {
                continue;
            }
            if !needle.is_empty()
                && !w.name.to_ascii_lowercase().contains(&needle)
                && (w.model_name.is_empty()
                    || !w.model_name.to_ascii_lowercase().contains(&needle))
                && !w.category.to_ascii_lowercase().contains(&needle)
                && (hex_needle.is_empty() || !format!("{:08x}", w.hash32).contains(hex_needle))
            {
                continue;
            }
            out.push(idx);
        }
        self.filtered_wep_indices = out;
        if !self.live_weapons.is_empty() {
            self.sync_chaos_catalogs();
        }
    }

    pub fn rebuild_outfit_filter(&mut self) {
        let needle = self.outfit_search.trim().to_ascii_lowercase();
        let hex_needle = needle.strip_prefix("0x").unwrap_or(&needle);
        let num_needle = needle.strip_prefix('#').unwrap_or(&needle);
        let gcode = gender_filter_code(
            self.outfit_gender_filter_idx,
            self.effective_active_metaped_type(),
        );
        let mut out = Vec::with_capacity(self.live_outfits.len());
        for (idx, o) in self.live_outfits.iter().enumerate() {
            if gcode != "all" {
                let og = crate::names::lookup_outfit_gender(o.handle)
                    .unwrap_or_else(|| "U".to_owned());
                if !crate::names::gender_matches(&og, gcode) {
                    continue;
                }
            }
            if !needle.is_empty() {
                let idx_str = format!("{idx:03}");
                let idx_short = idx.to_string();
                let matches = o.name.to_ascii_lowercase().contains(&needle)
                    || (!o.model_name.is_empty()
                        && o.model_name.to_ascii_lowercase().contains(&needle))
                    || (!hex_needle.is_empty() && format!("{:08x}", o.handle).contains(hex_needle))
                    || (!num_needle.is_empty()
                        && (idx_str.contains(num_needle) || idx_short == num_needle));
                if !matches {
                    continue;
                }
            }
            out.push(idx);
        }
        self.filtered_outfit_indices = out;
    }

    fn rescan_live_weathers(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Weather Options", "Preview Mode", "Launch game to scan Sandbox Engine weathers.", Duration::from_secs(3), false);
            }
            return;
        }
        self.live_weathers_scanned = true;
        enqueue_catalog_scan(CatalogScanKind::Weathers, base, &self.rvas, silent);
        if !silent {
            self.push_toast("Weather Options", "Background Scan", "Scanning weather catalog in background...", Duration::from_secs(2), false);
        }
    }

    fn rescan_live_peds(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Ped Spawner", "Preview Mode", "Launch game to scan ped table.", Duration::from_secs(3), false);
            }
            return;
        }
        self.live_peds_scanned = true;
        enqueue_catalog_scan(CatalogScanKind::Peds, base, &self.rvas, silent);
        if !silent {
            self.push_toast("Ped & Bodyguard Spawner", "Background Scan", "Scanning ped skins in background...", Duration::from_secs(2), false);
        }
    }

    fn rescan_live_props(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Object Spooner", "Preview Mode", "Launch game to scan prop table.", Duration::from_secs(3), false);
            }
            return;
        }
        self.live_props_scanned = true;
        enqueue_catalog_scan(CatalogScanKind::Props, base, &self.rvas, silent);
        if !silent {
            self.push_toast("Object Spooner", "Background Scan", "Scanning props in background...", Duration::from_secs(2), false);
        }
    }

    fn rescan_live_weapons(&mut self, silent: bool, give_all_after: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Weapon Options", "Preview Mode", "Launch game to scan Sandbox Engine arsenal.", Duration::from_secs(3), false);
            }
            return;
        }
        self.live_weapons_scanned = true;
        enqueue_catalog_scan(
            CatalogScanKind::Weapons { give_all_after },
            base,
            &self.rvas,
            silent,
        );
        if !silent && !give_all_after {
            self.push_toast("Armory", "Background Scan", "Scanning weapons in background...", Duration::from_secs(2), false);
        }
    }

    fn filtered_live_stats(&self) -> Vec<(usize, trainer::LiveStatEntry)> {
        let all = hook::cached_live_stats();
        filter_live_stats_entries(&all, self.live_stat_filter_idx, &self.live_stat_search)
    }

    fn sync_body_and_nutrition(&self, sync_body: bool) {
        let _ = hook::enqueue(MainThreadCmd::SyncBodyNutritionAndStats {
            fat: self.body_fat,
            muscle: self.body_muscle,
            calorie_mode: self.calorie_balance_mode,
            strength: self.strength_level,
            cardio: self.cardio_level,
            focus: self.focus_level,
            height_cm: self.body_height_cm,
            sync_body,
        });
    }

    /// Cross-names `rvas.builtin_vehicles` from resolved `live_vehicles` by `hash64`
    /// so Built-In Cheat Vehicles display their real localized Sandbox Engine Make + Model names!
    pub fn sync_builtin_vehicle_names(&mut self) {
        if self.live_vehicles.is_empty() || self.rvas.builtin_vehicles.is_empty() {
            return;
        }
        for b in &mut self.rvas.builtin_vehicles {
            if let Some(live) = self.live_vehicles.iter().find(|v| v.hash64 == b.hash64)
                && !live.name.contains("[0x")
            {
                b.name = live.name.clone();
            }
        }
    }

    fn rescan_live_vehicles(&mut self, silent: bool) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 {
            if !silent {
                self.push_toast("Vehicle Spawner", "Preview Mode", "Launch game to scan vehicle table.", Duration::from_secs(3), false);
            }
            return;
        }
        self.live_vehicles_scanned = true;
        enqueue_catalog_scan(CatalogScanKind::Vehicles, base, &self.rvas, silent);
        if !silent {
            self.push_toast(
                "Vehicle Spawner",
                "Background Scan",
                "Scanning vehicles in background...",
                Duration::from_secs(2),
                false,
            );
        }
    }

    pub fn open_text_prompt(&mut self, kind: TextPromptKind) {
        let (title, hint, initial) = match kind {
            TextPromptKind::VehicleSearch => (
                "Search Vehicle Spawner",
                "Type partial vehicle name (leave blank to show all)",
                self.vehicle_search.clone(),
            ),
            TextPromptKind::WeaponSearch => (
                "Search Weapon Arsenal",
                "Type partial weapon name or hash (leave blank to show all)",
                self.weapon_search.clone(),
            ),
            TextPromptKind::PropSearch => (
                "Search Object Spooner Props",
                "Type partial prop name or hash (leave blank to show all)",
                self.prop_search.clone(),
            ),
            TextPromptKind::PedSearch => (
                "Search Ped & Bodyguard Models",
                "Type partial ped name or hash (leave blank to show all)",
                self.ped_search.clone(),
            ),
            TextPromptKind::SpawnHash64 => (
                "Spawn Custom 64-Bit Model Hash",
                "Enter hex hash64 (e.g. 0x1122334455667788)",
                "0x".into(),
            ),
            TextPromptKind::SpoonerPropHash64 => (
                "Spooner: Spawn Custom Prop Hash64",
                "Enter hex 64-bit prop model hash (auto-streams & places ahead)",
                "0x".into(),
            ),
            TextPromptKind::CustomCoords => (
                "Enter Custom X, Y, Z Coordinates",
                "Comma-separated floats (e.g. 1420.0, -1840.0, 12.5)",
                format!(
                    "{:.1}, {:.1}, {:.1}",
                    self.custom_coords[0], self.custom_coords[1], self.custom_coords[2]
                ),
            ),
            TextPromptKind::FavouriteName => (
                "Save Location to Favourites.ini",
                "Enter bookmark name for current custom XYZ",
                format!("Vice Spot #{}", self.favourite_coords.len() + 1),
            ),
            TextPromptKind::SaveCustomTheme => (
                "Save Custom Theme (.ini)",
                "Saved to GotTwoApples/Themes/<name>.ini",
                "My Vice Theme".into(),
            ),
            TextPromptKind::SaveCustomVehicle => (
                "Save Custom Vehicle Preset (.json)",
                "Saved to GotTwoApples/Vehicles/<name>.json",
                format!("Vice Ride #{}", self.saved_vehicles.len() + 1),
            ),
            TextPromptKind::SaveSpoonerScene => (
                "Save Object Spooner Scene (.json)",
                "Saved to GotTwoApples/Spooner/<name>.json",
                format!("Metro Map #{}", self.spooner_scenes.len() + 1),
            ),
            TextPromptKind::SaveSpoonerMapName => (
                "Save Stunt / Spooner Map (.json)",
                "Saved to GotTwoApples/Maps/<name>.json (transforms + attachments)",
                format!("Stunt Map #{}", self.spooner_maps.len() + 1),
            ),
            TextPromptKind::CoopJoinAddr => (
                "Join Friend (Cloudflare Tunnel URL or IP:port)",
                "Paste link with Ctrl+V (Ctrl+Backspace clears), e.g. https://...trycloudflare.com or 192.168.1.50:7788",
                self.cfg.coop_last_peer.clone(),
            ),
            TextPromptKind::CoopJoinServer => (
                "Join Server (Tunnel URL or Address:port)",
                "Paste link with Ctrl+V (Ctrl+Backspace clears), e.g. https://...trycloudflare.com or 203.0.113.5:7788",
                if self.cfg.coop_last_server.trim().is_empty() {
                    format!("127.0.0.1:{}", self.cfg.coop_port)
                } else {
                    self.cfg.coop_last_server.clone()
                },
            ),
            TextPromptKind::CoopPlayerName => (
                "Your Name",
                "Shown above you to the other players (12 letters)",
                self.cfg.coop_player_name.clone(),
            ),
            TextPromptKind::SaveOutfit => (
                "Save Wardrobe Outfit (.json)",
                "Saved to GotTwoApples/Outfits/<name>.json",
                format!("Vice Outfit #{}", self.saved_outfits.len() + 1),
            ),
            TextPromptKind::CustomPlate => (
                "Custom License Plate Tag (Max 8 Chars)",
                "Persisted with Saved Custom Vehicles (e.g. VICE6, MENYOO)",
                self.veh_plate_text.clone(),
            ),
            TextPromptKind::ApplyOutfitById => (
                "Apply Outfit by Numeric ID / Hash",
                "Enter outfit index (e.g. 15 or #60), hex hash (0x9859C3DD), or name",
                format!("{}", self.active_outfit_idx),
            ),
            TextPromptKind::OutfitSearch => (
                "Search Wardrobe Outfits",
                "Filter outfits by name, index (#15), or hex hash (Enter = Apply)",
                self.outfit_search.clone(),
            ),
            TextPromptKind::SkinSearch => (
                "Search Playable Ped Skins",
                "Filter skins by name or hex hash (leave empty to show all)",
                self.skin_search.clone(),
            ),
            TextPromptKind::CustomSkinHash => (
                "Become Skin by Hash / Name",
                "Enter 64-bit hex hash (0x...) or name from the ped catalog",
                String::new(),
            ),
            TextPromptKind::WaypointCoords => (
                "Drop Map Waypoint at X, Y",
                "Enter X, Y (or X, Y, Z) e.g. 1420, -1840",
                self.world
                    .waypoint_xyz
                    .or(self.world.player_xyz)
                    .map_or_else(|| "0.0, 0.0".into(), |[x, y, _]| format!("{x:.1}, {y:.1}")),
            ),
            TextPromptKind::WaypointFavName => (
                "Save Active Waypoint to Favourites.ini",
                "Enter bookmark name for your current map waypoint",
                format!("Waypoint #{}", self.favourite_coords.len() + 1),
            ),
            TextPromptKind::AnimalSearch => (
                "Search Playable Animals",
                "Filter animals by name, species, or hex hash (e.g. dog, gator, shark, eagle)",
                self.animal_search.clone(),
            ),
            TextPromptKind::WardrobeItemSearch => (
                "Search Hair, Beards & Clothing",
                "Filter by item name, slot, gender, or hex hash (e.g. hawaiian, mohawk, shirt)",
                self.wardrobe_item_search.clone(),
            ),
            TextPromptKind::AnimSearch => (
                "Search Animation Clips",
                "Filter animations by name, category, or hex hash (e.g. dance, pole, sit, hands)",
                self.anim_search.clone(),
            ),
            TextPromptKind::SavePartPreset => (
                "Save Wardrobe Parts Preset (.json)",
                "Saves copied/inspected clothing parts to GotTwoApples/saved_outfits.json",
                format!("Part Set #{}", self.saved_part_presets.len() + 1),
            ),
            TextPromptKind::LiveStatSearch => (
                "Search Engine Stats",
                "Filter CStatMap entries by name or hex hash (e.g. strength, cardio, relationship, criminal)",
                self.live_stat_search.clone(),
            ),
            TextPromptKind::MissionSearch => (
                "Search Mission Launcher",
                "Filter missions by title, chapter, description, or hex hash (e.g. 0x...)",
                self.mission_search.clone(),
            ),
            TextPromptKind::TattooSearch => (
                "Search Tattoo Studio",
                "Filter tattoos by name, zone, slot, gender, or hex hash (e.g. skull, sleeve, 0x...)",
                self.tattoo_search.clone(),
            ),
            TextPromptKind::InventorySearch => (
                "Search Inventory Items",
                "Filter consumables, buffs, drugs, food, drinks, tools & valuables by name, category, or hex hash",
                self.inventory_search.clone(),
            ),
            TextPromptKind::SaveBookmarkName => (
                "Save Custom Teleport Bookmark",
                "Saves current XYZ & heading into GotTwoApples/teleports.json",
                format!("Spot #{}", self.teleport_bookmarks.len() + 1),
            ),
        };
        self.text_prompt = Some(TextPrompt {
            kind,
            title: title.into(),
            hint: hint.into(),
            buffer: initial,
        });
        BRIDGE.text_prompt_active.store(true, Ordering::Release);
        BRIDGE.overlay_active.store(true, Ordering::Release);
        self.dirty = true;
    }

    /// Processes keyboard typing while a `TextPrompt` modal is active.
    pub fn handle_text_input(
        &mut self,
        ch: Option<char>,
        backspace: bool,
        confirm: bool,
        cancel: bool,
    ) {
        if cancel {
            self.text_prompt = None;
            BRIDGE.text_prompt_active.store(false, Ordering::Release);
            self.dirty = true;
            return;
        }
        if confirm {
            if let Some(prompt) = self.text_prompt.take() {
                BRIDGE.text_prompt_active.store(false, Ordering::Release);
                self.commit_text_prompt(prompt);
                self.dirty = true;
            }
            return;
        }
        if let Some(p) = self.text_prompt.as_mut() {
            let max_len = match p.kind {
                TextPromptKind::CoopJoinAddr | TextPromptKind::CoopJoinServer => 128,
                _ => 64,
            };
            if backspace {
                if p.buffer.pop().is_some() {
                    self.dirty = true;
                }
            } else if let Some(c) = ch
                && p.buffer.chars().count() < max_len
            {
                p.buffer.push(c);
                self.dirty = true;
            }
        }
    }

    /// Pastes sanitized single-line printable text (e.g., from `Ctrl+V`) into the active prompt.
    pub fn handle_text_paste(&mut self, text: &str) {
        if let Some(p) = self.text_prompt.as_mut() {
            let max_len = match p.kind {
                TextPromptKind::CoopJoinAddr | TextPromptKind::CoopJoinServer => 128,
                _ => 64,
            };
            let first_line = text.lines().next().unwrap_or("").trim();
            let mut changed = false;
            for c in first_line.chars().filter(|c| !c.is_control()) {
                if p.buffer.chars().count() >= max_len {
                    break;
                }
                p.buffer.push(c);
                changed = true;
            }
            if changed {
                self.dirty = true;
            }
        }
    }

    /// Clears the active text prompt buffer (`Ctrl+Backspace`).
    pub fn handle_text_clear(&mut self) {
        if let Some(p) = self.text_prompt.as_mut()
            && !p.buffer.is_empty()
        {
            p.buffer.clear();
            self.dirty = true;
        }
    }

    fn commit_text_prompt(&mut self, prompt: TextPrompt) {
        let val = prompt.buffer.trim();
        match prompt.kind {
            TextPromptKind::VehicleSearch => {
                self.vehicle_search = val.to_owned();
                self.rebuild_veh_filter();
                self.current_op = 0;
                self.clamp_selection(true);
                self.push_toast(
                    "Vehicle Search",
                    "Filter Updated",
                    if val.is_empty() { "Showing all vehicles." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::WeaponSearch => {
                self.weapon_search = val.to_owned();
                self.rebuild_wep_filter();
                self.current_op = 0;
                self.clamp_selection(true);
                self.push_toast(
                    "Weapon Search",
                    "Filter Updated",
                    if val.is_empty() { "Showing all weapons." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::PropSearch => {
                self.prop_search = val.to_owned();
                self.current_op = 0;
                self.clamp_selection(true);
                self.push_toast(
                    "Spooner Search",
                    "Filter Updated",
                    if val.is_empty() { "Showing all props." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::PedSearch => {
                self.ped_search = val.to_owned();
                self.rebuild_ped_filter();
                self.current_op = 0;
                self.clamp_selection(true);
                self.push_toast(
                    "Ped Search",
                    "Filter Updated",
                    if val.is_empty() { "Showing all peds." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::SpawnHash64 => {
                let hex = val.strip_prefix("0x").or_else(|| val.strip_prefix("0X")).unwrap_or(val);
                if let Ok(h) = u64::from_str_radix(hex, 16) {
                    if hook::enqueue(MainThreadCmd::SpawnVehicleHash64 {
                        hash64: h,
                        keep_prev: self.cfg.keep_spawned_vehicles,
                        warp_inside: self.cfg.spawn_inside_vehicle,
                    }) {
                        self.push_toast("", "", &format!("Special delivery from Apex Customs: 0x{h:016X}"), Duration::from_secs(3), true);
                    } else {
                        self.push_toast("Vehicle Spawner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                    }
                } else {
                    self.push_toast("Vehicle Spawner", "Invalid Hash", "Use 64-bit hex like 0x1122334455667788.", Duration::from_secs(3), false);
                }
            }
            TextPromptKind::SpoonerPropHash64 => {
                let hex = val.strip_prefix("0x").or_else(|| val.strip_prefix("0X")).unwrap_or(val);
                if let Ok(h) = u64::from_str_radix(hex, 16) {
                    if hook::enqueue(MainThreadCmd::SpoonerSpawnProp {
                        hash64: h,
                        dynamic: self.spooner_dynamic,
                        invincible: self.spooner_invincible,
                    }) {
                        self.push_toast("Object Spooner", "Prop", &format!("Streaming & placing prop 0x{h:016X}"), Duration::from_secs(3), true);
                    } else {
                        self.push_toast("Object Spooner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                    }
                } else {
                    self.push_toast("Object Spooner", "Invalid Hash", "Enter a 64-bit hex model hash.", Duration::from_secs(3), false);
                }
            }
            TextPromptKind::CustomCoords => {
                let nums: Vec<f32> = val
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect();
                if let [x, y, z] = nums[..] && x.is_finite() && y.is_finite() && z.is_finite() {
                    self.custom_coords = [x, y, z];
                    self.push_toast("Teleport", "Coordinates Set", &format!("{x:.1}, {y:.1}, {z:.1}"), Duration::from_secs(3), false);
                } else {
                    self.push_toast("Teleport", "Parse Error", "Enter 3 numbers: X, Y, Z", Duration::from_secs(3), false);
                }
            }
            TextPromptKind::FavouriteName => {
                if !val.is_empty() {
                    self.favourite_coords.push(SavedCoord {
                        name: val.to_owned(),
                        coords: self.custom_coords,
                    });
                    let _ = trainer::save_favourites(&self.stuff_dir, &self.favourite_coords);
                    self.push_toast("Favourites.ini", "Bookmark Saved", val, Duration::from_secs(3), true);
                }
            }
            TextPromptKind::SaveCustomTheme => {
                match trainer::save_custom_theme(&self.stuff_dir, val, &self.cfg) {
                    Ok(()) => {
                        self.custom_themes = trainer::list_custom_themes(&self.stuff_dir);
                        self.push_toast("Themes", "Saved Custom Theme", val, Duration::from_secs(4), true);
                    }
                    Err(_) => {}
                }
            }
            TextPromptKind::SaveCustomVehicle => {
                let cur_veh = self.world.current_veh_ptr;
                let live_hash = if cur_veh > 0x10000
                    && let Some(mi) = trainer::safe_read::<u64>((cur_veh + 0x20) as usize)
                    && mi > 0x10000
                {
                    trainer::safe_read::<u64>((mi + 0x60) as usize).unwrap_or(0)
                } else {
                    self.live_vehicles
                        .first()
                        .map(|v| v.hash64)
                        .or_else(|| self.rvas.builtin_vehicles.first().map(|v| v.hash64))
                        .unwrap_or(0)
                };
                let neon_mask = u8::from(self.veh_neon_channels[0])
                    | (u8::from(self.veh_neon_channels[1]) << 1)
                    | (u8::from(self.veh_neon_channels[2]) << 2)
                    | (u8::from(self.veh_neon_channels[3]) << 3);
                let model_name = self
                    .live_vehicles
                    .iter()
                    .find(|v| live_hash != 0 && v.hash64 == live_hash)
                    .map(|v| v.name.clone())
                    .unwrap_or_default();
                let preset = trainer::SavedCustomVehicle {
                    name: val.to_owned(),
                    hash64: live_hash,
                    model_name,
                    primary_rgb: self.veh_custom_rgb,
                    secondary_rgb: self.veh_sec_rgb,
                    paint_preset_idx: self.veh_paint_ids[0] as u16,
                    mod_kit: self.veh_mod_kit,
                    mod_items: hook::active_veh_lsc_mods(),
                    dirt_level: self.veh_dirt_level,
                    invincible: self.veh_invincible,
                    power_mult: self.veh_power_mult,
                    plate_text: self.veh_plate_text.clone(),
                    window_tint: self.veh_tint_id,
                    neon_enabled: self.veh_neon_enabled || neon_mask != 0,
                    neon_rgb: self.veh_neon_rgb,
                    neon_channels: if neon_mask != 0 { neon_mask } else if self.veh_neon_enabled { 0x0F } else { 0 },
                    extras_mask: self.veh_extras_mask,
                    gloss: self.veh_gloss,
                    livery: self.veh_livery,
                    fuel_rate: self.veh_fuel_rate,
                    driving_style: self.veh_mod_kit.min(255) as u8,
                    grip_mult: self.veh_grip_mult,
                    disable_clone_key: self.disable_clone_key,
                    disable_tracker: self.disable_veh_tracker,
                };
                match trainer::save_custom_vehicle(&self.stuff_dir, &preset) {
                    Ok(()) => {
                        self.saved_vehicles = trainer::list_saved_vehicles(&self.stuff_dir);
                        self.push_toast("Apex Customs", "Saved Vehicle", val, Duration::from_secs(4), true);
                    }
                    Err(_) => {}
                }
            }
            TextPromptKind::SaveSpoonerScene => {
                let scene = hook::export_spooner_scene(val, &self.rvas);
                let count = scene.entities.len();
                match trainer::save_spooner_scene(&self.stuff_dir, &scene) {
                    Ok(()) => {
                        self.spooner_scenes = trainer::list_spooner_scenes(&self.stuff_dir);
                        self.push_toast(
                            "Object Spooner",
                            "Scene Saved",
                            &format!("Saved \"{val}\" ({count} entities) to GotTwoApples/Spooner/"),
                            Duration::from_secs(4),
                            true,
                        );
                    }
                    Err(_) => {}
                }
            }
            TextPromptKind::SaveSpoonerMapName => {
                let map = hook::export_spooner_scene(val, &self.rvas);
                let count = map.entities.len();
                match trainer::save_spooner_map(&self.stuff_dir, &map) {
                    Ok(()) => {
                        self.spooner_maps = trainer::list_spooner_maps(&self.stuff_dir);
                        self.push_toast(
                            "Stunt Maps",
                            "Map Saved",
                            &format!("Saved \"{val}\" ({count} entities) to GotTwoApples/Maps/"),
                            Duration::from_secs(4),
                            true,
                        );
                    }
                    Err(_) => {}
                }
            }
            TextPromptKind::CoopJoinServer => {
                self.coop_join_server(val.trim());
            }
            TextPromptKind::CoopPlayerName => {
                let name: String = val.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(12).collect();
                if !name.trim().is_empty() {
                    self.cfg.coop_player_name = name.trim().to_owned();
                    let _ = self.cfg.save(&self.stuff_dir);
                    self.push_toast("Online", "Name Set", "Takes effect next time you join", Duration::from_secs(3), true);
                }
            }
            TextPromptKind::CoopJoinAddr => {
                let addr = val.trim();
                match crate::coop::join_lobby(addr, &self.cfg.coop_player_name) {
                    Ok(remote) => {
                        self.cfg.coop_last_peer = addr.to_owned();
                        let _ = self.cfg.save(&self.stuff_dir);
                        let via = if crate::coop::ws_client::parse_ws_url(addr).is_some() {
                            format!("Connecting via Cloudflare Tunnel to {remote}")
                        } else {
                            format!("Connected UDP peer to {remote} (20 Hz sync active)")
                        };
                        self.push_toast(
                            "P2P Co-Op",
                            "Joining Host",
                            &via,
                            Duration::from_secs(5),
                            true,
                        );
                    }
                    Err(e) => {
                        self.push_toast(
                            "P2P Co-Op",
                            "Join Failed",
                            &e,
                            Duration::from_secs(5),
                            false,
                        );
                    }
                }
            }
            TextPromptKind::SaveOutfit => {
                let active_h = hook::active_outfit_handle();
                let outfit_handle = if active_h != 0 {
                    active_h
                } else {
                    self.live_outfits
                        .get(self.active_outfit_idx)
                        .map_or(0, |o| o.handle)
                };
                let (insp_mp, insp_parts) = hook::inspected_metaped_parts();
                let metaped_type = {
                    let live_mp = hook::active_player_metaped_type();
                    if live_mp <= 1 {
                        live_mp
                    } else if insp_mp <= 1 {
                        insp_mp
                    } else {
                        0xFF
                    }
                };
                let items: Vec<(u32, u32)> = insp_parts
                    .into_iter()
                    .filter(|p| p.item_hash != 0)
                    .map(|p| (p.item_hash, p.var_hash))
                    .collect();
                let granular_morphs = hook::active_custom_body_morphs();
                let outfit = trainer::SavedOutfit {
                    name: val.to_owned(),
                    seed: self.wardrobe_seed,
                    outfit_handle,
                    metaped_type,
                    items,
                    body_fat: self.body_fat,
                    body_muscle: self.body_muscle,
                    body_height_cm: self.body_height_cm.clamp(120, 240) as u16,
                    player_scale: self.player_scale,
                    granular_morphs,
                };
                let item_cnt = outfit.items.len();
                let morph_cnt = outfit.granular_morphs.len();
                match trainer::save_outfit(&self.stuff_dir, &outfit) {
                    Ok(()) => {
                        self.saved_outfits = trainer::list_saved_outfits(&self.stuff_dir);
                        self.push_toast(
                            "Wardrobe",
                            "Outfit Saved",
                            &format!(
                                "Saved \"{val}\" ({item_cnt} parts, {morph_cnt} morphs) to GotTwoApples/Outfits/"
                            ),
                            Duration::from_secs(4),
                            true,
                        );
                    }
                    Err(_) => {}
                }
            }
            TextPromptKind::CustomPlate => {
                let clean: String = val
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-')
                    .take(8)
                    .collect::<String>()
                    .to_ascii_uppercase();
                if !clean.is_empty() {
                    self.veh_plate_text = clean.clone();
                    self.push_toast("Apex Customs", "Saved Build Plate Label", &format!("Saved build label set to \"{clean}\" (stored in Saved Vehicles JSON)"), Duration::from_secs(3), true);
                }
            }
            TextPromptKind::ApplyOutfitById => {
                if let Some((matched_idx, hash32)) =
                    trainer::resolve_outfit_id_input(val, &self.live_outfits)
                {
                    if let Some(idx) = matched_idx {
                        self.active_outfit_idx = idx;
                    }
                    if hook::enqueue(MainThreadCmd::ApplyPedOutfitHandle(hash32)) {
                        let desc = if let Some(idx) = matched_idx {
                            format!("Applied Outfit #{idx} (0x{hash32:08X})")
                        } else {
                            format!("Applied Outfit Hash 0x{hash32:08X}")
                        };
                        self.push_toast("Wardrobe ID", "Outfit Applied", &desc, Duration::from_secs(3), true);
                    } else {
                    }
                } else {
                    self.push_toast(
                        "Wardrobe ID",
                        "Invalid Outfit ID",
                        "Enter a numeric ID (0..N-1), hex hash (0x...), or outfit name.",
                        Duration::from_secs(4),
                        false,
                    );
                }
            }
            TextPromptKind::OutfitSearch => {
                self.outfit_search = val.to_owned();
                self.rebuild_outfit_filter();
                self.current_op = 0;
                self.clamp_selection(true);
                self.push_toast(
                    "Outfit Search",
                    "Filter Updated",
                    if val.is_empty() { "Showing all outfits." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::SkinSearch => {
                self.skin_search = val.to_owned();
                self.rebuild_skin_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            TextPromptKind::CustomSkinHash => {
                let s = val.trim();
                let resolved = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                    u64::from_str_radix(hex.trim(), 16).ok().map(|h| (h, format!("0x{h:016X}")))
                } else {
                    let lo = s.to_ascii_lowercase();
                    self.live_peds
                        .iter()
                        .find(|p| {
                            p.display_name.to_ascii_lowercase().contains(&lo)
                                || (!p.model_name.is_empty()
                                    && p.model_name.to_ascii_lowercase().contains(&lo))
                                || p.name.to_ascii_lowercase().contains(&lo)
                        })
                        .map(|p| (p.hash64, p.name.clone()))
                };
                if let Some((hash64, label)) = resolved
                    && hash64 != 0
                {
                    let queued = if self.wear_appearance_mode {
                        hook::enqueue(MainThreadCmd::ApplyCharacterAppearance {
                            donor_hash64: hash64,
                            variant_idx: self.appearance_variant_idx,
                        })
                    } else {
                        hook::enqueue(MainThreadCmd::SetPlayerSkinHash64(hash64))
                    };
                    if queued {
                        self.active_skin_label = label.clone();
                        self.push_toast(
                            if self.wear_appearance_mode {
                                "Character Appearance"
                            } else {
                                "Skin Changer"
                            },
                            if self.wear_appearance_mode {
                                "Streaming Appearance..."
                            } else {
                                "Swapping Skin..."
                            },
                            &if self.wear_appearance_mode {
                                format!("Wearing {label} on your protagonist rig (moves, melee & cutscenes kept)")
                            } else {
                                format!("Streaming & becoming {label}")
                            },
                            Duration::from_secs(4),
                            true,
                        );
                    } else {
                    }
                } else {
                    self.push_toast(
                        "Skin Changer",
                        "Skin Not Found",
                        "No matching ped found (enter 0xHASH64 or a scanned ped name).",
                        Duration::from_secs(4),
                        false,
                    );
                }
            }
            TextPromptKind::WaypointCoords => {
                let nums: Vec<f32> = val
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect();
                let parsed = match nums[..] {
                    [x, y] if x.is_finite() && y.is_finite() => Some([x, y, 0.0]),
                    [x, y, z] if x.is_finite() && y.is_finite() && z.is_finite() => Some([x, y, z]),
                    _ => None,
                };
                if let Some(pos) = parsed {
                    if hook::enqueue(MainThreadCmd::SetNewWaypoint(pos)) {
                        self.push_toast(
                            "Waypoint Manager",
                            "Waypoint Dropped",
                            &format!("Plotted map pin at ({:.0}, {:.0}) — press F6 to teleport", pos[0], pos[1]),
                            Duration::from_secs(4),
                            true,
                        );
                    } else {
                    }
                } else {
                    self.push_toast(
                        "Waypoint Manager",
                        "Parse Error",
                        "Enter 2 or 3 numbers: X, Y (e.g. 1420, -1840)",
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            TextPromptKind::WaypointFavName => {
                if !val.is_empty() {
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    if let Some((wp, _)) = trainer::read_active_waypoint(base, &self.rvas) {
                        let z = trainer::resolve_safe_waypoint_z(base, &self.rvas, wp, 25.0);
                        self.favourite_coords.push(SavedCoord {
                            name: val.to_owned(),
                            coords: [wp[0], wp[1], z],
                        });
                        let _ = trainer::save_favourites(&self.stuff_dir, &self.favourite_coords);
                        self.push_toast("Favourites.ini", "Waypoint Saved", val, Duration::from_secs(3), true);
                    } else {
                        self.push_toast(
                            "Waypoint Manager",
                            "No Active Waypoint",
                            "Drop a map waypoint first before saving it to Favourites.",
                            Duration::from_secs(3),
                            false,
                        );
                    }
                }
            }
            TextPromptKind::AnimalSearch => {
                self.animal_search = val.to_owned();
                self.rebuild_animal_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            TextPromptKind::WardrobeItemSearch => {
                self.wardrobe_item_search = val.to_owned();
                self.rebuild_wardrobe_item_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            TextPromptKind::AnimSearch => {
                self.anim_search = val.to_owned();
                self.rebuild_anim_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            TextPromptKind::SavePartPreset => {
                if !val.is_empty() {
                    let (mp_type, parts) = if !self.part_clipboard.is_empty() {
                        (self.part_clipboard_mp_type, self.part_clipboard.clone())
                    } else {
                        hook::inspected_metaped_parts()
                    };
                    if parts.is_empty() {
                        self.push_toast(
                            "Part Saver",
                            "No Parts Copied",
                            "Inspect or Copy a ped's clothes first before saving a preset.",
                            Duration::from_secs(3),
                            false,
                        );
                    } else {
                        let preset = trainer::SavedWardrobePartPreset {
                            name: val.to_owned(),
                            mp_type,
                            parts,
                        };
                        if let Ok(updated) = trainer::save_part_preset(&self.stuff_dir, preset) {
                            self.saved_part_presets = updated;
                            self.push_toast(
                                "Part Saver",
                                "Preset Saved",
                                &format!("Saved '{val}' to GotTwoApples/saved_outfits.json"),
                                Duration::from_secs(3),
                                true,
                            );
                        }
                    }
                }
            }
            TextPromptKind::LiveStatSearch => {
                self.live_stat_search = val.to_owned();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            TextPromptKind::MissionSearch => {
                self.mission_search = val.to_owned();
                self.rebuild_mission_filter();
                self.current_op = 0;
                self.clamp_selection(true);
                self.push_toast(
                    "Mission Search",
                    "Filter Updated",
                    if val.is_empty() { "Showing all missions." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::TattooSearch => {
                self.tattoo_search = val.to_owned();
                self.rebuild_tattoo_filter();
                self.current_op = 0;
                self.clamp_selection(true);
                self.push_toast(
                    "Tattoo Studio",
                    "Filter Updated",
                    if val.is_empty() { "Showing all tattoos." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::InventorySearch => {
                self.inventory_search = val.to_owned();
                self.rebuild_inventory_filter();
                self.current_op = 0;
                self.clamp_selection(true);
                self.push_toast(
                    "Inventory & Consumables",
                    "Filter Updated",
                    if val.is_empty() { "Showing all inventory items." } else { val },
                    Duration::from_secs(3),
                    false,
                );
            }
            TextPromptKind::SaveBookmarkName => {
                let pos = self.world.player_xyz.unwrap_or(self.custom_coords);
                let bm = trainer::TeleportBookmark {
                    name: val.to_owned(),
                    x: pos[0],
                    y: pos[1],
                    z: pos[2],
                    heading_deg: self.world.heading_deg,
                };
                match trainer::add_teleport_bookmark(&self.stuff_dir, bm) {
                    Ok(updated) => {
                        self.teleport_bookmarks = updated;
                        self.push_toast(
                            "Teleport Bookmarks",
                            "Spot Bookmarked",
                            &format!("Saved \"{val}\" ({:.1}, {:.1}, {:.1}) to teleports.json", pos[0], pos[1], pos[2]),
                            Duration::from_secs(4),
                            true,
                        );
                    }
                    Err(_) => {}
                }
            }
        }
    }

    /// Quick hotkeys usable even while GotTwoApples is closed (`Alt+H/V/T`).
    pub fn run_quick_hotkey(&mut self, code: u8) {
        if !self.cfg.quick_hotkeys {
            return;
        }
        let proxy = crate::is_proxy_mode();
        let has_trainer = !proxy || hook::is_installed();
        match code {
            0 if has_trainer => {
                // Alt+H: Instant Heal + Repair Vehicle!
                self.execute(Action::ReplenishPlayer, 0);
            }
            2 => {
                // Alt+V: Cycle Vision Hax Shader (100% universal across all DX12 games!)
                let next = (self.cfg.vision_preset + 1) % VISION_PRESETS.len();
                self.execute(Action::SelectVisionPreset(next), 0);
            }
            3 if has_trainer => {
                // Alt+T: Teleport Forward +5m
                self.execute(Action::TeleportForward, 0);
            }
            _ => return,
        }
        self.dirty = true;
    }

    /// Handles classic GotTwoApples Mouse Support (`Menu::bit_mouse`) in `1920x1080` canvas coords.
    /// Returns `true` when PlayStation (PS5 DualSense / PS4) prompt badges should be rendered
    /// (respecting `Settings -> Controller Prompts` override and auto-detected `BRIDGE.pad_kind`).
    pub fn use_playstation_glyphs(&self) -> bool {
        match self.cfg.controller_glyphs {
            1 => false,
            2 => true,
            _ => BRIDGE.pad_kind.load(Ordering::Relaxed) == 1,
        }
    }

    /// Snapshots current RAM/performance settings & safe cheats into a `StartupPreset`
    /// (strictly excluding Chaos Randomizer, Zombie Mode, and FreeCam for clean boot safety).
    pub fn capture_startup_preset(&self) -> StartupPreset {
        StartupPreset {
            lod_scale: self.lod_scale,
            ped_density: self.ped_density,
            veh_density: self.veh_density,
            disable_all_traffic: self.disable_all_traffic,
            disable_all_npcs: self.disable_all_npcs,
            weather_locked: self.engine_weather_locked,
            weather_id: if self.engine_weather_locked {
                self.engine_weather_id
            } else {
                -1
            },
            time_paused: self.time_paused,
            time_hour: if self.time_paused {
                self.time_hour
            } else {
                -1
            },
            time_minute: self.time_minute,
            cam_fov_deg: self.cam_fov_deg,
            vision_preset: self.cfg.vision_preset,
            player_invincible: self.player_invincible,
            player_never_wanted: self.player_never_wanted,
            player_inf_stamina: self.player_inf_stamina,
            player_no_ragdoll: self.player_no_ragdoll,
            disable_clone_key: self.disable_clone_key,
            disable_veh_tracker: self.disable_veh_tracker,
            wep_inf_ammo: self.wep_inf_ammo,
            wep_no_reload: self.wep_no_reload,
            veh_invincible: self.veh_invincible,
            player_super_run: self.player_super_run,
            player_super_jump: self.player_super_jump,
            player_scale: self.player_scale,
            body_height_cm: self.body_height_cm,
            rel_locked: self.rel_locked,
            temp_locked: self.temp_locked,
            temp_target_idx: self.temp_target_idx,
            temp_raw_score: self.temp_raw_score,
            reveal_full_map: self.cfg.reveal_full_map,
        }
    }

    /// Safely applies a `StartupPreset` (RAM/performance + safe cheats only; never Chaos/Zombie/FreeCam).
    pub fn apply_startup_preset(&mut self, p: &StartupPreset, from_boot: bool) {
        self.lod_scale = p.lod_scale.clamp(0.10, 3.00);
        let _ = hook::enqueue(MainThreadCmd::SetLodScale(self.lod_scale));

        self.disable_all_npcs = p.disable_all_npcs;
        self.disable_all_traffic = p.disable_all_traffic;
        self.ped_density = if self.disable_all_npcs {
            0.0
        } else {
            p.ped_density.clamp(0.0, 3.0)
        };
        self.veh_density = if self.disable_all_traffic {
            0.0
        } else {
            p.veh_density.clamp(0.0, 3.0)
        };
        self.decrease_peds = self.disable_all_npcs || self.ped_density < 0.5;
        self.decrease_vehs = self.disable_all_traffic || self.veh_density < 0.5;
        let _ = hook::enqueue(MainThreadCmd::SetPedDensity(self.ped_density));
        let _ = hook::enqueue(MainThreadCmd::SetVehDensity(self.veh_density));

        if p.weather_locked && p.weather_id >= 0 {
            self.engine_weather_id = p.weather_id;
            self.engine_weather_locked = true;
            let _ = hook::enqueue(MainThreadCmd::ForceWeather {
                prev: p.weather_id,
                next: p.weather_id,
                interp: 1.0,
                lock: true,
            });
        }
        if p.time_paused && p.time_hour >= 0 {
            self.time_hour = p.time_hour.clamp(0, 23);
            self.time_minute = p.time_minute.clamp(0, 59);
            self.time_paused = true;
            let _ = hook::enqueue(MainThreadCmd::SetClockTime {
                hour: self.time_hour,
                minute: self.time_minute,
                second: 0,
            });
            let _ = hook::enqueue(MainThreadCmd::SetClockPaused(true));
        }

        self.cam_fov_deg = if p.cam_fov_deg < 10.0 {
            0.0
        } else {
            p.cam_fov_deg.clamp(20.0, 115.0)
        };
        let _ = hook::enqueue(MainThreadCmd::SetCameraFov(self.cam_fov_deg));
        self.cfg.vision_preset = p.vision_preset.min(VISION_PRESETS.len().saturating_sub(1));

        self.player_invincible = p.player_invincible;
        self.player_never_wanted = p.player_never_wanted;
        if self.player_never_wanted {
            self.player_wanted_level = 0;
            let _ = hook::enqueue(MainThreadCmd::ClearWantedIfActive);
        }
        self.player_inf_stamina = p.player_inf_stamina;
        self.player_no_ragdoll = p.player_no_ragdoll;
        self.disable_clone_key = p.disable_clone_key;
        let _ = hook::enqueue(MainThreadCmd::SetDisableCloneKey(self.disable_clone_key));
        self.disable_veh_tracker = p.disable_veh_tracker;
        let _ = hook::enqueue(MainThreadCmd::SetDisableVehicleTracker(
            self.disable_veh_tracker,
        ));
        self.wep_inf_ammo = p.wep_inf_ammo;
        self.wep_no_reload = p.wep_no_reload;
        self.veh_invincible = p.veh_invincible;
        self.player_super_run = p.player_super_run;
        self.player_super_jump = p.player_super_jump;

        self.player_scale = p.player_scale.clamp(0.45, 2.00);
        if (self.player_scale - 1.0).abs() > 0.02 {
            let _ = hook::enqueue(MainThreadCmd::SetPlayerScale(self.player_scale));
        }
        self.body_height_cm = p.body_height_cm.clamp(120, 240);
        if self.body_height_cm != 180 {
            self.sync_body_and_nutrition(true);
        }
        self.rel_locked = p.rel_locked;
        if self.rel_locked {
            let _ = hook::enqueue(MainThreadCmd::SetRelationshipLock(true));
        }
        self.temp_target_idx = p.temp_target_idx.min(2);
        self.temp_raw_score = p.temp_raw_score.clamp(-1000.0, 1000.0);
        self.temp_locked = p.temp_locked;
        if self.temp_locked {
            let _ = hook::enqueue(MainThreadCmd::SetTemperamentLock {
                target: self.temp_target_idx,
                locked: true,
            });
        }
        if p.reveal_full_map {
            self.cfg.reveal_full_map = true;
            let _ = hook::enqueue(MainThreadCmd::SetRevealFullMap(true));
        }

        self.sync_hook_loops();
        self.sync_bridge();
        self.dirty = true;
        self.push_toast(
            "Startup Preset",
            if from_boot {
                "Startup Preset Applied"
            } else {
                "Preset Loaded"
            },
            &format!(
                "Applied LOD {:.2}x, Ped {:.2}x, Traffic {:.2}x & saved safe cheats",
                self.lod_scale, self.ped_density, self.veh_density
            ),
            Duration::from_secs(4),
            true,
        );
    }

    pub fn handle_mouse(
        &mut self,
        cx: i32,
        cy: i32,
        left_click: bool,
        right_click: bool,
        wheel_delta: i32,
    ) {
        if !self.is_open || !self.cfg.mouse_support {
            return;
        }
        if wheel_delta > 0 {
            self.nav_up(false);
        } else if wheel_delta < 0 {
            self.nav_down(false);
        }
        if right_click {
            self.nav_back(false);
            return;
        }

        // Gate hover selection strictly on >= 2px cursor delta so a stationary mouse cursor
        // parked over the menu never steals focus from D-Pad or keyboard arrow navigation!
        let moved = match self.last_mouse_pos {
            Some((lx, ly)) => (cx - lx).abs() >= 2 || (cy - ly).abs() >= 2,
            None => true,
        };
        if moved {
            self.last_mouse_pos = Some((cx, cy));
        }
        if !left_click && !moved {
            return;
        }

        let items = self.build_items();
        let total = items.len();
        if total == 0 {
            return;
        }
        let menu_w = 384i32;
        let menu_x = ((0.06 + self.cfg.menu_pos_x) * 1920.0).round() as i32;
        let list_y = ((0.159 + self.cfg.menu_pos_y) * 1080.0).round() as i32;
        let row_h = 38i32;

        let cur_1 = self.current_op + 1;
        let start_idx = if total <= MENU_MAXOP || cur_1 < MENU_SCROLLOP {
            0
        } else if cur_1 > total.saturating_sub(MENU_BETOP) {
            total.saturating_sub(MENU_MAXOP)
        } else {
            cur_1 - MENU_SCROLLOP
        };
        let end_idx = (start_idx + MENU_MAXOP).min(total);
        let vis_count = (end_idx - start_idx) as i32;

        if cx < menu_x || cx >= menu_x + menu_w || cy < list_y || cy >= list_y + vis_count * row_h {
            return;
        }
        let vis_i = ((cy - list_y) / row_h) as usize;
        let idx = start_idx + vis_i;
        if idx >= total || items[idx].is_break {
            return;
        }
        if self.current_op != idx {
            self.current_op = idx;
            self.dirty = true;
            self.sync_ghost_vehicle_preview();
        }
        if left_click {
            if matches!(items[idx].right, ItemRight::Slider { adjustable: true, .. }) {
                let dir = if cx < menu_x + menu_w - 75 { -1 } else { 1 };
                self.nav_left_right(dir, false);
            } else {
                self.nav_select(false);
            }
        }
    }

    pub fn push_toast(
        &mut self,
        sender: &str,
        subtitle: &str,
        body: &str,
        duration: Duration,
        play_chime: bool,
    ) {
        if !self.cfg.show_notifications {
            return;
        }
        if self.toasts.len() >= 3 {
            self.toasts.remove(0);
        }
        self.toasts.push(FeedToast {
            sender: sender.to_owned(),
            subtitle: subtitle.to_owned(),
            body: body.to_owned(),
            created_at: Instant::now(),
            duration,
        });
        if play_chime {
        }
        BRIDGE.overlay_active.store(true, Ordering::Release);
        self.dirty = true;
    }

    pub fn has_visible_hud(&self) -> bool {
        // Nothing of ours may be in the frames the photo studio captures.
        if hook::photo_booth_running() && !self.is_open {
            return false;
        }
        self.is_open
            || self.spooner_mode
            || self.text_prompt.is_some()
            || !self.toasts.is_empty()
            || self.cfg.display_fps
            || (self.cfg.profiler && self.cfg.profiler_on_screen)
            || self.cfg.display_telemetry
            || self.cfg.display_clock
            || self.cfg.display_analogue_clock
            || self.cfg.display_speedo
            || self.cfg.display_compass
            || self.cfg.display_xyzh
            || self.cfg.cinematic_bars
            || self.cfg.crosshair_style != 0
            || (self.coop_server_hud && crate::coop::is_active())
            || self.coop_traffic_debug
            || (self.coop_traffic_debug_markers && crate::coop::is_active())
    }

    /// Periodic animation tick (rainbow fader, toast expiration, world poll, speedo/heading, auto-save).
    /// Joins a dedicated server and remembers its address.
    fn coop_join_server(&mut self, addr: &str) {
        if addr.is_empty() {
            return;
        }
        match crate::coop::join_lobby(addr, &self.cfg.coop_player_name) {
            Ok(remote) => {
                if !addr.starts_with("127.0.0.1") {
                    self.cfg.coop_last_server = addr.to_owned();
                    let _ = self.cfg.save(&self.stuff_dir);
                }
                self.push_toast("Online", "Joining Server", &format!("Connecting to {remote}"), Duration::from_secs(4), true);
            }
            Err(e) => self.push_toast("Online", "Could Not Join", &e, Duration::from_secs(5), false),
        }
    }

    pub fn tick_animations(&mut self, now: Instant) {
        for msg in crate::coop::take_notices() {
            self.push_toast("Online", "Server", &msg, Duration::from_secs(6), false);
        }
        self.sync_wardrobe_view(now);
        let studio_running = hook::photo_booth_running();
        if self.photo_studio_was_running && !studio_running {
            let (done, failed, total) = hook::photo_booth_progress();
            let skipped = total.saturating_sub(done + failed);
            let mut msg = format!("{done} photographed");
            if failed > 0 {
                msg.push_str(&format!(", {failed} failed"));
            }
            if skipped > 0 {
                msg.push_str(&format!(", {skipped} left (run it again to continue)"));
            }
            super::gpu::mark_preview_cache_stale();
            self.push_toast("Photo Studio", "DONE", &msg, Duration::from_secs(8), true);
        }
        self.photo_studio_was_running = studio_running;
        if CATALOG_HAS_RESULTS.load(Ordering::Acquire) {
            self.drain_catalog_scan_results();
        }
        let mp_now = hook::active_player_metaped_type();
        if mp_now != self.last_observed_metaped_type {
            self.last_observed_metaped_type = mp_now;
            if self.wardrobe_gender_filter_idx == 0 {
                self.rebuild_wardrobe_item_filter();
            }
            if self.outfit_gender_filter_idx == 0 {
                self.rebuild_outfit_filter();
            }
        }
        for (title, sub, body) in crate::plugins::drain_notifications() {
            self.push_toast(&title, &sub, &body, Duration::from_secs(4), true);
        }
        for (title, sub, body) in crate::scripts::drain_script_toasts() {
            self.push_toast(&title, &sub, &body, Duration::from_secs(4), true);
        }
        let before = self.toasts.len();
        self.toasts.retain(|t| t.alpha(now) > 0.005);
        if self.toasts.len() != before || !self.toasts.is_empty() {
            self.dirty = true;
        }

        // Poll read-only live world telemetry at 4 Hz (250 ms) strictly when menu or HUD widgets need world data.
        let need_world = self.is_open
            || self.cfg.display_telemetry
            || self.cfg.display_speedo
            || self.cfg.display_compass
            || self.cfg.display_xyzh
            || self.cfg.display_clock
            || self.cfg.display_analogue_clock;
        if need_world && now.duration_since(self.last_world_poll) >= Duration::from_millis(250) {
            self.last_world_poll = now;
            let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
            if base != 0 && self.rvas.loaded {
                let mut w = trainer::poll_world_telemetry(base, &self.rvas);
                if let Some(pos) = w.player_xyz {
                    if let Some((prev, pt)) = self.prev_world_xyz {
                        let dt = now.duration_since(pt).as_secs_f32();
                        if dt > 0.02 && dt < 2.0 {
                            let dx = pos[0] - prev[0];
                            let dy = pos[1] - prev[1];
                            let dist = dx.hypot(dy);
                            if dist < 250.0 {
                                let raw_mps = dist / dt;
                                w.speed_mps = self.world.speed_mps * 0.45 + raw_mps * 0.55;
                                if w.forward_xy.is_none() {
                                    if dist > 0.15 {
                                        w.heading_deg = (dx.atan2(dy).to_degrees()).rem_euclid(360.0);
                                    } else {
                                        w.heading_deg = self.world.heading_deg;
                                    }
                                }
                            } else {
                                w.speed_mps = 0.0;
                                if w.forward_xy.is_none() {
                                    w.heading_deg = self.world.heading_deg;
                                }
                            }
                        } else {
                            w.speed_mps = self.world.speed_mps;
                            if w.forward_xy.is_none() {
                                w.heading_deg = self.world.heading_deg;
                            }
                        }
                    }
                    self.prev_world_xyz = Some((pos, now));
                }
                if let Some((h, m, _)) = w.clock_hms
                    && !self.time_sync_system
                {
                    self.time_hour = h;
                    self.time_minute = m;
                }
                self.time_paused = w.clock_paused;
                self.world = w;
                crate::plugins::update_world_snapshot(w.ped_ptr, w.current_veh_ptr, w.player_xyz);
                let hook_ready = hook::is_installed() && hook::tick_count() >= 15;
                if w.ped_ptr != 0 && hook_ready && !self.startup_preset_applied {
                    self.startup_preset_applied = true;
                    if self.cfg.startup_preset_auto_apply
                        && let Some(preset) = StartupPreset::load(&self.stuff_dir)
                    {
                        self.apply_startup_preset(&preset, true);
                    }
                }
                let allow_initial_scan = !hook::auto_install_env() || hook_ready;
                if w.ped_ptr != 0
                    && ((allow_initial_scan && !self.live_vehicles_scanned)
                        || (hook_ready && !self.live_vehicles_named))
                {
                    self.live_vehicles_named = hook_ready;
                    self.rescan_live_vehicles(true);
                }
                if w.ped_ptr != 0 && allow_initial_scan && !self.live_props_scanned {
                    self.rescan_live_props(true);
                }
                if w.ped_ptr != 0 && allow_initial_scan && !self.live_peds_scanned {
                    self.rescan_live_peds(true);
                }
                if !self.live_weathers_scanned {
                    self.rescan_live_weathers(true);
                }
                if w.ped_ptr != 0
                    && ((allow_initial_scan && !self.live_weapons_scanned)
                        || (hook_ready && !self.live_weapons_named))
                {
                    self.live_weapons_named = hook_ready;
                    self.rescan_live_weapons(true, false);
                }
                if w.ped_ptr != 0 && hook_ready && !self.live_attachments_scanned {
                    self.rescan_live_attachments(true);
                }
                let swap_seq = hook::player_skin_swap_seq();
                if swap_seq != self.seen_skin_swap_seq && w.ped_ptr != 0 && hook_ready {
                    self.seen_skin_swap_seq = swap_seq;
                    self.active_outfit_idx = 0;
                    self.live_outfits_scanned = false;
                }
                if w.ped_ptr != 0 && hook_ready && !self.live_outfits_scanned {
                    self.rescan_live_outfits(true);
                }
                let auto_wp_n = hook::auto_wp_teleports_count();
                if auto_wp_n != self.seen_auto_wp_count {
                    self.seen_auto_wp_count = auto_wp_n;
                    self.push_toast(
                        "Auto-Teleport",
                        "Warped To Waypoint",
                        "Automatically warped safely to your new map waypoint",
                        Duration::from_secs(3),
                        true,
                    );
                }
                self.dirty = true;
            }
        }

        // Periodic live Sync With System Time (every 5 seconds while enabled!)
        if self.time_sync_system && now.duration_since(self.last_clock_sync) >= Duration::from_secs(5) {
            self.last_clock_sync = now;
            let (h, m, s) = local_hms();
            self.time_hour = h;
            self.time_minute = m;
            self.push_live_clock_time(h, m, s);
        }

        if self.spooner_mode || self.text_prompt.is_some() {
            self.dirty = true;
        }

        // Throttled ~400 ms poll for the subtle top-left co-op server HUD:
        // checks cheap read-only pause/loading globals and refreshes ping/players/role.
        if self.coop_server_hud && crate::coop::is_active() {
            if now.duration_since(self.last_coop_hud_check) >= Duration::from_millis(400) {
                self.last_coop_hud_check = now;
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                let game_hidden = if base != 0 && self.rvas.loaded {
                    let paused = self.rvas.g_is_game_paused != 0
                        && trainer::safe_read::<u8>((base + self.rvas.g_is_game_paused) as usize)
                            .is_some_and(|v| v != 0);
                    let no_ped = self.rvas.local_player_ped != 0
                        && trainer::safe_read::<u64>((base + self.rvas.local_player_ped) as usize)
                            .is_some_and(|p| p <= 0x10000);
                    paused || no_ped
                } else {
                    false
                };
                if game_hidden != self.coop_hud_game_hidden {
                    self.coop_hud_game_hidden = game_hidden;
                    self.dirty = true;
                } else if !game_hidden {
                    self.dirty = true;
                }
            }
        } else if self.coop_hud_game_hidden {
            self.coop_hud_game_hidden = false;
        }

        // Refresh the Traffic Debug Overlay at ~4 Hz (250 ms) while toggled on, and keep 3D missing
        // traffic markers updating smoothly when enabled while connected.
        if self.coop_traffic_debug_markers && crate::coop::is_active() {
            self.dirty = true;
        } else if self.coop_traffic_debug
            && now.duration_since(self.last_traffic_debug_poll) >= Duration::from_millis(250)
        {
            self.last_traffic_debug_poll = now;
            self.dirty = true;
        }

        BRIDGE
            .overlay_active
            .store(self.has_visible_hud(), Ordering::Release);

        // Authentic GotTwoApples 20 ms Rainbow Fader (`TickRainbowFader` in Routine.cpp).
        if self.cfg.rainbow_mode
            && self.is_open
            && now.duration_since(self.last_rainbow_tick) >= Duration::from_millis(20)
        {
            self.last_rainbow_tick = now;
            self.rainbow_hue = (self.rainbow_hue + 1.8) % 360.0;
            let (r, g, b) = hsv_to_rgb(self.rainbow_hue, 0.92, 1.0);
            self.cfg.titlebox.r = r;
            self.cfg.titlebox.g = g;
            self.cfg.titlebox.b = b;
            self.dirty = true;
        }

        // Glare sweep animation while open + globe enabled (throttled to <= 6 Hz / 166 ms).
        if self.is_open
            && self.cfg.titlebox_globe
            && now.duration_since(self.last_glare_tick) >= Duration::from_millis(166)
        {
            self.last_glare_tick = now;
            self.dirty = true;
        }
        // Live HUD widget redraw cadence: 8 Hz (125 ms) for motion widgets, 4 Hz (250 ms) for FPS/Telemetry/Clock.
        let need_fast_hud = self.cfg.display_analogue_clock
            || self.cfg.display_speedo
            || self.cfg.display_compass
            || self.cfg.display_xyzh;
        let need_slow_hud = self.cfg.display_fps
            || self.cfg.display_telemetry
            || self.cfg.display_clock
            || (self.cfg.profiler && self.cfg.profiler_on_screen);
        if need_fast_hud || need_slow_hud {
            let hud_ms = if need_fast_hud { 125 } else { 250 };
            if now.duration_since(self.last_hud_tick) >= Duration::from_millis(hud_ms) {
                self.last_hud_tick = now;
                self.dirty = true;
            }
        }
        // Periodic config sync every 30s (matching `TickMenyooConfig` in Routine.cpp).
        if self.cfg.sync_with_config
            && now.duration_since(self.last_auto_save) >= Duration::from_secs(30)
        {
            self.last_auto_save = now;
            let _ = self.cfg.save(&self.stuff_dir);
        }
    }

    pub fn toggle_open(&mut self, via_controller: bool) {
        self.using_controller = via_controller;
        if self.is_open {
            self.close_menu();
        } else {
            self.open_menu();
        }
    }

    /// Immediately polls the recency-aware waypoint tracker and syncs cached HUD/submenu fields.
    fn refresh_active_waypoint_now(&mut self) {
        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
        if base == 0 || !self.rvas.loaded {
            return;
        }
        if let Some(sel) = trainer::read_active_waypoint_detailed(base, &self.rvas) {
            self.world.waypoint_xyz = Some(sel.pos);
            self.world.waypoint_source = Some(sel.source.label());
        } else {
            self.world.waypoint_xyz = None;
            self.world.waypoint_source = None;
        }
    }

    pub fn open_menu(&mut self) {
        self.is_open = true;
        self.current_sub = self.looc_sub;
        if self.current_sub == SubmenuId::MainMenu {
            self.current_op = 0;
        }
        self.clamp_selection(true);
        self.refresh_active_waypoint_now();
        self.first_open_done = true;
        self.sync_bridge();
        self.dirty = true;
    }

    pub fn close_menu(&mut self) {
        self.looc_sub = self.current_sub;
        self.is_open = false;
        self.last_mouse_pos = None;
        self.end_wardrobe_session();
        hook::set_wardrobe_camera(0);
        self.clear_ghost_vehicle_preview();
        self.sync_bridge();
        self.dirty = true;
    }

    /// Wardrobe: frames the camera on the character and tries on the item under the cursor after
    /// a short pause, like FiveM clothing stores.
    fn sync_wardrobe_view(&mut self, now: Instant) {
        let in_wardrobe = self.is_open
            && matches!(self.current_sub, SubmenuId::Wardrobe | SubmenuId::WardrobeCategory);
        let focus = if !in_wardrobe {
            0
        } else if self.current_sub == SubmenuId::WardrobeCategory {
            WARDROBE_CATEGORIES[self.wardrobe_cat % WARDROBE_CATEGORIES.len()].focus
        } else {
            3
        };
        hook::set_wardrobe_camera(focus);
        if !in_wardrobe || self.current_sub != SubmenuId::WardrobeCategory {
            self.end_wardrobe_session();
            return;
        }
        // Row 0 is "None"; rows 1.. are the category's items.
        let hovered = match self.current_op {
            0 => Some(WARDROBE_NONE_ROW),
            n => self.wardrobe_cat_items.get(n - 1).copied(),
        };
        match (hovered, self.wardrobe_hover) {
            (Some(row), Some((h, since))) if h == row => {
                if self.wardrobe_tried != Some(row) && now.duration_since(since) >= Duration::from_millis(300) {
                    let cat = self.wardrobe_cat as u8;
                    if row == WARDROBE_NONE_ROW {
                        let _ = hook::enqueue(MainThreadCmd::WardrobeFinish { cat, end: hook::WardrobeEnd::Nothing });
                    } else if let Some(it) = self.wardrobe_items_catalog.get(row) {
                        let _ = hook::enqueue(MainThreadCmd::WardrobePreview { cat, item_hash: it.item_hash });
                    }
                    self.wardrobe_tried = Some(row);
                }
            }
            (Some(row), _) => self.wardrobe_hover = Some((row, now)),
            (None, _) => self.wardrobe_hover = None,
        }
    }

    /// Leaving a Wardrobe category: keep what A picked, or put the old clothes back.
    fn end_wardrobe_session(&mut self) {
        self.wardrobe_hover = None;
        if !self.wardrobe_session {
            return;
        }
        self.wardrobe_session = false;
        let end = self.wardrobe_choice.take().unwrap_or(hook::WardrobeEnd::Restore);
        let untouched = end == hook::WardrobeEnd::Restore && self.wardrobe_tried.is_none();
        self.wardrobe_tried = None;
        if !untouched {
            let _ = hook::enqueue(MainThreadCmd::WardrobeFinish { cat: self.wardrobe_cat as u8, end });
        }
    }

    fn clear_ghost_vehicle_preview(&mut self) {
        if self.last_ghost_preview_hash64 != 0 || hook::wave8_status().ghost_active_veh_ptr != 0 {
            self.last_ghost_preview_hash64 = 0;
            let _ = hook::enqueue(MainThreadCmd::ClearGhostVehiclePreview);
        }
    }

    fn sync_ghost_vehicle_preview(&mut self) {
        if !self.is_open || !self.veh_ghost_preview || self.current_sub != SubmenuId::VehicleSpawner {
            self.clear_ghost_vehicle_preview();
            return;
        }
        let items = self.build_items();
        let desired = match items.get(self.current_op).map(|it| it.action) {
            Some(Action::SpawnLiveVehicle(idx)) => {
                self.live_vehicles.get(idx).map(|v| v.hash64).unwrap_or(0)
            }
            Some(Action::SpawnBuiltInVehicle(idx)) => self
                .rvas
                .builtin_vehicles
                .get(idx)
                .map(|v| v.hash64)
                .unwrap_or(0),
            _ => 0,
        };
        if desired != self.last_ghost_preview_hash64 {
            self.last_ghost_preview_hash64 = desired;
            if desired == 0 {
                let _ = hook::enqueue(MainThreadCmd::ClearGhostVehiclePreview);
            } else {
                let _ = hook::enqueue(MainThreadCmd::SetGhostPreviewTarget { hash64: desired });
            }
        }
    }

    pub fn nav_up(&mut self, via_controller: bool) {
        if self.text_prompt.is_some() || self.pending_rebind.is_some() {
            return;
        }
        self.using_controller = via_controller;
        let items = self.build_items();
        if items.is_empty() {
            return;
        }
        let n = items.len();
        for _ in 0..n {
            if self.current_op == 0 {
                self.current_op = n - 1;
            } else {
                self.current_op -= 1;
            }
            if !items[self.current_op].is_break {
                break;
            }
        }
        self.dirty = true;
        self.sync_ghost_vehicle_preview();
    }

    pub fn nav_down(&mut self, via_controller: bool) {
        if self.text_prompt.is_some() || self.pending_rebind.is_some() {
            return;
        }
        self.using_controller = via_controller;
        let items = self.build_items();
        if items.is_empty() {
            return;
        }
        let n = items.len();
        for _ in 0..n {
            self.current_op = (self.current_op + 1) % n;
            if !items[self.current_op].is_break {
                break;
            }
        }
        self.dirty = true;
        self.sync_ghost_vehicle_preview();
    }

    pub fn nav_back(&mut self, via_controller: bool) {
        if self.text_prompt.is_some() {
            self.handle_text_input(None, false, false, true);
            return;
        }
        if self.pending_rebind.is_some() {
            self.pending_rebind = None;
            BRIDGE.awaiting_rebind.store(false, Ordering::Relaxed);
            self.dirty = true;
            return;
        }
        self.using_controller = via_controller;
        if let Some((prev_sub, prev_op)) = self.stack.pop() {
            self.current_sub = prev_sub;
            self.current_op = prev_op;
            self.clamp_selection(true);
            self.sync_ghost_vehicle_preview();
            self.dirty = true;
        } else {
            self.close_menu();
        }
    }

    pub fn nav_select(&mut self, via_controller: bool) {
        if self.text_prompt.is_some() || self.pending_rebind.is_some() {
            return;
        }
        self.using_controller = via_controller;
        let items = self.build_items();
        let Some(item) = items.get(self.current_op) else {
            return;
        };
        if item.is_break {
            return;
        }
        let action = item.action;
        if matches!(action, Action::None) {
            return;
        }
        self.execute(action, 0);
        self.dirty = true;
    }

    pub fn nav_left_right(&mut self, dir: i32, via_controller: bool) {
        if self.text_prompt.is_some() || self.pending_rebind.is_some() {
            return;
        }
        self.using_controller = via_controller;
        let items = self.build_items();
        let Some(item) = items.get(self.current_op) else {
            return;
        };
        if !matches!(item.right, ItemRight::Slider { adjustable: true, .. }) {
            return;
        }
        self.execute(item.action, dir);
        self.dirty = true;
    }

    /// Stable action identifier used to match favorites across rebuilds and restarts.
    pub fn item_action_key(action: Action) -> String {
        format!("{action:?}")
    }

    /// Returns `true` when `item` in submenu `sub` can be starred/unstarred with Triangle / Y / F.
    pub fn item_is_favoritable(&self, sub: SubmenuId, item: &MenuItem) -> bool {
        if item.is_break {
            return false;
        }
        if sub == SubmenuId::Favorites {
            return !self.favorites.is_empty();
        }
        !matches!(item.action, Action::None | Action::OpenSub(SubmenuId::Favorites))
    }

    /// Returns `true` when `item` in submenu `sub` is currently in the user's Favorites list.
    pub fn is_item_favorited(&self, sub: SubmenuId, item: &MenuItem) -> bool {
        if item.is_break {
            return false;
        }
        if sub == SubmenuId::Favorites {
            return !self.favorites.is_empty();
        }
        let sub_key = sub.key_name();
        let action_key = Self::item_action_key(item.action);
        self.favorites
            .iter()
            .any(|f| f.sub_key == sub_key && f.action_key == action_key)
    }

    /// Stars or unstars the currently hovered item (`Triangle` / `Y` / `F`) and persists `favorites.json`.
    pub fn nav_favorite(&mut self, via_controller: bool) {
        if self.text_prompt.is_some() || self.pending_rebind.is_some() {
            return;
        }
        self.using_controller = via_controller;
        if self.current_sub == SubmenuId::Favorites {
            if self.current_op < self.favorites.len() {
                let removed = self.favorites.remove(self.current_op);
                let _ = save_favorites(&self.stuff_dir, &self.favorites);
                self.clamp_selection(false);
                self.push_toast(
                    "Favorites",
                    "Removed",
                    &format!("Removed \"{}\" from Favorites.", removed.label),
                    Duration::from_secs(2),
                    false,
                );
                self.dirty = true;
            }
            return;
        }
        let items = self.build_items();
        let Some(item) = items.get(self.current_op) else {
            return;
        };
        if !self.item_is_favoritable(self.current_sub, item) {
            return;
        }
        let sub_key = self.current_sub.key_name();
        let action_key = Self::item_action_key(item.action);
        let label = item.label.clone();
        if let Some(pos) = self
            .favorites
            .iter()
            .position(|f| f.sub_key == sub_key && f.action_key == action_key)
        {
            self.favorites.remove(pos);
            let _ = save_favorites(&self.stuff_dir, &self.favorites);
            self.push_toast(
                "Favorites",
                "Removed",
                &format!("Removed \"{label}\" from Favorites."),
                Duration::from_secs(2),
                false,
            );
        } else {
            self.favorites.push(FavoriteEntry {
                sub_key,
                action_key,
                label: label.clone(),
            });
            let _ = save_favorites(&self.stuff_dir, &self.favorites);
            self.push_toast(
                "Favorites",
                "Starred",
                &format!("Added \"{label}\" to Favorites."),
                Duration::from_secs(2),
                true,
            );
        }
        self.dirty = true;
    }

    /// Default boolean state for every `Toggle*` action (all unlisted toggles default to `false`).
    pub fn toggle_default_on(action: Action) -> bool {
        matches!(
            action,
            Action::ToggleBodyguardFollow
                | Action::TogglePedSpawnInvincible
                | Action::ToggleSpoonerDynamic
                | Action::ToggleSpoonerInvincible
                | Action::ToggleSpoonerBox
                | Action::SpoonerToggleSelectedCollision
                | Action::ToggleVehicleEngine
                | Action::ToggleVehEnginePower
                | Action::ToggleVehAlarm
                | Action::ToggleFpHidePed
                | Action::ToggleWaypointHotkey
                | Action::ToggleAnimLooped
                | Action::ToggleWardrobeStackMode
                | Action::ToggleDollyLoop
                | Action::ToggleKeepSpawnedVehicles
                | Action::ToggleClock24h
                | Action::ToggleShowNotifications
                | Action::ToggleStartupToast
                | Action::ToggleShowInstructional
                | Action::ToggleShowDescriptionBar
                | Action::ToggleQuickHotkeys
                | Action::ToggleMouseSupport
                | Action::ToggleCategoryBanners
                | Action::ToggleProxyLog
                | Action::ToggleDiscordRpc
                | Action::ToggleModernUi
                | Action::ToggleGravityGunProps
                | Action::ToggleCarLaunchRandom
                | Action::ToggleSyncConfig
                | Action::ToggleTitleboxGlobe
                | Action::ToggleCentreTitle
                | Action::ToggleCentreBreaks
                | Action::ToggleStartupPresetAutoApply
                | Action::ToggleKeepWeaponsOnSwap
                | Action::ToggleNpcAnimalAttackHotkey
                | Action::ToggleAnimalJump
                | Action::ToggleFreeCamMouseLook
                | Action::CoopToggleSyncWorld
                | Action::CoopToggleNametags
                | Action::CoopTogglePlayerBlips
                | Action::CoopToggleSyncRadio
                | Action::CoopToggleServerHud
                | Action::CoopToggleShareTraffic
        )
    }

    /// Returns `Some(is_modified)` for sliders, cyclers, and keybinds that support Reset-to-Default,
    /// or `None` for non-resettable sliders.
    pub fn slider_is_modified(&self, action: Action) -> Option<bool> {
        let def_cfg = MenyooConfig::default();
        let neq_f = |a: f32, b: f32| (a - b).abs() > 1e-3;
        Some(match action {
            Action::AdjustWantedLevel => self.player_wanted_level != 0,
            Action::AdjustNoclipSpeed => neq_f(self.noclip_speed, 1.0),
            Action::AdjustSuperRunSpeed => neq_f(self.cfg.super_run_mult, def_cfg.super_run_mult),
            Action::AdjustSuperJumpHeight => neq_f(self.cfg.super_jump_mult, def_cfg.super_jump_mult),
            Action::AdjustPlayerScale => neq_f(self.player_scale, 1.0),
            Action::AdjustPlayerAlpha => self.player_alpha != 255,
            Action::AdjustVehPowerMult => neq_f(self.veh_power_mult, 1.0),
            Action::AdjustVehGripMult => neq_f(self.veh_grip_mult, 1.0),
            Action::AdjustVehMaxSpeed => neq_f(self.veh_max_speed, 90.0),
            Action::AdjustVehSlamZ => neq_f(self.veh_slam_z, 0.0),
            Action::AdjustVehAlpha => self.veh_alpha != 255,
            Action::AdjustVehDirtLevel => neq_f(self.veh_dirt_level, 0.0),
            Action::AdjustVehGloss => neq_f(self.veh_gloss, 0.5),
            Action::AdjustVehFuelRate => neq_f(self.veh_fuel_rate, 1.0),
            Action::AdjustVehLightMult => neq_f(self.veh_light_mult, 1.0),
            Action::AdjustVehLightMode => self.veh_light_mode != 0,
            Action::AdjustVehGravity => self.veh_gravity_idx != 3,
            Action::AdjustVehTintParam => neq_f(self.veh_tint_param, 0.0),
            Action::AdjustAutoPilotSpeed => neq_f(self.autopilot_speed, 28.0),
            Action::CycleAutoPilotStyle => self.autopilot_style != 0,
            Action::AdjustWeaponDamage => neq_f(self.wep_damage_mult, 1.0),
            Action::AdjustEngineRapidFireMult => neq_f(self.wep_engine_rapid_fire_mult, 4.0),
            Action::AdjustWeaponSoot => neq_f(self.wep_soot, 0.0),
            Action::AdjustWeaponDirt => neq_f(self.wep_dirt, 0.0),
            Action::AdjustWeaponRust => neq_f(self.wep_rust, 0.0),
            Action::CycleFunGunMode => self.fun_gun_mode != 0,
            Action::CycleExplosionTag => self.explosion_tag_idx != 0,
            Action::AdjustGravityGunDist => neq_f(self.gravity_gun_dist, def_cfg.gravity_gun_dist),
            Action::AdjustGravityGunForce => neq_f(self.gravity_gun_force, def_cfg.gravity_gun_force),
            Action::AdjustCarLaunchSpeed => neq_f(self.car_launch_speed, def_cfg.car_launch_speed),
            Action::AdjustWorldGravity => neq_f(self.world_gravity, 1.0),
            Action::AdjustPedDensity => neq_f(self.ped_density, 1.0),
            Action::AdjustVehDensity => neq_f(self.veh_density, 1.0),
            Action::AdjustLodScale => neq_f(self.lod_scale, 1.0),
            Action::AdjustWorldTimeScale => neq_f(self.world_time_scale, 1.0),
            Action::CycleDayCycleSpeed => self.clock_speed_idx != 0,
            Action::AdjustWeatherIntensity => neq_f(self.weather_intensity, 0.5),
            Action::AdjustWaterPlaneZ => neq_f(self.water_plane_z, 0.45),
            Action::AdjustSeaLevelOffset => neq_f(self.sea_level_offset, 0.0),
            Action::CycleWaterSeaState => self.water_sea_state_idx != 0,
            Action::AdjustCameraFov => neq_f(self.cam_fov_deg, 0.0),
            Action::AdjustCamRollDeg => neq_f(self.cam_roll_deg, 0.0),
            Action::AdjustDollySegSecs => neq_f(self.dolly_seg_secs, 3.0),
            Action::AdjustFpFov => neq_f(self.fp_fov_deg, 82.0),
            Action::AdjustFpEyeZ => neq_f(self.fp_eye_z, 0.66),
            Action::AdjustFpFwdOff => neq_f(self.fp_fwd_off, 0.14),
            Action::CycleFpVehMode => self.fp_veh_mode != 0,
            Action::AdjustFreeCamMouseSens => neq_f(self.cfg.freecam_mouse_sens, 1.0),
            Action::AdjustVisionStrength => neq_f(self.cfg.vision_strength, def_cfg.vision_strength),
            Action::AdjustVisionExposure => neq_f(self.cfg.vision_exposure, def_cfg.vision_exposure),
            Action::AdjustVisionContrast => neq_f(self.cfg.vision_contrast, def_cfg.vision_contrast),
            Action::AdjustVisionSaturation => neq_f(self.cfg.vision_saturation, def_cfg.vision_saturation),
            Action::AdjustBodyFat => neq_f(self.body_fat, 0.0),
            Action::AdjustBodyMuscle => neq_f(self.body_muscle, 0.0),
            Action::AdjustBodyPhysiqueScale => neq_f(self.body_physique_scale, 1.0),
            Action::AdjustGymFatLevel => self.gym_fat_level != 3,
            Action::AdjustAppearanceVariant => self.appearance_variant_idx != 0,
            Action::CycleMovementClipSet => self.movement_clipset_style != 0,
            Action::AdjustMenuPosX => neq_f(self.cfg.menu_pos_x, def_cfg.menu_pos_x),
            Action::AdjustMenuPosY => neq_f(self.cfg.menu_pos_y, def_cfg.menu_pos_y),
            Action::CycleOpenKey => self.cfg.open_key_vk != def_cfg.open_key_vk,
            Action::CycleFpsCap => self.cfg.fps_cap_idx != def_cfg.fps_cap_idx,
            Action::CycleCrosshair => self.cfg.crosshair_style != def_cfg.crosshair_style,
            Action::CycleControllerGlyphs => self.cfg.controller_glyphs != def_cfg.controller_glyphs,
            Action::CycleMenuLanguage => !self.cfg.language.eq_ignore_ascii_case("en"),
            Action::RebindFreeCam(slot) => {
                let def_vk = match slot {
                    0 => def_cfg.freecam_fwd_vk,
                    1 => def_cfg.freecam_back_vk,
                    2 => def_cfg.freecam_left_vk,
                    3 => def_cfg.freecam_right_vk,
                    4 => def_cfg.freecam_up_vk,
                    5 => def_cfg.freecam_down_vk,
                    6 => def_cfg.freecam_turbo_vk,
                    7 => def_cfg.freecam_toggle_vk,
                    _ => return None,
                };
                self.freecam_vk(slot) != def_vk
            }
            _ => return None,
        })
    }

    /// Returns `true` when pressing Square / X / R on `item` can reset it back to a default value.
    pub fn item_is_resettable(&self, item: &MenuItem) -> bool {
        if item.is_break {
            return false;
        }
        match item.right {
            ItemRight::ToggleGlobe(_) => true,
            ItemRight::Slider { adjustable: true, .. } => self.slider_is_modified(item.action).is_some(),
            _ => false,
        }
    }

    /// Returns `true` when `item` is currently changed from its default value.
    pub fn item_is_modified(&self, item: &MenuItem) -> bool {
        if item.is_break {
            return false;
        }
        match item.right {
            ItemRight::ToggleGlobe(on) => on != Self::toggle_default_on(item.action),
            ItemRight::Slider { adjustable: true, .. } => {
                self.slider_is_modified(item.action).unwrap_or(false)
            }
            _ => false,
        }
    }

    /// Resets a slider/cycler/keybind action back to its default value and syncs live hooks/config.
    /// Returns `Some(true)` if changed, `Some(false)` if already default, `None` if unsupported.
    fn reset_slider_to_default(&mut self, action: Action) -> Option<bool> {
        let was_mod = self.slider_is_modified(action)?;
        if !was_mod {
            return Some(false);
        }
        let def_cfg = MenyooConfig::default();
        let mut save_cfg = false;
        match action {
            Action::AdjustWantedLevel => {
                self.player_wanted_level = 0;
                let _ = hook::enqueue(MainThreadCmd::SetWantedLevel(0));
            }
            Action::AdjustNoclipSpeed => {
                self.noclip_speed = 1.0;
                self.sync_hook_loops();
            }
            Action::AdjustSuperRunSpeed => {
                self.cfg.super_run_mult = def_cfg.super_run_mult;
                hook::set_super_run_mult(self.cfg.super_run_mult);
                save_cfg = true;
            }
            Action::AdjustSuperJumpHeight => {
                self.cfg.super_jump_mult = def_cfg.super_jump_mult;
                hook::set_super_jump_mult(self.cfg.super_jump_mult);
                save_cfg = true;
            }
            Action::AdjustPlayerScale => {
                self.player_scale = 1.0;
                let _ = hook::enqueue(MainThreadCmd::SetPlayerScale(1.0));
            }
            Action::AdjustPlayerAlpha => {
                self.player_alpha = 255;
                let _ = hook::enqueue(MainThreadCmd::SetPlayerAlpha(255));
            }
            Action::AdjustVehPowerMult => {
                self.veh_power_mult = 1.0;
                self.sync_hook_loops();
            }
            Action::AdjustVehGripMult => {
                self.veh_grip_mult = 1.0;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGripMult(1.0));
            }
            Action::AdjustVehMaxSpeed => {
                self.veh_max_speed = 90.0;
                self.sync_hook_loops();
            }
            Action::AdjustVehSlamZ => {
                self.veh_slam_z = 0.0;
                self.sync_hook_loops();
            }
            Action::AdjustVehAlpha => {
                self.veh_alpha = 255;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleAlpha(255));
            }
            Action::AdjustVehDirtLevel => {
                self.veh_dirt_level = 0.0;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleDirtLevel(0.0));
            }
            Action::AdjustVehGloss => {
                self.veh_gloss = 0.5;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGloss(0.5));
            }
            Action::AdjustVehFuelRate => {
                self.veh_fuel_rate = 1.0;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleFuelRate(1.0));
            }
            Action::AdjustVehLightMult => {
                self.veh_light_mult = 1.0;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleLightMult(1.0));
            }
            Action::AdjustVehLightMode => {
                self.veh_light_mode = 0;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleLightMode(0));
            }
            Action::AdjustVehGravity => {
                self.veh_gravity_idx = 3;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGravityFloat(9.8));
            }
            Action::AdjustVehTintParam => {
                self.veh_tint_param = 0.0;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTintParam(0.0));
            }
            Action::AdjustAutoPilotSpeed => {
                self.autopilot_speed = 28.0;
                self.sync_hook_loops();
            }
            Action::CycleAutoPilotStyle => {
                self.autopilot_style = 0;
                self.sync_hook_loops();
            }
            Action::AdjustWeaponDamage => {
                self.wep_damage_mult = 1.0;
                self.sync_hook_loops();
            }
            Action::AdjustEngineRapidFireMult => {
                self.wep_engine_rapid_fire_mult = 4.0;
                if self.wep_engine_rapid_fire {
                    let _ = hook::enqueue(MainThreadCmd::SetRapidFire {
                        enabled: true,
                        mult: 4.0,
                    });
                }
            }
            Action::AdjustWeaponSoot => {
                self.wep_soot = 0.0;
                let _ = hook::enqueue(MainThreadCmd::SetWeaponWearChannels {
                    soot: self.wep_soot,
                    dirt: self.wep_dirt,
                    rust: self.wep_rust,
                });
            }
            Action::AdjustWeaponDirt => {
                self.wep_dirt = 0.0;
                let _ = hook::enqueue(MainThreadCmd::SetWeaponWearChannels {
                    soot: self.wep_soot,
                    dirt: self.wep_dirt,
                    rust: self.wep_rust,
                });
            }
            Action::AdjustWeaponRust => {
                self.wep_rust = 0.0;
                let _ = hook::enqueue(MainThreadCmd::SetWeaponWearChannels {
                    soot: self.wep_soot,
                    dirt: self.wep_dirt,
                    rust: self.wep_rust,
                });
            }
            Action::CycleFunGunMode => {
                self.fun_gun_mode = 0;
                self.sync_hook_loops();
            }
            Action::CycleExplosionTag => {
                self.explosion_tag_idx = 0;
                self.sync_hook_loops();
            }
            Action::AdjustGravityGunDist => {
                self.gravity_gun_dist = def_cfg.gravity_gun_dist;
                self.cfg.gravity_gun_dist = def_cfg.gravity_gun_dist;
                hook::set_gravity_gun_params(
                    self.gravity_gun_dist,
                    self.gravity_gun_force,
                    self.gravity_gun_include_props,
                );
                save_cfg = true;
            }
            Action::AdjustGravityGunForce => {
                self.gravity_gun_force = def_cfg.gravity_gun_force;
                self.cfg.gravity_gun_force = def_cfg.gravity_gun_force;
                hook::set_gravity_gun_params(
                    self.gravity_gun_dist,
                    self.gravity_gun_force,
                    self.gravity_gun_include_props,
                );
                save_cfg = true;
            }
            Action::AdjustCarLaunchSpeed => {
                self.car_launch_speed = def_cfg.car_launch_speed;
                self.cfg.car_launch_speed = def_cfg.car_launch_speed;
                hook::set_car_launch_params(self.car_launch_speed, self.car_launch_random, 0);
                save_cfg = true;
            }
            Action::AdjustWorldGravity => {
                self.execute(Action::ResetWorldGravity, 0);
            }
            Action::AdjustPedDensity => {
                self.ped_density = 1.0;
                self.cfg.ped_density = 1.0;
                self.decrease_peds = false;
                self.disable_all_npcs = false;
                self.cfg.disable_all_npcs = false;
                let _ = hook::enqueue(MainThreadCmd::SetPedDensity(1.0));
                self.sync_hook_loops();
                save_cfg = true;
            }
            Action::AdjustVehDensity => {
                self.veh_density = 1.0;
                self.cfg.veh_density = 1.0;
                self.decrease_vehs = false;
                self.disable_all_traffic = false;
                self.cfg.disable_all_traffic = false;
                let _ = hook::enqueue(MainThreadCmd::SetVehDensity(1.0));
                self.sync_hook_loops();
                save_cfg = true;
            }
            Action::AdjustLodScale => {
                self.lod_scale = 1.0;
                let _ = hook::enqueue(MainThreadCmd::SetLodScale(1.0));
            }
            Action::AdjustWorldTimeScale => {
                self.world_time_scale = 1.0;
                let _ = hook::enqueue(MainThreadCmd::SetTimeScale(1.0));
            }
            Action::CycleDayCycleSpeed => {
                self.clock_speed_idx = 0;
                let _ = hook::enqueue(MainThreadCmd::SetClockMsPerMinute(2000));
            }
            Action::AdjustWeatherIntensity => {
                self.weather_intensity = 0.5;
                let _ = hook::enqueue(MainThreadCmd::SetWeatherIntensity(0.5));
            }
            Action::AdjustWaterPlaneZ => {
                self.water_plane_z = 0.45;
                self.sync_hook_loops();
            }
            Action::AdjustSeaLevelOffset => {
                self.sea_level_offset = 0.0;
                let _ = hook::enqueue(MainThreadCmd::SetSeaLevelOffset(0.0));
            }
            Action::CycleWaterSeaState => {
                self.water_sea_state_idx = 0;
                let _ = hook::enqueue(MainThreadCmd::SetWaterSeaState(0));
            }
            Action::AdjustCameraFov => {
                self.execute(Action::ResetCameraFov, 0);
            }
            Action::AdjustCamRollDeg => {
                self.execute(Action::ResetCamRollDeg, 0);
            }
            Action::AdjustDollySegSecs => {
                self.dolly_seg_secs = 3.0;
                if hook::wave9_status().dolly_playing {
                    let _ = hook::enqueue(MainThreadCmd::DollySetPlaying {
                        playing: true,
                        looped: self.dolly_looped,
                        seg_secs: self.dolly_seg_secs,
                    });
                }
            }
            Action::AdjustFpFov => {
                self.fp_fov_deg = 82.0;
                self.sync_hook_loops();
            }
            Action::AdjustFpEyeZ => {
                self.fp_eye_z = 0.66;
                self.sync_hook_loops();
            }
            Action::AdjustFpFwdOff => {
                self.fp_fwd_off = 0.14;
                self.sync_hook_loops();
            }
            Action::CycleFpVehMode => {
                self.fp_veh_mode = 0;
                self.sync_hook_loops();
            }
            Action::AdjustFreeCamMouseSens => {
                self.cfg.freecam_mouse_sens = 1.0;
                hook::set_freecam_mouse_look(self.cfg.freecam_mouse_look, 1.0);
                save_cfg = true;
            }
            Action::AdjustVisionStrength => {
                self.cfg.vision_strength = def_cfg.vision_strength;
                self.sync_bridge();
                save_cfg = true;
            }
            Action::AdjustVisionExposure => {
                self.cfg.vision_exposure = def_cfg.vision_exposure;
                self.sync_bridge();
                save_cfg = true;
            }
            Action::AdjustVisionContrast => {
                self.cfg.vision_contrast = def_cfg.vision_contrast;
                self.sync_bridge();
                save_cfg = true;
            }
            Action::AdjustVisionSaturation => {
                self.cfg.vision_saturation = def_cfg.vision_saturation;
                self.sync_bridge();
                save_cfg = true;
            }
            Action::AdjustBodyFat => {
                self.body_fat = 0.0;
                let _ = hook::enqueue(MainThreadCmd::ApplyBodyFatMuscle {
                    fat: self.body_fat,
                    muscle: self.body_muscle,
                });
            }
            Action::AdjustBodyMuscle => {
                self.body_muscle = 0.0;
                let _ = hook::enqueue(MainThreadCmd::ApplyBodyFatMuscle {
                    fat: self.body_fat,
                    muscle: self.body_muscle,
                });
            }
            Action::AdjustBodyPhysiqueScale => {
                self.body_physique_scale = 1.0;
                let _ = hook::enqueue(MainThreadCmd::SetPedPhysiqueScale(1.0));
            }
            Action::AdjustGymFatLevel => {
                self.gym_fat_level = 3;
                let (fat_w, _, _, _) =
                    hook::map_gym_level_to_morph(self.gym_fat_level, self.strength_level);
                self.body_fat = fat_w;
                let _ = hook::enqueue(MainThreadCmd::SetGymFitnessLevels {
                    fat_lvl: self.gym_fat_level,
                    muscle_lvl: self.strength_level,
                    cardio_lvl: self.cardio_level,
                    focus_lvl: self.focus_level,
                    sync_body: true,
                });
            }
            Action::AdjustAppearanceVariant => {
                self.appearance_variant_idx = 0;
            }
            Action::CycleMovementClipSet => {
                self.movement_clipset_style = 0;
                let _ = hook::enqueue(MainThreadCmd::SetMovementClipSetStyle(0));
            }
            Action::AdjustMenuPosX => {
                self.cfg.menu_pos_x = def_cfg.menu_pos_x;
                save_cfg = true;
            }
            Action::AdjustMenuPosY => {
                self.cfg.menu_pos_y = def_cfg.menu_pos_y;
                save_cfg = true;
            }
            Action::CycleOpenKey => {
                self.cfg.open_key_vk = def_cfg.open_key_vk;
                self.sync_bridge();
                save_cfg = true;
            }
            Action::CycleFpsCap => {
                self.cfg.fps_cap_idx = def_cfg.fps_cap_idx;
                self.sync_bridge();
                save_cfg = true;
            }
            Action::CycleCrosshair => {
                self.cfg.crosshair_style = def_cfg.crosshair_style;
                save_cfg = true;
            }
            Action::CycleControllerGlyphs => {
                self.cfg.controller_glyphs = def_cfg.controller_glyphs;
                save_cfg = true;
            }
            Action::CycleMenuLanguage => {
                self.cfg.language = "en".to_owned();
                let _ = crate::i18n::set_language("en");
                save_cfg = true;
            }
            Action::RebindFreeCam(slot) => {
                let def_vk = match slot {
                    0 => def_cfg.freecam_fwd_vk,
                    1 => def_cfg.freecam_back_vk,
                    2 => def_cfg.freecam_left_vk,
                    3 => def_cfg.freecam_right_vk,
                    4 => def_cfg.freecam_up_vk,
                    5 => def_cfg.freecam_down_vk,
                    6 => def_cfg.freecam_turbo_vk,
                    7 => def_cfg.freecam_toggle_vk,
                    _ => return None,
                };
                self.set_freecam_vk(slot, def_vk);
                self.sync_bridge();
                save_cfg = true;
            }
            _ => return None,
        }
        if save_cfg && self.cfg.sync_with_config {
            let _ = self.cfg.save(&self.stuff_dir);
        }
        Some(true)
    }

    /// Restores the currently hovered toggle, slider, cycler, or keybind back to default (`Square` / `X` / `R`).
    pub fn nav_reset_default(&mut self, via_controller: bool) {
        if self.text_prompt.is_some() || self.pending_rebind.is_some() {
            return;
        }
        self.using_controller = via_controller;
        let items = self.build_items();
        let Some(item) = items.get(self.current_op) else {
            return;
        };
        if item.is_break {
            return;
        }
        let label = item.label.clone();
        let action = item.action;
        match item.right {
            ItemRight::ToggleGlobe(on) => {
                let default_on = Self::toggle_default_on(action);
                if on != default_on {
                    self.execute(action, 0);
                    if self.cfg.sync_with_config {
                        let _ = self.cfg.save(&self.stuff_dir);
                    }
                    self.push_toast(
                        "Reset Default",
                        &label,
                        if default_on {
                            "Restored back to default (ON)."
                        } else {
                            "Restored back to default (OFF)."
                        },
                        Duration::from_secs(2),
                        true,
                    );
                } else {
                    self.push_toast(
                        "Reset Default",
                        &label,
                        "Already at default.",
                        Duration::from_secs(2),
                        false,
                    );
                }
                self.dirty = true;
            }
            ItemRight::Slider { adjustable: true, .. } => {
                if let Some(changed) = self.reset_slider_to_default(action) {
                    self.push_toast(
                        "Reset Default",
                        &label,
                        if changed {
                            "Restored back to default."
                        } else {
                            "Already at default."
                        },
                        Duration::from_secs(2),
                        changed,
                    );
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    fn enter_sub(&mut self, next: SubmenuId) {
        if self.stack.len() < 100 {
            self.stack.push((self.current_sub, self.current_op));
        }
        self.current_sub = next;
        self.current_op = 0;
        if matches!(next, SubmenuId::TeleportOptions | SubmenuId::WaypointManager) {
            self.refresh_active_waypoint_now();
        }
        if next == SubmenuId::Wardrobe {
            let mp = self.effective_active_metaped_type();
            self.wardrobe_cat_counts = WARDROBE_CATEGORIES
                .iter()
                .map(|cat| wardrobe_category_items(&self.wardrobe_items_catalog, cat, mp).len())
                .collect();
        }
        if next == SubmenuId::CashEditor {
            let _ = hook::enqueue(MainThreadCmd::RefreshCashBalances);
        } else if next == SubmenuId::BodyProfiles {
            if hook::wave4_status().stats_scanned == 0 {
                let _ = hook::enqueue(MainThreadCmd::ScanLiveStats);
            }
            let _ = hook::enqueue(MainThreadCmd::RefreshWave6Status);
        } else if next == SubmenuId::LiveStatsBrowser && hook::wave4_status().stats_scanned == 0 {
            let _ = hook::enqueue(MainThreadCmd::ScanLiveStats);
        } else if next == SubmenuId::BodyMorphs {
            if self.body_morph_catalog.is_empty() && crate::names::wave6_stats().0 > 0 {
                self.refresh_wave6_catalogs();
            }
        } else if next == SubmenuId::TattooStudio {
            if self.tattoo_catalog.is_empty() && crate::names::wave6_stats().1 > 0 {
                self.refresh_wave6_catalogs();
            }
        } else if next == SubmenuId::VehicleOptions {
            let _ = hook::enqueue(MainThreadCmd::RefreshWave6Status);
            let _ = hook::enqueue(MainThreadCmd::RefreshVehicleTrackerStatus);
        } else if next == SubmenuId::WardrobeOutfits || next == SubmenuId::WardrobeItemsBrowser {
            let _ = hook::enqueue(MainThreadCmd::RefreshActivePedMetaType);
        } else if next == SubmenuId::SavedOutfits {
            let _ = hook::enqueue(MainThreadCmd::RefreshActivePedMetaType);
            let _ = hook::enqueue(MainThreadCmd::InspectEquippedMetaPedParts {
                nearest_npc: false,
            });
            self.saved_outfits = trainer::list_saved_outfits(&self.stuff_dir);
        } else if next == SubmenuId::SavedVehicles {
            self.saved_vehicles = trainer::list_saved_vehicles(&self.stuff_dir);
        } else if next == SubmenuId::VehicleLscMods {
            let _ = hook::enqueue(MainThreadCmd::ScanVehicleLscMods);
        } else if next == SubmenuId::SpoonerMaps {
            self.spooner_maps = trainer::list_spooner_maps(&self.stuff_dir);
        } else if next == SubmenuId::Scripts {
            let _ = crate::scripts::reload_scripts();
        } else if next == SubmenuId::TeleportBookmarks {
            self.teleport_bookmarks = trainer::load_teleport_bookmarks(&self.stuff_dir);
            if self.atlas_locations.is_empty() && crate::names::location_count() > 0 {
                self.refresh_wave9_catalogs();
            }
        } else if next == SubmenuId::InventoryItems {
            if self.inventory_catalog.is_empty() && crate::names::inventory_item_count() > 0 {
                self.refresh_wave8_catalogs();
            }
        } else if next == SubmenuId::NpcWeaponAssign && self.live_weapons.is_empty() {
            self.rescan_live_weapons(true, false);
        } else if next == SubmenuId::MissionLauncher {
            if self.mission_catalog.is_empty() && crate::names::mission_count() > 0 {
                self.refresh_wave5_catalogs();
            }
            let _ = hook::enqueue(MainThreadCmd::RefreshWave6Status);
        } else if next == SubmenuId::ChaosRandomizer {
            if self.mission_catalog.is_empty() && crate::names::mission_count() > 0 {
                self.refresh_wave5_catalogs();
            }
            if self.live_vehicles.is_empty() {
                self.rescan_live_vehicles(true);
            }
            if self.live_weapons.is_empty() {
                self.rescan_live_weapons(true, false);
            }
            self.sync_chaos_catalogs();
            let _ = hook::enqueue(MainThreadCmd::PollMissionActiveStatus);
        }
        self.clamp_selection(true);
        self.sync_ghost_vehicle_preview();
    }

    fn clamp_selection(&mut self, forward: bool) {
        let items = self.build_items();
        if items.is_empty() {
            self.current_op = 0;
            return;
        }
        if self.current_op >= items.len() {
            self.current_op = items.len() - 1;
        }
        if items[self.current_op].is_break {
            let n = items.len();
            for _ in 0..n {
                self.current_op = if forward {
                    (self.current_op + 1) % n
                } else if self.current_op == 0 {
                    n - 1
                } else {
                    self.current_op - 1
                };
                if !items[self.current_op].is_break {
                    break;
                }
            }
        }
    }

    pub fn current_title(&self) -> String {
        match self.current_sub {
            SubmenuId::MainMenu => "GOTTWOAPPLES".into(),
            SubmenuId::Favorites => "Favorites".into(),
            SubmenuId::Players => "Players".into(),
            SubmenuId::PlayerOptions => "Player Options".into(),
            SubmenuId::InventoryItems => "Inventory & Consumables".into(),
            SubmenuId::SurvivalCores => "Survival & Cores".into(),
            SubmenuId::CashEditor => "Cash & Bank".into(),
            SubmenuId::Wardrobe => "Wardrobe".into(),
            SubmenuId::WardrobeCategory => WARDROBE_CATEGORIES[self.wardrobe_cat % WARDROBE_CATEGORIES.len()].label.into(),
            SubmenuId::WardrobeOutfits => "Outfits & More".into(),
            SubmenuId::SavedOutfits => "Saved Outfits".into(),
            SubmenuId::WardrobePartTransfer => "Wardrobe Part Transfer".into(),
            SubmenuId::WardrobeItemsBrowser => "Clothing, Hair & Accessories".into(),
            SubmenuId::TattooStudio => "Tattoo Studio".into(),
            SubmenuId::PlayerModelChanger => "Skin / Model Changer".into(),
            SubmenuId::PlayAsAnimals => "Play As Animals".into(),
            SubmenuId::PlayerBodyPhysique => "Body, Fat & Muscle".into(),
            SubmenuId::BodyProfiles => "Body, Nutrition & Profiles".into(),
            SubmenuId::BodyMorphs => "Granular Body Morphs".into(),
            SubmenuId::LiveStatsBrowser => "Engine Stats".into(),
            SubmenuId::PlayerAnimations => "Animations & Stances".into(),
            SubmenuId::AnimationPlayer => "Animation Player".into(),
            SubmenuId::PlayerProofs => "Damage Proofs".into(),
            SubmenuId::PedSpawner => "Peds, Squad & AI".into(),
            SubmenuId::NpcWeaponAssign => "NPC Weapons & Combat".into(),
            SubmenuId::PlayerControls => "First-Person & Camera".into(),
            SubmenuId::VehicleOptions => "Vehicle Options".into(),
            SubmenuId::VehicleTechSystems => "Vehicle Tech Systems".into(),
            SubmenuId::VehicleSpawner => "Vehicle Spawner".into(),
            SubmenuId::VehicleCustoms => "Customs".into(),
            SubmenuId::VehicleLscMods => "Dynamic LSC Vehicle Mods".into(),
            SubmenuId::VehicleTuningIds => "Tuning & Mod IDs".into(),
            SubmenuId::VehicleExtras => "Extras (1-13)".into(),
            SubmenuId::VehicleDoors => "Vehicle Doors".into(),
            SubmenuId::SavedVehicles => "Saved Vehicles".into(),
            SubmenuId::TeleportOptions => "Teleport & Waypoints".into(),
            SubmenuId::WaypointManager => "Waypoint Manager & GPS".into(),
            SubmenuId::WaypointLandmarks => "Drop Waypoint: Landmarks".into(),
            SubmenuId::WaypointFavourites => "Drop Waypoint: Favourites".into(),
            SubmenuId::TeleportMetro => "Metro Landmarks".into(),
            SubmenuId::TeleportCustomCoords => "Custom Coordinates".into(),
            SubmenuId::TeleportFavourites => "Favourites".into(),
            SubmenuId::TeleportBookmarks => "Bookmarks & World Atlas".into(),
            SubmenuId::WeaponOptions => "Weapon Options".into(),
            SubmenuId::WeaponAttachments => "Weapon Attachments".into(),
            SubmenuId::GravityGun => "Gravity Gun".into(),
            SubmenuId::VehicleLaunchGun => "Vehicle Launch Gun".into(),
            SubmenuId::WeatherLighting => "Weather Options".into(),
            SubmenuId::TimeOptions => "Time Options".into(),
            SubmenuId::ObjectSpooner => "Object Spooner".into(),
            SubmenuId::SpoonerDatabase => "Spooner Entity DB".into(),
            SubmenuId::SpoonerSettings => "Spooner Settings".into(),
            SubmenuId::SpoonerScenes => "Saved Spooner Scenes".into(),
            SubmenuId::SpoonerMaps => "Stunt Maps & Builds".into(),
            SubmenuId::MiscOptions => "World".into(),
            SubmenuId::FunChaos => "Fun & Chaos".into(),
            SubmenuId::Testing => "Testing".into(),
            SubmenuId::TestingPlayer => "Testing: Player".into(),
            SubmenuId::TestingVehicles => "Testing: Vehicles".into(),
            SubmenuId::TestingWeapons => "Testing: Weapons".into(),
            SubmenuId::TestingCamera => "Testing: Camera".into(),
            SubmenuId::TestingWorld => "Testing: World".into(),
            SubmenuId::Rainbomizer => "TRUE Rainbomizer".into(),
            SubmenuId::WaterSeaLevel => "Water & Sea Level".into(),
            SubmenuId::ZombieApocalypse => "Zombie Apocalypse".into(),
            SubmenuId::MissionLauncher => "Mission Launcher".into(),
            SubmenuId::ChaosRandomizer => "Chaos Randomizer".into(),
            SubmenuId::StudioPresets => "Presets".into(),
            SubmenuId::VisionHax => "Vision Hax".into(),
            SubmenuId::HudOptions => "HUD Options".into(),
            SubmenuId::EngineTools => "Host Tools".into(),
            SubmenuId::MemoryScanner => "Memory Scanner".into(),
            SubmenuId::RvaInspector => "RVA Inspector".into(),
            SubmenuId::Settings => "Settings".into(),
            SubmenuId::SettingsThemes => "Themes".into(),
            SubmenuId::SettingsColours => "Menu Colours".into(),
            SubmenuId::SettingsColourEdit(t) => format!("Set {}", t.title()),
            SubmenuId::SettingsFonts => "Menu Fonts".into(),
            SubmenuId::SettingsFontEdit(t) => t.title().into(),
            SubmenuId::SettingsMenuPos => "Menu Position".into(),
            SubmenuId::SettingsFreeCamBinds => "FreeCam Keys".into(),
            SubmenuId::Plugins => "Plugins".into(),
            SubmenuId::Scripts => "Scripts & Macros".into(),
            SubmenuId::CoopOnline => "Online (P2P Co-Op)".into(),
            SubmenuId::PluginCustom(id) => {
                crate::plugins::submenu_title(id).unwrap_or_else(|| "Plugin Menu".into())
            }
        }
    }

    /// Builds the full item list for the active submenu (1:1 MAFINS MenyooSP structure!).
    pub fn build_items(&self) -> Vec<MenuItem> {
        self.build_items_for(self.current_sub)
    }

    /// Builds the live item list for any specific submenu (shared by `build_items` and `SubmenuId::Favorites`).
    pub fn build_items_for(&self, sub: SubmenuId) -> Vec<MenuItem> {
        let mut items = Vec::with_capacity(24);
        let proxy = crate::is_proxy_mode();
        let has_trainer = !proxy || hook::is_installed();
        match sub {
            // Exact 1:1 original `MainMenu.cpp` order when game trainer hooks are active;
            // clean zero-dead-button Universal DX12 menu on any other DX12 game!
            SubmenuId::MainMenu => {
                let fav_lbl = if self.favorites.is_empty() {
                    "Favorites".to_owned()
                } else {
                    format!("Favorites ({})", self.favorites.len())
                };
                items.push(MenuItem::submenu(
                    &fav_lbl,
                    SubmenuId::Favorites,
                    "Quick access to starred options — press Triangle / Y / F on any option to star or remove",
                    true,
                ));
                if has_trainer {
                    items.push(MenuItem::submenu("Player", SubmenuId::PlayerOptions, "God mode, wanted level, model, wardrobe, camera", true));
                    items.push(MenuItem::submenu("Vehicles", SubmenuId::VehicleOptions, "Spawn, customise and repair vehicles", true));
                    items.push(MenuItem::submenu("Teleport", SubmenuId::TeleportOptions, "Waypoint (F6), landmarks, coordinates, bookmarks", true));
                    items.push(MenuItem::submenu("Weapons", SubmenuId::WeaponOptions, "Loadouts, ammo, reload and gun mods", true));
                    items.push(MenuItem::submenu(
                        &format!("Inventory ({})", self.inventory_catalog.len()),
                        SubmenuId::InventoryItems,
                        "Give items, food, drinks, medical and tools",
                        true,
                    ));
                    items.push(MenuItem::submenu("Weather", SubmenuId::WeatherLighting, "Set or lock the weather", true));
                    items.push(MenuItem::submenu("Time", SubmenuId::TimeOptions, "Time of day, clock speed, game speed", true));
                    items.push(MenuItem::submenu("World", SubmenuId::MiscOptions, "Clear area, population, gravity", true));
                    items.push(MenuItem::submenu("Object Spooner", SubmenuId::ObjectSpooner, "Spawn and place props", true));
                    items.push(MenuItem::submenu("Fun & Chaos", SubmenuId::FunChaos, "Rainbomizer, zombies, explosions, traffic madness", true));
                    items.push(MenuItem::submenu("Testing", SubmenuId::Testing, "Features that haven't been tested yet", true));
                    items.push(MenuItem::submenu("Settings", SubmenuId::Settings, "Theme, colours, fonts, menu position", true));
                } else {
                    items.push(MenuItem::submenu("Vision Hax (GPU Shaders)", SubmenuId::VisionHax, "9 DirectX 12 screen filter presets (incl. None) + Exposure, Contrast & Saturation", true));
                    items.push(MenuItem::submenu("HUD & Crosshair Options", SubmenuId::HudOptions, "FPS, VRAM/RAM Telemetry Bar, Clocks, Letterbox & Crosshairs", true));
                    items.push(MenuItem::submenu("Memory Scanner", SubmenuId::MemoryScanner, "Scan & edit Float32/Int32 values in any DX12 game's RAM", true));
                    items.push(MenuItem::submenu("DX12 Tools & Frame Cap", SubmenuId::EngineTools, "Universal FPS Cap, PNG Screenshot, Hot-Reload & GPU/RAM Stats", true));
                    let p_cnt = crate::plugins::loaded_count();
                    let p_lbl = if p_cnt == 0 {
                        "Plugins".to_owned()
                    } else {
                        format!("Plugins ({p_cnt})")
                    };
                    items.push(MenuItem::submenu(&p_lbl, SubmenuId::Plugins, "Load, reload & run native Rust DLL plugins from GotTwoApples/plugins/*.dll", true));
                    items.push(MenuItem::submenu("Settings & Themes", SubmenuId::Settings, "Themes, colours, fonts, position & INI config", true));
                    items.push(MenuItem::submenu("Session & Game Info", SubmenuId::Players, "Universal Mode — drop GotTwoApples/rvas.json next to your runner .exe to unlock Teleport, Waypoints & Trainer tabs", true));
                }
            }

            SubmenuId::Favorites => {
                if self.favorites.is_empty() {
                    items.push(MenuItem::tag(
                        "No Favorites Yet",
                        "Empty".into(),
                        "Hover any option in the menu and press Triangle / Y / F to star it here",
                        true,
                    ));
                } else {
                    let mut cache: Vec<(SubmenuId, Vec<MenuItem>)> = Vec::new();
                    for entry in &self.favorites {
                        let resolved = SubmenuId::from_key_name(&entry.sub_key)
                            .filter(|&src_sub| src_sub != SubmenuId::Favorites)
                            .and_then(|src_sub| {
                                let pos = match cache.iter().position(|(s, _)| *s == src_sub) {
                                    Some(p) => p,
                                    None => {
                                        cache.push((src_sub, self.build_items_for(src_sub)));
                                        cache.len() - 1
                                    }
                                };
                                let src_items = &cache[pos].1;
                                src_items
                                    .iter()
                                    .find(|it| !it.is_break && Self::item_action_key(it.action) == entry.action_key)
                                    .or_else(|| {
                                        src_items
                                            .iter()
                                            .find(|it| !it.is_break && it.label == entry.label)
                                    })
                                    .cloned()
                            });
                        if let Some(live_item) = resolved {
                            items.push(live_item);
                        } else {
                            let lbl = if entry.label.is_empty() {
                                entry.action_key.as_str()
                            } else {
                                entry.label.as_str()
                            };
                            items.push(MenuItem::tag(
                                lbl,
                                "Unloaded".into(),
                                "Catalog item not loaded yet — press Triangle / Y / F to remove from Favorites",
                                true,
                            ));
                        }
                    }
                }
            }

            SubmenuId::Players => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                let pad = BRIDGE.pad_connected.load(Ordering::Relaxed);
                let mode_str = if !proxy {
                    "Integrated Host"
                } else if has_trainer {
                    "DX12 Proxy + Trainer"
                } else {
                    "Universal DX12 Overlay"
                };
                items.push(MenuItem::tag("Overlay Mode", mode_str.into(), "Active GotTwoApples attachment mode", true));
                items.push(MenuItem::tag("Input Mode", if pad { "Gamepad Pad + KB/M" } else { "PC Keyboard & Mouse" }.into(), "Detected active input controller", true));
                items.push(MenuItem::tag("Process Image Base", if base != 0 { format!("0x{base:X}") } else { "Preview Mode".into() }, "Mapped virtual base address for scanner / hooks", true));
                items.push(MenuItem::tag("Presented Frames", format!("{}", BRIDGE.frame_count.load(Ordering::Relaxed)), "Frames presented through DX12 swapchain", true));
                if has_trainer {
                    items.push(MenuItem::sep("---World (rvas.json)---"));
                    let xyz_str = self.world.player_xyz.map_or_else(
                        || if base == 0 { "Preview Mode".into() } else { "Waiting for ped".into() },
                        |[x, y, z]| format!("{x:.1}, {y:.1}, {z:.1}"),
                    );
                    items.push(MenuItem::tag("Player XYZ", xyz_str, "CPed position read via hot-reloadable rvas.json", true));
                    let clk_str = self.world.clock_hms.map_or_else(
                        || format!("{:02}:{:02} (Preview)", self.time_hour, self.time_minute),
                        |(h, m, s)| format!("{h:02}:{m:02}:{s:02}{}", if self.world.clock_paused { " [PAUSED]" } else { "" }),
                    );
                    items.push(MenuItem::tag("World Clock", clk_str, "G_Clock world time read from RAM", true));
                    items.push(MenuItem::tag("World Pools", format!("Peds {}/{}  Vehs {}/{}", self.world.peds_active, self.world.peds_max, self.world.vehs_active, self.world.vehs_max), "Active ped & vehicle pool occupancy", true));
                }
                items.push(MenuItem::tag("RVA Trainer Map", if has_trainer && self.rvas.loaded { format!("{} RVAs (Ctrl+F7)", self.rvas.populated_count()) } else { "None (Universal Mode)".into() }, "Drop a matching GotTwoApples/rvas.json to unlock game trainer tabs", true));
                items.push(MenuItem::tag("Version", concat!("v", env!("CARGO_PKG_VERSION")).into(), "Trainer version", true));
            }

            SubmenuId::PlayerOptions => {
                items.push(MenuItem::submenu("Skin / Model Changer", SubmenuId::PlayerModelChanger, "Play as ANY ped skin/model + Permanent Gameplay & Cutscene Skin Override", true));
                items.push(MenuItem::submenu("Play As Animals", SubmenuId::PlayAsAnimals, "Play as 261 dogs, gators, sharks, birds & wildlife + Fur Variation & Flight Boost", true));
                items.push(MenuItem::submenu("Body, Fat & Muscle", SubmenuId::PlayerBodyPhysique, "Body Fat, Muscle / Brawniness, Body Scale/Height & Physique Presets", true));
                items.push(MenuItem::submenu("Wardrobe", SubmenuId::Wardrobe, "Change clothes, hair and accessories", true));
                items.push(MenuItem::submenu(
                    &format!("Inventory & Consumables ({})", self.inventory_catalog.len()),
                    SubmenuId::InventoryItems,
                    "Spawn consumables, medical buffs, stimulants, food, drinks, tools & heist gear directly into inventory",
                    true,
                ));
                items.push(MenuItem::submenu("Cash / Wallet & Bank", SubmenuId::CashEditor, "Read Story Mode Wallet & Bank balances & add cash (CURRENCY_CASH)", true));
                items.push(MenuItem::submenu("First-Person & Camera", SubmenuId::PlayerControls, "True First-Person Mode (On-Foot & Vehicle POV), Photo/Drone FreeCam & FOV", true));
                items.push(MenuItem::submenu("Damage Proofs", SubmenuId::PlayerProofs, "Toggle individual Bullet, Fire, Collision, Melee, Explosion & Projectile proofs", true));
                items.push(MenuItem::sep("---Main-Thread Cheats---"));
                items.push(MenuItem::option("Replenish Player", Action::ReplenishPlayer, "Calls built-in Cheat #2 (Health + Armor + Stamina + Vehicle Repair)", true));
                items.push(MenuItem::option("Max All Player Stats", Action::MaxAllPlayerStats, "Maxes Health, Armor, Survival Cores, Stamina, Special Bar & Combat Flags", true));
                items.push(MenuItem::toggle("Player Invincibility (God Mode)", self.player_invincible, Action::TogglePlayerInvincible, "True native DPF_NotDamagedByAnything + health & armor replenish", true));
                items.push(MenuItem::toggle("Infinite Stamina", self.player_inf_stamina, Action::ToggleInfStamina, "Continuously replenishes player stamina & health silently", true));
                items.push(MenuItem::toggle("Never Wanted", self.player_never_wanted, Action::ToggleNeverWanted, "Clears & locks Metro PD wanted level at 0 stars", true));
                items.push(MenuItem::slider("Wanted Level (6-Star Scale)", format!("{} / 6", self.player_wanted_level), Action::AdjustWantedLevel, "True 6-Star Metro Wanted Scale (0 - 6, uncapped max_wanted_level)", true));
                items.push(MenuItem::option("Wipe All Crime Heat & ID", Action::WipeAllCrimeHeat, "Clears wanted stars, vehicle plate heat, hot-area timer & bounty", true));
                items.push(MenuItem::toggle("First-Person Mode", self.first_person_mode, Action::ToggleFirstPerson, "True First-Person POV on foot & inside vehicles (tune height/FOV in First-Person & Camera)", true));
                let fly_key = vk_name(self.cfg.freecam_grapple_vk);
                items.push(MenuItem::toggle("FreeCam", self.freecam_enabled, Action::ToggleFreeCam, &format!("Hold {fly_key} or LB+RB to fly along where you look. Shift/L3 fast, Ctrl/R3 slow."), true));
                items.push(MenuItem::toggle("Player No-Clip", self.player_noclip, Action::TogglePlayerNoclip, "Disable player collision and hover in place while FreeCam is ON (fly through walls & floors).", true));
                items.push(MenuItem::slider("Fly Speed", format!("{:.2}x", self.noclip_speed), Action::AdjustNoclipSpeed, "How fast FreeCam flies (0.25x - 5.00x; Shift/L3 fast, Ctrl/R3 slow)", true));
                items.push(MenuItem::submenu("FreeCam Keys", SubmenuId::SettingsFreeCamBinds, "Change the FreeCam fly key (default G), fast key and quick toggle", true));
                items.push(MenuItem::sep("---Abilities, Wardrobe & Physics---"));
                items.push(MenuItem::toggle("Super Run", self.player_super_run, Action::ToggleSuperRun, "Collision-safe, slope-safe 360° sprint boost on foot (Shift / A / X) — tune speed below", true));
                items.push(MenuItem::slider("Super Run Speed", format!("{:.2}x", self.cfg.super_run_mult), Action::AdjustSuperRunSpeed, "Customize Super Run speed multiplier (1.00x - 5.00x, default 2.00x; saved automatically)", true));
                items.push(MenuItem::toggle("Super Jump", self.player_super_jump, Action::ToggleSuperJump, "High-leap Super Jump on Space / Square / X with automatic landing protection — tune height below", true));
                items.push(MenuItem::slider("Super Jump Height", format!("{:.2}x", self.cfg.super_jump_mult), Action::AdjustSuperJumpHeight, "Customize Super Jump height multiplier (1.00x - 5.00x, default 2.00x; saved automatically)", true));
                items.push(MenuItem::toggle("No Ragdoll", self.player_no_ragdoll, Action::ToggleNoRagdoll, "Native PED::SET_PED_CAN_RAGDOLL lock + per-tick anti-ragdoll guard on local player ped", true));
                items.push(MenuItem::toggle("Invisibility", self.player_invisible, Action::TogglePlayerInvisible, "Native SetEntityAlpha(0) / ResetEntityAlpha on local player ped", true));
                items.push(MenuItem::toggle("Seatbelt", self.player_seatbelt, Action::ToggleSeatbelt, "CPedScriptConfigFlags + in-vehicle anti-eject / anti-ragdoll", true));
                items.push(MenuItem::toggle("Ignored By Everyone", self.player_ignored, Action::ToggleIgnored, "Police & everyone ignore you (SET_POLICE_IGNORE_PLAYER + SET_EVERYONE_IGNORE_PLAYER) + ped AI flags; off: cops are dispatched again", true));
                items.push(MenuItem::toggle("Auto-Clean", self.player_auto_clean, Action::ToggleAutoClean, "Continuously cleans dirt and damage decals", true));
                items.push(MenuItem::option("Randomize Wardrobe", Action::RandomizeWardrobe, "Native SetPedRandomVariation on local player ped", true));
                items.push(MenuItem::option("Sky-Launch + Parachute (+180m)", Action::SkyLaunchParachute, "Warps +180m into the sky with controlled forward glide impulse", true));
                items.push(MenuItem::option("Skyfall Launch (+26 m/s)", Action::ForcePlayerSkyfall, "Unfreezes & launches player skyward for instant skydiving", true));
                items.push(MenuItem::option("Clone Player (Defender Twin)", Action::ClonePlayerPed(1), "Spawns an armed invincible twin of your player ped who fights for you", true));
                items.push(MenuItem::option("Clone Player (Evil Attacker)", Action::ClonePlayerPed(2), "Spawns an armed hostile clone of your player ped who attacks you", true));
                items.push(MenuItem::option("Force Ragdoll / Trip", Action::ForcePlayerRagdoll, "Unfreezes & triggers a brief ragdoll tumble on local player ped", true));
                items.push(MenuItem::option("Use Nearest World Scenario", Action::UseNearestScenario, "Native TASK_USE_NEAREST_SCENARIO_TO_POS (sit on bench, lean, ATM, prop)", true));
                items.push(MenuItem::toggle("Drunk Mode (Stagger Sway)", self.player_drunk_mode, Action::ToggleDrunkMode, "Classic GotTwoApples staggered walking weave while on foot", true));
                items.push(MenuItem::toggle("Super Swim + Inf Breath", self.player_super_swim, Action::ToggleSuperSwim, "Hold Shift + W in water for turbo torpedo swim & zero drowning", true));
                items.push(MenuItem::option("Clear Player Tasks (Unstick)", Action::ClearPlayerTasks, "Immediately clears all active AI/animation tasks on local player ped", true));
                items.push(MenuItem::option("Fix / Re-Enable World Prompts", Action::FixWorldPrompts, "Restores broken Greet/Taunt/Safe/Cashier prompts, clears stuck tasks, resets hidden Ignore/Freeze flags & re-enables cop dispatch", true));
            }

            SubmenuId::InventoryItems => {
                let w8 = hook::wave8_status();
                let cat_lbl = self
                    .inventory_categories
                    .get(self.inventory_category_idx)
                    .map(String::as_str)
                    .unwrap_or("All");
                let qty = INVENTORY_QTY_PRESETS[self.inventory_qty_idx % INVENTORY_QTY_PRESETS.len()];
                let search_lbl = if self.inventory_search.is_empty() {
                    "Search Inventory Items...".into()
                } else {
                    format!("Search: \"{}\"", self.inventory_search)
                };
                items.push(MenuItem::sep("---Quick Packs & Controls---"));
                items.push(MenuItem::option(
                    "Give Buffs & Meds Pack",
                    Action::GiveInventoryBuffsPack,
                    "Instantly grants medical kits, stimulants, vitality buffs & recovery supplies directly into inventory",
                    true,
                ));
                items.push(MenuItem::option(
                    "Give Tools & Heist Gear Kit",
                    Action::GiveInventoryToolsKit,
                    "Instantly grants tracker jammers, lockpicks, bolt cutters, key cloner, plate changer & gear",
                    true,
                ));
                items.push(MenuItem::sep("---All Inventory Items---"));
                items.push(MenuItem::option(
                    &format!("Give All in Category ({cat_lbl}, x{qty})"),
                    Action::GiveInventoryCurrentCategory,
                    "Grants up to 48 items matching the active category & search filter at the chosen quantity",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Item Category",
                    cat_lbl.into(),
                    Action::CycleInventoryCategory,
                    "Filter across all 15 verified inventory categories (Medical, Buffs, Food, Drinks, Tools, Valuables & more)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Grant Quantity",
                    format!("x{qty}"),
                    Action::CycleInventoryQuantity,
                    "Choose stack count per click (x1 / x5 / x10 / x25 / x50)",
                    true,
                ));
                items.push(MenuItem::option(
                    &search_lbl,
                    Action::OpenTextPrompt(TextPromptKind::InventorySearch),
                    "Search consumables, buffs, drugs, drinks, tools, or hex hash",
                    true,
                ));
                if !self.inventory_search.is_empty() {
                    items.push(MenuItem::option(
                        "Clear Inventory Search",
                        Action::ClearInventorySearch,
                        "Show all items in the selected category",
                        true,
                    ));
                }
                items.push(MenuItem::tag(
                    "Inventory Telemetry",
                    format!("Granted={} | LastTx=0x{:X}", w8.inv_items_given, w8.inv_last_tx),
                    "CPedInventory direct-slot item grant counter & last transaction ID",
                    true,
                ));
                const MAX_VISIBLE_INV_ROWS: usize = 250;
                let matched = self.filtered_inventory_indices.len();
                let header = if matched > MAX_VISIBLE_INV_ROWS {
                    format!("---Items ({MAX_VISIBLE_INV_ROWS} of {matched} — Filter/Search)---")
                } else {
                    format!("---Items ({matched} / {})---", self.inventory_catalog.len())
                };
                items.push(MenuItem::sep(&header));
                for &idx in self.filtered_inventory_indices.iter().take(MAX_VISIBLE_INV_ROWS) {
                    let it = &self.inventory_catalog[idx];
                    let row = truncate_menu_label(&it.name, 36);
                    let desc = if it.desc.is_empty() {
                        format!("Give x{qty} [{}] {} (0x{:08X})", it.category, it.name, it.item_hash)
                    } else {
                        format!("[{}] {} (x{qty}) — {}", it.category, it.name, it.desc)
                    };
                    items.push(MenuItem::option(
                        &row,
                        Action::GiveCatalogInventoryItem(idx),
                        &desc,
                        true,
                    ));
                }
                if matched == 0 {
                    items.push(MenuItem::tag(
                        "No Inventory Items Matched",
                        "0 Found".into(),
                        "Ensure GotTwoApples/names.json (Schema v5) is present (Ctrl+F7 to reload) or clear search.",
                        true,
                    ));
                }
            }

            SubmenuId::SurvivalCores => {
                let d = hook::live_diag_snapshot();
                items.push(MenuItem::sep("---Sandbox Engine Cores, Stamina & Special---"));
                items.push(MenuItem::option("Replenish All Cores & Special", Action::ReplenishAllCores, "Refills Health, Armor, Hunger/Survival Cores, Metabolism, Stamina & Special Ability Bar", true));
                items.push(MenuItem::toggle("Infinite Cores & Special Loop", self.player_inf_cores_special, Action::ToggleInfCoresSpecial, "Continuously locks Sandbox Engine survival cores, metabolism, stamina & special bar at 100%", true));
                items.push(MenuItem::option("Clean Ped Blood & Dirt", Action::CleanPedDamage, "Clears blood splatters, mud & wound decals via native ped_clean_damage", true));
                items.push(MenuItem::option("Clear Bounty & Regional Heat", Action::ClearBountyAndHeat, "Clears global bounty state, PCF_HasBounty flag & active wanted stars", true));
                items.push(MenuItem::toggle("Infinite Eagle Eye / Focus", self.player_eagle_eye, Action::ToggleEagleEye, "Locks Sandbox Engine Special Ability / Eagle Eye focus bar & cores at 100%", true));
                items.push(MenuItem::toggle("CCTV / Surveillance Shield", self.player_cctv_shield, Action::ToggleCctvStealthShield, "Shields player from security cameras, witnesses & crime recognition", true));
                items.push(MenuItem::toggle("No Open-Carry Civilian Panic", self.player_no_open_carry_panic, Action::ToggleNoOpenCarryPanic, "Clears HasBrandishedWeapon so holding firearms never panics NPCs", true));
                items.push(MenuItem::sep("---Regional Heat & Combat Flags---"));
                items.push(MenuItem::toggle("Heat Shield (No Witnesses)", self.player_no_witnesses, Action::ToggleNoWitnesses, "Stamps PCF_CantWitnessCrimes (113) on nearby NPCs + auto-intimidate (380)", true));
                items.push(MenuItem::toggle("One-Shot Enemies (PCF 106)", self.player_one_shot_npcs, Action::ToggleOneShotNpcs, "Stamps PCF_OneShotWillKillPed (106) on nearby hostile & roaming NPCs", true));
                items.push(MenuItem::toggle("Never Drown / Infinite Breath", self.player_never_drown, Action::ToggleNeverDrown, "Clears PCF_DrownsInWater (211) & PCF_DrownsInSinkingVehicle (213)", true));
                items.push(MenuItem::toggle("Bulletproof Inside Vehicles", self.player_bulletproof_in_veh, Action::ToggleBulletproofInVeh, "Clears PCF_CanBeShotInVehicle (216) so gunfire cannot hit you while driving", true));
                items.push(MenuItem::sep("---Sandbox Engine Realism & Ped Flags---"));
                items.push(MenuItem::toggle("Keep Engine On When Exiting", self.player_leave_engine_on, Action::TogglePedConfigFlag(72), "Sets PCF_LeaveEngineOnWhenExitingVehicles (72) for getaway readiness", true));
                items.push(MenuItem::toggle("Disable Auto-Holster", self.player_no_auto_holster, Action::TogglePedConfigFlag(108), "Sets PCF_DisablePlayerAutoHolster (108) so your weapon stays drawn", true));
                items.push(MenuItem::toggle("No Melee Knockout", self.player_no_melee_ko, Action::TogglePedConfigFlag(242), "Sets PCF_DisableMeleeKnockout (242) to never get KO'd in brawls", true));
                items.push(MenuItem::toggle("Never Lose Hat / Props", self.player_keep_props, Action::TogglePedConfigFlag(310), "Clears PCF_CanLosePropsOnDamage (310) so hats & shades stay on", true));
                items.push(MenuItem::toggle("Force Stealth Stance", self.player_stealth_stance, Action::TogglePedConfigFlag(123), "Sets PCF_RequestStealthMovement (123) for instant crouch-stealth", true));
                items.push(MenuItem::toggle("Zero-G Floating Ragdoll", self.player_zero_g_ragdoll, Action::TogglePedConfigFlag(477), "Sets PCF_RagdollFloatsIndefinitely (477) for hilarious floating ragdolls", true));
                items.push(MenuItem::sep("---Component Status---"));
                items.push(MenuItem::tag("Survival Cores Comp", if d.ped_cores_comp > 0x10000 { format!("0x{:X}", d.ped_cores_comp) } else { "Standby".into() }, "Sandbox Engine survival core component pointer", true));
                items.push(MenuItem::tag("Special Ability Comp", if d.ped_special_comp > 0x10000 { format!("0x{:X}", d.ped_special_comp) } else { "Standby".into() }, "Sandbox Engine special ability component pointer", true));
            }

            SubmenuId::CashEditor => {
                let d = hook::live_diag_snapshot();
                let fmt_dollars = |dollars: i64| -> String {
                    let sign = if dollars < 0 { "-" } else { "" };
                    let raw = dollars.unsigned_abs().to_string();
                    let mut out = String::with_capacity(raw.len() + raw.len() / 3 + 2);
                    for (i, ch) in raw.chars().rev().enumerate() {
                        if i > 0 && i % 3 == 0 {
                            out.push(',');
                        }
                        out.push(ch);
                    }
                    let formatted: String = out.chars().rev().collect();
                    format!("{sign}${formatted}")
                };
                items.push(MenuItem::sep("---Story Mode Balances---"));
                items.push(MenuItem::tag("Pocket Cash", fmt_dollars(d.cash_pocket), "Story Mode pocket CURRENCY_CASH balance (matches top-right HUD)", true));
                items.push(MenuItem::tag("Wallet Cash", fmt_dollars(d.cash_wallet), "Story Mode wallet + holding CURRENCY_CASH balance", true));
                items.push(MenuItem::tag("Bank Account", fmt_dollars(d.cash_bank), "Story Mode bank + safe CURRENCY_CASH balance", true));
                items.push(MenuItem::tag(
                    "Total Net Cash",
                    fmt_dollars(d.cash_wallet.saturating_add(d.cash_bank).saturating_add(d.cash_pocket)),
                    "Combined Pocket + Wallet + Bank currency balance",
                    true,
                ));
                items.push(MenuItem::option("Refresh Balances", Action::RefreshCashBalances, "Queries CInventory::GetCurrencyBalance on main simulation thread", true));
                items.push(MenuItem::sep("---Add Story Mode Cash---"));
                items.push(MenuItem::option("Add $1,000 Cash", Action::AddStoryCash { amount: 1_000, bank: false }, "Adds +$1,000 directly into Story Mode CURRENCY_CASH inventory", true));
                items.push(MenuItem::option("Add $10,000 Cash", Action::AddStoryCash { amount: 10_000, bank: false }, "Adds +$10,000 directly into Story Mode CURRENCY_CASH inventory", true));
                items.push(MenuItem::option("Add $100,000 Cash", Action::AddStoryCash { amount: 100_000, bank: false }, "Adds +$100,000 directly into Story Mode CURRENCY_CASH inventory", true));
                items.push(MenuItem::option("Add $1,000,000 Cash", Action::AddStoryCash { amount: 1_000_000, bank: false }, "Adds +$1,000,000 directly into Story Mode CURRENCY_CASH inventory", true));
                items.push(MenuItem::option("Add $10,000,000 Cash", Action::AddStoryCash { amount: 10_000_000, bank: false }, "Adds +$10,000,000 directly into Story Mode CURRENCY_CASH inventory", true));
                items.push(MenuItem::sep("---Direct Bank Deposits---"));
                items.push(MenuItem::option("Deposit $100,000 to Bank", Action::AddStoryCash { amount: 100_000, bank: true }, "Deposits +$100,000 directly into Story Mode Bank account slot", true));
                items.push(MenuItem::option("Deposit $1,000,000 to Bank", Action::AddStoryCash { amount: 1_000_000, bank: true }, "Deposits +$1,000,000 directly into Story Mode Bank account slot", true));
            }

            SubmenuId::Wardrobe => {
                for (i, cat) in WARDROBE_CATEGORIES.iter().enumerate() {
                    let n = self.wardrobe_cat_counts.get(i).copied().unwrap_or(0);
                    items.push(
                        MenuItem::submenu(cat.label, SubmenuId::WardrobeCategory, &format!("{} ({n})", cat.desc), true)
                            .with_action(Action::OpenWardrobeCategory(i)),
                    );
                }
                items.push(MenuItem::submenu("Outfits & More", SubmenuId::WardrobeOutfits, "Full outfits, saved outfits, tattoos, bags and the old item browser", true));
            }

            SubmenuId::WardrobeCategory => {
                let cat = &WARDROBE_CATEGORIES[self.wardrobe_cat % WARDROBE_CATEGORIES.len()];
                items.push(MenuItem::option("None", Action::RemoveWardrobeCategory, &format!("Take off {}. A to pick, back out to undo.", cat.none_desc), true));
                let hint = format!("{}. A to pick, back out to undo.", cat.desc);
                for &idx in &self.wardrobe_cat_items {
                    let it = &self.wardrobe_items_catalog[idx];
                    let mut row = MenuItem::option(&truncate_menu_label(&it.name, 36), Action::EquipWardrobeCatalogItem(idx), &hint, true);
                    if self.wardrobe_choice == Some(hook::WardrobeEnd::Wear(it.item_hash)) {
                        row.right = ItemRight::Tick(true);
                    }
                    items.push(row);
                }
                if self.wardrobe_cat_items.is_empty() {
                    items.push(MenuItem::tag("Nothing here", String::new(), "No items of this kind were found for this character", true));
                }
            }

            SubmenuId::WardrobeOutfits => {
                let ped_spec = PreviewSpec {
                    kind: PreviewKind::Ped,
                    title: format!("Outfit Reroll #{}", self.wardrobe_seed),
                    subtitle: "Native MetaPed & Variation Controls".into(),
                    badge: "WARDROBE".into(),
                    exact_slug: format!("outfit_seed_{}", self.wardrobe_seed),
                    hash_hex: String::new(),
                    category_slug: "metro_npc".into(),
                };
                items.push(MenuItem::sep("---Cross-Ped Parts, Hair & Shirts---"));
                items.push(MenuItem::submenu(
                    &format!("Clothing, Hair & Accessories ({})", self.wardrobe_items_catalog.len()),
                    SubmenuId::WardrobeItemsBrowser,
                    "Browse & stack 9,665 hairstyles, grooming, shades, hats, bags, shirts, dresses & more with Gender Filters",
                    true,
                ));
                items.push(MenuItem::sep("---Backpacks & Functional Carry Bags---"));
                for (bag_idx, bag_lbl) in [
                    "Equip Functional Backpack",
                    "Equip Functional Duffel Bag",
                    "Equip Functional Stash Bag",
                    "Equip Explosives Carry Bag",
                    "Equip Tote Carry Bag",
                    "Equip Briefcase",
                    "Equip Cooler Box",
                    "Equip Supply Crate",
                    "Equip Wallet",
                ]
                .iter()
                .enumerate()
                {
                    items.push(MenuItem::option(
                        bag_lbl,
                        Action::EquipFunctionalBag(bag_idx as u8),
                        "Equips this functional carry container in both inventory & MetaPed duffel bag slot",
                        true,
                    ));
                }
                items.push(MenuItem::option(
                    "Remove / Unequip Carry Bag",
                    Action::RemoveFunctionalBag,
                    "Unequips and removes the functional bag from both inventory & MetaPed duffel slot",
                    true,
                ));
                items.push(MenuItem::sep("---Quick Strip & Base Presets---"));
                items.push(MenuItem::option(
                    "Strip All Clothes (Player)",
                    Action::StripPlayerClothes,
                    "Strips all wearable layers & restores full unmasked base body (upper, lower & chest detail)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Underwear Only Preset (Player)",
                    Action::ApplyPlayerUnderwearPreset,
                    "Applies the shared minimal underwear-only MetaPed preset for both protagonists",
                    true,
                ));
                items.push(MenuItem::option(
                    "Restore Default Outfit (Player)",
                    Action::RestoreDefaultOutfit,
                    "Restores default outfit preset (#000) cleanly",
                    true,
                ));
                items.push(MenuItem::option(
                    "Strip Clothes (Nearby World NPCs)",
                    Action::StripNearbyNpcsClothes,
                    "Strips removable wearable clothing off all nearby world NPCs within 80m via MetaPed batch strip",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Continuous Strip World NPCs",
                    self.strip_world_npcs,
                    Action::ToggleStripWorldNpcs,
                    "Continuously strips wearable clothing off nearby world NPCs cleanly with zero frame hitch",
                    true,
                ));
                items.push(MenuItem::sep(&format!("---Story Mode Outfits ({} Live)---", self.live_outfits.len())));
                let active_h = hook::active_outfit_handle();
                let active_id_lbl = if let Some(pos) =
                    self.live_outfits.iter().position(|o| active_h != 0 && o.handle == active_h)
                {
                    format!("#{pos} / {} (0x{active_h:08X})", self.live_outfits.len())
                } else if active_h != 0 {
                    format!("0x{active_h:08X}")
                } else if !self.live_outfits.is_empty() {
                    let cur = &self.live_outfits[self.active_outfit_idx % self.live_outfits.len()];
                    format!("#{} / {} (0x{:08X})", self.active_outfit_idx, self.live_outfits.len(), cur.handle)
                } else {
                    "Not Scanned".into()
                };
                items.push(MenuItem::tag("Active Outfit ID", active_id_lbl, "Currently worn MetaPed outfit numeric index & 32-bit hash", true));
                items.push(MenuItem::option(
                    "Apply Outfit by Numeric ID / Hash...",
                    Action::OpenTextPrompt(TextPromptKind::ApplyOutfitById),
                    "Type an exact outfit index (e.g. 15 or #60), hex hash (0x9859C3DD), or outfit name",
                    true,
                ));
                let scan_o_lbl = if self.live_outfits.is_empty() {
                    "Scan Story Outfits (MetaPed)".into()
                } else {
                    format!("Rescan Story Outfits ({} Found)", self.live_outfits.len())
                };
                items.push(MenuItem::option(&scan_o_lbl, Action::ScanLiveOutfits, "Walks g_MetaPedOutfitStore to list all real outfits for your active character skin", true));
                items.push(MenuItem::slider(
                    "Gender Filter",
                    self.gender_filter_display_label(self.outfit_gender_filter_idx),
                    Action::CycleOutfitGenderFilter,
                    "Filter outfits by Auto (Current Ped), Male, Female, Unisex, or All",
                    true,
                ));
                let osearch_lbl = if self.outfit_search.is_empty() {
                    "Search Outfits...".into()
                } else {
                    format!("Search: \"{}\"", self.outfit_search)
                };
                items.push(MenuItem::option(
                    &osearch_lbl,
                    Action::OpenTextPrompt(TextPromptKind::OutfitSearch),
                    "Filter outfits by name, index (#15), or hex hash",
                    true,
                ));
                if !self.outfit_search.is_empty() {
                    items.push(MenuItem::option(
                        "Clear Outfit Search",
                        Action::ClearOutfitSearch,
                        "Show all scanned outfits",
                        true,
                    ));
                }
                if !self.live_outfits.is_empty() {
                    let cur_idx = self.active_outfit_idx % self.live_outfits.len();
                    let cur_o = &self.live_outfits[cur_idx];
                    items.push(MenuItem::slider(
                        "Outfit Numeric ID Stepper",
                        format!("#{cur_idx} / {} (0x{:08X})", self.live_outfits.len(), cur_o.handle),
                        Action::CycleLiveOutfit,
                        "Left/Right steps exact numeric outfit ID (#0..#N-1) & applies immediately live",
                        true,
                    ));
                    const MAX_VISIBLE_OUTFIT_ROWS: usize = 300;
                    let matched = self.filtered_outfit_indices.len();
                    if matched != self.live_outfits.len() {
                        items.push(MenuItem::sep(&format!(
                            "---Matched Outfits ({matched} / {})---",
                            self.live_outfits.len()
                        )));
                    }
                    for &idx in self.filtered_outfit_indices.iter().take(MAX_VISIBLE_OUTFIT_ROWS) {
                        let o = &self.live_outfits[idx];
                        let glbl = crate::names::lookup_outfit_gender(o.handle)
                            .map(|g| crate::names::gender_label(&g))
                            .unwrap_or("Unisex");
                        let desc = if o.model_name.is_empty() {
                            format!(
                                "Apply [{glbl}] MetaPed outfit ID #{idx} (hash 0x{:08X}, preset #{})",
                                o.handle, o.preset_idx
                            )
                        } else {
                            format!(
                                "Apply [{glbl}] {} [{}] (hash 0x{:08X}, preset #{})",
                                o.name, o.model_name, o.handle, o.preset_idx
                            )
                        };
                        let row_label = truncate_menu_label(&format!("#{idx:03} — {}", o.name), 36);
                        items.push(MenuItem::option(
                            &row_label,
                            Action::ApplyLiveOutfit(idx),
                            &desc,
                            true,
                        ));
                    }
                    if matched > MAX_VISIBLE_OUTFIT_ROWS {
                        items.push(MenuItem::tag(
                            "More Outfits Available",
                            format!("Showing {MAX_VISIBLE_OUTFIT_ROWS} of {matched} — use Search/Stepper"),
                            "Use Search Outfits or the Numeric ID Stepper above for instant access",
                            true,
                        ));
                    }
                    if matched == 0 {
                        items.push(MenuItem::tag(
                            "No Outfits Match Search",
                            "0 Found".into(),
                            "Clear Outfit Search above to show all outfits.",
                            true,
                        ));
                    }
                }
                items.push(MenuItem::sep("---Variation Randomizer & Texture Variants (W9F+)---"));
                items.push(MenuItem::option("Cycle Equipped Outfit Textures (Fix Dark Look)", Action::CycleEquippedOutfitTextures, "Steps every equipped MetaPed clothing item to its next real engine texture/color variation", true));
                items.push(MenuItem::option("Randomize Equipped Outfit Textures (Bright/Alt)", Action::RandomizeEquippedOutfitTextures, "Randomizes non-default texture/color variations across all currently worn clothing pieces", true));
                items.push(MenuItem::slider("Wardrobe Preset Index", format!("Preset #{}", self.wardrobe_seed), Action::AdjustWardrobeSeed, "Steps deterministically across Story Mode MetaPed outfit presets", true).with_preview_spec(ped_spec.clone()));
                items.push(MenuItem::option("Re-Apply Outfit Variation", Action::ApplyWardrobeSeed, "Applies the selected deterministic Story Mode MetaPed outfit preset live", true).with_preview_spec(ped_spec));
                items.push(MenuItem::sep("---Quick Actions & Saved Outfits---"));
                items.push(MenuItem::submenu(
                    &format!("Saved Outfits & Body ({})", self.saved_outfits.len()),
                    SubmenuId::SavedOutfits,
                    "Save, load & delete complete outfits (MetaPed stack, outfit handle, height, fat/muscle & granular morphs)",
                    true,
                ));
                items.push(MenuItem::option("Save Current Outfit + Body... (.json)", Action::OpenTextPrompt(TextPromptKind::SaveOutfit), "Saves base outfit, stacked MetaPed items, height, fat/muscle & body morphs to GotTwoApples/Outfits/<name>.json", true));
                items.push(MenuItem::sep(&format!("---Saved Outfits ({})---", self.saved_outfits.len())));
                if self.saved_outfits.is_empty() {
                    items.push(MenuItem::tag("No Saved Outfits Yet", "Empty".into(), "Choose 'Save Current Outfit + Body...' above to build your wardrobe", true));
                } else {
                    for (idx, name) in self.saved_outfits.iter().enumerate() {
                        items.push(MenuItem::option(
                            name,
                            Action::LoadSavedOutfit(idx),
                            "Loads & applies saved full outfit (base + stacked items + body morphs) from GotTwoApples/Outfits/",
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Ped,
                            title: name.clone(),
                            subtitle: "Saved Wardrobe Outfit".into(),
                            badge: "OUTFIT".into(),
                            exact_slug: slugify(name),
                            hash_hex: String::new(),
                            category_slug: "metro_npc".into(),
                        }));
                    }
                }
            }

            SubmenuId::SavedOutfits => {
                items.push(MenuItem::option(
                    "Save Current Outfit + Body... (.json)",
                    Action::OpenTextPrompt(TextPromptKind::SaveOutfit),
                    "Saves active MetaPed outfit handle, stacked accessories, fat/muscle/height/scale & granular morphs to GotTwoApples/Outfits/<name>.json",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Delete Mode (Select To Remove)",
                    self.saved_outfit_delete_mode,
                    Action::ToggleSavedOutfitDeleteMode,
                    "When ON, pressing Enter on a saved outfit below permanently deletes its .json file from GotTwoApples/Outfits/",
                    true,
                ));
                items.push(MenuItem::sep(&format!("---Saved Outfits ({})---", self.saved_outfits.len())));
                if self.saved_outfits.is_empty() {
                    items.push(MenuItem::tag(
                        "No Saved Outfits Yet",
                        "Empty".into(),
                        "Select 'Save Current Outfit + Body...' above to save your current look",
                        true,
                    ));
                } else {
                    for (idx, name) in self.saved_outfits.iter().enumerate() {
                        let (label, action, desc) = if self.saved_outfit_delete_mode {
                            (
                                format!("[DELETE] {name}"),
                                Action::DeleteSavedOutfit(idx),
                                "Permanently deletes this saved outfit .json from GotTwoApples/Outfits/",
                            )
                        } else {
                            (
                                name.clone(),
                                Action::LoadSavedOutfit(idx),
                                "Loads base outfit, stacked MetaPed items, physique & granular body morphs from GotTwoApples/Outfits/",
                            )
                        };
                        items.push(
                            MenuItem::option(&label, action, desc, true).with_preview_spec(
                                PreviewSpec {
                                    kind: PreviewKind::Ped,
                                    title: name.clone(),
                                    subtitle: if self.saved_outfit_delete_mode {
                                        "Click To Delete Outfit".into()
                                    } else {
                                        "Saved Full Wardrobe Outfit".into()
                                    },
                                    badge: if self.saved_outfit_delete_mode {
                                        "DEL".into()
                                    } else {
                                        "OUTFIT".into()
                                    },
                                    exact_slug: slugify(name),
                                    hash_hex: String::new(),
                                    category_slug: "metro_npc".into(),
                                },
                            ),
                        );
                    }
                }
            }

            SubmenuId::PlayerModelChanger => {
                let w3 = hook::wave3_status();
                let app = hook::appearance_swap_status();
                let filter_lbl = PED_CATEGORY_FILTERS[self.skin_filter_idx % PED_CATEGORY_FILTERS.len()];
                items.push(MenuItem::sep("---Active Player Skin---"));
                items.push(MenuItem::tag("Active Skin", self.active_skin_label.clone(), "Currently active playable ped model", true));
                items.push(MenuItem::toggle(
                    "Wear Appearance Mode (Keep Protag Rig)",
                    self.wear_appearance_mode,
                    Action::ToggleWearAppearanceMode,
                    "When ON, picking any human NPC wears their MetaPed appearance directly on your protagonist — keeping full protagonist moves, melee, phone & cutscenes",
                    true,
                ));
                if self.wear_appearance_mode || app.armed || app.state != 0 {
                    items.push(MenuItem::slider(
                        "Appearance Outfit Variant",
                        format!("Variant {} / 7", self.appearance_variant_idx),
                        Action::AdjustAppearanceVariant,
                        "Choose donor MetaPed outfit variant index (0 = default look, 1..7 = alternate looks)",
                        true,
                    ));
                    let app_lbl = match app.state {
                        1 => "Streaming Donor Look...".into(),
                        2 => format!("Active (0x{:08X} | {} Hooks)", app.donor_look_id, app.hooks_installed),
                        3 => "No MetaPed Look on Model".into(),
                        4 => "Stream Timeout".into(),
                        5 => "Reverting...".into(),
                        _ => "Inactive".into(),
                    };
                    items.push(MenuItem::tag(
                        "Appearance Swap Status",
                        app_lbl,
                        "Non-blocking async MetaPed appearance streaming with zero-flicker callsite pinning",
                        true,
                    ));
                    if app.armed || app.state != 0 {
                        items.push(MenuItem::option(
                            "Revert Character Appearance",
                            Action::RevertCharacterAppearance,
                            "Restores your protagonist's native MetaPed appearance and cleanly unhooks appearance pinning",
                            true,
                        ));
                    }
                }
                items.push(MenuItem::toggle(
                    "Keep Weapons on Model Change",
                    self.cfg.keep_weapons_on_model_change,
                    Action::ToggleKeepWeaponsOnSwap,
                    "Automatically snapshots & restores your full weapon loadout, active firearm & ammo after swapping character skins (saved in GotTwoApples.ini)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Permanent Skin Override (Cutscenes)",
                    self.permanent_skin_enabled,
                    Action::TogglePermanentSkin,
                    "Pins your chosen skin across gameplay, respawns & cutscenes (Layer 1 watchdog + Layer 2 factory hook)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Lock Current Skin Permanently",
                    Action::LockCurrentSkinPermanently,
                    "Locks whichever skin you are wearing right now as your persistent skin in GotTwoApples.ini",
                    true,
                ));
                if self.permanent_skin_enabled || self.permanent_skin_hash64 != 0 || w3.ped_factory_hook_installed {
                    items.push(MenuItem::option(
                        "Clear Permanent Skin & Restore",
                        Action::ClearPermanentSkin,
                        "Unhooks factory redirect, clears permanent override & swaps cleanly back to original protagonist",
                        true,
                    ));
                }
                if hook::orig_player_skin_hash64() != 0 {
                    items.push(MenuItem::option(
                        "Restore Original Character",
                        Action::RestoreOriginalSkin,
                        "Swaps back cleanly to your original Story Mode protagonist",
                        true,
                    ));
                }
                items.push(MenuItem::submenu(
                    "Current Skin Outfits & Clothing",
                    SubmenuId::WardrobeOutfits,
                    "Browse & apply clothing/outfits by ID or preset for whichever skin you are wearing",
                    true,
                ));
                let move_lbl = MOVEMENT_STYLE_LABELS[(self.movement_clipset_style as usize) % MOVEMENT_STYLE_LABELS.len()];
                let voice_lbl = VOCALIZE_STYLE_LABELS[(self.vocalize_style_idx as usize) % VOCALIZE_STYLE_LABELS.len()];
                items.push(MenuItem::sep("---Transformed Attack, Voices & Walk Style---"));
                items.push(MenuItem::option(
                    "Attack / Bite Nearest Target",
                    Action::TriggerTransformedMeleeAttack,
                    "Triggers real engine NPC melee or Animal bite/charge attack on nearest target within 15m (auto-releases control)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Auto-Bind Attack Key (NPC/Animal)",
                    self.cfg.npc_animal_attack_hotkey,
                    Action::ToggleNpcAnimalAttackHotkey,
                    "When transformed into an NPC or Animal, press F / Xbox B (or LMB / RT as Animal) to melee/bite nearest target",
                    true,
                ));
                items.push(MenuItem::option(
                    "Speak / Bark / Roar Now",
                    Action::PedVocalizeNow,
                    "Plays the selected NPC ambient voice line or Animal vocalization/pain roar safely on main thread",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Voice Line Style",
                    voice_lbl.into(),
                    Action::CycleVocalizeStyle,
                    "Choose vocalization style: Pain/Roar, Greet, Taunt, Cheer, Shocked, Insult, Bye, or Animal Vocal",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Vocalization / Pain Type",
                    format!("Type {} / 13", self.vocalize_pain_type),
                    Action::AdjustVocalizePainType,
                    "Select Pain ID (0..=13) for humans or starting vocalization slot for animals",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Movement Animation Style",
                    move_lbl.into(),
                    Action::CycleMovementClipSet,
                    "Swap walk/run movement clipset live: Default, Male Lead, Female Lead, Generic Male, or Generic Female",
                    true,
                ));
                items.push(MenuItem::sep("---Browse & Swap Playable Skins---"));
                let search_lbl = if self.skin_search.is_empty() {
                    "Search Skins...".into()
                } else {
                    format!("Search: \"{}\"", self.skin_search)
                };
                items.push(MenuItem::option(&search_lbl, Action::OpenTextPrompt(TextPromptKind::SkinSearch), "Filter playable skins by display name, model name, or hex hash", true));
                if !self.skin_search.is_empty() {
                    items.push(MenuItem::option("Clear Skin Search", Action::ClearSkinSearch, "Show all scanned skins", true));
                }
                items.push(MenuItem::slider("Category Filter", filter_lbl.into(), Action::CycleSkinFilter, "Filter: All -> Named Only -> Story / Players -> NPCs -> Animals", true));
                let scan_lbl = if self.live_peds.is_empty() {
                    "Scan Playable Ped Skins".into()
                } else {
                    format!("Rescan Skins ({} Found)", self.live_peds.len())
                };
                items.push(MenuItem::option(&scan_lbl, Action::ScanLivePeds, "Scans all ped models from the engine's model catalog", true));
                items.push(MenuItem::option(
                    "Become Skin by Hash / Name...",
                    Action::OpenTextPrompt(TextPromptKind::CustomSkinHash),
                    "Enter a 64-bit hex model hash (0x...) or ped name to swap directly",
                    true,
                ));
                if !self.live_peds.is_empty() {
                    let shown = self.filtered_skin_indices.len();
                    let header = if shown == self.live_peds.len() {
                        format!("---Playable Skins ({shown})---")
                    } else {
                        format!("---Playable Skins ({shown} / {})---", self.live_peds.len())
                    };
                    items.push(MenuItem::sep(&header));
                    for &idx in &self.filtered_skin_indices {
                        let p = &self.live_peds[idx];
                        let desc = if p.model_name.is_empty() {
                            format!(
                                "ChangePlayerPed swap into {} [{}] (0x{:016X})",
                                p.display_name,
                                p.category.label(),
                                p.hash64
                            )
                        } else {
                            format!(
                                "Swap -> {} ({}, {}, 0x{:016X})",
                                p.display_name,
                                p.model_name,
                                p.category.label(),
                                p.hash64
                            )
                        };
                        let prefix = if self.wear_appearance_mode { "Wear" } else { "Become" };
                        let row_label = truncate_menu_label(&format!("{prefix}: {}", p.name), 36);
                        items.push(MenuItem::option(
                            &row_label,
                            Action::BecomePlayerSkin(idx),
                            &desc,
                            true,
                        ));
                    }
                    if shown == 0 {
                        items.push(MenuItem::tag("No Skins Match Filter", "0 Found".into(), "Clear search or switch Category Filter above.", true));
                    }
                }
            }

            SubmenuId::PlayerBodyPhysique => {
                items.push(MenuItem::sep("---Fat, Muscle & Height---"));
                items.push(MenuItem::slider(
                    "Body Fat (Skinny..Heavy)",
                    format!("{:+.2}", self.body_fat),
                    Action::AdjustBodyFat,
                    "Body fat / weight morph (-1.50 Ultra Skinny | 0.00 Normal | +1.00 Max Fat | +2.00 Super Fat)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Body Muscle (Lean..Jacked)",
                    format!("{:+.2}", self.body_muscle),
                    Action::AdjustBodyMuscle,
                    "Muscle / brawniness morph (-0.50 Untoned | 0.00 Normal | +1.00 Ripped | +2.00 Hulk Muscle)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Body Height / Scale",
                    format!("{:.2}x", self.body_physique_scale),
                    Action::AdjustBodyPhysiqueScale,
                    "Native metabolism physique scale (0.50x Mini - 1.00x Normal - 2.00x Giant)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Lock Fat/Muscle Across Outfits",
                    self.lock_body_physique,
                    Action::ToggleLockPhysique,
                    "Automatically re-applies your Fat, Muscle & Height whenever you change outfits",
                    true,
                ));
                items.push(MenuItem::sep("---Quick Physique Presets---"));
                items.push(MenuItem::option("Preset: Skinny / Lean", Action::ApplyPhysiqueQuickPreset(0), "Fat -1.00 | Muscle 0.00 | Scale 1.00x", true));
                items.push(MenuItem::option("Preset: Athletic / Fit", Action::ApplyPhysiqueQuickPreset(1), "Fat -0.25 | Muscle +0.75 | Scale 1.00x", true));
                items.push(MenuItem::option("Preset: Shredded / Ripped", Action::ApplyPhysiqueQuickPreset(2), "Fat -0.75 | Muscle +1.25 | Scale 1.00x", true));
                items.push(MenuItem::option("Preset: Bodybuilder / Jacked", Action::ApplyPhysiqueQuickPreset(3), "Fat +0.20 | Muscle +1.60 | Scale 1.05x", true));
                items.push(MenuItem::option("Preset: Heavy / Max Fat", Action::ApplyPhysiqueQuickPreset(4), "Fat +1.40 | Muscle 0.00 | Scale 1.00x", true));
                items.push(MenuItem::option("Preset: Absolute Unit (Hulk)", Action::ApplyPhysiqueQuickPreset(5), "Fat +0.85 | Muscle +1.75 | Scale 1.25x", true));
                items.push(MenuItem::option("Reset Body to Default", Action::ResetBodyPhysique, "Resets Fat (0.00), Muscle (0.00) & Scale (1.00x) back to default", true));
                items.push(MenuItem::sep("---Engine Body Build Presets (0-15)---"));
                items.push(MenuItem::slider(
                    "Native Body Build Preset",
                    format!("Build #{} / 16", self.body_preset_idx),
                    Action::CycleNativeBodyPreset,
                    "Steps across all 16 native engine body-morph presets from body_morph_table",
                    true,
                ));
                items.push(MenuItem::option(
                    "Apply Selected Engine Build",
                    Action::ApplyNativeBodyPreset,
                    "Applies the chosen native body-morph preset directly to your character",
                    true,
                ));
            }

            SubmenuId::BodyProfiles => {
                let w4 = hook::wave4_status();
                let w6 = hook::wave6_status();
                let cal_lbl = match self.calorie_balance_mode {
                    -1 => "Lean / Cut (-)",
                    1 => "Bulk / Heavy (+)",
                    _ => "Balanced (0)",
                };
                let shape_lbl = trainer::OFFICIAL_BODY_SHAPE_PRESETS
                    [self.official_body_shape_idx % trainer::OFFICIAL_BODY_SHAPE_PRESETS.len()]
                .label;
                let rel_mode_lbl = match self.relationship_tier {
                    0 => "Frosty (Broken)",
                    1 => "1/4 (Strained)",
                    2 => "2/4 (Steady)",
                    3 => "3/4 (Close)",
                    _ => "4/4 (Inseparable)",
                };
                let rel_score_lbl = if self.relationship_score < 0 {
                    "Auto (Tier Midpoint)".into()
                } else {
                    format!("{} / 100", self.relationship_score)
                };
                let live_rel_lbl = if !w6.rel_mgr_valid {
                    "Pending Refresh".into()
                } else if w6.rel_frosty {
                    format!(
                        "Frosty ({}){}",
                        w6.rel_score,
                        if w6.rel_frozen { " [LOCKED]" } else { "" }
                    )
                } else {
                    format!(
                        "{}/4 (Score {}){}",
                        (w6.rel_tier + 1).clamp(1, 4),
                        w6.rel_score,
                        if w6.rel_frozen { " [LOCKED]" } else { "" }
                    )
                };
                const TEMP_TARGETS: [&str; 4] = [
                    "Active Protagonist",
                    "Protagonist 1",
                    "Protagonist 2",
                    "Both Protagonists",
                ];
                const TEMP_PRESETS: [&str; 6] = [
                    "0: Extreme / Psycho (HUD 0)",
                    "1: Ruthless (HUD 1)",
                    "2: Violent (HUD 2)",
                    "3: Hardened (HUD 3)",
                    "4: Professional / Neutral (HUD 4)",
                    "Custom Raw Score",
                ];
                let temp_target_lbl = TEMP_TARGETS[(self.temp_target_idx as usize) % TEMP_TARGETS.len()];
                let temp_preset_lbl = TEMP_PRESETS[(self.criminal_tier.clamp(0, 5) as usize) % TEMP_PRESETS.len()];
                let live_temp_lbl = if w6.temp_active_char_key != 0 {
                    format!(
                        "Act HUD {} ({:.0}){} | P1 {:.0} | P2 {:.0}",
                        w6.temp_active_hud,
                        w6.temp_active_score,
                        if w6.temp_active_lock == 3 { " [L]" } else { "" },
                        w6.temp_p0_score,
                        w6.temp_p1_score
                    )
                } else {
                    "Pending Refresh".into()
                };
                items.push(MenuItem::sep("---Engine Stats & Phone Sync---"));
                items.push(MenuItem::option(
                    &format!("Scan / Refresh Engine Stats ({} Found)", w4.stats_scanned),
                    Action::ScanLiveStats,
                    "Walks CStatMap SwissTable dynamically (zero hardcoded stat hashes)",
                    true,
                ));
                items.push(MenuItem::submenu(
                    &format!("Browse All Engine Stats ({})", w4.stats_scanned),
                    SubmenuId::LiveStatsBrowser,
                    "Search, inspect & edit EVERY discovered CStatMap stat in memory",
                    true,
                ));
                items.push(MenuItem::option(
                    "Dump All Stats to TSV",
                    Action::DumpLiveStatsTsv,
                    "Writes all discovered stats to GotTwoApples/live_stats_dump.tsv",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Discovered Stats",
                    format!("Fit {} | Rel {} | Prof {}", w4.fitness_stats_found, w4.relationship_stats_found, w4.criminal_stats_found),
                    "Runtime stats matched across Fitness, Relationship & Criminal categories",
                    true,
                ));
                items.push(MenuItem::sep("---Phone Body, Morphs & Fitness---"));
                items.push(MenuItem::submenu(
                    &format!("Granular Body Morphs ({} Sliders)", self.body_morph_catalog.len()),
                    SubmenuId::BodyMorphs,
                    "Fine-tune all 27 official body proportion expressions (chest, waist, hips, arms, legs, posture) on Player or Nearby NPCs",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Metabolic Rate / Body Weight",
                    cal_lbl.into(),
                    Action::CycleCalorieBalance,
                    "Drives native ped metabolism component & active protagonist Current Level: Body Weight",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Gym Fat / Weight Level",
                    format!("Lv. {} / 5", self.gym_fat_level),
                    Action::AdjustGymFatLevel,
                    "Sets Phone Fitness Body Weight Level (1..=5) AND live 3D protagonist weight/belly/metabolism immediately",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Gym Muscle / Strength Level",
                    format!("Lv. {} / 5", self.strength_level),
                    Action::AdjustStrengthLevel,
                    "Sets Phone Fitness Muscle Level (1..=5), Health Max (0..100) AND live 3D muscle sculpt immediately",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Gym Cardio Level",
                    format!("Lv. {} / 5", self.cardio_level),
                    Action::AdjustCardioLevel,
                    "Sets Phone Fitness Cardio Level (1..=5) & Stamina Max (0..100 scale)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Gym Focus Level",
                    format!("Lv. {} / 5", self.focus_level),
                    Action::AdjustFocusLevel,
                    "Sets Phone Fitness Focus Level (1..=5), Focus Max & Special Ability Max (0..100 scale)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Max All Gym Stats (Lv. 5)",
                    Action::MaxAllGymStats,
                    "Sets Muscle=5, Cardio=5, Focus=5, Fat=3 (Athletic), all Max Attribute Bars=100 & updates live 3D body",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Character Height (cm)",
                    format!("{} cm", self.body_height_cm),
                    Action::AdjustBodyHeightCm,
                    "Native 16-byte aligned set_ped_height_cm (120 - 240 cm)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Official Body Shape Preset",
                    shape_lbl.into(),
                    Action::CycleOfficialBodyShape,
                    "Select any of the 16 official BodyShapePresets (Thin, Muscle, Belly, Linebacker, etc.)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Apply Selected Body Shape Preset",
                    Action::ApplyOfficialBodyShape,
                    "Applies the chosen official BodyShapePreset across mesh + MetaPed expressions + stats",
                    true,
                ));
                items.push(MenuItem::option(
                    "Sync All Body & Workout Stats Now",
                    Action::SyncBodyNutritionNow,
                    "Commits Fat, Muscle, Height, Metabolism & exact active-protagonist Fitness stats cleanly",
                    true,
                ));
                items.push(MenuItem::sep("---Relationship Status---"));
                items.push(MenuItem::tag(
                    "Relationship",
                    live_rel_lbl,
                    "Direct readback from the save-persisted Relationship manager singleton",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Relationship Status Mode",
                    rel_mode_lbl.into(),
                    Action::AdjustRelationshipTier,
                    "Select Frosty (Broken) or 1/4, 2/4, 3/4, 4/4 — writes directly to the save-persisted Relationship manager",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Relationship Score Override",
                    rel_score_lbl,
                    Action::AdjustRelationshipScore,
                    "Auto (live threshold midpoint) or exact 0 - 100 score (fires HUD/event bus notification)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Apply Relationship Status Now",
                    Action::ApplyRelationshipProfile,
                    "Commits exact Relationship tier/score (or Frosty) into the save-persisted manager with zero CStatMap side effects",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Lock Relationship Status (Native)",
                    self.rel_locked,
                    Action::ToggleRelationshipLock,
                    "Engages native engine Relationship freeze flag + 60-tick drift guard so gameplay cannot alter it",
                    true,
                ));
                items.push(MenuItem::sep("---Criminal Profile / Temperament---"));
                items.push(MenuItem::tag(
                    "Criminal Profile",
                    live_temp_lbl,
                    "Temperament HUD tier & score readback for Active, Protagonist 1 & Protagonist 2",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Profile Target",
                    temp_target_lbl.into(),
                    Action::CycleTemperamentTarget,
                    "Choose Active Protagonist, Protagonist 1, Protagonist 2, or Both Protagonists (works even offscreen)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Temperament Preset",
                    temp_preset_lbl.into(),
                    Action::AdjustCriminalTier,
                    "Dynamically probes engine thresholds to hit the exact HUD tier (0 - 4) or Custom Raw Score",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Temperament Raw Score",
                    format!("{:+.0}", self.temp_raw_score),
                    Action::AdjustCriminalScore,
                    "Direct save-persisted Temperament float score (-250 extreme .. +50 neutral; picked up by HUD on next frame)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Apply Criminal Profile Now",
                    Action::ApplyCriminalProfile,
                    "Writes exact Temperament score directly to the save-persisted manager (NEVER touches lifetime crime/kill stats)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Lock Criminal Profile (Native)",
                    self.temp_locked,
                    Action::ToggleTemperamentLock,
                    "Writes native engine Temperament lock mode (3) + 60-tick guard preventing gameplay profile shifts",
                    true,
                ));
                items.push(MenuItem::option(
                    "Refresh Relationship & Profile Readback",
                    Action::RefreshWave6Status,
                    "Re-polls Relationship & Temperament values directly from engine memory",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Session Ops",
                    format!("Rel {} | Prof {} | Stats {}", w6.rel_ops_ok, w6.temp_ops_ok, w4.stat_writes_ok),
                    "Verified Relationship, Temperament & Fitness stat writes this session",
                    true,
                ));
            }

            SubmenuId::BodyMorphs => {
                let w6 = hook::wave6_status();
                let reg_lbl = self
                    .body_morph_regions
                    .get(self.body_morph_region_idx)
                    .map(String::as_str)
                    .unwrap_or("All");
                items.push(MenuItem::sep("---Granular Body Proportion Controls---"));
                items.push(MenuItem::toggle(
                    "Target: Nearest Human NPC",
                    self.body_morph_target_npc,
                    Action::ToggleBodyMorphTargetNpc,
                    "OFF = Edit Player ped | ON = Edit closest safe human world NPC (strictly skips animals & dead peds)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Body Region Filter",
                    reg_lbl.to_owned(),
                    Action::CycleBodyMorphRegion,
                    "Filter the 27 official body morph expressions by anatomical region",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Extended Overdrive Range (-1.5..+2.0)",
                    self.body_morph_overdrive,
                    Action::ToggleBodyMorphOverdrive,
                    "OFF = Official safe bounds | ON = Extended creative exaggeration range (-1.50 to +2.00)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Reset All Body Morphs (0.0)",
                    Action::ResetAllBodyMorphs,
                    "Resets all 27 body proportion expressions back to 0.0 and clears locked morph overrides",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Active Morph Overrides",
                    format!("{} locked | {} applied", w6.active_body_morph_overrides, w6.body_morphs_applied),
                    "Non-zero player morph overrides automatically re-apply across outfit swaps when Lock Physique is ON",
                    true,
                ));
                items.push(MenuItem::sep(&format!(
                    "---Body Morph Sliders ({} / {})---",
                    self.filtered_body_morph_indices.len(),
                    self.body_morph_catalog.len()
                )));
                if self.body_morph_catalog.is_empty() {
                    items.push(MenuItem::tag(
                        "No Body Morphs Loaded",
                        "Schema v4 names.json".into(),
                        "Deploy Schema v4 names.json to GotTwoApples/ and press Ctrl+F7.",
                        false,
                    ));
                } else {
                    for &orig_idx in &self.filtered_body_morph_indices {
                        if let Some(m) = self.body_morph_catalog.get(orig_idx) {
                            let val = self.body_morph_values.get(orig_idx).copied().unwrap_or(0.0);
                            items.push(MenuItem::slider(
                                &format!("{} [{}]", m.name, m.region),
                                format!("{val:+.2}"),
                                Action::AdjustBodyMorph(orig_idx),
                                &format!(
                                    "Region: {} | Official [{:.2}..{:.2}] | Hash 0x{:08X} (Left/Right = Adjust Live)",
                                    m.region, m.min, m.max, m.expr_hash
                                ),
                                true,
                            ));
                        }
                    }
                }
            }

            SubmenuId::TattooStudio => {
                let w6 = hook::wave6_status();
                let zone_lbl = self
                    .tattoo_zones
                    .get(self.tattoo_zone_idx)
                    .map(String::as_str)
                    .unwrap_or("All");
                items.push(MenuItem::sep("---Tattoo Target & Atomic Removal---"));
                items.push(MenuItem::toggle(
                    "Target: Nearest Human NPC",
                    self.tattoo_target_npc,
                    Action::ToggleTattooTargetNpc,
                    "OFF = Apply/Remove tattoos on Player | ON = Apply/Remove tattoos on nearest safe human NPC",
                    true,
                ));
                items.push(MenuItem::option(
                    "Remove ALL Tattoos (1-Click Atomic)",
                    Action::RemoveAllTattoos,
                    "Removes EVERY tattoo across all 140 placement slots in ONE single ~0.05 ms native batch call",
                    true,
                ));
                items.push(MenuItem::option(
                    &format!("Remove Current Zone Tattoos ({zone_lbl})"),
                    Action::RemoveCurrentZoneTattoos,
                    "Removes all tattoos in the currently selected anatomical zone in one atomic call",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Tattoo Session Telemetry",
                    format!(
                        "{} applied | {} rem ({} slots)",
                        w6.tattoos_applied, w6.tattoos_removed_ops, w6.last_tattoo_cats_removed
                    ),
                    "Count of tattoos equipped and atomic batch slot removals performed",
                    true,
                ));
                items.push(MenuItem::sep("---Filter & Search---"));
                items.push(MenuItem::slider(
                    "Anatomical Zone Filter",
                    zone_lbl.to_owned(),
                    Action::CycleTattooZone,
                    "Filter the 1,458 catalog tattoos by anatomical placement zone (13 zones)",
                    true,
                ));
                let search_lbl = if self.tattoo_search.is_empty() {
                    "Search Tattoos...".into()
                } else {
                    format!("Search: \"{}\"", self.tattoo_search)
                };
                items.push(MenuItem::option(
                    &search_lbl,
                    Action::OpenTextPrompt(TextPromptKind::TattooSearch),
                    "Filter tattoos by name, zone, slot, gender, or 32-bit hex hash",
                    true,
                ));
                if !self.tattoo_search.is_empty() {
                    items.push(MenuItem::option(
                        "Clear Tattoo Search",
                        Action::ClearTattooSearch,
                        "Clears active tattoo text search filter",
                        true,
                    ));
                }
                items.push(MenuItem::sep(&format!(
                    "---Tattoo Catalog ({} / {})---",
                    self.filtered_tattoo_indices.len(),
                    self.tattoo_catalog.len()
                )));
                if self.tattoo_catalog.is_empty() {
                    items.push(MenuItem::tag(
                        "No Tattoos Loaded",
                        "Schema v4 names.json".into(),
                        "Deploy Schema v4 names.json to GotTwoApples/ and press Ctrl+F7.",
                        false,
                    ));
                } else {
                    for &orig_idx in self.filtered_tattoo_indices.iter().take(240) {
                        if let Some(t) = self.tattoo_catalog.get(orig_idx) {
                            items.push(MenuItem::option(
                                &format!("{} [{}]", t.name, t.zone),
                                Action::ApplyCatalogTattoo(orig_idx),
                                &format!(
                                    "Zone: {} | Slot: {} | {} | Item 0x{:08X} | Cat 0x{:08X}",
                                    t.zone, t.slot, t.gender, t.item_hash, t.cat_hash
                                ),
                                true,
                            ));
                        }
                    }
                    if self.filtered_tattoo_indices.len() > 240 {
                        items.push(MenuItem::tag(
                            "More Tattoos Available",
                            format!("Showing 240 of {} — use Zone/Search", self.filtered_tattoo_indices.len()),
                            "Use Zone Filter or Search Tattoos to narrow the 1,458-entry catalog instantaneously",
                            true,
                        ));
                    }
                }
            }

            SubmenuId::LiveStatsBrowser => {
                const STAT_FILTERS: [&str; 5] = ["All", "Fitness", "Relationship", "Criminal", "Other"];
                const STAT_STEPS: [i32; 5] = [1, 5, 10, 25, 100];
                let step = STAT_STEPS[self.live_stat_step_idx % STAT_STEPS.len()];
                let flt_lbl = STAT_FILTERS[self.live_stat_filter_idx % STAT_FILTERS.len()];
                let search_lbl = if self.live_stat_search.is_empty() {
                    "Search Engine Stats...".into()
                } else {
                    format!("Search: \"{}\"", self.live_stat_search)
                };
                items.push(MenuItem::option(
                    &search_lbl,
                    Action::OpenTextPrompt(TextPromptKind::LiveStatSearch),
                    "Filter discovered CStatMap stats by name or hex hash (Enter = Apply)",
                    true,
                ));
                if !self.live_stat_search.is_empty() {
                    items.push(MenuItem::option(
                        "Clear Stat Search",
                        Action::ClearLiveStatSearch,
                        "Show all stats in active category",
                        true,
                    ));
                }
                items.push(MenuItem::slider(
                    "Stat Category Filter",
                    flt_lbl.into(),
                    Action::CycleLiveStatFilter,
                    "Filter: All -> Fitness -> Relationship -> Criminal -> Other",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Edit Increment Step",
                    format!("+/- {step}"),
                    Action::CycleLiveStatStep,
                    "Step delta used when pressing Left/Right or Enter on any stat row",
                    true,
                ));
                items.push(MenuItem::option(
                    "Refresh CStatMap",
                    Action::ScanLiveStats,
                    "Re-scans CStatMap & refreshes int/float/bool values",
                    true,
                ));
                let matched = self.filtered_live_stats();
                let total_matched = matched.len();
                let capped = total_matched.min(400);
                items.push(MenuItem::sep(&format!(
                    "---Stats ({capped} / {total_matched} Shown)---"
                )));
                if matched.is_empty() {
                    items.push(MenuItem::tag(
                        "No Stats Found",
                        "Scan First".into(),
                        "Click 'Refresh CStatMap' or clear search/filter above.",
                        true,
                    ));
                } else {
                    for (orig_idx, s) in matched.into_iter().take(400) {
                        let val_str = match s.base_type {
                            2 => format!("{:.2}", s.float_val),
                            4 => if s.bool_val { "TRUE".into() } else { "FALSE".into() },
                            _ => format!("{}", s.int_val),
                        };
                        items.push(MenuItem::slider(
                            &format!("[{}] {}", s.category.tag(), s.name),
                            val_str,
                            Action::EditLiveStat(orig_idx),
                            &format!(
                                "Left/Right = +/-{step}, Enter = +{step}/Toggle | Type {} | ID 0x{:08X}:0x{:08X}:0x{:08X}",
                                trainer::stat_base_type_tag(s.base_type),
                                s.id.base_hash, s.id.perm_hash, s.id.prefix_hash
                            ),
                            true,
                        ));
                    }
                }
            }

            SubmenuId::PlayerAnimations => {
                let carry_on = (hook::active_loop_mask_ex() & hook::LOOP_EX_CARRY_PED) != 0;
                items.push(MenuItem::sep("---Full In-Game Animation Player---"));
                items.push(MenuItem::submenu(
                    &format!("Animation Player ({} Clips)", self.anim_catalog.len()),
                    SubmenuId::AnimationPlayer,
                    "Browse & play dances, emotes, gestures, smoke/drink, fitness, sit/lean & surrender on Player or NPCs",
                    true,
                ));
                items.push(MenuItem::sep("---World Scenarios & Emotes---"));
                items.push(MenuItem::option("Use Nearest World Scenario", Action::PlayerEmoteAction(0), "Native TASK_USE_NEAREST_SCENARIO_TO_POS with enter anim (sit, lean, ATM, prop)", true));
                items.push(MenuItem::option("Hands Up / Surrender", Action::PlayerEmoteAction(1), "Native TASK_HANDS_UP (clean NULL facing + surrender pose)", true));
                items.push(MenuItem::option("Alert / Guard Stance", Action::PlayerEmoteAction(2), "Native SET_PED_STANCE(Alert) tactical combat readiness posture", true));
                items.push(MenuItem::option("Crouch Stance", Action::PlayerEmoteAction(3), "Native SET_PED_STANCE(Crouch) immediate crouch posture", true));
                items.push(MenuItem::option("Low Stealth Crouch", Action::PlayerEmoteAction(7), "Native SET_PED_STANCE(LowStealth) low-profile stealth stance", true));
                items.push(MenuItem::option("Prone / Low Crawl", Action::PlayerEmoteAction(4), "Native SET_PED_STANCE(Prone) authentic prone tactical crawl", true));
                items.push(MenuItem::option("Cower / Take Cover", Action::PlayerEmoteAction(8), "Native TASK_COWER defensive crouch/duck animation", true));
                items.push(MenuItem::option("Play Dead / Ragdoll Drop", Action::PlayerEmoteAction(5), "Native GIVE_PED_NM_MESSAGE relaxed ragdoll collapse in place", true));
                items.push(MenuItem::option("Clear Tasks / Stand Up", Action::PlayerEmoteAction(6), "Resets stance to Standing & clears active tasks immediately", true));
                items.push(MenuItem::sep("---Tactical Ped Actions---"));
                items.push(MenuItem::option("Restrain / Handcuff Nearest Ped", Action::RestrainNearestPed, "Hands up + native handcuffs + bound ankles on nearest human NPC within 14m", true));
                items.push(MenuItem::option("Unrestrain / Free Nearest Ped", Action::UnrestrainNearestPed, "Removes handcuffs/ankle-binds, unfreezes & clears tasks on last restrained or nearest human NPC", true));
                items.push(MenuItem::toggle("Body Carry Nearest Ped", carry_on, Action::ToggleCarryNearestPed, "Picks up / drops nearest NPC onto your shoulder", true));
            }

            SubmenuId::PlayAsAnimals => {
                let w3 = hook::wave3_status();
                items.push(MenuItem::sep("---Animal Controls & Safeguards---"));
                items.push(MenuItem::tag(
                    "Active Animal / Skin",
                    truncate_menu_label(&self.active_skin_label, 22),
                    "Currently active player model (aquatic animals auto-enable dry-land damage proof)",
                    true,
                ));
                if hook::orig_player_skin_hash64() != 0 {
                    items.push(MenuItem::option(
                        "Restore Original Character",
                        Action::RestoreOriginalSkin,
                        "Swaps cleanly back to your Story Mode protagonist",
                        true,
                    ));
                }
                items.push(MenuItem::option(
                    "Random Fur / Scale Variation",
                    Action::RandomizePedVariation,
                    "Calls native SET_PED_RANDOM_VARIATION to cycle animal fur, scales, or feathers",
                    true,
                ));
                items.push(MenuItem::option(
                    "Teleport to Deep Ocean Water",
                    Action::TeleportToOcean,
                    "Warps straight into open offshore ocean water (ideal for sharks, dolphins & fish)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Animal Jump (Spacebar / A / Cross)",
                    self.cfg.animal_jump,
                    Action::ToggleAnimalJump,
                    "Tap Spacebar or Gamepad A/Cross while playing as an animal to leap cleanly forward & upward",
                    true,
                ));
                items.push(MenuItem::option(
                    "Jump Now",
                    Action::TriggerAnimalJump,
                    "Immediately performs a crisp animal jump arc forward & upward",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Bird Flight Boost (Spacebar)",
                    self.bird_flight_boost,
                    Action::ToggleBirdFlightBoost,
                    "Hold Spacebar / Jump on foot for gentle upward + forward flight lift when playing as birds",
                    true,
                ));
                items.push(MenuItem::sep("---Browse Playable Animals---"));
                let search_lbl = if self.animal_search.is_empty() {
                    "Search Animals...".into()
                } else {
                    format!("Search: \"{}\"", self.animal_search)
                };
                items.push(MenuItem::option(
                    &search_lbl,
                    Action::OpenTextPrompt(TextPromptKind::AnimalSearch),
                    "Filter animals by species, name, or hex hash (dogs, gators, sharks, birds, wildlife)",
                    true,
                ));
                if !self.animal_search.is_empty() {
                    items.push(MenuItem::option(
                        "Clear Animal Search",
                        Action::ClearAnimalSearch,
                        "Show all discovered playable animals",
                        true,
                    ));
                }
                let scan_lbl = if self.live_peds.is_empty() {
                    "Scan Animal Models".into()
                } else {
                    format!("Rescan Animals ({} Found)", self.filtered_animal_indices.len())
                };
                items.push(MenuItem::option(
                    &scan_lbl,
                    Action::ScanLivePeds,
                    "Scans the model table for all playable animal models",
                    true,
                ));
                if !self.filtered_animal_indices.is_empty() {
                    items.push(MenuItem::sep(&format!(
                        "---Animals ({} | AnimalMode={})---",
                        self.filtered_animal_indices.len(),
                        if w3.is_animal_player { "ON" } else { "OFF" }
                    )));
                    for &idx in &self.filtered_animal_indices {
                        let p = &self.live_peds[idx];
                        let aq = is_aquatic_animal_name(&p.display_name, &p.model_name);
                        let row = truncate_menu_label(
                            &if aq {
                                format!("{} [Aquatic]", p.display_name)
                            } else {
                                p.display_name.clone()
                            },
                            36,
                        );
                        let desc = if p.model_name.is_empty() {
                            format!("Play as {} (0x{:016X})", p.display_name, p.hash64)
                        } else {
                            format!(
                                "Play as {} [{}] (0x{:016X}){}",
                                p.display_name,
                                p.model_name,
                                p.hash64,
                                if aq { " — Auto-Godmode Aquatic" } else { "" }
                            )
                        };
                        items.push(MenuItem::option(
                            &row,
                            Action::BecomeAnimalSkin(idx),
                            &desc,
                            true,
                        ));
                    }
                } else if !self.live_peds.is_empty() {
                    items.push(MenuItem::tag(
                        "No Animals Match Search",
                        "0 Found".into(),
                        "Clear Animal Search above to browse all playable animals.",
                        true,
                    ));
                }
            }

            SubmenuId::WardrobePartTransfer => {
                let w3 = hook::wave3_status();
                let (inspected_mp, inspected) = hook::inspected_metaped_parts();
                let click_mode_lbl = if self.part_click_remove_mode {
                    "Remove Part"
                } else {
                    "Copy Single Part"
                };
                items.push(MenuItem::sep("---Inspect & Copy Clothes---"));
                items.push(MenuItem::option(
                    "Inspect Current Ped Clothes",
                    Action::InspectPedParts(false),
                    "Reads every equipped MetaPed clothing/hair part from your current character",
                    true,
                ));
                items.push(MenuItem::option(
                    "Copy Nearest NPC's Clothes",
                    Action::InspectPedParts(true),
                    "Reads & copies every equipped MetaPed clothing part from the nearest NPC (25m)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Copy All Inspected -> Clipboard",
                    Action::CopyAllInspectedParts,
                    "Copies all currently inspected clothing parts into the Cross-Ped Transfer clipboard",
                    true,
                ));
                items.push(MenuItem::option(
                    "Save Clipboard Preset... (.json)",
                    Action::OpenTextPrompt(TextPromptKind::SavePartPreset),
                    "Saves copied/inspected clothing parts to GotTwoApples/saved_outfits.json",
                    true,
                ));
                items.push(MenuItem::sep("---Apply Cross-Ped Transfer---"));
                items.push(MenuItem::option(
                    &format!("Apply Clipboard -> Player ({})", self.part_clipboard.len()),
                    Action::ApplyClipboardParts(false),
                    "Streams & equips copied/saved clothing parts directly onto your current ped (skeleton-safe)",
                    true,
                ));
                items.push(MenuItem::option(
                    &format!("Apply Clipboard -> Nearest NPC ({})", self.part_clipboard.len()),
                    Action::ApplyClipboardParts(true),
                    "Dresses the nearest world NPC in your copied/saved clothing parts",
                    true,
                ));
                items.push(MenuItem::tag(
                    "MetaPed Queue / Applied",
                    format!("Q:{} | OK:{} | Skip:{}", w3.metaped_queue_len, w3.metaped_applied_count, w3.metaped_rejected_count),
                    "Async direct-equip streaming progress (incompatible gender parts safely skipped)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Part Row Click Action",
                    click_mode_lbl.into(),
                    Action::TogglePartClickMode,
                    "Choose whether selecting an inspected part below Copies it or Removes its category",
                    true,
                ));
                if !inspected.is_empty() {
                    let g_lbl = if inspected_mp == 1 { "Female" } else { "Male" };
                    items.push(MenuItem::sep(&format!(
                        "---Inspected Parts ({} | {g_lbl})---",
                        inspected.len()
                    )));
                    for (idx, part) in inspected.iter().enumerate() {
                        let nice = crate::names::lookup_wardrobe_item(part.item_hash)
                            .map(|it| format!("[{}] {}", it.slot, it.name))
                            .unwrap_or_else(|| {
                                format!(
                                    "Item 0x{:08X} (Cat 0x{:08X})",
                                    part.item_hash, part.category_hash
                                )
                            });
                        let row = truncate_menu_label(&nice, 36);
                        let desc = format!(
                            "{} — Item 0x{:08X}, Cat 0x{:08X} (Mode: {click_mode_lbl})",
                            nice, part.item_hash, part.category_hash
                        );
                        items.push(MenuItem::option(
                            &row,
                            Action::InteractInspectedPart(idx),
                            &desc,
                            true,
                        ));
                    }
                }
                if !self.saved_part_presets.is_empty() {
                    items.push(MenuItem::sep(&format!(
                        "---Saved Part Presets ({})---",
                        self.saved_part_presets.len()
                    )));
                    for (idx, preset) in self.saved_part_presets.iter().enumerate() {
                        let row = truncate_menu_label(
                            &format!("{} ({} parts)", preset.name, preset.parts.len()),
                            36,
                        );
                        items.push(MenuItem::option(
                            &row,
                            Action::ApplySavedPartPreset(idx),
                            "Loads preset into clipboard & equips onto Target Ped (Player/NPC)",
                            true,
                        ));
                    }
                }
            }

            SubmenuId::WardrobeItemsBrowser => {
                let slot_lbl = WARDROBE_SLOT_DEFS[self.wardrobe_item_slot_idx % WARDROBE_SLOT_DEFS.len()].0;
                let tgt_lbl = if self.wardrobe_target_npc { "Nearest NPC" } else { "Player" };
                let search_lbl = if self.wardrobe_item_search.is_empty() {
                    "Search Hair / Clothing...".into()
                } else {
                    format!("Search: \"{}\"", self.wardrobe_item_search)
                };
                items.push(MenuItem::sep("---Clothing, Hair & Accessories Browser---"));
                items.push(MenuItem::option(
                    &search_lbl,
                    Action::OpenTextPrompt(TextPromptKind::WardrobeItemSearch),
                    "Search hairstyles, grooming, shades, hats, watches, bags, shirts, dresses, pants & shoes",
                    true,
                ));
                if !self.wardrobe_item_search.is_empty() {
                    items.push(MenuItem::option(
                        "Clear Clothing Search",
                        Action::ClearWardrobeItemSearch,
                        "Show all items in the selected slot & gender filter",
                        true,
                    ));
                }
                items.push(MenuItem::slider(
                    "Gender Filter",
                    self.gender_filter_display_label(self.wardrobe_gender_filter_idx),
                    Action::CycleWardrobeGenderFilter,
                    "Filter items by Auto (Current Ped), Male, Female, Unisex, or All",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Hairstyles & Grooming Only",
                    self.wardrobe_grooming_only,
                    Action::ToggleWardrobeGroomingOnly,
                    "Quick-filter exclusively to Hair, Beards, Mustaches & Stubble",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Stack Mode (Merge Accessories)",
                    self.wardrobe_stack_mode,
                    Action::ToggleWardrobeStackMode,
                    "ON: merges single items/accessories into existing clothing (Hat + Shades + Watch + Bag + Shirt stack cleanly)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Clothing Slot Filter",
                    slot_lbl.into(),
                    Action::CycleWardrobeItemSlot,
                    "Filter across all 22 MetaPed slots: Hair, Hair Color (322), Beard, Shirts, Shades, Dresses, Bags, Hats & more",
                    true,
                ));
                let w9v = hook::wave9_status();
                let var_lbl = if w9v.last_item_var_count > 0 {
                    format!("#{} / {}", w9v.last_item_var_idx + 1, w9v.last_item_var_count)
                } else {
                    "Equip Item First".into()
                };
                items.push(MenuItem::slider(
                    "Last Equipped Texture / Color Variant",
                    var_lbl,
                    Action::CycleLastWardrobeItemVariant,
                    "Cycles ALL real engine var_hash texture/color variants of the item you just equipped (fixes dark clothes)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Equip Target Ped",
                    tgt_lbl.into(),
                    Action::ToggleWardrobeTargetNpc,
                    "Apply equipped hairstyle or clothing item onto Player or Nearest World NPC",
                    true,
                ));
                if self.wardrobe_item_slot_idx != 0 {
                    items.push(MenuItem::option(
                        &format!("Remove Active Slot ({slot_lbl})"),
                        Action::RemoveActiveWardrobeSlot,
                        "Removes the currently filtered MetaPed clothing/hair category from the Target Ped",
                        true,
                    ));
                }
                const MAX_VISIBLE_WARDROBE_ROWS: usize = 250;
                let matched = self.filtered_wardrobe_item_indices.len();
                let header = if matched > MAX_VISIBLE_WARDROBE_ROWS {
                    format!("---Items ({MAX_VISIBLE_WARDROBE_ROWS} of {matched} — Filter/Search)---")
                } else {
                    format!("---Items ({matched} / {})---", self.wardrobe_items_catalog.len())
                };
                items.push(MenuItem::sep(&header));
                for &idx in self.filtered_wardrobe_item_indices.iter().take(MAX_VISIBLE_WARDROBE_ROWS) {
                    let it = &self.wardrobe_items_catalog[idx];
                    let row = truncate_menu_label(&it.name, 36);
                    let glbl = crate::names::gender_label(&it.gender);
                    let desc = format!(
                        "Equip [{} | {}] {} (0x{:08X}) -> {tgt_lbl}",
                        it.slot, glbl, it.name, it.item_hash
                    );
                    items.push(MenuItem::option(
                        &row,
                        Action::EquipWardrobeCatalogItem(idx),
                        &desc,
                        true,
                    ));
                }
                if matched == 0 {
                    items.push(MenuItem::tag(
                        "No Items Loaded / Matched",
                        "0 Found".into(),
                        "Ensure GotTwoApples/names.json is present (Ctrl+F7 to reload) or adjust Gender/Slot filters.",
                        true,
                    ));
                }
            }

            SubmenuId::AnimationPlayer => {
                let w3 = hook::wave3_status();
                let cat_lbl = self
                    .anim_categories
                    .get(self.anim_category_idx)
                    .map(String::as_str)
                    .unwrap_or("All");
                let tgt_lbl = if self.anim_target_npc { "Nearest NPC" } else { "Player" };
                let search_lbl = if self.anim_search.is_empty() {
                    "Search Animations...".into()
                } else {
                    format!("Search: \"{}\"", self.anim_search)
                };
                items.push(MenuItem::sep("---Playback Controls---"));
                items.push(MenuItem::option(
                    &search_lbl,
                    Action::OpenTextPrompt(TextPromptKind::AnimSearch),
                    "Filter verified animations by name, category, or hex hash",
                    true,
                ));
                if !self.anim_search.is_empty() {
                    items.push(MenuItem::option(
                        "Clear Animation Search",
                        Action::ClearAnimSearch,
                        "Show all animations in the active category",
                        true,
                    ));
                }
                items.push(MenuItem::slider(
                    "Animation Category",
                    cat_lbl.into(),
                    Action::CycleAnimCategory,
                    "Filter across Dances, Strip & Pole, Emotes, Smoke & Drink, Fitness, Greetings, Sit & more",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Loop Animation",
                    self.anim_looped,
                    Action::ToggleAnimLooped,
                    "Sets TAF_LOOPING (0x1) so the selected clip loops smoothly until stopped",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Upper-Body Only (Walk While Animating)",
                    self.anim_upper_body,
                    Action::ToggleAnimUpperBody,
                    "Routes clip into Secondary Task Slot (ik_or_slot_flags = 1) so you can move freely while animating",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Hold Last Frame",
                    self.anim_hold_last,
                    Action::ToggleAnimHoldLast,
                    "Sets TAF_HOLD_LAST_FRAME (0x2) to freeze on the clip's final pose",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Target Ped",
                    tgt_lbl.into(),
                    Action::ToggleAnimTargetNpc,
                    "Play & stop selected animations on Player or Nearest World NPC",
                    true,
                ));
                items.push(MenuItem::option(
                    "Stop Animation (Graceful)",
                    Action::StopCatalogAnim(false),
                    "Clears both Secondary (Upper-Body) & Primary animation tasks cleanly",
                    true,
                ));
                items.push(MenuItem::option(
                    "Stop Animation (Instant Snap)",
                    Action::StopCatalogAnim(true),
                    "Cancels active animation immediately via clear_ped_tasks_immediately",
                    true,
                ));
                items.push(MenuItem::sep(&format!(
                    "---Clips ({} / {} | Played: {})---",
                    self.filtered_anim_indices.len(),
                    self.anim_catalog.len(),
                    w3.anim_play_count
                )));
                for &idx in &self.filtered_anim_indices {
                    let a = &self.anim_catalog[idx];
                    let row = truncate_menu_label(&a.name, 36);
                    let desc = format!(
                        "[{}] {} (dict 0x{:08X}, clip 0x{:08X}) -> {tgt_lbl}",
                        a.category, a.name, a.dict_hash, a.clip_hash
                    );
                    items.push(MenuItem::option(
                        &row,
                        Action::PlayCatalogAnim(idx),
                        &desc,
                        true,
                    ));
                }
                if self.filtered_anim_indices.is_empty() {
                    items.push(MenuItem::tag(
                        "No Animations Loaded / Matched",
                        "0 Found".into(),
                        "Ensure GotTwoApples/names.json is present (Ctrl+F7 to reload) or clear search.",
                        true,
                    ));
                }
            }

            SubmenuId::PlayerProofs => {
                const PROOFS: &[(u32, &str, &str)] = &[
                    (0, "Bullet Proof", "Immune to gunfire damage (eDamageProofFlags::Bullets = 0)"),
                    (1, "Fire Proof", "Immune to flames & burning (eDamageProofFlags::Flames = 1)"),
                    (2, "Collision Proof", "Immune to crash & fall impact (eDamageProofFlags::Collisions = 2)"),
                    (3, "Melee Proof", "Immune to melee & punches (eDamageProofFlags::Melee = 3)"),
                    (6, "Explosion Proof", "Immune to blast waves (eDamageProofFlags::Explosions = 6)"),
                    (11, "Projectile Proof", "Immune to rockets & grenades (eDamageProofFlags::Projectiles = 11)"),
                ];
                items.push(MenuItem::sep("---Individual Damage Proofs---"));
                for &(flag, name, desc) in PROOFS {
                    let on = (self.player_proofs_mask & (1u32 << flag)) != 0;
                    items.push(MenuItem::toggle(name, on, Action::TogglePlayerProof(flag), desc, true));
                }
            }

            SubmenuId::PedSpawner => {
                let (_, wep_name) = self.selected_ped_weapon();
                let role_lbl = PED_SPAWN_ROLES[(self.ped_spawn_role as usize) % PED_SPAWN_ROLES.len()];
                items.push(MenuItem::submenu("NPC Weapons & Combat", SubmenuId::NpcWeaponAssign, "Assign any weapon directly to Nearest or Nearby World NPCs & disarm safely (skips animals/dead peds)", true));
                items.push(MenuItem::sep("---Armed Squad & Combat AI---"));
                items.push(MenuItem::tag("Active Defenders", format!("{}", hook::bodyguard_count()), "Armed bodyguards in your squad protecting you & fighting threats", true));
                items.push(MenuItem::tag("Active Attackers", format!("{}", hook::attacker_count()), "Armed hostile hitmen actively hunting you & your defenders", true));
                items.push(MenuItem::slider("Spawn Role", role_lbl.into(), Action::CyclePedSpawnRole, "Choose whether newly spawned peds are Armed Defenders, Attackers or Neutral", true));
                items.push(MenuItem::slider("Squad Firearm", wep_name.clone(), Action::CyclePedWeapon, "Select Sandbox Engine firearm given & equipped on spawned Defenders & Attackers", true));
                items.push(MenuItem::toggle("Defender Invincibility", self.ped_spawn_invincible, Action::TogglePedSpawnInvincible, "Spawned Defending Bodyguards get native damage-proof God Mode", true));
                items.push(MenuItem::toggle("Bodyguards Follow Player", self.bodyguard_follow, Action::ToggleBodyguardFollow, "Auto-follows via TASK_FOLLOW_TO_OFFSET + warps stragglers to your flank", true));
                items.push(MenuItem::option("Summon Armed Bodyguard", Action::SpawnArmedDefender, "Spawns an armed Companion bodyguard in your player group who defends you", true));
                items.push(MenuItem::option("Summon Armed Attacking Hitman", Action::SpawnArmedAttacker, "Spawns an armed HATES_PLAYER enemy with TASK_COMBAT_PED targeting you", true));
                items.push(MenuItem::option("Spawn Bodyguard Escort Car", Action::SpawnEscortConvoy, "Spawns an armored escort car + 2 armed Defenders who drive & escort you", true));
                let w9 = hook::wave9_status();
                let wave_status = if w9.wave_active {
                    format!("Wave #{} | {}/{} Alive | {} Kills", w9.wave_number, w9.wave_alive, w9.wave_target_total, w9.wave_kills)
                } else {
                    "Idle".into()
                };
                items.push(MenuItem::sep("---Wave Survival Arena---"));
                items.push(MenuItem::tag(
                    "Wave Survival Status",
                    wave_status,
                    "Escalating combat waves strictly capped at <= 6 simultaneous hostile peds for zero streaming lag",
                    true,
                ));
                items.push(MenuItem::option(
                    if w9.wave_active {
                        "Restart Wave Survival (Wave 1)"
                    } else {
                        "Start Wave Survival Arena"
                    },
                    Action::StartWaveSurvival,
                    "Starts escalating hostile NPC waves armed with your selected Squad Firearm (<= 6 active at once)",
                    true,
                ));
                if w9.wave_active {
                    items.push(MenuItem::option(
                        "Escalate To Next Wave Now",
                        Action::AdvanceWaveSurvival,
                        "Immediately advances the Wave Survival counter and spawns the next tougher wave",
                        true,
                    ));
                    items.push(MenuItem::option(
                        "Stop & Despawn Wave Arena",
                        Action::StopWaveSurvival,
                        "Ends Wave Survival cleanly and removes all spawned wave hostiles",
                        true,
                    ));
                }
                let ride_on = (hook::active_loop_mask_ex() & hook::LOOP_EX_ANIMAL_RIDE) != 0;
                items.push(MenuItem::option("Summon Tamed Pet Companion", Action::SummonPetCompanion, "Spawns an invincible friendly pet/companion ped that follows you", true));
                items.push(MenuItem::toggle("Ride Nearest Ped (Mount)", ride_on, Action::ToggleRideNearestPed, "Classic GotTwoApples AnimalRiding: mount nearest ped & steer with WASD + Space", true));
                items.push(MenuItem::option("Warp Into Nearest Train / Rail Car", Action::WarpToNearestTrain, "Scans g_VehiclePool up to 800m for a train/rail car and warps you aboard", true));
                items.push(MenuItem::option("Spawn 3v3 3v3 Squad Shootout", Action::SpawnGangWar3v3, "Spawns 3 Armed Defenders vs 3 Armed Attackers in an instant street shootout", true));
                items.push(MenuItem::sep("---Squad Orders & Cleanup---"));
                items.push(MenuItem::option("Order: Attack Nearest Threat", Action::CommandDefenders(0), "Orders all Defenders to engage the closest attacker or nearby hostile ped", true));
                items.push(MenuItem::option("Order: Regroup & Follow Me", Action::CommandDefenders(1), "Orders all Defenders into tight formation via TASK_FOLLOW_TO_OFFSET", true));
                items.push(MenuItem::option("Order: Hold & Guard Position", Action::CommandDefenders(2), "Orders all Defenders to hold ground via TASK_GUARD_CURRENT_POSITION", true));
                items.push(MenuItem::option("Order: Hands Up (Surrender)", Action::CommandDefenders(3), "Orders Defenders to put their hands up via TASK_HANDS_UP", true));
                items.push(MenuItem::option("Arm All Defenders (Selected Gun)", Action::ArmAllBodyguards, "Equips all active Defending Bodyguards with your selected Squad Firearm", true));
                items.push(MenuItem::option("Dismiss All Attackers", Action::ClearAttackers, "Safely removes all spawned hostile Attackers via DestroyEntity", true));
                items.push(MenuItem::option("Dismiss All Defenders", Action::ClearBodyguards, "Safely removes all spawned Defending Bodyguards via DestroyEntity", true));
                items.push(MenuItem::sep("---Ped Model Catalog---"));
                let pfilter_lbl = PED_CATEGORY_FILTERS[self.ped_filter_idx % PED_CATEGORY_FILTERS.len()];
                let filter_lbl = if self.ped_search.is_empty() {
                    "Search Peds...".into()
                } else {
                    format!("Search: \"{}\"", self.ped_search)
                };
                items.push(MenuItem::option(&filter_lbl, Action::OpenTextPrompt(TextPromptKind::PedSearch), "Type to filter ped models by name, model name, or hex hash", true));
                if !self.ped_search.is_empty() {
                    items.push(MenuItem::option("Clear Ped Search", Action::ClearPedSearch, "Show full ped catalog", true));
                }
                items.push(MenuItem::slider("Ped Category Filter", pfilter_lbl.into(), Action::CyclePedFilter, "Filter: All -> Named Only -> Story / Players -> NPCs -> Animals", true));
                let scan_lbl = if self.live_peds.is_empty() {
                    "Scan Sandbox Engine Ped Table".into()
                } else {
                    format!("Rescan Peds ({} Found)", self.live_peds.len())
                };
                items.push(MenuItem::option(&scan_lbl, Action::ScanLivePeds, "Walks g_PedPool & g_ModelInfoHashTable for MI_TYPE_PED models", true));
                if !self.live_peds.is_empty() {
                    let shown = self.filtered_ped_indices.len();
                    let header = if shown == self.live_peds.len() {
                        format!("---Ped Models ({shown})---")
                    } else {
                        format!("---Ped Models ({shown} / {})---", self.live_peds.len())
                    };
                    items.push(MenuItem::sep(&header));
                    for &idx in &self.filtered_ped_indices {
                        let p = &self.live_peds[idx];
                        let desc = if p.model_name.is_empty() {
                            format!(
                                "Spawn {} as {} armed with {} (0x{:016X})",
                                p.display_name, role_lbl, wep_name, p.hash64
                            )
                        } else {
                            format!(
                                "Spawn {} ({}) as {} armed with {} (0x{:016X})",
                                p.display_name, p.model_name, role_lbl, wep_name, p.hash64
                            )
                        };
                        let row_label = truncate_menu_label(&p.name, 36);
                        items.push(MenuItem::option(
                            &row_label,
                            Action::SpawnLivePed { idx, bodyguard: self.ped_spawn_role == 1 },
                            &desc,
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Ped,
                            title: p.name.clone(),
                            subtitle: format!("{}  •  0x{:016X}  •  {}", p.category.label(), p.hash64, role_lbl),
                            badge: "PED".into(),
                            exact_slug: slugify(&p.display_name),
                            hash_hex: format!("{:016x}", p.hash64),
                            category_slug: "metro_npc".into(),
                        }));
                    }
                    if shown == 0 {
                        items.push(MenuItem::tag("No Peds Match Filter", "0 Found".into(), "Clear search or switch Ped Category Filter above.", true));
                    }
                }
            }

            SubmenuId::NpcWeaponAssign => {
                const NPC_RADII: [f32; 4] = [15.0, 30.0, 45.0, 80.0];
                let rad = NPC_RADII[self.npc_weapon_radius_idx % NPC_RADII.len()];
                let w4 = hook::wave4_status();
                items.push(MenuItem::sep("---World NPC Weapon Assignment---"));
                items.push(MenuItem::slider(
                    "Target Search Radius",
                    format!("{rad:.0} m"),
                    Action::CycleNpcWeaponRadius,
                    "Radius used when arming or disarming nearby world NPCs (15m / 30m / 45m / 80m)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Assign Selected Weapon -> Nearest NPC",
                    Action::AssignSelectedWeaponNearestNpc,
                    "Equips the selected weapon directly in the nearest alive human NPC's hand (skips animals/dead)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Arm Nearby NPCs (Selected Weapon)",
                    Action::AssignSelectedWeaponNearbyNpcs,
                    "Equips up to 16 alive human NPCs inside Target Radius with the selected weapon",
                    true,
                ));
                items.push(MenuItem::option(
                    "Disarm Nearest NPC",
                    Action::DisarmNearestNpc,
                    "Removes all weapons from the nearest alive human NPC via remove_all_ped_weapons",
                    true,
                ));
                items.push(MenuItem::option(
                    "Disarm Nearby NPCs",
                    Action::DisarmNearbyNpcs,
                    "Removes all weapons from up to 16 alive human NPCs inside Target Radius",
                    true,
                ));
                items.push(MenuItem::sep("---Safety & Telemetry---"));
                items.push(MenuItem::tag(
                    "NPCs Armed / Disarmed",
                    format!("+{} / -{}", w4.npc_weapons_assigned, w4.npc_weapons_disarmed),
                    "Verified human/MetaPed + inventory + !is_ped_dead guarded operations this session",
                    true,
                ));
            }

            SubmenuId::PlayerControls => {
                let fov_lbl = if self.cam_fov_deg <= 1.0 {
                    "Default (Unlocked)".into()
                } else {
                    format!("{:.0} deg", self.cam_fov_deg)
                };
                let veh_pov_lbl = match self.fp_veh_mode {
                    1 => "Hood Cam",
                    2 => "Bumper Cam",
                    _ => "Driver Seat",
                };
                items.push(MenuItem::sep("---First-Person Mode---"));
                items.push(MenuItem::slider("First-Person FOV", format!("{:.0} deg", self.fp_fov_deg), Action::AdjustFpFov, "Vertical FOV while First-Person Mode is active (50 - 115 deg, default 82 deg)", true));
                items.push(MenuItem::slider("Vehicle FP View", veh_pov_lbl.into(), Action::CycleFpVehMode, "Camera position when driving in First-Person: Driver Seat / Hood Cam / Bumper Cam", true));
                items.push(MenuItem::slider("FP Eye Height", format!("{:+.2} m", self.fp_eye_z), Action::AdjustFpEyeZ, "Vertical eye height offset (+0.25m to +1.35m, default +0.66m)", true));
                items.push(MenuItem::slider("FP Forward Offset", format!("{:+.2} m", self.fp_fwd_off), Action::AdjustFpFwdOff, "Forward eye/lens offset (-0.35m to +0.85m, default +0.14m)", true));
                items.push(MenuItem::toggle("Auto-Hide Body In FP", self.fp_hide_ped, Action::ToggleFpHidePed, "Hides local player ped while in First-Person so hair/head never clips into lens", true));
                items.push(MenuItem::option("Reset First-Person Settings", Action::ResetFirstPersonSettings, "Restore default FP FOV (82 deg), Eye Height (+0.66m) & Driver Seat POV", true));
                let fly_key = vk_name(self.cfg.freecam_grapple_vk);
                items.push(MenuItem::sep("FreeCam"));
                items.push(MenuItem::toggle("FreeCam", self.freecam_enabled, Action::ToggleFreeCam, &format!("Hold {fly_key} or LB+RB to fly along where you look. Shift/L3 fast, Ctrl/R3 slow."), true));
                items.push(MenuItem::toggle("Player No-Clip", self.player_noclip, Action::TogglePlayerNoclip, "Disable player collision and hover in place while FreeCam is ON (fly through walls & floors).", true));
                items.push(MenuItem::slider("Fly Speed", format!("{:.2}x", self.noclip_speed), Action::AdjustNoclipSpeed, "How fast FreeCam flies (0.25x - 5.00x; Shift/L3 fast, Ctrl/R3 slow)", true));
                items.push(MenuItem::toggle("Freeze World", self.freeze_world_photo, Action::ToggleFreezeWorldPhoto, "Freezes nearby people, traffic and the clock, for photos", true));
                items.push(MenuItem::toggle("Unlock Photo Mode Camera", self.cfg.photo_mode_unrestricted, Action::TogglePhotoModeUnrestricted, "Removes distance & collision limits in Photo Mode. Move with Left Stick/WASD, LT/RT or Q/E up/down, L3/Shift fast, R3/Ctrl slow.", true));
                items.push(MenuItem::submenu("FreeCam Keys", SubmenuId::SettingsFreeCamBinds, "Change the FreeCam fly key (default G), fast key and quick toggle", true));
                items.push(MenuItem::sep("---Camera FOV---"));
                items.push(MenuItem::slider("Camera Vertical FOV", fov_lbl, Action::AdjustCameraFov, "Cam_fov_deg override (20 deg Telephoto - 115 deg Ultra-Wide, 0 = Default)", true));
                items.push(MenuItem::option("Reset Default Camera FOV", Action::ResetCameraFov, "Unlocks camera FOV back to native Sandbox Engine gameplay default", true));
            }

            SubmenuId::VehicleOptions => {
                items.push(MenuItem::submenu("Vehicle Spawner", SubmenuId::VehicleSpawner, "Auto-streaming All-Vehicles Sandbox Engine spawner + Spawn Inside & search", true));
                items.push(MenuItem::submenu("Customs", SubmenuId::VehicleCustoms, "Primary & Secondary RGB, Driving Style, Tint, Alpha, Plate, Power & Saved Rides", true));
                items.push(MenuItem::submenu("Vehicle Doors", SubmenuId::VehicleDoors, "Open All, Shut All, Pop Doors, Latch & per-door controls", true));
                items.push(MenuItem::submenu("Saved Vehicles", SubmenuId::SavedVehicles, "Save & load custom tuned rides from GotTwoApples/Vehicles/*.json", true));
                items.push(MenuItem::sep("---Keyless / Immobilizer Bypass---"));
                let w6 = hook::wave6_status();
                items.push(MenuItem::toggle(
                    "Disable Clone Key / Unlock All Cars",
                    self.disable_clone_key,
                    Action::ToggleDisableCloneKey,
                    "5-layer unlock on spawned, driven & nearby (14m) owned/locked cars: door-lock bitsets, exclusive drivers, seat manager, entry flags, keyless & tracker",
                    true,
                ));
                items.push(MenuItem::option(
                    "Unlock & Hotwire Current / Nearest Vehicle Now",
                    Action::BypassCurrentOrNearestVehCloneKey,
                    "Immediately clears all 5 entry-lock & ownership layers (doors, exclusive driver, seat mgr, entry flags, keyless & tracker) on current + nearby cars",
                    true,
                ));
                items.push(MenuItem::option(
                    "Grant Key Cloner & Lockpick (Player)",
                    Action::GrantPedKeyCloner,
                    "Grants permanent Key Cloner (bit 20) & Lockpick (bit 8) capabilities on the local player ped",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Immobilizer Telemetry",
                    format!(
                        "Global={} | Bypassed={} | Cloner={}",
                        w6.disable_clone_key_global, w6.vehicles_bypassed, w6.key_cloner_grants
                    ),
                    "Global keyless kill-switch byte, bypassed vehicles & ped key-cloner capability grants",
                    true,
                ));
                items.push(MenuItem::sep("---Vehicle Tracker Removal / Sellable Cars---"));
                let w8 = hook::wave8_status();
                let tracker_lbl = match w8.tracker_status_code {
                    1 => "None (Sellable)",
                    2 => "Active Tracker",
                    3 => "Jammed / Blocked",
                    _ => "No Vehicle",
                };
                items.push(MenuItem::toggle(
                    "Auto-Disable Vehicle Trackers",
                    self.disable_veh_tracker,
                    Action::ToggleDisableVehTracker,
                    "Automatically strips vehicle trackers & jams countdowns whenever you enter or spawn a car so tracked cars can be sold",
                    true,
                ));
                items.push(MenuItem::option(
                    "Disable Vehicle Tracker (Sellable)",
                    Action::DisableCurrentVehTracker,
                    "Uninstalls the tracker mod item (unlocking chop-shop / fence sale) & jams any active tracker ping immediately",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Vehicle Tracker Status",
                    format!("{tracker_lbl} | Removed={}", w8.tracker_removals),
                    "Installed tracker status & total tracker removals this session",
                    true,
                ));
                items.push(MenuItem::sep("---Vehicle Tools---"));
                items.push(MenuItem::option("Fix & Clean Vehicle", Action::VehicleRepair, "Instantly repairs body, engine & washes dirt on main thread", true));
                items.push(MenuItem::option("Flip Vehicle Upright", Action::FlipVehicleUpright, "Levels vehicle right-side up & settles tires cleanly onto road", true));
                items.push(MenuItem::option("Warp Into Last Spawned Car", Action::WarpIntoLastVehicle, "Direct CPed->CVehicle driver-seat warp into your last spawned car", true));
                items.push(MenuItem::option("Steal Nearest Car Instantly", Action::StealNearestVehicle, "Unlocks & warps you directly into the driver seat of the closest vehicle", true));
                items.push(MenuItem::option("Launch Looked-At Car", Action::LaunchLookedAtVehicle, "Raycasts your crosshair and blasts the vehicle you're looking at skyward", true));
                items.push(MenuItem::option("Explode Looked-At Car", Action::ExplodeLookedAtVehicle, "Raycasts your crosshair and detonates the vehicle you're looking at", true));
                items.push(MenuItem::option("Toggle Vehicle Engine", Action::ToggleVehicleEngine, "Toggles vehicle engine state flag & callback on main thread", true));
                items.push(MenuItem::option("Delete Current Vehicle", Action::DeleteCurrentVehicle, "Safely exits & removes current/last spawned vehicle via DestroyEntity", true));
                items.push(MenuItem::toggle("Vehicle Invincibility (God Mode)", self.veh_invincible, Action::ToggleVehInvincible, "True native DPF_NotDamagedByAnything + auto-repair on vehicle", true));
                items.push(MenuItem::toggle("Invisible Vehicle", self.veh_invisible, Action::ToggleVehInvisible, "SetEntityAlpha(0) / ResetEntityAlpha on your current vehicle", true));
                items.push(MenuItem::toggle("Freeze Vehicle Position", self.veh_frozen, Action::ToggleVehFrozen, "Freezes or unfreezes vehicle physics immediately", true));
                items.push(MenuItem::toggle("Auto-Flip Upright Loop", self.veh_auto_flip, Action::ToggleVehAutoFlip, "Automatically flips your car upright if it rolls upside-down", true));
                items.push(MenuItem::toggle("Auto-Repair Loop", self.veh_auto_repair, Action::ToggleVehAutoRepair, "Continuously repairs current vehicle on main game thread", true));
                items.push(MenuItem::toggle("Rainbow Paint Mode", self.veh_rainbow, Action::ToggleVehRainbow, "30 Hz HSV rainbow shader paint cycle on vehicle", true));
                items.push(MenuItem::toggle("Rainbow Underglow Neon", self.veh_rainbow_neon, Action::ToggleVehRainbowNeon, "30 Hz HSV rainbow underglow neon cycle across all 4 tubes", true));
                items.push(MenuItem::toggle("Bulletproof Tires", self.veh_bulletproof_tires, Action::ToggleVehBulletproofTires, "Native SET_VEHICLE_TYRES_CAN_BURST(false) on CVehicleWheelComp", true));
                items.push(MenuItem::toggle("Drift / Low-Grip Tires", self.veh_drift_mode, Action::ToggleVehDriftMode, "Native SET_VEHICLE_REDUCE_GRIP(true) for effortless powerslides", true));
                items.push(MenuItem::slider("Tire Grip Multiplier", format!("{:.2}x", self.veh_grip_mult), Action::AdjustVehGripMult, "Native CVehicleWheelComp grip scale (0.25x Ice Drift - 2.50x Race Slicks)", true));
                let tow_on = (hook::active_loop_mask_ex() & hook::LOOP_EX_VEH_TOW_MAGNET) != 0;
                let grav_lbl = VEH_GRAVITY_PRESETS[self.veh_gravity_idx % VEH_GRAVITY_PRESETS.len()].1;
                items.push(MenuItem::slider("Vehicle Gravity", grav_lbl.into(), Action::AdjustVehGravity, "Native vehicle gravity: Zero-G (0.0), Moon (2.45), Earth (9.8), Super-Glue (29.4)", true));
                items.push(MenuItem::slider("Engine Power Multiplier", format!("{:.2}x", self.veh_power_mult), Action::AdjustVehPowerMult, "Acceleration & top-speed thrust multiplier while driving (0.5x - 10.0x)", true));
                items.push(MenuItem::slider("Max Speed Uncap", format!("{:.0} m/s", self.veh_max_speed), Action::AdjustVehMaxSpeed, "Top-speed cap ceiling (20 - 220 m/s, ~492 MPH max)", true));
                items.push(MenuItem::slider("Lowered Stance / Slam", format!("{:+.2} m", self.veh_slam_z), Action::AdjustVehSlamZ, "Lower or raise ride height suspension stance (-0.35m Slam to +0.35m Lift)", true));
                items.push(MenuItem::toggle("Slipstream Draft Boost", self.veh_slipstream, Action::ToggleVehSlipstream, "Automatic nitro draft surge when tailgating traffic at speed", true));
                items.push(MenuItem::toggle("Vehicle Tow / Winch Magnet", tow_on, Action::ToggleVehTowMagnet, "Hooks & tows the nearest vehicle behind your rear bumper", true));
                items.push(MenuItem::toggle("PTFX Wheel Fire / Steam Trails", self.veh_wheel_fire_ptfx, Action::ToggleVehWheelFirePtfx, "Streams fiery exhaust / steam trails from both rear tires", true));
                items.push(MenuItem::toggle("High-Security Lock / Unlock", self.veh_locked, Action::ToggleVehLockState, "Native veh_set_lock_flag: unlocks ANY locked car or locks your ride", true));
                items.push(MenuItem::toggle("Engine Power (Native On/Off)", self.veh_engine_on, Action::ToggleVehEnginePower, "Native veh_set_engine_bit_220 ([eng+0x220] bit 29) engine power switch", true));
                items.push(MenuItem::toggle("Engine Integrity (Healthy)", self.veh_alarm_on, Action::ToggleVehAlarm, "Native [eng+0x224] bit 4: ON = healthy engine, OFF = disable/destroy engine", true));
                items.push(MenuItem::toggle("Vehicle Radio Mute", self.veh_radio_muted, Action::ToggleVehRadioMute, "Native veh_set_engine_bit_228 radio mute toggle", true));
                items.push(MenuItem::option("Ignite Vehicle Engine", Action::IgniteVehicleEngine, "Ignites engine bay flames on current/last vehicle", true));
                items.push(MenuItem::toggle("Horn Boost (E / L3)", self.veh_horn_boost, Action::ToggleVehHornBoost, "Hold Horn (E or L3) for instant forward rocket boost", true));
                items.push(MenuItem::toggle("Vehicle Weapons (Fire/Horn)", self.veh_weapons, Action::ToggleVehWeapons, "Fire explosive rockets ahead of your vehicle with LMB / E / L3", true));
                items.push(MenuItem::toggle("Vehicle Fly Mode", self.veh_fly, Action::ToggleVehFly, "Fly your car across Metro (W/S + Space/Ctrl + Shift turbo)", true));
                items.push(MenuItem::toggle("Drive On Water", self.veh_drive_on_water, Action::ToggleVehDriveOnWater, "Classic GotTwoApples Jesus-car mode: glide across oceans & canals smoothly", true));
                items.push(MenuItem::slider("Water Plane Height", format!("{:.1} m", self.water_plane_z), Action::AdjustWaterPlaneZ, "Adjust Drive-On-Water / Sky-Highway elevation (-5.0m to +25.0m)", true));
                items.push(MenuItem::toggle("Drive On Walls (Downforce)", self.veh_super_downforce, Action::ToggleVehSuperDownforce, "Super downforce along vehicle -up axis so cars grip steep ramps & walls", true));
                items.push(MenuItem::toggle("Phantom Wedge / Ramp Plow", self.veh_ramp_plow, Action::ToggleVehRampPlow, "Blasts oncoming traffic skyward & out of your path while driving", true));
                items.push(MenuItem::sep("---Auto-Pilot AI Driver---"));
                items.push(MenuItem::option("Auto-Pilot: Drive Waypoint", Action::AutoPilotDriveToWaypoint, "Native TASK_VEHICLE_DRIVE_TO_COORD drives your car to the map waypoint", true));
                items.push(MenuItem::option("Auto-Pilot: Cruise Metro", Action::AutoPilotDriveWander, "Native TASK_VEHICLE_DRIVE_WANDER for hands-free scenic cruising", true));
                items.push(MenuItem::option("Auto-Pilot: Stop / Cancel", Action::AutoPilotStop, "Cancels active AI Auto-Pilot driving immediately (CLEAR_PED_TASKS)", true));
                items.push(MenuItem::slider("Auto-Pilot Speed", format!("{:.0} m/s", self.autopilot_speed), Action::AdjustAutoPilotSpeed, "Target Auto-Pilot cruise speed (12 - 85 m/s)", true));
                items.push(MenuItem::slider("Auto-Pilot Style", AUTOPILOT_STYLES[(self.autopilot_style as usize) % AUTOPILOT_STYLES.len()].into(), Action::CycleAutoPilotStyle, "Driving behavior: Normal / Careful / Rush / Ignore Red Lights", true));
                items.push(MenuItem::toggle("Speedometer HUD", self.cfg.display_speedo, Action::ToggleDisplaySpeedo, "Bottom-right MPH/KPH speedometer gauge", true));
                items.push(MenuItem::sep("---Vehicle Stunts & Launches---"));
                items.push(MenuItem::option("Stunt: Nitro Boost Forward", Action::VehicleStunt(0), "Blasts your vehicle forward at 36 m/s", true));
                items.push(MenuItem::option("Stunt: Reverse Slam (-26 m/s)", Action::VehicleStunt(1), "Slams your vehicle backward at high speed", true));
                items.push(MenuItem::option("Stunt: Sky Launch (+22 m/s)", Action::VehicleStunt(2), "Launches your vehicle high into the Metro City skyline", true));
                items.push(MenuItem::option("Stunt: Side Barrel Kick", Action::VehicleStunt(3), "Kicks vehicle sideways & upward for mid-air stunt rolls", true));
            }

            SubmenuId::VehicleTechSystems => {
                let d = hook::live_diag_snapshot();
                let fuel_str = if d.veh_fuel_max > 0.01 {
                    let pct = ((d.veh_fuel_cur / d.veh_fuel_max) * 100.0).clamp(0.0, 100.0);
                    format!("{:.0}% ({:.1}/{:.1})", pct, d.veh_fuel_cur, d.veh_fuel_max)
                } else {
                    "Ready (Refill to Read)".into()
                };
                let smoke_prev = Rgba::new(self.veh_smoke_rgb[0], self.veh_smoke_rgb[1], self.veh_smoke_rgb[2], 255);
                items.push(MenuItem::sep("---Sandbox Engine Real-Time Fuel & Wash---"));
                items.push(MenuItem::tag("Fuel Tank", fuel_str, "Sandbox Engine CVehicleFuelComp fuel readout", true));
                items.push(MenuItem::option("Refill Fuel Tank (100%)", Action::RefillVehicleFuel, "Tops up main fuel float & all auxiliary fuel tanks via CVehicleFuelComp", true));
                items.push(MenuItem::toggle("Infinite Fuel Loop", self.veh_inf_fuel, Action::ToggleVehInfFuel, "Continuously locks Sandbox Engine real-time fuel tanks at 100%", true));
                items.push(MenuItem::slider("Fuel Burn Rate", format!("{:.1}x", self.veh_fuel_rate), Action::AdjustVehFuelRate, "Native CVehicleFuelComp consumption scale (0.0x Zero Burn - 5.0x)", true));
                items.push(MenuItem::option("4-Layer Super Wash", Action::SuperWashVehicle, "Wipes dirt, mud, blood & snow layers cleanly off vehicle", true));
                items.push(MenuItem::sep("---Driving Hax (Classic GotTwoApples)---"));
                items.push(MenuItem::toggle("Car Jump (Space / RB)", self.veh_car_jump, Action::ToggleVehCarJump, "Press Spacebar or RB while driving to bunny-hop over traffic", true));
                items.push(MenuItem::toggle("Instant Super Brake (X / LT+A)", self.veh_super_brake, Action::ToggleVehSuperBrake, "Hold X or Gamepad LT+A while driving for instantaneous zero-skid full stop", true));
                items.push(MenuItem::toggle("Sticky Tires / Downforce", self.veh_sticky_tires, Action::ToggleVehStickyTires, "Applies extra road-hugging downforce while accelerating", true));
                items.push(MenuItem::option("Vehicle Hop Now (+10.5 m/s)", Action::VehicleHopNow, "Launches current/last vehicle upward immediately", true));
                items.push(MenuItem::option("Instant Full Stop Now", Action::VehicleInstantStop, "Zeroes vehicle velocity immediately", true));
                items.push(MenuItem::sep("---Headlights, Siren & Lighting---"));
                items.push(MenuItem::toggle("Headlights Override", self.veh_headlights, Action::ToggleVehHeadlights, "Toggles headlight channel via CVehicleEngineComp lighting buffer", true));
                items.push(MenuItem::toggle("High Beams Override", self.veh_high_beams, Action::ToggleVehHighBeams, "Toggles high-beam channel via CVehicleEngineComp lighting buffer", true));
                items.push(MenuItem::toggle("Aux / Interior Lights", self.veh_aux_lights, Action::ToggleVehAuxLights, "Calls native veh_set_lights_ex on CVehicleEngineComp", true));
                items.push(MenuItem::toggle("Emergency Siren / Beacon", self.veh_siren, Action::ToggleVehSiren, "Calls native veh_set_siren toggling emergency lights & siren", true));
                items.push(MenuItem::slider("Headlight Brightness", format!("{:.1}x", self.veh_light_mult), Action::AdjustVehLightMult, "Scales headlight beam intensity (0.5x - 10.0x)", true));
                items.push(MenuItem::slider("Light Channel Mode", format!("Mode #{}", self.veh_light_mode), Action::AdjustVehLightMode, "Sets native light channel mode (0 - 4) via veh_set_light_mode", true));
                items.push(MenuItem::sep("---Hardware Performance Mods---"));
                const MOD_BITS: &[(u32, &str, &str)] = &[
                    (24, "Turbo Tuning (Mod 24)", "Toggles eVehicleModType::Turbo bit & commits variation"),
                    (23, "Nitrous System (Mod 23)", "Toggles eVehicleModType::Nitrous bit & commits variation"),
                    (25, "Subwoofer System (Mod 25)", "Toggles eVehicleModType::Subwoofer bit & commits variation"),
                    (28, "Xenon Headlights (Mod 28)", "Toggles eVehicleModType::XenonLights bit & commits variation"),
                    (27, "Hydraulics Kit (Mod 27)", "Toggles eVehicleModType::Hydraulics bit & commits variation"),
                    (29, "Fire Retardant (Mod 29)", "Toggles eVehicleModType::FireRetardent bit & commits variation"),
                    (26, "Custom Tire Smoke (Mod 26)", "Toggles eVehicleModType::TyreSmoke bit & commits variation"),
                ];
                for &(bit, lbl, desc) in MOD_BITS {
                    let on = (self.veh_mod_bits_mask & (1u64 << bit)) != 0;
                    items.push(MenuItem::toggle(lbl, on, Action::ToggleVehModBit(bit), desc, true));
                }
                items.push(MenuItem::sep("---Tire Smoke / Accent RGB---"));
                items.push(MenuItem::slider("Tire Smoke Red", format!("{}", self.veh_smoke_rgb[0]), Action::AdjustVehSmokeR, "Custom Tire Smoke / Accent Red channel (0 - 255)", true).with_preview(smoke_prev));
                items.push(MenuItem::slider("Tire Smoke Green", format!("{}", self.veh_smoke_rgb[1]), Action::AdjustVehSmokeG, "Custom Tire Smoke / Accent Green channel (0 - 255)", true).with_preview(smoke_prev));
                items.push(MenuItem::slider("Tire Smoke Blue", format!("{}", self.veh_smoke_rgb[2]), Action::AdjustVehSmokeB, "Custom Tire Smoke / Accent Blue channel (0 - 255)", true).with_preview(smoke_prev));
            }

            SubmenuId::VehicleSpawner => {
                let scan_lbl = if CATALOG_ACTIVE_KIND.load(Ordering::Relaxed) == 1 {
                    "Scanning Vehicles (Background)...".into()
                } else if self.live_vehicles.is_empty() {
                    "Scan Sandbox Engine Vehicle Table".into()
                } else {
                    format!("Rescan Vehicles ({} Found)", self.live_vehicles.len())
                };
                items.push(MenuItem::option(&scan_lbl, Action::ScanLiveVehicles, "Walks g_ModelInfoHashTable in RAM to discover ALL Sandbox Engine vehicles", true));
                let cat_lbl = VEHICLE_CATEGORIES[self.veh_category_idx % VEHICLE_CATEGORIES.len()];
                items.push(MenuItem::slider("Vehicle Category", cat_lbl.into(), Action::CycleVehicleCategory, "Filter by Cars, Bikes, Boats, Helicopters, Planes, Trains or Built-Ins", true));
                let filter_lbl = if self.vehicle_search.is_empty() {
                    "Search Vehicles...".into()
                } else {
                    format!("Search: \"{}\"", self.vehicle_search)
                };
                items.push(MenuItem::option(&filter_lbl, Action::OpenTextPrompt(TextPromptKind::VehicleSearch), "Type on keyboard to filter vehicles by name or hash", true));
                if !self.vehicle_search.is_empty() {
                    items.push(MenuItem::option("Clear Search Filter", Action::ClearVehicleSearch, "Show full vehicle catalog", true));
                }
                items.push(MenuItem::option("Input Model Hash64...", Action::OpenTextPrompt(TextPromptKind::SpawnHash64), "Type any 64-bit Sandbox Engine model hash to auto-stream & spawn live", true));
                items.push(MenuItem::toggle("Spawn Inside Vehicle", self.cfg.spawn_inside_vehicle, Action::ToggleSpawnInsideVehicle, "Automatically warps player into the driver's seat right after spawn", true));
                items.push(MenuItem::toggle("Keep Previous Spawned Cars", self.cfg.keep_spawned_vehicles, Action::ToggleKeepSpawnedVehicles, "Detaches previous cheat vehicle handle so spawning doesn't delete your last car", true));
                items.push(MenuItem::toggle("3D Ghost Preview (Hover)", self.veh_ghost_preview, Action::ToggleVehGhostPreview, "Opt-in: hovers a translucent, spinning, no-collision 3D preview 6.5m ahead after 350ms hover (despawns automatically on close/spawn)", true));
                if !self.live_vehicles.is_empty() {
                    let dir = self.stuff_dir.join("Previews").join("vehicles");
                    let missing = self
                        .live_vehicles
                        .iter()
                        .filter(|v| !v.category.to_ascii_lowercase().contains("train"))
                        .filter(|v| !dir.join(format!("{:016x}.png", v.hash64)).exists())
                        .count();
                    items.push(MenuItem::option(
                        &format!("Photo Studio: Photograph Missing ({missing})"),
                        Action::StartPhotoStudio(false),
                        "Takes a white-studio photo of every vehicle that has none. Closes the menu; open it again to stop.",
                        true,
                    ));
                    items.push(MenuItem::option(
                        "Photo Studio: Retake All",
                        Action::StartPhotoStudio(true),
                        "Photographs every vehicle again, replacing existing photos",
                        true,
                    ));
                }
                items.push(MenuItem::option("Snap Vehicle Thumbnail (PNG)", Action::SnapVehicleThumbnail, "Captures a 320x180 PNG preview of your active vehicle into GotTwoApples/Previews/vehicles/", true));

                let needle = self.vehicle_search.trim().to_ascii_lowercase();
                let show_all = self.veh_category_idx == 0;
                if !self.live_vehicles.is_empty() && cat_lbl != "Built-In Cheats" {
                    let mut last_cat = "";
                    for &idx in &self.filtered_veh_indices {
                        let v = &self.live_vehicles[idx];
                        if v.category != last_cat {
                            items.push(MenuItem::sep(&format!("---{}---", v.category)));
                            last_cat = v.category.as_str();
                        }
                        let cat_slug = vehicle_category_slug(&v.category, &v.name);
                        let desc = if v.model_name.is_empty() {
                            format!("{} (0x{:016X}) — auto-streams & spawns in-game", v.category, v.hash64)
                        } else {
                            format!("{} [{}] (0x{:016X}) — auto-streams & spawns in-game", v.category, v.model_name, v.hash64)
                        };
                        let row_label = truncate_menu_label(&v.name, 36);
                        items.push(MenuItem::option(
                            &row_label,
                            Action::SpawnLiveVehicle(idx),
                            &desc,
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Vehicle,
                            title: v.name.clone(),
                            subtitle: format!("{}  •  0x{:08X}", v.category, (v.hash64 >> 32) as u32),
                            badge: cat_slug.to_ascii_uppercase(),
                            exact_slug: slugify(&v.name),
                            hash_hex: format!("{:016x}", v.hash64),
                            category_slug: cat_slug.into(),
                        }));
                    }
                    if self.filtered_veh_indices.is_empty() {
                        items.push(MenuItem::tag("No Vehicles Match Filter", "0 Found".into(), "Clear Search Filter or change Vehicle Category above.", true));
                    }
                }
                if (show_all || cat_lbl == "Built-In Cheats") && !self.rvas.builtin_vehicles.is_empty() {
                    items.push(MenuItem::sep("---Built-In Cheat Vehicles---"));
                    for (idx, v) in self.rvas.builtin_vehicles.iter().enumerate() {
                        if !needle.is_empty()
                            && !v.name.to_ascii_lowercase().contains(&needle)
                            && !v.category.to_ascii_lowercase().contains(&needle)
                            && !format!("{:016x}", v.hash64).contains(&needle)
                        {
                            continue;
                        }
                        let cat_slug = vehicle_category_slug(&v.category, &v.name);
                        items.push(MenuItem::option(
                            &v.name,
                            Action::SpawnBuiltInVehicle(idx),
                            &format!("Auto-streams & spawns 0x{:016X} right in front of player", v.hash64),
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Vehicle,
                            title: v.name.clone(),
                            subtitle: format!("Built-In Cheat  •  0x{:08X}", (v.hash64 >> 32) as u32),
                            badge: cat_slug.to_ascii_uppercase(),
                            exact_slug: slugify(&v.name),
                            hash_hex: format!("{:016x}", v.hash64),
                            category_slug: cat_slug.into(),
                        }));
                    }
                }
            }

            SubmenuId::VehicleCustoms => {
                let preview = Rgba::new(self.veh_custom_rgb[0], self.veh_custom_rgb[1], self.veh_custom_rgb[2], 255);
                let preview2 = Rgba::new(self.veh_sec_rgb[0], self.veh_sec_rgb[1], self.veh_sec_rgb[2], 255);
                let preview_neon = Rgba::new(self.veh_neon_rgb[0], self.veh_neon_rgb[1], self.veh_neon_rgb[2], 255);
                items.push(MenuItem::option("Max Upgrade & Repair (All)", Action::MaxUpgradeVehicle, "Applies Driving Style, Subwoofer, Neon, 0% wash, full repair & 2.0x engine boost", true));
                items.push(MenuItem::option(&format!("Saved Build Plate Label: [{}]", self.veh_plate_text), Action::OpenTextPrompt(TextPromptKind::CustomPlate), "8-char label stored in Saved Vehicles JSON (cosmetic build tag; not plate mesh text)", true));
                items.push(MenuItem::sep("---Mods, Handling & Wash---"));
                items.push(MenuItem::slider("Driving Style / Handling ID", format!("Style #{}", self.veh_mod_kit), Action::AdjustVehModKit, "Applies VehicleDrivingStyles handling preset (0 - 32) on road vehicles", true));
                items.push(MenuItem::slider("Livery / Trim Index", format!("Liv #{}", self.veh_livery), Action::AdjustVehLivery, "Native vehicle livery variation byte (0 - 31) live", true));
                items.push(MenuItem::slider("Paint Gloss / Sheen", format!("{}%", (self.veh_gloss * 100.0).round() as u32), Action::AdjustVehGloss, "Native shader gloss & wet clearcoat finish (0% Dry - 100% Showroom)", true));
                items.push(MenuItem::slider("Window / Clearcoat Tint", format!("{}%", (self.veh_tint_param * 100.0).round() as u32), Action::AdjustVehTintParam, "Native veh_set_shader_tint_param window & clearcoat tint (0% - 100%)", true));
                items.push(MenuItem::slider("Vehicle Opacity (Alpha)", format!("{}", self.veh_alpha), Action::AdjustVehAlpha, "SetEntityAlpha on vehicle (0 Cloaked - 255 Solid)", true));
                items.push(MenuItem::slider("Dirt / Mud Level", format!("{}%", (self.veh_dirt_level * 100.0).round() as u32), Action::AdjustVehDirtLevel, "Vehicle dirt & mud shader intensity (0% Clean - 100% Swamp)", true));
                items.push(MenuItem::sep("---Underglow Neon Kit---"));
                items.push(MenuItem::toggle("Neon Lights (All 4 Sides)", self.veh_neon_enabled, Action::ToggleVehNeon, "Toggles Left, Right, Front & Back neon underglow channels", true));
                items.push(MenuItem::toggle("  Neon Tube: Left", self.veh_neon_channels[0], Action::ToggleVehNeonChannel(0), "Native veh_set_neon_channels Left tube toggle", true));
                items.push(MenuItem::toggle("  Neon Tube: Right", self.veh_neon_channels[1], Action::ToggleVehNeonChannel(1), "Native veh_set_neon_channels Right tube toggle", true));
                items.push(MenuItem::toggle("  Neon Tube: Front", self.veh_neon_channels[2], Action::ToggleVehNeonChannel(2), "Native veh_set_neon_channels Front tube toggle", true));
                items.push(MenuItem::toggle("  Neon Tube: Back", self.veh_neon_channels[3], Action::ToggleVehNeonChannel(3), "Native veh_set_neon_channels Rear tube toggle", true));
                items.push(MenuItem::slider("Neon Red", format!("{}", self.veh_neon_rgb[0]), Action::AdjustVehNeonR, "Vehicle underglow neon Red channel (0 - 255)", true).with_preview(preview_neon));
                items.push(MenuItem::slider("Neon Green", format!("{}", self.veh_neon_rgb[1]), Action::AdjustVehNeonG, "Vehicle underglow neon Green channel (0 - 255)", true).with_preview(preview_neon));
                items.push(MenuItem::slider("Neon Blue", format!("{}", self.veh_neon_rgb[2]), Action::AdjustVehNeonB, "Vehicle underglow neon Blue channel (0 - 255)", true).with_preview(preview_neon));
                items.push(MenuItem::sep("---Primary Paint RGB---"));
                items.push(MenuItem::slider("Primary Red", format!("{}", self.veh_custom_rgb[0]), Action::AdjustVehCustomR, "Vehicle primary paint Red channel (0 - 255)", true).with_preview(preview));
                items.push(MenuItem::slider("Primary Green", format!("{}", self.veh_custom_rgb[1]), Action::AdjustVehCustomG, "Vehicle primary paint Green channel (0 - 255)", true).with_preview(preview));
                items.push(MenuItem::slider("Primary Blue", format!("{}", self.veh_custom_rgb[2]), Action::AdjustVehCustomB, "Vehicle primary paint Blue channel (0 - 255)", true).with_preview(preview));
                items.push(MenuItem::sep("---Secondary Paint RGB---"));
                items.push(MenuItem::slider("Secondary Red", format!("{}", self.veh_sec_rgb[0]), Action::AdjustVehSecR, "Vehicle secondary paint Red channel (0 - 255)", true).with_preview(preview2));
                items.push(MenuItem::slider("Secondary Green", format!("{}", self.veh_sec_rgb[1]), Action::AdjustVehSecG, "Vehicle secondary paint Green channel (0 - 255)", true).with_preview(preview2));
                items.push(MenuItem::slider("Secondary Blue", format!("{}", self.veh_sec_rgb[2]), Action::AdjustVehSecB, "Vehicle secondary paint Blue channel (0 - 255)", true).with_preview(preview2));
                items.push(MenuItem::sep("---Neon Colour Presets---"));
                for (idx, (name, rgb)) in PRESET_COLOURS.iter().enumerate() {
                    let matched = self.veh_neon_enabled && self.veh_neon_rgb == *rgb;
                    items.push(MenuItem::tick(
                        &format!("Neon: {name}"),
                        matched,
                        Action::ApplyVehNeonPreset(idx),
                        "Enable underglow neon & apply preset colour live",
                        true,
                    ).with_preview(Rgba::new(rgb[0], rgb[1], rgb[2], 255)));
                }
                items.push(MenuItem::sep("---Primary Paint Presets---"));
                for (idx, (name, rgb)) in PRESET_COLOURS.iter().enumerate() {
                    let matched = !self.veh_rainbow && self.veh_custom_rgb == *rgb;
                    items.push(MenuItem::tick(
                        name,
                        matched,
                        Action::ApplyVehPaintPreset(idx),
                        "Apply custom Primary RGB paint to vehicle shader",
                        true,
                    ).with_preview(Rgba::new(rgb[0], rgb[1], rgb[2], 255)));
                }
                items.push(MenuItem::sep("---Secondary Paint Presets---"));
                for (idx, (name, rgb)) in PRESET_COLOURS.iter().enumerate() {
                    let matched = self.veh_sec_rgb == *rgb;
                    items.push(MenuItem::tick(
                        &format!("2nd: {name}"),
                        matched,
                        Action::ApplyVehSecPreset(idx),
                        "Apply custom Secondary RGB paint to vehicle shader",
                        true,
                    ).with_preview(Rgba::new(rgb[0], rgb[1], rgb[2], 255)));
                }
            }

            SubmenuId::VehicleLscMods => {
                let w9 = hook::wave9_status();
                let (_veh_ptr, cats) = hook::lsc_categories_snapshot();
                items.push(MenuItem::sep("---Dynamic LSC Quick Actions---"));
                items.push(MenuItem::option(
                    &format!("Scan Current Vehicle Mod Slots ({} Found)", cats.len()),
                    Action::ScanVehicleLscMods,
                    "Queries MetaVehicle available categories & items for the vehicle you are driving",
                    true,
                ));
                items.push(MenuItem::option(
                    "1-Click Max Out Vehicle (LSC Full Upgrade)",
                    Action::MaxOutVehicleLscMods,
                    "Auto-equips top Engine, Brakes, Transmission, Suspension, Spoiler, Exhaust, Bumpers, Hood & Skirts + washes car",
                    true,
                ));
                items.push(MenuItem::option(
                    "Instant Wash Vehicle (Native)",
                    Action::WashVehicleNative,
                    "Cleans all dirt/mud via verified veh_wash_native + dirt comp reset",
                    true,
                ));
                items.push(MenuItem::sep("---Window Tint Presets (Shader Opacity)---"));
                items.push(MenuItem::option("Window Tint: None (0%)", Action::ApplyWindowTintPreset(0), "Clears window shader opacity back to crystal clear (0.00)", true));
                items.push(MenuItem::option("Window Tint: Light Smoke (30%)", Action::ApplyWindowTintPreset(1), "Applies 30% Light Smoke shader tint via veh_set_shader_tint_param", true));
                items.push(MenuItem::option("Window Tint: Dark Smoke (55%)", Action::ApplyWindowTintPreset(2), "Applies 55% Dark Smoke shader tint via veh_set_shader_tint_param", true));
                items.push(MenuItem::option("Window Tint: Limo (90%)", Action::ApplyWindowTintPreset(3), "Applies 90% Limo shader tint via veh_set_shader_tint_param", true));
                items.push(MenuItem::option("Window Tint: Pure Black (100%)", Action::ApplyWindowTintPreset(4), "Applies 100% Pure Black shader tint via veh_set_shader_tint_param", true));
                items.push(MenuItem::sep(&format!(
                    "---Vehicle Mod Categories ({} Slots | {} Applied)---",
                    cats.len(),
                    w9.lsc_mods_applied
                )));
                if cats.is_empty() {
                    items.push(MenuItem::tag(
                        "No Vehicle Mod Slots Scanned",
                        "Enter Car & Scan".into(),
                        "Get into any road vehicle and click 'Scan Current Vehicle Mod Slots' above",
                        true,
                    ));
                } else {
                    for (idx, cat) in cats.iter().enumerate() {
                        let cur_pos = cat
                            .items
                            .iter()
                            .position(|&h| h == cat.current_item)
                            .map(|p| p + 1)
                            .unwrap_or_else(|| {
                                self.lsc_cat_item_indices
                                    .get(idx)
                                    .copied()
                                    .unwrap_or(0)
                                    % (cat.items.len() + 1)
                            });
                        let val_lbl = if cur_pos == 0 {
                            format!("Stock / None (0/{})", cat.items.len())
                        } else {
                            format!("#{cur_pos} / {}", cat.items.len())
                        };
                        items.push(MenuItem::slider(
                            &truncate_menu_label(&cat.label, 30),
                            val_lbl,
                            Action::CycleVehicleLscCatItem(idx),
                            &format!(
                                "Left/Right or Enter to equip/remove {} mod items live (0x{:08X}, {} options — incl. Plate Frames & Tint items when supported)",
                                cat.label,
                                cat.cat_hash,
                                cat.items.len()
                            ),
                            true,
                        ));
                    }
                }
            }

            SubmenuId::VehicleTuningIds => {
                const WHEEL_TYPES: [&str; 13] = [
                    "0: Sport",
                    "1: Muscle",
                    "2: Lowrider",
                    "3: SUV",
                    "4: Offroad",
                    "5: Tuner",
                    "6: Bike",
                    "7: High End",
                    "8: Classic",
                    "9: Street",
                    "10: Track",
                    "11: Heavy",
                    "12: Custom",
                ];
                const SMOKE_PRESETS: [&str; 8] = [
                    "White",
                    "Red",
                    "Electric Blue",
                    "Neon Green",
                    "Hot Pink",
                    "Sunset Orange",
                    "Gold Yellow",
                    "Stealth Black",
                ];
                let bf1_on = (self.veh_bf1_mask & (1u32 << (self.veh_bf1_slot & 31))) != 0;
                let bf2_on = (self.veh_bf2_mask & (1u32 << (self.veh_bf2_slot & 31))) != 0;
                let w4 = hook::wave4_status();
                items.push(MenuItem::sep("---Numeric Mod / Extra & Handling IDs---"));
                items.push(MenuItem::slider(
                    "Bitfield 1 Mod/Extra Slot (0-31)",
                    format!("Slot #{} [{}]", self.veh_bf1_slot, if bf1_on { "ON" } else { "OFF" }),
                    Action::AdjustVehBf1Slot,
                    "Select Bitfield 1 slot (0 - 31) paired with veh_set_extra_bit1 <-> veh_clear_toggle_mod_bit",
                    true,
                ));
                items.push(MenuItem::toggle(
                    &format!("  Enable Bitfield 1 Slot #{}", self.veh_bf1_slot),
                    bf1_on,
                    Action::ToggleVehBf1Selected,
                    "Toggles the selected Bitfield 1 extra/mod bit with road-class & variation guards",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Bitfield 2 Mod/Extra Slot (0-31)",
                    format!("Slot #{} [{}]", self.veh_bf2_slot, if bf2_on { "ON" } else { "OFF" }),
                    Action::AdjustVehBf2Slot,
                    "Select Bitfield 2 slot (0 - 31; 23=Nitrous, 24=Turbo, 25=Sub, 26=Smoke, 27=Hydraulics, 28=Xenon)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    &format!("  Enable Bitfield 2 Slot #{}", self.veh_bf2_slot),
                    bf2_on,
                    Action::ToggleVehBf2Selected,
                    "Toggles the selected Bitfield 2 bit via paired veh_set_toggle_mod_bit <-> veh_clear_extra_bit2",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Tire Compound / Grip Preset",
                    WHEEL_TYPES[(self.veh_wheel_type_id as usize) % WHEEL_TYPES.len()].into(),
                    Action::AdjustVehWheelTypeId,
                    "Adjusts tire traction & handling grip compound preset (Sport/Track/Offroad/Drift) on road vehicles",
                    true,
                ));
                items.push(MenuItem::sep("---Paint IDs & Smoke---"));
                items.push(MenuItem::slider(
                    "Primary Paint ID (0-159)",
                    format!("Paint #{}", self.veh_paint_ids[0]),
                    Action::AdjustVehPaintId(0),
                    "Applies classic numeric Primary Paint ID (0 - 159) via 3-Tier MetaVehicle Paint Shop pipeline",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Secondary Paint ID (0-159)",
                    format!("Paint #{}", self.veh_paint_ids[1]),
                    Action::AdjustVehPaintId(1),
                    "Applies classic numeric Secondary Paint ID (0 - 159) via MetaVehicle Secondary Paint Shop slot",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Pearl / Sheen Accent ID (0-159)",
                    format!("Pearl #{}", self.veh_paint_ids[2]),
                    Action::AdjustVehPaintId(2),
                    "Applies MetaVehicle Tertiary / Pearlescent clearcoat tone (0 - 159) live",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Trim / Accent Paint ID (0-159)",
                    format!("Accent #{}", self.veh_paint_ids[3]),
                    Action::AdjustVehPaintId(3),
                    "Applies MetaVehicle Trim / Wheel Accent Paint ID (0 - 159) live",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Tyre Smoke RGB Preset",
                    SMOKE_PRESETS[self.veh_smoke_preset_idx % SMOKE_PRESETS.len()].into(),
                    Action::CycleVehSmokePreset,
                    "Native veh_set_smoke_floats RGB + Bitfield 2 Smoke slot (road vehicles only)",
                    true,
                ));
                items.push(MenuItem::sep("---Status---"));
                items.push(MenuItem::tag("Tuning Ops Applied", format!("{} Bitfield | Style #{}", w4.veh_bitfield_ops, w4.veh_driving_style_id), "Guarded road-vehicle ([veh+0xfa]<=6) & null-comp safe operations", true));
            }

            SubmenuId::VehicleExtras => {
                let sub_on = (self.veh_mod_bits_mask & (1u64 << 25)) != 0;
                items.push(MenuItem::sep("---Audio & Roof / Trim Extras---"));
                items.push(MenuItem::toggle("Subwoofer System (Mod 25)", sub_on, Action::ToggleVehModBit(25), "Native eVehicleModType::Subwoofer (bit 25) toggle", true));
                for extra_id in 1..=13u32 {
                    let on = (self.veh_extras_mask & (1u32 << extra_id)) != 0;
                    items.push(MenuItem::toggle(
                        &format!("Vehicle Extra #{extra_id}"),
                        on,
                        Action::ToggleVehExtra(extra_id),
                        "Native symmetrical Vehicle Extra setter/clearer (rollbar, roof, luggage, lightbar)",
                        true,
                    ));
                }
            }

            SubmenuId::VehicleDoors => {
                items.push(MenuItem::option("Open All Doors", Action::VehicleDoorsAll(0), "Swings open all doors, hood & trunk live", true));
                items.push(MenuItem::option("Shut All Doors", Action::VehicleDoorsAll(1), "Closes all doors, hood & trunk cleanly", true));
                items.push(MenuItem::option("Pop / Detach All Doors", Action::VehicleDoorsAll(2), "Detaches all doors from vehicle hinges", true));
                items.push(MenuItem::option("Latch Open Hood / Roof", Action::VehicleDoorLatch(4, true), "Native veh_set_door_control latch open on hood/convertible slot", true));
                items.push(MenuItem::option("Latch Open Trunk / Tailgate", Action::VehicleDoorLatch(5, true), "Native veh_set_door_control latch open on trunk slot", true));
                items.push(MenuItem::sep("---Individual Doors---"));
                const DOOR_NAMES: &[&str] = &[
                    "Front Left (Driver)",
                    "Front Right (Passenger)",
                    "Rear Left",
                    "Rear Right",
                    "Hood / Bonnet",
                    "Trunk / Boot",
                ];
                for (idx, name) in DOOR_NAMES.iter().enumerate() {
                    items.push(MenuItem::option(
                        &format!("Open {name}"),
                        Action::VehicleDoorSingle(0, idx as i32),
                        "Opens this specific door via native veh_door_open",
                        true,
                    ));
                    items.push(MenuItem::option(
                        &format!("Shut {name}"),
                        Action::VehicleDoorSingle(1, idx as i32),
                        "Shuts this specific door via native veh_door_shut",
                        true,
                    ));
                }
            }

            SubmenuId::SavedVehicles => {
                items.push(MenuItem::option("Save Current Vehicle Build... (.json)", Action::OpenTextPrompt(TextPromptKind::SaveCustomVehicle), "Saves model, RGB paint, LSC mods, window tint, neon RGB/channels, extras, driving style, grip & bypass flags to GotTwoApples/Vehicles/", true));
                items.push(MenuItem::toggle(
                    "Delete Mode (Select To Remove)",
                    self.saved_vehicle_delete_mode,
                    Action::ToggleSavedVehicleDeleteMode,
                    "When ON, pressing Enter on a saved ride below permanently deletes its .json file from GotTwoApples/Vehicles/",
                    true,
                ));
                items.push(MenuItem::sep(&format!("---Saved Rides ({})---", self.saved_vehicles.len())));
                if self.saved_vehicles.is_empty() {
                    items.push(MenuItem::tag("No Saved Rides Yet", "Empty".into(), "Use 'Save Current Vehicle Build...' above to persist your ride", true));
                } else {
                    for (idx, name) in self.saved_vehicles.iter().enumerate() {
                        let cat_slug = vehicle_category_slug("Cars", name);
                        let (label, action, desc) = if self.saved_vehicle_delete_mode {
                            (
                                format!("[DELETE] {name}"),
                                Action::DeleteSavedVehicle(idx),
                                "Permanently deletes this saved custom ride .json from GotTwoApples/Vehicles/",
                            )
                        } else {
                            (
                                name.clone(),
                                Action::LoadSavedVehicle(idx),
                                "Spawns saved custom vehicle & restores paint, mods, tint, neon RGB, grip & tuning",
                            )
                        };
                        items.push(MenuItem::option(
                            &label,
                            action,
                            desc,
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Vehicle,
                            title: name.clone(),
                            subtitle: if self.saved_vehicle_delete_mode {
                                "Click To Delete Ride".into()
                            } else {
                                "Saved Apex Customs Build".into()
                            },
                            badge: if self.saved_vehicle_delete_mode {
                                "DEL".into()
                            } else {
                                "SAVED".into()
                            },
                            exact_slug: slugify(name),
                            hash_hex: String::new(),
                            category_slug: cat_slug.into(),
                        }));
                    }
                }
            }

            SubmenuId::TeleportOptions => {
                let wp_src = self.world.waypoint_source.unwrap_or("Waypoint");
                let wp_dist_str = match (self.world.waypoint_xyz, self.world.player_xyz) {
                    (Some([wx, wy, _]), Some([px, py, _])) => {
                        let d = (wx - px).hypot(wy - py);
                        format!("ACTIVE ({wx:.0}, {wy:.0}) [{d:.0}m] via {wp_src} — Safe HeightMap Ground-Z. Press Enter or F6 anytime")
                    }
                    (Some([wx, wy, _]), None) => {
                        format!("ACTIVE ({wx:.0}, {wy:.0}) via {wp_src} — Safe HeightMap Ground-Z. Press Enter or F6 anytime")
                    }
                    (None, _) => {
                        "No pin active — Open Pause Map (Esc/Start) -> Place Pin, OR open Waypoint Manager below (Shift+F6)".into()
                    }
                };
                items.push(MenuItem::option("Teleport To Waypoint [F6]", Action::TeleportWaypoint, &wp_dist_str, true));
                items.push(MenuItem::toggle("Auto-Teleport To Waypoint", self.auto_tp_waypoint, Action::ToggleAutoTpWaypoint, "Automatically warps you (and your car!) onto solid ground the instant you place a new map pin", true));
                items.push(MenuItem::submenu("Waypoint Manager [Shift+F6]", SubmenuId::WaypointManager, "Full Waypoint Menu: Drop pins by X/Y, Landmark, Favourite, Ahead, Auto-Pilot & F6 Hotkey", true));
                items.push(MenuItem::option("Teleport To Nearest Map POI / Club Blip", Action::TeleportNearestPoiBlip, "Scans g_BlipPool for the nearest map venue/POI blip & warps safely onto solid ground", true));
                items.push(MenuItem::option("Forward (+5m)", Action::TeleportForward, "Warp 5 metres ahead along your live 3D heading (+ vehicle)", true));
                items.push(MenuItem::option("Into Nearest Vehicle", Action::TeleportNearestVehicle, "Finds closest CVehicle* and warps you straight into the driver's seat", true));
                items.push(MenuItem::toggle("Reveal Entire Map (No Fog of War)", self.cfg.reveal_full_map, Action::ToggleRevealFullMap, "Unlocks & reveals the ENTIRE Pause Map & Minimap immediately (removes Fog of War, saved in GotTwoApples.ini)", true));
                items.push(MenuItem::option("Reset Map Fog of War", Action::ResetMapFogOfWar, "Wipes discovered map tiles and restores default Fog of War cleanly.", true));
                items.push(MenuItem::toggle("Display Coords (XYZH)", self.cfg.display_xyzh, Action::ToggleDisplayXyzh, "Show X / Y / Z / Heading HUD in top-right", true));
                items.push(MenuItem::sep("---Ready To Go & World Atlas---"));
                items.push(MenuItem::submenu(
                    &format!(
                        "Custom Bookmarks & World Atlas ({} + {})",
                        self.teleport_bookmarks.len(),
                        self.atlas_locations.len()
                    ),
                    SubmenuId::TeleportBookmarks,
                    "Save & delete custom XYZ bookmarks in GotTwoApples/teleports.json + browse verified World Atlas locations",
                    true,
                ));
                items.push(MenuItem::submenu(&format!("Metro Landmarks ({} Spots)", METRO_LOCATIONS.len()), SubmenuId::TeleportMetro, "Metro landmarks, beaches, harbor, clubs, nightlife districts, airstrips & skydive launches", true));
                items.push(MenuItem::sep("---Custom---"));
                items.push(MenuItem::submenu("Custom Coordinates", SubmenuId::TeleportCustomCoords, "Dial exact X / Y / Z world coordinates", true));
                items.push(MenuItem::submenu("Favourites (.ini Legacy)", SubmenuId::TeleportFavourites, "Legacy Favourites.ini bookmarks", true));
            }

            SubmenuId::WaypointManager => {
                let status_val = match (self.world.waypoint_xyz, self.world.player_xyz) {
                    (Some([wx, wy, _]), Some([px, py, _])) => {
                        let d = (wx - px).hypot(wy - py);
                        if let Some(src) = self.world.waypoint_source {
                            format!("{wx:.0}, {wy:.0} ({d:.0}m · {src})")
                        } else {
                            format!("{wx:.0}, {wy:.0} ({d:.0}m)")
                        }
                    }
                    (Some([wx, wy, _]), None) => {
                        if let Some(src) = self.world.waypoint_source {
                            format!("{wx:.0}, {wy:.0} ({src})")
                        } else {
                            format!("{wx:.0}, {wy:.0}")
                        }
                    }
                    (None, _) => "None".into(),
                };
                items.push(MenuItem::tag(
                    "Active Waypoint",
                    status_val,
                    "Place a pin on the Pause Map (Esc/Start -> Map), or drop one below",
                    true,
                ));
                items.push(MenuItem::option(
                    "Teleport To Waypoint [F6]",
                    Action::TeleportWaypoint,
                    "Safe HeightMap + Collision-Settle warp to your active map/GPS waypoint (+ vehicle)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "F6 / Shift+F6 Hotkeys",
                    self.waypoint_hotkey_f6,
                    Action::ToggleWaypointHotkey,
                    "F6 = Instant Waypoint Teleport | Shift+F6 = Open Waypoint Manager directly (even when menu is closed)",
                    true,
                ));
                items.push(MenuItem::sep("---Drop / Plot Waypoint---"));
                items.push(MenuItem::option(
                    "Drop Waypoint By X, Y...",
                    Action::OpenTextPrompt(TextPromptKind::WaypointCoords),
                    "Type exact X, Y coordinates to drop a map & GPS waypoint pin",
                    true,
                ));
                items.push(MenuItem::option(
                    "Drop Waypoint Ahead (+120m)",
                    Action::SetWaypointAhead,
                    "Plots a map & GPS waypoint 120m ahead of your heading",
                    true,
                ));
                items.push(MenuItem::option(
                    "Drop Waypoint Ahead (+500m)",
                    Action::SetWaypointAhead500,
                    "Plots a map & GPS waypoint 500m ahead of your heading",
                    true,
                ));
                items.push(MenuItem::submenu(
                    &format!("Drop Waypoint At Landmark ({})", METRO_LOCATIONS.len()),
                    SubmenuId::WaypointLandmarks,
                    "Pick any Metro landmark or club district to plot a GPS route & map pin",
                    true,
                ));
                items.push(MenuItem::submenu(
                    "Drop Waypoint At Favourite",
                    SubmenuId::WaypointFavourites,
                    "Plot a GPS route & map pin to any of your saved Favourites",
                    true,
                ));
                items.push(MenuItem::sep("---Manage Pin---"));
                items.push(MenuItem::option(
                    "Save Active Waypoint To Favourites...",
                    Action::OpenTextPrompt(TextPromptKind::WaypointFavName),
                    "Bookmark your current active map waypoint to GotTwoApples/Favourites.ini",
                    true,
                ));
                items.push(MenuItem::option(
                    "Clear Active Waypoint",
                    Action::ClearWaypoint,
                    "Clears the active map & GPS waypoint via native set_waypoint_off",
                    true,
                ));
            }

            SubmenuId::WaypointLandmarks => {
                for (idx, (name, c)) in METRO_LOCATIONS.iter().enumerate() {
                    items.push(MenuItem::option(
                        name,
                        Action::SetWaypointPreset(idx),
                        &format!("Plot GPS Waypoint -> ({:.0}, {:.0}) [Press F6 to warp!]", c[0], c[1]),
                        true,
                    ));
                }
            }

            SubmenuId::WaypointFavourites => {
                if self.favourite_coords.is_empty() {
                    items.push(MenuItem::tag(
                        "No Saved Favourites",
                        "Empty".into(),
                        "Save a spot in Teleport & Waypoints -> Favourites first",
                        true,
                    ));
                } else {
                    for (idx, fav) in self.favourite_coords.iter().enumerate() {
                        items.push(MenuItem::option(
                            &fav.name,
                            Action::SetWaypointFavourite(idx),
                            &format!("Plot GPS Waypoint -> ({:.0}, {:.0}) [Press F6 to warp!]", fav.coords[0], fav.coords[1]),
                            true,
                        ));
                    }
                }
            }

            SubmenuId::TeleportMetro => {
                for (idx, (name, c)) in METRO_LOCATIONS.iter().enumerate() {
                    items.push(MenuItem::option(
                        name,
                        Action::TeleportPreset(idx),
                        &format!("Warp -> XYZ: {:.1}, {:.1}, {:.1}", c[0], c[1], c[2]),
                        true,
                    ));
                }
            }

            SubmenuId::TeleportCustomCoords => {
                items.push(MenuItem::option("Grab Player XYZ", Action::GrabLiveCoords, "Copy CPed X/Y/Z into sliders via rvas.json", true));
                items.push(MenuItem::option("Input X, Y, Z...", Action::OpenTextPrompt(TextPromptKind::CustomCoords), "Type exact coordinates directly (e.g. 1420, -1840, 12.5)", true));
                items.push(MenuItem::slider("  X", format!("{:.1}", self.custom_coords[0]), Action::AdjustCoordX, "Adjust X coordinate (+/- 10m)", true));
                items.push(MenuItem::slider("  Y", format!("{:.1}", self.custom_coords[1]), Action::AdjustCoordY, "Adjust Y coordinate (+/- 10m)", true));
                items.push(MenuItem::slider("  Z", format!("{:.1}", self.custom_coords[2]), Action::AdjustCoordZ, "Adjust Z altitude (+/- 5m)", true));
                items.push(MenuItem::option("Apply Teleport", Action::ApplyCustomCoords, "Warps cleanly via CEntity::SetMatrix + UpdateWorldPosition (no snap-back)", true));
                items.push(MenuItem::option("Save To Favourites...", Action::OpenTextPrompt(TextPromptKind::FavouriteName), "Type custom name and persist to GotTwoApples/Favourites.ini", true));
            }

            SubmenuId::TeleportFavourites => {
                items.push(MenuItem::option("Save Named Spot...", Action::OpenTextPrompt(TextPromptKind::FavouriteName), "Type custom bookmark name for current XYZ", true));
                items.push(MenuItem::option("Quick Save Current XYZ", Action::SaveFavouriteCoord, "Quickly add current coordinates to Favourites.ini", true));
                items.push(MenuItem::sep("---Saved Locations---"));
                for (idx, fav) in self.favourite_coords.iter().enumerate() {
                    items.push(MenuItem::option(
                        &fav.name,
                        Action::ApplyFavouriteCoord(idx),
                        &format!("Warp -> XYZ: {:.1}, {:.1}, {:.1}", fav.coords[0], fav.coords[1], fav.coords[2]),
                        true,
                    ));
                }
            }

            SubmenuId::TeleportBookmarks => {
                items.push(MenuItem::option(
                    "Save Current Spot... (teleports.json)",
                    Action::OpenTextPrompt(TextPromptKind::SaveBookmarkName),
                    "Saves your current player X, Y, Z & heading into GotTwoApples/teleports.json",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Delete Bookmark Mode",
                    self.bookmark_delete_mode,
                    Action::ToggleBookmarkDeleteMode,
                    "When ON, pressing Enter on a custom bookmark below removes it from GotTwoApples/teleports.json",
                    true,
                ));
                items.push(MenuItem::sep(&format!(
                    "---Custom Bookmarks ({})---",
                    self.teleport_bookmarks.len()
                )));
                if self.teleport_bookmarks.is_empty() {
                    items.push(MenuItem::tag(
                        "No Custom Bookmarks Yet",
                        "Empty".into(),
                        "Select 'Save Current Spot...' above to bookmark your exact XYZ & heading",
                        true,
                    ));
                } else {
                    for (idx, bm) in self.teleport_bookmarks.iter().enumerate() {
                        let (label, action, desc) = if self.bookmark_delete_mode {
                            (
                                format!("[DELETE] {}", bm.name),
                                Action::DeleteTeleportBookmark(idx),
                                format!(
                                    "Remove bookmark '{}' ({:.1}, {:.1}, {:.1}) from teleports.json",
                                    bm.name, bm.x, bm.y, bm.z
                                ),
                            )
                        } else {
                            (
                                bm.name.clone(),
                                Action::TeleportToBookmark(idx),
                                format!(
                                    "Warp -> {:.1}, {:.1}, {:.1} (Hdg {:.0} deg)",
                                    bm.x, bm.y, bm.z, bm.heading_deg
                                ),
                            )
                        };
                        items.push(MenuItem::option(&label, action, &desc, true));
                    }
                }
                let cat_lbl = self
                    .atlas_categories
                    .get(self.atlas_category_idx)
                    .map(String::as_str)
                    .unwrap_or("All");
                let matching: Vec<usize> = self
                    .atlas_locations
                    .iter()
                    .enumerate()
                    .filter(|(_, loc)| cat_lbl == "All" || loc.category.eq_ignore_ascii_case(cat_lbl))
                    .map(|(i, _)| i)
                    .collect();
                items.push(MenuItem::sep(&format!(
                    "---World Atlas ({} / {})---",
                    matching.len(),
                    self.atlas_locations.len()
                )));
                items.push(MenuItem::slider(
                    "Atlas Category",
                    cat_lbl.into(),
                    Action::CycleAtlasCategory,
                    "Filter verified World Atlas landmarks, interiors, beaches, clubs, airports & rooftops by category",
                    true,
                ));
                if self.atlas_locations.is_empty() {
                    items.push(MenuItem::tag(
                        "World Atlas",
                        "No locations in names.json".into(),
                        "Populate locations[] in GotTwoApples/names.json (Schema v6) & press Ctrl+F7 to hot-reload",
                        true,
                    ));
                } else if matching.is_empty() {
                    items.push(MenuItem::tag(
                        "No Matching Locations",
                        "0 Found".into(),
                        "Switch Atlas Category above to browse other spots.",
                        true,
                    ));
                } else {
                    for idx in matching {
                        let loc = &self.atlas_locations[idx];
                        let desc = if loc.desc.is_empty() {
                            format!(
                                "[{}] Warp -> {:.1}, {:.1}, {:.1}",
                                loc.category, loc.x, loc.y, loc.z
                            )
                        } else {
                            format!(
                                "[{}] {} ({:.1}, {:.1}, {:.1})",
                                loc.category, loc.desc, loc.x, loc.y, loc.z
                            )
                        };
                        items.push(MenuItem::option(
                            &truncate_menu_label(&loc.name, 38),
                            Action::TeleportToAtlasLocation(idx),
                            &desc,
                            true,
                        ));
                    }
                }
            }

            SubmenuId::WeaponOptions => {
                items.push(MenuItem::sep("---Trigger & Reticle---"));
                items.push(MenuItem::slider("Custom Reticle", CROSSHAIR_STYLES[self.cfg.crosshair_style].into(), Action::CycleCrosshair, "On-screen custom crosshair overlay", true));
                items.push(MenuItem::sep("---Ammo & Melee Hax---"));
                items.push(MenuItem::toggle("Explosive Ammo", self.wep_explosive, Action::ToggleExplosiveBullets, "Native PLAYER_RESET_FLAG_EXPLOSIVE_AMMO_ON every frame", true));
                items.push(MenuItem::toggle("Fire Ammo", self.wep_fire, Action::ToggleFireAmmo, "Native PLAYER_RESET_FLAG_FIRE_AMMO_ON every frame", true));
                items.push(MenuItem::toggle("Explosive Melee", self.wep_explosive_melee, Action::ToggleExplosiveMelee, "Native PLAYER_RESET_FLAG_EXPLOSIVE_MELEE_ON every frame", true));
                items.push(MenuItem::sep("---Arsenal (Physical Inventory Slots)---"));
                items.push(MenuItem::option(
                    "Give Balanced Wheel Loadout",
                    Action::GiveTacticalLoadout,
                    "Grants & equips 12 balanced weapons across Pistols, SMGs, Rifles, Shotguns, Heavy & Melee",
                    true,
                ).with_preview_spec(PreviewSpec {
                    kind: PreviewKind::Weapon,
                    title: "Balanced Tactical Loadout".into(),
                    subtitle: "12 Multi-Class Firearms + Max Reserve Ammo".into(),
                    badge: "LOADOUT".into(),
                    exact_slug: "balanced_loadout".into(),
                    hash_hex: String::new(),
                    category_slug: "rifles".into(),
                }));
                items.push(MenuItem::option("Refill All Ammo", Action::RefillAllAmmo, "Tops up active clip & carried reserve ammo via secondary ammo inventory", true));
                items.push(MenuItem::option("Remove All Weapons", Action::RemoveAllWeapons, "SwissTable weapon removal clearing carried weapons from CPedInventory", true));
                items.push(MenuItem::sep("---Weapon Maintenance & Wear---"));
                items.push(MenuItem::toggle("No Weapon Degradation", self.wep_no_degradation, Action::ToggleNoWepDegradation, "Locks degradation bit OFF + PCF_IgnoreWeaponDegradation (294) + auto-clean", true));
                items.push(MenuItem::option("Clean Active Weapon (0% Wear)", Action::CleanActiveWeapon, "Zeroes active weapon degradation float & clears rust/mud/soot bits", true));
                items.push(MenuItem::slider("Weapon Soot Wear", format!("{}%", (self.wep_soot * 100.0).round() as u32), Action::AdjustWeaponSoot, "CWeaponComponentDegradation Soot channel (0% - 100%)", true));
                items.push(MenuItem::slider("Weapon Dirt / Mud Wear", format!("{}%", (self.wep_dirt * 100.0).round() as u32), Action::AdjustWeaponDirt, "CWeaponComponentDegradation Dirt/Mud channel (0% - 100%)", true));
                items.push(MenuItem::slider("Weapon Rust Wear", format!("{}%", (self.wep_rust * 100.0).round() as u32), Action::AdjustWeaponRust, "CWeaponComponentDegradation Rust channel (0% - 100%)", true));
                items.push(MenuItem::toggle("Weapon Flashlight / Laser", self.wep_flashlight, Action::ToggleWeaponFlashlight, "Native CWeaponComponentFlashlight toggle on active firearm", true));
                items.push(MenuItem::toggle("Fast / Unpenalized Reloads", self.wep_fast_reload, Action::ToggleFastReloadFlag, "Sets PCF_DisableReloadMultiplier (424) removing sluggish reload penalties", true));
                items.push(MenuItem::option("Cycle Active Ammo Variant", Action::CycleWeaponAmmoType, "Auto-grants & switches weapon ammo (Standard / Express / HP / AP)", true));
                items.push(MenuItem::slider(
                    "Explosion Type (16 Types)",
                    EXPLOSION_TAGS[self.explosion_tag_idx % EXPLOSION_TAGS.len()].1.into(),
                    Action::CycleExplosionTag,
                    "Select Lightning Strike, Firework, Water Hydrant, Molotov, Gas, Dynamite & more for Fun/Veh Guns",
                    true,
                ));
                items.push(MenuItem::toggle("Soft-Lock Aimbot (RMB+LMB / LT+RT)", self.wep_aimbot, Action::ToggleAimbot, "Crosshair aim assist: hold Aim + Fire (KB+M or Controller) for lethal strike on aimed ped", true));
                items.push(MenuItem::toggle("Triggerbot (Auto-Fire on RMB / LT)", self.wep_triggerbot, Action::ToggleTriggerbot, "Automatically fires lethal hit when aiming crosshair (RMB or LT) over any hostile NPC", true));
                items.push(MenuItem::toggle("Tranquilizer / Knockout Rounds", self.wep_tranq_rounds, Action::ToggleTranqRounds, "Non-lethal LMB / RT rounds knock down & surrender aimed NPCs without killing", true));
                items.push(MenuItem::slider("Fun Gun Mode (22 Guns)", FUN_GUN_MODES[self.fun_gun_mode % FUN_GUN_MODES.len()].into(), Action::CycleFunGunMode, "22 WorldProbe 3D Raycast Fun Guns (LMB or RT): Teleport, Explosive, Fire, Lightning, Hydrant, Firework, Delete & more", true));
                items.push(MenuItem::toggle("Engine Rapid Fire (CWeaponInfo)", self.wep_engine_rapid_fire, Action::ToggleEngineRapidFire, "CWeaponInfo TimeBetweenShots scaling (saves & restores original weapon fire rates cleanly)", true));
                items.push(MenuItem::slider("Rapid Fire Multiplier", format!("{:.1}x", self.wep_engine_rapid_fire_mult), Action::AdjustEngineRapidFireMult, "Fire-rate speedup for Engine Rapid Fire (1.5x - 10.0x, floored safely at 0.03s/shot)", true));
                items.push(MenuItem::toggle("Infinite Ammo", self.wep_inf_ammo, Action::ToggleInfAmmo, "Native SetWeaponInfiniteAmmo on active & carried weapons", true));
                items.push(MenuItem::toggle("No Reload", self.wep_no_reload, Action::ToggleNoReload, "Native SetPedInfiniteAmmoClip + real SetAmmoInClip (clean normal reload when OFF)", true));
                items.push(MenuItem::option("Instant Refill Weapon Ammo (Native)", Action::InstantRefillWeaponAmmo, "Direct verified wep_refill_instant_native + clip top-up", true));
                items.push(MenuItem::toggle("One-Hit Kill", self.wep_one_hit, Action::ToggleOneHitKill, "1000.0x player weapon damage multiplier on CPed combat comp", true));
                items.push(MenuItem::slider("Damage Multiplier", format!("{:.1}x", self.wep_damage_mult), Action::AdjustWeaponDamage, "Scale player weapon damage output (1.0x - 10.0x)", true));
                let scan_w_lbl = if self.live_weapons.is_empty() {
                    "Scan Sandbox Engine Weapon Table".into()
                } else {
                    format!("Rescan Weapons ({} Found)", self.live_weapons.len())
                };
                items.push(MenuItem::option(&scan_w_lbl, Action::ScanLiveWeapons, "Walks g_WeaponInfoTable & g_ItemInfoTable in RAM to list ALL weapons", true));
                let wcat_lbl = WEAPON_CATEGORIES[self.wep_category_idx % WEAPON_CATEGORIES.len()];
                items.push(MenuItem::slider("Weapon Category", wcat_lbl.into(), Action::CycleWeaponCategory, "Filter arsenal by Pistols, SMGs, Rifles, Shotguns, Heavy or Melee", true));
                let wsearch_lbl = if self.weapon_search.is_empty() {
                    "Search Weapons...".into()
                } else {
                    format!("Search: \"{}\"", self.weapon_search)
                };
                items.push(MenuItem::option(&wsearch_lbl, Action::OpenTextPrompt(TextPromptKind::WeaponSearch), "Type to filter all discovered Sandbox Engine weapons by name or hash", true));
                if !self.weapon_search.is_empty() {
                    items.push(MenuItem::option("Clear Weapon Search", Action::ClearWeaponSearch, "Show full uncapped weapon catalog", true));
                }
                if !self.live_weapons.is_empty() {
                    let shown = self.filtered_wep_indices.len();
                    let header = if shown == self.live_weapons.len() {
                        format!("---All Discovered Weapons ({shown})---")
                    } else {
                        format!("---Discovered Weapons ({shown} / {})---", self.live_weapons.len())
                    };
                    items.push(MenuItem::sep(&header));
                    for &idx in &self.filtered_wep_indices {
                        let w = &self.live_weapons[idx];
                        let w_slug = weapon_category_slug(&w.category);
                        let desc = if w.model_name.is_empty() {
                            format!("Give & equip [{}] 0x{:08X} (ammo_types={}) via CPedInventory", w.category, w.hash32, w.ammo_types)
                        } else {
                            format!("Give & equip [{}] {} (0x{:08X}, ammo_types={}) via CPedInventory", w.category, w.model_name, w.hash32, w.ammo_types)
                        };
                        let row_label = truncate_menu_label(&w.name, 36);
                        items.push(MenuItem::option(
                            &row_label,
                            Action::GiveLiveWeapon(idx),
                            &desc,
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Weapon,
                            title: w.name.clone(),
                            subtitle: format!("{}  •  0x{:08X}", w.category, w.hash32),
                            badge: w_slug.to_ascii_uppercase(),
                            exact_slug: slugify(&w.name),
                            hash_hex: format!("{:08x}", w.hash32),
                            category_slug: w_slug.into(),
                        }));
                    }
                    if shown == 0 {
                        items.push(MenuItem::tag("No Weapons Match Filter", "0 Found".into(), "Clear Weapon Search or change Weapon Category above.", true));
                    }
                }
            }

            SubmenuId::GravityGun => {
                let st = hook::wave2_status();
                let held_lbl = match st.grav_held_kind {
                    1 => "Holding Vehicle",
                    2 => "Holding NPC",
                    3 => "Holding Prop",
                    _ => "Idle",
                };
                items.push(MenuItem::sep("---Gravity Gun Controls---"));
                items.push(MenuItem::toggle(
                    "Gravity Gun (RMB/LT Hold, LMB/RT Fire)",
                    self.gravity_gun_mode,
                    Action::ToggleGravityGun,
                    "Aim to smoothly levitate vehicles, NPCs & props; press Fire to blast forward",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Hold Distance",
                    format!("{:.1} m", self.gravity_gun_dist),
                    Action::AdjustGravityGunDist,
                    "Distance in front of the camera where levitated targets hover (4.0 - 25.0 m)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Launch Force",
                    format!("{:.0} m/s", self.gravity_gun_force),
                    Action::AdjustGravityGunForce,
                    "Forward launch velocity when firing a held entity (25 - 150 m/s)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Include Props / Objects",
                    self.gravity_gun_include_props,
                    Action::ToggleGravityGunProps,
                    "Allow Gravity Gun to grab dynamic world props in addition to vehicles & NPCs",
                    true,
                ));
                items.push(MenuItem::sep("---Status---"));
                items.push(MenuItem::tag(
                    "Gravity Gun State",
                    held_lbl.into(),
                    "Shows whether a vehicle, NPC, or prop is currently levitated",
                    true,
                ));
            }

            SubmenuId::VehicleLaunchGun => {
                let st = hook::wave2_status();
                items.push(MenuItem::sep("---Vehicle Launch Gun---"));
                items.push(MenuItem::toggle(
                    "Vehicle Launch Gun (LMB / RT)",
                    self.car_launch_gun_mode,
                    Action::ToggleCarLaunchGun,
                    "Fires vehicles nose-first 6.5m ahead along your aim ray (~300ms cooldown)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Launch Speed",
                    format!("{:.0} m/s", self.car_launch_speed),
                    Action::AdjustCarLaunchSpeed,
                    "Initial forward muzzle velocity of launched vehicles (40 - 150 m/s)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Randomize Vehicle Model",
                    self.car_launch_random,
                    Action::ToggleCarLaunchRandom,
                    "ON: launches random scanned road cars; OFF: launches your last selected vehicle",
                    true,
                ));
                items.push(MenuItem::option(
                    "Clear Launched Vehicles",
                    Action::ClearLaunchedVehicles,
                    "Destroys all active vehicles in the 10-car launcher FIFO ring",
                    true,
                ));
                items.push(MenuItem::sep("---Ring Status---"));
                items.push(MenuItem::tag(
                    "Active Launched Cars",
                    format!("{} / 10", st.launched_veh_count),
                    "Bounded FIFO ring auto-cleans oldest cars after 10 launches for zero memory bloat",
                    true,
                ));
            }

            SubmenuId::WaterSeaLevel => {
                let st = hook::wave2_status();
                const SEA_STATES: [(&str, i32); 6] = [
                    ("Default (-1)", -1),
                    ("Calm (0)", 0),
                    ("Light (2)", 2),
                    ("Choppy (5)", 5),
                    ("Storm (8)", 8),
                    ("Hurricane (12)", 12),
                ];
                let (wave_lbl, _) = SEA_STATES[self.water_sea_state_idx % SEA_STATES.len()];
                items.push(MenuItem::sep("---Global Sea Level---"));
                items.push(MenuItem::slider(
                    "Sea Level Offset (m)",
                    format!("{:+.1} m", self.sea_level_offset),
                    Action::AdjustSeaLevelOffset,
                    "Adjust global ocean & water quad height (-50.0 m .. +120.0 m, auto-restores on Reset/Unload)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Ocean Wave / Sea State",
                    wave_lbl.into(),
                    Action::CycleWaterSeaState,
                    "Override ocean wave simulation intensity (-1 Default, 0 Calm .. 12 Hurricane)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Reset Normal Water & Sea Level",
                    Action::ResetWaterAndSeaLevel,
                    "Restores exact snapshotted original water quad heights and default ocean wave state",
                    true,
                ));
                items.push(MenuItem::sep("---Flood & Drain Presets---"));
                items.push(MenuItem::option("Normal Sea Level (0 m)", Action::SetSeaLevelPreset(0), "Restores baseline sea level (+0.0 m)", true));
                items.push(MenuItem::option("Ankle Flood (+3 m)", Action::SetSeaLevelPreset(3), "Raises sea level +3.0 m onto low coastal roads", true));
                items.push(MenuItem::option("Street Flood (+8 m)", Action::SetSeaLevelPreset(8), "Submerges downtown streets & beaches (+8.0 m)", true));
                items.push(MenuItem::option("Rooftop Flood (+25 m)", Action::SetSeaLevelPreset(25), "Floods multi-story buildings & overpasses (+25.0 m)", true));
                items.push(MenuItem::option("Atlantis Deep Flood (+60 m)", Action::SetSeaLevelPreset(60), "Extreme city-wide ocean flood (+60.0 m)", true));
                items.push(MenuItem::option("Drain Ocean (-50 m)", Action::SetSeaLevelPreset(-50), "Drops ocean level -50.0 m to explore the dry seabed", true));
                items.push(MenuItem::sep("---Water Telemetry---"));
                items.push(MenuItem::tag(
                    "Snapshotted Water Quads",
                    format!("{}", st.water_quad_count),
                    "Original WaterQuad Z values safely backed up for lossless restore",
                    true,
                ));
            }

            SubmenuId::ZombieApocalypse => {
                let st = hook::wave2_status();
                items.push(MenuItem::sep("---Zombie Apocalypse Mode---"));
                items.push(MenuItem::toggle(
                    "Zombie Apocalypse Mode",
                    self.zombie_apocalypse_mode,
                    Action::ToggleZombieApocalypse,
                    "Disables cops & turns nearby NPCs into bloodied bare-handed melee zombies chasing you",
                    true,
                ));
                items.push(MenuItem::option(
                    "Spawn Zombie Horde (5)",
                    Action::SpawnZombieHorde,
                    "Spawns a staggered 5-zombie melee horde around you",
                    true,
                ));
                items.push(MenuItem::option(
                    "Clear Zombie Horde",
                    Action::ClearZombieHorde,
                    "Destroys spawned horde zombies and resets conversion tracking",
                    true,
                ));
                items.push(MenuItem::sep("---Outbreak Status---"));
                items.push(MenuItem::tag(
                    "Spawned Horde / Converted",
                    format!("{} / {}", st.zombie_horde_count, st.zombie_converted_count),
                    "Active spawned horde members and converted nearby world NPCs",
                    true,
                ));
            }

            SubmenuId::MissionLauncher => {
                let st = hook::wave5_status();
                let w6 = hook::wave6_status();
                let status_tag = if st.pending_mission_hash != 0 {
                    format!(
                        "Streaming 0x{:08X} (slot {})",
                        st.pending_mission_hash, st.pending_mission_stream_idx
                    )
                } else if st.mission_active {
                    if st.active_mission_hash != 0 {
                        format!("Active (0x{:08X})", st.active_mission_hash)
                    } else {
                        "Active".into()
                    }
                } else {
                    "Idle".into()
                };
                let pool_len = if !self.filtered_mission_indices.is_empty() {
                    self.filtered_mission_indices.len()
                } else {
                    self.mission_catalog.len()
                };
                let bag_rem = self.mission_shuffle_bag.remaining(pool_len);
                let chapter_lbl = self
                    .mission_chapters
                    .get(self.mission_chapter_idx)
                    .map(String::as_str)
                    .unwrap_or("All");

                items.push(MenuItem::sep("---Active Mission Controls (Live Pause Channel)---"));
                items.push(MenuItem::option(
                    "Skip Current Mission Stage / Checkpoint",
                    Action::DispatchPauseMissionAction(0),
                    "Dispatches the official Pause Menu Skip Stage event on the always-subscribed Pause channel",
                    true,
                ));
                items.push(MenuItem::option(
                    "Restart Current Mission Stage",
                    Action::DispatchPauseMissionAction(1),
                    "Dispatches the official Pause Menu Restart Stage / Retry Checkpoint event",
                    true,
                ));
                items.push(MenuItem::option(
                    "Restart Current Mission",
                    Action::DispatchPauseMissionAction(2),
                    "Dispatches the official Pause Menu Restart Mission event cleanly",
                    true,
                ));
                items.push(MenuItem::option(
                    "Quit Active Mission (Clean Exit)",
                    Action::DispatchPauseMissionAction(3),
                    "Dispatches the official Pause Menu Quit Mission event so the story controller exits cleanly",
                    true,
                ));
                items.push(MenuItem::tag(
                    "UI Event Channels",
                    format!(
                        "Pause={} | Progress={} | Ops={}",
                        if w6.pause_channel_subscribed { "" } else { "OFF" },
                        if w6.progress_channel_subscribed { "" } else { "MenuOnly" },
                        w6.pause_mission_actions_ok
                    ),
                    "SwissTable channel subscription status (Pause is always live; Progress requires Pause -> Progress -> Missions)",
                    true,
                ));
                items.push(MenuItem::sep("---Mission Control (Async)---"));
                items.push(MenuItem::tag(
                    "Mission Status",
                    status_tag,
                    "Native mission active flag & non-blocking script stream progress (never freezes main thread)",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Thread / Launched / Aborted",
                    format!(
                        "#{} | {} ok / {} abort",
                        st.last_launched_thread_id, st.missions_launched_ok, st.missions_aborted
                    ),
                    "Last launched script thread handle and cumulative session launch/abort counters",
                    true,
                ));
                if st.ui_replay_ret == 3 {
                    items.push(MenuItem::tag(
                        "Story Recap / Standalone Scripts",
                        "Standalone = Direct | Story = Recap".into(),
                        "Standalone 0-arg activity/minigame scripts launch directly; Story entries open the in-game Story Recap card (replay is disabled in this build).",
                        true,
                    ));
                }
                items.push(MenuItem::option(
                    &format!("Launch Next Shuffled Mission (Bag: {bag_rem}/{pool_len})"),
                    Action::LaunchNextShuffledMission,
                    "Draws a non-repeating Fisher-Yates mission from the active chapter/filter and streams it asynchronously",
                    true,
                ));
                items.push(MenuItem::option(
                    "Abort / Terminate Active Launched Mission",
                    Action::AbortActiveMission,
                    "Cancels any pending script stream and cleanly terminates the last launched mission thread",
                    true,
                ));
                items.push(MenuItem::option(
                    "Refresh Mission Status",
                    Action::RefreshMissionStatus,
                    "Polls read-only active mission script hash immediately (zero autosave side effects)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Dump Script Store Diagnostics",
                    Action::DumpScriptStoreDiag,
                    "Writes 1 ms read-only g_ScriptStore hashes & active script threads to GotTwoApples/script_store_dump.txt",
                    true,
                ));
                if st.store_entries > 0 || st.ui_replay_ret > 0 {
                    items.push(MenuItem::tag(
                        "Store / UI Replay",
                        format!(
                            "{} entries / {} bkt | UI={}",
                            st.store_entries, st.store_buckets, st.ui_replay_ret
                        ),
                        "G_ScriptStore hash table size and Pause Menu UI Replay dispatcher return status",
                        true,
                    ));
                }
                items.push(MenuItem::sep("---Filter & Search---"));
                items.push(MenuItem::slider(
                    "Chapter Filter",
                    chapter_lbl.to_owned(),
                    Action::CycleMissionChapter,
                    "Filter missions by chapter (dynamically loaded from external Schema v3 names.json)",
                    true,
                ));
                let search_lbl = if self.mission_search.is_empty() {
                    "Search Missions...".into()
                } else {
                    format!("Search: \"{}\"", self.mission_search)
                };
                items.push(MenuItem::option(
                    &search_lbl,
                    Action::OpenTextPrompt(TextPromptKind::MissionSearch),
                    "Filter missions by title, chapter, description, or 32-bit hex script hash",
                    true,
                ));
                if !self.mission_search.is_empty() {
                    items.push(MenuItem::option(
                        "Clear Mission Search",
                        Action::ClearMissionSearch,
                        "Clears active mission text search filter",
                        true,
                    ));
                }
                items.push(MenuItem::sep(&format!(
                    "---Missions ({} / {})---",
                    self.filtered_mission_indices.len(),
                    self.mission_catalog.len()
                )));
                if self.mission_catalog.is_empty() {
                    items.push(MenuItem::tag(
                        "No Missions Loaded",
                        "Schema v3 names.json".into(),
                        "Place Schema v3 names.json in GotTwoApples/ and press Ctrl+F7 to populate the Mission Launcher",
                        true,
                    ));
                } else if self.filtered_mission_indices.is_empty() {
                    items.push(MenuItem::tag(
                        "No Matching Missions",
                        "Clear Filter".into(),
                        "No missions matched the current chapter or search text",
                        true,
                    ));
                } else {
                    for &orig_idx in &self.filtered_mission_indices {
                        if let Some(m) = self.mission_catalog.get(orig_idx) {
                            let desc = if m.description.is_empty() {
                                format!("Async stream & launch mission script 0x{:08X}", m.script_hash)
                            } else {
                                format!("{} [0x{:08X}]", m.description, m.script_hash)
                            };
                            items.push(MenuItem::option(
                                &format!("[{}] {}", m.chapter, m.name),
                                Action::LaunchCatalogMission(orig_idx),
                                &desc,
                                true,
                            ));
                        }
                    }
                }
            }

            SubmenuId::ChaosRandomizer => {
                const INTERVAL_LABELS: [&str; 4] = [
                    "Fast (60 ticks)",
                    "Normal (90 ticks)",
                    "Relaxed (150 ticks)",
                    "Slow (240 ticks)",
                ];
                let st = hook::wave5_status();
                items.push(MenuItem::sep("---RAM-Safe Chaos Randomizer---"));
                items.push(MenuItem::toggle(
                    "Chaos Randomizer (Master Toggle)",
                    self.chaos_master,
                    Action::ToggleChaosMaster,
                    "Master switch: ON enables Street Vehicles + NPC Weapons + Police Swaps; OFF disables all 4 chaos loops cleanly",
                    true,
                ));
                items.push(MenuItem::sep("---Vehicle Chaos (Max 6 FIFO Ring)---"));
                items.push(MenuItem::toggle(
                    "Random Street Vehicles (Cars/Boats/Planes + Paint)",
                    self.chaos_street_vehs,
                    Action::ToggleChaosStreetVehs,
                    "Spawns random cars, boats, planes & bikes with random 3-Tier body paint inside a strict <=6 FIFO ring (<14.9 GB VRAM safe)",
                    true,
                ));
                items.push(MenuItem::slider(
                    "Street Vehicle Spawn Interval",
                    INTERVAL_LABELS[self.chaos_street_interval_idx % INTERVAL_LABELS.len()].to_owned(),
                    Action::CycleChaosStreetInterval,
                    "Ticks between chaos vehicle spawns/repaints (60..240 ticks)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Spawn Chaos Street Vehicle Now",
                    Action::TriggerChaosStreetVehNow,
                    "Immediately spawns one random painted vehicle (evicting oldest non-player chaos vehicle if ring == 6)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Random Police Vehicles",
                    self.chaos_police_vehs,
                    Action::ToggleChaosPoliceVehs,
                    "Detects law-enforcement/siren vehicles and repaints/swaps them with chaos variants inside the <=6 FIFO ring",
                    true,
                ));
                items.push(MenuItem::option(
                    "Chaos-Swap Police Vehicles Now",
                    Action::TriggerChaosPoliceSwapNow,
                    "Immediately scans nearby police/siren vehicles for chaos repaint & replacement",
                    true,
                ));
                items.push(MenuItem::option(
                    "Clear Chaos Vehicles & Reset",
                    Action::ClearChaosVehiclesAndReset,
                    "Disables all chaos loops, destroys all tracked chaos vehicles, and resets NPC armed ring",
                    true,
                ));
                items.push(MenuItem::sep("---NPC & Mission Chaos---"));
                items.push(MenuItem::toggle(
                    "Random NPC & Cop Weapons",
                    self.chaos_npc_weapons,
                    Action::ToggleChaosNpcWeapons,
                    "Continuously arms nearby human NPCs & cops with random catalog weapons (animals strictly skipped)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Arm Nearby NPCs & Cops Now",
                    Action::TriggerChaosNpcWeaponsNow,
                    "Immediately assigns random weapons to up to 3 nearby unarmed human NPCs/cops",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Auto-Shuffle Next Mission on Completion",
                    self.chaos_auto_mission,
                    Action::ToggleChaosAutoMission,
                    "Watches mission completion (Active -> Idle) and asynchronously launches the next shuffled mission",
                    true,
                ));
                items.push(MenuItem::sep("---RAM-Safety Telemetry---"));
                items.push(MenuItem::tag(
                    "Chaos Vehicle Ring",
                    format!(
                        "{} / 6 Max ({} spawn / {} evict)",
                        st.chaos_veh_ring_len, st.chaos_vehs_spawned, st.chaos_vehs_evicted
                    ),
                    "Hard-capped 6-vehicle FIFO ring prevents VRAM bloat during open-world chaos sessions",
                    true,
                ));
                items.push(MenuItem::tag(
                    "NPCs Armed / Police Swapped",
                    format!(
                        "{} NPCs | {} det / {} swap",
                        st.chaos_npcs_armed, st.chaos_police_detected, st.chaos_police_swapped
                    ),
                    "Counters for chaos-armed human NPCs and detected/swapped police vehicles",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Chaos Catalog Pools",
                    format!(
                        "{} Veh | {} Wep | {} Miss",
                        self.live_vehicles.len(),
                        self.live_weapons.len(),
                        self.mission_catalog.len()
                    ),
                    "RAM vehicle/weapon pools and Schema v3 mission pool feeding the Chaos Randomizer",
                    true,
                ));
            }

            SubmenuId::WeaponAttachments => {
                let scan_lbl = if self.live_attachments.is_empty() {
                    "Scan Weapon Attachments (RAM)".into()
                } else {
                    format!("Rescan Attachments ({} Found)", self.live_attachments.len())
                };
                items.push(MenuItem::option(&scan_lbl, Action::ScanLiveAttachments, "Scans g_WeaponComponentInfoTable (3D physical parts) + CInventoryItemCatalog", true));
                if self.last_equipped_att_hash != 0 {
                    items.push(MenuItem::option(
                        &format!("Remove Last 3D Component (0x{:08X})", self.last_equipped_att_hash),
                        Action::RemoveLiveAttachment(usize::MAX),
                        "Detaches the last mounted physical 3D weapon component via wep_comp_list_remove + wep_comp_apply",
                        true,
                    ));
                }
                items.push(MenuItem::sep(&format!("---Discovered Attachments ({})---", self.live_attachments.len())));
                if self.live_attachments.is_empty() {
                    items.push(MenuItem::tag("No Attachments Scanned Yet", "Scan Above".into(), "Press Select on 'Scan Weapon Attachments' while in Story Mode", true));
                } else {
                    for (idx, att) in self.live_attachments.iter().enumerate() {
                        let tag = if att.is_physical_comp { "3D" } else { "Mod" };
                        items.push(MenuItem::option(
                            &format!("{} [{} | {}]", att.name, tag, att.slot_kind),
                            Action::EquipLiveAttachment(idx),
                            &format!("Mount 0x{:08X} ({}) on active firearm", att.item_hash32, if att.is_physical_comp { "3D physical component" } else { "catalog attachment" }),
                            true,
                        ));
                    }
                }
            }

            SubmenuId::WeatherLighting => {
                items.push(MenuItem::sep("---Direct Engine Weather---"));
                let w_cur = self.world.weather_prev.map_or_else(
                    || "--".into(),
                    |id| {
                        self.live_weathers
                            .iter()
                            .find(|w| w.id == id)
                            .map_or_else(|| format!("#{id}"), |w| w.name.clone())
                    },
                );
                let sel_name = self
                    .live_weathers
                    .iter()
                    .find(|w| w.id == self.engine_weather_id)
                    .map_or_else(|| format!("#{}", self.engine_weather_id), |w| w.name.clone());
                items.push(MenuItem::slider("Engine Weather", format!("{sel_name} ({w_cur})"), Action::AdjustEngineWeatherId, "Select any discovered Sandbox Engine weather type from g_Weather", true));
                items.push(MenuItem::toggle("Lock Engine Weather", self.engine_weather_locked, Action::ToggleEngineWeatherLock, "ON holds the current weather; OFF hands it back to the game's own cycle", true));
                items.push(MenuItem::option("Set Weather Now", Action::ApplyEngineWeatherNow, "Applies selected weather & lock via main-thread ForceWeather", true));
                items.push(MenuItem::option("Cycle Weather", Action::CycleEngineWeatherLive, "Steps to the next weather in the table (all 168, one per press)", true));
                items.push(MenuItem::slider("Weather / Wind Intensity", format!("{:.2}x", self.weather_intensity), Action::AdjustWeatherIntensity, "Native weather_set_intensity + world_set_wind_or_scale (0.00 Calm - 2.00 Hurricane)", true));
                items.push(MenuItem::toggle("Native Engine Night Vision FX", self.native_nightvision, Action::ToggleNativeNightVision, "Native Sandbox Engine engine gfx_set_nightvision_fx hardware night-vision toggle", true));
                items.push(MenuItem::toggle("Native Engine Thermal FX", self.native_thermalvision, Action::ToggleNativeThermalVision, "Native Sandbox Engine engine gfx_set_thermal_fx hardware FLIR heat-vision toggle", true));
                items.push(MenuItem::option("Launch Firework Show. (6 Bursts)", Action::LaunchFireworkShow, "Fires a celebratory 6-burst EXP_TAG_FIREWORK (21) show into the Vice sky", true));
                items.push(MenuItem::option(
                    &format!("Rescan Weathers ({} Found)", self.live_weathers.len()),
                    Action::ScanLiveWeathers,
                    "Reads all CWeatherTypeFromXmlFile names dynamically from g_Weather RAM",
                    true,
                ));
                if !self.live_weathers.is_empty() {
                    items.push(MenuItem::sep("---Sandbox Engine Weathers---"));
                    for (idx, w) in self.live_weathers.iter().enumerate() {
                        let active = self.world.weather_prev == Some(w.id);
                        let w_slug = weather_category_slug(&w.name);
                        items.push(MenuItem::tick(
                            &w.name,
                            active,
                            Action::ApplyLiveWeather(idx),
                            &format!("ForceWeather #{} ({}) on main simulation thread", w.id, w.short_name),
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Weather,
                            title: w.name.clone(),
                            subtitle: format!("Weather ID #{}  •  {}", w.id, w.short_name),
                            badge: w_slug.to_ascii_uppercase(),
                            exact_slug: slugify(&w.name),
                            hash_hex: String::new(),
                            category_slug: w_slug.into(),
                        }));
                    }
                }
            }

            SubmenuId::TimeOptions => {
                const DAY_SPEEDS: &[&str] = &["Normal (5s/min)", "Slow (15s/min)", "Real-Time (1:1)", "Fast (1s/min)", "Timelapse (150ms/min)"];
                items.push(MenuItem::sep("---World Clock---"));
                items.push(MenuItem::slider("Hour", format!("{:02}", self.time_hour), Action::AdjustTimeHour, "Sets Sandbox Engine world hour (00 - 23) via CClock::SetTime", true));
                items.push(MenuItem::slider("Minute", format!("{:02}", self.time_minute), Action::AdjustTimeMinute, "Sets Sandbox Engine world minute (00 - 59) via CClock::SetTime", true));
                items.push(MenuItem::toggle("Pause Clock", self.time_paused, Action::TogglePauseClock, "Freezes/resumes Sandbox Engine sun & world clock via CClock::ms_isPausedForced", true));
                items.push(MenuItem::toggle("Sync With System", self.time_sync_system, Action::ToggleSyncClock, "Syncs Sandbox Engine world sky & clock to your Windows local time", true));
                items.push(MenuItem::slider("Day Cycle Speed", DAY_SPEEDS[self.clock_speed_idx % DAY_SPEEDS.len()].into(), Action::CycleDayCycleSpeed, "Adjusts CClock ms-per-game-minute speed", true));
                items.push(MenuItem::option("Dawn (06:00)", Action::ApplyTimePreset(6, 0), "Set world clock to Metro sunrise", true));
                items.push(MenuItem::option("Noon (12:00)", Action::ApplyTimePreset(12, 0), "Set world clock to high noon", true));
                items.push(MenuItem::option("Vice Sunset (18:45)", Action::ApplyTimePreset(18, 45), "Set world clock to golden Metro City sunset", true));
                items.push(MenuItem::option("Midnight (00:00)", Action::ApplyTimePreset(0, 0), "Set world clock to neon midnight", true));
                let w9t = hook::wave9_status();
                items.push(MenuItem::sep("---Native Engine Time Scale (Slow-Mo / Fast-Mo)---"));
                items.push(MenuItem::slider(
                    "World Time Scale",
                    format!("{:.2}x (Live {:.2}x)", self.world_time_scale, w9t.time_scale),
                    Action::AdjustWorldTimeScale,
                    "True native SET_TIME_SCALE (0.10x Slow-Mo .. 1.00x Normal .. 2.00x Fast-Mo, works in Proxy & Standalone)",
                    true,
                ));
                items.push(MenuItem::option("0.25x Bullet Time", Action::ApplyWorldTimeScalePreset(25), "Quarter-speed Bullet Time via native SET_TIME_SCALE", true));
                items.push(MenuItem::option("0.50x Cinematic Slow-Mo", Action::ApplyWorldTimeScalePreset(50), "Half-speed slow motion", true));
                items.push(MenuItem::option("1.00x Normal Speed (Reset)", Action::ApplyWorldTimeScalePreset(100), "Restores 1.00x normal time scale", true));
                items.push(MenuItem::option("1.50x Fast-Mo", Action::ApplyWorldTimeScalePreset(150), "1.50x sped-up world time via time_scale_max_mode", true));
                items.push(MenuItem::option("2.00x Turbo Speed", Action::ApplyWorldTimeScalePreset(200), "2.00x maximum Fast-Mo world time", true));
                items.push(MenuItem::sep("---Clock HUD---"));
                items.push(MenuItem::toggle("Display Clock", self.cfg.display_clock, Action::ToggleDisplayClock, "Digital clock in top-right", true));
                items.push(MenuItem::toggle("24-Hour Format", self.cfg.clock_24h, Action::ToggleClock24h, "Switch between 24h and AM/PM clock display", true));
            }

            SubmenuId::ObjectSpooner => {
                let hud = hook::spooner_hud_snapshot();
                let att = hook::spooner_attach_offset();
                let att_rot = hook::spooner_attach_rot();
                let att_tgt = hook::spooner_attach_target() as usize;
                items.push(MenuItem::toggle("Spooner Mode", self.spooner_mode, Action::ToggleSpoonerMode, "Prop builder HUD + IJKL/UO/NM/Del movement controls when menu closed", true));
                items.push(MenuItem::toggle("Spooner Free-Cam Fly", self.freecam_enabled, Action::ToggleFreeCam, "Fly freely around Metro while placing & editing Spooner builds", true));
                items.push(MenuItem::submenu(
                    &format!("Entity Database ({} Tracked)", hud.total_count),
                    SubmenuId::SpoonerDatabase,
                    "Manage every spawned/grabbed Prop, Vehicle & Ped: Teleport, Bring, AI Task & Edit",
                    true,
                ));
                items.push(MenuItem::submenu("Saved Spooner Scenes", SubmenuId::SpoonerScenes, "Save & load full Object Spooner maps from GotTwoApples/Spooner/*.json", true));
                items.push(MenuItem::submenu(
                    &format!("Stunt Maps & Builds ({})", self.spooner_maps.len()),
                    SubmenuId::SpoonerMaps,
                    "Save, load & delete complete Stunt Maps (transforms, freeze/alpha/collision & attachments) in GotTwoApples/Maps/*.json",
                    true,
                ));
                items.push(MenuItem::submenu("Spooner Settings", SubmenuId::SpoonerSettings, "Configure dynamic physics, invincibility & HUD readout", true));
                let scan_p_lbl = if self.live_props.is_empty() {
                    "Scan Sandbox Engine Prop Table".into()
                } else {
                    format!("Rescan Props ({} Found)", self.live_props.len())
                };
                items.push(MenuItem::option(&scan_p_lbl, Action::ScanLiveProps, "Walks g_ModelInfoHashTable for real MI_TYPE_BASE Sandbox Engine props", true));
                let psearch_lbl = if self.prop_search.is_empty() {
                    "Search Props...".into()
                } else {
                    format!("Search: \"{}\"", self.prop_search)
                };
                items.push(MenuItem::option(&psearch_lbl, Action::OpenTextPrompt(TextPromptKind::PropSearch), "Type to filter all discovered Sandbox Engine props by name or hash", true));
                if !self.prop_search.is_empty() {
                    items.push(MenuItem::option("Clear Prop Search", Action::ClearPropSearch, "Show full uncapped prop catalog", true));
                }
                items.push(MenuItem::option("Input Prop Hash64...", Action::OpenTextPrompt(TextPromptKind::SpoonerPropHash64), "Type any 64-bit prop model hash to auto-stream & spawn ahead", true));
                items.push(MenuItem::option("Grab Aimed Entity (Crosshair Ray)", Action::SpoonerGrabAimed, "Picks the exact Prop, Vehicle or Ped under your 3D camera crosshair", true));
                items.push(MenuItem::option("Grab Nearest World Prop", Action::SpoonerGrabNearest, "Selects the closest CObject* in front of you from g_ObjectPool", true));
                items.push(MenuItem::option("Add Current/Last Vehicle to Spooner", Action::SpoonerTrackLastVehicle, "Adds your vehicle to Spooner so you can move, pitch, roll, freeze & save it", true));
                items.push(MenuItem::sep("---Selected Entity Controls (3D)---"));
                let sel_lbl = if hud.total_count == 0 {
                    "None (0)".into()
                } else {
                    format!("#{} / {}", hud.selected_idx + 1, hud.total_count)
                };
                items.push(MenuItem::slider("Selected Entity", sel_lbl, Action::SpoonerSelectProp, "Cycle between your spawned / grabbed entities (Left / Right)", true));
                items.push(MenuItem::slider("Move X (East/West)", format!("{:.1}", hud.selected_pos[0]), Action::SpoonerNudgeX, "Nudge selected entity along X axis (+/- 0.5m)", true));
                items.push(MenuItem::slider("Move Y (North/South)", format!("{:.1}", hud.selected_pos[1]), Action::SpoonerNudgeY, "Nudge selected entity along Y axis (+/- 0.5m)", true));
                items.push(MenuItem::slider("Move Z (Height)", format!("{:.1}", hud.selected_pos[2]), Action::SpoonerNudgeZ, "Raise or lower selected entity (+/- 0.5m)", true));
                items.push(MenuItem::slider("Rotate Yaw", "< +/- 15 deg >".into(), Action::SpoonerRotateYaw, "Rotate selected entity around Z axis (Yaw)", true));
                items.push(MenuItem::slider("Rotate Pitch", "< +/- 15 deg >".into(), Action::SpoonerRotatePitch, "Tilt selected entity nose up/down (Pitch)", true));
                items.push(MenuItem::slider("Rotate Roll", "< +/- 15 deg >".into(), Action::SpoonerRotateRoll, "Bank selected entity left/right (Roll)", true));
                items.push(MenuItem::option("Clone Selected Entity", Action::SpoonerCloneSelected, "Spawns an instant copy of the currently selected entity", true));
                let bone_idx = usize::from(hook::spooner_attach_bone()) % SPOONER_ATTACH_BONES.len();
                let portals_cnt = hook::portals_active_count();
                items.push(MenuItem::slider("Attach Target (Menya-Car)", SPOONER_ATTACH_TARGETS[att_tgt % SPOONER_ATTACH_TARGETS.len()].into(), Action::SpoonerCycleAttachTarget, "Attach selected Prop/Veh/Ped to Player, Current Vehicle, or Prev Entity", true));
                items.push(MenuItem::slider("Attach Bone Preset", SPOONER_ATTACH_BONES[bone_idx].into(), Action::SpoonerCycleAttachBone, "Snap attachment anchor to Ped Head/Hands/Spine or Veh Roof/Hood/Bumper/Trunk", true));
                items.push(MenuItem::toggle("Attach Lock Active", hud.attached, Action::SpoonerToggleAttach, "Locks selected entity to chosen Attach Target with 6-DOF offsets below", true));
                items.push(MenuItem::option("Native Engine Attach -> Player", Action::SpoonerNativeAttachPlayer, "Hard-attaches selected entity onto player ped via verified ATTACH_ENTITY_TO_ENTITY (zero jitter)", true));
                items.push(MenuItem::option("Native Engine Attach -> Vehicle", Action::SpoonerNativeAttachVehicle, "Hard-attaches selected entity onto active vehicle via verified ATTACH_ENTITY_TO_ENTITY (zero jitter)", true));
                items.push(MenuItem::option("Quick Preset: Ramp Bumper (Vehicle)", Action::SpoonerQuickAttachPreset(0), "Snaps selected prop as an angled front-bumper stunt ramp on your active vehicle", true));
                items.push(MenuItem::option("Quick Preset: Roof Mount (Vehicle)", Action::SpoonerQuickAttachPreset(1), "Mounts selected prop centered cleanly on your active vehicle's roof", true));
                items.push(MenuItem::option("Quick Preset: Player Hat / Head", Action::SpoonerQuickAttachPreset(2), "Attaches selected prop cleanly above the local player's head", true));
                items.push(MenuItem::option("Quick Preset: Player Carry Ahead", Action::SpoonerQuickAttachPreset(3), "Attaches selected prop in front of the player at chest height", true));
                items.push(MenuItem::option("Native Engine Detach Selected", Action::SpoonerNativeDetach, "Detaches selected entity cleanly via verified DETACH_ENTITY & restores dynamic physics", true));
                items.push(MenuItem::option("Detach All Attached Entities", Action::SpoonerDetachAll, "Detaches EVERY attached Spooner entity cleanly & disables attach lock", true));
                items.push(MenuItem::slider("Attach Offset X (Side)", format!("{:+.1} m", att[0]), Action::SpoonerAdjustAttachX, "Adjust lateral attachment offset (+/- 0.2m)", true));
                items.push(MenuItem::slider("Attach Offset Y (Ahead)", format!("{:+.1} m", att[1]), Action::SpoonerAdjustAttachY, "Adjust forward attachment offset (+/- 0.2m)", true));
                items.push(MenuItem::slider("Attach Offset Z (Height)", format!("{:+.1} m", att[2]), Action::SpoonerAdjustAttachZ, "Adjust vertical attachment offset (+/- 0.2m)", true));
                items.push(MenuItem::slider("Attach Pitch", format!("{:+.0} deg", att_rot[0]), Action::SpoonerAdjustAttachPitch, "Adjust 6-DOF attachment local Pitch (+/- 15 deg)", true));
                items.push(MenuItem::slider("Attach Roll", format!("{:+.0} deg", att_rot[1]), Action::SpoonerAdjustAttachRoll, "Adjust 6-DOF attachment local Roll (+/- 15 deg)", true));
                items.push(MenuItem::slider("Attach Yaw", format!("{:+.0} deg", att_rot[2]), Action::SpoonerAdjustAttachYaw, "Adjust 6-DOF attachment local Yaw (+/- 15 deg)", true));
                items.push(MenuItem::option("Reset Attach Transform", Action::SpoonerResetAttachTransform, "Resets 6-DOF attachment offsets & angles back to default", true));
                items.push(MenuItem::slider("Selected Opacity (Alpha)", format!("{}", self.spooner_sel_alpha), Action::SpoonerAdjustSelectedAlpha, "Per-entity SetEntityAlpha transparency (0 Invisible - 255 Solid), saved in JSON", true));
                items.push(MenuItem::slider("Selected Entity Scale", format!("{:.2}x", self.spooner_sel_scale), Action::SpoonerAdjustSelectedScale, "Per-entity 3D basis scale (0.35x - 3.00x), persisted in Spooner JSON", true));
                items.push(MenuItem::toggle("Selected Entity Collision", self.spooner_sel_collision, Action::SpoonerToggleSelectedCollision, "Toggles physics collision / freeze state on selected Spooner entity", true));
                items.push(MenuItem::slider("Ped Task Sequence Runner", SPOONER_TASK_SEQS[self.spooner_task_seq_idx % SPOONER_TASK_SEQS.len()].into(), Action::SpoonerCycleTaskSeq, "Runs continuous multi-step AI task loops on selected Spooner Ped", true));
                items.push(MenuItem::sep(&format!("---Teleporter Portal Pair ({portals_cnt}/2)---")));
                items.push(MenuItem::option("Drop Portal A Here", Action::SpoonerDropPortal(0), "Drops Portal A at your current XYZ (walk onto A to warp to B)", true));
                items.push(MenuItem::option("Drop Portal B Here", Action::SpoonerDropPortal(1), "Drops Portal B at your current XYZ (activates live 2-way warp portal)", true));
                items.push(MenuItem::option("Clear Teleporter Portals", Action::SpoonerDropPortal(2), "Clears both Portal A & Portal B cleanly", true));
                items.push(MenuItem::sep("---Entity State & Cleanup---"));
                items.push(MenuItem::toggle("Freeze Selected Entity", hud.frozen, Action::SpoonerToggleFreeze, "Toggle physics freeze on selected entity (phys_freeze/unfreeze)", true));
                items.push(MenuItem::toggle("Invincible Selected Entity", hud.invincible, Action::SpoonerToggleGod, "Toggle native damage-proof flag on selected entity", true));
                items.push(MenuItem::option("Delete Selected Entity", Action::SpoonerDeleteSelected, "Safely deletes selected entity via engine DestroyEntity queue", true));
                items.push(MenuItem::option("Clear All Spawned Entities", Action::SpoonerClearAll, "Deletes all entities tracked by Object Spooner", true));
                if !self.live_props.is_empty() {
                    let needle = self.prop_search.to_ascii_lowercase();
                    items.push(MenuItem::sep(&format!("---All Sandbox Engine Props ({})---", self.live_props.len())));
                    for (idx, p) in self.live_props.iter().enumerate() {
                        if !needle.is_empty()
                            && !p.name.to_ascii_lowercase().contains(&needle)
                            && !format!("{:016x}", p.hash64).contains(&needle)
                        {
                            continue;
                        }
                        items.push(MenuItem::option(
                            &p.name,
                            Action::SpoonerSpawnLiveProp(idx),
                            &format!("Auto-streams & spawns prop 0x{:016X} ahead (or at crosshair in Spooner Mode)", p.hash64),
                            true,
                        ).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Prop,
                            title: p.name.clone(),
                            subtitle: format!("World Prop  •  0x{:08X}", (p.hash64 >> 32) as u32),
                            badge: "PROP".into(),
                            exact_slug: slugify(&p.name),
                            hash_hex: format!("{:016x}", p.hash64),
                            category_slug: "world_prop".into(),
                        }));
                    }
                } else {
                    items.push(MenuItem::sep("---Quick Spawn Props (Launch Game to Scan All)---"));
                    for (idx, prop) in SPOONER_PROPS.iter().enumerate() {
                        items.push(MenuItem::option(prop, Action::SpoonerSpawn(idx), "Spawns prop from scanned Sandbox Engine prop table", true).with_preview_spec(PreviewSpec {
                            kind: PreviewKind::Prop,
                            title: (*prop).to_owned(),
                            subtitle: "Object Spooner Prop".into(),
                            badge: "PROP".into(),
                            exact_slug: slugify(prop),
                            hash_hex: String::new(),
                            category_slug: "world_prop".into(),
                        }));
                    }
                }
            }

            SubmenuId::SpoonerDatabase => {
                let hud = hook::spooner_hud_snapshot();
                let entries = hook::spooner_database_snapshot();
                items.push(MenuItem::sep("---Selected Entity Quick Actions---"));
                let sel_tag = if entries.is_empty() {
                    "None".into()
                } else {
                    format!("#{} / {} (0x{:X})", hud.selected_idx + 1, entries.len(), hud.selected_ptr)
                };
                items.push(MenuItem::tag("Active Selection", sel_tag, "Currently targeted entity in Object Spooner Database", true));
                items.push(MenuItem::option("Teleport To Selected Entity", Action::SpoonerTeleportToSelected, "Warps player cleanly beside the selected Spooner entity", true));
                items.push(MenuItem::option("Bring Selected Entity Here", Action::SpoonerBringSelected, "Warps selected Spooner entity 3.5m in front of player", true));
                items.push(MenuItem::option("Task Ped: Make Armed Defender", Action::SpoonerTaskSelectedPed(1), "Converts selected Spooner Ped into an Armed Defending Bodyguard", true));
                items.push(MenuItem::option("Task Ped: Make Armed Attacker", Action::SpoonerTaskSelectedPed(2), "Converts selected Spooner Ped into an Armed Hostile Attacker", true));
                items.push(MenuItem::option("Task Ped: Hands Up (Surrender)", Action::SpoonerTaskSelectedPed(3), "Issues TASK_HANDS_UP on selected Spooner Ped", true));
                items.push(MenuItem::option("Task Ped: Use Nearest Scenario", Action::SpoonerTaskSelectedPed(5), "Issues TASK_USE_NEAREST_SCENARIO_TO_POS on selected Spooner Ped", true));
                items.push(MenuItem::option("Task Ped: Drive Car (Wander)", Action::SpoonerTaskSelectedPed(6), "Warps selected Ped into car & cruises Metro via TASK_VEHICLE_DRIVE_WANDER", true));
                items.push(MenuItem::option("Task Ped: Chase Me In Vehicle", Action::SpoonerTaskSelectedPed(7), "Warps selected Ped into car & pursues you via TASK_VEHICLE_CHASE", true));
                items.push(MenuItem::option("Task Ped: Clear All Tasks", Action::SpoonerTaskSelectedPed(4), "Calls CLEAR_PED_TASKS on selected Spooner Ped", true));
                items.push(MenuItem::sep(&format!("---Tracked Entities ({})---", entries.len())));
                if entries.is_empty() {
                    items.push(MenuItem::tag("Database Empty", "0 Entities".into(), "Spawn a prop, grab an aimed entity, or spawn a squad ped to populate", true));
                } else {
                    for (idx, kind, ptr, hash64, frozen, god, attached) in entries {
                        let k_lbl = match kind {
                            1 => "VEH",
                            2 => "PED",
                            _ => "PROP",
                        };
                        let flags = format!(
                            "{}{}{}",
                            if frozen { "F" } else { "-" },
                            if god { "G" } else { "-" },
                            if attached { "A" } else { "-" }
                        );
                        items.push(MenuItem::tick(
                            &format!("#{} [{}] 0x{:08X} ({})", idx + 1, k_lbl, (hash64 >> 32) as u32, flags),
                            idx == hud.selected_idx,
                            Action::SpoonerSelectIndex(idx),
                            &format!("Select {} ptr=0x{:X} hash=0x{:016X} (F=Frozen G=God A=Attached)", k_lbl, ptr, hash64),
                            true,
                        ));
                    }
                }
            }

            SubmenuId::SpoonerSettings => {
                items.push(MenuItem::toggle("Spawn Dynamic Props", self.spooner_dynamic, Action::ToggleSpoonerDynamic, "Enable physics on newly spawned objects", true));
                items.push(MenuItem::toggle("Spawn Invincible Entities", self.spooner_invincible, Action::ToggleSpoonerInvincible, "Newly placed props/vehicles are indestructible", true));
                items.push(MenuItem::toggle("Show Bounding Box", self.spooner_box, Action::ToggleSpoonerBox, "Draw wireframe gizmo around selected entity", true));
            }

            SubmenuId::SpoonerScenes => {
                items.push(MenuItem::option("Save Current Spooner Scene...", Action::OpenTextPrompt(TextPromptKind::SaveSpoonerScene), "Saves all tracked props/vehicles/peds to GotTwoApples/Spooner/<name>.json", true));
                items.push(MenuItem::sep(&format!("---Saved Scenes ({})---", self.spooner_scenes.len())));
                if self.spooner_scenes.is_empty() {
                    items.push(MenuItem::tag("No Saved Scenes Yet", "Empty".into(), "Spawn or grab props then choose 'Save Current Spooner Scene...' above", true));
                } else {
                    for (idx, name) in self.spooner_scenes.iter().enumerate() {
                        items.push(MenuItem::option(
                            name,
                            Action::LoadSpoonerScene(idx),
                            "Streams & rebuilds every entity in this saved Spooner map",
                            true,
                        ));
                    }
                }
            }

            SubmenuId::SpoonerMaps => {
                items.push(MenuItem::option(
                    "Save Current Stunt Map... (Maps/*.json)",
                    Action::OpenTextPrompt(TextPromptKind::SaveSpoonerMapName),
                    "Saves all tracked Spooner props/vehicles/peds with 6-DOF transforms, freeze/collision/alpha & attachments into GotTwoApples/Maps/<name>.json",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Delete Mode (Select To Remove)",
                    self.spooner_map_delete_mode,
                    Action::ToggleSpoonerMapDeleteMode,
                    "When ON, pressing Enter on a saved map below permanently deletes its .json from GotTwoApples/Maps/",
                    true,
                ));
                items.push(MenuItem::sep(&format!(
                    "---Saved Stunt Maps ({})---",
                    self.spooner_maps.len()
                )));
                if self.spooner_maps.is_empty() {
                    items.push(MenuItem::tag(
                        "No Saved Maps Yet",
                        "Empty".into(),
                        "Spawn props/ramps then select 'Save Current Stunt Map...' above",
                        true,
                    ));
                } else {
                    for (idx, name) in self.spooner_maps.iter().enumerate() {
                        let (lbl, act, desc) = if self.spooner_map_delete_mode {
                            (
                                format!("[DELETE] {name}"),
                                Action::DeleteSpoonerMap(idx),
                                "Permanently deletes this saved map .json from GotTwoApples/Maps/",
                            )
                        } else {
                            (
                                name.clone(),
                                Action::LoadSpoonerMap(idx),
                                "Restores all props, vehicles, peds, transforms, freeze/alpha/collision & attachments",
                            )
                        };
                        items.push(MenuItem::option(&lbl, act, desc, true));
                    }
                }
            }

            SubmenuId::Rainbomizer => {
                let w10 = hook::wave10_status();
                items.push(MenuItem::sep("---TRUE Rainbomizer (Zero-RAM, Mission-Safe)---"));
                items.push(MenuItem::tag(
                    "Traffic Hooks / Loaded Pool / Swaps",
                    format!(
                        "{}/4 | {} Models | {} Swaps",
                        w10.rainbo_veh_hooks, w10.rainbo_veh_pool_len, w10.rainbo_traffic_swaps
                    ),
                    "Ambient CVehiclePopulation 5B rel32 callsite hooks (automatically skips Mission=7 & Cheat=9 vehicles)",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Ped Hooks / Loaded Pool / Swaps",
                    format!(
                        "{}/4 | {} Models | {} Swaps",
                        w10.rainbo_ped_hooks, w10.rainbo_ped_pool_len, w10.rainbo_ped_swaps
                    ),
                    "Ambient CPedPopulation + Traffic Driver hooks (loaded-only models, zero streaming stalls)",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Wild Pre-Streamer / In-Place Swaps",
                    format!(
                        "V:{}/2 P:{}/2 | {} In-Place",
                        w10.rainbo_wild_veh_pins, w10.rainbo_wild_ped_pins, w10.rainbo_inplace_swaps
                    ),
                    "RAM-safe rotating wild model pre-streamer (<= 2 pinned models per kind) + 1-for-1 in-place street replacements",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Ambient Traffic Vehicle Rainbomizer",
                    self.rainbo_traffic_on,
                    Action::ToggleRainboTraffic,
                    "Randomizes naturally spawning ambient road & parked vehicles in-place using loaded models (0 extra RAM, 100% mission-safe)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Traffic Chaos: Include Boats & Aircraft",
                    self.rainbo_traffic_all,
                    Action::ToggleRainboTrafficAll,
                    "OFF (default): road-safe vehicles only so streets never deadlock. ON: allows loaded boats, choppers & planes too",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Ambient Ped & Driver Rainbomizer",
                    self.rainbo_peds_on,
                    Action::ToggleRainboPeds,
                    "Randomizes street pedestrians, scenario NPCs & traffic drivers using loaded ped models (excludes protagonists)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Street Peds: Include Animals",
                    self.rainbo_peds_animals,
                    Action::ToggleRainboPedsAnimals,
                    "Allows loaded wildlife/animals on sidewalks while keeping vehicle drivers strictly human-only",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Randomize Ambient Traffic Colors",
                    self.rainbo_traffic_colors,
                    Action::ToggleRainboTrafficColors,
                    "Splashes vivid random HSV paint colors onto newly-seen ambient street vehicles",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "In-Place World Swap (Continuous)",
                    self.rainbo_in_place_on,
                    Action::ToggleRainboInPlace,
                    "Continuously replaces already-spawned nearby street cars & NPCs 1-for-1 in-place (never deletes your vehicle or bodyguards)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Randomize Current Street Now",
                    Action::RainboSwapStreetNow,
                    "Immediately replaces nearby already-spawned street cars & pedestrians 1-for-1 in-place right in front of you",
                    true,
                ));
                items.push(MenuItem::option(
                    "Disable All & Restore Original Callsites",
                    Action::StopAllRainbomizer,
                    "Disables all Rainbomizer toggles, releases wild pre-streamer pins & restores exact original 5-byte engine instructions",
                    true,
                ));
            }

            SubmenuId::CoopOnline => {
                let st = crate::coop::status();
                let on_server = st.mode == crate::coop::COOP_MODE_CLIENT && !st.server_name.is_empty();
                // Players on the server, cars your game simulates for everyone, and the round trip.
                let mut live = format!("{}/{} players | {} car(s) yours", st.server_players, st.server_max_players, st.cars_controlled);
                if let Some(p) = st.ping_ms {
                    live.push_str(&format!(" | ping {p} ms"));
                }
                let status = match st.mode {
                    crate::coop::COOP_MODE_OFF => "Not connected".to_owned(),
                    _ if !st.joined => format!("Joining {}...", st.remote_addr),
                    _ if st.host_silent_secs >= 3 => format!("No reply for {}s", st.host_silent_secs),
                    crate::coop::COOP_MODE_HOST => format!("Hosting: {live}"),
                    _ => format!("{}: {live}", st.server_name),
                };
                items.push(MenuItem::sep("---Online---"));
                items.push(MenuItem::tag(
                    "Status",
                    status,
                    &if st.mode == crate::coop::COOP_MODE_OFF {
                        "Not on a server".to_owned()
                    } else {
                        crate::coop::status_line(&st)
                    },
                    true,
                ));
                if st.mode != crate::coop::COOP_MODE_OFF {
                    items.push(MenuItem::option(
                        if on_server { "Leave Server" } else if st.mode == crate::coop::COOP_MODE_HOST { "Stop Hosting" } else { "Leave" },
                        Action::CoopLeaveLobby,
                        "Disconnects and removes the other players from your game",
                        true,
                    ));
                }
                items.push(MenuItem::option(
                    &format!("Your Name: {}", self.cfg.coop_player_name.trim()),
                    Action::OpenTextPrompt(TextPromptKind::CoopPlayerName),
                    "The name other players see above you (12 letters)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Cloudflare Tunnel (Hide IP)",
                    self.cfg.coop_use_tunnel,
                    Action::CoopToggleTunnel,
                    "Host through bundled cloudflared so your public IP is never revealed and no port forwarding is needed",
                    true,
                ));
                let share_addr = if !st.tunnel_url.is_empty() {
                    st.tunnel_url.clone()
                } else if st.mode == crate::coop::COOP_MODE_HOST {
                    st.bind_display.clone()
                } else {
                    String::new()
                };
                if !share_addr.is_empty() {
                    let hint = if !st.host_hint.is_empty() {
                        st.host_hint.clone()
                    } else if !st.tunnel_url.is_empty() {
                        "Friends paste this link with Ctrl+V in Join Server (your public IP stays hidden)".to_owned()
                    } else {
                        "Friends join this address with Join a Friend's Game".to_owned()
                    };
                    items.push(MenuItem::tag("Your Address", share_addr.clone(), &hint, true));
                    if !share_addr.starts_with("Starting ") && !share_addr.contains("missing") && !share_addr.contains("failed") {
                        items.push(MenuItem::option(
                            "Copy Address to Clipboard",
                            Action::CoopCopyAddress,
                            "Copies your join address to the Windows clipboard so you can paste it to friends",
                            true,
                        ));
                    }
                }
                items.push(MenuItem::sep("---Dedicated Server---"));
                items.push(MenuItem::option(
                    "Join Server...",
                    Action::OpenTextPrompt(TextPromptKind::CoopJoinServer),
                    "Paste a https://...trycloudflare.com link (Ctrl+V) or type ip:port",
                    true,
                ));
                if !self.cfg.coop_last_server.trim().is_empty() {
                    items.push(MenuItem::option(
                        &format!("Rejoin {}", self.cfg.coop_last_server.trim()),
                        Action::CoopJoinSavedServer,
                        "Joins the last server you used",
                        true,
                    ));
                }
                items.push(MenuItem::option(
                    "Start Server On This PC",
                    Action::CoopStartLocalServer,
                    &if self.cfg.coop_use_tunnel {
                        "Runs gottwoapples-server.exe (minimised) with a Cloudflare Tunnel (public IP hidden) and joins it".to_owned()
                    } else {
                        format!(
                            "Runs gottwoapples-server.exe (minimised) and joins it. Friends join your address on port {}",
                            self.cfg.coop_port
                        )
                    },
                    true,
                ));
                items.push(MenuItem::sep("---Without a Server---"));
                items.push(MenuItem::option(
                    &if self.cfg.coop_use_tunnel {
                        "Host in Your Game (Cloudflare Tunnel)".to_owned()
                    } else {
                        format!("Host in Your Game (port {})", self.cfg.coop_port)
                    },
                    Action::CoopHostLobby,
                    if self.cfg.coop_use_tunnel {
                        "Runs a server inside your game behind a Cloudflare Tunnel (hides your public IP, no port forwarding)"
                    } else {
                        "Runs a server inside your game and joins it. Friends join your address on this port (same GotTwoApples build)"
                    },
                    true,
                ));
                items.push(MenuItem::option(
                    &format!("Join a Friend's Game ({})...", self.cfg.coop_last_peer),
                    Action::OpenTextPrompt(TextPromptKind::CoopJoinAddr),
                    "Paste a Cloudflare Tunnel link (Ctrl+V) or type your friend's address",
                    true,
                ));
                items.push(MenuItem::sep("---Players & World---"));
                items.push(MenuItem::toggle(
                    "Empty World (No Traffic / NPCs)",
                    st.empty_world,
                    Action::CoopToggleEmptyWorld,
                    "Zeroes ambient traffic & pedestrian density so only Co-Op players roam the clean empty city",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Sync Time & Weather from Host",
                    st.sync_world,
                    Action::CoopToggleSyncWorld,
                    "Automatically keeps client world clock & weather locked to the Host's environment",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Show 3D Peer Nametags",
                    st.show_nametags,
                    Action::CoopToggleNametags,
                    "Draws floating world-to-screen name & distance badges above every connected peer",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Show Player Map Blips",
                    st.player_blips,
                    Action::CoopTogglePlayerBlips,
                    "Shows a named blip on the map and minimap following each connected co-op player",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Sync Car Radio",
                    st.sync_radio,
                    Action::CoopToggleSyncRadio,
                    "Syncs car radio station, on/off state, and song playback position with the car's driver",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Server Info HUD",
                    self.coop_server_hud,
                    Action::CoopToggleServerHud,
                    "Shows a subtle top-left corner badge with server name, players, ping, and traffic role while connected",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Share Traffic",
                    st.share_traffic,
                    Action::CoopToggleShareTraffic,
                    "Players near each other see the same cars and people: the first one in an area owns its traffic, the others show copies of it",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Traffic",
                    crate::coop::traffic_line(&st),
                    "Whose traffic you see: your own, yours shared with players near you, or another player's (copies shown here)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Traffic Debug Overlay",
                    self.coop_traffic_debug,
                    Action::CoopToggleTrafficDebug,
                    "Shows live traffic role, owner/follower/server counts, effective caps, spawn queue, pop-in counters, and bandwidth (~4x/s)",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Traffic Missing Markers",
                    self.coop_traffic_debug_markers,
                    Action::CoopToggleTrafficDebugMarkers,
                    "Draws compact 3D markers for listed-but-not-spawned shared traffic cars while following",
                    true,
                ));
                items.push(MenuItem::option(
                    "Teleport to Peer",
                    Action::CoopTeleportToPeer,
                    "Safely teleports directly beside your first connected Co-Op peer",
                    true,
                ));
                items.push(MenuItem::toggle(
                    "Loopback Test Peer",
                    st.loopback_active,
                    Action::CoopToggleLoopbackPeer,
                    "A test player joins the server you are on and circles you at 20 Hz, driving a car like yours if you sit in one (hosts in your game first if you are on no server)",
                    true,
                ));
            }

            SubmenuId::MiscOptions => {
                items.push(MenuItem::sep("---Clear Area---"));
                items.push(MenuItem::option("Clear Nearby Vehicles (80m)", Action::ClearNearbyVehicles, "Removes traffic around you; keeps your car", true));
                items.push(MenuItem::option("Clear Nearby Peds (80m)", Action::ClearNearbyPeds, "Removes people around you; keeps bodyguards", true));
                items.push(MenuItem::option("Clear Nearby Props (50m)", Action::ClearNearbyProps, "Removes loose props around you", true));
                items.push(MenuItem::option("Clear Everything Nearby", Action::ClearAreaAll, "Vehicles, peds and props", true));
                items.push(MenuItem::sep("---Population---"));
                items.push(MenuItem::slider("Ped Density", format!("{:.2}x", self.ped_density), Action::AdjustPedDensity, "0.00x empty to 3.00x packed", true));
                items.push(MenuItem::slider("Traffic Density", format!("{:.2}x", self.veh_density), Action::AdjustVehDensity, "0.00x empty to 3.00x rush hour", true));
                items.push(MenuItem::toggle("No Pedestrians", self.disable_all_npcs, Action::ToggleDisableAllNpcs, "Empties the streets of people", true));
                items.push(MenuItem::toggle("No Traffic", self.disable_all_traffic, Action::ToggleDisableAllTraffic, "Empties the roads", true));
                items.push(MenuItem::sep("---Freeze---"));
                items.push(MenuItem::option("Freeze Nearby Vehicles", Action::FreezeNearbyVehicles(true), "Within 60m; not your car", true));
                items.push(MenuItem::option("Unfreeze Nearby Vehicles", Action::FreezeNearbyVehicles(false), "Within 60m", true));
                items.push(MenuItem::option("Freeze Nearby Peds", Action::FreezeNearbyPeds(true), "Within 60m; not bodyguards", true));
                items.push(MenuItem::option("Unfreeze Nearby Peds", Action::FreezeNearbyPeds(false), "Within 60m", true));
                items.push(MenuItem::sep("---Gravity---"));
                items.push(MenuItem::slider("World Gravity", format!("{:.2}x", self.world_gravity), Action::AdjustWorldGravity, "0.05x to 2.50x", true));
                items.push(MenuItem::toggle("Moon Gravity (0.25x)", self.moon_gravity, Action::ToggleMoonGravity, "Low gravity for everything", true));
                items.push(MenuItem::option("Reset Gravity", Action::ResetWorldGravity, "Back to 1.00x", true));
            }

            SubmenuId::FunChaos => {
                items.push(MenuItem::submenu("Rainbomizer", SubmenuId::Rainbomizer, "Randomise the traffic and people that spawn", true));
                items.push(MenuItem::submenu("Zombie Apocalypse", SubmenuId::ZombieApocalypse, "Turns nearby people into zombies", true));
                items.push(MenuItem::submenu("Chaos Randomizer", SubmenuId::ChaosRandomizer, "Random cars, paint, weapons and police", true));
                items.push(MenuItem::sep("---Superpower Chaos Modes---"));
                items.push(
                    MenuItem::toggle(
                        "Red Hulk",
                        self.red_hulk_mode,
                        Action::ToggleRedHulk,
                        "Story Character (M) #4C60 + 1.5x Super Run & 1.75x Super Jump + lighter explosive melee + Punch knockback (crouch disabled; resets on OFF)",
                        true,
                    )
                    .with_label_colour(Rgba::new(235, 55, 55, 255)),
                );
                items.push(MenuItem::toggle(
                    "Punch (Heavy Knockback)",
                    self.super_punch_mode || self.red_hulk_mode,
                    Action::ToggleSuperPunch,
                    "Melee punches send vehicles and peds flying (auto-enabled while Red Hulk is ON)",
                    true,
                ));
                items.push(MenuItem::sep("---Superpowers---"));
                items.push(MenuItem::option("Orbital Strike At Crosshair", Action::OrbitalStrikeAtCrosshair, "Drops a 5-stage sky-to-ground orbital beam directly on your crosshair target", true));
                items.push(MenuItem::toggle("Breathe Fire (Hold F / RB)", self.player_breathe_fire, Action::ToggleBreatheFire, "Classic GotTwoApples dragon breath: hold F or Gamepad RB on foot to breathe flame streams", true));
                items.push(MenuItem::toggle("Ghost Rider Mode", self.player_ghost_rider, Action::ToggleGhostRider, "Flaming player aura & blazing rear wheel trail when driving", true));
                items.push(MenuItem::toggle("Player Forcefield Aura", self.player_forcefield, Action::TogglePlayerForcefield, "Continuously repels nearby NPCs & vehicles radially outward", true));
                items.push(MenuItem::toggle("PTFX Hand Flame Trails", self.player_hand_flame_ptfx, Action::ToggleHandFlamePtfx, "Twin flame particle trails streaming from both hands", true));
                items.push(MenuItem::slider("Player Opacity (Alpha)", format!("{}", self.player_alpha), Action::AdjustPlayerAlpha, "SetEntityAlpha transparency (0 Invisible - 255 Solid)", true));
                items.push(MenuItem::option("Ignite Self (Flame Burst)", Action::IgniteSelfOrNearby(false), "Spawns a flame burst on local player (God Mode recommended)", true));
                items.push(MenuItem::option("Ignite Nearby Enemies", Action::IgniteSelfOrNearby(true), "Ignites up to 8 nearby hostile NPCs within 32m", true));
                items.push(MenuItem::toggle("Parachute Glide Mode", self.player_parachute_glide, Action::ToggleParachuteGlide, "Smooth controlled aerodynamic glide whenever airborne above 20m", true));
                items.push(MenuItem::toggle("Scuba / Deep Dive Mode", self.player_scuba_dive, Action::ToggleScubaDive, "Unlimited underwater breath + W underwater jet propulsion", true));
                items.push(MenuItem::sep("---Explosions & Launching---"));
                items.push(MenuItem::option("Explode Nearby Vehicles", Action::ExplodeNearbyVehicles, "Within 65m; not your car", true));
                items.push(MenuItem::option("Launch Nearby Vehicles", Action::LaunchNearbyVehicles, "Within range; not your car", true));
                items.push(MenuItem::option("Launch Nearby Peds", Action::LaunchNearbyPeds, "Sends people around you upward", true));
                items.push(MenuItem::option("Shockwave", Action::ForcePushShockwave, "Pushes cars and people away from you", true));
                items.push(MenuItem::option("Explosion Ahead", Action::TriggerExplosionAhead, "One explosion 16m in front of you", true));
                items.push(MenuItem::toggle("Meteor Shower", self.meteor_shower, Action::ToggleMeteorShower, "Explosions rain down around you", true));
                items.push(MenuItem::toggle("Black Hole", self.black_hole_mode, Action::ToggleBlackHole, "Pulls nearby cars and people in front of you", true));
                items.push(MenuItem::sep("---Traffic & People---"));
                items.push(MenuItem::toggle("Aggressive Traffic", self.mayhem_traffic, Action::ToggleMayhemTraffic, "Traffic drives flat out", true));
                items.push(MenuItem::toggle("Anti-Gravity Traffic", self.anti_grav_traffic, Action::ToggleAntiGravTraffic, "Nearby cars float", true));
                items.push(MenuItem::toggle("Rainbow Traffic", self.rainbow_traffic, Action::ToggleRainbowTraffic, "Nearby cars cycle colours", true));
                items.push(MenuItem::toggle("Jump-Around (Your Car)", self.jump_around, Action::ToggleJumpAround, "Lowrider bounce on your car", true));
                items.push(MenuItem::toggle("Ped Riot", self.ped_riot_mode, Action::TogglePedRiot, "Nearby people fight each other", true));
                items.push(MenuItem::option("Nearby Peds Surrender", Action::MakeNearbyPedsSurrender, "Hands up within 45m", true));
            }

            SubmenuId::Testing => {
                items.push(MenuItem::sep("---Not tested yet: may not work---"));
                items.push(MenuItem::submenu("Player", SubmenuId::TestingPlayer, "Body & nutrition, survival, animations, peds & pets, clothing part saver, tattoos, ground slam, player scale", true));
                items.push(MenuItem::submenu("Vehicles", SubmenuId::TestingVehicles, "Fuel & lights, tuning IDs, LSC mods, extras", true));
                items.push(MenuItem::submenu("Weapons", SubmenuId::TestingWeapons, "Gravity gun, vehicle launch gun, attachments, fire at crosshair", true));
                items.push(MenuItem::submenu("Camera", SubmenuId::TestingCamera, "Camera roll and dolly cam", true));
                items.push(MenuItem::submenu("World", SubmenuId::TestingWorld, "Mission launcher, water & sea level", true));
                items.push(MenuItem::sep("---Tools & Display---"));
                items.push(MenuItem::submenu("Session Info", SubmenuId::Players, "Overlay mode, controller, RVA table", true));
                items.push(MenuItem::submenu("Online (P2P Co-Op)", SubmenuId::CoopOnline, "Free-roam co-op over UDP", true));
                let s_cnt = crate::scripts::list_scripts().len();
                items.push(MenuItem::submenu(&if s_cnt == 0 { "Scripts".to_owned() } else { format!("Scripts ({s_cnt})") }, SubmenuId::Scripts, "Run .ms macro scripts from the scripts folder", true));
                let p_cnt = crate::plugins::loaded_count();
                items.push(MenuItem::submenu(&if p_cnt == 0 { "Plugins".to_owned() } else { format!("Plugins ({p_cnt})") }, SubmenuId::Plugins, "Load DLL plugins from the plugins folder", true));
                items.push(MenuItem::submenu("Screen Filters", SubmenuId::VisionHax, "Night vision, thermal and colour filters", true));
                items.push(MenuItem::submenu("HUD Options", SubmenuId::HudOptions, "FPS counter, speedometer, clock, compass", true));
                items.push(MenuItem::submenu("Engine Tools", SubmenuId::EngineTools, "Frame cap, memory scanner, RVA inspector", true));
                items.push(MenuItem::submenu("Presets", SubmenuId::StudioPresets, "1986 mode and panic button", true));
                items.push(MenuItem::sep("---Level of Detail---"));
                items.push(MenuItem::slider("World LOD Scale", format!("{:.2}x", self.lod_scale), Action::AdjustLodScale, "0.10x to 3.00x", true));
            }

            SubmenuId::TestingPlayer => {
                items.push(MenuItem::submenu("Body, Nutrition & Profiles", SubmenuId::BodyProfiles, "Phone Body & Nutrition (Fat, Muscle, Calories, Strength/Cardio/Focus, Height), Relationship & Criminal Profiles + Stats Browser", true));
                items.push(MenuItem::submenu("Survival & Cores", SubmenuId::SurvivalCores, "Survival Cores, Metabolism, Special Ability, Heat Shield, Witnesses & Flags", true));
                items.push(MenuItem::submenu("Animations, Stances & Carry", SubmenuId::PlayerAnimations, "World Scenarios, Hands Up, Guard, Crouch, Prone, Restrain & Body Carry", true));
                items.push(MenuItem::submenu("Peds, Pets & Bodyguards", SubmenuId::PedSpawner, "Armed Defenders/Attackers, Pet Companion, Animal Riding & Train Warp", true));
                items.push(MenuItem::submenu(
                    "Clothing Part Saver & Transfer",
                    SubmenuId::WardrobePartTransfer,
                    "Inspect, copy, save & transfer individual clothing parts across Player, Custom Skins & NPCs",
                    true,
                ));
                items.push(MenuItem::submenu(
                    &format!("Tattoo Studio ({} Tattoos)", self.tattoo_catalog.len()),
                    SubmenuId::TattooStudio,
                    "Apply any of 1,458 catalog tattoos across 13 zones or 1-click atomic Remove ALL Tattoos on Player or Nearby NPCs",
                    true,
                ));
                items.push(MenuItem::sep("---Experimental Powers & Scale---"));
                items.push(MenuItem::option("Ground Slam", Action::HulkGroundSlamNow, "Blasts a 44m radial shockwave + perimeter impact ring launching cars & NPCs skyward", true));
                items.push(MenuItem::toggle("Slam Hotkey (Space+E / LB+X)", self.hulk_slam_loop, Action::ToggleHulkSlamLoop, "Press Space+E or LB+X on foot anytime to unleash a Ground Slam", true));
                items.push(MenuItem::slider("Player Scale (Tiny..Giant)", format!("{:.2}x", self.player_scale), Action::AdjustPlayerScale, "CPed 3D basis scale (0.45x Tiny - 2.00x Giant)", true));
            }

            SubmenuId::TestingVehicles => {
                items.push(MenuItem::submenu("Sandbox Engine Fuel, Lights & Mods", SubmenuId::VehicleTechSystems, "Real-Time Fuel, Headlights/High-Beams/Siren, 4-Layer Wash, Nitrous/Turbo/Xenon & Car Jump", true));
                items.push(MenuItem::submenu("Tuning & Mod IDs", SubmenuId::VehicleTuningIds, "Numeric ID steppers: Bitfield 1 & 2 Mod/Extra Slots (0-31), Paint IDs, Wheels, Smoke & Tire Compound", true));
                items.push(MenuItem::submenu("Dynamic LSC Vehicle Mods", SubmenuId::VehicleLscMods, "Auto-scans all MetaVehicle visual & performance categories (Spoilers, Bumpers, Hoods, Exhausts, Rims, Tint, Plate Frames, Engine/Brakes/Suspension) + 1-Click Max Out", true));
                items.push(MenuItem::submenu("Extras (1-13)", SubmenuId::VehicleExtras, "Toggle Vehicle Extras #1-#13 and the Subwoofer (bit 25)", true));
            }

            SubmenuId::TestingWeapons => {
                items.push(MenuItem::submenu("Gravity Gun (Aim & Launch)", SubmenuId::GravityGun, "Aim (RMB/LT) to levitate cars, NPCs & props smoothly; Fire (LMB/RT) to launch", true));
                items.push(MenuItem::submenu("Vehicle Launch Gun", SubmenuId::VehicleLaunchGun, "Fires cars nose-first along your crosshair with a safe 10-car cleanup ring", true));
                items.push(MenuItem::submenu(
                    &format!("Weapon Attachments & Optics ({})", self.live_attachments.len()),
                    SubmenuId::WeaponAttachments,
                    "Scan & equip Sandbox Engine Weapon Attachments, Scopes, Suppressors & Grips",
                    true,
                ));
                let w9 = hook::wave9_status();
                items.push(MenuItem::sep("---Bullet & Fire FX---"));
                items.push(MenuItem::tag(
                    "WorldProbe 3D Raycast Hits",
                    format!("{}", w9.raycast_hits),
                    "Exact synchronous 3D physics bullet impact coordinates resolved via worldprobe_raycast_sync",
                    true,
                ));
                items.push(MenuItem::option(
                    "Start World Fire At Crosshair (20s)",
                    Action::StartWorldFireCrosshair,
                    "WorldProbe 3D raycast -> start_script_fire_timed at exact aimed surface",
                    true,
                ));
                items.push(MenuItem::option(
                    "Extinguish Self & Nearby Fire",
                    Action::ExtinguishNearbyFire,
                    "Calls verified stop_entity_fire on player, vehicle & nearby burning peds/cars within 16m",
                    true,
                ));
            }

            SubmenuId::TestingCamera => {
                let w9 = hook::wave9_status();
                let live_roll = if w9.cam_roll_deg.abs() > 0.05 {
                    w9.cam_roll_deg
                } else {
                    self.cam_roll_deg
                };
                items.push(MenuItem::sep("---Camera Roll (Dutch Tilt)---"));
                items.push(MenuItem::slider("Camera Roll (Dutch Tilt)", format!("{live_roll:+.0} deg"), Action::AdjustCamRollDeg, "Tilts the horizon. In FreeCam, hold Z / C or LB / RB to tilt.", true));
                items.push(MenuItem::option("Reset Camera Roll (0 deg)", Action::ResetCamRollDeg, "Levels camera horizon back to 0 degrees", true));
                items.push(MenuItem::sep("---Multi-Point Keyframe Dolly Cam---"));
                let dolly_status = format!(
                    "{} Keyframes | {}",
                    w9.dolly_keyframes,
                    if w9.dolly_playing { "PLAYING" } else { "Ready" }
                );
                items.push(MenuItem::tag("Dolly Path Status", dolly_status, "Record 2+ camera keyframes in Photo/FreeCam then play a smooth cubic-eased cinematic dolly glide", true));
                items.push(MenuItem::option("Add Camera Keyframe (Current View)", Action::DollyAddKeyframe, "Captures current camera position, rotation, roll & FOV as the next Dolly Path waypoint", true));
                items.push(MenuItem::toggle("Play Smooth Dolly Path", w9.dolly_playing, Action::ToggleDollyPlay, "Smoothly glides the camera through all recorded keyframes with cubic ease-in-out", true));
                items.push(MenuItem::slider("Dolly Segment Duration", format!("{:.1} s", self.dolly_seg_secs), Action::AdjustDollySegSecs, "Seconds per keyframe-to-keyframe camera glide segment (1.0s - 15.0s)", true));
                items.push(MenuItem::toggle("Loop Dolly Path", self.dolly_looped, Action::ToggleDollyLoop, "Continuously loops smoothly from the final keyframe back to keyframe #1", true));
                items.push(MenuItem::option("Stop & Clear All Keyframes", Action::DollyClearKeyframes, "Stops Dolly playback and clears all recorded camera keyframes", true));
            }

            SubmenuId::TestingWorld => {
                let ml_lbl = if self.mission_catalog.is_empty() {
                    "Mission Launcher".to_owned()
                } else {
                    format!("Mission Launcher ({})", self.mission_catalog.len())
                };
                items.push(MenuItem::submenu(&ml_lbl, SubmenuId::MissionLauncher, "Start any story mission", true));
                items.push(MenuItem::submenu("Water & Sea Level", SubmenuId::WaterSeaLevel, "Raise or drain the sea", true));
            }

            SubmenuId::StudioPresets => {
                items.push(MenuItem::option("1986 Mode", Action::QuirkVice1986Mode, "Neon 80s filter and sunset menu theme", true));
                items.push(MenuItem::option("Panic Button", Action::QuirkPanicButton, "Clears wanted level, heals and repairs", true));
            }

            SubmenuId::VisionHax => {
                items.push(MenuItem::sep("---D3D12 HLSL Color Grading---"));
                items.push(MenuItem::slider("Filter Intensity", format!("{}%", (self.cfg.vision_strength * 100.0).round() as u32), Action::AdjustVisionStrength, "HLSL Post-FX filter blend strength (10% - 100%)", true));
                items.push(MenuItem::slider("Exposure (EV)", format!("{:+.2}", self.cfg.vision_exposure), Action::AdjustVisionExposure, "HLSL exposure stops (-1.00 to +1.50 EV)", true));
                items.push(MenuItem::slider("Contrast", format!("{:.2}x", self.cfg.vision_contrast), Action::AdjustVisionContrast, "HLSL contrast curve (0.50x - 2.00x)", true));
                items.push(MenuItem::slider("Saturation", format!("{:.2}x", self.cfg.vision_saturation), Action::AdjustVisionSaturation, "HLSL color saturation (0.00x B&W - 2.00x Vivid)", true));
                items.push(MenuItem::option("Reset Color Grading", Action::ResetVisionGrading, "Reset preset, exposure, contrast & saturation to stock bypass", true));
                items.push(MenuItem::sep("---HLSL Vision Shaders---"));
                for (idx, (name, desc)) in VISION_PRESETS.iter().enumerate() {
                    items.push(MenuItem::tick(
                        name,
                        self.cfg.vision_preset == idx,
                        Action::SelectVisionPreset(idx),
                        desc,
                        true,
                    ));
                }
            }

            SubmenuId::HudOptions => {
                items.push(MenuItem::toggle("Display FPS Counter", self.cfg.display_fps, Action::ToggleDisplayFps, "Classic GotTwoApples FPS & frame-time counter (top-right)", true));
                items.push(MenuItem::toggle("Performance Profiler", self.cfg.profiler, Action::ToggleProfiler, "Times every frame and the trainer's work in it; writes GotTwoApples\\profile.log every 5 seconds", true));
                items.push(MenuItem::toggle("Show Profiler On Screen", self.cfg.profiler_on_screen, Action::ToggleProfilerOnScreen, "The profiler's latest numbers, top right (drawing them costs a little itself)", self.cfg.profiler));
                items.push(MenuItem::toggle("Display Telemetry Bar", self.cfg.display_telemetry, Action::ToggleDisplayTelemetry, "Compact FPS/VRAM/RAM HUD bar", true));
                items.push(MenuItem::toggle("Analogue Clock Face", self.cfg.display_analogue_clock, Action::ToggleAnalogueClock, "Classic GotTwoApples circular analogue watch face", true));
                if has_trainer {
                    items.push(MenuItem::slider("Speedo Unit", if self.cfg.speedo_kph { "KPH" } else { "MPH" }.into(), Action::ToggleSpeedoKph, "Switch speedometer between MPH and KPH", true));
                    items.push(MenuItem::toggle("Compass Heading", self.cfg.display_compass, Action::ToggleCompass, "Top-center N/E/S/W compass strip", true));
                }
                items.push(MenuItem::toggle("Cinematic Bars (2.39:1)", self.cfg.cinematic_bars, Action::ToggleCinematicBars, "Widescreen film letterbox bars", true));
                items.push(MenuItem::toggle("Feed Notifications", self.cfg.show_notifications, Action::ToggleShowNotifications, "Show classic bottom-left feed popups", true));
                items.push(MenuItem::toggle("Startup Welcome Toast", self.cfg.startup_toast, Action::ToggleStartupToast, "Show 7s loaded toast on launch (OFF = zero frame-0 GPU submit for Frame Gen / Smooth Motion)", true));
                items.push(MenuItem::toggle("Instructional Buttons", self.cfg.show_instructional, Action::ToggleShowInstructional, "Show bottom-right Select / Back / Exit legend", true));
            }

            SubmenuId::EngineTools => {
                let snap = crate::host_bridge::latest_perf();
                let cap_label = FPS_CAPS
                    .get(self.cfg.fps_cap_idx)
                    .map_or("Uncapped", |&(_, l)| l);
                items.push(MenuItem::option("Hot-Reload Config & RVAs (Ctrl+F7)", Action::HotReloadAll, "Reloads GotTwoApples.ini, rvas.json, Favourites.ini & WAVs live", true));
                items.push(MenuItem::submenu("Memory Scanner", SubmenuId::MemoryScanner, "Scan & edit Float32/Int32 values in game RAM", true));
                items.push(MenuItem::submenu("RVA Bridge Inspector", SubmenuId::RvaInspector, "Inspect hot-loaded rvas.json pointers & main-thread cheat hook", true));
                if proxy {
                    items.push(MenuItem::option("Save Screenshot (PNG)", Action::SaveOverlayScreenshot, "Captures full-res DX12 backbuffer PNG to GotTwoApples/Screenshots/ (SDR & HDR)", true));
                }
                items.push(MenuItem::slider("Frame Rate Cap", cap_label.into(), Action::CycleFpsCap, "Universal swapchain frame-pacer cap (Uncapped / 30 / 45 / 60 / 90 / 120)", true));
                items.push(MenuItem::sep("---DX12 Stats---"));
                items.push(MenuItem::tag("Frame Rate", format!("{:.1} FPS ({:.1} ms)", snap.fps, snap.frame_ms), "Real-time smoothed frame rate & frametime", true));
                if !proxy || snap.draws > 0 {
                    items.push(MenuItem::tag("Draws / Frame", format!("{:.0} ({:.0}%)", snap.draws, snap.card_busy_pct), "Submitted draw calls & GPU utilization", true));
                }
                items.push(MenuItem::tag("VRAM Usage", format!("{:.1}/{:.1} GB", snap.vram_used_mb as f64 / 1024.0, snap.vram_budget_mb as f64 / 1024.0), "Dedicated GPU memory vs DXGI budget", true));
                items.push(MenuItem::tag("System RAM", format!("{:.1} GB", snap.ram_ws_mb as f64 / 1024.0), "Process working set", true));
                if !proxy || snap.tex_uploaded_mb > 0 {
                    items.push(MenuItem::tag("Textures", format!("{} MB", snap.tex_uploaded_mb), "Bindless texture heap residency", true));
                }
            }

            SubmenuId::MemoryScanner => {
                let ty_lbl = match self.scanner.scan_type {
                    ScanType::Float32 => "Float32",
                    ScanType::Int32 => "Int32",
                };
                let val_lbl = match self.scanner.scan_type {
                    ScanType::Float32 => format!("{:.1}", self.scanner.target_float),
                    ScanType::Int32 => format!("{}", self.scanner.target_int),
                };
                items.push(MenuItem::slider("Value Type", ty_lbl.into(), Action::ScanCycleType, "Toggle between 32-bit Float and 32-bit Integer scan", true));
                items.push(MenuItem::slider("Target Value", val_lbl, Action::ScanAdjustTarget, "Adjust target value (Left/Right) for scan or write", true));
                items.push(MenuItem::option("First Scan (Writable Title RAM)", Action::ScanFirst, &self.scanner.last_status, true));
                items.push(MenuItem::option("Next Scan: Equal to Target", Action::ScanRefine(ScanFilter::Equal), "Filter hits matching current Target Value", true));
                items.push(MenuItem::option("Next Scan: Changed", Action::ScanRefine(ScanFilter::Changed), "Keep only addresses whose value changed", true));
                items.push(MenuItem::option("Next Scan: Unchanged", Action::ScanRefine(ScanFilter::Unchanged), "Keep only addresses whose value stayed identical", true));
                items.push(MenuItem::option("Next Scan: Increased", Action::ScanRefine(ScanFilter::Increased), "Keep only addresses whose value increased", true));
                items.push(MenuItem::option("Next Scan: Decreased", Action::ScanRefine(ScanFilter::Decreased), "Keep only addresses whose value decreased", true));
                items.push(MenuItem::option("Clear Scan Results", Action::ScanClear, "Reset memory scanner hits", true));
                if !self.scanner.hits.is_empty() {
                    items.push(MenuItem::sep(&format!("---Hits ({}) | Select=Write---", self.scanner.hits.len())));
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed) as usize;
                    for (idx, &hit) in self.scanner.hits.iter().take(12).enumerate() {
                        let rva_lbl = if base != 0 && hit.addr >= base {
                            format!("+0x{:X}", hit.addr - base)
                        } else {
                            format!("0x{:X}", hit.addr)
                        };
                        let cur_v = self.scanner.format_hit_value(hit);
                        items.push(MenuItem::option(
                            &format!("{rva_lbl}  =  {cur_v}"),
                            Action::ScanWriteHit(idx),
                            "Press Select to safely write Target Value to this address",
                            true,
                        ));
                    }
                }
            }

            SubmenuId::RvaInspector => {
                let status = if self.rvas.loaded {
                    format!("Loaded ({} RVAs)", self.rvas.populated_count())
                } else {
                    "Missing rvas.json".into()
                };
                items.push(MenuItem::tag("RVA Config", status, "Loaded dynamically outside git from GotTwoApples/rvas.json", true));
                items.push(MenuItem::toggle("Main-Thread Cheat Hook", hook::is_installed(), Action::ToggleMainHook, "Installs/uninstalls self-validating 5-byte CALL rel32 main-thread dispatcher", true));
                items.push(MenuItem::tag("Main-Thread Ticks", format!("{} / {}", hook::tick_count(), hook::executed_count()), "Frames & executed cheat calls on game simulation thread", true));
                items.push(MenuItem::option("Hot-Reload rvas.json (Ctrl+F7)", Action::HotReloadAll, "Reload RVAs, Favourites, themes & INI", true));
                items.push(MenuItem::option("Detach Last Spawned Car", Action::UnlockBuiltinCheats, "Detaches g_LastSpawnedCheatVehicleHandle so next spawn won't despawn it", true));
                items.push(MenuItem::sep("---Resolved Pointers---"));
                items.push(MenuItem::tag("LocalPlayerPed*", format!("0x{:X}", self.world.ped_ptr), "Dereferenced CPed pointer", true));
                items.push(MenuItem::tag("In Vehicle", if self.world.in_vehicle { "YES" } else { "NO" }.into(), "g_CurrentPlayerVehicle check", true));
                items.push(MenuItem::tag("Ped Pool", format!("{} / {}", self.world.peds_active, self.world.peds_max), "Active / Max entries in g_PedPool", true));
                items.push(MenuItem::tag("Vehicle Pool", format!("{} / {}", self.world.vehs_active, self.world.vehs_max), "Active / Max entries in g_VehiclePool", true));
                items.push(MenuItem::tag("Object Pool", format!("{} / {}", self.world.objs_active, self.world.objs_max), "Active / Max entries in g_ObjectPool", true));
                let wp_tag = self.world.waypoint_xyz.map_or_else(|| "None".into(), |[x, y, z]| format!("{x:.0}, {y:.0}, {z:.0}"));
                items.push(MenuItem::tag("Active Waypoint", wp_tag, "Player map / GPS waypoint coordinates", true));
                items.push(MenuItem::tag("Built-In Vehicle Hashes", format!("{} loaded", self.rvas.builtin_vehicles.len()), "64-bit cheat vehicle hashes loaded from rvas.json", true));
                items.push(MenuItem::tag("Catalogs (V/P/W)", format!("{} / {} / {}", self.live_vehicles.len(), self.live_props.len(), self.live_weapons.len()), "Discovered Vehicles / Props / Weapons in RAM", true));
                items.push(MenuItem::tag("Active Loop Mask", format!("0x{:07X} (V:{} P:{} W:{} M:{})", hook::active_loop_mask(), hook::spawn_success_count(), hook::prop_spawn_success_count(), hook::weapons_given_count(), hook::meteors_dropped_count()), "Active main-thread cheat bitmask & execution counters", true));
            }

            // Exact MAFINS `Settings.cpp` layout + Keybind & Info Bar toggle!
            SubmenuId::Plugins => {
                let loaded = crate::plugins::loaded_plugins_summary();
                let submenus = crate::plugins::registered_submenus();
                let errs = crate::plugins::last_load_errors();
                items.push(MenuItem::sep("---Native Plugin Host (SDK v1)---"));
                items.push(MenuItem::option(
                    "Reload Plugins",
                    Action::ReloadPlugins,
                    "Cleanly unloads active plugins and rescans GotTwoApples/plugins/*.dll live",
                    true,
                ));
                items.push(MenuItem::option(
                    "Unload All Plugins",
                    Action::UnloadAllPlugins,
                    "Calls menyoo_plugin_shutdown(), clears plugin menus & releases all plugin DLLs cleanly",
                    true,
                ));
                items.push(MenuItem::tag(
                    "Plugins Folder",
                    "GotTwoApples/plugins/".into(),
                    "Drop compiled *.dll plugins built with menyoo-plugin-sdk into this folder",
                    true,
                ));
                if !submenus.is_empty() {
                    items.push(MenuItem::sep(&format!("---Plugin Menus ({})---", submenus.len())));
                    for sub in submenus {
                        let desc = if sub.description.is_empty() {
                            format!("{} ({} item(s))", sub.plugin_name, sub.item_count)
                        } else {
                            format!("{} — {} ({} item(s))", sub.plugin_name, sub.description, sub.item_count)
                        };
                        items.push(MenuItem::submenu(
                            &truncate_menu_label(&sub.title, 34),
                            SubmenuId::PluginCustom(sub.id),
                            &desc,
                            true,
                        ));
                    }
                }
                items.push(MenuItem::sep(&format!("---Loaded Plugins ({})---", loaded.len())));
                if loaded.is_empty() {
                    items.push(MenuItem::tag(
                        "No Plugins Loaded",
                        "0 Active".into(),
                        "Drop native *.dll plugins into GotTwoApples/plugins/ and select Reload Plugins",
                        true,
                    ));
                } else {
                    for p in loaded {
                        items.push(MenuItem::tag(
                            &truncate_menu_label(&p.name, 26),
                            format!("v{} ({})", p.version, p.filename),
                            &format!("Author: {} | {} ({} menu(s))", p.author, p.description, p.submenu_count),
                            true,
                        ));
                    }
                }
                if !errs.is_empty() {
                    items.push(MenuItem::sep(&format!("---Load Errors ({})---", errs.len())));
                    for e in errs.iter().take(6) {
                        items.push(MenuItem::tag(
                            "Load Error",
                            truncate_menu_label(e, 26),
                            e,
                            false,
                        ));
                    }
                }
            }

            SubmenuId::PluginCustom(sub_id) => {
                let child_subs = crate::plugins::child_submenus(sub_id);
                let p_items = crate::plugins::submenu_items(sub_id);
                if child_subs.is_empty() && p_items.is_empty() {
                    items.push(MenuItem::tag(
                        "Plugin Submenu Empty",
                        "Unloaded / 0 Items".into(),
                        "Return to Plugins menu to reload plugins.",
                        true,
                    ));
                } else {
                    for child in child_subs {
                        let lbl = truncate_menu_label(&child.title, 34);
                        items.push(MenuItem::submenu(
                            &lbl,
                            SubmenuId::PluginCustom(child.id),
                            &child.description,
                            true,
                        ));
                    }
                    for it in p_items {
                        let lbl = truncate_menu_label(&it.label, 34);
                        match it.kind {
                            crate::plugins::PluginItemKindSnapshot::Action => {
                                items.push(MenuItem::option(
                                    &lbl,
                                    Action::PluginInvokeItem(it.id),
                                    &it.description,
                                    true,
                                ));
                            }
                            crate::plugins::PluginItemKindSnapshot::Toggle { enabled } => {
                                items.push(MenuItem::toggle(
                                    &lbl,
                                    enabled,
                                    Action::PluginInvokeItem(it.id),
                                    &it.description,
                                    true,
                                ));
                            }
                            crate::plugins::PluginItemKindSnapshot::Slider { value, .. } => {
                                items.push(MenuItem::slider(
                                    &lbl,
                                    format!("{value:.2}"),
                                    Action::PluginInvokeItem(it.id),
                                    &it.description,
                                    true,
                                ));
                            }
                        }
                    }
                }
            }

            SubmenuId::Scripts => {
                let running = crate::scripts::running_scripts();
                let scripts = crate::scripts::list_scripts();
                items.push(MenuItem::sep("---Embedded Macro Script Runner---"));
                items.push(MenuItem::option(
                    &format!("Reload Scripts Folder ({} Found)", scripts.len()),
                    Action::ReloadScripts,
                    "Rescans GotTwoApples/scripts/*.ms and *.txt zero-compile automation macros",
                    true,
                ));
                items.push(MenuItem::option(
                    &format!("Stop All Running Scripts ({} Active)", running.len()),
                    Action::StopAllScripts,
                    "Immediately halts every running macro script cleanly (0.00 ms idle overhead)",
                    true,
                ));
                if !running.is_empty() {
                    items.push(MenuItem::sep("---Active Running Scripts---"));
                    for r in &running {
                        items.push(MenuItem::tag(
                            &truncate_menu_label(&r.name, 26),
                            format!("Step {}/{}", r.pc, r.total),
                            "Running non-blockingly on main simulation tick",
                            true,
                        ));
                    }
                }
                items.push(MenuItem::sep(&format!(
                    "---Available Scripts ({})---",
                    scripts.len()
                )));
                if scripts.is_empty() {
                    items.push(MenuItem::tag(
                        "No Scripts Found",
                        "GotTwoApples/scripts/".into(),
                        "Drop .ms or .txt scripts into GotTwoApples/scripts/ and click Reload above",
                        true,
                    ));
                } else {
                    for (idx, sc) in scripts.iter().enumerate() {
                        items.push(MenuItem::option(
                            &truncate_menu_label(&sc.name, 34),
                            Action::RunScript(idx),
                            &format!(
                                "Run {} ({} steps) — supports notify, wait, teleport, spawn, time, god_mode & repeat loops",
                                sc.filename, sc.step_count
                            ),
                            true,
                        ));
                    }
                }
            }

            SubmenuId::Settings => {
                let ui_style_lbl = if self.cfg.modern_ui { "Modern Revamp" } else { "Classic" };
                items.push(MenuItem::submenu("Themes", SubmenuId::SettingsThemes, "16 instant themes: GotTwoApples Classic Cyan, Vice & all 12 MAFINS themes", true));
                items.push(MenuItem::slider("UI Style", ui_style_lbl.into(), Action::ToggleModernUi, "Switch between Modern Revamp (rounded glass cards & pill highlights) and Classic MenyooSP", true));
                items.push(MenuItem::submenu("Menu Colours", SubmenuId::SettingsColours, "Customize every RGBA element + swatch preview & Rainbow Mode", true));
                items.push(MenuItem::submenu("Menu Fonts", SubmenuId::SettingsFonts, "Switch Pricedown, Comprime, Chalet, HouseScript & Caps fonts", true));
                items.push(MenuItem::submenu("Menu Position", SubmenuId::SettingsMenuPos, "Reposition menu freely anywhere on screen", true));
                items.push(MenuItem::slider("Open Keybind", self.cfg.open_key_label().into(), Action::CycleOpenKey, "Keyboard toggle hotkey (Gamepad: RB/R1 + D-Pad Left)", true));
                items.push(MenuItem::slider("Controller Prompts", self.cfg.controller_glyphs_label().into(), Action::CycleControllerGlyphs, "Auto-detect or force Xbox vs PlayStation (PS5 DualSense) button glyphs", true));
                items.push(MenuItem::slider(
                    "Menu Language",
                    crate::i18n::active_language_name(),
                    Action::CycleMenuLanguage,
                    "Switch menu language using external JSON packs in GotTwoApples/languages/*.json (0.00 ms English fast path)",
                    true,
                ));
                items.push(MenuItem::option(
                    "Reload Language Packs",
                    Action::ReloadLanguages,
                    "Rescans GotTwoApples/languages/*.json without restarting",
                    true,
                ));
                items.push(MenuItem::sep("---Startup Preset (Auto-Restore on Boot)---"));
                let preset_state = if StartupPreset::exists(&self.stuff_dir) {
                    "Saved"
                } else {
                    "None"
                };
                items.push(MenuItem::option("Save Current Preset for Next Start", Action::SaveStartupPreset, "Saves RAM/LOD/density settings, weather/time locks, FOV & safe cheats to startup_preset.ini", true));
                items.push(MenuItem::option(&format!("Load Saved Preset Now ({preset_state})"), Action::LoadStartupPreset, "Immediately loads & applies GotTwoApples/startup_preset.ini", true));
                items.push(MenuItem::toggle("Auto-Apply Preset on Game Start", self.cfg.startup_preset_auto_apply, Action::ToggleStartupPresetAutoApply, "Automatically applies startup_preset.ini once your player ped spawns", true));
                items.push(MenuItem::option("Clear Saved Preset", Action::ClearStartupPreset, "Deletes GotTwoApples/startup_preset.ini so the game launches with defaults.", true));
                items.push(MenuItem::sep("---Visuals & Behaviour---"));
                items.push(MenuItem::toggle("Gradients", self.cfg.gradients, Action::ToggleGradients, "Classic CommonMenu Gradient_Nav / Gradient_Bgd shading", true));
                items.push(MenuItem::toggle("Titlebox Globe", self.cfg.titlebox_globe, Action::ToggleTitleboxGlobe, "Animated MP_MENU_GLARE halftone globe inside header", true));
                items.push(MenuItem::toggle("Thin Line Over Footer", self.cfg.thin_line_over_footer, Action::ToggleThinLine, "Crisp 1px pure white separator rule above option count bar", true));
                items.push(MenuItem::toggle("Centre Title", self.cfg.centre_title, Action::ToggleCentreTitle, "Center-align header title text", true));
                items.push(MenuItem::toggle("Centre Options", self.cfg.centre_options, Action::ToggleCentreOptions, "Center-align option row labels", true));
                items.push(MenuItem::toggle("Centre Breaks", self.cfg.centre_breaks, Action::ToggleCentreBreaks, "Center-align italic section dividers", true));
                items.push(MenuItem::toggle("Mouse Support", self.cfg.mouse_support, Action::ToggleMouseSupport, "Hover, Left-Click select/slide, Right-Click back & Wheel scroll", true));
                items.push(MenuItem::toggle("Shop Header Banners", self.cfg.category_banners, Action::ToggleCategoryBanners, "Classic Armory & Apex Customs shop banners on shop submenus", true));
                items.push(MenuItem::toggle("Show Item Preview PNGs", self.cfg.show_previews, Action::ToggleShowPreviews, "Floating visual PNG preview cards for Vehicles, Weapons, Peds, Props & Weathers", true));
                items.push(MenuItem::toggle("Show Description Bar", self.cfg.show_description_bar, Action::ToggleShowDescriptionBar, "Optional tooltip box beneath footer (OFF = pure 1:1 GotTwoApples)", true));
                items.push(MenuItem::toggle("Quick Hotkeys (Alt+H/V/T)", self.cfg.quick_hotkeys, Action::ToggleQuickHotkeys, "Alt+H Heal, Alt+V Screen Filter, Alt+T Warp Forward", true));
                items.push(MenuItem::toggle("Sync GotTwoApples With Config File", self.cfg.sync_with_config, Action::ToggleSyncConfig, "Auto-save settings to GotTwoApples/GotTwoApples.ini every 30s", true));
                items.push(MenuItem::toggle("Proxy Diagnostic Log", self.cfg.proxy_log_enabled, Action::ToggleProxyLog, "Write startup & hook diagnostics to GotTwoApples/GotTwoApples.log", true));
                items.push(MenuItem::sep("---Discord Rich Presence---"));
                let rpc_status = crate::discord::status_label();
                items.push(MenuItem::toggle(
                    "Discord Rich Presence",
                    self.cfg.discord_rpc_enabled,
                    Action::ToggleDiscordRpc,
                    &format!("Show \"{}\" & live gameplay status on Discord ({rpc_status})", self.cfg.discord_app_title),
                    true,
                ));
                items.push(MenuItem::option("Save Config Now", Action::SaveConfigNow, "Write GotTwoApples/GotTwoApples.ini immediately", true));
                items.push(MenuItem::option("Reset Menu Settings", Action::ResetMenuSettings, "Restore exact 1:1 GotTwoApples Classic Cyan defaults", true));
            }

            SubmenuId::SettingsThemes => {
                items.push(MenuItem::option("Save Current Theme As... (.ini)", Action::OpenTextPrompt(TextPromptKind::SaveCustomTheme), "Export your custom colours & fonts to GotTwoApples/Themes/", true));
                if !self.custom_themes.is_empty() {
                    items.push(MenuItem::sep("---Saved Custom Themes---"));
                    for (idx, name) in self.custom_themes.iter().enumerate() {
                        items.push(MenuItem::option(
                            name,
                            Action::ApplyCustomTheme(idx),
                            "Load custom theme from GotTwoApples/Themes/",
                            true,
                        ));
                    }
                }
                items.push(MenuItem::sep("---16 Built-In Themes---"));
                for (idx, theme) in THEMES.iter().enumerate() {
                    items.push(MenuItem::tick(
                        theme.name,
                        self.cfg.matches_theme(theme),
                        Action::ApplyTheme(idx),
                        "Apply complete colour, gradient & font theme preset",
                        true,
                    ).with_preview(theme.titlebox));
                }
            }

            SubmenuId::SettingsColours => {
                let list = [
                    (ColourTarget::TitleBox, self.cfg.titlebox),
                    (ColourTarget::Background, self.cfg.bg),
                    (ColourTarget::TitleText, self.cfg.titletext),
                    (ColourTarget::OptionText, self.cfg.optiontext),
                    (ColourTarget::SelectedText, self.cfg.selectedtext),
                    (ColourTarget::OptionBreaks, self.cfg.optionbreaks),
                    (ColourTarget::OptionCount, self.cfg.optioncount),
                    (ColourTarget::SelectionBox, self.cfg.selectionhi),
                    (ColourTarget::Accent, self.cfg.accent),
                ];
                for (target, col) in list {
                    items.push(MenuItem::submenu(
                        target.title(),
                        SubmenuId::SettingsColourEdit(target),
                        &format!("RGBA({}, {}, {}, {})", col.r, col.g, col.b, col.a),
                        true,
                    ).with_preview(col));
                }
                items.push(MenuItem::toggle("Rainbow Mode", self.cfg.rainbow_mode, Action::ToggleRainbow, "Classic GotTwoApples smooth 20ms HSV rainbow titlebox cycle", true));
            }

            SubmenuId::SettingsColourEdit(target) => {
                let col = self.colour_ref(target);
                items.push(MenuItem::slider("Red", format!("{}", col.r), Action::AdjustColourR(target), "Adjust Red channel (0 - 255)", true).with_preview(col));
                items.push(MenuItem::slider("Green", format!("{}", col.g), Action::AdjustColourG(target), "Adjust Green channel (0 - 255)", true).with_preview(col));
                items.push(MenuItem::slider("Blue", format!("{}", col.b), Action::AdjustColourB(target), "Adjust Blue channel (0 - 255)", true).with_preview(col));
                items.push(MenuItem::slider("Opacity", format!("{}", col.a), Action::AdjustColourA(target), "Adjust Alpha transparency (0 - 255)", true).with_preview(col));
                items.push(MenuItem::sep("---Presets---"));
                for (idx, (name, rgb)) in PRESET_COLOURS.iter().enumerate() {
                    let matched = col.r == rgb[0] && col.g == rgb[1] && col.b == rgb[2];
                    items.push(MenuItem::tick(
                        name,
                        matched,
                        Action::ApplyPresetColour(target, idx),
                        "Apply preset RGB colour",
                        true,
                    ).with_preview(Rgba::new(rgb[0], rgb[1], rgb[2], 255)));
                }
            }

            SubmenuId::SettingsFonts => {
                items.push(MenuItem::submenu("Title", SubmenuId::SettingsFontEdit(FontTarget::Title), self.cfg.font_title.name(), true));
                items.push(MenuItem::submenu("Options", SubmenuId::SettingsFontEdit(FontTarget::Options), self.cfg.font_options.name(), true));
                items.push(MenuItem::submenu("Selected Option", SubmenuId::SettingsFontEdit(FontTarget::Selection), self.cfg.font_selection.name(), true));
                items.push(MenuItem::submenu("Option Breaks", SubmenuId::SettingsFontEdit(FontTarget::Breaks), self.cfg.font_breaks.name(), true));
            }

            SubmenuId::SettingsFontEdit(target) => {
                let cur = self.font_ref(target);
                for f in MenuFont::ALL {
                    items.push(MenuItem::tick(
                        f.name(),
                        cur == f,
                        Action::SetFont(target, f),
                        "Switch typography style immediately",
                        true,
                    ));
                }
            }

            SubmenuId::SettingsMenuPos => {
                items.push(MenuItem::slider("Offset X", format!("{:.1}%", (self.cfg.menu_pos_x + 0.06) * 100.0), Action::AdjustMenuPosX, "Move menu horizontally (Left / Right)", true));
                items.push(MenuItem::slider("Offset Y", format!("{:.1}%", (self.cfg.menu_pos_y + 0.076) * 100.0), Action::AdjustMenuPosY, "Move menu vertically (Left / Right)", true));
                items.push(MenuItem::option("Reset Default Position", Action::ResetMenuPos, "Snap menu back to classic top-left anchor", true));
            }

            SubmenuId::SettingsFreeCamBinds => {
                let row_lbl = |slot: u8, vk: u8| -> String {
                    if self.pending_rebind == Some(slot) {
                        "<Press Key...>".into()
                    } else {
                        vk_name(vk)
                    }
                };
                items.push(MenuItem::slider("Fly / Grapple (hold)", row_lbl(8, self.cfg.freecam_grapple_vk), Action::RebindFreeCam(8), "Hold this key (or LB+RB on pad) to fly where you look. Enter to capture, Left/Right cycles.", true));
                items.push(MenuItem::slider("Fast (hold)", row_lbl(6, self.cfg.freecam_turbo_vk), Action::RebindFreeCam(6), "Hold while flying to boost speed 2.5x. Ctrl (or R3) flies slower.", true));
                items.push(MenuItem::slider("Toggle FreeCam", row_lbl(7, self.cfg.freecam_toggle_vk), Action::RebindFreeCam(7), "One key that turns FreeCam on and off with the menu closed. Backspace = none.", true));
                items.push(MenuItem::option("Reset Keys", Action::ResetFreeCamBinds, "Reset to G fly, Shift fast, no quick toggle", true));
            }
        }
        items
    }

    fn freecam_slot_name(slot: u8) -> &'static str {
        match slot {
            0 => "Move Forward",
            1 => "Move Backward",
            2 => "Strafe Left",
            3 => "Strafe Right",
            4 => "Move Up",
            5 => "Move Down",
            6 => "Fast (hold)",
            7 => "Quick Toggle",
            8 => "Fly / Grapple",
            _ => "FreeCam",
        }
    }

    pub fn freecam_vk(&self, slot: u8) -> u8 {
        match slot {
            0 => self.cfg.freecam_fwd_vk,
            1 => self.cfg.freecam_back_vk,
            2 => self.cfg.freecam_left_vk,
            3 => self.cfg.freecam_right_vk,
            4 => self.cfg.freecam_up_vk,
            5 => self.cfg.freecam_down_vk,
            6 => self.cfg.freecam_turbo_vk,
            7 => self.cfg.freecam_toggle_vk,
            8 => self.cfg.freecam_grapple_vk,
            _ => 0,
        }
    }

    pub fn set_freecam_vk(&mut self, slot: u8, vk: u8) {
        match slot {
            0 => self.cfg.freecam_fwd_vk = vk,
            1 => self.cfg.freecam_back_vk = vk,
            2 => self.cfg.freecam_left_vk = vk,
            3 => self.cfg.freecam_right_vk = vk,
            4 => self.cfg.freecam_up_vk = vk,
            5 => self.cfg.freecam_down_vk = vk,
            6 => self.cfg.freecam_turbo_vk = vk,
            7 => self.cfg.freecam_toggle_vk = vk,
            8 => self.cfg.freecam_grapple_vk = vk,
            _ => {}
        }
    }

    /// Completes an interactive "Press Any Key" FreeCam rebind and persists it to `GotTwoApples.ini`.
    pub fn finish_rebind(&mut self, vk: u8) {
        let Some(slot) = self.pending_rebind.take() else {
            return;
        };
        // Normalize left/right modifier keys to unified VK_SHIFT / VK_CONTROL / VK_MENU.
        let norm_vk = match vk {
            0xA0 | 0xA1 => 0x10,
            0xA2 | 0xA3 => 0x11,
            0xA4 | 0xA5 => 0x12,
            other => other,
        };
        self.set_freecam_vk(slot, norm_vk);
        self.sync_bridge();
        if self.cfg.sync_with_config {
            let _ = self.cfg.save(&self.stuff_dir);
        }
        let label = Self::freecam_slot_name(slot);
        let key_str = vk_name(norm_vk);
        self.push_toast(
            "FreeCam Keys",
            label,
            &format!("Bound to {key_str} (saved)."),
            Duration::from_secs(3),
            true,
        );
        self.dirty = true;
    }

    pub fn cancel_rebind(&mut self) {
        if self.pending_rebind.take().is_some() {
            BRIDGE.awaiting_rebind.store(false, Ordering::Relaxed);
            self.dirty = true;
        }
    }

    /// Toggles FreeCam via the optional customizable Quick Toggle hotkey while menu is closed.
    pub fn trigger_freecam_toggle_hotkey(&mut self) {
        if crate::is_proxy_mode() && !hook::is_installed() {
            return;
        }
        self.execute(Action::ToggleFreeCam, 0);
        self.dirty = true;
    }

    /// Global Waypoint quick hotkey (`F6` = instant warp to active waypoint; `Shift+F6` = open
    /// GotTwoApples directly into `Waypoint Manager & GPS`). Works even while the menu is closed!
    pub fn trigger_waypoint_hotkey(&mut self, open_manager: bool) {
        if !self.waypoint_hotkey_f6 {
            return;
        }
        if crate::is_proxy_mode() && !hook::is_installed() {
            return;
        }
        if open_manager {
            self.stack.clear();
            self.stack.push((SubmenuId::MainMenu, 3));
            self.stack.push((SubmenuId::TeleportOptions, 2));
            self.current_sub = SubmenuId::WaypointManager;
            self.current_op = 1;
            self.is_open = true;
            self.refresh_active_waypoint_now();
            BRIDGE.overlay_active.store(true, Ordering::Release);
        } else {
            self.execute(Action::TeleportWaypoint, 0);
        }
        self.dirty = true;
    }

    fn colour_ref(&self, target: ColourTarget) -> Rgba {
        match target {
            ColourTarget::TitleBox => self.cfg.titlebox,
            ColourTarget::Background => self.cfg.bg,
            ColourTarget::TitleText => self.cfg.titletext,
            ColourTarget::OptionText => self.cfg.optiontext,
            ColourTarget::SelectedText => self.cfg.selectedtext,
            ColourTarget::OptionBreaks => self.cfg.optionbreaks,
            ColourTarget::OptionCount => self.cfg.optioncount,
            ColourTarget::SelectionBox => self.cfg.selectionhi,
            ColourTarget::Accent => self.cfg.accent,
        }
    }

    fn colour_mut(&mut self, target: ColourTarget) -> &mut Rgba {
        match target {
            ColourTarget::TitleBox => &mut self.cfg.titlebox,
            ColourTarget::Background => &mut self.cfg.bg,
            ColourTarget::TitleText => &mut self.cfg.titletext,
            ColourTarget::OptionText => &mut self.cfg.optiontext,
            ColourTarget::SelectedText => &mut self.cfg.selectedtext,
            ColourTarget::OptionBreaks => &mut self.cfg.optionbreaks,
            ColourTarget::OptionCount => &mut self.cfg.optioncount,
            ColourTarget::SelectionBox => &mut self.cfg.selectionhi,
            ColourTarget::Accent => &mut self.cfg.accent,
        }
    }

    fn font_ref(&self, target: FontTarget) -> MenuFont {
        match target {
            FontTarget::Title => self.cfg.font_title,
            FontTarget::Options => self.cfg.font_options,
            FontTarget::Selection => self.cfg.font_selection,
            FontTarget::Breaks => self.cfg.font_breaks,
        }
    }

    pub(crate) fn execute(&mut self, action: Action, dir: i32) {
        let step_dir = if dir == 0 { 1 } else { dir };
        match action {
            Action::None => {}
            Action::OpenSub(sub) => self.enter_sub(sub),
            Action::OpenTextPrompt(kind) => self.open_text_prompt(kind),

            // --- Player & LIVE Controls ---
            Action::ReplenishPlayer => {
                if hook::enqueue(MainThreadCmd::ReplenishAndRepair) {
                    self.push_toast("", "", "Chugged a Sprunk & topped off your gear. Health & car restored", Duration::from_secs(4), true);
                } else {
                    self.push_toast("GotTwoApples", "Hook Off", "Enable Main-Thread Cheat Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::TogglePlayerInvincible => {
                self.player_invincible = !self.player_invincible;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetPlayerGodMode(self.player_invincible));
                self.push_toast(
                    "",
                    "",
                    if self.player_invincible {
                        "God Mode ON — Native DPF_NotDamagedByAnything + health/armor lock."
                    } else {
                        "God Mode OFF — Back to regular Metro Local mortality."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::TogglePlayerInvisible => {
                self.player_invisible = !self.player_invisible;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetPlayerInvisible(self.player_invisible));
                self.push_toast(
                    "",
                    "",
                    if self.player_invisible {
                        "Invisibility ON — SetEntityAlpha(0) active"
                    } else {
                        "Invisibility OFF — ResetEntityAlpha restored visibility."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleNoRagdoll => {
                self.player_no_ragdoll = !self.player_no_ragdoll;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetPedNoRagdoll(self.player_no_ragdoll));
                self.push_toast(
                    "",
                    "",
                    if self.player_no_ragdoll {
                        "No Ragdoll ON — Rock-solid stance enabled."
                    } else {
                        "No Ragdoll OFF — Ragdoll physics restored."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleSeatbelt => {
                self.player_seatbelt = !self.player_seatbelt;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetSeatbelt(self.player_seatbelt));
                self.push_toast(
                    "",
                    "",
                    if self.player_seatbelt {
                        "Seatbelt ON — Buckle up. Anti-eject & in-vehicle ragdoll protection active."
                    } else {
                        "Seatbelt OFF — Windshield physics restored."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleSuperRun => {
                self.player_super_run = !self.player_super_run;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.player_super_run {
                        "Super Run ON — Sprint on foot in any direction (tune Super Run Speed below)."
                    } else {
                        "Super Run OFF."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::AdjustSuperRunSpeed => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                let next = (((self.cfg.super_run_mult + d as f32 * 0.25) * 4.0).round() / 4.0)
                    .clamp(hook::SUPER_RUN_MULT_MIN, hook::SUPER_RUN_MULT_MAX);
                self.cfg.super_run_mult = next;
                hook::set_super_run_mult(next);
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::ToggleSuperJump => {
                self.player_super_jump = !self.player_super_jump;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.player_super_jump {
                        "Super Jump ON — Press Jump on foot (tune Super Jump Height below)."
                    } else {
                        "Super Jump OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::AdjustSuperJumpHeight => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                let next = (((self.cfg.super_jump_mult + d as f32 * 0.25) * 4.0).round() / 4.0)
                    .clamp(hook::SUPER_JUMP_MULT_MIN, hook::SUPER_JUMP_MULT_MAX);
                self.cfg.super_jump_mult = next;
                hook::set_super_jump_mult(next);
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::ToggleNeverWanted => {
                self.player_never_wanted = !self.player_never_wanted;
                if self.player_never_wanted {
                    self.player_wanted_level = 0;
                    let _ = hook::enqueue(MainThreadCmd::ClearWantedIfActive);
                }
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.player_never_wanted {
                        "Never Wanted ON — Metro PD mysteriously lost your license plate."
                    } else {
                        "Never Wanted OFF — Metro PD remembers who you are."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::AdjustWantedLevel => {
                self.player_wanted_level = (self.player_wanted_level + step_dir).clamp(0, 6);
                if self.player_wanted_level > 0 {
                    self.player_never_wanted = false;
                    self.sync_hook_loops();
                }
                let _ = hook::enqueue(MainThreadCmd::SetWantedLevel(self.player_wanted_level));
                if self.player_wanted_level == 5 {
                    self.push_toast("Metro PD", "5 STARS", "Every state trooper and tactical unit in Metro is en route.", Duration::from_secs(4), false);
                } else if self.player_wanted_level == 6 {
                    self.push_toast("Metro National Guard", "6 STARS (UNCAPPED)", "Maximum 6-Star military alert engaged across Metro", Duration::from_secs(5), true);
                }
            }
            Action::TogglePlayerProof(flag) => {
                let bit = 1u32 << flag;
                let next_on = (self.player_proofs_mask & bit) == 0;
                if next_on {
                    self.player_proofs_mask |= bit;
                } else {
                    self.player_proofs_mask &= !bit;
                }
                let _ = hook::enqueue(MainThreadCmd::SetPlayerDamageProofFlag {
                    flag,
                    enable: next_on,
                });
                self.push_toast(
                    "Damage Proofs",
                    if next_on { "Enabled" } else { "Disabled" },
                    &format!("eDamageProofFlags[{flag}] = {next_on}"),
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleInfStamina => {
                self.player_inf_stamina = !self.player_inf_stamina;
                self.sync_hook_loops();
                self.push_toast(
                    "Player Options",
                    "Infinite Stamina",
                    if self.player_inf_stamina { "Infinite Stamina ON." } else { "Infinite Stamina OFF." },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ForcePlayerSkyfall => {
                if hook::enqueue(MainThreadCmd::ForcePlayerSkyfall) {
                    self.push_toast("Player Options", "Skyfall", "Launched +26 m/s skyward", Duration::from_secs(3), true);
                }
            }
            Action::RandomizeWardrobe => {
                if hook::enqueue(MainThreadCmd::RandomizePlayerWardrobe) {
                    self.push_toast("Player Options", "Wardrobe", "Applied native SetPedRandomVariation", Duration::from_secs(3), true);
                }
            }
            Action::AddStoryCash { amount, bank } => {
                if hook::enqueue(MainThreadCmd::AddStoryCash { amount, bank }) {
                    self.push_toast(
                        "Cash & Bank",
                        "CURRENCY_CASH",
                        &format!("Added +${amount} directly to Story Mode inventory"),
                        Duration::from_secs(4),
                        true,
                    );
                } else {
                    self.push_toast("Cash & Bank", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::RefreshCashBalances => {
                let _ = hook::enqueue(MainThreadCmd::RefreshCashBalances);
                self.push_toast("Cash & Bank", "Refreshed", "Queried Story Mode Wallet & Bank balances.", Duration::from_secs(2), false);
            }
            Action::AdjustWardrobeSeed => {
                self.wardrobe_seed = ((self.wardrobe_seed as i32 + step_dir).rem_euclid(256)) as u32;
                let _ = hook::enqueue(MainThreadCmd::SetPedWardrobeSeed(self.wardrobe_seed));
            }
            Action::ApplyWardrobeSeed => {
                if hook::enqueue(MainThreadCmd::SetPedWardrobeSeed(self.wardrobe_seed)) {
                    self.push_toast(
                        "Wardrobe",
                        "Outfit Applied",
                        &format!("Applied deterministic outfit Seed #{}", self.wardrobe_seed),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::LoadSavedOutfit(idx) => {
                if let Some(name) = self.saved_outfits.get(idx).cloned()
                    && let Some(o) = trainer::load_outfit(&self.stuff_dir, &name)
                {
                    self.wardrobe_seed = o.seed;
                    if o.outfit_handle != 0 {
                        let _ = hook::enqueue(MainThreadCmd::ApplyPedOutfitHandle(o.outfit_handle));
                    } else if o.items.is_empty() {
                        let _ = hook::enqueue(MainThreadCmd::SetPedWardrobeSeed(o.seed));
                    }
                    if !o.items.is_empty() {
                        self.wardrobe_stack_mode = true;
                        let _ = hook::enqueue(MainThreadCmd::SetMetaPedStackMode(true));
                        for &(item_hash, var_hash) in &o.items {
                            if item_hash != 0 {
                                let _ = hook::enqueue(MainThreadCmd::EquipMetaPedItem {
                                    item_hash,
                                    var_hash,
                                    nearest_npc: false,
                                });
                            }
                        }
                    }
                    self.body_fat = o.body_fat.clamp(-1.0, 1.0);
                    self.body_muscle = o.body_muscle.clamp(-1.0, 1.0);
                    self.body_height_cm = u32::from(o.body_height_cm).clamp(120, 240);
                    self.player_scale = o.player_scale.clamp(0.45, 2.0);
                    self.sync_body_and_nutrition(true);
                    if (self.player_scale - 1.0).abs() > 0.01 {
                        let _ = hook::enqueue(MainThreadCmd::SetPlayerScale(self.player_scale));
                    }
                    for &(expr_hash, value) in &o.granular_morphs {
                        if expr_hash != 0 {
                            let _ = hook::enqueue(MainThreadCmd::SetGranularBodyMorph {
                                expr_hash,
                                value: value.clamp(-1.0, 1.0),
                                nearest_npc: false,
                            });
                        }
                    }
                    self.push_toast(
                        "Wardrobe",
                        "Loaded Outfit",
                        &format!(
                            "Applied \"{}\" ({} parts, {} morphs, {} cm)",
                            o.name,
                            o.items.len(),
                            o.granular_morphs.len(),
                            self.body_height_cm
                        ),
                        Duration::from_secs(4),
                        true,
                    );
                }
            }
            Action::ScanLivePeds => {
                self.rescan_live_peds(false);
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::ClearPedSearch => {
                self.ped_search.clear();
                self.rebuild_ped_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::CyclePedFilter => {
                self.ped_filter_idx = ((self.ped_filter_idx as i32 + step_dir)
                    .rem_euclid(PED_CATEGORY_FILTERS.len() as i32)) as usize;
                self.rebuild_ped_filter();
                self.clamp_selection(true);
            }
            Action::SpawnLivePed { idx, bodyguard } => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                if let Some(p) = self.live_peds.get(idx).cloned() {
                    let role = if bodyguard { self.ped_spawn_role } else { 0 };
                    let (wep_hash, wep_name) = self.selected_ped_weapon();
                    let inv = role == 1 && self.ped_spawn_invincible;
                    if hook::enqueue(MainThreadCmd::SpawnPedEx {
                        hash64: p.hash64,
                        role,
                        weapon_hash32: if role == 0 { 0 } else { wep_hash },
                        invincible: inv,
                        add_to_spooner: true,
                    }) {
                        self.sync_hook_loops();
                        let role_lbl = PED_SPAWN_ROLES[(role as usize) % PED_SPAWN_ROLES.len()];
                        self.push_toast(
                            "Peds & Squad AI",
                            role_lbl,
                            &format!("Spawning {} armed with {}", p.name, wep_name),
                            Duration::from_secs(3),
                            true,
                        );
                    } else {
                        self.push_toast("Ped Spawner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                    }
                }
            }
            Action::ToggleBodyguardFollow => {
                self.bodyguard_follow = !self.bodyguard_follow;
                self.sync_hook_loops();
            }
            Action::ClearBodyguards => {
                let _ = hook::enqueue(MainThreadCmd::ClearBodyguards);
                self.sync_hook_loops();
                self.push_toast("Peds & Bodyguards", "Cleared", "Dismissed all spawned bodyguards.", Duration::from_secs(3), false);
            }
            Action::ToggleAutoClean => {
                self.player_auto_clean = !self.player_auto_clean;
                self.sync_hook_loops();
                self.push_toast("", "", if self.player_auto_clean { "Auto-Clean ON." } else { "Auto-Clean OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleIgnored => {
                self.player_ignored = !self.player_ignored;
                if self.player_ignored {
                    self.player_wanted_level = 0;
                }
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetIgnoredByAll(self.player_ignored));
                self.push_toast(
                    "",
                    "",
                    if self.player_ignored {
                        "Ignored By Everyone ON — Police & Sandbox NPCs completely ignore you"
                    } else {
                        "Ignored By Everyone OFF — NPC & police awareness restored."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::ToggleFreeCam => {
                self.freecam_enabled = !self.freecam_enabled;
                self.grapple_pull_mode = self.freecam_enabled;
                if self.freecam_enabled {
                    self.detached_cam_mode = false;
                }
                self.sync_hook_loops();
                let fly_key = vk_name(self.cfg.freecam_grapple_vk);
                let msg = if self.freecam_enabled {
                    if self.player_noclip {
                        format!("FreeCam + No-Clip ON — hold {fly_key} or LB+RB to fly through walls.")
                    } else {
                        format!("FreeCam ON — hold {fly_key} or LB+RB to fly along crosshair.")
                    }
                } else {
                    "FreeCam OFF — collision & physics restored.".into()
                };
                self.push_toast(
                    "FreeCam",
                    if self.freecam_enabled { "ON" } else { "OFF" },
                    &msg,
                    Duration::from_secs(4),
                    self.freecam_enabled,
                );
            }
            Action::TogglePlayerNoclip => {
                self.player_noclip = !self.player_noclip;
                if self.player_noclip && !self.freecam_enabled {
                    self.freecam_enabled = true;
                    self.grapple_pull_mode = true;
                    self.detached_cam_mode = false;
                }
                self.sync_hook_loops();
                let fly_key = vk_name(self.cfg.freecam_grapple_vk);
                let msg = if self.player_noclip {
                    format!("Collision OFF & mid-air hover ON — hold {fly_key} or LB+RB to fly.")
                } else {
                    "Player collision & gravity restored.".into()
                };
                self.push_toast(
                    "Player No-Clip",
                    if self.player_noclip { "ON" } else { "OFF" },
                    &msg,
                    Duration::from_secs(4),
                    self.player_noclip,
                );
            }
            Action::AdjustNoclipSpeed => {
                self.noclip_speed = ((self.noclip_speed + step_dir as f32 * 0.25) * 4.0).round() / 4.0;
                self.noclip_speed = self.noclip_speed.clamp(0.25, 5.0);
                self.sync_hook_loops();
            }

            // --- Vehicle ---
            Action::SpawnBuiltInVehicle(idx) => {
                self.last_ghost_preview_hash64 = 0;
                if let Some(v) = self.rvas.builtin_vehicles.get(idx).cloned() {
                    if hook::enqueue(MainThreadCmd::SpawnVehicleHash64 {
                        hash64: v.hash64,
                        keep_prev: self.cfg.keep_spawned_vehicles,
                        warp_inside: self.cfg.spawn_inside_vehicle,
                    }) {
                        self.push_toast(
                            "",
                            "",
                            &format!("Streaming & spawning {} from Apex Customs (auto-retry active)", v.name),
                            Duration::from_secs(3),
                            true,
                        );
                    } else {
                        self.push_toast(
                            "Vehicle Spawner",
                            "Hook Off",
                            "Enable Main-Thread Cheat Hook in RVA Inspector first.",
                            Duration::from_secs(4),
                            false,
                        );
                    }
                }
            }
            Action::SpawnLiveVehicle(idx) => {
                self.last_ghost_preview_hash64 = 0;
                if let Some(v) = self.live_vehicles.get(idx).cloned() {
                    if hook::enqueue(MainThreadCmd::SpawnVehicleHash64 {
                        hash64: v.hash64,
                        keep_prev: self.cfg.keep_spawned_vehicles,
                        warp_inside: self.cfg.spawn_inside_vehicle,
                    }) {
                        self.push_toast(
                            "",
                            "",
                            &format!("Streaming & spawning {} [{}] (auto-retry active)", v.name, v.category),
                            Duration::from_secs(3),
                            true,
                        );
                    } else {
                        self.push_toast(
                            "Vehicle Spawner",
                            "Hook Off",
                            "Enable Main-Thread Cheat Hook in RVA Inspector first.",
                            Duration::from_secs(4),
                            false,
                        );
                    }
                }
            }
            Action::ScanLiveVehicles => {
                self.rescan_live_vehicles(false);
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::CycleVehicleCategory => {
                self.veh_category_idx = ((self.veh_category_idx as i32 + step_dir)
                    .rem_euclid(VEHICLE_CATEGORIES.len() as i32)) as usize;
                self.rebuild_veh_filter();
                self.clamp_selection(true);
                self.sync_ghost_vehicle_preview();
            }
            Action::ToggleKeepSpawnedVehicles => {
                self.cfg.keep_spawned_vehicles = !self.cfg.keep_spawned_vehicles;
            }
            Action::ToggleSpawnInsideVehicle => {
                self.cfg.spawn_inside_vehicle = !self.cfg.spawn_inside_vehicle;
                self.push_toast(
                    "Vehicle Spawner",
                    "Spawn Inside",
                    if self.cfg.spawn_inside_vehicle {
                        "Auto-warp into driver's seat ON"
                    } else {
                        "Spawn in front of player (ground-drop) mode."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::WarpIntoLastVehicle => {
                if hook::enqueue(MainThreadCmd::WarpIntoLastSpawnedVehicle) {
                    self.push_toast("Vehicle", "Driver Seat", "Warped into last spawned vehicle", Duration::from_secs(3), true);
                }
            }
            Action::ClearVehicleSearch => {
                self.vehicle_search.clear();
                self.rebuild_veh_filter();
                self.current_op = 0;
                self.clamp_selection(true);
                self.sync_ghost_vehicle_preview();
            }
            Action::VehicleRepair => {
                self.veh_dirt_level = 0.0;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleDirtLevel(0.0));
                if hook::enqueue(MainThreadCmd::VehicleRepairSilent) {
                    self.push_toast("Vehicle", "Repair", "Repaired & washed vehicle on main thread", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Vehicle", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::FlipVehicleUpright => {
                if hook::enqueue(MainThreadCmd::FlipVehicleUpright) {
                    self.push_toast("Vehicle", "Flip Upright", "Leveled vehicle upright onto road", Duration::from_secs(3), true);
                }
            }
            Action::DeleteCurrentVehicle => {
                if hook::enqueue(MainThreadCmd::DeleteCurrentVehicle) {
                    self.push_toast("Vehicle", "Deleted", "Removed vehicle via DestroyEntity", Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehicleEngine => {
                if hook::enqueue(MainThreadCmd::ToggleVehicleEngine) {
                    self.push_toast("Vehicle", "Engine", "Toggled vehicle engine state", Duration::from_secs(3), false);
                }
            }
            Action::VehicleDoorsAll(mode) => {
                let _ = hook::enqueue(MainThreadCmd::VehicleDoors { mode, door_idx: -1 });
                let lbl = match mode {
                    0 => "Opened all doors",
                    1 => "Shut all doors",
                    _ => "Popped all doors",
                };
                self.push_toast("Vehicle Doors", "", lbl, Duration::from_secs(3), false);
            }
            Action::VehicleDoorSingle(mode, door_idx) => {
                let _ = hook::enqueue(MainThreadCmd::VehicleDoors { mode, door_idx });
            }
            Action::ToggleVehWeapons => {
                self.veh_weapons = !self.veh_weapons;
                self.sync_hook_loops();
                self.push_toast(
                    "Vehicle",
                    "Vehicle Weapons",
                    if self.veh_weapons { "Vehicle Rockets ON — Press LMB / E / L3 while driving" } else { "Vehicle Weapons OFF." },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::AdjustVehPowerMult => {
                self.veh_power_mult = ((self.veh_power_mult + step_dir as f32 * 0.25) * 4.0).round() / 4.0;
                self.veh_power_mult = self.veh_power_mult.clamp(0.5, 10.0);
                self.sync_hook_loops();
            }
            Action::AdjustVehSecR => {
                self.veh_sec_rgb[0] = (self.veh_sec_rgb[0] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleSecondaryRgb(self.veh_sec_rgb));
            }
            Action::AdjustVehSecG => {
                self.veh_sec_rgb[1] = (self.veh_sec_rgb[1] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleSecondaryRgb(self.veh_sec_rgb));
            }
            Action::AdjustVehSecB => {
                self.veh_sec_rgb[2] = (self.veh_sec_rgb[2] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleSecondaryRgb(self.veh_sec_rgb));
            }
            Action::ApplyVehSecPreset(idx) => {
                if let Some((name, rgb)) = PRESET_COLOURS.get(idx) {
                    self.veh_sec_rgb = *rgb;
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleSecondaryRgb(*rgb));
                    self.push_toast("Customs", "Secondary Paint", &format!("Applied 2nd color: {name}"), Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehNeon => {
                self.veh_neon_enabled = !self.veh_neon_enabled;
                self.veh_neon_channels = [self.veh_neon_enabled; 4];
                let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonChannels(self.veh_neon_channels));
                if self.veh_neon_enabled {
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(self.veh_neon_rgb));
                }
                self.push_toast(
                    "Apex Customs",
                    "Underglow Neon",
                    if self.veh_neon_enabled { "All 4 neon underglow tubes ON" } else { "Underglow neon OFF." },
                    Duration::from_secs(3),
                    self.veh_neon_enabled,
                );
            }
            Action::AdjustVehNeonR => {
                self.veh_neon_rgb[0] = (self.veh_neon_rgb[0] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(self.veh_neon_rgb));
            }
            Action::AdjustVehNeonG => {
                self.veh_neon_rgb[1] = (self.veh_neon_rgb[1] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(self.veh_neon_rgb));
            }
            Action::AdjustVehNeonB => {
                self.veh_neon_rgb[2] = (self.veh_neon_rgb[2] as i32 + step_dir * 5).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(self.veh_neon_rgb));
            }
            Action::ApplyVehNeonPreset(idx) => {
                if let Some((name, rgb)) = PRESET_COLOURS.get(idx) {
                    self.veh_neon_rgb = *rgb;
                    self.veh_neon_enabled = true;
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonEnabled(true));
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(*rgb));
                    self.push_toast("Apex Customs", "Neon Kit", &format!("Applied {name} underglow neon"), Duration::from_secs(3), true);
                }
            }
            Action::AdjustVehDirtLevel => {
                self.veh_dirt_level = ((self.veh_dirt_level + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.veh_dirt_level = self.veh_dirt_level.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleDirtLevel(self.veh_dirt_level));
            }
            Action::AdjustVehModKit => {
                self.veh_mod_kit = ((self.veh_mod_kit as i32 + step_dir).rem_euclid(33)) as u32;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleModKit(self.veh_mod_kit));
            }
            Action::MaxUpgradeVehicle => {
                self.veh_dirt_level = 0.0;
                self.veh_power_mult = self.veh_power_mult.max(2.0);
                self.veh_invincible = true;
                self.veh_bulletproof_tires = true;
                self.veh_grip_mult = 1.35;
                self.veh_gloss = 1.0;
                self.veh_fuel_rate = 0.0;
                self.veh_neon_enabled = true;
                self.veh_neon_channels = [true; 4];
                self.veh_mod_bits_mask |=
                    (1 << 23) | (1 << 24) | (1 << 25) | (1 << 26) | (1 << 27) | (1 << 28) | (1 << 29);
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGodMode(true));
                let _ = hook::enqueue(MainThreadCmd::MaxUpgradeVehicle);
                self.push_toast("Apex Customs", "MAX UPGRADE", "Full Turbo/Nitrous/Subwoofer/Xenon/Neon/Bulletproof/Gloss/0x Fuel", Duration::from_secs(4), true);
            }
            Action::LoadSavedVehicle(idx) => {
                if let Some(name) = self.saved_vehicles.get(idx).cloned()
                    && let Some(v) = trainer::load_custom_vehicle(&self.stuff_dir, &name)
                {
                    self.veh_custom_rgb = v.primary_rgb;
                    self.veh_sec_rgb = v.secondary_rgb;
                    self.veh_paint_ids[0] = v.paint_preset_idx.min(255) as u8;
                    self.veh_mod_kit = if v.driving_style != 0 {
                        u32::from(v.driving_style)
                    } else {
                        v.mod_kit
                    };
                    self.veh_dirt_level = v.dirt_level;
                    self.veh_invincible = v.invincible;
                    self.veh_power_mult = v.power_mult;
                    self.veh_plate_text = v.plate_text.clone();
                    self.veh_tint_id = v.window_tint;
                    self.veh_neon_rgb = v.neon_rgb;
                    self.veh_neon_channels = [
                        (v.neon_channels & 1) != 0,
                        (v.neon_channels & 2) != 0,
                        (v.neon_channels & 4) != 0,
                        (v.neon_channels & 8) != 0,
                    ];
                    self.veh_neon_enabled = v.neon_enabled || v.neon_channels != 0;
                    self.veh_extras_mask = v.extras_mask;
                    self.veh_gloss = v.gloss;
                    self.veh_livery = v.livery;
                    self.veh_fuel_rate = v.fuel_rate;
                    self.veh_grip_mult = v.grip_mult.clamp(0.25, 2.50);
                    self.disable_clone_key = v.disable_clone_key;
                    self.disable_veh_tracker = v.disable_tracker;
                    self.veh_rainbow = false;
                    self.sync_hook_loops();
                    if v.hash64 != 0 {
                        let _ = hook::enqueue(MainThreadCmd::SpawnVehicleHash64 {
                            hash64: v.hash64,
                            keep_prev: self.cfg.keep_spawned_vehicles,
                            warp_inside: self.cfg.spawn_inside_vehicle,
                        });
                    }
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleCustomRgb(v.primary_rgb));
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleSecondaryRgb(v.secondary_rgb));
                    if v.paint_preset_idx > 0 {
                        let _ = hook::enqueue(MainThreadCmd::VehicleSetPaintPresetId {
                            slot: 0,
                            id: v.paint_preset_idx.min(255) as u8,
                        });
                    }
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleModKit(self.veh_mod_kit));
                    if v.driving_style != 0 {
                        let _ = hook::enqueue(MainThreadCmd::VehicleSetDrivingStyleId(u32::from(
                            v.driving_style,
                        )));
                    }
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleDirtLevel(v.dirt_level));
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleGodMode(v.invincible));
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(v.neon_rgb));
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonChannels(
                        self.veh_neon_channels,
                    ));
                    if v.window_tint > 0 {
                        let tint_param = (f32::from(v.window_tint) / 6.0).clamp(0.0, 1.0);
                        self.veh_tint_param = tint_param;
                        let _ = hook::enqueue(MainThreadCmd::SetVehicleTintParam(tint_param));
                    }
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleGloss(v.gloss));
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleLivery(v.livery));
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleFuelRate(v.fuel_rate));
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleGripMult(self.veh_grip_mult));
                    let _ = hook::enqueue(MainThreadCmd::SetDisableCloneKey(self.disable_clone_key));
                    let _ = hook::enqueue(MainThreadCmd::SetDisableVehicleTracker(
                        self.disable_veh_tracker,
                    ));
                    for extra_id in 1..=13u32 {
                        if (v.extras_mask & (1u32 << extra_id)) != 0 {
                            let _ = hook::enqueue(MainThreadCmd::SetVehicleExtra {
                                extra_id,
                                enable: true,
                            });
                        }
                    }
                    for &(cat_hash, item_hash) in &v.mod_items {
                        if item_hash != 0 {
                            let _ = hook::enqueue(MainThreadCmd::ApplyVehicleLscItem {
                                cat_hash,
                                item_hash,
                            });
                        }
                    }
                    self.push_toast(
                        "Apex Customs",
                        "Loaded Ride",
                        &format!(
                            "Loaded {} [{}] (Grip {:.2}x, Tint #{})",
                            v.name, v.plate_text, self.veh_grip_mult, v.window_tint
                        ),
                        Duration::from_secs(4),
                        true,
                    );
                }
            }
            Action::ToggleVehInvincible => {
                self.veh_invincible = !self.veh_invincible;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGodMode(self.veh_invincible));
                self.push_toast(
                    "",
                    "",
                    if self.veh_invincible {
                        "Vehicle God Mode ON — Native DPF_NotDamagedByAnything + auto-repair"
                    } else {
                        "Vehicle God Mode OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleVehAutoRepair => {
                self.veh_auto_repair = !self.veh_auto_repair;
                self.sync_hook_loops();
            }
            Action::ToggleVehRainbow => {
                self.veh_rainbow = !self.veh_rainbow;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.veh_rainbow {
                        "Rainbow Vehicle Paint ON — 30 Hz HSV shader cycle"
                    } else {
                        "Rainbow Vehicle Paint OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleVehHornBoost => {
                self.veh_horn_boost = !self.veh_horn_boost;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.veh_horn_boost {
                        "Horn Boost ON — Hold E or L3 while driving to rocket boost"
                    } else {
                        "Horn Boost OFF."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::ToggleVehFly => {
                self.veh_fly = !self.veh_fly;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.veh_fly {
                        "Vehicle Fly Mode ON — W/S thrust, Space/Ctrl altitude, Shift afterburner"
                    } else {
                        "Vehicle Fly Mode OFF."
                    },
                    Duration::from_secs(4),
                    false,
                );
            }
            Action::AdjustVehCustomR => {
                self.veh_rainbow = false;
                self.veh_custom_rgb[0] = (self.veh_custom_rgb[0] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetVehicleCustomRgb(self.veh_custom_rgb));
            }
            Action::AdjustVehCustomG => {
                self.veh_rainbow = false;
                self.veh_custom_rgb[1] = (self.veh_custom_rgb[1] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetVehicleCustomRgb(self.veh_custom_rgb));
            }
            Action::AdjustVehCustomB => {
                self.veh_rainbow = false;
                self.veh_custom_rgb[2] = (self.veh_custom_rgb[2] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetVehicleCustomRgb(self.veh_custom_rgb));
            }
            Action::ApplyVehPaintPreset(idx) => {
                if let Some((name, rgb)) = PRESET_COLOURS.get(idx) {
                    self.veh_rainbow = false;
                    self.veh_custom_rgb = *rgb;
                    self.sync_hook_loops();
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleCustomRgb(*rgb));
                    self.push_toast("Customs", "Paint", &format!("Painted vehicle: {name}"), Duration::from_secs(3), true);
                }
            }

            // --- Teleport (Real Main-Thread `CEntity::SetMatrix` + `UpdateWorldPosition` — Zero Snap-Back!) ---
            Action::TeleportForward => {
                if let Some([x, y, z]) = self.world.player_xyz {
                    let [fx, fy] = self.world.forward_xy.unwrap_or([1.0, 0.0]);
                    let target = [x + fx * 5.0, y + fy * 5.0, z + 0.35];
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    let res = if hook::enqueue(MainThreadCmd::Teleport(target)) {
                        Ok(())
                    } else {
                        trainer::direct_teleport(base, &self.rvas, target)
                    };
                    match res {
                        Ok(()) => {
                            self.push_toast("", "", "Teleported +5.0m forward along facing heading.", Duration::from_secs(3), false);
                        }
                        Err(e) => self.push_toast("Teleport", "Status", e, Duration::from_secs(3), false),
                    }
                } else {
                    self.push_toast("Teleport", "Preview", "Waiting for player ped pointer.", Duration::from_secs(3), false);
                }
            }
            Action::TeleportWaypoint => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if base == 0 {
                    self.push_toast("Teleport", "Preview Mode", "Launch game & drop a map waypoint to warp live.", Duration::from_secs(3), false);
                } else if let Some(sel) = trainer::read_active_waypoint_detailed(base, &self.rvas) {
                    let wp = sel.pos;
                    let src_label = sel.source.label();
                    self.world.waypoint_xyz = Some(wp);
                    self.world.waypoint_source = Some(src_label);
                    let fallback_z = self
                        .world
                        .player_xyz
                        .map_or(25.0, |p| (p[2] + 2.0).clamp(15.0, 60.0));
                    let safe_z = trainer::resolve_safe_waypoint_z(base, &self.rvas, wp, fallback_z);
                    let target = [wp[0], wp[1], safe_z];
                    self.custom_coords = target;
                    let res = if hook::enqueue(MainThreadCmd::TeleportSafe(wp)) {
                        Ok(())
                    } else {
                        trainer::direct_teleport(base, &self.rvas, target)
                    };
                    match res {
                        Ok(()) => {
                            trainer::mark_waypoint_teleported([wp[0], wp[1]]);
                            self.push_toast(
                                "Teleport",
                                src_label,
                                &format!("Warped safely to {:.0}, {:.0}, {:.0}", target[0], target[1], target[2]),
                                Duration::from_secs(4),
                                true,
                            );
                        }
                        Err(e) => self.push_toast("Teleport", "Waypoint", e, Duration::from_secs(3), false),
                    }
                } else {
                    self.world.waypoint_xyz = None;
                    self.world.waypoint_source = None;
                    self.push_toast(
                        "Waypoints",
                        "No Active Waypoint / Pin",
                        "Place a GPS Waypoint or Map Pin on Pause Map (Esc/Start), OR press Shift+F6",
                        Duration::from_secs(5),
                        false,
                    );
                }
            }
            Action::TeleportNearestVehicle => {
                if hook::enqueue(MainThreadCmd::TeleportIntoNearestVehicle) {
                    self.push_toast("Teleport", "Nearest Vehicle", "Warped into closest vehicle's driver seat", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Teleport", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::TeleportPreset(idx) => {
                if let Some((name, c)) = METRO_LOCATIONS.get(idx) {
                    self.custom_coords = *c;
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    let res = if hook::enqueue(MainThreadCmd::Teleport(*c)) {
                        Ok(())
                    } else {
                        trainer::direct_teleport(base, &self.rvas, *c)
                    };
                    match res {
                        Ok(()) => self.push_toast("Teleport", "Warp", &format!("Warped -> {name}"), Duration::from_secs(3), true),
                        Err(e) => self.push_toast("Teleport", name, e, Duration::from_secs(3), false),
                    }
                }
            }
            Action::AdjustCoordX => self.custom_coords[0] += step_dir as f32 * 10.0,
            Action::AdjustCoordY => self.custom_coords[1] += step_dir as f32 * 10.0,
            Action::AdjustCoordZ => self.custom_coords[2] += step_dir as f32 * 5.0,
            Action::GrabLiveCoords => {
                if let Some(pos) = self.world.player_xyz {
                    self.custom_coords = pos;
                    self.push_toast(
                        "Teleport",
                        "Coordinates",
                        &format!("Grabbed {:.1}, {:.1}, {:.1}", pos[0], pos[1], pos[2]),
                        Duration::from_secs(3),
                        false,
                    );
                } else {
                    self.push_toast("Teleport", "Coordinates", "No player ped pointer yet.", Duration::from_secs(3), false);
                }
            }
            Action::ApplyCustomCoords => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                let res = if hook::enqueue(MainThreadCmd::Teleport(self.custom_coords)) {
                    Ok(())
                } else {
                    trainer::direct_teleport(base, &self.rvas, self.custom_coords)
                };
                match res {
                    Ok(()) => self.push_toast(
                        "Teleport",
                        "Direct Teleport",
                        &format!(
                            "Warped to {:.1}, {:.1}, {:.1}",
                            self.custom_coords[0], self.custom_coords[1], self.custom_coords[2]
                        ),
                        Duration::from_secs(3),
                        true,
                    ),
                    Err(e) => self.push_toast("Teleport", "Status", e, Duration::from_secs(3), false),
                }
            }
            Action::SaveFavouriteCoord => {
                let idx = self.favourite_coords.len() + 1;
                self.favourite_coords.push(SavedCoord {
                    name: format!("Saved Spot #{idx}"),
                    coords: self.custom_coords,
                });
                let _ = trainer::save_favourites(&self.stuff_dir, &self.favourite_coords);
                self.push_toast("Teleport", "Favourites.ini", "Saved spot to GotTwoApples/Favourites.ini.", Duration::from_secs(3), true);
            }
            Action::ApplyFavouriteCoord(idx) => {
                if let Some(fav) = self.favourite_coords.get(idx).cloned() {
                    self.custom_coords = fav.coords;
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    let res = if hook::enqueue(MainThreadCmd::Teleport(fav.coords)) {
                        Ok(())
                    } else {
                        trainer::direct_teleport(base, &self.rvas, fav.coords)
                    };
                    match res {
                        Ok(()) => self.push_toast("Teleport", "Warp", &format!("Warped -> {}", fav.name), Duration::from_secs(3), true),
                        Err(e) => self.push_toast("Teleport", &fav.name, e, Duration::from_secs(3), false),
                    }
                }
            }

            // --- Weapon (Schema v6.0 LIVE!) ---
            Action::GiveTacticalLoadout => {
                if self.live_weapons.is_empty() {
                    self.rescan_live_weapons(false, false);
                }
                let firearms = trainer::select_balanced_loadout(&self.live_weapons, 12);
                if !firearms.is_empty() && hook::enqueue_give_weapon_list(&firearms) {
                    self.push_toast(
                        "Armory",
                        "Balanced Loadout",
                        &format!(
                            "Granting {} balanced multi-class weapons + max ammo into Player's wheel",
                            firearms.len()
                        ),
                        Duration::from_secs(4),
                        true,
                    );
                } else {
                    self.push_toast(
                        "Weapon Options",
                        "Status",
                        "Launch Story Mode & enable Main-Thread Hook first.",
                        Duration::from_secs(4),
                        false,
                    );
                }
            }
            Action::RemoveAllWeapons => {
                if hook::enqueue(MainThreadCmd::RemoveAllWeapons) {
                    self.push_toast("Armory", "Arsenal Cleared", "Removed all weapons via RemoveAllPedWeapons", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Weapon Options", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::RefillAllAmmo => {
                if hook::enqueue(MainThreadCmd::RefillAllAmmo) {
                    self.push_toast("Armory", "Ammo Refilled", "Topped up active clip & carried reserve ammo", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Weapon Options", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::CycleWeaponCategory => {
                self.wep_category_idx = ((self.wep_category_idx as i32 + step_dir)
                    .rem_euclid(WEAPON_CATEGORIES.len() as i32)) as usize;
                self.rebuild_wep_filter();
                self.clamp_selection(true);
            }
            Action::ClearWeaponSearch => {
                self.weapon_search.clear();
                self.rebuild_wep_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::CycleFunGunMode => {
                self.fun_gun_mode = ((self.fun_gun_mode as i32 + step_dir)
                    .rem_euclid(FUN_GUN_MODES.len() as i32)) as usize;
                self.sync_hook_loops();
                self.push_toast(
                    "Fun Guns",
                    FUN_GUN_MODES[self.fun_gun_mode],
                    if self.fun_gun_mode == 0 {
                        "Fun Gun mode disabled."
                    } else {
                        "Close menu & left-click to fire Fun Gun"
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ScanLiveWeapons => {
                self.rescan_live_weapons(false, false);
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::GiveLiveWeapon(idx) => {
                if let Some(w) = self.live_weapons.get(idx).cloned() {
                    if hook::enqueue(MainThreadCmd::GiveWeapon {
                        hash32: w.hash32,
                        award_hash32: w.award_hash32,
                        ammo_award_hash32: w.ammo_award_hash32,
                        equip: true,
                    }) {
                        self.push_toast("Armory", "Equipped", &format!("Gave {} (0x{:08X})", w.name, w.hash32), Duration::from_secs(3), true);
                    } else {
                        self.push_toast("Weapon Options", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                    }
                }
            }
            Action::ToggleInfAmmo => {
                self.wep_inf_ammo = !self.wep_inf_ammo;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetWeaponInfAmmo(self.wep_inf_ammo));
                self.push_toast(
                    "",
                    "",
                    if self.wep_inf_ammo {
                        "Infinite Ammo ON — Native SetPedInfiniteAmmo active"
                    } else {
                        "Infinite Ammo OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleNoReload => {
                self.wep_no_reload = !self.wep_no_reload;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetWeaponNoReload(self.wep_no_reload));
                self.push_toast(
                    "",
                    "",
                    if self.wep_no_reload {
                        "No Reload ON — Native SetPedInfiniteAmmoClip active"
                    } else {
                        "No Reload OFF — Normal reloading restored."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleExplosiveBullets => {
                self.wep_explosive = !self.wep_explosive;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.wep_explosive {
                        "Explosive Ammo ON — Native PLAYER_RESET_FLAG_EXPLOSIVE_AMMO_ON"
                    } else {
                        "Explosive Ammo OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleFireAmmo => {
                self.wep_fire = !self.wep_fire;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.wep_fire {
                        "Fire Ammo ON — Native PLAYER_RESET_FLAG_FIRE_AMMO_ON"
                    } else {
                        "Fire Ammo OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleExplosiveMelee => {
                self.wep_explosive_melee = !self.wep_explosive_melee;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.wep_explosive_melee {
                        "Explosive Melee ON — Native PLAYER_RESET_FLAG_EXPLOSIVE_MELEE_ON"
                    } else {
                        "Explosive Melee OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleOneHitKill => {
                self.wep_one_hit = !self.wep_one_hit;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetOneHitKill(self.wep_one_hit));
                let target_mult = if self.wep_one_hit { 1000.0 } else { self.wep_damage_mult };
                let _ = hook::enqueue(MainThreadCmd::SetDamageMult(target_mult));
                self.push_toast(
                    "",
                    "",
                    if self.wep_one_hit {
                        "One-Hit Kill ON — 1000.0x player weapon damage multiplier engaged"
                    } else {
                        "One-Hit Kill OFF — Restored normal damage multiplier."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::AdjustWeaponDamage => {
                self.wep_damage_mult = ((self.wep_damage_mult + step_dir as f32 * 0.5) * 2.0).round() / 2.0;
                self.wep_damage_mult = self.wep_damage_mult.clamp(1.0, 10.0);
                self.sync_hook_loops();
                let target_mult = if self.wep_one_hit { 1000.0 } else { self.wep_damage_mult };
                let _ = hook::enqueue(MainThreadCmd::SetDamageMult(target_mult));
            }

            // --- LIVE Weather & Lighting (`ambient.rs`) ---
            Action::ScanLiveWeathers => {
                self.rescan_live_weathers(false);
            }
            Action::ApplyLiveWeather(idx) => {
                if let Some(w) = self.live_weathers.get(idx).cloned() {
                    self.engine_weather_id = w.id;
                    if hook::enqueue(MainThreadCmd::ForceWeather {
                        prev: w.id,
                        next: w.id,
                        interp: 0.0,
                        lock: self.engine_weather_locked,
                    }) {
                        self.push_toast("Weather", "Weather", &format!("Set weather: {}", w.name), Duration::from_secs(3), true);
                    } else {
                        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                        let _ = trainer::direct_set_weather(base, &self.rvas, w.id, self.engine_weather_locked);
                    }
                }
            }
            Action::AdjustEngineWeatherId => {
                let count = (self.live_weathers.len() as i32).max(16);
                self.engine_weather_id = (self.engine_weather_id + step_dir).rem_euclid(count);
            }
            Action::ToggleEngineWeatherLock => {
                self.engine_weather_locked = !self.engine_weather_locked;
                if self.engine_weather_locked {
                    // Lock what is on screen, not a stale menu pick.
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    if let Some(cur) = trainer::current_weather_type(base, &self.rvas) {
                        self.engine_weather_id = cur;
                    }
                    let _ = hook::enqueue(MainThreadCmd::ForceWeather {
                        prev: self.engine_weather_id,
                        next: self.engine_weather_id,
                        interp: 0.0,
                        lock: true,
                    });
                } else {
                    // Unlocking used to force the weather again, which left a scripted
                    // weather running that snapped Cycle Weather back.
                    let _ = hook::enqueue(MainThreadCmd::ReleaseWeather);
                }
                self.push_toast(
                    "Weather & Sky",
                    if self.engine_weather_locked { "Lock ON" } else { "Lock OFF" },
                    if self.engine_weather_locked {
                        "Froze g_Weather transitions at current weather"
                    } else {
                        "Unlocked dynamic weather transitions."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ApplyEngineWeatherNow => {
                if hook::enqueue(MainThreadCmd::ForceWeather {
                    prev: self.engine_weather_id,
                    next: self.engine_weather_id,
                    interp: 0.0,
                    lock: self.engine_weather_locked,
                }) {
                    self.push_toast(
                        "Weather",
                        "ForceWeather",
                        &format!("Queued weather #{} (lock={}) on main thread.", self.engine_weather_id, self.engine_weather_locked),
                        Duration::from_secs(3),
                        true,
                    );
                } else {
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    match trainer::direct_set_weather(base, &self.rvas, self.engine_weather_id, self.engine_weather_locked) {
                        Ok(()) => self.push_toast(
                            "Weather",
                            "Direct Weather",
                            &format!("Applied weather #{} (lock={})", self.engine_weather_id, self.engine_weather_locked),
                            Duration::from_secs(3),
                            true,
                        ),
                        Err(e) => self.push_toast("Weather", "Status", e, Duration::from_secs(3), false),
                    }
                }
            }
            Action::CycleEngineWeatherLive => {
                // Steps through every weather in the table, one per press, through the same
                // set as the live list. The game's cycle cheat only walks the region schedule
                // and, once the weather was released to that schedule, landed on the same
                // weather every press.
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                let count = if self.live_weathers.is_empty() {
                    trainer::safe_read::<u32>((base + self.rvas.weather_struct) as usize).unwrap_or(0) as i32
                } else {
                    self.live_weathers.len() as i32
                };
                if count <= 0 || base == 0 {
                    self.push_toast("Weather", "Status", "Weather table not loaded yet.", Duration::from_secs(3), false);
                } else if hook::enqueue(MainThreadCmd::ForceWeather {
                    prev: (self.engine_weather_id + 1).rem_euclid(count),
                    next: (self.engine_weather_id + 1).rem_euclid(count),
                    interp: 0.0,
                    lock: self.engine_weather_locked,
                }) {
                    self.engine_weather_id = (self.engine_weather_id + 1).rem_euclid(count);
                    let id = self.engine_weather_id;
                    let name = self
                        .live_weathers
                        .iter()
                        .find(|w| w.id == id)
                        .map_or_else(|| format!("Weather #{id}"), |w| w.name.clone());
                    self.push_toast("Weather", "Cycle", &format!("{name} ({}/{count})", id + 1), Duration::from_secs(3), true);
                } else {
                    self.push_toast("Weather", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }

            // --- LIVE World Clock (`CClock`) & LIVE QPC Game Speed / Bullet Time ---
            Action::AdjustTimeHour => {
                self.time_sync_system = false;
                self.time_hour = (self.time_hour + step_dir).rem_euclid(24);
                self.push_live_clock_time(self.time_hour, self.time_minute, 0);
            }
            Action::AdjustTimeMinute => {
                self.time_sync_system = false;
                self.time_minute = (self.time_minute + step_dir * 5).rem_euclid(60);
                self.push_live_clock_time(self.time_hour, self.time_minute, 0);
            }
            Action::ApplyTimePreset(h, m) => {
                self.time_sync_system = false;
                self.time_hour = h.rem_euclid(24);
                self.time_minute = m.rem_euclid(60);
                self.push_live_clock_time(self.time_hour, self.time_minute, 0);
                self.push_toast("", "", &format!("World clock set to {:02}:{:02}.", self.time_hour, self.time_minute), Duration::from_secs(3), false);
            }
            Action::CycleDayCycleSpeed => {
                const MS_PER_MIN: &[u32] = &[5000, 15000, 60000, 1000, 150];
                self.clock_speed_idx = ((self.clock_speed_idx as i32 + step_dir)
                    .rem_euclid(MS_PER_MIN.len() as i32)) as usize;
                let ms = MS_PER_MIN[self.clock_speed_idx];
                let _ = hook::enqueue(MainThreadCmd::SetClockMsPerMinute(ms));
            }
            Action::TogglePauseClock => {
                self.time_paused = !self.time_paused;
                if !hook::enqueue(MainThreadCmd::SetClockPaused(self.time_paused)) {
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    let _ = trainer::direct_set_clock_paused(base, &self.rvas, self.time_paused);
                }
                self.push_toast(
                    "",
                    "",
                    if self.time_paused { "World clock paused." } else { "World clock resumed." },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleSyncClock => {
                self.time_sync_system = !self.time_sync_system;
                if self.time_sync_system {
                    let (h, m, s) = local_hms();
                    self.time_hour = h;
                    self.time_minute = m;
                    self.last_clock_sync = Instant::now();
                    self.push_live_clock_time(h, m, s);
                    self.push_toast("", "", &format!("Synced Metro sky to local time ({h:02}:{m:02})."), Duration::from_secs(3), false);
                }
            }

            // --- Object Spooner (Schema v5 LIVE!) ---
            Action::ToggleSpoonerMode => {
                self.spooner_mode = !self.spooner_mode;
                self.sync_hook_loops();
                self.sync_bridge();
                self.push_toast(
                    "Object Spooner",
                    if self.spooner_mode { "ON" } else { "OFF" },
                    if self.spooner_mode {
                        "Spooner HUD active. Close menu: IJKL Move, UO Height, NM Yaw, DEL Delete."
                    } else {
                        "Spooner HUD & hotkeys disabled."
                    },
                    Duration::from_secs(5),
                    self.spooner_mode,
                );
            }
            Action::ScanLiveProps => {
                self.rescan_live_props(false);
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::ClearPropSearch => {
                self.prop_search.clear();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::SpoonerTrackLastVehicle => {
                if hook::enqueue(MainThreadCmd::SpoonerTrackLastVehicle) {
                    self.push_toast("Object Spooner", "Vehicle Added", "Added current/last vehicle to Spooner", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerRotatePitch => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerRotate3D {
                    dpitch_deg: step_dir as f32 * 15.0,
                    droll_deg: 0.0,
                    dyaw_deg: 0.0,
                });
            }
            Action::SpoonerRotateRoll => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerRotate3D {
                    dpitch_deg: 0.0,
                    droll_deg: step_dir as f32 * 15.0,
                    dyaw_deg: 0.0,
                });
            }
            Action::SpoonerCloneSelected => {
                if hook::enqueue(MainThreadCmd::SpoonerCloneSelected) {
                    self.push_toast("Object Spooner", "Cloned", "Duplicated selected entity", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerToggleAttach => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerToggleAttachPlayer);
                self.sync_hook_loops();
            }
            Action::LoadSpoonerScene(idx) => {
                if let Some(name) = self.spooner_scenes.get(idx).cloned()
                    && let Some(scene) = trainer::load_spooner_scene(&self.stuff_dir, &name)
                {
                    let n = scene.entities.len();
                    for ent in scene.entities {
                        match ent.kind {
                            1 => {
                                let _ = hook::enqueue(MainThreadCmd::SpawnVehicleHash64 {
                                    hash64: ent.hash64,
                                    keep_prev: true,
                                    warp_inside: false,
                                });
                            }
                            2 => {
                                let _ = hook::enqueue(MainThreadCmd::SpawnPed {
                                    hash64: ent.hash64,
                                    bodyguard: ent.invincible,
                                    add_to_spooner: true,
                                });
                            }
                            _ => {
                                let _ = hook::enqueue(MainThreadCmd::SpoonerSpawnPlacedProp {
                                    hash64: ent.hash64,
                                    pos: ent.pos,
                                    right: ent.right,
                                    forward: ent.forward,
                                    up: ent.up,
                                    frozen: ent.frozen,
                                    invincible: ent.invincible,
                                    attach_target: ent.attach_target,
                                    attach_bone: ent.attach_bone,
                                    attach_offset: ent.attach_offset,
                                    attach_rot: ent.attach_rot,
                                    alpha: ent.alpha,
                                    scale: ent.scale,
                                    collision: ent.collision,
                                });
                            }
                        }
                    }
                    self.push_toast("Object Spooner", "Scene Loaded", &format!("Spawning {n} entities from \"{}\"", scene.name), Duration::from_secs(4), true);
                }
            }
            Action::ToggleMoonGravity => {
                self.moon_gravity = !self.moon_gravity;
                self.world_gravity = if self.moon_gravity { 0.25 } else { 1.0 };
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetWorldGravity(self.world_gravity)) {
                    let _ = trainer::direct_set_world_gravity(base, &self.rvas, self.world_gravity);
                }
                self.push_toast(
                    "World Physics",
                    if self.moon_gravity { "Moon Gravity ON" } else { "Earth Gravity" },
                    &format!("Gravity scale = {:.2}x", self.world_gravity),
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::AdjustWorldGravity => {
                self.world_gravity = ((self.world_gravity + step_dir as f32 * 0.10) * 10.0).round() / 10.0;
                self.world_gravity = self.world_gravity.clamp(0.05, 2.50);
                self.moon_gravity = self.world_gravity < 0.5;
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetWorldGravity(self.world_gravity)) {
                    let _ = trainer::direct_set_world_gravity(base, &self.rvas, self.world_gravity);
                }
            }
            Action::ResetWorldGravity => {
                self.moon_gravity = false;
                self.world_gravity = 1.0;
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetWorldGravity(1.0)) {
                    let _ = trainer::direct_set_world_gravity(base, &self.rvas, 1.0);
                }
                self.push_toast("World Physics", "Gravity Reset", "Restored 1.00x Earth gravity (9.8 m/s^2).", Duration::from_secs(3), false);
            }
            Action::ClearNearbyVehicles => {
                if hook::enqueue(MainThreadCmd::ClearArea { vehicles: true, peds: false, props: false, radius: 80.0 }) {
                    self.push_toast("Clear Area", "Vehicles Cleared", "Cleared nearby NPC vehicles within 80m", Duration::from_secs(3), true);
                }
            }
            Action::ClearNearbyPeds => {
                if hook::enqueue(MainThreadCmd::ClearArea { vehicles: false, peds: true, props: false, radius: 80.0 }) {
                    self.push_toast("Clear Area", "Peds Cleared", "Cleared nearby NPC peds within 80m", Duration::from_secs(3), true);
                }
            }
            Action::ClearNearbyProps => {
                if hook::enqueue(MainThreadCmd::ClearArea { vehicles: false, peds: false, props: true, radius: 50.0 }) {
                    self.push_toast("Clear Area", "Props Cleared", "Cleared nearby dynamic props within 50m", Duration::from_secs(3), true);
                }
            }
            Action::ClearAreaAll => {
                if hook::enqueue(MainThreadCmd::ClearArea { vehicles: true, peds: true, props: true, radius: 80.0 }) {
                    self.push_toast("Clear Area", "Area Cleared", "Cleared nearby NPC vehicles, peds & props", Duration::from_secs(3), true);
                }
            }
            Action::ExplodeNearbyVehicles => {
                if hook::enqueue(MainThreadCmd::ExplodeNearbyVehicles { radius: 65.0 }) {
                    self.push_toast("World Chaos", "BOOM", "Exploded nearby NPC vehicles within 65m", Duration::from_secs(3), true);
                }
            }
            Action::LaunchNearbyPeds => {
                if hook::enqueue(MainThreadCmd::LaunchNearbyPeds { radius: 45.0 }) {
                    self.push_toast("World Chaos", "Launch", "Launched nearby Sandbox NPCs skyward", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerSpawn(idx) => {
                if let Some(p) = self.live_props.get(idx).cloned() {
                    self.execute(Action::SpoonerSpawnLiveProp(idx), 0);
                    let _ = p;
                } else {
                    self.rescan_live_props(false);
                }
            }
            Action::SpoonerSpawnLiveProp(idx) => {
                if let Some(p) = self.live_props.get(idx).cloned() {
                    if hook::enqueue(MainThreadCmd::SpoonerSpawnProp {
                        hash64: p.hash64,
                        dynamic: self.spooner_dynamic,
                        invincible: self.spooner_invincible,
                    }) {
                        self.push_toast(
                            "Object Spooner",
                            "Streaming Prop",
                            &format!("Placing {} (0x{:016X}) 3.8m ahead", p.name, p.hash64),
                            Duration::from_secs(3),
                            true,
                        );
                    } else {
                        self.push_toast("Object Spooner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                    }
                }
            }
            Action::SpoonerGrabNearest => {
                if hook::enqueue(MainThreadCmd::SpoonerGrabNearest) {
                    self.push_toast("Object Spooner", "Grab Prop", "Selected nearest CObject* from g_ObjectPool.", Duration::from_secs(3), false);
                } else {
                    self.push_toast("Object Spooner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::SpoonerGrabAimed => {
                if hook::enqueue(MainThreadCmd::SpoonerGrabAimed) {
                    self.push_toast("Object Spooner", "Crosshair Picker", "Picked aimed entity along 3D camera ray", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Object Spooner", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::SpoonerSelectProp => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerSelectDelta(step_dir));
            }
            Action::SpoonerNudgeX => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNudge { dx: step_dir as f32 * 0.5, dy: 0.0, dz: 0.0, dyaw_deg: 0.0 });
            }
            Action::SpoonerNudgeY => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNudge { dx: 0.0, dy: step_dir as f32 * 0.5, dz: 0.0, dyaw_deg: 0.0 });
            }
            Action::SpoonerNudgeZ => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNudge { dx: 0.0, dy: 0.0, dz: step_dir as f32 * 0.5, dyaw_deg: 0.0 });
            }
            Action::SpoonerRotateYaw => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNudge { dx: 0.0, dy: 0.0, dz: 0.0, dyaw_deg: step_dir as f32 * 15.0 });
            }
            Action::SpoonerToggleFreeze => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerToggleFreeze);
            }
            Action::SpoonerToggleGod => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerToggleGod);
            }
            Action::SpoonerDeleteSelected => {
                if hook::enqueue(MainThreadCmd::SpoonerDeleteSelected) {
                    self.push_toast("Object Spooner", "Deleted", "Removed selected prop via DestroyEntity.", Duration::from_secs(3), false);
                }
            }
            Action::SpoonerClearAll => {
                if hook::enqueue(MainThreadCmd::SpoonerClearAll) {
                    self.push_toast("Object Spooner", "Cleared", "Deleted all spawned Spooner props.", Duration::from_secs(3), true);
                }
            }
            Action::ToggleSpoonerDynamic => self.spooner_dynamic = !self.spooner_dynamic,
            Action::ToggleSpoonerInvincible => self.spooner_invincible = !self.spooner_invincible,
            Action::ToggleSpoonerBox => self.spooner_box = !self.spooner_box,
            Action::TriggerExplosionAhead => {
                let (tag, name) = EXPLOSION_TAGS[self.explosion_tag_idx % EXPLOSION_TAGS.len()];
                if hook::enqueue(MainThreadCmd::SpawnExplosionAhead { tag }) {
                    self.push_toast("World", "BOOM", &format!("Detonated {name} 16m ahead via AddExplosion"), Duration::from_secs(3), true);
                } else {
                    self.push_toast("World", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }

            // --- LIVE Vision Hax / HUD / Engine ---
            Action::SelectVisionPreset(idx) => {
                self.cfg.vision_preset = idx.min(VISION_PRESETS.len() - 1);
                self.sync_bridge();
                let name = VISION_PRESETS[self.cfg.vision_preset].0;
                self.push_toast("Vision Hax", "Filter", name, Duration::from_secs(3), false);
            }
            Action::AdjustVisionStrength => {
                self.cfg.vision_strength = ((self.cfg.vision_strength + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.cfg.vision_strength = self.cfg.vision_strength.clamp(0.10, 1.00);
                self.sync_bridge();
            }
            Action::AdjustVisionExposure => {
                self.cfg.vision_exposure = ((self.cfg.vision_exposure + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.cfg.vision_exposure = self.cfg.vision_exposure.clamp(-1.00, 1.50);
                self.sync_bridge();
            }
            Action::AdjustVisionContrast => {
                self.cfg.vision_contrast = ((self.cfg.vision_contrast + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.cfg.vision_contrast = self.cfg.vision_contrast.clamp(0.50, 2.00);
                self.sync_bridge();
            }
            Action::AdjustVisionSaturation => {
                self.cfg.vision_saturation = ((self.cfg.vision_saturation + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.cfg.vision_saturation = self.cfg.vision_saturation.clamp(0.00, 2.00);
                self.sync_bridge();
            }
            Action::ResetVisionGrading => {
                self.cfg.vision_preset = 0;
                self.cfg.vision_strength = 0.75;
                self.cfg.vision_exposure = 0.0;
                self.cfg.vision_contrast = 1.0;
                self.cfg.vision_saturation = 1.0;
                self.sync_bridge();
                self.push_toast("Vision Hax", "Post-FX Reset", "Restored stock 0.00 ms bypass.", Duration::from_secs(3), false);
            }
            Action::ToggleDisplayFps => {
                self.cfg.display_fps = !self.cfg.display_fps;
                self.sync_bridge();
            }
            Action::ToggleProfiler => {
                self.cfg.profiler = !self.cfg.profiler;
                self.sync_bridge();
                if self.cfg.profiler {
                    self.push_toast("Profiler", "On", "Writing GotTwoApples\\profile.log every 5 seconds.", Duration::from_secs(4), false);
                }
            }
            Action::ToggleProfilerOnScreen => {
                self.cfg.profiler_on_screen = !self.cfg.profiler_on_screen;
                self.sync_bridge();
            }
            Action::ToggleDisplayTelemetry => {
                self.cfg.display_telemetry = !self.cfg.display_telemetry;
                self.sync_bridge();
            }
            Action::ToggleDisplayClock => {
                self.cfg.display_clock = !self.cfg.display_clock;
                self.sync_bridge();
            }
            Action::ToggleAnalogueClock => {
                self.cfg.display_analogue_clock = !self.cfg.display_analogue_clock;
                self.sync_bridge();
            }
            Action::ToggleDisplaySpeedo => {
                self.cfg.display_speedo = !self.cfg.display_speedo;
                self.sync_bridge();
            }
            Action::ToggleSpeedoKph => {
                self.cfg.speedo_kph = !self.cfg.speedo_kph;
            }
            Action::ToggleCompass => {
                self.cfg.display_compass = !self.cfg.display_compass;
                self.sync_bridge();
            }
            Action::ToggleDisplayXyzh => {
                self.cfg.display_xyzh = !self.cfg.display_xyzh;
                self.sync_bridge();
            }
            Action::ToggleClock24h => self.cfg.clock_24h = !self.cfg.clock_24h,
            Action::ToggleCinematicBars => {
                self.cfg.cinematic_bars = !self.cfg.cinematic_bars;
                self.sync_bridge();
            }
            Action::CycleCrosshair => {
                self.cfg.crosshair_style = ((self.cfg.crosshair_style as i32 + step_dir)
                    .rem_euclid(CROSSHAIR_STYLES.len() as i32))
                    as usize;
                self.sync_bridge();
            }
            Action::ToggleShowNotifications => {
                self.cfg.show_notifications = !self.cfg.show_notifications;
                if !self.cfg.show_notifications {
                    self.toasts.clear();
                }
                self.sync_bridge();
            }
            Action::ToggleStartupToast => {
                self.cfg.startup_toast = !self.cfg.startup_toast;
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "HUD Options",
                    if self.cfg.startup_toast {
                        "Startup Toast ON"
                    } else {
                        "Startup Toast OFF"
                    },
                    if self.cfg.startup_toast {
                        "Will show the welcome load toast on next launch."
                    } else {
                        "Zero frame-0 overlay submit on next launch (ideal for Frame Gen / Smooth Motion)"
                    },
                    Duration::from_secs(3),
                    !self.cfg.startup_toast,
                );
            }
            Action::FixWorldPrompts => {
                self.player_ignored = false;
                self.player_no_witnesses = false;
                self.player_no_open_carry_panic = false;
                self.disable_all_npcs = false;
                self.freeze_world_photo = false;
                if self.ped_density < 0.05 {
                    self.ped_density = 1.0;
                    self.decrease_peds = false;
                    self.cfg.disable_all_npcs = false;
                    self.cfg.ped_density = 1.0;
                }
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::FixWorldPrompts);
                let active_m = hook::wave5_status().active_mission_hash;
                if active_m != 0 {
                    self.push_toast(
                        "World Prompts",
                        "Active Mission Lock",
                        &format!(
                            "Prompts restored. Active mission (0x{active_m:08X}) blocks ambient store robberies — use Mission Launcher -> Quit Active Mission."
                        ),
                        Duration::from_secs(6),
                        true,
                    );
                } else {
                    self.push_toast(
                        "World Prompts",
                        "Prompts Restored",
                        "Re-enabled Greet/Taunt/World prompts, cleared stuck tasks & disabled Ignore/Witness/Freeze flags",
                        Duration::from_secs(4),
                        true,
                    );
                }
            }
            Action::ReloadPlugins => {
                let (ok, err) = crate::plugins::reload_plugins();
                if matches!(self.current_sub, SubmenuId::PluginCustom(_)) {
                    self.current_sub = SubmenuId::Plugins;
                    self.current_op = 0;
                    self.clamp_selection(true);
                }
                let body = if err == 0 {
                    format!("Loaded {ok} native plugin(s) from GotTwoApples/plugins/")
                } else {
                    format!("Loaded {ok} plugin(s) with {err} error(s) — check GotTwoApples/plugins.log.")
                };
                self.push_toast(
                    "Plugins",
                    "Reload Complete",
                    &body,
                    Duration::from_secs(4),
                    ok > 0 && err == 0,
                );
            }
            Action::UnloadAllPlugins => {
                crate::plugins::unload_all_plugins();
                if matches!(self.current_sub, SubmenuId::PluginCustom(_)) {
                    self.current_sub = SubmenuId::Plugins;
                    self.current_op = 0;
                    self.clamp_selection(true);
                }
                self.push_toast(
                    "Plugins",
                    "Unloaded",
                    "Shut down and unloaded all native DLL plugins cleanly",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::PluginInvokeItem(item_id) => {
                let _ = crate::plugins::invoke_item(item_id, step_dir);
                for (title, sub, body) in crate::plugins::drain_notifications() {
                    self.push_toast(&title, &sub, &body, Duration::from_secs(4), true);
                }
            }
            Action::CycleControllerGlyphs => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.cfg.controller_glyphs =
                    ((self.cfg.controller_glyphs as i32 + d).rem_euclid(3)) as u8;
                let _ = self.cfg.save(&self.stuff_dir);
                self.dirty = true;
            }
            Action::SaveStartupPreset => {
                let preset = self.capture_startup_preset();
                match preset.save(&self.stuff_dir) {
                    Ok(_) => self.push_toast(
                        "Startup Preset",
                        "Preset Saved",
                        &format!(
                            "Saved LOD {:.2}x, Ped {:.2}x, Traffic {:.2}x & safe cheats to startup_preset.ini",
                            preset.lod_scale, preset.ped_density, preset.veh_density
                        ),
                        Duration::from_secs(4),
                        true,
                    ),
                    Err(e) => self.push_toast(
                        "Startup Preset",
                        "Save Error",
                        &format!("Failed to write startup_preset.ini: {e}"),
                        Duration::from_secs(4),
                        false,
                    ),
                }
            }
            Action::LoadStartupPreset => {
                if let Some(preset) = StartupPreset::load(&self.stuff_dir) {
                    self.apply_startup_preset(&preset, false);
                } else {
                    self.push_toast(
                        "Startup Preset",
                        "No Saved Preset",
                        "Choose 'Save Current Preset for Next Start' first to create startup_preset.ini.",
                        Duration::from_secs(4),
                        false,
                    );
                }
            }
            Action::ToggleStartupPresetAutoApply => {
                self.cfg.startup_preset_auto_apply = !self.cfg.startup_preset_auto_apply;
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "Startup Preset",
                    if self.cfg.startup_preset_auto_apply {
                        "Auto-Apply ON"
                    } else {
                        "Auto-Apply OFF"
                    },
                    if self.cfg.startup_preset_auto_apply {
                        "Saved startup_preset.ini will auto-apply once gameplay loads"
                    } else {
                        "Startup preset will only apply when loaded manually."
                    },
                    Duration::from_secs(3),
                    self.cfg.startup_preset_auto_apply,
                );
            }
            Action::ClearStartupPreset => {
                let removed = StartupPreset::clear(&self.stuff_dir);
                self.push_toast(
                    "Startup Preset",
                    if removed { "Preset Cleared" } else { "Nothing Saved" },
                    if removed {
                        "Deleted GotTwoApples/startup_preset.ini cleanly."
                    } else {
                        "No startup_preset.ini was present."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleDisableVehTracker => {
                self.disable_veh_tracker = !self.disable_veh_tracker;
                let _ = hook::enqueue(MainThreadCmd::SetDisableVehicleTracker(
                    self.disable_veh_tracker,
                ));
                self.sync_hook_loops();
                self.push_toast(
                    "Vehicle Tracker",
                    if self.disable_veh_tracker {
                        "Auto-Disable ON"
                    } else {
                        "Auto-Disable OFF"
                    },
                    if self.disable_veh_tracker {
                        "Tracked vehicles will automatically have trackers stripped & jammed (sellable)"
                    } else {
                        "Auto tracker removal disabled."
                    },
                    Duration::from_secs(3),
                    self.disable_veh_tracker,
                );
            }
            Action::DisableCurrentVehTracker => {
                let _ = hook::enqueue(MainThreadCmd::DisableCurrentOrNearestVehTracker);
                self.push_toast(
                    "Vehicle Tracker",
                    "Tracker Disabled",
                    "Stripped tracker mod & jammed active countdown on current/nearest vehicle (sellable)",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::CycleInventoryCategory => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                let n = self.inventory_categories.len().max(1) as i32;
                self.inventory_category_idx =
                    ((self.inventory_category_idx as i32 + d).rem_euclid(n)) as usize;
                self.rebuild_inventory_filter();
                self.clamp_selection(true);
            }
            Action::ClearInventorySearch => {
                self.inventory_search.clear();
                self.rebuild_inventory_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::CycleInventoryQuantity => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                let n = INVENTORY_QTY_PRESETS.len() as i32;
                self.inventory_qty_idx =
                    ((self.inventory_qty_idx as i32 + d).rem_euclid(n)) as usize;
            }
            Action::GiveCatalogInventoryItem(idx) => {
                let qty = INVENTORY_QTY_PRESETS[self.inventory_qty_idx % INVENTORY_QTY_PRESETS.len()];
                if let Some(it) = self.inventory_catalog.get(idx).cloned() {
                    let _ = hook::enqueue(MainThreadCmd::GiveInventoryItem {
                        item_hash32: it.item_hash,
                        quantity: qty,
                    });
                    self.push_toast(
                        "Inventory",
                        "Item Granted",
                        &format!("Added x{qty} {} to inventory", it.name),
                        Duration::from_secs(2),
                        true,
                    );
                }
            }
            Action::GiveInventoryBuffsPack => {
                let mut pack: Vec<(u32, u32)> = self
                    .inventory_catalog
                    .iter()
                    .filter(|it| {
                        let c = it.category.to_ascii_lowercase();
                        c.contains("medical") || c.contains("buff")
                    })
                    .take(12)
                    .map(|it| (it.item_hash, it.default_qty.clamp(1, 10)))
                    .collect();
                for it in self.inventory_catalog.iter().filter(|it| {
                    let c = it.category.to_ascii_lowercase();
                    c.contains("drink") || c.contains("food")
                }).take(4) {
                    pack.push((it.item_hash, 5));
                }
                let cnt = pack.len();
                if cnt > 0 {
                    for (item_hash32, quantity) in pack {
                        let _ = hook::enqueue(MainThreadCmd::GiveInventoryItem {
                            item_hash32,
                            quantity,
                        });
                    }
                    self.push_toast(
                        "Inventory",
                        "Buffs & Meds Pack",
                        &format!("Granted {cnt} medical kits, stimulants, buffs & supplies"),
                        Duration::from_secs(3),
                        true,
                    );
                } else {
                    self.push_toast(
                        "Inventory",
                        "Catalog Empty",
                        "Ensure GotTwoApples/names.json (Schema v5) is loaded (Ctrl+F7).",
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            Action::GiveInventoryToolsKit => {
                let kit: Vec<(u32, u32)> = self
                    .inventory_catalog
                    .iter()
                    .filter(|it| {
                        let c = it.category.to_ascii_lowercase();
                        c.contains("tool") || c.contains("heist")
                    })
                    .take(24)
                    .map(|it| (it.item_hash, it.default_qty.clamp(1, 3)))
                    .collect();
                let cnt = kit.len();
                if cnt > 0 {
                    for (item_hash32, quantity) in kit {
                        let _ = hook::enqueue(MainThreadCmd::GiveInventoryItem {
                            item_hash32,
                            quantity,
                        });
                    }
                    self.push_toast(
                        "Inventory",
                        "Tools & Heist Kit",
                        &format!("Granted {cnt} heist tools, jammers, lockpicks & gear"),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::GiveInventoryCurrentCategory => {
                let qty = INVENTORY_QTY_PRESETS[self.inventory_qty_idx % INVENTORY_QTY_PRESETS.len()];
                let batch: Vec<(u32, u32)> = self
                    .filtered_inventory_indices
                    .iter()
                    .take(48)
                    .filter_map(|&idx| self.inventory_catalog.get(idx))
                    .map(|it| (it.item_hash, qty))
                    .collect();
                let cnt = batch.len();
                if cnt > 0 {
                    for (item_hash32, quantity) in batch {
                        let _ = hook::enqueue(MainThreadCmd::GiveInventoryItem {
                            item_hash32,
                            quantity,
                        });
                    }
                    self.push_toast(
                        "Inventory",
                        "Batch Granted",
                        &format!("Granted {cnt} items (x{qty} each) directly to inventory"),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::CycleWardrobeGenderFilter => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.wardrobe_gender_filter_idx =
                    ((self.wardrobe_gender_filter_idx as i32 + d).rem_euclid(5)) as usize;
                let _ = hook::enqueue(MainThreadCmd::RefreshActivePedMetaType);
                self.rebuild_wardrobe_item_filter();
                self.clamp_selection(true);
            }
            Action::CycleOutfitGenderFilter => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.outfit_gender_filter_idx =
                    ((self.outfit_gender_filter_idx as i32 + d).rem_euclid(5)) as usize;
                let _ = hook::enqueue(MainThreadCmd::RefreshActivePedMetaType);
                self.rebuild_outfit_filter();
                self.clamp_selection(true);
            }
            Action::ToggleWardrobeGroomingOnly => {
                self.wardrobe_grooming_only = !self.wardrobe_grooming_only;
                if self.wardrobe_grooming_only {
                    self.wardrobe_item_slot_idx = 0;
                }
                self.rebuild_wardrobe_item_filter();
                self.clamp_selection(true);
            }
            Action::ToggleWardrobeStackMode => {
                self.wardrobe_stack_mode = !self.wardrobe_stack_mode;
                hook::set_metaped_stack_mode(self.wardrobe_stack_mode);
                let _ = hook::enqueue(MainThreadCmd::SetMetaPedStackMode(self.wardrobe_stack_mode));
                self.push_toast(
                    "Wardrobe",
                    if self.wardrobe_stack_mode {
                        "Stack Mode ON"
                    } else {
                        "Stack Mode OFF"
                    },
                    if self.wardrobe_stack_mode {
                        "Single accessories & clothing merge into worn attire without wiping existing layers"
                    } else {
                        "Single items now use full replacement mode."
                    },
                    Duration::from_secs(3),
                    self.wardrobe_stack_mode,
                );
            }
            Action::ToggleVehGhostPreview => {
                self.veh_ghost_preview = !self.veh_ghost_preview;
                if self.veh_ghost_preview {
                    self.sync_ghost_vehicle_preview();
                } else {
                    self.clear_ghost_vehicle_preview();
                }
                self.push_toast(
                    "Vehicle Spawner",
                    if self.veh_ghost_preview {
                        "3D Ghost Preview ON"
                    } else {
                        "3D Ghost Preview OFF"
                    },
                    if self.veh_ghost_preview {
                        "Hover any vehicle for 350ms to preview a spinning translucent 3D ghost ahead"
                    } else {
                        "3D ghost preview disabled & despawned cleanly."
                    },
                    Duration::from_secs(3),
                    self.veh_ghost_preview,
                );
            }
            Action::ToggleShowInstructional => self.cfg.show_instructional = !self.cfg.show_instructional,
            Action::ToggleShowDescriptionBar => self.cfg.show_description_bar = !self.cfg.show_description_bar,

            // --- Funny DirectX 12 / Metro Quirks ---
            Action::QuirkVice1986Mode => {
                self.cfg.vision_preset = 3; // Vice 80s Neon
                self.cfg.vision_strength = 0.88;
                if let Some(theme) = THEMES.get(2) {
                    self.cfg.apply_theme(theme); // Metro City Sunset
                }
                self.sync_bridge();
                self.push_toast(
                    "Metro City 1986",
                    "Flash FM",
                    "Welcome back to 1986. Pastel suit sold separately.",
                    Duration::from_secs(6),
                    true,
                );
            }
            Action::QuirkPanicButton => {
                self.player_wanted_level = 0;
                let _ = hook::enqueue(MainThreadCmd::SetWantedLevel(0));
                let _ = hook::enqueue(MainThreadCmd::ReplenishAndRepair);
                self.sync_bridge();
                self.push_toast(
                    "Panic Button",
                    "Clean Record",
                    "Zero stars, full health. Totally innocent Metro citizens.",
                    Duration::from_secs(5),
                    true,
                );
            }
            Action::SaveOverlayScreenshot => {
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let name = format!("shot_{ts}.png");
                let path = self.stuff_dir.join("Screenshots").join(&name);
                crate::gpu::request_composited_png(path);
                self.push_toast(
                    "Screenshot",
                    "Saved PNG",
                    &format!("Captured GotTwoApples/Screenshots/{name}"),
                    Duration::from_secs(4),
                    true,
                );
            }
            Action::CycleFpsCap => {
                self.cfg.fps_cap_idx = ((self.cfg.fps_cap_idx as i32 + step_dir)
                    .rem_euclid(FPS_CAPS.len() as i32)) as usize;
                self.sync_bridge();
            }
            Action::HotReloadAll => self.hot_reload_all(),
            Action::ToggleMainHook => {
                if hook::is_installed() {
                    let _ = hook::uninstall();
                    self.push_toast("Main-Thread Hook", "Uninstalled", "Restored exact original CALL rel32 bytes.", Duration::from_secs(3), false);
                } else {
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    match hook::install(base, &self.rvas) {
                        Ok(()) => self.push_toast("Main-Thread Hook", "Active", "Installed 5-byte CALL rel32 dispatcher", Duration::from_secs(4), true),
                        Err(e) => {
                            self.push_toast("Main-Thread Hook", "Status", e, Duration::from_secs(4), false);
                        }
                    }
                }
            }
            Action::UnlockBuiltinCheats => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                match trainer::detach_last_spawned_vehicle(base, &self.rvas) {
                    Ok(()) => self.push_toast("", "", "Detached previous spawned vehicle handle (next spawn won't despawn it).", Duration::from_secs(4), true),
                    Err(e) => self.push_toast("GotTwoApples", "Status", e, Duration::from_secs(3), false),
                }
            }
            Action::ScanCycleType => {
                self.scanner.scan_type = match self.scanner.scan_type {
                    ScanType::Float32 => ScanType::Int32,
                    ScanType::Int32 => ScanType::Float32,
                };
            }
            Action::ScanAdjustTarget => match self.scanner.scan_type {
                ScanType::Float32 => {
                    self.scanner.target_float = (self.scanner.target_float + step_dir as f32 * 5.0).clamp(-100_000.0, 100_000.0);
                }
                ScanType::Int32 => {
                    self.scanner.target_int = self.scanner.target_int.saturating_add(step_dir);
                }
            },
            Action::ScanFirst => {
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                self.scanner.first_scan(base);
                let msg = self.scanner.last_status.clone();
                self.push_toast("Memory Scanner", "First Scan", &msg, Duration::from_secs(3), false);
            }
            Action::ScanRefine(f) => {
                self.scanner.refine(f);
                let msg = self.scanner.last_status.clone();
                self.push_toast("Memory Scanner", "Next Scan", &msg, Duration::from_secs(3), false);
            }
            Action::ScanWriteHit(idx) => {
                if self.scanner.write_hit_target(idx) {
                    self.push_toast("Memory Scanner", "Write", "Wrote target value to guest address.", Duration::from_secs(3), true);
                } else {
                    self.push_toast("Memory Scanner", "Write Blocked", "Address no longer writable.", Duration::from_secs(3), false);
                }
            }
            Action::ScanClear => {
                self.scanner.hits.clear();
                self.scanner.last_status = "Cleared scan results.".into();
            }
            Action::AdjustPedDensity => {
                self.ped_density = ((self.ped_density + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.ped_density = self.ped_density.clamp(0.0, 3.0);
                self.decrease_peds = self.ped_density < 0.5;
                if self.ped_density > 0.01 && self.disable_all_npcs {
                    self.disable_all_npcs = false;
                    self.sync_hook_loops();
                }
                self.cfg.disable_all_npcs = self.disable_all_npcs;
                self.cfg.ped_density = self.ped_density;
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetPedDensity(self.ped_density)) {
                    let _ = trainer::direct_set_ped_density(base, &self.rvas, self.ped_density);
                }
            }
            Action::AdjustVehDensity => {
                self.veh_density = ((self.veh_density + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.veh_density = self.veh_density.clamp(0.0, 3.0);
                self.decrease_vehs = self.veh_density < 0.5;
                if self.veh_density > 0.01 && self.disable_all_traffic {
                    self.disable_all_traffic = false;
                    self.sync_hook_loops();
                }
                self.cfg.disable_all_traffic = self.disable_all_traffic;
                self.cfg.veh_density = self.veh_density;
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetVehDensity(self.veh_density)) {
                    let _ = trainer::direct_set_veh_density(base, &self.rvas, self.veh_density);
                }
            }
            Action::ToggleJumpAround => {
                self.jump_around = !self.jump_around;
                self.sync_hook_loops();
                self.push_toast(
                    "",
                    "",
                    if self.jump_around {
                        "Jump-Around Mode ON — Lowrider hydraulics engaged"
                    } else {
                        "Jump-Around Mode OFF."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleMeteorShower => {
                self.meteor_shower = !self.meteor_shower;
                self.sync_hook_loops();
                self.push_toast(
                    "Metro Weather Alert",
                    if self.meteor_shower { "METEOR SHOWER ON" } else { "METEOR SHOWER OFF" },
                    if self.meteor_shower {
                        "Raining fiery sky impacts around you via AddExplosion. (God Mode recommended)"
                    } else {
                        "Skies cleared over Metro City."
                    },
                    Duration::from_secs(4),
                    self.meteor_shower,
                );
            }

            // --- Schema v8.0 Survival & Cores, Vehicle Fuel/Lights/Mods & Weapon Maintenance ---
            Action::ReplenishAllCores => {
                if hook::enqueue(MainThreadCmd::ReplenishAllCores) {
                    self.push_toast("Survival & Cores", "Cores & Special", "Replenished Health, Armor, Cores, Metabolism, Stamina & Special Ability", Duration::from_secs(4), true);
                } else {
                    self.push_toast("Survival & Cores", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::CleanPedDamage => {
                if hook::enqueue(MainThreadCmd::CleanPedDamage) {
                    self.push_toast("Survival & Cores", "Clean Ped", "Cleared blood splatters, mud & wound decals", Duration::from_secs(3), true);
                }
            }
            Action::ClearBountyAndHeat => {
                self.player_wanted_level = 0;
                if hook::enqueue(MainThreadCmd::ClearBountyAndHeat) {
                    self.push_toast("Regional Heat", "Clean Slate", "Cleared global bounty, HasBounty flag & active stars", Duration::from_secs(4), true);
                }
            }
            Action::ToggleInfCoresSpecial => {
                self.player_inf_cores_special = !self.player_inf_cores_special;
                self.sync_hook_loops();
                if self.player_inf_cores_special {
                    let _ = hook::enqueue(MainThreadCmd::ReplenishAllCores);
                }
                self.push_toast("Survival & Cores", "Infinite Cores & Special", if self.player_inf_cores_special { "Survival cores, stamina & special bar locked at 100%" } else { "Infinite cores loop OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleNoWitnesses => {
                self.player_no_witnesses = !self.player_no_witnesses;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag: 380, enable: self.player_no_witnesses });
                self.push_toast("Heat Shield", if self.player_no_witnesses { "No Witnesses ON" } else { "No Witnesses OFF" }, if self.player_no_witnesses { "Nearby NPCs marked CantWitnessCrimes (PCF 113) + auto-intimidate" } else { "NPC witness reporting restored." }, Duration::from_secs(4), false);
            }
            Action::ToggleOneShotNpcs => {
                self.player_one_shot_npcs = !self.player_one_shot_npcs;
                self.sync_hook_loops();
                self.push_toast("Combat Hax", "One-Shot Enemies", if self.player_one_shot_npcs { "Nearby NPCs tagged PCF_OneShotWillKillPed (106)" } else { "One-Shot Enemies OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleNeverDrown => {
                self.player_never_drown = !self.player_never_drown;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag: 211, enable: !self.player_never_drown });
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag: 213, enable: !self.player_never_drown });
                self.push_toast("Survival & Cores", "Never Drown", if self.player_never_drown { "Infinite underwater breath (PCF 211 & 213 cleared)" } else { "Normal drowning restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleBulletproofInVeh => {
                self.player_bulletproof_in_veh = !self.player_bulletproof_in_veh;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag: 216, enable: !self.player_bulletproof_in_veh });
                self.push_toast("Survival & Cores", "Bulletproof In Car", if self.player_bulletproof_in_veh { "PCF_CanBeShotInVehicle (216) cleared — protected inside vehicles" } else { "Normal vehicle vulnerability restored." }, Duration::from_secs(3), false);
            }
            Action::TogglePedConfigFlag(flag) => {
                let (state_ref, invert, label) = match flag {
                    72 => (&mut self.player_leave_engine_on, false, "Keep Engine On Exit"),
                    108 => (&mut self.player_no_auto_holster, false, "Disable Auto-Holster"),
                    242 => (&mut self.player_no_melee_ko, false, "No Melee Knockout"),
                    310 => (&mut self.player_keep_props, true, "Never Lose Hat / Props"),
                    123 => (&mut self.player_stealth_stance, false, "Force Stealth Stance"),
                    477 => (&mut self.player_zero_g_ragdoll, false, "Zero-G Ragdoll"),
                    _ => return,
                };
                *state_ref = !*state_ref;
                let on = *state_ref;
                let flag_val = if invert { !on } else { on };
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag, enable: flag_val });
                let msg = if on {
                    format!("Enabled (PCF {flag} = {flag_val})")
                } else {
                    format!("Disabled (PCF {flag} = {flag_val})")
                };
                self.push_toast("Sandbox Engine Ped Flags", label, &msg, Duration::from_secs(3), false);
            }
            Action::RefillVehicleFuel => {
                if hook::enqueue(MainThreadCmd::RefillVehicleFuel) {
                    self.push_toast("Sandbox Engine Fuel", "Tank Full (100%)", "Refilled main fuel float & all CVehicleFuelComp tanks", Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehInfFuel => {
                self.veh_inf_fuel = !self.veh_inf_fuel;
                self.sync_hook_loops();
                if self.veh_inf_fuel {
                    let _ = hook::enqueue(MainThreadCmd::RefillVehicleFuel);
                }
                self.push_toast("Sandbox Engine Fuel", "Infinite Fuel", if self.veh_inf_fuel { "Real-time vehicle fuel tanks locked at 100%" } else { "Normal fuel burn restored." }, Duration::from_secs(3), false);
            }
            Action::SuperWashVehicle => {
                self.veh_dirt_level = 0.0;
                if hook::enqueue(MainThreadCmd::SuperWashVehicle) {
                    self.push_toast("Apex Customs", "4-Layer Super Wash", "Wiped dirt, mud, blood & snow layers cleanly", Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehHeadlights => {
                self.veh_headlights = !self.veh_headlights;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleHeadlights(self.veh_headlights));
            }
            Action::ToggleVehHighBeams => {
                self.veh_high_beams = !self.veh_high_beams;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleHighBeams(self.veh_high_beams));
            }
            Action::ToggleVehAuxLights => {
                self.veh_aux_lights = !self.veh_aux_lights;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleAuxLights(self.veh_aux_lights));
            }
            Action::ToggleVehSiren => {
                self.veh_siren = !self.veh_siren;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleSiren(self.veh_siren));
                self.push_toast("Vehicle Lights", "Siren / Beacon", if self.veh_siren { "Emergency siren & beacon ON" } else { "Emergency siren OFF." }, Duration::from_secs(3), false);
            }
            Action::AdjustVehLightMult => {
                self.veh_light_mult = ((self.veh_light_mult + step_dir as f32 * 0.5) * 2.0).round() / 2.0;
                self.veh_light_mult = self.veh_light_mult.clamp(0.5, 10.0);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleLightMult(self.veh_light_mult));
            }
            Action::AdjustVehLightMode => {
                self.veh_light_mode = ((self.veh_light_mode as i32 + step_dir).rem_euclid(5)) as u32;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleLightMode(self.veh_light_mode));
            }
            Action::ToggleVehModBit(bit) => {
                let mask = 1u64 << bit;
                let next_on = (self.veh_mod_bits_mask & mask) == 0;
                if next_on {
                    self.veh_mod_bits_mask |= mask;
                } else {
                    self.veh_mod_bits_mask &= !mask;
                }
                let _ = hook::enqueue(MainThreadCmd::SetVehicleModBit { bit, enable: next_on });
                self.push_toast("Apex Customs", if next_on { "Mod Installed" } else { "Mod Removed" }, &format!("eVehicleModType bit #{bit} = {next_on}"), Duration::from_secs(3), next_on);
            }
            Action::AdjustVehSmokeR => {
                self.veh_smoke_rgb[0] = (self.veh_smoke_rgb[0] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.veh_mod_bits_mask |= 1u64 << 26;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTireSmokeRgb(self.veh_smoke_rgb));
            }
            Action::AdjustVehSmokeG => {
                self.veh_smoke_rgb[1] = (self.veh_smoke_rgb[1] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.veh_mod_bits_mask |= 1u64 << 26;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTireSmokeRgb(self.veh_smoke_rgb));
            }
            Action::AdjustVehSmokeB => {
                self.veh_smoke_rgb[2] = (self.veh_smoke_rgb[2] as i32 + step_dir * 5).clamp(0, 255) as u8;
                self.veh_mod_bits_mask |= 1u64 << 26;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTireSmokeRgb(self.veh_smoke_rgb));
            }
            Action::ToggleVehCarJump => {
                self.veh_car_jump = !self.veh_car_jump;
                self.sync_hook_loops();
                self.push_toast("Driving Hax", "Car Jump", if self.veh_car_jump { "Press Spacebar or RB while driving to bunny-hop" } else { "Car Jump OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehSuperBrake => {
                self.veh_super_brake = !self.veh_super_brake;
                self.sync_hook_loops();
                self.push_toast("Driving Hax", "Super Brake", if self.veh_super_brake { "Hold X while driving for instant stop" } else { "Super Brake OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehStickyTires => {
                self.veh_sticky_tires = !self.veh_sticky_tires;
                self.sync_hook_loops();
                self.push_toast("Driving Hax", "Sticky Tires", if self.veh_sticky_tires { "Extra road grip & downforce ON" } else { "Sticky Tires OFF." }, Duration::from_secs(3), false);
            }
            Action::VehicleHopNow => {
                let _ = hook::enqueue(MainThreadCmd::VehicleHopNow);
            }
            Action::VehicleInstantStop => {
                let _ = hook::enqueue(MainThreadCmd::VehicleInstantStop);
            }
            Action::ToggleNoWepDegradation => {
                self.wep_no_degradation = !self.wep_no_degradation;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetWeaponNeverDegrade(self.wep_no_degradation));
                if self.wep_no_degradation {
                    let _ = hook::enqueue(MainThreadCmd::CleanActiveWeapon);
                }
                self.push_toast("Armory", "No Weapon Wear", if self.wep_no_degradation { "Locked weapon wear OFF + PCF 294 + auto-clean active gun" } else { "Normal weapon wear restored." }, Duration::from_secs(4), false);
            }
            Action::CleanActiveWeapon => {
                if hook::enqueue(MainThreadCmd::CleanActiveWeapon) {
                    self.push_toast("Armory", "Weapon Cleaned", "Zeroed active weapon rust, mud & soot to 0%", Duration::from_secs(3), true);
                }
            }
            Action::ToggleFastReloadFlag => {
                self.wep_fast_reload = !self.wep_fast_reload;
                let _ = hook::enqueue(MainThreadCmd::SetPedConfigFlag { flag: 424, enable: self.wep_fast_reload });
                self.push_toast("Armory", "Fast Reloads", if self.wep_fast_reload { "PCF_DisableReloadMultiplier (424) ON" } else { "Normal reload penalties restored." }, Duration::from_secs(3), false);
            }
            Action::CycleWeaponAmmoType => {
                if hook::enqueue(MainThreadCmd::CycleWeaponAmmoType) {
                    self.push_toast("Armory", "Ammo Variant", "Cycled active weapon ammo type (Standard / Express / HP / AP)", Duration::from_secs(3), true);
                }
            }

            // --- Schema v9.0 Full GotTwoApples Remake Handlers ---
            Action::CyclePedSpawnRole => {
                self.ped_spawn_role = ((self.ped_spawn_role as i32 + step_dir).rem_euclid(PED_SPAWN_ROLES.len() as i32)) as u8;
            }
            Action::CyclePedWeapon => {
                let count = {
                    let mut n = self.live_weapons.iter().filter(|w| w.is_firearm && w.cat_direct_ok).count();
                    if n == 0 {
                        n = self.live_weapons.iter().filter(|w| w.is_firearm).count();
                    }
                    if n == 0 {
                        n = self.live_weapons.len();
                    }
                    n.max(1)
                };
                self.ped_weapon_idx = ((self.ped_weapon_idx as i32 + step_dir).rem_euclid(count as i32)) as usize;
                self.sync_default_ped_gear();
            }
            Action::TogglePedSpawnInvincible => {
                self.ped_spawn_invincible = !self.ped_spawn_invincible;
            }
            Action::SpawnArmedDefender => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                let hash64 = self.pick_humanoid_ped_hash(0);
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::SpawnPedEx {
                    hash64,
                    role: 1,
                    weapon_hash32: wep_hash,
                    invincible: self.ped_spawn_invincible,
                    add_to_spooner: true,
                }) {
                    self.sync_hook_loops();
                    self.push_toast("Squad AI", "Armed Defender", &format!("Summoned Defending Bodyguard armed with {wep_name}"), Duration::from_secs(3), true);
                } else {
                    self.push_toast("Squad AI", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::SpawnArmedAttacker => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                let hash64 = self.pick_humanoid_ped_hash(1);
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::SpawnPedEx {
                    hash64,
                    role: 2,
                    weapon_hash32: wep_hash,
                    invincible: false,
                    add_to_spooner: true,
                }) {
                    self.sync_hook_loops();
                    self.push_toast("Squad AI", "Armed Attacker", &format!("Summoned Hostile Hitman armed with {wep_name}"), Duration::from_secs(3), true);
                } else {
                    self.push_toast("Squad AI", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::SpawnGangWar3v3 => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                let hash64 = self.pick_humanoid_ped_hash(0);
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::SpawnGangWarSquad {
                    hash64,
                    weapon_hash32: wep_hash,
                    defenders: 3,
                    attackers: 3,
                }) {
                    self.sync_hook_loops();
                    self.push_toast("3v3 Squad Shootout", "3v3 Shootout", &format!("Deploying 3 Armed Defenders vs 3 Armed Attackers ({wep_name})"), Duration::from_secs(4), true);
                } else {
                    self.push_toast("Squad AI", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::ClonePlayerPed(role) => {
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::ClonePlayerPed {
                    role,
                    weapon_hash32: wep_hash,
                    invincible: role == 1 && self.ped_spawn_invincible,
                }) {
                    self.sync_hook_loops();
                    let lbl = if role == 1 { "Friendly Defender Twin" } else { "Evil Attacker Twin" };
                    self.push_toast("Clone Player", lbl, &format!("Spawning player clone armed with {wep_name}"), Duration::from_secs(3), true);
                } else {
                    self.push_toast("Clone Player", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::CommandDefenders(mode) => {
                if hook::enqueue(MainThreadCmd::CommandDefenders { mode }) {
                    let msg = match mode {
                        0 => "Defenders engaging nearest hostile threat",
                        1 => "Defenders regrouping & following player",
                        2 => "Defenders holding & guarding current position",
                        _ => "Defenders putting hands up",
                    };
                    self.push_toast("Squad Order", "AI", msg, Duration::from_secs(3), true);
                }
            }
            Action::ArmAllBodyguards => {
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::ArmAllBodyguards { weapon_hash32: wep_hash }) {
                    self.push_toast("Squad AI", "Re-Armed", &format!("Equipped all Defenders with {wep_name}"), Duration::from_secs(3), true);
                }
            }
            Action::ClearAttackers => {
                let _ = hook::enqueue(MainThreadCmd::ClearAttackers);
                self.sync_hook_loops();
                self.push_toast("Squad AI", "Cleared", "Dismissed all spawned hostile Attackers.", Duration::from_secs(3), false);
            }
            Action::TogglePedRiot => {
                self.ped_riot_mode = !self.ped_riot_mode;
                self.sync_hook_loops();
                self.push_toast(
                    "World Chaos",
                    if self.ped_riot_mode { "PED RIOT ON" } else { "Ped Riot OFF" },
                    if self.ped_riot_mode { "Sandbox NPCs are now brawling each other in the streets" } else { "NPC riot loop disabled." },
                    Duration::from_secs(4),
                    self.ped_riot_mode,
                );
            }
            Action::ForcePlayerRagdoll => {
                if hook::enqueue(MainThreadCmd::ForcePlayerRagdoll) {
                    self.push_toast("Player Physics", "Ragdoll", "Triggered ragdoll impulse on player ped", Duration::from_secs(2), false);
                }
            }
            Action::ClearPlayerTasks => {
                if hook::enqueue(MainThreadCmd::ClearPlayerTasks) {
                    self.push_toast("Player Options", "Tasks Cleared", "Cleared all active tasks on local player ped", Duration::from_secs(3), false);
                }
            }
            Action::ToggleVehInvisible => {
                self.veh_invisible = !self.veh_invisible;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetVehicleInvisible(self.veh_invisible));
                self.push_toast("Vehicle Options", "Invisible Vehicle", if self.veh_invisible { "Vehicle cloaked via SetEntityAlpha(0)" } else { "Vehicle visibility restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehFrozen => {
                self.veh_frozen = !self.veh_frozen;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleFrozen(self.veh_frozen));
                self.push_toast("Vehicle Options", "Vehicle Freeze", if self.veh_frozen { "Vehicle frozen in place" } else { "Vehicle unfrozen." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehRainbowNeon => {
                self.veh_rainbow_neon = !self.veh_rainbow_neon;
                if self.veh_rainbow_neon {
                    self.veh_neon_enabled = true;
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonEnabled(true));
                }
                self.sync_hook_loops();
                self.push_toast("Apex Customs", "Rainbow Neon", if self.veh_rainbow_neon { "30 Hz HSV Rainbow Underglow Neon ON" } else { "Rainbow Neon OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehAutoFlip => {
                self.veh_auto_flip = !self.veh_auto_flip;
                self.sync_hook_loops();
                self.push_toast("Vehicle Options", "Auto-Flip Loop", if self.veh_auto_flip { "Auto-Flip Upright ON" } else { "Auto-Flip OFF." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehBulletproofTires => {
                self.veh_bulletproof_tires = !self.veh_bulletproof_tires;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleBulletproofTires(self.veh_bulletproof_tires));
                self.push_toast("Apex Customs", "Bulletproof Tires", if self.veh_bulletproof_tires { "Native SET_VEHICLE_TYRES_CAN_BURST(false) ON" } else { "Normal burst-able tires restored." }, Duration::from_secs(3), self.veh_bulletproof_tires);
            }
            Action::ToggleVehDriftMode => {
                self.veh_drift_mode = !self.veh_drift_mode;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleDriftMode(self.veh_drift_mode));
                self.push_toast("Apex Customs", "Drift Tires", if self.veh_drift_mode { "Native SET_VEHICLE_REDUCE_GRIP(true) ON — Slide it" } else { "Normal tire traction restored." }, Duration::from_secs(3), self.veh_drift_mode);
            }
            Action::AdjustVehGripMult => {
                self.veh_grip_mult = ((self.veh_grip_mult + step_dir as f32 * 0.15) * 20.0).round() / 20.0;
                self.veh_grip_mult = self.veh_grip_mult.clamp(0.25, 2.50);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGripMult(self.veh_grip_mult));
            }
            Action::VehicleStunt(kind) => {
                if hook::enqueue(MainThreadCmd::VehicleStunt { kind }) {
                    let lbl = match kind {
                        0 => "Nitro Forward Boost (+36 m/s)",
                        1 => "Reverse Slam (-26 m/s)",
                        2 => "Sky Launch (+22 m/s)",
                        _ => "Side Barrel Kick",
                    };
                    self.push_toast("Vehicle Stunts", "LAUNCH", lbl, Duration::from_secs(2), true);
                }
            }
            Action::ForcePushShockwave => {
                if hook::enqueue(MainThreadCmd::ForcePushShockwave { radius: 40.0, strength: 30.0 }) {
                    self.push_toast("World Chaos", "FORCE PUSH", "Blasted nearby cars & NPCs radially outward", Duration::from_secs(3), true);
                }
            }
            Action::ToggleBlackHole => {
                self.black_hole_mode = !self.black_hole_mode;
                self.sync_hook_loops();
                self.push_toast("World Chaos", if self.black_hole_mode { "BLACK HOLE ON" } else { "Black Hole OFF" }, if self.black_hole_mode { "Pulling nearby cars & NPCs into a swirling vortex 18m ahead" } else { "Vortex collapsed." }, Duration::from_secs(4), self.black_hole_mode);
            }
            Action::FreezeNearbyVehicles(freeze) => {
                if hook::enqueue(MainThreadCmd::FreezeNearbyVehicles { radius: 60.0, freeze }) {
                    self.push_toast("World Chaos", if freeze { "Traffic Frozen" } else { "Traffic Unfrozen" }, if freeze { "Froze nearby NPC traffic within 60m." } else { "Unfroze nearby NPC traffic." }, Duration::from_secs(3), false);
                }
            }
            Action::FreezeNearbyPeds(freeze) => {
                if hook::enqueue(MainThreadCmd::FreezeNearbyPeds { radius: 60.0, freeze }) {
                    self.push_toast("World Chaos", if freeze { "Peds Frozen" } else { "Peds Unfrozen" }, if freeze { "Froze nearby NPCs within 60m." } else { "Unfroze nearby NPCs." }, Duration::from_secs(3), false);
                }
            }
            Action::LaunchNearbyVehicles => {
                if hook::enqueue(MainThreadCmd::LaunchNearbyVehicles { radius: 55.0, upward: 18.0 }) {
                    self.push_toast("World Chaos", "CAR-MAGEDDON", "Launched nearby NPC vehicles +18 m/s skyward", Duration::from_secs(3), true);
                }
            }
            Action::MakeNearbyPedsSurrender => {
                if hook::enqueue(MainThreadCmd::MakeNearbyPedsSurrender { radius: 45.0 }) {
                    self.push_toast("World Chaos", "Hands Up", "Ordered nearby NPCs to surrender via TASK_HANDS_UP", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerSelectIndex(idx) => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerSelectIndex(idx));
            }
            Action::SpoonerTeleportToSelected => {
                if hook::enqueue(MainThreadCmd::SpoonerTeleportToSelected) {
                    self.push_toast("Spooner DB", "Teleported", "Warped beside selected Spooner entity", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerBringSelected => {
                if hook::enqueue(MainThreadCmd::SpoonerBringSelected) {
                    self.push_toast("Spooner DB", "Brought Entity", "Warped selected Spooner entity 3.5m ahead", Duration::from_secs(3), true);
                }
            }
            Action::SpoonerTaskSelectedPed(role) => {
                let (wep_hash, _) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::SpoonerTaskSelectedPed {
                    role,
                    weapon_hash32: wep_hash,
                }) {
                    let msg = match role {
                        1 => "Selected Ped -> Armed Defending Bodyguard",
                        2 => "Selected Ped -> Armed Hostile Attacker",
                        3 => "Selected Ped -> TASK_HANDS_UP",
                        5 => "Selected Ped -> TASK_USE_NEAREST_SCENARIO",
                        6 => "Selected Ped -> Driving Car (Wander)",
                        7 => "Selected Ped -> Chasing You In Vehicle",
                        _ => "Selected Ped -> CLEAR_PED_TASKS",
                    };
                    self.push_toast("Spooner Ped AI", "Tasked", msg, Duration::from_secs(3), true);
                }
            }
            Action::SpoonerAdjustAttachX => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachOffset { dx: step_dir as f32 * 0.2, dy: 0.0, dz: 0.0 });
            }
            Action::SpoonerAdjustAttachY => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachOffset { dx: 0.0, dy: step_dir as f32 * 0.2, dz: 0.0 });
            }
            Action::SpoonerAdjustAttachZ => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachOffset { dx: 0.0, dy: 0.0, dz: step_dir as f32 * 0.2 });
            }

            // --- Schema v10.0 Complete MenyooSP + Sandbox Engine Parity Handlers ---
            Action::UseNearestScenario => {
                if hook::enqueue(MainThreadCmd::UseNearestScenario) {
                    self.push_toast("World Scenarios", "AI", "Issued TASK_USE_NEAREST_SCENARIO_TO_POS", Duration::from_secs(3), true);
                }
            }
            Action::ToggleDrunkMode => {
                self.player_drunk_mode = !self.player_drunk_mode;
                self.sync_hook_loops();
                self.push_toast("Player Physics", if self.player_drunk_mode { "Drunk Mode ON" } else { "Drunk Mode OFF" }, if self.player_drunk_mode { "Staggered walking sway enabled" } else { "Sobered up cleanly." }, Duration::from_secs(3), false);
            }
            Action::ToggleSuperSwim => {
                self.player_super_swim = !self.player_super_swim;
                self.sync_hook_loops();
                self.push_toast("Player Physics", if self.player_super_swim { "Super Swim ON" } else { "Super Swim OFF" }, if self.player_super_swim { "Hold Shift + W in water for turbo swim + infinite breath" } else { "Normal swim speed restored." }, Duration::from_secs(3), false);
            }
            Action::SpawnEscortConvoy => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                let ped_h = self.pick_humanoid_ped_hash(0);
                let veh_h = self
                    .live_vehicles
                    .iter()
                    .find(|v| v.category == "Cars")
                    .or_else(|| self.rvas.builtin_vehicles.first())
                    .map_or(0, |v| v.hash64);
                let (wep_h, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::SpawnEscortConvoy {
                    veh_hash64: veh_h,
                    ped_hash64: ped_h,
                    weapon_hash32: wep_h,
                }) {
                    self.sync_hook_loops();
                    self.push_toast("Squad Convoy", "ESCORT DEPLOYED", &format!("Spawning armored escort car + 2 armed Defenders ({wep_name})"), Duration::from_secs(4), true);
                } else {
                    self.push_toast("Squad Convoy", "Hook Off", "Enable Main-Thread Hook in RVA Inspector first.", Duration::from_secs(4), false);
                }
            }
            Action::AutoPilotDriveToWaypoint => {
                if hook::enqueue(MainThreadCmd::AutoPilotDriveToWaypoint) {
                    self.push_toast("Auto-Pilot AI", "Driving To Waypoint", "Native TASK_VEHICLE_DRIVE_TO_COORD engaged", Duration::from_secs(4), true);
                }
            }
            Action::AutoPilotDriveWander => {
                if hook::enqueue(MainThreadCmd::AutoPilotDriveWander) {
                    self.push_toast("Auto-Pilot AI", "Cruising Metro", "Native TASK_VEHICLE_DRIVE_WANDER engaged", Duration::from_secs(4), true);
                }
            }
            Action::AutoPilotStop => {
                if hook::enqueue(MainThreadCmd::AutoPilotStop) {
                    self.push_toast("Auto-Pilot AI", "Stopped", "Cancelled active Auto-Pilot driving task.", Duration::from_secs(3), false);
                }
            }
            Action::AdjustAutoPilotSpeed => {
                self.autopilot_speed = (self.autopilot_speed + step_dir as f32 * 4.0).clamp(12.0, 85.0);
                self.sync_hook_loops();
            }
            Action::CycleAutoPilotStyle => {
                self.autopilot_style = ((self.autopilot_style as i32 + step_dir).rem_euclid(AUTOPILOT_STYLES.len() as i32)) as u32;
                self.sync_hook_loops();
            }
            Action::ToggleVehDriveOnWater => {
                self.veh_drive_on_water = !self.veh_drive_on_water;
                self.sync_hook_loops();
                self.push_toast("Vehicle Hax", if self.veh_drive_on_water { "Drive On Water ON" } else { "Drive On Water OFF" }, if self.veh_drive_on_water { "Glide across Metro ocean & canals at chosen plane height" } else { "Normal water buoyancy restored." }, Duration::from_secs(3), self.veh_drive_on_water);
            }
            Action::AdjustWaterPlaneZ => {
                self.water_plane_z = ((self.water_plane_z + step_dir as f32 * 0.5) * 10.0).round() / 10.0;
                self.water_plane_z = self.water_plane_z.clamp(-5.0, 25.0);
                self.sync_hook_loops();
            }
            Action::ToggleVehSuperDownforce => {
                self.veh_super_downforce = !self.veh_super_downforce;
                self.sync_hook_loops();
                self.push_toast("Vehicle Hax", if self.veh_super_downforce { "Wall Grip ON" } else { "Wall Grip OFF" }, if self.veh_super_downforce { "Super downforce along -up axis active while driving" } else { "Normal downforce restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehRampPlow => {
                self.veh_ramp_plow = !self.veh_ramp_plow;
                self.sync_hook_loops();
                self.push_toast("Vehicle Hax", if self.veh_ramp_plow { "PHANTOM WEDGE ON" } else { "Ramp Plow OFF" }, if self.veh_ramp_plow { "Oncoming traffic will be launched skyward out of your lane" } else { "Normal collisions restored." }, Duration::from_secs(3), self.veh_ramp_plow);
            }
            Action::AdjustVehGloss => {
                self.veh_gloss = ((self.veh_gloss + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.veh_gloss = self.veh_gloss.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGloss(self.veh_gloss));
            }
            Action::AdjustVehLivery => {
                self.veh_livery = ((self.veh_livery as i32 + step_dir).rem_euclid(32)) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleLivery(self.veh_livery));
            }
            Action::AdjustVehFuelRate => {
                self.veh_fuel_rate = ((self.veh_fuel_rate + step_dir as f32 * 0.25) * 4.0).round() / 4.0;
                self.veh_fuel_rate = self.veh_fuel_rate.clamp(0.0, 5.0);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleFuelRate(self.veh_fuel_rate));
            }
            Action::ToggleAimbot => {
                self.wep_aimbot = !self.wep_aimbot;
                self.sync_hook_loops();
                self.push_toast("Armory", if self.wep_aimbot { "Soft-Lock Aimbot ON" } else { "Aimbot OFF" }, if self.wep_aimbot { "Hold RMB + LMB to lock lethal strikes onto aimed hostile peds" } else { "Manual aim restored." }, Duration::from_secs(3), self.wep_aimbot);
            }
            Action::ToggleWeaponFlashlight => {
                self.wep_flashlight = !self.wep_flashlight;
                let _ = hook::enqueue(MainThreadCmd::SetWeaponFlashlight(self.wep_flashlight));
                self.push_toast("Armory", "Tactical Light", if self.wep_flashlight { "Enabled weapon flashlight/laser component" } else { "Disabled weapon flashlight component." }, Duration::from_secs(3), false);
            }
            Action::ToggleAntiGravTraffic => {
                self.anti_grav_traffic = !self.anti_grav_traffic;
                self.sync_hook_loops();
                self.push_toast("World Chaos", if self.anti_grav_traffic { "ANTI-GRAV TRAFFIC ON" } else { "Anti-Grav Traffic OFF" }, if self.anti_grav_traffic { "Nearby Metro traffic is floating into zero-G" } else { "Normal traffic gravity restored." }, Duration::from_secs(3), self.anti_grav_traffic);
            }
            Action::ToggleRainbowTraffic => {
                self.rainbow_traffic = !self.rainbow_traffic;
                self.sync_hook_loops();
                self.push_toast("World Chaos", if self.rainbow_traffic { "RAINBOW TRAFFIC ON" } else { "Rainbow Traffic OFF" }, if self.rainbow_traffic { "Nearby NPC vehicles are cycling neon RGB paint" } else { "Rainbow traffic stopped." }, Duration::from_secs(3), self.rainbow_traffic);
            }
            Action::SpoonerCycleAttachTarget => {
                let cur = hook::spooner_attach_target() as i32;
                let next = (cur + step_dir).rem_euclid(SPOONER_ATTACH_TARGETS.len() as i32) as u32;
                let _ = hook::enqueue(MainThreadCmd::SpoonerSetAttachTarget(next));
                let lbl = SPOONER_ATTACH_TARGETS[next as usize];
                self.push_toast("Menya-Car Builder", "Attach Target", &format!("Target set to: {lbl}"), Duration::from_secs(3), next != 0);
            }
            Action::SpoonerAdjustAttachPitch => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachRot { dpitch_deg: step_dir as f32 * 15.0, droll_deg: 0.0, dyaw_deg: 0.0 });
            }
            Action::SpoonerAdjustAttachRoll => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachRot { dpitch_deg: 0.0, droll_deg: step_dir as f32 * 15.0, dyaw_deg: 0.0 });
            }
            Action::SpoonerAdjustAttachYaw => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerAdjustAttachRot { dpitch_deg: 0.0, droll_deg: 0.0, dyaw_deg: step_dir as f32 * 15.0 });
            }
            Action::SpoonerResetAttachTransform => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerResetAttachTransform);
                self.push_toast("Object Spooner", "Attach Reset", "Reset 6-DOF attachment XYZ & Pitch/Roll/Yaw", Duration::from_secs(2), false);
            }

            // --- Schema v11.0 Complete Master Edition Handlers ---
            Action::WipeAllCrimeHeat => {
                self.player_wanted_level = 0;
                if hook::enqueue(MainThreadCmd::WipeAllCrimeHeat) {
                    self.push_toast("Metro Stealth", "Crime Heat Wiped", "Cleared wanted stars, vehicle plate heat, hot zones & bounty", Duration::from_secs(4), true);
                }
            }
            Action::ToggleCctvStealthShield => {
                self.player_cctv_shield = !self.player_cctv_shield;
                let _ = hook::enqueue(MainThreadCmd::SetCctvStealthShield(self.player_cctv_shield));
                self.push_toast("Metro Stealth", if self.player_cctv_shield { "CCTV Shield ON" } else { "CCTV Shield OFF" }, if self.player_cctv_shield { "Security cameras & witnesses cannot identify you" } else { "Normal surveillance awareness restored." }, Duration::from_secs(3), self.player_cctv_shield);
            }
            Action::ToggleNoOpenCarryPanic => {
                self.player_no_open_carry_panic = !self.player_no_open_carry_panic;
                self.sync_hook_loops();
                self.push_toast("Metro Stealth", if self.player_no_open_carry_panic { "Open-Carry Calm ON" } else { "Open-Carry Calm OFF" }, if self.player_no_open_carry_panic { "NPCs will not panic when you carry weapons openly" } else { "Normal open-carry NPC reactions restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleBreatheFire => {
                self.player_breathe_fire = !self.player_breathe_fire;
                self.sync_hook_loops();
                self.push_toast("Superpowers", if self.player_breathe_fire { "Breathe Fire ON" } else { "Breathe Fire OFF" }, if self.player_breathe_fire { "Close menu & hold F on foot to breathe flame streams" } else { "Dragon breath disabled." }, Duration::from_secs(4), self.player_breathe_fire);
            }
            Action::ToggleGhostRider => {
                self.player_ghost_rider = !self.player_ghost_rider;
                self.sync_hook_loops();
                self.push_toast("Superpowers", if self.player_ghost_rider { "GHOST RIDER ON" } else { "Ghost Rider OFF" }, if self.player_ghost_rider { "Flaming player aura & blazing vehicle wheel trail active" } else { "Flames extinguished." }, Duration::from_secs(4), self.player_ghost_rider);
            }
            Action::TogglePlayerForcefield => {
                self.player_forcefield = !self.player_forcefield;
                self.sync_hook_loops();
                self.push_toast("Superpowers", if self.player_forcefield { "Forcefield ON" } else { "Forcefield OFF" }, if self.player_forcefield { "Repelling all nearby NPCs & vehicles radially outward" } else { "Forcefield deactivated." }, Duration::from_secs(3), self.player_forcefield);
            }
            Action::AdjustPlayerScale => {
                self.player_scale = ((self.player_scale + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.player_scale = self.player_scale.clamp(0.45, 2.00);
                let _ = hook::enqueue(MainThreadCmd::SetPlayerScale(self.player_scale));
            }
            Action::AdjustPlayerAlpha => {
                self.player_alpha = (self.player_alpha as i32 + step_dir * 15).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetPlayerAlpha(self.player_alpha));
            }
            Action::IgniteSelfOrNearby(nearby) => {
                if hook::enqueue(MainThreadCmd::IgniteSelfOrNearby { nearby }) {
                    self.push_toast("Superpowers", "IGNITE", if nearby { "Ignited nearby NPCs within 32m" } else { "Ignited player flame burst" }, Duration::from_secs(3), true);
                }
            }
            Action::SkyLaunchParachute => {
                if hook::enqueue(MainThreadCmd::SkyLaunchParachute) {
                    self.push_toast("Skydiving", "SKY LAUNCH", "Warped +180m high with forward glide velocity", Duration::from_secs(3), true);
                }
            }
            Action::ToggleParachuteGlide => {
                self.player_parachute_glide = !self.player_parachute_glide;
                self.sync_hook_loops();
                self.push_toast("Skydiving", if self.player_parachute_glide { "Parachute Glide ON" } else { "Parachute Glide OFF" }, if self.player_parachute_glide { "Controlled aerodynamic glide while airborne (W speeds up)" } else { "Freefall physics restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleScubaDive => {
                self.player_scuba_dive = !self.player_scuba_dive;
                self.sync_hook_loops();
                self.push_toast("Underwater", if self.player_scuba_dive { "Scuba Deep Dive ON" } else { "Scuba Mode OFF" }, if self.player_scuba_dive { "Infinite oxygen + hold W underwater for jet dive propulsion" } else { "Normal diving restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleEagleEye => {
                self.player_eagle_eye = !self.player_eagle_eye;
                self.sync_hook_loops();
                self.push_toast("Survival & Cores", if self.player_eagle_eye { "Infinite Eagle Eye ON" } else { "Eagle Eye Loop OFF" }, if self.player_eagle_eye { "Special Ability / Focus bar locked at 100%" } else { "Normal special drain restored." }, Duration::from_secs(3), false);
            }
            Action::ToggleHandFlamePtfx => {
                self.player_hand_flame_ptfx = !self.player_hand_flame_ptfx;
                self.sync_hook_loops();
                self.push_toast("PTFX Trails", if self.player_hand_flame_ptfx { "Hand Flames ON" } else { "Hand Flames OFF" }, if self.player_hand_flame_ptfx { "Twin flame trails active on both hands" } else { "Hand trails stopped." }, Duration::from_secs(3), false);
            }
            Action::MaxAllPlayerStats => {
                if hook::enqueue(MainThreadCmd::MaxAllPlayerStats) {
                    self.push_toast("Player Options", "MAX STATS", "Maxed Health, Armor, Survival Cores, Stamina, Special Bar & Combat Flags", Duration::from_secs(4), true);
                }
            }
            Action::PlayerEmoteAction(kind) => {
                if hook::enqueue(MainThreadCmd::PlayerEmoteAction(kind)) {
                    let lbl = match kind {
                        0 => "Using nearest world scenario",
                        1 => "Hands Up / Surrender pose",
                        2 => "Alert / Guard stance engaged",
                        3 => "Crouch stance engaged",
                        4 => "Prone / Low Crawl engaged",
                        5 => "Play Dead / Ragdoll collapse",
                        7 => "Low Stealth Crouch engaged",
                        8 => "Cower / Take Cover pose",
                        _ => "Cleared tasks & stood up cleanly.",
                    };
                    self.push_toast("Animations & Stances", "Action", lbl, Duration::from_secs(3), true);
                }
            }
            Action::StripPlayerClothes => {
                if hook::enqueue(MainThreadCmd::StripPlayerClothes) {
                    self.push_toast(
                        "Wardrobe",
                        "Stripped Player Clothes",
                        "Removed wearable MetaPed layers cleanly (base body preserved)",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ApplyPlayerUnderwearPreset => {
                if hook::enqueue(MainThreadCmd::ApplyPlayerUnderwearPreset) {
                    self.push_toast(
                        "Wardrobe",
                        "Underwear Preset",
                        "Applied shared minimal underwear preset",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::RestoreDefaultOutfit => {
                if hook::enqueue(MainThreadCmd::RestoreDefaultOutfit) {
                    self.push_toast(
                        "Wardrobe",
                        "Default Outfit",
                        "Restored default protagonist outfit (#000)",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::StripNearbyNpcsClothes => {
                if hook::enqueue(MainThreadCmd::StripNearbyNpcsClothes) {
                    self.push_toast(
                        "Wardrobe (World)",
                        "Stripped Nearby NPCs",
                        "Removed wearable clothing layers from nearby NPCs (80m)",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ToggleStripWorldNpcs => {
                self.strip_world_npcs = !self.strip_world_npcs;
                self.sync_hook_loops();
                self.push_toast(
                    "Wardrobe (World)",
                    if self.strip_world_npcs { "World Strip ON" } else { "World Strip OFF" },
                    if self.strip_world_npcs {
                        "Continuously stripping wearable layers from nearby NPCs"
                    } else {
                        "Stopped continuous world NPC stripping."
                    },
                    Duration::from_secs(3),
                    self.strip_world_npcs,
                );
            }
            Action::TeleportNearestPoiBlip => {
                if hook::enqueue(MainThreadCmd::TeleportToNearestPoiBlip) {
                    self.push_toast(
                        "Teleport",
                        "Nearest Map POI",
                        "Warping safely to nearest Map POI / Venue blip",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::AdjustSeaLevelOffset => {
                let step = if step_dir == 0 { 2.0 } else { (step_dir as f32) * 2.0 };
                self.sea_level_offset = (self.sea_level_offset + step).clamp(-50.0, 120.0);
                let _ = hook::enqueue(MainThreadCmd::SetSeaLevelOffset(self.sea_level_offset));
            }
            Action::SetSeaLevelPreset(m) => {
                self.sea_level_offset = (m as f32).clamp(-50.0, 120.0);
                if m == 0 {
                    let _ = hook::enqueue(MainThreadCmd::ResetWaterAndSeaLevel);
                } else {
                    let _ = hook::enqueue(MainThreadCmd::SetSeaLevelOffset(self.sea_level_offset));
                }
                self.push_toast(
                    "Water & Sea Level",
                    &format!("Sea Level {:+.0} m", self.sea_level_offset),
                    "Applied global water height offset (auto-restores on Reset or unload).",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::CycleWaterSeaState => {
                const STATES: [(&str, i32); 6] = [
                    ("Default", -1),
                    ("Calm", 0),
                    ("Light", 2),
                    ("Choppy", 5),
                    ("Storm", 8),
                    ("Hurricane", 12),
                ];
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.water_sea_state_idx =
                    ((self.water_sea_state_idx as i32 + d).rem_euclid(STATES.len() as i32))
                        as usize;
                let (lbl, val) = STATES[self.water_sea_state_idx];
                let _ = hook::enqueue(MainThreadCmd::SetWaterSeaState(val));
                self.push_toast(
                    "Water & Sea Level",
                    &format!("Waves: {lbl}"),
                    &format!("Ocean sea-state override = {val}"),
                    Duration::from_secs(2),
                    false,
                );
            }
            Action::ResetWaterAndSeaLevel => {
                self.sea_level_offset = 0.0;
                self.water_sea_state_idx = 0;
                let _ = hook::enqueue(MainThreadCmd::ResetWaterAndSeaLevel);
                self.push_toast(
                    "Water & Sea Level",
                    "Water Restored",
                    "Restored original water quad heights and default ocean wave state",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ToggleGravityGun => {
                self.gravity_gun_mode = !self.gravity_gun_mode;
                hook::set_gravity_gun_params(
                    self.gravity_gun_dist,
                    self.gravity_gun_force,
                    self.gravity_gun_include_props,
                );
                self.sync_hook_loops();
                self.push_toast(
                    "Gravity Gun",
                    if self.gravity_gun_mode { "Gravity Gun ON" } else { "Gravity Gun OFF" },
                    if self.gravity_gun_mode {
                        "Hold Aim (RMB/LT) to levitate targets; press Fire (LMB/RT) to blast"
                    } else {
                        "Gravity Gun disabled."
                    },
                    Duration::from_secs(3),
                    self.gravity_gun_mode,
                );
            }
            Action::AdjustGravityGunDist => {
                let d = if step_dir == 0 { 1.0 } else { step_dir as f32 };
                self.gravity_gun_dist = (self.gravity_gun_dist + d * 0.5).clamp(4.0, 25.0);
                self.cfg.gravity_gun_dist = self.gravity_gun_dist;
                hook::set_gravity_gun_params(
                    self.gravity_gun_dist,
                    self.gravity_gun_force,
                    self.gravity_gun_include_props,
                );
            }
            Action::AdjustGravityGunForce => {
                let d = if step_dir == 0 { 1.0 } else { step_dir as f32 };
                self.gravity_gun_force = (self.gravity_gun_force + d * 5.0).clamp(25.0, 150.0);
                self.cfg.gravity_gun_force = self.gravity_gun_force;
                hook::set_gravity_gun_params(
                    self.gravity_gun_dist,
                    self.gravity_gun_force,
                    self.gravity_gun_include_props,
                );
            }
            Action::ToggleGravityGunProps => {
                self.gravity_gun_include_props = !self.gravity_gun_include_props;
                self.cfg.gravity_gun_include_props = self.gravity_gun_include_props;
                hook::set_gravity_gun_params(
                    self.gravity_gun_dist,
                    self.gravity_gun_force,
                    self.gravity_gun_include_props,
                );
            }
            Action::ToggleCarLaunchGun => {
                self.car_launch_gun_mode = !self.car_launch_gun_mode;
                hook::set_car_launch_params(self.car_launch_speed, self.car_launch_random, 0);
                self.sync_hook_loops();
                self.push_toast(
                    "Vehicle Launch Gun",
                    if self.car_launch_gun_mode { "Car Launch Gun ON" } else { "Car Launch Gun OFF" },
                    if self.car_launch_gun_mode {
                        "Fire (LMB/RT) on foot to blast vehicles along your aim ray (max 10 ring)"
                    } else {
                        "Vehicle Launch Gun disabled."
                    },
                    Duration::from_secs(3),
                    self.car_launch_gun_mode,
                );
            }
            Action::AdjustCarLaunchSpeed => {
                let d = if step_dir == 0 { 1.0 } else { step_dir as f32 };
                self.car_launch_speed = (self.car_launch_speed + d * 5.0).clamp(40.0, 150.0);
                self.cfg.car_launch_speed = self.car_launch_speed;
                hook::set_car_launch_params(self.car_launch_speed, self.car_launch_random, 0);
            }
            Action::ToggleCarLaunchRandom => {
                self.car_launch_random = !self.car_launch_random;
                self.cfg.car_launch_random = self.car_launch_random;
                hook::set_car_launch_params(self.car_launch_speed, self.car_launch_random, 0);
            }
            Action::ClearLaunchedVehicles => {
                let _ = hook::enqueue(MainThreadCmd::ClearLaunchedVehicles);
                self.push_toast(
                    "Vehicle Launch Gun",
                    "Cleared Launched Cars",
                    "Destroyed all tracked vehicles in the launcher FIFO ring.",
                    Duration::from_secs(2),
                    false,
                );
            }
            Action::ToggleZombieApocalypse => {
                self.zombie_apocalypse_mode = !self.zombie_apocalypse_mode;
                self.sync_hook_loops();
                self.push_toast(
                    "Zombie Apocalypse",
                    if self.zombie_apocalypse_mode { "ZOMBIE OUTBREAK ON" } else { "Zombie Mode OFF" },
                    if self.zombie_apocalypse_mode {
                        "Cops disabled — nearby NPCs are turning into hostile bare-handed zombies"
                    } else {
                        "Outbreak halted and normal police behavior restored."
                    },
                    Duration::from_secs(3),
                    self.zombie_apocalypse_mode,
                );
            }
            Action::SpawnZombieHorde => {
                if hook::enqueue(MainThreadCmd::SpawnZombieHorde(5)) {
                    self.push_toast(
                        "Zombie Apocalypse",
                        "Zombie Horde (5)",
                        "Spawning 5 hostile bare-handed melee zombies around you",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ClearZombieHorde => {
                let _ = hook::enqueue(MainThreadCmd::ClearZombieHorde);
                self.push_toast(
                    "Zombie Apocalypse",
                    "Cleared Zombie Horde",
                    "Removed spawned horde zombies and reset conversion tracking.",
                    Duration::from_secs(2),
                    false,
                );
            }
            Action::ClearAnimalSearch => {
                self.animal_search.clear();
                self.rebuild_animal_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::BecomeAnimalSkin(idx) => {
                if let Some(p) = self.live_peds.get(idx).cloned() {
                    // Pause Permanent Skin watchdog cleanly so it never snaps the animal back in 0.25s!
                    if self.permanent_skin_enabled {
                        self.permanent_skin_enabled = false;
                        self.cfg.permanent_skin_enabled = false;
                        let _ = hook::enqueue(MainThreadCmd::SetPermanentSkin {
                            enabled: false,
                            hash64: 0,
                            cutscene_hook: false,
                        });
                        self.sync_hook_loops();
                        let _ = self.cfg.save(&self.stuff_dir);
                    }
                    let aq = is_aquatic_animal_name(&p.display_name, &p.model_name);
                    if hook::enqueue(MainThreadCmd::BecomeAnimalSkin {
                        hash64: p.hash64,
                        aquatic: aq,
                    }) {
                        self.active_skin_label = p.display_name.clone();
                        self.push_toast(
                            "Play As Animals",
                            &truncate_menu_label(&p.display_name, 26),
                            if aq {
                                "Swapping into aquatic animal (auto-godmode enabled; use Teleport to Deep Ocean!)."
                            } else {
                                "Streaming & swapping into playable animal model"
                            },
                            Duration::from_secs(4),
                            true,
                        );
                    }
                }
            }
            Action::RandomizePedVariation => {
                if hook::enqueue(MainThreadCmd::RandomizePedVariation) {
                    self.push_toast(
                        "Play As Animals",
                        "Variation Randomized",
                        "Applied native SET_PED_RANDOM_VARIATION for new fur/scale/feather look",
                        Duration::from_secs(2),
                        false,
                    );
                }
            }
            Action::TeleportToOcean => {
                let pos = [2650.0, -2200.0, 1.0];
                if hook::enqueue(MainThreadCmd::Teleport(pos)) {
                    self.push_toast(
                        "Play As Animals",
                        "Deep Ocean Offshore",
                        "Warped straight into open ocean water (2650, -2200, 1.0)",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ToggleBirdFlightBoost => {
                self.bird_flight_boost = !self.bird_flight_boost;
                self.sync_hook_loops();
                self.push_toast(
                    "Play As Animals",
                    if self.bird_flight_boost { "Bird Flight Boost ON" } else { "Bird Flight Boost OFF" },
                    if self.bird_flight_boost {
                        "Hold Spacebar / Jump on foot to take off & glide upward"
                    } else {
                        "Bird flight velocity boost disabled."
                    },
                    Duration::from_secs(3),
                    self.bird_flight_boost,
                );
            }
            Action::TogglePermanentSkin => {
                self.permanent_skin_enabled = !self.permanent_skin_enabled;
                if self.permanent_skin_enabled && self.permanent_skin_hash64 == 0 {
                    let w3 = hook::wave3_status();
                    if w3.current_skin_hash64 != 0 {
                        self.permanent_skin_hash64 = w3.current_skin_hash64;
                    }
                }
                self.cfg.permanent_skin_enabled = self.permanent_skin_enabled;
                self.cfg.permanent_skin_hash64 = self.permanent_skin_hash64;
                let _ = hook::enqueue(MainThreadCmd::SetPermanentSkin {
                    enabled: self.permanent_skin_enabled,
                    hash64: self.permanent_skin_hash64,
                    cutscene_hook: true,
                });
                self.sync_hook_loops();
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "Permanent Skin",
                    if self.permanent_skin_enabled { "Override ON (Cutscenes)" } else { "Override OFF" },
                    if self.permanent_skin_enabled {
                        "Skin pinned across gameplay, respawns & cutscene factory spawns"
                    } else {
                        "Permanent skin watchdog & cutscene hook disabled cleanly."
                    },
                    Duration::from_secs(3),
                    self.permanent_skin_enabled,
                );
            }
            Action::LockCurrentSkinPermanently => {
                let cur_h = hook::wave3_status().current_skin_hash64;
                self.permanent_skin_enabled = true;
                if cur_h != 0 {
                    self.permanent_skin_hash64 = cur_h;
                }
                self.cfg.permanent_skin_enabled = true;
                self.cfg.permanent_skin_hash64 = self.permanent_skin_hash64;
                let _ = hook::enqueue(MainThreadCmd::SetPermanentSkin {
                    enabled: true,
                    hash64: self.permanent_skin_hash64,
                    cutscene_hook: true,
                });
                self.sync_hook_loops();
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "Permanent Skin",
                    "Current Skin Locked",
                    "Locked active skin permanently (Layer 1 watchdog + Layer 2 cutscene redirect).",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ClearPermanentSkin => {
                self.permanent_skin_enabled = false;
                self.permanent_skin_hash64 = 0;
                self.cfg.permanent_skin_enabled = false;
                self.cfg.permanent_skin_hash64 = 0;
                self.active_skin_label = "Original Story Character".into();
                let _ = hook::enqueue(MainThreadCmd::ClearPermanentSkinAndRestore);
                self.sync_hook_loops();
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "Permanent Skin",
                    "Cleared & Restored",
                    "Unhooked cutscene redirect & restoring original Story Mode protagonist",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::InspectPedParts(nearest_npc) => {
                self.wardrobe_inspect_nearest_npc = nearest_npc;
                if hook::enqueue(MainThreadCmd::InspectEquippedMetaPedParts { nearest_npc }) {
                    self.push_toast(
                        "Wardrobe Part Saver",
                        if nearest_npc { "Inspecting Nearest NPC" } else { "Inspecting Player" },
                        "Reading equipped MetaPed clothing & hair parts...",
                        Duration::from_secs(2),
                        false,
                    );
                }
            }
            Action::CopyAllInspectedParts => {
                let (mp_type, parts) = hook::inspected_metaped_parts();
                if parts.is_empty() {
                    self.push_toast(
                        "Wardrobe Part Saver",
                        "Nothing Inspected",
                        "Click 'Inspect Current Ped Clothes' or 'Copy Nearest NPC's Clothes' first",
                        Duration::from_secs(3),
                        false,
                    );
                } else {
                    let n = parts.len();
                    self.part_clipboard_mp_type = mp_type;
                    self.part_clipboard = parts;
                    self.push_toast(
                        "Wardrobe Part Saver",
                        &format!("Copied {n} Parts"),
                        "Switch skins or walk to an NPC and press Apply Clipboard",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::TogglePartClickMode => {
                self.part_click_remove_mode = !self.part_click_remove_mode;
            }
            Action::InteractInspectedPart(idx) => {
                let (mp_type, inspected) = hook::inspected_metaped_parts();
                if let Some(&part) = inspected.get(idx) {
                    if self.part_click_remove_mode {
                        let target_npc = self.wardrobe_inspect_nearest_npc;
                        let _ = hook::enqueue(MainThreadCmd::RemoveMetaPedCategory {
                            cat_hash: part.category_hash,
                            nearest_npc: target_npc,
                        });
                        self.push_toast(
                            "Wardrobe Part Saver",
                            "Removed Category",
                            &format!(
                                "Removed MetaPed category 0x{:08X} from {}",
                                part.category_hash,
                                if target_npc { "nearest NPC" } else { "player" }
                            ),
                            Duration::from_secs(2),
                            false,
                        );
                    } else {
                        self.part_clipboard_mp_type = mp_type;
                        self.part_clipboard = vec![part];
                        self.push_toast(
                            "Wardrobe Part Saver",
                            "Copied Single Part",
                            &format!("Copied item 0x{:08X} to clipboard (ready to Apply!).", part.item_hash),
                            Duration::from_secs(2),
                            true,
                        );
                    }
                }
            }
            Action::ApplyClipboardParts(nearest_npc) => {
                if self.part_clipboard.is_empty() {
                    // Convenience: fall back to currently inspected parts if clipboard is empty!
                    let (mp_type, inspected) = hook::inspected_metaped_parts();
                    if !inspected.is_empty() {
                        self.part_clipboard_mp_type = mp_type;
                        self.part_clipboard = inspected;
                    }
                }
                if self.part_clipboard.is_empty() {
                    self.push_toast(
                        "Wardrobe Transfer",
                        "Clipboard Empty",
                        "Inspect & Copy clothes from a ped first",
                        Duration::from_secs(3),
                        false,
                    );
                } else {
                    let n = self.part_clipboard.len();
                    hook::enqueue_metaped_item_batch(&self.part_clipboard, nearest_npc);
                    self.push_toast(
                        "Wardrobe Transfer",
                        if nearest_npc { "Dressing Nearest NPC" } else { "Applying Parts" },
                        &format!("Streaming & equipping {n} clothing parts (skeleton-safe)"),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ApplySavedPartPreset(idx) => {
                if let Some(preset) = self.saved_part_presets.get(idx).cloned() {
                    let n = preset.parts.len();
                    self.part_clipboard_mp_type = preset.mp_type;
                    self.part_clipboard = preset.parts.clone();
                    hook::enqueue_metaped_item_batch(&preset.parts, self.wardrobe_target_npc);
                    self.push_toast(
                        "Saved Part Preset",
                        &truncate_menu_label(&preset.name, 24),
                        &format!("Equipping {n} saved clothing parts cleanly"),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::CycleWardrobeItemSlot => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                let n = WARDROBE_SLOT_DEFS.len() as i32;
                self.wardrobe_item_slot_idx =
                    ((self.wardrobe_item_slot_idx as i32 + d).rem_euclid(n)) as usize;
                self.rebuild_wardrobe_item_filter();
            }
            Action::ClearWardrobeItemSearch => {
                self.wardrobe_item_search.clear();
                self.rebuild_wardrobe_item_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::ToggleWardrobeTargetNpc => {
                self.wardrobe_target_npc = !self.wardrobe_target_npc;
            }
            Action::RemoveActiveWardrobeSlot => {
                // Find category hash from any catalog item in the currently selected slot.
                if let Some(&first_idx) = self.filtered_wardrobe_item_indices.first()
                    && let Some(it) = self.wardrobe_items_catalog.get(first_idx)
                    && it.cat_hash != 0
                {
                    let _ = hook::enqueue(MainThreadCmd::RemoveMetaPedCategory {
                        cat_hash: it.cat_hash,
                        nearest_npc: self.wardrobe_target_npc,
                    });
                    self.push_toast(
                        "Wardrobe",
                        "Removed Slot",
                        &format!("Removed [{}] category (0x{:08X})", it.slot, it.cat_hash),
                        Duration::from_secs(2),
                        false,
                    );
                }
            }
            Action::EquipWardrobeCatalogItem(idx) if self.current_sub == SubmenuId::WardrobeCategory => {
                if let Some(it) = self.wardrobe_items_catalog.get(idx).cloned() {
                    if self.wardrobe_tried != Some(idx) {
                        let _ = hook::enqueue(MainThreadCmd::WardrobePreview {
                            cat: self.wardrobe_cat as u8,
                            item_hash: it.item_hash,
                        });
                        self.wardrobe_tried = Some(idx);
                    }
                    self.wardrobe_choice = Some(hook::WardrobeEnd::Wear(it.item_hash));
                    self.push_toast("Wardrobe", "", &format!("Picked {}.", truncate_menu_label(&it.name, 30)), Duration::from_secs(2), true);
                }
            }
            Action::EquipWardrobeCatalogItem(idx) => {
                if let Some(it) = self.wardrobe_items_catalog.get(idx).cloned() {
                    let _ = hook::enqueue(MainThreadCmd::EquipMetaPedItem {
                        item_hash: it.item_hash,
                        var_hash: 0,
                        nearest_npc: self.wardrobe_target_npc,
                    });
                    {
                        self.push_toast(
                            "Wardrobe",
                            &truncate_menu_label(&it.name, 26),
                            if self.wardrobe_target_npc { "Put on the nearest person." } else { "Put on." },
                            Duration::from_secs(2),
                            true,
                        );
                    }
                }
            }
            Action::CycleAnimCategory => {
                let len = self.anim_categories.len().max(1) as i32;
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.anim_category_idx =
                    ((self.anim_category_idx as i32 + d).rem_euclid(len)) as usize;
                self.rebuild_anim_filter();
            }
            Action::ClearAnimSearch => {
                self.anim_search.clear();
                self.rebuild_anim_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::ToggleAnimLooped => self.anim_looped = !self.anim_looped,
            Action::ToggleAnimUpperBody => self.anim_upper_body = !self.anim_upper_body,
            Action::ToggleAnimHoldLast => self.anim_hold_last = !self.anim_hold_last,
            Action::ToggleAnimTargetNpc => self.anim_target_npc = !self.anim_target_npc,
            Action::PlayCatalogAnim(idx) => {
                if let Some(a) = self.anim_catalog.get(idx).cloned() {
                    let _ = hook::enqueue(MainThreadCmd::PlayScriptedAnim {
                        dict_hash: a.dict_hash,
                        clip_hash: a.clip_hash,
                        looped: self.anim_looped,
                        upper_body: self.anim_upper_body,
                        hold_last: self.anim_hold_last,
                        nearest_npc: self.anim_target_npc,
                    });
                    self.push_toast(
                        "Animation Player",
                        &truncate_menu_label(&a.name, 26),
                        &format!(
                            "Streaming & playing [{}] on {}",
                            a.category,
                            if self.anim_target_npc { "Nearest NPC" } else { "Player" }
                        ),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::StopCatalogAnim(immediate) => {
                let _ = hook::enqueue(MainThreadCmd::StopScriptedAnim {
                    nearest_npc: self.anim_target_npc,
                    immediate,
                });
                self.push_toast(
                    "Animation Player",
                    "Animation Stopped",
                    if immediate {
                        "Cleared Primary & Secondary animation tasks immediately"
                    } else {
                        "Cleared Primary & Secondary animation tasks smoothly"
                    },
                    Duration::from_secs(2),
                    false,
                );
            }
            Action::OpenWardrobeCategory(i) => {
                self.wardrobe_cat = i % WARDROBE_CATEGORIES.len();
                let mp = self.effective_active_metaped_type();
                self.wardrobe_cat_items = wardrobe_category_items(
                    &self.wardrobe_items_catalog,
                    &WARDROBE_CATEGORIES[self.wardrobe_cat],
                    mp,
                );
                self.wardrobe_hover = None;
                self.wardrobe_tried = None;
                self.wardrobe_choice = None;
                let mut cat_hashes: Vec<u32> = self
                    .wardrobe_cat_items
                    .iter()
                    .filter_map(|&i| self.wardrobe_items_catalog.get(i))
                    .map(|it| it.cat_hash)
                    .filter(|&h| h != 0)
                    .collect();
                cat_hashes.sort_unstable();
                cat_hashes.dedup();
                hook::set_wardrobe_category_hashes(cat_hashes);
                let _ = hook::enqueue(MainThreadCmd::WardrobeBegin { cat: self.wardrobe_cat as u8 });
                self.wardrobe_session = true;
                self.enter_sub(SubmenuId::WardrobeCategory);
            }
            Action::RemoveWardrobeCategory => {
                let cat = &WARDROBE_CATEGORIES[self.wardrobe_cat % WARDROBE_CATEGORIES.len()];
                self.wardrobe_choice = Some(hook::WardrobeEnd::Nothing);
                if self.wardrobe_tried != Some(WARDROBE_NONE_ROW) {
                    let _ = hook::enqueue(MainThreadCmd::WardrobeFinish {
                        cat: self.wardrobe_cat as u8,
                        end: hook::WardrobeEnd::Nothing,
                    });
                    self.wardrobe_tried = Some(WARDROBE_NONE_ROW);
                }
                self.push_toast("Wardrobe", "", &format!("No {}.", cat.none_desc.trim_start_matches("the ")), Duration::from_secs(2), true);
            }
            Action::StartPhotoStudio(retake_all) => {
                let dir = self.stuff_dir.join("Previews").join("vehicles");
                let hashes: Vec<u64> = self
                    .live_vehicles
                    .iter()
                    .filter(|v| !v.category.to_ascii_lowercase().contains("train"))
                    .filter(|v| retake_all || !dir.join(format!("{:016x}.png", v.hash64)).exists())
                    .map(|v| v.hash64)
                    .collect();
                if hashes.is_empty() {
                    self.push_toast("Photo Studio", "", "Every vehicle already has a photo.", Duration::from_secs(4), true);
                } else {
                    self.close_menu();
                    let clock = self.world.clock_hms;
                    self.photo_studio_was_running = true;
                    if !hook::start_photo_booth(hashes, dir, clock) {
                        self.photo_studio_was_running = false;
                        self.push_toast("Photo Studio", "", "Couldn't start: the game hook isn't active.", Duration::from_secs(4), true);
                    }
                }
            }
            Action::SnapVehicleThumbnail => {
                let cur_veh = self.world.current_veh_ptr;
                let hash = if cur_veh > 0x10000
                    && let Some(mi) = trainer::safe_read::<u64>((cur_veh + 0x20) as usize)
                    && mi > 0x10000
                {
                    trainer::safe_read::<u64>((mi + 0x60) as usize).unwrap_or(0)
                } else {
                    0
                };
                let slug = self
                    .live_vehicles
                    .iter()
                    .find(|v| hash != 0 && v.hash64 == hash)
                    .map(|v| slugify(&v.name))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        if hash != 0 {
                            format!("{hash:016x}")
                        } else {
                            "live_vehicle_snap".into()
                        }
                    });
                let dst = self
                    .stuff_dir
                    .join("Previews")
                    .join("vehicles")
                    .join(format!("{slug}.png"));
                super::gpu::request_preview_snap(dst);
                self.push_toast(
                    "Vehicle Thumbnail",
                    "320x180 PNG Saved",
                    &format!("Captured Previews/vehicles/{slug}.png (toggle Show Previews in Settings)"),
                    Duration::from_secs(4),
                    true,
                );
            }
            // ==================== WAVE 4 ACTIONS ====================
            Action::ScanLiveStats => {
                if hook::enqueue(MainThreadCmd::ScanLiveStats) {
                    self.push_toast(
                        "Engine Stats",
                        "Scanning CStatMap...",
                        "Walking SwissTable for Fitness, Relationship, Criminal & Engine stats",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::DumpLiveStatsTsv => {
                let stats = hook::cached_live_stats();
                if stats.is_empty() {
                    let _ = hook::enqueue(MainThreadCmd::ScanLiveStats);
                    self.push_toast(
                        "Engine Stats",
                        "Scanning First",
                        "Requested CStatMap scan — click Dump again in 1 second",
                        Duration::from_secs(3),
                        false,
                    );
                } else {
                    match trainer::save_live_stats_dump(&self.stuff_dir, &stats) {
                        Ok(_) => self.push_toast(
                            "Engine Stats",
                            "TSV Dump Saved",
                            &format!("Wrote {} stats to GotTwoApples/live_stats_dump.tsv", stats.len()),
                            Duration::from_secs(4),
                            true,
                        ),
                        Err(e) => self.push_toast(
                            "Engine Stats",
                            "Dump Error",
                            &format!("Failed to write live_stats_dump.tsv: {e}"),
                            Duration::from_secs(4),
                            false,
                        ),
                    }
                }
            }
            Action::CycleCalorieBalance => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                let idx = ((self.calorie_balance_mode + 1) + d).rem_euclid(3);
                self.calorie_balance_mode = idx - 1;
                self.sync_body_and_nutrition(true);
            }
            Action::AdjustStrengthLevel => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.strength_level = (self.strength_level + d).clamp(1, 5);
                let (_, _, mus_w, _) =
                    hook::map_gym_level_to_morph(self.gym_fat_level, self.strength_level);
                self.body_muscle = mus_w;
                let _ = hook::enqueue(MainThreadCmd::SetGymFitnessLevels {
                    fat_lvl: self.gym_fat_level,
                    muscle_lvl: self.strength_level,
                    cardio_lvl: self.cardio_level,
                    focus_lvl: self.focus_level,
                    sync_body: true,
                });
            }
            Action::AdjustCardioLevel => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.cardio_level = (self.cardio_level + d).clamp(1, 5);
                let _ = hook::enqueue(MainThreadCmd::SetGymFitnessLevels {
                    fat_lvl: self.gym_fat_level,
                    muscle_lvl: self.strength_level,
                    cardio_lvl: self.cardio_level,
                    focus_lvl: self.focus_level,
                    sync_body: false,
                });
            }
            Action::AdjustFocusLevel => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.focus_level = (self.focus_level + d).clamp(1, 5);
                let _ = hook::enqueue(MainThreadCmd::SetGymFitnessLevels {
                    fat_lvl: self.gym_fat_level,
                    muscle_lvl: self.strength_level,
                    cardio_lvl: self.cardio_level,
                    focus_lvl: self.focus_level,
                    sync_body: false,
                });
            }
            Action::AdjustGymFatLevel => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.gym_fat_level = (self.gym_fat_level + d).clamp(1, 5);
                let (fat_w, _, _, _) =
                    hook::map_gym_level_to_morph(self.gym_fat_level, self.strength_level);
                self.body_fat = fat_w;
                let _ = hook::enqueue(MainThreadCmd::SetGymFitnessLevels {
                    fat_lvl: self.gym_fat_level,
                    muscle_lvl: self.strength_level,
                    cardio_lvl: self.cardio_level,
                    focus_lvl: self.focus_level,
                    sync_body: true,
                });
            }
            Action::MaxAllGymStats => {
                self.gym_fat_level = 3;
                self.strength_level = 5;
                self.cardio_level = 5;
                self.focus_level = 5;
                let (fat_w, _, mus_w, _) = hook::map_gym_level_to_morph(3, 5);
                self.body_fat = fat_w;
                self.body_muscle = mus_w;
                let _ = hook::enqueue(MainThreadCmd::SetGymFitnessLevels {
                    fat_lvl: 3,
                    muscle_lvl: 5,
                    cardio_lvl: 5,
                    focus_lvl: 5,
                    sync_body: true,
                });
                self.push_toast(
                    "Gym & Fitness",
                    "Max Lv. 5 Applied",
                    "Muscle=5, Cardio=5, Focus=5, Athletic Fat=3, Max Attribute Bars=100 & 3D body synced",
                    Duration::from_secs(4),
                    true,
                );
            }
            Action::AdjustBodyHeightCm => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.body_height_cm = (self.body_height_cm as i32 + d * 2).clamp(120, 240) as u32;
                let _ = hook::enqueue(MainThreadCmd::ApplyPedHeightCm(self.body_height_cm));
            }
            Action::CycleOfficialBodyShape => {
                let n = trainer::OFFICIAL_BODY_SHAPE_PRESETS.len() as i32;
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.official_body_shape_idx =
                    ((self.official_body_shape_idx as i32 + d).rem_euclid(n)) as usize;
            }
            Action::ApplyOfficialBodyShape => {
                let idx = self.official_body_shape_idx % trainer::OFFICIAL_BODY_SHAPE_PRESETS.len();
                let spec = trainer::OFFICIAL_BODY_SHAPE_PRESETS[idx];
                self.body_fat = spec.fat;
                self.body_muscle = spec.muscle;
                let _ = hook::enqueue(MainThreadCmd::ApplyOfficialBodyShapePreset(idx));
                self.sync_body_and_nutrition(false);
                self.push_toast(
                    "Body Shape",
                    spec.label,
                    "Applied official BodyShapePreset across mesh, MetaPed expressions & stats",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::SyncBodyNutritionNow => {
                self.sync_body_and_nutrition(true);
                self.push_toast(
                    "Body & Nutrition",
                    "Synced Live",
                    &format!(
                        "Fat {:+.2}, Muscle {:+.2}, {}cm | STR {} CAR {} FOC {} synced",
                        self.body_fat,
                        self.body_muscle,
                        self.body_height_cm,
                        self.strength_level,
                        self.cardio_level,
                        self.focus_level
                    ),
                    Duration::from_secs(4),
                    true,
                );
            }
            Action::AdjustRelationshipTier => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.relationship_tier = (self.relationship_tier + d).rem_euclid(5);
            }
            Action::AdjustRelationshipScore => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                if self.relationship_score < 0 {
                    self.relationship_score = if d > 0 { 50 } else { 100 };
                } else {
                    let next = self.relationship_score + d * 5;
                    self.relationship_score = if next < 0 { -1 } else { next.min(100) };
                }
            }
            Action::ApplyRelationshipProfile => {
                let mode = self.relationship_tier.clamp(0, 4) as u8;
                if hook::enqueue(MainThreadCmd::ApplyRelationshipStatus {
                    mode,
                    custom_score: self.relationship_score,
                    locked: self.rel_locked,
                }) {
                    let lbl = match mode {
                        0 => "Frosty (Broken)".to_string(),
                        m => format!("{m}/4"),
                    };
                    self.push_toast(
                        "Relationship Status",
                        "Saved Live",
                        &format!(
                            "Applied {} ({}) directly to save-persisted Relationship manager",
                            lbl,
                            if self.relationship_score < 0 {
                                "Auto Midpoint".into()
                            } else {
                                format!("Score {}", self.relationship_score)
                            }
                        ),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::AdjustCriminalTier => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.criminal_tier = (self.criminal_tier + d).rem_euclid(6);
            }
            Action::AdjustCriminalScore => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.temp_raw_score = (self.temp_raw_score + (d as f32) * 10.0).clamp(-250.0, 50.0);
                self.criminal_tier = 5; // Switch to Custom Raw Score when manually dragged
            }
            Action::ApplyCriminalProfile => {
                let preset_hud = if self.criminal_tier <= 4 {
                    self.criminal_tier as i8
                } else {
                    -1
                };
                if hook::enqueue(MainThreadCmd::ApplyTemperamentProfile {
                    target: self.temp_target_idx,
                    preset_hud,
                    raw_score: self.temp_raw_score,
                    locked: self.temp_locked,
                }) {
                    self.push_toast(
                        "Criminal Profile",
                        "Saved Live",
                        &format!(
                            "Applied Temperament ({}) directly to save-persisted manager (zero lifetime stat clobber)",
                            if preset_hud >= 0 {
                                format!("HUD Tier {preset_hud}")
                            } else {
                                format!("Raw {:+.0}", self.temp_raw_score)
                            }
                        ),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::CycleLiveStatFilter => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.live_stat_filter_idx =
                    ((self.live_stat_filter_idx as i32 + d).rem_euclid(5)) as usize;
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::ClearLiveStatSearch => {
                self.live_stat_search.clear();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::CycleLiveStatStep => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.live_stat_step_idx =
                    ((self.live_stat_step_idx as i32 + d).rem_euclid(5)) as usize;
            }
            Action::EditLiveStat(orig_idx) => {
                const STAT_STEPS: [i32; 5] = [1, 5, 10, 25, 100];
                let step = STAT_STEPS[self.live_stat_step_idx % STAT_STEPS.len()];
                let all = hook::cached_live_stats();
                if let Some(entry) = all.get(orig_idx) {
                    let delta = if step_dir == 0 { step } else { step * step_dir };
                    match entry.base_type {
                        2 => {
                            let _ = hook::enqueue(MainThreadCmd::StatIncFloat {
                                id: entry.id,
                                delta: delta as f32,
                            });
                        }
                        4 => {
                            let _ = hook::enqueue(MainThreadCmd::StatSetBool {
                                id: entry.id,
                                val: !entry.bool_val,
                            });
                        }
                        _ => {
                            let _ = hook::enqueue(MainThreadCmd::StatIncInt {
                                id: entry.id,
                                delta,
                            });
                        }
                    }
                }
            }
            Action::AdjustVehBf1Slot => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.veh_bf1_slot = ((self.veh_bf1_slot as i32 + d).rem_euclid(32)) as u32;
            }
            Action::ToggleVehBf1Selected => {
                let bit = self.veh_bf1_slot & 31;
                self.veh_bf1_mask ^= 1u32 << bit;
                let enable = (self.veh_bf1_mask & (1u32 << bit)) != 0;
                let _ = hook::enqueue(MainThreadCmd::VehicleSetExtraBitfield {
                    field: 1,
                    bit,
                    enable,
                });
            }
            Action::AdjustVehBf2Slot => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.veh_bf2_slot = ((self.veh_bf2_slot as i32 + d).rem_euclid(32)) as u32;
            }
            Action::ToggleVehBf2Selected => {
                let bit = self.veh_bf2_slot & 31;
                self.veh_bf2_mask ^= 1u32 << bit;
                let enable = (self.veh_bf2_mask & (1u32 << bit)) != 0;
                let _ = hook::enqueue(MainThreadCmd::VehicleSetExtraBitfield {
                    field: 2,
                    bit,
                    enable,
                });
            }
            Action::AdjustVehWheelTypeId => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.veh_wheel_type_id = ((self.veh_wheel_type_id as i32 + d).rem_euclid(13)) as u32;
                // Sync matched wheel grip & Bitfield 1 extra indicator safely on road vehicles
                let grip = match self.veh_wheel_type_id {
                    0 | 7 | 9 => 1.15,  // Sport / High End / Street
                    10 => 1.35,         // Track
                    4 => 1.05,          // Offroad
                    5 => 0.85,          // Tuner Drift
                    _ => 1.0,
                };
                self.veh_grip_mult = grip;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGripMult(grip));
            }
            Action::AdjustVehPaintId(slot) => {
                let s = (slot as usize).min(3);
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.veh_paint_ids[s] = ((self.veh_paint_ids[s] as i32 + d).rem_euclid(160)) as u8;
                let _ = hook::enqueue(MainThreadCmd::VehicleSetPaintPresetId {
                    slot: s as u8,
                    id: self.veh_paint_ids[s],
                });
            }
            Action::CycleVehSmokePreset => {
                const SMOKE_RGBS: [[u8; 3]; 8] = [
                    [255, 255, 255],
                    [242, 20, 30],
                    [12, 140, 255],
                    [30, 245, 64],
                    [255, 36, 166],
                    [255, 122, 12],
                    [255, 220, 20],
                    [15, 15, 20],
                ];
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.veh_smoke_preset_idx =
                    ((self.veh_smoke_preset_idx as i32 + d).rem_euclid(SMOKE_RGBS.len() as i32))
                        as usize;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTireSmokeRgb(
                    SMOKE_RGBS[self.veh_smoke_preset_idx],
                ));
            }
            Action::CycleNpcWeaponRadius => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.npc_weapon_radius_idx =
                    ((self.npc_weapon_radius_idx as i32 + d).rem_euclid(4)) as usize;
            }
            Action::AssignSelectedWeaponNearestNpc => {
                const NPC_RADII: [f32; 4] = [15.0, 30.0, 45.0, 80.0];
                let (hash32, name) = self.selected_ped_weapon();
                let rad = NPC_RADII[self.npc_weapon_radius_idx % NPC_RADII.len()];
                if hash32 != 0
                    && hook::enqueue(MainThreadCmd::AssignWeaponNearestNpc {
                        weapon_hash32: hash32,
                        max_radius: rad,
                    })
                {
                    self.push_toast(
                        "NPC Weapons",
                        "Armed Nearest NPC",
                        &format!("Equipped {name} onto nearest alive human NPC within {rad:.0}m"),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::AssignSelectedWeaponNearbyNpcs => {
                const NPC_RADII: [f32; 4] = [15.0, 30.0, 45.0, 80.0];
                let (hash32, name) = self.selected_ped_weapon();
                let rad = NPC_RADII[self.npc_weapon_radius_idx % NPC_RADII.len()];
                if hash32 != 0
                    && hook::enqueue(MainThreadCmd::AssignWeaponNearbyNpcs {
                        weapon_hash32: hash32,
                        max_radius: rad,
                        max_count: 16,
                    })
                {
                    self.push_toast(
                        "NPC Weapons",
                        "Armed Nearby NPCs",
                        &format!("Equipped {name} onto up to 16 human NPCs within {rad:.0}m"),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::DisarmNearestNpc => {
                const NPC_RADII: [f32; 4] = [15.0, 30.0, 45.0, 80.0];
                let rad = NPC_RADII[self.npc_weapon_radius_idx % NPC_RADII.len()];
                if hook::enqueue(MainThreadCmd::DisarmNearestNpc { max_radius: rad }) {
                    self.push_toast(
                        "NPC Weapons",
                        "Disarmed Nearest NPC",
                        &format!("Removed all weapons from nearest human NPC within {rad:.0}m"),
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            Action::DisarmNearbyNpcs => {
                const NPC_RADII: [f32; 4] = [15.0, 30.0, 45.0, 80.0];
                let rad = NPC_RADII[self.npc_weapon_radius_idx % NPC_RADII.len()];
                if hook::enqueue(MainThreadCmd::DisarmNearbyNpcs {
                    max_radius: rad,
                    max_count: 16,
                }) {
                    self.push_toast(
                        "NPC Weapons",
                        "Disarmed Nearby NPCs",
                        &format!("Removed all weapons from up to 16 human NPCs within {rad:.0}m"),
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            // Wave 5 (`v2.5.0`): Non-Blocking Async Mission Launcher & RAM-Safe Chaos Randomizer
            Action::CycleMissionChapter => {
                let n = self.mission_chapters.len().max(1);
                self.mission_chapter_idx = if dir < 0 {
                    (self.mission_chapter_idx + n - 1) % n
                } else {
                    (self.mission_chapter_idx + 1) % n
                };
                self.rebuild_mission_filter();
            }
            Action::ClearMissionSearch => {
                self.mission_search.clear();
                self.rebuild_mission_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::LaunchCatalogMission(orig_idx) => {
                if let Some(m) = self.mission_catalog.get(orig_idx).cloned() {
                    if m.script_hash == 0 {
                        self.push_toast(
                            "Mission Launcher",
                            "Missing Hash",
                            "Selected mission has no script hash.",
                            Duration::from_secs(3),
                            false,
                        );
                    } else if hook::enqueue(MainThreadCmd::LaunchMissionScript {
                        script_hash32: m.script_hash,
                    }) {
                        self.last_mission_label = format!("[{}] {}", m.chapter, m.name);
                        self.push_toast(
                            "Mission & Script Launcher",
                            &m.chapter,
                            &format!(
                                "Starting '{}' (0x{:08X}) — standalone scripts run live; story entries open Story Recap.",
                                m.name, m.script_hash
                            ),
                            Duration::from_secs(4),
                            true,
                        );
                    } else {
                        self.push_toast(
                            "Mission Launcher",
                            "Hook Off",
                            "Enable Main-Thread Hook in RVA Inspector first.",
                            Duration::from_secs(4),
                            false,
                        );
                    }
                }
            }
            Action::LaunchNextShuffledMission => {
                let target_idx = if !self.filtered_mission_indices.is_empty() {
                    self.mission_shuffle_bag
                        .next_index(self.filtered_mission_indices.len())
                        .and_then(|pos| self.filtered_mission_indices.get(pos).copied())
                } else {
                    self.mission_shuffle_bag
                        .next_index(self.mission_catalog.len())
                };
                if let Some(orig_idx) = target_idx
                    && let Some(m) = self.mission_catalog.get(orig_idx).cloned()
                {
                    let pool_len = if !self.filtered_mission_indices.is_empty() {
                        self.filtered_mission_indices.len()
                    } else {
                        self.mission_catalog.len()
                    };
                    let rem = self.mission_shuffle_bag.remaining(pool_len);
                    if hook::enqueue(MainThreadCmd::LaunchMissionScript {
                        script_hash32: m.script_hash,
                    }) {
                        self.last_mission_label = format!("[{}] {}", m.chapter, m.name);
                        self.push_toast(
                            "Mission Shuffle",
                            &format!("{} ({rem}/{pool_len} left)", m.chapter),
                            &format!("Async streaming '{}' (0x{:08X})...", m.name, m.script_hash),
                            Duration::from_secs(4),
                            true,
                        );
                    } else {
                        self.push_toast(
                            "Mission Launcher",
                            "Hook Off",
                            "Enable Main-Thread Hook in RVA Inspector first.",
                            Duration::from_secs(4),
                            false,
                        );
                    }
                } else {
                    self.push_toast(
                        "Mission Launcher",
                        "Catalog Empty",
                        "Load Schema v3 names.json in GotTwoApples/ and press Ctrl+F7.",
                        Duration::from_secs(4),
                        false,
                    );
                }
            }
            Action::AbortActiveMission => {
                if hook::enqueue(MainThreadCmd::AbortLaunchedMission) {
                    self.push_toast(
                        "Mission Launcher",
                        "Aborted",
                        "Cancelled pending stream & terminated active launched mission thread",
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            Action::RefreshMissionStatus => {
                let _ = hook::enqueue(MainThreadCmd::PollMissionActiveStatus);
                let st = hook::wave5_status();
                self.push_toast(
                    "Mission Launcher",
                    if st.mission_active { "Mission Active" } else { "Mission Idle" },
                    &format!(
                        "Active: 0x{:08X} | Thread #{} | Launched: {} | UI={}",
                        st.active_mission_hash,
                        st.last_launched_thread_id,
                        st.missions_launched_ok,
                        st.ui_replay_ret
                    ),
                    Duration::from_secs(3),
                    st.mission_active,
                );
            }
            Action::DumpScriptStoreDiag => {
                if hook::enqueue(MainThreadCmd::DumpScriptStoreDiag) {
                    self.push_toast(
                        "Mission Launcher",
                        "Script Store Dump",
                        "Queued 1 ms read-only dump to GotTwoApples/script_store_dump.txt",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ToggleChaosMaster => {
                const INTERVAL_TICKS: [u32; 4] = [60, 90, 150, 240];
                self.chaos_master = !self.chaos_master;
                if self.chaos_master {
                    self.chaos_street_vehs = true;
                    self.chaos_npc_weapons = true;
                    self.chaos_police_vehs = true;
                    if self.live_vehicles.is_empty() {
                        self.rescan_live_vehicles(true);
                    }
                    if self.live_weapons.is_empty() {
                        self.rescan_live_weapons(true, false);
                    }
                    self.sync_chaos_catalogs();
                    let ticks = INTERVAL_TICKS[self.chaos_street_interval_idx % INTERVAL_TICKS.len()];
                    let _ = hook::enqueue(MainThreadCmd::SetChaosStreetIntervalTicks(ticks));
                } else {
                    self.chaos_street_vehs = false;
                    self.chaos_npc_weapons = false;
                    self.chaos_police_vehs = false;
                    self.chaos_auto_mission = false;
                }
                self.sync_hook_loops();
                self.push_toast(
                    "Chaos Randomizer",
                    if self.chaos_master { "MASTER ON" } else { "MASTER OFF" },
                    if self.chaos_master {
                        "Random Street Vehicles (<=6 FIFO), NPC/Cop Weapons & Police Swaps ACTIVE"
                    } else {
                        "All Chaos Randomizer loops stopped cleanly."
                    },
                    Duration::from_secs(3),
                    self.chaos_master,
                );
            }
            Action::ToggleChaosStreetVehs => {
                const INTERVAL_TICKS: [u32; 4] = [60, 90, 150, 240];
                self.chaos_street_vehs = !self.chaos_street_vehs;
                self.chaos_master = self.chaos_street_vehs
                    || self.chaos_npc_weapons
                    || self.chaos_police_vehs
                    || self.chaos_auto_mission;
                if self.chaos_street_vehs {
                    if self.live_vehicles.is_empty() {
                        self.rescan_live_vehicles(true);
                    }
                    self.sync_chaos_catalogs();
                    let ticks = INTERVAL_TICKS[self.chaos_street_interval_idx % INTERVAL_TICKS.len()];
                    let _ = hook::enqueue(MainThreadCmd::SetChaosStreetIntervalTicks(ticks));
                }
                self.sync_hook_loops();
            }
            Action::CycleChaosStreetInterval => {
                const INTERVAL_TICKS: [u32; 4] = [60, 90, 150, 240];
                let n = INTERVAL_TICKS.len();
                self.chaos_street_interval_idx = if dir < 0 {
                    (self.chaos_street_interval_idx + n - 1) % n
                } else {
                    (self.chaos_street_interval_idx + 1) % n
                };
                let ticks = INTERVAL_TICKS[self.chaos_street_interval_idx];
                let _ = hook::enqueue(MainThreadCmd::SetChaosStreetIntervalTicks(ticks));
            }
            Action::TriggerChaosStreetVehNow => {
                if self.live_vehicles.is_empty() {
                    self.rescan_live_vehicles(true);
                }
                self.sync_chaos_catalogs();
                if hook::enqueue(MainThreadCmd::TriggerChaosStreetVehicleNow) {
                    self.push_toast(
                        "Chaos Vehicles",
                        "Spawning Now",
                        "Queued random painted street vehicle inside the <=6 FIFO ring",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ToggleChaosNpcWeapons => {
                self.chaos_npc_weapons = !self.chaos_npc_weapons;
                self.chaos_master = self.chaos_street_vehs
                    || self.chaos_npc_weapons
                    || self.chaos_police_vehs
                    || self.chaos_auto_mission;
                if self.chaos_npc_weapons {
                    if self.live_weapons.is_empty() {
                        self.rescan_live_weapons(true, false);
                    }
                    self.sync_chaos_catalogs();
                }
                self.sync_hook_loops();
            }
            Action::TriggerChaosNpcWeaponsNow => {
                if self.live_weapons.is_empty() {
                    self.rescan_live_weapons(true, false);
                }
                self.sync_chaos_catalogs();
                if hook::enqueue(MainThreadCmd::TriggerChaosNpcWeaponsNow) {
                    self.push_toast(
                        "Chaos NPC Weapons",
                        "Armed Nearby",
                        "Assigned random weapons to nearby human NPCs & cops (animals skipped)",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ToggleChaosPoliceVehs => {
                self.chaos_police_vehs = !self.chaos_police_vehs;
                self.chaos_master = self.chaos_street_vehs
                    || self.chaos_npc_weapons
                    || self.chaos_police_vehs
                    || self.chaos_auto_mission;
                if self.chaos_police_vehs {
                    if self.live_vehicles.is_empty() {
                        self.rescan_live_vehicles(true);
                    }
                    self.sync_chaos_catalogs();
                }
                self.sync_hook_loops();
            }
            Action::TriggerChaosPoliceSwapNow => {
                if self.live_vehicles.is_empty() {
                    self.rescan_live_vehicles(true);
                }
                self.sync_chaos_catalogs();
                if hook::enqueue(MainThreadCmd::TriggerChaosPoliceSwapNow) {
                    self.push_toast(
                        "Chaos Police",
                        "Scanning Law Vehicles",
                        "Repainting & chaos-swapping nearby police/siren vehicles inside <=6 FIFO ring",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ToggleChaosAutoMission => {
                self.chaos_auto_mission = !self.chaos_auto_mission;
                self.chaos_master = self.chaos_street_vehs
                    || self.chaos_npc_weapons
                    || self.chaos_police_vehs
                    || self.chaos_auto_mission;
                if self.chaos_auto_mission {
                    self.sync_chaos_catalogs();
                }
                self.sync_hook_loops();
                self.push_toast(
                    "Chaos Auto-Mission",
                    if self.chaos_auto_mission { "ON" } else { "OFF" },
                    if self.chaos_auto_mission {
                        "Will asynchronously launch next shuffled mission after mission completion"
                    } else {
                        "Auto-shuffle next mission disabled."
                    },
                    Duration::from_secs(3),
                    self.chaos_auto_mission,
                );
            }
            Action::ClearChaosVehiclesAndReset => {
                self.chaos_master = false;
                self.chaos_street_vehs = false;
                self.chaos_npc_weapons = false;
                self.chaos_police_vehs = false;
                self.chaos_auto_mission = false;
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::ClearChaosVehicles);
                self.push_toast(
                    "Chaos Randomizer",
                    "Cleared & Reset",
                    "Stopped all chaos loops, evicted tracked chaos vehicles & reset NPC ring",
                    Duration::from_secs(3),
                    false,
                );
            }
            // Wave 6 (`v2.6.0`): Clone Key Bypass, Granular Body Morphs, Tattoo Studio, Pause Mission Controls, Exact RelTempMgr
            Action::ToggleDisableCloneKey => {
                self.disable_clone_key = !self.disable_clone_key;
                self.cfg.disable_clone_key = self.disable_clone_key;
                if self.cfg.sync_with_config {
                    let _ = self.cfg.save(&self.stuff_dir);
                }
                let _ = hook::enqueue(MainThreadCmd::SetDisableCloneKey(self.disable_clone_key));
                self.sync_hook_loops();
                self.push_toast(
                    "Keyless / Immobilizer",
                    if self.disable_clone_key { "BYPASS ON" } else { "BYPASS OFF" },
                    if self.disable_clone_key {
                        "Global keyless/immobilizer bypass ACTIVE for spawned, driven & nearby (14m) vehicles"
                    } else {
                        "Global keyless/immobilizer check restored cleanly."
                    },
                    Duration::from_secs(3),
                    self.disable_clone_key,
                );
            }
            Action::BypassCurrentOrNearestVehCloneKey => {
                if hook::enqueue(MainThreadCmd::BypassCurrentOrNearestVehCloneKey) {
                    self.push_toast(
                        "Vehicle Immobilizer",
                        "Hotwired & Unlocked",
                        "Bypassed ignition immobilizer flags & unlocked doors on current + nearby vehicles",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::GrantPedKeyCloner => {
                if hook::enqueue(MainThreadCmd::GrantPedKeyCloner) {
                    self.push_toast(
                        "Player Capabilities",
                        "Key Cloner Granted",
                        "Granted Key Cloner & Lockpick capabilities on local protagonist",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::CycleBodyMorphRegion => {
                let n = self.body_morph_regions.len().max(1);
                self.body_morph_region_idx = if dir < 0 {
                    (self.body_morph_region_idx + n - 1) % n
                } else {
                    (self.body_morph_region_idx + 1) % n
                };
                self.rebuild_body_morph_filter();
            }
            Action::AdjustBodyMorph(orig_idx) => {
                if let Some(m) = self.body_morph_catalog.get(orig_idx) {
                    if self.body_morph_values.len() <= orig_idx {
                        self.body_morph_values.resize(self.body_morph_catalog.len(), 0.0);
                    }
                    let (lo, hi) = if self.body_morph_overdrive {
                        (-1.5f32, 2.0f32)
                    } else {
                        (m.min.min(-1.0), m.max.max(1.0))
                    };
                    let d = if step_dir == 0 { 1 } else { step_dir };
                    let next = (self.body_morph_values[orig_idx] + (d as f32) * 0.05).clamp(lo, hi);
                    let snapped = (next * 20.0).round() / 20.0;
                    self.body_morph_values[orig_idx] = snapped;
                    let _ = hook::enqueue(MainThreadCmd::SetGranularBodyMorph {
                        expr_hash: m.expr_hash,
                        value: snapped,
                        nearest_npc: self.body_morph_target_npc,
                    });
                }
            }
            Action::ToggleBodyMorphOverdrive => {
                self.body_morph_overdrive = !self.body_morph_overdrive;
            }
            Action::ToggleBodyMorphTargetNpc => {
                self.body_morph_target_npc = !self.body_morph_target_npc;
            }
            Action::ResetAllBodyMorphs => {
                for v in &mut self.body_morph_values {
                    *v = 0.0;
                }
                if hook::enqueue(MainThreadCmd::ResetAllGranularBodyMorphs {
                    nearest_npc: self.body_morph_target_npc,
                }) {
                    self.push_toast(
                        "Body Morphs",
                        "Reset Complete",
                        if self.body_morph_target_npc {
                            "Reset all 27 body proportion morphs on nearest human NPC"
                        } else {
                            "Reset all 27 body proportion morphs to 0.0 on Player"
                        },
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            Action::CycleTattooZone => {
                let n = self.tattoo_zones.len().max(1);
                self.tattoo_zone_idx = if dir < 0 {
                    (self.tattoo_zone_idx + n - 1) % n
                } else {
                    (self.tattoo_zone_idx + 1) % n
                };
                self.rebuild_tattoo_filter();
            }
            Action::ClearTattooSearch => {
                self.tattoo_search.clear();
                self.rebuild_tattoo_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::ToggleTattooTargetNpc => {
                self.tattoo_target_npc = !self.tattoo_target_npc;
            }
            Action::ApplyCatalogTattoo(orig_idx) => {
                if let Some(t) = self.tattoo_catalog.get(orig_idx).cloned() {
                    if hook::enqueue(MainThreadCmd::EquipMetaPedItem {
                        item_hash: t.item_hash,
                        var_hash: 0,
                        nearest_npc: self.tattoo_target_npc,
                    }) {
                        self.push_toast(
                            "Tattoo Studio",
                            &t.zone,
                            &format!(
                                "Applying '{}' on {}",
                                t.name,
                                if self.tattoo_target_npc { "Nearest NPC" } else { "Player" }
                            ),
                            Duration::from_secs(3),
                            true,
                        );
                    }
                }
            }
            Action::RemoveAllTattoos => {
                if hook::enqueue(MainThreadCmd::RemoveAllTattoos {
                    nearest_npc: self.tattoo_target_npc,
                }) {
                    self.push_toast(
                        "Tattoo Studio",
                        "Removed All Tattoos",
                        if self.tattoo_target_npc {
                            "Atomic 1-call removal across all 140 tattoo slots on Nearest NPC"
                        } else {
                            "Atomic 1-call removal across all 140 tattoo slots on Player"
                        },
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::RemoveCurrentZoneTattoos => {
                let cmd = if self.tattoo_zone_idx == 0 {
                    MainThreadCmd::RemoveAllTattoos {
                        nearest_npc: self.tattoo_target_npc,
                    }
                } else {
                    MainThreadCmd::RemoveTattooZone {
                        zone_idx: (self.tattoo_zone_idx - 1) as u16,
                        nearest_npc: self.tattoo_target_npc,
                    }
                };
                if hook::enqueue(cmd) {
                    let zone = self
                        .tattoo_zones
                        .get(self.tattoo_zone_idx)
                        .map(String::as_str)
                        .unwrap_or("All");
                    self.push_toast(
                        "Tattoo Studio",
                        "Zone Cleared",
                        &format!("Removed {zone} tattoos cleanly"),
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            Action::DispatchPauseMissionAction(action_code) => {
                if hook::enqueue(MainThreadCmd::DispatchPauseMenuMissionAction(action_code)) {
                    let name = match action_code {
                        0 => "Skip Current Stage / Checkpoint",
                        1 => "Restart Current Stage",
                        2 => "Restart Current Mission",
                        _ => "Quit Active Mission",
                    };
                    self.push_toast(
                        "Active Mission Control",
                        name,
                        "Dispatched official Pause-Menu event on Pause channel",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ToggleRelationshipLock => {
                self.rel_locked = !self.rel_locked;
                let _ = hook::enqueue(MainThreadCmd::SetRelationshipLock(self.rel_locked));
                self.sync_hook_loops();
                self.push_toast(
                    "Relationship Lock",
                    if self.rel_locked { "LOCKED" } else { "UNLOCKED" },
                    if self.rel_locked {
                        "Native Relationship freeze flag + drift guard ENGAGED"
                    } else {
                        "Relationship unlocked for normal story progression."
                    },
                    Duration::from_secs(3),
                    self.rel_locked,
                );
            }
            Action::CycleTemperamentTarget => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.temp_target_idx = (self.temp_target_idx as i32 + d).rem_euclid(4) as u8;
            }
            Action::ToggleTemperamentLock => {
                self.temp_locked = !self.temp_locked;
                let _ = hook::enqueue(MainThreadCmd::SetTemperamentLock {
                    target: self.temp_target_idx,
                    locked: self.temp_locked,
                });
                self.sync_hook_loops();
                self.push_toast(
                    "Criminal Profile Lock",
                    if self.temp_locked { "LOCKED" } else { "UNLOCKED" },
                    if self.temp_locked {
                        "Native Temperament lock mode (3) + drift guard ENGAGED"
                    } else {
                        "Temperament unlocked for normal gameplay shifts."
                    },
                    Duration::from_secs(3),
                    self.temp_locked,
                );
            }
            Action::RefreshWave6Status => {
                let _ = hook::enqueue(MainThreadCmd::RefreshWave6Status);
                self.push_toast(
                    "Telemetry",
                    "Refreshed",
                    "Polled Relationship, Temperament, Keyless & Pause channel status",
                    Duration::from_secs(2),
                    false,
                );
            }
            Action::RestrainNearestPed => {
                if hook::enqueue(MainThreadCmd::RestrainNearestPed) {
                    self.push_toast("Tactical Actions", "Restrained NPC", "Forced nearest human NPC into surrender & locked in place", Duration::from_secs(3), true);
                }
            }
            Action::UnrestrainNearestPed => {
                if hook::enqueue(MainThreadCmd::UnrestrainNearestPed) {
                    self.push_toast("Tactical Actions", "Unrestrained NPC", "Removed handcuffs/ankle-binds & unfroze nearest restrained NPC", Duration::from_secs(3), true);
                }
            }
            Action::ToggleCarryNearestPed => {
                if hook::enqueue(MainThreadCmd::ToggleCarryNearestPed) {
                    self.push_toast("Tactical Actions", "Body Carry", "Toggled carrying nearest NPC on shoulder", Duration::from_secs(3), true);
                }
            }
            Action::SummonPetCompanion => {
                if self.live_peds.is_empty() {
                    self.rescan_live_peds(false);
                }
                let h = self.live_peds.first().map_or(0, |p| p.hash64);
                if hook::enqueue(MainThreadCmd::SummonPetCompanion { ped_hash64: h }) {
                    self.sync_hook_loops();
                    self.push_toast("Pet Companion", "Summoned", "Summoned an invincible tamed companion ped to follow you", Duration::from_secs(3), true);
                }
            }
            Action::ToggleRideNearestPed => {
                if hook::enqueue(MainThreadCmd::ToggleRideNearestPed) {
                    self.push_toast("AnimalRiding", "Mount / Dismount", "Toggled riding nearest ped (steer with WASD + Shift + Space)", Duration::from_secs(4), true);
                }
            }
            Action::WarpToNearestTrain => {
                if hook::enqueue(MainThreadCmd::WarpToNearestTrain) {
                    self.push_toast("Rail Transport", "Warp To Train", "Scanned Metro rail pool & warped aboard nearest train/vehicle", Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehNeonChannel(ch) => {
                let idx = ch.min(3);
                self.veh_neon_channels[idx] = !self.veh_neon_channels[idx];
                self.veh_neon_enabled = self.veh_neon_channels.iter().any(|&b| b);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonChannels(self.veh_neon_channels));
                if self.veh_neon_enabled {
                    let _ = hook::enqueue(MainThreadCmd::SetVehicleNeonRgb(self.veh_neon_rgb));
                }
            }
            Action::ToggleVehExtra(extra_id) => {
                let bit = 1u32 << extra_id.min(31);
                let next_on = (self.veh_extras_mask & bit) == 0;
                if next_on {
                    self.veh_extras_mask |= bit;
                } else {
                    self.veh_extras_mask &= !bit;
                }
                let _ = hook::enqueue(MainThreadCmd::SetVehicleExtra { extra_id, enable: next_on });
                self.push_toast("Vehicle Extras", &format!("Extra #{extra_id}"), if next_on { "Installed / Enabled" } else { "Removed / Cleared" }, Duration::from_secs(2), next_on);
            }
            Action::AdjustVehGravity => {
                self.veh_gravity_idx = ((self.veh_gravity_idx as i32 + step_dir).rem_euclid(VEH_GRAVITY_PRESETS.len() as i32)) as usize;
                let (g, lbl) = VEH_GRAVITY_PRESETS[self.veh_gravity_idx];
                let _ = hook::enqueue(MainThreadCmd::SetVehicleGravityFloat(g));
                self.push_toast("Vehicle Physics", "Native Gravity", lbl, Duration::from_secs(2), false);
            }
            Action::AdjustVehMaxSpeed => {
                self.veh_max_speed = (self.veh_max_speed + step_dir as f32 * 10.0).clamp(20.0, 220.0);
                self.sync_hook_loops();
            }
            Action::AdjustVehSlamZ => {
                self.veh_slam_z = ((self.veh_slam_z + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.veh_slam_z = self.veh_slam_z.clamp(-0.35, 0.35);
                self.sync_hook_loops();
            }
            Action::ToggleVehSlipstream => {
                self.veh_slipstream = !self.veh_slipstream;
                self.sync_hook_loops();
                self.push_toast("Vehicle Handling", if self.veh_slipstream { "Slipstream ON" } else { "Slipstream OFF" }, if self.veh_slipstream { "Auto nitro surge when drafting closely behind traffic" } else { "Slipstream disabled." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehWheelFirePtfx => {
                self.veh_wheel_fire_ptfx = !self.veh_wheel_fire_ptfx;
                self.sync_hook_loops();
                self.push_toast("PTFX Trails", if self.veh_wheel_fire_ptfx { "Wheel Trails ON" } else { "Wheel Trails OFF" }, if self.veh_wheel_fire_ptfx { "Streaming rear wheel fire/steam trails while driving" } else { "Wheel trails stopped." }, Duration::from_secs(3), false);
            }
            Action::ToggleVehTowMagnet => {
                if hook::enqueue(MainThreadCmd::ToggleVehicleTowMagnet) {
                    self.push_toast("Tow / Winch", "Tow Magnet", "Toggled magnetic tow hook on nearest vehicle behind you", Duration::from_secs(3), true);
                }
            }
            Action::ToggleVehLockState => {
                self.veh_locked = !self.veh_locked;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleLockState(self.veh_locked));
                self.push_toast("Vehicle Security", if self.veh_locked { "Doors Locked" } else { "High-Security Unlocked" }, if self.veh_locked { "Locked vehicle doors via veh_set_lock_flag." } else { "Unlocked vehicle doors via veh_set_lock_flag" }, Duration::from_secs(3), !self.veh_locked);
            }
            Action::ToggleVehEnginePower => {
                self.veh_engine_on = !self.veh_engine_on;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleEnginePower(self.veh_engine_on));
                self.push_toast("Vehicle Engine", if self.veh_engine_on { "Engine ON" } else { "Engine OFF" }, "Toggled native vehicle engine power state cleanly", Duration::from_secs(2), false);
            }
            Action::ToggleVehAlarm => {
                self.veh_alarm_on = !self.veh_alarm_on;
                let _ = hook::enqueue(MainThreadCmd::TriggerVehicleAlarm(self.veh_alarm_on));
            }
            Action::ToggleVehRadioMute => {
                self.veh_radio_muted = !self.veh_radio_muted;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleRadioMute(self.veh_radio_muted));
            }
            Action::AdjustVehTintParam => {
                self.veh_tint_param = ((self.veh_tint_param + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.veh_tint_param = self.veh_tint_param.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTintParam(self.veh_tint_param));
            }
            Action::AdjustVehAlpha => {
                self.veh_alpha = (self.veh_alpha as i32 + step_dir * 15).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleAlpha(self.veh_alpha));
            }
            Action::VehicleDoorLatch(door_idx, open) => {
                let _ = hook::enqueue(MainThreadCmd::VehicleDoorLatch { door_idx, open });
                self.push_toast("Vehicle Doors", "Door Latch", &format!("Native veh_set_door_control(door={door_idx}, open={open})"), Duration::from_secs(2), false);
            }
            Action::IgniteVehicleEngine => {
                if hook::enqueue(MainThreadCmd::IgniteVehicleEngine) {
                    self.push_toast("Vehicle Chaos", "Engine Ignited", "Ignited engine bay flames", Duration::from_secs(3), true);
                }
            }
            Action::CycleExplosionTag => {
                self.explosion_tag_idx = ((self.explosion_tag_idx as i32 + step_dir).rem_euclid(EXPLOSION_TAGS.len() as i32)) as usize;
                self.sync_hook_loops();
                let (_, lbl) = EXPLOSION_TAGS[self.explosion_tag_idx];
                self.push_toast("Weapons", "Explosion Type", lbl, Duration::from_secs(2), false);
            }
            Action::ToggleTriggerbot => {
                self.wep_triggerbot = !self.wep_triggerbot;
                self.sync_hook_loops();
                self.push_toast("Armory", if self.wep_triggerbot { "Triggerbot ON" } else { "Triggerbot OFF" }, if self.wep_triggerbot { "Hold RMB over any hostile ped to auto-strike" } else { "Triggerbot disabled." }, Duration::from_secs(3), self.wep_triggerbot);
            }
            Action::ToggleTranqRounds => {
                self.wep_tranq_rounds = !self.wep_tranq_rounds;
                self.sync_hook_loops();
                self.push_toast("Armory", if self.wep_tranq_rounds { "Tranq Rounds ON" } else { "Tranq Rounds OFF" }, if self.wep_tranq_rounds { "LMB knocks out & surrenders aimed NPCs non-lethally" } else { "Standard rounds restored." }, Duration::from_secs(3), self.wep_tranq_rounds);
            }
            Action::AdjustWeaponSoot => {
                self.wep_soot = ((self.wep_soot + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.wep_soot = self.wep_soot.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetWeaponWearChannels { soot: self.wep_soot, dirt: self.wep_dirt, rust: self.wep_rust });
            }
            Action::AdjustWeaponDirt => {
                self.wep_dirt = ((self.wep_dirt + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.wep_dirt = self.wep_dirt.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetWeaponWearChannels { soot: self.wep_soot, dirt: self.wep_dirt, rust: self.wep_rust });
            }
            Action::AdjustWeaponRust => {
                self.wep_rust = ((self.wep_rust + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.wep_rust = self.wep_rust.clamp(0.0, 1.0);
                let _ = hook::enqueue(MainThreadCmd::SetWeaponWearChannels { soot: self.wep_soot, dirt: self.wep_dirt, rust: self.wep_rust });
            }
            Action::ScanLiveAttachments => {
                self.rescan_live_attachments(false);
            }
            Action::EquipLiveAttachment(idx) => {
                if let Some(att) = self.live_attachments.get(idx).cloned() {
                    self.last_equipped_att_hash = att.item_hash32;
                    if hook::enqueue(MainThreadCmd::EquipWeaponAttachment {
                        item_hash32: att.item_hash32,
                        cat_hash32: att.cat_hash32,
                    }) {
                        let kind = if att.is_physical_comp { "3D Physical Mount" } else { "Catalog Mod" };
                        self.push_toast("Armory", kind, &format!("Equipped {} [{}]", att.name, att.slot_kind), Duration::from_secs(3), true);
                    }
                }
            }
            Action::RemoveLiveAttachment(idx) => {
                let target_hash = if idx == usize::MAX {
                    self.last_equipped_att_hash
                } else {
                    self.live_attachments.get(idx).map_or(0, |a| a.item_hash32)
                };
                if target_hash != 0 && hook::enqueue(MainThreadCmd::RemoveWeaponAttachment { item_hash32: target_hash }) {
                    self.push_toast("Armory", "3D Component Detached", &format!("Detached component 0x{target_hash:08X} from active weapon"), Duration::from_secs(3), true);
                }
            }
            Action::SetWaypointAhead | Action::SetWaypointAhead500 => {
                let dist = if matches!(action, Action::SetWaypointAhead500) { 500.0 } else { 120.0 };
                if let Some(pos) = self.world.player_xyz {
                    let [fx, fy] = self.world.forward_xy.unwrap_or([0.0, 0.0]);
                    let len = fx.hypot(fy);
                    let (dx, dy) = if len > 0.01 {
                        (fx / len, fy / len)
                    } else {
                        let rad = self.world.heading_deg.to_radians();
                        (-rad.sin(), rad.cos())
                    };
                    let target = [pos[0] + dx * dist, pos[1] + dy * dist, 0.0];
                    if hook::enqueue(MainThreadCmd::SetNewWaypoint(target)) {
                        self.push_toast("Waypoint Manager", "Waypoint Set", &format!("Plotted GPS pin +{dist:.0}m ahead ({:.0}, {:.0}) — press F6 to warp", target[0], target[1]), Duration::from_secs(3), true);
                    }
                } else {
                    self.push_toast("Waypoint Manager", "Preview", "Waiting for player coordinates.", Duration::from_secs(3), false);
                }
            }
            Action::SetWaypointPreset(idx) => {
                if let Some((name, c)) = METRO_LOCATIONS.get(idx) {
                    if hook::enqueue(MainThreadCmd::SetNewWaypoint(*c)) {
                        self.push_toast("Waypoint Manager", "Waypoint Set", &format!("Plotted GPS route to {name} — press F6 to warp"), Duration::from_secs(3), true);
                    }
                }
            }
            Action::SetWaypointFavourite(idx) => {
                if let Some(fav) = self.favourite_coords.get(idx).cloned() {
                    if hook::enqueue(MainThreadCmd::SetNewWaypoint(fav.coords)) {
                        self.push_toast("Waypoint Manager", "Waypoint Set", &format!("Plotted GPS route to {} — press F6 to warp", fav.name), Duration::from_secs(3), true);
                    }
                }
            }
            Action::ClearWaypoint => {
                if hook::enqueue(MainThreadCmd::ClearWaypoint) {
                    self.world.waypoint_xyz = None;
                    self.world.waypoint_source = None;
                    self.push_toast("Waypoint Manager", "Waypoint Cleared", "Cleared active map/GPS waypoint.", Duration::from_secs(3), false);
                }
            }
            Action::ToggleAutoTpWaypoint => {
                self.auto_tp_waypoint = !self.auto_tp_waypoint;
                if self.auto_tp_waypoint {
                    hook::clear_auto_wp_latch();
                }
                self.sync_hook_loops();
                self.push_toast(
                    "Waypoint Manager",
                    if self.auto_tp_waypoint { "Auto-Teleport ON" } else { "Auto-Teleport OFF" },
                    if self.auto_tp_waypoint {
                        "Place any pin on the Pause Map to warp there automatically"
                    } else {
                        "Manual waypoint teleport only (F6 or Teleport & Waypoints)."
                    },
                    Duration::from_secs(4),
                    self.auto_tp_waypoint,
                );
            }
            Action::ToggleWaypointHotkey => {
                self.waypoint_hotkey_f6 = !self.waypoint_hotkey_f6;
                self.push_toast(
                    "Waypoint Manager",
                    if self.waypoint_hotkey_f6 { "F6 Hotkey ON" } else { "F6 Hotkey OFF" },
                    if self.waypoint_hotkey_f6 {
                        "F6 = Teleport To Waypoint | Shift+F6 = Open Waypoint Manager"
                    } else {
                        "Disabled F6 / Shift+F6 waypoint hotkeys."
                    },
                    Duration::from_secs(3),
                    self.waypoint_hotkey_f6,
                );
            }
            Action::ScanLiveOutfits => {
                self.rescan_live_outfits(false);
            }
            Action::ApplyLiveOutfit(idx) => {
                if let Some(o) = self.live_outfits.get(idx).cloned() {
                    self.active_outfit_idx = idx;
                    if hook::enqueue(MainThreadCmd::ApplyPedOutfitHandle(o.handle)) {
                        self.push_toast("Wardrobe", "MetaPed Outfit", &format!("Applied {} (0x{:08X})", o.name, o.handle), Duration::from_secs(3), true);
                    }
                }
            }
            Action::CycleLiveOutfit => {
                if !self.live_outfits.is_empty() {
                    let len = self.live_outfits.len() as i32;
                    self.active_outfit_idx = ((self.active_outfit_idx as i32 + step_dir).rem_euclid(len)) as usize;
                    let o = self.live_outfits[self.active_outfit_idx].clone();
                    let _ = hook::enqueue(MainThreadCmd::ApplyPedOutfitHandle(o.handle));
                }
            }
            Action::ClearOutfitSearch => {
                self.outfit_search.clear();
                self.rebuild_outfit_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::BecomePlayerSkin(idx) => {
                if let Some(p) = self.live_peds.get(idx).cloned() {
                    if self.wear_appearance_mode {
                        if hook::enqueue(MainThreadCmd::ApplyCharacterAppearance {
                            donor_hash64: p.hash64,
                            variant_idx: self.appearance_variant_idx,
                        }) {
                            self.active_skin_label = format!("Appearance: {}", p.name);
                            self.push_toast(
                                "Character Appearance",
                                "Wearing NPC Appearance",
                                &format!(
                                    "Streaming {} (v{}) onto your protagonist — moves, melee & cutscenes preserved",
                                    p.name, self.appearance_variant_idx
                                ),
                                Duration::from_secs(4),
                                true,
                            );
                        }
                        return;
                    }
                    let queued = if self.permanent_skin_enabled {
                        self.permanent_skin_hash64 = p.hash64;
                        self.cfg.permanent_skin_hash64 = p.hash64;
                        let _ = self.cfg.save(&self.stuff_dir);
                        hook::enqueue(MainThreadCmd::SetPermanentSkin {
                            enabled: true,
                            hash64: p.hash64,
                            cutscene_hook: true,
                        })
                    } else {
                        hook::enqueue(MainThreadCmd::SetPlayerSkinHash64(p.hash64))
                    };
                    if queued {
                        self.active_skin_label = p.name.clone();
                        self.push_toast(
                            "Skin Changer",
                            "Swapping Player Skin",
                            &format!("Becoming {} (0x{:016X}) — outfits auto-refresh after swap", p.name, p.hash64),
                            Duration::from_secs(4),
                            true,
                        );
                    }
                }
            }
            Action::RestoreOriginalSkin => {
                let cmd = if self.permanent_skin_enabled || self.permanent_skin_hash64 != 0 {
                    self.permanent_skin_enabled = false;
                    self.permanent_skin_hash64 = 0;
                    self.cfg.permanent_skin_enabled = false;
                    self.cfg.permanent_skin_hash64 = 0;
                    self.sync_hook_loops();
                    MainThreadCmd::ClearPermanentSkinAndRestore
                } else {
                    MainThreadCmd::RestoreOriginalPlayerSkin
                };
                if hook::enqueue(cmd) {
                    self.active_skin_label = "Original Story Character".into();
                    self.push_toast(
                        "Skin Changer",
                        "Restoring Original Skin",
                        "Swapping back to your original Story Mode character",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::CycleSkinFilter => {
                self.skin_filter_idx = ((self.skin_filter_idx as i32 + step_dir)
                    .rem_euclid(PED_CATEGORY_FILTERS.len() as i32)) as usize;
                self.rebuild_skin_filter();
                self.clamp_selection(true);
            }
            Action::ClearSkinSearch => {
                self.skin_search.clear();
                self.rebuild_skin_filter();
                self.current_op = 0;
                self.clamp_selection(true);
            }
            Action::AdjustBodyFat => {
                self.body_fat = ((self.body_fat + step_dir as f32 * 0.10) * 20.0).round() / 20.0;
                self.body_fat = self.body_fat.clamp(-1.50, 2.00);
                let _ = hook::enqueue(MainThreadCmd::ApplyBodyFatMuscle {
                    fat: self.body_fat,
                    muscle: self.body_muscle,
                });
            }
            Action::AdjustBodyMuscle => {
                self.body_muscle = ((self.body_muscle + step_dir as f32 * 0.10) * 20.0).round() / 20.0;
                self.body_muscle = self.body_muscle.clamp(-0.50, 2.00);
                let _ = hook::enqueue(MainThreadCmd::ApplyBodyFatMuscle {
                    fat: self.body_fat,
                    muscle: self.body_muscle,
                });
            }
            Action::AdjustBodyPhysiqueScale => {
                self.body_physique_scale =
                    ((self.body_physique_scale + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.body_physique_scale = self.body_physique_scale.clamp(0.50, 2.00);
                let _ = hook::enqueue(MainThreadCmd::SetPedPhysiqueScale(self.body_physique_scale));
            }
            Action::ToggleLockPhysique => {
                self.lock_body_physique = !self.lock_body_physique;
                self.sync_hook_loops();
                self.push_toast(
                    "Body Physique",
                    if self.lock_body_physique { "Physique Lock ON" } else { "Physique Lock OFF" },
                    if self.lock_body_physique {
                        "Fat, Muscle & Height stay locked across outfit swaps"
                    } else {
                        "Unlocked physique auto-reapply."
                    },
                    Duration::from_secs(3),
                    self.lock_body_physique,
                );
            }
            Action::ApplyPhysiqueQuickPreset(kind) => {
                let (lbl, fat, mus, sc) = match kind {
                    0 => ("Skinny / Lean", -1.00f32, 0.00f32, 1.00f32),
                    1 => ("Athletic / Fit", -0.25, 0.75, 1.00),
                    2 => ("Shredded / Ripped", -0.75, 1.25, 1.00),
                    3 => ("Bodybuilder / Jacked", 0.20, 1.60, 1.05),
                    4 => ("Heavy / Max Fat", 1.40, 0.00, 1.00),
                    _ => ("Absolute Unit (Hulk)", 0.85, 1.75, 1.25),
                };
                self.body_fat = fat;
                self.body_muscle = mus;
                self.body_physique_scale = sc;
                let _ = hook::enqueue(MainThreadCmd::ApplyBodyFatMuscle { fat, muscle: mus });
                let _ = hook::enqueue(MainThreadCmd::SetPedPhysiqueScale(sc));
                self.push_toast(
                    "Body Physique",
                    lbl,
                    &format!("Fat {fat:+.2} | Muscle {mus:+.2} | Scale {sc:.2}x"),
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::CycleNativeBodyPreset => {
                self.body_preset_idx = ((self.body_preset_idx as i32 + step_dir).rem_euclid(16)) as usize;
                let _ = hook::enqueue(MainThreadCmd::ApplyBodyPresetIdx(self.body_preset_idx));
            }
            Action::ApplyNativeBodyPreset => {
                let _ = hook::enqueue(MainThreadCmd::ApplyBodyPresetIdx(self.body_preset_idx));
                self.push_toast(
                    "Body Physique",
                    "Engine Build Preset",
                    &format!("Applied Native Body Build Preset #{}", self.body_preset_idx),
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ResetBodyPhysique => {
                self.body_fat = 0.0;
                self.body_muscle = 0.0;
                self.body_physique_scale = 1.0;
                self.player_scale = 1.0;
                for v in &mut self.body_morph_values {
                    *v = 0.0;
                }
                let _ = hook::enqueue(MainThreadCmd::ResetBodyMorphs);
                self.push_toast("Body Physique", "Reset Default", "Restored Fat (0.00), Muscle (0.00), Scale (1.00x) & all Body Morphs", Duration::from_secs(3), false);
            }
            Action::ToggleDisableAllNpcs => {
                self.disable_all_npcs = !self.disable_all_npcs;
                self.ped_density = if self.disable_all_npcs { 0.0 } else { 1.0 };
                self.decrease_peds = self.disable_all_npcs;
                self.cfg.disable_all_npcs = self.disable_all_npcs;
                self.cfg.ped_density = self.ped_density;
                self.sync_hook_loops();
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetPedDensity(self.ped_density)) {
                    let _ = trainer::direct_set_ped_density(base, &self.rvas, self.ped_density);
                }
                self.push_toast(
                    "Population",
                    if self.disable_all_npcs { "All NPCs Disabled" } else { "NPCs Restored" },
                    if self.disable_all_npcs {
                        "Ghost Town ON — 0.00x ped density & clearing nearby NPCs"
                    } else {
                        "Restored ped density to 1.00x."
                    },
                    Duration::from_secs(3),
                    self.disable_all_npcs,
                );
            }
            Action::ToggleDisableAllTraffic => {
                self.disable_all_traffic = !self.disable_all_traffic;
                self.veh_density = if self.disable_all_traffic { 0.0 } else { 1.0 };
                self.decrease_vehs = self.disable_all_traffic;
                self.cfg.disable_all_traffic = self.disable_all_traffic;
                self.cfg.veh_density = self.veh_density;
                self.sync_hook_loops();
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetVehDensity(self.veh_density)) {
                    let _ = trainer::direct_set_veh_density(base, &self.rvas, self.veh_density);
                }
                self.push_toast(
                    "Population",
                    if self.disable_all_traffic { "All Traffic Disabled" } else { "Traffic Restored" },
                    if self.disable_all_traffic {
                        "Empty Roads ON — 0.00x traffic density & clearing nearby NPC cars"
                    } else {
                        "Restored traffic density to 1.00x."
                    },
                    Duration::from_secs(3),
                    self.disable_all_traffic,
                );
            }
            Action::AdjustLodScale => {
                self.lod_scale = ((self.lod_scale + step_dir as f32 * 0.05) * 20.0).round() / 20.0;
                self.lod_scale = self.lod_scale.clamp(0.10, 3.00);
                let _ = hook::enqueue(MainThreadCmd::SetLodScale(self.lod_scale));
            }
            Action::AdjustWeatherIntensity => {
                self.weather_intensity = ((self.weather_intensity + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.weather_intensity = self.weather_intensity.clamp(0.0, 2.0);
                let _ = hook::enqueue(MainThreadCmd::SetWeatherIntensity(self.weather_intensity));
            }
            Action::ToggleNativeNightVision => {
                self.native_nightvision = !self.native_nightvision;
                let _ = hook::enqueue(MainThreadCmd::SetNativeVisionFx { kind: 0, enable: self.native_nightvision });
                self.push_toast("Native Engine FX", if self.native_nightvision { "Night Vision ON" } else { "Night Vision OFF" }, "Called native gfx_set_nightvision_fx", Duration::from_secs(3), self.native_nightvision);
            }
            Action::ToggleNativeThermalVision => {
                self.native_thermalvision = !self.native_thermalvision;
                let _ = hook::enqueue(MainThreadCmd::SetNativeVisionFx { kind: 1, enable: self.native_thermalvision });
                self.push_toast("Native Engine FX", if self.native_thermalvision { "Thermal FLIR ON" } else { "Thermal FLIR OFF" }, "Called native gfx_set_thermal_fx", Duration::from_secs(3), self.native_thermalvision);
            }
            Action::LaunchFireworkShow => {
                if hook::enqueue(MainThreadCmd::LaunchFireworkShow) {
                    self.push_toast("Vice Sky Show", "FIREWORKS", "Launched 6-burst EXP_TAG_FIREWORK (21) show above Metro", Duration::from_secs(4), true);
                }
            }
            Action::AdjustCameraFov => {
                let base_fov = if self.cam_fov_deg <= 1.0 { 55.0 } else { self.cam_fov_deg };
                self.cam_fov_deg = (base_fov + step_dir as f32 * 5.0).clamp(20.0, 115.0);
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetCameraFov(self.cam_fov_deg));
            }
            Action::ResetCameraFov => {
                self.cam_fov_deg = 0.0;
                let _ = hook::enqueue(MainThreadCmd::SetCameraFov(0.0));
                self.sync_hook_loops();
                self.push_toast("Camera FOV", "Unlocked", "Restored native Sandbox Engine dynamic camera FOV.", Duration::from_secs(3), false);
            }
            Action::SpoonerCycleAttachBone => {
                let cur = i32::from(hook::spooner_attach_bone());
                let next = (cur + step_dir).rem_euclid(SPOONER_ATTACH_BONES.len() as i32) as u8;
                let _ = hook::enqueue(MainThreadCmd::SpoonerSetAttachBone(next));
                let lbl = SPOONER_ATTACH_BONES[usize::from(next)];
                self.push_toast("Menya-Car Builder", "Attach Bone", lbl, Duration::from_secs(2), false);
            }
            Action::SpoonerAdjustSelectedAlpha => {
                self.spooner_sel_alpha = (self.spooner_sel_alpha as i32 + step_dir * 15).clamp(0, 255) as u8;
                let _ = hook::enqueue(MainThreadCmd::SpoonerSetSelectedAlpha(self.spooner_sel_alpha));
            }
            Action::SpoonerAdjustSelectedScale => {
                self.spooner_sel_scale = ((self.spooner_sel_scale + step_dir as f32 * 0.1) * 10.0).round() / 10.0;
                self.spooner_sel_scale = self.spooner_sel_scale.clamp(0.35, 3.0);
                let _ = hook::enqueue(MainThreadCmd::SpoonerSetSelectedScale(self.spooner_sel_scale));
            }
            Action::SpoonerToggleSelectedCollision => {
                self.spooner_sel_collision = !self.spooner_sel_collision;
                let _ = hook::enqueue(MainThreadCmd::SpoonerToggleSelectedCollision);
            }
            Action::SpoonerDropPortal(mode) => {
                if hook::enqueue(MainThreadCmd::SpoonerDropPortal(mode)) {
                    let msg = match mode {
                        0 => "Dropped Teleporter Portal A at your current XYZ",
                        1 => "Dropped Portal B — walk onto either portal to warp between A & B",
                        _ => "Cleared both Teleporter Portals.",
                    };
                    self.push_toast("Spooner Portals", "", msg, Duration::from_secs(4), mode != 2);
                }
            }
            Action::SpoonerCycleTaskSeq => {
                self.spooner_task_seq_idx = ((self.spooner_task_seq_idx as i32 + step_dir).rem_euclid(SPOONER_TASK_SEQS.len() as i32)) as usize;
                let _ = hook::enqueue(MainThreadCmd::SpoonerStartPedTaskSequence(self.spooner_task_seq_idx as u8));
                let lbl = SPOONER_TASK_SEQS[self.spooner_task_seq_idx];
                self.push_toast("Spooner Ped AI", "Task Sequence", lbl, Duration::from_secs(3), self.spooner_task_seq_idx != 0);
            }

            // --- Wave 9 (`v2.9.0`): Saved Garage/Outfit Delete, Teleport Bookmarks & World Atlas,
            // Cinema FreeCam Roll, Multi-Point Keyframe Dolly Cam & Wave Survival Arena ---
            Action::ToggleSavedOutfitDeleteMode => {
                self.saved_outfit_delete_mode = !self.saved_outfit_delete_mode;
            }
            Action::DeleteSavedOutfit(idx) => {
                if let Some(name) = self.saved_outfits.get(idx).cloned() {
                    if trainer::delete_outfit(&self.stuff_dir, &name) {
                        self.saved_outfits = trainer::list_saved_outfits(&self.stuff_dir);
                        if self.saved_outfits.is_empty() {
                            self.saved_outfit_delete_mode = false;
                        }
                        self.clamp_selection(true);
                        self.push_toast(
                            "Wardrobe",
                            "Deleted Outfit",
                            &format!("Removed \"{name}\" from GotTwoApples/Outfits/."),
                            Duration::from_secs(3),
                            false,
                        );
                    }
                }
            }
            Action::ToggleSavedVehicleDeleteMode => {
                self.saved_vehicle_delete_mode = !self.saved_vehicle_delete_mode;
            }
            Action::DeleteSavedVehicle(idx) => {
                if let Some(name) = self.saved_vehicles.get(idx).cloned() {
                    if trainer::delete_custom_vehicle(&self.stuff_dir, &name) {
                        self.saved_vehicles = trainer::list_saved_vehicles(&self.stuff_dir);
                        if self.saved_vehicles.is_empty() {
                            self.saved_vehicle_delete_mode = false;
                        }
                        self.clamp_selection(true);
                        self.push_toast(
                            "Apex Customs",
                            "Deleted Ride",
                            &format!("Removed \"{name}\" from GotTwoApples/Vehicles/."),
                            Duration::from_secs(3),
                            false,
                        );
                    }
                }
            }
            Action::ToggleBookmarkDeleteMode => {
                self.bookmark_delete_mode = !self.bookmark_delete_mode;
            }
            Action::TeleportToBookmark(idx) => {
                if let Some(bm) = self.teleport_bookmarks.get(idx).cloned() {
                    let coords = [bm.x, bm.y, bm.z];
                    self.custom_coords = coords;
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    let res = if hook::enqueue(MainThreadCmd::Teleport(coords)) {
                        Ok(())
                    } else {
                        trainer::direct_teleport(base, &self.rvas, coords)
                    };
                    match res {
                        Ok(()) => self.push_toast(
                            "Teleport Bookmarks",
                            "Warp",
                            &format!("Warped -> {} ({:.0}, {:.0}, {:.0})", bm.name, bm.x, bm.y, bm.z),
                            Duration::from_secs(3),
                            true,
                        ),
                        Err(e) => self.push_toast(
                            "Teleport Bookmarks",
                            &bm.name,
                            e,
                            Duration::from_secs(3),
                            false,
                        ),
                    }
                }
            }
            Action::DeleteTeleportBookmark(idx) => {
                if let Some(bm) = self.teleport_bookmarks.get(idx).cloned() {
                    if let Ok(updated) = trainer::delete_teleport_bookmark(&self.stuff_dir, idx) {
                        self.teleport_bookmarks = updated;
                        if self.teleport_bookmarks.is_empty() {
                            self.bookmark_delete_mode = false;
                        }
                        self.clamp_selection(true);
                        self.push_toast(
                            "Teleport Bookmarks",
                            "Removed",
                            &format!("Deleted bookmark \"{}\".", bm.name),
                            Duration::from_secs(3),
                            false,
                        );
                    }
                }
            }
            Action::CycleAtlasCategory => {
                if !self.atlas_categories.is_empty() {
                    self.atlas_category_idx = ((self.atlas_category_idx as i32 + step_dir)
                        .rem_euclid(self.atlas_categories.len() as i32))
                        as usize;
                    self.clamp_selection(true);
                }
            }
            Action::TeleportToAtlasLocation(idx) => {
                if let Some(loc) = self.atlas_locations.get(idx).cloned() {
                    let coords = [loc.x, loc.y, loc.z];
                    self.custom_coords = coords;
                    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                    let res = if hook::enqueue(MainThreadCmd::Teleport(coords)) {
                        Ok(())
                    } else {
                        trainer::direct_teleport(base, &self.rvas, coords)
                    };
                    match res {
                        Ok(()) => self.push_toast(
                            "World Atlas",
                            &loc.category,
                            &format!("Warped -> {} ({:.0}, {:.0}, {:.0})", loc.name, loc.x, loc.y, loc.z),
                            Duration::from_secs(3),
                            true,
                        ),
                        Err(e) => self.push_toast(
                            "World Atlas",
                            &loc.name,
                            e,
                            Duration::from_secs(3),
                            false,
                        ),
                    }
                }
            }
            Action::AdjustCamRollDeg => {
                let w9 = hook::wave9_status();
                let base_roll = if (w9.cam_roll_deg - self.cam_roll_deg).abs() > 0.5 {
                    w9.cam_roll_deg
                } else {
                    self.cam_roll_deg
                };
                self.cam_roll_deg = (base_roll + step_dir as f32 * 5.0).clamp(-45.0, 45.0);
                hook::set_cam_roll_deg(self.cam_roll_deg);
                let _ = hook::enqueue(MainThreadCmd::SetCamRollDeg(self.cam_roll_deg));
            }
            Action::ResetCamRollDeg => {
                self.cam_roll_deg = 0.0;
                hook::set_cam_roll_deg(0.0);
                let _ = hook::enqueue(MainThreadCmd::SetCamRollDeg(0.0));
                self.push_toast(
                    "Cinema Camera",
                    "Horizon Level",
                    "Reset camera roll back to 0 degrees.",
                    Duration::from_secs(2),
                    false,
                );
            }
            Action::DollyAddKeyframe => {
                if hook::enqueue(MainThreadCmd::DollyAddKeyframe) {
                    let next_cnt = hook::wave9_status().dolly_keyframes.saturating_add(1);
                    self.push_toast(
                        "Keyframe Dolly Cam",
                        "Keyframe Added",
                        &format!("Recorded camera keyframe #{next_cnt}. Add 2+ then toggle Play."),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::ToggleDollyPlay => {
                let w9 = hook::wave9_status();
                let next_play = !w9.dolly_playing;
                if next_play && w9.dolly_keyframes < 2 {
                    self.push_toast(
                        "Keyframe Dolly Cam",
                        "Need 2+ Keyframes",
                        "Move Photo/FreeCam & press 'Add Camera Keyframe' at least twice first",
                        Duration::from_secs(3),
                        false,
                    );
                } else if hook::enqueue(MainThreadCmd::DollySetPlaying {
                    playing: next_play,
                    looped: self.dolly_looped,
                    seg_secs: self.dolly_seg_secs,
                }) {
                    self.push_toast(
                        "Keyframe Dolly Cam",
                        if next_play { "Playing Path" } else { "Stopped" },
                        if next_play {
                            "Smooth cubic-eased camera glide active"
                        } else {
                            "Paused Dolly Path playback."
                        },
                        Duration::from_secs(3),
                        next_play,
                    );
                }
            }
            Action::ToggleDollyLoop => {
                self.dolly_looped = !self.dolly_looped;
                let w9 = hook::wave9_status();
                if w9.dolly_playing {
                    let _ = hook::enqueue(MainThreadCmd::DollySetPlaying {
                        playing: true,
                        looped: self.dolly_looped,
                        seg_secs: self.dolly_seg_secs,
                    });
                }
            }
            Action::AdjustDollySegSecs => {
                self.dolly_seg_secs =
                    ((self.dolly_seg_secs + step_dir as f32 * 0.5) * 10.0).round() / 10.0;
                self.dolly_seg_secs = self.dolly_seg_secs.clamp(1.0, 15.0);
                let w9 = hook::wave9_status();
                if w9.dolly_playing {
                    let _ = hook::enqueue(MainThreadCmd::DollySetPlaying {
                        playing: true,
                        looped: self.dolly_looped,
                        seg_secs: self.dolly_seg_secs,
                    });
                }
            }
            Action::DollyClearKeyframes => {
                let _ = hook::enqueue(MainThreadCmd::DollyClearKeyframes);
                self.push_toast(
                    "Keyframe Dolly Cam",
                    "Cleared",
                    "Stopped playback & cleared all recorded Dolly keyframes.",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::StartWaveSurvival => {
                let (wep_hash, wep_name) = self.selected_ped_weapon();
                if hook::enqueue(MainThreadCmd::StartWaveSurvival {
                    weapon_hash32: wep_hash,
                }) {
                    self.push_toast(
                        "Wave Survival Arena",
                        "WAVE 1 STARTED",
                        &format!("Incoming hostiles armed with {wep_name} (capped <= 6 active)"),
                        Duration::from_secs(4),
                        true,
                    );
                }
            }
            Action::AdvanceWaveSurvival => {
                if hook::enqueue(MainThreadCmd::AdvanceWaveSurvivalNow) {
                    let next_w = hook::wave9_status().wave_number.saturating_add(1);
                    self.push_toast(
                        "Wave Survival Arena",
                        "Escalating",
                        &format!("Launching Wave #{next_w} now"),
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::StopWaveSurvival => {
                let _ = hook::enqueue(MainThreadCmd::StopWaveSurvival);
                self.push_toast(
                    "Wave Survival Arena",
                    "Ended",
                    "Stopped Wave Survival & despawned active wave hostiles.",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::AdjustWorldTimeScale => {
                let step = if step_dir == 0 { 1 } else { step_dir };
                let next = ((self.world_time_scale + step as f32 * 0.10) * 100.0).round() / 100.0;
                self.world_time_scale = next.clamp(0.10, 2.00);
                let _ = hook::enqueue(MainThreadCmd::SetTimeScale(self.world_time_scale));
            }
            Action::ApplyWorldTimeScalePreset(pct) => {
                self.world_time_scale = (f32::from(pct) / 100.0).clamp(0.10, 2.00);
                let _ = hook::enqueue(MainThreadCmd::SetTimeScale(self.world_time_scale));
                self.push_toast(
                    "World Time Scale",
                    &format!("{:.2}x", self.world_time_scale),
                    if self.world_time_scale < 0.99 {
                        "Slow-Mo active via native SET_TIME_SCALE"
                    } else if self.world_time_scale > 1.01 {
                        "Fast-Mo active via native time_scale_max_mode"
                    } else {
                        "Restored normal 1.00x real-time game speed."
                    },
                    Duration::from_secs(3),
                    (self.world_time_scale - 1.0).abs() > 0.01,
                );
            }
            Action::ScanVehicleLscMods => {
                self.lsc_cat_item_indices.clear();
                let _ = hook::enqueue(MainThreadCmd::ScanVehicleLscMods);
                self.push_toast(
                    "Dynamic LSC Mods",
                    "Scanning Vehicle...",
                    "Enumerating all MetaVehicle mod categories & items",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::MaxOutVehicleLscMods => {
                let _ = hook::enqueue(MainThreadCmd::MaxOutVehicleLscMods);
                self.push_toast(
                    "Dynamic LSC Mods",
                    "MAX OUT VEHICLE",
                    "Equipping top Engine/Brakes/Trans/Susp/Aero mods & washing car",
                    Duration::from_secs(4),
                    true,
                );
            }
            Action::CycleVehicleLscCatItem(cat_idx) => {
                let (_, cats) = hook::lsc_categories_snapshot();
                if let Some(cat) = cats.get(cat_idx)
                    && !cat.items.is_empty()
                {
                    if self.lsc_cat_item_indices.len() <= cat_idx {
                        self.lsc_cat_item_indices.resize(cat_idx + 1, 0);
                    }
                    let cur = cat
                        .items
                        .iter()
                        .position(|&h| h == cat.current_item)
                        .map(|p| p + 1)
                        .unwrap_or(self.lsc_cat_item_indices[cat_idx]);
                    let total = (cat.items.len() + 1) as i32;
                    let delta = if step_dir == 0 { 1 } else { step_dir };
                    let next = ((cur as i32 + delta).rem_euclid(total)) as usize;
                    self.lsc_cat_item_indices[cat_idx] = next;
                    if next == 0 {
                        let rem_h = if cat.current_item != 0 {
                            cat.current_item
                        } else {
                            cat.items[0]
                        };
                        let _ = hook::enqueue(MainThreadCmd::RemoveVehicleLscItem {
                            cat_hash: cat.cat_hash,
                            item_hash: rem_h,
                        });
                    } else if let Some(&item_hash) = cat.items.get(next - 1) {
                        let _ = hook::enqueue(MainThreadCmd::ApplyVehicleLscItem {
                            cat_hash: cat.cat_hash,
                            item_hash,
                        });
                    }
                }
            }
            Action::ApplyWindowTintPreset(preset) => {
                let (val, name) = match preset {
                    0 => (0.00f32, "None (0%)"),
                    1 => (0.30f32, "Light Smoke (30%)"),
                    2 => (0.55f32, "Dark Smoke (55%)"),
                    3 => (0.90f32, "Limo (90%)"),
                    _ => (1.00f32, "Pure Black (100%)"),
                };
                self.veh_tint_id = preset;
                self.veh_tint_param = val;
                let _ = hook::enqueue(MainThreadCmd::SetVehicleTintParam(val));
                self.push_toast(
                    "Window Tint",
                    name,
                    "Applied via native veh_set_shader_tint_param",
                    Duration::from_secs(3),
                    preset > 0,
                );
            }
            Action::WashVehicleNative => {
                let _ = hook::enqueue(MainThreadCmd::WashVehicleNative);
                self.veh_dirt_level = 0.0;
                self.push_toast(
                    "Vehicle Wash",
                    "Spotless",
                    "Washed vehicle via verified veh_wash_native",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ToggleEngineRapidFire => {
                self.wep_engine_rapid_fire = !self.wep_engine_rapid_fire;
                let _ = hook::enqueue(MainThreadCmd::SetRapidFire {
                    enabled: self.wep_engine_rapid_fire,
                    mult: self.wep_engine_rapid_fire_mult,
                });
                self.push_toast(
                    "Engine Rapid Fire",
                    if self.wep_engine_rapid_fire { "ON" } else { "OFF" },
                    if self.wep_engine_rapid_fire {
                        "CWeaponInfo TimeBetweenShots scaled — originals saved for clean restore"
                    } else {
                        "Restored original CWeaponInfo fire-rate timings."
                    },
                    Duration::from_secs(3),
                    self.wep_engine_rapid_fire,
                );
            }
            Action::AdjustEngineRapidFireMult => {
                let delta = if step_dir == 0 { 1 } else { step_dir };
                self.wep_engine_rapid_fire_mult =
                    ((self.wep_engine_rapid_fire_mult + delta as f32 * 0.5) * 2.0).round() / 2.0;
                self.wep_engine_rapid_fire_mult =
                    self.wep_engine_rapid_fire_mult.clamp(1.5, 10.0);
                if self.wep_engine_rapid_fire {
                    let _ = hook::enqueue(MainThreadCmd::SetRapidFire {
                        enabled: true,
                        mult: self.wep_engine_rapid_fire_mult,
                    });
                }
            }
            Action::InstantRefillWeaponAmmo => {
                let _ = hook::enqueue(MainThreadCmd::InstantRefillWeaponAmmo);
                self.push_toast(
                    "Arsenal",
                    "Ammo Refilled",
                    "Instant weapon refill via verified wep_refill_instant_native",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ExtinguishNearbyFire => {
                let _ = hook::enqueue(MainThreadCmd::ExtinguishPlayerAndNearbyFire);
                self.push_toast(
                    "Fire Extinguish",
                    "Cleared",
                    "Extinguished player, vehicle & nearby burning entities via stop_entity_fire",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::StartWorldFireCrosshair => {
                let _ = hook::enqueue(MainThreadCmd::StartWorldFireAtCrosshair {
                    duration_sec: 20.0,
                });
                self.push_toast(
                    "World Fire",
                    "Ignited",
                    "Started 20s timed world fire at exact 3D WorldProbe crosshair hit",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::CycleLastWardrobeItemVariant => {
                let (item_hash, vars, cur_idx) = hook::last_metaped_item_variations();
                if item_hash != 0 && !vars.is_empty() {
                    let delta = if step_dir == 0 { 1 } else { step_dir };
                    let next_idx = ((cur_idx as i32 + delta).rem_euclid(vars.len() as i32)) as u32;
                    let _ = hook::enqueue(MainThreadCmd::EquipMetaPedItemVariant {
                        item_hash,
                        var_idx: next_idx,
                        nearest_npc: self.wardrobe_target_npc,
                    });
                    self.push_toast(
                        "Texture Variant",
                        &format!("#{} / {}", next_idx + 1, vars.len()),
                        &format!("Applying var_hash 0x{:08X}", vars[next_idx as usize]),
                        Duration::from_secs(2),
                        true,
                    );
                } else {
                    self.push_toast(
                        "Texture Variant",
                        "No Alternates",
                        "Equip a clothing or haircolor item below first to cycle its variations",
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            Action::CycleEquippedOutfitTextures => {
                let _ = hook::enqueue(MainThreadCmd::CycleEquippedOutfitVariations {
                    step_or_random: if step_dir < 0 { -1 } else { 1 },
                    nearest_npc: self.wardrobe_target_npc,
                });
                self.push_toast(
                    "Wardrobe Textures",
                    "Cycling Variants",
                    "Advancing all equipped MetaPed pieces to their next real texture variation",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::RandomizeEquippedOutfitTextures => {
                let _ = hook::enqueue(MainThreadCmd::CycleEquippedOutfitVariations {
                    step_or_random: 0,
                    nearest_npc: self.wardrobe_target_npc,
                });
                self.push_toast(
                    "Wardrobe Textures",
                    "Randomized",
                    "Applied fresh non-dark color/texture variations across all worn items",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::SpoonerNativeAttachPlayer => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNativeAttachSelected {
                    to_vehicle: false,
                });
                self.push_toast(
                    "Object Spooner",
                    "Native Attach",
                    "Attached selected entity to Player Ped via ATTACH_ENTITY_TO_ENTITY",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::SpoonerNativeAttachVehicle => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNativeAttachSelected {
                    to_vehicle: true,
                });
                self.push_toast(
                    "Object Spooner",
                    "Native Attach",
                    "Attached selected entity to Vehicle via ATTACH_ENTITY_TO_ENTITY",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::SpoonerNativeDetach => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerNativeDetachSelected);
                self.push_toast(
                    "Object Spooner",
                    "Native Detach",
                    "Detached selected entity via DETACH_ENTITY & restored dynamic physics",
                    Duration::from_secs(3),
                    false,
                );
            }
            // --- Wave 10 (`v3.0.0`): Spooner Maps/Quick-Attach, Scripts, i18n & TRUE Rainbomizer ---
            Action::ToggleSpoonerMapDeleteMode => {
                self.spooner_map_delete_mode = !self.spooner_map_delete_mode;
            }
            Action::LoadSpoonerMap(idx) => {
                if let Some(name) = self.spooner_maps.get(idx).cloned()
                    && let Some(map) = trainer::load_spooner_map(&self.stuff_dir, &name)
                {
                    let n = map.entities.len();
                    for ent in map.entities {
                        match ent.kind {
                            1 => {
                                let _ = hook::enqueue(MainThreadCmd::SpawnVehicleHash64 {
                                    hash64: ent.hash64,
                                    keep_prev: true,
                                    warp_inside: false,
                                });
                            }
                            2 => {
                                let _ = hook::enqueue(MainThreadCmd::SpawnPed {
                                    hash64: ent.hash64,
                                    bodyguard: ent.invincible,
                                    add_to_spooner: true,
                                });
                            }
                            _ => {
                                let _ = hook::enqueue(MainThreadCmd::SpoonerSpawnPlacedProp {
                                    hash64: ent.hash64,
                                    pos: ent.pos,
                                    right: ent.right,
                                    forward: ent.forward,
                                    up: ent.up,
                                    frozen: ent.frozen,
                                    invincible: ent.invincible,
                                    attach_target: ent.attach_target,
                                    attach_bone: ent.attach_bone,
                                    attach_offset: ent.attach_offset,
                                    attach_rot: ent.attach_rot,
                                    alpha: ent.alpha,
                                    scale: ent.scale,
                                    collision: ent.collision,
                                });
                            }
                        }
                    }
                    self.push_toast(
                        "Stunt Maps",
                        "Map Loaded",
                        &format!("Restoring {n} entities from \"{}\"", map.name),
                        Duration::from_secs(4),
                        true,
                    );
                }
            }
            Action::DeleteSpoonerMap(idx) => {
                if let Some(name) = self.spooner_maps.get(idx).cloned()
                    && trainer::delete_spooner_map(&self.stuff_dir, &name)
                {
                    self.spooner_maps = trainer::list_spooner_maps(&self.stuff_dir);
                    if self.spooner_maps.is_empty() {
                        self.spooner_map_delete_mode = false;
                    }
                    self.clamp_selection(true);
                    self.push_toast(
                        "Stunt Maps",
                        "Deleted",
                        &format!("Removed \"{name}\" from GotTwoApples/Maps/."),
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            Action::SpoonerQuickAttachPreset(preset) => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerQuickAttachPreset(preset));
                let lbl = match preset {
                    0 => "Ramp Bumper (Vehicle)",
                    1 => "Roof Mount (Vehicle)",
                    2 => "Player Hat / Head",
                    _ => "Player Carry Ahead",
                };
                self.push_toast("Object Spooner", "Quick Attach", lbl, Duration::from_secs(3), true);
            }
            Action::SpoonerDetachAll => {
                let _ = hook::enqueue(MainThreadCmd::SpoonerDetachAll);
                self.push_toast(
                    "Object Spooner",
                    "Detached All",
                    "Detached all attached entities & cleared attach lock.",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::RunScript(idx) => match crate::scripts::run_script(idx) {
                Ok(msg) => {
                    self.push_toast("Scripts & Macros", "Running", &msg, Duration::from_secs(3), true);
                }
                Err(err) => {
                    self.push_toast("Scripts & Macros", "Error", &err, Duration::from_secs(4), false);
                }
            },
            Action::StopAllScripts => {
                crate::scripts::stop_all_scripts();
                self.push_toast(
                    "Scripts & Macros",
                    "Stopped",
                    "Halted all active macro scripts cleanly.",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ReloadScripts => {
                let n = crate::scripts::reload_scripts();
                self.push_toast(
                    "Scripts & Macros",
                    "Reloaded",
                    &format!("Found {n} script(s) in GotTwoApples/scripts/."),
                    Duration::from_secs(3),
                    n > 0,
                );
            }
            Action::CycleMenuLanguage => {
                let langs = crate::i18n::available_languages();
                if !langs.is_empty() {
                    let cur = crate::i18n::active_language();
                    let cur_idx = langs
                        .iter()
                        .position(|(code, _)| code.eq_ignore_ascii_case(&cur))
                        .unwrap_or(0);
                    let delta = if step_dir == 0 { 1 } else { step_dir };
                    let next_idx =
                        ((cur_idx as i32 + delta).rem_euclid(langs.len() as i32)) as usize;
                    let (code, display) = &langs[next_idx];
                    if crate::i18n::set_language(code) {
                        self.cfg.language = code.clone();
                        let _ = self.cfg.save(&self.stuff_dir);
                        self.dirty = true;
                        self.push_toast(
                            "Menu Language",
                            display,
                            &format!("Active language switched to {display} ({code})."),
                            Duration::from_secs(3),
                            true,
                        );
                    }
                }
            }
            Action::ReloadLanguages => {
                let n = crate::i18n::reload_languages(&self.stuff_dir);
                self.dirty = true;
                self.push_toast(
                    "Menu Language",
                    "Reloaded",
                    &format!("Loaded {n} external language pack(s) from GotTwoApples/languages/."),
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ToggleRainboTraffic => {
                self.rainbo_traffic_on = !self.rainbo_traffic_on;
                let _ = hook::enqueue(MainThreadCmd::SetRainbomizerTraffic {
                    enabled: self.rainbo_traffic_on,
                    include_all: self.rainbo_traffic_all,
                });
                self.push_toast(
                    "TRUE Rainbomizer",
                    if self.rainbo_traffic_on { "Traffic ON" } else { "Traffic OFF" },
                    if self.rainbo_traffic_on {
                        "Ambient traffic vehicles now randomized in-place (0 extra RAM, mission-safe)"
                    } else {
                        "Restored original 5-byte ambient traffic callsites cleanly."
                    },
                    Duration::from_secs(4),
                    self.rainbo_traffic_on,
                );
            }
            Action::ToggleRainboTrafficAll => {
                self.rainbo_traffic_all = !self.rainbo_traffic_all;
                if self.rainbo_traffic_on {
                    let _ = hook::enqueue(MainThreadCmd::SetRainbomizerTraffic {
                        enabled: true,
                        include_all: self.rainbo_traffic_all,
                    });
                }
            }
            Action::ToggleRainboPeds => {
                self.rainbo_peds_on = !self.rainbo_peds_on;
                let _ = hook::enqueue(MainThreadCmd::SetRainbomizerPeds {
                    enabled: self.rainbo_peds_on,
                    include_animals: self.rainbo_peds_animals,
                });
                self.push_toast(
                    "TRUE Rainbomizer",
                    if self.rainbo_peds_on { "Peds ON" } else { "Peds OFF" },
                    if self.rainbo_peds_on {
                        "Ambient pedestrians & traffic drivers randomized using loaded models"
                    } else {
                        "Restored original 5-byte ambient ped callsites cleanly."
                    },
                    Duration::from_secs(4),
                    self.rainbo_peds_on,
                );
            }
            Action::ToggleRainboPedsAnimals => {
                self.rainbo_peds_animals = !self.rainbo_peds_animals;
                if self.rainbo_peds_on {
                    let _ = hook::enqueue(MainThreadCmd::SetRainbomizerPeds {
                        enabled: true,
                        include_animals: self.rainbo_peds_animals,
                    });
                }
            }
            Action::ToggleRainboTrafficColors => {
                self.rainbo_traffic_colors = !self.rainbo_traffic_colors;
                let _ = hook::enqueue(MainThreadCmd::SetRainbomizerTrafficColors(
                    self.rainbo_traffic_colors,
                ));
            }
            Action::StopAllRainbomizer => {
                self.rainbo_traffic_on = false;
                self.rainbo_peds_on = false;
                self.rainbo_traffic_colors = false;
                self.rainbo_in_place_on = false;
                let _ = hook::enqueue(MainThreadCmd::SetRainbomizerTraffic {
                    enabled: false,
                    include_all: self.rainbo_traffic_all,
                });
                let _ = hook::enqueue(MainThreadCmd::SetRainbomizerPeds {
                    enabled: false,
                    include_animals: self.rainbo_peds_animals,
                });
                let _ = hook::enqueue(MainThreadCmd::SetRainbomizerTrafficColors(false));
                let _ = hook::enqueue(MainThreadCmd::SetRainbomizerInPlace(false));
                self.push_toast(
                    "TRUE Rainbomizer",
                    "All Restored",
                    "Disabled all Rainbomizer hooks, released wild pins & restored original engine callsites.",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleKeepWeaponsOnSwap => {
                self.cfg.keep_weapons_on_model_change = !self.cfg.keep_weapons_on_model_change;
                hook::set_keep_weapons_on_swap(self.cfg.keep_weapons_on_model_change);
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "Skin Changer",
                    if self.cfg.keep_weapons_on_model_change {
                        "Keep Weapons ON"
                    } else {
                        "Keep Weapons OFF"
                    },
                    if self.cfg.keep_weapons_on_model_change {
                        "Weapons & ammo will automatically be preserved across character model swaps"
                    } else {
                        "Character model swaps will use default clean inventory."
                    },
                    Duration::from_secs(3),
                    self.cfg.keep_weapons_on_model_change,
                );
            }
            Action::ToggleRainboInPlace => {
                self.rainbo_in_place_on = !self.rainbo_in_place_on;
                let _ = hook::enqueue(MainThreadCmd::SetRainbomizerInPlace(self.rainbo_in_place_on));
                self.push_toast(
                    "TRUE Rainbomizer",
                    if self.rainbo_in_place_on {
                        "In-Place Swap ON"
                    } else {
                        "In-Place Swap OFF"
                    },
                    if self.rainbo_in_place_on {
                        "Gently swapping already-spawned street cars & NPCs 1-for-1 in-place"
                    } else {
                        "Stopped continuous in-place world entity replacement."
                    },
                    Duration::from_secs(3),
                    self.rainbo_in_place_on,
                );
            }
            Action::RainboSwapStreetNow => {
                let _ = hook::enqueue(MainThreadCmd::RainbomizerSwapStreetNow);
                self.push_toast(
                    "TRUE Rainbomizer",
                    "Street Randomized",
                    "Replacing nearby ambient vehicles & street NPCs 1-for-1 in-place",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::CoopJoinSavedServer => {
                let addr = self.cfg.coop_last_server.clone();
                self.coop_join_server(addr.trim());
            }
            Action::CoopToggleTunnel => {
                self.cfg.coop_use_tunnel = !self.cfg.coop_use_tunnel;
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "Online",
                    if self.cfg.coop_use_tunnel { "Cloudflare Tunnel ON" } else { "Cloudflare Tunnel OFF" },
                    if self.cfg.coop_use_tunnel {
                        "Next hosted session hides your public IP behind a trycloudflare.com link"
                    } else {
                        "Next hosted session uses direct UDP / UPnP"
                    },
                    Duration::from_secs(4),
                    self.cfg.coop_use_tunnel,
                );
            }
            Action::CoopCopyAddress => {
                let st = crate::coop::status();
                let addr = if !st.tunnel_url.is_empty() {
                    st.tunnel_url
                } else {
                    st.bind_display
                };
                if addr.is_empty() || addr.starts_with("Starting ") {
                    self.push_toast("Online", "Not Ready", "Wait for the tunnel URL to appear first", Duration::from_secs(3), false);
                } else {
                    match crate::coop::copy_to_clipboard(&addr) {
                        Ok(()) => self.push_toast("Online", "Address Copied", &format!("Copied {addr}"), Duration::from_secs(4), true),
                        Err(e) => self.push_toast("Online", "Copy Failed", &e, Duration::from_secs(4), false),
                    }
                }
            }
            Action::CoopStartLocalServer => {
                let port = self.cfg.coop_port;
                let use_tunnel = self.cfg.coop_use_tunnel;
                match crate::coop::start_local_server_with_tunnel(&self.stuff_dir, port, use_tunnel) {
                    Ok(started) => {
                        if started {
                            let msg = if use_tunnel {
                                "gottwoapples-server is starting a Cloudflare Tunnel (public IP hidden)"
                            } else {
                                "gottwoapples-server is running minimised on this PC"
                            };
                            self.push_toast("Online", "Server Started", msg, Duration::from_secs(4), true);
                        }
                        self.coop_join_server(&format!("127.0.0.1:{port}"));
                    }
                    Err(e) => self.push_toast("Online", "Server Not Started", &e, Duration::from_secs(6), false),
                }
            }
            Action::CoopHostLobby => {
                let use_tunnel = self.cfg.coop_use_tunnel;
                match crate::coop::host_lobby_with_tunnel(
                    self.cfg.coop_port,
                    &self.cfg.coop_player_name,
                    use_tunnel,
                    &self.stuff_dir,
                ) {
                    Ok(bind_addr) => {
                        let msg = if use_tunnel {
                            "Starting Cloudflare Tunnel (public IP hidden) — copy link from Online menu once ready".to_owned()
                        } else {
                            format!("Friends join {bind_addr}")
                        };
                        self.push_toast(
                            "P2P Co-Op",
                            "Lobby Hosting",
                            &msg,
                            Duration::from_secs(6),
                            true,
                        );
                    }
                    Err(e) => {
                        self.push_toast("P2P Co-Op", "Host Failed", &e, Duration::from_secs(5), false);
                    }
                }
            }
            Action::CoopLeaveLobby => {
                if !hook::enqueue(MainThreadCmd::CoopLeaveLobby) {
                    let _ = crate::coop::leave_lobby();
                }
                self.push_toast(
                    "P2P Co-Op",
                    "Lobby Closed",
                    "Disconnected cleanly, closed UDP socket & cleaned up remote peer proxies.",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::CoopToggleEmptyWorld => {
                let next = !crate::coop::status().empty_world;
                crate::coop::set_empty_world(next);
                self.disable_all_npcs = next;
                self.disable_all_traffic = next;
                self.ped_density = if next { 0.0 } else { 1.0 };
                self.veh_density = if next { 0.0 } else { 1.0 };
                self.decrease_peds = next;
                self.decrease_vehs = next;
                self.sync_hook_loops();
                let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                if !hook::enqueue(MainThreadCmd::SetPedDensity(self.ped_density)) {
                    let _ = trainer::direct_set_ped_density(base, &self.rvas, self.ped_density);
                }
                if !hook::enqueue(MainThreadCmd::SetVehDensity(self.veh_density)) {
                    let _ = trainer::direct_set_veh_density(base, &self.rvas, self.veh_density);
                }
                self.push_toast(
                    "P2P Co-Op",
                    if next { "Empty World ON" } else { "Empty World OFF" },
                    if next {
                        "Traffic & NPC density set to 0.00x — clean city for Co-Op"
                    } else {
                        "Restored normal traffic & pedestrian density (1.00x)."
                    },
                    Duration::from_secs(3),
                    next,
                );
            }
            Action::CoopToggleSyncWorld => {
                let next = !crate::coop::status().sync_world;
                crate::coop::set_sync_world(next);
            }
            Action::CoopToggleNametags => {
                let next = !crate::coop::status().show_nametags;
                crate::coop::set_show_nametags(next);
            }
            Action::CoopTogglePlayerBlips => {
                self.cfg.coop_player_blips = !self.cfg.coop_player_blips;
                crate::coop::set_player_blips(self.cfg.coop_player_blips);
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::CoopToggleSyncRadio => {
                self.cfg.coop_sync_radio = !self.cfg.coop_sync_radio;
                crate::coop::set_sync_radio(self.cfg.coop_sync_radio);
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::CoopToggleServerHud => {
                self.coop_server_hud = !self.coop_server_hud;
                self.sync_bridge();
            }
            Action::CoopToggleShareTraffic => {
                self.cfg.coop_share_traffic = !self.cfg.coop_share_traffic;
                crate::coop::set_share_traffic(self.cfg.coop_share_traffic);
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::CoopToggleTrafficDebug => {
                self.coop_traffic_debug = !self.coop_traffic_debug;
                self.cfg.coop_traffic_debug = self.coop_traffic_debug;
                let _ = self.cfg.save(&self.stuff_dir);
                self.sync_bridge();
            }
            Action::CoopToggleTrafficDebugMarkers => {
                self.coop_traffic_debug_markers = !self.coop_traffic_debug_markers;
                self.cfg.coop_traffic_debug_markers = self.coop_traffic_debug_markers;
                let _ = self.cfg.save(&self.stuff_dir);
                self.sync_bridge();
            }
            Action::CoopTeleportToPeer => {
                if let Some((peer_name, pos)) = crate::coop::first_peer_pos() {
                    let target = [pos[0] + 2.0, pos[1], pos[2] + 0.4];
                    if !hook::enqueue(MainThreadCmd::TeleportSafe(target)) {
                        let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
                        let _ = trainer::direct_teleport(base, &self.rvas, target);
                    }
                    self.push_toast(
                        "P2P Co-Op",
                        "Teleported to Peer",
                        &format!("Warped beside {peer_name} ({:.1}, {:.1}, {:.1})", pos[0], pos[1], pos[2]),
                        Duration::from_secs(3),
                        true,
                    );
                } else {
                    self.push_toast(
                        "P2P Co-Op",
                        "No Active Peer",
                        "Host or join a lobby (or enable Loopback Test Peer) first",
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            Action::CoopToggleLoopbackPeer => {
                let active = crate::coop::status().loopback_active;
                if active {
                    if !hook::enqueue(MainThreadCmd::CoopStopLoopbackPeer) {
                        crate::coop::stop_loopback_test_peer();
                    }
                    self.push_toast(
                        "P2P Co-Op",
                        "Loopback Stopped",
                        "The test player left the server.",
                        Duration::from_secs(3),
                        false,
                    );
                } else {
                    if !hook::enqueue(MainThreadCmd::CoopStartLoopbackPeer) {
                        let _ = crate::coop::start_loopback_test_peer(
                            [0.0, 0.0, 10.0],
                            self.rvas.protag_model_hash_0,
                            0,
                        );
                    }
                    self.push_toast(
                        "P2P Co-Op",
                        "Loopback Peer Active",
                        "A test player is joining and will circle you at 20 Hz",
                        Duration::from_secs(4),
                        true,
                    );
                }
            }
            Action::TriggerTransformedMeleeAttack => {
                let _ = hook::enqueue(MainThreadCmd::TriggerTransformedMeleeAttack);
            }
            Action::ToggleNpcAnimalAttackHotkey => {
                self.cfg.npc_animal_attack_hotkey = !self.cfg.npc_animal_attack_hotkey;
                hook::set_npc_animal_attack_hotkey(self.cfg.npc_animal_attack_hotkey);
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::ToggleAnimalJump => {
                self.cfg.animal_jump = !self.cfg.animal_jump;
                hook::set_animal_jump(self.cfg.animal_jump);
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "Play As Animals",
                    if self.cfg.animal_jump { "Animal Jump ON" } else { "Animal Jump OFF" },
                    if self.cfg.animal_jump {
                        "Tap Spacebar or Gamepad A/Cross while playing as an animal to leap"
                    } else {
                        "Animal jump hotkey disabled."
                    },
                    Duration::from_secs(3),
                    self.cfg.animal_jump,
                );
            }
            Action::TriggerAnimalJump => {
                let _ = hook::enqueue(MainThreadCmd::TriggerAnimalJump);
            }
            Action::ToggleFreeCamMouseLook => {
                self.cfg.freecam_mouse_look = !self.cfg.freecam_mouse_look;
                hook::set_freecam_mouse_look(self.cfg.freecam_mouse_look, self.cfg.freecam_mouse_sens);
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "FreeCam Camera",
                    if self.cfg.freecam_mouse_look { "Mouse-Look ON" } else { "Mouse-Look OFF" },
                    if self.cfg.freecam_mouse_look {
                        "Move mouse while Detached Photo Cam or No-Clip FreeCam is active to look around"
                    } else {
                        "FreeCam Mouse-Look disabled (0ms overhead)."
                    },
                    Duration::from_secs(3),
                    self.cfg.freecam_mouse_look,
                );
            }
            Action::AdjustFreeCamMouseSens => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                let next = (((self.cfg.freecam_mouse_sens + d as f32 * 0.1) * 10.0).round() / 10.0)
                    .clamp(0.2, 3.0);
                self.cfg.freecam_mouse_sens = next;
                hook::set_freecam_mouse_look(self.cfg.freecam_mouse_look, next);
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::ToggleWearAppearanceMode => {
                self.wear_appearance_mode = !self.wear_appearance_mode;
                self.push_toast(
                    "Skin Changer",
                    if self.wear_appearance_mode {
                        "Wear Appearance Mode ON"
                    } else {
                        "Full Model Swap Mode"
                    },
                    if self.wear_appearance_mode {
                        "Selecting any human NPC now wears their MetaPed look on your protagonist (moves, melee & cutscenes kept)"
                    } else {
                        "Selecting a skin now performs a full player model swap."
                    },
                    Duration::from_secs(4),
                    self.wear_appearance_mode,
                );
            }
            Action::AdjustAppearanceVariant => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.appearance_variant_idx =
                    ((self.appearance_variant_idx as i32 + d).rem_euclid(8)) as u32;
            }
            Action::RevertCharacterAppearance => {
                if hook::enqueue(MainThreadCmd::RevertCharacterAppearance) {
                    self.active_skin_label = "Default Protagonist".to_owned();
                    self.push_toast(
                        "Character Appearance",
                        "Reverted",
                        "Restored native protagonist appearance and unhooked callsite pinning cleanly",
                        Duration::from_secs(3),
                        true,
                    );
                }
            }
            Action::PedVocalizeNow => {
                let _ = hook::enqueue(MainThreadCmd::PedVocalize {
                    style_idx: self.vocalize_style_idx,
                    pain_type: self.vocalize_pain_type,
                });
            }
            Action::CycleVocalizeStyle => {
                let n = VOCALIZE_STYLE_LABELS.len() as i32;
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.vocalize_style_idx =
                    ((i32::from(self.vocalize_style_idx) + d).rem_euclid(n)) as u8;
            }
            Action::AdjustVocalizePainType => {
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.vocalize_pain_type =
                    ((self.vocalize_pain_type as i32 + d).rem_euclid(14)) as u32;
            }
            Action::EquipFunctionalBag(bag_idx) => {
                const BAG_NAMES: &[&str] = &[
                    "Backpack",
                    "Duffel Bag",
                    "Stash Bag",
                    "Explosives Bag",
                    "Tote Bag",
                    "Briefcase",
                    "Cooler",
                    "Crate",
                    "Wallet",
                ];
                let lbl = BAG_NAMES.get(bag_idx as usize).copied().unwrap_or("Bag");
                let _ = hook::enqueue(MainThreadCmd::EquipFunctionalBag(bag_idx));
                self.push_toast(
                    "Carry Bags",
                    lbl,
                    &format!("Equipped functional {lbl} into inventory & carry slot"),
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::RemoveFunctionalBag => {
                let _ = hook::enqueue(MainThreadCmd::RemoveFunctionalBag);
                self.push_toast(
                    "Carry Bags",
                    "Bag Removed",
                    "Unequipped carry bag from inventory & cleared duffel slot.",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleRevealFullMap => {
                self.cfg.reveal_full_map = !self.cfg.reveal_full_map;
                let _ = hook::enqueue(MainThreadCmd::SetRevealFullMap(self.cfg.reveal_full_map));
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "World Map",
                    if self.cfg.reveal_full_map {
                        "Full Map Revealed"
                    } else {
                        "Fog of War Restored"
                    },
                    if self.cfg.reveal_full_map {
                        "Disabled Fog of War across the entire Pause Map & Minimap"
                    } else {
                        "Re-enabled standard Map Fog of War."
                    },
                    Duration::from_secs(4),
                    self.cfg.reveal_full_map,
                );
            }
            Action::ResetMapFogOfWar => {
                self.cfg.reveal_full_map = false;
                let _ = hook::enqueue(MainThreadCmd::ResetMapFogOfWar);
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "World Map",
                    "Fog Reset",
                    "Cleared discovered map tiles and restored Fog of War.",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::CycleMovementClipSet => {
                let n = MOVEMENT_STYLE_LABELS.len() as i32;
                let d = if step_dir == 0 { 1 } else { step_dir };
                self.movement_clipset_style =
                    ((i32::from(self.movement_clipset_style) + d).rem_euclid(n)) as u8;
                let lbl = MOVEMENT_STYLE_LABELS[self.movement_clipset_style as usize];
                let _ = hook::enqueue(MainThreadCmd::SetMovementClipSetStyle(
                    self.movement_clipset_style,
                ));
                self.push_toast(
                    "Movement Style",
                    lbl,
                    &format!("Applied '{lbl}' locomotion style safely via LocoController"),
                    Duration::from_secs(3),
                    self.movement_clipset_style != 0,
                );
            }

            // --- Settings ---
            Action::ApplyTheme(idx) => {
                if let Some(theme) = THEMES.get(idx) {
                    self.cfg.apply_theme(theme);
                    self.push_toast("Themes", "Theme Applied", theme.name, Duration::from_secs(3), false);
                }
            }
            Action::ApplyCustomTheme(idx) => {
                if let Some(name) = self.custom_themes.get(idx).cloned() {
                    if trainer::load_custom_theme(&self.stuff_dir, &name, &mut self.cfg) {
                        self.push_toast("Themes", "Custom Theme Loaded", &name, Duration::from_secs(3), true);
                    } else {
                    }
                }
            }
            Action::AdjustColourR(t) => {
                let c = self.colour_mut(t);
                c.r = (c.r as i32 + step_dir * 5).rem_euclid(256) as u8;
            }
            Action::AdjustColourG(t) => {
                let c = self.colour_mut(t);
                c.g = (c.g as i32 + step_dir * 5).rem_euclid(256) as u8;
            }
            Action::AdjustColourB(t) => {
                let c = self.colour_mut(t);
                c.b = (c.b as i32 + step_dir * 5).rem_euclid(256) as u8;
            }
            Action::AdjustColourA(t) => {
                let c = self.colour_mut(t);
                c.a = (c.a as i32 + step_dir * 5).rem_euclid(256) as u8;
            }
            Action::ApplyPresetColour(t, idx) => {
                if let Some((_, rgb)) = PRESET_COLOURS.get(idx) {
                    let c = self.colour_mut(t);
                    c.r = rgb[0];
                    c.g = rgb[1];
                    c.b = rgb[2];
                }
            }
            Action::ToggleRainbow => {
                self.cfg.rainbow_mode = !self.cfg.rainbow_mode;
            }
            Action::SetFont(target, font) => match target {
                FontTarget::Title => self.cfg.font_title = font,
                FontTarget::Options => self.cfg.font_options = font,
                FontTarget::Selection => self.cfg.font_selection = font,
                FontTarget::Breaks => self.cfg.font_breaks = font,
            },
            Action::AdjustMenuPosX => {
                self.cfg.menu_pos_x = (self.cfg.menu_pos_x + step_dir as f32 * 0.01).clamp(-0.055, 0.72);
            }
            Action::AdjustMenuPosY => {
                self.cfg.menu_pos_y = (self.cfg.menu_pos_y + step_dir as f32 * 0.01).clamp(-0.065, 0.55);
            }
            Action::ResetMenuPos => {
                self.cfg.menu_pos_x = 0.0;
                self.cfg.menu_pos_y = 0.0;
            }
            Action::ToggleModernUi => {
                self.cfg.modern_ui = !self.cfg.modern_ui;
                self.push_toast(
                    "Display",
                    if self.cfg.modern_ui { "Modern Revamp UI" } else { "Classic UI" },
                    if self.cfg.modern_ui {
                        "Switched to Modern Revamp rounded-glass UI across all 16 themes"
                    } else {
                        "Switched to Classic MenyooSP sharp-rectangle UI."
                    },
                    Duration::from_secs(2),
                    false,
                );
            }
            Action::ToggleGradients => self.cfg.gradients = !self.cfg.gradients,
            Action::ToggleTitleboxGlobe => self.cfg.titlebox_globe = !self.cfg.titlebox_globe,
            Action::ToggleThinLine => self.cfg.thin_line_over_footer = !self.cfg.thin_line_over_footer,
            Action::ToggleCentreTitle => self.cfg.centre_title = !self.cfg.centre_title,
            Action::ToggleCentreOptions => self.cfg.centre_options = !self.cfg.centre_options,
            Action::ToggleCentreBreaks => self.cfg.centre_breaks = !self.cfg.centre_breaks,
            Action::ToggleMouseSupport => self.cfg.mouse_support = !self.cfg.mouse_support,
            Action::ToggleCategoryBanners => self.cfg.category_banners = !self.cfg.category_banners,
            Action::ToggleShowPreviews => {
                self.cfg.show_previews = !self.cfg.show_previews;
                self.push_toast(
                    "Previews",
                    if self.cfg.show_previews { "PNG Cards ON" } else { "PNG Cards OFF" },
                    if self.cfg.show_previews {
                        "Showing floating PNG preview cards beside menu."
                    } else {
                        "Floating item preview cards hidden."
                    },
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleQuickHotkeys => self.cfg.quick_hotkeys = !self.cfg.quick_hotkeys,
            Action::CycleOpenKey => {
                let cur = OPEN_KEYS
                    .iter()
                    .position(|&(_, vk)| vk == self.cfg.open_key_vk)
                    .unwrap_or(0);
                let next = ((cur as i32 + step_dir).rem_euclid(OPEN_KEYS.len() as i32)) as usize;
                self.cfg.open_key_vk = OPEN_KEYS[next].1;
                self.sync_bridge();
            }
            Action::RebindFreeCam(slot) => {
                if step_dir == 0 {
                    // Enter/Select: enter live "Press any key..." capture mode!
                    self.pending_rebind = Some(slot);
                    BRIDGE.awaiting_rebind.store(true, Ordering::Relaxed);
                    let label = Self::freecam_slot_name(slot);
                    self.push_toast(
                        "FreeCam Keys",
                        label,
                        "Press any key to bind (Esc = Cancel, Backspace = Unbind)...",
                        Duration::from_secs(4),
                        false,
                    );
                } else {
                    let cur_vk = self.freecam_vk(slot);
                    let idx = FREECAM_CYCLE_KEYS
                        .iter()
                        .position(|&k| k == cur_vk)
                        .unwrap_or(0);
                    let next = ((idx as i32 + step_dir)
                        .rem_euclid(FREECAM_CYCLE_KEYS.len() as i32)) as usize;
                    let new_vk = FREECAM_CYCLE_KEYS[next];
                    self.set_freecam_vk(slot, new_vk);
                    self.sync_bridge();
                    if self.cfg.sync_with_config {
                        let _ = self.cfg.save(&self.stuff_dir);
                    }
                }
            }
            Action::ApplyFreeCamPreset(preset) => {
                let (name, binds): (&str, [u8; 7]) = match preset {
                    1 => ("ZQSD (AZERTY)", [0x5A, 0x53, 0x51, 0x44, 0x45, 0x41, 0x10]),
                    2 => ("WASD + Space / Ctrl", [0x57, 0x53, 0x41, 0x44, 0x20, 0x11, 0x10]),
                    3 => ("Arrow Keys + PgUp/PgDn", [0x26, 0x28, 0x25, 0x27, 0x21, 0x22, 0x10]),
                    4 => ("Numpad Flight", [0x68, 0x62, 0x64, 0x66, 0x69, 0x63, 0x6B]),
                    _ => ("WASD + E / Q", [0x57, 0x53, 0x41, 0x44, 0x45, 0x51, 0x10]),
                };
                self.cfg.freecam_fwd_vk = binds[0];
                self.cfg.freecam_back_vk = binds[1];
                self.cfg.freecam_left_vk = binds[2];
                self.cfg.freecam_right_vk = binds[3];
                self.cfg.freecam_up_vk = binds[4];
                self.cfg.freecam_down_vk = binds[5];
                self.cfg.freecam_turbo_vk = binds[6];
                self.pending_rebind = None;
                self.sync_bridge();
                if self.cfg.sync_with_config {
                    let _ = self.cfg.save(&self.stuff_dir);
                }
                self.push_toast(
                    "FreeCam Keys",
                    name,
                    "Applied preset and saved to GotTwoApples.ini.",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ResetFreeCamBinds => {
                self.cfg.freecam_fwd_vk = 0x57;
                self.cfg.freecam_back_vk = 0x53;
                self.cfg.freecam_left_vk = 0x41;
                self.cfg.freecam_right_vk = 0x44;
                self.cfg.freecam_up_vk = 0x45;
                self.cfg.freecam_down_vk = 0x51;
                self.cfg.freecam_turbo_vk = 0x10;
                self.cfg.freecam_toggle_vk = 0x00;
                self.cfg.freecam_grapple_vk = 0x47;
                self.pending_rebind = None;
                self.sync_bridge();
                if self.cfg.sync_with_config {
                    let _ = self.cfg.save(&self.stuff_dir);
                }
                self.push_toast(
                    "FreeCam Keys",
                    "Reset",
                    "Back to G fly, Shift fast.",
                    Duration::from_secs(3),
                    true,
                );
            }
            Action::ToggleFirstPerson => {
                self.first_person_mode = !self.first_person_mode;
                if self.first_person_mode {
                    self.detached_cam_mode = false;
                }
                self.sync_hook_loops();
                self.push_toast(
                    "First-Person Mode",
                    if self.first_person_mode { "ON" } else { "OFF" },
                    if self.first_person_mode {
                        "First-Person POV active (on foot & in vehicles)"
                    } else {
                        "Restored native third-person camera."
                    },
                    Duration::from_secs(3),
                    self.first_person_mode,
                );
            }
            Action::ToggleFpHidePed => {
                self.fp_hide_ped = !self.fp_hide_ped;
                self.sync_hook_loops();
            }
            Action::AdjustFpEyeZ => {
                self.fp_eye_z = (self.fp_eye_z + step_dir as f32 * 0.02).clamp(0.25, 1.35);
                self.sync_hook_loops();
            }
            Action::AdjustFpFwdOff => {
                self.fp_fwd_off = (self.fp_fwd_off + step_dir as f32 * 0.02).clamp(-0.35, 0.85);
                self.sync_hook_loops();
            }
            Action::AdjustFpFov => {
                self.fp_fov_deg = (self.fp_fov_deg + step_dir as f32 * 2.0).clamp(50.0, 115.0);
                self.sync_hook_loops();
            }
            Action::CycleFpVehMode => {
                self.fp_veh_mode = ((self.fp_veh_mode as i32 + step_dir).rem_euclid(3)) as u32;
                self.sync_hook_loops();
            }
            Action::ResetFirstPersonSettings => {
                self.fp_eye_z = 0.66;
                self.fp_fwd_off = 0.14;
                self.fp_fov_deg = 82.0;
                self.fp_hide_ped = true;
                self.fp_veh_mode = 0;
                self.sync_hook_loops();
                self.push_toast(
                    "First-Person Mode",
                    "Reset",
                    "Restored 82 deg FOV, +0.66m eye height & Driver Seat POV.",
                    Duration::from_secs(3),
                    false,
                );
            }
            Action::ToggleDetachedCam => {
                self.detached_cam_mode = !self.detached_cam_mode;
                if self.detached_cam_mode {
                    self.first_person_mode = false;
                    if self.freecam_enabled {
                        self.freecam_enabled = false;
                        let _ = hook::enqueue(MainThreadCmd::SetEntityFrozen(false));
                    }
                    hook::reset_detached_cam_seed();
                }
                self.sync_hook_loops();
                self.push_toast(
                    "FreeCam",
                    if self.detached_cam_mode { "ON" } else { "OFF" },
                    if self.detached_cam_mode {
                        "Close the menu to fly. Sticks or WASD + mouse; RT/LT or E/Q for up/down."
                    } else {
                        "Camera back on your character."
                    },
                    Duration::from_secs(3),
                    self.detached_cam_mode,
                );
            }
            Action::TeleportPlayerToPhotoCam => {
                if let Some(pos) = hook::detached_cam_pos() {
                    hook::enqueue(MainThreadCmd::Teleport(pos));
                    self.push_toast(
                        "Photo / Drone Cam",
                        "Teleported",
                        &format!("Warped player to {:.1}, {:.1}, {:.1}", pos[0], pos[1], pos[2]),
                        Duration::from_secs(3),
                        true,
                    );
                } else {
                    self.push_toast(
                        "Photo / Drone Cam",
                        "Not Active",
                        "Enable Detached Photo / Drone Cam first.",
                        Duration::from_secs(3),
                        false,
                    );
                }
            }
            Action::ToggleMayhemTraffic => {
                self.mayhem_traffic = !self.mayhem_traffic;
                self.sync_hook_loops();
                self.push_toast(
                    "Traffic Chaos",
                    if self.mayhem_traffic { "Mayhem ON" } else { "Mayhem OFF" },
                    if self.mayhem_traffic {
                        "Nearby NPC traffic is flooring it"
                    } else {
                        "Restored normal street traffic."
                    },
                    Duration::from_secs(3),
                    self.mayhem_traffic,
                );
            }
            Action::LaunchLookedAtVehicle => {
                hook::enqueue(MainThreadCmd::LaunchLookedAtVehicle);
                self.push_toast("Vehicle Chaos", "Launched", "Blasted looked-at car skyward", Duration::from_secs(2), true);
            }
            Action::ExplodeLookedAtVehicle => {
                hook::enqueue(MainThreadCmd::ExplodeLookedAtVehicle);
                self.push_toast("Vehicle Chaos", "Detonated", "Exploded looked-at car", Duration::from_secs(2), true);
            }
            Action::StealNearestVehicle => {
                hook::enqueue(MainThreadCmd::StealNearestVehicle);
                self.push_toast("Vehicle", "Instant Steal", "Warped into nearest vehicle driver seat", Duration::from_secs(2), true);
            }
            Action::HulkGroundSlamNow => {
                hook::enqueue(MainThreadCmd::HulkGroundSlam);
                self.push_toast("Superpowers", "Ground Slam", "Unleashed 44m shockwave & perimeter blast", Duration::from_secs(3), true);
            }
            Action::ToggleHulkSlamLoop => {
                self.hulk_slam_loop = !self.hulk_slam_loop;
                self.sync_hook_loops();
                self.push_toast(
                    "Superpowers",
                    if self.hulk_slam_loop { "Slam Hotkey ON" } else { "Slam Hotkey OFF" },
                    if self.hulk_slam_loop { "Press Space+E or LB+X to slam anytime" } else { "Disabled Slam hotkey." },
                    Duration::from_secs(3),
                    self.hulk_slam_loop,
                );
            }
            Action::ToggleRedHulk => {
                self.red_hulk_mode = !self.red_hulk_mode;
                if self.red_hulk_mode {
                    if self.red_hulk_prev_skin_label.is_none() {
                        self.red_hulk_prev_skin_label = Some(self.active_skin_label.clone());
                    }
                    self.active_skin_label = "Story Character (M) #4C60 (Red Hulk)".into();
                } else {
                    self.active_skin_label = self
                        .red_hulk_prev_skin_label
                        .take()
                        .unwrap_or_else(|| "Original Story Character".into());
                }
                self.sync_hook_loops();
                let _ = hook::enqueue(MainThreadCmd::SetRedHulkMode(self.red_hulk_mode));
                self.push_toast(
                    "Fun & Chaos",
                    if self.red_hulk_mode { "RED HULK ON" } else { "Red Hulk OFF" },
                    if self.red_hulk_mode {
                        "Story Character (M) #4C60 + 1.5x Super Run & 1.75x Super Jump + lighter explosive melee + Punch (crouch disabled)"
                    } else {
                        "Restored original player model and reset powers back to default."
                    },
                    Duration::from_secs(4),
                    self.red_hulk_mode,
                );
            }
            Action::ToggleSuperPunch => {
                self.super_punch_mode = !self.super_punch_mode;
                self.sync_hook_loops();
                self.push_toast(
                    "Fun & Chaos",
                    if self.super_punch_mode { "PUNCH ON" } else { "Punch OFF" },
                    if self.super_punch_mode {
                        "Heavy knockback enabled — melee punches send vehicles & peds flying"
                    } else if self.red_hulk_mode {
                        "Standalone Punch OFF (still active while Red Hulk is ON)."
                    } else {
                        "Heavy melee knockback disabled."
                    },
                    Duration::from_secs(3),
                    self.super_punch_mode,
                );
            }
            Action::ToggleGrapplePull => {
                self.execute(Action::ToggleFreeCam, 0);
            }
            Action::OrbitalStrikeAtCrosshair => {
                hook::enqueue(MainThreadCmd::OrbitalStrikeAtCrosshair);
                self.push_toast("Orbital Cannon", "Strike Fired", "5-stage sky-to-ground beam incoming", Duration::from_secs(3), true);
            }
            Action::ToggleFreezeWorldPhoto => {
                self.freeze_world_photo = !self.freeze_world_photo;
                self.sync_hook_loops();
                self.push_toast(
                    "Photo Mode",
                    if self.freeze_world_photo { "World Frozen" } else { "World Resumed" },
                    if self.freeze_world_photo {
                        "Froze nearby NPCs, traffic & world clock"
                    } else {
                        "Unfroze NPCs, traffic & resumed clock."
                    },
                    Duration::from_secs(3),
                    self.freeze_world_photo,
                );
            }
            Action::TogglePhotoModeUnrestricted => {
                self.cfg.photo_mode_unrestricted = !self.cfg.photo_mode_unrestricted;
                if !self.cfg.photo_mode_unrestricted {
                    hook::reset_photo_mode_cam();
                }
                self.sync_hook_loops();
                let _ = self.cfg.save(&self.stuff_dir);
                self.push_toast(
                    "Photo Mode",
                    if self.cfg.photo_mode_unrestricted {
                        "Camera Unlocked"
                    } else {
                        "Camera Restricted"
                    },
                    if self.cfg.photo_mode_unrestricted {
                        "Move freely in Photo Mode (Left Stick/WASD, LT/RT or Q/E, L3/Shift fast, R3/Ctrl slow)."
                    } else {
                        "Restored native Photo Mode distance & collision limits."
                    },
                    Duration::from_secs(4),
                    self.cfg.photo_mode_unrestricted,
                );
            }
            Action::ToggleSyncConfig => {
                self.cfg.sync_with_config = !self.cfg.sync_with_config;
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::ToggleProxyLog => {
                self.cfg.proxy_log_enabled = !self.cfg.proxy_log_enabled;
                self.sync_bridge();
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::ToggleDiscordRpc => {
                self.cfg.discord_rpc_enabled = !self.cfg.discord_rpc_enabled;
                crate::discord::sync_config(&self.cfg);
                let _ = self.cfg.save(&self.stuff_dir);
            }
            Action::SaveConfigNow => match self.cfg.save(&self.stuff_dir) {
                Ok(_) => self.push_toast(
                    "",
                    "",
                    "Saved GotTwoApples.ini — faster than Engine announcing Sandbox Engine PC.",
                    Duration::from_secs(4),
                    true,
                ),
                Err(_) => {}
            },
            Action::ResetMenuSettings => {
                self.cfg = MenyooConfig::default();
                hook::reset_photo_mode_cam();
                self.sync_bridge();
                self.sync_hook_loops();
                crate::discord::sync_config(&self.cfg);
                self.push_toast("", "", "Restored exact 1:1 GotTwoApples Classic Cyan defaults.", Duration::from_secs(3), true);
            }
        }
    }
    fn pick_humanoid_ped_hash(&self, skip: usize) -> u64 {
        let mut humanoids: Vec<u64> = self
            .live_peds
            .iter()
            .filter(|p| p.is_loaded && p.category == crate::names::PedCatalogCategory::Npc)
            .map(|p| p.hash64)
            .collect();
        if humanoids.is_empty() {
            humanoids = self
                .live_peds
                .iter()
                .filter(|p| p.category != crate::names::PedCatalogCategory::Animal)
                .map(|p| p.hash64)
                .collect();
        }
        if !humanoids.is_empty() {
            return humanoids[skip % humanoids.len()];
        }
        self.live_peds
            .get(skip)
            .or_else(|| self.live_peds.first())
            .map_or(0, |p| p.hash64)
    }

    fn push_live_clock_time(&self, h: i32, m: i32, s: i32) {
        if !hook::enqueue(MainThreadCmd::SetClockTime {
            hour: h,
            minute: m,
            second: s,
        }) {
            let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
            let _ = trainer::direct_set_clock_time(base, &self.rvas, h, m, s);
        }
    }
}

/// Returns current local wall-clock `(hour, minute, second)` via Win32 `GetLocalTime`.
fn local_hms() -> (i32, i32, i32) {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTimeWin {
        year: u16,
        month: u16,
        dow: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        ms: u16,
    }
    unsafe extern "system" {
        fn GetLocalTime(st: *mut SystemTimeWin);
    }
    let mut st = SystemTimeWin::default();
    // SAFETY: plain Win32 local-time struct fill.
    unsafe { GetLocalTime(&mut st) };
    (i32::from(st.hour), i32::from(st.minute), i32::from(st.second))
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h as i32).rem_euclid(360) {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r + m) * 255.0).round() as u8,
        ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8,
    )
}

const INVENTORY_QTY_PRESETS: [u32; 5] = [1, 5, 10, 25, 50];

const WARDROBE_SLOT_DEFS: [(&str, &str); 23] = [
    ("All Slots", "all"),
    ("Hair", "hair"),
    ("Hair Color (322)", "haircolor"),
    ("Beard", "beard"),
    ("Mustache", "mustache"),
    ("Stubble", "stubble"),
    ("Shirts", "shirts"),
    ("T-Shirts", "tshirts"),
    ("Sweatshirts", "sweatshirts"),
    ("Tanktops", "tanktops"),
    ("Jackets", "jackets"),
    ("Dresses", "dress"),
    ("Pants", "pants"),
    ("Shorts", "shorts"),
    ("Skirts", "skirts"),
    ("Shoes", "shoes"),
    ("Hats", "hats"),
    ("Shades / Glasses", "shades"),
    ("Masks", "masks"),
    ("Gloves", "gloves"),
    ("Watches", "watches"),
    ("Bags", "bags"),
    ("Underwear", "underwear"),
];

/// One row of the FiveM-style Wardrobe.
pub(crate) struct WardrobeCategoryDef {
    pub label: &'static str,
    /// `names.json` wardrobe slots shown in this category.
    pub slots: &'static [&'static str],
    /// Footer text while browsing.
    pub desc: &'static str,
    /// What "None" takes off.
    pub none_desc: &'static str,
    /// Camera framing: 1 head, 2 upper body, 3 full body, 4 legs and feet.
    pub focus: u8,
}

/// `wardrobe_tried` / hover marker for the "None" row.
const WARDROBE_NONE_ROW: usize = usize::MAX;

pub(crate) const WARDROBE_CATEGORIES: [WardrobeCategoryDef; 14] = [
    WardrobeCategoryDef { label: "Hair Styles", slots: &["hair"], desc: "Browse hairstyles", none_desc: "the hairstyle", focus: 1 },
    WardrobeCategoryDef { label: "Hair Colour", slots: &["haircolor"], desc: "Browse hair colours", none_desc: "the hair colour", focus: 1 },
    WardrobeCategoryDef { label: "Facial Hair", slots: &["beard", "mustache", "stubble"], desc: "Browse beards, moustaches and stubble", none_desc: "facial hair", focus: 1 },
    WardrobeCategoryDef { label: "Hats & Helmets", slots: &["hats"], desc: "Browse hats, caps and helmets", none_desc: "the hat", focus: 1 },
    WardrobeCategoryDef { label: "Masks", slots: &["masks"], desc: "Browse masks", none_desc: "the mask", focus: 1 },
    WardrobeCategoryDef { label: "Glasses", slots: &["shades"], desc: "Browse glasses and sunglasses", none_desc: "the glasses", focus: 1 },
    WardrobeCategoryDef { label: "Shirts & Tops", slots: &["shirts", "tshirts", "sweatshirts", "tanktops"], desc: "Browse shirts, T-shirts, sweatshirts and tank tops", none_desc: "the top", focus: 2 },
    WardrobeCategoryDef { label: "Jackets", slots: &["jackets"], desc: "Browse jackets and coats", none_desc: "the jacket", focus: 2 },
    WardrobeCategoryDef { label: "Dresses", slots: &["dress"], desc: "Browse dresses", none_desc: "the dress", focus: 3 },
    WardrobeCategoryDef { label: "Pants & Skirts", slots: &["pants", "shorts", "skirts"], desc: "Browse trousers, shorts and skirts", none_desc: "the trousers", focus: 4 },
    WardrobeCategoryDef { label: "Shoes", slots: &["shoes"], desc: "Browse shoes", none_desc: "the shoes", focus: 4 },
    WardrobeCategoryDef { label: "Gloves & Watches", slots: &["gloves", "watches"], desc: "Browse gloves and watches", none_desc: "gloves and watches", focus: 2 },
    WardrobeCategoryDef { label: "Bags", slots: &["bags"], desc: "Browse bags and backpacks", none_desc: "the bag", focus: 3 },
    WardrobeCategoryDef { label: "Underwear", slots: &["underwear"], desc: "Browse underwear", none_desc: "the underwear", focus: 3 },
];

/// The catalog items in a Wardrobe category that fit the current character (male / female /
/// unisex), in catalog order.
pub(crate) fn wardrobe_category_items(
    items: &[crate::names::WardrobeItemEntry],
    cat: &WardrobeCategoryDef,
    active_metaped_type: u8,
) -> Vec<usize> {
    let gcode = gender_filter_code(0, active_metaped_type);
    items
        .iter()
        .enumerate()
        .filter(|(_, it)| cat.slots.iter().any(|s| it.slot.eq_ignore_ascii_case(s)))
        .filter(|(_, it)| crate::names::gender_matches(&it.gender, gcode))
        .map(|(i, _)| i)
        .collect()
}

pub(crate) fn gender_filter_code(filter_idx: usize, active_metaped_type: u8) -> &'static str {
    match filter_idx % 5 {
        0 => match active_metaped_type {
            0 => "auto_m",
            1 => "auto_f",
            _ => "all",
        },
        1 => "M",
        2 => "F",
        3 => "U",
        _ => "all",
    }
}

fn filter_wardrobe_item_indices(
    items: &[crate::names::WardrobeItemEntry],
    slot_key: &str,
    gender_filter_idx: usize,
    grooming_only: bool,
    active_metaped_type: u8,
    search: &str,
) -> Vec<usize> {
    let gcode = gender_filter_code(gender_filter_idx, active_metaped_type);
    let needle = search.trim().to_ascii_lowercase();
    let hex_needle = needle.strip_prefix("0x").unwrap_or(&needle);
    let mut out = Vec::with_capacity(items.len().min(600));
    for (idx, it) in items.iter().enumerate() {
        if slot_key != "all" && !it.slot.eq_ignore_ascii_case(slot_key) {
            continue;
        }
        if grooming_only && !(it.grooming || crate::names::is_grooming_slot(&it.slot)) {
            continue;
        }
        if !crate::names::gender_matches(&it.gender, gcode) {
            continue;
        }
        if !needle.is_empty()
            && !it.name.to_ascii_lowercase().contains(&needle)
            && !it.slot.to_ascii_lowercase().contains(&needle)
            && !it.gender.to_ascii_lowercase().contains(&needle)
            && !crate::names::gender_label(&it.gender)
                .to_ascii_lowercase()
                .contains(&needle)
            && (hex_needle.is_empty() || !format!("{:08x}", it.item_hash).contains(hex_needle))
        {
            continue;
        }
        out.push(idx);
    }
    out
}

fn filter_inventory_item_indices(
    items: &[crate::names::InventoryItemEntry],
    category: &str,
    search: &str,
) -> Vec<usize> {
    let needle = search.trim().to_ascii_lowercase();
    let hex_needle = needle.strip_prefix("0x").unwrap_or(&needle);
    let mut out = Vec::with_capacity(items.len());
    for (idx, it) in items.iter().enumerate() {
        if category != "All" && it.category != category {
            continue;
        }
        if !needle.is_empty()
            && !it.name.to_ascii_lowercase().contains(&needle)
            && !it.category.to_ascii_lowercase().contains(&needle)
            && !it.desc.to_ascii_lowercase().contains(&needle)
            && (hex_needle.is_empty() || !format!("{:08x}", it.item_hash).contains(hex_needle))
        {
            continue;
        }
        out.push(idx);
    }
    out
}

fn filter_ped_indices(peds: &[PedCatalogEntry], filter_idx: usize, search: &str) -> Vec<usize> {
    let needle = search.trim().to_ascii_lowercase();
    let hex_needle = needle.strip_prefix("0x").unwrap_or(&needle);
    let fidx = filter_idx % PED_CATEGORY_FILTERS.len();
    let mut out = Vec::with_capacity(peds.len());
    for (idx, p) in peds.iter().enumerate() {
        let cat_ok = match fidx {
            1 => p.has_display_name,
            2 => p.category == crate::names::PedCatalogCategory::Player,
            3 => p.category == crate::names::PedCatalogCategory::Npc,
            4 => p.category == crate::names::PedCatalogCategory::Animal,
            _ => true,
        };
        if !cat_ok {
            continue;
        }
        if !needle.is_empty() {
            let matches = p.name.to_ascii_lowercase().contains(&needle)
                || p.display_name.to_ascii_lowercase().contains(&needle)
                || (!p.model_name.is_empty()
                    && p.model_name.to_ascii_lowercase().contains(&needle))
                || (!hex_needle.is_empty() && format!("{:016x}", p.hash64).contains(hex_needle));
            if !matches {
                continue;
            }
        }
        out.push(idx);
    }
    out
}

fn filter_live_stats_entries(
    stats: &[trainer::LiveStatEntry],
    filter_idx: usize,
    search: &str,
) -> Vec<(usize, trainer::LiveStatEntry)> {
    let needle = search.trim().to_ascii_lowercase();
    let hex_needle = needle.strip_prefix("0x").unwrap_or(&needle);
    let fidx = filter_idx % 5;
    let mut out = Vec::new();
    for (idx, s) in stats.iter().enumerate() {
        let cat_ok = match fidx {
            1 => s.category == trainer::LiveStatCategory::Fitness,
            2 => s.category == trainer::LiveStatCategory::Relationship,
            3 => s.category == trainer::LiveStatCategory::Criminal,
            4 => s.category == trainer::LiveStatCategory::Other,
            _ => true,
        };
        if !cat_ok {
            continue;
        }
        if !needle.is_empty() {
            let matches = s.name.to_ascii_lowercase().contains(&needle)
                || (!hex_needle.is_empty()
                    && format!("{:08x}", s.id.base_hash).contains(hex_needle));
            if !matches {
                continue;
            }
        }
        out.push((idx, s.clone()));
    }
    out
}

fn filter_mission_indices(
    missions: &[crate::names::MissionCatalogEntry],
    chapter: &str,
    search: &str,
) -> Vec<usize> {
    let needle = search.trim().to_ascii_lowercase();
    let hex_needle = needle.strip_prefix("0x").unwrap_or(&needle);
    let mut out = Vec::with_capacity(missions.len());
    for (idx, m) in missions.iter().enumerate() {
        if hook::is_unsafe_direct_script_name(&m.name) {
            continue;
        }
        if chapter != "All" && m.chapter != chapter {
            continue;
        }
        if !needle.is_empty() {
            let matches = m.name.to_ascii_lowercase().contains(&needle)
                || m.chapter.to_ascii_lowercase().contains(&needle)
                || m.description.to_ascii_lowercase().contains(&needle)
                || (!hex_needle.is_empty()
                    && format!("{:08x}", m.script_hash).contains(hex_needle));
            if !matches {
                continue;
            }
        }
        out.push(idx);
    }
    out
}

pub fn filter_body_morph_indices(
    morphs: &[crate::names::BodyMorphEntry],
    region: &str,
) -> Vec<usize> {
    let mut out = Vec::with_capacity(morphs.len());
    for (idx, m) in morphs.iter().enumerate() {
        if region != "All" && m.region != region {
            continue;
        }
        out.push(idx);
    }
    out
}

pub fn filter_tattoo_indices(
    tattoos: &[crate::names::TattooEntry],
    zone: &str,
    search: &str,
) -> Vec<usize> {
    let needle = search.trim().to_ascii_lowercase();
    let hex_needle = needle.strip_prefix("0x").unwrap_or(&needle);
    let mut out = Vec::with_capacity(tattoos.len());
    for (idx, t) in tattoos.iter().enumerate() {
        if zone != "All" && t.zone != zone {
            continue;
        }
        if !needle.is_empty() {
            let matches = t.name.to_ascii_lowercase().contains(&needle)
                || t.zone.to_ascii_lowercase().contains(&needle)
                || t.slot.to_ascii_lowercase().contains(&needle)
                || t.gender.to_ascii_lowercase().contains(&needle)
                || (!hex_needle.is_empty()
                    && (format!("{:08x}", t.item_hash).contains(hex_needle)
                        || format!("{:08x}", t.cat_hash).contains(hex_needle)));
            if !matches {
                continue;
            }
        }
        out.push(idx);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::PedCatalogCategory;

    #[test]
    fn wave6_body_morph_and_tattoo_filters() {
        let morphs = vec![
            crate::names::BodyMorphEntry {
                region: "Torso".into(),
                name: "Chest Width".into(),
                expr_hash: 0x1111_0001,
                min: -1.0,
                max: 1.0,
            },
            crate::names::BodyMorphEntry {
                region: "Arms".into(),
                name: "Bicep Size".into(),
                expr_hash: 0x2222_0002,
                min: -0.5,
                max: 1.5,
            },
        ];
        assert_eq!(filter_body_morph_indices(&morphs, "All"), vec![0, 1]);
        assert_eq!(filter_body_morph_indices(&morphs, "Torso"), vec![0]);
        assert_eq!(filter_body_morph_indices(&morphs, "Arms"), vec![1]);

        let tattoos = vec![
            crate::names::TattooEntry {
                zone: "Left Arm".into(),
                slot: "Forearm".into(),
                name: "Neon Serpent".into(),
                item_hash: 0xABCD_0001,
                cat_hash: 0x0010_0001,
                gender: "Shared".into(),
            },
            crate::names::TattooEntry {
                zone: "Back".into(),
                slot: "Upper Back".into(),
                name: "Solar Wings".into(),
                item_hash: 0xDEAD_0002,
                cat_hash: 0x0010_0002,
                gender: "Male".into(),
            },
        ];
        assert_eq!(filter_tattoo_indices(&tattoos, "All", ""), vec![0, 1]);
        assert_eq!(filter_tattoo_indices(&tattoos, "Back", ""), vec![1]);
        assert_eq!(filter_tattoo_indices(&tattoos, "All", "serpent"), vec![0]);
        assert_eq!(filter_tattoo_indices(&tattoos, "All", "0xdead0002"), vec![1]);
        assert_eq!(filter_tattoo_indices(&tattoos, "Left Arm", "wings"), Vec::<usize>::new());
    }

    #[test]
    fn wave5_mission_filter_chapters_and_search() {
        let missions = vec![
            crate::names::MissionCatalogEntry {
                chapter: "Chapter 1".into(),
                name: "Opening Run".into(),
                description: "Introductory highway getaway.".into(),
                script_hash: 0x1122_3344,
            },
            crate::names::MissionCatalogEntry {
                chapter: "Chapter 2".into(),
                name: "Harbor Heist".into(),
                description: "Dockside crane extraction.".into(),
                script_hash: 0x5566_7788,
            },
            crate::names::MissionCatalogEntry {
                chapter: "Chapter 2".into(),
                name: "Skyline Drop".into(),
                description: "Rooftop parachute escape.".into(),
                script_hash: 0xCAFE_BABE,
            },
        ];
        assert_eq!(filter_mission_indices(&missions, "All", ""), vec![0, 1, 2]);
        assert_eq!(filter_mission_indices(&missions, "Chapter 1", ""), vec![0]);
        assert_eq!(filter_mission_indices(&missions, "Chapter 2", ""), vec![1, 2]);
        assert_eq!(filter_mission_indices(&missions, "All", "harbor"), vec![1]);
        assert_eq!(filter_mission_indices(&missions, "Chapter 2", "parachute"), vec![2]);
        assert_eq!(filter_mission_indices(&missions, "All", "0xcafebabe"), vec![2]);
        assert!(filter_mission_indices(&missions, "Chapter 1", "harbor").is_empty());
    }

    #[test]
    fn qa_modal_blocks_menu_navigation_and_back_cancels_modal_only() {
        let _guard = crate::TEST_INPUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = MenyooState::new();
        s.is_open = true;
        s.current_op = 1;
        s.open_text_prompt(TextPromptKind::MissionSearch);
        s.nav_down(true);
        s.nav_up(true);
        s.nav_left_right(1, true);
        s.nav_select(true);
        assert_eq!(s.current_op, 1);
        assert!(s.text_prompt.is_some());
        assert!(s.is_open);
        // Pressing Back cancels only the modal, keeping the menu open!
        s.nav_back(true);
        assert!(s.text_prompt.is_none());
        assert!(s.is_open);
    }

    #[test]
    fn live_stats_filter_categories_and_search() {
        let stats = vec![
            trainer::LiveStatEntry {
                name: "SP_STRENGTH_LEVEL".into(),
                id: trainer::CStatId { base_hash: 0x1122_3344, perm_hash: 0, prefix_hash: 1 },
                stat_ptr: 0x20000,
                base_type: 1,
                category: trainer::LiveStatCategory::Fitness,
                int_val: 3,
                float_val: 75.0,
                bool_val: false,
                is_set: true,
            },
            trainer::LiveStatEntry {
                name: "RELATIONSHIP_STATUS_TIER".into(),
                id: trainer::CStatId { base_hash: 0xAABB_CCDD, perm_hash: 0, prefix_hash: 1 },
                stat_ptr: 0x20010,
                base_type: 1,
                category: trainer::LiveStatCategory::Relationship,
                int_val: 4,
                float_val: 0.0,
                bool_val: false,
                is_set: true,
            },
            trainer::LiveStatEntry {
                name: "CRIMINAL_PROFILE_SCORE".into(),
                id: trainer::CStatId { base_hash: 0xDEAD_BEEF, perm_hash: 0, prefix_hash: 1 },
                stat_ptr: 0x20020,
                base_type: 2,
                category: trainer::LiveStatCategory::Criminal,
                int_val: 80,
                float_val: 80.0,
                bool_val: false,
                is_set: true,
            },
        ];
        assert_eq!(filter_live_stats_entries(&stats, 0, "").len(), 3);
        assert_eq!(filter_live_stats_entries(&stats, 1, "")[0].0, 0);
        assert_eq!(filter_live_stats_entries(&stats, 2, "")[0].0, 1);
        assert_eq!(filter_live_stats_entries(&stats, 3, "")[0].0, 2);
        assert_eq!(filter_live_stats_entries(&stats, 0, "0xdeadbeef")[0].0, 2);
        assert_eq!(filter_live_stats_entries(&stats, 0, "strength")[0].0, 0);
    }

    #[test]
    fn ped_filter_categories_and_search() {
        let peds = vec![
            PedCatalogEntry {
                name: "Hero One [Player] [Loaded]".into(),
                display_name: "Hero One".into(),
                model_name: "player_one".into(),
                category: PedCatalogCategory::Player,
                has_display_name: true,
                is_loaded: true,
                is_law: false,
                hash64: 0x1111_2222_3333_4444,
            },
            PedCatalogEntry {
                name: "Shepherd [Animal]".into(),
                display_name: "Shepherd".into(),
                model_name: "animal_shepherd".into(),
                category: PedCatalogCategory::Animal,
                has_display_name: true,
                is_loaded: false,
                is_law: false,
                hash64: 0xAAAA_BBBB_CCCC_DDDD,
            },
            PedCatalogEntry {
                name: "Ped #003 [0xDEAD0001]".into(),
                display_name: "Ped #003 [0xDEAD0001]".into(),
                model_name: String::new(),
                category: PedCatalogCategory::Npc,
                has_display_name: false,
                is_loaded: false,
                is_law: false,
                hash64: 0xDEAD_0001_0000_0002,
            },
        ];

        assert_eq!(filter_ped_indices(&peds, 0, ""), vec![0, 1, 2]);
        assert_eq!(filter_ped_indices(&peds, 1, ""), vec![0, 1]);
        assert_eq!(filter_ped_indices(&peds, 2, ""), vec![0]);
        assert_eq!(filter_ped_indices(&peds, 3, ""), vec![2]);
        assert_eq!(filter_ped_indices(&peds, 4, ""), vec![1]);
        assert_eq!(filter_ped_indices(&peds, 0, "animal_shep"), vec![1]);
        assert_eq!(filter_ped_indices(&peds, 0, "0xdead0001"), vec![2]);
        assert_eq!(filter_ped_indices(&peds, 0, "HERO"), vec![0]);
    }

    #[test]
    fn startup_toast_disabled_keeps_overlay_completely_idle_on_launch() {
        let dir = std::env::temp_dir().join("menyoo_startup_toast_off_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp stuff dir");
        let mut cfg = MenyooConfig::default();
        cfg.startup_toast = false;
        cfg.save(&dir).expect("save cfg");
        let state = MenyooState::new_in_dir(dir.clone());
        assert!(!state.cfg.startup_toast);
        assert!(state.toasts.is_empty());
        assert!(!state.has_visible_hud());
        assert!(!BRIDGE.overlay_active.load(Ordering::Acquire));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stationary_mouse_never_steals_focus_and_ps_glyph_override_works() {
        let dir = std::env::temp_dir().join("menyoo_mouse_ps_glyph_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let mut s = MenyooState::new_in_dir(dir.clone());
        s.open_menu();
        s.current_sub = SubmenuId::MainMenu;
        s.current_op = 0;

        // First mouse move hovers row 2 cleanly and records cursor position.
        let menu_x = ((0.06 + s.cfg.menu_pos_x) * 1920.0).round() as i32 + 40;
        let row2_y = ((0.159 + s.cfg.menu_pos_y) * 1080.0).round() as i32 + 38 * 2 + 10;
        s.handle_mouse(menu_x, row2_y, false, false, 0);
        assert_eq!(s.current_op, 2);

        // User navigates with D-Pad/arrows; stationary cursor parked over row 2 MUST NOT override!
        s.nav_down(true);
        assert_eq!(s.current_op, 3);
        s.handle_mouse(menu_x, row2_y, false, false, 0);
        assert_eq!(s.current_op, 3);
        s.handle_mouse(menu_x + 1, row2_y, false, false, 0);
        assert_eq!(s.current_op, 3);

        // Real cursor movement (>= 2 px) DOES update hover cleanly!
        s.handle_mouse(menu_x + 4, row2_y, false, false, 0);
        assert_eq!(s.current_op, 2);

        // PlayStation glyph auto-detection + manual overrides
        BRIDGE.pad_kind.store(0, Ordering::Relaxed);
        s.cfg.controller_glyphs = 0;
        assert!(!s.use_playstation_glyphs());
        BRIDGE.pad_kind.store(1, Ordering::Relaxed);
        assert!(s.use_playstation_glyphs());
        s.cfg.controller_glyphs = 1; // Forced Xbox
        assert!(!s.use_playstation_glyphs());
        s.cfg.controller_glyphs = 2; // Forced PlayStation
        BRIDGE.pad_kind.store(0, Ordering::Relaxed);
        assert!(s.use_playstation_glyphs());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wave8_inventory_wardrobe_gender_and_ghost_preview_ui_filters() {
        // W8E: Inventory category & search filtering
        let inv = vec![
            crate::names::InventoryItemEntry {
                category: "Medical & Buffs".into(),
                name: "Adrenaline".into(),
                desc: "Boosts health and focus.".into(),
                item_hash: 0x1111_2222,
                default_qty: 5,
            },
            crate::names::InventoryItemEntry {
                category: "Tools & Heist Gear".into(),
                name: "Tracker Jammer".into(),
                desc: "Silences active vehicle trackers.".into(),
                item_hash: 0x3333_4444,
                default_qty: 1,
            },
            crate::names::InventoryItemEntry {
                category: "Food & Snacks".into(),
                name: "Energy Bar".into(),
                desc: "Quick stamina refill.".into(),
                item_hash: 0x5555_6666,
                default_qty: 10,
            },
        ];
        assert_eq!(filter_inventory_item_indices(&inv, "All", ""), vec![0, 1, 2]);
        assert_eq!(filter_inventory_item_indices(&inv, "Medical & Buffs", ""), vec![0]);
        assert_eq!(filter_inventory_item_indices(&inv, "All", "jammer"), vec![1]);
        assert_eq!(filter_inventory_item_indices(&inv, "All", "0x55556666"), vec![2]);

        // W8F: Gender filter (Auto Male/Female, Male, Female, Unisex, All) & Grooming quick filter
        assert_eq!(gender_filter_code(0, 0), "auto_m");
        assert_eq!(gender_filter_code(0, 1), "auto_f");
        assert_eq!(gender_filter_code(0, 0xFF), "all");
        assert_eq!(gender_filter_code(1, 1), "M");
        assert_eq!(gender_filter_code(2, 0), "F");
        assert_eq!(gender_filter_code(3, 0), "U");
        assert_eq!(gender_filter_code(4, 0), "all");

        let ward = vec![
            crate::names::WardrobeItemEntry {
                slot: "hair".into(),
                name: "Short Fade".into(),
                item_hash: 0x1001,
                cat_hash: 0x10,
                gender: "M".into(),
                grooming: true,
            },
            crate::names::WardrobeItemEntry {
                slot: "dress".into(),
                name: "Evening Dress".into(),
                item_hash: 0x1002,
                cat_hash: 0x20,
                gender: "F".into(),
                grooming: false,
            },
            crate::names::WardrobeItemEntry {
                slot: "shades".into(),
                name: "Aviator Shades".into(),
                item_hash: 0x1003,
                cat_hash: 0x30,
                gender: "U".into(),
                grooming: false,
            },
        ];
        // Auto Male -> M + U
        assert_eq!(filter_wardrobe_item_indices(&ward, "all", 0, false, 0, ""), vec![0, 2]);
        // Auto Female -> F + U
        assert_eq!(filter_wardrobe_item_indices(&ward, "all", 0, false, 1, ""), vec![1, 2]);
        // Strictly Male / Strictly Female / Strictly Unisex
        assert_eq!(filter_wardrobe_item_indices(&ward, "all", 1, false, 1, ""), vec![0]);
        assert_eq!(filter_wardrobe_item_indices(&ward, "all", 2, false, 0, ""), vec![1]);
        assert_eq!(filter_wardrobe_item_indices(&ward, "all", 3, false, 0, ""), vec![2]);
        // Grooming quick filter
        assert_eq!(filter_wardrobe_item_indices(&ward, "all", 4, true, 0xFF, ""), vec![0]);
        // New Schema v5 slot filters (shades & dress)
        assert_eq!(filter_wardrobe_item_indices(&ward, "shades", 4, false, 0xFF, ""), vec![2]);
        assert_eq!(filter_wardrobe_item_indices(&ward, "dress", 4, false, 0xFF, ""), vec![1]);

        // W8G: Ghost preview defaults strictly OFF and Wardrobe Stack Mode defaults strictly ON!
        let dir = std::env::temp_dir().join("menyoo_wave8_defaults_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let s = MenyooState::new_in_dir(dir.clone());
        assert!(!s.veh_ghost_preview);
        assert!(s.wardrobe_stack_mode);
        assert_eq!(s.wardrobe_gender_filter_idx, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn untried_features_are_parked_under_testing_by_area() {
        let mut s = MenyooState::new();
        let links = |s: &mut MenyooState, sub: SubmenuId| -> Vec<SubmenuId> {
            s.current_sub = sub;
            s.build_items()
                .iter()
                .filter_map(|it| match it.action {
                    Action::OpenSub(t) => Some(t),
                    _ => None,
                })
                .collect()
        };
        let labels = |s: &mut MenyooState, sub: SubmenuId| -> Vec<String> {
            s.current_sub = sub;
            s.build_items().into_iter().map(|it| it.label).collect()
        };
        let moved = [
            (SubmenuId::TestingPlayer, SubmenuId::PlayerOptions, SubmenuId::BodyProfiles),
            (SubmenuId::TestingPlayer, SubmenuId::PlayerOptions, SubmenuId::SurvivalCores),
            (SubmenuId::TestingPlayer, SubmenuId::PlayerOptions, SubmenuId::PlayerAnimations),
            (SubmenuId::TestingPlayer, SubmenuId::PlayerOptions, SubmenuId::PedSpawner),
            (SubmenuId::TestingPlayer, SubmenuId::WardrobeOutfits, SubmenuId::WardrobePartTransfer),
            (SubmenuId::TestingPlayer, SubmenuId::WardrobeOutfits, SubmenuId::TattooStudio),
            (SubmenuId::TestingVehicles, SubmenuId::VehicleOptions, SubmenuId::VehicleTechSystems),
            (SubmenuId::TestingVehicles, SubmenuId::VehicleOptions, SubmenuId::VehicleTuningIds),
            (SubmenuId::TestingVehicles, SubmenuId::VehicleOptions, SubmenuId::VehicleLscMods),
            (SubmenuId::TestingVehicles, SubmenuId::VehicleOptions, SubmenuId::VehicleExtras),
            (SubmenuId::TestingWeapons, SubmenuId::WeaponOptions, SubmenuId::GravityGun),
            (SubmenuId::TestingWeapons, SubmenuId::WeaponOptions, SubmenuId::VehicleLaunchGun),
            (SubmenuId::TestingWeapons, SubmenuId::WeaponOptions, SubmenuId::WeaponAttachments),
            (SubmenuId::TestingWorld, SubmenuId::MiscOptions, SubmenuId::MissionLauncher),
            (SubmenuId::TestingWorld, SubmenuId::Testing, SubmenuId::WaterSeaLevel),
        ];
        let areas = links(&mut s, SubmenuId::Testing);
        for (area, old_parent, feature) in moved {
            assert!(areas.contains(&area), "Testing should link {area:?}");
            assert!(links(&mut s, area).contains(&feature), "{area:?} should link {feature:?}");
            assert!(!links(&mut s, old_parent).contains(&feature), "{old_parent:?} should no longer link {feature:?}");
        }
        // Camera roll and dolly moved; FreeCam, First-Person and FOV stayed.
        let cam = labels(&mut s, SubmenuId::TestingCamera);
        let fp = labels(&mut s, SubmenuId::PlayerControls);
        for l in ["Camera Roll (Dutch Tilt)", "Play Smooth Dolly Path"] {
            assert!(cam.iter().any(|x| x == l) && !fp.iter().any(|x| x == l), "{l}");
        }
        for l in ["FreeCam", "Player No-Clip", "First-Person FOV", "Camera Vertical FOV"] {
            assert!(fp.iter().any(|x| x == l), "{l}");
        }
        // Fun Gun Mods is gone; its rows that existed nowhere else live in Testing > Weapons.
        let wep = labels(&mut s, SubmenuId::TestingWeapons);
        for l in ["Start World Fire At Crosshair (20s)", "Extinguish Self & Nearby Fire"] {
            assert!(wep.iter().any(|x| x == l), "{l}");
        }
        assert!(labels(&mut s, SubmenuId::WeaponOptions).iter().any(|x| x == "Fun Gun Mode (22 Guns)"));

        // Superpowers moved from Player to Fun & Chaos; Ground Slam, Slam Hotkey & Player Scale moved to Testing > Player; Sky-Launch stayed under Player.
        let po_lbls = labels(&mut s, SubmenuId::PlayerOptions);
        let fc_lbls = labels(&mut s, SubmenuId::FunChaos);
        let tp_lbls = labels(&mut s, SubmenuId::TestingPlayer);
        assert!(po_lbls.iter().any(|x| x == "Sky-Launch + Parachute (+180m)"));
        for l in ["Orbital Strike At Crosshair", "Breathe Fire (Hold F / RB)", "Ghost Rider Mode", "Player Forcefield Aura"] {
            assert!(fc_lbls.iter().any(|x| x == l) && !po_lbls.iter().any(|x| x == l), "{l}");
        }
        for l in ["Ground Slam", "Slam Hotkey (Space+E / LB+X)", "Player Scale (Tiny..Giant)"] {
            assert!(
                tp_lbls.iter().any(|x| x == l)
                    && !po_lbls.iter().any(|x| x == l)
                    && !fc_lbls.iter().any(|x| x == l),
                "{l}"
            );
        }
        assert!(!tp_lbls.iter().any(|x| x.contains("Hulk")));
    }

    #[test]
    fn wave9_saved_outfits_bookmarks_and_cinema_dolly_ui_actions() {
        let dir = std::env::temp_dir().join("menyoo_wave9_ui_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let mut s = MenyooState::new_in_dir(dir.clone());

        // W9A: SavedOutfits & SavedVehicles delete modes default safely OFF
        assert!(!s.saved_outfit_delete_mode);
        assert!(!s.saved_vehicle_delete_mode);
        assert!(!s.bookmark_delete_mode);

        // W9D: Save, load & delete custom teleport bookmark through UI state
        let bm = trainer::TeleportBookmark {
            name: "Roof Helipad".into(),
            x: 120.5,
            y: -440.25,
            z: 88.0,
            heading_deg: 270.0,
        };
        s.teleport_bookmarks =
            trainer::add_teleport_bookmark(&dir, bm.clone()).expect("add bookmark");
        assert_eq!(s.teleport_bookmarks.len(), 1);
        s.enter_sub(SubmenuId::TeleportBookmarks);
        let items = s.build_items();
        assert!(items.iter().any(|it| it.label.contains("Roof Helipad")));
        s.execute(Action::ToggleBookmarkDeleteMode, 1);
        assert!(s.bookmark_delete_mode);
        let del_items = s.build_items();
        assert!(del_items.iter().any(|it| it.label == "[DELETE] Roof Helipad"));
        s.execute(Action::DeleteTeleportBookmark(0), 1);
        assert!(s.teleport_bookmarks.is_empty());
        assert!(!s.bookmark_delete_mode);

        // W9E: Cinema Camera Roll clamp (-45..+45), widened FOV (20..115), Dolly duration (1.0..15.0)
        s.execute(Action::AdjustCamRollDeg, 1);
        assert!((s.cam_roll_deg - 5.0).abs() < 1e-3);
        for _ in 0..20 {
            s.execute(Action::AdjustCamRollDeg, 1);
        }
        assert!((s.cam_roll_deg - 45.0).abs() < 1e-3);
        s.execute(Action::ResetCamRollDeg, 1);
        assert!((s.cam_roll_deg - 0.0).abs() < 1e-3);

        s.cam_fov_deg = 25.0;
        s.execute(Action::AdjustCameraFov, -1);
        assert!((s.cam_fov_deg - 20.0).abs() < 1e-3);
        s.execute(Action::AdjustCameraFov, -1);
        assert!((s.cam_fov_deg - 20.0).abs() < 1e-3);

        s.execute(Action::AdjustDollySegSecs, 1);
        assert!((s.dolly_seg_secs - 3.5).abs() < 1e-3);
        assert!(s.dolly_looped);
        s.execute(Action::ToggleDollyLoop, 1);
        assert!(!s.dolly_looped);
        s.execute(Action::ToggleDollyLoop, 1);
        assert!(s.dolly_looped);

        // Wave 9 Phase 2: TimeScale (0.10..=2.00), RapidFire mult (1.5..=10.0), FunGun count & HairColor slot
        assert_eq!(FUN_GUN_MODES.len(), 22);
        assert!(WARDROBE_SLOT_DEFS.iter().any(|&(_, key)| key == "haircolor"));
        // Every clothing slot belongs to a Wardrobe category.
        for &(_, key) in WARDROBE_SLOT_DEFS.iter().skip(1) {
            assert!(
                WARDROBE_CATEGORIES.iter().any(|c| c.slots.contains(&key)),
                "slot {key} has no Wardrobe category"
            );
        }
        s.execute(Action::ApplyWorldTimeScalePreset(25), 1);
        assert!((s.world_time_scale - 0.25).abs() < 1e-3);
        s.execute(Action::ApplyWorldTimeScalePreset(250), 1);
        assert!((s.world_time_scale - 2.00).abs() < 1e-3);
        s.execute(Action::AdjustWorldTimeScale, -1);
        assert!((s.world_time_scale - 1.90).abs() < 1e-3);
        s.execute(Action::ApplyWorldTimeScalePreset(100), 1);
        assert!((s.world_time_scale - 1.00).abs() < 1e-3);

        s.execute(Action::ToggleEngineRapidFire, 1);
        assert!(s.wep_engine_rapid_fire);
        s.execute(Action::AdjustEngineRapidFireMult, 1);
        assert!((s.wep_engine_rapid_fire_mult - 4.5).abs() < 1e-3);
        s.execute(Action::ToggleEngineRapidFire, 1);
        assert!(!s.wep_engine_rapid_fire);

        s.enter_sub(SubmenuId::VehicleLscMods);
        assert!(s.build_items().iter().any(|it| it.label.contains("Max Out Vehicle")));
        s.enter_sub(SubmenuId::WeaponOptions);
        assert!(s.build_items().iter().any(|it| it.label.contains("Engine Rapid Fire")));

        // Wave 10: Spooner Maps (Maps/*.json), Scripts, TRUE Rainbomizer & Language UI actions
        s.enter_sub(SubmenuId::SpoonerMaps);
        assert!(s.build_items().iter().any(|it| it.label.contains("Save Current Stunt Map")));
        let sample_map = trainer::SavedSpoonerScene {
            name: "SkyRamp".into(),
            entities: vec![trainer::SavedSpoonerEntity {
                kind: 0,
                hash64: 0x1122_3344_5566_7788,
                pos: [10.0, 20.0, 30.0],
                right: [1.0, 0.0, 0.0],
                forward: [0.0, 1.0, 0.0],
                up: [0.0, 0.0, 1.0],
                frozen: true,
                invincible: true,
                attach_target: 2,
                attach_bone: 7,
                attach_offset: [0.0, 2.5, -0.1],
                attach_rot: [-14.0, 0.0, 0.0],
                alpha: 255,
                scale: 1.0,
                collision: true,
            }],
        };
        trainer::save_spooner_map(&dir, &sample_map).expect("save map");
        s.spooner_maps = trainer::list_spooner_maps(&dir);
        assert_eq!(s.spooner_maps, vec!["SkyRamp"]);
        s.execute(Action::ToggleSpoonerMapDeleteMode, 1);
        assert!(s.spooner_map_delete_mode);
        s.execute(Action::DeleteSpoonerMap(0), 1);
        assert!(s.spooner_maps.is_empty());
        assert!(!s.spooner_map_delete_mode);

        s.enter_sub(SubmenuId::Rainbomizer);
        assert!(s.build_items().iter().any(|it| it.label.contains("Ambient Traffic Vehicle Rainbomizer")));
        assert!(s.build_items().iter().any(|it| it.label.contains("In-Place World Swap")));
        assert!(s.build_items().iter().any(|it| it.label.contains("Randomize Current Street Now")));
        s.execute(Action::ToggleRainboTraffic, 1);
        assert!(s.rainbo_traffic_on);
        s.execute(Action::ToggleRainboPeds, 1);
        assert!(s.rainbo_peds_on);
        s.execute(Action::ToggleRainboInPlace, 1);
        assert!(s.rainbo_in_place_on);
        s.execute(Action::StopAllRainbomizer, 1);
        assert!(!s.rainbo_traffic_on && !s.rainbo_peds_on && !s.rainbo_in_place_on);

        // Keep Weapons on Model Change toggle persists & syncs with hook!
        s.enter_sub(SubmenuId::PlayerModelChanger);
        assert!(s.build_items().iter().any(|it| it.label.contains("Keep Weapons on Model Change")));
        assert!(s.cfg.keep_weapons_on_model_change);
        s.execute(Action::ToggleKeepWeaponsOnSwap, 1);
        assert!(!s.cfg.keep_weapons_on_model_change);
        assert!(!hook::keep_weapons_on_swap());
        s.execute(Action::ToggleKeepWeaponsOnSwap, 1);
        assert!(s.cfg.keep_weapons_on_model_change);
        assert!(hook::keep_weapons_on_swap());

        // Experimental IPv6 / UDP P2P Co-Op submenu & actions
        s.enter_sub(SubmenuId::CoopOnline);
        assert!(s.build_items().iter().any(|it| it.label.contains("Host in Your Game")));
        assert!(s.build_items().iter().any(|it| it.label.contains("Loopback Test Peer")));
        let labels: Vec<String> = s.build_items().iter().map(|it| it.label.clone()).collect();
        for want in ["Join Server...", "Start Server On This PC", "Your Name: "] {
            assert!(labels.iter().any(|l| l.starts_with(want)), "missing {want}: {labels:?}");
        }
        assert!(!labels.iter().any(|l| l.starts_with("Rejoin")), "no saved server yet");
        s.cfg.coop_last_server = "203.0.113.5:7788".into();
        assert!(s.build_items().iter().any(|it| it.label == "Rejoin 203.0.113.5:7788"));
        s.cfg.coop_last_server.clear();
        s.execute(Action::CoopToggleNametags, 1);
        assert!(!crate::coop::status().show_nametags);
        s.execute(Action::CoopToggleNametags, 1);
        assert!(crate::coop::status().show_nametags);
        // Player Map Blips: on by default, toggled and kept in the config.
        let was_blips = s.cfg.coop_player_blips;
        s.execute(Action::CoopTogglePlayerBlips, 1);
        assert_eq!((s.cfg.coop_player_blips, crate::coop::player_blips()), (!was_blips, !was_blips));
        assert_eq!(crate::coop::status().player_blips, !was_blips);
        s.execute(Action::CoopTogglePlayerBlips, 1);
        assert_eq!((s.cfg.coop_player_blips, crate::coop::player_blips()), (was_blips, was_blips));
        // Sync Car Radio: on by default in Testing > Online (P2P Co-Op), toggles and persists.
        let was_radio = s.cfg.coop_sync_radio;
        assert!(MenyooState::toggle_default_on(Action::CoopToggleSyncRadio));
        assert!(s.build_items().iter().any(|it| it.label == "Sync Car Radio"));
        s.execute(Action::CoopToggleSyncRadio, 1);
        assert_eq!((s.cfg.coop_sync_radio, crate::coop::sync_radio()), (!was_radio, !was_radio));
        assert_eq!(crate::coop::status().sync_radio, !was_radio);
        s.execute(Action::CoopToggleSyncRadio, 1);
        assert_eq!((s.cfg.coop_sync_radio, crate::coop::sync_radio()), (was_radio, was_radio));
        // Server Info HUD: on by default in Testing > Online (P2P Co-Op), toggles cleanly.
        assert!(s.coop_server_hud);
        assert!(MenyooState::toggle_default_on(Action::CoopToggleServerHud));
        assert!(s.build_items().iter().any(|it| it.label == "Server Info HUD"));
        s.execute(Action::CoopToggleServerHud, 1);
        assert!(!s.coop_server_hud);
        s.execute(Action::CoopToggleServerHud, 1);
        assert!(s.coop_server_hud);
        // Share Traffic: on by default, toggled and kept in the config, with its status line.
        let labels: Vec<String> = s.build_items().iter().map(|it| it.label.clone()).collect();
        assert!(labels.iter().any(|l| l == "Share Traffic") && labels.iter().any(|l| l == "Traffic"), "{labels:?}");
        assert!(labels.iter().any(|l| l == "Traffic Debug Overlay"), "{labels:?}");
        assert!(labels.iter().any(|l| l == "Traffic Missing Markers"), "{labels:?}");
        assert!(!s.coop_traffic_debug && !s.cfg.coop_traffic_debug);
        s.execute(Action::CoopToggleTrafficDebug, 1);
        assert!(s.coop_traffic_debug && s.cfg.coop_traffic_debug);
        assert!(s.has_visible_hud());
        s.execute(Action::CoopToggleTrafficDebug, 1);
        assert!(!s.coop_traffic_debug && !s.cfg.coop_traffic_debug);
        assert!(!s.coop_traffic_debug_markers && !s.cfg.coop_traffic_debug_markers);
        s.execute(Action::CoopToggleTrafficDebugMarkers, 1);
        assert!(s.coop_traffic_debug_markers && s.cfg.coop_traffic_debug_markers);
        s.execute(Action::CoopToggleTrafficDebugMarkers, 1);
        assert!(!s.coop_traffic_debug_markers && !s.cfg.coop_traffic_debug_markers);
        let was = s.cfg.coop_share_traffic;
        s.execute(Action::CoopToggleShareTraffic, 1);
        assert_eq!((s.cfg.coop_share_traffic, crate::coop::share_traffic()), (!was, !was));
        s.execute(Action::CoopToggleShareTraffic, 1);
        assert_eq!((s.cfg.coop_share_traffic, crate::coop::share_traffic()), (was, was));

        s.enter_sub(SubmenuId::Scripts);
        assert!(s.build_items().iter().any(|it| it.label.contains("Reload Scripts Folder")));

        // Wave 10 Community Part 2: Gym 1..=5, Carry Bags, Reveal Map FOW, ClipSet & Melee/Voice UI!
        s.enter_sub(SubmenuId::BodyProfiles);
        assert!(s.build_items().iter().any(|it| it.label.contains("Gym Fat / Weight Level")));
        assert!(s.build_items().iter().any(|it| it.label.contains("Max All Gym Stats (Lv. 5)")));
        s.execute(Action::MaxAllGymStats, 1);
        assert_eq!((s.gym_fat_level, s.strength_level, s.cardio_level, s.focus_level), (3, 5, 5, 5));
        s.execute(Action::AdjustGymFatLevel, 1);
        assert_eq!(s.gym_fat_level, 4);
        s.execute(Action::AdjustGymFatLevel, 1);
        assert_eq!(s.gym_fat_level, 5);
        s.execute(Action::AdjustGymFatLevel, 1);
        assert_eq!(s.gym_fat_level, 5); // clamps cleanly at 5!

        s.enter_sub(SubmenuId::WardrobeOutfits);
        assert!(s.build_items().iter().any(|it| it.label.contains("Equip Functional Backpack")));
        assert!(s.build_items().iter().any(|it| it.label.contains("Remove / Unequip Carry Bag")));

        s.enter_sub(SubmenuId::TeleportOptions);
        assert!(s.build_items().iter().any(|it| it.label.contains("Reveal Entire Map")));
        assert!(!s.cfg.reveal_full_map);
        s.execute(Action::ToggleRevealFullMap, 1);
        assert!(s.cfg.reveal_full_map);
        s.execute(Action::ResetMapFogOfWar, 1);
        assert!(!s.cfg.reveal_full_map);

        s.enter_sub(SubmenuId::PlayerModelChanger);
        assert!(s.build_items().iter().any(|it| it.label.contains("Attack / Bite Nearest Target")));
        assert!(s.build_items().iter().any(|it| it.label.contains("Movement Animation Style")));
        s.execute(Action::CycleMovementClipSet, 1);
        assert_eq!(s.movement_clipset_style, 1);
        s.execute(Action::CycleVocalizeStyle, 1);
        assert_eq!(s.vocalize_style_idx, 1);
        s.execute(Action::AdjustVocalizePainType, 1);
        assert_eq!(s.vocalize_pain_type, 1);

        // v3.1.0 Part 1: Animal Jump + FreeCam Mouse-Look UI & Hook sync!
        s.enter_sub(SubmenuId::PlayAsAnimals);
        assert!(s.build_items().iter().any(|it| it.label.contains("Animal Jump")));
        assert!(s.build_items().iter().any(|it| it.label == "Jump Now"));
        assert!(s.cfg.animal_jump);
        s.execute(Action::ToggleAnimalJump, 1);
        assert!(!s.cfg.animal_jump);
        assert!(!hook::animal_jump_enabled());
        s.execute(Action::ToggleAnimalJump, 1);
        assert!(s.cfg.animal_jump);
        assert!(hook::animal_jump_enabled());

        s.enter_sub(SubmenuId::PlayerControls);
        assert!(s.build_items().iter().any(|it| it.label == "FreeCam"));
        assert!(s.build_items().iter().any(|it| it.label == "Player No-Clip"));
        assert!(s.build_items().iter().any(|it| it.label == "Fly Speed"));
        assert!(s.build_items().iter().any(|it| it.label == "Unlock Photo Mode Camera"));
        assert!(s.build_items().iter().any(|it| it.label == "FreeCam Keys"));
        assert!(!s.cfg.photo_mode_unrestricted);
        assert_eq!(hook::active_loop_mask_ex() & hook::LOOP_EX_PHOTO_MODE_UNRESTRICTED, 0);
        s.execute(Action::TogglePhotoModeUnrestricted, 1);
        assert!(s.cfg.photo_mode_unrestricted);
        assert_ne!(hook::active_loop_mask_ex() & hook::LOOP_EX_PHOTO_MODE_UNRESTRICTED, 0);
        s.execute(Action::TogglePhotoModeUnrestricted, 1);
        assert!(!s.cfg.photo_mode_unrestricted);
        assert_eq!(hook::active_loop_mask_ex() & hook::LOOP_EX_PHOTO_MODE_UNRESTRICTED, 0);
        assert!(s.cfg.freecam_mouse_look);
        assert!((s.cfg.freecam_mouse_sens - 1.0).abs() < 1e-5);
        s.execute(Action::AdjustFreeCamMouseSens, 1);
        assert!((s.cfg.freecam_mouse_sens - 1.1).abs() < 1e-5);
        assert!((hook::freecam_mouse_sens() - 1.1).abs() < 1e-5);
        s.execute(Action::ToggleFreeCamMouseLook, 1);
        assert!(!s.cfg.freecam_mouse_look);
        assert!(!hook::freecam_mouse_look_enabled());
        s.execute(Action::ToggleFreeCamMouseLook, 1);
        assert!(s.cfg.freecam_mouse_look);
        assert!(hook::freecam_mouse_look_enabled());

        // Grapple FreeCam + Player No-Clip + Rebind slot 8 verification
        s.enter_sub(SubmenuId::PlayerOptions);
        let po_items = s.build_items();
        assert!(po_items.iter().any(|it| it.label == "FreeCam"));
        assert!(po_items.iter().any(|it| it.label == "Player No-Clip"));
        assert!(!po_items.iter().any(|it| it.label.contains("Grapple / Web Pull")));

        // Turning Player No-Clip ON auto-enables FreeCam & sets both loop bits.
        assert!(!s.freecam_enabled && !s.player_noclip);
        s.execute(Action::TogglePlayerNoclip, 1);
        assert!(s.freecam_enabled && s.player_noclip);
        assert_ne!(hook::active_loop_mask_ex() & hook::LOOP_EX_GRAPPLE_PULL, 0);
        assert_ne!(hook::active_loop_mask_ex() & hook::LOOP_EX_PLAYER_NOCLIP, 0);
        assert_eq!(hook::active_loop_mask() & hook::LOOP_FREECAM_NOCLIP, 0);

        // Turning FreeCam OFF clears both loop bits cleanly.
        s.execute(Action::ToggleFreeCam, 1);
        assert!(!s.freecam_enabled);
        assert_eq!(hook::active_loop_mask_ex() & hook::LOOP_EX_GRAPPLE_PULL, 0);
        assert_eq!(hook::active_loop_mask_ex() & hook::LOOP_EX_PLAYER_NOCLIP, 0);

        // Rebinding Fly / Grapple key (slot 8) updates config and BRIDGE.
        assert_eq!(s.cfg.freecam_grapple_vk, 0x47);
        s.pending_rebind = Some(8);
        s.finish_rebind(0x56); // V
        assert_eq!(s.cfg.freecam_grapple_vk, 0x56);
        assert_eq!(BRIDGE.fc_grapple_vk.load(Ordering::Relaxed), 0x56);
        s.execute(Action::ResetFreeCamBinds, 0);
        assert_eq!(s.cfg.freecam_grapple_vk, 0x47);
        assert_eq!(BRIDGE.fc_grapple_vk.load(Ordering::Relaxed), 0x47);

        // Favorites (Triangle/Y/F) & Reset-to-Default (Square/X/R) verification
        // 1. MainMenu has Favorites at index 0 directly above Player!
        s.current_sub = SubmenuId::MainMenu;
        s.current_op = 0;
        let main_items = s.build_items();
        assert_eq!(main_items[0].label, "Favorites");
        assert_eq!(main_items[1].label, "Player");

        // 2. Star Invincibility (God Mode) and Fly Speed in PlayerOptions
        s.enter_sub(SubmenuId::PlayerOptions);
        let po = s.build_items();
        let god_idx = po.iter().position(|it| it.label.contains("Invincibility")).unwrap();
        s.current_op = god_idx;
        assert!(s.item_is_favoritable(SubmenuId::PlayerOptions, &po[god_idx]));
        assert!(!s.is_item_favorited(SubmenuId::PlayerOptions, &po[god_idx]));
        s.nav_favorite(true);
        assert!(s.is_item_favorited(SubmenuId::PlayerOptions, &po[god_idx]));
        let spd_idx = po.iter().position(|it| it.label == "Fly Speed").unwrap();
        s.current_op = spd_idx;
        s.nav_favorite(false);
        assert_eq!(s.favorites.len(), 2);

        // 3. Favorites JSON persists & reloads cleanly, and MainMenu shows count
        let reloaded = load_favorites(&s.stuff_dir);
        assert_eq!(reloaded.len(), 2);
        s.current_sub = SubmenuId::MainMenu;
        assert_eq!(s.build_items()[0].label, "Favorites (2)");

        // 4. Inside Favorites, items resolve live and respond to Select, Left/Right, and Reset Default!
        s.enter_sub(SubmenuId::Favorites);
        let fav_items = s.build_items();
        assert_eq!(fav_items.len(), 2);
        assert_eq!(fav_items[0].label, "Player Invincibility (God Mode)");
        assert_eq!(fav_items[1].label, "Fly Speed");

        // Player & Vehicle God Mode remain clearly distinguishable when both are favorited.
        let vo = s.build_items_for(SubmenuId::VehicleOptions);
        let vgod = vo
            .iter()
            .find(|it| matches!(it.action, Action::ToggleVehInvincible))
            .unwrap();
        assert_eq!(vgod.label, "Vehicle Invincibility (God Mode)");
        assert_ne!(fav_items[0].label, vgod.label);

        // Toggle God Mode ON from inside Favorites -> marked modified -> Square/R resets back to OFF!
        s.current_op = 0;
        assert!(!s.item_is_modified(&s.build_items()[0]));
        s.nav_select(true);
        assert!(s.player_invincible);
        assert!(s.item_is_modified(&s.build_items()[0]));
        s.nav_reset_default(true);
        assert!(!s.player_invincible);
        assert!(!s.item_is_modified(&s.build_items()[0]));

        // Adjust Fly Speed inside Favorites -> marked modified -> Square/R resets back to 1.0x!
        s.current_op = 1;
        s.nav_left_right(4, true);
        assert!((s.noclip_speed - 2.0).abs() < 1e-4);
        assert!(s.item_is_modified(&s.build_items()[1]));
        s.nav_reset_default(true);
        assert!((s.noclip_speed - 1.0).abs() < 1e-4);
        assert!(!s.item_is_modified(&s.build_items()[1]));

        // 5. Pressing Triangle/F inside Favorites removes the hovered favorite & updates disk
        s.current_op = 0;
        s.nav_favorite(true);
        assert_eq!(s.favorites.len(), 1);
        assert_eq!(s.build_items()[0].label, "Fly Speed");
        s.nav_favorite(true);
        assert!(s.favorites.is_empty());
        assert_eq!(s.build_items()[0].label, "No Favorites Yet");
        assert!(load_favorites(&s.stuff_dir).is_empty());
        // v3.1.0 Part 2: Wear Character Appearance Mode UI & Variant cycling
        s.enter_sub(SubmenuId::PlayerModelChanger);
        assert!(s.build_items().iter().any(|it| it.label.contains("Wear Appearance Mode")));
        assert!(!s.wear_appearance_mode);
        s.execute(Action::ToggleWearAppearanceMode, 1);
        assert!(s.wear_appearance_mode);
        assert!(s.build_items().iter().any(|it| it.label == "Appearance Outfit Variant"));
        s.execute(Action::AdjustAppearanceVariant, 1);
        assert_eq!(s.appearance_variant_idx, 1);
        s.execute(Action::AdjustAppearanceVariant, -1);
        assert_eq!(s.appearance_variant_idx, 0);
        s.execute(Action::RevertCharacterAppearance, 1);
        s.execute(Action::ToggleWearAppearanceMode, 1);
        assert!(!s.wear_appearance_mode);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn red_hulk_and_punch_toggle_sets_and_clears_loop_flags_cleanly() {
        let dir = std::env::temp_dir().join(format!("menyoo_red_hulk_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = MenyooState::new();
        s.stuff_dir = dir.clone();
        s.cfg.super_run_mult = 3.25;
        s.cfg.super_jump_mult = 2.75;

        // Visible under Fun & Chaos, with red label text on Red Hulk.
        s.enter_sub(SubmenuId::FunChaos);
        let items = s.build_items();
        let red_hulk_item = items.iter().find(|it| it.label == "Red Hulk").expect("Red Hulk item");
        let rh_col = red_hulk_item.label_colour.expect("Red Hulk should have red label colour");
        assert!(rh_col.r >= 200 && rh_col.g <= 80 && rh_col.b <= 80);
        assert!(items.iter().any(|it| it.label == "Punch (Heavy Knockback)"));

        // Toggle Red Hulk ON -> sets LOOP_EX_RED_HULK, updates skin label, leaves user multipliers untouched.
        s.execute(Action::ToggleRedHulk, 1);
        assert!(s.red_hulk_mode);
        assert_ne!(hook::active_loop_mask_ex() & hook::LOOP_EX_RED_HULK, 0);
        assert!(s.active_skin_label.contains("#4C60"));
        assert!((s.cfg.super_run_mult - 3.25).abs() < 1e-6);
        assert!((s.cfg.super_jump_mult - 2.75).abs() < 1e-6);

        // Toggle Red Hulk OFF -> clears LOOP_EX_RED_HULK and restores original skin label.
        s.execute(Action::ToggleRedHulk, 1);
        assert!(!s.red_hulk_mode);
        assert_eq!(hook::active_loop_mask_ex() & hook::LOOP_EX_RED_HULK, 0);
        assert_eq!(s.active_skin_label, "Original Story Character");

        // Standalone Punch toggle sets & clears LOOP_EX_SUPER_PUNCH cleanly.
        s.execute(Action::ToggleSuperPunch, 1);
        assert!(s.super_punch_mode);
        assert_ne!(hook::active_loop_mask_ex() & hook::LOOP_EX_SUPER_PUNCH, 0);
        s.execute(Action::ToggleSuperPunch, 1);
        assert!(!s.super_punch_mode);
        assert_eq!(hook::active_loop_mask_ex() & hook::LOOP_EX_SUPER_PUNCH, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cloudflare_tunnel_menu_toggle_and_long_url_paste_work() {
        let dir = std::env::temp_dir().join("menyoo_cf_tunnel_menu_test");
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = MenyooState::new();
        s.stuff_dir = dir.clone();
        assert!(s.cfg.coop_use_tunnel, "Cloudflare Tunnel should default ON for IP privacy");

        s.enter_sub(SubmenuId::CoopOnline);
        let items = s.build_items();
        assert!(items.iter().any(|it| it.label == "Cloudflare Tunnel (Hide IP)"));
        assert!(items.iter().any(|it| it.label == "Host in Your Game (Cloudflare Tunnel)"));

        s.execute(Action::CoopToggleTunnel, 1);
        assert!(!s.cfg.coop_use_tunnel);
        let items_off = s.build_items();
        assert!(items_off.iter().any(|it| it.label.starts_with("Host in Your Game (port ")));

        // Text prompt supports >64-char trycloudflare URLs + Ctrl+Backspace clear + Ctrl+V paste.
        s.open_text_prompt(TextPromptKind::CoopJoinServer);
        s.handle_text_clear();
        assert_eq!(s.text_prompt.as_ref().unwrap().buffer, "");
        let long_url = "  https://extra-long-random-four-words-tunnel-name-example-12345.trycloudflare.com\r\nignored-second-line";
        s.handle_text_paste(long_url);
        assert_eq!(
            s.text_prompt.as_ref().unwrap().buffer,
            "https://extra-long-random-four-words-tunnel-name-example-12345.trycloudflare.com"
        );
        s.handle_text_input(None, false, false, true);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
