// SPDX-License-Identifier: GPL-3.0-or-later
//! One bot: a full protocol v2 client ([`Client`]) on its own socket, with a body that walks or
//! drives, and a view of the world built from snapshots and player updates the way the trainer
//! builds it (a buffer of states per player and car, drawn [`RENDER_DELAY_MS`] in the past on the
//! estimated server clock). It sends its own state at the rate the server asks for (30 a second by
//! default) and its cars' 20 times a second, as the trainer does; a bot acting as an older build
//! ([`Bot::act_as_older_build`]) asks for no player updates and sends everything 20 times a second.
//! Everything it notices goes into its [`BotStats`] and the run's [`Shared`] checks.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::net::UdpSocket;
use std::time::{Duration, Instant};

use gottwoapples_coop_proto::client::{Client, ClientEvent, Closed, ENTITY_TIMEOUT, Interpolator, RENDER_DELAY_MS};
use gottwoapples_coop_proto::seat::{SeatInput, SeatKeeper};
use gottwoapples_coop_proto::{
    ActionState, Packet, PedLooks, PedStatus, PlayerEntry, PlayerState, PlayerUpdate, Snapshot, TICK_RATE, VehLooks, VehStatus, VehicleState, World, act, ext,
    pflag, seq_newer,
};

use super::mover::{self, Drive, Walker};
use super::net::{Impairment, Link, Rng};
use super::police::BotPolice;
use super::traffic::BotTraffic;
use super::{BotsConfig, Parked, Samples, SentState, Shared};

/// The local id a driving bot registers its own car under.
pub const LOCAL_CAR: u16 = 1;
/// A seat claim not taken up by then is given up (the car goes back on the board).
const CLAIM_TIMEOUT: Duration = Duration::from_secs(3);
/// Looks are sent about this often.
const LOOKS_EVERY: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(1000 / TICK_RATE as u64);
/// How often the bot "draws a frame" (samples every interpolator).
const FRAME: Duration = Duration::from_millis(16);
/// A passenger's flaky "game": the share of ticks it cannot say which seat the passenger is in,
/// says they are in no car (a seat warp finishing), and the newest snapshots miss that the driver
/// drives. The seat they were put in is remembered for [`PLACED_FOR`] only, as the trainer forgets
/// it when the car's copy changes.
const GAME_SEAT_UNKNOWN: f32 = 0.4;
const NO_CAR_FOR_A_TICK: f32 = 0.03;
const DRIVER_NOT_SEEN: f32 = 0.25;
const PLACED_FOR: Duration = Duration::from_secs(1);

/// What one bot counted.
#[derive(Clone, Debug, Default)]
pub struct BotStats {
    pub player_id: Option<u16>,
    /// From the first `HELLO` to the `WELCOME`.
    pub join_ms: Option<f64>,
    pub joined_at: Option<Instant>,
    /// Why the connection ended (`Left` for a normal end).
    pub closed: Option<Closed>,
    /// Snapshot ticks received (each counted once, however many parts it came in).
    pub snapshots: u64,
    /// Player updates received (other players' states passed on at once), and own states sent.
    pub updates: u64,
    pub states_sent: u64,
    /// Ticks that never arrived (a late one that turns up is taken off again).
    pub missed: i64,
    /// Ticks that arrived after a newer one.
    pub late: u64,
    /// The same snapshot packet twice.
    pub duplicate_packets: u64,
    /// Every player id and car id this bot has had in a snapshot.
    pub seen_players: HashSet<u16>,
    pub seen_cars: HashSet<u16>,
    /// Own `VEHICLE_STATE` to the snapshot that carries its seq back (ms).
    pub rtt: Samples,
    /// Another bot's `STATE` leaving it to its seq showing up here (ms): the one-way delay of sync.
    pub relay: Samples,
    /// How far the clock estimate ran ahead of each snapshot's server time when it arrived (ms).
    pub clock_lag: Samples,
    /// Frames drawn per player or car, and those that had to run past the newest state.
    pub renders: u64,
    pub extrapolated: u64,
    /// A car's controller changing from one player to another, as this bot saw it.
    pub handovers_seen: u64,
    /// Cars this bot took over from another bot by getting in.
    pub handovers_done: u64,
    /// Ticks this bot rode in another bot's car as a passenger.
    pub ride_ticks: u64,
    pub claims: u64,
    /// Claims given up because the car never became ours.
    pub claims_refused: u64,
    /// `VEHICLE_ASSIGN`s that told it something new.
    pub assigns: u64,
    /// A known car id that came back with another model.
    pub cars_replaced: u64,
    /// Players whose actions record arrived (and matched what they sent).
    pub actions_from: HashSet<u16>,
    /// Players whose health record arrived (and matched what they sent).
    pub health_from: HashSet<u16>,
    /// Players whose looks arrived intact.
    pub ped_looks_from: HashSet<u16>,
    pub veh_looks_for: HashSet<u16>,
}

impl BotStats {
    pub fn extrapolated_share(&self) -> f64 {
        if self.renders == 0 { 0.0 } else { self.extrapolated as f64 / self.renders as f64 }
    }
}

/// What the bot is doing.
#[derive(Clone, Debug)]
enum Phase {
    Joining,
    /// On foot; a driver looks for a parked car to get into from `until`.
    Walking { until: Instant },
    /// Sitting in its own new car, which the server has not given an id yet (or not confirmed as ours).
    Registering { car: VehicleState },
    /// In the driver's seat of a parked car, waiting for the server to make it ours.
    Claiming { spot: Parked, since: Instant },
    Driving { vid: u16, car: VehicleState, drive: Drive, until: Instant, from_tick: u32 },
    /// A passenger: waiting for its driver to drive (`vid` 0), then riding in car `vid` with them,
    /// at the same spot, from `since`.
    Riding { vid: u16, since: Option<Instant> },
}

/// A player as this bot sees them.
struct SeenPlayer {
    interp: Interpolator<PlayerState>,
    /// Their newest state.
    latest: PlayerState,
    seq: u16,
    last_seen: Instant,
    last_push: i64,
}

/// A car as this bot sees it.
struct SeenCar {
    interp: Interpolator<VehicleState>,
    seq: u16,
    controller: u16,
    tick: u32,
    state: VehicleState,
    last_seen: Instant,
    last_push: i64,
}

/// Which snapshot ticks arrived: gaps are missed ticks until they turn up late.
#[derive(Default)]
struct Ticks {
    highest: Option<u32>,
    missing: BTreeSet<u32>,
    parts: HashMap<u32, u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrival {
    /// The first part of the newest tick so far.
    New,
    /// Another part of a tick already started.
    MorePart,
    /// The first part of a tick older than the newest.
    Late,
    Duplicate,
}

impl Ticks {
    fn on_part(&mut self, tick: u32, part: u8, stats: &mut BotStats) -> Arrival {
        let bit = 1u64 << part.min(63);
        let seen = self.parts.entry(tick).or_insert(0);
        if *seen & bit != 0 {
            stats.duplicate_packets += 1;
            return Arrival::Duplicate;
        }
        let first = *seen == 0;
        *seen |= bit;
        let newest = self.highest.is_none_or(|h| tick >= h);
        if !first {
            return if newest { Arrival::MorePart } else { Arrival::Late };
        }
        stats.snapshots += 1;
        match self.highest {
            Some(h) if tick < h => {
                stats.late += 1;
                if self.missing.remove(&tick) {
                    stats.missed -= 1;
                }
                Arrival::Late
            }
            Some(h) => {
                let gap = tick - h - 1;
                stats.missed += i64::from(gap);
                for t in (h + 1..tick).rev().take(1000) {
                    self.missing.insert(t);
                }
                self.highest = Some(tick);
                let floor = tick.saturating_sub(200);
                self.parts.retain(|t, _| *t >= floor);
                self.missing.retain(|t| *t >= floor);
                Arrival::New
            }
            None => {
                self.highest = Some(tick);
                Arrival::New
            }
        }
    }
}

pub struct Bot {
    pub idx: usize,
    pub name: String,
    pub driver: bool,
    /// The model of the car this bot registers (unique to the bot and the run).
    pub car_model: u64,
    pub client: Client,
    pub link: Link,
    rng: Rng,
    join_at: Instant,
    started: bool,
    hello_at: Option<Instant>,
    phase: Phase,
    walker: Walker,
    area: [f32; 3],
    drive_secs: (f32, f32),
    walk_secs: (f32, f32),
    /// When the next own state is due (the server's player rate), and the next cars' (20 Hz).
    next_tick: Instant,
    next_car_tick: Instant,
    last_tick: Instant,
    next_frame: Instant,
    next_looks: Instant,
    next_car_looks: Instant,
    players: HashMap<u16, SeenPlayer>,
    cars: HashMap<u16, SeenCar>,
    /// Cars we control but are not driving: reported standing where they are.
    parked: HashMap<u16, VehicleState>,
    /// Our recent `VEHICLE_STATE` seqs per car, with when they were sent.
    car_sent: HashMap<u16, VecDeque<(u16, Instant)>>,
    ticks: Ticks,
    /// Car ids in the tick being read, and the bot-car models among them.
    tick_cars: (u32, HashSet<u16>, HashMap<u64, u16>),
    /// The id the server gave our own car.
    pub registered: Option<u16>,
    pub stats: BotStats,
    started_at: Instant,
    /// The driver bot this bot rides with (None: not a passenger). A passenger first parks a car
    /// of its own at `far_car_at`, then rides with its driver for the rest of the run.
    pub ride_with: Option<usize>,
    pub far_car_at: [f32; 3],
    /// A driver carrying a passenger: drives all run.
    pub carries: bool,
    /// Work the passenger's seat out with the trainer's old rule, not [`SeatKeeper`] (to check
    /// that the checks catch it).
    pub naive_seat: bool,
    seat_keeper: SeatKeeper,
    /// The seat a riding passenger reports this tick (None: on foot), and where it is.
    ride_seat: Option<u8>,
    ride_pos: [f32; 3],
    /// Shares traffic (the `--traffic` scenario).
    pub traffic_on: bool,
    pub traffic: BotTraffic,
    /// The police scenario (`--police`).
    pub police: BotPolice,
    /// Plays a build from before player updates ([`Bot::act_as_older_build`]).
    pub old_build: bool,
}

impl Bot {
    #[allow(clippy::too_many_arguments)]
    pub fn new(idx: usize, driver: bool, car_model: u64, sock: UdpSocket, cfg: &BotsConfig, imp: Impairment, seed: u64, join_at: Instant, now: Instant) -> Self {
        let mut rng = Rng::new(seed);
        let name = format!("{}{}", cfg.name, idx + 1);
        let walker = Walker::new(cfg.centre, cfg.spread, &mut rng);
        let link = Link::new(sock, cfg.server, imp, rng.next_u64());
        Self {
            idx,
            client: Client::new(&name, now),
            name,
            driver,
            car_model,
            link,
            rng,
            join_at,
            started: false,
            hello_at: None,
            phase: Phase::Joining,
            walker,
            area: cfg.centre,
            drive_secs: cfg.drive_secs,
            walk_secs: cfg.walk_secs,
            next_tick: now,
            next_car_tick: now,
            last_tick: now,
            next_frame: now,
            next_looks: now,
            next_car_looks: now,
            players: HashMap::new(),
            cars: HashMap::new(),
            parked: HashMap::new(),
            car_sent: HashMap::new(),
            ticks: Ticks::default(),
            tick_cars: (u32::MAX, HashSet::new(), HashMap::new()),
            registered: None,
            stats: BotStats::default(),
            started_at: now,
            ride_with: None,
            far_car_at: cfg.centre,
            carries: false,
            naive_seat: false,
            seat_keeper: SeatKeeper::default(),
            ride_seat: None,
            ride_pos: cfg.centre,
            traffic_on: cfg.traffic,
            // Each fourth bot plays a build before round 2.
            traffic: BotTraffic::new(idx % 4 == 3),
            // The second bot to join is wanted: it follows the first one's traffic.
            police: BotPolice::new(cfg.police && idx == 1, idx % 4 == 3),
            old_build: false,
        }
    }

    /// Plays a build from before player updates: its `HELLO` asks for none (the server must send
    /// it none), and it sends its state 20 times a second. Call before it starts joining.
    pub fn act_as_older_build(&mut self, now: Instant) {
        self.old_build = true;
        self.client = Client::new(&self.name, now).with_caps(0);
    }

    /// Walks away to (or back from) somewhere else at once (the traffic scenario's leaver).
    pub fn teleport(&mut self, pos: [f32; 3], away: bool) {
        self.walker.place(pos);
        self.traffic.away = away;
    }

    /// Where the bot is.
    pub fn pos(&self) -> [f32; 3] {
        self.walker.pos
    }

    pub fn me(&self) -> u16 {
        self.client.player_id().unwrap_or(0)
    }

    /// Players and cars in view now.
    pub fn sees(&self) -> (usize, usize) {
        (self.players.len(), self.cars.len())
    }

    /// Cars the server says this bot simulates.
    pub fn controls(&self) -> usize {
        let me = self.me();
        self.cars.values().filter(|c| me != 0 && c.controller == me).count()
    }

    pub fn is_live(&self) -> bool {
        self.client.is_joined()
    }

    /// Network in, events, frames. Call as often as possible.
    pub fn pump(&mut self, now: Instant, sh: &mut Shared) {
        if !self.started {
            if now < self.join_at {
                return;
            }
            self.started = true;
        }
        let mut events: Vec<ClientEvent> = self.client.poll(now).into_iter().collect();
        self.flush_client(now);
        for d in self.link.pump(now) {
            events.extend(self.client.receive(&d, now));
        }
        self.flush_client(now);
        for e in events {
            self.on_event(e, now, sh);
        }
        if self.client.is_joined() {
            self.render(now);
            self.players.retain(|_, p| now.duration_since(p.last_seen) <= ENTITY_TIMEOUT);
            self.cars.retain(|_, c| now.duration_since(c.last_seen) <= ENTITY_TIMEOUT);
        }
    }

    fn flush_client(&mut self, now: Instant) {
        for b in self.client.take_outgoing() {
            self.hello_at.get_or_insert(now);
            self.link.send(b, now);
        }
    }

    fn on_event(&mut self, e: ClientEvent, now: Instant, sh: &mut Shared) {
        match e {
            ClientEvent::Joined(w) => {
                self.stats.player_id = Some(w.player_id);
                self.stats.joined_at = Some(now);
                self.stats.join_ms = self.hello_at.map(|t| now.duration_since(t).as_secs_f64() * 1000.0);
                sh.pid_bot.insert(w.player_id, self.idx);
                if self.traffic.round1 {
                    sh.traffic.round1.insert(w.player_id);
                }
                self.next_tick = now;
                self.next_car_tick = now;
                self.last_tick = now;
                sh.names.insert(w.player_id, self.name.clone());
                if self.ride_with.is_some() {
                    sh.passenger_pids.insert(w.player_id);
                }
                self.phase = if self.ride_with.is_some() {
                    let heading = self.rng.range(0.0, 360.0);
                    Phase::Registering { car: mover::spawn_car(self.car_model, self.far_car_at, heading) }
                } else if self.driver {
                    let heading = self.rng.range(0.0, 360.0);
                    Phase::Registering { car: mover::spawn_car(self.car_model, self.walker.pos, heading) }
                } else {
                    Phase::Walking { until: now }
                };
            }
            ClientEvent::Closed(c) => {
                self.stats.closed = Some(c);
            }
            ClientEvent::Assigned { local_id, vehicle_id } => {
                self.stats.assigns += 1;
                if local_id == LOCAL_CAR {
                    match self.registered {
                        Some(old) if old != vehicle_id => sh.problem(
                            "registered-twice",
                            format!("{}'s car (local id {local_id}) was given id {old} and then {vehicle_id}: the server made two cars of one", self.name),
                        ),
                        _ => {
                            self.registered = Some(vehicle_id);
                            sh.car_origin.insert(vehicle_id, self.idx);
                        }
                    }
                }
            }
            ClientEvent::Snapshot(s) => self.on_snapshot(&s, now, sh),
            ClientEvent::PlayerUpdate(u) => self.on_player_update(&u, now, sh),
            ClientEvent::TrafficRole(r) => {
                if !self.traffic_on {
                    sh.problem("traffic-unasked", format!("{} was sent a traffic role without saying it shares traffic", self.name));
                }
                let pos = self.walker.pos;
                self.traffic.on_role(r, now, pos);
            }
            ClientEvent::Traffic(m) => {
                if !self.traffic_on {
                    sh.problem("traffic-unasked", format!("{} was sent traffic without saying it shares traffic", self.name));
                }
                match sh.traffic.check(self.me(), &m) {
                    Ok(n) => self.traffic.checked += n,
                    Err(e) => sh.problem("traffic-changed", e),
                }
                if let Err(e) = sh.police.check_traffic(&m) {
                    sh.problem("dispatch-in-traffic", e);
                }
                let ids: Vec<u16> = m.cars.iter().map(|c| c.id).chain(m.peds.iter().flatten().map(|p| p.id)).collect();
                if let Some(clash) = ids.iter().find(|id| self.cars.contains_key(id)) {
                    sh.problem("traffic-id-clash", format!("{} was sent traffic id {clash}, which is also a player's car", self.name));
                }
                let taken = self.traffic.on_msg(&m, now);
                let (max_cars, max_peds) = if self.traffic.round1 {
                    (gottwoapples_coop_proto::traffic::MAX_CARS, gottwoapples_coop_proto::traffic::MAX_PEDS)
                } else {
                    (gottwoapples_coop_proto::traffic::DEFAULT_CARS, gottwoapples_coop_proto::traffic::DEFAULT_PEDS)
                };
                if let Some((c, p)) = taken.set
                    && (c > max_cars || p > max_peds)
                {
                    sh.problem("traffic-over-caps", format!("{} was sent a set of {c} cars and {p} people, over {max_cars} + {max_peds}", self.name));
                }
                if let Some((before_owner, before, now_ids)) = taken.swapped
                    && before_owner != 0
                    && before_owner == sh.traffic.old_owner
                    && sh.traffic.left_at.is_some()
                    && !before.is_empty()
                {
                    let kept = before.iter().filter(|id| now_ids.contains(id)).count() as f32 / before.len() as f32;
                    sh.traffic.kept_on_handover.push((self.me(), kept));
                }
            }
            ClientEvent::TrafficHits(h) => {
                let (traffic, police) = super::police::split_hits(&h);
                if !traffic.hits.is_empty() {
                    let me = self.me();
                    let following: Vec<u16> = sh.traffic.followers.iter().filter(|(_, o)| **o == me).map(|(f, _)| *f).collect();
                    for p in self.traffic.on_hits(&traffic, me, &following, now) {
                        sh.problem("traffic-hit", p);
                    }
                }
                if !police.is_empty() {
                    for p in self.police.on_hits(&police, self.me()) {
                        sh.problem("police-hit", p);
                    }
                }
            }
            ClientEvent::Life(l) => {
                // Bots kill nothing: the server must never invent events, or send one back to
                // the player who saw it.
                if l.from == self.me() {
                    sh.problem("life-echo", format!("{} was sent its own kill / wreck events back", self.name));
                } else {
                    sh.problem("life-unsent", format!("{} was sent {} kill / wreck events from player {} although no bot sends any", self.name, l.events.len(), l.from));
                }
            }
            ClientEvent::Dispatch(m) => {
                if !self.traffic_on {
                    sh.problem("traffic-unasked", format!("{} was sent police units without saying it shares traffic", self.name));
                }
                match sh.police.check(&m) {
                    Ok(n) => self.police.checked += n,
                    Err(e) => sh.problem("dispatch-changed", e),
                }
                for p in self.police.on_dispatch(&m, self.me()) {
                    sh.problem("dispatch", p);
                }
            }
        }
    }

    fn on_snapshot(&mut self, s: &Snapshot, now: Instant, sh: &mut Shared) {
        let me = self.me();
        let arrival = self.ticks.on_part(s.tick, s.part, &mut self.stats);
        if arrival == Arrival::Duplicate {
            return;
        }
        let fresh = arrival != Arrival::Late;
        let ms = self.client.clock.unwrap(s.server_time);
        if matches!(arrival, Arrival::New | Arrival::Late)
            && let Some(est) = self.client.clock.now(now)
        {
            self.stats.clock_lag.add((est - ms) as f64);
        }

        // A car twice in one tick is a duplicate.
        if self.tick_cars.0 != s.tick {
            self.tick_cars = (s.tick, HashSet::new(), HashMap::new());
        }
        for v in &s.vehicles {
            if !self.tick_cars.1.insert(v.id) {
                sh.problem("car-twice", format!("{} got car {} twice in tick {}", self.name, v.id, s.tick));
            }
            if sh.bot_models.contains(&v.state.model)
                && let Some(other) = self.tick_cars.2.insert(v.state.model, v.id)
                && other != v.id
            {
                sh.problem(
                    "car-duplicated",
                    format!("{} sees one bot car as two: ids {other} and {} (model {:#x}) in tick {}", self.name, v.id, v.state.model, s.tick),
                );
            }
        }

        // The cars someone drives in this tick (ourselves included: we are not in our snapshots).
        let mut driven: HashSet<u16> = s.players.iter().filter(|e| e.state.is_driving()).map(|e| e.state.vehicle_id).collect();
        let (_, own_claim) = self.body();
        if own_claim != 0 {
            driven.insert(own_claim);
        }
        for e in &s.players {
            self.on_player_state(e, ms, now, sh, &format!("tick {}", s.tick));
        }
        for v in &s.vehicles {
            self.stats.seen_cars.insert(v.id);
            sh.on_car_in_tick(s.tick, v.id, v.controller, driven.contains(&v.id), &self.name);
            // A car's status goes with the state it was sent with (the server keeps the newest of
            // both): it must match that state.
            if let Some(b) = ext::find(&v.ext, ext::TAG_VEH_STATUS) {
                if VehStatus::from_bytes(b) == Some(mover::veh_status_for(&v.state)) {
                    sh.veh_status_ok.insert(v.id);
                } else if sh.bot_models.contains(&v.state.model) {
                    sh.problem("veh-status-changed", format!("{} got car {}'s status not matching its state", self.name, v.id));
                }
            }
            if let Some(b) = ext::find(&v.ext, ext::TAG_VEH_LOOKS) {
                if VehLooks::from_bytes(b) == Some(mover::veh_looks_for(v.state.model)) {
                    self.stats.veh_looks_for.insert(v.id);
                    sh.veh_looks_ok.insert(v.id);
                } else if sh.bot_models.contains(&v.state.model) {
                    sh.problem("veh-looks-changed", format!("{} got car {}'s looks changed in transit", self.name, v.id));
                }
            }
            let c = self.cars.entry(v.id).or_insert_with(|| SeenCar {
                interp: Interpolator::default(),
                seq: v.seq,
                controller: v.controller,
                tick: s.tick,
                state: v.state,
                last_seen: now,
                last_push: i64::MIN,
            });
            if c.state.model != v.state.model {
                // Another car under a known id: drop the old one, start the new one.
                self.stats.cars_replaced += 1;
                *c = SeenCar {
                    interp: Interpolator::default(),
                    seq: v.seq,
                    controller: v.controller,
                    tick: s.tick,
                    state: v.state,
                    last_seen: now,
                    last_push: i64::MIN,
                };
            }
            c.last_seen = now;
            if !fresh || s.tick < c.tick {
                continue;
            }
            let handover = c.controller != v.controller;
            if handover && c.controller != 0 && v.controller != 0 {
                self.stats.handovers_seen += 1;
            }
            let changed = handover || seq_newer(v.seq, c.seq) || c.last_push == i64::MIN;
            c.controller = v.controller;
            c.seq = v.seq;
            c.tick = s.tick;
            c.state = v.state;
            if changed {
                c.interp.push(ms, v.state);
                c.last_push = c.last_push.max(ms);
            }
            if me != 0
                && v.controller == me
                && let Some(sent) = self.car_sent.get_mut(&v.id)
                && let Some(i) = sent.iter().position(|(sq, _)| *sq == v.seq)
            {
                self.stats.rtt.add(now.duration_since(sent[i].1).as_secs_f64() * 1000.0);
                sent.drain(..=i);
            }
        }

        // Whoever sits in a driver's seat must be the one who simulates that car.
        for e in s.players.iter().filter(|e| e.state.is_driving()) {
            if let Some(v) = s.vehicles.iter().find(|v| v.id == e.state.vehicle_id) {
                sh.driven_checks += 1;
                if v.controller != e.id {
                    let who = if v.controller == 0 { "nobody".to_owned() } else { format!("player {}", v.controller) };
                    sh.problem(
                        "driven-wrong-controller",
                        format!("{} sees {} driving car {} but {who} simulating it (tick {})", self.name, e.name, v.id, s.tick),
                    );
                }
            }
        }
        // And the car we drive stays ours until we get out.
        if fresh
            && let Phase::Driving { vid, from_tick, .. } = &self.phase
            && s.tick > *from_tick
            && let Some(v) = s.vehicles.iter().find(|v| v.id == *vid)
            && v.controller != me
        {
            sh.problem("lost-control", format!("{} was driving car {} when the server gave it to player {} (tick {})", self.name, vid, v.controller, s.tick));
        }
    }

    /// Another player's state, from a snapshot entry or a player update (`whence`, for problems):
    /// counted, checked against what they sent, and pushed to be drawn when its seq is new.
    fn on_player_state(&mut self, e: &PlayerEntry, ms: i64, now: Instant, sh: &mut Shared, whence: &str) {
        self.stats.seen_players.insert(e.id);
        if e.state.is_driving() && sh.passenger_pids.contains(&e.id) {
            sh.problem(
                "passenger-shown-driving",
                format!("{} sees passenger {} at the wheel of car {} ({whence})", self.name, e.name, e.state.vehicle_id),
            );
        }
        let p = self.players.entry(e.id).or_insert_with(|| SeenPlayer {
            interp: Interpolator::default(),
            latest: e.state,
            seq: e.seq.wrapping_sub(1),
            last_seen: now,
            last_push: i64::MIN,
        });
        p.last_seen = now;
        let new_seq = seq_newer(e.seq, p.seq);
        if new_seq {
            p.seq = e.seq;
            p.latest = e.state;
            p.interp.push(ms, e.state);
            p.last_push = p.last_push.max(ms);
        }
        // What came with the state: the actions record (every state), looks (now and then).
        let sender = sh.pid_bot.get(&e.id).copied();
        match ext::find(&e.ext, ext::TAG_ACTIONS).map(ActionState::from_bytes) {
            Some(Some(a)) => {
                if let Some(sent) = sender.and_then(|b| sh.sent_state(b, e.seq)) {
                    if sent.actions == a {
                        self.stats.actions_from.insert(e.id);
                    } else {
                        sh.problem("actions-changed", format!("{} got {}'s actions for seq {} changed in transit", self.name, e.name, e.seq));
                    }
                } else if sender.is_none() {
                    self.stats.actions_from.insert(e.id);
                }
            }
            Some(None) => sh.problem("actions-malformed", format!("{} got an unreadable actions record from {}", self.name, e.name)),
            None => {}
        }
        match ext::find(&e.ext, ext::TAG_PED_STATUS).map(PedStatus::from_bytes) {
            Some(Some(h)) => match sender.and_then(|b| sh.sent_state(b, e.seq)) {
                Some(sent) if sent.health == h => {
                    self.stats.health_from.insert(e.id);
                }
                Some(_) => sh.problem("health-changed", format!("{} got {}'s health for seq {} changed in transit", self.name, e.name, e.seq)),
                None => {
                    if sender.is_none() {
                        self.stats.health_from.insert(e.id);
                    }
                }
            },
            Some(None) => sh.problem("health-malformed", format!("{} got an unreadable health record from {}", self.name, e.name)),
            None => {}
        }
        if let Some(b) = ext::find(&e.ext, ext::TAG_PED_LOOKS) {
            match (PedLooks::from_bytes(b), sender) {
                (Some(l), Some(bot)) if l == mover::ped_looks_for(bot) => {
                    self.stats.ped_looks_from.insert(e.id);
                    sh.ped_looks_ok.insert(bot);
                }
                (_, Some(_)) => sh.problem("ped-looks-changed", format!("{} got {}'s looks changed in transit", self.name, e.name)),
                _ => {}
            }
        }
        if new_seq && let Some(bot) = sender {
            sh.on_new_state(bot, e.seq, e.state, now, &mut self.stats);
        }
    }

    /// Another player's state passed on at once: taken like their entry in a snapshot of that time
    /// (an older build must never get one).
    fn on_player_update(&mut self, u: &PlayerUpdate, now: Instant, sh: &mut Shared) {
        if self.old_build {
            sh.problem("update-to-older-build", format!("{} acts as an older build and still got player {}'s update", self.name, u.id));
            return;
        }
        self.stats.updates += 1;
        let ms = self.client.clock.unwrap(u.server_time);
        let name = sh.names.get(&u.id).cloned().unwrap_or_default();
        let e = PlayerEntry { id: u.id, seq: u.seq, name, state: u.state, ext: u.ext.clone() };
        self.on_player_state(&e, ms, now, sh, &format!("update at {} ms", u.server_time));
    }

    /// Samples every interpolator as a frame would.
    fn render(&mut self, now: Instant) {
        if now < self.next_frame {
            return;
        }
        self.next_frame = now + FRAME;
        let Some(t) = self.client.clock.now(now) else { return };
        let target = t - RENDER_DELAY_MS;
        let me = self.me();
        for p in self.players.values() {
            if p.interp.sample(t).is_some() {
                self.stats.renders += 1;
                if target > p.last_push {
                    self.stats.extrapolated += 1;
                }
            }
        }
        // Cars nobody simulates stand still and get no new states: nothing to judge.
        for c in self.cars.values().filter(|c| c.controller != me && c.controller != 0) {
            if c.interp.sample(t).is_some() {
                self.stats.renders += 1;
                if target > c.last_push {
                    self.stats.extrapolated += 1;
                }
            }
        }
    }

    fn controls_car(&self, vid: u16) -> bool {
        let me = self.me();
        me != 0 && self.cars.get(&vid).is_some_and(|c| c.controller == me)
    }

    fn rand_secs(&mut self, (lo, hi): (f32, f32)) -> Duration {
        Duration::from_secs_f32(self.rng.range(lo, hi.max(lo)))
    }

    /// Moves the body on and sends its `STATE` (at the rate the server asks for: 30 a second by
    /// default, 20 for an older build or server), and 20 times a second its `VEHICLE_STATE`s,
    /// traffic and police, as the trainer does.
    pub fn tick(&mut self, now: Instant, sh: &mut Shared) {
        let (state_due, cars_due) = (now >= self.next_tick, now >= self.next_car_tick);
        if !self.client.is_joined() || !(state_due || cars_due) {
            return;
        }
        if state_due {
            let every = Duration::from_secs_f64(1.0 / f64::from(self.client.player_rate().max(1)));
            self.next_tick += every;
            if self.next_tick <= now {
                self.next_tick = now + every;
            }
        }
        if cars_due {
            self.next_car_tick += TICK;
            if self.next_car_tick <= now {
                self.next_car_tick = now + TICK;
            }
        }
        let dt = now.duration_since(self.last_tick).as_secs_f32().min(0.25);
        self.last_tick = now;
        self.step_phase(now, dt, sh);
        let (state, claim) = self.body();
        if state_due {
            self.send_state(now, state, claim, sh);
        }
        if cars_due {
            self.send_cars(now, state, sh);
        }
    }

    /// This tick's `STATE` (and the checks on what it claims).
    fn send_state(&mut self, now: Instant, state: PlayerState, claim: u16, sh: &mut Shared) {
        if let Phase::Riding { vid, .. } = self.phase
            && vid != 0
            && claim == vid
            && let Some(d) = self.ride_with
            && sh.last_sent(d).is_some_and(|s| s.claim == vid)
        {
            let driver = sh.pid_of(d).and_then(|p| sh.names.get(&p).cloned()).unwrap_or_else(|| format!("bot {}", d + 1));
            sh.problem("passenger-claimed-wheel", format!("{} rode in car {vid} as a passenger and claimed its driver's seat while {driver} drove it", self.name));
        }
        let elapsed = now.duration_since(self.started_at).as_secs_f32();
        let actions = ActionState {
            flags: if (elapsed as u32) % 4 == 3 { act::AIMING } else { 0 },
            aim_at: [state.pos[0] + 10.0, state.pos[1], state.pos[2]],
            shots: (elapsed * 2.0) as u16,
            jumps: (elapsed / 3.0) as u8,
            stance: (elapsed as u8 / 5) % 2,
            walk_style: 0,
            ..ActionState::default()
        };
        let health = mover::ped_status_at(elapsed);
        let mut ext_bytes = Vec::new();
        ext::push(&mut ext_bytes, ext::TAG_ACTIONS, &actions.to_bytes());
        ext::push(&mut ext_bytes, ext::TAG_PED_STATUS, &health.to_bytes());
        if now >= self.next_looks {
            self.next_looks = now + LOOKS_EVERY;
            ext::push(&mut ext_bytes, ext::TAG_PED_LOOKS, &mover::ped_looks_for(self.idx).to_bytes());
        }
        if self.traffic_on {
            let cap = if self.traffic.round1 { gottwoapples_coop_proto::traffic::capability_round1(true) } else { gottwoapples_coop_proto::traffic::capability(true) };
            ext::push(&mut ext_bytes, ext::TAG_TRAFFIC, &cap);
        }
        if let Some(bytes) = self.client.state(World::default(), &state, &ext_bytes) {
            if let Ok(Packet::State(m)) = Packet::decode(&bytes) {
                sh.log_sent(self.idx, SentState { seq: m.seq, at: now, claim, actions, health, refusal_seen: false });
            }
            self.stats.states_sent += 1;
            self.link.send(bytes, now);
        }
    }

    /// This 20 Hz tick's traffic and police reports and hits, and `VEHICLE_STATE`s.
    fn send_cars(&mut self, now: Instant, state: PlayerState, sh: &mut Shared) {
        // Our traffic, when we own a group's.
        if self.traffic_on {
            let mut points = vec![state.pos];
            points.extend(self.traffic.role.members.iter().filter_map(|m| self.players.get(m).map(|p| p.latest.pos)));
            if let Some(sent) = self.traffic.report(self.idx, now, &points, &mut self.client) {
                sh.traffic.log_report(self.me(), sent.cars, sent.peds);
                for bytes in sent.packets {
                    self.link.send(bytes, now);
                }
            }
            if let Some(bytes) = self.traffic.hit_due(now, state.pos, &mut self.client) {
                self.link.send(bytes, now);
            }
            // Police: the wanted bot's units, whatever its traffic role; the others shoot.
            let role = self.traffic.role.role;
            if let Some((packets, cars, peds)) = self.police.report(self.idx, now, state.pos, role, &mut self.client) {
                sh.police.log_report(self.me(), cars, peds);
                for bytes in packets {
                    self.link.send(bytes, now);
                }
            }
            if let Some(bytes) = self.police.hit_due(now, state.pos, &mut self.client) {
                self.link.send(bytes, now);
            }
        }

        // VEHICLE_STATE for every car the snapshots say we simulate, and our new car until it has an id.
        let looks_due = now >= self.next_car_looks;
        if looks_due {
            self.next_car_looks = now + LOOKS_EVERY;
        }
        let me = self.me();
        let mine: Vec<u16> = self.cars.iter().filter(|(_, c)| me != 0 && c.controller == me).map(|(id, _)| *id).collect();
        self.parked.retain(|id, _| mine.contains(id));
        for vid in mine {
            let (car, _) = self.car_state(vid);
            let mut e = Vec::new();
            ext::push(&mut e, ext::TAG_VEH_STATUS, &mover::veh_status_for(&car).to_bytes());
            // Looks about once a second for every car we simulate (as the trainer does), parked too.
            if looks_due {
                ext::push(&mut e, ext::TAG_VEH_LOOKS, &mover::veh_looks_for(car.model).to_bytes());
            }
            let local = if self.registered == Some(vid) { LOCAL_CAR } else { 0 };
            if let Some(bytes) = self.client.vehicle(vid, local, &car, &e) {
                self.note_car_sent(&bytes, now);
                self.link.send(bytes, now);
            }
        }
        if let Phase::Registering { car } = &self.phase
            && self.registered.is_none()
        {
            let car = *car;
            let mut e = Vec::new();
            ext::push(&mut e, ext::TAG_VEH_STATUS, &mover::veh_status_for(&car).to_bytes());
            if looks_due {
                ext::push(&mut e, ext::TAG_VEH_LOOKS, &mover::veh_looks_for(car.model).to_bytes());
            }
            if let Some(bytes) = self.client.vehicle(0, LOCAL_CAR, &car, &e) {
                self.link.send(bytes, now);
            }
        }
    }

    fn note_car_sent(&mut self, bytes: &[u8], now: Instant) {
        if let Ok(Packet::VehicleState(m)) = Packet::decode(bytes) {
            let q = self.car_sent.entry(m.vehicle_id).or_default();
            if q.len() >= 40 {
                q.pop_front();
            }
            q.push_back((m.seq, now));
        }
    }

    /// The state to report for a car we simulate, and whether we are driving it.
    fn car_state(&mut self, vid: u16) -> (VehicleState, bool) {
        match &self.phase {
            Phase::Driving { vid: d, car, .. } if *d == vid => return (*car, true),
            Phase::Registering { car } if self.registered == Some(vid) => return (*car, true),
            _ => {}
        }
        let seen = self.cars.get(&vid).map(|c| c.state);
        let car = *self.parked.entry(vid).or_insert_with(|| mover::parked(&seen.unwrap_or_default()));
        (car, false)
    }

    /// The player state for this tick, and the car it claims the driver's seat of (0 = none).
    fn body(&self) -> (PlayerState, u16) {
        let base = PlayerState { ped_model: mover::PED_MODEL, weapon_hash: mover::UNARMED, ..PlayerState::default() };
        let seated = |pos: [f32; 3], vel: [f32; 3], heading: f32, vid: u16| PlayerState {
            pos,
            vel,
            heading_deg: heading,
            flags: pflag::IN_VEHICLE,
            vehicle_id: vid,
            seat: 0,
            ..base
        };
        match &self.phase {
            Phase::Joining | Phase::Walking { .. } => {
                (PlayerState { pos: self.walker.pos, vel: self.walker.vel, heading_deg: self.walker.heading, ..base }, 0)
            }
            Phase::Registering { car } => (seated(car.pos, car.vel, gottwoapples_coop_proto::client::heading_from_quat(car.rot), 0), 0),
            Phase::Claiming { spot, .. } => (seated(spot.pos, [0.0; 3], spot.heading, spot.vid), spot.vid),
            Phase::Driving { vid, car, .. } => (seated(car.pos, car.vel, gottwoapples_coop_proto::client::heading_from_quat(car.rot), *vid), *vid),
            Phase::Riding { vid, .. } => match self.ride_seat {
                Some(seat) if *vid != 0 => (
                    PlayerState { pos: self.ride_pos, flags: pflag::IN_VEHICLE, vehicle_id: *vid, seat, ..base },
                    if seat == 0 { *vid } else { 0 },
                ),
                _ => (PlayerState { pos: self.ride_pos, ..base }, 0),
            },
        }
    }

    /// A riding passenger's seat this tick, from a flaky "game" (see [`GAME_SEAT_UNKNOWN`]): with
    /// [`SeatKeeper`] as the trainer does, or with the trainer's old rule (`naive_seat`).
    fn ride_tick(&mut self, now: Instant, vid: u16, boarded: Instant, driver: Option<u16>) {
        let Some(car) = self.cars.get(&vid).map(|c| c.state) else {
            self.ride_seat = None;
            return;
        };
        // In the seat beside the driver, a little behind where the snapshots last had the car.
        let f = mover::forward(gottwoapples_coop_proto::client::heading_from_quat(car.rot) - 90.0);
        self.ride_pos = [car.pos[0] + f[0] * 0.8, car.pos[1] + f[1] * 0.8, car.pos[2]];
        let entity = if self.rng.chance(NO_CAR_FOR_A_TICK) { 0 } else { 0x1_0000 + u64::from(vid) };
        let drives = driver.and_then(|d| self.players.get(&d)).is_some_and(|p| p.latest.is_driving() && p.latest.vehicle_id == vid);
        let input = SeatInput {
            car: entity,
            game_seat: (!self.rng.chance(GAME_SEAT_UNKNOWN)).then_some(1),
            placed_seat: (now.duration_since(boarded) < PLACED_FOR).then_some(1),
            other_driver: drives && !self.rng.chance(DRIVER_NOT_SEEN),
            free_seat: 1,
        };
        self.ride_seat = if self.naive_seat {
            // Before the fix: the seat it was put in, else a passenger only while someone else
            // is seen driving and the car is drawn (not handed to us), else the wheel.
            match (input.car, input.placed_seat) {
                (0, _) => None,
                (_, Some(s)) => Some(s),
                _ if input.other_driver && !self.controls_car(vid) => Some(input.free_seat),
                _ => Some(0),
            }
        } else {
            let t = now.duration_since(self.started_at).as_secs_f64() * 1000.0;
            self.seat_keeper.decide(t, input).0.map(|c| c.seat)
        };
        self.stats.ride_ticks += 1;
    }

    fn step_phase(&mut self, now: Instant, dt: f32, sh: &mut Shared) {
        let phase = std::mem::replace(&mut self.phase, Phase::Joining);
        self.phase = match phase {
            Phase::Joining => Phase::Joining,
            Phase::Walking { until } => {
                self.walker.step(dt, &mut self.rng);
                match (self.driver && now >= until).then(|| sh.take_parked(self.idx)).flatten() {
                    Some(spot) => {
                        self.stats.claims += 1;
                        self.walker.place(spot.pos);
                        Phase::Claiming { spot, since: now }
                    }
                    None => Phase::Walking { until },
                }
            }
            Phase::Registering { car } => match self.registered {
                // A passenger leaves its own car parked where it is, and goes to its driver.
                Some(vid) if self.controls_car(vid) && self.ride_with.is_some() => {
                    self.parked.insert(vid, mover::parked(&car));
                    self.ride_pos = self.walker.pos;
                    Phase::Riding { vid: 0, since: None }
                }
                Some(vid) if self.controls_car(vid) => self.start_driving(vid, car, now),
                _ => Phase::Registering { car },
            },
            Phase::Riding { mut vid, mut since } => {
                let driver = self.ride_with.and_then(|b| sh.pid_of(b));
                if vid == 0
                    && let Some(p) = driver.and_then(|d| self.players.get(&d))
                    && p.latest.is_driving()
                {
                    // Gets in beside them (once in, stays in).
                    vid = p.latest.vehicle_id;
                    since = Some(now);
                }
                match since {
                    Some(boarded) if vid != 0 => self.ride_tick(now, vid, boarded, driver),
                    _ => self.ride_seat = None,
                }
                Phase::Riding { vid, since }
            }
            Phase::Claiming { spot, since } => {
                if self.controls_car(spot.vid) {
                    if spot.by != self.idx {
                        self.stats.handovers_done += 1;
                        sh.handovers_done += 1;
                    }
                    let car = self.cars.get(&spot.vid).map_or_else(VehicleState::default, |c| c.state);
                    self.parked.remove(&spot.vid);
                    self.start_driving(spot.vid, car, now)
                } else if now.duration_since(since) > CLAIM_TIMEOUT || !self.cars.contains_key(&spot.vid) {
                    self.stats.claims_refused += 1;
                    if self.cars.contains_key(&spot.vid) {
                        sh.board.push(spot);
                    }
                    let walk = self.rand_secs(self.walk_secs);
                    Phase::Walking { until: now + walk }
                } else {
                    Phase::Claiming { spot, since }
                }
            }
            Phase::Driving { vid, car, mut drive, until, from_tick } => {
                let car = drive.step(&car, dt);
                if now >= until {
                    // Park, get out, and leave the car for whoever wants it.
                    let stopped = mover::parked(&car);
                    self.parked.insert(vid, stopped);
                    sh.board.push(Parked {
                        vid,
                        pos: stopped.pos,
                        heading: gottwoapples_coop_proto::client::heading_from_quat(stopped.rot),
                        by: self.idx,
                        at: now,
                    });
                    let f = mover::forward(gottwoapples_coop_proto::client::heading_from_quat(stopped.rot) + 90.0);
                    self.walker.place([stopped.pos[0] + f[0] * 2.0, stopped.pos[1] + f[1] * 2.0, stopped.pos[2]]);
                    let walk = self.rand_secs(self.walk_secs);
                    Phase::Walking { until: now + walk }
                } else {
                    Phase::Driving { vid, car, drive, until, from_tick }
                }
            }
        };
    }

    fn start_driving(&mut self, vid: u16, car: VehicleState, now: Instant) -> Phase {
        let drive = Drive::through(&car, self.area, &mut self.rng);
        // A driver carrying a passenger drives all run.
        let secs = if self.carries { Duration::from_secs(86_400) } else { self.rand_secs(self.drive_secs) };
        let from_tick = self.cars.get(&vid).map_or(0, |c| c.tick);
        Phase::Driving { vid, car, drive, until: now + secs, from_tick }
    }

    /// Says goodbye (past the simulated network, so the server frees the slot at once).
    pub fn leave(&mut self) {
        if let Some(b) = self.client.bye() {
            self.link.send_now(&b);
            self.link.send_now(&b);
            self.stats.closed.get_or_insert(Closed::Left);
        }
    }
}
