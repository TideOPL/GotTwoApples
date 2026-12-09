// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-dependency Windows Discord Rich Presence IPC client for GotTwoApples.
//!
//! Connects directly to Discord Desktop's local named pipes
//! (`\\.\pipe\discord-ipc-0` .. `\\.\pipe\discord-ipc-9`) on a low-priority background
//! worker thread so DX12 `Present()` and the main game simulation thread incur
//! `0.00 ms` overhead.
//!
//! Features:
//! - Pure Rust framing (`[opcode: u32 LE][len: u32 LE][UTF-8 JSON]`), zero extra crates.
//! - Non-blocking `PeekNamedPipe` read polling with bounded timeouts (never hangs on exit).
//! - Live dynamic activity from lock-free atomics (`FreeCam`, `Object Spooner`,
//!   `Vehicle`, `On Foot`, `In Menus`) plus Co-Op host/client status and party counter.
//! - Uses Discord's `status_display_type` (`2 = Details` by default) so the member list
//!   displays `Playing Claude Theft Auto` even when the Discord Developer Portal app uses
//!   a neutral name such as `CTA VI` or `GotTwoApples`.
//! - Clean 10-second reconnect backoff when Discord is closed or restarted, and immediate
//!   `CLEAR` + `CLOSE` on toggle-OFF or `shutdown()`.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::MenyooConfig;
use crate::coop;
use crate::hook;
use crate::menu::BRIDGE;

/// Discord IPC frame opcodes.
pub const OP_HANDSHAKE: u32 = 0;
pub const OP_FRAME: u32 = 1;
pub const OP_CLOSE: u32 = 2;
pub const OP_PING: u32 = 3;
pub const OP_PONG: u32 = 4;

/// Maximum accepted Discord IPC response frame payload size (64 KiB).
const MAX_IPC_FRAME_BYTES: usize = 64 * 1024;
/// Minimum interval between consecutive `SET_ACTIVITY` updates (Discord rate-limit safe).
const MIN_UPDATE_INTERVAL: Duration = Duration::from_secs(4);
/// Reconnect backoff when Discord Desktop is not running yet.
const RECONNECT_BACKOFF: Duration = Duration::from_secs(10);
/// Idle poll cadence on the background thread for state/pipe health checks.
const WORKER_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Maximum time to wait for a handshake / reply frame from Discord before resetting pipe.
const IPC_READ_TIMEOUT: Duration = Duration::from_millis(2000);

/// Hardcoded Discord Application ID for "Claude Theft Auto".
pub const DISCORD_CLIENT_ID: &str = "529694726111232021";
/// Default cover image asset key uploaded in the Discord Developer Portal.
pub const DEFAULT_LARGE_IMAGE: &str = "cta_cover";
/// Default presence title / hover text.
pub const DEFAULT_APP_TITLE: &str = "Claude Theft Auto";

/// Lock-free connection status reported to the Settings menu description bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DiscordStatus {
    Disabled = 0,
    WaitingForDiscord = 1,
    Connected = 2,
}

impl DiscordStatus {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::WaitingForDiscord,
            2 => Self::Connected,
            _ => Self::Disabled,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::WaitingForDiscord => "Waiting for Discord Desktop...",
            Self::Connected => "Connected to Discord",
        }
    }
}

/// Snapshot of `[discord]` settings consumed by the background IPC thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordRpcConfig {
    pub enabled: bool,
    pub app_title: String,
    pub large_image: String,
    pub large_text: String,
    /// `0` = App Name, `1` = State, `2` = Details (default: `2` so member list shows `app_title`).
    pub status_display_type: u8,
}

impl Default for DiscordRpcConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            app_title: DEFAULT_APP_TITLE.to_owned(),
            large_image: DEFAULT_LARGE_IMAGE.to_owned(),
            large_text: DEFAULT_APP_TITLE.to_owned(),
            status_display_type: 2,
        }
    }
}

impl DiscordRpcConfig {
    pub fn from_menyoo(cfg: &MenyooConfig) -> Self {
        Self {
            enabled: cfg.discord_rpc_enabled,
            app_title: if cfg.discord_app_title.trim().is_empty() {
                DEFAULT_APP_TITLE.to_owned()
            } else {
                cfg.discord_app_title.trim().to_owned()
            },
            large_image: cfg.discord_large_image.trim().to_owned(),
            large_text: cfg.discord_large_text.trim().to_owned(),
            status_display_type: cfg.discord_status_display_type.min(2),
        }
    }
}

/// Lock-free snapshot of live gameplay + Co-Op state used to build Rich Presence text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GamePresenceSnapshot {
    pub player_spawned: bool,
    pub in_vehicle: bool,
    pub freecam_active: bool,
    pub spooner_active: bool,
    pub coop_mode: u8,
    pub coop_joined: bool,
    pub coop_server_name: String,
    pub coop_players: u8,
    pub coop_max_players: u8,
}

/// Rendered Rich Presence fields ready for JSON serialization and change detection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresencePayload {
    pub details: String,
    pub state: String,
    pub status_display_type: u8,
    pub start_timestamp: u64,
    pub large_image: String,
    pub large_text: String,
    pub party_size: Option<(u8, u8)>,
}

struct SharedState {
    cfg: DiscordRpcConfig,
    revision: u64,
    shutdown: bool,
}

struct DiscordRuntime {
    state: Mutex<SharedState>,
    wake: Condvar,
    worker_started: AtomicBool,
    worker_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

static DISCORD_RT: OnceLock<DiscordRuntime> = OnceLock::new();
static DISCORD_STATUS: AtomicU8 = AtomicU8::new(DiscordStatus::Disabled as u8);
static SESSION_START_UNIX: OnceLock<u64> = OnceLock::new();

fn runtime() -> &'static DiscordRuntime {
    DISCORD_RT.get_or_init(|| DiscordRuntime {
        state: Mutex::new(SharedState {
            cfg: DiscordRpcConfig::default(),
            revision: 0,
            shutdown: false,
        }),
        wake: Condvar::new(),
        worker_started: AtomicBool::new(false),
        worker_handle: Mutex::new(None),
    })
}

fn session_start_unix() -> u64 {
    *SESSION_START_UNIX.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    })
}

#[inline]
fn set_status(st: DiscordStatus) {
    DISCORD_STATUS.store(st as u8, Ordering::Relaxed);
}

/// Returns the current Discord Rich Presence connection status (lock-free).
#[inline]
pub fn status() -> DiscordStatus {
    DiscordStatus::from_u8(DISCORD_STATUS.load(Ordering::Relaxed))
}

/// Human-readable status string shown in the Settings menu description bar.
#[inline]
pub fn status_label() -> &'static str {
    status().label()
}

/// Synchronizes `[discord]` settings from `MenyooConfig` and lazily starts the background
/// IPC worker thread when enabled.
pub fn sync_config(cfg: &MenyooConfig) {
    let next = DiscordRpcConfig::from_menyoo(cfg);
    let _ = session_start_unix();

    // Never connect to the developer's live Discord Desktop client during unit tests.
    if cfg!(test) {
        set_status(if next.enabled {
            DiscordStatus::WaitingForDiscord
        } else {
            DiscordStatus::Disabled
        });
        return;
    }

    let rt = runtime();
    let should_spawn = {
        let mut guard = rt.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.shutdown {
            return;
        }
        if !next.enabled {
            set_status(DiscordStatus::Disabled);
        }
        let changed = guard.cfg != next;
        let spawn_needed = next.enabled;
        if changed {
            guard.cfg = next;
            guard.revision = guard.revision.wrapping_add(1);
            rt.wake.notify_all();
        }
        spawn_needed
    };

    if should_spawn && !rt.worker_started.swap(true, Ordering::AcqRel) {
        match std::thread::Builder::new()
            .name("gottwoapples-discord-rpc".into())
            .spawn(worker_loop)
        {
            Ok(handle) => {
                let mut slot = rt.worker_handle.lock().unwrap_or_else(|e| e.into_inner());
                *slot = Some(handle);
            }
            Err(_) => {
                rt.worker_started.store(false, Ordering::Release);
            }
        }
    }
}

/// Gracefully clears Discord Rich Presence and stops the background IPC thread.
pub fn shutdown() {
    let Some(rt) = DISCORD_RT.get() else {
        set_status(DiscordStatus::Disabled);
        return;
    };
    {
        let mut guard = rt.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.shutdown = true;
        guard.revision = guard.revision.wrapping_add(1);
        rt.wake.notify_all();
    }
    set_status(DiscordStatus::Disabled);
    // Avoid blocking DLL_PROCESS_DETACH forever; only join if handle is present.
    if let Ok(mut slot) = rt.worker_handle.try_lock()
        && let Some(handle) = slot.take()
    {
        let _ = handle.join();
    }
}

/// Captures live gameplay & Co-Op telemetry using only lock-free atomics and `coop::status()`.
fn capture_game_snapshot() -> GamePresenceSnapshot {
    let mask = hook::active_loop_mask();
    let mask_ex = hook::active_loop_mask_ex();
    let freecam_active = (mask & hook::LOOP_FREECAM_NOCLIP) != 0
        || (mask_ex & hook::LOOP_EX_DETACHED_CAM) != 0;
    let spooner_active = (mask & hook::LOOP_SPOONER_MODE) != 0;
    let player_spawned = BRIDGE.player_spawned.load(Ordering::Relaxed);
    let in_vehicle = BRIDGE.player_in_vehicle.load(Ordering::Relaxed);

    let (coop_mode, coop_joined, coop_server_name, coop_players, coop_max_players) =
        if coop::is_active() {
            let st = coop::status();
            (
                st.mode,
                st.joined,
                st.server_name,
                st.server_players.max(st.peer_count.saturating_add(1).min(255) as u8),
                st.server_max_players.max(8),
            )
        } else {
            (coop::COOP_MODE_OFF, false, String::new(), 0, 0)
        };

    GamePresenceSnapshot {
        player_spawned,
        in_vehicle,
        freecam_active,
        spooner_active,
        coop_mode,
        coop_joined,
        coop_server_name,
        coop_players,
        coop_max_players,
    }
}

/// Truncates a Rich Presence text field to Discord's 128-byte/char limit cleanly.
fn clamp_rpc_text(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= 128 {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(125).collect();
    while out.ends_with(' ') {
        out.pop();
    }
    out.push_str("...");
    out
}

/// Derives the Rich Presence display fields from config and live gameplay telemetry.
pub fn derive_presence(
    cfg: &DiscordRpcConfig,
    snap: &GamePresenceSnapshot,
    started_unix_secs: u64,
) -> PresencePayload {
    let activity_phrase = if snap.freecam_active {
        "Flying in FreeCam"
    } else if snap.spooner_active {
        "Building in Object Spooner"
    } else if snap.in_vehicle {
        "Cruising in a Vehicle"
    } else if snap.player_spawned {
        "Exploring on Foot"
    } else {
        "In Menus"
    };

    let (coop_label, party_size) = match snap.coop_mode {
        coop::COOP_MODE_HOST => {
            let cur = snap.coop_players.max(1);
            let max = snap.coop_max_players.max(cur).max(2);
            ("Hosting Co-Op".to_owned(), Some((cur, max)))
        }
        coop::COOP_MODE_CLIENT => {
            let cur = snap.coop_players.max(1);
            let max = snap.coop_max_players.max(cur).max(2);
            let label = if snap.coop_joined && !snap.coop_server_name.trim().is_empty() {
                format!("Co-Op: {}", snap.coop_server_name.trim())
            } else {
                "In Co-Op".to_owned()
            };
            (label, Some((cur, max)))
        }
        _ => ("Solo Session".to_owned(), None),
    };

    let title = if cfg.app_title.trim().is_empty() {
        DEFAULT_APP_TITLE
    } else {
        cfg.app_title.trim()
    };

    // `status_display_type == 2` (`Details`) tells Discord to display `details` in the
    // member list ("Playing Claude Theft Auto") while `state` shows the live gameplay status!
    let (details, state) = if cfg.status_display_type == 2 {
        let combined_state = if snap.coop_mode != coop::COOP_MODE_OFF {
            format!("{coop_label} - {activity_phrase}")
        } else {
            format!("{activity_phrase} - {coop_label}")
        };
        (clamp_rpc_text(title), clamp_rpc_text(&combined_state))
    } else {
        (clamp_rpc_text(activity_phrase), clamp_rpc_text(&coop_label))
    };

    let large_text = if cfg.large_text.trim().is_empty() {
        clamp_rpc_text(title)
    } else {
        clamp_rpc_text(&cfg.large_text)
    };

    PresencePayload {
        details,
        state,
        status_display_type: cfg.status_display_type.min(2),
        start_timestamp: started_unix_secs,
        large_image: clamp_rpc_text(&cfg.large_image),
        large_text,
        party_size,
    }
}

/// Escapes a Rust string safely for embedding inside a JSON string literal.
pub fn escape_json_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Encodes a Discord IPC binary frame: `[opcode: u32 LE][len: u32 LE][UTF-8 JSON]`.
pub fn encode_frame(opcode: u32, payload: &str) -> Vec<u8> {
    let bytes = payload.as_bytes();
    let mut buf = Vec::with_capacity(8 + bytes.len());
    buf.extend_from_slice(&opcode.to_le_bytes());
    buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    buf.extend_from_slice(bytes);
    buf
}

/// Decodes an 8-byte Discord IPC frame header, rejecting oversized lengths.
pub fn decode_frame_header(header: [u8; 8]) -> Option<(u32, usize)> {
    let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return None;
    }
    Some((opcode, len))
}

/// Builds the Discord IPC `HANDSHAKE` JSON payload.
pub fn build_handshake_json(client_id: &str) -> String {
    format!(r#"{{"v":1,"client_id":"{}"}}"#, escape_json_str(client_id))
}

/// Builds the Discord IPC `SET_ACTIVITY` JSON payload.
pub fn build_set_activity_json(pid: u32, nonce: u64, p: &PresencePayload) -> String {
    let mut act = format!(
        r#"{{"type":0,"status_display_type":{},"details":"{}","state":"{}""#,
        p.status_display_type,
        escape_json_str(&p.details),
        escape_json_str(&p.state),
    );
    if p.start_timestamp > 0 {
        use std::fmt::Write as _;
        let _ = write!(act, r#","timestamps":{{"start":{}}}"#, p.start_timestamp);
    }
    if !p.large_image.is_empty() {
        use std::fmt::Write as _;
        let _ = write!(
            act,
            r#","assets":{{"large_image":"{}","large_text":"{}"}}"#,
            escape_json_str(&p.large_image),
            escape_json_str(&p.large_text),
        );
    }
    if let Some((cur, max)) = p.party_size {
        let cur = cur.max(1);
        let max = max.max(cur);
        use std::fmt::Write as _;
        let _ = write!(
            act,
            r#","party":{{"id":"gottwoapples-coop-party","size":[{},{}]}}"#,
            cur, max
        );
    }
    act.push('}');

    format!(
        r#"{{"cmd":"SET_ACTIVITY","args":{{"pid":{},"activity":{}}},"nonce":"gottwoapples-{}"}}"#,
        pid, act, nonce
    )
}

/// Builds the Discord IPC `SET_ACTIVITY` clear payload (`"activity": null`).
pub fn build_clear_activity_json(pid: u32, nonce: u64) -> String {
    format!(
        r#"{{"cmd":"SET_ACTIVITY","args":{{"pid":{},"activity":null}},"nonce":"gottwoapples-{}"}}"#,
        pid, nonce
    )
}

#[cfg(windows)]
mod pipe {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::os::windows::io::AsRawHandle;

    unsafe extern "system" {
        fn PeekNamedPipe(
            hNamedPipe: *mut core::ffi::c_void,
            lpBuffer: *mut core::ffi::c_void,
            nBufferSize: u32,
            lpBytesRead: *mut u32,
            lpTotalBytesAvail: *mut u32,
            lpBytesLeftThisMessage: *mut u32,
        ) -> i32;
    }

    pub struct DiscordIpcClient {
        pipe: File,
        nonce: u64,
    }

    impl DiscordIpcClient {
        /// Probes `\\.\pipe\discord-ipc-0` .. `discord-ipc-9` and completes the `HANDSHAKE`.
        pub fn connect(client_id: &str) -> io::Result<Self> {
            let mut last_err = io::Error::new(io::ErrorKind::NotFound, "Discord IPC pipe not found");
            for slot in 0..10u8 {
                let path = format!(r"\\.\pipe\discord-ipc-{slot}");
                match OpenOptions::new().read(true).write(true).open(&path) {
                    Ok(pipe) => {
                        let mut client = Self { pipe, nonce: 0 };
                        match client.handshake(client_id) {
                            Ok(()) => return Ok(client),
                            Err(e) => last_err = e,
                        }
                    }
                    Err(e) => last_err = e,
                }
            }
            Err(last_err)
        }

        fn handshake(&mut self, client_id: &str) -> io::Result<()> {
            let payload = build_handshake_json(client_id);
            self.write_frame(OP_HANDSHAKE, &payload)?;
            let (op, body) = self.read_frame_timeout(IPC_READ_TIMEOUT)?;
            if op == OP_CLOSE {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    format!("Discord rejected handshake: {body}"),
                ));
            }
            if op != OP_FRAME {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Unexpected Discord handshake opcode {op}"),
                ));
            }
            Ok(())
        }

        pub fn set_activity(&mut self, presence: &PresencePayload) -> io::Result<()> {
            self.nonce = self.nonce.wrapping_add(1);
            let json = build_set_activity_json(std::process::id(), self.nonce, presence);
            self.write_frame(OP_FRAME, &json)?;
            // Drain immediate reply if Discord sends one promptly; tolerate deferred ack.
            let _ = self.poll_incoming(Duration::from_millis(250))?;
            Ok(())
        }

        pub fn clear_and_close(mut self) {
            self.nonce = self.nonce.wrapping_add(1);
            let clear = build_clear_activity_json(std::process::id(), self.nonce);
            let _ = self.write_frame(OP_FRAME, &clear);
            let _ = self.write_frame(OP_CLOSE, "{}");
        }

        /// Checks pipe health and drains any queued Discord frames (`PING` → `PONG`, `CLOSE` → Err).
        pub fn poll_incoming(&mut self, wait: Duration) -> io::Result<bool> {
            let deadline = Instant::now() + wait;
            loop {
                let avail = self.bytes_available()?;
                if avail >= 8 {
                    let (op, body) = self.read_frame_timeout(IPC_READ_TIMEOUT)?;
                    match op {
                        OP_PING => {
                            let _ = self.write_frame(OP_PONG, &body);
                        }
                        OP_CLOSE => {
                            return Err(io::Error::new(
                                io::ErrorKind::ConnectionReset,
                                "Discord closed IPC pipe",
                            ));
                        }
                        _ => {}
                    }
                    return Ok(true);
                }
                if Instant::now() >= deadline {
                    return Ok(false);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }

        fn write_frame(&mut self, opcode: u32, payload: &str) -> io::Result<()> {
            let frame = encode_frame(opcode, payload);
            self.pipe.write_all(&frame)?;
            self.pipe.flush()
        }

        fn bytes_available(&self) -> io::Result<u32> {
            let mut avail = 0u32;
            // SAFETY: valid open named pipe handle owned by `self.pipe`.
            let ok = unsafe {
                PeekNamedPipe(
                    self.pipe.as_raw_handle(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut avail,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(avail)
        }

        fn read_frame_timeout(&mut self, timeout: Duration) -> io::Result<(u32, String)> {
            let deadline = Instant::now() + timeout;
            while self.bytes_available()? < 8 {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Timed out waiting for Discord IPC header",
                    ));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            let mut hdr = [0u8; 8];
            self.pipe.read_exact(&mut hdr)?;
            let Some((op, len)) = decode_frame_header(hdr) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Oversized Discord IPC frame",
                ));
            };
            let mut body = vec![0u8; len];
            let mut read_so_far = 0usize;
            while read_so_far < len {
                let avail = self.bytes_available()? as usize;
                if avail == 0 {
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "Timed out reading Discord IPC body",
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(15));
                    continue;
                }
                let want = (len - read_so_far).min(avail);
                let n = self.pipe.read(&mut body[read_so_far..read_so_far + want])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Discord IPC pipe closed mid-frame",
                    ));
                }
                read_so_far += n;
            }
            Ok((op, String::from_utf8_lossy(&body).into_owned()))
        }
    }
}

fn worker_loop() {
    let rt = runtime();
    let started_unix = session_start_unix();

    #[cfg(windows)]
    let mut client: Option<pipe::DiscordIpcClient> = None;
    let mut last_sent: Option<PresencePayload> = None;
    let mut last_send_time: Option<Instant> = None;
    let mut next_connect_attempt: Option<Instant> = None;

    loop {
        let (cfg, shutdown_req) = {
            let guard = rt.state.lock().unwrap_or_else(|e| e.into_inner());
            (guard.cfg.clone(), guard.shutdown)
        };

        if shutdown_req {
            #[cfg(windows)]
            if let Some(c) = client.take() {
                c.clear_and_close();
            }
            set_status(DiscordStatus::Disabled);
            return;
        }

        if !cfg.enabled {
            #[cfg(windows)]
            if let Some(c) = client.take() {
                c.clear_and_close();
            }
            last_sent = None;
            last_send_time = None;
            next_connect_attempt = None;
            set_status(DiscordStatus::Disabled);

            // Sleep until config changes or shutdown is signalled.
            let mut guard = rt.state.lock().unwrap_or_else(|e| e.into_inner());
            while !guard.shutdown && !guard.cfg.enabled {
                guard = rt.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            continue;
        }

        #[cfg(windows)]
        {
            if client.is_none() {
                let due = next_connect_attempt.is_none_or(|t| Instant::now() >= t);
                if due {
                    match pipe::DiscordIpcClient::connect(DISCORD_CLIENT_ID) {
                        Ok(c) => {
                            crate::larp_hold::log(&format!(
                                "Discord RPC: connected (client_id={DISCORD_CLIENT_ID})"
                            ));
                            client = Some(c);
                            last_sent = None;
                            last_send_time = None;
                            next_connect_attempt = None;
                            set_status(DiscordStatus::Connected);
                        }
                        Err(_) => {
                            set_status(DiscordStatus::WaitingForDiscord);
                            next_connect_attempt = Some(Instant::now() + RECONNECT_BACKOFF);
                        }
                    }
                } else {
                    set_status(DiscordStatus::WaitingForDiscord);
                }
            }

            if let Some(c) = client.as_mut() {
                // Keep pipe alive & detect Discord restarts immediately.
                if c.poll_incoming(Duration::from_millis(0)).is_err() {
                    crate::larp_hold::log("Discord RPC: connection closed, will retry");
                    client = None;
                    last_sent = None;
                    last_send_time = None;
                    set_status(DiscordStatus::WaitingForDiscord);
                    next_connect_attempt = Some(Instant::now() + RECONNECT_BACKOFF);
                } else {
                    let snap = capture_game_snapshot();
                    let next_payload = derive_presence(&cfg, &snap, started_unix);
                    let changed = last_sent.as_ref() != Some(&next_payload);
                    let rate_ok = last_send_time
                        .is_none_or(|t| t.elapsed() >= MIN_UPDATE_INTERVAL);
                    if changed && rate_ok {
                        match c.set_activity(&next_payload) {
                            Ok(()) => {
                                last_sent = Some(next_payload);
                                last_send_time = Some(Instant::now());
                                set_status(DiscordStatus::Connected);
                            }
                            Err(_) => {
                                crate::larp_hold::log("Discord RPC: send failed, reconnecting");
                                client = None;
                                last_sent = None;
                                last_send_time = None;
                                set_status(DiscordStatus::WaitingForDiscord);
                                next_connect_attempt = Some(Instant::now() + RECONNECT_BACKOFF);
                            }
                        }
                    }
                }
            }
        }

        // Wait up to WORKER_POLL_INTERVAL (or wake immediately on config change / shutdown).
        let guard = rt.state.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.shutdown {
            let _ = rt
                .wake
                .wait_timeout(guard, WORKER_POLL_INTERVAL)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_frame_encode_and_header_decode_roundtrip() {
        assert_eq!(DISCORD_CLIENT_ID, "529694726111232021");
        let payload = build_handshake_json(DISCORD_CLIENT_ID);
        assert_eq!(payload, r#"{"v":1,"client_id":"529694726111232021"}"#);

        let frame = encode_frame(OP_HANDSHAKE, &payload);
        assert_eq!(frame.len(), 8 + payload.len());
        let hdr: [u8; 8] = frame[..8].try_into().unwrap();
        assert_eq!(decode_frame_header(hdr), Some((OP_HANDSHAKE, payload.len())));
        assert_eq!(&frame[8..], payload.as_bytes());

        // Reject absurdly large frame lengths cleanly.
        let mut bogus = [0u8; 8];
        bogus[..4].copy_from_slice(&OP_FRAME.to_le_bytes());
        bogus[4..].copy_from_slice(&(1024u32 * 1024).to_le_bytes());
        assert_eq!(decode_frame_header(bogus), None);
    }

    #[test]
    fn json_escaping_handles_quotes_backslashes_and_controls() {
        assert_eq!(
            escape_json_str("Claude \"VI\" \\ Path\nLine2\t\x01"),
            r#"Claude \"VI\" \\ Path\nLine2\t\u0001"#
        );
    }

    #[test]
    fn derive_presence_covers_solo_activities_and_coop_party() {
        let cfg = DiscordRpcConfig {
            enabled: true,
            app_title: "Claude Theft Auto".into(),
            large_image: "cta_cover".into(),
            large_text: "Claude Theft Auto".into(),
            status_display_type: 2,
        };

        // 1. Solo driving (default status_display_type = 2 -> Details shows "Claude Theft Auto")
        let driving = derive_presence(
            &cfg,
            &GamePresenceSnapshot {
                player_spawned: true,
                in_vehicle: true,
                ..Default::default()
            },
            1_700_000_000,
        );
        assert_eq!(driving.details, "Claude Theft Auto");
        assert_eq!(driving.state, "Cruising in a Vehicle - Solo Session");
        assert_eq!(driving.party_size, None);
        assert_eq!(driving.status_display_type, 2);

        // 2. FreeCam overrides vehicle/on-foot
        let freecam = derive_presence(
            &cfg,
            &GamePresenceSnapshot {
                player_spawned: true,
                in_vehicle: true,
                freecam_active: true,
                ..Default::default()
            },
            1_700_000_000,
        );
        assert_eq!(freecam.state, "Flying in FreeCam - Solo Session");

        // 3. Co-Op host attaches party counter
        let coop_host = derive_presence(
            &cfg,
            &GamePresenceSnapshot {
                player_spawned: true,
                coop_mode: coop::COOP_MODE_HOST,
                coop_joined: true,
                coop_players: 3,
                coop_max_players: 8,
                ..Default::default()
            },
            1_700_000_000,
        );
        assert_eq!(coop_host.details, "Claude Theft Auto");
        assert_eq!(coop_host.state, "Hosting Co-Op - Exploring on Foot");
        assert_eq!(coop_host.party_size, Some((3, 8)));

        let json = build_set_activity_json(4242, 7, &coop_host);
        assert!(json.contains(r#""cmd":"SET_ACTIVITY""#));
        assert!(json.contains(r#""pid":4242"#));
        assert!(json.contains(r#""status_display_type":2"#));
        assert!(json.contains(r#""details":"Claude Theft Auto""#));
        assert!(json.contains(r#""state":"Hosting Co-Op - Exploring on Foot""#));
        assert!(json.contains(r#""large_image":"cta_cover""#));
        assert!(json.contains(r#""large_text":"Claude Theft Auto""#));
        assert!(json.contains(r#""start":1700000000"#));
        assert!(json.contains(r#""size":[3,8]"#));
        assert!(json.contains(r#""nonce":"gottwoapples-7""#));

        // 4. Clear activity payload
        let clear = build_clear_activity_json(4242, 8);
        assert_eq!(
            clear,
            r#"{"cmd":"SET_ACTIVITY","args":{"pid":4242,"activity":null},"nonce":"gottwoapples-8"}"#
        );
    }

    #[test]
    fn derive_presence_supports_app_name_display_mode() {
        let cfg = DiscordRpcConfig {
            enabled: true,
            app_title: "Claude Theft Auto".into(),
            large_image: "https://example.com/cover.jpg".into(),
            large_text: String::new(),
            status_display_type: 0,
        };
        let p = derive_presence(
            &cfg,
            &GamePresenceSnapshot {
                player_spawned: true,
                spooner_active: true,
                ..Default::default()
            },
            0,
        );
        assert_eq!(p.details, "Building in Object Spooner");
        assert_eq!(p.state, "Solo Session");
        assert_eq!(p.large_image, "https://example.com/cover.jpg");
        assert_eq!(p.large_text, "Claude Theft Auto");
    }
}
