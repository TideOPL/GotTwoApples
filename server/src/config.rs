// SPDX-License-Identifier: GPL-3.0-or-later
//! `gottwoapples-server.ini`: written with comments on the first run, read at every start.
//! Falls back to a legacy `tides-server.ini` beside it if the new file is missing.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use gottwoapples_coop_proto::{DEFAULT_COOP_PORT, DEFAULT_PLAYER_RATE, DEFAULT_STREAM_RADIUS, MAX_COOP_PEERS, MAX_PLAYER_RATE};

/// Default server settings file name.
pub const CONFIG_FILE_NAME: &str = "gottwoapples-server.ini";
/// Legacy server settings file name (pre-rename); read if [`CONFIG_FILE_NAME`] is missing.
pub const LEGACY_CONFIG_FILE_NAME: &str = "tides-server.ini";

/// The fewest player states a second `player_rate` may ask for.
pub const MIN_PLAYER_RATE: u8 = 10;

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
    /// join at (`[network] upnp`). Automatically skipped when `tunnel = true`.
    pub upnp: bool,
    /// Expose the server through a bundled Cloudflare Tunnel (`cloudflared`) so friends join via
    /// a `https://<random>.trycloudflare.com` link without revealing the host's public IP or
    /// forwarding router ports (`[network] tunnel`).
    pub tunnel: bool,
    /// Optional Named Cloudflare Tunnel token (`cloudflared tunnel run --token ...`). Leave empty
    /// to use a zero-account Quick Tunnel (`trycloudflare.com`).
    pub tunnel_token: String,
    /// Optional custom URL to display when using a Named Cloudflare Tunnel token.
    pub tunnel_url: String,
    /// Runtime override for the `cloudflared` executable path (not written to the ini).
    pub cloudflared_path: Option<PathBuf>,
    /// Optional path where the server writes its active tunnel URL while running (removed on stop).
    pub tunnel_url_file: Option<PathBuf>,
    /// Shared traffic (`[traffic]`): cars and people an owner shares with each follower (nearest
    /// to them first), whole sets and updates of the near cars a second, and the most KB a second
    /// one follower is sent (updates are left out first). Builds before round 2 get 16 + 12 at
    /// 10 a second whatever these say.
    pub traffic_cars: u16,
    pub traffic_peds: u16,
    pub traffic_hz: u32,
    pub traffic_update_hz: u32,
    pub traffic_kbps: u32,
    /// How long (ms) an entity that dropped out of an owner's set keeps its server id in case it
    /// returns shortly after (`[traffic] traffic_grace_ms`).
    pub traffic_grace_ms: u32,
    /// Players' movement (`[players]`): pass each player's state on to the players near them the
    /// moment it arrives (builds that ask for it; older ones get it in the 20 Hz snapshots), and
    /// how many states a second each trainer is asked to send (10 to 60).
    pub player_updates: bool,
    pub player_rate: u8,
    /// Pass each player's kill / wreck events (with a position) on to the players near them, so
    /// a person shot dead in one game dies in the others too when traffic is not shared between
    /// them (`[players] life_events`).
    pub life_events: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: "GotTwoApples Server".to_owned(),
            port: DEFAULT_COOP_PORT,
            max_players: MAX_COOP_PEERS as u8,
            world: WorldMode::Lead,
            time: (12, 0),
            minute_secs: 2.0,
            weather: -1,
            stream_radius: DEFAULT_STREAM_RADIUS,
            upnp: true,
            tunnel: true,
            tunnel_token: String::new(),
            tunnel_url: String::new(),
            cloudflared_path: None,
            tunnel_url_file: None,
            traffic_cars: 48,
            traffic_peds: 24,
            traffic_hz: 10,
            traffic_update_hz: 20,
            traffic_kbps: 80,
            traffic_grace_ms: crate::traffic::DEFAULT_ID_GRACE_MS,
            player_updates: true,
            player_rate: DEFAULT_PLAYER_RATE,
            life_events: true,
        }
    }
}

pub const DEFAULT_INI: &str = "\
; GotTwoApples dedicated server settings. Read each time the server starts.

; Name players see in the trainer's Online menu (up to 32 bytes).
name = GotTwoApples Server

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
; Host through a bundled Cloudflare Tunnel (cloudflared) so friends join a trycloudflare.com link
; instead of your public IP address (no router port forwarding or UPnP required).
; false = direct UDP hosting (uses UPnP below or manual port forwarding).
tunnel = true
; Optional: use your own permanent Cloudflare Tunnel (from Zero Trust dashboard) instead of a
; random Quick Tunnel. Leave both blank for free zero-account Quick Tunnels.
; tunnel_token =
; tunnel_url = https://coop.example.com
; Open the UDP port on your router automatically (UPnP) when tunnel = false.
; false = you forward the port yourself.
upnp = true

[traffic]
; Shared traffic: players near each other see the same cars and people (the trainer's
; Share Traffic). The first player in an area shares its traffic with the others.
; Most cars (up to 64) and people (up to 48) each player is shown, nearest first.
traffic_cars = 48
traffic_peds = 24
; Whole lists a second (1 to 20), and updates of the cars near each player a second (1 to 20).
traffic_hz = 10
traffic_update_hz = 20
; Most KB a second one player is sent for traffic (4 to 1000); updates are left out first.
traffic_kbps = 80
; How long (ms, 0 to 15000) a car or person that dropped out of an owner's list keeps its id in
; case it comes back right away (avoids pop-out / pop-in at the edge of the caps).
traffic_grace_ms = 4000

[players]
; Players' own movement. Each trainer sends where its player is this many times a second
; (10 to 60), and the server passes it on to the players near them the moment it arrives, so
; friends are drawn where they are now. More is smoother and costs more upload: about 4 KB a
; second for each pair of players at 30. Cars and traffic stay at 20 a second.
player_rate = 30
; false = player states only go out with everything else, 20 times a second (as before).
player_updates = true
; Kills and wrecks a player does are passed on (with where and which model) to the players within
; 300 m, whose games then kill or wreck their own nearest one of that model, when traffic is not
; shared between them. false = not passed on.
life_events = true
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
            "tunnel" => self.tunnel = parse_bool(v).ok_or(format!("tunnel: true or false, not {v}"))?,
            "tunnel_token" => self.tunnel_token = v.trim().to_owned(),
            "tunnel_url" => self.tunnel_url = v.trim().to_owned(),
            "player_updates" => self.player_updates = parse_bool(v).ok_or(format!("player_updates: true or false, not {v}"))?,
            "life_events" => self.life_events = parse_bool(v).ok_or(format!("life_events: true or false, not {v}"))?,
            "player_rate" => {
                let n: u8 = v.parse().map_err(|_| format!("player_rate: not a number: {v}"))?;
                if !(MIN_PLAYER_RATE..=MAX_PLAYER_RATE).contains(&n) {
                    return Err(format!("player_rate: {MIN_PLAYER_RATE} to {MAX_PLAYER_RATE}"));
                }
                self.player_rate = n;
            }
            "traffic_cars" | "traffic_peds" | "traffic_hz" | "traffic_update_hz" | "traffic_kbps" | "traffic_grace_ms" => {
                let key = key.to_ascii_lowercase();
                let n: u32 = v.parse().map_err(|_| format!("{key}: not a number: {v}"))?;
                let (lo, hi) = match key.as_str() {
                    "traffic_cars" => (0, 64),
                    "traffic_peds" => (0, 48),
                    "traffic_hz" | "traffic_update_hz" => (1, 20),
                    "traffic_grace_ms" => (0, 15_000),
                    _ => (4, 1000),
                };
                if !(lo..=hi).contains(&n) {
                    return Err(format!("{key}: {lo} to {hi}"));
                }
                match key.as_str() {
                    "traffic_cars" => self.traffic_cars = n as u16,
                    "traffic_peds" => self.traffic_peds = n as u16,
                    "traffic_hz" => self.traffic_hz = n,
                    "traffic_update_hz" => self.traffic_update_hz = n,
                    "traffic_grace_ms" => self.traffic_grace_ms = n,
                    _ => self.traffic_kbps = n,
                }
            }
            other => return Err(format!("unknown setting: {other}")),
        }
        Ok(())
    }

    /// Reads `path`, falling back to a legacy `tides-server.ini` beside it if `path` is missing;
    /// writes the default file at `path` if neither exists.
    pub fn load_or_create(path: &Path) -> (Self, Vec<String>) {
        let (cfg, _, _, problems) = Self::load_or_create_with_legacy(path);
        (cfg, problems)
    }

    /// Like [`Self::load_or_create`], and also returns the path actually read and whether it was
    /// the legacy `tides-server.ini` fallback.
    pub fn load_or_create_with_legacy(path: &Path) -> (Self, PathBuf, bool, Vec<String>) {
        let mut cfg = Self::default();
        if let Ok(t) = std::fs::read_to_string(path) {
            let problems = cfg.apply_ini(&t);
            return (cfg, path.to_path_buf(), false, problems);
        }
        if path.file_name() == Some(OsStr::new(CONFIG_FILE_NAME)) {
            let legacy = path.with_file_name(LEGACY_CONFIG_FILE_NAME);
            if let Ok(t) = std::fs::read_to_string(&legacy) {
                let problems = cfg.apply_ini(&t);
                return (cfg, legacy, true, problems);
            }
        }
        let _ = std::fs::write(path, DEFAULT_INI);
        let problems = cfg.apply_ini(DEFAULT_INI);
        (cfg, path.to_path_buf(), false, problems)
    }
}

/// `gottwoapples-server.ini` next to the program.
pub fn default_ini_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
        .join(CONFIG_FILE_NAME)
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

    #[test]
    fn tunnel_is_on_by_default_and_read_from_the_network_section() {
        assert!(Config::default().tunnel);
        assert!(DEFAULT_INI.contains("tunnel = true"));
        let mut c = Config::default();
        assert!(c.apply_ini("[network]\ntunnel = false\ntunnel_token = tok123\ntunnel_url = https://coop.example.com\n").is_empty());
        assert!(!c.tunnel);
        assert_eq!(c.tunnel_token, "tok123");
        assert_eq!(c.tunnel_url, "https://coop.example.com");
        assert_eq!(c.apply_ini("tunnel = maybe").len(), 1);
        assert!(!c.tunnel, "a bad value leaves the setting alone");
        assert!(c.apply_ini("tunnel = yes").is_empty());
        assert!(c.tunnel);
    }

    #[test]
    fn player_update_settings_are_read_and_checked() {
        let d = Config::default();
        assert_eq!((d.player_updates, d.player_rate), (true, 30));
        assert!(DEFAULT_INI.contains("[players]") && DEFAULT_INI.contains("player_rate = 30") && DEFAULT_INI.contains("player_updates = true"));
        let mut c = Config::default();
        assert!(c.apply_ini("[players]\nplayer_rate = 60\nplayer_updates = off").is_empty());
        assert_eq!((c.player_updates, c.player_rate), (false, 60));
        let p = c.apply_ini("player_rate = 9\nplayer_rate = 61\nplayer_rate = fast\nplayer_updates = maybe");
        assert_eq!(p.len(), 4, "{p:?}");
        assert_eq!((c.player_updates, c.player_rate), (false, 60), "bad values leave the settings alone");
    }

    #[test]
    fn life_events_are_on_by_default_and_can_be_turned_off() {
        assert!(Config::default().life_events);
        assert!(DEFAULT_INI.contains("life_events = true"));
        let mut c = Config::default();
        assert!(c.apply_ini("[players]
life_events = false").is_empty());
        assert!(!c.life_events);
        assert_eq!(c.apply_ini("life_events = sometimes").len(), 1);
        assert!(!c.life_events, "a bad value leaves it alone");
    }

    #[test]
    fn traffic_settings_are_read_and_checked() {
        let d = Config::default();
        assert_eq!((d.traffic_cars, d.traffic_peds, d.traffic_hz, d.traffic_update_hz, d.traffic_kbps, d.traffic_grace_ms), (48, 24, 10, 20, 80, 4000));
        assert!(DEFAULT_INI.contains("[traffic]") && DEFAULT_INI.contains("traffic_cars = 48") && DEFAULT_INI.contains("traffic_kbps = 80") && DEFAULT_INI.contains("traffic_grace_ms = 4000"));
        let mut c = Config::default();
        assert!(c.apply_ini("[traffic]
traffic_cars = 40
traffic_peds = 0
traffic_hz = 5
traffic_update_hz = 10
traffic_kbps = 100
traffic_grace_ms = 2500").is_empty());
        assert_eq!((c.traffic_cars, c.traffic_peds, c.traffic_hz, c.traffic_update_hz, c.traffic_kbps, c.traffic_grace_ms), (40, 0, 5, 10, 100, 2500));
        let p = c.apply_ini("traffic_cars = 65
traffic_hz = 0
traffic_kbps = x
traffic_grace_ms = 20000");
        assert_eq!(p.len(), 4, "{p:?}");
        assert_eq!((c.traffic_cars, c.traffic_hz, c.traffic_kbps, c.traffic_grace_ms), (40, 5, 100, 2500), "bad values leave the settings alone");
    }

    #[test]
    fn falls_back_to_legacy_server_ini_when_new_missing() {
        let dir = std::env::temp_dir().join(format!("gottwoapples-server-ini-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let new_ini = dir.join(CONFIG_FILE_NAME);
        let old_ini = dir.join(LEGACY_CONFIG_FILE_NAME);
        std::fs::write(&old_ini, "name = Old Crew\nport = 7799\n").unwrap();

        let (cfg, used_path, used_legacy, problems) = Config::load_or_create_with_legacy(&new_ini);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(used_legacy);
        assert_eq!(used_path, old_ini);
        assert_eq!((cfg.name.as_str(), cfg.port), ("Old Crew", 7799));
        assert!(!new_ini.exists(), "legacy fallback should not overwrite with defaults");

        std::fs::write(&new_ini, "name = New Crew\nport = 7789\n").unwrap();
        let (cfg2, used_path2, used_legacy2, problems2) = Config::load_or_create_with_legacy(&new_ini);
        assert!(problems2.is_empty(), "{problems2:?}");
        assert!(!used_legacy2);
        assert_eq!(used_path2, new_ini);
        assert_eq!((cfg2.name.as_str(), cfg2.port), ("New Crew", 7789));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
