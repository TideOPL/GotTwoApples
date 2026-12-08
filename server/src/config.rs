//! `tides-server.ini`: written with comments on the first run, read at every start.

use std::path::{Path, PathBuf};

use tides_coop_proto::{DEFAULT_COOP_PORT, DEFAULT_STREAM_RADIUS, MAX_COOP_PEERS};

/// Who decides the time of day and the weather for everyone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldMode {
    /// The lead player's game (the first to join, or the one picked with `lead`).
    Lead,
    /// The server's own clock and weather (`time`, `timespeed`, `weather`).
    Fixed,
    /// Nobody: each player keeps their own.
    Off,
}

impl WorldMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lead" => Some(Self::Lead),
            "fixed" | "server" => Some(Self::Fixed),
            "off" | "none" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Lead => "lead",
            Self::Fixed => "fixed",
            Self::Off => "off",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Shown to players in the trainer (12 characters fit).
    pub name: String,
    pub port: u16,
    pub max_players: u8,
    pub world: WorldMode,
    /// Starting time of day for `world = fixed`.
    pub time: (u8, u8),
    /// Real seconds per game minute for `world = fixed`; 0 stops the clock.
    pub minute_secs: f32,
    /// Weather number for `world = fixed`; -1 leaves each player's weather alone.
    pub weather: i32,
    /// Players and cars farther than this (m) from a player are not sent to them.
    pub stream_radius: u16,
    /// Ask the router to open `port` (UPnP) while the server runs, and find the address friends
    /// join at (`[network] upnp`).
    pub upnp: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: "Tide's Server".to_owned(),
            port: DEFAULT_COOP_PORT,
            max_players: MAX_COOP_PEERS as u8,
            world: WorldMode::Lead,
            time: (12, 0),
            minute_secs: 2.0,
            weather: -1,
            stream_radius: DEFAULT_STREAM_RADIUS,
            upnp: true,
        }
    }
}

pub const DEFAULT_INI: &str = "\
; Tide's Trainer dedicated server settings. Read each time the server starts.

; Name players see in the trainer's Online menu (the first 12 characters).
name = Tide's Server

; UDP port. Friends join <your address>:<port>. The server asks your router to open it (see
; upnp below); if the router won't, forward this UDP port on your router to this PC for friends
; outside your home network.
port = 7788

; Most players at once (1 to 8).
max_players = 8

; Who sets the time of day and weather for everyone:
;   lead  = the first player to join (change it with the `lead` command)
;   fixed = this server, using time / minute_secs / weather below
;   off   = nobody: each player keeps their own
world = lead

; For world = fixed: starting time (HH:MM), real seconds per game minute (0 = time stands
; still), and weather number (off = leave everyone's weather alone).
time = 12:00
minute_secs = 2
weather = off

; Players and cars farther than this many metres from a player are not sent to them (50 to
; 10000). Bigger means more traffic.
stream_radius = 500

[network]
; Open the port on your router automatically (UPnP) while the server runs, and close it when it
; stops. The console then says the address friends join at (also the `status` command).
; false = you forward the port yourself.
upnp = true
";

pub fn parse_time(s: &str) -> Option<(u8, u8)> {
    let (h, m) = s.trim().split_once(':')?;
    let h: u8 = h.trim().parse().ok()?;
    let m: u8 = m.trim().parse().ok()?;
    (h < 24 && m < 60).then_some((h, m))
}

pub fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

pub fn parse_weather(s: &str) -> Option<i32> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("off") || s == "-1" {
        return Some(-1);
    }
    s.parse::<i32>().ok().filter(|v| (0..1000).contains(v))
}

impl Config {
    /// Applies `key = value` lines; returns a message for each line that was not understood.
    pub fn apply_ini(&mut self, text: &str) -> Vec<String> {
        let mut problems = Vec::new();
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split(';').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            // Sections only group the settings: every key has one meaning wherever it is.
            if line.starts_with('[') && line.ends_with(']') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                problems.push(format!("line {}: expected key = value", n + 1));
                continue;
            };
            if let Err(e) = self.set(k.trim(), v.trim()) {
                problems.push(format!("line {}: {e}", n + 1));
            }
        }
        problems
    }

    pub fn set(&mut self, key: &str, v: &str) -> Result<(), String> {
        match key.to_ascii_lowercase().as_str() {
            "name" => {
                let n: String = v.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').collect();
                if n.trim().is_empty() {
                    return Err("name is empty".into());
                }
                self.name = n.trim().to_owned();
            }
            "port" => self.port = v.parse().map_err(|_| format!("port: not a number: {v}"))?,
            "max_players" => {
                let n: u8 = v.parse().map_err(|_| format!("max_players: not a number: {v}"))?;
                self.max_players = n.clamp(1, MAX_COOP_PEERS as u8);
            }
            "world" => self.world = WorldMode::parse(v).ok_or(format!("world: lead, fixed or off, not {v}"))?,
            "time" => self.time = parse_time(v).ok_or(format!("time: HH:MM, not {v}"))?,
            "minute_secs" => {
                let f: f32 = v.parse().map_err(|_| format!("minute_secs: not a number: {v}"))?;
                if !(0.0..=3600.0).contains(&f) {
                    return Err("minute_secs: 0 to 3600".into());
                }
                self.minute_secs = f;
            }
            "weather" => self.weather = parse_weather(v).ok_or(format!("weather: a number or off, not {v}"))?,
            "stream_radius" => {
                let r: u16 = v.parse().map_err(|_| format!("stream_radius: not a number: {v}"))?;
                if !(50..=10_000).contains(&r) {
                    return Err("stream_radius: 50 to 10000".into());
                }
                self.stream_radius = r;
            }
            "upnp" => self.upnp = parse_bool(v).ok_or(format!("upnp: true or false, not {v}"))?,
            other => return Err(format!("unknown setting: {other}")),
        }
        Ok(())
    }

    /// Reads `path`, writing the default file there first if it is missing.
    pub fn load_or_create(path: &Path) -> (Self, Vec<String>) {
        let mut cfg = Self::default();
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => {
                let _ = std::fs::write(path, DEFAULT_INI);
                DEFAULT_INI.to_owned()
            }
        };
        let problems = cfg.apply_ini(&text);
        (cfg, problems)
    }
}

/// `tides-server.ini` next to the program.
pub fn default_ini_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
        .join("tides-server.ini")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ini_gives_default_config() {
        let mut c = Config::default();
        assert!(c.apply_ini(DEFAULT_INI).is_empty());
        assert_eq!(c, Config::default());
    }

    #[test]
    fn reads_values_and_reports_bad_lines() {
        let mut c = Config::default();
        let p = c.apply_ini("name = Night Crew\nworld = fixed\ntime = 23:15\nweather = 4\nmax_players = 40\nbogus = 1\nport = x\nstream_radius = 300\nstream_radius = 5");
        assert_eq!(c.stream_radius, 300);
        assert_eq!(c.name, "Night Crew");
        assert_eq!(c.world, WorldMode::Fixed);
        assert_eq!(c.time, (23, 15));
        assert_eq!(c.weather, 4);
        assert_eq!(c.max_players, 8);
        assert_eq!(p.len(), 3, "{p:?}");
    }

    #[test]
    fn upnp_is_on_by_default_and_read_from_the_network_section() {
        assert!(Config::default().upnp);
        assert!(DEFAULT_INI.contains("[network]
") && DEFAULT_INI.contains("upnp = true"));
        let mut c = Config::default();
        assert!(c.apply_ini("port = 7790

[network]
upnp = false ; forward it myself
").is_empty());
        assert_eq!((c.port, c.upnp), (7790, false));
        assert_eq!(c.apply_ini("[network]
upnp = maybe").len(), 1);
        assert!(!c.upnp, "a bad value leaves the setting alone");
        assert!(c.apply_ini("upnp = yes").is_empty());
        assert!(c.upnp);
    }
}
