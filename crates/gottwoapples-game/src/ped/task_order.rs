// SPDX-License-Identifier: GPL-3.0-or-later
// Portions ported from sixm (https://github.com/traidy2222/sixm, mods/sixm/src/native_task_order.rs @ 1be8424), GPL-3.0-or-later, sixm contributors.
//! Native-lock-before-task-registry ordering for RAGE task calls.
//!
//! Prevents the lock-inversion deadlock observed in engine watchdog dumps where an engine worker
//! holds the global task-registry lock (`0x07612D90`) while waiting for a ped's task-manager lock,
//! and a mod task call acquires the ped's task-manager lock before the task-registry lock.
//!
//! Taking the global native lock (`0x0AAD44E0`) first, then the task-registry lock (`0x07612D90`),
//! establishes a single strict lock hierarchy before any task handler acquires entity locks.
//!
//! All five addresses below are **high-confidence verified** against `game_scarlett_master.exe`
//! (`1.0.2.1`) via byte signatures and RIP-relative disassembly:
//! - `RVA_NATIVE_LOCK = 0x0AAD_44E0` (referenced by native handlers e.g. `0x044C066E`, `0x03C0A5AF`)
//! - `RVA_TASK_REGISTRY_LOCK = 0x0761_2D90` (referenced by `0x01F7D1B9: lea rcx, [rip + 0x5695bd0]`)
//! - `RVA_LOCK_ENTER = 0x0000_4B40` (verified prologue `[41 57 41 56 56 57 55 53]`)
//! - `RVA_LOCK_LEAVE = 0x04D9_DAB0` (verified prologue `[48 8B 01 FF 49 10 75 2A]`)
//! - `RVA_TASK_REGISTRY_GETTER_LEA = 0x01F7_D1B9` (verified `lea rcx, [rip + 0x5695bd0]`)

use core::sync::atomic::{AtomicU64, Ordering};

use crate::entity::GameThread;
use crate::mem::{USER_MIN_ADDR, veh_read_bytes};
use crate::rva::RvaTable;

/// High-confidence 1.0.2.1 RVA: global recursive native lock (`lea rcx, [rip+...]`).
pub const RVA_NATIVE_LOCK: u64 = 0x0AAD_44E0;
/// High-confidence 1.0.2.1 RVA: global recursive task-registry lock (`0x01F7D1B9`).
pub const RVA_TASK_REGISTRY_LOCK: u64 = 0x0761_2D90;
/// High-confidence 1.0.2.1 RVA: recursive lock enter (`extern "system" fn(usize)`).
pub const RVA_LOCK_ENTER: u64 = 0x0000_4B40;
/// High-confidence 1.0.2.1 RVA: recursive lock leave (`extern "system" fn(usize)`).
pub const RVA_LOCK_LEAVE: u64 = 0x04D9_DAB0;
/// High-confidence 1.0.2.1 RVA: `lea rcx, [rip + 0x5695bd0]` inside task-registry getter.
pub const RVA_TASK_REGISTRY_GETTER_LEA: u64 = 0x01F7_D1B9;

const SIG_LOCK_ENTER: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
const SIG_LOCK_LEAVE: [u8; 8] = [0x48, 0x8B, 0x01, 0xFF, 0x49, 0x10, 0x75, 0x2A];
const SIG_TASK_REG_LEA: [u8; 7] = [0x48, 0x8D, 0x0D, 0xD0, 0x5B, 0x69, 0x05];

/// Maximum recursive unwind iterations on drop (guards against corrupted depth fields).
const MAX_UNWIND_DEPTH: usize = 128;

pub type LockFn = unsafe extern "system" fn(usize);

/// Verified runtime handle to the title's native and task-registry recursive locks.
#[derive(Clone, Copy)]
pub struct TaskLockOrder {
    native_lock: usize,
    registry_lock: usize,
    enter: LockFn,
    leave: LockFn,
}

impl TaskLockOrder {
    /// Verifies the three 1.0.2.1 byte signatures at `base` using VEH-guarded reads (safe on any
    /// mock or mismatched image base) and returns a ready lock-order handle.
    pub fn resolve(base: u64, rvas: &RvaTable) -> Option<Self> {
        if base < USER_MIN_ADDR as u64 {
            return None;
        }
        let rva_enter = rvas.get("native_lock_enter").unwrap_or(RVA_LOCK_ENTER);
        let rva_leave = rvas.get("native_lock_leave").unwrap_or(RVA_LOCK_LEAVE);
        let rva_native = rvas.get("native_lock").unwrap_or(RVA_NATIVE_LOCK);
        let rva_reg = rvas
            .get("task_registry_lock")
            .unwrap_or(RVA_TASK_REGISTRY_LOCK);

        if rva_enter == 0 || rva_leave == 0 || rva_native == 0 || rva_reg == 0 {
            return None;
        }

        // Verify signatures when using default 1.0.2.1 RVAs so mismatched binaries or test bases
        // never jump to invalid code.
        let mut buf_enter = [0u8; 8];
        let mut buf_leave = [0u8; 8];
        let mut buf_lea = [0u8; 7];
        let enter_addr = usize::try_from(base.checked_add(rva_enter)?).ok()?;
        let leave_addr = usize::try_from(base.checked_add(rva_leave)?).ok()?;
        let lea_addr = usize::try_from(base.checked_add(RVA_TASK_REGISTRY_GETTER_LEA)?).ok()?;

        if !veh_read_bytes(enter_addr, &mut buf_enter) || buf_enter != SIG_LOCK_ENTER {
            return None;
        }
        if !veh_read_bytes(leave_addr, &mut buf_leave) || buf_leave != SIG_LOCK_LEAVE {
            return None;
        }
        if !veh_read_bytes(lea_addr, &mut buf_lea) || buf_lea != SIG_TASK_REG_LEA {
            return None;
        }

        let native_lock = usize::try_from(base.checked_add(rva_native)?).ok()?;
        let registry_lock = usize::try_from(base.checked_add(rva_reg)?).ok()?;

        // SAFETY: Both function pointers were byte-signature-verified inside `game_scarlett_master.exe`.
        let enter: LockFn = unsafe { core::mem::transmute(enter_addr) };
        let leave: LockFn = unsafe { core::mem::transmute(leave_addr) };
        Some(Self {
            native_lock,
            registry_lock,
            enter,
            leave,
        })
    }

    /// Constructs a handle with explicit lock addresses and callbacks (for deterministic tests).
    #[cfg(test)]
    pub const fn from_raw(
        native_lock: usize,
        registry_lock: usize,
        enter: LockFn,
        leave: LockFn,
    ) -> Self {
        Self {
            native_lock,
            registry_lock,
            enter,
            leave,
        }
    }

    /// Runs `call` while holding the native lock first and the task-registry lock second.
    ///
    /// # Safety
    /// Must only be called on the game thread (or with test mock locks) when `self` points to valid
    /// recursive lock objects matching the engine's layout (`owner_tid << 32` at `+0`, `u32 depth`
    /// at `+16`).
    pub unsafe fn run<T>(&self, call: impl FnOnce() -> T) -> T {
        ordered(
            || unsafe { HeldLock::enter(self.enter, self.leave, self.native_lock) },
            || unsafe { HeldLock::enter(self.enter, self.leave, self.registry_lock) },
            call,
        )
    }
}

/// Pure lock-ordering combinator: acquires `native`, then `registry`, runs `call`, then releases
/// `registry` before `native`.
#[inline]
pub fn ordered<N, R, T>(
    native: impl FnOnce() -> N,
    registry: impl FnOnce() -> R,
    call: impl FnOnce() -> T,
) -> T {
    let n = native();
    let r = registry();
    let result = call();
    drop(r);
    drop(n);
    result
}

/// Runs `call` on the game thread under the strict native-lock-before-task-registry ordering when
/// running inside a verified `1.0.2.1` title image; falls back to calling `call()` directly when
/// running against mock/test addresses where signatures do not match.
pub fn with_task_lock_order<T>(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    call: impl FnOnce() -> T,
) -> T {
    if let Some(locks) = TaskLockOrder::resolve(base, rvas) {
        // SAFETY: `&GameThread` proves we are on the game thread and `resolve` verified signatures.
        unsafe { locks.run(call) }
    } else {
        call()
    }
}

#[inline]
fn current_thread_id() -> u32 {
    #[cfg(windows)]
    {
        // SAFETY: Win32 thread ID query has no preconditions.
        unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
    }
    #[cfg(not(windows))]
    {
        1
    }
}

/// RAII guard for one recursive engine lock that restores the caller's exact baseline depth on
/// drop, unwinding any leaked recursive acquisitions if an inner native fault was caught.
struct HeldLock {
    leave: LockFn,
    address: usize,
    thread: u32,
    before: u32,
}

impl HeldLock {
    unsafe fn depth(address: usize, thread: u32) -> u32 {
        // The engine updates the 64-bit lock header via `InterlockedCompareExchange64`, storing
        // the owning Win32 thread ID in the upper 32 bits and recursion depth as `u32` at `+16`.
        let header = unsafe { &*(address as *const AtomicU64) }.load(Ordering::Acquire);
        if (header >> 32) as u32 != thread {
            return 0;
        }
        unsafe { ((address + 16) as *const u32).read_volatile() }
    }

    unsafe fn enter(enter: LockFn, leave: LockFn, address: usize) -> Self {
        let thread = current_thread_id();
        let before = unsafe { Self::depth(address, thread) };
        unsafe { enter(address) };
        Self {
            leave,
            address,
            thread,
            before,
        }
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        // Restore leaked recursive acquisitions too, but never release a caller's baseline depth
        // or a lock owned by another thread. Bounded to `MAX_UNWIND_DEPTH` against corruption.
        for _ in 0..MAX_UNWIND_DEPTH {
            let depth = unsafe { Self::depth(self.address, self.thread) };
            if depth <= self.before {
                break;
            }
            unsafe { (self.leave)(self.address) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    #[test]
    fn registry_worker_can_finish_before_task_setter_takes_entity() {
        let native = Arc::new(Mutex::new(()));
        let registry = Arc::new(Mutex::new(()));
        let entity = Arc::new(Mutex::new(()));
        let (ready_tx, ready_rx) = mpsc::channel();
        let (attempt_tx, attempt_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let worker_registry = Arc::clone(&registry);
        let worker_entity = Arc::clone(&entity);
        let worker = std::thread::spawn(move || {
            let _registry = worker_registry.lock().unwrap();
            ready_tx.send(()).unwrap();
            attempt_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let _entity = worker_entity
                .try_lock()
                .expect("task setter must not acquire entity lock before task registry");
        });

        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let setter = std::thread::spawn(move || {
            ordered(
                || native.lock().unwrap(),
                || {
                    attempt_tx.send(()).unwrap();
                    registry.lock().unwrap()
                },
                || {
                    let _entity = entity.lock().unwrap();
                },
            );
            done_tx.send(()).unwrap();
        });

        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("task lock cycle");
        worker.join().unwrap();
        setter.join().unwrap();
    }

    #[repr(C, align(8))]
    struct MockLock {
        owner: AtomicU64,
        reserved: u64,
        depth: u32,
        padding: u32,
    }

    unsafe extern "system" fn mock_enter(address: usize) {
        let lock = unsafe { &mut *(address as *mut MockLock) };
        lock.owner.store(
            (u64::from(current_thread_id()) << 32) | 1,
            Ordering::Release,
        );
        lock.depth += 1;
    }

    unsafe extern "system" fn mock_leave(address: usize) {
        let lock = unsafe { &mut *(address as *mut MockLock) };
        lock.depth -= 1;
        if lock.depth == 0 {
            lock.owner.store(0xFFFF_FFFF_0000_0000, Ordering::Release);
        }
    }

    #[test]
    fn caught_fault_restores_leaked_recursion_without_releasing_caller_baseline() {
        for baseline in [0u32, 1, 3] {
            let owner = if baseline == 0 {
                0xFFFF_FFFF_0000_0000
            } else {
                (u64::from(current_thread_id()) << 32) | 1
            };
            let mut native = MockLock {
                owner: AtomicU64::new(owner),
                reserved: 0,
                depth: baseline,
                padding: 0,
            };
            let mut registry = MockLock {
                owner: AtomicU64::new(owner),
                reserved: 0,
                depth: baseline,
                padding: 0,
            };
            let n = &raw mut native as usize;
            let r = &raw mut registry as usize;
            let order = TaskLockOrder::from_raw(n, r, mock_enter, mock_leave);
            let result = unsafe {
                order.run(|| {
                    // Simulate leaked recursive entries from an abandoned inner frame.
                    mock_enter(n);
                    mock_enter(r);
                    mock_enter(r);
                    false
                })
            };
            assert!(!result);
            assert_eq!(native.depth, baseline);
            assert_eq!(registry.depth, baseline);
            assert_eq!(native.owner.load(Ordering::Acquire), owner);
            assert_eq!(registry.owner.load(Ordering::Acquire), owner);
        }
    }

    #[test]
    fn resolve_returns_none_on_invalid_base_without_crashing() {
        let rvas = RvaTable::default();
        assert!(TaskLockOrder::resolve(0, &rvas).is_none());
        assert!(TaskLockOrder::resolve(USER_MIN_ADDR as u64, &rvas).is_none());
    }
}
