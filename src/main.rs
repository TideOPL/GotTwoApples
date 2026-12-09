// SPDX-License-Identifier: GPL-3.0-or-later
//! Standalone interactive Win32 preview window for `menyoo-dx12`.
//!
//! Run `cargo run --release` (or `menyoo-preview.exe`) to test every submenu,
//! theme, floating 320x180 Studio Preview PNG card, hotkey, and procedural UI
//! sound cue directly on desktop without attaching to a host game.

fn main() {
    menyoo_dx12::run_preview_window();
}
