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
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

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
                "user32.dll" | "xinput1_4.dll" | "xinput9_1_0.dll" | "xinput1_3.dll" | "hid.dll"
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
