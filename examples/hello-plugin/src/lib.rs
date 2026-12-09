// SPDX-License-Identifier: GPL-3.0-or-later
//! Cleanroom example native plugin (`hello_plugin.dll`) demonstrating `menyoo-plugin-sdk` v2.
//!
//! Build with `cargo build --release -p hello-plugin` and copy
//! `target/release/hello_plugin.dll` into `menyooStuff/plugins/`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use menyoo_plugin_sdk::{PluginContext, define_menyoo_plugin};

static DEMO_TOGGLE: AtomicBool = AtomicBool::new(false);
static HUD_BADGE_ON: AtomicBool = AtomicBool::new(false);
static DEMO_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static TICK_COUNTER: AtomicU32 = AtomicU32::new(0);

fn on_init(ctx: PluginContext) -> Result<(), String> {
    ctx.log_info("Hello Plugin initializing (menyoo-plugin-sdk v2)...");

    let menu = ctx
        .register_submenu(
            "Hello Plugin (SDK v2 Demo)",
            "Example native Rust plugin showcasing nested submenus, 2D HUD drawing, time/weather & live memory APIs!",
        )
        .ok_or_else(|| "Host failed to register plugin submenu".to_owned())?;

    // 1. Live memory & player state inspection action
    menu.on_action(
        "Inspect Player & Base",
        "Reads game_base, lookup_rva(\"local_player_ped\"), safe_read, local_ped & player_pos",
        move || {
            let base = ctx.game_base();
            let rva = ctx.lookup_rva("local_player_ped").unwrap_or(0);
            let ped = ctx.local_ped().unwrap_or(0);
            let probed = if base != 0 && rva != 0 {
                ctx.safe_read::<u64>(base + rva).unwrap_or(0)
            } else {
                0
            };
            let pos_str = match ctx.player_pos() {
                Some([x, y, z]) => format!("({x:.1}, {y:.1}, {z:.1})"),
                None => "(unavailable)".to_owned(),
            };
            let msg = format!(
                "Base=0x{base:X} RVA=0x{rva:X} Ped=0x{ped:X} Read=0x{probed:X} XYZ={pos_str}"
            );
            ctx.log_info(&msg);
            ctx.notify("Hello Plugin", "Live Inspector", &msg);
        },
    );

    // 2. Teleport API action (+3m upward hop)
    menu.on_action(
        "Hop Up +3m (Teleport API)",
        "Reads current player coordinates and teleports +3.0m upward via teleport_player!",
        move || {
            if let Some([x, y, z]) = ctx.player_pos() {
                let target = [x, y, z + 3.0];
                if ctx.teleport_player(target) {
                    let msg = format!("Hopped to ({:.1}, {:.1}, {:.1})!", target[0], target[1], target[2]);
                    ctx.log_info(&msg);
                    ctx.notify("Hello Plugin", "Teleport API", &msg);
                } else {
                    ctx.notify(
                        "Hello Plugin",
                        "Teleport Unavailable",
                        "Launch live gameplay with hook enabled to teleport.",
                    );
                }
            } else {
                ctx.notify(
                    "Hello Plugin",
                    "Position Unavailable",
                    "Player coordinates are not available yet.",
                );
            }
        },
    );

    // 3. Toggle with live ON/OFF state & toast feedback
    menu.on_toggle(
        "Demo Plugin Toggle",
        "Demonstrates native ON/OFF toggle callbacks in menyoo-plugin-sdk!",
        false,
        move |enabled| {
            DEMO_TOGGLE.store(enabled, Ordering::Relaxed);
            let state_lbl = if enabled { "ON" } else { "OFF" };
            let ticks = TICK_COUNTER.load(Ordering::Relaxed);
            let msg = format!("Demo Plugin Toggle -> {state_lbl} (plugin ticks: {ticks})");
            ctx.log_info(&msg);
            ctx.notify("Hello Plugin", &format!("Toggle {state_lbl}"), &msg);
        },
    );

    // 4. Slider (`0.5..=5.0`, step `0.5`) with Left/Right live stepping
    menu.on_slider(
        "Demo Scale Factor",
        "Demonstrates Left/Right native slider callbacks (0.5x - 5.0x, step 0.5)!",
        1.0,
        0.5,
        5.0,
        0.5,
        move |val| {
            DEMO_SCALE_BITS.store(val.to_bits(), Ordering::Relaxed);
            let msg = format!("Demo Scale Factor set to {val:.1}x");
            ctx.log_info(&msg);
            ctx.notify("Hello Plugin", "Slider Updated", &msg);
        },
    );

    // 5. SDK v2 Optional 2D HUD Overlay Badge toggle
    menu.on_toggle(
        "SDK v2 2D HUD Overlay Badge",
        "Draws a live custom 2D HUD rectangle & text label via draw_overlay_rect / draw_overlay_text!",
        false,
        move |enabled| {
            HUD_BADGE_ON.store(enabled, Ordering::Relaxed);
            ctx.notify(
                "Hello Plugin SDK v2",
                if enabled { "2D HUD ON" } else { "2D HUD OFF" },
                if enabled {
                    "Rendering custom 2D plugin HUD badge in top-left corner!"
                } else {
                    "Custom 2D plugin HUD badge hidden."
                },
            );
        },
    );

    // 6. SDK v2 Nested Child Submenu (`"SDK v2 Live Toys"`)
    if let Some(toys) = menu.register_child_submenu(
        "SDK v2 Live Toys",
        "Nested plugin child submenu showcasing SDK v2 time scale, world clock & weather calls!",
    ) {
        toys.on_action(
            "Cinematic Slow-Mo (0.35x)",
            "Calls SDK v2 ctx.set_time_scale(0.35) live!",
            move || {
                let _ = ctx.set_time_scale(0.35);
                ctx.notify("SDK v2 Live Toys", "Slow-Mo 0.35x", "Activated via set_time_scale!");
            },
        );
        toys.on_action(
            "Restore Normal Speed (1.00x)",
            "Calls SDK v2 ctx.set_time_scale(1.0) live!",
            move || {
                let _ = ctx.set_time_scale(1.0);
                ctx.notify("SDK v2 Live Toys", "Normal 1.00x", "Restored real-time speed!");
            },
        );
        toys.on_action(
            "Sunny Noon Preset",
            "Calls SDK v2 ctx.set_time(12, 0, 0) + ctx.set_weather(0, false)!",
            move || {
                let _ = ctx.set_time(12, 0, 0);
                let _ = ctx.set_weather(0, false);
                ctx.notify("SDK v2 Live Toys", "Sunny Noon", "World clock set to 12:00 & clear weather!");
            },
        );
    }

    ctx.log_info("Hello Plugin v2 initialized cleanly (nested submenu + 2D HUD + v2 APIs ready).");
    Ok(())
}

fn on_tick(ctx: PluginContext) {
    let ticks = TICK_COUNTER.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if HUD_BADGE_ON.load(Ordering::Relaxed) {
        ctx.draw_overlay_rect(28, 28, 320, 42, 0x0E121EE0);
        ctx.draw_overlay_rect(28, 28, 4, 42, 0x00E5FFFF);
        let label = format!("HELLO PLUGIN SDK v2  |  TICKS: {ticks}");
        ctx.draw_overlay_text(44, 40, &label, 0x00F5FFFF);
    }
}

fn on_shutdown(ctx: PluginContext) {
    DEMO_TOGGLE.store(false, Ordering::Relaxed);
    HUD_BADGE_ON.store(false, Ordering::Relaxed);
    DEMO_SCALE_BITS.store(1.0f32.to_bits(), Ordering::Relaxed);
    ctx.log_info("Hello Plugin v2 shut down cleanly.");
}

define_menyoo_plugin! {
    name: "Hello Plugin",
    version: "2.0.0",
    author: "Menyoo DX12",
    description: "Cleanroom Rust SDK v2 demo plugin (nested submenus, 2D HUD overlay, time/weather & live memory).",
    init: on_init,
    tick: Some(on_tick),
    shutdown: Some(on_shutdown),
}
