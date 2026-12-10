// SPDX-License-Identifier: GPL-3.0-or-later
//! GotTwoApples — Universal DirectX 12 Overlay (integrated into DX12 Host).
//!
//! Opt-in behind `MENYOO_DX12=1` (default OFF so automated A/B benchmarks
//! remain 100% untouched). Provides:
//! - Pixel-faithful GotTwoApples UI (`Menu.cpp` geometry, gradients, rank-globe
//!   ON/OFF orbs, Pricedown outlined titlebox, animated `MP_MENU_GLARE`,
//!   `"REVAMPED FOR DirectX 12"` ribbon, 16 themes, colour swatch previews,
//!   bottom-left overlay feed toasts, and bottom-right instructional buttons).
//! - Authentic polyphonic frontend audio (`FocusIn`, `NAV_UP_DOWN`,
//!   `NAV_LEFT_RIGHT`, `SELECT`, `BACK`, `Text_Arrive_Tone`, `ERROR`) + drop-in
//!   custom `GotTwoApples/Sounds/*.wav` support.
//! - Authentic keyboard (`F8`, Arrows/Numpad, Enter, Backspace) + Gamepad
//!   Controller (`RB + D-Pad Left`, D-Pad, A, B) controls with exact 630 ms
//!   `MenuPressTimer` hold-repeat and real `Menu::DisableControls()` suppression.
//! - DirectX 12 overlay features: Vision Hax screen filters and an FPS cap.

pub mod config;
pub mod discord;
pub mod freecam;
pub mod coop;
pub mod d3d12_quad;
pub mod gpu;
pub mod hook;
pub mod host_bridge;
pub mod i18n;
pub mod larp_hold;
pub mod menu;
pub mod names;
pub mod photo_booth;
pub mod plugins;
pub mod postfx;
pub mod profiler;
pub mod previews;
pub mod render;
pub mod scripts;
pub mod trainer;
#[cfg(test)]
mod ui_snapshots;

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId,
};

use menu::{BRIDGE, MenyooState};
use postfx::PostFxParams;
use render::{CANVAS_H, CANVAS_W, MenyooRenderer};

static PREVIEW_FORCED: AtomicBool = AtomicBool::new(false);
static PROXY_MODE: AtomicBool = AtomicBool::new(false);
static HOST_NOTES_PRESENT: AtomicBool = AtomicBool::new(false);
static HOST_FEEDS_GAMEPAD: AtomicBool = AtomicBool::new(false);
static PENDING_WHEEL: AtomicI32 = AtomicI32::new(0);
static START_INSTANT: OnceLock<Instant> = OnceLock::new();
/// Lock-free mirror of `MenyooState::text_prompt.is_some()` for zero-contention OS input hooks.
static TEXT_PROMPT_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Lock-free mirror of `MenyooState::pending_rebind.is_some()` for zero-contention OS input hooks.
static AWAITING_REBIND_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Lock-free mirrors of config HUD/hotkey flags so closed-menu `Present()` & 125 Hz input polling
/// execute ZERO `RUNTIME` mutex locks and ZERO OS memory queries when idle.
static DISPLAY_FPS_ACTIVE: AtomicBool = AtomicBool::new(false);
static DISPLAY_TELEMETRY_ACTIVE: AtomicBool = AtomicBool::new(false);
static QUICK_HOTKEYS_ACTIVE: AtomicBool = AtomicBool::new(true);
/// Per-slot XInput connection tracking & backoff timestamps (disconnected ports re-probed at 1 Hz
/// instead of 500 HID calls/sec; connected ports stay at full 125 Hz).
static XINPUT_CONNECTED: [AtomicBool; 4] = [
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];
static XINPUT_LAST_PROBE_MS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
const XINPUT_DISCONNECTED_REPROBE_MS: u64 = 1000;
/// Active WinMM joystick/HID slot (`-1` = none) and auto-detected controller family (`0=Xbox`, `1=PlayStation`, `2=Generic`).
static JOY_ACTIVE_SLOT: AtomicI32 = AtomicI32::new(-1);
static JOY_ACTIVE_KIND: AtomicU8 = AtomicU8::new(0);
static JOY_LAST_PROBE_MS: AtomicU64 = AtomicU64::new(0);
/// Previous open-menu canvas cursor coordinates used to gate hover updates on actual motion (`>= 2 px`).
static PREV_MOUSE_CX: AtomicI32 = AtomicI32::new(i32::MIN);
static PREV_MOUSE_CY: AtomicI32 = AtomicI32::new(i32::MIN);

/// Controller family values mirrored into `BRIDGE.pad_kind`.
pub const PAD_KIND_XBOX: u8 = 0;
pub const PAD_KIND_PLAYSTATION: u8 = 1;
pub const PAD_KIND_GENERIC: u8 = 2;
/// True while the `RB + D-Pad Left` controller toggle chord is held (until `D-Pad Left` releases).
static PAD_TOGGLE_CHORD_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Brief release latch armed when exiting `text_prompt` or `awaiting_rebind` (e.g. `Esc`/`Enter`)
/// so the closing keypress / trailing `WM_KEYUP` / `WM_CHAR` cannot leak into the host game.
static CAPTURE_CLOSE_VK: AtomicU32 = AtomicU32::new(0);
static CAPTURE_CLOSE_MIN_MS: AtomicU64 = AtomicU64::new(0);
static CAPTURE_CLOSE_MAX_MS: AtomicU64 = AtomicU64::new(0);
/// Controller capture-exit release latch mirroring `CAPTURE_CLOSE_*`: keeps captured buttons
/// (`D-Pad + A/B/X/Y/LB/RB/Start/Back`) suppressed across modal exit until released (50..500 ms).
static PAD_CAPTURE_PREV_ACTIVE: AtomicBool = AtomicBool::new(false);
static PAD_CAPTURE_CLOSE_ACTIVE: AtomicBool = AtomicBool::new(false);
static PAD_CAPTURE_CLOSE_MIN_MS: AtomicU64 = AtomicU64::new(0);
static PAD_CAPTURE_CLOSE_MAX_MS: AtomicU64 = AtomicU64::new(0);
static PAD_CAPTURE_NAV_HELD: AtomicU32 = AtomicU32::new(0);
static PAD_CAPTURE_XINPUT_HELD: [AtomicU16; 4] = [
    AtomicU16::new(0),
    AtomicU16::new(0),
    AtomicU16::new(0),
    AtomicU16::new(0),
];

/// XInput `wButtons` mask for normal open-menu mode: D-Pad only (`UP | DOWN | LEFT | RIGHT`).
pub const XINPUT_MENU_DPAD_MASK: u16 = 0x000F;
/// XInput `wButtons` mask for shoulder bumpers (`LB | RB`), suppressed while Grapple FreeCam is ON
/// so holding `LB + RB` to fly never opens the in-game weapon wheel.
pub const XINPUT_SHOULDERS_MASK: u16 = 0x0300;
/// XInput `wButtons` mask for menu action buttons (`X` = `0x4000` Reset, `Y` = `0x8000` Favorite),
/// suppressed while GotTwoApples is open so starring/resetting never jumps or enters/exits cars.
pub const XINPUT_MENU_ACTIONS_MASK: u16 = 0xC000;
/// XInput `wButtons` mask while `text_prompt` or `awaiting_rebind` (or its exit latch) is active:
/// D-Pad (`0x000F`) + Start/Back (`0x0030`) + LB/RB (`0x0300`) + A/B/X/Y (`0xF000`).
pub const XINPUT_CAPTURE_BUTTONS_MASK: u16 = 0xF33F;
/// Host/WinRT `BRIDGE.pad_buttons` mask matching [`XINPUT_CAPTURE_BUTTONS_MASK`]:
/// Menu/Start (`0x001`) + View/Back (`0x002`) + A/B/X/Y (`0x03C`) + D-Pad (`0x3C0`) + LB/RB (`0xC00`).
const PAD_CAPTURE_BUTTONS_MASK: u32 = 0x0FFF;

const CAPTURE_CLOSE_MIN_GRACE_MS: u64 = 50;
const CAPTURE_CLOSE_MAX_HOLD_MS: u64 = 500;

#[inline]
fn monotonic_ms() -> u64 {
    (START_INSTANT.get_or_init(Instant::now).elapsed().as_millis() as u64).saturating_add(1)
}

#[inline]
fn sync_capture_flags(state: &MenyooState) {
    let prompt_active = state.text_prompt.is_some();
    let rebind_active = state.pending_rebind.is_some();
    TEXT_PROMPT_ACTIVE.store(prompt_active, Ordering::Release);
    BRIDGE.text_prompt_active.store(prompt_active, Ordering::Release);
    AWAITING_REBIND_ACTIVE.store(rebind_active, Ordering::Release);
    BRIDGE.awaiting_rebind.store(rebind_active, Ordering::Release);
    DISPLAY_FPS_ACTIVE.store(state.cfg.display_fps, Ordering::Relaxed);
    profiler::set_enabled(state.cfg.profiler, state.cfg.profiler_on_screen);
    DISPLAY_TELEMETRY_ACTIVE.store(state.cfg.display_telemetry, Ordering::Relaxed);
    QUICK_HOTKEYS_ACTIVE.store(state.cfg.quick_hotkeys, Ordering::Relaxed);
    if prompt_active || rebind_active {
        PAD_CAPTURE_PREV_ACTIVE.store(true, Ordering::Release);
    } else if PAD_CAPTURE_PREV_ACTIVE.swap(false, Ordering::AcqRel) {
        arm_pad_capture_close_latch();
    }
}

fn arm_pad_capture_close_latch() {
    let now = monotonic_ms();
    PAD_CAPTURE_CLOSE_MIN_MS.store(
        now.saturating_add(CAPTURE_CLOSE_MIN_GRACE_MS),
        Ordering::Relaxed,
    );
    PAD_CAPTURE_CLOSE_MAX_MS.store(
        now.saturating_add(CAPTURE_CLOSE_MAX_HOLD_MS),
        Ordering::Relaxed,
    );
    PAD_CAPTURE_CLOSE_ACTIVE.store(true, Ordering::Release);
    PAD_CAPTURE_PREV_ACTIVE.store(false, Ordering::Release);
}

fn clear_pad_capture_close_latch() {
    PAD_CAPTURE_CLOSE_ACTIVE.store(false, Ordering::Release);
    PAD_CAPTURE_PREV_ACTIVE.store(false, Ordering::Release);
    PAD_CAPTURE_CLOSE_MIN_MS.store(0, Ordering::Relaxed);
    PAD_CAPTURE_CLOSE_MAX_MS.store(0, Ordering::Relaxed);
    PAD_CAPTURE_NAV_HELD.store(0, Ordering::Relaxed);
    for slot in &PAD_CAPTURE_XINPUT_HELD {
        slot.store(0, Ordering::Relaxed);
    }
}

#[inline]
fn pad_capture_any_held() -> bool {
    if PAD_CAPTURE_NAV_HELD.load(Ordering::Relaxed) != 0 {
        return true;
    }
    PAD_CAPTURE_XINPUT_HELD
        .iter()
        .any(|slot| slot.load(Ordering::Relaxed) != 0)
}

#[inline]
fn maybe_clear_pad_capture_close_latch() {
    if !pad_capture_any_held() {
        PAD_CAPTURE_CLOSE_ACTIVE.store(false, Ordering::Release);
        PAD_CAPTURE_CLOSE_MIN_MS.store(0, Ordering::Relaxed);
        PAD_CAPTURE_CLOSE_MAX_MS.store(0, Ordering::Relaxed);
    }
}

fn arm_capture_close_latch(closing_vk: u32) {
    let now = monotonic_ms();
    CAPTURE_CLOSE_MIN_MS.store(
        now.saturating_add(CAPTURE_CLOSE_MIN_GRACE_MS),
        Ordering::Relaxed,
    );
    CAPTURE_CLOSE_MAX_MS.store(
        now.saturating_add(CAPTURE_CLOSE_MAX_HOLD_MS),
        Ordering::Relaxed,
    );
    CAPTURE_CLOSE_VK.store(closing_vk, Ordering::Release);
    arm_pad_capture_close_latch();
}

fn clear_capture_close_latch() {
    CAPTURE_CLOSE_VK.store(0, Ordering::Release);
    CAPTURE_CLOSE_MIN_MS.store(0, Ordering::Relaxed);
    CAPTURE_CLOSE_MAX_MS.store(0, Ordering::Relaxed);
    clear_pad_capture_close_latch();
}

#[inline]
fn is_keyboard_vk(vk: u32) -> bool {
    (0x08..=0xFE).contains(&vk)
}

fn capture_close_latch_blocks_vk(vk: u32) -> bool {
    let latch_vk = CAPTURE_CLOSE_VK.load(Ordering::Acquire);
    if latch_vk == 0 {
        return false;
    }
    let now = monotonic_ms();
    let max_ms = CAPTURE_CLOSE_MAX_MS.load(Ordering::Relaxed);
    if now >= max_ms {
        clear_capture_close_latch();
        return false;
    }
    let min_ms = CAPTURE_CLOSE_MIN_MS.load(Ordering::Relaxed);
    if now < min_ms {
        return is_keyboard_vk(vk);
    }
    if key_down(latch_vk as i32) {
        return vk == latch_vk;
    }
    clear_capture_close_latch();
    false
}

fn capture_close_latch_blocks_char() -> bool {
    let latch_vk = CAPTURE_CLOSE_VK.load(Ordering::Acquire);
    if latch_vk == 0 {
        return false;
    }
    let now = monotonic_ms();
    let max_ms = CAPTURE_CLOSE_MAX_MS.load(Ordering::Relaxed);
    if now >= max_ms {
        clear_capture_close_latch();
        return false;
    }
    let min_ms = CAPTURE_CLOSE_MIN_MS.load(Ordering::Relaxed);
    if now < min_ms {
        return true;
    }
    if key_down(latch_vk as i32) {
        return true;
    }
    clear_capture_close_latch();
    false
}

pub(crate) fn push_mouse_wheel(delta: i32) {
    PENDING_WHEEL.fetch_add(delta, Ordering::Relaxed);
}

/// Forwards host `WM_MOUSEWHEEL` deltas from the host window proc into GotTwoApples.
pub fn notify_mouse_wheel(delta: i32) {
    push_mouse_wheel(delta);
}

/// Shared declarative input state published into `gottwoapples-hookhub` for the GotTwoApples menu.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) static MENU_INPUT_STATE: gottwoapples_hookhub::InputSuppressState =
    gottwoapples_hookhub::InputSuppressState::new(0);

#[cfg(all(windows, target_arch = "x86_64"))]
static MENU_INPUT_TOKEN: OnceLock<Mutex<Option<gottwoapples_hookhub::InputToken>>> =
    OnceLock::new();

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "system" fn menu_hub_blocks_vk(vk: u32, _user_data: usize) -> u8 {
    u8::from(blocks_game_vk(vk))
}

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "system" fn menu_hub_blocks_char(_user_data: usize) -> u8 {
    u8::from(blocks_game_char())
}

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "system" fn menu_hub_mouse_wheel(delta: i32, _user_data: usize) -> u8 {
    notify_mouse_wheel(delta);
    u8::from(is_open())
}

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "system" fn menu_hub_xinput_mask(
    user_index: u32,
    raw_buttons: u16,
    _user_data: usize,
) -> u16 {
    if !enabled() {
        return 0;
    }
    const XINPUT_DPAD_LEFT: u16 = 0x0004;
    const XINPUT_RB: u16 = 0x0200;
    let suppress_mask = xinput_suppressed_buttons_mask_for(user_index, raw_buttons);
    if suppress_mask != 0 {
        suppress_mask
    } else if (raw_buttons & (XINPUT_RB | XINPUT_DPAD_LEFT)) == (XINPUT_RB | XINPUT_DPAD_LEFT) {
        // Suppress D-Pad Left on the exact toggle-chord frame before the 120 Hz poller wakes.
        XINPUT_DPAD_LEFT
    } else {
        0
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "system" fn menu_hub_hid_flags(_user_data: usize) -> u32 {
    let mut flags = 0u32;
    if blocks_game_dpad() {
        flags |= gottwoapples_hookhub::HID_FLAG_DPAD_HAT;
    }
    if blocks_game_pad_capture() {
        flags |= gottwoapples_hookhub::HID_FLAG_PAD_CAPTURE;
    }
    if blocks_game_shoulder_buttons() {
        flags |= gottwoapples_hookhub::HID_FLAG_SHOULDERS;
    }
    if blocks_game_crouch() {
        flags |= gottwoapples_hookhub::HID_FLAG_CROUCH;
    }
    if is_open() {
        flags |= gottwoapples_hookhub::HID_FLAG_MENU_ACTIONS;
    }
    flags
}

/// Ensures the GotTwoApples menu's input filter and `larp_hold` slot are registered in `HookHub`.
/// Safe to call repeatedly (outside `DllMain`).
#[cfg(all(windows, target_arch = "x86_64"))]
pub fn ensure_hookhub_input_registered() {
    let slot = MENU_INPUT_TOKEN.get_or_init(|| Mutex::new(None));
    let Ok(mut guard) = slot.lock() else {
        return;
    };
    if guard.is_some() {
        return;
    }
    if let Ok(hub) = gottwoapples_hookhub::HookHub::attach_or_create() {
        let cbs = gottwoapples_hookhub::InputFilterCallbacks {
            blocks_vk: Some(menu_hub_blocks_vk),
            blocks_char: Some(menu_hub_blocks_char),
            on_mouse_wheel: Some(menu_hub_mouse_wheel),
            xinput_mask: Some(menu_hub_xinput_mask),
            hid_flags: Some(menu_hub_hid_flags),
            user_data: 0,
        };
        if let Ok(tok) = hub.register_input_filter_with_callbacks(&MENU_INPUT_STATE, cbs) {
            *guard = Some(tok);
        }
    }
}

/// Enables GotTwoApples automatically when loaded as a drop-in DX12 proxy (`dxgi.dll`),
/// unless explicitly disabled via `MENYOO_DX12=0`.
pub fn enable_proxy_mode(stuff_dir: Option<std::path::PathBuf>) -> bool {
    if let Some(dir) = stuff_dir {
        config::set_default_stuff_dir(dir);
    }
    if let Ok(v) = std::env::var("MENYOO_DX12") {
        let t = v.trim();
        if t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("no") {
            return false;
        }
    }
    // Pre-resolve genuine unhooked Win32 input exports before any host IAT hooks are installed.
    let _ = resolve_real_get_async_key_state();
    let _ = resolve_xinput_get_state();
    PROXY_MODE.store(true, Ordering::Release);
    PREVIEW_FORCED.store(true, Ordering::Release);
    // Load `GotTwoApples.ini` immediately so custom `open_key` / `startup_key` takes effect on frame 0.
    let _ = runtime();
    #[cfg(all(windows, target_arch = "x86_64"))]
    ensure_hookhub_input_registered();
    ensure_input_thread();
    true
}

/// Returns the active Win32 virtual-key code configured to toggle GotTwoApples (e.g. `0x76` = F7).
pub fn open_key_vk() -> u32 {
    BRIDGE.open_vk.load(Ordering::Relaxed)
}

/// Returns `true` when loaded via the standalone drop-in `dxgi.dll` proxy.
pub fn is_proxy_mode() -> bool {
    PROXY_MODE.load(Ordering::Relaxed)
}

/// Records the host process main-module base strictly for read-only Live Memory Scanning
/// on arbitrary DX12 titles without installing any game-specific hooks.
pub fn set_proxy_scan_base(base: usize) {
    if base != 0 && BRIDGE.title_image_base.load(Ordering::Relaxed) == 0 {
        BRIDGE.title_image_base.store(base as u64, Ordering::Relaxed);
    }
}

/// Scans the current process (main executable first, then mapped PE images via `VirtualQuery`)
/// to locate the image base matching `rvas.main_tick_callsite` -> `rvas.main_tick_orig_target`.
/// Returns `None` if `rvas` has no hook callsite configured or no matching PE is mapped yet.
pub fn auto_detect_title_image_base(rvas: &trainer::RvaTable) -> Option<usize> {
    if !rvas.loaded || rvas.main_tick_callsite == 0 || rvas.main_tick_orig_target == 0 {
        return None;
    }
    // Fast O(1) cross-DLL check: if another GotTwoApples DLL (e.g. `GotTwoApplesMP.dll`, which
    // loads ~20 s earlier under `larp::mods`) already discovered `game_scarlett_master.exe` and
    // patched `main_tick_callsite`, read its published PE base directly from `HookHub`.
    #[cfg(all(windows, target_arch = "x86_64"))]
    let hub_main_stub = if let Ok(hub) = gottwoapples_hookhub::HookHub::attach_or_create() {
        if let Some(b) = hub.title_base() {
            return Some(b as usize);
        }
        hub.callsite_stub(gottwoapples_hookhub::CallsiteKind::MainTick)
    } else {
        None
    };
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    let hub_main_stub: Option<usize> = None;

    let matches_scarlett_pe_fingerprint = |base: usize| -> bool {
        // Known immutable PE32+ header fingerprint for GTA VI Xbox Series 1.0.2.1
        // (`game_scarlett_master.exe`: TimeDateStamp = 0x6AF783D4, SizeOfImage = 0x0B06D000).
        const SCARLETT_1021_TIMESTAMP: u32 = 0x6AF7_83D4;
        const SCARLETT_1021_IMAGE_SIZE: u32 = 0x0B06_D000;
        if trainer::safe_read::<u16>(base) != Some(0x5A4D) {
            return false;
        }
        let Some(e_lfanew) = trainer::safe_read::<u32>(base + 0x3C) else {
            return false;
        };
        if !(0x40..0x4000).contains(&e_lfanew) {
            return false;
        }
        let nt = base.wrapping_add(e_lfanew as usize);
        trainer::safe_read::<u32>(nt) == Some(0x0000_4550)
            && trainer::safe_read::<u16>(nt + 0x18) == Some(0x020B)
            && trainer::safe_read::<u32>(nt + 0x08) == Some(SCARLETT_1021_TIMESTAMP)
            && trainer::safe_read::<u32>(nt + 0x50) == Some(SCARLETT_1021_IMAGE_SIZE)
    };

    let matches_base = |base: usize| -> bool {
        if base < 0x10000 {
            return false;
        }
        let callsite = base.wrapping_add(rvas.main_tick_callsite as usize);
        let expected = base.wrapping_add(rvas.main_tick_orig_target as usize);
        if trainer::safe_read::<u8>(callsite) != Some(0xE8) {
            return false;
        }
        let Some(rel32) = trainer::safe_read::<i32>(callsite + 1) else {
            return false;
        };
        let actual = ((callsite + 5) as isize).wrapping_add(rel32 as isize) as usize;
        if actual == expected {
            return true;
        }
        if hub_main_stub == Some(actual) {
            return true;
        }
        matches_scarlett_pe_fingerprint(base)
    };

    // 1. Fast path: native host/game main executable (`GetModuleHandleW(NULL)`).
    let main_mod = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize
    };
    if matches_base(main_mod) {
        return Some(main_mod);
    }

    // 2. Fast OS module-list scan (`K32EnumProcessModules`): finds `LoadLibraryExW`-mapped
    //    guest/title images in ~0.05 ms regardless of virtual-memory heap fragmentation!
    {
        use windows_sys::Win32::System::ProcessStatus::K32EnumProcessModules;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut mods: Vec<*mut std::ffi::c_void> = vec![std::ptr::null_mut(); 2048];
        let mut needed = 0u32;
        let ok = unsafe {
            K32EnumProcessModules(
                GetCurrentProcess(),
                mods.as_mut_ptr(),
                (mods.len() * std::mem::size_of::<*mut std::ffi::c_void>()) as u32,
                &mut needed,
            ) != 0
        };
        if ok {
            let count = (needed as usize / std::mem::size_of::<*mut std::ffi::c_void>()).min(mods.len());
            for &h in &mods[..count] {
                let b = h as usize;
                if b >= 0x10000 && b != main_mod && matches_base(b) {
                    return Some(b);
                }
            }
        }
    }

    // 2b. O(1) fast probe of standard 64-bit preferred title image base (`0x140000000`) before walking VADs.
    const PREFERRED_TITLE_BASE: usize = 0x1_4000_0000;
    if PREFERRED_TITLE_BASE != main_mod && matches_base(PREFERRED_TITLE_BASE) {
        return Some(PREFERRED_TITLE_BASE);
    }

    // 3. Fallback: scan committed 64 KB-aligned PE (`MZ` + `PE\0\0`) headers across virtual memory
    //    (covers custom non-LoadLibrary loaders & arena-mapped images where `region_base != alloc_base`).
    //    Uses kernel-guarded `ReadProcessMemory` directly (zero duplicate `VirtualQuery` syscalls!)
    //    and skips non-64KB-aligned sub-regions to eliminate Windows VAD-lock contention.
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let proc = unsafe { GetCurrentProcess() };
    let check_pe = |cand: usize| -> bool {
        if cand < 0x10000 || cand == main_mod || (cand & 0xFFFF) != 0 {
            return false;
        }
        let mut dos = [0u8; 64];
        let mut got = 0usize;
        let ok = unsafe {
            ReadProcessMemory(
                proc,
                cand as *const _,
                dos.as_mut_ptr().cast(),
                dos.len(),
                &mut got,
            ) != 0
        };
        if !ok || got < 64 || dos[0] != b'M' || dos[1] != b'Z' {
            return false;
        }
        let e_lfanew = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]);
        if !(0x40..0x4000).contains(&e_lfanew) {
            return false;
        }
        let mut sig = 0u32;
        let mut sig_got = 0usize;
        let sig_ok = unsafe {
            ReadProcessMemory(
                proc,
                cand.wrapping_add(e_lfanew as usize) as *const _,
                (&mut sig as *mut u32).cast(),
                4,
                &mut sig_got,
            ) != 0
        };
        sig_ok && sig_got == 4 && sig == 0x0000_4550 && matches_base(cand)
    };
    let mut cur: usize = 0x10000;
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    let max_addr: usize = 0x0000_7FFF_FFFF_0000;
    let mut probed = 0usize;
    let mut last_alloc = 0usize;
    while cur < max_addr && probed < 524_288 {
        probed += 1;
        let n = unsafe {
            VirtualQuery(
                cur as *const _,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n == 0 || mbi.RegionSize == 0 {
            break;
        }
        let region_base = mbi.BaseAddress as usize;
        let alloc_base = mbi.AllocationBase as usize;
        let readable = mbi.State == MEM_COMMIT
            && (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) == 0
            && mbi.Protect != 0;
        if readable {
            if (region_base & 0xFFFF) == 0 && check_pe(region_base) {
                return Some(region_base);
            }
            if alloc_base != region_base && alloc_base != last_alloc {
                last_alloc = alloc_base;
                if (alloc_base & 0xFFFF) == 0 && check_pe(alloc_base) {
                    return Some(alloc_base);
                }
            }
        }
        let next = region_base.saturating_add(mbi.RegionSize);
        if next <= cur {
            break;
        }
        cur = next;
    }
    None
}

/// Inspects large mapped PE images (`>= 64 MiB`) when [`auto_detect_title_image_base`] has not
/// yet matched `rvas.main_tick_callsite` and returns a concise diagnostic line explaining the
/// observed bytes at that RVA (strictly read-only, zero crashes).
pub fn diagnose_title_image_base_mismatch(rvas: &trainer::RvaTable) -> Option<String> {
    if !rvas.loaded || rvas.main_tick_callsite == 0 {
        return None;
    }
    let main_mod = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize
    };
    let mut candidates = Vec::<usize>::with_capacity(16);
    candidates.push(0x1_4000_0000usize);
    {
        use windows_sys::Win32::System::ProcessStatus::K32EnumProcessModules;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut mods: Vec<*mut std::ffi::c_void> = vec![std::ptr::null_mut(); 2048];
        let mut needed = 0u32;
        let ok = unsafe {
            K32EnumProcessModules(
                GetCurrentProcess(),
                mods.as_mut_ptr(),
                (mods.len() * std::mem::size_of::<*mut std::ffi::c_void>()) as u32,
                &mut needed,
            ) != 0
        };
        if ok {
            let count = (needed as usize / std::mem::size_of::<*mut std::ffi::c_void>()).min(mods.len());
            for &h in &mods[..count] {
                let b = h as usize;
                if b >= 0x10000 && b != main_mod && !candidates.contains(&b) {
                    candidates.push(b);
                }
            }
        }
    }
    for base in candidates {
        if base < 0x10000 || base == main_mod {
            continue;
        }
        if trainer::safe_read::<u16>(base) != Some(0x5A4D) {
            continue;
        }
        let Some(e_lfanew) = trainer::safe_read::<u32>(base + 0x3C) else {
            continue;
        };
        if !(0x40..0x4000).contains(&e_lfanew) {
            continue;
        }
        let nt = base.wrapping_add(e_lfanew as usize);
        if trainer::safe_read::<u32>(nt) != Some(0x0000_4550) {
            continue;
        }
        let size_of_image = trainer::safe_read::<u32>(nt + 0x50).unwrap_or(0) as usize;
        if size_of_image < 64 * 1024 * 1024 {
            continue;
        }
        let callsite = base.wrapping_add(rvas.main_tick_callsite as usize);
        let mut bytes = [0u8; 5];
        if trainer::safe_read_bytes(callsite, &mut bytes) {
            return Some(format!(
                "large PE base=0x{base:X} size={} MiB bytes@+0x{:X}=[{:02X} {:02X} {:02X} {:02X} {:02X}] (expected E8 rel32 -> +0x{:X})",
                size_of_image / (1024 * 1024),
                rvas.main_tick_callsite,
                bytes[0],
                bytes[1],
                bytes[2],
                bytes[3],
                bytes[4],
                rvas.main_tick_orig_target,
            ));
        }
        return Some(format!(
            "large PE base=0x{base:X} size={} MiB but +0x{:X} is unreadable",
            size_of_image / (1024 * 1024),
            rvas.main_tick_callsite,
        ));
    }
    None
}

/// Opt-in gate: `MENYOO_DX12=1` (default OFF).
pub fn enabled() -> bool {
    if PREVIEW_FORCED.load(Ordering::Relaxed) {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("MENYOO_DX12")
            .ok()
            .is_some_and(|v| {
                let t = v.trim();
                t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes")
            })
    })
}

pub(crate) fn force_enable_for_preview() {
    PREVIEW_FORCED.store(true, Ordering::Release);
    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
    rt.state.open_menu();
}

/// Exact GotTwoApples `MenuPressTimer` (`Menu.cpp` lines 54-113):
/// 630 ms initial hold delay before rapid scroll repeats every 55 ms.
#[derive(Default)]
struct PressTimer {
    prev_open: bool,
    prev_up: bool,
    prev_down: bool,
    prev_left: bool,
    prev_right: bool,
    prev_select: bool,
    prev_back: bool,
    prev_fav: bool,
    prev_reset: bool,
    held_dir: u8, // 0=none, 1=up, 2=down, 3=left, 4=right
    hold_started: Option<Instant>,
    last_repeat: Option<Instant>,
}

impl PressTimer {
    const INITIAL_DELAY: Duration = Duration::from_millis(630);
    const REPEAT_INTERVAL: Duration = Duration::from_millis(55);

    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        open: bool,
        up: bool,
        down: bool,
        left: bool,
        right: bool,
        select: bool,
        back: bool,
        fav: bool,
        reset: bool,
        via_controller: bool,
        state: &mut MenyooState,
    ) {
        let now = Instant::now();

        if open && !self.prev_open {
            state.toggle_open(via_controller);
        }
        self.prev_open = open;

        if !state.is_open {
            self.prev_up = up;
            self.prev_down = down;
            self.prev_left = left;
            self.prev_right = right;
            self.prev_select = select;
            self.prev_back = back;
            self.prev_fav = fav;
            self.prev_reset = reset;
            self.held_dir = 0;
            self.hold_started = None;
            return;
        }

        // Edge taps
        if up && !self.prev_up {
            state.nav_up(via_controller);
            self.held_dir = 1;
            self.hold_started = Some(now);
            self.last_repeat = Some(now);
        } else if down && !self.prev_down {
            state.nav_down(via_controller);
            self.held_dir = 2;
            self.hold_started = Some(now);
            self.last_repeat = Some(now);
        } else if left && !self.prev_left {
            state.nav_left_right(-1, via_controller);
            self.held_dir = 3;
            self.hold_started = Some(now);
            self.last_repeat = Some(now);
        } else if right && !self.prev_right {
            state.nav_left_right(1, via_controller);
            self.held_dir = 4;
            self.hold_started = Some(now);
            self.last_repeat = Some(now);
        }

        // Hold repeat after 630 ms
        let still_held = match self.held_dir {
            1 => up,
            2 => down,
            3 => left,
            4 => right,
            _ => false,
        };
        if !still_held {
            self.held_dir = 0;
            self.hold_started = None;
        } else if let (Some(started), Some(last)) = (self.hold_started, self.last_repeat)
            && now.duration_since(started) >= Self::INITIAL_DELAY
            && now.duration_since(last) >= Self::REPEAT_INTERVAL
        {
            self.last_repeat = Some(now);
            match self.held_dir {
                1 => state.nav_up(via_controller),
                2 => state.nav_down(via_controller),
                3 => state.nav_left_right(-1, via_controller),
                4 => state.nav_left_right(1, via_controller),
                _ => {}
            }
        }

        if select && !self.prev_select {
            state.nav_select(via_controller);
        }
        if back && !self.prev_back {
            state.nav_back(via_controller);
        }
        if fav && !self.prev_fav {
            state.nav_favorite(via_controller);
        }
        if reset && !self.prev_reset {
            state.nav_reset_default(via_controller);
        }

        self.prev_up = up;
        self.prev_down = down;
        self.prev_left = left;
        self.prev_right = right;
        self.prev_select = select;
        self.prev_back = back;
        self.prev_fav = fav;
        self.prev_reset = reset;
    }
}

struct Runtime {
    state: MenyooState,
    renderer: MenyooRenderer,
    timer: PressTimer,
    last_render: Instant,
}

static RUNTIME: OnceLock<Mutex<Runtime>> = OnceLock::new();

fn runtime() -> &'static Mutex<Runtime> {
    RUNTIME.get_or_init(|| {
        let mut state = MenyooState::new();
        sync_capture_flags(&state);
        i18n::init_languages(&state.stuff_dir, &state.cfg.language);
        scripts::init_scripts(&state.stuff_dir);
        plugins::init_plugins(&state.stuff_dir, state.cfg.plugins_enabled);
        for (title, sub, body) in plugins::drain_notifications() {
            state.push_toast(&title, &sub, &body, Duration::from_secs(4), false);
        }
        Mutex::new(Runtime {
            state,
            renderer: MenyooRenderer::new(),
            timer: PressTimer::default(),
            last_render: Instant::now() - Duration::from_secs(1),
        })
    })
}

type GetAsyncKeyStateFn = unsafe extern "system" fn(i32) -> i16;

/// Resolves the genuine unhooked `user32!GetAsyncKeyState` directly via `GetProcAddress`
/// so GotTwoApples's own input polling never observes host `.exe` IAT suppression hooks.
fn resolve_real_get_async_key_state() -> Option<GetAsyncKeyStateFn> {
    static FN: OnceLock<Option<GetAsyncKeyStateFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        use windows_sys::Win32::System::LibraryLoader::{
            GetModuleHandleA, GetProcAddress, LoadLibraryA,
        };
        let mut h = GetModuleHandleA(b"user32.dll\0".as_ptr());
        if h.is_null() {
            h = LoadLibraryA(b"user32.dll\0".as_ptr());
        }
        if h.is_null() {
            return None;
        }
        GetProcAddress(h, b"GetAsyncKeyState\0".as_ptr()).map(|p| {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, GetAsyncKeyStateFn>(p)
        })
    })
}

/// Keys that can type a character: space, digits, letters, numpad, and the punctuation keys.
const TYPING_KEYS: [std::ops::RangeInclusive<usize>; 7] =
    [0x20..=0x20, 0x30..=0x39, 0x41..=0x5A, 0x60..=0x6F, 0xBA..=0xC0, 0xDB..=0xDF, 0xE2..=0xE2];

fn caps_lock_on() -> bool {
    // SAFETY: plain Win32 key state query.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x14) & 1 != 0 }
}

/// The character a key types with the foreground window's keyboard layout, or None for keys
/// that type nothing (and dead keys). Does not disturb the game's own keyboard state.
fn typed_char(vk: u32, shift: bool, altgr: bool, caps: bool) -> Option<char> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, MAPVK_VK_TO_VSC, MapVirtualKeyW, ToUnicodeEx};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut state = [0u8; 256];
    if shift {
        state[0x10] = 0x80;
        state[0xA0] = 0x80;
    }
    if altgr {
        for k in [0x11, 0x12, 0xA2, 0xA5] {
            state[k] = 0x80;
        }
    }
    if caps {
        state[0x14] = 0x01;
    }
    state[0x90] = 0x01; // Num Lock on, so the numpad types digits.
    let mut buf = [0u16; 8];
    // SAFETY: plain Win32 calls with stack buffers; flag 4 leaves the keyboard state untouched.
    let n = unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let layout = GetKeyboardLayout(thread);
        let scan = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
        ToUnicodeEx(vk, scan, &state, &mut buf, 4, Some(layout))
    };
    if n != 1 {
        return None;
    }
    char::from_u32(u32::from(buf[0])).filter(|c| !c.is_control())
}

#[inline]
fn key_down(vk: i32) -> bool {
    if let Some(f) = resolve_real_get_async_key_state() {
        // SAFETY: resolved genuine unhooked `user32!GetAsyncKeyState` entrypoint.
        return unsafe { f(vk) < 0 };
    }
    // SAFETY: fallback plain Win32 async key state query.
    unsafe { GetAsyncKeyState(vk) < 0 }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XInputGamepad {
    w_buttons: u16,
    b_left_trigger: u8,
    b_right_trigger: u8,
    s_thumb_lx: i16,
    s_thumb_ly: i16,
    s_thumb_rx: i16,
    s_thumb_ry: i16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XInputState {
    dw_packet_number: u32,
    gamepad: XInputGamepad,
}

type XInputGetStateFn = unsafe extern "system" fn(u32, *mut XInputState) -> u32;

/// Resolves the genuine unhooked `XInputGetState` export directly from `xinput1_4.dll` /
/// `xinput9_1_0.dll` / `xinput1_3.dll` via `GetProcAddress`, preferring whichever XInput DLL
/// is already loaded in the process so GotTwoApples never reads its own host IAT hook.
fn resolve_xinput_get_state() -> Option<XInputGetStateFn> {
    static FN: OnceLock<Option<XInputGetStateFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        use windows_sys::Win32::System::LibraryLoader::{
            GetModuleHandleA, GetProcAddress, LoadLibraryA,
        };
        const DLLS: [&[u8]; 3] = [
            b"xinput1_4.dll\0",
            b"xinput9_1_0.dll\0",
            b"xinput1_3.dll\0",
        ];
        // Prefer an XInput module already loaded by the host process.
        for dll in DLLS {
            let h = GetModuleHandleA(dll.as_ptr());
            if !h.is_null()
                && let Some(p) = GetProcAddress(h, b"XInputGetState\0".as_ptr())
            {
                return Some(std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    XInputGetStateFn,
                >(p));
            }
        }
        for dll in DLLS {
            let h = LoadLibraryA(dll.as_ptr());
            if !h.is_null()
                && let Some(p) = GetProcAddress(h, b"XInputGetState\0".as_ptr())
            {
                return Some(std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    XInputGetStateFn,
                >(p));
            }
        }
        None
    })
}

const JOY_RETURNALL: u32 = 0x0000_00FF;
const JOY_POVCENTERED: u32 = 0xFFFF;
const SONY_VID: u16 = 0x054C;
const MICROSOFT_VID: u16 = 0x045E;

#[repr(C)]
#[derive(Clone, Copy)]
struct JoyInfoEx {
    dw_size: u32,
    dw_flags: u32,
    dw_xpos: u32,
    dw_ypos: u32,
    dw_zpos: u32,
    dw_rpos: u32,
    dw_upos: u32,
    dw_vpos: u32,
    dw_buttons: u32,
    dw_button_number: u32,
    dw_pov: u32,
    dw_reserved1: u32,
    dw_reserved2: u32,
}

impl Default for JoyInfoEx {
    fn default() -> Self {
        Self {
            dw_size: std::mem::size_of::<Self>() as u32,
            dw_flags: JOY_RETURNALL,
            dw_xpos: 32767,
            dw_ypos: 32767,
            dw_zpos: 32767,
            dw_rpos: 32767,
            dw_upos: 32767,
            dw_vpos: 32767,
            dw_buttons: 0,
            dw_button_number: 0,
            dw_pov: JOY_POVCENTERED,
            dw_reserved1: 0,
            dw_reserved2: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct JoyCapsW {
    w_mid: u16,
    w_pid: u16,
    sz_pname: [u16; 32],
    w_xmin: u32,
    w_xmax: u32,
    w_ymin: u32,
    w_ymax: u32,
    w_zmin: u32,
    w_zmax: u32,
    w_num_buttons: u32,
    w_period_min: u32,
    w_period_max: u32,
    w_rmin: u32,
    w_rmax: u32,
    w_umin: u32,
    w_umax: u32,
    w_vmin: u32,
    w_vmax: u32,
    w_caps: u32,
    w_max_axes: u32,
    w_num_axes: u32,
    w_max_buttons: u32,
    sz_reg_key: [u16; 32],
    sz_oem_vxd: [u16; 260],
}

impl Default for JoyCapsW {
    fn default() -> Self {
        // SAFETY: All-zeros is valid for plain integer/array C struct `JOYCAPSW`.
        unsafe { std::mem::zeroed() }
    }
}

type JoyGetPosExFn = unsafe extern "system" fn(u32, *mut JoyInfoEx) -> u32;
type JoyGetDevCapsWFn = unsafe extern "system" fn(usize, *mut JoyCapsW, u32) -> u32;

#[derive(Clone, Copy)]
struct WinmmJoyFns {
    get_pos_ex: JoyGetPosExFn,
    get_dev_caps_w: JoyGetDevCapsWFn,
}

fn resolve_winmm_joy() -> Option<WinmmJoyFns> {
    static FNS: OnceLock<Option<WinmmJoyFns>> = OnceLock::new();
    *FNS.get_or_init(|| unsafe {
        use windows_sys::Win32::System::LibraryLoader::{
            GetModuleHandleA, GetProcAddress, LoadLibraryA,
        };
        let mut h = GetModuleHandleA(b"winmm.dll\0".as_ptr());
        if h.is_null() {
            h = LoadLibraryA(b"winmm.dll\0".as_ptr());
        }
        if h.is_null() {
            return None;
        }
        let pos = GetProcAddress(h, b"joyGetPosEx\0".as_ptr())?;
        let caps = GetProcAddress(h, b"joyGetDevCapsW\0".as_ptr())?;
        Some(WinmmJoyFns {
            get_pos_ex: std::mem::transmute::<unsafe extern "system" fn() -> isize, JoyGetPosExFn>(
                pos,
            ),
            get_dev_caps_w: std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                JoyGetDevCapsWFn,
            >(caps),
        })
    })
}

/// Classifies a WinMM/HID joystick (`JOYCAPSW.wMid`, `wPid`) into Xbox, PlayStation (PS5 DualSense /
/// DualSense Edge / PS4 DualShock 4 over USB or Bluetooth), or Generic DirectInput.
#[inline]
fn classify_joy_pad(mid: u16, pid: u16) -> u8 {
    if mid == SONY_VID {
        let _known_sony = matches!(pid, 0x0CE6 | 0x0DF2 | 0x05C4 | 0x09CC | 0x0BA0);
        PAD_KIND_PLAYSTATION
    } else if mid == MICROSOFT_VID {
        PAD_KIND_XBOX
    } else {
        PAD_KIND_GENERIC
    }
}

#[inline]
fn norm_joy_axis(raw: u32, invert: bool) -> f32 {
    const CENTER: f32 = 32767.5;
    const DZ: f32 = 0.24;
    let clamped = (raw.min(65535) as f32 - CENTER) / CENTER;
    let v = if invert { -clamped } else { clamped };
    if v.abs() <= DZ {
        0.0
    } else {
        ((v.abs() - DZ) / (1.0 - DZ)).clamp(0.0, 1.0).copysign(v)
    }
}

/// Translates a WinMM `JOYINFOEX` snapshot into GotTwoApples's unified `BRIDGE.pad_*` bitmask & axes.
///
/// Works identically for PS5 DualSense & PS4 DualShock 4 over BOTH USB and Bluetooth:
/// - **R1 + D-Pad Left** toggles GotTwoApples open/close (`0x0800 | 0x0100`).
/// - **Cross (`Bit 1`)** = Select (`0x0004`), **Circle (`Bit 2`)** = Back (`0x0008`).
/// - **L1/R1 (`Bits 4/5`)** = LB/RB (`0x0400`/`0x0800`), **Left Stick** = FreeCam/NoClip.
fn translate_joy_to_bridge(info: &JoyInfoEx, pad_kind: u8) -> (u32, u8, u8, f32, f32, f32, f32) {
    let b = info.dw_buttons;
    let mut mask = 0u32;

    // D-Pad from `dwPOV` (hundredths of a degree, 0 = Up, 9000 = Right, 18000 = Down, 27000 = Left),
    // accepting diagonals cleanly so firm thumb presses still trigger `R1 + D-Pad Left` reliably.
    if info.dw_pov != JOY_POVCENTERED && info.dw_pov < 36000 {
        let pov = info.dw_pov;
        if pov <= 4500 || pov >= 31500 {
            mask |= 0x0040; // D-Pad Up
        }
        if (4500..=13500).contains(&pov) {
            mask |= 0x0200; // D-Pad Right
        }
        if (13500..=22500).contains(&pov) {
            mask |= 0x0080; // D-Pad Down
        }
        if (22500..=31500).contains(&pov) {
            mask |= 0x0100; // D-Pad Left
        }
    }

    let (lt, rt) = if pad_kind == PAD_KIND_PLAYSTATION {
        // Sony DualSense & DualShock 4 standard Windows HID button ordering (USB + Bluetooth):
        // Bit 0=Square, 1=Cross, 2=Circle, 3=Triangle, 4=L1, 5=R1, 6=L2, 7=R2,
        // Bit 8=Create/Share, 9=Options, 10=L3, 11=R3.
        if (b & (1 << 0)) != 0 { mask |= 0x0010; } // Square -> X
        if (b & (1 << 1)) != 0 { mask |= 0x0004; } // Cross  -> A (Select)
        if (b & (1 << 2)) != 0 { mask |= 0x0008; } // Circle -> B (Back)
        if (b & (1 << 3)) != 0 { mask |= 0x0020; } // Triangle -> Y
        if (b & (1 << 4)) != 0 { mask |= 0x0400; } // L1 -> LB
        if (b & (1 << 5)) != 0 { mask |= 0x0800; } // R1 -> RB
        if (b & (1 << 8)) != 0 { mask |= 0x0002; } // Create/Share -> Back
        if (b & (1 << 9)) != 0 { mask |= 0x0001; } // Options -> Start
        if (b & (1 << 10)) != 0 { mask |= 0x1000; } // L3
        if (b & (1 << 11)) != 0 { mask |= 0x2000; } // R3
        // Digital L2/R2 bits work identically across both USB and raw Bluetooth HID modes
        // without phantom trigger activation from uncalibrated BT axis offsets!
        let lt_v = if (b & (1 << 6)) != 0 { 255u8 } else { 0u8 };
        let rt_v = if (b & (1 << 7)) != 0 { 255u8 } else { 0u8 };
        (lt_v, rt_v)
    } else {
        // Standard DirectInput / HID gamepad button ordering (Switch Pro, Logitech, 8BitDo, etc.)
        if (b & (1 << 0)) != 0 { mask |= 0x0004; } // A (Select)
        if (b & (1 << 1)) != 0 { mask |= 0x0008; } // B (Back)
        if (b & (1 << 2)) != 0 { mask |= 0x0010; } // X
        if (b & (1 << 3)) != 0 { mask |= 0x0020; } // Y
        if (b & (1 << 4)) != 0 { mask |= 0x0400; } // LB
        if (b & (1 << 5)) != 0 { mask |= 0x0800; } // RB
        if (b & (1 << 6)) != 0 { mask |= 0x0002; } // Back
        if (b & (1 << 7)) != 0 { mask |= 0x0001; } // Start
        if (b & (1 << 8)) != 0 { mask |= 0x1000; } // L3
        if (b & (1 << 9)) != 0 { mask |= 0x2000; } // R3
        let lt_v = if (b & (1 << 10)) != 0 { 255u8 } else { 0u8 };
        let rt_v = if (b & (1 << 11)) != 0 { 255u8 } else { 0u8 };
        (lt_v, rt_v)
    };

    let lx = norm_joy_axis(info.dw_xpos, false);
    let ly = norm_joy_axis(info.dw_ypos, true);
    // DualSense / DualShock 4 report the right stick as Z (X axis) and Rz (Y axis).
    let rx = norm_joy_axis(info.dw_zpos, false);
    let ry = norm_joy_axis(info.dw_rpos, true);
    (mask, lt, rt, lx, ly, rx, ry)
}

#[inline]
fn publish_joy_connected_state(info: &JoyInfoEx, pad_kind: u8) {
    let (mask, lt, rt, lx, ly, rx, ry) = translate_joy_to_bridge(info, pad_kind);
    BRIDGE.pad_rx_bits.store(rx.to_bits(), Ordering::Relaxed);
    BRIDGE.pad_ry_bits.store(ry.to_bits(), Ordering::Relaxed);
    BRIDGE.pad_kind.store(pad_kind, Ordering::Relaxed);
    BRIDGE.pad_lt_u8.store(u32::from(lt), Ordering::Relaxed);
    BRIDGE.pad_rt_u8.store(u32::from(rt), Ordering::Relaxed);
    BRIDGE.pad_lx_bits.store(lx.to_bits(), Ordering::Relaxed);
    BRIDGE.pad_ly_bits.store(ly.to_bits(), Ordering::Relaxed);
    if !HOST_FEEDS_GAMEPAD.load(Ordering::Relaxed) {
        let _ = feed_gamepad_buttons_inner(mask, true);
    }
}

/// Polls native PS5 DualSense, PS4 DualShock 4, and generic DirectInput/HID pads via `winmm.dll`.
/// Uses 1 Hz backoff when no WinMM pad is connected (`0.00 ms` idle for KB+M users) and full
/// 125 Hz polling on the single active slot once connected.
fn poll_winmm_gamepad(now_ms: u64, skip_xbox_slots: bool) -> bool {
    let Some(joy) = resolve_winmm_joy() else {
        return false;
    };
    let mut info = JoyInfoEx::default();

    // Fast path: poll the already-connected WinMM/DualSense slot directly at 125 Hz (1 call).
    let active_slot = JOY_ACTIVE_SLOT.load(Ordering::Relaxed);
    if active_slot >= 0 {
        // SAFETY: valid `winmm!joyGetPosEx` entrypoint and size-initialized `JoyInfoEx`.
        if unsafe { (joy.get_pos_ex)(active_slot as u32, &mut info) } == 0 {
            let kind = JOY_ACTIVE_KIND.load(Ordering::Relaxed);
            if !skip_xbox_slots || kind != PAD_KIND_XBOX {
                publish_joy_connected_state(&info, kind);
                return true;
            }
        }
        JOY_ACTIVE_SLOT.store(-1, Ordering::Relaxed);
        JOY_LAST_PROBE_MS.store(now_ms, Ordering::Relaxed);
    }

    // Disconnected backoff: probe WinMM slots at 1 Hz (1000 ms) so KB+M users incur ~0.00 ms!
    let last_probe = JOY_LAST_PROBE_MS.load(Ordering::Relaxed);
    if !should_probe_xinput_slot(false, last_probe, now_ms) {
        return false;
    }
    JOY_LAST_PROBE_MS.store(now_ms, Ordering::Relaxed);

    let mut fallback_generic: Option<(i32, u8, JoyInfoEx)> = None;
    for slot in 0u32..16u32 {
        info = JoyInfoEx::default();
        // SAFETY: valid `winmm!joyGetPosEx` entrypoint and size-initialized `JoyInfoEx`.
        if unsafe { (joy.get_pos_ex)(slot, &mut info) } != 0 {
            continue;
        }
        let mut caps = JoyCapsW::default();
        let kind = if unsafe {
            (joy.get_dev_caps_w)(slot as usize, &mut caps, std::mem::size_of::<JoyCapsW>() as u32)
        } == 0
        {
            classify_joy_pad(caps.w_mid, caps.w_pid)
        } else {
            PAD_KIND_GENERIC
        };
        if skip_xbox_slots && kind == PAD_KIND_XBOX {
            continue;
        }
        // Prefer PlayStation DualSense / DS4 immediately over any virtual/generic HID device!
        if kind == PAD_KIND_PLAYSTATION {
            JOY_ACTIVE_SLOT.store(slot as i32, Ordering::Relaxed);
            JOY_ACTIVE_KIND.store(kind, Ordering::Relaxed);
            publish_joy_connected_state(&info, kind);
            return true;
        }
        if fallback_generic.is_none() {
            fallback_generic = Some((slot as i32, kind, info));
        }
    }

    if let Some((slot, kind, snap)) = fallback_generic {
        JOY_ACTIVE_SLOT.store(slot, Ordering::Relaxed);
        JOY_ACTIVE_KIND.store(kind, Ordering::Relaxed);
        publish_joy_connected_state(&snap, kind);
        return true;
    }
    false
}

#[inline]
fn should_probe_xinput_slot(connected: bool, last_probe_ms: u64, now_ms: u64) -> bool {
    connected
        || last_probe_ms == 0
        || now_ms.saturating_sub(last_probe_ms) >= XINPUT_DISCONNECTED_REPROBE_MS
}

#[inline]
fn publish_xinput_connected_state(state: &XInputState) {
    let norm_axis = |v: i16| -> f32 {
        const DZ: f32 = 7849.0;
        let fv = f32::from(v);
        if fv.abs() <= DZ {
            0.0
        } else {
            ((fv.abs() - DZ) / (32767.0 - DZ)).clamp(0.0, 1.0).copysign(fv)
        }
    };
    BRIDGE.pad_kind.store(PAD_KIND_XBOX, Ordering::Relaxed);
    BRIDGE.pad_lt_u8.store(u32::from(state.gamepad.b_left_trigger), Ordering::Relaxed);
    BRIDGE.pad_rt_u8.store(u32::from(state.gamepad.b_right_trigger), Ordering::Relaxed);
    BRIDGE.pad_lx_bits.store(norm_axis(state.gamepad.s_thumb_lx).to_bits(), Ordering::Relaxed);
    BRIDGE.pad_ly_bits.store(norm_axis(state.gamepad.s_thumb_ly).to_bits(), Ordering::Relaxed);
    BRIDGE.pad_rx_bits.store(norm_axis(state.gamepad.s_thumb_rx).to_bits(), Ordering::Relaxed);
    BRIDGE.pad_ry_bits.store(norm_axis(state.gamepad.s_thumb_ry).to_bits(), Ordering::Relaxed);
    // When running via standalone proxy DLL (or when host reports no connected pad),
    // translate XInput buttons directly so `RB + D-Pad Left` works on any DX12 app!
    if !HOST_FEEDS_GAMEPAD.load(Ordering::Relaxed) {
        let xb = state.gamepad.w_buttons;
        let mut mask = 0u32;
        if (xb & 0x0010) != 0 { mask |= 0x0001; } // Start (Menu)
        if (xb & 0x0020) != 0 { mask |= 0x0002; } // Back (View)
        if (xb & 0x1000) != 0 { mask |= 0x0004; } // A
        if (xb & 0x2000) != 0 { mask |= 0x0008; } // B
        if (xb & 0x4000) != 0 { mask |= 0x0010; } // X
        if (xb & 0x8000) != 0 { mask |= 0x0020; } // Y
        if (xb & 0x0001) != 0 { mask |= 0x0040; } // D-Pad Up
        if (xb & 0x0002) != 0 { mask |= 0x0080; } // D-Pad Down
        if (xb & 0x0004) != 0 { mask |= 0x0100; } // D-Pad Left
        if (xb & 0x0008) != 0 { mask |= 0x0200; } // D-Pad Right
        if (xb & 0x0100) != 0 { mask |= 0x0400; } // LB
        if (xb & 0x0200) != 0 { mask |= 0x0800; } // RB
        if (xb & 0x0040) != 0 { mask |= 0x1000; } // L3
        if (xb & 0x0080) != 0 { mask |= 0x2000; } // R3
        let _ = feed_gamepad_buttons_inner(mask, true);
    }
}

#[inline]
fn xinput_has_activity(state: &XInputState) -> bool {
    let gp = &state.gamepad;
    gp.w_buttons != 0
        || gp.b_left_trigger > 12
        || gp.b_right_trigger > 12
        || gp.s_thumb_lx.unsigned_abs() > 7849
        || gp.s_thumb_ly.unsigned_abs() > 7849
        || gp.s_thumb_rx.unsigned_abs() > 8689
        || gp.s_thumb_ry.unsigned_abs() > 8689
}

fn poll_xinput_analog(focused: bool) {
    if !focused {
        if BRIDGE.pad_connected.load(Ordering::Relaxed)
            || BRIDGE.pad_lt_u8.load(Ordering::Relaxed) != 0
            || BRIDGE.pad_rt_u8.load(Ordering::Relaxed) != 0
        {
            BRIDGE.pad_lt_u8.store(0, Ordering::Relaxed);
            BRIDGE.pad_rt_u8.store(0, Ordering::Relaxed);
            BRIDGE.pad_lx_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
            BRIDGE.pad_ly_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
            BRIDGE.pad_rx_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
            BRIDGE.pad_ry_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        }
        return;
    }
    let now_ms = monotonic_ms();
    if let Some(get_state) = resolve_xinput_get_state() {
        let mut state = XInputState::default();

        // Pass 1: Poll already-connected XInput slot(s) at full 125 Hz (zero added latency,
        // and never probes disconnected ports 1..3 while an active controller is present).
        for idx in 0..4usize {
            if XINPUT_CONNECTED[idx].load(Ordering::Relaxed) {
                // SAFETY: valid XInputGetState entrypoint & initialized `XInputState` buffer.
                if unsafe { get_state(idx as u32, &mut state) } == 0 {
                    // If an Xbox pad is idle while a PlayStation DualSense/DS4 pad is also plugged in,
                    // let the active PlayStation pad stay in control without fighting XInput!
                    if !xinput_has_activity(&state)
                        && JOY_ACTIVE_SLOT.load(Ordering::Relaxed) >= 0
                        && JOY_ACTIVE_KIND.load(Ordering::Relaxed) == PAD_KIND_PLAYSTATION
                        && poll_winmm_gamepad(now_ms, true)
                    {
                        return;
                    }
                    publish_xinput_connected_state(&state);
                    return;
                }
                XINPUT_CONNECTED[idx].store(false, Ordering::Relaxed);
                XINPUT_LAST_PROBE_MS[idx].store(now_ms, Ordering::Relaxed);
            }
        }

        // Pass 2: Back off disconnected XInput ports to 1 Hz (1000 ms) so KB+M users incur 4 calls/sec
        // instead of 500 `XInputGetState` calls/sec!
        for idx in 0..4usize {
            let last = XINPUT_LAST_PROBE_MS[idx].load(Ordering::Relaxed);
            if !should_probe_xinput_slot(false, last, now_ms) {
                continue;
            }
            XINPUT_LAST_PROBE_MS[idx].store(now_ms, Ordering::Relaxed);
            // SAFETY: valid XInputGetState entrypoint & initialized `XInputState` buffer.
            if unsafe { get_state(idx as u32, &mut state) } == 0 {
                XINPUT_CONNECTED[idx].store(true, Ordering::Relaxed);
                publish_xinput_connected_state(&state);
                return;
            }
        }
    }

    // Pass 3: Native PS5 DualSense / PS4 DualShock 4 / Generic DirectInput fallback (`winmm.dll`)
    // over both USB and Bluetooth without DS4Windows (1 Hz disconnected backoff = 0.00 ms idle!).
    if poll_winmm_gamepad(now_ms, false) {
        return;
    }

    if BRIDGE.pad_connected.load(Ordering::Relaxed) {
        BRIDGE.pad_lt_u8.store(0, Ordering::Relaxed);
        BRIDGE.pad_rt_u8.store(0, Ordering::Relaxed);
        BRIDGE.pad_lx_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        BRIDGE.pad_ly_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        BRIDGE.pad_rx_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        BRIDGE.pad_ry_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        if !HOST_FEEDS_GAMEPAD.load(Ordering::Relaxed) {
            let _ = feed_gamepad_buttons_inner(0, false);
        }
    }
}

/// Returns `true` only when the canvas cursor actually moved (`>= 2 px`) or a click/scroll fired,
/// so a stationary mouse parked over the menu never steals selection from D-Pad or Arrow keys.
#[inline]
fn mouse_hover_should_dispatch(
    prev_cx: i32,
    prev_cy: i32,
    cx: i32,
    cy: i32,
    left_click: bool,
    right_click: bool,
    wheel: i32,
) -> bool {
    if left_click || right_click || wheel != 0 {
        return true;
    }
    if prev_cx == i32::MIN || prev_cy == i32::MIN {
        return false;
    }
    (cx - prev_cx).abs() >= 2 || (cy - prev_cy).abs() >= 2
}

/// Starts a lightweight 120 Hz keyboard poller so GotTwoApples responds instantaneously
/// even if DirectX 12 is currently loading or running at low FPS.
fn ensure_input_thread() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("menyoo-dx12-input".into())
            .spawn(|| {
                let mut last_wp_poll = std::time::Instant::now()
                    .checked_sub(Duration::from_millis(500))
                    .unwrap_or_else(std::time::Instant::now);
                loop {
                    poll_keyboard_now();
                    tick_larp_hold();
                    // Lightweight 2 Hz read-only waypoint tracker poll when menu is closed
                    // so pins placed/moved while paused in the Pause Map are captured immediately.
                    if !cfg!(test)
                        && enabled()
                        && !BRIDGE.menu_open.load(Ordering::Relaxed)
                        && last_wp_poll.elapsed() >= Duration::from_millis(500)
                    {
                        last_wp_poll = std::time::Instant::now();
                        if let Some((base, rvas)) = hook::active_base_and_rvas() {
                            let _ = trainer::read_active_waypoint_detailed(base, &rvas);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(8));
                }
            });
    });
}

/// Tells larp (when it runs us with `LARP_TRAINER=1`) to hold the menu's controller buttons
/// back from the game while GotTwoApples is open, its `RB + D-Pad Left` chord is down, or a text
/// prompt / rebind owns the pad. See [`larp_hold`].
fn tick_larp_hold() {
    // Unit tests drive `larp_hold` directly against a page of their own.
    if cfg!(test) {
        return;
    }
    let want = enabled()
        && (BRIDGE.menu_open.load(Ordering::Relaxed)
            || PAD_TOGGLE_CHORD_ACTIVE.load(Ordering::Relaxed)
            || full_keyboard_capture_active()
            || grapple_shoulders_held());
    larp_hold::tick(want, monotonic_ms());
}

/// Computes the normalized Cinema FreeCam roll axis (`-1` = Q / LB / L1 left, `0` = neutral,
/// `+1` = E / RB / R1 right), suppressing `RB`/`R1` whenever `D-Pad Left` is held for the toggle chord.
#[inline]
fn compute_freecam_roll_input(q_down: bool, e_down: bool, pad_buttons: u32) -> i8 {
    const PAD_LEFT: u32 = 0x0100;
    const PAD_LB: u32 = 0x0400;
    const PAD_RB: u32 = 0x0800;
    let lb = (pad_buttons & PAD_LB) != 0;
    let rb = (pad_buttons & PAD_RB) != 0 && (pad_buttons & PAD_LEFT) == 0;
    let left = q_down || lb;
    let right = e_down || rb;
    if left && !right {
        -1
    } else if right && !left {
        1
    } else {
        0
    }
}

/// Returns the live Cinema FreeCam / Photo Cam roll input (`-1` = Q/LB/L1 CCW, `0` = neutral, `+1` = E/RB/R1 CW).
#[inline]
pub fn freecam_roll_input() -> i8 {
    BRIDGE.freecam_roll_input.load(Ordering::Relaxed)
}

/// Polls keyboard & mouse controls when our window is focused.
fn poll_keyboard_now() {
    if !enabled() {
        return;
    }
    let hwnd = unsafe { GetForegroundWindow() };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid != std::process::id() {
        if BRIDGE.freecam_roll_input.load(Ordering::Relaxed) != 0 {
            BRIDGE.freecam_roll_input.store(0, Ordering::Relaxed);
        }
        poll_xinput_analog(false);
        return;
    }
    poll_xinput_analog(true);

    let open_vk = BRIDGE.open_vk.load(Ordering::Relaxed) as i32;
    let open_raw = open_vk != 0 && key_down(open_vk);
    let ctrl = open_raw && key_down(0x11); // Only query VK_CONTROL when open_vk is held!

    // Hot-reload `GotTwoApples.ini`, `rvas.json`, `Favourites.ini`, and `Sounds/*.wav` on Ctrl + OpenKey!
    static PREV_RELOAD: AtomicBool = AtomicBool::new(false);
    let reload_chord = ctrl && open_raw;
    let trigger_reload = reload_chord && !PREV_RELOAD.swap(reload_chord, Ordering::Relaxed);

    static PREV_OPEN_KEY: AtomicBool = AtomicBool::new(false);
    let open = open_raw && !ctrl;
    let was_open_key = PREV_OPEN_KEY.swap(open, Ordering::Relaxed);

    static PREV_F6: AtomicBool = AtomicBool::new(false);
    let f6_down = key_down(0x75); // VK_F6
    let trigger_f6 = f6_down && !PREV_F6.swap(f6_down, Ordering::Relaxed);
    if !f6_down {
        PREV_F6.store(false, Ordering::Relaxed);
    }

    let menu_open = BRIDGE.menu_open.load(Ordering::Acquire);
    let capture_active = full_keyboard_capture_active();

    // Closed-menu fast path: skip all 12 nav-key syscalls AND never lock `RUNTIME` at 125 Hz
    // unless the open key (press/release), hot-reload, or a closed-menu hotkey actually fired!
    if !menu_open && !capture_active {
        let cam_roll_active = (hook::active_loop_mask_ex() & hook::LOOP_EX_DETACHED_CAM) != 0
            || (hook::active_loop_mask() & hook::LOOP_FREECAM_NOCLIP) != 0;
        if cam_roll_active {
            let roll = compute_freecam_roll_input(
                key_down(0x5A), // VK 'Z' (Q/E fly down/up)
                key_down(0x43), // VK 'C'
                BRIDGE.pad_buttons.load(Ordering::Relaxed),
            );
            BRIDGE.freecam_roll_input.store(roll, Ordering::Relaxed);
        } else if BRIDGE.freecam_roll_input.load(Ordering::Relaxed) != 0 {
            BRIDGE.freecam_roll_input.store(0, Ordering::Relaxed);
        }

        let fc_tog_vk = BRIDGE.fc_toggle_vk.load(Ordering::Relaxed) as i32;
        static PREV_FC_TOG: AtomicBool = AtomicBool::new(false);
        let fc_down = fc_tog_vk != 0 && key_down(fc_tog_vk);
        let trigger_fc = fc_down && !PREV_FC_TOG.swap(fc_down, Ordering::Relaxed);
        if !fc_down {
            PREV_FC_TOG.store(false, Ordering::Relaxed);
        }

        let mut quick_triggered: Option<u8> = None;
        if QUICK_HOTKEYS_ACTIVE.load(Ordering::Relaxed) {
            let alt = key_down(0x12);
            static PREV_QUICK_BITS: AtomicU32 = AtomicU32::new(0);
            if alt {
                let mut prev_bits = PREV_QUICK_BITS.load(Ordering::Relaxed);
                for (i, vk) in [(0u32, 0x48), (2, 0x56), (3, 0x54)] {
                    let bit = 1u32 << i;
                    let down = key_down(vk);
                    if down && (prev_bits & bit) == 0 && quick_triggered.is_none() {
                        quick_triggered = Some(i as u8);
                    }
                    if down {
                        prev_bits |= bit;
                    } else {
                        prev_bits &= !bit;
                    }
                }
                PREV_QUICK_BITS.store(prev_bits, Ordering::Relaxed);
            } else if PREV_QUICK_BITS.load(Ordering::Relaxed) != 0 {
                PREV_QUICK_BITS.store(0, Ordering::Relaxed);
            }
        }

        if !trigger_reload
            && !open
            && !was_open_key
            && !trigger_f6
            && !trigger_fc
            && quick_triggered.is_none()
        {
            if PENDING_WHEEL.load(Ordering::Relaxed) != 0 {
                PENDING_WHEEL.store(0, Ordering::Relaxed);
            }
            return;
        }

        let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
        if trigger_reload {
            rt.state.hot_reload_all();
            rt.renderer.clear_preview_cache();
        }
        if trigger_f6 {
            let shift_held = key_down(0x10);
            if shift_held || !rt.state.is_open {
                rt.state.trigger_waypoint_hotkey(shift_held);
            }
        }
        if trigger_fc && !rt.state.is_open {
            rt.state.trigger_freecam_toggle_hotkey();
        }
        if let Some(qidx) = quick_triggered && !rt.state.is_open && rt.state.cfg.quick_hotkeys {
            rt.state.run_quick_hotkey(qidx);
        }
        if open || was_open_key {
            let Runtime { state, timer, .. } = &mut *rt;
            timer.step(open, false, false, false, false, false, false, false, false, false, state);
        }
        sync_capture_flags(&rt.state);
        return;
    }

    if BRIDGE.freecam_roll_input.load(Ordering::Relaxed) != 0 {
        BRIDGE.freecam_roll_input.store(0, Ordering::Relaxed);
    }

    let up = key_down(0x26) || key_down(0x68); // Up Arrow / Numpad 8
    let down = key_down(0x28) || key_down(0x62); // Down Arrow / Numpad 2
    let left = key_down(0x25) || key_down(0x64); // Left Arrow / Numpad 4
    let right = key_down(0x27) || key_down(0x66); // Right Arrow / Numpad 6
    let select = key_down(0x0D) || key_down(0x65); // Enter / Numpad 5
    let back = key_down(0x08) || key_down(0x60); // Backspace / Numpad 0
    let fav = key_down(0x46); // F = Favorite / Unfavorite
    let reset = key_down(0x52); // R = Reset to Default

    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
    if trigger_reload {
        rt.state.hot_reload_all();
        rt.renderer.clear_preview_cache();
    }

    // 0. If awaiting a live "Press Any Key" FreeCam keybind capture, wait for Enter release
    //    then capture the very next pressed key (Esc cancels, Backspace clears to None)!
    if rt.state.pending_rebind.is_some() {
        static WAIT_RELEASE: AtomicBool = AtomicBool::new(true);
        if WAIT_RELEASE.load(Ordering::Relaxed) {
            if !key_down(0x0D) && !key_down(0x65) && !key_down(0x01) {
                WAIT_RELEASE.store(false, Ordering::Relaxed);
            }
            sync_capture_flags(&rt.state);
            return;
        }
        if key_down(0x1B) {
            WAIT_RELEASE.store(true, Ordering::Relaxed);
            arm_capture_close_latch(0x1B);
            rt.state.cancel_rebind();
            sync_capture_flags(&rt.state);
            return;
        }
        if key_down(0x08) {
            WAIT_RELEASE.store(true, Ordering::Relaxed);
            arm_capture_close_latch(0x08);
            rt.state.finish_rebind(0);
            sync_capture_flags(&rt.state);
            return;
        }
        // Scan all standard keyboard virtual-key codes (skip mouse buttons 0x01..0x06, Enter, Esc, Backspace).
        const CANDIDATE_VKS: &[u8] = &[
            0x09, 0x10, 0x11, 0x12, 0x14, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28,
            0x2D, 0x2E, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x41, 0x42,
            0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F, 0x50,
            0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x60, 0x61, 0x62, 0x63,
            0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x6B, 0x6D, 0x6F, 0x70, 0x71, 0x72, 0x73,
            0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x7B,
        ];
        for &vk in CANDIDATE_VKS {
            if key_down(i32::from(vk)) {
                WAIT_RELEASE.store(true, Ordering::Relaxed);
                arm_capture_close_latch(u32::from(vk));
                rt.state.finish_rebind(vk);
                sync_capture_flags(&rt.state);
                return;
            }
        }
        sync_capture_flags(&rt.state);
        return;
    }

    // 1. If an in-menu keyboard text prompt is open, capture typing cleanly!
    static PREV_TEXT_PROMPT_OPEN: AtomicBool = AtomicBool::new(false);
    if rt.state.text_prompt.is_some() {
        sync_capture_flags(&rt.state);
        static PREV_KEYS: Mutex<[bool; 256]> = Mutex::new([false; 256]);
        let mut prev = PREV_KEYS.lock().unwrap_or_else(|e| e.into_inner());
        if !PREV_TEXT_PROMPT_OPEN.swap(true, Ordering::Relaxed) {
            // Seed currently held keys (e.g. Enter that opened the prompt) so they don't
            // instantaneously confirm or inject phantom characters on the opening poll!
            for (vk, slot) in prev.iter_mut().enumerate() {
                *slot = key_down(vk as i32);
            }
            return;
        }
        let edge = |vk: usize, p: &mut [bool; 256]| -> bool {
            let down = key_down(vk as i32);
            let fired = down && !p[vk];
            p[vk] = down;
            fired
        };
        let shift = key_down(0x10);
        let ctrl = key_down(0x11);
        let altgr = key_down(0xA5);
        if edge(0x1B, &mut prev) {
            arm_capture_close_latch(0x1B);
            rt.state.handle_text_input(None, false, false, true);
            PREV_TEXT_PROMPT_OPEN.store(false, Ordering::Relaxed);
            rt.timer.prev_select = key_down(0x0D) || key_down(0x65);
            rt.timer.prev_back = key_down(0x08) || key_down(0x60);
        } else if edge(0x0D, &mut prev) {
            arm_capture_close_latch(0x0D);
            rt.state.handle_text_input(None, false, true, false);
            PREV_TEXT_PROMPT_OPEN.store(false, Ordering::Relaxed);
            rt.timer.prev_select = key_down(0x0D) || key_down(0x65);
            rt.timer.prev_back = key_down(0x08) || key_down(0x60);
        } else if ctrl && !altgr && edge(0x56, &mut prev) {
            // Ctrl+V: paste text (e.g., https://<random>.trycloudflare.com) from Windows clipboard.
            if let Some(clip) = crate::coop::read_from_clipboard() {
                rt.state.handle_text_paste(&clip);
            }
        } else if ctrl && !altgr && edge(0x08, &mut prev) {
            // Ctrl+Backspace: clear prompt buffer quickly before pasting a new link.
            rt.state.handle_text_clear();
        } else if edge(0x08, &mut prev) {
            rt.state.handle_text_input(None, true, false, false);
        } else if !ctrl || altgr {
            // Every key that types something, read through the player's own keyboard layout, so
            // `: [ ] / @` and the rest work on any layout (IP addresses need `:` and `[ ]`).
            let caps = caps_lock_on();
            for vk in TYPING_KEYS.iter().flat_map(|r| r.clone()) {
                if edge(vk, &mut prev)
                    && let Some(c) = typed_char(vk as u32, shift, altgr, caps)
                {
                    rt.state.handle_text_input(Some(c), false, false, false);
                }
            }
        }
        sync_capture_flags(&rt.state);
        return;
    }
    PREV_TEXT_PROMPT_OPEN.store(false, Ordering::Relaxed);
    sync_capture_flags(&rt.state);

    // 2. Quick Hotkey when menu is open (`Shift+F6` jumps directly to Waypoint Manager).
    if trigger_f6 {
        let shift_held = key_down(0x10);
        if shift_held || !rt.state.is_open {
            rt.state.trigger_waypoint_hotkey(shift_held);
        }
    }

    let Runtime { state, timer, .. } = &mut *rt;
    timer.step(open, up, down, left, right, select, back, fav, reset, false, state);

    // Classic GotTwoApples Mouse Support (`Menu::bit_mouse`) while menu is open.
    if state.is_open && state.cfg.mouse_support {
        static PREV_LMB: AtomicBool = AtomicBool::new(false);
        static PREV_RMB: AtomicBool = AtomicBool::new(false);
        let lmb = key_down(0x01);
        let rmb = key_down(0x02);
        let left_click = lmb && !PREV_LMB.swap(lmb, Ordering::Relaxed);
        let right_click = rmb && !PREV_RMB.swap(rmb, Ordering::Relaxed);
        let wheel = PENDING_WHEEL.swap(0, Ordering::Relaxed);

        let mut pt = POINT::default();
        let mut rc = RECT::default();
        // SAFETY: querying cursor + client rect of our own foreground window.
        let ok = unsafe {
            GetCursorPos(&mut pt).is_ok()
                && ScreenToClient(hwnd, &mut pt).as_bool()
                && GetClientRect(hwnd, &mut rc).is_ok()
        };
        let cw = (rc.right - rc.left).max(1);
        let ch = (rc.bottom - rc.top).max(1);
        if ok && pt.x >= 0 && pt.y >= 0 && pt.x < cw && pt.y < ch {
            let cx = ((pt.x as f32 / cw as f32) * CANVAS_W as f32) as i32;
            let cy = ((pt.y as f32 / ch as f32) * CANVAS_H as f32) as i32;
            let prev_cx = PREV_MOUSE_CX.load(Ordering::Relaxed);
            let prev_cy = PREV_MOUSE_CY.load(Ordering::Relaxed);
            if prev_cx == i32::MIN || prev_cy == i32::MIN {
                PREV_MOUSE_CX.store(cx, Ordering::Relaxed);
                PREV_MOUSE_CY.store(cy, Ordering::Relaxed);
            }
            if mouse_hover_should_dispatch(prev_cx, prev_cy, cx, cy, left_click, right_click, wheel) {
                PREV_MOUSE_CX.store(cx, Ordering::Relaxed);
                PREV_MOUSE_CY.store(cy, Ordering::Relaxed);
                state.handle_mouse(cx, cy, left_click, right_click, wheel);
            }
        } else if wheel != 0 || right_click {
            state.handle_mouse(-1, -1, false, right_click, wheel);
        }
    } else {
        PENDING_WHEEL.store(0, Ordering::Relaxed);
        PREV_MOUSE_CX.store(i32::MIN, Ordering::Relaxed);
        PREV_MOUSE_CY.store(i32::MIN, Ordering::Relaxed);
    }
    sync_capture_flags(state);
}

// ---------------------------------------------------------------------------
// Public hooks called by `host-input` (`gameinput.rs`, `pc_kbm.rs`) & `run.rs`
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) fn with_state_mut<R>(f: impl FnOnce(&mut MenyooState) -> R) -> R {
    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
    let out = f(&mut rt.state);
    sync_capture_flags(&rt.state);
    out
}

/// Cleanly shuts down Discord Rich Presence, P2P Co-Op, scripts, Rainbomizer hooks, and all
/// loaded native plugins (`menyoo_plugin_shutdown` + `FreeLibrary`).
pub fn shutdown() {
    discord::shutdown();
    coop::shutdown();
    scripts::stop_all_scripts();
    hook::uninstall_rainbomizer_hooks();
    plugins::unload_all_plugins();
    #[cfg(all(windows, target_arch = "x86_64"))]
    if let Some(slot) = MENU_INPUT_TOKEN.get()
        && let Ok(mut guard) = slot.lock()
    {
        MENU_INPUT_STATE.hold_larp_pad.store(false, Ordering::Release);
        *guard = None;
    }
}

/// Records the mapped title PE base address for GotTwoApples's Engine Inspector &
/// optionally installs the self-validating 5-byte main-thread cheat dispatcher
/// when `MENYOO_DX12_LIVE_HOOKS=1`.
pub fn set_title_image_base(base: usize) {
    BRIDGE.title_image_base.store(base as u64, Ordering::Relaxed);
    #[cfg(all(windows, target_arch = "x86_64"))]
    if base >= 0x10000
        && let Ok(hub) = gottwoapples_hookhub::HookHub::attach_or_create()
    {
        let _ = hub.publish_title_base(base as u64);
    }
    if enabled() && base != 0 {
        let stuff_dir = config::resolve_stuff_dir();
        let rvas = trainer::RvaTable::load(&stuff_dir);
        plugins::sync_rvas(&rvas);
        let auto_hooks = hook::auto_install_env()
            || (PROXY_MODE.load(Ordering::Relaxed)
                && std::env::var("MENYOO_DX12_LIVE_HOOKS").ok().as_deref() != Some("0"));
        let _hook_res = if auto_hooks {
            let res = hook::install(base as u64, &rvas);
            match res {
                Ok(()) => {
                    tracing::info!(
                        base = format_args!("{base:#x}"),
                        callsite = format_args!("{:#x}", rvas.main_tick_callsite),
                        "GotTwoApples 5-byte main-thread cheat dispatcher installed"
                    );
                    if let Ok(mut rt) = runtime().try_lock() {
                        rt.state.rvas = rvas;
                        rt.state.dirty = true;
                    }
                }
                Err(e) => tracing::warn!(reason = e, "GotTwoApples main-thread cheat hook not installed"),
            }
            res
        } else {
            Err("MENYOO_DX12_LIVE_HOOKS not enabled")
        };
    }
}

/// Feeds real Gamepad controller button bitmask (from host input) into GotTwoApples.
/// Exact classic GotTwoApples combo: `RB (0x800) + D-Pad Left (0x100)` toggles open/close.
/// Returns `true` if GotTwoApples is currently open and the caller should suppress menu buttons.
pub fn feed_gamepad_buttons(buttons: u32, pad_connected: bool) -> bool {
    HOST_FEEDS_GAMEPAD.store(pad_connected, Ordering::Relaxed);
    feed_gamepad_buttons_inner(buttons, pad_connected)
}

fn pad_capture_nav_suppress_mask(buttons: u32, pad_connected: bool) -> u32 {
    let held_now = if pad_connected {
        buttons & PAD_CAPTURE_BUTTONS_MASK
    } else {
        0
    };
    if full_keyboard_capture_active() {
        PAD_CAPTURE_PREV_ACTIVE.store(true, Ordering::Release);
        PAD_CAPTURE_NAV_HELD.store(held_now, Ordering::Relaxed);
        return PAD_CAPTURE_BUTTONS_MASK;
    }
    if PAD_CAPTURE_PREV_ACTIVE.swap(false, Ordering::AcqRel) {
        arm_pad_capture_close_latch();
        PAD_CAPTURE_NAV_HELD.fetch_or(held_now, Ordering::Relaxed);
        return PAD_CAPTURE_BUTTONS_MASK;
    }
    if PAD_CAPTURE_CLOSE_ACTIVE.load(Ordering::Acquire) {
        let now = monotonic_ms();
        let max_ms = PAD_CAPTURE_CLOSE_MAX_MS.load(Ordering::Relaxed);
        if now >= max_ms {
            clear_pad_capture_close_latch();
            return 0;
        }
        if now < PAD_CAPTURE_CLOSE_MIN_MS.load(Ordering::Relaxed) {
            PAD_CAPTURE_NAV_HELD.store(held_now, Ordering::Relaxed);
            return PAD_CAPTURE_BUTTONS_MASK;
        }
        let prev_held = PAD_CAPTURE_NAV_HELD.load(Ordering::Relaxed);
        let still_held = prev_held & held_now;
        PAD_CAPTURE_NAV_HELD.store(still_held, Ordering::Relaxed);
        if still_held == 0 {
            maybe_clear_pad_capture_close_latch();
        }
        return still_held;
    }
    0
}

fn feed_gamepad_buttons_inner(buttons: u32, pad_connected: bool) -> bool {
    BRIDGE.pad_connected.store(pad_connected, Ordering::Relaxed);
    if !enabled() {
        BRIDGE.pad_buttons.store(buttons, Ordering::Relaxed);
        return false;
    }
    ensure_input_thread();
    const A: u32 = 0x4;
    const B: u32 = 0x8;
    const X: u32 = 0x10; // Square (PS) / X (Xbox) -> Reset to Default
    const Y: u32 = 0x20; // Triangle (PS) / Y (Xbox) -> Favorite / Unfavorite
    const UP: u32 = 0x40;
    const DOWN: u32 = 0x80;
    const LEFT: u32 = 0x100;
    const RIGHT: u32 = 0x200;
    const RB: u32 = 0x800;

    static PAD_PREV_OPEN: AtomicBool = AtomicBool::new(false);
    static PAD_TIMER: Mutex<PressTimer> = Mutex::new(PressTimer {
        prev_open: false,
        prev_up: false,
        prev_down: false,
        prev_left: false,
        prev_right: false,
        prev_select: false,
        prev_back: false,
        prev_fav: false,
        prev_reset: false,
        held_dir: 0,
        hold_started: None,
        last_repeat: None,
    });

    let nav_suppress = pad_capture_nav_suppress_mask(buttons, pad_connected);
    let effective = buttons & !nav_suppress;
    BRIDGE.pad_buttons.store(effective, Ordering::Relaxed);

    let sync_timer_to_raw = |pt: &mut PressTimer, raw: u32| {
        let r_left = (raw & LEFT) != 0;
        let r_open = (raw & RB != 0) && r_left;
        PAD_PREV_OPEN.store(r_open, Ordering::Relaxed);
        pt.prev_open = r_open;
        pt.prev_up = (raw & UP) != 0;
        pt.prev_down = (raw & DOWN) != 0;
        pt.prev_left = r_left && (raw & RB == 0);
        pt.prev_right = (raw & RIGHT) != 0;
        pt.prev_select = (raw & A) != 0;
        pt.prev_back = (raw & B) != 0;
        pt.prev_fav = (raw & Y) != 0;
        pt.prev_reset = (raw & X) != 0;
        pt.held_dir = 0;
        pt.hold_started = None;
        pt.last_repeat = None;
    };

    // During active `text_prompt` / `awaiting_rebind` (and its post-exit grace window), completely
    // suppress controller navigation & toggle chords so nothing leaks behind the modal!
    if nav_suppress == PAD_CAPTURE_BUTTONS_MASK {
        PAD_TOGGLE_CHORD_ACTIVE.store(false, Ordering::Relaxed);
        let mut pt = PAD_TIMER.lock().unwrap_or_else(|e| e.into_inner());
        sync_timer_to_raw(&mut pt, buttons);
        return true;
    }

    let open = (effective & RB != 0) && (effective & LEFT != 0);
    let left_down = (effective & LEFT) != 0;
    if !pad_connected || !left_down {
        PAD_TOGGLE_CHORD_ACTIVE.store(false, Ordering::Relaxed);
    } else if open {
        PAD_TOGGLE_CHORD_ACTIVE.store(true, Ordering::Relaxed);
    }
    let up = effective & UP != 0;
    let down = effective & DOWN != 0;
    let left = left_down && (effective & RB == 0);
    let right = effective & RIGHT != 0;
    let select = effective & A != 0;
    let back = effective & B != 0;
    let fav = effective & Y != 0;
    let reset = effective & X != 0;

    let was_open_chord = PAD_PREV_OPEN.swap(open, Ordering::Relaxed);
    if open || was_open_chord || BRIDGE.menu_open.load(Ordering::Relaxed) {
        let mut pt = PAD_TIMER.lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
        if rt.state.text_prompt.is_some() || rt.state.pending_rebind.is_some() {
            sync_capture_flags(&rt.state);
            PAD_CAPTURE_NAV_HELD.store(
                if pad_connected { buttons & PAD_CAPTURE_BUTTONS_MASK } else { 0 },
                Ordering::Relaxed,
            );
            BRIDGE
                .pad_buttons
                .store(buttons & !PAD_CAPTURE_BUTTONS_MASK, Ordering::Relaxed);
            PAD_TOGGLE_CHORD_ACTIVE.store(false, Ordering::Relaxed);
            sync_timer_to_raw(&mut pt, buttons);
            return true;
        }
        pt.step(open, up, down, left, right, select, back, fav, reset, true, &mut rt.state);
        // Keep `prev_*` latched for any button still held from capture exit so it cannot fire
        // a phantom edge even if held past the safety timeout.
        if nav_suppress != 0 {
            if (nav_suppress & UP) != 0 { pt.prev_up = true; }
            if (nav_suppress & DOWN) != 0 { pt.prev_down = true; }
            if (nav_suppress & LEFT) != 0 { pt.prev_left = true; }
            if (nav_suppress & RIGHT) != 0 { pt.prev_right = true; }
            if (nav_suppress & A) != 0 { pt.prev_select = true; }
            if (nav_suppress & B) != 0 { pt.prev_back = true; }
            if (nav_suppress & Y) != 0 { pt.prev_fav = true; }
            if (nav_suppress & X) != 0 { pt.prev_reset = true; }
            if (nav_suppress & (RB | LEFT)) != 0 {
                pt.prev_open = (buttons & RB != 0) && (buttons & LEFT != 0);
                PAD_PREV_OPEN.store(pt.prev_open, Ordering::Relaxed);
            }
        }
        sync_capture_flags(&rt.state);
        if rt.state.text_prompt.is_some() || rt.state.pending_rebind.is_some() {
            PAD_CAPTURE_NAV_HELD.store(
                if pad_connected { buttons & PAD_CAPTURE_BUTTONS_MASK } else { 0 },
                Ordering::Relaxed,
            );
            BRIDGE
                .pad_buttons
                .store(buttons & !PAD_CAPTURE_BUTTONS_MASK, Ordering::Relaxed);
        }
    }
    BRIDGE.menu_open.load(Ordering::Relaxed)
        || full_keyboard_capture_active()
        || nav_suppress != 0
}

/// True while GotTwoApples is open (used by `gameinput.rs` for `Menu::DisableControls()`).
pub fn is_open() -> bool {
    enabled() && BRIDGE.menu_open.load(Ordering::Relaxed)
}

#[inline]
fn full_keyboard_capture_active() -> bool {
    TEXT_PROMPT_ACTIVE.load(Ordering::Acquire)
        || BRIDGE.text_prompt_active.load(Ordering::Acquire)
        || AWAITING_REBIND_ACTIVE.load(Ordering::Acquire)
        || BRIDGE.awaiting_rebind.load(Ordering::Relaxed)
}

/// Returns whether `GotTwoApples/menyoo_proxy.log` diagnostic logging is enabled in config.
///
/// The first call in a process also keeps the previous run's log (see [`keep_previous_log`]):
/// `dxgi.dll` asks this before each line it writes, and starts `GotTwoApples.log` afresh with its
/// first line, so this runs before that.
pub fn proxy_log_enabled() -> bool {
    PREVIOUS_LOG_KEPT.call_once(|| {
        let _ = keep_previous_log(&log_dir_at_start());
    });
    BRIDGE.proxy_log_enabled.load(Ordering::Relaxed)
}

static PREVIOUS_LOG_KEPT: std::sync::Once = std::sync::Once::new();

/// The log of this run, and the previous run's kept beside it.
pub const LOG_FILE: &str = "GotTwoApples.log";
pub const PREV_LOG_FILE: &str = "GotTwoApples.prev.log";

/// Whether a log's first bytes show a run in which the trainer attached to the game ("Attached
/// pid=" line). A run that never got that far (a launcher loading `dxgi.dll` too) does not push the
/// last game run's log out.
fn log_is_from_a_run(head: &[u8]) -> bool {
    const MARK: &[u8] = b"] Attached pid=";
    head.windows(MARK.len()).any(|w| w == MARK)
}

/// Renames `dir/GotTwoApples.log` to `GotTwoApples.prev.log` (replacing an older one) when it is a
/// game run's log, so the log of a run that crashed survives the restart. True when it was kept.
pub fn keep_previous_log(dir: &std::path::Path) -> bool {
    use std::io::Read;
    let log = dir.join(LOG_FILE);
    let mut head = Vec::new();
    let read = std::fs::File::open(&log).and_then(|f| f.take(64 * 1024).read_to_end(&mut head));
    if read.is_err() || !log_is_from_a_run(&head) {
        return false;
    }
    std::fs::rename(&log, dir.join(PREV_LOG_FILE)).is_ok()
}

/// The `GotTwoApples` folder `dxgi.dll` logs to: beside the module holding this code (the proxy
/// DLL), else the usual resolution.
fn log_dir_at_start() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
            GetModuleHandleExW,
        };
        let mut module = std::ptr::null_mut();
        let here = log_dir_at_start as fn() -> std::path::PathBuf as *const u16;
        // SAFETY: FROM_ADDRESS takes any address inside a loaded module (this function's own);
        // UNCHANGED_REFCOUNT leaves nothing to release. `module` is written only on success.
        let ok = unsafe {
            GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, here, &mut module)
        };
        if ok != 0 && !module.is_null() {
            let mut buf = [0u16; 1024];
            // SAFETY: `buf` is writable for `buf.len()` u16s; the call writes at most that many.
            let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
            if n > 0 && n < buf.len() {
                let path = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]));
                if let Some(parent) = path.parent() {
                    return config::stuff_dir_in(parent);
                }
            }
        }
    }
    config::resolve_stuff_dir()
}

/// Lock-free gate for per-frame FPS/frametime sampling in `dxgi.dll`:
/// false whenever GotTwoApples is closed and both FPS & Telemetry HUD widgets are disabled!
pub fn wants_fps_telemetry() -> bool {
    enabled()
        && (BRIDGE.menu_open.load(Ordering::Relaxed)
            || DISPLAY_FPS_ACTIVE.load(Ordering::Relaxed)
            || DISPLAY_TELEMETRY_ACTIVE.load(Ordering::Relaxed))
}

/// Lock-free gate for `QueryVideoMemoryInfo` / `K32GetProcessMemoryInfo` OS queries in `dxgi.dll`:
/// true ONLY while GotTwoApples is open OR `display_telemetry` is explicitly enabled!
pub fn wants_memory_telemetry() -> bool {
    enabled()
        && (BRIDGE.menu_open.load(Ordering::Relaxed)
            || DISPLAY_TELEMETRY_ACTIVE.load(Ordering::Relaxed))
}

/// Returns whether Win32 virtual key `vk` should be blocked from reaching the host game.
///
/// - While a GotTwoApples `text_prompt` (e.g. Search / Custom Coords) or keybind rebind is active
///   (plus a brief release latch after closing with `Enter`/`Esc`), blocks the entire keyboard
///   (`0x08..=0xFE`) so typing never moves the player or opens in-game menus.
/// - During normal menu navigation: blocks ONLY the configured open toggle key (`open_vk`,
///   default `F7`) and — while the menu is open — the 4 keyboard Arrow Keys (`VK_LEFT 0x25`,
///   `VK_UP 0x26`, `VK_RIGHT 0x27`, `VK_DOWN 0x28`).
/// - Leaves `WASD`, `Enter`, `Backspace`, `Space`, `Esc`, Numpad, mouse buttons, and all other
///   keys completely untouched for the game during normal menu navigation.
pub fn blocks_game_vk(vk: u32) -> bool {
    if !enabled() {
        return false;
    }
    if full_keyboard_capture_active() {
        return is_keyboard_vk(vk);
    }
    if capture_close_latch_blocks_vk(vk) {
        return true;
    }
    let open_vk = BRIDGE.open_vk.load(Ordering::Relaxed);
    if open_vk != 0 && vk == open_vk {
        return true;
    }
    if !BRIDGE.menu_open.load(Ordering::Relaxed) {
        if blocks_game_crouch() && matches!(vk, 0x11 | 0xA2 | 0x43) {
            return true;
        }
        return freecam_blocks_vk(vk);
    }
    matches!(vk, 0x25..=0x28 | 0x46 | 0x52)
}

/// While FreeCam is active, block its trigger/flight keys from leaking to the game.
fn freecam_blocks_vk(vk: u32) -> bool {
    if vk == 0 {
        return false;
    }
    let loops_ex = hook::active_loop_mask_ex();
    if (loops_ex & hook::LOOP_EX_GRAPPLE_PULL) != 0 {
        let grapple_vk = BRIDGE.fc_grapple_vk.load(Ordering::Relaxed);
        if grapple_vk != 0 {
            if vk == grapple_vk {
                return true;
            }
            if key_down(grapple_vk as i32) {
                let turbo_vk = BRIDGE.fc_turbo_vk.load(Ordering::Relaxed);
                let is_turbo = (turbo_vk == 0x10 && matches!(vk, 0x10 | 0xA0 | 0xA1))
                    || (turbo_vk != 0 && vk == turbo_vk);
                let is_slow = matches!(vk, 0x11 | 0xA2 | 0xA3);
                if is_turbo || is_slow {
                    return true;
                }
            }
        }
    }
    let legacy_flying = (loops_ex & hook::LOOP_EX_DETACHED_CAM) != 0
        || (hook::active_loop_mask() & hook::LOOP_FREECAM_NOCLIP) != 0;
    if !legacy_flying {
        return false;
    }
    let binds = [
        &BRIDGE.fc_fwd_vk,
        &BRIDGE.fc_back_vk,
        &BRIDGE.fc_left_vk,
        &BRIDGE.fc_right_vk,
        &BRIDGE.fc_up_vk,
        &BRIDGE.fc_down_vk,
        &BRIDGE.fc_turbo_vk,
    ];
    matches!(vk, 0x10 | 0x11 | 0xA0..=0xA3 | 0x5A | 0x43)
        || binds.iter().any(|b| b.load(Ordering::Relaxed) == vk)
}

/// Returns whether a Win32 virtual key belongs to GotTwoApples and should be blocked from the game.
pub fn blocks_key(vk: u32) -> bool {
    blocks_game_vk(vk)
}

/// Returns `true` when modal controller button capture is active (`text_prompt` or
/// `awaiting_rebind`, plus its brief post-exit release latch).
pub fn blocks_game_pad_capture() -> bool {
    if !enabled() {
        return false;
    }
    if full_keyboard_capture_active() {
        return true;
    }
    if !PAD_CAPTURE_CLOSE_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let now = monotonic_ms();
    if now >= PAD_CAPTURE_CLOSE_MAX_MS.load(Ordering::Relaxed) {
        clear_pad_capture_close_latch();
        return false;
    }
    if now < PAD_CAPTURE_CLOSE_MIN_MS.load(Ordering::Relaxed) {
        return true;
    }
    if pad_capture_any_held() {
        true
    } else {
        maybe_clear_pad_capture_close_latch();
        false
    }
}

/// Returns the exact `XINPUT_GAMEPAD_*` `wButtons` bitmask that should be cleared from the
/// host game's `XInputGetState` result for controller `user_index` (`0..4`).
///
/// - While a GotTwoApples `text_prompt` or keybind rebind is active (or during its 50 ms post-exit
///   grace window): returns [`XINPUT_CAPTURE_BUTTONS_MASK`] (`0xF33F`: D-Pad + Start/Back +
///   LB/RB + A/B/X/Y), leaving thumbstick clicks (`L3`/`R3`), sticks, and triggers untouched.
/// - After the grace window while captured buttons remain held (capped at 500 ms): keeps masking
///   only those still-held buttons until released (plus D-Pad if the menu is open).
/// - During normal open-menu navigation or an active `RB + D-Pad Left` toggle chord: returns
///   ONLY [`XINPUT_MENU_DPAD_MASK`] (`0x000F`: D-Pad Up/Down/Left/Right).
/// - When closed with no active capture or toggle chord: returns `0`.
pub fn xinput_suppressed_buttons_mask_for(user_index: u32, raw_buttons: u16) -> u16 {
    if !enabled() {
        return 0;
    }
    let slot = if (user_index as usize) < PAD_CAPTURE_XINPUT_HELD.len() {
        user_index as usize
    } else {
        0
    };
    let held_now = raw_buttons & XINPUT_CAPTURE_BUTTONS_MASK;
    if full_keyboard_capture_active() {
        PAD_CAPTURE_PREV_ACTIVE.store(true, Ordering::Release);
        PAD_CAPTURE_XINPUT_HELD[slot].store(held_now, Ordering::Relaxed);
        return XINPUT_CAPTURE_BUTTONS_MASK;
    }
    if PAD_CAPTURE_PREV_ACTIVE.swap(false, Ordering::AcqRel) {
        arm_pad_capture_close_latch();
        PAD_CAPTURE_XINPUT_HELD[slot].fetch_or(held_now, Ordering::Relaxed);
        return XINPUT_CAPTURE_BUTTONS_MASK;
    }
    if PAD_CAPTURE_CLOSE_ACTIVE.load(Ordering::Acquire) {
        let now = monotonic_ms();
        let max_ms = PAD_CAPTURE_CLOSE_MAX_MS.load(Ordering::Relaxed);
        if now >= max_ms {
            clear_pad_capture_close_latch();
        } else if now < PAD_CAPTURE_CLOSE_MIN_MS.load(Ordering::Relaxed) {
            PAD_CAPTURE_XINPUT_HELD[slot].store(held_now, Ordering::Relaxed);
            return XINPUT_CAPTURE_BUTTONS_MASK;
        } else {
            let prev_held = PAD_CAPTURE_XINPUT_HELD[slot].load(Ordering::Relaxed);
            let still_held = prev_held & held_now;
            PAD_CAPTURE_XINPUT_HELD[slot].store(still_held, Ordering::Relaxed);
            if still_held != 0 {
                let mut normal = if BRIDGE.menu_open.load(Ordering::Relaxed) {
                    XINPUT_MENU_DPAD_MASK | XINPUT_MENU_ACTIONS_MASK
                } else if PAD_TOGGLE_CHORD_ACTIVE.load(Ordering::Relaxed) {
                    XINPUT_MENU_DPAD_MASK
                } else {
                    0
                };
                if blocks_game_shoulder_buttons() {
                    normal |= XINPUT_SHOULDERS_MASK;
                }
                return still_held | normal;
            }
            maybe_clear_pad_capture_close_latch();
        }
    }
    let mut mask = if BRIDGE.menu_open.load(Ordering::Relaxed) {
        XINPUT_MENU_DPAD_MASK | XINPUT_MENU_ACTIONS_MASK
    } else if PAD_TOGGLE_CHORD_ACTIVE.load(Ordering::Relaxed) {
        XINPUT_MENU_DPAD_MASK
    } else {
        0
    };
    if blocks_game_shoulder_buttons() {
        mask |= XINPUT_SHOULDERS_MASK;
    }
    if blocks_game_crouch() {
        mask |= 0x2000; // XINPUT_GAMEPAD_B (Xbox B / PlayStation Circle = Crouch)
    }
    mask
}

/// Returns `true` when on-foot crouch inputs (`Circle`/`B`, `Ctrl`/`C`) should be suppressed
/// while Red Hulk Mode is active so the non-protagonist model never enters a broken crouch state.
pub fn blocks_game_crouch() -> bool {
    enabled() && !BRIDGE.menu_open.load(Ordering::Relaxed) && hook::red_hulk_blocks_crouch()
}

/// Returns `true` when LB/RB (L1/R1) should be suppressed from the host game so holding
/// `LB + RB` to fly in Grapple FreeCam never opens the in-game weapon wheel.
pub fn blocks_game_shoulder_buttons() -> bool {
    enabled() && (hook::active_loop_mask_ex() & hook::LOOP_EX_GRAPPLE_PULL) != 0
}

/// The larp hold blocks D-pad/A/B along with LB/RB, so with FreeCam on it only holds
/// while a shoulder button is actually down (about to fly), not the whole time FreeCam is on.
fn grapple_shoulders_held() -> bool {
    const PAD_LB: u32 = 0x0400;
    const PAD_RB: u32 = 0x0800;
    blocks_game_shoulder_buttons()
        && BRIDGE.pad_buttons.load(Ordering::Relaxed) & (PAD_LB | PAD_RB) != 0
}

/// Convenience wrapper around [`xinput_suppressed_buttons_mask_for`] for controller slot `0`.
pub fn xinput_suppressed_buttons_mask(raw_buttons: u16) -> u16 {
    xinput_suppressed_buttons_mask_for(0, raw_buttons)
}

/// Returns `true` when Controller D-Pad bits (`0x000F`: Up/Down/Left/Right) should be masked
/// from the host game's `XInputGetState`: while GotTwoApples is open, while the `RB + D-Pad Left`
/// toggle chord is active (until `D-Pad Left` releases), or during modal input capture.
pub fn blocks_game_dpad() -> bool {
    if !enabled() {
        return false;
    }
    BRIDGE.menu_open.load(Ordering::Relaxed)
        || PAD_TOGGLE_CHORD_ACTIVE.load(Ordering::Relaxed)
        || blocks_game_pad_capture()
}

/// Returns `true` when `WM_CHAR` / `WM_SYSCHAR` should be swallowed from the host game:
/// ONLY while a GotTwoApples `text_prompt` or keybind rebind is active (plus its brief close latch).
pub fn blocks_game_char() -> bool {
    if !enabled() {
        return false;
    }
    full_keyboard_capture_active() || capture_close_latch_blocks_char()
}

pub fn fps_cap() -> u32 {
    if !enabled() {
        return 0;
    }
    BRIDGE.fps_cap.load(Ordering::Relaxed)
}

/// Lock-free Vision Hax / Color Grading parameters for `over::record_postfx`.
/// Returns `None` when stock (zero GPU pass overhead!).
pub fn live_postfx_params() -> Option<PostFxParams> {
    if !enabled() {
        return None;
    }
    let params = PostFxParams {
        mode: BRIDGE.vision_preset.load(Ordering::Relaxed) as u32,
        strength: f32::from_bits(BRIDGE.vision_strength_bits.load(Ordering::Relaxed)),
        exposure: f32::from_bits(BRIDGE.postfx_exposure_bits.load(Ordering::Relaxed)),
        contrast: f32::from_bits(BRIDGE.postfx_contrast_bits.load(Ordering::Relaxed)),
        saturation: f32::from_bits(BRIDGE.postfx_saturation_bits.load(Ordering::Relaxed)),
        time_sec: START_INSTANT
            .get_or_init(Instant::now)
            .elapsed()
            .as_secs_f32(),
        _pad0: 0.0,
        _pad1: 0.0,
    };
    params.is_active().then_some(params)
}

/// Advances GotTwoApples's presented-frame counter once per swapchain Present (even when closed).
pub fn note_present_frame() {
    if enabled() {
        ensure_input_thread();
        HOST_NOTES_PRESENT.store(true, Ordering::Relaxed);
        BRIDGE.frame_count.fetch_add(1, Ordering::Relaxed);
    }
}

/// Records the active Vision Hax full-screen Post-FX shader pass directly onto the swapchain
/// backbuffer (if a filter is enabled). Expects `back` in `D3D12_RESOURCE_STATE_RENDER_TARGET`
/// and returns it in `D3D12_RESOURCE_STATE_RENDER_TARGET`.
pub fn record_present_postfx(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
) -> bool {
    if !enabled() {
        return false;
    }
    let Some(params) = live_postfx_params() else {
        return false;
    };
    d3d12_quad::record_postfx_on_backbuffer(device, list, back, format, params)
}

/// Tracks whether the previous composited frame drew custom SDK v2 plugin 2D HUD commands
/// or IPv6 P2P Co-Op 3D peer nametags, so turning them off triggers one clean transparent clear frame.
static PREV_PLUGIN_DRAWS: AtomicBool = AtomicBool::new(false);

/// True if GotTwoApples has anything to composite on top of this frame.
/// Uses lock-free `AtomicBool` checks so closed-state overhead is ~0.5 ns (`0.00 ms` GPU!).
pub fn has_overlay_to_draw() -> bool {
    if !enabled() {
        return false;
    }
    ensure_input_thread();
    BRIDGE.overlay_active.load(Ordering::Acquire)
        || plugins::has_plugin_draw_cmds()
        || coop::should_draw_nametags()
        || coop::has_notices()
        || PREV_PLUGIN_DRAWS.load(Ordering::Relaxed)
        || scripts::has_running_scripts()
        || gpu::composited_png_pending()
}

/// Called inside the host's swapchain Present path while `back` is in
/// `D3D12_RESOURCE_STATE_RENDER_TARGET`.
pub fn record_present_overlay(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    size: (u32, u32),
) -> bool {
    if !enabled() {
        return false;
    }
    ensure_input_thread();
    if !HOST_NOTES_PRESENT.load(Ordering::Relaxed) {
        BRIDGE.frame_count.fetch_add(1, Ordering::Relaxed);
    }

    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    rt.state.tick_animations(now);
    sync_capture_flags(&rt.state);
    let has_ext_draws = plugins::has_plugin_draw_cmds() || coop::should_draw_nametags();
    let had_ext_draws = PREV_PLUGIN_DRAWS.load(Ordering::Relaxed);
    let need_ext_clear = had_ext_draws && !has_ext_draws;
    if !rt.state.has_visible_hud() && !has_ext_draws && !need_ext_clear {
        drop(rt);
        if gpu::composited_png_pending() {
            gpu::step_composited_snapshot_only(device, list, back);
            return true;
        }
        return false;
    }
    // Match physical overlay canvas & GPU texture 1:1 to the live DX12 backbuffer
    // resolution (e.g. 2560x1440, 3840x2160, 3440x1440) so text and edges render razor-sharp
    // with zero bilinear upscaling blur.
    let resized = rt.renderer.set_output_size(size.0, size.1);
    let canvas_size = (rt.renderer.canvas.width, rt.renderer.canvas.height);
    // Re-rasterize on dirty flag, live SDK v2 plugin 2D draws, or P2P Co-Op 3D nametags
    // (throttled to ~30 Hz), or immediately if the GPU surface was just created / recreated,
    // the swapchain resolution changed, or external HUD elements just turned off.
    let need_gpu_upload =
        resized || gpu::surface_needs_upload(device, canvas_size.0, canvas_size.1);
    let should_render = need_gpu_upload
        || need_ext_clear
        || ((rt.state.dirty || has_ext_draws)
            && now.duration_since(rt.last_render) >= Duration::from_millis(32));
    if should_render {
        rt.state.dirty = false;
        rt.last_render = now;
        PREV_PLUGIN_DRAWS.store(has_ext_draws, Ordering::Relaxed);
        let Runtime { state, renderer, .. } = &mut *rt;
        renderer.render(state);
    }
    let dirty_pixels = should_render.then_some(rt.renderer.canvas.pixels.as_slice());
    let dirty_rect = if need_gpu_upload {
        None
    } else {
        rt.renderer.last_upload_rect()
    };
    gpu::record_overlay_rect(
        device,
        list,
        back,
        format,
        size,
        canvas_size,
        dirty_pixels,
        dirty_rect,
    )
}

/// Cached optional real DirectX 12 3D gameplay backdrop PNG (`frame-3655.png` / `backdrop.png`)
/// so `menyoo-preview` showcases GotTwoApples + real Vision Hax shaders offline!
fn cached_preview_backdrop(stuff_dir: &std::path::Path) -> Option<&'static [u32]> {
    static BACKDROP: OnceLock<Option<Vec<u32>>> = OnceLock::new();
    BACKDROP
        .get_or_init(|| {
            let p = postfx::find_default_backdrop(stuff_dir)?;
            postfx::load_png_backdrop(&p, CANVAS_W, CANVAS_H)
        })
        .as_deref()
}

/// Renders one composited preview frame over a real DirectX 12 backdrop (if found on disk)
/// with live Vision Hax CPU Post-FX shaders applied, or a neon sunset gradient fallback.
/// Launches the standalone interactive Win32 preview window.
pub fn run_preview_window() {
    gpu::run_interactive_preview();
}

pub(crate) fn render_preview_frame() -> Option<Vec<u32>> {
    poll_keyboard_now();
    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    rt.state.tick_animations(now);
    let postfx = rt.state.current_postfx();
    let stuff_dir = rt.state.stuff_dir.clone();
    let Runtime { state, renderer, .. } = &mut *rt;
    renderer.render(state);

    let mut out = if let Some(bg) = cached_preview_backdrop(&stuff_dir) {
        bg.to_vec()
    } else {
        let mut grad = vec![0u32; CANVAS_W * CANVAS_H];
        for y in 0..CANVAS_H {
            let vf = y as f32 / CANVAS_H as f32;
            let bg_r = (24.0 + 108.0 * (1.0 - (vf - 0.56).abs() * 1.9).max(0.0)) as u32;
            let bg_g = (18.0 + 44.0 * (1.0 - vf)) as u32;
            let bg_b = (52.0 + 76.0 * (1.0 - vf * 0.65)) as u32;
            let px = 0xFF00_0000 | (bg_r << 16) | (bg_g << 8) | bg_b;
            grad[y * CANVAS_W..(y + 1) * CANVAS_W].fill(px);
        }
        grad
    };

    if postfx.is_active() {
        postfx::apply_cpu_postfx(&mut out, CANVAS_W, CANVAS_H, postfx);
    }

    for i in 0..(CANVAS_W * CANVAS_H) {
        let bg_px = out[i];
        let bg_r = (bg_px >> 16) & 0xFF;
        let bg_g = (bg_px >> 8) & 0xFF;
        let bg_b = bg_px & 0xFF;

        let p = renderer.canvas.pixels[i];
        let sa = (p >> 24) & 0xFF;
        if sa == 0 {
            continue;
        }
        let sr = (p >> 16) & 0xFF;
        let sg = (p >> 8) & 0xFF;
        let sb = p & 0xFF;
        let inv = 255 - sa;
        let r = (sr + (bg_r * inv + 127) / 255).min(255);
        let g = (sg + (bg_g * inv + 127) / 255).min(255);
        let b = (sb + (bg_b * inv + 127) / 255).min(255);
        out[i] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
    }
    Some(out)
}

/// Serializes unit tests across modules that mutate global `BRIDGE` / input-capture atomics.
#[cfg(test)]
pub(crate) static TEST_INPUT_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_previous_runs_log_is_kept_and_a_launchers_is_not() {
        let dir = std::env::temp_dir().join(format!("gottwoapples-log-keep-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (log, prev) = (dir.join(LOG_FILE), dir.join(PREV_LOG_FILE));
        // No log yet: nothing to keep.
        assert!(!keep_previous_log(&dir));
        // A game run's log replaces an older kept one.
        std::fs::write(&prev, "older run").unwrap();
        std::fs::write(&log, "[GotTwoApples] Loaded dxgi.dll proxy\n[GotTwoApples] Attached pid=28544 exe=larp.exe\nCo-op: crash run\n").unwrap();
        assert!(keep_previous_log(&dir));
        assert!(!log.exists());
        assert!(std::fs::read_to_string(&prev).unwrap().contains("crash run"));
        // A run that never attached (a launcher loading dxgi.dll): the kept log stays.
        std::fs::write(&log, "[GotTwoApples] Loaded dxgi.dll proxy\n[GotTwoApples] Skipped non-DX12 swapchain\n").unwrap();
        assert!(!keep_previous_log(&dir));
        assert!(log.exists());
        assert!(std::fs::read_to_string(&prev).unwrap().contains("crash run"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_menyoo_main_postfx_banners_and_mouse_cleanly() {
        let _guard = TEST_INPUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = MenyooState::new();
        state.open_menu();
        let mut renderer = MenyooRenderer::new();
        renderer.render(&state);
        let non_zero = renderer.canvas.pixels.iter().filter(|&&p| p != 0).count();
        assert!(non_zero > 50_000, "expected substantial GotTwoApples UI coverage, got {non_zero}");

        // Verify mouse hit-testing moves selection onto row 4 (Weapon Options) cleanly.
        let menu_x = ((0.06 + state.cfg.menu_pos_x) * CANVAS_W as f32).round() as i32;
        let list_y = ((0.159 + state.cfg.menu_pos_y) * CANVAS_H as f32).round() as i32;
        state.handle_mouse(menu_x + 120, list_y + 4 * 38 + 15, false, false, 0);
        assert_eq!(state.current_op, 4);

        // Verify PostFxParams bypass when stock and active when thermal/graded.
        assert!(!PostFxParams::default().is_active());
        let thermal = PostFxParams {
            mode: 2,
            strength: 0.90,
            ..PostFxParams::default()
        };
        assert!(thermal.is_active());

        // Verify exact native engine 9 32m sector-packed world XYZ pack/unpack round-trip!
        for sample in [
            [1420.4f32, -1840.2, 12.5],
            [-3150.75, 3920.25, 310.0],
            [0.0, 0.0, 0.0],
            [-15.25, -31.9, -4.5],
        ] {
            let packed = trainer::pack_sector_pos(sample);
            let unpacked = trainer::unpack_sector_pos(packed);
            assert!((unpacked[0] - sample[0]).abs() < 1e-3, "X mismatch: {unpacked:?} vs {sample:?}");
            assert!((unpacked[1] - sample[1]).abs() < 1e-3, "Y mismatch: {unpacked:?} vs {sample:?}");
            assert!((unpacked[2] - sample[2]).abs() < 1e-3, "Z mismatch: {unpacked:?} vs {sample:?}");
        }

        // Verify cleanroom RVA JSON loader (Schema v4) against an ephemeral temp file.
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("rvas.json"),
            r#"{ "schema_version": 4,
                 "globals": { "local_player_ped": "0x1234", "weather_struct": "0x5678",
                              "model_info_buckets": "0x9000", "ped_density_mult_1": "0xA000" },
                 "functions": { "set_entity_damage_proof": "0xB000", "commit_veh_color": "0xC000" },
                 "builtin_cheat_vehicles": [{ "name": "TestCar", "hash64": "0xAABBCCDD11223344" }] }"#,
        )
        .expect("write rvas");
        let tbl = trainer::RvaTable::load(tmp.path());
        assert!(tbl.loaded);
        assert_eq!(tbl.local_player_ped, 0x1234);
        assert_eq!(tbl.weather_struct, 0x5678);
        assert_eq!(tbl.model_info_buckets, 0x9000);
        assert_eq!(tbl.ped_density_mult_1, 0xA000);
        assert_eq!(tbl.fn_set_entity_damage_proof, 0xB000);
        assert_eq!(tbl.fn_commit_veh_color, 0xC000);
        assert_eq!(tbl.builtin_vehicles.len(), 1);
        assert_eq!(tbl.builtin_vehicles[0].hash64, 0xAABB_CCDD_1122_3344);

        // Verify Rainbow HSV -> normalized RGB conversion for live vehicle paint.
        let red = trainer::hsv_to_rgb_f32(0.0, 1.0, 1.0);
        let green = trainer::hsv_to_rgb_f32(120.0, 1.0, 1.0);
        let cyan = trainer::hsv_to_rgb_f32(180.0, 1.0, 1.0);
        assert!((red[0] - 1.0).abs() < 1e-4 && red[1].abs() < 1e-4 && red[2].abs() < 1e-4);
        assert!(green[0].abs() < 1e-4 && (green[1] - 1.0).abs() < 1e-4 && green[2].abs() < 1e-4);
        assert!(cyan[0].abs() < 1e-4 && (cyan[1] - 1.0).abs() < 1e-4 && (cyan[2] - 1.0).abs() < 1e-4);

        // Verify Favourites.ini round-trip persistence.
        let favs = vec![menu::SavedCoord {
            name: "Harbor Pier".into(),
            coords: [12.5, -34.0, 9.25],
        }];
        trainer::save_favourites(tmp.path(), &favs).expect("save favs");
        let loaded = trainer::load_favourites(tmp.path());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "Harbor Pier");

        // Verify custom theme save/list/load & text prompt coordinate parsing.
        trainer::save_custom_theme(tmp.path(), "Neon Gold", &state.cfg).expect("save custom theme");
        let listed = trainer::list_custom_themes(tmp.path());
        assert_eq!(listed, vec!["Neon Gold".to_owned()]);
        let mut cfg_copy = config::MenyooConfig::default();
        assert!(trainer::load_custom_theme(tmp.path(), "Neon Gold", &mut cfg_copy));

        state.open_text_prompt(menu::TextPromptKind::CustomCoords);
        if let Some(p) = state.text_prompt.as_mut() {
            p.buffer = "420.5, -910.0, 33.2".into();
        }
        state.handle_text_input(None, false, true, false);
        assert!((state.custom_coords[0] - 420.5).abs() < 0.01);
        assert!((state.custom_coords[1] + 910.0).abs() < 0.01);

        // Verify Schema v5 RVA JSON loader, ExplosionArgs 16-byte layout, and all 10 live features!
        std::fs::write(
            tmp.path().join("rvas.json"),
            r#"{ "schema_version": 5,
                 "globals": {
                   "object_pool": "0x1111", "waypoint_active": "0x2222", "waypoint_pos": "0x2230",
                   "gps_waypoint_active": "0x3333", "gps_waypoint_pos": "0x3340",
                   "item_info_table": "0x4444", "weapon_info_table": "0x5555", "item_info_base": "0x6666"
                 },
                 "offsets": { "ped_damage_mult_off": "0xcb8", "ped_config_flags_override": "0x9c" },
                 "functions": {
                   "set_entity_alpha": "0x7000", "reset_entity_alpha": "0x7010",
                   "get_ped_config_flags_comp": "0x7020", "get_ped_damage_comp": "0x7030",
                   "get_net_player": "0x7040", "set_police_ignore_player": "0x7050",
                   "set_everyone_ignore_player": "0x7060", "create_object": "0x7070",
                   "object_params_init": "0x7072", "create_object_direct": "0x7074",
                   "destroy_entity": "0x7080", "request_model_by_id": "0x7090",
                   "has_model_loaded": "0x70a0", "add_explosion": "0x70b0",
                   "expl_substruct_ctor": "0x70c0", "give_weapon_to_ped": "0x70d0",
                   "give_weapon_inner": "0x70d4",
                   "equip_ped_weapon": "0x70e0", "set_weapon_infinite_ammo": "0x70f0",
                   "set_weapon_ammo_in_clip": "0x7100", "refill_weapon_clip": "0x7110"
                 } }"#,
        )
        .expect("write v5 rvas");
        let v5 = trainer::RvaTable::load(tmp.path());
        assert!(v5.loaded);
        assert_eq!(v5.object_pool, 0x1111);
        assert_eq!(v5.waypoint_active, 0x2222);
        assert_eq!(v5.weapon_info_table, 0x5555);
        assert_eq!(v5.fn_give_weapon_to_ped, 0x70d0);
        assert_eq!(v5.fn_give_weapon_inner, 0x70d4);
        assert_eq!(v5.fn_object_params_init, 0x7072);
        assert_eq!(v5.fn_create_object_direct, 0x7074);
        assert_eq!(v5.fn_set_weapon_infinite_ammo, 0x70f0);
        assert_eq!(v5.fn_add_explosion, 0x70b0);
        assert_eq!(v5.fn_create_object, 0x7070);
        assert_eq!(v5.fn_get_ped_damage_comp, 0x7030);
        assert_eq!(v5.ped_damage_mult_off, 0xcb8);
        assert!(v5.populated_count() >= 27);

        // Verify 16-byte-aligned CExplosionArgs & CObjectCreationParams invariants
        assert_eq!(size_of::<trainer::ExplosionArgs>(), 0x160);
        assert_eq!(align_of::<trainer::ExplosionArgs>(), 16);
        assert_eq!(size_of::<trainer::ObjectCreationParams>(), 0x100);
        assert_eq!(align_of::<trainer::ObjectCreationParams>(), 16);
        assert_eq!(align_of::<trainer::Vec4A>(), 16);
        let expl = trainer::build_explosion_args(4, [10.0, -20.0, 5.5], 0, &v5);
        assert_eq!(i32::from_le_bytes(expl.raw[0..4].try_into().unwrap()), 4);
        assert!((f32::from_le_bytes(expl.raw[0x10..0x14].try_into().unwrap()) - 10.0).abs() < 1e-4);
        assert!((f32::from_le_bytes(expl.raw[0x18..0x1c].try_into().unwrap()) - 5.5).abs() < 1e-4);
        assert_eq!(u64::from_le_bytes(expl.raw[0x50..0x58].try_into().unwrap()), 0x1_0000_0000);
        assert_eq!(u32::from_le_bytes(expl.raw[0xa8..0xac].try_into().unwrap()), 0xFFFC_FFFF);
        assert_eq!(u32::from_le_bytes(expl.raw[0xc4..0xc8].try_into().unwrap()), 8);
        assert_eq!(expl.raw[0x128], 0xFF);
        assert_eq!(u32::from_le_bytes(expl.raw[0x13c..0x140].try_into().unwrap()), 0xFFFF_FFFF);

        // Verify all 10 newly wired features are marked LIVE (`is_live == true`) in the menu tree!
        let check_live = |s: &mut MenyooState, sub: menu::SubmenuId, label: &str| {
            s.current_sub = sub;
            let items = s.build_items();
            let found = items.iter().find(|it| it.label == label);
            assert!(
                found.is_some_and(|it| it.is_live),
                "Expected '{label}' in {sub:?} to be (is_live == true)"
            );
        };
        check_live(&mut state, menu::SubmenuId::MainMenu, "Object Spooner");
        check_live(&mut state, menu::SubmenuId::PlayerOptions, "Invisibility");
        check_live(&mut state, menu::SubmenuId::PlayerOptions, "Seatbelt");
        check_live(&mut state, menu::SubmenuId::PlayerOptions, "Ignored By Everyone");
        check_live(&mut state, menu::SubmenuId::MainMenu, "Teleport");
        check_live(&mut state, menu::SubmenuId::TeleportOptions, "Teleport To Waypoint [F6]");
        check_live(&mut state, menu::SubmenuId::TeleportOptions, "Auto-Teleport To Waypoint");
        check_live(&mut state, menu::SubmenuId::TeleportOptions, "Waypoint Manager [Shift+F6]");
        check_live(&mut state, menu::SubmenuId::WaypointManager, "Teleport To Waypoint [F6]");
        check_live(&mut state, menu::SubmenuId::WaypointManager, "Drop Waypoint By X, Y...");
        check_live(&mut state, menu::SubmenuId::WaypointManager, "Clear Active Waypoint");
        // Verify Shift+F6 opens Waypoint Manager directly with clean Back-stack to Teleport & Waypoints
        state.is_open = false;
        state.trigger_waypoint_hotkey(true);
        assert!(state.is_open);
        assert_eq!(state.current_sub, menu::SubmenuId::WaypointManager);
        state.auto_tp_waypoint = true;
        state.sync_hook_loops();
        assert_ne!(hook::active_loop_mask_ex() & hook::LOOP_EX_AUTO_TP_WAYPOINT, 0);
        state.auto_tp_waypoint = false;
        state.sync_hook_loops();
        check_live(&mut state, menu::SubmenuId::WeaponOptions, "Give Balanced Wheel Loadout");
        check_live(&mut state, menu::SubmenuId::WeaponOptions, "Infinite Ammo");
        check_live(&mut state, menu::SubmenuId::WeaponOptions, "No Reload");
        check_live(&mut state, menu::SubmenuId::WeaponOptions, "One-Hit Kill");
        check_live(&mut state, menu::SubmenuId::WeaponOptions, "Damage Multiplier");
        check_live(&mut state, menu::SubmenuId::ObjectSpooner, "Spooner Mode");
        check_live(&mut state, menu::SubmenuId::FunChaos, "Meteor Shower");

        // Verify new loop bitmask propagation via sync_hook_loops()
        state.player_invisible = true;
        state.player_seatbelt = true;
        state.player_ignored = true;
        state.wep_inf_ammo = true;
        state.wep_no_reload = true;
        state.wep_one_hit = true;
        state.meteor_shower = true;
        state.spooner_mode = true;
        state.sync_hook_loops();
        let m = hook::active_loop_mask();
        assert_ne!(m & hook::LOOP_INVISIBLE, 0);
        assert_ne!(m & hook::LOOP_SEATBELT, 0);
        assert_ne!(m & hook::LOOP_IGNORED_BY_ALL, 0);
        assert_ne!(m & hook::LOOP_INF_AMMO, 0);
        assert_ne!(m & hook::LOOP_NO_RELOAD, 0);
        assert_ne!(m & hook::LOOP_ONE_HIT_KILL, 0);
        assert_ne!(m & hook::LOOP_METEOR_SHOWER, 0);
        assert_ne!(m & hook::LOOP_SPOONER_MODE, 0);
        // Also verify Spooner HUD renders cleanly without panics when Spooner Mode is active
        renderer.render(&state);
        state.spooner_mode = false;
        state.sync_hook_loops();

        // Optional visual verification dump over real DirectX 12 `frame-3655.png` when `MENYOO_DUMP_DIR` is set!
        if let Ok(dir) = std::env::var("MENYOO_DUMP_DIR") {
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&dir);
            let bg = postfx::find_default_backdrop(&state.stuff_dir)
                .and_then(|p| postfx::load_png_backdrop(&p, CANVAS_W, CANVAS_H));

            // 1. Pure 1:1 MAFINS GotTwoApples Classic Cyan Main Menu over real DirectX 12 3D frame!
            state.cfg = config::MenyooConfig::default();
            state.current_sub = menu::SubmenuId::MainMenu;
            state.current_op = 0;
            renderer.render(&state);
            let _ = render::write_preview_bmp_over(
                &renderer.canvas,
                bg.as_deref(),
                PostFxParams::default(),
                &dir.join("menyoo_1to1_main.bmp"),
            );

            // 2. Classic Armory shop banner + rankglobe_21x21_colour green/red toggles!
            state.current_sub = menu::SubmenuId::WeaponOptions;
            state.wep_inf_ammo = true;
            state.current_op = 1;
            renderer.render(&state);
            let _ = render::write_preview_bmp_over(
                &renderer.canvas,
                bg.as_deref(),
                PostFxParams::default(),
                &dir.join("menyoo_1to1_weapons.bmp"),
            );

            // 3. Studio Presets submenu + Golden Hour 2.39:1 + Breaking News Live Feed ticker + Delay Badge!
            state.current_sub = menu::SubmenuId::StudioPresets;
            state.current_op = 1;
            state.cfg.cinematic_bars = true;
            state.toasts.clear();
            state.push_toast(
                "Feed",
                "",
                "Golden hour preset on.",
                Duration::from_secs(8),
                false,
            );
            renderer.render(&state);
            let _ = render::write_preview_bmp_over(
                &renderer.canvas,
                bg.as_deref(),
                PostFxParams { mode: 4, strength: 0.80, ..PostFxParams::default() },
                &dir.join("menyoo_1to1_quirks_trailer1.bmp"),
            );

            // 4. Vehicle Spawner with Metro Garage shop banner + scrolling footer arrows!
            state.cfg.cinematic_bars = false;
            state.toasts.clear();
            state.current_sub = menu::SubmenuId::VehicleSpawner;
            state.current_op = 0;
            renderer.render(&state);
            let _ = render::write_preview_bmp_over(
                &renderer.canvas,
                bg.as_deref(),
                PostFxParams::default(),
                &dir.join("menyoo_1to1_vehicles.bmp"),
            );
        }
    }

    #[test]
    fn gamepad_rb_dpad_left_toggles_open_and_close_repeatedly() {
        let _guard = TEST_INPUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        PREVIEW_FORCED.store(true, Ordering::Release);
        const RB_LEFT: u32 = 0x800 | 0x100;
        const LEFT: u32 = 0x100;
        const DOWN: u32 = 0x80;
        // Start closed
        with_state_mut(|s| s.close_menu());
        assert!(!feed_gamepad_buttons_inner(0, true));
        assert!(!blocks_game_dpad());

        // Plain D-Pad Left while closed must NOT suppress game D-Pad
        assert!(!feed_gamepad_buttons_inner(LEFT, true));
        assert!(!blocks_game_dpad());
        assert!(!feed_gamepad_buttons_inner(0, true));

        // Cycle 1: press RB+Left -> opens, release -> stays open, press Down -> stays open
        assert!(feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(blocks_game_dpad());
        assert!(feed_gamepad_buttons_inner(0, true));
        assert!(blocks_game_dpad());
        assert!(feed_gamepad_buttons_inner(DOWN, true));
        assert!(blocks_game_dpad());
        assert!(feed_gamepad_buttons_inner(0, true));

        // Close with RB+Left: D-Pad stays suppressed while RB+Left (or trailing Left) is held!
        assert!(!feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(blocks_game_dpad(), "D-Pad Left must stay suppressed during closing toggle chord");
        assert!(!feed_gamepad_buttons_inner(LEFT, true));
        assert!(
            blocks_game_dpad(),
            "D-Pad Left must stay suppressed if RB is released slightly before D-Pad Left"
        );
        assert!(!feed_gamepad_buttons_inner(0, true));
        assert!(!blocks_game_dpad());

        // Cycle 2: press RB+Left again -> MUST re-open cleanly!
        assert!(feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(feed_gamepad_buttons_inner(0, true));

        // Close cleanly
        assert!(!feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(!feed_gamepad_buttons_inner(0, true));
        assert!(!blocks_game_dpad());
    }

    #[test]
    fn typed_char_gives_address_symbols_on_english_layouts() {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
        // SAFETY: plain Win32 query of this thread's layout.
        let lang = unsafe { GetKeyboardLayout(0) }.0 as usize & 0xFFFF;
        if lang != 0x0409 && lang != 0x0809 {
            return; // Symbols sit on other keys in other layouts.
        }
        let typed: String = [(0x31, false), (0x39, false), (0xBE, false), (0x32, false), (0xBA, true), (0xDB, false), (0xDD, false), (0x41, false), (0x41, true), (0x65, false), (0xBF, false)]
            .iter()
            .filter_map(|&(vk, shift)| typed_char(vk, shift, false, false))
            .collect();
        assert_eq!(typed, "19.2:[]aA5/");
        assert_eq!(typed_char(0x70, false, false, false), None, "F1 types nothing");
        assert_eq!(typed_char(0x41, false, false, true), Some('A'), "caps lock");
    }

    #[test]
    fn blocks_game_vk_arrows_open_key_and_text_prompt_isolation() {
        let _guard = TEST_INPUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        PREVIEW_FORCED.store(true, Ordering::Release);
        clear_capture_close_latch();
        BRIDGE.awaiting_rebind.store(false, Ordering::Relaxed);
        BRIDGE.open_vk.store(0x76, Ordering::Relaxed); // VK_F7
        PAD_TOGGLE_CHORD_ACTIVE.store(false, Ordering::Relaxed);

        // Verify unhooked OS input resolver succeeds on Windows.
        assert!(resolve_real_get_async_key_state().is_some());

        // 1. Menu CLOSED: only open_vk is blocked; arrows, WASD, Enter, Esc, char & D-Pad pass through.
        with_state_mut(|s| {
            s.text_prompt = None;
            s.pending_rebind = None;
            s.close_menu();
        });
        assert!(blocks_game_vk(0x76));
        for vk in [0x25u32, 0x26, 0x27, 0x28, 0x57, 0x41, 0x53, 0x44, 0x0D, 0x08, 0x20, 0x1B] {
            assert!(!blocks_game_vk(vk), "expected vk {vk:#x} unblocked while closed");
        }
        assert!(!blocks_game_char());
        assert!(!blocks_game_dpad());

        // 2. Menu OPEN (normal navigation): ONLY Arrow Keys (0x25..=0x28) + open_vk are blocked!
        with_state_mut(|s| s.open_menu());
        for vk in [0x25u32, 0x26, 0x27, 0x28, 0x76] {
            assert!(blocks_game_vk(vk), "expected arrow/open vk {vk:#x} blocked while open");
            assert!(blocks_key(vk), "blocks_key must match blocks_game_vk for {vk:#x}");
        }
        for vk in [
            0x57u32, // W
            0x41,    // A
            0x53,    // S
            0x44,    // D
            0x0D,    // VK_RETURN
            0x08,    // VK_BACK
            0x20,    // VK_SPACE
            0x1B,    // VK_ESCAPE
            0x60,    // Numpad 0
            0x62,    // Numpad 2
            0x64,    // Numpad 4
            0x65,    // Numpad 5
            0x66,    // Numpad 6
            0x68,    // Numpad 8
            0x01,    // VK_LBUTTON
            0x02,    // VK_RBUTTON
        ] {
            assert!(!blocks_game_vk(vk), "must NOT block vk {vk:#x} during normal menu navigation");
        }
        assert!(!blocks_game_char(), "must NOT swallow WM_CHAR during normal menu navigation");
        assert!(blocks_game_dpad(), "must mask Controller D-Pad while menu is open");

        // 3. Text prompt active: ENTIRE keyboard (0x08..=0xFE) + WM_CHAR blocked; mouse untouched!
        with_state_mut(|s| s.open_text_prompt(menu::TextPromptKind::CustomCoords));
        for vk in [
            0x08u32, 0x0D, 0x10, 0x1B, 0x20, 0x25, 0x26, 0x27, 0x28, 0x30, 0x39, 0x41, 0x44,
            0x53, 0x57, 0x5A, 0x60, 0x70, 0xBD, 0xBE, 0xFE,
        ] {
            assert!(blocks_game_vk(vk), "expected vk {vk:#x} blocked during text_prompt");
        }
        for mouse_vk in [0x01u32, 0x02, 0x04, 0x05, 0x06] {
            assert!(!blocks_game_vk(mouse_vk), "mouse vk {mouse_vk:#x} must remain unblocked");
        }
        assert!(blocks_game_char());

        // 4. Closing text prompt with Esc/Enter arms brief release latch so Esc never opens Pause Menu!
        arm_capture_close_latch(0x1B);
        with_state_mut(|s| s.handle_text_input(None, false, false, true));
        assert!(blocks_game_vk(0x1B), "closing Esc must remain suppressed during grace latch");
        assert!(blocks_game_vk(0x0D), "keyboard keys stay suppressed during 50ms close grace");
        assert!(blocks_game_char(), "trailing WM_CHAR suppressed during close grace");
        clear_capture_close_latch();
        assert!(!blocks_game_vk(0x1B));
        assert!(!blocks_game_vk(0x57));
        assert!(!blocks_game_char());
        assert!(blocks_game_vk(0x26)); // Up Arrow still blocked while menu remains open

        // 5. Keybind rebind active: entire keyboard (0x08..=0xFE) + WM_CHAR blocked.
        BRIDGE.awaiting_rebind.store(true, Ordering::Relaxed);
        assert!(blocks_game_vk(0x57));
        assert!(blocks_game_vk(0x1B));
        assert!(blocks_game_vk(0x0D));
        assert!(!blocks_game_vk(0x01));
        assert!(blocks_game_char());

        // Cleanup global state for subsequent tests.
        BRIDGE.awaiting_rebind.store(false, Ordering::Relaxed);
        clear_capture_close_latch();
        with_state_mut(|s| s.close_menu());
    }

    #[test]
    fn controller_suppressed_during_text_prompt_and_rebind_with_release_latch() {
        let _guard = TEST_INPUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        PREVIEW_FORCED.store(true, Ordering::Release);
        clear_capture_close_latch();
        BRIDGE.awaiting_rebind.store(false, Ordering::Relaxed);
        PAD_TOGGLE_CHORD_ACTIVE.store(false, Ordering::Relaxed);

        const PAD_A: u32 = 0x0004;
        const PAD_B: u32 = 0x0008;
        const PAD_DOWN: u32 = 0x0080;
        const PAD_LEFT: u32 = 0x0100;
        const PAD_RB: u32 = 0x0800;
        const PAD_L3: u32 = 0x1000;
        const RB_LEFT: u32 = PAD_RB | PAD_LEFT;

        // Start cleanly open on MainMenu row 0.
        with_state_mut(|s| {
            s.text_prompt = None;
            s.pending_rebind = None;
            s.open_menu();
            s.current_sub = menu::SubmenuId::MainMenu;
            s.current_op = 0;
        });
        assert!(!blocks_game_pad_capture());
        assert!(blocks_game_dpad());
        // Normal open-menu mode masks D-Pad (0x000F) + X/Y menu actions (0xC000).
        const OPEN_MASK: u16 = XINPUT_MENU_DPAD_MASK | XINPUT_MENU_ACTIONS_MASK;
        assert_eq!(xinput_suppressed_buttons_mask(0xFFFF), OPEN_MASK);

        // Normal controller navigation advances selection cleanly.
        assert!(feed_gamepad_buttons_inner(0, true));
        assert!(feed_gamepad_buttons_inner(PAD_DOWN, true));
        assert!(feed_gamepad_buttons_inner(0, true));
        assert_eq!(with_state_mut(|s| s.current_op), 1);

        // 1. Open text_prompt -> full capture (D-Pad + A/B/X/Y/LB/RB/Start/Back = 0xF33F) suppressed!
        with_state_mut(|s| s.open_text_prompt(menu::TextPromptKind::CustomCoords));
        assert!(blocks_game_pad_capture());
        assert!(blocks_game_dpad());
        assert_eq!(
            xinput_suppressed_buttons_mask(0xF3FF),
            XINPUT_CAPTURE_BUTTONS_MASK,
            "text_prompt must suppress 0xF33F while preserving L3/R3 (0x00C0)"
        );
        // Pressing D-Pad Down, B, or RB+D-Pad Left must NOT navigate or close menu behind prompt!
        assert!(feed_gamepad_buttons_inner(PAD_DOWN | PAD_L3, true));
        assert_eq!(
            BRIDGE.pad_buttons.load(Ordering::Relaxed),
            PAD_L3,
            "captured pad buttons (0x0FFF) must be stripped from BRIDGE.pad_buttons"
        );
        assert!(feed_gamepad_buttons_inner(PAD_B, true));
        assert!(feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(with_state_mut(|s| s.is_open && s.text_prompt.is_some() && s.current_op == 1));

        // Simulate holding A (0x1000) + Start (0x0010) on XInput & A on host pad across prompt close.
        assert_eq!(xinput_suppressed_buttons_mask(0x1010), XINPUT_CAPTURE_BUTTONS_MASK);
        assert!(feed_gamepad_buttons_inner(PAD_A, true));

        // 2. Exit text_prompt -> release latch arms (50 ms grace + per-button hold until released).
        arm_capture_close_latch(0x1B);
        with_state_mut(|s| s.handle_text_input(None, false, false, true));
        assert!(with_state_mut(|s| s.text_prompt.is_none() && s.is_open));

        // Inside 50 ms grace window: ALL 0xF33F stay suppressed & RB+Left cannot close menu.
        assert!(blocks_game_pad_capture());
        assert_eq!(xinput_suppressed_buttons_mask(0xF3FF), XINPUT_CAPTURE_BUTTONS_MASK);
        assert!(feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(with_state_mut(|s| s.is_open));

        // Keep ONLY A (0x1000) held at the end of grace (slot 0) while slot 1 is idle.
        assert_eq!(xinput_suppressed_buttons_mask_for(0, 0x1000), XINPUT_CAPTURE_BUTTONS_MASK);
        assert_eq!(xinput_suppressed_buttons_mask_for(1, 0x0000), XINPUT_CAPTURE_BUTTONS_MASK);
        assert!(feed_gamepad_buttons_inner(PAD_A, true));

        // Wait just past the 50 ms grace window (still well inside 500 ms max hold cap).
        std::thread::sleep(Duration::from_millis(65));

        // Slot 1 idle must NOT clear Slot 0's held A button!
        assert_eq!(xinput_suppressed_buttons_mask_for(1, 0x2000), OPEN_MASK);
        // Slot 0 holding A (0x1000) + freshly pressed B (0x2000) + D-Pad Up (0x0001):
        // A stays latched + open-menu mask, while fresh B is NOT masked!
        assert_eq!(
            xinput_suppressed_buttons_mask_for(0, 0x1000 | 0x2000 | 0x0001),
            0x1000 | OPEN_MASK
        );
        // Host pad still holding A stays stripped and does NOT trigger nav_select!
        let sub_before = with_state_mut(|s| s.current_sub);
        assert!(feed_gamepad_buttons_inner(PAD_A, true));
        assert_eq!(BRIDGE.pad_buttons.load(Ordering::Relaxed) & PAD_A, 0);
        assert_eq!(with_state_mut(|s| s.current_sub), sub_before);

        // Releasing A clears the release latch immediately -> back to open-menu mode!
        assert_eq!(xinput_suppressed_buttons_mask_for(0, 0x0000), OPEN_MASK);
        assert!(feed_gamepad_buttons_inner(0, true));
        assert!(!blocks_game_pad_capture());
        assert_eq!(xinput_suppressed_buttons_mask(0xFFFF), OPEN_MASK);

        // Controller navigation resumes normally after release.
        assert!(feed_gamepad_buttons_inner(PAD_DOWN, true));
        assert!(feed_gamepad_buttons_inner(0, true));
        assert_eq!(with_state_mut(|s| s.current_op), 2);

        // 3. Keybind rebind active (`pending_rebind = Some(0)`): full 0xF33F + nav suppressed!
        with_state_mut(|s| {
            s.pending_rebind = Some(0);
        });
        assert!(blocks_game_pad_capture());
        assert_eq!(xinput_suppressed_buttons_mask(0xF3FF), XINPUT_CAPTURE_BUTTONS_MASK);
        assert!(feed_gamepad_buttons_inner(PAD_DOWN, true));
        assert!(feed_gamepad_buttons_inner(RB_LEFT, true));
        assert!(with_state_mut(|s| s.is_open && s.pending_rebind == Some(0) && s.current_op == 2));

        // Canceling rebind auto-arms the controller exit release latch!
        with_state_mut(|s| s.cancel_rebind());
        assert!(blocks_game_pad_capture());
        assert_eq!(xinput_suppressed_buttons_mask(0xF3FF), XINPUT_CAPTURE_BUTTONS_MASK);
        assert!(feed_gamepad_buttons_inner(0, true));
        assert_eq!(xinput_suppressed_buttons_mask(0x0000), XINPUT_CAPTURE_BUTTONS_MASK);
        std::thread::sleep(Duration::from_millis(65));
        assert_eq!(xinput_suppressed_buttons_mask(0x0000), OPEN_MASK);
        assert!(feed_gamepad_buttons_inner(0, true));
        assert!(!blocks_game_pad_capture());

        // Cleanup: close menu and confirm closed mode passes everything through.
        clear_capture_close_latch();
        with_state_mut(|s| s.close_menu());
        assert_eq!(xinput_suppressed_buttons_mask(0xFFFF), 0);
        assert!(!blocks_game_dpad());
    }

    #[test]
    fn universal_memory_scanner_finds_live_data_in_any_exe() {
        static SENTINEL: std::sync::atomic::AtomicU32 =
            std::sync::atomic::AtomicU32::new(0x4996_02D2); // 1234567890
        let addr = (&SENTINEL as *const std::sync::atomic::AtomicU32) as usize;
        let base = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as u64
        };
        assert_ne!(base, 0);
        let mut scanner = trainer::MemScanner::default();
        scanner.scan_type = trainer::ScanType::Int32;
        scanner.target_int = 0x4996_02D2;
        scanner.first_scan(base);
        assert!(
            scanner.hits.iter().any(|h| h.addr == addr),
            "expected universal scanner to find static .data sentinel at {addr:#x}, status={}",
            scanner.last_status
        );
        // Refine after mutating the sentinel -> Changed filter keeps our address!
        SENTINEL.store(0x4996_02D3, Ordering::SeqCst);
        scanner.refine(trainer::ScanFilter::Changed);
        assert!(scanner.hits.iter().any(|h| h.addr == addr));
    }

    #[test]
    fn freecam_keybinds_save_load_and_azerty_preset_work() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut cfg = config::MenyooConfig::default();
        assert_eq!(cfg.freecam_fwd_vk, 0x57); // W
        cfg.freecam_fwd_vk = 0x5A; // Z
        cfg.freecam_left_vk = 0x51; // Q
        cfg.freecam_up_vk = 0x45; // E
        cfg.freecam_down_vk = 0x43; // C
        cfg.freecam_toggle_vk = 0x78; // F9
        cfg.save(tmp.path()).expect("save config");

        let loaded = config::MenyooConfig::load(tmp.path());
        assert_eq!(loaded.freecam_fwd_vk, 0x5A);
        assert_eq!(loaded.freecam_left_vk, 0x51);
        assert_eq!(loaded.freecam_up_vk, 0x45);
        assert_eq!(loaded.freecam_down_vk, 0x43);
        assert_eq!(loaded.freecam_toggle_vk, 0x78);
        assert_eq!(config::vk_name(loaded.freecam_toggle_vk), "F9");
    }

    #[test]
    fn xinput_disconnected_backoff_and_telemetry_gates() {
        let _guard = TEST_INPUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        PREVIEW_FORCED.store(true, Ordering::Release);

        // Connected slots poll every tick; disconnected slots back off to 1000 ms (1 Hz).
        assert!(should_probe_xinput_slot(true, 500, 508));
        assert!(should_probe_xinput_slot(false, 0, 10));
        assert!(!should_probe_xinput_slot(false, 1000, 1008));
        assert!(!should_probe_xinput_slot(false, 1000, 1999));
        assert!(should_probe_xinput_slot(false, 1000, 2000));

        // Closed + HUD widgets OFF => zero FPS/memory OS telemetry queries!
        with_state_mut(|s| {
            s.close_menu();
            s.cfg.display_fps = false;
            s.cfg.display_telemetry = false;
        });
        assert!(!wants_fps_telemetry());
        assert!(!wants_memory_telemetry());

        // FPS-only HUD => FPS enabled, OS VRAM/RAM queries remain gated OFF!
        with_state_mut(|s| {
            s.cfg.display_fps = true;
            s.cfg.display_telemetry = false;
        });
        assert!(wants_fps_telemetry());
        assert!(!wants_memory_telemetry());

        // Telemetry HUD => both enabled!
        with_state_mut(|s| {
            s.cfg.display_fps = false;
            s.cfg.display_telemetry = true;
        });
        assert!(wants_fps_telemetry());
        assert!(wants_memory_telemetry());

        // Open menu => both enabled even with HUD widgets OFF!
        with_state_mut(|s| {
            s.cfg.display_fps = false;
            s.cfg.display_telemetry = false;
            s.open_menu();
        });
        assert!(wants_fps_telemetry());
        assert!(wants_memory_telemetry());

        // Restore clean closed state.
        with_state_mut(|s| s.close_menu());
    }

    #[test]
    fn playstation_dualsense_winmm_mapping_and_mouse_delta_guard() {
        // Exact Win64 `mmsystem.h` / `joystickapi.h` ABI layout sizes.
        assert_eq!(std::mem::size_of::<JoyInfoEx>(), 52);
        assert_eq!(std::mem::size_of::<JoyCapsW>(), 728);

        // Auto-detect Sony PlayStation (PS5 DualSense / DualSense Edge / PS4 DS4), Xbox & Generic.
        assert_eq!(classify_joy_pad(0x054C, 0x0CE6), PAD_KIND_PLAYSTATION); // PS5 DualSense
        assert_eq!(classify_joy_pad(0x054C, 0x0DF2), PAD_KIND_PLAYSTATION); // PS5 DualSense Edge
        assert_eq!(classify_joy_pad(0x054C, 0x05C4), PAD_KIND_PLAYSTATION); // PS4 DS4 v1
        assert_eq!(classify_joy_pad(0x054C, 0x09CC), PAD_KIND_PLAYSTATION); // PS4 DS4 v2
        assert_eq!(classify_joy_pad(0x054C, 0x0BA0), PAD_KIND_PLAYSTATION); // DS4 Wireless Dongle
        assert_eq!(classify_joy_pad(0x045E, 0x0B12), PAD_KIND_XBOX);        // Xbox Series X|S
        assert_eq!(classify_joy_pad(0x057E, 0x2009), PAD_KIND_GENERIC);     // Switch Pro

        // DualSense R1 (bit 5) + D-Pad Left (27000) -> RB (0x800) | LEFT (0x100) open chord!
        let mut info = JoyInfoEx::default();
        info.dw_buttons = (1 << 5) | (1 << 1) | (1 << 6); // R1 + Cross + L2
        info.dw_pov = 27000;
        info.dw_xpos = 65535;
        info.dw_ypos = 0; // Up in WinMM -> +1.0 in GotTwoApples!
        let (mask, lt, rt, lx, ly, ..) = translate_joy_to_bridge(&info, PAD_KIND_PLAYSTATION);
        assert_eq!(mask & 0x0900, 0x0900, "R1 + D-Pad Left must map to RB | LEFT");
        assert_eq!(mask & 0x0004, 0x0004, "Cross must map to Select (A)");
        assert_eq!(lt, 255);
        assert_eq!(rt, 0);
        assert!((lx - 1.0).abs() < 1e-3);
        assert!((ly - 1.0).abs() < 1e-3, "WinMM Y=0 (up) must invert to +1.0");

        // Diagonal up-left (31500) + R1 still triggers D-Pad Left cleanly; Circle -> Back (0x8).
        info.dw_buttons = (1 << 5) | (1 << 2) | (1 << 4); // R1 + Circle + L1
        info.dw_pov = 31500;
        info.dw_xpos = 32767;
        info.dw_ypos = 32767;
        let (mask2, lt2, rt2, lx2, ly2, ..) = translate_joy_to_bridge(&info, PAD_KIND_PLAYSTATION);
        assert_eq!(mask2 & 0x0140, 0x0140, "31500 diagonal must set Up | Left");
        assert_eq!(mask2 & 0x0008, 0x0008, "Circle must map to Back (B)");
        assert_eq!(mask2 & 0x0400, 0x0400, "L1 must map to LB");
        assert_eq!((lt2, rt2, lx2, ly2), (0, 0, 0.0, 0.0));

        // Stationary mouse cursor parked over the menu never fires hover updates!
        assert!(!mouse_hover_should_dispatch(i32::MIN, i32::MIN, 300, 300, false, false, 0));
        assert!(!mouse_hover_should_dispatch(300, 300, 300, 300, false, false, 0));
        assert!(!mouse_hover_should_dispatch(300, 300, 301, 301, false, false, 0));
        assert!(mouse_hover_should_dispatch(300, 300, 302, 300, false, false, 0));
        assert!(mouse_hover_should_dispatch(300, 300, 300, 300, true, false, 0));
        assert!(mouse_hover_should_dispatch(300, 300, 300, 300, false, false, 120));
    }

    #[test]
    fn freecam_roll_input_supports_qe_xbox_ps5_and_guards_toggle_chord() {
        // Keyboard Q (-1), E (+1), and simultaneous Q+E cancel (0).
        assert_eq!(compute_freecam_roll_input(false, false, 0), 0);
        assert_eq!(compute_freecam_roll_input(true, false, 0), -1);
        assert_eq!(compute_freecam_roll_input(false, true, 0), 1);
        assert_eq!(compute_freecam_roll_input(true, true, 0), 0);

        // Xbox LB (0x0400) / RB (0x0800) and opposing cancel.
        assert_eq!(compute_freecam_roll_input(false, false, 0x0400), -1);
        assert_eq!(compute_freecam_roll_input(false, false, 0x0800), 1);
        assert_eq!(compute_freecam_roll_input(false, false, 0x0400 | 0x0800), 0);
        assert_eq!(compute_freecam_roll_input(true, false, 0x0800), 0);

        // RB + D-Pad Left (0x0800 | 0x0100) is the menu toggle chord -> never triggers roll right!
        assert_eq!(compute_freecam_roll_input(false, false, 0x0800 | 0x0100), 0);

        // PlayStation DualSense L1 (bit 4) / R1 (bit 5) map cleanly via `translate_joy_to_bridge`.
        let mut l1 = JoyInfoEx::default();
        l1.dw_buttons = 1 << 4;
        let (l1_mask, ..) = translate_joy_to_bridge(&l1, PAD_KIND_PLAYSTATION);
        assert_eq!(compute_freecam_roll_input(false, false, l1_mask), -1);

        let mut r1 = JoyInfoEx::default();
        r1.dw_buttons = 1 << 5;
        let (r1_mask, ..) = translate_joy_to_bridge(&r1, PAD_KIND_PLAYSTATION);
        assert_eq!(compute_freecam_roll_input(false, false, r1_mask), 1);

        // PlayStation R1 + D-Pad Left toggle chord also stays neutral.
        r1.dw_pov = 27000;
        let (r1_left_mask, ..) = translate_joy_to_bridge(&r1, PAD_KIND_PLAYSTATION);
        assert_eq!(compute_freecam_roll_input(false, false, r1_left_mask), 0);
    }

    #[test]
    fn grapple_freecam_suppresses_shoulders_and_fly_key_without_blocking_wasd() {
        let _guard = TEST_INPUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        PREVIEW_FORCED.store(true, Ordering::Release);
        clear_capture_close_latch();
        with_state_mut(|s| s.close_menu());
        let prev_ex = hook::active_loop_mask_ex();
        let prev_vk = BRIDGE.fc_grapple_vk.swap(0x47, Ordering::Relaxed);

        // Inactive: no shoulder suppression and G passes through.
        hook::set_loop_mask_ex(prev_ex & !hook::LOOP_EX_GRAPPLE_PULL);
        assert!(!blocks_game_shoulder_buttons());
        assert_eq!(xinput_suppressed_buttons_mask(0xFFFF), 0);
        assert!(!freecam_blocks_vk(0x47));

        // Active: LB|RB suppressed (weapon wheel blocked), G blocked, WASD stays free!
        hook::set_loop_mask_ex(prev_ex | hook::LOOP_EX_GRAPPLE_PULL);
        assert!(blocks_game_shoulder_buttons());
        assert_eq!(xinput_suppressed_buttons_mask(0xFFFF), XINPUT_SHOULDERS_MASK);
        assert!(freecam_blocks_vk(0x47));
        assert!(!freecam_blocks_vk(0x57)); // W stays unblocked
        assert!(!freecam_blocks_vk(0x41)); // A stays unblocked

        // Custom rebind to V (0x56) blocks V instead of G.
        BRIDGE.fc_grapple_vk.store(0x56, Ordering::Relaxed);
        assert!(freecam_blocks_vk(0x56));
        assert!(!freecam_blocks_vk(0x47));

        // Restore previous state cleanly.
        BRIDGE.fc_grapple_vk.store(prev_vk, Ordering::Relaxed);
        hook::set_loop_mask_ex(prev_ex);
    }

    #[test]
    fn gamepad_triangle_favorites_and_square_resets_while_open() {
        let _guard = TEST_INPUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        PREVIEW_FORCED.store(true, Ordering::Release);
        clear_capture_close_latch();
        const PAD_X: u32 = 0x10;
        const PAD_Y: u32 = 0x20;
        const PAD_A: u32 = 0x04;

        let god_idx = with_state_mut(|s| {
            s.open_menu();
            s.favorites.clear();
            s.player_invincible = false;
            s.current_sub = menu::SubmenuId::PlayerOptions;
            let items = s.build_items();
            let idx = items.iter().position(|it| it.label.contains("Invincibility")).unwrap();
            s.current_op = idx;
            idx
        });
        assert!(blocks_game_vk(0x46)); // F blocked while menu open
        assert!(blocks_game_vk(0x52)); // R blocked while menu open
        assert!(!blocks_game_vk(0x57)); // W stays free

        // Press Triangle (Y) -> stars Invincibility
        assert!(feed_gamepad_buttons_inner(PAD_Y, true));
        assert!(feed_gamepad_buttons_inner(0, true));
        assert_eq!(with_state_mut(|s| s.favorites.len()), 1);

        // Press A to turn God Mode ON, then Square (X) to restore back to default OFF!
        assert!(feed_gamepad_buttons_inner(PAD_A, true));
        assert!(feed_gamepad_buttons_inner(0, true));
        assert!(with_state_mut(|s| s.player_invincible));
        assert!(feed_gamepad_buttons_inner(PAD_X, true));
        assert!(feed_gamepad_buttons_inner(0, true));
        assert!(!with_state_mut(|s| s.player_invincible));

        // Press Triangle (Y) again on same row -> unstars Invincibility
        with_state_mut(|s| s.current_op = god_idx);
        assert!(feed_gamepad_buttons_inner(PAD_Y, true));
        assert!(feed_gamepad_buttons_inner(0, true));
        assert!(with_state_mut(|s| s.favorites.is_empty()));

        with_state_mut(|s| s.close_menu());
    }
}
