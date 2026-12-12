// SPDX-License-Identifier: GPL-3.0-or-later
//! Configuration, optional INI loading, and relay distance-culling seam for `mp-server`.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gottwoapples_mp_proto::math::vec3_dist;
use gottwoapples_mp_proto::{
    DEFAULT_PLAYER_TICK_HZ, DEFAULT_TRAFFIC_TICK_HZ, DEFAULT_VEHICLE_TICK_HZ, MAX_NAME_BYTES,
    MAX_SERVER_NAME_BYTES, caps,
};

use crate::logging::Logger;

/// Default UDP port for GotTwoApples MP v3 sessions.
pub const DEFAULT_PORT: u16 = 27460;
/// Default maximum simultaneous players.
pub const DEFAULT_MAX_PLAYERS: u8 = 8;
/// Hard upper bound for `max_players` in configuration.
pub const MAX_PLAYERS_LIMIT: u8 = 64;
/// Default client inactivity timeout (seconds).
pub const DEFAULT_TIMEOUT_SECS: u64 = 10;
/// Default server settings file name beside the standalone executable.
pub const CONFIG_FILE_NAME: &str = "gottwoapples-mp-server.ini";
/// Default maximum number of nearest pose senders relayed to any single recipient.
pub const DEFAULT_MAX_POSE_SENDERS_PER_RECIPIENT: usize = 24;

/// Distance tier assigned to a `(sender, recipient)` pair for
/// [`gottwoapples_mp_proto::PacketType::PlayerState`] and
/// [`gottwoapples_mp_proto::PacketType::VehicleState`] relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateRelayTier {
    /// `0 ..= near_m` (default `<= 120 m`): full rate (`30 Hz`).
    Near,
    /// `near_m < d <= mid_m` (default `120..=300 m`): reduced rate (`10 Hz`).
    Mid,
    /// `mid_m < d <= far_m` (default `300..=800 m`): low rate (`2 Hz`).
    Far,
    /// `d > far_m` (default `> 800 m`): blip rate (`1 Hz`).
    Distant,
}

/// Distance-tiered relay schedule for immediate unreliable `PlayerState` and `VehicleState`
/// forwarding.
///
/// First state after join and states representing a teleport or vehicle/seat change bypass the
/// tier interval and are relayed immediately.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StateRelayTiers {
    /// Near-range upper distance bound in metres (default `120.0 m`).
    pub near_m: f32,
    /// Mid-range upper distance bound in metres (default `300.0 m`).
    pub mid_m: f32,
    /// Far-range upper distance bound in metres (default `800.0 m`).
    pub far_m: f32,
    /// Minimum relay interval at near range (default `0 ms` = pass every packet up to 30 Hz).
    pub near_interval: Duration,
    /// Minimum relay interval at mid range (default `90 ms` -> `10 Hz` at `30 Hz` input with jitter margin).
    pub mid_interval: Duration,
    /// Minimum relay interval at far range (default `480 ms` -> `2 Hz` at `30 Hz` input with jitter margin).
    pub far_interval: Duration,
    /// Minimum relay interval beyond `far_m` (default `980 ms` -> `1 Hz` at `30 Hz` input with jitter margin).
    pub distant_interval: Duration,
}

impl Default for StateRelayTiers {
    fn default() -> Self {
        Self {
            near_m: 120.0,
            mid_m: 300.0,
            far_m: 800.0,
            near_interval: Duration::ZERO,
            mid_interval: Duration::from_millis(90),
            far_interval: Duration::from_millis(480),
            distant_interval: Duration::from_millis(980),
        }
    }
}

impl StateRelayTiers {
    /// Classifies a Euclidean distance in metres into a [`StateRelayTier`].
    #[inline]
    pub fn classify(&self, distance_m: f32) -> StateRelayTier {
        if !distance_m.is_finite() || distance_m <= self.near_m {
            StateRelayTier::Near
        } else if distance_m <= self.mid_m {
            StateRelayTier::Mid
        } else if distance_m <= self.far_m {
            StateRelayTier::Far
        } else {
            StateRelayTier::Distant
        }
    }

    /// Returns the minimum inter-packet relay interval for `tier`.
    #[inline]
    pub fn min_interval(&self, tier: StateRelayTier) -> Duration {
        match tier {
            StateRelayTier::Near => self.near_interval,
            StateRelayTier::Mid => self.mid_interval,
            StateRelayTier::Far => self.far_interval,
            StateRelayTier::Distant => self.distant_interval,
        }
    }
}

/// Distance tier assigned to a `(sender, recipient)` pair for [`gottwoapples_mp_proto::PacketType::PlayerPose`] relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoseRelayTier {
    /// `0 ..= close_m` (default `<= 25 m`): full rate (`30 Hz`) including optional clothing rotations.
    Close,
    /// `close_m < d <= mid_m` (default `25..=60 m`): half rate (`15 Hz`), clothing stripped.
    Mid,
    /// `mid_m < d <= far_m` (default `60..=120 m`): third rate (`10 Hz`), clothing stripped.
    Far,
    /// `d > far_m` (default `> 120 m`): culled (`0 Hz`; receiver uses `PlayerState` task fallback).
    Culled,
}

/// Distance-tiered relay schedule for immediate unreliable `PlayerPose` forwarding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseRelayTiers {
    /// Close-range upper distance bound in metres (default `25.0 m`).
    pub close_m: f32,
    /// Mid-range upper distance bound in metres (default `60.0 m`).
    pub mid_m: f32,
    /// Far-range upper distance bound in metres (default `120.0 m`).
    pub far_m: f32,
    /// Minimum relay interval at close range (default `0 ms` = pass every packet up to sender rate).
    pub close_interval: Duration,
    /// Minimum relay interval at mid range (default `60 ms` -> `15 Hz` at `30 Hz` input with jitter margin).
    pub mid_interval: Duration,
    /// Minimum relay interval at far range (default `90 ms` -> `10 Hz` at `30 Hz` input with jitter margin).
    pub far_interval: Duration,
    /// Minimum interval between keyframe-bypass forwards on mid/far tiers (default `400 ms`).
    pub keyframe_bypass_cooldown: Duration,
    /// Maximum number of nearest pose senders relayed to any single recipient (default `24`).
    pub max_senders_per_recipient: usize,
}

impl Default for PoseRelayTiers {
    fn default() -> Self {
        Self {
            close_m: 25.0,
            mid_m: 60.0,
            far_m: 120.0,
            close_interval: Duration::ZERO,
            mid_interval: Duration::from_millis(60),
            far_interval: Duration::from_millis(90),
            keyframe_bypass_cooldown: Duration::from_millis(400),
            max_senders_per_recipient: DEFAULT_MAX_POSE_SENDERS_PER_RECIPIENT,
        }
    }
}

impl PoseRelayTiers {
    /// Classifies a Euclidean distance in metres into a [`PoseRelayTier`].
    #[inline]
    pub fn classify(&self, distance_m: f32) -> PoseRelayTier {
        if !distance_m.is_finite() || distance_m <= self.close_m {
            PoseRelayTier::Close
        } else if distance_m <= self.mid_m {
            PoseRelayTier::Mid
        } else if distance_m <= self.far_m {
            PoseRelayTier::Far
        } else {
            PoseRelayTier::Culled
        }
    }

    /// Returns the minimum inter-packet relay interval for `tier`, or `None` when culled (`0 Hz`).
    #[inline]
    pub fn min_interval(&self, tier: PoseRelayTier) -> Option<Duration> {
        match tier {
            PoseRelayTier::Close => Some(self.close_interval),
            PoseRelayTier::Mid => Some(self.mid_interval),
            PoseRelayTier::Far => Some(self.far_interval),
            PoseRelayTier::Culled => None,
        }
    }
}

/// Optional culling hook deciding whether a state update at `subject_pos` from `sender_id`
/// should be relayed to `recipient_id` (whose last known position is `recipient_pos`).
///
/// By default no culling is active: every update is forwarded immediately to every other client.
pub trait RelayFilter: Send + Sync {
    fn should_relay(
        &self,
        sender_id: u16,
        recipient_id: u16,
        subject_pos: [f32; 3],
        recipient_pos: Option<[f32; 3]>,
    ) -> bool;
}

/// Built-in spherical distance culler implementing [`RelayFilter`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DistanceCuller {
    /// Maximum distance in metres for relaying a state update.
    pub max_distance_m: f32,
}

impl RelayFilter for DistanceCuller {
    fn should_relay(
        &self,
        _sender_id: u16,
        _recipient_id: u16,
        subject_pos: [f32; 3],
        recipient_pos: Option<[f32; 3]>,
    ) -> bool {
        if !self.max_distance_m.is_finite() || self.max_distance_m <= 0.0 {
            return true;
        }
        match recipient_pos {
            Some(rpos) => vec3_dist(subject_pos, rpos) <= self.max_distance_m,
            // Recipients that have not reported a position yet still receive updates.
            None => true,
        }
    }
}

/// Cloneable optional [`RelayFilter`] slot stored in [`Config`].
#[derive(Clone, Default)]
pub struct RelayFilterSlot(pub Option<Arc<dyn RelayFilter>>);

impl RelayFilterSlot {
    pub fn new(filter: impl RelayFilter + 'static) -> Self {
        Self(Some(Arc::new(filter)))
    }

    pub fn is_some(&self) -> bool {
        self.0.is_some()
    }
}

impl fmt::Debug for RelayFilterSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RelayFilterSlot").field(&self.0.is_some()).finish()
    }
}

/// Full configuration for starting a GotTwoApples MP v3 server (in-process or standalone).
#[derive(Clone, Debug)]
pub struct Config {
    /// Public server display name (clamped to [`MAX_SERVER_NAME_BYTES`]).
    pub name: String,
    /// Optional configured host display name. When `None`, the first connected player's name is used.
    pub host_name: Option<String>,
    /// Whether the session host gets command rights (OP, kick, teleport, time, weather) in chat.
    /// `None` = yes (in-game hosting); the standalone server sets `Some(false)` unless configured,
    /// so on a dedicated server only OPs granted from the server console can run commands.
    pub host_admin: Option<bool>,
    /// UDP port to bind (`0` lets the OS pick an ephemeral port).
    pub port: u16,
    /// Maximum simultaneous connected players (default 8).
    pub max_players: u8,
    /// Whether the server advertises itself as public in `INFO_RESPONSE`.
    pub public: bool,
    /// Player state update rate advertised in `WELCOME` (default 30 Hz).
    pub player_tick_hz: u8,
    /// Vehicle state update rate advertised in `WELCOME` (default 30 Hz).
    pub vehicle_tick_hz: u8,
    /// Traffic entity state update rate advertised in `WELCOME` (default 20 Hz).
    pub traffic_tick_hz: u8,
    /// Inactivity timeout before disconnecting a silent client (default 10 s).
    pub timeout: Duration,
    /// Interval between server-initiated `PING` probes for RTT measurement (default 1 s).
    pub ping_interval: Duration,
    /// Interval between compact roster broadcasts (default 1 s).
    pub roster_interval: Duration,
    /// Capabilities supported by this server (negotiated via `client_caps & server_caps`).
    pub server_caps: u32,
    /// Capability bits that every connecting client MUST advertise (default `0` = none mandatory).
    pub required_caps: u32,
    /// When `true`, `HELLO::mp_version` must exactly match [`gottwoapples_mp_proto::MP_VERSION`].
    /// When `false` (default), non-empty versions only need to match the major version number.
    pub strict_mp_version: bool,
    /// Enable Cloudflare Tunnel hosting (`cloudflared` + loopback WebSocket bridge).
    pub tunnel: bool,
    /// Start the loopback WebSocket bridge even when `tunnel == false` (useful for tests or
    /// external reverse proxies). Automatically active whenever `tunnel == true`.
    pub ws_bridge: bool,
    /// Loopback TCP port for the WebSocket bridge (`0` = OS-chosen ephemeral port on `127.0.0.1`).
    pub ws_port: u16,
    /// Optional Named Cloudflare Tunnel token (`cloudflared tunnel run --token ...`).
    /// Empty uses a zero-account Quick Tunnel (`trycloudflare.com`).
    pub tunnel_token: String,
    /// Optional display URL when using a Named Cloudflare Tunnel token.
    pub tunnel_url: String,
    /// Explicit path to the `cloudflared` binary.
    pub cloudflared_path: Option<PathBuf>,
    /// Optional DLL/app data folder searched for `cloudflared` alongside the executable directory.
    pub data_dir: Option<PathBuf>,
    /// Optional path where the active tunnel URL is written while running (removed on stop).
    pub tunnel_url_file: Option<PathBuf>,
    /// Enable optional UPnP IGD port mapping when `tunnel == false`.
    pub upnp: bool,
    /// Optional distance culling radius in metres (`None` = no culling, relay to everyone).
    pub max_relay_distance_m: Option<f32>,
    /// Optional custom relay filter hook (`None` = no custom culling).
    pub relay_filter: RelayFilterSlot,
    /// Distance-tiered relay schedule for `PlayerState` / `VehicleState` (`30/10/2/1 Hz` at `120/300/800 m`).
    pub state_tiers: StateRelayTiers,
    /// Distance-tiered relay schedule for `PlayerPose` (`30/15/10/0 Hz` at `25/60/120 m`, top-24 nearest).
    pub pose_tiers: PoseRelayTiers,
    /// Logger sink (always emits via [`log`]; optional in-process callback).
    pub logger: Logger,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: "GotTwoApples MP Server".to_owned(),
            host_name: None,
            host_admin: None,
            port: DEFAULT_PORT,
            max_players: DEFAULT_MAX_PLAYERS,
            public: false,
            player_tick_hz: DEFAULT_PLAYER_TICK_HZ,
            vehicle_tick_hz: DEFAULT_VEHICLE_TICK_HZ,
            traffic_tick_hz: DEFAULT_TRAFFIC_TICK_HZ,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            ping_interval: Duration::from_secs(1),
            roster_interval: Duration::from_secs(1),
            server_caps: caps::ALL_V3,
            required_caps: 0,
            strict_mp_version: false,
            tunnel: false,
            ws_bridge: false,
            ws_port: 0,
            tunnel_token: String::new(),
            tunnel_url: String::new(),
            cloudflared_path: None,
            data_dir: None,
            tunnel_url_file: None,
            upnp: false,
            max_relay_distance_m: None,
            relay_filter: RelayFilterSlot::default(),
            state_tiers: StateRelayTiers::default(),
            pose_tiers: PoseRelayTiers::default(),
            logger: Logger::new(),
        }
    }
}

pub const DEFAULT_INI: &str = "\
; GotTwoApples MP v3 dedicated server settings. Read each time the server starts.

; Server display name shown in the server browser and Welcome packet (up to 64 bytes).
name = GotTwoApples MP Server

; Optional fixed host name (leave blank to use the first connected player's name).
; host_name =

; Give the host chat-command rights (kick, teleport, time, weather, OP). Default false here:
; on a dedicated server anyone could be first in, so grant OP from this console instead
; (op <id|name>). Set true only for a private server where the host is trusted.
; host_admin = false

; UDP port to listen on (default 27460).
port = 27460

; Maximum simultaneous players (1 to 64, default 8).
max_players = 8

; Advertise this server as public in INFO responses (true or false).
public = false

[network]
; Host through a bundled Cloudflare Tunnel (cloudflared) so friends join a trycloudflare.com URL
; without exposing your public IP or forwarding router ports.
tunnel = false
; Optional: Named Cloudflare Tunnel token (leave blank for a free Quick Tunnel).
; tunnel_token =
; tunnel_url = https://mp.example.com
; Optional: path to cloudflared executable.
; cloudflared =
; Optional: automatically ask the router to forward the UDP port via UPnP (ignored when tunnel = true).
upnp = false
";

pub fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Truncates `s` to at most `max_bytes` UTF-8 bytes without splitting a codepoint.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    s[..end].to_owned()
}

/// Sanitizes a server display name to printable single-line UTF-8 within [`MAX_SERVER_NAME_BYTES`].
pub fn sanitize_server_name(raw: &str) -> String {
    let cleaned: String = raw.trim().chars().filter(|c| !c.is_control()).collect();
    if cleaned.is_empty() {
        "GotTwoApples MP Server".to_owned()
    } else {
        truncate_utf8(&cleaned, MAX_SERVER_NAME_BYTES)
    }
}

/// Sanitizes a player/host display name to printable single-line UTF-8 within [`MAX_NAME_BYTES`].
pub fn sanitize_player_name(raw: &str) -> String {
    let cleaned: String = raw.trim().chars().filter(|c| !c.is_control()).collect();
    if cleaned.is_empty() {
        "Player".to_owned()
    } else {
        truncate_utf8(&cleaned, MAX_NAME_BYTES)
    }
}

impl Config {
    /// Applies `key = value` lines from INI text; returns diagnostic messages for invalid lines.
    pub fn apply_ini(&mut self, text: &str) -> Vec<String> {
        let mut problems = Vec::new();
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split(';').next().unwrap_or("").trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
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
                let cleaned: String = v.trim().chars().filter(|c| !c.is_control()).collect();
                if cleaned.is_empty() {
                    return Err("name is empty".into());
                }
                self.name = truncate_utf8(&cleaned, MAX_SERVER_NAME_BYTES);
            }
            "host_name" | "host" => {
                let cleaned: String = v.trim().chars().filter(|c| !c.is_control()).collect();
                if cleaned.is_empty() {
                    self.host_name = None;
                } else {
                    self.host_name = Some(truncate_utf8(&cleaned, MAX_NAME_BYTES));
                }
            }
            "port" => {
                self.port = v.parse().map_err(|_| format!("port: not a valid u16: {v}"))?;
            }
            "max_players" => {
                let n: u8 = v.parse().map_err(|_| format!("max_players: not a number: {v}"))?;
                if n == 0 {
                    return Err("max_players: must be at least 1".into());
                }
                self.max_players = n.clamp(1, MAX_PLAYERS_LIMIT);
            }
            "host_admin" => {
                self.host_admin = Some(
                    parse_bool(v).ok_or_else(|| format!("host_admin: true or false, not {v}"))?,
                );
            }
            "public" => {
                self.public = parse_bool(v).ok_or_else(|| format!("public: true or false, not {v}"))?;
            }
            "tunnel" => {
                self.tunnel = parse_bool(v).ok_or_else(|| format!("tunnel: true or false, not {v}"))?;
            }
            "tunnel_token" => self.tunnel_token = v.trim().to_owned(),
            "tunnel_url" => self.tunnel_url = v.trim().to_owned(),
            "cloudflared" | "cloudflared_path" => {
                let trimmed = v.trim();
                self.cloudflared_path = if trimmed.is_empty() { None } else { Some(PathBuf::from(trimmed)) };
            }
            "upnp" => {
                self.upnp = parse_bool(v).ok_or_else(|| format!("upnp: true or false, not {v}"))?;
            }
            "max_relay_distance_m" | "stream_radius" => {
                let trimmed = v.trim();
                if trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("none") || trimmed == "0" {
                    self.max_relay_distance_m = None;
                } else {
                    let dist: f32 = trimmed
                        .parse()
                        .map_err(|_| format!("{key}: not a number: {v}"))?;
                    if !dist.is_finite() || dist < 10.0 || dist > 100_000.0 {
                        return Err(format!("{key}: must be 10..=100000 or off"));
                    }
                    self.max_relay_distance_m = Some(dist);
                }
            }
            other => return Err(format!("unknown setting: {other}")),
        }
        Ok(())
    }

    /// Reads `path`, or writes [`DEFAULT_INI`] if missing.
    pub fn load_or_create(path: &Path) -> (Self, Vec<String>) {
        let mut cfg = Self::default();
        if let Ok(text) = std::fs::read_to_string(path) {
            let problems = cfg.apply_ini(&text);
            return (cfg, problems);
        }
        let _ = std::fs::write(path, DEFAULT_INI);
        let problems = cfg.apply_ini(DEFAULT_INI);
        (cfg, problems)
    }

    /// Evaluates whether a state update at `subject_pos` from `sender_id` should be relayed
    /// to `recipient_id` at `recipient_pos`. Returns `true` by default when no culling is configured.
    pub fn should_relay(
        &self,
        sender_id: u16,
        recipient_id: u16,
        subject_pos: [f32; 3],
        recipient_pos: Option<[f32; 3]>,
    ) -> bool {
        if let Some(max_d) = self.max_relay_distance_m {
            let culler = DistanceCuller { max_distance_m: max_d };
            if !culler.should_relay(sender_id, recipient_id, subject_pos, recipient_pos) {
                return false;
            }
        }
        if let Some(filter) = &self.relay_filter.0
            && !filter.should_relay(sender_id, recipient_id, subject_pos, recipient_pos)
        {
            return false;
        }
        true
    }
}

/// Default INI path (`gottwoapples-mp-server.ini` beside the executable).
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
    fn default_ini_parses_cleanly() {
        let mut cfg = Config::default();
        let problems = cfg.apply_ini(DEFAULT_INI);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(cfg.port, DEFAULT_PORT);
        assert_eq!(cfg.max_players, DEFAULT_MAX_PLAYERS);
        assert!(!cfg.tunnel);
        assert!(!cfg.upnp);
        assert!(!cfg.public);
        assert!(cfg.max_relay_distance_m.is_none());
    }

    #[test]
    fn relay_filter_defaults_to_allow_and_supports_distance_culling() {
        let mut cfg = Config::default();
        assert!(cfg.should_relay(1, 2, [0.0, 0.0, 0.0], Some([50_000.0, 0.0, 0.0])));
        cfg.max_relay_distance_m = Some(500.0);
        assert!(cfg.should_relay(1, 2, [0.0, 0.0, 0.0], Some([400.0, 0.0, 0.0])));
        assert!(!cfg.should_relay(1, 2, [0.0, 0.0, 0.0], Some([600.0, 0.0, 0.0])));
        assert!(cfg.should_relay(1, 2, [0.0, 0.0, 0.0], None));
    }
}
