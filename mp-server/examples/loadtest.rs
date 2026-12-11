// SPDX-License-Identifier: GPL-3.0-or-later
//! Headless UDP load-testing tool for `gottwoapples-mp-server` (protocol v3).
//!
//! Spawns `N` simulated v3 clients multiplexed across a small pool of OS threads (non-blocking
//! `UdpSocket`s, zero extra dependencies) and measures joins/refusals, per-client RX/TX rates,
//! round-trip ping, end-to-end relay latency, packet drops/reordering, and distance-tiered
//! `PlayerPose` relay rates.
//!
//! Safety: refuses non-loopback targets so it can never accidentally hit a public server.
//!
//! Example:
//! ```text
//! cargo run --release -p gottwoapples-mp-server --example loadtest -- \
//!     --bots 100 --secs 120 --addr 127.0.0.1:21020
//! ```

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use gottwoapples_mp_proto::{
    BoneRotation, Bye, ByeReason, ClothingPartPose, DriverInputs, EventPayload, Hello,
    MAX_PACKET_SIZE, MP_VERSION, POSE_KEYFRAME_INTERVAL, Packet, PacketType, Payload,
    PedLooksItem, PedLooksState, Ping, PlayerDiscreteState, PlayerPoseMsg, PlayerState,
    PlayerStateMsg, Pong, RefuseReason, ReliableChannel, RootPoseData, VehicleClass,
    VehicleControls, VehicleLooksPart, VehicleLooksState, VehicleRadio, VehicleState, caps,
    math::{quat_from_heading, vec3_dist},
    pflag, pose_flag, seq_newer, vflag, vlook_flag,
};
use gottwoapples_mp_server::{
    PoseRelayTier, PoseRelayTiers, RosterAssembler, SessionEvent, decode_session_event,
};

const HELLO_RESEND_INTERVAL: Duration = Duration::from_millis(250);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const LOST_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(1);
const MAINT_INTERVAL: Duration = Duration::from_millis(20);
const MAX_TRACKED_PLAYER_ID: usize = 512;
const MAX_PENDING_PINGS: usize = 256;

const USAGE: &str = "\
loadtest: headless protocol v3 load generator for a LOCAL gottwoapples-mp-server

Usage:
  loadtest [OPTIONS]

Options:
  --addr <IP:PORT>      Local server UDP address (must be loopback, default: 127.0.0.1:27460)
  --bots <N>            Number of simulated bots to spawn (default: 100)
  --secs <S>            Total run duration in seconds (default: 120)
  --threads <T>         Worker threads multiplexing all bots (default: 6)
  --tick-hz <HZ>        PlayerState / VehicleState / PlayerPose send rate (default: 30)
  --stagger-ms <MS>     Delay between consecutive bot initial HELLO packets (default: 5)
  --interval-secs <S>   Periodic live status print interval in seconds (default: 10)
  --no-pose             Disable PlayerPose transmission (for A/B comparison)
  --help, -h            Show this help message";

#[derive(Clone, Debug)]
struct Args {
    addr: SocketAddr,
    bots: usize,
    secs: u64,
    threads: usize,
    tick_hz: u32,
    stagger_ms: u64,
    interval_secs: u64,
    enable_pose: bool,
}

fn parse_args() -> Args {
    let mut addr: SocketAddr = SocketAddr::from((Ipv4Addr::LOCALHOST, 27460));
    let mut bots: usize = 100;
    let mut secs: u64 = 120;
    let mut threads: usize = 6;
    let mut tick_hz: u32 = 30;
    let mut stagger_ms: u64 = 5;
    let mut interval_secs: u64 = 10;
    let mut enable_pose = true;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut val = |what: &str| {
            it.next().unwrap_or_else(|| {
                eprintln!("{arg} requires {what}\n\n{USAGE}");
                std::process::exit(2);
            })
        };
        match arg.as_str() {
            "--addr" => {
                let s = val("an IP:PORT");
                addr = s.parse().unwrap_or_else(|e| {
                    eprintln!("Invalid --addr '{s}': {e}");
                    std::process::exit(2);
                });
            }
            "--bots" => {
                let s = val("a bot count");
                bots = s.parse().unwrap_or_else(|_| {
                    eprintln!("Invalid --bots '{s}'");
                    std::process::exit(2);
                });
            }
            "--secs" => {
                let s = val("duration seconds");
                secs = s.parse().unwrap_or_else(|_| {
                    eprintln!("Invalid --secs '{s}'");
                    std::process::exit(2);
                });
            }
            "--threads" => {
                let s = val("a thread count");
                threads = s.parse().unwrap_or_else(|_| {
                    eprintln!("Invalid --threads '{s}'");
                    std::process::exit(2);
                });
            }
            "--tick-hz" => {
                let s = val("Hz");
                tick_hz = s.parse().unwrap_or_else(|_| {
                    eprintln!("Invalid --tick-hz '{s}'");
                    std::process::exit(2);
                });
            }
            "--stagger-ms" => {
                let s = val("milliseconds");
                stagger_ms = s.parse().unwrap_or_else(|_| {
                    eprintln!("Invalid --stagger-ms '{s}'");
                    std::process::exit(2);
                });
            }
            "--interval-secs" => {
                let s = val("seconds");
                interval_secs = s.parse().unwrap_or_else(|_| {
                    eprintln!("Invalid --interval-secs '{s}'");
                    std::process::exit(2);
                });
            }
            "--no-pose" => enable_pose = false,
            "--help" | "-h" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => {
                eprintln!("Unknown argument: {other}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    if !addr.ip().is_loopback() {
        eprintln!(
            "Refusing non-loopback target {addr}: loadtest must ONLY target a local server (127.0.0.1 / ::1)."
        );
        std::process::exit(2);
    }
    if bots == 0 || secs == 0 || tick_hz == 0 {
        eprintln!("--bots, --secs, and --tick-hz must all be >= 1.");
        std::process::exit(2);
    }
    threads = threads.clamp(1, bots);

    Args { addr, bots, secs, threads, tick_hz, stagger_ms, interval_secs, enable_pose }
}

// ---------------------------------------------------------------------------
// Shared player state/profiles for exact tier-rate accounting
// ---------------------------------------------------------------------------

struct AtomicPosSlot {
    active: AtomicBool,
    x: AtomicU32,
    y: AtomicU32,
    z: AtomicU32,
}

impl AtomicPosSlot {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            x: AtomicU32::new(0),
            y: AtomicU32::new(0),
            z: AtomicU32::new(0),
        }
    }
}

struct SharedWorld {
    slots: Vec<AtomicPosSlot>,
    profiles: RwLock<Vec<Option<MotionProfile>>>,
}

impl SharedWorld {
    fn new() -> Self {
        let mut slots = Vec::with_capacity(MAX_TRACKED_PLAYER_ID);
        for _ in 0..MAX_TRACKED_PLAYER_ID {
            slots.push(AtomicPosSlot::new());
        }
        Self {
            slots,
            profiles: RwLock::new(vec![None; MAX_TRACKED_PLAYER_ID]),
        }
    }

    fn register(&self, player_id: u16, profile: MotionProfile, pos: [f32; 3]) {
        let idx = usize::from(player_id);
        if idx < self.slots.len() {
            if let Ok(mut guard) = self.profiles.write() {
                guard[idx] = Some(profile);
            }
            self.set_pos(player_id, pos);
        }
    }

    #[inline]
    fn set_pos(&self, player_id: u16, pos: [f32; 3]) {
        let idx = usize::from(player_id);
        if idx < self.slots.len() {
            let s = &self.slots[idx];
            s.x.store(pos[0].to_bits(), Ordering::Relaxed);
            s.y.store(pos[1].to_bits(), Ordering::Relaxed);
            s.z.store(pos[2].to_bits(), Ordering::Relaxed);
            s.active.store(true, Ordering::Release);
        }
    }

    #[inline]
    fn clear(&self, player_id: u16) {
        let idx = usize::from(player_id);
        if idx < self.slots.len() {
            self.slots[idx].active.store(false, Ordering::Release);
        }
    }

    #[inline]
    fn profile_of(&self, player_id: u16) -> Option<MotionProfile> {
        let idx = usize::from(player_id);
        if idx < MAX_TRACKED_PLAYER_ID
            && let Ok(guard) = self.profiles.read()
        {
            return guard[idx];
        }
        None
    }

    fn snapshot_active(&self) -> Vec<(u16, [f32; 3])> {
        let mut out = Vec::with_capacity(64);
        for (id, s) in self.slots.iter().enumerate() {
            if s.active.load(Ordering::Acquire) {
                out.push((
                    id as u16,
                    [
                        f32::from_bits(s.x.load(Ordering::Relaxed)),
                        f32::from_bits(s.y.load(Ordering::Relaxed)),
                        f32::from_bits(s.z.load(Ordering::Relaxed)),
                    ],
                ));
            }
        }
        out
    }
}

struct LiveCounters {
    admitted: AtomicUsize,
    refused: AtomicUsize,
    connected_now: AtomicUsize,
    kicks: AtomicUsize,
    server_timeouts: AtomicUsize,
    client_timeouts: AtomicUsize,
    rx_bytes: AtomicU64,
    tx_bytes: AtomicU64,
    rx_pkts: AtomicU64,
    tx_pkts: AtomicU64,
    // Interval RTT & relay latency trackers (reset on each live print)
    rtt_sum_us: AtomicU64,
    rtt_cnt: AtomicU64,
    rtt_max_us: AtomicU64,
    relay_lat_sum_ms: AtomicU64,
    relay_lat_cnt: AtomicU64,
    relay_lat_max_ms: AtomicU64,
}

impl LiveCounters {
    fn new() -> Self {
        Self {
            admitted: AtomicUsize::new(0),
            refused: AtomicUsize::new(0),
            connected_now: AtomicUsize::new(0),
            kicks: AtomicUsize::new(0),
            server_timeouts: AtomicUsize::new(0),
            client_timeouts: AtomicUsize::new(0),
            rx_bytes: AtomicU64::new(0),
            tx_bytes: AtomicU64::new(0),
            rx_pkts: AtomicU64::new(0),
            tx_pkts: AtomicU64::new(0),
            rtt_sum_us: AtomicU64::new(0),
            rtt_cnt: AtomicU64::new(0),
            rtt_max_us: AtomicU64::new(0),
            relay_lat_sum_ms: AtomicU64::new(0),
            relay_lat_cnt: AtomicU64::new(0),
            relay_lat_max_ms: AtomicU64::new(0),
        }
    }

    #[inline]
    fn record_rtt(&self, us: u64) {
        self.rtt_sum_us.fetch_add(us, Ordering::Relaxed);
        self.rtt_cnt.fetch_add(1, Ordering::Relaxed);
        self.rtt_max_us.fetch_max(us, Ordering::Relaxed);
    }

    #[inline]
    fn record_relay_lat(&self, ms: u64) {
        self.relay_lat_sum_ms.fetch_add(ms, Ordering::Relaxed);
        self.relay_lat_cnt.fetch_add(1, Ordering::Relaxed);
        self.relay_lat_max_ms.fetch_max(ms, Ordering::Relaxed);
    }

    fn take_interval_lat(&self) -> (f64, f64, f64, u64) {
        let rsum = self.rtt_sum_us.swap(0, Ordering::Relaxed);
        let rcnt = self.rtt_cnt.swap(0, Ordering::Relaxed);
        let rmax = self.rtt_max_us.swap(0, Ordering::Relaxed);
        let lsum = self.relay_lat_sum_ms.swap(0, Ordering::Relaxed);
        let lcnt = self.relay_lat_cnt.swap(0, Ordering::Relaxed);
        let lmax = self.relay_lat_max_ms.swap(0, Ordering::Relaxed);
        let rtt_avg_ms = if rcnt > 0 { (rsum as f64 / rcnt as f64) / 1000.0 } else { 0.0 };
        let rtt_max_ms = rmax as f64 / 1000.0;
        let lat_avg_ms = if lcnt > 0 { lsum as f64 / lcnt as f64 } else { 0.0 };
        (rtt_avg_ms, rtt_max_ms, lat_avg_ms, lmax)
    }
}

// ---------------------------------------------------------------------------
// Spatial motion & role definitions
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SpatialGroup {
    CloseCluster,
    MidRing,
    FarRing,
    OuterCulled,
}

impl SpatialGroup {
    fn label(self) -> &'static str {
        match self {
            Self::CloseCluster => "Close cluster (<=25m)",
            Self::MidRing => "Mid ring (38-46m)",
            Self::FarRing => "Far ring (78-102m)",
            Self::OuterCulled => "Outer spread (160-480m)",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct MotionProfile {
    group: SpatialGroup,
    orbit_radius_m: f32,
    base_angle_rad: f32,
    angular_speed_rad_s: f32,
    speed_m_s: f32,
    z_m: f32,
    is_driver: bool,
    model_hash: u64,
}

impl MotionProfile {
    fn for_admitted_rank(rank: usize) -> Self {
        let model_hash = if rank % 2 == 0 {
            0xFBF1_DAE4_1545_B75D // Jason
        } else {
            0x6B13_B6B4_3F95_9856 // Lucia
        };

        if rank < 20 {
            // 20 bots within <= 21 m diameter of each other (every intra-cluster pair <= 25 m).
            let (radius, speed, is_driver) = if rank < 8 {
                (4.5, 2.2, false)
            } else if rank < 18 {
                (9.2, 4.0, false)
            } else {
                // 2 slow cruisers on cluster rim so close-range vehicle sync is also exercised.
                (10.2, 7.5, true)
            };
            let base_angle = (rank as f32) * std::f32::consts::TAU / 20.0;
            Self {
                group: SpatialGroup::CloseCluster,
                orbit_radius_m: radius,
                base_angle_rad: base_angle,
                angular_speed_rad_s: speed / radius,
                speed_m_s: speed,
                z_m: 10.0,
                is_driver,
                model_hash,
            }
        } else if rank < 32 {
            // 12 bots in Mid ring: 38..46 m from origin -> 28..56 m from Close cluster.
            let local = rank - 20;
            let radius = 38.0 + (local % 4) as f32 * 2.5;
            let is_driver = local % 3 == 0; // 4 drivers
            let speed = if is_driver { 18.0 } else { 3.5 };
            let base_angle = (local as f32) * std::f32::consts::TAU / 12.0;
            Self {
                group: SpatialGroup::MidRing,
                orbit_radius_m: radius,
                base_angle_rad: base_angle,
                angular_speed_rad_s: speed / radius,
                speed_m_s: speed,
                z_m: 10.0,
                is_driver,
                model_hash,
            }
        } else if rank < 46 {
            // 14 bots in Far ring: 78..102 m from origin -> 68..112 m from Close cluster.
            let local = rank - 32;
            let radius = 78.0 + (local % 5) as f32 * 6.0;
            let is_driver = local < 6; // 6 drivers
            let speed = if is_driver { 26.0 } else { 4.2 };
            let base_angle = (local as f32) * std::f32::consts::TAU / 14.0;
            Self {
                group: SpatialGroup::FarRing,
                orbit_radius_m: radius,
                base_angle_rad: base_angle,
                angular_speed_rad_s: speed / radius,
                speed_m_s: speed,
                z_m: 10.0,
                is_driver,
                model_hash,
            }
        } else {
            // Remaining bots (18 when max_players=64) spread across 160..480 m (>120 m culled).
            let local = rank - 46;
            let radius = 160.0 + ((local * 37) % 320) as f32;
            let is_driver = local % 9 < 5; // ~10 drivers out of 18 -> 22/64 = 34.4% total
            let speed = if is_driver { 34.0 } else { 3.8 };
            let base_angle = (local as f32) * 1.17;
            Self {
                group: SpatialGroup::OuterCulled,
                orbit_radius_m: radius,
                base_angle_rad: base_angle,
                angular_speed_rad_s: speed / radius,
                speed_m_s: speed,
                z_m: 10.0,
                is_driver,
                model_hash,
            }
        }
    }

    fn kinematics(&self, t_sec: f32) -> ([f32; 3], [f32; 3], f32) {
        let angle = self.base_angle_rad + self.angular_speed_rad_s * t_sec;
        let (sin_a, cos_a) = angle.sin_cos();
        let pos = [self.orbit_radius_m * cos_a, self.orbit_radius_m * sin_a, self.z_m];
        let vel = [-self.speed_m_s * sin_a, self.speed_m_s * cos_a, 0.0];
        let heading_deg = vel[1].atan2(vel[0]).to_degrees().rem_euclid(360.0);
        (pos, vel, heading_deg)
    }
}

// ---------------------------------------------------------------------------
// Per-bot state and metrics
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum JoinOutcome {
    Pending,
    Admitted { join_ms: f64 },
    Refused { reason: RefuseReason, message: String },
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BotPhase {
    WaitingStart,
    Connecting,
    Connected,
    Finished,
}

#[derive(Default, Clone, Debug)]
struct PacketBreakdown {
    player_state_pkts: u64,
    player_state_bytes: u64,
    player_pose_pkts: u64,
    player_pose_bytes: u64,
    vehicle_state_pkts: u64,
    vehicle_state_bytes: u64,
    reliable_pkts: u64,
    reliable_bytes: u64,
    ping_pong_pkts: u64,
    ping_pong_bytes: u64,
    ack_only_pkts: u64,
    ack_only_bytes: u64,
    control_pkts: u64,
    control_bytes: u64,
}

impl PacketBreakdown {
    fn record(&mut self, ty: PacketType, bytes: usize) {
        let b = bytes as u64;
        match ty {
            PacketType::PlayerState => {
                self.player_state_pkts += 1;
                self.player_state_bytes += b;
            }
            PacketType::PlayerPose => {
                self.player_pose_pkts += 1;
                self.player_pose_bytes += b;
            }
            PacketType::VehicleState => {
                self.vehicle_state_pkts += 1;
                self.vehicle_state_bytes += b;
            }
            PacketType::ReliableEvents => {
                self.reliable_pkts += 1;
                self.reliable_bytes += b;
            }
            PacketType::Ping | PacketType::Pong => {
                self.ping_pong_pkts += 1;
                self.ping_pong_bytes += b;
            }
            PacketType::AckOnly => {
                self.ack_only_pkts += 1;
                self.ack_only_bytes += b;
            }
            _ => {
                self.control_pkts += 1;
                self.control_bytes += b;
            }
        }
    }

    fn merge(&mut self, other: &Self) {
        self.player_state_pkts += other.player_state_pkts;
        self.player_state_bytes += other.player_state_bytes;
        self.player_pose_pkts += other.player_pose_pkts;
        self.player_pose_bytes += other.player_pose_bytes;
        self.vehicle_state_pkts += other.vehicle_state_pkts;
        self.vehicle_state_bytes += other.vehicle_state_bytes;
        self.reliable_pkts += other.reliable_pkts;
        self.reliable_bytes += other.reliable_bytes;
        self.ping_pong_pkts += other.ping_pong_pkts;
        self.ping_pong_bytes += other.ping_pong_bytes;
        self.ack_only_pkts += other.ack_only_pkts;
        self.ack_only_bytes += other.ack_only_bytes;
        self.control_pkts += other.control_pkts;
        self.control_bytes += other.control_bytes;
    }
}

#[derive(Default, Clone, Debug)]
struct TierStats {
    poses_rx: u64,
    bytes_rx: u64,
    with_clothing: u64,
}

#[derive(Default, Clone, Debug)]
struct StreamLatencyStats {
    samples_ms: Vec<u32>,
    out_of_order: u64,
    late_over_50ms: u64,
    late_over_100ms: u64,
}

#[derive(Clone, Debug)]
struct BotReport {
    group: Option<SpatialGroup>,
    is_driver: bool,
    join_outcome: JoinOutcome,
    connected_at_end: bool,
    kicked: bool,
    server_timed_out: bool,
    client_timed_out: bool,
    other_disconnect: Option<String>,
    decode_errors: u64,
    send_errors: u64,
    // Steady-state counters (measured strictly inside [steady_start, end])
    steady_rx_bytes: u64,
    steady_tx_bytes: u64,
    steady_rx_pkts: u64,
    steady_tx_pkts: u64,
    steady_rx_by_type: PacketBreakdown,
    steady_tx_by_type: PacketBreakdown,
    // Pings (steady-state)
    pings_sent: u64,
    pongs_rx: u64,
    ping_rtt_us: Vec<u64>,
    // Relay latency & ordering (steady-state)
    ps_lat: StreamLatencyStats,
    vs_lat: StreamLatencyStats,
    pose_lat: StreamLatencyStats,
    // Close-core (<= 20 m) pose sequence gap tracking
    close_pose_expected_seqs: u64,
    close_pose_dropped_seqs: u64,
    // Distance-tiered pose stats (Close=0, Mid=1, Far=2, Culled=3)
    tier_stats: [TierStats; 4],
    // Reliable stats
    reliable_enqueued: u64,
    reliable_tx_pkts: u64,
    reliable_retransmits: u64,
    max_reliable_pending: usize,
    roster_updates_rx: u64,
    chat_rx: u64,
    ped_looks_rx: u64,
    veh_looks_rx: u64,
}

struct Bot {
    idx: usize,
    name: String,
    sock: UdpSocket,
    server: SocketAddr,
    nonce: u32,
    phase: BotPhase,
    join_outcome: JoinOutcome,
    start_at: Instant,
    connect_started: Option<Instant>,
    next_hello_at: Instant,

    // Connected state
    player_id: u16,
    session_token: u32,
    negotiated_caps: u32,
    profile: Option<MotionProfile>,
    vehicle_net_id: u32,
    cur_pos: [f32; 3],
    reliable: ReliableChannel,
    roster_asm: RosterAssembler,

    last_rx: Instant,
    next_tick_at: Instant,
    next_maint_at: Instant,
    next_ping_at: Instant,
    next_chat_at: Instant,
    next_looks_at: Instant,
    looks_version: u32,
    chat_seq: u32,
    pose_seq: u16,
    pose_frame: u32,
    last_radio_tick: u32,
    // Track all recent in-flight client pings so multi-second server queue delays still yield true RTT.
    pending_pings: VecDeque<(u32, Instant, bool)>,
    next_ping_nonce: u32,

    // Ordering trackers per remote sender
    last_ps_seq: HashMap<u16, u16>,
    last_vs_seq: HashMap<u32, u16>,
    last_pose_seq: HashMap<u16, u16>,
    last_close_pose_seq: HashMap<u16, u16>,
    sample_stride: u64,

    // Pre-allocated bone vectors to keep bot CPU negligible
    kf_bones: Vec<BoneRotation>,
    delta_bones: Vec<BoneRotation>,
    clothing_parts: Vec<ClothingPartPose>,

    // Metrics
    report: BotReport,
}

fn tier_idx(tier: PoseRelayTier) -> usize {
    match tier {
        PoseRelayTier::Close => 0,
        PoseRelayTier::Mid => 1,
        PoseRelayTier::Far => 2,
        PoseRelayTier::Culled => 3,
    }
}

impl Bot {
    fn new(idx: usize, server: SocketAddr, start_at: Instant) -> Self {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind bot UDP socket");
        sock.set_nonblocking(true).expect("set bot UDP nonblocking");

        let kf_bones: Vec<BoneRotation> = (0..136u16)
            .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
            .collect();
        let delta_bones: Vec<BoneRotation> = (0..120u16)
            .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
            .collect();
        let clothing_parts = vec![
            ClothingPartPose {
                part_hash: 0xC107_0001,
                bones: (0..10u16)
                    .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                    .collect(),
            },
            ClothingPartPose {
                part_hash: 0xC107_0002,
                bones: (0..10u16)
                    .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                    .collect(),
            },
        ];

        Self {
            idx,
            name: format!("Bot-{idx:03}"),
            sock,
            server,
            nonce: ((idx as u32 + 1).wrapping_mul(0x9E37_79B9) ^ 0xA5A5_1234).max(1),
            phase: BotPhase::WaitingStart,
            join_outcome: JoinOutcome::Pending,
            start_at,
            connect_started: None,
            next_hello_at: start_at,
            player_id: 0,
            session_token: 0,
            negotiated_caps: 0,
            profile: None,
            vehicle_net_id: 0,
            cur_pos: [0.0; 3],
            reliable: ReliableChannel::new(),
            roster_asm: RosterAssembler::new(),
            last_rx: start_at,
            next_tick_at: start_at,
            next_maint_at: start_at,
            next_ping_at: start_at,
            next_chat_at: start_at,
            next_looks_at: start_at,
            looks_version: 0,
            chat_seq: 0,
            pose_seq: 0,
            pose_frame: 0,
            last_radio_tick: 0,
            pending_pings: VecDeque::with_capacity(64),
            next_ping_nonce: 1,
            last_ps_seq: HashMap::new(),
            last_vs_seq: HashMap::new(),
            last_pose_seq: HashMap::new(),
            last_close_pose_seq: HashMap::new(),
            sample_stride: 0,
            kf_bones,
            delta_bones,
            clothing_parts,
            report: BotReport {
                group: None,
                is_driver: false,
                join_outcome: JoinOutcome::Pending,
                connected_at_end: false,
                kicked: false,
                server_timed_out: false,
                client_timed_out: false,
                other_disconnect: None,
                decode_errors: 0,
                send_errors: 0,
                steady_rx_bytes: 0,
                steady_tx_bytes: 0,
                steady_rx_pkts: 0,
                steady_tx_pkts: 0,
                steady_rx_by_type: PacketBreakdown::default(),
                steady_tx_by_type: PacketBreakdown::default(),
                pings_sent: 0,
                pongs_rx: 0,
                ping_rtt_us: Vec::with_capacity(128),
                ps_lat: StreamLatencyStats::default(),
                vs_lat: StreamLatencyStats::default(),
                pose_lat: StreamLatencyStats::default(),
                close_pose_expected_seqs: 0,
                close_pose_dropped_seqs: 0,
                tier_stats: Default::default(),
                reliable_enqueued: 0,
                reliable_tx_pkts: 0,
                reliable_retransmits: 0,
                max_reliable_pending: 0,
                roster_updates_rx: 0,
                chat_rx: 0,
                ped_looks_rx: 0,
                veh_looks_rx: 0,
            },
        }
    }

    #[inline]
    fn now_ms(epoch: Instant, now: Instant) -> u64 {
        now.saturating_duration_since(epoch).as_millis() as u64
    }

    fn send_encoded(
        &mut self,
        pkt_type: PacketType,
        bytes: &[u8],
        in_steady: bool,
        live: &LiveCounters,
    ) -> bool {
        match self.sock.send_to(bytes, self.server) {
            Ok(_) => {
                live.tx_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                live.tx_pkts.fetch_add(1, Ordering::Relaxed);
                if in_steady {
                    self.report.steady_tx_bytes += bytes.len() as u64;
                    self.report.steady_tx_pkts += 1;
                    self.report.steady_tx_by_type.record(pkt_type, bytes.len());
                }
                true
            }
            Err(_) => {
                self.report.send_errors += 1;
                false
            }
        }
    }

    fn send_packet(
        &mut self,
        payload: Payload,
        epoch: Instant,
        now: Instant,
        in_steady: bool,
        live: &LiveCounters,
    ) -> bool {
        let ptype = payload.packet_type();
        let hdr = self.reliable.build_header(ptype, Self::now_ms(epoch, now));
        let pkt = Packet { header: hdr, payload };
        match pkt.encode() {
            Ok(bytes) => self.send_encoded(ptype, &bytes, in_steady, live),
            Err(_) => {
                self.report.send_errors += 1;
                false
            }
        }
    }

    fn record_pending_ping(&mut self, nonce: u32, sent_at: Instant, in_steady: bool) {
        if self.pending_pings.len() >= MAX_PENDING_PINGS {
            self.pending_pings.pop_front();
        }
        self.pending_pings.push_back((nonce, sent_at, in_steady));
    }

    fn flush_reliable(
        &mut self,
        epoch: Instant,
        now: Instant,
        in_steady: bool,
        live: &LiveCounters,
        is_resend_pass: bool,
    ) {
        let now_ms = Self::now_ms(epoch, now);
        let pkts = self.reliable.poll_send(now_ms);
        let pending = self.reliable.pending_count();
        if pending > self.report.max_reliable_pending {
            self.report.max_reliable_pending = pending;
        }
        for pkt in pkts {
            if let Ok(bytes) = pkt.encode()
                && self.send_encoded(PacketType::ReliableEvents, &bytes, in_steady, live)
            {
                self.report.reliable_tx_pkts += 1;
                if is_resend_pass {
                    self.report.reliable_retransmits += 1;
                }
            }
        }
    }

    fn enqueue_and_flush_reliable(
        &mut self,
        payload: EventPayload,
        epoch: Instant,
        now: Instant,
        in_steady: bool,
        live: &LiveCounters,
    ) {
        self.reliable.enqueue(self.player_id, payload);
        self.report.reliable_enqueued += 1;
        self.flush_reliable(epoch, now, in_steady, live, false);
    }

    fn build_ped_looks(&mut self) -> PedLooksState {
        self.looks_version += 1;
        let base = (self.idx as u32).wrapping_mul(0x0101_0101) ^ self.looks_version;
        let items = (0..12u32)
            .map(|i| PedLooksItem {
                item_hash: 0x1000_0000 + base.wrapping_add(i * 17),
                var_hash: 0x2000_0000 + i,
                category_hash: 0x3000_0000 + i,
            })
            .collect();
        PedLooksState {
            version: self.looks_version,
            outfit_hash: 0x00AA_BB00 + (self.idx as u32),
            items,
        }
    }

    fn build_vehicle_looks(&mut self) -> VehicleLooksState {
        let parts = (0..10u32)
            .map(|i| VehicleLooksPart {
                slot_hash: 0x805D_8F00 + i,
                item_hash: 0x9000_0000 + (self.idx as u32) * 32 + i,
            })
            .collect();
        VehicleLooksState {
            net_id: self.vehicle_net_id,
            version: self.looks_version.max(1),
            model: 0x0B0B_CAFE_1234_0000 + (self.idx as u64 % 8),
            kit: 0x0010_0001,
            preset: 0x0020_0001,
            flags: vlook_flag::PARTS_COMPLETE,
            parts,
            extras_mask: Some(0x0F),
            dirt_level: Some(32),
        }
    }

    fn step_rx(
        &mut self,
        buf: &mut [u8],
        epoch: Instant,
        steady_start: Instant,
        admitted_rank: &AtomicUsize,
        world: &SharedWorld,
        live: &LiveCounters,
        tiers: &PoseRelayTiers,
        tick_interval: Duration,
    ) -> bool {
        if self.phase == BotPhase::WaitingStart || self.phase == BotPhase::Finished {
            return false;
        }
        let mut did_work = false;
        for _ in 0..256 {
            let n = match self.sock.recv_from(buf) {
                Ok((n, src)) if src == self.server && n <= MAX_PACKET_SIZE => n,
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::ConnectionReset => continue,
                Err(_) => break,
            };
            did_work = true;
            let now = Instant::now();
            let in_steady = now >= steady_start;
            live.rx_bytes.fetch_add(n as u64, Ordering::Relaxed);
            live.rx_pkts.fetch_add(1, Ordering::Relaxed);

            let pkt = match Packet::decode(&buf[..n]) {
                Ok(p) => p,
                Err(_) => {
                    self.report.decode_errors += 1;
                    continue;
                }
            };
            if in_steady {
                self.report.steady_rx_bytes += n as u64;
                self.report.steady_rx_pkts += 1;
                self.report.steady_rx_by_type.record(pkt.header.packet_type, n);
            }

            let rx_ms = Self::now_ms(epoch, now);

            match pkt.payload {
                Payload::Welcome(w) => {
                    if self.phase == BotPhase::Connecting && w.nonce == self.nonce {
                        self.reliable.process_header(&pkt.header, rx_ms);
                        self.player_id = w.player_id;
                        self.session_token = w.session_token;
                        self.negotiated_caps = w.caps;
                        let rank = admitted_rank.fetch_add(1, Ordering::Relaxed);
                        let profile = MotionProfile::for_admitted_rank(rank);
                        self.profile = Some(profile);
                        self.report.group = Some(profile.group);
                        self.report.is_driver = profile.is_driver;
                        self.vehicle_net_id = 10_000 + u32::from(w.player_id);
                        let t_sec = now.saturating_duration_since(epoch).as_secs_f32();
                        let (init_pos, _, _) = profile.kinematics(t_sec);
                        self.cur_pos = init_pos;
                        world.register(self.player_id, profile, init_pos);

                        let join_ms = self
                            .connect_started
                            .map_or(0.0, |s| now.saturating_duration_since(s).as_secs_f64() * 1000.0);
                        self.join_outcome = JoinOutcome::Admitted { join_ms };
                        self.phase = BotPhase::Connected;
                        self.last_rx = now;
                        let phase_off = Duration::from_micros(
                            ((rank as u64) * tick_interval.as_micros() as u64) / 64,
                        );
                        self.next_tick_at = now + phase_off;
                        self.next_maint_at = now + MAINT_INTERVAL;
                        self.next_ping_at = now + Duration::from_millis(200 + (rank as u64 % 50) * 16);
                        self.next_chat_at = now + Duration::from_secs(4 + (rank as u64 % 15));
                        self.next_looks_at = now + Duration::from_millis(600 + (rank as u64 % 25) * 80);

                        live.admitted.fetch_add(1, Ordering::Relaxed);
                        live.connected_now.fetch_add(1, Ordering::Relaxed);

                        // Send initial Ping right after Welcome (mirroring mp/src/net/mod.rs).
                        let pnonce = self.next_ping_nonce;
                        self.next_ping_nonce = self.next_ping_nonce.wrapping_add(1).max(1);
                        self.record_pending_ping(pnonce, now, false);
                        self.send_packet(
                            Payload::Ping(Ping { client_time_ms: rx_ms as u32, nonce: pnonce }),
                            epoch,
                            now,
                            in_steady,
                            live,
                        );
                    }
                }
                Payload::Refuse(r) => {
                    self.reliable.process_header(&pkt.header, rx_ms);
                    if self.phase == BotPhase::Connecting {
                        self.join_outcome = JoinOutcome::Refused {
                            reason: r.reason,
                            message: r.display_message().to_owned(),
                        };
                        live.refused.fetch_add(1, Ordering::Relaxed);
                        self.phase = BotPhase::Finished;
                    } else if self.phase == BotPhase::Connected {
                        if r.reason == RefuseReason::Kicked {
                            self.report.kicked = true;
                            live.kicks.fetch_add(1, Ordering::Relaxed);
                        } else {
                            self.report.other_disconnect = Some(format!(
                                "Refuse({:?}): {}",
                                r.reason,
                                r.display_message()
                            ));
                        }
                        self.disconnect_connected(world, live);
                    }
                    break;
                }
                Payload::Bye(b) => {
                    if self.phase == BotPhase::Connected {
                        self.reliable.process_header(&pkt.header, rx_ms);
                        match b.reason {
                            ByeReason::Kicked => {
                                self.report.kicked = true;
                                live.kicks.fetch_add(1, Ordering::Relaxed);
                            }
                            ByeReason::Timeout => {
                                self.report.server_timed_out = true;
                                live.server_timeouts.fetch_add(1, Ordering::Relaxed);
                            }
                            other => {
                                self.report.other_disconnect = Some(format!("Bye({other:?})"));
                            }
                        }
                        self.disconnect_connected(world, live);
                    }
                    break;
                }
                Payload::Ping(ping) => {
                    if self.phase == BotPhase::Connected {
                        self.last_rx = now;
                        self.reliable.process_header(&pkt.header, rx_ms);
                        let ts = rx_ms as u32;
                        self.send_packet(
                            Payload::Pong(Pong {
                                client_time_ms: ping.client_time_ms,
                                server_rx_ms: ts,
                                server_tx_ms: ts,
                                nonce: ping.nonce,
                            }),
                            epoch,
                            now,
                            in_steady,
                            live,
                        );
                    }
                }
                Payload::Pong(pong) => {
                    if self.phase == BotPhase::Connected {
                        self.last_rx = now;
                        self.reliable.process_header(&pkt.header, rx_ms);
                        if let Some(pos_idx) = self
                            .pending_pings
                            .iter()
                            .position(|&(n, _, _)| n == pong.nonce)
                        {
                            let (_, sent_at, sent_in_steady) =
                                self.pending_pings.remove(pos_idx).unwrap();
                            let rtt_us = now.saturating_duration_since(sent_at).as_micros() as u64;
                            live.record_rtt(rtt_us);
                            if sent_in_steady {
                                self.report.pongs_rx += 1;
                                self.report.ping_rtt_us.push(rtt_us);
                            }
                        }
                    }
                }
                Payload::AckOnly => {
                    if self.phase == BotPhase::Connected {
                        self.last_rx = now;
                        self.reliable.process_header(&pkt.header, rx_ms);
                    }
                }
                Payload::ReliableEvents(msg) => {
                    if self.phase == BotPhase::Connected {
                        self.last_rx = now;
                        let delivered = self.reliable.on_receive(&pkt.header, &msg.events, rx_ms);
                        for ev in delivered {
                            if let Some(sev) = decode_session_event(&ev) {
                                if let SessionEvent::RosterPart {
                                    generation,
                                    part,
                                    parts,
                                    entries,
                                } = sev
                                    && self.roster_asm.push(generation, part, parts, entries).is_some()
                                    && in_steady
                                {
                                    self.report.roster_updates_rx += 1;
                                }
                            } else if in_steady {
                                match ev.payload {
                                    EventPayload::Chat { .. } => self.report.chat_rx += 1,
                                    EventPayload::PedLooks(_) => self.report.ped_looks_rx += 1,
                                    EventPayload::VehicleLooks(_) => self.report.veh_looks_rx += 1,
                                    _ => {}
                                }
                            }
                        }
                        if let Some(ack_pkt) = self.reliable.poll_ack_packet(rx_ms)
                            && let Ok(bytes) = ack_pkt.encode()
                        {
                            self.send_encoded(PacketType::AckOnly, &bytes, in_steady, live);
                        }
                    }
                }
                // Relayed unreliable states: header.seq belongs to remote sender, NOT server's ReliableChannel.
                Payload::PlayerState(msg) => {
                    if self.phase == BotPhase::Connected {
                        self.last_rx = now;
                        if in_steady {
                            let ooo = self
                                .last_ps_seq
                                .get(&msg.player_id)
                                .is_some_and(|&prev| !seq_newer(pkt.header.seq, prev));
                            if ooo {
                                self.report.ps_lat.out_of_order += 1;
                            } else {
                                self.last_ps_seq.insert(msg.player_id, pkt.header.seq);
                            }
                            let lat = (rx_ms as u32).wrapping_sub(pkt.header.timestamp_ms);
                            if lat < 300_000 {
                                self.sample_stride = self.sample_stride.wrapping_add(1);
                                if lat > 50 {
                                    self.report.ps_lat.late_over_50ms += 1;
                                }
                                if lat > 100 {
                                    self.report.ps_lat.late_over_100ms += 1;
                                }
                                if self.sample_stride & 15 == 0 {
                                    self.report.ps_lat.samples_ms.push(lat);
                                    live.record_relay_lat(u64::from(lat));
                                }
                            }
                        }
                    }
                }
                Payload::VehicleState(vstate) => {
                    if self.phase == BotPhase::Connected {
                        self.last_rx = now;
                        if in_steady {
                            let ooo = self
                                .last_vs_seq
                                .get(&vstate.net_id)
                                .is_some_and(|&prev| !seq_newer(pkt.header.seq, prev));
                            if ooo {
                                self.report.vs_lat.out_of_order += 1;
                            } else {
                                self.last_vs_seq.insert(vstate.net_id, pkt.header.seq);
                            }
                            let lat = (rx_ms as u32).wrapping_sub(pkt.header.timestamp_ms);
                            if lat < 300_000 {
                                self.sample_stride = self.sample_stride.wrapping_add(1);
                                if lat > 50 {
                                    self.report.vs_lat.late_over_50ms += 1;
                                }
                                if lat > 100 {
                                    self.report.vs_lat.late_over_100ms += 1;
                                }
                                if self.sample_stride & 7 == 0 {
                                    self.report.vs_lat.samples_ms.push(lat);
                                }
                            }
                        }
                    }
                }
                Payload::PlayerPose(msg) => {
                    if self.phase == BotPhase::Connected {
                        self.last_rx = now;
                        if in_steady {
                            let ooo = self
                                .last_pose_seq
                                .get(&msg.player_id)
                                .is_some_and(|&prev| !seq_newer(msg.pose_seq, prev));
                            if ooo {
                                self.report.pose_lat.out_of_order += 1;
                            } else {
                                self.last_pose_seq.insert(msg.player_id, msg.pose_seq);
                            }
                            let lat = (rx_ms as u32).wrapping_sub(pkt.header.timestamp_ms);
                            if lat < 300_000 {
                                self.sample_stride = self.sample_stride.wrapping_add(1);
                                if lat > 50 {
                                    self.report.pose_lat.late_over_50ms += 1;
                                }
                                if lat > 100 {
                                    self.report.pose_lat.late_over_100ms += 1;
                                }
                                if self.sample_stride & 7 == 0 {
                                    self.report.pose_lat.samples_ms.push(lat);
                                }
                            }
                            // Classify distance at the pose's capture timestamp so server queue lag
                            // does not misattribute moving cars across distance-tier boundaries.
                            if let (Some(sprof), Some(my_prof)) =
                                (world.profile_of(msg.player_id), self.profile)
                            {
                                let t_pkt = msg.sender_timestamp_ms as f32 / 1000.0;
                                let spos = sprof.kinematics(t_pkt).0;
                                let rpos = my_prof.kinematics(t_pkt).0;
                                let d = vec3_dist(spos, rpos);
                                let tier = tiers.classify(d);
                                let ts = &mut self.report.tier_stats[tier_idx(tier)];
                                ts.poses_rx += 1;
                                ts.bytes_rx += n as u64;
                                if msg.has_clothing() {
                                    ts.with_clothing += 1;
                                }
                                // Unambiguous Close-core (<= 20 m): server relays every single pose.
                                // Gaps in pose_seq directly reveal real UDP packet drops.
                                if d <= 20.0 {
                                    if let Some(&prev_seq) = self.last_close_pose_seq.get(&msg.player_id) {
                                        if seq_newer(msg.pose_seq, prev_seq) {
                                            let diff = u64::from(msg.pose_seq.wrapping_sub(prev_seq));
                                            if diff < 1000 {
                                                self.report.close_pose_expected_seqs += diff;
                                                self.report.close_pose_dropped_seqs += diff - 1;
                                            }
                                            self.last_close_pose_seq.insert(msg.player_id, msg.pose_seq);
                                        }
                                    } else {
                                        self.last_close_pose_seq.insert(msg.player_id, msg.pose_seq);
                                        self.report.close_pose_expected_seqs += 1;
                                    }
                                } else {
                                    self.last_close_pose_seq.remove(&msg.player_id);
                                }
                            }
                        }
                    }
                }
                _ => {
                    if self.phase == BotPhase::Connected {
                        self.last_rx = now;
                        self.reliable.process_header(&pkt.header, rx_ms);
                    }
                }
            }
        }
        did_work
    }

    fn disconnect_connected(&mut self, world: &SharedWorld, live: &LiveCounters) {
        if self.phase == BotPhase::Connected {
            self.phase = BotPhase::Finished;
            world.clear(self.player_id);
            live.connected_now.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn step_tx(
        &mut self,
        epoch: Instant,
        steady_start: Instant,
        world: &SharedWorld,
        live: &LiveCounters,
        tick_interval: Duration,
        enable_pose: bool,
    ) -> bool {
        let now = Instant::now();
        let in_steady = now >= steady_start;
        match self.phase {
            BotPhase::WaitingStart => {
                if now >= self.start_at {
                    self.phase = BotPhase::Connecting;
                    self.connect_started = Some(now);
                    self.next_hello_at = now;
                    return true;
                }
                false
            }
            BotPhase::Connecting => {
                if let Some(started) = self.connect_started
                    && now.saturating_duration_since(started) >= CONNECT_TIMEOUT
                {
                    self.join_outcome = JoinOutcome::TimedOut;
                    self.phase = BotPhase::Finished;
                    return true;
                }
                if now >= self.next_hello_at {
                    self.next_hello_at = now + HELLO_RESEND_INTERVAL;
                    let hello = Payload::Hello(Hello {
                        nonce: self.nonce,
                        mp_version: MP_VERSION.into(),
                        player_name: self.name.clone(),
                        caps: caps::ALL_V3,
                    });
                    self.send_packet(hello, epoch, now, false, live);
                    return true;
                }
                false
            }
            BotPhase::Connected => {
                let mut did_work = false;

                // Lost-connection check matching mp/src/net/mod.rs (10 s silence).
                if now.saturating_duration_since(self.last_rx) >= LOST_TIMEOUT {
                    self.report.client_timed_out = true;
                    live.client_timeouts.fetch_add(1, Ordering::Relaxed);
                    self.disconnect_connected(world, live);
                    return true;
                }

                // 30 Hz kinematic + pose + vehicle state tick.
                if now >= self.next_tick_at {
                    did_work = true;
                    self.next_tick_at += tick_interval;
                    if self.next_tick_at + tick_interval < now {
                        self.next_tick_at = now + tick_interval;
                    }

                    let t_sec = now.saturating_duration_since(epoch).as_secs_f32();
                    let profile = self.profile.unwrap();
                    let (pos, vel, heading_deg) = profile.kinematics(t_sec);
                    self.cur_pos = pos;
                    world.set_pos(self.player_id, pos);

                    // 1. PlayerState @ 30 Hz
                    let (flags, state_id, mbr, veh_id) = if profile.is_driver {
                        (pflag::IN_VEHICLE, PlayerDiscreteState::InVehicle, 0.0, self.vehicle_net_id)
                    } else if profile.speed_m_s > 3.0 {
                        (pflag::ON_FOOT, PlayerDiscreteState::Run, 2.0, 0)
                    } else {
                        (pflag::ON_FOOT, PlayerDiscreteState::Walk, 1.0, 0)
                    };
                    let ps = PlayerState {
                        pos,
                        vel,
                        heading_deg,
                        move_blend_ratio: mbr,
                        model_hash: profile.model_hash,
                        weapon_hash: 0,
                        flags,
                        vehicle_net_id: veh_id,
                        seat: 0,
                        state_id,
                        aim_target: None,
                    };
                    self.send_packet(
                        Payload::PlayerState(PlayerStateMsg { player_id: 0, state: ps }),
                        epoch,
                        now,
                        in_steady,
                        live,
                    );

                    // 2. VehicleState @ 30 Hz for ~1/3 drivers
                    if profile.is_driver {
                        let rot = quat_from_heading(heading_deg);
                        let include_radio = self.pose_frame.saturating_sub(self.last_radio_tick) >= 75;
                        let radio = if include_radio {
                            self.last_radio_tick = self.pose_frame;
                            Some(VehicleRadio {
                                flags: gottwoapples_mp_proto::RADIO_ENABLED
                                    | gottwoapples_mp_proto::RADIO_HAS_TRACK,
                                station_hash: 0x1234_5678,
                                track_list_hash: 0x00AB_CDEF,
                                track_sound_hash: 0x00FE_DCBA,
                                track_time_ms: Self::now_ms(epoch, now) as u32,
                                sent_server_ms: Self::now_ms(epoch, now) as u32,
                            })
                        } else {
                            None
                        };
                        let vs = VehicleState {
                            net_id: self.vehicle_net_id,
                            owner_id: 0,
                            model: 0x0B0B_CAFE_1234_0000 + (self.idx as u64 % 8),
                            class: VehicleClass::Wheeled,
                            pos,
                            rot,
                            lin_vel: vel,
                            ang_vel: [0.0, 0.0, profile.angular_speed_rad_s],
                            flags: vflag::ENGINE_ON | vflag::LIGHTS,
                            siren_state: 0,
                            health: 1000,
                            controls: VehicleControls::Driver(DriverInputs {
                                steer: 0.15,
                                throttle: 0.75,
                                brake: 0.0,
                                handbrake: false,
                            }),
                            radio,
                            doors_open: 0,
                        };
                        self.send_packet(Payload::VehicleState(vs), epoch, now, in_steady, live);
                    }

                    // 3. PlayerPose @ 30 Hz (~1 KB wire message: 1060 B keyframe every 15 frames, 962 B delta)
                    if enable_pose && (self.negotiated_caps & caps::PED_POSE) != 0 {
                        self.pose_seq = self.pose_seq.wrapping_add(1);
                        let is_kf = (self.pose_frame % u32::from(POSE_KEYFRAME_INTERVAL)) == 0;
                        self.pose_frame = self.pose_frame.wrapping_add(1);

                        let swing = (t_sec * 4.0 + self.idx as f32 * 0.37).sin() * 0.25;
                        let (s_half, c_half) = (swing * 0.5).sin_cos();
                        let anim_q = [s_half, 0.0, 0.0, c_half];
                        if is_kf {
                            for b in self.kf_bones.iter_mut().take(16) {
                                b.quat = anim_q;
                            }
                        } else {
                            for b in self.delta_bones.iter_mut().take(16) {
                                b.quat = anim_q;
                            }
                        }
                        self.clothing_parts[0].bones[0].quat = anim_q;

                        let mut pflags = if is_kf { pose_flag::KEYFRAME } else { pose_flag::DELTA }
                            | pose_flag::HAS_ROOT_QUAT;
                        if profile.is_driver {
                            pflags |= pose_flag::SEATED;
                        }
                        let ts_ms = Self::now_ms(epoch, now) as u32;
                        let pose = PlayerPoseMsg {
                            player_id: 0,
                            pose_seq: self.pose_seq,
                            sender_timestamp_ms: ts_ms,
                            model_hash: profile.model_hash,
                            bone_set_id: 0x560,
                            flags: pflags,
                            root: RootPoseData {
                                pelvis_bind_z_mm: 960,
                                pelvis_delta_m: [0.0, 0.0, 0.02 * swing],
                                root_quat: [0.0, 0.0, 0.0, 1.0],
                            },
                            bones: if is_kf {
                                self.kf_bones.clone()
                            } else {
                                self.delta_bones.clone()
                            },
                            clothing_parts: self.clothing_parts.clone(),
                        };
                        self.send_packet(Payload::PlayerPose(pose), epoch, now, in_steady, live);
                    }
                }

                // 1 Hz client Ping probe.
                if now >= self.next_ping_at {
                    did_work = true;
                    self.next_ping_at = now + PING_INTERVAL;
                    let pnonce = self.next_ping_nonce;
                    self.next_ping_nonce = self.next_ping_nonce.wrapping_add(1).max(1);
                    self.record_pending_ping(pnonce, now, in_steady);
                    if in_steady {
                        self.report.pings_sent += 1;
                    }
                    let ts_ms = Self::now_ms(epoch, now) as u32;
                    self.send_packet(
                        Payload::Ping(Ping { client_time_ms: ts_ms, nonce: pnonce }),
                        epoch,
                        now,
                        in_steady,
                        live,
                    );
                }

                // Occasional reliable looks updates.
                if now >= self.next_looks_at {
                    did_work = true;
                    let ped_looks = self.build_ped_looks();
                    self.enqueue_and_flush_reliable(
                        EventPayload::PedLooks(ped_looks),
                        epoch,
                        now,
                        in_steady,
                        live,
                    );
                    if self.profile.is_some_and(|p| p.is_driver) {
                        let vlooks = self.build_vehicle_looks();
                        self.enqueue_and_flush_reliable(
                            EventPayload::VehicleLooks(vlooks),
                            epoch,
                            now,
                            in_steady,
                            live,
                        );
                    }
                    self.next_looks_at = now + Duration::from_secs(20 + (self.idx as u64 % 10));
                }

                // Occasional reliable chat messages.
                if now >= self.next_chat_at {
                    did_work = true;
                    self.chat_seq += 1;
                    let text = format!("{} ping check #{}", self.name, self.chat_seq);
                    self.enqueue_and_flush_reliable(
                        EventPayload::Chat { text },
                        epoch,
                        now,
                        in_steady,
                        live,
                    );
                    self.next_chat_at = now + Duration::from_secs(15 + (self.idx as u64 % 10));
                }

                // 20 ms reliable retransmission maintenance.
                if now >= self.next_maint_at {
                    self.next_maint_at = now + MAINT_INTERVAL;
                    self.flush_reliable(epoch, now, in_steady, live, true);
                }

                did_work
            }
            BotPhase::Finished => false,
        }
    }

    fn send_clean_bye(&mut self, epoch: Instant, live: &LiveCounters) {
        if self.phase == BotPhase::Connected {
            let now = Instant::now();
            self.report.connected_at_end = true;
            let tok = self.session_token;
            self.send_packet(
                Payload::Bye(Bye { reason: ByeReason::Leaving, session_token: tok }),
                epoch,
                now,
                false,
                live,
            );
            self.phase = BotPhase::Finished;
        }
    }

    fn finish_report(mut self) -> BotReport {
        self.report.join_outcome = self.join_outcome;
        self.report
    }
}

// ---------------------------------------------------------------------------
// Percentile helpers
// ---------------------------------------------------------------------------

fn pct_f64(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn pct_u64(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn pct_u32(sorted: &[u32], p: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

// ---------------------------------------------------------------------------
// Main orchestration & reporting
// ---------------------------------------------------------------------------

fn main() {
    let args = parse_args();
    let tick_interval = Duration::from_secs_f64(1.0 / f64::from(args.tick_hz));
    let warmup_secs = (args.secs / 10).clamp(2, 5).min(args.secs.saturating_sub(1));

    println!(
        "GotTwoApples MP v3 Load Test | target={} | bots={} | secs={} (warmup={}s) | threads={} | tick={}Hz | pose={}",
        args.addr,
        args.bots,
        args.secs,
        warmup_secs,
        args.threads,
        args.tick_hz,
        if args.enable_pose { "ON (~1 KB)" } else { "OFF" },
    );

    let kf_sample_size = PlayerPoseMsg {
        flags: pose_flag::KEYFRAME | pose_flag::HAS_ROOT_QUAT,
        bones: (0..136u16)
            .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
            .collect(),
        clothing_parts: vec![
            ClothingPartPose {
                part_hash: 1,
                bones: (0..10u16)
                    .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                    .collect(),
            },
            ClothingPartPose {
                part_hash: 2,
                bones: (0..10u16)
                    .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                    .collect(),
            },
        ],
        ..PlayerPoseMsg::default()
    }
    .wire_packet_size();
    let delta_sample_size = PlayerPoseMsg {
        flags: pose_flag::DELTA | pose_flag::HAS_ROOT_QUAT,
        bones: (0..120u16)
            .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
            .collect(),
        clothing_parts: vec![
            ClothingPartPose {
                part_hash: 1,
                bones: (0..10u16)
                    .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                    .collect(),
            },
            ClothingPartPose {
                part_hash: 2,
                bones: (0..10u16)
                    .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                    .collect(),
            },
        ],
        ..PlayerPoseMsg::default()
    }
    .wire_packet_size();
    println!(
        "Pose wire sizes: keyframe={kf_sample_size} B (every {} frames), delta={delta_sample_size} B (clothing stripped >25 m -> -171 B)",
        POSE_KEYFRAME_INTERVAL
    );

    let epoch = Instant::now();
    let steady_start = epoch + Duration::from_secs(warmup_secs);
    let end_at = epoch + Duration::from_secs(args.secs);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let admitted_rank = Arc::new(AtomicUsize::new(0));
    let world = Arc::new(SharedWorld::new());
    let live = Arc::new(LiveCounters::new());
    let tiers = PoseRelayTiers::default();

    // Partition bots round-robin across worker threads.
    let mut thread_bot_ids: Vec<Vec<usize>> = (0..args.threads).map(|_| Vec::new()).collect();
    for i in 0..args.bots {
        thread_bot_ids[i % args.threads].push(i);
    }

    let mut handles = Vec::with_capacity(args.threads);
    for (tid, ids) in thread_bot_ids.into_iter().enumerate() {
        let server = args.addr;
        let stagger_ms = args.stagger_ms;
        let enable_pose = args.enable_pose;
        let stop = Arc::clone(&stop_flag);
        let rank = Arc::clone(&admitted_rank);
        let world_c = Arc::clone(&world);
        let live_c = Arc::clone(&live);

        let h = thread::Builder::new()
            .name(format!("loadtest-w{tid}"))
            .spawn(move || {
                let mut bots: Vec<Bot> = ids
                    .into_iter()
                    .map(|idx| {
                        let start_at = epoch + Duration::from_millis((idx as u64) * stagger_ms);
                        Bot::new(idx, server, start_at)
                    })
                    .collect();
                let mut buf = [0u8; MAX_PACKET_SIZE + 1];

                while !stop.load(Ordering::Relaxed) && Instant::now() < end_at {
                    let mut did_work = false;
                    for bot in &mut bots {
                        if bot.step_rx(
                            &mut buf,
                            epoch,
                            steady_start,
                            &rank,
                            &world_c,
                            &live_c,
                            &tiers,
                            tick_interval,
                        ) {
                            did_work = true;
                        }
                    }
                    for bot in &mut bots {
                        if bot.step_tx(
                            epoch,
                            steady_start,
                            &world_c,
                            &live_c,
                            tick_interval,
                            enable_pose,
                        ) {
                            did_work = true;
                        }
                    }
                    if !did_work {
                        thread::yield_now();
                    }
                }

                // Cleanly send Bye(Leaving) for all connected bots.
                for bot in &mut bots {
                    bot.send_clean_bye(epoch, &live_c);
                }
                bots.into_iter().map(Bot::finish_report).collect::<Vec<_>>()
            })
            .expect("spawn loadtest worker thread");
        handles.push(h);
    }

    // Main thread samples pairwise distance tiers at 1 Hz during steady state and prints live progress.
    let mut tier_pair_seconds = [0.0f64; 4];
    let mut connected_samples: Vec<usize> = Vec::new();
    let mut last_print = epoch;
    let mut last_rx_bytes = 0u64;
    let mut last_tx_bytes = 0u64;
    let mut last_rx_pkts = 0u64;
    let mut last_tx_pkts = 0u64;

    let mut next_sample = epoch + Duration::from_secs(1);
    while Instant::now() < end_at {
        let now = Instant::now();
        if now >= next_sample {
            next_sample += Duration::from_secs(1);
            if now >= steady_start {
                let active = world.snapshot_active();
                connected_samples.push(active.len());
                for i in 0..active.len() {
                    let (_, pi) = active[i];
                    for j in (i + 1)..active.len() {
                        let (_, pj) = active[j];
                        let d = vec3_dist(pi, pj);
                        let t = tier_idx(tiers.classify(d));
                        tier_pair_seconds[t] += 2.0;
                    }
                }
            }
            if args.interval_secs > 0
                && now.saturating_duration_since(last_print)
                    >= Duration::from_secs(args.interval_secs)
            {
                let dt = now.saturating_duration_since(last_print).as_secs_f64().max(0.001);
                let rx_b = live.rx_bytes.load(Ordering::Relaxed);
                let tx_b = live.tx_bytes.load(Ordering::Relaxed);
                let rx_p = live.rx_pkts.load(Ordering::Relaxed);
                let tx_p = live.tx_pkts.load(Ordering::Relaxed);
                let rx_mb_s = (rx_b - last_rx_bytes) as f64 / dt / 1_048_576.0;
                let tx_mb_s = (tx_b - last_tx_bytes) as f64 / dt / 1_048_576.0;
                let rx_kpps = (rx_p - last_rx_pkts) as f64 / dt / 1_000.0;
                let tx_kpps = (tx_p - last_tx_pkts) as f64 / dt / 1_000.0;
                let (rtt_avg, rtt_max, lat_avg, lat_max) = live.take_interval_lat();
                println!(
                    "[t={:3}s] conn={:2} adm={:2} ref={:2} k={} st={} ct={} | rx={:.2}MB/s({:.1}k) tx={:.2}MB/s({:.1}k) | rtt={:.0}/{:.0}ms lat={:.0}/{}ms",
                    now.saturating_duration_since(epoch).as_secs(),
                    live.connected_now.load(Ordering::Relaxed),
                    live.admitted.load(Ordering::Relaxed),
                    live.refused.load(Ordering::Relaxed),
                    live.kicks.load(Ordering::Relaxed),
                    live.server_timeouts.load(Ordering::Relaxed),
                    live.client_timeouts.load(Ordering::Relaxed),
                    tx_mb_s,
                    tx_kpps,
                    rx_mb_s,
                    rx_kpps,
                    rtt_avg,
                    rtt_max,
                    lat_avg,
                    lat_max,
                );
                last_print = now;
                last_rx_bytes = rx_b;
                last_tx_bytes = tx_b;
                last_rx_pkts = rx_p;
                last_tx_pkts = tx_p;
            }
        }
        let sleep_for = next_sample
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(50));
        if !sleep_for.is_zero() {
            thread::sleep(sleep_for);
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    let mut reports: Vec<BotReport> = Vec::with_capacity(args.bots);
    for h in handles {
        reports.extend(h.join().expect("join loadtest worker"));
    }

    let steady_secs = end_at
        .saturating_duration_since(steady_start)
        .as_secs_f64()
        .max(0.001);

    // -----------------------------------------------------------------------
    // Aggregate and print comprehensive final report
    // -----------------------------------------------------------------------
    let mut admitted_cnt = 0usize;
    let mut refused_cnt = 0usize;
    let mut connect_timeouts = 0usize;
    let mut refusal_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut join_lat_ms: Vec<f64> = Vec::new();

    let mut connected_at_end = 0usize;
    let mut kicks = 0usize;
    let mut server_timeouts = 0usize;
    let mut client_timeouts = 0usize;
    let mut other_disconnects: BTreeMap<String, usize> = BTreeMap::new();
    let mut decode_errors = 0u64;
    let mut send_errors = 0u64;

    let mut client_rx_bps: Vec<f64> = Vec::new();
    let mut client_tx_bps: Vec<f64> = Vec::new();
    let mut client_rx_pps: Vec<f64> = Vec::new();
    let mut client_tx_pps: Vec<f64> = Vec::new();
    let mut group_rx_bps: BTreeMap<SpatialGroup, Vec<f64>> = BTreeMap::new();
    let mut group_rx_pps: BTreeMap<SpatialGroup, Vec<f64>> = BTreeMap::new();

    let mut total_rx_by_type = PacketBreakdown::default();
    let mut total_tx_by_type = PacketBreakdown::default();

    let mut total_pings_sent = 0u64;
    let mut total_pongs_rx = 0u64;
    let mut all_rtt_us: Vec<u64> = Vec::new();

    let mut ps_samples: Vec<u32> = Vec::new();
    let mut vs_samples: Vec<u32> = Vec::new();
    let mut pose_samples: Vec<u32> = Vec::new();
    let mut ps_ooo = 0u64;
    let mut ps_late50 = 0u64;
    let mut ps_late100 = 0u64;
    let mut vs_ooo = 0u64;
    let mut vs_late50 = 0u64;
    let mut vs_late100 = 0u64;
    let mut pose_ooo = 0u64;
    let mut pose_late50 = 0u64;
    let mut pose_late100 = 0u64;

    let mut close_pose_expected = 0u64;
    let mut close_pose_dropped = 0u64;
    let mut agg_tier: [TierStats; 4] = Default::default();

    let mut rel_enq = 0u64;
    let mut rel_tx = 0u64;
    let mut rel_retx = 0u64;
    let mut rel_max_pend = 0usize;
    let mut roster_rx = 0u64;
    let mut chat_rx = 0u64;
    let mut ped_looks_rx = 0u64;
    let mut veh_looks_rx = 0u64;
    let mut drivers_cnt = 0usize;

    for r in &reports {
        decode_errors += r.decode_errors;
        send_errors += r.send_errors;
        match &r.join_outcome {
            JoinOutcome::Admitted { join_ms } => {
                admitted_cnt += 1;
                join_lat_ms.push(*join_ms);
            }
            JoinOutcome::Refused { reason, message } => {
                refused_cnt += 1;
                let key = format!("{reason:?} (\"{message}\")");
                *refusal_reasons.entry(key).or_insert(0) += 1;
            }
            JoinOutcome::TimedOut | JoinOutcome::Pending => {
                connect_timeouts += 1;
            }
        }
        if matches!(r.join_outcome, JoinOutcome::Admitted { .. }) {
            if r.is_driver {
                drivers_cnt += 1;
            }
            if r.connected_at_end {
                connected_at_end += 1;
            }
            if r.kicked {
                kicks += 1;
            }
            if r.server_timed_out {
                server_timeouts += 1;
            }
            if r.client_timed_out {
                client_timeouts += 1;
            }
            if let Some(ref d) = r.other_disconnect {
                *other_disconnects.entry(d.clone()).or_insert(0) += 1;
            }
            let rx_bps = r.steady_rx_bytes as f64 / steady_secs;
            let tx_bps = r.steady_tx_bytes as f64 / steady_secs;
            let rx_pps = r.steady_rx_pkts as f64 / steady_secs;
            let tx_pps = r.steady_tx_pkts as f64 / steady_secs;
            client_rx_bps.push(rx_bps);
            client_tx_bps.push(tx_bps);
            client_rx_pps.push(rx_pps);
            client_tx_pps.push(tx_pps);
            if let Some(g) = r.group {
                group_rx_bps.entry(g).or_default().push(rx_bps);
                group_rx_pps.entry(g).or_default().push(rx_pps);
            }

            total_rx_by_type.merge(&r.steady_rx_by_type);
            total_tx_by_type.merge(&r.steady_tx_by_type);

            total_pings_sent += r.pings_sent;
            total_pongs_rx += r.pongs_rx;
            all_rtt_us.extend_from_slice(&r.ping_rtt_us);

            ps_samples.extend_from_slice(&r.ps_lat.samples_ms);
            ps_ooo += r.ps_lat.out_of_order;
            ps_late50 += r.ps_lat.late_over_50ms;
            ps_late100 += r.ps_lat.late_over_100ms;

            vs_samples.extend_from_slice(&r.vs_lat.samples_ms);
            vs_ooo += r.vs_lat.out_of_order;
            vs_late50 += r.vs_lat.late_over_50ms;
            vs_late100 += r.vs_lat.late_over_100ms;

            pose_samples.extend_from_slice(&r.pose_lat.samples_ms);
            pose_ooo += r.pose_lat.out_of_order;
            pose_late50 += r.pose_lat.late_over_50ms;
            pose_late100 += r.pose_lat.late_over_100ms;

            close_pose_expected += r.close_pose_expected_seqs;
            close_pose_dropped += r.close_pose_dropped_seqs;

            for t in 0..4 {
                agg_tier[t].poses_rx += r.tier_stats[t].poses_rx;
                agg_tier[t].bytes_rx += r.tier_stats[t].bytes_rx;
                agg_tier[t].with_clothing += r.tier_stats[t].with_clothing;
            }

            rel_enq += r.reliable_enqueued;
            rel_tx += r.reliable_tx_pkts;
            rel_retx += r.reliable_retransmits;
            rel_max_pend = rel_max_pend.max(r.max_reliable_pending);
            roster_rx += r.roster_updates_rx;
            chat_rx += r.chat_rx;
            ped_looks_rx += r.ped_looks_rx;
            veh_looks_rx += r.veh_looks_rx;
        }
    }

    join_lat_ms.sort_by(|a, b| a.total_cmp(b));
    client_rx_bps.sort_by(|a, b| a.total_cmp(b));
    client_tx_bps.sort_by(|a, b| a.total_cmp(b));
    client_rx_pps.sort_by(|a, b| a.total_cmp(b));
    client_tx_pps.sort_by(|a, b| a.total_cmp(b));
    all_rtt_us.sort_unstable();
    ps_samples.sort_unstable();
    vs_samples.sort_unstable();
    pose_samples.sort_unstable();

    let avg_connected = if connected_samples.is_empty() {
        admitted_cnt as f64
    } else {
        connected_samples.iter().sum::<usize>() as f64 / connected_samples.len() as f64
    };

    println!("\n==================== LOAD TEST REPORT ====================");
    println!(
        "Config: bots={} | secs={} (steady={:.1}s) | threads={} | tick={}Hz | pose={}",
        args.bots, args.secs, steady_secs, args.threads, args.tick_hz, args.enable_pose
    );
    println!("\n--- 1. Joins & Refusals ---");
    println!(
        "Admitted: {admitted_cnt} (drivers={drivers_cnt}) | Refused: {refused_cnt} | Connect timeouts: {connect_timeouts}"
    );
    for (reason, cnt) in &refusal_reasons {
        println!("  Refusal reason: {cnt}x {reason}");
    }
    if !join_lat_ms.is_empty() {
        println!(
            "Join latency: min={:.2} ms | p50={:.2} ms | p99={:.2} ms | max={:.2} ms",
            join_lat_ms[0],
            pct_f64(&join_lat_ms, 0.50),
            pct_f64(&join_lat_ms, 0.99),
            join_lat_ms[join_lat_ms.len() - 1],
        );
    }

    println!("\n--- 2. Session Health & Disconnects ---");
    println!(
        "Connected at end: {connected_at_end}/{admitted_cnt} (steady avg={avg_connected:.1}) | Kicks: {kicks} | Server timeouts: {server_timeouts} | Client timeouts: {client_timeouts}"
    );
    for (reason, cnt) in &other_disconnects {
        println!("  Other disconnect: {cnt}x {reason}");
    }
    println!(
        "Decode errors: {decode_errors} | UDP send errors: {send_errors} | Reliable: enqueued={rel_enq}, tx_pkts={rel_tx}, retransmits={rel_retx}, max_pending={rel_max_pend}"
    );
    println!(
        "Reliable RX delivered (steady): rosters={roster_rx}, chats={chat_rx}, ped_looks={ped_looks_rx}, veh_looks={veh_looks_rx}"
    );

    println!("\n--- 3. Per-Client Steady-State Bandwidth & Packet Rates ---");
    let sum_rx_bps: f64 = client_rx_bps.iter().sum();
    let sum_tx_bps: f64 = client_tx_bps.iter().sum();
    let sum_rx_pps: f64 = client_rx_pps.iter().sum();
    let sum_tx_pps: f64 = client_tx_pps.iter().sum();
    println!(
        "Client TX bytes/s: min={:.1} | median={:.1} ({:.1} KB/s) | p99={:.1} ({:.1} KB/s) | max={:.1}",
        client_tx_bps.first().copied().unwrap_or(0.0),
        pct_f64(&client_tx_bps, 0.50),
        pct_f64(&client_tx_bps, 0.50) / 1024.0,
        pct_f64(&client_tx_bps, 0.99),
        pct_f64(&client_tx_bps, 0.99) / 1024.0,
        client_tx_bps.last().copied().unwrap_or(0.0),
    );
    println!(
        "Client TX pkts/s:  min={:.1} | median={:.1} | p99={:.1} | max={:.1}",
        client_tx_pps.first().copied().unwrap_or(0.0),
        pct_f64(&client_tx_pps, 0.50),
        pct_f64(&client_tx_pps, 0.99),
        client_tx_pps.last().copied().unwrap_or(0.0),
    );
    println!(
        "Client RX bytes/s: min={:.1} | median={:.1} ({:.1} KB/s, {:.2} Mbps) | p99={:.1} ({:.1} KB/s, {:.2} Mbps) | max={:.1}",
        client_rx_bps.first().copied().unwrap_or(0.0),
        pct_f64(&client_rx_bps, 0.50),
        pct_f64(&client_rx_bps, 0.50) / 1024.0,
        pct_f64(&client_rx_bps, 0.50) * 8.0 / 1_000_000.0,
        pct_f64(&client_rx_bps, 0.99),
        pct_f64(&client_rx_bps, 0.99) / 1024.0,
        pct_f64(&client_rx_bps, 0.99) * 8.0 / 1_000_000.0,
        client_rx_bps.last().copied().unwrap_or(0.0),
    );
    println!(
        "Client RX pkts/s:  min={:.1} | median={:.1} | p99={:.1} | max={:.1}",
        client_rx_pps.first().copied().unwrap_or(0.0),
        pct_f64(&client_rx_pps, 0.50),
        pct_f64(&client_rx_pps, 0.99),
        client_rx_pps.last().copied().unwrap_or(0.0),
    );
    println!(
        "Aggregate Server RX (client TX sum): {:.2} MB/s ({:.2} Mbps), {:.1} pkts/s",
        sum_tx_bps / 1_048_576.0,
        sum_tx_bps * 8.0 / 1_000_000.0,
        sum_tx_pps,
    );
    println!(
        "Aggregate Server TX (client RX sum): {:.2} MB/s ({:.2} Mbps), {:.1} pkts/s",
        sum_rx_bps / 1_048_576.0,
        sum_rx_bps * 8.0 / 1_000_000.0,
        sum_rx_pps,
    );
    println!("Per-group Client RX:");
    for (g, mut bps_v) in group_rx_bps {
        bps_v.sort_by(|a, b| a.total_cmp(b));
        let mut pps_v = group_rx_pps.remove(&g).unwrap_or_default();
        pps_v.sort_by(|a, b| a.total_cmp(b));
        println!(
            "  {:26} (n={:2}): median={:7.1} KB/s ({:6.1} pps) | p99={:7.1} KB/s ({:6.1} pps)",
            g.label(),
            bps_v.len(),
            pct_f64(&bps_v, 0.50) / 1024.0,
            pct_f64(&pps_v, 0.50),
            pct_f64(&bps_v, 0.99) / 1024.0,
            pct_f64(&pps_v, 0.99),
        );
    }

    println!("\nServer TX (client RX) breakdown by packet type (steady-state):");
    let print_bk = |name: &str, pkts: u64, bytes: u64| {
        println!(
            "  {:16}: {:10} pkts ({:8.1} pps) | {:9.2} MB/s ({:6.2} Mbps) | avg {:6.1} B/pkt",
            name,
            pkts,
            pkts as f64 / steady_secs,
            bytes as f64 / steady_secs / 1_048_576.0,
            bytes as f64 / steady_secs * 8.0 / 1_000_000.0,
            if pkts > 0 { bytes as f64 / pkts as f64 } else { 0.0 },
        );
    };
    print_bk("PlayerState", total_rx_by_type.player_state_pkts, total_rx_by_type.player_state_bytes);
    print_bk("PlayerPose", total_rx_by_type.player_pose_pkts, total_rx_by_type.player_pose_bytes);
    print_bk("VehicleState", total_rx_by_type.vehicle_state_pkts, total_rx_by_type.vehicle_state_bytes);
    print_bk("ReliableEvents", total_rx_by_type.reliable_pkts, total_rx_by_type.reliable_bytes);
    print_bk("Ping/Pong", total_rx_by_type.ping_pong_pkts, total_rx_by_type.ping_pong_bytes);
    print_bk("AckOnly", total_rx_by_type.ack_only_pkts, total_rx_by_type.ack_only_bytes);
    print_bk("Control/Other", total_rx_by_type.control_pkts, total_rx_by_type.control_bytes);

    println!("\n--- 4. Round-Trip Ping (Client Ping -> Server Pong) ---");
    let ping_loss_pct = if total_pings_sent > 0 {
        100.0 * (total_pings_sent.saturating_sub(total_pongs_rx)) as f64 / total_pings_sent as f64
    } else {
        0.0
    };
    println!(
        "Sent: {total_pings_sent} | Received: {total_pongs_rx} | Unanswered at end: {ping_loss_pct:.2}%"
    );
    if !all_rtt_us.is_empty() {
        println!(
            "RTT ms: min={:.2} | median={:.2} | p95={:.2} | p99={:.2} | max={:.2}",
            all_rtt_us[0] as f64 / 1000.0,
            pct_u64(&all_rtt_us, 0.50) as f64 / 1000.0,
            pct_u64(&all_rtt_us, 0.95) as f64 / 1000.0,
            pct_u64(&all_rtt_us, 0.99) as f64 / 1000.0,
            all_rtt_us[all_rtt_us.len() - 1] as f64 / 1000.0,
        );
    }

    println!("\n--- 5. End-to-End Relay Latency, Drops & Late Packets ---");
    let fanout = (avg_connected - 1.0).max(0.0);
    let ps_exp = (total_tx_by_type.player_state_pkts as f64 * fanout).round() as u64;
    let ps_drop_pct = if ps_exp > 0 {
        100.0 * (ps_exp.saturating_sub(total_rx_by_type.player_state_pkts)) as f64 / ps_exp as f64
    } else {
        0.0
    };
    let vs_exp = (total_tx_by_type.vehicle_state_pkts as f64 * fanout).round() as u64;
    let vs_drop_pct = if vs_exp > 0 {
        100.0 * (vs_exp.saturating_sub(total_rx_by_type.vehicle_state_pkts)) as f64 / vs_exp as f64
    } else {
        0.0
    };
    let close_pose_drop_pct = if close_pose_expected > 0 {
        100.0 * close_pose_dropped as f64 / close_pose_expected as f64
    } else {
        0.0
    };
    println!(
        "PlayerState : tx={} exp_rx={} rx={} undelivered={:.2}% | ooo={} | late>50ms={} ({:.2}%) late>100ms={} ({:.2}%) | lat_ms p50={} p95={} p99={} max={}",
        total_tx_by_type.player_state_pkts,
        ps_exp,
        total_rx_by_type.player_state_pkts,
        ps_drop_pct,
        ps_ooo,
        ps_late50,
        if total_rx_by_type.player_state_pkts > 0 {
            100.0 * ps_late50 as f64 / total_rx_by_type.player_state_pkts as f64
        } else {
            0.0
        },
        ps_late100,
        if total_rx_by_type.player_state_pkts > 0 {
            100.0 * ps_late100 as f64 / total_rx_by_type.player_state_pkts as f64
        } else {
            0.0
        },
        pct_u32(&ps_samples, 0.50),
        pct_u32(&ps_samples, 0.95),
        pct_u32(&ps_samples, 0.99),
        ps_samples.last().copied().unwrap_or(0),
    );
    println!(
        "VehicleState: tx={} exp_rx={} rx={} undelivered={:.2}% | ooo={} | late>50ms={} ({:.2}%) late>100ms={} ({:.2}%) | lat_ms p50={} p95={} p99={} max={}",
        total_tx_by_type.vehicle_state_pkts,
        vs_exp,
        total_rx_by_type.vehicle_state_pkts,
        vs_drop_pct,
        vs_ooo,
        vs_late50,
        if total_rx_by_type.vehicle_state_pkts > 0 {
            100.0 * vs_late50 as f64 / total_rx_by_type.vehicle_state_pkts as f64
        } else {
            0.0
        },
        vs_late100,
        if total_rx_by_type.vehicle_state_pkts > 0 {
            100.0 * vs_late100 as f64 / total_rx_by_type.vehicle_state_pkts as f64
        } else {
            0.0
        },
        pct_u32(&vs_samples, 0.50),
        pct_u32(&vs_samples, 0.95),
        pct_u32(&vs_samples, 0.99),
        vs_samples.last().copied().unwrap_or(0),
    );
    println!(
        "PlayerPose  : tx={} rx={} | close(<=20m) seq_drop={:.2}% ({}/{}) | ooo={} | late>50ms={} ({:.2}%) late>100ms={} ({:.2}%) | lat_ms p50={} p95={} p99={} max={}",
        total_tx_by_type.player_pose_pkts,
        total_rx_by_type.player_pose_pkts,
        close_pose_drop_pct,
        close_pose_dropped,
        close_pose_expected,
        pose_ooo,
        pose_late50,
        if total_rx_by_type.player_pose_pkts > 0 {
            100.0 * pose_late50 as f64 / total_rx_by_type.player_pose_pkts as f64
        } else {
            0.0
        },
        pose_late100,
        if total_rx_by_type.player_pose_pkts > 0 {
            100.0 * pose_late100 as f64 / total_rx_by_type.player_pose_pkts as f64
        } else {
            0.0
        },
        pct_u32(&pose_samples, 0.50),
        pct_u32(&pose_samples, 0.95),
        pct_u32(&pose_samples, 0.99),
        pose_samples.last().copied().unwrap_or(0),
    );

    println!("\n--- 6. Pose Relay Rate by Distance Tier ---");
    let tier_meta = [
        ("Close  (<=25m)  ", "30 Hz"),
        ("Mid    (25-60m) ", "15 Hz"),
        ("Far    (60-120m)", "10 Hz"),
        ("Culled (>120m)  ", " 0 Hz"),
    ];
    for t in 0..4 {
        let pair_s = tier_pair_seconds[t];
        let poses = agg_tier[t].poses_rx;
        let hz = if pair_s > 0.0 { poses as f64 / pair_s } else { 0.0 };
        let avg_b = if poses > 0 { agg_tier[t].bytes_rx as f64 / poses as f64 } else { 0.0 };
        let cloth_pct = if poses > 0 {
            100.0 * agg_tier[t].with_clothing as f64 / poses as f64
        } else {
            0.0
        };
        println!(
            "  {} | target={} | pair-s={:9.0} | poses_rx={:9} | rate={:6.2} Hz | avg={:6.1} B | clothing={:5.1}%",
            tier_meta[t].0, tier_meta[t].1, pair_s, poses, hz, avg_b, cloth_pct,
        );
    }
    println!("==========================================================\n");
}
