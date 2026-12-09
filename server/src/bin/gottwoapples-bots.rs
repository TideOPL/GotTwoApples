// SPDX-License-Identifier: GPL-3.0-or-later
//! `gottwoapples-bots`: fake co-op players for testing sync without two people in the game.
//!
//! # Testing co-op with bots
//!
//! Start a server, then point bots at it:
//!
//! ```text
//! cargo +stable-x86_64-pc-windows-msvc run --release -p gottwoapples-server --bin gottwoapples-server -- --port 7788
//! cargo +stable-x86_64-pc-windows-msvc run --release -p gottwoapples-server --bin gottwoapples-bots -- --count 8 --loss 10 --seconds 10
//! ```
//!
//! Each bot is a full protocol v2 client on its own UDP socket: it joins, walks about (or drives,
//! for the `--drive` share of them), sends its actions and looks, and builds its view of the
//! others from snapshots the way the trainer does (a buffer per player and car, drawn 100 ms in
//! the past on the estimated server clock). Drivers register a car, drive laps, park and get out;
//! another driver then gets in and the server hands the car over. `--passengers N` has N of the
//! bots that do not drive ride along with a driver each (at the same spot, after parking a car of
//! their own 200 m away), reporting their seat as the trainer does from a flaky "game". `--loss`
//! and `--jitter` simulate a bad network on every bot's packets, both ways.
//!
//! Every second a status line shows how many bots are in, the players/cars each one sees, the
//! snapshots it gets and misses (`late` = arrived after a newer one), the round trip of its own
//! car states (`rtt`), how long one bot's state takes to reach another (`relay`), how often a
//! drawn frame ran past the newest state (`extrap`), how many cars each one simulates (`ctrl`),
//! hand-overs, refused seat claims and dropped bots. A summary follows at the end.
//!
//! The exit code is 0 when sync held up and 1 when it did not: a bot never joined or was dropped,
//! a bot never saw one of the others, a car had two controllers in one tick or someone in a
//! driver's seat was not the one simulating that car, a car showed up twice, an empty car was
//! passed back and forth between players, a passenger claimed (or was shown in) the driver's
//! seat, or actions and looks did not arrive intact. Bad options give 2. Leave a few seconds between runs against the same
//! server: it keeps a player's slot for 10 s after they vanish (the bots say `BYE`, so normally
//! the slots are freed at once).
//!
//! `server/tests/bots.rs` runs six bots against an in-process server with 10% loss and 30 ms
//! jitter as part of `cargo test`.

#[path = "../bots/mod.rs"]
#[allow(dead_code)]
mod bots;

use std::net::ToSocketAddrs;
use std::time::Duration;

use bots::BotsConfig;
use gottwoapples_coop_proto::client::random_u32;

const USAGE: &str = "\
gottwoapples-bots: fake co-op players that walk, drive and report sync quality

  gottwoapples-bots [--server ADDR:PORT] [--count N] [--loss PERCENT] [--jitter MS]
             [--seconds S] [--drive PERCENT] [--passengers N] [--seed N] [--name PREFIX]
             [--local-port N] [--traffic] [--police] [--old N] [--quiet]

  --server      the gottwoapples-server to join (default 127.0.0.1:7788)
  --count       how many bots (default 4; the server takes 8 players by default)
  --loss        share of packets lost each way, in percent (default 0)
  --jitter      packets are held back up to this many ms each way (default 0)
  --seconds     how long to run (default 30)
  --drive       share of bots that get in a car, in percent (default 50)
  --passengers  how many of the others ride along with a driver each (default 0)
  --old         the last N bots play builds from before player updates: they ask for none
                and send their state 20 times a second (default 0)
  --seed        repeat a run's movements and network losses (default random)
  --name        bot names are this and a number (default Bot)
  --local-port  the first bot's UDP port, the others count up (default any free port)
  --traffic     every bot shares traffic; the owner walks away at 40% of the run and back
                at 70%, and what followers get is checked against what owners sent
  --police      with --traffic: the second bot is wanted; its police units (cars with
                sirens and looks, officers) are shared with the others, who check them and
                shoot officers (the kills must come back)
  --quiet       no status line every second, only the summary

Exit code: 0 sync held up, 1 problems found (listed in the summary), 2 bad options.";

fn fail(msg: &str) -> ! {
    eprintln!("{msg}\n\n{USAGE}");
    std::process::exit(2);
}

fn parse_args() -> BotsConfig {
    let mut cfg = BotsConfig { seed: u64::from(random_u32()), ..BotsConfig::default() };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--help" || a == "-h" {
            println!("{USAGE}");
            std::process::exit(0);
        }
        if a == "--quiet" || a == "-q" {
            cfg.status_every = None;
            continue;
        }
        if a == "--traffic" {
            cfg.traffic = true;
            continue;
        }
        if a == "--police" {
            cfg.traffic = true;
            cfg.police = true;
            continue;
        }
        let v = args.next().unwrap_or_else(|| fail(&format!("{a} needs a value")));
        let num = |what: &str, lo: f64, hi: f64| -> f64 {
            match v.parse::<f64>() {
                Ok(x) if (lo..=hi).contains(&x) => x,
                _ => fail(&format!("{a} must be {what} from {lo} to {hi}, not {v:?}")),
            }
        };
        match a.as_str() {
            "--server" | "-s" => {
                let addr = v
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut it| it.next())
                    .unwrap_or_else(|| fail(&format!("--server must be ADDR:PORT, as 127.0.0.1:7788, not {v:?}")));
                cfg.server = addr;
            }
            "--count" | "-n" => cfg.count = num("a whole number", 1.0, 255.0) as usize,
            "--loss" => cfg.loss_percent = num("a percentage", 0.0, 90.0) as f32,
            "--jitter" => cfg.jitter_ms = num("a number of ms", 0.0, 5000.0) as u32,
            "--seconds" | "-t" => cfg.seconds = num("a number of seconds", 1.0, 86_400.0) as f32,
            "--drive" => cfg.drive_percent = num("a percentage", 0.0, 100.0) as f32,
            "--passengers" => cfg.passengers = num("a whole number", 0.0, 255.0) as usize,
            "--old" => cfg.old_players = num("a whole number", 0.0, 255.0) as usize,
            "--seed" => cfg.seed = v.parse().unwrap_or_else(|_| fail("--seed must be a whole number")),
            "--name" => {
                if v.is_empty() || v.len() > 9 || !v.chars().all(|c| c.is_ascii_graphic()) {
                    fail("--name must be 1 to 9 letters or digits (the server keeps 12 characters)");
                }
                cfg.name = v;
            }
            "--local-port" => cfg.local_port = Some(num("a port", 1.0, 65_535.0) as u16),
            _ => fail(&format!("unknown option {a}")),
        }
    }
    if cfg.count > 1 && cfg.count as f64 * cfg.join_gap.as_secs_f64() > f64::from(cfg.seconds) {
        cfg.join_gap = Duration::from_secs_f32(cfg.seconds / 2.0 / cfg.count as f32);
    }
    cfg
}

fn main() {
    let cfg = parse_args();
    println!("seed {} (run again with --seed {} to repeat the movements and losses)", cfg.seed, cfg.seed);
    let report = match bots::run(&cfg, &mut |line| println!("{line}")) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("gottwoapples-bots: could not open the bots' sockets: {e}");
            std::process::exit(1);
        }
    };
    print!("{}", report.summary());
    std::process::exit(if report.ok() { 0 } else { 1 });
}
