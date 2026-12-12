// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure input handling and key-repeat timing (`PressTimer`, matching GotTwoApples's
//! 630 ms initial hold delay and 55 ms repeat cadence).

use crate::model::{Menu, MenuItemKind, UiAction, UiState};

/// Held digital button/key snapshot fed into [`PressTimer::step`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputState {
    pub open: bool,
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub select: bool,
    pub back: bool,
}

/// Discrete UI input event consumed by [`handle_menu_input`] / [`handle_ui_input`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    ToggleOpen,
    Up,
    Down,
    Left,
    Right,
    Select,
    Back,
    Char(char),
    Backspace,
    Delete,
    Home,
    End,
    Paste(String),
    /// Tab key while typing (chat command completion).
    Tab,
}

/// Pure key-repeat timer matching `src/lib.rs` `PressTimer`:
/// - `630 ms` initial hold delay before rapid scroll repeats every `55 ms`.
/// - Takes an explicit monotonic millisecond timestamp (`now_ms`) so it is 100% pure
///   and deterministically unit-testable without real wall-clock sleeping.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PressTimer {
    prev: InputState,
    /// `0` = none, `1` = up, `2` = down, `3` = left, `4` = right.
    held_dir: u8,
    hold_started_ms: Option<u64>,
    last_repeat_ms: Option<u64>,
}

impl PressTimer {
    pub const INITIAL_DELAY_MS: u64 = 630;
    pub const REPEAT_INTERVAL_MS: u64 = 55;

    pub fn new() -> Self {
        Self::default()
    }

    /// Converts a held [`InputState`] snapshot at `now_ms` into zero or more discrete [`InputEvent`]s.
    ///
    /// When `menu_open` is `false`, only `ToggleOpen` (edge of `input.open`) is emitted, and
    /// directional repeat state is cleared — identical to `src/lib.rs` `PressTimer::step`.
    pub fn step(&mut self, input: InputState, menu_open: bool, now_ms: u64) -> Vec<InputEvent> {
        let mut events = Vec::new();

        if input.open && !self.prev.open {
            events.push(InputEvent::ToggleOpen);
        }

        if !menu_open {
            self.prev = input;
            self.held_dir = 0;
            self.hold_started_ms = None;
            self.last_repeat_ms = None;
            return events;
        }

        // Directional edge taps.
        if input.up && !self.prev.up {
            events.push(InputEvent::Up);
            self.held_dir = 1;
            self.hold_started_ms = Some(now_ms);
            self.last_repeat_ms = Some(now_ms);
        } else if input.down && !self.prev.down {
            events.push(InputEvent::Down);
            self.held_dir = 2;
            self.hold_started_ms = Some(now_ms);
            self.last_repeat_ms = Some(now_ms);
        } else if input.left && !self.prev.left {
            events.push(InputEvent::Left);
            self.held_dir = 3;
            self.hold_started_ms = Some(now_ms);
            self.last_repeat_ms = Some(now_ms);
        } else if input.right && !self.prev.right {
            events.push(InputEvent::Right);
            self.held_dir = 4;
            self.hold_started_ms = Some(now_ms);
            self.last_repeat_ms = Some(now_ms);
        }

        // Hold repeat after 630 ms, then every 55 ms.
        let still_held = match self.held_dir {
            1 => input.up,
            2 => input.down,
            3 => input.left,
            4 => input.right,
            _ => false,
        };
        if !still_held {
            self.held_dir = 0;
            self.hold_started_ms = None;
            self.last_repeat_ms = None;
        } else if let (Some(started), Some(last)) = (self.hold_started_ms, self.last_repeat_ms)
            && now_ms.saturating_sub(started) >= Self::INITIAL_DELAY_MS
            && now_ms.saturating_sub(last) >= Self::REPEAT_INTERVAL_MS
        {
            self.last_repeat_ms = Some(now_ms);
            match self.held_dir {
                1 => events.push(InputEvent::Up),
                2 => events.push(InputEvent::Down),
                3 => events.push(InputEvent::Left),
                4 => events.push(InputEvent::Right),
                _ => {}
            }
        }

        if input.select && !self.prev.select {
            events.push(InputEvent::Select);
        }
        if input.back && !self.prev.back {
            events.push(InputEvent::Back);
        }

        self.prev = input;
        events
    }

    /// Convenience: steps `PressTimer` and applies every resulting event to `ui`.
    pub fn step_ui(&mut self, input: InputState, now_ms: u64, ui: &mut UiState) -> Vec<UiAction> {
        let events = self.step(input, ui.menu.is_open(), now_ms);
        let mut actions = Vec::new();
        for ev in events {
            if let Some(act) = handle_ui_input(ui, ev) {
                actions.push(act);
            }
        }
        actions
    }
}

/// Pure function applying one [`InputEvent`] to [`UiState`], bumping generation if state mutated.
pub fn handle_ui_input(ui: &mut UiState, event: InputEvent) -> Option<UiAction> {
    let before = ui.menu.clone();
    let action = handle_menu_input(&mut ui.menu, event);
    if ui.menu != before {
        ui.mark_dirty();
    }
    action
}

/// Pure function applying one [`InputEvent`] to [`Menu`].
pub fn handle_menu_input(menu: &mut Menu, event: InputEvent) -> Option<UiAction> {
    if matches!(event, InputEvent::ToggleOpen) {
        let now_open = menu.toggle_open();
        return Some(if now_open {
            UiAction::Opened
        } else {
            UiAction::Closed
        });
    }

    if !menu.open {
        return None;
    }

    // 1. Modal confirm dialog intercepts all input while present.
    if let Some(dlg) = menu.confirm_dialog.as_mut() {
        return match event {
            InputEvent::Left | InputEvent::Right | InputEvent::Up | InputEvent::Down => {
                dlg.selected_confirm = !dlg.selected_confirm;
                None
            }
            InputEvent::Select => {
                let dlg = menu.confirm_dialog.take().unwrap();
                if dlg.selected_confirm {
                    Some(UiAction::Confirmed(dlg.id))
                } else {
                    Some(UiAction::Cancelled(dlg.id))
                }
            }
            InputEvent::Back => {
                let dlg = menu.confirm_dialog.take().unwrap();
                Some(UiAction::Cancelled(dlg.id))
            }
            _ => None,
        };
    }

    // 2. Active text-input editing mode intercepts typing, cursor movement, paste, select, back.
    if menu.is_editing_text() {
        let page = menu.current_page_mut()?;
        let item = page.selected_item_mut()?;
        let item_id = item.id.clone();
        if let MenuItemKind::TextInput(field) = &mut item.kind {
            return match event {
                InputEvent::Char(ch) => {
                    field.insert_char(ch);
                    None
                }
                InputEvent::Paste(text) => {
                    field.paste(&text);
                    None
                }
                InputEvent::Backspace => {
                    field.backspace();
                    None
                }
                InputEvent::Delete => {
                    field.delete();
                    None
                }
                InputEvent::Left => {
                    field.move_left();
                    None
                }
                InputEvent::Right => {
                    field.move_right();
                    None
                }
                InputEvent::Home => {
                    field.move_home();
                    None
                }
                InputEvent::End => {
                    field.move_end();
                    None
                }
                InputEvent::Select => {
                    let val = field.commit_edit();
                    Some(UiAction::TextSubmitted {
                        id: item_id,
                        value: val,
                    })
                }
                InputEvent::Back => {
                    field.cancel_edit();
                    None
                }
                _ => None,
            };
        }
    }

    // 3. Standard page navigation.
    match event {
        InputEvent::Up => {
            if let Some(page) = menu.current_page_mut() {
                page.move_selection(-1);
            }
            None
        }
        InputEvent::Down => {
            if let Some(page) = menu.current_page_mut() {
                page.move_selection(1);
            }
            None
        }
        InputEvent::Left => adjust_selected_item(menu, -1),
        InputEvent::Right => adjust_selected_item(menu, 1),
        InputEvent::Paste(text) => {
            // Convenience: pasting while a TextInput row is highlighted directly pastes into it.
            let page = menu.current_page_mut()?;
            let item = page.selected_item_mut()?;
            if let MenuItemKind::TextInput(field) = &mut item.kind {
                field.paste(&text);
            }
            None
        }
        InputEvent::Select => activate_selected_item(menu),
        InputEvent::Back => {
            if menu.pop_page() {
                Some(UiAction::PageChanged(menu.current_page_id().to_string()))
            } else {
                menu.close_menu();
                Some(UiAction::Closed)
            }
        }
        _ => None,
    }
}

fn adjust_selected_item(menu: &mut Menu, delta: isize) -> Option<UiAction> {
    let page = menu.current_page_mut()?;
    let item = page.selected_item_mut()?;
    if !item.enabled {
        return None;
    }
    let id = item.id.clone();
    match &mut item.kind {
        MenuItemKind::Toggle { value, .. } => {
            *value = !*value;
            Some(UiAction::ToggleChanged { id, value: *value })
        }
        MenuItemKind::Choice { options, selected } if !options.is_empty() => {
            let len = options.len();
            *selected = if delta < 0 {
                if *selected == 0 { len - 1 } else { *selected - 1 }
            } else {
                (*selected + 1) % len
            };
            Some(UiAction::ChoiceChanged {
                id,
                index: *selected,
                value: options[*selected].clone(),
            })
        }
        _ => None,
    }
}

fn activate_selected_item(menu: &mut Menu) -> Option<UiAction> {
    let target_submenu: Option<String> = {
        let page = menu.current_page()?;
        let item = page.selected_item()?;
        if !item.enabled {
            return None;
        }
        match &item.kind {
            MenuItemKind::Submenu { target_page } => Some(target_page.clone()),
            _ => None,
        }
    };

    if let Some(target) = target_submenu {
        if menu.push_page(&target) {
            return Some(UiAction::PageChanged(target));
        }
        return None;
    }

    let page = menu.current_page_mut()?;
    let item = page.selected_item_mut()?;
    if !item.enabled {
        return None;
    }
    let id = item.id.clone();
    match &mut item.kind {
        MenuItemKind::Action => Some(UiAction::Triggered(id)),
        MenuItemKind::Toggle { value, .. } => {
            *value = !*value;
            Some(UiAction::ToggleChanged { id, value: *value })
        }
        MenuItemKind::Choice { options, selected } if !options.is_empty() => {
            *selected = (*selected + 1) % options.len();
            Some(UiAction::ChoiceChanged {
                id,
                index: *selected,
                value: options[*selected].clone(),
            })
        }
        MenuItemKind::Choice { .. } => None,
        MenuItemKind::TextInput(field) => {
            field.begin_edit();
            None
        }
        MenuItemKind::ServerRow(entry) => Some(UiAction::ServerSelected(entry.clone())),
        MenuItemKind::Label { .. } | MenuItemKind::Submenu { .. } => None,
    }
}
