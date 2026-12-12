// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust resolution-scaled layout pass turning [`UiState`] + [`FontAtlas`]
//! into GPU-ready [`QuadInstance`]s (no D3D or OS dependencies).

use crate::font::FontAtlas;
use crate::model::{
    ConfirmDialog, Menu, MenuAnchor, MenuItem, MenuItemKind, MenuPage, MenuPlacement,
    ServerEntry, TextInputField, UiState,
};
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
    pub hud_chat: Option<Rect>,
    pub menu_panel: Option<Rect>,
    pub confirm_panel: Option<Rect>,
}

// HUD & chat overlay colors.
const COLOR_HUD_TOP_LEFT: Rgba = Rgba::new(235, 240, 245, 220);
const COLOR_HUD_BOTTOM_RIGHT: Rgba = Rgba::new(210, 215, 222, 165);
const COLOR_CHAT: Rgba = Rgba::new(246, 248, 252, 248);
const COLOR_CHAT_SYSTEM: Rgba = Rgba::new(168, 214, 255, 248);
/// Dark grey with visible gameplay transparency (~67% opacity) behind HUD chat lines.
const COLOR_CHAT_BG: Rgba = Rgba::new(38, 42, 48, 172);
const COLOR_CHAT_BORDER: Rgba = Rgba::new(255, 255, 255, 28);

const MAX_RENDERED_CHAT_LINES: usize = 12;

// Clean AAA menu palette.
const REV_PANEL_BG: Rgba = Rgba::new(10, 12, 16, 226);
const REV_PANEL_BORDER: Rgba = Rgba::new(255, 255, 255, 30);
const REV_TOP_ACCENT: Rgba = Rgba::new(240, 243, 248, 215);
const REV_DIVIDER: Rgba = Rgba::new(255, 255, 255, 58);
const REV_HAIRLINE: Rgba = Rgba::new(255, 255, 255, 18);
const REV_ROW_SELECTED: Rgba = Rgba::new(242, 245, 248, 248);
const REV_ROW_SELECTED_DIV: Rgba = Rgba::new(14, 17, 22, 44);
const REV_SUBTLE_FILL: Rgba = Rgba::new(255, 255, 255, 12);
const REV_INPUT_BG: Rgba = Rgba::new(255, 255, 255, 16);
const REV_INPUT_BG_ON_SEL: Rgba = Rgba::new(214, 220, 230, 255);
const REV_DARK_TEXT: Rgba = Rgba::new(14, 17, 22, 255);
const REV_DARK_MUTED: Rgba = Rgba::new(72, 79, 90, 255);
const REV_TEXT_PRIMARY: Rgba = Rgba::new(240, 243, 248, 255);
const REV_TEXT_SECONDARY: Rgba = Rgba::new(212, 218, 228, 245);
const REV_TEXT_MUTED: Rgba = Rgba::new(156, 164, 176, 230);
const REV_TEXT_DISABLED: Rgba = Rgba::new(110, 116, 126, 190);
const REV_SIGNAL_GREEN: Rgba = Rgba::new(72, 206, 118, 255);
const REV_SIGNAL_GREEN_DARK: Rgba = Rgba::new(28, 138, 70, 255);
const REV_SIGNAL_AMBER: Rgba = Rgba::new(234, 179, 58, 255);
const REV_SIGNAL_AMBER_DARK: Rgba = Rgba::new(176, 118, 16, 255);
const REV_SIGNAL_RED: Rgba = Rgba::new(224, 82, 82, 255);
const REV_SIGNAL_RED_DARK: Rgba = Rgba::new(184, 46, 46, 255);
const REV_TUNNEL_BLUE: Rgba = Rgba::new(118, 176, 238, 255);
const REV_TUNNEL_BLUE_DARK: Rgba = Rgba::new(38, 96, 168, 255);
const REV_DIRECT_STRIPE: Rgba = Rgba::new(188, 196, 208, 150);
const REV_BAR_OFF: Rgba = Rgba::new(255, 255, 255, 34);
const REV_BAR_OFF_DARK: Rgba = Rgba::new(14, 17, 22, 45);
const REV_SCROLL_TRACK: Rgba = Rgba::new(255, 255, 255, 22);
const REV_SCROLL_THUMB: Rgba = Rgba::new(220, 226, 236, 150);

const MAX_REVAMP_BROWSER_ROWS: usize = 8;

/// Computes the resolution scale factor relative to 1080p (`1.0` at 1080p, `1.333` at 1440p, `2.0` at 4K).
#[inline]
pub fn resolution_scale(viewport_h: u32) -> f32 {
    if viewport_h == 0 {
        return 1.0;
    }
    (viewport_h as f32 / 1080.0).clamp(0.5, 4.0)
}

/// The scale everything is drawn at: the resolution scale times the user's UI Scale setting
/// (`user_scale` `1.0` = default size).
#[inline]
pub fn effective_scale(viewport_h: u32, user_scale: f32) -> f32 {
    let user = if user_scale.is_finite() { user_scale.clamp(0.5, 2.0) } else { 1.0 };
    resolution_scale(viewport_h) * user
}

/// Resolves the screen-space `(x, y)` origin for a menu panel given its [`MenuPlacement`],
/// clamped strictly within safe viewport margins.
pub fn resolve_panel_origin(
    placement: MenuPlacement,
    panel_w: f32,
    panel_h: f32,
    vw: f32,
    vh: f32,
    scale: f32,
) -> (f32, f32) {
    let margin = (24.0 * scale).round();
    let top_margin = (56.0 * scale).round();
    let safe_margin = (12.0 * scale).round();

    let base_x = match placement.anchor {
        MenuAnchor::TopLeft | MenuAnchor::Left | MenuAnchor::BottomLeft => margin,
        MenuAnchor::TopCenter | MenuAnchor::Center | MenuAnchor::BottomCenter => {
            ((vw - panel_w) * 0.5).round()
        }
        MenuAnchor::TopRight | MenuAnchor::Right | MenuAnchor::BottomRight => {
            (vw - panel_w - margin).round()
        }
    };

    let base_y = match placement.anchor {
        MenuAnchor::TopLeft | MenuAnchor::TopCenter | MenuAnchor::TopRight => top_margin,
        MenuAnchor::Left | MenuAnchor::Center | MenuAnchor::Right => {
            ((vh - panel_h) * 0.5).round()
        }
        MenuAnchor::BottomLeft | MenuAnchor::BottomCenter | MenuAnchor::BottomRight => {
            (vh - panel_h - margin).round()
        }
    };

    let dx = (f32::from(placement.offset_x_pct) / 100.0) * vw;
    let dy = (f32::from(placement.offset_y_pct) / 100.0) * vh;

    let max_x = (vw - panel_w - safe_margin).max(safe_margin);
    let max_y = (vh - panel_h - safe_margin).max(safe_margin);

    let x = (base_x + dx).round().clamp(safe_margin, max_x);
    let y = (base_y + dy).round().clamp(safe_margin, max_y);
    (x, y)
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
        scale: effective_scale(viewport_h, state.ui_scale()),
        hud_top_left: None,
        hud_bottom_right: None,
        hud_chat: None,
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

    // 2. MP menu.
    if state.menu.open {
        if let Some(page) = state.menu.current_page() {
            out.menu_panel = Some(layout_menu_page_revamp(
                &mut builder,
                &state.menu,
                page,
                vw,
                vh,
                scale,
            ));
        }
        if let Some(dlg) = &state.menu.confirm_dialog {
            out.confirm_panel = Some(layout_confirm_dialog_revamp(
                &mut builder,
                dlg,
                vw,
                vh,
                scale,
            ));
        }
    }

    // 3. Chat overlay: readable font size, word-wrapped lines, and optional dark-grey translucent
    //    backdrop (`state.hud.chat_background`), placed clear of any open menu panel.
    if state.hud_visible && !state.hud.chat.is_empty() {
        out.hud_chat = layout_hud_chat(
            &mut builder,
            atlas,
            &state.hud.chat,
            state.hud.chat_background,
            out.menu_panel,
            vw,
            vh,
            scale,
        );
    }

    out.quads = builder.finish();
    out
}

#[allow(clippy::too_many_arguments)]
fn layout_hud_chat(
    b: &mut QuadBuilder<'_>,
    atlas: &FontAtlas,
    chat: &[String],
    show_bg: bool,
    menu_panel: Option<Rect>,
    vw: f32,
    vh: f32,
    scale: f32,
) -> Option<Rect> {
    let font_px = (15.5 * scale).round();
    let line_h = (21.0 * scale).round();
    let gap = (14.0 * scale).round();
    let pad_x = if show_bg { (12.0 * scale).round() } else { 0.0 };
    let pad_y = if show_bg { (8.0 * scale).round() } else { 0.0 };

    let box_max_w = (440.0 * scale).round().min((vw - gap * 2.0).max(120.0));
    let box_min_w = (260.0 * scale).round().min(box_max_w);

    let (base_x, avail_w, side) = match menu_panel {
        Some(p) => {
            let right_x = p.x + p.w + gap;
            let right_avail = vw - right_x - gap;
            let left_avail = p.x - gap * 2.0;
            if right_avail >= box_min_w {
                (right_x, right_avail.min(box_max_w), 1u8)
            } else if left_avail >= box_min_w {
                (gap, left_avail.min(box_max_w), 2u8)
            } else {
                (gap, box_max_w, 3u8)
            }
        }
        None => (gap, box_max_w, 0u8),
    };

    let inner_max_w = (avail_w - pad_x * 2.0).max(60.0);
    let mut wrapped: Vec<(String, bool)> = Vec::with_capacity(chat.len());
    for msg in chat {
        let is_system = msg.starts_with("[MP]");
        let lines = atlas.wrap_text(font_px, msg, inner_max_w);
        for seg in lines {
            if !seg.is_empty() {
                wrapped.push((seg, is_system));
            }
        }
    }
    if wrapped.is_empty() {
        return None;
    }
    let skip = wrapped.len().saturating_sub(MAX_RENDERED_CHAT_LINES);
    let rendered = &wrapped[skip..];

    let mut content_w = 0.0f32;
    for (line, _) in rendered {
        let w = atlas.measure_text(font_px, line).width;
        if w > content_w {
            content_w = w;
        }
    }
    content_w = content_w.min(inner_max_w);

    let box_w = if show_bg {
        (content_w + pad_x * 2.0)
            .ceil()
            .clamp(box_min_w.min(avail_w), avail_w)
    } else {
        content_w.ceil().max(1.0).min(avail_w)
    };
    let box_h = (rendered.len() as f32 * line_h) + pad_y * 2.0;

    let base_y = match (menu_panel, side) {
        (Some(p), 1) => p.y,
        (Some(_), 2) | (None, _) => (vh * 0.30).round(),
        (Some(p), _) => {
            if p.y >= box_h + gap * 2.0 {
                p.y - box_h - gap
            } else {
                p.bottom() + gap
            }
        }
    };

    let max_x = (vw - box_w - gap).max(0.0);
    let max_y = (vh - box_h - gap).max(0.0);
    let x = base_x.round().clamp(gap.min(max_x), max_x);
    let y = base_y.round().clamp(gap.min(max_y), max_y);

    if show_bg {
        let sep_h = (1.0 * scale).round().max(1.0);
        b.push_rect(x, y, box_w, box_h, COLOR_CHAT_BG);
        b.push_rect(x, y, box_w, sep_h, COLOR_CHAT_BORDER);
        b.push_rect(x, y + box_h - sep_h, box_w, sep_h, COLOR_CHAT_BORDER);
        b.push_rect(x, y, sep_h, box_h, COLOR_CHAT_BORDER);
        b.push_rect(x + box_w - sep_h, y, sep_h, box_h, COLOR_CHAT_BORDER);
    }

    let text_x = x + pad_x;
    let mut text_y = y + pad_y;
    let line_sample_h = atlas.measure_text(font_px, "Ag").height;
    let v_offset = ((line_h - line_sample_h) * 0.5).floor().max(0.0);
    for (line, is_system) in rendered {
        let col = if *is_system {
            COLOR_CHAT_SYSTEM
        } else {
            COLOR_CHAT
        };
        b.push_text(text_x, text_y + v_offset, font_px, line, col, true);
        text_y += line_h;
    }

    Some(Rect::new(x, y, box_w, box_h))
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

fn draw_revamp_panel_frame(b: &mut QuadBuilder<'_>, panel: Rect, scale: f32) {
    let sep_h = (1.0 * scale).round().max(1.0);
    let accent_h = (2.0 * scale).round().max(2.0);
    b.push_rect(panel.x, panel.y, panel.w, panel.h, REV_PANEL_BG);
    // Crisp top accent rule + subtle 1 px outer perimeter.
    b.push_rect(panel.x, panel.y, panel.w, accent_h, REV_TOP_ACCENT);
    b.push_rect(
        panel.x,
        panel.bottom() - sep_h,
        panel.w,
        sep_h,
        REV_PANEL_BORDER,
    );
    b.push_rect(panel.x, panel.y, sep_h, panel.h, REV_PANEL_BORDER);
    b.push_rect(
        panel.right() - sep_h,
        panel.y,
        sep_h,
        panel.h,
        REV_PANEL_BORDER,
    );
}

fn draw_revamp_header(
    b: &mut QuadBuilder<'_>,
    panel: Rect,
    pad_x: f32,
    header_h: f32,
    page: &MenuPage,
    right_readout: &str,
    scale: f32,
) {
    let title_px = (18.0 * scale).round();
    let crumb_px = (12.0 * scale).round();
    let inner_w = (panel.w - pad_x * 2.0).max(80.0);

    let title_upper = page.title.to_uppercase();
    let title_text = b.atlas.truncate_to_width(title_px, &title_upper, inner_w);
    let title_y = panel.y + (11.0 * scale).round();
    b.push_text(
        panel.x + pad_x,
        title_y,
        title_px,
        &title_text,
        REV_TEXT_PRIMARY,
        false,
    );

    let crumb = if page.id == "root" {
        "GOTTWOAPPLES / MULTIPLAYER".to_owned()
    } else {
        format!("MULTIPLAYER / {}", title_upper)
    };
    let right_w = if right_readout.is_empty() {
        0.0
    } else {
        b.atlas.measure_text(crumb_px, right_readout).width + (12.0 * scale).round()
    };
    let crumb_max_w = (inner_w - right_w).max(40.0);
    let crumb_text = b.atlas.truncate_to_width(crumb_px, &crumb, crumb_max_w);
    let crumb_y = panel.y + (34.0 * scale).round();
    b.push_text(
        panel.x + pad_x,
        crumb_y,
        crumb_px,
        &crumb_text,
        REV_TEXT_MUTED,
        false,
    );

    if !right_readout.is_empty() {
        let fitted = b
            .atlas
            .truncate_to_width(crumb_px, right_readout, (inner_w * 0.5).max(40.0));
        let ext = b.atlas.measure_text(crumb_px, &fitted);
        let rx = (panel.right() - pad_x - ext.width).floor().max(panel.x + pad_x);
        b.push_text(rx, crumb_y, crumb_px, &fitted, REV_TEXT_MUTED, false);
    }

    let sep_h = (1.0 * scale).round().max(1.0);
    b.push_rect(panel.x, panel.y + header_h, panel.w, sep_h, REV_DIVIDER);
}

/// Footer while typing in the chat box: the keys that send, complete and recall messages.
pub const CHAT_FOOTER_HINT: &str =
    "ENTER SEND  \u{00B7}  TAB COMPLETE  \u{00B7}  UP/DOWN HISTORY  \u{00B7}  ESC CLOSE";

fn revamp_footer_hint(menu: &Menu, page: &MenuPage) -> &'static str {
    if menu.is_editing_text() && page.id == "chat" {
        return CHAT_FOOTER_HINT;
    }
    if menu.is_editing_text() {
        return "TYPE TO EDIT  \u{00B7}  CTRL+V PASTE  \u{00B7}  ENTER CONFIRM  \u{00B7}  ESC CANCEL";
    }
    if let Some(sel) = page.selected_item() {
        match &sel.kind {
            MenuItemKind::Choice { .. } | MenuItemKind::Toggle { .. } => {
                if menu.page_stack.len() > 1 {
                    return "UP/DOWN NAVIGATE  \u{00B7}  LEFT/RIGHT CHANGE  \u{00B7}  ESC BACK";
                }
                return "UP/DOWN NAVIGATE  \u{00B7}  LEFT/RIGHT CHANGE  \u{00B7}  ESC CLOSE";
            }
            MenuItemKind::ServerRow(_) => {
                return "UP/DOWN NAVIGATE  \u{00B7}  ENTER JOIN SERVER  \u{00B7}  ESC BACK";
            }
            _ => {}
        }
    }
    if menu.page_stack.len() > 1 {
        "UP/DOWN NAVIGATE  \u{00B7}  ENTER SELECT  \u{00B7}  ESC BACK"
    } else {
        "UP/DOWN NAVIGATE  \u{00B7}  ENTER SELECT  \u{00B7}  ESC CLOSE"
    }
}

fn draw_revamp_footer(
    b: &mut QuadBuilder<'_>,
    panel: Rect,
    pad_x: f32,
    y: f32,
    footer_h: f32,
    menu: &Menu,
    page: &MenuPage,
    scale: f32,
) {
    let sep_h = (1.0 * scale).round().max(1.0);
    b.push_rect(panel.x, y, panel.w, sep_h, REV_DIVIDER);
    let hint_px = (11.5 * scale).round();
    let inner_w = (panel.w - pad_x * 2.0).max(40.0);
    let hint = b
        .atlas
        .truncate_to_width(hint_px, revamp_footer_hint(menu, page), inner_w);
    let ext = b.atlas.measure_text(hint_px, &hint);
    let ty = y + sep_h + ((footer_h - ext.height) * 0.5).floor();
    b.push_text(panel.x + pad_x, ty, hint_px, &hint, REV_TEXT_MUTED, false);
}

fn draw_scrollbar(
    b: &mut QuadBuilder<'_>,
    x: f32,
    y: f32,
    h: f32,
    offset: usize,
    visible_count: usize,
    total_count: usize,
    scale: f32,
) {
    if total_count <= visible_count || visible_count == 0 || h <= 4.0 {
        return;
    }
    let bar_w = (2.0 * scale).round().max(2.0);
    b.push_rect(x, y, bar_w, h, REV_SCROLL_TRACK);
    let thumb_h = ((visible_count as f32 / total_count as f32) * h)
        .max((14.0 * scale).round())
        .min(h);
    let max_off = (total_count - visible_count) as f32;
    let frac = (offset as f32 / max_off).clamp(0.0, 1.0);
    let thumb_y = y + frac * (h - thumb_h);
    b.push_rect(x, thumb_y, bar_w, thumb_h, REV_SCROLL_THUMB);
}

fn layout_menu_page_revamp(
    b: &mut QuadBuilder<'_>,
    menu: &Menu,
    page: &MenuPage,
    vw: f32,
    vh: f32,
    scale: f32,
) -> Rect {
    if page.id == "browser" {
        return layout_server_browser_revamp(b, menu, page, vw, vh, scale);
    }

    let safe_margin = (24.0 * scale).round();
    let base_w = if page.wide { 540.0 } else { 420.0 };
    let panel_w = (base_w * scale)
        .round()
        .min((vw - safe_margin * 2.0).max(220.0));

    let pad_x = (16.0 * scale).round();
    let sep_h = (1.0 * scale).round().max(1.0);
    let header_h = (56.0 * scale).round();
    let row_h = (34.0 * scale).round();
    let input_row_h = (54.0 * scale).round();
    let footer_h = (26.0 * scale).round();
    let item_px = (14.0 * scale).round();
    let hint_px = (12.0 * scale).round();

    let visible = page.visible_range();
    let vis_len = visible.len();
    let mut rows_total_h = 0.0f32;
    for idx in visible.clone() {
        rows_total_h += match page.items[idx].kind {
            MenuItemKind::TextInput(_) => input_row_h,
            _ => row_h,
        };
    }

    let panel_h = (header_h + sep_h + rows_total_h + sep_h + footer_h)
        .min((vh - safe_margin).max(120.0));
    let (panel_x, panel_y) = resolve_panel_origin(menu.placement, panel_w, panel_h, vw, vh, scale);
    let panel = Rect::new(panel_x, panel_y, panel_w, panel_h);

    draw_revamp_panel_frame(b, panel, scale);

    let counter = if page.items.is_empty() {
        String::new()
    } else {
        format!("{} / {}", page.selected + 1, page.items.len())
    };
    draw_revamp_header(b, panel, pad_x, header_h, page, &counter, scale);

    let mut cursor_y = panel.y + header_h + sep_h;
    let rows_start_y = cursor_y;
    let has_scroll = page.items.len() > page.max_visible_rows;
    let scrollbar_pad = if has_scroll { (8.0 * scale).round() } else { 0.0 };
    let inner_w = (panel.w - pad_x * 2.0 - scrollbar_pad).max(60.0);
    let row_right_edge = panel.right() - pad_x - scrollbar_pad;

    for (pos_in_vis, idx) in visible.enumerate() {
        let item = &page.items[idx];
        let is_selected = idx == page.selected && item.is_selectable();
        let cur_h = match &item.kind {
            MenuItemKind::TextInput(field) => {
                if is_selected {
                    b.push_rect(
                        panel.x + sep_h,
                        cursor_y,
                        panel.w - sep_h * 2.0,
                        input_row_h,
                        REV_ROW_SELECTED,
                    );
                }
                layout_text_input_row_revamp(
                    b,
                    panel.x + pad_x,
                    cursor_y,
                    inner_w,
                    input_row_h,
                    &item.label,
                    field,
                    is_selected,
                    item_px,
                    hint_px,
                    scale,
                );
                input_row_h
            }
            _ => {
                if is_selected {
                    b.push_rect(
                        panel.x + sep_h,
                        cursor_y,
                        panel.w - sep_h * 2.0,
                        row_h,
                        REV_ROW_SELECTED,
                    );
                }
                layout_standard_row_revamp(
                    b,
                    panel.x + pad_x,
                    row_right_edge,
                    cursor_y,
                    inner_w,
                    row_h,
                    item,
                    is_selected,
                    item_px,
                    scale,
                );
                row_h
            }
        };

        if !is_selected && pos_in_vis + 1 < vis_len {
            b.push_rect(
                panel.x + pad_x,
                cursor_y + cur_h - sep_h,
                inner_w,
                sep_h,
                REV_HAIRLINE,
            );
        }
        cursor_y += cur_h;
    }

    if has_scroll {
        draw_scrollbar(
            b,
            panel.right() - (7.0 * scale).round(),
            rows_start_y + (4.0 * scale).round(),
            (rows_total_h - (8.0 * scale).round()).max(12.0),
            page.scroll_offset,
            page.max_visible_rows,
            page.items.len(),
            scale,
        );
    }

    draw_revamp_footer(b, panel, pad_x, cursor_y, footer_h, menu, page, scale);
    panel
}

#[allow(clippy::too_many_arguments)]
fn layout_standard_row_revamp(
    b: &mut QuadBuilder<'_>,
    x: f32,
    right_edge: f32,
    y: f32,
    inner_w: f32,
    row_h: f32,
    item: &MenuItem,
    is_selected: bool,
    item_px: f32,
    scale: f32,
) {
    let label_col = if !item.enabled && !matches!(item.kind, MenuItemKind::Label { .. }) {
        REV_TEXT_DISABLED
    } else if is_selected {
        REV_DARK_TEXT
    } else if matches!(item.kind, MenuItemKind::Label { .. }) {
        REV_TEXT_MUTED
    } else {
        REV_TEXT_SECONDARY
    };

    let right_display: Option<(String, Rgba)> = match &item.kind {
        MenuItemKind::Action => None,
        MenuItemKind::Submenu { .. } => Some((
            ">".to_owned(),
            if is_selected {
                REV_DARK_TEXT
            } else {
                REV_TEXT_MUTED
            },
        )),
        MenuItemKind::Label { value } => (!value.is_empty()).then(|| (value.clone(), REV_TEXT_PRIMARY)),
        MenuItemKind::Toggle {
            value,
            on_text,
            off_text,
        } => {
            let text = if *value { on_text } else { off_text }.to_uppercase();
            let col = if is_selected {
                if *value {
                    REV_SIGNAL_GREEN_DARK
                } else {
                    REV_DARK_MUTED
                }
            } else if *value {
                REV_SIGNAL_GREEN
            } else {
                REV_TEXT_MUTED
            };
            Some((text, col))
        }
        MenuItemKind::Choice { options, selected } => options.get(*selected).map(|opt| {
            let formatted = if is_selected && options.len() > 1 {
                format!("< {opt} >")
            } else {
                opt.clone()
            };
            let col = if is_selected {
                REV_DARK_TEXT
            } else {
                REV_TEXT_PRIMARY
            };
            (formatted, col)
        }),
        MenuItemKind::TextInput(_) => None,
        MenuItemKind::ServerRow(entry) => {
            let txt = format!("{} / {}", entry.players, entry.max_players);
            let col = if is_selected {
                REV_DARK_TEXT
            } else {
                REV_TEXT_MUTED
            };
            Some((txt, col))
        }
    };

    let gap = (12.0 * scale).round();
    let pip_size = if matches!(item.kind, MenuItemKind::Toggle { .. }) {
        (7.0 * scale).round().max(5.0)
    } else {
        0.0
    };
    let pip_pad = if pip_size > 0.0 {
        pip_size + (6.0 * scale).round()
    } else {
        0.0
    };

    let min_label_w = b.atlas.measure_text(item_px, &item.label).width.min(inner_w * 0.48);
    let right_max_w = (inner_w - min_label_w - gap - pip_pad).max(36.0);
    let fitted_right = right_display
        .as_ref()
        .map(|(t, col)| (b.atlas.truncate_to_width(item_px, t, right_max_w), *col));
    let right_w = fitted_right
        .as_ref()
        .map(|(t, _)| b.atlas.measure_text(item_px, t).width + pip_pad + gap)
        .unwrap_or(0.0);

    let label_max_w = (inner_w - right_w).max(36.0);
    let label = b.atlas.truncate_to_width(item_px, &item.label, label_max_w);
    let label_ext = b.atlas.measure_text(item_px, &label);
    let ty = y + ((row_h - label_ext.height) * 0.5).floor();
    b.push_text(x, ty, item_px, &label, label_col, false);

    if let Some((rt, rcol)) = fitted_right {
        let rt_ext = b.atlas.measure_text(item_px, &rt);
        let rx = (right_edge - rt_ext.width).floor().max(x);
        if pip_size > 0.0
            && let MenuItemKind::Toggle { value, .. } = item.kind
        {
            let pip_x = (rx - pip_pad).floor();
            let pip_y = y + ((row_h - pip_size) * 0.5).floor();
            let pip_col = if value {
                if is_selected {
                    REV_SIGNAL_GREEN_DARK
                } else {
                    REV_SIGNAL_GREEN
                }
            } else if is_selected {
                REV_BAR_OFF_DARK
            } else {
                REV_BAR_OFF
            };
            b.push_rect(pip_x, pip_y, pip_size, pip_size, pip_col);
        }
        b.push_text(rx, ty, item_px, &rt, rcol, false);
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_text_input_row_revamp(
    b: &mut QuadBuilder<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: &str,
    field: &TextInputField,
    is_selected: bool,
    item_px: f32,
    hint_px: f32,
    scale: f32,
) {
    let top_pad = (5.0 * scale).round();
    let label_col = if is_selected {
        REV_DARK_MUTED
    } else {
        REV_TEXT_MUTED
    };
    b.push_text(x, y + top_pad, hint_px, label, label_col, false);

    let box_y = y + (22.0 * scale).round();
    let box_h = (h - (27.0 * scale).round()).max((20.0 * scale).round());
    let box_bg = if is_selected {
        REV_INPUT_BG_ON_SEL
    } else {
        REV_INPUT_BG
    };
    b.push_rect(x, box_y, w, box_h, box_bg);

    // Emit exactly +2 rects only while editing (1 px bottom underline + 1 px cursor bar),
    // preserving the `rects_editing == rects_before + 2` invariant.
    let border_h = (1.0 * scale).round().max(1.0);
    let accent_col = if is_selected {
        REV_DARK_TEXT
    } else {
        REV_TEXT_PRIMARY
    };
    if field.editing {
        b.push_rect(x, box_y + box_h - border_h, w, border_h, accent_col);
    }

    let text_pad = (8.0 * scale).round();
    let inner_w = (w - text_pad * 2.0).max(16.0);
    let (display, color, show_cursor) = if field.value.is_empty() && !field.editing {
        (
            b.atlas.truncate_to_width(item_px, &field.placeholder, inner_w),
            if is_selected {
                REV_DARK_MUTED
            } else {
                REV_TEXT_MUTED
            },
            false,
        )
    } else {
        (
            visible_tail_for_input(b.atlas, item_px, &field.value, inner_w),
            if is_selected {
                REV_DARK_TEXT
            } else {
                REV_TEXT_PRIMARY
            },
            field.editing,
        )
    };

    let ext = b.atlas.measure_text(item_px, &display);
    let ty = box_y + ((box_h - ext.height) * 0.5).floor();
    b.push_text(x + text_pad, ty, item_px, &display, color, false);

    if show_cursor {
        let prefix: String = field.value.chars().take(field.cursor).collect();
        let prefix_w = b.atlas.measure_text(item_px, &prefix).width.min(inner_w);
        let cur_x = (x + text_pad + prefix_w).round();
        let cur_w = (1.0 * scale).round().max(1.0);
        let cur_y = box_y + (4.0 * scale).round();
        let cur_h = (box_h - (8.0 * scale).round()).max(8.0);
        b.push_rect(cur_x, cur_y, cur_w, cur_h, accent_col);
    }
}

fn layout_server_browser_revamp(
    b: &mut QuadBuilder<'_>,
    menu: &Menu,
    page: &MenuPage,
    vw: f32,
    vh: f32,
    scale: f32,
) -> Rect {
    let safe_margin = (24.0 * scale).round();
    let panel_w = (760.0 * scale)
        .round()
        .min((vw - safe_margin * 2.0).max(320.0));

    let pad_x = (16.0 * scale).round();
    let sep_h = (1.0 * scale).round().max(1.0);
    let header_h = (58.0 * scale).round();
    let refresh_bar_h = (30.0 * scale).round();
    let col_hdr_h = (24.0 * scale).round();
    let row_h = (46.0 * scale).round();
    let empty_h = (58.0 * scale).round();
    let footer_h = (26.0 * scale).round();

    let refresh_idx = page
        .items
        .iter()
        .position(|i| i.id == "browser_refresh");
    let status_text = page
        .items
        .iter()
        .find(|i| i.id == "browser_status" || i.id == "browser_empty")
        .map(|i| i.label.to_uppercase())
        .unwrap_or_default();

    let server_indices: Vec<usize> = page
        .items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            if matches!(item.kind, MenuItemKind::ServerRow(_))
                || (item.id.starts_with("browser_server_") || item.id.starts_with("server_"))
            {
                Some(i)
            } else {
                None
            }
        })
        .collect();

    let refresh_section_h = if refresh_idx.is_some() {
        refresh_bar_h + sep_h
    } else {
        0.0
    };
    let fixed_h = header_h + sep_h + refresh_section_h + col_hdr_h + sep_h + sep_h + footer_h;
    let max_rows_by_vh = ((vh - safe_margin - fixed_h) / row_h).floor().max(1.0) as usize;
    let vis_cap = page
        .max_visible_rows
        .clamp(1, MAX_REVAMP_BROWSER_ROWS)
        .min(max_rows_by_vh);
    let vis_server_count = server_indices.len().min(vis_cap);
    let rows_area_h = if server_indices.is_empty() {
        empty_h
    } else {
        vis_server_count as f32 * row_h
    };

    let panel_h = (fixed_h + rows_area_h).min((vh - safe_margin).max(180.0));

    let (panel_x, panel_y) = resolve_panel_origin(menu.placement, panel_w, panel_h, vw, vh, scale);
    let panel = Rect::new(panel_x, panel_y, panel_w, panel_h);

    draw_revamp_panel_frame(b, panel, scale);
    draw_revamp_header(b, panel, pad_x, header_h, page, &status_text, scale);

    let mut cy = panel.y + header_h + sep_h;
    let inner_w = (panel.w - pad_x * 2.0).max(100.0);

    // Refresh action bar.
    if let Some(r_idx) = refresh_idx {
        let r_item = &page.items[r_idx];
        let r_sel = page.selected == r_idx && r_item.is_selectable();
        let bg = if r_sel { REV_ROW_SELECTED } else { REV_SUBTLE_FILL };
        b.push_rect(panel.x + sep_h, cy, panel.w - sep_h * 2.0, refresh_bar_h, bg);

        let bar_px = (12.5 * scale).round();
        let lbl = "REFRESH SERVER LIST";
        let lbl_ext = b.atlas.measure_text(bar_px, lbl);
        let ty = cy + ((refresh_bar_h - lbl_ext.height) * 0.5).floor();
        let lbl_col = if r_sel { REV_DARK_TEXT } else { REV_TEXT_SECONDARY };
        b.push_text(panel.x + pad_x, ty, bar_px, lbl, lbl_col, false);

        let r_hint = "ENTER";
        let r_ext = b.atlas.measure_text(bar_px, r_hint);
        let r_col = if r_sel { REV_DARK_MUTED } else { REV_TEXT_MUTED };
        b.push_text(
            (panel.right() - pad_x - r_ext.width).floor(),
            ty,
            bar_px,
            r_hint,
            r_col,
            false,
        );
        cy += refresh_bar_h;
        b.push_rect(panel.x, cy, panel.w, sep_h, REV_HAIRLINE);
        cy += sep_h;
    }

    // Column headers: NAME | PLAYERS | PING.
    let col_px = (11.5 * scale).round();
    let has_scroll = server_indices.len() > vis_cap;
    let scroll_pad = if has_scroll { (8.0 * scale).round() } else { 0.0 };
    let join_box_w = (42.0 * scale).round();
    let name_col_x = panel.x + pad_x + (11.0 * scale).round();
    let ping_col_right = panel.right() - join_box_w - (14.0 * scale).round() - scroll_pad;
    let players_col_right = ping_col_right - (128.0 * scale).round();

    let hdr_ext = b.atlas.measure_text(col_px, "NAME");
    let hdr_y = cy + ((col_hdr_h - hdr_ext.height) * 0.5).floor();
    b.push_text(name_col_x, hdr_y, col_px, "NAME", REV_TEXT_MUTED, false);

    let pl_w = b.atlas.measure_text(col_px, "PLAYERS").width;
    b.push_text(
        (players_col_right - pl_w).floor(),
        hdr_y,
        col_px,
        "PLAYERS",
        REV_TEXT_MUTED,
        false,
    );

    let pg_w = b.atlas.measure_text(col_px, "PING").width;
    b.push_text(
        (ping_col_right - pg_w).floor(),
        hdr_y,
        col_px,
        "PING",
        REV_TEXT_MUTED,
        false,
    );

    cy += col_hdr_h;
    b.push_rect(panel.x, cy, panel.w, sep_h, REV_DIVIDER);
    cy += sep_h;

    let rows_start_y = cy;
    if server_indices.is_empty() {
        let msg = if status_text.is_empty() {
            "NO PUBLIC SERVERS RIGHT NOW"
        } else {
            status_text.as_str()
        };
        let msg_px = (13.0 * scale).round();
        let fitted = b.atlas.truncate_to_width(msg_px, msg, inner_w);
        let ext = b.atlas.measure_text(msg_px, &fitted);
        let mx = panel.x + ((panel.w - ext.width) * 0.5).floor();
        let my = cy + ((empty_h - ext.height) * 0.5).floor();
        b.push_text(mx, my, msg_px, &fitted, REV_TEXT_MUTED, false);
        cy += empty_h;
    } else {
        // Compute server scroll window around selected server row.
        let sel_srv_pos = server_indices
            .iter()
            .position(|&idx| idx == page.selected)
            .unwrap_or(0);
        let max_srv_off = server_indices.len().saturating_sub(vis_cap);
        let srv_start = if sel_srv_pos >= vis_cap {
            (sel_srv_pos + 1 - vis_cap).min(max_srv_off)
        } else {
            0
        };
        let srv_slice = &server_indices[srv_start..(srv_start + vis_cap).min(server_indices.len())];

        for (pos, &item_idx) in srv_slice.iter().enumerate() {
            let item = &page.items[item_idx];
            let is_selected = item_idx == page.selected && item.is_selectable();

            if is_selected {
                b.push_rect(
                    panel.x + sep_h,
                    cy,
                    panel.w - sep_h * 2.0,
                    row_h,
                    REV_ROW_SELECTED,
                );
                // Right-side Join button cell separator + play triangle.
                let join_x = panel.right() - join_box_w - scroll_pad;
                b.push_rect(join_x, cy, sep_h, row_h, REV_ROW_SELECTED_DIV);
                draw_play_triangle(
                    b,
                    join_x + join_box_w * 0.5,
                    cy + row_h * 0.5,
                    scale,
                    REV_DARK_TEXT,
                );
            }

            match &item.kind {
                MenuItemKind::ServerRow(entry) => {
                    draw_revamp_server_row(
                        b,
                        panel,
                        pad_x,
                        name_col_x,
                        players_col_right,
                        ping_col_right,
                        cy,
                        row_h,
                        entry,
                        item.enabled,
                        is_selected,
                        scale,
                    );
                }
                _ => {
                    let row_px = (14.0 * scale).round();
                    let col = if is_selected {
                        REV_DARK_TEXT
                    } else if item.enabled {
                        REV_TEXT_PRIMARY
                    } else {
                        REV_TEXT_DISABLED
                    };
                    let txt = b.atlas.truncate_to_width(
                        row_px,
                        &item.label.to_uppercase(),
                        (players_col_right - name_col_x - (16.0 * scale).round()).max(60.0),
                    );
                    let ext = b.atlas.measure_text(row_px, &txt);
                    b.push_text(
                        name_col_x,
                        cy + ((row_h - ext.height) * 0.5).floor(),
                        row_px,
                        &txt,
                        col,
                        false,
                    );
                }
            }

            if !is_selected && pos + 1 < srv_slice.len() {
                b.push_rect(
                    panel.x + pad_x,
                    cy + row_h - sep_h,
                    panel.w - pad_x * 2.0 - scroll_pad,
                    sep_h,
                    REV_HAIRLINE,
                );
            }
            cy += row_h;
        }

        if has_scroll {
            draw_scrollbar(
                b,
                panel.right() - (7.0 * scale).round(),
                rows_start_y + (4.0 * scale).round(),
                (rows_area_h - (8.0 * scale).round()).max(12.0),
                srv_start,
                vis_cap,
                server_indices.len(),
                scale,
            );
        }
    }

    draw_revamp_footer(b, panel, pad_x, cy, footer_h, menu, page, scale);
    panel
}

#[allow(clippy::too_many_arguments)]
fn draw_revamp_server_row(
    b: &mut QuadBuilder<'_>,
    panel: Rect,
    pad_x: f32,
    name_col_x: f32,
    players_col_right: f32,
    ping_col_right: f32,
    y: f32,
    row_h: f32,
    entry: &ServerEntry,
    enabled: bool,
    is_selected: bool,
    scale: f32,
) {
    let stripe_w = (3.0 * scale).round().max(2.0);
    let stripe_pad_y = (7.0 * scale).round();
    let stripe_col = if !enabled || entry.is_full {
        if is_selected {
            REV_DARK_MUTED
        } else {
            REV_TEXT_DISABLED
        }
    } else if entry.uses_tunnel {
        if is_selected {
            REV_TUNNEL_BLUE_DARK
        } else {
            REV_TUNNEL_BLUE
        }
    } else if is_selected {
        REV_DARK_TEXT
    } else {
        REV_DIRECT_STRIPE
    };
    b.push_rect(
        panel.x + pad_x,
        y + stripe_pad_y,
        stripe_w,
        (row_h - stripe_pad_y * 2.0).max(8.0),
        stripe_col,
    );

    let primary_col = if !enabled && !is_selected {
        REV_TEXT_DISABLED
    } else if is_selected {
        REV_DARK_TEXT
    } else {
        REV_TEXT_PRIMARY
    };
    let muted_col = if is_selected {
        REV_DARK_MUTED
    } else if !enabled {
        REV_TEXT_DISABLED
    } else {
        REV_TEXT_MUTED
    };

    // Line 1: Server name + Line 2: Host / Transport / Region / Status metadata.
    let name_px = (14.5 * scale).round();
    let sub_px = (11.5 * scale).round();
    let name_max_w = (players_col_right - name_col_x - (56.0 * scale).round()).max(80.0);

    let title_upper = entry.name.to_uppercase();
    let title = b.atlas.truncate_to_width(name_px, &title_upper, name_max_w);
    b.push_text(
        name_col_x,
        y + (7.0 * scale).round(),
        name_px,
        &title,
        primary_col,
        false,
    );

    let mut meta_parts: Vec<String> = Vec::with_capacity(4);
    if !entry.host_name.is_empty() {
        meta_parts.push(format!("HOST: {}", entry.host_name.to_uppercase()));
    }
    meta_parts.push(if entry.uses_tunnel {
        "CLOUDFLARE TUNNEL".to_owned()
    } else {
        "DIRECT".to_owned()
    });
    if !entry.region.is_empty() {
        meta_parts.push(entry.region.to_uppercase());
    }
    if entry.is_full {
        meta_parts.push("FULL".to_owned());
    }
    if entry.version_mismatch && !entry.mp_version.is_empty() {
        let ver = entry.mp_version.trim_start_matches(['v', 'V']);
        meta_parts.push(format!("V{}", ver.to_uppercase()));
    }
    let meta_joined = meta_parts.join("  \u{00B7}  ");
    let sub = b.atlas.truncate_to_width(sub_px, &meta_joined, name_max_w);
    b.push_text(
        name_col_x,
        y + (26.0 * scale).round(),
        sub_px,
        &sub,
        muted_col,
        false,
    );

    // Players count column (`34 / 40`).
    let players_str = format!("{} / {}", entry.players, entry.max_players);
    let players_ext = b.atlas.measure_text(name_px, &players_str);
    let players_y = y + ((row_h - players_ext.height) * 0.5).floor();
    let players_col = if entry.is_full {
        if is_selected {
            REV_SIGNAL_AMBER_DARK
        } else {
            REV_SIGNAL_AMBER
        }
    } else {
        primary_col
    };
    b.push_text(
        (players_col_right - players_ext.width).floor(),
        players_y,
        name_px,
        &players_str,
        players_col,
        false,
    );

    // Signal bars + Ping / Transport column.
    let (ping_label, active_bars, active_col) = if entry.ping_ms > 0 {
        let (bars, col) = if entry.ping_ms <= 65 {
            (
                4,
                if is_selected {
                    REV_SIGNAL_GREEN_DARK
                } else {
                    REV_SIGNAL_GREEN
                },
            )
        } else if entry.ping_ms <= 120 {
            (
                3,
                if is_selected {
                    REV_SIGNAL_AMBER_DARK
                } else {
                    REV_SIGNAL_AMBER
                },
            )
        } else if entry.ping_ms <= 200 {
            (
                2,
                if is_selected {
                    REV_SIGNAL_AMBER_DARK
                } else {
                    REV_SIGNAL_AMBER
                },
            )
        } else {
            (
                1,
                if is_selected {
                    REV_SIGNAL_RED_DARK
                } else {
                    REV_SIGNAL_RED
                },
            )
        };
        (entry.ping_ms.to_string(), bars, col)
    } else if entry.uses_tunnel {
        (
            "TUNNEL".to_owned(),
            4,
            if is_selected {
                REV_TUNNEL_BLUE_DARK
            } else {
                REV_TUNNEL_BLUE
            },
        )
    } else {
        (
            "UDP".to_owned(),
            3,
            if is_selected {
                REV_DARK_MUTED
            } else {
                REV_TEXT_MUTED
            },
        )
    };

    let off_col = if is_selected {
        REV_BAR_OFF_DARK
    } else {
        REV_BAR_OFF
    };
    let label_px = if entry.ping_ms > 0 { name_px } else { sub_px };
    let ping_ext = b.atlas.measure_text(label_px, &ping_label);
    let ping_x = (ping_col_right - ping_ext.width).floor();
    let ping_y = y + ((row_h - ping_ext.height) * 0.5).floor();
    b.push_text(ping_x, ping_y, label_px, &ping_label, primary_col, false);

    // Draw 4 ascending signal bars immediately to the left of `ping_x`.
    let bar_w = (3.0 * scale).round().max(2.0);
    let bar_gap = (2.0 * scale).round().max(1.0);
    let bars_total_w = 4.0 * bar_w + 3.0 * bar_gap;
    let bars_x0 = (ping_col_right - (54.0 * scale).round() - bars_total_w).floor();
    let bar_base_y = y + (row_h * 0.5 + (6.5 * scale)).round();
    let heights = [4.0, 7.0, 10.0, 13.0];
    for (i, h_base) in heights.iter().enumerate() {
        let bh = (h_base * scale).round().max(2.0);
        let bx = bars_x0 + i as f32 * (bar_w + bar_gap);
        let by = bar_base_y - bh;
        let col = if i < active_bars { active_col } else { off_col };
        b.push_rect(bx, by, bar_w, bh, col);
    }
}

fn draw_play_triangle(
    b: &mut QuadBuilder<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    // Crisp right-pointing geometric triangle built from horizontal flat bars (zero missing glyph).
    let half_h = (5.0 * scale).round().max(3.0);
    let max_w = (8.0 * scale).round().max(4.0);
    let step_h = (2.0 * scale).round().max(1.0);
    let x0 = (cx - max_w * 0.45).round();
    let mut dy = -half_h;
    while dy < half_h {
        let norm = (dy.abs() / half_h).clamp(0.0, 1.0);
        let w = ((1.0 - norm * 0.85) * max_w).round().max(2.0);
        let h = step_h.min(half_h - dy).max(1.0);
        b.push_rect(x0, (cy + dy).round(), w, h, color);
        dy += step_h;
    }
}

fn layout_confirm_dialog_revamp(
    b: &mut QuadBuilder<'_>,
    dlg: &ConfirmDialog,
    vw: f32,
    vh: f32,
    scale: f32,
) -> Rect {
    let dlg_w = (460.0 * scale).round().min((vw - 32.0).max(220.0));
    let pad_x = (18.0 * scale).round();
    let pad_y = (14.0 * scale).round();
    let sep_h = (1.0 * scale).round().max(1.0);
    let accent_h = (2.0 * scale).round().max(2.0);
    let title_px = (18.0 * scale).round();
    let body_px = (14.0 * scale).round();
    let btn_h = (32.0 * scale).round();
    let header_h = (40.0 * scale).round();

    let inner_w = (dlg_w - pad_x * 2.0).max(80.0);
    let lines = b.atlas.wrap_text(body_px, &dlg.message, inner_w);
    let line_h = b.atlas.measure_text(body_px, "Ag").line_height.ceil();
    let body_h = (lines.len().max(1) as f32 * line_h) + pad_y * 2.0;
    let footer_h = btn_h + pad_y * 2.0;
    let dlg_h = header_h + sep_h + body_h + sep_h + footer_h;

    let dlg_x = ((vw - dlg_w) * 0.5).round().max(0.0);
    let dlg_y = ((vh - dlg_h) * 0.5).round().max(0.0);
    let rect = Rect::new(dlg_x, dlg_y, dlg_w, dlg_h);

    b.push_rect(rect.x, rect.y, rect.w, rect.h, REV_PANEL_BG);
    b.push_rect(rect.x, rect.y, rect.w, accent_h, REV_TOP_ACCENT);
    b.push_rect(rect.x, rect.bottom() - sep_h, rect.w, sep_h, REV_PANEL_BORDER);
    b.push_rect(rect.x, rect.y, sep_h, rect.h, REV_PANEL_BORDER);
    b.push_rect(rect.right() - sep_h, rect.y, sep_h, rect.h, REV_PANEL_BORDER);

    let title_upper = dlg.title.to_uppercase();
    let title_ext = b.atlas.measure_text(title_px, &title_upper);
    let ty = rect.y + ((header_h - title_ext.height) * 0.5).floor();
    b.push_text(rect.x + pad_x, ty, title_px, &title_upper, REV_TEXT_PRIMARY, false);

    let mut cy = rect.y + header_h;
    b.push_rect(rect.x, cy, rect.w, sep_h, REV_DIVIDER);
    cy += sep_h + pad_y;

    for line in &lines {
        b.push_text(rect.x + pad_x, cy, body_px, line, REV_TEXT_SECONDARY, false);
        cy += line_h;
    }

    let btn_sep_y = rect.bottom() - footer_h - sep_h;
    b.push_rect(rect.x, btn_sep_y, rect.w, sep_h, REV_DIVIDER);

    let gap = (12.0 * scale).round();
    let btn_w = ((inner_w - gap) * 0.5).floor();
    let btn_y = btn_sep_y + sep_h + pad_y;
    let cancel_x = rect.x + pad_x;
    let confirm_x = cancel_x + btn_w + gap;

    let cancel_bg = if !dlg.selected_confirm {
        REV_ROW_SELECTED
    } else {
        REV_SUBTLE_FILL
    };
    let confirm_bg = if dlg.selected_confirm {
        REV_ROW_SELECTED
    } else {
        REV_SUBTLE_FILL
    };

    b.push_rect(cancel_x, btn_y, btn_w, btn_h, cancel_bg);
    b.push_rect(confirm_x, btn_y, btn_w, btn_h, confirm_bg);

    let cancel_lbl = dlg.cancel_label.to_uppercase();
    let cancel_ext = b.atlas.measure_text(body_px, &cancel_lbl);
    b.push_text(
        cancel_x + ((btn_w - cancel_ext.width) * 0.5).floor(),
        btn_y + ((btn_h - cancel_ext.height) * 0.5).floor(),
        body_px,
        &cancel_lbl,
        if !dlg.selected_confirm {
            REV_DARK_TEXT
        } else {
            REV_TEXT_SECONDARY
        },
        false,
    );

    let confirm_lbl = dlg.confirm_label.to_uppercase();
    let confirm_ext = b.atlas.measure_text(body_px, &confirm_lbl);
    b.push_text(
        confirm_x + ((btn_w - confirm_ext.width) * 0.5).floor(),
        btn_y + ((btn_h - confirm_ext.height) * 0.5).floor(),
        body_px,
        &confirm_lbl,
        if dlg.selected_confirm {
            REV_DARK_TEXT
        } else {
            REV_TEXT_SECONDARY
        },
        false,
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

#[cfg(test)]
mod footer_hint_tests {
    use super::*;
    use crate::model::{MenuItem, MenuItemKind, TextInputField};

    fn editing_menu(page_id: &str) -> Menu {
        let page = MenuPage::new(
            page_id,
            "T",
            vec![MenuItem::text_input("f", "F", TextInputField::new("", 10))],
        );
        let mut menu = Menu::new(vec![page]);
        menu.open = true;
        if let Some(MenuItemKind::TextInput(f)) = menu
            .current_page_mut()
            .and_then(|p| p.items.first_mut())
            .map(|i| &mut i.kind)
        {
            f.begin_edit();
        }
        menu
    }

    #[test]
    fn chat_footer_shows_history_keys_while_typing() {
        let chat = editing_menu("chat");
        let page = chat.current_page().unwrap();
        assert_eq!(revamp_footer_hint(&chat, page), CHAT_FOOTER_HINT);
        assert!(CHAT_FOOTER_HINT.contains("UP/DOWN HISTORY"));
        let other = editing_menu("settings");
        let page = other.current_page().unwrap();
        assert!(revamp_footer_hint(&other, page).starts_with("TYPE TO EDIT"));
    }
}
