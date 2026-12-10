// SPDX-License-Identifier: GPL-3.0-or-later
//! Configuration via environment variables and CLI flags.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Default bind address (loopback so reverse proxy handles TLS on the VPS).
pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";
/// Default server entry TTL in seconds (3x the 30 s heartbeat interval).
pub const DEFAULT_ENTRY_TTL_SECS: u64 = 90;
/// Default global cap on active listed servers.
pub const DEFAULT_MAX_SERVERS: usize = 2_000;
/// Default cap on simultaneous active servers per client IP.
pub const DEFAULT_MAX_SERVERS_PER_IP: usize = 20;
/// Default minimum interval between heartbeats for the same `server_id`.
pub const DEFAULT_HEARTBEAT_MIN_INTERVAL_SECS: u64 = 10;
/// Default sustained `GET /v1/servers` requests per minute per IP.
pub const DEFAULT_LIST_RATE_PER_MIN: u32 = 60;
/// Default burst allowance for `GET /v1/servers` per IP.
pub const DEFAULT_LIST_BURST: u32 = 20;
/// Default maximum allowed `max_players` value in a heartbeat.
pub const DEFAULT_MAX_PLAYERS_LIMIT: u16 = 64;

/// Runtime configuration for `gottwoapples-master`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub trusted_proxy: TrustedProxy,
    pub entry_ttl_secs: u64,
    pub max_servers: usize,
    pub max_servers_per_ip: usize,
    pub heartbeat_min_interval_secs: u64,
    pub list_rate_per_min: u32,
    pub list_burst: u32,
    pub max_players_limit: u16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind_addr: DEFAULT_BIND_ADDR.parse().expect("valid default bind addr"),
            trusted_proxy: TrustedProxy::None,
            entry_ttl_secs: DEFAULT_ENTRY_TTL_SECS,
            max_servers: DEFAULT_MAX_SERVERS,
            max_servers_per_ip: DEFAULT_MAX_SERVERS_PER_IP,
            heartbeat_min_interval_secs: DEFAULT_HEARTBEAT_MIN_INTERVAL_SECS,
            list_rate_per_min: DEFAULT_LIST_RATE_PER_MIN,
            list_burst: DEFAULT_LIST_BURST,
            max_players_limit: DEFAULT_MAX_PLAYERS_LIMIT,
        }
    }
}

/// Outcome of CLI/env parsing when `--help` or `--version` may be requested.
#[derive(Debug, PartialEq, Eq)]
pub enum ParseOutcome {
    Config(Config),
    Help(String),
    Version(String),
}

/// Policy for trusting `X-Forwarded-For` from a reverse proxy (e.g. Caddy).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TrustedProxy {
    /// Never trust `X-Forwarded-For`; always use the TCP peer address.
    #[default]
    None,
    /// Trust loopback peers (`127.0.0.0/8` and `::1`).
    Loopback,
    /// Trust any direct peer (only safe when the service port is unreachable publicly).
    Any,
    /// Trust specific peer IPs or CIDR ranges.
    AllowList(Vec<IpNet>),
}

impl TrustedProxy {
    /// Parse the `TRUSTED_PROXY` env var or `--trusted-proxy` flag value.
    ///
    /// Accepted forms:
    /// - empty / `none` / `false` / `0` -> [`TrustedProxy::None`]
    /// - `loopback` -> [`TrustedProxy::Loopback`]
    /// - `any` / `true` / `1` -> [`TrustedProxy::Any`]
    /// - comma-separated IPs or CIDRs, e.g. `127.0.0.1,::1,172.16.0.0/12`
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Self::None);
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "none" | "false" | "0" => return Ok(Self::None),
            "loopback" => return Ok(Self::Loopback),
            "any" | "true" | "1" | "*" => return Ok(Self::Any),
            _ => {}
        }

        let mut nets = Vec::new();
        for part in trimmed.split(',') {
            let token = part.trim();
            if token.is_empty() {
                continue;
            }
            nets.push(IpNet::parse(token)?);
        }
        if nets.is_empty() {
            return Ok(Self::None);
        }
        Ok(Self::AllowList(nets))
    }

    /// Returns `true` if `ip` is a trusted reverse proxy according to this policy.
    pub fn trusts(&self, ip: IpAddr) -> bool {
        let canonical = canonicalize_ip(ip);
        match self {
            Self::None => false,
            Self::Loopback => canonical.is_loopback(),
            Self::Any => true,
            Self::AllowList(nets) => nets.iter().any(|net| net.contains(canonical)),
        }
    }

    /// Returns `true` if `X-Forwarded-For` handling is enabled at all.
    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Convert IPv4-mapped IPv6 addresses (`::ffff:127.0.0.1`) to plain IPv4.
pub fn canonicalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// Lightweight IPv4/IPv6 CIDR representation with zero external dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpNet {
    V4 { network: u32, prefix_len: u8 },
    V6 { network: u128, prefix_len: u8 },
}

impl IpNet {
    pub fn parse(s: &str) -> Result<Self, String> {
        if let Some((ip_str, prefix_str)) = s.split_once('/') {
            let ip: IpAddr = ip_str
                .parse()
                .map_err(|_| format!("invalid IP address in TRUSTED_PROXY: '{s}'"))?;
            let prefix_len: u8 = prefix_str
                .parse()
                .map_err(|_| format!("invalid CIDR prefix in TRUSTED_PROXY: '{s}'"))?;
            match canonicalize_ip(ip) {
                IpAddr::V4(v4) => {
                    if prefix_len > 32 {
                        return Err(format!("IPv4 CIDR prefix out of range (0..=32): '{s}'"));
                    }
                    let mask = v4_mask(prefix_len);
                    Ok(Self::V4 {
                        network: u32::from(v4) & mask,
                        prefix_len,
                    })
                }
                IpAddr::V6(v6) => {
                    if prefix_len > 128 {
                        return Err(format!("IPv6 CIDR prefix out of range (0..=128): '{s}'"));
                    }
                    let mask = v6_mask(prefix_len);
                    Ok(Self::V6 {
                        network: u128::from(v6) & mask,
                        prefix_len,
                    })
                }
            }
        } else {
            let ip: IpAddr = s
                .parse()
                .map_err(|_| format!("invalid IP address in TRUSTED_PROXY: '{s}'"))?;
            Ok(match canonicalize_ip(ip) {
                IpAddr::V4(v4) => Self::V4 {
                    network: u32::from(v4),
                    prefix_len: 32,
                },
                IpAddr::V6(v6) => Self::V6 {
                    network: u128::from(v6),
                    prefix_len: 128,
                },
            })
        }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, canonicalize_ip(ip)) {
            (
                Self::V4 {
                    network,
                    prefix_len,
                },
                IpAddr::V4(v4),
            ) => (u32::from(v4) & v4_mask(prefix_len)) == network,
            (
                Self::V6 {
                    network,
                    prefix_len,
                },
                IpAddr::V6(v6),
            ) => (u128::from(v6) & v6_mask(prefix_len)) == network,
            _ => false,
        }
    }
}

fn v4_mask(prefix_len: u8) -> u32 {
    if prefix_len == 0 {
        0
    } else {
        u32::MAX << (32 - prefix_len)
    }
}

fn v6_mask(prefix_len: u8) -> u128 {
    if prefix_len == 0 {
        0
    } else {
        u128::MAX << (128 - prefix_len)
    }
}

impl fmt::Display for IpNet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::V4 {
                network,
                prefix_len,
            } => write!(f, "{}/{}", Ipv4Addr::from(network), prefix_len),
            Self::V6 {
                network,
                prefix_len,
            } => write!(f, "{}/{}", Ipv6Addr::from(network), prefix_len),
        }
    }
}

impl Config {
    /// Load configuration from process environment variables and CLI arguments.
    pub fn from_env_and_args() -> Result<ParseOutcome, String> {
        let env_vars: Vec<(String, String)> = std::env::vars().collect();
        let args: Vec<String> = std::env::args().skip(1).collect();
        Self::parse_from(&env_vars, &args)
    }

    /// Deterministic parser used by both [`Self::from_env_and_args`] and unit tests.
    pub fn parse_from(
        env_vars: &[(String, String)],
        args: &[String],
    ) -> Result<ParseOutcome, String> {
        let mut cfg = Config::default();

        let env_get = |key: &str| -> Option<&str> {
            env_vars
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };

        if let Some(v) = env_get("BIND_ADDR").filter(|s| !s.trim().is_empty()) {
            cfg.bind_addr = parse_bind_addr(v)?;
        }
        if let Some(v) = env_get("TRUSTED_PROXY") {
            cfg.trusted_proxy = TrustedProxy::parse(v)?;
        }
        if let Some(v) = env_get("ENTRY_TTL_SECS").filter(|s| !s.trim().is_empty()) {
            cfg.entry_ttl_secs = parse_positive_u64("ENTRY_TTL_SECS", v)?;
        }
        if let Some(v) = env_get("MAX_SERVERS").filter(|s| !s.trim().is_empty()) {
            cfg.max_servers = parse_positive_usize("MAX_SERVERS", v)?;
        }
        if let Some(v) = env_get("MAX_SERVERS_PER_IP").filter(|s| !s.trim().is_empty()) {
            cfg.max_servers_per_ip = parse_positive_usize("MAX_SERVERS_PER_IP", v)?;
        }
        if let Some(v) = env_get("HEARTBEAT_MIN_INTERVAL_SECS").filter(|s| !s.trim().is_empty()) {
            cfg.heartbeat_min_interval_secs = parse_u64("HEARTBEAT_MIN_INTERVAL_SECS", v)?;
        }
        if let Some(v) = env_get("LIST_RATE_PER_MIN").filter(|s| !s.trim().is_empty()) {
            cfg.list_rate_per_min = parse_positive_u32("LIST_RATE_PER_MIN", v)?;
        }
        if let Some(v) = env_get("LIST_BURST").filter(|s| !s.trim().is_empty()) {
            cfg.list_burst = parse_positive_u32("LIST_BURST", v)?;
        }
        if let Some(v) = env_get("MAX_PLAYERS_LIMIT").filter(|s| !s.trim().is_empty()) {
            cfg.max_players_limit = parse_max_players("MAX_PLAYERS_LIMIT", v)?;
        }

        let mut i = 0;
        while i < args.len() {
            let arg = args[i].as_str();
            if arg == "-h" || arg == "--help" {
                return Ok(ParseOutcome::Help(usage_text()));
            }
            if arg == "-V" || arg == "--version" {
                return Ok(ParseOutcome::Version(format!(
                    "{} {}",
                    env!("CARGO_PKG_NAME"),
                    env!("CARGO_PKG_VERSION")
                )));
            }

            let (flag, inline_val) = match arg.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (arg, None),
            };

            let next_val = |i: &mut usize| -> Result<&str, String> {
                if let Some(v) = inline_val {
                    Ok(v)
                } else {
                    *i += 1;
                    args.get(*i)
                        .map(String::as_str)
                        .ok_or_else(|| format!("missing value for flag '{flag}'"))
                }
            };

            match flag {
                "--bind" => {
                    let v = next_val(&mut i)?;
                    cfg.bind_addr = parse_bind_addr(v)?;
                }
                "--trusted-proxy" => {
                    let v = next_val(&mut i)?;
                    cfg.trusted_proxy = TrustedProxy::parse(v)?;
                }
                "--ttl-secs" => {
                    let v = next_val(&mut i)?;
                    cfg.entry_ttl_secs = parse_positive_u64("--ttl-secs", v)?;
                }
                "--max-servers" => {
                    let v = next_val(&mut i)?;
                    cfg.max_servers = parse_positive_usize("--max-servers", v)?;
                }
                "--max-servers-per-ip" => {
                    let v = next_val(&mut i)?;
                    cfg.max_servers_per_ip = parse_positive_usize("--max-servers-per-ip", v)?;
                }
                "--heartbeat-min-interval-secs" => {
                    let v = next_val(&mut i)?;
                    cfg.heartbeat_min_interval_secs =
                        parse_u64("--heartbeat-min-interval-secs", v)?;
                }
                "--list-rate-per-min" => {
                    let v = next_val(&mut i)?;
                    cfg.list_rate_per_min = parse_positive_u32("--list-rate-per-min", v)?;
                }
                "--list-burst" => {
                    let v = next_val(&mut i)?;
                    cfg.list_burst = parse_positive_u32("--list-burst", v)?;
                }
                "--max-players-limit" => {
                    let v = next_val(&mut i)?;
                    cfg.max_players_limit = parse_max_players("--max-players-limit", v)?;
                }
                other => {
                    return Err(format!(
                        "unknown argument '{other}' (run with --help for usage)"
                    ));
                }
            }
            i += 1;
        }

        Ok(ParseOutcome::Config(cfg))
    }
}

fn parse_bind_addr(s: &str) -> Result<SocketAddr, String> {
    s.trim()
        .parse::<SocketAddr>()
        .map_err(|e| format!("invalid bind address '{s}': {e}"))
}

fn parse_u64(name: &str, s: &str) -> Result<u64, String> {
    s.trim()
        .parse::<u64>()
        .map_err(|_| format!("invalid integer for {name}: '{s}'"))
}

fn parse_positive_u64(name: &str, s: &str) -> Result<u64, String> {
    let n = parse_u64(name, s)?;
    if n == 0 {
        return Err(format!("{name} must be > 0"));
    }
    Ok(n)
}

fn parse_positive_usize(name: &str, s: &str) -> Result<usize, String> {
    let n = s
        .trim()
        .parse::<usize>()
        .map_err(|_| format!("invalid integer for {name}: '{s}'"))?;
    if n == 0 {
        return Err(format!("{name} must be > 0"));
    }
    Ok(n)
}

fn parse_positive_u32(name: &str, s: &str) -> Result<u32, String> {
    let n = s
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("invalid integer for {name}: '{s}'"))?;
    if n == 0 {
        return Err(format!("{name} must be > 0"));
    }
    Ok(n)
}

fn parse_max_players(name: &str, s: &str) -> Result<u16, String> {
    let n = s
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("invalid integer for {name}: '{s}'"))?;
    if n == 0 || n > 64 {
        return Err(format!("{name} must be between 1 and 64"));
    }
    Ok(n)
}

pub fn usage_text() -> String {
    let ver = env!("CARGO_PKG_VERSION");
    format!(
        concat!(
            "gottwoapples-master {ver}\n",
            "Public server list service for GotTwoApples MP.\n",
            "\n",
            "USAGE:\n",
            "    gottwoapples-master [OPTIONS]\n",
            "\n",
            "OPTIONS (override environment variables):\n",
            "    --bind <IP:PORT>                    Bind address [env: BIND_ADDR, default: {bind}]\n",
            "    --trusted-proxy <SPEC>              Honour X-Forwarded-For from matching proxy peer\n",
            "                                        (none|loopback|any|IP|CIDR[,...]) [env: TRUSTED_PROXY, default: none]\n",
            "    --ttl-secs <N>                      Entry expiry seconds [env: ENTRY_TTL_SECS, default: {ttl}]\n",
            "    --max-servers <N>                   Global max listed servers [env: MAX_SERVERS, default: {max_srv}]\n",
            "    --max-servers-per-ip <N>            Max active servers per IP [env: MAX_SERVERS_PER_IP, default: {max_ip}]\n",
            "    --heartbeat-min-interval-secs <N>   Min seconds between heartbeats per server_id\n",
            "                                        [env: HEARTBEAT_MIN_INTERVAL_SECS, default: {hb_int}]\n",
            "    --list-rate-per-min <N>             GET /v1/servers sustained requests/min/IP\n",
            "                                        [env: LIST_RATE_PER_MIN, default: {list_rpm}]\n",
            "    --list-burst <N>                    GET /v1/servers burst per IP [env: LIST_BURST, default: {list_burst}]\n",
            "    --max-players-limit <N>             Upper bound on max_players (1..=64)\n",
            "                                        [env: MAX_PLAYERS_LIMIT, default: {max_players}]\n",
            "    -h, --help                          Show this help message\n",
            "    -V, --version                       Show version\n",
        ),
        ver = ver,
        bind = DEFAULT_BIND_ADDR,
        ttl = DEFAULT_ENTRY_TTL_SECS,
        max_srv = DEFAULT_MAX_SERVERS,
        max_ip = DEFAULT_MAX_SERVERS_PER_IP,
        hb_int = DEFAULT_HEARTBEAT_MIN_INTERVAL_SECS,
        list_rpm = DEFAULT_LIST_RATE_PER_MIN,
        list_burst = DEFAULT_LIST_BURST,
        max_players = DEFAULT_MAX_PLAYERS_LIMIT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_proxy_parsing_and_matching() {
        assert_eq!(TrustedProxy::parse("").unwrap(), TrustedProxy::None);
        assert_eq!(TrustedProxy::parse("false").unwrap(), TrustedProxy::None);
        assert_eq!(
            TrustedProxy::parse("loopback").unwrap(),
            TrustedProxy::Loopback
        );
        assert_eq!(TrustedProxy::parse("true").unwrap(), TrustedProxy::Any);

        let list = TrustedProxy::parse("127.0.0.1, ::1, 172.16.0.0/12").unwrap();
        assert!(list.trusts("127.0.0.1".parse().unwrap()));
        assert!(list.trusts("::ffff:127.0.0.1".parse().unwrap()));
        assert!(list.trusts("::1".parse().unwrap()));
        assert!(list.trusts("172.20.5.9".parse().unwrap()));
        assert!(!list.trusts("192.168.1.1".parse().unwrap()));
        assert!(!list.trusts("8.8.8.8".parse().unwrap()));

        assert!(TrustedProxy::parse("10.0.0.1/33").is_err());
        assert!(TrustedProxy::parse("not-an-ip").is_err());
    }

    #[test]
    fn cli_overrides_env() {
        let env = vec![
            ("BIND_ADDR".to_string(), "0.0.0.0:9000".to_string()),
            ("MAX_SERVERS".to_string(), "500".to_string()),
            ("TRUSTED_PROXY".to_string(), "127.0.0.1".to_string()),
        ];
        let args = vec![
            "--bind=127.0.0.1:7777".to_string(),
            "--max-servers".to_string(),
            "1500".to_string(),
        ];
        let ParseOutcome::Config(cfg) = Config::parse_from(&env, &args).unwrap() else {
            panic!("expected Config");
        };
        assert_eq!(cfg.bind_addr, "127.0.0.1:7777".parse().unwrap());
        assert_eq!(cfg.max_servers, 1500);
        assert!(cfg.trusted_proxy.trusts("127.0.0.1".parse().unwrap()));
        assert!(!cfg.trusted_proxy.trusts("10.0.0.1".parse().unwrap()));
    }
}
