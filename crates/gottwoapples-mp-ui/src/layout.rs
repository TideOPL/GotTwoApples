// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust resolution-scaled layout pass turning [`UiState`] + [`FontAtlas`]
//! into GPU-ready [`QuadInstance`]s (no D3D or OS dependencies).

use crate::font::FontAtlas;
use crate::model::{ConfirmDialog, Menu, MenuItemKind, MenuPage, TextInputField, UiState};
use crate::quad::{MAX_QUADS, QuadInstance, Rgba};

/// Plain axis-aligned screen rectangle in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    #[inline]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    #[inline]
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
}

/// Output of [`build_layout`]: GPU quad list plus logical bounding boxes for inspection/tests.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutOutput {
    pub quads: Vec<QuadInstance>,
    pub scale: f32,
    pub hud_top_left: Option<Rect>,
    pub hud_bottom_right: Option<Rect>,
    pub menu_panel: Option<Rect>,
    pub confirm_panel: Option<Rect>,
}

// Plain, flat color palette (S2 §3.2 — no pills, gradients, glow, or rounded corners).
const COLOR_HUD_TOP_LEFT: Rgba = Rgba::new(235, 240, 245, 220);
const COLOR_HUD_BOTTOM_RIGHT: Rgba = Rgba::new(210, 215, 222, 165);
const COLOR_PANEL_BG: Rgba = Rgba::new(12, 14, 18, 200);
const COLOR_CONFIRM_BG: Rgba = Rgba::new(12, 14, 18, 238);
const COLOR_SEPARATOR: Rgba = Rgba::new(255, 255, 255, 48);
const COLOR_CONFIRM_BORDER: Rgba = Rgba::new(255, 255, 255, 72);
const COLOR_ROW_SELECTED: Rgba = Rgba::new(255, 255, 255, 36);
const COLOR_BTN_BG: Rgba = Rgba::new(255, 255, 255, 16);
const COLOR_BTN_SELECTED: Rgba = Rgba::new(255, 255, 255, 56);
const COLOR_INPUT_BG: Rgba = Rgba::new(0, 0, 0, 145);
const COLOR_INPUT_ACTIVE_BG: Rgba = Rgba::new(26, 32, 44, 215);
const COLOR_CURSOR: Rgba = Rgba::new(240, 244, 250, 240);
const COLOR_TEXT_PRIMARY: Rgba = Rgba::new(240, 244, 248, 240);
const COLOR_TEXT_SECONDARY: Rgba = Rgba::new(205, 212, 222, 220);
const COLOR_CHAT: Rgba = Rgba::new(245, 245, 245, 240);
const COLOR_TEXT_MUTED: Rgba = Rgba::new(155, 162, 172, 165);

/// Computes the resolution scale factor relative to 1080p (`1.0` at 1080p, `1.333` at 1440p, `2.0` at 4K).
#[inline]
pub fn resolution_scale(viewport_h: u32) -> f32 {
    if viewport_h == 0 {
        return 1.0;
    }
    (viewport_h as f32 / 1080.0).clamp(0.5, 4.0)
}

/// Converts the current [`UiState`] into screen-space [`QuadInstance`]s for `(viewport_w, viewport_h)`.
///
/// Returns zero quads when nothing is visible (or viewport is zero-sized).
pub fn build_layout(
    state: &UiState,
    atlas: &FontAtlas,
    viewport_w: u32,
    viewport_h: u32,
) -> LayoutOutput {
    let mut out = LayoutOutput {
        quads: Vec::new(),
        scale: resolution_scale(viewport_h),
        hud_top_left: None,
        hud_bottom_right: None,
        menu_panel: None,
        confirm_panel: None,
    };

    if viewport_w == 0 || viewport_h == 0 || !state.is_visible() {
        return out;
    }

    let vw = viewport_w as f32;
    let vh = viewport_h as f32;
    let scale = out.scale;
    let mut builder = QuadBuilder::new(atlas);

    // 1. Plain corner HUD (no background rects, no pills).
    if state.hud_visible {
        if !state.hud.top_left.is_empty() {
            let font_px = (14.0 * scale).round();
            let x = (14.0 * scale).round();
            let y = (12.0 * scale).round();
            let ext = atlas.measure_text(font_px, &state.hud.top_left);
            builder.push_text(x, y, font_px, &state.hud.top_left, COLOR_HUD_TOP_LEFT, true);
            out.hud_top_left = Some(Rect::new(x, y, ext.width, ext.height));
        }
        if !state.hud.bottom_right.is_empty() {
            let font_px = (12.0 * scale).round();
            let margin_x = (14.0 * scale).round();
            let margin_y = (8.0 * scale).round();
            let ext = atlas.measure_text(font_px, &state.hud.bottom_right);
            let x = (vw - ext.width - margin_x).floor().max(0.0);
            let y = (vh - ext.height - margin_y).floor().max(0.0);
            builder.push_text(
                x,
                y,
                font_px,
                &state.hud.bottom_right,
                COLOR_HUD_BOTTOM_RIGHT,
                true,
            );
            out.hud_bottom_right = Some(Rect::new(x, y, ext.width, ext.height));
        }
    }

    // 2. Plain flat MP menu.
    if state.menu.open {
        if let Some(page) = state.menu.current_page() {
            out.menu_panel = Some(layout_menu_page(&mut builder, &state.menu, page, vw, vh, scale));
        }
        if let Some(dlg) = &state.menu.confirm_dialog {
            out.confirm_panel = Some(layout_confirm_dialog(&mut builder, dlg, vw, vh, scale));
        }
    }

    // 3. Chat lines: left side, a third of the way down (clear of the radar); beside the menu
    //    panel while it is open.
    if state.hud_visible && !state.hud.chat.is_empty() {
        let font_px = (14.0 * scale).round();
        let line_h = (19.0 * scale).round();
        let gap = (14.0 * scale).round();
        let (x, mut y) = match out.menu_panel {
            Some(p) => (p.x + p.w + gap, p.y),
            None => (gap, (vh * 0.30).round()),
        };
        for line in &state.hud.chat {
            builder.push_text(x, y, font_px, line, COLOR_CHAT, true);
            y += line_h;
        }
    }

    out.quads = builder.finish();
    out
}

fn layout_menu_page(
    b: &mut QuadBuilder<'_>,
    menu: &Menu,
    page: &MenuPage,
    vw: f32,
    vh: f32,
    scale: f32,
) -> Rect {
    let margin_x = (14.0 * scale).round();
    let panel_x = margin_x;
    let panel_y = (42.0 * scale).round();
    let base_w = if page.wide { 440.0 } else { 320.0 };
    let panel_w = (base_w * scale)
        .round()
        .min((vw - margin_x * 2.0).max(160.0));

    let pad_x = (12.0 * scale).round();
    let sep_h = (1.0 * scale).round().max(1.0);
    let header_h = (32.0 * scale).round();
    let row_h = (26.0 * scale).round();
    let input_row_h = (50.0 * scale).round();
    let footer_h = (22.0 * scale).round();
    let title_px = (17.0 * scale).round();
    let item_px = (14.0 * scale).round();
    let hint_px = (12.0 * scale).round();

    let visible = page.visible_range();
    let mut rows_total_h = 0.0f32;
    for idx in visible.clone() {
        rows_total_h += match page.items[idx].kind {
            MenuItemKind::TextInput(_) => input_row_h,
            _ => row_h,
        };
    }
    let panel_h = (header_h + sep_h + rows_total_h + sep_h + footer_h).min((vh - panel_y - 12.0).max(80.0));
    let panel = Rect::new(panel_x, panel_y, panel_w, panel_h);

    // Flat translucent dark background rectangle.
    b.push_rect(panel.x, panel.y, panel.w, panel.h, COLOR_PANEL_BG);

    // Header title + optional scroll counter (e.g. "3/12") on the right.
    let title_ext = b.atlas.measure_text(title_px, &page.title);
    let title_y = panel.y + ((header_h - title_ext.height) * 0.5).floor();
    b.push_text(
        panel.x + pad_x,
        title_y,
        title_px,
        &page.title,
        COLOR_TEXT_PRIMARY,
        true,
    );

    if !page.items.is_empty() {
        let counter = format!("{}/{}", page.selected + 1, page.items.len());
        let cnt_ext = b.atlas.measure_text(hint_px, &counter);
        let cnt_x = (panel.right() - pad_x - cnt_ext.width).floor();
        let cnt_y = panel.y + ((header_h - cnt_ext.height) * 0.5).floor();
        b.push_text(cnt_x, cnt_y, hint_px, &counter, COLOR_TEXT_MUTED, true);
    }

    // 1 px flat header separator.
    let mut cursor_y = panel.y + header_h;
    b.push_rect(panel.x, cursor_y, panel.w, sep_h, COLOR_SEPARATOR);
    cursor_y += sep_h;

    // Visible rows.
    let inner_w = (panel.w - pad_x * 2.0).max(40.0);
    for idx in visible {
        let item = &page.items[idx];
        let is_selected = idx == page.selected && item.is_selectable();
        match &item.kind {
            MenuItemKind::TextInput(field) => {
                if is_selected {
                    b.push_rect(panel.x, cursor_y, panel.w, input_row_h, COLOR_ROW_SELECTED);
                }
                layout_text_input_row(
                    b,
                    panel.x + pad_x,
                    cursor_y,
                    inner_w,
                    input_row_h,
                    &item.label,
                    field,
                    item_px,
                    hint_px,
                    scale,
                );
                cursor_y += input_row_h;
            }
            _ => {
                if is_selected {
                    b.push_rect(panel.x, cursor_y, panel.w, row_h, COLOR_ROW_SELECTED);
                }
                let text_col = if !item.enabled {
                    COLOR_TEXT_MUTED
                } else if is_selected {
                    COLOR_TEXT_PRIMARY
                } else {
                    COLOR_TEXT_SECONDARY
                };

                let gap = 10.0 * scale;
                let min_label_w = b.atlas.measure_text(item_px, &item.label).width.min(inner_w * 0.45);
                let right_max_w = (inner_w - min_label_w - gap).max(32.0);
                let right_text = item
                    .right_text()
                    .map(|t| b.atlas.truncate_to_width(item_px, &t, right_max_w));
                let right_w = right_text
                    .as_deref()
                    .map(|t| b.atlas.measure_text(item_px, t).width + gap)
                    .unwrap_or(0.0);
                let label_max_w = (inner_w - right_w).max(32.0);
                let label = b.atlas.truncate_to_width(item_px, &item.label, label_max_w);
                let label_ext = b.atlas.measure_text(item_px, &label);
                let ty = cursor_y + ((row_h - label_ext.height) * 0.5).floor();
                b.push_text(panel.x + pad_x, ty, item_px, &label, text_col, true);

                if let Some(rt) = right_text {
                    let rt_ext = b.atlas.measure_text(item_px, &rt);
                    let rx = (panel.right() - pad_x - rt_ext.width).floor().max(panel.x + pad_x);
                    let r_col = if is_selected {
                        COLOR_TEXT_PRIMARY
                    } else {
                        COLOR_TEXT_MUTED
                    };
                    b.push_text(rx, ty, item_px, &rt, r_col, true);
                }
                cursor_y += row_h;
            }
        }
    }

    // Footer separator + plain hint line.
    b.push_rect(panel.x, cursor_y, panel.w, sep_h, COLOR_SEPARATOR);
    cursor_y += sep_h;
    let hint = if menu.is_editing_text() {
        "Enter: Done  Esc: Cancel  Ctrl+V: Paste"
    } else if menu.page_stack.len() > 1 {
        "Enter: Select  Esc: Back"
    } else {
        "Enter: Select  Esc: Close"
    };
    let hint_text = b.atlas.truncate_to_width(hint_px, hint, inner_w);
    let hint_ext = b.atlas.measure_text(hint_px, &hint_text);
    let hy = cursor_y + ((footer_h - hint_ext.height) * 0.5).floor();
    b.push_text(panel.x + pad_x, hy, hint_px, &hint_text, COLOR_TEXT_MUTED, true);

    panel
}

#[allow(clippy::too_many_arguments)]
fn layout_text_input_row(
    b: &mut QuadBuilder<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: &str,
    field: &TextInputField,
    item_px: f32,
    hint_px: f32,
    scale: f32,
) {
    let top_pad = (4.0 * scale).round();
    b.push_text(x, y + top_pad, hint_px, label, COLOR_TEXT_SECONDARY, true);

    let box_y = y + (20.0 * scale).round();
    let box_h = (h - (24.0 * scale).round()).max((20.0 * scale).round());
    let box_bg = if field.editing {
        COLOR_INPUT_ACTIVE_BG
    } else {
        COLOR_INPUT_BG
    };
    b.push_rect(x, box_y, w, box_h, box_bg);

    // 1 px bottom accent line when editing.
    let border_h = (1.0 * scale).round().max(1.0);
    if field.editing {
        b.push_rect(x, box_y + box_h - border_h, w, border_h, COLOR_CURSOR);
    }

    let text_pad = (6.0 * scale).round();
    let inner_w = (w - text_pad * 2.0).max(16.0);
    let (display, color, show_cursor) = if field.value.is_empty() && !field.editing {
        (
            b.atlas.truncate_to_width(item_px, &field.placeholder, inner_w),
            COLOR_TEXT_MUTED,
            false,
        )
    } else {
        (
            visible_tail_for_input(b.atlas, item_px, &field.value, inner_w),
            COLOR_TEXT_PRIMARY,
            field.editing,
        )
    };

    let ext = b.atlas.measure_text(item_px, &display);
    let ty = box_y + ((box_h - ext.height) * 0.5).floor();
    b.push_text(x + text_pad, ty, item_px, &display, color, true);

    if show_cursor {
        // Compute cursor offset within displayed text.
        let prefix: String = field.value.chars().take(field.cursor).collect();
        let prefix_w = b.atlas.measure_text(item_px, &prefix).width.min(inner_w);
        let cur_x = (x + text_pad + prefix_w).round();
        let cur_w = (1.0 * scale).round().max(1.0);
        let cur_y = box_y + (4.0 * scale).round();
        let cur_h = (box_h - (8.0 * scale).round()).max(8.0);
        b.push_rect(cur_x, cur_y, cur_w, cur_h, COLOR_CURSOR);
    }
}

fn visible_tail_for_input(atlas: &FontAtlas, px: f32, value: &str, max_w: f32) -> String {
    if atlas.measure_text(px, value).width <= max_w {
        return value.to_string();
    }
    // Keep the trailing end visible while typing long links/addresses.
    let chars: Vec<char> = value.chars().collect();
    let mut start = chars.len();
    let mut acc = String::new();
    while start > 0 {
        let cand: String = chars[start - 1..].iter().collect();
        if atlas.measure_text(px, &cand).width > max_w {
            break;
        }
        acc = cand;
        start -= 1;
    }
    acc
}

fn layout_confirm_dialog(
    b: &mut QuadBuilder<'_>,
    dlg: &ConfirmDialog,
    vw: f32,
    vh: f32,
    scale: f32,
) -> Rect {
    let dlg_w = (420.0 * scale).round().min((vw - 32.0).max(200.0));
    let pad_x = (16.0 * scale).round();
    let pad_y = (12.0 * scale).round();
    let sep_h = (1.0 * scale).round().max(1.0);
    let title_px = (17.0 * scale).round();
    let body_px = (14.0 * scale).round();
    let btn_h = (28.0 * scale).round();
    let header_h = (32.0 * scale).round();

    let inner_w = (dlg_w - pad_x * 2.0).max(80.0);
    let lines = b.atlas.wrap_text(body_px, &dlg.message, inner_w);
    let line_h = b.atlas.measure_text(body_px, "Ag").line_height.ceil();
    let body_h = (lines.len().max(1) as f32 * line_h) + pad_y * 2.0;
    let footer_h = btn_h + pad_y * 2.0;
    let dlg_h = header_h + sep_h + body_h + sep_h + footer_h;

    let dlg_x = ((vw - dlg_w) * 0.5).round().max(0.0);
    let dlg_y = ((vh - dlg_h) * 0.5).round().max(0.0);
    let rect = Rect::new(dlg_x, dlg_y, dlg_w, dlg_h);

    // Flat dark panel + 1 px crisp border (4 flat rects, zero full-screen overdraw).
    b.push_rect(rect.x, rect.y, rect.w, rect.h, COLOR_CONFIRM_BG);
    b.push_rect(rect.x, rect.y, rect.w, sep_h, COLOR_CONFIRM_BORDER);
    b.push_rect(rect.x, rect.bottom() - sep_h, rect.w, sep_h, COLOR_CONFIRM_BORDER);
    b.push_rect(rect.x, rect.y, sep_h, rect.h, COLOR_CONFIRM_BORDER);
    b.push_rect(rect.right() - sep_h, rect.y, sep_h, rect.h, COLOR_CONFIRM_BORDER);

    // Title.
    let title_ext = b.atlas.measure_text(title_px, &dlg.title);
    let ty = rect.y + ((header_h - title_ext.height) * 0.5).floor();
    b.push_text(rect.x + pad_x, ty, title_px, &dlg.title, COLOR_TEXT_PRIMARY, true);

    let mut cy = rect.y + header_h;
    b.push_rect(rect.x, cy, rect.w, sep_h, COLOR_SEPARATOR);
    cy += sep_h + pad_y;

    // Wrapped message lines.
    for line in &lines {
        b.push_text(rect.x + pad_x, cy, body_px, line, COLOR_TEXT_SECONDARY, true);
        cy += line_h;
    }

    let btn_sep_y = rect.bottom() - footer_h - sep_h;
    b.push_rect(rect.x, btn_sep_y, rect.w, sep_h, COLOR_SEPARATOR);

    // Two flat buttons: Cancel (left) and Confirm (right).
    let gap = (12.0 * scale).round();
    let btn_w = ((inner_w - gap) * 0.5).floor();
    let btn_y = btn_sep_y + sep_h + pad_y;
    let cancel_x = rect.x + pad_x;
    let confirm_x = cancel_x + btn_w + gap;

    let cancel_bg = if !dlg.selected_confirm {
        COLOR_BTN_SELECTED
    } else {
        COLOR_BTN_BG
    };
    let confirm_bg = if dlg.selected_confirm {
        COLOR_BTN_SELECTED
    } else {
        COLOR_BTN_BG
    };

    b.push_rect(cancel_x, btn_y, btn_w, btn_h, cancel_bg);
    b.push_rect(confirm_x, btn_y, btn_w, btn_h, confirm_bg);

    let cancel_ext = b.atlas.measure_text(body_px, &dlg.cancel_label);
    b.push_text(
        cancel_x + ((btn_w - cancel_ext.width) * 0.5).floor(),
        btn_y + ((btn_h - cancel_ext.height) * 0.5).floor(),
        body_px,
        &dlg.cancel_label,
        if !dlg.selected_confirm {
            COLOR_TEXT_PRIMARY
        } else {
            COLOR_TEXT_SECONDARY
        },
        true,
    );

    let confirm_ext = b.atlas.measure_text(body_px, &dlg.confirm_label);
    b.push_text(
        confirm_x + ((btn_w - confirm_ext.width) * 0.5).floor(),
        btn_y + ((btn_h - confirm_ext.height) * 0.5).floor(),
        body_px,
        &dlg.confirm_label,
        if dlg.selected_confirm {
            COLOR_TEXT_PRIMARY
        } else {
            COLOR_TEXT_SECONDARY
        },
        true,
    );

    rect
}

pub(crate) struct QuadBuilder<'a> {
    atlas: &'a FontAtlas,
    quads: Vec<QuadInstance>,
    limit: usize,
}

impl<'a> QuadBuilder<'a> {
    pub(crate) fn new(atlas: &'a FontAtlas) -> Self {
        Self::with_limit(atlas, MAX_QUADS)
    }

    pub(crate) fn with_limit(atlas: &'a FontAtlas, limit: usize) -> Self {
        let cap = limit.min(MAX_QUADS);
        Self {
            atlas,
            quads: Vec::with_capacity(cap.min(64)),
            limit: cap,
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.quads.len()
    }

    pub(crate) fn push_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgba) {
        if self.quads.len() >= self.limit || w <= 0.0 || h <= 0.0 || color.a == 0 {
            return;
        }
        self.quads
            .push(QuadInstance::rect(x, y, w, h, self.atlas.white_uv(), color));
    }

    pub(crate) fn push_text(
        &mut self,
        x: f32,
        y: f32,
        font_px: f32,
        text: &str,
        color: Rgba,
        shadow: bool,
    ) {
        if text.is_empty() || color.a == 0 {
            return;
        }
        let atlas_w = self.atlas.width();
        let atlas_h = self.atlas.height();
        let extra_uv = if shadow { 1.0 } else { 0.0 };

        let mut pen_x = x;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if self.quads.len() >= self.limit {
                break;
            }
            if let Some(p) = prev {
                pen_x += self.atlas.kerning(font_px, p, ch);
            }
            if let Some(g) = self.atlas.resolve_glyph(font_px, ch) {
                if g.metrics.width > 0 && g.metrics.height > 0 {
                    let gx = (pen_x + g.metrics.bearing_x * g.scale).round();
                    let gy = (y + g.metrics.offset_y * g.scale).round();
                    let gw = f32::from(g.metrics.width) * g.scale + extra_uv * g.scale;
                    let gh = f32::from(g.metrics.height) * g.scale + extra_uv * g.scale;
                    let uv_min = g.metrics.uv_min(atlas_w, atlas_h);
                    let uv_max = g.metrics.uv_max_padded(atlas_w, atlas_h, extra_uv);
                    self.quads
                        .push(QuadInstance::glyph(gx, gy, gw, gh, uv_min, uv_max, color, shadow));
                }
                pen_x += g.metrics.advance * g.scale;
            }
            prev = Some(ch);
        }
    }

    pub(crate) fn finish(self) -> Vec<QuadInstance> {
        self.quads
    }
}
