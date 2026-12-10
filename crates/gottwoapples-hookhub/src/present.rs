// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared DXGI `Present` / `ResizeBuffers` registration, host election, and priority-ordered
//! single-command-list dispatch.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

use crate::shared::{MAX_PRESENT_SLOTS, SharedMapping};
use crate::{
    HubError, PresentCallbacks, PresentFrameCtx, PresentNotifyFn, PresentRecordFn, ResizeNotifyFn,
    is_process_exiting,
};

/// Returns `true` if our own `bin\dxgi.dll` proxy (exporting `MenyooDX12ProxyMarker`) is already
/// loaded in the current process.
///
/// Because `larp.exe` statically imports `dxgi.dll`, Windows loads `bin\dxgi.dll` before
/// `larp::mods` loads `GotTwoApplesMP.dll`, making this check race-free.
pub fn our_dxgi_proxy_present() -> bool {
    unsafe {
        let h = GetModuleHandleA(b"dxgi.dll\0".as_ptr());
        !h.is_null() && GetProcAddress(h, b"MenyooDX12ProxyMarker\0".as_ptr()).is_some()
    }
}

/// Atomically claims the DXGI Present host role (`0 -> 1`).
/// Returns `true` if this caller won ownership, `false` if another DLL already claimed it.
pub(crate) fn claim_host(mapping: &SharedMapping, is_dxgi_proxy: bool) -> bool {
    let _guard = mapping.lock();
    let ph = &mapping.shared().present;
    if ph
        .host_claimed
        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        ph.host_is_dxgi_proxy
            .store(u32::from(is_dxgi_proxy), Ordering::Release);
        true
    } else {
        false
    }
}

pub(crate) fn register_slot(
    mapping: &SharedMapping,
    cbs: PresentCallbacks,
) -> Result<usize, HubError> {
    let _guard = mapping.lock();
    let ph = &mapping.shared().present;
    for idx in 0..MAX_PRESENT_SLOTS {
        let slot = &ph.slots[idx];
        if slot.active.load(Ordering::Acquire) == 0
            && slot.in_flight.load(Ordering::Acquire) == 0
            && slot.record_fn.load(Ordering::Acquire) == 0
        {
            slot.priority.store(cbs.priority, Ordering::Release);
            slot.wants_draw_ptr
                .store(cbs.wants_draw as usize, Ordering::Release);
            slot.on_frame_fn.store(
                cbs.on_frame.map_or(0, |f| f as *const () as usize),
                Ordering::Release,
            );
            slot.on_resize_fn.store(
                cbs.on_resize.map_or(0, |f| f as *const () as usize),
                Ordering::Release,
            );
            slot.user_data.store(cbs.user_data, Ordering::Release);
            slot.record_fn
                .store(cbs.record as *const () as usize, Ordering::Release);
            slot.active.store(1, Ordering::Release);
            return Ok(idx);
        }
    }
    Err(HubError::SlotsFull)
}

pub(crate) fn unregister_slot(mapping: &SharedMapping, slot_idx: usize) {
    if slot_idx >= MAX_PRESENT_SLOTS {
        return;
    }
    let ph = &mapping.shared().present;
    let slot = &ph.slots[slot_idx];

    slot.active.store(0, Ordering::Release);
    slot.record_fn.store(0, Ordering::Release);
    slot.on_frame_fn.store(0, Ordering::Release);
    slot.on_resize_fn.store(0, Ordering::Release);
    slot.wants_draw_ptr.store(0, Ordering::Release);

    if is_process_exiting() {
        return;
    }

    let cur_tid = unsafe { GetCurrentThreadId() };
    if ph.active_present_tid.load(Ordering::Acquire) == cur_tid {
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

/// Lock-free per-frame poll (~1-5 ns): returns `true` if ANY active Present subscriber wants to
/// record commands this frame. When `false`, the host skips all locks, barriers, and submits
/// (0.00 ms idle passthrough).
#[inline]
pub(crate) fn any_wants_draw(mapping: &SharedMapping) -> bool {
    let ph = &mapping.shared().present;
    for slot in &ph.slots {
        if slot.active.load(Ordering::Acquire) == 0 {
            continue;
        }
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        let active_again = slot.active.load(Ordering::Acquire) != 0;
        let ptr = slot.wants_draw_ptr.load(Ordering::Acquire);
        let wants = if !active_again {
            false
        } else if ptr == 0 {
            // NULL `wants_draw` means unconditional draw.
            slot.record_fn.load(Ordering::Acquire) != 0
        } else {
            // SAFETY: subscriber guarantees `wants_draw` outlives its `PresentToken`, and
            // `unregister_slot` waits for `in_flight == 0`.
            unsafe { (*(ptr as *const AtomicBool)).load(Ordering::Acquire) }
        };
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
        if wants {
            return true;
        }
    }
    false
}

/// Invokes every active subscriber's lightweight `on_frame` hook once per Present (even when idle).
pub(crate) fn notify_frame(mapping: &SharedMapping) {
    let ph = &mapping.shared().present;
    let tid = unsafe { GetCurrentThreadId() };
    let prev_tid = ph.active_present_tid.swap(tid, Ordering::AcqRel);
    for slot in &ph.slots {
        if slot.active.load(Ordering::Acquire) == 0 {
            continue;
        }
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        let f_ptr = slot.on_frame_fn.load(Ordering::Acquire);
        let ud = slot.user_data.load(Ordering::Acquire);
        if f_ptr != 0 && slot.active.load(Ordering::Acquire) != 0 {
            let f: PresentNotifyFn = unsafe { std::mem::transmute(f_ptr) };
            unsafe { f(ud) };
        }
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
    ph.active_present_tid.store(prev_tid, Ordering::Release);
}

/// Dispatches `record(ctx, user_data)` for every active subscriber whose `wants_draw` is `true`
/// (or NULL), in strictly ascending `priority` order (tie-broken by slot index), onto the single
/// shared `ID3D12GraphicsCommandList` in `ctx`.
///
/// Returns `true` if at least one subscriber recorded GPU commands.
pub(crate) unsafe fn dispatch_present(mapping: &SharedMapping, ctx: &PresentFrameCtx) -> bool {
    let ph = &mapping.shared().present;
    let tid = unsafe { GetCurrentThreadId() };
    let prev_tid = ph.active_present_tid.swap(tid, Ordering::AcqRel);

    // Snapshot active slot indices + priorities on the stack (zero heap allocs) and sort.
    let mut order: [(i32, usize); MAX_PRESENT_SLOTS] = [(0, 0); MAX_PRESENT_SLOTS];
    let mut count = 0usize;
    for (idx, slot) in ph.slots.iter().enumerate() {
        if slot.active.load(Ordering::Acquire) != 0 {
            order[count] = (slot.priority.load(Ordering::Acquire), idx);
            count += 1;
        }
    }
    // Insertion sort on <= 8 elements: deterministic, branch-friendly, zero allocation.
    for i in 1..count {
        let key = order[i];
        let mut j = i;
        while j > 0 && order[j - 1] > key {
            order[j] = order[j - 1];
            j -= 1;
        }
        order[j] = key;
    }

    let mut any_drew = false;
    for &(_, idx) in &order[..count] {
        let slot = &ph.slots[idx];
        if slot.active.load(Ordering::Acquire) == 0 {
            continue;
        }
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        if slot.active.load(Ordering::Acquire) != 0 {
            let wd_ptr = slot.wants_draw_ptr.load(Ordering::Acquire);
            let wants = if wd_ptr == 0 {
                true
            } else {
                unsafe { (*(wd_ptr as *const AtomicBool)).load(Ordering::Acquire) }
            };
            if wants {
                let rec_ptr = slot.record_fn.load(Ordering::Acquire);
                let ud = slot.user_data.load(Ordering::Acquire);
                if rec_ptr != 0 {
                    let f: PresentRecordFn = unsafe { std::mem::transmute(rec_ptr) };
                    if unsafe { f(ctx as *const PresentFrameCtx, ud) } != 0 {
                        any_drew = true;
                    }
                }
            }
        }
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
    }

    ph.active_present_tid.store(prev_tid, Ordering::Release);
    any_drew
}

/// Notifies all active Present subscribers before `ResizeBuffers` / `ResizeBuffers1` so each DLL
/// can release any swapchain-sized cached resources cleanly.
pub(crate) unsafe fn dispatch_resize(mapping: &SharedMapping, swapchain: *mut c_void) {
    let ph = &mapping.shared().present;
    let tid = unsafe { GetCurrentThreadId() };
    let prev_tid = ph.active_present_tid.swap(tid, Ordering::AcqRel);
    for slot in &ph.slots {
        if slot.active.load(Ordering::Acquire) == 0 {
            continue;
        }
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        let f_ptr = slot.on_resize_fn.load(Ordering::Acquire);
        let ud = slot.user_data.load(Ordering::Acquire);
        if f_ptr != 0 && slot.active.load(Ordering::Acquire) != 0 {
            let f: ResizeNotifyFn = unsafe { std::mem::transmute(f_ptr) };
            unsafe { f(swapchain, ud) };
        }
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
    ph.active_present_tid.store(prev_tid, Ordering::Release);
}
