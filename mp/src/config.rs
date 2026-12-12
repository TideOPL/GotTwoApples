// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent configuration (`mp.ini`) for GotTwoApples MP.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use gottwoapples_mp_proto::MAX_NAME_BYTES;
use gottwoapples_mp_server::{DEFAULT_MAX_PLAYERS, DEFAULT_PORT, config::MAX_PLAYERS_LIMIT};
use gottwoapples_mp_ui::{
    MAX_OFFSET_PCT, MIN_OFFSET_PCT, MenuAnchor, MenuPlacement, UI_SCALE_MAX_PCT, UI_SCALE_MIN_PCT,
};

/// Default menu toggle virtual-key code: `VK_F11` (`0x7A`), free in LarpCity v1.2.4 and Trainer.
pub const DEFAULT_MENU_KEY_VK: u32 = 0x7A;
/// Default chat key: `]` (`VK_OEM_6`; T opens the phone).
pub const DEFAULT_CHAT_KEY_VK: u32 = 0xDD;
/// Default debug key for re-running the Phase 0 skeleton diagnostic probe (`VK_HOME`, off LarpCity F5/F7-F10).
pub const DEFAULT_SKELETON_PROBE_KEY_VK: u32 = 0x24;
/// Default debug key for cycling the Phase 1 mirror ped model (`VK_DELETE`, off LarpCity F5/F7-F10).
pub const DEFAULT_MIRROR_MODEL_KEY_VK: u32 = 0x2E;
/// Default debug key for teleporting the Phase 1 mirror ped 15 m away via the snap path (`VK_END`, off LarpCity F5/F7-F10).
pub const DEFAULT_MIRROR_TELEPORT_KEY_VK: u32 = 0x23;
/// Default debug key for dumping the local player's full skeleton JSON (`VK_INSERT`, off LarpCity F5/F7-F10).
pub const DEFAULT_SKELETON_DUMP_KEY_VK: u32 = 0x2D;
/// Default debug key for FT1 population-type census within 100 m (`VK_PRIOR` / `PageUp`).
pub const DEFAULT_CENSUS_KEY_VK: u32 = 0x21;
/// Default debug key for toggling the Phase R0 store-robbery probe (`VK_NEXT` / `PageDown`).
pub const DEFAULT_ROBBERY_PROBE_KEY_VK: u32 = 0x22;
/// Default debug key for appending a store counter marker (`VK_NUMPAD7` / `Num7`).
pub const DEFAULT_STORE_MARKER_KEY_VK: u32 = 0x67;
/// Default debug key for live-toggling `suppress_ambient_events` (`VK_NUMPAD9` / `Num9`).
pub const DEFAULT_MISSION_LOCK_TOGGLE_KEY_VK: u32 = 0x69;
/// Default player display name.
pub const DEFAULT_PLAYER_NAME: &str = "Player";
/// Default public server list (master) base URL.
pub const DEFAULT_MASTER_URL: &str = "https://servers.hykits.club";

/// Process-wide live `empty_world` setting shared between `mp.ini` load / MP Settings menu and
/// [`crate::sync::empty_world::EmptyWorldModule`] so mid-session toggles take effect on the next
/// game tick with zero locks.
static EMPTY_WORLD_LIVE: AtomicBool = AtomicBool::new(true);

/// Process-wide live `[sync] pose_sync` setting (default `true`, on by default in MP).
static POSE_SYNC_LIVE: AtomicBool = AtomicBool::new(true);

/// Process-wide live `[world] mode` setting (`empty` = 0, `shared` = 1, `solo` = 2; default `empty`).
static WORLD_MODE_LIVE: AtomicU8 = AtomicU8::new(WorldMode::Empty as u8);

/// Shared-world capability bit for ambient traffic sync (`1 << 10`; NOT in `ALL_V3`).
/// Advertised only when `[world] mode = shared`.
pub const CAP_AMBIENT_TRAFFIC: u32 = 1 << 10;
/// Shared-world capability bit for ambient pedestrian sync (`1 << 11`; NOT in `ALL_V3`).
/// Advertised only when `[world] mode = shared`.
pub const CAP_AMBIENT_PEDS: u32 = 1 << 11;
/// Shared-world capability bit for store robberies (`1 << 12`; NOT in `ALL_V3`).
pub const CAP_ROBBERY: u32 = 1 << 12;

/// World population simulation mode (`mp.ini` `[world] mode = empty | shared | solo`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum WorldMode {
    /// Legacy Empty World: forces densities to 0 and clears ambient entities (default).
    #[default]
    Empty = 0,
    /// Shared World: owner-elected population groups, coverage-gated suppression, double sweep.
    Shared = 1,
    /// Solo population: keep full vanilla ambient traffic/peds untouched while in MP.
    Solo = 2,
}

impl WorldMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "empty" => Some(Self::Empty),
            "shared" => Some(Self::Shared),
            "solo" => Some(Self::Solo),
            _ => None,
        }
    }

    pub const fn as_ini_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Shared => "shared",
            Self::Solo => "solo",
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Shared,
            2 => Self::Solo,
            _ => Self::Empty,
        }
    }
}

/// Updates the live `[world] mode` read on the game thread.
#[inline]
pub fn set_live_world_mode(mode: WorldMode) {
    WORLD_MODE_LIVE.store(mode as u8, Ordering::Release);
}

/// Reads the live `[world] mode` (`WorldMode::Empty` by default).
#[inline]
pub fn live_world_mode() -> WorldMode {
    WorldMode::from_u8(WORLD_MODE_LIVE.load(Ordering::Acquire))
}

/// Updates the live `empty_world` toggle read on the game thread.
#[inline]
pub fn set_live_empty_world(enabled: bool) {
    EMPTY_WORLD_LIVE.store(enabled, Ordering::Release);
}

/// Reads the live `empty_world` toggle (`true` by default).
#[inline]
pub fn live_empty_world() -> bool {
    EMPTY_WORLD_LIVE.load(Ordering::Acquire)
}

/// Updates the live `[sync] pose_sync` toggle read on the game thread.
#[inline]
pub fn set_live_pose_sync(enabled: bool) {
    POSE_SYNC_LIVE.store(enabled, Ordering::Release);
}

/// Reads the live `[sync] pose_sync` toggle (`true` by default).
#[inline]
pub fn live_pose_sync() -> bool {
    POSE_SYNC_LIVE.load(Ordering::Acquire)
}

// LarpCity GameInput shared-page button bits (`0x5A52_4F58_0000`, S2 §4.2).
pub const LARP_BTN_A: u32 = 0x0004;
pub const LARP_BTN_B: u32 = 0x0008;
pub const LARP_BTN_DPAD_UP: u32 = 0x0040;
pub const LARP_BTN_DPAD_DOWN: u32 = 0x0080;
pub const LARP_BTN_DPAD_LEFT: u32 = 0x0100;
pub const LARP_BTN_DPAD_RIGHT: u32 = 0x0200;
pub const LARP_BTN_LB: u32 = 0x0400;
pub const LARP_BTN_RB: u32 = 0x0800;

// XInput `wButtons` bits (fallback when LarpCity shared page is absent).
pub const XINPUT_BTN_DPAD_UP: u16 = 0x0001;
pub const XINPUT_BTN_DPAD_DOWN: u16 = 0x0002;
pub const XINPUT_BTN_DPAD_LEFT: u16 = 0x0004;
pub const XINPUT_BTN_DPAD_RIGHT: u16 = 0x0008;
pub const XINPUT_BTN_LB: u16 = 0x0100;
pub const XINPUT_BTN_RB: u16 = 0x0200;
pub const XINPUT_BTN_A: u16 = 0x1000;
pub const XINPUT_BTN_B: u16 = 0x2000;

/// Controller chord used to toggle the MP menu (all supported chords sit inside `LARP_HELD_BUTTONS = 0x0FCC`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PadCombo {
    /// Default: `RB + D-pad Right` (symmetric with Trainer's `RB + D-pad Left`).
    #[default]
    RbDpadRight,
    /// Alternate: `LB + D-pad Right` (avoids ViceHook `ViceMenu.asi`).
    LbDpadRight,
    /// `RB + D-pad Left`.
    RbDpadLeft,
    /// `LB + D-pad Left`.
    LbDpadLeft,
    /// Controller toggle disabled.
    None,
}

impl PadCombo {
    pub fn parse(raw: &str) -> Option<Self> {
        let norm: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        match norm.as_str() {
            "rbdpadright" | "r1dpadright" | "rbright" | "default" => Some(Self::RbDpadRight),
            "lbdpadright" | "l1dpadright" | "lbright" => Some(Self::LbDpadRight),
            "rbdpadleft" | "r1dpadleft" | "rbleft" => Some(Self::RbDpadLeft),
            "lbdpadleft" | "l1dpadleft" | "lbleft" => Some(Self::LbDpadLeft),
            "none" | "off" | "disabled" | "0" => Some(Self::None),
            _ => None,
        }
    }

    pub const fn as_ini_str(self) -> &'static str {
        match self {
            Self::RbDpadRight => "RB+DpadRight",
            Self::LbDpadRight => "LB+DpadRight",
            Self::RbDpadLeft => "RB+DpadLeft",
            Self::LbDpadLeft => "LB+DpadLeft",
            Self::None => "None",
        }
    }

    /// Button bitmask in LarpCity's unified GameInput layout (`page.buttons`).
    pub const fn larp_mask(self) -> u32 {
        match self {
            Self::RbDpadRight => LARP_BTN_RB | LARP_BTN_DPAD_RIGHT,
            Self::LbDpadRight => LARP_BTN_LB | LARP_BTN_DPAD_RIGHT,
            Self::RbDpadLeft => LARP_BTN_RB | LARP_BTN_DPAD_LEFT,
            Self::LbDpadLeft => LARP_BTN_LB | LARP_BTN_DPAD_LEFT,
            Self::None => 0,
        }
    }

    /// Button bitmask in XInput `wButtons` layout.
    pub const fn xinput_mask(self) -> u16 {
        match self {
            Self::RbDpadRight => XINPUT_BTN_RB | XINPUT_BTN_DPAD_RIGHT,
            Self::LbDpadRight => XINPUT_BTN_LB | XINPUT_BTN_DPAD_RIGHT,
            Self::RbDpadLeft => XINPUT_BTN_RB | XINPUT_BTN_DPAD_LEFT,
            Self::LbDpadLeft => XINPUT_BTN_LB | XINPUT_BTN_DPAD_LEFT,
            Self::None => 0,
        }
    }
}

/// Persisted settings stored in `<dll dir>\GotTwoApplesMP\mp.ini`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MpConfig {
    pub player_name: String,
    /// Win32 virtual-key code for toggling the MP menu (default `0x7A` = `F11`).
    pub menu_key: u32,
    /// Controller toggle chord (default `RB+DpadRight`).
    pub pad_combo: PadCombo,
    /// Allow HUD rendering (default `true`).
    pub show_hud: bool,
    /// Enable 5-second `profile.log` telemetry (default `false`).
    pub profile: bool,
    /// Force Empty World (no ambient traffic or pedestrians) while in an MP session (default `true`).
    pub empty_world: bool,
    /// `[world] mode = empty | shared | solo` (default `empty`).
    pub world_mode: WorldMode,
    /// Key that opens the chat box while in a session (default `]`).
    pub chat_key: u32,
    /// Draw a dark-grey translucent backdrop behind HUD chat messages (default `true`).
    pub chat_background: bool,
    /// Show other players' names above their heads (default `true`).
    pub nameplates: bool,
    /// Show other players on the map and radar at any distance (default `true`).
    pub player_blips: bool,
    /// On-screen anchor preset for the F11 MP menu (default `Left`).
    pub ui_anchor: MenuAnchor,
    /// Horizontal offset from anchor in percent of screen width (`-40..=40`, default `0`).
    pub ui_offset_x: i8,
    /// Vertical offset from anchor in percent of screen height (`-40..=40`, default `-25`).
    pub ui_offset_y: i8,
    /// UI Scale in percent on top of the resolution scale (50..=200, default 125).
    pub ui_scale_pct: u16,
    /// List hosted session in public server browser.
    pub public: bool,
    /// Route hosted session through Cloudflare Tunnel to hide host IP (default `true`).
    pub use_tunnel: bool,
    /// UDP port used when hosting an in-process server (default `27460`).
    pub server_port: u16,
    /// Maximum simultaneous players when hosting (default `8`).
    pub max_players: u8,
    /// Last address/link entered in "Join by Link or Address".
    pub last_server: String,
    /// Base URL of the public server list service (no trailing slash).
    pub master_url: String,
    /// `[sync]` Enable networked 1:1 on-foot skeleton pose sync (default `true`).
    pub pose_sync: bool,
    /// `[debug]` Phase 0 read-only `crSkeleton` diagnostic probe (default `false`).
    pub skeleton_probe: bool,
    /// `[debug]` Phase 1 local "mirror-bones" test ped (default `false`).
    pub mirror_ped: bool,
    /// `[debug]` Optional model override for the mirror ped (`""` / `"same"`, `"jason"`,
    /// `"lucia"`, `"other"`, or hex/decimal 64-bit model hash `0x...`).
    pub mirror_model: String,
    /// `[debug]` Virtual-key code to re-run Phase 0 skeleton checks on demand (default `Home` / `0x24`).
    pub skeleton_probe_key: u32,
    /// `[debug]` Virtual-key code to cycle the mirror ped's model live (default `Delete` / `0x2E`).
    pub mirror_model_key: u32,
    /// `[debug]` Virtual-key code to teleport the mirror ped 15 m away via the snap path (default `End` / `0x23`).
    pub mirror_teleport_key: u32,
    /// `[debug]` Virtual-key code to dump local player's full skeleton JSON (default `Insert` / `0x2D`).
    pub skeleton_dump_key: u32,
    /// `[debug]` Opt-in to legacy `DirectLocal` cross-model retargeting (default `false` = `RestNormalized`).
    pub pose_direct_local: bool,
    /// `[debug]` Enable the FT1 population census & Phase R0 store-robbery research probe (default `false`).
    pub research_probe: bool,
    /// `[debug]` Virtual-key code for the FT1 population census (default `PageUp` / `0x21`).
    pub census_key: u32,
    /// `[debug]` Virtual-key code for toggling the Phase R0 robbery probe (default `PageDown` / `0x22`).
    pub robbery_probe_key: u32,
    /// `[debug]` Virtual-key code for appending a store marker to `stores-marked.json` (default `Num7` / `0x67`).
    pub store_marker_key: u32,
    /// `[debug]` Virtual-key code for live-toggling `suppress_ambient_events` (default `Num9` / `0x69`).
    pub mission_lock_toggle_key: u32,
}

impl Default for MpConfig {
    fn default() -> Self {
        Self {
            player_name: DEFAULT_PLAYER_NAME.into(),
            menu_key: DEFAULT_MENU_KEY_VK,
            pad_combo: PadCombo::RbDpadRight,
            show_hud: true,
            profile: false,
            empty_world: true,
            world_mode: WorldMode::Empty,
            chat_key: DEFAULT_CHAT_KEY_VK,
            chat_background: true,
            nameplates: true,
            player_blips: true,
            ui_anchor: MenuAnchor::Left,
            ui_offset_x: 0,
            ui_offset_y: -25,
            ui_scale_pct: DEFAULT_UI_SCALE_PCT,
            public: false,
            use_tunnel: true,
            server_port: DEFAULT_PORT,
            max_players: DEFAULT_MAX_PLAYERS,
            last_server: String::new(),
            master_url: DEFAULT_MASTER_URL.into(),
            pose_sync: true,
            skeleton_probe: false,
            mirror_ped: false,
            mirror_model: String::new(),
            skeleton_probe_key: DEFAULT_SKELETON_PROBE_KEY_VK,
            mirror_model_key: DEFAULT_MIRROR_MODEL_KEY_VK,
            mirror_teleport_key: DEFAULT_MIRROR_TELEPORT_KEY_VK,
            skeleton_dump_key: DEFAULT_SKELETON_DUMP_KEY_VK,
            pose_direct_local: false,
            research_probe: false,
            census_key: DEFAULT_CENSUS_KEY_VK,
            robbery_probe_key: DEFAULT_ROBBERY_PROBE_KEY_VK,
            store_marker_key: DEFAULT_STORE_MARKER_KEY_VK,
            mission_lock_toggle_key: DEFAULT_MISSION_LOCK_TOGGLE_KEY_VK,
        }
    }
}

impl MpConfig {
    /// Returns `true` if either Phase 0 (`skeleton_probe`) or Phase 1 (`mirror_ped`) debug mode
    /// is enabled. When `false`, zero `skin_mtx_*` hooks or pose-tick callbacks are installed.
    #[inline]
    pub const fn any_pose_debug_enabled(&self) -> bool {
        self.skeleton_probe || self.mirror_ped
    }
    /// Returns the combined on-screen [`MenuPlacement`] configured by `ui_anchor` and offsets.
    #[inline]
    pub fn menu_placement(&self) -> MenuPlacement {
        MenuPlacement::new(self.ui_anchor, self.ui_offset_x, self.ui_offset_y)
    }

    /// Computes the client capability bitmask advertised in `HELLO`.
    ///
    /// `AMBIENT_TRAFFIC` (`1<<10`) and `AMBIENT_PEDS` (`1<<11`) are NOT in `ALL_V3` and are added
    /// **only** when `[world] mode = shared`.
    #[inline]
    pub const fn advertised_caps(&self) -> u32 {
        let mut c = if self.pose_sync {
            gottwoapples_mp_proto::caps::ALL_V3
        } else {
            gottwoapples_mp_proto::caps::ALL_V3 & !gottwoapples_mp_proto::caps::PED_POSE
        };
        if matches!(self.world_mode, WorldMode::Shared) {
            c |= CAP_AMBIENT_TRAFFIC | CAP_AMBIENT_PEDS;
        }
        c
    }

    /// Parses `mp.ini` contents, applying defaults for any missing or malformed keys.
    pub fn parse_ini(text: &str) -> Self {
        let mut cfg = Self::default();
        let mut section = String::new();
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_ascii_lowercase();
                continue;
            }
            let Some((raw_k, raw_v)) = line.split_once('=') else {
                continue;
            };
            let key = raw_k.trim().to_ascii_lowercase();
            let val = strip_inline_comment(raw_v).trim();
            if section == "world" && key == "mode" {
                if let Some(m) = WorldMode::parse(val) {
                    cfg.world_mode = m;
                }
                continue;
            }
            match key.as_str() {
                "player_name" | "name" => {
                    cfg.player_name = sanitize_player_name(val);
                }
                "menu_key" | "open_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.menu_key = vk;
                    }
                }
                "pad_combo" | "controller_combo" => {
                    if let Some(combo) = PadCombo::parse(val) {
                        cfg.pad_combo = combo;
                    }
                }
                "show_hud" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.show_hud = b;
                    }
                }
                "profile" | "profiler" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.profile = b;
                    }
                }
                "empty_world" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.empty_world = b;
                    }
                }
                "world_mode" => {
                    if let Some(m) = WorldMode::parse(val) {
                        cfg.world_mode = m;
                    }
                }
                "chat_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.chat_key = vk;
                    }
                }
                "chat_background" | "chat_bg" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.chat_background = b;
                    }
                }
                "nameplates" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.nameplates = b;
                    }
                }
                "player_blips" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.player_blips = b;
                    }
                }
                "ui_anchor" | "menu_anchor" | "menu_position" => {
                    if let Some(anchor) = MenuAnchor::parse(val) {
                        cfg.ui_anchor = anchor;
                    }
                }
                "ui_offset_x" | "menu_offset_x" => {
                    if let Some(pct) = parse_offset_pct(val) {
                        cfg.ui_offset_x = pct;
                    }
                }
                "ui_offset_y" | "menu_offset_y" => {
                    if let Some(pct) = parse_offset_pct(val) {
                        cfg.ui_offset_y = pct;
                    }
                }
                "ui_scale" | "menu_scale" | "hud_scale" => {
                    if let Some(pct) = parse_scale_pct(val) {
                        cfg.ui_scale_pct = pct;
                    }
                }
                "public" | "public_server" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.public = b;
                    }
                }
                "use_tunnel" | "cloudflare_tunnel" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.use_tunnel = b;
                    }
                }
                "port" | "server_port" => {
                    if let Ok(p) = val.parse::<u16>()
                        && p != 0
                    {
                        cfg.server_port = p;
                    }
                }
                "max_players" => {
                    if let Ok(n) = val.parse::<u8>()
                        && n >= 1
                    {
                        cfg.max_players = n.clamp(1, MAX_PLAYERS_LIMIT);
                    }
                }
                "last_server" => {
                    cfg.last_server = sanitize_server_address(val);
                }
                "master_url" => {
                    cfg.master_url = sanitize_master_url(val);
                }
                "pose_sync" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.pose_sync = b;
                    }
                }
                "skeleton_probe" | "debug_skeleton_probe" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.skeleton_probe = b;
                    }
                }
                "mirror_ped" | "debug_mirror_ped" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.mirror_ped = b;
                    }
                }
                "mirror_model" | "debug_mirror_model" => {
                    cfg.mirror_model = sanitize_mirror_model(val);
                }
                "skeleton_probe_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.skeleton_probe_key = vk;
                    }
                }
                "mirror_model_key" | "mirror_cycle_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.mirror_model_key = vk;
                    }
                }
                "mirror_teleport_key" | "mirror_tp_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.mirror_teleport_key = vk;
                    }
                }
                "skeleton_dump_key" | "pose_dump_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.skeleton_dump_key = vk;
                    }
                }
                "pose_direct_local" | "mirror_direct_local" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.pose_direct_local = b;
                    }
                }
                "research_probe" | "debug_research_probe" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.research_probe = b;
                    }
                }
                "census_key" | "research_census_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.census_key = vk;
                    }
                }
                "robbery_probe_key" | "research_robbery_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.robbery_probe_key = vk;
                    }
                }
                "store_marker_key" | "research_store_marker_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.store_marker_key = vk;
                    }
                }
                "mission_lock_toggle_key" | "research_mission_lock_key" => {
                    if let Some(vk) = parse_vk(val) {
                        cfg.mission_lock_toggle_key = vk;
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    /// Formats this config as a clean, human-editable `mp.ini` file.
    pub fn to_ini_string(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push_str("# GotTwoApples MP configuration\r\n");
        out.push_str("[mp]\r\n");
        out.push_str(&format!("player_name = {}\r\n", self.player_name));
        out.push_str(&format!(
            "menu_key = 0x{:02X} ; {}\r\n",
            self.menu_key,
            vk_display_name(self.menu_key)
        ));
        out.push_str(&format!("pad_combo = {}\r\n", self.pad_combo.as_ini_str()));
        out.push_str(&format!("show_hud = {}\r\n", self.show_hud));
        out.push_str(&format!("profile = {}\r\n", self.profile));
        out.push_str(&format!("empty_world = {}\r\n", self.empty_world));
        out.push_str(&format!(
            "chat_key = 0x{:02X} ; {}\r\n",
            self.chat_key,
            vk_display_name(self.chat_key)
        ));
        out.push_str(&format!("chat_background = {}\r\n", self.chat_background));
        out.push_str(&format!("nameplates = {}\r\n", self.nameplates));
        out.push_str(&format!("player_blips = {}\r\n", self.player_blips));
        out.push_str(&format!(
            "ui_anchor = {} ; top-left, top-center, top-right, left, center, right, bottom-left, bottom-center, bottom-right\r\n",
            self.ui_anchor.as_ini_str()
        ));
        out.push_str(&format!(
            "ui_offset_x = {} ; -40..40 percent of screen width\r\n",
            self.ui_offset_x.clamp(MIN_OFFSET_PCT, MAX_OFFSET_PCT)
        ));
        out.push_str(&format!(
            "ui_offset_y = {} ; -40..40 percent of screen height\r\n",
            self.ui_offset_y.clamp(MIN_OFFSET_PCT, MAX_OFFSET_PCT)
        ));
        out.push_str(&format!(
            "ui_scale = {} ; 50..200 percent of the size for your resolution (default 125)\r\n",
            self.ui_scale_pct.clamp(UI_SCALE_MIN_PCT, UI_SCALE_MAX_PCT)
        ));
        out.push_str(&format!("last_server = {}\r\n", self.last_server));
        out.push_str(&format!(
            "master_url = {}\r\n",
            self.master_url.trim_end_matches('/')
        ));
        out.push_str("\r\n[server]\r\n");
        out.push_str(&format!("public = {}\r\n", self.public));
        out.push_str(&format!("use_tunnel = {}\r\n", self.use_tunnel));
        out.push_str(&format!("port = {}\r\n", self.server_port));
        out.push_str(&format!("max_players = {}\r\n", self.max_players));
        out.push_str("\r\n[sync]\r\n");
        out.push_str(&format!("pose_sync = {}\r\n", self.pose_sync));
        out.push_str("\r\n[world]\r\n");
        out.push_str(&format!(
            "mode = {} ; empty | shared | solo\r\n",
            self.world_mode.as_ini_str()
        ));
        out.push_str("\r\n[debug]\r\n");
        out.push_str(&format!("skeleton_probe = {}\r\n", self.skeleton_probe));
        out.push_str(&format!("mirror_ped = {}\r\n", self.mirror_ped));
        out.push_str(&format!("mirror_model = {}\r\n", self.mirror_model));
        out.push_str(&format!(
            "skeleton_probe_key = 0x{:02X} ; {}\r\n",
            self.skeleton_probe_key,
            vk_display_name(self.skeleton_probe_key)
        ));
        out.push_str(&format!(
            "mirror_model_key = 0x{:02X} ; {}\r\n",
            self.mirror_model_key,
            vk_display_name(self.mirror_model_key)
        ));
        out.push_str(&format!(
            "mirror_teleport_key = 0x{:02X} ; {}\r\n",
            self.mirror_teleport_key,
            vk_display_name(self.mirror_teleport_key)
        ));
        out.push_str(&format!(
            "skeleton_dump_key = 0x{:02X} ; {}\r\n",
            self.skeleton_dump_key,
            vk_display_name(self.skeleton_dump_key)
        ));
        out.push_str(&format!(
            "pose_direct_local = {}\r\n",
            self.pose_direct_local
        ));
        out.push_str(&format!("research_probe = {}\r\n", self.research_probe));
        out.push_str(&format!(
            "census_key = 0x{:02X} ; {}\r\n",
            self.census_key,
            vk_display_name(self.census_key)
        ));
        out.push_str(&format!(
            "robbery_probe_key = 0x{:02X} ; {}\r\n",
            self.robbery_probe_key,
            vk_display_name(self.robbery_probe_key)
        ));
        out.push_str(&format!(
            "store_marker_key = 0x{:02X} ; {}\r\n",
            self.store_marker_key,
            vk_display_name(self.store_marker_key)
        ));
        out.push_str(&format!(
            "mission_lock_toggle_key = 0x{:02X} ; {}\r\n",
            self.mission_lock_toggle_key,
            vk_display_name(self.mission_lock_toggle_key)
        ));
        out
    }

    /// Pushes the live (game-thread) toggles: Empty World, World mode, pose sync, nameplates, player blips.
    pub fn apply_live_toggles(&self) {
        set_live_empty_world(self.empty_world);
        set_live_world_mode(self.world_mode);
        set_live_pose_sync(self.pose_sync);
        crate::sync::markers::set_nameplates_enabled(self.nameplates);
        crate::sync::markers::set_player_blips_enabled(self.player_blips);
    }

    /// Loads `mp.ini` from `path`, creating it with defaults if missing.
    /// Returns `(config, created_default)`.
    pub fn load_or_create(path: &Path) -> (Self, bool) {
        if let Ok(text) = std::fs::read_to_string(path) {
            let cfg = Self::parse_ini(&text);
            cfg.apply_live_toggles();
            return (cfg, false);
        }
        let cfg = Self::default();
        cfg.apply_live_toggles();
        let _ = cfg.save(path);
        (cfg, true)
    }

    /// Persists this config to `path`, creating parent directories as needed.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, self.to_ini_string())
    }
}

/// Sanitizes a player name: strips control characters, trims, clamps to `MAX_NAME_BYTES` UTF-8
/// bytes, and falls back to `"Player"` when empty.
pub fn sanitize_player_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if cleaned.is_empty() {
        return DEFAULT_PLAYER_NAME.into();
    }
    truncate_utf8_bytes(&cleaned, MAX_NAME_BYTES)
}

/// Sanitizes a saved server link/address (single line, no control chars, max 128 chars).
pub fn sanitize_server_address(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    normalize_tunnel_link(&clean).unwrap_or(clean)
}

/// Sanitizes the master server base URL: strips control characters, trims whitespace and any
/// trailing `/`, falling back to [`DEFAULT_MASTER_URL`] when empty.
pub fn sanitize_master_url(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect();
    let trimmed = clean.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        DEFAULT_MASTER_URL.into()
    } else {
        trimmed.to_owned()
    }
}

/// Sanitizes `[debug] mirror_model` (single-line model name or 64-bit hex hash, max 64 chars).
pub fn sanitize_mirror_model(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect()
}

/// Repairs a mistyped Cloudflare quick-tunnel link into `https://<name>.trycloudflare.com`:
/// missing scheme, missing/garbled `.com` (`name.trycloudflare`, `name.trycloudflare.co`),
/// a stray `:port` or path. Returns `None` for anything that isn't a trycloudflare link.
pub fn normalize_tunnel_link(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if !lower.contains("trycloudflare") {
        return None;
    }
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .or_else(|| lower.strip_prefix("wss://"))
        .or_else(|| lower.strip_prefix("ws://"))
        .unwrap_or(&lower);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    let name = host.split(".trycloudflare").next().unwrap_or("").trim_matches('.');
    let valid = !name.is_empty()
        && !name.contains('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid.then(|| format!("https://{name}.trycloudflare.com"))
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    s[..end].to_string()
}

fn strip_inline_comment(raw: &str) -> &str {
    // Only treat `;` or `#` preceded by whitespace (or at start) as inline comments so URLs
    // containing `#` or `;` inside `last_server` are preserved intact.
    let bytes = raw.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if (b == b';' || b == b'#') && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &raw[..i];
        }
    }
    raw
}

pub fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_offset_pct(raw: &str) -> Option<i8> {
    let trimmed = raw.trim().trim_end_matches('%').trim();
    let v = trimmed.parse::<i16>().ok()?;
    Some(v.clamp(i16::from(MIN_OFFSET_PCT), i16::from(MAX_OFFSET_PCT)) as i8)
}

/// Default UI Scale: 125 % reads better than the bare resolution size.
pub const DEFAULT_UI_SCALE_PCT: u16 = 125;

/// Parses a UI scale as a percentage (`125`, `125%`) or a multiplier (`1.25`), clamped to
/// 50..=200 %.
fn parse_scale_pct(raw: &str) -> Option<u16> {
    let v = raw.trim().trim_end_matches('%').trim().parse::<f32>().ok()?;
    if !v.is_finite() || v <= 0.0 {
        return None;
    }
    let pct = if v <= 4.0 { v * 100.0 } else { v };
    Some((pct.round() as u16).clamp(UI_SCALE_MIN_PCT, UI_SCALE_MAX_PCT))
}

/// Parses a Win32 virtual-key code from hex (`0x7A`), decimal (`122`), or key name (`F11`, `F3`).
pub fn parse_vk(raw: &str) -> Option<u32> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // A single letter or digit is that key (`T`, `y`, `7`).
    if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(u32::from(s.as_bytes()[0].to_ascii_uppercase()));
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        let v = u32::from_str_radix(hex, 16).ok()?;
        return (1..=0xFE).contains(&v).then_some(v);
    }
    if let Ok(v) = s.parse::<u32>() {
        return (1..=0xFE).contains(&v).then_some(v);
    }
    let upper = s.to_ascii_uppercase();
    if let Some(fnum) = upper.strip_prefix('F')
        && let Ok(n) = fnum.parse::<u32>()
        && (1..=24).contains(&n)
    {
        return Some(0x70 + (n - 1));
    }
    if let Some(num) = upper
        .strip_prefix("NUMPAD")
        .or_else(|| upper.strip_prefix("NUM"))
    {
        if num.len() == 1 && num.as_bytes()[0].is_ascii_digit() {
            return Some(0x60 + u32::from(num.as_bytes()[0] - b'0'));
        }
        match num {
            "*" | "MUL" | "MULTIPLY" => return Some(0x6A),
            "+" | "ADD" | "PLUS" => return Some(0x6B),
            "-" | "SUB" | "SUBTRACT" | "MINUS" => return Some(0x6D),
            "." | "DEC" | "DECIMAL" => return Some(0x6E),
            "/" | "DIV" | "DIVIDE" => return Some(0x6F),
            _ => {}
        }
    }
    match upper.as_str() {
        "INSERT" | "INS" => Some(0x2D),
        "DELETE" | "DEL" => Some(0x2E),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        _ => None,
    }
}

pub fn vk_display_name(vk: u32) -> String {
    if (0x70..=0x87).contains(&vk) {
        return format!("F{}", vk - 0x70 + 1);
    }
    if (0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk) {
        return char::from(vk as u8).to_string();
    }
    if (0x60..=0x69).contains(&vk) {
        return format!("Num{}", vk - 0x60);
    }
    match vk {
        0x09 => "Tab".into(),
        0x13 => "Pause".into(),
        0x20 => "Space".into(),
        0x2C => "PrintScreen".into(),
        0x6A => "Num*".into(),
        0x6B => "Num+".into(),
        0x6D => "Num-".into(),
        0x6E => "Num.".into(),
        0x6F => "Num/".into(),
        0x91 => "ScrollLock".into(),
        0xBA => ";".into(),
        0xBB => "=".into(),
        0xBC => ",".into(),
        0xBD => "-".into(),
        0xBE => ".".into(),
        0xBF => "/".into(),
        0xC0 => "`".into(),
        0xDB => "[".into(),
        0xDC => "\\".into(),
        0xDD => "]".into(),
        0xDE => "'".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        _ => format!("0x{vk:02X}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mistyped_tunnel_links_are_repaired() {
        let want = "https://luxury-addressing-eventually-animation.trycloudflare.com";
        for raw in [
            "luxury-addressing-eventually-animation.trycloudflare:27460",
            "luxury-addressing-eventually-animation.trycloudflare",
            "luxury-addressing-eventually-animation.trycloudflare.co",
            "https://luxury-addressing-eventually-animation.trycloudflare.com/",
            "  Luxury-Addressing-Eventually-Animation.trycloudflare.com  ",
            "http://luxury-addressing-eventually-animation.trycloudflare.com:443/x",
        ] {
            assert_eq!(super::sanitize_server_address(raw), want, "{raw}");
        }
        assert_eq!(super::sanitize_server_address("203.0.113.5:27460"), "203.0.113.5:27460");
        assert_eq!(super::normalize_tunnel_link("trycloudflare.com"), None);
    }

    use super::*;
    use tempfile::tempdir;

    #[test]
    fn load_or_create_writes_defaults_and_roundtrips() {
        let dir = tempdir().expect("tempdir");
        let ini_path = dir.path().join("GotTwoApplesMP").join("mp.ini");
        assert!(!ini_path.exists());

        let (cfg, created) = MpConfig::load_or_create(&ini_path);
        assert!(created);
        assert!(ini_path.exists());
        assert_eq!(cfg, MpConfig::default());
        assert!(cfg.empty_world, "empty_world must default to true");
        assert_eq!(cfg.menu_key, 0x7A);
        assert_eq!(cfg.pad_combo, PadCombo::RbDpadRight);
        assert_eq!(cfg.pad_combo.larp_mask(), LARP_BTN_RB | LARP_BTN_DPAD_RIGHT);

        // Mutate every field, save, and reload.
        let edited = MpConfig {
            player_name: "Tide".into(),
            menu_key: 0x72, // F3
            pad_combo: PadCombo::LbDpadRight,
            show_hud: false,
            profile: true,
            empty_world: false,
            world_mode: WorldMode::Shared,
            chat_key: 0x59,
            chat_background: false,
            nameplates: false,
            player_blips: false,
            ui_anchor: MenuAnchor::TopRight,
            ui_offset_x: -10,
            ui_offset_y: 15,
            ui_scale_pct: 125,
            public: true,
            use_tunnel: true,
            server_port: 27477,
            max_players: 16,
            last_server: "https://demo-123.trycloudflare.com".into(),
            master_url: "https://custom.master.example".into(),
            pose_sync: false,
            skeleton_probe: true,
            mirror_ped: true,
            mirror_model: "0x6b13b6b43f959856".into(),
            skeleton_probe_key: 0x21, // PageUp
            mirror_model_key: 0x22,   // PageDown
            mirror_teleport_key: 0x24, // Home (default is End / 0x23)
            skeleton_dump_key: 0x23,  // End
            pose_direct_local: true,
            research_probe: true,
            census_key: 0x61,              // Num1
            robbery_probe_key: 0x62,       // Num2
            store_marker_key: 0x63,        // Num3
            mission_lock_toggle_key: 0x64, // Num4
        };
        edited.save(&ini_path).expect("save mp.ini");

        let (reloaded, created_again) = MpConfig::load_or_create(&ini_path);
        assert!(!created_again);
        assert_eq!(reloaded, edited);
        assert!(!reloaded.empty_world);
        assert!(!reloaded.nameplates && !reloaded.player_blips);
        assert_eq!(reloaded.chat_key, 0x59, "chat_key = Y round-trips");
        assert_eq!(super::parse_vk("t"), Some(0x54));
        assert_eq!(super::vk_display_name(0x54), "T");
        assert!(!live_empty_world());
        assert_eq!(live_world_mode(), WorldMode::Shared);
        assert!(!live_pose_sync());
        set_live_empty_world(true);
        set_live_world_mode(WorldMode::Empty);
        set_live_pose_sync(true);
    }

    #[test]
    fn parse_ini_accepts_key_names_comments_and_handles_bad_values() {
        let raw = r#"
            # User edited file
            [mp]
            player_name =   ViceDriver   ; trailing comment
            menu_key = F3
            pad_combo = RB + D-pad Right
            show_hud = yes
            profile = 1
            empty_world = false
            last_server = 192.168.1.50:7777
            master_url = https://servers.hykits.club///  ; trailing slashes trimmed
            [server]
            public = on
            use_tunnel = false
        "#;
        let cfg = MpConfig::parse_ini(raw);
        assert_eq!(cfg.player_name, "ViceDriver");
        assert_eq!(cfg.menu_key, 0x72);
        assert_eq!(cfg.pad_combo, PadCombo::RbDpadRight);
        assert!(cfg.show_hud);
        assert!(cfg.profile);
        assert!(!cfg.empty_world);
        assert!(cfg.public);
        assert!(!cfg.use_tunnel);
        assert_eq!(cfg.last_server, "192.168.1.50:7777");
        assert_eq!(cfg.master_url, "https://servers.hykits.club");

        // Garbage values fall back cleanly to defaults without panicking.
        let broken = "menu_key = not_a_key\npad_combo = bogus\nshow_hud = maybe\nempty_world = bogus\nplayer_name =   \nmaster_url =   ///  \n";
        let fallback = MpConfig::parse_ini(broken);
        assert_eq!(fallback, MpConfig::default());
        assert!(fallback.empty_world);
        assert_eq!(fallback.master_url, DEFAULT_MASTER_URL);
    }

    #[test]
    fn player_name_clamps_to_proto_max_utf8_bytes() {
        let long = "A".repeat(80);
        let sanitized = sanitize_player_name(&long);
        assert_eq!(sanitized.len(), MAX_NAME_BYTES);

        // Multi-byte UTF-8 characters must not split mid-codepoint.
        let unicode = "é".repeat(40); // 2 bytes each
        let u_sanitized = sanitize_player_name(&unicode);
        assert!(u_sanitized.len() <= MAX_NAME_BYTES);
        assert_eq!(u_sanitized.len(), 32);
    }

    #[test]
    fn ui_placement_defaults_parse_clamping_and_roundtrip() {
        let def = MpConfig::default();
        assert_eq!(def.ui_anchor, MenuAnchor::Left);
        assert_eq!(def.ui_offset_x, 0);
        assert_eq!(def.ui_offset_y, -25);

        let raw = r#"
            [mp]
            ui_anchor = bottom-right
            ui_offset_x = +75%
            ui_offset_y = -99%
        "#;
        let parsed = MpConfig::parse_ini(raw);
        assert_eq!(parsed.ui_anchor, MenuAnchor::BottomRight);
        assert_eq!(parsed.ui_offset_x, MAX_OFFSET_PCT);
        assert_eq!(parsed.ui_offset_y, MIN_OFFSET_PCT);

        let serialized = parsed.to_ini_string();
        let reparsed = MpConfig::parse_ini(&serialized);
        assert_eq!(reparsed.ui_anchor, MenuAnchor::BottomRight);
        assert_eq!(reparsed.ui_offset_x, MAX_OFFSET_PCT);
        assert_eq!(reparsed.ui_offset_y, MIN_OFFSET_PCT);

        assert_eq!(def.ui_scale_pct, 125);
        for (raw, want) in [("125", 125), ("150%", 150), ("1.75", 175), ("10", 50), ("900", 200)] {
            let cfg = MpConfig::parse_ini(&format!("ui_scale = {raw}\n"));
            assert_eq!(cfg.ui_scale_pct, want, "ui_scale = {raw}");
            assert_eq!(MpConfig::parse_ini(&cfg.to_ini_string()).ui_scale_pct, want, "round trip {raw}");
        }
        assert_eq!(MpConfig::parse_ini("ui_scale = big\n").ui_scale_pct, 125);
        assert_eq!(MpConfig::parse_ini("").ui_scale_pct, 125, "missing key uses the default");
        assert_eq!(MpConfig::parse_ini("ui_scale = 100\n").ui_scale_pct, 100, "saved value is kept");

        let garbage = "ui_anchor = nowhere\nui_offset_x = abc\nui_offset_y = xyz\n";
        let fb = MpConfig::parse_ini(garbage);
        assert_eq!(fb.ui_anchor, MenuAnchor::Left);
        assert_eq!(fb.ui_offset_x, 0);
        assert_eq!(fb.ui_offset_y, -25);
    }

    #[test]
    fn debug_pose_flags_default_off_and_roundtrip() {
        let def = MpConfig::default();
        assert!(!def.skeleton_probe);
        assert!(!def.mirror_ped);
        assert!(!def.any_pose_debug_enabled());
        assert!(def.mirror_model.is_empty());
        assert_eq!(def.skeleton_probe_key, 0x24); // Home
        assert_eq!(def.mirror_model_key, 0x2E); // Delete
        assert_eq!(def.skeleton_dump_key, 0x2D); // Insert
        assert_eq!(def.skeleton_probe_key, DEFAULT_SKELETON_PROBE_KEY_VK);
        assert_eq!(def.mirror_model_key, DEFAULT_MIRROR_MODEL_KEY_VK);
        assert_eq!(def.skeleton_dump_key, DEFAULT_SKELETON_DUMP_KEY_VK);
        assert!(!def.pose_direct_local);

        let raw = r#"
            [debug]
            skeleton_probe = true
            mirror_ped = on
            mirror_model = lucia ; switch to Lucia
            skeleton_probe_key = Home
            mirror_model_key = Delete
            skeleton_dump_key = Insert
            pose_direct_local = true
        "#;
        let parsed = MpConfig::parse_ini(raw);
        assert!(parsed.skeleton_probe);
        assert!(parsed.mirror_ped);
        assert!(parsed.any_pose_debug_enabled());
        assert_eq!(parsed.mirror_model, "lucia");
        assert_eq!(parsed.skeleton_probe_key, 0x24);
        assert_eq!(parsed.mirror_model_key, 0x2E);
        assert_eq!(parsed.skeleton_dump_key, 0x2D);
        assert!(parsed.pose_direct_local);

        let reparsed = MpConfig::parse_ini(&parsed.to_ini_string());
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn debug_research_probe_flags_default_off_and_roundtrip() {
        let def = MpConfig::default();
        assert!(!def.research_probe);
        assert_eq!(def.census_key, DEFAULT_CENSUS_KEY_VK);
        assert_eq!(def.robbery_probe_key, DEFAULT_ROBBERY_PROBE_KEY_VK);
        assert_eq!(def.store_marker_key, DEFAULT_STORE_MARKER_KEY_VK);
        assert_eq!(
            def.mission_lock_toggle_key,
            DEFAULT_MISSION_LOCK_TOGGLE_KEY_VK
        );

        let raw = r#"
            [debug]
            research_probe = true
            census_key = PageUp
            robbery_probe_key = PageDown
            store_marker_key = Num7
            mission_lock_toggle_key = NumPad9
        "#;
        let parsed = MpConfig::parse_ini(raw);
        assert!(parsed.research_probe);
        assert_eq!(parsed.census_key, 0x21);
        assert_eq!(parsed.robbery_probe_key, 0x22);
        assert_eq!(parsed.store_marker_key, 0x67);
        assert_eq!(parsed.mission_lock_toggle_key, 0x69);
        assert_eq!(parse_vk("Num+"), Some(0x6B));
        assert_eq!(parse_vk("Num-"), Some(0x6D));

        let reparsed = MpConfig::parse_ini(&parsed.to_ini_string());
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn world_mode_defaults_empty_roundtrips_and_gates_ambient_caps() {
        let def = MpConfig::default();
        assert_eq!(def.world_mode, WorldMode::Empty);
        assert_eq!(def.advertised_caps(), gottwoapples_mp_proto::caps::ALL_V3);
        assert_eq!(def.advertised_caps() & (CAP_AMBIENT_TRAFFIC | CAP_AMBIENT_PEDS), 0);

        let shared = MpConfig::parse_ini("[world]\nmode = shared ; enable shared world\n");
        assert_eq!(shared.world_mode, WorldMode::Shared);
        assert_eq!(
            shared.advertised_caps(),
            gottwoapples_mp_proto::caps::ALL_V3 | CAP_AMBIENT_TRAFFIC | CAP_AMBIENT_PEDS
        );
        assert_eq!(MpConfig::parse_ini(&shared.to_ini_string()).world_mode, WorldMode::Shared);

        let solo = MpConfig::parse_ini("[world]\nmode = solo\n");
        assert_eq!(solo.world_mode, WorldMode::Solo);
        assert_eq!(solo.advertised_caps() & (CAP_AMBIENT_TRAFFIC | CAP_AMBIENT_PEDS), 0);
        assert_eq!(MpConfig::parse_ini(&solo.to_ini_string()).world_mode, WorldMode::Solo);

        // `mode = shared` outside `[world]` must not override world_mode.
        let wrong_section = MpConfig::parse_ini("[mp]\nmode = shared\n");
        assert_eq!(wrong_section.world_mode, WorldMode::Empty);

        // Invalid value falls back to default Empty.
        let invalid = MpConfig::parse_ini("[world]\nmode = bogus\n");
        assert_eq!(invalid.world_mode, WorldMode::Empty);
    }
}
