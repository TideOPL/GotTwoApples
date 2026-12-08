//! Dedicated co-op server for Tide's Trainer.
//!
//! Players join it from the trainer's Online menu exactly as they would join a friend's lobby. The
//! server relays each player's position to everyone else, keeps the time of day and weather the same
//! for everyone (see [`WorldMode`]), and takes console commands (`help`).
//!
//! [`Server`] is the logic with no sockets, so it can be tested; [`run`] wires it to UDP.

pub mod config;

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

pub use config::{Config, WorldMode};
use tides_coop_proto::{
    COOP_PACKET_SIZE, CoopPacket, DisconnectReason, FLAG_IS_HOST, FLAG_SERVER, FLAG_SYNC_WORLD, PKT_BYE,
    PKT_HELLO, PKT_STATE, SERVER_PEER_ID, ServerInfo, server_bye, server_state,
};

/// A player silent this long is dropped.
pub const PLAYER_TIMEOUT: Duration = Duration::from_secs(10);
/// How often each player gets the server's name, player count, clock and weather.
pub const INFO_INTERVAL: Duration = Duration::from_millis(250);

pub type Datagram = (SocketAddr, Vec<u8>);

#[derive(Clone, Debug)]
pub struct Player {
    pub id: u32,
    pub name: String,
    pub addr: SocketAddr,
    pub joined: Instant,
    pub last_rx: Instant,
    pub last_state: Option<CoopPacket>,
    pub packets: u64,
}

impl Player {
    pub fn clock(&self) -> Option<(u8, u8)> {
        self.last_state.as_ref().map(|s| (s.hour, s.minute))
    }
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
    pub bans: HashSet<IpAddr>,
    /// The player who sets time and weather in [`WorldMode::Lead`] (None = the first to join).
    pub lead: Option<u32>,
    /// Minutes since midnight for [`WorldMode::Fixed`].
    pub clock_min: f64,
    pub started: Instant,
    last_tick: Instant,
    last_info: Option<Instant>,
    seq: u16,
    /// Lines for the console (joins, leaves).
    pub log: Vec<String>,
}

fn clean_name(s: &str) -> String {
    let n: String = s.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(12).collect();
    if n.trim().is_empty() { "Player".to_owned() } else { n.trim().to_owned() }
}

impl Server {
    pub fn new(cfg: Config, now: Instant) -> Self {
        let clock_min = f64::from(cfg.time.0) * 60.0 + f64::from(cfg.time.1);
        Self {
            cfg,
            players: Vec::new(),
            bans: HashSet::new(),
            lead: None,
            clock_min,
            started: now,
            last_tick: now,
            last_info: None,
            seq: 0,
            log: Vec::new(),
        }
    }

    fn info(&self) -> ServerInfo {
        ServerInfo { players: self.players.len() as u8, max_players: self.cfg.max_players }
    }

    /// The lead player: the one picked with `lead`, else whoever joined first.
    pub fn lead_player(&self) -> Option<&Player> {
        self.lead
            .and_then(|id| self.players.iter().find(|p| p.id == id))
            .or_else(|| self.players.iter().min_by_key(|p| p.joined))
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
                let lead = self.lead_player()?;
                let s = lead.last_state.as_ref()?;
                Some(((s.hour, s.minute), s.weather_id))
            }
        }
    }

    fn info_packet_for(&mut self, player_id: u32) -> Vec<u8> {
        self.seq = self.seq.wrapping_add(1);
        let lead_id = self.lead_player().map(|p| p.id);
        let world = self.world();
        // The lead player is the source of the world in lead mode: never set their own game back.
        let sync = world.is_some() && !(self.cfg.world == WorldMode::Lead && lead_id == Some(player_id));
        let ((h, m), w) = world.unwrap_or(((12, 0), -1));
        server_state(&self.cfg.name, self.info(), sync, h, m, w, self.seq).encode()
    }

    fn remove_player(&mut self, idx: usize, why: &str) -> Vec<Datagram> {
        let p = self.players.remove(idx);
        if self.lead == Some(p.id) {
            self.lead = None;
        }
        self.log.push(format!("{} left ({why}). {} playing.", p.name, self.players.len()));
        let bye = CoopPacket { kind: PKT_BYE, peer_id: p.id, name: p.name, ..CoopPacket::default() }.encode();
        self.players.iter().map(|o| (o.addr, bye.clone())).collect()
    }

    /// Handles one datagram from `src`; returns what to send.
    pub fn on_datagram(&mut self, src: SocketAddr, buf: &[u8], now: Instant) -> Vec<Datagram> {
        let Some(mut pkt) = CoopPacket::decode(buf) else { return Vec::new() };
        if pkt.peer_id == 0 || pkt.peer_id == SERVER_PEER_ID || (pkt.flags & FLAG_SERVER) != 0 {
            return Vec::new();
        }
        if self.bans.contains(&src.ip()) {
            return if pkt.kind == PKT_BYE {
                Vec::new()
            } else {
                vec![(src, server_bye(&self.cfg.name, DisconnectReason::Banned).encode())]
            };
        }
        let known = self.players.iter().position(|p| p.id == pkt.peer_id);
        if pkt.kind == PKT_BYE {
            return match known {
                Some(i) if self.players[i].addr == src => self.remove_player(i, "quit"),
                _ => Vec::new(),
            };
        }
        let mut out = Vec::new();
        let idx = match known {
            Some(i) => {
                let p = &mut self.players[i];
                if p.addr != src {
                    // Same id from somewhere else: ignore it while the real player is still talking.
                    if now.duration_since(p.last_rx) < Duration::from_secs(3) {
                        return Vec::new();
                    }
                    p.addr = src;
                }
                i
            }
            None => {
                // A player who rejoined from the same address with a new id replaces their old self.
                if let Some(old) = self.players.iter().position(|p| p.addr == src) {
                    out.extend(self.remove_player(old, "rejoined"));
                }
                if self.players.len() >= usize::from(self.cfg.max_players) {
                    out.push((src, server_bye(&self.cfg.name, DisconnectReason::ServerFull).encode()));
                    return out;
                }
                self.players.push(Player {
                    id: pkt.peer_id,
                    name: clean_name(&pkt.name),
                    addr: src,
                    joined: now,
                    last_rx: now,
                    last_state: None,
                    packets: 0,
                });
                let name = clean_name(&pkt.name);
                self.log.push(format!("{name} joined from {src}. {} playing.", self.players.len()));
                let id = pkt.peer_id;
                out.push((src, self.info_packet_for(id)));
                self.players.len() - 1
            }
        };
        let p = &mut self.players[idx];
        p.last_rx = now;
        p.packets += 1;
        p.name = clean_name(&pkt.name);
        if pkt.kind == PKT_STATE {
            // Players never get to act as the host for the others.
            pkt.flags &= !(FLAG_IS_HOST | FLAG_SYNC_WORLD | FLAG_SERVER);
            pkt.name = p.name.clone();
            p.last_state = Some(pkt.clone());
            let id = p.id;
            let bytes = pkt.encode();
            out.extend(self.players.iter().filter(|o| o.id != id).map(|o| (o.addr, bytes.clone())));
        } else if pkt.kind == PKT_HELLO {
            // Nothing to relay: the player shows up for others with their first STATE.
        }
        out
    }

    /// Call often (every 50 ms or so): drops silent players, runs the clock, and sends each player
    /// the server's info.
    pub fn tick(&mut self, now: Instant) -> Vec<Datagram> {
        let dt = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;
        if self.cfg.world == WorldMode::Fixed && self.cfg.minute_secs > 0.0 {
            self.clock_min = (self.clock_min + dt / f64::from(self.cfg.minute_secs)).rem_euclid(1440.0);
        }
        let mut out = Vec::new();
        while let Some(i) = self.players.iter().position(|p| now.duration_since(p.last_rx) > PLAYER_TIMEOUT) {
            out.extend(self.remove_player(i, "timed out"));
        }
        if self.last_info.is_none_or(|t| now.duration_since(t) >= INFO_INTERVAL) {
            self.last_info = Some(now);
            let targets: Vec<(u32, SocketAddr)> = self.players.iter().map(|p| (p.id, p.addr)).collect();
            for (id, addr) in targets {
                out.push((addr, self.info_packet_for(id)));
            }
        }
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
        let hits: Vec<usize> = (0..self.players.len())
            .filter(|&i| self.players[i].name.to_ascii_lowercase().starts_with(&w))
            .collect();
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
                    "kick <who>           disconnect a player (they can rejoin)",
                    "ban <who>            disconnect a player and block their IP until the server restarts",
                    "unban all            clear the ban list",
                    "lead <who>           this player's time and weather are used for everyone",
                    "world lead|fixed|off who sets the time and weather",
                    "time HH:MM           set the clock (switches to world fixed)",
                    "timespeed <secs>     real seconds per game minute; 0 stops the clock",
                    "weather <n>|off      weather number for everyone (switches to world fixed)",
                    "status               server name, port, players, world",
                    "stop                 tell everyone and shut down",
                    "<who> is the player's number from `players` or the start of their name.",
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
                        "{:>2}. {:<12} {:<28} on {mins} min{}",
                        i + 1,
                        p.name,
                        p.addr.to_string(),
                        if Some(p.id) == lead && self.cfg.world == WorldMode::Lead { "  (lead)" } else { "" }
                    ));
                }
            }
            "kick" | "ban" => match self.find(arg) {
                Ok(i) => {
                    let ban = cmd.eq_ignore_ascii_case("ban");
                    let p = self.players[i].clone();
                    let reason = if ban { DisconnectReason::Banned } else { DisconnectReason::Kicked };
                    r.send.push((p.addr, server_bye(&self.cfg.name, reason).encode()));
                    if ban {
                        self.bans.insert(p.addr.ip());
                    }
                    r.send.extend(self.remove_player(i, if ban { "banned" } else { "kicked" }));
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
                    if m == WorldMode::Fixed && self.cfg.world == WorldMode::Lead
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
                say(&mut r, format!("{}: {}/{} players, up {} min, port {}", self.cfg.name, self.players.len(), self.cfg.max_players, now.duration_since(self.started).as_secs() / 60, self.cfg.port));
                say(&mut r, format!("World: {}", self.fmt_world()));
            }
            "stop" | "quit" | "exit" => {
                let bye = server_bye(&self.cfg.name, DisconnectReason::ServerStopped).encode();
                r.send.extend(self.players.iter().map(|p| (p.addr, bye.clone())));
                self.players.clear();
                r.quit = true;
                say(&mut r, "Server stopped.".into());
            }
            other => say(&mut r, format!("Unknown command: {other} (type help)")),
        }
        r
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

/// Runs the server until `stop` is set or a `stop` command arrives. Console lines go in through
/// `commands`; joins, leaves and command output come out through `events`.
pub fn run(cfg: Config, commands: Receiver<String>, events: Sender<Event>, stop: Arc<AtomicBool>) -> std::io::Result<()> {
    let (socks, port) = Sockets::bind(cfg.port)?;
    let _ = events.send(Event::Ready { port, v4: socks.v4.is_some(), v6: socks.v6.is_some() });
    let socks = Arc::new(socks);
    let (pkt_tx, pkt_rx) = mpsc::channel::<(SocketAddr, Vec<u8>)>();
    let mut readers = Vec::new();
    for s in [socks.v4.as_ref(), socks.v6.as_ref()].into_iter().flatten() {
        let s = s.try_clone()?;
        let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
        let tx = pkt_tx.clone();
        let stop = stop.clone();
        readers.push(std::thread::spawn(move || {
            let mut buf = [0u8; tides_coop_proto::COOP_MAX_PACKET];
            while !stop.load(Ordering::Relaxed) {
                match s.recv_from(&mut buf) {
                    Ok((n, src)) if n >= COOP_PACKET_SIZE => {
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

    let mut server = Server::new(cfg.clone(), Instant::now());
    server.cfg.port = port;
    let mut last_tick = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        match pkt_rx.recv_timeout(Duration::from_millis(50)) {
            Ok((src, bytes)) => {
                for d in server.on_datagram(src, &bytes, Instant::now()) {
                    socks.send(&d);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        while let Ok(line) = commands.try_recv() {
            let r = server.command(&line, Instant::now());
            for d in &r.send {
                socks.send(d);
            }
            for l in r.output {
                let _ = events.send(Event::Line(l));
            }
            if r.quit {
                stop.store(true, Ordering::Relaxed);
            }
        }
        let now = Instant::now();
        if now.duration_since(last_tick) >= Duration::from_millis(50) {
            last_tick = now;
            for d in server.tick(now) {
                socks.send(&d);
            }
        }
        for l in server.log.drain(..) {
            let _ = events.send(Event::Line(l));
        }
    }
    stop.store(true, Ordering::Relaxed);
    for r in readers {
        let _ = r.join();
    }
    let _ = events.send(Event::Stopped);
    Ok(())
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
    use tides_coop_proto::{FLAG_IN_VEHICLE, clock_gap_minutes};

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([10, 0, 0, n], 5000))
    }

    fn state(id: u32, name: &str, hour: u8, minute: u8, weather: i32) -> Vec<u8> {
        CoopPacket { kind: PKT_STATE, flags: FLAG_IN_VEHICLE, peer_id: id, name: name.into(), pos: [1.0, 2.0, 3.0], hour, minute, weather_id: weather, ..CoopPacket::default() }
            .encode()
            .to_vec()
    }

    fn decode_to(out: &[Datagram], to: SocketAddr) -> Vec<CoopPacket> {
        out.iter().filter(|(a, _)| *a == to).filter_map(|(_, b)| CoopPacket::decode(b)).collect()
    }

    #[test]
    fn relays_state_to_the_others_only() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        s.on_datagram(addr(1), &state(11, "Ann", 9, 0, 2), t);
        s.on_datagram(addr(2), &state(22, "Bob", 20, 0, 5), t);
        assert_eq!(s.players.len(), 2);
        let out = s.on_datagram(addr(1), &state(11, "Ann", 9, 1, 2), t);
        let to_bob = decode_to(&out, addr(2));
        assert_eq!(to_bob.len(), 1);
        assert_eq!(to_bob[0].peer_id, 11);
        assert_eq!(to_bob[0].flags & (FLAG_IS_HOST | FLAG_SERVER), 0);
        assert!(decode_to(&out, addr(1)).is_empty(), "never echoed back");
    }

    #[test]
    fn lead_world_goes_to_others_but_never_back_to_the_lead() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        s.on_datagram(addr(1), &state(11, "Ann", 9, 30, 2), t);
        s.on_datagram(addr(2), &state(22, "Bob", 20, 0, 5), t);
        let out = s.tick(t + Duration::from_secs(1));
        let ann = &decode_to(&out, addr(1))[0];
        let bob = &decode_to(&out, addr(2))[0];
        assert_ne!(ann.flags & FLAG_SERVER, 0);
        assert_eq!(ann.flags & FLAG_SYNC_WORLD, 0, "lead is not set back");
        assert_ne!(bob.flags & FLAG_SYNC_WORLD, 0);
        assert_eq!((bob.hour, bob.minute, bob.weather_id), (9, 30, 2));
        assert_eq!(ServerInfo::unpack(bob.weapon_hash), ServerInfo { players: 2, max_players: 8 });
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
        assert!(clock_gap_minutes(s.world().unwrap().0, (0, 0)) <= 1);
    }

    #[test]
    fn full_server_turns_people_away() {
        let t = Instant::now();
        let mut s = Server::new(Config { max_players: 1, ..Config::default() }, t);
        s.on_datagram(addr(1), &state(11, "Ann", 9, 0, 2), t);
        let out = s.on_datagram(addr(2), &state(22, "Bob", 9, 0, 2), t);
        let bye = &decode_to(&out, addr(2))[0];
        assert_eq!(bye.kind, PKT_BYE);
        assert_eq!(DisconnectReason::from_u32(bye.weapon_hash), Some(DisconnectReason::ServerFull));
        assert_eq!(s.players.len(), 1);
    }

    #[test]
    fn kick_ban_quit_and_timeout() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        s.on_datagram(addr(1), &state(11, "Ann", 9, 0, 2), t);
        s.on_datagram(addr(2), &state(22, "Bob", 9, 0, 2), t);
        s.on_datagram(addr(3), &state(33, "Bobby", 9, 0, 2), t);
        assert!(s.command("kick bob", t).output[0].contains("more than one"));
        let r = s.command("ban 3", t);
        assert_eq!(DisconnectReason::from_u32(decode_to(&r.send, addr(3))[0].weapon_hash), Some(DisconnectReason::Banned));
        assert_eq!(decode_to(&r.send, addr(1))[0].kind, PKT_BYE, "others told so the ped goes away");
        let back = s.on_datagram(addr(3), &state(34, "Bobby", 9, 0, 2), t);
        assert_eq!(decode_to(&back, addr(3))[0].kind, PKT_BYE);
        assert_eq!(s.players.len(), 2);
        let bye = CoopPacket { kind: PKT_BYE, peer_id: 22, ..CoopPacket::default() }.encode();
        s.on_datagram(addr(2), &bye, t);
        assert_eq!(s.players.len(), 1);
        s.tick(t + PLAYER_TIMEOUT + Duration::from_secs(1));
        assert!(s.players.is_empty());
    }

    #[test]
    fn rejoin_with_new_id_replaces_the_old_one_and_spoofs_are_ignored() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        s.on_datagram(addr(1), &state(11, "Ann", 9, 0, 2), t);
        s.on_datagram(addr(1), &state(12, "Ann", 9, 0, 2), t);
        assert_eq!(s.players.len(), 1);
        assert_eq!(s.players[0].id, 12);
        assert!(s.on_datagram(addr(9), &state(12, "Evil", 9, 0, 2), t).is_empty());
        assert_eq!(s.players[0].addr, addr(1));
    }

    #[test]
    fn stop_says_goodbye() {
        let t = Instant::now();
        let mut s = Server::new(Config::default(), t);
        s.on_datagram(addr(1), &state(11, "Ann", 9, 0, 2), t);
        let r = s.command("stop", t);
        assert!(r.quit);
        assert_eq!(DisconnectReason::from_u32(decode_to(&r.send, addr(1))[0].weapon_hash), Some(DisconnectReason::ServerStopped));
    }
}
