// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded-memory per-IP token-bucket rate limiter driven by [`Clock`].

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

use crate::clock::Clock;

/// Maximum number of distinct IP buckets kept in memory simultaneously.
const MAX_TRACKED_IPS: usize = 65_536;
/// Idle time after which a full bucket may be evicted during sweeps.
const STALE_BUCKET_MS: u64 = 300_000;

#[derive(Debug, Clone, Copy)]
struct Bucket {
    /// Scaled tokens (1_000_000 units = 1 token) for exact integer arithmetic.
    tokens_micros: u64,
    last_refill_ms: u64,
}

/// Thread-safe per-IP token bucket rate limiter.
pub struct IpRateLimiter {
    capacity_micros: u64,
    /// Micro-tokens added per millisecond (`tokens_per_sec * 1_000`).
    refill_micros_per_ms: u64,
    buckets: Mutex<HashMap<IpAddr, Bucket>>,
}

impl IpRateLimiter {
    /// Create a rate limiter allowing `rate_per_min` sustained requests per minute
    /// with a burst of `burst` requests per IP.
    pub fn per_minute(rate_per_min: u32, burst: u32) -> Self {
        let rate_per_min = rate_per_min.max(1) as u64;
        let burst = burst.max(1) as u64;
        // 1 token = 1_000_000 micros.
        // rate_per_min tokens per 60_000 ms => (rate_per_min * 1_000_000) / 60_000 micros/ms
        // = (rate_per_min * 50) / 3 micros/ms.
        let refill_micros_per_ms = ((rate_per_min * 50) / 3).max(1);
        Self {
            capacity_micros: burst.saturating_mul(1_000_000),
            refill_micros_per_ms,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Consume 1 token for `ip`. Returns `Ok(())` if allowed, or `Err(retry_after_secs)` if limited.
    pub fn check(&self, ip: IpAddr, clock: &dyn Clock) -> Result<(), u64> {
        let now_ms = clock.monotonic_ms();
        let mut map = self.buckets.lock().expect("rate limiter mutex poisoned");

        if !map.contains_key(&ip) && map.len() >= MAX_TRACKED_IPS {
            prune_map(&mut map, now_ms);
            if map.len() >= MAX_TRACKED_IPS {
                // Evict the oldest bucket so memory stays strictly bounded.
                if let Some((&oldest_ip, _)) = map.iter().min_by_key(|(_, b)| b.last_refill_ms) {
                    map.remove(&oldest_ip);
                }
            }
        }

        let bucket = map.entry(ip).or_insert(Bucket {
            tokens_micros: self.capacity_micros,
            last_refill_ms: now_ms,
        });

        let elapsed_ms = now_ms.saturating_sub(bucket.last_refill_ms);
        if elapsed_ms > 0 {
            let added = elapsed_ms.saturating_mul(self.refill_micros_per_ms);
            bucket.tokens_micros = bucket
                .tokens_micros
                .saturating_add(added)
                .min(self.capacity_micros);
            bucket.last_refill_ms = now_ms;
        }

        if bucket.tokens_micros >= 1_000_000 {
            bucket.tokens_micros -= 1_000_000;
            Ok(())
        } else {
            let deficit = 1_000_000 - bucket.tokens_micros;
            let wait_ms = deficit.div_ceil(self.refill_micros_per_ms);
            let retry_after_secs = wait_ms.div_ceil(1_000).max(1);
            Err(retry_after_secs)
        }
    }

    /// Remove idle buckets to keep memory usage small over long uptimes.
    pub fn prune_stale(&self, clock: &dyn Clock) {
        let now_ms = clock.monotonic_ms();
        let mut map = self.buckets.lock().expect("rate limiter mutex poisoned");
        prune_map(&mut map, now_ms);
    }
}

fn prune_map(map: &mut HashMap<IpAddr, Bucket>, now_ms: u64) {
    map.retain(|_, b| now_ms.saturating_sub(b.last_refill_ms) < STALE_BUCKET_MS);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::MockClock;

    #[test]
    fn burst_and_refill() {
        let clock = MockClock::new(1_700_000_000);
        // 60/min = 1/sec, burst of 3.
        let limiter = IpRateLimiter::per_minute(60, 3);
        let ip: IpAddr = "203.0.113.5".parse().unwrap();

        assert!(limiter.check(ip, &clock).is_ok());
        assert!(limiter.check(ip, &clock).is_ok());
        assert!(limiter.check(ip, &clock).is_ok());
        assert!(limiter.check(ip, &clock).is_err());

        // Advance 1 second -> 1 token refilled.
        clock.advance_secs(1);
        assert!(limiter.check(ip, &clock).is_ok());
        assert!(limiter.check(ip, &clock).is_err());

        // Another IP has its own bucket.
        let other: IpAddr = "203.0.113.6".parse().unwrap();
        assert!(limiter.check(other, &clock).is_ok());
    }
}
