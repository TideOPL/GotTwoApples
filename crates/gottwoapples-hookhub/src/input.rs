// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared input arbitration across participating GotTwoApples DLLs:
//! - Lock-free OR-combined keyboard, `WM_CHAR`, `WM_MOUSEWHEEL`, XInput, and HID suppression;
//! - Single shared host PE32+ IAT input hook installation (`user32`, `xinput*`, `hid`);
//! - Single shared `GWLP_WNDPROC` subclass;
//! - Single shared `LARP_TRAINER=1` (`0x5A52_4F58_0000`) pad-hold arbitration ensuring
//!   `page.menu_open` is strictly `0` or `1` (required by `larp.exe`'s `cmp ecx, 1`) with the
//!   1500 ms post-close release latch.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, GWLP_WNDPROC, SetWindowLongPtrW, WM_CHAR, WM_KEYDOWN, WM_KEYUP,
    WM_MOUSEWHEEL, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::pe_iat::{IatEntryKind, patch_iat_slot, pin_current_module, walk_pe_iat};
use crate::shared::{MAX_INPUT_SLOTS, SharedMapping};
use crate::{HookHub, HubError, is_process_exiting};

// ---------------------------------------------------------------------------
// Public Input Suppression Types & Constants
// ---------------------------------------------------------------------------

/// LarpCity `LARP_TRAINER=1` shared page address ("ZROX", 64 KiB aligned).
pub const LARP_HOLD_ADDRESS: usize = 0x5A52_4F58_0000;
pub const LARP_HOLD_MAGIC: u32 = 0x5A52_4F58;
/// Buttons held back by LarpCity while `menu_open == 1`: D-Pad, A, B, LB, RB.
pub const LARP_HELD_BUTTONS: u32 = 0x0FCC;
/// Maximum duration of the post-close release latch while menu buttons remain held.
pub const LARP_RELEASE_LATCH_MAX_MS: u64 = 1500;
const LARP_PROBE_INTERVAL_MS: u64 = 1000;

/// HID suppression flag bits returned by [`HidFlagsFn`].
pub const HID_FLAG_DPAD_HAT: u32 = 1 << 0;
pub const HID_FLAG_PAD_CAPTURE: u32 = 1 << 1;
pub const HID_FLAG_SHOULDERS: u32 = 1 << 2;
pub const HID_FLAG_CROUCH: u32 = 1 << 3;
pub const HID_FLAG_MENU_ACTIONS: u32 = 1 << 4;

/// XInput button masks used for declarative `InputSuppressState` fallback.
pub const XINPUT_DPAD_MASK: u16 = 0x000F;
pub const XINPUT_CAPTURE_BUTTONS_MASK: u16 = 0xF33F;

pub const HIDP_STATUS_SUCCESS: i32 = 0x0011_0000;
pub const HIDP_INPUT_REPORT: u32 = 0;
pub const HID_USAGE_PAGE_GENERIC_DESKTOP: u16 = 0x01;
pub const HID_USAGE_GENERIC_HATSWITCH: u16 = 0x39;
pub const HID_USAGE_PAGE_BUTTON: u16 = 0x09;
pub const HID_HATSWITCH_NEUTRAL: u32 = 8;

pub const RID_INPUT: u32 = 0x1000_0003;
pub const RIM_TYPEKEYBOARD: u32 = 1;

/// Lock-free input suppression state published by each DLL into `InputHub`.
///
/// All fields are atomic so a static `&'static InputSuppressState` can be updated lock-free from
/// any thread (e.g. toggling menu open, text-prompt capture, or rebinding `open_vk`).
#[repr(C)]
pub struct InputSuppressState {
    pub block_arrows: AtomicBool,
    /// Virtual-key code always blocked from the host game (`0` = none; e.g. `0x76` F7, `0x7A` F11).
    pub block_open_vk: AtomicU32,
    /// Blocks entire keyboard (`0x08..=0xFE`) + `WM_CHAR`/`WM_SYSCHAR` (modal text prompt / IP entry).
    pub block_full_keyboard: AtomicBool,
    pub block_mouse_wheel: AtomicBool,
    /// Requests `LARP_TRAINER=1` pad hold (`0x5A52_4F58_0000`, `menu_open = 1`).
    pub hold_larp_pad: AtomicBool,
    /// Blocks full MP menu navigation keys: Arrows, Enter, Backspace, Esc, Numpad 0/2/4/5/6/8.
    pub block_menu_nav: AtomicBool,
    /// Blocks D-Pad in XInput & HID fallback hooks.
    pub block_dpad: AtomicBool,
    /// Blocks all modal pad capture buttons (`0xF33F` / HID button page) in XInput & HID fallback.
    pub block_pad_capture: AtomicBool,
    /// Optional XInput toggle-chord mask (e.g. `RB | DPAD_LEFT = 0x0204`, `RB | DPAD_RIGHT = 0x0208`).
    /// When all bits in this mask are down simultaneously, the D-Pad bit (`& 0x000F`) is stripped.
    pub block_pad_toggle_chord: AtomicU32,
}

impl InputSuppressState {
    pub const fn new(open_vk: u32) -> Self {
        Self {
            block_arrows: AtomicBool::new(false),
            block_open_vk: AtomicU32::new(open_vk),
            block_full_keyboard: AtomicBool::new(false),
            block_mouse_wheel: AtomicBool::new(false),
            hold_larp_pad: AtomicBool::new(false),
            block_menu_nav: AtomicBool::new(false),
            block_dpad: AtomicBool::new(false),
            block_pad_capture: AtomicBool::new(false),
            block_pad_toggle_chord: AtomicU32::new(0),
        }
    }
}

/// Optional C-ABI callbacks for DLLs (like the full GotTwoApples trainer) that have dynamic
/// per-key / per-pad / mouse-wheel suppression rules beyond [`InputSuppressState`].
pub type BlocksVkFn = unsafe extern "system" fn(vk: u32, user_data: usize) -> u8;
pub type BlocksCharFn = unsafe extern "system" fn(user_data: usize) -> u8;
/// Notifies a DLL of `WM_MOUSEWHEEL` `delta`. Returns non-zero (`1`) to swallow the message.
pub type MouseWheelFn = unsafe extern "system" fn(delta: i32, user_data: usize) -> u8;
/// Returns the `XINPUT_GAMEPAD_*` button bitmask to strip for `user_index`.
pub type XInputMaskFn =
    unsafe extern "system" fn(user_index: u32, raw_buttons: u16, user_data: usize) -> u16;
/// Returns a bitmask of `HID_FLAG_*` bits.
pub type HidFlagsFn = unsafe extern "system" fn(user_data: usize) -> u32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct InputFilterCallbacks {
    pub blocks_vk: Option<BlocksVkFn>,
    pub blocks_char: Option<BlocksCharFn>,
    pub on_mouse_wheel: Option<MouseWheelFn>,
    pub xinput_mask: Option<XInputMaskFn>,
    pub hid_flags: Option<HidFlagsFn>,
    pub user_data: usize,
}

/// Outcome of [`HookHub::install_host_input_iat_hooks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IatInstallOutcome {
    Installed(Vec<&'static str>),
    AlreadyInstalledByPeer,
    SkippedNullBase,
}

// ---------------------------------------------------------------------------
// Input Slot Registration & Lock-Free OR Queries
// ---------------------------------------------------------------------------

pub(crate) fn register_slot(
    mapping: &SharedMapping,
    state: *const InputSuppressState,
    callbacks: InputFilterCallbacks,
) -> Result<usize, HubError> {
    let _guard = mapping.lock();
    let ih = &mapping.shared().input;
    for idx in 0..MAX_INPUT_SLOTS {
        let slot = &ih.slots[idx];
        if slot.active.load(Ordering::Acquire) == 0
            && slot.in_flight.load(Ordering::Acquire) == 0
            && slot.state_ptr.load(Ordering::Acquire) == 0
            && slot.blocks_vk_fn.load(Ordering::Acquire) == 0
        {
            slot.state_ptr.store(state as usize, Ordering::Release);
            slot.blocks_vk_fn.store(
                callbacks.blocks_vk.map_or(0, |f| f as *const () as usize),
                Ordering::Release,
            );
            slot.blocks_char_fn.store(
                callbacks.blocks_char.map_or(0, |f| f as *const () as usize),
                Ordering::Release,
            );
            slot.mouse_wheel_fn.store(
                callbacks
                    .on_mouse_wheel
                    .map_or(0, |f| f as *const () as usize),
                Ordering::Release,
            );
            slot.xinput_mask_fn.store(
                callbacks
                    .xinput_mask
                    .map_or(0, |f| f as *const () as usize),
                Ordering::Release,
            );
            slot.hid_flags_fn.store(
                callbacks.hid_flags.map_or(0, |f| f as *const () as usize),
                Ordering::Release,
            );
            slot.user_data.store(callbacks.user_data, Ordering::Release);
            slot.active.store(1, Ordering::Release);
            return Ok(idx);
        }
    }
    Err(HubError::SlotsFull)
}

pub(crate) fn unregister_slot(mapping: &SharedMapping, slot_idx: usize) {
    if slot_idx >= MAX_INPUT_SLOTS {
        return;
    }
    let ih = &mapping.shared().input;
    let slot = &ih.slots[slot_idx];
    slot.active.store(0, Ordering::Release);
    slot.state_ptr.store(0, Ordering::Release);
    slot.blocks_vk_fn.store(0, Ordering::Release);
    slot.blocks_char_fn.store(0, Ordering::Release);
    slot.mouse_wheel_fn.store(0, Ordering::Release);
    slot.xinput_mask_fn.store(0, Ordering::Release);
    slot.hid_flags_fn.store(0, Ordering::Release);

    if is_process_exiting() {
        return;
    }
    let mut spins = 0u32;
    while slot.in_flight.load(Ordering::Acquire) != 0 {
        spins = spins.saturating_add(1);
        if spins < 64 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
        if is_process_exiting() {
            break;
        }
    }
}

#[inline]
fn is_keyboard_vk(vk: u32) -> bool {
    (0x08..=0xFE).contains(&vk)
}

#[inline]
fn is_menu_nav_vk(vk: u32) -> bool {
    matches!(
        vk,
        0x25..=0x28 | 0x0D | 0x08 | 0x1B | 0x60 | 0x62 | 0x64..=0x66 | 0x68
    )
}

/// Returns `true` if ANY active registered DLL suppresses `vk`.
pub(crate) fn any_blocks_vk(mapping: &SharedMapping, vk: u32) -> bool {
    let ih = &mapping.shared().input;
    for slot in &ih.slots {
        if slot.active.load(Ordering::Acquire) == 0 {
            continue;
        }
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        let mut blocked = false;
        if slot.active.load(Ordering::Acquire) != 0 {
            let st_ptr = slot.state_ptr.load(Ordering::Acquire);
            if st_ptr != 0 {
                let st = unsafe { &*(st_ptr as *const InputSuppressState) };
                if st.block_full_keyboard.load(Ordering::Acquire) && is_keyboard_vk(vk) {
                    blocked = true;
                } else {
                    let open_vk = st.block_open_vk.load(Ordering::Relaxed);
                    if open_vk != 0 && vk == open_vk {
                        blocked = true;
                    } else if st.block_arrows.load(Ordering::Acquire)
                        && (0x25..=0x28).contains(&vk)
                    {
                        blocked = true;
                    } else if st.block_menu_nav.load(Ordering::Acquire) && is_menu_nav_vk(vk) {
                        blocked = true;
                    }
                }
            }
            if !blocked {
                let f_ptr = slot.blocks_vk_fn.load(Ordering::Acquire);
                if f_ptr != 0 {
                    let ud = slot.user_data.load(Ordering::Acquire);
                    let f: BlocksVkFn = unsafe { std::mem::transmute(f_ptr) };
                    if unsafe { f(vk, ud) } != 0 {
                        blocked = true;
                    }
                }
            }
        }
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
        if blocked {
            return true;
        }
    }
    false
}

/// Returns `true` if ANY active registered DLL suppresses `WM_CHAR` / `WM_SYSCHAR`.
pub(crate) fn any_blocks_char(mapping: &SharedMapping) -> bool {
    let ih = &mapping.shared().input;
    for slot in &ih.slots {
        if slot.active.load(Ordering::Acquire) == 0 {
            continue;
        }
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        let mut blocked = false;
        if slot.active.load(Ordering::Acquire) != 0 {
            let st_ptr = slot.state_ptr.load(Ordering::Acquire);
            if st_ptr != 0 {
                let st = unsafe { &*(st_ptr as *const InputSuppressState) };
                if st.block_full_keyboard.load(Ordering::Acquire) {
                    blocked = true;
                }
            }
            if !blocked {
                let f_ptr = slot.blocks_char_fn.load(Ordering::Acquire);
                if f_ptr != 0 {
                    let ud = slot.user_data.load(Ordering::Acquire);
                    let f: BlocksCharFn = unsafe { std::mem::transmute(f_ptr) };
                    if unsafe { f(ud) } != 0 {
                        blocked = true;
                    }
                }
            }
        }
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
        if blocked {
            return true;
        }
    }
    false
}

/// Notifies all active subscribers of a `WM_MOUSEWHEEL` event; returns `true` if ANY subscriber
/// requests swallowing it from the host game.
pub(crate) fn dispatch_mouse_wheel(mapping: &SharedMapping, delta: i32) -> bool {
    let ih = &mapping.shared().input;
    let mut swallow = false;
    for slot in &ih.slots {
        if slot.active.load(Ordering::Acquire) == 0 {
            continue;
        }
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        if slot.active.load(Ordering::Acquire) != 0 {
            let st_ptr = slot.state_ptr.load(Ordering::Acquire);
            if st_ptr != 0 {
                let st = unsafe { &*(st_ptr as *const InputSuppressState) };
                if st.block_mouse_wheel.load(Ordering::Acquire) {
                    swallow = true;
                }
            }
            let f_ptr = slot.mouse_wheel_fn.load(Ordering::Acquire);
            if f_ptr != 0 {
                let ud = slot.user_data.load(Ordering::Acquire);
                let f: MouseWheelFn = unsafe { std::mem::transmute(f_ptr) };
                if unsafe { f(delta, ud) } != 0 {
                    swallow = true;
                }
            }
        }
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
    swallow
}

/// Computes the OR of all XInput button masks to clear for `(user_index, raw_buttons)`.
pub(crate) fn combined_xinput_mask(
    mapping: &SharedMapping,
    user_index: u32,
    raw_buttons: u16,
) -> u16 {
    let ih = &mapping.shared().input;
    let mut mask = 0u16;
    for slot in &ih.slots {
        if slot.active.load(Ordering::Acquire) == 0 {
            continue;
        }
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        if slot.active.load(Ordering::Acquire) != 0 {
            let st_ptr = slot.state_ptr.load(Ordering::Acquire);
            if st_ptr != 0 {
                let st = unsafe { &*(st_ptr as *const InputSuppressState) };
                if st.block_pad_capture.load(Ordering::Acquire) {
                    mask |= XINPUT_CAPTURE_BUTTONS_MASK;
                } else if st.block_dpad.load(Ordering::Acquire) {
                    mask |= XINPUT_DPAD_MASK;
                }
                let chord = st.block_pad_toggle_chord.load(Ordering::Relaxed) as u16;
                if chord != 0 && (raw_buttons & chord) == chord {
                    mask |= chord & XINPUT_DPAD_MASK;
                }
            }
            let f_ptr = slot.xinput_mask_fn.load(Ordering::Acquire);
            if f_ptr != 0 {
                let ud = slot.user_data.load(Ordering::Acquire);
                let f: XInputMaskFn = unsafe { std::mem::transmute(f_ptr) };
                mask |= unsafe { f(user_index, raw_buttons, ud) };
            }
        }
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
    mask
}

/// Computes the OR of all HID suppression flags (`HID_FLAG_*`).
pub(crate) fn combined_hid_flags(mapping: &SharedMapping) -> u32 {
    let ih = &mapping.shared().input;
    let mut flags = 0u32;
    for slot in &ih.slots {
        if slot.active.load(Ordering::Acquire) == 0 {
            continue;
        }
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        if slot.active.load(Ordering::Acquire) != 0 {
            let st_ptr = slot.state_ptr.load(Ordering::Acquire);
            if st_ptr != 0 {
                let st = unsafe { &*(st_ptr as *const InputSuppressState) };
                if st.block_dpad.load(Ordering::Acquire) {
                    flags |= HID_FLAG_DPAD_HAT;
                }
                if st.block_pad_capture.load(Ordering::Acquire) {
                    flags |= HID_FLAG_PAD_CAPTURE;
                }
            }
            let f_ptr = slot.hid_flags_fn.load(Ordering::Acquire);
            if f_ptr != 0 {
                let ud = slot.user_data.load(Ordering::Acquire);
                let f: HidFlagsFn = unsafe { std::mem::transmute(f_ptr) };
                flags |= unsafe { f(ud) };
            }
        }
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
    flags
}

// ---------------------------------------------------------------------------
// Shared LARP_TRAINER=1 (0x5A52_4F58_0000) Arbitration
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct LarpHoldPage {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub buttons: AtomicU32,
    pub menu_open: AtomicU32,
    pub heartbeat: AtomicU32,
}

#[derive(Debug, PartialEq, Eq)]
enum LarpStep {
    Hold,
    Release,
    Idle,
}

fn decide_larp_step(
    want: bool,
    holding: bool,
    menu_buttons_down: bool,
    now_ms: u64,
    release_until: &mut u64,
) -> LarpStep {
    if want {
        *release_until = 0;
        return LarpStep::Hold;
    }
    if !holding {
        return LarpStep::Idle;
    }
    if *release_until == 0 {
        *release_until = now_ms.saturating_add(LARP_RELEASE_LATCH_MAX_MS);
    }
    if menu_buttons_down && now_ms < *release_until {
        LarpStep::Hold
    } else {
        *release_until = 0;
        LarpStep::Release
    }
}

fn probe_larp_page_at(address: usize) -> bool {
    if address < 0x10000 {
        return false;
    }
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let n = unsafe {
        VirtualQuery(
            address as *const c_void,
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if n == 0 || mbi.State != MEM_COMMIT || mbi.Protect != PAGE_READWRITE {
        return false;
    }
    let page = unsafe { &*(address as *const LarpHoldPage) };
    page.magic.load(Ordering::Acquire) == LARP_HOLD_MAGIC
}

/// Computes the union bitmask of all registered slots asserting `hold_larp_pad`.
fn compute_larp_hold_mask(mapping: &SharedMapping) -> u64 {
    let ih = &mapping.shared().input;
    let mut mask = 0u64;
    for (idx, slot) in ih.slots.iter().enumerate() {
        if slot.active.load(Ordering::Acquire) == 0 {
            continue;
        }
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        if slot.active.load(Ordering::Acquire) != 0 {
            let st_ptr = slot.state_ptr.load(Ordering::Acquire);
            if st_ptr != 0 {
                let st = unsafe { &*(st_ptr as *const InputSuppressState) };
                if st.hold_larp_pad.load(Ordering::Acquire) {
                    mask |= 1u64 << idx;
                }
            }
        }
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
    ih.larp_hold_mask.store(mask, Ordering::Release);
    mask
}

/// Drives the `LARP_TRAINER=1` page at `page_addr` from the OR of all registered
/// `InputSuppressState::hold_larp_pad` flags.
///
/// Guarantees `page.menu_open` is ALWAYS strictly `0` or `1` (never a refcount/bitmask like `2`
/// or `3`, because `larp.exe` checks `cmp ecx, 1`), and preserves the 1500 ms post-close release
/// latch until all held-back buttons (`0x0FCC`) are released.
///
/// Returns `true` if the LarpCity shared page is attached.
pub(crate) fn tick_shared_larp_hold_at(
    mapping: &SharedMapping,
    page_addr: usize,
    now_ms: u64,
) -> bool {
    let ih = &mapping.shared().input;
    let mask = compute_larp_hold_mask(mapping);
    let want = mask != 0;

    // Acquire tiny cross-DLL spinlock so two 120 Hz input threads never race on holding/latch.
    while ih
        .larp_tick_lock
        .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        std::hint::spin_loop();
    }

    let attached = (|| -> bool {
        if ih.larp_found.load(Ordering::Acquire) == 0 {
            let last = ih.larp_last_probe_ms.load(Ordering::Relaxed);
            if last != 0 && now_ms.saturating_sub(last) < LARP_PROBE_INTERVAL_MS {
                return false;
            }
            ih.larp_last_probe_ms
                .store(now_ms.max(1), Ordering::Relaxed);
            if !probe_larp_page_at(page_addr) {
                return false;
            }
            ih.larp_found.store(1, Ordering::Release);
        }

        let page = unsafe { &*(page_addr as *const LarpHoldPage) };
        let holding = ih.larp_holding.load(Ordering::Relaxed) != 0;
        let down = (page.buttons.load(Ordering::Acquire) & LARP_HELD_BUTTONS) != 0;
        let mut until = ih.larp_release_until_ms.load(Ordering::Relaxed);
        let step = decide_larp_step(want, holding, down, now_ms, &mut until);
        ih.larp_release_until_ms.store(until, Ordering::Relaxed);

        match step {
            LarpStep::Hold => {
                page.heartbeat.fetch_add(1, Ordering::AcqRel);
                // Strictly write `1` (never a refcount/bitmask!).
                if !holding || page.menu_open.load(Ordering::Acquire) != 1 {
                    page.menu_open.store(1, Ordering::Release);
                }
                ih.larp_holding.store(1, Ordering::Relaxed);
            }
            LarpStep::Release => {
                page.menu_open.store(0, Ordering::Release);
                ih.larp_holding.store(0, Ordering::Relaxed);
            }
            LarpStep::Idle => {}
        }
        true
    })();

    ih.larp_tick_lock.store(0, Ordering::Release);
    attached
}

/// Reads the live unified GameInput button bitmask from LarpCity's shared page if attached.
pub(crate) fn larp_read_buttons_at(mapping: &SharedMapping, page_addr: usize) -> Option<u32> {
    if mapping.shared().input.larp_found.load(Ordering::Acquire) == 0 {
        return None;
    }
    let page = unsafe { &*(page_addr as *const LarpHoldPage) };
    Some(page.buttons.load(Ordering::Acquire))
}

// ---------------------------------------------------------------------------
// Shared GWLP_WNDPROC Subclass
// ---------------------------------------------------------------------------

static ORIG_WNDPROCS: OnceLock<Mutex<HashMap<usize, isize>>> = OnceLock::new();
static FAST_WNDPROC_HWND: AtomicUsize = AtomicUsize::new(0);
static FAST_WNDPROC_FN: AtomicUsize = AtomicUsize::new(0);

fn orig_wndprocs() -> &'static Mutex<HashMap<usize, isize>> {
    ORIG_WNDPROCS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn install_wndproc_subclass(mapping: &SharedMapping, hwnd: *mut c_void) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let key = hwnd as usize;
    let ih = &mapping.shared().input;

    // Cross-DLL dedup: if another DLL already subclassed this exact HWND, skip.
    let _hub_guard = mapping.lock();
    if ih.wndproc_installed.load(Ordering::Acquire) != 0
        && ih.wndproc_hwnd.load(Ordering::Acquire) == key
    {
        return false;
    }
    let Ok(mut map) = orig_wndprocs().lock() else {
        return false;
    };
    if map.contains_key(&key) {
        return false;
    }

    let _ = pin_current_module(hub_wndproc as *const () as *const c_void);
    let prev = unsafe { SetWindowLongPtrW(hwnd as HWND, GWLP_WNDPROC, hub_wndproc as *const () as isize) };
    if prev != 0 {
        map.insert(key, prev);
        if FAST_WNDPROC_HWND.load(Ordering::Relaxed) == 0 {
            FAST_WNDPROC_FN.store(prev as usize, Ordering::Relaxed);
            FAST_WNDPROC_HWND.store(key, Ordering::Release);
        }
        ih.wndproc_hwnd.store(key, Ordering::Release);
        ih.wndproc_installed.store(1, Ordering::Release);
        true
    } else {
        false
    }
}

unsafe extern "system" fn hub_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Ok(hub) = HookHub::attach_or_create() {
        if msg == WM_MOUSEWHEEL {
            let delta = ((wparam >> 16) as u16) as i16 as i32;
            if hub.handle_mouse_wheel(delta) {
                return 0;
            }
        } else if matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) {
            if hub.blocks_vk((wparam & 0xFFFF) as u32) {
                return 0;
            }
        } else if matches!(msg, WM_CHAR | WM_SYSCHAR) && hub.blocks_char() {
            return 0;
        }
    }

    let key = hwnd as usize;
    let prev = if FAST_WNDPROC_HWND.load(Ordering::Acquire) == key {
        FAST_WNDPROC_FN.load(Ordering::Relaxed) as isize
    } else {
        orig_wndprocs()
            .lock()
            .ok()
            .and_then(|m| m.get(&key).copied())
            .unwrap_or(0)
    };
    if prev != 0 {
        let f: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
            unsafe { std::mem::transmute(prev) };
        return unsafe { CallWindowProcW(Some(f), hwnd, msg, wparam, lparam) };
    }
    0
}

// ---------------------------------------------------------------------------
// Shared Host PE32+ IAT Input Hooks (user32 / xinput* / hid)
// ---------------------------------------------------------------------------

pub static ORIG_GET_ASYNC_KEY_STATE: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_GET_KEY_STATE: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_GET_KEYBOARD_STATE: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_GET_RAW_INPUT_DATA: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_XINPUT_1_4: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_XINPUT_1_4_EX: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_XINPUT_9_1_0: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_XINPUT_1_3: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_XINPUT_1_3_EX: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_HIDP_GET_USAGE_VALUE: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_HIDP_GET_USAGES: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_HIDD_GET_ATTRIBUTES: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_READ_FILE: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_GET_OVERLAPPED_RESULT: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_GET_OVERLAPPED_RESULT_EX: AtomicUsize = AtomicUsize::new(0);
pub static ORIG_CLOSE_HANDLE: AtomicUsize = AtomicUsize::new(0);

type GetAsyncKeyStateFn = unsafe extern "system" fn(i32) -> i16;
type GetKeyStateFn = unsafe extern "system" fn(i32) -> i16;
type GetKeyboardStateFn = unsafe extern "system" fn(*mut u8) -> i32;
type GetRawInputDataFn =
    unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut u32, u32) -> u32;
type XInputGetStateFn = unsafe extern "system" fn(u32, *mut XInputState) -> u32;
type HidPGetUsageValueFn = unsafe extern "system" fn(
    u32,
    u16,
    u16,
    u16,
    *mut u32,
    *mut c_void,
    *mut u8,
    u32,
) -> i32;
type HidPGetUsagesFn = unsafe extern "system" fn(
    u32,
    u16,
    u16,
    *mut u16,
    *mut u32,
    *mut c_void,
    *mut u8,
    u32,
) -> i32;
type HidDGetAttributesFn =
    unsafe extern "system" fn(*mut c_void, *mut HiddAttributes) -> u8;
type ReadFileFn =
    unsafe extern "system" fn(*mut c_void, *mut u8, u32, *mut u32, *mut c_void) -> i32;
type GetOverlappedResultFn =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u32, i32) -> i32;
type GetOverlappedResultExFn =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u32, u32, i32) -> i32;
type CloseHandleFn = unsafe extern "system" fn(*mut c_void) -> i32;
type GetFileTypeFn = unsafe extern "system" fn(*mut c_void) -> u32;

/// Win32 `HIDD_ATTRIBUTES` layout (`Size = 12`, `VendorID`, `ProductID`, `VersionNumber`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HiddAttributes {
    pub size: u32,
    pub vendor_id: u16,
    pub product_id: u16,
    pub version_number: u16,
}

/// Sony USB vendor ID (`0x054C`) used by DualShock 4, DualSense, and Sony Wireless Adapter.
pub const SONY_VENDOR_ID: u16 = 0x054C;

/// Recognized Sony PlayStation HID controller families (matching VODKA's `gameinput/playstation.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SonyPadKind {
    DualShock4 = 1,
    DualSense = 2,
}

/// Classifies a `(vendor_id, product_id)` pair into a supported Sony PlayStation pad family.
pub const fn classify_sony_pad(vendor_id: u16, product_id: u16) -> Option<SonyPadKind> {
    if vendor_id != SONY_VENDOR_ID {
        return None;
    }
    match product_id {
        0x05C4 | 0x09CC | 0x0BA0 => Some(SonyPadKind::DualShock4),
        0x0CE6 | 0x0DF2 => Some(SonyPadKind::DualSense),
        _ => None,
    }
}

/// Returns the byte offset of the 3-byte Sony button block (`[dpad+face, shoulders+menu, ps+touchpad]`)
/// inside a raw HID input report, matching VODKA's `gameinput/playstation.rs`.
pub fn ps_report_button_offset(
    kind: SonyPadKind,
    is_bluetooth: bool,
    report: &[u8],
) -> Option<usize> {
    let report_id = *report.first()?;
    let off = match (kind, report_id) {
        (SonyPadKind::DualSense, 0x31) => 9,
        (SonyPadKind::DualSense, 0x01) => {
            if is_bluetooth {
                5
            } else {
                8
            }
        }
        (SonyPadKind::DualShock4, 0x11) => 7,
        (SonyPadKind::DualShock4, 0x01) => 5,
        _ => return None,
    };
    (report.len() >= off + 3).then_some(off)
}

/// Decodes a 3-byte Sony PlayStation button slice into LarpCity / GameInput `GameInputGamepadButtons` bits.
pub fn decode_ps_buttons_to_larp(btn_bytes: &[u8]) -> u32 {
    if btn_bytes.len() < 2 {
        return 0;
    }
    let b0 = btn_bytes[0];
    let b1 = btn_bytes[1];
    let mut out = 0u32;

    // D-Pad hat switch in low nibble of b0 (0=N, 1=NE, 2=E, 3=SE, 4=S, 5=SW, 6=W, 7=NW, >=8=Neutral).
    match b0 & 0x0F {
        0 => out |= 0x0040,          // Up
        1 => out |= 0x0040 | 0x0200, // Up + Right
        2 => out |= 0x0200,          // Right
        3 => out |= 0x0080 | 0x0200, // Down + Right
        4 => out |= 0x0080,          // Down
        5 => out |= 0x0080 | 0x0100, // Down + Left
        6 => out |= 0x0100,          // Left
        7 => out |= 0x0040 | 0x0100, // Up + Left
        _ => {}
    }

    // Face buttons in high nibble of b0.
    if (b0 & 0x10) != 0 {
        out |= 0x0010; // Square -> X
    }
    if (b0 & 0x20) != 0 {
        out |= 0x0004; // Cross -> A
    }
    if (b0 & 0x40) != 0 {
        out |= 0x0008; // Circle -> B
    }
    if (b0 & 0x80) != 0 {
        out |= 0x0020; // Triangle -> Y
    }

    // Shoulders / Menu / View / Stick clicks in b1.
    if (b1 & 0x01) != 0 {
        out |= 0x0400; // L1 -> LB
    }
    if (b1 & 0x02) != 0 {
        out |= 0x0800; // R1 -> RB
    }
    if (b1 & 0x10) != 0 {
        out |= 0x0002; // Create/Share -> View
    }
    if (b1 & 0x20) != 0 {
        out |= 0x0001; // Options -> Menu
    }
    if (b1 & 0x40) != 0 {
        out |= 0x1000; // L3
    }
    if (b1 & 0x80) != 0 {
        out |= 0x2000; // R3
    }
    out
}

/// Decodes a 3-byte Sony PlayStation button slice into XInput `wButtons` bits for HookHub mask queries.
pub fn decode_ps_buttons_to_xinput(btn_bytes: &[u8]) -> u16 {
    if btn_bytes.len() < 2 {
        return 0;
    }
    let b0 = btn_bytes[0];
    let b1 = btn_bytes[1];
    let mut out = 0u16;
    match b0 & 0x0F {
        0 => out |= 0x0001,          // Up
        1 => out |= 0x0001 | 0x0008, // Up + Right
        2 => out |= 0x0008,          // Right
        3 => out |= 0x0002 | 0x0008, // Down + Right
        4 => out |= 0x0002,          // Down
        5 => out |= 0x0002 | 0x0004, // Down + Left
        6 => out |= 0x0004,          // Left
        7 => out |= 0x0001 | 0x0004, // Up + Left
        _ => {}
    }
    if (b0 & 0x10) != 0 {
        out |= 0x4000; // Square -> X
    }
    if (b0 & 0x20) != 0 {
        out |= 0x1000; // Cross -> A
    }
    if (b0 & 0x40) != 0 {
        out |= 0x2000; // Circle -> B
    }
    if (b0 & 0x80) != 0 {
        out |= 0x8000; // Triangle -> Y
    }
    if (b1 & 0x01) != 0 {
        out |= 0x0100; // L1 -> LB
    }
    if (b1 & 0x02) != 0 {
        out |= 0x0200; // R1 -> RB
    }
    if (b1 & 0x10) != 0 {
        out |= 0x0020; // Share -> Back
    }
    if (b1 & 0x20) != 0 {
        out |= 0x0010; // Options -> Start
    }
    if (b1 & 0x40) != 0 {
        out |= 0x0040; // L3
    }
    if (b1 & 0x80) != 0 {
        out |= 0x0080; // R3
    }
    out
}

fn dpad_bits_to_hat(dpad: u16) -> u8 {
    let up = (dpad & 0x0001) != 0;
    let down = (dpad & 0x0002) != 0;
    let left = (dpad & 0x0004) != 0;
    let right = (dpad & 0x0008) != 0;
    match (up, down, left, right) {
        (true, false, false, false) => 0,
        (true, false, false, true) => 1,
        (false, false, false, true) => 2,
        (false, true, false, true) => 3,
        (false, true, false, false) => 4,
        (false, true, true, false) => 5,
        (false, false, true, false) => 6,
        (true, false, true, false) => 7,
        _ => 8,
    }
}

/// Clears suppressed buttons in-place on a 3-byte Sony PlayStation HID button block using
/// HookHub's combined XInput mask and HID suppression flags.
pub fn apply_ps_button_suppression(btn_bytes: &mut [u8], xinput_mask: u16, hid_flags: u32) {
    if btn_bytes.len() < 3 {
        return;
    }
    let mut mask = xinput_mask;
    if (hid_flags & HID_FLAG_DPAD_HAT) != 0 {
        mask |= XINPUT_DPAD_MASK;
    }
    if (hid_flags & HID_FLAG_PAD_CAPTURE) != 0 {
        mask |= XINPUT_CAPTURE_BUTTONS_MASK;
    }
    if (hid_flags & HID_FLAG_SHOULDERS) != 0 {
        mask |= 0x0300; // LB | RB
    }
    if (hid_flags & HID_FLAG_CROUCH) != 0 {
        mask |= 0x2000; // Circle / B
    }
    if (hid_flags & HID_FLAG_MENU_ACTIONS) != 0 {
        mask |= 0x1000 | 0x4000 | 0x8000; // A | X | Y
    }
    if mask == 0 {
        return;
    }

    let raw_xi = decode_ps_buttons_to_xinput(btn_bytes);
    let kept_dpad = (raw_xi & XINPUT_DPAD_MASK) & !(mask & XINPUT_DPAD_MASK);
    let mut b0 = (btn_bytes[0] & 0xF0) | dpad_bits_to_hat(kept_dpad);
    if (mask & 0x4000) != 0 {
        b0 &= !0x10; // Square
    }
    if (mask & 0x1000) != 0 {
        b0 &= !0x20; // Cross
    }
    if (mask & 0x2000) != 0 {
        b0 &= !0x40; // Circle
    }
    if (mask & 0x8000) != 0 {
        b0 &= !0x80; // Triangle
    }
    btn_bytes[0] = b0;

    let mut b1 = btn_bytes[1];
    if (mask & 0x0100) != 0 {
        b1 &= !0x01; // L1
    }
    if (mask & 0x0200) != 0 {
        b1 &= !0x02; // R1
    }
    if (mask & 0x0020) != 0 {
        b1 &= !0x10; // Share/Create
    }
    if (mask & 0x0010) != 0 {
        b1 &= !0x20; // Options
    }
    if (mask & 0x0040) != 0 {
        b1 &= !0x40; // L3
    }
    if (mask & 0x0080) != 0 {
        b1 &= !0x80; // R3
    }
    btn_bytes[1] = b1;

    if (hid_flags & HID_FLAG_PAD_CAPTURE) != 0 || (mask & XINPUT_CAPTURE_BUTTONS_MASK) == XINPUT_CAPTURE_BUTTONS_MASK {
        btn_bytes[2] &= !0x02; // Touchpad click
    }
}

// ---------------------------------------------------------------------------
// Lock-Free Sony PlayStation HID Handle & Report Sniffer (VODKA gameinput/playstation.rs)
// ---------------------------------------------------------------------------

const MAX_PS_TRACKED_HANDLES: usize = 16;
const MAX_PS_PENDING_READS: usize = 16;
const MAX_NON_PS_CACHE: usize = 32;

static PS_HANDLE_KEYS: [AtomicUsize; MAX_PS_TRACKED_HANDLES] =
    [const { AtomicUsize::new(0) }; MAX_PS_TRACKED_HANDLES];
static PS_HANDLE_KINDS: [AtomicU32; MAX_PS_TRACKED_HANDLES] =
    [const { AtomicU32::new(0) }; MAX_PS_TRACKED_HANDLES];
static PS_TRACKED_COUNT: AtomicU32 = AtomicU32::new(0);

static NON_PS_HANDLE_CACHE: [AtomicUsize; MAX_NON_PS_CACHE] =
    [const { AtomicUsize::new(0) }; MAX_NON_PS_CACHE];
static NON_PS_CACHE_NEXT: AtomicU32 = AtomicU32::new(0);
static NON_PS_CACHE_USED: AtomicU32 = AtomicU32::new(0);

struct PendingPsRead {
    handle: AtomicUsize,
    overlapped: AtomicUsize,
    buf_ptr: AtomicUsize,
    buf_len: AtomicU32,
    /// Low byte = `SonyPadKind as u8`, bit 8 = `is_bluetooth`.
    meta: AtomicU32,
}

impl PendingPsRead {
    const fn empty() -> Self {
        Self {
            handle: AtomicUsize::new(0),
            overlapped: AtomicUsize::new(0),
            buf_ptr: AtomicUsize::new(0),
            buf_len: AtomicU32::new(0),
            meta: AtomicU32::new(0),
        }
    }
}

static PS_PENDING_READS: [PendingPsRead; MAX_PS_PENDING_READS] =
    [const { PendingPsRead::empty() }; MAX_PS_PENDING_READS];
static PS_PENDING_COUNT: AtomicU32 = AtomicU32::new(0);

static PS_HID_LAST_BUTTONS: AtomicU32 = AtomicU32::new(0);
static PS_HID_LAST_SEEN_MS: AtomicU64 = AtomicU64::new(0);
static PS_HID_LAST_KIND: AtomicU32 = AtomicU32::new(0);

#[inline]
fn ps_hid_now_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

fn ps_track_handle(handle: usize, kind: SonyPadKind) {
    if handle == 0 || handle == usize::MAX {
        return;
    }
    let kind_u32 = kind as u32;
    // Update existing entry if already tracked.
    for i in 0..MAX_PS_TRACKED_HANDLES {
        if PS_HANDLE_KEYS[i].load(Ordering::Acquire) == handle {
            PS_HANDLE_KINDS[i].store(kind_u32, Ordering::Release);
            return;
        }
    }
    // Insert into first free slot.
    for i in 0..MAX_PS_TRACKED_HANDLES {
        if PS_HANDLE_KEYS[i]
            .compare_exchange(0, handle, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            PS_HANDLE_KINDS[i].store(kind_u32, Ordering::Release);
            PS_TRACKED_COUNT.fetch_add(1, Ordering::Release);
            return;
        }
    }
}

fn ps_lookup_handle(handle: usize) -> Option<SonyPadKind> {
    if handle == 0 || PS_TRACKED_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    for i in 0..MAX_PS_TRACKED_HANDLES {
        if PS_HANDLE_KEYS[i].load(Ordering::Acquire) == handle {
            return match PS_HANDLE_KINDS[i].load(Ordering::Acquire) {
                1 => Some(SonyPadKind::DualShock4),
                2 => Some(SonyPadKind::DualSense),
                _ => None,
            };
        }
    }
    None
}

fn ps_is_cached_non_ps(handle: usize) -> bool {
    if NON_PS_CACHE_USED.load(Ordering::Acquire) == 0 {
        return false;
    }
    for slot in &NON_PS_HANDLE_CACHE {
        if slot.load(Ordering::Acquire) == handle {
            return true;
        }
    }
    false
}

fn ps_cache_non_ps(handle: usize) {
    if handle == 0 || handle == usize::MAX {
        return;
    }
    let idx = (NON_PS_CACHE_NEXT.fetch_add(1, Ordering::Relaxed) as usize) % MAX_NON_PS_CACHE;
    NON_PS_HANDLE_CACHE[idx].store(handle, Ordering::Release);
    NON_PS_CACHE_USED.store(1, Ordering::Release);
}

fn ps_untrack_handle(handle: usize) {
    if handle == 0 || handle == usize::MAX {
        return;
    }
    if PS_TRACKED_COUNT.load(Ordering::Acquire) != 0 {
        for i in 0..MAX_PS_TRACKED_HANDLES {
            if PS_HANDLE_KEYS[i]
                .compare_exchange(handle, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                PS_HANDLE_KINDS[i].store(0, Ordering::Release);
                PS_TRACKED_COUNT.fetch_sub(1, Ordering::Release);
            }
        }
    }
    if PS_PENDING_COUNT.load(Ordering::Acquire) != 0 {
        for slot in &PS_PENDING_READS {
            if slot.handle.load(Ordering::Acquire) == handle {
                slot.overlapped.store(0, Ordering::Release);
                slot.buf_ptr.store(0, Ordering::Release);
                slot.buf_len.store(0, Ordering::Release);
                slot.meta.store(0, Ordering::Release);
                if slot
                    .handle
                    .compare_exchange(handle, 0, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
                {
                    PS_PENDING_COUNT.fetch_sub(1, Ordering::Release);
                }
            }
        }
    }
    if NON_PS_CACHE_USED.load(Ordering::Acquire) != 0 {
        for slot in &NON_PS_HANDLE_CACHE {
            let _ = slot.compare_exchange(handle, 0, Ordering::AcqRel, Ordering::Relaxed);
        }
    }
}

fn ps_record_pending_read(
    handle: usize,
    overlapped: usize,
    buf_ptr: usize,
    buf_len: u32,
    kind: SonyPadKind,
    is_bt: bool,
) {
    let meta = (kind as u32) | if is_bt { 0x100 } else { 0 };
    // Reuse existing slot for the same `(handle, overlapped)` pair.
    for slot in &PS_PENDING_READS {
        if slot.handle.load(Ordering::Acquire) == handle
            && slot.overlapped.load(Ordering::Acquire) == overlapped
        {
            slot.buf_ptr.store(buf_ptr, Ordering::Relaxed);
            slot.buf_len.store(buf_len, Ordering::Relaxed);
            slot.meta.store(meta, Ordering::Release);
            return;
        }
    }
    for slot in &PS_PENDING_READS {
        if slot
            .handle
            .compare_exchange(0, handle, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            slot.buf_ptr.store(buf_ptr, Ordering::Relaxed);
            slot.buf_len.store(buf_len, Ordering::Relaxed);
            slot.meta.store(meta, Ordering::Relaxed);
            slot.overlapped.store(overlapped, Ordering::Release);
            PS_PENDING_COUNT.fetch_add(1, Ordering::Release);
            return;
        }
    }
}

fn ps_take_pending_read(handle: usize, overlapped: usize) -> Option<(usize, usize, SonyPadKind, bool)> {
    if PS_PENDING_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    for slot in &PS_PENDING_READS {
        if slot.handle.load(Ordering::Acquire) == handle
            && slot.overlapped.load(Ordering::Acquire) == overlapped
        {
            let buf_ptr = slot.buf_ptr.load(Ordering::Acquire);
            let buf_len = slot.buf_len.load(Ordering::Acquire) as usize;
            let meta = slot.meta.load(Ordering::Acquire);
            slot.overlapped.store(0, Ordering::Release);
            slot.buf_ptr.store(0, Ordering::Release);
            slot.buf_len.store(0, Ordering::Release);
            slot.meta.store(0, Ordering::Release);
            if slot
                .handle
                .compare_exchange(handle, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                PS_PENDING_COUNT.fetch_sub(1, Ordering::Release);
            }
            let kind = match meta & 0xFF {
                1 => SonyPadKind::DualShock4,
                2 => SonyPadKind::DualSense,
                _ => return None,
            };
            let is_bt = (meta & 0x100) != 0;
            return Some((buf_ptr, buf_len, kind, is_bt));
        }
    }
    None
}

fn resolve_real_get_file_type() -> Option<GetFileTypeFn> {
    static FN: OnceLock<Option<GetFileTypeFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        let h = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
        if h.is_null() {
            return None;
        }
        GetProcAddress(h, b"GetFileType\0".as_ptr()).map(|f| std::mem::transmute(f))
    })
}

fn resolve_real_hidd_get_attributes() -> Option<HidDGetAttributesFn> {
    let orig = ORIG_HIDD_GET_ATTRIBUTES.load(Ordering::Acquire);
    if orig != 0 {
        return Some(unsafe { std::mem::transmute(orig) });
    }
    static FN: OnceLock<Option<HidDGetAttributesFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        let h = GetModuleHandleA(b"hid.dll\0".as_ptr());
        if h.is_null() {
            return None;
        }
        GetProcAddress(h, b"HidD_GetAttributes\0".as_ptr()).map(|f| std::mem::transmute(f))
    })
}

fn lazy_probe_ps_handle(handle: *mut c_void) -> Option<SonyPadKind> {
    let key = handle as usize;
    if let Some(kind) = ps_lookup_handle(key) {
        return Some(kind);
    }
    if ps_is_cached_non_ps(key) {
        return None;
    }
    // Skip ordinary disk files (`FILE_TYPE_DISK == 1`) with zero HID IOCTLs.
    if let Some(get_ft) = resolve_real_get_file_type()
        && unsafe { get_ft(handle) } == 1
    {
        ps_cache_non_ps(key);
        return None;
    }
    let Some(get_attrs) = resolve_real_hidd_get_attributes() else {
        ps_cache_non_ps(key);
        return None;
    };
    let mut attrs = HiddAttributes {
        size: std::mem::size_of::<HiddAttributes>() as u32,
        ..Default::default()
    };
    if unsafe { get_attrs(handle, &mut attrs) } != 0
        && let Some(kind) = classify_sony_pad(attrs.vendor_id, attrs.product_id)
    {
        ps_track_handle(key, kind);
        return Some(kind);
    }
    ps_cache_non_ps(key);
    None
}

/// Sniffs raw PlayStation HID buttons into the lock-free HookHub snapshot and, when LarpCity's
/// `0x5A52_4F58_0000` shared page is NOT attached (e.g. VODKA), suppresses menu/chord buttons
/// in-place on `report` before the host game processes them.
pub fn filter_and_sniff_ps_report(
    hub: Option<&HookHub>,
    kind: SonyPadKind,
    is_bt: bool,
    report: &mut [u8],
) -> Option<u32> {
    let off = ps_report_button_offset(kind, is_bt, report)?;
    let raw_larp = decode_ps_buttons_to_larp(&report[off..off + 3]);
    let raw_xinput = decode_ps_buttons_to_xinput(&report[off..off + 3]);

    PS_HID_LAST_BUTTONS.store(raw_larp, Ordering::Release);
    PS_HID_LAST_KIND.store(kind as u32, Ordering::Release);
    PS_HID_LAST_SEEN_MS.store(ps_hid_now_ms(), Ordering::Release);

    if let Some(h) = hub
        && !h.larp_hold_attached()
    {
        let xi_mask = h.xinput_suppressed_mask(0, raw_xinput);
        let hid_flags = h.hid_suppress_flags();
        if xi_mask != 0 || hid_flags != 0 {
            apply_ps_button_suppression(&mut report[off..off + 3], xi_mask, hid_flags);
        }
    }
    Some(raw_larp)
}

/// Reads the live raw PlayStation HID button bitmask (in LarpCity/GameInput button layout)
/// sniffed from the host's PlayStation HID reader (`vodka.exe`'s `playstation.rs`), if a report
/// arrived within `max_age_ms`.
pub fn ps_hid_read_buttons(max_age_ms: u64) -> Option<u32> {
    let seen = PS_HID_LAST_SEEN_MS.load(Ordering::Acquire);
    if seen == 0 {
        return None;
    }
    if ps_hid_now_ms().saturating_sub(seen) > max_age_ms {
        return None;
    }
    Some(PS_HID_LAST_BUTTONS.load(Ordering::Acquire))
}

/// Returns `true` if the host's PlayStation HID reader delivered a report within `max_age_ms`.
pub fn ps_hid_seen_recently(max_age_ms: u64) -> bool {
    let seen = PS_HID_LAST_SEEN_MS.load(Ordering::Acquire);
    seen != 0 && ps_hid_now_ms().saturating_sub(seen) <= max_age_ms
}

/// Returns a short diagnostic label for the last sniffed PlayStation controller family.
pub fn ps_hid_last_kind_label() -> &'static str {
    match PS_HID_LAST_KIND.load(Ordering::Acquire) {
        1 => "DualShock 4",
        2 => "DualSense",
        _ => "PlayStation HID",
    }
}

/// Resets the PlayStation HID sniffer / handle tracking state (intended for unit tests).
pub fn ps_hid_reset_for_tests() {
    for i in 0..MAX_PS_TRACKED_HANDLES {
        PS_HANDLE_KEYS[i].store(0, Ordering::Release);
        PS_HANDLE_KINDS[i].store(0, Ordering::Release);
    }
    PS_TRACKED_COUNT.store(0, Ordering::Release);
    for slot in &NON_PS_HANDLE_CACHE {
        slot.store(0, Ordering::Release);
    }
    NON_PS_CACHE_NEXT.store(0, Ordering::Release);
    NON_PS_CACHE_USED.store(0, Ordering::Release);
    for slot in &PS_PENDING_READS {
        slot.handle.store(0, Ordering::Release);
        slot.overlapped.store(0, Ordering::Release);
        slot.buf_ptr.store(0, Ordering::Release);
        slot.buf_len.store(0, Ordering::Release);
        slot.meta.store(0, Ordering::Release);
    }
    PS_PENDING_COUNT.store(0, Ordering::Release);
    PS_HID_LAST_BUTTONS.store(0, Ordering::Release);
    PS_HID_LAST_SEEN_MS.store(0, Ordering::Release);
    PS_HID_LAST_KIND.store(0, Ordering::Release);
}

#[repr(C)]
pub struct RawInputHeader {
    pub dw_type: u32,
    pub dw_size: u32,
    pub h_device: *mut c_void,
    pub w_param: usize,
}

#[repr(C)]
pub struct RawKeyboard {
    pub make_code: u16,
    pub flags: u16,
    pub reserved: u16,
    pub vkey: u16,
    pub message: u32,
    pub extra_information: u32,
}

#[repr(C)]
pub struct RawInputKeyboardPacket {
    pub header: RawInputHeader,
    pub keyboard: RawKeyboard,
}

#[repr(C)]
pub struct XInputGamepad {
    pub w_buttons: u16,
    pub b_left_trigger: u8,
    pub b_right_trigger: u8,
    pub s_thumb_lx: i16,
    pub s_thumb_ly: i16,
    pub s_thumb_rx: i16,
    pub s_thumb_ry: i16,
}

#[repr(C)]
pub struct XInputState {
    pub dw_packet_number: u32,
    pub gamepad: XInputGamepad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IatHookTarget {
    GetAsyncKeyState,
    GetKeyState,
    GetKeyboardState,
    GetRawInputData,
    XInput14,
    XInput14Ex,
    XInput910,
    XInput13,
    XInput13Ex,
    HidPGetUsageValue,
    HidPGetUsages,
    HidDGetAttributes,
    ReadFile,
    GetOverlappedResult,
    GetOverlappedResultEx,
    CloseHandle,
}

impl IatHookTarget {
    pub fn spec(self) -> (&'static AtomicUsize, usize, &'static str) {
        match self {
            Self::GetAsyncKeyState => (
                &ORIG_GET_ASYNC_KEY_STATE,
                hook_get_async_key_state as *const () as usize,
                "user32.dll!GetAsyncKeyState",
            ),
            Self::GetKeyState => (
                &ORIG_GET_KEY_STATE,
                hook_get_key_state as *const () as usize,
                "user32.dll!GetKeyState",
            ),
            Self::GetKeyboardState => (
                &ORIG_GET_KEYBOARD_STATE,
                hook_get_keyboard_state as *const () as usize,
                "user32.dll!GetKeyboardState",
            ),
            Self::GetRawInputData => (
                &ORIG_GET_RAW_INPUT_DATA,
                hook_get_raw_input_data as *const () as usize,
                "user32.dll!GetRawInputData",
            ),
            Self::XInput14 => (
                &ORIG_XINPUT_1_4,
                hook_xinput_get_state_1_4 as *const () as usize,
                "xinput1_4.dll!XInputGetState",
            ),
            Self::XInput14Ex => (
                &ORIG_XINPUT_1_4_EX,
                hook_xinput_get_state_ex_1_4 as *const () as usize,
                "xinput1_4.dll!#100",
            ),
            Self::XInput910 => (
                &ORIG_XINPUT_9_1_0,
                hook_xinput_get_state_9_1_0 as *const () as usize,
                "xinput9_1_0.dll!XInputGetState",
            ),
            Self::XInput13 => (
                &ORIG_XINPUT_1_3,
                hook_xinput_get_state_1_3 as *const () as usize,
                "xinput1_3.dll!XInputGetState",
            ),
            Self::XInput13Ex => (
                &ORIG_XINPUT_1_3_EX,
                hook_xinput_get_state_ex_1_3 as *const () as usize,
                "xinput1_3.dll!#100",
            ),
            Self::HidPGetUsageValue => (
                &ORIG_HIDP_GET_USAGE_VALUE,
                hook_hidp_get_usage_value as *const () as usize,
                "hid.dll!HidP_GetUsageValue",
            ),
            Self::HidPGetUsages => (
                &ORIG_HIDP_GET_USAGES,
                hook_hidp_get_usages as *const () as usize,
                "hid.dll!HidP_GetUsages",
            ),
            Self::HidDGetAttributes => (
                &ORIG_HIDD_GET_ATTRIBUTES,
                hook_hidd_get_attributes as *const () as usize,
                "hid.dll!HidD_GetAttributes",
            ),
            Self::ReadFile => (
                &ORIG_READ_FILE,
                hook_read_file as *const () as usize,
                "kernel32.dll!ReadFile",
            ),
            Self::GetOverlappedResult => (
                &ORIG_GET_OVERLAPPED_RESULT,
                hook_get_overlapped_result as *const () as usize,
                "kernel32.dll!GetOverlappedResult",
            ),
            Self::GetOverlappedResultEx => (
                &ORIG_GET_OVERLAPPED_RESULT_EX,
                hook_get_overlapped_result_ex as *const () as usize,
                "kernel32.dll!GetOverlappedResultEx",
            ),
            Self::CloseHandle => (
                &ORIG_CLOSE_HANDLE,
                hook_close_handle as *const () as usize,
                "kernel32.dll!CloseHandle",
            ),
        }
    }
}

pub fn match_iat_by_name(dll_lower: &str, fn_name: &str) -> Option<IatHookTarget> {
    match dll_lower {
        "user32.dll" => match fn_name {
            "GetAsyncKeyState" => Some(IatHookTarget::GetAsyncKeyState),
            "GetKeyState" => Some(IatHookTarget::GetKeyState),
            "GetKeyboardState" => Some(IatHookTarget::GetKeyboardState),
            "GetRawInputData" => Some(IatHookTarget::GetRawInputData),
            _ => None,
        },
        "xinput1_4.dll" if fn_name == "XInputGetState" => Some(IatHookTarget::XInput14),
        "xinput9_1_0.dll" if fn_name == "XInputGetState" => Some(IatHookTarget::XInput910),
        "xinput1_3.dll" if fn_name == "XInputGetState" => Some(IatHookTarget::XInput13),
        "hid.dll" => match fn_name {
            "HidP_GetUsageValue" => Some(IatHookTarget::HidPGetUsageValue),
            "HidP_GetUsages" => Some(IatHookTarget::HidPGetUsages),
            "HidD_GetAttributes" => Some(IatHookTarget::HidDGetAttributes),
            _ => None,
        },
        "kernel32.dll" => match fn_name {
            "ReadFile" => Some(IatHookTarget::ReadFile),
            "GetOverlappedResult" => Some(IatHookTarget::GetOverlappedResult),
            "GetOverlappedResultEx" => Some(IatHookTarget::GetOverlappedResultEx),
            "CloseHandle" => Some(IatHookTarget::CloseHandle),
            _ => None,
        },
        _ => None,
    }
}

pub fn match_iat_by_ordinal(dll_lower: &str, ordinal: u16) -> Option<IatHookTarget> {
    match (dll_lower, ordinal) {
        ("xinput1_4.dll", 2) => Some(IatHookTarget::XInput14),
        ("xinput1_4.dll", 100) => Some(IatHookTarget::XInput14Ex),
        ("xinput1_3.dll", 2) => Some(IatHookTarget::XInput13),
        ("xinput1_3.dll", 100) => Some(IatHookTarget::XInput13Ex),
        ("xinput9_1_0.dll", 4) => Some(IatHookTarget::XInput910),
        _ => None,
    }
}

fn match_iat_by_resolved_addr(dll_lower: &str, iat_addr: usize) -> Option<IatHookTarget> {
    let resolve_export = |dll_cstr: &[u8], proc_name: *const u8| -> usize {
        unsafe {
            let h = GetModuleHandleA(dll_cstr.as_ptr());
            if h.is_null() {
                return 0;
            }
            GetProcAddress(h, proc_name).map_or(0, |f| f as usize)
        }
    };
    match dll_lower {
        "user32.dll" => {
            for (name, target) in [
                (
                    b"GetAsyncKeyState\0".as_slice(),
                    IatHookTarget::GetAsyncKeyState,
                ),
                (b"GetKeyState\0".as_slice(), IatHookTarget::GetKeyState),
                (
                    b"GetKeyboardState\0".as_slice(),
                    IatHookTarget::GetKeyboardState,
                ),
                (
                    b"GetRawInputData\0".as_slice(),
                    IatHookTarget::GetRawInputData,
                ),
            ] {
                if resolve_export(b"user32.dll\0", name.as_ptr()) == iat_addr {
                    return Some(target);
                }
            }
            None
        }
        "xinput1_4.dll" => {
            if resolve_export(b"xinput1_4.dll\0", b"XInputGetState\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::XInput14);
            }
            if resolve_export(b"xinput1_4.dll\0", 100usize as *const u8) == iat_addr {
                return Some(IatHookTarget::XInput14Ex);
            }
            None
        }
        "xinput9_1_0.dll" => {
            if resolve_export(b"xinput9_1_0.dll\0", b"XInputGetState\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::XInput910);
            }
            None
        }
        "xinput1_3.dll" => {
            if resolve_export(b"xinput1_3.dll\0", b"XInputGetState\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::XInput13);
            }
            if resolve_export(b"xinput1_3.dll\0", 100usize as *const u8) == iat_addr {
                return Some(IatHookTarget::XInput13Ex);
            }
            None
        }
        "hid.dll" => {
            if resolve_export(b"hid.dll\0", b"HidP_GetUsageValue\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::HidPGetUsageValue);
            }
            if resolve_export(b"hid.dll\0", b"HidP_GetUsages\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::HidPGetUsages);
            }
            if resolve_export(b"hid.dll\0", b"HidD_GetAttributes\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::HidDGetAttributes);
            }
            None
        }
        "kernel32.dll" => {
            for (name, target) in [
                (b"ReadFile\0".as_slice(), IatHookTarget::ReadFile),
                (
                    b"GetOverlappedResult\0".as_slice(),
                    IatHookTarget::GetOverlappedResult,
                ),
                (
                    b"GetOverlappedResultEx\0".as_slice(),
                    IatHookTarget::GetOverlappedResultEx,
                ),
                (b"CloseHandle\0".as_slice(), IatHookTarget::CloseHandle),
            ] {
                if resolve_export(b"kernel32.dll\0", name.as_ptr()) == iat_addr {
                    return Some(target);
                }
            }
            None
        }
        _ => None,
    }
}

pub unsafe extern "system" fn hook_get_async_key_state(vk: i32) -> i16 {
    if vk >= 0
        && let Ok(hub) = HookHub::attach_or_create()
        && hub.blocks_vk(vk as u32)
    {
        return 0;
    }
    let orig_ptr = ORIG_GET_ASYNC_KEY_STATE.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: GetAsyncKeyStateFn = unsafe { std::mem::transmute(orig_ptr) };
    unsafe { orig(vk) }
}

pub unsafe extern "system" fn hook_get_key_state(vk: i32) -> i16 {
    if vk >= 0
        && let Ok(hub) = HookHub::attach_or_create()
        && hub.blocks_vk(vk as u32)
    {
        return 0;
    }
    let orig_ptr = ORIG_GET_KEY_STATE.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: GetKeyStateFn = unsafe { std::mem::transmute(orig_ptr) };
    unsafe { orig(vk) }
}

pub unsafe extern "system" fn hook_get_keyboard_state(lp_key_state: *mut u8) -> i32 {
    let orig_ptr = ORIG_GET_KEYBOARD_STATE.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: GetKeyboardStateFn = unsafe { std::mem::transmute(orig_ptr) };
    let ok = unsafe { orig(lp_key_state) };
    if ok != 0
        && !lp_key_state.is_null()
        && let Ok(hub) = HookHub::attach_or_create()
    {
        for vk in 0u32..256u32 {
            if hub.blocks_vk(vk) {
                unsafe {
                    *lp_key_state.add(vk as usize) = 0;
                }
            }
        }
    }
    ok
}

pub unsafe extern "system" fn hook_get_raw_input_data(
    h_raw_input: *mut c_void,
    ui_command: u32,
    p_data: *mut c_void,
    pcb_size: *mut u32,
    cb_size_header: u32,
) -> u32 {
    let orig_ptr = ORIG_GET_RAW_INPUT_DATA.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return u32::MAX;
    }
    let orig: GetRawInputDataFn = unsafe { std::mem::transmute(orig_ptr) };
    let res = unsafe { orig(h_raw_input, ui_command, p_data, pcb_size, cb_size_header) };
    if p_data.is_null()
        || res == u32::MAX
        || ui_command != RID_INPUT
        || cb_size_header as usize != std::mem::size_of::<RawInputHeader>()
        || (res as usize) < std::mem::size_of::<RawInputKeyboardPacket>()
    {
        return res;
    }
    let Ok(hub) = HookHub::attach_or_create() else {
        return res;
    };
    let pkt = unsafe { &mut *(p_data as *mut RawInputKeyboardPacket) };
    if pkt.header.dw_type == RIM_TYPEKEYBOARD {
        let vkey = u32::from(pkt.keyboard.vkey);
        let suppress = hub.blocks_vk(vkey) || (vkey == 0xFF && hub.blocks_char());
        if suppress {
            pkt.keyboard.make_code = 0;
            pkt.keyboard.flags = 0;
            pkt.keyboard.reserved = 0;
            pkt.keyboard.vkey = 0;
            pkt.keyboard.message = 0;
            pkt.keyboard.extra_information = 0;
        }
    }
    res
}

#[inline]
unsafe fn xinput_get_state_filtered(
    orig_slot: &AtomicUsize,
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    let orig_ptr = orig_slot.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 1167; // ERROR_DEVICE_NOT_CONNECTED
    }
    let orig: XInputGetStateFn = unsafe { std::mem::transmute(orig_ptr) };
    let res = unsafe { orig(dw_user_index, p_state) };
    if res == 0
        && !p_state.is_null()
        && let Ok(hub) = HookHub::attach_or_create()
    {
        let gp = unsafe { &mut (*p_state).gamepad };
        let suppress_mask = hub.xinput_suppressed_mask(dw_user_index, gp.w_buttons);
        if suppress_mask != 0 {
            gp.w_buttons &= !suppress_mask;
        }
    }
    res
}

pub unsafe extern "system" fn hook_xinput_get_state_1_4(
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    unsafe { xinput_get_state_filtered(&ORIG_XINPUT_1_4, dw_user_index, p_state) }
}

pub unsafe extern "system" fn hook_xinput_get_state_ex_1_4(
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    unsafe { xinput_get_state_filtered(&ORIG_XINPUT_1_4_EX, dw_user_index, p_state) }
}

pub unsafe extern "system" fn hook_xinput_get_state_9_1_0(
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    unsafe { xinput_get_state_filtered(&ORIG_XINPUT_9_1_0, dw_user_index, p_state) }
}

pub unsafe extern "system" fn hook_xinput_get_state_1_3(
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    unsafe { xinput_get_state_filtered(&ORIG_XINPUT_1_3, dw_user_index, p_state) }
}

pub unsafe extern "system" fn hook_xinput_get_state_ex_1_3(
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    unsafe { xinput_get_state_filtered(&ORIG_XINPUT_1_3_EX, dw_user_index, p_state) }
}

pub unsafe extern "system" fn hook_hidp_get_usage_value(
    report_type: u32,
    usage_page: u16,
    link_collection: u16,
    usage: u16,
    usage_value: *mut u32,
    preparsed_data: *mut c_void,
    report: *mut u8,
    report_length: u32,
) -> i32 {
    let orig_ptr = ORIG_HIDP_GET_USAGE_VALUE.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return -1;
    }
    let orig: HidPGetUsageValueFn = unsafe { std::mem::transmute(orig_ptr) };
    let status = unsafe {
        orig(
            report_type,
            usage_page,
            link_collection,
            usage,
            usage_value,
            preparsed_data,
            report,
            report_length,
        )
    };
    if status == HIDP_STATUS_SUCCESS
        && report_type == HIDP_INPUT_REPORT
        && usage_page == HID_USAGE_PAGE_GENERIC_DESKTOP
        && usage == HID_USAGE_GENERIC_HATSWITCH
        && !usage_value.is_null()
        && let Ok(hub) = HookHub::attach_or_create()
        && (hub.hid_suppress_flags() & HID_FLAG_DPAD_HAT) != 0
    {
        unsafe {
            *usage_value = HID_HATSWITCH_NEUTRAL;
        }
    }
    status
}

pub unsafe extern "system" fn hook_hidp_get_usages(
    report_type: u32,
    usage_page: u16,
    link_collection: u16,
    usage_list: *mut u16,
    usage_length: *mut u32,
    preparsed_data: *mut c_void,
    report: *mut u8,
    report_length: u32,
) -> i32 {
    let orig_ptr = ORIG_HIDP_GET_USAGES.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return -1;
    }
    let orig: HidPGetUsagesFn = unsafe { std::mem::transmute(orig_ptr) };
    let status = unsafe {
        orig(
            report_type,
            usage_page,
            link_collection,
            usage_list,
            usage_length,
            preparsed_data,
            report,
            report_length,
        )
    };
    if status == HIDP_STATUS_SUCCESS
        && report_type == HIDP_INPUT_REPORT
        && usage_page == HID_USAGE_PAGE_BUTTON
        && !usage_length.is_null()
        && let Ok(hub) = HookHub::attach_or_create()
    {
        let flags = hub.hid_suppress_flags();
        if (flags & HID_FLAG_PAD_CAPTURE) != 0 {
            unsafe {
                *usage_length = 0;
            }
        } else if (flags & (HID_FLAG_SHOULDERS | HID_FLAG_CROUCH | HID_FLAG_MENU_ACTIONS)) != 0
            && !usage_list.is_null()
        {
            let shoulders = (flags & HID_FLAG_SHOULDERS) != 0;
            let crouch = (flags & HID_FLAG_CROUCH) != 0;
            let menu = (flags & HID_FLAG_MENU_ACTIONS) != 0;
            unsafe {
                let len = *usage_length as usize;
                let mut write = 0usize;
                for read in 0..len {
                    let u = *usage_list.add(read);
                    if !((shoulders && (u == 5 || u == 6))
                        || (crouch && u == 3)
                        || (menu && (u == 1 || u == 4)))
                    {
                        *usage_list.add(write) = u;
                        write += 1;
                    }
                }
                *usage_length = write as u32;
            }
        }
    }
    status
}

pub unsafe extern "system" fn hook_hidd_get_attributes(
    hid_device_object: *mut c_void,
    attributes: *mut HiddAttributes,
) -> u8 {
    let orig_ptr = ORIG_HIDD_GET_ATTRIBUTES.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: HidDGetAttributesFn = unsafe { std::mem::transmute(orig_ptr) };
    let ok = unsafe { orig(hid_device_object, attributes) };
    if ok != 0 && !hid_device_object.is_null() && !attributes.is_null() {
        let a = unsafe { &*attributes };
        if let Some(kind) = classify_sony_pad(a.vendor_id, a.product_id) {
            ps_track_handle(hid_device_object as usize, kind);
        }
    }
    ok
}

pub unsafe extern "system" fn hook_read_file(
    h_file: *mut c_void,
    lp_buffer: *mut u8,
    n_number_of_bytes_to_read: u32,
    lp_number_of_bytes_read: *mut u32,
    lp_overlapped: *mut c_void,
) -> i32 {
    let orig_ptr = ORIG_READ_FILE.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: ReadFileFn = unsafe { std::mem::transmute(orig_ptr) };

    let mut tracked_kind = ps_lookup_handle(h_file as usize);
    if tracked_kind.is_none()
        && !h_file.is_null()
        && !lp_buffer.is_null()
        && !lp_overlapped.is_null()
        && (10..=128).contains(&n_number_of_bytes_to_read)
    {
        tracked_kind = lazy_probe_ps_handle(h_file);
    }

    if let Some(kind) = tracked_kind
        && !lp_buffer.is_null()
        && !lp_overlapped.is_null()
        && (10..=128).contains(&n_number_of_bytes_to_read)
    {
        let is_bt = n_number_of_bytes_to_read > 64;
        ps_record_pending_read(
            h_file as usize,
            lp_overlapped as usize,
            lp_buffer as usize,
            n_number_of_bytes_to_read,
            kind,
            is_bt,
        );
    }

    let ok = unsafe {
        orig(
            h_file,
            lp_buffer,
            n_number_of_bytes_to_read,
            lp_number_of_bytes_read,
            lp_overlapped,
        )
    };

    // Handle synchronous (non-overlapped) Sony HID reads directly; overlapped reads are handled
    // when `GetOverlappedResult` / `GetOverlappedResultEx` returns `TRUE`.
    if ok != 0
        && lp_overlapped.is_null()
        && !lp_buffer.is_null()
        && !lp_number_of_bytes_read.is_null()
        && let Some(kind) = tracked_kind
    {
        let n = unsafe { *lp_number_of_bytes_read as usize }.min(n_number_of_bytes_to_read as usize);
        let slice = unsafe { std::slice::from_raw_parts_mut(lp_buffer, n) };
        let hub = HookHub::attach_or_create().ok();
        let _ = filter_and_sniff_ps_report(hub, kind, n_number_of_bytes_to_read > 64, slice);
    }

    ok
}

#[inline]
unsafe fn finish_ps_overlapped_read(
    h_file: *mut c_void,
    lp_overlapped: *mut c_void,
    lp_transferred: *mut u32,
) {
    if h_file.is_null() || lp_overlapped.is_null() || lp_transferred.is_null() {
        return;
    }
    if let Some((buf_ptr, buf_len, kind, is_bt)) =
        ps_take_pending_read(h_file as usize, lp_overlapped as usize)
        && buf_ptr != 0
    {
        let n = unsafe { *lp_transferred as usize }.min(buf_len);
        if n > 0 {
            let slice = unsafe { std::slice::from_raw_parts_mut(buf_ptr as *mut u8, n) };
            let hub = HookHub::attach_or_create().ok();
            let _ = filter_and_sniff_ps_report(hub, kind, is_bt, slice);
        }
    }
}

pub unsafe extern "system" fn hook_get_overlapped_result(
    h_file: *mut c_void,
    lp_overlapped: *mut c_void,
    lp_number_of_bytes_transferred: *mut u32,
    b_wait: i32,
) -> i32 {
    let orig_ptr = ORIG_GET_OVERLAPPED_RESULT.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: GetOverlappedResultFn = unsafe { std::mem::transmute(orig_ptr) };
    let ok = unsafe { orig(h_file, lp_overlapped, lp_number_of_bytes_transferred, b_wait) };
    if ok != 0 {
        unsafe { finish_ps_overlapped_read(h_file, lp_overlapped, lp_number_of_bytes_transferred) };
    }
    ok
}

pub unsafe extern "system" fn hook_get_overlapped_result_ex(
    h_file: *mut c_void,
    lp_overlapped: *mut c_void,
    lp_number_of_bytes_transferred: *mut u32,
    dw_milliseconds: u32,
    b_alertable: i32,
) -> i32 {
    let orig_ptr = ORIG_GET_OVERLAPPED_RESULT_EX.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: GetOverlappedResultExFn = unsafe { std::mem::transmute(orig_ptr) };
    let ok = unsafe {
        orig(
            h_file,
            lp_overlapped,
            lp_number_of_bytes_transferred,
            dw_milliseconds,
            b_alertable,
        )
    };
    if ok != 0 {
        unsafe { finish_ps_overlapped_read(h_file, lp_overlapped, lp_number_of_bytes_transferred) };
    }
    ok
}

pub unsafe extern "system" fn hook_close_handle(h_object: *mut c_void) -> i32 {
    if !h_object.is_null() {
        ps_untrack_handle(h_object as usize);
    }
    let orig_ptr = ORIG_CLOSE_HANDLE.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: CloseHandleFn = unsafe { std::mem::transmute(orig_ptr) };
    unsafe { orig(h_object) }
}

/// Installs the shared host PE32+ IAT input hooks once across all participating DLLs.
pub(crate) fn install_host_input_iat_hooks(mapping: &SharedMapping) -> IatInstallOutcome {
    let _hub_guard = mapping.lock();
    let ih = &mapping.shared().input;
    if ih
        .iat_installed
        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return IatInstallOutcome::AlreadyInstalledByPeer;
    }

    let base = unsafe { GetModuleHandleW(std::ptr::null()) as usize };
    if base < 0x10000 {
        ih.iat_installed.store(0, Ordering::Release);
        return IatInstallOutcome::SkippedNullBase;
    }

    let _ = pin_current_module(hook_get_async_key_state as *const () as *const c_void);

    let mut hooked = Vec::new();
    walk_pe_iat(
        base,
        |dll_lower| {
            matches!(
                dll_lower,
                "user32.dll"
                    | "xinput1_4.dll"
                    | "xinput9_1_0.dll"
                    | "xinput1_3.dll"
                    | "hid.dll"
                    | "kernel32.dll"
            )
        },
        |dll_lower, kind, slot_ptr| {
            let target = match kind {
                IatEntryKind::ByName(name) => match_iat_by_name(dll_lower, name),
                IatEntryKind::ByOrdinal(ord) => match_iat_by_ordinal(dll_lower, ord),
                IatEntryKind::ByResolvedAddr(addr) => match_iat_by_resolved_addr(dll_lower, addr),
            };
            if let Some(t) = target {
                let (orig_slot, hook_fn, label) = t.spec();
                if patch_iat_slot(slot_ptr, hook_fn, orig_slot) {
                    hooked.push(label);
                }
            }
        },
    );

    IatInstallOutcome::Installed(hooked)
}

#[cfg(test)]
mod ps_hid_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static TEST_ID: AtomicUsize = AtomicUsize::new(1);

    fn isolated_hub(tag: &str) -> HookHub {
        let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let map = format!("Local\\G2A_HookHub_PsHid_{tag}_{pid}_{id}");
        let mtx = format!("Local\\G2A_HookHub_PsHidMtx_{tag}_{pid}_{id}");
        HookHub::attach_or_create_named(&map, &mtx).expect("isolated hub")
    }

    #[test]
    fn classifies_all_sony_pids_and_report_offsets() {
        assert_eq!(classify_sony_pad(0x054C, 0x0CE6), Some(SonyPadKind::DualSense));
        assert_eq!(classify_sony_pad(0x054C, 0x0DF2), Some(SonyPadKind::DualSense));
        assert_eq!(classify_sony_pad(0x054C, 0x05C4), Some(SonyPadKind::DualShock4));
        assert_eq!(classify_sony_pad(0x054C, 0x09CC), Some(SonyPadKind::DualShock4));
        assert_eq!(classify_sony_pad(0x054C, 0x0BA0), Some(SonyPadKind::DualShock4));
        assert_eq!(classify_sony_pad(0x045E, 0x0B12), None); // Xbox

        let mut ds_usb = [0u8; 64];
        ds_usb[0] = 0x01;
        assert_eq!(ps_report_button_offset(SonyPadKind::DualSense, false, &ds_usb), Some(8));

        let mut ds_bt_simple = [0u8; 10];
        ds_bt_simple[0] = 0x01;
        assert_eq!(ps_report_button_offset(SonyPadKind::DualSense, true, &ds_bt_simple), Some(5));

        let mut ds_bt_full = [0u8; 78];
        ds_bt_full[0] = 0x31;
        assert_eq!(ps_report_button_offset(SonyPadKind::DualSense, true, &ds_bt_full), Some(9));

        let mut ds4_usb = [0u8; 64];
        ds4_usb[0] = 0x01;
        assert_eq!(ps_report_button_offset(SonyPadKind::DualShock4, false, &ds4_usb), Some(5));

        let mut ds4_bt_full = [0u8; 78];
        ds4_bt_full[0] = 0x11;
        assert_eq!(ps_report_button_offset(SonyPadKind::DualShock4, true, &ds4_bt_full), Some(7));
    }

    #[test]
    fn decodes_and_suppresses_chord_and_menu_capture_without_touching_larpcity() {
        ps_hid_reset_for_tests();
        let hub = isolated_hub("suppress");
        let st = InputSuppressState::new(0x7A);
        st.block_pad_toggle_chord.store(0x0208, Ordering::Release); // RB + D-Pad Right
        let _tok = unsafe { hub.register_input_filter_raw(&st, InputFilterCallbacks::default()) }
            .expect("register input filter");

        // 1. Menu closed, user presses R1 + D-Pad Right on DualSense USB (report 0x01, 64 bytes).
        let mut rpt = [0u8; 64];
        rpt[0] = 0x01;
        rpt[1] = 0x80; // LX stick centered
        rpt[8] = 0x02; // Hat = 2 (D-Pad Right)
        rpt[9] = 0x02; // R1
        let raw = filter_and_sniff_ps_report(Some(&hub), SonyPadKind::DualSense, false, &mut rpt)
            .expect("decoded");
        // Sniffer sees raw R1 (0x0800) | D-Pad Right (0x0200).
        assert_eq!(raw, 0x0800 | 0x0200);
        assert_eq!(ps_hid_read_buttons(5000), Some(0x0800 | 0x0200));
        // Game sees D-Pad stripped to neutral (8) while R1 stays intact and sticks untouched!
        assert_eq!(rpt[8] & 0x0F, 8);
        assert_eq!(rpt[9], 0x02);
        assert_eq!(rpt[1], 0x80);

        // 2. Menu open: user presses Cross (A) + D-Pad Down + R1 + Touchpad on DualSense BT (0x31).
        st.block_dpad.store(true, Ordering::Release);
        st.block_pad_capture.store(true, Ordering::Release);
        let mut bt = [0u8; 78];
        bt[0] = 0x31;
        bt[9] = 0x20 | 0x04; // Cross + D-Pad Down
        bt[10] = 0x02 | 0x20; // R1 + Options
        bt[11] = 0x02; // Touchpad click
        let raw_bt = filter_and_sniff_ps_report(Some(&hub), SonyPadKind::DualSense, true, &mut bt)
            .expect("decoded bt");
        assert_eq!(raw_bt, 0x0004 | 0x0080 | 0x0800 | 0x0001);
        assert_eq!(ps_hid_read_buttons(5000), Some(raw_bt));
        // Game sees neutral hat, no face buttons, no shoulders/options, no touchpad click!
        assert_eq!(bt[9], 0x08);
        assert_eq!(bt[10], 0x00);
        assert_eq!(bt[11] & 0x02, 0);

        // 3. On LarpCity (larp_hold_attached == true), report MUST NOT be mutated!
        hub.shared().input.larp_found.store(1, Ordering::Release);
        let mut larp_rpt = [0u8; 64];
        larp_rpt[0] = 0x01;
        larp_rpt[8] = 0x20 | 0x00; // Cross + D-Pad Up
        larp_rpt[9] = 0x02; // R1
        let _ = filter_and_sniff_ps_report(Some(&hub), SonyPadKind::DualSense, false, &mut larp_rpt);
        assert_eq!(larp_rpt[8], 0x20);
        assert_eq!(larp_rpt[9], 0x02);
        hub.shared().input.larp_found.store(0, Ordering::Release);
        ps_hid_reset_for_tests();
    }

    #[test]
    fn overlapped_iat_hook_flow_handles_timeout_then_completion_and_close() {
        ps_hid_reset_for_tests();

        unsafe extern "system" fn mock_get_attrs(_h: *mut c_void, attrs: *mut HiddAttributes) -> u8 {
            unsafe {
                (*attrs).vendor_id = SONY_VENDOR_ID;
                (*attrs).product_id = 0x0CE6; // DualSense
            }
            1
        }
        unsafe extern "system" fn mock_read_file(
            _h: *mut c_void,
            _buf: *mut u8,
            _len: u32,
            _read: *mut u32,
            _ov: *mut c_void,
        ) -> i32 {
            0 // Simulate ERROR_IO_PENDING
        }
        static MOCK_READY: AtomicBool = AtomicBool::new(false);
        unsafe extern "system" fn mock_get_ov_ex(
            _h: *mut c_void,
            _ov: *mut c_void,
            transferred: *mut u32,
            _ms: u32,
            _alertable: i32,
        ) -> i32 {
            if !MOCK_READY.load(Ordering::Acquire) {
                return 0; // Simulate WAIT_TIMEOUT
            }
            unsafe {
                *transferred = 64;
            }
            1
        }
        unsafe extern "system" fn mock_close(_h: *mut c_void) -> i32 {
            1
        }

        ORIG_HIDD_GET_ATTRIBUTES.store(mock_get_attrs as *const () as usize, Ordering::Release);
        ORIG_READ_FILE.store(mock_read_file as *const () as usize, Ordering::Release);
        ORIG_GET_OVERLAPPED_RESULT_EX
            .store(mock_get_ov_ex as *const () as usize, Ordering::Release);
        ORIG_CLOSE_HANDLE.store(mock_close as *const () as usize, Ordering::Release);

        let fake_handle = 0x1234usize as *mut c_void;
        let mut fake_ov = [0u8; 32];
        let mut attrs = HiddAttributes {
            size: std::mem::size_of::<HiddAttributes>() as u32,
            ..Default::default()
        };
        assert_eq!(unsafe { hook_hidd_get_attributes(fake_handle, &mut attrs) }, 1);
        assert_eq!(ps_lookup_handle(fake_handle as usize), Some(SonyPadKind::DualSense));

        let mut buf = [0u8; 64];
        buf[0] = 0x01;
        buf[8] = 0x20 | 0x02; // Cross + D-Pad Right
        buf[9] = 0x02; // R1
        let mut transferred = 0u32;

        // 1. ReadFile returns 0 (IO pending).
        MOCK_READY.store(false, Ordering::Release);
        assert_eq!(
            unsafe {
                hook_read_file(
                    fake_handle,
                    buf.as_mut_ptr(),
                    64,
                    std::ptr::null_mut(),
                    fake_ov.as_mut_ptr().cast(),
                )
            },
            0
        );
        // 2. First GetOverlappedResultEx times out (0) -> pending slot MUST remain intact!
        assert_eq!(
            unsafe {
                hook_get_overlapped_result_ex(
                    fake_handle,
                    fake_ov.as_mut_ptr().cast(),
                    &mut transferred,
                    500,
                    0,
                )
            },
            0
        );
        assert!(ps_hid_read_buttons(5000).is_none());

        // 3. Second GetOverlappedResultEx completes (1) -> sniffs buttons!
        MOCK_READY.store(true, Ordering::Release);
        assert_eq!(
            unsafe {
                hook_get_overlapped_result_ex(
                    fake_handle,
                    fake_ov.as_mut_ptr().cast(),
                    &mut transferred,
                    500,
                    0,
                )
            },
            1
        );
        assert_eq!(ps_hid_read_buttons(5000), Some(0x0004 | 0x0200 | 0x0800));
        assert_eq!(ps_hid_last_kind_label(), "DualSense");

        // 4. CloseHandle untracks handle cleanly.
        assert_eq!(unsafe { hook_close_handle(fake_handle) }, 1);
        assert_eq!(ps_lookup_handle(fake_handle as usize), None);

        ORIG_HIDD_GET_ATTRIBUTES.store(0, Ordering::Release);
        ORIG_READ_FILE.store(0, Ordering::Release);
        ORIG_GET_OVERLAPPED_RESULT_EX.store(0, Ordering::Release);
        ORIG_CLOSE_HANDLE.store(0, Ordering::Release);
        ps_hid_reset_for_tests();
    }

    #[test]
    fn iat_matcher_includes_vodka_ps_hid_targets() {
        assert_eq!(
            match_iat_by_name("hid.dll", "HidD_GetAttributes"),
            Some(IatHookTarget::HidDGetAttributes)
        );
        assert_eq!(
            match_iat_by_name("kernel32.dll", "ReadFile"),
            Some(IatHookTarget::ReadFile)
        );
        assert_eq!(
            match_iat_by_name("kernel32.dll", "GetOverlappedResult"),
            Some(IatHookTarget::GetOverlappedResult)
        );
        assert_eq!(
            match_iat_by_name("kernel32.dll", "GetOverlappedResultEx"),
            Some(IatHookTarget::GetOverlappedResultEx)
        );
        assert_eq!(
            match_iat_by_name("kernel32.dll", "CloseHandle"),
            Some(IatHookTarget::CloseHandle)
        );
    }
}
