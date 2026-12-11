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
pub mod logging;
pub mod registry;
pub mod server;
pub mod session_events;
pub mod tunnel;
pub mod upnp;
pub mod ws;

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gottwoapples_mp_proto::MAX_PACKET_SIZE;

pub use config::{
    Config, DEFAULT_MAX_PLAYERS, DEFAULT_PORT, DEFAULT_TIMEOUT_SECS, DistanceCuller, PoseRelayTier,
    PoseRelayTiers, RelayFilter, RelayFilterSlot,
};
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

/// Internal control messages sent from [`ServerHandle`] to the server thread.
enum Control {
    KickId { player_id: u16, reason: Option<String> },
    KickName { name: String, reason: Option<String> },
    Stop,
}

struct Sockets {
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
}

impl Sockets {
    fn bind(port: u16) -> io::Result<(Self, u16)> {
        // Bind IPv6 first: on Linux dual-stack sockets also serve IPv4, so a follow-up IPv4 bind
        // on the same port may return EADDRINUSE, which is expected and safe.
        let v6 = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, port)).ok();
        let p = v6
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map_or(port, |a| a.port());
        let v4 = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, p)) {
            Ok(s) => Some(s),
            Err(e) if v6.is_none() => return Err(e),
            Err(_) => None,
        };
        let p = v4
            .as_ref()
            .or(v6.as_ref())
            .and_then(|s| s.local_addr().ok())
            .map_or(p, |a| a.port());
        Ok((Self { v4, v6 }, p))
    }

    fn send(&self, (addr, bytes): &Datagram) {
        let sock = match addr {
            SocketAddr::V4(_) => self.v4.as_ref().or(self.v6.as_ref()),
            SocketAddr::V6(_) => self.v6.as_ref(),
        };
        if let Some(s) = sock {
            let _ = s.send_to(bytes, addr);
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
    let (socks, port) = Sockets::bind(cfg.port)?;
    let (v4, v6) = (socks.v4.is_some(), socks.v6.is_some());
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<Control>();
    let (ws_tx, ws_rx) = mpsc::channel::<Option<u16>>();
    let stop = Arc::new(AtomicBool::new(false));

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
    }

    /// Kicks a connected player by case-insensitive display name.
    pub fn kick_by_name(&self, name: impl Into<String>, reason: Option<String>) {
        let _ = self
            .ctrl_tx
            .send(Control::KickName { name: name.into(), reason });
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
    socks: Sockets,
    port: u16,
    ctrl_rx: Receiver<Control>,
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

    let socks = Arc::new(socks);
    let (pkt_tx, pkt_rx) = mpsc::channel::<(SocketAddr, Vec<u8>)>();

    let enable_ws = cfg.tunnel || cfg.ws_bridge;
    let (mut ws_hub, tunnel_runner) = if enable_ws {
        match ws::WsHub::start_on(cfg.ws_port, pkt_tx.clone(), stop.clone()) {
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

    let send_datagram = |d: &Datagram, socks: &Sockets, ws_hub: Option<&ws::WsHub>| {
        if let Some(ws) = ws_hub
            && ws.send(d.0, &d.1)
        {
            return;
        }
        if !ws::WsHub::is_ws_addr(d.0) {
            socks.send(d);
        }
    };

    let mut readers = Vec::new();
    for s in [socks.v4.as_ref(), socks.v6.as_ref()].into_iter().flatten() {
        let s = s.try_clone()?;
        let _ = s.set_read_timeout(Some(UDP_READ_TIMEOUT));
        let tx = pkt_tx.clone();
        let stop_r = stop.clone();
        readers.push(
            std::thread::Builder::new()
                .name("g2a-mp-udp-rx".into())
                .spawn(move || {
                    let mut buf = [0u8; MAX_PACKET_SIZE + 1];
                    while !stop_r.load(Ordering::Relaxed) {
                        match s.recv_from(&mut buf) {
                            Ok((n, src)) if (MIN_WIRE_BYTES..=MAX_PACKET_SIZE).contains(&n) => {
                                if tx.send((src, buf[..n].to_vec())).is_err() {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                })?,
        );
    }
    drop(pkt_tx);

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
    sync_snapshots(&server);

    let mut next_tick = Instant::now() + MAINTENANCE_TICK;

    while !stop.load(Ordering::Relaxed) {
        let wait = next_tick
            .saturating_duration_since(Instant::now())
            .min(MAINTENANCE_TICK);

        match pkt_rx.recv_timeout(wait) {
            Ok((src, bytes)) => {
                let now = Instant::now();
                let out = server.on_datagram(src, &bytes, now);
                sync_snapshots(&server);
                for d in out {
                    send_datagram(&d, &socks, ws_hub.as_ref());
                }
                // Drain burst immediately with zero sleep (capped per batch to keep control responsive).
                for _ in 0..255 {
                    match pkt_rx.try_recv() {
                        Ok((src, bytes)) => {
                            let now = Instant::now();
                            let out = server.on_datagram(src, &bytes, now);
                            sync_snapshots(&server);
                            for d in out {
                                send_datagram(&d, &socks, ws_hub.as_ref());
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        // Process control commands from ServerHandle.
        while let Ok(cmd) = ctrl_rx.try_recv() {
            let now = Instant::now();
            match cmd {
                Control::KickId { player_id, reason } => {
                    let out = server.kick(player_id, reason.as_deref(), now);
                    sync_snapshots(&server);
                    for d in out {
                        send_datagram(&d, &socks, ws_hub.as_ref());
                    }
                }
                Control::KickName { name, reason } => {
                    let out = server.kick_by_name(&name, reason.as_deref(), now);
                    sync_snapshots(&server);
                    for d in out {
                        send_datagram(&d, &socks, ws_hub.as_ref());
                    }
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
            sync_snapshots(&server);
            for d in out {
                send_datagram(&d, &socks, ws_hub.as_ref());
            }
        }
    }

    // Notify remaining clients and tear down transports cleanly.
    for d in server.stop_all(Instant::now()) {
        send_datagram(&d, &socks, ws_hub.as_ref());
    }
    sync_snapshots(&server);
    stop.store(true, Ordering::Relaxed);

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
