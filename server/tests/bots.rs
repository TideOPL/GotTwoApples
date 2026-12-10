// SPDX-License-Identifier: GPL-3.0-or-later
//! Six bots against a server running in this process, over a bad network (10% of packets lost and
//! up to 30 ms of jitter, both ways): everyone must see everyone, every driven car must have
//! exactly one controller, and a car must change hands; player states are passed on at once to the
//! builds that ask, never to an older one. The bots are the `gottwoapples-bots` program's own code
//! (`src/bots`).

#[path = "../src/bots/mod.rs"]
#[allow(dead_code)]
mod bots;

use std::net::SocketAddr;

use bots::{BotsConfig, run};
use gottwoapples_server::{Config, start};

/// A port from the range this machine set aside for tests (`HANGAR_PORT_BASE`), else any free one.
fn port(offset: u16) -> Option<u16> {
    std::env::var("HANGAR_PORT_BASE").ok().and_then(|b| b.parse::<u16>().ok()).map(|b| b + offset)
}

#[test]
fn six_bots_over_a_lossy_network_stay_in_sync() {
    let server = start(Config { port: port(13).unwrap_or(0), name: "Bot test".into(), tunnel: false, upnp: false, ..Config::default() }).expect("start a server");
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
        // The last bot plays a build from before player updates.
        old_players: 1,
        ..BotsConfig::default()
    };
    let mut lines = Vec::new();
    let report = run(&cfg, &mut |l| lines.push(l.to_owned())).expect("open the bots' sockets");
    let summary = report.summary();
    println!("{}\n{summary}", lines.join("\n"));
    drop(server);

    assert!(report.ok(), "the bots found problems:\n{summary}");
    assert_eq!(report.drivers, 3);

    // Player states: this build's bots send 30 a second and get the others' passed on at once
    // (sooner than in the next snapshot); the older build sends 20 and gets none, only snapshots.
    let secs = report.elapsed.as_secs_f64();
    let (old, new): (Vec<_>, Vec<_>) = report.bots.iter().partition(|b| b.old_build);
    assert_eq!((old.len(), new.len()), (1, 5));
    let rate = |b: &bots::BotReport| b.stats.states_sent as f64 / secs;
    for b in &new {
        assert!(rate(b) > 24.0 && rate(b) < 33.0, "{} sent {:.1} states a second\n{summary}", b.name, rate(b));
        assert!(b.stats.updates as f64 > 20.0 * secs, "{} got {} player updates\n{summary}", b.name, b.stats.updates);
    }
    assert!(rate(old[0]) > 16.0 && rate(old[0]) < 22.0, "the older build sent {:.1} a second\n{summary}", rate(old[0]));
    assert_eq!(old[0].stats.updates, 0);
    let relay_new = new.iter().filter_map(|b| b.stats.relay.mean()).sum::<f64>() / new.len() as f64;
    let relay_old = old[0].stats.relay.mean().expect("the older build measured relays");
    assert!(relay_new + 10.0 < relay_old, "states passed on at once arrive sooner: {relay_new:.0} ms vs {relay_old:.0} ms\n{summary}");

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

/// Two bots at the same spot, over the same bad network: one drives all run, the other rides
/// beside it. The passenger first parked a car of its own 200 m away, so an empty car stands far
/// from two players who are always about as far from it as each other (what passed a car back and
/// forth every second in the first two-player test). The passenger reports its seat the way the
/// trainer does, from a "game" that often cannot say which seat it is in, now and then says it is
/// in no car, and misses that the driver drives: it never claims the wheel, the driver keeps
/// control all run, and the empty car is not passed back and forth.
#[test]
fn a_passenger_rides_along_over_a_lossy_network() {
    let server = start(Config { port: port(3).unwrap_or(0), name: "Ride test".into(), tunnel: false, upnp: false, ..Config::default() }).expect("start a server");
    let cfg = BotsConfig {
        server: SocketAddr::from(([127, 0, 0, 1], server.port())),
        count: 2,
        loss_percent: 10.0,
        jitter_ms: 30,
        seconds: 8.0,
        drive_percent: 50.0,
        passengers: 1,
        seed: 20_261_209,
        local_port: port(4),
        ..BotsConfig::default()
    };
    let mut lines = Vec::new();
    let report = run(&cfg, &mut |l| lines.push(l.to_owned())).expect("open the bots' sockets");
    let summary = report.summary();
    println!("{}
{summary}", lines.join("
"));
    drop(server);

    assert!(report.ok(), "the bots found problems:
{summary}");
    assert_eq!((report.drivers, report.passengers), (1, 1), "{summary}");
    // Both cars got an id (the driver's, and the one the passenger left 200 m away).
    assert_eq!(report.cars_registered, 2, "{summary}");
    // The passenger rode for most of the run, and the driven car was checked all along.
    assert!(report.ride_ticks > 60, "only {} ticks riding
{summary}", report.ride_ticks);
    assert!(report.driven_checks > 50, "only {} driven-car entries checked
{summary}", report.driven_checks);
    let lost: u64 = report.bots.iter().map(|b| b.lost.0 + b.lost.1).sum();
    assert!(lost > 20, "only {lost} packets lost
{summary}");
}

/// The same ride with the trainer's old passenger rule (a passenger only while someone else is
/// seen driving and the car is drawn, else the wheel): the run must fail on it.
#[test]
fn the_bots_catch_a_passenger_that_claims_the_wheel() {
    let server = start(Config { port: port(6).unwrap_or(0), name: "Ride test".into(), tunnel: false, upnp: false, ..Config::default() }).expect("start a server");
    let cfg = BotsConfig {
        server: SocketAddr::from(([127, 0, 0, 1], server.port())),
        count: 2,
        loss_percent: 10.0,
        jitter_ms: 30,
        seconds: 6.0,
        drive_percent: 50.0,
        passengers: 1,
        naive_passengers: true,
        seed: 20_261_209,
        local_port: port(7),
        status_every: None,
        ..BotsConfig::default()
    };
    let report = run(&cfg, &mut |_| {}).expect("open the bots' sockets");
    let summary = report.summary();
    drop(server);
    println!("{summary}");
    assert!(!report.ok(), "the old rule went unnoticed:
{summary}");
    assert!(report.problems.iter().any(|p| p.contains("claimed its driver's seat")), "{summary}");
    // The server turned every such claim down: the driver kept the car.
    assert!(!report.problems.iter().any(|p| p.contains("lost-control") || p.contains("when the server gave it to")), "{summary}");
}

/// Four bots sharing traffic over the same bad network (10% lost, up to 30 ms jitter, both ways):
/// one owns the group's traffic and reports a made-up street (more than the 16 cars and 12
/// pedestrians it may share); the others follow and check every car and pedestrian that arrives
/// against what the owner sent. At 40% of the run the owner walks 1 km away: another bot takes the
/// group over and reports the copies it was shown with their ids, so the others' copies keep their
/// ids. At 70% it comes back and follows the new owner. Never two owners near each other, never a
/// follower of a non-owner, never more than the budget or 10 lists a second.
#[test]
fn four_bots_share_traffic_and_hand_it_over_when_the_owner_leaves() {
    let server = start(Config { port: port(2).unwrap_or(0), name: "Traffic test".into(), tunnel: false, upnp: false, ..Config::default() }).expect("start a server");
    let cfg = BotsConfig {
        server: SocketAddr::from(([127, 0, 0, 1], server.port())),
        count: 4,
        loss_percent: 10.0,
        jitter_ms: 30,
        seconds: 14.0,
        drive_percent: 0.0,
        seed: 20_261_209,
        local_port: port(9),
        // Close together, so they are one group all run.
        spread: 30.0,
        traffic: true,
        ..BotsConfig::default()
    };
    let mut lines = Vec::new();
    let report = run(&cfg, &mut |l| lines.push(l.to_owned())).expect("open the bots' sockets");
    let summary = report.summary();
    println!("{}\n{summary}", lines.join("\n"));
    drop(server);

    assert!(report.ok(), "the bots found problems:\n{summary}");
    // Three followers for most of the run (two of this build, one older), ~10 lists or whole sets
    // a second each.
    assert!(report.traffic_lists > 150, "only {} traffic lists\n{summary}", report.traffic_lists);
    assert!(report.traffic_checked > 2000, "only {} records checked\n{summary}", report.traffic_checked);
    assert!(!report.traffic_kept.is_empty() && report.traffic_kept.iter().all(|k| *k >= 0.8), "{summary}");
    // Round 2 followers get updates of the near cars between sets, and kills make the round trip
    // (follower → server → owner → the owner's next set → follower), most of them.
    assert!(report.traffic_updates > 60, "only {} updates
{summary}", report.traffic_updates);
    assert!(report.traffic_kills_seen * 10 >= report.traffic_hits_sent * 6 && report.traffic_kills_seen >= 4, "{summary}");
    assert!(report.traffic_hits_got <= report.traffic_hits_sent, "a kill applied twice
{summary}");
    let lost: u64 = report.bots.iter().map(|b| b.lost.0 + b.lost.1).sum();
    assert!(lost > 50, "only {lost} packets lost\n{summary}");
}

/// Four bots sharing traffic over the same bad network, and the second one is wanted: it follows
/// the first one's traffic, and reports its own police units (three patrol cars with their sirens
/// and looks, four officers) as the trainer does. The others must get them as copies with the
/// right look and siren (never as anyone's traffic, never back to the wanted bot, never to the
/// older build), get the look of the traffic's own patrol cars, and their kills of officers must
/// reach the wanted bot and come back dead, under 10% loss and 30 ms jitter.
#[test]
fn a_wanted_bots_police_are_shared_with_the_others() {
    let server = start(Config { port: port(15).unwrap_or(0), name: "Police test".into(), tunnel: false, upnp: false, ..Config::default() }).expect("start a server");
    let cfg = BotsConfig {
        server: SocketAddr::from(([127, 0, 0, 1], server.port())),
        count: 4,
        loss_percent: 10.0,
        jitter_ms: 30,
        seconds: 12.0,
        drive_percent: 0.0,
        seed: 20_261_210,
        local_port: port(16),
        spread: 30.0,
        traffic: true,
        police: true,
        ..BotsConfig::default()
    };
    let mut lines = Vec::new();
    let report = run(&cfg, &mut |l| lines.push(l.to_owned())).expect("open the bots' sockets");
    let summary = report.summary();
    println!("{}
{summary}", lines.join("
"));
    drop(server);

    assert!(report.ok(), "the bots found problems:
{summary}");
    assert!(report.police_reports > 60, "{summary}");
    assert!(report.police_reports_as_follower > 20, "the wanted bot must keep its cops while following
{summary}");
    // Two bots of this build near it most of the run, ~10 sets a second each, despite the loss.
    assert!(report.police_sets > 80, "only {} dispatch sets
{summary}", report.police_sets);
    assert!(report.police_checked > 500, "only {} units checked
{summary}", report.police_checked);
    assert!(report.police_kills_seen >= 2 && report.police_hits_got <= report.police_hits_sent, "{summary}");
    let lost: u64 = report.bots.iter().map(|b| b.lost.0 + b.lost.1).sum();
    assert!(lost > 50, "only {lost} packets lost
{summary}");
}
