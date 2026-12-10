// SPDX-License-Identifier: GPL-3.0-or-later
//! Keeps controller buttons that drive GotTwoApples away from the game when it runs under larp.
//!
//! larp reads pads itself (a DualSense straight over HID, Xbox pads over XInput inside its own
//! input thread), so the `XInputGetState` filter in `dxgi.dll` never sees what the game gets.
//! With `LARP_TRAINER=1`, larp maps a small shared page at a fixed address instead: it
//! publishes the host pads' buttons there and, while a menu marks itself open and keeps a
//! heartbeat going, holds the D-pad, A, B, LB and RB back from the game. A heartbeat that
//! stops for a second ends the hold, so a crashed menu can never leave the pad stuck.
//!
//! Layout and semantics: larp `crates/larp-hle/src/modules/gameinput.rs`, `mod menu_share`.
//! GotTwoApples only ever uses the page larp mapped; it never maps one itself, as larp would then
//! find its address taken and run without the hold.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Where larp maps the page ("ZROX", 64 KiB aligned).
const ADDRESS: usize = 0x5A52_4F58_0000;
const MAGIC: u32 = 0x5A52_4F58;

/// The buttons larp holds back while the page says open (GameInput bit layout, the same one
/// GotTwoApples's pad bitmask uses): D-pad, A, B, LB, RB.
pub const LARP_HELD_BUTTONS: u32 = 0x0040 | 0x0080 | 0x0100 | 0x0200 | 0x0004 | 0x0008 | 0x0400 | 0x0800;

/// After the menu closes, keep holding at most this long while menu buttons are still down.
const RELEASE_LATCH_MAX_MS: u64 = 1500;
/// How often to look for the page until larp has mapped it.
const PROBE_INTERVAL_MS: u64 = 1000;

#[repr(C)]
struct Page {
    magic: AtomicU32,
    version: AtomicU32,
    buttons: AtomicU32,
    menu_open: AtomicU32,
    heartbeat: AtomicU32,
}

static FOUND: AtomicBool = AtomicBool::new(false);
static LAST_PROBE_MS: AtomicU64 = AtomicU64::new(0);
/// We have `menu_open = 1` written on the page.
static HOLDING: AtomicBool = AtomicBool::new(false);
/// Deadline of the post-close release latch (`0` = none running).
static RELEASE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

/// Whether larp's page was found (for diagnostics).
pub fn attached() -> bool {
    if FOUND.load(Ordering::Acquire) {
        return true;
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if let Ok(hub) = gottwoapples_hookhub::HookHub::attach_or_create()
        && hub.larp_hold_attached()
    {
        FOUND.store(true, Ordering::Release);
        return true;
    }
    false
}

fn page(now_ms: u64) -> Option<&'static Page> {
    if !FOUND.load(Ordering::Acquire) {
        let last = LAST_PROBE_MS.load(Ordering::Relaxed);
        if last != 0 && now_ms.saturating_sub(last) < PROBE_INTERVAL_MS {
            return None;
        }
        LAST_PROBE_MS.store(now_ms.max(1), Ordering::Relaxed);
        if !probe() {
            return None;
        }
        FOUND.store(true, Ordering::Release);
        log("larp trainer page found (LARP_TRAINER=1): D-Pad/A/B/LB/RB held from the game while GotTwoApples is open");
    }
    // SAFETY: `probe` saw a committed read/write page carrying larp's magic at `ADDRESS`; larp
    // keeps it mapped for the life of the process and only atomics live there.
    Some(unsafe { &*(ADDRESS as *const Page) })
}

/// Appends to `GotTwoApples/GotTwoApples.log` (opened fresh by `dxgi.dll` at startup).
pub(crate) fn log(line: &str) {
    if !crate::proxy_log_enabled() {
        return;
    }
    let path = crate::config::resolve_stuff_dir().join(crate::LOG_FILE);
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(f, "[GotTwoApples] {line}");
    }
}

#[cfg(windows)]
fn probe() -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: all-zero is a valid `MEMORY_BASIC_INFORMATION`.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `VirtualQuery` only inspects the address space; it never dereferences `ADDRESS`.
    let n = unsafe {
        VirtualQuery(
            ADDRESS as *const core::ffi::c_void,
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if n == 0 || mbi.State != MEM_COMMIT || mbi.Protect != PAGE_READWRITE {
        return false;
    }
    // SAFETY: committed and readable/writable, checked just above.
    let page = unsafe { &*(ADDRESS as *const Page) };
    page.magic.load(Ordering::Acquire) == MAGIC
}

#[cfg(not(windows))]
fn probe() -> bool {
    false
}

/// What [`tick`] should do this time.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Hold,
    Release,
    Idle,
}

/// Decides between holding, releasing and doing nothing. Pure, so it can be tested.
///
/// - `want`: GotTwoApples is open, its toggle chord is down, or a text prompt has the pad.
/// - `holding`: the page currently says open because of us.
/// - `menu_buttons_down`: any held-back button is still pressed on a host pad.
fn decide(want: bool, holding: bool, menu_buttons_down: bool, now_ms: u64, release_until: &mut u64) -> Step {
    if want {
        *release_until = 0;
        return Step::Hold;
    }
    if !holding {
        return Step::Idle;
    }
    // Just closed: keep holding until the buttons that closed it (B, RB + D-pad Left) are let
    // go, so they don't land in the game the moment the menu is gone.
    if *release_until == 0 {
        *release_until = now_ms + RELEASE_LATCH_MAX_MS;
    }
    if menu_buttons_down && now_ms < *release_until {
        Step::Hold
    } else {
        *release_until = 0;
        Step::Release
    }
}

/// Called from GotTwoApples's input thread (~120 Hz). `want` is true while the menu should own the pad.
///
/// Arbitrates through [`gottwoapples_hookhub::HookHub`] so co-loaded DLLs (e.g. `GotTwoApplesMP.dll`)
/// OR their hold requests cleanly without clobbering `page.menu_open` (which `larp.exe` compares
/// strictly against `1`).
pub fn tick(want: bool, now_ms: u64) {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        crate::ensure_hookhub_input_registered();
        crate::MENU_INPUT_STATE
            .hold_larp_pad
            .store(want, Ordering::Release);
        if let Ok(hub) = gottwoapples_hookhub::HookHub::attach_or_create() {
            let is_attached = hub.tick_shared_larp_hold(now_ms);
            if is_attached && !FOUND.swap(true, Ordering::AcqRel) {
                log("larp trainer page found (LARP_TRAINER=1): D-Pad/A/B/LB/RB held from the game while GotTwoApples is open");
            }
            return;
        }
    }

    let Some(page) = page(now_ms) else {
        return;
    };
    let holding = HOLDING.load(Ordering::Relaxed);
    let down = page.buttons.load(Ordering::Acquire) & LARP_HELD_BUTTONS != 0;
    let mut until = RELEASE_UNTIL_MS.load(Ordering::Relaxed);
    let step = decide(want, holding, down, now_ms, &mut until);
    RELEASE_UNTIL_MS.store(until, Ordering::Relaxed);
    match step {
        Step::Hold => {
            page.heartbeat.fetch_add(1, Ordering::AcqRel);
            if !holding {
                page.menu_open.store(1, Ordering::Release);
                HOLDING.store(true, Ordering::Relaxed);
            }
        }
        Step::Release => {
            page.menu_open.store(0, Ordering::Release);
            HOLDING.store(false, Ordering::Relaxed);
        }
        Step::Idle => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_while_wanted_and_idles_when_never_held() {
        let mut until = 0;
        assert_eq!(decide(true, false, false, 100, &mut until), Step::Hold);
        assert_eq!(until, 0);
        assert_eq!(decide(false, false, true, 100, &mut until), Step::Idle);
    }

    #[test]
    fn keeps_holding_after_close_until_buttons_are_released() {
        let mut until = 0;
        // Closed with B still down: hold on.
        assert_eq!(decide(false, true, true, 1_000, &mut until), Step::Hold);
        assert_eq!(until, 1_000 + RELEASE_LATCH_MAX_MS);
        assert_eq!(decide(false, true, true, 1_200, &mut until), Step::Hold);
        // B let go: release.
        assert_eq!(decide(false, true, false, 1_250, &mut until), Step::Release);
        assert_eq!(until, 0);
    }

    #[test]
    fn release_latch_is_capped() {
        let mut until = 0;
        assert_eq!(decide(false, true, true, 0, &mut until), Step::Hold);
        assert_eq!(
            decide(false, true, true, RELEASE_LATCH_MAX_MS + 1, &mut until),
            Step::Release
        );
    }

    #[test]
    fn reopening_during_latch_clears_it() {
        let mut until = 0;
        assert_eq!(decide(false, true, true, 10, &mut until), Step::Hold);
        assert_ne!(until, 0);
        assert_eq!(decide(true, true, true, 20, &mut until), Step::Hold);
        assert_eq!(until, 0);
    }

    /// End to end against a page mapped the way larp maps it, in this test process.
    #[cfg(windows)]
    #[test]
    fn drives_a_larp_style_page() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: a fresh page at larp's fixed address in the test process, freed below.
        let at = unsafe {
            VirtualAlloc(ADDRESS as *const _, 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        };
        assert_eq!(at as usize, ADDRESS, "larp's page address is taken in the test process");
        // SAFETY: just committed; only atomics are accessed.
        let page = unsafe { &*(ADDRESS as *const Page) };
        page.version.store(1, Ordering::Relaxed);
        page.magic.store(MAGIC, Ordering::Release);

        // Open: page found, marked open, heartbeat moving.
        tick(true, 10_000);
        assert!(attached());
        assert_eq!(page.menu_open.load(Ordering::Acquire), 1);
        let beat = page.heartbeat.load(Ordering::Acquire);
        tick(true, 10_008);
        assert_ne!(page.heartbeat.load(Ordering::Acquire), beat);

        // Closed with Circle/B still held (larp publishes raw buttons): still held.
        page.buttons.store(0x0008, Ordering::Release);
        tick(false, 10_016);
        assert_eq!(page.menu_open.load(Ordering::Acquire), 1);

        // Let go: released, and stays released.
        page.buttons.store(0, Ordering::Release);
        tick(false, 10_024);
        assert_eq!(page.menu_open.load(Ordering::Acquire), 0);
        tick(false, 10_032);
        assert_eq!(page.menu_open.load(Ordering::Acquire), 0);

        // Analog-only activity (no held-back buttons) never re-arms anything.
        page.buttons.store(0x1000, Ordering::Release); // L3
        tick(false, 10_040);
        assert_eq!(page.menu_open.load(Ordering::Acquire), 0);

        // SAFETY: allocated above, no references outlive this point.
        unsafe { VirtualFree(at, 0, MEM_RELEASE) };
        FOUND.store(false, Ordering::Release);
        #[cfg(all(windows, target_arch = "x86_64"))]
        if let Ok(hub) = gottwoapples_hookhub::HookHub::attach_or_create() {
            hub.reset_larp_hold_state();
        }
    }

    #[test]
    fn held_buttons_match_larps_menu_buttons() {
        // larp: UP | DOWN | LEFT | RIGHT | A | B | LEFT_SHOULDER | RIGHT_SHOULDER
        assert_eq!(LARP_HELD_BUTTONS, 0x0FCC);
    }
}
