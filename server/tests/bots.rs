//! Six bots against a server running in this process, over a bad network (10% of packets lost and
//! up to 30 ms of jitter, both ways): everyone must see everyone, every driven car must have
//! exactly one controller, and a car must change hands. The bots are the `tides-bots` program's
//! own code (`src/bots`).

#[path = "../src/bots/mod.rs"]
#[allow(dead_code)]
mod bots;

use std::net::SocketAddr;

use bots::{BotsConfig, run};
use tides_server::{Config, start};

/// A port from the range this machine set aside for tests (`HANGAR_PORT_BASE`), else any free one.
fn port(offset: u16) -> Option<u16> {
    std::env::var("HANGAR_PORT_BASE").ok().and_then(|b| b.parse::<u16>().ok()).map(|b| b + offset)
}

#[test]
fn six_bots_over_a_lossy_network_stay_in_sync() {
    let server = start(Config { port: port(13).unwrap_or(0), name: "Bot test".into(), ..Config::default() }).expect("start a server");
    let cfg = BotsConfig {
        server: SocketAddr::from(([127, 0, 0, 1], server.port())),
        count: 6,
        loss_percent: 10.0,
        jitter_ms: 30,
        seconds: 9.0,
        drive_percent: 50.0,
        seed: 20_261_208,
        local_port: port(14),
        // Short drives and walks, so cars change hands a few times in the run.
        drive_secs: (1.5, 2.5),
        walk_secs: (0.5, 1.0),
        ..BotsConfig::default()
    };
    let mut lines = Vec::new();
    let report = run(&cfg, &mut |l| lines.push(l.to_owned())).expect("open the bots' sockets");
    let summary = report.summary();
    println!("{}\n{summary}", lines.join("\n"));
    drop(server);

    assert!(report.ok(), "the bots found problems:\n{summary}");
    assert_eq!(report.drivers, 3);

    // Everyone joined and saw everyone.
    let ids: Vec<u16> = report.bots.iter().map(|b| b.stats.player_id.unwrap_or_else(|| panic!("{} never joined\n{summary}", b.name))).collect();
    for (b, &me) in report.bots.iter().zip(&ids) {
        for &other in ids.iter().filter(|&&o| o != me) {
            assert!(b.stats.seen_players.contains(&other), "{} never saw player {other}\n{summary}", b.name);
            assert!(b.stats.actions_from.contains(&other), "{} never got player {other}'s actions\n{summary}", b.name);
        }
        assert!(b.stats.snapshots > 50, "{} got only {} snapshots\n{summary}", b.name, b.stats.snapshots);
        assert!(b.stats.relay.n > 0, "{} measured no relay delay\n{summary}", b.name);
    }

    // Every driver's car got an id, and driven cars were checked: one controller each tick, the driver.
    assert_eq!(report.cars_registered, 3, "{summary}");
    assert!(report.driven_checks > 100, "only {} driven-car entries checked\n{summary}", report.driven_checks);
    assert!(report.controller_checks > 100, "{summary}");

    // A car changed hands: a bot got into a car another bot had parked and was made its controller,
    // and the others saw the controller change.
    assert!(report.handovers_done >= 1, "no hand-over happened\n{summary}");
    assert!(report.bots.iter().filter(|b| b.stats.handovers_seen > 0).count() >= 5, "{summary}");

    // The simulated network really was bad, and the bots still measured round trips.
    let lost: u64 = report.bots.iter().map(|b| b.lost.0 + b.lost.1).sum();
    assert!(lost > 100, "only {lost} packets lost\n{summary}");
    assert!(report.bots.iter().any(|b| b.stats.rtt.n > 0), "{summary}");
}
