// SPDX-License-Identifier: GPL-3.0-or-later
//! Standalone read-only native Windows HID PlayStation controller reader (DualSense,
//! DualSense Edge, DualShock 4 v1/v2, and Sony DS4 Wireless Adapter over USB or Bluetooth).
//!
//! Used strictly as a fallback when neither LarpCity's shared page (`0x5A52_4F58_0000`) nor
//! HookHub's host `ReadFile` PlayStation HID sniffer is active (e.g. if another DLL installed
//! HookHub's host IAT hooks first, or `vodka.exe` has not opened the pad yet).
//!
//! Safety guarantees:
//! - Opens devices strictly `GENERIC_READ` with `FILE_SHARE_READ | FILE_SHARE_WRITE` and
//!   `FILE_FLAG_OVERLAPPED`.
//! - Never sends `HidD_GetFeature` or `WriteFile` output reports, so it cannot interfere with
//!   VODKA's Bluetooth mode, adaptive triggers, light bar, or haptics.
//! - Uses dynamic `LoadLibraryA` / `GetProcAddress` on `hid.dll`, `setupapi.dll`, and
//!   `kernel32.dll` (zero extra static DLL imports).

use core::ffi::c_void;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gottwoapples_hookhub::input::{
    HiddAttributes, SonyPadKind, classify_sony_pad, decode_ps_buttons_to_larp,
    ps_report_button_offset,
};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress, LoadLibraryA};

const GENERIC_READ: u32 = 0x8000_0000;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
const ERROR_IO_PENDING: u32 = 997;
const ERROR_IO_INCOMPLETE: u32 = 996;
const DIGCF_PRESENT: u32 = 0x0000_0002;
const DIGCF_DEVICEINTERFACE: u32 = 0x0000_0010;
const HIDP_STATUS_SUCCESS: i32 = 0x0011_0000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SpDeviceInterfaceData {
    cb_size: u32,
    interface_class_guid: Guid,
    flags: u32,
    reserved: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct HidpCaps {
    usage: u16,
    usage_page: u16,
    input_report_byte_length: u16,
    output_report_byte_length: u16,
    feature_report_byte_length: u16,
    reserved: [u16; 17],
    number_link_collection_nodes: u16,
    number_input_button_caps: u16,
    number_input_value_caps: u16,
    number_input_data_indices: u16,
    number_output_button_caps: u16,
    number_output_value_caps: u16,
    number_output_data_indices: u16,
    number_feature_button_caps: u16,
    number_feature_value_caps: u16,
    number_feature_data_indices: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: *mut c_void,
}

type HidDGetHidGuidFn = unsafe extern "system" fn(*mut Guid);
type HidDGetAttributesFn = unsafe extern "system" fn(*mut c_void, *mut HiddAttributes) -> u8;
type HidDGetPreparsedDataFn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> u8;
type HidDFreePreparsedDataFn = unsafe extern "system" fn(*mut c_void) -> u8;
type HidPGetCapsFn = unsafe extern "system" fn(*mut c_void, *mut HidpCaps) -> i32;

type SetupDiGetClassDevsWFn =
    unsafe extern "system" fn(*const Guid, *const u16, *mut c_void, u32) -> *mut c_void;
type SetupDiEnumDeviceInterfacesFn =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *const Guid, u32, *mut SpDeviceInterfaceData) -> i32;
type SetupDiGetDeviceInterfaceDetailWFn = unsafe extern "system" fn(
    *mut c_void,
    *mut SpDeviceInterfaceData,
    *mut c_void,
    u32,
    *mut u32,
    *mut c_void,
) -> i32;
type SetupDiDestroyDeviceInfoListFn = unsafe extern "system" fn(*mut c_void) -> i32;

type CreateFileWFn = unsafe extern "system" fn(
    *const u16,
    u32,
    u32,
    *mut c_void,
    u32,
    u32,
    *mut c_void,
) -> *mut c_void;
type ReadFileFn =
    unsafe extern "system" fn(*mut c_void, *mut u8, u32, *mut u32, *mut Overlapped) -> i32;
type GetOverlappedResultFn =
    unsafe extern "system" fn(*mut c_void, *mut Overlapped, *mut u32, i32) -> i32;
type CancelIoExFn = unsafe extern "system" fn(*mut c_void, *mut Overlapped) -> i32;
type CreateEventWFn = unsafe extern "system" fn(*mut c_void, i32, i32, *const u16) -> *mut c_void;

struct HidApi {
    hidd_get_hid_guid: HidDGetHidGuidFn,
    hidd_get_attributes: HidDGetAttributesFn,
    hidd_get_preparsed_data: HidDGetPreparsedDataFn,
    hidd_free_preparsed_data: HidDFreePreparsedDataFn,
    hidp_get_caps: HidPGetCapsFn,
    setup_get_class_devs: SetupDiGetClassDevsWFn,
    setup_enum_interfaces: SetupDiEnumDeviceInterfacesFn,
    setup_get_detail: SetupDiGetDeviceInterfaceDetailWFn,
    setup_destroy_list: SetupDiDestroyDeviceInfoListFn,
    create_file_w: CreateFileWFn,
    read_file: ReadFileFn,
    get_overlapped_result: GetOverlappedResultFn,
    cancel_io_ex: CancelIoExFn,
    create_event_w: CreateEventWFn,
}

fn load_proc<T>(dll: &[u8], name: &[u8]) -> Option<T> {
    unsafe {
        let mut h = GetModuleHandleA(dll.as_ptr());
        if h.is_null() {
            h = LoadLibraryA(dll.as_ptr());
        }
        if h.is_null() {
            return None;
        }
        let p = GetProcAddress(h, name.as_ptr())?;
        Some(core::mem::transmute_copy(&p))
    }
}

fn hid_api() -> Option<&'static HidApi> {
    static API: OnceLock<Option<HidApi>> = OnceLock::new();
    API.get_or_init(|| {
        Some(HidApi {
            hidd_get_hid_guid: load_proc(b"hid.dll\0", b"HidD_GetHidGuid\0")?,
            hidd_get_attributes: load_proc(b"hid.dll\0", b"HidD_GetAttributes\0")?,
            hidd_get_preparsed_data: load_proc(b"hid.dll\0", b"HidD_GetPreparsedData\0")?,
            hidd_free_preparsed_data: load_proc(b"hid.dll\0", b"HidD_FreePreparsedData\0")?,
            hidp_get_caps: load_proc(b"hid.dll\0", b"HidP_GetCaps\0")?,
            setup_get_class_devs: load_proc(b"setupapi.dll\0", b"SetupDiGetClassDevsW\0")?,
            setup_enum_interfaces: load_proc(
                b"setupapi.dll\0",
                b"SetupDiEnumDeviceInterfaces\0",
            )?,
            setup_get_detail: load_proc(
                b"setupapi.dll\0",
                b"SetupDiGetDeviceInterfaceDetailW\0",
            )?,
            setup_destroy_list: load_proc(
                b"setupapi.dll\0",
                b"SetupDiDestroyDeviceInfoList\0",
            )?,
            create_file_w: load_proc(b"kernel32.dll\0", b"CreateFileW\0")?,
            read_file: load_proc(b"kernel32.dll\0", b"ReadFile\0")?,
            get_overlapped_result: load_proc(b"kernel32.dll\0", b"GetOverlappedResult\0")?,
            cancel_io_ex: load_proc(b"kernel32.dll\0", b"CancelIoEx\0")?,
            create_event_w: load_proc(b"kernel32.dll\0", b"CreateEventW\0")?,
        })
    })
    .as_ref()
}

struct OpenPsDevice {
    handle: *mut c_void,
    event: *mut c_void,
    kind: SonyPadKind,
    is_bt: bool,
    report_len: usize,
    buf: Box<[u8; 128]>,
    ov: Box<Overlapped>,
    read_pending: bool,
    last_buttons: u32,
}

impl OpenPsDevice {
    fn start_read(&mut self, api: &HidApi) -> bool {
        self.ov.internal = 0;
        self.ov.internal_high = 0;
        self.ov.offset = 0;
        self.ov.offset_high = 0;
        self.ov.h_event = self.event;
        let ok = unsafe {
            (api.read_file)(
                self.handle,
                self.buf.as_mut_ptr(),
                self.report_len as u32,
                core::ptr::null_mut(),
                self.ov.as_mut(),
            )
        };
        if ok != 0 {
            self.read_pending = true;
            return true;
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_IO_PENDING {
            self.read_pending = true;
            true
        } else {
            self.read_pending = false;
            false
        }
    }

    /// Drains any completed overlapped HID reports non-blockingly and returns `Ok(buttons)`
    /// or `Err(())` if the device disconnected / errored.
    fn poll(&mut self, api: &HidApi) -> Result<u32, ()> {
        // Bound drain iterations per poll tick so a bursty 1000 Hz USB pad never spins.
        for _ in 0..8 {
            if !self.read_pending && !self.start_read(api) {
                return Err(());
            }
            let mut transferred = 0u32;
            let ok = unsafe {
                (api.get_overlapped_result)(self.handle, self.ov.as_mut(), &mut transferred, 0)
            };
            if ok != 0 {
                self.read_pending = false;
                let n = (transferred as usize).min(self.report_len);
                if let Some(off) = ps_report_button_offset(self.kind, self.is_bt, &self.buf[..n]) {
                    self.last_buttons = decode_ps_buttons_to_larp(&self.buf[off..off + 3]);
                }
                // Immediately queue next read so we keep draining to the newest state.
                if !self.start_read(api) {
                    return Err(());
                }
                continue;
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_IO_INCOMPLETE || err == ERROR_IO_PENDING {
                break;
            }
            self.read_pending = false;
            return Err(());
        }
        Ok(self.last_buttons)
    }
}

impl Drop for OpenPsDevice {
    fn drop(&mut self) {
        if let Some(api) = hid_api()
            && !self.handle.is_null()
            && self.handle != INVALID_HANDLE_VALUE
        {
            if self.read_pending {
                unsafe {
                    let _ = (api.cancel_io_ex)(self.handle, self.ov.as_mut());
                    let mut transferred = 0u32;
                    let _ = (api.get_overlapped_result)(
                        self.handle,
                        self.ov.as_mut(),
                        &mut transferred,
                        1,
                    );
                }
                self.read_pending = false;
            }
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
        if !self.event.is_null() {
            unsafe {
                let _ = CloseHandle(self.event);
            }
        }
    }
}

fn wide_contains_ascii_ci(wide: &[u16], needle: &[u8]) -> bool {
    if needle.is_empty() || wide.len() < needle.len() {
        return false;
    }
    wide.windows(needle.len()).any(|w| {
        w.iter()
            .zip(needle.iter())
            .all(|(&c, &b)| c <= 0x7F && (c as u8).to_ascii_lowercase() == b.to_ascii_lowercase())
    })
}

fn open_first_sony_hid(api: &HidApi) -> Option<OpenPsDevice> {
    let mut hid_guid = Guid::default();
    unsafe { (api.hidd_get_hid_guid)(&mut hid_guid) };

    let dev_info = unsafe {
        (api.setup_get_class_devs)(
            &hid_guid,
            core::ptr::null(),
            core::ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if dev_info.is_null() || dev_info == INVALID_HANDLE_VALUE {
        return None;
    }

    let mut found: Option<OpenPsDevice> = None;
    let mut index = 0u32;
    let mut detail_buf = Vec::<u8>::new();

    loop {
        let mut iface = SpDeviceInterfaceData {
            cb_size: core::mem::size_of::<SpDeviceInterfaceData>() as u32,
            interface_class_guid: Guid::default(),
            flags: 0,
            reserved: 0,
        };
        let ok = unsafe {
            (api.setup_enum_interfaces)(
                dev_info,
                core::ptr::null_mut(),
                &hid_guid,
                index,
                &mut iface,
            )
        };
        if ok == 0 {
            break;
        }
        index = index.saturating_add(1);

        let mut required = 0u32;
        unsafe {
            let _ = (api.setup_get_detail)(
                dev_info,
                &mut iface,
                core::ptr::null_mut(),
                0,
                &mut required,
                core::ptr::null_mut(),
            );
        }
        if required < 8 || required > 4096 {
            continue;
        }
        detail_buf.resize(required as usize, 0);
        // On x64 Windows, `sizeof(SP_DEVICE_INTERFACE_DETAIL_DATA_W)` is 8 (`DWORD cbSize + WCHAR[1] + pad`).
        detail_buf[0..4].copy_from_slice(&8u32.to_le_bytes());

        let got_detail = unsafe {
            (api.setup_get_detail)(
                dev_info,
                &mut iface,
                detail_buf.as_mut_ptr().cast(),
                required,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )
        };
        if got_detail == 0 {
            continue;
        }

        // Device path UTF-16 starts at byte offset 4.
        let path_bytes = &detail_buf[4..];
        let mut path_w = Vec::with_capacity(path_bytes.len() / 2 + 1);
        for chunk in path_bytes.chunks_exact(2) {
            let cu = u16::from_le_bytes([chunk[0], chunk[1]]);
            path_w.push(cu);
            if cu == 0 {
                break;
            }
        }
        if !path_w.ends_with(&[0]) {
            path_w.push(0);
        }
        // Fast pre-filter before calling `CreateFileW`: Sony VID is `054c`.
        if !wide_contains_ascii_ci(&path_w, b"054c") {
            continue;
        }

        let handle = unsafe {
            (api.create_file_w)(
                path_w.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                core::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                core::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }

        let mut attrs = HiddAttributes {
            size: core::mem::size_of::<HiddAttributes>() as u32,
            ..Default::default()
        };
        let kind = if unsafe { (api.hidd_get_attributes)(handle, &mut attrs) } != 0 {
            classify_sony_pad(attrs.vendor_id, attrs.product_id)
        } else {
            None
        };
        let Some(kind) = kind else {
            unsafe {
                let _ = CloseHandle(handle);
            }
            continue;
        };

        let mut ppd: *mut c_void = core::ptr::null_mut();
        let mut caps = HidpCaps::default();
        let caps_ok = if unsafe { (api.hidd_get_preparsed_data)(handle, &mut ppd) } != 0
            && !ppd.is_null()
        {
            let st = unsafe { (api.hidp_get_caps)(ppd, &mut caps) };
            unsafe {
                let _ = (api.hidd_free_preparsed_data)(ppd);
            }
            st == HIDP_STATUS_SUCCESS
        } else {
            false
        };
        let report_len = caps.input_report_byte_length as usize;
        // Require Generic Desktop Gamepad/Joystick collection (`0x01 / 0x04..=0x05`) and valid report size.
        if !caps_ok
            || caps.usage_page != 0x01
            || !(caps.usage == 0x04 || caps.usage == 0x05)
            || !(10..=128).contains(&report_len)
        {
            unsafe {
                let _ = CloseHandle(handle);
            }
            continue;
        }

        let event = unsafe { (api.create_event_w)(core::ptr::null_mut(), 1, 0, core::ptr::null()) };
        if event.is_null() {
            unsafe {
                let _ = CloseHandle(handle);
            }
            continue;
        }

        let is_bt = report_len > 64 || wide_contains_ascii_ci(&path_w, b"{00001124-");
        let mut dev = OpenPsDevice {
            handle,
            event,
            kind,
            is_bt,
            report_len,
            buf: Box::new([0u8; 128]),
            ov: Box::new(Overlapped::default()),
            read_pending: false,
            last_buttons: 0,
        };
        let _ = dev.start_read(api);
        found = Some(dev);
        break;
    }

    unsafe {
        let _ = (api.setup_destroy_list)(dev_info);
    }
    found
}

/// Standalone read-only native HID fallback for PlayStation controllers.
pub struct DirectPsHidReader {
    device: Option<OpenPsDevice>,
    last_scan: Instant,
}

impl DirectPsHidReader {
    pub fn new() -> Self {
        Self {
            device: None,
            last_scan: Instant::now() - Duration::from_secs(3),
        }
    }

    /// Drops any open handle (e.g. when HookHub's zero-overhead host sniffer becomes active).
    pub fn close(&mut self) {
        self.device = None;
    }

    /// Returns a diagnostic label if a device is currently open.
    pub fn kind_label(&self) -> &'static str {
        match self.device.as_ref().map(|d| d.kind) {
            Some(SonyPadKind::DualSense) => "DualSense",
            Some(SonyPadKind::DualShock4) => "DualShock 4",
            None => "PlayStation HID",
        }
    }

    /// Polls the direct PlayStation HID device, scanning at most once every 2 seconds while
    /// disconnected. Returns `Some(larp_buttons)` while a pad is open.
    pub fn poll(&mut self) -> Option<u32> {
        let api = hid_api()?;
        if self.device.is_none() {
            let now = Instant::now();
            if now.duration_since(self.last_scan) < Duration::from_secs(2) {
                return None;
            }
            self.last_scan = now;
            self.device = open_first_sony_hid(api);
        }
        let dev = self.device.as_mut()?;
        match dev.poll(api) {
            Ok(btns) => Some(btns),
            Err(()) => {
                self.device = None;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structs_match_win64_abi() {
        assert_eq!(core::mem::size_of::<SpDeviceInterfaceData>(), 32);
        assert_eq!(core::mem::size_of::<HidpCaps>(), 64);
        assert_eq!(core::mem::size_of::<Overlapped>(), 32);
    }

    #[test]
    fn wide_substring_match_is_case_insensitive() {
        let path: Vec<u16> = r"\\?\hid#vid_054c&pid_0ce6#7&1234#{00001124-0000-1000}"
            .encode_utf16()
            .collect();
        assert!(wide_contains_ascii_ci(&path, b"054c"));
        assert!(wide_contains_ascii_ci(&path, b"054C"));
        assert!(wide_contains_ascii_ci(&path, b"{00001124-"));
        assert!(!wide_contains_ascii_ci(&path, b"045e"));
    }

    #[test]
    fn live_direct_ps_hid_scan_and_drop_are_safe() {
        let mut r = DirectPsHidReader::new();
        let _ = r.poll();
        r.close();
    }
}
