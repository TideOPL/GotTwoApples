// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure protocol v3 session state machine (`Server`) with zero socket dependencies.
//!
//! All state transitions take an explicit `now: Instant` and return outbound `(SocketAddr, Vec<u8>)`
//! datagrams, making the core server logic deterministic and straightforward to test both in-memory
//! and behind real UDP / WebSocket transports.

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use gottwoapples_mp_proto::{
    Bye, ByeReason, DecodeError, EntityAdmitted, EntityStateMsg, EventPayload, HEADER_SIZE, Header,
    Hello, InfoRequest, InfoResponse, MAGIC, MAX_BONES_PER_PACKET, MAX_CLOTHING_BONES_PER_PART,
    MAX_CLOTHING_PARTS, MAX_PACKET_SIZE, MAX_POSE_BONE_INDEX, MAX_REASON_BYTES, MP_VERSION,
    PLAYER_POSE_FIXED_SIZE, PROTO_VERSION, Packet, PacketType, Payload, PedLooksState, Ping,
    PlayerState, PlayerStateMsg, Pong, Refuse, RefuseReason, ReliableChannel, ReliableEventsMsg,
    VehicleLooksState, VehicleState, Welcome, WorldState, caps,
    math::{vec3_dist, vec3_len},
    pose_flag, seq_newer, version_mismatch_message,
};

use crate::config::{Config, PoseRelayTier, StateRelayTier, sanitize_player_name, truncate_utf8};
use crate::registry::EntityRegistry;
use crate::session_events::{
    RosterEntry, encode_notice, encode_op_list, encode_player_joined, encode_player_left,
    encode_roster_events, encode_set_time, encode_set_weather, encode_teleport_to_player,
    encode_teleport_to_pos,
};
use gottwoapples_mp_proto::AdminCommand;

/// An outbound datagram addressed to either a real UDP peer or a synthetic `127.0.2.x` WS peer.
pub type Datagram = (SocketAddr, Vec<u8>);

/// Minimum interval between version-mismatch refusal packets to the same address.
const REFUSAL_COOLDOWN: Duration = Duration::from_millis(250);
/// Hard cap on cached [`VehicleLooksState`] entries kept by the server for late joiners.
const MAX_CACHED_VEHICLE_LOOKS: usize = 128;

/// Wire-only bit in `PlayerPose` `flags` byte (`offset 38`) indicating a trailing clothing section.
/// Matches `gottwoapples_mp_proto::pose::pose_flag::HAS_CLOTHING`.
const POSE_WIRE_HAS_CLOTHING: u8 = 1 << 7;
/// Mask of all valid wire flag bits in `PlayerPose` (`PUBLIC_MASK | HAS_CLOTHING`).
const POSE_WIRE_ALLOWED_FLAGS: u8 = pose_flag::KEYFRAME
    | pose_flag::DELTA
    | pose_flag::CROSS_MODEL_PALETTE
    | pose_flag::SEATED
    | pose_flag::RAGDOLL
    | pose_flag::HAS_ROOT_QUAT
    | POSE_WIRE_HAS_CLOTHING;
const POSE_BONE_ENC_INDEX_LIST: u8 = 0;
const POSE_BONE_ENC_BITMASK: u8 = 1;
const POSE_MAX_MASK_BYTES: usize = (MAX_POSE_BONE_INDEX as usize) / 8;
const POSE_OFFSET_PLAYER_ID: usize = HEADER_SIZE;
const POSE_OFFSET_SEQ: usize = HEADER_SIZE + 2;
const POSE_OFFSET_FLAGS: usize = HEADER_SIZE + 20;
const POSE_OFFSET_BONES: usize = HEADER_SIZE + PLAYER_POSE_FIXED_SIZE;

/// Minimum teleport discontinuity distance (metres) for on-foot / player state bypass.
const PLAYER_TELEPORT_MIN_M: f32 = 20.0;
/// Minimum teleport discontinuity distance (metres) for vehicle state bypass.
const VEHICLE_TELEPORT_MIN_M: f32 = 25.0;

#[inline]
fn is_seat_change(prev: &PlayerState, cur: &PlayerState) -> bool {
    prev.in_vehicle() != cur.in_vehicle()
        || prev.vehicle_net_id != cur.vehicle_net_id
        || prev.seat != cur.seat
}

#[inline]
fn is_teleport_jump(
    prev_pos: [f32; 3],
    prev_vel: [f32; 3],
    cur_pos: [f32; 3],
    cur_vel: [f32; 3],
    dt_s: f32,
    min_jump_m: f32,
) -> bool {
    let dt = dt_s.max(0.0);
    let avg_speed = ((vec3_len(prev_vel) + vec3_len(cur_vel)) * 0.5).min(200.0);
    let limit = (avg_speed * dt * 2.5 + 10.0).max(min_jump_m);
    vec3_dist(prev_pos, cur_pos) > limit
}

#[inline]
fn vec3_dist_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

/// Validated wire metadata for a raw `PacketType::PlayerPose` datagram, parsed without decoding
/// or re-encoding any bone quaternions.
struct RawPoseMeta {
    header: Header,
    pose_seq: u16,
    is_keyframe: bool,
    has_clothing: bool,
    clothing_offset: usize,
}

/// Validates a raw `PlayerPose` datagram and locates the optional trailing clothing section
/// without decoding any 48-bit bone quaternions.
fn parse_raw_player_pose(buf: &[u8]) -> Result<RawPoseMeta, DecodeError> {
    if buf.len() > MAX_PACKET_SIZE {
        return Err(DecodeError::Oversize { len: buf.len(), max: MAX_PACKET_SIZE });
    }
    if buf.len() < POSE_OFFSET_BONES + 2 {
        return Err(DecodeError::Truncated);
    }
    let header = Header {
        version: buf[4],
        packet_type: PacketType::PlayerPose,
        seq: u16::from_le_bytes([buf[6], buf[7]]),
        ack: u16::from_le_bytes([buf[8], buf[9]]),
        ack_bits: u32::from_le_bytes([buf[10], buf[11], buf[12], buf[13]]),
        timestamp_ms: u32::from_le_bytes([buf[14], buf[15], buf[16], buf[17]]),
    };
    let pose_seq = u16::from_le_bytes([buf[POSE_OFFSET_SEQ], buf[POSE_OFFSET_SEQ + 1]]);
    let wire_flags = buf[POSE_OFFSET_FLAGS];
    if (wire_flags & !POSE_WIRE_ALLOWED_FLAGS) != 0 {
        return Err(DecodeError::Malformed("unknown PlayerPose flags"));
    }
    if (wire_flags & pose_flag::KEYFRAME) != 0 && (wire_flags & pose_flag::DELTA) != 0 {
        return Err(DecodeError::Malformed(
            "PlayerPose sets both KEYFRAME and DELTA",
        ));
    }

    let bone_encoding = buf[POSE_OFFSET_BONES];
    let bones_end = match bone_encoding {
        POSE_BONE_ENC_INDEX_LIST => {
            let count = usize::from(buf[POSE_OFFSET_BONES + 1]);
            if count > MAX_BONES_PER_PACKET {
                return Err(DecodeError::Malformed("PlayerPose bone count exceeds limit"));
            }
            let indices_start = POSE_OFFSET_BONES + 2;
            let end = indices_start + count * 8;
            if end > buf.len() {
                return Err(DecodeError::Truncated);
            }
            let mut prev: Option<u16> = None;
            for k in 0..count {
                let off = indices_start + k * 2;
                let idx = u16::from_le_bytes([buf[off], buf[off + 1]]);
                if idx >= MAX_POSE_BONE_INDEX {
                    return Err(DecodeError::Malformed("PlayerPose bone index out of range"));
                }
                if let Some(p) = prev
                    && idx <= p
                {
                    return Err(DecodeError::Malformed(
                        "PlayerPose bone indices must be strictly ascending",
                    ));
                }
                prev = Some(idx);
            }
            end
        }
        POSE_BONE_ENC_BITMASK => {
            if buf.len() < POSE_OFFSET_BONES + 3 {
                return Err(DecodeError::Truncated);
            }
            let base_byte = usize::from(buf[POSE_OFFSET_BONES + 1]);
            let len_bytes = usize::from(buf[POSE_OFFSET_BONES + 2]);
            if len_bytes == 0 || base_byte + len_bytes > POSE_MAX_MASK_BYTES {
                return Err(DecodeError::Malformed("PlayerPose bitmask bounds invalid"));
            }
            let mask_start = POSE_OFFSET_BONES + 3;
            let mask_end = mask_start + len_bytes;
            if mask_end > buf.len() {
                return Err(DecodeError::Truncated);
            }
            let count: usize = buf[mask_start..mask_end]
                .iter()
                .map(|b| b.count_ones() as usize)
                .sum();
            if count > MAX_BONES_PER_PACKET {
                return Err(DecodeError::Malformed(
                    "PlayerPose bitmask popcount exceeds limit",
                ));
            }
            let end = mask_end + count * 6;
            if end > buf.len() {
                return Err(DecodeError::Truncated);
            }
            end
        }
        _ => return Err(DecodeError::Malformed("unknown PlayerPose bone encoding")),
    };

    let has_clothing = (wire_flags & POSE_WIRE_HAS_CLOTHING) != 0;
    if has_clothing {
        let mut pos = bones_end;
        if pos >= buf.len() {
            return Err(DecodeError::Truncated);
        }
        let part_count = usize::from(buf[pos]);
        pos += 1;
        if part_count == 0 || part_count > MAX_CLOTHING_PARTS {
            return Err(DecodeError::Malformed("invalid PlayerPose clothing part count"));
        }
        for _ in 0..part_count {
            if pos + 5 > buf.len() {
                return Err(DecodeError::Truncated);
            }
            let bone_count = usize::from(buf[pos + 4]);
            pos += 5;
            if bone_count == 0 || bone_count > MAX_CLOTHING_BONES_PER_PART {
                return Err(DecodeError::Malformed("invalid PlayerPose clothing bone count"));
            }
            let part_bytes = bone_count * 8;
            if pos + part_bytes > buf.len() {
                return Err(DecodeError::Truncated);
            }
            let mut prev: Option<u16> = None;
            for k in 0..bone_count {
                let off = pos + k * 2;
                let idx = u16::from_le_bytes([buf[off], buf[off + 1]]);
                if idx >= MAX_POSE_BONE_INDEX {
                    return Err(DecodeError::Malformed(
                        "PlayerPose clothing bone index out of range",
                    ));
                }
                if let Some(p) = prev
                    && idx <= p
                {
                    return Err(DecodeError::Malformed(
                        "PlayerPose clothing bone indices must be strictly ascending",
                    ));
                }
                prev = Some(idx);
            }
            pos += part_bytes;
        }
        if pos != buf.len() {
            return Err(DecodeError::Malformed("trailing bytes after PlayerPose clothing"));
        }
    } else if bones_end != buf.len() {
        return Err(DecodeError::Malformed("trailing bytes after PlayerPose bones"));
    }

    Ok(RawPoseMeta {
        header,
        pose_seq,
        is_keyframe: (wire_flags & pose_flag::KEYFRAME) != 0,
        has_clothing,
        clothing_offset: bones_end,
    })
}

/// Public server metadata snapshot returned by [`Server::info`] and [`crate::ServerHandle::info`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    pub name: String,
    pub host_name: String,
    pub players: u8,
    pub max_players: u8,
    pub mp_version: String,
    pub proto_version: u8,
    pub public: bool,
    pub uses_tunnel: bool,
    pub port: u16,
    pub ws_port: Option<u16>,
    pub tunnel_url: Option<String>,
}

/// Per-(sender -> recipient) pose relay timestamps for distance-tiered rate limiting.
#[derive(Clone, Copy, Debug)]
struct PoseRelayRecord {
    last_sent_at: Instant,
    last_keyframe_at: Option<Instant>,
}

/// Compact cache-friendly position record kept parallel to [`Server::clients`] for fast
/// nearest-K pose sender selection.
#[derive(Clone, Copy, Debug)]
struct ClientPosEntry {
    id: u16,
    has_pose: bool,
    pos: Option<[f32; 3]>,
}

/// Connected client state tracked by [`Server`].
#[derive(Clone, Debug)]
pub struct Client {
    pub id: u16,
    pub session_token: u32,
    pub hello_nonce: u32,
    pub name: String,
    pub addr: SocketAddr,
    pub caps: u32,
    pub joined: Instant,
    pub last_rx: Instant,
    pub last_player_seq: Option<u16>,
    pub last_pose_seq: Option<u16>,
    last_pose_relay: Vec<Option<PoseRelayRecord>>,
    last_player_state_relay: Vec<Option<Instant>>,
    last_vehicle_state_relay: HashMap<u32, Instant>,
    pub last_vehicle_seq: HashMap<u32, u16>,
    last_vehicle_motion: HashMap<u32, ([f32; 3], [f32; 3], Instant)>,
    pub last_state: Option<PlayerState>,
    last_state_rx: Option<Instant>,
    /// Latest versioned [`PedLooksState`] received from this client, replayed to late joiners.
    pub last_looks: Option<PedLooksState>,
    pub reliable: ReliableChannel,
    pub needs_reliable_ack: bool,
    /// Smoothed round-trip time in milliseconds (`0` until first sample).
    pub ping_ms: u16,
    srtt_ms: Option<f64>,
    pending_ping: Option<(u32, Instant)>,
    next_ping_at: Instant,
    pub packets_rx: u64,
}

impl Client {
    pub fn pos(&self) -> Option<[f32; 3]> {
        self.last_state.map(|s| s.pos)
    }
}

/// Deterministic GotTwoApples MP v3 session server.
pub struct Server {
    pub cfg: Config,
    pub clients: Vec<Client>,
    client_pos: Vec<ClientPosEntry>,
    addr_index: HashMap<SocketAddr, usize>,
    id_index: HashMap<u16, usize>,
    pub registry: EntityRegistry,
    pub started: Instant,
    next_player_id: u16,
    next_session_token: u32,
    next_ping_nonce: u32,
    roster_generation: u32,
    next_roster_at: Instant,
    refused_at: HashMap<SocketAddr, Instant>,
    ws_port: Option<u16>,
    tunnel_url: Option<String>,
    /// Last reliable `World` event received from the session host, sent to late joiners.
    last_world: Option<(u16, WorldState)>,
    /// Latest versioned [`VehicleLooksState`] per vehicle `net_id`, keyed by `net_id` with
    /// `(owner_id, state)`, replayed to late joiners that negotiate [`caps::VEHICLE_LOOKS`].
    vehicle_looks: HashMap<u32, (u16, VehicleLooksState)>,
    /// Reusable wire scratch buffer for zero-allocation per-recipient relay patching.
    tx_scratch: [u8; MAX_PACKET_SIZE],
    /// Reusable recipient index scratch buffer for mid/far stripped pose relays.
    pose_stripped_targets: Vec<usize>,
    /// Set when snapshots (`info` / `roster`) need refreshing (join, leave, rename, 1 Hz tick).
    snapshots_dirty: bool,
    /// Player IDs given operator rights by the host. Cleared when the host leaves; tied to the
    /// player ID, so leaving and rejoining drops OP.
    ops: BTreeSet<u16>,
    /// Host id last sent with the operator list, to re-announce it when the host changes.
    announced_host: Option<u16>,
}

impl Server {
    /// Creates a new protocol v3 server instance using `cfg` and start clock `now`.
    pub fn new(cfg: Config, now: Instant) -> Self {
        let next_roster_at = now + cfg.roster_interval;
        // Mix start address/time bits for non-predictable initial session tokens without extra crates.
        let seed = (now.elapsed().as_nanos() as u32) ^ 0x5A3C_91E7;
        let cap = usize::from(cfg.max_players).max(8);
        Self {
            cfg,
            clients: Vec::with_capacity(cap),
            client_pos: Vec::with_capacity(cap),
            addr_index: HashMap::with_capacity(cap),
            id_index: HashMap::with_capacity(cap),
            registry: EntityRegistry::new(),
            started: now,
            next_player_id: 0,
            next_session_token: seed.max(1),
            next_ping_nonce: 1,
            roster_generation: 0,
            next_roster_at,
            refused_at: HashMap::new(),
            ws_port: None,
            tunnel_url: None,
            last_world: None,
            vehicle_looks: HashMap::new(),
            tx_scratch: [0u8; MAX_PACKET_SIZE],
            pose_stripped_targets: Vec::with_capacity(cap),
            snapshots_dirty: true,
            ops: BTreeSet::new(),
            announced_host: None,
        }
    }

    /// Returns `true` and clears the flag if public info / roster snapshots should be refreshed.
    #[inline]
    pub fn take_snapshots_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.snapshots_dirty, false)
    }

    /// Updates transport runtime metadata (bound UDP port, loopback WS port, active tunnel URL).
    pub fn set_transport_meta(&mut self, port: u16, ws_port: Option<u16>, tunnel_url: Option<String>) {
        if self.cfg.port != port || self.ws_port != ws_port || self.tunnel_url != tunnel_url {
            self.cfg.port = port;
            self.ws_port = ws_port;
            self.tunnel_url = tunnel_url;
            self.snapshots_dirty = true;
        }
    }

    /// Server monotonic clock in milliseconds (`u64` for [`ReliableChannel`]).
    #[inline]
    pub fn server_time_ms_u64(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.started).as_millis() as u64
    }

    /// Server monotonic clock in milliseconds (`u32`, wrapping, for wire headers).
    #[inline]
    pub fn server_time_ms(&self, now: Instant) -> u32 {
        self.server_time_ms_u64(now) as u32
    }

    /// Effective host name: configured `cfg.host_name` if non-empty, else the first connected player.
    pub fn host_name(&self) -> String {
        if let Some(ref configured) = self.cfg.host_name {
            let trimmed = configured.trim();
            if !trimmed.is_empty() {
                return truncate_utf8(trimmed, gottwoapples_mp_proto::MAX_NAME_BYTES);
            }
        }
        self.clients
            .iter()
            .min_by_key(|c| c.joined)
            .map(|c| c.name.clone())
            .unwrap_or_default()
    }

    /// Connected player ID of the effective session host, if currently connected.
    pub fn host_player_id(&self) -> Option<u16> {
        if let Some(ref configured) = self.cfg.host_name {
            let trimmed = configured.trim();
            if !trimmed.is_empty() {
                let target = truncate_utf8(trimmed, gottwoapples_mp_proto::MAX_NAME_BYTES);
                return self
                    .clients
                    .iter()
                    .find(|c| c.name.eq_ignore_ascii_case(&target))
                    .map(|c| c.id);
            }
        }
        self.clients
            .iter()
            .min_by_key(|c| c.joined)
            .map(|c| c.id)
    }

    /// Whether this server is configured/running in Cloudflare Tunnel mode.
    #[inline]
    pub fn uses_tunnel(&self) -> bool {
        self.cfg.tunnel || self.tunnel_url.is_some()
    }

    /// Returns a snapshot of the server's public metadata.
    pub fn info(&self) -> ServerInfo {
        ServerInfo {
            name: self.cfg.name.clone(),
            host_name: self.host_name(),
            players: self.clients.len().min(255) as u8,
            max_players: self.cfg.max_players,
            mp_version: MP_VERSION.to_owned(),
            proto_version: PROTO_VERSION,
            public: self.cfg.public,
            uses_tunnel: self.uses_tunnel(),
            port: self.cfg.port,
            ws_port: self.ws_port,
            tunnel_url: self.tunnel_url.clone(),
        }
    }

    /// Returns the current sorted roster `(id, name, ping_ms)`.
    pub fn roster(&self) -> Vec<RosterEntry> {
        let mut entries: Vec<RosterEntry> = self
            .clients
            .iter()
            .map(|c| RosterEntry {
                player_id: c.id,
                name: c.name.clone(),
                ping_ms: c.ping_ms,
            })
            .collect();
        entries.sort_by_key(|e| e.player_id);
        entries
    }

    #[inline]
    pub fn client(&self, id: u16) -> Option<&Client> {
        self.id_index.get(&id).and_then(|&idx| self.clients.get(idx))
    }

    #[inline]
    pub fn client_by_addr(&self, addr: SocketAddr) -> Option<usize> {
        self.addr_index.get(&addr).copied()
    }

    #[inline]
    fn client_idx_by_id(&self, id: u16) -> Option<usize> {
        self.id_index.get(&id).copied()
    }

    fn rebuild_client_indices(&mut self) {
        self.addr_index.clear();
        self.id_index.clear();
        for (idx, c) in self.clients.iter().enumerate() {
            self.addr_index.insert(c.addr, idx);
            self.id_index.insert(c.id, idx);
        }
    }

    fn alloc_player_id(&mut self) -> u16 {
        loop {
            self.next_player_id = self.next_player_id.wrapping_add(1);
            if self.next_player_id != 0 && !self.id_index.contains_key(&self.next_player_id) {
                return self.next_player_id;
            }
        }
    }

    fn alloc_session_token(&mut self) -> u32 {
        loop {
            // Simple xorshift32 step so tokens vary cleanly without external RNG crates.
            let mut x = self.next_session_token;
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            if x == 0 {
                x = 1;
            }
            self.next_session_token = x;
            if !self.clients.iter().any(|c| c.session_token == x) {
                return x;
            }
        }
    }

    fn alloc_ping_nonce(&mut self) -> u32 {
        let n = self.next_ping_nonce;
        self.next_ping_nonce = self.next_ping_nonce.wrapping_add(1).max(1);
        n
    }

    fn unique_name(&self, raw: &str) -> String {
        let base = sanitize_player_name(raw);
        if !self.clients.iter().any(|c| c.name.eq_ignore_ascii_case(&base)) {
            return base;
        }
        for n in 2u32..=9999 {
            let suffix = format!(" ({n})");
            let prefix = truncate_utf8(
                &base,
                gottwoapples_mp_proto::MAX_NAME_BYTES.saturating_sub(suffix.len()),
            );
            let candidate = format!("{prefix}{suffix}");
            if !self
                .clients
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case(&candidate))
            {
                return candidate;
            }
        }
        base
    }

    /// Processes one incoming datagram from `src`, emitting outbound datagrams through `emit`
    /// using an internal reusable scratch buffer on hot state/pose relay paths (zero per-recipient
    /// heap allocation).
    pub fn on_datagram_with<F>(&mut self, src: SocketAddr, buf: &[u8], now: Instant, mut emit: F)
    where
        F: FnMut(SocketAddr, &[u8]),
    {
        // Fast path for `PlayerPose` (19): validate structure and relay by patching header bytes
        // (`player_id`, `ack`, `ack_bits`) and truncating trailing clothing without decoding or
        // re-encoding any bone quaternions.
        if buf.len() >= HEADER_SIZE
            && buf[0..4] == MAGIC
            && buf[4] == PROTO_VERSION
            && buf[5] == PacketType::PlayerPose as u8
        {
            match parse_raw_player_pose(buf) {
                Ok(meta) => {
                    self.on_player_pose_raw(src, buf, meta, now, &mut emit);
                }
                Err(err) => {
                    self.cfg
                        .logger
                        .debug(format!("Ignoring malformed pose packet from {src}: {err}"));
                }
            }
            return;
        }

        let pkt = match Packet::decode(buf) {
            Ok(p) => p,
            Err(DecodeError::VersionMismatch { found, expected }) => {
                for (addr, bytes) in self.refuse_wire_version(src, found, expected, now) {
                    emit(addr, &bytes);
                }
                return;
            }
            Err(err) => {
                self.cfg.logger.debug(format!("Ignoring malformed packet from {src}: {err}"));
                return;
            }
        };

        let header = pkt.header;
        match pkt.payload {
            Payload::PlayerState(msg) => {
                self.on_player_state_with(src, header, msg, buf, now, &mut emit);
            }
            Payload::VehicleState(vstate) => {
                self.on_vehicle_state_with(src, header, vstate, buf, now, &mut emit);
            }
            Payload::EntityState(msg) => {
                self.on_entity_state_with(src, header, msg, now, &mut emit);
            }
            Payload::InfoRequest(req) => {
                for (addr, bytes) in self.on_info_request(src, req, now) {
                    emit(addr, &bytes);
                }
            }
            Payload::Hello(hello) => {
                for (addr, bytes) in self.on_hello(src, header, hello, now) {
                    emit(addr, &bytes);
                }
            }
            Payload::Ping(ping) => {
                for (addr, bytes) in self.on_ping(src, header, ping, now) {
                    emit(addr, &bytes);
                }
            }
            Payload::Pong(pong) => {
                self.on_pong(src, header, pong, now);
            }
            Payload::Bye(bye) => {
                for (addr, bytes) in self.on_bye(src, header, bye, now) {
                    emit(addr, &bytes);
                }
            }
            Payload::ReliableEvents(msg) => {
                for (addr, bytes) in self.on_reliable_events(src, header, msg, now) {
                    emit(addr, &bytes);
                }
            }
            Payload::AckOnly => {
                self.on_ack_only(src, header, now);
            }
            Payload::EntityAdmitRequest(req) => {
                for (addr, bytes) in self.on_entity_admit_request(src, header, req, now) {
                    emit(addr, &bytes);
                }
            }
            // Server-to-client packets ignored if received from a client.
            Payload::PlayerPose(_)
            | Payload::Welcome(_)
            | Payload::Refuse(_)
            | Payload::InfoResponse(_)
            | Payload::EntityAdmitted(_)
            | Payload::EntityOwnerChange(_)
            | Payload::EntityDespawn(_)
            | Payload::EntityListDigest(_) => {}
        }
    }

    /// Processes one incoming datagram from `src` and returns all outbound datagrams to send
    /// immediately (never delaying `PlayerState` or `VehicleState` for a periodic tick).
    pub fn on_datagram(&mut self, src: SocketAddr, buf: &[u8], now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        self.on_datagram_with(src, buf, now, |addr, bytes| {
            out.push((addr, bytes.to_vec()));
        });
        out
    }

    fn refuse_wire_version(
        &mut self,
        src: SocketAddr,
        found: u8,
        expected: u8,
        now: Instant,
    ) -> Vec<Datagram> {
        if let Some(&last) = self.refused_at.get(&src)
            && now.saturating_duration_since(last) < REFUSAL_COOLDOWN
        {
            return Vec::new();
        }
        self.refused_at.insert(src, now);
        let msg = truncate_utf8(&version_mismatch_message(expected, found), MAX_REASON_BYTES);
        self.cfg
            .logger
            .warn(format!("Rejected {src} due to protocol version mismatch (found v{found}, expected v{expected})."));
        let pkt = Packet::new(
            0,
            0,
            0,
            self.server_time_ms(now),
            Payload::Refuse(Refuse { reason: RefuseReason::VersionMismatch, message: msg }),
        );
        match pkt.encode() {
            Ok(bytes) => vec![(src, bytes)],
            Err(_) => Vec::new(),
        }
    }

    fn refuse_simple(
        &self,
        src: SocketAddr,
        reason: RefuseReason,
        message: String,
        now: Instant,
    ) -> Vec<Datagram> {
        let pkt = Packet::new(
            0,
            0,
            0,
            self.server_time_ms(now),
            Payload::Refuse(Refuse {
                reason,
                message: truncate_utf8(&message, MAX_REASON_BYTES),
            }),
        );
        match pkt.encode() {
            Ok(bytes) => vec![(src, bytes)],
            Err(_) => Vec::new(),
        }
    }

    fn on_info_request(&self, src: SocketAddr, req: InfoRequest, now: Instant) -> Vec<Datagram> {
        let resp = InfoResponse {
            nonce: req.nonce,
            server_name: self.cfg.name.clone(),
            host_name: self.host_name(),
            players: self.clients.len().min(255) as u8,
            max_players: self.cfg.max_players,
            mp_version: MP_VERSION.to_owned(),
            public: self.cfg.public,
            uses_tunnel: self.uses_tunnel(),
        };
        let pkt = Packet::new(
            0,
            0,
            0,
            self.server_time_ms(now),
            Payload::InfoResponse(resp),
        );
        match pkt.encode() {
            Ok(bytes) => vec![(src, bytes)],
            Err(_) => Vec::new(),
        }
    }

    fn mp_version_compatible(&self, client_ver: &str) -> bool {
        if self.cfg.strict_mp_version {
            return client_ver == MP_VERSION;
        }
        if client_ver.is_empty() || client_ver == MP_VERSION {
            return true;
        }
        let our_major = MP_VERSION.split('.').next();
        let their_major = client_ver.split('.').next();
        our_major.is_some() && our_major == their_major
    }

    fn on_hello(
        &mut self,
        src: SocketAddr,
        header: Header,
        hello: Hello,
        now: Instant,
    ) -> Vec<Datagram> {
        if !self.mp_version_compatible(&hello.mp_version) {
            let msg = format!(
                "MP version mismatch: client is {}, server requires {}.",
                hello.mp_version, MP_VERSION
            );
            self.cfg.logger.warn(format!("Refused {src}: {msg}"));
            return self.refuse_simple(src, RefuseReason::VersionMismatch, msg, now);
        }

        if (hello.caps & self.cfg.required_caps) != self.cfg.required_caps {
            let msg = format!(
                "Capability mismatch: client 0x{:08x} lacks required 0x{:08x}.",
                hello.caps, self.cfg.required_caps
            );
            self.cfg.logger.warn(format!("Refused {src}: {msg}"));
            return self.refuse_simple(src, RefuseReason::VersionMismatch, msg, now);
        }

        let now_ms = self.server_time_ms_u64(now);

        // Idempotent resend of HELLO (e.g. WELCOME was dropped).
        if let Some(idx) = self
            .client_by_addr(src)
            .filter(|&i| self.clients[i].hello_nonce == hello.nonce)
        {
            self.clients[idx].last_rx = now;
            self.clients[idx].reliable.process_header(&header, now_ms);
            return self.encode_welcome_for(idx, now).into_iter().collect();
        }

        let mut out = Vec::new();

        // Same endpoint reconnecting with a new nonce: replace prior session cleanly.
        if let Some(old_idx) = self.client_by_addr(src) {
            out.extend(self.remove_client(old_idx, ByeReason::Leaving, now));
        }

        if self.clients.len() >= usize::from(self.cfg.max_players) {
            self.cfg
                .logger
                .info(format!("Refused {src} ({}): server full.", hello.player_name));
            out.extend(self.refuse_simple(src, RefuseReason::ServerFull, String::new(), now));
            return out;
        }

        let id = self.alloc_player_id();
        let session_token = self.alloc_session_token();
        let name = self.unique_name(&hello.player_name);
        let negotiated_caps = hello.caps & self.cfg.server_caps;

        let mut reliable = ReliableChannel::new();
        reliable.process_header(&header, now_ms);

        let existing_players: Vec<(u16, String)> =
            self.clients.iter().map(|c| (c.id, c.name.clone())).collect();
        let existing_looks: Vec<(u16, PedLooksState)> = self
            .clients
            .iter()
            .filter_map(|c| c.last_looks.clone().map(|l| (c.id, l)))
            .collect();
        let mut existing_veh_looks: Vec<(u16, VehicleLooksState)> = self
            .vehicle_looks
            .values()
            .filter(|(owner, _)| self.id_index.contains_key(owner))
            .cloned()
            .collect();
        existing_veh_looks.sort_by_key(|(owner, l)| (*owner, l.net_id));

        let new_idx = self.clients.len();
        for existing in &mut self.clients {
            existing.last_pose_relay.push(None);
            existing.last_player_state_relay.push(None);
        }
        self.clients.push(Client {
            id,
            session_token,
            hello_nonce: hello.nonce,
            name: name.clone(),
            addr: src,
            caps: negotiated_caps,
            joined: now,
            last_rx: now,
            last_player_seq: None,
            last_pose_seq: None,
            last_pose_relay: vec![None; new_idx + 1],
            last_player_state_relay: vec![None; new_idx + 1],
            last_vehicle_state_relay: HashMap::new(),
            last_vehicle_seq: HashMap::new(),
            last_vehicle_motion: HashMap::new(),
            last_state: None,
            last_state_rx: None,
            last_looks: None,
            reliable,
            needs_reliable_ack: false,
            ping_ms: 0,
            srtt_ms: None,
            pending_ping: None,
            next_ping_at: now + self.cfg.ping_interval,
            packets_rx: 1,
        });
        self.client_pos.push(ClientPosEntry {
            id,
            has_pose: (negotiated_caps & caps::PED_POSE) != 0,
            pos: None,
        });
        self.addr_index.insert(src, new_idx);
        self.id_index.insert(id, new_idx);
        self.snapshots_dirty = true;

        self.cfg.logger.info(format!(
            "Player '{name}' (id={id}) joined from {src} ({}/{} players).",
            self.clients.len(),
            self.cfg.max_players
        ));

        if let Some(d) = self.encode_welcome_for(new_idx, now) {
            out.push(d);
        }

        // Send an immediate RTT probe to the new client.
        if let Some(d) = self.send_ping_to(new_idx, now) {
            out.push(d);
        }

        // Broadcast PlayerJoined for the newcomer to every other connected client.
        let join_ev = encode_player_joined(id, &name);
        for i in 0..self.clients.len() {
            if i == new_idx {
                continue;
            }
            self.clients[i].reliable.enqueue(0, join_ev.clone());
            out.extend(self.flush_reliable_for(i, now));
        }

        // Inform the newly joined client of players already in the session, followed by the
        // host's cached world time/weather state (after existing players so the newcomer's roster
        // already resolves the host's player_id when the World event arrives).
        let mut flush_new = false;
        if !existing_players.is_empty() {
            for (pid, pname) in existing_players {
                self.clients[new_idx]
                    .reliable
                    .enqueue(0, encode_player_joined(pid, &pname));
            }
            flush_new = true;
        }
        if let Some((host_id, world)) = self.last_world
            && host_id != id
            && self.host_player_id() == Some(host_id)
        {
            self.clients[new_idx]
                .reliable
                .enqueue(host_id, EventPayload::World(world));
            flush_new = true;
        }
        let host_changed = self.admin_host_id() != self.announced_host;
        if (negotiated_caps & caps::CHAT_COMMANDS) != 0 && !host_changed {
            let ids: Vec<u16> = self.ops.iter().copied().collect();
            let host = self.admin_host_id().unwrap_or(0);
            self.clients[new_idx]
                .reliable
                .enqueue(0, encode_op_list(host, &ids));
            flush_new = true;
        }
        if (negotiated_caps & caps::PED_LOOKS) != 0 {
            for (pid, looks) in existing_looks {
                self.clients[new_idx]
                    .reliable
                    .enqueue(pid, EventPayload::PedLooks(looks));
                flush_new = true;
            }
        }
        if (negotiated_caps & caps::VEHICLE_LOOKS) != 0 {
            for (owner_id, vlooks) in existing_veh_looks {
                self.clients[new_idx]
                    .reliable
                    .enqueue(owner_id, EventPayload::VehicleLooks(vlooks));
                flush_new = true;
            }
        }
        if flush_new {
            out.extend(self.flush_reliable_for(new_idx, now));
        }
        if host_changed {
            // First player in, or the configured host arrived: tell everyone who the host is.
            out.extend(self.broadcast_op_list(now));
        }

        out
    }

    fn encode_welcome_for(&mut self, idx: usize, now: Instant) -> Option<Datagram> {
        let now_ms = self.server_time_ms_u64(now);
        let host_name = self.host_name();
        let c = &mut self.clients[idx];
        let header = c.reliable.build_header(PacketType::Welcome, now_ms);
        c.needs_reliable_ack = false;
        let welcome = Welcome {
            nonce: c.hello_nonce,
            session_token: c.session_token,
            player_id: c.id,
            server_name: self.cfg.name.clone(),
            host_player_name: host_name,
            max_players: self.cfg.max_players,
            player_tick_hz: self.cfg.player_tick_hz,
            vehicle_tick_hz: self.cfg.vehicle_tick_hz,
            traffic_tick_hz: self.cfg.traffic_tick_hz,
            server_time_ms: now_ms as u32,
            caps: c.caps,
        };
        let pkt = Packet { header, payload: Payload::Welcome(welcome) };
        pkt.encode().ok().map(|b| (c.addr, b))
    }

    fn send_ping_to(&mut self, idx: usize, now: Instant) -> Option<Datagram> {
        let nonce = self.alloc_ping_nonce();
        let now_ms = self.server_time_ms_u64(now);
        let ping_interval = self.cfg.ping_interval;
        let c = &mut self.clients[idx];
        c.pending_ping = Some((nonce, now));
        c.next_ping_at = now + ping_interval;
        let header = c.reliable.build_header(PacketType::Ping, now_ms);
        c.needs_reliable_ack = false;
        let pkt = Packet {
            header,
            payload: Payload::Ping(Ping { client_time_ms: now_ms as u32, nonce }),
        };
        pkt.encode().ok().map(|b| (c.addr, b))
    }

    fn on_ping(&mut self, src: SocketAddr, header: Header, ping: Ping, now: Instant) -> Vec<Datagram> {
        let now_ms = self.server_time_ms_u64(now);
        let rx_ts = now_ms as u32;
        if let Some(idx) = self.client_by_addr(src) {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            let out_hdr = c.reliable.build_header(PacketType::Pong, now_ms);
            c.needs_reliable_ack = false;
            let pkt = Packet {
                header: out_hdr,
                payload: Payload::Pong(Pong {
                    client_time_ms: ping.client_time_ms,
                    server_rx_ms: rx_ts,
                    server_tx_ms: rx_ts,
                    nonce: ping.nonce,
                }),
            };
            return pkt.encode().ok().map(|b| (src, b)).into_iter().collect();
        }
        // Unconnected ping probe: still answer cleanly so latency tools work.
        let pkt = Packet::new(
            0,
            0,
            0,
            rx_ts,
            Payload::Pong(Pong {
                client_time_ms: ping.client_time_ms,
                server_rx_ms: rx_ts,
                server_tx_ms: rx_ts,
                nonce: ping.nonce,
            }),
        );
        pkt.encode().ok().map(|b| (src, b)).into_iter().collect()
    }

    fn on_pong(&mut self, src: SocketAddr, header: Header, pong: Pong, now: Instant) {
        let Some(idx) = self.client_by_addr(src) else { return };
        let now_ms = self.server_time_ms_u64(now);
        let c = &mut self.clients[idx];
        c.last_rx = now;
        c.packets_rx += 1;
        c.reliable.process_header(&header, now_ms);
        if let Some((expected_nonce, sent_at)) = c.pending_ping
            && expected_nonce == pong.nonce
        {
            c.pending_ping = None;
            let sample_ms = now.saturating_duration_since(sent_at).as_secs_f64() * 1000.0;
            let next_srtt = match c.srtt_ms {
                None => sample_ms,
                Some(prev) => 0.75 * prev + 0.25 * sample_ms,
            };
            c.srtt_ms = Some(next_srtt);
            c.ping_ms = next_srtt.round().clamp(0.0, f64::from(u16::MAX)) as u16;
        } else {
            Self::sync_reliable_rtt(c);
        }
    }

    fn sync_reliable_rtt(c: &mut Client) {
        if c.srtt_ms.is_none()
            && let Some(srtt) = c.reliable.srtt_ms()
        {
            c.ping_ms = srtt.round().clamp(0.0, f64::from(u16::MAX)) as u16;
        }
    }

    fn on_bye(&mut self, src: SocketAddr, header: Header, bye: Bye, now: Instant) -> Vec<Datagram> {
        let idx = self.client_by_addr(src).or_else(|| {
            (bye.session_token != 0)
                .then(|| self.clients.iter().position(|c| c.session_token == bye.session_token))
                .flatten()
        });
        let Some(idx) = idx else { return Vec::new() };
        if bye.session_token != 0 && self.clients[idx].session_token != bye.session_token {
            return Vec::new();
        }
        let now_ms = self.server_time_ms_u64(now);
        self.clients[idx].reliable.process_header(&header, now_ms);
        self.remove_client(idx, bye.reason, now)
    }

    fn on_ack_only(&mut self, src: SocketAddr, header: Header, now: Instant) {
        let Some(idx) = self.client_by_addr(src) else { return };
        let now_ms = self.server_time_ms_u64(now);
        let c = &mut self.clients[idx];
        c.last_rx = now;
        c.packets_rx += 1;
        c.reliable.process_header(&header, now_ms);
        Self::sync_reliable_rtt(c);
    }

    /// Relays a `PlayerState` with per-recipient distance tiering (`30 / 10 / 2 / 1 Hz` at
    /// `120 / 300 / 800 m`), preserving `header.seq` and `header.timestamp_ms` verbatim and
    /// reusing `self.tx_scratch` with zero per-recipient heap allocation.
    ///
    /// First state after join, teleports, and seat changes bypass the tier interval and relay at once.
    fn on_player_state_with<F>(
        &mut self,
        src: SocketAddr,
        header: Header,
        msg: PlayerStateMsg,
        raw_buf: &[u8],
        now: Instant,
        emit: &mut F,
    ) where
        F: FnMut(SocketAddr, &[u8]),
    {
        let Some(idx) = self.client_by_addr(src) else { return };
        let now_ms = self.server_time_ms_u64(now);
        let (sender_id, force_immediate) = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            if c.last_player_seq.is_some_and(|last| !seq_newer(header.seq, last)) {
                return;
            }
            let force = match (c.last_state, c.last_state_rx) {
                (None, _) => true,
                (Some(prev), prev_rx) => {
                    let dt_s = prev_rx
                        .map_or(0.033, |t| now.saturating_duration_since(t).as_secs_f32());
                    is_seat_change(&prev, &msg.state)
                        || is_teleport_jump(
                            prev.pos,
                            prev.vel,
                            msg.state.pos,
                            msg.state.vel,
                            dt_s,
                            PLAYER_TELEPORT_MIN_M,
                        )
                }
            };
            c.last_player_seq = Some(header.seq);
            c.last_state = Some(msg.state);
            c.last_state_rx = Some(now);
            (c.id, force)
        };
        self.client_pos[idx].pos = Some(msg.state.pos);

        let pkt_len = raw_buf.len();
        if pkt_len < HEADER_SIZE + 2 || pkt_len > MAX_PACKET_SIZE {
            return;
        }
        self.tx_scratch[..pkt_len].copy_from_slice(raw_buf);
        self.tx_scratch[HEADER_SIZE..HEADER_SIZE + 2].copy_from_slice(&sender_id.to_le_bytes());

        let tiers = self.cfg.state_tiers;
        let near_sq = tiers.near_m * tiers.near_m;
        let mid_sq = tiers.mid_m * tiers.mid_m;
        let far_sq = tiers.far_m * tiers.far_m;
        let subject_pos = msg.state.pos;
        let has_filter = self.cfg.max_relay_distance_m.is_some() || self.cfg.relay_filter.is_some();

        for i in 0..self.clients.len() {
            if i == idx {
                continue;
            }
            let rpos = self.client_pos[i].pos;
            if has_filter && !self.cfg.should_relay(sender_id, self.clients[i].id, subject_pos, rpos) {
                continue;
            }
            let tier = match rpos {
                Some(rp) => {
                    let d2 = vec3_dist_sq(subject_pos, rp);
                    if !d2.is_finite() || d2 <= near_sq {
                        StateRelayTier::Near
                    } else if d2 <= mid_sq {
                        StateRelayTier::Mid
                    } else if d2 <= far_sq {
                        StateRelayTier::Far
                    } else {
                        StateRelayTier::Distant
                    }
                }
                None => StateRelayTier::Near,
            };
            let min_interval = tiers.min_interval(tier);
            let slot = &mut self.clients[i].last_player_state_relay[idx];
            let allow = if force_immediate || min_interval.is_zero() {
                true
            } else {
                match *slot {
                    None => true,
                    Some(last_sent) => now.saturating_duration_since(last_sent) >= min_interval,
                }
            };
            if !allow {
                continue;
            }
            *slot = Some(now);
            let (ack, ack_bits) = self.clients[i].reliable.ack_state();
            let addr = self.clients[i].addr;
            self.tx_scratch[8..10].copy_from_slice(&ack.to_le_bytes());
            self.tx_scratch[10..14].copy_from_slice(&ack_bits.to_le_bytes());
            emit(addr, &self.tx_scratch[..pkt_len]);
        }
    }

    /// Returns `true` if `sender_id` is among the `max_senders` nearest `PED_POSE`-capable peers
    /// to `recipient_idx` (tie-breaking deterministically by smaller `player_id`).
    #[inline]
    fn is_within_nearest_pose_cap(
        &self,
        recipient_idx: usize,
        sender_id: u16,
        sender_dist_sq: f32,
        max_senders: usize,
    ) -> bool {
        if max_senders == 0 {
            return false;
        }
        if self.client_pos.len().saturating_sub(1) <= max_senders {
            return true;
        }
        let r_entry = self.client_pos[recipient_idx];
        let r_id = r_entry.id;
        let r_pos = r_entry.pos;
        let mut closer = 0usize;
        for p in &self.client_pos {
            if !p.has_pose || p.id == r_id || p.id == sender_id {
                continue;
            }
            let d2 = match (r_pos, p.pos) {
                (Some(rp), Some(pp)) => vec3_dist_sq(pp, rp),
                _ => 0.0,
            };
            if d2 < sender_dist_sq || (d2 == sender_dist_sq && p.id < sender_id) {
                closer += 1;
                if closer >= max_senders {
                    return false;
                }
            }
        }
        true
    }

    /// Relays a validated raw `PlayerPose` datagram by patching header bytes (`player_id` and
    /// per-recipient `(ack, ack_bits)`) without decoding or re-encoding any bone quaternions,
    /// truncating trailing clothing bytes for Mid/Far recipients, and capping each recipient to
    /// its nearest `pose_tiers.max_senders_per_recipient` (default 24) pose senders.
    fn on_player_pose_raw<F>(
        &mut self,
        src: SocketAddr,
        raw_buf: &[u8],
        meta: RawPoseMeta,
        now: Instant,
        emit: &mut F,
    ) where
        F: FnMut(SocketAddr, &[u8]),
    {
        let Some(idx) = self.client_by_addr(src) else { return };
        let now_ms = self.server_time_ms_u64(now);
        let (sender_id, sender_pos) = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&meta.header, now_ms);
            Self::sync_reliable_rtt(c);
            if (c.caps & caps::PED_POSE) == 0 {
                return;
            }
            if c.last_pose_seq.is_some_and(|last| !seq_newer(meta.pose_seq, last)) {
                return;
            }
            c.last_pose_seq = Some(meta.pose_seq);
            (c.id, c.pos())
        };

        let full_len = raw_buf.len();
        let tiers = self.cfg.pose_tiers;
        let close_sq = tiers.close_m * tiers.close_m;
        let mid_sq = tiers.mid_m * tiers.mid_m;
        let far_sq = tiers.far_m * tiers.far_m;
        let max_senders = tiers.max_senders_per_recipient;
        let has_filter = self.cfg.max_relay_distance_m.is_some() || self.cfg.relay_filter.is_some();
        let mut scratch_loaded = false;
        self.pose_stripped_targets.clear();

        for i in 0..self.clients.len() {
            if i == idx {
                continue;
            }
            // Capability isolation: old clients without PED_POSE never receive packet type 19.
            if !self.client_pos[i].has_pose {
                continue;
            }
            let rpos = self.client_pos[i].pos;
            if has_filter
                && let Some(spos) = sender_pos
                && !self.cfg.should_relay(sender_id, self.clients[i].id, spos, rpos)
            {
                continue;
            }
            let (dist_sq, tier) = match (sender_pos, rpos) {
                (Some(spos), Some(rp)) => {
                    let d2 = vec3_dist_sq(spos, rp);
                    let t = if !d2.is_finite() || d2 <= close_sq {
                        PoseRelayTier::Close
                    } else if d2 <= mid_sq {
                        PoseRelayTier::Mid
                    } else if d2 <= far_sq {
                        PoseRelayTier::Far
                    } else {
                        PoseRelayTier::Culled
                    };
                    (d2, t)
                }
                // Before both peers report an initial PlayerState position, treat as close range.
                _ => (0.0, PoseRelayTier::Close),
            };
            let Some(min_interval) = tiers.min_interval(tier) else {
                continue;
            };
            let allow = match self.clients[i].last_pose_relay[idx] {
                None => true,
                Some(rec) => {
                    min_interval.is_zero()
                        || now.saturating_duration_since(rec.last_sent_at) >= min_interval
                        || (meta.is_keyframe
                            && rec.last_keyframe_at.is_none_or(|t| {
                                now.saturating_duration_since(t) >= tiers.keyframe_bypass_cooldown
                            }))
                }
            };
            if !allow {
                continue;
            }
            if !self.is_within_nearest_pose_cap(i, sender_id, dist_sq, max_senders) {
                continue;
            }

            let prev_kf = self.clients[i].last_pose_relay[idx].and_then(|r| r.last_keyframe_at);
            self.clients[i].last_pose_relay[idx] = Some(PoseRelayRecord {
                last_sent_at: now,
                last_keyframe_at: if meta.is_keyframe { Some(now) } else { prev_kf },
            });

            let strip_clothing = meta.has_clothing && tier != PoseRelayTier::Close;
            if strip_clothing {
                self.pose_stripped_targets.push(i);
            } else {
                if !scratch_loaded {
                    self.tx_scratch[..full_len].copy_from_slice(raw_buf);
                    self.tx_scratch[POSE_OFFSET_PLAYER_ID..POSE_OFFSET_PLAYER_ID + 2]
                        .copy_from_slice(&sender_id.to_le_bytes());
                    scratch_loaded = true;
                }
                let (ack, ack_bits) = self.clients[i].reliable.ack_state();
                let addr = self.clients[i].addr;
                self.tx_scratch[8..10].copy_from_slice(&ack.to_le_bytes());
                self.tx_scratch[10..14].copy_from_slice(&ack_bits.to_le_bytes());
                emit(addr, &self.tx_scratch[..full_len]);
            }
        }

        if !self.pose_stripped_targets.is_empty() {
            let stripped_len = meta.clothing_offset;
            if !scratch_loaded {
                self.tx_scratch[..stripped_len].copy_from_slice(&raw_buf[..stripped_len]);
                self.tx_scratch[POSE_OFFSET_PLAYER_ID..POSE_OFFSET_PLAYER_ID + 2]
                    .copy_from_slice(&sender_id.to_le_bytes());
            }
            // Clear wire-only HAS_CLOTHING bit and truncate at `clothing_offset`.
            self.tx_scratch[POSE_OFFSET_FLAGS] &= !POSE_WIRE_HAS_CLOTHING;
            for k in 0..self.pose_stripped_targets.len() {
                let i = self.pose_stripped_targets[k];
                let (ack, ack_bits) = self.clients[i].reliable.ack_state();
                let addr = self.clients[i].addr;
                self.tx_scratch[8..10].copy_from_slice(&ack.to_le_bytes());
                self.tx_scratch[10..14].copy_from_slice(&ack_bits.to_le_bytes());
                emit(addr, &self.tx_scratch[..stripped_len]);
            }
        }
    }

    /// Relays a `VehicleState` with per-recipient distance tiering (`30 / 10 / 2 / 1 Hz` at
    /// `120 / 300 / 800 m`), preserving `header.seq` and `header.timestamp_ms` verbatim and
    /// reusing `self.tx_scratch` with zero per-recipient heap allocation.
    fn on_vehicle_state_with<F>(
        &mut self,
        src: SocketAddr,
        header: Header,
        vstate: VehicleState,
        raw_buf: &[u8],
        now: Instant,
        emit: &mut F,
    ) where
        F: FnMut(SocketAddr, &[u8]),
    {
        let Some(idx) = self.client_by_addr(src) else { return };
        let now_ms = self.server_time_ms_u64(now);
        let (sender_id, force_immediate) = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            if c.last_vehicle_seq
                .get(&vstate.net_id)
                .is_some_and(|&last| !seq_newer(header.seq, last))
            {
                return;
            }
            let force = match c.last_vehicle_motion.get(&vstate.net_id) {
                None => true,
                Some(&(prev_pos, prev_vel, prev_rx)) => {
                    let dt_s = now.saturating_duration_since(prev_rx).as_secs_f32();
                    is_teleport_jump(
                        prev_pos,
                        prev_vel,
                        vstate.pos,
                        vstate.lin_vel,
                        dt_s,
                        VEHICLE_TELEPORT_MIN_M,
                    )
                }
            };
            c.last_vehicle_seq.insert(vstate.net_id, header.seq);
            c.last_vehicle_motion
                .insert(vstate.net_id, (vstate.pos, vstate.lin_vel, now));
            (c.id, force)
        };

        let pkt_len = raw_buf.len();
        if pkt_len < HEADER_SIZE + 6 || pkt_len > MAX_PACKET_SIZE {
            return;
        }
        self.tx_scratch[..pkt_len].copy_from_slice(raw_buf);
        // VehicleState payload layout: net_id[4] at 18..22, owner_id[2] at 22..24.
        self.tx_scratch[HEADER_SIZE + 4..HEADER_SIZE + 6]
            .copy_from_slice(&sender_id.to_le_bytes());

        let tiers = self.cfg.state_tiers;
        let near_sq = tiers.near_m * tiers.near_m;
        let mid_sq = tiers.mid_m * tiers.mid_m;
        let far_sq = tiers.far_m * tiers.far_m;
        let has_filter = self.cfg.max_relay_distance_m.is_some() || self.cfg.relay_filter.is_some();
        let subject_pos = vstate.pos;
        for i in 0..self.clients.len() {
            if i == idx {
                continue;
            }
            let rpos = self.client_pos[i].pos;
            if has_filter && !self.cfg.should_relay(sender_id, self.clients[i].id, subject_pos, rpos) {
                continue;
            }
            let tier = match rpos {
                Some(rp) => {
                    let d2 = vec3_dist_sq(subject_pos, rp);
                    if !d2.is_finite() || d2 <= near_sq {
                        StateRelayTier::Near
                    } else if d2 <= mid_sq {
                        StateRelayTier::Mid
                    } else if d2 <= far_sq {
                        StateRelayTier::Far
                    } else {
                        StateRelayTier::Distant
                    }
                }
                None => StateRelayTier::Near,
            };
            let min_interval = tiers.min_interval(tier);
            if !force_immediate && !min_interval.is_zero() {
                if let Some(&last_sent) = self.clients[i].last_vehicle_state_relay.get(&vstate.net_id)
                    && now.saturating_duration_since(last_sent) < min_interval
                {
                    continue;
                }
                self.clients[i]
                    .last_vehicle_state_relay
                    .insert(vstate.net_id, now);
            } else if !min_interval.is_zero() {
                self.clients[i]
                    .last_vehicle_state_relay
                    .insert(vstate.net_id, now);
            }
            let (ack, ack_bits) = self.clients[i].reliable.ack_state();
            let addr = self.clients[i].addr;
            self.tx_scratch[8..10].copy_from_slice(&ack.to_le_bytes());
            self.tx_scratch[10..14].copy_from_slice(&ack_bits.to_le_bytes());
            emit(addr, &self.tx_scratch[..pkt_len]);
        }
    }

    fn on_reliable_events(
        &mut self,
        src: SocketAddr,
        header: Header,
        msg: ReliableEventsMsg,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);

        let (sender_id, delivered) = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.needs_reliable_ack = true;
            let evs = c.reliable.on_receive(&header, &msg.events, now_ms);
            Self::sync_reliable_rtt(c);
            (c.id, evs)
        };
        // Admin commands are handled by the server and never relayed to other players.
        let (admin_cmds, delivered): (Vec<_>, Vec<_>) = delivered
            .into_iter()
            .partition(|ev| matches!(ev.payload, EventPayload::Admin(_)));

        let mut out = Vec::new();

        if !delivered.is_empty() {
            for ev in &delivered {
                if let EventPayload::PedLooks(ref looks) = ev.payload {
                    let should_update = self.clients[idx]
                        .last_looks
                        .as_ref()
                        .is_none_or(|prev| looks.version >= prev.version);
                    if should_update {
                        self.clients[idx].last_looks = Some(looks.clone());
                    }
                } else if let EventPayload::VehicleLooks(ref vlooks) = ev.payload
                    && vlooks.net_id != 0
                {
                    let should_update = self.vehicle_looks.get(&vlooks.net_id).is_none_or(
                        |(prev_owner, prev)| {
                            *prev_owner != sender_id
                                || vlooks.model != prev.model
                                || vlooks.version >= prev.version
                        },
                    );
                    if should_update {
                        if self.vehicle_looks.len() >= MAX_CACHED_VEHICLE_LOOKS
                            && !self.vehicle_looks.contains_key(&vlooks.net_id)
                            && let Some(&evict_id) = self.vehicle_looks.keys().next()
                        {
                            self.vehicle_looks.remove(&evict_id);
                        }
                        self.vehicle_looks
                            .insert(vlooks.net_id, (sender_id, vlooks.clone()));
                    }
                }
            }
            if self.host_player_id() == Some(sender_id) {
                for ev in &delivered {
                    if let EventPayload::World(world) = ev.payload {
                        self.last_world = Some((sender_id, world));
                    }
                }
            }
            for i in 0..self.clients.len() {
                if self.clients[i].id == sender_id {
                    continue;
                }
                let mut enqueued_any = false;
                for ev in &delivered {
                    if matches!(ev.payload, EventPayload::PedLooks(_))
                        && (self.clients[i].caps & caps::PED_LOOKS) == 0
                    {
                        // Do not send tag 14 to legacy 1.0.1 clients that did not negotiate PED_LOOKS.
                        continue;
                    }
                    if matches!(ev.payload, EventPayload::VehicleLooks(_))
                        && (self.clients[i].caps & caps::VEHICLE_LOOKS) == 0
                    {
                        // Do not send tag 15 to legacy 1.0.1 / pre-VEHICLE_LOOKS clients.
                        continue;
                    }
                    // Stamp authoritative non-zero sender_id; per-recipient ReliableChannel
                    // assigns monotonic per-sender event_seq starting at 0 for each recipient.
                    self.clients[i].reliable.enqueue(sender_id, ev.payload.clone());
                    enqueued_any = true;
                }
                if enqueued_any {
                    out.extend(self.flush_reliable_for(i, now));
                }
            }
        }

        // Flush any due reliable packets for the sender; if none were sent, emit an immediate AckOnly.
        out.extend(self.flush_reliable_for(idx, now));
        if self.clients[idx].needs_reliable_ack {
            if let Some(pkt) = self.clients[idx].reliable.poll_ack_packet(now_ms)
                && let Ok(bytes) = pkt.encode()
            {
                out.push((self.clients[idx].addr, bytes));
            }
            self.clients[idx].needs_reliable_ack = false;
        }

        // Run admin commands last: a kick removes a client and shifts `idx`.
        for ev in admin_cmds {
            if let EventPayload::Admin(cmd) = ev.payload {
                out.extend(self.handle_admin(sender_id, cmd, now));
            }
        }

        out
    }

    /// Whether `player_id` is the session host or an operator.
    pub fn is_op_or_host(&self, player_id: u16) -> bool {
        self.admin_host_id() == Some(player_id) || self.ops.contains(&player_id)
    }

    /// The host when it has command rights (`host_admin`), else `None`: on a dedicated server
    /// the longest-connected player still drives time and weather but gets no commands.
    pub fn admin_host_id(&self) -> Option<u16> {
        if self.cfg.host_admin.unwrap_or(true) {
            self.host_player_id()
        } else {
            None
        }
    }

    /// Current operator player IDs (ascending).
    pub fn op_ids(&self) -> Vec<u16> {
        self.ops.iter().copied().collect()
    }

    /// Queues a server-originated (`sender_id == 0`) session event for one player that negotiated
    /// [`caps::CHAT_COMMANDS`] and flushes it. Returns `None` if the player is gone or their mod
    /// is too old to understand it.
    fn send_command_event(
        &mut self,
        player_id: u16,
        payload: EventPayload,
        now: Instant,
    ) -> Option<Vec<Datagram>> {
        let idx = self.client_idx_by_id(player_id)?;
        if (self.clients[idx].caps & caps::CHAT_COMMANDS) == 0 {
            return None;
        }
        self.clients[idx].reliable.enqueue(0, payload);
        Some(self.flush_reliable_for(idx, now))
    }

    fn notice(&mut self, player_id: u16, text: &str, now: Instant) -> Vec<Datagram> {
        self.send_command_event(player_id, encode_notice(text), now)
            .unwrap_or_default()
    }

    fn broadcast_op_list(&mut self, now: Instant) -> Vec<Datagram> {
        let ids = self.op_ids();
        self.announced_host = self.admin_host_id();
        let host = self.announced_host.unwrap_or(0);
        let mut out = Vec::new();
        let targets: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
        for id in targets {
            if let Some(d) = self.send_command_event(id, encode_op_list(host, &ids), now) {
                out.extend(d);
            }
        }
        out
    }

    fn player_name(&self, player_id: u16) -> Option<String> {
        self.client_idx_by_id(player_id)
            .map(|i| self.clients[i].name.clone())
    }

    /// Grants (`op == true`) or revokes operator rights from `player_id` (server console / host).
    /// Returns outbound datagrams and a short result message.
    pub fn set_op(&mut self, player_id: u16, op: bool, now: Instant) -> (Vec<Datagram>, String) {
        let Some(name) = self.player_name(player_id) else {
            return (Vec::new(), format!("No player with id {player_id}."));
        };
        if self.admin_host_id() == Some(player_id) {
            return (
                Vec::new(),
                format!("{name} is the host and already has every permission."),
            );
        }
        let changed = if op {
            self.ops.insert(player_id)
        } else {
            self.ops.remove(&player_id)
        };
        if !changed {
            let msg = if op {
                format!("{name} is already an OP.")
            } else {
                format!("{name} is not an OP.")
            };
            return (Vec::new(), msg);
        }
        self.cfg.logger.info(format!(
            "{} OP for '{name}' (id={player_id}).",
            if op { "Granted" } else { "Removed" }
        ));
        let mut out = self.broadcast_op_list(now);
        let to_target = if op {
            "You are now an OP. Type /help to see your commands."
        } else {
            "You are no longer an OP."
        };
        out.extend(self.notice(player_id, to_target, now));
        let msg = if op {
            format!("{name} is now an OP.")
        } else {
            format!("{name} is no longer an OP.")
        };
        (out, msg)
    }

    /// Grants or revokes OP by case-insensitive display name.
    pub fn set_op_by_name(
        &mut self,
        name: &str,
        op: bool,
        now: Instant,
    ) -> (Vec<Datagram>, String) {
        match self
            .clients
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .map(|c| c.id)
        {
            Some(id) => self.set_op(id, op, now),
            None => (Vec::new(), format!("No player named '{name}'.")),
        }
    }

    /// Checks permissions for and runs one [`AdminCommand`] sent by `sender_id`.
    pub fn handle_admin(
        &mut self,
        sender_id: u16,
        cmd: AdminCommand,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(sender_name) = self.player_name(sender_id) else {
            return Vec::new();
        };
        let host_id = self.admin_host_id();
        let is_host = host_id == Some(sender_id);
        let mut out = Vec::new();

        if let AdminCommand::Op { player_id } | AdminCommand::Deop { player_id } = cmd {
            if !is_host {
                out.extend(self.notice(sender_id, "Only the host can give or remove OP.", now));
                return out;
            }
            let (d, msg) = self.set_op(player_id, matches!(cmd, AdminCommand::Op { .. }), now);
            out.extend(d);
            out.extend(self.notice(sender_id, &msg, now));
            return out;
        }

        if !self.is_op_or_host(sender_id) {
            out.extend(self.notice(
                sender_id,
                "You need to be the host or an OP to do that.",
                now,
            ));
            return out;
        }

        let missing = |id: u16| format!("Player #{id} is no longer in the session.");
        match cmd {
            AdminCommand::Op { .. } | AdminCommand::Deop { .. } => {}
            AdminCommand::Kick { player_id, reason } => {
                let Some(target) = self.player_name(player_id) else {
                    out.extend(self.notice(sender_id, &missing(player_id), now));
                    return out;
                };
                if player_id == sender_id {
                    out.extend(self.notice(sender_id, "You can't kick yourself.", now));
                } else if host_id == Some(player_id) {
                    out.extend(self.notice(sender_id, "You can't kick the host.", now));
                } else {
                    let reason = reason.trim();
                    let msg = if reason.is_empty() {
                        format!("You were kicked by {sender_name}.")
                    } else {
                        format!("You were kicked by {sender_name}: {reason}")
                    };
                    self.cfg.logger.info(format!(
                        "'{sender_name}' (id={sender_id}) kicked '{target}' (id={player_id})."
                    ));
                    out.extend(self.kick(player_id, Some(&msg), now));
                    out.extend(self.notice(sender_id, &format!("Kicked {target}."), now));
                }
            }
            AdminCommand::TeleportPlayerToPlayer {
                player_id,
                target_id,
            } => {
                let (Some(who), Some(to)) =
                    (self.player_name(player_id), self.player_name(target_id))
                else {
                    let gone = if self.player_name(player_id).is_none() {
                        player_id
                    } else {
                        target_id
                    };
                    out.extend(self.notice(sender_id, &missing(gone), now));
                    return out;
                };
                if player_id == target_id {
                    out.extend(self.notice(sender_id, "Pick two different players.", now));
                    return out;
                }
                match self.send_command_event(player_id, encode_teleport_to_player(target_id), now)
                {
                    Some(d) => {
                        out.extend(d);
                        if player_id != sender_id {
                            out.extend(self.notice(
                                player_id,
                                &format!("{sender_name} teleported you to {to}."),
                                now,
                            ));
                        }
                        out.extend(self.notice(
                            sender_id,
                            &format!("Teleporting {who} to {to}."),
                            now,
                        ));
                    }
                    None => out.extend(self.notice(
                        sender_id,
                        &format!("{who}'s mod is too old for teleport commands."),
                        now,
                    )),
                }
            }
            AdminCommand::TeleportAllToPlayer { target_id } => {
                let Some(to) = self.player_name(target_id) else {
                    out.extend(self.notice(sender_id, &missing(target_id), now));
                    return out;
                };
                let movers: Vec<u16> = self
                    .clients
                    .iter()
                    .map(|c| c.id)
                    .filter(|&id| id != target_id)
                    .collect();
                let mut moved = 0usize;
                for id in movers {
                    if let Some(d) =
                        self.send_command_event(id, encode_teleport_to_player(target_id), now)
                    {
                        out.extend(d);
                        moved += 1;
                    }
                }
                out.extend(self.notice(
                    sender_id,
                    &format!("Teleporting {moved} player(s) to {to}."),
                    now,
                ));
            }
            AdminCommand::TeleportAllToPos { pos } => {
                let movers: Vec<u16> = self.clients.iter().map(|c| c.id).collect();
                let mut moved = 0usize;
                for id in movers {
                    if let Some(d) = self.send_command_event(id, encode_teleport_to_pos(pos), now) {
                        out.extend(d);
                        moved += 1;
                    }
                }
                out.extend(self.notice(
                    sender_id,
                    &format!("Teleporting {moved} player(s) to {sender_name}'s waypoint."),
                    now,
                ));
            }
            AdminCommand::SetTime { hour, minute } => {
                let Some(hid) = host_id else { return out };
                match self.send_command_event(hid, encode_set_time(hour, minute), now) {
                    Some(d) => {
                        out.extend(d);
                        out.extend(self.notice(
                            sender_id,
                            &format!("Time set to {hour:02}:{minute:02}."),
                            now,
                        ));
                    }
                    None => out.extend(self.notice(
                        sender_id,
                        "The host's mod is too old for /time.",
                        now,
                    )),
                }
            }
            AdminCommand::SetWeather { weather } => {
                let Some(hid) = host_id else { return out };
                match self.send_command_event(hid, encode_set_weather(weather), now) {
                    Some(d) => {
                        out.extend(d);
                        let what = if weather < 0 {
                            "back to the natural cycle".to_owned()
                        } else {
                            format!("to {weather}")
                        };
                        out.extend(self.notice(sender_id, &format!("Weather set {what}."), now));
                    }
                    None => out.extend(self.notice(
                        sender_id,
                        "The host's mod is too old for /weather.",
                        now,
                    )),
                }
            }
        }
        out
    }

    fn on_entity_admit_request(
        &mut self,
        src: SocketAddr,
        header: Header,
        req: gottwoapples_mp_proto::EntityAdmitRequest,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);
        let sender_id = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            c.id
        };

        let Some(admitted) = self.registry.admit(sender_id, req, now) else {
            return Vec::new();
        };

        let mut out = Vec::with_capacity(self.clients.len());
        for c in &mut self.clients {
            let payload = if c.id == sender_id {
                admitted
            } else {
                EntityAdmitted { local_token: 0, ..admitted }
            };
            let hdr = c.reliable.build_header(PacketType::EntityAdmitted, now_ms);
            c.needs_reliable_ack = false;
            let pkt = Packet { header: hdr, payload: Payload::EntityAdmitted(payload) };
            if let Ok(bytes) = pkt.encode() {
                out.push((c.addr, bytes));
            }
        }
        out
    }

    fn on_entity_state_with<F>(
        &mut self,
        src: SocketAddr,
        header: Header,
        msg: EntityStateMsg,
        now: Instant,
        emit: &mut F,
    ) where
        F: FnMut(SocketAddr, &[u8]),
    {
        let Some(idx) = self.client_by_addr(src) else { return };
        let now_ms = self.server_time_ms_u64(now);
        let sender_id = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            c.id
        };

        let accepted = self.registry.update_states(sender_id, &msg, now);
        if accepted.is_empty() {
            return;
        }
        let relay = EntityStateMsg { entries: accepted };
        let base_pkt = Packet {
            header: Header::new(PacketType::EntityState, header.seq, 0, 0, header.timestamp_ms),
            payload: Payload::EntityState(relay),
        };
        let Ok(base_bytes) = base_pkt.encode() else {
            return;
        };
        let pkt_len = base_bytes.len();
        if pkt_len > MAX_PACKET_SIZE {
            return;
        }
        self.tx_scratch[..pkt_len].copy_from_slice(&base_bytes);
        for i in 0..self.clients.len() {
            if self.clients[i].id == sender_id {
                continue;
            }
            let (ack, ack_bits) = self.clients[i].reliable.ack_state();
            let addr = self.clients[i].addr;
            self.tx_scratch[8..10].copy_from_slice(&ack.to_le_bytes());
            self.tx_scratch[10..14].copy_from_slice(&ack_bits.to_le_bytes());
            emit(addr, &self.tx_scratch[..pkt_len]);
        }
    }

    fn flush_reliable_for(&mut self, idx: usize, now: Instant) -> Vec<Datagram> {
        let now_ms = self.server_time_ms_u64(now);
        let c = &mut self.clients[idx];
        let pkts = c.reliable.poll_send(now_ms);
        if !pkts.is_empty() {
            c.needs_reliable_ack = false;
        }
        let addr = c.addr;
        pkts.into_iter()
            .filter_map(|p| p.encode().ok().map(|b| (addr, b)))
            .collect()
    }

    /// Removes client `idx`, broadcasts a reliable `PlayerLeft` event, and transfers/despawns
    /// any traffic entities owned by that player.
    fn remove_client(&mut self, idx: usize, reason: ByeReason, now: Instant) -> Vec<Datagram> {
        let was_host = self.admin_host_id() == Some(self.clients[idx].id);
        let leaving = self.clients.remove(idx);
        let ops_changed = if was_host {
            let had_ops = !self.ops.is_empty();
            self.ops.clear();
            had_ops
        } else {
            self.ops.remove(&leaving.id)
        };
        self.client_pos.remove(idx);
        self.rebuild_client_indices();
        self.snapshots_dirty = true;
        if self.last_world.is_some_and(|(sid, _)| sid == leaving.id) {
            self.last_world = None;
        }
        self.vehicle_looks.retain(|_, (owner, _)| *owner != leaving.id);
        let now_ms = self.server_time_ms_u64(now);

        self.cfg.logger.info(format!(
            "Player '{}' (id={}) left ({reason:?}). {}/{} players.",
            leaving.name,
            leaving.id,
            self.clients.len(),
            self.cfg.max_players
        ));

        let mut out = Vec::new();
        let leave_ev = encode_player_left(leaving.id, &leaving.name, reason);
        for i in 0..self.clients.len() {
            self.clients[i].last_pose_relay.remove(idx);
            self.clients[i].last_player_state_relay.remove(idx);
            for net_id in leaving.last_vehicle_seq.keys() {
                self.clients[i].last_vehicle_state_relay.remove(net_id);
            }
            self.clients[i].reliable.forget_sender(leaving.id);
            self.clients[i].reliable.enqueue(0, leave_ev.clone());
            out.extend(self.flush_reliable_for(i, now));
        }
        if was_host && ops_changed {
            self.cfg.logger.info("Host left: operator list cleared.");
        }
        if ops_changed || self.admin_host_id() != self.announced_host {
            out.extend(self.broadcast_op_list(now));
        }

        // Transfer or despawn traffic entities owned by the departing player.
        let remaining: Vec<(u16, Option<[f32; 3]>)> =
            self.clients.iter().map(|c| (c.id, c.pos())).collect();
        let outcome = self.registry.on_player_leave(leaving.id, &remaining);
        for change in outcome.owner_changes {
            for c in &mut self.clients {
                let hdr = c
                    .reliable
                    .build_header(PacketType::EntityOwnerChange, now_ms);
                c.needs_reliable_ack = false;
                let pkt = Packet { header: hdr, payload: Payload::EntityOwnerChange(change) };
                if let Ok(bytes) = pkt.encode() {
                    out.push((c.addr, bytes));
                }
            }
        }
        for despawn in outcome.despawns {
            for c in &mut self.clients {
                let hdr = c.reliable.build_header(PacketType::EntityDespawn, now_ms);
                c.needs_reliable_ack = false;
                let pkt = Packet { header: hdr, payload: Payload::EntityDespawn(despawn) };
                if let Ok(bytes) = pkt.encode() {
                    out.push((c.addr, bytes));
                }
            }
        }

        out
    }

    /// Kicks a connected player by `player_id` with an optional message.
    /// Returns outbound datagrams (Refuse + Bye to the kicked client, plus leave/ownership updates
    /// to remaining clients).
    pub fn kick(
        &mut self,
        player_id: u16,
        reason: Option<&str>,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_idx_by_id(player_id) else {
            return Vec::new();
        };
        let now_ms = self.server_time_ms_u64(now);
        let addr = self.clients[idx].addr;
        let msg = truncate_utf8(reason.unwrap_or(""), MAX_REASON_BYTES);

        let mut out = Vec::new();
        let refuse_hdr = self.clients[idx]
            .reliable
            .build_header(PacketType::Refuse, now_ms);
        if let Ok(bytes) = (Packet {
            header: refuse_hdr,
            payload: Payload::Refuse(Refuse { reason: RefuseReason::Kicked, message: msg }),
        })
        .encode()
        {
            out.push((addr, bytes));
        }

        let bye_hdr = self.clients[idx]
            .reliable
            .build_header(PacketType::Bye, now_ms);
        if let Ok(bytes) = (Packet {
            header: bye_hdr,
            payload: Payload::Bye(Bye { reason: ByeReason::Kicked, session_token: 0 }),
        })
        .encode()
        {
            out.push((addr, bytes));
        }

        out.extend(self.remove_client(idx, ByeReason::Kicked, now));
        out
    }

    /// Kicks a connected player by case-insensitive display name.
    pub fn kick_by_name(
        &mut self,
        name: &str,
        reason: Option<&str>,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(id) = self
            .clients
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .map(|c| c.id)
        else {
            return Vec::new();
        };
        self.kick(id, reason, now)
    }

    /// Runs periodic maintenance:
    /// - disconnects clients silent for `>= cfg.timeout` (default 10 s);
    /// - resends unacknowledged reliable events whose RTO expired;
    /// - sends periodic `PING` probes for server-side RTT measurement;
    /// - broadcasts the compact roster `(id, name, ping_ms)` about once a second.
    ///
    /// Note: `PlayerState` and `VehicleState` are NEVER queued or held for `tick()`.
    pub fn tick(&mut self, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        let now_ms = self.server_time_ms_u64(now);

        // 1. Check client timeouts.
        let timed_out_ids: Vec<u16> = self
            .clients
            .iter()
            .filter(|c| now.saturating_duration_since(c.last_rx) >= self.cfg.timeout)
            .map(|c| c.id)
            .collect();
        for pid in timed_out_ids {
            if let Some(idx) = self.client_idx_by_id(pid) {
                let addr = self.clients[idx].addr;
                let hdr = self.clients[idx]
                    .reliable
                    .build_header(PacketType::Bye, now_ms);
                if let Ok(bytes) = (Packet {
                    header: hdr,
                    payload: Payload::Bye(Bye { reason: ByeReason::Timeout, session_token: 0 }),
                })
                .encode()
                {
                    out.push((addr, bytes));
                }
                out.extend(self.remove_client(idx, ByeReason::Timeout, now));
            }
        }

        // 2. Send periodic PING probes to measure per-client RTT.
        for i in 0..self.clients.len() {
            if now >= self.clients[i].next_ping_at
                && let Some(d) = self.send_ping_to(i, now)
            {
                out.push(d);
            }
        }

        // 3. Broadcast compact roster roughly once per second.
        if !self.clients.is_empty() && now >= self.next_roster_at {
            self.next_roster_at = now + self.cfg.roster_interval;
            self.roster_generation = self.roster_generation.wrapping_add(1);
            self.snapshots_dirty = true;
            let roster = self.roster();
            let payloads = encode_roster_events(self.roster_generation, &roster);
            for i in 0..self.clients.len() {
                for p in &payloads {
                    self.clients[i].reliable.enqueue(0, p.clone());
                }
            }
        }

        // 4. Flush due reliable events (new roster entries + retransmissions under packet loss).
        for i in 0..self.clients.len() {
            out.extend(self.flush_reliable_for(i, now));
        }

        // 5. Prune stale refusal timestamps occasionally.
        if self.refused_at.len() > 256 {
            self.refused_at
                .retain(|_, &mut t| now.saturating_duration_since(t) < Duration::from_secs(60));
        }

        out
    }

    /// Notifies all connected clients of server shutdown and clears session state.
    pub fn stop_all(&mut self, now: Instant) -> Vec<Datagram> {
        let now_ms = self.server_time_ms_u64(now);
        let mut out = Vec::with_capacity(self.clients.len());
        for c in &mut self.clients {
            let hdr = c.reliable.build_header(PacketType::Bye, now_ms);
            let pkt = Packet {
                header: hdr,
                payload: Payload::Bye(Bye {
                    reason: ByeReason::ServerShutdown,
                    session_token: 0,
                }),
            };
            if let Ok(bytes) = pkt.encode() {
                out.push((c.addr, bytes));
            }
        }
        self.clients.clear();
        self.client_pos.clear();
        self.addr_index.clear();
        self.id_index.clear();
        self.registry.clear();
        self.last_world = None;
        self.vehicle_looks.clear();
        self.ops.clear();
        self.announced_host = None;
        self.snapshots_dirty = true;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_events::{SessionEvent, decode_session_event};
    use gottwoapples_mp_proto::{EventPayload, PlayerPoseMsg, caps};

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 30_000 + u16::from(n)))
    }

    fn decode_for(out: &[Datagram], target: SocketAddr) -> Vec<Packet> {
        out.iter()
            .filter(|(a, _)| *a == target)
            .filter_map(|(_, b)| Packet::decode(b).ok())
            .collect()
    }

    fn hello_bytes(nonce: u32, name: &str) -> Vec<u8> {
        Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce,
                mp_version: MP_VERSION.into(),
                player_name: name.into(),
                caps: caps::ALL_V3,
            }),
        )
        .encode()
        .unwrap()
    }

    #[test]
    fn duplicate_names_are_uniquified_and_first_player_becomes_host() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);

        let _ = srv.on_datagram(addr(1), &hello_bytes(10, "Alice"), t0);
        let out2 = srv.on_datagram(addr(2), &hello_bytes(20, "Alice"), t0 + Duration::from_millis(5));
        let _ = srv.on_datagram(addr(3), &hello_bytes(30, "alice"), t0 + Duration::from_millis(10));

        assert_eq!(srv.clients.len(), 3);
        assert_eq!(srv.clients[0].name, "Alice");
        assert_eq!(srv.clients[1].name, "Alice (2)");
        assert_eq!(srv.clients[2].name, "alice (3)");
        assert_eq!(srv.host_name(), "Alice");

        let welcome2 = decode_for(&out2, addr(2))
            .into_iter()
            .find_map(|p| match p.payload {
                Payload::Welcome(w) => Some(w),
                _ => None,
            })
            .expect("welcome for player 2");
        assert_eq!(welcome2.host_player_name, "Alice");
    }

    #[test]
    fn kick_api_disconnects_client_and_broadcasts_leave() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Host"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Guest"), t0);
        let guest_id = srv.clients[1].id;

        let out = srv.kick(guest_id, Some("behaving badly"), t0 + Duration::from_millis(50));
        assert_eq!(srv.clients.len(), 1);

        let guest_pkts = decode_for(&out, addr(2));
        assert!(guest_pkts.iter().any(|p| matches!(
            &p.payload,
            Payload::Refuse(Refuse { reason: RefuseReason::Kicked, message }) if message == "behaving badly"
        )));
        assert!(guest_pkts.iter().any(|p| matches!(
            &p.payload,
            Payload::Bye(Bye { reason: ByeReason::Kicked, .. })
        )));

        let host_events: Vec<SessionEvent> = decode_for(&out, addr(1))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .filter_map(|ev| decode_session_event(&ev))
            .collect();
        assert!(host_events.contains(&SessionEvent::PlayerLeft {
            player_id: guest_id,
            name: "Guest".into(),
            reason: ByeReason::Kicked,
        }));
    }

    #[test]
    fn kick_sends_bye_kicked_clears_roster_and_allows_rejoin() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Host"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Guest"), t0 + Duration::from_millis(5));
        let guest_id = srv.clients[1].id;
        assert_eq!(srv.roster().len(), 2);

        let reason = "You were kicked by the host.";
        let out = srv.kick(guest_id, Some(reason), t0 + Duration::from_millis(50));
        assert_eq!(srv.clients.len(), 1);
        assert!(srv.roster().iter().all(|e| e.player_id != guest_id));

        let guest_pkts = decode_for(&out, addr(2));
        assert!(guest_pkts.iter().any(|p| matches!(
            &p.payload,
            Payload::Refuse(Refuse { reason: RefuseReason::Kicked, message }) if message == reason
        )));
        assert!(guest_pkts.iter().any(|p| matches!(
            &p.payload,
            Payload::Bye(Bye { reason: ByeReason::Kicked, .. })
        )));

        // Kicked player is not banned and can rejoin cleanly with a new HELLO.
        let rejoin_out =
            srv.on_datagram(addr(2), &hello_bytes(3, "Guest"), t0 + Duration::from_millis(200));
        let rejoined_welcome = decode_for(&rejoin_out, addr(2))
            .into_iter()
            .find_map(|p| match p.payload {
                Payload::Welcome(w) => Some(w),
                _ => None,
            })
            .expect("kicked player must be allowed to rejoin");
        assert_eq!(srv.clients.len(), 2);
        assert!(srv.roster().iter().any(|e| e.player_id == rejoined_welcome.player_id && e.name == "Guest"));
    }

    #[test]
    fn distance_culling_seam_filters_out_of_range_when_enabled() {
        let t0 = Instant::now();
        let mut cfg = Config::default();
        cfg.max_relay_distance_m = Some(100.0);
        let mut srv = Server::new(cfg, t0);

        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "P1"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "P2"), t0);
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "P3"), t0);

        // Place P2 nearby (x=20) and P3 far away (x=500).
        let p2_state = Packet::new(
            2,
            0,
            0,
            20,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [20.0, 0.0, 0.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(2), &p2_state, t0);

        let p3_state = Packet::new(
            2,
            0,
            0,
            20,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [500.0, 0.0, 0.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(3), &p3_state, t0);

        // P1 moves at origin -> P2 gets it, P3 is culled.
        let p1_state = Packet::new(
            2,
            0,
            0,
            30,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [0.0, 0.0, 0.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        let out = srv.on_datagram(addr(1), &p1_state, t0);
        assert_eq!(decode_for(&out, addr(2)).len(), 1);
        assert_eq!(decode_for(&out, addr(3)).len(), 0);
    }

    fn admin_bytes(event_seq: u16, cmd: AdminCommand) -> Vec<u8> {
        Packet::new(
            event_seq + 2,
            0,
            0,
            50,
            Payload::ReliableEvents(ReliableEventsMsg {
                events: vec![gottwoapples_mp_proto::ReliableEvent {
                    event_seq,
                    sender_id: 0,
                    payload: EventPayload::Admin(cmd),
                }],
            }),
        )
        .encode()
        .unwrap()
    }

    fn hello_caps(nonce: u32, name: &str, client_caps: u32) -> Vec<u8> {
        Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce,
                mp_version: MP_VERSION.into(),
                player_name: name.into(),
                caps: client_caps,
            }),
        )
        .encode()
        .unwrap()
    }

    fn events_for(
        out: &[Datagram],
        target: SocketAddr,
    ) -> Vec<gottwoapples_mp_proto::ReliableEvent> {
        decode_for(out, target)
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn session_for(out: &[Datagram], target: SocketAddr) -> Vec<SessionEvent> {
        events_for(out, target)
            .iter()
            .filter_map(decode_session_event)
            .collect()
    }

    fn notices(evs: &[SessionEvent]) -> Vec<String> {
        evs.iter()
            .filter_map(|e| match e {
                SessionEvent::Notice { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn admin_commands_check_permissions_and_route_orders() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Tide"), t0);
        let _ = srv.on_datagram(
            addr(2),
            &hello_bytes(2, "Andy"),
            t0 + Duration::from_millis(1),
        );
        let _ = srv.on_datagram(
            addr(3),
            &hello_bytes(3, "Bob"),
            t0 + Duration::from_millis(2),
        );
        let (host, andy, bob) = (srv.clients[0].id, srv.clients[1].id, srv.clients[2].id);
        assert_eq!(srv.host_player_id(), Some(host));
        let t = t0 + Duration::from_millis(100);
        let mut andy_seq = 0u16;
        let mut andy_send = |srv: &mut Server, cmd| {
            let out = srv.on_datagram(addr(2), &admin_bytes(andy_seq, cmd), t);
            andy_seq += 1;
            out
        };

        // 1. A regular player can't kick, and can't give themselves OP.
        let out = andy_send(
            &mut srv,
            AdminCommand::Kick {
                player_id: bob,
                reason: String::new(),
            },
        );
        assert_eq!(srv.clients.len(), 3);
        assert_eq!(
            notices(&session_for(&out, addr(2))),
            vec!["You need to be the host or an OP to do that."]
        );
        assert!(
            events_for(&out, addr(3)).is_empty(),
            "admin events are never relayed"
        );
        let out = andy_send(&mut srv, AdminCommand::Op { player_id: andy });
        assert_eq!(
            notices(&session_for(&out, addr(2))),
            vec!["Only the host can give or remove OP."]
        );
        assert!(srv.op_ids().is_empty());

        // 2. The host makes Andy an OP: everyone learns the new OP list.
        let out = srv.on_datagram(
            addr(1),
            &admin_bytes(0, AdminCommand::Op { player_id: andy }),
            t,
        );
        assert_eq!(srv.op_ids(), vec![andy]);
        for a in [addr(1), addr(2), addr(3)] {
            assert!(session_for(&out, a).contains(&SessionEvent::OpList {
                host_id: host,
                player_ids: vec![andy]
            }));
        }
        assert!(notices(&session_for(&out, addr(1))).contains(&"Andy is now an OP.".to_string()));
        assert!(notices(&session_for(&out, addr(2)))[0].starts_with("You are now an OP"));

        // 3. OPs can't kick the host or themselves.
        let out = andy_send(
            &mut srv,
            AdminCommand::Kick {
                player_id: host,
                reason: String::new(),
            },
        );
        assert_eq!(
            notices(&session_for(&out, addr(2))),
            vec!["You can't kick the host."]
        );
        let out = andy_send(
            &mut srv,
            AdminCommand::Kick {
                player_id: andy,
                reason: String::new(),
            },
        );
        assert_eq!(
            notices(&session_for(&out, addr(2))),
            vec!["You can't kick yourself."]
        );

        // 4. /tp @a Andy: everyone except Andy gets an order to go to Andy.
        let out = andy_send(
            &mut srv,
            AdminCommand::TeleportAllToPlayer { target_id: andy },
        );
        for a in [addr(1), addr(3)] {
            assert!(
                session_for(&out, a).contains(&SessionEvent::TeleportToPlayer { target_id: andy })
            );
        }
        assert!(
            !session_for(&out, addr(2))
                .iter()
                .any(|e| matches!(e, SessionEvent::TeleportToPlayer { .. }))
        );
        assert_eq!(
            notices(&session_for(&out, addr(2))),
            vec!["Teleporting 2 player(s) to Andy."]
        );

        // 5. /tp Bob Tide: only Bob moves, and is told who moved him.
        let out = andy_send(
            &mut srv,
            AdminCommand::TeleportPlayerToPlayer {
                player_id: bob,
                target_id: host,
            },
        );
        let bob_evs = session_for(&out, addr(3));
        assert!(bob_evs.contains(&SessionEvent::TeleportToPlayer { target_id: host }));
        assert_eq!(notices(&bob_evs), vec!["Andy teleported you to Tide."]);
        assert!(
            !session_for(&out, addr(1))
                .iter()
                .any(|e| matches!(e, SessionEvent::TeleportToPlayer { .. }))
        );

        // 6. /tp @a from a waypoint: everyone, including the sender, gets the position.
        let pos = [100.5, -200.25, 30.0];
        let out = andy_send(&mut srv, AdminCommand::TeleportAllToPos { pos });
        for a in [addr(1), addr(2), addr(3)] {
            assert!(session_for(&out, a).contains(&SessionEvent::TeleportToPos { pos }));
        }

        // 7. Time and weather go only to the host's game, which applies and syncs them.
        let out = andy_send(
            &mut srv,
            AdminCommand::SetTime {
                hour: 19,
                minute: 30,
            },
        );
        assert!(session_for(&out, addr(1)).contains(&SessionEvent::SetTime {
            hour: 19,
            minute: 30
        }));
        assert!(session_for(&out, addr(3)).is_empty());
        assert_eq!(
            notices(&session_for(&out, addr(2))),
            vec!["Time set to 19:30."]
        );
        let out = andy_send(&mut srv, AdminCommand::SetWeather { weather: -1 });
        assert!(session_for(&out, addr(1)).contains(&SessionEvent::SetWeather { weather: -1 }));

        // 8. An OP kicks Bob with a reason; Bob sees who kicked him and why.
        let out = andy_send(
            &mut srv,
            AdminCommand::Kick {
                player_id: bob,
                reason: "spam".into(),
            },
        );
        assert_eq!(srv.clients.len(), 2);
        assert!(decode_for(&out, addr(3)).iter().any(|p| matches!(
            &p.payload,
            Payload::Refuse(Refuse { reason: RefuseReason::Kicked, message }) if message == "You were kicked by Andy: spam"
        )));
        assert!(notices(&session_for(&out, addr(2))).contains(&"Kicked Bob.".to_string()));

        // 9. The host removes OP again; Andy loses his permissions.
        let out = srv.on_datagram(
            addr(1),
            &admin_bytes(1, AdminCommand::Deop { player_id: andy }),
            t,
        );
        assert!(srv.op_ids().is_empty());
        assert!(session_for(&out, addr(2)).contains(&SessionEvent::OpList {
            host_id: host,
            player_ids: vec![]
        }));
        let out = andy_send(&mut srv, AdminCommand::SetTime { hour: 1, minute: 0 });
        assert_eq!(
            notices(&session_for(&out, addr(2))),
            vec!["You need to be the host or an OP to do that."]
        );
        assert!(session_for(&out, addr(1)).is_empty());

        // No raw Admin event ever reaches another client.
        assert!(
            !events_for(&out, addr(1))
                .iter()
                .any(|e| matches!(e.payload, EventPayload::Admin(_)))
        );
    }

    #[test]
    fn ops_reset_when_host_leaves_and_leavers_lose_op() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Tide"), t0);
        let _ = srv.on_datagram(
            addr(2),
            &hello_bytes(2, "Andy"),
            t0 + Duration::from_millis(1),
        );
        let _ = srv.on_datagram(
            addr(3),
            &hello_bytes(3, "Bob"),
            t0 + Duration::from_millis(2),
        );
        let (host, andy, bob) = (srv.clients[0].id, srv.clients[1].id, srv.clients[2].id);
        let t = t0 + Duration::from_millis(100);

        let _ = srv.on_datagram(
            addr(1),
            &admin_bytes(0, AdminCommand::Op { player_id: andy }),
            t,
        );
        let _ = srv.on_datagram(
            addr(1),
            &admin_bytes(1, AdminCommand::Op { player_id: bob }),
            t,
        );
        assert_eq!(srv.op_ids(), vec![andy, bob]);

        // A late joiner is told the current OP list.
        let out = srv.on_datagram(addr(4), &hello_bytes(4, "Cara"), t);
        assert!(session_for(&out, addr(4)).contains(&SessionEvent::OpList {
            host_id: host,
            player_ids: vec![andy, bob]
        }));

        // An OP who leaves loses OP (a rejoin gets a new id).
        let out = srv.kick(bob, None, t);
        assert_eq!(srv.op_ids(), vec![andy]);
        assert!(session_for(&out, addr(2)).contains(&SessionEvent::OpList {
            host_id: host,
            player_ids: vec![andy]
        }));

        // The host leaving a dedicated server clears every OP, and everyone learns the new host.
        let out = srv.kick(host, None, t);
        assert!(srv.op_ids().is_empty());
        assert!(session_for(&out, addr(2)).contains(&SessionEvent::OpList {
            host_id: andy,
            player_ids: vec![]
        }));
        // The earliest remaining player is the new host.
        assert_eq!(srv.host_player_id(), Some(andy));
    }

    #[test]
    fn dedicated_server_host_gets_no_commands_and_console_ops_survive() {
        let t0 = Instant::now();
        let cfg = Config {
            host_admin: Some(false),
            ..Config::default()
        };
        let mut srv = Server::new(cfg, t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "First"), t0);
        let _ = srv.on_datagram(
            addr(2),
            &hello_bytes(2, "Andy"),
            t0 + Duration::from_millis(1),
        );
        let (first, andy) = (srv.clients[0].id, srv.clients[1].id);
        let t = t0 + Duration::from_millis(100);

        // The first player still drives time/weather, but has no command rights.
        assert_eq!(srv.host_player_id(), Some(first));
        assert_eq!(srv.admin_host_id(), None);
        assert!(!srv.is_op_or_host(first));
        let _ = srv.on_datagram(
            addr(1),
            &admin_bytes(0, AdminCommand::Op { player_id: first }),
            t,
        );
        let _ = srv.on_datagram(
            addr(1),
            &admin_bytes(1, AdminCommand::Kick { player_id: andy, reason: String::new() }),
            t,
        );
        assert!(srv.op_ids().is_empty());
        assert_eq!(srv.clients.len(), 2);

        // OP from the server console works, and survives the first player leaving.
        let _ = srv.set_op(andy, true, t);
        assert!(srv.is_op_or_host(andy));
        let _ = srv.kick(first, None, t);
        assert_eq!(srv.op_ids(), vec![andy]);
    }

    #[test]
    fn admin_orders_skip_players_with_older_mods() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Tide"), t0);
        let old_caps = caps::ALL_V3 & !caps::CHAT_COMMANDS;
        let _ = srv.on_datagram(
            addr(2),
            &hello_caps(2, "Oldie", old_caps),
            t0 + Duration::from_millis(1),
        );
        let (host, oldie) = (srv.clients[0].id, srv.clients[1].id);
        let t = t0 + Duration::from_millis(100);

        let out = srv.on_datagram(
            addr(1),
            &admin_bytes(
                0,
                AdminCommand::TeleportPlayerToPlayer {
                    player_id: oldie,
                    target_id: host,
                },
            ),
            t,
        );
        assert!(events_for(&out, addr(2)).is_empty());
        assert_eq!(
            notices(&session_for(&out, addr(1))),
            vec!["Oldie's mod is too old for teleport commands."]
        );

        // OP lists are never sent to old mods (they would show up as raw text).
        let (out, _) = srv.set_op(oldie, true, t);
        assert!(events_for(&out, addr(2)).is_empty());
    }

    #[test]
    fn client_chat_cannot_spoof_server_sender_id_zero() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "A"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "B"), t0);
        let a_id = srv.clients[0].id;

        let spoof_pkt = Packet::new(
            2,
            0,
            0,
            50,
            Payload::ReliableEvents(ReliableEventsMsg {
                events: vec![gottwoapples_mp_proto::ReliableEvent {
                    event_seq: 0,
                    sender_id: 0,
                    payload: EventPayload::Chat { text: "$G2MP:J:99:Fake".into() },
                }],
            }),
        )
        .encode()
        .unwrap();
        let out = srv.on_datagram(addr(1), &spoof_pkt, t0);
        let to_b: Vec<_> = decode_for(&out, addr(2))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(to_b.len(), 1);
        assert_eq!(to_b[0].sender_id, a_id);
        assert_eq!(decode_session_event(&to_b[0]), None);
    }

    #[test]
    fn world_event_relays_to_others_and_caches_host_state_for_late_joiners() {
        use gottwoapples_mp_proto::{ReliableEvent, wflag};

        let t0 = Instant::now();
        let mut cfg = Config::default();
        cfg.host_name = Some("Host".into());
        let mut srv = Server::new(cfg, t0);

        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Host"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "Guest1"), t0 + Duration::from_millis(5));
        let host_id = srv.clients[0].id;
        let guest1_id = srv.clients[1].id;

        let host_world = WorldState {
            hour: 21,
            minute: 35,
            weather: 44,
            flags: wflag::APPLY_TIME | wflag::APPLY_WEATHER,
        };
        let host_pkt = Packet::new(
            2,
            0,
            0,
            100,
            Payload::ReliableEvents(ReliableEventsMsg {
                events: vec![ReliableEvent {
                    event_seq: 0,
                    sender_id: host_id,
                    payload: EventPayload::World(host_world),
                }],
            }),
        )
        .encode()
        .unwrap();

        let out = srv.on_datagram(addr(1), &host_pkt, t0 + Duration::from_millis(10));
        let relayed_to_g1: Vec<_> = decode_for(&out, addr(2))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(relayed_to_g1.len(), 1);
        assert_eq!(relayed_to_g1[0].sender_id, host_id);
        assert_eq!(relayed_to_g1[0].payload, EventPayload::World(host_world));

        // Non-host sending a World event must not overwrite the cached host World state.
        let spoof_world = WorldState {
            hour: 3,
            minute: 10,
            weather: 148,
            flags: wflag::APPLY_TIME | wflag::APPLY_WEATHER,
        };
        let guest_pkt = Packet::new(
            2,
            0,
            0,
            120,
            Payload::ReliableEvents(ReliableEventsMsg {
                events: vec![ReliableEvent {
                    event_seq: 0,
                    sender_id: guest1_id,
                    payload: EventPayload::World(spoof_world),
                }],
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(2), &guest_pkt, t0 + Duration::from_millis(15));

        // Late joiner Guest2 receives existing PlayerJoined events followed by the cached host World.
        let out_g2 =
            srv.on_datagram(addr(3), &hello_bytes(3, "Guest2"), t0 + Duration::from_millis(20));
        let g2_events: Vec<_> = decode_for(&out_g2, addr(3))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        let world_idx = g2_events
            .iter()
            .position(|ev| ev.payload == EventPayload::World(host_world))
            .expect("late joiner must receive cached host World event");
        assert_eq!(g2_events[world_idx].sender_id, host_id);
        let host_join_idx = g2_events
            .iter()
            .position(|ev| {
                decode_session_event(ev)
                    == Some(SessionEvent::PlayerJoined {
                        player_id: host_id,
                        name: "Host".into(),
                    })
            })
            .expect("late joiner must receive Host PlayerJoined");
        assert!(
            host_join_idx < world_idx,
            "Host PlayerJoined must precede cached World event"
        );

        // If host leaves, cached World state is cleared so subsequent joiners don't receive stale state.
        let bye_pkt = Packet::new(
            3,
            0,
            0,
            150,
            Payload::Bye(Bye { reason: ByeReason::Leaving, session_token: 0 }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(1), &bye_pkt, t0 + Duration::from_millis(30));

        let out_g3 =
            srv.on_datagram(addr(4), &hello_bytes(4, "Guest3"), t0 + Duration::from_millis(40));
        let g3_has_world = decode_for(&out_g3, addr(4))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::World(_)));
        assert!(!g3_has_world, "stale host World must not be sent after host leaves");
    }

    #[test]
    fn ped_looks_relays_caches_for_late_joiners_and_skips_legacy_1_0_1_clients() {
        use gottwoapples_mp_proto::{PedLooksItem, PedLooksState, ReliableEvent};

        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);

        // Alice (modern) and LegacyBob (1.0.1 caps without PED_LOOKS) join.
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Alice"), t0);
        let legacy_caps = caps::ALL_V3 & !caps::PED_LOOKS;
        let legacy_hello = Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce: 2,
                mp_version: "1.0.1".into(),
                player_name: "LegacyBob".into(),
                caps: legacy_caps,
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(2), &legacy_hello, t0 + Duration::from_millis(5));
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "ModernCarol"), t0 + Duration::from_millis(10));

        let alice_id = srv.clients[0].id;

        let looks_v1 = PedLooksState {
            version: 1,
            outfit_hash: 0x2F68_63DD,
            items: vec![PedLooksItem {
                item_hash: 0x1111_2222,
                var_hash: 0x44E2_1C90,
                category_hash: 0xAAAA_BBBB,
            }],
        };
        let looks_v2 = PedLooksState {
            version: 2,
            outfit_hash: 0xABCD_0002,
            items: vec![
                PedLooksItem {
                    item_hash: 0x3333_4444,
                    var_hash: 0x5555_6666,
                    category_hash: 0x7777_8888,
                },
            ],
        };

        let send_looks = |seq: u16, ev_seq: u16, looks: PedLooksState| {
            Packet::new(
                seq,
                0,
                0,
                100 + u32::from(seq),
                Payload::ReliableEvents(ReliableEventsMsg {
                    events: vec![ReliableEvent {
                        event_seq: ev_seq,
                        sender_id: 0, // server must stamp authoritative sender_id
                        payload: EventPayload::PedLooks(looks),
                    }],
                }),
            )
            .encode()
            .unwrap()
        };

        // Alice sends v1 -> Carol receives it verbatim with sender_id == alice_id; LegacyBob does NOT.
        let out1 = srv.on_datagram(
            addr(1),
            &send_looks(2, 0, looks_v1.clone()),
            t0 + Duration::from_millis(20),
        );
        let carol_evs: Vec<_> = decode_for(&out1, addr(3))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(carol_evs.len(), 1);
        assert_eq!(carol_evs[0].sender_id, alice_id);
        assert_eq!(carol_evs[0].payload, EventPayload::PedLooks(looks_v1.clone()));

        let legacy_bob_has_looks = decode_for(&out1, addr(2))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::PedLooks(_)));
        assert!(!legacy_bob_has_looks, "1.0.1 client must never receive PedLooks tag 14");

        // Alice sends v2, then a stale v1 -> cache keeps v2.
        let _ = srv.on_datagram(
            addr(1),
            &send_looks(3, 1, looks_v2.clone()),
            t0 + Duration::from_millis(30),
        );
        let _ = srv.on_datagram(
            addr(1),
            &send_looks(4, 2, looks_v1),
            t0 + Duration::from_millis(40),
        );

        // Late joiner Dave (modern) joins and receives Alice's cached v2 AFTER PlayerJoined.
        let out_dave = srv.on_datagram(addr(4), &hello_bytes(4, "Dave"), t0 + Duration::from_millis(50));
        let dave_evs: Vec<_> = decode_for(&out_dave, addr(4))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        let join_idx = dave_evs
            .iter()
            .position(|ev| {
                decode_session_event(ev)
                    == Some(SessionEvent::PlayerJoined {
                        player_id: alice_id,
                        name: "Alice".into(),
                    })
            })
            .expect("late joiner must receive Alice PlayerJoined");
        let looks_idx = dave_evs
            .iter()
            .position(|ev| ev.payload == EventPayload::PedLooks(looks_v2.clone()))
            .expect("late joiner must receive Alice's cached v2 PedLooks");
        assert_eq!(dave_evs[looks_idx].sender_id, alice_id);
        assert!(join_idx < looks_idx, "PlayerJoined must precede cached PedLooks");

        // Legacy 1.0.1 late joiner Eve does NOT receive cached PedLooks.
        let legacy_eve = Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce: 5,
                mp_version: "1.0.1".into(),
                player_name: "LegacyEve".into(),
                caps: legacy_caps,
            }),
        )
        .encode()
        .unwrap();
        let out_eve = srv.on_datagram(addr(5), &legacy_eve, t0 + Duration::from_millis(60));
        let eve_has_looks = decode_for(&out_eve, addr(5))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::PedLooks(_)));
        assert!(!eve_has_looks, "1.0.1 late joiner must not receive cached PedLooks");

        // After Alice leaves, a new joiner Frank must not receive Alice's old looks.
        let bye_alice = Packet::new(
            5,
            0,
            0,
            150,
            Payload::Bye(Bye { reason: ByeReason::Leaving, session_token: 0 }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(1), &bye_alice, t0 + Duration::from_millis(70));
        let out_frank = srv.on_datagram(addr(6), &hello_bytes(6, "Frank"), t0 + Duration::from_millis(80));
        let frank_has_alice_looks = decode_for(&out_frank, addr(6))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| ev.sender_id == alice_id && matches!(ev.payload, EventPayload::PedLooks(_)));
        assert!(!frank_has_alice_looks, "departed player's cached looks must be dropped");
    }

    #[test]
    fn vehicle_looks_relays_caches_for_late_joiners_and_skips_legacy_clients() {
        use gottwoapples_mp_proto::{
            ReliableEvent, VehicleLooksPart, VehicleLooksState, vlook_flag,
        };

        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);

        // Alice (modern), LegacyBob (1.0.1/beta caps without VEHICLE_LOOKS), and ModernCarol join.
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Alice"), t0);
        let legacy_caps = caps::ALL_V3 & !caps::VEHICLE_LOOKS;
        let legacy_hello = Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce: 2,
                mp_version: "1.0.1".into(),
                player_name: "LegacyBob".into(),
                caps: legacy_caps,
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(2), &legacy_hello, t0 + Duration::from_millis(5));
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "ModernCarol"), t0 + Duration::from_millis(10));

        let alice_id = srv.clients[0].id;
        let car_net_id = (u32::from(alice_id) << 16) | 1;

        let cop_v1 = VehicleLooksState {
            net_id: car_net_id,
            version: 1,
            model: 0xC09C_A200_0000_0001,
            kit: 0x0010_0001,
            preset: 0x0020_0001,
            flags: vlook_flag::PARTS_COMPLETE,
            parts: vec![
                VehicleLooksPart { slot_hash: 0x805D_8F10, item_hash: 0xAAAA_0001 },
                VehicleLooksPart { slot_hash: 0xBC96_A7E5, item_hash: 0xBBBB_0001 },
            ],
            extras_mask: None,
            dirt_level: None,
        };
        let cop_v2 = VehicleLooksState {
            version: 2,
            preset: 0x0020_0002,
            parts: vec![
                VehicleLooksPart { slot_hash: 0x805D_8F10, item_hash: 0xAAAA_0002 },
                VehicleLooksPart { slot_hash: 0xBC96_A7E5, item_hash: 0xBBBB_0002 },
            ],
            ..cop_v1.clone()
        };

        let send_vlooks = |seq: u16, ev_seq: u16, looks: VehicleLooksState| {
            Packet::new(
                seq,
                0,
                0,
                100 + u32::from(seq),
                Payload::ReliableEvents(ReliableEventsMsg {
                    events: vec![ReliableEvent {
                        event_seq: ev_seq,
                        sender_id: 0,
                        payload: EventPayload::VehicleLooks(looks),
                    }],
                }),
            )
            .encode()
            .unwrap()
        };

        // Alice sends cop_v1 -> ModernCarol receives it with sender_id == alice_id; LegacyBob does NOT.
        let out1 = srv.on_datagram(
            addr(1),
            &send_vlooks(2, 0, cop_v1.clone()),
            t0 + Duration::from_millis(20),
        );
        let carol_evs: Vec<_> = decode_for(&out1, addr(3))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(carol_evs.len(), 1);
        assert_eq!(carol_evs[0].sender_id, alice_id);
        assert_eq!(carol_evs[0].payload, EventPayload::VehicleLooks(cop_v1.clone()));

        let legacy_bob_got_vlooks = decode_for(&out1, addr(2))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::VehicleLooks(_)));
        assert!(
            !legacy_bob_got_vlooks,
            "legacy client without VEHICLE_LOOKS must never receive tag 15"
        );

        // Alice sends v2, then stale v1 -> cache keeps v2.
        let _ = srv.on_datagram(
            addr(1),
            &send_vlooks(3, 1, cop_v2.clone()),
            t0 + Duration::from_millis(30),
        );
        let _ = srv.on_datagram(
            addr(1),
            &send_vlooks(4, 2, cop_v1),
            t0 + Duration::from_millis(40),
        );

        // Late joiner Dave (modern) receives Alice's cached v2 AFTER PlayerJoined.
        let out_dave =
            srv.on_datagram(addr(4), &hello_bytes(4, "Dave"), t0 + Duration::from_millis(50));
        let dave_evs: Vec<_> = decode_for(&out_dave, addr(4))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .collect();
        let join_idx = dave_evs
            .iter()
            .position(|ev| {
                decode_session_event(ev)
                    == Some(SessionEvent::PlayerJoined {
                        player_id: alice_id,
                        name: "Alice".into(),
                    })
            })
            .expect("late joiner must receive Alice PlayerJoined");
        let looks_idx = dave_evs
            .iter()
            .position(|ev| ev.payload == EventPayload::VehicleLooks(cop_v2.clone()))
            .expect("late joiner must receive Alice's cached v2 VehicleLooks");
        assert_eq!(dave_evs[looks_idx].sender_id, alice_id);
        assert!(join_idx < looks_idx, "PlayerJoined must precede cached VehicleLooks");

        // Legacy late joiner Eve does NOT receive cached VehicleLooks.
        let legacy_eve = Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce: 5,
                mp_version: "1.0.1".into(),
                player_name: "LegacyEve".into(),
                caps: legacy_caps,
            }),
        )
        .encode()
        .unwrap();
        let out_eve = srv.on_datagram(addr(5), &legacy_eve, t0 + Duration::from_millis(60));
        let eve_has_vlooks = decode_for(&out_eve, addr(5))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::VehicleLooks(_)));
        assert!(!eve_has_vlooks, "legacy late joiner must not receive cached VehicleLooks");

        // After Alice leaves, a new joiner Frank must not receive Alice's old vehicle looks.
        let bye_alice = Packet::new(
            5,
            0,
            0,
            150,
            Payload::Bye(Bye { reason: ByeReason::Leaving, session_token: 0 }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(1), &bye_alice, t0 + Duration::from_millis(70));
        let out_frank =
            srv.on_datagram(addr(6), &hello_bytes(6, "Frank"), t0 + Duration::from_millis(80));
        let frank_has_alice_vlooks = decode_for(&out_frank, addr(6))
            .into_iter()
            .filter_map(|p| match p.payload {
                Payload::ReliableEvents(m) => Some(m.events),
                _ => None,
            })
            .flatten()
            .any(|ev| matches!(ev.payload, EventPayload::VehicleLooks(_)));
        assert!(
            !frank_has_alice_vlooks,
            "departed player's cached vehicle looks must be dropped"
        );
    }

    #[test]
    fn player_pose_relays_immediately_enforces_latest_wins_and_isolates_legacy_clients() {
        use gottwoapples_mp_proto::{BoneRotation, ClothingPartPose, pose_flag};

        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);

        // Alice (modern), LegacyBob (no PED_POSE), ModernCarol (modern) join.
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Alice"), t0);
        let legacy_caps = caps::ALL_V3 & !caps::PED_POSE;
        let legacy_hello = Packet::new(
            1,
            0,
            0,
            10,
            Payload::Hello(Hello {
                nonce: 2,
                mp_version: "1.0.1".into(),
                player_name: "LegacyBob".into(),
                caps: legacy_caps,
            }),
        )
        .encode()
        .unwrap();
        let bob_out = srv.on_datagram(addr(2), &legacy_hello, t0 + Duration::from_millis(5));
        let bob_welcome = decode_for(&bob_out, addr(2))
            .into_iter()
            .find_map(|p| match p.payload {
                Payload::Welcome(w) => Some(w),
                _ => None,
            })
            .expect("LegacyBob must receive Welcome");
        assert_eq!(bob_welcome.caps & caps::PED_POSE, 0);

        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "ModernCarol"), t0 + Duration::from_millis(10));
        let alice_id = srv.clients[0].id;

        // Place all three within 10 m via PlayerState.
        for (idx, x) in [(1u8, 0.0f32), (2, 5.0), (3, 10.0)] {
            let st = Packet::new(
                10,
                0,
                0,
                100,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState { pos: [x, 0.0, 0.0], ..PlayerState::default() },
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(addr(idx), &st, t0 + Duration::from_millis(20));
        }

        let make_pose = |hdr_seq: u16, pose_seq: u16| {
            Packet::new(
                hdr_seq,
                0,
                0,
                1000 + u32::from(pose_seq) * 33,
                Payload::PlayerPose(PlayerPoseMsg {
                    player_id: 0,
                    pose_seq,
                    sender_timestamp_ms: 1000 + u32::from(pose_seq) * 33,
                    model_hash: 0xFBF1_DAE4_1545_B75D,
                    bone_set_id: 0x560,
                    flags: pose_flag::KEYFRAME,
                    bones: (0..155u16)
                        .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                        .collect(),
                    clothing_parts: vec![ClothingPartPose {
                        part_hash: 0xCAFE,
                        bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
                    }],
                    ..PlayerPoseMsg::default()
                }),
            )
            .encode()
            .unwrap()
        };

        // Alice sends pose_seq = 5 -> ModernCarol receives it immediately with stamped player_id,
        // preserved header seq/timestamp, and clothing intact; LegacyBob gets NOTHING.
        let out = srv.on_datagram(addr(1), &make_pose(20, 5), t0 + Duration::from_millis(30));
        let carol_pkts = decode_for(&out, addr(3));
        assert_eq!(carol_pkts.len(), 1);
        assert_eq!(carol_pkts[0].header.seq, 20);
        assert_eq!(carol_pkts[0].header.timestamp_ms, 1000 + 5 * 33);
        let Payload::PlayerPose(got) = &carol_pkts[0].payload else {
            panic!("expected PlayerPose");
        };
        assert_eq!(got.player_id, alice_id);
        assert_eq!(got.pose_seq, 5);
        assert_eq!(got.bones.len(), 155);
        assert!(got.has_clothing(), "close peer must keep optional clothing");

        assert!(
            decode_for(&out, addr(2)).is_empty(),
            "legacy client without PED_POSE must never receive PlayerPose"
        );

        // Latest-wins: stale pose_seq = 4 and duplicate pose_seq = 5 are dropped.
        assert!(srv.on_datagram(addr(1), &make_pose(21, 4), t0 + Duration::from_millis(40)).is_empty());
        assert!(srv.on_datagram(addr(1), &make_pose(22, 5), t0 + Duration::from_millis(50)).is_empty());

        // Newer pose_seq = 6 relays immediately.
        let out2 = srv.on_datagram(addr(1), &make_pose(23, 6), t0 + Duration::from_millis(63));
        assert_eq!(decode_for(&out2, addr(3)).len(), 1);
        assert!(decode_for(&out2, addr(2)).is_empty());

        // Spoofed pose from LegacyBob (who never negotiated PED_POSE) is ignored.
        let spoof_out = srv.on_datagram(addr(2), &make_pose(30, 1), t0 + Duration::from_millis(70));
        assert!(spoof_out.is_empty());
    }

    #[test]
    fn player_pose_distance_tiered_rates_and_clothing_stripping() {
        use gottwoapples_mp_proto::{BoneRotation, ClothingPartPose, pose_flag};

        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);

        // Sender at origin; 4 modern recipients at 15 m (Close), 40 m (Mid), 90 m (Far), 150 m (Culled).
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Sender"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "ClosePeer"), t0);
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "MidPeer"), t0);
        let _ = srv.on_datagram(addr(4), &hello_bytes(4, "FarPeer"), t0);
        let _ = srv.on_datagram(addr(5), &hello_bytes(5, "CulledPeer"), t0);

        for (idx, x) in [(1u8, 0.0f32), (2, 15.0), (3, 40.0), (4, 90.0), (5, 150.0)] {
            let st = Packet::new(
                10,
                0,
                0,
                100,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState { pos: [x, 0.0, 0.0], ..PlayerState::default() },
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(addr(idx), &st, t0 + Duration::from_millis(10));
        }

        let mut close_rx = 0usize;
        let mut mid_rx = 0usize;
        let mut far_rx = 0usize;
        let mut culled_rx = 0usize;
        let mut close_clothing_seen = 0usize;
        let mut mid_clothing_seen = 0usize;
        let mut far_clothing_seen = 0usize;

        // Stream 1 second of 30 Hz poses (frames 0..30, keyframe every 15 frames).
        for frame in 0..30u16 {
            let is_kf = frame % 15 == 0;
            let flags = if is_kf { pose_flag::KEYFRAME } else { pose_flag::DELTA };
            let bones: Vec<BoneRotation> = (0..(if is_kf { 150u16 } else { 50u16 }))
                .map(|i| BoneRotation::new(i, [0.0, 0.0, 0.0, 1.0]))
                .collect();
            let raw = Packet::new(
                100 + frame,
                0,
                0,
                u32::from(frame) * 33,
                Payload::PlayerPose(PlayerPoseMsg {
                    player_id: 0,
                    pose_seq: frame + 1,
                    sender_timestamp_ms: u32::from(frame) * 33,
                    model_hash: 0xFBF1_DAE4_1545_B75D,
                    bone_set_id: 0x560,
                    flags,
                    bones,
                    clothing_parts: vec![ClothingPartPose {
                        part_hash: 0x1111,
                        bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
                    }],
                    ..PlayerPoseMsg::default()
                }),
            )
            .encode()
            .unwrap();

            let now = t0 + Duration::from_millis(20 + u64::from(frame) * 33);
            let out = srv.on_datagram(addr(1), &raw, now);

            for p in decode_for(&out, addr(2)) {
                close_rx += 1;
                if let Payload::PlayerPose(m) = p.payload
                    && m.has_clothing()
                {
                    close_clothing_seen += 1;
                }
            }
            for p in decode_for(&out, addr(3)) {
                mid_rx += 1;
                if let Payload::PlayerPose(m) = p.payload
                    && m.has_clothing()
                {
                    mid_clothing_seen += 1;
                }
            }
            for p in decode_for(&out, addr(4)) {
                far_rx += 1;
                if let Payload::PlayerPose(m) = p.payload
                    && m.has_clothing()
                {
                    far_clothing_seen += 1;
                }
            }
            culled_rx += decode_for(&out, addr(5)).len();
        }

        assert_eq!(close_rx, 30, "Close (<= 25 m) must receive full 30 Hz");
        assert!(
            (15..=16).contains(&mid_rx),
            "Mid (25..60 m) must receive ~15 Hz (+ keyframe guarantee), got {mid_rx}"
        );
        assert!(
            (10..=11).contains(&far_rx),
            "Far (60..120 m) must receive ~10 Hz, got {far_rx}"
        );
        assert_eq!(culled_rx, 0, "Culled (> 120 m) must receive 0 Hz");
        assert_eq!(close_clothing_seen, 30, "Close peer must retain optional clothing");
        assert_eq!(mid_clothing_seen, 0, "Mid peer must have clothing stripped");
        assert_eq!(far_clothing_seen, 0, "Far peer must have clothing stripped");
    }

    #[test]
    fn player_pose_8_player_byte_budget() {
        use gottwoapples_mp_proto::{BoneRotation, POSE_KEYFRAME_INTERVAL, pose_flag};

        let t0 = Instant::now();
        let mut srv = Server::new(Config { max_players: 8, ..Config::default() }, t0);

        // 8 modern players spread along a realistic street:
        // cluster A at x = 0, 8, 16, 22 m; mid group at x = 45, 55, 65 m; far player at x = 105 m.
        let positions: [f32; 8] = [0.0, 8.0, 16.0, 22.0, 45.0, 55.0, 65.0, 105.0];
        for i in 0..8u8 {
            let _ = srv.on_datagram(addr(i + 1), &hello_bytes(u32::from(i + 1), &format!("P{}", i + 1)), t0);
            let st = Packet::new(
                10,
                0,
                0,
                100,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState {
                        pos: [positions[i as usize], 0.0, 0.0],
                        ..PlayerState::default()
                    },
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(addr(i + 1), &st, t0 + Duration::from_millis(5));
        }

        // Simulate 1 full second (30 frames @ 33 ms) of all 8 players actively streaming
        // 160-bone keyframes every 15 frames (2 Hz) + 55-bone sparse deltas (28 Hz).
        let mut rx_bytes_per_client = [0usize; 8];
        let mut total_server_tx_bytes = 0usize;
        let mut total_client_tx_bytes = 0usize;

        for frame in 0..30u16 {
            let is_kf = frame % POSE_KEYFRAME_INTERVAL == 0;
            let bone_count = if is_kf { 160u16 } else { 55u16 };
            let flags = if is_kf { pose_flag::KEYFRAME } else { pose_flag::DELTA };
            let bones: Vec<BoneRotation> = (0..bone_count)
                .map(|b| BoneRotation::new(b, [0.0, 0.0, 0.0, 1.0]))
                .collect();

            let now = t0 + Duration::from_millis(20 + u64::from(frame) * 33);
            for sender_i in 0..8u8 {
                let raw = Packet::new(
                    100 + frame,
                    0,
                    0,
                    u32::from(frame) * 33,
                    Payload::PlayerPose(PlayerPoseMsg {
                        player_id: 0,
                        pose_seq: frame + 1,
                        sender_timestamp_ms: u32::from(frame) * 33,
                        model_hash: 0xFBF1_DAE4_1545_B75D,
                        bone_set_id: 0x560,
                        flags,
                        bones: bones.clone(),
                        ..PlayerPoseMsg::default()
                    }),
                )
                .encode()
                .unwrap();
                assert!(raw.len() <= gottwoapples_mp_proto::MAX_PACKET_SIZE);
                if sender_i == 0 {
                    total_client_tx_bytes += raw.len();
                }

                let out = srv.on_datagram(addr(sender_i + 1), &raw, now);
                for (dst, bytes) in out {
                    total_server_tx_bytes += bytes.len();
                    let dst_idx = (dst.port() - 30_001) as usize;
                    rx_bytes_per_client[dst_idx] += bytes.len();
                }
            }
        }

        let max_client_rx_bytes = *rx_bytes_per_client.iter().max().unwrap();
        // Single-player TX (~14 kB/s) is less than half of the reference mod's ~31 kB/s.
        assert!(
            total_client_tx_bytes <= 18_000,
            "single player 160-bone TX {total_client_tx_bytes} B/s exceeded 18 kB/s"
        );
        // With 8 players and distance-tiered 30/15/10/0 Hz relay, peak client RX stays <= 80 kB/s
        // and total server egress stays <= 550 kB/s (< 4.5 Mbps, comfortable on home upload / Tunnel).
        assert!(
            max_client_rx_bytes <= 80_000,
            "8-player peak client RX {max_client_rx_bytes} B/s exceeded 80 kB/s"
        );
        assert!(
            total_server_tx_bytes <= 550_000,
            "8-player server TX {total_server_tx_bytes} B/s exceeded 550 kB/s"
        );
        assert!(
            rx_bytes_per_client[7] < rx_bytes_per_client[0],
            "far player at 105 m ({} B/s) must receive less pose data than clustered player ({} B/s)",
            rx_bytes_per_client[7],
            rx_bytes_per_client[0]
        );
    }

    #[test]
    fn player_state_and_vehicle_state_distance_tiering_and_immediate_bypasses() {
        use gottwoapples_mp_proto::pflag;

        let t0 = Instant::now();
        let mut srv = Server::new(Config { max_players: 8, ..Config::default() }, t0);

        // Sender at origin; 4 recipients at 50 m (Near <=120m -> 30 Hz),
        // 200 m (Mid 120-300m -> 10 Hz), 500 m (Far 300-800m -> 2 Hz),
        // and 1200 m (Distant >800m -> 1 Hz).
        for (i, name) in [(1u8, "Sender"), (2, "Near"), (3, "Mid"), (4, "Far"), (5, "Distant")] {
            let _ = srv.on_datagram(addr(i), &hello_bytes(u32::from(i), name), t0);
        }
        for (i, x) in [(2u8, 50.0f32), (3, 200.0), (4, 500.0), (5, 1200.0)] {
            let st = Packet::new(
                10,
                0,
                0,
                10,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState { pos: [x, 0.0, 0.0], ..PlayerState::default() },
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(addr(i), &st, t0 + Duration::from_millis(5));
        }

        // 1. First PlayerState after join MUST relay immediately to ALL recipients (even 1200 m).
        let first_st = Packet::new(
            10,
            0,
            0,
            10,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [0.0, 0.0, 0.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        let first_out = srv.on_datagram(addr(1), &first_st, t0 + Duration::from_millis(10));
        for i in 2..=5u8 {
            assert_eq!(
                decode_for(&first_out, addr(i)).len(),
                1,
                "first PlayerState after join must relay immediately to peer {i}"
            );
        }

        // 2. Stream 1 full second (30 frames @ 33 ms) of normal slow walking movement (0.1 m/frame).
        let mut near_rx = 0usize;
        let mut mid_rx = 0usize;
        let mut far_rx = 0usize;
        let mut distant_rx = 0usize;
        for frame in 1..=30u16 {
            let now = t0 + Duration::from_millis(10 + u64::from(frame) * 33);
            let raw = Packet::new(
                10 + frame,
                0,
                0,
                10 + u32::from(frame) * 33,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState {
                        pos: [0.0, f32::from(frame) * 0.1, 0.0],
                        vel: [0.0, 3.0, 0.0],
                        ..PlayerState::default()
                    },
                }),
            )
            .encode()
            .unwrap();
            let out = srv.on_datagram(addr(1), &raw, now);
            near_rx += decode_for(&out, addr(2)).len();
            mid_rx += decode_for(&out, addr(3)).len();
            far_rx += decode_for(&out, addr(4)).len();
            distant_rx += decode_for(&out, addr(5)).len();
        }
        assert_eq!(near_rx, 30, "Near (<=120 m) must receive full 30 Hz, got {near_rx}");
        assert!(
            (9..=11).contains(&mid_rx),
            "Mid (120-300 m) must receive ~10 Hz, got {mid_rx}"
        );
        assert!(
            (2..=3).contains(&far_rx),
            "Far (300-800 m) must receive ~2 Hz, got {far_rx}"
        );
        assert!(
            (1..=2).contains(&distant_rx),
            "Distant (>800 m) must receive ~1 Hz, got {distant_rx}"
        );

        // 3. Seat change at 1200 m (just 33 ms after last Distant relay!) MUST bypass tier interval.
        let t_seat = t0 + Duration::from_millis(10 + 31 * 33);
        let seat_raw = Packet::new(
            41,
            0,
            0,
            10 + 31 * 33,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState {
                    pos: [0.0, 3.1, 0.0],
                    vel: [0.0, 3.0, 0.0],
                    flags: pflag::IN_VEHICLE,
                    vehicle_net_id: 777,
                    seat: 0,
                    ..PlayerState::default()
                },
            }),
        )
        .encode()
        .unwrap();
        let seat_out = srv.on_datagram(addr(1), &seat_raw, t_seat);
        assert_eq!(
            decode_for(&seat_out, addr(5)).len(),
            1,
            "seat change must relay immediately to Distant peer"
        );

        // 4. Teleport (+100 m jump 33 ms later) MUST bypass tier interval for Distant peer too.
        let t_tp = t_seat + Duration::from_millis(33);
        let tp_raw = Packet::new(
            42,
            0,
            0,
            10 + 32 * 33,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState {
                    pos: [0.0, 103.1, 0.0],
                    vel: [0.0, 0.0, 0.0],
                    flags: pflag::IN_VEHICLE,
                    vehicle_net_id: 777,
                    seat: 0,
                    ..PlayerState::default()
                },
            }),
        )
        .encode()
        .unwrap();
        let tp_out = srv.on_datagram(addr(1), &tp_raw, t_tp);
        assert_eq!(
            decode_for(&tp_out, addr(5)).len(),
            1,
            "teleport jump must relay immediately to Distant peer"
        );

        // 5. VehicleState distance tiering: first state relays immediately, then 30/10/2/1 Hz.
        let first_vs = Packet::new(
            1,
            0,
            0,
            2000,
            Payload::VehicleState(VehicleState {
                net_id: 777,
                pos: [0.0, 0.0, 0.0],
                ..VehicleState::default()
            }),
        )
        .encode()
        .unwrap();
        let v_first_out = srv.on_datagram(addr(1), &first_vs, t_tp + Duration::from_millis(33));
        for i in 2..=5u8 {
            assert_eq!(
                decode_for(&v_first_out, addr(i)).len(),
                1,
                "first VehicleState must relay immediately to peer {i}"
            );
        }

        let mut v_near = 0usize;
        let mut v_mid = 0usize;
        let mut v_far = 0usize;
        let mut v_distant = 0usize;
        let v_base = t_tp + Duration::from_millis(33);
        for frame in 1..=30u16 {
            let now = v_base + Duration::from_millis(u64::from(frame) * 33);
            let raw = Packet::new(
                1 + frame,
                0,
                0,
                2000 + u32::from(frame) * 33,
                Payload::VehicleState(VehicleState {
                    net_id: 777,
                    pos: [0.0, f32::from(frame) * 0.2, 0.0],
                    lin_vel: [0.0, 6.0, 0.0],
                    ..VehicleState::default()
                }),
            )
            .encode()
            .unwrap();
            let out = srv.on_datagram(addr(1), &raw, now);
            v_near += decode_for(&out, addr(2)).len();
            v_mid += decode_for(&out, addr(3)).len();
            v_far += decode_for(&out, addr(4)).len();
            v_distant += decode_for(&out, addr(5)).len();
        }
        assert_eq!(v_near, 30, "VehicleState Near must be 30 Hz, got {v_near}");
        assert!((9..=11).contains(&v_mid), "VehicleState Mid must be ~10 Hz, got {v_mid}");
        assert!((2..=3).contains(&v_far), "VehicleState Far must be ~2 Hz, got {v_far}");
        assert!((1..=2).contains(&v_distant), "VehicleState Distant must be ~1 Hz, got {v_distant}");
    }

    #[test]
    fn player_pose_nearest_24_cap_and_dynamic_replacement() {
        use gottwoapples_mp_proto::{BoneRotation, pose_flag};

        let t0 = Instant::now();
        let mut srv = Server::new(Config { max_players: 40, ..Config::default() }, t0);

        // Recipient at origin (addr 1).
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Recipient"), t0);
        let r_st = Packet::new(
            1,
            0,
            0,
            10,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [0.0, 0.0, 0.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(1), &r_st, t0 + Duration::from_millis(1));

        // 3 legacy clients without PED_POSE standing very close (0.5 m): must NOT consume pose cap slots!
        let legacy_caps = caps::ALL_V3 & !caps::PED_POSE;
        for leg in 0..3u8 {
            let a = addr(200 + leg);
            let h = Packet::new(
                1,
                0,
                0,
                10,
                Payload::Hello(Hello {
                    nonce: 200 + u32::from(leg),
                    mp_version: "1.0.1".into(),
                    player_name: format!("Legacy{leg}"),
                    caps: legacy_caps,
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(a, &h, t0);
            let st = Packet::new(
                2,
                0,
                0,
                10,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState { pos: [0.5, 0.0, 0.0], ..PlayerState::default() },
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(a, &st, t0 + Duration::from_millis(1));
        }

        // 30 modern PED_POSE senders placed at distances 1.0, 2.0, ..., 30.0 m (all within Close/Mid).
        let mut sender_ids = Vec::new();
        for s in 1..=30u8 {
            let a = addr(10 + s);
            let _ = srv.on_datagram(a, &hello_bytes(10 + u32::from(s), &format!("S{s}")), t0);
            let sid = srv.clients.last().unwrap().id;
            sender_ids.push((s, a, sid));
            let st = Packet::new(
                2,
                0,
                0,
                10,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState { pos: [f32::from(s), 0.0, 0.0], ..PlayerState::default() },
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(a, &st, t0 + Duration::from_millis(2));
        }

        let make_pose = |seq: u16| {
            Packet::new(
                seq,
                0,
                0,
                100 + u32::from(seq),
                Payload::PlayerPose(PlayerPoseMsg {
                    pose_seq: seq,
                    flags: pose_flag::KEYFRAME,
                    bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
                    ..PlayerPoseMsg::default()
                }),
            )
            .encode()
            .unwrap()
        };

        // All 30 senders send a pose -> Recipient receives ONLY from the 24 nearest (s = 1..=24).
        let mut received_from = Vec::new();
        let t1 = t0 + Duration::from_millis(20);
        for &(s, a, _sid) in &sender_ids {
            let out = srv.on_datagram(a, &make_pose(10), t1);
            if !decode_for(&out, addr(1)).is_empty() {
                received_from.push(s);
            }
        }
        assert_eq!(
            received_from,
            (1..=24u8).collect::<Vec<_>>(),
            "recipient must receive poses from exactly the 24 nearest PED_POSE senders"
        );

        // Move sender #28 (at 28 m) to 1.5 m -> it enters top 24 and evicts sender #24 (at 24 m).
        let move_28 = Packet::new(
            3,
            0,
            0,
            50,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [1.5, 0.0, 0.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(10 + 28), &move_28, t1 + Duration::from_millis(5));

        let t2 = t1 + Duration::from_millis(200);
        let out_28 = srv.on_datagram(addr(10 + 28), &make_pose(11), t2);
        let out_24 = srv.on_datagram(addr(10 + 24), &make_pose(11), t2);
        assert_eq!(decode_for(&out_28, addr(1)).len(), 1, "closer sender #28 must now be relayed");
        assert_eq!(decode_for(&out_24, addr(1)).len(), 0, "evicted 25th sender #24 must be capped");
    }

    #[test]
    fn player_pose_raw_header_patch_and_clothing_truncation_matches_reencode() {
        use gottwoapples_mp_proto::{BoneRotation, ClothingPartPose, pose_flag};

        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);

        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Sender"), t0);
        let _ = srv.on_datagram(addr(2), &hello_bytes(2, "ClosePeer"), t0);
        let _ = srv.on_datagram(addr(3), &hello_bytes(3, "MidPeer"), t0);
        let sender_id = srv.clients[0].id;

        for (i, x) in [(1u8, 0.0f32), (2, 10.0), (3, 45.0)] {
            let st = Packet::new(
                5,
                0,
                0,
                50,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState { pos: [x, 0.0, 0.0], ..PlayerState::default() },
                }),
            )
            .encode()
            .unwrap();
            let _ = srv.on_datagram(addr(i), &st, t0 + Duration::from_millis(5));
        }

        // Test both IndexList (few sparse bones) and Bitmask (dense 136 bones) with 2 clothing parts.
        let cases: [(u16, Vec<BoneRotation>); 2] = [
            (
                1,
                vec![
                    BoneRotation::new(2, [0.1, 0.2, 0.3, 0.927_361_85]),
                    BoneRotation::new(40, [0.0, 0.5, 0.0, 0.866_025_4]),
                    BoneRotation::new(300, [0.0, 0.0, 0.707_106_77, 0.707_106_77]),
                ],
            ),
            (
                2,
                (0..136u16)
                    .map(|b| BoneRotation::new(b, [0.0, 0.0, 0.0, 1.0]))
                    .collect(),
            ),
        ];

        for (seq, bones) in cases {
            let pose_msg = PlayerPoseMsg {
                player_id: 0,
                pose_seq: seq,
                sender_timestamp_ms: 5000 + u32::from(seq) * 33,
                model_hash: 0xFBF1_DAE4_1545_B75D,
                bone_set_id: 0x560,
                flags: pose_flag::KEYFRAME | pose_flag::HAS_ROOT_QUAT,
                bones,
                clothing_parts: vec![
                    ClothingPartPose {
                        part_hash: 0xAA01,
                        bones: vec![
                            BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0]),
                            BoneRotation::new(3, [0.0, 0.5, 0.0, 0.866_025_4]),
                        ],
                    },
                    ClothingPartPose {
                        part_hash: 0xBB02,
                        bones: vec![BoneRotation::new(1, [0.0, 0.0, 0.0, 1.0])],
                    },
                ],
                ..PlayerPoseMsg::default()
            };
            let raw = Packet::new(100 + seq, 0, 0, 5000 + u32::from(seq), Payload::PlayerPose(pose_msg.clone()))
                .encode()
                .unwrap();

            let now = t0 + Duration::from_millis(50 + u64::from(seq) * 500);
            let out = srv.on_datagram(addr(1), &raw, now);

            let close_raw = out.iter().find(|(a, _)| *a == addr(2)).expect("Close relay");
            let mid_raw = out.iter().find(|(a, _)| *a == addr(3)).expect("Mid relay");

            let close_pkt = Packet::decode(&close_raw.1).expect("Close packet must decode cleanly");
            let mid_pkt = Packet::decode(&mid_raw.1).expect("Mid truncated packet must decode cleanly");

            let mut expected_close = pose_msg.quantized();
            expected_close.player_id = sender_id;
            let mut expected_mid = expected_close.clone();
            expected_mid.strip_clothing();

            assert_eq!(close_pkt.payload, Payload::PlayerPose(expected_close));
            assert_eq!(mid_pkt.payload, Payload::PlayerPose(expected_mid.clone()));

            // Verify truncated Mid bytes match a fresh re-encode byte-for-byte!
            let reencoded_mid = Packet {
                header: mid_pkt.header,
                payload: Payload::PlayerPose(expected_mid),
            }
            .encode()
            .unwrap();
            assert_eq!(mid_raw.1, reencoded_mid, "truncated clothing bytes must match re-encode byte-for-byte");
        }
    }

    #[test]
    fn snapshots_dirty_only_on_join_leave_and_1hz_roster_tick() {
        let t0 = Instant::now();
        let mut srv = Server::new(Config::default(), t0);
        assert!(srv.take_snapshots_dirty(), "initial server state is dirty");
        assert!(!srv.take_snapshots_dirty());

        // Join sets dirty.
        let _ = srv.on_datagram(addr(1), &hello_bytes(1, "Alice"), t0);
        assert!(srv.take_snapshots_dirty(), "join must mark snapshots dirty");

        // Regular PlayerState, Ping, AckOnly, and 20 ms maintenance ticks must NOT mark dirty.
        let st = Packet::new(
            2,
            0,
            0,
            20,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [1.0, 2.0, 3.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(1), &st, t0 + Duration::from_millis(20));
        assert!(!srv.take_snapshots_dirty(), "PlayerState must not dirty snapshots");

        let ping = Packet::new(3, 0, 0, 40, Payload::Ping(Ping { client_time_ms: 40, nonce: 1 }))
            .encode()
            .unwrap();
        let _ = srv.on_datagram(addr(1), &ping, t0 + Duration::from_millis(40));
        assert!(!srv.take_snapshots_dirty(), "Ping must not dirty snapshots");

        let _ = srv.tick(t0 + Duration::from_millis(100));
        assert!(!srv.take_snapshots_dirty(), "sub-1Hz tick without timeout must not dirty snapshots");

        // 1 Hz roster tick marks dirty so updated ping_ms propagates.
        let _ = srv.tick(t0 + Duration::from_secs(1));
        assert!(srv.take_snapshots_dirty(), "1 Hz roster tick must dirty snapshots");

        // Leave marks dirty.
        let bye = Packet::new(
            4,
            0,
            0,
            1100,
            Payload::Bye(Bye { reason: ByeReason::Leaving, session_token: 0 }),
        )
        .encode()
        .unwrap();
        let _ = srv.on_datagram(addr(1), &bye, t0 + Duration::from_millis(1100));
        assert!(srv.take_snapshots_dirty(), "Bye/leave must dirty snapshots");
    }
}
