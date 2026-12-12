// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust multiplayer session state machine, roster tracking, and join address/URL parser.
//!
//! Zero Win32, socket, or game-memory dependencies so every transition and parsing edge case can
//! be tested deterministically.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

use gottwoapples_mp_proto::{ByeReason, Welcome};
use gottwoapples_mp_server::{DEFAULT_PORT, RosterEntry};

use crate::net::ws_client::{ParsedWsUrl, parse_ws_url};

/// A parsed join destination: either a Cloudflare Tunnel / WebSocket URL or a direct UDP host+port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinTarget {
    /// Cloudflare Tunnel or RFC 6455 WebSocket (`https://*.trycloudflare.com`, `wss://`, `ws://`).
    Ws(ParsedWsUrl),
    /// Direct UDP server (`ip:port`, `[ipv6]:port`, `host:port`, or bare ip/host with default port).
    Udp {
        host: String,
        port: u16,
        display: String,
    },
}

impl JoinTarget {
    /// Human-readable display string for logs and menu status lines.
    pub fn display(&self) -> &str {
        match self {
            Self::Ws(ws) => &ws.display,
            Self::Udp { display, .. } => display,
        }
    }

    /// Resolves a [`JoinTarget::Udp`] target into a concrete [`SocketAddr`] (may perform DNS;
    /// always call on the `mp-net` worker thread, never on the game or UI thread).
    pub fn resolve_udp_addr(&self) -> Result<SocketAddr, String> {
        let Self::Udp { host, port, display } = self else {
            return Err("Target is a WebSocket URL, not a UDP address".to_owned());
        };
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(SocketAddr::new(ip, *port));
        }
        (host.as_str(), *port)
            .to_socket_addrs()
            .map_err(|e| format!("Could not resolve '{display}': {e}"))?
            .next()
            .ok_or_else(|| format!("Could not resolve '{display}'"))
    }
}

/// Parses user input from "Join by Link or Address" using the canonical rules:
/// - `https://*.trycloudflare.com`, bare `*.trycloudflare.com`, `wss://...`, `ws://...`, `http://...`
///   -> [`JoinTarget::Ws`]
/// - `ip:port`, `[ipv6]:port`, `host:port` -> [`JoinTarget::Udp`] with explicit port
/// - bare IPv4, bare IPv6, or bare hostname -> [`JoinTarget::Udp`] with `DEFAULT_PORT` (`27460`)
pub fn parse_join_target(input: &str) -> Result<JoinTarget, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter a link or address first.".to_owned());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Address cannot contain spaces or control characters.".to_owned());
    }

    // 1. Cloudflare Tunnel / WebSocket URLs.
    if let Some(ws) = parse_ws_url(trimmed) {
        return Ok(JoinTarget::Ws(ws));
    }

    // Reject malformed URL schemes so typos like "https://" or "ftp://foo" give a clear error.
    if trimmed.contains("://") {
        return Err(format!("Invalid server link '{trimmed}'."));
    }

    // 2. Bracketed IPv6 (`[2001:db8::1]:27460` or `[2001:db8::1]`).
    if let Some(after_open) = trimmed.strip_prefix('[') {
        let Some(close_idx) = after_open.find(']') else {
            return Err(format!("Invalid IPv6 address '{trimmed}': missing ']'."));
        };
        let host = &after_open[..close_idx];
        if host.is_empty() || host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(format!("Invalid IPv6 address '{trimmed}'."));
        }
        let rest = &after_open[close_idx + 1..];
        let port = if rest.is_empty() {
            DEFAULT_PORT
        } else if let Some(port_s) = rest.strip_prefix(':') {
            parse_port(port_s, trimmed)?
        } else {
            return Err(format!("Invalid address '{trimmed}'."));
        };
        return Ok(JoinTarget::Udp {
            host: host.to_owned(),
            port,
            display: format!("[{host}]:{port}"),
        });
    }

    // 3. Bare unbracketed IPv6 (contains >= 2 colons).
    let colon_count = trimmed.matches(':').count();
    if colon_count >= 2 {
        if trimmed.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(format!("Invalid IPv6 address '{trimmed}'."));
        }
        return Ok(JoinTarget::Udp {
            host: trimmed.to_owned(),
            port: DEFAULT_PORT,
            display: format!("[{trimmed}]:{DEFAULT_PORT}"),
        });
    }

    // 4. `host:port` / `ipv4:port` or bare `host` / `ipv4`.
    let (host, port) = if let Some((h, p_str)) = trimmed.split_once(':') {
        if h.is_empty() {
            return Err(format!("Missing host in '{trimmed}'."));
        }
        let port = parse_port(p_str, trimmed)?;
        (h, port)
    } else {
        (trimmed, DEFAULT_PORT)
    };

    if host.contains('/') || host.contains('@') {
        return Err(format!("Invalid server address '{trimmed}'."));
    }

    Ok(JoinTarget::Udp {
        host: host.to_owned(),
        port,
        display: format!("{host}:{port}"),
    })
}

fn parse_port(port_s: &str, original: &str) -> Result<u16, String> {
    let p = port_s
        .parse::<u16>()
        .map_err(|_| format!("Invalid port in '{original}'."))?;
    if p == 0 {
        return Err(format!("Port cannot be 0 in '{original}'."));
    }
    Ok(p)
}

/// One player currently in the session roster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RosterPlayer {
    pub id: u16,
    pub name: String,
    pub ping_ms: u16,
}

impl From<RosterEntry> for RosterPlayer {
    fn from(e: RosterEntry) -> Self {
        Self {
            id: e.player_id,
            name: e.name,
            ping_ms: e.ping_ms,
        }
    }
}

/// Change notification emitted when the session roster mutates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RosterChange {
    Joined {
        player_id: u16,
        name: String,
    },
    Left {
        player_id: u16,
        name: String,
        reason: ByeReason,
    },
    Synced,
}

/// Negotiated session parameters received in `Welcome`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WelcomeInfo {
    pub player_id: u16,
    pub session_token: u32,
    pub server_name: String,
    pub host_name: String,
    pub max_players: u8,
    pub player_tick_hz: u8,
    pub vehicle_tick_hz: u8,
    pub traffic_tick_hz: u8,
    pub server_time_ms: u32,
    pub negotiated_caps: u32,
}

impl From<Welcome> for WelcomeInfo {
    fn from(w: Welcome) -> Self {
        Self {
            player_id: w.player_id,
            session_token: w.session_token,
            server_name: w.server_name,
            host_name: w.host_player_name,
            max_players: w.max_players,
            player_tick_hz: w.player_tick_hz,
            vehicle_tick_hz: w.vehicle_tick_hz,
            traffic_tick_hz: w.traffic_tick_hz,
            server_time_ms: w.server_time_ms,
            negotiated_caps: w.caps,
        }
    }
}

/// Session connection lifecycle state machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SessionState {
    #[default]
    Idle,
    Connecting {
        target: String,
    },
    Connected,
    Disconnected {
        reason: String,
    },
}

/// Cheaply cloneable read-only snapshot of the current session for UI, HUD, and `TickCtx`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub state: SessionState,
    pub local_player_id: u16,
    pub local_player_name: String,
    pub server_name: String,
    pub host_name: String,
    pub max_players: u8,
    pub player_count: usize,
    pub rtt_ms: Option<u32>,
    pub clock_offset_ms: i64,
    pub is_hosting: bool,
    pub target_display: String,
    pub roster: Vec<RosterPlayer>,
    /// Player IDs the host made operators (server-reported).
    pub op_ids: Vec<u16>,
    /// Host player ID as last reported by the server (follows host changes on dedicated servers).
    pub server_host_id: Option<u16>,
    /// Whether the server handles host/OP chat commands (`caps::CHAT_COMMANDS`).
    pub commands_supported: bool,
}

impl SessionSnapshot {
    #[inline]
    pub fn is_connected(&self) -> bool {
        matches!(self.state, SessionState::Connected)
    }

    /// Player ID of the session host, if known: ourselves when hosting, otherwise the roster
    /// entry whose name matches the server's host name.
    pub fn host_player_id(&self) -> Option<u16> {
        if let Some(id) = self.server_host_id {
            return Some(id);
        }
        if self.is_hosting {
            return (self.local_player_id != 0).then_some(self.local_player_id);
        }
        if self.host_name.is_empty() {
            return None;
        }
        self.roster
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(&self.host_name))
            .map(|p| p.id)
    }

    /// Whether `player_id` is the session host.
    pub fn is_host(&self, player_id: u16) -> bool {
        self.host_player_id() == Some(player_id)
    }

    /// Whether `player_id` was made an operator.
    pub fn is_op(&self, player_id: u16) -> bool {
        self.op_ids.contains(&player_id)
    }

    /// Whether the local player may use host/OP commands.
    pub fn local_can_admin(&self) -> bool {
        self.is_host(self.local_player_id) || self.is_op(self.local_player_id)
    }

    #[inline]
    pub fn is_connecting(&self) -> bool {
        matches!(self.state, SessionState::Connecting { .. })
    }
}

/// Authoritative client-side session state machine.
#[derive(Clone, Debug, Default)]
pub struct Session {
    pub state: SessionState,
    pub local_player_id: u16,
    pub local_player_name: String,
    pub server_name: String,
    pub host_name: String,
    pub max_players: u8,
    pub player_tick_hz: u8,
    pub vehicle_tick_hz: u8,
    pub traffic_tick_hz: u8,
    pub negotiated_caps: u32,
    pub roster: Vec<RosterPlayer>,
    pub rtt_ms: Option<u32>,
    pub clock_offset_ms: i64,
    pub is_hosting: bool,
    pub target_display: String,
    /// Operator player IDs reported by the server.
    pub op_ids: Vec<u16>,
    /// Host player ID reported by the server with the operator list.
    pub server_host_id: Option<u16>,
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn is_connected(&self) -> bool {
        matches!(self.state, SessionState::Connected)
    }

    #[inline]
    pub fn is_connecting(&self) -> bool {
        matches!(self.state, SessionState::Connecting { .. })
    }

    #[inline]
    pub fn player_count(&self) -> usize {
        if self.is_connected() {
            self.roster.len().max(1)
        } else {
            0
        }
    }

    /// Transitions to `Connecting` for a new outbound connection attempt.
    pub fn start_connecting(
        &mut self,
        target_display: impl Into<String>,
        local_player_name: impl Into<String>,
        is_hosting: bool,
    ) {
        let target = target_display.into();
        self.clear_active_fields();
        self.local_player_name = local_player_name.into();
        self.is_hosting = is_hosting;
        self.target_display = target.clone();
        self.state = SessionState::Connecting { target };
    }

    /// Transitions `Connecting -> Connected` upon receiving a valid `Welcome`.
    /// Returns `false` if the session was not in `Connecting` state.
    pub fn on_connected(&mut self, welcome: &WelcomeInfo) -> bool {
        if !matches!(self.state, SessionState::Connecting { .. }) {
            return false;
        }
        self.local_player_id = welcome.player_id;
        self.server_name = welcome.server_name.clone();
        self.host_name = if welcome.host_name.is_empty() {
            self.local_player_name.clone()
        } else {
            welcome.host_name.clone()
        };
        self.max_players = welcome.max_players.max(1);
        self.player_tick_hz = welcome.player_tick_hz;
        self.vehicle_tick_hz = welcome.vehicle_tick_hz;
        self.traffic_tick_hz = welcome.traffic_tick_hz;
        self.negotiated_caps = welcome.negotiated_caps;
        self.rtt_ms = None;
        self.clock_offset_ms = 0;

        // Seed roster with our local player so player count is immediately 1/max.
        self.roster.clear();
        self.roster.push(RosterPlayer {
            id: self.local_player_id,
            name: self.local_player_name.clone(),
            ping_ms: 0,
        });
        self.state = SessionState::Connected;
        true
    }

    /// Transitions `Connecting | Connected -> Disconnected(reason)` and clears active session data.
    pub fn on_disconnected(&mut self, reason: impl Into<String>) -> bool {
        if matches!(self.state, SessionState::Idle | SessionState::Disconnected { .. }) {
            return false;
        }
        let reason = reason.into();
        self.clear_active_fields();
        self.is_hosting = false;
        self.state = SessionState::Disconnected { reason };
        true
    }

    /// User-initiated leave: clears session state and returns to `Idle`.
    pub fn leave(&mut self) {
        self.clear_active_fields();
        self.is_hosting = false;
        self.target_display.clear();
        self.state = SessionState::Idle;
    }

    /// Records a newly measured client RTT & clock offset sample from `Pong`.
    pub fn on_rtt_sample(&mut self, rtt_ms: u32, clock_offset_ms: i64) {
        if !self.is_connected() {
            return;
        }
        self.rtt_ms = Some(rtt_ms);
        self.clock_offset_ms = clock_offset_ms;
        if let Some(me) = self.roster.iter_mut().find(|p| p.id == self.local_player_id) {
            me.ping_ms = rtt_ms.min(u32::from(u16::MAX)) as u16;
        }
    }

    /// Applies a `PlayerJoined` reliable session event to the roster.
    pub fn on_player_joined(&mut self, player_id: u16, name: String) -> Option<RosterChange> {
        if !self.is_connected() || player_id == 0 {
            return None;
        }
        if let Some(existing) = self.roster.iter_mut().find(|p| p.id == player_id) {
            existing.name = name.clone();
        } else {
            self.roster.push(RosterPlayer {
                id: player_id,
                name: name.clone(),
                ping_ms: 0,
            });
            self.roster.sort_by_key(|p| p.id);
        }
        Some(RosterChange::Joined { player_id, name })
    }

    /// Applies a `PlayerLeft` reliable session event to the roster.
    pub fn on_player_left(
        &mut self,
        player_id: u16,
        name: String,
        reason: ByeReason,
    ) -> Option<RosterChange> {
        if !self.is_connected() || player_id == 0 {
            return None;
        }
        self.roster.retain(|p| p.id != player_id);
        Some(RosterChange::Left {
            player_id,
            name,
            reason,
        })
    }

    /// Replaces the roster with a complete periodic server roster snapshot.
    pub fn on_roster(&mut self, mut entries: Vec<RosterPlayer>) -> Option<RosterChange> {
        if !self.is_connected() {
            return None;
        }
        entries.sort_by_key(|p| p.id);
        // Adopt local player name/ping from authoritative server roster (handles deduplicated
        // names like "Player (2)" and fills RTT if server measured it before our first Pong).
        if let Some(me) = entries.iter().find(|p| p.id == self.local_player_id) {
            if !me.name.is_empty() {
                self.local_player_name = me.name.clone();
            }
            if self.rtt_ms.is_none() && me.ping_ms > 0 {
                self.rtt_ms = Some(u32::from(me.ping_ms));
            }
        }
        self.roster = entries;
        Some(RosterChange::Synced)
    }

    /// Builds a snapshot suitable for UI/HUD and `TickCtx`.
    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            state: self.state.clone(),
            local_player_id: self.local_player_id,
            local_player_name: self.local_player_name.clone(),
            server_name: self.server_name.clone(),
            host_name: self.host_name.clone(),
            max_players: self.max_players,
            player_count: self.player_count(),
            rtt_ms: self.rtt_ms,
            clock_offset_ms: self.clock_offset_ms,
            is_hosting: self.is_hosting,
            target_display: self.target_display.clone(),
            roster: self.roster.clone(),
            op_ids: self.op_ids.clone(),
            server_host_id: self.server_host_id,
            commands_supported: (self.negotiated_caps & gottwoapples_mp_proto::caps::CHAT_COMMANDS)
                != 0,
        }
    }

    fn clear_active_fields(&mut self) {
        self.local_player_id = 0;
        self.server_name.clear();
        self.host_name.clear();
        self.max_players = 0;
        self.player_tick_hz = 0;
        self.vehicle_tick_hz = 0;
        self.traffic_tick_hz = 0;
        self.negotiated_caps = 0;
        self.op_ids.clear();
        self.server_host_id = None;
        self.roster.clear();
        self.rtt_ms = None;
        self.clock_offset_ms = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_join_target_handles_urls_host_port_ipv4_ipv6_and_errors() {
        // Cloudflare Tunnel URLs
        match parse_join_target("https://bright-river.trycloudflare.com").unwrap() {
            JoinTarget::Ws(ws) => {
                assert!(ws.secure);
                assert_eq!(ws.host, "bright-river.trycloudflare.com");
                assert_eq!(ws.port, 443);
                assert_eq!(ws.path, "/");
            }
            other => panic!("expected Ws, got {other:?}"),
        }
        match parse_join_target("  bright-river.trycloudflare.com  ").unwrap() {
            JoinTarget::Ws(ws) => {
                assert!(ws.secure);
                assert_eq!(ws.host, "bright-river.trycloudflare.com");
                assert_eq!(ws.port, 443);
            }
            other => panic!("expected Ws, got {other:?}"),
        }
        match parse_join_target("wss://mp.example.com:8443/lobby").unwrap() {
            JoinTarget::Ws(ws) => {
                assert!(ws.secure);
                assert_eq!(ws.host, "mp.example.com");
                assert_eq!(ws.port, 8443);
                assert_eq!(ws.path, "/lobby");
            }
            other => panic!("expected Ws, got {other:?}"),
        }
        match parse_join_target("ws://127.0.0.1:21005").unwrap() {
            JoinTarget::Ws(ws) => {
                assert!(!ws.secure);
                assert_eq!(ws.host, "127.0.0.1");
                assert_eq!(ws.port, 21005);
            }
            other => panic!("expected Ws, got {other:?}"),
        }

        // Direct UDP: ip:port, host:port, bare ip, bare host, IPv6
        assert_eq!(
            parse_join_target("192.168.1.50:27461").unwrap(),
            JoinTarget::Udp {
                host: "192.168.1.50".into(),
                port: 27461,
                display: "192.168.1.50:27461".into(),
            }
        );
        assert_eq!(
            parse_join_target("play.example.com:7777").unwrap(),
            JoinTarget::Udp {
                host: "play.example.com".into(),
                port: 7777,
                display: "play.example.com:7777".into(),
            }
        );
        assert_eq!(
            parse_join_target("192.168.1.50").unwrap(),
            JoinTarget::Udp {
                host: "192.168.1.50".into(),
                port: DEFAULT_PORT,
                display: format!("192.168.1.50:{DEFAULT_PORT}"),
            }
        );
        assert_eq!(
            parse_join_target("play.example.com").unwrap(),
            JoinTarget::Udp {
                host: "play.example.com".into(),
                port: DEFAULT_PORT,
                display: format!("play.example.com:{DEFAULT_PORT}"),
            }
        );
        assert_eq!(
            parse_join_target("[2001:db8::1]:27462").unwrap(),
            JoinTarget::Udp {
                host: "2001:db8::1".into(),
                port: 27462,
                display: "[2001:db8::1]:27462".into(),
            }
        );
        assert_eq!(
            parse_join_target("2001:db8::1").unwrap(),
            JoinTarget::Udp {
                host: "2001:db8::1".into(),
                port: DEFAULT_PORT,
                display: format!("[2001:db8::1]:{DEFAULT_PORT}"),
            }
        );

        // Rejects invalid inputs cleanly
        assert!(parse_join_target("").is_err());
        assert!(parse_join_target("   ").is_err());
        assert!(parse_join_target("127.0.0.1:0").is_err());
        assert!(parse_join_target("127.0.0.1:99999").is_err());
        assert!(parse_join_target("127.0.0.1:abc").is_err());
        assert!(parse_join_target("ftp://example.com").is_err());
        assert!(parse_join_target("bad host:27460").is_err());
        assert!(parse_join_target("[::1").is_err());
    }

    #[test]
    fn session_state_machine_lifecycle_roster_and_rtt() {
        let mut s = Session::new();
        assert_eq!(s.state, SessionState::Idle);
        assert!(!s.is_connected());

        // Idle -> Connecting
        s.start_connecting("127.0.0.1:27460", "Tide", true);
        assert_eq!(
            s.state,
            SessionState::Connecting {
                target: "127.0.0.1:27460".into()
            }
        );
        assert!(s.is_hosting);

        // Connecting -> Connected
        let welcome = WelcomeInfo {
            player_id: 1,
            session_token: 42,
            server_name: "Tide's game".into(),
            host_name: "Tide".into(),
            max_players: 8,
            player_tick_hz: 30,
            vehicle_tick_hz: 30,
            traffic_tick_hz: 20,
            server_time_ms: 1000,
            negotiated_caps: gottwoapples_mp_proto::caps::ALL_V3,
        };
        assert!(s.on_connected(&welcome));
        assert_eq!(s.state, SessionState::Connected);
        assert_eq!(s.local_player_id, 1);
        assert_eq!(s.host_name, "Tide");
        assert_eq!(s.max_players, 8);
        assert_eq!(s.player_count(), 1);
        assert_eq!(s.rtt_ms, None);

        // RTT update
        s.on_rtt_sample(46, -12);
        assert_eq!(s.rtt_ms, Some(46));
        assert_eq!(s.clock_offset_ms, -12);
        assert_eq!(s.roster[0].ping_ms, 46);

        // Player join / roster / leave
        assert_eq!(
            s.on_player_joined(2, "Alex".into()),
            Some(RosterChange::Joined {
                player_id: 2,
                name: "Alex".into()
            })
        );
        assert_eq!(s.player_count(), 2);
        assert_eq!(
            s.on_roster(vec![
                RosterPlayer { id: 2, name: "Alex".into(), ping_ms: 52 },
                RosterPlayer { id: 1, name: "Tide".into(), ping_ms: 46 },
            ]),
            Some(RosterChange::Synced)
        );
        assert_eq!(s.roster[0].id, 1);
        assert_eq!(s.roster[1].id, 2);

        assert_eq!(
            s.on_player_left(2, "Alex".into(), ByeReason::Leaving),
            Some(RosterChange::Left {
                player_id: 2,
                name: "Alex".into(),
                reason: ByeReason::Leaving
            })
        );
        assert_eq!(s.player_count(), 1);

        // Connected -> Disconnected(reason)
        assert!(s.on_disconnected("Lost connection to server."));
        assert_eq!(
            s.state,
            SessionState::Disconnected {
                reason: "Lost connection to server.".into()
            }
        );
        assert_eq!(s.local_player_id, 0);
        assert!(s.roster.is_empty());
        assert_eq!(s.rtt_ms, None);
        assert!(!s.is_hosting);

        // Disconnected -> Connecting -> Connected -> leave() -> Idle
        s.start_connecting("127.0.0.1:27460", "Tide", false);
        assert!(s.on_connected(&welcome));
        s.leave();
        assert_eq!(s.state, SessionState::Idle);
        assert!(!s.is_connected());
    }
}
