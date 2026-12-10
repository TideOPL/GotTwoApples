//! Leak-proof asynchronous ped model streaming request bookkeeping.
//!
//! Directly fixes the S4 A.2 bug where `COOP_MODELS_REQUESTED` pinned up to 32
//! `strRequest` tokens forever without calling `release_model_request`,
//! saturating streaming slots and blocking all further remote peer model loads.
//!
//! Every streaming token acquired via [`ModelStreamingOps::request_model`] is
//! guaranteed to be released via [`ModelStreamingOps::release_request`] on one
//! of four deterministic paths:
//! 1. Immediately when `is_loaded(mid)` becomes `true`;
//! 2. Immediately when the request expires (`now_ms - requested_at_ms >= timeout_ms`);
//! 3. Immediately if a duplicate/overflow request is rejected;
//! 4. On explicit [`ModelRequestBook::release_all`] (session leave / teardown).

use crate::ped::rvas::INVALID_MODEL_ID;

/// Default maximum simultaneous in-flight ped model streaming requests.
pub const DEFAULT_MAX_INFLIGHT_MODELS: usize = 64;
/// Default timeout (ms) before an unfinished model request token is released.
pub const DEFAULT_MODEL_TIMEOUT_MS: f64 = 5_000.0;

/// Abstraction over the 4 game-thread streaming natives so the bookkeeping logic
/// can be exhaustively unit-tested without game memory.
pub trait ModelStreamingOps {
    /// Resolves a 64-bit model hash to its `fwModelId` (or `INVALID_MODEL_ID`).
    fn resolve_model_id(&mut self, hash64: u64) -> u32;
    /// Returns `true` if `fw_model_id` is currently resident in memory.
    fn is_loaded(&mut self, fw_model_id: u32) -> bool;
    /// Issues a streaming request for `fw_model_id` and returns its `strRequest` token.
    fn request_model(&mut self, fw_model_id: u32) -> u32;
    /// Releases an active `strRequest` token and zeros it.
    fn release_request(&mut self, token: &mut u32);
}

/// Outcome of polling or requesting a ped model via [`ModelRequestBook::poll_or_request`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelPoll {
    /// Model is resident and ready to spawn with this `fwModelId`.
    Ready(u32),
    /// Async streaming request is active; caller should retry on a later frame.
    Loading { model_id: u32, newly_requested: bool },
    /// Model hash does not resolve to any valid `fwModelId`.
    InvalidModel,
    /// In-flight queue is at capacity; caller may fall back or retry after expiry.
    QueueFull,
}

#[derive(Clone, Copy, Debug)]
struct InflightEntry {
    hash64: u64,
    model_id: u32,
    token: u32,
    requested_at_ms: f64,
}

/// Diagnostic counters proving zero leaked `strRequest` tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelBookStats {
    pub active_requests: usize,
    pub total_requested: u64,
    pub total_released: u64,
    pub total_ready: u64,
    pub total_expired: u64,
}

/// Leak-proof table of in-flight `strRequest` ped model streaming handles.
#[derive(Debug)]
pub struct ModelRequestBook {
    inflight: Vec<InflightEntry>,
    max_inflight: usize,
    timeout_ms: f64,
    stats: ModelBookStats,
}

impl Default for ModelRequestBook {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_INFLIGHT_MODELS, DEFAULT_MODEL_TIMEOUT_MS)
    }
}

impl ModelRequestBook {
    /// Creates a new model request book with explicit capacity and expiry timeout.
    pub fn new(max_inflight: usize, timeout_ms: f64) -> Self {
        let cap = max_inflight.max(1);
        let timeout = if timeout_ms.is_finite() && timeout_ms > 0.0 {
            timeout_ms
        } else {
            DEFAULT_MODEL_TIMEOUT_MS
        };
        Self {
            inflight: Vec::with_capacity(cap.min(64)),
            max_inflight: cap,
            timeout_ms: timeout,
            stats: ModelBookStats::default(),
        }
    }

    #[inline]
    pub fn active_count(&self) -> usize {
        self.inflight.len()
    }

    #[inline]
    pub fn stats(&self) -> ModelBookStats {
        ModelBookStats {
            active_requests: self.inflight.len(),
            ..self.stats
        }
    }

    /// Returns `true` if `hash64` currently has an active in-flight request.
    pub fn is_loading(&self, hash64: u64) -> bool {
        self.inflight.iter().any(|e| e.hash64 == hash64)
    }

    /// Reaps any loaded or timed-out requests, releasing their `strRequest` tokens.
    pub fn reap(&mut self, now_ms: f64, ops: &mut impl ModelStreamingOps) -> usize {
        let mut released = 0usize;
        let mut i = 0usize;
        while i < self.inflight.len() {
            let entry = self.inflight[i];
            let loaded = ops.is_loaded(entry.model_id);
            let expired = now_ms - entry.requested_at_ms >= self.timeout_ms;
            if loaded || expired {
                let mut removed = self.inflight.swap_remove(i);
                ops.release_request(&mut removed.token);
                self.stats.total_released += 1;
                if loaded {
                    self.stats.total_ready += 1;
                } else {
                    self.stats.total_expired += 1;
                }
                released += 1;
            } else {
                i += 1;
            }
        }
        released
    }

    /// Polls `hash64` for readiness, requesting it asynchronously if not yet
    /// resident and always releasing `strRequest` tokens once loaded or expired.
    pub fn poll_or_request(
        &mut self,
        hash64: u64,
        now_ms: f64,
        ops: &mut impl ModelStreamingOps,
    ) -> ModelPoll {
        // Always reap expired/completed requests first so slots never stall.
        self.reap(now_ms, ops);

        if hash64 == 0 {
            return ModelPoll::InvalidModel;
        }
        let mid = ops.resolve_model_id(hash64);
        if (mid & INVALID_MODEL_ID) == INVALID_MODEL_ID {
            return ModelPoll::InvalidModel;
        }

        if ops.is_loaded(mid) {
            // Release any lingering token for this model ID right away.
            let mut i = 0usize;
            while i < self.inflight.len() {
                if self.inflight[i].model_id == mid {
                    let mut removed = self.inflight.swap_remove(i);
                    ops.release_request(&mut removed.token);
                    self.stats.total_released += 1;
                    self.stats.total_ready += 1;
                } else {
                    i += 1;
                }
            }
            return ModelPoll::Ready(mid);
        }

        if let Some(existing) = self.inflight.iter().find(|e| e.model_id == mid) {
            return ModelPoll::Loading {
                model_id: existing.model_id,
                newly_requested: false,
            };
        }

        if self.inflight.len() >= self.max_inflight {
            return ModelPoll::QueueFull;
        }

        let mut token = ops.request_model(mid);
        self.stats.total_requested += 1;

        // If the engine already satisfied it synchronously, release immediately!
        if ops.is_loaded(mid) {
            ops.release_request(&mut token);
            self.stats.total_released += 1;
            self.stats.total_ready += 1;
            return ModelPoll::Ready(mid);
        }

        self.inflight.push(InflightEntry {
            hash64,
            model_id: mid,
            token,
            requested_at_ms: now_ms,
        });
        ModelPoll::Loading {
            model_id: mid,
            newly_requested: true,
        }
    }

    /// Cancels and releases a single model's in-flight request (if any).
    pub fn cancel(&mut self, hash64: u64, ops: &mut impl ModelStreamingOps) -> bool {
        if let Some(pos) = self.inflight.iter().position(|e| e.hash64 == hash64) {
            let mut removed = self.inflight.swap_remove(pos);
            ops.release_request(&mut removed.token);
            self.stats.total_released += 1;
            true
        } else {
            false
        }
    }

    /// Releases every outstanding streaming token (call on session teardown / leave).
    pub fn release_all(&mut self, ops: &mut impl ModelStreamingOps) -> usize {
        let n = self.inflight.len();
        for mut entry in self.inflight.drain(..) {
            ops.release_request(&mut entry.token);
            self.stats.total_released += 1;
        }
        n
    }
}
