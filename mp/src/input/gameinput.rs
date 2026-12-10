// SPDX-License-Identifier: GPL-3.0-or-later
//! Dynamic Windows `GameInput.dll` (`GameInputCreate`) fallback reader for Xbox and
//! GameInput-compatible gamepads when neither the LarpCity shared page nor XInput sees a pad.
//!
//! Uses runtime `LoadLibraryA` / `GetProcAddress` (zero static dependency on `GameInput.dll`)
//! and verifies the inbox v0 `IGameInput` IID (`11BE2A7E-4254-445A-9C09-FFC40F006918`) via
//! `QueryInterface` before invoking any vtable slots.

use core::ffi::c_void;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress, LoadLibraryA};

/// `GameInputKindGamepad` from Windows SDK `GameInput.h`.
const GAMEINPUT_KIND_GAMEPAD: u32 = 0x0004_0000;

/// Inbox `IGameInput` v0 IID: `{11BE2A7E-4254-445A-9C09-FFC40F006918}`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const IID_IGAMEINPUT_V0: Guid = Guid {
    data1: 0x11BE_2A7E,
    data2: 0x4254,
    data3: 0x445A,
    data4: [0x9C, 0x09, 0xFF, 0xC4, 0x0F, 0x00, 0x69, 0x18],
};

/// Exact `GameInputGamepadState` layout from Windows SDK `GameInput.h`.
///
/// `buttons` uses the exact `GameInputGamepadButtons` bitmask (`0x0004` A, `0x0008` B,
/// `0x0040..=0x0200` D-Pad, `0x0400` LB, `0x0800` RB), identical to `LARP_BTN_*`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GameInputGamepadState {
    pub buttons: u32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_thumbstick_x: f32,
    pub left_thumbstick_y: f32,
    pub right_thumbstick_x: f32,
    pub right_thumbstick_y: f32,
}

type GameInputCreateFn = unsafe extern "system" fn(*mut *mut c_void) -> i32;
type QueryInterfaceFn =
    unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
type GetCurrentReadingFn =
    unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut *mut c_void) -> i32;
type GetGamepadStateFn =
    unsafe extern "system" fn(*mut c_void, *mut GameInputGamepadState) -> u8;

/// Vtable slot indices verified against Windows SDK 10.0.26100.0 `um\GameInput.h`.
const VTBL_QUERY_INTERFACE: usize = 0;
const VTBL_RELEASE: usize = 2;
const VTBL_IGAMEINPUT_GET_CURRENT_READING: usize = 4;
const VTBL_IGAMEINPUTREADING_GET_GAMEPAD_STATE: usize = 22;

#[inline]
unsafe fn vtbl_slot<T: Copy>(obj: *mut c_void, index: usize) -> T {
    let vtbl = unsafe { *(obj as *const *const usize) };
    let fn_ptr = unsafe { *vtbl.add(index) };
    unsafe { core::mem::transmute_copy(&fn_ptr) }
}

#[inline]
unsafe fn com_release(obj: *mut c_void) {
    if !obj.is_null() {
        let release: ReleaseFn = unsafe { vtbl_slot(obj, VTBL_RELEASE) };
        unsafe { release(obj) };
    }
}

/// Lazy, drop-safe wrapper around `GameInput.dll`'s `IGameInput` v0 interface.
pub struct GameInputReader {
    game_input: *mut c_void,
    init_attempted: bool,
    available: bool,
    connected: bool,
    last_probe: Instant,
}

impl GameInputReader {
    pub fn new() -> Self {
        Self {
            game_input: core::ptr::null_mut(),
            init_attempted: false,
            available: false,
            connected: false,
            last_probe: Instant::now() - Duration::from_secs(2),
        }
    }

    /// Returns `true` if `GameInput.dll` initialized successfully.
    pub fn is_available(&self) -> bool {
        self.available
    }

    fn ensure_init(&mut self) -> bool {
        if self.init_attempted {
            return self.available;
        }
        self.init_attempted = true;

        let create_fn: GameInputCreateFn = unsafe {
            let mut h = GetModuleHandleA(b"GameInput.dll\0".as_ptr());
            if h.is_null() {
                h = LoadLibraryA(b"GameInput.dll\0".as_ptr());
            }
            if h.is_null() {
                return false;
            }
            let Some(p) = GetProcAddress(h, b"GameInputCreate\0".as_ptr()) else {
                return false;
            };
            core::mem::transmute(p)
        };

        let mut raw: *mut c_void = core::ptr::null_mut();
        let hr = unsafe { create_fn(&mut raw) };
        if hr < 0 || raw.is_null() {
            return false;
        }

        // Verify v0 ABI explicitly via QueryInterface so a future incompatible default interface
        // can never cause a vtable mismatch.
        let mut verified: *mut c_void = core::ptr::null_mut();
        let qi: QueryInterfaceFn = unsafe { vtbl_slot(raw, VTBL_QUERY_INTERFACE) };
        let qi_hr = unsafe { qi(raw, &IID_IGAMEINPUT_V0, &mut verified) };
        unsafe { com_release(raw) };
        if qi_hr < 0 || verified.is_null() {
            return false;
        }

        self.game_input = verified;
        self.available = true;
        true
    }

    /// Polls the current gamepad reading from `GameInput.dll`.
    ///
    /// Returns `Some(buttons)` (in `LARP_BTN_*` / `GameInputGamepadButtons` layout) when a
    /// gamepad reading is present, or `None` when unavailable / disconnected.
    /// Uses a 1 Hz backoff while disconnected and polls at full cadence once connected.
    pub fn poll(&mut self) -> Option<u32> {
        let now = Instant::now();
        if !self.connected && now.duration_since(self.last_probe) < Duration::from_secs(1) {
            return None;
        }
        if !self.connected {
            self.last_probe = now;
        }

        if !self.ensure_init() || self.game_input.is_null() {
            return None;
        }

        let get_reading: GetCurrentReadingFn =
            unsafe { vtbl_slot(self.game_input, VTBL_IGAMEINPUT_GET_CURRENT_READING) };
        let mut reading: *mut c_void = core::ptr::null_mut();
        let hr = unsafe {
            get_reading(
                self.game_input,
                GAMEINPUT_KIND_GAMEPAD,
                core::ptr::null_mut(),
                &mut reading,
            )
        };
        if hr < 0 || reading.is_null() {
            self.connected = false;
            return None;
        }

        let get_state: GetGamepadStateFn =
            unsafe { vtbl_slot(reading, VTBL_IGAMEINPUTREADING_GET_GAMEPAD_STATE) };
        let mut state = GameInputGamepadState::default();
        let ok = unsafe { get_state(reading, &mut state) } != 0;
        unsafe { com_release(reading) };

        if ok {
            self.connected = true;
            Some(state.buttons)
        } else {
            self.connected = false;
            None
        }
    }
}

impl Drop for GameInputReader {
    fn drop(&mut self) {
        if !self.game_input.is_null() {
            unsafe { com_release(self.game_input) };
            self.game_input = core::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamepad_state_layout_matches_sdk() {
        assert_eq!(core::mem::size_of::<GameInputGamepadState>(), 28);
        assert_eq!(core::mem::offset_of!(GameInputGamepadState, buttons), 0);
        assert_eq!(core::mem::offset_of!(GameInputGamepadState, left_trigger), 4);
    }

    #[test]
    fn live_gameinput_probe_and_drop_are_safe() {
        let mut reader = GameInputReader::new();
        // Should never crash whether GameInput.dll / a gamepad is present or not.
        let _ = reader.poll();
        let _ = reader.poll();
        drop(reader);
    }
}
