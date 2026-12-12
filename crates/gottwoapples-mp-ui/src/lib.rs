// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal D3D12 instanced overlay and pure-Rust retained UI model for GotTwoApples MP.
//!
//! - **Font ([`font`]):** 512 KiB `R8_UNORM` glyph atlas (`1024 × 512`, five size tiers) with a `2×2` white texel,
//!   ~14 px and ~18 px tiers, advance/kerning tables, and one-time GDI `Segoe UI` baking on Windows.
//! - **Model & Input ([`model`], [`input`]):** Pure-Rust retained [`Hud`], multi-page [`Menu`],
//!   scrolling server browser, text-input field, modal [`ConfirmDialog`], and deterministic [`PressTimer`].
//! - **Layout ([`layout`]):** Resolution-scaled pure-Rust pass emitting [`QuadInstance`]s.
//! - **Renderer ([`renderer`]):** Windows D3D12 single-PSO, 256 KiB persistently mapped ring,
//!   single `DrawInstanced(4, N, 0, 0)` pass with atomic zero-work bypass and SDR/sRGB/HDR support.

pub mod font;
pub mod input;
pub mod layout;
pub mod model;
pub mod nameplates;
pub mod quad;
pub mod renderer;

pub use font::{
    COMMON_LATIN1, FONT_SIZE_HUGE_PX, FONT_SIZE_LARGE_PX, FONT_SIZE_SMALL_PX,
    FONT_SIZE_XLARGE_PX, FONT_SIZE_XXLARGE_PX, FONT_TIER_COUNT, FontAtlas, FontTier,
    GlyphMetrics, ResolvedGlyph, TextExtent, TierMetrics, canonical_charset,
};
pub use input::{InputEvent, InputState, PressTimer, handle_menu_input, handle_ui_input};
pub use layout::{LayoutOutput, Rect, build_layout, effective_scale, resolution_scale};
pub use model::{
    ConfirmDialog, Hud, MAX_OFFSET_PCT, MIN_OFFSET_PCT, Menu, MenuAnchor, MenuItem,
    MenuItemKind, MenuPage, MenuPlacement, ServerEntry, TextInputField, UI_SCALE_MAX_PCT,
    UI_SCALE_MIN_PCT, UiAction, UiState,
};
pub use nameplates::{
    COLOR_NAMEPLATE, MAX_NAMEPLATE_LABEL_CHARS, MAX_NAMEPLATE_QUADS, MAX_NAMEPLATES,
    NAMEPLATE_FONT_BASE_PX, NAMEPLATE_STALE_MS, NameplateEntry, active_nameplate_count,
    build_nameplate_quads, clear_nameplates, last_viewport_size, publish_nameplates,
    truncate_nameplate_label, truncate_nameplate_label_to,
};
pub use quad::{
    ATLAS_BYTE_SIZE, ATLAS_HEIGHT, ATLAS_WIDTH, FLAG_TEXT_SHADOW, INSTANCE_RING_BYTES,
    INSTANCE_RING_SLOTS, MAX_QUADS, QuadInstance, Rgba, pack_uv_norm,
};
pub use renderer::{
    DEFAULT_SDR_WHITE_SCALE, DEFAULT_SHADOW_ALPHA, OVERLAY_SHADER_HLSL, OverlayRootConstants,
    SwapchainColorMode, classify_dxgi_format_raw, normalize_dxgi_format_raw,
};
#[cfg(windows)]
pub use renderer::{OverlayRenderer, compile_overlay_shader, normalize_rtv_format};

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_atlas_invariants(atlas: &FontAtlas) {
        assert_eq!(atlas.width(), ATLAS_WIDTH);
        assert_eq!(atlas.height(), ATLAS_HEIGHT);
        assert_eq!(atlas.pixels().len(), ATLAS_BYTE_SIZE);
        assert_eq!(ATLAS_BYTE_SIZE, 512 * 1024);

        // Verify 2×2 opaque white texel at (0, 0)..(2, 2) and 1 px transparent gutter.
        let w = atlas.width() as usize;
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(atlas.pixels()[y * w + x], 0xFF, "white texel ({x},{y})");
            }
        }
        assert_eq!(atlas.pixels()[2], 0x00, "gutter right of white block");
        assert_eq!(atlas.pixels()[2 * w], 0x00, "gutter below white block");

        // Every canonical char (ASCII + `·` + common Latin-1) must resolve at Small tier.
        for ch in canonical_charset() {
            let g = atlas
                .glyph_in_tier(FontTier::Small, ch)
                .unwrap_or_else(|| panic!("missing small glyph for U+{:04X} ({ch})", ch as u32));
            assert!(g.advance > 0.0, "non-positive advance for {ch:?}");
            if ch != ' ' {
                assert!(g.width > 0 && g.height > 0, "empty bitmap for {ch:?}");
                assert!(
                    u32::from(g.atlas_x + g.width) <= atlas.width()
                        && u32::from(g.atlas_y + g.height) <= atlas.height(),
                    "glyph {ch:?} out of atlas bounds"
                );
            }
        }

        // Every larger tier must fit the whole character set, so 1440p/4K text never falls
        // back to a stretched smaller tier.
        for tier in FontTier::ALL {
            for ch in canonical_charset() {
                assert!(
                    atlas.glyph_in_tier(tier, ch).is_some(),
                    "missing {tier:?} glyph U+{:04X} ({ch})",
                    ch as u32
                );
            }
        }

        // No two placed glyph rectangles across all tiers may overlap each other or (0..2, 0..2).
        let mut rects: Vec<(u16, u16, u16, u16)> = vec![(0, 0, 2, 2)];
        for tier in FontTier::ALL {
            for ch in canonical_charset() {
                if let Some(g) = atlas.glyph_in_tier(tier, ch)
                    && g.width > 0
                    && g.height > 0
                {
                    let r = (g.atlas_x, g.atlas_y, g.atlas_x + g.width, g.atlas_y + g.height);
                    for &(x0, y0, x1, y1) in &rects {
                        let overlaps = r.0 < x1 && r.2 > x0 && r.1 < y1 && r.3 > y0;
                        assert!(!overlaps, "atlas overlap for {tier:?} {ch:?}: {r:?} vs ({x0},{y0},{x1},{y1})");
                    }
                    rects.push(r);
                }
            }
        }
    }

    #[test]
    fn builtin_atlas_is_valid_and_non_overlapping() {
        let atlas = FontAtlas::builtin();
        assert_atlas_invariants(&atlas);
        assert!(atlas.measure_text(14.0, "46 ms · 3/8 · Host: Tide").width > 0.0);
        assert!(atlas.measure_text(18.0, "Multiplayer").width > atlas.measure_text(14.0, "Multiplayer").width);
    }

    #[cfg(windows)]
    #[test]
    fn segoe_ui_gdi_bake_fits_atlas() {
        let atlas = FontAtlas::bake_segoe_ui().expect("Segoe UI GDI bake must succeed on Windows");
        assert_atlas_invariants(&atlas);
        // Verify real non-zero antialiased alpha pixels were written beyond the white block.
        let non_zero = atlas.pixels().iter().filter(|&&b| b > 0).count();
        assert!(non_zero > 500, "expected rasterized Segoe UI coverage, got {non_zero} px");
        assert!(atlas.measure_text(14.0, "46 ms · 3/8 · Host: Tide").width > 80.0);
    }

    #[test]
    fn text_uses_the_closest_baked_size() {
        let atlas = FontAtlas::builtin();
        // 1080p sizes keep the original 14/18 px tiers.
        assert_eq!(atlas.choose_tier(12.0).0, FontTier::Small);
        assert_eq!(atlas.choose_tier(15.5).0, FontTier::Small);
        assert_eq!(atlas.choose_tier(18.0).0, FontTier::Large);
        // 1440p (x1.33) and 4K (x2) body text use their own tiers instead of a stretched 18 px.
        assert_eq!(atlas.choose_tier((15.5f32 * 1.333).round()).0, FontTier::XLarge);
        assert_eq!(atlas.choose_tier(31.0).0, FontTier::XXLarge);
        assert_eq!(atlas.choose_tier(36.0).0, FontTier::XXLarge);
        assert_eq!(atlas.choose_tier(54.0).0, FontTier::Huge);
        // The stretch factor stays close to 1 across the whole range.
        for px in [11.0f32, 14.0, 16.0, 19.0, 21.0, 24.0, 28.0, 31.0, 36.0, 40.0, 48.0] {
            let (_, k) = atlas.choose_tier(px);
            assert!((0.75..=1.2).contains(&k), "{px} px drawn at x{k}");
        }
        // Text width grows in proportion to the requested size whichever tier is used.
        let w14 = atlas.measure_text(14.0, "Multiplayer Settings").width;
        let w28 = atlas.measure_text(28.0, "Multiplayer Settings").width;
        assert!((w28 / w14 - 2.0).abs() < 0.2, "14 px {w14} vs 28 px {w28}");
    }

    #[test]
    fn text_measuring_kerning_wrapping_and_truncation() {
        let atlas = FontAtlas::builtin();
        assert_eq!(atlas.measure_text(14.0, "").width, 0.0);

        let w_short = atlas.measure_text(14.0, "MP").width;
        let w_long = atlas.measure_text(14.0, "MP 1.0.0").width;
        assert!(w_long > w_short);

        // Kerning pair ("AV") must be tighter than unkerned sum of individual widths.
        let w_a = atlas.measure_text(14.0, "A").width;
        let w_v = atlas.measure_text(14.0, "V").width;
        let w_av = atlas.measure_text(14.0, "AV").width;
        assert!(w_av < w_a + w_v, "expected negative kerning for AV: {w_av} vs {}", w_a + w_v);

        // Word wrap splits the privacy warning cleanly within a narrow column.
        let msg = "Your IP address will be visible to everyone in the server browser.";
        let lines = atlas.wrap_text(14.0, msg, 180.0);
        assert!(lines.len() >= 2, "expected multi-line wrap, got {lines:?}");
        for line in &lines {
            assert!(
                atlas.measure_text(14.0, line).width <= 180.5,
                "wrapped line too wide: {line:?}"
            );
        }

        // Truncation appends ellipsis and fits within limit.
        let trunc = atlas.truncate_to_width(14.0, "Very Long Server Name That Should Truncate", 100.0);
        assert!(trunc.ends_with("..."));
        assert!(atlas.measure_text(14.0, &trunc).width <= 100.5);
    }

    #[test]
    fn layout_empty_and_hidden_produces_zero_quads() {
        let atlas = FontAtlas::builtin();
        let mut state = UiState::new();
        assert!(!state.is_visible());
        assert!(build_layout(&state, &atlas, 1920, 1080).quads.is_empty());

        state.set_hud(Hud::connected(46, 3, 8, "Tide", "1.0.0"));
        state.set_hud_visible(false);
        assert!(!state.is_visible());
        assert!(build_layout(&state, &atlas, 1920, 1080).quads.is_empty());

        // Zero viewport also produces 0 quads safely.
        state.set_hud_visible(true);
        assert!(build_layout(&state, &atlas, 0, 1080).quads.is_empty());
    }

    #[test]
    fn layout_hud_positions_across_1080p_1440p_4k_and_right_alignment() {
        let atlas = FontAtlas::builtin();
        let mut state = UiState::new();
        state.set_hud(Hud::connected(46, 3, 8, "Tide", "1.0.0"));
        assert_eq!(state.hud.top_left, "46 ms · 3/8 · Host: Tide");
        assert_eq!(state.hud.bottom_right, "MP 1.0.0");

        let cases = [
            (1920u32, 1080u32, 1.0f32, 14.0f32, 12.0f32),
            (2560, 1440, 2560.0 / 1920.0, 19.0, 16.0),
            (3840, 2160, 2.0, 28.0, 24.0),
        ];

        let mut prev_tl_w = 0.0f32;
        for (vw, vh, expected_scale, exp_x, exp_y) in cases {
            let out = build_layout(&state, &atlas, vw, vh);
            assert!((out.scale - expected_scale).abs() < 1e-3);
            assert!(!out.quads.is_empty());

            // HUD-only must contain ONLY shadowed text quads (zero background rectangles/pills).
            assert!(
                out.quads.iter().all(QuadInstance::is_shadowed_text),
                "HUD-only must not emit background rects"
            );

            let tl = out.hud_top_left.expect("top_left bounds");
            assert_eq!(tl.x, exp_x, "top_left x at {vw}x{vh}");
            assert_eq!(tl.y, exp_y, "top_left y at {vw}x{vh}");
            assert!(tl.w > prev_tl_w, "top_left text should scale up with resolution");
            prev_tl_w = tl.w;

            let br = out.hud_bottom_right.expect("bottom_right bounds");
            let expected_margin_x = (14.0 * expected_scale).round();
            assert!(
                (br.right() - (vw as f32 - expected_margin_x)).abs() <= 1.5,
                "bottom_right not right-aligned at {vw}x{vh}: right={} vs target={}",
                br.right(),
                vw as f32 - expected_margin_x
            );
            assert!(br.bottom() <= vh as f32, "bottom_right clipped vertically at {vw}x{vh}");
            assert!(br.y > vh as f32 * 0.92, "bottom_right should be near bottom edge");

            // Every emitted quad must stay within the viewport.
            for q in &out.quads {
                assert!(q.pos_px[0] >= 0.0 && q.pos_px[0] + q.size_px[0] <= vw as f32 + 2.0);
                assert!(q.pos_px[1] >= 0.0 && q.pos_px[1] + q.size_px[1] <= vh as f32 + 2.0);
            }
        }
    }

    #[test]
    fn layout_menu_and_centered_confirm_dialog_and_max_quad_cap() {
        let atlas = FontAtlas::builtin();
        let mut state = UiState::new();
        state.menu.open_menu();

        let out_1080 = build_layout(&state, &atlas, 1920, 1080);
        let out_4k = build_layout(&state, &atlas, 3840, 2160);
        let p1080 = out_1080.menu_panel.expect("menu panel at 1080p");
        let p4k = out_4k.menu_panel.expect("menu panel at 4K");
        assert!((p4k.w / p1080.w - 2.0).abs() < 0.05);
        assert!((p4k.h / p1080.h - 2.0).abs() < 0.05);

        // The UI Scale setting multiplies on top of the resolution scale.
        let mut bigger = state.clone();
        assert!(bigger.set_ui_scale_pct(150));
        assert!(bigger.generation() != state.generation(), "scale change must redraw");
        let p150 = build_layout(&bigger, &atlas, 1920, 1080).menu_panel.expect("panel at 150%");
        assert!((p150.w / p1080.w - 1.5).abs() < 0.05, "{} vs {}", p150.w, p1080.w);
        assert!(!bigger.set_ui_scale_pct(150), "same value is not a change");
        bigger.set_ui_scale_pct(10);
        assert_eq!(bigger.ui_scale_pct(), UI_SCALE_MIN_PCT);
        bigger.set_ui_scale_pct(999);
        assert_eq!(bigger.ui_scale_pct(), UI_SCALE_MAX_PCT);
        assert!((effective_scale(2160, 0.5) - 1.0).abs() < 1e-6, "4K at 50% = 1080p size");

        // Must contain both flat rects (flags == 0, white_uv) and menu glyphs.
        let rect_count = out_1080
            .quads
            .iter()
            .filter(|q| !q.is_shadowed_text() && q.uv_min == atlas.white_uv())
            .count();
        let text_count = out_1080
            .quads
            .iter()
            .filter(|q| q.uv_min != atlas.white_uv())
            .count();
        assert!(rect_count >= 4, "expected bg + separators + highlight bar, got {rect_count}");
        assert!(text_count > 20, "expected menu glyphs, got {text_count}");

        // Modal confirm dialog must be centered across resolutions.
        state.menu.show_confirm(ConfirmDialog::public_server_warning());
        for (vw, vh) in [(1920, 1080), (2560, 1440), (3840, 2160)] {
            let out = build_layout(&state, &atlas, vw, vh);
            let dlg = out.confirm_panel.expect("confirm panel");
            let cx = dlg.x + dlg.w * 0.5;
            let cy = dlg.y + dlg.h * 0.5;
            assert!((cx - vw as f32 * 0.5).abs() <= 1.5, "confirm not X-centered at {vw}x{vh}");
            assert!((cy - vh as f32 * 0.5).abs() <= 1.5, "confirm not Y-centered at {vw}x{vh}");
        }

        // Massive server list stays safely within MAX_QUADS (2048).
        state.menu.confirm_dialog = None;
        let many: Vec<ServerEntry> = (0..40)
            .map(|i| ServerEntry::new(format!("Los Santos Server #{i:02} Free Roam"), "1.2.3.4:7777", 4, 8, 35 + i))
            .collect();
        state.menu.set_servers(many);
        state.menu.push_page("browser");
        let out_big = build_layout(&state, &atlas, 1920, 1080);
        assert!(out_big.quads.len() <= MAX_QUADS);
    }

    #[test]
    fn press_timer_edge_and_630ms_55ms_repeat_cadence() {
        let mut timer = PressTimer::new();

        // While closed, directional holds produce nothing; open edge emits ToggleOpen once.
        let closed_hold = InputState { down: true, ..Default::default() };
        assert!(timer.step(closed_hold, false, 0).is_empty());
        assert!(timer.step(closed_hold, false, 1000).is_empty());

        let open_tap = InputState { open: true, ..Default::default() };
        assert_eq!(timer.step(open_tap, false, 1100), vec![InputEvent::ToggleOpen]);
        assert!(timer.step(open_tap, true, 1120).is_empty());

        // Tap Down at t=2000 -> fires once immediately.
        let down = InputState { down: true, ..Default::default() };
        assert_eq!(timer.step(down, true, 2000), vec![InputEvent::Down]);

        // Held at 2500 (< 630 ms) -> no repeat yet.
        assert!(timer.step(down, true, 2500).is_empty());
        assert!(timer.step(down, true, 2629).is_empty());

        // At 2630 ms (exactly +630 ms) -> first repeat fires.
        assert_eq!(timer.step(down, true, 2630), vec![InputEvent::Down]);
        // 54 ms later -> not yet.
        assert!(timer.step(down, true, 2684).is_empty());
        // 55 ms later -> second repeat fires.
        assert_eq!(timer.step(down, true, 2685), vec![InputEvent::Down]);
        // Another 55 ms -> third repeat.
        assert_eq!(timer.step(down, true, 2740), vec![InputEvent::Down]);

        // Release clears hold; pressing again resets delay.
        assert!(timer.step(InputState::default(), true, 2760).is_empty());
        assert_eq!(timer.step(down, true, 2800), vec![InputEvent::Down]);
        assert!(timer.step(down, true, 3000).is_empty());
    }

    #[test]
    fn menu_navigation_toggles_submenus_and_scrolling_server_browser() {
        let mut ui = UiState::new();
        let g0 = ui.generation();

        // Open menu.
        assert_eq!(handle_ui_input(&mut ui, InputEvent::ToggleOpen), Some(UiAction::Opened));
        assert!(ui.menu.is_open());
        assert!(ui.generation() > g0);

        // Root has 5 items; Leave is disabled while disconnected so Down wraps over first 4 items.
        assert_eq!(ui.menu.current_page().unwrap().selected_item().unwrap().id, "server_browser");
        handle_ui_input(&mut ui, InputEvent::Up);
        assert_eq!(ui.menu.current_page().unwrap().selected_item().unwrap().id, "settings");
        handle_ui_input(&mut ui, InputEvent::Down);
        assert_eq!(ui.menu.current_page().unwrap().selected_item().unwrap().id, "server_browser");

        // Enable Leave when connected.
        ui.menu.set_connected(true);
        handle_ui_input(&mut ui, InputEvent::Up);
        assert_eq!(ui.menu.current_page().unwrap().selected_item().unwrap().id, "leave");
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Select),
            Some(UiAction::Triggered("leave".into()))
        );

        // Enter Settings and test toggle + choice.
        handle_ui_input(&mut ui, InputEvent::Up);
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Select),
            Some(UiAction::PageChanged("settings".into()))
        );
        handle_ui_input(&mut ui, InputEvent::Down); // settings_show_hud (initially On)
        assert_eq!(
            ui.menu.current_page().unwrap().selected_item().unwrap().right_text().as_deref(),
            Some("On")
        );
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Right),
            Some(UiAction::ToggleChanged {
                id: "settings_show_hud".into(),
                value: false,
            })
        );
        assert_eq!(
            ui.menu.current_page().unwrap().selected_item().unwrap().right_text().as_deref(),
            Some("Off")
        );

        handle_ui_input(&mut ui, InputEvent::Down); // settings_toggle_key (F11 / F3)
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Right),
            Some(UiAction::ChoiceChanged {
                id: "settings_toggle_key".into(),
                index: 1,
                value: "F3".into(),
            })
        );

        // Back pops to root.
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Back),
            Some(UiAction::PageChanged("root".into()))
        );

        // Populate 15 servers and verify scrolling window.
        let servers: Vec<ServerEntry> = (0..15)
            .map(|i| ServerEntry::new(format!("Server {i}"), format!("10.0.0.{i}:7777"), 2, 8, 20 + i))
            .collect();
        ui.menu.set_servers(servers);
        // Move back to Server Browser and open it.
        ui.menu.current_page_mut().unwrap().selected = 0;
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Select),
            Some(UiAction::PageChanged("browser".into()))
        );
        let max_vis = ui.menu.current_page().unwrap().max_visible_rows;
        assert_eq!(ui.menu.current_page().unwrap().scroll_offset, 0);

        // Scroll past the visible window.
        for _ in 0..(max_vis + 3) {
            handle_ui_input(&mut ui, InputEvent::Down);
        }
        let page = ui.menu.current_page().unwrap();
        assert_eq!(page.selected, max_vis + 3);
        assert!(page.scroll_offset > 0);
        assert!(page.visible_range().contains(&page.selected));

        // Selecting the highlighted server emits ServerSelected with the right entry.
        let expected_name = format!("Server {}", max_vis + 2);
        match handle_ui_input(&mut ui, InputEvent::Select) {
            Some(UiAction::ServerSelected(s)) => assert_eq!(s.name, expected_name),
            other => panic!("expected ServerSelected, got {other:?}"),
        }

        // Scroll back to top and verify scroll_offset returns to 0.
        for _ in 0..(max_vis + 3) {
            handle_ui_input(&mut ui, InputEvent::Up);
        }
        assert_eq!(ui.menu.current_page().unwrap().scroll_offset, 0);
    }

    #[test]
    fn text_input_typing_cursor_paste_cancel_and_submit() {
        let mut ui = UiState::new();
        ui.menu.open_menu();
        assert!(ui.menu.push_page("join"));

        // Direct paste while field is selected (not yet editing) works too.
        handle_ui_input(
            &mut ui,
            InputEvent::Paste("  https://demo.trycloudflare.com\r\n".into()),
        );
        assert_eq!(
            match &ui.menu.current_page().unwrap().selected_item().unwrap().kind {
                MenuItemKind::TextInput(f) => f.value.as_str(),
                _ => panic!("expected text input"),
            },
            "https://demo.trycloudflare.com"
        );

        // Enter edit mode, modify, then cancel with Back -> restores previous value.
        handle_ui_input(&mut ui, InputEvent::Select);
        assert!(ui.is_typing_text());
        handle_ui_input(&mut ui, InputEvent::Backspace);
        handle_ui_input(&mut ui, InputEvent::Char('!'));
        handle_ui_input(&mut ui, InputEvent::Back);
        assert!(!ui.is_typing_text());
        assert_eq!(
            match &ui.menu.current_page().unwrap().selected_item().unwrap().kind {
                MenuItemKind::TextInput(f) => f.value.as_str(),
                _ => panic!("expected text input"),
            },
            "https://demo.trycloudflare.com"
        );

        // Edit with Home / Right / Delete / Char / Paste and commit with Select.
        handle_ui_input(&mut ui, InputEvent::Select);
        handle_ui_input(&mut ui, InputEvent::Home);
        handle_ui_input(&mut ui, InputEvent::Delete); // removes 'h'
        handle_ui_input(&mut ui, InputEvent::Char('H'));
        handle_ui_input(&mut ui, InputEvent::End);
        handle_ui_input(&mut ui, InputEvent::Paste(":443".into()));
        let action = handle_ui_input(&mut ui, InputEvent::Select);
        assert!(!ui.is_typing_text());
        assert_eq!(
            action,
            Some(UiAction::TextSubmitted {
                id: "join_address".into(),
                value: "Https://demo.trycloudflare.com:443".into(),
            })
        );
    }

    #[test]
    fn confirm_dialog_intercepts_input_and_emits_confirmed_or_cancelled() {
        let mut ui = UiState::new();
        ui.menu.open_menu();
        let initial_sel = ui.menu.current_page().unwrap().selected;

        ui.menu.show_confirm(ConfirmDialog::public_server_warning());
        // Defaults safely to Cancel.
        assert!(!ui.menu.confirm_dialog.as_ref().unwrap().selected_confirm);

        // Down switches dialog button rather than moving underlying menu selection.
        handle_ui_input(&mut ui, InputEvent::Down);
        assert!(ui.menu.confirm_dialog.as_ref().unwrap().selected_confirm);
        assert_eq!(ui.menu.current_page().unwrap().selected, initial_sel);

        // Select confirms and closes the modal dialog.
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Select),
            Some(UiAction::Confirmed("confirm_public_host".into()))
        );
        assert!(ui.menu.confirm_dialog.is_none());

        // Re-open and cancel via Back.
        ui.menu.show_confirm(ConfirmDialog::public_server_warning());
        assert_eq!(
            handle_ui_input(&mut ui, InputEvent::Back),
            Some(UiAction::Cancelled("confirm_public_host".into()))
        );
        assert!(ui.menu.confirm_dialog.is_none());
    }

    #[test]
    fn text_input_utf8_cursor_max_len_and_layout_cursor_quad() {
        let mut field = TextInputField::new("Address", 10);
        field.begin_edit();
        assert!(field.paste("café·1234567890"));
        assert_eq!(field.char_len(), 10);
        assert_eq!(field.value, "café·12345");
        assert!(field.move_left());
        assert!(field.backspace()); // removes '4'
        assert_eq!(field.value, "café·1235");

        // Layout with active text input emits input box + cursor quad cleanly.
        let atlas = FontAtlas::builtin();
        let mut ui = UiState::new();
        ui.menu.open_menu();
        ui.menu.push_page("join");
        let before_edit = build_layout(&ui, &atlas, 1920, 1080);
        handle_ui_input(&mut ui, InputEvent::Select); // enters editing mode
        let while_editing = build_layout(&ui, &atlas, 1920, 1080);
        let white_uv = atlas.white_uv();
        let rects_before = before_edit
            .quads
            .iter()
            .filter(|q| q.uv_min == white_uv && !q.is_shadowed_text())
            .count();
        let rects_editing = while_editing
            .quads
            .iter()
            .filter(|q| q.uv_min == white_uv && !q.is_shadowed_text())
            .count();
        // Editing adds the 1px underline accent + 1px cursor bar rects.
        assert_eq!(rects_editing, rects_before + 2);
    }

    #[test]
    fn ui_state_generation_only_changes_on_actual_mutations() {
        let mut ui = UiState::new();
        let g0 = ui.generation();
        let hud = Hud::connected(46, 3, 8, "Tide", "1.0.0");
        assert!(ui.set_hud(hud.clone()));
        let g1 = ui.generation();
        assert!(g1 > g0);
        // Setting identical HUD must not bump generation (keeps GPU upload at 0 B/frame).
        assert!(!ui.set_hud(hud));
        assert_eq!(ui.generation(), g1);

        // PressTimer::step_ui drives open + navigation end-to-end.
        let mut timer = PressTimer::new();
        let acts = timer.step_ui(InputState { open: true, ..Default::default() }, 100, &mut ui);
        assert_eq!(acts, vec![UiAction::Opened]);
        assert!(ui.generation() > g1);
    }

    #[test]
    fn swapchain_format_normalization_and_hdr_srgb_classification() {
        use renderer::*;

        assert_eq!(normalize_dxgi_format_raw(DXGI_FMT_R8G8B8A8_TYPELESS), DXGI_FMT_R8G8B8A8_UNORM);
        assert_eq!(normalize_dxgi_format_raw(DXGI_FMT_B8G8R8A8_TYPELESS), DXGI_FMT_B8G8R8A8_UNORM);
        assert_eq!(normalize_dxgi_format_raw(DXGI_FMT_R10G10B10A2_TYPELESS), DXGI_FMT_R10G10B10A2_UNORM);
        assert_eq!(normalize_dxgi_format_raw(DXGI_FMT_R16G16B16A16_TYPELESS), DXGI_FMT_R16G16B16A16_FLOAT);

        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_B8G8R8A8_UNORM), SwapchainColorMode::SdrUnorm);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R8G8B8A8_TYPELESS), SwapchainColorMode::SdrUnorm);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R8G8B8A8_UNORM_SRGB), SwapchainColorMode::SdrSrgb);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_B8G8R8A8_UNORM_SRGB), SwapchainColorMode::SdrSrgb);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R16G16B16A16_FLOAT), SwapchainColorMode::ScRgbHdr);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R16G16B16A16_TYPELESS), SwapchainColorMode::ScRgbHdr);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R10G10B10A2_UNORM), SwapchainColorMode::Hdr10Pq);
        assert_eq!(classify_dxgi_format_raw(DXGI_FMT_R10G10B10A2_TYPELESS), SwapchainColorMode::Hdr10Pq);
    }

    #[cfg(windows)]
    #[test]
    fn hlsl_shaders_compile_and_renderer_zero_work_bypass() {
        use std::sync::atomic::Ordering;
        use windows::core::s;

        let vs = compile_overlay_shader(s!("VSMain"), s!("vs_5_0")).expect("VSMain HLSL compile");
        let ps = compile_overlay_shader(s!("PSMain"), s!("ps_5_0")).expect("PSMain HLSL compile");
        assert!(unsafe { vs.GetBufferSize() } > 0);
        assert!(unsafe { ps.GetBufferSize() } > 0);

        let renderer = OverlayRenderer::with_atlas(FontAtlas::builtin());
        assert_eq!(renderer.quad_count(), 0);
        assert!(!renderer.wants_draw_flag().load(Ordering::Acquire));

        let mut state = UiState::new();
        renderer.sync_state(&state);
        assert_eq!(renderer.quad_count(), 0);
        assert!(!renderer.wants_draw_flag().load(Ordering::Acquire));

        state.set_hud(Hud::connected(46, 3, 8, "Tide", "1.0.0"));
        renderer.sync_state(&state);
        assert!(renderer.quad_count() > 10);
        assert!(renderer.wants_draw_flag().load(Ordering::Acquire));

        state.clear_hud();
        renderer.sync_state(&state);
        assert_eq!(renderer.quad_count(), 0);
        assert!(!renderer.wants_draw_flag().load(Ordering::Acquire));

        // Publishing nameplates flips `wants_draw` even when HUD/menu are hidden, and clearing
        // restores the 0.000 ms zero-work idle bypass immediately.
        publish_nameplates(&[NameplateEntry {
            label: "Alex".into(),
            x_by_aspect: 0.0,
            ndc_y: 0.0,
            dist_m: 15.0,
        }]);
        assert!(renderer.wants_draw_flag().load(Ordering::Acquire));
        clear_nameplates();
        assert!(!renderer.wants_draw_flag().load(Ordering::Acquire));
    }

    #[test]
    fn revamp_server_browser_renders_table_inverted_selection_and_scales_cleanly() {
        assert_eq!(MAX_QUADS, 2048);
        assert_eq!(INSTANCE_RING_BYTES, 262_144);

        let atlas = FontAtlas::builtin();
        let mut ui = UiState::new();
        ui.set_menu_placement(MenuPlacement::new(MenuAnchor::Center, 0, 0));
        ui.menu.open_menu();

        let servers = vec![
            ServerEntry::new("Miami Vice Free Roam", "https://miami.trycloudflare.com", 12, 32, 38)
                .with_host_name("Tide")
                .with_region("US-East")
                .with_uses_tunnel(true),
            ServerEntry::new("Direct Ocean Beach", "203.0.113.5:27460", 6, 8, 118)
                .with_host_name("Alex")
                .with_uses_tunnel(false),
            ServerEntry::new("Full Session", "198.51.100.2:27460", 8, 8, 220)
                .with_host_name("Bob")
                .with_is_full(true),
            ServerEntry::new("Tunnel No Ping", "https://nop.trycloudflare.com", 3, 16, 0)
                .with_host_name("Sam")
                .with_uses_tunnel(true),
        ];
        ui.menu.set_servers(servers);
        assert!(ui.menu.push_page("browser"));
        // Select the first server row (below Refresh).
        ui.menu.current_page_mut().unwrap().selected = 1;

        let out_1080 = build_layout(&ui, &atlas, 1920, 1080);
        let out_4k = build_layout(&ui, &atlas, 3840, 2160);
        let p1080 = out_1080.menu_panel.expect("revamp browser panel 1080p");
        let p4k = out_4k.menu_panel.expect("revamp browser panel 4k");
        assert!(p1080.w >= 700.0, "expected wide revamp table, got {}", p1080.w);
        assert!((p4k.w / p1080.w - 2.0).abs() < 0.05);
        assert!(out_1080.quads.len() <= MAX_QUADS);
        assert!(out_4k.quads.len() <= MAX_QUADS);

        // Inverted selection bar fill should be present, plus crisp unshadowed glyphs.
        let white_uv = atlas.white_uv();
        let has_inverted_sel_bar = out_1080.quads.iter().any(|q| {
            q.uv_min == white_uv
                && !q.is_shadowed_text()
                && Rgba::from_u32(q.rgba) == Rgba::new(242, 245, 248, 248)
        });
        assert!(has_inverted_sel_bar, "expected inverted white selection row");

        let has_unshadowed_glyphs = out_1080
            .quads
            .iter()
            .any(|q| q.uv_min != white_uv && !q.is_shadowed_text());
        assert!(has_unshadowed_glyphs, "revamp should emit crisp unshadowed text");

        // Text input editing in Revamp preserves the exact +2 rects (underline + cursor).
        ui.menu.push_page("join");
        let before_edit = build_layout(&ui, &atlas, 1920, 1080);
        handle_ui_input(&mut ui, InputEvent::Select);
        let while_editing = build_layout(&ui, &atlas, 1920, 1080);
        let rects_before = before_edit
            .quads
            .iter()
            .filter(|q| q.uv_min == white_uv && !q.is_shadowed_text())
            .count();
        let rects_editing = while_editing
            .quads
            .iter()
            .filter(|q| q.uv_min == white_uv && !q.is_shadowed_text())
            .count();
        assert_eq!(rects_editing, rects_before + 2);
    }

    #[test]
    fn menu_placement_anchors_offsets_clamp_inside_viewports_and_chat_stays_on_screen() {
        let atlas = FontAtlas::builtin();
        let mut ui = UiState::new();
        ui.menu.open_menu();
        ui.set_hud(
            Hud::connected(32, 4, 8, "Tide", "1.0.1")
                .with_chat(vec!["Alex: Heading to Ocean View".into(), "Tide: Omw".into()]),
        );

        for (vw, vh) in [
            (1280u32, 720u32),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
            (3440, 1440),
        ] {
            for anchor in MenuAnchor::ALL {
                for (ox, oy) in [(0i8, 0i8), (-40, -40), (40, 40)] {
                    ui.set_menu_placement(MenuPlacement::new(anchor, ox, oy));
                    let out = build_layout(&ui, &atlas, vw, vh);
                    assert!(!out.quads.is_empty());
                    let p = out.menu_panel.expect("menu panel");
                    assert!(p.x >= 0.0 && p.right() <= vw as f32 + 1.0, "{anchor:?} ({ox},{oy}) @ {vw}x{vh}");
                    assert!(p.y >= 0.0 && p.bottom() <= vh as f32 + 1.0, "{anchor:?} ({ox},{oy}) @ {vw}x{vh}");
                    for q in &out.quads {
                        assert!(
                            q.pos_px[0] >= -1.0 && q.pos_px[0] + q.size_px[0] <= vw as f32 + 2.0,
                            "quad X out of bounds for {anchor:?} @ {vw}x{vh}: {:?}",
                            q.pos_px
                        );
                        assert!(
                            q.pos_px[1] >= -1.0 && q.pos_px[1] + q.size_px[1] <= vh as f32 + 2.0,
                            "quad Y out of bounds for {anchor:?} @ {vw}x{vh}: {:?}",
                            q.pos_px
                        );
                    }
                }
            }
        }

        // Verify relative ordering between Left, Center, Right and Top, Center, Bottom at 1080p.
        ui.set_menu_placement(MenuPlacement::new(MenuAnchor::TopLeft, 0, 0));
        let tl = build_layout(&ui, &atlas, 1920, 1080).menu_panel.unwrap();
        ui.set_menu_placement(MenuPlacement::new(MenuAnchor::Center, 0, 0));
        let ctr = build_layout(&ui, &atlas, 1920, 1080).menu_panel.unwrap();
        ui.set_menu_placement(MenuPlacement::new(MenuAnchor::BottomRight, 0, 0));
        let br = build_layout(&ui, &atlas, 1920, 1080).menu_panel.unwrap();
        assert!(tl.x < ctr.x && ctr.x < br.x);
        assert!(tl.y < ctr.y && ctr.y < br.y);
    }

    #[test]
    fn chat_background_toggle_renders_dark_grey_translucent_box_or_plain_text() {
        let atlas = FontAtlas::builtin();
        let white_uv = atlas.white_uv();
        let lines = vec![
            "[MP] Available commands:".to_owned(),
            "[MP] /help — List all available chat commands".to_owned(),
            "Tide: Meet at Ocean View".to_owned(),
        ];

        // 1. Default `chat_background = true`: emits dark-grey translucent backdrop + 4 border rects.
        let mut ui = UiState::new();
        ui.set_hud(Hud::connected(28, 2, 8, "Tide", "1.0.1").with_chat(lines.clone()));
        let out_bg = build_layout(&ui, &atlas, 1920, 1080);
        let chat_rect = out_bg.hud_chat.expect("hud_chat rect");
        assert!(chat_rect.w >= 260.0 && chat_rect.h > 50.0);

        let bg_rects: Vec<&QuadInstance> = out_bg
            .quads
            .iter()
            .filter(|q| q.uv_min == white_uv && !q.is_shadowed_text())
            .collect();
        assert_eq!(bg_rects.len(), 5, "expected 1 dark-grey backdrop + 4 border rects");
        assert!(
            bg_rects
                .iter()
                .any(|q| Rgba::from_u32(q.rgba) == Rgba::new(38, 42, 48, 172)),
            "expected dark-grey translucent backdrop Rgba(38, 42, 48, 172)"
        );
        // System `[MP]` lines get distinct sky-blue highlight color.
        assert!(
            out_bg
                .quads
                .iter()
                .any(|q| q.uv_min != white_uv && Rgba::from_u32(q.rgba) == Rgba::new(168, 214, 255, 248)),
            "expected distinct system message color"
        );

        // 2. `chat_background = false`: zero background rects, shadowed text only.
        ui.set_hud(
            Hud::connected(28, 2, 8, "Tide", "1.0.1")
                .with_chat(lines)
                .with_chat_background(false),
        );
        let out_no_bg = build_layout(&ui, &atlas, 1920, 1080);
        assert!(out_no_bg.hud_chat.is_some());
        assert!(
            out_no_bg
                .quads
                .iter()
                .all(|q| q.uv_min != white_uv && q.is_shadowed_text()),
            "chat_background = false must emit zero background rects"
        );
    }
}
