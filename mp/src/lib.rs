// SPDX-License-Identifier: GPL-3.0-or-later
//! `GotTwoApplesMP.dll` — Standalone GotTwoApples MP (multiplayer mod) DLL loaded from
//! `<LarpRoot>\mods\GotTwoApplesMP.dll` via LarpCity's `mods\` loader.
//!
//! Gate 1 skeleton:
//! - Loader-lock-safe `DllMain`: stores `HMODULE`, calls `DisableThreadLibraryCalls`, and spawns
//!   ONE init thread.
//! - Resolves `<dll dir>\GotTwoApplesMP\` (`mp.ini`, `GotTwoApplesMP.log`, `profile.log`), loads
//!   `rvas.json` via `gottwoapples-game`, attaches to `gottwoapples-hookhub`, starts standalone
//!   Present host when `bin\dxgi.dll` is absent, renders plain HUD + F11 / `RB + D-pad Right`
//!   MP menu shell via `gottwoapples-mp-ui`, reads local player position at 1 Hz under
//!   `FrameBudget`, and writes 5 s `profile.log` p50/p95/p99/max summaries when enabled.

#![allow(non_snake_case)]
#![cfg(all(windows, target_arch = "x86_64"))]

pub mod chat;
pub mod config;
pub mod driver;
pub mod game_bridge;
pub mod host;
pub mod input;
pub mod logger;
pub mod master;
pub mod menu;
pub mod net;
pub mod paths;
pub mod pose;
pub mod profiler;
pub mod research_probe;
pub mod runtime;
pub mod session;
pub mod sync;

#[cfg(test)]
mod e2e_tests;

use core::ffi::c_void;
use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows_sys::Win32::System::Threading::CreateThread;

const DLL_PROCESS_DETACH: u32 = 0;
const DLL_PROCESS_ATTACH: u32 = 1;

/// Standard Windows PE DLL entry point (the only entry point invoked by LarpCity's `mods\` loader).
///
/// Strictly loader-lock safe: stores `HMODULE`, calls `DisableThreadLibraryCalls`, and spawns ONE
/// Win32 init thread. Performs zero heap/I/O/HookHub/LoadLibrary work under loader lock.
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(hinst: *mut c_void, reason: u32, reserved: *mut c_void) -> i32 {
    match reason {
        DLL_PROCESS_ATTACH => {
            runtime::DLL_HMODULE.store(hinst as usize, Ordering::Release);
            unsafe {
                let _ = DisableThreadLibraryCalls(hinst);
                let thread = CreateThread(
                    core::ptr::null(),
                    0,
                    Some(runtime::init_thread_entry),
                    core::ptr::null(),
                    0,
                    core::ptr::null_mut(),
                );
                if !thread.is_null() {
                    let _ = CloseHandle(thread);
                }
            }
        }
        DLL_PROCESS_DETACH => {
            if !reserved.is_null() {
                // Process terminating: mark fast exit so HookHub drops skip in_flight spins.
                gottwoapples_hookhub::unregister_fast_on_process_exit();
            } else {
                // Dynamic FreeLibrary unload: cleanly unregister everything (loader-lock safe).
                runtime::shutdown_from_dll_detach();
            }
        }
        _ => {}
    }
    1
}
