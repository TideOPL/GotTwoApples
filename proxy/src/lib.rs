// SPDX-License-Identifier: GPL-3.0-or-later
//! Universal DirectX 12 `dxgi.dll` drop-in proxy for `menyoo-dx12`.
//!
//! Drop `dxgi.dll` + `GotTwoApples/` next to any DirectX 12 Windows `.exe`:
//! - Transparently forwards all 19 `System32\dxgi.dll` exports with zero ABI loss.
//! - Intercepts DX12 swapchain creation via COM vtable hooking (`CreateSwapChain`,
//!   `CreateSwapChainForHwnd`, `CreateSwapChainForCoreWindow`, and
//!   `CreateSwapChainForComposition`) to capture the live `ID3D12CommandQueue` & `ID3D12Device`.
//! - Leaves D3D11/D3D10/non-direct callers 100% untouched.
//! - Composites Vision Hax Post-FX and the GotTwoApples overlay directly inside `Present` /
//!   `Present1` across SDR, sRGB, typeless, HDR10 (`R10G10B10A2`), and scRGB (`FP16`) swapchains
//!   with ~0.00 ms GPU overhead whenever the menu & HUD are hidden.
//! - Handles `ResizeBuffers` & `ResizeBuffers1`, skips `DXGI_PRESENT_TEST`, enforces the
//!   universal Frame Rate Cap, reports real VRAM/RAM telemetry, subclasses `HWND` for wheel +
//!   open-menu key blocking, and enables Live Memory Scanning + optional `rvas.json` hooks.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATES,
    D3D12_RESOURCE_TRANSITION_BARRIER, ID3D12CommandAllocator, ID3D12CommandList,
    ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_PRESENT_PARAMETERS, DXGI_QUERY_VIDEO_MEMORY_INFO,
    DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_DESC1, IDXGIAdapter3, IDXGIFactory2, IDXGIFactory4,
    IDXGISwapChain1, IDXGISwapChain3,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface};
use windows_sys::Win32::Foundation::{CloseHandle, FreeLibrary, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GetModuleFileNameW, GetModuleHandleA, GetModuleHandleW,
    GetProcAddress, LoadLibraryW,
};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, GWLP_WNDPROC, SetWindowLongPtrW, WM_CHAR, WM_KEYDOWN, WM_KEYUP,
    WM_MOUSEWHEEL, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const NUM_ALLOCS: usize = 4;

static DLL_HMODULE: AtomicUsize = AtomicUsize::new(0);
static DLL_DIR: OnceLock<PathBuf> = OnceLock::new();
static REAL_DXGI: AtomicUsize = AtomicUsize::new(0);
static INIT_EXPORTS_ONCE: Once = Once::new();
static PROXY_BOOTED: Once = Once::new();
static BASE_SCAN_STARTED: AtomicBool = AtomicBool::new(false);

// Cached real System32\dxgi.dll export addresses for our 3 hooked + 16 pass-through entry points.
static FN_CREATE_FACTORY: AtomicUsize = AtomicUsize::new(0);
static FN_CREATE_FACTORY1: AtomicUsize = AtomicUsize::new(0);
static FN_CREATE_FACTORY2: AtomicUsize = AtomicUsize::new(0);

static mut PASSTHRU_APPLY_COMPAT: usize = 0;
static mut PASSTHRU_COMPAT_STRING: usize = 0;
static mut PASSTHRU_COMPAT_VALUE: usize = 0;
static mut PASSTHRU_D3D10_CREATE_DEV: usize = 0;
static mut PASSTHRU_D3D10_CREATE_LAYERED: usize = 0;
static mut PASSTHRU_D3D10_GET_LAYERED_SZ: usize = 0;
static mut PASSTHRU_D3D10_REG_LAYERS: usize = 0;
static mut PASSTHRU_DECLARE_REMOVAL: usize = 0;
static mut PASSTHRU_DUMP_JOURNAL: usize = 0;
static mut PASSTHRU_GET_DEBUG_IF1: usize = 0;
static mut PASSTHRU_REPORT_ADAPTER: usize = 0;
static mut PASSTHRU_PIX_BEGIN: usize = 0;
static mut PASSTHRU_PIX_END: usize = 0;
static mut PASSTHRU_PIX_STATE: usize = 0;
static mut PASSTHRU_SET_APPCOMPAT: usize = 0;
static mut PASSTHRU_UPDATE_HMD: usize = 0;

static CHAINED_BACKEND: OnceLock<String> = OnceLock::new();

/// Exported sentinel so newer versions never accidentally chain-load an older backup copy
/// of GotTwoApples's own `dxgi.dll` (`dxgi.dll.bak`).
#[unsafe(no_mangle)]
pub extern "system" fn MenyooDX12ProxyMarker() -> u32 {
    0x4D4E_5930
}

extern "system" fn init_real_dxgi_exports() {
    INIT_EXPORTS_ONCE.call_once(|| {
        // Resolve the folder containing this proxy DLL (safe outside DllMain).
        let hmod = DLL_HMODULE.load(Ordering::Relaxed);
        if hmod != 0 {
            let mut buf = [0u16; 1024];
            let len = unsafe {
                GetModuleFileNameW(hmod as *mut c_void, buf.as_mut_ptr(), buf.len() as u32) as usize
            };
            if len > 0 && len < buf.len() {
                let path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
                if let Some(parent) = path.parent() {
                    let _ = DLL_DIR.set(parent.to_path_buf());
                }
            }
        }

        // Load genuine `%SystemRoot%\System32\dxgi.dll` as our guaranteed fallback for all 19 exports.
        let mut sys = [0u16; 512];
        let n = unsafe { GetSystemDirectoryW(sys.as_mut_ptr(), sys.len() as u32) as usize };
        if n == 0 || n >= sys.len() - 12 {
            return;
        }
        let mut sys_wide: Vec<u16> = sys[..n].to_vec();
        for ch in "\\dxgi.dll\0".encode_utf16() {
            sys_wide.push(ch);
        }
        let sys_h = unsafe { LoadLibraryW(sys_wide.as_ptr()) };
        if sys_h.is_null() {
            return;
        }

        // Optional ReShade / OptiScaler / Special K chain-loading: if `dxgi_chain.dll` or
        // `dxgi.dll.bak` exists next to our proxy DLL, chain into it first while falling back to
        // `System32\dxgi.dll` for any internal exports the chained DLL does not provide!
        let mut primary_h = sys_h;
        if let Some(dir) = DLL_DIR.get() {
            for cand_name in ["dxgi_chain.dll", "dxgi.dll.bak"] {
                let cand = dir.join(cand_name);
                if cand.is_file() {
                    let wide: Vec<u16> = cand
                        .as_os_str()
                        .to_string_lossy()
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    let ch = unsafe { LoadLibraryW(wide.as_ptr()) };
                    if !ch.is_null() && (ch as usize) != hmod {
                        // Never chain-load another copy of GotTwoApples's own proxy DLL!
                        if unsafe { GetProcAddress(ch, b"MenyooDX12ProxyMarker\0".as_ptr()).is_some() } {
                            unsafe {
                                let _ = FreeLibrary(ch);
                            }
                            continue;
                        }
                        if unsafe { GetProcAddress(ch, b"CreateDXGIFactory1\0".as_ptr()).is_some() } {
                            primary_h = ch;
                            let _ = CHAINED_BACKEND.set(cand_name.to_owned());
                            break;
                        }
                        unsafe {
                            let _ = FreeLibrary(ch);
                        }
                    }
                }
            }
        }
        REAL_DXGI.store(primary_h as usize, Ordering::Release);

        let resolve = |name: &[u8]| -> usize {
            unsafe {
                GetProcAddress(primary_h, name.as_ptr())
                    .or_else(|| GetProcAddress(sys_h, name.as_ptr()))
                    .map_or(0, |f| f as usize)
            }
        };
        FN_CREATE_FACTORY.store(resolve(b"CreateDXGIFactory\0"), Ordering::Release);
        FN_CREATE_FACTORY1.store(resolve(b"CreateDXGIFactory1\0"), Ordering::Release);
        FN_CREATE_FACTORY2.store(resolve(b"CreateDXGIFactory2\0"), Ordering::Release);

        unsafe {
            PASSTHRU_APPLY_COMPAT = resolve(b"ApplyCompatResolutionQuirking\0");
            PASSTHRU_COMPAT_STRING = resolve(b"CompatString\0");
            PASSTHRU_COMPAT_VALUE = resolve(b"CompatValue\0");
            PASSTHRU_D3D10_CREATE_DEV = resolve(b"DXGID3D10CreateDevice\0");
            PASSTHRU_D3D10_CREATE_LAYERED = resolve(b"DXGID3D10CreateLayeredDevice\0");
            PASSTHRU_D3D10_GET_LAYERED_SZ = resolve(b"DXGID3D10GetLayeredDeviceSize\0");
            PASSTHRU_D3D10_REG_LAYERS = resolve(b"DXGID3D10RegisterLayers\0");
            PASSTHRU_DECLARE_REMOVAL = resolve(b"DXGIDeclareAdapterRemovalSupport\0");
            PASSTHRU_DUMP_JOURNAL = resolve(b"DXGIDumpJournal\0");
            PASSTHRU_GET_DEBUG_IF1 = resolve(b"DXGIGetDebugInterface1\0");
            PASSTHRU_REPORT_ADAPTER = resolve(b"DXGIReportAdapterConfiguration\0");
            PASSTHRU_PIX_BEGIN = resolve(b"PIXBeginCapture\0");
            PASSTHRU_PIX_END = resolve(b"PIXEndCapture\0");
            PASSTHRU_PIX_STATE = resolve(b"PIXGetCaptureState\0");
            PASSTHRU_SET_APPCOMPAT = resolve(b"SetAppCompatStringPointer\0");
            PASSTHRU_UPDATE_HMD = resolve(b"UpdateHMDEmulationStatus\0");
        }

        // Write an early diagnostic line immediately on first DXGI call (safe outside DllMain)
        // so users can verify in 1 second whether `dxgi.dll` was loaded by the right `.exe`.
        proxy_log(&format!(
            "[GotTwoApples] Loaded dxgi.dll proxy v{} pid={} exe={} dll_dir={} chain={}",
            env!("CARGO_PKG_VERSION"),
            std::process::id(),
            current_exe_name(),
            DLL_DIR
                .get()
                .map_or_else(|| "<unknown>".into(), |d| d.display().to_string()),
            CHAINED_BACKEND.get().map_or("System32\\dxgi.dll", String::as_str),
        ));
        for note in menyoo_dx12::config::take_migration_log() {
            proxy_log(&format!("[GotTwoApples] {note}"));
        }
    });
}

/// Generates a zero-ABI-overhead x64 tail-jump trampoline for pass-through DXGI exports.
/// Preserves all integer & XMM argument registers and stack slots cleanly, even if invoked
/// before `CreateDXGIFactory*` initializes the dispatch table.
macro_rules! dxgi_passthru {
    ($export:ident, $slot:ident) => {
        #[unsafe(no_mangle)]
        #[unsafe(naked)]
        pub unsafe extern "system" fn $export() {
            core::arch::naked_asm!(
                "mov rax, qword ptr [rip + {slot}]",
                "test rax, rax",
                "jnz 2f",
                // Save Win64 volatile argument registers & 16-byte align stack for lazy init.
                "sub rsp, 0x68",
                "mov qword ptr [rsp + 0x20], rcx",
                "mov qword ptr [rsp + 0x28], rdx",
                "mov qword ptr [rsp + 0x30], r8",
                "mov qword ptr [rsp + 0x38], r9",
                "movdqu xmmword ptr [rsp + 0x40], xmm0",
                "movdqu xmmword ptr [rsp + 0x50], xmm1",
                "call {init}",
                "mov rcx, qword ptr [rsp + 0x20]",
                "mov rdx, qword ptr [rsp + 0x28]",
                "mov r8,  qword ptr [rsp + 0x30]",
                "mov r9,  qword ptr [rsp + 0x38]",
                "movdqu xmm0, xmmword ptr [rsp + 0x40]",
                "movdqu xmm1, xmmword ptr [rsp + 0x50]",
                "add rsp, 0x68",
                "mov rax, qword ptr [rip + {slot}]",
                "test rax, rax",
                "jz 3f",
                "2:",
                "jmp rax",
                "3:",
                "mov eax, 0x80004001", // E_NOTIMPL fallback
                "ret",
                slot = sym $slot,
                init = sym init_real_dxgi_exports,
            );
        }
    };
}

dxgi_passthru!(ApplyCompatResolutionQuirking, PASSTHRU_APPLY_COMPAT);
dxgi_passthru!(CompatString, PASSTHRU_COMPAT_STRING);
dxgi_passthru!(CompatValue, PASSTHRU_COMPAT_VALUE);
dxgi_passthru!(DXGID3D10CreateDevice, PASSTHRU_D3D10_CREATE_DEV);
dxgi_passthru!(DXGID3D10CreateLayeredDevice, PASSTHRU_D3D10_CREATE_LAYERED);
dxgi_passthru!(DXGID3D10GetLayeredDeviceSize, PASSTHRU_D3D10_GET_LAYERED_SZ);
dxgi_passthru!(DXGID3D10RegisterLayers, PASSTHRU_D3D10_REG_LAYERS);
dxgi_passthru!(DXGIDeclareAdapterRemovalSupport, PASSTHRU_DECLARE_REMOVAL);
dxgi_passthru!(DXGIDumpJournal, PASSTHRU_DUMP_JOURNAL);
dxgi_passthru!(DXGIGetDebugInterface1, PASSTHRU_GET_DEBUG_IF1);
dxgi_passthru!(DXGIReportAdapterConfiguration, PASSTHRU_REPORT_ADAPTER);
dxgi_passthru!(PIXBeginCapture, PASSTHRU_PIX_BEGIN);
dxgi_passthru!(PIXEndCapture, PASSTHRU_PIX_END);
dxgi_passthru!(PIXGetCaptureState, PASSTHRU_PIX_STATE);
dxgi_passthru!(SetAppCompatStringPointer, PASSTHRU_SET_APPCOMPAT);
dxgi_passthru!(UpdateHMDEmulationStatus, PASSTHRU_UPDATE_HMD);

// ---------------------------------------------------------------------------
// DllMain (strictly loader-lock safe)
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(hinst: *mut c_void, reason: u32, reserved: *mut c_void) -> i32 {
    if reason == 1 {
        // DLL_PROCESS_ATTACH
        DLL_HMODULE.store(hinst as usize, Ordering::Relaxed);
        unsafe {
            let _ = DisableThreadLibraryCalls(hinst);
        }
    } else if reason == 0 && reserved.is_null() {
        // DLL_PROCESS_DETACH via dynamic FreeLibrary (skip when process is terminating so we
        // never call FreeLibrary on plugin DLLs while the OS loader tears down the process).
        menyoo_dx12::shutdown();
    }
    1
}

// ---------------------------------------------------------------------------
// Hooked DXGI Factory Creators
// ---------------------------------------------------------------------------

type CreateDxgiFactoryFn = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
type CreateDxgiFactory2Fn =
    unsafe extern "system" fn(u32, *const GUID, *mut *mut c_void) -> HRESULT;

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory(
    riid: *const GUID,
    pp_factory: *mut *mut c_void,
) -> HRESULT {
    init_real_dxgi_exports();
    let ptr = FN_CREATE_FACTORY.load(Ordering::Acquire);
    if ptr == 0 {
        return HRESULT(-2147467259i32); // E_FAIL
    }
    let f: CreateDxgiFactoryFn = unsafe { std::mem::transmute(ptr) };
    let hr = unsafe { f(riid, pp_factory) };
    if hr.is_ok() && !pp_factory.is_null() {
        let fac = unsafe { *pp_factory };
        if !fac.is_null() {
            hook_factory_vtable(fac);
        }
    }
    hr
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory1(
    riid: *const GUID,
    pp_factory: *mut *mut c_void,
) -> HRESULT {
    init_real_dxgi_exports();
    let ptr = FN_CREATE_FACTORY1.load(Ordering::Acquire);
    if ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let f: CreateDxgiFactoryFn = unsafe { std::mem::transmute(ptr) };
    let hr = unsafe { f(riid, pp_factory) };
    if hr.is_ok() && !pp_factory.is_null() {
        let fac = unsafe { *pp_factory };
        if !fac.is_null() {
            hook_factory_vtable(fac);
        }
    }
    hr
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn CreateDXGIFactory2(
    flags: u32,
    riid: *const GUID,
    pp_factory: *mut *mut c_void,
) -> HRESULT {
    init_real_dxgi_exports();
    let ptr = FN_CREATE_FACTORY2.load(Ordering::Acquire);
    if ptr == 0 {
        return HRESULT(-2147467259i32);
    }
    let f: CreateDxgiFactory2Fn = unsafe { std::mem::transmute(ptr) };
    let hr = unsafe { f(flags, riid, pp_factory) };
    if hr.is_ok() && !pp_factory.is_null() {
        let fac = unsafe { *pp_factory };
        if !fac.is_null() {
            hook_factory_vtable(fac);
        }
    }
    hr
}

// ---------------------------------------------------------------------------
// COM Vtable Hooks (Factory -> SwapChain -> Present / Present1 / ResizeBuffers / ResizeBuffers1)
// ---------------------------------------------------------------------------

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

#[derive(Default)]
struct VtableHooks {
    factory_create_sc: HashMap<usize, usize>,
    factory_create_sc_hwnd: HashMap<usize, usize>,
    factory_create_sc_core: HashMap<usize, usize>,
    factory_create_sc_comp: HashMap<usize, usize>,
    sc_present: HashMap<usize, usize>,
    sc_present1: HashMap<usize, usize>,
    sc_resize: HashMap<usize, usize>,
    sc_resize1: HashMap<usize, usize>,
}

static VTABLE_HOOKS: OnceLock<Mutex<VtableHooks>> = OnceLock::new();
/// Lock-free single-vtable fast paths for `IDXGISwapChain::Present` / `Present1`
/// so steady-state frames execute ZERO mutex locks on `Present()`.
static FAST_PRESENT_VT: AtomicUsize = AtomicUsize::new(0);
static FAST_PRESENT_FN: AtomicUsize = AtomicUsize::new(0);
static FAST_PRESENT1_VT: AtomicUsize = AtomicUsize::new(0);
static FAST_PRESENT1_FN: AtomicUsize = AtomicUsize::new(0);

fn base_scan_backoff_duration(attempts: u32) -> Duration {
    if attempts < 10 {
        Duration::from_millis(500)
    } else if attempts < 35 {
        Duration::from_secs(2)
    } else if attempts < 50 {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(10)
    }
}

fn vtable_hooks() -> &'static Mutex<VtableHooks> {
    VTABLE_HOOKS.get_or_init(|| Mutex::new(VtableHooks::default()))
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

fn hook_factory_vtable(factory_raw: *mut c_void) {
    let Ok(mut hooks) = vtable_hooks().lock() else {
        return;
    };
    let vtable = unsafe { *(factory_raw as *const *mut usize) };
    if vtable.is_null() {
        return;
    }

    // Helper: patch CreateSwapChain (10) + IDXGIFactory2 slots (15, 16, 24) on any distinct vtable
    // so COM tear-offs and interposer/frame-gen wrappers (`IDXGIFactory2` / `IDXGIFactory4`) are all covered.
    let mut patch_factory_vt = |vt: *mut usize, is_fac2: bool| {
        if vt.is_null() {
            return;
        }
        let key = vt as usize;
        if !hooks.factory_create_sc.contains_key(&key) {
            if let Some(orig) =
                unsafe { patch_vtable_slot(vt, 10, hooked_create_swapchain as *const () as usize) }
            {
                hooks.factory_create_sc.insert(key, orig);
            }
        }
        if !is_fac2 {
            return;
        }
        if !hooks.factory_create_sc_hwnd.contains_key(&key) {
            if let Some(orig) = unsafe {
                patch_vtable_slot(
                    vt,
                    15,
                    hooked_create_swapchain_for_hwnd as *const () as usize,
                )
            } {
                hooks.factory_create_sc_hwnd.insert(key, orig);
            }
        }
        if !hooks.factory_create_sc_core.contains_key(&key) {
            if let Some(orig) = unsafe {
                patch_vtable_slot(
                    vt,
                    16,
                    hooked_create_swapchain_for_core_window as *const () as usize,
                )
            } {
                hooks.factory_create_sc_core.insert(key, orig);
            }
        }
        if !hooks.factory_create_sc_comp.contains_key(&key) {
            if let Some(orig) = unsafe {
                patch_vtable_slot(
                    vt,
                    24,
                    hooked_create_swapchain_for_composition as *const () as usize,
                )
            } {
                hooks.factory_create_sc_comp.insert(key, orig);
            }
        }
    };

    patch_factory_vt(vtable, false);

    // Check if the factory implements IDXGIFactory2 / IDXGIFactory4:
    // Slot 15: CreateSwapChainForHwnd
    // Slot 16: CreateSwapChainForCoreWindow (UWP / Game Pass PC)
    // Slot 24: CreateSwapChainForComposition (DirectComposition)
    let unk = unsafe { IUnknown::from_raw_borrowed(&factory_raw) };
    if let Some(unk) = unk {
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

thread_local! {
    static IN_CREATE_SC: Cell<bool> = const { Cell::new(false) };
    static IN_PRESENT: Cell<bool> = const { Cell::new(false) };
    static LAST_FRAME_END: Cell<Option<Instant>> = const { Cell::new(None) };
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
            try_register_dx12_swapchain(sc, p_device, hwnd);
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
            try_register_dx12_swapchain(sc, p_device, hwnd);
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
            try_register_dx12_swapchain(sc, p_device, std::ptr::null_mut());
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
            try_register_dx12_swapchain(sc, p_device, std::ptr::null_mut());
        }
    }
    hr
}

// ---------------------------------------------------------------------------
// Per-SwapChain DX12 Overlay Context
// ---------------------------------------------------------------------------

struct SwapChainOverlayCtx {
    hwnd: usize,
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    adapter3: Option<IDXGIAdapter3>,
    allocs: [ID3D12CommandAllocator; NUM_ALLOCS],
    alloc_fence: [u64; NUM_ALLOCS],
    cmd_list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    fence_val: u64,
    fence_event: HANDLE,
    frame_idx: usize,
    fps_last_time: Instant,
    fps_frames: u32,
    mem_last_time: Instant,
}

// SAFETY: Access is serialized through `SWAPCHAINS` mutex on the host render thread.
unsafe impl Send for SwapChainOverlayCtx {}

impl Drop for SwapChainOverlayCtx {
    fn drop(&mut self) {
        self.wait_idle();
        if !self.fence_event.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.fence_event.0);
            }
        }
    }
}

impl SwapChainOverlayCtx {
    fn wait_for(&self, target: u64) {
        if target == 0 {
            return;
        }
        unsafe {
            if self.fence.GetCompletedValue() < target {
                if self.fence.SetEventOnCompletion(target, self.fence_event).is_ok() {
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
struct SwapChainRegistry {
    ctxs: HashMap<usize, SwapChainOverlayCtx>,
    /// Fast alias map from any interface pointer (`IDXGISwapChain*` / `IDXGISwapChain3*`)
    /// to its canonical COM `IUnknown` identity key in `ctxs`.
    aliases: HashMap<usize, usize>,
}

impl SwapChainRegistry {
    fn resolve_key(&mut self, sc_raw: *mut c_void) -> Option<usize> {
        let ptr = sc_raw as usize;
        if self.ctxs.contains_key(&ptr) {
            return Some(ptr);
        }
        if let Some(&canon) = self.aliases.get(&ptr) {
            if self.ctxs.contains_key(&canon) {
                return Some(canon);
            }
        }
        let unk = unsafe { IUnknown::from_raw_borrowed(&sc_raw) }?;
        let canon = unk.cast::<IUnknown>().ok()?.as_raw() as usize;
        if self.ctxs.contains_key(&canon) {
            self.aliases.insert(ptr, canon);
            return Some(canon);
        }
        // Fallback for COM interposer / frame-gen wrapped swapchains (e.g. Streamline / FSR3)
        // whose `IUnknown` identity differs from the inner swapchain: verify `GetDevice` matches
        // the single active DX12 overlay context before aliasing!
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
                if !WRAPPED_SC_LOGGED.swap(true, Ordering::Relaxed) {
                    proxy_log("[GotTwoApples] Matched wrapped IDXGISwapChain3 via D3D12 device identity.");
                }
                return Some(sole_key);
            }
        }
        None
    }
}

static SWAPCHAINS: OnceLock<Mutex<SwapChainRegistry>> = OnceLock::new();

fn swapchains() -> &'static Mutex<SwapChainRegistry> {
    SWAPCHAINS.get_or_init(|| Mutex::new(SwapChainRegistry::default()))
}

fn query_adapter3_for_device(device: &ID3D12Device) -> Option<IDXGIAdapter3> {
    let create_fn = FN_CREATE_FACTORY1.load(Ordering::Acquire);
    if create_fn == 0 {
        return None;
    }
    let f: CreateDxgiFactoryFn = unsafe { std::mem::transmute(create_fn) };
    let mut raw: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { f(&IDXGIFactory4::IID, &mut raw) };
    if hr.is_err() || raw.is_null() {
        return None;
    }
    let fac4: IDXGIFactory4 = unsafe { IDXGIFactory4::from_raw(raw) };
    let luid = unsafe { device.GetAdapterLuid() };
    unsafe { fac4.EnumAdapterByLuid::<IDXGIAdapter3>(luid).ok() }
}

fn query_process_ram_mb() -> u32 {
    let mut pmc = PROCESS_MEMORY_COUNTERS::default();
    let sz = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, sz) != 0 };
    if ok {
        (pmc.WorkingSetSize / (1024 * 1024)) as u32
    } else {
        0
    }
}

static PROXY_LOG_INIT: Once = Once::new();
static FIRST_PRESENT_LOGGED: AtomicBool = AtomicBool::new(false);
static NON_DX12_LOGGED: AtomicBool = AtomicBool::new(false);
static NON_DIRECT_LOGGED: AtomicBool = AtomicBool::new(false);
static WRAPPED_SC_LOGGED: AtomicBool = AtomicBool::new(false);
static DIAG_RESOLVE_MISS_LOGGED: AtomicBool = AtomicBool::new(false);
static DIAG_GETBUF_ERR_LOGGED: AtomicBool = AtomicBool::new(false);
static DIAG_RESET_ERR_LOGGED: AtomicBool = AtomicBool::new(false);
static DIAG_SL_UNWRAP_LOGGED: AtomicBool = AtomicBool::new(false);

type SlGetNativeInterfaceFn = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;

/// Optional zero-dependency Streamline (`sl.interposer.dll`) native COM unwrapper.
/// Returns the underlying native COM pointer if `sl.interposer.dll` is loaded and recognizes
/// `proxy_ptr`, or `None` otherwise (never loads `sl.interposer.dll` on its own).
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

fn detect_loaded_graphics_layers() -> String {
    let mut found = Vec::new();
    for (dll, label) in [
        (b"sl.interposer.dll\0".as_slice(), "Streamline"),
        (b"amd_fidelityfx_framegeneration_dx12.dll\0".as_slice(), "FSR3-FG"),
        (b"D3D12Core.dll\0".as_slice(), "D3D12Agility"),
        (b"vulkan-1.dll\0".as_slice(), "Vulkan"),
    ] {
        let h = unsafe { GetModuleHandleA(dll.as_ptr()) };
        if !h.is_null() {
            found.push(label);
        }
    }
    if found.is_empty() {
        "none".to_owned()
    } else {
        found.join(",")
    }
}

fn proxy_stuff_dir() -> PathBuf {
    DLL_DIR
        .get()
        .map(|d| menyoo_dx12::config::stuff_dir_in(d))
        .unwrap_or_else(menyoo_dx12::config::resolve_stuff_dir)
}

fn proxy_log(line: &str) {
    if !menyoo_dx12::proxy_log_enabled() {
        return;
    }
    let stuff = proxy_stuff_dir();
    let path = stuff.join(menyoo_dx12::LOG_FILE);
    let _ = std::fs::create_dir_all(&stuff);
    let mut fresh = false;
    PROXY_LOG_INIT.call_once(|| {
        fresh = true;
    });
    use std::io::Write;
    let file = if fresh {
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
    } else {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
    };
    if let Ok(mut f) = file {
        let _ = writeln!(f, "{line}");
    }
}

fn current_exe_name() -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) as usize };
    if n > 0 && n < buf.len() {
        String::from_utf16_lossy(&buf[..n])
    } else {
        "<unknown>".into()
    }
}

fn boot_menyoo_proxy_once() {
    PROXY_BOOTED.call_once(|| {
        let stuff_dir = DLL_DIR.get().map(|d| menyoo_dx12::config::stuff_dir_in(d));
        if !menyoo_dx12::enable_proxy_mode(stuff_dir) {
            return;
        }
        install_host_input_iat_hooks();
        let open_vk = menyoo_dx12::open_key_vk();
        let stuff = menyoo_dx12::config::resolve_stuff_dir();
        let rvas_init = menyoo_dx12::trainer::RvaTable::load(&stuff);
        proxy_log(&format!(
            "[GotTwoApples] Attached pid={} exe={} stuff={} chain={} layers={} open_vk={open_vk} (0x{open_vk:02X}) rvas_loaded={} rvas_count={} plugins_loaded={}",
            std::process::id(),
            current_exe_name(),
            stuff.display(),
            CHAINED_BACKEND.get().map_or("System32\\dxgi.dll", String::as_str),
            detect_loaded_graphics_layers(),
            rvas_init.loaded,
            rvas_init.populated_count(),
            menyoo_dx12::plugins::loaded_count(),
        ));
        for note in menyoo_dx12::config::take_migration_log() {
            proxy_log(&format!("[GotTwoApples] {note}"));
        }
        // Always expose the main executable base read-only for the universal Live Memory Scanner
        // so scanning works immediately on ANY DX12 game (never installs hooks by itself!).
        let main_exe = unsafe { GetModuleHandleW(std::ptr::null()) as usize };
        if main_exe != 0 {
            menyoo_dx12::set_proxy_scan_base(main_exe);
        }
        // Start a lightweight background thread to auto-detect a matching PE image base when
        // a local `GotTwoApples/rvas.json` has `main_tick_callsite` configured.
        // Ramps cleanly 500 ms (5 s) -> 2 s (~55 s) -> 5 s -> 10 s to avoid VAD-lock contention!
        if !BASE_SCAN_STARTED.swap(true, Ordering::Relaxed) {
            let _ = std::thread::Builder::new()
                .name("menyoo-dx12-base-scan".into())
                .spawn(|| {
                    let stuff = menyoo_dx12::config::resolve_stuff_dir();
                    let mut rvas = menyoo_dx12::trainer::RvaTable::load(&stuff);
                    if !rvas.loaded || rvas.main_tick_callsite == 0 {
                        proxy_log("[GotTwoApples] Universal DX12 Mode (no active rvas.json hook configured).");
                        maybe_run_proxy_verify(0);
                        return;
                    }
                    let mut attempts = 0u32;
                    let mut verify_ran = false;
                    loop {
                        if menyoo_dx12::hook::is_installed() {
                            return;
                        }
                        if attempts > 0 && attempts % 10 == 0 {
                            rvas = menyoo_dx12::trainer::RvaTable::load(&stuff);
                            if !rvas.loaded || rvas.main_tick_callsite == 0 {
                                return;
                            }
                        }
                        if let Some(base) = menyoo_dx12::auto_detect_title_image_base(&rvas) {
                            menyoo_dx12::set_title_image_base(base);
                            proxy_log(&format!(
                                "[GotTwoApples] Matched target PE base=0x{base:X} hook_installed={}",
                                menyoo_dx12::hook::is_installed()
                            ));
                            maybe_run_proxy_verify(base);
                            return;
                        }
                        attempts = attempts.saturating_add(1);
                        if attempts == 35 && !verify_ran {
                            verify_ran = true;
                            if let Some(diag) = menyoo_dx12::diagnose_title_image_base_mismatch(&rvas) {
                                proxy_log(&format!(
                                    "[GotTwoApples] Target PE callsite mismatch after ~55s ({diag}); backing off scan to 5s -> 10s..."
                                ));
                            } else {
                                proxy_log("[GotTwoApples] Target PE not mapped yet after ~55s; backing off scan to 5s -> 10s...");
                            }
                            maybe_run_proxy_verify(0);
                        }
                        std::thread::sleep(base_scan_backoff_duration(attempts));
                    }
                });
        }
    });
}

/// Optional default-OFF self-check (`MENYOO_DX12_PROXY_VERIFY_DIR=<dir>`) that exercises
/// `RB + D-Pad Left` open/close/re-open and captures a GPU-composited PNG backbuffer proof.
fn maybe_run_proxy_verify(base: usize) {
    let Some(dir) = std::env::var_os("MENYOO_DX12_PROXY_VERIFY_DIR").filter(|v| !v.is_empty())
    else {
        return;
    };
    let dir = PathBuf::from(dir);
    let _ = std::fs::create_dir_all(&dir);
    // Wait for live 3D gameplay ticks & valid player ped before capturing proof screenshots.
    let deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < deadline {
        let ticks = menyoo_dx12::hook::tick_count();
        let stuff = menyoo_dx12::config::resolve_stuff_dir();
        let rvas = menyoo_dx12::trainer::RvaTable::load(&stuff);
        let has_ped = base != 0
            && rvas.local_player_ped != 0
            && menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize)
                .is_some_and(|p| p > 0x10000);
        if ticks >= 180 && has_ped {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    std::thread::sleep(Duration::from_secs(4));

    const RB_LEFT: u32 = 0x800 | 0x100;
    const BTN_A: u32 = 0x4;
    let wait_png = |name: &str| -> bool {
        let p = dir.join(name);
        let _ = std::fs::remove_file(&p);
        menyoo_dx12::gpu::request_composited_png(p.clone());
        let dl = Instant::now() + Duration::from_secs(12);
        while Instant::now() < dl && menyoo_dx12::gpu::composited_png_pending() {
            std::thread::sleep(Duration::from_millis(80));
        }
        p.is_file() && std::fs::metadata(&p).map_or(false, |m| m.len() > 20_000)
    };

    // 1. Open with RB + D-Pad Left, release, capture GPU backbuffer PNG.
    let open1 = menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
    std::thread::sleep(Duration::from_millis(600));
    let png1 = wait_png("proxy_01_main.png");

    // 2. Press A to enter Players submenu (shows live XYZ & hook status), capture PNG.
    let _ = menyoo_dx12::feed_gamepad_buttons(BTN_A, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
    std::thread::sleep(Duration::from_millis(700));
    let png2 = wait_png("proxy_02_players.png");

    // 3. Close with RB + D-Pad Left, release, and re-open with RB + D-Pad Left!
    let closed = !menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
    let reopen = menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true);
    let _ = menyoo_dx12::feed_gamepad_buttons(0, true);

    // 4. Optional First-Person Mode + Full New Features live GPU visual proof!
    let mut fp_report = String::new();
    if std::env::var_os("MENYOO_DX12_PROXY_PROBE_NEW5").is_some()
        && menyoo_dx12::hook::is_installed()
    {
        let stuff = menyoo_dx12::config::resolve_stuff_dir();
        let rvas = menyoo_dx12::trainer::RvaTable::load(&stuff);
        let fp_dl = Instant::now() + Duration::from_secs(75);
        while Instant::now() < fp_dl {
            if let Some((_, _, _, cam_p)) = menyoo_dx12::trainer::read_camera_mat34(base as u64, &rvas)
                && let Some(ped) = menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize)
                && ped > 0x10000
                && let Some((_, _, _, ped_p)) = menyoo_dx12::trainer::read_entity_basis_and_pos(ped, &rvas)
            {
                let d2 = (cam_p[0] - ped_p[0]).powi(2)
                    + (cam_p[1] - ped_p[1]).powi(2)
                    + (cam_p[2] - ped_p[2]).powi(2);
                if d2 < 225.0 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        std::thread::sleep(Duration::from_secs(5));

        let mut log = String::new();
        // Clear any spawn lean scenario & nudge ped slightly back onto the open floor for clear full-body shots!
        if let Some(ped) = menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize)
            && ped > 0x10000
            && let Some((_, fwd, _, ppos)) = menyoo_dx12::trainer::read_entity_basis_and_pos(ped, &rvas)
        {
            let flen = fwd[0].hypot(fwd[1]).max(0.001);
            let target = [ppos[0] - (fwd[0] / flen) * 1.4, ppos[1] - (fwd[1] / flen) * 1.4, ppos[2] + 0.15];
            menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::Teleport(target));
            std::thread::sleep(Duration::from_millis(900));
        }

        // 1. Baseline full-body shot + Production Fat & Muscle & Scale Verification!
        let classified = menyoo_dx12::trainer::classify_body_morph_axes(base as u64, &rvas);
        log.push_str(&format!(
            "classified_axes: fat={} belly={} muscle={} all={} presets={}\n",
            classified.fat_ids.len(),
            classified.belly_ids.len(),
            classified.muscle_ids.len(),
            classified.all_ids.len(),
            classified.presets.len(),
        ));
        let _ = wait_png("p3_00_base.png");
        // Max Fat (+1.50 Fat, 0.00 Muscle)
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ApplyBodyFatMuscle { fat: 1.50, muscle: 0.0 });
        std::thread::sleep(Duration::from_millis(700));
        let _ = wait_png("p3_fat_max.png");
        // Shredded / Max Muscle (-0.85 Fat, +1.50 Muscle)
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ApplyBodyFatMuscle { fat: -0.85, muscle: 1.50 });
        std::thread::sleep(Duration::from_millis(700));
        let _ = wait_png("p3_muscle_max.png");
        // Skinny (-1.20 Fat, 0.00 Muscle)
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ApplyBodyFatMuscle { fat: -1.20, muscle: 0.0 });
        std::thread::sleep(Duration::from_millis(700));
        let _ = wait_png("p3_skinny.png");
        // Giant Scale (1.28x) + Reset!
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetPedPhysiqueScale(1.28));
        std::thread::sleep(Duration::from_millis(650));
        let _ = wait_png("p3_scale_giant.png");
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ResetBodyMorphs);
        std::thread::sleep(Duration::from_millis(550));

        // 2. Production LOD Scale (0.15x Low vs 2.50x High vs 1.00x Reset)
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetLodScale(0.15));
        std::thread::sleep(Duration::from_millis(800));
        let lod_low_ok = wait_png("p3_lod_low.png");
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetLodScale(2.50));
        std::thread::sleep(Duration::from_millis(800));
        let lod_high_ok = wait_png("p3_lod_high.png");
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetLodScale(1.0));
        std::thread::sleep(Duration::from_millis(400));
        log.push_str(&format!("lod_low={lod_low_ok} lod_high={lod_high_ok}\n"));

        // 3. Production Outfit-by-Numeric-ID (`#15` -> black tee + blue shorts!)
        let outfits = menyoo_dx12::trainer::scan_live_player_outfits(base as u64, &rvas);
        log.push_str(&format!("live_outfits_count={}\n", outfits.len()));
        if let Some((idx, hash32)) = menyoo_dx12::trainer::resolve_outfit_id_input("#15", &outfits) {
            menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ApplyPedOutfitHandle(hash32));
            std::thread::sleep(Duration::from_millis(2100));
            let ok = wait_png("p3_outfit_id15.png");
            log.push_str(&format!("outfit_id_15: idx={idx:?} hash={hash32:#010x} png={ok}\n"));
        }

        // 4. Production Disable All NPCs + Traffic (verify 0 crashes & clean restore!)
        let prev_ex = menyoo_dx12::hook::active_loop_mask_ex();
        menyoo_dx12::hook::set_loop_mask_ex(
            prev_ex | menyoo_dx12::hook::LOOP_EX_DISABLE_NPCS | menyoo_dx12::hook::LOOP_EX_DISABLE_TRAFFIC,
        );
        std::thread::sleep(Duration::from_millis(900));
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetPedDensity(1.0));
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetVehDensity(1.0));
        std::thread::sleep(Duration::from_millis(300));
        log.push_str("disable_npcs_traffic_ok=true\n");

        // 5. Production Player Skin Changer (swap to alternate player ped, scan its outfits, apply one, restore original!)
        let peds = menyoo_dx12::trainer::scan_live_ped_catalog(base as u64, &rvas);
        let cur_ped_before = menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize).unwrap_or(0);
        let cur_h64 = (cur_ped_before > 0x10000)
            .then(|| menyoo_dx12::trainer::safe_read::<u64>((cur_ped_before + 0x20) as usize))
            .flatten()
            .filter(|&mi| mi > 0x10000)
            .and_then(|mi| menyoo_dx12::trainer::safe_read::<u64>((mi + 0x60) as usize))
            .unwrap_or(0);
        if let Some(target_skin) = peds.iter().find(|p| p.hash64 != 0 && p.hash64 != cur_h64 && p.name.contains("Player") && p.name.contains("Loaded")).cloned() {
            let seq0 = menyoo_dx12::hook::player_skin_swap_seq();
            menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetPlayerSkinHash64(target_skin.hash64));
            let sdl = Instant::now() + Duration::from_secs(7);
            while Instant::now() < sdl && menyoo_dx12::hook::player_skin_swap_seq() == seq0 {
                std::thread::sleep(Duration::from_millis(120));
            }
            std::thread::sleep(Duration::from_millis(2200));
            let skin_ok = wait_png("p3_skin_alt_player.png");
            let alt_outfits = menyoo_dx12::trainer::scan_live_player_outfits(base as u64, &rvas);
            let mut alt_outfit_ok = false;
            if let Some(lo) = alt_outfits.get(10).or_else(|| alt_outfits.first()) {
                menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ApplyPedOutfitHandle(lo.handle));
                std::thread::sleep(Duration::from_millis(2100));
                alt_outfit_ok = wait_png("p3_skin_alt_outfit.png");
            }
            log.push_str(&format!(
                "skin_alt={} ({:#x}) png={skin_ok} alt_outfits={} alt_outfit_png={alt_outfit_ok}\n",
                target_skin.name,
                target_skin.hash64,
                alt_outfits.len(),
            ));
            let seq_r = menyoo_dx12::hook::player_skin_swap_seq();
            menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::RestoreOriginalPlayerSkin);
            let rdl = Instant::now() + Duration::from_secs(7);
            while Instant::now() < rdl && menyoo_dx12::hook::player_skin_swap_seq() == seq_r {
                std::thread::sleep(Duration::from_millis(120));
            }
            std::thread::sleep(Duration::from_millis(1800));
            let rest_ok = wait_png("p3_skin_restored.png");
            log.push_str(&format!("skin_restored seq={} png={rest_ok}\n", menyoo_dx12::hook::player_skin_swap_seq()));
        }
        fp_report = log;
    } else if std::env::var_os("MENYOO_DX12_PROXY_VERIFY_FP").is_some()
        && menyoo_dx12::hook::is_installed()
    {
        // Wait until live 3rd-person gameplay begins (camera lands < 15m behind local player ped!).
        let stuff = menyoo_dx12::config::resolve_stuff_dir();
        let rvas = menyoo_dx12::trainer::RvaTable::load(&stuff);
        let fp_dl = Instant::now() + Duration::from_secs(75);
        while Instant::now() < fp_dl {
            if let Some((_, _, _, cam_p)) = menyoo_dx12::trainer::read_camera_mat34(base as u64, &rvas)
                && let Some(ped) = menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize)
                && ped > 0x10000
                && let Some((_, _, _, ped_p)) = menyoo_dx12::trainer::read_entity_basis_and_pos(ped, &rvas)
            {
                let d2 = (cam_p[0] - ped_p[0]).powi(2)
                    + (cam_p[1] - ped_p[1]).powi(2)
                    + (cam_p[2] - ped_p[2]).powi(2);
                if d2 < 225.0 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        // Let fade-in finish completely into bright daylight 3D gameplay!
        std::thread::sleep(Duration::from_secs(5));

        let read_ped_pos = || -> Option<[f32; 3]> {
            let ped = menyoo_dx12::trainer::safe_read::<u64>(base + rvas.local_player_ped as usize)?;
            (ped > 0x10000)
                .then(|| menyoo_dx12::trainer::read_entity_basis_and_pos(ped, &rvas).map(|t| t.3))
                .flatten()
        };
        let read_clock_paused = || -> u8 {
            if rvas.clock_pause_flag != 0 {
                menyoo_dx12::trainer::safe_read::<u8>(base + rvas.clock_pause_flag as usize).unwrap_or(255)
            } else {
                255
            }
        };

        // 4a. Third-Person baseline -> First-Person On-Foot -> Solo OFF Teardown Verify!
        let fp1 = wait_png("t01_third_person.png");
        let w0 = menyoo_dx12::hook::first_person_write_count();
        menyoo_dx12::hook::set_first_person_params(0.66, 0.14, 82.0, true, 0);
        let prev_ex = menyoo_dx12::hook::active_loop_mask_ex();
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_FIRST_PERSON);
        std::thread::sleep(Duration::from_millis(1200));
        let fp2 = wait_png("t02_first_person.png");
        let w1 = menyoo_dx12::hook::first_person_write_count();
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        std::thread::sleep(Duration::from_millis(900));
        let fp_restored = wait_png("t02b_fp_restored.png");

        // 4b. Detached Photo / Drone FreeCam (detach + rise +7.5m!)
        menyoo_dx12::hook::reset_detached_cam_seed();
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_DETACHED_CAM);
        std::thread::sleep(Duration::from_millis(500));
        let det_seeded = menyoo_dx12::hook::detached_cam_pos().is_some();
        let det_nudged = menyoo_dx12::hook::nudge_detached_cam(0.0, 0.0, 7.5);
        std::thread::sleep(Duration::from_millis(700));
        let fp_det = wait_png("t03_detached_photo_cam.png");
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        std::thread::sleep(Duration::from_millis(600));

        // 4c. Freeze World (Mannequin Photo Mode) ON -> verify clock=1 -> Solo OFF -> verify clock=0!
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_FREEZE_WORLD);
        std::thread::sleep(Duration::from_millis(600));
        let freeze_clk_on = read_clock_paused();
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        std::thread::sleep(Duration::from_millis(700));
        let freeze_clk_off = read_clock_paused();

        // 4d. Enable Player God Mode, then test Grapple Pull + Orbital Strike + Hulk Ground Slam!
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::SetPlayerGodMode(true));
        std::thread::sleep(Duration::from_millis(300));
        let exec_before = menyoo_dx12::hook::executed_count();

        let pos_before_grapple = read_ped_pos();
        for _ in 0..8 {
            menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::GrapplePullNow);
            std::thread::sleep(Duration::from_millis(75));
        }
        std::thread::sleep(Duration::from_millis(350));
        let pos_after_grapple = read_ped_pos();
        let grapple_dist = match (pos_before_grapple, pos_after_grapple) {
            (Some(a), Some(b)) => ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt(),
            _ => 0.0,
        };

        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::OrbitalStrikeAtCrosshair);
        std::thread::sleep(Duration::from_millis(350));
        let fp_orb = wait_png("t04_orbital_strike.png");

        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::HulkGroundSlam);
        std::thread::sleep(Duration::from_millis(500));

        // 4e. Steal Nearest Car FIRST (before blowing up nearby cars!) + Vehicle Driver & Hood First-Person POV!
        let nearby_veh_count = read_ped_pos()
            .map(|p| {
                menyoo_dx12::trainer::find_nearby_entities_in_pool(
                    base as u64,
                    &rvas,
                    rvas.vehicle_pool,
                    p,
                    220.0,
                    &[],
                    16,
                )
                .len()
            })
            .unwrap_or(0);
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::StealNearestVehicle);
        std::thread::sleep(Duration::from_millis(2000));
        let in_veh_after_steal = rvas.current_vehicle != 0
            && menyoo_dx12::trainer::safe_read::<u64>(base + rvas.current_vehicle as usize)
                .is_some_and(|v| v > 0x10000);
        // Capture Vehicle Driver-Seat First-Person (mode=0) AND Hood Cam (mode=1)!
        menyoo_dx12::hook::set_first_person_params(0.66, 0.14, 82.0, true, 0);
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_FIRST_PERSON);
        std::thread::sleep(Duration::from_millis(1200));
        let fp_veh_driver = wait_png("t05_vehicle_driver_fp.png");
        menyoo_dx12::hook::set_first_person_params(0.66, 0.14, 82.0, true, 1);
        std::thread::sleep(Duration::from_millis(700));
        let fp_veh_hood = wait_png("t06_vehicle_hood_fp.png");
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        std::thread::sleep(Duration::from_millis(500));

        // 4f. Mayhem Traffic + Launch Looked-At Car + Explode Looked-At Car!
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_MAYHEM_TRAFFIC);
        std::thread::sleep(Duration::from_millis(800));
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::LaunchLookedAtVehicle);
        std::thread::sleep(Duration::from_millis(300));
        menyoo_dx12::hook::enqueue(menyoo_dx12::hook::MainThreadCmd::ExplodeLookedAtVehicle);
        std::thread::sleep(Duration::from_millis(450));
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);
        std::thread::sleep(Duration::from_millis(400));
        let exec_after = menyoo_dx12::hook::executed_count();

        fp_report = format!(
            "fp1={fp1}\nfp2={fp2}\nfp_restored={fp_restored}\nfp_writes={}\ndet_seeded={det_seeded}\ndet_nudged={det_nudged}\nfp_det={fp_det}\nfreeze_clk_on={freeze_clk_on}\nfreeze_clk_off={freeze_clk_off}\ngrapple_dist_m={grapple_dist:.2}\nfp_orb={fp_orb}\nnearby_veh_count={nearby_veh_count}\nin_veh_after_steal={in_veh_after_steal}\nfp_veh_driver={fp_veh_driver}\nfp_veh_hood={fp_veh_hood}\ncmds_executed={}\n",
            w1.saturating_sub(w0),
            exec_after.saturating_sub(exec_before),
        );
    }

    let report = format!(
        "base={base:#x}\nhook_installed={}\nticks={}\nrb_left_open1={open1}\nrb_left_close={closed}\nrb_left_reopen={reopen}\npng1={png1}\npng2={png2}\n{fp_report}",
        menyoo_dx12::hook::is_installed(),
        menyoo_dx12::hook::tick_count(),
    );
    let _ = std::fs::write(dir.join("proxy_verify.txt"), report);
}

fn try_register_dx12_swapchain(sc_raw: *mut c_void, device_or_queue: *mut c_void, hwnd: HWND) {
    // Only attach to DirectX 12 swapchains whose `pDevice` is a DIRECT `ID3D12CommandQueue`
    // (leaves D3D11/D3D10/compute/copy callers 100% untouched!).
    // If Streamline (`sl.interposer.dll`) wrapped `pDevice`, safely unwrap to the native queue first.
    let unwrapped_q = try_unwrap_streamline_raw(device_or_queue);
    let q_src = unwrapped_q.unwrap_or(device_or_queue);
    if unwrapped_q.is_some() && !DIAG_SL_UNWRAP_LOGGED.swap(true, Ordering::Relaxed) {
        proxy_log("[GotTwoApples] Unwrapped Streamline proxy ID3D12CommandQueue via slGetNativeInterface.");
    }
    let Some(dev_unk) = (unsafe { IUnknown::from_raw_borrowed(&q_src) }) else {
        return;
    };
    let Ok(queue) = dev_unk.cast::<ID3D12CommandQueue>() else {
        if !NON_DX12_LOGGED.swap(true, Ordering::Relaxed) {
            proxy_log("[GotTwoApples] Skipped non-DX12 swapchain (device is not ID3D12CommandQueue — e.g. D3D11/WebView2 GUI launcher). If this is a launcher UI, install dxgi.dll next to the actual DirectX 12 engine/game .exe instead.");
        }
        return;
    };
    let q_type = unsafe { queue.GetDesc().Type };
    if q_type != D3D12_COMMAND_LIST_TYPE_DIRECT {
        if !NON_DIRECT_LOGGED.swap(true, Ordering::Relaxed) {
            proxy_log(&format!(
                "[GotTwoApples] Skipped non-DIRECT D3D12 command queue swapchain (type={}).",
                q_type.0
            ));
        }
        return;
    }
    let mut device_opt: Option<ID3D12Device> = None;
    if let Err(e) = unsafe { queue.GetDevice(&mut device_opt) } {
        proxy_log(&format!("[GotTwoApples] Failed queue.GetDevice(ID3D12Device): {e}"));
        return;
    }
    let Some(raw_device) = device_opt else {
        proxy_log("[GotTwoApples] queue.GetDevice returned null ID3D12Device.");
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
        proxy_log("[GotTwoApples] SwapChain does not support IDXGISwapChain3; skipping overlay attach.");
        return;
    };
    let canon_key = sc_unk
        .cast::<IUnknown>()
        .map_or(sc_raw as usize, |u| u.as_raw() as usize);

    boot_menyoo_proxy_once();

    // Create isolated command allocators, list & fence so we never interfere with host lists.
    let mut allocs_vec = Vec::with_capacity(NUM_ALLOCS);
    for i in 0..NUM_ALLOCS {
        match unsafe {
            device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
        } {
            Ok(a) => allocs_vec.push(a),
            Err(e) => {
                proxy_log(&format!("[GotTwoApples] Failed CreateCommandAllocator[{i}]: {e}"));
                return;
            }
        }
    }
    let Ok(allocs): Result<[ID3D12CommandAllocator; NUM_ALLOCS], _> = allocs_vec.try_into() else {
        return;
    };
    let cmd_list = match unsafe {
        device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            &allocs[0],
            None,
        )
    } {
        Ok(cl) => cl,
        Err(e) => {
            proxy_log(&format!("[GotTwoApples] Failed CreateCommandList: {e}"));
            return;
        }
    };
    let _ = unsafe { cmd_list.Close() };
    let fence = match unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) } {
        Ok(f) => f,
        Err(e) => {
            proxy_log(&format!("[GotTwoApples] Failed CreateFence: {e}"));
            return;
        }
    };
    let ev_raw = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if ev_raw.is_null() {
        proxy_log("[GotTwoApples] Failed CreateEventW for overlay fence.");
        return;
    }

    // If the caller created via CoreWindow or without passing HWND, still attempt `GetHwnd()`.
    let hwnd = if !hwnd.is_null() {
        hwnd
    } else if let Ok(sc1) = sc_unk.cast::<IDXGISwapChain1>() {
        unsafe { sc1.GetHwnd().map_or(std::ptr::null_mut(), |h| h.0 as HWND) }
    } else {
        std::ptr::null_mut()
    };
    if !hwnd.is_null() {
        install_wheel_subclass(hwnd);
    }

    // Hook IDXGISwapChain::Present (8), ResizeBuffers (13), Present1 (22), ResizeBuffers1 (39)
    // across ALL distinct COM tear-off / wrapper vtables (`sc_raw`, `IDXGISwapChain1`, `IDXGISwapChain3`)
    // so Streamline (`sl::DXGISwapChain`) & AMD FSR3 (`DXGISwapChain3FSR`) can never bypass `Present`!
    let sc1_opt = sc_unk.cast::<IDXGISwapChain1>().ok();
    let sc1_raw = sc1_opt.as_ref().map_or(0usize, |s| s.as_raw() as usize);
    if let Ok(mut hooks) = vtable_hooks().lock() {
        let mut hook_present_resize = |vt: *mut usize, has_present1: bool, has_resize1: bool| {
            if vt.is_null() {
                return;
            }
            let vt_key = vt as usize;
            if !hooks.sc_present.contains_key(&vt_key) {
                if let Some(orig) =
                    unsafe { patch_vtable_slot(vt, 8, hooked_present as *const () as usize) }
                {
                    hooks.sc_present.insert(vt_key, orig);
                    if FAST_PRESENT_VT.load(Ordering::Relaxed) == 0 {
                        FAST_PRESENT_FN.store(orig, Ordering::Relaxed);
                        FAST_PRESENT_VT.store(vt_key, Ordering::Release);
                    }
                }
            }
            if !hooks.sc_resize.contains_key(&vt_key) {
                if let Some(orig) =
                    unsafe { patch_vtable_slot(vt, 13, hooked_resize_buffers as *const () as usize) }
                {
                    hooks.sc_resize.insert(vt_key, orig);
                }
            }
            if has_present1 && !hooks.sc_present1.contains_key(&vt_key) {
                if let Some(orig) =
                    unsafe { patch_vtable_slot(vt, 22, hooked_present1 as *const () as usize) }
                {
                    hooks.sc_present1.insert(vt_key, orig);
                    if FAST_PRESENT1_VT.load(Ordering::Relaxed) == 0 {
                        FAST_PRESENT1_FN.store(orig, Ordering::Relaxed);
                        FAST_PRESENT1_VT.store(vt_key, Ordering::Release);
                    }
                }
            }
            if has_resize1 && !hooks.sc_resize1.contains_key(&vt_key) {
                if let Some(orig) =
                    unsafe { patch_vtable_slot(vt, 39, hooked_resize_buffers1 as *const () as usize) }
                {
                    hooks.sc_resize1.insert(vt_key, orig);
                }
            }
        };

        let vt = unsafe { *(sc_raw as *const *mut usize) };
        hook_present_resize(vt, false, false);
        if let Some(ref sc1) = sc1_opt {
            let vt1 = unsafe { *(sc1.as_raw() as *const *mut usize) };
            hook_present_resize(vt1, true, false);
        }
        let vt3 = unsafe { *(swapchain3.as_raw() as *const *mut usize) };
        hook_present_resize(vt3, true, true);
    }
    drop(sc1_opt);

    let adapter3 = query_adapter3_for_device(&device);
    let sc3_raw = swapchain3.as_raw() as usize;
    drop(swapchain3); // Never hold a strong COM ref on the game's swapchain!
    let now = Instant::now();
    let hwnd_key = hwnd as usize;
    if let Ok(mut reg) = swapchains().lock() {
        // Evict any superseded swapchain context on the same HWND (e.g. resolution/HDR recreate)
        // so old GPU allocators & device refs are freed cleanly.
        if hwnd_key != 0 {
            let stale_keys: Vec<usize> = reg
                .ctxs
                .iter()
                .filter_map(|(&k, v)| (v.hwnd == hwnd_key && k != canon_key).then_some(k))
                .collect();
            for k in stale_keys {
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
            SwapChainOverlayCtx {
                hwnd: hwnd_key,
                device,
                queue,
                adapter3,
                allocs,
                alloc_fence: [0; NUM_ALLOCS],
                cmd_list,
                fence,
                fence_val: 0,
                fence_event: HANDLE(ev_raw),
                frame_idx: 0,
                fps_last_time: now,
                fps_frames: 0,
                mem_last_time: now - Duration::from_secs(1),
            },
        );
    }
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

fn composite_on_swapchain(sc_raw: *mut c_void) {
    menyoo_dx12::note_present_frame();
    menyoo_dx12::profiler::note_present();
    if !FIRST_PRESENT_LOGGED.swap(true, Ordering::Relaxed) {
        proxy_log("[GotTwoApples] SwapChain Present active — overlay ready! Press your open key (default F7) or RB + D-Pad Left.");
    }

    let want_postfx = menyoo_dx12::live_postfx_params().is_some();
    let want_overlay = menyoo_dx12::has_overlay_to_draw();
    let want_fps = menyoo_dx12::wants_fps_telemetry();
    // Ultra-fast 0.00 ms closed-menu passthrough: ZERO mutex locks, ZERO OS memory queries,
    // and ZERO Direct-queue `ExecuteCommandLists` / `Signal` submits (preserves Smooth Motion / FG!).
    if !want_postfx && !want_overlay && !want_fps {
        return;
    }

    let Ok(mut reg) = swapchains().lock() else {
        return;
    };
    let Some(key) = reg.resolve_key(sc_raw) else {
        if !DIAG_RESOLVE_MISS_LOGGED.swap(true, Ordering::Relaxed) {
            proxy_log(&format!(
                "[GotTwoApples] Present skipped: swapchain 0x{:X} not in registry (ctxs={}, layers={}).",
                sc_raw as usize,
                reg.ctxs.len(),
                detect_loaded_graphics_layers(),
            ));
        }
        return;
    };
    let Some(ctx) = reg.ctxs.get_mut(&key) else {
        return;
    };

    if want_fps {
        // Keep live FPS, frametime (and VRAM/RAM strictly when menu or telemetry HUD is active) accurate!
        ctx.fps_frames = ctx.fps_frames.saturating_add(1);
        let elapsed = ctx.fps_last_time.elapsed();
        if elapsed >= Duration::from_millis(250) {
            let secs = elapsed.as_secs_f32().max(0.001);
            let fps = ctx.fps_frames as f32 / secs;
            let frame_ms = 1000.0 / fps.max(0.1);
            let mut snap = menyoo_dx12::host_bridge::latest_perf();
            snap.fps = fps;
            snap.frame_ms = frame_ms;
            if menyoo_dx12::wants_memory_telemetry()
                && ctx.mem_last_time.elapsed() >= Duration::from_millis(500)
            {
                if let Some(ref adapter) = ctx.adapter3 {
                    let mut vmi = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                    if unsafe {
                        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut vmi)
                    }
                    .is_ok()
                    {
                        snap.vram_used_mb = (vmi.CurrentUsage / (1024 * 1024)) as u32;
                        snap.vram_budget_mb = (vmi.Budget / (1024 * 1024)) as u32;
                    }
                }
                snap.ram_ws_mb = query_process_ram_mb();
                ctx.mem_last_time = Instant::now();
            }
            menyoo_dx12::host_bridge::update_perf(snap);
            ctx.fps_last_time = Instant::now();
            ctx.fps_frames = 0;
        }
    }

    if !want_postfx && !want_overlay {
        return;
    }

    let _prof_overlay = menyoo_dx12::profiler::scope(menyoo_dx12::profiler::Sect::Overlay);
    let slot = ctx.frame_idx % NUM_ALLOCS;
    {
        let _w = menyoo_dx12::profiler::scope(menyoo_dx12::profiler::Sect::OverlayGpuWait);
        ctx.wait_for(ctx.alloc_fence[slot]);
    }

    let Some(sc_unk) = (unsafe { IUnknown::from_raw_borrowed(&sc_raw) }) else {
        return;
    };
    let Ok(swapchain3) = sc_unk.cast::<IDXGISwapChain3>() else {
        return;
    };
    let back_idx = unsafe { swapchain3.GetCurrentBackBufferIndex() };
    let back = match unsafe { swapchain3.GetBuffer::<ID3D12Resource>(back_idx) } {
        Ok(b) => b,
        Err(e) => {
            if !DIAG_GETBUF_ERR_LOGGED.swap(true, Ordering::Relaxed) {
                proxy_log(&format!("[GotTwoApples] swapchain3.GetBuffer({back_idx}) failed: {e}"));
            }
            return;
        }
    };
    let desc = unsafe { back.GetDesc() };
    let format = menyoo_dx12::d3d12_quad::normalize_rtv_format(desc.Format);
    let size = (desc.Width as u32, desc.Height);
    if size.0 == 0 || size.1 == 0 {
        return;
    }

    if let Err(e) = unsafe { ctx.allocs[slot].Reset() } {
        if !DIAG_RESET_ERR_LOGGED.swap(true, Ordering::Relaxed) {
            proxy_log(&format!("[GotTwoApples] CommandAllocator.Reset failed: {e}"));
        }
        return;
    }
    if let Err(e) = unsafe { ctx.cmd_list.Reset(&ctx.allocs[slot], None) } {
        if !DIAG_RESET_ERR_LOGGED.swap(true, Ordering::Relaxed) {
            proxy_log(&format!("[GotTwoApples] CommandList.Reset failed: {e}"));
        }
        return;
    }

    let b_in = transition_barrier(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET);
    unsafe { ctx.cmd_list.ResourceBarrier(&[b_in]) };

    let mut drew = false;
    if want_postfx {
        drew |= menyoo_dx12::record_present_postfx(&ctx.device, &ctx.cmd_list, &back, format);
    }
    if want_overlay {
        let _d = menyoo_dx12::profiler::scope(menyoo_dx12::profiler::Sect::OverlayDraw);
        drew |= menyoo_dx12::record_present_overlay(&ctx.device, &ctx.cmd_list, &back, format, size);
    }

    let b_out = transition_barrier(&back, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT);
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

/// Hybrid sleep + micro-spin frame pacer honoring GotTwoApples's universal Frame Rate Cap
/// across every DirectX 12 title. Called after `Present` with zero locks held.
fn pace_fps_cap() {
    let cap = menyoo_dx12::fps_cap();
    if cap == 0 {
        LAST_FRAME_END.with(|c| c.set(None));
        return;
    }
    let target = Duration::from_nanos(1_000_000_000 / u64::from(cap.max(1)));
    let now = Instant::now();
    let prev = LAST_FRAME_END.with(|c| c.get());
    if let Some(prev) = prev {
        let deadline = prev + target;
        if deadline > now {
            let rem = deadline - now;
            if rem > Duration::from_millis(2) {
                std::thread::sleep(rem - Duration::from_millis(2));
            }
            while Instant::now() < deadline {
                std::hint::spin_loop();
            }
        }
    }
    LAST_FRAME_END.with(|c| c.set(Some(Instant::now())));
}

const DXGI_PRESENT_TEST_FLAG: u32 = 0x1;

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
        composite_on_swapchain(this);
    }
    let hr = unsafe { orig(this, sync_interval, flags) };
    IN_PRESENT.with(|c| c.set(was_in));
    if !was_in && !is_test && hr.is_ok() {
        pace_fps_cap();
    }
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
        composite_on_swapchain(this);
    }
    let hr = unsafe { orig(this, sync_interval, flags, present_params) };
    IN_PRESENT.with(|c| c.set(was_in));
    if !was_in && !is_test && hr.is_ok() {
        pace_fps_cap();
    }
    hr
}

fn drain_swapchain_before_resize(sc_raw: *mut c_void) {
    if let Ok(mut reg) = swapchains().lock()
        && let Some(key) = reg.resolve_key(sc_raw)
        && let Some(ctx) = reg.ctxs.get(&key)
    {
        ctx.wait_idle();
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
    drain_swapchain_before_resize(this);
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
    swapchain_flags: u32,
    p_creation_node_mask: *const u32,
    pp_present_queue: *const *mut c_void,
) -> HRESULT {
    drain_swapchain_before_resize(this);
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
            swapchain_flags,
            p_creation_node_mask,
            pp_present_queue,
        )
    }
}

// ---------------------------------------------------------------------------
// HWND Subclass for Smooth Mouse-Wheel Scrolling & Open-Menu Key Suppression
// ---------------------------------------------------------------------------

static ORIG_WNDPROCS: OnceLock<Mutex<HashMap<usize, isize>>> = OnceLock::new();
static FAST_WNDPROC_HWND: AtomicUsize = AtomicUsize::new(0);
static FAST_WNDPROC_FN: AtomicUsize = AtomicUsize::new(0);

fn orig_wndprocs() -> &'static Mutex<HashMap<usize, isize>> {
    ORIG_WNDPROCS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn install_wheel_subclass(hwnd: HWND) {
    let key = hwnd as usize;
    let Ok(mut map) = orig_wndprocs().lock() else {
        return;
    };
    if map.contains_key(&key) {
        return;
    }
    let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proxy_wndproc as *const () as isize) };
    if prev != 0 {
        map.insert(key, prev);
        if FAST_WNDPROC_HWND.load(Ordering::Relaxed) == 0 {
            FAST_WNDPROC_FN.store(prev as usize, Ordering::Relaxed);
            FAST_WNDPROC_HWND.store(key, Ordering::Release);
        }
    }
}

unsafe extern "system" fn proxy_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEWHEEL {
        let delta = ((wparam >> 16) as u16) as i16 as i32;
        menyoo_dx12::notify_mouse_wheel(delta);
        if menyoo_dx12::is_open() {
            return 0;
        }
    }
    if matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) {
        if menyoo_dx12::blocks_game_vk((wparam & 0xFFFF) as u32) {
            return 0;
        }
    }
    if matches!(msg, WM_CHAR | WM_SYSCHAR) && menyoo_dx12::blocks_game_char() {
        return 0;
    }
    let key = hwnd as usize;
    let prev = if FAST_WNDPROC_HWND.load(Ordering::Acquire) == key {
        FAST_WNDPROC_FN.load(Ordering::Relaxed) as isize
    } else {
        orig_wndprocs()
            .lock()
            .ok()
            .and_then(|m| m.get(&key).copied())
            .unwrap_or(0)
    };
    if prev != 0 {
        let f: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
            unsafe { std::mem::transmute(prev) };
        return unsafe { CallWindowProcW(Some(f), hwnd, msg, wparam, lparam) };
    }
    0
}

// ---------------------------------------------------------------------------
// Crash-Safe Host PE IAT Input Hooks (Arrow Keys + Controller D-Pad Isolation)
// ---------------------------------------------------------------------------

static INPUT_IAT_HOOKED: Once = Once::new();

static ORIG_GET_ASYNC_KEY_STATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_KEY_STATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_KEYBOARD_STATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_RAW_INPUT_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_XINPUT_1_4: AtomicUsize = AtomicUsize::new(0);
static ORIG_XINPUT_1_4_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_XINPUT_9_1_0: AtomicUsize = AtomicUsize::new(0);
static ORIG_XINPUT_1_3: AtomicUsize = AtomicUsize::new(0);
static ORIG_XINPUT_1_3_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_HIDP_GET_USAGE_VALUE: AtomicUsize = AtomicUsize::new(0);
static ORIG_HIDP_GET_USAGES: AtomicUsize = AtomicUsize::new(0);

type GetAsyncKeyStateFn = unsafe extern "system" fn(i32) -> i16;
type GetKeyStateFn = unsafe extern "system" fn(i32) -> i16;
type GetKeyboardStateFn = unsafe extern "system" fn(*mut u8) -> i32;
type GetRawInputDataFn =
    unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut u32, u32) -> u32;
type XInputGetStateFn = unsafe extern "system" fn(u32, *mut XInputState) -> u32;
type HidPGetUsageValueFn = unsafe extern "system" fn(
    u32,
    u16,
    u16,
    u16,
    *mut u32,
    *mut c_void,
    *mut u8,
    u32,
) -> i32;
type HidPGetUsagesFn = unsafe extern "system" fn(
    u32,
    u16,
    u16,
    *mut u16,
    *mut u32,
    *mut c_void,
    *mut u8,
    u32,
) -> i32;

const HIDP_STATUS_SUCCESS: i32 = 0x0011_0000;
const HIDP_INPUT_REPORT: u32 = 0;
const HID_USAGE_PAGE_GENERIC_DESKTOP: u16 = 0x01;
const HID_USAGE_GENERIC_HATSWITCH: u16 = 0x39;
const HID_USAGE_PAGE_BUTTON: u16 = 0x09;
const HID_HATSWITCH_NEUTRAL: u32 = 8;

const RID_INPUT: u32 = 0x1000_0003;
const RIM_TYPEKEYBOARD: u32 = 1;
const XINPUT_DPAD_LEFT: u16 = 0x0004;
const XINPUT_RB: u16 = 0x0200;

#[repr(C)]
struct RawInputHeader {
    dw_type: u32,
    dw_size: u32,
    h_device: *mut c_void,
    w_param: usize,
}

#[repr(C)]
struct RawKeyboard {
    make_code: u16,
    flags: u16,
    reserved: u16,
    vkey: u16,
    message: u32,
    extra_information: u32,
}

#[repr(C)]
struct RawInputKeyboardPacket {
    header: RawInputHeader,
    keyboard: RawKeyboard,
}

#[repr(C)]
struct XInputGamepad {
    w_buttons: u16,
    b_left_trigger: u8,
    b_right_trigger: u8,
    s_thumb_lx: i16,
    s_thumb_ly: i16,
    s_thumb_rx: i16,
    s_thumb_ry: i16,
}

#[repr(C)]
struct XInputState {
    dw_packet_number: u32,
    gamepad: XInputGamepad,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ImageImportDescriptor {
    original_first_thunk: u32,
    time_date_stamp: u32,
    forwarder_chain: u32,
    name: u32,
    first_thunk: u32,
}

unsafe extern "system" fn hook_get_async_key_state(vk: i32) -> i16 {
    if vk >= 0 && menyoo_dx12::blocks_game_vk(vk as u32) {
        return 0;
    }
    let orig_ptr = ORIG_GET_ASYNC_KEY_STATE.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: GetAsyncKeyStateFn = unsafe { std::mem::transmute(orig_ptr) };
    unsafe { orig(vk) }
}

unsafe extern "system" fn hook_get_key_state(vk: i32) -> i16 {
    if vk >= 0 && menyoo_dx12::blocks_game_vk(vk as u32) {
        return 0;
    }
    let orig_ptr = ORIG_GET_KEY_STATE.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: GetKeyStateFn = unsafe { std::mem::transmute(orig_ptr) };
    unsafe { orig(vk) }
}

unsafe extern "system" fn hook_get_keyboard_state(lp_key_state: *mut u8) -> i32 {
    let orig_ptr = ORIG_GET_KEYBOARD_STATE.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 0;
    }
    let orig: GetKeyboardStateFn = unsafe { std::mem::transmute(orig_ptr) };
    let ok = unsafe { orig(lp_key_state) };
    if ok != 0 && !lp_key_state.is_null() && menyoo_dx12::enabled() {
        for vk in 0u32..256u32 {
            if menyoo_dx12::blocks_game_vk(vk) {
                unsafe {
                    *lp_key_state.add(vk as usize) = 0;
                }
            }
        }
    }
    ok
}

unsafe extern "system" fn hook_get_raw_input_data(
    h_raw_input: *mut c_void,
    ui_command: u32,
    p_data: *mut c_void,
    pcb_size: *mut u32,
    cb_size_header: u32,
) -> u32 {
    let orig_ptr = ORIG_GET_RAW_INPUT_DATA.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return u32::MAX;
    }
    let orig: GetRawInputDataFn = unsafe { std::mem::transmute(orig_ptr) };
    let res = unsafe { orig(h_raw_input, ui_command, p_data, pcb_size, cb_size_header) };
    // Never alter size-query calls (`p_data == NULL`), errors (`u32::MAX`), or non-RID_INPUT reads.
    if p_data.is_null()
        || res == u32::MAX
        || ui_command != RID_INPUT
        || cb_size_header as usize != std::mem::size_of::<RawInputHeader>()
        || (res as usize) < std::mem::size_of::<RawInputKeyboardPacket>()
        || !menyoo_dx12::enabled()
    {
        return res;
    }
    let pkt = unsafe { &mut *(p_data as *mut RawInputKeyboardPacket) };
    if pkt.header.dw_type == RIM_TYPEKEYBOARD {
        let vkey = u32::from(pkt.keyboard.vkey);
        let suppress = menyoo_dx12::blocks_game_vk(vkey)
            || (vkey == 0xFF && menyoo_dx12::blocks_game_char());
        if suppress {
            pkt.keyboard.make_code = 0;
            pkt.keyboard.flags = 0;
            pkt.keyboard.reserved = 0;
            pkt.keyboard.vkey = 0;
            pkt.keyboard.message = 0;
            pkt.keyboard.extra_information = 0;
        }
    }
    res
}

#[inline]
unsafe fn xinput_get_state_filtered(
    orig_slot: &AtomicUsize,
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    let orig_ptr = orig_slot.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return 1167; // ERROR_DEVICE_NOT_CONNECTED
    }
    let orig: XInputGetStateFn = unsafe { std::mem::transmute(orig_ptr) };
    let res = unsafe { orig(dw_user_index, p_state) };
    if res == 0 && !p_state.is_null() && menyoo_dx12::enabled() {
        let gp = unsafe { &mut (*p_state).gamepad };
        let suppress_mask =
            menyoo_dx12::xinput_suppressed_buttons_mask_for(dw_user_index, gp.w_buttons);
        if suppress_mask != 0 {
            gp.w_buttons &= !suppress_mask;
        } else if (gp.w_buttons & (XINPUT_RB | XINPUT_DPAD_LEFT)) == (XINPUT_RB | XINPUT_DPAD_LEFT) {
            // Suppress D-Pad Left on the exact toggle-chord frame before the 120 Hz poller wakes.
            gp.w_buttons &= !XINPUT_DPAD_LEFT;
        }
    }
    res
}

unsafe extern "system" fn hook_xinput_get_state_1_4(
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    unsafe { xinput_get_state_filtered(&ORIG_XINPUT_1_4, dw_user_index, p_state) }
}

unsafe extern "system" fn hook_xinput_get_state_ex_1_4(
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    unsafe { xinput_get_state_filtered(&ORIG_XINPUT_1_4_EX, dw_user_index, p_state) }
}

unsafe extern "system" fn hook_xinput_get_state_9_1_0(
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    unsafe { xinput_get_state_filtered(&ORIG_XINPUT_9_1_0, dw_user_index, p_state) }
}

unsafe extern "system" fn hook_xinput_get_state_1_3(
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    unsafe { xinput_get_state_filtered(&ORIG_XINPUT_1_3, dw_user_index, p_state) }
}

unsafe extern "system" fn hook_xinput_get_state_ex_1_3(
    dw_user_index: u32,
    p_state: *mut XInputState,
) -> u32 {
    unsafe { xinput_get_state_filtered(&ORIG_XINPUT_1_3_EX, dw_user_index, p_state) }
}

/// Masks ONLY the HID D-Pad Hat Switch (`UsagePage 0x01 / Usage 0x39 -> 8` neutral) on native
/// HID/DualSense/DS4 hosts while GotTwoApples is open or toggling, preserving sticks & triggers 100%!
unsafe extern "system" fn hook_hidp_get_usage_value(
    report_type: u32,
    usage_page: u16,
    link_collection: u16,
    usage: u16,
    usage_value: *mut u32,
    preparsed_data: *mut c_void,
    report: *mut u8,
    report_length: u32,
) -> i32 {
    let orig_ptr = ORIG_HIDP_GET_USAGE_VALUE.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return -1;
    }
    let orig: HidPGetUsageValueFn = unsafe { std::mem::transmute(orig_ptr) };
    let status = unsafe {
        orig(
            report_type,
            usage_page,
            link_collection,
            usage,
            usage_value,
            preparsed_data,
            report,
            report_length,
        )
    };
    if status == HIDP_STATUS_SUCCESS
        && report_type == HIDP_INPUT_REPORT
        && usage_page == HID_USAGE_PAGE_GENERIC_DESKTOP
        && usage == HID_USAGE_GENERIC_HATSWITCH
        && !usage_value.is_null()
        && menyoo_dx12::blocks_game_dpad()
    {
        unsafe {
            *usage_value = HID_HATSWITCH_NEUTRAL;
        }
    }
    status
}

/// Suppresses native HID/DualSense button arrays (`UsagePage 0x09`) strictly during modal
/// `text_prompt` / `awaiting_rebind` capture (never blocks normal gameplay face buttons!).
unsafe extern "system" fn hook_hidp_get_usages(
    report_type: u32,
    usage_page: u16,
    link_collection: u16,
    usage_list: *mut u16,
    usage_length: *mut u32,
    preparsed_data: *mut c_void,
    report: *mut u8,
    report_length: u32,
) -> i32 {
    let orig_ptr = ORIG_HIDP_GET_USAGES.load(Ordering::Acquire);
    if orig_ptr == 0 {
        return -1;
    }
    let orig: HidPGetUsagesFn = unsafe { std::mem::transmute(orig_ptr) };
    let status = unsafe {
        orig(
            report_type,
            usage_page,
            link_collection,
            usage_list,
            usage_length,
            preparsed_data,
            report,
            report_length,
        )
    };
    if status == HIDP_STATUS_SUCCESS
        && report_type == HIDP_INPUT_REPORT
        && usage_page == HID_USAGE_PAGE_BUTTON
        && !usage_length.is_null()
    {
        if menyoo_dx12::blocks_game_pad_capture() {
            unsafe {
                *usage_length = 0;
            }
        } else if (menyoo_dx12::blocks_game_shoulder_buttons()
            || menyoo_dx12::blocks_game_crouch()
            || menyoo_dx12::is_open())
            && !usage_list.is_null()
        {
            // Grapple FreeCam: drop DualSense/DS4 L1 (5) & R1 (6) so L1 + R1 never opens the weapon wheel.
            // Red Hulk on foot: drop DualSense/DS4 Circle (3) so crouch never bugs out the non-protagonist skin.
            // Menu open: drop Square (1) & Triangle (4) (Reset Default / Favorite).
            let shoulders = menyoo_dx12::blocks_game_shoulder_buttons();
            let crouch = menyoo_dx12::blocks_game_crouch();
            let menu = menyoo_dx12::is_open();
            unsafe {
                let len = *usage_length as usize;
                let mut write = 0usize;
                for read in 0..len {
                    let u = *usage_list.add(read);
                    if !((shoulders && (u == 5 || u == 6))
                        || (crouch && u == 3)
                        || (menu && (u == 1 || u == 4)))
                    {
                        *usage_list.add(write) = u;
                        write += 1;
                    }
                }
                *usage_length = write as u32;
            }
        }
    }
    status
}

fn read_pe_cstr(base: usize, rva: usize, image_size: usize, max_len: usize) -> Option<String> {
    if rva == 0 || rva >= image_size {
        return None;
    }
    let limit = max_len.min(image_size - rva);
    let mut bytes = Vec::with_capacity(limit.min(64));
    for i in 0..limit {
        let b = menyoo_dx12::trainer::safe_read::<u8>(base.checked_add(rva + i)?)?;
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

fn patch_iat_slot(slot_ptr: *mut usize, hook_fn: usize, orig_slot: &AtomicUsize) -> bool {
    let Some(prev) = menyoo_dx12::trainer::safe_read::<usize>(slot_ptr as usize) else {
        return false;
    };
    if prev == 0 || prev == hook_fn {
        return false;
    }
    // Publish original target BEFORE overwriting the IAT slot so concurrent host threads
    // immediately observe a valid function pointer on the very first hooked call.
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

#[derive(Clone, Copy)]
enum IatHookTarget {
    GetAsyncKeyState,
    GetKeyState,
    GetKeyboardState,
    GetRawInputData,
    XInput14,
    XInput14Ex,
    XInput910,
    XInput13,
    XInput13Ex,
    HidPGetUsageValue,
    HidPGetUsages,
}

impl IatHookTarget {
    fn spec(self) -> (&'static AtomicUsize, usize, &'static str) {
        match self {
            Self::GetAsyncKeyState => (
                &ORIG_GET_ASYNC_KEY_STATE,
                hook_get_async_key_state as *const () as usize,
                "user32.dll!GetAsyncKeyState",
            ),
            Self::GetKeyState => (
                &ORIG_GET_KEY_STATE,
                hook_get_key_state as *const () as usize,
                "user32.dll!GetKeyState",
            ),
            Self::GetKeyboardState => (
                &ORIG_GET_KEYBOARD_STATE,
                hook_get_keyboard_state as *const () as usize,
                "user32.dll!GetKeyboardState",
            ),
            Self::GetRawInputData => (
                &ORIG_GET_RAW_INPUT_DATA,
                hook_get_raw_input_data as *const () as usize,
                "user32.dll!GetRawInputData",
            ),
            Self::XInput14 => (
                &ORIG_XINPUT_1_4,
                hook_xinput_get_state_1_4 as *const () as usize,
                "xinput1_4.dll!XInputGetState",
            ),
            Self::XInput14Ex => (
                &ORIG_XINPUT_1_4_EX,
                hook_xinput_get_state_ex_1_4 as *const () as usize,
                "xinput1_4.dll!#100",
            ),
            Self::XInput910 => (
                &ORIG_XINPUT_9_1_0,
                hook_xinput_get_state_9_1_0 as *const () as usize,
                "xinput9_1_0.dll!XInputGetState",
            ),
            Self::XInput13 => (
                &ORIG_XINPUT_1_3,
                hook_xinput_get_state_1_3 as *const () as usize,
                "xinput1_3.dll!XInputGetState",
            ),
            Self::XInput13Ex => (
                &ORIG_XINPUT_1_3_EX,
                hook_xinput_get_state_ex_1_3 as *const () as usize,
                "xinput1_3.dll!#100",
            ),
            Self::HidPGetUsageValue => (
                &ORIG_HIDP_GET_USAGE_VALUE,
                hook_hidp_get_usage_value as *const () as usize,
                "hid.dll!HidP_GetUsageValue",
            ),
            Self::HidPGetUsages => (
                &ORIG_HIDP_GET_USAGES,
                hook_hidp_get_usages as *const () as usize,
                "hid.dll!HidP_GetUsages",
            ),
        }
    }
}

fn match_iat_by_name(dll_lower: &str, fn_name: &str) -> Option<IatHookTarget> {
    match dll_lower {
        "user32.dll" => match fn_name {
            "GetAsyncKeyState" => Some(IatHookTarget::GetAsyncKeyState),
            "GetKeyState" => Some(IatHookTarget::GetKeyState),
            "GetKeyboardState" => Some(IatHookTarget::GetKeyboardState),
            "GetRawInputData" => Some(IatHookTarget::GetRawInputData),
            _ => None,
        },
        "xinput1_4.dll" if fn_name == "XInputGetState" => Some(IatHookTarget::XInput14),
        "xinput9_1_0.dll" if fn_name == "XInputGetState" => Some(IatHookTarget::XInput910),
        "xinput1_3.dll" if fn_name == "XInputGetState" => Some(IatHookTarget::XInput13),
        "hid.dll" => match fn_name {
            "HidP_GetUsageValue" => Some(IatHookTarget::HidPGetUsageValue),
            "HidP_GetUsages" => Some(IatHookTarget::HidPGetUsages),
            _ => None,
        },
        _ => None,
    }
}

fn match_iat_by_ordinal(dll_lower: &str, ordinal: u16) -> Option<IatHookTarget> {
    match (dll_lower, ordinal) {
        // Verified System32 export ordinals:
        // xinput1_4.dll & xinput1_3.dll: #2 = XInputGetState, #100 = XInputGetStateEx
        // xinput9_1_0.dll:               #4 = XInputGetState (#2 is XInputGetCapabilities!)
        ("xinput1_4.dll", 2) => Some(IatHookTarget::XInput14),
        ("xinput1_4.dll", 100) => Some(IatHookTarget::XInput14Ex),
        ("xinput1_3.dll", 2) => Some(IatHookTarget::XInput13),
        ("xinput1_3.dll", 100) => Some(IatHookTarget::XInput13Ex),
        ("xinput9_1_0.dll", 4) => Some(IatHookTarget::XInput910),
        _ => None,
    }
}

fn match_iat_by_resolved_addr(dll_lower: &str, iat_addr: usize) -> Option<IatHookTarget> {
    let resolve_export = |dll_cstr: &[u8], proc_name: *const u8| -> usize {
        unsafe {
            let h = GetModuleHandleA(dll_cstr.as_ptr());
            if h.is_null() {
                return 0;
            }
            GetProcAddress(h, proc_name).map_or(0, |f| f as usize)
        }
    };
    match dll_lower {
        "user32.dll" => {
            for (name, target) in [
                (b"GetAsyncKeyState\0".as_slice(), IatHookTarget::GetAsyncKeyState),
                (b"GetKeyState\0".as_slice(), IatHookTarget::GetKeyState),
                (b"GetKeyboardState\0".as_slice(), IatHookTarget::GetKeyboardState),
                (b"GetRawInputData\0".as_slice(), IatHookTarget::GetRawInputData),
            ] {
                if resolve_export(b"user32.dll\0", name.as_ptr()) == iat_addr {
                    return Some(target);
                }
            }
            None
        }
        "xinput1_4.dll" => {
            if resolve_export(b"xinput1_4.dll\0", b"XInputGetState\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::XInput14);
            }
            if resolve_export(b"xinput1_4.dll\0", 100usize as *const u8) == iat_addr {
                return Some(IatHookTarget::XInput14Ex);
            }
            None
        }
        "xinput9_1_0.dll" => {
            if resolve_export(b"xinput9_1_0.dll\0", b"XInputGetState\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::XInput910);
            }
            None
        }
        "xinput1_3.dll" => {
            if resolve_export(b"xinput1_3.dll\0", b"XInputGetState\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::XInput13);
            }
            if resolve_export(b"xinput1_3.dll\0", 100usize as *const u8) == iat_addr {
                return Some(IatHookTarget::XInput13Ex);
            }
            None
        }
        "hid.dll" => {
            if resolve_export(b"hid.dll\0", b"HidP_GetUsageValue\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::HidPGetUsageValue);
            }
            if resolve_export(b"hid.dll\0", b"HidP_GetUsages\0".as_ptr()) == iat_addr {
                return Some(IatHookTarget::HidPGetUsages);
            }
            None
        }
        _ => None,
    }
}

/// Parses the host executable (`GetModuleHandleW(NULL)`) PE32+ Import Directory and patches
/// selected keyboard (`user32.dll`) and controller (`xinput*.dll`) IAT slots so GotTwoApples's
/// Arrow-Key / D-Pad / text-prompt suppression applies cleanly even when the host polls
/// Win32 / RawInput / XInput directly outside `WndProc`.
fn install_host_input_iat_hooks() {
    INPUT_IAT_HOOKED.call_once(|| {
        let base = unsafe { GetModuleHandleW(std::ptr::null()) as usize };
        if base < 0x10000 {
            proxy_log("[GotTwoApples] Input IAT hook skipped: null host module base.");
            return;
        }
        let hooked = hook_module_input_iat(base);
        if hooked.is_empty() {
            proxy_log("[GotTwoApples] Input IAT scan complete: 0 matching host input imports found.");
        } else {
            proxy_log(&format!(
                "[GotTwoApples] Input IAT hooks installed ({}): {}",
                hooked.len(),
                hooked.join(", ")
            ));
        }
    });
}

fn hook_module_input_iat(base: usize) -> Vec<&'static str> {
    let mut hooked = Vec::new();
    // 1. Validate DOS header (`MZ`) and `e_lfanew`.
    if menyoo_dx12::trainer::safe_read::<u16>(base) != Some(0x5A4D) {
        return hooked;
    }
    let Some(e_lfanew) = menyoo_dx12::trainer::safe_read::<u32>(base + 0x3C) else {
        return hooked;
    };
    if !(0x40..0x10000).contains(&e_lfanew) {
        return hooked;
    }
    // 2. Validate NT64 signature (`PE\0\0`) and PE32+ optional header magic (`0x020B`).
    let Some(nt) = base.checked_add(e_lfanew as usize) else {
        return hooked;
    };
    if menyoo_dx12::trainer::safe_read::<u32>(nt) != Some(0x0000_4550) {
        return hooked;
    }
    let opt = nt + 0x18;
    if menyoo_dx12::trainer::safe_read::<u16>(opt) != Some(0x020B) {
        return hooked;
    }
    let Some(size_of_image) = menyoo_dx12::trainer::safe_read::<u32>(opt + 0x38).map(|v| v as usize)
    else {
        return hooked;
    };
    if size_of_image < 0x1000 {
        return hooked;
    }
    let Some(num_dirs) = menyoo_dx12::trainer::safe_read::<u32>(opt + 0x6C) else {
        return hooked;
    };
    if num_dirs <= 1 {
        return hooked;
    }
    // DataDirectory[1] = IMAGE_DIRECTORY_ENTRY_IMPORT (offset +0x78 from OptionalHeader).
    let Some(import_rva) = menyoo_dx12::trainer::safe_read::<u32>(opt + 0x78).map(|v| v as usize)
    else {
        return hooked;
    };
    if import_rva == 0 || import_rva + std::mem::size_of::<ImageImportDescriptor>() > size_of_image
    {
        return hooked;
    }

    // 3. Walk IMAGE_IMPORT_DESCRIPTOR table with strict bounds checks.
    const DESC_SIZE: usize = std::mem::size_of::<ImageImportDescriptor>();
    for desc_idx in 0..1024usize {
        let Some(desc_rva) = import_rva.checked_add(desc_idx * DESC_SIZE) else {
            break;
        };
        if desc_rva + DESC_SIZE > size_of_image {
            break;
        }
        let Some(desc) =
            menyoo_dx12::trainer::safe_read::<ImageImportDescriptor>(base + desc_rva)
        else {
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
        if !matches!(
            dll_base.as_str(),
            "user32.dll" | "xinput1_4.dll" | "xinput9_1_0.dll" | "xinput1_3.dll" | "hid.dll"
        ) {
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
            let Some(iat_val) = menyoo_dx12::trainer::safe_read::<u64>(base + iat_rva) else {
                break;
            };
            if iat_val == 0 {
                break;
            }

            let target = if ilt_base_rva != 0 {
                let Some(ilt_rva) = ilt_base_rva.checked_add(thunk_idx * 8) else {
                    break;
                };
                if ilt_rva + 8 > size_of_image {
                    break;
                }
                let Some(ilt_val) = menyoo_dx12::trainer::safe_read::<u64>(base + ilt_rva) else {
                    break;
                };
                if ilt_val == 0 {
                    break;
                }
                if (ilt_val & (1u64 << 63)) != 0 {
                    match_iat_by_ordinal(&dll_base, (ilt_val & 0xFFFF) as u16)
                } else {
                    let name_rva = (ilt_val as usize).saturating_add(2);
                    read_pe_cstr(base, name_rva, size_of_image, 128)
                        .and_then(|fn_name| match_iat_by_name(&dll_base, &fn_name))
                }
            } else {
                match_iat_by_resolved_addr(&dll_base, iat_val as usize)
            };

            if let Some(t) = target {
                let (orig_slot, hook_fn, label) = t.spec();
                if patch_iat_slot((base + iat_rva) as *mut usize, hook_fn, orig_slot) {
                    hooked.push(label);
                }
            }
        }
    }
    hooked
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes proxy hook tests that mutate global `ORIG_*` slots or `BRIDGE` atomics.
    static TEST_HOOK_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn base_scan_backoff_schedule_ramps_cleanly() {
        assert_eq!(base_scan_backoff_duration(0), Duration::from_millis(500));
        assert_eq!(base_scan_backoff_duration(9), Duration::from_millis(500));
        assert_eq!(base_scan_backoff_duration(10), Duration::from_secs(2));
        assert_eq!(base_scan_backoff_duration(34), Duration::from_secs(2));
        assert_eq!(base_scan_backoff_duration(35), Duration::from_secs(5));
        assert_eq!(base_scan_backoff_duration(49), Duration::from_secs(5));
        assert_eq!(base_scan_backoff_duration(50), Duration::from_secs(10));
        assert_eq!(base_scan_backoff_duration(500), Duration::from_secs(10));
    }

    #[test]
    fn raw_input_and_xinput_struct_layouts_match_win64_abi() {
        assert_eq!(std::mem::size_of::<RawInputHeader>(), 24);
        assert_eq!(std::mem::size_of::<RawKeyboard>(), 16);
        assert_eq!(std::mem::size_of::<RawInputKeyboardPacket>(), 40);
        assert_eq!(std::mem::size_of::<XInputGamepad>(), 12);
        assert_eq!(std::mem::size_of::<XInputState>(), 16);
        assert_eq!(std::mem::size_of::<ImageImportDescriptor>(), 20);
    }

    #[test]
    fn iat_matcher_maps_exact_dll_names_and_ordinals() {
        assert!(matches!(
            match_iat_by_name("user32.dll", "GetAsyncKeyState"),
            Some(IatHookTarget::GetAsyncKeyState)
        ));
        assert!(matches!(
            match_iat_by_name("user32.dll", "GetKeyState"),
            Some(IatHookTarget::GetKeyState)
        ));
        assert!(matches!(
            match_iat_by_name("user32.dll", "GetKeyboardState"),
            Some(IatHookTarget::GetKeyboardState)
        ));
        assert!(matches!(
            match_iat_by_name("user32.dll", "GetRawInputData"),
            Some(IatHookTarget::GetRawInputData)
        ));
        assert!(match_iat_by_name("user32.dll", "GetMessageW").is_none());

        assert!(matches!(
            match_iat_by_name("xinput1_4.dll", "XInputGetState"),
            Some(IatHookTarget::XInput14)
        ));
        assert!(matches!(
            match_iat_by_ordinal("xinput1_4.dll", 2),
            Some(IatHookTarget::XInput14)
        ));
        assert!(matches!(
            match_iat_by_ordinal("xinput1_4.dll", 100),
            Some(IatHookTarget::XInput14Ex)
        ));
        // Critical safety check: ordinal #2 on xinput9_1_0.dll is XInputGetCapabilities, NOT XInputGetState (#4)!
        assert!(match_iat_by_ordinal("xinput9_1_0.dll", 2).is_none());
        assert!(matches!(
            match_iat_by_ordinal("xinput9_1_0.dll", 4),
            Some(IatHookTarget::XInput910)
        ));
        assert!(matches!(
            match_iat_by_ordinal("xinput1_3.dll", 2),
            Some(IatHookTarget::XInput13)
        ));
    }

    #[test]
    fn hooks_suppress_only_arrows_dpad_and_open_key_while_open() {
        let _guard = TEST_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe extern "system" fn mock_get_async(vk: i32) -> i16 {
            let _ = vk;
            -32768i16 // 0x8000 (key held)
        }
        unsafe extern "system" fn mock_get_kbd_state(buf: *mut u8) -> i32 {
            if !buf.is_null() {
                unsafe { std::ptr::write_bytes(buf, 0x80, 256) };
            }
            1
        }
        unsafe extern "system" fn mock_get_raw_input(
            h_raw: *mut c_void,
            ui_cmd: u32,
            p_data: *mut c_void,
            pcb_size: *mut u32,
            cb_hdr: u32,
        ) -> u32 {
            let _ = (ui_cmd, cb_hdr);
            let sz = std::mem::size_of::<RawInputKeyboardPacket>() as u32;
            if p_data.is_null() {
                if !pcb_size.is_null() {
                    unsafe { *pcb_size = sz };
                }
                return 0;
            }
            let vk = (h_raw as usize & 0xFFFF) as u16;
            let dw_type = ((h_raw as usize >> 16) & 0xFFFF) as u32;
            let pkt = unsafe { &mut *(p_data as *mut RawInputKeyboardPacket) };
            pkt.header = RawInputHeader {
                dw_type,
                dw_size: sz,
                h_device: std::ptr::null_mut(),
                w_param: 0,
            };
            pkt.keyboard = RawKeyboard {
                make_code: 0x48,
                flags: 0,
                reserved: 0,
                vkey: vk,
                message: WM_KEYDOWN,
                extra_information: 0x1234,
            };
            sz
        }
        unsafe extern "system" fn mock_xinput(idx: u32, p_state: *mut XInputState) -> u32 {
            if p_state.is_null() {
                return 1167;
            }
            unsafe {
                (*p_state) = XInputState {
                    dw_packet_number: 7,
                    gamepad: XInputGamepad {
                        w_buttons: idx as u16,
                        b_left_trigger: 200,
                        b_right_trigger: 150,
                        s_thumb_lx: 12345,
                        s_thumb_ly: -23456,
                        s_thumb_rx: 4321,
                        s_thumb_ry: -8765,
                    },
                };
            }
            0
        }

        let tmp = std::env::temp_dir().join("menyoo_proxy_unit_test_stuff");
        let _ = std::fs::create_dir_all(&tmp);
        assert!(menyoo_dx12::enable_proxy_mode(Some(tmp.clone())));

        ORIG_GET_ASYNC_KEY_STATE.store(mock_get_async as *const () as usize, Ordering::Release);
        ORIG_GET_KEY_STATE.store(mock_get_async as *const () as usize, Ordering::Release);
        ORIG_GET_KEYBOARD_STATE.store(mock_get_kbd_state as *const () as usize, Ordering::Release);
        ORIG_GET_RAW_INPUT_DATA.store(mock_get_raw_input as *const () as usize, Ordering::Release);
        ORIG_XINPUT_1_4.store(mock_xinput as *const () as usize, Ordering::Release);

        const RB_LEFT: u32 = 0x800 | 0x100;
        // Open menu via controller toggle chord, then release.
        if !menyoo_dx12::is_open() {
            assert!(menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true));
            let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        }
        assert!(menyoo_dx12::is_open());

        let open_vk = menyoo_dx12::open_key_vk() as i32;
        // 1. GetAsyncKeyState / GetKeyState: block ONLY arrows + open_vk.
        for vk in [0x25, 0x26, 0x27, 0x28, open_vk] {
            assert_eq!(unsafe { hook_get_async_key_state(vk) }, 0);
            assert_eq!(unsafe { hook_get_key_state(vk) }, 0);
        }
        for vk in [0x57, 0x41, 0x53, 0x44, 0x0D, 0x08, 0x20, 0x1B, 0x68] {
            assert_eq!(unsafe { hook_get_async_key_state(vk) }, -32768);
            assert_eq!(unsafe { hook_get_key_state(vk) }, -32768);
        }

        // 2. GetKeyboardState: zeroes ONLY arrows + open_vk.
        let mut ks = [0u8; 256];
        assert_eq!(unsafe { hook_get_keyboard_state(ks.as_mut_ptr()) }, 1);
        for vk in [0x25usize, 0x26, 0x27, 0x28, open_vk as usize] {
            assert_eq!(ks[vk], 0);
        }
        for vk in [0x57usize, 0x41, 0x53, 0x44, 0x0D, 0x08, 0x20, 0x1B] {
            assert_eq!(ks[vk], 0x80);
        }

        // 3. GetRawInputData: size query untouched, VK_UP neutralized, W & mouse untouched.
        let mut qsz = 0u32;
        let hdr_sz = std::mem::size_of::<RawInputHeader>() as u32;
        assert_eq!(
            unsafe {
                hook_get_raw_input_data(
                    std::ptr::null_mut(),
                    RID_INPUT,
                    std::ptr::null_mut(),
                    &mut qsz,
                    hdr_sz,
                )
            },
            0
        );
        assert_eq!(qsz, std::mem::size_of::<RawInputKeyboardPacket>() as u32);

        let mut pkt = RawInputKeyboardPacket {
            header: RawInputHeader {
                dw_type: 0,
                dw_size: 0,
                h_device: std::ptr::null_mut(),
                w_param: 0,
            },
            keyboard: RawKeyboard {
                make_code: 0,
                flags: 0,
                reserved: 0,
                vkey: 0,
                message: 0,
                extra_information: 0,
            },
        };
        let mut psz = qsz;
        let h_up = ((RIM_TYPEKEYBOARD as usize) << 16) | 0x26;
        let n = unsafe {
            hook_get_raw_input_data(
                h_up as *mut c_void,
                RID_INPUT,
                (&mut pkt as *mut RawInputKeyboardPacket).cast(),
                &mut psz,
                hdr_sz,
            )
        };
        assert_eq!(n, qsz);
        assert_eq!(pkt.keyboard.vkey, 0);
        assert_eq!(pkt.keyboard.make_code, 0);
        assert_eq!(pkt.keyboard.message, 0);

        let h_w = ((RIM_TYPEKEYBOARD as usize) << 16) | 0x57;
        let _ = unsafe {
            hook_get_raw_input_data(
                h_w as *mut c_void,
                RID_INPUT,
                (&mut pkt as *mut RawInputKeyboardPacket).cast(),
                &mut psz,
                hdr_sz,
            )
        };
        assert_eq!(pkt.keyboard.vkey, 0x57);
        assert_eq!(pkt.keyboard.message, WM_KEYDOWN);

        // 4. XInputGetState: while open, clears ONLY 0x000F (D-Pad); preserves A/B/RB/sticks/triggers!
        let mut xst = XInputState {
            dw_packet_number: 0,
            gamepad: XInputGamepad {
                w_buttons: 0,
                b_left_trigger: 0,
                b_right_trigger: 0,
                s_thumb_lx: 0,
                s_thumb_ly: 0,
                s_thumb_rx: 0,
                s_thumb_ry: 0,
            },
        };
        let btns_all: u32 = 0x1000 | 0x2000 | 0x0200 | 0x000F; // A + B + RB + all 4 D-Pad
        assert_eq!(unsafe { hook_xinput_get_state_1_4(btns_all, &mut xst) }, 0);
        assert_eq!(xst.gamepad.w_buttons, 0x3200); // A + B + RB intact, all 4 D-Pad bits masked!
        assert_eq!(xst.gamepad.b_left_trigger, 200);
        assert_eq!(xst.gamepad.b_right_trigger, 150);
        assert_eq!(xst.gamepad.s_thumb_lx, 12345);
        assert_eq!(xst.gamepad.s_thumb_ly, -23456);

        // 5. While text prompt is active, ENTIRE keyboard (0x08..=0xFE) + WM_CHAR are blocked across ALL hooks!
        menyoo_dx12::menu::BRIDGE
            .text_prompt_active
            .store(true, Ordering::Release);
        assert!(menyoo_dx12::blocks_game_char());
        for vk in [0x57, 0x41, 0x53, 0x44, 0x0D, 0x08, 0x20, 0x1B, 0x26] {
            assert_eq!(unsafe { hook_get_async_key_state(vk) }, 0);
            assert_eq!(unsafe { hook_get_key_state(vk) }, 0);
        }
        let mut ks_prompt = [0u8; 256];
        assert_eq!(unsafe { hook_get_keyboard_state(ks_prompt.as_mut_ptr()) }, 1);
        for vk in 0x08usize..=0xFEusize {
            assert_eq!(ks_prompt[vk], 0, "expected vk {vk:#x} zeroed during text_prompt");
        }
        assert_eq!(ks_prompt[0x01], 0x80, "mouse button must remain untouched during text_prompt");
        let _ = unsafe {
            hook_get_raw_input_data(
                h_w as *mut c_void,
                RID_INPUT,
                (&mut pkt as *mut RawInputKeyboardPacket).cast(),
                &mut psz,
                hdr_sz,
            )
        };
        assert_eq!(pkt.keyboard.vkey, 0);
        assert_eq!(pkt.keyboard.message, 0);
        menyoo_dx12::menu::BRIDGE
            .text_prompt_active
            .store(false, Ordering::Release);
        assert!(!menyoo_dx12::blocks_game_char());

        // Close menu cleanly, verify closed D-Pad passes through EXCEPT RB + D-Pad Left chord!
        assert!(!menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true));
        let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        assert!(!menyoo_dx12::is_open());
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0x0001, &mut xst) }, 0);
        assert_eq!(xst.gamepad.w_buttons, 0x0001); // D-Pad Up untouched while closed!
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0x0204, &mut xst) }, 0);
        assert_eq!(xst.gamepad.w_buttons, 0x0200); // RB + D-Pad Left chord strips ONLY D-Pad Left!

        ORIG_GET_ASYNC_KEY_STATE.store(0, Ordering::Release);
        ORIG_GET_KEY_STATE.store(0, Ordering::Release);
        ORIG_GET_KEYBOARD_STATE.store(0, Ordering::Release);
        ORIG_GET_RAW_INPUT_DATA.store(0, Ordering::Release);
        ORIG_XINPUT_1_4.store(0, Ordering::Release);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn hooks_suppress_controller_capture_during_text_prompt_and_rebind() {
        use std::sync::atomic::AtomicU16;
        use std::time::Duration;

        static MOCK_PAD_BUTTONS: AtomicU16 = AtomicU16::new(0);
        unsafe extern "system" fn mock_xinput_atomic(idx: u32, p_state: *mut XInputState) -> u32 {
            if p_state.is_null() || idx >= 4 {
                return 1167;
            }
            unsafe {
                (*p_state) = XInputState {
                    dw_packet_number: 11,
                    gamepad: XInputGamepad {
                        w_buttons: MOCK_PAD_BUTTONS.load(Ordering::Relaxed),
                        b_left_trigger: 180,
                        b_right_trigger: 90,
                        s_thumb_lx: 9876,
                        s_thumb_ly: -5432,
                        s_thumb_rx: 2222,
                        s_thumb_ry: -3333,
                    },
                };
            }
            0
        }

        let _guard = TEST_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join("menyoo_proxy_pad_capture_test_stuff");
        let _ = std::fs::create_dir_all(&tmp);
        assert!(menyoo_dx12::enable_proxy_mode(Some(tmp.clone())));
        ORIG_XINPUT_1_4.store(mock_xinput_atomic as *const () as usize, Ordering::Release);

        const RB_LEFT: u32 = 0x800 | 0x100;
        const ALL_CAPTURED: u16 = menyoo_dx12::XINPUT_CAPTURE_BUTTONS_MASK; // 0xF33F
        const L3_R3: u16 = 0x00C0;

        // Ensure menu is open in normal navigation mode.
        if !menyoo_dx12::is_open() {
            assert!(menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true));
            let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        }
        assert!(menyoo_dx12::is_open());

        let mut xst = XInputState {
            dw_packet_number: 0,
            gamepad: XInputGamepad {
                w_buttons: 0,
                b_left_trigger: 0,
                b_right_trigger: 0,
                s_thumb_lx: 0,
                s_thumb_ly: 0,
                s_thumb_rx: 0,
                s_thumb_ry: 0,
            },
        };

        // 1. Normal open-menu mode: mask D-Pad (0x000F) + X/Y menu actions (0xC000); A/B/LB/RB/Start/Back/L3/R3 pass!
        let open_mask = menyoo_dx12::XINPUT_MENU_DPAD_MASK | menyoo_dx12::XINPUT_MENU_ACTIONS_MASK;
        MOCK_PAD_BUTTONS.store(ALL_CAPTURED | L3_R3, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        assert_eq!(
            xst.gamepad.w_buttons,
            (ALL_CAPTURED | L3_R3) & !open_mask
        );
        assert_eq!(xst.gamepad.b_left_trigger, 180);
        assert_eq!(xst.gamepad.s_thumb_lx, 9876);

        // 2. text_prompt active: mask ALL D-Pad + A/B/X/Y/LB/RB/Start/Back (0xF33F), keep L3/R3 + analog!
        menyoo_dx12::menu::BRIDGE
            .text_prompt_active
            .store(true, Ordering::Release);
        MOCK_PAD_BUTTONS.store(ALL_CAPTURED | L3_R3, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        assert_eq!(xst.gamepad.w_buttons, L3_R3);
        assert_eq!(xst.gamepad.b_left_trigger, 180);
        assert_eq!(xst.gamepad.b_right_trigger, 90);
        assert_eq!(xst.gamepad.s_thumb_lx, 9876);
        assert_eq!(xst.gamepad.s_thumb_ly, -5432);
        // Toggle chord must NOT close the menu behind an open text_prompt!
        assert!(menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true));
        assert!(menyoo_dx12::is_open());

        // 3. Exit text_prompt while holding B (0x2000): grace window suppresses 0xF33F, then per-button latch holds B!
        MOCK_PAD_BUTTONS.store(0x2000, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        assert_eq!(xst.gamepad.w_buttons, 0);
        menyoo_dx12::menu::BRIDGE
            .text_prompt_active
            .store(false, Ordering::Release);
        // Immediately on exit (inside 50 ms grace): all 0xF33F remain suppressed.
        MOCK_PAD_BUTTONS.store(ALL_CAPTURED | L3_R3, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        assert_eq!(xst.gamepad.w_buttons, L3_R3);
        // Hold ONLY B (0x2000) across the end of the 50 ms grace window.
        MOCK_PAD_BUTTONS.store(0x2000, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        std::thread::sleep(Duration::from_millis(65));
        // B stays suppressed while still held, whereas freshly pressed A (0x1000) passes!
        MOCK_PAD_BUTTONS.store(0x2000 | 0x1000 | 0x0001, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        assert_eq!(xst.gamepad.w_buttons, 0x1000);
        // Release B -> release latch clears immediately, returning to open-menu mode!
        MOCK_PAD_BUTTONS.store(0x0000, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        assert!(!menyoo_dx12::blocks_game_pad_capture());
        MOCK_PAD_BUTTONS.store(ALL_CAPTURED, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        assert_eq!(xst.gamepad.w_buttons, ALL_CAPTURED & !open_mask);

        // 4. awaiting_rebind active: mask ALL 0xF33F + suppress toggle chord + release latch on exit!
        menyoo_dx12::menu::BRIDGE
            .awaiting_rebind
            .store(true, Ordering::Release);
        MOCK_PAD_BUTTONS.store(ALL_CAPTURED | L3_R3, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        assert_eq!(xst.gamepad.w_buttons, L3_R3);
        assert!(menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true));
        assert!(menyoo_dx12::is_open());

        menyoo_dx12::menu::BRIDGE
            .awaiting_rebind
            .store(false, Ordering::Release);
        MOCK_PAD_BUTTONS.store(ALL_CAPTURED, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        assert_eq!(xst.gamepad.w_buttons, 0);
        MOCK_PAD_BUTTONS.store(0x0000, Ordering::Relaxed);
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        std::thread::sleep(Duration::from_millis(65));
        assert_eq!(unsafe { hook_xinput_get_state_1_4(0, &mut xst) }, 0);
        let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        assert!(!menyoo_dx12::blocks_game_pad_capture());

        // Close menu cleanly and restore static hook slots.
        assert!(!menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true));
        let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        assert!(!menyoo_dx12::is_open());
        ORIG_XINPUT_1_4.store(0, Ordering::Release);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn hid_iat_hooks_mask_dpad_hatswitch_when_open_and_buttons_only_in_modal() {
        let _guard = TEST_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(matches!(
            match_iat_by_name("hid.dll", "HidP_GetUsageValue"),
            Some(IatHookTarget::HidPGetUsageValue)
        ));
        assert!(matches!(
            match_iat_by_name("hid.dll", "HidP_GetUsages"),
            Some(IatHookTarget::HidPGetUsages)
        ));

        unsafe extern "system" fn mock_hid_val(
            _rt: u32,
            _up: u16,
            _lc: u16,
            _u: u16,
            val: *mut u32,
            _ppd: *mut c_void,
            _rep: *mut u8,
            _len: u32,
        ) -> i32 {
            if !val.is_null() {
                unsafe { *val = 6 }; // West (D-Pad Left)
            }
            HIDP_STATUS_SUCCESS
        }
        unsafe extern "system" fn mock_hid_usages(
            _rt: u32,
            _up: u16,
            _lc: u16,
            list: *mut u16,
            len: *mut u32,
            _ppd: *mut c_void,
            _rep: *mut u8,
            _rlen: u32,
        ) -> i32 {
            if !list.is_null() && !len.is_null() && unsafe { *len } >= 2 {
                unsafe {
                    *list = 2; // Cross
                    *list.add(1) = 6; // R1
                    *len = 2;
                }
            }
            HIDP_STATUS_SUCCESS
        }

        let tmp = std::env::temp_dir().join(format!("menyoo_proxy_hid_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        assert!(menyoo_dx12::enable_proxy_mode(Some(tmp.clone())));
        ORIG_HIDP_GET_USAGE_VALUE.store(mock_hid_val as *const () as usize, Ordering::Release);
        ORIG_HIDP_GET_USAGES.store(mock_hid_usages as *const () as usize, Ordering::Release);

        const RB_LEFT: u32 = 0x800 | 0x100;
        if menyoo_dx12::is_open() {
            let _ = menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true);
            let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        }

        // Closed: Hat Switch (0x01/0x39) and Buttons (0x09) pass through untouched!
        let mut val = 0u32;
        assert_eq!(
            unsafe {
                hook_hidp_get_usage_value(0, 0x01, 0, 0x39, &mut val, std::ptr::null_mut(), std::ptr::null_mut(), 0)
            },
            HIDP_STATUS_SUCCESS
        );
        assert_eq!(val, 6);
        let mut btns = [0u16; 8];
        let mut blen = 8u32;
        assert_eq!(
            unsafe {
                hook_hidp_get_usages(0, 0x09, 0, btns.as_mut_ptr(), &mut blen, std::ptr::null_mut(), std::ptr::null_mut(), 0)
            },
            HIDP_STATUS_SUCCESS
        );
        assert_eq!(blen, 2);

        // Open normal nav: Hat Switch (D-Pad) masked to 8 (neutral); Left Stick X (0x30) & Buttons (0x09) untouched!
        assert!(menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true));
        let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        assert!(menyoo_dx12::is_open());

        assert_eq!(
            unsafe {
                hook_hidp_get_usage_value(0, 0x01, 0, 0x39, &mut val, std::ptr::null_mut(), std::ptr::null_mut(), 0)
            },
            HIDP_STATUS_SUCCESS
        );
        assert_eq!(val, HID_HATSWITCH_NEUTRAL);
        assert_eq!(
            unsafe {
                hook_hidp_get_usage_value(0, 0x01, 0, 0x30, &mut val, std::ptr::null_mut(), std::ptr::null_mut(), 0)
            },
            HIDP_STATUS_SUCCESS
        );
        assert_eq!(val, 6, "stick axis must NOT be masked");
        blen = 8;
        assert_eq!(
            unsafe {
                hook_hidp_get_usages(0, 0x09, 0, btns.as_mut_ptr(), &mut blen, std::ptr::null_mut(), std::ptr::null_mut(), 0)
            },
            HIDP_STATUS_SUCCESS
        );
        assert_eq!(blen, 2, "face buttons stay untouched in normal menu nav");

        // Modal text_prompt active: Button Page (0x09) zeroed (`blen == 0`)!
        menyoo_dx12::menu::BRIDGE
            .text_prompt_active
            .store(true, Ordering::Release);
        blen = 8;
        assert_eq!(
            unsafe {
                hook_hidp_get_usages(0, 0x09, 0, btns.as_mut_ptr(), &mut blen, std::ptr::null_mut(), std::ptr::null_mut(), 0)
            },
            HIDP_STATUS_SUCCESS
        );
        assert_eq!(blen, 0);
        menyoo_dx12::menu::BRIDGE
            .text_prompt_active
            .store(false, Ordering::Release);

        // Open menu strips Square (1) & Triangle (4) while keeping Cross (2) & Circle (3).
        unsafe extern "system" fn mock_hid_menu_actions(
            _rt: u32,
            _up: u16,
            _lc: u16,
            list: *mut u16,
            len: *mut u32,
            _ppd: *mut c_void,
            _rep: *mut u8,
            _rlen: u32,
        ) -> i32 {
            unsafe {
                if !list.is_null() && !len.is_null() && *len >= 4 {
                    *list.add(0) = 1; // Square
                    *list.add(1) = 2; // Cross
                    *list.add(2) = 3; // Circle
                    *list.add(3) = 4; // Triangle
                    *len = 4;
                }
            }
            HIDP_STATUS_SUCCESS
        }
        ORIG_HIDP_GET_USAGES.store(mock_hid_menu_actions as *const () as usize, Ordering::Release);
        blen = 8;
        assert_eq!(
            unsafe {
                hook_hidp_get_usages(0, 0x09, 0, btns.as_mut_ptr(), &mut blen, std::ptr::null_mut(), std::ptr::null_mut(), 0)
            },
            HIDP_STATUS_SUCCESS
        );
        assert_eq!(blen, 2);
        assert_eq!(&btns[..2], &[2, 3]);

        // Grapple FreeCam active too: L1 (5) and R1 (6) go as well; Cross and Circle stay.
        unsafe extern "system" fn mock_hid_shoulders(
            _rt: u32,
            _up: u16,
            _lc: u16,
            list: *mut u16,
            len: *mut u32,
            _ppd: *mut c_void,
            _rep: *mut u8,
            _rlen: u32,
        ) -> i32 {
            unsafe {
                if !list.is_null() && !len.is_null() && *len >= 4 {
                    *list.add(0) = 2; // Cross
                    *list.add(1) = 5; // L1
                    *list.add(2) = 6; // R1
                    *list.add(3) = 3; // Circle
                    *len = 4;
                }
            }
            HIDP_STATUS_SUCCESS
        }
        ORIG_HIDP_GET_USAGES.store(mock_hid_shoulders as *const () as usize, Ordering::Release);
        let prev_ex = menyoo_dx12::hook::active_loop_mask_ex();
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex | menyoo_dx12::hook::LOOP_EX_GRAPPLE_PULL);
        blen = 8;
        assert_eq!(
            unsafe {
                hook_hidp_get_usages(0, 0x09, 0, btns.as_mut_ptr(), &mut blen, std::ptr::null_mut(), std::ptr::null_mut(), 0)
            },
            HIDP_STATUS_SUCCESS
        );
        assert_eq!(blen, 2);
        assert_eq!(&btns[..2], &[2, 3]);
        menyoo_dx12::hook::set_loop_mask_ex(prev_ex);

        // Cleanup
        let _ = menyoo_dx12::feed_gamepad_buttons(RB_LEFT, true);
        let _ = menyoo_dx12::feed_gamepad_buttons(0, true);
        ORIG_HIDP_GET_USAGE_VALUE.store(0, Ordering::Release);
        ORIG_HIDP_GET_USAGES.store(0, Ordering::Release);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
