// SPDX-License-Identifier: GPL-3.0-or-later
//! Generic DX12 host bridge for FPS/frametime telemetry.
//!
//! Host DX12 applications or overlay injectors push live frame telemetry once per frame
//! via [`update_perf`].

use std::sync::Mutex;

/// Snapshot of live host render telemetry displayed in the top-right HUD and Tools submenu.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostPerfSnapshot {
    pub fps: f32,
    pub frame_ms: f32,
    pub gpu_ms: f32,
    pub draws: u32,
    pub card_busy_pct: f32,
    pub vram_used_mb: u32,
    pub vram_budget_mb: u32,
    pub ram_ws_mb: u32,
    pub tex_uploaded_mb: u32,
}

static PERF: Mutex<HostPerfSnapshot> = Mutex::new(HostPerfSnapshot {
    fps: 0.0,
    frame_ms: 0.0,
    gpu_ms: 0.0,
    draws: 0,
    card_busy_pct: 0.0,
    vram_used_mb: 0,
    vram_budget_mb: 0,
    ram_ws_mb: 0,
    tex_uploaded_mb: 0,
});

/// Updates live host frame telemetry consumed by the GotTwoApples HUD and Engine Tools page.
pub fn update_perf(snapshot: HostPerfSnapshot) {
    if let Ok(mut g) = PERF.lock() {
        *g = snapshot;
    }
}

/// Reads the most recent host frame telemetry snapshot.
pub fn latest_perf() -> HostPerfSnapshot {
    PERF.lock().map(|g| *g).unwrap_or_default()
}
