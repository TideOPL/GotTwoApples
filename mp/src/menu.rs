// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust MP menu, live HUD, Host/Join/Leave pages, settings, and About page wiring on top of
//! `gottwoapples-mp-ui`.
//!
//! Zero Win32 or D3D12 dependencies so every interaction (F11 open/close, Host/Join/Leave,
//! Public+Tunnel privacy confirm dialog, Connected HUD, Preview HUD, Profiler toggle, About fields)
//! can be verified deterministically in unit tests.

use gottwoapples_mp_proto::MP_VERSION;
use gottwoapples_mp_ui::{
    ConfirmDialog, Hud, InputEvent, InputState, Menu, MenuAnchor, MenuItem, MenuItemKind,
    MenuPage, PressTimer, ServerEntry as UiServerEntry, TextInputField, UiAction, UiState,
    handle_ui_input,
};

use crate::config::{
    MpConfig, PadCombo, sanitize_player_name, sanitize_server_address, set_live_empty_world,
    vk_display_name,
};
use crate::host::HostStatusSnapshot;
use crate::master::{MAX_DISPLAY_CHARS, ServerEntry as MasterServerEntry, sanitize_display_text};
use crate::session::{RosterPlayer, SessionSnapshot, SessionState, parse_join_target};

/// Maximum number of server rows displayed in the Server Browser.
pub const MAX_BROWSER_ROWS: usize = 30;

/// One sanitized, formatted row displayed on the Server Browser page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserRow {
    pub name: String,
    pub host_name: String,
    pub players: u16,
    pub max_players: u16,
    pub mp_version: String,
    pub address: String,
    pub uses_tunnel: bool,
    pub region: String,
    pub is_full: bool,
    pub version_mismatch: bool,
    pub label: String,
}

/// Sanitizes untrusted server metadata from the master and formats one Server Browser row.
pub fn format_browser_row(entry: &MasterServerEntry) -> BrowserRow {
    let mut name = sanitize_display_text(&entry.name, MAX_DISPLAY_CHARS);
    if name.is_empty() {
        name = "Unnamed".to_owned();
    }
    let host_name = sanitize_display_text(&entry.host_name, MAX_DISPLAY_CHARS);
    let mp_version = sanitize_display_text(&entry.mp_version, MAX_DISPLAY_CHARS);
    let region = entry
        .region
        .as_deref()
        .map(|r| sanitize_display_text(r, 16))
        .unwrap_or_default();
    let is_full = entry.max_players == 0 || entry.players >= entry.max_players;
    let version_mismatch = !mp_version.is_empty() && mp_version != MP_VERSION;

    let mut label = if host_name.is_empty() {
        format!("{name}   {}/{}", entry.players, entry.max_players)
    } else {
        format!("{name}   {}/{}   {host_name}", entry.players, entry.max_players)
    };
    if is_full {
        label.push_str(" (full)");
    }
    if version_mismatch {
        let ver = mp_version.trim_start_matches(['v', 'V']);
        label.push_str(&format!(" (v{ver})"));
    }

    BrowserRow {
        name,
        host_name,
        players: entry.players,
        max_players: entry.max_players,
        mp_version,
        address: entry.address.clone(),
        uses_tunnel: entry.uses_tunnel,
        region,
        is_full,
        version_mismatch,
        label,
    }
}

/// Confirm dialog ID shown when turning `Public` on while `Cloudflare Tunnel` is off.
pub const CONFIRM_PUBLIC_NO_TUNNEL_ID: &str = "confirm_public_no_tunnel";

/// Exact privacy warning text required when turning Public on without Cloudflare Tunnel.
pub const PUBLIC_NO_TUNNEL_MESSAGE: &str =
    "Your IP address will be visible to everyone in the server browser. Turn on Cloudflare Tunnel to hide it.";

/// Disconnect reason sent to a player kicked by the host and shown on their Join page / HUD notice.
pub const KICKED_BY_HOST_REASON: &str = "You were kicked by the host.";

const MAX_PLAYERS_CHOICES: &[u8] = &[2, 4, 8, 12, 16, 32];

/// UI Scale choices in percent (100 = the default size for the screen resolution).
const UI_SCALE_STEPS: [u16; 12] = [50, 60, 70, 75, 80, 90, 100, 110, 125, 150, 175, 200];

const UI_OFFSET_STEPS: [i8; 17] = [
    -40, -35, -30, -25, -20, -15, -10, -5, 0, 5, 10, 15, 20, 25, 30, 35, 40,
];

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
#[derive(Clone, Debug, PartialEq)]
pub enum MenuSessionAction {
    StartHosting,
    StopHosting,
    CopyHostLink(String),
    Join(String),
    Leave,
    KickPlayer {
        player_id: u16,
        player_name: String,
    },
    /// Teleport the local player (or driven vehicle) to a remote player in the session.
    TeleportToPlayer {
        player_id: u16,
        player_name: String,
    },
    /// Send a chat message (already sanitized) to everyone in the session.
    SendChat(String),
    /// Send a host/OP chat command to the server (which checks permissions and runs it).
    Admin(gottwoapples_mp_proto::AdminCommand),
    /// Run a chat command on the game thread (waypoint teleport, show time/weather, ...).
    Game(crate::driver::GameCommand),
}

/// Side effects requested by [`MpMenuController`] after processing input events.
#[derive(Clone, Debug, Default, PartialEq)]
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
    /// Menu key, chat key or controller combo changed (apply them to the input hooks).
    pub keybinds_changed: bool,
    /// Server Browser opened or Refresh pressed: fetch `/v1/servers` on a background thread.
    pub refresh_browser: bool,
}

/// Which key the Settings page is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindTarget {
    MenuKey,
    ChatKey,
}

/// Controller combos offered in Settings, in display order.
pub const PAD_COMBO_CHOICES: [(PadCombo, &str); 5] = [
    (PadCombo::RbDpadRight, "RB + D-pad Right"),
    (PadCombo::LbDpadRight, "LB + D-pad Right"),
    (PadCombo::RbDpadLeft, "RB + D-pad Left"),
    (PadCombo::LbDpadLeft, "LB + D-pad Left"),
    (PadCombo::None, "Off"),
];

const PRESS_A_KEY: &str = "Press a key (Esc cancels)";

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
    selected_player_id: Option<u16>,
    /// Chat box opened with the chat key: close the menu again once the message is sent or
    /// cancelled.
    quick_chat: bool,
    /// Waiting for a key press to rebind the menu or chat key.
    binding: Option<BindTarget>,
    /// Sanitized public servers currently shown on the Server Browser page (capped at 30).
    browser_rows: Vec<BrowserRow>,
    /// True while a background `/v1/servers` fetch is in flight.
    browser_loading: bool,
    /// Last server-list fetch error, if any.
    browser_error: Option<String>,
    /// Last observed `crate::chat::generation()` so incoming/system chat updates the HUD promptly.
    last_chat_gen: u64,
    /// Tab completion state for the chat box.
    tab: crate::chat::TabCompleter,
    /// Sent lines recalled with Up/Down in the chat box.
    history: crate::chat::ChatHistory,
}

impl MpMenuController {
    pub fn new(config: MpConfig, about: AboutSnapshot) -> Self {
        config.apply_live_toggles();
        let host = HostStatusSnapshot::idle(config.use_tunnel);
        let mut ui = UiState::new();
        ui.menu = build_mp_menu(&config, false, &about, &host);
        ui.set_ui_scale_pct(config.ui_scale_pct);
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
            selected_player_id: None,
            quick_chat: false,
            binding: None,
            browser_rows: Vec::new(),
            browser_loading: false,
            browser_error: None,
            last_chat_gen: crate::chat::generation(),
            tab: crate::chat::TabCompleter::default(),
            history: crate::chat::ChatHistory::default(),
        };
        ctrl.refresh_hud();
        ctrl
    }

    /// Returns the formatted version badge (`"MP 1.0.2"`).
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
        let chat_gen = crate::chat::generation();
        let chat_needs_check = chat_gen != self.last_chat_gen || !self.ui.hud.chat.is_empty();

        if !session_changed && !host_changed && !notice_changed && !chat_needs_check {
            return;
        }
        self.last_chat_gen = chat_gen;
        if !session_changed && !host_changed && !notice_changed {
            self.refresh_hud();
            return;
        }

        let prev_connected = self.session.is_connected();
        let prev_state = self.session.state.clone();
        let players_changed = prev_connected != session.is_connected()
            || self.session.is_hosting != session.is_hosting
            || self.session.local_player_id != session.local_player_id
            || self.session.host_name != session.host_name
            || self.session.rtt_ms != session.rtt_ms
            || self.session.roster != session.roster;
        self.session = session.clone();
        if host_changed {
            self.host_copy_feedback = None;
            self.host = host.clone();
        }
        self.hud_notice = hud_notice.map(str::to_owned);

        let now_connected = self.session.is_connected();
        if prev_connected != now_connected {
            self.sync_root_session_items(now_connected);
        }

        if players_changed {
            self.sync_players_page();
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

    /// Delivers the result of a background `/v1/servers` fetch to the Server Browser page.
    pub fn apply_browser_result(&mut self, result: Result<Vec<MasterServerEntry>, String>) {
        self.browser_loading = false;
        match result {
            Ok(entries) => {
                self.browser_error = None;
                self.browser_rows = entries
                    .into_iter()
                    .take(MAX_BROWSER_ROWS)
                    .map(|e| format_browser_row(&e))
                    .collect();
            }
            Err(reason) => {
                self.browser_rows.clear();
                self.browser_error = Some(sanitize_display_text(&reason, 96));
            }
        }
        self.sync_browser_page();
    }

    /// Current formatted rows on the Server Browser page (up to [`MAX_BROWSER_ROWS`]).
    pub fn browser_rows(&self) -> &[BrowserRow] {
        &self.browser_rows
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
        self.finish_quick_chat_if_done(was_typing);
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
        if matches!(event, InputEvent::Tab) {
            self.handle_chat_tab();
            self.refresh_hud();
            return MenuSideEffects::default();
        }
        if matches!(event, InputEvent::Up | InputEvent::Down) && self.chat_typing() {
            self.handle_chat_history(matches!(event, InputEvent::Up));
            self.refresh_hud();
            return MenuSideEffects::default();
        }
        let was_open = self.ui.menu.is_open();
        let was_typing = self.ui.is_typing_text();
        let is_paste = matches!(event, InputEvent::Paste(_));
        let action = handle_ui_input(&mut self.ui, event);
        let mut fx = MenuSideEffects::default();

        if let Some(act) = action {
            self.apply_action(act, &mut fx);
        }
        self.finish_quick_chat_if_done(was_typing);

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

    /// True while Settings waits for a key press to rebind a key.
    pub fn is_binding(&self) -> bool {
        self.binding.is_some()
    }

    /// True while connected to a session.
    pub fn session_connected(&self) -> bool {
        self.session.is_connected()
    }

    /// Ends a rebind: `Some(vk)` sets the key (swapping with the other key if it already has
    /// it), `None` cancels.
    pub fn finish_binding(&mut self, vk: Option<u32>) -> MenuSideEffects {
        let mut fx = MenuSideEffects::default();
        let Some(target) = self.binding.take() else {
            return fx;
        };
        if let Some(vk) = vk {
            let (mine, other) = match target {
                BindTarget::MenuKey => (self.config.menu_key, self.config.chat_key),
                BindTarget::ChatKey => (self.config.chat_key, self.config.menu_key),
            };
            let other = if other == vk { mine } else { other };
            match target {
                BindTarget::MenuKey => {
                    self.config.menu_key = vk;
                    self.config.chat_key = other;
                }
                BindTarget::ChatKey => {
                    self.config.chat_key = vk;
                    self.config.menu_key = other;
                }
            }
            fx.save_config = true;
            fx.keybinds_changed = true;
        }
        self.sync_key_rows();
        self.refresh_hud();
        fx
    }

    fn sync_key_rows(&mut self) {
        let menu_key = vk_display_name(self.config.menu_key);
        let chat_key = vk_display_name(self.config.chat_key);
        self.set_choice_text("settings", "settings_menu_key", &menu_key);
        self.set_choice_text("settings", "settings_chat_key", &chat_key);
    }

    fn set_choice_text(&mut self, page_id: &str, item_id: &str, text: &str) {
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut(page_id)
                && let Some(item) = page.items.iter_mut().find(|i| i.id == item_id)
                && let MenuItemKind::Choice { options, selected } = &mut item.kind
            {
                *options = vec![text.to_owned()];
                *selected = 0;
            }
        });
    }

    /// Opens the menu straight onto the Chat box, ready to type (the chat key). Only while
    /// connected and when the menu is closed; returns whether it opened.
    pub fn open_chat(&mut self) -> bool {
        if !self.session.is_connected() || self.ui.menu.is_open() {
            return false;
        }
        let opened = self.ui.with_menu_mut(|m| {
            if m.page("chat").is_none() {
                return false;
            }
            m.page_stack = vec!["root".to_owned()];
            if !m.push_page("chat") {
                return false;
            }
            m.open_menu();
            if let Some(page) = m.page_mut("chat")
                && let Some(idx) = page.items.iter().position(|i| i.id == "chat_input")
            {
                page.selected = idx;
                if let MenuItemKind::TextInput(field) = &mut page.items[idx].kind {
                    field.clear();
                    field.begin_edit();
                }
            }
            true
        });
        self.quick_chat = opened;
        if opened {
            self.history.reset();
        }
        self.refresh_hud();
        opened
    }

    /// Opens the chat box (like the chat key) with `initial` already typed, e.g. `"/"` when the
    /// player presses the `/` key. Returns whether it opened.
    pub fn open_chat_with(&mut self, initial: &str) -> bool {
        if !self.open_chat() {
            return false;
        }
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("chat")
                && let Some(item) = page.items.iter_mut().find(|i| i.id == "chat_input")
                && let MenuItemKind::TextInput(field) = &mut item.kind
            {
                for ch in initial.chars() {
                    field.insert_char(ch);
                }
            }
        });
        self.tab.reset();
        self.refresh_hud();
        true
    }

    /// Whether the chat box is open and being typed in.
    fn chat_typing(&self) -> bool {
        self.ui.menu.is_open()
            && self.ui.menu.current_page_id() == "chat"
            && self.ui.is_typing_text()
    }

    /// Up/Down in the chat box: recall older/newer sent lines.
    fn handle_chat_history(&mut self, up: bool) {
        let current = self.read_text_field("chat", "chat_input").unwrap_or_default();
        let recalled = if up { self.history.older(&current) } else { self.history.newer() };
        if let Some(line) = recalled {
            self.tab.reset();
            self.set_text_field("chat", "chat_input", &line);
        }
    }

    /// Tab in the chat box: complete a command, player name or keyword.
    fn handle_chat_tab(&mut self) {
        if !self.ui.menu.is_open()
            || self.ui.menu.current_page_id() != "chat"
            || !self.ui.is_typing_text()
            || !self.session.is_connected()
        {
            return;
        }
        let Some(line) = self.read_text_field("chat", "chat_input") else {
            return;
        };
        let local = self.session.local_player_id;
        let ctx = crate::chat::CompletionCtx {
            players: self.session.roster.iter().map(|p| p.name.clone()).collect(),
            local_name: self.session.local_player_name.clone(),
            can_admin: self.session.local_can_admin(),
            is_host: self.session.is_host(local),
        };
        if let Some(result) = self.tab.tab(&line, &ctx) {
            self.set_text_field("chat", "chat_input", &result.line);
            if let Some(options) = result.options {
                crate::chat::push_system_line(&options, std::time::Instant::now());
                self.last_chat_gen = crate::chat::generation();
            }
        }
    }

    /// After a quick-chat message is sent or cancelled, close the menu and go back to root.
    fn finish_quick_chat_if_done(&mut self, was_typing: bool) {
        if !self.quick_chat {
            return;
        }
        let still_in_chat = self.ui.menu.is_open()
            && self.ui.menu.current_page_id() == "chat"
            && (self.ui.is_typing_text() || !was_typing);
        if still_in_chat {
            return;
        }
        self.quick_chat = false;
        self.ui.with_menu_mut(|m| {
            m.close_menu();
            m.page_stack = vec!["root".to_owned()];
        });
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
    ///   short presence notice) and bottom-right `MP 1.0.2`.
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
            let chat_open = self.ui.menu.is_open() && self.ui.menu.current_page_id() == "chat";
            let chat = crate::chat::visible_lines(std::time::Instant::now(), chat_open);
            let hud = Hud::new(top_left, Self::version_badge())
                .with_chat(chat)
                .with_chat_background(self.config.chat_background);
            self.ui.set_hud(hud);
        } else if let Some(notice) = self.hud_notice.as_deref().filter(|s| !s.is_empty()) {
            let hud = Hud::new(notice, Self::version_badge());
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
                if self.ui.menu.current_page_id() == "browser" {
                    self.begin_browser_refresh(fx);
                }
            }
            UiAction::Closed => {
                fx.menu_closed = true;
            }
            UiAction::PageChanged(page_id) => {
                if page_id == "about" {
                    self.sync_about_labels();
                } else if page_id == "host" {
                    self.sync_host_page();
                } else if page_id == "browser" {
                    self.begin_browser_refresh(fx);
                } else if page_id == "players" {
                    self.selected_player_id = None;
                } else if page_id == "player_action" {
                    let target_id = self
                        .ui
                        .menu
                        .page("players")
                        .and_then(MenuPage::selected_item)
                        .and_then(|item| parse_player_item_id(&item.id));
                    if let Some(pid) = target_id
                        && self.can_kick_player(pid)
                    {
                        self.selected_player_id = Some(pid);
                        self.sync_player_action_page();
                    } else {
                        self.selected_player_id = None;
                        self.ui.with_menu_mut(|m| {
                            if m.current_page_id() == "player_action" {
                                m.pop_page();
                            }
                        });
                    }
                }
            }
            UiAction::Triggered(id) => match id.as_str() {
                "browser_refresh" => {
                    self.begin_browser_refresh(fx);
                }
                "join_connect" => {
                    let raw = self
                        .read_text_field("join", "join_address")
                        .unwrap_or_default();
                    let _ = self.request_join_address(&raw, fx);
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
                "player_kick" => {
                    if let Some(target_id) = self.selected_player_id
                        && self.can_kick_player(target_id)
                        && let Some(player) =
                            self.session.roster.iter().find(|p| p.id == target_id)
                    {
                        fx.session_action = Some(MenuSessionAction::KickPlayer {
                            player_id: target_id,
                            player_name: player.name.clone(),
                        });
                        self.selected_player_id = None;
                        self.ui.with_menu_mut(|m| {
                            if m.current_page_id() == "player_action" {
                                m.pop_page();
                            }
                        });
                    }
                }
                other => {
                    if let Some(idx) = parse_browser_server_item_id(other)
                        && let Some(row) = self.browser_rows.get(idx).cloned()
                        && !row.is_full
                    {
                        self.join_browser_address(&row.address, fx);
                    }
                }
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
                "chat_input" => {
                    self.tab.reset();
                    self.history.record(&value);
                    if self.session.is_connected() {
                        let now = std::time::Instant::now();
                        match crate::chat::parse_command(&value) {
                            Some(cmd) => self.run_chat_command(cmd, now, fx),
                            None => {
                                if let Some(text) = crate::chat::sanitize_message(&value) {
                                    fx.session_action = Some(MenuSessionAction::SendChat(text));
                                }
                            }
                        }
                        self.last_chat_gen = crate::chat::generation();
                    }
                    self.set_text_field("chat", "chat_input", "");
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
                "settings_nameplates" => {
                    self.config.nameplates = value;
                    crate::sync::markers::set_nameplates_enabled(value);
                    fx.save_config = true;
                }
                "settings_player_blips" => {
                    self.config.player_blips = value;
                    crate::sync::markers::set_player_blips_enabled(value);
                    fx.save_config = true;
                }
                "settings_chat_background" => {
                    self.config.chat_background = value;
                    fx.save_config = true;
                }
                _ => {}
            },
            UiAction::ChoiceChanged { id, .. } if id == "settings_menu_key" => {
                self.binding = Some(BindTarget::MenuKey);
                self.set_choice_text("settings", "settings_menu_key", PRESS_A_KEY);
            }
            UiAction::ChoiceChanged { id, .. } if id == "settings_chat_key" => {
                self.binding = Some(BindTarget::ChatKey);
                self.set_choice_text("settings", "settings_chat_key", PRESS_A_KEY);
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "settings_pad_combo" => {
                if let Some(&(combo, _)) = PAD_COMBO_CHOICES.get(index)
                    && self.config.pad_combo != combo
                {
                    self.config.pad_combo = combo;
                    fx.save_config = true;
                    fx.keybinds_changed = true;
                }
            }
            UiAction::ChoiceChanged { id, index, .. } => {
                if id == "settings_ui_anchor"
                    && let Some(&anchor) = MenuAnchor::ALL.get(index)
                    && self.config.ui_anchor != anchor
                {
                    self.config.ui_anchor = anchor;
                    let placement = self.config.menu_placement();
                    self.ui.set_menu_placement(placement);
                    fx.save_config = true;
                } else if id == "settings_ui_offset_x"
                    && let Some(&pct) = UI_OFFSET_STEPS.get(index)
                    && self.config.ui_offset_x != pct
                {
                    self.config.ui_offset_x = pct;
                    let placement = self.config.menu_placement();
                    self.ui.set_menu_placement(placement);
                    fx.save_config = true;
                } else if id == "settings_ui_offset_y"
                    && let Some(&pct) = UI_OFFSET_STEPS.get(index)
                    && self.config.ui_offset_y != pct
                {
                    self.config.ui_offset_y = pct;
                    let placement = self.config.menu_placement();
                    self.ui.set_menu_placement(placement);
                    fx.save_config = true;
                } else if id == "settings_ui_scale"
                    && let Some(&pct) = UI_SCALE_STEPS.get(index)
                    && self.config.ui_scale_pct != pct
                {
                    self.config.ui_scale_pct = pct;
                    self.ui.set_ui_scale_pct(pct);
                    fx.save_config = true;
                } else if id == "settings_max_players"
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
            UiAction::ServerSelected(entry) => {
                if !entry.is_full {
                    self.join_browser_address(&entry.address, fx);
                }
            }
        }
    }

    fn join_browser_address(&mut self, address: &str, fx: &mut MenuSideEffects) {
        match self.request_join_address(address, fx) {
            Ok(()) => {
                self.ui.with_menu_mut(Menu::close_menu);
                fx.menu_closed = true;
            }
            Err(err) => {
                self.browser_error = Some(err);
                self.sync_browser_page();
            }
        }
    }

    fn request_join_address(
        &mut self,
        raw: &str,
        fx: &mut MenuSideEffects,
    ) -> Result<(), String> {
        let clean = sanitize_server_address(raw);
        match parse_join_target(&clean) {
            Ok(target) => {
                if self.config.last_server != clean {
                    self.config.last_server = clean.clone();
                    self.set_text_field("join", "join_address", &clean);
                    fx.save_config = true;
                }
                self.set_label_value(
                    "join",
                    "join_status",
                    &format!("Connecting to {}...", target.display()),
                );
                fx.session_action = Some(MenuSessionAction::Join(clean));
                Ok(())
            }
            Err(err) => {
                self.set_label_value("join", "join_status", &err);
                Err(err)
            }
        }
    }

    fn begin_browser_refresh(&mut self, fx: &mut MenuSideEffects) {
        self.browser_loading = true;
        self.browser_error = None;
        self.sync_browser_page();
        fx.refresh_browser = true;
    }

    fn browser_status_text(&self) -> String {
        if self.browser_loading {
            "Loading".to_owned()
        } else if let Some(ref reason) = self.browser_error {
            format!("Couldn't reach the server list: {reason}")
        } else if self.browser_rows.is_empty() {
            "No public servers right now".to_owned()
        } else if self.browser_rows.len() == 1 {
            "1 server".to_owned()
        } else {
            format!("{} servers", self.browser_rows.len())
        }
    }

    fn sync_browser_page(&mut self) {
        let status_text = self.browser_status_text();
        let mut items = Vec::with_capacity(2 + self.browser_rows.len());
        items.push(MenuItem::action("browser_refresh", "Refresh"));
        items.push(MenuItem::label("browser_status", status_text, ""));
        for (idx, row) in self.browser_rows.iter().enumerate() {
            let ui_entry = UiServerEntry::new(
                &row.name,
                &row.address,
                row.players,
                row.max_players,
                0,
            )
            .with_host_name(&row.host_name)
            .with_region(&row.region)
            .with_uses_tunnel(row.uses_tunnel)
            .with_mp_version(&row.mp_version)
            .with_is_full(row.is_full)
            .with_version_mismatch(row.version_mismatch);
            items.push(
                MenuItem::server_row_with_label(
                    browser_server_item_id(idx),
                    &row.label,
                    ui_entry,
                )
                .with_enabled(!row.is_full),
            );
        }

        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("browser") {
                let prev_selected_id = page.selected_item().map(|i| i.id.clone());
                page.items = items;
                if let Some(prev_id) = prev_selected_id
                    && let Some(idx) = page
                        .items
                        .iter()
                        .position(|i| i.id == prev_id && i.is_selectable())
                {
                    page.selected = idx;
                } else {
                    page.select_first_selectable();
                }
                page.sync_scroll();
            }
        });
    }

    fn can_kick_player(&self, player_id: u16) -> bool {
        self.session.is_connected()
            && self.session.is_hosting
            && player_id != 0
            && player_id != self.session.local_player_id
            && self.session.roster.iter().any(|p| p.id == player_id)
    }

    fn sync_root_session_items(&mut self, connected: bool) {
        if !connected {
            self.selected_player_id = None;
        }
        self.ui.with_menu_mut(|m| {
            if let Some(root) = m.page_mut("root") {
                let prev_selected_id = root.selected_item().map(|i| i.id.clone());
                let has_players = root.items.iter().any(|i| i.id == "players");
                let has_leave = root.items.iter().any(|i| i.id == "leave");
                let has_chat = root.items.iter().any(|i| i.id == "chat");

                if connected {
                    if !has_players {
                        let insert_at = root
                            .items
                            .iter()
                            .position(|i| i.id == "settings")
                            .unwrap_or(root.items.len());
                        root.items.insert(
                            insert_at,
                            MenuItem::submenu("players", "Players", "players"),
                        );
                    }
                    if !has_chat {
                        let insert_at = root
                            .items
                            .iter()
                            .position(|i| i.id == "settings")
                            .unwrap_or(root.items.len());
                        root.items
                            .insert(insert_at, MenuItem::submenu("chat", "Chat", "chat"));
                    }
                    if !has_leave {
                        root.items.push(MenuItem::action("leave", "Leave"));
                    }
                } else {
                    if has_players || has_leave || has_chat {
                        root.items
                            .retain(|i| i.id != "players" && i.id != "leave" && i.id != "chat");
                    }
                }

                if let Some(prev_id) = prev_selected_id
                    && let Some(idx) = root
                        .items
                        .iter()
                        .position(|i| i.id == prev_id && i.is_selectable())
                {
                    root.selected = idx;
                } else if root.selected >= root.items.len()
                    || !root
                        .items
                        .get(root.selected)
                        .is_some_and(MenuItem::is_selectable)
                {
                    root.select_first_selectable();
                }
                root.sync_scroll();
            }

            if !connected {
                while m.page_stack.len() > 1
                    && matches!(m.current_page_id(), "players" | "player_action" | "chat")
                {
                    m.pop_page();
                }
            }
        });
    }

    /// Checks that host/OP commands can be used right now, printing why not if they can't.
    fn admin_ready(&self, host_only: bool, now: std::time::Instant) -> bool {
        if !self.session.commands_supported {
            crate::chat::push_system_line(
                "This server doesn't support host commands yet (it needs the updated mod).",
                now,
            );
            return false;
        }
        let local = self.session.local_player_id;
        let ok = if host_only {
            self.session.is_host(local)
        } else {
            self.session.local_can_admin()
        };
        if !ok {
            crate::chat::push_system_line(
                if host_only {
                    "Only the host can do that."
                } else {
                    "You need to be the host or an OP to do that."
                },
                now,
            );
        }
        ok
    }

    /// Resolves a typed name to a player, printing an error line if it fails.
    fn resolve_or_say(&self, query: &str, now: std::time::Instant) -> Option<(u16, String)> {
        match resolve_player(&self.session.roster, query) {
            PlayerMatch::Found {
                player_id,
                player_name,
            } => Some((player_id, player_name)),
            PlayerMatch::NotFound(q) => {
                crate::chat::push_system_line(&format!("Player '{q}' not found in session."), now);
                None
            }
            PlayerMatch::Ambiguous { query, matches } => {
                crate::chat::push_system_line(
                    &format!("Multiple players match '{query}': {}", matches.join(", ")),
                    now,
                );
                None
            }
        }
    }

    /// `/op <player>` (`op == true`) or `/deop <player>`: host only.
    fn op_command(
        &mut self,
        target: &str,
        op: bool,
        now: std::time::Instant,
        fx: &mut MenuSideEffects,
    ) {
        use gottwoapples_mp_proto::AdminCommand;
        if !self.admin_ready(true, now) {
            return;
        }
        let Some((pid, _)) = self.resolve_or_say(target, now) else {
            return;
        };
        if pid == self.session.local_player_id {
            crate::chat::push_system_line(
                "You're the host: you already have every permission.",
                now,
            );
            return;
        }
        fx.session_action = Some(MenuSessionAction::Admin(if op {
            AdminCommand::Op { player_id: pid }
        } else {
            AdminCommand::Deop { player_id: pid }
        }));
    }

    /// Runs one parsed chat command: local ones right away, server ones as session actions.
    fn run_chat_command(
        &mut self,
        cmd: crate::chat::ChatCommand,
        now: std::time::Instant,
        fx: &mut MenuSideEffects,
    ) {
        use crate::chat::ChatCommand as C;
        use crate::driver::{GameCommand, TeleportTarget};
        use gottwoapples_mp_proto::AdminCommand;
        let say = |text: &str| crate::chat::push_system_line(text, now);
        let local = self.session.local_player_id;
        match cmd {
            C::Help => crate::chat::push_help_lines(
                now,
                self.session.local_can_admin(),
                self.session.is_host(local),
            ),
            C::HelpTopic { topic } => crate::chat::push_command_help(&topic, now),
            C::ChangeModel { word } => {
                fx.session_action = Some(MenuSessionAction::Game(GameCommand::ChangeModel { word }));
            }
            C::SpawnVehicle { word } => {
                fx.session_action = Some(MenuSessionAction::Game(GameCommand::SpawnVehicle { word }));
            }
            C::List => {
                let names: Vec<(String, bool, bool)> = self
                    .session
                    .roster
                    .iter()
                    .map(|p| {
                        (
                            p.name.clone(),
                            self.session.is_host(p.id),
                            self.session.is_op(p.id),
                        )
                    })
                    .collect();
                say(&crate::chat::format_player_list(
                    &names,
                    self.session.max_players,
                ));
            }
            C::TeleportToWaypoint => {
                fx.session_action = Some(MenuSessionAction::Game(GameCommand::Teleport(
                    TeleportTarget::Waypoint,
                )));
            }
            C::Teleport { target } => {
                match resolve_teleport_target(&self.session.roster, local, &target) {
                    TeleportTargetMatch::Found {
                        player_id,
                        player_name,
                    } => {
                        fx.session_action = Some(MenuSessionAction::TeleportToPlayer {
                            player_id,
                            player_name,
                        });
                    }
                    TeleportTargetMatch::IsSelf => say("You cannot teleport to yourself."),
                    TeleportTargetMatch::NotFound(q) => {
                        say(&format!("Player '{q}' not found in session."));
                    }
                    TeleportTargetMatch::Ambiguous { query, matches } => say(&format!(
                        "Multiple players match '{query}': {}",
                        matches.join(", ")
                    )),
                }
            }
            C::TeleportPlayer { player, target } => {
                if !self.admin_ready(false, now) {
                    return;
                }
                let Some((pid, _)) = self.resolve_or_say(&player, now) else {
                    return;
                };
                let Some((tid, tname)) = self.resolve_or_say(&target, now) else {
                    return;
                };
                if pid == tid {
                    say("Pick two different players.");
                } else if pid == local {
                    fx.session_action = Some(MenuSessionAction::TeleportToPlayer {
                        player_id: tid,
                        player_name: tname,
                    });
                } else {
                    fx.session_action = Some(MenuSessionAction::Admin(
                        AdminCommand::TeleportPlayerToPlayer {
                            player_id: pid,
                            target_id: tid,
                        },
                    ));
                }
            }
            C::TeleportAll { target } => {
                if !self.admin_ready(false, now) {
                    return;
                }
                match target {
                    Some(t) => {
                        let Some((tid, _)) = self.resolve_or_say(&t, now) else {
                            return;
                        };
                        fx.session_action = Some(MenuSessionAction::Admin(
                            AdminCommand::TeleportAllToPlayer { target_id: tid },
                        ));
                    }
                    None => {
                        fx.session_action =
                            Some(MenuSessionAction::Game(GameCommand::TeleportAllToWaypoint));
                    }
                }
            }
            C::Op { target } => self.op_command(&target, true, now, fx),
            C::Deop { target } => self.op_command(&target, false, now, fx),
            C::Kick { target, reason } => {
                if !self.admin_ready(false, now) {
                    return;
                }
                let Some((pid, _)) = self.resolve_or_say(&target, now) else {
                    return;
                };
                if pid == local {
                    say("You can't kick yourself.");
                } else if self.session.is_host(pid) {
                    say("You can't kick the host.");
                } else {
                    let reason = truncate_chars_to_bytes(
                        &reason,
                        gottwoapples_mp_proto::MAX_KICK_REASON_BYTES,
                    );
                    fx.session_action = Some(MenuSessionAction::Admin(AdminCommand::Kick {
                        player_id: pid,
                        reason,
                    }));
                }
            }
            C::ShowTime => fx.session_action = Some(MenuSessionAction::Game(GameCommand::ShowTime)),
            C::ShowWeather => {
                fx.session_action = Some(MenuSessionAction::Game(GameCommand::ShowWeather));
            }
            C::SetTime { hour, minute } => {
                if self.admin_ready(false, now) {
                    fx.session_action = Some(MenuSessionAction::Admin(AdminCommand::SetTime {
                        hour,
                        minute,
                    }));
                }
            }
            C::SetWeather { weather } => {
                if self.admin_ready(false, now) {
                    fx.session_action = Some(MenuSessionAction::Admin(AdminCommand::SetWeather {
                        weather,
                    }));
                }
            }
            C::SetWeatherNamed { name } => {
                // The name is matched against our game's weather table on the game thread, then
                // sent as an ID (every player runs the same game build).
                if self.admin_ready(false, now) {
                    fx.session_action =
                        Some(MenuSessionAction::Game(GameCommand::SetWeatherNamed { name }));
                }
            }
            C::UsageError { usage } => say(&usage),
            C::Unknown { command } => say(&format!(
                "Unknown command '{command}'. Type /help for available commands."
            )),
        }
    }

    fn sync_players_page(&mut self) {
        let items: Vec<MenuItem> = if !self.session.is_connected() || self.session.roster.is_empty()
        {
            vec![MenuItem::label("players_empty", "No players in session", "")]
        } else {
            let can_kick = self.session.is_hosting;
            self.session
                .roster
                .iter()
                .map(|p| {
                    let is_self = p.id == self.session.local_player_id;
                    let is_host = is_host_player(&self.session, p);
                    let is_op = !is_host && self.session.is_op(p.id);
                    let base_label = format_player_name_tags(p, is_self, is_host, is_op);
                    let ping = format_player_ping(&self.session, p);
                    let id = player_item_id(p.id);
                    if can_kick {
                        let label = match ping {
                            Some(ms) => format!("{base_label} \u{00B7} {ms}"),
                            None => base_label,
                        };
                        if !is_self {
                            MenuItem::submenu(id, label, "player_action")
                        } else {
                            MenuItem::label(id, label, "")
                        }
                    } else {
                        MenuItem::label(id, base_label, ping.unwrap_or_default())
                    }
                })
                .collect()
        };

        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("players") {
                let prev_selected_id = page.selected_item().map(|i| i.id.clone());
                page.items = items;
                if let Some(prev_id) = prev_selected_id
                    && let Some(idx) = page
                        .items
                        .iter()
                        .position(|i| i.id == prev_id && i.is_selectable())
                {
                    page.selected = idx;
                } else {
                    page.select_first_selectable();
                }
                page.sync_scroll();
            }
        });

        self.sync_player_action_page();
    }

    fn sync_player_action_page(&mut self) {
        let target = self.selected_player_id.and_then(|pid| {
            if self.can_kick_player(pid) {
                self.session.roster.iter().find(|p| p.id == pid).cloned()
            } else {
                None
            }
        });

        match target {
            Some(player) => {
                let title = player.name.clone();
                let mut items = Vec::with_capacity(2);
                if let Some(ping) = format_player_ping(&self.session, &player) {
                    items.push(MenuItem::label("player_action_ping", "Ping", ping));
                }
                items.push(MenuItem::action("player_kick", "Kick"));
                self.ui.with_menu_mut(|m| {
                    if let Some(page) = m.page_mut("player_action") {
                        page.title = title;
                        page.items = items;
                        page.select_first_selectable();
                        page.sync_scroll();
                    }
                });
            }
            None => {
                self.selected_player_id = None;
                self.ui.with_menu_mut(|m| {
                    if m.current_page_id() == "player_action" {
                        m.pop_page();
                    }
                    if let Some(page) = m.page_mut("player_action") {
                        page.title = "Player".into();
                        page.items =
                            vec![MenuItem::label("player_action_empty", "No player selected", "")];
                        page.select_first_selectable();
                    }
                });
            }
        }
    }

    fn sync_host_page(&mut self) {
        let active = self.host.active;
        let can_copy = active && self.host.share_link.is_some();
        let status = self.host.status_line.clone();
        let note = self
            .host_copy_feedback
            .clone()
            .unwrap_or_else(|| self.host.note_line.clone());
        let browser_line = active.then(|| self.host.browser_line.clone()).flatten();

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
                match browser_line {
                    Some(line) => {
                        if let Some(item) = page.items.iter_mut().find(|i| i.id == "host_browser") {
                            if let MenuItemKind::Label { value } = &mut item.kind {
                                *value = line;
                            }
                        } else {
                            page.items
                                .push(MenuItem::label("host_browser", "Browser", line));
                        }
                    }
                    None => {
                        page.items.retain(|i| i.id != "host_browser");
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

fn browser_server_item_id(index: usize) -> String {
    format!("browser_server_{index}")
}

fn parse_browser_server_item_id(item_id: &str) -> Option<usize> {
    item_id.strip_prefix("browser_server_")?.parse::<usize>().ok()
}

fn player_item_id(player_id: u16) -> String {
    format!("player_{player_id}")
}

fn parse_player_item_id(item_id: &str) -> Option<u16> {
    item_id.strip_prefix("player_")?.parse::<u16>().ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TeleportTargetMatch {
    Found { player_id: u16, player_name: String },
    IsSelf,
    NotFound(String),
    Ambiguous { query: String, matches: Vec<String> },
}

/// Resolves `<username>` for `/tp <username>` against the live session roster:
/// 1. Exact case-insensitive match first.
/// 2. Unique case-insensitive prefix match among remote players.
/// 3. Unique case-insensitive substring match among remote players.
pub fn resolve_teleport_target(
    roster: &[RosterPlayer],
    local_player_id: u16,
    raw_query: &str,
) -> TeleportTargetMatch {
    let query = raw_query.trim();
    if query.is_empty() {
        return TeleportTargetMatch::NotFound(String::new());
    }

    // 1. Exact case-insensitive match.
    if let Some(exact) = roster.iter().find(|p| p.name.eq_ignore_ascii_case(query)) {
        if exact.id == local_player_id {
            return TeleportTargetMatch::IsSelf;
        }
        return TeleportTargetMatch::Found {
            player_id: exact.id,
            player_name: exact.name.clone(),
        };
    }

    let q_lower = query.to_ascii_lowercase();

    // 2. Prefix match across remote players.
    let prefix_remote: Vec<&RosterPlayer> = roster
        .iter()
        .filter(|p| p.id != local_player_id && p.name.to_ascii_lowercase().starts_with(&q_lower))
        .collect();
    if prefix_remote.len() == 1 {
        return TeleportTargetMatch::Found {
            player_id: prefix_remote[0].id,
            player_name: prefix_remote[0].name.clone(),
        };
    } else if prefix_remote.len() > 1 {
        return TeleportTargetMatch::Ambiguous {
            query: query.to_owned(),
            matches: prefix_remote.into_iter().map(|p| p.name.clone()).collect(),
        };
    }

    // Check if prefix matched only the local player themselves.
    if roster
        .iter()
        .any(|p| p.id == local_player_id && p.name.to_ascii_lowercase().starts_with(&q_lower))
    {
        return TeleportTargetMatch::IsSelf;
    }

    // 3. Substring match across remote players.
    let sub_remote: Vec<&RosterPlayer> = roster
        .iter()
        .filter(|p| p.id != local_player_id && p.name.to_ascii_lowercase().contains(&q_lower))
        .collect();
    if sub_remote.len() == 1 {
        return TeleportTargetMatch::Found {
            player_id: sub_remote[0].id,
            player_name: sub_remote[0].name.clone(),
        };
    } else if sub_remote.len() > 1 {
        return TeleportTargetMatch::Ambiguous {
            query: query.to_owned(),
            matches: sub_remote.into_iter().map(|p| p.name.clone()).collect(),
        };
    }

    TeleportTargetMatch::NotFound(query.to_owned())
}

/// Result of matching a typed name against every player (yourself included).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayerMatch {
    Found { player_id: u16, player_name: String },
    NotFound(String),
    Ambiguous { query: String, matches: Vec<String> },
}

/// Resolves `<player>` for host/OP commands: exact case-insensitive name, then a unique prefix,
/// then a unique substring.
pub fn resolve_player(roster: &[RosterPlayer], raw_query: &str) -> PlayerMatch {
    let query = raw_query.trim();
    if query.is_empty() {
        return PlayerMatch::NotFound(String::new());
    }
    if let Some(p) = roster.iter().find(|p| p.name.eq_ignore_ascii_case(query)) {
        return PlayerMatch::Found {
            player_id: p.id,
            player_name: p.name.clone(),
        };
    }
    let q = query.to_ascii_lowercase();
    for pass in [true, false] {
        let hits: Vec<&RosterPlayer> = roster
            .iter()
            .filter(|p| {
                let n = p.name.to_ascii_lowercase();
                if pass {
                    n.starts_with(&q)
                } else {
                    n.contains(&q)
                }
            })
            .collect();
        match hits.len() {
            0 => {}
            1 => {
                return PlayerMatch::Found {
                    player_id: hits[0].id,
                    player_name: hits[0].name.clone(),
                };
            }
            _ => {
                return PlayerMatch::Ambiguous {
                    query: query.to_owned(),
                    matches: hits.into_iter().map(|p| p.name.clone()).collect(),
                };
            }
        }
    }
    PlayerMatch::NotFound(query.to_owned())
}

/// Cuts `s` to at most `max_bytes` UTF-8 bytes on a character boundary.
fn truncate_chars_to_bytes(s: &str, max_bytes: usize) -> String {
    let mut end = 0;
    for (i, ch) in s.char_indices() {
        if i + ch.len_utf8() > max_bytes {
            break;
        }
        end = i + ch.len_utf8();
    }
    s[..end].trim().to_owned()
}

fn is_host_player(session: &SessionSnapshot, player: &RosterPlayer) -> bool {
    session.is_host(player.id)
}

fn format_player_ping(session: &SessionSnapshot, player: &RosterPlayer) -> Option<String> {
    if player.id == session.local_player_id
        && let Some(rtt) = session.rtt_ms
    {
        return Some(format!("{rtt} ms"));
    }
    (player.ping_ms > 0).then(|| format!("{} ms", player.ping_ms))
}

fn format_player_name_tags(
    player: &RosterPlayer,
    is_self: bool,
    is_host: bool,
    is_op: bool,
) -> String {
    let mut s = player.name.clone();
    if is_self {
        s.push_str(" (you)");
    }
    if is_host {
        s.push_str(" (host)");
    } else if is_op {
        s.push_str(" (OP)");
    }
    s
}

fn max_players_choice_index(max_players: u8) -> usize {
    MAX_PLAYERS_CHOICES
        .iter()
        .position(|&v| v == max_players)
        .unwrap_or(2) // default index 2 => 8 players
}

fn format_offset_pct(pct: i8) -> String {
    if pct > 0 {
        format!("+{pct}%")
    } else {
        format!("{pct}%")
    }
}

fn ui_scale_choice_index(pct: u16) -> usize {
    UI_SCALE_STEPS
        .iter()
        .enumerate()
        .min_by_key(|&(_, &step)| step.abs_diff(pct))
        .map(|(i, _)| i)
        .unwrap_or(8) // 125%
}

fn ui_offset_choice_index(pct: i8) -> usize {
    UI_OFFSET_STEPS
        .iter()
        .enumerate()
        .min_by_key(|&(_, &step)| (i16::from(step) - i16::from(pct)).abs())
        .map(|(i, _)| i)
        .unwrap_or(8) // 0%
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
        vec![
            MenuItem::action("browser_refresh", "Refresh"),
            MenuItem::label("browser_status", "Loading", ""),
        ],
    )
    .with_max_visible_rows(12)
    .with_wide(true);

    let mut host_items = vec![
        MenuItem::action("host_start", "Start Hosting").with_enabled(!host_status.active),
        MenuItem::action("host_copy_link", "Copy Link")
            .with_enabled(host_status.active && host_status.share_link.is_some()),
        MenuItem::action("host_stop", "Stop Hosting").with_enabled(host_status.active),
        MenuItem::label("host_status", "Status", &host_status.status_line),
        MenuItem::label("host_note", "Network", &host_status.note_line),
    ];
    if host_status.active
        && let Some(ref line) = host_status.browser_line
    {
        host_items.push(MenuItem::label("host_browser", "Browser", line));
    }
    let host = MenuPage::new("host", "Host", host_items).with_wide(true);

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

    let players = MenuPage::new(
        "players",
        "Players",
        vec![MenuItem::label("players_empty", "No players in session", "")],
    )
    .with_max_visible_rows(12)
    .with_wide(true);

    let chat = MenuPage::new(
        "chat",
        "Chat",
        vec![MenuItem::text_input(
            "chat_input",
            "Message",
            TextInputField::new(
                "Type a message or /help \u{2014} Tab completes, Up/Down for history",
                crate::chat::MAX_CHAT_INPUT_CHARS,
            ),
        )],
    )
    .with_wide(true);

    let player_action = MenuPage::new(
        "player_action",
        "Player",
        vec![MenuItem::label("player_action_empty", "No player selected", "")],
    )
    .with_wide(true);

    let max_player_labels: Vec<String> = MAX_PLAYERS_CHOICES.iter().map(u8::to_string).collect();
    let offset_labels: Vec<String> = UI_OFFSET_STEPS.iter().copied().map(format_offset_pct).collect();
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
            MenuItem::choice(
                "settings_ui_scale",
                "UI Scale",
                UI_SCALE_STEPS.iter().map(|p| format!("{p}%")).collect(),
                ui_scale_choice_index(config.ui_scale_pct),
            ),
            MenuItem::choice(
                "settings_ui_anchor",
                "Menu Position",
                MenuAnchor::ALL
                    .iter()
                    .map(|a| a.display_name().to_owned())
                    .collect(),
                MenuAnchor::ALL
                    .iter()
                    .position(|&a| a == config.ui_anchor)
                    .unwrap_or(4),
            ),
            MenuItem::choice(
                "settings_ui_offset_x",
                "Menu X Offset",
                offset_labels.clone(),
                ui_offset_choice_index(config.ui_offset_x),
            ),
            MenuItem::choice(
                "settings_ui_offset_y",
                "Menu Y Offset",
                offset_labels,
                ui_offset_choice_index(config.ui_offset_y),
            ),
            MenuItem::toggle(
                "settings_empty_world",
                "Empty World (no traffic / NPCs)",
                config.empty_world,
            ),
            MenuItem::toggle("settings_nameplates", "Nameplates", config.nameplates),
            MenuItem::toggle("settings_player_blips", "Player Blips", config.player_blips),
            MenuItem::toggle(
                "settings_chat_background",
                "Chat Background",
                config.chat_background,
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
            MenuItem::choice(
                "settings_menu_key",
                "Menu Key",
                vec![vk_display_name(config.menu_key)],
                0,
            ),
            MenuItem::choice(
                "settings_chat_key",
                "Chat Key",
                vec![vk_display_name(config.chat_key)],
                0,
            ),
            MenuItem::choice(
                "settings_pad_combo",
                "Controller Menu Combo",
                PAD_COMBO_CHOICES.iter().map(|(_, l)| (*l).to_owned()).collect(),
                PAD_COMBO_CHOICES
                    .iter()
                    .position(|(c, _)| *c == config.pad_combo)
                    .unwrap_or(0),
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

    Menu::new(vec![
        root,
        browser,
        host,
        join,
        players,
        player_action,
        chat,
        settings,
        about_page,
    ])
    .with_placement(config.menu_placement())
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

    #[test]
    fn keybinds_rebind_swap_cancel_and_controller_combo() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("settings"));
        let select_row = |ctrl: &mut MpMenuController, id: &str| {
            ctrl.ui.with_menu_mut(|m| {
                let page = m.page_mut("settings").unwrap();
                page.selected = page.items.iter().position(|i| i.id == id).unwrap();
            });
        };
        let row_text = |ctrl: &MpMenuController, id: &str| {
            ctrl.ui
                .menu
                .page("settings")
                .unwrap()
                .items
                .iter()
                .find(|i| i.id == id)
                .unwrap()
                .right_text()
                .unwrap_or_default()
        };
        assert_eq!(row_text(&ctrl, "settings_menu_key"), "F11");
        assert_eq!(row_text(&ctrl, "settings_chat_key"), "]");

        // Menu key -> F3.
        select_row(&mut ctrl, "settings_menu_key");
        ctrl.handle_event(InputEvent::Select);
        assert!(ctrl.is_binding());
        assert_eq!(row_text(&ctrl, "settings_menu_key"), PRESS_A_KEY);
        let fx = ctrl.finish_binding(Some(0x72));
        assert!(fx.save_config && fx.keybinds_changed);
        assert!(!ctrl.is_binding());
        assert_eq!(ctrl.config.menu_key, 0x72);
        assert_eq!(row_text(&ctrl, "settings_menu_key"), "F3");

        // Chat key -> F3 swaps: chat F3, menu gets the old chat key.
        select_row(&mut ctrl, "settings_chat_key");
        ctrl.handle_event(InputEvent::Select);
        ctrl.finish_binding(Some(0x72));
        assert_eq!((ctrl.config.chat_key, ctrl.config.menu_key), (0x72, 0xDD));

        // Cancel keeps it.
        ctrl.handle_event(InputEvent::Select);
        let fx = ctrl.finish_binding(None);
        assert!(!fx.save_config);
        assert_eq!(ctrl.config.chat_key, 0x72);
        assert_eq!(row_text(&ctrl, "settings_chat_key"), "F3");

        // Controller combo cycles to LB + D-pad Right.
        select_row(&mut ctrl, "settings_pad_combo");
        let fx = ctrl.handle_event(InputEvent::Select);
        assert!(fx.keybinds_changed && fx.save_config);
        assert_eq!(ctrl.config.pad_combo, PadCombo::LbDpadRight);

        assert!(!crate::input::is_bindable_vk(0x1B) && !crate::input::is_bindable_vk(0x0D));
        assert!(crate::input::is_bindable_vk(0xDD) && crate::input::is_bindable_vk(0x54));
    }

    #[test]
    fn chat_key_opens_box_enter_sends_and_closes_esc_cancels() {
        let mut ctrl = test_controller();
        assert!(!ctrl.open_chat(), "no chat box outside a session");

        let connected = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Tide".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 1,
            ..SessionSnapshot::default()
        };
        ctrl.sync_session(&connected, &HostStatusSnapshot::idle(true), None);
        assert!(ctrl.ui.menu.page("root").unwrap().items.iter().any(|i| i.id == "chat"));

        assert!(ctrl.open_chat());
        assert!(ctrl.ui.menu.is_open());
        assert_eq!(ctrl.ui.menu.current_page_id(), "chat");
        assert!(ctrl.ui.is_typing_text());

        for ch in "hi all".chars() {
            ctrl.handle_event(InputEvent::Char(ch));
        }
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, Some(MenuSessionAction::SendChat("hi all".into())));
        assert!(!ctrl.ui.menu.is_open(), "quick chat closes after sending");
        assert_eq!(ctrl.ui.menu.current_page_id(), "root");

        // Esc cancels without sending and closes too; the box is empty next time.
        assert!(ctrl.open_chat());
        ctrl.handle_event(InputEvent::Char('x'));
        let fx = ctrl.handle_event(InputEvent::Back);
        assert_eq!(fx.session_action, None);
        assert!(!ctrl.ui.menu.is_open());
        assert!(ctrl.open_chat());
        assert_eq!(ctrl.read_text_field("chat", "chat_input").as_deref(), Some(""));
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx.session_action, None, "empty message is not sent");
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

        // Open menu -> bottom-right shows "MP 1.0.2", top-left stays empty.
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.is_open());
        assert_eq!(ctrl.ui.hud.top_left, "");
        assert_eq!(ctrl.ui.hud.bottom_right, "MP 1.0.2");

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
        assert_eq!(ctrl.ui.hud.bottom_right, "MP 1.0.2");

        // Close menu -> Preview HUD stays visible with both corners.
        let fx = ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(fx.menu_closed);
        assert!(!ctrl.ui.menu.is_open());
        assert!(ctrl.ui.is_visible());
        assert_eq!(ctrl.ui.hud.top_left, "— ms · 1/8 · Host: Tide");
        assert_eq!(ctrl.ui.hud.bottom_right, "MP 1.0.2");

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
            ..Default::default()
        };
        let host_snap = HostStatusSnapshot {
            active: true,
            use_tunnel: true,
            port: 27460,
            status_line: "Hosting · share link: https://vice-demo.trycloudflare.com".into(),
            note_line: "Public IP hidden via Cloudflare Tunnel".into(),
            share_link: Some("https://vice-demo.trycloudflare.com".into()),
            browser_line: None,
        };

        ctrl.sync_session(&connected_snap, &host_snap, None);
        // Live HUD is always shown while connected, even when menu is closed.
        assert!(ctrl.ui.is_visible());
        assert_eq!(ctrl.ui.hud.top_left, "46 ms · 3/8 · Host: Tide");
        assert_eq!(ctrl.ui.hud.bottom_right, "MP 1.0.2");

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
        let leave_idx = ctrl
            .ui
            .menu
            .page("root")
            .unwrap()
            .items
            .iter()
            .position(|i| i.id == "leave")
            .expect("leave item on root page while connected");
        ctrl.ui.menu.page_mut("root").unwrap().selected = leave_idx;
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
        assert_eq!(val("about_version").as_deref(), Some("MP 1.0.2"));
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

        // Server Browser opens with Refresh on top and requests a background fetch.
        let fx_browser = ctrl.handle_event(InputEvent::Select);
        assert!(fx_browser.refresh_browser);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");
        assert_eq!(
            ctrl.ui.menu.current_page().unwrap().items[0].label,
            "Refresh"
        );
        assert_eq!(
            ctrl.ui.menu.current_page().unwrap().items[1].label,
            "Loading"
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

    #[test]
    fn players_page_shows_between_join_and_settings_only_while_connected_and_pops_on_kick() {
        let mut ctrl = test_controller();
        let root_ids = |c: &MpMenuController| -> Vec<String> {
            c.ui.menu
                .page("root")
                .unwrap()
                .items
                .iter()
                .map(|i| i.id.clone())
                .collect()
        };

        // Idle -> Players hidden.
        assert_eq!(
            root_ids(&ctrl),
            vec!["server_browser", "host", "join", "settings", "about"]
        );

        // Connecting -> Players still hidden.
        let connecting = SessionSnapshot {
            state: SessionState::Connecting {
                target: "127.0.0.1:27460".into(),
            },
            ..SessionSnapshot::default()
        };
        ctrl.sync_session(&connecting, &HostStatusSnapshot::idle(true), None);
        assert!(!root_ids(&ctrl).iter().any(|id| id == "players"));

        // Connected -> Players visible strictly between Join and Settings.
        let connected = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 2,
            local_player_name: "Alex".into(),
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 2,
            rtt_ms: Some(38),
            clock_offset_ms: 0,
            is_hosting: false,
            target_display: "127.0.0.1:27460".into(),
            roster: vec![
                RosterPlayer {
                    id: 1,
                    name: "Tide".into(),
                    ping_ms: 12,
                },
                RosterPlayer {
                    id: 2,
                    name: "Alex".into(),
                    ping_ms: 38,
                },
            ],
            ..Default::default()
        };
        ctrl.sync_session(&connected, &HostStatusSnapshot::idle(true), None);
        assert_eq!(
            root_ids(&ctrl),
            vec![
                "server_browser",
                "host",
                "join",
                "players",
                "chat",
                "settings",
                "about",
                "leave"
            ]
        );

        // Navigate into Players page, then simulate getting kicked by the host.
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("players"));
        assert_eq!(ctrl.ui.menu.current_page_id(), "players");

        let kicked = SessionSnapshot {
            state: SessionState::Disconnected {
                reason: KICKED_BY_HOST_REASON.into(),
            },
            ..SessionSnapshot::default()
        };
        ctrl.sync_session(
            &kicked,
            &HostStatusSnapshot::idle(true),
            Some(KICKED_BY_HOST_REASON),
        );

        // Players and Leave removed; menu popped out of Players back to root.
        assert_eq!(
            root_ids(&ctrl),
            vec!["server_browser", "host", "join", "settings", "about"]
        );
        assert_eq!(ctrl.ui.menu.current_page_id(), "root");

        // Join status and HUD notice both show the exact kick reason.
        let join_status = ctrl
            .ui
            .menu
            .page("join")
            .unwrap()
            .items
            .iter()
            .find(|i| i.id == "join_status")
            .and_then(MenuItem::right_text);
        assert_eq!(join_status.as_deref(), Some(KICKED_BY_HOST_REASON));
        assert_eq!(ctrl.ui.hud.top_left, KICKED_BY_HOST_REASON);

        // Closing menu while HUD notice is still active keeps the kick notice visible on HUD.
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.is_visible());
        assert_eq!(ctrl.ui.hud.top_left, KICKED_BY_HOST_REASON);

        // Once the HUD notice expires, HUD clears cleanly back to invisible (0 quads).
        ctrl.sync_session(&kicked, &HostStatusSnapshot::idle(true), None);
        assert!(!ctrl.ui.is_visible());
    }

    #[test]
    fn players_page_host_can_kick_others_not_self_and_non_host_is_read_only() {
        // 1. Host view: self marked (you) (host) & non-selectable, others offer Kick.
        let mut host_ctrl = test_controller();
        let host_snap = HostStatusSnapshot {
            active: true,
            use_tunnel: false,
            port: 27460,
            status_line: "Hosting on 127.0.0.1:27460".into(),
            note_line: DIRECT_HOST_NOTE.into(),
            share_link: Some("127.0.0.1:27460".into()),
            browser_line: None,
        };
        let mut host_session = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Tide".into(),
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 3,
            rtt_ms: Some(1),
            clock_offset_ms: 0,
            is_hosting: true,
            target_display: "127.0.0.1:27460".into(),
            roster: vec![
                RosterPlayer {
                    id: 1,
                    name: "Tide".into(),
                    ping_ms: 1,
                },
                RosterPlayer {
                    id: 2,
                    name: "Alex".into(),
                    ping_ms: 46,
                },
                RosterPlayer {
                    id: 3,
                    name: "Bob".into(),
                    ping_ms: 0,
                },
            ],
            ..Default::default()
        };
        host_ctrl.sync_session(&host_session, &host_snap, None);

        // Open menu and navigate to Players via root submenu.
        host_ctrl.handle_event(InputEvent::ToggleOpen);
        host_ctrl.handle_event(InputEvent::Down); // host
        host_ctrl.handle_event(InputEvent::Down); // join
        host_ctrl.handle_event(InputEvent::Down); // players
        host_ctrl.handle_event(InputEvent::Select);
        assert_eq!(host_ctrl.ui.menu.current_page_id(), "players");

        let players_page = host_ctrl.ui.menu.page("players").unwrap();
        assert_eq!(players_page.items.len(), 3);
        assert_eq!(players_page.items[0].label, "Tide (you) (host) · 1 ms");
        assert!(
            !players_page.items[0].is_selectable(),
            "host must not be able to select/kick themselves"
        );
        assert_eq!(players_page.items[1].label, "Alex · 46 ms");
        assert!(players_page.items[1].is_selectable());
        assert_eq!(players_page.items[2].label, "Bob");
        assert!(players_page.items[2].is_selectable());
        // Initial cursor skips non-selectable self and lands on Alex (index 1).
        assert_eq!(players_page.selected, 1);

        // Move to Bob (index 2) and ensure a ping-only roster refresh preserves selection on Bob.
        host_ctrl.handle_event(InputEvent::Down);
        assert_eq!(host_ctrl.ui.menu.page("players").unwrap().selected, 2);
        host_session.roster[2].ping_ms = 64;
        host_ctrl.sync_session(&host_session, &host_snap, None);
        assert_eq!(host_ctrl.ui.menu.page("players").unwrap().selected, 2);
        assert_eq!(
            host_ctrl.ui.menu.page("players").unwrap().items[2].label,
            "Bob · 64 ms"
        );

        // Identical snapshot does not rebuild UI or bump generation.
        let gen_before = host_ctrl.ui.generation();
        host_ctrl.sync_session(&host_session, &host_snap, None);
        assert_eq!(host_ctrl.ui.generation(), gen_before);

        // Select Bob -> opens player_action page titled "Bob" offering "Kick".
        host_ctrl.handle_event(InputEvent::Select);
        assert_eq!(host_ctrl.ui.menu.current_page_id(), "player_action");
        let action_page = host_ctrl.ui.menu.page("player_action").unwrap();
        assert_eq!(action_page.title, "Bob");
        assert_eq!(action_page.selected_item().unwrap().id, "player_kick");
        assert_eq!(action_page.selected_item().unwrap().label, "Kick");

        // Trigger Kick -> emits KickPlayer(3, "Bob") and returns to Players page.
        let fx_kick = host_ctrl.handle_event(InputEvent::Select);
        assert_eq!(
            fx_kick.session_action,
            Some(MenuSessionAction::KickPlayer {
                player_id: 3,
                player_name: "Bob".into(),
            })
        );
        assert_eq!(host_ctrl.ui.menu.current_page_id(), "players");

        // Solo host (only self in roster) cannot open player_action or kick self.
        host_session.roster.retain(|p| p.id == 1);
        host_session.player_count = 1;
        host_ctrl.sync_session(&host_session, &host_snap, None);
        let fx_self = host_ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx_self.session_action, None);
        assert_eq!(host_ctrl.ui.menu.current_page_id(), "players");

        // 2. Non-host view: read-only list with (host), (you), and ping; Select does nothing.
        let mut guest_ctrl = test_controller();
        let guest_session = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 2,
            local_player_name: "Alex".into(),
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 3,
            rtt_ms: Some(42),
            clock_offset_ms: 0,
            is_hosting: false,
            target_display: "127.0.0.1:27460".into(),
            roster: vec![
                RosterPlayer {
                    id: 1,
                    name: "Tide".into(),
                    ping_ms: 12,
                },
                RosterPlayer {
                    id: 2,
                    name: "Alex".into(),
                    ping_ms: 42,
                },
                RosterPlayer {
                    id: 3,
                    name: "Bob".into(),
                    ping_ms: 0,
                },
            ],
            ..Default::default()
        };
        guest_ctrl.sync_session(&guest_session, &HostStatusSnapshot::idle(false), None);
        guest_ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(guest_ctrl.ui.menu.push_page("players"));

        let gpage = guest_ctrl.ui.menu.page("players").unwrap();
        assert_eq!(gpage.items.len(), 3);
        assert_eq!(gpage.items[0].label, "Tide (host)");
        assert_eq!(gpage.items[0].right_text().as_deref(), Some("12 ms"));
        assert_eq!(gpage.items[1].label, "Alex (you)");
        assert_eq!(gpage.items[1].right_text().as_deref(), Some("42 ms"));
        assert_eq!(gpage.items[2].label, "Bob");
        assert_eq!(gpage.items[2].right_text(), None);
        assert!(
            gpage.items.iter().all(|i| !i.is_selectable()),
            "non-host Players page must be strictly read-only"
        );

        let fx_guest = guest_ctrl.handle_event(InputEvent::Select);
        assert_eq!(fx_guest.session_action, None);
        assert_eq!(guest_ctrl.ui.menu.current_page_id(), "players");
    }

    #[test]
    fn browser_rows_format_sanitise_full_version_mismatch_cap_and_join() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);

        // Open Server Browser -> triggers refresh_browser & shows Loading.
        let fx_open = ctrl.handle_event(InputEvent::Select);
        assert!(fx_open.refresh_browser);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");
        assert_eq!(ctrl.ui.menu.page("browser").unwrap().items[0].label, "Refresh");
        assert_eq!(ctrl.ui.menu.page("browser").unwrap().items[1].label, "Loading");

        // Empty list -> "No public servers right now".
        ctrl.apply_browser_result(Ok(vec![]));
        assert_eq!(
            ctrl.ui.menu.page("browser").unwrap().items[1].label,
            "No public servers right now"
        );

        // Error -> "Couldn't reach the server list: <reason>".
        ctrl.apply_browser_result(Err("timed out".into()));
        assert_eq!(
            ctrl.ui.menu.page("browser").unwrap().items[1].label,
            "Couldn't reach the server list: timed out"
        );

        // Pressing Refresh triggers another fetch.
        let fx_ref = ctrl.handle_event(InputEvent::Select);
        assert!(fx_ref.refresh_browser);
        assert_eq!(ctrl.ui.menu.page("browser").unwrap().items[1].label, "Loading");

        // Deliver servers: normal, full, version mismatch, dirty untrusted name.
        let make_entry = |id: &str, name: &str, host: &str, players: u16, max: u16, ver: &str, addr: &str| {
            MasterServerEntry {
                server_id: id.into(),
                name: name.into(),
                host_name: host.into(),
                players,
                max_players: max,
                mp_version: ver.into(),
                proto_version: 3,
                address: addr.into(),
                uses_tunnel: addr.starts_with("https://"),
                region: None,
                last_seen: 1_700_000_000,
            }
        };

        let servers = vec![
            make_entry(
                "01",
                "Full Lobby",
                "Alice",
                8,
                8,
                MP_VERSION,
                "https://full-room.trycloudflare.com",
            ),
            make_entry(
                "02",
                "Tide's\n\x00 session",
                "Tide\u{202E}",
                3,
                8,
                MP_VERSION,
                "https://tide-room.trycloudflare.com",
            ),
            make_entry(
                "03",
                "Older Build",
                "Bob",
                2,
                8,
                "1.0.0",
                "203.0.113.5:27460",
            ),
        ];
        ctrl.apply_browser_result(Ok(servers));

        let page = ctrl.ui.menu.page("browser").unwrap();
        assert_eq!(page.items[1].label, "3 servers");
        assert_eq!(page.items[2].label, "Full Lobby   8/8   Alice (full)");
        assert!(!page.items[2].is_selectable(), "full server must not be selectable");
        assert_eq!(page.items[3].label, "Tide's session   3/8   Tide");
        assert!(page.items[3].is_selectable());
        assert_eq!(page.items[4].label, "Older Build   2/8   Bob (v1.0.0)");
        assert!(page.items[4].is_selectable());

        // Down from Refresh skips Status label AND skips Full Lobby, landing on Tide's session!
        ctrl.handle_event(InputEvent::Down);
        assert_eq!(ctrl.ui.menu.page("browser").unwrap().selected, 3);

        // Selecting Tide's session joins via the exact Join by Link path, updates last_server,
        // and closes the menu for a fluid transition.
        let fx_join = ctrl.handle_event(InputEvent::Select);
        assert_eq!(
            fx_join.session_action,
            Some(MenuSessionAction::Join(
                "https://tide-room.trycloudflare.com".into()
            ))
        );
        assert!(fx_join.save_config);
        assert!(fx_join.menu_closed);
        assert!(!ctrl.ui.menu.is_open());
        assert_eq!(
            ctrl.config.last_server,
            "https://tide-room.trycloudflare.com"
        );

        // Reopen menu, move down to Older Build, and select -> joins direct IP:port and closes.
        ctrl.handle_event(InputEvent::ToggleOpen);
        ctrl.handle_event(InputEvent::Down);
        let fx_direct = ctrl.handle_event(InputEvent::Select);
        assert_eq!(
            fx_direct.session_action,
            Some(MenuSessionAction::Join("203.0.113.5:27460".into()))
        );
        assert!(fx_direct.menu_closed);
        assert!(!ctrl.ui.menu.is_open());

        // Cap at 30 rows while preserving master's exact order.
        let many: Vec<MasterServerEntry> = (0..45)
            .map(|i| {
                make_entry(
                    &format!("{i:032x}"),
                    &format!("Room #{i:02}"),
                    "Host",
                    1,
                    8,
                    MP_VERSION,
                    "203.0.113.10:27460",
                )
            })
            .collect();
        ctrl.apply_browser_result(Ok(many));
        let page = ctrl.ui.menu.page("browser").unwrap();
        assert_eq!(ctrl.browser_rows().len(), MAX_BROWSER_ROWS);
        assert_eq!(page.items.len(), 2 + MAX_BROWSER_ROWS);
        assert_eq!(page.items[1].label, "30 servers");
        assert!(page.items[2].label.starts_with("Room #00"));
        assert!(page.items[31].label.starts_with("Room #29"));
    }

    #[test]
    fn host_page_shows_browser_listing_line_only_when_present() {
        let mut ctrl = test_controller();
        let mut snap = HostStatusSnapshot {
            active: true,
            use_tunnel: true,
            port: 27460,
            status_line: "Hosting".into(),
            note_line: "Tunnel".into(),
            share_link: Some("https://abc.trycloudflare.com".into()),
            browser_line: None,
        };
        ctrl.sync_session(&SessionSnapshot::default(), &snap, None);
        assert!(
            !ctrl
                .ui
                .menu
                .page("host")
                .unwrap()
                .items
                .iter()
                .any(|i| i.id == "host_browser")
        );

        snap.browser_line = Some("Listed in server browser".into());
        ctrl.sync_session(&SessionSnapshot::default(), &snap, None);
        let val = ctrl
            .ui
            .menu
            .page("host")
            .unwrap()
            .items
            .iter()
            .find(|i| i.id == "host_browser")
            .and_then(MenuItem::right_text);
        assert_eq!(val.as_deref(), Some("Listed in server browser"));

        snap.browser_line = Some("Listing failed: timed out".into());
        ctrl.sync_session(&SessionSnapshot::default(), &snap, None);
        let val = ctrl
            .ui
            .menu
            .page("host")
            .unwrap()
            .items
            .iter()
            .find(|i| i.id == "host_browser")
            .and_then(MenuItem::right_text);
        assert_eq!(val.as_deref(), Some("Listing failed: timed out"));

        snap.browser_line = None;
        ctrl.sync_session(&SessionSnapshot::default(), &snap, None);
        assert!(
            !ctrl
                .ui
                .menu
                .page("host")
                .unwrap()
                .items
                .iter()
                .any(|i| i.id == "host_browser")
        );
    }

    #[test]
    fn ui_position_settings_apply_live_and_shift_layout() {
        let mut ctrl = test_controller();
        assert_eq!(ctrl.config.ui_anchor, MenuAnchor::Left);
        assert_eq!(ctrl.ui.menu.placement.anchor, MenuAnchor::Left);
        assert_eq!(ctrl.config.ui_offset_y, -25);
        assert_eq!(ctrl.ui.menu.placement.offset_y_pct, -25);

        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("settings"));

        let atlas = FontAtlas::builtin();
        let left_rect = build_layout(&ctrl.ui, &atlas, 1920, 1080)
            .menu_panel
            .expect("left panel");

        // Jump to Menu Position and switch Left -> Center.
        let anchor_idx = ctrl
            .ui
            .menu
            .page("settings")
            .unwrap()
            .items
            .iter()
            .position(|i| i.id == "settings_ui_anchor")
            .unwrap();
        ctrl.ui.menu.page_mut("settings").unwrap().selected = anchor_idx;

        let g_before = ctrl.ui.generation();
        let fx_anchor = ctrl.handle_event(InputEvent::Right);
        assert!(fx_anchor.save_config);
        assert_eq!(ctrl.config.ui_anchor, MenuAnchor::Center);
        assert_eq!(ctrl.ui.menu.placement.anchor, MenuAnchor::Center);
        assert!(ctrl.ui.generation() > g_before);

        let center_rect = build_layout(&ctrl.ui, &atlas, 1920, 1080)
            .menu_panel
            .expect("center panel");
        assert!(
            center_rect.x > left_rect.x,
            "Center anchor ({}) should sit right of Left ({})",
            center_rect.x,
            left_rect.x
        );

        // Down to Menu X Offset (0% -> +5%) and Menu Y Offset (-25% -> -20%).
        ctrl.handle_event(InputEvent::Down);
        let fx_ox = ctrl.handle_event(InputEvent::Right);
        assert!(fx_ox.save_config);
        assert_eq!(ctrl.config.ui_offset_x, 5);

        ctrl.handle_event(InputEvent::Down);
        let fx_oy = ctrl.handle_event(InputEvent::Right);
        assert!(fx_oy.save_config);
        assert_eq!(ctrl.config.ui_offset_y, -20);

        let shifted_rect = build_layout(&ctrl.ui, &atlas, 1920, 1080)
            .menu_panel
            .expect("offset panel");
        assert!(shifted_rect.y > center_rect.y);
    }

    #[test]
    fn ui_scale_setting_resizes_the_menu_and_is_saved() {
        let mut ctrl = test_controller();
        assert_eq!(ctrl.config.ui_scale_pct, 125, "default is 125%");
        assert_eq!(ctrl.ui.ui_scale_pct(), 125);
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("settings"));
        let atlas = FontAtlas::builtin();
        let w125 = build_layout(&ctrl.ui, &atlas, 1920, 1080).menu_panel.unwrap().w;

        let idx = ctrl
            .ui
            .menu
            .page("settings")
            .unwrap()
            .items
            .iter()
            .position(|i| i.id == "settings_ui_scale")
            .unwrap();
        ctrl.ui.menu.page_mut("settings").unwrap().selected = idx;
        assert_eq!(val("settings_ui_scale", &ctrl).as_deref(), Some("125%"));

        // Left twice: 125% -> 110% -> 100%.
        ctrl.handle_event(InputEvent::Left);
        let fx = ctrl.handle_event(InputEvent::Left);
        assert!(fx.save_config);
        assert_eq!(ctrl.config.ui_scale_pct, 100);
        assert_eq!(ctrl.ui.ui_scale_pct(), 100);
        assert_eq!(val("settings_ui_scale", &ctrl).as_deref(), Some("100%"));
        let w100 = build_layout(&ctrl.ui, &atlas, 1920, 1080).menu_panel.unwrap().w;
        assert!((w125 / w100 - 1.25).abs() < 0.03, "{w125} vs {w100}");
        assert!(ctrl.config.to_ini_string().contains("ui_scale = 100"));

        // A saved scale is applied on start-up.
        let mut cfg = MpConfig::default();
        cfg.ui_scale_pct = 75;
        let restored = MpMenuController::new(cfg, AboutSnapshot::default());
        assert_eq!(restored.ui.ui_scale_pct(), 75);
        assert_eq!(val("settings_ui_scale", &restored).as_deref(), Some("75%"));

        fn val(id: &str, c: &MpMenuController) -> Option<String> {
            c.ui.menu.page("settings")?.items.iter().find(|i| i.id == id).and_then(|i| match &i.kind {
                MenuItemKind::Choice { options, selected } => options.get(*selected).cloned(),
                _ => None,
            })
        }
    }

    #[test]
    fn revamp_server_browser_renders_structured_rows_within_quad_cap() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");

        ctrl.apply_browser_result(Ok(vec![
            MasterServerEntry {
                server_id: "01".into(),
                name: "Vice City RP".into(),
                host_name: "Tide".into(),
                players: 14,
                max_players: 32,
                mp_version: MP_VERSION.into(),
                proto_version: 3,
                address: "https://vice-rp.trycloudflare.com".into(),
                uses_tunnel: true,
                region: Some("NA".into()),
                last_seen: 1_700_000_000,
            },
            MasterServerEntry {
                server_id: "02".into(),
                name: "Free Roam EU".into(),
                host_name: "Alex".into(),
                players: 8,
                max_players: 8,
                mp_version: MP_VERSION.into(),
                proto_version: 3,
                address: "203.0.113.9:27460".into(),
                uses_tunnel: false,
                region: Some("EU".into()),
                last_seen: 1_700_000_000,
            },
        ]));

        let atlas = FontAtlas::builtin();
        let out = build_layout(&ctrl.ui, &atlas, 1920, 1080);
        let panel = out.menu_panel.expect("browser panel");
        assert!(panel.w >= 700.0);
        assert!(out.quads.len() <= gottwoapples_mp_ui::MAX_QUADS);
    }

    #[test]
    fn chat_commands_help_and_tp_never_broadcast_and_chat_bg_toggle_saves() {
        crate::chat::clear();
        let mut ctrl = test_controller();
        assert!(ctrl.config.chat_background);

        let connected = SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: 1,
            local_player_name: "Tide".into(),
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 4,
            rtt_ms: Some(24),
            clock_offset_ms: 0,
            is_hosting: true,
            target_display: "127.0.0.1:27460".into(),
            roster: vec![
                RosterPlayer {
                    id: 1,
                    name: "Tide".into(),
                    ping_ms: 1,
                },
                RosterPlayer {
                    id: 2,
                    name: "Lucia_VP".into(),
                    ping_ms: 28,
                },
                RosterPlayer {
                    id: 3,
                    name: "Alex".into(),
                    ping_ms: 34,
                },
                RosterPlayer {
                    id: 4,
                    name: "Alexa".into(),
                    ping_ms: 40,
                },
            ],
            ..Default::default()
        };
        ctrl.sync_session(&connected, &HostStatusSnapshot::idle(true), None);
        assert!(ctrl.ui.hud.chat_background);

        let submit_quick_chat = |ctrl: &mut MpMenuController, msg: &str| -> MenuSideEffects {
            assert!(ctrl.open_chat());
            for ch in msg.chars() {
                ctrl.handle_event(InputEvent::Char(ch));
            }
            ctrl.handle_event(InputEvent::Select)
        };

        // 1. `/help` stays strictly local and lists `/help` and `/tp <username>`.
        let fx_help = submit_quick_chat(&mut ctrl, "/help");
        assert_eq!(fx_help.session_action, None, "/help must never broadcast to peers");
        assert!(!ctrl.ui.menu.is_open());
        assert!(ctrl.ui.hud.chat.iter().any(|l| l.contains("/help")));
        assert!(ctrl.ui.hud.chat.iter().any(|l| l.contains("/tp [player]")));

        // 2. `/tp luc` matches unique prefix `Lucia_VP` (id=2).
        let fx_tp_prefix = submit_quick_chat(&mut ctrl, "/tp luc");
        assert_eq!(
            fx_tp_prefix.session_action,
            Some(MenuSessionAction::TeleportToPlayer {
                player_id: 2,
                player_name: "Lucia_VP".into(),
            })
        );

        // 3. `/tp al` is ambiguous between `Alex` and `Alexa` -> local warning, no teleport.
        let fx_tp_ambig = submit_quick_chat(&mut ctrl, "/tp al");
        assert_eq!(fx_tp_ambig.session_action, None);
        assert!(
            ctrl.ui
                .hud
                .chat
                .last()
                .unwrap()
                .contains("Multiple players match 'al': Alex, Alexa")
        );

        // 4. `/tp Alex` resolves exact match even though `Alexa` shares prefix.
        let fx_tp_exact = submit_quick_chat(&mut ctrl, "/tp Alex");
        assert_eq!(
            fx_tp_exact.session_action,
            Some(MenuSessionAction::TeleportToPlayer {
                player_id: 3,
                player_name: "Alex".into(),
            })
        );

        // 5. `/tp Tide` refuses self-teleport locally.
        let fx_tp_self = submit_quick_chat(&mut ctrl, "/tp Tide");
        assert_eq!(fx_tp_self.session_action, None);
        assert!(
            ctrl.ui
                .hud
                .chat
                .last()
                .unwrap()
                .contains("You cannot teleport to yourself.")
        );

        // 6. `/tp Ghost` reports unknown player locally.
        let fx_tp_missing = submit_quick_chat(&mut ctrl, "/tp Ghost");
        assert_eq!(fx_tp_missing.session_action, None);
        assert!(
            ctrl.ui
                .hud
                .chat
                .last()
                .unwrap()
                .contains("Player 'Ghost' not found in session.")
        );

        // 7. Toggle `Chat Background` off in Settings -> saves config and updates HUD live.
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("settings"));
        let bg_idx = ctrl
            .ui
            .menu
            .page("settings")
            .unwrap()
            .items
            .iter()
            .position(|i| i.id == "settings_chat_background")
            .unwrap();
        ctrl.ui.menu.page_mut("settings").unwrap().selected = bg_idx;
        let fx_bg = ctrl.handle_event(InputEvent::Select);
        assert!(fx_bg.save_config);
        assert!(!ctrl.config.chat_background);
        assert!(!ctrl.ui.hud.chat_background);

        // 8. Verify teleport destination offsets and bridge handoff.
        assert_eq!(
            crate::driver::compute_teleport_destination([0.0, 0.0, 0.0], false),
            None
        );
        assert_eq!(
            crate::driver::compute_teleport_destination([100.0, -200.0, 15.0], false),
            Some([101.8, -199.4, 15.15])
        );
        assert_eq!(
            crate::driver::compute_teleport_destination([100.0, -200.0, 15.0], true),
            Some([103.5, -198.5, 15.35])
        );

        let bridge = crate::driver::SharedSessionBridge::new();
        assert!(bridge.take_game_commands().is_empty());
        bridge.request_teleport(3, "Alex".into());
        bridge.request_game_command(crate::driver::GameCommand::ShowTime);
        assert_eq!(
            bridge.take_game_commands(),
            vec![
                crate::driver::GameCommand::Teleport(crate::driver::TeleportTarget::Player {
                    player_id: 3,
                    player_name: "Alex".into(),
                }),
                crate::driver::GameCommand::ShowTime,
            ]
        );
        assert!(bridge.take_game_commands().is_empty());
        crate::chat::clear();
    }

    fn command_session(local_id: u16, ops: Vec<u16>, supported: bool) -> SessionSnapshot {
        let p = |id: u16, name: &str| RosterPlayer {
            id,
            name: name.into(),
            ping_ms: 20,
        };
        SessionSnapshot {
            state: SessionState::Connected,
            local_player_id: local_id,
            local_player_name: ["", "Tide", "Andy", "Lucia"][usize::from(local_id)].into(),
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_count: 3,
            is_hosting: local_id == 1,
            roster: vec![p(1, "Tide"), p(2, "Andy"), p(3, "Lucia")],
            op_ids: ops,
            commands_supported: supported,
            ..Default::default()
        }
    }

    fn submit(ctrl: &mut MpMenuController, msg: &str) -> MenuSideEffects {
        assert!(ctrl.open_chat());
        for ch in msg.chars() {
            ctrl.handle_event(InputEvent::Char(ch));
        }
        ctrl.handle_event(InputEvent::Select)
    }

    fn last_line(ctrl: &MpMenuController) -> String {
        ctrl.ui.hud.chat.last().cloned().unwrap_or_default()
    }

    #[test]
    fn admin_chat_commands_check_rights_locally_and_route_to_server_or_game() {
        use crate::driver::{GameCommand, TeleportTarget};
        use gottwoapples_mp_proto::AdminCommand;
        crate::chat::clear();
        let idle = HostStatusSnapshot::idle(true);

        // Plain player (Andy, id 2): self teleports work, host/OP commands are refused locally.
        let mut ctrl = test_controller();
        ctrl.sync_session(&command_session(2, vec![], true), &idle, None);
        assert_eq!(
            submit(&mut ctrl, "/tp").session_action,
            Some(MenuSessionAction::Game(GameCommand::Teleport(
                TeleportTarget::Waypoint
            )))
        );
        assert_eq!(
            submit(&mut ctrl, "/tp Lucia").session_action,
            Some(MenuSessionAction::TeleportToPlayer {
                player_id: 3,
                player_name: "Lucia".into()
            })
        );
        for cmd in [
            "/tp Lucia Tide",
            "/tp @a",
            "/kick Lucia",
            "/time set night",
            "/weather 44",
        ] {
            assert_eq!(submit(&mut ctrl, cmd).session_action, None, "{cmd}");
            assert!(last_line(&ctrl).contains("host or an OP"), "{cmd}");
        }
        assert_eq!(submit(&mut ctrl, "/op Lucia").session_action, None);
        assert!(last_line(&ctrl).contains("Only the host"));
        assert_eq!(
            submit(&mut ctrl, "/time").session_action,
            Some(MenuSessionAction::Game(GameCommand::ShowTime))
        );
        submit(&mut ctrl, "/list");
        assert!(last_line(&ctrl).contains("Players (3/8): Tide (host), Andy, Lucia"));

        // Same player once made OP: commands go to the server.
        ctrl.sync_session(&command_session(2, vec![2], true), &idle, None);
        assert_eq!(
            submit(&mut ctrl, "/tp Lucia Tide").session_action,
            Some(MenuSessionAction::Admin(
                AdminCommand::TeleportPlayerToPlayer {
                    player_id: 3,
                    target_id: 1
                }
            ))
        );
        // Moving yourself to someone is just a normal self-teleport.
        assert_eq!(
            submit(&mut ctrl, "/tp Andy Lucia").session_action,
            Some(MenuSessionAction::TeleportToPlayer {
                player_id: 3,
                player_name: "Lucia".into()
            })
        );
        assert_eq!(
            submit(&mut ctrl, "/tp @a Tide").session_action,
            Some(MenuSessionAction::Admin(
                AdminCommand::TeleportAllToPlayer { target_id: 1 }
            ))
        );
        assert_eq!(
            submit(&mut ctrl, "/tp @a").session_action,
            Some(MenuSessionAction::Game(GameCommand::TeleportAllToWaypoint))
        );
        // `all` and `*` do the same as `@a`.
        assert_eq!(
            submit(&mut ctrl, "/tp all Tide").session_action,
            Some(MenuSessionAction::Admin(
                AdminCommand::TeleportAllToPlayer { target_id: 1 }
            ))
        );
        assert_eq!(
            submit(&mut ctrl, "/tp *").session_action,
            Some(MenuSessionAction::Game(GameCommand::TeleportAllToWaypoint))
        );
        assert_eq!(
            submit(&mut ctrl, "/kick luc spamming").session_action,
            Some(MenuSessionAction::Admin(AdminCommand::Kick {
                player_id: 3,
                reason: "spamming".into()
            }))
        );
        assert_eq!(submit(&mut ctrl, "/kick Tide").session_action, None);
        assert!(last_line(&ctrl).contains("can't kick the host"));
        assert_eq!(
            submit(&mut ctrl, "/time set 6:30").session_action,
            Some(MenuSessionAction::Admin(AdminCommand::SetTime {
                hour: 6,
                minute: 30
            }))
        );
        assert_eq!(
            submit(&mut ctrl, "/weather Rain").session_action,
            Some(MenuSessionAction::Game(GameCommand::SetWeatherNamed {
                name: "rain".into()
            }))
        );
        assert_eq!(
            submit(&mut ctrl, "/weather reset").session_action,
            Some(MenuSessionAction::Admin(AdminCommand::SetWeather {
                weather: -1
            }))
        );
        submit(&mut ctrl, "/list");
        assert!(last_line(&ctrl).contains("Andy (OP)"));
        assert_eq!(
            submit(&mut ctrl, "/deop Andy").session_action,
            None,
            "OPs can't deop"
        );

        // Host (Tide): can give and take OP.
        let mut host = test_controller();
        host.sync_session(&command_session(1, vec![], true), &idle, None);
        assert_eq!(
            submit(&mut host, "/op andy").session_action,
            Some(MenuSessionAction::Admin(AdminCommand::Op { player_id: 2 }))
        );
        assert_eq!(
            submit(&mut host, "/deop Andy").session_action,
            Some(MenuSessionAction::Admin(AdminCommand::Deop {
                player_id: 2
            }))
        );

        // Older server without the command capability: explain instead of sending.
        host.sync_session(&command_session(1, vec![], false), &idle, None);
        assert_eq!(submit(&mut host, "/kick Andy").session_action, None);
        assert!(last_line(&host).contains("doesn't support host commands"));
        crate::chat::clear();
    }

    #[test]
    fn up_and_down_recall_sent_lines_in_the_chat_box() {
        crate::chat::clear();
        let mut ctrl = test_controller();
        ctrl.sync_session(&command_session(2, vec![], true), &HostStatusSnapshot::idle(true), None);
        submit(&mut ctrl, "/tp Lucia");
        submit(&mut ctrl, "hello all");

        // Opening with "/" and pressing Up shows the newest line; Up again the older one.
        assert!(ctrl.open_chat_with("/"));
        let field = |c: &MpMenuController| c.read_text_field("chat", "chat_input").unwrap();
        assert_eq!(ctrl.handle_event(InputEvent::Up), MenuSideEffects::default());
        assert_eq!(field(&ctrl), "hello all");
        ctrl.handle_event(InputEvent::Up);
        assert_eq!(field(&ctrl), "/tp Lucia");
        ctrl.handle_event(InputEvent::Up);
        assert_eq!(field(&ctrl), "/tp Lucia", "stays on the oldest");
        // Down walks back and finally restores what was typed.
        ctrl.handle_event(InputEvent::Down);
        assert_eq!(field(&ctrl), "hello all");
        ctrl.handle_event(InputEvent::Down);
        assert_eq!(field(&ctrl), "/");

        // A recalled command can be sent again with Enter.
        ctrl.handle_event(InputEvent::Up);
        ctrl.handle_event(InputEvent::Up);
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(
            fx.session_action,
            Some(MenuSessionAction::TeleportToPlayer { player_id: 3, player_name: "Lucia".into() })
        );
        crate::chat::clear();
    }

    #[test]
    fn slash_opens_chat_prefilled_and_tab_completes_in_the_chat_box() {
        crate::chat::clear();
        let mut ctrl = test_controller();
        ctrl.sync_session(
            &command_session(2, vec![], true),
            &HostStatusSnapshot::idle(true),
            None,
        );
        assert!(ctrl.open_chat_with("/"));
        assert_eq!(
            ctrl.read_text_field("chat", "chat_input").as_deref(),
            Some("/")
        );
        for ch in "te".chars() {
            ctrl.handle_event(InputEvent::Char(ch));
        }
        let fx = ctrl.handle_event(InputEvent::Tab);
        assert_eq!(fx, MenuSideEffects::default());
        assert_eq!(
            ctrl.read_text_field("chat", "chat_input").as_deref(),
            Some("/teleport ")
        );
        for ch in "Lu".chars() {
            ctrl.handle_event(InputEvent::Char(ch));
        }
        ctrl.handle_event(InputEvent::Tab);
        assert_eq!(
            ctrl.read_text_field("chat", "chat_input").as_deref(),
            Some("/teleport Lucia ")
        );
        let fx = ctrl.handle_event(InputEvent::Select);
        assert_eq!(
            fx.session_action,
            Some(MenuSessionAction::TeleportToPlayer {
                player_id: 3,
                player_name: "Lucia".into()
            })
        );
        crate::chat::clear();
    }
}
