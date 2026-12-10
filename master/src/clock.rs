// SPDX-License-Identifier: GPL-3.0-or-later
//! Time abstraction so TTL expiration and rate limiting are deterministic in tests.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Source of wall-clock Unix time and monotonic elapsed milliseconds.
pub trait Clock: Send + Sync + 'static {
    /// Current wall-clock timestamp in whole seconds since Unix epoch.
    fn now_unix_secs(&self) -> u64;

    /// Monotonically increasing timestamp in milliseconds (immune to wall-clock jumps).
    fn monotonic_ms(&self) -> u64;
}

/// Production clock backed by [`SystemTime`] and [`Instant`].
#[derive(Debug)]
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now_unix_secs(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs()
    }

    fn monotonic_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// Controllable clock for unit and integration tests.
#[derive(Debug)]
pub struct MockClock {
    unix_ms: AtomicU64,
    mono_ms: AtomicU64,
}

impl MockClock {
    /// Create a mock clock starting at `start_unix_secs` (monotonic starts at 0).
    pub fn new(start_unix_secs: u64) -> Self {
        Self {
            unix_ms: AtomicU64::new(start_unix_secs.saturating_mul(1_000)),
            mono_ms: AtomicU64::new(0),
        }
    }

    /// Advance both wall-clock and monotonic time by `delta`.
    pub fn advance(&self, delta: Duration) {
        let ms = u64::try_from(delta.as_millis()).unwrap_or(u64::MAX);
        self.unix_ms.fetch_add(ms, Ordering::SeqCst);
        self.mono_ms.fetch_add(ms, Ordering::SeqCst);
    }

    /// Advance both wall-clock and monotonic time by `secs` seconds.
    pub fn advance_secs(&self, secs: u64) {
        self.advance(Duration::from_secs(secs));
    }

    /// Advance both wall-clock and monotonic time by `ms` milliseconds.
    pub fn advance_ms(&self, ms: u64) {
        self.advance(Duration::from_millis(ms));
    }
}

impl Clock for MockClock {
    fn now_unix_secs(&self) -> u64 {
        self.unix_ms.load(Ordering::SeqCst) / 1_000
    }

    fn monotonic_ms(&self) -> u64 {
        self.mono_ms.load(Ordering::SeqCst)
    }
}
