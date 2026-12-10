// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust Gate 1 MP menu, HUD, settings, and About page wiring on top of `gottwoapples-mp-ui`.
//!
//! Zero Win32 or D3D12 dependencies so every interaction (F11 open/close, Join paste & save,
//! Public+Tunnel privacy confirm dialog, Preview HUD, Profiler toggle, About fields) can be
//! verified deterministically in unit tests.

use gottwoapples_mp_proto::MP_VERSION;
use gottwoapples_mp_ui::{
    ConfirmDialog, Hud, InputEvent, InputState, Menu, MenuItem, MenuItemKind, MenuPage, PressTimer,
    TextInputField, UiAction, UiState, handle_ui_input,
};

use crate::config::{MpConfig, sanitize_player_name, sanitize_server_address};

/// Confirm dialog ID shown when turning `Public` on while `Cloudflare Tunnel` is off.
pub const CONFIRM_PUBLIC_NO_TUNNEL_ID: &str = "confirm_public_no_tunnel";

/// Exact privacy warning text required when turning Public on without Cloudflare Tunnel.
pub const PUBLIC_NO_TUNNEL_MESSAGE: &str =
    "Your IP address will be visible to everyone in the server browser. Turn on Cloudflare Tunnel to hide it.";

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

/// Side effects requested by [`MpMenuController`] after processing input events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuSideEffects {
    /// Persist updated [`MpConfig`] to `mp.ini`.
    pub save_config: bool,
    /// Profiler toggle changed to `Some(enabled)`.
    pub profiler_changed: Option<bool>,
    /// Menu closed on this step (caller should arm brief Esc/Backspace release latch).
    pub menu_closed: bool,
    /// Active text input finished/cancelled on this step (arm brief Enter/Esc release latch).
    pub text_edit_ended: bool,
}

/// Pure-Rust controller owning `UiState`, `PressTimer`, `MpConfig`, and Gate 1 menu rules.
pub struct MpMenuController {
    pub ui: UiState,
    pub timer: PressTimer,
    pub config: MpConfig,
    pub preview_hud: bool,
    about: AboutSnapshot,
}

impl MpMenuController {
    pub fn new(config: MpConfig, about: AboutSnapshot) -> Self {
        let mut ui = UiState::new();
        ui.menu = build_gate1_menu(&config, false, &about);
        ui.set_hud_visible(true);
        let mut ctrl = Self {
            ui,
            timer: PressTimer::new(),
            config,
            preview_hud: false,
            about,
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

    /// Formats a local player position for the About page (`"pos x, y, z"`).
    pub fn format_player_pos(pos: Option<[f32; 3]>) -> String {
        match pos {
            Some([x, y, z]) => format!("pos {x:.1}, {y:.1}, {z:.1}"),
            None => "pos \u{2014} (waiting)".into(),
        }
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
                self.set_label_value("join", "join_status", "Saved to mp.ini (connect coming soon)");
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
        // Only mutate UI items when the menu is open so an idle closed state never bumps
        // `ui.generation()`. When the menu opens (`UiAction::Opened` / `PageChanged("about")`),
        // `sync_about_labels` pushes the latest snapshot immediately.
        if self.ui.menu.is_open() {
            self.sync_about_labels();
        }
    }

    /// Recomputes corner HUD text according to Gate 1 rules:
    /// - Bottom-right `MP 1.0.0` while menu is open OR Preview HUD is on.
    /// - Top-left `— ms · 1/8 · Host: <player name>` when Preview HUD is on.
    /// - Empty (0 quads, 0.000 ms Present) when closed and Preview HUD is off.
    pub fn refresh_hud(&mut self) {
        if self.preview_hud {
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
            }
            UiAction::Closed => {
                fx.menu_closed = true;
            }
            UiAction::PageChanged(page_id) => {
                if page_id == "about" {
                    self.sync_about_labels();
                }
            }
            UiAction::Triggered(id) => {
                if id == "join_connect" {
                    let raw = self
                        .read_text_field("join", "join_address")
                        .unwrap_or_default();
                    let clean = sanitize_server_address(&raw);
                    if clean.is_empty() {
                        self.set_label_value("join", "join_status", "Enter a link or address first");
                    } else {
                        self.config.last_server = clean;
                        fx.save_config = true;
                        self.set_label_value(
                            "join",
                            "join_status",
                            "Saved to mp.ini (connect coming soon)",
                        );
                    }
                }
            }
            UiAction::TextSubmitted { id, value } => match id.as_str() {
                "join_address" => {
                    let clean = sanitize_server_address(&value);
                    self.set_text_field("join", "join_address", &clean);
                    self.config.last_server = clean.clone();
                    fx.save_config = true;
                    let msg = if clean.is_empty() {
                        "Cleared saved address"
                    } else {
                        "Saved to mp.ini (connect coming soon)"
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
                }
                "settings_preview_hud" => {
                    self.preview_hud = value;
                }
                "settings_profiler" => {
                    self.config.profile = value;
                    fx.save_config = true;
                    fx.profiler_changed = Some(value);
                }
                _ => {}
            },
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
            UiAction::ChoiceChanged { .. } | UiAction::ServerSelected(_) => {}
        }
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

fn build_gate1_menu(config: &MpConfig, preview_hud: bool, about: &AboutSnapshot) -> Menu {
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
        vec![MenuItem::label("host_placeholder", "Coming soon", "")],
    );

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
            MenuItem::label("join_status", "Status", "Connect coming soon"),
        ],
    )
    .with_wide(true);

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
    use gottwoapples_mp_ui::{FontAtlas, build_layout};

    fn test_controller() -> MpMenuController {
        let mut cfg = MpConfig::default();
        cfg.player_name = "Tide".into();
        let about = AboutSnapshot {
            load_path: r"G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP.dll".into(),
            our_menu_detected: true,
            hookhub_owner: "dxgi.dll (Menu)".into(),
            player_pos: Some([120.5, -340.2, 18.0]),
        };
        MpMenuController::new(cfg, about)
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
        assert!(atlas.glyph_in_tier(gottwoapples_mp_ui::FontTier::Small, '—').is_some());
        let layout = build_layout(&ctrl.ui, &atlas, 1920, 1080);
        assert!(!layout.quads.is_empty());
        assert!(layout.quads.iter().all(|q| q.is_shadowed_text()));
    }

    #[test]
    fn public_toggle_without_tunnel_shows_exact_confirm_dialog() {
        let mut ctrl = test_controller();
        assert!(!ctrl.config.public);
        assert!(!ctrl.config.use_tunnel);

        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("settings"));

        // Move to "Public" row and turn it on while Tunnel is off.
        ctrl.handle_event(InputEvent::Down);
        assert_eq!(
            ctrl.ui.menu.current_page().unwrap().selected_item().unwrap().id,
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
    fn join_paste_and_submit_saves_last_server_and_profiler_toggle_fires_side_effect() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);
        assert!(ctrl.ui.menu.push_page("join"));

        // Direct Ctrl+V paste while join_address is highlighted saves `last_server`.
        let fx_paste = ctrl.handle_event(InputEvent::Paste(
            "  https://vice-demo.trycloudflare.com\r\n".into(),
        ));
        assert!(fx_paste.save_config);
        assert_eq!(ctrl.config.last_server, "https://vice-demo.trycloudflare.com");

        // Edit and submit a new address.
        ctrl.handle_event(InputEvent::Select); // begin edit
        assert!(ctrl.ui.is_typing_text());
        ctrl.handle_event(InputEvent::Paste(":7777".into()));
        let fx_sub = ctrl.handle_event(InputEvent::Select); // commit edit
        assert!(fx_sub.save_config);
        assert!(fx_sub.text_edit_ended);
        assert_eq!(
            ctrl.config.last_server,
            "https://vice-demo.trycloudflare.com:7777"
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
        assert_eq!(val("about_player_pos").as_deref(), Some("pos 10.2, 20.5, 30.8"));
    }

    #[test]
    fn placeholder_pages_and_player_name_live_hud_update() {
        let mut ctrl = test_controller();
        ctrl.handle_event(InputEvent::ToggleOpen);

        // Server Browser placeholder: "Coming soon".
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "browser");
        assert_eq!(
            ctrl.ui.menu.current_page().unwrap().items[0].label,
            "Coming soon"
        );
        ctrl.handle_event(InputEvent::Back);

        // Host placeholder: "Coming soon".
        ctrl.handle_event(InputEvent::Down);
        ctrl.handle_event(InputEvent::Select);
        assert_eq!(ctrl.ui.menu.current_page_id(), "host");
        assert_eq!(
            ctrl.ui.menu.current_page().unwrap().items[0].label,
            "Coming soon"
        );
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
}
