// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust MP menu, live HUD, Host/Join/Leave pages, settings, and About page wiring on top of
//! `gottwoapples-mp-ui`.
//!
//! Zero Win32 or D3D12 dependencies so every interaction (F11 open/close, Host/Join/Leave,
//! Public+Tunnel privacy confirm dialog, Connected HUD, Preview HUD, Profiler toggle, About fields)
//! can be verified deterministically in unit tests.

use gottwoapples_mp_proto::MP_VERSION;
use gottwoapples_mp_ui::{
    ConfirmDialog, Hud, InputEvent, InputState, Menu, MenuItem, MenuItemKind, MenuPage, PressTimer,
    TextInputField, UiAction, UiState, handle_ui_input,
};

use crate::config::{
    MpConfig, sanitize_player_name, sanitize_server_address, set_live_empty_world,
};
use crate::host::HostStatusSnapshot;
use crate::session::{SessionSnapshot, SessionState, parse_join_target};

/// Confirm dialog ID shown when turning `Public` on while `Cloudflare Tunnel` is off.
pub const CONFIRM_PUBLIC_NO_TUNNEL_ID: &str = "confirm_public_no_tunnel";

/// Exact privacy warning text required when turning Public on without Cloudflare Tunnel.
pub const PUBLIC_NO_TUNNEL_MESSAGE: &str =
    "Your IP address will be visible to everyone in the server browser. Turn on Cloudflare Tunnel to hide it.";

const MAX_PLAYERS_CHOICES: &[u8] = &[2, 4, 8, 12, 16, 32];

/// Live diagnostics shown on the About page.
#[derive(Clone, Debug, PartialEq)]
pub struct AboutSnapshot {
    pub load_path: String,
    pub our_menu_detected: bool,
    pub hookhub_owner: String,
    pub player_pos: Option<[f32; 3]>,
}

impl Default for AboutSnapshot {
    fn default() -> Self {
        Self {
            load_path: String::new(),
            our_menu_detected: false,
            hookhub_owner: "Pending".into(),
            player_pos: None,
        }
    }
}

/// High-level session action requested by the user through the MP menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuSessionAction {
    StartHosting,
    StopHosting,
    CopyHostLink(String),
    Join(String),
    Leave,
}

/// Side effects requested by [`MpMenuController`] after processing input events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuSideEffects {
    /// Persist updated [`MpConfig`] to `mp.ini`.
    pub save_config: bool,
    /// Profiler toggle changed to `Some(enabled)`.
    pub profiler_changed: Option<bool>,
    /// Empty World toggle changed to `Some(enabled)`.
    pub empty_world_changed: Option<bool>,
    /// Menu closed on this step (caller should arm brief Esc/Backspace release latch).
    pub menu_closed: bool,
    /// Active text input finished/cancelled on this step (arm brief Enter/Esc release latch).
    pub text_edit_ended: bool,
    /// Session or hosting action requested by the user.
    pub session_action: Option<MenuSessionAction>,
}

/// Pure-Rust controller owning `UiState`, `PressTimer`, `MpConfig`, and MP menu/HUD rules.
pub struct MpMenuController {
    pub ui: UiState,
    pub timer: PressTimer,
    pub config: MpConfig,
    pub preview_hud: bool,
    about: AboutSnapshot,
    session: SessionSnapshot,
    host: HostStatusSnapshot,
    hud_notice: Option<String>,
    host_copy_feedback: Option<String>,
}

impl MpMenuController {
    pub fn new(config: MpConfig, about: AboutSnapshot) -> Self {
        set_live_empty_world(config.empty_world);
        let host = HostStatusSnapshot::idle(config.use_tunnel);
        let mut ui = UiState::new();
        ui.menu = build_mp_menu(&config, false, &about, &host);
        ui.set_hud_visible(true);
        let mut ctrl = Self {
            ui,
            timer: PressTimer::new(),
            config,
            preview_hud: false,
            about,
            session: SessionSnapshot::default(),
            host,
            hud_notice: None,
            host_copy_feedback: None,
        };
        ctrl.refresh_hud();
        ctrl
    }

    /// Returns the formatted version badge (`"MP 1.0.0"`).
    pub fn version_badge() -> String {
        format!("MP {MP_VERSION}")
    }

    /// Returns the formatted Gate 1 Preview HUD top-left string:
    /// `— ms · 1/8 · Host: <player name>`.
    pub fn format_preview_top_left(player_name: &str) -> String {
        format!("\u{2014} ms \u{00B7} 1/8 \u{00B7} Host: {player_name}")
    }

    /// Formats the live connected HUD top-left string:
    /// `46 ms · 3/8 · Host: Tide` (with optional ` · <notice>` suffix while a presence notice is active).
    pub fn format_connected_top_left(
        rtt_ms: Option<u32>,
        players: usize,
        max_players: u8,
        host_name: &str,
        notice: Option<&str>,
    ) -> String {
        let players_u16 = players.min(usize::from(u16::MAX)) as u16;
        let max_u16 = u16::from(max_players.max(1));
        let mut line = match rtt_ms {
            Some(rtt) => Hud::format_status(rtt, players_u16, max_u16, host_name),
            None => format!("\u{2014} ms \u{00B7} {players_u16}/{max_u16} \u{00B7} Host: {host_name}"),
        };
        if let Some(n) = notice
            && !n.is_empty()
        {
            line.push_str(" \u{00B7} ");
            line.push_str(n);
        }
        line
    }

    /// Formats a local player position for the About page (`"pos x, y, z"`).
    pub fn format_player_pos(pos: Option<[f32; 3]>) -> String {
        match pos {
            Some([x, y, z]) => format!("pos {x:.1}, {y:.1}, {z:.1}"),
            None => "pos \u{2014} (waiting)".into(),
        }
    }

    /// Updates live session state, host server status, and optional HUD presence notice.
    pub fn sync_session(
        &mut self,
        session: &SessionSnapshot,
        host: &HostStatusSnapshot,
        hud_notice: Option<&str>,
    ) {
        let session_changed = self.session != *session;
        let host_changed = self.host != *host;
        let notice_changed = self.hud_notice.as_deref() != hud_notice;

        if !session_changed && !host_changed && !notice_changed {
            return;
        }

        let prev_connected = self.session.is_connected();
        let prev_state = self.session.state.clone();
        self.session = session.clone();
        if host_changed {
            self.host_copy_feedback = None;
            self.host = host.clone();
        }
        self.hud_notice = hud_notice.map(str::to_owned);

        let now_connected = self.session.is_connected();
        if prev_connected != now_connected {
            self.sync_root_leave_item(now_connected);
        }

        if host_changed {
            self.sync_host_page();
        }

        if prev_state != self.session.state {
            let status_text = match &self.session.state {
                SessionState::Idle => "Ready".to_owned(),
                SessionState::Connecting { target } => format!("Connecting to {target}..."),
                SessionState::Connected => {
                    let srv = if self.session.server_name.is_empty() {
                        "server"
                    } else {
                        self.session.server_name.as_str()
                    };
                    format!("Connected to {srv}")
                }
                SessionState::Disconnected { reason } => reason.clone(),
            };
            self.set_label_value("join", "join_status", &status_text);
        }

        self.refresh_hud();
    }

    /// Shows temporary feedback on the Host page after pressing "Copy Link".
    pub fn set_host_copy_feedback(&mut self, msg: impl Into<String>) {
        let text = msg.into();
        self.host_copy_feedback = Some(text.clone());
        self.set_label_value("host", "host_note", &text);
    }

    /// Shows a plain-text error on the Join page status line.
    pub fn set_join_status(&mut self, msg: &str) {
        self.set_label_value("join", "join_status", msg);
    }

    /// Steps held digital input (`PressTimer`) and applies all resulting actions.
    pub fn step_held(&mut self, input: InputState, now_ms: u64) -> MenuSideEffects {
        let was_open = self.ui.menu.is_open();
        let was_typing = self.ui.is_typing_text();
        let actions = self.timer.step_ui(input, now_ms, &mut self.ui);
        let mut fx = MenuSideEffects::default();
        for act in actions {
            self.apply_action(act, &mut fx);
        }
        if was_open && !self.ui.menu.is_open() {
            fx.menu_closed = true;
        }
        if was_typing && !self.ui.is_typing_text() {
            fx.text_edit_ended = true;
        }
        self.refresh_hud();
        fx
    }

    /// Applies a single discrete [`InputEvent`] (typing, Ctrl+V paste, cursor keys, tests).
    pub fn handle_event(&mut self, event: InputEvent) -> MenuSideEffects {
        let was_open = self.ui.menu.is_open();
        let was_typing = self.ui.is_typing_text();
        let is_paste = matches!(event, InputEvent::Paste(_));
        let action = handle_ui_input(&mut self.ui, event);
        let mut fx = MenuSideEffects::default();

        if let Some(act) = action {
            self.apply_action(act, &mut fx);
        }

        // If the user pasted directly into the highlighted Join address field while not in edit
        // mode, persist `last_server` right away so Ctrl+V alone already updates `mp.ini`.
        if is_paste
            && !was_typing
            && self.ui.menu.is_open()
            && self.ui.menu.current_page_id() == "join"
            && let Some(val) = self.read_text_field("join", "join_address")
        {
            let clean = sanitize_server_address(&val);
            if self.config.last_server != clean {
                self.config.last_server = clean;
                fx.save_config = true;
                self.set_label_value("join", "join_status", "Ready (press Connect to join)");
            }
        }

        if was_open && !self.ui.menu.is_open() {
            fx.menu_closed = true;
        }
        if was_typing && !self.ui.is_typing_text() {
            fx.text_edit_ended = true;
        }
        self.refresh_hud();
        fx
    }

    /// Updates the About page fields only when values change (avoids unnecessary UI rebuilds).
    pub fn update_about(&mut self, snapshot: AboutSnapshot) {
        if self.about == snapshot {
            return;
        }
        self.about = snapshot;
        if self.ui.menu.is_open() {
            self.sync_about_labels();
        }
    }

    /// Recomputes corner HUD text:
    /// - While connected: always shows top-left `<rtt> ms · <n>/<max> · Host: <host>` (plus any
    ///   short presence notice) and bottom-right `MP 1.0.0`.
    /// - While disconnected: preserves Gate 1 rules (Preview HUD toggle, bottom-right version
    ///   while menu is open and `show_hud` is on, 0 quads when closed and Preview HUD is off).
    pub fn refresh_hud(&mut self) {
        if self.session.is_connected() {
            let host_display = if self.session.host_name.is_empty() {
                self.config.player_name.as_str()
            } else {
                self.session.host_name.as_str()
            };
            let top_left = Self::format_connected_top_left(
                self.session.rtt_ms,
                self.session.player_count,
                self.session.max_players,
                host_display,
                self.hud_notice.as_deref(),
            );
            let hud = Hud::new(top_left, Self::version_badge());
            self.ui.set_hud(hud);
        } else if self.preview_hud {
            let hud = Hud::new(
                Self::format_preview_top_left(&self.config.player_name),
                Self::version_badge(),
            );
            self.ui.set_hud(hud);
        } else if self.ui.menu.is_open() && self.config.show_hud {
            let hud = Hud::new("", Self::version_badge());
            self.ui.set_hud(hud);
        } else {
            self.ui.clear_hud();
        }
    }

    fn apply_action(&mut self, action: UiAction, fx: &mut MenuSideEffects) {
        match action {
            UiAction::Opened => {
                self.sync_about_labels();
                self.sync_host_page();
            }
            UiAction::Closed => {
                fx.menu_closed = true;
            }
            UiAction::PageChanged(page_id) => {
                if page_id == "about" {
                    self.sync_about_labels();
                } else if page_id == "host" {
                    self.sync_host_page();
                }
            }
            UiAction::Triggered(id) => match id.as_str() {
                "join_connect" => {
                    let raw = self
                        .read_text_field("join", "join_address")
                        .unwrap_or_default();
                    let clean = sanitize_server_address(&raw);
                    match parse_join_target(&clean) {
                        Ok(target) => {
                            if self.config.last_server != clean {
                                self.config.last_server = clean.clone();
                                fx.save_config = true;
                            }
                            self.set_label_value(
                                "join",
                                "join_status",
                                &format!("Connecting to {}...", target.display()),
                            );
                            fx.session_action = Some(MenuSessionAction::Join(clean));
                        }
                        Err(err) => {
                            self.set_label_value("join", "join_status", &err);
                        }
                    }
                }
                "host_start" => {
                    self.host_copy_feedback = None;
                    fx.session_action = Some(MenuSessionAction::StartHosting);
                }
                "host_stop" => {
                    self.host_copy_feedback = None;
                    fx.session_action = Some(MenuSessionAction::StopHosting);
                }
                "host_copy_link" => {
                    if let Some(link) = self.host.share_link.clone() {
                        fx.session_action = Some(MenuSessionAction::CopyHostLink(link));
                    } else {
                        self.set_host_copy_feedback("No share link ready yet");
                    }
                }
                "leave" => {
                    fx.session_action = Some(MenuSessionAction::Leave);
                }
                _ => {}
            },
            UiAction::TextSubmitted { id, value } => match id.as_str() {
                "join_address" => {
                    let clean = sanitize_server_address(&value);
                    self.set_text_field("join", "join_address", &clean);
                    self.config.last_server = clean.clone();
                    fx.save_config = true;
                    let msg = if clean.is_empty() {
                        "Cleared saved address"
                    } else {
                        "Ready (press Connect to join)"
                    };
                    self.set_label_value("join", "join_status", msg);
                }
                "settings_name" => {
                    let clean = sanitize_player_name(&value);
                    self.set_text_field("settings", "settings_name", &clean);
                    if self.config.player_name != clean {
                        self.config.player_name = clean;
                        fx.save_config = true;
                    }
                }
                "settings_port" => {
                    if let Ok(port) = value.trim().parse::<u16>()
                        && port != 0
                    {
                        if self.config.server_port != port {
                            self.config.server_port = port;
                            fx.save_config = true;
                        }
                        self.set_text_field("settings", "settings_port", &port.to_string());
                    } else {
                        // Revert invalid port input to current valid value.
                        let cur = self.config.server_port.to_string();
                        self.set_text_field("settings", "settings_port", &cur);
                    }
                }
                _ => {}
            },
            UiAction::ToggleChanged { id, value } => match id.as_str() {
                "settings_public" => {
                    if value && !self.config.use_tunnel {
                        // Revert toggle until the user explicitly confirms the privacy warning.
                        self.set_toggle_value("settings", "settings_public", false);
                        self.ui.with_menu_mut(|m| {
                            m.show_confirm(
                                ConfirmDialog::new(
                                    CONFIRM_PUBLIC_NO_TUNNEL_ID,
                                    "Public Server Warning",
                                    PUBLIC_NO_TUNNEL_MESSAGE,
                                )
                                .with_labels("Turn On Public", "Cancel"),
                            );
                        });
                    } else {
                        self.config.public = value;
                        fx.save_config = true;
                    }
                }
                "settings_tunnel" => {
                    self.config.use_tunnel = value;
                    fx.save_config = true;
                    if !self.host.active {
                        self.host = HostStatusSnapshot::idle(value);
                        self.sync_host_page();
                    }
                }
                "settings_preview_hud" => {
                    self.preview_hud = value;
                }
                "settings_profiler" => {
                    self.config.profile = value;
                    fx.save_config = true;
                    fx.profiler_changed = Some(value);
                }
                "settings_empty_world" => {
                    self.config.empty_world = value;
                    set_live_empty_world(value);
                    fx.save_config = true;
                    fx.empty_world_changed = Some(value);
                }
                _ => {}
            },
            UiAction::ChoiceChanged { id, index, .. } => {
                if id == "settings_max_players"
                    && let Some(&n) = MAX_PLAYERS_CHOICES.get(index)
                    && self.config.max_players != n
                {
                    self.config.max_players = n;
                    fx.save_config = true;
                }
            }
            UiAction::Confirmed(id) => {
                if id == CONFIRM_PUBLIC_NO_TUNNEL_ID {
                    self.config.public = true;
                    self.set_toggle_value("settings", "settings_public", true);
                    fx.save_config = true;
                }
            }
            UiAction::Cancelled(id) => {
                if id == CONFIRM_PUBLIC_NO_TUNNEL_ID {
                    self.config.public = false;
                    self.set_toggle_value("settings", "settings_public", false);
                }
            }
            UiAction::ServerSelected(_) => {}
        }
    }

    fn sync_root_leave_item(&mut self, connected: bool) {
        self.ui.with_menu_mut(|m| {
            if let Some(root) = m.page_mut("root") {
                let has_leave = root.items.iter().any(|i| i.id == "leave");
                if connected && !has_leave {
                    root.items.push(MenuItem::action("leave", "Leave"));
                } else if !connected && has_leave {
                    root.items.retain(|i| i.id != "leave");
                    if root.selected >= root.items.len()
                        || !root
                            .items
                            .get(root.selected)
                            .is_some_and(MenuItem::is_selectable)
                    {
                        root.select_first_selectable();
                    }
                }
                root.sync_scroll();
            }
        });
    }

    fn sync_host_page(&mut self) {
        let active = self.host.active;
        let can_copy = active && self.host.share_link.is_some();
        let status = self.host.status_line.clone();
        let note = self
            .host_copy_feedback
            .clone()
            .unwrap_or_else(|| self.host.note_line.clone());

        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("host") {
                for item in &mut page.items {
                    match item.id.as_str() {
                        "host_start" => item.enabled = !active,
                        "host_copy_link" => item.enabled = can_copy,
                        "host_stop" => item.enabled = active,
                        "host_status" => {
                            if let MenuItemKind::Label { value } = &mut item.kind {
                                *value = status.clone();
                            }
                        }
                        "host_note" => {
                            if let MenuItemKind::Label { value } = &mut item.kind {
                                *value = note.clone();
                            }
                        }
                        _ => {}
                    }
                }
                if !page
                    .items
                    .get(page.selected)
                    .is_some_and(MenuItem::is_selectable)
                {
                    page.select_first_selectable();
                }
            }
        });
    }

    fn sync_about_labels(&mut self) {
        let menu_str = if self.about.our_menu_detected {
            "Detected (bin\\dxgi.dll)"
        } else {
            "Not detected (standalone)"
        };
        let load_path = self.about.load_path.clone();
        let owner = self.about.hookhub_owner.clone();
        let pos_str = Self::format_player_pos(self.about.player_pos);

        self.set_label_value("about", "about_version", &Self::version_badge());
        self.set_label_value("about", "about_load_path", &load_path);
        self.set_label_value("about", "about_menu_detected", menu_str);
        self.set_label_value("about", "about_hub_owner", &owner);
        self.set_label_value("about", "about_player_pos", &pos_str);
    }

    fn read_text_field(&self, page_id: &str, item_id: &str) -> Option<String> {
        let page = self.ui.menu.page(page_id)?;
        let item = page.items.iter().find(|i| i.id == item_id)?;
        match &item.kind {
            MenuItemKind::TextInput(f) => Some(f.value.clone()),
            _ => None,
        }
    }

    fn set_text_field(&mut self, page_id: &str, item_id: &str, val: &str) {
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut(page_id)
                && let Some(item) = page.items.iter_mut().find(|i| i.id == item_id)
                && let MenuItemKind::TextInput(f) = &mut item.kind
            {
                f.value = val.to_string();
                f.cursor = f.char_len();
            }
        });
    }

    fn set_toggle_value(&mut self, page_id: &str, item_id: &str, new_val: bool) {
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut(page_id)
                && let Some(item) = page.items.iter_mut().find(|i| i.id == item_id)
                && let MenuItemKind::Toggle { value, .. } = &mut item.kind
            {
                *value = new_val;
            }
        });
    }

    fn set_label_value(&mut self, page_id: &str, item_id: &str, new_val: &str) {
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut(page_id)
                && let Some(item) = page.items.iter_mut().find(|i| i.id == item_id)
                && let MenuItemKind::Label { value } = &mut item.kind
            {
                *value = new_val.to_string();
            }
        });
    }
}

fn max_players_choice_index(max_players: u8) -> usize {
    MAX_PLAYERS_CHOICES
        .iter()
        .position(|&v| v == max_players)
        .unwrap_or(2) // default index 2 => 8 players
}

fn build_mp_menu(
    config: &MpConfig,
    preview_hud: bool,
    about: &AboutSnapshot,
    host_status: &HostStatusSnapshot,
) -> Menu {
    let root = MenuPage::new(
        "root",
        "GotTwoApples MP",
        vec![
            MenuItem::submenu("server_browser", "Server Browser", "browser"),
            MenuItem::submenu("host", "Host", "host"),
            MenuItem::submenu("join", "Join by Link or Address", "join"),
            MenuItem::submenu("settings", "Settings", "settings"),
            MenuItem::submenu("about", "About", "about"),
        ],
    );

    let browser = MenuPage::new(
        "browser",
        "Server Browser",
        vec![MenuItem::label("browser_placeholder", "Coming soon", "")],
    );

    let host = MenuPage::new(
        "host",
        "Host",
        vec![
            MenuItem::action("host_start", "Start Hosting").with_enabled(!host_status.active),
            MenuItem::action("host_copy_link", "Copy Link")
                .with_enabled(host_status.active && host_status.share_link.is_some()),
            MenuItem::action("host_stop", "Stop Hosting").with_enabled(host_status.active),
            MenuItem::label("host_status", "Status", &host_status.status_line),
            MenuItem::label("host_note", "Network", &host_status.note_line),
        ],
    )
    .with_wide(true);

    let join = MenuPage::new(
        "join",
        "Join by Link or Address",
        vec![
            MenuItem::text_input(
                "join_address",
                "Link or Address",
                TextInputField::new("Paste link or IP:port (Ctrl+V)", 128)
                    .with_value(&config.last_server),
            ),
            MenuItem::action("join_connect", "Connect"),
            MenuItem::label("join_status", "Status", "Ready"),
        ],
    )
    .with_wide(true);

    let max_player_labels: Vec<String> = MAX_PLAYERS_CHOICES.iter().map(u8::to_string).collect();
    let settings = MenuPage::new(
        "settings",
        "Settings",
        vec![
            MenuItem::text_input(
                "settings_name",
                "Player Name",
                TextInputField::new("Enter player name", 32).with_value(&config.player_name),
            ),
            MenuItem::toggle("settings_public", "Public", config.public),
            MenuItem::toggle("settings_tunnel", "Cloudflare Tunnel", config.use_tunnel),
            MenuItem::toggle("settings_preview_hud", "Preview HUD", preview_hud),
            MenuItem::toggle("settings_profiler", "Profiler", config.profile),
            MenuItem::toggle(
                "settings_empty_world",
                "Empty World (no traffic / NPCs)",
                config.empty_world,
            ),
            MenuItem::choice(
                "settings_max_players",
                "Max Players",
                max_player_labels,
                max_players_choice_index(config.max_players),
            ),
            MenuItem::text_input(
                "settings_port",
                "Host Port",
                TextInputField::new("27460", 5).with_value(config.server_port.to_string()),
            ),
        ],
    )
    .with_wide(true);

    let menu_str = if about.our_menu_detected {
        "Detected (bin\\dxgi.dll)"
    } else {
        "Not detected (standalone)"
    };
    let about_page = MenuPage::new(
        "about",
        "About",
        vec![
            MenuItem::label("about_version", "Version", MpMenuController::version_badge()),
            MenuItem::label("about_load_path", "Load Path", &about.load_path),
            MenuItem::label("about_menu_detected", "Our Menu", menu_str),
            MenuItem::label("about_hub_owner", "HookHub Owner", &about.hookhub_owner),
            MenuItem::label(
                "about_player_pos",
                "Player",
                MpMenuController::format_player_pos(about.player_pos),
            ),
        ],
    )
    .with_wide(true);

    Menu::new(vec![root, browser, host, join, settings, about_page])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::DIRECT_HOST_NOTE;
    use gottwoapples_mp_ui::{FontAtlas, build_layout};

    fn test_controller_with_tunnel(use_tunnel: bool) -> MpMenuController {
        let mut cfg = MpConfig::default();
        cfg.player_name = "Tide".into();
        cfg.use_tunnel = use_tunnel;
        let about = AboutSnapshot {
            load_path: r"G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP.dll".into(),
            our_menu_detected: true,
            hookhub_owner: "dxgi.dll (Menu)".into(),
            player_pos: Some([120.5, -340.2, 18.0]),
        };
        MpMenuController::new(cfg, about)
    }

    fn test_controller() -> MpMenuController {
        test_controller_with_tunnel(MpConfig::default().use_tunnel)
    }

    #[test]
    fn hud_is_invisible_when_closed_and_shows_version_or_preview_correctly() {
        let mut ctrl = test_controller();

        // Initially closed and Preview HUD off -> strictly invisible (0 quads).
        assert!(!ctrl.ui.is_visible());
        assert!(ctrl.ui.hud.is_empty());

        // Open menu -> bottom-right shows "MP 1.0.0", top-left stays empty.
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.is_open());
        assert_eq!(ctrl.ui.hud.top_left, "");
        assert_eq!(ctrl.ui.hud.bottom_right, "MP 1.0.0");

        // Navigate to Settings -> Preview HUD -> turn On.
        ctrl.handle_event(InputEvent::Down); // Host
        ctrl.handle_event(InputEvent::Down); // Join
        ctrl.handle_event(InputEvent::Down); // Settings
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "settings");

        ctrl.handle_event(InputEvent::Down); // Public
        ctrl.handle_event(InputEvent::Down); // Cloudflare Tunnel
        ctrl.handle_event(InputEvent::Down); // Preview HUD
        ctrl.handle_event(InputEvent::Select);
        assert!(ctrl.preview_hud);
        assert_eq!(ctrl.ui.hud.top_left, "— ms · 1/8 · Host: Tide");
        assert_eq!(ctrl.ui.hud.bottom_right, "MP 1.0.0");

        // Close menu -> Preview HUD stays visible with both corners.
        let fx = ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(fx.menu_closed);
        assert!(!ctrl.ui.menu.is_open());
        assert!(ctrl.ui.is_visible());
        assert_eq!(ctrl.ui.hud.top_left, "— ms · 1/8 · Host: Tide");
        assert_eq!(ctrl.ui.hud.bottom_right, "MP 1.0.0");

        // Verify layout renders the em-dash and middle dot without falling back to '?' and emits
        // zero background rectangles when menu is closed.
        let atlas = FontAtlas::builtin();
        assert!(atlas
            .glyph_in_tier(gottwoapples_mp_ui::FontTier::Small, '—')
            .is_some());
        let layout = build_layout(&ctrl.ui, &atlas, 1920, 1080);
        assert!(!layout.quads.is_empty());
        assert!(layout.quads.iter().all(|q| q.is_shadowed_text()));
    }

    #[test]
    fn connected_hud_shows_live_rtt_players_host_notice_and_leave_item() {
        let mut ctrl = test_controller();
        assert!(!ctrl.ui.is_visible());

        // Not connected -> no Leave item on root page.
        assert!(
            !ctrl
                .ui
                .menu
                .page("root")
                .unwrap()
                .items
                .iter()
                .any(|i| i.id == "leave")
        );

        let connected_snap = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Tide".into(),
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 3,
            rtt_ms: Some(46),
            clock_offset_ms: 0,
            is_hosting: true,
            target_display: "127.0.0.1:27460".into(),
            roster: vec![],
        };
        let host_snap = HostStatusSnapshot {
            active: true,
            use_tunnel: true,
            port: 27460,
            status_line: "Hosting · share link: https://vice-demo.trycloudflare.com".into(),
            note_line: "Public IP hidden via Cloudflare Tunnel".into(),
            share_link: Some("https://vice-demo.trycloudflare.com".into()),
        };

        ctrl.sync_session(&connected_snap, &host_snap, None);
        // Live HUD is always shown while connected, even when menu is closed.
        assert!(ctrl.ui.is_visible());
        assert_eq!(ctrl.ui.hud.top_left, "46 ms · 3/8 · Host: Tide");
        assert_eq!(ctrl.ui.hud.bottom_right, "MP 1.0.0");

        // With presence notice active.
        ctrl.sync_session(&connected_snap, &host_snap, Some("Alex joined"));
        assert_eq!(ctrl.ui.hud.top_left, "46 ms · 3/8 · Host: Tide · Alex joined");

        // Leave item is visible on root page while connected.
        assert!(
            ctrl.ui
                .menu
                .page("root")
                .unwrap()
                .items
                .iter()
                .any(|i| i.id == "leave")
        );

        // Open menu -> trigger Leave -> emits MenuSessionAction::Leave.
        ctrl.handle_event(InputEvent::ToggleOpen);
        ctrl.ui.menu.page_mut("root").unwrap().selected = 5;
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, Some(MenuSessionAction::Leave));

        // Disconnect returns to Gate 1 behavior (empty HUD when menu closed and preview off).
        ctrl.handle_event(InputEvent::ToggleOpen); // close menu
        ctrl.sync_session(
            &SessionSnapshot::default(),
            &HostStatusSnapshot::idle(false),
            None,
        );
        assert!(!ctrl.ui.is_visible());
        assert!(
            !ctrl
                .ui
                .menu
                .page("root")
                .unwrap()
                .items
                .iter()
                .any(|i| i.id == "leave")
        );
    }

    #[test]
    fn public_toggle_without_tunnel_shows_exact_confirm_dialog() {
        let mut ctrl = test_controller_with_tunnel(false);
        assert!(!ctrl.config.public);
        assert!(!ctrl.config.use_tunnel);

        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("settings"));

        // Move to "Public" row and turn it on while Tunnel is off.
        ctrl.handle_event(InputEvent::Down);
        assert_eq!(
            ctrl.ui
                .menu
                .current_page()
                .unwrap()
                .selected_item()
                .unwrap()
                .id,
            "settings_public"
        );
        let fx = ctrl.handle_event(InputEvent::Select);
        assert!(!fx.save_config);
        assert!(!ctrl.config.public, "must stay false until confirmed");

        let dlg = ctrl
            .ui
            .menu
            .confirm_dialog
            .as_ref()
            .expect("confirm dialog must appear");
        assert_eq!(dlg.id, CONFIRM_PUBLIC_NO_TUNNEL_ID);
        assert_eq!(dlg.message, PUBLIC_NO_TUNNEL_MESSAGE);
        assert!(!dlg.selected_confirm, "defaults safely to Cancel");

        // Cancelling keeps Public off.
        let fx_cancel = ctrl.handle_event(InputEvent::Select);
        assert!(!fx_cancel.save_config);
        assert!(ctrl.ui.menu.confirm_dialog.is_none());
        assert!(!ctrl.config.public);

        // Try again and confirm -> Public turns on and saves config.
        ctrl.handle_event(InputEvent::Select);
        assert!(ctrl.ui.menu.confirm_dialog.is_some());
        ctrl.handle_event(InputEvent::Right); // select confirm button
        let fx_ok = ctrl.handle_event(InputEvent::Select);
        assert!(fx_ok.save_config);
        assert!(ctrl.config.public);
        assert_eq!(
            ctrl.ui
                .menu
                .current_page()
                .unwrap()
                .selected_item()
                .unwrap()
                .right_text()
                .as_deref(),
            Some("On")
        );

        // Turn Public off, enable Cloudflare Tunnel, then turn Public on -> NO dialog shown.
        ctrl.handle_event(InputEvent::Select); // Public -> Off
        assert!(!ctrl.config.public);
        ctrl.handle_event(InputEvent::Down); // Cloudflare Tunnel
        ctrl.handle_event(InputEvent::Select); // Tunnel -> On
        assert!(ctrl.config.use_tunnel);
        ctrl.handle_event(InputEvent::Up); // Public
        let fx_direct = ctrl.handle_event(InputEvent::Select);
        assert!(fx_direct.save_config);
        assert!(ctrl.config.public);
        assert!(ctrl.ui.menu.confirm_dialog.is_none());
    }

    #[test]
    fn join_paste_submit_connect_and_profiler_toggle_work() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("join"));

        // Direct Ctrl+V paste while join_address is highlighted saves `last_server`.
        let fx_paste = ctrl.handle_event(InputEvent::Paste(
            "  https://vice-demo.trycloudflare.com\r\n".into(),
        ));
        assert!(fx_paste.save_config);
        assert_eq!(ctrl.config.last_server, "https://vice-demo.trycloudflare.com");

        // Move to Connect and trigger -> emits Join action.
        ctrl.handle_event(InputEvent::Down);
        let fx_conn = ctrl.handle_event(InputEvent::Select);
        assert_eq!(
            fx_conn.session_action,
            Some(MenuSessionAction::Join(
                "https://vice-demo.trycloudflare.com".into()
            ))
        );

        // Toggle Profiler in Settings -> emits profiler_changed = Some(true) + save_config.
        ctrl.handle_event(InputEvent::Back); // back to root
        assert!(ctrl.ui.menu.push_page("settings"));
        ctrl.handle_event(InputEvent::Down); // Public
        ctrl.handle_event(InputEvent::Down); // Tunnel
        ctrl.handle_event(InputEvent::Down); // Preview HUD
        ctrl.handle_event(InputEvent::Down); // Profiler
        let fx_prof = ctrl.handle_event(InputEvent::Select);
        assert!(fx_prof.save_config);
        assert_eq!(fx_prof.profiler_changed, Some(true));
        assert!(ctrl.config.profile);
    }

    #[test]
    fn about_page_displays_version_path_menu_status_owner_and_player_pos() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("about"));

        ctrl.update_about(AboutSnapshot {
            load_path: r"C:\LarpCity\mods\GotTwoApplesMP.dll".into(),
            our_menu_detected: false,
            hookhub_owner: "GotTwoApplesMP (Standalone)".into(),
            player_pos: Some([10.25, 20.5, 30.75]),
        });

        let page = ctrl.ui.menu.page("about").expect("about page");
        let val = |id: &str| {
            page.items
                .iter()
                .find(|i| i.id == id)
                .and_then(MenuItem::right_text)
        };
        assert_eq!(val("about_version").as_deref(), Some("MP 1.0.0"));
        assert_eq!(
            val("about_load_path").as_deref(),
            Some(r"C:\LarpCity\mods\GotTwoApplesMP.dll")
        );
        assert_eq!(
            val("about_menu_detected").as_deref(),
            Some("Not detected (standalone)")
        );
        assert_eq!(
            val("about_hub_owner").as_deref(),
            Some("GotTwoApplesMP (Standalone)")
        );
        assert_eq!(
            val("about_player_pos").as_deref(),
            Some("pos 10.2, 20.5, 30.8")
        );
    }

    #[test]
    fn host_page_actions_direct_note_and_player_name_live_hud_update() {
        let mut ctrl = test_controller_with_tunnel(false);
        ctrl.handle_event(InputEvent::ToggleOpen);

        // Server Browser placeholder: "Coming soon".
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");
        assert_eq!(
            ctrl.ui.menu.current_page().unwrap().items[0].label,
            "Coming soon"
        );
        ctrl.handle_event(InputEvent::Back);

        // Host page: Start Hosting action + direct UPnP note when tunnel is off.
        ctrl.handle_event(InputEvent::Down);
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "host");
        let host_page = ctrl.ui.menu.current_page().unwrap();
        assert_eq!(host_page.items[0].id, "host_start");
        assert_eq!(
            host_page
                .items
                .iter()
                .find(|i| i.id == "host_note")
                .and_then(MenuItem::right_text)
                .as_deref(),
            Some(DIRECT_HOST_NOTE)
        );
        let fx_host = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx_host.session_action, Some(MenuSessionAction::StartHosting));
        ctrl.handle_event(InputEvent::Back);

        // Settings -> enable Preview HUD, then edit Player Name -> HUD updates immediately.
        assert!(ctrl.ui.menu.push_page("settings"));
        ctrl.preview_hud = true;
        ctrl.refresh_hud();
        assert_eq!(ctrl.ui.hud.top_left, "— ms · 1/8 · Host: Tide");

        // Selected item 0 is settings_name.
        ctrl.handle_event(InputEvent::Select); // begin edit
        assert!(ctrl.ui.is_typing_text());
        for _ in 0..4 {
            ctrl.handle_event(InputEvent::Backspace);
        }
        for ch in "Lucia".chars() {
            ctrl.handle_event(InputEvent::Char(ch));
        }
        let fx = ctrl.handle_event(InputEvent::Select);
        assert!(fx.save_config);
        assert_eq!(ctrl.config.player_name, "Lucia");
        assert_eq!(ctrl.ui.hud.top_left, "— ms · 1/8 · Host: Lucia");
    }

    #[test]
    fn empty_world_toggle_defaults_on_saves_and_updates_live_flag() {
        let mut ctrl = test_controller();
        assert!(ctrl.config.empty_world);
        assert!(crate::config::live_empty_world());

        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("settings"));

        let page = ctrl.ui.menu.page("settings").expect("settings page");
        let idx = page
            .items
            .iter()
            .position(|i| i.id == "settings_empty_world")
            .expect("settings_empty_world item");
        assert_eq!(page.items[idx].label, "Empty World (no traffic / NPCs)");
        assert_eq!(page.items[idx].right_text().as_deref(), Some("On"));

        for _ in 0..idx {
            ctrl.handle_event(InputEvent::Down);
        }

        // Toggle Off -> updates config, requests save, and flips live flag immediately.
        let fx_off = ctrl.handle_event(InputEvent::Select);
        assert!(fx_off.save_config);
        assert_eq!(fx_off.empty_world_changed, Some(false));
        assert!(!ctrl.config.empty_world);
        assert!(!crate::config::live_empty_world());

        // Toggle On -> restores config and live flag.
        let fx_on = ctrl.handle_event(InputEvent::Select);
        assert!(fx_on.save_config);
        assert_eq!(fx_on.empty_world_changed, Some(true));
        assert!(ctrl.config.empty_world);
        assert!(crate::config::live_empty_world());
    }
}
