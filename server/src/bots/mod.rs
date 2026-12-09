// SPDX-License-Identifier: GPL-3.0-or-later
//! Test bots for co-op: N fake players, each a full protocol v2 client on its own UDP socket, that
//! join a `gottwoapples-server`, walk and drive about, hand cars to each other and report what they see,
//! through a simulated bad network. [`run`] runs them and returns a [`Report`]; the `gottwoapples-bots`
//! program and `tests/bots.rs` are thin wrappers around it.
//!
//! What every bot does follows the client rules in `gottwoapples_coop_proto`'s documentation: it joins
//! with `HELLO`, sends `STATE` 20 times a second (with an actions record each time and its looks
//! about once a second), sends a `VEHICLE_STATE` for every car the snapshots say it simulates,
//! keeps a buffer of states per player and car stamped with snapshot server time, estimates the
//! server clock ([`gottwoapples_coop_proto::client::ServerClock`]) and draws everyone two snapshot
//! intervals in the past ([`gottwoapples_coop_proto::client::Interpolator`]).
//!
//! Drivers (a `drive_percent` share of the bots) register a car of their own (local id 1), drive
//! laps in it once the server has given it an id, then park, get out and put it on a shared board
//! of parked cars; a driver on foot takes a car off the board (someone else's first), sits in its
//! driver's seat and drives it once the server makes them its controller: a hand-over.
//!
//! Passengers (`passengers`, taken from the bots that do not drive) each ride with a driver of
//! their own, who then drives all run: the passenger first parks a car of its own
//! [`PASSENGER_CAR_AWAY_M`] from the area (so an empty car stands far from two players at the same
//! spot), then gets in beside its driver and rides along. It reports its seat the way the trainer
//! does ([`gottwoapples_coop_proto::seat::SeatKeeper`]) from a flaky "game" that often cannot say which
//! seat it is in, says now and then it is in no car, and misses that the driver drives.
//!
//! The bots share one process, so they can check each other: who saw whom, that what a bot sent
//! arrived unchanged (actions, looks), how long a state took from one bot to another, that every
//! car has one controller in each tick, that whoever is in a driver's seat is the one simulating
//! that car, that no car shows up twice, that an empty car is not passed back and forth
//! ([`PING_PONG_CHANGES`] changes of controller within [`PING_PONG_TICKS`] with nobody at the wheel)
//! and that a passenger never claims, nor is shown in, the driver's seat of the car it rides in.
//!
//! With `traffic`, every bot also shares traffic: see [`traffic`] for that scenario and its checks.
//! With `police` too, the second bot is wanted and its cops are shared: see [`police`].

mod bot;
pub mod mover;
pub mod net;
pub mod police;
pub mod traffic;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use gottwoapples_coop_proto::client::Closed;
use gottwoapples_coop_proto::{ActionState, DEFAULT_COOP_PORT, PedStatus, PlayerState};

pub use bot::{Bot, BotStats};
use net::{Impairment, Rng};

/// How far from the area's centre a passenger parks its own car (m): beyond the server's 150 m
/// hand-over distance from where the riders are, within its stream radius.
pub const PASSENGER_CAR_AWAY_M: f32 = 200.0;
/// An empty car changing controller this many times within [`PING_PONG_TICKS`] snapshot ticks
/// (5 s) is being passed back and forth.
pub const PING_PONG_CHANGES: usize = 3;
pub const PING_PONG_TICKS: u32 = 100;

/// Settings for a run.
#[derive(Clone, Debug)]
pub struct BotsConfig {
    pub server: SocketAddr,
    pub count: usize,
    /// Share of packets lost, in percent, each way.
    pub loss_percent: f32,
    /// Packets that get through are held back up to this long (ms), each way.
    pub jitter_ms: u32,
    pub seconds: f32,
    /// Share of bots that drive, in percent.
    pub drive_percent: f32,
    pub seed: u64,
    /// Names are this and a number.
    pub name: String,
    /// The first bot's UDP port (the next ones count up); None = any free port.
    pub local_port: Option<u16>,
    /// Where the bots roam, and how far from there (m).
    pub centre: [f32; 3],
    pub spread: f32,
    /// How long a driver drives before parking, and walks before getting into a car (s, min and max).
    pub drive_secs: (f32, f32),
    pub walk_secs: (f32, f32),
    /// Time between two bots starting to join (the server takes 5 `HELLO`s a second from one address).
    pub join_gap: Duration,
    /// Bots (of those that do not drive) that ride along with a driver as passengers.
    pub passengers: usize,
    /// Passengers work their seat out with the trainer's old rule (to check the checks catch it).
    pub naive_passengers: bool,
    /// Print a status line this often (None = no status lines).
    pub status_every: Option<Duration>,
    /// Every bot shares traffic, and the owner walks away and comes back ([`traffic`]).
    pub traffic: bool,
    /// With `traffic`: the second bot is wanted and reports its police units ([`police`]).
    pub police: bool,
    /// The last this many bots play builds from before player updates: they ask for none (and
    /// must get none) and send their state 20 times a second.
    pub old_players: usize,
}

impl Default for BotsConfig {
    fn default() -> Self {
        Self {
            server: SocketAddr::from(([127, 0, 0, 1], DEFAULT_COOP_PORT)),
            count: 4,
            loss_percent: 0.0,
            jitter_ms: 0,
            seconds: 30.0,
            drive_percent: 50.0,
            seed: 1,
            name: "Bot".to_owned(),
            local_port: None,
            // Los Santos International, a big flat open space.
            centre: [-1037.0, -2737.0, 13.8],
            spread: 60.0,
            drive_secs: (2.0, 4.0),
            walk_secs: (1.0, 2.0),
            join_gap: Duration::from_millis(300),
            status_every: Some(Duration::from_secs(1)),
            passengers: 0,
            naive_passengers: false,
            traffic: false,
            police: false,
            old_players: 0,
        }
    }
}

/// Count, mean and maximum of some measurements, with a window that the status line empties.
#[derive(Clone, Debug, Default)]
pub struct Samples {
    pub n: u64,
    pub sum: f64,
    pub max: f64,
    win_n: u64,
    win_sum: f64,
}

impl Samples {
    pub fn add(&mut self, v: f64) {
        self.n += 1;
        self.sum += v;
        self.max = self.max.max(v);
        self.win_n += 1;
        self.win_sum += v;
    }

    pub fn mean(&self) -> Option<f64> {
        (self.n > 0).then(|| self.sum / self.n as f64)
    }

    fn take_window(&mut self) -> (u64, f64) {
        let w = (self.win_n, self.win_sum);
        self.win_n = 0;
        self.win_sum = 0.0;
        w
    }
}

/// A `STATE` a bot sent, so the others can check what they got.
#[derive(Clone, Copy, Debug)]
pub struct SentState {
    pub seq: u16,
    pub at: Instant,
    /// The car whose driver's seat it claimed (0 = none).
    pub claim: u16,
    pub actions: ActionState,
    /// The health record sent with it.
    pub health: PedStatus,
    /// Someone saw the server pass this state on with the claim refused (on foot).
    pub refusal_seen: bool,
}

/// A parked car any driver may take.
#[derive(Clone, Copy, Debug)]
pub struct Parked {
    pub vid: u16,
    pub pos: [f32; 3],
    pub heading: f32,
    /// The bot that parked it.
    pub by: usize,
    pub at: Instant,
}

/// What the bots share: who is who, what each sent, the parked cars, and the checks.
#[derive(Default)]
pub struct Shared {
    /// Player id to bot number.
    pub pid_bot: HashMap<u16, usize>,
    sent: Vec<VecDeque<SentState>>,
    pub board: Vec<Parked>,
    /// The controller each car had in each tick, and the bot that saw it first.
    car_ticks: HashMap<(u32, u16), (u16, String)>,
    /// Car id to the bot that registered it.
    pub car_origin: HashMap<u16, usize>,
    /// The models of bot cars (each bot's own, unique to the run).
    pub bot_models: HashSet<u64>,
    /// Bots whose looks someone got intact, and cars whose looks someone got intact.
    pub ped_looks_ok: HashSet<usize>,
    pub veh_looks_ok: HashSet<u16>,
    /// Cars whose status record someone got with the state it was sent with.
    pub veh_status_ok: HashSet<u16>,
    /// Seat claims the server passed on as on foot, per claiming bot.
    pub refused_relays: Vec<u64>,
    /// Snapshot entries checked: a driven car's controller, a car's controller in a tick.
    pub driven_checks: u64,
    pub controller_checks: u64,
    pub handovers_done: u64,
    problems: Vec<(String, u64, String)>,
    /// Player names and the passengers' player ids.
    pub names: HashMap<u16, String>,
    pub passenger_pids: HashSet<u16>,
    /// Each car's newest (tick, controller), and the ticks it changed controller with nobody at
    /// the wheel lately.
    car_last: HashMap<u16, (u32, u16)>,
    empty_changes: HashMap<u16, VecDeque<u32>>,
    /// The traffic scenario's shared bookkeeping.
    pub traffic: traffic::SharedTraffic,
    /// The police scenario's.
    pub police: police::SharedPolice,
}

impl Shared {
    fn new(bots: usize) -> Self {
        Self { sent: vec![VecDeque::new(); bots], refused_relays: vec![0; bots], ..Self::default() }
    }

    /// Records something wrong (the same kind is counted, and its first example kept).
    pub fn problem(&mut self, key: &str, msg: String) {
        match self.problems.iter_mut().find(|(k, _, _)| k == key) {
            Some((_, n, _)) => *n += 1,
            None => self.problems.push((key.to_owned(), 1, msg)),
        }
    }

    pub fn log_sent(&mut self, bot: usize, s: SentState) {
        let q = &mut self.sent[bot];
        if q.len() >= 128 {
            q.pop_front();
        }
        q.push_back(s);
    }

    pub fn sent_state(&self, bot: usize, seq: u16) -> Option<SentState> {
        self.sent.get(bot)?.iter().rev().find(|s| s.seq == seq).copied()
    }

    /// The newest `STATE` bot `bot` sent.
    pub fn last_sent(&self, bot: usize) -> Option<SentState> {
        self.sent.get(bot)?.back().copied()
    }

    /// Bot `bot`'s player id, once it joined.
    pub fn pid_of(&self, bot: usize) -> Option<u16> {
        self.pid_bot.iter().find(|&(_, &b)| b == bot).map(|(&p, _)| p)
    }

    /// Another bot's state `seq` reached a viewer: how long it took, and whether a seat claim in
    /// it was refused.
    pub fn on_new_state(&mut self, bot: usize, seq: u16, relayed: PlayerState, now: Instant, viewer: &mut BotStats) {
        let Some(s) = self.sent.get_mut(bot).and_then(|q| q.iter_mut().rev().find(|s| s.seq == seq)) else { return };
        viewer.relay.add(now.duration_since(s.at).as_secs_f64() * 1000.0);
        if s.claim != 0 && !relayed.is_driving() && !s.refusal_seen {
            s.refusal_seen = true;
            self.refused_relays[bot] += 1;
        }
    }

    /// Car `vid` had `controller` in `tick`, as one bot saw it: every bot must see the same one.
    /// `driven`: someone sat at its wheel in that tick.
    pub fn on_car_in_tick(&mut self, tick: u32, vid: u16, controller: u16, driven: bool, viewer: &str) {
        self.controller_checks += 1;
        match self.car_ticks.get(&(tick, vid)) {
            Some((c, first)) if *c != controller => {
                let msg = format!("car {vid} had two controllers in tick {tick}: player {c} for {first}, player {controller} for {viewer}");
                self.problem("two-controllers", msg);
            }
            Some(_) => {}
            None => {
                self.car_ticks.insert((tick, vid), (controller, viewer.to_owned()));
                self.on_controller(tick, vid, controller, driven);
            }
        }
    }

    /// The first sighting of car `vid` in `tick`: an empty car that keeps changing controller is
    /// a problem (two players at the same spot passing it back and forth).
    fn on_controller(&mut self, tick: u32, vid: u16, controller: u16, driven: bool) {
        let before = match self.car_last.get(&vid) {
            Some(&(t, _)) if t >= tick => return,
            last => last.map(|&(_, c)| c),
        };
        self.car_last.insert(vid, (tick, controller));
        if driven || before.is_none_or(|c| c == controller) {
            return;
        }
        let q = self.empty_changes.entry(vid).or_default();
        q.push_back(tick);
        while q.front().is_some_and(|&t| t + PING_PONG_TICKS < tick) {
            q.pop_front();
        }
        if q.len() >= PING_PONG_CHANGES {
            let span = f64::from(tick - q[0]) / 20.0;
            let n = q.len();
            self.problem(
                "empty-car-ping-pong",
                format!("car {vid} changed controller {n} times in {span:.1} s with nobody at the wheel (now player {controller}, tick {tick})"),
            );
        }
    }

    /// Takes a parked car for bot `me`: the longest-parked of someone else's, else its own.
    pub fn take_parked(&mut self, me: usize) -> Option<Parked> {
        let pick = self
            .board
            .iter()
            .enumerate()
            .filter(|(_, p)| p.by != me)
            .min_by_key(|(_, p)| p.at)
            .or_else(|| self.board.iter().enumerate().find(|(_, p)| p.by == me))
            .map(|(i, _)| i)?;
        Some(self.board.remove(pick))
    }

    fn prune(&mut self) {
        if let Some(newest) = self.car_ticks.keys().map(|(t, _)| *t).max() {
            let floor = newest.saturating_sub(100);
            self.car_ticks.retain(|(t, _), _| *t >= floor);
        }
    }
}

/// One bot's results.
#[derive(Clone, Debug)]
pub struct BotReport {
    pub name: String,
    pub driver: bool,
    pub stats: BotStats,
    /// Its seat claims the server passed on as on foot.
    pub refused_relays: u64,
    /// The other bots it never saw.
    pub never_saw: Vec<String>,
    /// Packets lost by the simulated network, out and in.
    pub lost: (u64, u64),
    /// It played a build from before player updates.
    pub old_build: bool,
}

/// What a run found.
#[derive(Clone, Debug)]
pub struct Report {
    pub elapsed: Duration,
    pub server: SocketAddr,
    pub bots: Vec<BotReport>,
    pub drivers: usize,
    /// Something is wrong with sync: the run failed.
    pub problems: Vec<String>,
    /// Worth a look, but not a failure.
    pub warnings: Vec<String>,
    pub driven_checks: u64,
    pub controller_checks: u64,
    pub handovers_done: u64,
    pub cars_registered: usize,
    /// Passengers, and the ticks they rode in a driver's car.
    pub passengers: usize,
    pub ride_ticks: u64,
    /// Traffic scenario: lists followers got, records checked against what the owner sent, and
    /// each follower's share of copy ids that carried over when the new owner took over.
    pub traffic_lists: u64,
    pub traffic_checked: u64,
    pub traffic_kept: Vec<f32>,
    /// Round 2: updates followers got, parts of sets, kills followers sent, kills owners got, and
    /// kills that came back to the follower as a dead person.
    pub traffic_updates: u64,
    pub traffic_parts: u64,
    pub traffic_hits_sent: u64,
    pub traffic_hits_got: u64,
    pub traffic_kills_seen: u64,
    /// Police: dispatch sets the wanted bot sent (and while it followed someone's traffic),
    /// complete dispatch sets others got, units checked against what it sent, kills of its
    /// officers sent, got by it, and come back dead.
    pub police_reports: u64,
    pub police_reports_as_follower: u64,
    pub police_sets: u64,
    pub police_checked: u64,
    pub police_hits_sent: u64,
    pub police_hits_got: u64,
    pub police_kills_seen: u64,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }

    /// The per-bot table, the checks, and the verdict.
    pub fn summary(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "Summary: {} bots ({} driving) on {} for {:.1} s", self.bots.len(), self.drivers, self.server, self.elapsed.as_secs_f64());
        let _ = writeln!(
            s,
            "  {:<8} {:>4} {:>6} {:>6} {:>6} {:>5} {:>6} {:>5} {:>11} {:>11} {:>7} {:>9} {:>9}  {}",
            "bot", "id", "join", "snaps", "missed", "late", "seen", "cars", "rtt avg/max", "relay a/max", "extrap", "handovers", "claims", "status"
        );
        for b in &self.bots {
            let st = &b.stats;
            let ms = |x: &Samples| match x.mean() {
                Some(m) => format!("{m:.0}/{:.0}", x.max),
                None => "-".to_owned(),
            };
            let status = match &st.closed {
                None if st.player_id.is_none() => "never joined".to_owned(),
                None | Some(Closed::Left) => "ok".to_owned(),
                Some(c) => c.message(),
            };
            let _ = writeln!(
                s,
                "  {:<8} {:>4} {:>6} {:>6} {:>6} {:>5} {:>6} {:>5} {:>11} {:>11} {:>6.1}% {:>9} {:>9}  {}",
                b.name,
                st.player_id.map_or("-".to_owned(), |i| i.to_string()),
                st.join_ms.map_or("-".to_owned(), |m| format!("{m:.0}ms")),
                st.snapshots,
                st.missed,
                st.late,
                format!("{}/{}", st.seen_players.len(), self.bots.len().saturating_sub(1)),
                st.seen_cars.len(),
                ms(&st.rtt),
                ms(&st.relay),
                st.extrapolated_share() * 100.0,
                format!("{}/{}", st.handovers_seen, st.handovers_done),
                format!("{}/{}/{}", st.claims, st.claims_refused, b.refused_relays),
                status,
            );
        }
        let _ = writeln!(
            s,
            "  (join: HELLO to WELCOME; rtt: own car state to the snapshot carrying it; relay: one bot's state to another bot; \
             handovers: seen/done; claims: made/given up/refused by the server at least once)"
        );
        let secs = self.elapsed.as_secs_f64().max(0.001);
        let states: Vec<String> = self
            .bots
            .iter()
            .map(|b| {
                let relay = b.stats.relay.mean().map_or("-".to_owned(), |m| format!("{m:.0} ms"));
                let old = if b.old_build { ", older build" } else { "" };
                format!("{} sent {:.0}/s, got {} updates (relay {relay}{old})", b.name, b.stats.states_sent as f64 / secs, b.stats.updates)
            })
            .collect();
        let _ = writeln!(s, "Player states: {}", states.join("; "));
        let _ = writeln!(
            s,
            "Checks: {} driven-car entries (driver = controller), {} car-in-tick entries (one controller each), {} cars registered, {} hand-overs",
            self.driven_checks, self.controller_checks, self.cars_registered, self.handovers_done
        );
        if self.passengers > 0 {
            let _ = writeln!(
                s,
                "Passengers: {} riding along with a driver each, {} ticks in all",
                self.passengers, self.ride_ticks
            );
        }
        if self.traffic_lists > 0 {
            let kept: Vec<String> = self.traffic_kept.iter().map(|k| format!("{:.0}%", k * 100.0)).collect();
            let _ = writeln!(
                s,
                "Traffic: {} whole lists or sets to followers ({} parts), {} updates, {} records checked against what the owner sent, copy ids kept at the hand-over: {}; kills: {} sent, {} reached the owner, {} came back dead",
                self.traffic_lists,
                self.traffic_parts,
                self.traffic_updates,
                self.traffic_checked,
                if kept.is_empty() { "-".to_owned() } else { kept.join(", ") },
                self.traffic_hits_sent,
                self.traffic_hits_got,
                self.traffic_kills_seen
            );
        }
        if self.police_reports > 0 {
            let _ = writeln!(
                s,
                "Police: the wanted bot sent {} dispatch sets ({} while following someone's traffic); others got {} whole sets, {} units checked; kills of officers: {} sent, {} reached the wanted bot, {} came back dead",
                self.police_reports,
                self.police_reports_as_follower,
                self.police_sets,
                self.police_checked,
                self.police_hits_sent,
                self.police_hits_got,
                self.police_kills_seen
            );
        }
        for w in &self.warnings {
            let _ = writeln!(s, "Warning: {w}");
        }
        if self.problems.is_empty() {
            let _ = writeln!(s, "OK: everyone saw everyone, every driven car had one controller, no car was duplicated.");
        } else {
            for p in &self.problems {
                let _ = writeln!(s, "PROBLEM: {p}");
            }
            let _ = writeln!(s, "FAILED: {} problem(s).", self.problems.len());
        }
        s
    }
}

/// What the previous status line counted, per bot.
#[derive(Clone, Copy, Default)]
struct Prev {
    snapshots: u64,
    missed: i64,
    late: u64,
    renders: u64,
    extrapolated: u64,
}

fn status_line(elapsed: Duration, bots: &mut [Bot], prev: &mut [Prev], sh: &Shared, every: Duration) -> String {
    let live: Vec<usize> = (0..bots.len()).filter(|&i| bots[i].is_live()).collect();
    let mut d = Prev::default();
    let (mut rtt, mut relay) = ((0u64, 0.0f64), (0u64, 0.0f64));
    for i in 0..bots.len() {
        let st = &mut bots[i].stats;
        d.snapshots += st.snapshots - prev[i].snapshots;
        d.missed += st.missed - prev[i].missed;
        d.late += st.late - prev[i].late;
        d.renders += st.renders - prev[i].renders;
        d.extrapolated += st.extrapolated - prev[i].extrapolated;
        prev[i] = Prev { snapshots: st.snapshots, missed: st.missed, late: st.late, renders: st.renders, extrapolated: st.extrapolated };
        let (n, s) = st.rtt.take_window();
        rtt = (rtt.0 + n, rtt.1 + s);
        let (n, s) = st.relay.take_window();
        relay = (relay.0 + n, relay.1 + s);
    }
    let avg = |(n, s): (u64, f64)| if n == 0 { "-".to_owned() } else { format!("{:.0}ms", s / n as f64) };
    let sees: Vec<String> = bots.iter().map(|b| if b.is_live() { let (p, c) = b.sees(); format!("{p}/{c}") } else { "-".to_owned() }).collect();
    let ctrl: Vec<String> = bots.iter().map(|b| if b.is_live() { b.controls().to_string() } else { "-".to_owned() }).collect();
    let seen = bots.iter().filter(|b| b.is_live()).map(|b| b.stats.handovers_seen);
    let (smin, smax) = seen.fold((u64::MAX, 0), |(a, b), x| (a.min(x), b.max(x)));
    let refused: u64 = bots.iter().map(|b| b.stats.claims_refused).sum::<u64>() + sh.refused_relays.iter().sum::<u64>();
    let kicked = bots.iter().filter(|b| matches!(b.stats.closed, Some(Closed::Server(_)) | Some(Closed::Version { .. }) | Some(Closed::NoReply) | Some(Closed::Silent))).count();
    let per_sec = d.snapshots as f64 / every.as_secs_f64() / live.len().max(1) as f64;
    format!(
        "[{:>4.0}s] in {}/{} | sees p/c {} | snaps {:.1}/s each, missed {}, late {} | rtt {} relay {} | extrap {:.1}% | ctrl {} | handovers {} (seen {}-{}) | refused {} | dropped {}",
        elapsed.as_secs_f64(),
        live.len(),
        bots.len(),
        sees.join(" "),
        per_sec,
        d.missed,
        d.late,
        avg(rtt),
        avg(relay),
        if d.renders == 0 { 0.0 } else { d.extrapolated as f64 * 100.0 / d.renders as f64 },
        ctrl.join(" "),
        sh.handovers_done,
        if smin == u64::MAX { 0 } else { smin },
        smax,
        refused,
        kicked,
    )
}

/// Runs the bots against `cfg.server` for `cfg.seconds`, printing status lines through `out`, and
/// returns what they found. Fails only when a socket cannot be opened.
pub fn run(cfg: &BotsConfig, out: &mut dyn FnMut(&str)) -> std::io::Result<Report> {
    let start = Instant::now();
    let n = cfg.count;
    let drivers = ((n as f32) * cfg.drive_percent.clamp(0.0, 100.0) / 100.0).round() as usize;
    let mut sh = Shared::new(n);
    let mut rng = Rng::new(cfg.seed);
    let imp = Impairment { loss: (cfg.loss_percent / 100.0).clamp(0.0, 0.95), jitter_ms: cfg.jitter_ms };
    // Car models unique to this run, so cars left on the server by an earlier run are not taken
    // for duplicates.
    let run_tag = (rng.next_u64() & 0xFFFF) << 16;
    let bind_ip = match cfg.server.ip() {
        ip if ip.is_loopback() => ip,
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    let mut bots = Vec::with_capacity(n);
    for i in 0..n {
        let port = cfg.local_port.map_or(0, |p| p.wrapping_add(i as u16));
        let sock = UdpSocket::bind((bind_ip, port))?;
        sock.set_nonblocking(true)?;
        // Drivers spread evenly through the bots.
        let driver = drivers > 0 && (i + 1) * drivers / n > i * drivers / n;
        let model = 0x7B07_0000_0000 | run_tag | i as u64;
        let join_at = start + cfg.join_gap * i as u32;
        let mut b = Bot::new(i, driver, model, sock, cfg, imp, rng.next_u64(), join_at, start);
        if i + cfg.old_players.min(n) >= n {
            b.act_as_older_build(start);
        }
        bots.push(b);
    }
    // Passengers: the first bots that do not drive, each with a driver of its own.
    let driver_idx: Vec<usize> = bots.iter().filter(|b| b.driver).map(|b| b.idx).collect();
    let riders: Vec<usize> = bots.iter().filter(|b| !b.driver).map(|b| b.idx).take(cfg.passengers.min(driver_idx.len())).collect();
    for (k, &r) in riders.iter().enumerate() {
        let d = driver_idx[k];
        bots[d].carries = true;
        let b = &mut bots[r];
        b.ride_with = Some(d);
        b.naive_seat = cfg.naive_passengers;
        b.far_car_at = [cfg.centre[0] + PASSENGER_CAR_AWAY_M, cfg.centre[1] + 20.0 * k as f32, cfg.centre[2]];
    }
    for b in &bots {
        if b.driver || b.ride_with.is_some() {
            sh.bot_models.insert(b.car_model);
        }
    }
    out(&format!(
        "gottwoapples-bots: {n} bots ({drivers} driving, {} riding along) joining {} with {}% loss and up to {} ms jitter each way, for {} s",
        riders.len(),
        cfg.server,
        cfg.loss_percent,
        cfg.jitter_ms,
        cfg.seconds
    ));

    let deadline = start + Duration::from_secs_f32(cfg.seconds.max(0.0));
    let mut next_status = cfg.status_every.map(|e| start + e);
    let mut prev = vec![Prev::default(); n];
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        for b in &mut bots {
            b.pump(now, &mut sh);
            b.tick(now, &mut sh);
        }
        if cfg.traffic {
            step_traffic_scenario(cfg, &mut bots, &mut sh, now, start, deadline);
        }
        if let (Some(at), Some(every)) = (next_status, cfg.status_every)
            && now >= at
        {
            out(&status_line(now - start, &mut bots, &mut prev, &sh, every));
            next_status = Some(at + every);
            sh.prune();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let elapsed = start.elapsed();
    for b in &mut bots {
        b.leave();
    }
    Ok(report(cfg, bots, sh, drivers, elapsed, start))
}

/// The traffic scenario's moves and role checks: at 40% of the run the owner of the group walks
/// away (1 km), at 70% it comes back.
fn step_traffic_scenario(cfg: &BotsConfig, bots: &mut [Bot], sh: &mut Shared, now: Instant, start: Instant, deadline: Instant) {
    let run = deadline.duration_since(start).as_secs_f32();
    let t = now.duration_since(start).as_secs_f32();
    let away = [cfg.centre[0] + 1000.0, cfg.centre[1], cfg.centre[2]];
    if sh.traffic.leaver.is_none() && t >= run * 0.4 && t < run * 0.55 {
        let owner = bots.iter().position(|b| b.is_live() && b.traffic.role.role == gottwoapples_coop_proto::RoleKind::Owner && !b.traffic.role.members.is_empty());
        if let Some(i) = owner {
            sh.traffic.leaver = Some(i);
            sh.traffic.left_at = Some(now);
            sh.traffic.old_owner = bots[i].me();
            bots[i].teleport(away, true);
        }
    }
    if let (Some(i), None) = (sh.traffic.leaver, sh.traffic.back_at)
        && t >= run * 0.7
    {
        sh.traffic.back_at = Some(now);
        bots[i].teleport(cfg.centre, false);
    }
    if let (Some(i), Some(left), None) = (sh.traffic.leaver, sh.traffic.left_at, sh.traffic.new_owner)
        && let Some(b) = bots.iter().find(|b| b.idx != i && b.traffic.role.role == gottwoapples_coop_proto::RoleKind::Owner && b.traffic.role.members.iter().any(|m| *m != bots[i].me()))
        && now > left
    {
        sh.traffic.new_owner = Some(b.me());
    }
    if cfg.police
        && let Some(w) = bots.iter().position(|b| b.police.wanted)
    {
        let at = bots[w].pos();
        for b in bots.iter_mut().filter(|b| !b.police.wanted) {
            let near = b.is_live() && b.me() != 0 && police::in_range(b.pos(), at);
            b.police.track_near(near, now);
        }
    }
    let roles: Vec<(u16, gottwoapples_coop_proto::TrafficRole, [f32; 3])> =
        bots.iter().filter(|b| b.is_live() && b.me() != 0).map(|b| (b.me(), b.traffic.role.clone(), b.pos())).collect();
    for (key, msg) in sh.traffic.check_roles(&roles, now) {
        sh.problem(&key, msg);
    }
}

fn report(cfg: &BotsConfig, bots: Vec<Bot>, sh: Shared, drivers: usize, elapsed: Duration, start: Instant) -> Report {
    let end = start + elapsed;
    let mut problems = Vec::new();
    let mut warnings = Vec::new();
    let joined: Vec<(usize, u16)> = bots.iter().filter_map(|b| Some((b.idx, b.stats.player_id?))).collect();
    let mut reports = Vec::new();
    for b in &bots {
        let st = &b.stats;
        match (&st.player_id, &st.closed) {
            (None, why) => problems.push(format!(
                "{} never joined: {}",
                b.name,
                why.as_ref().map_or("still waiting for the server's answer".to_owned(), Closed::message)
            )),
            (Some(_), Some(c)) if *c != Closed::Left => problems.push(format!("{} was disconnected: {}", b.name, c.message())),
            _ => {}
        }
        let mut never_saw = Vec::new();
        if st.player_id.is_some() {
            for &(j, pid) in &joined {
                if j == b.idx {
                    continue;
                }
                if !st.seen_players.contains(&pid) {
                    never_saw.push(bots[j].name.clone());
                    problems.push(format!("{} never saw {}", b.name, bots[j].name));
                } else if !st.actions_from.contains(&pid) {
                    problems.push(format!("{} saw {} but never got its actions record intact", b.name, bots[j].name));
                } else if !st.health_from.contains(&pid) {
                    problems.push(format!("{} saw {} but never got its health record intact", b.name, bots[j].name));
                }
            }
        }
        reports.push(BotReport {
            name: b.name.clone(),
            driver: b.driver,
            stats: st.clone(),
            refused_relays: sh.refused_relays[b.idx],
            never_saw,
            lost: (b.link.lost_out, b.link.lost_in),
            old_build: b.old_build,
        });
        // A build that asks for player updates, on a server that sends them, among others.
        if !b.old_build
            && b.client.player_updates()
            && joined.len() > 1
            && st.joined_at.is_some_and(|t| end.duration_since(t) >= Duration::from_secs(3))
            && st.updates == 0
        {
            problems.push(format!("{} asked for player updates and the server said it sends them, but none came", b.name));
        }
    }
    // Looks go out about once a second: anyone in for 3 s should have had theirs through.
    for b in &bots {
        if b.stats.joined_at.is_some_and(|t| end.duration_since(t) >= Duration::from_secs(3)) && joined.len() > 1 && !sh.ped_looks_ok.contains(&b.idx) {
            problems.push(format!("{}'s looks (PedLooks) never reached another bot intact", b.name));
        }
    }
    let mut cars: Vec<(&u16, &usize)> = sh.car_origin.iter().collect();
    cars.sort();
    for (vid, &by) in cars {
        if joined.len() > 1 && elapsed >= Duration::from_secs(4) && !sh.veh_looks_ok.contains(vid) {
            problems.push(format!("the looks (VehLooks) of {}'s car {vid} never reached another bot intact", bots[by].name));
        }
        if joined.len() > 1 && elapsed >= Duration::from_secs(4) && !sh.veh_status_ok.contains(vid) {
            problems.push(format!("the status (VehStatus) of {}'s car {vid} never reached another bot with its state", bots[by].name));
        }
    }
    if cfg.traffic {
        traffic_problems(&bots, &sh, end, &mut problems);
    }
    if cfg.traffic && cfg.police {
        police_problems(&bots, end, &mut problems);
    }
    for (_, count, msg) in &sh.problems {
        problems.push(if *count > 1 { format!("{msg} (and {} more like it)", count - 1) } else { msg.clone() });
    }
    let passengers = bots.iter().filter(|b| b.ride_with.is_some()).count();
    let owners = drivers + passengers;
    if owners > 0 && sh.car_origin.len() < owners {
        problems.push(format!("only {} of {owners} bots with a car of their own got an id for it", sh.car_origin.len()));
    }
    for b in bots.iter().filter(|b| b.ride_with.is_some()) {
        if b.stats.player_id.is_some() && elapsed >= Duration::from_secs(4) && b.stats.ride_ticks == 0 {
            problems.push(format!("{} never got to ride along with its driver", b.name));
        }
    }
    if drivers > 0 && sh.driven_checks == 0 && joined.len() > 1 {
        warnings.push("no bot ever saw another one driving: nothing checked the controller of a driven car".into());
    }
    if drivers >= 2 && sh.handovers_done == 0 {
        warnings.push("no car changed hands: run longer (--seconds) to exercise hand-overs".into());
    }
    let snaps: u64 = bots.iter().map(|b| b.stats.snapshots).sum();
    let missed: i64 = bots.iter().map(|b| b.stats.missed).sum();
    if snaps > 0 {
        let share = missed as f64 / (snaps as f64 + missed as f64) * 100.0;
        if share > f64::from(cfg.loss_percent) * 2.0 + 5.0 {
            warnings.push(format!("{share:.0}% of snapshots never arrived, more than the {}% simulated loss explains", cfg.loss_percent));
        }
    }
    Report {
        elapsed,
        server: cfg.server,
        bots: reports,
        drivers,
        problems,
        warnings,
        driven_checks: sh.driven_checks,
        controller_checks: sh.controller_checks,
        handovers_done: sh.handovers_done,
        cars_registered: sh.car_origin.len(),
        passengers,
        ride_ticks: bots.iter().map(|b| b.stats.ride_ticks).sum(),
        traffic_lists: bots.iter().map(|b| b.traffic.lists).sum(),
        traffic_checked: bots.iter().map(|b| b.traffic.checked).sum(),
        traffic_kept: sh.traffic.kept_on_handover.iter().map(|&(_, k)| k).collect(),
        traffic_updates: bots.iter().map(|b| b.traffic.updates).sum(),
        traffic_parts: bots.iter().map(|b| b.traffic.parts).sum(),
        traffic_hits_sent: bots.iter().map(|b| b.traffic.hits_sent).sum(),
        traffic_hits_got: bots.iter().map(|b| b.traffic.hits_got).sum(),
        traffic_kills_seen: bots.iter().map(|b| b.traffic.kills_seen).sum(),
        police_reports: bots.iter().map(|b| b.police.reports).sum(),
        police_reports_as_follower: bots.iter().map(|b| b.police.reports_as_follower).sum(),
        police_sets: bots.iter().map(|b| b.police.sets).sum(),
        police_checked: bots.iter().map(|b| b.police.checked).sum(),
        police_hits_sent: bots.iter().map(|b| b.police.hits_sent).sum(),
        police_hits_got: bots.iter().map(|b| b.police.hits_got).sum(),
        police_kills_seen: bots.iter().map(|b| b.police.kills_seen).sum(),
    }
}

/// The police scenario's checks at the end of a run.
fn police_problems(bots: &[Bot], end: Instant, problems: &mut Vec<String>) {
    let Some(w) = bots.iter().find(|b| b.police.wanted) else {
        problems.push("police: no bot was wanted".into());
        return;
    };
    if w.police.reports < 20 {
        problems.push(format!("police: the wanted bot {} sent only {} dispatch sets", w.name, w.police.reports));
    }
    if w.police.reports_as_follower == 0 {
        problems.push(format!("police: the wanted bot {} never reported its units while following someone's traffic", w.name));
    }
    for b in bots.iter().filter(|b| !b.police.wanted) {
        let near = b.police.near_total(end);
        if b.police.old_build {
            continue;
        }
        if near >= 3.0 && (b.police.sets == 0 || b.police.checked == 0) {
            problems.push(format!("police: {} was near the wanted bot for {near:.1} s but got {} dispatch sets ({} units checked)", b.name, b.police.sets, b.police.checked));
        }
        if near >= 3.0 && b.police.looks_got.len() < 3 {
            problems.push(format!("police: {} got the looks of only {} of the wanted bot's 3 cars", b.name, b.police.looks_got.len()));
        }
        if b.police.sets as f64 > near * 10.6 + 5.0 {
            problems.push(format!("police: {} got {} dispatch sets in {near:.1} s: more than 10 a second", b.name, b.police.sets));
        }
        let follower = b.traffic.follower_secs + b.traffic.follower_since.map_or(0.0, |t| end.duration_since(t).as_secs_f64());
        if !b.traffic.round1 && follower >= 4.0 && b.traffic.looks_got.is_empty() {
            problems.push(format!("police: {} followed for {follower:.1} s but never got the look of a patrol car of the traffic", b.name));
        }
    }
    let sent: u64 = bots.iter().map(|b| b.police.hits_sent).sum();
    let got: u64 = bots.iter().map(|b| b.police.hits_got).sum();
    let back: u64 = bots.iter().map(|b| b.police.kills_seen).sum();
    if sent == 0 || got == 0 || back == 0 {
        problems.push(format!("police: officers shot {sent}, kills that reached the wanted bot {got}, came back dead {back}: a kill must make the round trip"));
    }
}

/// The traffic scenario's checks at the end of a run.
fn traffic_problems(bots: &[Bot], sh: &Shared, end: Instant, problems: &mut Vec<String>) {
    for b in bots {
        let secs = b.traffic.follower_secs + b.traffic.follower_since.map_or(0.0, |t| end.duration_since(t).as_secs_f64());
        if secs >= 2.0 && (b.traffic.lists == 0 || b.traffic.checked == 0) {
            problems.push(format!("{} followed for {secs:.1} s but got {} traffic lists ({} records checked)", b.name, b.traffic.lists, b.traffic.checked));
        }
        if b.traffic.lists as f64 > secs * 10.6 + 3.0 {
            problems.push(format!("{} got {} traffic lists or sets in {secs:.1} s as a follower: more than 10 a second", b.name, b.traffic.lists));
        }
        if b.traffic.updates as f64 > secs * 21.0 + 3.0 {
            problems.push(format!("{} got {} traffic updates in {secs:.1} s as a follower: more than 20 a second", b.name, b.traffic.updates));
        }
        if b.traffic.round1 && (b.traffic.updates > 0 || b.traffic.parts > 0 || b.traffic.hits_sent > 0) {
            problems.push(format!("{} plays a build before round 2 but got updates or parts of sets, or sent hits", b.name));
        }
        if !b.traffic.round1 && secs >= 4.0 && b.traffic.updates == 0 {
            problems.push(format!("{} followed for {secs:.1} s but got no traffic updates", b.name));
        }
    }
    let hits_sent: u64 = bots.iter().map(|b| b.traffic.hits_sent).sum();
    let hits_got: u64 = bots.iter().map(|b| b.traffic.hits_got).sum();
    let kills_seen: u64 = bots.iter().map(|b| b.traffic.kills_seen).sum();
    if hits_sent == 0 || hits_got == 0 || kills_seen == 0 {
        problems.push(format!("traffic: followers sent {hits_sent} kills, owners got {hits_got}, {kills_seen} came back dead: a kill must make the round trip"));
    }
    let Some(leaver) = sh.traffic.leaver else {
        problems.push("traffic: no bot owned a group at 40% of the run, so nobody walked away".into());
        return;
    };
    if sh.traffic.new_owner.is_none() {
        problems.push(format!("traffic: after {} (the owner) walked away, no other bot took over its group", bots[leaver].name));
    }
    if sh.traffic.kept_on_handover.is_empty() {
        problems.push("traffic: no follower got the new owner's traffic after the hand-over".into());
    }
    for &(pid, kept) in &sh.traffic.kept_on_handover {
        if kept < 0.5 {
            problems.push(format!("traffic: player {pid} kept only {:.0}% of its copies' ids when the new owner took over", kept * 100.0));
        }
    }
    if let Some(back) = sh.traffic.back_at
        && end.duration_since(back) >= Duration::from_secs(3)
        && bots[leaver].traffic.role.role != gottwoapples_coop_proto::RoleKind::Follower
    {
        problems.push(format!(
            "traffic: {} came back to the group but is {:?}, not a follower of the new owner",
            bots[leaver].name, bots[leaver].traffic.role.role
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problems(sh: &Shared) -> Vec<&str> {
        sh.problems.iter().map(|(k, _, _)| k.as_str()).collect()
    }

    #[test]
    fn an_empty_car_passed_back_and_forth_is_a_problem() {
        // Every few ticks the empty car 5 goes to the other player: caught.
        let mut sh = Shared::new(2);
        for (i, tick) in (100..200u32).step_by(5).enumerate() {
            let controller = if i % 2 == 0 { 1 } else { 2 };
            sh.on_car_in_tick(tick, 5, controller, false, "Bot1");
            // Other viewers of the same tick change nothing.
            sh.on_car_in_tick(tick, 5, controller, false, "Bot2");
        }
        assert_eq!(problems(&sh), ["empty-car-ping-pong"]);

        // A car handed from driver to driver (someone at the wheel each time), or an empty car
        // that changes hands now and then, is fine; so are late ticks.
        let mut sh = Shared::new(2);
        for (i, tick) in (100..400u32).step_by(5).enumerate() {
            sh.on_car_in_tick(tick, 6, if i % 2 == 0 { 1 } else { 2 }, true, "Bot1");
        }
        for (i, tick) in (100..2000u32).step_by(60).enumerate() {
            sh.on_car_in_tick(tick, 7, if i % 2 == 0 { 1 } else { 0 }, false, "Bot1");
            sh.on_car_in_tick(tick - 30, 7, 9, false, "Bot2");
        }
        assert!(problems(&sh).is_empty(), "{:?}", sh.problems);
    }
}
