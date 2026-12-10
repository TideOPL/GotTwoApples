// SPDX-License-Identifier: GPL-3.0-or-later
//! `gottwoapples-server`: the dedicated co-op server for GotTwoApples. Double-click it, or run
//! `gottwoapples-server --port 7788 --name "My Server"`. Settings live in `gottwoapples-server.ini`
//! next to it (or legacy `tides-server.ini` if missing).
//! A game that hosts its own server uses `gottwoapples_server::start` instead (no console).

use std::io::BufRead;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

use gottwoapples_server::config::{self, Config};
use gottwoapples_server::{Event, local_addresses, run};

const USAGE: &str = "\
gottwoapples-server: dedicated co-op server for GotTwoApples

  gottwoapples-server [--config FILE] [--port N] [--name NAME] [--tunnel | --no-tunnel]

Settings come from gottwoapples-server.ini next to this program (written on the first run;
falls back to an existing legacy config if missing), then from these options. Type `help` once it
is running for the commands.";

fn hold_window_open() {
    eprintln!("\nPress Enter to close.");
    let _ = std::io::stdin().lock().read_line(&mut String::new());
}

fn main() {
    let mut ini = config::default_ini_path();
    let mut overrides: Vec<(&str, String)> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = |what: &str| {
            args.next().unwrap_or_else(|| {
                eprintln!("{a} needs {what}\n\n{USAGE}");
                std::process::exit(2);
            })
        };
        match a.as_str() {
            "--config" | "-c" => ini = value("a file").into(),
            "--port" | "-p" => overrides.push(("port", value("a port number"))),
            "--name" | "-n" => overrides.push(("name", value("a name"))),
            "--tunnel" => overrides.push(("tunnel", "true".into())),
            "--no-tunnel" => overrides.push(("tunnel", "false".into())),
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

    let (mut cfg, ini_used, used_legacy, problems): (Config, _, _, _) =
        Config::load_or_create_with_legacy(&ini);
    if used_legacy {
        println!(
            "Note: {} not found; reading legacy {} instead.",
            config::CONFIG_FILE_NAME,
            ini_used.display()
        );
    }
    for p in problems {
        eprintln!("{}: {p} (ignored)", ini_used.display());
    }
    for (k, v) in overrides {
        if let Err(e) = cfg.set(k, &v) {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
    if cfg.tunnel {
        let url_file = ini_used
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join(gottwoapples_server::tunnel::TUNNEL_URL_FILE_NAME))
            .unwrap_or_else(|| gottwoapples_server::tunnel::TUNNEL_URL_FILE_NAME.into());
        cfg.tunnel_url_file = Some(url_file);
    }

    let (cmd_tx, cmd_rx) = mpsc::channel::<String>();
    let (ev_tx, ev_rx) = mpsc::channel::<Event>();
    let stop = Arc::new(AtomicBool::new(false));
    let net = {
        let cfg = cfg.clone();
        let stop = stop.clone();
        std::thread::spawn(move || run(cfg, cmd_rx, ev_tx, stop))
    };
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if cmd_tx.send(line).is_err() {
                break;
            }
        }
    });

    for ev in ev_rx {
        match ev {
            Event::Ready { port, v4, v6 } => {
                println!("GotTwoApples server \"{}\" is running.", cfg.name);
                println!("  Settings: {}", ini_used.display());
                println!("  Players:  up to {}   World: {}   Stream radius: {} m", cfg.max_players, cfg.world.name(), cfg.stream_radius);
                println!("  Protocol: co-op v{} (players need a GotTwoApples of the same version)", gottwoapples_coop_proto::COOP_PROTO_VER);
                println!();
                println!("How friends join (trainer: Testing > Online > Join Server...):");
                println!("  On this PC:            127.0.0.1:{port}");
                let (lan4, pub6) = local_addresses();
                if let (true, Some(ip)) = (v4, lan4) {
                    println!("  Same home network:     {ip}:{port}");
                }
                if cfg.tunnel {
                    println!("  Over the internet:     starting Cloudflare Tunnel (your public IP stays hidden; URL follows)...");
                } else {
                    if v4 && cfg.upnp {
                        println!("  Over the internet:     asking your router to open UDP port {port}... (the address follows)");
                    } else if v4 {
                        println!("  Over the internet:     <your public IP>:{port}  (forward UDP port {port} on your router to this PC;");
                        println!("                         or set upnp = true in the .ini to have the server ask the router)");
                    }
                    if let (true, Some(ip)) = (v6, pub6) {
                        println!("  Over the internet, IPv6: [{ip}]:{port}  (no forwarding if your router lets it in)");
                    }
                }
                println!();
                println!("Type help for commands, status for the address friends join at, stop to shut down.");
            }
            Event::Line(l) => println!("{l}"),
            Event::Stopped => break,
        }
    }
    match net.join() {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            eprintln!("Could not start the server on port {}: {e}", cfg.port);
            eprintln!("Is another server already using it? Pick another with --port or in the .ini.");
            hold_window_open();
            std::process::exit(1);
        }
        Err(_) => {
            eprintln!("The server stopped unexpectedly.");
            hold_window_open();
            std::process::exit(1);
        }
    }
}
