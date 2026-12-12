// SPDX-License-Identifier: GPL-3.0-or-later
//! GotTwoApples MP v3 session server library (`gottwoapples_mp_server`).
//!
//! Usable both **in-process** (started on its own background threads by the MP DLL via [`start`])
//! and as a **standalone executable** (`gottwoapples-mp-server`).
//!
//! # Architecture
//! - [`Server`] (`server.rs`) is the pure protocol v3 state machine with immediate relay of
//!   `PlayerState` and `VehicleState`, per-client `ReliableChannel`, RTT/roster broadcasts,
//!   unconnected `INFO` queries, and the [`EntityRegistry`] seam.
//! - [`start`] spawns the dedicated UDP reader threads, optional loopback RFC 6455 WebSocket
//!   bridge ([`ws::WsHub`]), optional `cloudflared` tunnel supervisor ([`tunnel::TunnelRunner`]),
//!   optional UPnP port mapper ([`upnp::PortMapper`]), and the non-blocking session loop,
//!   returning a [`ServerHandle`].

pub mod config;
pub mod heartbeat;
pub mod intake;
pub mod logging;
pub mod registry;
#[cfg(windows)]
mod rio;
pub mod server;
pub mod session_events;
pub mod tunnel;
pub mod upnp;
pub mod ws;

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gottwoapples_mp_proto::MAX_PACKET_SIZE;

pub use config::{
    Config, DEFAULT_MAX_PLAYERS, DEFAULT_MAX_POSE_SENDERS_PER_RECIPIENT, DEFAULT_PORT,
    DEFAULT_TIMEOUT_SECS, DistanceCuller, PoseRelayTier, PoseRelayTiers, RelayFilter,
    RelayFilterSlot, StateRelayTier, StateRelayTiers,
};
pub use intake::{BurstCoalescer, PacketIntake};
pub use logging::{LogCallback, LogLevel, Logger};
pub use registry::{EntityRegistry, LeaveTransferOutcome, TrackedEntity};
pub use server::{Client, Datagram, Server, ServerInfo};
pub use session_events::{
    RosterAssembler, RosterEntry, SessionEvent, decode_session_event, encode_player_joined,
    encode_player_left, encode_roster_events,
};
pub use tunnel::{TunnelOptions, TunnelState, TunnelStatus};
pub use upnp::{UpnpState, UpnpStatus};

/// Maintenance tick cadence for reliable resends, timeouts, pings, and 1 Hz roster broadcasts.
/// Incoming `PlayerState` and `VehicleState` packets are NEVER held for this interval.
const MAINTENANCE_TICK: Duration = Duration::from_millis(20);
/// Minimum datagram size accepted on the wire (enough for `peek_version` on legacy/invalid packets).
const MIN_WIRE_BYTES: usize = 5;
/// UDP socket read timeout so reader threads notice shutdown promptly.
const UDP_READ_TIMEOUT: Duration = Duration::from_millis(50);
/// Maximum datagrams drained per socket in a single non-blocking burst.
const MAX_BURST_RECV: usize = 256;
/// Target OS UDP send/receive buffer size (4 MB) to absorb 64-player bursts without blocking.
#[cfg(windows)]
const UDP_SOCKET_BUF_BYTES: i32 = 4 * 1024 * 1024;

#[cfg(windows)]
pub(crate) fn tune_udp_socket(sock: &UdpSocket) {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawSocket;
    const SOL_SOCKET: i32 = 0xFFFF;
    const SO_SNDBUF: i32 = 0x1001;
    const SO_RCVBUF: i32 = 0x1002;
    const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
        fn WSAIoctl(
            s: usize,
            dw_io_control_code: u32,
            lpv_in_buffer: *const c_void,
            cb_in_buffer: u32,
            lpv_out_buffer: *mut c_void,
            cb_out_buffer: u32,
            lpcb_bytes_returned: *mut u32,
            lp_overlapped: *mut c_void,
            lp_completion_routine: *mut c_void,
        ) -> i32;
    }
    let raw = sock.as_raw_socket() as usize;
    let buf_sz = UDP_SOCKET_BUF_BYTES;
    let disable_connreset: i32 = 0;
    let mut bytes_ret: u32 = 0;
    unsafe {
        let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, (&buf_sz as *const i32).cast(), 4);
        let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, (&buf_sz as *const i32).cast(), 4);
        let _ = WSAIoctl(
            raw,
            SIO_UDP_CONNRESET,
            (&disable_connreset as *const i32).cast(),
            4,
            std::ptr::null_mut(),
            0,
            &mut bytes_ret,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
}

#[cfg(not(windows))]
fn tune_udp_socket(_sock: &UdpSocket) {}

#[cfg(windows)]
fn wait_udp_readable(socks: &Sockets, timeout: Duration) {
    use std::os::windows::io::AsRawSocket;
    #[repr(C)]
    struct FdSet {
        fd_count: u32,
        fd_array: [usize; 64],
    }
    #[repr(C)]
    struct Timeval {
        tv_sec: i32,
        tv_usec: i32,
    }
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn select(
            nfds: i32,
            readfds: *mut FdSet,
            writefds: *mut FdSet,
            exceptfds: *mut FdSet,
            timeout: *const Timeval,
        ) -> i32;
    }
    let mut fds = FdSet { fd_count: 0, fd_array: [0; 64] };
    if let Some(ref s) = socks.v4 {
        fds.fd_array[fds.fd_count as usize] = s.as_raw_socket() as usize;
        fds.fd_count += 1;
    }
    if let Some(ref s) = socks.v6 {
        fds.fd_array[fds.fd_count as usize] = s.as_raw_socket() as usize;
        fds.fd_count += 1;
    }
    if fds.fd_count == 0 {
        std::thread::sleep(timeout);
        return;
    }
    let tv = Timeval {
        tv_sec: timeout.as_secs().min(i32::MAX as u64) as i32,
        tv_usec: timeout.subsec_micros() as i32,
    };
    unsafe {
        let _ = select(0, &mut fds, std::ptr::null_mut(), std::ptr::null_mut(), &tv);
    }
}

/// Internal control messages sent from [`ServerHandle`] to the server thread.
enum Control {
    KickId {
        player_id: u16,
        reason: Option<String>,
    },
    KickName {
        name: String,
        reason: Option<String>,
    },
    /// Grant (`op == true`) or remove operator rights; `target` is a player id or name.
    SetOp {
        target: String,
        op: bool,
    },
    Stop,
}

struct Sockets {
    // Declared BEFORE `v4` so Rust drops RIO handles/buffers before closing the socket.
    #[cfg(windows)]
    rio_v4: Option<rio::RioUdp>,
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
}

impl Sockets {
    fn bind(port: u16, use_rio: bool) -> io::Result<(Self, u16)> {
        // Bind IPv6 first: on Linux dual-stack sockets also serve IPv4, so a follow-up IPv4 bind
        // on the same port may return EADDRINUSE, which is expected and safe.
        let v6 = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, port)).ok();
        let p = v6
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map_or(port, |a| a.port());
        #[cfg(windows)]
        let (v4, rio_v4) = if use_rio {
            match rio::bind_rio_ipv4(p) {
                Ok((s, r)) => (Some(s), r),
                Err(e) if v6.is_none() => return Err(e),
                Err(_) => (None, None),
            }
        } else {
            match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, p)) {
                Ok(s) => (Some(s), None),
                Err(e) if v6.is_none() => return Err(e),
                Err(_) => (None, None),
            }
        };
        #[cfg(not(windows))]
        let v4 = {
            let _ = use_rio;
            match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, p)) {
                Ok(s) => Some(s),
                Err(e) if v6.is_none() => return Err(e),
                Err(_) => None,
            }
        };
        let p = v4
            .as_ref()
            .or(v6.as_ref())
            .and_then(|s| s.local_addr().ok())
            .map_or(p, |a| a.port());
        if let Some(ref s) = v4 {
            tune_udp_socket(s);
        }
        if let Some(ref s) = v6 {
            tune_udp_socket(s);
        }
        Ok((
            Self {
                #[cfg(windows)]
                rio_v4,
                v4,
                v6,
            },
            p,
        ))
    }

    #[inline]
    fn send_bytes(&mut self, addr: SocketAddr, bytes: &[u8]) {
        #[cfg(windows)]
        if let SocketAddr::V4(v4_addr) = addr
            && let Some(ref mut rio) = self.rio_v4
        {
            let _ = rio.enqueue_tx(v4_addr, bytes);
            return;
        }
        let sock = match addr {
            SocketAddr::V4(_) => self.v4.as_ref().or(self.v6.as_ref()),
            SocketAddr::V6(_) => self.v6.as_ref(),
        };
        if let Some(s) = sock {
            let _ = s.send_to(bytes, addr);
        }
    }

    #[inline]
    fn flush(&mut self) {
        #[cfg(windows)]
        if let Some(ref mut rio) = self.rio_v4 {
            rio.flush_tx();
        }
    }
}

/// Handle to a running GotTwoApples MP v3 server hosted on its own background threads.
///
/// Safe to hold in the MP DLL across frames (`tunnel_status()`, `info()`, `roster()` are cheap
/// snapshot reads). Calling [`ServerHandle::stop`] (or dropping the handle) cleanly disconnects
/// players, kills `cloudflared`, closes the WebSocket bridge and UDP sockets, and removes any
/// UPnP port mapping.
pub struct ServerHandle {
    port: u16,
    ws_port: Option<u16>,
    v4: bool,
    v6: bool,
    ctrl_tx: Sender<Control>,
    intake: Arc<PacketIntake>,
    stop: Arc<AtomicBool>,
    tunnel: TunnelState,
    upnp: UpnpState,
    info_snapshot: Arc<Mutex<ServerInfo>>,
    roster_snapshot: Arc<Mutex<Vec<RosterEntry>>>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

/// Starts a GotTwoApples MP v3 server on its own background threads and returns a [`ServerHandle`].
///
/// UDP socket binding happens synchronously before returning so port-in-use errors are surfaced
/// immediately to the caller.
pub fn start(cfg: Config) -> io::Result<ServerHandle> {
    let use_rio = !(cfg.tunnel || cfg.ws_bridge);
    let (socks, port) = Sockets::bind(cfg.port, use_rio)?;
    let (v4, v6) = (socks.v4.is_some(), socks.v6.is_some());
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<Control>();
    let (ws_tx, ws_rx) = mpsc::channel::<Option<u16>>();
    let stop = Arc::new(AtomicBool::new(false));
    let intake = Arc::new(PacketIntake::new());

    let tunnel = TunnelState::new(if cfg.tunnel {
        TunnelStatus::Starting
    } else {
        TunnelStatus::Off
    });
    let upnp = UpnpState::new(if !cfg.tunnel && cfg.upnp && v4 {
        UpnpStatus::Mapping
    } else {
        UpnpStatus::Off
    });

    let initial_info = ServerInfo {
        name: cfg.name.clone(),
        host_name: cfg.host_name.clone().unwrap_or_default(),
        players: 0,
        max_players: cfg.max_players,
        mp_version: gottwoapples_mp_proto::MP_VERSION.to_owned(),
        proto_version: gottwoapples_mp_proto::PROTO_VERSION,
        public: cfg.public,
        uses_tunnel: cfg.tunnel,
        port,
        ws_port: None,
        tunnel_url: None,
    };
    let info_snapshot = Arc::new(Mutex::new(initial_info));
    let roster_snapshot = Arc::new(Mutex::new(Vec::new()));

    let thread = {
        let stop = stop.clone();
        let intake = intake.clone();
        let tunnel = tunnel.clone();
        let upnp = upnp.clone();
        let info_snapshot = info_snapshot.clone();
        let roster_snapshot = roster_snapshot.clone();
        std::thread::Builder::new()
            .name("g2a-mp-server".into())
            .spawn(move || {
                serve(
                    cfg,
                    socks,
                    port,
                    ctrl_rx,
                    intake,
                    stop,
                    tunnel,
                    upnp,
                    info_snapshot,
                    roster_snapshot,
                    Some(ws_tx),
                )
            })?
    };

    let ws_port = ws_rx.recv_timeout(Duration::from_secs(2)).ok().flatten();
    if let Ok(mut info) = info_snapshot.lock() {
        info.ws_port = ws_port;
    }

    Ok(ServerHandle {
        port,
        ws_port,
        v4,
        v6,
        ctrl_tx,
        intake,
        stop,
        tunnel,
        upnp,
        info_snapshot,
        roster_snapshot,
        thread: Some(thread),
    })
}

impl ServerHandle {
    /// Bound UDP port (the configured port, or the OS-assigned port when `cfg.port == 0`).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Bound loopback WebSocket bridge port (`127.0.0.1:<port>`) when tunnel or WS bridge mode is active.
    pub fn ws_port(&self) -> Option<u16> {
        self.ws_port
    }

    /// Whether IPv4 and IPv6 UDP sockets are bound.
    pub fn listening(&self) -> (bool, bool) {
        (self.v4, self.v6)
    }

    /// Current Cloudflare Tunnel status. Safe to poll every frame from the game DLL.
    pub fn tunnel_status(&self) -> TunnelStatus {
        self.tunnel.get()
    }

    /// Active Cloudflare Tunnel URL (`https://<sub >.trycloudflare.com`), once ready.
    pub fn tunnel_url(&self) -> Option<String> {
        self.tunnel.url()
    }

    /// Current optional UPnP port-mapping status.
    pub fn upnp_status(&self) -> UpnpStatus {
        self.upnp.get()
    }

    /// Live snapshot of public server info (`name`, `host_name`, `players`, `max_players`,
    /// `mp_version`, `proto_version`, `uses_tunnel`, ports, tunnel URL).
    pub fn info(&self) -> ServerInfo {
        let mut snap = self
            .info_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        snap.tunnel_url = self.tunnel.url();
        snap
    }

    /// A cheap, thread-safe reader of [`ServerHandle::info`] for background threads
    /// (e.g. the server-list heartbeat). Keeps working until the handle is stopped.
    pub fn info_reader(&self) -> impl Fn() -> ServerInfo + Send + Sync + 'static {
        let snapshot = Arc::clone(&self.info_snapshot);
        let tunnel = self.tunnel.clone();
        move || {
            let mut snap = snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
            snap.tunnel_url = tunnel.url();
            snap
        }
    }

    /// Live snapshot of connected players (`player_id`, `name`, `ping_ms`).
    pub fn roster(&self) -> Vec<RosterEntry> {
        self.roster_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Kicks a connected player by `player_id` with an optional human-readable reason.
    pub fn kick(&self, player_id: u16, reason: Option<String>) {
        let _ = self.ctrl_tx.send(Control::KickId { player_id, reason });
        self.intake.wake();
    }

    /// Grants (`op == true`) or removes operator rights by player id or case-insensitive name.
    /// The result is written to the server log.
    pub fn set_op(&self, target: impl Into<String>, op: bool) {
        let _ = self.ctrl_tx.send(Control::SetOp {
            target: target.into(),
            op,
        });
        self.intake.wake();
    }

    /// Kicks a connected player by case-insensitive display name.
    pub fn kick_by_name(&self, name: impl Into<String>, reason: Option<String>) {
        let _ = self
            .ctrl_tx
            .send(Control::KickName { name: name.into(), reason });
        self.intake.wake();
    }

    /// Returns `true` while the server loop thread is alive.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Cleanly stops the server: notifies connected clients, terminates `cloudflared`, closes the
    /// WebSocket bridge and UDP sockets, removes any UPnP mapping, and joins all worker threads.
    pub fn stop(mut self) -> io::Result<()> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> io::Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.ctrl_tx.send(Control::Stop);
        self.intake.wake();
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(r)) => r,
            Some(Err(_)) => Err(io::Error::other("mp-server thread panicked")),
            None => Ok(()),
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[allow(clippy::too_many_arguments)]
fn serve(
    cfg: Config,
    mut socks: Sockets,
    port: u16,
    ctrl_rx: Receiver<Control>,
    intake: Arc<PacketIntake>,
    stop: Arc<AtomicBool>,
    tunnel: TunnelState,
    upnp: UpnpState,
    info_snapshot: Arc<Mutex<ServerInfo>>,
    roster_snapshot: Arc<Mutex<Vec<RosterEntry>>>,
    ws_port_out: Option<Sender<Option<u16>>>,
) -> io::Result<()> {
    let logger = cfg.logger.clone();
    logger.info(format!(
        "GotTwoApples MP v{} server \"{}\" listening on UDP port {port} (max {} players).",
        gottwoapples_mp_proto::PROTO_VERSION,
        cfg.name,
        cfg.max_players
    ));

    let mapper = if !cfg.tunnel && cfg.upnp && socks.v4.is_some() {
        let log_upnp = logger.clone();
        Some(upnp::PortMapper::start(
            port,
            upnp::MapperOptions::default(),
            upnp.clone(),
            move |line| log_upnp.info(line),
        ))
    } else {
        upnp.set(UpnpStatus::Off);
        None
    };

    let enable_ws = cfg.tunnel || cfg.ws_bridge;
    let (mut ws_hub, tunnel_runner) = if enable_ws {
        match ws::WsHub::start_on(cfg.ws_port, intake.clone(), stop.clone()) {
            Ok(hub) => {
                let ws_port = hub.port();
                if let Some(tx) = ws_port_out {
                    let _ = tx.send(Some(ws_port));
                }
                let runner = if cfg.tunnel {
                    let log_tun = logger.clone();
                    Some(tunnel::TunnelRunner::start(
                        ws_port,
                        TunnelOptions {
                            binary: cfg.cloudflared_path.clone(),
                            data_dir: cfg.data_dir.clone(),
                            token: cfg.tunnel_token.clone(),
                            custom_url: cfg.tunnel_url.clone(),
                            url_file: cfg.tunnel_url_file.clone(),
                        },
                        tunnel.clone(),
                        move |line| log_tun.info(line),
                    ))
                } else {
                    tunnel.set(TunnelStatus::Off);
                    None
                };
                (Some(hub), runner)
            }
            Err(e) => {
                if let Some(tx) = ws_port_out {
                    let _ = tx.send(None);
                }
                let st =
                    TunnelStatus::Failed(format!("could not start local WebSocket bridge: {e}"));
                logger.error(st.describe());
                tunnel.set(st);
                (None, None)
            }
        }
    } else {
        if let Some(tx) = ws_port_out {
            let _ = tx.send(None);
        }
        tunnel.set(TunnelStatus::Off);
        (None, None)
    };

    // When WebSocket bridge is off on Windows, drain non-blocking UDP sockets directly on the
    // server loop in bursts via `select()` + `BurstCoalescer` (zero reader-thread wakeup/mutex
    // overhead). When WS bridge is active (or on non-Windows), use the shared `PacketIntake`.
    #[cfg(windows)]
    let direct_udp = ws_hub.is_none();
    #[cfg(not(windows))]
    let direct_udp = false;

    let mut readers = Vec::new();
    if direct_udp {
        #[cfg(windows)]
        let has_rio_v4 = socks.rio_v4.is_some();
        #[cfg(not(windows))]
        let has_rio_v4 = false;
        if !has_rio_v4
            && let Some(ref s) = socks.v4
        {
            let _ = s.set_nonblocking(true);
        }
        if let Some(ref s) = socks.v6 {
            let _ = s.set_nonblocking(true);
        }
    } else {
        for s in [socks.v4.as_ref(), socks.v6.as_ref()].into_iter().flatten() {
            let s = s.try_clone()?;
            let _ = s.set_read_timeout(Some(UDP_READ_TIMEOUT));
            let intake_r = intake.clone();
            let stop_r = stop.clone();
            readers.push(
                std::thread::Builder::new()
                    .name("g2a-mp-udp-rx".into())
                    .spawn(move || {
                        let mut buf = [0u8; MAX_PACKET_SIZE + 1];
                        while !stop_r.load(Ordering::Relaxed) {
                            match s.recv_from(&mut buf) {
                                Ok((n, src)) if (MIN_WIRE_BYTES..=MAX_PACKET_SIZE).contains(&n) => {
                                    if !intake_r.push_slice(src, &buf[..n]) {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                    })?,
            );
        }
    }

    let ws_port_val = ws_hub.as_ref().map(ws::WsHub::port);
    let mut server = Server::new(cfg, Instant::now());
    server.set_transport_meta(port, ws_port_val, tunnel.url());

    let sync_snapshots = |server: &Server| {
        if let Ok(mut guard) = info_snapshot.lock() {
            *guard = server.info();
        }
        if let Ok(mut guard) = roster_snapshot.lock() {
            *guard = server.roster();
        }
    };
    let _ = server.take_snapshots_dirty();
    sync_snapshots(&server);

    let mut next_tick = Instant::now() + MAINTENANCE_TICK;
    let mut reliable_batch: Vec<(SocketAddr, Vec<u8>)> = Vec::with_capacity(64);
    let mut state_batch: Vec<(SocketAddr, Vec<u8>)> = Vec::with_capacity(256);
    let mut local_coalescer = BurstCoalescer::new();
    let mut rx_buf = [0u8; MAX_PACKET_SIZE + 1];
    let mut v6_active = false;
    let mut next_v6_poll = Instant::now();

    let send_slice = |addr: SocketAddr, bytes: &[u8], socks: &mut Sockets, ws_hub: Option<&ws::WsHub>| {
        if let Some(ws) = ws_hub
            && ws.send(addr, bytes)
        {
            return;
        }
        if !ws::WsHub::is_ws_addr(addr) {
            socks.send_bytes(addr, bytes);
        }
    };

    while !stop.load(Ordering::Relaxed) {
        let wait = next_tick
            .saturating_duration_since(Instant::now())
            .min(MAINTENANCE_TICK);

        if direct_udp {
            local_coalescer.recycle(&mut reliable_batch, &mut state_batch);
            let mut drain_sockets = |socks: &mut Sockets,
                                     coalescer: &mut BurstCoalescer,
                                     poll_v6: bool,
                                     v6_seen: &mut bool|
             -> usize {
                let mut got = 0usize;
                #[cfg(windows)]
                if let Some(ref mut rio) = socks.rio_v4 {
                    got += rio.drain_rx(coalescer, MAX_BURST_RECV);
                } else if let Some(ref s) = socks.v4 {
                    for _ in 0..MAX_BURST_RECV {
                        match s.recv_from(&mut rx_buf) {
                            Ok((n, src)) if (MIN_WIRE_BYTES..=MAX_PACKET_SIZE).contains(&n) => {
                                coalescer.push_slice(src, &rx_buf[..n]);
                                got += 1;
                            }
                            Ok(_) => {}
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(_) => break,
                        }
                    }
                }
                if poll_v6
                    && let Some(ref s) = socks.v6
                {
                    for _ in 0..MAX_BURST_RECV {
                        match s.recv_from(&mut rx_buf) {
                            Ok((n, src)) if (MIN_WIRE_BYTES..=MAX_PACKET_SIZE).contains(&n) => {
                                *v6_seen = true;
                                coalescer.push_slice(src, &rx_buf[..n]);
                                got += 1;
                            }
                            Ok(_) => {}
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(_) => break,
                        }
                    }
                }
                got
            };

            let now_poll = Instant::now();
            let poll_v6_now = v6_active || now_poll >= next_v6_poll;
            if poll_v6_now && !v6_active {
                next_v6_poll = now_poll + Duration::from_millis(5);
            }

            if drain_sockets(&mut socks, &mut local_coalescer, poll_v6_now, &mut v6_active) == 0 {
                // Commit any deferred RIO sends before sleeping so zero packets ever wait on idle.
                socks.flush();
                if !wait.is_zero() {
                    let sleep_cap = wait.min(Duration::from_millis(5));
                    #[cfg(not(windows))]
                    let _ = sleep_cap;
                    #[cfg(windows)]
                    if let Some(ref mut rio) = socks.rio_v4 {
                        rio.wait_rx(sleep_cap);
                    } else {
                        wait_udp_readable(&socks, sleep_cap);
                    }
                    let poll_v6_after = v6_active;
                    drain_sockets(&mut socks, &mut local_coalescer, poll_v6_after, &mut v6_active);
                }
            }
            local_coalescer.drain_into(&mut reliable_batch, &mut state_batch);
        } else {
            intake.wait_and_drain(&mut reliable_batch, &mut state_batch, wait);
        }

        if !reliable_batch.is_empty() || !state_batch.is_empty() {
            let now = Instant::now();
            // 1. Control & reliable packets first (never dropped; sync snapshots on join/leave/rename).
            for (src, bytes) in &reliable_batch {
                let out = server.on_datagram(*src, bytes, now);
                if server.take_snapshots_dirty() {
                    sync_snapshots(&server);
                }
                for d in &out {
                    send_slice(d.0, &d.1, &mut socks, ws_hub.as_ref());
                }
            }
            // 2. Coalesced latest-wins unreliable state/pose packets (zero-alloc scratch relay).
            for (src, bytes) in &state_batch {
                server.on_datagram_with(*src, bytes, now, |addr, out_bytes| {
                    send_slice(addr, out_bytes, &mut socks, ws_hub.as_ref());
                });
            }
            if !direct_udp || !reliable_batch.is_empty() {
                socks.flush();
            }
        }

        // Process control commands from ServerHandle.
        while let Ok(cmd) = ctrl_rx.try_recv() {
            let now = Instant::now();
            match cmd {
                Control::KickId { player_id, reason } => {
                    let out = server.kick(player_id, reason.as_deref(), now);
                    if server.take_snapshots_dirty() {
                        sync_snapshots(&server);
                    }
                    for d in &out {
                        send_slice(d.0, &d.1, &mut socks, ws_hub.as_ref());
                    }
                    socks.flush();
                }
                Control::KickName { name, reason } => {
                    let out = server.kick_by_name(&name, reason.as_deref(), now);
                    if server.take_snapshots_dirty() {
                        sync_snapshots(&server);
                    }
                    for d in &out {
                        send_slice(d.0, &d.1, &mut socks, ws_hub.as_ref());
                    }
                    socks.flush();
                }
                Control::SetOp { target, op } => {
                    let (out, msg) = match target.parse::<u16>() {
                        Ok(id) => server.set_op(id, op, now),
                        Err(_) => server.set_op_by_name(&target, op, now),
                    };
                    server.cfg.logger.info(msg);
                    for d in &out {
                        send_slice(d.0, &d.1, &mut socks, ws_hub.as_ref());
                    }
                    socks.flush();
                }
                Control::Stop => {
                    stop.store(true, Ordering::Relaxed);
                }
            }
        }

        let now = Instant::now();
        if now >= next_tick {
            next_tick += MAINTENANCE_TICK;
            if next_tick < now {
                next_tick = now + MAINTENANCE_TICK;
            }
            server.set_transport_meta(port, ws_port_val, tunnel.url());
            let out = server.tick(now);
            if server.take_snapshots_dirty() {
                sync_snapshots(&server);
            }
            for d in &out {
                send_slice(d.0, &d.1, &mut socks, ws_hub.as_ref());
            }
            socks.flush();
        }
    }

    // Notify remaining clients and tear down transports cleanly.
    for d in server.stop_all(Instant::now()) {
        send_slice(d.0, &d.1, &mut socks, ws_hub.as_ref());
    }
    socks.flush();
    let _ = server.take_snapshots_dirty();
    sync_snapshots(&server);
    stop.store(true, Ordering::Relaxed);
    intake.close();

    drop(tunnel_runner);
    if let Some(ref mut ws) = ws_hub {
        ws.shutdown();
    }
    drop(mapper);
    for r in readers {
        let _ = r.join();
    }

    logger.info("GotTwoApples MP server stopped.");
    Ok(())
}

/// Discovers this machine's outbound LAN IPv4 and global IPv6 addresses via the OS routing table
/// (no packets are transmitted).
pub fn local_addresses() -> (Option<IpAddr>, Option<IpAddr>) {
    let probe = |bind: SocketAddr, to: SocketAddr| {
        let s = UdpSocket::bind(bind).ok()?;
        s.connect(to).ok()?;
        s.local_addr()
            .ok()
            .map(|a| a.ip())
            .filter(|ip| !ip.is_unspecified() && !ip.is_loopback())
    };
    let v4 = probe((Ipv4Addr::UNSPECIFIED, 0).into(), "192.0.2.1:9".parse().unwrap());
    let v6 = probe(
        (Ipv6Addr::UNSPECIFIED, 0).into(),
        "[2001:db8::1]:9".parse().unwrap(),
    )
    .filter(|ip| matches!(ip, IpAddr::V6(a) if (a.segments()[0] & 0xE000) == 0x2000));
    (v4, v6)
}
