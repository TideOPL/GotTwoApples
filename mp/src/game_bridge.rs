// SPDX-License-Identifier: GPL-3.0-or-later
//! Title image base discovery, `HookHub` `MainTick` registration (priority after the menu's),
//! and Gate 1 `FrameBudget`-guarded 1 Hz local player position reads via `gottwoapples-game`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gottwoapples_game::budget::FrameBudget;
use gottwoapples_game::entity::{GameThread, read_position_veh};
use gottwoapples_game::mem::{USER_MIN_ADDR, VehGuard, veh_read};
use gottwoapples_game::rva::RvaTable;
use gottwoapples_hookhub::{CallsiteKind, CallsiteSpec, HookHub, PRIORITY_MP, TickToken};

use crate::driver::{SessionDriver, SharedSessionBridge};
use crate::logger::LogHandle;
use crate::profiler::MpProfiler;
use crate::sync::SyncRegistry;

/// GTA VI Xbox Series 1.0.2.1 (`game_scarlett_master.exe`) immutable PE32+ header fingerprint.
const SCARLETT_1021_TIMESTAMP: u32 = 0x6AF7_83D4;
const SCARLETT_1021_IMAGE_SIZE: u32 = 0x0B06_D000;
const PREFERRED_TITLE_BASE: usize = 0x1_4000_0000;

/// Lock-free storage for the last local player world position read on the game thread.
pub struct AtomicPos {
    valid: AtomicBool,
    x_bits: AtomicU32,
    y_bits: AtomicU32,
    z_bits: AtomicU32,
}

impl AtomicPos {
    pub const fn new() -> Self {
        Self {
            valid: AtomicBool::new(false),
            x_bits: AtomicU32::new(0),
            y_bits: AtomicU32::new(0),
            z_bits: AtomicU32::new(0),
        }
    }

    pub fn store(&self, pos: Option<[f32; 3]>) {
        match pos {
            Some([x, y, z]) => {
                self.x_bits.store(x.to_bits(), Ordering::Relaxed);
                self.y_bits.store(y.to_bits(), Ordering::Relaxed);
                self.z_bits.store(z.to_bits(), Ordering::Relaxed);
                self.valid.store(true, Ordering::Release);
            }
            None => {
                self.valid.store(false, Ordering::Release);
            }
        }
    }

    pub fn load(&self) -> Option<[f32; 3]> {
        if !self.valid.load(Ordering::Acquire) {
            return None;
        }
        Some([
            f32::from_bits(self.x_bits.load(Ordering::Relaxed)),
            f32::from_bits(self.y_bits.load(Ordering::Relaxed)),
            f32::from_bits(self.z_bits.load(Ordering::Relaxed)),
        ])
    }
}

/// Runtime context accessed from the `MainTick` callsite callback.
pub struct GameTickContext {
    pub title_base: u64,
    pub rvas: RvaTable,
    pub pos: AtomicPos,
    last_pos_read_ms: AtomicU64,
    epoch: Instant,
    profiler: &'static MpProfiler,
    bridge: &'static SharedSessionBridge,
    /// Exclusively driven by `MainTick` (no other thread locks this during ticks).
    driver: Mutex<SessionDriver>,
}

impl GameTickContext {
    pub fn new(
        title_base: u64,
        rvas: RvaTable,
        profiler: &'static MpProfiler,
        bridge: &'static SharedSessionBridge,
        logger: Option<LogHandle>,
    ) -> Self {
        let registry = SyncRegistry::with_defaults(logger.clone());
        let driver = SessionDriver::new(registry, logger);
        driver.register_profiler_sections(profiler);
        Self {
            title_base,
            rvas,
            pos: AtomicPos::new(),
            last_pos_read_ms: AtomicU64::new(0),
            epoch: Instant::now(),
            profiler,
            bridge,
            driver: Mutex::new(driver),
        }
    }

    /// Runs once per game frame inside `HookHub`'s `MainTick` callback (`PRIORITY_MP`).
    ///
    /// Executes under `gottwoapples-game`'s [`FrameBudget`]:
    /// 1. Drains bounded `mp-net` queues and drives all registered [`SyncModule`]s on the game
    ///    thread (`&GameThread`, `&RvaTable`, `&OutboundSender`) with zero shared locks held.
    /// 2. Reads local player position at ~1 Hz for the About page using zero-syscall VEH reads.
    /// 3. Records `mp_total`, `local`, `net_xfer`, and `sync_<name>` timings into [`MpProfiler`].
    pub fn on_main_tick(&self) {
        let mut budget = FrameBudget::start_frame();
        let now = Instant::now();

        // SAFETY: `on_main_tick` is invoked exclusively from HookHub's `MainTick` trampoline on
        // the game's main simulation thread.
        let game = unsafe { GameThread::assert_current_thread() };

        // Retire any cross-reload leftovers from `mods/GotTwoApplesMP/released.txt` (O(1) no-op
        // when the queue is empty).
        let _ = crate::sync::leftovers::tick_on_main_thread(&game, self.title_base, &self.rvas, now);

        if let Ok(mut driver) = self.driver.try_lock() {
            driver.sync_from_bridge(self.bridge, Some(self.profiler));
            driver.tick(
                Some(&game),
                self.title_base,
                &self.rvas,
                &mut budget,
                Some(self.profiler),
                now,
            );
            driver.publish_if_changed(self.bridge, now);
        }

        let now_ms = self.epoch.elapsed().as_millis() as u64;
        let last = self.last_pos_read_ms.load(Ordering::Relaxed);

        let mut local_us = 0u32;
        let mut reads = 0u64;

        // Gate 1: read local player position once per second (~1 Hz) for About page diagnostics.
        if (last == 0 || now_ms.saturating_sub(last) >= 1000) && budget.allow_p1() {
            self.last_pos_read_ms.store(now_ms.max(1), Ordering::Relaxed);
            let t_local = Instant::now();
            let (pos, read_count) = read_local_player_pos(self.title_base, &self.rvas);
            self.pos.store(pos);
            reads = read_count;
            local_us = t_local
                .elapsed()
                .as_micros()
                .min(u128::from(u32::MAX)) as u32;
        }

        let total_us = budget.elapsed_us().min(u64::from(u32::MAX)) as u32;
        self.profiler
            .record_main_tick(total_us, local_us, reads, budget.deferred);
    }
}

/// Reads the local player world position via zero-syscall Tier 2 VEH reads (`local_player_ped` ->
/// `ped_pos_packed`). Returns `(pos, read_count)`.
pub fn read_local_player_pos(base: u64, rvas: &RvaTable) -> (Option<[f32; 3]>, u64) {
    if base < USER_MIN_ADDR as u64 || rvas.local_player_ped == 0 {
        return (None, 0);
    }
    let Some(ped_ptr_addr) = (base as usize).checked_add(rvas.local_player_ped as usize) else {
        return (None, 0);
    };
    let Some(ped) = veh_read::<u64>(ped_ptr_addr) else {
        return (None, 1);
    };
    if (ped as usize) < USER_MIN_ADDR {
        return (None, 1);
    }
    let pos = read_position_veh(ped as usize, rvas);
    (pos, 2)
}

/// Trampoline registered with `HookHub::register_callsite` at `PRIORITY_MP`.
unsafe extern "system" fn mp_main_tick_trampoline(user_data: usize) {
    if user_data == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `user_data` points to a leaked/runtime-owned `GameTickContext` valid until
        // `TickToken` is dropped and `in_flight == 0`.
        let ctx = unsafe { &*(user_data as *const GameTickContext) };
        ctx.on_main_tick();
    }));
}

/// Registers `MainTick` with `HookHub` at `PRIORITY_MP` (strictly after `PRIORITY_TRAINER`).
pub fn register_main_tick(
    hub: &HookHub,
    ctx: &GameTickContext,
) -> Result<TickToken, gottwoapples_hookhub::HubError> {
    let spec = CallsiteSpec {
        kind: CallsiteKind::MainTick,
        callsite_addr: (ctx.title_base as usize).wrapping_add(ctx.rvas.main_tick_callsite as usize),
        expected_orig_target: (ctx.title_base as usize)
            .wrapping_add(ctx.rvas.main_tick_orig_target as usize),
        allow_foreign_e8_chain: true,
    };
    hub.register_callsite(
        spec,
        PRIORITY_MP,
        mp_main_tick_trampoline,
        ctx as *const GameTickContext as usize,
    )
}

/// Locates `game_scarlett_master.exe` PE base:
/// 1. Checks `HookHub::title_base()` first (O(1) if `dxgi.dll` already found it).
/// 2. Probes main module, `K32EnumProcessModules`, preferred `0x1_4000_0000`, and 64 KiB-aligned
///    PE headers via `VirtualQuery` (using safe `ReadProcessMemory` / `veh_read`).
/// 3. Publishes the discovered base into `HookHub` so later DLLs attach immediately.
pub fn find_and_publish_title_base(hub: &HookHub, rvas: &RvaTable) -> Option<u64> {
    if let Some(existing) = hub.title_base() {
        return Some(existing);
    }
    if !rvas.loaded || rvas.main_tick_callsite == 0 || rvas.main_tick_orig_target == 0 {
        return None;
    }

    let hub_stub = hub.callsite_stub(CallsiteKind::MainTick);
    let found = scan_for_title_base(rvas, hub_stub)?;
    let published = hub.publish_title_base(found as u64);
    Some(published)
}

fn scan_for_title_base(rvas: &RvaTable, hub_main_stub: Option<usize>) -> Option<usize> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    use windows_sys::Win32::System::ProcessStatus::K32EnumProcessModules;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let proc = unsafe { GetCurrentProcess() };
    let rpm_read = |addr: usize, buf: &mut [u8]| -> bool {
        if addr < USER_MIN_ADDR {
            return false;
        }
        let mut got = 0usize;
        unsafe {
            ReadProcessMemory(
                proc,
                addr as *const _,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut got,
            ) != 0
                && got == buf.len()
        }
    };

    let matches_scarlett_pe = |base: usize| -> bool {
        let mut dos = [0u8; 64];
        if !rpm_read(base, &mut dos) || dos[0] != b'M' || dos[1] != b'Z' {
            return false;
        }
        let e_lfanew = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]);
        if !(0x40..0x4000).contains(&e_lfanew) {
            return false;
        }
        let mut nt = [0u8; 0x58];
        if !rpm_read(base.wrapping_add(e_lfanew as usize), &mut nt) {
            return false;
        }
        let sig = u32::from_le_bytes([nt[0], nt[1], nt[2], nt[3]]);
        let ts = u32::from_le_bytes([nt[8], nt[9], nt[10], nt[11]]);
        let opt_magic = u16::from_le_bytes([nt[0x18], nt[0x19]]);
        let img_size = u32::from_le_bytes([nt[0x50], nt[0x51], nt[0x52], nt[0x53]]);
        sig == 0x0000_4550
            && opt_magic == 0x020B
            && ts == SCARLETT_1021_TIMESTAMP
            && img_size == SCARLETT_1021_IMAGE_SIZE
    };

    let matches_base = |base: usize| -> bool {
        if base < USER_MIN_ADDR {
            return false;
        }
        let callsite = base.wrapping_add(rvas.main_tick_callsite as usize);
        let expected = base.wrapping_add(rvas.main_tick_orig_target as usize);
        let mut insn = [0u8; 5];
        if !rpm_read(callsite, &mut insn) || insn[0] != 0xE8 {
            return false;
        }
        let rel32 = i32::from_le_bytes([insn[1], insn[2], insn[3], insn[4]]);
        let actual = ((callsite + 5) as isize).wrapping_add(rel32 as isize) as usize;
        actual == expected || hub_main_stub == Some(actual) || matches_scarlett_pe(base)
    };

    // 1. Host executable itself.
    let main_mod = unsafe { GetModuleHandleW(core::ptr::null()) as usize };
    if matches_base(main_mod) {
        return Some(main_mod);
    }

    // 2. Loaded OS modules via K32EnumProcessModules.
    let mut mods = vec![core::ptr::null_mut::<core::ffi::c_void>(); 2048];
    let mut needed = 0u32;
    let ok = unsafe {
        K32EnumProcessModules(
            proc,
            mods.as_mut_ptr(),
            (mods.len() * core::mem::size_of::<*mut core::ffi::c_void>()) as u32,
            &mut needed,
        ) != 0
    };
    if ok {
        let count = (needed as usize / core::mem::size_of::<*mut core::ffi::c_void>()).min(mods.len());
        for &h in &mods[..count] {
            let b = h as usize;
            if b >= USER_MIN_ADDR && b != main_mod && matches_base(b) {
                return Some(b);
            }
        }
    }

    // 3. O(1) preferred title image base probe.
    if PREFERRED_TITLE_BASE != main_mod && matches_base(PREFERRED_TITLE_BASE) {
        return Some(PREFERRED_TITLE_BASE);
    }

    // 4. Fallback: 64 KiB-aligned committed PE scan (one-time startup scan for LarpCity arenas).
    let mut cur: usize = USER_MIN_ADDR;
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { core::mem::zeroed() };
    let max_addr: usize = 0x0000_7FFF_FFFF_0000;
    let mut probed = 0usize;
    let mut last_alloc = 0usize;

    let check_pe = |cand: usize| -> bool {
        if cand < USER_MIN_ADDR || cand == main_mod || (cand & 0xFFFF) != 0 {
            return false;
        }
        let mut dos = [0u8; 64];
        if !rpm_read(cand, &mut dos) || dos[0] != b'M' || dos[1] != b'Z' {
            return false;
        }
        let e_lfanew = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]);
        if !(0x40..0x4000).contains(&e_lfanew) {
            return false;
        }
        let mut sig = [0u8; 4];
        rpm_read(cand.wrapping_add(e_lfanew as usize), &mut sig)
            && u32::from_le_bytes(sig) == 0x0000_4550
            && matches_base(cand)
    };

    while cur < max_addr && probed < 524_288 {
        probed += 1;
        let n = unsafe {
            VirtualQuery(
                cur as *const _,
                &mut mbi,
                core::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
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

/// Ensures the process-wide Tier 2 VEH probe handler is installed.
pub fn install_veh() -> Option<VehGuard> {
    VehGuard::install()
}

/// Sleeps in small increments so a base-scan retry loop exits promptly on unload.
pub fn interruptible_sleep(total: Duration, stop: &AtomicBool) -> bool {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    !stop.load(Ordering::Acquire)
}
