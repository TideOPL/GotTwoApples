// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared `skin_mtx_*` GPU skinning-matrix wrapper chaining (HookHub ABI v1.2+).
//!
//! Both `bin\dxgi.dll` (GotTwoApples menu Body Sculptor) and `mods\GotTwoApplesMP.dll`
//! (1:1 animation pose sync / mirror prototype) hook the exact same 4 `skin_mtx_*` groups
//! across 9 `E8 rel32` callsites:
//! - [`SkinMtxGroup::Base`] (1 callsite, 1 arg): `grmMatrixSet::Update(job: *mut u8)`
//! - [`SkinMtxGroup::Lod`]  (2 callsites, 4 args): `(skel: u64, out_buf: u64, count: u32, remap: u64)`
//! - [`SkinMtxGroup::Mp`]   (5 callsites, 5 args): `(out_mset: u64, skel: u64, remap: u64, count: u32, is_dq: u8)`
//! - [`SkinMtxGroup::Ped`]  (1 callsite, 5 args): `(draw_buf: u64, ped: u64, mode: u32, frame: u32, flag: u8)`
//!
//! Whichever DLL registers a group first allocates a process-owned [`SkinMtxTable`] and one
//! position-independent x64 dispatcher stub per group, patching each callsite `E8 rel32` ONCE
//! (and chaining cleanly over a foreign `E8` hook if e.g. an older `bin\dxgi.dll` already patched
//! it). Subsequent DLLs register into free slots without double-patching any callsite.
//!
//! Every slot runs a `before -> orig -> after` sandwich in LIFO order with per-slot atomic
//! `in_flight` reference counting so any DLL can unregister and unload safely while worker
//! threads are skinning.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc,
    VirtualFree, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::callsite::alloc_near;
use crate::pe_iat::{is_committed_executable, safe_read};
use crate::shared::{SKIN_MTX_MIN_STRUCT_SIZE, SharedMapping};
use crate::{HubError, is_process_exiting};

/// Number of shared `skin_mtx_*` hook groups (`Base`, `Lod`, `Mp`, `Ped`).
pub const NUM_SKIN_MTX_GROUPS: usize = 4;
/// Maximum concurrent wrapper subscribers per `skin_mtx_*` group.
pub const MAX_SKIN_MTX_SLOTS: usize = 4;
/// Maximum `E8 rel32` callsites per `skin_mtx_*` group (`Mp` has 5).
pub const MAX_SKIN_MTX_CALLSITES: usize = 8;

/// Identifies one of the 4 verified GTA VI `1.0.2.1` GPU skinning-matrix upload groups.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SkinMtxGroup {
    /// Base `grmMatrixSet::Update(job: *mut u8)` (`0x04E3334B -> 0x04E333F0`).
    Base = 0,
    /// MetaPed LOD remapped upload `(skel, out_buf, count, remap)` (`0x0534DBA0`).
    Lod = 1,
    /// MetaPed drawable upload `(out_mset, skel, remap, count, is_dq)` (`0x0534D620`).
    Mp = 2,
    /// Per-ped skinning upload `(draw_buf, ped, mode, frame, flag)` (`0x0355B170`).
    Ped = 3,
}

impl SkinMtxGroup {
    /// Returns `true` for groups whose Win64 signature takes a 5th stack argument (`[rsp + 0x28]`).
    #[inline]
    pub const fn has_fifth_arg(self) -> bool {
        matches!(self, Self::Mp | Self::Ped)
    }

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Raw Win64 arguments captured by the process-owned `skin_mtx_*` dispatcher stub and passed to
/// every registered `before` callback.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SkinMtxArgs {
    pub a0: u64,
    pub a1: u64,
    pub a2: u64,
    pub a3: u64,
    pub a4: u64,
    pub group_id: u32,
    pub _pad: u32,
}

impl SkinMtxArgs {
    /// `Base`: `job: *mut u8`.
    #[inline]
    pub const fn base_job(&self) -> *mut u8 {
        self.a0 as *mut u8
    }

    /// `Lod`: `(skel, out_buf, count, remap)`.
    #[inline]
    pub const fn lod_skel(&self) -> u64 {
        self.a0
    }

    /// `Lod`: bone/remap count (`a2 as u32`).
    #[inline]
    pub const fn lod_count(&self) -> u32 {
        self.a2 as u32
    }

    /// `Lod`: pointer to `u16[count]` remap table (`a3`).
    #[inline]
    pub const fn lod_remap(&self) -> u64 {
        self.a3
    }

    /// `Mp`: `(out_mset, skel, remap, count, is_dq)`.
    #[inline]
    pub const fn mp_skel(&self) -> u64 {
        self.a1
    }

    /// `Mp`: pointer to `u16[count]` remap table (`a2`).
    #[inline]
    pub const fn mp_remap(&self) -> u64 {
        self.a2
    }

    /// `Mp`: bone/remap count (`a3 as u32`).
    #[inline]
    pub const fn mp_count(&self) -> u32 {
        self.a3 as u32
    }

    /// `Mp`: `is_dq != 0` selects Dual-Quaternion+Scale path; `false` selects 3x4 matrix path.
    #[inline]
    pub const fn mp_is_dq(&self) -> bool {
        (self.a4 & 0xFF) != 0
    }

    /// `Ped`: `(draw_buf, ped, mode, frame, flag)`.
    #[inline]
    pub const fn ped_ptr(&self) -> u64 {
        self.a1
    }
}

/// Called BEFORE the original `skin_mtx_*` target executes.
///
/// Return `0` if this call did not modify skeleton memory (HookHub will skip `after`).
/// Return any non-zero opaque token to have `after(token, user_data)` invoked immediately
/// after the original target returns (in reverse LIFO slot order).
pub type SkinMtxBeforeFn =
    unsafe extern "system" fn(args: *const SkinMtxArgs, user_data: usize) -> usize;

/// Called AFTER the original `skin_mtx_*` target returns (only when `before` returned a
/// non-zero `token`), to restore skeleton memory and release any per-skeleton spinlock.
pub type SkinMtxAfterFn = unsafe extern "system" fn(token: usize, user_data: usize);

/// Wrapper callbacks registered by a DLL on one [`SkinMtxGroup`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SkinMtxCallbacks {
    pub before: SkinMtxBeforeFn,
    pub after: Option<SkinMtxAfterFn>,
    pub user_data: usize,
}

/// Callsite specification for installing/attaching to one [`SkinMtxGroup`].
#[derive(Clone, Copy, Debug)]
pub struct SkinMtxGroupSpec<'a> {
    pub group: SkinMtxGroup,
    pub callsites: &'a [usize],
    pub expected_orig_target: usize,
    /// Allow chaining if an external mod (e.g. older `bin\dxgi.dll`) already patched `E8 rel32`
    /// to committed executable memory.
    pub allow_foreign_e8_chain: bool,
}

/// 32-byte lock-free subscriber slot walked directly by the process-owned x64 dispatcher stub.
#[repr(C)]
pub struct SkinMtxSlot {
    pub before_fn: AtomicUsize,
    pub after_fn: AtomicUsize,
    pub user_data: AtomicUsize,
    pub in_flight: AtomicU32,
    pub active: AtomicU32,
}

/// Process-owned shared state for one `skin_mtx_*` group.
#[repr(C)]
pub struct SkinMtxGroupHub {
    pub orig_target: AtomicUsize,
    pub chained_target: AtomicUsize,
    pub stub_mem: AtomicUsize,
    pub active_count: AtomicU32,
    pub installed: AtomicU32,
    pub callsite_count: AtomicU32,
    pub _pad: u32,
    pub slots: [SkinMtxSlot; MAX_SKIN_MTX_SLOTS],
    pub callsites: [AtomicUsize; MAX_SKIN_MTX_CALLSITES],
}

/// Process-owned table allocated once in `VirtualAlloc(PAGE_READWRITE)` and published into
/// `HubShared::skin_mtx_table`.
#[repr(C)]
pub struct SkinMtxTable {
    pub groups: [SkinMtxGroupHub; NUM_SKIN_MTX_GROUPS],
}

// Compile-time ABI offset checks matching the hand-assembled x64 dispatcher stub below.
const _: () = {
    assert!(std::mem::size_of::<SkinMtxSlot>() == 0x20);
    assert!(std::mem::offset_of!(SkinMtxSlot, before_fn) == 0x00);
    assert!(std::mem::offset_of!(SkinMtxSlot, after_fn) == 0x08);
    assert!(std::mem::offset_of!(SkinMtxSlot, user_data) == 0x10);
    assert!(std::mem::offset_of!(SkinMtxSlot, in_flight) == 0x18);
    assert!(std::mem::offset_of!(SkinMtxSlot, active) == 0x1C);

    assert!(std::mem::offset_of!(SkinMtxGroupHub, orig_target) == 0x00);
    assert!(std::mem::offset_of!(SkinMtxGroupHub, chained_target) == 0x08);
    assert!(std::mem::offset_of!(SkinMtxGroupHub, stub_mem) == 0x10);
    assert!(std::mem::offset_of!(SkinMtxGroupHub, active_count) == 0x18);
    assert!(std::mem::offset_of!(SkinMtxGroupHub, installed) == 0x1C);
    assert!(std::mem::offset_of!(SkinMtxGroupHub, slots) == 0x28);

    assert!(std::mem::size_of::<SkinMtxArgs>() == 0x30);
    assert!(std::mem::offset_of!(SkinMtxArgs, a0) == 0x00);
    assert!(std::mem::offset_of!(SkinMtxArgs, a1) == 0x08);
    assert!(std::mem::offset_of!(SkinMtxArgs, a2) == 0x10);
    assert!(std::mem::offset_of!(SkinMtxArgs, a3) == 0x18);
    assert!(std::mem::offset_of!(SkinMtxArgs, a4) == 0x20);
    assert!(std::mem::offset_of!(SkinMtxArgs, group_id) == 0x28);

    assert!(std::mem::size_of::<SkinMtxTable>() <= 4096);
};

#[inline]
pub(crate) fn has_table(mapping: &SharedMapping) -> bool {
    (mapping.shared().struct_size as usize) >= SKIN_MTX_MIN_STRUCT_SIZE
}

/// Ensures the process-owned `SkinMtxTable` exists and returns a reference to it.
/// Caller MUST hold `mapping.lock()`.
fn ensure_table_locked(mapping: &SharedMapping) -> Result<&'static SkinMtxTable, HubError> {
    if !has_table(mapping) {
        return Err(HubError::AbiMismatch {
            found_major: mapping.shared().abi_major,
            expected_major: crate::HUB_ABI_MAJOR,
        });
    }
    let existing = mapping.shared().skin_mtx_table.load(Ordering::Acquire);
    if existing != 0 {
        return Ok(unsafe { &*(existing as *const SkinMtxTable) });
    }
    let mem = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            4096,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if mem.is_null() {
        return Err(HubError::NearStubAllocFailed);
    }
    // `VirtualAlloc` returns zero-initialized memory, which is valid for all atomic fields.
    mapping
        .shared()
        .skin_mtx_table
        .store(mem as usize, Ordering::Release);
    Ok(unsafe { &*(mem as *const SkinMtxTable) })
}

#[inline]
pub(crate) fn get_table(mapping: &SharedMapping) -> Option<&'static SkinMtxTable> {
    if !has_table(mapping) {
        return None;
    }
    let ptr = mapping.shared().skin_mtx_table.load(Ordering::Acquire);
    (ptr != 0).then(|| unsafe { &*(ptr as *const SkinMtxTable) })
}

/// Emits the position-independent x64 `skin_mtx_*` wrapper dispatcher directly into process-owned
/// `VirtualAlloc` RWX memory (`dst`). Never references any DLL-owned code address.
///
/// Supports Win64 functions with up to 5 integer/pointer arguments (`rcx, rdx, r8, r9, [rsp+0x28]`),
/// preserving 16-byte stack alignment and all callee-saved registers, with:
/// - 2-instruction tail-jump fast path when `active_count == 0`;
/// - LIFO `before -> chained_target -> after` dispatch across up to 4 concurrent DLL slots;
/// - per-slot atomic `in_flight` reference counting spanning the entire sandwich.
pub(crate) fn write_skin_mtx_stub(
    dst: *mut u8,
    group_ptr: usize,
    group_id: u32,
    has_5th_arg: bool,
) -> usize {
    let mut code = Vec::with_capacity(256);

    // Fast path: if `group.active_count == 0`, tail-jump straight to `chained_target`.
    code.extend_from_slice(&[0x48, 0xB8]); // mov rax, group_ptr
    code.extend_from_slice(&(group_ptr as u64).to_le_bytes());
    code.extend_from_slice(&[0x83, 0x78, 0x18, 0x00]); // cmp dword ptr [rax + 0x18], 0
    code.push(0x75); // jnz .slow
    let jnz_slow_patch = code.len();
    code.push(0x00);
    code.extend_from_slice(&[0x48, 0x8B, 0x40, 0x08]); // mov rax, qword ptr [rax + 0x08]
    code.extend_from_slice(&[0xFF, 0xE0]); // jmp rax

    // .slow:
    let slow_off = code.len();
    code[jnz_slow_patch] = i8::try_from((slow_off as isize) - ((jnz_slow_patch + 1) as isize))
        .expect("jnz_slow rel8") as u8;

    // Capture caller's 5th argument BEFORE touching rsp (r10 is volatile & not an arg reg).
    if has_5th_arg {
        code.extend_from_slice(&[0x4C, 0x8B, 0x54, 0x24, 0x28]); // mov r10, qword ptr [rsp + 0x28]
    } else {
        code.extend_from_slice(&[0x45, 0x31, 0xD2]); // xor r10d, r10d
    }

    // Prologue: entry rsp % 16 == 8; 5 pushes (40 B) -> 0; sub rsp, 0x90 -> 0.
    code.push(0x53); // push rbx
    code.push(0x56); // push rsi
    code.push(0x57); // push rdi
    code.extend_from_slice(&[0x41, 0x54]); // push r12
    code.extend_from_slice(&[0x41, 0x55]); // push r13
    code.extend_from_slice(&[0x48, 0x81, 0xEC, 0x90, 0x00, 0x00, 0x00]); // sub rsp, 0x90

    // r12 = group_ptr (still in rax)
    code.extend_from_slice(&[0x49, 0x89, 0xC4]); // mov r12, rax

    // Populate SkinMtxArgs at [rsp + 0x30..0x60].
    code.extend_from_slice(&[0x48, 0x89, 0x4C, 0x24, 0x30]); // mov [rsp+0x30], rcx
    code.extend_from_slice(&[0x48, 0x89, 0x54, 0x24, 0x38]); // mov [rsp+0x38], rdx
    code.extend_from_slice(&[0x4C, 0x89, 0x44, 0x24, 0x40]); // mov [rsp+0x40], r8
    code.extend_from_slice(&[0x4C, 0x89, 0x4C, 0x24, 0x48]); // mov [rsp+0x48], r9
    code.extend_from_slice(&[0x4C, 0x89, 0x54, 0x24, 0x50]); // mov [rsp+0x50], r10
    code.extend_from_slice(&[0xC7, 0x44, 0x24, 0x58]); // mov dword ptr [rsp+0x58], group_id
    code.extend_from_slice(&group_id.to_le_bytes());
    code.extend_from_slice(&[0xC7, 0x44, 0x24, 0x5C, 0x00, 0x00, 0x00, 0x00]); // _pad = 0

    // r13d = entered_mask = 0
    code.extend_from_slice(&[0x45, 0x31, 0xED]); // xor r13d, r13d

    // Loop 1: call `before_fn` for slots 0..MAX_SKIN_MTX_SLOTS.
    code.extend_from_slice(&[0x49, 0x8D, 0x5C, 0x24, 0x28]); // lea rbx, [r12 + 0x28]
    code.extend_from_slice(&[0x31, 0xF6]); // xor esi, esi

    let b_loop_start = code.len();
    code.extend_from_slice(&[0x8B, 0x43, 0x1C]); // mov eax, dword ptr [rbx + 0x1C] (active)
    code.extend_from_slice(&[0x85, 0xC0]); // test eax, eax
    code.push(0x74); // jz .b_next
    let jz_b_next_patch = code.len();
    code.push(0x00);

    code.extend_from_slice(&[0xF0, 0xFF, 0x43, 0x18]); // lock inc dword ptr [rbx + 0x18] (in_flight)
    code.extend_from_slice(&[0x48, 0x8B, 0x03]); // mov rax, qword ptr [rbx + 0x00] (before_fn)
    code.extend_from_slice(&[0x48, 0x85, 0xC0]); // test rax, rax
    code.push(0x74); // jz .b_dec_only
    let jz_b_dec_patch = code.len();
    code.push(0x00);

    code.extend_from_slice(&[0x41, 0x0F, 0xAB, 0xF5]); // bts r13d, esi
    code.extend_from_slice(&[0x48, 0x8D, 0x4C, 0x24, 0x30]); // lea rcx, [rsp + 0x30]
    code.extend_from_slice(&[0x48, 0x8B, 0x53, 0x10]); // mov rdx, qword ptr [rbx + 0x10] (user_data)
    code.extend_from_slice(&[0xFF, 0xD0]); // call rax
    code.extend_from_slice(&[0x48, 0x89, 0x44, 0xF4, 0x60]); // mov [rsp + rsi*8 + 0x60], rax
    code.push(0xEB); // jmp .b_next
    let jmp_b_next_patch = code.len();
    code.push(0x00);

    let b_dec_only_off = code.len();
    code.extend_from_slice(&[0xF0, 0xFF, 0x4B, 0x18]); // lock dec dword ptr [rbx + 0x18]

    let b_next_off = code.len();
    code.extend_from_slice(&[0x48, 0x83, 0xC3, 0x20]); // add rbx, 0x20
    code.extend_from_slice(&[0xFF, 0xC6]); // inc esi
    code.extend_from_slice(&[0x83, 0xFE, MAX_SKIN_MTX_SLOTS as u8]); // cmp esi, 4
    code.push(0x72); // jb .b_loop
    let jb_b_end = code.len() + 1;
    let rel_b_loop = (b_loop_start as isize) - (jb_b_end as isize);
    code.push(i8::try_from(rel_b_loop).expect("b_loop rel8") as u8);

    // Patch Loop 1 forward jumps.
    code[jz_b_dec_patch] =
        i8::try_from((b_dec_only_off as isize) - ((jz_b_dec_patch + 1) as isize))
            .expect("jz_b_dec rel8") as u8;
    code[jz_b_next_patch] =
        i8::try_from((b_next_off as isize) - ((jz_b_next_patch + 1) as isize))
            .expect("jz_b_next rel8") as u8;
    code[jmp_b_next_patch] =
        i8::try_from((b_next_off as isize) - ((jmp_b_next_patch + 1) as isize))
            .expect("jmp_b_next rel8") as u8;

    // Call `chained_target` with exact original Win64 arguments.
    code.extend_from_slice(&[0x48, 0x8B, 0x4C, 0x24, 0x30]); // mov rcx, [rsp+0x30]
    code.extend_from_slice(&[0x48, 0x8B, 0x54, 0x24, 0x38]); // mov rdx, [rsp+0x38]
    code.extend_from_slice(&[0x4C, 0x8B, 0x44, 0x24, 0x40]); // mov r8,  [rsp+0x40]
    code.extend_from_slice(&[0x4C, 0x8B, 0x4C, 0x24, 0x48]); // mov r9,  [rsp+0x48]
    if has_5th_arg {
        code.extend_from_slice(&[0x48, 0x8B, 0x44, 0x24, 0x50]); // mov rax, [rsp+0x50]
        code.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp+0x20], rax
    }
    code.extend_from_slice(&[0x49, 0x8B, 0x44, 0x24, 0x08]); // mov rax, [r12 + 0x08] (chained_target)
    code.extend_from_slice(&[0xFF, 0xD0]); // call rax

    // Loop 2: call `after_fn` in reverse LIFO order (`3, 2, 1, 0`) and decrement `in_flight`.
    let last_slot_idx = (MAX_SKIN_MTX_SLOTS - 1) as u32;
    let last_slot_off = (0x28 + (MAX_SKIN_MTX_SLOTS - 1) * 0x20) as u32;
    code.push(0xBE); // mov esi, 3
    code.extend_from_slice(&last_slot_idx.to_le_bytes());
    code.extend_from_slice(&[0x49, 0x8D, 0x9C, 0x24]); // lea rbx, [r12 + disp32]
    code.extend_from_slice(&last_slot_off.to_le_bytes());

    let a_loop_start = code.len();
    code.extend_from_slice(&[0x41, 0x0F, 0xA3, 0xF5]); // bt r13d, esi
    code.push(0x73); // jnc .a_next
    let jnc_a_next_patch = code.len();
    code.push(0x00);

    code.extend_from_slice(&[0x48, 0x8B, 0x4C, 0xF4, 0x60]); // mov rcx, [rsp + rsi*8 + 0x60] (token)
    code.extend_from_slice(&[0x48, 0x85, 0xC9]); // test rcx, rcx
    code.push(0x74); // jz .a_dec
    let jz_a_dec1_patch = code.len();
    code.push(0x00);

    code.extend_from_slice(&[0x48, 0x8B, 0x43, 0x08]); // mov rax, qword ptr [rbx + 0x08] (after_fn)
    code.extend_from_slice(&[0x48, 0x85, 0xC0]); // test rax, rax
    code.push(0x74); // jz .a_dec
    let jz_a_dec2_patch = code.len();
    code.push(0x00);

    code.extend_from_slice(&[0x48, 0x8B, 0x53, 0x10]); // mov rdx, qword ptr [rbx + 0x10] (user_data)
    code.extend_from_slice(&[0xFF, 0xD0]); // call rax

    let a_dec_off = code.len();
    code.extend_from_slice(&[0xF0, 0xFF, 0x4B, 0x18]); // lock dec dword ptr [rbx + 0x18]

    let a_next_off = code.len();
    code.extend_from_slice(&[0x48, 0x83, 0xEB, 0x20]); // sub rbx, 0x20
    code.extend_from_slice(&[0xFF, 0xCE]); // dec esi
    code.push(0x79); // jns .a_loop
    let jns_a_end = code.len() + 1;
    let rel_a_loop = (a_loop_start as isize) - (jns_a_end as isize);
    code.push(i8::try_from(rel_a_loop).expect("a_loop rel8") as u8);

    // Patch Loop 2 forward jumps.
    code[jz_a_dec1_patch] =
        i8::try_from((a_dec_off as isize) - ((jz_a_dec1_patch + 1) as isize))
            .expect("jz_a_dec1 rel8") as u8;
    code[jz_a_dec2_patch] =
        i8::try_from((a_dec_off as isize) - ((jz_a_dec2_patch + 1) as isize))
            .expect("jz_a_dec2 rel8") as u8;
    code[jnc_a_next_patch] =
        i8::try_from((a_next_off as isize) - ((jnc_a_next_patch + 1) as isize))
            .expect("jnc_a_next rel8") as u8;

    // Epilogue.
    code.extend_from_slice(&[0x48, 0x81, 0xC4, 0x90, 0x00, 0x00, 0x00]); // add rsp, 0x90
    code.extend_from_slice(&[0x41, 0x5D]); // pop r13
    code.extend_from_slice(&[0x41, 0x5C]); // pop r12
    code.push(0x5F); // pop rdi
    code.push(0x5E); // pop rsi
    code.push(0x5B); // pop rbx
    code.push(0xC3); // ret

    debug_assert!(code.len() <= 512);
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), dst, code.len());
        let _ = FlushInstructionCache(GetCurrentProcess(), dst.cast(), code.len());
    }
    code.len()
}

/// Writes a 12-byte near tail-jump relay (`mov rax, target; jmp rax`) for callsites further than
/// ±2 GiB from the primary group dispatcher stub (mainly for synthetic test pages).
fn alloc_near_relay(callsite: usize, target: usize) -> Option<usize> {
    let relay = alloc_near(callsite)?;
    let mut code = [0x90u8; 16];
    code[0] = 0x48;
    code[1] = 0xB8;
    code[2..10].copy_from_slice(&(target as u64).to_le_bytes());
    code[10] = 0xFF;
    code[11] = 0xE0;
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), relay, code.len());
        let _ = FlushInstructionCache(GetCurrentProcess(), relay.cast(), code.len());
    }
    Some(relay as usize)
}

fn patch_e8_rel32(callsite: usize, target: usize) -> Result<(), HubError> {
    let rel = (target as isize) - ((callsite + 5) as isize);
    let rel32 = i32::try_from(rel).map_err(|_| HubError::NearStubAllocFailed)?;
    let mut old_prot = 0u32;
    unsafe {
        if VirtualProtect(callsite as *const _, 5, PAGE_EXECUTE_READWRITE, &mut old_prot) == 0 {
            return Err(HubError::VirtualProtectFailed(GetLastError()));
        }
        std::ptr::write_unaligned((callsite + 1) as *mut i32, rel32);
        let mut tmp = 0u32;
        let _ = VirtualProtect(callsite as *const _, 5, old_prot, &mut tmp);
        let _ = FlushInstructionCache(GetCurrentProcess(), callsite as *const _, 5);
    }
    Ok(())
}

/// Validates and installs the shared dispatcher stub across every callsite in `spec` ONCE.
/// If already installed by another DLL in this process, verifies consistency and skips patching
/// (never double-patching any callsite).
fn ensure_group_installed(
    grp: &SkinMtxGroupHub,
    spec: &SkinMtxGroupSpec<'_>,
) -> Result<usize, HubError> {
    if grp.installed.load(Ordering::Acquire) != 0 {
        let existing_orig = grp.orig_target.load(Ordering::Acquire);
        if existing_orig != spec.expected_orig_target {
            return Err(HubError::CallsiteAddressMismatch {
                existing: existing_orig,
                requested: spec.expected_orig_target,
            });
        }
        return Ok(grp.callsite_count.load(Ordering::Acquire) as usize);
    }

    if spec.callsites.is_empty() || spec.callsites.len() > MAX_SKIN_MTX_CALLSITES {
        return Err(HubError::UnreadableCallsite);
    }

    // Validate all callsites first and determine the common chained target.
    let mut validated: Vec<(usize, usize)> = Vec::with_capacity(spec.callsites.len());
    let mut chosen_chained: Option<usize> = None;
    for &cs in spec.callsites {
        if cs == 0 {
            continue;
        }
        let opcode = safe_read::<u8>(cs).ok_or(HubError::UnreadableCallsite)?;
        if opcode == 0xE9 {
            return Err(HubError::ForeignInlineDetour(0xE9));
        }
        if opcode == 0xFF && safe_read::<u8>(cs + 1) == Some(0x25) {
            return Err(HubError::ForeignInlineDetour(0xFF));
        }
        if opcode != 0xE8 {
            return Err(HubError::InvalidCallsiteOpcode(opcode));
        }
        let orig_rel32 = safe_read::<i32>(cs + 1).ok_or(HubError::UnreadableCallsite)?;
        let actual = ((cs + 5) as isize).wrapping_add(orig_rel32 as isize) as usize;
        let target_for_cs = if actual == spec.expected_orig_target {
            spec.expected_orig_target
        } else if spec.allow_foreign_e8_chain && is_committed_executable(actual) {
            tracing::warn!(
                group = ?spec.group,
                callsite = format_args!("{cs:#x}"),
                expected = format_args!("{:#x}", spec.expected_orig_target),
                foreign_target = format_args!("{actual:#x}"),
                "HookHub: chaining skin_mtx over foreign E8 hook"
            );
            actual
        } else {
            return Err(HubError::CallsiteTargetMismatch {
                expected: spec.expected_orig_target,
                actual,
            });
        };
        if let Some(prev) = chosen_chained {
            // If one callsite was hooked by a foreign DLL (e.g. partial hook) and another wasn't,
            // prefer the foreign target so it stays in the chain.
            if prev == spec.expected_orig_target && target_for_cs != spec.expected_orig_target {
                chosen_chained = Some(target_for_cs);
            }
        } else {
            chosen_chained = Some(target_for_cs);
        }
        validated.push((cs, target_for_cs));
    }

    if validated.is_empty() {
        return Err(HubError::UnreadableCallsite);
    }

    let chained_target = chosen_chained.unwrap_or(spec.expected_orig_target);
    let first_cs = validated[0].0;
    let stub_mem = alloc_near(first_cs).ok_or(HubError::NearStubAllocFailed)?;

    let group_ptr = grp as *const SkinMtxGroupHub as usize;
    write_skin_mtx_stub(
        stub_mem,
        group_ptr,
        spec.group as u32,
        spec.group.has_fifth_arg(),
    );

    // Publish group metadata BEFORE patching any callsite.
    grp.orig_target
        .store(spec.expected_orig_target, Ordering::Release);
    grp.chained_target.store(chained_target, Ordering::Release);
    grp.stub_mem.store(stub_mem as usize, Ordering::Release);

    let mut patched_count = 0usize;
    for (idx, &(cs, _)) in validated.iter().enumerate() {
        let jump_target = {
            let rel = (stub_mem as isize) - ((cs + 5) as isize);
            if i32::try_from(rel).is_ok() {
                stub_mem as usize
            } else {
                match alloc_near_relay(cs, stub_mem as usize) {
                    Some(r) => r,
                    None => {
                        if patched_count == 0 {
                            grp.orig_target.store(0, Ordering::Release);
                            grp.chained_target.store(0, Ordering::Release);
                            grp.stub_mem.store(0, Ordering::Release);
                            unsafe {
                                let _ = VirtualFree(stub_mem.cast(), 0, MEM_RELEASE);
                            }
                            return Err(HubError::NearStubAllocFailed);
                        }
                        continue;
                    }
                }
            }
        };
        match patch_e8_rel32(cs, jump_target) {
            Ok(()) => {
                grp.callsites[idx].store(cs, Ordering::Release);
                patched_count += 1;
            }
            Err(e) if patched_count == 0 => {
                grp.orig_target.store(0, Ordering::Release);
                grp.chained_target.store(0, Ordering::Release);
                grp.stub_mem.store(0, Ordering::Release);
                unsafe {
                    let _ = VirtualFree(stub_mem.cast(), 0, MEM_RELEASE);
                }
                return Err(e);
            }
            Err(_) => {}
        }
    }

    grp.callsite_count
        .store(patched_count as u32, Ordering::Release);
    grp.installed.store(1, Ordering::Release);
    Ok(patched_count)
}

/// Registers a `skin_mtx_*` wrapper slot on `spec.group`, installing the shared dispatcher stub
/// once if needed. Returns `(slot_idx, patched_callsites_count)`.
pub(crate) fn register_slot(
    mapping: &SharedMapping,
    spec: &SkinMtxGroupSpec<'_>,
    cbs: SkinMtxCallbacks,
) -> Result<(usize, usize), HubError> {
    let _guard = mapping.lock();
    let table = ensure_table_locked(mapping)?;
    let grp = &table.groups[spec.group.index()];
    let count = ensure_group_installed(grp, spec)?;

    for idx in 0..MAX_SKIN_MTX_SLOTS {
        let slot = &grp.slots[idx];
        if slot.active.load(Ordering::Acquire) == 0
            && slot.in_flight.load(Ordering::Acquire) == 0
            && slot.before_fn.load(Ordering::Acquire) == 0
        {
            slot.user_data.store(cbs.user_data, Ordering::Release);
            slot.after_fn.store(
                cbs.after.map_or(0, |f| f as *const () as usize),
                Ordering::Release,
            );
            slot.before_fn
                .store(cbs.before as *const () as usize, Ordering::Release);
            slot.active.store(1, Ordering::Release);
            grp.active_count.fetch_add(1, Ordering::AcqRel);
            return Ok((idx, count));
        }
    }

    Err(HubError::SlotsFull)
}

/// Unregisters slot `slot_idx` on `group`, draining `in_flight == 0` BEFORE clearing `after_fn`
/// so any thread already between `before` and `after` completes its restore cleanly.
pub(crate) fn unregister_slot(mapping: &SharedMapping, group: SkinMtxGroup, slot_idx: usize) {
    if slot_idx >= MAX_SKIN_MTX_SLOTS {
        return;
    }
    let Some(table) = get_table(mapping) else {
        return;
    };
    let grp = &table.groups[group.index()];
    let slot = &grp.slots[slot_idx];

    // Stop new invocations immediately; keep `after_fn` intact until `in_flight == 0`!
    let was_active = slot.active.swap(0, Ordering::AcqRel);
    slot.before_fn.store(0, Ordering::Release);
    if was_active != 0 {
        grp.active_count.fetch_sub(1, Ordering::AcqRel);
    }

    if !is_process_exiting() {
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

    slot.after_fn.store(0, Ordering::Release);
    slot.user_data.store(0, Ordering::Release);
}
