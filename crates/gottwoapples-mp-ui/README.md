# `gottwoapples-mp-ui`

Minimal DirectX 12 overlay renderer and pure-Rust retained UI model for **GotTwoApples MP**.

## Design Summary

- **Plain visual style:** White text with a subtle 1 px shader drop-shadow and flat dark translucent rectangles — no pills, gradients, glow, rounded corners, or animations.
- **32 KiB `R8_UNORM` glyph atlas (`256 × 128`):** Baked **once** at init (`Segoe UI` at ~14 px and ~18 px via GDI on Windows; ASCII + `·` + common Latin-1, plus a `2×2` opaque white texel at `(0, 0)` for flat rectangles and advance/kerning tables).
- **64 KiB persistently mapped instance ring:** 4 frame-in-flight slots × 512 quads × 32 bytes. Instances are rebuilt and copied **only** when the UI model or swapchain resolution changes.
- **One PSO, one draw call:** `DrawInstanced(4, N, 0, 0)` (`TRIANGLESTRIP`) reading the atlas (`t0`) and structured instance buffer (`t1`). Handles SDR UNORM, SDR sRGB, scRGB FP16 HDR, and HDR10 PQ swapchain formats.
- **Zero work when idle:** Lock-free `AtomicU32` quad count and `AtomicBool` `wants_draw_flag()` allow HookHub's shared `Present` hook to bypass drawing completely (`0.000 ms`) when disconnected and the menu is closed.

## Wiring to HookHub's `Present` Callback

`GotTwoApplesMP.dll` holds a static `OverlayRenderer`, publishes `UiState` changes from its tick/input thread via `sync_state(&ui)`, and registers `wants_draw_flag()` + `record` with `gottwoapples-hookhub`:

```rust,ignore
use std::sync::{Mutex, OnceLock};

use gottwoapples_hookhub::{
    HookHub, PRESENT_PRIORITY_MP_HUD, PresentCallbacks, PresentFrameCtx,
};
use gottwoapples_mp_ui::{
    Hud, InputState, OverlayRenderer, PressTimer, UiState,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_DESCRIPTOR_HANDLE, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

static RENDERER: OnceLock<OverlayRenderer> = OnceLock::new();
static UI: OnceLock<Mutex<(UiState, PressTimer)>> = OnceLock::new();

fn renderer() -> &'static OverlayRenderer {
    RENDERER.get_or_init(OverlayRenderer::new)
}

/// Called on every Present when `wants_draw_flag()` is true, while `ctx.backbuffer`
/// is already in `D3D12_RESOURCE_STATE_RENDER_TARGET`.
unsafe extern "system" fn mp_present_record(ctx: *const PresentFrameCtx, _user_data: usize) -> u8 {
    let ctx = unsafe { &*ctx };
    if ctx.cmd_list.is_null() || ctx.backbuffer.is_null() {
        return 0;
    }
    // Borrow COM interfaces without stealing the host's refcount.
    let cmd_list = unsafe {
        std::mem::ManuallyDrop::new(ID3D12GraphicsCommandList::from_raw(ctx.cmd_list))
    };
    let backbuffer = unsafe {
        std::mem::ManuallyDrop::new(ID3D12Resource::from_raw(ctx.backbuffer))
    };
    let fmt = DXGI_FORMAT(ctx.dxgi_format as i32);

    // Either pass a host-owned RTV to `renderer().record(&cmd_list, rtv, w, h, fmt)`
    // or let `record_for_backbuffer` create a transient RTV on the renderer's internal ring:
    match renderer().record_for_backbuffer(&cmd_list, &backbuffer, ctx.width, ctx.height, fmt) {
        Ok(true) => 1,
        _ => 0,
    }
}

unsafe extern "system" fn mp_on_resize(_swapchain: *mut core::ffi::c_void, _user_data: usize) {
    renderer().on_resize();
}

pub fn register_with_hookhub(hub: &HookHub) {
    let r = renderer();
    let _token = hub.register_present(PresentCallbacks {
        priority: PRESENT_PRIORITY_MP_HUD,
        wants_draw: r.wants_draw_flag() as *const _,
        on_frame: None,
        record: mp_present_record,
        on_resize: Some(mp_on_resize),
        user_data: 0,
    });
}

/// Called from the MP input / status thread (e.g. 2 Hz HUD update + 125 Hz input poll).
pub fn tick_mp_ui(input: InputState, now_ms: u64, connected: Option<(u32, u16, u16, &str)>) {
    let lock = UI.get_or_init(|| Mutex::new((UiState::new(), PressTimer::new())));
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let (ui, timer) = &mut *guard;

    match connected {
        Some((ping, players, max, host)) => {
            ui.set_hud(Hud::connected(ping, players, max, host, "1.0.0"));
        }
        None => {
            ui.clear_hud();
        }
    }

    let _actions = timer.step_ui(input, now_ms, ui);
    // Rebuilds instances ONLY if `ui.generation()` changed; sets quad_count = 0 when idle.
    renderer().sync_state(ui);
}
```

If you already hold a `D3D12_CPU_DESCRIPTOR_HANDLE` for the swapchain backbuffer RTV, call `renderer().record(&cmd_list, rtv, width, height, format)` directly.
