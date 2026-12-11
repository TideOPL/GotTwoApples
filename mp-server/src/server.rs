// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure protocol v3 session state machine (`Server`) with zero socket dependencies.
//!
//! All state transitions take an explicit `now: Instant` and return outbound `(SocketAddr, Vec<u8>)`
//! datagrams, making the core server logic deterministic and straightforward to test both in-memory
//! and behind real UDP / WebSocket transports.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use gottwoapples_mp_proto::{
    Bye, ByeReason, DecodeError, EntityAdmitted, EntityStateMsg, EventPayload, Header, Hello,
    InfoRequest, InfoResponse, MAX_REASON_BYTES, MP_VERSION, PROTO_VERSION, Packet, PacketType,
    Payload, PedLooksState, Ping, PlayerPoseMsg, PlayerState, PlayerStateMsg, Pong, Refuse,
    RefuseReason, ReliableChannel, ReliableEventsMsg, VehicleLooksState, VehicleState, Welcome,
    WorldState, caps, math::vec3_dist, seq_newer, version_mismatch_message,
};

use crate::config::{Config, PoseRelayTier, sanitize_player_name, truncate_utf8};
use crate::registry::EntityRegistry;
use crate::session_events::{
    RosterEntry, encode_player_joined, encode_player_left, encode_roster_events,
};

/// An outbound datagram addressed to either a real UDP peer or a synthetic `127.0.2.x` WS peer.
pub type Datagram = (SocketAddr, Vec<u8>);

/// Minimum interval between version-mismatch refusal packets to the same address.
const REFUSAL_COOLDOWN: Duration = Duration::from_millis(250);
/// Hard cap on cached [`VehicleLooksState`] entries kept by the server for late joiners.
const MAX_CACHED_VEHICLE_LOOKS: usize = 128;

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
    last_pose_relay: HashMap<u16, PoseRelayRecord>,
    pub last_vehicle_seq: HashMap<u32, u16>,
    pub last_state: Option<PlayerState>,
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
}

impl Server {
    /// Creates a new protocol v3 server instance using `cfg` and start clock `now`.
    pub fn new(cfg: Config, now: Instant) -> Self {
        let next_roster_at = now + cfg.roster_interval;
        // Mix start address/time bits for non-predictable initial session tokens without extra crates.
        let seed = (now.elapsed().as_nanos() as u32) ^ 0x5A3C_91E7;
        Self {
            cfg,
            clients: Vec::new(),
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
        }
    }

    /// Updates transport runtime metadata (bound UDP port, loopback WS port, active tunnel URL).
    pub fn set_transport_meta(&mut self, port: u16, ws_port: Option<u16>, tunnel_url: Option<String>) {
        self.cfg.port = port;
        self.ws_port = ws_port;
        self.tunnel_url = tunnel_url;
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

    pub fn client(&self, id: u16) -> Option<&Client> {
        self.clients.iter().find(|c| c.id == id)
    }

    pub fn client_by_addr(&self, addr: SocketAddr) -> Option<usize> {
        self.clients.iter().position(|c| c.addr == addr)
    }

    fn alloc_player_id(&mut self) -> u16 {
        loop {
            self.next_player_id = self.next_player_id.wrapping_add(1);
            if self.next_player_id != 0 && !self.clients.iter().any(|c| c.id == self.next_player_id)
            {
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

    /// Processes one incoming datagram from `src` and returns all outbound datagrams to send
    /// immediately (never delaying `PlayerState` or `VehicleState` for a periodic tick).
    pub fn on_datagram(&mut self, src: SocketAddr, buf: &[u8], now: Instant) -> Vec<Datagram> {
        let pkt = match Packet::decode(buf) {
            Ok(p) => p,
            Err(DecodeError::VersionMismatch { found, expected }) => {
                return self.refuse_wire_version(src, found, expected, now);
            }
            Err(err) => {
                self.cfg.logger.debug(format!("Ignoring malformed packet from {src}: {err}"));
                return Vec::new();
            }
        };

        let header = pkt.header;
        match pkt.payload {
            Payload::InfoRequest(req) => self.on_info_request(src, req, now),
            Payload::Hello(hello) => self.on_hello(src, header, hello, now),
            Payload::Ping(ping) => self.on_ping(src, header, ping, now),
            Payload::Pong(pong) => {
                self.on_pong(src, header, pong, now);
                Vec::new()
            }
            Payload::Bye(bye) => self.on_bye(src, header, bye, now),
            Payload::PlayerState(msg) => self.on_player_state(src, header, msg, now),
            Payload::PlayerPose(msg) => self.on_player_pose(src, header, msg, now),
            Payload::VehicleState(vstate) => self.on_vehicle_state(src, header, vstate, now),
            Payload::ReliableEvents(msg) => self.on_reliable_events(src, header, msg, now),
            Payload::AckOnly => {
                self.on_ack_only(src, header, now);
                Vec::new()
            }
            Payload::EntityAdmitRequest(req) => self.on_entity_admit_request(src, header, req, now),
            Payload::EntityState(msg) => self.on_entity_state(src, header, msg, now),
            // Server-to-client packets ignored if received from a client.
            Payload::Welcome(_)
            | Payload::Refuse(_)
            | Payload::InfoResponse(_)
            | Payload::EntityAdmitted(_)
            | Payload::EntityOwnerChange(_)
            | Payload::EntityDespawn(_)
            | Payload::EntityListDigest(_) => Vec::new(),
        }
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
            .clients
            .iter()
            .position(|c| c.addr == src && c.hello_nonce == hello.nonce)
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
            .filter(|(owner, _)| self.clients.iter().any(|c| c.id == *owner))
            .cloned()
            .collect();
        existing_veh_looks.sort_by_key(|(owner, l)| (*owner, l.net_id));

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
            last_pose_relay: HashMap::new(),
            last_vehicle_seq: HashMap::new(),
            last_state: None,
            last_looks: None,
            reliable,
            needs_reliable_ack: false,
            ping_ms: 0,
            srtt_ms: None,
            pending_ping: None,
            next_ping_at: now + self.cfg.ping_interval,
            packets_rx: 1,
        });
        let new_idx = self.clients.len() - 1;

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

    /// Immediately relays a `PlayerState` to every other permitted client, preserving the
    /// sender's `header.seq` and `header.timestamp_ms` verbatim.
    fn on_player_state(
        &mut self,
        src: SocketAddr,
        header: Header,
        mut msg: PlayerStateMsg,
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
            if c.last_player_seq.is_some_and(|last| !seq_newer(header.seq, last)) {
                return Vec::new();
            }
            c.last_player_seq = Some(header.seq);
            c.last_state = Some(msg.state);
            c.id
        };

        msg.player_id = sender_id;
        let relay_pkt = Packet {
            header: Header::new(
                PacketType::PlayerState,
                header.seq,
                0,
                0,
                header.timestamp_ms,
            ),
            payload: Payload::PlayerState(msg),
        };
        let Ok(base_bytes) = relay_pkt.encode() else {
            return Vec::new();
        };

        self.relay_state_bytes(sender_id, msg.state.pos, &base_bytes)
    }

    /// Immediately relays a `PlayerPose` (unreliable, latest-wins) only to peers that negotiated
    /// [`caps::PED_POSE`], rate-tiered by distance (`30 / 15 / 10 / 0 Hz` at `25 / 60 / 120 m`)
    /// using the positions tracked from `PlayerState`. Optional clothing rotations are preserved
    /// at close range (`<= 25 m`) and stripped beyond `25 m`.
    fn on_player_pose(
        &mut self,
        src: SocketAddr,
        header: Header,
        mut msg: PlayerPoseMsg,
        now: Instant,
    ) -> Vec<Datagram> {
        let Some(idx) = self.client_by_addr(src) else { return Vec::new() };
        let now_ms = self.server_time_ms_u64(now);
        let (sender_id, sender_pos) = {
            let c = &mut self.clients[idx];
            c.last_rx = now;
            c.packets_rx += 1;
            c.reliable.process_header(&header, now_ms);
            Self::sync_reliable_rtt(c);
            if (c.caps & caps::PED_POSE) == 0 {
                return Vec::new();
            }
            if c.last_pose_seq.is_some_and(|last| !seq_newer(msg.pose_seq, last)) {
                return Vec::new();
            }
            c.last_pose_seq = Some(msg.pose_seq);
            (c.id, c.pos())
        };

        msg.player_id = sender_id;
        let is_keyframe = msg.is_keyframe();
        let has_clothing = msg.has_clothing();
        let tiers = self.cfg.pose_tiers;

        // Decide which recipients receive this pose (and whether clothing should be stripped).
        let mut targets: Vec<(usize, bool)> =
            Vec::with_capacity(self.clients.len().saturating_sub(1));
        for i in 0..self.clients.len() {
            if self.clients[i].id == sender_id {
                continue;
            }
            // Capability isolation: old clients without PED_POSE never receive packet type 19.
            if (self.clients[i].caps & caps::PED_POSE) == 0 {
                continue;
            }
            let rpos = self.clients[i].pos();
            if let Some(spos) = sender_pos
                && !self.cfg.should_relay(sender_id, self.clients[i].id, spos, rpos)
            {
                continue;
            }
            let tier = match (sender_pos, rpos) {
                (Some(spos), Some(rpos)) => tiers.classify(vec3_dist(spos, rpos)),
                // Before both peers report an initial PlayerState position, treat as close range.
                _ => PoseRelayTier::Close,
            };
            let Some(min_interval) = tiers.min_interval(tier) else {
                continue;
            };
            let allow = match self.clients[i].last_pose_relay.get(&sender_id) {
                None => true,
                Some(rec) => {
                    now.saturating_duration_since(rec.last_sent_at) >= min_interval
                        || (is_keyframe
                            && rec.last_keyframe_at.is_none_or(|t| {
                                now.saturating_duration_since(t) >= tiers.keyframe_bypass_cooldown
                            }))
                }
            };
            if !allow {
                continue;
            }
            let prev_kf = self.clients[i]
                .last_pose_relay
                .get(&sender_id)
                .and_then(|r| r.last_keyframe_at);
            self.clients[i].last_pose_relay.insert(
                sender_id,
                PoseRelayRecord {
                    last_sent_at: now,
                    last_keyframe_at: if is_keyframe { Some(now) } else { prev_kf },
                },
            );
            let strip_clothing = has_clothing && tier != PoseRelayTier::Close;
            targets.push((i, strip_clothing));
        }

        if targets.is_empty() {
            return Vec::new();
        }

        let need_full = targets.iter().any(|&(_, strip)| !strip);
        let need_stripped = targets.iter().any(|&(_, strip)| strip);

        let full_bytes = if need_full {
            let pkt = Packet {
                header: Header::new(
                    PacketType::PlayerPose,
                    header.seq,
                    0,
                    0,
                    header.timestamp_ms,
                ),
                payload: Payload::PlayerPose(msg.clone()),
            };
            match pkt.encode() {
                Ok(b) => Some(b),
                Err(_) => return Vec::new(),
            }
        } else {
            None
        };

        let stripped_bytes = if need_stripped {
            let mut stripped = msg;
            stripped.strip_clothing();
            let pkt = Packet {
                header: Header::new(
                    PacketType::PlayerPose,
                    header.seq,
                    0,
                    0,
                    header.timestamp_ms,
                ),
                payload: Payload::PlayerPose(stripped),
            };
            match pkt.encode() {
                Ok(b) => Some(b),
                Err(_) => return Vec::new(),
            }
        } else {
            None
        };

        let mut out = Vec::with_capacity(targets.len());
        for (i, strip) in targets {
            let Some(base) = (if strip { stripped_bytes.as_deref() } else { full_bytes.as_deref() })
            else {
                continue;
            };
            let other = &self.clients[i];
            let mut bytes = base.to_vec();
            let (ack, ack_bits) = other.reliable.ack_state();
            bytes[8..10].copy_from_slice(&ack.to_le_bytes());
            bytes[10..14].copy_from_slice(&ack_bits.to_le_bytes());
            out.push((other.addr, bytes));
        }
        out
    }

    /// Immediately relays a `VehicleState` to every other permitted client, preserving the
    /// sender's `header.seq` and `header.timestamp_ms` verbatim.
    fn on_vehicle_state(
        &mut self,
        src: SocketAddr,
        header: Header,
        mut vstate: VehicleState,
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
            if c.last_vehicle_seq
                .get(&vstate.net_id)
                .is_some_and(|&last| !seq_newer(header.seq, last))
            {
                return Vec::new();
            }
            c.last_vehicle_seq.insert(vstate.net_id, header.seq);
            c.id
        };

        vstate.owner_id = sender_id;
        let relay_pkt = Packet {
            header: Header::new(
                PacketType::VehicleState,
                header.seq,
                0,
                0,
                header.timestamp_ms,
            ),
            payload: Payload::VehicleState(vstate),
        };
        let Ok(base_bytes) = relay_pkt.encode() else {
            return Vec::new();
        };

        self.relay_state_bytes(sender_id, vstate.pos, &base_bytes)
    }

    /// Fans out an already-encoded state datagram to all other clients that pass the optional
    /// distance culling hook, patching each recipient's `(ack, ack_bits)` into header bytes `8..14`.
    fn relay_state_bytes(
        &self,
        sender_id: u16,
        subject_pos: [f32; 3],
        base_bytes: &[u8],
    ) -> Vec<Datagram> {
        let mut out = Vec::with_capacity(self.clients.len().saturating_sub(1));
        for other in &self.clients {
            if other.id == sender_id {
                continue;
            }
            if !self
                .cfg
                .should_relay(sender_id, other.id, subject_pos, other.pos())
            {
                continue;
            }
            let mut bytes = base_bytes.to_vec();
            let (ack, ack_bits) = other.reliable.ack_state();
            bytes[8..10].copy_from_slice(&ack.to_le_bytes());
            bytes[10..14].copy_from_slice(&ack_bits.to_le_bytes());
            out.push((other.addr, bytes));
        }
        out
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

    fn on_entity_state(
        &mut self,
        src: SocketAddr,
        header: Header,
        msg: EntityStateMsg,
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

        let accepted = self.registry.update_states(sender_id, &msg, now);
        if accepted.is_empty() {
            return Vec::new();
        }
        let relay = EntityStateMsg { entries: accepted };
        let base_pkt = Packet {
            header: Header::new(PacketType::EntityState, header.seq, 0, 0, header.timestamp_ms),
            payload: Payload::EntityState(relay),
        };
        let Ok(base_bytes) = base_pkt.encode() else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(self.clients.len().saturating_sub(1));
        for other in &self.clients {
            if other.id == sender_id {
                continue;
            }
            let mut bytes = base_bytes.clone();
            let (ack, ack_bits) = other.reliable.ack_state();
            bytes[8..10].copy_from_slice(&ack.to_le_bytes());
            bytes[10..14].copy_from_slice(&ack_bits.to_le_bytes());
            out.push((other.addr, bytes));
        }
        out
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
        let leaving = self.clients.remove(idx);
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
            self.clients[i].last_pose_relay.remove(&leaving.id);
            self.clients[i].reliable.forget_sender(leaving.id);
            self.clients[i].reliable.enqueue(0, leave_ev.clone());
            out.extend(self.flush_reliable_for(i, now));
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
        let Some(idx) = self.clients.iter().position(|c| c.id == player_id) else {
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
            if let Some(idx) = self.clients.iter().position(|c| c.id == pid) {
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
        self.registry.clear();
        self.last_world = None;
        self.vehicle_looks.clear();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_events::{SessionEvent, decode_session_event};
    use gottwoapples_mp_proto::{EventPayload, caps};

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
}
