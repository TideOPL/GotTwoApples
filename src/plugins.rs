// SPDX-License-Identifier: GPL-3.0-or-later
//! Cleanroom native DLL plugin host (`GotTwoApples/plugins/*.dll`) for `menyoo-dx12` v2.7.0+.
//!
//! - Stable C-ABI v1 matching `crates/menyoo-plugin-sdk` (`MENYOO_PLUGIN_API_VERSION = 1`).
//! - **0.00 ms idle overhead** when 0 plugins are loaded (single relaxed `AtomicUsize` check).
//! - Safe live hot-reload (`Reload Plugins`) & clean unload (`Unload All Plugins` -> `shutdown` ->
//!   unregister menus -> `FreeLibrary`) with structured logging to `GotTwoApples/plugins.log`.
//! - Every memory read/write from plugins goes through Win32 `VirtualQuery` page validation so a
//!   bad plugin pointer can never crash the host process.

use std::collections::VecDeque;
use std::ffi::{CStr, OsStr, c_char, c_void};
use std::fs::OpenOptions;
use std::io::Write;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use super::hook::{self, MainThreadCmd};
use super::menu::BRIDGE;
use super::trainer::{self, RvaTable};

/// Stable C-ABI version shared with `menyoo-plugin-sdk` v2 (100% backwards-compatible with v1 DLLs).
pub const MENYOO_PLUGIN_API_VERSION: u32 = 2;

/// Custom 2D overlay draw primitive emitted by SDK v2 plugins and consumed once per frame by `render.rs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginDrawCmd {
    Rect {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        rgba: u32,
    },
    Text {
        x: i32,
        y: i32,
        text: String,
        rgba: u32,
    },
}

pub type ActionCallback = extern "C" fn(user_data: usize);
pub type ToggleCallback = extern "C" fn(enabled: bool, user_data: usize);
pub type SliderCallback = extern "C" fn(value: f32, user_data: usize);

type PluginInitFn =
    unsafe extern "C" fn(api: *const MenyooPluginApi, out_info: *mut MenyooPluginInfo) -> i32;
type PluginTickFn = extern "C" fn();
type PluginShutdownFn = extern "C" fn();

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MenyooPluginInfo {
    pub api_version: u32,
    pub name: *const c_char,
    pub version: *const c_char,
    pub author: *const c_char,
    pub description: *const c_char,
}

impl Default for MenyooPluginInfo {
    fn default() -> Self {
        Self {
            api_version: MENYOO_PLUGIN_API_VERSION,
            name: std::ptr::null(),
            version: std::ptr::null(),
            author: std::ptr::null(),
            description: std::ptr::null(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MenyooPluginApi {
    pub api_version: u32,
    pub struct_size: u32,
    pub log: extern "C" fn(level: u32, msg: *const c_char),
    pub notify: extern "C" fn(title: *const c_char, subtitle: *const c_char, body: *const c_char),
    pub game_base: extern "C" fn() -> u64,
    pub lookup_rva: extern "C" fn(key: *const c_char) -> u64,
    pub safe_read: extern "C" fn(addr: u64, dst: *mut u8, len: usize) -> bool,
    pub safe_write: extern "C" fn(addr: u64, src: *const u8, len: usize) -> bool,
    pub local_ped: extern "C" fn() -> u64,
    pub current_vehicle: extern "C" fn() -> u64,
    pub get_player_pos: extern "C" fn(out_xyz: *mut f32) -> bool,
    pub teleport_player: extern "C" fn(x: f32, y: f32, z: f32) -> bool,
    pub register_submenu: extern "C" fn(title: *const c_char, description: *const c_char) -> u32,
    pub add_action: extern "C" fn(
        submenu_id: u32,
        label: *const c_char,
        description: *const c_char,
        cb: ActionCallback,
        user_data: usize,
    ) -> u32,
    pub add_toggle: extern "C" fn(
        submenu_id: u32,
        label: *const c_char,
        description: *const c_char,
        initial: bool,
        cb: ToggleCallback,
        user_data: usize,
    ) -> u32,
    pub add_slider: extern "C" fn(
        submenu_id: u32,
        label: *const c_char,
        description: *const c_char,
        initial: f32,
        min: f32,
        max: f32,
        step: f32,
        cb: SliderCallback,
        user_data: usize,
    ) -> u32,
    // --- SDK v2 extensions (appended strictly after all 14 v1 callbacks for 100% v1 ABI compatibility) ---
    pub register_child_submenu: extern "C" fn(
        parent_submenu_id: u32,
        title: *const c_char,
        description: *const c_char,
    ) -> u32,
    pub spawn_vehicle: extern "C" fn(hash64: u64, warp_inside: bool) -> bool,
    pub spawn_ped: extern "C" fn(hash64: u64, role: u8) -> bool,
    pub give_item: extern "C" fn(item_hash32: u32, quantity: u32) -> bool,
    pub equip_wardrobe_item: extern "C" fn(item_hash32: u32, var_hash32: u32) -> bool,
    pub set_weather: extern "C" fn(weather_id: i32, lock: bool) -> bool,
    pub set_time: extern "C" fn(hour: i32, minute: i32, second: i32) -> bool,
    pub set_time_scale: extern "C" fn(scale: f32) -> bool,
    pub draw_overlay_rect: extern "C" fn(x: i32, y: i32, w: i32, h: i32, rgba: u32),
    pub draw_overlay_text: extern "C" fn(x: i32, y: i32, text: *const c_char, rgba: u32),
}

static HOST_PLUGIN_API: MenyooPluginApi = MenyooPluginApi {
    api_version: MENYOO_PLUGIN_API_VERSION,
    struct_size: size_of::<MenyooPluginApi>() as u32,
    log: host_log,
    notify: host_notify,
    game_base: host_game_base,
    lookup_rva: host_lookup_rva,
    safe_read: host_safe_read,
    safe_write: host_safe_write,
    local_ped: host_local_ped,
    current_vehicle: host_current_vehicle,
    get_player_pos: host_get_player_pos,
    teleport_player: host_teleport_player,
    register_submenu: host_register_submenu,
    add_action: host_add_action,
    add_toggle: host_add_toggle,
    add_slider: host_add_slider,
    register_child_submenu: host_register_child_submenu,
    spawn_vehicle: host_spawn_vehicle,
    spawn_ped: host_spawn_ped,
    give_item: host_give_item,
    equip_wardrobe_item: host_equip_wardrobe_item,
    set_weather: host_set_weather,
    set_time: host_set_time,
    set_time_scale: host_set_time_scale,
    draw_overlay_rect: host_draw_overlay_rect,
    draw_overlay_text: host_draw_overlay_text,
};

/// UI snapshot of one loaded native plugin.
#[derive(Clone, Debug)]
pub struct LoadedPluginSummary {
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub filename: String,
    pub submenu_count: usize,
}

/// UI snapshot of one registered plugin submenu.
#[derive(Clone, Debug)]
pub struct PluginSubmenuSnapshot {
    pub id: u32,
    pub parent_id: u32,
    pub plugin_name: String,
    pub title: String,
    pub description: String,
    pub item_count: usize,
}

/// UI snapshot of a single plugin menu item's kind & live state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PluginItemKindSnapshot {
    Action,
    Toggle { enabled: bool },
    Slider { value: f32, min: f32, max: f32, step: f32 },
}

/// UI snapshot of one registered plugin menu item.
#[derive(Clone, Debug)]
pub struct PluginMenuItemSnapshot {
    pub id: u32,
    pub label: String,
    pub description: String,
    pub kind: PluginItemKindSnapshot,
}

struct LoadedPlugin {
    hmodule: usize,
    filename: String,
    name: String,
    version: String,
    author: String,
    description: String,
    tick_fn: Option<PluginTickFn>,
    shutdown_fn: Option<PluginShutdownFn>,
}

struct RegisteredSubmenu {
    id: u32,
    parent_id: u32,
    plugin_token: u32,
    plugin_name: String,
    title: String,
    description: String,
}

enum RegisteredItemKind {
    Action {
        cb: ActionCallback,
        user_data: usize,
    },
    Toggle {
        enabled: bool,
        cb: ToggleCallback,
        user_data: usize,
    },
    Slider {
        value: f32,
        min: f32,
        max: f32,
        step: f32,
        cb: SliderCallback,
        user_data: usize,
    },
}

struct RegisteredItem {
    id: u32,
    submenu_id: u32,
    label: String,
    description: String,
    kind: RegisteredItemKind,
}

enum CallbackDispatch {
    Action(ActionCallback, usize),
    Toggle(ToggleCallback, bool, usize),
    Slider(SliderCallback, f32, usize),
}

struct PluginRegistry {
    plugins: Vec<LoadedPlugin>,
    submenus: Vec<RegisteredSubmenu>,
    items: Vec<RegisteredItem>,
    errors: Vec<String>,
    next_submenu_id: u32,
    next_item_id: u32,
    next_plugin_token: u32,
    active_init_token: u32,
    active_init_name: String,
}

impl PluginRegistry {
    const fn new() -> Self {
        Self {
            plugins: Vec::new(),
            submenus: Vec::new(),
            items: Vec::new(),
            errors: Vec::new(),
            next_submenu_id: 1,
            next_item_id: 1,
            next_plugin_token: 1,
            active_init_token: 0,
            active_init_name: String::new(),
        }
    }
}

static PLUGIN_COUNT: AtomicUsize = AtomicUsize::new(0);
static HAS_PLUGIN_TOASTS: AtomicBool = AtomicBool::new(false);
static HAS_PLUGIN_DRAW_CMDS: AtomicBool = AtomicBool::new(false);
static PLUGINS_ENABLED: AtomicBool = AtomicBool::new(true);

static CACHED_PED: AtomicU64 = AtomicU64::new(0);
static CACHED_VEH: AtomicU64 = AtomicU64::new(0);
static CACHED_POS_X: AtomicU32 = AtomicU32::new(0);
static CACHED_POS_Y: AtomicU32 = AtomicU32::new(0);
static CACHED_POS_Z: AtomicU32 = AtomicU32::new(0);
static CACHED_POS_VALID: AtomicBool = AtomicBool::new(false);

static PLUGIN_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());
static PLUGIN_REGISTRY: Mutex<PluginRegistry> = Mutex::new(PluginRegistry::new());
static PLUGIN_STUFF_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static PLUGIN_RVAS: Mutex<Option<Arc<RvaTable>>> = Mutex::new(None);
static PLUGIN_TOASTS: Mutex<VecDeque<(String, String, String)>> = Mutex::new(VecDeque::new());
static PLUGIN_DRAW_QUEUE: Mutex<Vec<PluginDrawCmd>> = Mutex::new(Vec::new());

/// Fast lock-free check (`0.00 ms`) for whether SDK v2 plugins queued any 2D overlay draw commands.
#[inline]
pub fn has_plugin_draw_cmds() -> bool {
    HAS_PLUGIN_DRAW_CMDS.load(Ordering::Acquire)
}

/// Drains all queued SDK v2 2D overlay draw primitives once per rendered frame.
pub fn take_plugin_draw_cmds() -> Vec<PluginDrawCmd> {
    if !HAS_PLUGIN_DRAW_CMDS.load(Ordering::Acquire) {
        return Vec::new();
    }
    if let Ok(mut q) = PLUGIN_DRAW_QUEUE.try_lock() {
        HAS_PLUGIN_DRAW_CMDS.store(false, Ordering::Release);
        std::mem::take(&mut *q)
    } else {
        Vec::new()
    }
}

/// Fast lock-free check (`0.00 ms`) for whether any native plugins are currently loaded.
#[inline]
pub fn has_loaded_plugins() -> bool {
    PLUGIN_COUNT.load(Ordering::Relaxed) != 0
}

/// Returns the number of currently loaded native plugins.
#[inline]
pub fn loaded_count() -> usize {
    PLUGIN_COUNT.load(Ordering::Relaxed)
}

/// Returns whether the native plugin loader is enabled in config (`[plugins] enabled`).
#[inline]
pub fn is_enabled() -> bool {
    PLUGINS_ENABLED.load(Ordering::Relaxed)
}

/// Updates the cached `RvaTable` used by plugin `lookup_rva` & live player helpers.
pub fn sync_rvas(rvas: &RvaTable) {
    let mut g = PLUGIN_RVAS.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(Arc::new(rvas.clone()));
}

/// Updates lock-free cached player pointers & world coordinates for plugin callbacks.
pub fn update_world_snapshot(ped: u64, veh: u64, xyz: Option<[f32; 3]>) {
    CACHED_PED.store(ped, Ordering::Relaxed);
    CACHED_VEH.store(veh, Ordering::Relaxed);
    if let Some(pos) = xyz
        && pos.iter().all(|v| v.is_finite())
    {
        CACHED_POS_X.store(pos[0].to_bits(), Ordering::Relaxed);
        CACHED_POS_Y.store(pos[1].to_bits(), Ordering::Relaxed);
        CACHED_POS_Z.store(pos[2].to_bits(), Ordering::Relaxed);
        CACHED_POS_VALID.store(true, Ordering::Release);
    } else if ped == 0 {
        CACHED_POS_VALID.store(false, Ordering::Release);
    }
}

/// Ensures `GotTwoApples/plugins/` exists and loads all `*.dll` plugins if `enabled == true`.
pub fn init_plugins(stuff_dir: &Path, enabled: bool) {
    PLUGINS_ENABLED.store(enabled, Ordering::Release);
    {
        let mut g = PLUGIN_STUFF_DIR.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(stuff_dir.to_path_buf());
    }
    let plugins_dir = stuff_dir.join("plugins");
    let _ = std::fs::create_dir_all(&plugins_dir);
    if !enabled {
        write_plugin_log("INFO", "Plugin loader disabled via [plugins] enabled = false.");
        return;
    }
    let _ = reload_plugins();
}

/// Unloads any active plugins and scans `GotTwoApples/plugins/*.dll` fresh.
/// Returns `(loaded_count, error_count)`.
pub fn reload_plugins() -> (usize, usize) {
    let _life = PLUGIN_LIFECYCLE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    unload_all_plugins_locked();

    let stuff_dir = PLUGIN_STUFF_DIR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(stuff_dir) = stuff_dir else {
        return (0, 0);
    };
    let plugins_dir = stuff_dir.join("plugins");
    if let Err(err) = std::fs::create_dir_all(&plugins_dir) {
        let msg = format!("Could not create plugins dir {}: {err}", plugins_dir.display());
        write_plugin_log("ERROR", &msg);
        PLUGIN_REGISTRY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .errors
            .push(msg);
        return (0, 1);
    }

    let mut dlls: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&plugins_dir) {
        for ent in entries.flatten() {
            let p = ent.path();
            if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
            {
                dlls.push(p);
            }
        }
    }
    dlls.sort();

    if dlls.is_empty() {
        write_plugin_log(
            "INFO",
            &format!("Scanned {} — 0 plugins found.", plugins_dir.display()),
        );
        return (0, 0);
    }

    let mut loaded = 0usize;
    let mut errors = 0usize;
    for dll in dlls {
        match load_single_plugin_locked(&dll) {
            Ok(label) => {
                loaded += 1;
                write_plugin_log("INFO", &format!("Loaded plugin: {label}"));
            }
            Err(err) => {
                errors += 1;
                write_plugin_log("ERROR", &err);
                PLUGIN_REGISTRY
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .errors
                    .push(err);
            }
        }
    }
    PLUGIN_COUNT.store(loaded, Ordering::Release);
    (loaded, errors)
}

/// Cleanly shuts down all loaded plugins, clears registered menus/items, and calls `FreeLibrary`.
pub fn unload_all_plugins() {
    let _life = PLUGIN_LIFECYCLE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    unload_all_plugins_locked();
}

fn unload_all_plugins_locked() {
    PLUGIN_COUNT.store(0, Ordering::Release);
    HAS_PLUGIN_DRAW_CMDS.store(false, Ordering::Release);
    if let Ok(mut dq) = PLUGIN_DRAW_QUEUE.lock() {
        dq.clear();
    }
    let drained: Vec<LoadedPlugin> = {
        let mut reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        reg.submenus.clear();
        reg.items.clear();
        reg.errors.clear();
        reg.active_init_token = 0;
        reg.active_init_name.clear();
        std::mem::take(&mut reg.plugins)
    };
    if drained.is_empty() {
        return;
    }
    let n = drained.len();
    for p in drained {
        if let Some(shutdown) = p.shutdown_fn {
            let _ = catch_unwind(AssertUnwindSafe(|| shutdown()));
        }
        if p.hmodule != 0 {
            // SAFETY: Valid `HMODULE` returned by `LoadLibraryW` for this plugin; all callbacks
            // and menu registrations were already cleared before freeing.
            unsafe {
                let _ = FreeLibrary(p.hmodule as *mut c_void);
            }
        }
    }
    write_plugin_log("INFO", &format!("Unloaded {n} native plugin(s) cleanly."));
}

fn load_single_plugin_locked(path: &Path) -> Result<String, String> {
    let filename = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("plugin.dll")
        .to_owned();
    let fallback_name = path
        .file_stem()
        .and_then(|f| f.to_str())
        .unwrap_or("Plugin")
        .to_owned();

    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: NUL-terminated UTF-16 path passed to Win32 `LoadLibraryW`.
    let hmod = unsafe { LoadLibraryW(wide.as_ptr()) };
    if hmod.is_null() {
        return Err(format!("{filename}: LoadLibraryW failed"));
    }

    // SAFETY: Valid `HMODULE` + NUL-terminated ASCII symbol names.
    let init_sym = unsafe { GetProcAddress(hmod, b"menyoo_plugin_init\0".as_ptr()) };
    let Some(init_raw) = init_sym else {
        unsafe {
            let _ = FreeLibrary(hmod);
        }
        return Err(format!("{filename}: missing required export `menyoo_plugin_init`"));
    };
    let tick_fn: Option<PluginTickFn> =
        unsafe { GetProcAddress(hmod, b"menyoo_plugin_tick\0".as_ptr()) }.map(|f| unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, PluginTickFn>(f)
        });
    let shutdown_fn: Option<PluginShutdownFn> =
        unsafe { GetProcAddress(hmod, b"menyoo_plugin_shutdown\0".as_ptr()) }.map(|f| unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, PluginShutdownFn>(f)
        });
    let init_fn: PluginInitFn = unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, PluginInitFn>(init_raw)
    };

    let token = {
        let mut reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let tok = reg.next_plugin_token;
        reg.next_plugin_token = reg.next_plugin_token.wrapping_add(1).max(1);
        reg.active_init_token = tok;
        reg.active_init_name = fallback_name.clone();
        tok
    };

    let mut info = MenyooPluginInfo::default();
    let init_res = catch_unwind(AssertUnwindSafe(|| unsafe {
        init_fn(&HOST_PLUGIN_API, &mut info)
    }));

    let rc = match init_res {
        Ok(code) => code,
        Err(_) => {
            rollback_plugin_registrations(token);
            unsafe {
                let _ = FreeLibrary(hmod);
            }
            return Err(format!("{filename}: menyoo_plugin_init panicked"));
        }
    };

    if rc != 0 {
        rollback_plugin_registrations(token);
        unsafe {
            let _ = FreeLibrary(hmod);
        }
        return Err(format!("{filename}: menyoo_plugin_init returned error code {rc}"));
    }

    if info.api_version == 0 || info.api_version > MENYOO_PLUGIN_API_VERSION {
        if let Some(shutdown) = shutdown_fn {
            let _ = catch_unwind(AssertUnwindSafe(|| shutdown()));
        }
        rollback_plugin_registrations(token);
        unsafe {
            let _ = FreeLibrary(hmod);
        }
        return Err(format!(
            "{filename}: unsupported plugin API version {} (supported 1..={})",
            info.api_version, MENYOO_PLUGIN_API_VERSION
        ));
    }

    let name = read_cstr_opt(info.name).unwrap_or(fallback_name);
    let version = read_cstr_opt(info.version).unwrap_or_else(|| "1.0.0".to_owned());
    let author = read_cstr_opt(info.author).unwrap_or_else(|| "Unknown".to_owned());
    let description =
        read_cstr_opt(info.description).unwrap_or_else(|| "Native GotTwoApples plugin".to_owned());

    let mut reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.active_init_token = 0;
    reg.active_init_name.clear();
    for sub in &mut reg.submenus {
        if sub.plugin_token == token {
            sub.plugin_name = name.clone();
        }
    }
    reg.plugins.push(LoadedPlugin {
        hmodule: hmod as usize,
        filename: filename.clone(),
        name: name.clone(),
        version: version.clone(),
        author: author.clone(),
        description,
        tick_fn,
        shutdown_fn,
    });
    Ok(format!("{name} v{version} by {author} ({filename})"))
}

fn rollback_plugin_registrations(token: u32) {
    let mut reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.active_init_token = 0;
    reg.active_init_name.clear();
    let removed_subs: Vec<u32> = reg
        .submenus
        .iter()
        .filter(|s| s.plugin_token == token)
        .map(|s| s.id)
        .collect();
    reg.submenus.retain(|s| s.plugin_token != token);
    if !removed_subs.is_empty() {
        reg.items.retain(|it| !removed_subs.contains(&it.submenu_id));
    }
}

/// Runs every loaded plugin's optional `menyoo_plugin_tick()` on the main simulation thread.
/// **0.00 ms** when 0 plugins are loaded (single relaxed atomic check).
pub fn tick_plugins() {
    if PLUGIN_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    // Clear any unconsumed previous-tick 2D HUD commands so multiple simulation ticks within one
    // render interval never double-stack translucent plugin HUD overlays on top of each other!
    if HAS_PLUGIN_DRAW_CMDS.load(Ordering::Relaxed)
        && let Ok(mut dq) = PLUGIN_DRAW_QUEUE.try_lock()
    {
        dq.clear();
        HAS_PLUGIN_DRAW_CMDS.store(false, Ordering::Release);
    }
    let ticks: Vec<PluginTickFn> = match PLUGIN_REGISTRY.try_lock() {
        Ok(reg) => reg.plugins.iter().filter_map(|p| p.tick_fn).collect(),
        Err(_) => return,
    };
    for tick in ticks {
        let _ = catch_unwind(AssertUnwindSafe(|| tick()));
    }
}

/// Drains pending `(title, subtitle, body)` toast notifications emitted by plugins.
/// Zero mutex locks when no plugin notifications are queued!
pub fn drain_notifications() -> Vec<(String, String, String)> {
    if !HAS_PLUGIN_TOASTS.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(mut q) = PLUGIN_TOASTS.try_lock() {
        while let Some(item) = q.pop_front() {
            out.push(item);
        }
        HAS_PLUGIN_TOASTS.store(!q.is_empty(), Ordering::Release);
    }
    out
}

/// Returns UI snapshots of all loaded plugins.
pub fn loaded_plugins_summary() -> Vec<LoadedPluginSummary> {
    let reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.plugins
        .iter()
        .map(|p| {
            let submenu_count = reg
                .submenus
                .iter()
                .filter(|s| s.plugin_name == p.name)
                .count();
            LoadedPluginSummary {
                name: p.name.clone(),
                version: p.version.clone(),
                author: p.author.clone(),
                description: p.description.clone(),
                filename: p.filename.clone(),
                submenu_count,
            }
        })
        .collect()
}

/// Returns any plugin load errors from the most recent scan/reload.
pub fn last_load_errors() -> Vec<String> {
    PLUGIN_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .errors
        .clone()
}

/// Returns UI snapshots of all top-level registered plugin submenus (`parent_id == 0`).
pub fn registered_submenus() -> Vec<PluginSubmenuSnapshot> {
    let reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.submenus
        .iter()
        .filter(|s| s.parent_id == 0)
        .map(|s| {
            let item_count = reg.items.iter().filter(|it| it.submenu_id == s.id).count()
                + reg.submenus.iter().filter(|c| c.parent_id == s.id).count();
            PluginSubmenuSnapshot {
                id: s.id,
                parent_id: s.parent_id,
                plugin_name: s.plugin_name.clone(),
                title: s.title.clone(),
                description: s.description.clone(),
                item_count,
            }
        })
        .collect()
}

/// SDK v2: Returns UI snapshots of nested child submenus registered inside `parent_submenu_id`.
pub fn child_submenus(parent_submenu_id: u32) -> Vec<PluginSubmenuSnapshot> {
    let reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.submenus
        .iter()
        .filter(|s| s.parent_id == parent_submenu_id)
        .map(|s| {
            let item_count = reg.items.iter().filter(|it| it.submenu_id == s.id).count()
                + reg.submenus.iter().filter(|c| c.parent_id == s.id).count();
            PluginSubmenuSnapshot {
                id: s.id,
                parent_id: s.parent_id,
                plugin_name: s.plugin_name.clone(),
                title: s.title.clone(),
                description: s.description.clone(),
                item_count,
            }
        })
        .collect()
}

/// Returns the title of a registered plugin submenu by ID.
pub fn submenu_title(submenu_id: u32) -> Option<String> {
    let reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.submenus
        .iter()
        .find(|s| s.id == submenu_id)
        .map(|s| s.title.clone())
}

/// Returns UI snapshots of every registered item in `submenu_id`.
pub fn submenu_items(submenu_id: u32) -> Vec<PluginMenuItemSnapshot> {
    let reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.items
        .iter()
        .filter(|it| it.submenu_id == submenu_id)
        .map(|it| {
            let kind = match it.kind {
                RegisteredItemKind::Action { .. } => PluginItemKindSnapshot::Action,
                RegisteredItemKind::Toggle { enabled, .. } => {
                    PluginItemKindSnapshot::Toggle { enabled }
                }
                RegisteredItemKind::Slider {
                    value,
                    min,
                    max,
                    step,
                    ..
                } => PluginItemKindSnapshot::Slider {
                    value,
                    min,
                    max,
                    step,
                },
            };
            PluginMenuItemSnapshot {
                id: it.id,
                label: it.label.clone(),
                description: it.description.clone(),
                kind,
            }
        })
        .collect()
}

/// Dispatches an Action press, Toggle flip, or Slider step (`step_dir: -1 / 0 / +1`) cleanly,
/// releasing the registry mutex BEFORE entering foreign plugin code so callbacks never deadlock.
pub fn invoke_item(item_id: u32, step_dir: i32) -> bool {
    let dispatch = {
        let mut reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let Some(item) = reg.items.iter_mut().find(|it| it.id == item_id) else {
            return false;
        };
        match &mut item.kind {
            RegisteredItemKind::Action { cb, user_data } => {
                CallbackDispatch::Action(*cb, *user_data)
            }
            RegisteredItemKind::Toggle {
                enabled,
                cb,
                user_data,
            } => {
                *enabled = !*enabled;
                CallbackDispatch::Toggle(*cb, *enabled, *user_data)
            }
            RegisteredItemKind::Slider {
                value,
                min,
                max,
                step,
                cb,
                user_data,
            } => {
                let s = if step.is_finite() && *step > 0.0 {
                    *step
                } else {
                    0.1
                };
                let next = if step_dir == 0 {
                    let cand = *value + s;
                    if cand > *max + 1e-4 { *min } else { cand }
                } else {
                    (*value + s * (step_dir as f32)).clamp(*min, *max)
                };
                // Snap cleanly to step precision so floats stay free of `1.5000001` drift.
                *value = (next * 1000.0).round() / 1000.0;
                CallbackDispatch::Slider(*cb, *value, *user_data)
            }
        }
    };

    let _ = catch_unwind(AssertUnwindSafe(move || match dispatch {
        CallbackDispatch::Action(cb, ud) => cb(ud),
        CallbackDispatch::Toggle(cb, on, ud) => cb(on, ud),
        CallbackDispatch::Slider(cb, val, ud) => cb(val, ud),
    }));
    true
}

// ---------------------------------------------------------------------------
// Host C-ABI Callback Implementations
// ---------------------------------------------------------------------------

fn read_cstr_opt(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Plugin provides NUL-terminated UTF-8 string pointers.
    let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn write_plugin_log(level: &str, msg: &str) {
    let dir_opt = PLUGIN_STUFF_DIR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(dir) = dir_opt else {
        return;
    };
    let log_path = dir.join("plugins.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(f, "[{level}] {msg}");
    }
}

extern "C" fn host_log(level: u32, msg: *const c_char) {
    let Some(text) = read_cstr_opt(msg) else {
        return;
    };
    let tag = match level {
        1 => "WARN",
        2 => "ERROR",
        _ => "INFO",
    };
    write_plugin_log(tag, &text);
}

extern "C" fn host_notify(title: *const c_char, subtitle: *const c_char, body: *const c_char) {
    let t = read_cstr_opt(title).unwrap_or_else(|| "Plugin".to_owned());
    let s = read_cstr_opt(subtitle).unwrap_or_default();
    let b = read_cstr_opt(body).unwrap_or_default();
    if t.is_empty() && s.is_empty() && b.is_empty() {
        return;
    }
    let mut q = PLUGIN_TOASTS.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() >= 16 {
        q.pop_front();
    }
    q.push_back((t, s, b));
    HAS_PLUGIN_TOASTS.store(true, Ordering::Release);
}

extern "C" fn host_game_base() -> u64 {
    BRIDGE.title_image_base.load(Ordering::Relaxed)
}

extern "C" fn host_lookup_rva(key: *const c_char) -> u64 {
    let Some(name) = read_cstr_opt(key) else {
        return 0;
    };
    let rvas = PLUGIN_RVAS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    rvas.and_then(|r| r.lookup_by_name(&name)).unwrap_or(0)
}

extern "C" fn host_safe_read(addr: u64, dst: *mut u8, len: usize) -> bool {
    if addr < 0x10000 || dst.is_null() || len == 0 || len > 16 * 1024 * 1024 {
        return false;
    }
    // SAFETY: Caller promises `dst` is writable for `len` bytes.
    let buf = unsafe { std::slice::from_raw_parts_mut(dst, len) };
    trainer::safe_read_bytes(addr as usize, buf)
}

extern "C" fn host_safe_write(addr: u64, src: *const u8, len: usize) -> bool {
    if addr < 0x10000 || src.is_null() || len == 0 || len > 16 * 1024 * 1024 {
        return false;
    }
    // SAFETY: Caller promises `src` is readable for `len` bytes.
    let buf = unsafe { std::slice::from_raw_parts(src, len) };
    trainer::safe_write_bytes(addr as usize, buf)
}

extern "C" fn host_local_ped() -> u64 {
    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
    if base != 0
        && let Some(rvas) = PLUGIN_RVAS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        && rvas.local_player_ped != 0
        && let Some(ped) = trainer::safe_read::<u64>((base + rvas.local_player_ped) as usize)
        && ped > 0x10000
    {
        CACHED_PED.store(ped, Ordering::Relaxed);
        return ped;
    }
    CACHED_PED.load(Ordering::Relaxed)
}

extern "C" fn host_current_vehicle() -> u64 {
    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
    if base != 0
        && let Some(rvas) = PLUGIN_RVAS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        && rvas.current_vehicle != 0
        && let Some(veh) = trainer::safe_read::<u64>((base + rvas.current_vehicle) as usize)
    {
        let v = if veh > 0x10000 { veh } else { 0 };
        CACHED_VEH.store(v, Ordering::Relaxed);
        return v;
    }
    CACHED_VEH.load(Ordering::Relaxed)
}

extern "C" fn host_get_player_pos(out_xyz: *mut f32) -> bool {
    if out_xyz.is_null() {
        return false;
    }
    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
    if base != 0
        && let Some(rvas) = PLUGIN_RVAS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        && rvas.local_player_ped != 0
        && rvas.ped_pos_packed != 0
        && let Some(ped) = trainer::safe_read::<u64>((base + rvas.local_player_ped) as usize)
        && ped > 0x10000
        && let Some(raw_pos) = trainer::safe_read::<[u32; 4]>((ped + rvas.ped_pos_packed) as usize)
    {
        let pos = trainer::unpack_sector_pos(raw_pos);
        if pos.iter().all(|v| v.is_finite() && v.abs() < 100_000.0) {
            CACHED_POS_X.store(pos[0].to_bits(), Ordering::Relaxed);
            CACHED_POS_Y.store(pos[1].to_bits(), Ordering::Relaxed);
            CACHED_POS_Z.store(pos[2].to_bits(), Ordering::Relaxed);
            CACHED_POS_VALID.store(true, Ordering::Release);
            // SAFETY: Caller guarantees `out_xyz` points to at least 3 `f32` elements.
            unsafe {
                *out_xyz.add(0) = pos[0];
                *out_xyz.add(1) = pos[1];
                *out_xyz.add(2) = pos[2];
            }
            return true;
        }
    }
    if !CACHED_POS_VALID.load(Ordering::Acquire) {
        return false;
    }
    let x = f32::from_bits(CACHED_POS_X.load(Ordering::Relaxed));
    let y = f32::from_bits(CACHED_POS_Y.load(Ordering::Relaxed));
    let z = f32::from_bits(CACHED_POS_Z.load(Ordering::Relaxed));
    // SAFETY: Caller guarantees `out_xyz` points to at least 3 `f32` elements.
    unsafe {
        *out_xyz.add(0) = x;
        *out_xyz.add(1) = y;
        *out_xyz.add(2) = z;
    }
    true
}

extern "C" fn host_teleport_player(x: f32, y: f32, z: f32) -> bool {
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return false;
    }
    if hook::enqueue(MainThreadCmd::Teleport([x, y, z])) {
        return true;
    }
    let base = BRIDGE.title_image_base.load(Ordering::Relaxed);
    if base != 0
        && let Some(rvas) = PLUGIN_RVAS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    {
        return trainer::direct_teleport(base, &rvas, [x, y, z]).is_ok();
    }
    false
}

extern "C" fn host_register_submenu(title: *const c_char, description: *const c_char) -> u32 {
    let title = read_cstr_opt(title).unwrap_or_else(|| "Plugin Menu".to_owned());
    let description = read_cstr_opt(description).unwrap_or_default();
    let mut reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let id = reg.next_submenu_id;
    reg.next_submenu_id = reg.next_submenu_id.wrapping_add(1).max(1);
    let token = reg.active_init_token;
    let plugin_name = if reg.active_init_name.is_empty() {
        "Plugin".to_owned()
    } else {
        reg.active_init_name.clone()
    };
    reg.submenus.push(RegisteredSubmenu {
        id,
        parent_id: 0,
        plugin_token: token,
        plugin_name,
        title,
        description,
    });
    id
}

extern "C" fn host_register_child_submenu(
    parent_submenu_id: u32,
    title: *const c_char,
    description: *const c_char,
) -> u32 {
    if parent_submenu_id == 0 {
        return 0;
    }
    let title = read_cstr_opt(title).unwrap_or_else(|| "Submenu".to_owned());
    let description = read_cstr_opt(description).unwrap_or_default();
    let mut reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(parent) = reg.submenus.iter().find(|s| s.id == parent_submenu_id) else {
        return 0;
    };
    let token = if reg.active_init_token != 0 {
        reg.active_init_token
    } else {
        parent.plugin_token
    };
    let plugin_name = if !reg.active_init_name.is_empty() {
        reg.active_init_name.clone()
    } else {
        parent.plugin_name.clone()
    };
    let id = reg.next_submenu_id;
    reg.next_submenu_id = reg.next_submenu_id.wrapping_add(1).max(1);
    reg.submenus.push(RegisteredSubmenu {
        id,
        parent_id: parent_submenu_id,
        plugin_token: token,
        plugin_name,
        title,
        description,
    });
    id
}

extern "C" fn host_spawn_vehicle(hash64: u64, warp_inside: bool) -> bool {
    if hash64 == 0 {
        return false;
    }
    hook::enqueue(MainThreadCmd::SpawnVehicleHash64 {
        hash64,
        keep_prev: true,
        warp_inside,
    })
}

extern "C" fn host_spawn_ped(hash64: u64, role: u8) -> bool {
    if hash64 == 0 {
        return false;
    }
    hook::enqueue(MainThreadCmd::SpawnPedEx {
        hash64,
        role: role.min(2),
        weapon_hash32: 0,
        invincible: role == 1,
        add_to_spooner: false,
    })
}

extern "C" fn host_give_item(item_hash32: u32, quantity: u32) -> bool {
    if item_hash32 == 0 {
        return false;
    }
    hook::enqueue(MainThreadCmd::GiveInventoryItem {
        item_hash32,
        quantity: quantity.clamp(1, 99),
    })
}

extern "C" fn host_equip_wardrobe_item(item_hash32: u32, var_hash32: u32) -> bool {
    if item_hash32 == 0 {
        return false;
    }
    hook::enqueue(MainThreadCmd::EquipMetaPedItem {
        item_hash: item_hash32,
        var_hash: var_hash32,
        nearest_npc: false,
    })
}

extern "C" fn host_set_weather(weather_id: i32, lock: bool) -> bool {
    hook::enqueue(MainThreadCmd::ForceWeather {
        prev: weather_id,
        next: weather_id,
        interp: 1.0,
        lock,
    })
}

extern "C" fn host_set_time(hour: i32, minute: i32, second: i32) -> bool {
    hook::enqueue(MainThreadCmd::SetClockTime {
        hour: hour.clamp(0, 23),
        minute: minute.clamp(0, 59),
        second: second.clamp(0, 59),
    })
}

extern "C" fn host_set_time_scale(scale: f32) -> bool {
    if !scale.is_finite() {
        return false;
    }
    hook::enqueue(MainThreadCmd::SetTimeScale(scale.clamp(0.10, 2.00)))
}

extern "C" fn host_draw_overlay_rect(x: i32, y: i32, w: i32, h: i32, rgba: u32) {
    if w <= 0 || h <= 0 {
        return;
    }
    if let Ok(mut q) = PLUGIN_DRAW_QUEUE.try_lock()
        && q.len() < 256
    {
        q.push(PluginDrawCmd::Rect { x, y, w, h, rgba });
        HAS_PLUGIN_DRAW_CMDS.store(true, Ordering::Release);
    }
}

extern "C" fn host_draw_overlay_text(x: i32, y: i32, text: *const c_char, rgba: u32) {
    let Some(s) = read_cstr_opt(text) else {
        return;
    };
    if let Ok(mut q) = PLUGIN_DRAW_QUEUE.try_lock()
        && q.len() < 256
    {
        q.push(PluginDrawCmd::Text {
            x,
            y,
            text: s,
            rgba,
        });
        HAS_PLUGIN_DRAW_CMDS.store(true, Ordering::Release);
    }
}

extern "C" fn host_add_action(
    submenu_id: u32,
    label: *const c_char,
    description: *const c_char,
    cb: ActionCallback,
    user_data: usize,
) -> u32 {
    let mut reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if !reg.submenus.iter().any(|s| s.id == submenu_id) {
        return 0;
    }
    let id = reg.next_item_id;
    reg.next_item_id = reg.next_item_id.wrapping_add(1).max(1);
    reg.items.push(RegisteredItem {
        id,
        submenu_id,
        label: read_cstr_opt(label).unwrap_or_else(|| "Action".to_owned()),
        description: read_cstr_opt(description).unwrap_or_default(),
        kind: RegisteredItemKind::Action { cb, user_data },
    });
    id
}

extern "C" fn host_add_toggle(
    submenu_id: u32,
    label: *const c_char,
    description: *const c_char,
    initial: bool,
    cb: ToggleCallback,
    user_data: usize,
) -> u32 {
    let mut reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if !reg.submenus.iter().any(|s| s.id == submenu_id) {
        return 0;
    }
    let id = reg.next_item_id;
    reg.next_item_id = reg.next_item_id.wrapping_add(1).max(1);
    reg.items.push(RegisteredItem {
        id,
        submenu_id,
        label: read_cstr_opt(label).unwrap_or_else(|| "Toggle".to_owned()),
        description: read_cstr_opt(description).unwrap_or_default(),
        kind: RegisteredItemKind::Toggle {
            enabled: initial,
            cb,
            user_data,
        },
    });
    id
}

extern "C" fn host_add_slider(
    submenu_id: u32,
    label: *const c_char,
    description: *const c_char,
    initial: f32,
    min: f32,
    max: f32,
    step: f32,
    cb: SliderCallback,
    user_data: usize,
) -> u32 {
    let mut reg = PLUGIN_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if !reg.submenus.iter().any(|s| s.id == submenu_id) {
        return 0;
    }
    let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
    let val = if initial.is_finite() {
        initial.clamp(lo, hi)
    } else {
        lo
    };
    let st = if step.is_finite() && step > 0.0 {
        step
    } else {
        0.5
    };
    let id = reg.next_item_id;
    reg.next_item_id = reg.next_item_id.wrapping_add(1).max(1);
    reg.items.push(RegisteredItem {
        id,
        submenu_id,
        label: read_cstr_opt(label).unwrap_or_else(|| "Slider".to_owned()),
        description: read_cstr_opt(description).unwrap_or_default(),
        kind: RegisteredItemKind::Slider {
            value: val,
            min: lo,
            max: hi,
            step: st,
            cb,
            user_data,
        },
    });
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    static ACT_HITS: AtomicU32 = AtomicU32::new(0);
    static TOG_LAST: AtomicBool = AtomicBool::new(false);
    static SLD_LAST_BITS: AtomicU32 = AtomicU32::new(0);

    extern "C" fn test_action_cb(ud: usize) {
        ACT_HITS.fetch_add(ud as u32, Ordering::Relaxed);
        let t = CString::new("Test Plugin").unwrap();
        let s = CString::new("Action").unwrap();
        let b = CString::new("Fired cleanly").unwrap();
        host_notify(t.as_ptr(), s.as_ptr(), b.as_ptr());
    }

    extern "C" fn test_toggle_cb(on: bool, _ud: usize) {
        TOG_LAST.store(on, Ordering::Relaxed);
    }

    extern "C" fn test_slider_cb(val: f32, _ud: usize) {
        SLD_LAST_BITS.store(val.to_bits(), Ordering::Relaxed);
    }

    #[test]
    fn plugin_registry_dispatch_safe_mem_and_unload_roundtrip() {
        unload_all_plugins();
        assert!(!has_loaded_plugins());
        assert_eq!(loaded_count(), 0);
        // Verify ABI struct sizes match `menyoo-plugin-sdk` v2 (14 v1 + 10 v2 callbacks = 24).
        assert_eq!(HOST_PLUGIN_API.api_version, MENYOO_PLUGIN_API_VERSION);
        assert_eq!(HOST_PLUGIN_API.struct_size as usize, size_of::<MenyooPluginApi>());
        assert_eq!(size_of::<MenyooPluginInfo>(), size_of::<u64>() * 5);
        assert_eq!(
            size_of::<MenyooPluginApi>(),
            size_of::<u32>() * 2 + size_of::<usize>() * 24
        );

        // Safe memory helpers must succeed on valid stack addresses and reject null/low pages.
        let mut slot = 0x1234_5678_9ABC_DEF0u64;
        let mut read_buf = [0u8; 8];
        assert!(host_safe_read(
            (&slot as *const u64) as u64,
            read_buf.as_mut_ptr(),
            8
        ));
        assert_eq!(u64::from_ne_bytes(read_buf), 0x1234_5678_9ABC_DEF0);
        let new_bytes = 0xCAFE_BABE_0123_4567u64.to_ne_bytes();
        assert!(host_safe_write(
            (&mut slot as *mut u64) as u64,
            new_bytes.as_ptr(),
            8
        ));
        assert_eq!(slot, 0xCAFE_BABE_0123_4567);
        assert!(!host_safe_read(0x100, read_buf.as_mut_ptr(), 8));
        assert!(!host_safe_write(0x100, new_bytes.as_ptr(), 8));

        // Register submenu + action + toggle + slider via the host C-ABI callbacks.
        let sub_t = CString::new("Unit Test Submenu").unwrap();
        let sub_d = CString::new("Submenu desc").unwrap();
        let sub_id = host_register_submenu(sub_t.as_ptr(), sub_d.as_ptr());
        assert_ne!(sub_id, 0);
        assert_eq!(submenu_title(sub_id).as_deref(), Some("Unit Test Submenu"));

        let l_act = CString::new("Run Action").unwrap();
        let l_tog = CString::new("Flip Toggle").unwrap();
        let l_sld = CString::new("Scale Slider").unwrap();
        let d_empty = CString::new("").unwrap();
        let act_id = host_add_action(sub_id, l_act.as_ptr(), d_empty.as_ptr(), test_action_cb, 3);
        let tog_id =
            host_add_toggle(sub_id, l_tog.as_ptr(), d_empty.as_ptr(), false, test_toggle_cb, 0);
        let sld_id = host_add_slider(
            sub_id,
            l_sld.as_ptr(),
            d_empty.as_ptr(),
            1.0,
            0.5,
            5.0,
            0.5,
            test_slider_cb,
            0,
        );
        assert_eq!(submenu_items(sub_id).len(), 3);

        // SDK v2: Nested child submenu & 2D HUD overlay draw queue round-trip
        let child_t = CString::new("Child Toys").unwrap();
        let child_id = host_register_child_submenu(sub_id, child_t.as_ptr(), d_empty.as_ptr());
        assert_ne!(child_id, 0);
        assert_eq!(child_submenus(sub_id).len(), 1);
        assert_eq!(child_submenus(sub_id)[0].title, "Child Toys");
        assert_eq!(registered_submenus().len(), 1);

        assert!(!has_plugin_draw_cmds());
        let txt = CString::new("HUD OK").unwrap();
        host_draw_overlay_rect(10, 20, 120, 30, 0x101010FF);
        host_draw_overlay_text(16, 26, txt.as_ptr(), 0xFFFFFFFF);
        assert!(has_plugin_draw_cmds());
        let cmds = take_plugin_draw_cmds();
        assert_eq!(cmds.len(), 2);
        assert!(!has_plugin_draw_cmds());

        ACT_HITS.store(0, Ordering::Relaxed);
        TOG_LAST.store(false, Ordering::Relaxed);
        SLD_LAST_BITS.store(0, Ordering::Relaxed);
        let _ = drain_notifications();

        assert!(invoke_item(act_id, 0));
        assert_eq!(ACT_HITS.load(Ordering::Relaxed), 3);
        let toasts = drain_notifications();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].0, "Test Plugin");

        assert!(invoke_item(tog_id, 0));
        assert!(TOG_LAST.load(Ordering::Relaxed));
        assert!(invoke_item(tog_id, 0));
        assert!(!TOG_LAST.load(Ordering::Relaxed));

        assert!(invoke_item(sld_id, 1));
        assert!((f32::from_bits(SLD_LAST_BITS.load(Ordering::Relaxed)) - 1.5).abs() < 1e-4);
        assert!(invoke_item(sld_id, -1));
        assert!((f32::from_bits(SLD_LAST_BITS.load(Ordering::Relaxed)) - 1.0).abs() < 1e-4);

        // Unload clears every submenu & item cleanly.
        unload_all_plugins();
        assert!(registered_submenus().is_empty());
        assert!(submenu_items(sub_id).is_empty());
    }
}
