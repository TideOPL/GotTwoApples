// SPDX-License-Identifier: GPL-3.0-or-later
//! GotTwoApples themes, typography presets, RGBA colors, and `GotTwoApples/GotTwoApples.ini`
//! persistence (matching MAFINS's original MenyooSP `Settings.cpp` & `MenuConfig.cpp`).
//!
//! Includes all 12 official MAFINS themes plus 4 GTA / DirectX 12 revamp themes.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

/// GTA V / GotTwoApples font identifiers (`GTAfont` in `MenyooSP/Scripting/enums.h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MenuFont {
    /// GTA Font 0 (`ChaletLondon` / "Normalish")
    Arial = 0,
    /// GTA Font 1 (`HouseScript` / "Italic")
    Italic = 1,
    /// GTA Font 2 (`Monospace` / "Caps")
    Caps = 2,
    /// GTA Font 4 (`ChaletComprimeCologne` / "Impactish")
    Impact = 4,
    /// GTA Font 7 (`Pricedown` — classic GTA heavy display font)
    Pricedown = 7,
}

impl MenuFont {
    pub const ALL: [MenuFont; 5] = [
        MenuFont::Arial,
        MenuFont::Impact,
        MenuFont::Italic,
        MenuFont::Pricedown,
        MenuFont::Caps,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Arial => "Normalish (Chalet)",
            Self::Impact => "Impactish (Comprime)",
            Self::Italic => "Italic (HouseScript)",
            Self::Pricedown => "Pricedown (GTA)",
            Self::Caps => "Caps (Display)",
        }
    }

    pub fn from_id(id: u8) -> Self {
        match id {
            0 => Self::Arial,
            1 => Self::Italic,
            2 => Self::Caps,
            7 => Self::Pricedown,
            _ => Self::Impact,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MenyooTheme {
    pub name: &'static str,
    pub gradients: bool,
    pub rainbow: bool,
    pub thin_line_over_footer: bool,
    pub titlebox: Rgba,
    pub bg: Rgba,
    pub titletext: Rgba,
    pub optiontext: Rgba,
    pub selectedtext: Rgba,
    pub optionbreaks: Rgba,
    pub optioncount: Rgba,
    pub selectionhi: Rgba,
    pub accent: Rgba,
    pub font_title: MenuFont,
    pub font_options: MenuFont,
    pub font_selection: MenuFont,
    pub font_breaks: MenuFont,
}

/// Full catalog: 1:1 Classic GotTwoApples Cyan default + GTA Neon themes + all 12 exact `Settings.cpp` MAFINS themes!
pub const THEMES: &[MenyooTheme] = &[
    // 0: Exact MAFINS Menu.cpp lines 150-158 1:1 original GotTwoApples default!
    MenyooTheme {
        name: "GotTwoApples Classic Cyan",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: true,
        titlebox: Rgba::new(0, 255, 255, 247),
        bg: Rgba::new(10, 10, 10, 200),
        titletext: Rgba::new(255, 255, 255, 255),
        optiontext: Rgba::new(255, 255, 255, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(255, 255, 255, 240),
        optioncount: Rgba::new(255, 255, 255, 255),
        selectionhi: Rgba::new(255, 255, 255, 211),
        accent: Rgba::new(93, 182, 229, 255),
        font_title: MenuFont::Pricedown,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    // 1: GTA Neon Revamp (Cyan + Neon magenta accent)
    MenyooTheme {
        name: "GTA Neon Revamp",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: true,
        titlebox: Rgba::new(0, 224, 245, 245),
        bg: Rgba::new(10, 10, 14, 212),
        titletext: Rgba::new(255, 255, 255, 255),
        optiontext: Rgba::new(255, 255, 255, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(255, 130, 210, 245),
        optioncount: Rgba::new(255, 255, 255, 255),
        selectionhi: Rgba::new(255, 255, 255, 222),
        accent: Rgba::new(255, 68, 168, 255),
        font_title: MenuFont::Pricedown,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    // 2: Coastal City Sunset
    MenyooTheme {
        name: "Coastal City Sunset",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: true,
        titlebox: Rgba::new(235, 48, 140, 245),
        bg: Rgba::new(14, 8, 20, 212),
        titletext: Rgba::new(255, 255, 255, 255),
        optiontext: Rgba::new(255, 245, 252, 255),
        selectedtext: Rgba::new(12, 6, 18, 255),
        optionbreaks: Rgba::new(255, 198, 92, 245),
        optioncount: Rgba::new(255, 255, 255, 255),
        selectionhi: Rgba::new(255, 232, 244, 224),
        accent: Rgba::new(255, 178, 72, 255),
        font_title: MenuFont::Pricedown,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    // 3: Midnight Neon
    MenyooTheme {
        name: "Midnight Neon",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: true,
        titlebox: Rgba::new(42, 18, 96, 250),
        bg: Rgba::new(8, 10, 18, 218),
        titletext: Rgba::new(92, 242, 255, 255),
        optiontext: Rgba::new(238, 246, 255, 255),
        selectedtext: Rgba::new(10, 12, 22, 255),
        optionbreaks: Rgba::new(255, 96, 188, 245),
        optioncount: Rgba::new(92, 242, 255, 255),
        selectionhi: Rgba::new(88, 236, 255, 220),
        accent: Rgba::new(255, 86, 180, 255),
        font_title: MenuFont::Pricedown,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    // --- Official MAFINS MenyooSP Settings.cpp lines 442-455 themes ---
    MenyooTheme {
        name: "Black & Green",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(0, 0, 0, 255),
        bg: Rgba::new(0, 0, 0, 130),
        titletext: Rgba::new(0, 255, 100, 255),
        optiontext: Rgba::new(0, 255, 100, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(0, 255, 100, 255),
        optioncount: Rgba::new(0, 255, 100, 255),
        selectionhi: Rgba::new(0, 255, 100, 210),
        accent: Rgba::new(0, 255, 100, 255),
        font_title: MenuFont::Italic,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "Black & Teal",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(0, 0, 0, 255),
        bg: Rgba::new(0, 0, 0, 165),
        titletext: Rgba::new(0, 255, 255, 255),
        optiontext: Rgba::new(0, 255, 255, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(0, 255, 255, 255),
        optioncount: Rgba::new(0, 255, 255, 255),
        selectionhi: Rgba::new(0, 255, 255, 185),
        accent: Rgba::new(0, 255, 255, 255),
        font_title: MenuFont::Italic,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "Black & Red",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(0, 0, 0, 255),
        bg: Rgba::new(0, 0, 0, 180),
        titletext: Rgba::new(255, 32, 32, 255),
        optiontext: Rgba::new(255, 64, 64, 255),
        selectedtext: Rgba::new(255, 255, 255, 255),
        optionbreaks: Rgba::new(255, 48, 48, 255),
        optioncount: Rgba::new(255, 48, 48, 255),
        selectionhi: Rgba::new(220, 20, 20, 165),
        accent: Rgba::new(255, 50, 50, 255),
        font_title: MenuFont::Italic,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "Black & White",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(0, 0, 0, 255),
        bg: Rgba::new(0, 0, 0, 140),
        titletext: Rgba::new(255, 255, 255, 255),
        optiontext: Rgba::new(255, 255, 255, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(255, 255, 255, 255),
        optioncount: Rgba::new(255, 255, 255, 255),
        selectionhi: Rgba::new(255, 255, 255, 190),
        accent: Rgba::new(220, 220, 220, 255),
        font_title: MenuFont::Italic,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "Black & Yellow",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(0, 0, 0, 255),
        bg: Rgba::new(0, 0, 0, 140),
        titletext: Rgba::new(255, 255, 100, 255),
        optiontext: Rgba::new(255, 255, 100, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(255, 255, 100, 255),
        optioncount: Rgba::new(255, 255, 100, 255),
        selectionhi: Rgba::new(255, 255, 100, 190),
        accent: Rgba::new(255, 240, 80, 255),
        font_title: MenuFont::Italic,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "White & Green",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(255, 255, 255, 255),
        bg: Rgba::new(0, 0, 0, 145),
        titletext: Rgba::new(0, 210, 85, 255),
        optiontext: Rgba::new(0, 255, 100, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(0, 255, 100, 255),
        optioncount: Rgba::new(0, 180, 75, 255),
        selectionhi: Rgba::new(0, 255, 125, 185),
        accent: Rgba::new(0, 255, 100, 255),
        font_title: MenuFont::Italic,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "White & Teal",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(255, 255, 255, 255),
        bg: Rgba::new(0, 0, 0, 145),
        titletext: Rgba::new(0, 195, 215, 255),
        optiontext: Rgba::new(0, 255, 255, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(0, 255, 255, 255),
        optioncount: Rgba::new(0, 185, 200, 255),
        selectionhi: Rgba::new(0, 255, 255, 185),
        accent: Rgba::new(0, 235, 255, 255),
        font_title: MenuFont::Italic,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "White & Red",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(255, 255, 255, 255),
        bg: Rgba::new(0, 0, 0, 180),
        titletext: Rgba::new(225, 16, 16, 255),
        optiontext: Rgba::new(255, 255, 255, 255),
        selectedtext: Rgba::new(255, 255, 255, 255),
        optionbreaks: Rgba::new(255, 48, 48, 255),
        optioncount: Rgba::new(210, 16, 16, 255),
        selectionhi: Rgba::new(225, 20, 20, 185),
        accent: Rgba::new(255, 40, 40, 255),
        font_title: MenuFont::Italic,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "White & Black",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(255, 255, 255, 255),
        bg: Rgba::new(0, 0, 0, 165),
        titletext: Rgba::new(0, 0, 0, 255),
        optiontext: Rgba::new(255, 255, 255, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(225, 225, 225, 255),
        optioncount: Rgba::new(0, 0, 0, 255),
        selectionhi: Rgba::new(255, 255, 255, 200),
        accent: Rgba::new(160, 160, 160, 255),
        font_title: MenuFont::Italic,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "White & Yellow",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(255, 255, 255, 255),
        bg: Rgba::new(0, 0, 0, 145),
        titletext: Rgba::new(210, 175, 0, 255),
        optiontext: Rgba::new(255, 255, 100, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(255, 255, 100, 255),
        optioncount: Rgba::new(180, 150, 0, 255),
        selectionhi: Rgba::new(255, 255, 100, 185),
        accent: Rgba::new(255, 235, 80, 255),
        font_title: MenuFont::Italic,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "Halloween",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: false,
        titlebox: Rgba::new(22, 161, 18, 255),
        bg: Rgba::new(96, 62, 148, 185),
        titletext: Rgba::new(255, 51, 0, 255),
        optiontext: Rgba::new(255, 255, 255, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(255, 255, 255, 255),
        optioncount: Rgba::new(255, 51, 0, 255),
        selectionhi: Rgba::new(255, 92, 24, 195),
        accent: Rgba::new(255, 90, 0, 255),
        font_title: MenuFont::Pricedown,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
    MenyooTheme {
        name: "Elegant Purple",
        gradients: true,
        rainbow: false,
        thin_line_over_footer: true,
        titlebox: Rgba::new(102, 0, 204, 255),
        bg: Rgba::new(10, 10, 10, 235),
        titletext: Rgba::new(255, 255, 255, 255),
        optiontext: Rgba::new(255, 255, 255, 255),
        selectedtext: Rgba::new(0, 0, 0, 255),
        optionbreaks: Rgba::new(255, 255, 255, 240),
        optioncount: Rgba::new(255, 255, 255, 255),
        selectionhi: Rgba::new(255, 255, 255, 211),
        accent: Rgba::new(178, 92, 255, 255),
        font_title: MenuFont::Pricedown,
        font_options: MenuFont::Impact,
        font_selection: MenuFont::Impact,
        font_breaks: MenuFont::Italic,
    },
];

/// Classic GotTwoApples neon/color presets (`_vNeonColours` in `ModelNames.h`).
pub const PRESET_COLOURS: &[(&str, [u8; 3])] = &[
    ("Electric Cyan", [0, 255, 255]),
    ("Vice Hot Pink", [255, 42, 148]),
    ("Sunset Neon", [255, 138, 66]),
    ("Engine Blue", [62, 148, 255]),
    ("Mint Green", [0, 255, 128]),
    ("Neon Lime", [150, 255, 0]),
    ("Golden Yellow", [255, 220, 32]),
    ("Crimson Red", [235, 28, 36]),
    ("Royal Purple", [128, 32, 235]),
    ("Pure White", [255, 255, 255]),
    ("Obsidian Black", [12, 12, 16]),
    ("Cool Sky", [214, 230, 255]),
    ("Warm Daylight", [255, 248, 235]),
];

/// Available open/close hotkeys (default: F7 = 0x76, keeping F8 free for Host shader capture).
pub const OPEN_KEYS: &[(&str, u8)] = &[
    ("F7 (Default)", 0x76),
    ("F8 (Classic GotTwoApples)", 0x77),
    ("F4", 0x73),
    ("F5", 0x74),
    ("F6", 0x75),
    ("F9", 0x78),
    ("F10", 0x79),
    ("F11", 0x7A),
    ("F12", 0x7B),
    ("Insert", 0x2D),
    ("Numpad *", 0x6A),
];

/// Persistent GotTwoApples configuration saved to `GotTwoApples/GotTwoApples.ini`.
#[derive(Clone, Debug)]
pub struct MenyooConfig {
    pub sync_with_config: bool,
    pub open_key_vk: u8,
    pub menu_pos_x: f32,
    pub menu_pos_y: f32,
    pub titlebox_globe: bool,
    pub centre_title: bool,
    pub centre_options: bool,
    pub centre_breaks: bool,
    pub gradients: bool,
    pub rainbow_mode: bool,
    pub thin_line_over_footer: bool,

    pub titlebox: Rgba,
    pub bg: Rgba,
    pub titletext: Rgba,
    pub optiontext: Rgba,
    pub selectedtext: Rgba,
    pub optionbreaks: Rgba,
    pub optioncount: Rgba,
    pub selectionhi: Rgba,
    pub accent: Rgba,

    pub font_title: MenuFont,
    pub font_options: MenuFont,
    pub font_selection: MenuFont,
    pub font_breaks: MenuFont,


    pub display_fps: bool,
    /// Built-in performance profiler: writes `profile.log` every 5 seconds.
    pub profiler: bool,
    /// Shows the profiler's latest numbers on screen too.
    pub profiler_on_screen: bool,
    pub display_telemetry: bool,
    pub display_clock: bool,
    pub display_analogue_clock: bool,
    pub display_speedo: bool,
    pub speedo_kph: bool,
    pub display_compass: bool,
    pub display_xyzh: bool,
    pub keep_spawned_vehicles: bool,
    pub spawn_inside_vehicle: bool,
    pub clock_24h: bool,
    pub cinematic_bars: bool,
    pub crosshair_style: usize,
    pub show_notifications: bool,
    pub startup_toast: bool,
    pub show_instructional: bool,
    pub show_description_bar: bool,
    pub quick_hotkeys: bool,

    pub vision_preset: usize,
    pub vision_strength: f32,
    pub vision_exposure: f32,
    pub vision_contrast: f32,
    pub vision_saturation: f32,
    pub mouse_support: bool,
    pub category_banners: bool,
    pub show_previews: bool,
    pub fps_cap_idx: usize,

    // Customizable FreeCam / No-Clip keybinds (Win32 VK codes; 0 = unbound).
    pub freecam_fwd_vk: u8,
    pub freecam_back_vk: u8,
    pub freecam_left_vk: u8,
    pub freecam_right_vk: u8,
    pub freecam_up_vk: u8,
    pub freecam_down_vk: u8,
    pub freecam_turbo_vk: u8,
    pub freecam_toggle_vk: u8,
    pub freecam_grapple_vk: u8,

    // Persisted world population & proxy diagnostic settings.
    pub disable_all_npcs: bool,
    pub disable_all_traffic: bool,
    pub ped_density: f32,
    pub veh_density: f32,
    pub proxy_log_enabled: bool,
    /// Modern rounded-glass Revamp UI (true, default) vs Classic sharp-rect MenyooSP UI (false).
    pub modern_ui: bool,

    // Persisted Gravity Gun & Vehicle Launch Gun tuning (clamped on load/save).
    pub gravity_gun_dist: f32,
    pub gravity_gun_force: f32,
    pub gravity_gun_include_props: bool,
    pub car_launch_speed: f32,
    pub car_launch_random: bool,

    // Persisted Permanent Protagonist Skin Override (Gameplay & Cutscenes).
    pub permanent_skin_enabled: bool,
    pub permanent_skin_hash64: u64,

    // Persisted Vehicle Clone Key / Immobilizer bypass (Wave 6).
    pub disable_clone_key: bool,

    // Persisted Native Rust Plugin Loader toggle (`[plugins] enabled`, Wave 7).
    pub plugins_enabled: bool,

    /// Controller prompt glyph style (`0` = Auto, `1` = Xbox, `2` = PlayStation PS5).
    pub controller_glyphs: u8,

    /// Auto-apply `GotTwoApples/startup_preset.ini` once live player ped loads on boot.
    pub startup_preset_auto_apply: bool,

    /// Active menu language code (`[ui] language = en`, Wave 10C external JSON language packs).
    pub language: String,

    /// Snapshot and restore held weapons & ammo automatically across player model swaps (`[gameplay]`).
    pub keep_weapons_on_model_change: bool,

    /// Persists full-map reveal (`set_minimap_fow_enabled(0, 0)`), NPC/Animal attack hotkey & animal jump.
    pub reveal_full_map: bool,
    pub npc_animal_attack_hotkey: bool,
    pub animal_jump: bool,
    /// Customizable Super Run speed & Super Jump height multipliers (`1.00..=5.00`, default `2.00`).
    pub super_run_mult: f32,
    pub super_jump_mult: f32,
    /// FreeCam Mouse-Look toggle & sensitivity (`0.2..=3.0`, default `1.0`) under `[camera]`.
    pub freecam_mouse_look: bool,
    pub freecam_mouse_sens: f32,
    /// Removes distance/collision restrictions in native Photo Mode (`[camera]`, default `false`).
    pub photo_mode_unrestricted: bool,
    /// Experimental IPv6/UDP P2P Co-Op display name, last joined `[IPv6]:port` peer & host port.
    pub coop_player_name: String,
    pub coop_last_peer: String,
    /// Last dedicated server joined from the menu (empty until one is).
    pub coop_last_server: String,
    pub coop_port: u16,
    /// Host co-op servers through a bundled Cloudflare Tunnel so the host's public IP stays
    /// hidden and no router port forwarding is required (`[coop] use_tunnel`, default true).
    pub coop_use_tunnel: bool,
    /// Co-op "Share Traffic": players near each other see the same cars and people (default on).
    pub coop_share_traffic: bool,
    /// Show map/minimap blips for other co-op players (`[coop] player_blips`, default true).
    pub coop_player_blips: bool,
    /// Sync car radio station, on/off state and song position with co-op drivers (`[coop] sync_radio`, default true).
    pub coop_sync_radio: bool,
    /// Sync on-foot aiming pose (standing and strafing) for friends' copies (`[coop] sync_aim`, default true).
    pub coop_sync_aim: bool,
    /// Sync visible gunfire bullets (damage=0, tracers/sound/impacts) for friends' copies (`[coop] sync_fire`, default true).
    pub coop_sync_fire: bool,
    /// Sync native jump, fence vault, and ledge climb animations for friends' copies (`[coop] sync_jump`, default true).
    pub coop_sync_jump: bool,
    /// Show subtle top-left co-op server info HUD while connected (`[coop] server_hud`, default true).
    pub coop_server_hud: bool,
    /// Show live co-op traffic debug overlay (`[coop] traffic_debug`, default false).
    pub coop_traffic_debug: bool,
    /// Show 3D world markers for listed-but-not-spawned traffic cars (`[coop] traffic_debug_markers`, default false).
    pub coop_traffic_debug_markers: bool,
    /// Population value written into traffic and co-op player car copies (internal 1..=15; default
    /// `6` = mission pop type so the game's ambient vehicle culler leaves copies alone; `0` keeps
    /// the spawn's own pop type).
    pub coop_traffic_copy_pop: u8,
    /// Internal population values never shared as traffic, as a bit mask (bit n = value n). The
    /// ini lists them ("8" = TOOL until in-game test T1 says more).
    pub coop_traffic_skip_pop: u16,
    /// Shared traffic tuning (`[coop] traffic_*`): how far an owner shares (m), how far from a
    /// follower copies are spawned (cars, people; further out only their models load), most cars
    /// and people shared, whole sets and car sends a second, how long a copy that left the list
    /// stays (ms), and whether copies can be hurt (hits sent to their owner, applied from followers).
    pub coop_traffic_radius: u16,
    pub coop_traffic_show_cars: u16,
    pub coop_traffic_show_peds: u16,
    pub coop_traffic_cars: u8,
    pub coop_traffic_peds: u8,
    pub coop_traffic_hz: u8,
    pub coop_traffic_update_hz: u8,
    pub coop_traffic_grace_ms: u16,
    pub coop_traffic_hits: bool,
    /// As a follower, your own leftover traffic fades out over this long (ms) before it is removed
    /// (`[coop] traffic_fade_ms`, 0 = at once, at most 5000).
    pub coop_traffic_fade_ms: u16,
    /// Owner-side sticky traffic membership, distance hysteresis, and look-payload policy
    /// (`[coop] traffic_sticky_*`, `traffic_looks`; `coop::traffic::StickySettings`).
    pub coop_traffic_sticky: crate::coop::traffic::StickySettings,
    /// A co-op friend within this (m) with more stars raises yours to theirs (`[coop]
    /// wanted_share_m`, 0 = off, at most 1000).
    pub coop_wanted_share_m: u16,
    /// Tell your kills and wrecks of your own people and cars to the players near, and take
    /// theirs, where traffic is not shared (`[coop] life_events`).
    pub coop_life_events: bool,
    /// How copies of other players and traffic people are walked (`[coop] loco*`: go-straight
    /// orders a little ahead of them, a continuous pace, turns when standing; `coop::loco`).
    pub coop_loco: crate::coop::loco::Settings,
    /// How other players are drawn and how often this player's state is sent (`[coop] player_*`:
    /// dead reckoning, its carry and blend, the ping lead, the send rate; `coop::PlayerTuning`).
    pub coop_player: crate::coop::PlayerTuning,
    /// Car copies driven by their driver's controls (`[coop] car_inputs*`: on/off, the velocity
    /// correction's pull, cap, blend and snap distance, the native writer; `coop::cars`).
    pub coop_car_inputs: crate::coop::cars::InputTuning,
    /// Discord Rich Presence settings (`[discord]` section in `GotTwoApples.ini`).
    pub discord_rpc_enabled: bool,
    pub discord_app_title: String,
    pub discord_large_image: String,
    pub discord_large_text: String,
    /// Discord `status_display_type`: `0` = App Name, `1` = State, `2` = Details (default `2`).
    pub discord_status_display_type: u8,
}

/// The population values in a `traffic_skip_pop` list ("8, 7"), as a bit mask.
fn parse_pop_list(v: &str) -> Option<u16> {
    let mut mask = 0u16;
    for part in v.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let n = part.parse::<u8>().ok().filter(|&n| n < 16)?;
        mask |= 1 << n;
    }
    Some(mask)
}

fn format_pop_list(mask: u16) -> String {
    (0..16).filter(|n| mask & (1 << n) != 0).map(|n: u16| n.to_string()).collect::<Vec<_>>().join(", ")
}

/// Ordered list of common Win32 VK codes for Left/Right cycling FreeCam keybinds.
pub const FREECAM_CYCLE_KEYS: &[u8] = &[
    0x57, // W
    0x53, // S
    0x41, // A
    0x44, // D
    0x5A, // Z (AZERTY)
    0x51, // Q (AZERTY / Descend)
    0x45, // E (Ascend)
    0x43, // C (Descend)
    0x52, // R
    0x46, // F
    0x47, // G (Grapple FreeCam default)
    0x49, // I
    0x4B, // K
    0x4A, // J
    0x4C, // L
    0x55, // U
    0x4F, // O
    0x4E, // N
    0x50, // P
    0x56, // V
    0x20, // Space
    0x11, // Ctrl
    0x10, // Shift
    0x12, // Alt
    0x09, // Tab
    0x26, // Up
    0x28, // Down
    0x25, // Left
    0x27, // Right
    0x21, // PgUp
    0x22, // PgDn
    0x24, // Home
    0x23, // End
    0x2D, // Insert
    0x68, // Num8
    0x62, // Num2
    0x64, // Num4
    0x66, // Num6
    0x69, // Num9
    0x63, // Num3
    0x6B, // Num+
    0x6D, // Num-
    0x6A, // Num*
    0x72, // F3
    0x73, // F4
    0x74, // F5
    0x75, // F6
    0x77, // F8
    0x78, // F9
    0x79, // F10
    0x7A, // F11
    0x7B, // F12
    0x00, // None (unbound)
];

/// Human-readable label for any Win32 virtual-key code (used in FreeCam UI & INI).
pub fn vk_name(vk: u8) -> String {
    match vk {
        0 => "None".into(),
        0x41..=0x5A => (vk as char).to_string(),
        0x30..=0x39 => (vk as char).to_string(),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x6A => "Num*".into(),
        0x6B => "Num+".into(),
        0x6D => "Num-".into(),
        0x6F => "Num/".into(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        0x20 => "Space".into(),
        0x11 | 0xA2 | 0xA3 => "Ctrl".into(),
        0x10 | 0xA0 | 0xA1 => "Shift".into(),
        0x12 | 0xA4 | 0xA5 => "Alt".into(),
        0x09 => "Tab".into(),
        0x14 => "CapsLock".into(),
        0x26 => "Up".into(),
        0x28 => "Down".into(),
        0x25 => "Left".into(),
        0x27 => "Right".into(),
        0x21 => "PgUp".into(),
        0x22 => "PgDn".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        other => format!("0x{other:02X}"),
    }
}

/// Parses a key name (`W`, `Z`, `SPACE`, `CTRL`, `PGUP`, `F9`, `NONE`), hex (`0x57`), or decimal VK.
pub fn parse_vk_any(v: &str) -> Option<u8> {
    let s = v.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u8::from_str_radix(hex, 16).ok();
    }
    if let Ok(n) = s.parse::<u8>() {
        return Some(n);
    }
    let up = s.to_ascii_uppercase();
    if up.len() == 1 {
        let b = up.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(b);
        }
    }
    match up.as_str() {
        "NONE" | "UNBOUND" | "OFF" => Some(0),
        "SPACE" | "SPACEBAR" => Some(0x20),
        "CTRL" | "CONTROL" | "LCTRL" | "RCTRL" => Some(0x11),
        "SHIFT" | "LSHIFT" | "RSHIFT" => Some(0x10),
        "ALT" | "MENU" | "LALT" | "RALT" => Some(0x12),
        "TAB" => Some(0x09),
        "CAPSLOCK" | "CAPS" => Some(0x14),
        "UP" | "UPARROW" => Some(0x26),
        "DOWN" | "DOWNARROW" => Some(0x28),
        "LEFT" | "LEFTARROW" => Some(0x25),
        "RIGHT" | "RIGHTARROW" => Some(0x27),
        "PGUP" | "PAGEUP" => Some(0x21),
        "PGDN" | "PAGEDOWN" => Some(0x22),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "INS" | "INSERT" => Some(0x2D),
        "DEL" | "DELETE" => Some(0x2E),
        "NUM0" | "NUMPAD0" => Some(0x60),
        "NUM1" | "NUMPAD1" => Some(0x61),
        "NUM2" | "NUMPAD2" => Some(0x62),
        "NUM3" | "NUMPAD3" => Some(0x63),
        "NUM4" | "NUMPAD4" => Some(0x64),
        "NUM5" | "NUMPAD5" => Some(0x65),
        "NUM6" | "NUMPAD6" => Some(0x66),
        "NUM7" | "NUMPAD7" => Some(0x67),
        "NUM8" | "NUMPAD8" => Some(0x68),
        "NUM9" | "NUMPAD9" => Some(0x69),
        "NUM*" | "NUMPAD*" | "MULTIPLY" => Some(0x6A),
        "NUM+" | "NUMPAD+" | "ADD" => Some(0x6B),
        "NUM-" | "NUMPAD-" | "SUB" | "SUBTRACT" => Some(0x6D),
        "NUM/" | "NUMPAD/" | "DIV" | "DIVIDE" => Some(0x6F),
        "F1" => Some(0x70),
        "F2" => Some(0x71),
        "F3" => Some(0x72),
        "F4" => Some(0x73),
        "F5" => Some(0x74),
        "F6" => Some(0x75),
        "F7" => Some(0x76),
        "F8" => Some(0x77),
        "F9" => Some(0x78),
        "F10" => Some(0x79),
        "F11" => Some(0x7A),
        "F12" => Some(0x7B),
        _ => None,
    }
}

impl Default for MenyooConfig {
    fn default() -> Self {
        let t = &THEMES[0];
        Self {
            sync_with_config: true,
            open_key_vk: 0x76, // VK_F7
            menu_pos_x: 0.0,
            menu_pos_y: 0.0,
            titlebox_globe: true,
            centre_title: true,
            centre_options: false,
            centre_breaks: true,
            gradients: t.gradients,
            rainbow_mode: t.rainbow,
            thin_line_over_footer: t.thin_line_over_footer,
            titlebox: t.titlebox,
            bg: t.bg,
            titletext: t.titletext,
            optiontext: t.optiontext,
            selectedtext: t.selectedtext,
            optionbreaks: t.optionbreaks,
            optioncount: t.optioncount,
            selectionhi: t.selectionhi,
            accent: t.accent,
            font_title: t.font_title,
            font_options: t.font_options,
            font_selection: t.font_selection,
            font_breaks: t.font_breaks,
            display_fps: false,
            profiler: false,
            profiler_on_screen: false,
            display_telemetry: false,
            display_clock: false,
            display_analogue_clock: false,
            display_speedo: false,
            speedo_kph: false,
            display_compass: false,
            display_xyzh: false,
            keep_spawned_vehicles: true,
            spawn_inside_vehicle: false,
            clock_24h: true,
            cinematic_bars: false,
            crosshair_style: 0,
            show_notifications: true,
            startup_toast: true,
            show_instructional: true,
            show_description_bar: true,
            quick_hotkeys: true,
            vision_preset: 0,
            vision_strength: 0.75,
            vision_exposure: 0.0,
            vision_contrast: 1.0,
            vision_saturation: 1.0,
            mouse_support: true,
            category_banners: true,
            show_previews: false,
            fps_cap_idx: 0,
            freecam_fwd_vk: 0x57,    // W
            freecam_back_vk: 0x53,   // S
            freecam_left_vk: 0x41,   // A
            freecam_right_vk: 0x44,  // D
            freecam_up_vk: 0x45,     // E
            freecam_down_vk: 0x51,   // Q
            freecam_turbo_vk: 0x10,  // Shift
            freecam_toggle_vk: 0x00, // None
            freecam_grapple_vk: 0x47, // G
            disable_all_npcs: false,
            disable_all_traffic: false,
            ped_density: 1.0,
            veh_density: 1.0,
            proxy_log_enabled: true,
            modern_ui: true,
            gravity_gun_dist: 8.5,
            gravity_gun_force: 65.0,
            gravity_gun_include_props: true,
            car_launch_speed: 85.0,
            car_launch_random: true,
            permanent_skin_enabled: false,
            permanent_skin_hash64: 0,
            disable_clone_key: false,
            plugins_enabled: true,
            controller_glyphs: 0,
            startup_preset_auto_apply: true,
            language: "en".to_owned(),
            keep_weapons_on_model_change: true,
            reveal_full_map: false,
            npc_animal_attack_hotkey: true,
            animal_jump: true,
            super_run_mult: 2.0,
            super_jump_mult: 2.0,
            freecam_mouse_look: true,
            freecam_mouse_sens: 1.0,
            photo_mode_unrestricted: false,
            coop_player_name: "Player".to_owned(),
            coop_last_peer: "[::1]:7788".to_owned(),
            coop_last_server: String::new(),
            coop_port: 7788,
            coop_use_tunnel: true,
            coop_share_traffic: true,
            coop_player_blips: true,
            coop_sync_radio: true,
            coop_sync_aim: true,
            coop_sync_fire: true,
            coop_sync_jump: true,
            coop_server_hud: true,
            coop_traffic_debug: false,
            coop_traffic_debug_markers: false,
            coop_traffic_copy_pop: 6,
            coop_traffic_skip_pop: 1 << 8,
            coop_traffic_radius: 320,
            coop_traffic_show_cars: 260,
            coop_traffic_show_peds: 150,
            coop_traffic_cars: 48,
            coop_traffic_peds: 24,
            coop_traffic_hz: 10,
            coop_traffic_update_hz: 20,
            coop_traffic_grace_ms: 4000,
            coop_traffic_hits: true,
            coop_traffic_fade_ms: crate::coop::traffic::DEFAULT_FADE_MS as u16,
            coop_traffic_sticky: crate::coop::traffic::StickySettings::DEFAULT,
            coop_wanted_share_m: crate::coop::police::DEFAULT_WANTED_SHARE_M,
            coop_life_events: true,
            coop_loco: crate::coop::loco::Settings::DEFAULT,
            coop_player: crate::coop::PlayerTuning::DEFAULT,
            coop_car_inputs: crate::coop::cars::InputTuning::DEFAULT,
            discord_rpc_enabled: true,
            discord_app_title: "Claude Theft Auto".to_owned(),
            discord_large_image: "cta_cover".to_owned(),
            discord_large_text: "Claude Theft Auto".to_owned(),
            discord_status_display_type: 2,
        }
    }
}

impl MenyooConfig {
    /// The shared traffic tuning from `[coop] traffic_*`.
    /// What is shared with friends besides traffic, from `[coop] wanted_share_m` and `life_events`.
    pub fn share_tuning(&self) -> crate::coop::ShareTuning {
        crate::coop::ShareTuning { wanted_m: self.coop_wanted_share_m, life_events: self.coop_life_events }.clamped()
    }

    pub fn traffic_tuning(&self) -> crate::coop::traffic::Settings {
        crate::coop::traffic::Settings {
            radius_m: f32::from(self.coop_traffic_radius),
            show_cars_m: f32::from(self.coop_traffic_show_cars),
            show_peds_m: f32::from(self.coop_traffic_show_peds),
            cars: usize::from(self.coop_traffic_cars),
            peds: usize::from(self.coop_traffic_peds),
            set_hz: u32::from(self.coop_traffic_hz),
            update_hz: u32::from(self.coop_traffic_update_hz),
            grace_ms: u32::from(self.coop_traffic_grace_ms),
            hits: self.coop_traffic_hits,
            fade_ms: u32::from(self.coop_traffic_fade_ms),
            ..crate::coop::traffic::Settings::default()
        }
        .clamped()
    }

    pub fn apply_theme(&mut self, theme: &MenyooTheme) {
        self.gradients = theme.gradients;
        self.rainbow_mode = theme.rainbow;
        self.thin_line_over_footer = theme.thin_line_over_footer;
        self.titlebox = theme.titlebox;
        self.bg = theme.bg;
        self.titletext = theme.titletext;
        self.optiontext = theme.optiontext;
        self.selectedtext = theme.selectedtext;
        self.optionbreaks = theme.optionbreaks;
        self.optioncount = theme.optioncount;
        self.selectionhi = theme.selectionhi;
        self.accent = theme.accent;
        self.font_title = theme.font_title;
        self.font_options = theme.font_options;
        self.font_selection = theme.font_selection;
        self.font_breaks = theme.font_breaks;
    }

    pub fn matches_theme(&self, theme: &MenyooTheme) -> bool {
        self.gradients == theme.gradients
            && self.rainbow_mode == theme.rainbow
            && self.thin_line_over_footer == theme.thin_line_over_footer
            && self.titlebox == theme.titlebox
            && self.bg == theme.bg
            && self.titletext == theme.titletext
            && self.optiontext == theme.optiontext
            && self.selectedtext == theme.selectedtext
            && self.optionbreaks == theme.optionbreaks
            && self.optioncount == theme.optioncount
            && self.selectionhi == theme.selectionhi
            && self.font_title == theme.font_title
            && self.font_options == theme.font_options
    }

    pub fn open_key_label(&self) -> &'static str {
        OPEN_KEYS
            .iter()
            .find(|&&(_, vk)| vk == self.open_key_vk)
            .map_or("F7", |&(label, _)| label)
    }

    pub fn open_key_short(&self) -> &'static str {
        match self.open_key_vk {
            0x70 => "F1",
            0x71 => "F2",
            0x72 => "F3",
            0x73 => "F4",
            0x74 => "F5",
            0x75 => "F6",
            0x76 => "F7",
            0x77 => "F8",
            0x78 => "F9",
            0x79 => "F10",
            0x7A => "F11",
            0x7B => "F12",
            0x2D => "INS",
            0x24 => "HOME",
            0x23 => "END",
            0x6A => "NUM*",
            _ => "KEY",
        }
    }

    pub fn controller_glyphs_label(&self) -> &'static str {
        match self.controller_glyphs {
            1 => "Xbox",
            2 => "PlayStation (PS5)",
            _ => "Auto",
        }
    }

    pub fn controller_glyphs_ini(&self) -> &'static str {
        match self.controller_glyphs {
            1 => "xbox",
            2 => "playstation",
            _ => "auto",
        }
    }

    fn parse_vk(v: &str) -> Option<u8> {
        let s = v.trim();
        if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            return u8::from_str_radix(hex, 16).ok().filter(|&k| k != 0);
        }
        if let Ok(n) = s.parse::<u8>() {
            return (n != 0).then_some(n);
        }
        match s.to_ascii_uppercase().as_str() {
            "F1" => Some(0x70),
            "F2" => Some(0x71),
            "F3" => Some(0x72),
            "F4" => Some(0x73),
            "F5" => Some(0x74),
            "F6" => Some(0x75),
            "F7" => Some(0x76),
            "F8" => Some(0x77),
            "F9" => Some(0x78),
            "F10" => Some(0x79),
            "F11" => Some(0x7A),
            "F12" => Some(0x7B),
            "INS" | "INSERT" => Some(0x2D),
            "HOME" => Some(0x24),
            "END" => Some(0x23),
            "NUM*" | "MULTIPLY" | "NUMPAD*" => Some(0x6A),
            _ => None,
        }
    }

    /// Reads the ini (defaults without one). Also hands the `[coop] loco*`, `player_*` and
    /// `car_inputs*` tuning to co-op, so the trainer's start and Ctrl+F7 both put it in use.
    pub fn load(dir: &Path) -> Self {
        let cfg = std::fs::read_to_string(dir.join(CONFIG_FILE_NAME))
            .or_else(|_| {
                std::fs::read_to_string(dir.join(LEGACY_TIDES_CONFIG_FILE_NAME)).inspect(|_| {
                    record_migration(format!(
                        "Read legacy {} (missing {})",
                        LEGACY_TIDES_CONFIG_FILE_NAME, CONFIG_FILE_NAME
                    ));
                })
            })
            .or_else(|_| {
                std::fs::read_to_string(dir.join(LEGACY_CONFIG_FILE_NAME)).inspect(|_| {
                    record_migration(format!(
                        "Read legacy {} (missing {})",
                        LEGACY_CONFIG_FILE_NAME, CONFIG_FILE_NAME
                    ));
                })
            })
            .map_or_else(|_| Self::default(), |text| Self::parse_ini(&text));
        crate::coop::loco::set_settings(cfg.coop_loco);
        crate::coop::set_player_tuning(cfg.coop_player);
        crate::coop::cars::set_input_tuning(cfg.coop_car_inputs);
        crate::coop::set_share_tuning(cfg.share_tuning());
        crate::coop::set_player_blips(cfg.coop_player_blips);
        crate::coop::set_sync_radio(cfg.coop_sync_radio);
        crate::coop::set_sync_aim(cfg.coop_sync_aim);
        crate::coop::set_sync_fire(cfg.coop_sync_fire);
        crate::coop::set_sync_jump(cfg.coop_sync_jump);
        crate::coop::traffic::set_sticky_tuning(cfg.coop_traffic_sticky);
        cfg
    }

    pub fn parse_ini(text: &str) -> Self {
        let mut cfg = Self::default();
        let mut section = String::new();
        let mut freecam_layout = 1u32;
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(s) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                section = s.trim().to_ascii_lowercase();
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            let b = || matches!(v, "1" | "true" | "True" | "TRUE");
            match (section.as_str(), k) {
                ("settings", "sync_with_config_at_intervals") => cfg.sync_with_config = b(),
                ("settings", "open_key") | ("settings", "startup_key") | ("", "open_key") | ("", "startup_key") => {
                    if let Some(vk) = Self::parse_vk(v) {
                        cfg.open_key_vk = vk;
                    }
                }
                ("settings", "menuPosX") => {
                    if let Ok(x) = v.parse::<f32>() {
                        cfg.menu_pos_x = x.clamp(-0.055, 0.72);
                    }
                }
                ("settings", "menuPosY") => {
                    if let Ok(y) = v.parse::<f32>() {
                        cfg.menu_pos_y = y.clamp(-0.065, 0.55);
                    }
                }
                ("settings", "Titlebox_Globe") => cfg.titlebox_globe = b(),
                ("settings", "centre_title") | ("settings", "center_title") => cfg.centre_title = b(),
                ("settings", "centre_options") | ("settings", "center_options") => cfg.centre_options = b(),
                ("settings", "centre_breaks") | ("settings", "center_breaks") => cfg.centre_breaks = b(),
                ("settings", "sounds") => {}
                ("settings", "button_instructions") => cfg.show_instructional = b(),
                ("settings", "rainbow_theme") => cfg.rainbow_mode = b(),
                ("settings", "display_fps") => cfg.display_fps = b(),
                ("settings", "display_telemetry") => cfg.display_telemetry = b(),
                ("settings", "display_clock") => cfg.display_clock = b(),
                ("settings", "display_xyzh") => cfg.display_xyzh = b(),
                // Never restore `cinematic_bars = true` across restarts so users never get stuck with black bars.
                ("settings", "cinematic_bars") => cfg.cinematic_bars = false,
                ("settings", "mouse_support") => cfg.mouse_support = b(),
                ("settings", "category_banners") => cfg.category_banners = b(),
                ("settings", "show_previews") => cfg.show_previews = b(),
                ("colours", "gradients") => cfg.gradients = b(),
                ("colours", "rainbow_mode") => cfg.rainbow_mode = b(),
                ("colours", "thin_line_over_footer") => cfg.thin_line_over_footer = b(),
                ("colours", "titlebox_R") => parse_u8(v, &mut cfg.titlebox.r),
                ("colours", "titlebox_G") => parse_u8(v, &mut cfg.titlebox.g),
                ("colours", "titlebox_B") => parse_u8(v, &mut cfg.titlebox.b),
                ("colours", "titlebox_A") => parse_u8(v, &mut cfg.titlebox.a),
                ("colours", "BG_R") => parse_u8(v, &mut cfg.bg.r),
                ("colours", "BG_G") => parse_u8(v, &mut cfg.bg.g),
                ("colours", "BG_B") => parse_u8(v, &mut cfg.bg.b),
                ("colours", "BG_A") => parse_u8(v, &mut cfg.bg.a),
                ("colours", "titletext_R") => parse_u8(v, &mut cfg.titletext.r),
                ("colours", "titletext_G") => parse_u8(v, &mut cfg.titletext.g),
                ("colours", "titletext_B") => parse_u8(v, &mut cfg.titletext.b),
                ("colours", "titletext_A") => parse_u8(v, &mut cfg.titletext.a),
                ("colours", "optiontext_R") => parse_u8(v, &mut cfg.optiontext.r),
                ("colours", "optiontext_G") => parse_u8(v, &mut cfg.optiontext.g),
                ("colours", "optiontext_B") => parse_u8(v, &mut cfg.optiontext.b),
                ("colours", "optiontext_A") => parse_u8(v, &mut cfg.optiontext.a),
                ("colours", "selectedtext_R") => parse_u8(v, &mut cfg.selectedtext.r),
                ("colours", "selectedtext_G") => parse_u8(v, &mut cfg.selectedtext.g),
                ("colours", "selectedtext_B") => parse_u8(v, &mut cfg.selectedtext.b),
                ("colours", "selectedtext_A") => parse_u8(v, &mut cfg.selectedtext.a),
                ("colours", "optionbreaks_R") => parse_u8(v, &mut cfg.optionbreaks.r),
                ("colours", "optionbreaks_G") => parse_u8(v, &mut cfg.optionbreaks.g),
                ("colours", "optionbreaks_B") => parse_u8(v, &mut cfg.optionbreaks.b),
                ("colours", "optionbreaks_A") => parse_u8(v, &mut cfg.optionbreaks.a),
                ("colours", "optioncount_R") => parse_u8(v, &mut cfg.optioncount.r),
                ("colours", "optioncount_G") => parse_u8(v, &mut cfg.optioncount.g),
                ("colours", "optioncount_B") => parse_u8(v, &mut cfg.optioncount.b),
                ("colours", "optioncount_A") => parse_u8(v, &mut cfg.optioncount.a),
                ("colours", "selectionhi_R") => parse_u8(v, &mut cfg.selectionhi.r),
                ("colours", "selectionhi_G") => parse_u8(v, &mut cfg.selectionhi.g),
                ("colours", "selectionhi_B") => parse_u8(v, &mut cfg.selectionhi.b),
                ("colours", "selectionhi_A") => parse_u8(v, &mut cfg.selectionhi.a),
                ("colours", "accent_R") => parse_u8(v, &mut cfg.accent.r),
                ("colours", "accent_G") => parse_u8(v, &mut cfg.accent.g),
                ("colours", "accent_B") => parse_u8(v, &mut cfg.accent.b),
                ("fonts", "title") => {
                    if let Ok(id) = v.parse::<u8>() {
                        cfg.font_title = MenuFont::from_id(id);
                    }
                }
                ("fonts", "options") => {
                    if let Ok(id) = v.parse::<u8>() {
                        cfg.font_options = MenuFont::from_id(id);
                    }
                }
                ("fonts", "selection") => {
                    if let Ok(id) = v.parse::<u8>() {
                        cfg.font_selection = MenuFont::from_id(id);
                    }
                }
                ("fonts", "breaks") => {
                    if let Ok(id) = v.parse::<u8>() {
                        cfg.font_breaks = MenuFont::from_id(id);
                    }
                }
                ("audio", _) => {}
                ("hud", "display_fps") => cfg.display_fps = b(),
                ("hud", "profiler") => cfg.profiler = b(),
                ("hud", "profiler_on_screen") => cfg.profiler_on_screen = b(),
                ("hud", "display_telemetry") => cfg.display_telemetry = b(),
                ("hud", "display_clock") => cfg.display_clock = b(),
                ("hud", "display_analogue_clock") => cfg.display_analogue_clock = b(),
                ("hud", "display_speedo") => cfg.display_speedo = b(),
                ("hud", "speedo_kph") => cfg.speedo_kph = b(),
                ("hud", "display_compass") => cfg.display_compass = b(),
                ("hud", "display_xyzh") => cfg.display_xyzh = b(),
                ("settings", "keep_spawned_vehicles") => cfg.keep_spawned_vehicles = b(),
                ("settings", "spawn_inside_vehicle") => cfg.spawn_inside_vehicle = b(),
                ("hud", "clock_24h") => cfg.clock_24h = b(),
                // Never restore `cinematic_bars = true` across restarts so users never get stuck with black bars.
                ("hud", "cinematic_bars") => cfg.cinematic_bars = false,
                ("hud", "crosshair_style") => {
                    if let Ok(idx) = v.parse::<usize>() {
                        cfg.crosshair_style = idx.min(3);
                    }
                }
                ("hud", "show_notifications") => cfg.show_notifications = b(),
                ("hud", "startup_toast")
                | ("settings", "startup_toast")
                | ("", "startup_toast") => cfg.startup_toast = b(),
                ("hud", "show_instructional") => cfg.show_instructional = b(),
                ("hud", "show_description_bar") => cfg.show_description_bar = b(),
                ("hud", "uptime_badge") => {}
                ("settings", "quick_hotkeys") => cfg.quick_hotkeys = b(),
                ("freecam", "forward") => if let Some(vk) = parse_vk_any(v) { cfg.freecam_fwd_vk = vk; },
                ("freecam", "backward") => if let Some(vk) = parse_vk_any(v) { cfg.freecam_back_vk = vk; },
                ("freecam", "left") => if let Some(vk) = parse_vk_any(v) { cfg.freecam_left_vk = vk; },
                ("freecam", "right") => if let Some(vk) = parse_vk_any(v) { cfg.freecam_right_vk = vk; },
                ("freecam", "up") => if let Some(vk) = parse_vk_any(v) { cfg.freecam_up_vk = vk; },
                ("freecam", "down") => if let Some(vk) = parse_vk_any(v) { cfg.freecam_down_vk = vk; },
                ("freecam", "turbo") => if let Some(vk) = parse_vk_any(v) { cfg.freecam_turbo_vk = vk; },
                ("freecam", "toggle") => if let Some(vk) = parse_vk_any(v) { cfg.freecam_toggle_vk = vk; },
                ("freecam", "grapple") | ("freecam", "fly") => {
                    if let Some(vk) = parse_vk_any(v) {
                        cfg.freecam_grapple_vk = vk;
                    }
                }
                ("freecam", "layout") => freecam_layout = v.parse().unwrap_or(1),
                ("settings", "proxy_log_enabled")
                | ("settings", "proxy_log")
                | ("debug", "proxy_log_enabled")
                | ("", "proxy_log_enabled") => cfg.proxy_log_enabled = b(),
                ("settings", "modern_ui")
                | ("colours", "modern_ui")
                | ("", "modern_ui") => cfg.modern_ui = b(),
                ("world", "disable_all_npcs")
                | ("population", "disable_all_npcs")
                | ("settings", "disable_all_npcs")
                | ("", "disable_all_npcs") => cfg.disable_all_npcs = b(),
                ("world", "disable_all_traffic")
                | ("population", "disable_all_traffic")
                | ("settings", "disable_all_traffic")
                | ("", "disable_all_traffic") => cfg.disable_all_traffic = b(),
                ("world", "ped_density")
                | ("population", "ped_density")
                | ("settings", "ped_density")
                | ("", "ped_density") => {
                    if let Ok(val) = v.parse::<f32>()
                        && val.is_finite()
                    {
                        cfg.ped_density = val.clamp(0.0, 3.0);
                    }
                }
                ("world", "veh_density")
                | ("population", "veh_density")
                | ("settings", "veh_density")
                | ("", "veh_density") => {
                    if let Ok(val) = v.parse::<f32>()
                        && val.is_finite()
                    {
                        cfg.veh_density = val.clamp(0.0, 3.0);
                    }
                }
                ("weapons", "gravity_gun_dist") | ("settings", "gravity_gun_dist") => {
                    if let Ok(val) = v.parse::<f32>()
                        && val.is_finite()
                    {
                        cfg.gravity_gun_dist = val.clamp(4.0, 25.0);
                    }
                }
                ("weapons", "gravity_gun_force") | ("settings", "gravity_gun_force") => {
                    if let Ok(val) = v.parse::<f32>()
                        && val.is_finite()
                    {
                        cfg.gravity_gun_force = val.clamp(25.0, 150.0);
                    }
                }
                ("weapons", "gravity_gun_include_props")
                | ("settings", "gravity_gun_include_props") => {
                    cfg.gravity_gun_include_props = b();
                }
                ("weapons", "car_launch_speed") | ("settings", "car_launch_speed") => {
                    if let Ok(val) = v.parse::<f32>()
                        && val.is_finite()
                    {
                        cfg.car_launch_speed = val.clamp(40.0, 150.0);
                    }
                }
                ("weapons", "car_launch_random") | ("settings", "car_launch_random") => {
                    cfg.car_launch_random = b();
                }
                ("player", "permanent_skin_enabled")
                | ("settings", "permanent_skin_enabled") => {
                    cfg.permanent_skin_enabled = b();
                }
                ("player", "permanent_skin_hash64") | ("settings", "permanent_skin_hash64") => {
                    let s = v.trim();
                    let parsed = if let Some(hex) =
                        s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))
                    {
                        u64::from_str_radix(hex, 16).ok()
                    } else {
                        s.parse::<u64>().ok()
                    };
                    if let Some(h) = parsed {
                        cfg.permanent_skin_hash64 = h;
                    }
                }
                ("vehicle", "disable_clone_key") | ("settings", "disable_clone_key") => {
                    cfg.disable_clone_key = b();
                }
                ("plugins", "enabled")
                | ("plugins", "plugins_enabled")
                | ("settings", "plugins_enabled")
                | ("", "plugins_enabled") => {
                    cfg.plugins_enabled = b();
                }
                ("controls", "controller_glyphs")
                | ("settings", "controller_glyphs")
                | ("", "controller_glyphs") => {
                    cfg.controller_glyphs = match v.trim().to_ascii_lowercase().as_str() {
                        "1" | "xbox" | "xinput" => 1,
                        "2" | "playstation" | "ps" | "ps4" | "ps5" | "dualsense" => 2,
                        _ => 0,
                    };
                }
                ("startup_preset", "auto_apply")
                | ("settings", "startup_preset_auto_apply")
                | ("", "startup_preset_auto_apply") => {
                    cfg.startup_preset_auto_apply = b();
                }
                ("ui", "language") | ("settings", "language") | ("", "language") => {
                    let lang = v.trim();
                    if !lang.is_empty() && lang.len() <= 24 {
                        cfg.language = lang.to_owned();
                    }
                }
                ("gameplay", "keep_weapons_on_model_change")
                | ("settings", "keep_weapons_on_model_change")
                | ("", "keep_weapons_on_model_change") => {
                    cfg.keep_weapons_on_model_change = b();
                }
                ("world", "reveal_full_map")
                | ("settings", "reveal_full_map")
                | ("", "reveal_full_map") => {
                    cfg.reveal_full_map = b();
                }
                ("gameplay", "npc_animal_attack_hotkey")
                | ("settings", "npc_animal_attack_hotkey") => {
                    cfg.npc_animal_attack_hotkey = b();
                }
                ("gameplay", "animal_jump") | ("settings", "animal_jump") => {
                    cfg.animal_jump = b();
                }
                ("camera", "freecam_mouse_look")
                | ("freecam", "mouse_look")
                | ("settings", "freecam_mouse_look") => {
                    cfg.freecam_mouse_look = b();
                }
                ("gameplay", "super_run_mult")
                | ("player", "super_run_mult")
                | ("settings", "super_run_mult") => {
                    if let Ok(val) = v.parse::<f32>()
                        && val.is_finite()
                    {
                        cfg.super_run_mult = val.clamp(1.0, 5.0);
                    }
                }
                ("gameplay", "super_jump_mult")
                | ("player", "super_jump_mult")
                | ("settings", "super_jump_mult") => {
                    if let Ok(val) = v.parse::<f32>()
                        && val.is_finite()
                    {
                        cfg.super_jump_mult = val.clamp(1.0, 5.0);
                    }
                }
                ("camera", "freecam_mouse_sens")
                | ("freecam", "mouse_sens")
                | ("settings", "freecam_mouse_sens") => {
                    if let Ok(val) = v.parse::<f32>()
                        && val.is_finite()
                    {
                        cfg.freecam_mouse_sens = val.clamp(0.2, 3.0);
                    }
                }
                ("camera", "photo_mode_unrestricted")
                | ("freecam", "photo_mode_unrestricted")
                | ("settings", "photo_mode_unrestricted") => {
                    cfg.photo_mode_unrestricted = b();
                }
                ("coop", "player_name") => {
                    let n = v.trim();
                    if !n.is_empty() && n.len() <= 24 {
                        cfg.coop_player_name = n.to_owned();
                    }
                }
                ("coop", "last_peer") => {
                    let p = v.trim();
                    if !p.is_empty() && p.len() <= 128 {
                        cfg.coop_last_peer = p.to_owned();
                    }
                }
                ("coop", "last_server") => {
                    let p = v.trim();
                    if p.len() <= 128 {
                        cfg.coop_last_server = p.to_owned();
                    }
                }
                ("coop", "port") => {
                    if let Ok(port) = v.trim().parse::<u16>()
                        && port >= 1024
                    {
                        cfg.coop_port = port;
                    }
                }
                ("coop", "use_tunnel") => cfg.coop_use_tunnel = b(),
                ("coop", "share_traffic") => cfg.coop_share_traffic = b(),
                ("coop", "player_blips") => cfg.coop_player_blips = b(),
                ("coop", "sync_radio") => cfg.coop_sync_radio = b(),
                ("coop", "sync_aim") => cfg.coop_sync_aim = b(),
                ("coop", "sync_fire") => cfg.coop_sync_fire = b(),
                ("coop", "sync_jump") => cfg.coop_sync_jump = b(),
                ("coop", "server_hud") => cfg.coop_server_hud = b(),
                ("coop", "traffic_debug") => cfg.coop_traffic_debug = b(),
                ("coop", "traffic_debug_markers") => cfg.coop_traffic_debug_markers = b(),
                ("coop", "traffic_copy_pop") => {
                    if let Ok(n) = v.trim().parse::<u8>()
                        && n < 16
                    {
                        cfg.coop_traffic_copy_pop = n;
                    }
                }
                ("coop", "traffic_skip_pop") => {
                    if let Some(mask) = parse_pop_list(v) {
                        cfg.coop_traffic_skip_pop = mask;
                    }
                }
                ("coop", key @ ("traffic_radius" | "traffic_show_cars" | "traffic_show_peds" | "traffic_cars" | "traffic_peds" | "traffic_hz" | "traffic_update_hz" | "traffic_grace_ms")) => {
                    // Out of range or not a number: the default stays.
                    let (lo, hi) = match key {
                        "traffic_radius" => (100, 400),
                        "traffic_show_cars" => (50, 400),
                        "traffic_show_peds" => (30, 300),
                        "traffic_cars" => (0, 64),
                        "traffic_peds" => (0, 48),
                        "traffic_hz" | "traffic_update_hz" => (1, 20),
                        _ => (0, 10_000),
                    };
                    if let Ok(n) = v.trim().parse::<u16>()
                        && (lo..=hi).contains(&n)
                    {
                        match key {
                            "traffic_radius" => cfg.coop_traffic_radius = n,
                            "traffic_show_cars" => cfg.coop_traffic_show_cars = n,
                            "traffic_show_peds" => cfg.coop_traffic_show_peds = n,
                            "traffic_cars" => cfg.coop_traffic_cars = n as u8,
                            "traffic_peds" => cfg.coop_traffic_peds = n as u8,
                            "traffic_hz" => cfg.coop_traffic_hz = n as u8,
                            "traffic_update_hz" => cfg.coop_traffic_update_hz = n as u8,
                            _ => cfg.coop_traffic_grace_ms = n,
                        }
                    }
                }
                ("coop", "traffic_hits") => cfg.coop_traffic_hits = b(),
                ("coop", key @ ("traffic_fade_ms" | "wanted_share_m")) => {
                    // Out of range or not a number: the default stays.
                    let hi = if key == "traffic_fade_ms" { crate::coop::traffic::MAX_FADE_MS as u16 } else { crate::coop::ShareTuning::MAX_WANTED_M };
                    if let Ok(n) = v.trim().parse::<u16>()
                        && n <= hi
                    {
                        if key == "traffic_fade_ms" {
                            cfg.coop_traffic_fade_ms = n;
                        } else {
                            cfg.coop_wanted_share_m = n;
                        }
                    }
                }
                ("coop", "life_events") => cfg.coop_life_events = b(),
                (
                    "coop",
                    key @ ("traffic_sticky_keep_m"
                    | "traffic_sticky_car_hyst_m"
                    | "traffic_sticky_car_hyst_pct"
                    | "traffic_sticky_parked_bonus_m"
                    | "traffic_sticky_ped_hyst_m"),
                ) => {
                    if let Ok(x) = v.trim().parse::<f32>()
                        && x.is_finite()
                    {
                        let s = &mut cfg.coop_traffic_sticky;
                        match key {
                            "traffic_sticky_keep_m" => s.keep_m = x,
                            "traffic_sticky_car_hyst_m" => s.car_hyst_m = x,
                            "traffic_sticky_car_hyst_pct" => s.car_hyst_pct = x,
                            "traffic_sticky_parked_bonus_m" => s.parked_bonus_m = x,
                            _ => s.ped_hyst_m = x,
                        }
                    }
                }
                (
                    "coop",
                    key @ ("traffic_sticky_car_dwell_ms"
                    | "traffic_sticky_ped_dwell_ms"
                    | "traffic_sticky_key_grace_ms"),
                ) => {
                    if let Ok(n) = v.trim().parse::<u32>() {
                        let s = &mut cfg.coop_traffic_sticky;
                        match key {
                            "traffic_sticky_car_dwell_ms" => s.car_dwell_ms = n,
                            "traffic_sticky_ped_dwell_ms" => s.ped_dwell_ms = n,
                            _ => s.key_grace_ms = n,
                        }
                    }
                }
                ("coop", "traffic_looks") => {
                    if let Some(policy) = crate::coop::traffic::LookPolicy::parse(v) {
                        cfg.coop_traffic_sticky.look_policy = policy;
                    }
                }
                ("coop", "loco") => cfg.coop_loco.enabled = b(),
                ("coop", "loco_game_blend") => cfg.coop_loco.game_blend = b(),
                ("coop", key @ ("loco_lead_ms" | "loco_lead_speed_ms" | "loco_min_frames" | "loco_stuck_frames" | "loco_orders_per_frame")) => {
                    // Not a number: the default stays; out of range: the nearest end (clamped below).
                    if let Ok(n) = v.trim().parse::<u32>() {
                        let l = &mut cfg.coop_loco;
                        match key {
                            "loco_lead_ms" => l.lead_ms = n,
                            "loco_lead_speed_ms" => l.lead_speed_ms = n,
                            "loco_min_frames" => l.min_frames = n,
                            "loco_stuck_frames" => l.stuck_frames = n,
                            _ => l.orders_per_frame = n,
                        }
                    }
                }
                (
                    "coop",
                    key @ ("loco_horizon_s"
                    | "loco_horizon_min_m"
                    | "loco_renew_m"
                    | "loco_renew_deg"
                    | "loco_turn_deg"
                    | "loco_snap_m"
                    | "loco_walk_mps"
                    | "loco_run_mps"
                    | "loco_sprint_mps"
                    | "loco_catchup"
                    | "loco_converge_gain"
                    | "loco_converge_base_m"
                    | "loco_sprint_rate_max"),
                ) => {
                    if let Ok(x) = v.trim().parse::<f32>()
                        && x.is_finite()
                    {
                        let l = &mut cfg.coop_loco;
                        match key {
                            "loco_horizon_s" => l.horizon_s = x,
                            "loco_horizon_min_m" => l.horizon_min_m = x,
                            "loco_renew_m" => l.renew_m = x,
                            "loco_renew_deg" => l.renew_deg = x,
                            "loco_turn_deg" => l.turn_deg = x,
                            "loco_snap_m" => l.snap_m = x,
                            "loco_walk_mps" => l.walk_mps = x,
                            "loco_run_mps" => l.run_mps = x,
                            "loco_sprint_mps" => l.sprint_mps = x,
                            "loco_catchup" => l.catchup = x,
                            "loco_converge_gain" => l.converge_gain = x,
                            "loco_converge_base_m" => l.converge_base_m = x,
                            _ => l.sprint_rate_max = x,
                        }
                    }
                }
                ("coop", "player_dead_reckoning") => cfg.coop_player.dead_reckoning = b(),
                ("coop", key @ ("player_predict_ms" | "player_blend_ms" | "player_ping_lead" | "player_send_hz")) => {
                    // Not a number: the default stays; too big: the nearest end (clamped below).
                    if let Ok(n) = v.trim().parse::<u32>() {
                        let p = &mut cfg.coop_player;
                        match key {
                            "player_predict_ms" => p.predict_ms = n.min(u32::from(u16::MAX)) as u16,
                            "player_blend_ms" => p.blend_ms = n.min(u32::from(u16::MAX)) as u16,
                            "player_ping_lead" => p.ping_lead_pct = n.min(255) as u8,
                            _ => p.send_hz = n.min(255) as u8,
                        }
                    }
                }
                ("coop", "car_inputs") => cfg.coop_car_inputs.enabled = b(),
                ("coop", "car_inputs_native") => cfg.coop_car_inputs.native = b(),
                ("coop", key @ ("car_inputs_k" | "car_inputs_cap" | "car_inputs_blend" | "car_inputs_snap")) => {
                    if let Ok(x) = v.trim().parse::<f32>()
                        && x.is_finite()
                    {
                        let c = &mut cfg.coop_car_inputs;
                        match key {
                            "car_inputs_k" => c.k = x,
                            "car_inputs_cap" => c.cap_mps = x,
                            "car_inputs_blend" => c.blend = x,
                            _ => c.snap_m = x,
                        }
                    }
                }
                ("discord", "enabled") | ("settings", "discord_rpc_enabled") => {
                    cfg.discord_rpc_enabled = b();
                }
                ("discord", "app_title") | ("discord", "name") => {
                    let title = v.trim();
                    if !title.is_empty() && title.len() <= 128 {
                        cfg.discord_app_title = title.to_owned();
                    }
                }
                ("discord", "large_image") => {
                    let img = v.trim();
                    if img.len() <= 256 {
                        cfg.discord_large_image = img.to_owned();
                    }
                }
                ("discord", "large_text") => {
                    let txt = v.trim();
                    if txt.len() <= 128 {
                        cfg.discord_large_text = txt.to_owned();
                    }
                }
                ("discord", "status_display_type") => {
                    if let Ok(mode) = v.trim().parse::<u8>() {
                        cfg.discord_status_display_type = mode.min(2);
                    }
                }
                _ => {}
            }
        }
        // The 2026-12 FreeCam rework moved up/down from Space/Ctrl to E/Q (Ctrl is now slow).
        if freecam_layout < 2 && cfg.freecam_up_vk == 0x20 && cfg.freecam_down_vk == 0x11 {
            cfg.freecam_up_vk = 0x45;
            cfg.freecam_down_vk = 0x51;
        }
        cfg.coop_traffic_sticky = cfg.coop_traffic_sticky.clamped();
        cfg.coop_loco = cfg.coop_loco.clamped();
        cfg.coop_player = cfg.coop_player.clamped();
        cfg.coop_car_inputs = cfg.coop_car_inputs.clamped();
        cfg
    }

    /// The `[coop] traffic_sticky_*` and `traffic_looks` lines of the ini.
    fn format_traffic_sticky_ini(&self) -> String {
        let s = self.coop_traffic_sticky.clamped();
        format!(
            "traffic_sticky_keep_m = {}\n\
             traffic_sticky_car_hyst_m = {}\n\
             traffic_sticky_car_hyst_pct = {}\n\
             traffic_sticky_parked_bonus_m = {}\n\
             traffic_sticky_car_dwell_ms = {}\n\
             traffic_sticky_ped_hyst_m = {}\n\
             traffic_sticky_ped_dwell_ms = {}\n\
             traffic_sticky_key_grace_ms = {}\n\
             traffic_looks = {}\n",
            s.keep_m,
            s.car_hyst_m,
            s.car_hyst_pct,
            s.parked_bonus_m,
            s.car_dwell_ms,
            s.ped_hyst_m,
            s.ped_dwell_ms,
            s.key_grace_ms,
            s.look_policy.name(),
        )
    }

    /// The `[coop] player_*` and `car_inputs*` lines of the ini.
    fn format_coop_drawing_ini(&self) -> String {
        let p = self.coop_player.clamped();
        let c = self.coop_car_inputs.clamped();
        let b = |v: bool| if v { "true" } else { "false" };
        format!(
            "player_dead_reckoning = {}\n\
             player_predict_ms = {}\n\
             player_blend_ms = {}\n\
             player_ping_lead = {}\n\
             player_send_hz = {}\n\
             car_inputs = {}\n\
             car_inputs_k = {}\n\
             car_inputs_cap = {}\n\
             car_inputs_blend = {}\n\
             car_inputs_snap = {}\n\
             car_inputs_native = {}\n",
            b(p.dead_reckoning),
            p.predict_ms,
            p.blend_ms,
            p.ping_lead_pct,
            p.send_hz,
            b(c.enabled),
            c.k,
            c.cap_mps,
            c.blend,
            c.snap_m,
            b(c.native),
        )
    }

    /// The `[coop] loco*` lines of the ini.
    fn format_loco_ini(&self) -> String {
        let l = self.coop_loco.clamped();
        let b = |v: bool| if v { "true" } else { "false" };
        format!(
            "loco = {}\n\
             loco_lead_ms = {}\n\
             loco_lead_speed_ms = {}\n\
             loco_horizon_s = {}\n\
             loco_horizon_min_m = {}\n\
             loco_renew_m = {}\n\
             loco_renew_deg = {}\n\
             loco_min_frames = {}\n\
             loco_turn_deg = {}\n\
             loco_snap_m = {}\n\
             loco_stuck_frames = {}\n\
             loco_orders_per_frame = {}\n\
             loco_walk_mps = {}\n\
             loco_run_mps = {}\n\
             loco_sprint_mps = {}\n\
             loco_catchup = {}\n\
             loco_converge_gain = {}\n\
             loco_converge_base_m = {}\n\
             loco_sprint_rate_max = {}\n\
             loco_game_blend = {}\n",
            b(l.enabled),
            l.lead_ms,
            l.lead_speed_ms,
            l.horizon_s,
            l.horizon_min_m,
            l.renew_m,
            l.renew_deg,
            l.min_frames,
            l.turn_deg,
            l.snap_m,
            l.stuck_frames,
            l.orders_per_frame,
            l.walk_mps,
            l.run_mps,
            l.sprint_mps,
            l.catchup,
            l.converge_gain,
            l.converge_base_m,
            l.sprint_rate_max,
            b(l.game_blend),
        )
    }

    pub fn format_ini(&self) -> String {
        let b = |v: bool| if v { "true" } else { "false" };
        format!(
            "; GotTwoApples — Native DirectX 12 Overlay Configuration\n\
             [settings]\n\
             sync_with_config_at_intervals = {}\n\
             open_key = {}\n\
             menuPosX = {:.4}\n\
             menuPosY = {:.4}\n\
             Titlebox_Globe = {}\n\
             centre_title = {}\n\
             centre_options = {}\n\
             centre_breaks = {}\n\
             mouse_support = {}\n\
             category_banners = {}\n\
             show_previews = {}\n\
             quick_hotkeys = {}\n\
             keep_spawned_vehicles = {}\n\
             spawn_inside_vehicle = {}\n\
             proxy_log_enabled = {}\n\
             modern_ui = {}\n\n\
             [colours]\n\
             gradients = {}\n\
             rainbow_mode = {}\n\
             thin_line_over_footer = {}\n\
             titlebox_R = {}\n\
             titlebox_G = {}\n\
             titlebox_B = {}\n\
             titlebox_A = {}\n\
             BG_R = {}\n\
             BG_G = {}\n\
             BG_B = {}\n\
             BG_A = {}\n\
             titletext_R = {}\n\
             titletext_G = {}\n\
             titletext_B = {}\n\
             titletext_A = {}\n\
             optiontext_R = {}\n\
             optiontext_G = {}\n\
             optiontext_B = {}\n\
             optiontext_A = {}\n\
             selectedtext_R = {}\n\
             selectedtext_G = {}\n\
             selectedtext_B = {}\n\
             selectedtext_A = {}\n\
             optionbreaks_R = {}\n\
             optionbreaks_G = {}\n\
             optionbreaks_B = {}\n\
             optionbreaks_A = {}\n\
             optioncount_R = {}\n\
             optioncount_G = {}\n\
             optioncount_B = {}\n\
             optioncount_A = {}\n\
             selectionhi_R = {}\n\
             selectionhi_G = {}\n\
             selectionhi_B = {}\n\
             selectionhi_A = {}\n\
             accent_R = {}\n\
             accent_G = {}\n\
             accent_B = {}\n\n\
             [fonts]\n\
             title = {}\n\
             options = {}\n\
             selection = {}\n\
             breaks = {}\n\n\
             [hud]\n\
             display_fps = {}\n\
             display_telemetry = {}\n\
             display_clock = {}\n\
             display_analogue_clock = {}\n\
             display_speedo = {}\n\
             speedo_kph = {}\n\
             display_compass = {}\n\
             display_xyzh = {}\n\
             clock_24h = {}\n\
             cinematic_bars = {}\n\
             crosshair_style = {}\n\
             show_notifications = {}\n\
             startup_toast = {}\n\
             show_instructional = {}\n\
             show_description_bar = {}\n\
             profiler = {}\n\
             profiler_on_screen = {}\n\n\
             [freecam]\n\
             forward = {}\n\
             backward = {}\n\
             left = {}\n\
             right = {}\n\
             up = {}\n\
             down = {}\n\
             turbo = {}\n\
             toggle = {}\n\
             grapple = {}\n\
             layout = 2\n\n\
             [world]\n\
             disable_all_npcs = {}\n\
             disable_all_traffic = {}\n\
             ped_density = {:.2}\n\
             veh_density = {:.2}\n\
             reveal_full_map = {}\n\n\
             [weapons]\n\
             gravity_gun_dist = {:.1}\n\
             gravity_gun_force = {:.1}\n\
             gravity_gun_include_props = {}\n\
             car_launch_speed = {:.1}\n\
             car_launch_random = {}\n\n\
             [player]\n\
             permanent_skin_enabled = {}\n\
             permanent_skin_hash64 = 0x{:016X}\n\n\
             [vehicle]\n\
             disable_clone_key = {}\n\n\
             [plugins]\n\
             enabled = {}\n\n\
             [controls]\n\
             controller_glyphs = {}\n\n\
             [startup_preset]\n\
             auto_apply = {}\n\n\
             [ui]\n\
             language = {}\n\n\
             [gameplay]\n\
             keep_weapons_on_model_change = {}\n\
             npc_animal_attack_hotkey = {}\n\
             animal_jump = {}\n\
             super_run_mult = {:.2}\n\
             super_jump_mult = {:.2}\n\n\
             [camera]\n\
             freecam_mouse_look = {}\n\
             freecam_mouse_sens = {:.1}\n\
             photo_mode_unrestricted = {}\n\n\
             [coop]\n\
             player_name = {}\n\
             last_peer = {}\n\
             last_server = {}\n\
             port = {}\n\
             use_tunnel = {}\n\
             share_traffic = {}\n\
             player_blips = {}\n\
             sync_radio = {}\n\
             sync_aim = {}\n\
             sync_fire = {}\n\
             sync_jump = {}\n\
             server_hud = {}\n\
             traffic_debug = {}\n\
             traffic_debug_markers = {}\n\
             traffic_copy_pop = {}\n\
             traffic_skip_pop = {}\n\
             traffic_radius = {}\n\
             traffic_show_cars = {}\n\
             traffic_show_peds = {}\n\
             traffic_cars = {}\n\
             traffic_peds = {}\n\
             traffic_hz = {}\n\
             traffic_update_hz = {}\n\
             traffic_grace_ms = {}\n\
             traffic_hits = {}\n\
             traffic_fade_ms = {}\n\
             wanted_share_m = {}\n\
             life_events = {}\n\
             {}\n\
             [discord]\n\
             enabled = {}\n\
             app_title = {}\n\
             large_image = {}\n\
             large_text = {}\n\
             status_display_type = {}\n",
            b(self.sync_with_config),
            self.open_key_vk,
            self.menu_pos_x,
            self.menu_pos_y,
            b(self.titlebox_globe),
            b(self.centre_title),
            b(self.centre_options),
            b(self.centre_breaks),
            b(self.mouse_support),
            b(self.category_banners),
            b(self.show_previews),
            b(self.quick_hotkeys),
            b(self.keep_spawned_vehicles),
            b(self.spawn_inside_vehicle),
            b(self.proxy_log_enabled),
            b(self.modern_ui),
            b(self.gradients),
            b(self.rainbow_mode),
            b(self.thin_line_over_footer),
            self.titlebox.r,
            self.titlebox.g,
            self.titlebox.b,
            self.titlebox.a,
            self.bg.r,
            self.bg.g,
            self.bg.b,
            self.bg.a,
            self.titletext.r,
            self.titletext.g,
            self.titletext.b,
            self.titletext.a,
            self.optiontext.r,
            self.optiontext.g,
            self.optiontext.b,
            self.optiontext.a,
            self.selectedtext.r,
            self.selectedtext.g,
            self.selectedtext.b,
            self.selectedtext.a,
            self.optionbreaks.r,
            self.optionbreaks.g,
            self.optionbreaks.b,
            self.optionbreaks.a,
            self.optioncount.r,
            self.optioncount.g,
            self.optioncount.b,
            self.optioncount.a,
            self.selectionhi.r,
            self.selectionhi.g,
            self.selectionhi.b,
            self.selectionhi.a,
            self.accent.r,
            self.accent.g,
            self.accent.b,
            self.font_title as u8,
            self.font_options as u8,
            self.font_selection as u8,
            self.font_breaks as u8,
            b(self.display_fps),
            b(self.display_telemetry),
            b(self.display_clock),
            b(self.display_analogue_clock),
            b(self.display_speedo),
            b(self.speedo_kph),
            b(self.display_compass),
            b(self.display_xyzh),
            b(self.clock_24h),
            b(false), // Never persist cinematic letterbox bars across restarts!
            self.crosshair_style,
            b(self.show_notifications),
            b(self.startup_toast),
            b(self.show_instructional),
            b(self.show_description_bar),
            b(self.profiler),
            b(self.profiler_on_screen),
            vk_name(self.freecam_fwd_vk),
            vk_name(self.freecam_back_vk),
            vk_name(self.freecam_left_vk),
            vk_name(self.freecam_right_vk),
            vk_name(self.freecam_up_vk),
            vk_name(self.freecam_down_vk),
            vk_name(self.freecam_turbo_vk),
            vk_name(self.freecam_toggle_vk),
            vk_name(self.freecam_grapple_vk),
            b(self.disable_all_npcs),
            b(self.disable_all_traffic),
            self.ped_density.clamp(0.0, 3.0),
            self.veh_density.clamp(0.0, 3.0),
            b(self.reveal_full_map),
            self.gravity_gun_dist.clamp(4.0, 25.0),
            self.gravity_gun_force.clamp(25.0, 150.0),
            b(self.gravity_gun_include_props),
            self.car_launch_speed.clamp(40.0, 150.0),
            b(self.car_launch_random),
            b(self.permanent_skin_enabled),
            self.permanent_skin_hash64,
            b(self.disable_clone_key),
            b(self.plugins_enabled),
            self.controller_glyphs_ini(),
            b(self.startup_preset_auto_apply),
            if self.language.trim().is_empty() { "en" } else { self.language.trim() },
            b(self.keep_weapons_on_model_change),
            b(self.npc_animal_attack_hotkey),
            b(self.animal_jump),
            self.super_run_mult.clamp(1.0, 5.0),
            self.super_jump_mult.clamp(1.0, 5.0),
            b(self.freecam_mouse_look),
            self.freecam_mouse_sens.clamp(0.2, 3.0),
            b(self.photo_mode_unrestricted),
            if self.coop_player_name.trim().is_empty() { "Player" } else { self.coop_player_name.trim() },
            if self.coop_last_peer.trim().is_empty() { "[::1]:7788" } else { self.coop_last_peer.trim() },
            self.coop_last_server.trim(),
            if self.coop_port < 1024 { 7788 } else { self.coop_port },
            b(self.coop_use_tunnel),
            b(self.coop_share_traffic),
            b(self.coop_player_blips),
            b(self.coop_sync_radio),
            b(self.coop_sync_aim),
            b(self.coop_sync_fire),
            b(self.coop_sync_jump),
            b(self.coop_server_hud),
            b(self.coop_traffic_debug),
            b(self.coop_traffic_debug_markers),
            self.coop_traffic_copy_pop.min(15),
            format_pop_list(self.coop_traffic_skip_pop),
            self.coop_traffic_radius,
            self.coop_traffic_show_cars,
            self.coop_traffic_show_peds,
            self.coop_traffic_cars,
            self.coop_traffic_peds,
            self.coop_traffic_hz,
            self.coop_traffic_update_hz,
            self.coop_traffic_grace_ms,
            b(self.coop_traffic_hits),
            self.coop_traffic_fade_ms.min(crate::coop::traffic::MAX_FADE_MS as u16),
            self.coop_wanted_share_m.min(crate::coop::ShareTuning::MAX_WANTED_M),
            b(self.coop_life_events),
            format!("{}{}{}", self.format_traffic_sticky_ini(), self.format_coop_drawing_ini(), self.format_loco_ini()),
            b(self.discord_rpc_enabled),
            if self.discord_app_title.trim().is_empty() {
                "Claude Theft Auto"
            } else {
                self.discord_app_title.trim()
            },
            self.discord_large_image.trim(),
            if self.discord_large_text.trim().is_empty() {
                "Claude Theft Auto"
            } else {
                self.discord_large_text.trim()
            },
            self.discord_status_display_type.min(2),
        )
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(CONFIG_FILE_NAME);
        std::fs::write(&path, self.format_ini())?;
        let _ = std::fs::remove_file(dir.join(LEGACY_TIDES_CONFIG_FILE_NAME));
        let _ = std::fs::remove_file(dir.join(LEGACY_CONFIG_FILE_NAME));
        Ok(path)
    }
}

/// Persisted startup preset (`GotTwoApples/startup_preset.ini`) for one-click & automatic boot
/// restoration of RAM/performance settings (LOD scale, population densities, weather/time locks,
/// FOV/vision) and safe trainer cheats. Strictly excludes Chaos Randomizer, Zombie Mode, and FreeCam.
#[derive(Clone, Debug, PartialEq)]
pub struct StartupPreset {
    // RAM / Performance / World
    pub lod_scale: f32,
    pub ped_density: f32,
    pub veh_density: f32,
    pub disable_all_traffic: bool,
    pub disable_all_npcs: bool,
    pub weather_locked: bool,
    pub weather_id: i32,
    pub time_paused: bool,
    pub time_hour: i32,
    pub time_minute: i32,
    pub cam_fov_deg: f32,
    pub vision_preset: usize,
    // Safe Cheats
    pub player_invincible: bool,
    pub player_never_wanted: bool,
    pub player_inf_stamina: bool,
    pub player_no_ragdoll: bool,
    pub disable_clone_key: bool,
    pub disable_veh_tracker: bool,
    pub wep_inf_ammo: bool,
    pub wep_no_reload: bool,
    pub veh_invincible: bool,
    pub player_super_run: bool,
    pub player_super_jump: bool,
    pub player_scale: f32,
    pub body_height_cm: u32,
    pub rel_locked: bool,
    pub temp_locked: bool,
    pub temp_target_idx: u8,
    pub temp_raw_score: f32,
    pub reveal_full_map: bool,
}

impl Default for StartupPreset {
    fn default() -> Self {
        Self {
            lod_scale: 1.0,
            ped_density: 1.0,
            veh_density: 1.0,
            disable_all_traffic: false,
            disable_all_npcs: false,
            weather_locked: false,
            weather_id: -1,
            time_paused: false,
            time_hour: -1,
            time_minute: 0,
            cam_fov_deg: 0.0,
            vision_preset: 0,
            player_invincible: false,
            player_never_wanted: false,
            player_inf_stamina: false,
            player_no_ragdoll: false,
            disable_clone_key: false,
            disable_veh_tracker: false,
            wep_inf_ammo: false,
            wep_no_reload: false,
            veh_invincible: false,
            player_super_run: false,
            player_super_jump: false,
            player_scale: 1.0,
            body_height_cm: 180,
            rel_locked: false,
            temp_locked: false,
            temp_target_idx: 0,
            temp_raw_score: 0.0,
            reveal_full_map: false,
        }
    }
}

impl StartupPreset {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("startup_preset.ini")
    }

    pub fn exists(dir: &Path) -> bool {
        Self::path(dir).is_file()
    }

    pub fn load(dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(Self::path(dir)).ok()?;
        Some(Self::parse_ini(&text))
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<PathBuf> {
        let _ = std::fs::create_dir_all(dir);
        let path = Self::path(dir);
        std::fs::write(&path, self.format_ini())?;
        Ok(path)
    }

    pub fn clear(dir: &Path) -> bool {
        let p = Self::path(dir);
        if p.is_file() {
            std::fs::remove_file(p).is_ok()
        } else {
            false
        }
    }

    pub fn parse_ini(text: &str) -> Self {
        let mut p = Self::default();
        let mut section = String::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(s) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                section = s.trim().to_ascii_lowercase();
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            let b = || matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on");
            let f = |lo: f32, hi: f32| {
                v.parse::<f32>()
                    .ok()
                    .filter(|val| val.is_finite())
                    .map(|val| val.clamp(lo, hi))
            };
            match (section.as_str(), k.as_str()) {
                ("performance", "lod_scale") | ("", "lod_scale") => {
                    if let Some(val) = f(0.10, 3.00) {
                        p.lod_scale = val;
                    }
                }
                ("performance", "ped_density") | ("", "ped_density") => {
                    if let Some(val) = f(0.0, 3.0) {
                        p.ped_density = val;
                    }
                }
                ("performance", "veh_density") | ("", "veh_density") => {
                    if let Some(val) = f(0.0, 3.0) {
                        p.veh_density = val;
                    }
                }
                ("performance", "disable_all_traffic") => p.disable_all_traffic = b(),
                ("performance", "disable_all_npcs") => p.disable_all_npcs = b(),
                ("performance", "weather_locked") => p.weather_locked = b(),
                ("performance", "weather_id") => {
                    if let Ok(val) = v.parse::<i32>() {
                        p.weather_id = val.clamp(-1, 95);
                    }
                }
                ("performance", "time_paused") => p.time_paused = b(),
                ("performance", "time_hour") => {
                    if let Ok(val) = v.parse::<i32>() {
                        p.time_hour = val.clamp(-1, 23);
                    }
                }
                ("performance", "time_minute") => {
                    if let Ok(val) = v.parse::<i32>() {
                        p.time_minute = val.clamp(0, 59);
                    }
                }
                ("performance", "cam_fov_deg") => {
                    if let Some(val) = f(0.0, 115.0) {
                        p.cam_fov_deg = if val < 10.0 { 0.0 } else { val.clamp(35.0, 115.0) };
                    }
                }
                ("performance", "vision_preset") => {
                    if let Ok(val) = v.parse::<usize>() {
                        p.vision_preset = val.min(15);
                    }
                }
                ("cheats", "player_invincible") => p.player_invincible = b(),
                ("cheats", "player_never_wanted") => p.player_never_wanted = b(),
                ("cheats", "player_inf_stamina") => p.player_inf_stamina = b(),
                ("cheats", "player_no_ragdoll") => p.player_no_ragdoll = b(),
                ("cheats", "disable_clone_key") => p.disable_clone_key = b(),
                ("cheats", "disable_veh_tracker") => p.disable_veh_tracker = b(),
                ("cheats", "wep_inf_ammo") => p.wep_inf_ammo = b(),
                ("cheats", "wep_no_reload") => p.wep_no_reload = b(),
                ("cheats", "veh_invincible") => p.veh_invincible = b(),
                ("cheats", "player_super_run") => p.player_super_run = b(),
                ("cheats", "player_super_jump") => p.player_super_jump = b(),
                ("cheats", "player_scale") => {
                    if let Some(val) = f(0.45, 2.00) {
                        p.player_scale = val;
                    }
                }
                ("cheats", "body_height_cm") => {
                    if let Ok(val) = v.parse::<u32>() {
                        p.body_height_cm = val.clamp(120, 240);
                    }
                }
                ("cheats", "rel_locked") => p.rel_locked = b(),
                ("cheats", "temp_locked") => p.temp_locked = b(),
                ("cheats", "temp_target_idx") => {
                    if let Ok(val) = v.parse::<u8>() {
                        p.temp_target_idx = val.min(2);
                    }
                }
                ("cheats", "temp_raw_score") => {
                    if let Some(val) = f(-1000.0, 1000.0) {
                        p.temp_raw_score = val;
                    }
                }
                ("performance", "reveal_full_map") | ("cheats", "reveal_full_map") => {
                    p.reveal_full_map = b();
                }
                _ => {}
            }
        }
        p
    }

    pub fn format_ini(&self) -> String {
        let b = |v: bool| if v { "true" } else { "false" };
        format!(
            "# GotTwoApples Startup Preset (auto-applied on boot when [startup_preset] auto_apply = true)\n\
             # Chaos Randomizer, Zombie Mode, and FreeCam are intentionally excluded for boot safety.\n\n\
             [performance]\n\
             lod_scale = {:.2}\n\
             ped_density = {:.2}\n\
             veh_density = {:.2}\n\
             disable_all_traffic = {}\n\
             disable_all_npcs = {}\n\
             weather_locked = {}\n\
             weather_id = {}\n\
             time_paused = {}\n\
             time_hour = {}\n\
             time_minute = {}\n\
             cam_fov_deg = {:.1}\n\
             vision_preset = {}\n\n\
             [cheats]\n\
             player_invincible = {}\n\
             player_never_wanted = {}\n\
             player_inf_stamina = {}\n\
             player_no_ragdoll = {}\n\
             disable_clone_key = {}\n\
             disable_veh_tracker = {}\n\
             wep_inf_ammo = {}\n\
             wep_no_reload = {}\n\
             veh_invincible = {}\n\
             player_super_run = {}\n\
             player_super_jump = {}\n\
             player_scale = {:.2}\n\
             body_height_cm = {}\n\
             rel_locked = {}\n\
             temp_locked = {}\n\
             temp_target_idx = {}\n\
             temp_raw_score = {:.2}\n\
             reveal_full_map = {}\n",
            self.lod_scale.clamp(0.10, 3.00),
            self.ped_density.clamp(0.0, 3.0),
            self.veh_density.clamp(0.0, 3.0),
            b(self.disable_all_traffic),
            b(self.disable_all_npcs),
            b(self.weather_locked),
            self.weather_id.clamp(-1, 95),
            b(self.time_paused),
            self.time_hour.clamp(-1, 23),
            self.time_minute.clamp(0, 59),
            self.cam_fov_deg.clamp(0.0, 115.0),
            self.vision_preset.min(15),
            b(self.player_invincible),
            b(self.player_never_wanted),
            b(self.player_inf_stamina),
            b(self.player_no_ragdoll),
            b(self.disable_clone_key),
            b(self.disable_veh_tracker),
            b(self.wep_inf_ammo),
            b(self.wep_no_reload),
            b(self.veh_invincible),
            b(self.player_super_run),
            b(self.player_super_jump),
            self.player_scale.clamp(0.45, 2.00),
            self.body_height_cm.clamp(120, 240),
            b(self.rel_locked),
            b(self.temp_locked),
            self.temp_target_idx.min(2),
            self.temp_raw_score.clamp(-1000.0, 1000.0),
            b(self.reveal_full_map),
        )
    }
}

fn parse_u8(v: &str, out: &mut u8) {
    if let Ok(n) = v.parse::<u8>() {
        *out = n;
    }
}

use std::sync::{Mutex, OnceLock};

static DEFAULT_STUFF_DIR: OnceLock<PathBuf> = OnceLock::new();
static MIGRATION_LOG: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn record_migration(msg: String) {
    let lock = MIGRATION_LOG.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut list) = lock.lock()
        && !list.contains(&msg)
    {
        tracing::info!("[GotTwoApples] {msg}");
        list.push(msg);
    }
}

/// Drains any one-time migration notes recorded during first-start folder/ini migration so
/// `GotTwoApples.log` can report them once after the log file is opened.
pub fn take_migration_log() -> Vec<String> {
    let Some(lock) = MIGRATION_LOG.get() else {
        return Vec::new();
    };
    lock.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
}

/// The trainer's data folder, beside `dxgi.dll`.
pub const STUFF_DIR_NAME: &str = "GotTwoApples";
/// Previous folder name before the GotTwoApples rename; moved to [`STUFF_DIR_NAME`] on first start.
pub const LEGACY_TIDES_STUFF_DIR_NAME: &str = "TidesTrainer";
/// Upstream folder name used before the rename; moved to [`STUFF_DIR_NAME`] on first start.
pub const LEGACY_STUFF_DIR_NAME: &str = "menyooStuff";
/// The settings file inside the data folder.
pub const CONFIG_FILE_NAME: &str = "GotTwoApples.ini";
/// Previous settings file name before the GotTwoApples rename; renamed/read if the new one is missing.
pub const LEGACY_TIDES_CONFIG_FILE_NAME: &str = "TidesTrainer.ini";
/// Upstream settings file name used before the rename; read if newer ones are missing.
pub const LEGACY_CONFIG_FILE_NAME: &str = "menyooConfig.ini";

/// Migrates a legacy `TidesTrainer.ini` inside `dir` to `GotTwoApples.ini` when the new file does
/// not exist yet.
fn migrate_ini_in(dir: &Path) {
    let new_ini = dir.join(CONFIG_FILE_NAME);
    if new_ini.exists() {
        return;
    }
    let old_ini = dir.join(LEGACY_TIDES_CONFIG_FILE_NAME);
    if old_ini.is_file() && std::fs::rename(&old_ini, &new_ini).is_ok() {
        record_migration(format!(
            "Migrated config {} -> {} in {}",
            LEGACY_TIDES_CONFIG_FILE_NAME,
            CONFIG_FILE_NAME,
            dir.display()
        ));
    }
}

/// The data folder inside `parent`. On first start, an existing `TidesTrainer` (or older
/// `menyooStuff`) folder is renamed to `GotTwoApples`, and an existing `TidesTrainer.ini` inside
/// is renamed to `GotTwoApples.ini`. If a rename fails, the old folder is used as it is.
pub fn stuff_dir_in(parent: &Path) -> PathBuf {
    let dir = parent.join(STUFF_DIR_NAME);
    if dir.exists() {
        migrate_ini_in(&dir);
        return dir;
    }
    for legacy_name in [LEGACY_TIDES_STUFF_DIR_NAME, LEGACY_STUFF_DIR_NAME] {
        let legacy = parent.join(legacy_name);
        if legacy.is_dir() {
            match std::fs::rename(&legacy, &dir) {
                Ok(()) => {
                    record_migration(format!(
                        "Migrated folder {} -> {} in {}",
                        legacy_name,
                        STUFF_DIR_NAME,
                        parent.display()
                    ));
                    migrate_ini_in(&dir);
                    return dir;
                }
                Err(_) => {
                    migrate_ini_in(&legacy);
                    return legacy;
                }
            }
        }
    }
    dir
}

/// Sets a fallback `GotTwoApples` directory (e.g. beside a loaded proxy DLL) used when
/// `MENYOO_DX12_DIR` / `MENYOO_DX12_DATA_DIR` are unset.
pub fn set_default_stuff_dir(dir: PathBuf) {
    let _ = DEFAULT_STUFF_DIR.set(dir);
}

/// Resolves the `GotTwoApples` directory beside the configured data dir, proxy DLL, or exe.
pub fn resolve_stuff_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MENYOO_DX12_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(data) = std::env::var_os("MENYOO_DX12_DATA_DIR").filter(|v| !v.is_empty()) {
        return stuff_dir_in(Path::new(&data));
    }
    if let Some(dir) = DEFAULT_STUFF_DIR.get() {
        return dir.clone();
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(stuff_dir_in))
        .unwrap_or_else(|| PathBuf::from(STUFF_DIR_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn population_and_proxy_log_round_trip() {
        let mut cfg = MenyooConfig::default();
        assert!(!cfg.disable_all_npcs);
        assert!(!cfg.disable_all_traffic);
        assert!((cfg.ped_density - 1.0).abs() < 1e-6);
        assert!((cfg.veh_density - 1.0).abs() < 1e-6);
        assert!(cfg.proxy_log_enabled);

        cfg.disable_all_npcs = true;
        cfg.disable_all_traffic = true;
        cfg.ped_density = 2.75;
        cfg.veh_density = 0.25;
        cfg.proxy_log_enabled = false;

        let ini = cfg.format_ini();
        let parsed = MenyooConfig::parse_ini(&ini);
        assert!(parsed.disable_all_npcs);
        assert!(parsed.disable_all_traffic);
        assert!((parsed.ped_density - 2.75).abs() < 1e-3);
        assert!((parsed.veh_density - 0.25).abs() < 1e-3);
        assert!(!parsed.proxy_log_enabled);
    }

    #[test]
    fn population_density_clamps_safely() {
        let ini = "[world]\nped_density = 99.5\nveh_density = -4.2\n";
        let parsed = MenyooConfig::parse_ini(ini);
        assert!((parsed.ped_density - 3.0).abs() < 1e-6);
        assert!((parsed.veh_density - 0.0).abs() < 1e-6);
    }

    #[test]
    fn wave2_weapon_settings_round_trip_and_clamp() {
        let mut cfg = MenyooConfig::default();
        assert!(cfg.modern_ui);
        cfg.modern_ui = false;
        cfg.gravity_gun_dist = 14.0;
        cfg.gravity_gun_force = 110.0;
        cfg.gravity_gun_include_props = false;
        cfg.car_launch_speed = 125.0;
        cfg.car_launch_random = false;

        let parsed = MenyooConfig::parse_ini(&cfg.format_ini());
        assert!(!parsed.modern_ui);
        assert!((parsed.gravity_gun_dist - 14.0).abs() < 1e-3);
        assert!((parsed.gravity_gun_force - 110.0).abs() < 1e-3);
        assert!(!parsed.gravity_gun_include_props);
        assert!((parsed.car_launch_speed - 125.0).abs() < 1e-3);
        assert!(!parsed.car_launch_random);

        let clamped = MenyooConfig::parse_ini(
            "[weapons]\ngravity_gun_dist = 999.0\ngravity_gun_force = 1.0\ncar_launch_speed = -50.0\n",
        );
        assert!((clamped.gravity_gun_dist - 25.0).abs() < 1e-6);
        assert!((clamped.gravity_gun_force - 25.0).abs() < 1e-6);
        assert!((clamped.car_launch_speed - 40.0).abs() < 1e-6);
    }

    #[test]
    fn permanent_skin_round_trip() {
        let mut cfg = MenyooConfig::default();
        assert!(!cfg.permanent_skin_enabled);
        assert_eq!(cfg.permanent_skin_hash64, 0);

        cfg.permanent_skin_enabled = true;
        cfg.permanent_skin_hash64 = 0x1234_5678_9ABC_DEF0;
        cfg.disable_clone_key = true;
        assert!(cfg.startup_toast);
        assert!(cfg.plugins_enabled);
        cfg.startup_toast = false;
        cfg.plugins_enabled = false;
        let parsed = MenyooConfig::parse_ini(&cfg.format_ini());
        assert!(parsed.permanent_skin_enabled);
        assert_eq!(parsed.permanent_skin_hash64, 0x1234_5678_9ABC_DEF0);
        assert!(parsed.disable_clone_key);
        assert!(!parsed.startup_toast);
        assert!(!parsed.plugins_enabled);
    }

    #[test]
    fn share_traffic_settings_round_trip() {
        let cfg = MenyooConfig::default();
        assert!(cfg.coop_share_traffic, "on by default");
        assert_eq!((cfg.coop_traffic_copy_pop, cfg.coop_traffic_skip_pop), (6, 1 << 8));
        let parsed = MenyooConfig::parse_ini(&cfg.format_ini());
        assert!(parsed.coop_share_traffic);
        assert_eq!(parsed.coop_traffic_copy_pop, 6);
        assert_eq!(parsed.coop_traffic_skip_pop, 1 << 8);
        let mut off = cfg.clone();
        off.coop_share_traffic = false;
        off.coop_traffic_copy_pop = 0;
        off.coop_traffic_skip_pop = (1 << 8) | (1 << 7);
        let ini = off.format_ini();
        assert!(
            ini.contains("share_traffic = false")
                && ini.contains("traffic_copy_pop = 0")
                && ini.contains("traffic_skip_pop = 7, 8"),
            "{ini}"
        );
        let parsed = MenyooConfig::parse_ini(&ini);
        assert!(!parsed.coop_share_traffic);
        assert_eq!(parsed.coop_traffic_copy_pop, 0);
        assert_eq!(parsed.coop_traffic_skip_pop, (1 << 8) | (1 << 7));
        // An empty list shares every value; a bad one keeps the default; old files keep it on.
        let none = MenyooConfig::parse_ini("[coop]\ntraffic_skip_pop =\ntraffic_copy_pop = 99\n");
        assert_eq!((none.coop_traffic_skip_pop, none.coop_traffic_copy_pop), (0, 6));
        let bad = MenyooConfig::parse_ini("[coop]\ntraffic_skip_pop = 8, x\n");
        assert_eq!(bad.coop_traffic_skip_pop, 1 << 8);
        assert!(MenyooConfig::parse_ini("[coop]\nport = 7788\n").coop_share_traffic);
    }

    #[test]
    fn server_hud_and_traffic_sticky_settings_round_trip_and_clamp() {
        use crate::coop::traffic::{LookPolicy, StickySettings};
        let cfg = MenyooConfig::default();
        assert!(cfg.coop_server_hud, "server_hud on by default");
        assert!(!cfg.coop_traffic_debug, "traffic_debug off by default");
        assert!(!cfg.coop_traffic_debug_markers, "traffic_debug_markers off by default");
        assert_eq!(cfg.coop_traffic_sticky, StickySettings::DEFAULT);
        let ini = cfg.format_ini();
        for key in [
            "server_hud = true",
            "traffic_debug = false",
            "traffic_debug_markers = false",
            "traffic_sticky_keep_m = 140",
            "traffic_sticky_car_hyst_m = 35",
            "traffic_sticky_car_hyst_pct = 0.15",
            "traffic_sticky_parked_bonus_m = 25",
            "traffic_sticky_car_dwell_ms = 6000",
            "traffic_sticky_ped_hyst_m = 20",
            "traffic_sticky_ped_dwell_ms = 4000",
            "traffic_sticky_key_grace_ms = 6000",
            "traffic_looks = non_default",
        ] {
            assert!(ini.contains(&format!("\n{key}\n")), "{key} missing from:\n{ini}");
        }
        assert_eq!(MenyooConfig::parse_ini(&ini).coop_traffic_sticky, StickySettings::DEFAULT);
        assert!(MenyooConfig::parse_ini(&ini).coop_server_hud);

        let mut custom = cfg.clone();
        custom.coop_server_hud = false;
        custom.coop_traffic_debug = true;
        custom.coop_traffic_debug_markers = true;
        custom.coop_traffic_sticky = StickySettings {
            keep_m: 180.0,
            car_hyst_m: 45.0,
            car_hyst_pct: 0.25,
            parked_bonus_m: 40.0,
            car_dwell_ms: 8_000,
            ped_hyst_m: 30.0,
            ped_dwell_ms: 5_000,
            key_grace_ms: 9_000,
            look_policy: LookPolicy::All,
        };
        let back = MenyooConfig::parse_ini(&custom.format_ini());
        assert!(!back.coop_server_hud);
        assert!(back.coop_traffic_debug);
        assert!(back.coop_traffic_debug_markers);
        assert_eq!(back.coop_traffic_sticky, custom.coop_traffic_sticky);

        // Out-of-range values clamp, non-numeric / unknown values keep defaults.
        let bad = MenyooConfig::parse_ini(
            "[coop]\nserver_hud = false\ntraffic_sticky_keep_m = 999\ntraffic_sticky_car_hyst_m = nan\n\
             traffic_sticky_car_hyst_pct = 5.0\ntraffic_sticky_parked_bonus_m = -10\n\
             traffic_sticky_car_dwell_ms = 999999\ntraffic_sticky_ped_hyst_m = 500\n\
             traffic_sticky_ped_dwell_ms = bad\ntraffic_sticky_key_grace_ms = 999999\n\
             traffic_looks = unknown\n",
        );
        assert!(!bad.coop_server_hud);
        let s = bad.coop_traffic_sticky;
        assert_eq!(s.keep_m, 320.0);
        assert_eq!(s.car_hyst_m, StickySettings::DEFAULT.car_hyst_m);
        assert_eq!(s.car_hyst_pct, 0.75);
        assert_eq!(s.parked_bonus_m, 0.0);
        assert_eq!(s.car_dwell_ms, 60_000);
        assert_eq!(s.ped_hyst_m, 150.0);
        assert_eq!(s.ped_dwell_ms, StickySettings::DEFAULT.ped_dwell_ms);
        assert_eq!(s.key_grace_ms, 30_000);
        assert_eq!(s.look_policy, LookPolicy::PoliceOrNonDefault);

        // Police policy alias parses cleanly.
        let pol = MenyooConfig::parse_ini("[coop]\ntraffic_looks = police\n");
        assert_eq!(pol.coop_traffic_sticky.look_policy, LookPolicy::PoliceOnly);
    }

    #[test]
    fn player_blips_setting_round_trips_and_defaults_on() {
        let cfg = MenyooConfig::default();
        assert!(cfg.coop_player_blips, "player_blips on by default");
        let ini = cfg.format_ini();
        assert!(ini.contains("player_blips = true\n"), "{ini}");
        assert!(MenyooConfig::parse_ini(&ini).coop_player_blips);
        let mut off = cfg.clone();
        off.coop_player_blips = false;
        let ini_off = off.format_ini();
        assert!(ini_off.contains("player_blips = false\n"), "{ini_off}");
        assert!(!MenyooConfig::parse_ini(&ini_off).coop_player_blips);
        assert!(MenyooConfig::parse_ini("[coop]\nport = 7788\n").coop_player_blips);
    }

    #[test]
    fn sync_radio_setting_round_trips_and_defaults_on() {
        let cfg = MenyooConfig::default();
        assert!(cfg.coop_sync_radio, "sync_radio on by default");
        let ini = cfg.format_ini();
        assert!(ini.contains("sync_radio = true\n"), "{ini}");
        assert!(MenyooConfig::parse_ini(&ini).coop_sync_radio);
        let mut off = cfg.clone();
        off.coop_sync_radio = false;
        let ini_off = off.format_ini();
        assert!(ini_off.contains("sync_radio = false\n"), "{ini_off}");
        assert!(!MenyooConfig::parse_ini(&ini_off).coop_sync_radio);
        assert!(MenyooConfig::parse_ini("[coop]\nport = 7788\n").coop_sync_radio);
    }

    #[test]
    fn sync_aim_fire_jump_settings_round_trip_and_default_on() {
        let cfg = MenyooConfig::default();
        assert!(cfg.coop_sync_aim && cfg.coop_sync_fire && cfg.coop_sync_jump);
        let ini = cfg.format_ini();
        assert!(ini.contains("sync_aim = true\n"), "{ini}");
        assert!(ini.contains("sync_fire = true\n"), "{ini}");
        assert!(ini.contains("sync_jump = true\n"), "{ini}");
        let parsed = MenyooConfig::parse_ini(&ini);
        assert!(parsed.coop_sync_aim && parsed.coop_sync_fire && parsed.coop_sync_jump);
        let mut off = cfg.clone();
        off.coop_sync_aim = false;
        off.coop_sync_fire = false;
        off.coop_sync_jump = false;
        let ini_off = off.format_ini();
        assert!(ini_off.contains("sync_aim = false\n"), "{ini_off}");
        assert!(ini_off.contains("sync_fire = false\n"), "{ini_off}");
        assert!(ini_off.contains("sync_jump = false\n"), "{ini_off}");
        let parsed_off = MenyooConfig::parse_ini(&ini_off);
        assert!(!parsed_off.coop_sync_aim && !parsed_off.coop_sync_fire && !parsed_off.coop_sync_jump);
        let minimal = MenyooConfig::parse_ini("[coop]\nport = 7788\n");
        assert!(minimal.coop_sync_aim && minimal.coop_sync_fire && minimal.coop_sync_jump);
    }

    #[test]
    fn traffic_tuning_round_trips_and_bad_values_keep_the_defaults() {
        let cfg = MenyooConfig::default();
        assert_eq!(cfg.traffic_tuning(), crate::coop::traffic::Settings::default(), "the config's defaults are the tuned ones");
        let ini = cfg.format_ini();
        for key in [
            "traffic_radius = 320",
            "traffic_show_cars = 260",
            "traffic_show_peds = 150",
            "traffic_cars = 48",
            "traffic_peds = 24",
            "traffic_hz = 10",
            "traffic_update_hz = 20",
            "traffic_grace_ms = 4000",
            "traffic_hits = true",
        ] {
            assert!(ini.contains(key), "{key} missing from:\n{ini}");
        }
        let mut c = cfg.clone();
        (c.coop_traffic_radius, c.coop_traffic_cars, c.coop_traffic_peds, c.coop_traffic_hz, c.coop_traffic_update_hz) = (250, 48, 12, 5, 15);
        (c.coop_traffic_show_cars, c.coop_traffic_show_peds, c.coop_traffic_grace_ms, c.coop_traffic_hits) = (200, 100, 0, false);
        let t = MenyooConfig::parse_ini(&c.format_ini()).traffic_tuning();
        assert_eq!(t, c.traffic_tuning());
        assert_eq!((t.radius_m, t.show_cars_m, t.show_peds_m), (250.0, 200.0, 100.0));
        assert_eq!((t.cars, t.peds, t.set_hz, t.update_hz, t.grace_ms, t.hits), (48, 12, 5, 15, 0, false));
        let bad = MenyooConfig::parse_ini("[coop]\ntraffic_radius = 5000\ntraffic_cars = 65\ntraffic_hz = 0\ntraffic_peds = x\n");
        assert_eq!(bad.traffic_tuning(), crate::coop::traffic::Settings::default());
    }

    #[test]
    fn fade_wanted_share_and_life_events_round_trip_and_bad_values_keep_the_defaults() {
        let cfg = MenyooConfig::default();
        assert_eq!(cfg.share_tuning(), crate::coop::ShareTuning::DEFAULT);
        assert_eq!(cfg.traffic_tuning().fade_ms, crate::coop::traffic::DEFAULT_FADE_MS);
        let ini = cfg.format_ini();
        for key in ["traffic_fade_ms = 1000", "wanted_share_m = 200", "life_events = true"] {
            assert!(ini.contains(key), "{key} missing from:\n{ini}");
        }
        let mut c = cfg.clone();
        (c.coop_traffic_fade_ms, c.coop_wanted_share_m, c.coop_life_events) = (0, 350, false);
        let back = MenyooConfig::parse_ini(&c.format_ini());
        assert_eq!((back.coop_traffic_fade_ms, back.coop_wanted_share_m, back.coop_life_events), (0, 350, false));
        assert_eq!(back.traffic_tuning().fade_ms, 0, "0 = removed at once");
        assert_eq!(back.share_tuning(), crate::coop::ShareTuning { wanted_m: 350, life_events: false });
        let bad = MenyooConfig::parse_ini("[coop]\ntraffic_fade_ms = 9000\nwanted_share_m = far\nlife_events = maybe\n");
        assert_eq!((bad.coop_traffic_fade_ms, bad.coop_wanted_share_m), (1000, 200));
        let off = MenyooConfig::parse_ini("[coop]\nwanted_share_m = 0\n");
        assert_eq!(off.share_tuning().wanted_m, 0, "0 = never copied");
    }

    #[test]
    fn loco_settings_round_trip_and_bad_values_are_kept_sane() {
        use crate::coop::loco::Settings;
        let cfg = MenyooConfig::default();
        assert_eq!(cfg.coop_loco, Settings::DEFAULT);
        let ini = cfg.format_ini();
        for key in [
            "loco = true",
            "loco_lead_ms = 120",
            "loco_lead_speed_ms = 25",
            "loco_horizon_s = 2",
            "loco_horizon_min_m = 8",
            "loco_renew_m = 1.5",
            "loco_renew_deg = 20",
            "loco_min_frames = 8",
            "loco_turn_deg = 12",
            "loco_snap_m = 6",
            "loco_stuck_frames = 16",
            "loco_orders_per_frame = 6",
            "loco_walk_mps = 1.5",
            "loco_run_mps = 4",
            "loco_sprint_mps = 7",
            "loco_catchup = 0.6",
            "loco_converge_gain = 0.05",
            "loco_converge_base_m = 0.03",
            "loco_sprint_rate_max = 1.12",
            "loco_game_blend = true",
        ] {
            assert!(ini.contains(key), "{key} missing from:\n{ini}");
        }
        assert!(ini.contains("loco_game_blend = true\n\n[discord]"), "{ini}");
        assert_eq!(MenyooConfig::parse_ini(&ini).coop_loco, Settings::DEFAULT);
        let mut c = cfg.clone();
        c.coop_loco = Settings {
            enabled: false,
            lead_ms: 300,
            horizon_s: 2.5,
            horizon_min_m: 10.0,
            snap_m: 8.5,
            min_frames: 10,
            walk_mps: 1.25,
            converge_gain: 0.08,
            converge_base_m: 0.04,
            sprint_rate_max: 1.15,
            game_blend: false,
            ..Settings::DEFAULT
        };
        assert_eq!(MenyooConfig::parse_ini(&c.format_ini()).coop_loco, c.coop_loco);
        let bad = MenyooConfig::parse_ini(
            "[coop]\nloco_lead_ms = x\nloco_horizon_s = 99\nloco_horizon_min_m = 0\nloco_snap_m = 900\nloco_renew_m = nan\nloco_orders_per_frame = 0\nloco_run_mps = 1\nloco_converge_gain = 5\nloco_converge_base_m = -2\nloco_sprint_rate_max = 0.2\n",
        );
        let l = bad.coop_loco;
        assert_eq!((l.lead_ms, l.horizon_s, l.horizon_min_m, l.snap_m, l.renew_m, l.orders_per_frame), (120, 4.0, 3.0, 50.0, 1.5, 1));
        assert_eq!((l.converge_gain, l.converge_base_m, l.sprint_rate_max), (0.15, 0.0, 1.0));
        let hi = MenyooConfig::parse_ini("[coop]\nloco_converge_base_m = 0.9\nloco_sprint_rate_max = 2.0\n").coop_loco;
        assert_eq!((hi.converge_base_m, hi.sprint_rate_max), (0.05, 1.15));
        assert!(l.walk_mps < l.run_mps && l.run_mps < l.sprint_mps, "{l:?}");
    }

    #[test]
    fn player_tuning_round_trips_and_bad_values_are_kept_sane() {
        use crate::coop::PlayerTuning;
        let cfg = MenyooConfig::default();
        assert_eq!(cfg.coop_player, PlayerTuning::DEFAULT);
        let ini = cfg.format_ini();
        for key in ["player_dead_reckoning = true", "player_predict_ms = 250", "player_blend_ms = 120", "player_ping_lead = 100", "player_send_hz = 0"] {
            assert!(ini.contains(&format!("\n{key}\n")), "{key} missing from:\n{ini}");
        }
        assert_eq!(MenyooConfig::parse_ini(&ini).coop_player, PlayerTuning::DEFAULT);
        let mut c = cfg.clone();
        c.coop_player = PlayerTuning { dead_reckoning: false, predict_ms: 400, blend_ms: 0, ping_lead_pct: 50, send_hz: 45 };
        assert_eq!(MenyooConfig::parse_ini(&c.format_ini()).coop_player, c.coop_player);
        // Out of range: the nearest end; not a number: the default.
        let bad = MenyooConfig::parse_ini("[coop]\nplayer_predict_ms = 99999999\nplayer_blend_ms = x\nplayer_ping_lead = 300\nplayer_send_hz = 3\n");
        let p = bad.coop_player;
        assert_eq!((p.predict_ms, p.blend_ms, p.ping_lead_pct, p.send_hz), (500, 120, 100, 10));
        let fast = MenyooConfig::parse_ini("[coop]\nplayer_send_hz = 1000\n").coop_player;
        assert_eq!(fast.send_hz, gottwoapples_coop_proto::MAX_PLAYER_RATE);
    }

    #[test]
    fn car_input_settings_round_trip_and_bad_values_are_kept_sane() {
        use crate::coop::cars::InputTuning;
        let cfg = MenyooConfig::default();
        assert_eq!(cfg.coop_car_inputs, InputTuning::DEFAULT);
        let ini = cfg.format_ini();
        for key in ["car_inputs = true", "car_inputs_k = 1.5", "car_inputs_cap = 4", "car_inputs_blend = 0.3", "car_inputs_snap = 6", "car_inputs_native = false"] {
            assert!(ini.contains(&format!("\n{key}\n")), "{key} missing from:\n{ini}");
        }
        // Before the walking keys, which still end the section.
        assert!(ini.find("car_inputs_native").unwrap() < ini.find("\nloco = ").unwrap(), "{ini}");
        assert!(ini.contains("loco_game_blend = true\n\n[discord]"), "{ini}");
        assert_eq!(MenyooConfig::parse_ini(&ini).coop_car_inputs, InputTuning::DEFAULT);
        let mut c = cfg.clone();
        c.coop_car_inputs = InputTuning { enabled: false, k: 2.25, cap_mps: 6.5, blend: 0.5, snap_m: 9.0, native: true };
        assert_eq!(MenyooConfig::parse_ini(&c.format_ini()).coop_car_inputs, c.coop_car_inputs);
        let bad = MenyooConfig::parse_ini("[coop]\ncar_inputs = 0\ncar_inputs_k = x\ncar_inputs_cap = 900\ncar_inputs_blend = nan\ncar_inputs_snap = 0\n");
        let t = bad.coop_car_inputs;
        assert!(!t.enabled);
        assert_eq!((t.k, t.cap_mps, t.blend, t.snap_m), (1.5, 30.0, 0.3, 1.0));
    }

    #[test]
    fn startup_preset_and_controller_glyphs_round_trip() {
        let mut cfg = MenyooConfig::default();
        assert_eq!(cfg.controller_glyphs, 0);
        assert!(cfg.startup_preset_auto_apply);
        assert_eq!(cfg.language, "en");
        assert!(cfg.keep_weapons_on_model_change);
        assert_eq!(cfg.coop_port, 7788);
        assert!(cfg.coop_use_tunnel);
        cfg.coop_use_tunnel = false;
        cfg.controller_glyphs = 2;
        cfg.startup_preset_auto_apply = false;
        cfg.language = "pt-BR".to_owned();
        cfg.keep_weapons_on_model_change = false;
        cfg.coop_player_name = "Buddy".to_owned();
        cfg.coop_last_peer = "[2001:db8::1]:7788".to_owned();
        cfg.coop_port = 8899;
        let parsed = MenyooConfig::parse_ini(&cfg.format_ini());
        assert_eq!(parsed.controller_glyphs, 2);
        assert!(!parsed.startup_preset_auto_apply);
        assert_eq!(parsed.language, "pt-BR");
        assert!(!parsed.keep_weapons_on_model_change);
        assert_eq!(parsed.coop_player_name, "Buddy");
        assert_eq!(parsed.coop_last_peer, "[2001:db8::1]:7788");
        assert_eq!(parsed.coop_last_server, "", "no server until one is joined");
        let mut with_server = parsed.clone();
        with_server.coop_last_server = "myserver.example.com:7788".to_owned();
        let again = MenyooConfig::parse_ini(&with_server.format_ini());
        assert_eq!(again.coop_last_server, "myserver.example.com:7788");
        assert_eq!(parsed.coop_port, 8899);
        assert!(!parsed.coop_use_tunnel);

        let dir = std::env::temp_dir().join("menyoo_startup_preset_test");
        let _ = std::fs::remove_dir_all(&dir);
        let preset = StartupPreset {
            lod_scale: 0.50,
            ped_density: 0.25,
            veh_density: 0.30,
            disable_all_traffic: true,
            disable_all_npcs: false,
            weather_locked: true,
            weather_id: 3,
            time_paused: true,
            time_hour: 18,
            time_minute: 45,
            cam_fov_deg: 85.0,
            vision_preset: 4,
            player_invincible: true,
            player_never_wanted: true,
            player_inf_stamina: true,
            player_no_ragdoll: true,
            disable_clone_key: true,
            disable_veh_tracker: true,
            wep_inf_ammo: true,
            wep_no_reload: true,
            veh_invincible: true,
            player_super_run: true,
            player_super_jump: false,
            player_scale: 1.15,
            body_height_cm: 195,
            rel_locked: true,
            temp_locked: true,
            temp_target_idx: 1,
            temp_raw_score: 42.5,
            reveal_full_map: true,
        };
        assert!(!StartupPreset::exists(&dir));
        preset.save(&dir).expect("save preset");
        assert!(StartupPreset::exists(&dir));
        let loaded = StartupPreset::load(&dir).expect("load preset");
        assert_eq!(loaded, preset);
        assert!(StartupPreset::clear(&dir));
        assert!(!StartupPreset::exists(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cinematic_bars_never_persists_across_restarts() {
        let dir = std::env::temp_dir().join(format!(
            "menyoo_cfg_bars_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        // Even if a user saved or manually wrote `cinematic_bars = true`, restart always starts clean!
        let mut cfg = MenyooConfig::default();
        cfg.cinematic_bars = true;
        cfg.save(&dir).expect("save config");
        let loaded_saved = MenyooConfig::load(&dir);
        assert!(!loaded_saved.cinematic_bars);

        std::fs::write(
            dir.join(CONFIG_FILE_NAME),
            "[settings]\ncinematic_bars = true\n[hud]\ncinematic_bars = true\n",
        )
        .expect("write legacy ini");
        let loaded_legacy = MenyooConfig::load(&dir);
        assert!(!loaded_legacy.cinematic_bars);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v310_animal_jump_and_freecam_mouse_look_round_trip_and_clamp() {
        let mut cfg = MenyooConfig::default();
        assert!(cfg.animal_jump);
        assert!(cfg.freecam_mouse_look);
        assert!((cfg.freecam_mouse_sens - 1.0).abs() < 1e-6);

        cfg.animal_jump = false;
        cfg.freecam_mouse_look = false;
        cfg.freecam_mouse_sens = 2.3;
        let ini = cfg.format_ini();
        assert!(ini.contains("[gameplay]"));
        assert!(ini.contains("animal_jump = false"));
        assert!(ini.contains("[camera]"));
        assert!(ini.contains("freecam_mouse_look = false"));
        assert!(ini.contains("freecam_mouse_sens = 2.3"));
        let parsed = MenyooConfig::parse_ini(&ini);
        assert!(!parsed.animal_jump);
        assert!(!parsed.freecam_mouse_look);
        assert!((parsed.freecam_mouse_sens - 2.3).abs() < 1e-5);

        let hi = MenyooConfig::parse_ini("[camera]\nfreecam_mouse_sens = 99.0\n");
        assert!((hi.freecam_mouse_sens - 3.0).abs() < 1e-6);
        let lo = MenyooConfig::parse_ini("[camera]\nfreecam_mouse_sens = 0.01\n");
        assert!((lo.freecam_mouse_sens - 0.2).abs() < 1e-6);
        let nan = MenyooConfig::parse_ini("[camera]\nfreecam_mouse_sens = NaN\n");
        assert!((nan.freecam_mouse_sens - 1.0).abs() < 1e-6);
    }

    #[test]
    fn freecam_grapple_key_defaults_and_round_trips() {
        let mut cfg = MenyooConfig::default();
        assert_eq!(cfg.freecam_grapple_vk, 0x47); // G
        assert!(FREECAM_CYCLE_KEYS.contains(&0x47));
        assert_eq!(MenyooConfig::parse_ini("[freecam]\nforward = W\n").freecam_grapple_vk, 0x47);

        cfg.freecam_grapple_vk = 0x56; // V
        let ini = cfg.format_ini();
        assert!(ini.contains("grapple = V"));
        assert_eq!(MenyooConfig::parse_ini(&ini).freecam_grapple_vk, 0x56);
        assert_eq!(MenyooConfig::parse_ini("[freecam]\nfly = F\n").freecam_grapple_vk, 0x46);
    }

    #[test]
    fn discord_rpc_config_defaults_and_round_trips() {
        let mut cfg = MenyooConfig::default();
        assert!(cfg.discord_rpc_enabled);
        assert_eq!(cfg.discord_app_title, "Claude Theft Auto");
        assert_eq!(cfg.discord_large_image, "cta_cover");
        assert_eq!(cfg.discord_large_text, "Claude Theft Auto");
        assert_eq!(cfg.discord_status_display_type, 2);

        cfg.discord_rpc_enabled = false;
        cfg.discord_app_title = "Claude Theft Auto VI".into();
        cfg.discord_large_image = "https://example.com/cta.jpg".into();
        cfg.discord_large_text = "Vice City".into();
        cfg.discord_status_display_type = 0;

        let ini = cfg.format_ini();
        assert!(ini.contains("[discord]"));
        assert!(ini.contains("enabled = false"));
        assert!(!ini.contains("client_id"));
        assert!(ini.contains("app_title = Claude Theft Auto VI"));
        assert!(ini.contains("large_image = https://example.com/cta.jpg"));
        assert!(ini.contains("status_display_type = 0"));

        let parsed = MenyooConfig::parse_ini(&ini);
        assert!(!parsed.discord_rpc_enabled);
        assert_eq!(parsed.discord_app_title, "Claude Theft Auto VI");
        assert_eq!(parsed.discord_large_image, "https://example.com/cta.jpg");
        assert_eq!(parsed.discord_large_text, "Vice City");
        assert_eq!(parsed.discord_status_display_type, 0);

        // status_display_type clamps to 2 safely.
        let bad = MenyooConfig::parse_ini("[discord]\nstatus_display_type = 99\n");
        assert_eq!(bad.discord_status_display_type, 2);
    }

    #[test]
    fn photo_mode_unrestricted_defaults_false_and_round_trips() {
        let mut cfg = MenyooConfig::default();
        assert!(!cfg.photo_mode_unrestricted);

        cfg.photo_mode_unrestricted = true;
        let ini = cfg.format_ini();
        assert!(ini.contains("[camera]"));
        assert!(ini.contains("photo_mode_unrestricted = true"));
        let parsed = MenyooConfig::parse_ini(&ini);
        assert!(parsed.photo_mode_unrestricted);

        let parsed_off = MenyooConfig::parse_ini("[camera]\nphoto_mode_unrestricted = false\n");
        assert!(!parsed_off.photo_mode_unrestricted);
    }

    #[test]
    fn super_run_and_super_jump_multipliers_round_trip_and_clamp() {
        let mut cfg = MenyooConfig::default();
        assert!((cfg.super_run_mult - 2.0).abs() < 1e-6);
        assert!((cfg.super_jump_mult - 2.0).abs() < 1e-6);

        cfg.super_run_mult = 3.5;
        cfg.super_jump_mult = 4.25;
        let ini = cfg.format_ini();
        assert!(ini.contains("super_run_mult = 3.50"));
        assert!(ini.contains("super_jump_mult = 4.25"));

        let parsed = MenyooConfig::parse_ini(&ini);
        assert!((parsed.super_run_mult - 3.5).abs() < 1e-5);
        assert!((parsed.super_jump_mult - 4.25).abs() < 1e-5);

        let clamped = MenyooConfig::parse_ini(
            "[gameplay]\nsuper_run_mult = 99.0\nsuper_jump_mult = 0.1\n",
        );
        assert!((clamped.super_run_mult - 5.0).abs() < 1e-6);
        assert!((clamped.super_jump_mult - 1.0).abs() < 1e-6);

        let nan = MenyooConfig::parse_ini(
            "[gameplay]\nsuper_run_mult = NaN\nsuper_jump_mult = inf\n",
        );
        assert!((nan.super_run_mult - 2.0).abs() < 1e-6);
        assert!((nan.super_jump_mult - 2.0).abs() < 1e-6);
    }

    #[test]
    fn migrates_legacy_tides_trainer_folder_and_ini_and_logs_once() {
        let _ = take_migration_log();
        let root = std::env::temp_dir().join(format!("gta_migrate_tides_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let old_dir = root.join(LEGACY_TIDES_STUFF_DIR_NAME);
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::write(old_dir.join(LEGACY_TIDES_CONFIG_FILE_NAME), "[settings]\nopen_key = 0x77\n").unwrap();

        let resolved = stuff_dir_in(&root);
        assert_eq!(resolved, root.join(STUFF_DIR_NAME));
        assert!(resolved.is_dir());
        assert!(!old_dir.exists());
        assert!(resolved.join(CONFIG_FILE_NAME).is_file());
        assert!(!resolved.join(LEGACY_TIDES_CONFIG_FILE_NAME).exists());
        assert_eq!(MenyooConfig::load(&resolved).open_key_vk, 0x77);

        let notes = take_migration_log();
        assert!(notes.iter().any(|n| n.contains("Migrated folder TidesTrainer -> GotTwoApples")), "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("Migrated config TidesTrainer.ini -> GotTwoApples.ini")), "{notes:?}");
        assert!(take_migration_log().is_empty(), "migration log drains once");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migrates_legacy_menyoo_stuff_folder_and_reads_legacy_inis() {
        let _ = take_migration_log();
        let root = std::env::temp_dir().join(format!("gta_migrate_menyoo_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let old_dir = root.join(LEGACY_STUFF_DIR_NAME);
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::write(old_dir.join(LEGACY_CONFIG_FILE_NAME), "[settings]\nopen_key = 0x78\n").unwrap();

        let resolved = stuff_dir_in(&root);
        assert_eq!(resolved, root.join(STUFF_DIR_NAME));
        assert!(resolved.is_dir());
        assert!(!old_dir.exists());
        // Still reads menyooConfig.ini when GotTwoApples.ini and TidesTrainer.ini are missing.
        assert_eq!(MenyooConfig::load(&resolved).open_key_vk, 0x78);

        // And when TidesTrainer.ini is present (without GotTwoApples.ini), it takes priority over menyooConfig.ini.
        std::fs::write(resolved.join(LEGACY_TIDES_CONFIG_FILE_NAME), "[settings]\nopen_key = 0x79\n").unwrap();
        assert_eq!(MenyooConfig::load(&resolved).open_key_vk, 0x79);

        // Saving writes GotTwoApples.ini and removes legacy ini files.
        let mut cfg = MenyooConfig::default();
        cfg.open_key_vk = 0x7A;
        cfg.save(&resolved).unwrap();
        assert!(resolved.join(CONFIG_FILE_NAME).is_file());
        assert!(!resolved.join(LEGACY_TIDES_CONFIG_FILE_NAME).exists());
        assert!(!resolved.join(LEGACY_CONFIG_FILE_NAME).exists());
        assert_eq!(MenyooConfig::load(&resolved).open_key_vk, 0x7A);

        let _ = std::fs::remove_dir_all(&root);
    }
}
