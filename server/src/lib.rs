// SPDX-License-Identifier: GPL-3.0-or-later
//! Dedicated co-op server for GotTwoApples (protocol v2, see `gottwoapples_coop_proto`).
//!
//! Players join from the trainer's Online menu. The server owns every car: each one has a single
//! controller, the player whose game simulates it, and everyone else draws it from the server's
//! snapshots. Every tick (20 Hz) each player gets a snapshot of the players and cars near them,
//! stamped with the server's clock so the trainer can draw them smoothly. Players' own states
//! (sent 30 times a second by default, `player_rate`) are also passed on the moment they arrive to
//! the players near them whose build asks for it (`PLAYER_UPDATE`), so friends can be drawn where
//! they are now; cars and traffic keep the tick. The server also keeps the
//! time of day and weather the same for everyone (see [`WorldMode`]) and takes console commands
//! (`help`).
//!
//! [`Server`] is the logic with no sockets, so it can be tested and embedded; [`run`] wires it to
//! UDP on the calling thread (the `gottwoapples-server` program), and [`start`] runs it on a thread of its
//! own for a game that hosts its own server ("Host in Your Game"), returning a [`ServerHandle`].
//! Both ask the home router to open the port (see [`upnp`]) unless `upnp = false`, and report the
//! address friends outside the home network join at.

pub mod config;
pub mod traffic;
pub mod tunnel;
pub mod upnp;
pub mod ws;

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use config::{Config, WorldMode};
pub use tunnel::{TunnelOptions, TunnelState, TunnelStatus};
pub use upnp::{UpnpState, UpnpStatus};
use gottwoapples_coop_proto::{
    COOP_MAX_PACKET, COOP_PROTO_VER, DecodeError, DisconnectReason, HEADER_SIZE, Hello, MAX_EXT, MAX_PLAYER_RATE, MAX_VEHICLES_PER_PLAYER,
    Packet, PlayerEntry, PlayerState, PlayerUpdate, ServerInfo, Snapshot, StateMsg, TICK_RATE, VehicleEntry, VehicleMsg, VehicleState, caps,
    ListKind, RoleKind, TrafficHits, TrafficLink, TrafficMsg, TrafficReport, TrafficRole, TrafficServerStats, Welcome, World, client::random_u32, ext,
    seq_newer, v1, LIFE_EVENTS_PER_SECOND, LIFE_RANGE_M, LifeEvents,
};

/// A player silent this long is dropped (and sent a `KICK`, timed out).
pub const PLAYER_TIMEOUT: Duration = Duration::from_secs(10);
/// Time between ticks (snapshots).
pub const TICK: Duration = Duration::from_millis(1000 / TICK_RATE as u64);
/// An empty car stays with its controller while they are this close to it (m), and only a player
/// this close takes over an empty car.
pub const VEHICLE_HANDOVER_M: f32 = 150.0;
/// Out to this far (m) an empty car stays with its controller unless someone within
/// [`VEHICLE_HANDOVER_M`] is [`VEHICLE_HANDOVER_MARGIN_M`] nearer; further, it goes to the nearest
/// player within [`VEHICLE_HANDOVER_M`], else to nobody (it stands where it was left). The trainer
/// keeps copies of cars out to 300 m, so the controller still has the car in their game.
pub const VEHICLE_KEEP_M: f32 = 250.0;
/// How much nearer (m) someone must be to take an empty car from a controller who is further than
/// [`VEHICLE_HANDOVER_M`]: two players at the same spot (a passenger and their driver) never pass
/// a car back and forth.
pub const VEHICLE_HANDOVER_MARGIN_M: f32 = 50.0;
/// A car nobody has been within the stream radius of for this long is removed.
pub const VEHICLE_IDLE: Duration = Duration::from_secs(60);
/// Packets of another protocol version are answered at most this often per address.
pub const REFUSAL_EVERY: Duration = Duration::from_secs(1);
/// A session's packets from a new address are taken once the old one has been silent this long
/// (a home router that moved the player to another port).
pub const ADDRESS_MOVE_AFTER: Duration = Duration::from_secs(3);
/// After a driver leaves the driver's seat, it stays theirs this long: nobody else's claim is
/// taken (a driver whose game said "on foot" for a moment gets the wheel straight back, and a
/// passenger never takes the car from under them).
pub const DRIVER_SEAT_HOLD: Duration = Duration::from_secs(1);
const HELLOS_PER_SECOND_PER_IP: u32 = 5;
/// Clients send at most [`MAX_PLAYER_RATE`] a second; this leaves room for bursts.
const STATES_PER_SECOND: u32 = 2 * MAX_PLAYER_RATE as u32;
/// A client reports every car it controls, so this allows for a car park's worth.
const VEHICLE_STATES_PER_SECOND: u32 = 1000;
const MAX_SEAT: u8 = 15;

pub type Datagram = (SocketAddr, Vec<u8>);

/// Counts packets per second of server time.
#[derive(Clone, Copy, Debug, Default)]
struct Budget {
    second: u64,
    count: u32,
}

impl Budget {
    fn take(&mut self, second: u64, max: u32) -> bool {
        if self.second != second {
            *self = Self { second, count: 0 };
        }
        self.count += 1;
        self.count <= max
    }
}

#[derive(Clone, Debug)]
pub struct Player {
    pub id: u16,
    pub session: u32,
    nonce: u32,
    pub name: String,
    pub addr: SocketAddr,
    pub joined: Instant,
    pub last_rx: Instant,
    /// The last accepted `STATE`'s seq.
    pub seq: Option<u16>,
    /// Their build asked for other players' states as they arrive ([`caps::PLAYER_UPDATES`]).
    pub updates: bool,
    /// Their build asked for other players' kill / wreck events ([`caps::LIFE_EVENTS`]).
    pub life: bool,
    life_budget: Budget,
    /// Kill / wreck events of theirs passed on (one per recipient) and left out (over the
    /// budget, or too far from them).
    pub life_passed: u64,
    pub life_dropped: u64,
    /// When their state was last passed on at once.
    last_update_out: Option<Instant>,
    pub state: Option<PlayerState>,
    /// The player's own time and weather, from their last `STATE`.
    pub world: Option<World>,
    /// Extension records for the next snapshot: the newest of each kind received since the last
    /// one (the actions record is kept and repeated).
    pub ext: Vec<u8>,
    pub packets: u64,
    /// The car whose driver's seat they hold (0 = none).
    pub driving: u16,
    /// The player's local ids of the cars they registered, to vehicle ids.
    pub local_vehicles: HashMap<u16, u16>,
    budget: Budget,
    vehicle_budget: Budget,
    report_budget: Budget,
    hit_budget: Budget,
    /// Their part in shared traffic.
    pub traffic: traffic::PlayerTraffic,
}

impl Player {
    pub fn clock(&self) -> Option<(u8, u8)> {
        self.world.map(|w| (w.hour, w.minute))
    }

    pub fn pos(&self) -> Option<[f32; 3]> {
        self.state.map(|s| s.pos)
    }
}

/// A car the server knows.
#[derive(Clone, Debug)]
pub struct Vehicle {
    pub id: u16,
    pub state: VehicleState,
    /// Extension records (looks) for the next snapshot.
    pub ext: Vec<u8>,
    /// The player who registered it (0 once they left).
    pub owner: u16,
    /// The owner's local id for it.
    pub local_id: u16,
    /// The player whose game simulates it (0 = nobody).
    pub controller: u16,
    /// The player in its driver's seat (0 = nobody).
    pub driver: u16,
    /// The controller's last accepted seq for it (None after a change of controller).
    pub seq: Option<u16>,
    /// The last time a player was within the stream radius of it.
    pub last_near: Instant,
    /// The driver who last left its driver's seat, and when ([`DRIVER_SEAT_HOLD`]).
    pub left_by: Option<(u16, Instant)>,
}

/// What a console command did.
#[derive(Debug, Default)]
pub struct CommandResult {
    pub output: Vec<String>,
    pub send: Vec<Datagram>,
    pub quit: bool,
}

pub struct Server {
    pub cfg: Config,
    pub players: Vec<Player>,
    pub vehicles: Vec<Vehicle>,
    /// Shared traffic: the owners' cars and pedestrians.
    pub traffic: traffic::Traffic,
    pub bans: HashSet<IpAddr>,
    /// The player who sets time and weather in [`WorldMode::Lead`] (None = the first to join).
    pub lead: Option<u16>,
    /// Minutes since midnight for [`WorldMode::Fixed`].
    pub clock_min: f64,
    pub started: Instant,
    /// Snapshots sent so far.
    pub tick_count: u32,
    last_tick: Instant,
    next_player_id: u16,
    next_vehicle_id: u16,
    /// When each address that spoke another protocol version was last answered.
    refused: HashMap<SocketAddr, (Instant, Instant)>,
    hello_budget: HashMap<IpAddr, Budget>,
    /// Current-version `HELLO`s per address: (last seen, name, nonce, how many with that nonce,
    /// said). Tells a current trainer whose joins go unanswered from a really old one.
    hellos: HashMap<SocketAddr, (Instant, String, u32, u32, bool)>,
    /// Lines for the console (joins, leaves).
    pub log: Vec<String>,
    /// Whether the router opened the port, shown by `status`. Set by whoever runs the sockets.
    pub upnp: UpnpState,
    /// Cloudflare Tunnel status, shown by `status`. Set by whoever runs the transport.
    pub tunnel: TunnelState,
    /// When the last periodic traffic stats line was logged, and the counter snapshot then.
    traffic_log_at: Option<Instant>,
    traffic_log_base: traffic::TrafficStats,
}

fn clean_name(s: &str) -> String {
    let n: String = s.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(12).collect();
    if n.trim().is_empty() { "Player".to_owned() } else { n.trim().to_owned() }
}

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum()
}

/// Who simulates an empty car (nobody in its driver's seat) next: its `controller` (0 = nobody),
/// given where it is and where the players are (id, position). See [`VEHICLE_KEEP_M`].
pub fn empty_car_controller(controller: u16, car: [f32; 3], players: &[(u16, [f32; 3])]) -> u16 {
    let dist = |p: [f32; 3]| dist2(p, car).sqrt();
    let nearest = players
        .iter()
        .map(|&(id, p)| (id, dist(p)))
        .filter(|&(_, d)| d <= VEHICLE_HANDOVER_M)
        .min_by(|a, b| a.1.total_cmp(&b.1));
    let held = (controller != 0).then(|| players.iter().find(|&&(id, _)| id == controller).map(|&(_, p)| dist(p))).flatten();
    match held {
        Some(d) if d <= VEHICLE_HANDOVER_M => controller,
        Some(d) if d <= VEHICLE_KEEP_M => match nearest {
            Some((id, dn)) if id != controller && dn + VEHICLE_HANDOVER_MARGIN_M <= d => id,
            _ => controller,
        },
        _ => nearest.map_or(0, |(id, _)| id),
    }
}

/// Drops every extension record but those with the given tags.
fn keep_only(e: &mut Vec<u8>, tags: &[u8]) {
    let kept: Vec<(u8, Vec<u8>)> = ext::records(e).filter(|(t, _)| tags.contains(t)).map(|(t, b)| (t, b.to_vec())).collect();
    e.clear();
    for (t, b) in kept {
        ext::push(e, t, &b);
    }
}

/// The next id after `last` that is not 0 and not taken.
fn next_id(last: &mut u16, taken: impl Fn(u16) -> bool) -> u16 {
    loop {
        *last = last.wrapping_add(1);
        if *last != 0 && !taken(*last) {
            return *last;
        }
    }
}

impl Server {
    pub fn new(cfg: Config, now: Instant) -> Self {
        let clock_min = f64::from(cfg.time.0) * 60.0 + f64::from(cfg.time.1);
        let limits = Self::traffic_limits_of(&cfg);
        let id_grace = Duration::from_millis(u64::from(cfg.traffic_grace_ms));
        Self {
            cfg,
            players: Vec::new(),
            vehicles: Vec::new(),
            traffic: traffic::Traffic {
                caps: (limits.cars, limits.peds),
                id_grace,
                ..traffic::Traffic::default()
            },
            bans: HashSet::new(),
            lead: None,
            clock_min,
            started: now,
            tick_count: 0,
            last_tick: now,
            next_player_id: 0,
            next_vehicle_id: 0,
            refused: HashMap::new(),
            hello_budget: HashMap::new(),
            hellos: HashMap::new(),
            log: Vec::new(),
            upnp: UpnpState::default(),
            tunnel: TunnelState::default(),
            traffic_log_at: None,
            traffic_log_base: traffic::TrafficStats::default(),
        }
    }

    /// Milliseconds since the server started, as sent in snapshots.
    pub fn server_time(&self, now: Instant) -> u32 {
        now.saturating_duration_since(self.started).as_millis() as u32
    }

    fn second(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.started).as_secs()
    }

    fn info(&self) -> ServerInfo {
        ServerInfo { players: self.players.len().min(255) as u8, max_players: self.cfg.max_players }
    }

    pub fn player(&self, id: u16) -> Option<&Player> {
        self.players.iter().find(|p| p.id == id)
    }

    pub fn vehicle(&self, id: u16) -> Option<&Vehicle> {
        self.vehicles.iter().find(|v| v.id == id)
    }

    /// The lead player: the one picked with `lead`, else whoever joined first.
    pub fn lead_player(&self) -> Option<&Player> {
        self.lead.and_then(|id| self.player(id)).or_else(|| self.players.iter().min_by_key(|p| p.joined))
    }

    /// The world time and weather to hand out now, or None if nobody's world is being set.
    pub fn world(&self) -> Option<((u8, u8), i32)> {
        match self.cfg.world {
            WorldMode::Off => None,
            WorldMode::Fixed => {
                let m = self.clock_min.rem_euclid(1440.0) as u32;
                Some((((m / 60) as u8, (m % 60) as u8), self.cfg.weather))
            }
            WorldMode::Lead => {
                let w = self.lead_player()?.world?;
                Some(((w.hour, w.minute), w.weather))
            }
        }
    }

    /// The world for one player's snapshots: never the lead player's own world back to them.
    fn world_for(&self, player_id: u16) -> Option<World> {
        let ((hour, minute), weather) = self.world()?;
        if self.cfg.world == WorldMode::Lead && self.lead_player().map(|p| p.id) == Some(player_id) {
            return None;
        }
        Some(World { hour, minute, weather })
    }

    /// What this server offers in `WELCOME`: whether it passes player states on at once, and at
    /// what rate players should send them.
    pub fn player_offer(&self) -> (u8, u8) {
        if self.cfg.player_updates { (caps::PLAYER_UPDATES, self.cfg.player_rate.clamp(1, MAX_PLAYER_RATE)) } else { (0, TICK_RATE) }
    }

    /// The capability bits of this server's `WELCOME`: [`Server::player_offer`]'s, and kill /
    /// wreck events when they are on.
    pub fn welcome_caps(&self) -> u8 {
        self.player_offer().0 | if self.cfg.life_events { caps::LIFE_EVENTS } else { 0 }
    }

    fn welcome(&self, i: usize, now: Instant) -> Vec<u8> {
        let p = &self.players[i];
        let (_, player_rate) = self.player_offer();
        let caps = self.welcome_caps();
        Packet::Welcome(Welcome {
            nonce: p.nonce,
            session: p.session,
            player_id: p.id,
            tick_rate: TICK_RATE,
            server_time: self.server_time(now),
            info: self.info(),
            stream_radius: self.cfg.stream_radius,
            server_name: self.cfg.name.clone(),
            caps,
            player_rate,
        })
        .encode()
    }

    fn remove_player(&mut self, idx: usize, why: &str) {
        let p = self.players.remove(idx);
        if self.lead == Some(p.id) {
            self.lead = None;
        }
        // Their cars get a new controller on the next tick.
        for v in &mut self.vehicles {
            if v.driver == p.id {
                v.driver = 0;
            }
            if v.owner == p.id {
                v.owner = 0;
            }
        }
        self.log.push(format!("{} left ({why}). {} playing.", p.name, self.players.len()));
    }

    /// Handles one datagram from `src`; returns what to send.
    pub fn on_datagram(&mut self, src: SocketAddr, buf: &[u8], now: Instant) -> Vec<Datagram> {
        let pkt = match Packet::decode(buf) {
            Ok(p) => p,
            Err(DecodeError::Version(v)) => return self.refuse_version(src, buf, v, now),
            Err(_) => return Vec::new(),
        };
        match pkt {
            Packet::Hello(h) => self.on_hello(src, h, now),
            Packet::State(s) => match self.session(src, s.session, now) {
                Some(i) => self.on_state(i, s, now),
                None => Vec::new(),
            },
            Packet::VehicleState(v) => match self.session(src, v.session, now) {
                Some(i) => self.on_vehicle_state(i, v, now),
                None => Vec::new(),
            },
            Packet::TrafficHits(h) => match self.session(src, h.session, now) {
                Some(i) => self.on_traffic_hits(i, h, now),
                None => Vec::new(),
            },
            Packet::Life(l) => match self.session(src, l.session, now) {
                Some(i) => self.on_life(i, l, now),
                None => Vec::new(),
            },
            Packet::TrafficReport(t) => {
                if let Some(i) = self.session(src, t.session, now) {
                    self.on_traffic_report(i, t, now);
                }
                Vec::new()
            }
            Packet::DispatchReport(t) => {
                if let Some(i) = self.session(src, t.session, now) {
                    self.on_dispatch_report(i, t, now);
                }
                Vec::new()
            }
            Packet::Bye { session } => {
                if let Some(i) = self.session(src, session, now) {
                    self.remove_player(i, "quit");
                }
                Vec::new()
            }
            // Server packets: not for us.
            _ => Vec::new(),
        }
    }

    /// Counts a current-version `HELLO`; says once when one address keeps resending the same join
    /// (our WELCOMEs are not reaching it).
    fn note_hello(&mut self, src: SocketAddr, h: &Hello, now: Instant) {
        let e = self.hellos.entry(src).or_insert_with(|| (now, String::new(), h.nonce, 0, false));
        if e.2 != h.nonce {
            *e = (now, String::new(), h.nonce, 0, false);
        }
        e.0 = now;
        e.1 = clean_name(&h.name);
        e.3 += 1;
        if e.3 == 4 && !e.4 {
            e.4 = true;
            let name = e.1.clone();
            self.log.push(format!(
                "{name} ({src}) keeps asking to join (4 tries): the server's answers aren't reaching it. \
                 Check the UDP port forward / UPnP on this router and the firewall on both PCs (allow gottwoapples-server.exe and larp.exe)."
            ));
        }
    }

    /// Answers a packet of another protocol version, at most once a second per address: a v1
    /// player gets a v1 `BYE` (old builds show it as a disconnect), anyone else a v2 `KICK`, whose
    /// version byte tells them which version this server runs.
    fn refuse_version(&mut self, src: SocketAddr, buf: &[u8], version: u8, now: Instant) -> Vec<Datagram> {
        // A current trainer sends a v1 HELLO after 3 unanswered HELLOs, to find out whether the
        // server is a v1 one: from an address that just sent current HELLOs it is that probe,
        // not an old trainer, and the real trouble is that our answers don't reach it.
        if version == v1::PROTO_VER
            && let Some(h) = self.hellos.get_mut(&src)
            && now.saturating_duration_since(h.0) < Duration::from_secs(15)
        {
            if !h.4 {
                h.4 = true;
                let name = h.1.clone();
                self.log.push(format!(
                    "{name} ({src}) has the current trainer but isn't getting the server's answers: it keeps asking to join. \
                     Check the UDP port forward / UPnP on this router and the firewall on both PCs (allow gottwoapples-server.exe and larp.exe)."
                ));
            }
            return Vec::new();
        }
        let reply = if version == v1::PROTO_VER {
            match v1::CoopPacket::decode(buf) {
                Some(old) if v1::is_player_join_or_state(&old) => v1::server_bye(&self.cfg.name, DisconnectReason::VersionMismatch).encode(),
                _ => return Vec::new(),
            }
        } else {
            Packet::Kick(DisconnectReason::VersionMismatch).encode()
        };
        let first_seen = match self.refused.get(&src) {
            Some(&(last, _)) if now.duration_since(last) < REFUSAL_EVERY => return Vec::new(),
            Some(&(last, first)) if now.duration_since(last) < Duration::from_secs(60) => first,
            _ => {
                let newer = if version > COOP_PROTO_VER { "a newer" } else { "an older" };
                self.log.push(format!("{src} tried to join with {newer} GotTwoApples (co-op v{version}; this server runs v{COOP_PROTO_VER}): turned away."));
                now
            }
        };
        self.refused.insert(src, (now, first_seen));
        vec![(src, reply)]
    }

    fn on_hello(&mut self, src: SocketAddr, h: Hello, now: Instant) -> Vec<Datagram> {
        if h.nonce == 0 {
            return Vec::new();
        }
        self.note_hello(src, &h, now);
        let second = self.second(now);
        if !self.hello_budget.entry(src.ip()).or_default().take(second, HELLOS_PER_SECOND_PER_IP) {
            return Vec::new();
        }
        if self.bans.contains(&src.ip()) {
            return vec![(src, Packet::Kick(DisconnectReason::Banned).encode())];
        }
        // A resend (the WELCOME was lost): the same session again.
        if let Some(i) = self.players.iter().position(|p| p.addr == src && p.nonce == h.nonce) {
            return vec![(src, self.welcome(i, now))];
        }
        // The same address with a new nonce: the player restarted and rejoined.
        if let Some(old) = self.players.iter().position(|p| p.addr == src) {
            self.remove_player(old, "rejoined");
        }
        if self.players.len() >= usize::from(self.cfg.max_players) {
            return vec![(src, Packet::Kick(DisconnectReason::ServerFull).encode())];
        }
        let id = {
            let players = &self.players;
            next_id(&mut self.next_player_id, |id| players.iter().any(|p| p.id == id))
        };
        let session = loop {
            let s = random_u32();
            if !self.players.iter().any(|p| p.session == s) {
                break s;
            }
        };
        let name = clean_name(&h.name);
        self.players.push(Player {
            id,
            session,
            nonce: h.nonce,
            name: name.clone(),
            addr: src,
            joined: now,
            last_rx: now,
            seq: None,
            updates: h.caps & caps::PLAYER_UPDATES != 0,
            life: h.caps & caps::LIFE_EVENTS != 0,
            life_budget: Budget::default(),
            life_passed: 0,
            life_dropped: 0,
            last_update_out: None,
            state: None,
            world: None,
            ext: Vec::new(),
            packets: 1,
            driving: 0,
            local_vehicles: HashMap::new(),
            budget: Budget::default(),
            vehicle_budget: Budget::default(),
            report_budget: Budget::default(),
            hit_budget: Budget::default(),
            traffic: traffic::PlayerTraffic::default(),
        });
        self.log.push(format!("{name} joined from {src}. {} playing.", self.players.len()));
        vec![(src, self.welcome(self.players.len() - 1, now))]
    }

    /// The player a packet with `session` from `src` belongs to.
    fn session(&mut self, src: SocketAddr, session: u32, now: Instant) -> Option<usize> {
        let i = self.players.iter().position(|p| p.session == session)?;
        let p = &mut self.players[i];
        if p.addr != src {
            // Someone else using the session while the player is still talking: ignore them.
            if now.duration_since(p.last_rx) < ADDRESS_MOVE_AFTER {
                return None;
            }
            self.log.push(format!("{} is now at {src}.", p.name));
            p.addr = src;
        }
        p.last_rx = now;
        p.packets += 1;
        Some(i)
    }

    /// Takes a player's `STATE`; returns the `PLAYER_UPDATE`s that pass it on at once.
    fn on_state(&mut self, i: usize, s: StateMsg, now: Instant) -> Vec<Datagram> {
        let second = self.second(now);
        let p = &mut self.players[i];
        if !p.budget.take(second, STATES_PER_SECOND) {
            return Vec::new();
        }
        // Late or repeated: a newer one already arrived.
        if p.seq.is_some_and(|last| !seq_newer(s.seq, last)) {
            return Vec::new();
        }
        let state = self.check_seat(i, s.state, now);
        let p = &mut self.players[i];
        p.seq = Some(s.seq);
        p.state = Some(state);
        p.world = Some(s.world);
        if let Some(cap) = ext::find(&s.ext, ext::TAG_TRAFFIC) {
            p.traffic.capable = true;
            p.traffic.sharing = gottwoapples_coop_proto::traffic::read_capability(cap);
            p.traffic.round2 = gottwoapples_coop_proto::traffic::read_round2(cap);
            p.traffic.police = p.traffic.round2 && gottwoapples_coop_proto::traffic::read_police(cap);
        }
        let relayed = ext::without(ext::fit(&s.ext, MAX_EXT), ext::TAG_TRAFFIC);
        ext::merge(&mut p.ext, &relayed);
        self.update_driver(i, now);
        self.pass_state_on(i, relayed, now)
    }

    /// Player `i`'s state just accepted, as a `PLAYER_UPDATE` to every other player within the
    /// stream radius whose build asked for them (none when `player_updates` is off). States closer
    /// together than half the asked interval are not passed on: the next one, or the snapshot,
    /// carries them.
    fn pass_state_on(&mut self, i: usize, ext: Vec<u8>, now: Instant) -> Vec<Datagram> {
        if !self.cfg.player_updates {
            return Vec::new();
        }
        let p = &self.players[i];
        let (Some(state), Some(seq)) = (p.state, p.seq) else { return Vec::new() };
        let gap = Duration::from_millis(500 / u64::from(self.cfg.player_rate.clamp(1, MAX_PLAYER_RATE)));
        if p.last_update_out.is_some_and(|t| now.saturating_duration_since(t) < gap) {
            return Vec::new();
        }
        let r2 = f32::from(self.cfg.stream_radius).powi(2);
        let to: Vec<SocketAddr> = self
            .players
            .iter()
            .filter(|o| o.id != p.id && o.updates && o.pos().is_some_and(|vp| dist2(vp, state.pos) <= r2))
            .map(|o| o.addr)
            .collect();
        if to.is_empty() {
            return Vec::new();
        }
        let bytes = Packet::PlayerUpdate(PlayerUpdate { server_time: self.server_time(now), id: p.id, seq, state, ext }).encode();
        self.players[i].last_update_out = Some(now);
        to.into_iter().map(|a| (a, bytes.clone())).collect()
    }

    /// The state to keep: as reported, or on foot when the seat it claims cannot be had.
    fn check_seat(&self, i: usize, state: PlayerState, now: Instant) -> PlayerState {
        if !state.in_vehicle() || state.vehicle_id == 0 {
            return state;
        }
        let me = self.players[i].id;
        let Some(v) = self.vehicle(state.vehicle_id) else { return state.on_foot() };
        if state.seat > MAX_SEAT {
            return state.on_foot();
        }
        if state.seat == 0 && v.driver != 0 && v.driver != me && self.player(v.driver).is_some() {
            return state.on_foot();
        }
        if state.seat == 0
            && v.driver == 0
            && let Some((left, at)) = v.left_by
            && left != me
            && now.duration_since(at) < DRIVER_SEAT_HOLD
            && self.player(left).is_some()
        {
            return state.on_foot();
        }
        // The driver keeps the wheel whatever anyone else's last state says (a passenger's claim
        // that got through while the seat was free must not put the driver on foot).
        if state.seat == 0 && v.driver == me {
            return state;
        }
        let taken = self.players.iter().any(|o| {
            o.id != me && o.state.is_some_and(|s| s.in_vehicle() && s.vehicle_id == state.vehicle_id && s.seat == state.seat)
        });
        if taken { state.on_foot() } else { state }
    }

    /// Seat 0 is the driver's: the first to claim a free one gets it, and with it the car.
    fn update_driver(&mut self, i: usize, now: Instant) {
        let me = self.players[i].id;
        let driving = self.players[i].state.filter(PlayerState::is_driving).map_or(0, |s| s.vehicle_id);
        let before = self.players[i].driving;
        if before != 0
            && before != driving
            && let Some(v) = self.vehicles.iter_mut().find(|v| v.id == before)
            && v.driver == me
        {
            v.driver = 0;
            v.left_by = Some((me, now));
        }
        if driving != 0
            && let Some(v) = self.vehicles.iter_mut().find(|v| v.id == driving)
        {
            v.driver = me;
            set_controller(v, me);
        }
        self.players[i].driving = driving;
    }

    fn on_vehicle_state(&mut self, i: usize, m: VehicleMsg, now: Instant) -> Vec<Datagram> {
        let second = self.second(now);
        let (me, addr) = (self.players[i].id, self.players[i].addr);
        if !self.players[i].vehicle_budget.take(second, VEHICLE_STATES_PER_SECOND) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let vehicle_id = if m.vehicle_id == 0 {
            if m.local_id == 0 {
                return out;
            }
            match self.register(i, &m, now) {
                Some(id) => {
                    // Answered every time, so a lost answer is fixed by the next packet.
                    out.push((addr, Packet::VehicleAssign { local_id: m.local_id, vehicle_id: id }.encode()));
                    id
                }
                None => return out,
            }
        } else {
            m.vehicle_id
        };
        let Some(v) = self.vehicles.iter_mut().find(|v| v.id == vehicle_id) else { return out };
        // Only the controller reports a car, and a car never changes model.
        if v.controller != me || v.state.model != m.state.model {
            return out;
        }
        if v.seq.is_some_and(|last| !seq_newer(m.seq, last)) {
            return out;
        }
        v.seq = Some(m.seq);
        v.state = m.state;
        ext::merge(&mut v.ext, &ext::without(ext::fit(&m.ext, MAX_EXT), ext::TAG_TRAFFIC_LINK));
        out
    }

    /// The vehicle id for a car player `i` registers with local id `m.local_id` (None when they
    /// have registered as many as they may).
    fn register(&mut self, i: usize, m: &VehicleMsg, now: Instant) -> Option<u16> {
        let me = self.players[i].id;
        if let Some(&known) = self.players[i].local_vehicles.get(&m.local_id) {
            match self.vehicles.iter().position(|v| v.id == known && v.owner == me) {
                Some(vi) if self.vehicles[vi].state.model == m.state.model => return Some(known),
                // The local id is another car now: the old one is gone from their game, unless
                // someone else has it.
                Some(vi) => {
                    let old = &mut self.vehicles[vi];
                    if (old.controller == me || old.controller == 0) && (old.driver == 0 || old.driver == me) {
                        self.vehicles.remove(vi);
                    } else {
                        old.owner = 0;
                    }
                }
                None => {}
            }
            self.players[i].local_vehicles.remove(&m.local_id);
        }
        if self.vehicles.iter().filter(|v| v.owner == me).count() >= MAX_VEHICLES_PER_PLAYER {
            return None;
        }
        // A traffic car the player got into keeps its id (and leaves the traffic).
        let link = ext::find(&m.ext, ext::TAG_TRAFFIC_LINK).and_then(TrafficLink::from_bytes);
        let group_owner = self.players[i].traffic.owner;
        let taken = link.and_then(|l| self.traffic.take_car(me, group_owner, l, now));
        let id = match taken {
            Some(id) if !self.vehicles.iter().any(|v| v.id == id) => {
                self.log.push(format!("{} took traffic car {id}.", self.players[i].name));
                id
            }
            _ => self.alloc_id(),
        };
        self.vehicles.push(Vehicle {
            id,
            state: m.state,
            ext: Vec::new(),
            owner: me,
            local_id: m.local_id,
            controller: me,
            driver: 0,
            seq: None,
            last_near: now,
            left_by: None,
        });
        self.players[i].local_vehicles.insert(m.local_id, id);
        Some(id)
    }

    /// A fresh id for a car or a traffic entity (one id space, so a traffic car a player takes
    /// keeps its id).
    fn alloc_id(&mut self) -> u16 {
        let (vehicles, traffic) = (&self.vehicles, &self.traffic);
        next_id(&mut self.next_vehicle_id, |id| vehicles.iter().any(|v| v.id == id) || traffic.has(id))
    }

    /// The round 2 traffic limits of these settings.
    fn traffic_limits_of(cfg: &Config) -> traffic::Limits {
        traffic::Limits::new(
            usize::from(cfg.traffic_cars),
            usize::from(cfg.traffic_peds),
            cfg.traffic_hz,
            cfg.traffic_update_hz,
            cfg.traffic_kbps,
        )
    }

    /// An owner's traffic report: kept, and passed on to its followers by [`Server::tick`]. A
    /// whole list, or a set once all its parts are in, says what exists; an update or a part
    /// moves what it carries.
    fn on_traffic_report(&mut self, i: usize, t: TrafficReport, now: Instant) {
        let second = self.second(now);
        let me = self.players[i].id;
        let p = &mut self.players[i];
        // Only the owner of a group reports (a late report from before a change is dropped).
        if p.traffic.role != RoleKind::Owner || !p.report_budget.take(second, traffic::REPORTS_PER_SECOND) {
            return;
        }
        let pt = &mut p.traffic;
        let mut whole = None;
        let mut partial = None;
        let mut part_only = None;
        match t.kind {
            ListKind::Whole => {
                if pt.report_seq.is_some_and(|last| !seq_newer(t.seq, last)) {
                    return;
                }
                pt.report_seq = Some(t.seq);
                whole = Some((t.cars, t.peds));
            }
            ListKind::Partial => {
                // Track partial seqs separately from set seqs so a Partial update arriving
                // mid-set never invalidates in-flight Part packets of the preceding set, while
                // still dropping partials older than the latest set or latest partial.
                if pt.report_partial_seq.is_some_and(|last| !seq_newer(t.seq, last))
                    || pt.report_seq.is_some_and(|last| !seq_newer(t.seq, last))
                {
                    return;
                }
                pt.report_partial_seq = Some(t.seq);
                partial = Some((t.cars, t.peds));
            }
            ListKind::Part { part, parts } => {
                // Parts of one set share its seq: an older set's parts are dropped, unaffected
                // by Partial updates that arrived meanwhile.
                let set_newer = pt.report_seq.is_none_or(|last| seq_newer(t.seq, last));
                if !set_newer && pt.report_seq != Some(t.seq) {
                    return;
                }
                pt.report_seq = Some(t.seq);
                let part_cars = t.cars.clone();
                let part_peds = t.peds.clone();
                whole = pt.asm.add(t.seq, part, parts, t.cars, t.peds);
                if whole.is_none() {
                    part_only = Some((part_cars, part_peds));
                }
            }
        }
        let (vehicles, next) = (&self.vehicles, &mut self.next_vehicle_id);
        let mut alloc = |tr: &traffic::Traffic| next_id(next, |id| vehicles.iter().any(|v| v.id == id) || tr.has(id));
        let mut updated = false;
        if let Some((cars, peds)) = &whole {
            self.traffic.take_report(me, cars, peds.as_deref(), now, &mut alloc);
            updated = true;
        } else if let Some((cars, peds)) = &partial {
            self.traffic.upsert(me, cars, peds.as_deref(), now, &mut alloc);
            updated = true;
        } else if let Some((cars, peds)) = &part_only {
            updated = self.traffic.update_existing(me, cars, peds.as_deref(), now) > 0;
        }
        let pt = &mut self.players[i].traffic;
        if updated {
            pt.cars_fresh = true;
            pt.moved_fresh = true;
        }
        if let Some((_, peds)) = &whole {
            pt.set_fresh = true;
            pt.whole_in = true;
            pt.peds_fresh |= peds.is_some();
        }
    }

    /// A follower's hits on copies of its owner's traffic: passed on to the owner (with the
    /// owner's keys and the follower as the attacker) when that owner knows round 2, the copy is
    /// its owner's and near the follower. Police: anyone's hits on copies of another player's
    /// dispatched units go to that player the same way.
    fn on_traffic_hits(&mut self, i: usize, h: TrafficHits, now: Instant) -> Vec<Datagram> {
        let second = self.second(now);
        let p = &mut self.players[i];
        let (me, owner, at) = (p.id, p.traffic.owner, p.pos());
        let follower = p.traffic.role == RoleKind::Follower;
        let mut out = Vec::new();
        // (player to tell, whether it is a dispatch hit, the hit with their key)
        let mut passed: Vec<(u16, bool, gottwoapples_coop_proto::TrafficHit)> = Vec::new();
        let mut dropped = 0u64;
        let near = |pos: [f32; 3]| at.is_some_and(|at| dist2(pos, at).sqrt() <= traffic::HIT_RANGE_M);
        for hit in h.hits {
            if !p.hit_budget.take(second, traffic::HITS_PER_SECOND) {
                dropped += 1;
                continue;
            }
            if let Some((key, pos)) = self.traffic.target(owner, hit.id, hit.car).filter(|_| follower) {
                if near(pos) {
                    passed.push((owner, false, gottwoapples_coop_proto::TrafficHit { id: key, attacker: me, ..hit }));
                    continue;
                }
            } else if let Some((to, key, pos)) = self.traffic.dispatch_target(hit.id, hit.car) {
                if to != me && near(pos) {
                    passed.push((to, true, gottwoapples_coop_proto::TrafficHit { id: key, attacker: me, ..hit }));
                    continue;
                }
            }
            dropped += 1;
        }
        let mut sent = 0u64;
        let mut tos: Vec<u16> = passed.iter().map(|(to, _, _)| *to).collect();
        tos.sort_unstable();
        tos.dedup();
        for to in tos {
            let hits: Vec<_> = passed.iter().filter(|(t, _, _)| *t == to).map(|(_, _, h)| *h).collect();
            let dispatch = passed.iter().any(|(t, d, _)| *t == to && *d);
            let ok = |o: &Player| o.id == to && if dispatch { o.traffic.police } else { o.traffic.round2 && o.traffic.role == RoleKind::Owner };
            if let Some(o) = self.players.iter().find(|o| ok(o)) {
                sent += hits.len() as u64;
                out.push((o.addr, Packet::TrafficHits(TrafficHits { session: 0, hits }).encode()));
            } else {
                dropped += hits.len() as u64;
            }
        }
        let p = &mut self.players[i];
        p.traffic.hits_dropped += dropped;
        p.traffic.hits_passed += sent;
        out
    }

    /// A player's kill / wreck events: each passed on (stamped with their id) to every other
    /// player who asked for them and is within [`LIFE_RANGE_M`] of it. Events further than that
    /// from the sender, or over [`LIFE_EVENTS_PER_SECOND`], are left out; nothing goes when the
    /// server has them off.
    fn on_life(&mut self, i: usize, l: LifeEvents, now: Instant) -> Vec<Datagram> {
        let second = self.second(now);
        let r2 = LIFE_RANGE_M * LIFE_RANGE_M;
        let on = self.cfg.life_events;
        let p = &mut self.players[i];
        let (me, at) = (p.id, p.pos());
        let mut keep = Vec::new();
        for e in l.events {
            let near_me = at.is_some_and(|a| dist2(a, e.pos) <= r2);
            if on && p.life_budget.take(second, LIFE_EVENTS_PER_SECOND) && near_me {
                keep.push(e);
            } else {
                p.life_dropped += 1;
            }
        }
        if keep.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut passed = 0u64;
        for o in self.players.iter().filter(|o| o.id != me && o.life) {
            let Some(op) = o.pos() else { continue };
            let events: Vec<_> = keep.iter().filter(|e| dist2(op, e.pos) <= r2).copied().collect();
            if !events.is_empty() {
                passed += events.len() as u64;
                out.push((o.addr, Packet::Life(LifeEvents { session: 0, from: me, events }).encode()));
            }
        }
        self.players[i].life_passed += passed;
        out
    }

    /// Police: a player's own dispatched units, in sets of parts: kept, and passed on to the
    /// sharing police clients near that player by [`Server::tick`]. Any role may report them.
    fn on_dispatch_report(&mut self, i: usize, t: TrafficReport, now: Instant) {
        let second = self.second(now);
        let me = self.players[i].id;
        let p = &mut self.players[i];
        let pt = &p.traffic;
        if !(pt.capable && pt.sharing && pt.police) || !p.report_budget.take(second, traffic::REPORTS_PER_SECOND) {
            return;
        }
        let ListKind::Part { part, parts } = t.kind else { return };
        let pt = &mut p.traffic;
        if pt.dispatch_seq.is_some_and(|last| last != t.seq && !seq_newer(t.seq, last)) {
            return;
        }
        pt.dispatch_seq = Some(t.seq);
        let Some((cars, peds)) = pt.dispatch_asm.add(t.seq, part, parts, t.cars, t.peds) else { return };
        pt.dispatch_fresh = true;
        let (vehicles, next) = (&self.vehicles, &mut self.next_vehicle_id);
        let mut alloc = |tr: &traffic::Traffic| next_id(next, |id| vehicles.iter().any(|v| v.id == id) || tr.has(id));
        self.traffic.take_dispatch(me, &cars, &peds.unwrap_or_default(), now, &mut alloc);
    }

    /// Regroups the sharing players, sends roles that changed (and all of them twice a second),
    /// passes owners' traffic on to their followers, and forgets traffic nobody owns.
    fn step_traffic(&mut self, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        let started = self.started;
        let ms = |t: Instant| t.saturating_duration_since(started).as_millis() as u64;
        // Where each sharing player's current area started.
        for p in &mut self.players {
            let Some(pos) = p.pos().filter(|_| p.traffic.capable && p.traffic.sharing) else {
                p.traffic.anchor = None;
                continue;
            };
            match p.traffic.anchor {
                Some((a, _)) if dist2(a, pos).sqrt() <= gottwoapples_coop_proto::traffic::ENTER_M => {}
                _ => p.traffic.anchor = Some((pos, now)),
            }
        }
        let slots: Vec<traffic::Slot> = self
            .players
            .iter()
            .filter_map(|p| {
                let (_, since) = p.traffic.anchor?;
                Some(traffic::Slot { id: p.id, pos: p.pos()?, since: ms(since), owner: p.traffic.owner })
            })
            .collect();
        let owners = traffic::regroup(&slots);
        let mut log = Vec::new();
        for p in &mut self.players {
            let t = &mut p.traffic;
            let before = (t.role, t.owner);
            match slots.iter().position(|s| s.id == p.id) {
                Some(k) => {
                    t.owner = owners[k];
                    t.members = slots.iter().zip(&owners).filter(|(s, o)| **o == t.owner && s.id != p.id).map(|(s, _)| s.id).collect();
                    t.role = if t.owner != p.id {
                        RoleKind::Follower
                    } else if t.members.is_empty() {
                        RoleKind::Solo
                    } else {
                        RoleKind::Owner
                    };
                }
                None => {
                    t.owner = 0;
                    t.members.clear();
                    t.role = RoleKind::Solo;
                }
            }
            if (t.role, t.owner) != before {
                if t.role == RoleKind::Owner {
                    // A new owner's reports start a new run of seqs.
                    t.report_seq = None;
                    t.report_partial_seq = None;
                    t.asm = Default::default();
                    t.whole_in = false;
                }
                if before.0 != RoleKind::Solo || t.role != RoleKind::Solo {
                    let what = match t.role {
                        RoleKind::Solo => "keeps its own traffic".to_owned(),
                        RoleKind::Owner => format!("owns the traffic of {} more", t.members.len()),
                        RoleKind::Follower => format!("shows the traffic of player {}", t.owner),
                    };
                    log.push(format!("Traffic: {} {what}.", p.name));
                }
            }
        }
        self.log.extend(log);
        // Roles: on change, and twice a second (with live server traffic stats).
        let limits = Self::traffic_limits_of(&self.cfg);
        let cap_cars = limits.cars.min(usize::from(u16::MAX)) as u16;
        let cap_peds = limits.peds.min(usize::from(u16::MAX)) as u16;
        let budget_kbps = self.cfg.traffic_kbps.clamp(4, 1000).min(u32::from(u16::MAX)) as u16;
        let to_u32 = |v: u64| v.min(u64::from(u32::MAX)) as u32;
        let stats = self.traffic.stats;
        let mut owner_budget_drops: HashMap<u16, u64> = HashMap::new();
        for f in &self.players {
            if f.traffic.role == RoleKind::Follower && f.traffic.owner != 0 {
                let drops = f.traffic.dropped_sets.saturating_add(f.traffic.dropped_updates).saturating_add(f.traffic.dispatch_dropped);
                *owner_budget_drops.entry(f.traffic.owner).or_insert(0) += drops;
            }
        }
        for p in &mut self.players {
            if !p.traffic.capable {
                continue;
            }
            let group_owner = if p.traffic.owner != 0 { p.traffic.owner } else { p.id };
            let (mut live_cars, mut live_peds) = (0u16, 0u16);
            if p.traffic.role != RoleKind::Solo {
                for e in &self.traffic.ents {
                    if e.owner == group_owner && !e.dispatched {
                        if e.body.is_car() {
                            live_cars = live_cars.saturating_add(1);
                        } else {
                            live_peds = live_peds.saturating_add(1);
                        }
                    }
                }
            }
            let dormant = if p.traffic.role != RoleKind::Solo {
                self.traffic.dormant_count(group_owner).min(usize::from(u16::MAX)) as u16
            } else {
                0
            };
            let budget_drops = match p.traffic.role {
                RoleKind::Follower => p
                    .traffic
                    .dropped_sets
                    .saturating_add(p.traffic.dropped_updates)
                    .saturating_add(p.traffic.dispatch_dropped),
                RoleKind::Owner => owner_budget_drops.get(&p.id).copied().unwrap_or(0),
                RoleKind::Solo => 0,
            };
            let role = TrafficRole {
                role: p.traffic.role,
                owner: p.traffic.owner,
                members: p.traffic.members.clone(),
                taken: if p.traffic.role == RoleKind::Owner { self.traffic.taken_from(p.id) } else { Vec::new() },
                round2: true,
                police: true,
                server_stats: Some(TrafficServerStats {
                    cap_cars,
                    cap_peds,
                    budget_kbps,
                    live_cars,
                    live_peds,
                    dormant,
                    grace_rescues: to_u32(stats.grace_rescues),
                    evictions: to_u32(stats.evictions),
                    cap_drops: to_u32(stats.cap_drops),
                    budget_drops: to_u32(budget_drops),
                }),
            };
            let due = match &p.traffic.sent {
                Some((last, at)) => !last.same_assignment(&role) || now.saturating_duration_since(*at) >= traffic::ROLE_EVERY,
                None => true,
            };
            if due {
                out.push((p.addr, Packet::TrafficRole(role.clone()).encode()));
                p.traffic.sent = Some((role, now));
            }
        }
        // Owners' traffic to their followers, and everyone's dispatched units to those near.
        out.extend(self.pass_traffic_on(now));
        out.extend(self.pass_dispatch_on(now));
        let owning: HashSet<u16> = self.players.iter().filter(|p| p.traffic.role == RoleKind::Owner).map(|p| p.id).collect();
        self.traffic.expire(now, |o| owning.contains(&o));
        self.log_traffic_stats(now);
        out
    }

    /// Periodic 30 s server log of traffic health (id allocs, evictions, grace rescues, cap drops,
    /// and per-follower bytes/drops) while any group is actively sharing traffic.
    fn log_traffic_stats(&mut self, now: Instant) {
        let active = self.players.iter().any(|p| p.traffic.role != RoleKind::Solo);
        if !active {
            self.traffic_log_at = None;
            return;
        }
        let snapshot_players = |players: &mut [Player]| {
            for p in players {
                p.traffic.log_sent_bytes = p.traffic.sent_bytes;
                p.traffic.log_dropped_sets = p.traffic.dropped_sets;
                p.traffic.log_dropped_updates = p.traffic.dropped_updates;
                p.traffic.log_dispatch_dropped = p.traffic.dispatch_dropped;
            }
        };
        let Some(at) = self.traffic_log_at else {
            self.traffic_log_at = Some(now);
            self.traffic_log_base = self.traffic.stats;
            snapshot_players(&mut self.players);
            return;
        };
        let elapsed = now.saturating_duration_since(at);
        if elapsed < traffic::TRAFFIC_STATS_EVERY {
            return;
        }
        let s = self.traffic.stats;
        let b = self.traffic_log_base;
        let live = self.traffic.ents.iter().filter(|e| !e.dispatched).count();
        let dormant = self.traffic.dormant.len();
        let followers: Vec<String> = self
            .players
            .iter()
            .filter(|p| p.traffic.role == RoleKind::Follower)
            .map(|p| {
                let t = &p.traffic;
                let kb = t.sent_bytes.saturating_sub(t.log_sent_bytes) / 1000;
                let ds = t.dropped_sets.saturating_sub(t.log_dropped_sets);
                let du = t.dropped_updates.saturating_sub(t.log_dropped_updates);
                let dd = t.dispatch_dropped.saturating_sub(t.log_dispatch_dropped);
                format!("{} {} KB (drop {} sets / {} upd / {} disp)", p.name, kb, ds, du, dd)
            })
            .collect();
        let f_part = if followers.is_empty() { String::new() } else { format!("; followers: {}", followers.join(", ")) };
        self.log.push(format!(
            "Traffic stats ({:.0}s): {live} live, {dormant} in grace; +{} ids, +{} evicted, +{} rescued, +{} expired, +{} cap-dropped{f_part}",
            elapsed.as_secs_f64(),
            s.id_allocs.saturating_sub(b.id_allocs),
            s.evictions.saturating_sub(b.evictions),
            s.grace_rescues.saturating_sub(b.grace_rescues),
            s.grace_expired.saturating_sub(b.grace_expired),
            s.cap_drops.saturating_sub(b.cap_drops),
        ));
        self.traffic_log_at = Some(now);
        self.traffic_log_base = s;
        snapshot_players(&mut self.players);
    }

    /// Owners' traffic to their followers. Builds before round 2 get a whole list of the 16 cars
    /// nearest to them 10 times a second, with the 12 nearest pedestrians every other time. Round
    /// 2 followers get whole sets (every car and pedestrian up to the caps, nearest to them
    /// first) when the owner's set is new, and in between updates of the cars near them that
    /// moved, all within their byte budget (updates go only with a set's worth left over).
    fn pass_traffic_on(&mut self, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        let server_time = self.server_time(now);
        let limits = Self::traffic_limits_of(&self.cfg);
        let since = |last: Option<Instant>, every: Duration| last.is_none_or(|t| now.saturating_duration_since(t) >= every);
        for oi in 0..self.players.len() {
            let o = &self.players[oi];
            if o.traffic.role != RoleKind::Owner {
                continue;
            }
            let owner = o.id;
            let ot = &o.traffic;
            // Round 1: every report has the car list; pedestrians ride along with every other one.
            // Not before the owner's first whole list or set (see `whole_in`).
            let cars1 = ot.whole_in && ot.cars_fresh && since(ot.last_cars, traffic::CARS_EVERY);
            let peds1 = cars1 && ot.peds_fresh && since(ot.last_peds, traffic::PEDS_EVERY);
            // Round 2: a set when there is a new one, else an update of what moved.
            let set = ot.set_fresh && since(ot.last_set, limits.set_every);
            let update = !set && ot.moved_fresh && since(ot.last_pass, limits.update_every);
            let (seq1, pass_rev, rev) = (ot.report_seq.unwrap_or(0), ot.pass_rev, self.traffic.rev);
            let out_seq = ot.out_seq.wrapping_add(1);
            let mut sent2 = false;
            for fi in 0..self.players.len() {
                let f = &self.players[fi];
                if f.traffic.role != RoleKind::Follower || f.traffic.owner != owner || !f.traffic.capable {
                    continue;
                }
                let Some(at) = f.pos() else { continue };
                if !f.traffic.round2 {
                    if cars1 {
                        let (mut cars, peds) = self.traffic.lists_for(owner, at, peds1, gottwoapples_coop_proto::traffic::MAX_CARS, gottwoapples_coop_proto::traffic::MAX_PEDS);
                        traffic::strip_looks(&mut cars);
                        let msg = TrafficMsg { server_time, owner, seq: seq1, kind: ListKind::Whole, cars, peds };
                        out.push((f.addr, Packet::Traffic(msg).encode()));
                    }
                    continue;
                }
                let (packets, looks) = if set {
                    let (mut cars, peds) = self.traffic.lists_for(owner, at, true, limits.cars, limits.peds);
                    let looks = Self::looks_for(&f.traffic, &mut cars, now);
                    (TrafficMsg::encode_set(server_time, owner, out_seq, &cars, peds.as_deref()), looks)
                } else if update {
                    let mut cars = self.traffic.near_for(owner, at, limits.near_m, pass_rev, limits.cars);
                    if cars.is_empty() {
                        continue;
                    }
                    // Looks never ride on Partial updates (they travel in sets so updates stay compact).
                    traffic::strip_looks(&mut cars);
                    let (cars, _) = gottwoapples_coop_proto::traffic::split_set(&cars, None, gottwoapples_coop_proto::traffic::MSG_HEAD).swap_remove(0);
                    (vec![Packet::Traffic(TrafficMsg { server_time, owner, seq: out_seq, kind: ListKind::Partial, cars, peds: None }).encode()], Vec::new())
                } else {
                    continue;
                };
                let bytes: usize = packets.iter().map(Vec::len).sum();
                let ft = &mut self.players[fi].traffic;
                // Updates leave room for the next set (and a tenth of a second of the budget).
                let reserve = if set {
                    ft.set_bytes = bytes;
                    0
                } else {
                    ft.set_bytes.max(limits.bytes_per_sec as usize / 10)
                };
                if ft.bytes.take(now, limits.bytes_per_sec, bytes, reserve) {
                    ft.sent_bytes += bytes as u64;
                    ft.looks.note(&looks, now);
                    out.extend(packets.into_iter().map(|b| (self.players[fi].addr, b)));
                    sent2 = true;
                } else if set {
                    ft.dropped_sets += 1;
                } else {
                    ft.dropped_updates += 1;
                }
            }
            let t = &mut self.players[oi].traffic;
            if cars1 {
                t.cars_fresh = false;
                t.last_cars = Some(now);
            }
            if peds1 {
                t.peds_fresh = false;
                t.last_peds = Some(now);
            }
            if set {
                t.set_fresh = false;
                t.last_set = Some(now);
            }
            if set || update {
                t.moved_fresh = false;
                t.last_pass = Some(now);
                t.pass_rev = Some(rev);
            }
            if sent2 {
                t.out_seq = out_seq;
            }
        }
        out
    }

    /// The car looks a player is sent in this list (none for builds that do not know them; else
    /// those it has not had lately): see [`traffic::LookLedger`].
    fn looks_for(t: &traffic::PlayerTraffic, cars: &mut [gottwoapples_coop_proto::TrafficCar], now: Instant) -> Vec<(u16, u32)> {
        if t.police {
            t.looks.gate(cars, now)
        } else {
            traffic::strip_looks(cars);
            Vec::new()
        }
    }

    /// Police: each player's dispatched units, as sets 10 times a second at most while they
    /// change, to every other sharing police client within [`DISPATCH_RANGE_M`] of that player
    /// (nearest units first), within that client's byte budget.
    ///
    /// [`DISPATCH_RANGE_M`]: gottwoapples_coop_proto::traffic::DISPATCH_RANGE_M
    fn pass_dispatch_on(&mut self, now: Instant) -> Vec<Datagram> {
        let mut out = Vec::new();
        let server_time = self.server_time(now);
        let limits = Self::traffic_limits_of(&self.cfg);
        let range = gottwoapples_coop_proto::traffic::DISPATCH_RANGE_M;
        for di in 0..self.players.len() {
            let d = &self.players[di];
            let fresh = d.traffic.dispatch_fresh && d.traffic.last_dispatch.is_none_or(|t| now.saturating_duration_since(t) >= traffic::CARS_EVERY);
            let Some(dpos) = d.pos().filter(|_| fresh) else { continue };
            let (owner, seq) = (d.id, d.traffic.dispatch_out_seq.wrapping_add(1));
            for fi in 0..self.players.len() {
                let f = &self.players[fi];
                let ft = &f.traffic;
                if fi == di || !(ft.capable && ft.sharing && ft.police) {
                    continue;
                }
                let Some(at) = f.pos().filter(|at| dist2(*at, dpos).sqrt() <= range) else { continue };
                let (mut cars, peds) = self.traffic.dispatch_for(owner, at);
                let looks = Self::looks_for(ft, &mut cars, now);
                let packets = TrafficMsg::encode_dispatch_set(server_time, owner, seq, &cars, &peds);
                let bytes: usize = packets.iter().map(Vec::len).sum();
                let ft = &mut self.players[fi].traffic;
                if ft.bytes.take(now, limits.bytes_per_sec, bytes, 0) {
                    ft.sent_bytes += bytes as u64;
                    ft.dispatch_sent += 1;
                    ft.looks.note(&looks, now);
                    out.extend(packets.into_iter().map(|b| (self.players[fi].addr, b)));
                } else {
                    ft.dispatch_dropped += 1;
                }
            }
            let t = &mut self.players[di].traffic;
            t.dispatch_fresh = false;
            t.last_dispatch = Some(now);
            t.dispatch_out_seq = seq;
        }
        out
    }

    /// Decides who simulates each car, and removes cars nobody has been near.
    fn assign_vehicles(&mut self, now: Instant) {
        let r2 = f32::from(self.cfg.stream_radius).powi(2);
        let live: Vec<(u16, [f32; 3])> = self.players.iter().filter_map(|p| Some((p.id, p.pos()?))).collect();
        let connected: HashSet<u16> = self.players.iter().map(|p| p.id).collect();
        self.vehicles.retain_mut(|v| {
            if v.driver != 0 && !connected.contains(&v.driver) {
                v.driver = 0;
            }
            if live.iter().any(|&(_, pos)| dist2(pos, v.state.pos) <= r2) {
                v.last_near = now;
            }
            if now.duration_since(v.last_near) > VEHICLE_IDLE {
                return false;
            }
            if v.driver != 0 {
                set_controller(v, v.driver);
                return true;
            }
            set_controller(v, empty_car_controller(v.controller, v.state.pos, &live));
            true
        });
        let alive: HashSet<u16> = self.vehicles.iter().map(|v| v.id).collect();
        for p in &mut self.players {
            p.local_vehicles.retain(|_, id| alive.contains(id));
        }
    }

    /// What player `vi` gets this tick: the other players and the cars within the stream radius,
    /// and every car they control.
    pub fn snapshot_for(&self, vi: usize, now: Instant) -> Snapshot {
        let viewer = &self.players[vi];
        let r2 = f32::from(self.cfg.stream_radius).powi(2);
        let near = |pos: [f32; 3]| viewer.pos().is_some_and(|vp| dist2(vp, pos) <= r2);
        Snapshot {
            tick: self.tick_count,
            server_time: self.server_time(now),
            part: 0,
            parts: 1,
            info: self.info(),
            world: self.world_for(viewer.id),
            players: self
                .players
                .iter()
                .filter(|o| o.id != viewer.id)
                .filter_map(|o| {
                    let state = o.state.filter(|s| near(s.pos))?;
                    Some(PlayerEntry { id: o.id, seq: o.seq.unwrap_or(0), name: o.name.clone(), state, ext: o.ext.clone() })
                })
                .collect(),
            vehicles: self
                .vehicles
                .iter()
                .filter(|v| v.controller == viewer.id || near(v.state.pos))
                .map(|v| VehicleEntry { id: v.id, controller: v.controller, seq: v.seq.unwrap_or(0), state: v.state, ext: v.ext.clone() })
                .collect(),
        }
    }

    /// Call every [`TICK`]: drops silent players, runs the clock, hands cars over, and sends each
    /// player their snapshot.
    pub fn tick(&mut self, now: Instant) -> Vec<Datagram> {
        let dt = now.saturating_duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;
        if self.cfg.world == WorldMode::Fixed && self.cfg.minute_secs > 0.0 {
            self.clock_min = (self.clock_min + dt / f64::from(self.cfg.minute_secs)).rem_euclid(1440.0);
        }
        let mut out = Vec::new();
        while let Some(i) = self.players.iter().position(|p| now.saturating_duration_since(p.last_rx) > PLAYER_TIMEOUT) {
            out.push((self.players[i].addr, Packet::Kick(DisconnectReason::TimedOut).encode()));
            self.remove_player(i, "timed out");
        }
        self.tick_count = self.tick_count.wrapping_add(1);
        self.assign_vehicles(now);
        for i in 0..self.players.len() {
            let addr = self.players[i].addr;
            out.extend(self.snapshot_for(i, now).encode_split().into_iter().map(|b| (addr, b)));
        }
        out.extend(self.step_traffic(now));
        // Looks go out once per time they arrive; states (what the player is doing, their health,
        // what a car's game says, and its radio state) go in every snapshot.
        for p in &mut self.players {
            keep_only(&mut p.ext, &[ext::TAG_ACTIONS, ext::TAG_PED_STATUS, ext::TAG_ACTION_EXTRA]);
        }
        for v in &mut self.vehicles {
            keep_only(&mut v.ext, &[ext::TAG_VEH_STATUS, ext::TAG_VEH_RADIO]);
        }
        let second = self.second(now);
        self.refused.retain(|_, (last, _)| now.saturating_duration_since(*last) < Duration::from_secs(60));
        self.hello_budget.retain(|_, b| b.second + 1 >= second);
        self.hellos.retain(|_, h| now.saturating_duration_since(h.0) < Duration::from_secs(60));
        out
    }

    /// Finds a player by list number (1, 2, ...) or by the start of their name.
    pub fn find(&self, who: &str) -> Result<usize, String> {
        let who = who.trim();
        if who.is_empty() {
            return Err("say which player: a number from `players`, or a name".into());
        }
        if let Ok(n) = who.parse::<usize>() {
            return if n >= 1 && n <= self.players.len() { Ok(n - 1) } else { Err(format!("no player {n}")) };
        }
        let w = who.to_ascii_lowercase();
        let hits: Vec<usize> = (0..self.players.len()).filter(|&i| self.players[i].name.to_ascii_lowercase().starts_with(&w)).collect();
        match hits.as_slice() {
            [i] => Ok(*i),
            [] => Err(format!("nobody called {who}")),
            _ => Err(format!("more than one player matches {who}: use their number")),
        }
    }

    fn fmt_world(&self) -> String {
        match (self.cfg.world, self.world()) {
            (WorldMode::Off, _) => "off (each player keeps their own time and weather)".into(),
            (WorldMode::Lead, None) => "lead (nobody playing yet)".into(),
            (WorldMode::Lead, Some(((h, m), w))) => format!(
                "lead: {} sets it, now {h:02}:{m:02}, weather {}",
                self.lead_player().map_or("?", |p| p.name.as_str()),
                if w < 0 { "unknown".to_owned() } else { w.to_string() }
            ),
            (WorldMode::Fixed, Some(((h, m), w))) => format!(
                "fixed: {h:02}:{m:02}, {}, weather {}",
                if self.cfg.minute_secs > 0.0 { format!("1 game minute every {}s", self.cfg.minute_secs) } else { "clock stopped".into() },
                if w < 0 { "left alone".to_owned() } else { w.to_string() }
            ),
            (WorldMode::Fixed, None) => "fixed".into(),
        }
    }

    fn fmt_player_updates(&self) -> String {
        let (caps, rate) = self.player_offer();
        if caps == 0 {
            return format!("{TICK_RATE} states a second, in the snapshots (player_updates = false)");
        }
        let fast = self.players.iter().filter(|p| p.updates).count();
        format!("{rate} states a second, passed on at once to {fast} of {} players (older builds get them in the snapshots)", self.players.len())
    }

    fn name_of(&self, id: u16) -> String {
        if id == 0 { "nobody".to_owned() } else { self.player(id).map_or_else(|| format!("#{id}"), |p| p.name.clone()) }
    }

    pub fn command(&mut self, line: &str, now: Instant) -> CommandResult {
        let mut r = CommandResult::default();
        let line = line.trim();
        let (cmd, arg) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let arg = arg.trim();
        let say = |r: &mut CommandResult, s: String| r.output.push(s);
        match cmd.to_ascii_lowercase().as_str() {
            "" => {}
            "help" | "?" => {
                for l in [
                    "players              who is on, with their number",
                    "cars                 the cars the server knows and who simulates them",
                    "traffic              who shares traffic with whom (owners and followers)",
                    "kick <who>           disconnect a player (they can rejoin)",
                    "ban <who>            disconnect a player and block their IP until the server restarts",
                    "unban all            clear the ban list",
                    "lead <who>           this player's time and weather are used for everyone",
                    "world lead|fixed|off who sets the time and weather",
                    "time HH:MM           set the clock (switches to world fixed)",
                    "timespeed <secs>     real seconds per game minute; 0 stops the clock",
                    "weather <n>|off      weather number for everyone (switches to world fixed)",
                    "status               server name, port, players, world, and the address friends join at",
                    "stop                 tell everyone and shut down",
                    "<who> is the player's number from `players` or the start of their name.",
                    "Friends outside your home network: by default the server opens a Cloudflare Tunnel",
                    "(tunnel = true under [network] in gottwoapples-server.ini) so your public IP stays",
                    "hidden and no router port forwarding is needed. Set tunnel = false to use UPnP / direct UDP",
                    "(turn UPnP off with upnp = false under [network] to forward the port yourself).",
                ] {
                    say(&mut r, l.to_owned());
                }
            }
            "players" | "list" | "who" => {
                if self.players.is_empty() {
                    say(&mut r, "Nobody is playing.".into());
                }
                let lead = self.lead_player().map(|p| p.id);
                for (i, p) in self.players.iter().enumerate() {
                    let mins = now.duration_since(p.joined).as_secs() / 60;
                    say(&mut r, format!(
                        "{:>2}. {:<12} {:<28} on {mins} min{}{}",
                        i + 1,
                        p.name,
                        p.addr.to_string(),
                        if p.driving != 0 { format!(", driving car {}", p.driving) } else { String::new() },
                        if Some(p.id) == lead && self.cfg.world == WorldMode::Lead { "  (lead)" } else { "" }
                    ));
                }
            }
            "traffic" => {
                let sharing: Vec<&Player> = self.players.iter().filter(|p| p.traffic.capable && p.traffic.sharing).collect();
                if sharing.is_empty() {
                    say(&mut r, "Nobody shares traffic.".into());
                }
                for p in &sharing {
                    let role = match p.traffic.role {
                        RoleKind::Solo => "own traffic, nobody near".to_owned(),
                        RoleKind::Owner => {
                            let n = self.traffic.ents.iter().filter(|e| e.owner == p.id && !e.dispatched).count();
                            let g = self.traffic.dormant_count(p.id);
                            let grace = if g > 0 { format!(", {g} in grace") } else { String::new() };
                            format!("owns the traffic of {} ({n} shared{grace})", p.traffic.members.iter().map(|m| self.name_of(*m)).collect::<Vec<_>>().join(", "))
                        }
                        RoleKind::Follower => {
                            let t = &p.traffic;
                            format!(
                                "shows {}'s traffic ({}, {} KB sent, {} sets and {} updates left out for budget, hits {} passed on / {} dropped)",
                                self.name_of(t.owner),
                                if t.round2 { "round 2" } else { "older build: 16 cars + 12 people" },
                                t.sent_bytes / 1000,
                                t.dropped_sets,
                                t.dropped_updates,
                                t.hits_passed,
                                t.hits_dropped
                            )
                        }
                    };
                    let t = &p.traffic;
                    let police = if !t.police {
                        "; older build: no police looks, sirens or dispatch".to_owned()
                    } else {
                        let units = self.traffic.dispatch_count(p.id);
                        let theirs = if units > 0 { format!("; {units} police units of theirs shared") } else { String::new() };
                        format!("{theirs}; got {} dispatch sets ({} left out for budget)", t.dispatch_sent, t.dispatch_dropped)
                    };
                    say(&mut r, format!("{:<12} {role}{police}", p.name));
                }
                if !sharing.is_empty() || self.traffic.stats.id_allocs > 0 {
                    let s = self.traffic.stats;
                    say(
                        &mut r,
                        format!(
                            "Traffic totals: {} id allocs, {} evictions, {} grace rescues, {} expired, {} cap drops ({} in grace now)",
                            s.id_allocs,
                            s.evictions,
                            s.grace_rescues,
                            s.grace_expired,
                            s.cap_drops,
                            self.traffic.dormant.len()
                        ),
                    );
                }
            }
            "cars" | "vehicles" => {
                if self.vehicles.is_empty() {
                    say(&mut r, "No cars.".into());
                }
                for v in &self.vehicles {
                    let [x, y, z] = v.state.pos;
                    say(&mut r, format!(
                        "car {:>5}: model {:#x} at ({x:.0}, {y:.0}, {z:.0}), simulated by {}, driver {}, registered by {}",
                        v.id,
                        v.state.model,
                        self.name_of(v.controller),
                        self.name_of(v.driver),
                        self.name_of(v.owner)
                    ));
                }
            }
            "kick" | "ban" => match self.find(arg) {
                Ok(i) => {
                    let ban = cmd.eq_ignore_ascii_case("ban");
                    let p = self.players[i].clone();
                    let reason = if ban { DisconnectReason::Banned } else { DisconnectReason::Kicked };
                    r.send.push((p.addr, Packet::Kick(reason).encode()));
                    if ban {
                        self.bans.insert(p.addr.ip());
                    }
                    self.remove_player(i, if ban { "banned" } else { "kicked" });
                    say(&mut r, format!("{} {}.", if ban { "Banned" } else { "Kicked" }, p.name));
                }
                Err(e) => say(&mut r, e),
            },
            "unban" => {
                let n = self.bans.len();
                self.bans.clear();
                say(&mut r, format!("Cleared {n} ban(s)."));
            }
            "lead" => match self.find(arg) {
                Ok(i) => {
                    self.lead = Some(self.players[i].id);
                    self.cfg.world = WorldMode::Lead;
                    say(&mut r, format!("{} now sets the time and weather for everyone.", self.players[i].name));
                }
                Err(e) => say(&mut r, e),
            },
            "world" => match WorldMode::parse(arg) {
                Some(m) => {
                    if m == WorldMode::Fixed
                        && self.cfg.world == WorldMode::Lead
                        && let Some(((h, mi), w)) = self.world()
                    {
                        // Carry on from where the lead player's world was.
                        self.clock_min = f64::from(h) * 60.0 + f64::from(mi);
                        if self.cfg.weather < 0 {
                            self.cfg.weather = w;
                        }
                    }
                    self.cfg.world = m;
                    say(&mut r, format!("World: {}", self.fmt_world()));
                }
                None => say(&mut r, "world lead, world fixed or world off".into()),
            },
            "time" => match config::parse_time(arg) {
                Some((h, m)) => {
                    self.clock_min = f64::from(h) * 60.0 + f64::from(m);
                    self.cfg.world = WorldMode::Fixed;
                    say(&mut r, format!("World: {}", self.fmt_world()));
                }
                None => say(&mut r, "time HH:MM, as time 21:30".into()),
            },
            "timespeed" => match arg.parse::<f32>() {
                Ok(v) if (0.0..=3600.0).contains(&v) => {
                    self.cfg.minute_secs = v;
                    say(&mut r, format!("World: {}", self.fmt_world()));
                }
                _ => say(&mut r, "timespeed <seconds per game minute>, 0 stops the clock".into()),
            },
            "weather" => match config::parse_weather(arg) {
                Some(w) => {
                    if self.cfg.world != WorldMode::Fixed
                        && let Some(((h, m), _)) = self.world()
                    {
                        self.clock_min = f64::from(h) * 60.0 + f64::from(m);
                    }
                    self.cfg.weather = w;
                    self.cfg.world = WorldMode::Fixed;
                    say(&mut r, format!("World: {}", self.fmt_world()));
                }
                None => say(&mut r, "weather <number> or weather off".into()),
            },
            "status" => {
                say(&mut r, format!(
                    "{}: {}/{} players, {} cars, up {} min, port {}, co-op v{COOP_PROTO_VER}, stream radius {} m",
                    self.cfg.name,
                    self.players.len(),
                    self.cfg.max_players,
                    self.vehicles.len(),
                    now.duration_since(self.started).as_secs() / 60,
                    self.cfg.port,
                    self.cfg.stream_radius
                ));
                say(&mut r, format!("World: {}", self.fmt_world()));
                say(&mut r, format!("Players' movement: {}", self.fmt_player_updates()));
                let internet = if self.cfg.tunnel {
                    self.tunnel.get().describe()
                } else {
                    self.upnp.get().describe(self.cfg.port)
                };
                say(&mut r, format!("Internet: {internet}"));
            }
            "stop" | "quit" | "exit" => {
                r.send.extend(self.stop_all());
                r.quit = true;
                say(&mut r, "Server stopped.".into());
            }
            other => say(&mut r, format!("Unknown command: {other} (type help)")),
        }
        r
    }

    /// Tells every player the server stopped and forgets them.
    pub fn stop_all(&mut self) -> Vec<Datagram> {
        let bye = Packet::Kick(DisconnectReason::ServerStopped).encode();
        let out = self.players.iter().map(|p| (p.addr, bye.clone())).collect();
        self.players.clear();
        self.vehicles.clear();
        out
    }
}

fn set_controller(v: &mut Vehicle, id: u16) {
    if v.controller != id {
        v.controller = id;
        // Sequence numbers are per controller.
        v.seq = None;
    }
}

/// What the network loop reports back to whoever started it.
#[derive(Debug, Clone)]
pub enum Event {
    /// Listening: the port and whether IPv4 and IPv6 are open.
    Ready { port: u16, v4: bool, v6: bool },
    Line(String),
    Stopped,
}

struct Sockets {
    v4: Option<UdpSocket>,
    v6: Option<UdpSocket>,
}

impl Sockets {
    fn bind(port: u16) -> std::io::Result<(Self, u16)> {
        // IPv6 first: on Linux it also takes IPv4, so the IPv4 bind may then fail, which is fine.
        let v6 = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, port)).ok();
        let p = v6.as_ref().and_then(|s| s.local_addr().ok()).map_or(port, |a| a.port());
        let v4 = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, p)) {
            Ok(s) => Some(s),
            Err(e) if v6.is_none() => return Err(e),
            Err(_) => None,
        };
        let p = v4.as_ref().or(v6.as_ref()).and_then(|s| s.local_addr().ok()).map_or(p, |a| a.port());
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

/// Runs the server on this thread until `stop` is set or a `stop` command arrives. Console lines
/// go in through `commands`; joins, leaves and command output come out through `events`.
///
/// Unless `cfg.upnp` is false, the router is asked to open the port on a thread of its own (players
/// can join meanwhile); a line says where friends join, or why that couldn't be set up, and the
/// port is closed again on the way out.
pub fn run(cfg: Config, commands: Receiver<String>, events: Sender<Event>, stop: Arc<AtomicBool>) -> std::io::Result<()> {
    let (socks, port) = Sockets::bind(cfg.port)?;
    let tunnel = TunnelState::new(if cfg.tunnel { TunnelStatus::Starting } else { TunnelStatus::Off });
    serve(cfg, socks, port, commands, events, stop, UpnpState::default(), tunnel, None)
}

fn serve(
    cfg: Config,
    socks: Sockets,
    port: u16,
    commands: Receiver<String>,
    events: Sender<Event>,
    stop: Arc<AtomicBool>,
    upnp: UpnpState,
    tunnel: TunnelState,
    ws_port_out: Option<Sender<Option<u16>>>,
) -> std::io::Result<()> {
    let _ = events.send(Event::Ready { port, v4: socks.v4.is_some(), v6: socks.v6.is_some() });
    let mapper = if !cfg.tunnel && cfg.upnp && socks.v4.is_some() {
        let ev = events.clone();
        Some(upnp::PortMapper::start(port, upnp::MapperOptions::default(), upnp.clone(), move |l| {
            let _ = ev.send(Event::Line(l));
        }))
    } else {
        upnp.set(UpnpStatus::Off);
        None
    };
    let socks = Arc::new(socks);
    let (pkt_tx, pkt_rx) = mpsc::channel::<(SocketAddr, Vec<u8>)>();

    let (mut ws_hub, tunnel_runner) = if cfg.tunnel {
        match ws::WsHub::start(pkt_tx.clone(), stop.clone()) {
            Ok(hub) => {
                let ws_port = hub.port();
                if let Some(tx) = ws_port_out {
                    let _ = tx.send(Some(ws_port));
                }
                let ev = events.clone();
                let runner = tunnel::TunnelRunner::start(
                    ws_port,
                    TunnelOptions {
                        binary: cfg.cloudflared_path.clone(),
                        token: cfg.tunnel_token.clone(),
                        custom_url: cfg.tunnel_url.clone(),
                        url_file: cfg.tunnel_url_file.clone(),
                    },
                    tunnel.clone(),
                    move |l| {
                        let _ = ev.send(Event::Line(l));
                    },
                );
                (Some(hub), Some(runner))
            }
            Err(e) => {
                if let Some(tx) = ws_port_out {
                    let _ = tx.send(None);
                }
                let st = TunnelStatus::Failed(format!("could not start local WebSocket bridge: {e}"));
                let _ = events.send(Event::Line(st.describe()));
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
        let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
        let tx = pkt_tx.clone();
        let stop = stop.clone();
        readers.push(std::thread::spawn(move || {
            let mut buf = [0u8; COOP_MAX_PACKET + 1];
            while !stop.load(Ordering::Relaxed) {
                match s.recv_from(&mut buf) {
                    Ok((n, src)) if (HEADER_SIZE..=COOP_MAX_PACKET).contains(&n) => {
                        if tx.send((src, buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    // Windows reports an earlier send to a closed port as an error here: carry on.
                    _ => {}
                }
            }
        }));
    }
    drop(pkt_tx);

    let mut server = Server::new(cfg, Instant::now());
    server.cfg.port = port;
    server.upnp = upnp;
    server.tunnel = tunnel;
    let mut next_tick = Instant::now() + TICK;
    while !stop.load(Ordering::Relaxed) {
        let wait = next_tick.saturating_duration_since(Instant::now()).min(TICK);
        match pkt_rx.recv_timeout(wait) {
            Ok((src, bytes)) => {
                for d in server.on_datagram(src, &bytes, Instant::now()) {
                    send_datagram(&d, &socks, ws_hub.as_ref());
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        while let Ok(line) = commands.try_recv() {
            let r = server.command(&line, Instant::now());
            for d in &r.send {
                send_datagram(d, &socks, ws_hub.as_ref());
            }
            for l in r.output {
                let _ = events.send(Event::Line(l));
            }
            if r.quit {
                stop.store(true, Ordering::Relaxed);
            }
        }
        let now = Instant::now();
        if now >= next_tick {
            next_tick += TICK;
            if next_tick < now {
                next_tick = now + TICK;
            }
            for d in server.tick(now) {
                send_datagram(&d, &socks, ws_hub.as_ref());
            }
        }
        for l in server.log.drain(..) {
            let _ = events.send(Event::Line(l));
        }
    }
    // Stopped from outside (the game that hosts it closing): say goodbye to whoever is left.
    for d in server.stop_all() {
        send_datagram(&d, &socks, ws_hub.as_ref());
    }
    stop.store(true, Ordering::Relaxed);
    // Stop cloudflared and close any UPnP mapping cleanly.
    drop(tunnel_runner);
    if let Some(ref mut ws) = ws_hub {
        ws.shutdown();
    }
    drop(mapper);
    for r in readers {
        let _ = r.join();
    }
    let _ = events.send(Event::Stopped);
    Ok(())
}

/// A server running on a thread of its own: what a game uses to host ("Host in Your Game").
/// Dropping it stops the server (players are told it was shut down).
pub struct ServerHandle {
    port: u16,
    ws_port: Option<u16>,
    v4: bool,
    v6: bool,
    tunnel_enabled: bool,
    commands: Sender<String>,
    events: Receiver<Event>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<std::io::Result<()>>>,
    upnp: UpnpState,
    tunnel: TunnelState,
}

/// Binds the server's port (an error comes back here, e.g. the port is in use) and runs it on a
/// new thread.
pub fn start(cfg: Config) -> std::io::Result<ServerHandle> {
    let (socks, port) = Sockets::bind(cfg.port)?;
    let (v4, v6) = (socks.v4.is_some(), socks.v6.is_some());
    let tunnel_enabled = cfg.tunnel;
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let (ws_tx, ws_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let upnp = UpnpState::new(if !cfg.tunnel && cfg.upnp && v4 { UpnpStatus::Mapping } else { UpnpStatus::Off });
    let tunnel = TunnelState::new(if cfg.tunnel { TunnelStatus::Starting } else { TunnelStatus::Off });
    let thread = {
        let stop = stop.clone();
        let upnp = upnp.clone();
        let tunnel = tunnel.clone();
        std::thread::Builder::new().name("gottwoapples-server".into()).spawn(move || {
            serve(cfg, socks, port, cmd_rx, ev_tx, stop, upnp, tunnel, Some(ws_tx))
        })?
    };
    let ws_port = ws_rx.recv_timeout(Duration::from_secs(2)).ok().flatten();
    Ok(ServerHandle {
        port,
        ws_port,
        v4,
        v6,
        tunnel_enabled,
        commands: cmd_tx,
        events: ev_rx,
        stop,
        thread: Some(thread),
        upnp,
        tunnel,
    })
}

impl ServerHandle {
    /// The UDP port it listens on (the one asked for, or the one picked for port 0).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The loopback WebSocket port (`127.0.0.1:<port>`) when tunnel mode is active.
    pub fn ws_port(&self) -> Option<u16> {
        self.ws_port
    }

    /// Whether the IPv4 and IPv6 sockets are open.
    pub fn listening(&self) -> (bool, bool) {
        (self.v4, self.v6)
    }

    /// Runs a console command (`help`, `kick`, `time`, ...); its output comes back as events.
    pub fn command(&self, line: &str) {
        let _ = self.commands.send(line.to_owned());
    }

    /// Everything the server reported since the last call (joins, leaves, command output).
    pub fn poll_events(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    /// The event stream itself, to wait on.
    pub fn events(&self) -> &Receiver<Event> {
        &self.events
    }

    /// Whether the router opened the port, and where friends join. Safe to poll every frame.
    pub fn upnp(&self) -> UpnpStatus {
        self.upnp.get()
    }

    /// Current Cloudflare Tunnel status. Safe to poll every frame.
    pub fn tunnel(&self) -> TunnelStatus {
        self.tunnel.get()
    }

    /// Public Cloudflare Tunnel URL (`https://<random>.trycloudflare.com`), once ready.
    pub fn tunnel_url(&self) -> Option<String> {
        self.tunnel.url()
    }

    /// The address friends outside the home network join at, once the router opened the port.
    pub fn public_endpoint(&self) -> Option<SocketAddr> {
        self.upnp.public_endpoint()
    }

    /// One line saying where friends join, or why the tunnel / router couldn't be set up.
    pub fn join_hint(&self) -> String {
        if self.tunnel_enabled {
            self.tunnel.get().describe()
        } else {
            self.upnp.get().describe(self.port)
        }
    }

    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Stops the server, telling players it was shut down, and waits for it.
    pub fn stop(mut self) -> std::io::Result<()> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> std::io::Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(r)) => r,
            Some(Err(_)) => Err(std::io::Error::other("the server thread panicked")),
            None => Ok(()),
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// This PC's addresses as other machines would see them on the local network, found from the
/// routing table (nothing is sent).
pub fn local_addresses() -> (Option<IpAddr>, Option<IpAddr>) {
    let probe = |bind: SocketAddr, to: SocketAddr| {
        let s = UdpSocket::bind(bind).ok()?;
        s.connect(to).ok()?;
        s.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_unspecified() && !ip.is_loopback())
    };
    let v4 = probe((Ipv4Addr::UNSPECIFIED, 0).into(), "192.0.2.1:9".parse().unwrap());
    let v6 = probe((Ipv6Addr::UNSPECIFIED, 0).into(), "[2001:db8::1]:9".parse().unwrap())
        .filter(|ip| matches!(ip, IpAddr::V6(a) if (a.segments()[0] & 0xE000) == 0x2000));
    (v4, v6)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gottwoapples_coop_proto::{ActionState, PedLooks, VehLooks, peek_version, pflag};

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([10, 0, 0, n], 5000))
    }

    fn decode_to(out: &[Datagram], to: SocketAddr) -> Vec<Packet> {
        out.iter().filter(|(a, _)| *a == to).filter_map(|(_, b)| Packet::decode(b).ok()).collect()
    }

    /// Everything one player got in one tick, the parts put together.
    fn snapshot(out: &[Datagram], to: SocketAddr) -> Snapshot {
        let mut all: Option<Snapshot> = None;
        for p in decode_to(out, to) {
            if let Packet::Snapshot(s) = p {
                match &mut all {
                    None => all = Some(s),
                    Some(a) => {
                        assert_eq!(a.tick, s.tick);
                        a.players.extend(s.players);
                        a.vehicles.extend(s.vehicles);
                    }
                }
            }
        }
        all.expect("a snapshot")
    }

    fn kicks_to(out: &[Datagram], to: SocketAddr) -> Vec<DisconnectReason> {
        decode_to(out, to).into_iter().filter_map(|p| if let Packet::Kick(r) = p { Some(r) } else { None }).collect()
    }

    fn assigns_to(out: &[Datagram], to: SocketAddr) -> Vec<(u16, u16)> {
        decode_to(out, to)
            .into_iter()
            .filter_map(|p| if let Packet::VehicleAssign { local_id, vehicle_id } = p { Some((local_id, vehicle_id)) } else { None })
            .collect()
    }

    fn on_foot(x: f32) -> PlayerState {
        PlayerState { pos: [x, 0.0, 0.0], ..PlayerState::default() }
    }

    fn seated(x: f32, vehicle_id: u16, seat: u8) -> PlayerState {
        PlayerState { pos: [x, 0.0, 0.0], flags: pflag::IN_VEHICLE, vehicle_id, seat, ..PlayerState::default() }
    }

    fn car(x: f32, model: u64) -> VehicleState {
        VehicleState { model, pos: [x, 0.0, 0.0], ..VehicleState::default() }
    }

    const NOON: World = World { hour: 12, minute: 0, weather: -1 };

    /// A test player.
    struct Tc {
        addr: SocketAddr,
        session: u32,
        id: u16,
        seq: u16,
        vseq: u16,
    }

    impl Tc {
        /// A player of a build from before player updates (its `HELLO` asks for nothing).
        fn join(s: &mut Server, n: u8, name: &str, t: Instant) -> Self {
            Self::join_with(s, n, name, 0, t)
        }

        /// A player of this build: asks for other players' states as they arrive.
        fn join_new(s: &mut Server, n: u8, name: &str, t: Instant) -> Self {
            Self::join_with(s, n, name, caps::PLAYER_UPDATES, t)
        }

        fn join_with(s: &mut Server, n: u8, name: &str, caps: u8, t: Instant) -> Self {
            let out = s.on_datagram(addr(n), &Packet::Hello(Hello { nonce: 1000 + u32::from(n), name: name.into(), caps }).encode(), t);
            let w = decode_to(&out, addr(n))
                .into_iter()
                .find_map(|p| if let Packet::Welcome(w) = p { Some(w) } else { None })
                .expect("welcome");
            Self { addr: addr(n), session: w.session, id: w.player_id, seq: 0, vseq: 0 }
        }

        fn send(&mut self, s: &mut Server, state: PlayerState, world: World, ext: &[u8], t: Instant) -> Vec<Datagram> {
            self.seq = self.seq.wrapping_add(1);
            self.send_seq(s, self.seq, state, world, ext, t)
        }

        fn send_seq(&mut self, s: &mut Server, seq: u16, state: PlayerState, world: World, ext: &[u8], t: Instant) -> Vec<Datagram> {
            let pkt = Packet::State(StateMsg { session: self.session, seq, world, state, ext: ext.to_vec() });
            s.on_datagram(self.addr, &pkt.encode(), t)
        }

        fn at(&mut self, s: &mut Server, state: PlayerState, t: Instant) {
            self.send(s, state, NOON, &[], t);
        }

        fn car(&mut self, s: &mut Server, vehicle_id: u16, local_id: u16, state: VehicleState, ext: &[u8], t: Instant) -> Vec<Datagram> {
            self.vseq = self.vseq.wrapping_add(1);
            let pkt = Packet::VehicleState(VehicleMsg { session: self.session, seq: self.vseq, vehicle_id, local_id, state, ext: ext.to_vec() });
            s.on_datagram(self.addr, &pkt.encode(), t)
        }

        fn register(&mut self, s: &mut Server, local_id: u16, state: VehicleState, t: Instant) -> u16 {
            let out = self.car(s, 0, local_id, state, &[], t);
            let a = assigns_to(&out, self.addr);
            assert_eq!(a.len(), 1, "one answer");
            assert_eq!(a[0].0, local_id);
            a[0].1
        }
    }

    fn life_to(out: &[Datagram], to: SocketAddr) -> Vec<LifeEvents> {
        decode_to(out, to).into_iter().filter_map(|p| if let Packet::Life(l) = p { Some(l) } else { None }).collect()
    }

    fn kill_at(id: u16, x: f32) -> gottwoapples_coop_proto::LifeEvent {
        gottwoapples_coop_proto::LifeEvent { id, kind: gottwoapples_coop_proto::life::KILLED, model: 0xC0FFEE, pos: [x, 0.0, 0.0] }
    }

    impl Tc {
        fn life(&self, s: &mut Server, events: Vec<gottwoapples_coop_proto::LifeEvent>, t: Instant) -> Vec<Datagram> {
            s.on_datagram(self.addr, &Packet::Life(LifeEvents { session: self.session, from: 0, events }).encode(), t)
        }
    }

    #[test]
    fn kill_and_wreck_events_go_to_the_players_near_them_who_asked() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let all = caps::PLAYER_UPDATES | caps::LIFE_EVENTS;
        let mut ann = Tc::join_with(&mut s, 1, "Ann", all, t);
        let mut bob = Tc::join_with(&mut s, 2, "Bob", all, t);
        let mut old = Tc::join_new(&mut s, 3, "Old", t);
        let mut far = Tc::join_with(&mut s, 4, "Far", all, t);
        ann.at(&mut s, on_foot(0.0), t);
        bob.at(&mut s, on_foot(100.0), t);
        old.at(&mut s, on_foot(50.0), t);
        far.at(&mut s, on_foot(1_000.0), t);
        // Ann kills a man 40 m from her: Bob (60 m from it) gets it with Ann's id; not Ann, not
        // a build that did not ask, not Far (960 m off).
        let out = ann.life(&mut s, vec![kill_at(7, 40.0)], t);
        assert_eq!(life_to(&out, bob.addr), vec![LifeEvents { session: 0, from: ann.id, events: vec![kill_at(7, 40.0)] }]);
        assert!(life_to(&out, ann.addr).is_empty() && life_to(&out, old.addr).is_empty() && life_to(&out, far.addr).is_empty());
        assert_eq!(out.len(), 1);
        // Each event goes only to those within LIFE_RANGE_M of it; one further than that from Ann
        // herself is left out.
        let out = ann.life(&mut s, vec![kill_at(8, -250.0), kill_at(9, 250.0), kill_at(10, 900.0)], t);
        assert_eq!(life_to(&out, bob.addr), vec![LifeEvents { session: 0, from: ann.id, events: vec![kill_at(9, 250.0)] }]);
        assert!(life_to(&out, far.addr).is_empty(), "900 m from Ann: not hers to tell");
        assert_eq!((s.players[0].life_passed, s.players[0].life_dropped), (2, 1));
        // A packet from someone without the session: ignored.
        let stranger = s.on_datagram(addr(9), &Packet::Life(LifeEvents { session: 1, from: 0, events: vec![kill_at(1, 60.0)] }).encode(), t);
        assert!(stranger.is_empty());
        // At most LIFE_EVENTS_PER_SECOND a second from one player.
        let mut passed = 0;
        for i in 0..4u16 {
            let out = bob.life(&mut s, (0..16).map(|k| kill_at(i * 16 + k, 90.0)).collect(), t + Duration::from_millis(1_500));
            passed += life_to(&out, ann.addr).iter().map(|l| l.events.len()).sum::<usize>();
        }
        assert_eq!(passed, LIFE_EVENTS_PER_SECOND as usize);
        let out = bob.life(&mut s, vec![kill_at(999, 90.0)], t + Duration::from_millis(2_600));
        assert_eq!(life_to(&out, ann.addr).len(), 1, "a new second, a new budget");
    }

    #[test]
    fn a_server_with_life_events_off_says_so_and_passes_none() {
        let t = Instant::now();
        let mut s = Server::new(Config { life_events: false, ..Config::default() }, t);
        let all = caps::PLAYER_UPDATES | caps::LIFE_EVENTS;
        let out = s.on_datagram(addr(1), &Packet::Hello(Hello { nonce: 5, name: "Ann".into(), caps: all }).encode(), t);
        let Packet::Welcome(w) = &decode_to(&out, addr(1))[0] else { panic!() };
        assert_eq!(w.caps, caps::PLAYER_UPDATES);
        let mut ann = Tc { addr: addr(1), session: w.session, id: w.player_id, seq: 0, vseq: 0 };
        let mut bob = Tc::join_with(&mut s, 2, "Bob", all, t);
        ann.at(&mut s, on_foot(0.0), t);
        bob.at(&mut s, on_foot(10.0), t);
        assert!(ann.life(&mut s, vec![kill_at(1, 5.0)], t).is_empty());
        assert_eq!(s.players[0].life_dropped, 1);
    }

    fn updates_to(out: &[Datagram], to: SocketAddr) -> Vec<PlayerUpdate> {
        decode_to(out, to).into_iter().filter_map(|p| if let Packet::PlayerUpdate(u) = p { Some(u) } else { None }).collect()
    }

    #[test]
    fn player_states_are_passed_on_at_once_to_builds_that_ask() {
        let t = Instant::now();
        let mut s = Server::new(Config { stream_radius: 300, ..Config::default() }, t);
        let mut ann = Tc::join_new(&mut s, 1, "Ann", t);
        let mut bob = Tc::join_new(&mut s, 2, "Bob", t);
        let mut old = Tc::join(&mut s, 3, "Old", t);
        let mut far = Tc::join_new(&mut s, 4, "Far", t);
        // Everyone somewhere first: a player with no position yet is sent nothing.
        assert!(bob.send(&mut s, on_foot(10.0), NOON, &[], t).is_empty(), "nobody else has a position yet");
        old.at(&mut s, on_foot(20.0), t);
        far.at(&mut s, on_foot(5000.0), t);

        let mut e = Vec::new();
        ext::push(&mut e, ext::TAG_ACTIONS, &ActionState { shots: 3, ..ActionState::default() }.to_bytes());
        ext::push(&mut e, ext::TAG_TRAFFIC, &gottwoapples_coop_proto::traffic::capability(true));
        let t1 = t + Duration::from_millis(500);
        let out = ann.send(&mut s, on_foot(1.0), NOON, &e, t1);
        // Only Bob: not Ann herself, not the older build, not the player out of range.
        assert_eq!(out.len(), 1, "{out:?}");
        let u = updates_to(&out, bob.addr);
        assert_eq!(u.len(), 1);
        assert_eq!((u[0].id, u[0].seq, u[0].state.pos, u[0].server_time), (ann.id, ann.seq, [1.0, 0.0, 0.0], s.server_time(t1)));
        assert_eq!(ext::find(&u[0].ext, ext::TAG_ACTIONS).and_then(ActionState::from_bytes).map(|a| a.shots), Some(3), "with what it carried");
        assert!(ext::find(&u[0].ext, ext::TAG_TRAFFIC).is_none(), "the capability record is for the server only");

        // The tick is unchanged: Ann is in everyone's snapshot near her, whatever their build, and
        // no update goes out with it.
        let snap = s.tick(t1 + Duration::from_millis(10));
        assert!(snapshot(&snap, bob.addr).players.iter().any(|p| p.id == ann.id && p.seq == ann.seq));
        assert!(snapshot(&snap, old.addr).players.iter().any(|p| p.id == ann.id && p.seq == ann.seq));
        assert!(snapshot(&snap, far.addr).players.is_empty());
        assert!(snap.iter().all(|(_, b)| !matches!(Packet::decode(b), Ok(Packet::PlayerUpdate(_)))));

        // Closer together than half the asked interval (30 a second: 16 ms): not passed on.
        assert!(ann.send(&mut s, on_foot(1.1), NOON, &[], t1 + Duration::from_millis(5)).is_empty());
        let out = ann.send(&mut s, on_foot(1.2), NOON, &[], t1 + Duration::from_millis(33));
        assert_eq!(updates_to(&out, bob.addr).len(), 1);
        // Late or repeated: dropped, so not passed on either.
        assert!(ann.send_seq(&mut s, ann.seq, on_foot(9.0), NOON, &[], t1 + Duration::from_millis(66)).is_empty());
        // An older build's states are passed on too (the receiver is who asks).
        let out = old.send(&mut s, on_foot(21.0), NOON, &[], t1 + Duration::from_millis(70));
        assert_eq!((updates_to(&out, bob.addr).len(), updates_to(&out, ann.addr).len(), out.len()), (1, 1, 2));
        // A seat claim the server turns down goes on as on foot, as it does in snapshots.
        let out = ann.send(&mut s, seated(1.3, 77, 0), NOON, &[], t1 + Duration::from_millis(100));
        let u = updates_to(&out, bob.addr);
        assert!(u.len() == 1 && !u[0].state.in_vehicle(), "{u:?}");
        // Walking out of Bob's range: no more updates for him (Far is still too far).
        let out = ann.send(&mut s, on_foot(400.0), NOON, &[], t1 + Duration::from_millis(133));
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_server_with_player_updates_off_sends_none_and_asks_for_the_tick_rate() {
        let t = Instant::now();
        let mut s = Server::new(Config { player_updates: false, ..Config::default() }, t);
        let out = s.on_datagram(addr(1), &Packet::Hello(Hello { nonce: 5, name: "Ann".into(), caps: caps::PLAYER_UPDATES }).encode(), t);
        let Packet::Welcome(w) = &decode_to(&out, addr(1))[0] else { panic!() };
        assert_eq!((w.caps, w.player_rate), (caps::LIFE_EVENTS, TICK_RATE), "kill / wreck events stay on");
        let mut ann = Tc { addr: addr(1), session: w.session, id: w.player_id, seq: 0, vseq: 0 };
        let mut bob = Tc::join_new(&mut s, 2, "Bob", t);
        bob.at(&mut s, on_foot(2.0), t);
        assert!(ann.send(&mut s, on_foot(1.0), NOON, &[], t).is_empty());
        // The rate the server asks for comes from the config (and only with updates on).
        let mut s = Server::new(Config { player_rate: 45, ..Config::default() }, t);
        let out = s.on_datagram(addr(1), &Packet::Hello(Hello { nonce: 5, name: "Ann".into(), caps: 0 }).encode(), t);
        let Packet::Welcome(w) = &decode_to(&out, addr(1))[0] else { panic!() };
        assert_eq!((w.caps, w.player_rate), (caps::PLAYER_UPDATES | caps::LIFE_EVENTS, 45), "every build is told; older ones ignore it");
        assert!(s.command("status", t).output.iter().any(|l| l.contains("45 states a second, passed on at once to 0 of 1")));
    }

    #[test]
    fn joining_resending_and_rejoining() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let hello = Packet::Hello(Hello { nonce: 7, name: " Ann\u{1F600}!".into(), caps: 0 }).encode();
        let first = s.on_datagram(addr(1), &hello, t);
        let again = s.on_datagram(addr(1), &hello, t);
        let (Packet::Welcome(a), Packet::Welcome(b)) = (&decode_to(&first, addr(1))[0], &decode_to(&again, addr(1))[0]) else { panic!() };
        assert_eq!((a.session, a.player_id), (b.session, b.player_id), "a resend gets the same session");
        assert_eq!((a.nonce, a.tick_rate, a.stream_radius, a.server_name.as_str()), (7, TICK_RATE, 500, "GotTwoApples Server"));
        // Every WELCOME says the server passes player states on, and at what rate to send them.
        assert_eq!((a.caps, a.player_rate), (caps::PLAYER_UPDATES | caps::LIFE_EVENTS, 30));
        assert_eq!(s.players.len(), 1);
        assert_eq!(s.players[0].name, "Ann!", "names are cleaned");
        // A restart: same address, new nonce, replaces the old self.
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        assert_eq!(s.players.len(), 1);
        assert_ne!(ann.id, a.player_id);
        ann.at(&mut s, on_foot(5.0), t);
        // Someone else with Ann's session is ignored while Ann is talking...
        let mut fake = Tc { addr: addr(9), ..ann };
        fake.send_seq(&mut s, 100, on_foot(999.0), NOON, &[], t + Duration::from_secs(1));
        assert_eq!(s.players[0].pos(), Some([5.0, 0.0, 0.0]));
        assert_eq!(s.players[0].addr, addr(1));
        // ...but after 3 s of silence the session moves (the router gave Ann another port).
        fake.send_seq(&mut s, 101, on_foot(6.0), NOON, &[], t + ADDRESS_MOVE_AFTER + Duration::from_secs(1));
        assert_eq!(s.players[0].addr, addr(9));
        // A packet with no session that matches does nothing.
        let mut nobody = Tc { session: 12345, ..Tc { addr: addr(3), session: 0, id: 0, seq: 0, vseq: 0 } };
        assert!(nobody.send(&mut s, on_foot(1.0), NOON, &[], t).is_empty());
        assert_eq!(s.players.len(), 1);
    }

    #[test]
    fn out_of_order_and_repeated_states_are_dropped() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        ann.send_seq(&mut s, 10, on_foot(1.0), NOON, &[], t);
        ann.send_seq(&mut s, 9, on_foot(2.0), NOON, &[], t);
        ann.send_seq(&mut s, 10, on_foot(3.0), NOON, &[], t);
        assert_eq!(s.players[0].pos(), Some([1.0, 0.0, 0.0]), "late and repeated states dropped");
        ann.send_seq(&mut s, 11, on_foot(4.0), NOON, &[], t);
        assert_eq!(s.players[0].pos(), Some([4.0, 0.0, 0.0]));
        // Far behind (more than half the counter away) is old, not new.
        ann.send_seq(&mut s, 11u16.wrapping_add(0x8000), on_foot(5.0), NOON, &[], t);
        assert_eq!(s.players[0].pos(), Some([4.0, 0.0, 0.0]));
        // Across the wrap.
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        bob.send_seq(&mut s, 65534, on_foot(1.0), NOON, &[], t);
        bob.send_seq(&mut s, 65535, on_foot(2.0), NOON, &[], t);
        bob.send_seq(&mut s, 0, on_foot(3.0), NOON, &[], t);
        bob.send_seq(&mut s, 65535, on_foot(4.0), NOON, &[], t);
        assert_eq!(s.players[1].pos(), Some([3.0, 0.0, 0.0]));
        assert_eq!(s.players[1].seq, Some(0));
        // Snapshots carry the last accepted seq.
        let out = s.tick(t);
        assert_eq!(snapshot(&out, addr(1)).players[0].seq, 0);
    }

    #[test]
    fn cars_are_registered_and_the_assign_is_repeated_until_used() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        ann.at(&mut s, seated(0.0, 0, 0), t);
        let id = ann.register(&mut s, 5, car(0.0, 0xAA), t);
        assert_ne!(id, 0);
        // Until Ann uses the id, every registration packet is answered, with the same car.
        assert_eq!(ann.register(&mut s, 5, car(1.0, 0xAA), t), id);
        assert_eq!(s.vehicles.len(), 1);
        assert_eq!(s.vehicles[0].state.pos, [1.0, 0.0, 0.0]);
        let out = ann.car(&mut s, id, 5, car(2.0, 0xAA), &[], t);
        assert!(assigns_to(&out, addr(1)).is_empty(), "no answer once the id is used");
        assert_eq!(s.vehicles[0].state.pos, [2.0, 0.0, 0.0]);
        // Ann learns from the snapshot that she controls it.
        let snap = snapshot(&s.tick(t), addr(1));
        assert_eq!(snap.controlled_by(ann.id).map(|v| v.id).collect::<Vec<_>>(), [id]);
        assert_eq!(snap.vehicles[0].state.model, 0xAA);
        // The same local id with another model is a new car (the old one went from Ann's game).
        let other = ann.register(&mut s, 5, car(2.0, 0xBB), t);
        assert_ne!(other, id);
        assert!(s.vehicle(id).is_none());
        assert_eq!(s.vehicle(other).unwrap().state.model, 0xBB);
        // At most 8 cars each.
        for local in 10..17 {
            ann.register(&mut s, local, car(3.0, 0xCC), t);
        }
        assert_eq!(s.vehicles.len(), MAX_VEHICLES_PER_PLAYER);
        let out = ann.car(&mut s, 0, 99, car(3.0, 0xCC), &[], t);
        assert!(assigns_to(&out, addr(1)).is_empty(), "a ninth car is not taken");
        assert_eq!(s.vehicles.len(), MAX_VEHICLES_PER_PLAYER);
        // Local id 0 cannot register.
        assert!(ann.car(&mut s, 0, 0, car(3.0, 0xCC), &[], t).is_empty());
    }

    #[test]
    fn only_the_controller_reports_a_car() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        ann.at(&mut s, on_foot(0.0), t);
        bob.at(&mut s, on_foot(5.0), t);
        let id = ann.register(&mut s, 1, car(0.0, 0xAA), t);
        bob.car(&mut s, id, 0, car(50.0, 0xAA), &[], t);
        assert_eq!(s.vehicle(id).unwrap().state.pos, [0.0, 0.0, 0.0], "Bob does not control it");
        ann.car(&mut s, id, 1, car(1.0, 0xAA), &[], t);
        assert_eq!(s.vehicle(id).unwrap().state.pos, [1.0, 0.0, 0.0]);
        // Ann's late packet is dropped; a car never changes model.
        ann.vseq -= 2;
        ann.car(&mut s, id, 1, car(9.0, 0xAA), &[], t);
        ann.vseq += 5;
        ann.car(&mut s, id, 1, car(9.0, 0xBB), &[], t);
        assert_eq!(s.vehicle(id).unwrap().state.pos, [1.0, 0.0, 0.0]);
        let snap = snapshot(&s.tick(t), addr(2));
        assert_eq!(snap.vehicles.iter().map(|v| (v.id, v.controller)).collect::<Vec<_>>(), [(id, ann.id)]);
        assert_eq!(snap.controlled_by(bob.id).count(), 0);
    }

    #[test]
    fn driver_seat_claims_decide_the_controller() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        let mut cat = Tc::join(&mut s, 3, "Cat", t);
        cat.at(&mut s, on_foot(20.0), t);
        ann.at(&mut s, seated(0.0, 0, 0), t);
        let id = ann.register(&mut s, 1, car(0.0, 0xAA), t);
        ann.at(&mut s, seated(0.0, id, 0), t);
        assert_eq!((s.vehicle(id).unwrap().driver, s.vehicle(id).unwrap().controller), (ann.id, ann.id));
        // First claim wins: Bob cannot take the wheel while Ann has it, and is shown on foot.
        bob.at(&mut s, seated(1.0, id, 0), t);
        assert!(!s.player(bob.id).unwrap().state.unwrap().in_vehicle());
        let snap = snapshot(&s.tick(t), addr(3));
        let shown = |snap: &Snapshot, id: u16| snap.players.iter().find(|p| p.id == id).unwrap().state;
        assert!(!shown(&snap, bob.id).in_vehicle());
        assert!(shown(&snap, ann.id).is_driving());
        // A passenger seat is fine; a seat in a car the server does not know is not.
        bob.at(&mut s, seated(1.0, id, 1), t);
        assert_eq!(s.player(bob.id).unwrap().state.unwrap().seat, 1);
        cat.at(&mut s, seated(20.0, 999, 0), t);
        assert!(!s.player(cat.id).unwrap().state.unwrap().in_vehicle());
        // Ann gets out: for a moment the seat stays hers (her game may have said "on foot" for a
        // frame), and Bob's claim is turned down.
        ann.at(&mut s, on_foot(3.0), t);
        assert_eq!(s.vehicle(id).unwrap().driver, 0);
        bob.at(&mut s, seated(1.0, id, 0), t);
        assert!(!s.player(bob.id).unwrap().state.unwrap().in_vehicle());
        assert_eq!(s.vehicle(id).unwrap().controller, ann.id);
        // Then Bob slides over: Bob drives and controls it, with his own sequence.
        let t = t + DRIVER_SEAT_HOLD;
        bob.at(&mut s, seated(1.0, id, 0), t);
        let v = s.vehicle(id).unwrap();
        assert_eq!((v.driver, v.controller, v.seq), (bob.id, bob.id, None));
        bob.car(&mut s, id, 0, car(7.0, 0xAA), &[], t);
        assert_eq!(s.vehicle(id).unwrap().state.pos, [7.0, 0.0, 0.0], "Bob's first state counts");
        ann.car(&mut s, id, 1, car(0.0, 0xAA), &[], t);
        assert_eq!(s.vehicle(id).unwrap().state.pos, [7.0, 0.0, 0.0], "Ann's no longer do");
        let snap = snapshot(&s.tick(t), addr(2));
        assert_eq!(snap.controlled_by(bob.id).count(), 1);
        // The driver leaves the server: the car goes to whoever is nearest, at once.
        let bye = Packet::Bye { session: bob.session }.encode();
        s.on_datagram(addr(2), &bye, t);
        s.tick(t);
        let v = s.vehicle(id).unwrap();
        assert_eq!((v.driver, v.controller), (0, ann.id));
        ann.at(&mut s, seated(3.0, id, 0), t);
        assert_eq!(s.vehicle(id).unwrap().driver, ann.id, "a driver who left the server holds no seat");
    }

    #[test]
    fn a_passenger_never_takes_the_car_from_a_connected_driver() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        // Both far from where the cars were made, at the same spot: Ann drives, Bob rides along.
        ann.at(&mut s, seated(1000.0, 0, 0), t);
        let id = ann.register(&mut s, 1, car(1000.0, 0xAA), t);
        ann.at(&mut s, seated(1000.0, id, 0), t);
        bob.at(&mut s, seated(1000.5, id, 1), t);
        let who = |s: &Server| {
            let v = s.vehicle(id).unwrap();
            (v.driver, v.controller)
        };
        let mut at = t;
        for step in 0..200u32 {
            at += Duration::from_millis(50);
            // Bob's game hiccups now and then and claims the wheel; Ann's says "on foot" for one
            // state now and then; snapshots go out all the while.
            bob.at(&mut s, seated(1000.5, id, if step % 7 == 3 { 0 } else { 1 }), at);
            ann.at(&mut s, if step % 23 == 11 { on_foot(1000.0) } else { seated(1000.0, id, 0) }, at);
            s.tick(at);
            assert_eq!(who(&s).1, ann.id, "step {step}: Ann keeps control");
            if step % 23 != 11 {
                assert_eq!(who(&s).0, ann.id, "step {step}: Ann drives");
            }
            let bob_shown = s.player(bob.id).unwrap().state.unwrap();
            assert!(!bob_shown.is_driving(), "step {step}: Bob is never shown at the wheel");
        }
        // Ann gets out for good and Bob moves over once the seat is free.
        ann.at(&mut s, on_foot(1003.0), at);
        at += DRIVER_SEAT_HOLD + Duration::from_millis(50);
        bob.at(&mut s, seated(1000.5, id, 0), at);
        s.tick(at);
        assert_eq!(who(&s), (bob.id, bob.id));
        // Ann's late claim of the seat Bob now holds is turned down; he keeps it.
        ann.at(&mut s, seated(1000.0, id, 0), at);
        bob.at(&mut s, seated(1000.5, id, 0), at);
        s.tick(at);
        assert_eq!(who(&s), (bob.id, bob.id));
        assert!(!s.player(ann.id).unwrap().state.unwrap().in_vehicle());
    }

    #[test]
    fn players_at_the_same_spot_never_pass_an_empty_car_back_and_forth() {
        // The car is 200 m from where both stand (beyond the 150 m hand-over distance).
        let car_at = [0.0, 0.0, 0.0];
        let (ann, bob) = (1, 2);
        let mut c = empty_car_controller(0, car_at, &[(ann, [200.0, 0.0, 0.0]), (bob, [200.5, 0.0, 0.0])]);
        assert_eq!(c, 0, "nobody within 150 m: nobody takes it");
        c = ann;
        for i in 0..1000u32 {
            // They jitter around each other, either one nearer at times.
            let wobble = if i % 2 == 0 { 0.7 } else { -0.7 };
            let players = [(ann, [200.0 + wobble, 0.0, 0.0]), (bob, [200.0 - wobble, 0.0, 0.0])];
            c = empty_car_controller(c, car_at, &players);
            assert_eq!(c, ann, "step {i}");
        }
        // Near the car the nearest takes it only when the controller is beyond 150 m, and only if
        // clearly nearer.
        assert_eq!(empty_car_controller(ann, car_at, &[(ann, [149.0, 0.0, 0.0]), (bob, [1.0, 0.0, 0.0])]), ann);
        assert_eq!(empty_car_controller(ann, car_at, &[(ann, [180.0, 0.0, 0.0]), (bob, [140.0, 0.0, 0.0])]), ann);
        assert_eq!(empty_car_controller(ann, car_at, &[(ann, [180.0, 0.0, 0.0]), (bob, [120.0, 0.0, 0.0])]), bob);
        assert_eq!(empty_car_controller(ann, car_at, &[(ann, [260.0, 0.0, 0.0]), (bob, [149.0, 0.0, 0.0])]), bob);
        assert_eq!(empty_car_controller(ann, car_at, &[(ann, [260.0, 0.0, 0.0]), (bob, [151.0, 0.0, 0.0])]), 0);
        // A controller who left (not among the players): the nearest within 150 m.
        assert_eq!(empty_car_controller(ann, car_at, &[(bob, [100.0, 0.0, 0.0])]), bob);

        // The same through the server: a car parked 200 m away from two players standing together.
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut a = Tc::join(&mut s, 1, "Ann", t);
        let mut b = Tc::join(&mut s, 2, "Bob", t);
        a.at(&mut s, on_foot(0.0), t);
        b.at(&mut s, on_foot(0.5), t);
        let id = a.register(&mut s, 1, car(0.0, 0xAA), t);
        let mut at = t;
        let mut changes = 0;
        let mut last = a.id;
        for i in 0..400u32 {
            at += Duration::from_millis(50);
            // Walk away together, then stand 200 m off, Bob a little nearer every other state.
            let x = (i as f32 * 2.0).min(200.0);
            let wobble = if i % 2 == 0 { 0.6 } else { -0.6 };
            a.at(&mut s, on_foot(x + wobble), at);
            b.at(&mut s, on_foot(x - wobble), at);
            s.tick(at);
            let c = s.vehicle(id).unwrap().controller;
            if c != last {
                changes += 1;
                last = c;
            }
        }
        assert_eq!((changes, last), (0, a.id), "the car stayed with Ann");
    }

    #[test]
    fn an_empty_car_stays_close_to_its_controller_then_goes_to_the_nearest() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        ann.at(&mut s, on_foot(10.0), t);
        bob.at(&mut s, on_foot(50.0), t);
        let id = ann.register(&mut s, 1, car(0.0, 0xAA), t);
        let controller = |s: &Server| s.vehicle(id).unwrap().controller;
        s.tick(t);
        assert_eq!(controller(&s), ann.id);
        ann.at(&mut s, on_foot(140.0), t);
        s.tick(t);
        assert_eq!(controller(&s), ann.id, "within 150 m it stays, though Bob is nearer");
        ann.at(&mut s, on_foot(200.0), t);
        s.tick(t);
        assert_eq!(controller(&s), bob.id, "then the nearest player takes it");
        bob.at(&mut s, on_foot(600.0), t);
        ann.at(&mut s, on_foot(700.0), t);
        s.tick(t);
        assert_eq!(controller(&s), 0, "nobody within the stream radius: nobody");
        ann.at(&mut s, on_foot(100.0), t);
        s.tick(t);
        assert_eq!(controller(&s), ann.id);
    }

    #[test]
    fn cars_nobody_comes_near_are_removed() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        ann.at(&mut s, on_foot(0.0), t);
        bob.at(&mut s, on_foot(5000.0), t);
        let lonely = ann.register(&mut s, 1, car(0.0, 0xAA), t);
        let watched = bob.register(&mut s, 1, car(5000.0, 0xBB), t);
        ann.at(&mut s, on_foot(2000.0), t);
        for secs in [10, 20, 30, 40, 50, 59] {
            let at = t + Duration::from_secs(secs);
            ann.at(&mut s, on_foot(2000.0), at);
            bob.at(&mut s, on_foot(5000.0), at);
            s.tick(at);
        }
        assert!(s.vehicle(lonely).is_some());
        let at = t + VEHICLE_IDLE + Duration::from_secs(2);
        ann.at(&mut s, on_foot(2000.0), at);
        bob.at(&mut s, on_foot(5000.0), at);
        s.tick(at);
        assert!(s.vehicle(lonely).is_none(), "60 s with nobody near");
        assert!(s.vehicle(watched).is_some(), "Bob stayed by his");
        assert!(s.player(ann.id).unwrap().local_vehicles.is_empty());
        assert_ne!(ann.register(&mut s, 1, car(2000.0, 0xAA), at), 0, "the local id can be used again");
    }

    #[test]
    fn snapshots_carry_only_what_is_within_the_stream_radius() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        let mut cat = Tc::join(&mut s, 3, "Cat", t);
        ann.at(&mut s, on_foot(0.0), t);
        bob.at(&mut s, on_foot(400.0), t);
        cat.at(&mut s, on_foot(600.0), t);
        let bobs = bob.register(&mut s, 1, car(400.0, 0xB), t);
        let cats = cat.register(&mut s, 1, car(600.0, 0xC), t);
        let out = s.tick(t);
        let ids = |snap: &Snapshot| (snap.players.iter().map(|p| p.id).collect::<Vec<_>>(), snap.vehicles.iter().map(|v| v.id).collect::<Vec<_>>());
        assert_eq!(ids(&snapshot(&out, addr(1))), (vec![bob.id], vec![bobs]));
        assert_eq!(ids(&snapshot(&out, addr(3))), (vec![bob.id], vec![bobs, cats]));
        let all = snapshot(&out, addr(2));
        assert_eq!(all.players.len(), 2, "Bob is near both");
        assert_eq!(all.players.iter().find(|p| p.id == ann.id).unwrap().name, "Ann");
        // A car someone controls is always in their snapshot, wherever it is.
        s.vehicles.iter_mut().find(|v| v.id == cats).unwrap().driver = cat.id;
        s.vehicles.iter_mut().find(|v| v.id == cats).unwrap().state.pos = [3000.0, 0.0, 0.0];
        assert_eq!(ids(&snapshot(&s.tick(t), addr(3))).1, vec![bobs, cats]);
        // A smaller radius from the config.
        let mut s = Server::new(Config { stream_radius: 300, ..Config::default() }, t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        ann.at(&mut s, on_foot(0.0), t);
        bob.at(&mut s, on_foot(400.0), t);
        let out = s.tick(t);
        assert!(snapshot(&out, addr(1)).players.is_empty());
        // Every snapshot carries the server clock; one goes out even when it has nothing in it.
        let later = s.tick(t + Duration::from_millis(1234));
        let snap = snapshot(&later, addr(1));
        assert_eq!(snap.server_time, 1234);
        assert_eq!(snap.info, ServerInfo { players: 2, max_players: 8 });
        assert!(snapshot(&out, addr(1)).tick < snap.tick);
    }

    #[test]
    fn actions_go_in_every_snapshot_and_looks_once() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        bob.at(&mut s, on_foot(0.0), t);
        let mut e = Vec::new();
        ext::push(&mut e, ext::TAG_ACTIONS, &ActionState { jumps: 3, ..ActionState::default() }.to_bytes());
        ext::push(&mut e, ext::TAG_PED_LOOKS, &PedLooks { version: 2, outfit: 0x55, items: vec![1, 2] }.to_bytes());
        ann.send(&mut s, on_foot(1.0), NOON, &e, t);
        let id = ann.register(&mut s, 1, car(1.0, 0xAA), t);
        let mut ce = Vec::new();
        let kit = Some(gottwoapples_coop_proto::VehKit { kit: 0x0BAD_C0DE, preset: 0x5EED });
        ext::push(&mut ce, ext::TAG_VEH_LOOKS, &VehLooks { version: 4, livery: 2, mods: vec![(1, 2)], kit }.to_bytes());
        ann.car(&mut s, id, 1, car(1.0, 0xAA), &ce, t);
        let first = snapshot(&s.tick(t), addr(2));
        let p = &first.players[0];
        assert_eq!(ActionState::from_bytes(ext::find(&p.ext, ext::TAG_ACTIONS).unwrap()).unwrap().jumps, 3);
        assert_eq!(PedLooks::from_bytes(ext::find(&p.ext, ext::TAG_PED_LOOKS).unwrap()).unwrap().outfit, 0x55);
        let car_looks = VehLooks::from_bytes(ext::find(&first.vehicles[0].ext, ext::TAG_VEH_LOOKS).unwrap()).unwrap();
        assert_eq!((car_looks.livery, car_looks.kit), (2, kit), "the kit and preset pass through");
        let second = snapshot(&s.tick(t), addr(2));
        assert!(ext::find(&second.players[0].ext, ext::TAG_ACTIONS).is_some(), "actions repeat");
        assert!(ext::find(&second.players[0].ext, ext::TAG_PED_LOOKS).is_none(), "looks once");
        assert!(second.vehicles[0].ext.is_empty(), "no status was sent for it, and its looks went once");
    }

    #[test]
    fn health_and_car_status_go_in_every_snapshot_unchanged() {
        use gottwoapples_coop_proto::{PedStatus, VehStatus, vflag, vstat};
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        bob.at(&mut s, on_foot(0.0), t);
        let dead = ActionState { flags: gottwoapples_coop_proto::act::DEAD | gottwoapples_coop_proto::act::SWIMMING, ragdolls: 4, ..ActionState::default() };
        let hp = PedStatus { health: 0.0, max_health: 150.0 };
        let mut e = Vec::new();
        ext::push(&mut e, ext::TAG_ACTIONS, &dead.to_bytes());
        ext::push(&mut e, ext::TAG_PED_STATUS, &hp.to_bytes());
        ext::push(&mut e, ext::TAG_PED_LOOKS, &PedLooks { version: 2, outfit: 0x55, items: vec![1, 2] }.to_bytes());
        ann.send(&mut s, on_foot(1.0), NOON, &e, t);
        let id = ann.register(&mut s, 1, car(1.0, 0xAA), t);
        let mut st = VehStatus { have: vstat::LIGHTS | vstat::STEER | vstat::DAMAGE, steer: -0.42, engine: 100, body: 200, petrol: 255, light_state: 3, ..VehStatus::default() };
        // The driver's controls ride at the end of the record: passed on byte for byte.
        st.set_inputs(gottwoapples_coop_proto::VehInputs { steer: -0.42, throttle: 0.75, brake: 0.1, handbrake: true });
        let mut ce = Vec::new();
        ext::push(&mut ce, ext::TAG_VEH_STATUS, &st.to_bytes());
        ext::push(&mut ce, ext::TAG_VEH_LOOKS, &VehLooks { version: 4, livery: 2, mods: vec![(1, 2)], kit: None }.to_bytes());
        let mut moving = car(1.0, 0xAA);
        moving.flags = vflag::ENGINE_ON | vflag::LIGHTS | vflag::HIGH_BEAMS;
        moving.steering = -53;
        ann.car(&mut s, id, 1, moving, &ce, t);
        for (n, snap) in [snapshot(&s.tick(t), addr(2)), snapshot(&s.tick(t), addr(2))].into_iter().enumerate() {
            let p = &snap.players[0];
            assert_eq!(ActionState::from_bytes(ext::find(&p.ext, ext::TAG_ACTIONS).unwrap()), Some(dead), "snapshot {n}");
            assert_eq!(PedStatus::from_bytes(ext::find(&p.ext, ext::TAG_PED_STATUS).unwrap()), Some(hp), "snapshot {n}");
            let v = &snap.vehicles[0];
            assert_eq!(VehStatus::from_bytes(ext::find(&v.ext, ext::TAG_VEH_STATUS).unwrap()), Some(st), "snapshot {n}");
            assert_eq!((v.state.flags, v.state.steering), (moving.flags, -53));
            // Looks only once.
            assert_eq!(ext::find(&p.ext, ext::TAG_PED_LOOKS).is_some(), n == 0);
            assert_eq!(ext::find(&v.ext, ext::TAG_VEH_LOOKS).is_some(), n == 0);
        }
    }

    #[test]
    fn veh_radio_passes_through_and_is_kept_for_late_joiners() {
        use gottwoapples_coop_proto::{RADIO_ENABLED, RADIO_HAS_TRACK, VehRadio, VehStatus};
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        ann.at(&mut s, on_foot(0.0), t);
        bob.at(&mut s, on_foot(1.0), t);
        let id = ann.register(&mut s, 1, car(0.0, 0xBB), t);
        let radio = VehRadio {
            flags: RADIO_ENABLED | RADIO_HAS_TRACK,
            station_hash: 0x1234_5678,
            track_list_hash: 0x2233_4455,
            track_sound_hash: 0x6677_8899,
            track_time_ms: 42_500,
            sent_server_ms: 1000,
        };
        let mut ce = Vec::new();
        ext::push(&mut ce, ext::TAG_VEH_STATUS, &VehStatus::default().to_bytes());
        ext::push(&mut ce, ext::TAG_VEH_RADIO, &radio.to_bytes());
        ann.car(&mut s, id, 1, car(0.0, 0xBB), &ce, t);
        // First snapshot relays TAG_VEH_RADIO; second snapshot keeps it even without another send.
        for n in 0..2 {
            let snap = snapshot(&s.tick(t), addr(2));
            let v = snap.vehicles.iter().find(|v| v.id == id).expect("car in snapshot");
            assert_eq!(
                VehRadio::from_bytes(ext::find(&v.ext, ext::TAG_VEH_RADIO).expect("radio ext")),
                Some(radio),
                "snapshot {n}"
            );
        }
        // A late joiner receives the retained radio state on their very first snapshot.
        let mut carl = Tc::join(&mut s, 3, "Carl", t);
        carl.at(&mut s, on_foot(2.0), t);
        let snap = snapshot(&s.tick(t), addr(3));
        let v = snap.vehicles.iter().find(|v| v.id == id).expect("car for late joiner");
        assert_eq!(
            VehRadio::from_bytes(ext::find(&v.ext, ext::TAG_VEH_RADIO).expect("radio ext")),
            Some(radio)
        );
        // Updating radio replaces the previous record.
        let off = VehRadio { flags: 0, station_hash: 0x077E_9145, ..Default::default() };
        let mut ce2 = Vec::new();
        ext::push(&mut ce2, ext::TAG_VEH_RADIO, &off.to_bytes());
        ann.car(&mut s, id, 1, car(0.0, 0xBB), &ce2, t);
        let snap2 = snapshot(&s.tick(t), addr(2));
        let v2 = snap2.vehicles.iter().find(|v| v.id == id).expect("car");
        assert_eq!(
            VehRadio::from_bytes(ext::find(&v2.ext, ext::TAG_VEH_RADIO).expect("radio ext")),
            Some(off)
        );
    }

    #[test]
    fn action_extra_and_new_act_bits_pass_through_updates_and_snapshots() {
        use gottwoapples_coop_proto::{ActionExtra, ActionState, PedStatus, act, aextra, climb_kind};
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join_new(&mut s, 1, "Ann", t);
        let mut bob = Tc::join_new(&mut s, 2, "Bob", t);
        bob.at(&mut s, on_foot(1.0), t);
        let acts = ActionState {
            flags: act::AIMING | act::AIM_HIT | act::CLIMBING | act::SPRINTING,
            aim_at: [10.0, 20.0, 3.5],
            shots: 5,
            jumps: 2,
            ..ActionState::default()
        };
        let extra = ActionExtra {
            have: aextra::CLIMB,
            climbs: 3,
            climb_kind: climb_kind::VAULT,
            climb_pos: [1.5, 2.5, 3.0],
            climb_heading_deg: 45.0,
        };
        let hp = PedStatus { health: 190.0, max_health: 200.0 };
        let mut e = Vec::new();
        ext::push(&mut e, ext::TAG_ACTIONS, &acts.to_bytes());
        ext::push(&mut e, ext::TAG_PED_STATUS, &hp.to_bytes());
        ext::push(&mut e, ext::TAG_ACTION_EXTRA, &extra.to_bytes());
        // Immediate PLAYER_UPDATE carries both TAG_ACTIONS (new bits) and TAG_ACTION_EXTRA.
        let out = ann.send(&mut s, on_foot(0.0), NOON, &e, t + Duration::from_millis(100));
        let upd = updates_to(&out, bob.addr);
        assert_eq!(upd.len(), 1);
        assert_eq!(ActionState::from_bytes(ext::find(&upd[0].ext, ext::TAG_ACTIONS).unwrap()), Some(acts));
        assert_eq!(ActionExtra::from_bytes(ext::find(&upd[0].ext, ext::TAG_ACTION_EXTRA).unwrap()), Some(extra));
        // Both first and second snapshots retain TAG_ACTION_EXTRA via keep_only.
        for n in 0..2 {
            let snap = snapshot(&s.tick(t + Duration::from_millis(150 + n * 50)), bob.addr);
            let p = snap.players.iter().find(|p| p.id == ann.id).expect("ann in snapshot");
            assert_eq!(ActionState::from_bytes(ext::find(&p.ext, ext::TAG_ACTIONS).unwrap()), Some(acts), "snapshot {n}");
            assert_eq!(ActionExtra::from_bytes(ext::find(&p.ext, ext::TAG_ACTION_EXTRA).unwrap()), Some(extra), "snapshot {n}");
        }
    }

    #[test]
    fn old_v1_builds_are_turned_away_with_a_bye_they_can_show() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let hello = v1::probe_hello(42, "Oldie").encode();
        let out = s.on_datagram(addr(1), &hello, t);
        assert_eq!(out.len(), 1);
        // Read the way a v1 trainer reads it.
        let bye = v1::CoopPacket::decode(&out[0].1).expect("a v1 packet");
        assert_eq!((bye.kind, bye.flags & v1::FLAG_SERVER), (v1::PKT_BYE, v1::FLAG_SERVER));
        assert_eq!(DisconnectReason::from_u32(bye.weapon_hash), Some(DisconnectReason::VersionMismatch));
        assert!(s.players.is_empty());
        assert!(s.log.iter().any(|l| l.contains("older") && l.contains("v1")), "{:?}", s.log);
        // Old builds go on sending STATE at 20 Hz: answered at most once a second.
        let old_state = v1::CoopPacket { kind: v1::PKT_STATE, peer_id: 42, ..v1::CoopPacket::default() }.encode();
        assert!(s.on_datagram(addr(1), &old_state, t + Duration::from_millis(500)).is_empty());
        assert_eq!(s.on_datagram(addr(1), &old_state, t + REFUSAL_EVERY + Duration::from_millis(10)).len(), 1);
        // Never answered: a v1 goodbye, or another server's packet.
        let old_bye = v1::probe_bye(43, "x").encode();
        assert!(s.on_datagram(addr(2), &old_bye, t).is_empty());
        let old_server = v1::server_state("Other", ServerInfo::default(), 1, 2, 3).encode();
        assert!(s.on_datagram(addr(3), &old_server, t).is_empty());
    }

    #[test]
    fn a_current_trainer_whose_joins_go_unanswered_is_not_called_old() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let hello = Packet::Hello(Hello { nonce: 9, name: "Andy".into(), caps: 0 }).encode();
        // Its WELCOMEs never arrive, so it resends the same HELLO every 500 ms...
        for k in 0..3u64 {
            assert_eq!(s.on_datagram(addr(1), &hello, t + Duration::from_millis(500 * k)).len(), 1);
        }
        assert_eq!(s.players.len(), 1, "the resends are the same session");
        // ...then checks for a v1 server with a v1 HELLO: no BYE, no "older trainer" line.
        let probe = v1::probe_hello(7, "Andy").encode();
        assert!(s.on_datagram(addr(1), &probe, t + Duration::from_millis(1500)).is_empty());
        assert!(!s.log.iter().any(|l| l.contains("older")), "{:?}", s.log);
        let said: Vec<_> = s.log.iter().filter(|l| l.contains("isn't getting the server's answers")).collect();
        assert_eq!(said.len(), 1, "{:?}", s.log);
        assert!(said[0].contains("Andy"));
        // A fourth resend doesn't say it again.
        s.on_datagram(addr(1), &hello, t + Duration::from_millis(2000));
        assert_eq!(s.log.iter().filter(|l| l.contains("answers aren't reaching it") || l.contains("isn't getting")).count(), 1, "{:?}", s.log);
        // A real v1 trainer from another address is still turned away as old.
        assert_eq!(s.on_datagram(addr(2), &probe, t).len(), 1);
        assert!(s.log.iter().any(|l| l.contains("older") && l.contains("v1")), "{:?}", s.log);
    }

    #[test]
    fn other_newer_versions_are_refused_in_ours() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut v3 = Packet::Hello(Hello { nonce: 1, name: "Future".into(), caps: 0 }).encode();
        v3[4] = 3;
        let out = s.on_datagram(addr(1), &v3, t);
        assert_eq!(out.len(), 1);
        assert_eq!(peek_version(&out[0].1), Some(COOP_PROTO_VER), "the client reads our version from it");
        assert_eq!(Packet::decode(&out[0].1), Ok(Packet::Kick(DisconnectReason::VersionMismatch)));
        assert!(s.players.is_empty());
        assert!(s.log.iter().any(|l| l.contains("newer") && l.contains("v3")), "{:?}", s.log);
        assert!(s.on_datagram(addr(1), &v3, t + Duration::from_millis(100)).is_empty());
        // Not ours at all: silence.
        assert!(s.on_datagram(addr(2), b"hello there, server", t).is_empty());
    }

    #[test]
    fn lead_world_goes_to_others_but_never_back_to_the_lead() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        ann.send(&mut s, on_foot(0.0), World { hour: 9, minute: 30, weather: 2 }, &[], t);
        bob.send(&mut s, on_foot(0.0), World { hour: 20, minute: 0, weather: 5 }, &[], t);
        let out = s.tick(t + Duration::from_secs(1));
        assert_eq!(snapshot(&out, addr(1)).world, None, "lead is not set back");
        let to_bob = snapshot(&out, addr(2));
        assert_eq!(to_bob.world, Some(World { hour: 9, minute: 30, weather: 2 }));
        assert_eq!(to_bob.info, ServerInfo { players: 2, max_players: 8 });
        s.command("lead bob", t);
        let out = s.tick(t + Duration::from_secs(2));
        assert_eq!(snapshot(&out, addr(1)).world, Some(World { hour: 20, minute: 0, weather: 5 }));
        assert_eq!(snapshot(&out, addr(2)).world, None);
        s.command("world off", t);
        assert_eq!(snapshot(&s.tick(t + Duration::from_secs(3)), addr(1)).world, None);
    }

    #[test]
    fn fixed_clock_runs_and_can_stop() {
        let t = Instant::now();
        let cfg = Config { world: WorldMode::Fixed, time: (6, 0), minute_secs: 2.0, weather: 3, ..Config::default() };
        let mut s = Server::new(cfg, t);
        s.tick(t + Duration::from_secs(60));
        assert_eq!(s.world(), Some(((6, 30), 3)));
        s.command("timespeed 0", t);
        s.tick(t + Duration::from_secs(600));
        assert_eq!(s.world(), Some(((6, 30), 3)));
        s.command("time 23:59", t);
        assert!(gottwoapples_coop_proto::clock_gap_minutes(s.world().unwrap().0, (0, 0)) <= 1);
    }

    #[test]
    fn full_server_turns_people_away() {
        let t = Instant::now();
        let mut s = Server::new(Config { max_players: 1, ..Config::default() }, t);
        Tc::join(&mut s, 1, "Ann", t);
        let out = s.on_datagram(addr(2), &Packet::Hello(Hello { nonce: 5, name: "Bob".into(), caps: 0 }).encode(), t);
        assert_eq!(kicks_to(&out, addr(2)), [DisconnectReason::ServerFull]);
        assert_eq!(s.players.len(), 1);
    }

    #[test]
    fn kick_ban_quit_and_timeout() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let bob = Tc::join(&mut s, 2, "Bob", t);
        Tc::join(&mut s, 3, "Bobby", t);
        assert!(s.command("kick bob", t).output[0].contains("more than one"));
        let r = s.command("ban 3", t);
        assert_eq!(kicks_to(&r.send, addr(3)), [DisconnectReason::Banned]);
        let back = s.on_datagram(addr(3), &Packet::Hello(Hello { nonce: 77, name: "Bobby".into(), caps: 0 }).encode(), t);
        assert_eq!(kicks_to(&back, addr(3)), [DisconnectReason::Banned]);
        assert_eq!(s.players.len(), 2);
        let r = s.command("kick bob", t);
        assert_eq!(kicks_to(&r.send, addr(2)), [DisconnectReason::Kicked]);
        assert_eq!(s.players.len(), 1);
        // A goodbye with the wrong session does nothing; Ann's own does.
        s.on_datagram(addr(1), &Packet::Bye { session: bob.session }.encode(), t);
        assert_eq!(s.players.len(), 1);
        ann.at(&mut s, on_foot(0.0), t);
        let out = s.tick(t + PLAYER_TIMEOUT + Duration::from_secs(1));
        assert_eq!(kicks_to(&out, addr(1)), [DisconnectReason::TimedOut]);
        assert!(s.players.is_empty());
        let mut cat = Tc::join(&mut s, 4, "Cat", t);
        s.on_datagram(cat.addr, &Packet::Bye { session: cat.session }.encode(), t);
        assert!(s.players.is_empty());
        assert!(cat.send(&mut s, on_foot(0.0), NOON, &[], t).is_empty());
    }

    #[test]
    fn stop_says_goodbye() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        Tc::join(&mut s, 1, "Ann", t);
        let r = s.command("stop", t);
        assert!(r.quit);
        assert_eq!(kicks_to(&r.send, addr(1)), [DisconnectReason::ServerStopped]);
        assert!(s.players.is_empty());
    }

    #[test]
    fn hellos_are_rate_limited_per_address() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let answered = (0..20u32)
            .filter(|n| !s.on_datagram(addr(1), &Packet::Hello(Hello { nonce: n + 1, name: "Spam".into(), caps: 0 }).encode(), t).is_empty())
            .count();
        assert_eq!(answered, HELLOS_PER_SECOND_PER_IP as usize);
        assert!(!s.on_datagram(addr(1), &Packet::Hello(Hello { nonce: 99, name: "Spam".into(), caps: 0 }).encode(), t + Duration::from_secs(1)).is_empty());
    }

    /// The capability of a build before round 2 that shares traffic (most traffic tests: the
    /// rules for those builds did not change).
    fn sharing() -> Vec<u8> {
        let mut e = Vec::new();
        ext::push(&mut e, ext::TAG_TRAFFIC, &gottwoapples_coop_proto::traffic::capability_round1(true));
        e
    }

    /// The capability of this build, sharing traffic.
    fn sharing2() -> Vec<u8> {
        let mut e = Vec::new();
        ext::push(&mut e, ext::TAG_TRAFFIC, &gottwoapples_coop_proto::traffic::capability(true));
        e
    }

    fn roles_to(out: &[Datagram], to: SocketAddr) -> Vec<TrafficRole> {
        decode_to(out, to).into_iter().filter_map(|p| if let Packet::TrafficRole(r) = p { Some(r) } else { None }).collect()
    }

    fn traffic_to(out: &[Datagram], to: SocketAddr) -> Vec<TrafficMsg> {
        decode_to(out, to).into_iter().filter_map(|p| if let Packet::Traffic(m) = p { Some(m) } else { None }).collect()
    }

    fn tcar(key: u16, x: f32, flags: u8) -> gottwoapples_coop_proto::TrafficCar {
        gottwoapples_coop_proto::TrafficCar { id: key, model: 0xCA7 + u64::from(key), pos: [x, 5.0, 0.0], flags, ..Default::default() }
    }

    fn report(s: &mut Server, p: &Tc, seq: u16, cars: Vec<gottwoapples_coop_proto::TrafficCar>, t: Instant) {
        let pkt = Packet::TrafficReport(TrafficReport { session: p.session, seq, kind: ListKind::Whole, cars, peds: Some(Vec::new()) });
        assert!(s.on_datagram(p.addr, &pkt.encode(), t).is_empty());
    }

    #[test]
    fn traffic_goes_only_to_clients_that_share_it() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        let mut ann = Tc::join(&mut s, 1, "Ann", t);
        let mut bob = Tc::join(&mut s, 2, "Bob", t);
        let mut cat = Tc::join(&mut s, 3, "Cat", t);
        ann.send(&mut s, on_foot(0.0), NOON, &sharing(), t);
        bob.at(&mut s, on_foot(10.0), t);
        let out = s.tick(t);
        assert_eq!(roles_to(&out, ann.addr)[0].role, RoleKind::Solo, "alone so far");
        // Cat arrives a second later, 50 m away: Ann was there first and owns.
        let t1 = t + Duration::from_secs(1);
        cat.send(&mut s, on_foot(50.0), NOON, &sharing(), t1);
        ann.send(&mut s, on_foot(0.0), NOON, &sharing(), t1);
        let out = s.tick(t1);
        let ann_roles = roles_to(&out, ann.addr);
        assert_eq!(ann_roles.len(), 1);
        assert!(ann_roles[0].same_assignment(&TrafficRole { role: RoleKind::Owner, owner: ann.id, members: vec![cat.id], taken: vec![], round2: true, police: true, server_stats: None }));
        assert_eq!(ann_roles[0].server_stats.map(|st| (st.cap_cars, st.cap_peds, st.budget_kbps)), Some((48, 24, 80)));
        let cat_roles = roles_to(&out, cat.addr);
        assert_eq!(cat_roles.len(), 1);
        assert!(cat_roles[0].same_assignment(&TrafficRole { role: RoleKind::Follower, owner: ann.id, members: vec![ann.id], taken: vec![], round2: true, police: true, server_stats: None }));
        assert!(roles_to(&out, bob.addr).is_empty(), "an older build is never sent a traffic packet");
        // Bob's snapshot does not carry Ann's capability record.
        let ann_entry = snapshot(&out, bob.addr).players.into_iter().find(|p| p.id == ann.id).unwrap();
        assert!(ext::find(&ann_entry.ext, ext::TAG_TRAFFIC).is_none());
        // A follower's report is not taken; the owner's goes to the follower (only).
        report(&mut s, &cat, 1, vec![tcar(1, 60.0, 0)], t1);
        assert!(s.traffic.ents.is_empty());
        report(&mut s, &ann, 1, vec![tcar(5, 20.0, 0), tcar(6, 40.0, 0)], t1);
        let t2 = t1 + TICK;
        let out = s.tick(t2);
        let got = traffic_to(&out, cat.addr);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].owner, got[0].seq, got[0].cars.len()), (ann.id, 1, 2));
        assert_eq!(got[0].cars[0].pos[0], 40.0, "nearest to the follower first");
        assert!(got[0].cars.iter().all(|c| s.traffic.has(c.id) && s.vehicle(c.id).is_none()));
        assert!(traffic_to(&out, ann.addr).is_empty() && traffic_to(&out, bob.addr).is_empty());
        // Nothing new: nothing sent; a late report: dropped.
        assert!(traffic_to(&s.tick(t2 + TICK * 2), cat.addr).is_empty());
        report(&mut s, &ann, 0, vec![], t2);
        assert_eq!(s.traffic.ents.len(), 2);
        // Cars at most 10 times a second, however often the owner reports.
        let mut sent = 0;
        for k in 0..20u32 {
            let at = t2 + TICK * (3 + k);
            report(&mut s, &ann, 2 + k as u16, vec![tcar(5, 20.0, 0)], at);
            sent += traffic_to(&s.tick(at), cat.addr).len();
        }
        assert!((9..=11).contains(&sent), "{sent} lists in a second");
        // Cat stops sharing: back on its own, and Ann too.
        cat.send(&mut s, on_foot(50.0), NOON, &ext_traffic(false), t2 + Duration::from_secs(2));
        let out = s.tick(t2 + Duration::from_secs(2));
        assert_eq!(roles_to(&out, cat.addr)[0].role, RoleKind::Solo);
        assert_eq!(roles_to(&out, ann.addr)[0].role, RoleKind::Solo);
        // Ann's traffic outlives her ownership by the grace time only.
        s.tick(t2 + Duration::from_secs(2) + traffic::TRAFFIC_GRACE + Duration::from_secs(1));
        assert!(s.traffic.ents.is_empty());
    }

    fn ext_traffic(on: bool) -> Vec<u8> {
        let mut e = Vec::new();
        ext::push(&mut e, ext::TAG_TRAFFIC, &gottwoapples_coop_proto::traffic::capability_round1(on));
        e
    }

    /// Ann owns, Cat (and Dan, when asked) follow, Ann reported cars 5 and 6: (ann, cat, dan, t).
    fn traffic_group(s: &mut Server, with_dan: bool) -> (Tc, Tc, Tc, Instant) {
        let t = Instant::now();
        let mut ann = Tc::join(s, 1, "Ann", t);
        let mut cat = Tc::join(s, 3, "Cat", t);
        let mut dan = Tc::join(s, 4, "Dan", t);
        ann.send(s, on_foot(0.0), NOON, &sharing(), t);
        s.tick(t);
        let t1 = t + Duration::from_secs(1);
        cat.send(s, on_foot(50.0), NOON, &sharing(), t1);
        if with_dan {
            dan.send(s, on_foot(70.0), NOON, &sharing(), t1);
        }
        s.tick(t1);
        report(s, &ann, 1, vec![tcar(5, 20.0, 0), tcar(6, 40.0, 0)], t1);
        (ann, cat, dan, t1)
    }

    #[test]
    fn a_traffic_car_a_player_gets_into_keeps_its_id() {
        let mut s = Server::new(Config::default(), Instant::now());
        let (mut ann, mut cat, _, t) = traffic_group(&mut s, false);
        let out = s.tick(t + TICK);
        let id5 = traffic_to(&out, cat.addr)[0].cars.iter().find(|c| c.model == 0xCA7 + 5).unwrap().id;
        // Cat gets into its copy of car 5 and registers it, saying which traffic car it was.
        let mut link = Vec::new();
        ext::push(&mut link, ext::TAG_TRAFFIC_LINK, &TrafficLink::Copy(id5).to_bytes());
        let t2 = t + TICK * 2;
        let out = cat.car(&mut s, 0, 1, car(20.0, 0xCA7 + 5), &link, t2);
        assert_eq!(assigns_to(&out, cat.addr), vec![(1, id5)], "the car keeps its id");
        assert!(!s.traffic.has(id5));
        let v = s.vehicle(id5).unwrap();
        assert_eq!((v.controller, v.owner, v.local_id), (cat.id, cat.id, 1));
        assert!(ext::find(&v.ext, ext::TAG_TRAFFIC_LINK).is_none(), "the link is not relayed");
        cat.at(&mut s, seated(20.0, id5, 0), t2);
        assert_eq!(s.vehicle(id5).unwrap().driver, cat.id);
        // Ann is told which of her cars it was, and her next report of it is skipped.
        let out = s.tick(t2 + traffic::ROLE_EVERY);
        assert_eq!(roles_to(&out, ann.addr)[0].taken, vec![(5, id5)]);
        report(&mut s, &ann, 2, vec![tcar(5, 21.0, 0), tcar(6, 40.0, 0)], t2);
        assert_eq!(s.traffic.ents.len(), 1);
        assert!(s.traffic.ents.iter().all(|e| e.key == 6));
        // Ann gets into her own car 6, by her key.
        let id6 = s.traffic.ents[0].id;
        let mut link = Vec::new();
        ext::push(&mut link, ext::TAG_TRAFFIC_LINK, &TrafficLink::OwnKey(6).to_bytes());
        let out = ann.car(&mut s, 0, 9, car(40.0, 0xCA7 + 6), &link, t2);
        assert_eq!(assigns_to(&out, ann.addr), vec![(9, id6)]);
        // A link to something that is not a traffic car (or not hers to take) gets a new id.
        let mut link = Vec::new();
        ext::push(&mut link, ext::TAG_TRAFFIC_LINK, &TrafficLink::Copy(id6).to_bytes());
        let out = cat.car(&mut s, 0, 2, car(90.0, 0xBEEF), &link, t2);
        let a = assigns_to(&out, cat.addr);
        assert!(a.len() == 1 && a[0].1 != id6 && a[0].1 != id5);
    }

    #[test]
    fn when_the_owner_leaves_the_next_owner_keeps_the_copies_ids() {
        let mut s = Server::new(Config::default(), Instant::now());
        let (ann, mut cat, mut dan, t) = traffic_group(&mut s, true);
        let out = s.tick(t + TICK);
        let shown = traffic_to(&out, dan.addr).remove(0);
        // Ann quits. Cat and Dan stay: whoever is nearer their centre owns (a tie: the lower id).
        s.on_datagram(ann.addr, &Packet::Bye { session: ann.session }.encode(), t + TICK);
        let t2 = t + TICK * 2;
        cat.send(&mut s, on_foot(50.0), NOON, &sharing(), t2);
        dan.send(&mut s, on_foot(70.0), NOON, &sharing(), t2);
        let out = s.tick(t2);
        assert_eq!(roles_to(&out, cat.addr)[0].role, RoleKind::Owner);
        assert!(roles_to(&out, dan.addr)[0].same_assignment(&TrafficRole { role: RoleKind::Follower, owner: cat.id, members: vec![cat.id], taken: vec![], round2: true, police: true, server_stats: None }));
        // Cat reports the copies it showed, by their ids: Dan's copies keep theirs.
        let adopted: Vec<_> = shown.cars.iter().map(|c| gottwoapples_coop_proto::TrafficCar { flags: gottwoapples_coop_proto::traffic::tflag::ADOPTED, ..*c }).collect();
        report(&mut s, &cat, 1, adopted, t2);
        let got = traffic_to(&s.tick(t2 + TICK * 2), dan.addr).remove(0);
        assert_eq!(got.owner, cat.id);
        let mut a: Vec<u16> = shown.cars.iter().map(|c| c.id).collect();
        let mut b: Vec<u16> = got.cars.iter().map(|c| c.id).collect();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);
        assert!(s.traffic.ents.iter().all(|e| e.owner == cat.id));
    }

    fn tped(key: u16, x: f32) -> gottwoapples_coop_proto::TrafficPed {
        gottwoapples_coop_proto::TrafficPed { id: key, model: 0x9ED + u64::from(key), pos: [x, -5.0, 0.0], ..Default::default() }
    }

    /// Ann (this build) owns, Cat (this build) and Bob (a build before round 2) follow:
    /// (ann, cat, bob, t).
    fn round2_group(s: &mut Server) -> (Tc, Tc, Tc, Instant) {
        let t = Instant::now();
        let mut ann = Tc::join(s, 1, "Ann", t);
        let mut cat = Tc::join(s, 3, "Cat", t);
        let mut bob = Tc::join(s, 2, "Bob", t);
        ann.send(s, on_foot(0.0), NOON, &sharing2(), t);
        s.tick(t);
        let t1 = t + Duration::from_secs(1);
        cat.send(s, on_foot(50.0), NOON, &sharing2(), t1);
        bob.send(s, on_foot(60.0), NOON, &sharing(), t1);
        let out = s.tick(t1);
        assert!(roles_to(&out, ann.addr)[0].round2, "the server says it knows round 2");
        assert_eq!(roles_to(&out, cat.addr)[0].role, RoleKind::Follower);
        assert_eq!(roles_to(&out, bob.addr)[0].role, RoleKind::Follower);
        (ann, cat, bob, t1)
    }

    fn send_set(s: &mut Server, p: &Tc, seq: u16, cars: &[gottwoapples_coop_proto::TrafficCar], peds: &[gottwoapples_coop_proto::TrafficPed], skip: Option<usize>, t: Instant) {
        for (i, raw) in TrafficReport::encode_set(p.session, seq, cars, Some(peds)).iter().enumerate() {
            if Some(i) != skip {
                assert!(s.on_datagram(p.addr, raw, t).is_empty());
            }
        }
    }

    #[test]
    fn older_followers_get_no_list_from_the_first_parts_of_a_new_owners_set() {
        let mut s = Server::new(Config::default(), Instant::now());
        let (ann, _cat, bob, t) = round2_group(&mut s);
        let cars: Vec<_> = (1..=40).map(|k| tcar(k, f32::from(k) * 5.0, 0)).collect();
        let peds: Vec<_> = (1..=30).map(|k| tped(k, f32::from(k) * 3.0)).collect();
        let parts = TrafficReport::encode_set(ann.session, 1, &cars, Some(&peds));
        assert!(parts.len() >= 2);
        // The new owner's first set, its last part first (the first one held up on the way):
        // Bob (an older build) is sent nothing yet. A list of what came would not be the cars
        // nearest him, and leave out the copies he shows.
        s.on_datagram(ann.addr, &parts[parts.len() - 1], t);
        let t1 = t + TICK;
        assert!(traffic_to(&s.tick(t1), bob.addr).is_empty());
        // The rest: the whole list, the 16 nearest him.
        for p in &parts[..parts.len() - 1] {
            s.on_datagram(ann.addr, p, t1);
        }
        let msgs = traffic_to(&s.tick(t1 + TICK), bob.addr);
        assert_eq!(msgs.len(), 1);
        let mut xs: Vec<f32> = msgs[0].cars.iter().map(|c| c.pos[0]).collect();
        xs.sort_by(f32::total_cmp);
        assert_eq!((msgs[0].kind, xs.len(), xs[0], xs[15]), (ListKind::Whole, 16, 20.0, 95.0), "Bob is at 60 m");
        // From then on each report counts again, parts included.
        let upd = Packet::TrafficReport(TrafficReport { session: ann.session, seq: 2, kind: ListKind::Partial, cars: vec![tcar(12, 61.0, 0)], peds: None });
        s.on_datagram(ann.addr, &upd.encode(), t1 + TICK);
        assert_eq!(traffic_to(&s.tick(t1 + TICK * 3), bob.addr).len(), 1);
    }

    #[test]
    fn round2_followers_get_whole_sets_and_updates_and_older_builds_whole_lists() {
        let mut s = Server::new(Config::default(), Instant::now());
        let (ann, cat, bob, t) = round2_group(&mut s);
        let cars: Vec<_> = (1..=56).map(|k| tcar(k, f32::from(k) * 5.0, 0)).collect();
        let peds: Vec<_> = (1..=30).map(|k| tped(k, f32::from(k) * 3.0)).collect();
        send_set(&mut s, &ann, 1, &cars, &peds, None, t);
        assert_eq!(s.traffic.ents.len(), 48 + 24, "the server keeps the caps (the nearest the owner sent)");
        let t1 = t + TICK;
        let out = s.tick(t1);
        // Cat: a set in parts, nearest to Cat first, up to the caps.
        let msgs = traffic_to(&out, cat.addr);
        assert!(msgs.len() >= 2 && msgs.iter().all(|m| matches!(m.kind, ListKind::Part { .. })));
        let mut asm = gottwoapples_coop_proto::traffic::SetAssembler::default();
        let mut set = None;
        for m in &msgs {
            let ListKind::Part { part, parts } = m.kind else { unreachable!() };
            set = set.or(asm.add(m.seq, part, parts, m.cars.clone(), m.peds.clone()));
        }
        let (c, p) = set.expect("the whole set");
        assert_eq!((c.len(), p.as_ref().map(Vec::len)), (48, Some(24)));
        assert_eq!(c[0].pos[0], 50.0, "nearest to Cat first");
        // Bob: one whole list of 16 + 12, as before.
        let msgs = traffic_to(&out, bob.addr);
        assert_eq!(msgs.len(), 1);
        assert_eq!((msgs[0].kind, msgs[0].cars.len(), msgs[0].peds.as_ref().map(Vec::len)), (ListKind::Whole, 16, Some(12)));
        // An update moves two cars near Cat and one far off; Cat gets the near ones only, 50 ms
        // later; Bob nothing until his 100 ms are up.
        let upd = Packet::TrafficReport(TrafficReport {
            session: ann.session,
            seq: 2,
            kind: ListKind::Partial,
            cars: vec![tcar(10, 51.0, 0), tcar(11, 56.0, 0), tcar(40, 400.0, 0)],
            peds: None,
        });
        s.on_datagram(ann.addr, &upd.encode(), t1);
        let t2 = t1 + TICK;
        let out = s.tick(t2);
        let got = traffic_to(&out, cat.addr);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, ListKind::Partial);
        let mut xs: Vec<f32> = got[0].cars.iter().map(|c| c.pos[0]).collect();
        xs.sort_by(f32::total_cmp);
        assert_eq!(xs, vec![51.0, 56.0], "only what moved, near Cat");
        assert!(traffic_to(&out, bob.addr).is_empty());
        let seq_update = got[0].seq;
        // A set with a part lost removes nothing (car 1 left it, but the set never completed);
        // the parts that came move what they carry. The next whole set does remove it.
        let fewer: Vec<_> = cars[1..].to_vec();
        send_set(&mut s, &ann, 3, &fewer, &peds, Some(1), t2);
        assert!(s.traffic.ents.iter().any(|e| e.key == 1 && e.owner == ann.id));
        let t3 = t2 + TICK;
        let out = s.tick(t3);
        assert!(traffic_to(&out, cat.addr).iter().all(|m| m.kind == ListKind::Partial && gottwoapples_coop_proto::seq_newer(m.seq, seq_update)));
        send_set(&mut s, &ann, 4, &fewer, &peds, None, t3);
        assert!(!s.traffic.ents.iter().any(|e| e.key == 1 && e.body.pos()[1] == 5.0 && e.owner == ann.id));
        let out = s.tick(t3 + Duration::from_millis(100));
        assert!(traffic_to(&out, cat.addr).iter().any(|m| matches!(m.kind, ListKind::Part { .. })));
        // An older set's parts are dropped.
        send_set(&mut s, &ann, 2, &cars, &peds, None, t3);
        assert!(!s.traffic.ents.iter().any(|e| e.key == 1 && e.body.pos()[1] == 5.0 && e.owner == ann.id));
    }

    #[test]
    fn hits_from_a_follower_reach_the_owner_with_its_key_and_the_attacker() {
        use gottwoapples_coop_proto::traffic::hit;
        let mut s = Server::new(Config::default(), Instant::now());
        let (ann, cat, bob, t) = round2_group(&mut s);
        send_set(&mut s, &ann, 1, &[tcar(7, 40.0, 0)], &[tped(3, 45.0)], None, t);
        let ped = s.traffic.ents.iter().find(|e| !e.body.is_car()).unwrap().id;
        let car = s.traffic.ents.iter().find(|e| e.body.is_car()).unwrap().id;
        let h = |id: u16, car: bool, kind: u8, seq: u16| gottwoapples_coop_proto::TrafficHit { id, car, kind, seq, ..Default::default() };
        let send = |s: &mut Server, p: &Tc, hits: Vec<gottwoapples_coop_proto::TrafficHit>, t: Instant| {
            s.on_datagram(p.addr, &Packet::TrafficHits(TrafficHits { session: p.session, hits }).encode(), t)
        };
        let hits_to = |out: &[Datagram], to: SocketAddr| -> Vec<gottwoapples_coop_proto::TrafficHit> {
            decode_to(out, to).into_iter().filter_map(|p| if let Packet::TrafficHits(h) = p { Some(h.hits) } else { None }).flatten().collect()
        };
        let out = send(&mut s, &cat, vec![h(ped, false, hit::KILLED, 1), h(car, true, hit::EXPLODED, 2), h(car, false, hit::KILLED, 3), h(999, true, hit::DAMAGED, 4)], t);
        let got = hits_to(&out, ann.addr);
        assert_eq!(got.len(), 2, "the wrong kind and an unknown id are dropped: {got:?}");
        assert_eq!((got[0].id, got[0].car, got[0].kind, got[0].attacker, got[0].seq), (3, false, hit::KILLED, cat.id, 1));
        assert_eq!((got[1].id, got[1].car, got[1].kind, got[1].attacker), (7, true, hit::EXPLODED, cat.id));
        assert!(hits_to(&out, cat.addr).is_empty() && hits_to(&out, bob.addr).is_empty());
        assert_eq!((s.players[1].traffic.hits_passed, s.players[1].traffic.hits_dropped), (2, 2));
        // The owner itself cannot send hits; a follower far from the copy cannot either.
        assert!(hits_to(&send(&mut s, &ann, vec![h(ped, false, hit::KILLED, 9)], t), ann.addr).is_empty());
        let mut far = Tc { ..cat };
        far.send(&mut s, on_foot(50.0), NOON, &sharing2(), t);
        s.players[1].state.as_mut().unwrap().pos = [400.0, 0.0, 0.0];
        assert!(hits_to(&send(&mut s, &far, vec![h(ped, false, hit::KILLED, 10)], t), ann.addr).is_empty());
        s.players[1].state.as_mut().unwrap().pos = [50.0, 0.0, 0.0];
        // At most 30 hits a second from one follower.
        let t2 = t + Duration::from_secs(2);
        let many: Vec<_> = (0..32).map(|k| h(ped, false, hit::DAMAGED, 100 + k)).collect();
        let n1 = hits_to(&send(&mut s, &cat, many.clone(), t2), ann.addr).len();
        let n2 = hits_to(&send(&mut s, &cat, many, t2), ann.addr).len();
        assert_eq!(n1 + n2, traffic::HITS_PER_SECOND as usize);
        // A whole-list owner (a build before round 2) is never sent hits.
        s.players[0].traffic.round2 = false;
        assert!(hits_to(&send(&mut s, &cat, vec![h(ped, false, hit::KILLED, 11)], t2 + Duration::from_secs(1)), ann.addr).is_empty());
    }

    fn dispatch_to(out: &[Datagram], to: SocketAddr) -> Vec<TrafficMsg> {
        decode_to(out, to).into_iter().filter_map(|p| if let Packet::Dispatch(m) = p { Some(m) } else { None }).collect()
    }

    fn send_dispatch(s: &mut Server, p: &Tc, seq: u16, cars: &[gottwoapples_coop_proto::TrafficCar], peds: &[gottwoapples_coop_proto::TrafficPed], t: Instant) {
        for raw in TrafficReport::encode_dispatch_set(p.session, seq, cars, peds) {
            assert!(s.on_datagram(p.addr, &raw, t).is_empty());
        }
    }

    #[test]
    fn a_followers_police_go_to_the_others_near_with_looks_and_hits_come_back() {
        use gottwoapples_coop_proto::traffic::{hit, tflag};
        let mut s = Server::new(Config::default(), Instant::now());
        let (ann, cat, bob, t) = round2_group(&mut s);
        // Ann owns the traffic: a plain car and a patrol car with a look.
        let look = gottwoapples_coop_proto::TrafficLook::new(0xB1, 0xC2, &[(1, 2), (3, 4)]);
        let patrol = gottwoapples_coop_proto::TrafficCar { flags: tflag::LAW | tflag::HAS_LOOK, siren: 1, look: Some(look), ..tcar(8, 30.0, 0) };
        send_set(&mut s, &ann, 1, &[tcar(7, 20.0, 0), patrol], &[], None, t);
        // Cat (a follower) is wanted: two units and an officer, the look on one car.
        let unit = |k: u16, x: f32| gottwoapples_coop_proto::TrafficCar {
            flags: tflag::LAW | tflag::DISPATCHED | tflag::HAS_LOOK | tflag::HAS_DRIVER,
            siren: 2,
            ..tcar(k, x, 0)
        };
        let officer = gottwoapples_coop_proto::TrafficPed { flags: tflag::LAW | tflag::DISPATCHED, ..tped(40, 52.0) };
        send_dispatch(&mut s, &cat, 1, &[gottwoapples_coop_proto::TrafficCar { look: Some(look), ..unit(30, 60.0) }, unit(31, 70.0)], &[officer], t);
        assert_eq!(s.traffic.dispatch_count(cat.id), 3);
        let t1 = t + TICK;
        let out = s.tick(t1);
        let got = dispatch_to(&out, ann.addr);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].owner, got[0].cars.len(), got[0].peds.as_ref().map(Vec::len)), (cat.id, 2, Some(1)));
        let with_look = got[0].cars.iter().find(|c| c.look.is_some()).expect("the look goes with the first set");
        assert_eq!((with_look.siren, with_look.look), (2, Some(look)));
        assert!(dispatch_to(&out, cat.addr).is_empty(), "nobody gets their own units back");
        assert!(dispatch_to(&out, bob.addr).is_empty(), "an older build never gets dispatch packets");
        // Traffic never carries them; Cat gets the patrol's look and siren, Bob neither look.
        let cat_traffic: Vec<_> = traffic_to(&out, cat.addr).into_iter().flat_map(|m| m.cars).collect();
        assert!(cat_traffic.iter().all(|c| c.flags & tflag::DISPATCHED == 0) && cat_traffic.len() == 2);
        assert!(cat_traffic.iter().any(|c| c.look == Some(look) && c.siren == 1));
        assert!(traffic_to(&out, bob.addr).iter().flat_map(|m| m.cars.iter()).all(|c| c.look.is_none()));
        // Nothing new: nothing sent. The next set (no look in it) goes without the look, which
        // Ann had a moment ago; the flag stays.
        assert!(dispatch_to(&s.tick(t1 + TICK), ann.addr).is_empty());
        send_dispatch(&mut s, &cat, 2, &[unit(30, 61.0), unit(31, 71.0)], &[officer], t1);
        let t2 = t1 + Duration::from_millis(100);
        let got = dispatch_to(&s.tick(t2), ann.addr);
        assert_eq!(got.len(), 1);
        assert!(got[0].cars.iter().all(|c| c.look.is_none() && c.flags & tflag::HAS_LOOK != 0));
        // Ann (the traffic owner) shoots the officer: the hit goes to Cat with Cat's key.
        let id = got[0].peds.as_ref().unwrap()[0].id;
        let hit_pkt = Packet::TrafficHits(TrafficHits {
            session: ann.session,
            hits: vec![gottwoapples_coop_proto::TrafficHit { id, car: false, kind: hit::KILLED, seq: 1, ..Default::default() }],
        });
        let out = s.on_datagram(ann.addr, &hit_pkt.encode(), t2);
        let hits: Vec<_> = decode_to(&out, cat.addr).into_iter().filter_map(|p| if let Packet::TrafficHits(h) = p { Some(h.hits) } else { None }).flatten().collect();
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].id, hits[0].attacker, hits[0].kind), (40, ann.id, hit::KILLED));
        // Cat cannot hit its own units.
        let own = Packet::TrafficHits(TrafficHits {
            session: cat.session,
            hits: vec![gottwoapples_coop_proto::TrafficHit { id, car: false, kind: hit::KILLED, seq: 2, ..Default::default() }],
        });
        assert!(s.on_datagram(cat.addr, &own.encode(), t2).is_empty());
        // A player 400 m away gets none; Bob (no police) may not report any.
        s.players[0].state.as_mut().unwrap().pos = [500.0, 0.0, 0.0];
        send_dispatch(&mut s, &cat, 3, &[unit(30, 62.0)], &[], t2);
        assert!(dispatch_to(&s.tick(t2 + Duration::from_millis(100)), ann.addr).is_empty());
        send_dispatch(&mut s, &bob, 1, &[unit(30, 62.0)], &[], t2);
        assert_eq!(s.traffic.dispatch_count(bob.id), 0);
        // An empty set clears them; they also go after the grace time.
        send_dispatch(&mut s, &cat, 4, &[], &[], t2);
        assert_eq!(s.traffic.dispatch_count(cat.id), 0);
        let r = s.command("traffic", t2);
        assert!(r.output.iter().any(|l| l.contains("dispatch sets")), "{:?}", r.output);
    }

    #[test]
    fn a_followers_byte_budget_drops_updates_before_sets() {
        let cfg = Config { traffic_kbps: 8, ..Config::default() };
        let mut s = Server::new(cfg, Instant::now());
        let (ann, cat, _bob, t) = round2_group(&mut s);
        let cars: Vec<_> = (1..=32).map(|k| tcar(k, 30.0 + f32::from(k), 0)).collect();
        let peds: Vec<_> = (1..=24).map(|k| tped(k, 40.0 + f32::from(k))).collect();
        let (mut sets, mut updates, mut bytes) = (0, 0, 0usize);
        let mut seq = 0u16;
        for k in 0..60u32 {
            let at = t + TICK * k;
            seq = seq.wrapping_add(1);
            if k % 2 == 0 {
                send_set(&mut s, &ann, seq, &cars, &peds, None, at);
            } else {
                let moved: Vec<_> = cars.iter().map(|c| gottwoapples_coop_proto::TrafficCar { pos: [c.pos[0] + k as f32 * 0.1, 5.0, 0.0], ..*c }).collect();
                let raw = Packet::TrafficReport(TrafficReport { session: ann.session, seq, kind: ListKind::Partial, cars: moved, peds: None }).encode();
                s.on_datagram(ann.addr, &raw, at);
            }
            let out = s.tick(at);
            for (to, b) in &out {
                if *to != cat.addr {
                    continue;
                }
                match Packet::decode(b) {
                    Ok(Packet::Traffic(m)) => {
                        bytes += b.len();
                        match m.kind {
                            ListKind::Part { part: 0, .. } => sets += 1,
                            ListKind::Partial => updates += 1,
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
        // Three seconds at 8 KB/s, starting with 16 KB: about 40 KB at most.
        assert!(bytes <= 16_000 + 3 * 8_000 + 3_000, "{bytes} bytes");
        assert!(sets >= 8, "sets keep coming: {sets}");
        let f = &s.players.iter().find(|p| p.id == cat.id).unwrap().traffic;
        assert!(f.dropped_updates > f.dropped_sets, "updates go first: {} updates, {} sets dropped ({updates} updates sent)", f.dropped_updates, f.dropped_sets);
        // With the default budget nothing is dropped.
        let mut s = Server::new(Config::default(), Instant::now());
        let (ann, cat, _bob, t) = round2_group(&mut s);
        for k in 0..20u32 {
            let at = t + TICK * k;
            send_set(&mut s, &ann, k as u16 + 1, &cars, &peds, None, at);
            s.tick(at);
        }
        let f = &s.players.iter().find(|p| p.id == cat.id).unwrap().traffic;
        assert_eq!((f.dropped_sets, f.dropped_updates), (0, 0));
        assert!(f.sent_bytes > 0);
    }

    #[test]
    fn partial_update_mid_set_does_not_drop_inflight_parts_and_never_carries_looks() {
        use gottwoapples_coop_proto::traffic::tflag;
        let mut s = Server::new(Config::default(), Instant::now());
        let (ann, cat, _bob, t) = round2_group(&mut s);
        let look = gottwoapples_coop_proto::TrafficLook::new(0xB1, 0xC2, &[(1, 2), (3, 4)]);
        let mut cars: Vec<_> = (1..=28).map(|k| tcar(k, 20.0 + f32::from(k) * 2.0, 0)).collect();
        cars[0].flags |= tflag::LAW | tflag::HAS_LOOK;
        cars[0].siren = 2;
        cars[0].look = Some(look);
        let peds: Vec<_> = (1..=10).map(|k| tped(k, 30.0 + f32::from(k))).collect();

        // Establish initial set seq = 1.
        send_set(&mut s, &ann, 1, &cars, &peds, None, t);
        assert_eq!(s.traffic.ents.iter().filter(|e| e.body.is_car()).count(), 28);
        let t1 = t + TICK;
        let _ = s.tick(t1);

        // Set seq = 2 drops car 28 and adds car 29; split into multiple parts.
        let mut next_cars = cars[..27].to_vec();
        next_cars.push(tcar(29, 21.0, 0));
        let parts = TrafficReport::encode_set(ann.session, 2, &next_cars, Some(&peds));
        assert!(parts.len() >= 2, "set must span multiple parts");

        // Part 0 of seq = 2 arrives, then Partial seq = 3 arrives BEFORE Part 1 of seq = 2!
        s.on_datagram(ann.addr, &parts[0], t1);
        let upd_car = gottwoapples_coop_proto::TrafficCar { pos: [45.0, 5.0, 0.0], ..cars[0] };
        let partial = Packet::TrafficReport(TrafficReport {
            session: ann.session,
            seq: 3,
            kind: ListKind::Partial,
            cars: vec![upd_car],
            peds: None,
        })
        .encode();
        s.on_datagram(ann.addr, &partial, t1 + Duration::from_millis(20));

        // Now deliver the remaining parts of seq = 2: MUST NOT be dropped by Partial seq = 3!
        for raw in &parts[1..] {
            s.on_datagram(ann.addr, raw, t1 + Duration::from_millis(30));
        }
        assert!(s.traffic.ents.iter().any(|e| e.key == 29 && e.body.is_car()), "set seq=2 completed despite Partial seq=3");
        assert!(!s.traffic.ents.iter().any(|e| e.key == 28 && e.body.is_car()), "car 28 retired when set seq=2 completed");

        // Stale Partial seq = 1 arriving after set seq = 2 is dropped.
        let stale = Packet::TrafficReport(TrafficReport {
            session: ann.session,
            seq: 1,
            kind: ListKind::Partial,
            cars: vec![tcar(2, 999.0, 0)],
            peds: None,
        })
        .encode();
        s.on_datagram(ann.addr, &stale, t1 + Duration::from_millis(35));
        assert_ne!(s.traffic.ents.iter().find(|e| e.key == 2 && e.body.is_car()).unwrap().body.pos()[0], 999.0);

        // Verify server NEVER attaches TrafficLook to outgoing ListKind::Partial updates,
        // even after LOOK_EVERY_MS has elapsed and the car's look is due.
        let t2 = t1 + Duration::from_secs(3);
        let moved_cop = gottwoapples_coop_proto::TrafficCar { pos: [52.0, 5.0, 0.0], look: Some(look), ..cars[0] };
        let partial2 = Packet::TrafficReport(TrafficReport {
            session: ann.session,
            seq: 4,
            kind: ListKind::Partial,
            cars: vec![moved_cop],
            peds: None,
        })
        .encode();
        // Flush any pending set first so the next tick sends a Partial update.
        let _ = s.tick(t1 + Duration::from_millis(120));
        s.on_datagram(ann.addr, &partial2, t2);
        let out = s.tick(t2 + TICK);
        let updates: Vec<_> = traffic_to(&out, cat.addr).into_iter().filter(|m| m.kind == ListKind::Partial).collect();
        assert_eq!(updates.len(), 1);
        assert!(updates[0].cars.iter().all(|c| c.look.is_none()), "Partial updates must never carry TrafficLook");
        assert!(updates[0].cars.iter().any(|c| c.flags & tflag::HAS_LOOK != 0), "HAS_LOOK flag stays intact");
    }

    #[test]
    fn server_grace_rescues_ids_without_cap_drops_and_logs_traffic_counters() {
        let cfg = Config { traffic_cars: 2, traffic_grace_ms: 3000, ..Config::default() };
        let mut s = Server::new(cfg, Instant::now());
        let (mut ann, mut cat, mut bob, t) = round2_group(&mut s);

        // Full cap (2 cars): keys 1 and 2.
        send_set(&mut s, &ann, 1, &[tcar(1, 20.0, 0), tcar(2, 40.0, 0)], &[], None, t);
        let out = s.tick(t + TICK);
        let first: Vec<_> = traffic_to(&out, cat.addr).into_iter().flat_map(|m| m.cars).collect();
        assert_eq!(first.len(), 2);
        let id1 = first.iter().find(|c| c.model == 0xCA7 + 1).unwrap().id;

        // Swap car 1 out and car 3 in at full cap: car 3 enters immediately, car 1 goes to grace.
        let t1 = t + Duration::from_millis(200);
        send_set(&mut s, &ann, 2, &[tcar(2, 40.0, 0), tcar(3, 45.0, 0)], &[], None, t1);
        assert_eq!(s.traffic.stats.cap_drops, 0);
        assert_eq!(s.traffic.stats.evictions, 1);
        assert_eq!(s.traffic.dormant_count(ann.id), 1);
        let out = s.tick(t1 + TICK);
        let second: Vec<_> = traffic_to(&out, cat.addr).into_iter().flat_map(|m| m.cars).collect();
        assert_eq!(second.len(), 2);
        assert!(second.iter().any(|c| c.model == 0xCA7 + 3), "replacement car entered on same cycle");

        // Car 1 returns 1 s later (within 3 s grace) -> rescued under the exact same server id!
        let t2 = t1 + Duration::from_secs(1);
        send_set(&mut s, &ann, 3, &[tcar(1, 21.0, 0), tcar(2, 40.0, 0)], &[], None, t2);
        assert_eq!(s.traffic.stats.grace_rescues, 1);
        let out = s.tick(t2 + TICK);
        let third: Vec<_> = traffic_to(&out, cat.addr).into_iter().flat_map(|m| m.cars).collect();
        assert_eq!(third.iter().find(|c| c.model == 0xCA7 + 1).unwrap().id, id1, "car 1 came back under the same server id");

        // `traffic` console command reports totals.
        let cmd = s.command("traffic", t2 + TICK);
        assert!(cmd.output.iter().any(|l| l.contains("Traffic totals:") && l.contains("1 grace rescues") && l.contains("0 cap drops")), "{:?}", cmd.output);

        // Advance 30 s while keeping players alive -> server logs periodic Traffic stats line.
        s.log.clear();
        let mut at = t2 + Duration::from_secs(5);
        for _ in 0..7 {
            ann.send(&mut s, on_foot(0.0), NOON, &sharing2(), at);
            cat.send(&mut s, on_foot(50.0), NOON, &sharing2(), at);
            bob.send(&mut s, on_foot(60.0), NOON, &sharing(), at);
            s.tick(at);
            at += Duration::from_secs(5);
        }
        assert!(
            s.log.iter().any(|l| l.starts_with("Traffic stats") && l.contains("evicted") && l.contains("rescued") && l.contains("cap-dropped") && l.contains("followers:")),
            "expected periodic Traffic stats log line, got: {:?}",
            s.log
        );
    }

    #[test]
    fn traffic_role_carries_live_server_stats_without_spamming() {
        let cfg = Config { traffic_cars: 2, traffic_peds: 4, traffic_kbps: 80, traffic_grace_ms: 3000, ..Config::default() };
        let mut s = Server::new(cfg, Instant::now());
        let (ann, cat, _, t) = round2_group(&mut s);

        // Sending 3 cars against cap 2 triggers 1 cap drop; counter change alone must not emit an
        // early role packet before ROLE_EVERY.
        send_set(&mut s, &ann, 1, &[tcar(1, 10.0, 0), tcar(2, 20.0, 0), tcar(3, 30.0, 0)], &[], None, t);
        let out_early = s.tick(t + TICK);
        assert!(roles_to(&out_early, ann.addr).is_empty(), "stats delta alone does not spam role packets");
        assert!(roles_to(&out_early, cat.addr).is_empty());

        // Swap car 1 out and back in to record 1 eviction + 1 grace rescue.
        let t1 = t + Duration::from_millis(120);
        send_set(&mut s, &ann, 2, &[tcar(2, 20.0, 0), tcar(4, 25.0, 0)], &[], None, t1);
        let t2 = t + Duration::from_millis(240);
        send_set(&mut s, &ann, 3, &[tcar(1, 11.0, 0), tcar(2, 20.0, 0)], &[], None, t2);

        // After ROLE_EVERY, both owner and follower receive fresh server_stats in TrafficRole.
        let out = s.tick(t + traffic::ROLE_EVERY + TICK);
        let ann_st = roles_to(&out, ann.addr)[0].server_stats.expect("owner gets server_stats");
        let cat_st = roles_to(&out, cat.addr)[0].server_stats.expect("follower gets server_stats");
        assert_eq!((ann_st.cap_cars, ann_st.cap_peds, ann_st.budget_kbps), (2, 4, 80));
        assert_eq!((ann_st.live_cars, ann_st.live_peds, ann_st.dormant), (2, 0, 1));
        assert_eq!((ann_st.cap_drops, ann_st.evictions, ann_st.grace_rescues), (1, 2, 1));
        assert_eq!((cat_st.cap_cars, cat_st.cap_peds, cat_st.budget_kbps), (2, 4, 80));
        assert_eq!((cat_st.cap_drops, cat_st.evictions, cat_st.grace_rescues), (1, 2, 1));
    }
}
