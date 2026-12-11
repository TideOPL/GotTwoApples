// SPDX-License-Identifier: GPL-3.0-or-later
//! MP profiler writing 5-second `mp_total`, `mp_overlay`, `sync_<name>`, and `net` (queue depth +
//! bytes in/out) summaries to `profile.log` (S5 §5.3 format) via the off-thread `mp-log` writer.
//!
//! When disabled, every recording entry point exits after a single relaxed `AtomicBool` load.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gottwoapples_game::budget::{
    DEFAULT_RING_CAPACITY, MpSection, Percentiles, SectionTimers, TimingRing, is_mp_caused_hitch,
};
use gottwoapples_game::mem::{VehFaultSample, recent_veh_faults, veh_total_faults};

use crate::logger::{LogHandle, format_local_hms};
use crate::net::{NetQueues, NetStatsSnapshot};

/// Interval between `profile.log` summary blocks (5 seconds per S5 §5.3).
pub const PROFILE_FLUSH_INTERVAL: Duration = Duration::from_secs(5);
const HITCH_THRESHOLD_MS: f64 = 50.0;
/// Fallback title image span (256 MiB) used to classify faulting addresses as
/// relative RVAs (`+0x...`) when an explicit PE `SizeOfImage` has not been set.
/// Covers `game_scarlett_master.exe` (~176 MiB) without colliding with heap/pool arenas.
pub const DEFAULT_TITLE_IMAGE_SIZE: u64 = 0x1000_0000;

/// Process-wide last observed title image base (updated from game-thread sync ticks)
/// used as a fallback when an [`MpProfiler`] instance has not been given an explicit base.
static GLOBAL_TITLE_BASE: AtomicU64 = AtomicU64::new(0);

/// Pointer to the process-wide `'static` [`MpProfiler`] registered by `runtime.rs` so
/// `PlayerSyncModule` can publish per-frame `pose_sync` counters with zero locks when disabled.
static ACTIVE_PROFILER_PTR: AtomicUsize = AtomicUsize::new(0);

/// Registers the process-wide `'static` [`MpProfiler`] for lock-free game-thread telemetry hooks.
#[inline]
pub fn register_active_profiler(prof: &'static MpProfiler) {
    ACTIVE_PROFILER_PTR.store(prof as *const MpProfiler as usize, Ordering::Release);
}

/// Publishes one frame's `pose_sync` telemetry (`us`, `copies_driven`, cumulative `skin_hits`,
/// and optional fallback `poses_in`/`poses_out` deltas when `NetQueues` are not attached) to the
/// active process-wide [`MpProfiler`]. Zero cost when profiling is disabled.
#[inline]
pub fn publish_pose_sync_frame(us: u32, copies_driven: u32, skin_hits_total: u64) {
    let ptr = ACTIVE_PROFILER_PTR.load(Ordering::Acquire);
    if ptr == 0 {
        return;
    }
    // SAFETY: registered strictly from a `&'static MpProfiler` (`OnceLock` in `runtime.rs`).
    let prof = unsafe { &*(ptr as *const MpProfiler) };
    if !prof.is_enabled() {
        return;
    }
    prof.record_pose_sync_frame(us, copies_driven, skin_hits_total);
}

/// Publishes the live title image base for profiler fault-address RVA formatting.
#[inline]
pub fn publish_title_base(base: u64) {
    if base != 0 {
        GLOBAL_TITLE_BASE.store(base, Ordering::Relaxed);
    }
}

/// Formats a single [`VehFaultSample`] for `profile.log`, printing `+0xRVA`
/// relative to `title_base` when inside `[title_base, title_base + image_size)`
/// and absolute `0xADDR` otherwise.
pub fn format_veh_fault_sample(
    sample: VehFaultSample,
    title_base: u64,
    image_size: u64,
) -> String {
    let rw = if sample.is_write { 'W' } else { 'R' };
    let span = if image_size != 0 {
        image_size
    } else {
        DEFAULT_TITLE_IMAGE_SIZE
    };
    if title_base != 0
        && sample.addr >= title_base
        && sample.addr < title_base.saturating_add(span)
    {
        format!("{rw}+0x{:X}", sample.addr - title_base)
    } else {
        format!("{rw}0x{:X}", sample.addr)
    }
}

struct ProfilerInner {
    sections: SectionTimers,
    sync_sections: Vec<(&'static str, TimingRing)>,
    pose_mirror: TimingRing,
    pose_sync: TimingRing,
    frame_us: TimingRing,
    last_frame_at: Option<Instant>,
    window_start: Instant,
    hitches: u32,
    mp_caused_hitches: u32,
    reads: u64,
    deferred: u64,
    last_veh_faults: u64,
    last_log_drops: u64,
    last_mp_total_us: u32,
    last_local_us: u32,
    last_mp_overlay_us: u32,
    net_queues: Option<Arc<NetQueues>>,
    last_net_bytes_in: u64,
    last_net_bytes_out: u64,
    last_net_poses_in: u64,
    last_net_poses_out: u64,
    last_net_pose_bytes_in: u64,
    last_net_pose_bytes_out: u64,
    last_net_in_drops: u64,
    last_net_out_drops: u64,
    pose_copies_driven: u32,
    pose_copies_max: u32,
    cur_pose_skin_hits: u64,
    last_pose_skin_hits: u64,
    scene_role: &'static str,
    scene_peers: usize,
    scratch: Vec<u32>,
}

impl ProfilerInner {
    fn new(now: Instant) -> Self {
        Self {
            sections: SectionTimers::new(DEFAULT_RING_CAPACITY),
            sync_sections: Vec::new(),
            pose_mirror: TimingRing::new(DEFAULT_RING_CAPACITY),
            pose_sync: TimingRing::new(DEFAULT_RING_CAPACITY),
            frame_us: TimingRing::new(DEFAULT_RING_CAPACITY),
            last_frame_at: None,
            window_start: now,
            hitches: 0,
            mp_caused_hitches: 0,
            reads: 0,
            deferred: 0,
            last_veh_faults: veh_total_faults(),
            last_log_drops: 0,
            last_mp_total_us: 0,
            last_local_us: 0,
            last_mp_overlay_us: 0,
            net_queues: None,
            last_net_bytes_in: 0,
            last_net_bytes_out: 0,
            last_net_poses_in: 0,
            last_net_poses_out: 0,
            last_net_pose_bytes_in: 0,
            last_net_pose_bytes_out: 0,
            last_net_in_drops: 0,
            last_net_out_drops: 0,
            pose_copies_driven: 0,
            pose_copies_max: 0,
            cur_pose_skin_hits: 0,
            last_pose_skin_hits: 0,
            scene_role: "idle",
            scene_peers: 0,
            scratch: Vec::with_capacity(DEFAULT_RING_CAPACITY),
        }
    }

    fn reset_window(
        &mut self,
        now: Instant,
        veh_faults_now: u64,
        log_drops_now: u64,
        net_now: Option<NetStatsSnapshot>,
    ) {
        self.sections.clear();
        for (_, ring) in &mut self.sync_sections {
            ring.clear();
        }
        self.pose_mirror.clear();
        self.pose_sync.clear();
        self.frame_us.clear();
        self.window_start = now;
        self.hitches = 0;
        self.mp_caused_hitches = 0;
        self.reads = 0;
        self.deferred = 0;
        self.last_veh_faults = veh_faults_now;
        self.last_log_drops = log_drops_now;
        self.pose_copies_max = self.pose_copies_driven;
        self.last_pose_skin_hits = self.cur_pose_skin_hits;
        if let Some(ns) = net_now {
            self.last_net_bytes_in = ns.bytes_in;
            self.last_net_bytes_out = ns.bytes_out;
            self.last_net_poses_in = ns.poses_in;
            self.last_net_poses_out = ns.poses_out;
            self.last_net_pose_bytes_in = ns.pose_bytes_in;
            self.last_net_pose_bytes_out = ns.pose_bytes_out;
            self.last_net_in_drops = ns.inbound_drops;
            self.last_net_out_drops = ns.outbound_drops;
        } else {
            self.last_net_bytes_in = 0;
            self.last_net_bytes_out = 0;
            self.last_net_poses_in = 0;
            self.last_net_poses_out = 0;
            self.last_net_pose_bytes_in = 0;
            self.last_net_pose_bytes_out = 0;
            self.last_net_in_drops = 0;
            self.last_net_out_drops = 0;
        }
    }
}

/// 5-second networked pose sync counters reported in `profile.log`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoseSyncWindowSummary {
    pub poses_in: u64,
    pub poses_out: u64,
    pub pose_bytes_in: u64,
    pub pose_bytes_out: u64,
    pub copies_driven: u32,
    pub skin_hits: u64,
}

/// 5-second network traffic and queue-depth delta reported in `profile.log`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetWindowSummary {
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub inbound_event_depth: usize,
    pub inbound_state_depth: usize,
    pub outbound_event_depth: usize,
    pub outbound_state_depth: usize,
    pub inbound_state_high_water: usize,
    pub outbound_state_high_water: usize,
    pub inbound_drops: u64,
    pub outbound_drops: u64,
}

/// Snapshot of a 5-second profiling window formatted into S5 §5.3 `profile.log` output.
#[derive(Clone, Debug)]
pub struct ProfileSummary {
    pub timestamp_hms: String,
    pub fps: f64,
    pub frame: Percentiles,
    pub hitches: u32,
    pub mp_caused_hitches: u32,
    pub mp_total: Percentiles,
    pub local: Percentiles,
    pub scan: Percentiles,
    pub peers: Percentiles,
    pub cars: Percentiles,
    pub peds: Percentiles,
    pub queue: Percentiles,
    pub net_xfer: Percentiles,
    pub mp_net: Percentiles,
    pub mp_overlay: Percentiles,
    pub pose_mirror: Percentiles,
    pub pose_sync: Percentiles,
    pub pose_sync_window: PoseSyncWindowSummary,
    pub sync_sections: Vec<(&'static str, Percentiles)>,
    pub net_window: NetWindowSummary,
    pub reads: u64,
    pub veh_faults: u64,
    pub recent_veh_faults: Vec<VehFaultSample>,
    pub title_base: u64,
    pub title_image_size: u64,
    pub mem_syscalls: u64,
    pub natives: u64,
    pub spawns: u64,
    pub despawns: u64,
    pub deferred: u64,
    pub log_drops: u64,
    pub scene_role: &'static str,
    pub scene_peers: usize,
}

impl ProfileSummary {
    /// Formats the summary block following `docs/research/mp2/s5-perf.md` §5.3, including
    /// full p50/p95/p99/max stats for `mp_total` and `mp_overlay`, per-module `sync_<name>`
    /// timings, and 5-second `net` queue depth + bytes in/out.
    pub fn format_s5(&self) -> String {
        let mut out = format!(
            "{ts} | {fps:.0} fps, frame p50 {fp50:.1} / p99 {fp99:.1} / max {fmax:.1} ms, hitches {h} (mp_caused {mh})\r\n\
             \x20 | mp_total p50 {tp50:.2} / p95 {tp95:.2} / p99 {tp99:.2} / max {tmax:.2} ms\r\n\
             \x20 | mp_overlay p50 {op50:.2} / p95 {op95:.2} / p99 {op99:.2} / max {omax:.2} ms\r\n\
             \x20 | breakdown(p50 ms): local {loc:.2}, scan {scn:.2}, peers {prs:.2}, cars {crs:.2}, peds {pds:.2}, queue {que:.2}, net_xfer {nx:.2}\r\n\
             \x20 | off_thread(p50/max ms): mp_net {np50:.2}/{nmax:.2}, mp_overlay {op50:.2}/{omax:.2}\r\n\
             \x20 | net(5s): bytes_in {bin}, bytes_out {bout}, q_depth in_ev={iev} in_st={ist}(max {ist_max}) out_ev={oev} out_st={ost}(max {ost_max}), drops in={idrop} out={odrop}\r\n",
            ts = self.timestamp_hms,
            fps = self.fps,
            fp50 = self.frame.p50_ms(),
            fp99 = self.frame.p99_ms(),
            fmax = self.frame.max_ms(),
            h = self.hitches,
            mh = self.mp_caused_hitches,
            tp50 = self.mp_total.p50_ms(),
            tp95 = self.mp_total.p95_ms(),
            tp99 = self.mp_total.p99_ms(),
            tmax = self.mp_total.max_ms(),
            op50 = self.mp_overlay.p50_ms(),
            op95 = self.mp_overlay.p95_ms(),
            op99 = self.mp_overlay.p99_ms(),
            omax = self.mp_overlay.max_ms(),
            loc = self.local.p50_ms(),
            scn = self.scan.p50_ms(),
            prs = self.peers.p50_ms(),
            crs = self.cars.p50_ms(),
            pds = self.peds.p50_ms(),
            que = self.queue.p50_ms(),
            nx = self.net_xfer.p50_ms(),
            np50 = self.mp_net.p50_ms(),
            nmax = self.mp_net.max_ms(),
            bin = self.net_window.bytes_in,
            bout = self.net_window.bytes_out,
            iev = self.net_window.inbound_event_depth,
            ist = self.net_window.inbound_state_depth,
            ist_max = self.net_window.inbound_state_high_water,
            oev = self.net_window.outbound_event_depth,
            ost = self.net_window.outbound_state_depth,
            ost_max = self.net_window.outbound_state_high_water,
            idrop = self.net_window.inbound_drops,
            odrop = self.net_window.outbound_drops,
        );

        if self.pose_mirror.count > 0 {
            out.push_str(&format!(
                "  | pose_mirror p50 {:.3} / p95 {:.3} / p99 {:.3} / max {:.3} ms (n={})\r\n",
                self.pose_mirror.p50_ms(),
                self.pose_mirror.p95_ms(),
                self.pose_mirror.p99_ms(),
                self.pose_mirror.max_ms(),
                self.pose_mirror.count,
            ));
        }

        let ps = self.pose_sync_window;
        if self.pose_sync.count > 0
            || ps.poses_in > 0
            || ps.poses_out > 0
            || ps.copies_driven > 0
            || ps.skin_hits > 0
        {
            out.push_str(&format!(
                "  | pose_sync(5s): poses_in {}, poses_out {}, copies {}, skin_hits {}, us/frame p50 {} / p95 {} / max {} (n={})\r\n",
                ps.poses_in,
                ps.poses_out,
                ps.copies_driven,
                ps.skin_hits,
                self.pose_sync.p50_us,
                self.pose_sync.p95_us,
                self.pose_sync.max_us,
                self.pose_sync.count,
            ));
        }

        if !self.sync_sections.is_empty() {
            out.push_str("  | sync(p50/max ms): ");
            for (i, (name, pct)) in self.sync_sections.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format!(
                    "sync_{name} {:.2}/{:.2}",
                    pct.p50_ms(),
                    pct.max_ms()
                ));
            }
            out.push_str("\r\n");
        }

        let vf_addrs = if self.veh_faults > 0 && !self.recent_veh_faults.is_empty() {
            let mut s = String::from(" [");
            for (i, sample) in self.recent_veh_faults.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(&format_veh_fault_sample(
                    *sample,
                    self.title_base,
                    self.title_image_size,
                ));
            }
            s.push(']');
            s
        } else {
            String::new()
        };

        out.push_str(&format!(
            "  | counts(5s): reads {reads}, veh_faults {vf}{vf_addrs}, mem_syscalls {msys}, natives {nat}, spawns {sp}, despawns {dsp}, deferred {def}, log_drops {ld}\r\n\
             \x20 | scene: role={role} peers={peers} cars=0 peds=0\r\n",
            reads = self.reads,
            vf = self.veh_faults,
            vf_addrs = vf_addrs,
            msys = self.mem_syscalls,
            nat = self.natives,
            sp = self.spawns,
            dsp = self.despawns,
            def = self.deferred,
            ld = self.log_drops,
            role = self.scene_role,
            peers = self.scene_peers,
        ));
        out
    }
}

/// Thread-safe profiler shared between `main_tick`, `Present`, `mp-net`, and the UI thread.
pub struct MpProfiler {
    enabled: AtomicBool,
    title_base: AtomicU64,
    title_image_size: AtomicU64,
    inner: Mutex<ProfilerInner>,
}

impl MpProfiler {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            title_base: AtomicU64::new(0),
            title_image_size: AtomicU64::new(0),
            inner: Mutex::new(ProfilerInner::new(Instant::now())),
        }
    }

    /// Records the live title image base address so `profile.log` prints
    /// faulting addresses inside the game executable as `+0xRVA`.
    #[inline]
    pub fn set_title_base(&self, base: u64) {
        if base != 0 {
            self.title_base.store(base, Ordering::Relaxed);
        }
    }

    /// Records an explicit title image `[base, base + size)` range for RVA
    /// formatting of faulting addresses.
    #[inline]
    pub fn set_title_image_range(&self, base: u64, size: u64) {
        self.title_base.store(base, Ordering::Relaxed);
        self.title_image_size.store(size, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        let prev = self.enabled.swap(enabled, Ordering::AcqRel);
        if enabled
            && !prev
            && let Ok(mut guard) = self.inner.lock()
        {
            let now = Instant::now();
            guard.last_frame_at = None;
            let vf = veh_total_faults();
            let ld = guard.last_log_drops;
            let net_now = guard.net_queues.as_ref().map(|q| q.stats_snapshot());
            guard.reset_window(now, vf, ld, net_now);
        }
    }

    /// Pre-registers a `sync_<name>` timing ring so per-frame recording never allocates.
    pub fn register_sync_module(&self, name: &'static str) {
        if let Ok(mut g) = self.inner.lock()
            && !g.sync_sections.iter().any(|(n, _)| *n == name)
        {
            g.sync_sections
                .push((name, TimingRing::new(DEFAULT_RING_CAPACITY)));
        }
    }

    /// Attaches or clears the active session's [`NetQueues`] so 5-second summaries report queue
    /// depths and bytes in/out.
    pub fn set_net_queues(&self, queues: Option<Arc<NetQueues>>) {
        if let Ok(mut g) = self.inner.lock() {
            let snap = queues.as_ref().map(|q| q.stats_snapshot());
            g.net_queues = queues;
            if let Some(ns) = snap {
                g.last_net_bytes_in = ns.bytes_in;
                g.last_net_bytes_out = ns.bytes_out;
                g.last_net_poses_in = ns.poses_in;
                g.last_net_poses_out = ns.poses_out;
                g.last_net_pose_bytes_in = ns.pose_bytes_in;
                g.last_net_pose_bytes_out = ns.pose_bytes_out;
                g.last_net_in_drops = ns.inbound_drops;
                g.last_net_out_drops = ns.outbound_drops;
            } else {
                g.last_net_bytes_in = 0;
                g.last_net_bytes_out = 0;
                g.last_net_poses_in = 0;
                g.last_net_poses_out = 0;
                g.last_net_pose_bytes_in = 0;
                g.last_net_pose_bytes_out = 0;
                g.last_net_in_drops = 0;
                g.last_net_out_drops = 0;
            }
        }
    }

    /// Updates the `scene:` role and remote peer count shown in `profile.log`.
    pub fn set_scene_meta(&self, role: &'static str, peers: usize) {
        if let Ok(mut g) = self.inner.try_lock() {
            g.scene_role = role;
            g.scene_peers = peers;
        }
    }

    /// Records one Phase 1 pose-mirror frame duration in microseconds (non-blocking `try_lock`).
    pub fn record_pose_mirror_us(&self, us: u32) {
        if !self.is_enabled() {
            return;
        }
        let Ok(mut g) = self.inner.try_lock() else {
            return;
        };
        g.pose_mirror.push(us);
    }

    /// Records one Phase 3 networked pose-sync frame sample (`us`, active `copies_driven`, and
    /// cumulative `skin_hits_total` from [`crate::pose::hooks::PoseHookEngine`]).
    pub fn record_pose_sync_frame(&self, us: u32, copies_driven: u32, skin_hits_total: u64) {
        if !self.is_enabled() {
            return;
        }
        let Ok(mut g) = self.inner.try_lock() else {
            return;
        };
        g.pose_sync.push(us);
        g.pose_copies_driven = copies_driven;
        g.pose_copies_max = g.pose_copies_max.max(copies_driven);
        g.cur_pose_skin_hits = skin_hits_total;
    }

    /// Records one `sync_<name>` module tick duration in microseconds (non-blocking `try_lock`).
    pub fn record_sync_section(&self, name: &'static str, us: u32) {
        if !self.is_enabled() {
            return;
        }
        let Ok(mut g) = self.inner.try_lock() else {
            return;
        };
        if let Some((_, ring)) = g.sync_sections.iter_mut().find(|(n, _)| *n == name) {
            ring.push(us);
        }
    }

    /// Records one `mp-net` worker iteration duration in microseconds (non-blocking `try_lock`).
    pub fn record_net_worker_us(&self, us: u32) {
        if !self.is_enabled() {
            return;
        }
        let Ok(mut g) = self.inner.try_lock() else {
            return;
        };
        g.sections.record_us(MpSection::NetWorker, us);
    }

    /// Records one game-thread queue handoff duration (`net_xfer`) in microseconds.
    pub fn record_net_xfer_us(&self, us: u32) {
        if !self.is_enabled() {
            return;
        }
        let Ok(mut g) = self.inner.try_lock() else {
            return;
        };
        g.sections.record_us(MpSection::NetXfer, us);
    }

    /// Records one main-tick sample (non-blocking `try_lock` so the game thread never stalls).
    pub fn record_main_tick(&self, total_us: u32, local_us: u32, reads: u64, deferred: u32) {
        if !self.is_enabled() {
            return;
        }
        let Ok(mut g) = self.inner.try_lock() else {
            return;
        };
        g.sections.record_us(MpSection::Total, total_us);
        if local_us > 0 {
            g.sections.record_us(MpSection::Local, local_us);
        }
        g.reads = g.reads.saturating_add(reads);
        g.deferred = g.deferred.saturating_add(u64::from(deferred));
        g.last_mp_total_us = total_us;
        g.last_local_us = local_us;
    }

    /// Records one Present frame interval and emits a hitch line if `frame_ms >= 50.0`.
    pub fn record_present_frame(&self, now: Instant, logger: Option<&LogHandle>) {
        if !self.is_enabled() {
            return;
        }
        let hitch_line = {
            let Ok(mut g) = self.inner.try_lock() else {
                return;
            };
            let prev = g.last_frame_at.replace(now);
            let Some(prev) = prev else {
                return;
            };
            let dt_us = now
                .saturating_duration_since(prev)
                .as_micros()
                .min(u128::from(u32::MAX)) as u32;
            g.frame_us.push(dt_us);
            let frame_ms = f64::from(dt_us) * 0.001;
            if frame_ms >= HITCH_THRESHOLD_MS {
                g.hitches = g.hitches.saturating_add(1);
                let mp_total_ms = f64::from(g.last_mp_total_us) * 0.001;
                let local_ms = f64::from(g.last_local_us) * 0.001;
                let mp_overlay_ms = f64::from(g.last_mp_overlay_us) * 0.001;
                let mp_caused = is_mp_caused_hitch(frame_ms, mp_total_ms, mp_overlay_ms);
                if mp_caused {
                    g.mp_caused_hitches = g.mp_caused_hitches.saturating_add(1);
                }
                let pct = ((mp_total_ms + mp_overlay_ms) / frame_ms) * 100.0;
                let cause = if mp_caused {
                    "CAUSED by MP"
                } else {
                    "NOT caused by MP"
                };
                Some(format!(
                    "{ts} hitch {frame_ms:.1} ms | mp_total {mp_total_ms:.2} ms (local {local_ms:.2}, scan 0.00, peers 0.00, cars 0.00, peds 0.00, queue 0.00, net_xfer 0.00) | mp_overlay {mp_overlay_ms:.2} ms | spawns 0, despawns 0 | {cause} ({pct:.1}% of frame)\r\n",
                    ts = format_local_hms(),
                ))
            } else {
                None
            }
        };
        if let (Some(line), Some(log)) = (hitch_line, logger) {
            log.profile(line);
        }
    }

    /// Records one Present overlay draw duration in microseconds (non-blocking `try_lock`).
    pub fn record_overlay_us(&self, overlay_us: u32) {
        if !self.is_enabled() {
            return;
        }
        let Ok(mut g) = self.inner.try_lock() else {
            return;
        };
        g.sections.record_us(MpSection::Overlay, overlay_us);
        g.last_mp_overlay_us = overlay_us;
    }

    /// Flushes a 5-second S5 §5.3 summary to `logger` if enabled and at least 5 seconds have
    /// elapsed since the previous flush. Intended to be called from the background UI thread.
    pub fn maybe_flush(&self, now: Instant, logger: &LogHandle) {
        if !self.is_enabled() {
            return;
        }
        let block = {
            let Ok(mut g) = self.inner.lock() else {
                return;
            };
            if now.saturating_duration_since(g.window_start) < PROFILE_FLUSH_INTERVAL {
                return;
            }
            let summary = self.build_summary_locked(&mut g, now, logger.dropped_count());
            summary.format_s5()
        };
        logger.profile(block);
    }

    fn build_summary_locked(
        &self,
        g: &mut ProfilerInner,
        now: Instant,
        log_drops_now: u64,
    ) -> ProfileSummary {
        let mut scratch = std::mem::take(&mut g.scratch);
        let frame = g.frame_us.percentiles_with_scratch(&mut scratch);
        let mp_total = g
            .sections
            .ring(MpSection::Total)
            .percentiles_with_scratch(&mut scratch);
        let local = g
            .sections
            .ring(MpSection::Local)
            .percentiles_with_scratch(&mut scratch);
        let scan = g
            .sections
            .ring(MpSection::Scan)
            .percentiles_with_scratch(&mut scratch);
        let peers = g
            .sections
            .ring(MpSection::Peers)
            .percentiles_with_scratch(&mut scratch);
        let cars = g
            .sections
            .ring(MpSection::Cars)
            .percentiles_with_scratch(&mut scratch);
        let peds = g
            .sections
            .ring(MpSection::Peds)
            .percentiles_with_scratch(&mut scratch);
        let queue = g
            .sections
            .ring(MpSection::Queue)
            .percentiles_with_scratch(&mut scratch);
        let net_xfer = g
            .sections
            .ring(MpSection::NetXfer)
            .percentiles_with_scratch(&mut scratch);
        let mp_net = g
            .sections
            .ring(MpSection::NetWorker)
            .percentiles_with_scratch(&mut scratch);
        let mp_overlay = g
            .sections
            .ring(MpSection::Overlay)
            .percentiles_with_scratch(&mut scratch);
        let pose_mirror = g.pose_mirror.percentiles_with_scratch(&mut scratch);
        let pose_sync = g.pose_sync.percentiles_with_scratch(&mut scratch);
        let sync_sections: Vec<(&'static str, Percentiles)> = g
            .sync_sections
            .iter()
            .map(|(name, ring)| (*name, ring.percentiles_with_scratch(&mut scratch)))
            .collect();
        g.scratch = scratch;

        let fps = if frame.mean_us > 1.0 {
            1_000_000.0 / frame.mean_us
        } else {
            0.0
        };
        let vf_now = veh_total_faults();
        let vf_delta = vf_now.saturating_sub(g.last_veh_faults);
        let recent_faults = if vf_delta > 0 {
            recent_veh_faults()
        } else {
            Vec::new()
        };
        let title_base = match self.title_base.load(Ordering::Relaxed) {
            0 => GLOBAL_TITLE_BASE.load(Ordering::Relaxed),
            b => b,
        };
        let title_image_size = self.title_image_size.load(Ordering::Relaxed);
        let drops_delta = log_drops_now.saturating_sub(g.last_log_drops);

        let net_snap = g.net_queues.as_ref().map(|q| q.stats_snapshot());
        let (net_window, pose_sync_window) = if let Some(ns) = net_snap {
            (
                NetWindowSummary {
                    bytes_in: ns.bytes_in.saturating_sub(g.last_net_bytes_in),
                    bytes_out: ns.bytes_out.saturating_sub(g.last_net_bytes_out),
                    inbound_event_depth: ns.inbound_event_depth,
                    inbound_state_depth: ns.inbound_state_depth,
                    outbound_event_depth: ns.outbound_event_depth,
                    outbound_state_depth: ns.outbound_state_depth,
                    inbound_state_high_water: ns.inbound_state_high_water,
                    outbound_state_high_water: ns.outbound_state_high_water,
                    inbound_drops: ns.inbound_drops.saturating_sub(g.last_net_in_drops),
                    outbound_drops: ns.outbound_drops.saturating_sub(g.last_net_out_drops),
                },
                PoseSyncWindowSummary {
                    poses_in: ns.poses_in.saturating_sub(g.last_net_poses_in),
                    poses_out: ns.poses_out.saturating_sub(g.last_net_poses_out),
                    pose_bytes_in: ns.pose_bytes_in.saturating_sub(g.last_net_pose_bytes_in),
                    pose_bytes_out: ns.pose_bytes_out.saturating_sub(g.last_net_pose_bytes_out),
                    copies_driven: g.pose_copies_max.max(g.pose_copies_driven),
                    skin_hits: g.cur_pose_skin_hits.saturating_sub(g.last_pose_skin_hits),
                },
            )
        } else {
            (
                NetWindowSummary::default(),
                PoseSyncWindowSummary {
                    poses_in: 0,
                    poses_out: 0,
                    pose_bytes_in: 0,
                    pose_bytes_out: 0,
                    copies_driven: g.pose_copies_max.max(g.pose_copies_driven),
                    skin_hits: g.cur_pose_skin_hits.saturating_sub(g.last_pose_skin_hits),
                },
            )
        };

        let summary = ProfileSummary {
            timestamp_hms: format_local_hms(),
            fps,
            frame,
            hitches: g.hitches,
            mp_caused_hitches: g.mp_caused_hitches,
            mp_total,
            local,
            scan,
            peers,
            cars,
            peds,
            queue,
            net_xfer,
            mp_net,
            mp_overlay,
            pose_mirror,
            pose_sync,
            pose_sync_window,
            sync_sections,
            net_window,
            reads: g.reads,
            veh_faults: vf_delta,
            recent_veh_faults: recent_faults,
            title_base,
            title_image_size,
            mem_syscalls: 0,
            natives: 0,
            spawns: 0,
            despawns: 0,
            deferred: g.deferred,
            log_drops: drops_delta,
            scene_role: g.scene_role,
            scene_peers: g.scene_peers,
        };

        g.reset_window(now, vf_now, log_drops_now, net_snap);
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::OutboundState;
    use gottwoapples_mp_proto::PlayerState;
    use tempfile::tempdir;

    #[test]
    fn profiler_formats_s5_summary_with_mp_total_and_mp_overlay_percentiles() {
        let dir = tempdir().expect("tempdir");
        let log = LogHandle::start(dir.path().join("mp.log"), dir.path().join("profile.log"));
        let prof = MpProfiler::new(true);

        let t0 = Instant::now();
        for i in 1..=100u32 {
            prof.record_main_tick(i * 10, 5, 2, 0);
            prof.record_overlay_us(i * 2);
        }
        prof.record_present_frame(t0, Some(&log));
        prof.record_present_frame(t0 + Duration::from_micros(16_667), Some(&log));

        // Force 5s flush window elapsed.
        prof.maybe_flush(t0 + Duration::from_secs(6), &log);
        log.shutdown();

        let text = std::fs::read_to_string(dir.path().join("profile.log")).expect("profile.log");
        assert!(
            text.contains("mp_total p50 0.50 / p95 0.95 / p99 0.99 / max 1.00 ms"),
            "{text}"
        );
        assert!(
            text.contains("mp_overlay p50 0.10 / p95 0.19 / p99 0.20 / max 0.20 ms"),
            "{text}"
        );
        assert!(text.contains("mem_syscalls 0"), "{text}");
        assert!(text.contains("reads 200"), "{text}");
    }

    #[test]
    fn profiler_reports_sync_module_sections_and_net_queue_depth_and_bytes() {
        let dir = tempdir().expect("tempdir");
        let log = LogHandle::start(dir.path().join("mp.log"), dir.path().join("profile.log"));
        let prof = MpProfiler::new(true);
        prof.register_sync_module("presence");

        let queues = Arc::new(NetQueues::with_capacities(16, 16, 16, 4));
        prof.set_net_queues(Some(Arc::clone(&queues)));
        prof.set_scene_meta("host", 2);

        // Queue 3 outbound states so queue depth & high-water show up.
        for _ in 0..3 {
            queues
                .outbound_states
                .push_drop_oldest(OutboundState::PlayerState(PlayerState::default()));
        }
        prof.record_sync_section("presence", 40);
        prof.record_sync_section("presence", 80);
        prof.record_net_worker_us(120);

        let t0 = Instant::now();
        prof.maybe_flush(t0 + Duration::from_secs(6), &log);
        log.shutdown();

        let text = std::fs::read_to_string(dir.path().join("profile.log")).expect("profile.log");
        assert!(text.contains("net(5s): bytes_in 0, bytes_out 0"), "{text}");
        assert!(text.contains("out_st=3(max 3)"), "{text}");
        assert!(text.contains("sync_presence 0.04/0.08"), "{text}");
        assert!(text.contains("scene: role=host peers=2"), "{text}");
        assert!(text.contains("veh_faults 0, mem_syscalls 0"), "{text}");
    }

    #[test]
    fn profiler_prints_recent_veh_faults_relative_to_title_base_and_absolute() {
        use gottwoapples_game::mem::{
            VehGuard, reset_veh_fault_counters, veh_read,
        };
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
        };

        // Pure formatting checks: inside title image -> +0xRVA, outside -> 0xADDR.
        let base = 0x7FFC_F065_0000u64;
        assert_eq!(
            format_veh_fault_sample(
                VehFaultSample {
                    addr: base + 0x07C0_E9D8,
                    is_write: false,
                },
                base,
                0,
            ),
            "R+0x7C0E9D8"
        );
        assert_eq!(
            format_veh_fault_sample(
                VehFaultSample {
                    addr: base + 0x1234,
                    is_write: true,
                },
                base,
                0x0B06_D000,
            ),
            "W+0x1234"
        );
        assert_eq!(
            format_veh_fault_sample(
                VehFaultSample {
                    addr: 0x2_5720_9FFF,
                    is_write: false,
                },
                base,
                0,
            ),
            "R0x257209FFF"
        );

        // End-to-end flush with a real VEH fault inside an unmapped page.
        let _veh = VehGuard::install().expect("install VEH");
        reset_veh_fault_counters();

        let dir = tempdir().expect("tempdir");
        let log = LogHandle::start(dir.path().join("mp.log"), dir.path().join("profile.log"));
        let prof = MpProfiler::new(true);

        let noaccess = unsafe {
            VirtualAlloc(core::ptr::null_mut(), 4096, MEM_RESERVE, PAGE_NOACCESS)
        } as usize;
        assert!(noaccess != 0);
        // Treat `noaccess - 0x2000` as title_base so the fault formats as R+0x2000.
        prof.set_title_image_range((noaccess - 0x2000) as u64, 0x1_0000);
        assert_eq!(veh_read::<u8>(noaccess), None);

        let t0 = Instant::now();
        prof.maybe_flush(t0 + Duration::from_secs(6), &log);
        log.shutdown();

        unsafe {
            VirtualFree(noaccess as *mut core::ffi::c_void, 0, MEM_RELEASE);
        }

        let text = std::fs::read_to_string(dir.path().join("profile.log")).expect("profile.log");
        assert!(
            text.contains("veh_faults 1 [R+0x2000], mem_syscalls 0"),
            "expected faulting address relative to title_base in profile.log:\n{text}"
        );
    }

    #[test]
    fn profiler_reports_pose_mirror_section_only_when_samples_present() {
        let dir = tempdir().expect("tempdir");
        let log = LogHandle::start(dir.path().join("mp.log"), dir.path().join("profile.log"));
        let prof = MpProfiler::new(true);

        // Window 1: no pose_mirror samples -> line omitted.
        let t0 = Instant::now();
        prof.maybe_flush(t0 + Duration::from_secs(6), &log);

        // Window 2: record 10 pose_mirror samples (20..=200 us).
        for i in 1..=10u32 {
            prof.record_pose_mirror_us(i * 20);
        }
        prof.maybe_flush(t0 + Duration::from_secs(12), &log);
        log.shutdown();

        let text = std::fs::read_to_string(dir.path().join("profile.log")).expect("profile.log");
        assert!(
            text.contains("pose_mirror p50 0.100 / p95 0.200 / p99 0.200 / max 0.200 ms (n=10)"),
            "{text}"
        );
        assert_eq!(text.matches("pose_mirror").count(), 1, "{text}");
    }

    #[test]
    fn profiler_reports_pose_sync_counters_only_when_active() {
        let dir = tempdir().expect("tempdir");
        let log = LogHandle::start(dir.path().join("mp.log"), dir.path().join("profile.log"));
        let prof = MpProfiler::new(true);
        let queues = Arc::new(NetQueues::new());
        prof.set_net_queues(Some(Arc::clone(&queues)));

        // Window 1: idle (no poses, no copies, no samples) -> `pose_sync(5s)` omitted.
        let t0 = Instant::now();
        prof.maybe_flush(t0 + Duration::from_secs(6), &log);

        // Window 2: record 2 copies driven, 640 skin hits, and 10 per-frame µs timings (40..=400 µs).
        for i in 1..=10u32 {
            prof.record_pose_sync_frame(i * 40, 2, u64::from(i) * 64);
        }
        prof.maybe_flush(t0 + Duration::from_secs(12), &log);
        log.shutdown();

        let text = std::fs::read_to_string(dir.path().join("profile.log")).expect("profile.log");
        assert!(
            text.contains(
                "pose_sync(5s): poses_in 0, poses_out 0, copies 2, skin_hits 640, us/frame p50 200 / p95 400 / max 400 (n=10)"
            ),
            "{text}"
        );
        assert_eq!(text.matches("pose_sync(5s)").count(), 1, "{text}");
    }
}
