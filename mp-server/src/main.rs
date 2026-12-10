// SPDX-License-Identifier: GPL-3.0-or-later
//! Standalone dedicated server executable `gottwoapples-mp-server` for GotTwoApples MP v3.
//!
//! Logs to `stdout` without opening files per line. Supports both CLI flags and an optional
//! `gottwoapples-mp-server.ini` configuration file beside the executable.

use std::io::BufRead;
use std::path::PathBuf;

use gottwoapples_mp_proto::{MP_VERSION, PROTO_VERSION};
use gottwoapples_mp_server::config::{self, Config};
use gottwoapples_mp_server::{LogLevel, Logger, local_addresses, start, tunnel};

const USAGE: &str = "\
gottwoapples-mp-server: GotTwoApples MP v3 dedicated server

Usage:
  gottwoapples-mp-server [OPTIONS]

Options:
  --config, -c <FILE>        Path to INI config file (default: gottwoapples-mp-server.ini next to exe)
  --port, -p <PORT>          UDP port to listen on (default: 27460)
  --name, -n <NAME>          Public server name
  --host-name <NAME>         Fixed host player display name
  --max-players, -m <N>      Maximum players (1..=64, default: 8)
  --public / --private       Advertise server as public or private in INFO queries
  --tunnel / --no-tunnel     Enable or disable Cloudflare Tunnel + WSS bridge
  --cloudflared <PATH>       Explicit path to cloudflared binary
  --upnp / --no-upnp         Enable or disable optional UPnP UDP port mapping
  --help, -h                 Show this help message

Interactive commands while running:
  status | players | kick <id|name> [reason] | stop | help";

fn main() {
    let mut ini_path: Option<PathBuf> = None;
    let mut overrides: Vec<(&'static str, String)> = Vec::new();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut take_val = |what: &str| {
            args.next().unwrap_or_else(|| {
                eprintln!("{arg} requires {what}\n\n{USAGE}");
                std::process::exit(2);
            })
        };
        match arg.as_str() {
            "--config" | "-c" => ini_path = Some(PathBuf::from(take_val("a file path"))),
            "--port" | "-p" => overrides.push(("port", take_val("a port number"))),
            "--name" | "-n" => overrides.push(("name", take_val("a server name"))),
            "--host-name" => overrides.push(("host_name", take_val("a host name"))),
            "--max-players" | "-m" => overrides.push(("max_players", take_val("a player count"))),
            "--public" => overrides.push(("public", "true".into())),
            "--private" => overrides.push(("public", "false".into())),
            "--tunnel" => overrides.push(("tunnel", "true".into())),
            "--no-tunnel" => overrides.push(("tunnel", "false".into())),
            "--cloudflared" => overrides.push(("cloudflared", take_val("a binary path"))),
            "--upnp" => overrides.push(("upnp", "true".into())),
            "--no-upnp" => overrides.push(("upnp", "false".into())),
            "--help" | "-h" | "/?" => {
                println!("{USAGE}");
                return;
            }
            other => {
                eprintln!("Unknown option: {other}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    let ini = ini_path.unwrap_or_else(config::default_ini_path);
    let (mut cfg, problems) = if ini.is_file() {
        Config::load_or_create(&ini)
    } else {
        (Config::default(), Vec::new())
    };
    for p in problems {
        println!("[WARN] {}: {p} (ignored)", ini.display());
    }

    for (k, v) in overrides {
        if let Err(e) = cfg.set(k, &v) {
            eprintln!("Invalid option {k}: {e}");
            std::process::exit(2);
        }
    }

    if cfg.tunnel && cfg.tunnel_url_file.is_none() {
        let url_file = ini
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join(tunnel::TUNNEL_URL_FILE_NAME))
            .unwrap_or_else(|| PathBuf::from(tunnel::TUNNEL_URL_FILE_NAME));
        cfg.tunnel_url_file = Some(url_file);
    }

    cfg.logger = Logger::with_callback(|level, msg| {
        if level != LogLevel::Debug {
            println!("[{}] {msg}", level.as_str());
        }
    });

    let handle = match start(cfg) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Failed to start GotTwoApples MP server: {e}");
            std::process::exit(1);
        }
    };

    let info = handle.info();
    let (v4, v6) = handle.listening();
    let (lan4, pub6) = local_addresses();
    println!(
        "GotTwoApples MP v{MP_VERSION} (proto v{PROTO_VERSION}) server \"{}\" is ready.",
        info.name
    );
    println!("  Local UDP:   127.0.0.1:{}", info.port);
    if let (true, Some(ip)) = (v4, lan4) {
        println!("  LAN UDP:     {ip}:{}", info.port);
    }
    if let (true, Some(ip)) = (v6, pub6) {
        println!("  IPv6 UDP:    [{ip}]:{}", info.port);
    }
    if let Some(ws_port) = info.ws_port {
        println!("  WS bridge:   127.0.0.1:{ws_port}");
    }
    if info.uses_tunnel {
        println!("  Tunnel:      {}", handle.tunnel_status().describe());
    }
    println!("Type 'help' for commands, 'stop' to shut down.");

    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(3, char::is_whitespace);
        let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
        match cmd.as_str() {
            "help" | "?" => {
                println!("Commands: status, players, kick <id|name> [reason], stop");
            }
            "status" => {
                let info = handle.info();
                println!(
                    "Server \"{}\" | host=\"{}\" | {}/{} players | port={} | tunnel={}",
                    info.name,
                    info.host_name,
                    info.players,
                    info.max_players,
                    info.port,
                    handle.tunnel_status().describe()
                );
            }
            "players" | "list" => {
                let roster = handle.roster();
                if roster.is_empty() {
                    println!("No players connected.");
                } else {
                    for p in roster {
                        println!("  #{} {} ({} ms)", p.player_id, p.name, p.ping_ms);
                    }
                }
            }
            "kick" => {
                let Some(target) = parts.next() else {
                    println!("Usage: kick <id|name> [reason]");
                    continue;
                };
                let reason = parts.next().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
                if let Ok(id) = target.parse::<u16>() {
                    handle.kick(id, reason);
                } else {
                    handle.kick_by_name(target, reason);
                }
            }
            "stop" | "quit" | "exit" => break,
            other => println!("Unknown command: {other} (type 'help')"),
        }
    }

    if let Err(e) = handle.stop() {
        eprintln!("Error stopping server: {e}");
        std::process::exit(1);
    }
}
