//! Three-tier frame time budget ([`FrameBudget`]) and per-section timing ring
//! buffers with p50/p95/p99 percentile statistics (S5 §5.1 & §5.3).
//!
//! Designed for Gate 2 performance targets:
//! - Total MP main-thread cost `< 1.00 ms` median (target `<= 0.65 ms`).
//! - Zero MP-caused hitches `>= 50 ms`.
//! - Zero heap allocations on the per-frame recording hot path; percentile
//!   sorting happens only when snapshots are queried (e.g. every 5 seconds on
//!   the logging thread).

use std::time::{Duration, Instant};

/// Default P1 (periodic / incremental work) soft cutoff in microseconds (0.65 ms).
pub const DEFAULT_P1_CUTOFF_US: u64 = 650;
/// Default P2 (heavy work queue: spawns/despawns/looks) soft cutoff in microseconds (0.80 ms).
pub const DEFAULT_P2_CUTOFF_US: u64 = 800;
/// Default emergency hitch-breaker hard cutoff in microseconds (1.20 ms).
pub const DEFAULT_HARD_CUTOFF_US: u64 = 1200;
/// Default ring buffer capacity (600 frames ≈ 10 s at 60 fps or 5 s at 120 fps).
pub const DEFAULT_RING_CAPACITY: usize = 600;

/// Three-tier per-frame main-thread time budget (S5 §5.1).
///
/// - **P0 (mandatory):** always runs (local state, friends, near copies).
/// - **P1 (periodic/incremental):** runs while [`FrameBudget::allow_p1`] is `true`.
/// - **P2 (heavy work queue):** runs while [`FrameBudget::allow_p2`] is `true`.
/// - **Emergency hitch breaker:** immediately aborts remaining P1/P2 work when
///   [`FrameBudget::overrun`] becomes `true`.
#[derive(Clone, Copy, Debug)]
pub struct FrameBudget {
    start: Instant,
    p1_cutoff_us: u64,
    p2_cutoff_us: u64,
    hard_cutoff_us: u64,
    /// Number of queued work items deferred to a later frame due to budget limits.
    pub deferred: u32,
}

impl FrameBudget {
    /// Starts a new frame budget using the S5 §5.1 default cutoffs
    /// (`650 µs` P1 / `800 µs` P2 / `1200 µs` hard).
    #[inline]
    pub fn start_frame() -> Self {
        Self::with_cutoffs(
            DEFAULT_P1_CUTOFF_US,
            DEFAULT_P2_CUTOFF_US,
            DEFAULT_HARD_CUTOFF_US,
        )
    }

    /// Starts a new frame budget with custom microsecond cutoffs.
    #[inline]
    pub fn with_cutoffs(p1_cutoff_us: u64, p2_cutoff_us: u64, hard_cutoff_us: u64) -> Self {
        Self::from_start(Instant::now(), p1_cutoff_us, p2_cutoff_us, hard_cutoff_us)
    }

    /// Creates a frame budget anchored at an explicit `start` timestamp
    /// (useful for deterministic testing or reusing an already-captured frame
    /// timestamp).
    #[inline]
    pub fn from_start(
        start: Instant,
        p1_cutoff_us: u64,
        p2_cutoff_us: u64,
        hard_cutoff_us: u64,
    ) -> Self {
        Self {
            start,
            p1_cutoff_us,
            p2_cutoff_us,
            hard_cutoff_us,
            deferred: 0,
        }
    }

    /// Elapsed microseconds since this frame budget started.
    #[inline]
    pub fn elapsed_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }

    /// Elapsed duration since this frame budget started.
    #[inline]
    pub fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    /// Returns `true` if periodic/incremental P1 work may continue.
    #[inline]
    pub fn allow_p1(&self) -> bool {
        self.elapsed_us() < self.p1_cutoff_us
    }

    /// Returns `true` if heavy P2 queue work may continue.
    #[inline]
    pub fn allow_p2(&self) -> bool {
        self.elapsed_us() < self.p2_cutoff_us
    }

    /// Returns `true` if the emergency hitch-breaker cutoff has been reached.
    #[inline]
    pub fn overrun(&self) -> bool {
        self.elapsed_us() >= self.hard_cutoff_us
    }

    /// Microseconds remaining before the P1 cutoff (`0` if already passed).
    #[inline]
    pub fn remaining_p1_us(&self) -> u64 {
        self.p1_cutoff_us.saturating_sub(self.elapsed_us())
    }

    /// Microseconds remaining before the P2 cutoff (`0` if already passed).
    #[inline]
    pub fn remaining_p2_us(&self) -> u64 {
        self.p2_cutoff_us.saturating_sub(self.elapsed_us())
    }

    /// Records that a queued item was deferred to a future frame.
    #[inline]
    pub fn record_deferred(&mut self) {
        self.deferred = self.deferred.saturating_add(1);
    }
}

/// Priority classes for the P2 heavy work queue (lower discriminant runs first).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WorkPriority {
    /// Free pool slots first.
    Despawn = 0,
    /// Remote player ped/vehicle copies before ambient traffic.
    PeerSpawn = 1,
    /// Shared ambient traffic spawns.
    TrafficSpawn = 2,
    /// Vehicle visual/paint/mod application.
    ApplyLook = 3,
    /// Streaming model preloads.
    ModelPreload = 4,
}

/// Granular MP profiling sections matching S5 §5.3.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum MpSection {
    /// Total main-thread MP tick time (`mp_total`).
    Total = 0,
    /// Local player ped/vehicle/camera gather (`local`).
    Local = 1,
    /// Incremental pool scan & active-set refresh (`scan`).
    Scan = 2,
    /// Remote friend sync & nametag/blip prep (`peers`).
    Peers = 3,
    /// Shared traffic & session car driving (`cars`).
    Cars = 4,
    /// Shared traffic ped locomotion (`peds`).
    Peds = 5,
    /// P2 heavy work queue: spawns/despawns/looks (`queue`).
    Queue = 6,
    /// Game-thread triple-buffer / queue handoff (`net_xfer`).
    NetXfer = 7,
    /// Present-thread overlay rendering (`mp_overlay`).
    Overlay = 8,
    /// Background `mp-net` worker loop (`mp_net`).
    NetWorker = 9,
}

impl MpSection {
    /// Total number of `MpSection` variants.
    pub const COUNT: usize = 10;

    /// All sections in discriminant order.
    pub const ALL: [MpSection; Self::COUNT] = [
        Self::Total,
        Self::Local,
        Self::Scan,
        Self::Peers,
        Self::Cars,
        Self::Peds,
        Self::Queue,
        Self::NetXfer,
        Self::Overlay,
        Self::NetWorker,
    ];

    /// Zero-based array index of this section.
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Telemetry label used in `profile.log` (S5 §5.3).
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Total => "mp_total",
            Self::Local => "local",
            Self::Scan => "scan",
            Self::Peers => "peers",
            Self::Cars => "cars",
            Self::Peds => "peds",
            Self::Queue => "queue",
            Self::NetXfer => "net_xfer",
            Self::Overlay => "mp_overlay",
            Self::NetWorker => "mp_net",
        }
    }
}

/// Summary statistics computed from a [`TimingRing`] snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Percentiles {
    /// Number of samples included in this summary.
    pub count: usize,
    /// 50th percentile (median) in microseconds.
    pub p50_us: u32,
    /// 95th percentile in microseconds.
    pub p95_us: u32,
    /// 99th percentile in microseconds.
    pub p99_us: u32,
    /// Maximum observed sample in microseconds.
    pub max_us: u32,
    /// Arithmetic mean in microseconds.
    pub mean_us: f64,
}

impl Percentiles {
    /// Median (p50) converted to milliseconds.
    #[inline]
    pub fn p50_ms(&self) -> f64 {
        f64::from(self.p50_us) * 0.001
    }

    /// 95th percentile converted to milliseconds.
    #[inline]
    pub fn p95_ms(&self) -> f64 {
        f64::from(self.p95_us) * 0.001
    }

    /// 99th percentile converted to milliseconds.
    #[inline]
    pub fn p99_ms(&self) -> f64 {
        f64::from(self.p99_us) * 0.001
    }

    /// Maximum sample converted to milliseconds.
    #[inline]
    pub fn max_ms(&self) -> f64 {
        f64::from(self.max_us) * 0.001
    }

    /// Mean converted to milliseconds.
    #[inline]
    pub fn mean_ms(&self) -> f64 {
        self.mean_us * 0.001
    }
}

/// Bounded ring buffer of `u32` microsecond timing samples with zero-allocation
/// recording and nearest-rank p50/p95/p99/max queries.
#[derive(Clone, Debug)]
pub struct TimingRing {
    samples: Vec<u32>,
    cap: usize,
    head: usize,
    len: usize,
}

impl TimingRing {
    /// Creates a new ring buffer holding up to `capacity` samples (clamped to
    /// at least 1).
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            samples: vec![0; cap],
            cap,
            head: 0,
            len: 0,
        }
    }

    /// Creates a ring buffer with [`DEFAULT_RING_CAPACITY`] (600 frames).
    pub fn with_default_capacity() -> Self {
        Self::new(DEFAULT_RING_CAPACITY)
    }

    /// Maximum number of samples retained before overwriting the oldest entry.
    #[inline]
    pub const fn capacity(&self) -> usize {
        self.cap
    }

    /// Number of samples currently stored (`<= capacity()`).
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if no samples have been recorded yet.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Records one microsecond timing sample (O(1), zero allocations).
    #[inline]
    pub fn push(&mut self, us: u32) {
        self.samples[self.head] = us;
        self.head += 1;
        if self.head == self.cap {
            self.head = 0;
        }
        if self.len < self.cap {
            self.len += 1;
        }
    }

    /// Records a [`Duration`] (clamped to `u32::MAX` microseconds).
    #[inline]
    pub fn push_duration(&mut self, d: Duration) {
        let us = d.as_micros().min(u128::from(u32::MAX)) as u32;
        self.push(us);
    }

    /// Clears all recorded samples without freeing the underlying buffer.
    #[inline]
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    /// Computes nearest-rank p50, p95, p99, max, and mean over the currently
    /// buffered samples.
    ///
    /// For `n` sorted samples `s[0..n]`, percentile `p` (`1..=100`) selects
    /// index `((n * p).div_ceil(100) - 1).min(n - 1)`, guaranteeing
    /// `p50 <= p95 <= p99 <= max`.
    pub fn percentiles(&self) -> Percentiles {
        if self.len == 0 {
            return Percentiles::default();
        }
        let mut scratch = Vec::with_capacity(self.len);
        self.percentiles_with_scratch(&mut scratch)
    }

    /// Computes percentiles reusing a caller-supplied scratch buffer (avoids
    /// repeated allocations across periodic flushes).
    pub fn percentiles_with_scratch(&self, scratch: &mut Vec<u32>) -> Percentiles {
        if self.len == 0 {
            return Percentiles::default();
        }
        scratch.clear();
        scratch.extend_from_slice(&self.samples[..self.len]);
        scratch.sort_unstable();

        let n = scratch.len();
        let sum: u64 = scratch.iter().map(|&v| u64::from(v)).sum();
        let at_pct = |p: usize| -> u32 {
            let idx = (n * p).div_ceil(100).saturating_sub(1).min(n - 1);
            scratch[idx]
        };

        Percentiles {
            count: n,
            p50_us: at_pct(50),
            p95_us: at_pct(95),
            p99_us: at_pct(99),
            max_us: scratch[n - 1],
            mean_us: sum as f64 / n as f64,
        }
    }
}

/// Collection of per-section [`TimingRing`] buffers covering all [`MpSection`]s.
#[derive(Clone, Debug)]
pub struct SectionTimers {
    rings: [TimingRing; MpSection::COUNT],
}

impl Default for SectionTimers {
    fn default() -> Self {
        Self::new(DEFAULT_RING_CAPACITY)
    }
}

impl SectionTimers {
    /// Creates a `SectionTimers` set where each section retains up to
    /// `ring_capacity` samples.
    pub fn new(ring_capacity: usize) -> Self {
        Self {
            rings: core::array::from_fn(|_| TimingRing::new(ring_capacity)),
        }
    }

    /// Records a microsecond sample for `section` (O(1), zero allocations).
    #[inline]
    pub fn record_us(&mut self, section: MpSection, us: u32) {
        self.rings[section.index()].push(us);
    }

    /// Records a [`Duration`] for `section`.
    #[inline]
    pub fn record_duration(&mut self, section: MpSection, d: Duration) {
        self.rings[section.index()].push_duration(d);
    }

    /// Executes `f`, records its elapsed time into `section`, and returns `f`'s
    /// result.
    #[inline]
    pub fn time<R>(&mut self, section: MpSection, f: impl FnOnce() -> R) -> R {
        let t0 = Instant::now();
        let out = f();
        self.record_duration(section, t0.elapsed());
        out
    }

    /// Returns a reference to the underlying [`TimingRing`] for `section`.
    #[inline]
    pub fn ring(&self, section: MpSection) -> &TimingRing {
        &self.rings[section.index()]
    }

    /// Computes p50/p95/p99/max/mean for `section`.
    pub fn percentiles(&self, section: MpSection) -> Percentiles {
        self.rings[section.index()].percentiles()
    }

    /// Computes percentiles for all [`MpSection`]s using a single shared
    /// scratch buffer.
    pub fn all_percentiles(&self) -> [Percentiles; MpSection::COUNT] {
        let mut scratch = Vec::new();
        core::array::from_fn(|i| self.rings[i].percentiles_with_scratch(&mut scratch))
    }

    /// Clears all section rings (e.g. at the end of a 5-second window).
    pub fn clear(&mut self) {
        for r in &mut self.rings {
            r.clear();
        }
    }
}

/// Per-window diagnostic counters matching S5 §5.3 `counts(5s)` telemetry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCounters {
    pub reads: u64,
    pub veh_faults: u64,
    pub mem_syscalls: u64,
    pub natives: u64,
    pub spawns: u64,
    pub despawns: u64,
    pub deferred: u64,
    pub log_drops: u64,
}

impl FrameCounters {
    /// Resets all counters to zero.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Gate 2 hitch attribution classifier (S5 §5.3): returns `true` if a frame
/// hitch is attributable to MP.
///
/// A frame is an MP-caused hitch when either:
/// - `mp_total_ms >= 50.0` (regardless of total frame time), or
/// - `frame_ms >= 50.0` and `(mp_total_ms + mp_overlay_ms) >= 5.0` or
///   `(mp_total_ms + mp_overlay_ms) >= 0.25 * frame_ms`.
#[inline]
pub fn is_mp_caused_hitch(frame_ms: f64, mp_total_ms: f64, mp_overlay_ms: f64) -> bool {
    if mp_total_ms >= 50.0 {
        return true;
    }
    if frame_ms < 50.0 {
        return false;
    }
    let mp = mp_total_ms + mp_overlay_ms;
    mp >= 5.0 || mp >= 0.25 * frame_ms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_ring_empty_and_single() {
        let mut ring = TimingRing::new(16);
        assert!(ring.is_empty());
        assert_eq!(ring.percentiles(), Percentiles::default());

        ring.push(420);
        let p = ring.percentiles();
        assert_eq!(p.count, 1);
        assert_eq!(p.p50_us, 420);
        assert_eq!(p.p95_us, 420);
        assert_eq!(p.p99_us, 420);
        assert_eq!(p.max_us, 420);
        assert!((p.mean_us - 420.0).abs() < 1e-9);
    }

    #[test]
    fn timing_ring_exact_percentiles_and_wraparound() {
        let mut ring = TimingRing::new(100);
        // Push 1..=100 in reverse order to verify sorting.
        for v in (1..=100u32).rev() {
            ring.push(v);
        }
        assert_eq!(ring.len(), 100);
        let p = ring.percentiles();
        assert_eq!(p.count, 100);
        assert_eq!(p.p50_us, 50);
        assert_eq!(p.p95_us, 95);
        assert_eq!(p.p99_us, 99);
        assert_eq!(p.max_us, 100);
        assert!((p.mean_us - 50.5).abs() < 1e-9);
        assert!((p.p50_ms() - 0.050).abs() < 1e-9);

        // Overwrite all 100 slots with 1001..=1100 to verify ring wraparound.
        for v in 1001..=1100u32 {
            ring.push(v);
        }
        assert_eq!(ring.len(), 100);
        let p2 = ring.percentiles();
        assert_eq!(p2.p50_us, 1050);
        assert_eq!(p2.p95_us, 1095);
        assert_eq!(p2.p99_us, 1099);
        assert_eq!(p2.max_us, 1100);
    }

    #[test]
    fn section_timers_and_priority_order() {
        let mut timers = SectionTimers::new(32);
        timers.record_us(MpSection::Cars, 150);
        timers.record_us(MpSection::Cars, 250);
        timers.record_us(MpSection::Cars, 350);
        let ran = timers.time(MpSection::Scan, || 123);
        assert_eq!(ran, 123);
        assert_eq!(timers.ring(MpSection::Scan).len(), 1);

        let all = timers.all_percentiles();
        assert_eq!(all[MpSection::Cars.index()].p50_us, 250);
        assert_eq!(all[MpSection::Cars.index()].max_us, 350);
        assert_eq!(MpSection::Cars.as_str(), "cars");

        timers.clear();
        assert!(timers.ring(MpSection::Cars).is_empty());

        assert!(WorkPriority::Despawn < WorkPriority::PeerSpawn);
        assert!(WorkPriority::PeerSpawn < WorkPriority::TrafficSpawn);
        assert!(WorkPriority::TrafficSpawn < WorkPriority::ApplyLook);
        assert!(WorkPriority::ApplyLook < WorkPriority::ModelPreload);
    }

    #[test]
    fn frame_budget_cutoffs_and_hitch_classifier() {
        let now = Instant::now();

        // Fresh budget: P1 and P2 allowed, not overrun.
        let mut fresh = FrameBudget::from_start(now, 650, 800, 1200);
        assert!(fresh.allow_p1());
        assert!(fresh.allow_p2());
        assert!(!fresh.overrun());
        fresh.record_deferred();
        assert_eq!(fresh.deferred, 1);

        // Simulated elapsed >= 700 us: P1 blocked, P2 still allowed, not overrun.
        if let Some(t700) = now.checked_sub(Duration::from_micros(700)) {
            let b = FrameBudget::from_start(t700, 650, 800, 1200);
            assert!(!b.allow_p1());
            assert!(b.allow_p2());
            assert!(!b.overrun());
        }

        // Simulated elapsed >= 1500 us: P1/P2 blocked and hard overrun triggered.
        if let Some(t1500) = now.checked_sub(Duration::from_micros(1500)) {
            let b = FrameBudget::from_start(t1500, 650, 800, 1200);
            assert!(!b.allow_p1());
            assert!(!b.allow_p2());
            assert!(b.overrun());
            assert_eq!(b.remaining_p1_us(), 0);
            assert_eq!(b.remaining_p2_us(), 0);
        }

        // Gate 2 hitch attribution (S5 §5.3).
        assert!(!is_mp_caused_hitch(16.6, 0.5, 0.05));
        assert!(!is_mp_caused_hitch(64.2, 0.51, 0.06));
        assert!(is_mp_caused_hitch(64.2, 4.8, 0.3)); // sum = 5.1 >= 5.0
        assert!(is_mp_caused_hitch(20.0, 52.0, 0.0)); // mp_total >= 50.0
    }
}
