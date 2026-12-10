//! Fast, syscall-free two-tier safe memory reader and writer for Windows x64.
//!
//! Built directly from the design in `docs/research/mp2/s5-perf.md` (§2.3–§2.6):
//!
//! - **Tier 1 ([`PoolSlab`] and [`ImageSlab`]):** Pure bounds-checked direct
//!   loads/stores against validated pool and image slabs (~2–4 ns/read, zero
//!   syscalls, zero exceptions, zero `PAGE_GUARD` hazard).
//! - **Tier 2 ([`veh_read`], [`veh_read_bytes`], [`veh_write`],
//!   [`veh_write_bytes`]):** Win64 leaf-function `global_asm!` probes guarded
//!   by a narrow first-chance Vectored Exception Handler (VEH) that matches
//!   ONLY the exact probe instruction RIPs (~3–5 ns on valid pointers, zero
//!   syscalls, crash-proof on unmapped or concurrently freed memory).
//!
//! # Safety model
//! - Steady-state reads and writes execute **zero** Win32 syscalls (no
//!   `ReadProcessMemory`, no `VirtualQuery`).
//! - The VEH only intercepts `EXCEPTION_ACCESS_VIOLATION` (matching read vs.
//!   write direction), `EXCEPTION_IN_PAGE_ERROR`, and (when explicitly enabled)
//!   non-stack `EXCEPTION_GUARD_PAGE` faults occurring at the exact probe RIPs.
//!   Every other exception returns `EXCEPTION_CONTINUE_SEARCH` immediately so
//!   game and emulator handlers are unaffected.

use core::ffi::c_void;
use core::fmt;
use core::mem::{MaybeUninit, size_of};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

#[cfg(all(windows, target_arch = "x86_64"))]
use core::arch::global_asm;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_GUARD_PAGE, EXCEPTION_IN_PAGE_ERROR,
};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
    EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
};

/// Lowest valid user-mode virtual address on Windows x64 (null-page guard).
pub const USER_MIN_ADDR: usize = 0x1_0000;

/// Upper bound of canonical 48-bit user-mode virtual addresses on Windows x64.
pub const USER_MAX_ADDR: usize = 0x0000_7FFF_FFFF_0000;

/// 10-bit engine slot generation mask inside RAGE pool `flags[i]` words.
pub const GEN_MASK: u32 = 0x07FE_0000;

/// Bit shift of the 10-bit engine slot generation counter inside `flags[i]`.
pub const GEN_SHIFT: u32 = 17;

/// Minimum plausible entity element size inside a RAGE pool.
const MIN_POOL_ELEM_SIZE: usize = 64;
/// Maximum plausible entity element size inside a RAGE pool.
const MAX_POOL_ELEM_SIZE: usize = 32_768;
/// Maximum plausible slot count inside a RAGE pool.
const MAX_POOL_SLOTS: usize = 32_768;

struct VehState {
    handle: usize,
    refcount: usize,
}

static VEH_STATE: Mutex<VehState> = Mutex::new(VehState {
    handle: 0,
    refcount: 0,
});
static VEH_INSTALLED: AtomicBool = AtomicBool::new(false);
static VEH_READ_FAULTS: AtomicU64 = AtomicU64::new(0);
static VEH_WRITE_FAULTS: AtomicU64 = AtomicU64::new(0);

/// Number of most-recent VEH faulting addresses retained in the lock-free diagnostic ring.
pub const VEH_FAULT_RING_LEN: usize = 8;

/// High bit set in [`VEH_FAULT_RING`] entries for write faults (clear for read faults).
/// Canonical x64 user-mode addresses only use bits `0..48`, so bit 63 is always free.
const VEH_FAULT_WRITE_BIT: u64 = 1u64 << 63;

static VEH_FAULT_RING: [AtomicU64; VEH_FAULT_RING_LEN] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
static VEH_FAULT_RING_SEQ: AtomicU64 = AtomicU64::new(0);

/// One faulting memory access recorded inside [`veh_handler`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VehFaultSample {
    /// Virtual address that caused the exception (`ExceptionInformation[1]`, or `0` if unavailable).
    pub addr: u64,
    /// `true` for a write-probe fault, `false` for a read-probe fault.
    pub is_write: bool,
}

/// Whether the VEH should catch `STATUS_GUARD_PAGE_VIOLATION` outside the
/// current thread's stack. Kept `false` by default so emulator dirty-page
/// tracking guard pages are never silently stripped; enable only for testing
/// or explicit guard-page hardening.
static CATCH_NON_STACK_GUARD_PAGE: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// Win64 leaf-function assembly probes (Windows x86_64)
// ---------------------------------------------------------------------------
// Both routines are strict Win64 leaf functions: they touch ONLY volatile
// registers (rax, rcx, rdx, r8, r9), never modify rsp, and clobber zero
// callee-saved registers, so no .pdata unwind metadata is needed.

#[cfg(all(windows, target_arch = "x86_64"))]
global_asm!(
    r#"
    .text
    .globl g2a_guarded_copy
    .globl g2a_probe_read_qword
    .globl g2a_probe_read_byte
    .globl g2a_guarded_write
    .globl g2a_probe_write_qword
    .globl g2a_probe_write_byte
    .globl g2a_probe_fault

    .balign 16
g2a_guarded_copy:
    // rcx = dst (*mut u8, trusted local buffer)
    // rdx = src (*const u8, untrusted game pointer)
    // r8  = len (usize)
    test r8, r8
    jz .Lg2a_read_ok
.Lg2a_read_loop8:
    cmp r8, 8
    jb .Lg2a_read_loop1
g2a_probe_read_qword:
    mov r9, qword ptr [rdx]
    mov qword ptr [rcx], r9
    add rdx, 8
    add rcx, 8
    sub r8, 8
    jnz .Lg2a_read_loop8
    jmp .Lg2a_read_ok
.Lg2a_read_loop1:
    test r8, r8
    jz .Lg2a_read_ok
g2a_probe_read_byte:
    mov r9b, byte ptr [rdx]
    mov byte ptr [rcx], r9b
    inc rdx
    inc rcx
    dec r8
    jnz .Lg2a_read_loop1
.Lg2a_read_ok:
    mov eax, 1
    ret

    .balign 16
g2a_guarded_write:
    // rcx = dst (*mut u8, untrusted game pointer)
    // rdx = src (*const u8, trusted local buffer)
    // r8  = len (usize)
    test r8, r8
    jz .Lg2a_write_ok
.Lg2a_write_loop8:
    cmp r8, 8
    jb .Lg2a_write_loop1
    mov r9, qword ptr [rdx]
g2a_probe_write_qword:
    mov qword ptr [rcx], r9
    add rdx, 8
    add rcx, 8
    sub r8, 8
    jnz .Lg2a_write_loop8
    jmp .Lg2a_write_ok
.Lg2a_write_loop1:
    test r8, r8
    jz .Lg2a_write_ok
    mov r9b, byte ptr [rdx]
g2a_probe_write_byte:
    mov byte ptr [rcx], r9b
    inc rdx
    inc rcx
    dec r8
    jnz .Lg2a_write_loop1
.Lg2a_write_ok:
    mov eax, 1
    ret

    .balign 16
g2a_probe_fault:
    xor eax, eax
    ret
    "#
);

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "C" {
    fn g2a_guarded_copy(dst: *mut u8, src: *const u8, len: usize) -> u8;
    fn g2a_guarded_write(dst: *mut u8, src: *const u8, len: usize) -> u8;
    static g2a_probe_read_qword: u8;
    static g2a_probe_read_byte: u8;
    static g2a_probe_write_qword: u8;
    static g2a_probe_write_byte: u8;
    static g2a_probe_fault: u8;
}

/// Reads the current thread's stack bounds `[stack_low, stack_base)` from the
/// Windows x64 TEB (`gs:[0x08]` StackBase, `gs:[0x10]` StackLimit, `gs:[0x1478]`
/// DeallocationStack). Including `DeallocationStack` covers the uncommitted
/// stack-growth guard page immediately below `StackLimit`.
#[cfg(all(windows, target_arch = "x86_64"))]
#[inline(always)]
unsafe fn current_thread_stack_bounds() -> (usize, usize) {
    let base: usize;
    let limit: usize;
    let dealloc: usize;
    unsafe {
        core::arch::asm!(
            "mov {}, gs:[0x08]",
            "mov {}, gs:[0x10]",
            "mov {}, gs:[0x1478]",
            out(reg) base,
            out(reg) limit,
            out(reg) dealloc,
            options(nostack, readonly, preserves_flags),
        );
    }
    let low = if dealloc != 0 && dealloc <= limit {
        dealloc
    } else {
        limit.saturating_sub(0x1_0000)
    };
    (low, base)
}

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "system" fn veh_handler(ep: *mut EXCEPTION_POINTERS) -> i32 {
    if ep.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let rec = unsafe { (*ep).ExceptionRecord };
    let ctx = unsafe { (*ep).ContextRecord };
    if rec.is_null() || ctx.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    let rip = unsafe { (*ctx).Rip } as usize;
    let p_read_qword = (&raw const g2a_probe_read_qword) as usize;
    let p_read_byte = (&raw const g2a_probe_read_byte) as usize;
    let p_write_qword = (&raw const g2a_probe_write_qword) as usize;
    let p_write_byte = (&raw const g2a_probe_write_byte) as usize;

    let is_read_probe = rip == p_read_qword || rip == p_read_byte;
    let is_write_probe = !is_read_probe && (rip == p_write_qword || rip == p_write_byte);
    if !is_read_probe && !is_write_probe {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    let expected_access: usize = if is_read_probe { 0 } else { 1 };
    let code = unsafe { (*rec).ExceptionCode };
    let num_params = unsafe { (*rec).NumberParameters };

    let handled = match code {
        EXCEPTION_ACCESS_VIOLATION => {
            num_params >= 2 && unsafe { (*rec).ExceptionInformation[0] } == expected_access
        }
        EXCEPTION_IN_PAGE_ERROR => true,
        EXCEPTION_GUARD_PAGE if CATCH_NON_STACK_GUARD_PAGE.load(Ordering::Relaxed) => {
            if num_params < 2 {
                false
            } else {
                let access = unsafe { (*rec).ExceptionInformation[0] };
                let fault_addr = unsafe { (*rec).ExceptionInformation[1] };
                let (stack_lo, stack_hi) = unsafe { current_thread_stack_bounds() };
                access == expected_access && (fault_addr < stack_lo || fault_addr >= stack_hi)
            }
        }
        _ => false,
    };

    if !handled {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    if is_read_probe {
        VEH_READ_FAULTS.fetch_add(1, Ordering::Relaxed);
    } else {
        VEH_WRITE_FAULTS.fetch_add(1, Ordering::Relaxed);
    }
    // Lock-free, allocation-free fault-address ring update (atomics only).
    let fault_addr = if num_params >= 2 {
        unsafe { (*rec).ExceptionInformation[1] as u64 }
    } else {
        0
    };
    let encoded = if is_read_probe {
        fault_addr & !VEH_FAULT_WRITE_BIT
    } else {
        (fault_addr & !VEH_FAULT_WRITE_BIT) | VEH_FAULT_WRITE_BIT
    };
    let seq = VEH_FAULT_RING_SEQ.fetch_add(1, Ordering::Relaxed);
    VEH_FAULT_RING[(seq as usize) % VEH_FAULT_RING_LEN].store(encoded, Ordering::Relaxed);
    unsafe { (*ctx).Rip = (&raw const g2a_probe_fault) as u64 };
    EXCEPTION_CONTINUE_EXECUTION
}

/// RAII handle that keeps the probe VEH installed.
///
/// Multiple `VehGuard` instances share a single reference-counted OS VEH
/// registration so nested or concurrent guards never unregister early or leak
/// handler slots. Hold one guard for the DLL lifetime and drop it only after
/// unhooking and draining the game-tick callback.
#[derive(Debug)]
pub struct VehGuard {
    _private: (),
}

impl VehGuard {
    /// Installs (or increments the reference count of) the probe VEH at the
    /// tail of the VEH chain (`First = 0`) so any emulator/runtime demand-commit
    /// or virtual-memory VEH runs first, while genuine unmapped probe faults are
    /// still caught cleanly before SEH or unhandled exception filters.
    ///
    /// Returns `None` if Windows refuses handler registration or on unsupported
    /// targets.
    pub fn install() -> Option<Self> {
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            let mut state = VEH_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if state.refcount == 0 {
                // SAFETY: `veh_handler` conforms to `PVECTORED_EXCEPTION_HANDLER`
                // and only touches probe RIPs inside this binary. Registering
                // with `First = 0` lets emulator/OS demand-commit VEHs service
                // lazily-committed guest pages before our fallback handler fires.
                let h = unsafe { AddVectoredExceptionHandler(0, Some(veh_handler)) };
                if h.is_null() {
                    return None;
                }
                state.handle = h as usize;
                state.refcount = 1;
                VEH_INSTALLED.store(true, Ordering::Release);
            } else {
                state.refcount = state.refcount.checked_add(1)?;
            }
            Some(Self { _private: () })
        }
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        {
            None
        }
    }
}

impl Drop for VehGuard {
    fn drop(&mut self) {
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            let mut state = VEH_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if state.refcount == 0 {
                return;
            }
            state.refcount -= 1;
            if state.refcount == 0 {
                VEH_INSTALLED.store(false, Ordering::Release);
                let h = state.handle as *mut c_void;
                state.handle = 0;
                if !h.is_null() {
                    // SAFETY: `h` was returned by `AddVectoredExceptionHandler`
                    // and is removed exactly once when the last guard drops.
                    unsafe {
                        RemoveVectoredExceptionHandler(h);
                    }
                }
            }
        }
    }
}

/// Returns `true` if at least one [`VehGuard`] is currently installed.
#[inline]
pub fn veh_installed() -> bool {
    VEH_INSTALLED.load(Ordering::Acquire)
}

/// Returns the cumulative count of faults caught by Tier 2 read probes.
#[inline]
pub fn veh_read_faults() -> u64 {
    VEH_READ_FAULTS.load(Ordering::Relaxed)
}

/// Returns the cumulative count of faults caught by Tier 2 write probes.
#[inline]
pub fn veh_write_faults() -> u64 {
    VEH_WRITE_FAULTS.load(Ordering::Relaxed)
}

/// Returns the combined count of Tier 2 read and write faults caught by the VEH.
#[inline]
pub fn veh_total_faults() -> u64 {
    veh_read_faults().saturating_add(veh_write_faults())
}

/// Resets the Tier 2 VEH fault counters and recent-fault address ring to zero.
#[inline]
pub fn reset_veh_fault_counters() {
    VEH_READ_FAULTS.store(0, Ordering::Relaxed);
    VEH_WRITE_FAULTS.store(0, Ordering::Relaxed);
    VEH_FAULT_RING_SEQ.store(0, Ordering::Relaxed);
    for slot in &VEH_FAULT_RING {
        slot.store(0, Ordering::Relaxed);
    }
}

/// Returns up to [`VEH_FAULT_RING_LEN`] (8) most-recent faulting addresses
/// recorded by the probe VEH in oldest-to-newest order.
pub fn recent_veh_faults() -> Vec<VehFaultSample> {
    let seq = VEH_FAULT_RING_SEQ.load(Ordering::Relaxed);
    let count = seq.min(VEH_FAULT_RING_LEN as u64) as usize;
    if count == 0 {
        return Vec::new();
    }
    let start = seq.saturating_sub(count as u64);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let idx = ((start + i as u64) as usize) % VEH_FAULT_RING_LEN;
        let encoded = VEH_FAULT_RING[idx].load(Ordering::Relaxed);
        out.push(VehFaultSample {
            addr: encoded & !VEH_FAULT_WRITE_BIT,
            is_write: (encoded & VEH_FAULT_WRITE_BIT) != 0,
        });
    }
    out
}

/// Configures whether the VEH catches `STATUS_GUARD_PAGE_VIOLATION` faults
/// outside the current thread's stack.
///
/// Default is `false` so emulator dirty-page tracking guard pages are not
/// stripped. Enable in unit tests or controlled diagnostic runs.
#[inline]
pub fn set_catch_non_stack_guard_page(enabled: bool) {
    CATCH_NON_STACK_GUARD_PAGE.store(enabled, Ordering::Release);
}

/// Returns whether non-stack `PAGE_GUARD` interception is currently enabled.
#[inline]
pub fn catch_non_stack_guard_page() -> bool {
    CATCH_NON_STACK_GUARD_PAGE.load(Ordering::Acquire)
}

/// RAII scope that temporarily sets [`set_catch_non_stack_guard_page`] and
/// restores the previous value on drop.
pub struct CatchGuardPageScope {
    prev: bool,
}

impl CatchGuardPageScope {
    /// Temporarily enables non-stack `PAGE_GUARD` catching until dropped.
    pub fn enable() -> Self {
        let prev = CATCH_NON_STACK_GUARD_PAGE.swap(true, Ordering::AcqRel);
        Self { prev }
    }
}

impl Drop for CatchGuardPageScope {
    fn drop(&mut self) {
        CATCH_NON_STACK_GUARD_PAGE.store(self.prev, Ordering::Release);
    }
}

/// Validates that `[addr, addr + len)` lies strictly within canonical Windows
/// x64 user-mode address bounds without overflow.
#[inline]
pub fn is_canonical_user_range(addr: usize, len: usize) -> bool {
    if len == 0 || addr < USER_MIN_ADDR {
        return false;
    }
    match addr.checked_add(len) {
        Some(end) => end <= USER_MAX_ADDR,
        None => false,
    }
}

/// Tier 2: Fast, syscall-free VEH-guarded read of any `Copy` value.
///
/// Returns `None` if the VEH is not installed, `addr` is outside canonical
/// user-mode bounds, `size_of::<T>() == 0`, or the read faults on unmapped /
/// inaccessible memory.
#[inline]
pub fn veh_read<T: Copy>(addr: usize) -> Option<T> {
    let len = size_of::<T>();
    if !is_canonical_user_range(addr, len) || !VEH_INSTALLED.load(Ordering::Acquire) {
        return None;
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let mut out = MaybeUninit::<T>::uninit();
        // SAFETY: `out` is writable for `len` bytes; `g2a_guarded_copy` is a
        // Win64 leaf routine whose untrusted load RIPs are guarded by our VEH.
        let ok = unsafe { g2a_guarded_copy(out.as_mut_ptr().cast::<u8>(), addr as *const u8, len) };
        (ok != 0).then(|| unsafe { out.assume_init() })
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        None
    }
}

/// Convenience alias for [`veh_read`] matching the S5 design naming.
#[inline]
pub fn fast_read<T: Copy>(addr: usize) -> Option<T> {
    veh_read::<T>(addr)
}

/// Tier 2: Fast, syscall-free VEH-guarded copy of `dst.len()` bytes from `addr`.
///
/// Returns `true` when all bytes were copied cleanly. On failure (invalid
/// range, VEH not installed, or memory fault), zeros `dst` and returns `false`.
/// An empty `dst` succeeds immediately.
#[inline]
pub fn veh_read_bytes(addr: usize, dst: &mut [u8]) -> bool {
    if dst.is_empty() {
        return true;
    }
    if !is_canonical_user_range(addr, dst.len()) || !VEH_INSTALLED.load(Ordering::Acquire) {
        dst.fill(0);
        return false;
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        // SAFETY: `dst` is writable for `dst.len()` bytes; untrusted reads from
        // `addr` occur strictly at VEH-guarded RIPs.
        let ok = unsafe { g2a_guarded_copy(dst.as_mut_ptr(), addr as *const u8, dst.len()) };
        if ok != 0 {
            true
        } else {
            dst.fill(0);
            false
        }
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        dst.fill(0);
        false
    }
}

/// Tier 2: Fast, syscall-free VEH-guarded write of any `Copy` value.
///
/// Returns `true` if the write succeeded, or `false` if the VEH is not
/// installed, `addr` is outside canonical user bounds, `size_of::<T>() == 0`,
/// or the write faults (e.g. unmapped or read-only page).
///
/// # Note on partial straddles
/// If a multi-byte write straddles a writable page into an inaccessible page,
/// bytes written to the first page before the fault occurs are not rolled back.
#[inline]
pub fn veh_write<T: Copy>(addr: usize, value: T) -> bool {
    let len = size_of::<T>();
    if !is_canonical_user_range(addr, len) || !VEH_INSTALLED.load(Ordering::Acquire) {
        return false;
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let src = (&raw const value).cast::<u8>();
        // SAFETY: `src` is readable for `len` bytes; untrusted stores to `addr`
        // occur strictly at VEH-guarded write RIPs.
        let ok = unsafe { g2a_guarded_write(addr as *mut u8, src, len) };
        ok != 0
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        let _ = value;
        false
    }
}

/// Convenience alias for [`veh_write`].
#[inline]
pub fn fast_write<T: Copy>(addr: usize, value: T) -> bool {
    veh_write(addr, value)
}

/// Tier 2: Fast, syscall-free VEH-guarded write of `src` to `addr`.
///
/// Returns `true` if all bytes were written cleanly. An empty `src` succeeds
/// immediately.
#[inline]
pub fn veh_write_bytes(addr: usize, src: &[u8]) -> bool {
    if src.is_empty() {
        return true;
    }
    if !is_canonical_user_range(addr, src.len()) || !VEH_INSTALLED.load(Ordering::Acquire) {
        return false;
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        // SAFETY: `src` is readable for `src.len()` bytes; untrusted stores to
        // `addr` occur strictly at VEH-guarded write RIPs.
        let ok = unsafe { g2a_guarded_write(addr as *mut u8, src.as_ptr(), src.len()) };
        ok != 0
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        false
    }
}

// ---------------------------------------------------------------------------
// Tier 1: PoolSlab & ImageSlab (bounds-checked direct reads/writes)
// ---------------------------------------------------------------------------

/// Specific stage at which [`PoolSlab::load_diagnosed`] failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolLoadFailureKind {
    /// Reading the global pool pointer at `base + pool_rva` faulted (or VEH not installed).
    PoolPtrReadFailed,
    /// Global pool pointer was null or below [`USER_MIN_ADDR`].
    PoolPtrNullOrLow,
    /// Reading a pool header field (`storage`, `elem_size`, `max_count`, `flags_ptr`, `valid_mask`) faulted.
    HeaderReadFailed(&'static str),
    /// Pool header fields failed sanity checks (`elem_size`, `max_count`, or canonical address range).
    InvalidHeaderMetadata,
    /// Reading `flags_ptr[0]` faulted (flags backing memory is not mapped).
    FlagsHeadUnreadable,
}

impl PoolLoadFailureKind {
    /// Short stable identifier suitable for logs.
    #[inline]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::PoolPtrReadFailed => "pool_ptr_read_failed",
            Self::PoolPtrNullOrLow => "pool_ptr_null_or_low",
            Self::HeaderReadFailed(field) => field,
            Self::InvalidHeaderMetadata => "invalid_header_metadata",
            Self::FlagsHeadUnreadable => "flags_head_unreadable",
        }
    }
}

/// Diagnostic detail returned when [`PoolSlab::load_diagnosed`] fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolLoadError {
    pub kind: PoolLoadFailureKind,
    pub probe_addr: usize,
    pub pool_ptr: usize,
    pub storage: usize,
    pub elem_size: usize,
    pub max_count: usize,
    pub flags_ptr: usize,
    pub valid_mask: u32,
}

impl fmt::Display for PoolLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            PoolLoadFailureKind::HeaderReadFailed(field) => write!(
                f,
                "header_read_failed({field}) addr=0x{:X} pool=0x{:X} storage=0x{:X} elem=0x{:X} max={} flags=0x{:X}",
                self.probe_addr,
                self.pool_ptr,
                self.storage,
                self.elem_size,
                self.max_count,
                self.flags_ptr,
            ),
            other => write!(
                f,
                "{} addr=0x{:X} pool=0x{:X} storage=0x{:X} elem=0x{:X} max={} flags=0x{:X} mask=0x{:X}",
                other.as_str(),
                self.probe_addr,
                self.pool_ptr,
                self.storage,
                self.elem_size,
                self.max_count,
                self.flags_ptr,
                self.valid_mask,
            ),
        }
    }
}

/// Structured outcome of a single pool slab discovery attempt (for session diagnostics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolSlabDiscovery {
    /// Required pool RVA was missing or zero in `RvaTable`.
    MissingRva,
    /// Title image base was null/low or `base + rva` overflowed.
    InvalidBase,
    /// Pool slab loaded (either fully committed Tier 1 or sparse/guarded Tier 2 fallback).
    Loaded(PoolSlab),
    /// Pool slab discovery failed at a specific validation/read stage.
    Failed(PoolLoadError),
}

impl PoolSlabDiscovery {
    #[inline]
    pub const fn is_ok(&self) -> bool {
        matches!(self, Self::Loaded(_))
    }
}

impl fmt::Display for PoolSlabDiscovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingRva => write!(f, "failed (missing_rva)"),
            Self::InvalidBase => write!(f, "failed (invalid_title_base)"),
            Self::Loaded(s) => write!(
                f,
                "ok (pool=0x{:X}, storage=0x{:X}, elem=0x{:X}, max_count={}, flags=0x{:X}, valid_mask=0x{:X}, storage_committed={}, flags_committed={}, readable_slots={})",
                s.pool_ptr,
                s.storage,
                s.elem_size,
                s.max_count,
                s.flags_ptr,
                s.valid_mask,
                s.storage_fully_committed,
                s.flags_fully_committed,
                s.readable_flags_slots,
            ),
            Self::Failed(err) => write!(f, "failed ({err})"),
        }
    }
}

/// Binary-searches committed 4 KiB pages of `flags_ptr` once at slab load time
/// when `flags_ptr[0]` is readable but `flags_ptr[max_count - 1]` faults.
///
/// Performs at most `ceil(log2(32)) <= 5` probes once per session so steady-state
/// pool scans never step into uncommitted tail pages.
fn find_readable_flags_slots(flags_ptr: usize, max_count: usize) -> usize {
    const PAGE_SIZE: usize = 4096;
    let Some(flags_bytes) = max_count.checked_mul(4) else {
        return 1;
    };
    let Some(last_byte) = flags_ptr.checked_add(flags_bytes - 1) else {
        return 1;
    };
    let first_page = flags_ptr & !(PAGE_SIZE - 1);
    let last_page = last_byte & !(PAGE_SIZE - 1);
    let num_pages = ((last_page - first_page) >> 12) + 1;
    if num_pages <= 1 {
        return 1;
    }
    let slot0_last_page = ((flags_ptr + 3) & !(PAGE_SIZE - 1) - first_page) >> 12;
    let mut lo = slot0_last_page.min(num_pages - 1);
    let mut hi = num_pages - 1;
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        let probe = first_page + mid * PAGE_SIZE;
        if veh_read::<u8>(probe).is_some() {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let committed_end = first_page + (lo + 1) * PAGE_SIZE;
    let readable_bytes = committed_end.saturating_sub(flags_ptr).min(flags_bytes);
    (readable_bytes / 4).min(max_count).max(1)
}

/// Tier 1/2 validated snapshot of a RAGE entity pool (`vehicle_pool`, `ped_pool`,
/// `object_pool`, or `g_cblip_pool`).
///
/// When both `storage` and `flags_ptr` are fully committed (head + tail probe
/// pass), slot liveness checks and in-entity field reads use Tier 1 direct
/// loads (~2–4 ns, zero syscalls, zero exceptions).
///
/// When a pool's virtual reservation has uncommitted tail pages (sparse or
/// lazily-committed pools), the slab still loads cleanly and transparently
/// uses Tier 2 [`veh_read`] / [`veh_write`] for the partially-committed region
/// (still zero syscalls and 100% crash-proof).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolSlab {
    /// Dereferenced pool header pointer (`*[base + pool_rva]`) used for
    /// single-read per-frame re-validation.
    pub pool_ptr: usize,
    /// Base address of the contiguous entity storage array.
    pub storage: usize,
    /// Byte stride of each entity slot inside `storage`.
    pub elem_size: usize,
    /// Total number of slots in the pool.
    pub max_count: usize,
    /// Base address of the `u32[max_count]` slot flags/generation array.
    pub flags_ptr: usize,
    /// Bitmask that must be set in `flags[i]` for a slot to be live (or `0`
    /// meaning any non-zero `flags[i]` is live).
    pub valid_mask: u32,
    /// `true` when both first and last bytes of `storage` were readable at load
    /// time (direct Tier 1 loads/stores safe); `false` falls back to Tier 2 VEH.
    storage_fully_committed: bool,
    /// `true` when both first and last words of `flags_ptr` were readable at
    /// load time (direct Tier 1 loads safe); `false` falls back to Tier 2 VEH.
    flags_fully_committed: bool,
    /// Number of leading slots whose `flags[slot]` word lies in committed pages.
    readable_flags_slots: usize,
}

impl PoolSlab {
    /// Loads and validates pool metadata from `pool_ptr_addr` (`base + pool_rva`)
    /// using Tier 2 [`veh_read`], returning detailed diagnostics on failure.
    ///
    /// Probes the head and tail of `flags_ptr` and `storage` once to decide
    /// whether Tier 1 direct loads are safe. If tail pages are uncommitted
    /// (sparse/lazily-committed RAGE pool reservation), the slab still succeeds
    /// in guarded Tier 2 mode instead of rejecting the entire pool.
    pub fn load_diagnosed(
        pool_ptr_addr: usize,
        off_storage: usize,
        off_elem: usize,
        off_max: usize,
        off_flags: usize,
    ) -> Result<Self, PoolLoadError> {
        let make_err = |kind: PoolLoadFailureKind,
                        probe_addr: usize,
                        pool_ptr: usize,
                        storage: usize,
                        elem_size: usize,
                        max_count: usize,
                        flags_ptr: usize,
                        valid_mask: u32| PoolLoadError {
            kind,
            probe_addr,
            pool_ptr,
            storage,
            elem_size,
            max_count,
            flags_ptr,
            valid_mask,
        };

        let Some(pool) = veh_read::<u64>(pool_ptr_addr).map(|v| v as usize) else {
            return Err(make_err(
                PoolLoadFailureKind::PoolPtrReadFailed,
                pool_ptr_addr,
                0,
                0,
                0,
                0,
                0,
                0,
            ));
        };
        if pool < USER_MIN_ADDR {
            return Err(make_err(
                PoolLoadFailureKind::PoolPtrNullOrLow,
                pool_ptr_addr,
                pool,
                0,
                0,
                0,
                0,
                0,
            ));
        }

        let storage_field_addr = pool.checked_add(off_storage).ok_or_else(|| {
            make_err(
                PoolLoadFailureKind::HeaderReadFailed("storage"),
                pool,
                pool,
                0,
                0,
                0,
                0,
                0,
            )
        })?;
        let storage = veh_read::<u64>(storage_field_addr).ok_or_else(|| {
            make_err(
                PoolLoadFailureKind::HeaderReadFailed("storage"),
                storage_field_addr,
                pool,
                0,
                0,
                0,
                0,
                0,
            )
        })? as usize;

        let elem_field_addr = pool.checked_add(off_elem).ok_or_else(|| {
            make_err(
                PoolLoadFailureKind::HeaderReadFailed("elem_size"),
                pool,
                pool,
                storage,
                0,
                0,
                0,
                0,
            )
        })?;
        let elem_size = veh_read::<u32>(elem_field_addr).ok_or_else(|| {
            make_err(
                PoolLoadFailureKind::HeaderReadFailed("elem_size"),
                elem_field_addr,
                pool,
                storage,
                0,
                0,
                0,
                0,
            )
        })? as usize;

        let max_field_addr = pool.checked_add(off_max).ok_or_else(|| {
            make_err(
                PoolLoadFailureKind::HeaderReadFailed("max_count"),
                pool,
                pool,
                storage,
                elem_size,
                0,
                0,
                0,
            )
        })?;
        let max_count = veh_read::<u32>(max_field_addr).ok_or_else(|| {
            make_err(
                PoolLoadFailureKind::HeaderReadFailed("max_count"),
                max_field_addr,
                pool,
                storage,
                elem_size,
                0,
                0,
                0,
            )
        })? as usize;

        let flags_field_addr = pool.checked_add(off_flags).ok_or_else(|| {
            make_err(
                PoolLoadFailureKind::HeaderReadFailed("flags_ptr"),
                pool,
                pool,
                storage,
                elem_size,
                max_count,
                0,
                0,
            )
        })?;
        let flags_ptr = veh_read::<u64>(flags_field_addr).ok_or_else(|| {
            make_err(
                PoolLoadFailureKind::HeaderReadFailed("flags_ptr"),
                flags_field_addr,
                pool,
                storage,
                elem_size,
                max_count,
                0,
                0,
            )
        })? as usize;

        let mask_field_addr = pool.checked_add(0x30).ok_or_else(|| {
            make_err(
                PoolLoadFailureKind::HeaderReadFailed("valid_mask"),
                pool,
                pool,
                storage,
                elem_size,
                max_count,
                flags_ptr,
                0,
            )
        })?;
        let valid_mask = veh_read::<u32>(mask_field_addr).ok_or_else(|| {
            make_err(
                PoolLoadFailureKind::HeaderReadFailed("valid_mask"),
                mask_field_addr,
                pool,
                storage,
                elem_size,
                max_count,
                flags_ptr,
                0,
            )
        })?;

        let mut slab =
            Self::from_raw(pool, storage, elem_size, max_count, flags_ptr, valid_mask).ok_or_else(
                || {
                    make_err(
                        PoolLoadFailureKind::InvalidHeaderMetadata,
                        pool,
                        pool,
                        storage,
                        elem_size,
                        max_count,
                        flags_ptr,
                        valid_mask,
                    )
                },
            )?;

        // Probe flags_ptr slot 0 first: every initialized pool has page 0 of its
        // flags array mapped. If this faults, the pool is not live yet.
        if veh_read::<u32>(flags_ptr).is_none() {
            return Err(make_err(
                PoolLoadFailureKind::FlagsHeadUnreadable,
                flags_ptr,
                pool,
                storage,
                elem_size,
                max_count,
                flags_ptr,
                valid_mask,
            ));
        }

        // Probe flags_ptr tail as a fast-path capability check. If the tail page
        // is uncommitted, binary-search the committed prefix once so scans stay
        // crash-proof and incur 0 steady-state faults.
        let flags_bytes = max_count * 4;
        if max_count == 1 || veh_read::<u32>(flags_ptr + flags_bytes - 4).is_some() {
            slab.flags_fully_committed = true;
            slab.readable_flags_slots = max_count;
        } else {
            slab.flags_fully_committed = false;
            slab.readable_flags_slots = find_readable_flags_slots(flags_ptr, max_count);
        }

        // Probe storage head and tail as a fast-path capability check. If the
        // tail (or slot 0) is uncommitted/sparse, keep the slab usable via Tier 2
        // `veh_read` / `veh_write` on live slots instead of rejecting the pool.
        let storage_bytes = elem_size * max_count;
        let storage_head_ok = veh_read::<u8>(storage).is_some();
        let storage_tail_ok = storage_head_ok
            && (storage_bytes <= 1 || veh_read::<u8>(storage + storage_bytes - 1).is_some());
        slab.storage_fully_committed = storage_head_ok && storage_tail_ok;

        Ok(slab)
    }

    /// Loads and validates pool metadata from `pool_ptr_addr` (`base + pool_rva`)
    /// using Tier 2 [`veh_read`].
    ///
    /// Thin wrapper over [`PoolSlab::load_diagnosed`]. Call once at init and
    /// whenever [`PoolSlab::revalidate`] detects a pool pointer change.
    pub fn load(
        pool_ptr_addr: usize,
        off_storage: usize,
        off_elem: usize,
        off_max: usize,
        off_flags: usize,
    ) -> Option<Self> {
        Self::load_diagnosed(pool_ptr_addr, off_storage, off_elem, off_max, off_flags).ok()
    }

    /// Constructs a validated `PoolSlab` directly from raw addresses and bounds.
    ///
    /// Performs all address, alignment, overflow, and size sanity checks
    /// without touching the backing memory (useful for unit tests backed by a
    /// heap buffer or pre-validated memory).
    pub fn from_raw(
        pool_ptr: usize,
        storage: usize,
        elem_size: usize,
        max_count: usize,
        flags_ptr: usize,
        valid_mask: u32,
    ) -> Option<Self> {
        if !(MIN_POOL_ELEM_SIZE..=MAX_POOL_ELEM_SIZE).contains(&elem_size)
            || max_count == 0
            || max_count > MAX_POOL_SLOTS
        {
            return None;
        }
        let storage_bytes = elem_size.checked_mul(max_count)?;
        let flags_bytes = max_count.checked_mul(4)?;
        if !is_canonical_user_range(storage, storage_bytes)
            || !is_canonical_user_range(flags_ptr, flags_bytes)
        {
            return None;
        }
        Some(Self {
            pool_ptr,
            storage,
            elem_size,
            max_count,
            flags_ptr,
            valid_mask,
            storage_fully_committed: true,
            flags_fully_committed: true,
            readable_flags_slots: max_count,
        })
    }

    /// Returns `true` when both `storage` and `flags_ptr` backing ranges were
    /// confirmed fully committed at load time (Tier 1 direct access).
    #[inline]
    pub const fn is_fully_committed(&self) -> bool {
        self.storage_fully_committed && self.flags_fully_committed
    }

    /// Returns `true` when the entire `storage` range is committed for direct Tier 1 reads/writes.
    #[inline]
    pub const fn is_storage_fully_committed(&self) -> bool {
        self.storage_fully_committed
    }

    /// Returns `true` when the entire `flags_ptr` array is committed for direct Tier 1 reads.
    #[inline]
    pub const fn is_flags_fully_committed(&self) -> bool {
        self.flags_fully_committed
    }

    /// Number of leading slots whose `flags[slot]` word resides in committed memory.
    #[inline]
    pub const fn readable_flags_slots(&self) -> usize {
        self.readable_flags_slots
    }

    /// Fast per-frame re-validation: confirms the live pool pointer at
    /// `pool_ptr_addr` and its `storage` base still match this slab snapshot.
    ///
    /// Costs two Tier 2 reads (~6 ns, zero syscalls). If this returns `false`,
    /// rebuild the slab with [`PoolSlab::load`] and reset any cached indexes.
    #[inline]
    pub fn revalidate(&self, pool_ptr_addr: usize, off_storage: usize) -> bool {
        let Some(pool) = veh_read::<u64>(pool_ptr_addr).map(|v| v as usize) else {
            return false;
        };
        if pool != self.pool_ptr || pool < USER_MIN_ADDR {
            return false;
        }
        let Some(storage_addr) = pool.checked_add(off_storage) else {
            return false;
        };
        veh_read::<u64>(storage_addr).is_some_and(|s| s as usize == self.storage)
    }

    /// Exclusive end byte address of the entity storage slab.
    #[inline]
    pub fn storage_end(&self) -> usize {
        self.storage + self.max_count * self.elem_size
    }

    /// Returns the slot index if `ent` is an exact, aligned slot pointer inside
    /// `[storage, storage + max_count * elem_size)`.
    #[inline]
    pub fn slot_of_ptr(&self, ent: usize) -> Option<usize> {
        let off = ent.checked_sub(self.storage)?;
        let idx = off / self.elem_size;
        if idx >= self.max_count || off % self.elem_size != 0 {
            return None;
        }
        Some(idx)
    }

    /// Returns the entity base pointer for `slot`, or `None` if `slot >= max_count`.
    #[inline]
    pub fn entity_ptr(&self, slot: usize) -> Option<usize> {
        (slot < self.max_count).then(|| self.storage + slot * self.elem_size)
    }

    /// Returns `true` if `flags` represents an active slot under `valid_mask`.
    #[inline]
    pub const fn is_flags_live(&self, flags: u32) -> bool {
        if self.valid_mask != 0 {
            (flags & self.valid_mask) == self.valid_mask
        } else {
            flags != 0
        }
    }

    /// Reads the raw 32-bit flags/generation word for `slot` (0 syscalls).
    ///
    /// Uses direct Tier 1 load when `flags_ptr` was confirmed fully committed,
    /// or Tier 2 [`veh_read`] within `readable_flags_slots` for sparse pools.
    #[inline]
    pub fn read_slot_flags(&self, slot: usize) -> Option<u32> {
        if slot >= self.readable_flags_slots {
            return None;
        }
        let addr = self.flags_ptr + slot * 4;
        if self.flags_fully_committed {
            // SAFETY: `flags_ptr..flags_ptr + max_count * 4` was validated
            // fully committed at slab construction; `slot < readable_flags_slots <= max_count`.
            Some(unsafe { core::ptr::read_volatile(addr as *const u32) })
        } else {
            veh_read::<u32>(addr)
        }
    }

    /// O(1), zero-syscall slot index + live/generation check (~4 ns).
    ///
    /// If `expected_gen` is `Some(bits)`, verifies that
    /// `(flags & GEN_MASK) == (bits & GEN_MASK)` to reject ABA-recycled slots.
    /// Returns `Some((slot_idx, flags))` when live.
    #[inline]
    pub fn slot_if_live(&self, ent: usize, expected_gen: Option<u32>) -> Option<(u32, u32)> {
        let idx = self.slot_of_ptr(ent)?;
        let fl = self.read_slot_flags(idx)?;
        if !self.is_flags_live(fl) {
            return None;
        }
        if let Some(gen_bits) = expected_gen {
            if (fl & GEN_MASK) != (gen_bits & GEN_MASK) {
                return None;
            }
        }
        Some((idx as u32, fl))
    }

    /// Bounds-checked read of a `Copy` field at `field_off` inside pool
    /// entity `ent` (~3 ns, zero syscalls).
    ///
    /// Verifies `ent` is an aligned slot inside this slab and that
    /// `field_off + size_of::<T>() <= elem_size`. Falls back to Tier 2
    /// [`veh_read`] when `storage` is partially committed / sparse.
    #[inline]
    pub fn read_field_in_entity<T: Copy>(&self, ent: usize, field_off: usize) -> Option<T> {
        let len = size_of::<T>();
        if len == 0 {
            return None;
        }
        let _idx = self.slot_of_ptr(ent)?;
        if field_off.checked_add(len)? > self.elem_size {
            return None;
        }
        let addr = ent + field_off;
        if self.storage_fully_committed {
            // SAFETY: `[ent + field_off, ent + field_off + len)` lies strictly
            // inside this validated fully-committed pool slot.
            Some(unsafe { core::ptr::read_unaligned(addr as *const T) })
        } else {
            veh_read::<T>(addr)
        }
    }

    /// Bounds-checked read of a `Copy` field at `field_off` in `slot`.
    #[inline]
    pub fn read_field_at_slot<T: Copy>(&self, slot: usize, field_off: usize) -> Option<T> {
        let ent = self.entity_ptr(slot)?;
        let len = size_of::<T>();
        if len == 0 || field_off.checked_add(len)? > self.elem_size {
            return None;
        }
        let addr = ent + field_off;
        if self.storage_fully_committed {
            // SAFETY: `[ent + field_off, ent + field_off + len)` lies strictly
            // inside this validated fully-committed pool slot.
            Some(unsafe { core::ptr::read_unaligned(addr as *const T) })
        } else {
            veh_read::<T>(addr)
        }
    }

    /// Bounds-checked write of a `Copy` field at `field_off` inside pool
    /// entity `ent` (zero syscalls).
    #[inline]
    pub fn write_field_in_entity<T: Copy>(&self, ent: usize, field_off: usize, value: T) -> bool {
        let len = size_of::<T>();
        if len == 0 {
            return false;
        }
        if self.slot_of_ptr(ent).is_none() {
            return false;
        }
        let Some(end) = field_off.checked_add(len) else {
            return false;
        };
        if end > self.elem_size {
            return false;
        }
        let addr = ent + field_off;
        if self.storage_fully_committed {
            // SAFETY: `[ent + field_off, ent + end)` lies strictly inside this
            // validated fully-committed writable pool slot.
            unsafe {
                core::ptr::write_unaligned(addr as *mut T, value);
            }
            true
        } else {
            veh_write::<T>(addr, value)
        }
    }

    /// Bounds-checked write of a `Copy` field at `field_off` in `slot`.
    #[inline]
    pub fn write_field_at_slot<T: Copy>(&self, slot: usize, field_off: usize, value: T) -> bool {
        let Some(ent) = self.entity_ptr(slot) else {
            return false;
        };
        let len = size_of::<T>();
        if len == 0 {
            return false;
        }
        let Some(end) = field_off.checked_add(len) else {
            return false;
        };
        if end > self.elem_size {
            return false;
        }
        let addr = ent + field_off;
        if self.storage_fully_committed {
            // SAFETY: `[ent + field_off, ent + end)` lies strictly inside this
            // validated fully-committed writable pool slot.
            unsafe {
                core::ptr::write_unaligned(addr as *mut T, value);
            }
            true
        } else {
            veh_write::<T>(addr, value)
        }
    }
}

/// Tier 1 validated memory slab covering a mapped title image or data section
/// `[base, base + size)`.
///
/// Enables zero-syscall bounds-checked reads (and optionally writes on
/// writable sections) of title globals by RVA (`base + rva`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageSlab {
    base: usize,
    size: usize,
    writable: bool,
}

impl ImageSlab {
    /// Creates a read-only `ImageSlab` over `[base, base + size)` after probing
    /// the first and last byte via Tier 2 [`veh_read`].
    pub fn new(base: usize, size: usize) -> Option<Self> {
        if !is_canonical_user_range(base, size) {
            return None;
        }
        veh_read::<u8>(base)?;
        veh_read::<u8>(base + size - 1)?;
        Some(Self {
            base,
            size,
            writable: false,
        })
    }

    /// Creates a read/write `ImageSlab` over `[base, base + size)` after
    /// probing the first and last byte via Tier 2 [`veh_read`].
    ///
    /// The caller must ensure the entire span is committed and writable (e.g.
    /// a `.data` section or test buffer).
    pub fn new_rw(base: usize, size: usize) -> Option<Self> {
        let mut slab = Self::new(base, size)?;
        slab.writable = true;
        Some(slab)
    }

    /// Constructs a bounds-validated `ImageSlab` without probing via VEH.
    ///
    /// Intended for unit tests and callers that have already verified the
    /// backing slice is committed for the lifetime of the slab.
    pub fn from_raw(base: usize, size: usize, writable: bool) -> Option<Self> {
        if !is_canonical_user_range(base, size) {
            return None;
        }
        Some(Self {
            base,
            size,
            writable,
        })
    }

    /// Creates an `ImageSlab` covering a loaded PE32+ module at `base` by
    /// reading the DOS header (`MZ`) and NT Optional Header (`SizeOfImage`)
    /// through Tier 2 [`veh_read`].
    pub fn from_pe_header(base: usize) -> Option<Self> {
        let mz = veh_read::<u16>(base)?;
        if mz != 0x5A4D {
            return None;
        }
        let e_lfanew = veh_read::<u32>(base.checked_add(0x3C)?)? as usize;
        if !(0x40..=0x1000).contains(&e_lfanew) {
            return None;
        }
        let nt = base.checked_add(e_lfanew)?;
        let pe_sig = veh_read::<u32>(nt)?;
        if pe_sig != 0x0000_4550 {
            return None;
        }
        // OptionalHeader starts at nt + 0x18; SizeOfImage is at OptionalHeader + 0x38 (= nt + 0x50).
        let size_of_image = veh_read::<u32>(nt.checked_add(0x50)?)? as usize;
        if size_of_image < 0x1000 {
            return None;
        }
        Self::new(base, size_of_image)
    }

    /// Base virtual address of this slab.
    #[inline]
    pub const fn base(&self) -> usize {
        self.base
    }

    /// Byte size of this slab.
    #[inline]
    pub const fn size(&self) -> usize {
        self.size
    }

    /// Exclusive end virtual address of this slab.
    #[inline]
    pub const fn end(&self) -> usize {
        self.base + self.size
    }

    /// Returns `true` if direct Tier 1 writes are permitted on this slab.
    #[inline]
    pub const fn is_writable(&self) -> bool {
        self.writable
    }

    /// Returns `true` if `[addr, addr + len)` lies completely within this slab.
    #[inline]
    pub fn contains(&self, addr: usize, len: usize) -> bool {
        if len == 0 || addr < self.base {
            return false;
        }
        addr.checked_add(len).is_some_and(|end| end <= self.end())
    }

    /// Bounds-checked direct read of a `Copy` value at `base + rva` (0 syscalls).
    #[inline]
    pub fn read_at_rva<T: Copy>(&self, rva: u64) -> Option<T> {
        let off = usize::try_from(rva).ok()?;
        let len = size_of::<T>();
        if len == 0 || off.checked_add(len)? > self.size {
            return None;
        }
        // SAFETY: `[base + off, base + off + len)` is within this validated slab.
        Some(unsafe { core::ptr::read_unaligned((self.base + off) as *const T) })
    }

    /// Bounds-checked direct read of a `Copy` value at absolute address `addr`.
    #[inline]
    pub fn read_at_addr<T: Copy>(&self, addr: usize) -> Option<T> {
        let len = size_of::<T>();
        if !self.contains(addr, len) {
            return None;
        }
        // SAFETY: `[addr, addr + len)` is within this validated slab.
        Some(unsafe { core::ptr::read_unaligned(addr as *const T) })
    }

    /// Bounds-checked direct copy of `dst.len()` bytes starting at `base + rva`.
    #[inline]
    pub fn read_bytes_at_rva(&self, rva: u64, dst: &mut [u8]) -> bool {
        if dst.is_empty() {
            return true;
        }
        let Ok(off) = usize::try_from(rva) else {
            return false;
        };
        let Some(end) = off.checked_add(dst.len()) else {
            return false;
        };
        if end > self.size {
            return false;
        }
        // SAFETY: `[base + off, base + end)` is within this validated slab and
        // non-overlapping with caller's `dst`.
        unsafe {
            core::ptr::copy_nonoverlapping((self.base + off) as *const u8, dst.as_mut_ptr(), dst.len());
        }
        true
    }

    /// Bounds-checked direct write of `value` at `base + rva`.
    ///
    /// Returns `false` if this slab is not marked writable or if the range is
    /// out of bounds.
    #[inline]
    pub fn write_at_rva<T: Copy>(&self, rva: u64, value: T) -> bool {
        if !self.writable {
            return false;
        }
        let Ok(off) = usize::try_from(rva) else {
            return false;
        };
        let len = size_of::<T>();
        if len == 0 {
            return false;
        }
        let Some(end) = off.checked_add(len) else {
            return false;
        };
        if end > self.size {
            return false;
        }
        // SAFETY: `[base + off, base + end)` is within this validated writable slab.
        unsafe {
            core::ptr::write_unaligned((self.base + off) as *mut T, value);
        }
        true
    }

    /// Bounds-checked direct write of `value` at absolute address `addr`.
    #[inline]
    pub fn write_at_addr<T: Copy>(&self, addr: usize, value: T) -> bool {
        if !self.writable || !self.contains(addr, size_of::<T>()) {
            return false;
        }
        // SAFETY: `[addr, addr + size_of::<T>())` is within this validated writable slab.
        unsafe {
            core::ptr::write_unaligned(addr as *mut T, value);
        }
        true
    }
}

#[cfg(all(test, windows, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use core::ptr::null_mut;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool as StdAtomicBool;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_GUARD, PAGE_NOACCESS,
        PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
    };

    #[test]
    fn veh_uninstalled_returns_none_safely() {
        assert!(!veh_installed());
        let val: u64 = 0x1122_3344_5566_7788;
        let addr = (&raw const val) as usize;
        assert_eq!(veh_read::<u64>(addr), None);
        let mut buf = [0xAAu8; 8];
        assert!(!veh_read_bytes(addr, &mut buf));
        assert_eq!(buf, [0u8; 8]);
        assert!(!veh_write::<u64>(addr, 42));
        assert_eq!(val, 0x1122_3344_5566_7788);
    }

    #[test]
    fn veh_refcount_install_and_remove() {
        let g1 = VehGuard::install().expect("install g1");
        assert!(veh_installed());
        let g2 = VehGuard::install().expect("install g2");
        assert!(veh_installed());
        drop(g1);
        assert!(veh_installed(), "still installed while g2 is live");
        drop(g2);
        assert!(!veh_installed(), "uninstalled after last guard drops");
    }

    #[test]
    fn veh_valid_and_invalid_canonical_addresses() {
        let _guard = VehGuard::install().expect("install VEH");
        reset_veh_fault_counters();

        // Pre-filtered bad addresses must never raise a VEH fault.
        assert_eq!(veh_read::<u64>(0), None);
        assert_eq!(veh_read::<u64>(0x1000), None);
        assert_eq!(veh_read::<u64>(0x0000_7FFF_FFFF_FFF0), None);
        assert_eq!(veh_read::<u64>(usize::MAX), None);
        assert_eq!(veh_read::<()>(0x2_0000), None);
        assert!(!veh_write::<u64>(0, 123));
        assert!(!veh_write::<u64>(usize::MAX - 2, 123));
        assert_eq!(veh_total_faults(), 0);

        // Valid reads and writes across unaligned and odd lengths.
        let mut backing = [0u8; 73];
        for (i, b) in backing.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(7).wrapping_add(3);
        }
        let base = backing.as_ptr() as usize;
        assert_eq!(veh_read::<u8>(base), Some(backing[0]));
        assert_eq!(
            veh_read::<u64>(base + 3),
            Some(u64::from_le_bytes(backing[3..11].try_into().unwrap()))
        );
        let mut copy = [0u8; 73];
        assert!(veh_read_bytes(base, &mut copy));
        assert_eq!(copy, backing);

        // Write primitive and odd-length byte slice.
        assert!(veh_write::<u32>(base + 5, 0xCAFE_BABE));
        assert_eq!(veh_read::<u32>(base + 5), Some(0xCAFE_BABE));
        let pat = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
        assert!(veh_write_bytes(base + 13, &pat));
        let mut check = [0u8; 11];
        assert!(veh_read_bytes(base + 13, &mut check));
        assert_eq!(check, pat);
        assert_eq!(veh_total_faults(), 0);
    }

    #[test]
    fn veh_noaccess_boundary_straddle_and_readonly_write() {
        let _guard = VehGuard::install().expect("install VEH");
        reset_veh_fault_counters();

        // Allocate 2 adjacent pages: page 0 = RW, page 1 = PAGE_NOACCESS.
        let base = unsafe {
            VirtualAlloc(null_mut(), 2 * 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        assert!(base >= USER_MIN_ADDR);

        let mut old_prot = 0u32;
        let ok = unsafe {
            VirtualProtect((base + 4096) as *const c_void, 4096, PAGE_NOACCESS, &mut old_prot)
        };
        assert_ne!(ok, 0);

        let sentinel: u64 = 0xDEAD_BEEF_CAFE_BABE;
        assert!(veh_write::<u64>(base + 4088, sentinel));
        assert_eq!(veh_read::<u64>(base + 4088), Some(sentinel));
        assert_eq!(veh_read_faults(), 0);

        // 4-byte straddle across PAGE_NOACCESS boundary (qword probe).
        assert_eq!(veh_read::<u64>(base + 4092), None);
        assert_eq!(veh_read_faults(), 1);

        // Byte probe right on the NOACCESS page.
        assert_eq!(veh_read::<u8>(base + 4096), None);
        assert_eq!(veh_read_faults(), 2);

        // 64-byte Mat34V straddle across the boundary.
        assert_eq!(veh_read::<[u8; 64]>(base + 4064), None);
        assert_eq!(veh_read_faults(), 3);

        // Byte slice read straddling must zero destination on failure.
        let mut buf = [0xFFu8; 16];
        assert!(!veh_read_bytes(base + 4090, &mut buf));
        assert_eq!(buf, [0u8; 16]);
        assert_eq!(veh_read_faults(), 4);

        // Write probe onto NOACCESS page (qword and byte).
        assert!(!veh_write::<u64>(base + 4096, 0x1234));
        assert!(!veh_write::<u8>(base + 4096, 0x56));
        assert_eq!(veh_write_faults(), 2);

        // Switch page 0 to PAGE_READONLY and verify reads succeed while writes fail safely.
        let ok = unsafe { VirtualProtect(base as *const c_void, 4096, PAGE_READONLY, &mut old_prot) };
        assert_ne!(ok, 0);
        assert_eq!(veh_read::<u64>(base + 4088), Some(sentinel));
        assert!(!veh_write::<u64>(base + 4088, 0));
        assert_eq!(veh_write_faults(), 3);

        unsafe {
            VirtualFree(base as *mut c_void, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn veh_freed_memory_returns_none_without_crashing() {
        let _guard = VehGuard::install().expect("install VEH");
        reset_veh_fault_counters();

        let page = unsafe { VirtualAlloc(null_mut(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }
            as usize;
        assert!(page >= USER_MIN_ADDR);
        assert!(veh_write::<u64>(page + 64, 0xA1B2_C3D4_E5F6_0718));
        assert_eq!(veh_read::<u64>(page + 64), Some(0xA1B2_C3D4_E5F6_0718));

        let freed = unsafe { VirtualFree(page as *mut c_void, 0, MEM_RELEASE) };
        assert_ne!(freed, 0);

        assert_eq!(veh_read::<u64>(page + 64), None);
        assert!(!veh_write::<u64>(page + 64, 0x99));
        assert!(veh_read_faults() >= 1);
        assert!(veh_write_faults() >= 1);
    }

    #[test]
    fn veh_page_guard_non_stack_caught_and_stack_growth_preserved() {
        let _guard = VehGuard::install().expect("install VEH");
        let _catch = CatchGuardPageScope::enable();
        reset_veh_fault_counters();

        let page = unsafe {
            VirtualAlloc(
                null_mut(),
                4096,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE | PAGE_GUARD,
            )
        } as usize;
        assert!(page >= USER_MIN_ADDR);

        // First touch triggers STATUS_GUARD_PAGE_VIOLATION -> caught cleanly.
        assert_eq!(veh_read::<u64>(page), None);
        assert_eq!(veh_read_faults(), 1);

        // Because Windows clears PAGE_GUARD atomically on the violation, the
        // second read now succeeds on the underlying RW page.
        assert_eq!(veh_read::<u64>(page), Some(0));

        // Verify normal thread stack growth (touching OS stack guard page)
        // still works properly on a fresh thread while our VEH is active.
        let stack_sum = std::thread::spawn(|| {
            #[inline(never)]
            fn grow_stack(n: usize) -> u8 {
                let mut buf = [0u8; 4096];
                buf[0] = n as u8;
                buf[4095] = (n as u8).wrapping_mul(3);
                let tail = if n > 0 { grow_stack(n - 1) } else { 0 };
                core::hint::black_box(buf[0]).wrapping_add(buf[4095]).wrapping_add(tail)
            }
            grow_stack(24) // ~96 KiB of fresh stack pages
        })
        .join()
        .expect("stack growth must not be intercepted");
        assert_ne!(stack_sum, 0);

        unsafe {
            VirtualFree(page as *mut c_void, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn veh_concurrent_decommit_toctou_stress() {
        let _guard = VehGuard::install().expect("install VEH");

        let region = unsafe {
            VirtualAlloc(null_mut(), 65_536, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        assert!(region >= USER_MIN_ADDR);

        let done = Arc::new(StdAtomicBool::new(false));
        let done_w = Arc::clone(&done);
        let toggler = std::thread::spawn(move || {
            for i in 0..500u64 {
                unsafe {
                    VirtualFree(region as *mut c_void, 65_536, MEM_DECOMMIT);
                    let p = VirtualAlloc(region as *mut c_void, 65_536, MEM_COMMIT, PAGE_READWRITE);
                    if !p.is_null() {
                        let ptr = p as *mut u64;
                        for k in 0..8 {
                            ptr.add(k).write_volatile(0x55AA_0000_0000_0000 | i);
                        }
                    }
                }
            }
            done_w.store(true, Ordering::Release);
        });

        let mut reads = 0u64;
        while !done.load(Ordering::Acquire) {
            let _ = veh_read::<[u64; 8]>(region);
            reads += 1;
        }
        toggler.join().expect("toggler thread");
        assert!(reads > 0);

        unsafe {
            VirtualFree(region as *mut c_void, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn pool_slab_bounds_generation_and_load() {
        let _guard = VehGuard::install().expect("install VEH");

        const SLOTS: usize = 64;
        const ELEM_SIZE: usize = 256;
        const VALID_MASK: u32 = 0x8000_0000;

        let mut storage = vec![0u8; SLOTS * ELEM_SIZE];
        let mut flags = vec![0u32; SLOTS];

        // Build a synthetic pool header matching RAGE layout:
        // +0x00 storage, +0x08 elem_size, +0x0C max_count, +0x28 flags_ptr, +0x30 valid_mask.
        let mut header = [0u8; 0x40];
        header[0x00..0x08].copy_from_slice(&(storage.as_mut_ptr() as u64).to_le_bytes());
        header[0x08..0x0C].copy_from_slice(&(ELEM_SIZE as u32).to_le_bytes());
        header[0x0C..0x10].copy_from_slice(&(SLOTS as u32).to_le_bytes());
        header[0x28..0x30].copy_from_slice(&(flags.as_mut_ptr() as u64).to_le_bytes());
        header[0x30..0x34].copy_from_slice(&VALID_MASK.to_le_bytes());

        let mut pool_ptr_global: u64 = header.as_ptr() as u64;
        let pool_ptr_addr = (&raw const pool_ptr_global) as usize;

        let slab = PoolSlab::load(pool_ptr_addr, 0x00, 0x08, 0x0C, 0x28).expect("load slab");
        assert_eq!(slab.max_count, SLOTS);
        assert_eq!(slab.elem_size, ELEM_SIZE);
        assert!(slab.revalidate(pool_ptr_addr, 0x00));

        // Slot 5 live with generation 3.
        let gen3 = 3u32 << GEN_SHIFT;
        flags[5] = VALID_MASK | gen3;
        let ent5 = slab.entity_ptr(5).unwrap();
        assert_eq!(slab.slot_if_live(ent5, None), Some((5, VALID_MASK | gen3)));
        assert_eq!(slab.slot_if_live(ent5, Some(gen3)), Some((5, VALID_MASK | gen3)));
        assert_eq!(slab.slot_if_live(ent5, Some(4u32 << GEN_SHIFT)), None);

        // Misaligned pointer and out-of-bounds pointer rejected.
        assert_eq!(slab.slot_if_live(ent5 + 13, None), None);
        assert_eq!(slab.slot_if_live(slab.storage_end(), None), None);
        assert_eq!(slab.slot_if_live(slab.storage - ELEM_SIZE, None), None);

        // Dead slot rejected.
        let ent6 = slab.entity_ptr(6).unwrap();
        assert_eq!(slab.slot_if_live(ent6, None), None);

        // Field read/write bounds.
        assert!(slab.write_field_in_entity::<u64>(ent5, 0x40, 0x1122_3344_5566_7788));
        assert_eq!(slab.read_field_in_entity::<u64>(ent5, 0x40), Some(0x1122_3344_5566_7788));
        assert_eq!(slab.read_field_in_entity::<u64>(ent5, ELEM_SIZE - 4), None);
        assert!(!slab.write_field_in_entity::<u64>(ent5, ELEM_SIZE - 4, 0));

        // Revalidation fails when pool pointer changes.
        unsafe { (&raw mut pool_ptr_global).write_volatile(0) };
        assert!(!slab.revalidate(pool_ptr_addr, 0x00));
    }

    #[test]
    fn image_slab_bounds_and_pe_header() {
        let _guard = VehGuard::install().expect("install VEH");

        let mut buf = [0u8; 128];
        let rw = ImageSlab::new_rw(buf.as_mut_ptr() as usize, buf.len()).expect("rw slab");
        assert!(rw.write_at_rva::<u64>(16, 0xABCD_EF01_2345_6789));
        assert_eq!(rw.read_at_rva::<u64>(16), Some(0xABCD_EF01_2345_6789));
        // Out-of-bounds straddle rejected.
        assert_eq!(rw.read_at_rva::<u64>(124), None);
        assert!(!rw.write_at_rva::<u64>(124, 0));
        // Read-only slab refuses writes.
        let ro = ImageSlab::new(buf.as_ptr() as usize, buf.len()).expect("ro slab");
        assert!(!ro.write_at_rva::<u32>(0, 1));
        assert_eq!(ro.read_at_rva::<u64>(16), Some(0xABCD_EF01_2345_6789));

        // Current test executable PE header parses cleanly via `from_pe_header`.
        let exe_base = unsafe { GetModuleHandleW(core::ptr::null()) } as usize;
        assert!(exe_base >= USER_MIN_ADDR);
        let exe_slab = ImageSlab::from_pe_header(exe_base).expect("parse current exe PE");
        assert_eq!(exe_slab.read_at_rva::<u16>(0), Some(0x5A4D));
    }

    #[test]
    fn veh_read_is_far_faster_than_read_process_memory() {
        use std::time::Instant;
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let _guard = VehGuard::install().expect("install VEH");
        let data = [0x1234_5678u32; 16]; // 64-byte Mat34V equivalent
        let addr = data.as_ptr() as usize;

        let t0 = Instant::now();
        let mut acc = 0u32;
        for _ in 0..200_000 {
            let v = veh_read::<[u32; 16]>(core::hint::black_box(addr)).unwrap();
            acc = acc.wrapping_add(v[0]);
        }
        let veh_ns = t0.elapsed().as_nanos() as f64 / 200_000.0;
        core::hint::black_box(acc);

        let proc = unsafe { GetCurrentProcess() };
        let mut out = [0u32; 16];
        let mut read_n = 0usize;
        let t1 = Instant::now();
        for _ in 0..5_000 {
            let ok = unsafe {
                ReadProcessMemory(
                    proc,
                    addr as *const c_void,
                    out.as_mut_ptr().cast::<c_void>(),
                    size_of::<[u32; 16]>(),
                    &mut read_n,
                )
            };
            assert_ne!(ok, 0);
            core::hint::black_box(out[0]);
        }
        let rpm_ns = t1.elapsed().as_nanos() as f64 / 5_000.0;

        assert!(
            veh_ns * 5.0 < rpm_ns,
            "expected veh_read ({veh_ns:.1} ns) to be much faster than ReadProcessMemory ({rpm_ns:.1} ns)"
        );
    }

    #[test]
    fn veh_fault_ring_records_reads_writes_and_wraps_at_eight() {
        let _guard = VehGuard::install().expect("install VEH");
        reset_veh_fault_counters();
        assert!(recent_veh_faults().is_empty());

        let base = unsafe {
            VirtualAlloc(null_mut(), 2 * 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        assert!(base >= USER_MIN_ADDR);

        let mut old_prot = 0u32;
        assert_ne!(
            unsafe {
                VirtualProtect((base + 4096) as *const c_void, 4096, PAGE_NOACCESS, &mut old_prot)
            },
            0
        );

        // Trigger 10 faults (alternating reads & writes across distinct offsets) so the 8-slot ring wraps.
        for i in 0..10usize {
            let addr = base + 4096 + i * 16;
            if i % 2 == 0 {
                assert_eq!(veh_read::<u8>(addr), None);
            } else {
                assert!(!veh_write::<u8>(addr, 0x55));
            }
        }

        let samples = recent_veh_faults();
        assert_eq!(samples.len(), VEH_FAULT_RING_LEN);
        for (slot, sample) in samples.iter().enumerate() {
            let i = slot + 2; // first two (0, 1) were overwritten when ring wrapped
            assert_eq!(sample.addr, (base + 4096 + i * 16) as u64);
            assert_eq!(sample.is_write, i % 2 == 1);
        }

        reset_veh_fault_counters();
        assert!(recent_veh_faults().is_empty());

        unsafe {
            VirtualFree(base as *mut c_void, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn pool_slab_loads_sparse_uncommitted_tail_and_reads_live_slots_safely() {
        let _guard = VehGuard::install().expect("install VEH");
        reset_veh_fault_counters();

        // Simulate a 4096-slot RAGE pool whose backing virtual reservations only
        // have their leading pages committed (tail pages are MEM_RESERVE / PAGE_NOACCESS).
        const SLOTS: usize = 4096;
        const ELEM_SIZE: usize = 256; // 4096 * 256 = 1 MiB (256 pages)
        const VALID_MASK: u32 = 0x8000_0000;
        const PAGE: usize = 4096;

        let storage_bytes = SLOTS * ELEM_SIZE;
        let flags_bytes = SLOTS * 4; // 16 KiB (4 pages)

        // Reserve full spans, then commit only the first 2 pages of storage (32 slots)
        // and the first 1 page of flags (1024 slots).
        let storage_base = unsafe { VirtualAlloc(null_mut(), storage_bytes, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        let flags_base = unsafe { VirtualAlloc(null_mut(), flags_bytes, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert!(storage_base >= USER_MIN_ADDR);
        assert!(flags_base >= USER_MIN_ADDR);
        assert!(!unsafe { VirtualAlloc(storage_base as *mut c_void, 2 * PAGE, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        assert!(!unsafe { VirtualAlloc(flags_base as *mut c_void, PAGE, MEM_COMMIT, PAGE_READWRITE) }.is_null());

        let mut header = [0u8; 0x40];
        header[0x00..0x08].copy_from_slice(&(storage_base as u64).to_le_bytes());
        header[0x08..0x0C].copy_from_slice(&(ELEM_SIZE as u32).to_le_bytes());
        header[0x0C..0x10].copy_from_slice(&(SLOTS as u32).to_le_bytes());
        header[0x28..0x30].copy_from_slice(&(flags_base as u64).to_le_bytes());
        header[0x30..0x34].copy_from_slice(&VALID_MASK.to_le_bytes());

        let pool_ptr_global: u64 = header.as_ptr() as u64;
        let pool_ptr_addr = (&raw const pool_ptr_global) as usize;

        let slab = PoolSlab::load_diagnosed(pool_ptr_addr, 0x00, 0x08, 0x0C, 0x28)
            .expect("sparse pool slab must load instead of failing on uncommitted tail");
        assert!(!slab.is_storage_fully_committed());
        assert!(!slab.is_flags_fully_committed());
        assert!(!slab.is_fully_committed());
        assert_eq!(slab.max_count, SLOTS);
        assert_eq!(slab.readable_flags_slots(), 1024);

        // Populate slot 5 inside the committed prefix.
        let gen3 = 3u32 << GEN_SHIFT;
        unsafe { ((flags_base + 5 * 4) as *mut u32).write(VALID_MASK | gen3) };
        let ent5 = slab.entity_ptr(5).unwrap();
        assert!(slab.write_field_in_entity::<u64>(ent5, 0x40, 0xDEAD_BEEF_1234_5678));

        // Reset counters after one-time load probes; steady-state scans & reads must incur 0 faults!
        reset_veh_fault_counters();
        assert_eq!(slab.slot_if_live(ent5, Some(gen3)), Some((5, VALID_MASK | gen3)));
        assert_eq!(slab.read_field_in_entity::<u64>(ent5, 0x40), Some(0xDEAD_BEEF_1234_5678));
        assert_eq!(slab.read_field_at_slot::<u64>(5, 0x40), Some(0xDEAD_BEEF_1234_5678));

        // Full walk across all 4096 slots must incur 0 faults because uncommitted tail slots are capped.
        let mut live_seen = 0usize;
        for s in 0..slab.max_count {
            if let Some(fl) = slab.read_slot_flags(s)
                && slab.is_flags_live(fl)
            {
                live_seen += 1;
            }
        }
        assert_eq!(live_seen, 1);
        assert_eq!(veh_total_faults(), 0, "steady-state walk on sparse pool must not fault");

        // Accessing an uncommitted storage slot directly via guarded read/write fails safely without crashing.
        assert_eq!(slab.read_field_at_slot::<u64>(100, 0), None);
        assert!(!slab.write_field_at_slot::<u64>(100, 0, 1));
        assert_eq!(veh_read_faults(), 1);
        assert_eq!(veh_write_faults(), 1);

        unsafe {
            VirtualFree(storage_base as *mut c_void, 0, MEM_RELEASE);
            VirtualFree(flags_base as *mut c_void, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn veh_tail_order_allows_earlier_demand_commit_veh_to_service_fault() {
        use core::sync::atomic::AtomicUsize;

        static DEMAND_PAGE: AtomicUsize = AtomicUsize::new(0);
        static DEMAND_COMMITS: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "system" fn mock_emulator_demand_commit_veh(ep: *mut EXCEPTION_POINTERS) -> i32 {
            if ep.is_null() {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let rec = unsafe { (*ep).ExceptionRecord };
            if rec.is_null() || unsafe { (*rec).ExceptionCode } != EXCEPTION_ACCESS_VIOLATION {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let target = DEMAND_PAGE.load(Ordering::Acquire);
            if target == 0 || unsafe { (*rec).NumberParameters } < 2 {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let fault_addr = unsafe { (*rec).ExceptionInformation[1] };
            if fault_addr >= target && fault_addr < target + 4096 {
                let p = unsafe { VirtualAlloc(target as *mut c_void, 4096, MEM_COMMIT, PAGE_READWRITE) };
                if !p.is_null() {
                    DEMAND_COMMITS.fetch_add(1, Ordering::Relaxed);
                    return EXCEPTION_CONTINUE_EXECUTION;
                }
            }
            EXCEPTION_CONTINUE_SEARCH
        }

        // Reserve one uncommitted page to be demand-committed by the mock emulator VEH,
        // and one permanently PAGE_NOACCESS page to confirm our VehGuard still catches real faults.
        let demand_page = unsafe { VirtualAlloc(null_mut(), 4096, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        let bad_page = unsafe { VirtualAlloc(null_mut(), 4096, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert!(demand_page >= USER_MIN_ADDR);
        assert!(bad_page >= USER_MIN_ADDR);

        DEMAND_PAGE.store(demand_page, Ordering::Release);
        DEMAND_COMMITS.store(0, Ordering::Release);

        // Install mock emulator VEH BEFORE VehGuard (matching LarpCity/VODKA startup order).
        let emu_veh = unsafe { AddVectoredExceptionHandler(1, Some(mock_emulator_demand_commit_veh)) };
        assert!(!emu_veh.is_null());

        let guard = VehGuard::install().expect("install VehGuard after emulator VEH");
        reset_veh_fault_counters();

        // Reading the demand-committed page must invoke the emulator VEH first and succeed with 0 faults!
        assert_eq!(veh_read::<u64>(demand_page), Some(0));
        assert_eq!(DEMAND_COMMITS.load(Ordering::Relaxed), 1);
        assert_eq!(veh_total_faults(), 0);

        // Reading a genuinely unmapped page still falls through to our VehGuard and returns None safely.
        assert_eq!(veh_read::<u64>(bad_page), None);
        assert_eq!(veh_read_faults(), 1);

        drop(guard);
        DEMAND_PAGE.store(0, Ordering::Release);
        unsafe {
            RemoveVectoredExceptionHandler(emu_veh);
            VirtualFree(demand_page as *mut c_void, 0, MEM_RELEASE);
            VirtualFree(bad_page as *mut c_void, 0, MEM_RELEASE);
        }
    }
}
