// SPDX-License-Identifier: GPL-3.0-or-later
//! Built-in performance profiler.
//!
//! Times every frame (from one swapchain Present to the next) and each piece of work the trainer
//! does in it, and counts the expensive game calls made. Every 5 seconds a summary line goes to
//! `GotTwoApples/profile.log`; every hitch (a frame over 50 ms) gets its own line saying what
//! the trainer was doing in that frame, so a slow game can be told apart from a slow trainer.
//!
//! Off, it costs one atomic load per measured spot.

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Timed pieces of work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Sect {
    /// The trainer's whole tick on the game's main thread.
    MainTick,
    /// Co-op, all of it (part of `MainTick`).
    Coop,
    /// Co-op network: sending, receiving, smoothing positions.
    CoopNet,
    /// Co-op: moving, seating and arming the other players.
    CoopPlayers,
    /// Co-op: setting the clock and weather.
    CoopWorld,
    /// Drawing the trainer's overlay at Present, all of it.
    Overlay,
    /// Part of `Overlay`: waiting for the graphics card to finish the previous overlay.
    OverlayGpuWait,
    /// Part of `Overlay`: drawing the menu, HUD and nametags.
    OverlayDraw,
    /// Reading game memory (and the remaining `VirtualQuery` checks), on any thread.
    MemoryChecks,
}

const SECTS: usize = 9;
const SECT_NAMES: [&str; SECTS] = [
    "trainer tick",
    "co-op",
    "co-op network",
    "co-op players",
    "co-op clock/weather",
    "overlay",
    "overlay gpu wait",
    "overlay draw",
    "memory reads",
];

/// Counted calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Count {
    Teleport,
    SetVelocity,
    WalkOrder,
    PersonSpawned,
    CarSpawned,
    ClockSet,
    WeatherSet,
    SeatChange,
}

const COUNTS: usize = 8;
const COUNT_NAMES: [&str; COUNTS] = [
    "teleports",
    "velocity sets",
    "walk orders",
    "people spawned",
    "cars spawned",
    "clock sets",
    "weather sets",
    "seat changes",
];

static ENABLED: AtomicBool = AtomicBool::new(false);
static SHOW: AtomicBool = AtomicBool::new(false);

struct Acc {
    count: AtomicU64,
    total_ns: AtomicU64,
    max_ns: AtomicU64,
    /// Total since the last Present, for hitch lines.
    frame_ns: AtomicU64,
}

#[allow(clippy::declare_interior_mutable_const)]
const ACC0: Acc = Acc {
    count: AtomicU64::new(0),
    total_ns: AtomicU64::new(0),
    max_ns: AtomicU64::new(0),
    frame_ns: AtomicU64::new(0),
};
static ACCS: [Acc; SECTS] = [ACC0; SECTS];

#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);
static COUNTERS: [AtomicU64; COUNTS] = [ZERO; COUNTS];
static FRAME_COUNTERS: [AtomicU64; COUNTS] = [ZERO; COUNTS];

/// Other players shown, set by co-op each tick (for the summary).
static PLAYERS_SHOWN: AtomicU64 = AtomicU64::new(0);

const WINDOW: Duration = Duration::from_secs(5);
const HITCH_MS: f32 = 50.0;

struct FrameState {
    last_present: Option<Instant>,
    window_start: Instant,
    /// Frame times this window, in milliseconds.
    frames: Vec<f32>,
    hitch_lines: Vec<String>,
    latest: Vec<String>,
}

static FRAMES: Mutex<Option<FrameState>> = Mutex::new(None);

#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Whether the on-screen panel is wanted.
pub fn show_on_screen() -> bool {
    enabled() && SHOW.load(Ordering::Relaxed)
}

/// Turns the profiler (and its on-screen panel) on or off. Starting writes a header to the file.
pub fn set_enabled(on: bool, show: bool) {
    SHOW.store(show, Ordering::Relaxed);
    let was = ENABLED.swap(on, Ordering::AcqRel);
    if on && !was {
        reset_window(Instant::now());
        let mut g = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(FrameState {
            last_present: None,
            window_start: Instant::now(),
            frames: Vec::with_capacity(1024),
            hitch_lines: Vec::new(),
            latest: vec!["Profiler: measuring...".into()],
        });
        drop(g);
        write_lines(&[format!(
            "==== profiler started {} (summary every 5 s; times in ms; a hitch is a frame over {HITCH_MS:.0} ms) ====",
            clock_now()
        )]);
    }
}

fn reset_window(_now: Instant) {
    for a in &ACCS {
        a.count.store(0, Ordering::Relaxed);
        a.total_ns.store(0, Ordering::Relaxed);
        a.max_ns.store(0, Ordering::Relaxed);
    }
    for c in &COUNTERS {
        c.store(0, Ordering::Relaxed);
    }
}

/// Adds a measured duration.
#[inline]
pub fn record(s: Sect, d: Duration) {
    if !enabled() {
        return;
    }
    let ns = d.as_nanos().min(u128::from(u64::MAX)) as u64;
    let a = &ACCS[s as usize];
    a.count.fetch_add(1, Ordering::Relaxed);
    a.total_ns.fetch_add(ns, Ordering::Relaxed);
    a.max_ns.fetch_max(ns, Ordering::Relaxed);
    a.frame_ns.fetch_add(ns, Ordering::Relaxed);
}

/// Counts one call.
#[inline]
pub fn count(c: Count) {
    if enabled() {
        COUNTERS[c as usize].fetch_add(1, Ordering::Relaxed);
        FRAME_COUNTERS[c as usize].fetch_add(1, Ordering::Relaxed);
    }
}

pub fn set_players_shown(n: usize) {
    PLAYERS_SHOWN.store(n as u64, Ordering::Relaxed);
}

/// Times its own life (records on drop).
pub struct Scope(Sect, Instant);

impl Drop for Scope {
    fn drop(&mut self) {
        record(self.0, self.1.elapsed());
    }
}

/// Starts timing `s`, or `None` (nothing to do) when the profiler is off.
#[inline]
pub fn scope(s: Sect) -> Option<Scope> {
    enabled().then(|| Scope(s, Instant::now()))
}

/// Called once per swapchain Present.
pub fn note_present() {
    if !enabled() {
        return;
    }
    let now = Instant::now();
    let mut g = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(st) = g.as_mut() else {
        return;
    };
    // What the trainer did since the last Present.
    let frame_sect: [u64; SECTS] = std::array::from_fn(|i| ACCS[i].frame_ns.swap(0, Ordering::Relaxed));
    let frame_counts: [u64; COUNTS] = std::array::from_fn(|i| FRAME_COUNTERS[i].swap(0, Ordering::Relaxed));
    if let Some(prev) = st.last_present {
        let ms = now.duration_since(prev).as_secs_f32() * 1000.0;
        st.frames.push(ms);
        if ms >= HITCH_MS && st.hitch_lines.len() < 40 {
            let mut line = format!("{} hitch {ms:.0} ms |", clock_now());
            for (i, ns) in frame_sect.iter().enumerate() {
                if *ns >= 50_000 {
                    let _ = write!(line, " {} {:.2}", SECT_NAMES[i], *ns as f32 / 1e6);
                }
            }
            let events: Vec<String> = frame_counts
                .iter()
                .enumerate()
                .filter(|(_, n)| **n > 0)
                .map(|(i, n)| format!("{} {n}", COUNT_NAMES[i]))
                .collect();
            if !events.is_empty() {
                let _ = write!(line, " | {}", events.join(", "));
            }
            let trainer_ms = (frame_sect[Sect::MainTick as usize] + frame_sect[Sect::Overlay as usize]) as f32 / 1e6;
            let _ = write!(
                line,
                " | {}",
                if trainer_ms >= ms * 0.5 { "the trainer caused most of it" } else { "the trainer was not the cause" }
            );
            st.hitch_lines.push(line);
        }
    }
    st.last_present = Some(now);
    if now.duration_since(st.window_start) < WINDOW {
        return;
    }
    let secs = now.duration_since(st.window_start).as_secs_f32();
    st.window_start = now;
    let mut frames = std::mem::take(&mut st.frames);
    let hitches = std::mem::take(&mut st.hitch_lines);
    frames.sort_by(f32::total_cmp);
    let n = frames.len().max(1);
    let avg = frames.iter().sum::<f32>() / n as f32;
    let p99 = frames.get((n * 99 / 100).min(n.saturating_sub(1))).copied().unwrap_or(0.0);
    let worst = frames.last().copied().unwrap_or(0.0);
    let hitch_count = frames.iter().filter(|&&f| f >= HITCH_MS).count();
    let fps = frames.len() as f32 / secs;

    let sect = |s: Sect| {
        let a = &ACCS[s as usize];
        let c = a.count.load(Ordering::Relaxed);
        let total = a.total_ns.load(Ordering::Relaxed) as f32 / 1e6;
        let max = a.max_ns.load(Ordering::Relaxed) as f32 / 1e6;
        // Per frame on average, and the worst single run.
        (total / frames.len().max(1) as f32, max, c)
    };
    let (tick_avg, tick_max, ticks) = sect(Sect::MainTick);
    let (coop_avg, coop_max, _) = sect(Sect::Coop);
    let (net_avg, net_max, _) = sect(Sect::CoopNet);
    let (pl_avg, pl_max, _) = sect(Sect::CoopPlayers);
    let (wo_avg, wo_max, _) = sect(Sect::CoopWorld);
    let (ov_avg, ov_max, ov_n) = sect(Sect::Overlay);
    let (gw_avg, gw_max, _) = sect(Sect::OverlayGpuWait);
    let (dr_avg, dr_max, _) = sect(Sect::OverlayDraw);
    let (mem_avg, mem_max, mem_n) = sect(Sect::MemoryChecks);
    let counts: Vec<String> = COUNTERS
        .iter()
        .enumerate()
        .map(|(i, c)| (i, c.load(Ordering::Relaxed)))
        .filter(|(_, n)| *n > 0)
        .map(|(i, n)| format!("{} {n}", COUNT_NAMES[i]))
        .collect();
    reset_window(now);

    let summary = format!(
        "{} | {fps:.0} fps, frame avg {avg:.1} / 1% worst {p99:.1} / worst {worst:.0} ms, hitches {hitch_count} \
         | trainer tick {tick_avg:.2} (max {tick_max:.2}, {ticks} ticks) \
         | co-op {coop_avg:.2} (max {coop_max:.2}): network {net_avg:.2} (max {net_max:.2}), players {pl_avg:.2} (max {pl_max:.2}), clock/weather {wo_avg:.2} (max {wo_max:.2}) \
         | overlay {ov_avg:.2} (max {ov_max:.2}, drawn {ov_n}x): gpu wait {gw_avg:.2} (max {gw_max:.2}), draw {dr_avg:.2} (max {dr_max:.2}) \
         | memory reads {mem_avg:.2} (max {mem_max:.2}, {mem_n} calls, {:.1} us each) \
         | players shown {} | {}",
        clock_now(),
        if mem_n > 0 { mem_avg * frames.len().max(1) as f32 * 1000.0 / mem_n as f32 } else { 0.0 },
        PLAYERS_SHOWN.load(Ordering::Relaxed),
        if counts.is_empty() { "no game calls".into() } else { counts.join(", ") },
    );
    let mut lines = hitches;
    lines.push(summary);
    st.latest = vec![
        format!("PROFILER  {fps:.0} FPS  avg {avg:.1} ms  1% {p99:.1} ms  hitches {hitch_count}"),
        format!("trainer {tick_avg:.2} ms/frame (max {tick_max:.1})  co-op {coop_avg:.2} (max {coop_max:.1})"),
        format!("co-op: net {net_avg:.2}  players {pl_avg:.2}  clock/weather {wo_avg:.2}"),
        format!("overlay {ov_avg:.2} ms/frame (max {ov_max:.1})  gpu wait {gw_avg:.2}  draw {dr_avg:.2}"),
        format!("memory reads {mem_avg:.2} ms/frame ({mem_n} calls)"),
    ];
    drop(g);
    write_lines(&lines);
}

/// The latest summary, for the on-screen panel.
pub fn latest_lines() -> Vec<String> {
    FRAMES
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.latest.clone()))
        .unwrap_or_default()
}

fn write_lines(lines: &[String]) {
    if cfg!(test) {
        return;
    }
    let path = crate::config::resolve_stuff_dir().join("profile.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        for l in lines {
            let _ = writeln!(f, "{l}");
        }
    }
}

/// Local time of day, as the PC clock shows it.
fn clock_now() -> String {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            millis: u16,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLocalTime(t: *mut SystemTime);
        }
        let mut t = SystemTime::default();
        // SAFETY: fills a plain stack struct.
        unsafe { GetLocalTime(&mut t) };
        format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second)
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_is_free_when_off_and_records_when_on() {
        set_enabled(false, false);
        assert!(scope(Sect::Coop).is_none());
        set_enabled(true, false);
        {
            let _s = scope(Sect::CoopNet);
            std::thread::sleep(Duration::from_millis(2));
        }
        count(Count::Teleport);
        assert!(ACCS[Sect::CoopNet as usize].total_ns.load(Ordering::Relaxed) >= 1_000_000);
        assert_eq!(COUNTERS[Count::Teleport as usize].load(Ordering::Relaxed), 1);
        note_present();
        note_present();
        set_enabled(false, false);
    }
}
