// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust retained UI model for the plain GotTwoApples MP HUD and menu.
//!
//! Zero D3D or OS dependencies: every state transition is deterministic and unit-testable.

/// Plain corner HUD strings and chat box state shown while connected.
///
/// - `top_left`: e.g. `"46 ms · 3/8 · Host: Tide"`
/// - `bottom_right`: e.g. `"MP 1.0.0"`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hud {
    pub top_left: String,
    pub bottom_right: String,
    /// Recent chat lines (`"Name: message"` or `"[MP] ..."`), oldest first, drawn on the left.
    pub chat: Vec<String>,
    /// Draw a dark-grey translucent backdrop behind visible chat lines (default `true`).
    pub chat_background: bool,
}

impl Default for Hud {
    fn default() -> Self {
        Self {
            top_left: String::new(),
            bottom_right: String::new(),
            chat: Vec::new(),
            chat_background: true,
        }
    }
}

impl Hud {
    pub fn new(top_left: impl Into<String>, bottom_right: impl Into<String>) -> Self {
        Self {
            top_left: top_left.into(),
            bottom_right: bottom_right.into(),
            chat: Vec::new(),
            chat_background: true,
        }
    }

    /// Same HUD with `chat` lines attached.
    pub fn with_chat(mut self, chat: Vec<String>) -> Self {
        self.chat = chat;
        self
    }

    /// Enables or disables the dark-grey translucent backdrop behind visible chat lines.
    pub fn with_chat_background(mut self, enabled: bool) -> Self {
        self.chat_background = enabled;
        self
    }

    /// Formats the canonical top-left status string: `46 ms · 3/8 · Host: Tide`.
    pub fn format_status(ping_ms: u32, players: u16, max_players: u16, host_name: &str) -> String {
        format!("{ping_ms} ms \u{00B7} {players}/{max_players} \u{00B7} Host: {host_name}")
    }

    /// Convenience constructor for an active connected session.
    pub fn connected(
        ping_ms: u32,
        players: u16,
        max_players: u16,
        host_name: &str,
        version: &str,
    ) -> Self {
        Self {
            top_left: Self::format_status(ping_ms, players, max_players, host_name),
            bottom_right: format!("MP {version}"),
            chat: Vec::new(),
            chat_background: true,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.top_left.is_empty() && self.bottom_right.is_empty() && self.chat.is_empty()
    }
}

/// Screen anchor preset for placing the F11 MP menu on-screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuAnchor {
    #[default]
    TopLeft,
    TopCenter,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl MenuAnchor {
    pub const ALL: [MenuAnchor; 9] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::Left,
        Self::Center,
        Self::Right,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    pub const fn as_ini_str(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::TopCenter => "top-center",
            Self::TopRight => "top-right",
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::BottomLeft => "bottom-left",
            Self::BottomCenter => "bottom-center",
            Self::BottomRight => "bottom-right",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::TopLeft => "Top-Left",
            Self::TopCenter => "Top-Center",
            Self::TopRight => "Top-Right",
            Self::Left => "Left",
            Self::Center => "Center",
            Self::Right => "Right",
            Self::BottomLeft => "Bottom-Left",
            Self::BottomCenter => "Bottom-Center",
            Self::BottomRight => "Bottom-Right",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let norm: String = raw
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        match norm.as_str() {
            "topleft" => Some(Self::TopLeft),
            "topcenter" | "topmiddle" | "top" => Some(Self::TopCenter),
            "topright" => Some(Self::TopRight),
            "left" | "centerleft" | "middleleft" => Some(Self::Left),
            "center" | "middle" => Some(Self::Center),
            "right" | "centerright" | "middleright" => Some(Self::Right),
            "bottomleft" => Some(Self::BottomLeft),
            "bottomcenter" | "bottommiddle" | "bottom" => Some(Self::BottomCenter),
            "bottomright" => Some(Self::BottomRight),
            _ => None,
        }
    }
}

/// Minimum allowed fine screen offset percentage for [`MenuPlacement`].
pub const MIN_OFFSET_PCT: i8 = -40;

/// Maximum allowed fine screen offset percentage for [`MenuPlacement`].
pub const MAX_OFFSET_PCT: i8 = 40;

/// On-screen anchor and percentage offset controlling where the menu panel sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuPlacement {
    pub anchor: MenuAnchor,
    pub offset_x_pct: i8,
    pub offset_y_pct: i8,
}

impl MenuPlacement {
    pub fn new(anchor: MenuAnchor, offset_x_pct: i8, offset_y_pct: i8) -> Self {
        Self {
            anchor,
            offset_x_pct: offset_x_pct.clamp(MIN_OFFSET_PCT, MAX_OFFSET_PCT),
            offset_y_pct: offset_y_pct.clamp(MIN_OFFSET_PCT, MAX_OFFSET_PCT),
        }
    }
}

/// One row in the scrolling Server Browser list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerEntry {
    pub name: String,
    pub address: String,
    pub players: u16,
    pub max_players: u16,
    pub ping_ms: u32,
    pub host_name: String,
    pub region: String,
    pub uses_tunnel: bool,
    pub mp_version: String,
    pub is_full: bool,
    pub version_mismatch: bool,
}

impl ServerEntry {
    pub fn new(
        name: impl Into<String>,
        address: impl Into<String>,
        players: u16,
        max_players: u16,
        ping_ms: u32,
    ) -> Self {
        Self {
            name: name.into(),
            address: address.into(),
            players,
            max_players,
            ping_ms,
            host_name: String::new(),
            region: String::new(),
            uses_tunnel: false,
            mp_version: String::new(),
            is_full: false,
            version_mismatch: false,
        }
    }

    pub fn with_host_name(mut self, host_name: impl Into<String>) -> Self {
        self.host_name = host_name.into();
        self
    }

    pub fn with_region(mut self, region: impl Into<String>) -> Self {
        self.region = region.into();
        self
    }

    pub fn with_uses_tunnel(mut self, uses_tunnel: bool) -> Self {
        self.uses_tunnel = uses_tunnel;
        self
    }

    pub fn with_mp_version(mut self, mp_version: impl Into<String>) -> Self {
        self.mp_version = mp_version.into();
        self
    }

    pub fn with_is_full(mut self, is_full: bool) -> Self {
        self.is_full = is_full;
        self
    }

    pub fn with_version_mismatch(mut self, version_mismatch: bool) -> Self {
        self.version_mismatch = version_mismatch;
        self
    }

    /// Plain right-aligned column text: `"3/8  46 ms"`.
    pub fn summary_right(&self) -> String {
        format!("{}/{}  {} ms", self.players, self.max_players, self.ping_ms)
    }
}

/// Inline single-line text input field (e.g. Join by Link or Address, Player Name).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextInputField {
    pub value: String,
    pub placeholder: String,
    /// Cursor position as a Unicode scalar (`char`) index in `0..=self.char_len()`.
    pub cursor: usize,
    /// Maximum allowed character count.
    pub max_len: usize,
    /// True while actively capturing typed characters and clipboard paste.
    pub editing: bool,
    /// Saved pre-edit copy so pressing `Esc`/`Back` can cancel cleanly.
    saved_before_edit: Option<String>,
}

impl TextInputField {
    pub fn new(placeholder: impl Into<String>, max_len: usize) -> Self {
        Self {
            value: String::new(),
            placeholder: placeholder.into(),
            cursor: 0,
            max_len: max_len.max(1),
            editing: false,
            saved_before_edit: None,
        }
    }

    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        let s: String = value.into().chars().take(self.max_len).collect();
        self.cursor = s.chars().count();
        self.value = s;
        self
    }

    #[inline]
    pub fn char_len(&self) -> usize {
        self.value.chars().count()
    }

    fn byte_index_at_char(&self, char_idx: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.value.len())
    }

    pub fn begin_edit(&mut self) {
        if !self.editing {
            self.saved_before_edit = Some(self.value.clone());
            self.cursor = self.char_len();
            self.editing = true;
        }
    }

    pub fn commit_edit(&mut self) -> String {
        self.editing = false;
        self.saved_before_edit = None;
        self.value.clone()
    }

    pub fn cancel_edit(&mut self) {
        if let Some(prev) = self.saved_before_edit.take() {
            self.value = prev;
        }
        self.cursor = self.char_len();
        self.editing = false;
    }

    /// Inserts a printable character at the cursor if below `max_len`.
    pub fn insert_char(&mut self, ch: char) -> bool {
        if ch.is_control() || self.char_len() >= self.max_len {
            return false;
        }
        let idx = self.byte_index_at_char(self.cursor);
        self.value.insert(idx, ch);
        self.cursor += 1;
        true
    }

    /// Pastes clipboard text at the cursor, stripping control chars/newlines and trimming
    /// surrounding whitespace so copied invite URLs / `ip:port` strings work cleanly.
    pub fn paste(&mut self, raw: &str) -> bool {
        let cleaned: String = raw
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        if cleaned.is_empty() {
            return false;
        }
        let remaining = self.max_len.saturating_sub(self.char_len());
        if remaining == 0 {
            return false;
        }
        let to_insert: String = cleaned.chars().take(remaining).collect();
        let inserted_chars = to_insert.chars().count();
        let idx = self.byte_index_at_char(self.cursor);
        self.value.insert_str(idx, &to_insert);
        self.cursor += inserted_chars;
        inserted_chars > 0
    }

    pub fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let start = self.byte_index_at_char(self.cursor - 1);
        let end = self.byte_index_at_char(self.cursor);
        self.value.replace_range(start..end, "");
        self.cursor -= 1;
        true
    }

    pub fn delete(&mut self) -> bool {
        let len = self.char_len();
        if self.cursor >= len {
            return false;
        }
        let start = self.byte_index_at_char(self.cursor);
        let end = self.byte_index_at_char(self.cursor + 1);
        self.value.replace_range(start..end, "");
        true
    }

    pub fn move_left(&mut self) -> bool {
        if self.cursor > 0 {
            self.cursor -= 1;
            true
        } else {
            false
        }
    }

    pub fn move_right(&mut self) -> bool {
        if self.cursor < self.char_len() {
            self.cursor += 1;
            true
        } else {
            false
        }
    }

    pub fn move_home(&mut self) -> bool {
        if self.cursor != 0 {
            self.cursor = 0;
            true
        } else {
            false
        }
    }

    pub fn move_end(&mut self) -> bool {
        let len = self.char_len();
        if self.cursor != len {
            self.cursor = len;
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }
}

/// Modal confirmation dialog (e.g., public IP visibility warning).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmDialog {
    pub id: String,
    pub title: String,
    pub message: String,
    pub confirm_label: String,
    pub cancel_label: String,
    /// `false` = Cancel selected (safe default), `true` = Confirm selected.
    pub selected_confirm: bool,
}

impl ConfirmDialog {
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            message: message.into(),
            confirm_label: "Confirm".into(),
            cancel_label: "Cancel".into(),
            selected_confirm: false,
        }
    }

    /// Standard privacy warning shown before listing a hosted session publicly.
    pub fn public_server_warning() -> Self {
        Self::new(
            "confirm_public_host",
            "Public Server Browser",
            "Your IP address will be visible to everyone in the server browser.",
        )
    }

    pub fn with_labels(
        mut self,
        confirm_label: impl Into<String>,
        cancel_label: impl Into<String>,
    ) -> Self {
        self.confirm_label = confirm_label.into();
        self.cancel_label = cancel_label.into();
        self
    }
}

/// Behavior and visual right-hand display of a [`MenuItem`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuItemKind {
    /// Triggers a [`UiAction::Triggered`] event on `Select`.
    Action,
    /// Pushes another page onto the navigation stack on `Select`.
    Submenu { target_page: String },
    /// Read-only non-selectable informational row.
    Label { value: String },
    /// Boolean toggle displaying `on_text` / `off_text` (e.g. `"On"` / `"Off"`).
    Toggle {
        value: bool,
        on_text: String,
        off_text: String,
    },
    /// Multi-option cycle item (e.g. `"F11"` / `"F3"`).
    Choice {
        options: Vec<String>,
        selected: usize,
    },
    /// Editable text-input row (supports typing + `Paste`).
    TextInput(TextInputField),
    /// One selectable server row in the scrolling Server Browser list.
    ServerRow(ServerEntry),
}

/// A single row on a [`MenuPage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub kind: MenuItemKind,
}

impl MenuItem {
    pub fn action(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            kind: MenuItemKind::Action,
        }
    }

    pub fn submenu(
        id: impl Into<String>,
        label: impl Into<String>,
        target_page: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            kind: MenuItemKind::Submenu {
                target_page: target_page.into(),
            },
        }
    }

    pub fn label(id: impl Into<String>, label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: false,
            kind: MenuItemKind::Label {
                value: value.into(),
            },
        }
    }

    pub fn toggle(id: impl Into<String>, label: impl Into<String>, value: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            kind: MenuItemKind::Toggle {
                value,
                on_text: "On".into(),
                off_text: "Off".into(),
            },
        }
    }

    pub fn toggle_with_text(
        id: impl Into<String>,
        label: impl Into<String>,
        value: bool,
        on_text: impl Into<String>,
        off_text: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            kind: MenuItemKind::Toggle {
                value,
                on_text: on_text.into(),
                off_text: off_text.into(),
            },
        }
    }

    pub fn choice(
        id: impl Into<String>,
        label: impl Into<String>,
        options: Vec<String>,
        selected: usize,
    ) -> Self {
        let clamped = if options.is_empty() {
            0
        } else {
            selected.min(options.len() - 1)
        };
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            kind: MenuItemKind::Choice {
                options,
                selected: clamped,
            },
        }
    }

    pub fn text_input(
        id: impl Into<String>,
        label: impl Into<String>,
        field: TextInputField,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            kind: MenuItemKind::TextInput(field),
        }
    }

    pub fn server_row(id: impl Into<String>, entry: ServerEntry) -> Self {
        let label = entry.name.clone();
        Self {
            id: id.into(),
            label,
            enabled: true,
            kind: MenuItemKind::ServerRow(entry),
        }
    }

    /// Creates a `ServerRow` keeping an explicit formatted `label` (used for Classic compatibility)
    /// while attaching structured `ServerEntry` metadata for the Revamp Server Browser.
    pub fn server_row_with_label(
        id: impl Into<String>,
        label: impl Into<String>,
        entry: ServerEntry,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled: true,
            kind: MenuItemKind::ServerRow(entry),
        }
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// True if the cursor can land on this item.
    #[inline]
    pub fn is_selectable(&self) -> bool {
        !matches!(self.kind, MenuItemKind::Label { .. }) && self.enabled
    }

    /// Plain right-column text rendered for this item.
    pub fn right_text(&self) -> Option<String> {
        match &self.kind {
            MenuItemKind::Action => None,
            MenuItemKind::Submenu { .. } => Some(">".into()),
            MenuItemKind::Label { value } => {
                if value.is_empty() {
                    None
                } else {
                    Some(value.clone())
                }
            }
            MenuItemKind::Toggle {
                value,
                on_text,
                off_text,
            } => Some(if *value {
                on_text.clone()
            } else {
                off_text.clone()
            }),
            MenuItemKind::Choice { options, selected } => options.get(*selected).cloned(),
            MenuItemKind::TextInput(_) => None,
            MenuItemKind::ServerRow(entry) => {
                if self.label == entry.name {
                    Some(entry.summary_right())
                } else {
                    None
                }
            }
        }
    }
}

/// A single page inside [`Menu`] with selection and scrolling window state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuPage {
    pub id: String,
    pub title: String,
    pub items: Vec<MenuItem>,
    pub selected: usize,
    pub scroll_offset: usize,
    pub max_visible_rows: usize,
    /// Optional wider panel hint (e.g., Server Browser needs room for name + players + ping).
    pub wide: bool,
}

impl MenuPage {
    pub fn new(id: impl Into<String>, title: impl Into<String>, items: Vec<MenuItem>) -> Self {
        let mut page = Self {
            id: id.into(),
            title: title.into(),
            items,
            selected: 0,
            scroll_offset: 0,
            max_visible_rows: 10,
            wide: false,
        };
        page.select_first_selectable();
        page
    }

    pub fn with_max_visible_rows(mut self, rows: usize) -> Self {
        self.max_visible_rows = rows.max(1);
        self.sync_scroll();
        self
    }

    pub fn with_wide(mut self, wide: bool) -> Self {
        self.wide = wide;
        self
    }

    pub fn select_first_selectable(&mut self) {
        if let Some(idx) = self.items.iter().position(MenuItem::is_selectable) {
            self.selected = idx;
        } else {
            self.selected = 0;
        }
        self.sync_scroll();
    }

    /// Moves selection up or down by one selectable item, wrapping around.
    pub fn move_selection(&mut self, delta: isize) -> bool {
        let len = self.items.len();
        if len == 0 || !self.items.iter().any(MenuItem::is_selectable) {
            return false;
        }
        let start = self.selected.min(len - 1);
        let mut idx = start;
        for _ in 0..len {
            idx = if delta < 0 {
                if idx == 0 { len - 1 } else { idx - 1 }
            } else {
                (idx + 1) % len
            };
            if self.items[idx].is_selectable() {
                let changed = idx != self.selected;
                self.selected = idx;
                self.sync_scroll();
                return changed;
            }
        }
        false
    }

    /// Keeps `selected` inside `[scroll_offset, scroll_offset + max_visible_rows)`.
    pub fn sync_scroll(&mut self) {
        let len = self.items.len();
        if len == 0 {
            self.selected = 0;
            self.scroll_offset = 0;
            return;
        }
        if self.selected >= len {
            self.selected = len - 1;
        }
        let vis = self.max_visible_rows.max(1);
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + vis {
            self.scroll_offset = self.selected + 1 - vis;
        }
        let max_off = len.saturating_sub(vis);
        if self.scroll_offset > max_off {
            self.scroll_offset = max_off;
        }
    }

    /// Returns the slice range of items visible in the current scroll window.
    pub fn visible_range(&self) -> core::ops::Range<usize> {
        let start = self.scroll_offset.min(self.items.len());
        let end = (start + self.max_visible_rows.max(1)).min(self.items.len());
        start..end
    }

    #[inline]
    pub fn selected_item(&self) -> Option<&MenuItem> {
        self.items.get(self.selected)
    }

    #[inline]
    pub fn selected_item_mut(&mut self) -> Option<&mut MenuItem> {
        self.items.get_mut(self.selected)
    }
}

/// Semantic event returned by [`Menu::handle_input`] / [`UiState::handle_input`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiAction {
    Opened,
    Closed,
    PageChanged(String),
    Triggered(String),
    ToggleChanged { id: String, value: bool },
    ChoiceChanged { id: String, index: usize, value: String },
    TextSubmitted { id: String, value: String },
    ServerSelected(ServerEntry),
    Confirmed(String),
    Cancelled(String),
}

/// Retained multi-page MP menu with on-screen placement and modal confirm dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Menu {
    pub open: bool,
    pub placement: MenuPlacement,
    pub pages: Vec<MenuPage>,
    pub page_stack: Vec<String>,
    pub confirm_dialog: Option<ConfirmDialog>,
}

impl Default for Menu {
    fn default() -> Self {
        Self::mp_default(false)
    }
}

impl Menu {
    /// Builds a custom menu from pages; the first page is the root page.
    pub fn new(pages: Vec<MenuPage>) -> Self {
        let root = pages
            .first()
            .map(|p| p.id.clone())
            .unwrap_or_else(|| "root".into());
        Self {
            open: false,
            placement: MenuPlacement::default(),
            pages,
            page_stack: vec![root],
            confirm_dialog: None,
        }
    }

    pub fn with_placement(mut self, placement: MenuPlacement) -> Self {
        self.placement = placement;
        self
    }

    /// Builds the canonical plain GotTwoApples MP menu:
    /// `Server Browser`, `Host`, `Join by Link or Address`, `Settings`, `Leave`.
    pub fn mp_default(connected: bool) -> Self {
        let root = MenuPage::new(
            "root",
            "Multiplayer",
            vec![
                MenuItem::submenu("server_browser", "Server Browser", "browser"),
                MenuItem::submenu("host", "Host", "host"),
                MenuItem::submenu("join", "Join by Link or Address", "join"),
                MenuItem::submenu("settings", "Settings", "settings"),
                MenuItem::action("leave", "Leave").with_enabled(connected),
            ],
        );

        let browser = MenuPage::new(
            "browser",
            "Server Browser",
            vec![
                MenuItem::action("browser_refresh", "Refresh"),
                MenuItem::label("browser_empty", "No servers loaded", ""),
            ],
        )
        .with_max_visible_rows(8)
        .with_wide(true);

        let host = MenuPage::new(
            "host",
            "Host",
            vec![
                MenuItem::toggle("host_public", "List in Server Browser", false),
                MenuItem::action("host_start", "Start Hosting"),
                MenuItem::action("host_copy_link", "Copy Invite Link").with_enabled(false),
            ],
        );

        let join = MenuPage::new(
            "join",
            "Join by Link or Address",
            vec![
                MenuItem::text_input(
                    "join_address",
                    "Address",
                    TextInputField::new("Paste link or IP:port (Ctrl+V)", 128),
                ),
                MenuItem::action("join_connect", "Connect"),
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
                    TextInputField::new("Enter name", 24).with_value("Player"),
                ),
                MenuItem::toggle("settings_show_hud", "Show HUD", true),
                MenuItem::choice(
                    "settings_toggle_key",
                    "Menu Key",
                    vec!["F11".into(), "F3".into()],
                    0,
                ),
                MenuItem::toggle("settings_join_toasts", "Join Toasts", true),
            ],
        );

        Self::new(vec![root, browser, host, join, settings])
    }

    #[inline]
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn open_menu(&mut self) {
        self.open = true;
    }

    pub fn close_menu(&mut self) {
        self.open = false;
        self.confirm_dialog = None;
        self.cancel_active_text_edit();
    }

    pub fn toggle_open(&mut self) -> bool {
        if self.open {
            self.close_menu();
        } else {
            self.open_menu();
        }
        self.open
    }

    pub fn current_page_id(&self) -> &str {
        self.page_stack
            .last()
            .map(String::as_str)
            .or_else(|| self.pages.first().map(|p| p.id.as_str()))
            .unwrap_or("root")
    }

    pub fn current_page(&self) -> Option<&MenuPage> {
        let id = self.current_page_id();
        self.pages.iter().find(|p| p.id == id)
    }

    pub fn current_page_mut(&mut self) -> Option<&mut MenuPage> {
        let id = self.current_page_id().to_string();
        self.pages.iter_mut().find(|p| p.id == id)
    }

    pub fn page(&self, id: &str) -> Option<&MenuPage> {
        self.pages.iter().find(|p| p.id == id)
    }

    pub fn page_mut(&mut self, id: &str) -> Option<&mut MenuPage> {
        self.pages.iter_mut().find(|p| p.id == id)
    }

    /// Pushes `page_id` onto the navigation stack if it exists.
    pub fn push_page(&mut self, page_id: &str) -> bool {
        if self.pages.iter().any(|p| p.id == page_id) {
            self.cancel_active_text_edit();
            self.page_stack.push(page_id.to_string());
            if let Some(p) = self.current_page_mut() {
                p.sync_scroll();
            }
            true
        } else {
            false
        }
    }

    /// Pops one page from the navigation stack; returns `false` if already at root.
    pub fn pop_page(&mut self) -> bool {
        self.cancel_active_text_edit();
        if self.page_stack.len() > 1 {
            self.page_stack.pop();
            true
        } else {
            false
        }
    }

    /// Opens a modal confirmation dialog on top of the menu.
    pub fn show_confirm(&mut self, dialog: ConfirmDialog) {
        self.cancel_active_text_edit();
        self.open = true;
        self.confirm_dialog = Some(dialog);
    }

    /// Replaces the Server Browser page rows while preserving the top `Refresh` action.
    pub fn set_servers(&mut self, servers: Vec<ServerEntry>) {
        if let Some(page) = self.page_mut("browser") {
            let mut items = Vec::with_capacity(servers.len() + 2);
            items.push(MenuItem::action("browser_refresh", "Refresh"));
            if servers.is_empty() {
                items.push(MenuItem::label("browser_empty", "No servers found", ""));
            } else {
                for (i, s) in servers.into_iter().enumerate() {
                    items.push(MenuItem::server_row(format!("server_{i}"), s));
                }
            }
            page.items = items;
            if !page
                .items
                .get(page.selected)
                .is_some_and(MenuItem::is_selectable)
            {
                page.select_first_selectable();
            } else {
                page.sync_scroll();
            }
        }
    }

    /// Updates whether the `Leave` item on the root page is enabled.
    pub fn set_connected(&mut self, connected: bool) {
        if let Some(root) = self.page_mut("root") {
            if let Some(leave) = root.items.iter_mut().find(|i| i.id == "leave") {
                leave.enabled = connected;
            }
            if !root
                .items
                .get(root.selected)
                .is_some_and(MenuItem::is_selectable)
            {
                root.select_first_selectable();
            }
        }
    }

    /// True when a [`TextInputField`] on the active page is currently capturing keystrokes.
    pub fn is_editing_text(&self) -> bool {
        if !self.open || self.confirm_dialog.is_some() {
            return false;
        }
        self.current_page()
            .and_then(MenuPage::selected_item)
            .is_some_and(|item| matches!(&item.kind, MenuItemKind::TextInput(f) if f.editing))
    }

    fn cancel_active_text_edit(&mut self) {
        for page in &mut self.pages {
            for item in &mut page.items {
                if let MenuItemKind::TextInput(field) = &mut item.kind
                    && field.editing
                {
                    field.cancel_edit();
                }
            }
        }
    }
}

/// Smallest and largest user UI scale, in percent of the resolution-based size.
pub const UI_SCALE_MIN_PCT: u16 = 50;
pub const UI_SCALE_MAX_PCT: u16 = 200;

/// Top-level retained UI state (HUD + Menu + change generation counter).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiState {
    pub hud: Hud,
    pub hud_visible: bool,
    pub menu: Menu,
    /// User UI scale in percent (100 = the size picked for the screen resolution).
    ui_scale_pct: u16,
    generation: u64,
}

impl Default for UiState {
    fn default() -> Self {
        Self::new()
    }
}

impl UiState {
    pub fn new() -> Self {
        Self {
            hud: Hud::default(),
            hud_visible: true,
            menu: Menu::mp_default(false),
            ui_scale_pct: 100,
            generation: 1,
        }
    }

    /// User UI scale multiplier on top of the resolution scale (`1.0` = default size).
    #[inline]
    pub fn ui_scale(&self) -> f32 {
        f32::from(self.ui_scale_pct) / 100.0
    }

    #[inline]
    pub fn ui_scale_pct(&self) -> u16 {
        self.ui_scale_pct
    }

    /// Sets the user UI scale (clamped to 50..=200 %), bumping generation on change.
    pub fn set_ui_scale_pct(&mut self, pct: u16) -> bool {
        let pct = pct.clamp(UI_SCALE_MIN_PCT, UI_SCALE_MAX_PCT);
        if self.ui_scale_pct != pct {
            self.ui_scale_pct = pct;
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Monotonic generation bumped whenever visible UI content changes.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    pub fn mark_dirty(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
    }

    /// True if anything at all (HUD text or open menu) should be drawn this frame.
    #[inline]
    pub fn is_visible(&self) -> bool {
        (self.hud_visible && !self.hud.is_empty()) || self.menu.is_open()
    }

    /// True when full keyboard capture is needed (active text-input field).
    #[inline]
    pub fn is_typing_text(&self) -> bool {
        self.menu.is_editing_text()
    }

    /// Replaces HUD strings and bumps generation only if the text actually changed.
    pub fn set_hud(&mut self, hud: Hud) -> bool {
        if self.hud != hud {
            self.hud = hud;
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Shows or hides the corner HUD, bumping generation only on change.
    pub fn set_hud_visible(&mut self, visible: bool) -> bool {
        if self.hud_visible != visible {
            self.hud_visible = visible;
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Clears HUD text (e.g. on disconnect).
    pub fn clear_hud(&mut self) -> bool {
        self.set_hud(Hud::default())
    }

    /// Updates menu on-screen placement, bumping generation on change.
    pub fn set_menu_placement(&mut self, placement: MenuPlacement) -> bool {
        if self.menu.placement != placement {
            self.menu.placement = placement;
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Mutates the menu and bumps generation if anything changed.
    pub fn with_menu_mut<R>(&mut self, f: impl FnOnce(&mut Menu) -> R) -> R {
        let before = self.menu.clone();
        let out = f(&mut self.menu);
        if self.menu != before {
            self.mark_dirty();
        }
        out
    }
}
