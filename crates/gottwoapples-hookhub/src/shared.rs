// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-process named pagefile mapping (`Local\GotTwoApples_HookHub_v1_<pid>`) and
//! `#[repr(C)]` shared state layout for `gottwoapples-hookhub`.

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ALREADY_EXISTS, GetLastError,
    HANDLE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, INFINITE, ReleaseMutex, WaitForSingleObject,
};

use crate::HubError;

/// `"G2AHUB01"` in ASCII big-endian hex.
pub const HUB_MAGIC: u64 = 0x4732_4148_5542_3031;
pub const HUB_ABI_MAJOR: u32 = 1;
pub const HUB_ABI_MINOR: u32 = 2;

/// Mapping size: a single 4 KiB pagefile-backed page.
pub const HUB_MAPPING_SIZE: usize = 4096;

/// Number of shared game-tick callsites (`MainTick`, `PauseSafeTick`, `CamUpdate`).
pub const NUM_CALLSITES: usize = 3;
/// Number of callback slots per callsite (4 priority buckets × 4 slots).
pub const MAX_CALLSITE_SLOTS: usize = 16;
/// Number of Present subscriber slots.
pub const MAX_PRESENT_SLOTS: usize = 8;
/// Number of InputFilter subscriber slots.
pub const MAX_INPUT_SLOTS: usize = 8;
/// Number of protected entity pointer slots shared across DLLs (ABI v1.1+).
pub const MAX_PROTECTED_ENTITIES: usize = 128;

/// `init_state` values in [`HubShared`].
pub const INIT_FRESH: u32 = 0;
pub const INIT_IN_PROGRESS: u32 = 1;
pub const INIT_READY: u32 = 2;

/// 32-byte lock-free callback slot walked directly by the process-owned x64 callsite stub.
///
/// Field offsets are part of the x64 stub ABI and checked at compile time:
/// - `+0x00`: `fn_ptr`
/// - `+0x08`: `user_data`
/// - `+0x10`: `in_flight`
/// - `+0x14`: `priority`
/// - `+0x18`: `active`
#[repr(C)]
pub struct CallbackSlot {
    pub fn_ptr: AtomicUsize,
    pub user_data: AtomicUsize,
    pub in_flight: AtomicU32,
    pub priority: AtomicI32,
    pub active: AtomicU32,
    pub _pad: u32,
}

/// Shared state for one `E8 rel32` game-tick callsite.
#[repr(C)]
pub struct CallsiteHub {
    pub callsite_addr: AtomicUsize,
    pub orig_target: AtomicUsize,
    pub chained_target: AtomicUsize,
    pub stub_mem: AtomicUsize,
    pub installed: AtomicU32,
    pub active_tick_tid: AtomicU32,
    pub slots: [CallbackSlot; MAX_CALLSITE_SLOTS],
}

/// Shared subscriber slot for DXGI `Present` / `ResizeBuffers`.
#[repr(C)]
pub struct PresentSlot {
    pub record_fn: AtomicUsize,
    pub on_frame_fn: AtomicUsize,
    pub on_resize_fn: AtomicUsize,
    /// Pointer to subscriber's `AtomicBool` (0 = unconditional draw).
    pub wants_draw_ptr: AtomicUsize,
    pub user_data: AtomicUsize,
    pub in_flight: AtomicU32,
    pub priority: AtomicI32,
    pub active: AtomicU32,
    pub _pad: u32,
}

/// Shared state for DXGI `Present` / `ResizeBuffers` ownership and dispatch.
#[repr(C)]
pub struct PresentHub {
    pub host_claimed: AtomicU32,
    pub host_is_dxgi_proxy: AtomicU32,
    pub active_swapchain: AtomicUsize,
    pub active_hwnd: AtomicUsize,
    pub active_present_tid: AtomicU32,
    pub _pad: u32,
    pub slots: [PresentSlot; MAX_PRESENT_SLOTS],
}

/// Shared subscriber slot for keyboard/WndProc/XInput/HID/larp_hold arbitration.
#[repr(C)]
pub struct InputFilterSlot {
    /// `*const InputSuppressState` (must remain valid until unregistered).
    pub state_ptr: AtomicUsize,
    pub blocks_vk_fn: AtomicUsize,
    pub blocks_char_fn: AtomicUsize,
    pub mouse_wheel_fn: AtomicUsize,
    pub xinput_mask_fn: AtomicUsize,
    pub hid_flags_fn: AtomicUsize,
    pub user_data: AtomicUsize,
    pub in_flight: AtomicU32,
    pub active: AtomicU32,
}

/// Shared state for input suppression and `LARP_TRAINER=1` (`0x5A52_4F58_0000`) arbitration.
#[repr(C)]
pub struct InputHub {
    pub iat_installed: AtomicU32,
    pub wndproc_installed: AtomicU32,
    pub wndproc_hwnd: AtomicUsize,
    /// Diagnostic bitmask of registered slots currently asserting `hold_larp_pad`.
    pub larp_hold_mask: AtomicU64,
    pub larp_found: AtomicU32,
    pub larp_holding: AtomicU32,
    pub larp_last_probe_ms: AtomicU64,
    pub larp_release_until_ms: AtomicU64,
    pub larp_tick_lock: AtomicU32,
    pub _pad: u32,
    pub slots: [InputFilterSlot; MAX_INPUT_SLOTS],
}

/// Shared lock-free (seqlock) table of entity pointers protected from menu clear/destroy loops
/// (e.g. GotTwoApples MP remote player and vehicle copies).
///
/// Added in HookHub ABI v1.1 (`struct_size` grows while remaining inside the single 4 KiB
/// [`HUB_MAPPING_SIZE`] page so v1.0 and v1.1 DLLs remain mutually ABI-compatible).
#[repr(C)]
pub struct ProtectedEntitiesHub {
    /// Seqlock counter: even = stable, odd = writer updating table.
    pub seq: AtomicU32,
    /// Number of valid entries in `entities[..count]` (`<= MAX_PROTECTED_ENTITIES`).
    pub count: AtomicU32,
    /// Monotonic generation counter incremented on every publish/clear.
    pub generation: AtomicU64,
    /// Protected entity pointers (`0` entries ignored).
    pub entities: [AtomicU64; MAX_PROTECTED_ENTITIES],
}

/// The single 4 KiB `#[repr(C)]` page mapped into every participating GotTwoApples DLL.
#[repr(C)]
pub struct HubShared {
    pub magic: u64,
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
    pub init_state: AtomicU32,
    pub title_image_base: AtomicU64,
    pub callsites: [CallsiteHub; NUM_CALLSITES],
    pub present: PresentHub,
    pub input: InputHub,
    pub protected_entities: ProtectedEntitiesHub,
    /// Process-owned `*mut SkinMtxTable` allocated on demand for shared `skin_mtx_*` chaining
    /// (ABI v1.2+, `0` until the first DLL registers a `skin_mtx` wrapper).
    pub skin_mtx_table: AtomicUsize,
}

/// Minimum `HubShared::struct_size` required for `protected_entities` to be present (ABI v1.1+).
pub const PROTECTED_ENTITIES_MIN_STRUCT_SIZE: usize =
    std::mem::offset_of!(HubShared, protected_entities)
        + std::mem::size_of::<ProtectedEntitiesHub>();

/// Minimum `HubShared::struct_size` required for `skin_mtx_table` to be present (ABI v1.2+).
pub const SKIN_MTX_MIN_STRUCT_SIZE: usize =
    std::mem::offset_of!(HubShared, skin_mtx_table) + std::mem::size_of::<AtomicUsize>();

// Compile-time ABI layout assertions (exact x64 stub offsets + 4 KiB page fit).
const _: () = {
    assert!(std::mem::size_of::<CallbackSlot>() == 32);
    assert!(std::mem::offset_of!(CallbackSlot, fn_ptr) == 0x00);
    assert!(std::mem::offset_of!(CallbackSlot, user_data) == 0x08);
    assert!(std::mem::offset_of!(CallbackSlot, in_flight) == 0x10);
    assert!(std::mem::offset_of!(CallbackSlot, priority) == 0x14);
    assert!(std::mem::offset_of!(CallbackSlot, active) == 0x18);
    assert!(
        std::mem::offset_of!(HubShared, protected_entities)
            >= std::mem::offset_of!(HubShared, input) + std::mem::size_of::<InputHub>()
    );
    assert!(PROTECTED_ENTITIES_MIN_STRUCT_SIZE <= HUB_MAPPING_SIZE);
    assert!(SKIN_MTX_MIN_STRUCT_SIZE <= HUB_MAPPING_SIZE);
    assert!(std::mem::size_of::<HubShared>() <= HUB_MAPPING_SIZE);
};

/// Formats the canonical per-process mapping name: `Local\GotTwoApples_HookHub_v1_<pid>`.
pub fn default_mapping_name(pid: u32) -> String {
    format!("Local\\GotTwoApples_HookHub_v{HUB_ABI_MAJOR}_{pid}")
}

/// Formats the canonical per-process init/registration mutex name: `Local\GotTwoApples_HookHub_Init_<pid>`.
pub fn default_mutex_name(pid: u32) -> String {
    format!("Local\\GotTwoApples_HookHub_Init_{pid}")
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// RAII guard for the cross-DLL named Win32 mutex.
pub(crate) struct MutexGuard {
    handle: HANDLE,
}

impl MutexGuard {
    pub(crate) fn lock(handle: HANDLE) -> Self {
        if !handle.is_null() {
            // SAFETY: `handle` is a valid Win32 mutex handle for the lifetime of `HookHub`.
            let wait = unsafe { WaitForSingleObject(handle, INFINITE) };
            debug_assert!(wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED);
        }
        Self { handle }
    }
}

impl Drop for MutexGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: releasing mutex acquired in `Self::lock`.
            unsafe {
                let _ = ReleaseMutex(self.handle);
            }
        }
    }
}

/// Holds OS handles and the mapped `*mut HubShared` view.
pub(crate) struct SharedMapping {
    pub(crate) mapping_handle: HANDLE,
    pub(crate) mutex_handle: HANDLE,
    pub(crate) ptr: *mut HubShared,
    /// When true, `Drop` unmaps and closes handles (used by isolated unit tests).
    /// For the real process-wide hub (`attach_or_create`), the view is pinned for process life
    /// so process-owned x64 callsite stubs can never fault even if every DLL unloads.
    pub(crate) owned_for_test: bool,
}

// SAFETY: All interior mutation of `*mut HubShared` uses atomics or the cross-DLL named mutex.
unsafe impl Send for SharedMapping {}
unsafe impl Sync for SharedMapping {}

impl Drop for SharedMapping {
    fn drop(&mut self) {
        if !self.owned_for_test {
            return;
        }
        unsafe {
            if !self.ptr.is_null() {
                let _ = UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.ptr.cast::<c_void>(),
                });
            }
            if !self.mapping_handle.is_null() {
                let _ = CloseHandle(self.mapping_handle);
            }
            if !self.mutex_handle.is_null() {
                let _ = CloseHandle(self.mutex_handle);
            }
        }
    }
}

impl SharedMapping {
    /// Opens or atomically creates a named pagefile-backed `HubShared` mapping.
    ///
    /// When `pin_for_process_lifetime` is `true`, the first creator duplicates the section handle
    /// and leaks one pinned reference so `HubShared` stays mapped even if every DLL unloads
    /// (guaranteeing process-owned callsite stubs never dereference unmapped memory).
    pub(crate) fn open_or_create(
        mapping_name: &str,
        mutex_name: &str,
        pin_for_process_lifetime: bool,
    ) -> Result<Self, HubError> {
        let mutex_w = to_wide_null(mutex_name);
        // SAFETY: valid NUL-terminated UTF-16 string; no security descriptor.
        let mutex_handle = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_w.as_ptr()) };
        if mutex_handle.is_null() {
            let err = unsafe { GetLastError() };
            return Err(HubError::MappingCreateFailed(err));
        }

        let _lock = MutexGuard::lock(mutex_handle);

        let map_w = to_wide_null(mapping_name);
        // SAFETY: pagefile-backed mapping of `HUB_MAPPING_SIZE` bytes with `PAGE_READWRITE`.
        let mapping_handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                HUB_MAPPING_SIZE as u32,
                map_w.as_ptr(),
            )
        };
        if mapping_handle.is_null() {
            let err = unsafe { GetLastError() };
            drop(_lock);
            unsafe {
                let _ = CloseHandle(mutex_handle);
            }
            return Err(HubError::MappingCreateFailed(err));
        }
        let already_existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;

        let view = unsafe { MapViewOfFile(mapping_handle, FILE_MAP_ALL_ACCESS, 0, 0, HUB_MAPPING_SIZE) };
        if view.Value.is_null() {
            let err = unsafe { GetLastError() };
            drop(_lock);
            unsafe {
                let _ = CloseHandle(mapping_handle);
                let _ = CloseHandle(mutex_handle);
            }
            return Err(HubError::MappingCreateFailed(err));
        }

        let ptr = view.Value.cast::<HubShared>();

        // Validate or initialize the shared header while holding the cross-DLL init mutex.
        let state = unsafe { (*ptr).init_state.load(Ordering::Acquire) };
        if !already_existed || state == INIT_FRESH {
            // Fresh zero-filled pagefile page: stamp header and transition to READY.
            unsafe {
                (*ptr).init_state.store(INIT_IN_PROGRESS, Ordering::Release);
                (*ptr).magic = HUB_MAGIC;
                (*ptr).abi_major = HUB_ABI_MAJOR;
                (*ptr).abi_minor = HUB_ABI_MINOR;
                (*ptr).struct_size = std::mem::size_of::<HubShared>() as u32;
                (*ptr).init_state.store(INIT_READY, Ordering::Release);
            }
            if pin_for_process_lifetime {
                // Keep one pinned section handle + view open for process life so callsite stubs
                // in process-owned VirtualAlloc memory never dereference an unmapped page even if
                // the first DLL (or all DLLs) dynamically unload.
                let mut dup: HANDLE = std::ptr::null_mut();
                let proc = unsafe { GetCurrentProcess() };
                let ok = unsafe {
                    DuplicateHandle(
                        proc,
                        mapping_handle,
                        proc,
                        &mut dup,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    ) != 0
                };
                if ok && !dup.is_null() {
                    let _pinned_view = unsafe {
                        MapViewOfFile(dup, FILE_MAP_ALL_ACCESS, 0, 0, HUB_MAPPING_SIZE)
                    };
                    // Intentionally leaked for process lifetime.
                }
            }
        } else {
            // Existing mapping: validate magic, major ABI version, and struct size.
            let found_magic = unsafe { (*ptr).magic };
            let found_major = unsafe { (*ptr).abi_major };
            let found_size = unsafe { (*ptr).struct_size };
            if found_magic != HUB_MAGIC || found_major != HUB_ABI_MAJOR {
                drop(_lock);
                unsafe {
                    let _ = UnmapViewOfFile(view);
                    let _ = CloseHandle(mapping_handle);
                    let _ = CloseHandle(mutex_handle);
                }
                return Err(HubError::AbiMismatch {
                    found_major,
                    expected_major: HUB_ABI_MAJOR,
                });
            }
            if (found_size as usize) < std::mem::offset_of!(HubShared, title_image_base) + 8
                || (found_size as usize) > HUB_MAPPING_SIZE
            {
                drop(_lock);
                unsafe {
                    let _ = UnmapViewOfFile(view);
                    let _ = CloseHandle(mapping_handle);
                    let _ = CloseHandle(mutex_handle);
                }
                return Err(HubError::AbiMismatch {
                    found_major,
                    expected_major: HUB_ABI_MAJOR,
                });
            }
        }

        Ok(Self {
            mapping_handle,
            mutex_handle,
            ptr,
            owned_for_test: !pin_for_process_lifetime,
        })
    }

    #[inline]
    pub(crate) fn shared(&self) -> &HubShared {
        // SAFETY: `self.ptr` points to a valid initialized `HubShared` for the lifetime of `self`.
        unsafe { &*self.ptr }
    }

    #[inline]
    pub(crate) fn lock(&self) -> MutexGuard {
        MutexGuard::lock(self.mutex_handle)
    }
}
