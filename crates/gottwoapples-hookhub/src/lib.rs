// SPDX-License-Identifier: GPL-3.0-or-later
//! `gottwoapples-hookhub`: per-process shared hook hub for GotTwoApples DLLs
//! (`bin\dxgi.dll` menu + `mods\GotTwoApplesMP.dll`).
//!
//! Shares:
//! - `title_image_base` (`game_scarlett_master.exe` PE base discovery without startup races);
//! - `E8 rel32` game-tick callsites (`MainTick`, `PauseSafeTick`, `CamUpdate`) via process-owned
//!   position-independent x64 stubs walking an atomic callback table (unload-safe);
//! - DXGI `Present` / `ResizeBuffers` ownership and priority-ordered single-command-list dispatch
//!   (including a standalone `larp.exe` DXGI IAT host + late-injection dummy-swapchain fallback);
//! - Input suppression OR-mask (host IAT + `GWLP_WNDPROC`) and shared `LARP_TRAINER=1`
//!   (`0x5A52_4F58_0000`) pad-hold arbitration (`menu_open` strictly `0` or `1`).

#![cfg(all(windows, target_arch = "x86_64"))]

pub mod input;
pub mod pe_iat;
pub mod present_host;

mod callsite;
mod present;
mod protected;
mod shared;
pub mod skin_mtx;

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

pub use input::{
    BlocksCharFn, BlocksVkFn, HID_FLAG_CROUCH, HID_FLAG_DPAD_HAT, HID_FLAG_MENU_ACTIONS,
    HID_FLAG_PAD_CAPTURE, HID_FLAG_SHOULDERS, HidFlagsFn, IatInstallOutcome, InputFilterCallbacks,
    InputSuppressState, LARP_HELD_BUTTONS, LARP_HOLD_ADDRESS, LARP_HOLD_MAGIC,
    LARP_RELEASE_LATCH_MAX_MS, LarpHoldPage, MouseWheelFn, XINPUT_CAPTURE_BUTTONS_MASK,
    XINPUT_DPAD_MASK, XInputMaskFn,
};
pub use present_host::{PresentHostMode, StandaloneHostOptions};
pub use shared::{
    CallbackSlot, CallsiteHub, HUB_ABI_MAJOR, HUB_ABI_MINOR, HUB_MAGIC, HUB_MAPPING_SIZE,
    HubShared, InputFilterSlot, InputHub, MAX_CALLSITE_SLOTS, MAX_INPUT_SLOTS, MAX_PRESENT_SLOTS,
    MAX_PROTECTED_ENTITIES, NUM_CALLSITES, PROTECTED_ENTITIES_MIN_STRUCT_SIZE, PresentHub,
    PresentSlot, ProtectedEntitiesHub, SKIN_MTX_MIN_STRUCT_SIZE, default_mapping_name,
    default_mutex_name,
};
pub use skin_mtx::{
    MAX_SKIN_MTX_CALLSITES, MAX_SKIN_MTX_SLOTS, NUM_SKIN_MTX_GROUPS, SkinMtxAfterFn, SkinMtxArgs,
    SkinMtxBeforeFn, SkinMtxCallbacks, SkinMtxGroup, SkinMtxGroupHub, SkinMtxGroupSpec,
    SkinMtxSlot, SkinMtxTable,
};

use shared::SharedMapping;

/// Callsite dispatch priorities (lower runs first; bucketed into 4 tiers:
/// `<100`, `100..199`, `200..299`, `300+`).
pub const PRIORITY_FIRST: i32 = 50;
pub const PRIORITY_TRAINER: i32 = 100;
pub const PRIORITY_CAM_OVERRIDE: i32 = 100;
pub const PRIORITY_MP: i32 = 200;
pub const PRIORITY_MP_NAMETAGS: i32 = 200;

/// Present compositing priorities (lower records earlier onto the shared
/// `ID3D12GraphicsCommandList`).
pub const PRESENT_PRIORITY_POSTFX: i32 = 100;
pub const PRESENT_PRIORITY_MENU: i32 = 200;
pub const PRESENT_PRIORITY_MP_HUD: i32 = 300;
pub const PRESENT_PRIORITY_TOASTS: i32 = 400;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallsiteKind {
    MainTick = 0,
    PauseSafeTick = 1,
    CamUpdate = 2,
}

#[derive(Clone, Copy, Debug)]
pub struct CallsiteSpec {
    pub kind: CallsiteKind,
    pub callsite_addr: usize,
    pub expected_orig_target: usize,
    /// Allow chaining if an external mod already patched `E8 rel32` to committed RX/RWX memory.
    pub allow_foreign_e8_chain: bool,
}

pub type TickCallback = unsafe extern "system" fn(user_data: usize);

/// C-ABI frame context passed to every Present subscriber while `backbuffer` is in
/// `D3D12_RESOURCE_STATE_RENDER_TARGET` on the host's single shared `ID3D12GraphicsCommandList`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PresentFrameCtx {
    pub struct_size: u32,
    pub width: u32,
    pub height: u32,
    /// Normalized RTV `DXGI_FORMAT`.
    pub dxgi_format: u32,
    pub backbuffer_index: u32,
    pub _pad: u32,
    /// Borrowed `ID3D12Device*` (do NOT Release).
    pub device: *mut c_void,
    /// Borrowed `ID3D12CommandQueue*` (DIRECT).
    pub queue: *mut c_void,
    /// Borrowed `ID3D12GraphicsCommandList*` (open, `RENDER_TARGET` state).
    pub cmd_list: *mut c_void,
    /// Borrowed `ID3D12Resource*` (`RENDER_TARGET` state).
    pub backbuffer: *mut c_void,
    /// Borrowed `IDXGISwapChain3*`.
    pub swapchain: *mut c_void,
    /// `HWND`.
    pub hwnd: *mut c_void,
}

/// Returns non-zero (`1`) if this callback recorded draw commands onto `ctx.cmd_list`.
pub type PresentRecordFn =
    unsafe extern "system" fn(ctx: *const PresentFrameCtx, user_data: usize) -> u8;
pub type PresentNotifyFn = unsafe extern "system" fn(user_data: usize);
pub type ResizeNotifyFn = unsafe extern "system" fn(swapchain: *mut c_void, user_data: usize);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PresentCallbacks {
    pub priority: i32,
    /// Lock-free flag polled on every Present; if NULL, `record` is called unconditionally.
    pub wants_draw: *const AtomicBool,
    /// Optional lightweight per-Present counter tick (called even when `wants_draw` is false).
    pub on_frame: Option<PresentNotifyFn>,
    pub record: PresentRecordFn,
    pub on_resize: Option<ResizeNotifyFn>,
    pub user_data: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubError {
    MappingCreateFailed(u32),
    AbiMismatch {
        found_major: u32,
        expected_major: u32,
    },
    UnreadableCallsite,
    InvalidCallsiteOpcode(u8),
    ForeignInlineDetour(u8),
    CallsiteTargetMismatch {
        expected: usize,
        actual: usize,
    },
    CallsiteAddressMismatch {
        existing: usize,
        requested: usize,
    },
    NearStubAllocFailed,
    VirtualProtectFailed(u32),
    SlotsFull,
    LatePresentFallbackFailed,
}

impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MappingCreateFailed(e) => write!(f, "HookHub mapping failed (Win32 error {e})"),
            Self::AbiMismatch {
                found_major,
                expected_major,
            } => write!(
                f,
                "HookHub ABI mismatch (found v{found_major}, expected v{expected_major})"
            ),
            Self::UnreadableCallsite => write!(f, "Callsite page unreadable"),
            Self::InvalidCallsiteOpcode(op) => {
                write!(f, "Callsite byte 0x{op:02X} is not CALL rel32 (0xE8)")
            }
            Self::ForeignInlineDetour(op) => {
                write!(f, "Foreign inline detour (0x{op:02X}) at callsite")
            }
            Self::CallsiteTargetMismatch { expected, actual } => write!(
                f,
                "Callsite target 0x{actual:X} does not match expected 0x{expected:X}"
            ),
            Self::CallsiteAddressMismatch {
                existing,
                requested,
            } => write!(
                f,
                "Callsite already installed at 0x{existing:X} (requested 0x{requested:X})"
            ),
            Self::NearStubAllocFailed => {
                write!(f, "Failed to allocate near ±2 GB executable stub")
            }
            Self::VirtualProtectFailed(e) => write!(f, "VirtualProtect failed (Win32 error {e})"),
            Self::SlotsFull => write!(f, "HookHub callback slots full"),
            Self::LatePresentFallbackFailed => {
                write!(f, "Late DX12 dummy-swapchain fallback failed")
            }
        }
    }
}

impl std::error::Error for HubError {}

static PROCESS_EXITING: AtomicBool = AtomicBool::new(false);

/// Call from `DLL_PROCESS_DETACH` when `reserved != null` (process terminating) so token `Drop`
/// skips spinning on `in_flight == 0`.
pub fn unregister_fast_on_process_exit() {
    PROCESS_EXITING.store(true, Ordering::Release);
}

#[inline]
pub(crate) fn is_process_exiting() -> bool {
    PROCESS_EXITING.load(Ordering::Acquire)
}

static GLOBAL_HUB: OnceLock<HookHub> = OnceLock::new();

/// Process-local handle to the shared `HubShared` mapping.
pub struct HookHub {
    mapping: SharedMapping,
}

// SAFETY: `SharedMapping` is `Send + Sync` (all shared fields are atomic or mutex-guarded).
unsafe impl Send for HookHub {}
unsafe impl Sync for HookHub {}

/// RAII token for a registered callsite callback. `Drop` unregisters the callback and waits for
/// `in_flight == 0` (skipped if called from the active tick thread or during process exit).
pub struct TickToken {
    mapping_ptr: *const SharedMapping,
    kind: CallsiteKind,
    slot_idx: usize,
    active: bool,
}

unsafe impl Send for TickToken {}
unsafe impl Sync for TickToken {}

impl Drop for TickToken {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            // SAFETY: For the global hub, `mapping_ptr` is `'static`. For isolated test hubs,
            // callers drop tokens before dropping the test hub.
            let mapping = unsafe { &*self.mapping_ptr };
            callsite::unregister_slot(mapping, self.kind, self.slot_idx);
        }
    }
}

/// RAII token for a registered Present subscriber.
pub struct PresentToken {
    mapping_ptr: *const SharedMapping,
    slot_idx: usize,
    active: bool,
}

unsafe impl Send for PresentToken {}
unsafe impl Sync for PresentToken {}

impl Drop for PresentToken {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let mapping = unsafe { &*self.mapping_ptr };
            present::unregister_slot(mapping, self.slot_idx);
        }
    }
}

/// RAII token for a registered input filter.
pub struct InputToken {
    mapping_ptr: *const SharedMapping,
    slot_idx: usize,
    active: bool,
}

unsafe impl Send for InputToken {}
unsafe impl Sync for InputToken {}

impl Drop for InputToken {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let mapping = unsafe { &*self.mapping_ptr };
            input::unregister_slot(mapping, self.slot_idx);
        }
    }
}

/// RAII token for a registered `skin_mtx_*` GPU skinning-matrix wrapper slot (ABI v1.2+).
///
/// `Drop` disables new entries, drains `in_flight == 0` while keeping `after` valid so in-flight
/// threads complete their skeleton restore, and then clears the slot.
pub struct SkinMtxToken {
    mapping_ptr: *const SharedMapping,
    group: SkinMtxGroup,
    slot_idx: usize,
    patched_callsites: usize,
    active: bool,
}

impl SkinMtxToken {
    /// Number of `E8 rel32` callsites covered by this `skin_mtx_*` group.
    #[inline]
    pub const fn patched_callsites(&self) -> usize {
        self.patched_callsites
    }

    #[inline]
    pub const fn group(&self) -> SkinMtxGroup {
        self.group
    }
}

unsafe impl Send for SkinMtxToken {}
unsafe impl Sync for SkinMtxToken {}

impl Drop for SkinMtxToken {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let mapping = unsafe { &*self.mapping_ptr };
            skin_mtx::unregister_slot(mapping, self.group, self.slot_idx);
        }
    }
}

impl HookHub {
    /// Opens or atomically creates `Local\GotTwoApples_HookHub_v1_<pid>`.
    ///
    /// Safe to call from any thread **outside `DllMain`**. Cheap after first call (`OnceLock`).
    pub fn attach_or_create() -> Result<&'static Self, HubError> {
        if let Some(hub) = GLOBAL_HUB.get() {
            return Ok(hub);
        }
        let pid = std::process::id();
        let mapping = SharedMapping::open_or_create(
            &default_mapping_name(pid),
            &default_mutex_name(pid),
            true,
        )?;
        let _ = GLOBAL_HUB.set(Self { mapping });
        Ok(GLOBAL_HUB.get().expect("GLOBAL_HUB initialized"))
    }

    /// Opens or creates an isolated named hub (for unit tests without polluting the global hub).
    pub fn attach_or_create_named(mapping_name: &str, mutex_name: &str) -> Result<Self, HubError> {
        let mapping = SharedMapping::open_or_create(mapping_name, mutex_name, false)?;
        Ok(Self { mapping })
    }

    /// Exposes the read-only header / shared struct reference for diagnostics and layout tests.
    #[inline]
    pub fn shared(&self) -> &HubShared {
        self.mapping.shared()
    }

    // -- Title Image Base ---------------------------------------------------

    /// Returns the published `game_scarlett_master.exe` PE base if any DLL has found it.
    #[inline]
    pub fn title_base(&self) -> Option<u64> {
        let b = self.mapping.shared().title_image_base.load(Ordering::Acquire);
        (b >= 0x10000).then_some(b)
    }

    /// Publishes `base` if not yet published (first valid base wins) and returns the stored base.
    pub fn publish_title_base(&self, base: u64) -> u64 {
        if base < 0x10000 {
            return self.mapping.shared().title_image_base.load(Ordering::Acquire);
        }
        match self.mapping.shared().title_image_base.compare_exchange(
            0,
            base,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => base,
            Err(existing) => existing,
        }
    }

    // -- Callsites ----------------------------------------------------------

    /// Returns the process-owned stub address if `kind` has already been installed by HookHub.
    #[inline]
    pub fn callsite_stub(&self, kind: CallsiteKind) -> Option<usize> {
        let cs = &self.mapping.shared().callsites[kind as usize];
        if cs.installed.load(Ordering::Acquire) != 0 {
            let stub = cs.stub_mem.load(Ordering::Acquire);
            (stub != 0).then_some(stub)
        } else {
            None
        }
    }

    /// Installs the shared near-stub callsite hook if not yet installed, and registers `cb` at
    /// `priority`.
    pub fn register_callsite(
        &self,
        spec: CallsiteSpec,
        priority: i32,
        cb: TickCallback,
        user_data: usize,
    ) -> Result<TickToken, HubError> {
        let slot_idx = callsite::register_slot(&self.mapping, spec, priority, cb, user_data)?;
        Ok(TickToken {
            mapping_ptr: &self.mapping as *const SharedMapping,
            kind: spec.kind,
            slot_idx,
            active: true,
        })
    }

    // -- DXGI Present / ResizeBuffers ---------------------------------------

    /// Returns `true` if `bin\dxgi.dll` (our proxy exporting `MenyooDX12ProxyMarker`) is loaded.
    #[inline]
    pub fn our_dxgi_proxy_present() -> bool {
        present::our_dxgi_proxy_present()
    }

    /// Claims the DXGI Present host role (`0 -> 1`). Returns `true` if caller won.
    pub fn claim_present_host(&self, is_dxgi_proxy: bool) -> bool {
        present::claim_host(&self.mapping, is_dxgi_proxy)
    }

    /// Records the active DXGI swapchain and `HWND` for cross-DLL diagnostics.
    pub fn set_active_swapchain(&self, swapchain: *mut c_void, hwnd: *mut c_void) {
        let ph = &self.mapping.shared().present;
        ph.active_swapchain
            .store(swapchain as usize, Ordering::Release);
        ph.active_hwnd.store(hwnd as usize, Ordering::Release);
    }

    /// Returns `(swapchain, hwnd)` published by the active Present host.
    pub fn active_swapchain(&self) -> (*mut c_void, *mut c_void) {
        let ph = &self.mapping.shared().present;
        (
            ph.active_swapchain.load(Ordering::Acquire) as *mut c_void,
            ph.active_hwnd.load(Ordering::Acquire) as *mut c_void,
        )
    }

    /// Installs the standalone DXGI Present host (for when `bin\dxgi.dll` is NOT loaded).
    /// Call from the MP DLL's init thread (NEVER inside `DllMain`).
    pub fn ensure_present_host(
        &self,
        opts: StandaloneHostOptions,
    ) -> Result<PresentHostMode, HubError> {
        present_host::ensure_standalone_present_host(self, opts)
    }

    /// Explicitly triggers the Kiero-style dummy-swapchain late-injection fallback.
    pub fn try_late_present_fallback(&self) -> Result<bool, HubError> {
        present_host::install_late_dummy_swapchain_fallback()
    }

    /// Registers a DX12 Present overlay/PostFX subscriber.
    pub fn register_present(&self, cbs: PresentCallbacks) -> Result<PresentToken, HubError> {
        let slot_idx = present::register_slot(&self.mapping, cbs)?;
        Ok(PresentToken {
            mapping_ptr: &self.mapping as *const SharedMapping,
            slot_idx,
            active: true,
        })
    }

    /// Lock-free check: returns `true` if ANY registered Present subscriber wants to draw.
    #[inline]
    pub fn any_present_wants_draw(&self) -> bool {
        present::any_wants_draw(&self.mapping)
    }

    /// Notifies all registered Present subscribers' `on_frame` hooks once per Present.
    #[inline]
    pub fn notify_present_frame(&self) {
        present::notify_frame(&self.mapping);
    }

    /// Dispatches all active Present subscribers in ascending `priority` order onto `ctx.cmd_list`.
    ///
    /// # Safety
    /// All COM pointers inside `ctx` must be valid borrowed pointers for the duration of the call,
    /// with `ctx.backbuffer` in `D3D12_RESOURCE_STATE_RENDER_TARGET` and `ctx.cmd_list` open.
    pub unsafe fn dispatch_present(&self, ctx: &PresentFrameCtx) -> bool {
        unsafe { present::dispatch_present(&self.mapping, ctx) }
    }

    /// Notifies all active Present subscribers before `ResizeBuffers` / `ResizeBuffers1`.
    ///
    /// # Safety
    /// `swapchain` must be the valid `IDXGISwapChain*` pointer being resized (or null in tests).
    pub unsafe fn dispatch_resize(&self, swapchain: *mut c_void) {
        unsafe { present::dispatch_resize(&self.mapping, swapchain) }
    }

    // -- Input Arbitration & Shared larp_hold -------------------------------

    /// Registers a DLL's declarative lock-free [`InputSuppressState`] with the shared input hub.
    pub fn register_input_filter(
        &self,
        state: &'static InputSuppressState,
    ) -> Result<InputToken, HubError> {
        self.register_input_filter_with_callbacks(state, InputFilterCallbacks::default())
    }

    /// Registers a DLL's [`InputSuppressState`] plus optional custom C-ABI filter callbacks.
    pub fn register_input_filter_with_callbacks(
        &self,
        state: &'static InputSuppressState,
        callbacks: InputFilterCallbacks,
    ) -> Result<InputToken, HubError> {
        let slot_idx = input::register_slot(&self.mapping, state as *const _, callbacks)?;
        Ok(InputToken {
            mapping_ptr: &self.mapping as *const SharedMapping,
            slot_idx,
            active: true,
        })
    }

    /// Internal/test registration accepting a raw pointer (caller ensures lifetime exceeds token).
    ///
    /// # Safety
    /// `state` must remain valid until the returned [`InputToken`] is dropped.
    pub unsafe fn register_input_filter_raw(
        &self,
        state: *const InputSuppressState,
        callbacks: InputFilterCallbacks,
    ) -> Result<InputToken, HubError> {
        let slot_idx = input::register_slot(&self.mapping, state, callbacks)?;
        Ok(InputToken {
            mapping_ptr: &self.mapping as *const SharedMapping,
            slot_idx,
            active: true,
        })
    }

    /// Installs the shared host PE32+ IAT input hooks (`user32`, `xinput*`, `hid`) once per process.
    pub fn install_host_input_iat_hooks(&self) -> IatInstallOutcome {
        input::install_host_input_iat_hooks(&self.mapping)
    }

    /// Installs the shared `GWLP_WNDPROC` subclass on `hwnd` once per process/HWND.
    pub fn install_wndproc_subclass(&self, hwnd: *mut c_void) -> bool {
        input::install_wndproc_subclass(&self.mapping, hwnd)
    }

    /// Returns `true` if ANY registered DLL suppresses virtual key `vk`.
    #[inline]
    pub fn blocks_vk(&self, vk: u32) -> bool {
        input::any_blocks_vk(&self.mapping, vk)
    }

    /// Returns `true` if ANY registered DLL suppresses `WM_CHAR` / `WM_SYSCHAR`.
    #[inline]
    pub fn blocks_char(&self) -> bool {
        input::any_blocks_char(&self.mapping)
    }

    /// Dispatches `WM_MOUSEWHEEL` `delta` to subscribers; returns `true` if swallowed.
    #[inline]
    pub fn handle_mouse_wheel(&self, delta: i32) -> bool {
        input::dispatch_mouse_wheel(&self.mapping, delta)
    }

    /// Returns the OR of all XInput button suppression masks for `(user_index, raw_buttons)`.
    #[inline]
    pub fn xinput_suppressed_mask(&self, user_index: u32, raw_buttons: u16) -> u16 {
        input::combined_xinput_mask(&self.mapping, user_index, raw_buttons)
    }

    /// Returns the OR of all `HID_FLAG_*` suppression flags.
    #[inline]
    pub fn hid_suppress_flags(&self) -> u32 {
        input::combined_hid_flags(&self.mapping)
    }

    /// Drives LarpCity's `LARP_TRAINER=1` page (`0x5A52_4F58_0000`) from the union of all
    /// registered `hold_larp_pad` flags. Always writes strictly `0` or `1` to `menu_open`.
    /// Returns `true` if the LarpCity shared page is attached.
    pub fn tick_shared_larp_hold(&self, now_ms: u64) -> bool {
        input::tick_shared_larp_hold_at(&self.mapping, LARP_HOLD_ADDRESS, now_ms)
    }

    /// Drives a LarpCity-style shared page at an explicit address (used by unit tests).
    pub fn tick_shared_larp_hold_at(&self, page_addr: usize, now_ms: u64) -> bool {
        input::tick_shared_larp_hold_at(&self.mapping, page_addr, now_ms)
    }

    /// Returns `true` if LarpCity's shared pad-hold page (`0x5A52_4F58_0000`) has been found.
    #[inline]
    pub fn larp_hold_attached(&self) -> bool {
        self.mapping.shared().input.larp_found.load(Ordering::Acquire) != 0
    }

    /// Resets the cached LarpCity page probe flag (intended for unit tests freeing a mock page).
    pub fn reset_larp_hold_state(&self) {
        let ih = &self.mapping.shared().input;
        ih.larp_found.store(0, Ordering::Release);
        ih.larp_holding.store(0, Ordering::Release);
        ih.larp_last_probe_ms.store(0, Ordering::Release);
        ih.larp_release_until_ms.store(0, Ordering::Release);
    }

    /// Diagnostic bitmask of input slots currently asserting `hold_larp_pad`.
    #[inline]
    pub fn larp_hold_mask(&self) -> u64 {
        self.mapping
            .shared()
            .input
            .larp_hold_mask
            .load(Ordering::Acquire)
    }

    /// Reads the live unified pad button bitmask from LarpCity's shared page if attached.
    #[inline]
    pub fn larp_read_buttons(&self) -> Option<u32> {
        input::larp_read_buttons_at(&self.mapping, LARP_HOLD_ADDRESS)
    }

    // -- Protected Entities (ABI v1.1+) -------------------------------------

    /// Returns `true` if the attached shared mapping includes the protected entities table
    /// (HookHub ABI v1.1+). Older v1.0 mappings return `false` and read as an empty set.
    #[inline]
    pub fn has_protected_entities(&self) -> bool {
        protected::has_table(&self.mapping)
    }

    /// Replaces the entire protected entity set atomically for lock-free readers.
    ///
    /// Zero pointers are skipped and inputs beyond [`MAX_PROTECTED_ENTITIES`] are truncated safely.
    /// Returns the number of entity pointers stored (`0` on older mappings without the table).
    pub fn set_protected_entities(&self, entities: &[u64]) -> usize {
        protected::replace_all(&self.mapping, entities)
    }

    /// Clears all protected entity pointers (e.g. on MP session teardown).
    pub fn clear_protected_entities(&self) {
        protected::clear(&self.mapping);
    }

    /// Returns a lock-free snapshot of all protected entity pointers (empty on older mappings).
    pub fn protected_entities(&self) -> Vec<u64> {
        let mut out = Vec::new();
        protected::extend_snapshot(&self.mapping, &mut out);
        out
    }

    /// Replaces `out` with a lock-free snapshot of all protected entity pointers.
    pub fn snapshot_protected_entities(&self, out: &mut Vec<u64>) {
        out.clear();
        protected::extend_snapshot(&self.mapping, out);
    }

    /// Appends a lock-free snapshot of all protected entity pointers onto `out`.
    pub fn extend_protected_entities(&self, out: &mut Vec<u64>) {
        protected::extend_snapshot(&self.mapping, out);
    }

    /// Lock-free zero-allocation check: returns `true` if `entity` is currently protected.
    #[inline]
    pub fn is_entity_protected(&self, entity: u64) -> bool {
        protected::contains(&self.mapping, entity)
    }

    /// Returns the monotonic generation counter incremented on each publish/clear (`0` if unsupported).
    #[inline]
    pub fn protected_entities_generation(&self) -> u64 {
        protected::generation(&self.mapping)
    }

    // -- Shared `skin_mtx_*` Chaining (ABI v1.2+) ---------------------------

    /// Returns `true` if the attached shared mapping supports `skin_mtx_*` chaining (ABI v1.2+).
    #[inline]
    pub fn has_skin_mtx(&self) -> bool {
        skin_mtx::has_table(&self.mapping)
    }

    /// Returns the process-owned dispatcher stub address if `group` is already installed.
    #[inline]
    pub fn skin_mtx_stub(&self, group: SkinMtxGroup) -> Option<usize> {
        let table = skin_mtx::get_table(&self.mapping)?;
        let grp = &table.groups[group.index()];
        if grp.installed.load(Ordering::Acquire) != 0 {
            let stub = grp.stub_mem.load(Ordering::Acquire);
            (stub != 0).then_some(stub)
        } else {
            None
        }
    }

    /// Registers a `before -> orig -> after` wrapper on `spec.group`.
    ///
    /// Installs the shared near-stub across all callsites in `spec.callsites` ONCE (whichever DLL
    /// registers first); subsequent DLLs register into free slots without double-patching.
    pub fn register_skin_mtx(
        &self,
        spec: SkinMtxGroupSpec<'_>,
        callbacks: SkinMtxCallbacks,
    ) -> Result<SkinMtxToken, HubError> {
        let (slot_idx, patched_callsites) =
            skin_mtx::register_slot(&self.mapping, &spec, callbacks)?;
        Ok(SkinMtxToken {
            mapping_ptr: &self.mapping as *const SharedMapping,
            group: spec.group,
            slot_idx,
            patched_callsites,
            active: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc,
        VirtualFree,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(1);

    fn isolated_hub(tag: &str) -> (HookHub, String, String) {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let map = format!("Local\\G2A_HookHub_Test_{tag}_{pid}_{id}");
        let mtx = format!("Local\\G2A_HookHub_TestMtx_{tag}_{pid}_{id}");
        let hub = HookHub::attach_or_create_named(&map, &mtx).expect("create isolated hub");
        (hub, map, mtx)
    }

    /// Synthesizes an authentic x64 executable page:
    ///   +0x00: sub rsp, 0x28
    ///   +0x04: call rel32 (+0x14)   <-- callsite
    ///   +0x09: add rsp, 0x28
    ///   +0x0D: ret
    ///   +0x14: mov rax, orig_fn; jmp rax  <-- orig_target
    struct FakeCallsitePage {
        page: *mut u8,
        callsite: usize,
        orig_target: usize,
    }

    impl FakeCallsitePage {
        fn new(orig_fn: extern "system" fn()) -> Self {
            let page = unsafe {
                VirtualAlloc(
                    std::ptr::null(),
                    4096,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                ) as *mut u8
            };
            assert!(!page.is_null(), "VirtualAlloc failed");
            let callsite = page as usize + 4;
            let orig_target = page as usize + 0x14;
            let orig_rel32 = (orig_target as isize - (callsite + 5) as isize) as i32;
            let mut buf = [0x90u8; 0x30];
            buf[0..4].copy_from_slice(&[0x48, 0x83, 0xEC, 0x28]);
            buf[4] = 0xE8;
            buf[5..9].copy_from_slice(&orig_rel32.to_le_bytes());
            buf[9..13].copy_from_slice(&[0x48, 0x83, 0xC4, 0x28]);
            buf[13] = 0xC3;
            buf[0x14..0x16].copy_from_slice(&[0x48, 0xB8]);
            buf[0x16..0x1E].copy_from_slice(&(orig_fn as *const () as u64).to_le_bytes());
            buf[0x1E..0x20].copy_from_slice(&[0xFF, 0xE0]);
            unsafe {
                std::ptr::copy_nonoverlapping(buf.as_ptr(), page, buf.len());
                let _ = FlushInstructionCache(GetCurrentProcess(), page.cast(), buf.len());
            }
            Self {
                page,
                callsite,
                orig_target,
            }
        }

        fn call(&self) {
            let f: extern "system" fn() = unsafe { std::mem::transmute(self.page) };
            f();
        }
    }

    impl Drop for FakeCallsitePage {
        fn drop(&mut self) {
            unsafe {
                let _ = VirtualFree(self.page.cast(), 0, MEM_RELEASE);
            }
        }
    }

    #[test]
    fn shared_mapping_layout_and_versioning() {
        assert_eq!(std::mem::size_of::<CallbackSlot>(), 32);
        assert_eq!(std::mem::offset_of!(CallbackSlot, fn_ptr), 0x00);
        assert_eq!(std::mem::offset_of!(CallbackSlot, user_data), 0x08);
        assert_eq!(std::mem::offset_of!(CallbackSlot, in_flight), 0x10);
        assert_eq!(std::mem::offset_of!(CallbackSlot, priority), 0x14);
        assert_eq!(std::mem::offset_of!(CallbackSlot, active), 0x18);
        assert!(std::mem::size_of::<HubShared>() <= HUB_MAPPING_SIZE);

        let (hub_a, map, mtx) = isolated_hub("layout");
        assert_eq!(hub_a.shared().magic, HUB_MAGIC);
        assert_eq!(hub_a.shared().abi_major, HUB_ABI_MAJOR);
        assert_eq!(hub_a.shared().abi_minor, HUB_ABI_MINOR);
        assert_eq!(
            hub_a.shared().struct_size as usize,
            std::mem::size_of::<HubShared>()
        );

        // Second handle attaches to the exact same mapping and sees published title_base.
        let hub_b = HookHub::attach_or_create_named(&map, &mtx).expect("re-attach");
        assert_eq!(hub_b.title_base(), None);
        assert_eq!(hub_a.publish_title_base(0x1_4000_0000), 0x1_4000_0000);
        assert_eq!(hub_b.title_base(), Some(0x1_4000_0000));
        // First valid base wins; subsequent publishes cannot overwrite it.
        assert_eq!(hub_b.publish_title_base(0x7FFD_1234_0000), 0x1_4000_0000);
        assert_eq!(hub_a.title_base(), Some(0x1_4000_0000));

        // Corrupt abi_major in the shared header and verify a new attacher gets AbiMismatch.
        unsafe {
            let mut_ptr = hub_a.mapping.ptr;
            (*mut_ptr).abi_major = 99;
        }
        let err = HookHub::attach_or_create_named(&map, &mtx).err();
        assert_eq!(
            err,
            Some(HubError::AbiMismatch {
                found_major: 99,
                expected_major: HUB_ABI_MAJOR,
            })
        );
    }

    #[test]
    fn callsite_dispatch_priority_order_user_data_and_unload_safety() {
        static TRACE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        extern "system" fn fake_orig() {
            TRACE.lock().unwrap().push(1);
        }
        unsafe extern "system" fn cb_push(user_data: usize) {
            TRACE.lock().unwrap().push(user_data);
        }

        TRACE.lock().unwrap().clear();
        let fake = FakeCallsitePage::new(fake_orig);
        let (hub, map, mtx) = isolated_hub("callsite_prio");
        let hub_second_dll = HookHub::attach_or_create_named(&map, &mtx).expect("second dll");

        // Register MP (priority 200) FIRST, then Trainer (priority 100), then First (priority 50),
        // then Late (priority 350) — simulating GotTwoApplesMP loading 20s before dxgi.dll!
        let spec = CallsiteSpec {
            kind: CallsiteKind::MainTick,
            callsite_addr: fake.callsite,
            expected_orig_target: fake.orig_target,
            allow_foreign_e8_chain: true,
        };
        let tok_mp = hub
            .register_callsite(spec, PRIORITY_MP, cb_push, 200)
            .expect("register MP");
        let tok_trainer = hub_second_dll
            .register_callsite(spec, PRIORITY_TRAINER, cb_push, 100)
            .expect("register Trainer");
        let tok_first = hub
            .register_callsite(spec, PRIORITY_FIRST, cb_push, 50)
            .expect("register First");
        let tok_late = hub_second_dll
            .register_callsite(spec, 350, cb_push, 350)
            .expect("register Late");

        fake.call();
        assert_eq!(*TRACE.lock().unwrap(), vec![1, 50, 100, 200, 350]);

        // Unload the FIRST installer (MP) and First: Trainer + Late still fire cleanly!
        TRACE.lock().unwrap().clear();
        drop(tok_mp);
        drop(tok_first);
        fake.call();
        assert_eq!(*TRACE.lock().unwrap(), vec![1, 100, 350]);

        // Unload all remaining callbacks: only original target executes!
        TRACE.lock().unwrap().clear();
        drop(tok_trainer);
        drop(tok_late);
        fake.call();
        assert_eq!(*TRACE.lock().unwrap(), vec![1]);
    }

    #[test]
    fn callsite_chains_foreign_e8_and_rejects_e9_detour() {
        static HITS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
        extern "system" fn orig_fn() {
            HITS.lock().unwrap().push("orig");
        }
        extern "system" fn foreign_fn() {
            HITS.lock().unwrap().push("foreign");
            orig_fn();
        }
        unsafe extern "system" fn hub_cb(_: usize) {
            HITS.lock().unwrap().push("hub");
        }

        // 1. Foreign E8 hook pointing to committed RX/RWX memory: chains cleanly!
        let fake = FakeCallsitePage::new(orig_fn);
        let foreign_stub = callsite::alloc_near(fake.callsite).expect("alloc_near foreign");
        let mut fcode = [0u8; 12];
        fcode[0..2].copy_from_slice(&[0x48, 0xB8]);
        fcode[2..10].copy_from_slice(&(foreign_fn as *const () as u64).to_le_bytes());
        fcode[10..12].copy_from_slice(&[0xFF, 0xE0]); // jmp rax
        unsafe {
            std::ptr::copy_nonoverlapping(fcode.as_ptr(), foreign_stub, fcode.len());
            let _ = FlushInstructionCache(GetCurrentProcess(), foreign_stub.cast(), fcode.len());
            let rel = (foreign_stub as isize - (fake.callsite + 5) as isize) as i32;
            std::ptr::write_unaligned((fake.callsite + 1) as *mut i32, rel);
            let _ = FlushInstructionCache(GetCurrentProcess(), fake.callsite as *const _, 5);
        }

        let (hub, _, _) = isolated_hub("foreign_e8");
        // Strict mode (`allow_foreign_e8_chain: false`) must reject the mismatch.
        let strict_err = hub
            .register_callsite(
                CallsiteSpec {
                    kind: CallsiteKind::PauseSafeTick,
                    callsite_addr: fake.callsite,
                    expected_orig_target: fake.orig_target,
                    allow_foreign_e8_chain: false,
                },
                PRIORITY_TRAINER,
                hub_cb,
                0,
            )
            .err();
        assert!(matches!(
            strict_err,
            Some(HubError::CallsiteTargetMismatch { .. })
        ));

        // Chaining mode succeeds and executes foreign -> orig -> hub!
        let tok = hub
            .register_callsite(
                CallsiteSpec {
                    kind: CallsiteKind::PauseSafeTick,
                    callsite_addr: fake.callsite,
                    expected_orig_target: fake.orig_target,
                    allow_foreign_e8_chain: true,
                },
                PRIORITY_TRAINER,
                hub_cb,
                0,
            )
            .expect("foreign E8 chain");
        HITS.lock().unwrap().clear();
        fake.call();
        assert_eq!(*HITS.lock().unwrap(), vec!["foreign", "orig", "hub"]);
        drop(tok);
        unsafe {
            let _ = VirtualFree(foreign_stub.cast(), 0, MEM_RELEASE);
        }

        // 2. Foreign E9 inline JMP detour must be refused with ForeignInlineDetour(0xE9).
        let fake_e9 = FakeCallsitePage::new(orig_fn);
        unsafe {
            *(fake_e9.callsite as *mut u8) = 0xE9;
        }
        let err_e9 = hub
            .register_callsite(
                CallsiteSpec {
                    kind: CallsiteKind::CamUpdate,
                    callsite_addr: fake_e9.callsite,
                    expected_orig_target: fake_e9.orig_target,
                    allow_foreign_e8_chain: true,
                },
                PRIORITY_CAM_OVERRIDE,
                hub_cb,
                0,
            )
            .err();
        assert_eq!(err_e9, Some(HubError::ForeignInlineDetour(0xE9)));
    }

    #[test]
    fn present_dispatch_respects_priority_wants_draw_and_resize() {
        static ORDER: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        static FRAME_NOTIFIES: AtomicUsize = AtomicUsize::new(0);
        static RESIZE_NOTIFIES: AtomicUsize = AtomicUsize::new(0);
        static WANTS_A: AtomicBool = AtomicBool::new(false);
        static WANTS_B: AtomicBool = AtomicBool::new(false);

        unsafe extern "system" fn on_frame(_ud: usize) {
            FRAME_NOTIFIES.fetch_add(1, Ordering::Relaxed);
        }
        unsafe extern "system" fn on_resize(_sc: *mut c_void, ud: usize) {
            RESIZE_NOTIFIES.fetch_add(ud, Ordering::Relaxed);
        }
        unsafe extern "system" fn rec_draw(_ctx: *const PresentFrameCtx, ud: usize) -> u8 {
            ORDER.lock().unwrap().push(ud);
            1
        }

        ORDER.lock().unwrap().clear();
        FRAME_NOTIFIES.store(0, Ordering::Relaxed);
        RESIZE_NOTIFIES.store(0, Ordering::Relaxed);
        WANTS_A.store(false, Ordering::Release);
        WANTS_B.store(false, Ordering::Release);

        let (hub, _, _) = isolated_hub("present");
        assert!(hub.claim_present_host(true));
        assert!(!hub.claim_present_host(false));

        // Register MP HUD (300) before Menu (200) before PostFX (100).
        let tok_mp = hub
            .register_present(PresentCallbacks {
                priority: PRESENT_PRIORITY_MP_HUD,
                wants_draw: &WANTS_B as *const AtomicBool,
                on_frame: Some(on_frame),
                record: rec_draw,
                on_resize: Some(on_resize),
                user_data: 300,
            })
            .expect("register MP HUD");
        let tok_menu = hub
            .register_present(PresentCallbacks {
                priority: PRESENT_PRIORITY_MENU,
                wants_draw: &WANTS_A as *const AtomicBool,
                on_frame: Some(on_frame),
                record: rec_draw,
                on_resize: Some(on_resize),
                user_data: 200,
            })
            .expect("register Menu");
        let tok_postfx = hub
            .register_present(PresentCallbacks {
                priority: PRESENT_PRIORITY_POSTFX,
                wants_draw: &WANTS_A as *const AtomicBool,
                on_frame: None,
                record: rec_draw,
                on_resize: None,
                user_data: 100,
            })
            .expect("register PostFX");

        // Idle fast path: neither wants draw.
        hub.notify_present_frame();
        assert_eq!(FRAME_NOTIFIES.load(Ordering::Relaxed), 2);
        assert!(!hub.any_present_wants_draw());

        let ctx = PresentFrameCtx {
            struct_size: std::mem::size_of::<PresentFrameCtx>() as u32,
            width: 1920,
            height: 1080,
            dxgi_format: 28,
            backbuffer_index: 0,
            _pad: 0,
            device: std::ptr::null_mut(),
            queue: std::ptr::null_mut(),
            cmd_list: std::ptr::null_mut(),
            backbuffer: std::ptr::null_mut(),
            swapchain: std::ptr::null_mut(),
            hwnd: std::ptr::null_mut(),
        };

        // Only MP HUD wants draw.
        WANTS_B.store(true, Ordering::Release);
        assert!(hub.any_present_wants_draw());
        assert!(unsafe { hub.dispatch_present(&ctx) });
        assert_eq!(*ORDER.lock().unwrap(), vec![300]);

        // Both Menu+PostFX and MP HUD want draw -> strict ascending priority 100, 200, 300.
        ORDER.lock().unwrap().clear();
        WANTS_A.store(true, Ordering::Release);
        assert!(unsafe { hub.dispatch_present(&ctx) });
        assert_eq!(*ORDER.lock().unwrap(), vec![100, 200, 300]);

        // Resize notifies both Menu and MP HUD.
        unsafe { hub.dispatch_resize(std::ptr::null_mut()) };
        assert_eq!(RESIZE_NOTIFIES.load(Ordering::Relaxed), 500);

        drop(tok_postfx);
        drop(tok_menu);
        drop(tok_mp);
        assert!(!hub.any_present_wants_draw());
    }

    #[test]
    fn input_or_mask_and_two_dll_larp_hold_arbitration() {
        let (hub, _, _) = isolated_hub("input_larp");

        let trainer_state = InputSuppressState::new(0x76); // F7
        let mp_state = InputSuppressState::new(0x7A); // F11
        mp_state
            .block_pad_toggle_chord
            .store(0x0208, Ordering::Relaxed); // RB + D-Pad Right

        let tok_trainer = unsafe {
            hub.register_input_filter_raw(&trainer_state, InputFilterCallbacks::default())
        }
        .expect("reg trainer");
        let tok_mp =
            unsafe { hub.register_input_filter_raw(&mp_state, InputFilterCallbacks::default()) }
                .expect("reg mp");

        // Both open keys are always blocked; unrelated keys pass.
        assert!(hub.blocks_vk(0x76)); // F7
        assert!(hub.blocks_vk(0x7A)); // F11
        assert!(!hub.blocks_vk(0x78)); // F9 (LarpCity perf panel!)
        assert!(!hub.blocks_vk(0x26)); // Up arrow while both closed

        // Opening MP menu blocks menu nav keys (Arrows, Enter, Esc, Backspace, Numpad) without touching W.
        mp_state.block_menu_nav.store(true, Ordering::Release);
        assert!(hub.blocks_vk(0x26));
        assert!(hub.blocks_vk(0x1B)); // Esc
        assert!(hub.blocks_vk(0x0D)); // Enter
        assert!(!hub.blocks_vk(0x57)); // W still passes

        // Modal text prompt blocks W and WM_CHAR.
        mp_state.block_full_keyboard.store(true, Ordering::Release);
        assert!(hub.blocks_vk(0x57));
        assert!(hub.blocks_char());
        mp_state.block_full_keyboard.store(false, Ordering::Release);
        mp_state.block_menu_nav.store(false, Ordering::Release);

        // XInput chord RB + D-Pad Right (0x0208) strips ONLY D-Pad Right (0x0008).
        assert_eq!(hub.xinput_suppressed_mask(0, 0x0208), 0x0008);
        assert_eq!(hub.xinput_suppressed_mask(0, 0x0200), 0x0000);

        // Two-DLL larp_hold arbitration on a synthetic RW page:
        // menu_open MUST stay strictly 1 (never 2!) when BOTH DLLs request hold,
        // and MUST stay 1 when one DLL closes while the other is still open!
        let page_mem = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        assert!(!page_mem.is_null());
        let page_addr = page_mem as usize;
        let page = unsafe { &*(page_addr as *const LarpHoldPage) };
        page.version.store(1, Ordering::Relaxed);
        page.magic.store(LARP_HOLD_MAGIC, Ordering::Release);

        // 1. Both closed: page found, menu_open remains 0.
        assert!(hub.tick_shared_larp_hold_at(page_addr, 1_000));
        assert_eq!(page.menu_open.load(Ordering::Acquire), 0);

        // 2. Trainer opens -> menu_open == 1.
        trainer_state.hold_larp_pad.store(true, Ordering::Release);
        assert!(hub.tick_shared_larp_hold_at(page_addr, 1_010));
        assert_eq!(page.menu_open.load(Ordering::Acquire), 1);

        // 3. MP ALSO requests hold -> menu_open MUST STILL BE STRICTLY 1 (never 2!).
        mp_state.hold_larp_pad.store(true, Ordering::Release);
        assert!(hub.tick_shared_larp_hold_at(page_addr, 1_020));
        assert_eq!(page.menu_open.load(Ordering::Acquire), 1);
        assert_eq!(hub.larp_hold_mask().count_ones(), 2);

        // 4. Trainer closes while MP stays open -> menu_open MUST STAY 1!
        trainer_state.hold_larp_pad.store(false, Ordering::Release);
        assert!(hub.tick_shared_larp_hold_at(page_addr, 1_030));
        assert_eq!(page.menu_open.load(Ordering::Acquire), 1);
        assert_eq!(hub.larp_hold_mask().count_ones(), 1);

        // 5. MP closes while B (0x0008) is still held -> 1500 ms release latch keeps menu_open == 1.
        mp_state.hold_larp_pad.store(false, Ordering::Release);
        page.buttons.store(0x0008, Ordering::Release);
        assert!(hub.tick_shared_larp_hold_at(page_addr, 1_040));
        assert_eq!(page.menu_open.load(Ordering::Acquire), 1);

        // 6. B released -> menu_open returns cleanly to 0.
        page.buttons.store(0, Ordering::Release);
        assert!(hub.tick_shared_larp_hold_at(page_addr, 1_050));
        assert_eq!(page.menu_open.load(Ordering::Acquire), 0);

        drop(tok_trainer);
        drop(tok_mp);
        unsafe {
            let _ = VirtualFree(page_mem, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn process_wide_hub_attach_is_idempotent_and_slots_full_is_reported() {
        let pid = std::process::id();
        assert_eq!(
            default_mapping_name(pid),
            format!("Local\\GotTwoApples_HookHub_v1_{pid}")
        );
        let h1 = HookHub::attach_or_create().expect("attach 1");
        let h2 = HookHub::attach_or_create().expect("attach 2");
        assert!(std::ptr::eq(h1, h2));
        assert_eq!(h1.shared().magic, HUB_MAGIC);

        // Filling all 4 slots in one priority bucket returns HubError::SlotsFull on the 5th.
        extern "system" fn dummy_orig() {}
        unsafe extern "system" fn dummy_cb(_: usize) {}
        let fake = FakeCallsitePage::new(dummy_orig);
        let (hub, _, _) = isolated_hub("slots_full");
        let spec = CallsiteSpec {
            kind: CallsiteKind::CamUpdate,
            callsite_addr: fake.callsite,
            expected_orig_target: fake.orig_target,
            allow_foreign_e8_chain: false,
        };
        let mut tokens = Vec::new();
        for i in 0..4 {
            tokens.push(
                hub.register_callsite(spec, PRIORITY_TRAINER, dummy_cb, i)
                    .expect("bucket slot"),
            );
        }
        assert_eq!(
            hub.register_callsite(spec, PRIORITY_TRAINER, dummy_cb, 99)
                .err(),
            Some(HubError::SlotsFull)
        );
        // Dropping one slot immediately frees it for reuse.
        tokens.pop();
        let reused = hub
            .register_callsite(spec, PRIORITY_TRAINER, dummy_cb, 42)
            .expect("reused slot");
        drop(reused);
        drop(tokens);
    }

    #[test]
    fn protected_entities_round_trip_overwrite_clear_and_overflow() {
        let (hub_writer, map, mtx) = isolated_hub("protected_rt");
        let hub_reader = HookHub::attach_or_create_named(&map, &mtx).expect("reader attach");

        assert!(hub_writer.has_protected_entities());
        assert!(hub_reader.has_protected_entities());
        assert_eq!(hub_reader.protected_entities_generation(), 0);
        assert!(hub_reader.protected_entities().is_empty());
        assert!(!hub_reader.is_entity_protected(0x1000));

        // 1. Write initial set (with embedded 0s filtered out) and read from second handle.
        let stored = hub_writer.set_protected_entities(&[0x1000, 0, 0x2000, 0x3000, 0]);
        assert_eq!(stored, 3);
        assert_eq!(hub_reader.protected_entities_generation(), 1);
        assert_eq!(hub_reader.protected_entities(), vec![0x1000, 0x2000, 0x3000]);
        assert!(hub_reader.is_entity_protected(0x1000));
        assert!(hub_reader.is_entity_protected(0x2000));
        assert!(hub_reader.is_entity_protected(0x3000));
        assert!(!hub_reader.is_entity_protected(0));
        assert!(!hub_reader.is_entity_protected(0x4000));

        // 2. Extend an existing exclude Vec without clobbering existing items.
        let mut exclude = vec![0xDEAD];
        hub_reader.extend_protected_entities(&mut exclude);
        assert_eq!(exclude, vec![0xDEAD, 0x1000, 0x2000, 0x3000]);

        // 3. Overwrite with a smaller set -> old tail entries must vanish.
        let stored2 = hub_writer.set_protected_entities(&[0xAAAA, 0xBBBB]);
        assert_eq!(stored2, 2);
        assert_eq!(hub_reader.protected_entities_generation(), 2);
        assert_eq!(hub_reader.protected_entities(), vec![0xAAAA, 0xBBBB]);
        assert!(hub_reader.is_entity_protected(0xAAAA));
        assert!(!hub_reader.is_entity_protected(0x1000));
        assert!(!hub_reader.is_entity_protected(0x3000));

        // 4. Clear -> empty set, generation advances.
        hub_writer.clear_protected_entities();
        assert_eq!(hub_reader.protected_entities_generation(), 3);
        assert!(hub_reader.protected_entities().is_empty());
        assert!(!hub_reader.is_entity_protected(0xAAAA));

        // 5. Capacity overflow -> truncated cleanly at MAX_PROTECTED_ENTITIES, no UB/panic.
        let oversized: Vec<u64> = (1..=(MAX_PROTECTED_ENTITIES as u64 + 64))
            .map(|i| 0x7FF0_0000 + i * 0x10)
            .collect();
        let stored_cap = hub_writer.set_protected_entities(&oversized);
        assert_eq!(stored_cap, MAX_PROTECTED_ENTITIES);
        assert_eq!(hub_reader.protected_entities_generation(), 4);
        let mut snap = vec![0x1111];
        hub_reader.snapshot_protected_entities(&mut snap);
        assert_eq!(snap.len(), MAX_PROTECTED_ENTITIES);
        assert_eq!(snap.as_slice(), &oversized[..MAX_PROTECTED_ENTITIES]);
        assert!(hub_reader.is_entity_protected(oversized[0]));
        assert!(hub_reader.is_entity_protected(oversized[MAX_PROTECTED_ENTITIES - 1]));
        assert!(!hub_reader.is_entity_protected(oversized[MAX_PROTECTED_ENTITIES]));
    }

    #[test]
    fn protected_entities_older_smaller_abi_section_reads_as_empty() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, UnmapViewOfFile,
        };

        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let map_name = format!("Local\\G2A_HookHub_Test_OldAbi_{pid}_{id}");
        let mtx_name = format!("Local\\G2A_HookHub_TestMtx_OldAbi_{pid}_{id}");
        let map_w: Vec<u16> = map_name.encode_utf16().chain(std::iter::once(0)).collect();

        // Simulate an older HookHub v1.0 DLL creating the 4 KiB mapping with the smaller
        // pre-v1.1 `struct_size` (ending right before `protected_entities`).
        let old_struct_size = std::mem::offset_of!(HubShared, protected_entities) as u32;
        assert!(old_struct_size < PROTECTED_ENTITIES_MIN_STRUCT_SIZE as u32);

        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                HUB_MAPPING_SIZE as u32,
                map_w.as_ptr(),
            )
        };
        assert!(!handle.is_null(), "CreateFileMappingW failed");
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, HUB_MAPPING_SIZE) };
        assert!(!view.Value.is_null(), "MapViewOfFile failed");

        let sentinel_entity = 0x55AA_1234_5678_9000u64;
        unsafe {
            let ptr = view.Value.cast::<HubShared>();
            (*ptr).magic = HUB_MAGIC;
            (*ptr).abi_major = HUB_ABI_MAJOR;
            (*ptr).abi_minor = 0;
            (*ptr).struct_size = old_struct_size;
            (*ptr).init_state.store(shared::INIT_READY, Ordering::Release);
            // Plant non-zero sentinel data past `old_struct_size` to prove v1.1 readers/writers
            // never read or clobber memory outside the older mapping's declared struct_size.
            (*ptr).protected_entities.count.store(1, Ordering::Relaxed);
            (*ptr).protected_entities.generation.store(77, Ordering::Relaxed);
            (*ptr).protected_entities.entities[0].store(sentinel_entity, Ordering::Relaxed);
        }

        // Attach via the normal v1.1 API: must succeed and treat the table as empty/unsupported.
        let hub = HookHub::attach_or_create_named(&map_name, &mtx_name)
            .expect("v1.1 must attach cleanly to v1.0 mapping");
        assert!(!hub.has_protected_entities());
        assert!(hub.protected_entities().is_empty());
        assert!(!hub.is_entity_protected(sentinel_entity));
        assert_eq!(hub.protected_entities_generation(), 0);

        let mut exclude = vec![0xCAFE];
        hub.extend_protected_entities(&mut exclude);
        assert_eq!(exclude, vec![0xCAFE]);

        // Writer on an older mapping must be a safe no-op and leave bytes past `old_struct_size` untouched.
        assert_eq!(hub.set_protected_entities(&[0x1234, 0x5678]), 0);
        hub.clear_protected_entities();
        unsafe {
            let ptr = view.Value.cast::<HubShared>();
            assert_eq!(
                (*ptr).protected_entities.entities[0].load(Ordering::Relaxed),
                sentinel_entity
            );
            assert_eq!(
                (*ptr).protected_entities.generation.load(Ordering::Relaxed),
                77
            );
        }

        drop(hub);
        unsafe {
            let _ = UnmapViewOfFile(view);
            let _ = CloseHandle(handle);
        }
    }

    /// Synthesizes an authentic x64 5-arg callsite page:
    ///   +0x00: sub rsp, 0x38
    ///   +0x04: mov rax, [rsp + 0x60]   ; incoming 5th arg (0x38 + 0x28 = 0x60)
    ///   +0x09: mov [rsp + 0x20], rax   ; forward as outgoing 5th arg
    ///   +0x0E: call rel32 (+0x20)      <-- callsite
    ///   +0x13: add rsp, 0x38
    ///   +0x17: ret
    ///   +0x20: mov rax, orig_fn; jmp rax <-- orig_target
    struct FakeSkinMtx5Page {
        page: *mut u8,
        callsite: usize,
        orig_target: usize,
    }

    impl FakeSkinMtx5Page {
        fn new(orig_fn: usize) -> Self {
            let page = unsafe {
                VirtualAlloc(
                    std::ptr::null(),
                    4096,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                ) as *mut u8
            };
            assert!(!page.is_null(), "VirtualAlloc failed");
            let callsite = page as usize + 0x0E;
            let orig_target = page as usize + 0x20;
            let orig_rel32 = (orig_target as isize - (callsite + 5) as isize) as i32;
            let mut buf = [0x90u8; 0x34];
            // +0x00: sub rsp, 0x38
            buf[0x00..0x04].copy_from_slice(&[0x48, 0x83, 0xEC, 0x38]);
            // +0x04: mov rax, [rsp + 0x60]
            buf[0x04..0x09].copy_from_slice(&[0x48, 0x8B, 0x44, 0x24, 0x60]);
            // +0x09: mov [rsp + 0x20], rax
            buf[0x09..0x0E].copy_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x20]);
            // +0x0E: call rel32
            buf[0x0E] = 0xE8;
            buf[0x0F..0x13].copy_from_slice(&orig_rel32.to_le_bytes());
            // +0x13: add rsp, 0x38
            buf[0x13..0x17].copy_from_slice(&[0x48, 0x83, 0xC4, 0x38]);
            // +0x17: ret
            buf[0x17] = 0xC3;
            // +0x20: mov rax, orig_fn; jmp rax
            buf[0x20..0x22].copy_from_slice(&[0x48, 0xB8]);
            buf[0x22..0x2A].copy_from_slice(&(orig_fn as u64).to_le_bytes());
            buf[0x2A..0x2C].copy_from_slice(&[0xFF, 0xE0]);
            unsafe {
                std::ptr::copy_nonoverlapping(buf.as_ptr(), page, buf.len());
                let _ = FlushInstructionCache(GetCurrentProcess(), page.cast(), buf.len());
            }
            Self {
                page,
                callsite,
                orig_target,
            }
        }

        fn call5(&self, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64) {
            let f: extern "system" fn(u64, u64, u64, u64, u64) =
                unsafe { std::mem::transmute(self.page) };
            f(a0, a1, a2, a3, a4);
        }
    }

    impl Drop for FakeSkinMtx5Page {
        fn drop(&mut self) {
            unsafe {
                let _ = VirtualFree(self.page.cast(), 0, MEM_RELEASE);
            }
        }
    }

    #[test]
    fn skin_mtx_coexistence_lifo_five_args_and_unload_safety() {
        static TRACE: Mutex<Vec<String>> = Mutex::new(Vec::new());

        extern "system" fn fake_mp_orig(
            out_mset: u64,
            skel: u64,
            remap: u64,
            count: u32,
            is_dq: u8,
        ) {
            TRACE.lock().unwrap().push(format!(
                "orig:{out_mset:#x}:{skel:#x}:{remap:#x}:{count}:{is_dq}"
            ));
        }

        unsafe extern "system" fn before_a(args: *const SkinMtxArgs, user_data: usize) -> usize {
            let a = unsafe { &*args };
            TRACE.lock().unwrap().push(format!(
                "beforeA:{user_data}:skel={:#x}:dq={}",
                a.mp_skel(),
                u8::from(a.mp_is_dq())
            ));
            // Non-zero token when skel == 0x2222; 0 skips after_a!
            if a.mp_skel() == 0x2222 { 0xA001 } else { 0 }
        }
        unsafe extern "system" fn after_a(token: usize, user_data: usize) {
            TRACE
                .lock()
                .unwrap()
                .push(format!("afterA:{user_data}:{token:#x}"));
        }

        unsafe extern "system" fn before_b(args: *const SkinMtxArgs, user_data: usize) -> usize {
            let a = unsafe { &*args };
            TRACE.lock().unwrap().push(format!(
                "beforeB:{user_data}:skel={:#x}:dq={}",
                a.mp_skel(),
                u8::from(a.mp_is_dq())
            ));
            0xB002
        }
        unsafe extern "system" fn after_b(token: usize, user_data: usize) {
            TRACE
                .lock()
                .unwrap()
                .push(format!("afterB:{user_data}:{token:#x}"));
        }

        TRACE.lock().unwrap().clear();
        let fake1 = FakeSkinMtx5Page::new(fake_mp_orig as *const () as usize);
        let (hub_mp, map, mtx) = isolated_hub("skin_mtx_coex");
        let hub_menu = HookHub::attach_or_create_named(&map, &mtx).expect("attach menu hub");
        assert!(hub_mp.has_skin_mtx());
        assert!(hub_menu.has_skin_mtx());

        let callsites = [fake1.callsite];
        let spec = SkinMtxGroupSpec {
            group: SkinMtxGroup::Mp,
            callsites: &callsites,
            expected_orig_target: fake1.orig_target,
            allow_foreign_e8_chain: true,
        };

        // DLL 1 (MP) installs the callsite first.
        let tok_a = hub_mp
            .register_skin_mtx(
                spec,
                SkinMtxCallbacks {
                    before: before_a,
                    after: Some(after_a),
                    user_data: 1,
                },
            )
            .expect("register MP skin_mtx");
        assert_eq!(tok_a.patched_callsites(), 1);
        let stub_after_a = hub_mp.skin_mtx_stub(SkinMtxGroup::Mp).expect("stub installed");
        let patched_rel32_after_a = unsafe { std::ptr::read_unaligned((fake1.callsite + 1) as *const i32) };

        // DLL 2 (Menu Body Sculptor) attaches second: must NOT double-patch!
        let tok_b = hub_menu
            .register_skin_mtx(
                spec,
                SkinMtxCallbacks {
                    before: before_b,
                    after: Some(after_b),
                    user_data: 2,
                },
            )
            .expect("register Menu skin_mtx");
        assert_eq!(hub_menu.skin_mtx_stub(SkinMtxGroup::Mp), Some(stub_after_a));
        let patched_rel32_after_b = unsafe { std::ptr::read_unaligned((fake1.callsite + 1) as *const i32) };
        assert_eq!(
            patched_rel32_after_a, patched_rel32_after_b,
            "second DLL must not re-patch the callsite"
        );

        // Call with skel=0x2222, is_dq=1 -> both run before, orig gets exact 5 args, LIFO after (B then A).
        fake1.call5(0x1111, 0x2222, 0x3333, 42, 1);
        assert_eq!(
            *TRACE.lock().unwrap(),
            vec![
                "beforeA:1:skel=0x2222:dq=1",
                "beforeB:2:skel=0x2222:dq=1",
                "orig:0x1111:0x2222:0x3333:42:1",
                "afterB:2:0xb002",
                "afterA:1:0xa001",
            ]
        );

        // Call with skel=0x9999 -> beforeA returns 0, so afterA is skipped while afterB still runs.
        TRACE.lock().unwrap().clear();
        fake1.call5(0x1111, 0x9999, 0x3333, 7, 0);
        assert_eq!(
            *TRACE.lock().unwrap(),
            vec![
                "beforeA:1:skel=0x9999:dq=0",
                "beforeB:2:skel=0x9999:dq=0",
                "orig:0x1111:0x9999:0x3333:7:0",
                "afterB:2:0xb002",
            ]
        );

        // Unload DLL 1 (the original installer): DLL 2 still works cleanly!
        TRACE.lock().unwrap().clear();
        drop(tok_a);
        fake1.call5(0xAAAA, 0x2222, 0xCCCC, 99, 1);
        assert_eq!(
            *TRACE.lock().unwrap(),
            vec![
                "beforeB:2:skel=0x2222:dq=1",
                "orig:0xaaaa:0x2222:0xcccc:99:1",
                "afterB:2:0xb002",
            ]
        );

        // Unload DLL 2 too: fast-path tail-jump goes straight to orig with zero callbacks!
        TRACE.lock().unwrap().clear();
        drop(tok_b);
        fake1.call5(0x1, 0x2, 0x3, 4, 1);
        assert_eq!(
            *TRACE.lock().unwrap(),
            vec!["orig:0x1:0x2:0x3:4:1"]
        );
    }

    #[test]
    fn skin_mtx_chains_over_foreign_e8_hook_without_breaking_it() {
        static TRACE: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
        static FOREIGN_ORIG: AtomicUsize = AtomicUsize::new(0);

        extern "system" fn real_orig(_job: *mut u8) {
            TRACE.lock().unwrap().push("orig");
        }
        extern "system" fn foreign_wrapper(job: *mut u8) {
            TRACE.lock().unwrap().push("foreign_before");
            let f: extern "system" fn(*mut u8) =
                unsafe { std::mem::transmute(FOREIGN_ORIG.load(Ordering::Acquire)) };
            f(job);
            TRACE.lock().unwrap().push("foreign_after");
        }
        unsafe extern "system" fn hub_before(_args: *const SkinMtxArgs, _ud: usize) -> usize {
            TRACE.lock().unwrap().push("hub_before");
            1
        }
        unsafe extern "system" fn hub_after(_tok: usize, _ud: usize) {
            TRACE.lock().unwrap().push("hub_after");
        }

        TRACE.lock().unwrap().clear();
        let fake = FakeSkinMtx5Page::new(real_orig as *const () as usize);
        FOREIGN_ORIG.store(fake.orig_target, Ordering::Release);

        // Simulate an older pre-HookHub `bin\dxgi.dll` patching the callsite first.
        let foreign_stub = callsite::alloc_near(fake.callsite).expect("alloc foreign stub");
        let mut code = [0x90u8; 16];
        code[0] = 0x48;
        code[1] = 0xB8;
        code[2..10].copy_from_slice(&(foreign_wrapper as *const () as u64).to_le_bytes());
        code[10] = 0xFF;
        code[11] = 0xE0;
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), foreign_stub, code.len());
            let _ = FlushInstructionCache(GetCurrentProcess(), foreign_stub.cast(), code.len());
            let rel32 = ((foreign_stub as isize) - ((fake.callsite + 5) as isize)) as i32;
            std::ptr::write_unaligned((fake.callsite + 1) as *mut i32, rel32);
            let _ = FlushInstructionCache(GetCurrentProcess(), fake.callsite as *const _, 5);
        }

        let (hub, _map, _mtx) = isolated_hub("skin_mtx_foreign");
        let callsites = [fake.callsite];
        let tok = hub
            .register_skin_mtx(
                SkinMtxGroupSpec {
                    group: SkinMtxGroup::Base,
                    callsites: &callsites,
                    expected_orig_target: fake.orig_target,
                    allow_foreign_e8_chain: true,
                },
                SkinMtxCallbacks {
                    before: hub_before,
                    after: Some(hub_after),
                    user_data: 0,
                },
            )
            .expect("chain over foreign E8 hook");

        fake.call5(0x1234, 0, 0, 0, 0);
        assert_eq!(
            *TRACE.lock().unwrap(),
            vec![
                "hub_before",
                "foreign_before",
                "orig",
                "foreign_after",
                "hub_after"
            ]
        );

        drop(tok);
        unsafe {
            let _ = VirtualFree(foreign_stub.cast(), 0, MEM_RELEASE);
        }
    }
}
