// SPDX-License-Identifier: GPL-3.0-or-later
//! Standalone DXGI `Present` / `ResizeBuffers` host for when `bin\dxgi.dll` is NOT loaded.
//!
//! Used by `GotTwoApplesMP.dll` (called from its init thread — NEVER inside `DllMain`):
//! 1. Checks `HookHub::our_dxgi_proxy_present()` (`dxgi.dll!MenyooDX12ProxyMarker`). If our
//!    proxy is loaded, defers completely to it.
//! 2. Otherwise claims `present.host_claimed` (`0 -> 1`), pins the calling module via
//!    `GET_MODULE_HANDLE_EX_FLAG_PIN`, and patches the host `.exe`'s PE32+ IAT slots for
//!    `dxgi.dll!CreateDXGIFactory`, `CreateDXGIFactory1`, and `CreateDXGIFactory2`.
//! 3. Intercepts `CreateSwapChain*` on the returned `IDXGIFactory*` to capture the live DIRECT
//!    `ID3D12CommandQueue`, `ID3D12Device`, `IDXGISwapChain3`, and `HWND` (with Streamline
//!    `slGetNativeInterface` unwrap and multi-vtable tear-off hooking).
//! 4. If no swapchain is captured within `late_fallback_timeout` (default 25 s) — e.g. late DLL
//!    injection — falls back to a temporary dummy `D3D12CreateDevice` + `CreateSwapChainForHwnd`
//!    to read and patch the live `IDXGISwapChain3` + `ID3D12CommandQueue::ExecuteCommandLists`
//!    vtables, capturing the live queue + swapchain on the very next Present.
//!
//! IMPORTANT: Resolves `dxgi.dll` and `d3d12.dll` strictly dynamically via `GetProcAddress` so
//! `gottwoapples-hookhub` NEVER creates a static import on `dxgi.dll` (which would cause
//! `proxy/dxgi.dll` to statically import itself!).

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
    D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_STATE_PRESENT,
    D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATES, D3D12_RESOURCE_TRANSITION_BARRIER,
    ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12Device, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_UNSPECIFIED, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_TYPELESS,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R10G10B10A2_TYPELESS, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT_PARAMETERS, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2, IDXGIFactory4,
    IDXGISwapChain1, IDXGISwapChain3,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface};
use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleA, GetModuleHandleW, GetProcAddress, LoadLibraryA,
};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, UnregisterClassW, WNDCLASSW,
    WS_OVERLAPPEDWINDOW,
};

use crate::pe_iat::{IatEntryKind, patch_iat_slot, pin_current_module, walk_pe_iat};
use crate::{HookHub, HubError, PresentFrameCtx};

const NUM_ALLOCS: usize = 4;
const DXGI_PRESENT_TEST_FLAG: u32 = 0x1;

/// Options for [`HookHub::ensure_present_host`].
#[derive(Debug, Clone, Copy)]
pub struct StandaloneHostOptions {
    /// If no swapchain is captured via the host `.exe` DXGI IAT hook within this duration,
    /// run the dummy-swapchain late-injection fallback. Defaults to 25 seconds.
    pub late_fallback_timeout: Option<Duration>,
}

impl Default for StandaloneHostOptions {
    fn default() -> Self {
        Self {
            late_fallback_timeout: Some(Duration::from_secs(25)),
        }
    }
}

/// Result of [`HookHub::ensure_present_host`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentHostMode {
    /// Our `bin\dxgi.dll` proxy (`MenyooDX12ProxyMarker`) is loaded and owns Present.
    DeferredToDxgiProxy,
    /// Another DLL already claimed the Present host role.
    AlreadyHosted,
    /// This DLL claimed the host role and patched `dxgi.dll!CreateDXGIFactory*` in the host IAT.
    StandaloneIatInstalled { hooked_slots: usize },
    /// No `dxgi.dll` factory IAT slots were found; dummy-swapchain late fallback was installed.
    StandaloneLateFallbackInstalled,
}

// Original IAT targets for larp.exe's `dxgi.dll` imports.
static ORIG_CREATE_DXGI_FACTORY: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_DXGI_FACTORY1: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_DXGI_FACTORY2: AtomicUsize = AtomicUsize::new(0);

static SWAPCHAIN_CAPTURED: AtomicBool = AtomicBool::new(false);
static LATE_CAPTURE_ENABLED: AtomicBool = AtomicBool::new(false);
static LATE_FALLBACK_STARTED: AtomicBool = AtomicBool::new(false);
static CAPTURED_LIVE_QUEUE: AtomicUsize = AtomicUsize::new(0);

static FAST_PRESENT_VT: AtomicUsize = AtomicUsize::new(0);
static FAST_PRESENT_FN: AtomicUsize = AtomicUsize::new(0);
static FAST_PRESENT1_VT: AtomicUsize = AtomicUsize::new(0);
static FAST_PRESENT1_FN: AtomicUsize = AtomicUsize::new(0);
static FAST_EXEC_CL_VT: AtomicUsize = AtomicUsize::new(0);
static FAST_EXEC_CL_FN: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static IN_CREATE_SC: Cell<bool> = const { Cell::new(false) };
    static IN_PRESENT: Cell<bool> = const { Cell::new(false) };
}

type CreateDxgiFactoryFn = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
type CreateDxgiFactory2Fn =
    unsafe extern "system" fn(u32, *const GUID, *mut *mut c_void) -> HRESULT;
type D3D12CreateDeviceFn =
    unsafe extern "system" fn(*mut c_void, i32, *const GUID, *mut *mut c_void) -> HRESULT;

type CreateSwapChainFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *mut DXGI_SWAP_CHAIN_DESC,
    *mut *mut c_void,
) -> HRESULT;
type CreateSwapChainForHwndFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    HWND,
    *const DXGI_SWAP_CHAIN_DESC1,
    *const c_void,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;
type CreateSwapChainForCoreWindowFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *const DXGI_SWAP_CHAIN_DESC1,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;
type CreateSwapChainForCompositionFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const DXGI_SWAP_CHAIN_DESC1,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;

type PresentFn = unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT;
type Present1Fn =
    unsafe extern "system" fn(*mut c_void, u32, u32, *const DXGI_PRESENT_PARAMETERS) -> HRESULT;
type ResizeBuffersFn =
    unsafe extern "system" fn(*mut c_void, u32, u32, u32, DXGI_FORMAT, u32) -> HRESULT;
type ResizeBuffers1Fn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    u32,
    u32,
    DXGI_FORMAT,
    u32,
    *const u32,
    *const *mut c_void,
) -> HRESULT;
type ExecuteCommandListsFn = unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void);

#[derive(Default)]
struct StandaloneVtableHooks {
    factory_create_sc: HashMap<usize, usize>,
    factory_create_sc_hwnd: HashMap<usize, usize>,
    factory_create_sc_core: HashMap<usize, usize>,
    factory_create_sc_comp: HashMap<usize, usize>,
    sc_present: HashMap<usize, usize>,
    sc_present1: HashMap<usize, usize>,
    sc_resize: HashMap<usize, usize>,
    sc_resize1: HashMap<usize, usize>,
    queue_exec_cl: HashMap<usize, usize>,
}

static STANDALONE_VTABLE_HOOKS: OnceLock<Mutex<StandaloneVtableHooks>> = OnceLock::new();

fn vtable_hooks() -> &'static Mutex<StandaloneVtableHooks> {
    STANDALONE_VTABLE_HOOKS.get_or_init(|| Mutex::new(StandaloneVtableHooks::default()))
}

struct StandaloneSwapChainCtx {
    hwnd: usize,
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocs: [ID3D12CommandAllocator; NUM_ALLOCS],
    alloc_fence: [u64; NUM_ALLOCS],
    cmd_list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    fence_val: u64,
    fence_event: HANDLE,
    frame_idx: usize,
}

unsafe impl Send for StandaloneSwapChainCtx {}

impl Drop for StandaloneSwapChainCtx {
    fn drop(&mut self) {
        self.wait_idle();
        if !self.fence_event.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.fence_event.0);
            }
        }
    }
}

impl StandaloneSwapChainCtx {
    fn wait_for(&self, target: u64) {
        if target == 0 {
            return;
        }
        unsafe {
            if self.fence.GetCompletedValue() < target {
                if self
                    .fence
                    .SetEventOnCompletion(target, self.fence_event)
                    .is_ok()
                {
                    let _ = WaitForSingleObject(self.fence_event.0, INFINITE);
                }
            }
        }
    }

    fn wait_idle(&self) {
        self.wait_for(self.fence_val);
    }
}

#[derive(Default)]
struct StandaloneSwapChainRegistry {
    ctxs: HashMap<usize, StandaloneSwapChainCtx>,
    aliases: HashMap<usize, usize>,
}

impl StandaloneSwapChainRegistry {
    fn resolve_key(&mut self, sc_raw: *mut c_void) -> Option<usize> {
        let ptr = sc_raw as usize;
        if self.ctxs.contains_key(&ptr) {
            return Some(ptr);
        }
        if let Some(&canon) = self.aliases.get(&ptr)
            && self.ctxs.contains_key(&canon)
        {
            return Some(canon);
        }
        let unk = unsafe { IUnknown::from_raw_borrowed(&sc_raw) }?;
        let canon = unk.cast::<IUnknown>().ok()?.as_raw() as usize;
        if self.ctxs.contains_key(&canon) {
            self.aliases.insert(ptr, canon);
            return Some(canon);
        }
        if self.ctxs.len() == 1
            && let Ok(sc3) = unk.cast::<IDXGISwapChain3>()
            && let Ok(sc_dev) = unsafe { sc3.GetDevice::<ID3D12Device>() }
            && let Ok(sc_dev_unk) = sc_dev.cast::<IUnknown>()
            && let Some((&sole_key, sole_ctx)) = self.ctxs.iter().next()
            && let Ok(ctx_dev_unk) = sole_ctx.device.cast::<IUnknown>()
        {
            let sc_dev_id = try_unwrap_streamline_raw(sc_dev_unk.as_raw())
                .unwrap_or(sc_dev_unk.as_raw()) as usize;
            let ctx_dev_id = try_unwrap_streamline_raw(ctx_dev_unk.as_raw())
                .unwrap_or(ctx_dev_unk.as_raw()) as usize;
            if sc_dev_id == ctx_dev_id {
                self.aliases.insert(ptr, sole_key);
                return Some(sole_key);
            }
        }
        None
    }
}

static STANDALONE_SWAPCHAINS: OnceLock<Mutex<StandaloneSwapChainRegistry>> = OnceLock::new();

fn swapchains() -> &'static Mutex<StandaloneSwapChainRegistry> {
    STANDALONE_SWAPCHAINS.get_or_init(|| Mutex::new(StandaloneSwapChainRegistry::default()))
}

type SlGetNativeInterfaceFn = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;

fn try_unwrap_streamline_raw(proxy_ptr: *mut c_void) -> Option<*mut c_void> {
    if proxy_ptr.is_null() {
        return None;
    }
    let h = unsafe { GetModuleHandleA(b"sl.interposer.dll\0".as_ptr()) };
    if h.is_null() {
        return None;
    }
    let proc = unsafe { GetProcAddress(h, b"slGetNativeInterface\0".as_ptr()) }?;
    let f: SlGetNativeInterfaceFn = unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, SlGetNativeInterfaceFn>(proc)
    };
    let mut native: *mut c_void = std::ptr::null_mut();
    let res = unsafe { f(proxy_ptr, &mut native) };
    if res == 0 && !native.is_null() && native != proxy_ptr {
        Some(native)
    } else {
        None
    }
}

fn normalize_rtv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        other => other,
    }
}

unsafe fn patch_vtable_slot(vtable: *mut usize, slot: usize, hook_fn: usize) -> Option<usize> {
    let slot_ptr = unsafe { vtable.add(slot) };
    let orig = unsafe { *slot_ptr };
    if orig == hook_fn || orig == 0 {
        return None;
    }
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
        return None;
    }
    unsafe {
        std::ptr::write_volatile(slot_ptr, hook_fn);
        let mut tmp = 0u32;
        let _ = VirtualProtect(
            slot_ptr.cast(),
            std::mem::size_of::<usize>(),
            old_prot,
            &mut tmp,
        );
    }
    Some(orig)
}

fn transition_barrier(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Entry point called by standalone `GotTwoApplesMP.dll` from its init thread (never `DllMain`).
pub(crate) fn ensure_standalone_present_host(
    hub: &HookHub,
    opts: StandaloneHostOptions,
) -> Result<PresentHostMode, HubError> {
    if crate::present::our_dxgi_proxy_present() {
        return Ok(PresentHostMode::DeferredToDxgiProxy);
    }
    if !hub.claim_present_host(false) {
        return Ok(PresentHostMode::AlreadyHosted);
    }

    // Pin our DLL so patched IAT/vtable targets can never point into unloaded code.
    let _ = pin_current_module(ensure_standalone_present_host as *const () as *const c_void);

    let host_base = unsafe { GetModuleHandleW(std::ptr::null()) as usize };
    let hooked_slots = if host_base >= 0x10000 {
        hook_host_dxgi_iat(host_base)
    } else {
        0
    };

    if hooked_slots > 0 {
        tracing::info!(
            hooked_slots,
            "HookHub standalone Present host installed on host DXGI IAT"
        );
        if let Some(timeout) = opts.late_fallback_timeout
            && !LATE_FALLBACK_STARTED.swap(true, Ordering::AcqRel)
        {
            let _ = std::thread::Builder::new()
                .name("g2a-hookhub-late-present".into())
                .spawn(move || {
                    let deadline = std::time::Instant::now() + timeout;
                    while std::time::Instant::now() < deadline {
                        if SWAPCHAIN_CAPTURED.load(Ordering::Acquire) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    if !SWAPCHAIN_CAPTURED.load(Ordering::Acquire) {
                        tracing::warn!(
                            "HookHub: no swapchain captured via DXGI IAT after {:?}; activating late dummy-swapchain fallback",
                            timeout
                        );
                        let _ = install_late_dummy_swapchain_fallback();
                    }
                });
        }
        Ok(PresentHostMode::StandaloneIatInstalled { hooked_slots })
    } else {
        // Host did not statically import CreateDXGIFactory* (or loaded late): run fallback immediately.
        let _ = install_late_dummy_swapchain_fallback()?;
        Ok(PresentHostMode::StandaloneLateFallbackInstalled)
    }
}

/// Patches `dxgi.dll!CreateDXGIFactory{,1,2}` in the host `.exe`'s PE32+ IAT.
pub fn hook_host_dxgi_iat(base: usize) -> usize {
    let resolve_dxgi = |name: &[u8]| -> usize {
        unsafe {
            let h = GetModuleHandleA(b"dxgi.dll\0".as_ptr());
            if h.is_null() {
                return 0;
            }
            GetProcAddress(h, name.as_ptr()).map_or(0, |f| f as usize)
        }
    };

    let mut count = 0usize;
    walk_pe_iat(
        base,
        |dll_lower| dll_lower == "dxgi.dll",
        |_dll, kind, slot_ptr| {
            let target = match kind {
                IatEntryKind::ByName("CreateDXGIFactory") => Some((
                    &ORIG_CREATE_DXGI_FACTORY,
                    iat_create_dxgi_factory as *const () as usize,
                )),
                IatEntryKind::ByName("CreateDXGIFactory1") => Some((
                    &ORIG_CREATE_DXGI_FACTORY1,
                    iat_create_dxgi_factory1 as *const () as usize,
                )),
                IatEntryKind::ByName("CreateDXGIFactory2") => Some((
                    &ORIG_CREATE_DXGI_FACTORY2,
                    iat_create_dxgi_factory2 as *const () as usize,
                )),
                IatEntryKind::ByResolvedAddr(addr) => {
                    if addr == resolve_dxgi(b"CreateDXGIFactory\0") {
                        Some((
                            &ORIG_CREATE_DXGI_FACTORY,
                            iat_create_dxgi_factory as *const () as usize,
                        ))
                    } else if addr == resolve_dxgi(b"CreateDXGIFactory1\0") {
                        Some((
                            &ORIG_CREATE_DXGI_FACTORY1,
                            iat_create_dxgi_factory1 as *const () as usize,
                        ))
                    } else if addr == resolve_dxgi(b"CreateDXGIFactory2\0") {
                        Some((
                            &ORIG_CREATE_DXGI_FACTORY2,
                            iat_create_dxgi_factory2 as *const () as usize,
                        ))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some((orig_slot, hook_fn)) = target
                && patch_iat_slot(slot_ptr, hook_fn, orig_slot)
            {
                count += 1;
            }
        },
    );
    count
}

unsafe extern "system" fn iat_create_dxgi_factory(
    riid: *const GUID,
    pp_factory: *mut *mut c_void,
) -> HRESULT {
    let orig_ptr = ORIG_CREATE_DXGI_FACTORY.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let f: CreateDxgiFactoryFn = unsafe { std::mem::transmute(orig_ptr) };
    let hr = unsafe { f(riid, pp_factory) };
    if hr.is_ok() && !pp_factory.is_null() {
        let fac = unsafe { *pp_factory };
        if !fac.is_null() {
            hook_factory_vtable(fac);
        }
    }
    hr
}

unsafe extern "system" fn iat_create_dxgi_factory1(
    riid: *const GUID,
    pp_factory: *mut *mut c_void,
) -> HRESULT {
    let orig_ptr = ORIG_CREATE_DXGI_FACTORY1.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let f: CreateDxgiFactoryFn = unsafe { std::mem::transmute(orig_ptr) };
    let hr = unsafe { f(riid, pp_factory) };
    if hr.is_ok() && !pp_factory.is_null() {
        let fac = unsafe { *pp_factory };
        if !fac.is_null() {
            hook_factory_vtable(fac);
        }
    }
    hr
}

unsafe extern "system" fn iat_create_dxgi_factory2(
    flags: u32,
    riid: *const GUID,
    pp_factory: *mut *mut c_void,
) -> HRESULT {
    let orig_ptr = ORIG_CREATE_DXGI_FACTORY2.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let f: CreateDxgiFactory2Fn = unsafe { std::mem::transmute(orig_ptr) };
    let hr = unsafe { f(flags, riid, pp_factory) };
    if hr.is_ok() && !pp_factory.is_null() {
        let fac = unsafe { *pp_factory };
        if !fac.is_null() {
            hook_factory_vtable(fac);
        }
    }
    hr
}

fn hook_factory_vtable(factory_raw: *mut c_void) {
    let Ok(mut hooks) = vtable_hooks().lock() else {
        return;
    };
    let vtable = unsafe { *(factory_raw as *const *mut usize) };
    if vtable.is_null() {
        return;
    }

    let mut patch_factory_vt = |vt: *mut usize, is_fac2: bool| {
        if vt.is_null() {
            return;
        }
        let key = vt as usize;
        if !hooks.factory_create_sc.contains_key(&key)
            && let Some(orig) =
                unsafe { patch_vtable_slot(vt, 10, hooked_create_swapchain as *const () as usize) }
        {
            hooks.factory_create_sc.insert(key, orig);
        }
        if !is_fac2 {
            return;
        }
        if !hooks.factory_create_sc_hwnd.contains_key(&key)
            && let Some(orig) = unsafe {
                patch_vtable_slot(
                    vt,
                    15,
                    hooked_create_swapchain_for_hwnd as *const () as usize,
                )
            }
        {
            hooks.factory_create_sc_hwnd.insert(key, orig);
        }
        if !hooks.factory_create_sc_core.contains_key(&key)
            && let Some(orig) = unsafe {
                patch_vtable_slot(
                    vt,
                    16,
                    hooked_create_swapchain_for_core_window as *const () as usize,
                )
            }
        {
            hooks.factory_create_sc_core.insert(key, orig);
        }
        if !hooks.factory_create_sc_comp.contains_key(&key)
            && let Some(orig) = unsafe {
                patch_vtable_slot(
                    vt,
                    24,
                    hooked_create_swapchain_for_composition as *const () as usize,
                )
            }
        {
            hooks.factory_create_sc_comp.insert(key, orig);
        }
    };

    patch_factory_vt(vtable, false);
    if let Some(unk) = unsafe { IUnknown::from_raw_borrowed(&factory_raw) } {
        if let Ok(fac2) = unk.cast::<IDXGIFactory2>() {
            let vt2 = unsafe { *(fac2.as_raw() as *const *mut usize) };
            patch_factory_vt(vt2, true);
        }
        if let Ok(fac4) = unk.cast::<IDXGIFactory4>() {
            let vt4 = unsafe { *(fac4.as_raw() as *const *mut usize) };
            patch_factory_vt(vt4, true);
        }
    }
}

unsafe extern "system" fn hooked_create_swapchain(
    this: *mut c_void,
    p_device: *mut c_void,
    p_desc: *mut DXGI_SWAP_CHAIN_DESC,
    pp_swapchain: *mut *mut c_void,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.factory_create_sc.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: CreateSwapChainFn = unsafe { std::mem::transmute(orig_ptr) };

    let was_in = IN_CREATE_SC.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    let hr = unsafe { orig(this, p_device, p_desc, pp_swapchain) };
    IN_CREATE_SC.with(|c| c.set(was_in));

    if !was_in && hr.is_ok() && !pp_swapchain.is_null() {
        let sc = unsafe { *pp_swapchain };
        let hwnd = if !p_desc.is_null() {
            unsafe { (*p_desc).OutputWindow.0 as HWND }
        } else {
            std::ptr::null_mut()
        };
        if !sc.is_null() && !p_device.is_null() {
            try_register_swapchain(sc, p_device, hwnd);
        }
    }
    hr
}

unsafe extern "system" fn hooked_create_swapchain_for_hwnd(
    this: *mut c_void,
    p_device: *mut c_void,
    hwnd: HWND,
    p_desc: *const DXGI_SWAP_CHAIN_DESC1,
    p_fs_desc: *const c_void,
    p_restrict: *mut c_void,
    pp_swapchain: *mut *mut c_void,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.factory_create_sc_hwnd.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: CreateSwapChainForHwndFn = unsafe { std::mem::transmute(orig_ptr) };

    let was_in = IN_CREATE_SC.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    let hr = unsafe { orig(this, p_device, hwnd, p_desc, p_fs_desc, p_restrict, pp_swapchain) };
    IN_CREATE_SC.with(|c| c.set(was_in));

    if !was_in && hr.is_ok() && !pp_swapchain.is_null() {
        let sc = unsafe { *pp_swapchain };
        if !sc.is_null() && !p_device.is_null() {
            try_register_swapchain(sc, p_device, hwnd);
        }
    }
    hr
}

unsafe extern "system" fn hooked_create_swapchain_for_core_window(
    this: *mut c_void,
    p_device: *mut c_void,
    p_window: *mut c_void,
    p_desc: *const DXGI_SWAP_CHAIN_DESC1,
    p_restrict: *mut c_void,
    pp_swapchain: *mut *mut c_void,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.factory_create_sc_core.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: CreateSwapChainForCoreWindowFn = unsafe { std::mem::transmute(orig_ptr) };

    let was_in = IN_CREATE_SC.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    let hr = unsafe { orig(this, p_device, p_window, p_desc, p_restrict, pp_swapchain) };
    IN_CREATE_SC.with(|c| c.set(was_in));

    if !was_in && hr.is_ok() && !pp_swapchain.is_null() {
        let sc = unsafe { *pp_swapchain };
        if !sc.is_null() && !p_device.is_null() {
            try_register_swapchain(sc, p_device, std::ptr::null_mut());
        }
    }
    hr
}

unsafe extern "system" fn hooked_create_swapchain_for_composition(
    this: *mut c_void,
    p_device: *mut c_void,
    p_desc: *const DXGI_SWAP_CHAIN_DESC1,
    p_restrict: *mut c_void,
    pp_swapchain: *mut *mut c_void,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.factory_create_sc_comp.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: CreateSwapChainForCompositionFn = unsafe { std::mem::transmute(orig_ptr) };

    let was_in = IN_CREATE_SC.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    let hr = unsafe { orig(this, p_device, p_desc, p_restrict, pp_swapchain) };
    IN_CREATE_SC.with(|c| c.set(was_in));

    if !was_in && hr.is_ok() && !pp_swapchain.is_null() {
        let sc = unsafe { *pp_swapchain };
        if !sc.is_null() && !p_device.is_null() {
            try_register_swapchain(sc, p_device, std::ptr::null_mut());
        }
    }
    hr
}

fn hook_swapchain_vtables(sc_raw: *mut c_void, sc1_opt: Option<&IDXGISwapChain1>, sc3: &IDXGISwapChain3) {
    let Ok(mut hooks) = vtable_hooks().lock() else {
        return;
    };
    let mut hook_present_resize = |vt: *mut usize, has_present1: bool, has_resize1: bool| {
        if vt.is_null() {
            return;
        }
        let vt_key = vt as usize;
        if !hooks.sc_present.contains_key(&vt_key)
            && let Some(orig) =
                unsafe { patch_vtable_slot(vt, 8, hooked_present as *const () as usize) }
        {
            hooks.sc_present.insert(vt_key, orig);
            if FAST_PRESENT_VT.load(Ordering::Relaxed) == 0 {
                FAST_PRESENT_FN.store(orig, Ordering::Relaxed);
                FAST_PRESENT_VT.store(vt_key, Ordering::Release);
            }
        }
        if !hooks.sc_resize.contains_key(&vt_key)
            && let Some(orig) =
                unsafe { patch_vtable_slot(vt, 13, hooked_resize_buffers as *const () as usize) }
        {
            hooks.sc_resize.insert(vt_key, orig);
        }
        if has_present1
            && !hooks.sc_present1.contains_key(&vt_key)
            && let Some(orig) =
                unsafe { patch_vtable_slot(vt, 22, hooked_present1 as *const () as usize) }
        {
            hooks.sc_present1.insert(vt_key, orig);
            if FAST_PRESENT1_VT.load(Ordering::Relaxed) == 0 {
                FAST_PRESENT1_FN.store(orig, Ordering::Relaxed);
                FAST_PRESENT1_VT.store(vt_key, Ordering::Release);
            }
        }
        if has_resize1
            && !hooks.sc_resize1.contains_key(&vt_key)
            && let Some(orig) =
                unsafe { patch_vtable_slot(vt, 39, hooked_resize_buffers1 as *const () as usize) }
        {
            hooks.sc_resize1.insert(vt_key, orig);
        }
    };

    let vt = unsafe { *(sc_raw as *const *mut usize) };
    hook_present_resize(vt, false, false);
    if let Some(sc1) = sc1_opt {
        let vt1 = unsafe { *(sc1.as_raw() as *const *mut usize) };
        hook_present_resize(vt1, true, false);
    }
    let vt3 = unsafe { *(sc3.as_raw() as *const *mut usize) };
    hook_present_resize(vt3, true, true);
}

fn try_register_swapchain(sc_raw: *mut c_void, device_or_queue: *mut c_void, hwnd: HWND) {
    let unwrapped_q = try_unwrap_streamline_raw(device_or_queue);
    let q_src = unwrapped_q.unwrap_or(device_or_queue);
    let Some(dev_unk) = (unsafe { IUnknown::from_raw_borrowed(&q_src) }) else {
        return;
    };
    let Ok(queue) = dev_unk.cast::<ID3D12CommandQueue>() else {
        return;
    };
    if unsafe { queue.GetDesc().Type } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return;
    }
    let mut device_opt: Option<ID3D12Device> = None;
    if unsafe { queue.GetDevice(&mut device_opt) }.is_err() {
        return;
    }
    let Some(raw_device) = device_opt else {
        return;
    };
    let device = if let Some(nat_dev) = try_unwrap_streamline_raw(raw_device.as_raw())
        && let Some(nat_unk) = (unsafe { IUnknown::from_raw_borrowed(&nat_dev) })
        && let Ok(unwrapped_dev) = nat_unk.cast::<ID3D12Device>()
    {
        unwrapped_dev
    } else {
        raw_device
    };

    let Some(sc_unk) = (unsafe { IUnknown::from_raw_borrowed(&sc_raw) }) else {
        return;
    };
    let Ok(swapchain3) = sc_unk.cast::<IDXGISwapChain3>() else {
        return;
    };
    let canon_key = sc_unk
        .cast::<IUnknown>()
        .map_or(sc_raw as usize, |u| u.as_raw() as usize);

    let mut allocs_vec = Vec::with_capacity(NUM_ALLOCS);
    for _ in 0..NUM_ALLOCS {
        match unsafe {
            device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
        } {
            Ok(a) => allocs_vec.push(a),
            Err(_) => return,
        }
    }
    let Ok(allocs): Result<[ID3D12CommandAllocator; NUM_ALLOCS], _> = allocs_vec.try_into() else {
        return;
    };
    let Ok(cmd_list) = (unsafe {
        device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            &allocs[0],
            None,
        )
    }) else {
        return;
    };
    let _ = unsafe { cmd_list.Close() };
    let Ok(fence) = (unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) })
    else {
        return;
    };
    let ev_raw = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if ev_raw.is_null() {
        return;
    }

    let sc1_opt = sc_unk.cast::<IDXGISwapChain1>().ok();
    let hwnd = if !hwnd.is_null() {
        hwnd
    } else if let Some(ref sc1) = sc1_opt {
        unsafe { sc1.GetHwnd().map_or(std::ptr::null_mut(), |h| h.0 as HWND) }
    } else {
        std::ptr::null_mut()
    };

    if let Ok(hub) = HookHub::attach_or_create() {
        hub.set_active_swapchain(sc_raw, hwnd as *mut c_void);
        if !hwnd.is_null() {
            let _ = hub.install_wndproc_subclass(hwnd as *mut c_void);
        }
    }

    hook_swapchain_vtables(sc_raw, sc1_opt.as_ref(), &swapchain3);
    let sc1_raw = sc1_opt.as_ref().map_or(0usize, |s| s.as_raw() as usize);
    let sc3_raw = swapchain3.as_raw() as usize;
    drop(sc1_opt);
    drop(swapchain3);

    let hwnd_key = hwnd as usize;
    if let Ok(mut reg) = swapchains().lock() {
        if hwnd_key != 0 {
            let stale: Vec<usize> = reg
                .ctxs
                .iter()
                .filter_map(|(&k, v)| (v.hwnd == hwnd_key && k != canon_key).then_some(k))
                .collect();
            for k in stale {
                reg.ctxs.remove(&k);
                reg.aliases.retain(|_, v| *v != k);
            }
        }
        reg.aliases.insert(sc_raw as usize, canon_key);
        if sc1_raw != 0 {
            reg.aliases.insert(sc1_raw, canon_key);
        }
        reg.aliases.insert(sc3_raw, canon_key);
        reg.ctxs.insert(
            canon_key,
            StandaloneSwapChainCtx {
                hwnd: hwnd_key,
                device,
                queue,
                allocs,
                alloc_fence: [0; NUM_ALLOCS],
                cmd_list,
                fence,
                fence_val: 0,
                fence_event: HANDLE(ev_raw),
                frame_idx: 0,
            },
        );
        SWAPCHAIN_CAPTURED.store(true, Ordering::Release);
    }
}

fn composite_standalone(sc_raw: *mut c_void) {
    let Ok(hub) = HookHub::attach_or_create() else {
        return;
    };
    hub.notify_present_frame();

    // Late-injection lazy registration: if we captured the live DIRECT queue via
    // ExecuteCommandLists and haven't registered this swapchain yet, attach now.
    if LATE_CAPTURE_ENABLED.load(Ordering::Acquire) && !SWAPCHAIN_CAPTURED.load(Ordering::Acquire) {
        let q_raw = CAPTURED_LIVE_QUEUE.load(Ordering::Acquire) as *mut c_void;
        if !q_raw.is_null() {
            try_register_swapchain(sc_raw, q_raw, std::ptr::null_mut());
        }
    }

    // 0.00 ms fast path when no subscriber wants to draw.
    if !hub.any_present_wants_draw() {
        return;
    }

    let Ok(mut reg) = swapchains().lock() else {
        return;
    };
    let Some(key) = reg.resolve_key(sc_raw) else {
        return;
    };
    let Some(ctx) = reg.ctxs.get_mut(&key) else {
        return;
    };

    let slot = ctx.frame_idx % NUM_ALLOCS;
    ctx.wait_for(ctx.alloc_fence[slot]);

    let Some(sc_unk) = (unsafe { IUnknown::from_raw_borrowed(&sc_raw) }) else {
        return;
    };
    let Ok(swapchain3) = sc_unk.cast::<IDXGISwapChain3>() else {
        return;
    };
    let back_idx = unsafe { swapchain3.GetCurrentBackBufferIndex() };
    let Ok(back) = (unsafe { swapchain3.GetBuffer::<ID3D12Resource>(back_idx) }) else {
        return;
    };
    let desc = unsafe { back.GetDesc() };
    let format = normalize_rtv_format(desc.Format);
    let width = desc.Width as u32;
    let height = desc.Height;
    if width == 0 || height == 0 {
        return;
    }

    if unsafe { ctx.allocs[slot].Reset() }.is_err() {
        return;
    }
    if unsafe { ctx.cmd_list.Reset(&ctx.allocs[slot], None) }.is_err() {
        return;
    }

    let b_in = transition_barrier(
        &back,
        D3D12_RESOURCE_STATE_PRESENT,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
    );
    unsafe { ctx.cmd_list.ResourceBarrier(&[b_in]) };

    let frame_ctx = PresentFrameCtx {
        struct_size: std::mem::size_of::<PresentFrameCtx>() as u32,
        width,
        height,
        dxgi_format: format.0 as u32,
        backbuffer_index: back_idx,
        _pad: 0,
        device: ctx.device.as_raw(),
        queue: ctx.queue.as_raw(),
        cmd_list: ctx.cmd_list.as_raw(),
        backbuffer: back.as_raw(),
        swapchain: swapchain3.as_raw(),
        hwnd: ctx.hwnd as *mut c_void,
    };

    let drew = unsafe { hub.dispatch_present(&frame_ctx) };

    let b_out = transition_barrier(
        &back,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATE_PRESENT,
    );
    unsafe { ctx.cmd_list.ResourceBarrier(&[b_out]) };

    if unsafe { ctx.cmd_list.Close() }.is_ok() && drew {
        let lists: [Option<ID3D12CommandList>; 1] = [Some(ctx.cmd_list.clone().into())];
        unsafe { ctx.queue.ExecuteCommandLists(&lists) };
        ctx.fence_val = ctx.fence_val.wrapping_add(1);
        let _ = unsafe { ctx.queue.Signal(&ctx.fence, ctx.fence_val) };
        ctx.alloc_fence[slot] = ctx.fence_val;
        ctx.frame_idx = ctx.frame_idx.wrapping_add(1);
    }
}

unsafe extern "system" fn hooked_present(
    this: *mut c_void,
    sync_interval: u32,
    flags: u32,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = if FAST_PRESENT_VT.load(Ordering::Acquire) == vt_key {
        FAST_PRESENT_FN.load(Ordering::Relaxed)
    } else {
        vtable_hooks()
            .lock()
            .ok()
            .and_then(|h| h.sc_present.get(&vt_key).copied())
            .unwrap_or(0)
    };
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: PresentFn = unsafe { std::mem::transmute(orig_ptr) };

    let is_test = (flags & DXGI_PRESENT_TEST_FLAG) != 0;
    let was_in = IN_PRESENT.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    if !was_in && !is_test {
        composite_standalone(this);
    }
    let hr = unsafe { orig(this, sync_interval, flags) };
    IN_PRESENT.with(|c| c.set(was_in));
    hr
}

unsafe extern "system" fn hooked_present1(
    this: *mut c_void,
    sync_interval: u32,
    flags: u32,
    present_params: *const DXGI_PRESENT_PARAMETERS,
) -> HRESULT {
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = if FAST_PRESENT1_VT.load(Ordering::Acquire) == vt_key {
        FAST_PRESENT1_FN.load(Ordering::Relaxed)
    } else {
        vtable_hooks()
            .lock()
            .ok()
            .and_then(|h| h.sc_present1.get(&vt_key).copied())
            .unwrap_or(0)
    };
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: Present1Fn = unsafe { std::mem::transmute(orig_ptr) };

    let is_test = (flags & DXGI_PRESENT_TEST_FLAG) != 0;
    let was_in = IN_PRESENT.with(|c| {
        let prev = c.get();
        c.set(true);
        prev
    });
    if !was_in && !is_test {
        composite_standalone(this);
    }
    let hr = unsafe { orig(this, sync_interval, flags, present_params) };
    IN_PRESENT.with(|c| c.set(was_in));
    hr
}

fn drain_before_resize(sc_raw: *mut c_void) {
    if let Ok(mut reg) = swapchains().lock()
        && let Some(key) = reg.resolve_key(sc_raw)
        && let Some(ctx) = reg.ctxs.get(&key)
    {
        ctx.wait_idle();
    }
    if let Ok(hub) = HookHub::attach_or_create() {
        unsafe { hub.dispatch_resize(sc_raw) };
    }
}

unsafe extern "system" fn hooked_resize_buffers(
    this: *mut c_void,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: DXGI_FORMAT,
    flags: u32,
) -> HRESULT {
    drain_before_resize(this);
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.sc_resize.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: ResizeBuffersFn = unsafe { std::mem::transmute(orig_ptr) };
    unsafe { orig(this, buffer_count, width, height, new_format, flags) }
}

unsafe extern "system" fn hooked_resize_buffers1(
    this: *mut c_void,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: DXGI_FORMAT,
    flags: u32,
    node_mask: *const u32,
    present_queue: *const *mut c_void,
) -> HRESULT {
    drain_before_resize(this);
    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = vtable_hooks()
        .lock()
        .ok()
        .and_then(|h| h.sc_resize1.get(&vt_key).copied())
        .unwrap_or(0);
    if orig_ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let orig: ResizeBuffers1Fn = unsafe { std::mem::transmute(orig_ptr) };
    unsafe {
        orig(
            this,
            buffer_count,
            width,
            height,
            new_format,
            flags,
            node_mask,
            present_queue,
        )
    }
}

unsafe extern "system" fn hooked_execute_command_lists(
    this: *mut c_void,
    num_lists: u32,
    pp_lists: *const *mut c_void,
) {
    if LATE_CAPTURE_ENABLED.load(Ordering::Acquire)
        && CAPTURED_LIVE_QUEUE.load(Ordering::Acquire) == 0
        && !this.is_null()
    {
        let q_src = try_unwrap_streamline_raw(this).unwrap_or(this);
        if let Some(unk) = unsafe { IUnknown::from_raw_borrowed(&q_src) }
            && let Ok(queue) = unk.cast::<ID3D12CommandQueue>()
            && unsafe { queue.GetDesc().Type } == D3D12_COMMAND_LIST_TYPE_DIRECT
        {
            let _ = CAPTURED_LIVE_QUEUE.compare_exchange(
                0,
                q_src as usize,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    let vt_key = unsafe { *(this as *const usize) };
    let orig_ptr = if FAST_EXEC_CL_VT.load(Ordering::Acquire) == vt_key {
        FAST_EXEC_CL_FN.load(Ordering::Relaxed)
    } else {
        vtable_hooks()
            .lock()
            .ok()
            .and_then(|h| h.queue_exec_cl.get(&vt_key).copied())
            .unwrap_or(0)
    };
    if orig_ptr != 0 {
        let orig: ExecuteCommandListsFn = unsafe { std::mem::transmute(orig_ptr) };
        unsafe { orig(this, num_lists, pp_lists) };
    }
}

/// Kiero-style late-injection fallback: creates a temporary hidden window, dummy D3D12 device,
/// DIRECT command queue, and swapchain, patches live vtable slots (`Present`/`Present1`/
/// `ResizeBuffers`/`ResizeBuffers1` + `ID3D12CommandQueue::ExecuteCommandLists` #10), and
/// immediately destroys all temporary dummy objects.
pub(crate) fn install_late_dummy_swapchain_fallback() -> Result<bool, HubError> {
    install_late_dummy_swapchain_fallback_with(false)
}

/// Takes over Present hosting when our `dxgi.dll` proxy is loaded but never presents a frame
/// (seen under launchers that route the swapchain past the proxy, e.g. through Streamline):
/// installs the dummy-swapchain vtable hooks using the SYSTEM `dxgi.dll` (not the proxy loaded
/// under that name), so the patched vtable is the one the game's real swapchain uses.
///
/// Call only after confirming the proxy dispatched no frames for a while; if both ever present,
/// subscribers' `on_frame` would run twice per frame. Never call inside `DllMain`.
pub fn take_over_from_silent_dxgi_proxy() -> Result<bool, HubError> {
    let _ = pin_current_module(take_over_from_silent_dxgi_proxy as *const () as *const c_void);
    install_late_dummy_swapchain_fallback_with(true)
}

/// Loads `%SystemRoot%\System32\dxgi.dll` by full path (a separate module from any proxy).
fn load_system_dxgi() -> *mut c_void {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return std::ptr::null_mut();
    }
    let mut path: Vec<u16> = buf[..n].to_vec();
    path.extend("\\dxgi.dll\0".encode_utf16());
    unsafe { LoadLibraryW(path.as_ptr()) as *mut c_void }
}

fn install_late_dummy_swapchain_fallback_with(system_dxgi: bool) -> Result<bool, HubError> {
    if SWAPCHAIN_CAPTURED.load(Ordering::Acquire) {
        return Ok(false);
    }

    // Dynamically load d3d12.dll and dxgi.dll (zero static import on dxgi.dll!).
    let d3d12_h = unsafe {
        let h = GetModuleHandleA(b"d3d12.dll\0".as_ptr());
        if !h.is_null() {
            h
        } else {
            LoadLibraryA(b"d3d12.dll\0".as_ptr())
        }
    };
    let dxgi_h = if system_dxgi {
        load_system_dxgi()
    } else {
        unsafe {
            let h = GetModuleHandleA(b"dxgi.dll\0".as_ptr());
            if !h.is_null() {
                h
            } else {
                LoadLibraryA(b"dxgi.dll\0".as_ptr())
            }
        }
    };
    if d3d12_h.is_null() || dxgi_h.is_null() {
        return Err(HubError::LatePresentFallbackFailed);
    }

    let Some(d3d12_create_proc) =
        (unsafe { GetProcAddress(d3d12_h, b"D3D12CreateDevice\0".as_ptr()) })
    else {
        return Err(HubError::LatePresentFallbackFailed);
    };
    let Some(dxgi_factory_proc) =
        (unsafe { GetProcAddress(dxgi_h, b"CreateDXGIFactory1\0".as_ptr()) })
    else {
        return Err(HubError::LatePresentFallbackFailed);
    };
    let d3d12_create: D3D12CreateDeviceFn = unsafe { std::mem::transmute(d3d12_create_proc) };
    let create_factory1: CreateDxgiFactoryFn = unsafe { std::mem::transmute(dxgi_factory_proc) };

    let class_name: Vec<u16> = format!("G2AHookHubDummyWnd_{}\0", std::process::id())
        .encode_utf16()
        .collect();
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let wc = WNDCLASSW {
        lpfnWndProc: Some(DefWindowProcW),
        hInstance: hinst,
        lpszClassName: class_name.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    let _ = unsafe { RegisterClassW(&wc) };
    let dummy_hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            8,
            8,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    if dummy_hwnd.is_null() {
        unsafe {
            let _ = UnregisterClassW(class_name.as_ptr(), hinst);
        }
        return Err(HubError::LatePresentFallbackFailed);
    }

    let result = (|| -> Result<bool, HubError> {
        let mut dev_raw: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            d3d12_create(
                std::ptr::null_mut(),
                D3D_FEATURE_LEVEL_11_0.0,
                &ID3D12Device::IID,
                &mut dev_raw,
            )
        };
        if hr.is_err() || dev_raw.is_null() {
            return Err(HubError::LatePresentFallbackFailed);
        }
        let dev: ID3D12Device = unsafe { ID3D12Device::from_raw(dev_raw) };

        let q_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: 0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&q_desc) }
            .map_err(|_| HubError::LatePresentFallbackFailed)?;

        let mut fac_raw: *mut c_void = std::ptr::null_mut();
        let hr_f = unsafe { create_factory1(&IDXGIFactory4::IID, &mut fac_raw) };
        if hr_f.is_err() || fac_raw.is_null() {
            return Err(HubError::LatePresentFallbackFailed);
        }
        let fac4: IDXGIFactory4 = unsafe { IDXGIFactory4::from_raw(fac_raw) };

        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: 8,
            Height: 8,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
            Flags: 0,
        };
        let sc1: IDXGISwapChain1 = unsafe {
            fac4.CreateSwapChainForHwnd(
                &queue,
                windows::Win32::Foundation::HWND(dummy_hwnd),
                &sc_desc,
                None,
                None,
            )
        }
        .map_err(|_| HubError::LatePresentFallbackFailed)?;
        let sc3: IDXGISwapChain3 = sc1
            .cast::<IDXGISwapChain3>()
            .map_err(|_| HubError::LatePresentFallbackFailed)?;

        // Patch ID3D12CommandQueue::ExecuteCommandLists (vtable slot 10).
        if let Ok(mut hooks) = vtable_hooks().lock() {
            let q_vt = unsafe { *(queue.as_raw() as *const *mut usize) };
            if !q_vt.is_null() {
                let key = q_vt as usize;
                if !hooks.queue_exec_cl.contains_key(&key)
                    && let Some(orig) = unsafe {
                        patch_vtable_slot(
                            q_vt,
                            10,
                            hooked_execute_command_lists as *const () as usize,
                        )
                    }
                {
                    hooks.queue_exec_cl.insert(key, orig);
                    if FAST_EXEC_CL_VT.load(Ordering::Relaxed) == 0 {
                        FAST_EXEC_CL_FN.store(orig, Ordering::Relaxed);
                        FAST_EXEC_CL_VT.store(key, Ordering::Release);
                    }
                }
            }
        }

        // Patch IDXGISwapChain* Present/ResizeBuffers vtables.
        hook_swapchain_vtables(sc1.as_raw(), Some(&sc1), &sc3);

        // Drop all dummy objects BEFORE enabling late capture so we never capture our dummy queue.
        drop(sc3);
        drop(sc1);
        drop(fac4);
        drop(queue);
        drop(dev);

        LATE_CAPTURE_ENABLED.store(true, Ordering::Release);
        Ok(true)
    })();

    unsafe {
        let _ = DestroyWindow(dummy_hwnd);
        let _ = UnregisterClassW(class_name.as_ptr(), hinst);
    }

    result
}
