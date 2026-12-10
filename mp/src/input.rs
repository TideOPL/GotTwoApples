// SPDX-License-Identifier: GPL-3.0-or-later
//! Keyboard, XInput, and LarpCity shared-page input reader + HookHub input arbitration.
//!
//! - Reads unhooked `user32!GetAsyncKeyState` and `XInputGetState` directly via `GetProcAddress`
//!   so HookHub's own host IAT suppression hooks never blind the MP menu.
//! - Uses `ToUnicodeEx(..., flag = 4)` + Win32 clipboard (`CF_UNICODETEXT`) for `Ctrl+V` paste
//!   and layout-aware typing in "Join by Link or Address" and "Player Name".
//! - Publishes lock-free `InputSuppressState` to HookHub (including `LARP_TRAINER=1` pad hold
//!   `menu_open == 1` with 1500 ms release latch) and blocks nothing except the toggle key/chord
//!   while closed (plus a short post-close release latch on `Esc`/`Backspace`/`Enter`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gottwoapples_hookhub::{HookHub, InputFilterCallbacks, InputSuppressState, InputToken};
use gottwoapples_mp_ui::{InputEvent, InputState};

use crate::config::{
    DEFAULT_MENU_KEY_VK, LARP_BTN_A, LARP_BTN_B, LARP_BTN_DPAD_DOWN, LARP_BTN_DPAD_LEFT,
    LARP_BTN_DPAD_RIGHT, LARP_BTN_DPAD_UP, PadCombo, XINPUT_BTN_A, XINPUT_BTN_B,
    XINPUT_BTN_DPAD_DOWN, XINPUT_BTN_DPAD_LEFT, XINPUT_BTN_DPAD_RIGHT, XINPUT_BTN_DPAD_UP,
};

/// Shared lock-free input suppression state registered with `HookHub`.
pub static MP_INPUT_STATE: InputSuppressState = InputSuppressState::new(DEFAULT_MENU_KEY_VK);

/// Short post-close latch so `Esc` / `Backspace` / `Enter` closing the MP menu or ending a text
/// prompt never leaks into GTA VI's pause menu on the same frame (S2 §4.2 Layer 2).
static CLOSE_LATCH_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static CLOSE_LATCH_VK: AtomicU32 = AtomicU32::new(0);
static CLOCK_EPOCH: OnceLock<Instant> = OnceLock::new();

#[inline]
pub fn monotonic_ms() -> u64 {
    let epoch = CLOCK_EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_millis() as u64
}

/// Arms a brief keyboard release latch (250 ms) for `vk` (or common close keys if `vk == 0`).
pub fn arm_close_latch(vk: u32) {
    CLOSE_LATCH_VK.store(vk, Ordering::Relaxed);
    CLOSE_LATCH_UNTIL_MS.store(monotonic_ms().saturating_add(250), Ordering::Release);
}

unsafe extern "system" fn mp_hub_blocks_vk(vk: u32, _user_data: usize) -> u8 {
    let until = CLOSE_LATCH_UNTIL_MS.load(Ordering::Acquire);
    if until == 0 {
        return 0;
    }
    if monotonic_ms() >= until {
        CLOSE_LATCH_UNTIL_MS.store(0, Ordering::Release);
        return 0;
    }
    let latched = CLOSE_LATCH_VK.load(Ordering::Relaxed);
    let matches = if latched != 0 {
        vk == latched
    } else {
        matches!(vk, 0x1B | 0x08 | 0x0D)
    };
    u8::from(matches)
}

/// Pre-resolves genuine unhooked Win32 input entrypoints and registers MP's suppression slot
/// with `HookHub`. Also installs the shared host IAT input hooks once per process.
pub fn register_with_hookhub(
    hub: &HookHub,
    menu_key_vk: u32,
    pad_combo: PadCombo,
) -> Result<InputToken, gottwoapples_hookhub::HubError> {
    let _ = resolve_real_get_async_key_state();
    let _ = resolve_real_xinput_get_state();

    MP_INPUT_STATE
        .block_open_vk
        .store(menu_key_vk, Ordering::Release);
    MP_INPUT_STATE
        .block_pad_toggle_chord
        .store(u32::from(pad_combo.xinput_mask()), Ordering::Release);
    sync_suppression_flags(false, false);

    let cbs = InputFilterCallbacks {
        blocks_vk: Some(mp_hub_blocks_vk),
        blocks_char: None,
        on_mouse_wheel: None,
        xinput_mask: None,
        hid_flags: None,
        user_data: 0,
    };
    let token = hub.register_input_filter_with_callbacks(&MP_INPUT_STATE, cbs)?;
    let _ = hub.install_host_input_iat_hooks();
    Ok(token)
}

/// Updates lock-free `HookHub` suppression flags to match current menu state.
///
/// - When `menu_open == false`: blocks nothing except `block_open_vk` (and toggle chord).
/// - When `menu_open == true`: blocks menu nav keys, arrows, D-pad/pad capture, and asserts
///   `hold_larp_pad = true` (`0x5A52_4F58_0000` `menu_open == 1` + release latch).
/// - When `typing_text == true`: additionally blocks full keyboard (`0x08..=0xFE`) + `WM_CHAR`.
pub fn sync_suppression_flags(menu_open: bool, typing_text: bool) {
    MP_INPUT_STATE
        .block_menu_nav
        .store(menu_open, Ordering::Release);
    MP_INPUT_STATE
        .block_arrows
        .store(menu_open, Ordering::Release);
    MP_INPUT_STATE
        .block_dpad
        .store(menu_open, Ordering::Release);
    MP_INPUT_STATE
        .block_pad_capture
        .store(menu_open, Ordering::Release);
    MP_INPUT_STATE
        .hold_larp_pad
        .store(menu_open, Ordering::Release);
    MP_INPUT_STATE
        .block_full_keyboard
        .store(menu_open && typing_text, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Unhooked Win32 Keyboard, Clipboard & XInput Readers
// ---------------------------------------------------------------------------

type GetAsyncKeyStateFn = unsafe extern "system" fn(i32) -> i16;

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
            core::mem::transmute::<unsafe extern "system" fn() -> isize, GetAsyncKeyStateFn>(p)
        })
    })
}

#[inline]
pub fn key_down(vk: i32) -> bool {
    if let Some(f) = resolve_real_get_async_key_state() {
        return unsafe { f(vk) < 0 };
    }
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk) < 0 }
}

/// Returns `true` when the active foreground window belongs to the current process.
pub fn foreground_is_our_process() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, &mut pid);
    }
    pid == std::process::id()
}

/// Returns the current foreground `HWND` if it belongs to our process (for WndProc subclassing).
pub fn foreground_hwnd_if_ours() -> Option<*mut core::ffi::c_void> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, &mut pid);
    }
    (pid == std::process::id()).then_some(hwnd)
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

fn resolve_real_xinput_get_state() -> Option<XInputGetStateFn> {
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
        for dll in DLLS {
            let h = GetModuleHandleA(dll.as_ptr());
            if !h.is_null()
                && let Some(p) = GetProcAddress(h, b"XInputGetState\0".as_ptr())
            {
                return Some(core::mem::transmute::<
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
                return Some(core::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    XInputGetStateFn,
                >(p));
            }
        }
        None
    })
}

/// Reads plain UTF-16 text (`CF_UNICODETEXT`) from the Windows clipboard for `Ctrl+V` paste.
pub fn read_clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if OpenClipboard(core::ptr::null_mut()) == 0 {
            return None;
        }
        let result = (|| -> Option<String> {
            let h = GetClipboardData(CF_UNICODETEXT);
            if h.is_null() {
                return None;
            }
            let ptr = GlobalLock(h) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < 4096 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = core::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(h);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

/// Keys that can produce a printable character via `ToUnicodeEx`.
const TYPING_KEYS: [core::ops::RangeInclusive<usize>; 7] = [
    0x20..=0x20,
    0x30..=0x39,
    0x41..=0x5A,
    0x60..=0x6F,
    0xBA..=0xC0,
    0xDB..=0xDF,
    0xE2..=0xE2,
];

fn caps_lock_on() -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x14) & 1 != 0 }
}

/// Translates `vk` with modifiers using the foreground window's active keyboard layout
/// (`flag = 4` leaves Windows' dead-key state undisturbed).
fn typed_char(vk: u32, shift: bool, altgr: bool, caps: bool) -> Option<char> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MAPVK_VK_TO_VSC, MapVirtualKeyW, ToUnicodeEx,
    };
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
    state[0x90] = 0x01; // Num Lock on for numpad digits.

    let mut buf = [0u16; 8];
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

// ---------------------------------------------------------------------------
// Stateful 125 Hz Input Poller (Keyboard + LarpCity Pad Page + XInput)
// ---------------------------------------------------------------------------

/// Polls keyboard and controller inputs on the MP UI thread (125 Hz connected / 1 Hz XInput backoff).
pub struct InputPoller {
    xinput_connected: [bool; 4],
    last_xinput_probe: Instant,
    prev_keys: [bool; 256],
    was_typing: bool,
    prev_ctrl_v: bool,
    wndproc_hooked: AtomicBool,
    /// Hold-to-repeat state for the text editing keys (Backspace, Delete, Left, Right).
    edit_repeat: EditRepeat,
}

/// Editing keys that repeat while held, in `EditRepeat` slot order.
const EDIT_REPEAT_KEYS: [usize; 4] = [0x08, 0x2E, 0x25, 0x27];

/// Hold-to-repeat timer for text editing keys: a key fires once on press, then again every
/// [`Self::RATE_MS`] once it has been held for [`Self::DELAY_MS`] (like Windows text boxes).
#[derive(Clone, Copy, Debug, Default)]
pub struct EditRepeat {
    held_since_ms: [Option<u64>; 4],
    last_fire_ms: [u64; 4],
}

impl EditRepeat {
    pub const DELAY_MS: u64 = 400;
    pub const RATE_MS: u64 = 33;

    /// How many times slot `i` fires this poll, given whether its key is down at `now_ms`.
    pub fn step(&mut self, i: usize, down: bool, now_ms: u64) -> u32 {
        if !down {
            self.held_since_ms[i] = None;
            return 0;
        }
        match self.held_since_ms[i] {
            None => {
                self.held_since_ms[i] = Some(now_ms);
                self.last_fire_ms[i] = now_ms;
                1
            }
            Some(start) => {
                let first_repeat = start + Self::DELAY_MS;
                if now_ms < first_repeat {
                    return 0;
                }
                let from = self.last_fire_ms[i].max(first_repeat - Self::RATE_MS);
                let n = ((now_ms - from) / Self::RATE_MS) as u32;
                if n > 0 {
                    self.last_fire_ms[i] = from + u64::from(n) * Self::RATE_MS;
                }
                n.min(8)
            }
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

impl InputPoller {
    pub fn new() -> Self {
        Self {
            xinput_connected: [false; 4],
            last_xinput_probe: Instant::now() - Duration::from_secs(2),
            prev_keys: [false; 256],
            was_typing: false,
            prev_ctrl_v: false,
            wndproc_hooked: AtomicBool::new(false),
            edit_repeat: EditRepeat::default(),
        }
    }

    /// Attempts to subclass the active game window once so `WM_KEYDOWN`/`WM_CHAR` suppression
    /// works identically whether standalone or alongside `bin\dxgi.dll`.
    pub fn ensure_wndproc_subclassed(&self, hub: &HookHub) {
        if self.wndproc_hooked.load(Ordering::Relaxed) {
            return;
        }
        let (_, sc_hwnd) = hub.active_swapchain();
        let target = if !sc_hwnd.is_null() {
            Some(sc_hwnd)
        } else {
            foreground_hwnd_if_ours()
        };
        if let Some(hwnd) = target {
            let _ = hub.install_wndproc_subclass(hwnd);
            self.wndproc_hooked.store(true, Ordering::Release);
        }
    }

    /// Reads digital navigation + toggle state from keyboard and controller.
    ///
    /// Returns `InputState::default()` if the game window is not foregrounded.
    pub fn poll_digital(
        &mut self,
        hub: &HookHub,
        menu_key_vk: u32,
        pad_combo: PadCombo,
        menu_open: bool,
    ) -> InputState {
        if !foreground_is_our_process() {
            return InputState::default();
        }

        let kb_open = menu_key_vk != 0 && key_down(menu_key_vk as i32);
        let (pad_open, pad_up, pad_down, pad_left, pad_right, pad_select, pad_back) =
            self.poll_controller(hub, pad_combo, menu_open);

        if !menu_open {
            return InputState {
                open: kb_open || pad_open,
                ..Default::default()
            };
        }

        let kb_up = key_down(0x26) || key_down(0x68); // Up / Num8
        let kb_down = key_down(0x28) || key_down(0x62); // Down / Num2
        let kb_left = key_down(0x25) || key_down(0x64); // Left / Num4
        let kb_right = key_down(0x27) || key_down(0x66); // Right / Num6
        let kb_select = key_down(0x0D) || key_down(0x65); // Enter / Num5
        let kb_back = key_down(0x08) || key_down(0x1B) || key_down(0x60); // Backspace / Esc / Num0

        InputState {
            open: kb_open || pad_open,
            up: kb_up || pad_up,
            down: kb_down || pad_down,
            left: kb_left || pad_left,
            right: kb_right || pad_right,
            select: kb_select || pad_select,
            back: kb_back || pad_back,
        }
    }

    /// Polls a non-editing `Ctrl+V` edge so highlighting "Link or Address" and pressing `Ctrl+V`
    /// pastes directly into the field.
    pub fn poll_direct_paste(&mut self) -> Option<InputEvent> {
        if !foreground_is_our_process() {
            self.prev_ctrl_v = false;
            return None;
        }
        let ctrl = key_down(0x11);
        let altgr = key_down(0xA5);
        let v = key_down(0x56);
        let combo = ctrl && !altgr && v;
        let fired = combo && !self.prev_ctrl_v;
        self.prev_ctrl_v = combo;
        if fired {
            read_clipboard_text().map(InputEvent::Paste)
        } else {
            None
        }
    }

    /// Resets text-entry key tracking when not in text-edit mode.
    pub fn clear_typing_state(&mut self) {
        self.was_typing = false;
    }

    /// Polls full keyboard typing events (`Char`, `Paste`, `Backspace`, `Delete`, `Left`, `Right`,
    /// `Home`, `End`, `Select` on Enter, `Back` on Esc) while a `TextInputField` is actively editing.
    pub fn poll_typing_events(&mut self) -> Vec<InputEvent> {
        if !foreground_is_our_process() {
            return Vec::new();
        }
        if !self.was_typing {
            // Seed currently held keys (e.g. Enter that began edit mode) so they don't instantly
            // submit or inject phantom characters on the opening poll!
            self.was_typing = true;
            for (vk, slot) in self.prev_keys.iter_mut().enumerate() {
                *slot = key_down(vk as i32);
            }
            self.edit_repeat.reset();
            // Keys already held when editing starts must be released before they act.
            let now_ms = mono_ms();
            for (i, &vk) in EDIT_REPEAT_KEYS.iter().enumerate() {
                if self.prev_keys[vk] {
                    let _ = self.edit_repeat.step(i, true, now_ms);
                    self.edit_repeat.held_since_ms[i] = Some(u64::MAX / 2);
                }
            }
            return Vec::new();
        }

        let mut events = Vec::new();
        let edge = |vk: usize, prev: &mut [bool; 256]| -> bool {
            let down = key_down(vk as i32);
            let fired = down && !prev[vk];
            prev[vk] = down;
            fired
        };

        let shift = key_down(0x10);
        let ctrl = key_down(0x11);
        let altgr = key_down(0xA5);

        if edge(0x1B, &mut self.prev_keys) {
            arm_close_latch(0x1B);
            events.push(InputEvent::Back);
            self.was_typing = false;
            return events;
        }
        if edge(0x0D, &mut self.prev_keys) {
            arm_close_latch(0x0D);
            events.push(InputEvent::Select);
            self.was_typing = false;
            return events;
        }
        if ctrl && !altgr && edge(0x56, &mut self.prev_keys) {
            if let Some(text) = read_clipboard_text() {
                events.push(InputEvent::Paste(text));
            }
            return events;
        }
        // Ctrl+Backspace clears the whole field (long Cloudflare links).
        if ctrl && !altgr && edge(0x08, &mut self.prev_keys) {
            events.push(InputEvent::End);
            events.extend(std::iter::repeat_n(InputEvent::Backspace, 512));
            self.edit_repeat.held_since_ms[0] = Some(u64::MAX / 2);
            return events;
        }
        // Backspace / Delete / Left / Right repeat while held.
        let now_ms = mono_ms();
        for (i, &vk) in EDIT_REPEAT_KEYS.iter().enumerate() {
            let down = key_down(vk as i32);
            self.prev_keys[vk] = down;
            let n = self.edit_repeat.step(i, down, now_ms);
            let ev = match vk {
                0x08 => InputEvent::Backspace,
                0x2E => InputEvent::Delete,
                0x25 => InputEvent::Left,
                _ => InputEvent::Right,
            };
            events.extend(std::iter::repeat_n(ev, n as usize));
        }
        if edge(0x24, &mut self.prev_keys) {
            events.push(InputEvent::Home);
        }
        if edge(0x23, &mut self.prev_keys) {
            events.push(InputEvent::End);
        }

        if !ctrl || altgr {
            let caps = caps_lock_on();
            for range in &TYPING_KEYS {
                for vk in range.clone() {
                    if edge(vk, &mut self.prev_keys)
                        && let Some(ch) = typed_char(vk as u32, shift, altgr, caps)
                    {
                        events.push(InputEvent::Char(ch));
                    }
                }
            }
        } else {
            // Keep `prev_keys` synced while Ctrl is held so releasing Ctrl doesn't fire stale keys.
            for range in &TYPING_KEYS {
                for vk in range.clone() {
                    self.prev_keys[vk] = key_down(vk as i32);
                }
            }
        }

        events
    }

    fn poll_controller(
        &mut self,
        hub: &HookHub,
        pad_combo: PadCombo,
        menu_open: bool,
    ) -> (bool, bool, bool, bool, bool, bool, bool) {
        // Primary: LarpCity unified GameInput shared page (`0x5A52_4F58_0000`, covers both
        // Xbox and DualSense with zero extra XInput/HID syscalls).
        if let Some(btns) = hub.larp_read_buttons() {
            let combo_mask = pad_combo.larp_mask();
            let open = combo_mask != 0 && (btns & combo_mask) == combo_mask;
            if !menu_open {
                return (open, false, false, false, false, false, false);
            }
            // Don't interpret the toggle chord's D-Pad Right as a navigation press on open/close.
            let nav_btns = if open { btns & !combo_mask } else { btns };
            return (
                open,
                (nav_btns & LARP_BTN_DPAD_UP) != 0,
                (nav_btns & LARP_BTN_DPAD_DOWN) != 0,
                (nav_btns & LARP_BTN_DPAD_LEFT) != 0,
                (nav_btns & LARP_BTN_DPAD_RIGHT) != 0,
                (nav_btns & LARP_BTN_A) != 0,
                (nav_btns & LARP_BTN_B) != 0,
            );
        }

        // Fallback: unhooked XInputGetState (125 Hz when connected, 1 Hz probe when disconnected).
        let Some(xinput_fn) = resolve_real_xinput_get_state() else {
            return (false, false, false, false, false, false, false);
        };
        let now = Instant::now();
        let probe_disconnected = now.duration_since(self.last_xinput_probe) >= Duration::from_secs(1);
        if probe_disconnected {
            self.last_xinput_probe = now;
        }

        let mut merged: u16 = 0;
        for idx in 0..4usize {
            if !self.xinput_connected[idx] && !probe_disconnected {
                continue;
            }
            let mut st = XInputState::default();
            let res = unsafe { xinput_fn(idx as u32, &mut st) };
            if res == 0 {
                self.xinput_connected[idx] = true;
                merged |= st.gamepad.w_buttons;
            } else {
                self.xinput_connected[idx] = false;
            }
        }

        if merged == 0 {
            return (false, false, false, false, false, false, false);
        }
        let combo_mask = pad_combo.xinput_mask();
        let open = combo_mask != 0 && (merged & combo_mask) == combo_mask;
        if !menu_open {
            return (open, false, false, false, false, false, false);
        }
        let nav_btns = if open { merged & !combo_mask } else { merged };
        (
            open,
            (nav_btns & XINPUT_BTN_DPAD_UP) != 0,
            (nav_btns & XINPUT_BTN_DPAD_DOWN) != 0,
            (nav_btns & XINPUT_BTN_DPAD_LEFT) != 0,
            (nav_btns & XINPUT_BTN_DPAD_RIGHT) != 0,
            (nav_btns & XINPUT_BTN_A) != 0,
            (nav_btns & XINPUT_BTN_B) != 0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppression_flags_block_only_toggle_when_closed_and_full_nav_or_typing_when_open() {
        MP_INPUT_STATE
            .block_open_vk
            .store(DEFAULT_MENU_KEY_VK, Ordering::Release);

        // Closed: only toggle key is set; nav/arrows/pad/full-kb are all false.
        sync_suppression_flags(false, false);
        assert_eq!(MP_INPUT_STATE.block_open_vk.load(Ordering::Acquire), 0x7A);
        assert!(!MP_INPUT_STATE.block_menu_nav.load(Ordering::Acquire));
        assert!(!MP_INPUT_STATE.block_arrows.load(Ordering::Acquire));
        assert!(!MP_INPUT_STATE.block_dpad.load(Ordering::Acquire));
        assert!(!MP_INPUT_STATE.block_pad_capture.load(Ordering::Acquire));
        assert!(!MP_INPUT_STATE.hold_larp_pad.load(Ordering::Acquire));
        assert!(!MP_INPUT_STATE.block_full_keyboard.load(Ordering::Acquire));

        // Open (navigation): nav + pad hold active, full keyboard still false.
        sync_suppression_flags(true, false);
        assert!(MP_INPUT_STATE.block_menu_nav.load(Ordering::Acquire));
        assert!(MP_INPUT_STATE.block_arrows.load(Ordering::Acquire));
        assert!(MP_INPUT_STATE.block_dpad.load(Ordering::Acquire));
        assert!(MP_INPUT_STATE.block_pad_capture.load(Ordering::Acquire));
        assert!(MP_INPUT_STATE.hold_larp_pad.load(Ordering::Acquire));
        assert!(!MP_INPUT_STATE.block_full_keyboard.load(Ordering::Acquire));

        // Open + typing text: full keyboard also blocked.
        sync_suppression_flags(true, true);
        assert!(MP_INPUT_STATE.block_full_keyboard.load(Ordering::Acquire));

        // Reset clean.
        sync_suppression_flags(false, false);
    }
}

/// Monotonic milliseconds since the first call (for key repeat).
fn mono_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[cfg(test)]
mod edit_repeat_tests {
    use super::EditRepeat;

    #[test]
    fn fires_once_then_repeats_after_delay() {
        let mut r = EditRepeat::default();
        assert_eq!(r.step(0, true, 1000), 1, "press fires once");
        assert_eq!(r.step(0, true, 1100), 0);
        assert_eq!(r.step(0, true, 1399), 0, "no repeat before the delay");
        let mut total = 0;
        let mut t = 1400;
        while t <= 1400 + 330 {
            total += r.step(0, true, t);
            t += 8;
        }
        assert!((9..=11).contains(&total), "about 10 repeats in 330 ms at 33 ms, got {total}");
        assert_eq!(r.step(0, false, 2000), 0, "release stops it");
        assert_eq!(r.step(0, true, 2010), 1, "next press fires again");
    }

    #[test]
    fn slots_are_independent_and_capped() {
        let mut r = EditRepeat::default();
        assert_eq!(r.step(1, true, 0), 1);
        assert_eq!(r.step(2, false, 0), 0);
        // A long stall (e.g. a hitch) fires at most 8 at once.
        assert_eq!(r.step(1, true, 10_000), 8);
    }
}
