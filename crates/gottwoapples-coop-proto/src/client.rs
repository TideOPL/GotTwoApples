// SPDX-License-Identifier: GPL-3.0-or-later
//! The client side of protocol v2, without sockets: [`Client`] joins, numbers what you send,
//! remembers which cars the server assigned, estimates the server clock and recognises a server of
//! another version; [`Interpolator`] draws others smoothly in the past. The trainer and test bots
//! move the bytes themselves.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::time::{Duration, Instant};

use crate::{
    COOP_PROTO_VER, DecodeError, DisconnectReason, Hello, MAX_PLAYER_RATE, Packet, PlayerState, PlayerUpdate, Snapshot, StateMsg, TICK_RATE,
    TrafficCar, TrafficHit, TrafficHits, TrafficMsg, TrafficPed, TrafficReport, TrafficRole, VehicleMsg, VehicleState, Welcome, World, caps,
    LifeEvent, LifeEvents, MAX_LIFE_EVENTS,
    v1, version_mismatch_message,
};

/// How often an unanswered `HELLO` is sent again.
pub const HELLO_EVERY: Duration = Duration::from_millis(500);
/// `HELLO`s sent before giving up.
pub const HELLO_TRIES: u32 = 10;
/// Unanswered `HELLO`s after which a v1 probe goes with each one.
pub const V1_PROBE_AFTER: u32 = 3;
/// The server is given up on after this long without a packet.
pub const SERVER_SILENCE: Duration = Duration::from_secs(10);
/// A player or car missing from snapshots this long is gone (out of range or removed).
pub const ENTITY_TIMEOUT: Duration = Duration::from_secs(1);
/// How far in the past others are drawn: two snapshot intervals.
pub const RENDER_DELAY_MS: i64 = 2 * 1000 / TICK_RATE as i64;
/// Snapshots the clock estimate looks back over.
pub const CLOCK_SAMPLES: usize = 40;

/// A random non-zero number (no dependencies: the standard library's per-process hash keys).
pub fn random_u32() -> u32 {
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(Instant::now().elapsed().as_nanos());
    if let Ok(t) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        h.write_u128(t.as_nanos());
    }
    let v = h.finish();
    ((v >> 32) as u32 ^ v as u32).max(1)
}

/// Why the client is no longer connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Closed {
    /// The server refused the join or disconnected us.
    Server(DisconnectReason),
    /// The server speaks another protocol version.
    Version { server: u8 },
    /// No answer to any `HELLO`.
    NoReply,
    /// Nothing heard from the server for [`SERVER_SILENCE`].
    Silent,
    /// We left.
    Left,
}

impl Closed {
    /// Plain text for the player (a toast).
    pub fn message(&self) -> String {
        match self {
            Self::Server(r) => r.message().to_owned(),
            Self::Version { server } => version_mismatch_message(COOP_PROTO_VER, *server),
            Self::NoReply => "No reply from the server. Check the address, or that it is running.".to_owned(),
            Self::Silent => "Lost the connection to the server.".to_owned(),
            Self::Left => "You left the server.".to_owned(),
        }
    }
}

/// What a received packet or the passing of time meant.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientEvent {
    Joined(Welcome),
    Closed(Closed),
    /// The car registered with `local_id` is `vehicle_id` on the server.
    Assigned { local_id: u16, vehicle_id: u16 },
    Snapshot(Snapshot),
    /// The group owner's traffic (only sent to clients that said they know traffic packets).
    Traffic(TrafficMsg),
    /// Our traffic role.
    TrafficRole(TrafficRole),
    /// Hits other players made on our traffic (round 2: only sent to builds that know it).
    TrafficHits(TrafficHits),
    /// Police: another player's dispatched units (`owner` is that player).
    Dispatch(TrafficMsg),
    /// Another player's state, passed on by the server the moment it arrived (only when our
    /// `HELLO` asked for them: [`Client::with_caps`]).
    PlayerUpdate(PlayerUpdate),
    /// Kill / wreck events another player saw (`from`), passed on by the server (only when our
    /// `HELLO` asked for them).
    Life(LifeEvents),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Joining,
    Joined,
    Closed,
}

/// One connection to a server, without the socket.
///
/// Call [`Client::poll`] every frame and send what [`Client::take_outgoing`] returns; hand every
/// datagram from the server to [`Client::receive`]; once joined, send [`Client::state`] packets at
/// [`Client::player_rate`] a second and [`Client::vehicle`] packets every tick.
pub struct Client {
    name: String,
    /// What our `HELLO` asks for ([`caps`]).
    caps: u8,
    nonce: u32,
    probe_id: u32,
    phase: Phase,
    closed: Option<Closed>,
    hellos: u32,
    last_hello: Option<Instant>,
    last_rx: Option<Instant>,
    welcome: Option<Welcome>,
    seq: u16,
    traffic_seq: u16,
    dispatch_seq: u16,
    vehicle_seq: HashMap<u32, u16>,
    assigned: HashMap<u16, u16>,
    probed_v1: bool,
    out: Vec<Vec<u8>>,
    /// The server-clock estimate, fed by every snapshot.
    pub clock: ServerClock,
}

impl Client {
    pub fn new(name: &str, now: Instant) -> Self {
        Self {
            name: name.to_owned(),
            caps: caps::PLAYER_UPDATES | caps::LIFE_EVENTS,
            nonce: random_u32(),
            probe_id: random_u32(),
            phase: Phase::Joining,
            closed: None,
            hellos: 0,
            last_hello: None,
            last_rx: None,
            welcome: None,
            seq: 0,
            traffic_seq: 0,
            dispatch_seq: 0,
            vehicle_seq: HashMap::new(),
            assigned: HashMap::new(),
            probed_v1: false,
            out: Vec::new(),
            clock: ServerClock::new(now),
        }
    }

    /// The same client asking for `caps` ([`caps`] bits) in its `HELLO` instead of everything
    /// this build knows (0 = act as a build before them: test bots of an "older build").
    pub fn with_caps(mut self, caps: u8) -> Self {
        self.caps = caps;
        self
    }

    /// What our `HELLO` asks for.
    pub fn caps(&self) -> u8 {
        self.caps
    }

    pub fn is_joined(&self) -> bool {
        self.phase == Phase::Joined
    }

    /// The server passes other players' states on to us at once ([`ClientEvent::PlayerUpdate`]):
    /// we asked, and its `WELCOME` says it does.
    pub fn player_updates(&self) -> bool {
        self.caps & caps::PLAYER_UPDATES != 0 && self.welcome.as_ref().is_some_and(|w| w.caps & caps::PLAYER_UPDATES != 0)
    }

    /// The server takes and passes on kill / wreck events, and our `HELLO` asked for them: send
    /// ours ([`Client::life_events`]).
    pub fn life_events_on(&self) -> bool {
        self.caps & caps::LIFE_EVENTS != 0 && self.welcome.as_ref().is_some_and(|w| w.caps & caps::LIFE_EVENTS != 0)
    }

    /// How many `STATE`s a second to send: the rate the server asks for when it passes them on at
    /// once (and we know about that), else its tick rate (an older server only uses one per tick).
    pub fn player_rate(&self) -> u8 {
        match &self.welcome {
            Some(w) if self.caps & caps::PLAYER_UPDATES != 0 && w.caps & caps::PLAYER_UPDATES != 0 && w.player_rate > 0 => {
                w.player_rate.min(MAX_PLAYER_RATE)
            }
            Some(w) => w.tick_rate.max(1),
            None => TICK_RATE,
        }
    }

    /// Why the connection ended, once it has.
    pub fn closed(&self) -> Option<&Closed> {
        self.closed.as_ref()
    }

    /// The server's answer to our `HELLO`.
    pub fn welcome(&self) -> Option<&Welcome> {
        self.welcome.as_ref()
    }

    /// Our player id on the server (the controller id of the cars we simulate).
    pub fn player_id(&self) -> Option<u16> {
        self.welcome.as_ref().map(|w| w.player_id)
    }

    /// The vehicle id the server gave the car we registered as `local_id`.
    pub fn vehicle_id_for(&self, local_id: u16) -> Option<u16> {
        self.assigned.get(&local_id).copied()
    }

    /// Packets to send now (`HELLO`s, a v1 probe and its `BYE`).
    pub fn take_outgoing(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.out)
    }

    fn close(&mut self, why: Closed) -> Option<ClientEvent> {
        if self.phase == Phase::Closed {
            return None;
        }
        self.phase = Phase::Closed;
        self.closed = Some(why.clone());
        Some(ClientEvent::Closed(why))
    }

    /// Resends `HELLO` while joining and notices when the server goes quiet.
    pub fn poll(&mut self, now: Instant) -> Option<ClientEvent> {
        match self.phase {
            Phase::Closed => None,
            Phase::Joining => {
                if self.last_hello.is_some_and(|t| now.duration_since(t) < HELLO_EVERY) {
                    return None;
                }
                if self.hellos >= HELLO_TRIES {
                    return self.close(Closed::NoReply);
                }
                self.hellos += 1;
                self.last_hello = Some(now);
                self.out.push(Packet::Hello(Hello { nonce: self.nonce, name: self.name.clone(), caps: self.caps }).encode());
                if self.hellos > V1_PROBE_AFTER {
                    self.probed_v1 = true;
                    self.out.push(v1::probe_hello(self.probe_id, &self.name).encode());
                }
                None
            }
            Phase::Joined => {
                if self.last_rx.is_some_and(|t| now.duration_since(t) > SERVER_SILENCE) {
                    return self.close(Closed::Silent);
                }
                None
            }
        }
    }

    /// Handles one datagram from the server.
    pub fn receive(&mut self, buf: &[u8], now: Instant) -> Option<ClientEvent> {
        if self.phase == Phase::Closed {
            return None;
        }
        let pkt = match Packet::decode(buf) {
            Ok(p) => p,
            Err(DecodeError::Version(1)) => {
                let old = v1::CoopPacket::decode(buf)?;
                if !self.probed_v1 || self.phase != Phase::Joining || old.peer_id == self.probe_id {
                    return None;
                }
                if old.kind == v1::PKT_BYE && DisconnectReason::from_u32(old.weapon_hash) == Some(DisconnectReason::VersionMismatch) {
                    // A newer server turning our probe away: its answer to the HELLO is coming.
                    return None;
                }
                // An old server or host answered the probe: take it back off its player list.
                if old.kind != v1::PKT_BYE {
                    self.out.push(v1::probe_bye(self.probe_id, &self.name).encode());
                }
                return self.close(Closed::Version { server: 1 });
            }
            Err(DecodeError::Version(v)) => return self.close(Closed::Version { server: v }),
            Err(_) => return None,
        };
        match pkt {
            Packet::Welcome(w) if w.nonce == self.nonce => {
                self.last_rx = Some(now);
                if self.phase == Phase::Joining {
                    self.phase = Phase::Joined;
                    self.welcome = Some(w.clone());
                    if self.probed_v1 {
                        self.out.push(v1::probe_bye(self.probe_id, &self.name).encode());
                    }
                    return Some(ClientEvent::Joined(w));
                }
                None
            }
            Packet::Kick(reason) => self.close(Closed::Server(reason)),
            Packet::VehicleAssign { local_id, vehicle_id } if self.phase == Phase::Joined => {
                self.last_rx = Some(now);
                let known = self.assigned.insert(local_id, vehicle_id) == Some(vehicle_id);
                (!known).then_some(ClientEvent::Assigned { local_id, vehicle_id })
            }
            Packet::Snapshot(s) if self.phase == Phase::Joined => {
                self.last_rx = Some(now);
                self.clock.on_snapshot(s.server_time, now);
                Some(ClientEvent::Snapshot(s))
            }
            Packet::Traffic(t) if self.phase == Phase::Joined => {
                self.last_rx = Some(now);
                Some(ClientEvent::Traffic(t))
            }
            Packet::TrafficRole(r) if self.phase == Phase::Joined => {
                self.last_rx = Some(now);
                Some(ClientEvent::TrafficRole(r))
            }
            Packet::TrafficHits(h) if self.phase == Phase::Joined => {
                self.last_rx = Some(now);
                Some(ClientEvent::TrafficHits(h))
            }
            Packet::Dispatch(d) if self.phase == Phase::Joined => {
                self.last_rx = Some(now);
                Some(ClientEvent::Dispatch(d))
            }
            Packet::PlayerUpdate(u) if self.phase == Phase::Joined => {
                // Stamped by the server like a snapshot, but not fed to the clock estimate: it
                // looks back over the last 40 snapshots, and updates would shorten that window.
                self.last_rx = Some(now);
                Some(ClientEvent::PlayerUpdate(u))
            }
            Packet::Life(l) if self.phase == Phase::Joined && self.caps & caps::LIFE_EVENTS != 0 => {
                self.last_rx = Some(now);
                Some(ClientEvent::Life(l))
            }
            _ => None,
        }
    }

    /// Our `STATE` (None until joined): at [`Client::player_rate`] a second.
    pub fn state(&mut self, world: World, state: &PlayerState, ext: &[u8]) -> Option<Vec<u8>> {
        let session = self.welcome.as_ref().filter(|_| self.phase == Phase::Joined)?.session;
        self.seq = self.seq.wrapping_add(1);
        Some(Packet::State(StateMsg { session, seq: self.seq, world, state: *state, ext: ext.to_vec() }).encode())
    }

    /// A `VEHICLE_STATE` for a car we control (`vehicle_id`), or register (`vehicle_id` 0 and our
    /// own non-zero `local_id`; once assigned, the assigned id is used by itself).
    pub fn vehicle(&mut self, vehicle_id: u16, local_id: u16, state: &VehicleState, ext: &[u8]) -> Option<Vec<u8>> {
        let session = self.welcome.as_ref().filter(|_| self.phase == Phase::Joined)?.session;
        let vehicle_id = if vehicle_id == 0 { self.vehicle_id_for(local_id).unwrap_or(0) } else { vehicle_id };
        if vehicle_id == 0 && local_id == 0 {
            return None;
        }
        let key = if local_id != 0 { u32::from(local_id) } else { 0x1_0000 | u32::from(vehicle_id) };
        let seq = self.vehicle_seq.entry(key).or_insert(0);
        *seq = seq.wrapping_add(1);
        let seq = *seq;
        Some(Packet::VehicleState(VehicleMsg { session, seq, vehicle_id, local_id, state: *state, ext: ext.to_vec() }).encode())
    }

    /// A `TRAFFIC_REPORT` of what our game shows near our group, when we own its traffic (None
    /// until joined). `peds` is `None` for a report without the pedestrian list.
    pub fn traffic_report(&mut self, cars: &[TrafficCar], peds: Option<&[TrafficPed]>) -> Option<Vec<u8>> {
        let session = self.welcome.as_ref().filter(|_| self.phase == Phase::Joined)?.session;
        self.traffic_seq = self.traffic_seq.wrapping_add(1);
        Some(
            Packet::TrafficReport(TrafficReport {
                session,
                seq: self.traffic_seq,
                kind: crate::ListKind::Whole,
                cars: cars.to_vec(),
                peds: peds.map(<[TrafficPed]>::to_vec),
            })
            .encode(),
        )
    }

    /// Round 2: our whole traffic as a set in parts (one packet per part, all with one seq;
    /// empty until joined).
    pub fn traffic_report_set(&mut self, cars: &[TrafficCar], peds: Option<&[TrafficPed]>) -> Vec<Vec<u8>> {
        let Some(session) = self.welcome.as_ref().filter(|_| self.phase == Phase::Joined).map(|w| w.session) else {
            return Vec::new();
        };
        self.traffic_seq = self.traffic_seq.wrapping_add(1);
        TrafficReport::encode_set(session, self.traffic_seq, cars, peds)
    }

    /// Round 2: an update of some of our traffic (nothing is removed by it). It fits one packet
    /// when the caller keeps it to a few dozen cars; what does not fit is left out. Looks never
    /// ride on `Partial` updates (they belong on sets so updates stay compact).
    pub fn traffic_update(&mut self, cars: &[TrafficCar], peds: Option<&[TrafficPed]>) -> Option<Vec<u8>> {
        let session = self.welcome.as_ref().filter(|_| self.phase == Phase::Joined)?.session;
        self.traffic_seq = self.traffic_seq.wrapping_add(1);
        let mut stripped: Vec<TrafficCar> = cars.to_vec();
        for c in &mut stripped {
            c.look = None;
        }
        let (cars, peds) = crate::traffic::split_set(&stripped, peds, crate::traffic::REPORT_HEAD).swap_remove(0);
        Some(Packet::TrafficReport(TrafficReport { session, seq: self.traffic_seq, kind: crate::ListKind::Partial, cars, peds }).encode())
    }

    /// Police: the units our own wanted level brought, as a set in parts (empty until joined).
    pub fn dispatch_report_set(&mut self, cars: &[TrafficCar], peds: &[TrafficPed]) -> Vec<Vec<u8>> {
        let Some(session) = self.welcome.as_ref().filter(|_| self.phase == Phase::Joined).map(|w| w.session) else {
            return Vec::new();
        };
        self.dispatch_seq = self.dispatch_seq.wrapping_add(1);
        TrafficReport::encode_dispatch_set(session, self.dispatch_seq, cars, peds)
    }

    /// Round 2: our hits on copies of our owner's traffic (None until joined, or with none).
    pub fn traffic_hits(&mut self, hits: &[TrafficHit]) -> Option<Vec<u8>> {
        let session = self.welcome.as_ref().filter(|_| self.phase == Phase::Joined)?.session;
        (!hits.is_empty()).then(|| {
            Packet::TrafficHits(TrafficHits { session, hits: hits.iter().take(crate::traffic::MAX_HITS).copied().collect() }).encode()
        })
    }

    /// Our kill / wreck events (None until joined, with none, or when the server does not take
    /// them: [`Client::life_events_on`]). At most [`MAX_LIFE_EVENTS`] go in one packet.
    pub fn life_events(&mut self, events: &[LifeEvent]) -> Option<Vec<u8>> {
        let session = self.welcome.as_ref().filter(|_| self.phase == Phase::Joined && self.life_events_on())?.session;
        (!events.is_empty()).then(|| Packet::Life(LifeEvents { session, from: 0, events: events.iter().take(MAX_LIFE_EVENTS).copied().collect() }).encode())
    }

    /// Forgets a car we registered (it is gone from our game), so its local id can be used again.
    pub fn forget_vehicle(&mut self, local_id: u16) {
        self.assigned.remove(&local_id);
        self.vehicle_seq.remove(&u32::from(local_id));
    }

    /// Our `BYE`, and the end of this connection.
    pub fn bye(&mut self) -> Option<Vec<u8>> {
        let session = self.welcome.as_ref().filter(|_| self.phase == Phase::Joined)?.session;
        self.close(Closed::Left);
        Some(Packet::Bye { session }.encode())
    }
}

/// The server clock as this client estimates it: local time plus the largest (server time −
/// arrival time) of the last [`CLOCK_SAMPLES`] snapshots, i.e. the snapshot that waited least.
#[derive(Clone, Debug)]
pub struct ServerClock {
    base: Instant,
    offsets: VecDeque<i64>,
    last: Option<u32>,
    unwrapped: i64,
}

impl ServerClock {
    pub fn new(base: Instant) -> Self {
        Self { base, offsets: VecDeque::with_capacity(CLOCK_SAMPLES), last: None, unwrapped: 0 }
    }

    fn local_ms(&self, at: Instant) -> i64 {
        at.saturating_duration_since(self.base).as_millis() as i64
    }

    /// A server time as a number that keeps counting when the 32-bit one wraps.
    pub fn unwrap(&mut self, server_time: u32) -> i64 {
        match self.last {
            None => self.unwrapped = i64::from(server_time),
            Some(l) => self.unwrapped += i64::from(server_time.wrapping_sub(l) as i32),
        }
        self.last = Some(server_time);
        self.unwrapped
    }

    /// Feeds one snapshot's server time and when it arrived.
    pub fn on_snapshot(&mut self, server_time: u32, arrived: Instant) {
        let s = self.unwrap(server_time);
        if self.offsets.len() == CLOCK_SAMPLES {
            self.offsets.pop_front();
        }
        self.offsets.push_back(s - self.local_ms(arrived));
    }

    /// The estimated server time (ms, unwrapped) at `at`; None before the first snapshot.
    pub fn now(&self, at: Instant) -> Option<i64> {
        self.offsets.iter().max().map(|o| self.local_ms(at) + o)
    }
}

/// Blends two quaternions (x, y, z, w) the short way round: q and -q are the same rotation, so
/// one is flipped when they point apart, or the car would spin the long way.
pub fn nlerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let dot: f32 = (0..4).map(|i| a[i] * b[i]).sum();
    let sign = if dot < 0.0 { -1.0 } else { 1.0 };
    let q: [f32; 4] = std::array::from_fn(|i| a[i] + (b[i] * sign - a[i]) * t);
    let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if len > 0.0 { q.map(|v| v / len) } else { b }
}

/// Blends headings in degrees the short way round; the result is in 0..360.
pub fn lerp_heading(a: f32, b: f32, t: f32) -> f32 {
    let diff = ((b - a) % 360.0 + 540.0) % 360.0 - 180.0;
    (a + diff * t).rem_euclid(360.0)
}

/// The rotation of a heading (degrees, 0 = north, counter-clockwise) about the up axis.
pub fn quat_from_heading(deg: f32) -> [f32; 4] {
    let half = deg.to_radians() / 2.0;
    [0.0, 0.0, half.sin(), half.cos()]
}

/// The heading (degrees, 0..360) of a rotation.
pub fn heading_from_quat(q: [f32; 4]) -> f32 {
    let [x, y, z, w] = q;
    let yaw = (2.0 * (w * z + x * y)).atan2(1.0 - 2.0 * (y * y + z * z));
    yaw.to_degrees().rem_euclid(360.0)
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

/// A state that can be drawn between two snapshots.
pub trait Interpolate: Clone {
    /// `self` at `t` = 0, `to` at `t` = 1.
    fn blend(&self, to: &Self, t: f32) -> Self;
    /// Moved along its velocity for `secs` (rotation held).
    fn extrapolate(&self, secs: f32) -> Self;
}

impl Interpolate for PlayerState {
    fn blend(&self, to: &Self, t: f32) -> Self {
        Self { pos: lerp3(self.pos, to.pos, t), heading_deg: lerp_heading(self.heading_deg, to.heading_deg, t), ..*to }
    }

    fn extrapolate(&self, secs: f32) -> Self {
        Self { pos: std::array::from_fn(|i| self.pos[i] + self.vel[i] * secs), ..*self }
    }
}

impl Interpolate for VehicleState {
    fn blend(&self, to: &Self, t: f32) -> Self {
        let steering = (f32::from(self.steering) + (f32::from(to.steering) - f32::from(self.steering)) * t).round() as i8;
        Self { pos: lerp3(self.pos, to.pos, t), rot: nlerp(self.rot, to.rot, t), steering, ..*to }
    }

    fn extrapolate(&self, secs: f32) -> Self {
        Self { pos: std::array::from_fn(|i| self.pos[i] + self.vel[i] * secs), ..*self }
    }
}

/// A short history of one player's or car's states, answering "where was it at server time t".
#[derive(Clone, Debug)]
pub struct Interpolator<T> {
    history: VecDeque<(i64, T)>,
    /// How far behind the estimated server clock to draw ([`RENDER_DELAY_MS`]).
    pub delay_ms: i64,
    /// How long to keep moving along the last velocity when states stop coming.
    pub max_extrapolate_ms: i64,
}

impl<T: Interpolate> Default for Interpolator<T> {
    fn default() -> Self {
        Self { history: VecDeque::new(), delay_ms: RENDER_DELAY_MS, max_extrapolate_ms: 250 }
    }
}

impl<T: Interpolate> Interpolator<T> {
    const HISTORY: usize = 32;

    /// Adds a state stamped with its snapshot's server time (unwrapped, see
    /// [`ServerClock::unwrap`]); older or repeated times are ignored.
    pub fn push(&mut self, server_ms: i64, state: T) {
        if self.history.back().is_some_and(|(t, _)| server_ms <= *t) {
            return;
        }
        if self.history.len() == Self::HISTORY {
            self.history.pop_front();
        }
        self.history.push_back((server_ms, state));
    }

    /// The newest state pushed.
    pub fn latest(&self) -> Option<&T> {
        self.history.back().map(|(_, s)| s)
    }

    /// The state to draw at estimated server time `now` (None before the first push).
    pub fn sample(&self, now: i64) -> Option<T> {
        let target = now - self.delay_ms;
        let (first_t, first) = self.history.front()?;
        if target <= *first_t {
            return Some(first.clone());
        }
        for i in (1..self.history.len()).rev() {
            let (ta, a) = &self.history[i - 1];
            let (tb, b) = &self.history[i];
            if target >= *ta && target <= *tb {
                let t = (target - ta) as f32 / ((tb - ta).max(1)) as f32;
                return Some(a.blend(b, t));
            }
        }
        let (tl, last) = self.history.back()?;
        let dt = (target - tl).min(self.max_extrapolate_ms) as f32 / 1000.0;
        Some(last.extrapolate(dt))
    }
}
