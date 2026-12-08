//! Experimental pure-Rust IPv6 / UDP P2P Free-Roam Co-Op engine (`MYCP` binary protocol).
//!
//! - **Zero external dependencies:** uses only `std::net::UdpSocket` (dual-stack `[::]:7788` with
//!   automatic IPv4 `0.0.0.0:7788` fallback, zero Hamachi / Radmin VPN required over IPv6!).
//! - **0.00 ms idle overhead** & zero sockets open when disabled (single relaxed `AtomicBool` gate).
//! - **Capped strictly at 8 remote peers**, 20 Hz compact 96-byte `MYCP` packets, smooth
//!   dead-reckoning interpolation, 5-second auto-timeout, 3D camera nametag projection, and a real
//!   `[::1]` IPv6 loopback test peer so single-PC verification exercises real UDP IPv6 packets end-to-end.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, ToSocketAddrs, UdpSocket};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use tides_coop_proto::*;

/// Co-Op operational mode (`0 = Off`, `1 = Host`, `2 = Client`).
pub const COOP_MODE_OFF: u8 = 0;
pub const COOP_MODE_HOST: u8 = 1;
pub const COOP_MODE_CLIENT: u8 = 2;
/// Snapshot of local player & world state fed by `hook.rs` on main tick when Co-Op is active.
#[derive(Clone, Debug, Default)]
pub struct LocalCoopFrame {
    pub ped_model: u64,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub heading_deg: f32,
    pub in_vehicle: bool,
    pub veh_model: u64,
    pub veh_pos: [f32; 3],
    pub veh_heading_deg: f32,
    pub weapon_hash: u32,
    pub weather_id: i32,
    pub hour: u8,
    pub minute: u8,
    /// Peer id of the player whose car we are riding in (0 = none).
    pub passenger_of: u32,
    /// What we are doing, and how we and our car look (looks: `None` when not read yet).
    pub actions: ActionState,
    pub ped_looks: Option<PedLooks>,
    pub veh_looks: Option<VehLooks>,
}

/// Interpolated pose & entity binding instruction emitted to `hook.rs` each simulation tick.
#[derive(Clone, Debug)]
pub struct RemotePeerRenderState {
    pub peer_id: u32,
    pub name: String,
    pub ped_model: u64,
    pub interp_pos: [f32; 3],
    pub interp_heading_deg: f32,
    pub in_vehicle: bool,
    pub veh_model: u64,
    pub interp_veh_pos: [f32; 3],
    pub interp_veh_heading_deg: f32,
    pub spawned_ped_ptr: u64,
    pub spawned_veh_ptr: u64,
    /// Weapon in their hands (0 = none).
    pub weapon_hash: u32,
    /// Their speed, metres a second, so a moved car keeps rolling smoothly between updates.
    pub vel: [f32; 3],
    /// Peer id of the player whose car they ride in (0 = none); may be our own id.
    pub passenger_of: u32,
    /// What they are doing, and how they and their car look (from newer builds only).
    pub actions: Option<ActionState>,
    pub ped_looks: Option<PedLooks>,
    pub veh_looks: Option<VehLooks>,
}

/// Actions emitted by `tick_network_and_peers` for `hook.rs` to synchronize world entities & weather/time.
#[derive(Clone, Debug, Default)]
pub struct CoopTickActions {
    pub peers: Vec<RemotePeerRenderState>,
    pub despawn_entities: Vec<u64>,
    pub sync_clock: Option<(i32, i32)>,
    pub sync_weather: Option<i32>,
}

/// Projected 2D floating nametag badge drawn by `render.rs` when `should_draw_nametags()` is true.
#[derive(Clone, Debug)]
pub struct CoopNametag {
    pub label: String,
    pub screen_x: f32,
    pub screen_y: f32,
    pub distance_m: f32,
    pub in_vehicle: bool,
}

/// Lock-free / snapshot status shown in `Online (P2P Co-Op)` submenu.
#[derive(Clone, Debug, Default)]
pub struct CoopStatus {
    pub mode: u8,
    pub bind_display: String,
    pub remote_addr: String,
    pub peer_count: usize,
    pub tx_packets: u64,
    pub rx_packets: u64,
    pub loopback_active: bool,
    pub show_nametags: bool,
    pub sync_world: bool,
    pub empty_world: bool,
    /// Set while joined to a dedicated server (its name; empty for a player-hosted lobby).
    pub server_name: String,
    pub server_players: u8,
    pub server_max_players: u8,
    /// Seconds since anything arrived from the host or server (0 while hosting).
    pub host_silent_secs: u64,
}

struct RemotePeer {
    peer_id: u32,
    addr: SocketAddr,
    name: String,
    ped_model: u64,
    last_pos: [f32; 3],
    last_vel: [f32; 3],
    last_heading_deg: f32,
    interp_pos: [f32; 3],
    interp_heading_deg: f32,
    in_vehicle: bool,
    veh_model: u64,
    last_veh_pos: [f32; 3],
    last_veh_heading_deg: f32,
    interp_veh_pos: [f32; 3],
    interp_veh_heading_deg: f32,
    spawned_ped_ptr: u64,
    spawned_veh_ptr: u64,
    weapon_hash: u32,
    passenger_of: u32,
    actions: Option<ActionState>,
    ped_looks: Option<PedLooks>,
    veh_looks: Option<VehLooks>,
    last_rx: Instant,
}

#[derive(Clone, Copy, Debug)]
struct CachedCamera {
    valid: bool,
    pos: [f32; 3],
    right: [f32; 3],
    fwd: [f32; 3],
    up: [f32; 3],
    vfov_deg: f32,
}

impl Default for CachedCamera {
    fn default() -> Self {
        Self {
            valid: false,
            pos: [0.0; 3],
            right: [1.0, 0.0, 0.0],
            fwd: [0.0, 1.0, 0.0],
            up: [0.0, 0.0, 1.0],
            vfov_deg: 60.0,
        }
    }
}

struct LoopbackHandle {
    stop: std::sync::Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct CoopRuntime {
    mode: u8,
    local_peer_id: u32,
    player_name: String,
    socket: Option<UdpSocket>,
    bind_port: u16,
    bind_display: String,
    host_addr: Option<SocketAddr>,
    remote_display: String,
    peers: Vec<RemotePeer>,
    seq: u16,
    /// Versions of the looks last sent (they go out once a second, and at once on a change).
    last_looks_sent: (u32, u32),
    last_tx: Option<Instant>,
    last_step: Option<Instant>,
    last_world_sync_hour_min: (u8, u8),
    last_world_sync_weather: i32,
    loopback: Option<LoopbackHandle>,
    server_name: String,
    server_info: ServerInfo,
    last_host_rx: Option<Instant>,
    last_server_weather: i32,
    last_weather_apply: Option<Instant>,
    last_clock_apply: Option<Instant>,
    silence_noticed: bool,
    /// Clock and weather in the last world packet, to spot when someone changes them.
    last_world_pkt: Option<((u8, u8), i32)>,
}

impl CoopRuntime {
    const fn new() -> Self {
        Self {
            mode: COOP_MODE_OFF,
            local_peer_id: 0,
            player_name: String::new(),
            socket: None,
            bind_port: DEFAULT_COOP_PORT,
            bind_display: String::new(),
            host_addr: None,
            remote_display: String::new(),
            peers: Vec::new(),
            seq: 0,
            last_looks_sent: (0, 0),
            last_tx: None,
            last_step: None,
            last_world_sync_hour_min: (255, 255),
            last_world_sync_weather: -999,
            loopback: None,
            server_name: String::new(),
            server_info: ServerInfo { players: 0, max_players: 0 },
            last_host_rx: None,
            last_server_weather: -1,
            last_weather_apply: None,
            last_clock_apply: None,
            silence_noticed: false,
            last_world_pkt: None,
        }
    }
}

/// Messages for the player (kicked, server stopped), collected by the menu with [`take_notices`].
static COOP_NOTICES: Mutex<Vec<String>> = Mutex::new(Vec::new());

static COOP_NOTICE_PENDING: AtomicBool = AtomicBool::new(false);

fn push_notice(msg: &str) {
    let mut n = COOP_NOTICES.lock().unwrap_or_else(|e| e.into_inner());
    if n.len() < 8 {
        n.push(msg.to_owned());
    }
    COOP_NOTICE_PENDING.store(true, Ordering::Release);
}

/// Whether a message is waiting (so the overlay wakes up to show it with the menu closed).
pub fn has_notices() -> bool {
    COOP_NOTICE_PENDING.load(Ordering::Acquire)
}

/// Takes the messages waiting for the player (shown as toasts by the menu).
pub fn take_notices() -> Vec<String> {
    if !has_notices() {
        return Vec::new();
    }
    COOP_NOTICE_PENDING.store(false, Ordering::Release);
    std::mem::take(&mut *COOP_NOTICES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Starts `tides-server.exe` from `dir` in its own minimised window, listening on `port`.
/// Returns `Ok(false)` without starting another if something already uses that port (most likely a
/// server started earlier), so the caller can just join it.
pub fn start_local_server(dir: &std::path::Path, port: u16) -> Result<bool, String> {
    if UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).is_err() {
        return Ok(false);
    }
    let exe = dir.join("tides-server.exe");
    if !exe.is_file() {
        return Err(format!("tides-server.exe is not in {}", dir.display()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("cmd")
            .raw_arg(format!("/c start \"Tide's Server\" /min \"{}\" --port {port}", exe.display()))
            .current_dir(dir)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Could not start tides-server.exe: {e}"))?;
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        Err("Starting the server from the game needs Windows".to_owned())
    }
}

static COOP_ACTIVE: AtomicBool = AtomicBool::new(false);
static COOP_MODE: AtomicU8 = AtomicU8::new(COOP_MODE_OFF);
static COOP_SHOW_NAMETAGS: AtomicBool = AtomicBool::new(true);
static COOP_SYNC_WORLD: AtomicBool = AtomicBool::new(true);
static COOP_EMPTY_WORLD: AtomicBool = AtomicBool::new(false);
static COOP_LOOPBACK_ON: AtomicBool = AtomicBool::new(false);
static COOP_TX_PACKETS: AtomicU64 = AtomicU64::new(0);
static COOP_RX_PACKETS: AtomicU64 = AtomicU64::new(0);

static COOP_RUNTIME: Mutex<CoopRuntime> = Mutex::new(CoopRuntime::new());
static COOP_CAM_CACHE: Mutex<CachedCamera> = Mutex::new(CachedCamera {
    valid: false,
    pos: [0.0; 3],
    right: [1.0, 0.0, 0.0],
    fwd: [0.0, 1.0, 0.0],
    up: [0.0, 0.0, 1.0],
    vfov_deg: 60.0,
});

/// Fast `0.00 ms` atomic check — true ONLY when hosting or joined to a Co-Op lobby.
#[inline]
pub fn is_active() -> bool {
    COOP_ACTIVE.load(Ordering::Relaxed)
}

/// Fast `0.00 ms` atomic check for `render.rs` before projecting 3D nametags.
#[inline]
pub fn should_draw_nametags() -> bool {
    COOP_ACTIVE.load(Ordering::Relaxed) && COOP_SHOW_NAMETAGS.load(Ordering::Relaxed)
}

pub fn set_show_nametags(on: bool) {
    COOP_SHOW_NAMETAGS.store(on, Ordering::Relaxed);
}

pub fn set_sync_world(on: bool) {
    COOP_SYNC_WORLD.store(on, Ordering::Relaxed);
}

pub fn set_empty_world(on: bool) {
    COOP_EMPTY_WORLD.store(on, Ordering::Relaxed);
}

pub fn status() -> CoopStatus {
    let rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    CoopStatus {
        mode: rt.mode,
        bind_display: rt.bind_display.clone(),
        remote_addr: rt.remote_display.clone(),
        peer_count: rt.peers.len(),
        tx_packets: COOP_TX_PACKETS.load(Ordering::Relaxed),
        rx_packets: COOP_RX_PACKETS.load(Ordering::Relaxed),
        loopback_active: COOP_LOOPBACK_ON.load(Ordering::Relaxed),
        show_nametags: COOP_SHOW_NAMETAGS.load(Ordering::Relaxed),
        sync_world: COOP_SYNC_WORLD.load(Ordering::Relaxed),
        empty_world: COOP_EMPTY_WORLD.load(Ordering::Relaxed),
        server_name: rt.server_name.clone(),
        server_players: rt.server_info.players,
        server_max_players: rt.server_info.max_players,
        host_silent_secs: if rt.mode == COOP_MODE_CLIENT {
            rt.last_host_rx.map_or(0, |t| t.elapsed().as_secs())
        } else {
            0
        },
    }
}

impl CoopRuntime {
    fn clear_server(&mut self) {
        self.server_name.clear();
        self.server_info = ServerInfo::default();
        self.last_host_rx = None;
        self.last_server_weather = -1;
        self.last_weather_apply = None;
        self.last_clock_apply = None;
        self.silence_noticed = false;
        self.last_world_pkt = None;
    }

    /// Keeps this game's clock and weather with the host's or server's, without setting them
    /// again and again: setting the clock is heavy for the game (it stutters). They are set when
    /// first joined, when someone changes them (a jump between packets), and otherwise only if
    /// this game has drifted well away, at most every two minutes.
    fn world_sync(&mut self, pkt: &CoopPacket, local: &LocalCoopFrame, now: Instant, actions: &mut CoopTickActions) {
        let clock = (pkt.hour, pkt.minute);
        let prev = self.last_world_pkt.replace((clock, pkt.weather_id));
        let due = |t: Option<Instant>| t.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(120));
        let jumped = prev.is_some_and(|(c, _)| clock_gap_minutes(c, clock) > 2);
        let drifted = clock_gap_minutes((local.hour, local.minute), clock) > 10 && due(self.last_clock_apply);
        if prev.is_none() || jumped || drifted {
            self.last_clock_apply = Some(now);
            actions.sync_clock = Some((i32::from(pkt.hour), i32::from(pkt.minute)));
        }
        if pkt.weather_id >= 0 {
            let changed = prev.is_none_or(|(_, w)| w != pkt.weather_id);
            let drifted = local.weather_id != pkt.weather_id && due(self.last_weather_apply);
            if changed || drifted {
                self.last_weather_apply = Some(now);
                actions.sync_weather = Some(pkt.weather_id);
            }
        }
    }
}

impl RemotePeer {
    /// Takes in the extension records of a `STATE`: actions every time, looks when sent.
    fn read_ext(&mut self, ext_bytes: &[u8]) {
        self.actions = ext::find(ext_bytes, ext::TAG_ACTIONS).and_then(ActionState::from_bytes);
        if let Some(l) = ext::find(ext_bytes, ext::TAG_PED_LOOKS).and_then(PedLooks::from_bytes) {
            self.ped_looks = Some(l);
        }
        if let Some(l) = ext::find(ext_bytes, ext::TAG_VEH_LOOKS).and_then(VehLooks::from_bytes) {
            self.veh_looks = Some(l);
        }
    }
}

/// Our own peer id while in a session (0 otherwise).
pub fn local_peer_id() -> u32 {
    let rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    if rt.mode == COOP_MODE_OFF { 0 } else { rt.local_peer_id }
}

/// The player whose shown car this is, if any.
pub fn peer_id_for_vehicle(veh: u64) -> Option<u32> {
    if veh <= 0x10000 {
        return None;
    }
    let rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    rt.peers.iter().find(|p| p.spawned_veh_ptr == veh).map(|p| p.peer_id)
}

/// Detects local routable non-link-local IPv6 address via OS UDP routing lookup (zero packets sent).
pub fn detect_local_ipv6() -> Option<Ipv6Addr> {
    let sock = UdpSocket::bind(SocketAddr::V6(SocketAddrV6::new(
        Ipv6Addr::UNSPECIFIED,
        0,
        0,
        0,
    )))
    .ok()?;
    // Pure OS route-table query (no UDP packets transmitted on `connect`).
    sock.connect(SocketAddr::V6(SocketAddrV6::new(
        Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111),
        80,
        0,
        0,
    )))
    .ok()?;
    if let Ok(SocketAddr::V6(local)) = sock.local_addr() {
        let ip = *local.ip();
        let seg0 = ip.segments()[0];
        let is_link_local = (seg0 & 0xffc0) == 0xfe80;
        if !ip.is_unspecified() && !ip.is_loopback() && !is_link_local {
            return Some(ip);
        }
    }
    None
}

fn generate_peer_id() -> u32 {
    let pid = std::process::id();
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.subsec_nanos());
    let id = pid.wrapping_mul(2654435761) ^ t ^ 0x5A3C_91D7;
    if id == 0 { 1 } else { id }
}

fn bind_dual_stack_udp(port: u16) -> Result<(UdpSocket, u16, bool), String> {
    if let Ok(sock) = UdpSocket::bind(SocketAddr::V6(SocketAddrV6::new(
        Ipv6Addr::UNSPECIFIED,
        port,
        0,
        0,
    ))) {
        let _ = sock.set_nonblocking(true);
        let actual_port = sock.local_addr().map_or(port, |a| a.port());
        return Ok((sock, actual_port, true));
    }
    let sock = UdpSocket::bind(SocketAddr::V4(SocketAddrV4::new(
        Ipv4Addr::UNSPECIFIED,
        port,
    )))
    .map_err(|e| format!("UDP bind failed on port {port}: {e}"))?;
    let _ = sock.set_nonblocking(true);
    let actual_port = sock.local_addr().map_or(port, |a| a.port());
    Ok((sock, actual_port, false))
}

/// Starts hosting a non-blocking IPv6 (with IPv4 fallback) UDP P2P Co-Op lobby.
pub fn host_lobby(port: u16, player_name: &str) -> Result<String, String> {
    let _ = leave_lobby();
    let p = if port == 0 { DEFAULT_COOP_PORT } else { port };
    let (sock, actual_port, is_v6) = bind_dual_stack_udp(p)?;
    let bind_display = if is_v6 {
        if let Some(v6) = detect_local_ipv6() {
            format!("[{v6}]:{actual_port}")
        } else {
            format!("[::1]:{actual_port}")
        }
    } else {
        format!("0.0.0.0:{actual_port}")
    };
    let clean_name = if player_name.trim().is_empty() {
        "Host".to_owned()
    } else {
        player_name.trim().chars().take(12).collect()
    };
    {
        let mut rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
        rt.mode = COOP_MODE_HOST;
        rt.local_peer_id = generate_peer_id();
        rt.player_name = clean_name;
        rt.socket = Some(sock);
        rt.bind_port = actual_port;
        rt.bind_display = bind_display.clone();
        rt.host_addr = None;
        rt.remote_display.clear();
        rt.peers.clear();
        rt.seq = 0;
        rt.last_tx = None;
        rt.last_step = Some(Instant::now());
    }
    COOP_TX_PACKETS.store(0, Ordering::Relaxed);
    COOP_RX_PACKETS.store(0, Ordering::Relaxed);
    COOP_MODE.store(COOP_MODE_HOST, Ordering::Release);
    COOP_ACTIVE.store(true, Ordering::Release);
    Ok(bind_display)
}

/// Joins a remote IPv6 `[addr]:port` or IPv4 `addr:port` UDP Co-Op host.
pub fn join_lobby(peer_addr: &str, player_name: &str) -> Result<String, String> {
    let trimmed = peer_addr.trim();
    if trimmed.is_empty() {
        return Err("Empty host address".to_owned());
    }
    let normalized = if trimmed.starts_with('[') || trimmed.contains(':') && trimmed.matches(':').count() == 1 {
        trimmed.to_owned()
    } else if trimmed.contains(':') {
        // Bare IPv6 address without brackets/port -> wrap with default port!
        format!("[{trimmed}]:{DEFAULT_COOP_PORT}")
    } else {
        format!("{trimmed}:{DEFAULT_COOP_PORT}")
    };
    let resolved: SocketAddr = normalized
        .to_socket_addrs()
        .map_err(|e| format!("Invalid address '{normalized}': {e}"))?
        .next()
        .ok_or_else(|| format!("Could not resolve '{normalized}'"))?;

    let _ = leave_lobby();
    let bind_addr = match resolved.ip() {
        IpAddr::V6(_) => SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0)),
        IpAddr::V4(_) => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
    };
    let sock = UdpSocket::bind(bind_addr).map_err(|e| format!("UDP client bind failed: {e}"))?;
    let _ = sock.set_nonblocking(true);
    let local_port = sock.local_addr().map_or(0, |a| a.port());
    let local_id = generate_peer_id();
    let clean_name: String = if player_name.trim().is_empty() {
        "Client".to_owned()
    } else {
        player_name.trim().chars().take(12).collect()
    };

    let hello = CoopPacket {
        kind: PKT_HELLO,
        peer_id: local_id,
        name: clean_name.clone(),
        ..CoopPacket::default()
    };
    let _ = sock.send_to(&hello.encode(), resolved);
    COOP_TX_PACKETS.store(1, Ordering::Relaxed);
    COOP_RX_PACKETS.store(0, Ordering::Relaxed);

    let remote_str = resolved.to_string();
    {
        let mut rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
        rt.mode = COOP_MODE_CLIENT;
        rt.local_peer_id = local_id;
        rt.player_name = clean_name;
        rt.socket = Some(sock);
        rt.bind_port = local_port;
        rt.bind_display = format!("Client :{local_port}");
        rt.host_addr = Some(resolved);
        rt.remote_display = remote_str.clone();
        rt.clear_server();
        rt.last_host_rx = Some(Instant::now());
        rt.peers.clear();
        rt.seq = 1;
        rt.last_tx = Some(Instant::now());
        rt.last_step = Some(Instant::now());
    }
    COOP_MODE.store(COOP_MODE_CLIENT, Ordering::Release);
    COOP_ACTIVE.store(true, Ordering::Release);
    Ok(remote_str)
}

/// Cleanly leaves the lobby, sends `Bye` to all peers/host, stops any loopback peer, closes the
/// socket, and returns any spawned remote entity pointers for `hook.rs` to despawn.
pub fn leave_lobby() -> Vec<u64> {
    stop_loopback_test_peer();
    COOP_ACTIVE.store(false, Ordering::Release);
    COOP_MODE.store(COOP_MODE_OFF, Ordering::Release);
    let mut to_despawn = Vec::new();
    let mut rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sock) = rt.socket.take() {
        let bye = CoopPacket {
            kind: PKT_BYE,
            peer_id: rt.local_peer_id,
            name: rt.player_name.clone(),
            ..CoopPacket::default()
        }
        .encode();
        if let Some(host) = rt.host_addr {
            let _ = sock.send_to(&bye, host);
        }
        for peer in &rt.peers {
            let _ = sock.send_to(&bye, peer.addr);
        }
    }
    for peer in rt.peers.drain(..) {
        if peer.spawned_ped_ptr > 0x10000 {
            to_despawn.push(peer.spawned_ped_ptr);
        }
        if peer.spawned_veh_ptr > 0x10000 {
            to_despawn.push(peer.spawned_veh_ptr);
        }
    }
    rt.mode = COOP_MODE_OFF;
    rt.host_addr = None;
    rt.bind_display.clear();
    rt.remote_display.clear();
    rt.last_world_sync_hour_min = (255, 255);
    rt.last_world_sync_weather = -999;
    rt.clear_server();
    to_despawn
}

/// Safe shutdown helper called on DLL unload / hook uninstall.
pub fn shutdown() {
    let _ = leave_lobby();
}

/// Spawns a REAL IPv6 `[::1]` loopback UDP test peer that sends 20 Hz `MYCP` packets orbiting
/// smoothly near `anchor_pos`, verifying true IPv6 networking, remote ped interpolation & 3D nametags!
pub fn start_loopback_test_peer(
    anchor_pos: [f32; 3],
    default_ped_hash: u64,
) -> Result<String, String> {
    if !is_active() {
        let _ = host_lobby(DEFAULT_COOP_PORT, "Host")?;
    }
    stop_loopback_test_peer();
    let target_port = {
        let rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
        rt.bind_port
    };
    let target = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::LOCALHOST, target_port, 0, 0));
    let sock = UdpSocket::bind(SocketAddr::V6(SocketAddrV6::new(
        Ipv6Addr::LOCALHOST,
        0,
        0,
        0,
    )))
    .map_err(|e| format!("IPv6 [::1] loopback socket failed: {e}"))?;
    let stop_flag = std::sync::Arc::new(AtomicBool::new(false));
    let stop_clone = stop_flag.clone();
    let peer_id = generate_peer_id().wrapping_add(0x0001_0001);

    let handle = std::thread::spawn(move || {
        let hello = CoopPacket {
            kind: PKT_HELLO,
            peer_id,
            name: "LoopbackP2".to_owned(),
            ped_model: default_ped_hash,
            pos: [anchor_pos[0] + 5.0, anchor_pos[1], anchor_pos[2]],
            ..CoopPacket::default()
        };
        let _ = sock.send_to(&hello.encode(), target);
        let start = Instant::now();
        let mut seq = 1u16;
        while !stop_clone.load(Ordering::Relaxed) {
            let t = start.elapsed().as_secs_f32();
            let radius = 6.5f32;
            let omega = 0.55f32;
            let ang = t * omega;
            let px = anchor_pos[0] + ang.cos() * radius;
            let py = anchor_pos[1] + ang.sin() * radius;
            let pz = anchor_pos[2];
            let vx = -ang.sin() * radius * omega;
            let vy = ang.cos() * radius * omega;
            let heading = vy.atan2(vx).to_degrees();
            let pkt = CoopPacket {
                kind: PKT_STATE,
                flags: 0,
                peer_id,
                name: "LoopbackP2".to_owned(),
                ped_model: default_ped_hash,
                pos: [px, py, pz],
                vel: [vx, vy, 0.0],
                heading_deg: heading,
                seq,
                ..CoopPacket::default()
            };
            let _ = sock.send_to(&pkt.encode(), target);
            seq = seq.wrapping_add(1);
            std::thread::sleep(Duration::from_millis(50)); // 20 Hz
        }
        let bye = CoopPacket {
            kind: PKT_BYE,
            peer_id,
            name: "LoopbackP2".to_owned(),
            ..CoopPacket::default()
        };
        let _ = sock.send_to(&bye.encode(), target);
    });

    {
        let mut rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
        rt.loopback = Some(LoopbackHandle {
            stop: stop_flag,
            thread: Some(handle),
        });
    }
    COOP_LOOPBACK_ON.store(true, Ordering::Release);
    Ok(format!("[::1]:{target_port}"))
}

/// Stops any active IPv6 `[::1]` loopback test peer thread cleanly.
pub fn stop_loopback_test_peer() {
    COOP_LOOPBACK_ON.store(false, Ordering::Release);
    let handle = {
        let mut rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
        rt.loopback.take()
    };
    if let Some(mut lb) = handle {
        lb.stop.store(true, Ordering::Release);
        if let Some(jh) = lb.thread.take() {
            let _ = jh.join();
        }
    }
}

/// Returns `(peer_name, [x, y, z])` for the first active synced peer (for `Teleport to Peer`).
pub fn first_peer_pos() -> Option<(String, [f32; 3])> {
    let rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    rt.peers
        .first()
        .map(|p| (p.name.clone(), p.interp_pos))
}

/// Binds a spawned live `CPed*` / `CVehicle*` pointer back onto a tracked remote peer.
/// Records the person shown for a peer, keeping their car.
pub fn set_peer_ped_ptr(peer_id: u32, ped_ptr: u64) {
    let mut rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = rt.peers.iter_mut().find(|p| p.peer_id == peer_id) {
        p.spawned_ped_ptr = ped_ptr;
    }
}

/// Records the car shown for a peer.
pub fn set_peer_vehicle_ptr(peer_id: u32, veh_ptr: u64) {
    let mut rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = rt.peers.iter_mut().find(|p| p.peer_id == peer_id) {
        p.spawned_veh_ptr = veh_ptr;
    }
}

/// The car a peer is in and where (model, position, heading in degrees), if they are in one
/// and no car is shown for them yet.
pub fn peer_vehicle_wanted(peer_id: u32) -> Option<(u64, [f32; 3], f32)> {
    let rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    rt.peers
        .iter()
        .find(|p| p.peer_id == peer_id && p.in_vehicle && p.veh_model != 0 && p.spawned_veh_ptr == 0)
        .map(|p| (p.veh_model, p.interp_veh_pos, p.interp_veh_heading_deg))
}

pub fn set_peer_entity_ptrs(peer_id: u32, ped_ptr: u64, veh_ptr: u64) {
    if let Ok(mut rt) = COOP_RUNTIME.try_lock()
        && let Some(peer) = rt.peers.iter_mut().find(|p| p.peer_id == peer_id)
    {
        peer.spawned_ped_ptr = ped_ptr;
        peer.spawned_veh_ptr = veh_ptr;
    }
}

/// Moves heading `from` a fraction `t` of the way to `to`, the short way round (degrees).
pub fn lerp_heading_deg(from: f32, to: f32, t: f32) -> f32 {
    if !from.is_finite() {
        return to;
    }
    let d = (to - from + 540.0).rem_euclid(360.0) - 180.0;
    if d.abs() > 120.0 {
        return to;
    }
    (from + d * t + 360.0).rem_euclid(360.0)
}

/// Smooth dead-reckoning interpolation step combining `last_pos + vel * dt` with exponential smoothing.
pub fn interpolate_peer_pose(
    prev_interp: [f32; 3],
    last_pos: [f32; 3],
    vel: [f32; 3],
    age_secs: f32,
    dt_secs: f32,
) -> [f32; 3] {
    let pred_t = age_secs.clamp(0.0, 0.25);
    let target = [
        last_pos[0] + vel[0] * pred_t,
        last_pos[1] + vel[1] * pred_t,
        last_pos[2] + vel[2] * pred_t,
    ];
    let dist_sq = (target[0] - prev_interp[0]).powi(2)
        + (target[1] - prev_interp[1]).powi(2)
        + (target[2] - prev_interp[2]).powi(2);
    // Snap directly on long-range teleports (> 25m) so peers never rubber-band across the city.
    if dist_sq > 625.0 {
        return target;
    }
    let alpha = (dt_secs.clamp(0.001, 0.1) * 14.0).clamp(0.08, 0.85);
    [
        prev_interp[0] + (target[0] - prev_interp[0]) * alpha,
        prev_interp[1] + (target[1] - prev_interp[1]) * alpha,
        prev_interp[2] + (target[2] - prev_interp[2]) * alpha,
    ]
}

/// Updates the lock-free cached camera frame used for 3D nametag projection (only called when Co-Op active).
pub fn update_camera_cache(
    pos: [f32; 3],
    right: [f32; 3],
    fwd: [f32; 3],
    up: [f32; 3],
    vfov_deg: f32,
) {
    if let Ok(mut c) = COOP_CAM_CACHE.try_lock() {
        c.valid = true;
        c.pos = pos;
        c.right = right;
        c.fwd = fwd;
        c.up = up;
        c.vfov_deg = vfov_deg.clamp(20.0, 120.0);
    }
}

/// Pure 3D -> 2D perspective projection matching the engine's right-handed `[right, forward, up]` camera basis.
/// Returns `Some([screen_x, screen_y])` if the point lies in front of the camera (`depth > 0.25m`).
pub fn world_to_screen(
    world_pos: [f32; 3],
    cam_pos: [f32; 3],
    cam_right: [f32; 3],
    cam_fwd: [f32; 3],
    cam_up: [f32; 3],
    vfov_deg: f32,
    screen_w: f32,
    screen_h: f32,
) -> Option<[f32; 2]> {
    if screen_w <= 1.0 || screen_h <= 1.0 {
        return None;
    }
    let d = [
        world_pos[0] - cam_pos[0],
        world_pos[1] - cam_pos[1],
        world_pos[2] - cam_pos[2],
    ];
    let z = d[0] * cam_fwd[0] + d[1] * cam_fwd[1] + d[2] * cam_fwd[2];
    if z <= 0.25 {
        return None;
    }
    let x = d[0] * cam_right[0] + d[1] * cam_right[1] + d[2] * cam_right[2];
    let y = d[0] * cam_up[0] + d[1] * cam_up[1] + d[2] * cam_up[2];
    let tan_half_v = (vfov_deg.clamp(20.0, 120.0).to_radians() * 0.5).tan().max(0.05);
    let aspect = screen_w / screen_h;
    let ndc_x = x / (z * tan_half_v * aspect);
    let ndc_y = y / (z * tan_half_v);
    if !ndc_x.is_finite() || !ndc_y.is_finite() || ndc_x.abs() > 1.2 || ndc_y.abs() > 1.2 {
        return None;
    }
    let sx = (ndc_x * 0.5 + 0.5) * screen_w;
    let sy = (0.5 - ndc_y * 0.5) * screen_h;
    Some([sx, sy])
}

/// Projects all active remote peers (`z + 1.15m`) into 2D screen coordinates for `render.rs`.
pub fn project_peer_nametags(screen_w: f32, screen_h: f32) -> Vec<CoopNametag> {
    if !should_draw_nametags() {
        return Vec::new();
    }
    let cam = match COOP_CAM_CACHE.try_lock() {
        Ok(c) if c.valid => *c,
        _ => return Vec::new(),
    };
    let Ok(rt) = COOP_RUNTIME.try_lock() else {
        return Vec::new();
    };
    let mut tags = Vec::with_capacity(rt.peers.len());
    for peer in &rt.peers {
        let base = if peer.in_vehicle {
            peer.interp_veh_pos
        } else {
            peer.interp_pos
        };
        let head_pos = [base[0], base[1], base[2] + 1.15];
        if let Some([sx, sy]) = world_to_screen(
            head_pos,
            cam.pos,
            cam.right,
            cam.fwd,
            cam.up,
            cam.vfov_deg,
            screen_w,
            screen_h,
        ) {
            let dist = ((base[0] - cam.pos[0]).powi(2)
                + (base[1] - cam.pos[1]).powi(2)
                + (base[2] - cam.pos[2]).powi(2))
            .sqrt();
            if dist <= 500.0 {
                tags.push(CoopNametag {
                    label: peer.name.clone(),
                    screen_x: sx,
                    screen_y: sy,
                    distance_m: dist,
                    in_vehicle: peer.in_vehicle,
                });
            }
        }
    }
    tags
}

/// Non-blocking main-tick network pump + dead-reckoning interpolation + peer timeout cleanup.
/// Never blocks; returns `Default` in `0.00 ms` when Co-Op is OFF.
pub fn tick_network_and_peers(local: &LocalCoopFrame) -> CoopTickActions {
    if !is_active() {
        return CoopTickActions::default();
    }
    let now = Instant::now();
    let mut actions = CoopTickActions::default();
    let Ok(mut rt) = COOP_RUNTIME.try_lock() else {
        return actions;
    };
    if rt.mode == COOP_MODE_OFF {
        return actions;
    }
    let dt = rt
        .last_step
        .map_or(0.016, |prev| now.duration_since(prev).as_secs_f32())
        .clamp(0.001, 0.1);
    rt.last_step = Some(now);

    // 1. Drain up to 64 inbound non-blocking UDP datagrams.
    let mut recv_pkts: Vec<(SocketAddr, CoopPacket)> = Vec::new();
    if let Some(ref sock) = rt.socket {
        let mut buf = [0u8; COOP_MAX_PACKET];
        for _ in 0..64 {
            match sock.recv_from(&mut buf) {
                Ok((n, src)) if n >= COOP_PACKET_SIZE => {
                    if let Some(pkt) = CoopPacket::decode(&buf[..n])
                        && pkt.peer_id != 0
                        && pkt.peer_id != rt.local_peer_id
                    {
                        COOP_RX_PACKETS.fetch_add(1, Ordering::Relaxed);
                        recv_pkts.push((src, pkt));
                    }
                }
                _ => break,
            }
        }
    }

    let sync_world = COOP_SYNC_WORLD.load(Ordering::Relaxed);
    let mut disconnect: Option<&'static str> = None;
    for (src, pkt) in recv_pkts {
        let from_host = rt.mode == COOP_MODE_CLIENT && rt.host_addr == Some(src);
        if from_host {
            rt.last_host_rx = Some(now);
            rt.silence_noticed = false;
        }
        // A dedicated server's own packets: server name and player count, the world clock and
        // weather, or a goodbye. Never a player, so nothing is spawned for them.
        if (pkt.flags & FLAG_SERVER) != 0 {
            if !from_host {
                continue;
            }
            if pkt.kind == PKT_BYE {
                disconnect = Some(
                    DisconnectReason::from_u32(pkt.weapon_hash)
                        .map_or("Disconnected by the server", DisconnectReason::message),
                );
                break;
            }
            rt.server_name = pkt.name.clone();
            rt.server_info = ServerInfo::unpack(pkt.weapon_hash);
            if sync_world && (pkt.flags & FLAG_SYNC_WORLD) != 0 {
                rt.world_sync(&pkt, local, now, &mut actions);
            }
            continue;
        }
        if pkt.kind == PKT_BYE {
            if let Some(idx) = rt.peers.iter().position(|p| p.peer_id == pkt.peer_id) {
                let dead = rt.peers.remove(idx);
                if dead.spawned_ped_ptr > 0x10000 {
                    actions.despawn_entities.push(dead.spawned_ped_ptr);
                }
                if dead.spawned_veh_ptr > 0x10000 {
                    actions.despawn_entities.push(dead.spawned_veh_ptr);
                }
            }
            continue;
        }
        // Host relays incoming State packets to all OTHER peers cleanly.
        if rt.mode == COOP_MODE_HOST
            && pkt.kind == PKT_STATE
            && let Some(ref sock) = rt.socket
        {
            let encoded = pkt.encode();
            for other in &rt.peers {
                if other.peer_id != pkt.peer_id {
                    let _ = sock.send_to(&encoded, other.addr);
                }
            }
        }
        // Client world time/weather sync from Host!
        if rt.mode == COOP_MODE_CLIENT
            && sync_world
            && (pkt.flags & FLAG_IS_HOST) != 0
            && (pkt.flags & FLAG_SYNC_WORLD) != 0
        {
            rt.world_sync(&pkt, local, now, &mut actions);
        }
        let passenger_of = if (pkt.flags & FLAG_PASSENGER) != 0 { pkt.veh_model as u32 } else { 0 };
        let in_veh = (pkt.flags & FLAG_IN_VEHICLE) != 0 && passenger_of == 0;
        let pkt = CoopPacket { veh_model: if passenger_of != 0 { 0 } else { pkt.veh_model }, ..pkt };
        if let Some(peer) = rt.peers.iter_mut().find(|p| p.peer_id == pkt.peer_id) {
            peer.addr = src;
            peer.name = pkt.name;
            peer.ped_model = pkt.ped_model;
            peer.last_pos = pkt.pos;
            peer.last_vel = pkt.vel;
            peer.last_heading_deg = pkt.heading_deg;
            peer.in_vehicle = in_veh;
            peer.veh_model = pkt.veh_model;
            peer.last_veh_pos = pkt.veh_pos;
            peer.last_veh_heading_deg = pkt.veh_heading_deg;
            peer.weapon_hash = pkt.weapon_hash;
            peer.passenger_of = passenger_of;
            peer.read_ext(&pkt.ext);
            peer.last_rx = now;
        } else if rt.peers.len() < MAX_COOP_PEERS {
            rt.peers.push(RemotePeer {
                peer_id: pkt.peer_id,
                addr: src,
                name: pkt.name,
                ped_model: pkt.ped_model,
                last_pos: pkt.pos,
                last_vel: pkt.vel,
                last_heading_deg: pkt.heading_deg,
                interp_pos: pkt.pos,
                interp_heading_deg: pkt.heading_deg,
                in_vehicle: in_veh,
                veh_model: pkt.veh_model,
                last_veh_pos: pkt.veh_pos,
                last_veh_heading_deg: pkt.veh_heading_deg,
                interp_veh_pos: pkt.veh_pos,
                interp_veh_heading_deg: pkt.veh_heading_deg,
                spawned_ped_ptr: 0,
                spawned_veh_ptr: 0,
                weapon_hash: pkt.weapon_hash,
                passenger_of,
                actions: None,
                ped_looks: None,
                veh_looks: None,
                last_rx: now,
            });
            if let Some(p) = rt.peers.last_mut() {
                p.read_ext(&pkt.ext);
            }
        }
    }

    if let Some(msg) = disconnect {
        for dead in rt.peers.drain(..) {
            for ptr in [dead.spawned_ped_ptr, dead.spawned_veh_ptr] {
                if ptr > 0x10000 {
                    actions.despawn_entities.push(ptr);
                }
            }
        }
        rt.socket = None;
        rt.mode = COOP_MODE_OFF;
        rt.host_addr = None;
        rt.bind_display.clear();
        rt.remote_display.clear();
        rt.clear_server();
        COOP_ACTIVE.store(false, Ordering::Release);
        COOP_MODE.store(COOP_MODE_OFF, Ordering::Release);
        push_notice(msg);
        return actions;
    }
    if rt.mode == COOP_MODE_CLIENT
        && !rt.silence_noticed
        && rt.last_host_rx.is_some_and(|t| now.duration_since(t) > Duration::from_secs(10))
    {
        rt.silence_noticed = true;
        push_notice("No reply from the server or host. Check the address, or that it is running.");
    }

    // 2. Evict timed-out peers (> 5.0s silent).
    let mut i = 0;
    while i < rt.peers.len() {
        if now.duration_since(rt.peers[i].last_rx) > Duration::from_secs(5) {
            let dead = rt.peers.remove(i);
            if dead.spawned_ped_ptr > 0x10000 {
                actions.despawn_entities.push(dead.spawned_ped_ptr);
            }
            if dead.spawned_veh_ptr > 0x10000 {
                actions.despawn_entities.push(dead.spawned_veh_ptr);
            }
        } else {
            i += 1;
        }
    }

    // 3. Transmit local state at 20 Hz (50 ms interval).
    let should_tx = rt
        .last_tx
        .map_or(true, |prev| now.duration_since(prev) >= Duration::from_millis(50));
    if should_tx && rt.socket.is_some() {
        rt.last_tx = Some(now);
        rt.seq = rt.seq.wrapping_add(1);
        let mut flags = 0u16;
        if local.passenger_of != 0 {
            flags |= FLAG_PASSENGER;
        } else if local.in_vehicle {
            flags |= FLAG_IN_VEHICLE;
        }
        if rt.mode == COOP_MODE_HOST {
            flags |= FLAG_IS_HOST;
            if sync_world {
                flags |= FLAG_SYNC_WORLD;
            }
        }
        let pkt = CoopPacket {
            kind: PKT_STATE,
            flags,
            peer_id: rt.local_peer_id,
            name: rt.player_name.clone(),
            ped_model: local.ped_model,
            pos: local.pos,
            vel: local.vel,
            heading_deg: local.heading_deg,
            veh_model: if local.passenger_of != 0 { u64::from(local.passenger_of) } else { local.veh_model },
            veh_pos: local.veh_pos,
            veh_heading_deg: local.veh_heading_deg,
            weapon_hash: local.weapon_hash,
            weather_id: local.weather_id,
            hour: local.hour,
            minute: local.minute,
            seq: rt.seq,
            ext: {
                let mut e = Vec::with_capacity(320);
                ext::push(&mut e, ext::TAG_ACTIONS, &local.actions.to_bytes());
                let every_second = rt.seq % 20 == 0;
                if let Some(l) = &local.ped_looks
                    && (every_second || l.version != rt.last_looks_sent.0)
                {
                    rt.last_looks_sent.0 = l.version;
                    ext::push(&mut e, ext::TAG_PED_LOOKS, &l.to_bytes());
                }
                if let Some(l) = &local.veh_looks
                    && (every_second || l.version != rt.last_looks_sent.1)
                {
                    rt.last_looks_sent.1 = l.version;
                    ext::push(&mut e, ext::TAG_VEH_LOOKS, &l.to_bytes());
                }
                e
            },
        }
        .encode();
        if let Some(ref sock) = rt.socket {
            if rt.mode == COOP_MODE_CLIENT {
                if let Some(host) = rt.host_addr
                    && sock.send_to(&pkt, host).is_ok()
                {
                    COOP_TX_PACKETS.fetch_add(1, Ordering::Relaxed);
                }
            } else if rt.mode == COOP_MODE_HOST {
                for peer in &rt.peers {
                    if sock.send_to(&pkt, peer.addr).is_ok() {
                        COOP_TX_PACKETS.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    // 4. Advance dead-reckoning interpolation for all remote peers.
    for peer in &mut rt.peers {
        let age = now.duration_since(peer.last_rx).as_secs_f32();
        peer.interp_pos =
            interpolate_peer_pose(peer.interp_pos, peer.last_pos, peer.last_vel, age, dt);
        let turn = (dt.clamp(0.001, 0.1) * 12.0).clamp(0.08, 0.8);
        peer.interp_heading_deg = lerp_heading_deg(peer.interp_heading_deg, peer.last_heading_deg, turn);
        if peer.in_vehicle {
            peer.interp_veh_pos = interpolate_peer_pose(
                peer.interp_veh_pos,
                peer.last_veh_pos,
                peer.last_vel,
                age,
                dt,
            );
            peer.interp_veh_heading_deg = lerp_heading_deg(peer.interp_veh_heading_deg, peer.last_veh_heading_deg, turn);
        }
        actions.peers.push(RemotePeerRenderState {
            peer_id: peer.peer_id,
            name: peer.name.clone(),
            ped_model: peer.ped_model,
            interp_pos: peer.interp_pos,
            interp_heading_deg: peer.interp_heading_deg,
            in_vehicle: peer.in_vehicle,
            veh_model: peer.veh_model,
            interp_veh_pos: peer.interp_veh_pos,
            interp_veh_heading_deg: peer.interp_veh_heading_deg,
            spawned_ped_ptr: peer.spawned_ped_ptr,
            spawned_veh_ptr: peer.spawned_veh_ptr,
            weapon_hash: peer.weapon_hash,
            vel: peer.last_vel,
            passenger_of: peer.passenger_of,
            actions: peer.actions,
            ped_looks: peer.ped_looks.clone(),
            veh_looks: peer.veh_looks.clone(),
        });
    }

    actions
}

#[cfg(test)]
mod tests {
    #[test]
    fn world_sync_sets_the_clock_once_then_only_on_changes() {
        let mut rt = CoopRuntime::new();
        let t0 = Instant::now();
        let pkt = |h: u8, m: u8, w: i32| CoopPacket { hour: h, minute: m, weather_id: w, ..CoopPacket::default() };
        let local = |h: u8, m: u8, w: i32| LocalCoopFrame { hour: h, minute: m, weather_id: w, ..LocalCoopFrame::default() };
        let run = |rt: &mut CoopRuntime, p: CoopPacket, l: LocalCoopFrame, secs: u64| {
            let mut a = CoopTickActions::default();
            rt.world_sync(&p, &l, t0 + Duration::from_secs(secs), &mut a);
            (a.sync_clock, a.sync_weather)
        };
        // First packet: both set.
        assert_eq!(run(&mut rt, pkt(12, 0, 3), local(9, 0, 1), 0), (Some((12, 0)), Some(3)));
        // Normal ticking, game a few minutes off: left alone (setting the clock stutters the game).
        for i in 1..60u64 {
            let m = (i / 2) as u8;
            assert_eq!(run(&mut rt, pkt(12, m, 3), local(12, m.saturating_sub(5), 3), i), (None, None), "tick {i}");
        }
        // Someone changes the time: set straight away.
        assert_eq!(run(&mut rt, pkt(20, 0, 3), local(12, 30, 3), 61).0, Some((20, 0)));
        // Weather change: set straight away.
        assert_eq!(run(&mut rt, pkt(20, 0, 7), local(20, 0, 3), 62).1, Some(7));
        // Drifted far: fixed, but at most every two minutes.
        assert_eq!(run(&mut rt, pkt(20, 1, 7), local(21, 0, 7), 63).0, None);
        assert_eq!(run(&mut rt, pkt(20, 1, 7), local(21, 0, 7), 62 + 120).0, Some((20, 1)));
    }

    #[test]
    fn heading_smoothing_takes_the_short_way_round() {
        assert!((lerp_heading_deg(350.0, 10.0, 0.5) - 0.0).abs() < 0.01);
        assert!((lerp_heading_deg(10.0, 350.0, 0.5) - 0.0).abs() < 0.01 || (lerp_heading_deg(10.0, 350.0, 0.5) - 360.0).abs() < 0.01);
        assert!((lerp_heading_deg(90.0, 100.0, 0.5) - 95.0).abs() < 0.01);
        assert_eq!(lerp_heading_deg(0.0, 180.0, 0.5), 180.0, "a sudden about-turn is not swept through");
    }

    #[test]
    fn passenger_flag_carries_whose_car() {
        let local = LocalCoopFrame { in_vehicle: true, veh_model: 0xABCD, passenger_of: 42, ..LocalCoopFrame::default() };
        let flags = if local.passenger_of != 0 { FLAG_PASSENGER } else { FLAG_IN_VEHICLE };
        let p = CoopPacket { kind: PKT_STATE, flags, veh_model: u64::from(local.passenger_of), ..CoopPacket::default() };
        let back = CoopPacket::decode(&p.encode()).unwrap();
        assert_eq!(back.flags & FLAG_IN_VEHICLE, 0, "no car is spawned for a passenger");
        assert_eq!(back.veh_model as u32, 42);
    }

    use super::*;

    #[test]
    fn coop_packet_roundtrip_world_to_screen_and_ipv6_loopback_exchange() {
        let _ = leave_lobby();
        assert!(!is_active());

        // 1. Compact 96-byte `MYCP` binary packet encode/decode roundtrip + corruption guard.
        let pkt = CoopPacket {
            kind: PKT_STATE,
            flags: FLAG_IN_VEHICLE | FLAG_IS_HOST | FLAG_SYNC_WORLD,
            peer_id: 0xDEAD_BEEF,
            name: "PlayerOne".into(),
            ped_model: 0x1122_3344_5566_7788,
            pos: [125.5, -440.25, 18.75],
            vel: [12.0, -3.5, 0.25],
            heading_deg: 185.0,
            veh_model: 0xAABB_CCDD_EEFF_0011,
            veh_pos: [125.5, -440.25, 18.25],
            veh_heading_deg: 185.0,
            weapon_hash: 0x0102_0304,
            weather_id: 3,
            hour: 19,
            minute: 42,
            seq: 77,
            ext: Vec::new(),
        };
        let raw = pkt.encode();
        assert_eq!(raw.len(), COOP_PACKET_SIZE);
        let decoded = CoopPacket::decode(&raw).expect("decode MYCP");
        assert_eq!(decoded, pkt);
        let mut bad = raw;
        bad[0] = b'X';
        assert!(CoopPacket::decode(&bad).is_none());

        // 2. Pure 3D -> 2D world_to_screen projection (center ahead -> screen center; behind -> None).
        let center = world_to_screen(
            [0.0, 20.0, 0.0],
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            60.0,
            1920.0,
            1080.0,
        )
        .expect("ahead center");
        assert!((center[0] - 960.0).abs() < 0.5 && (center[1] - 540.0).abs() < 0.5);
        assert!(
            world_to_screen(
                [0.0, -10.0, 0.0],
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                60.0,
                1920.0,
                1080.0,
            )
            .is_none()
        );

        // 3. Real IPv6 [::1] loopback UDP packet exchange (Host + Loopback Test Peer).
        // Bind ephemeral host port via direct socket or default test port.
        let bind_str = host_lobby(17788, "HostP1").expect("host lobby");
        assert!(is_active());
        assert!(bind_str.contains(":17788"));
        if start_loopback_test_peer([100.0, 200.0, 10.0], 0x1111_2222).is_ok() {
            let local = LocalCoopFrame {
                pos: [100.0, 200.0, 10.0],
                ..LocalCoopFrame::default()
            };
            let mut seen = false;
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(25));
                let act = tick_network_and_peers(&local);
                if !act.peers.is_empty() {
                    seen = true;
                    assert_eq!(act.peers[0].name, "LoopbackP2");
                    break;
                }
            }
            assert!(seen, "expected real IPv6 [::1] loopback peer packet");
            update_camera_cache(
                [100.0, 185.0, 11.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                65.0,
            );
            let tags = project_peer_nametags(1920.0, 1080.0);
            assert!(!tags.is_empty());
        }
        let _ = leave_lobby();
        assert!(!is_active());
        assert_eq!(status().peer_count, 0);
    }
}

/// The cars shown for other players.
pub fn peer_vehicle_ptrs() -> Vec<u64> {
    let rt = COOP_RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    rt.peers.iter().map(|p| p.spawned_veh_ptr).filter(|&v| v > 0x10000).collect()
}
