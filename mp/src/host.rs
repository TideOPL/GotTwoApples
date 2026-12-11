// SPDX-License-Identifier: GPL-3.0-or-later
//! In-process `gottwoapples-mp-server` hosting manager, `cloudflared.exe` path lookup,
//! public-server heartbeat scheduling/worker, and Host page status formatting.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use gottwoapples_mp_proto::{MP_VERSION, PROTO_VERSION};
use gottwoapples_mp_server::{
    Config as ServerConfig, LogLevel, Logger as ServerLogger, ServerHandle, TunnelStatus,
    UpnpStatus, local_addresses, start as start_mp_server, tunnel::CLOUDFLARED_BIN_NAME,
};

use crate::config::MpConfig;
use crate::logger::LogHandle;
use crate::master::{
    HeartbeatParams, HeartbeatRequest, build_heartbeat_request, delete_heartbeat,
    generate_server_identity, send_heartbeat,
};
use crate::paths::MpPaths;

/// Default note displayed on the Host page when Cloudflare Tunnel is turned off.
pub const DIRECT_HOST_NOTE: &str =
    "Friends need your public IP and an open port (UPnP attempted)";

/// Periodic heartbeat cadence (30 seconds).
pub const HEARTBEAT_INTERVAL_MS: u64 = 30_000;
/// Minimum allowed gap between consecutive heartbeats (11 seconds; master rejects < 10 s).
pub const HEARTBEAT_MIN_GAP_MS: u64 = 11_000;

/// Resolves `cloudflared.exe` in canonical MP order:
/// 1. `<data dir>\cloudflared.exe` (e.g. `<LarpRoot>\mods\GotTwoApplesMP\cloudflared.exe`)
/// 2. `<LarpRoot>\bin\GotTwoApples\cloudflared.exe`
///
/// Returns `None` if neither file exists on disk (allowing `mp-server` to check its own fallback
/// paths or report `TunnelStatus::MissingBinary`).
pub fn resolve_cloudflared_path(paths: &MpPaths) -> Option<PathBuf> {
    let in_data = paths.data_dir.join(CLOUDFLARED_BIN_NAME);
    if in_data.is_file() {
        return Some(in_data);
    }
    if let Some(root) = &paths.larp_root {
        let in_bin = root
            .join("bin")
            .join("GotTwoApples")
            .join(CLOUDFLARED_BIN_NAME);
        if in_bin.is_file() {
            return Some(in_bin);
        }
    }
    None
}

/// Live server-browser listing status for the active hosted session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ListingStatus {
    /// Public listing is off or has not sent a heartbeat yet.
    #[default]
    Off,
    /// Latest heartbeat succeeded; session is listed in the public server browser.
    Listed,
    /// Latest heartbeat failed with a short human-readable reason.
    Failed(String),
}

impl ListingStatus {
    /// Short line rendered on the Host page (`None` when Public is off or pending).
    pub fn host_page_line(&self) -> Option<String> {
        match self {
            Self::Off => None,
            Self::Listed => Some("Listed in server browser".to_owned()),
            Self::Failed(reason) => Some(format!("Listing failed: {reason}")),
        }
    }
}

// ---------------------------------------------------------------------------
// Pure Heartbeat Scheduler (injectable clock & transport, deterministic tests)
// ---------------------------------------------------------------------------

/// Injectable monotonic millisecond clock for deterministic heartbeat scheduling.
pub trait HeartbeatClock {
    fn now_ms(&self) -> u64;
}

/// Monotonic wall-clock implementation backed by [`Instant`].
pub struct MonotonicClock {
    origin: Instant,
}

impl MonotonicClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

impl HeartbeatClock for MonotonicClock {
    fn now_ms(&self) -> u64 {
        self.origin.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
    }
}

/// Transport abstraction for sending and deleting master heartbeats.
pub trait HeartbeatTransport {
    fn send_heartbeat(&mut self, master_url: &str, req: &HeartbeatRequest) -> Result<(), String>;
    fn delete_heartbeat(
        &mut self,
        master_url: &str,
        server_id: &str,
        secret: &str,
    ) -> Result<(), String>;
}

/// Live WinHTTP transport calling [`crate::master`].
pub struct WinHttpHeartbeatTransport;

impl HeartbeatTransport for WinHttpHeartbeatTransport {
    fn send_heartbeat(&mut self, master_url: &str, req: &HeartbeatRequest) -> Result<(), String> {
        send_heartbeat(master_url, req).map(|_| ())
    }

    fn delete_heartbeat(
        &mut self,
        master_url: &str,
        server_id: &str,
        secret: &str,
    ) -> Result<(), String> {
        delete_heartbeat(master_url, server_id, secret)
    }
}

/// Snapshot of live hosting parameters fed into [`HeartbeatDriver`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeartbeatInput {
    pub hosting: bool,
    pub public: bool,
    pub master_url: String,
    pub server_id: String,
    pub secret: String,
    pub player_name: String,
    pub players: u16,
    pub max_players: u16,
    pub port: u16,
    pub uses_tunnel: bool,
    pub tunnel_url: Option<String>,
}

/// Deterministic heartbeat scheduler enforcing:
/// - only sends while `hosting && public`,
/// - waits until tunnel is Ready when `uses_tunnel == true`,
/// - sends every 30 s, and soon after player count changes (never < 11 s apart),
/// - sends `DELETE /v1/heartbeat/{id}` when hosting stops or Public turns off,
/// - logs each distinct failure kind once and never panics or aborts hosting.
pub struct HeartbeatDriver<C, T> {
    clock: C,
    transport: T,
    registered: Option<(String, String, String)>,
    last_sent_ms: Option<u64>,
    last_sent_players: Option<u16>,
    last_logged_error: Option<String>,
    last_logged_delete_error: Option<String>,
    status: ListingStatus,
}

impl<C: HeartbeatClock, T: HeartbeatTransport> HeartbeatDriver<C, T> {
    pub fn new(clock: C, transport: T) -> Self {
        Self {
            clock,
            transport,
            registered: None,
            last_sent_ms: None,
            last_sent_players: None,
            last_logged_error: None,
            last_logged_delete_error: None,
            status: ListingStatus::Off,
        }
    }

    pub fn clock(&self) -> &C {
        &self.clock
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn status(&self) -> &ListingStatus {
        &self.status
    }

    /// Evaluates one step of the heartbeat state machine, returning the resulting [`ListingStatus`]
    /// and any optional log message `(is_error, message)` (deduplicated per failure kind).
    pub fn step(&mut self, input: &HeartbeatInput) -> (ListingStatus, Option<(bool, String)>) {
        if !input.hosting || !input.public {
            let log = self.unlist_if_registered();
            self.last_sent_ms = None;
            self.last_sent_players = None;
            self.last_logged_error = None;
            self.status = ListingStatus::Off;
            return (self.status.clone(), log);
        }

        // Wait until tunnel is Ready before sending the first heartbeat.
        if input.uses_tunnel && input.tunnel_url.is_none() {
            return (self.status.clone(), None);
        }

        let now = self.clock.now_ms();
        let should_send = match self.last_sent_ms {
            None => true,
            Some(last_ms) => {
                let elapsed = now.saturating_sub(last_ms);
                let players_changed = self.last_sent_players != Some(input.players);
                elapsed >= HEARTBEAT_INTERVAL_MS
                    || (players_changed && elapsed >= HEARTBEAT_MIN_GAP_MS)
            }
        };

        if !should_send {
            return (self.status.clone(), None);
        }

        let req = match build_heartbeat_request(HeartbeatParams {
            server_id: &input.server_id,
            secret: &input.secret,
            player_name: &input.player_name,
            players: input.players,
            max_players: input.max_players,
            mp_version: MP_VERSION,
            proto_version: u32::from(PROTO_VERSION),
            uses_tunnel: input.uses_tunnel,
            tunnel_url: input.tunnel_url.as_deref(),
            server_port: input.port,
        }) {
            Ok(r) => r,
            Err(err) => {
                let log = self.record_error_once(&err);
                self.status = ListingStatus::Failed(err);
                self.last_sent_ms = Some(now);
                return (self.status.clone(), log);
            }
        };

        self.last_sent_ms = Some(now);
        self.last_sent_players = Some(input.players);

        match self.transport.send_heartbeat(&input.master_url, &req) {
            Ok(()) => {
                let newly_listed = !matches!(self.status, ListingStatus::Listed);
                self.registered = Some((
                    input.master_url.clone(),
                    input.server_id.clone(),
                    input.secret.clone(),
                ));
                self.last_logged_error = None;
                self.status = ListingStatus::Listed;
                let log = newly_listed
                    .then(|| (false, "Listed hosted session in public server browser".to_owned()));
                (self.status.clone(), log)
            }
            Err(err) => {
                let log = self.record_error_once(&err);
                self.status = ListingStatus::Failed(err);
                (self.status.clone(), log)
            }
        }
    }

    /// Computes how many milliseconds the background worker should sleep before the next scheduled
    /// heartbeat check (`None` = wait indefinitely for state change).
    pub fn next_wait_ms(&self, input: &HeartbeatInput) -> Option<u64> {
        if !input.hosting || !input.public {
            return None;
        }
        if input.uses_tunnel && input.tunnel_url.is_none() {
            return None;
        }
        let Some(last_ms) = self.last_sent_ms else {
            return Some(0);
        };
        let now = self.clock.now_ms();
        let elapsed = now.saturating_sub(last_ms);
        let target = if self.last_sent_players != Some(input.players) {
            HEARTBEAT_MIN_GAP_MS
        } else {
            HEARTBEAT_INTERVAL_MS
        };
        Some(target.saturating_sub(elapsed))
    }

    fn unlist_if_registered(&mut self) -> Option<(bool, String)> {
        let (url, id, secret) = self.registered.take()?;
        match self.transport.delete_heartbeat(&url, &id, &secret) {
            Ok(()) => {
                self.last_logged_delete_error = None;
                Some((false, "Removed hosted session from public server browser".to_owned()))
            }
            Err(err) => {
                if self.last_logged_delete_error.as_deref() != Some(err.as_str()) {
                    self.last_logged_delete_error = Some(err.clone());
                    Some((true, format!("Server browser unlist failed: {err}")))
                } else {
                    None
                }
            }
        }
    }

    fn record_error_once(&mut self, err: &str) -> Option<(bool, String)> {
        if self.last_logged_error.as_deref() != Some(err) {
            self.last_logged_error = Some(err.to_owned());
            Some((true, format!("Server browser listing failed: {err}")))
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Background Heartbeat Worker (off the game thread and off the 125 Hz UI loop)
// ---------------------------------------------------------------------------

struct HeartbeatShared {
    input: HeartbeatInput,
    status: ListingStatus,
    stop: bool,
}

struct HeartbeatWorker {
    state: Arc<(Mutex<HeartbeatShared>, Condvar)>,
    last_public: bool,
    last_master_url: String,
    last_player_name: String,
    last_players: u16,
    last_tunnel_url: Option<String>,
}

impl HeartbeatWorker {
    fn spawn(initial: HeartbeatInput, logger: Option<LogHandle>) -> Self {
        let last_public = initial.public;
        let last_master_url = initial.master_url.clone();
        let last_player_name = initial.player_name.clone();
        let last_players = initial.players;
        let last_tunnel_url = initial.tunnel_url.clone();

        let state = Arc::new((
            Mutex::new(HeartbeatShared {
                input: initial,
                status: ListingStatus::Off,
                stop: false,
            }),
            Condvar::new(),
        ));

        let bg = Arc::clone(&state);
        let _ = std::thread::Builder::new()
            .name("mp-master-hb".into())
            .spawn(move || run_heartbeat_worker(bg, logger));

        Self {
            state,
            last_public,
            last_master_url,
            last_player_name,
            last_players,
            last_tunnel_url,
        }
    }

    fn update(
        &mut self,
        public: bool,
        master_url: &str,
        player_name: &str,
        players: u16,
        tunnel_url: Option<String>,
    ) {
        if self.last_public == public
            && self.last_master_url == master_url
            && self.last_player_name == player_name
            && self.last_players == players
            && self.last_tunnel_url == tunnel_url
        {
            return;
        }
        self.last_public = public;
        self.last_master_url = master_url.to_owned();
        self.last_player_name = player_name.to_owned();
        self.last_players = players;
        self.last_tunnel_url = tunnel_url.clone();

        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.input.public = public;
        guard.input.master_url = self.last_master_url.clone();
        guard.input.player_name = self.last_player_name.clone();
        guard.input.players = players;
        guard.input.tunnel_url = tunnel_url;
        if !public {
            guard.status = ListingStatus::Off;
        }
        cvar.notify_one();
    }

    fn status(&self) -> ListingStatus {
        let (lock, _) = &*self.state;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .status
            .clone()
    }

    /// Signals the background worker to send `DELETE` (if registered) and exit, without ever
    /// blocking the caller thread.
    fn stop_in_background(self) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.input.hosting = false;
        guard.stop = true;
        guard.status = ListingStatus::Off;
        cvar.notify_one();
    }
}

fn run_heartbeat_worker(
    state: Arc<(Mutex<HeartbeatShared>, Condvar)>,
    logger: Option<LogHandle>,
) {
    let (lock, cvar) = &*state;
    let mut driver = HeartbeatDriver::new(MonotonicClock::new(), WinHttpHeartbeatTransport);

    loop {
        let (snapshot, stopping) = {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if guard.stop {
                    break (guard.input.clone(), true);
                }
                match driver.next_wait_ms(&guard.input) {
                    Some(0) => break (guard.input.clone(), false),
                    Some(wait_ms) => {
                        let (g, _) = cvar
                            .wait_timeout(guard, Duration::from_millis(wait_ms.max(1)))
                            .unwrap_or_else(|e| e.into_inner());
                        guard = g;
                    }
                    None => {
                        // Also check if public just turned off while we still have a registration.
                        if driver.registered.is_some() && !guard.input.public {
                            break (guard.input.clone(), false);
                        }
                        guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        };

        let (status, log_entry) = driver.step(&snapshot);
        if let (Some(log), Some((is_err, msg))) = (&logger, log_entry) {
            if is_err {
                log.warn(msg);
            } else {
                log.info(msg);
            }
        }

        {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.stop && guard.input.public {
                guard.status = status;
            } else {
                guard.status = ListingStatus::Off;
            }
        }

        if stopping {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// Host Status Snapshot & HostManager
// ---------------------------------------------------------------------------

/// Snapshot of the in-process server's hosting status for the Host menu page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostStatusSnapshot {
    pub active: bool,
    pub use_tunnel: bool,
    pub port: u16,
    /// Human-readable status line shown on the Host page.
    pub status_line: String,
    /// Secondary network / UPnP / tunnel guidance note.
    pub note_line: String,
    /// Value copied to the clipboard when "Copy Link" is triggered (`None` while tunnel is starting).
    pub share_link: Option<String>,
    /// Server browser listing status (`"Listed in server browser"` / `"Listing failed: ..."` / `None`).
    pub browser_line: Option<String>,
}

impl HostStatusSnapshot {
    /// Status shown on the Host page while not hosting.
    pub fn idle(use_tunnel: bool) -> Self {
        Self {
            active: false,
            use_tunnel,
            port: 0,
            status_line: "Not hosting".to_owned(),
            note_line: if use_tunnel {
                "Cloudflare Tunnel on (public IP hidden)".to_owned()
            } else {
                DIRECT_HOST_NOTE.to_owned()
            },
            share_link: None,
            browser_line: None,
        }
    }

    /// Status shown on the Host page if starting the in-process server failed.
    pub fn error(use_tunnel: bool, err: impl Into<String>) -> Self {
        Self {
            active: false,
            use_tunnel,
            port: 0,
            status_line: err.into(),
            note_line: if use_tunnel {
                "Cloudflare Tunnel on (public IP hidden)".to_owned()
            } else {
                DIRECT_HOST_NOTE.to_owned()
            },
            share_link: None,
            browser_line: None,
        }
    }
}

/// Owns the running in-process [`ServerHandle`], optional public heartbeat worker, and formats
/// live Host page status.
pub struct HostManager {
    handle: Option<ServerHandle>,
    use_tunnel: bool,
    lan_display: String,
    heartbeat: Option<HeartbeatWorker>,
}

impl HostManager {
    pub fn new() -> Self {
        Self {
            handle: None,
            use_tunnel: false,
            lan_display: String::new(),
            heartbeat: None,
        }
    }

    /// Returns `true` if an in-process `mp-server` is currently running.
    #[inline]
    pub fn is_hosting(&self) -> bool {
        self.handle.is_some()
    }

    /// Bound UDP port of the active in-process server, if hosting.
    pub fn bound_port(&self) -> Option<u16> {
        self.handle.as_ref().map(ServerHandle::port)
    }

    /// Starts `mp-server` in-process using `config` and `paths`, returning the bound UDP port that
    /// the local client should connect to on `127.0.0.1:<port>`.
    pub fn start(
        &mut self,
        config: &MpConfig,
        paths: &MpPaths,
        logger: Option<LogHandle>,
    ) -> Result<u16, String> {
        self.stop();

        let cloudflared_path = resolve_cloudflared_path(paths);
        let server_logger = match logger.clone() {
            Some(log) => ServerLogger::with_callback(move |level, msg| match level {
                LogLevel::Error => log.error(format!("[server] {msg}")),
                LogLevel::Warn => log.warn(format!("[server] {msg}")),
                LogLevel::Info => log.info(format!("[server] {msg}")),
                LogLevel::Debug => {}
            }),
            None => ServerLogger::new(),
        };

        let server_cfg = ServerConfig {
            name: format!("{}'s game", config.player_name),
            host_name: Some(config.player_name.clone()),
            port: config.server_port,
            max_players: config.max_players,
            public: config.public,
            tunnel: config.use_tunnel,
            upnp: !config.use_tunnel,
            cloudflared_path,
            data_dir: Some(paths.data_dir.clone()),
            logger: server_logger,
            ..ServerConfig::default()
        };

        let handle = start_mp_server(server_cfg).map_err(|e| {
            format!(
                "Could not host on UDP port {}: {e}",
                config.server_port
            )
        })?;
        let port = handle.port();
        let lan_display = format_lan_endpoint(local_addresses(), port);
        let info = handle.info();

        if let Some(ref log) = logger {
            if config.use_tunnel {
                log.important(format!(
                    "In-process mp-server started on 127.0.0.1:{port} (max {}, Cloudflare Tunnel starting)",
                    config.max_players
                ));
            } else {
                log.important(format!(
                    "In-process mp-server started on {lan_display} (max {}, UPnP attempted)",
                    config.max_players
                ));
            }
        }

        // Fresh random 128-bit server_id and >=16-char secret for every hosting session.
        // Never log `secret`.
        let (server_id, secret) = generate_server_identity();
        let hb_input = HeartbeatInput {
            hosting: true,
            public: config.public,
            master_url: config.master_url.clone(),
            server_id,
            secret,
            player_name: config.player_name.clone(),
            players: u16::from(info.players),
            max_players: u16::from(info.max_players),
            port,
            uses_tunnel: config.use_tunnel,
            tunnel_url: info.tunnel_url,
        };
        let worker = HeartbeatWorker::spawn(hb_input, logger);

        self.handle = Some(handle);
        self.use_tunnel = config.use_tunnel;
        self.lan_display = lan_display;
        self.heartbeat = Some(worker);
        Ok(port)
    }

    /// Pushes live `config.public` / `master_url` / `player_name` and server snapshot (`players`,
    /// Ready `tunnel_url`) into the background heartbeat worker without blocking.
    pub fn sync_heartbeat(&mut self, config: &MpConfig) {
        let (Some(handle), Some(worker)) = (&self.handle, &mut self.heartbeat) else {
            return;
        };
        let info = handle.info();
        worker.update(
            config.public,
            &config.master_url,
            &config.player_name,
            u16::from(info.players),
            info.tunnel_url,
        );
    }

    /// Cleanly stops the in-process server (disconnects clients, kills `cloudflared`, closes WS/UDP,
    /// removes any UPnP mapping) and signals the heartbeat worker to unlist in the background.
    pub fn stop(&mut self) {
        if let Some(hb) = self.heartbeat.take() {
            hb.stop_in_background();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.stop();
        }
        self.lan_display.clear();
    }

    /// Kicks a connected player from the in-process server by `player_id` with an optional reason.
    /// Returns `false` when no in-process server is active.
    pub fn kick_player(&self, player_id: u16, reason: Option<String>) -> bool {
        let Some(handle) = &self.handle else {
            return false;
        };
        handle.kick(player_id, reason);
        true
    }

    /// Queries the current Host page status snapshot without blocking.
    pub fn status_snapshot(&self, configured_use_tunnel: bool) -> HostStatusSnapshot {
        let Some(handle) = &self.handle else {
            return HostStatusSnapshot::idle(configured_use_tunnel);
        };
        let port = handle.port();
        let browser_line = self
            .heartbeat
            .as_ref()
            .and_then(|hb| hb.status().host_page_line());
        if self.use_tunnel {
            match handle.tunnel_status() {
                TunnelStatus::Starting | TunnelStatus::Off => HostStatusSnapshot {
                    active: true,
                    use_tunnel: true,
                    port,
                    status_line: "Starting tunnel...".to_owned(),
                    note_line: "Waiting for Cloudflare Tunnel URL (public IP hidden)".to_owned(),
                    share_link: None,
                    browser_line,
                },
                TunnelStatus::Ready(url) => HostStatusSnapshot {
                    active: true,
                    use_tunnel: true,
                    port,
                    status_line: format!("Hosting \u{00B7} share link: {url}"),
                    note_line: "Public IP hidden via Cloudflare Tunnel".to_owned(),
                    share_link: Some(url),
                    browser_line,
                },
                TunnelStatus::MissingBinary => HostStatusSnapshot {
                    active: true,
                    use_tunnel: true,
                    port,
                    status_line: format!(
                        "Tunnel unavailable: {CLOUDFLARED_BIN_NAME} not found"
                    ),
                    note_line: format!("Hosting locally on {}", self.lan_display),
                    share_link: Some(self.lan_display.clone()),
                    browser_line,
                },
                TunnelStatus::Failed(why) => HostStatusSnapshot {
                    active: true,
                    use_tunnel: true,
                    port,
                    status_line: format!("Tunnel failed: {why}"),
                    note_line: format!("Hosting locally on {}", self.lan_display),
                    share_link: Some(self.lan_display.clone()),
                    browser_line,
                },
            }
        } else {
            let upnp = handle.upnp_status();
            let (note_line, share_link) = match upnp {
                UpnpStatus::Mapped(pub_addr) => (
                    format!("UPnP mapped {pub_addr} ({DIRECT_HOST_NOTE})"),
                    Some(pub_addr.to_string()),
                ),
                _ => (DIRECT_HOST_NOTE.to_owned(), Some(self.lan_display.clone())),
            };
            HostStatusSnapshot {
                active: true,
                use_tunnel: false,
                port,
                status_line: format!("Hosting on {}", self.lan_display),
                note_line,
                share_link,
                browser_line,
            }
        }
    }
}

impl Drop for HostManager {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Default for HostManager {
    fn default() -> Self {
        Self::new()
    }
}

fn format_lan_endpoint(addrs: (Option<IpAddr>, Option<IpAddr>), port: u16) -> String {
    match addrs {
        (Some(v4), _) => format!("{v4}:{port}"),
        (None, Some(v6)) => format!("[{v6}]:{port}"),
        (None, None) => format!("127.0.0.1:{port}"),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use tempfile::tempdir;

    #[derive(Clone)]
    struct FakeClock {
        now_ms: Rc<Cell<u64>>,
    }

    impl FakeClock {
        fn new(start_ms: u64) -> Self {
            Self {
                now_ms: Rc::new(Cell::new(start_ms)),
            }
        }

        fn advance_ms(&self, delta: u64) {
            self.now_ms.set(self.now_ms.get() + delta);
        }
    }

    impl HeartbeatClock for FakeClock {
        fn now_ms(&self) -> u64 {
            self.now_ms.get()
        }
    }

    #[derive(Default)]
    struct RecordingTransport {
        heartbeats: Vec<(String, HeartbeatRequest)>,
        deletes: Vec<(String, String, String)>,
        next_hb_err: Option<String>,
    }

    impl HeartbeatTransport for RecordingTransport {
        fn send_heartbeat(
            &mut self,
            master_url: &str,
            req: &HeartbeatRequest,
        ) -> Result<(), String> {
            if let Some(err) = self.next_hb_err.clone() {
                return Err(err);
            }
            self.heartbeats.push((master_url.to_owned(), req.clone()));
            Ok(())
        }

        fn delete_heartbeat(
            &mut self,
            master_url: &str,
            server_id: &str,
            secret: &str,
        ) -> Result<(), String> {
            self.deletes
                .push((master_url.to_owned(), server_id.to_owned(), secret.to_owned()));
            Ok(())
        }
    }

    fn sample_input() -> HeartbeatInput {
        HeartbeatInput {
            hosting: true,
            public: true,
            master_url: "https://servers.hykits.club".into(),
            server_id: "0123456789abcdef0123456789abcdef".into(),
            secret: "secret-token-123456".into(),
            player_name: "Tide".into(),
            players: 1,
            max_players: 8,
            port: 27460,
            uses_tunnel: false,
            tunnel_url: None,
        }
    }

    #[test]
    fn heartbeat_scheduler_interval_min_gap_tunnel_wait_and_stop_delete() {
        let clock = FakeClock::new(1_000);
        let mut driver = HeartbeatDriver::new(clock.clone(), RecordingTransport::default());

        // 1. Tunnel enabled but not ready yet -> must NOT send.
        let mut input = sample_input();
        input.uses_tunnel = true;
        input.tunnel_url = None;
        let (st, _) = driver.step(&input);
        assert_eq!(st, ListingStatus::Off);
        assert!(driver.transport().heartbeats.is_empty());
        assert_eq!(driver.next_wait_ms(&input), None);

        // 2. Tunnel becomes Ready -> sends immediately with tunnel URL.
        input.tunnel_url = Some("https://ready-apple.trycloudflare.com".into());
        let (st, log) = driver.step(&input);
        assert_eq!(st, ListingStatus::Listed);
        assert_eq!(st.host_page_line().as_deref(), Some("Listed in server browser"));
        assert!(log.is_some());
        assert_eq!(driver.transport().heartbeats.len(), 1);
        assert_eq!(
            driver.transport().heartbeats[0].1.address.as_deref(),
            Some("https://ready-apple.trycloudflare.com")
        );
        assert_eq!(driver.transport().heartbeats[0].1.port, None);

        // 3. Player count changes at +5 s -> suppressed by 11 s minimum gap.
        clock.advance_ms(5_000);
        input.players = 3;
        let _ = driver.step(&input);
        assert_eq!(driver.transport().heartbeats.len(), 1);
        assert_eq!(driver.next_wait_ms(&input), Some(6_000));

        // 4. At +10.999 s -> still suppressed.
        clock.advance_ms(5_999);
        let _ = driver.step(&input);
        assert_eq!(driver.transport().heartbeats.len(), 1);

        // 5. At +11.000 s -> sends updated player count!
        clock.advance_ms(1);
        let _ = driver.step(&input);
        assert_eq!(driver.transport().heartbeats.len(), 2);
        assert_eq!(driver.transport().heartbeats[1].1.players, 3);

        // 6. No player change -> waits full 30 s interval.
        clock.advance_ms(29_999);
        let _ = driver.step(&input);
        assert_eq!(driver.transport().heartbeats.len(), 2);
        assert_eq!(driver.next_wait_ms(&input), Some(1));

        clock.advance_ms(1);
        let _ = driver.step(&input);
        assert_eq!(driver.transport().heartbeats.len(), 3);

        // 7. Turning Public off live sends DELETE with X-Server-Secret and clears Host line.
        input.public = false;
        let (st, _) = driver.step(&input);
        assert_eq!(st, ListingStatus::Off);
        assert_eq!(st.host_page_line(), None);
        assert_eq!(driver.transport().deletes.len(), 1);
        assert_eq!(
            driver.transport().deletes[0],
            (
                "https://servers.hykits.club".into(),
                "0123456789abcdef0123456789abcdef".into(),
                "secret-token-123456".into()
            )
        );

        // 8. Turning Public back on while still hosting re-registers immediately.
        input.public = true;
        let (st, _) = driver.step(&input);
        assert_eq!(st, ListingStatus::Listed);
        assert_eq!(driver.transport().heartbeats.len(), 4);

        // 9. Stopping hosting sends DELETE again.
        input.hosting = false;
        let (st, _) = driver.step(&input);
        assert_eq!(st, ListingStatus::Off);
        assert_eq!(driver.transport().deletes.len(), 2);
    }

    #[test]
    fn heartbeat_failures_log_once_per_kind_and_never_leak_secret() {
        let clock = FakeClock::new(0);
        let mut transport = RecordingTransport::default();
        transport.next_hb_err = Some("timed out".into());
        let mut driver = HeartbeatDriver::new(clock.clone(), transport);
        let input = sample_input();

        let (st1, log1) = driver.step(&input);
        assert_eq!(st1, ListingStatus::Failed("timed out".into()));
        assert_eq!(
            st1.host_page_line().as_deref(),
            Some("Listing failed: timed out")
        );
        let (_, msg1) = log1.expect("first error must log");
        assert!(!msg1.contains(&input.secret), "secret must never be logged");

        // Same error kind 30 s later -> does NOT spam log again.
        clock.advance_ms(HEARTBEAT_INTERVAL_MS);
        let (st2, log2) = driver.step(&input);
        assert_eq!(st2, ListingStatus::Failed("timed out".into()));
        assert!(log2.is_none(), "duplicate error kind must not re-log");

        // Different error kind 30 s later -> logs once for the new kind.
        driver.transport.next_hb_err = Some("cannot connect".into());
        clock.advance_ms(HEARTBEAT_INTERVAL_MS);
        let (st3, log3) = driver.step(&input);
        assert_eq!(st3, ListingStatus::Failed("cannot connect".into()));
        assert!(log3.is_some());

        // Recovery clears failure state and marks Listed.
        driver.transport.next_hb_err = None;
        clock.advance_ms(HEARTBEAT_INTERVAL_MS);
        let (st4, _) = driver.step(&input);
        assert_eq!(st4, ListingStatus::Listed);
    }

    #[test]
    fn resolves_cloudflared_from_data_dir_then_larp_bin() {
        let dir = tempdir().expect("tempdir");
        let larp_root = dir.path().join("LarpCity");
        let dll_path = larp_root.join("mods").join("GotTwoApplesMP.dll");
        let paths = MpPaths::from_dll_path_with_larp_root(dll_path, Some(larp_root.clone()));

        assert_eq!(resolve_cloudflared_path(&paths), None);

        // Fallback location: <LarpRoot>\bin\GotTwoApples\cloudflared.exe
        let bin_cfd = larp_root
            .join("bin")
            .join("GotTwoApples")
            .join(CLOUDFLARED_BIN_NAME);
        std::fs::create_dir_all(bin_cfd.parent().unwrap()).unwrap();
        std::fs::write(&bin_cfd, b"bin").unwrap();
        assert_eq!(resolve_cloudflared_path(&paths), Some(bin_cfd));

        // Primary location takes priority: <data dir>\cloudflared.exe
        let data_cfd = paths.data_dir.join(CLOUDFLARED_BIN_NAME);
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        std::fs::write(&data_cfd, b"data").unwrap();
        assert_eq!(resolve_cloudflared_path(&paths), Some(data_cfd));
    }

    #[test]
    fn idle_snapshot_shows_direct_host_note_when_tunnel_off() {
        let idle = HostStatusSnapshot::idle(false);
        assert!(!idle.active);
        assert!(idle.note_line.contains("public IP"));
        assert!(idle.note_line.contains("UPnP"));
        assert!(idle.share_link.is_none());
        assert!(idle.browser_line.is_none());
    }
}
