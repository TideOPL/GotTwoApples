// SPDX-License-Identifier: GPL-3.0-or-later
//! Path resolution for `GotTwoApplesMP.dll` and its `<dll dir>\GotTwoApplesMP\` data folder.

use std::path::{Path, PathBuf};

use gottwoapples_game::rva::detect_larp_root;

/// Resolved filesystem layout for GotTwoApples MP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MpPaths {
    /// Full path to `GotTwoApplesMP.dll`.
    pub dll_path: PathBuf,
    /// Directory containing `GotTwoApplesMP.dll` (typically `<LarpRoot>\mods`).
    pub dll_dir: PathBuf,
    /// Data directory: `<dll dir>\GotTwoApplesMP`.
    pub data_dir: PathBuf,
    /// Configuration file: `<data_dir>\mp.ini`.
    pub ini_path: PathBuf,
    /// Main log file: `<data_dir>\GotTwoApplesMP.log`.
    pub log_path: PathBuf,
    /// Profiler log file: `<data_dir>\profile.log`.
    pub profile_path: PathBuf,
    /// Reload leftover copy ledger: `<data_dir>\released.txt`.
    pub released_path: PathBuf,
    /// Detected `<LarpRoot>` directory, if running inside a LarpCity layout.
    pub larp_root: Option<PathBuf>,
}

impl MpPaths {
    /// Builds all MP paths from the DLL's full path and automatic `<LarpRoot>` detection.
    pub fn from_dll_path(dll_path: PathBuf) -> Self {
        let dll_dir = dll_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let larp_root = detect_larp_root(Some(&dll_dir));
        Self::from_dll_path_with_larp_root(dll_path, larp_root)
    }

    /// Pure deterministic constructor with an explicit `larp_root` (ideal for unit tests).
    pub fn from_dll_path_with_larp_root(dll_path: PathBuf, larp_root: Option<PathBuf>) -> Self {
        let dll_dir = dll_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let data_dir = dll_dir.join("GotTwoApplesMP");
        let ini_path = data_dir.join("mp.ini");
        let log_path = data_dir.join("GotTwoApplesMP.log");
        let profile_path = data_dir.join("profile.log");
        let released_path = data_dir.join("released.txt");
        Self {
            dll_path,
            dll_dir,
            data_dir,
            ini_path,
            log_path,
            profile_path,
            released_path,
            larp_root,
        }
    }

    /// Resolves paths from a Windows `HMODULE` using `GetModuleFileNameW`.
    ///
    /// If `hmodule` is `0`, resolves the module containing this function via
    /// `GetModuleHandleExW(FROM_ADDRESS | UNCHANGED_REFCOUNT)`.
    pub fn resolve_from_hmodule(hmodule: usize) -> Option<Self> {
        let dll_path = module_path_from_hmodule(hmodule)?;
        Some(Self::from_dll_path(dll_path))
    }

    /// Ensures `<dll dir>\GotTwoApplesMP\` exists on disk.
    pub fn ensure_data_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)
    }

    /// Human-readable DLL load path string for the About page and logs.
    pub fn display_load_path(&self) -> String {
        self.dll_path.to_string_lossy().into_owned()
    }
}

/// Queries the full UTF-16 module path via `GetModuleFileNameW`.
#[cfg(windows)]
pub fn module_path_from_hmodule(hmodule: usize) -> Option<PathBuf> {
    use core::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };

    let mut module = hmodule as *mut c_void;
    if module.is_null() {
        let here = module_path_from_hmodule as fn(usize) -> Option<PathBuf> as *const u16;
        // SAFETY: `FROM_ADDRESS` resolves the module containing this function;
        // `UNCHANGED_REFCOUNT` does not bump the DLL refcount.
        let ok = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                here,
                &mut module,
            )
        };
        if ok == 0 || module.is_null() {
            return None;
        }
    }

    let mut cap = 512usize;
    loop {
        let mut buf = vec![0u16; cap];
        // SAFETY: `buf` is writable for `buf.len()` UTF-16 code units.
        let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            return Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
        if cap >= 32_768 {
            return None;
        }
        cap *= 2;
    }
}

#[cfg(not(windows))]
pub fn module_path_from_hmodule(_hmodule: usize) -> Option<PathBuf> {
    std::env::current_exe().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_data_dir_and_files_beside_dll() {
        let dll = PathBuf::from(r"G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP.dll");
        let root = PathBuf::from(r"G:\GTA 6 Xbox\LarpCity");
        let p = MpPaths::from_dll_path_with_larp_root(dll.clone(), Some(root.clone()));

        assert_eq!(p.dll_path, dll);
        assert_eq!(p.dll_dir, PathBuf::from(r"G:\GTA 6 Xbox\LarpCity\mods"));
        assert_eq!(
            p.data_dir,
            PathBuf::from(r"G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP")
        );
        assert_eq!(
            p.ini_path,
            PathBuf::from(r"G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP\mp.ini")
        );
        assert_eq!(
            p.log_path,
            PathBuf::from(r"G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP\GotTwoApplesMP.log")
        );
        assert_eq!(
            p.profile_path,
            PathBuf::from(r"G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP\profile.log")
        );
        assert_eq!(
            p.released_path,
            PathBuf::from(r"G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP\released.txt")
        );
        assert_eq!(p.larp_root, Some(root));
    }

    #[test]
    fn hmodule_resolution_returns_current_test_binary_path() {
        let resolved = MpPaths::resolve_from_hmodule(0).expect("resolve current module");
        assert!(resolved.dll_path.is_file());
        assert_eq!(resolved.data_dir, resolved.dll_dir.join("GotTwoApplesMP"));
        assert_eq!(resolved.ini_path, resolved.data_dir.join("mp.ini"));
    }
}
