// SPDX-License-Identifier: GPL-3.0-or-later
//! GotTwoApples MP runtime orchestration:
//! - Init thread startup (paths, off-thread logger, `mp.ini`, `rvas.json`, HookHub, standalone
//!   Present host when `bin\dxgi.dll` is absent, input registration, title-base discovery).
//! - Present callback feeding `gottwoapples-mp-ui` with zero work when nothing is shown.
//! - 125 Hz input + UI loop + 5 s profiler flush.
//! - Clean unload unregistering all HookHub tokens, VEH, GPU resources, and background threads.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gottwoapples_game::budget::FrameBudget;
use gottwoapples_game::mem::VehGuard;
use gottwoapples_game::rva::RvaTable;
use gottwoapples_hookhub::{
    HookHub, PRESENT_PRIORITY_MP_HUD, PresentCallbacks, PresentFrameCtx, PresentHostMode,
    PresentToken, StandaloneHostOptions, TickToken,
};
use gottwoapples_mp_proto::{MP_VERSION, PROTO_VERSION};
use gottwoapples_mp_ui::OverlayRenderer;
use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::config::{MpConfig, WorldMode};
use crate::driver::{SessionDriver, SharedSessionBridge};
use crate::game_bridge::{
    GameTickContext, find_and_publish_title_base, install_veh, interruptible_sleep,
    register_main_tick,
};
use crate::host::{HostManager, HostStatusSnapshot};
use crate::input::{self, InputPoller, arm_close_latch, monotonic_ms, sync_suppression_flags};
use crate::logger::LogHandle;
use crate::menu::{AboutSnapshot, MenuSessionAction, MpMenuController};
use crate::net::{NetClient, NetConfig, ws_client::copy_to_clipboard};
use crate::paths::MpPaths;
use crate::pose::{PoseDebugConfig, PoseDebugRuntime};
use crate::profiler::MpProfiler;
use crate::research_probe::{ResearchProbeConfig, ResearchProbeRuntime};
use crate::session::{JoinTarget, parse_join_target};
use crate::sync::SyncRegistry;

/// Stored `HMODULE` saved during `DllMain(DLL_PROCESS_ATTACH)`.
pub static DLL_HMODULE: AtomicUsize = AtomicUsize::new(0);

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
static RENDERER: OnceLock<OverlayRenderer> = OnceLock::new();
static PROFILER: OnceLock<MpProfiler> = OnceLock::new();
static SESSION_BRIDGE: OnceLock<SharedSessionBridge> = OnceLock::new();
static RUNTIME: OnceLock<Mutex<RuntimeHandles>> = OnceLock::new();

fn renderer() -> &'static OverlayRenderer {
    RENDERER.get_or_init(OverlayRenderer::new)
}

fn profiler() -> &'static MpProfiler {
    PROFILER.get_or_init(|| MpProfiler::new(false))
}

fn session_bridge() -> &'static SharedSessionBridge {
    SESSION_BRIDGE.get_or_init(SharedSessionBridge::new)
}

struct RuntimeHandles {
    logger: Option<LogHandle>,
    tick_token: Option<TickToken>,
    tick_ctx: Option<Box<GameTickContext>>,
    pose_debug: Option<PoseDebugRuntime>,
    research_probe: Option<ResearchProbeRuntime>,
    present_token: Option<PresentToken>,
    input_token: Option<gottwoapples_hookhub::InputToken>,
    veh_guard: Option<VehGuard>,
    base_scan_thread: Option<JoinHandle<()>>,
    ui_thread: Option<JoinHandle<()>>,
}

impl RuntimeHandles {
    fn empty() -> Self {
        Self {
            logger: None,
            tick_token: None,
            tick_ctx: None,
            pose_debug: None,
            research_probe: None,
            present_token: None,
            input_token: None,
            veh_guard: None,
            base_scan_thread: None,
            ui_thread: None,
        }
    }
}

fn handles() -> &'static Mutex<RuntimeHandles> {
    RUNTIME.get_or_init(|| Mutex::new(RuntimeHandles::empty()))
}

// ---------------------------------------------------------------------------
// Present Callbacks (zero work when nothing is shown)
// ---------------------------------------------------------------------------

/// Frames any Present host dispatched to us (used to detect a loaded-but-silent menu proxy).
static PRESENT_FRAMES_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How long the game must be ticking with zero Present frames before MP takes over hosting.
const SILENT_PROXY_TAKEOVER_AFTER: Duration = Duration::from_secs(15);

unsafe extern "system" fn mp_present_on_frame(_user_data: usize) {
    PRESENT_FRAMES_SEEN.fetch_add(1, Ordering::Relaxed);
    let prof = profiler();
    if !prof.is_enabled() {
        return;
    }
    let logger_opt = handles()
        .try_lock()
        .ok()
        .and_then(|g| g.logger.clone());
    prof.record_present_frame(Instant::now(), logger_opt.as_ref());
}

unsafe extern "system" fn mp_present_record(ctx: *const PresentFrameCtx, _user_data: usize) -> u8 {
    let r = renderer();
    if !r.wants_draw_flag().load(Ordering::Acquire) || ctx.is_null() {
        return 0;
    }
    let ctx = unsafe { &*ctx };
    if ctx.cmd_list.is_null() || ctx.backbuffer.is_null() || ctx.width == 0 || ctx.height == 0 {
        return 0;
    }

    let prof = profiler();
    let t0 = prof.is_enabled().then(Instant::now);

    let drew = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Borrow COM interfaces without taking ownership of the host's refcount.
        let cmd_list = unsafe {
            core::mem::ManuallyDrop::new(ID3D12GraphicsCommandList::from_raw(ctx.cmd_list))
        };
        let backbuffer = unsafe {
            core::mem::ManuallyDrop::new(ID3D12Resource::from_raw(ctx.backbuffer))
        };
        let fmt = DXGI_FORMAT(ctx.dxgi_format as i32);
        matches!(
            r.record_for_backbuffer(&cmd_list, &backbuffer, ctx.width, ctx.height, fmt),
            Ok(true)
        )
    }))
    .unwrap_or(false);

    if let Some(start) = t0 {
        let us = start
            .elapsed()
            .as_micros()
            .min(u128::from(u32::MAX)) as u32;
        prof.record_overlay_us(us);
    }

    u8::from(drew)
}

unsafe extern "system" fn mp_present_on_resize(_swapchain: *mut c_void, _user_data: usize) {
    renderer().on_resize();
}

// ---------------------------------------------------------------------------
// Init Thread Entry (spawned from DllMain, runs strictly outside loader lock)
// ---------------------------------------------------------------------------

/// Entry point for the single Win32 init thread spawned by `DllMain`.
pub extern "system" fn init_thread_entry(_param: *mut c_void) -> u32 {
    let _ = std::panic::catch_unwind(init_main);
    0
}

fn describe_hookhub_owner(hub: &HookHub, our_mode: Option<PresentHostMode>) -> String {
    let ph = &hub.shared().present;
    let claimed = ph.host_claimed.load(Ordering::Acquire) != 0;
    let is_proxy = ph.host_is_dxgi_proxy.load(Ordering::Acquire) != 0;
    if claimed {
        if is_proxy {
            "bin\\dxgi.dll (Our Menu)".into()
        } else {
            "GotTwoApplesMP (Standalone)".into()
        }
    } else if matches!(our_mode, Some(PresentHostMode::DeferredToDxgiProxy)) {
        "Waiting for bin\\dxgi.dll".into()
    } else {
        "Pending".into()
    }
}

fn init_main() {
    if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        return;
    }

    // 1. Resolve paths from HMODULE (`GetModuleFileNameW`).
    let hmod = DLL_HMODULE.load(Ordering::Acquire);
    let paths = match MpPaths::resolve_from_hmodule(hmod) {
        Some(p) => p,
        None => return,
    };
    let _ = paths.ensure_data_dir();

    // 2. Start off-thread bounded log writer (`GotTwoApplesMP.log` + `profile.log`).
    let logger = LogHandle::start(paths.log_path.clone(), paths.profile_path.clone());
    if let Ok(mut g) = handles().lock() {
        g.logger = Some(logger.clone());
    }
    logger.important(format!(
        "GotTwoApples MP {MP_VERSION} (proto v{PROTO_VERSION}) starting"
    ));
    logger.info(format!("DLL path: {}", paths.display_load_path()));
    logger.info(format!("Data dir: {}", paths.data_dir.display()));
    if let Some(root) = &paths.larp_root {
        logger.info(format!("Detected LarpRoot: {}", root.display()));
    }

    // 3. Load or create `mp.ini`, and queue any reload leftovers from `released.txt`.
    let (config, created_ini) = MpConfig::load_or_create(&paths.ini_path);
    let _ = crate::sync::leftovers::load_on_startup(&paths.released_path, Some(&logger));
    logger.info(format!(
        "Config {} ({}): player='{}', menu_key=0x{:02X}, pad_combo={}, show_hud={}, profile={}",
        if created_ini { "created" } else { "loaded" },
        paths.ini_path.display(),
        config.player_name,
        config.menu_key,
        config.pad_combo.as_ini_str(),
        config.show_hud,
        config.profile,
    ));

    // Configure profiler enabled state from `mp.ini`.
    profiler().set_enabled(config.profile);
    crate::profiler::register_active_profiler(profiler());

    // 4. Load `rvas.json` via `gottwoapples-game`'s canonical lookup order.
    let rvas = RvaTable::load_with_dirs(Some(&paths.dll_dir), paths.larp_root.as_deref());
    if rvas.loaded {
        logger.important(format!(
            "Loaded rvas.json ({} keys) from {}",
            rvas.populated_count(),
            rvas.source_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| rvas.source_label.clone())
        ));
    } else {
        logger.warn(format!(
            "rvas.json not found (searched: {:?}); player position / main_tick hook unavailable",
            RvaTable::candidate_paths(Some(&paths.dll_dir), paths.larp_root.as_deref())
        ));
    }

    // 5. Attach to HookHub.
    let hub = match HookHub::attach_or_create() {
        Ok(h) => h,
        Err(e) => {
            logger.error(format!("HookHub::attach_or_create failed: {e}"));
            return;
        }
    };
    let our_menu_detected = HookHub::our_dxgi_proxy_present();
    logger.important(format!(
        "Attached to HookHub (our menu dxgi.dll detected: {our_menu_detected})"
    ));

    // 6. Start standalone Present host when `bin\dxgi.dll` is absent.
    let host_mode = if our_menu_detected {
        logger.info("Our menu (bin\\dxgi.dll) present — deferring Present hosting to dxgi.dll");
        Some(PresentHostMode::DeferredToDxgiProxy)
    } else {
        match hub.ensure_present_host(StandaloneHostOptions::default()) {
            Ok(mode) => {
                logger.important(format!("Standalone Present host mode: {mode:?}"));
                Some(mode)
            }
            Err(e) => {
                logger.error(format!("Failed to start standalone Present host: {e}"));
                None
            }
        }
    };

    // 7. Register Present subscriber (`wants_draw` guarantees 0.000 ms when idle).
    let r = renderer();
    match hub.register_present(PresentCallbacks {
        priority: PRESENT_PRIORITY_MP_HUD,
        wants_draw: r.wants_draw_flag() as *const _,
        on_frame: Some(mp_present_on_frame),
        record: mp_present_record,
        on_resize: Some(mp_present_on_resize),
        user_data: 0,
    }) {
        Ok(tok) => {
            if let Ok(mut g) = handles().lock() {
                g.present_token = Some(tok);
            }
            logger.info("Registered HookHub Present subscriber (PRESENT_PRIORITY_MP_HUD)");
        }
        Err(e) => {
            logger.error(format!("HookHub::register_present failed: {e}"));
        }
    }

    // 8. Register input filter with HookHub (keyboard, XInput, LarpCity pad page).
    match input::register_with_hookhub(hub, config.menu_key, config.pad_combo) {
        Ok(tok) => {
            if let Ok(mut g) = handles().lock() {
                g.input_token = Some(tok);
            }
            logger.info("Registered HookHub input filter and host IAT hooks");
        }
        Err(e) => {
            logger.error(format!("HookHub::register_input_filter failed: {e}"));
        }
    }

    // 9. Install VEH guard and spawn background title-base discovery + MainTick registration.
    if rvas.loaded {
        let veh = install_veh();
        if let Ok(mut g) = handles().lock() {
            g.veh_guard = veh;
        }
        let rvas_scan = rvas.clone();
        let log_scan = logger.clone();
        let pose_cfg = PoseDebugConfig::from_mp_config(&config);
        let probe_cfg = ResearchProbeConfig::from_mp_config(&config);
        let probe_data_dir = paths.data_dir.clone();
        let world_mode = config.world_mode;
        let scan_thread = std::thread::Builder::new()
            .name("mp-base-scan".into())
            .spawn(move || {
                run_base_scan_and_hook(
                    hub,
                    rvas_scan,
                    pose_cfg,
                    probe_cfg,
                    probe_data_dir,
                    world_mode,
                    log_scan,
                )
            })
            .ok();
        if let Ok(mut g) = handles().lock() {
            g.base_scan_thread = scan_thread;
        }
    }

    // 10. Start 125 Hz input/UI/profiler loop.
    let initial_about = AboutSnapshot {
        load_path: paths.display_load_path(),
        our_menu_detected,
        hookhub_owner: describe_hookhub_owner(hub, host_mode),
        player_pos: None,
    };
    let ui_paths = paths.clone();
    let ui_logger = logger.clone();
    let ui_thread = std::thread::Builder::new()
        .name("mp-ui-input".into())
        .spawn(move || {
            run_ui_input_loop(hub, config, initial_about, host_mode, ui_paths, ui_logger);
        })
        .ok();
    if let Ok(mut g) = handles().lock() {
        g.ui_thread = ui_thread;
    }
}

fn run_base_scan_and_hook(
    hub: &'static HookHub,
    rvas: RvaTable,
    pose_cfg: PoseDebugConfig,
    probe_cfg: ResearchProbeConfig,
    probe_data_dir: std::path::PathBuf,
    world_mode: WorldMode,
    logger: LogHandle,
) {
    // Poll for `game_scarlett_master.exe` up to 120 s (larp::mods runs before the title maps).
    let start = Instant::now();
    let max_wait = Duration::from_secs(120);
    let mut attempt = 0u32;

    while !SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        attempt += 1;
        if let Some(base) = find_and_publish_title_base(hub, &rvas) {
            logger.important(format!(
                "Resolved title_image_base = 0x{base:X} on attempt {attempt} ({:.1}s)",
                start.elapsed().as_secs_f32()
            ));

            // Install title crash-site guards ONLY in Shared World mode (default-off for `empty`).
            if world_mode == WorldMode::Shared {
                let rep = gottwoapples_game::crash_guards::install_title_crash_guards(base);
                logger.important(format!(
                    "Shared-world title crash guards: installed={}, already={}, skipped={}",
                    rep.installed, rep.already_installed, rep.skipped
                ));
            }

            // Register deferred HookHub context so `skin_mtx_*` hooks install lazily ONLY when
            // `[debug]` flags are on OR when the first pose-driven remote player copy appears.
            crate::pose::register_pose_hook_context(hub, base, rvas.clone(), logger.clone());

            // Phase 0/1 pose debug prototype: ONLY installs skin_mtx_* hooks & MainTick callback
            // when `[debug] skeleton_probe = true` or `[debug] mirror_ped = true` (default OFF).
            let pose_rt = if pose_cfg.any_enabled() {
                PoseDebugRuntime::try_start_shared(
                    hub,
                    base,
                    rvas.clone(),
                    &pose_cfg,
                    profiler(),
                    logger.clone(),
                )
            } else {
                None
            };

            // FT1 / Phase R0 research probe: ONLY registers MainTick callback when
            // `[debug] research_probe = true` (default OFF -> zero cost).
            let probe_rt = if probe_cfg.enabled {
                ResearchProbeRuntime::try_start(
                    hub,
                    base,
                    rvas.clone(),
                    probe_cfg,
                    probe_data_dir,
                    logger.clone(),
                )
            } else {
                None
            };

            let ctx = Box::new(GameTickContext::new(
                base,
                rvas,
                profiler(),
                session_bridge(),
                Some(logger.clone()),
            ));
            let reg_res = register_main_tick(hub, &ctx);
            match reg_res {
                Ok(tok) => {
                    if let Ok(mut g) = handles().lock() {
                        g.tick_ctx = Some(ctx);
                        g.tick_token = Some(tok);
                        g.pose_debug = pose_rt;
                        g.research_probe = probe_rt;
                    }
                    session_bridge().set_main_tick_active(true);
                    logger.important("Registered HookHub MainTick callback (PRIORITY_MP = 200)");
                }
                Err(e) => {
                    if let Ok(mut g) = handles().lock() {
                        g.pose_debug = pose_rt;
                        g.research_probe = probe_rt;
                    }
                    logger.error(format!("HookHub::register_callsite(MainTick) failed: {e}"));
                }
            }
            return;
        }

        if start.elapsed() >= max_wait {
            logger.warn("Timed out after 120s waiting for game_scarlett_master.exe image base");
            return;
        }
        let delay = if attempt <= 20 {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(500)
        };
        if !interruptible_sleep(delay, &SHUTDOWN_REQUESTED) {
            return;
        }
    }
}

fn read_latest_player_pos() -> Option<[f32; 3]> {
    handles()
        .try_lock()
        .ok()
        .and_then(|g| g.tick_ctx.as_ref().and_then(|ctx| ctx.pos.load()))
}

fn run_ui_input_loop(
    hub: &'static HookHub,
    config: MpConfig,
    initial_about: AboutSnapshot,
    mut host_mode: Option<PresentHostMode>,
    paths: MpPaths,
    logger: LogHandle,
) {
    let mut ctrl = MpMenuController::new(config, initial_about.clone());
    let mut poller = InputPoller::new();
    let r = renderer();
    r.sync_state(&ctrl.ui);

    let load_path = initial_about.load_path;
    let our_menu_detected = initial_about.our_menu_detected;
    let mut last_about_refresh = Instant::now() - Duration::from_secs(1);

    let mut host_mgr = HostManager::new();
    let mut active_net: Option<NetClient> = None;
    let mut host_error: Option<String> = None;
    let (browser_tx, browser_rx) =
        std::sync::mpsc::channel::<(u64, Result<Vec<crate::master::ServerEntry>, String>)>();
    let mut browser_fetch_seq: u64 = 0;
    let mut browser_fetch_in_flight = false;
    let empty_rvas = RvaTable::default();
    let mut headless_driver = SessionDriver::new(
        SyncRegistry::with_defaults(Some(logger.clone())),
        Some(logger.clone()),
    );
    headless_driver.register_profiler_sections(profiler());

    let bridge = session_bridge();

    // Poll at ~125 Hz (8 ms) for responsive toggle, key repeat, and larp_hold heartbeat.
    let poll_interval = Duration::from_millis(8);

    // Silent-proxy watchdog: our menu's dxgi.dll can be loaded yet never see the swapchain
    // (e.g. VODKA routes it through Streamline). Then nothing draws and the window is never
    // subclassed, so the MP menu looks dead. Take over Present hosting ourselves.
    let mut silent_proxy_since: Option<Instant> = None;
    let mut silent_proxy_checked = !matches!(host_mode, Some(PresentHostMode::DeferredToDxgiProxy));
    let mut chat_key_was_down = false;
    let mut slash_key_was_down = false;
    let mut key_capture = input::KeyCapture::default();

    while !SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        let now = Instant::now();
        let now_ms = monotonic_ms();

        if !silent_proxy_checked {
            if PRESENT_FRAMES_SEEN.load(Ordering::Relaxed) > 0 {
                silent_proxy_checked = true;
            } else if bridge.is_main_tick_active() {
                let since = *silent_proxy_since.get_or_insert(now);
                if now.duration_since(since) >= SILENT_PROXY_TAKEOVER_AFTER {
                    silent_proxy_checked = true;
                    match gottwoapples_hookhub::present_host::take_over_from_silent_dxgi_proxy() {
                        Ok(_) => {
                            logger.important(format!(
                                "Menu dxgi.dll is loaded but drew no frames in {}s of gameplay (another launcher owns the swapchain?): MP now hosts Present itself",
                                SILENT_PROXY_TAKEOVER_AFTER.as_secs()
                            ));
                            host_mode = Some(PresentHostMode::StandaloneLateFallbackInstalled);
                        }
                        Err(e) => logger.error(format!(
                            "Menu dxgi.dll drew no frames and the Present takeover failed: {e}; the MP menu cannot draw. Remove bin\\dxgi.dll from this game folder."
                        )),
                    }
                }
            }
        }

        // Keep HookHub's shared LarpCity pad-hold heartbeat & 1500 ms release latch ticking.
        let _ = hub.tick_shared_larp_hold(now_ms);
        poller.ensure_wndproc_subclassed(hub);

        // Chat key (default ]): opens the chat box while connected and the menu is closed.
        let chat_key = ctrl.config.chat_key;
        let chat_key_down = chat_key != 0
            && !ctrl.ui.menu.is_open()
            && crate::input::foreground_is_our_process()
            && crate::input::key_down(chat_key as i32);
        if chat_key_down && !chat_key_was_down && ctrl.open_chat() {
            poller.clear_typing_state();
        }
        chat_key_was_down = chat_key_down;

        // `/` (main keyboard or numpad) opens chat with the slash already typed, like Minecraft.
        let slash_down = chat_key != input::VK_SLASH
            && chat_key != input::VK_NUMPAD_DIVIDE
            && !ctrl.ui.menu.is_open()
            && crate::input::foreground_is_our_process()
            && (crate::input::key_down(input::VK_SLASH as i32)
                || crate::input::key_down(input::VK_NUMPAD_DIVIDE as i32));
        if slash_down && !slash_key_was_down && ctrl.open_chat_with("/") {
            poller.clear_typing_state();
        }
        slash_key_was_down = slash_down;

        let typing = ctrl.ui.is_typing_text();
        let fx = if ctrl.is_binding() {
            match key_capture.poll() {
                Some(input::BindPress::Key(vk)) => ctrl.finish_binding(Some(vk)),
                Some(input::BindPress::Cancel) => ctrl.finish_binding(None),
                None => crate::menu::MenuSideEffects::default(),
            }
        } else if typing {
            let mut combined = crate::menu::MenuSideEffects::default();
            for ev in poller.poll_typing_events() {
                let step_fx = ctrl.handle_event(ev);
                combined.save_config |= step_fx.save_config;
                if step_fx.profiler_changed.is_some() {
                    combined.profiler_changed = step_fx.profiler_changed;
                }
                if step_fx.session_action.is_some() {
                    combined.session_action = step_fx.session_action;
                }
                combined.menu_closed |= step_fx.menu_closed;
                combined.text_edit_ended |= step_fx.text_edit_ended;
                combined.refresh_browser |= step_fx.refresh_browser;
            }
            combined
        } else {
            poller.clear_typing_state();
            key_capture.reset();
            let digital = poller.poll_digital(
                hub,
                ctrl.config.menu_key,
                ctrl.config.pad_combo,
                ctrl.ui.menu.is_open(),
            );
            let mut step_fx = ctrl.step_held(digital, now_ms);

            // Allow direct Ctrl+V paste when highlighting a TextInput row (e.g. Join by Link).
            if ctrl.ui.menu.is_open()
                && !ctrl.ui.is_typing_text()
                && let Some(paste_ev) = poller.poll_direct_paste()
            {
                let pfx = ctrl.handle_event(paste_ev);
                step_fx.save_config |= pfx.save_config;
                step_fx.refresh_browser |= pfx.refresh_browser;
                if pfx.session_action.is_some() {
                    step_fx.session_action = pfx.session_action;
                }
            }
            step_fx
        };

        if fx.menu_closed {
            arm_close_latch(0);
        }
        if fx.keybinds_changed {
            input::set_open_bindings(ctrl.config.menu_key, ctrl.config.pad_combo);
            logger.important(format!(
                "Keybinds: menu={} chat={} pad={}",
                crate::config::vk_display_name(ctrl.config.menu_key),
                crate::config::vk_display_name(ctrl.config.chat_key),
                ctrl.config.pad_combo.as_ini_str()
            ));
        }
        input::set_chat_key_block(if ctrl.session_connected() {
            ctrl.config.chat_key
        } else {
            0
        });
        if fx.text_edit_ended {
            poller.clear_typing_state();
        }
        if let Some(enabled) = fx.profiler_changed {
            profiler().set_enabled(enabled);
            logger.important(format!("Profiler {}", if enabled { "enabled" } else { "disabled" }));
        }
        if fx.save_config {
            if let Err(e) = ctrl.config.save(&paths.ini_path) {
                logger.warn(format!("Failed to save mp.ini: {e}"));
            } else {
                logger.info("Saved mp.ini");
            }
        }

        // Fetch public server list off the UI thread whenever the browser opens or Refresh is pressed.
        if fx.refresh_browser && !browser_fetch_in_flight {
            browser_fetch_in_flight = true;
            browser_fetch_seq = browser_fetch_seq.wrapping_add(1);
            let req_seq = browser_fetch_seq;
            let master_url = ctrl.config.master_url.clone();
            let tx = browser_tx.clone();
            if let Err(e) = std::thread::Builder::new()
                .name("mp-master-list".into())
                .spawn(move || {
                    let res = crate::master::fetch_servers(&master_url);
                    let _ = tx.send((req_seq, res));
                })
            {
                browser_fetch_in_flight = false;
                ctrl.apply_browser_result(Err(format!("fetch thread failed: {e}")));
            }
        }

        // Deliver any completed background server-list fetch without blocking.
        while let Ok((seq, res)) = browser_rx.try_recv() {
            if seq == browser_fetch_seq {
                browser_fetch_in_flight = false;
                if let Err(ref e) = res {
                    logger.warn(format!("Server browser fetch failed: {e}"));
                }
                ctrl.apply_browser_result(res);
            }
        }

        // Handle Host / Join / Leave / Copy Link actions requested from the menu.
        if let Some(action) = fx.session_action {
            match action {
                MenuSessionAction::StartHosting => {
                    host_error = None;
                    if let Some(prev) = active_net.take() {
                        prev.leave_in_background();
                    }
                    bridge.clear_connection();
                    host_mgr.stop();

                    match host_mgr.start(&ctrl.config, &paths, Some(logger.clone())) {
                        Ok(bound_port) => {
                            let target = JoinTarget::Udp {
                                host: "127.0.0.1".into(),
                                port: bound_port,
                                display: format!("127.0.0.1:{bound_port}"),
                            };
                            let display = target.display().to_owned();
                            let net_cfg = NetConfig {
                                caps: ctrl.config.advertised_caps(),
                                ..NetConfig::default()
                            };
                            match NetClient::connect(
                                target,
                                ctrl.config.player_name.clone(),
                                net_cfg,
                                Some(logger.clone()),
                                Some(profiler()),
                            ) {
                                Ok(net) => {
                                    bridge.publish_connection(
                                        net.queues().clone(),
                                        display,
                                        ctrl.config.player_name.clone(),
                                        true,
                                    );
                                    active_net = Some(net);
                                }
                                Err(e) => {
                                    logger.error(format!("Local host join failed: {e}"));
                                    host_mgr.stop();
                                    host_error = Some(e);
                                }
                            }
                        }
                        Err(e) => {
                            logger.error(format!("Host start failed: {e}"));
                            host_error = Some(e);
                        }
                    }
                }
                MenuSessionAction::StopHosting | MenuSessionAction::Leave => {
                    host_error = None;
                    if let Some(prev) = active_net.take() {
                        prev.leave_in_background();
                    }
                    bridge.clear_connection();
                    if host_mgr.is_hosting() {
                        host_mgr.stop();
                        logger.important("Stopped in-process mp-server");
                    }
                }
                MenuSessionAction::CopyHostLink(link) => match copy_to_clipboard(&link) {
                    Ok(()) => {
                        logger.info(format!("Copied host share link to clipboard: {link}"));
                        ctrl.set_host_copy_feedback("Copied link to clipboard");
                    }
                    Err(e) => {
                        logger.warn(format!("Copy to clipboard failed: {e}"));
                        ctrl.set_host_copy_feedback(e);
                    }
                },
                MenuSessionAction::Join(raw) => {
                    host_error = None;
                    match parse_join_target(&raw) {
                        Ok(target) => {
                            if let Some(prev) = active_net.take() {
                                prev.leave_in_background();
                            }
                            bridge.clear_connection();
                            host_mgr.stop();

                            let display = target.display().to_owned();
                            let net_cfg = NetConfig {
                                caps: ctrl.config.advertised_caps(),
                                ..NetConfig::default()
                            };
                            match NetClient::connect(
                                target,
                                ctrl.config.player_name.clone(),
                                net_cfg,
                                Some(logger.clone()),
                                Some(profiler()),
                            ) {
                                Ok(net) => {
                                    bridge.publish_connection(
                                        net.queues().clone(),
                                        display,
                                        ctrl.config.player_name.clone(),
                                        false,
                                    );
                                    active_net = Some(net);
                                }
                                Err(e) => {
                                    logger.error(format!("Join failed: {e}"));
                                    ctrl.set_join_status(&e);
                                }
                            }
                        }
                        Err(e) => {
                            logger.warn(format!("Invalid join address '{raw}': {e}"));
                            ctrl.set_join_status(&e);
                        }
                    }
                }
                MenuSessionAction::KickPlayer {
                    player_id,
                    player_name,
                } => {
                    let local_id = bridge.read_ui_snapshot().session.local_player_id;
                    if host_mgr.is_hosting() && player_id != 0 && player_id != local_id {
                        host_mgr.kick_player(
                            player_id,
                            Some(crate::menu::KICKED_BY_HOST_REASON.to_owned()),
                        );
                        logger.important(format!(
                            "Host kicked player '{player_name}' (id={player_id})"
                        ));
                    }
                }
                MenuSessionAction::TeleportToPlayer {
                    player_id,
                    player_name,
                } => {
                    bridge.request_teleport(player_id, player_name.clone());
                    logger.info(format!(
                        "Queued /tp request to '{player_name}' (id={player_id})"
                    ));
                }
                MenuSessionAction::SendChat(text) => {
                    let payload =
                        gottwoapples_mp_proto::EventPayload::Chat { text: text.clone() };
                    if bridge.send_reliable_event(payload) {
                        let snap = bridge.read_ui_snapshot().session;
                        let me = if snap.local_player_name.is_empty() {
                            ctrl.config.player_name.clone()
                        } else {
                            snap.local_player_name
                        };
                        crate::chat::push_line(&me, &text, Instant::now());
                        ctrl.refresh_hud();
                    } else {
                        logger.warn("Chat message not sent (not connected or queue full)");
                    }
                }
                MenuSessionAction::Admin(cmd) => {
                    logger.info(format!("Chat command sent to server: {cmd:?}"));
                    if !bridge.send_reliable_event(gottwoapples_mp_proto::EventPayload::Admin(cmd))
                    {
                        crate::chat::push_system_line(
                            "Command not sent (not connected).",
                            Instant::now(),
                        );
                        ctrl.refresh_hud();
                    }
                }
                MenuSessionAction::Game(cmd) => {
                    bridge.request_game_command(cmd);
                }
            }
        }

        // If `MainTick` has not attached yet (e.g. `rvas.json` absent or title still loading),
        // pump the headless fallback driver so Host/Join/Leave/HUD stay responsive.
        if !bridge.is_main_tick_active() {
            let mut budget = FrameBudget::start_frame();
            headless_driver.sync_from_bridge(bridge, Some(profiler()));
            headless_driver.tick(None, 0, &empty_rvas, &mut budget, Some(profiler()), now);
            headless_driver.publish_if_changed(bridge, now);
        }

        // Sync live session + Host page status + HUD into the menu controller.
        let ui_snap = bridge.read_ui_snapshot();

        // The session ended without a menu action (lost connection, server shut down, or a sync
        // module left, e.g. the mission lock refusing a mid-mission join): release the finished
        // net client and stop our in-process server so nothing keeps running with nobody in it.
        // Keyed on the worker thread having exited (not on the UI snapshot, which can still show
        // the previous session's "Disconnected" right after a new Join).
        if active_net.as_ref().is_some_and(|n| n.is_finished()) {
            if let Some(prev) = active_net.take() {
                prev.leave_in_background();
            }
            if host_mgr.is_hosting() {
                host_mgr.stop();
                logger.important("Session ended: stopped in-process mp-server");
            }
        }
        // Keep public-server heartbeat worker synced with live Public toggle & player count.
        host_mgr.sync_heartbeat(&ctrl.config);
        let host_snap = if let Some(ref err) = host_error {
            HostStatusSnapshot::error(ctrl.config.use_tunnel, err.clone())
        } else {
            host_mgr.status_snapshot(ctrl.config.use_tunnel)
        };
        ctrl.sync_session(&ui_snap.session, &host_snap, ui_snap.hud_notice.as_deref());

        // Refresh About page live fields at ~2 Hz while the menu is open.
        if ctrl.ui.menu.is_open() && now.duration_since(last_about_refresh) >= Duration::from_millis(500) {
            last_about_refresh = now;
            ctrl.update_about(AboutSnapshot {
                load_path: load_path.clone(),
                our_menu_detected,
                hookhub_owner: describe_hookhub_owner(hub, host_mode),
                player_pos: read_latest_player_pos(),
            });
        }

        // Sync HookHub input suppression flags & D3D12 overlay state (no-op if unchanged).
        sync_suppression_flags(
            ctrl.ui.menu.is_open(),
            ctrl.ui.is_typing_text() || ctrl.is_binding(),
        );
        r.sync_state(&ctrl.ui);

        // Flush 5-second profiler summary off the game/Present threads.
        profiler().maybe_flush(now, &logger);

        std::thread::sleep(poll_interval);
    }

    // Cleanly tear down active session and in-process server on exit.
    if let Some(net) = active_net.take() {
        net.leave();
    }
    bridge.clear_connection();
    host_mgr.stop();

    // Clear suppression and overlay on clean shutdown.
    sync_suppression_flags(false, false);
    input::set_chat_key_block(0);
    let _ = hub.tick_shared_larp_hold(monotonic_ms());
    ctrl.ui.menu.close_menu();
    ctrl.ui.clear_hud();
    r.sync_state(&ctrl.ui);
}

// ---------------------------------------------------------------------------
// Clean Unload (called from DllMain DLL_PROCESS_DETACH when reserved == null)
// ---------------------------------------------------------------------------

/// Clean unload safe to invoke from `DllMain(DLL_PROCESS_DETACH)` when `reserved == null`
/// (`FreeLibrary`). Unregisters all HookHub callbacks, drains in-flight ticks, drops VEH, resets
/// GPU state, and signals background threads + logger to flush without joining threads under the
/// OS loader lock.
pub fn shutdown_from_dll_detach() {
    shutdown_inner(false);
}

/// Full clean unload (including joining background threads). Safe to call outside `DllMain`.
pub fn shutdown() {
    shutdown_inner(true);
}

fn shutdown_inner(join_threads: bool) {
    SHUTDOWN_REQUESTED.store(true, Ordering::Release);
    sync_suppression_flags(false, false);
    if let Some(paths) = MpPaths::resolve_from_hmodule(DLL_HMODULE.load(Ordering::Acquire)) {
        let _ = crate::sync::leftovers::save_on_unload(&paths.released_path);
    }
    if let Some(bridge) = SESSION_BRIDGE.get() {
        bridge.set_main_tick_active(false);
        bridge.clear_connection();
    }

    let (ui_thread, base_scan_thread, logger) = {
        let Ok(mut g) = handles().lock() else {
            return;
        };
        // 1. Unregister all HookHub callbacks first (drops wait for in_flight == 0).
        g.research_probe = None;
        g.pose_debug = None;
        crate::pose::shutdown_shared_pose_hooks();
        g.tick_token = None;
        g.present_token = None;
        g.input_token = None;

        // 2. Drop tick context and VEH guard strictly AFTER `tick_token` has drained (S5 §2.5).
        g.tick_ctx = None;
        g.veh_guard = None;

        (
            g.ui_thread.take(),
            g.base_scan_thread.take(),
            g.logger.take(),
        )
    };

    if join_threads {
        if let Some(h) = base_scan_thread {
            let _ = h.join();
        }
        if let Some(h) = ui_thread {
            let _ = h.join();
        }
    }

    if let Some(r) = RENDERER.get() {
        r.reset_gpu();
    }

    if let Some(log) = logger {
        log.important("GotTwoApples MP clean unload complete");
        if join_threads {
            log.shutdown();
        } else {
            log.flush();
        }
    }
}
