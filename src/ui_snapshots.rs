// SPDX-License-Identifier: GPL-3.0-or-later
//! Offscreen UI snapshots for design review (no game, no GPU).
//!
//! ```powershell
//! $env:MENYOO_SNAPSHOT_DIR = "C:\some\folder"
//! $env:MENYOO_SNAPSHOT_STUFF = "E:\path\to\GotTwoApples"   # optional: use that GotTwoApples.ini
//! cargo test --release --lib ui_snapshots -- --ignored --nocapture
//! ```

use crate::config::MenyooConfig;
use crate::menu::{MenyooState, SubmenuId};
use crate::postfx::PostFxParams;
use crate::render::{self, MenyooRenderer};

#[test]
#[ignore = "writes BMP snapshots; run on demand with MENYOO_SNAPSHOT_DIR"]
fn ui_snapshots() {
    let Ok(dir) = std::env::var("MENYOO_SNAPSHOT_DIR") else {
        eprintln!("MENYOO_SNAPSHOT_DIR not set; nothing written");
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();

    let _guard = crate::TEST_INPUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = MenyooState::new();
    if let Ok(stuff) = std::env::var("MENYOO_SNAPSHOT_STUFF") {
        let stuff = std::path::PathBuf::from(stuff);
        state.cfg = MenyooConfig::load(&stuff);
        state.stuff_dir = stuff;
    }
    state.open_menu();
    let mut renderer = MenyooRenderer::new();

    if let Ok(stuff) = std::env::var("MENYOO_SNAPSHOT_STUFF") {
        crate::names::reload(&std::path::PathBuf::from(stuff));
        state.wardrobe_items_catalog = crate::names::wardrobe_items();
    }
    state.wardrobe_cat_counts = crate::menu::WARDROBE_CATEGORIES
        .iter()
        .map(|c| crate::menu::wardrobe_category_items(&state.wardrobe_items_catalog, c, 0).len())
        .collect();
    state.wardrobe_cat = 9;
    state.wardrobe_cat_items = crate::menu::wardrobe_category_items(
        &state.wardrobe_items_catalog,
        &crate::menu::WARDROBE_CATEGORIES[9],
        0,
    );

    let shots: [(&str, SubmenuId, usize); 7] = [
        ("main", SubmenuId::MainMenu, 0),
        ("player", SubmenuId::PlayerOptions, 6),
        ("vehicle", SubmenuId::VehicleOptions, 2),
        ("weapons", SubmenuId::WeaponOptions, 1),
        ("wardrobe", SubmenuId::Wardrobe, 9),
        ("wardrobe_pants", SubmenuId::WardrobeCategory, 3),
        ("camera", SubmenuId::PlayerControls, 4),
    ];
    for (name, sub, op) in shots {
        state.current_sub = sub;
        state.current_op = op;
        renderer.render(&state);
        let path = dir.join(format!("{name}.bmp"));
        render::write_preview_bmp_over(&renderer.canvas, None, PostFxParams::default(), &path)
            .unwrap();
        eprintln!("wrote {}", path.display());
    }

    // Toggles switched on, an adjustable value selected, and a toast on screen.
    state.current_sub = SubmenuId::WeaponOptions;
    state.current_op = 2;
    state.push_toast(
        "Vehicle Spawned",
        "GARAGE",
        "Pegassi Zentorno delivered and warmed up.",
        std::time::Duration::from_secs(8),
        false,
    );
    renderer.render(&state);
    let path = dir.join("weapons_on.bmp");
    render::write_preview_bmp_over(&renderer.canvas, None, PostFxParams::default(), &path)
        .unwrap();
    eprintln!("wrote {}", path.display());
}
