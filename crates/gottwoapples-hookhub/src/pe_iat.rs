// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe memory reading, PE32+ Import Address Table (IAT) walking/patching,
//! and DLL pinning helpers shared across `hookhub` subsystems.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_READWRITE, VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ImageImportDescriptor {
    pub original_first_thunk: u32,
    pub time_date_stamp: u32,
    pub forwarder_chain: u32,
    pub name: u32,
    pub first_thunk: u32,
}

/// Kernel-guarded copy of `T` from `addr` via `ReadProcessMemory(GetCurrentProcess(), ...)`.
/// Never raises an access violation on unmapped or guard pages.
pub fn safe_read<T: Copy>(addr: usize) -> Option<T> {
    if addr < 0x10000 {
        return None;
    }
    let mut val = std::mem::MaybeUninit::<T>::uninit();
    let mut read = 0usize;
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            addr as *const c_void,
            val.as_mut_ptr().cast::<c_void>(),
            std::mem::size_of::<T>(),
            &mut read,
        ) != 0
    };
    if ok && read == std::mem::size_of::<T>() {
        Some(unsafe { val.assume_init() })
    } else {
        None
    }
}

/// Returns `true` if `addr` points into committed executable memory (`PAGE_EXECUTE*`).
pub fn is_committed_executable(addr: usize) -> bool {
    if addr < 0x10000 {
        return false;
    }
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    let n = unsafe {
        VirtualQuery(
            addr as *const c_void,
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if n == 0 || mbi.State != MEM_COMMIT {
        return false;
    }
    let prot = mbi.Protect & 0xFF;
    matches!(
        prot,
        PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    )
}

/// Pins the DLL containing `addr_in_module` for the lifetime of the process so vtable/IAT hooks
/// installed by that DLL can never point at unmapped code after a dynamic `FreeLibrary`.
pub fn pin_current_module(addr_in_module: *const c_void) -> bool {
    let mut hmod: *mut c_void = std::ptr::null_mut();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            addr_in_module.cast::<u16>(),
            &mut hmod,
        ) != 0
    }
}

pub fn read_pe_cstr(base: usize, rva: usize, image_size: usize, max_len: usize) -> Option<String> {
    if rva == 0 || rva >= image_size {
        return None;
    }
    let limit = max_len.min(image_size - rva);
    let mut bytes = Vec::with_capacity(limit.min(64));
    for i in 0..limit {
        let b = safe_read::<u8>(base.checked_add(rva + i)?)?;
        if b == 0 {
            break;
        }
        bytes.push(b);
    }
    if bytes.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Atomically patches one PE32+ IAT slot (`slot_ptr`), publishing the original function pointer
/// into `orig_slot` *before* writing `hook_fn` so concurrent host threads never observe `0`.
pub fn patch_iat_slot(slot_ptr: *mut usize, hook_fn: usize, orig_slot: &AtomicUsize) -> bool {
    let Some(prev) = safe_read::<usize>(slot_ptr as usize) else {
        return false;
    };
    if prev == 0 || prev == hook_fn {
        return false;
    }
    let _ = orig_slot.compare_exchange(0, prev, Ordering::AcqRel, Ordering::Acquire);

    let mut old_prot = 0u32;
    let ok = unsafe {
        VirtualProtect(
            slot_ptr.cast(),
            std::mem::size_of::<usize>(),
            PAGE_READWRITE,
            &mut old_prot,
        ) != 0
    };
    if !ok {
        return false;
    }
    unsafe {
        AtomicUsize::from_ptr(slot_ptr).store(hook_fn, Ordering::Release);
        let mut tmp = 0u32;
        let _ = VirtualProtect(
            slot_ptr.cast(),
            std::mem::size_of::<usize>(),
            old_prot,
            &mut tmp,
        );
    }
    true
}

/// Describes one resolved import entry encountered while walking a PE32+ module's IAT.
pub enum IatEntryKind<'a> {
    ByName(&'a str),
    ByOrdinal(u16),
    ByResolvedAddr(usize),
}

/// Walks a PE32+ module's Import Address Table with strict bounds checks, invoking `visitor`
/// for every thunk whose DLL basename matches `dll_filter(dll_lower)`.
pub fn walk_pe_iat<F, V>(base: usize, mut dll_filter: F, mut visitor: V)
where
    F: FnMut(&str) -> bool,
    V: FnMut(&str, IatEntryKind<'_>, *mut usize),
{
    if safe_read::<u16>(base) != Some(0x5A4D) {
        return;
    }
    let Some(e_lfanew) = safe_read::<u32>(base + 0x3C) else {
        return;
    };
    if !(0x40..0x10000).contains(&e_lfanew) {
        return;
    }
    let Some(nt) = base.checked_add(e_lfanew as usize) else {
        return;
    };
    if safe_read::<u32>(nt) != Some(0x0000_4550) {
        return;
    }
    let opt = nt + 0x18;
    if safe_read::<u16>(opt) != Some(0x020B) {
        return;
    }
    let Some(size_of_image) = safe_read::<u32>(opt + 0x38).map(|v| v as usize) else {
        return;
    };
    if size_of_image < 0x1000 {
        return;
    }
    let Some(num_dirs) = safe_read::<u32>(opt + 0x6C) else {
        return;
    };
    if num_dirs <= 1 {
        return;
    }
    let Some(import_rva) = safe_read::<u32>(opt + 0x78).map(|v| v as usize) else {
        return;
    };
    const DESC_SIZE: usize = std::mem::size_of::<ImageImportDescriptor>();
    if import_rva == 0 || import_rva + DESC_SIZE > size_of_image {
        return;
    }

    for desc_idx in 0..1024usize {
        let Some(desc_rva) = import_rva.checked_add(desc_idx * DESC_SIZE) else {
            break;
        };
        if desc_rva + DESC_SIZE > size_of_image {
            break;
        }
        let Some(desc) = safe_read::<ImageImportDescriptor>(base + desc_rva) else {
            break;
        };
        if desc.original_first_thunk == 0 && desc.name == 0 && desc.first_thunk == 0 {
            break;
        }
        if desc.name == 0 || desc.first_thunk == 0 {
            continue;
        }
        let Some(dll_raw) = read_pe_cstr(base, desc.name as usize, size_of_image, 256) else {
            continue;
        };
        let dll_base = dll_raw
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&dll_raw)
            .to_ascii_lowercase();
        if !dll_filter(&dll_base) {
            continue;
        }

        let iat_base_rva = desc.first_thunk as usize;
        let ilt_base_rva = desc.original_first_thunk as usize;
        for thunk_idx in 0..8192usize {
            let Some(iat_rva) = iat_base_rva.checked_add(thunk_idx * 8) else {
                break;
            };
            if iat_rva + 8 > size_of_image {
                break;
            }
            let Some(iat_val) = safe_read::<u64>(base + iat_rva) else {
                break;
            };
            if iat_val == 0 {
                break;
            }
            let slot_ptr = (base + iat_rva) as *mut usize;

            if ilt_base_rva != 0 {
                let Some(ilt_rva) = ilt_base_rva.checked_add(thunk_idx * 8) else {
                    break;
                };
                if ilt_rva + 8 > size_of_image {
                    break;
                }
                let Some(ilt_val) = safe_read::<u64>(base + ilt_rva) else {
                    break;
                };
                if ilt_val == 0 {
                    break;
                }
                if (ilt_val & (1u64 << 63)) != 0 {
                    visitor(
                        &dll_base,
                        IatEntryKind::ByOrdinal((ilt_val & 0xFFFF) as u16),
                        slot_ptr,
                    );
                } else {
                    let name_rva = (ilt_val as usize).saturating_add(2);
                    if let Some(fn_name) = read_pe_cstr(base, name_rva, size_of_image, 128) {
                        visitor(&dll_base, IatEntryKind::ByName(&fn_name), slot_ptr);
                    }
                }
            } else {
                visitor(
                    &dll_base,
                    IatEntryKind::ByResolvedAddr(iat_val as usize),
                    slot_ptr,
                );
            }
        }
    }
}
