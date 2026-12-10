// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared `E8 rel32` callsite hook installer and position-independent x64 dispatcher stub.
//!
//! Each shared callsite (`MainTick`, `PauseSafeTick`, `CamUpdate`) gets ONE executable stub in
//! process-owned `VirtualAlloc` near-memory (±2 GiB) that:
//! 1. Calls the original target (or chains cleanly into a foreign `E8` hook target);
//! 2. Walks the 16 `CallbackSlot` entries in `HubShared` in priority-bucket order (`0..16`)
//!    with per-slot atomic `in_flight` reference counting so ANY DLL — including the first
//!    installer — can unregister and unload without crashing the game.

use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    VirtualProtect,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

use crate::pe_iat::{is_committed_executable, safe_read};
use crate::shared::{CallsiteHub, MAX_CALLSITE_SLOTS, SharedMapping};
use crate::{CallsiteKind, CallsiteSpec, HubError, TickCallback, is_process_exiting};

/// 4 priority buckets × 4 slots = 16 slots per callsite.
/// Inserting into a bucket NEVER moves an already-registered slot (stable `TickToken` index
/// and zero races with in-flight execution).
#[inline]
pub(crate) fn bucket_range(priority: i32) -> std::ops::Range<usize> {
    if priority < 100 {
        0..4
    } else if priority < 200 {
        4..8
    } else if priority < 300 {
        8..12
    } else {
        12..16
    }
}

/// Allocates a 4 KiB RWX page within signed 32-bit RIP-relative reach of `anchor`.
pub(crate) fn alloc_near(anchor: usize) -> Option<*mut u8> {
    const STEP: usize = 0x10_0000; // 1 MiB strides
    const MAX_DIST: usize = 0x7000_0000; // 1.75 GiB (safely within ±2 GiB)
    let aligned = anchor & !0xFFFF;
    let mut dist = STEP;
    while dist <= MAX_DIST {
        for cand in [aligned.saturating_sub(dist), aligned.saturating_add(dist)] {
            if cand < 0x10000 {
                continue;
            }
            let ptr = unsafe {
                VirtualAlloc(
                    cand as *const _,
                    4096,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            };
            if !ptr.is_null() {
                let p = ptr as usize;
                let rel = (p as isize) - ((anchor + 5) as isize);
                if i32::try_from(rel).is_ok() {
                    return Some(ptr.cast::<u8>());
                }
                unsafe {
                    let _ = VirtualFree(ptr, 0, MEM_RELEASE);
                }
            }
        }
        dist += STEP;
    }
    None
}

/// Emits the position-independent x64 callsite dispatcher directly into process-owned
/// `VirtualAlloc` memory (`dst`). Never references code inside any DLL image.
///
/// ```asm
/// push rbx
/// push rsi
/// push rdi
/// sub  rsp, 0x20                      ; 16-byte Win64 stack align + 32-byte shadow space
/// mov  rax, <chained_target>
/// call rax
/// mov  rdi, <active_tick_tid_ptr>
/// mov  eax, dword ptr gs:[0x48]       ; TEB.ClientId.UniqueThread (GetCurrentThreadId)
/// mov  dword ptr [rdi], eax
/// mov  rbx, <slots_base_ptr>
/// mov  esi, 16                        ; MAX_CALLSITE_SLOTS
/// .loop:
/// mov  eax, dword ptr [rbx + 0x18]    ; slot.active
/// test eax, eax
/// jz   .next
/// lock inc dword ptr [rbx + 0x10]     ; slot.in_flight++
/// mov  rax, qword ptr [rbx + 0x00]    ; reload slot.fn_ptr AFTER inc in_flight
/// test rax, rax
/// jz   .dec_only
/// mov  rcx, qword ptr [rbx + 0x08]    ; arg0 = slot.user_data
/// call rax
/// .dec_only:
/// lock dec dword ptr [rbx + 0x10]     ; slot.in_flight--
/// .next:
/// add  rbx, 0x20
/// dec  esi
/// jnz  .loop
/// mov  dword ptr [rdi], 0
/// add  rsp, 0x20
/// pop  rdi
/// pop  rsi
/// pop  rbx
/// ret
/// ```
pub(crate) fn write_dispatcher_stub(
    dst: *mut u8,
    chained_target: usize,
    active_tick_tid_ptr: usize,
    slots_base_ptr: usize,
) -> usize {
    let mut code = Vec::with_capacity(128);

    // Prologue (entry rsp % 16 == 8; 3 pushes -> 0; sub 0x20 -> 0 with 32B shadow space).
    code.push(0x53); // push rbx
    code.push(0x56); // push rsi
    code.push(0x57); // push rdi
    code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x20]); // sub rsp, 0x20

    // Call original (or chained foreign) target.
    code.extend_from_slice(&[0x48, 0xB8]); // mov rax, imm64
    code.extend_from_slice(&(chained_target as u64).to_le_bytes());
    code.extend_from_slice(&[0xFF, 0xD0]); // call rax

    // Record active_tick_tid = gs:[0x48].
    code.extend_from_slice(&[0x48, 0xBF]); // mov rdi, imm64
    code.extend_from_slice(&(active_tick_tid_ptr as u64).to_le_bytes());
    code.extend_from_slice(&[0x65, 0x8B, 0x04, 0x25, 0x48, 0x00, 0x00, 0x00]); // mov eax, gs:[0x48]
    code.extend_from_slice(&[0x89, 0x07]); // mov [rdi], eax

    // Setup loop: rbx = &slots[0], esi = MAX_CALLSITE_SLOTS.
    code.extend_from_slice(&[0x48, 0xBB]); // mov rbx, imm64
    code.extend_from_slice(&(slots_base_ptr as u64).to_le_bytes());
    code.push(0xBE); // mov esi, imm32
    code.extend_from_slice(&(MAX_CALLSITE_SLOTS as u32).to_le_bytes());

    let loop_start = code.len();
    code.extend_from_slice(&[0x8B, 0x43, 0x18]); // mov eax, dword ptr [rbx + 0x18]
    code.extend_from_slice(&[0x85, 0xC0]); // test eax, eax
    code.push(0x74); // jz .next
    let jz_next_patch = code.len();
    code.push(0x00);

    code.extend_from_slice(&[0xF0, 0xFF, 0x43, 0x10]); // lock inc dword ptr [rbx + 0x10]
    code.extend_from_slice(&[0x48, 0x8B, 0x03]); // mov rax, qword ptr [rbx + 0x00]
    code.extend_from_slice(&[0x48, 0x85, 0xC0]); // test rax, rax
    code.push(0x74); // jz .dec_only
    let jz_dec_patch = code.len();
    code.push(0x00);

    code.extend_from_slice(&[0x48, 0x8B, 0x4B, 0x08]); // mov rcx, qword ptr [rbx + 0x08]
    code.extend_from_slice(&[0xFF, 0xD0]); // call rax

    let dec_only_off = code.len();
    code.extend_from_slice(&[0xF0, 0xFF, 0x4B, 0x10]); // lock dec dword ptr [rbx + 0x10]

    let next_off = code.len();
    code.extend_from_slice(&[0x48, 0x83, 0xC3, 0x20]); // add rbx, 32
    code.extend_from_slice(&[0xFF, 0xCE]); // dec esi
    code.push(0x75); // jnz .loop
    let jnz_end = code.len() + 1;
    let rel_back = (loop_start as isize) - (jnz_end as isize);
    assert!(
        i8::try_from(rel_back).is_ok(),
        "loop back-branch displacement out of i8 range"
    );
    code.push(rel_back as i8 as u8);

    // Patch forward short-jump displacements.
    let rel_dec = (dec_only_off as isize) - ((jz_dec_patch + 1) as isize);
    let rel_next = (next_off as isize) - ((jz_next_patch + 1) as isize);
    code[jz_dec_patch] = i8::try_from(rel_dec).expect("rel_dec i8") as u8;
    code[jz_next_patch] = i8::try_from(rel_next).expect("rel_next i8") as u8;

    // Clear active_tick_tid.
    code.extend_from_slice(&[0xC7, 0x07, 0x00, 0x00, 0x00, 0x00]); // mov dword ptr [rdi], 0

    // Epilogue.
    code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x20]); // add rsp, 0x20
    code.push(0x5F); // pop rdi
    code.push(0x5E); // pop rsi
    code.push(0x5B); // pop rbx
    code.push(0xC3); // ret

    debug_assert!(code.len() <= 256);

    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), dst, code.len());
        let _ = FlushInstructionCache(GetCurrentProcess(), dst.cast(), code.len());
    }
    code.len()
}

/// Validates the 5-byte callsite and ensures the shared near-stub is installed once.
fn ensure_callsite_installed(
    cs: &CallsiteHub,
    spec: CallsiteSpec,
) -> Result<(), HubError> {
    if cs.installed.load(Ordering::Acquire) != 0 {
        // Already installed in this process! Verify it targets the same callsite.
        let existing_addr = cs.callsite_addr.load(Ordering::Acquire);
        if existing_addr == spec.callsite_addr {
            return Ok(());
        }
        return Err(HubError::CallsiteAddressMismatch {
            existing: existing_addr,
            requested: spec.callsite_addr,
        });
    }

    let callsite = spec.callsite_addr;
    let expected = spec.expected_orig_target;

    let opcode = safe_read::<u8>(callsite).ok_or(HubError::UnreadableCallsite)?;
    if opcode == 0xE9 {
        return Err(HubError::ForeignInlineDetour(0xE9));
    }
    if opcode == 0xFF && safe_read::<u8>(callsite + 1) == Some(0x25) {
        return Err(HubError::ForeignInlineDetour(0xFF));
    }
    if opcode != 0xE8 {
        return Err(HubError::InvalidCallsiteOpcode(opcode));
    }

    let orig_rel32 = safe_read::<i32>(callsite + 1).ok_or(HubError::UnreadableCallsite)?;
    let actual_target = ((callsite + 5) as isize).wrapping_add(orig_rel32 as isize) as usize;

    let chained_target = if actual_target == expected {
        expected
    } else if cs.stub_mem.load(Ordering::Acquire) == actual_target && actual_target != 0 {
        // Already pointing to our stub (defensive check).
        cs.installed.store(1, Ordering::Release);
        return Ok(());
    } else if spec.allow_foreign_e8_chain && is_committed_executable(actual_target) {
        tracing::warn!(
            callsite = format_args!("{callsite:#x}"),
            expected = format_args!("{expected:#x}"),
            foreign_target = format_args!("{actual_target:#x}"),
            "HookHub: chaining over foreign E8 hook at 0x{:X} -> 0x{:X}",
            callsite,
            actual_target
        );
        actual_target
    } else {
        return Err(HubError::CallsiteTargetMismatch {
            expected,
            actual: actual_target,
        });
    };

    let stub_mem = alloc_near(callsite).ok_or(HubError::NearStubAllocFailed)?;
    let new_rel = (stub_mem as isize) - ((callsite + 5) as isize);
    let Ok(new_rel32) = i32::try_from(new_rel) else {
        unsafe {
            let _ = VirtualFree(stub_mem.cast(), 0, MEM_RELEASE);
        }
        return Err(HubError::NearStubAllocFailed);
    };

    let active_tid_ptr = (&cs.active_tick_tid as *const _) as usize;
    let slots_base_ptr = cs.slots.as_ptr() as usize;
    write_dispatcher_stub(stub_mem, chained_target, active_tid_ptr, slots_base_ptr);

    // Publish metadata BEFORE patching the callsite so any observer sees consistent state.
    cs.callsite_addr.store(callsite, Ordering::Release);
    cs.orig_target.store(expected, Ordering::Release);
    cs.chained_target.store(chained_target, Ordering::Release);
    cs.stub_mem.store(stub_mem as usize, Ordering::Release);

    let mut old_prot = 0u32;
    let patched = unsafe {
        if VirtualProtect(callsite as *const _, 5, PAGE_EXECUTE_READWRITE, &mut old_prot) == 0 {
            Err(GetLastError())
        } else {
            std::ptr::write_unaligned((callsite + 1) as *mut i32, new_rel32);
            let mut tmp = 0u32;
            let _ = VirtualProtect(callsite as *const _, 5, old_prot, &mut tmp);
            let _ = FlushInstructionCache(GetCurrentProcess(), callsite as *const _, 5);
            Ok(())
        }
    };
    if let Err(err) = patched {
        cs.callsite_addr.store(0, Ordering::Release);
        cs.orig_target.store(0, Ordering::Release);
        cs.chained_target.store(0, Ordering::Release);
        cs.stub_mem.store(0, Ordering::Release);
        unsafe {
            let _ = VirtualFree(stub_mem.cast(), 0, MEM_RELEASE);
        }
        return Err(HubError::VirtualProtectFailed(err));
    }

    cs.installed.store(1, Ordering::Release);
    Ok(())
}

/// Registers `cb` at `priority` on `spec.kind`, installing the shared stub if needed.
/// Returns the assigned slot index (`0..16`).
pub(crate) fn register_slot(
    mapping: &SharedMapping,
    spec: CallsiteSpec,
    priority: i32,
    cb: TickCallback,
    user_data: usize,
) -> Result<usize, HubError> {
    let _guard = mapping.lock();
    let cs = &mapping.shared().callsites[spec.kind as usize];
    ensure_callsite_installed(cs, spec)?;

    let range = bucket_range(priority);
    for idx in range {
        let slot = &cs.slots[idx];
        if slot.active.load(Ordering::Acquire) == 0
            && slot.in_flight.load(Ordering::Acquire) == 0
            && slot.fn_ptr.load(Ordering::Acquire) == 0
        {
            slot.user_data.store(user_data, Ordering::Release);
            slot.priority.store(priority, Ordering::Release);
            slot.fn_ptr.store(cb as *const () as usize, Ordering::Release);
            slot.active.store(1, Ordering::Release);
            return Ok(idx);
        }
    }

    Err(HubError::SlotsFull)
}

/// Unregisters slot `slot_idx` on `kind` and waits for `in_flight == 0` unless called from the
/// active tick thread itself or during process teardown.
pub(crate) fn unregister_slot(mapping: &SharedMapping, kind: CallsiteKind, slot_idx: usize) {
    if slot_idx >= MAX_CALLSITE_SLOTS {
        return;
    }
    let cs = &mapping.shared().callsites[kind as usize];
    let slot = &cs.slots[slot_idx];

    // Disable immediately so no new entry starts on this slot.
    slot.active.store(0, Ordering::Release);
    slot.fn_ptr.store(0, Ordering::Release);

    if is_process_exiting() {
        return;
    }

    // Avoid self-deadlock if a callback unregisters its own TickToken on the tick thread.
    let cur_tid = unsafe { GetCurrentThreadId() };
    if cs.active_tick_tid.load(Ordering::Acquire) == cur_tid {
        return;
    }

    // Drain any in-flight invocation before returning so DLL unload is 100% safe.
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
