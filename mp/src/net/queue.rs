// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded non-blocking queues with drop-oldest backpressure for the `mp-net` <-> game-thread seam.
//!
//! Designed per `docs/research/mp2/s5-perf.md` §4:
//! - Pre-allocated `VecDeque` capacity (zero heap growth during steady state).
//! - Lock is held strictly for `VecDeque` push/pop (~10–20 ns), NEVER across game calls or I/O.
//! - State queues drop the oldest item when full so the game thread and `mp-net` thread never block
//!   and always converge toward the freshest state.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Bounded FIFO ring queue with non-blocking drop-oldest backpressure and atomic telemetry.
pub struct BoundedRingQueue<T> {
    cap: usize,
    inner: Mutex<VecDeque<T>>,
    depth: AtomicUsize,
    high_water: AtomicUsize,
    dropped: AtomicU64,
}

impl<T> BoundedRingQueue<T> {
    /// Creates a bounded queue holding at most `capacity` items (clamped to `>= 1`).
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            cap,
            inner: Mutex::new(VecDeque::with_capacity(cap)),
            depth: AtomicUsize::new(0),
            high_water: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    /// Maximum capacity of this queue.
    #[inline]
    pub const fn capacity(&self) -> usize {
        self.cap
    }

    /// Current approximate number of queued items (lock-free atomic load).
    #[inline]
    pub fn len(&self) -> usize {
        self.depth.load(Ordering::Relaxed)
    }

    /// Returns `true` if the queue is currently empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Cumulative count of items dropped due to backpressure.
    #[inline]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Returns the peak observed queue depth since the last call and resets the high-water mark
    /// to the current depth (for 5-second profiler windows).
    pub fn take_high_water(&self) -> usize {
        let cur = self.depth.load(Ordering::Relaxed);
        self.high_water.swap(cur, Ordering::Relaxed).max(cur)
    }

    /// Pushes `item` without blocking. If the queue is full, evicts the **oldest** queued item,
    /// increments `dropped_count`, and inserts `item` at the back.
    ///
    /// Returns `true` if an oldest item had to be dropped.
    pub fn push_drop_oldest(&self, item: T) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut evicted = false;
        if guard.len() >= self.cap {
            let _ = guard.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
            evicted = true;
        }
        guard.push_back(item);
        let len = guard.len();
        self.depth.store(len, Ordering::Relaxed);
        self.high_water.fetch_max(len, Ordering::Relaxed);
        evicted
    }

    /// Non-blocking push that rejects `item` when full instead of dropping older items.
    /// Useful for ordered reliable/control events where evicting an older item would break order.
    pub fn try_push(&self, item: T) -> Result<(), T> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= self.cap {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return Err(item);
        }
        guard.push_back(item);
        let len = guard.len();
        self.depth.store(len, Ordering::Relaxed);
        self.high_water.fetch_max(len, Ordering::Relaxed);
        Ok(())
    }

    /// Pops one item from the front, or `None` if empty.
    pub fn pop(&self) -> Option<T> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let item = guard.pop_front();
        self.depth.store(guard.len(), Ordering::Relaxed);
        item
    }

    /// Drains up to `max_items` items into a caller-owned reusable `Vec` (zero allocations after
    /// warmup). Returns the number of items drained.
    pub fn drain_into(&self, out: &mut Vec<T>, max_items: usize) -> usize {
        if max_items == 0 || self.depth.load(Ordering::Relaxed) == 0 {
            return 0;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let count = guard.len().min(max_items);
        for _ in 0..count {
            if let Some(item) = guard.pop_front() {
                out.push(item);
            }
        }
        self.depth.store(guard.len(), Ordering::Relaxed);
        count
    }

    /// Removes all queued items.
    pub fn clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        self.depth.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_oldest_backpressure_keeps_newest_items_and_never_blocks() {
        let q = BoundedRingQueue::new(4);
        for i in 0..10u32 {
            let dropped = q.push_drop_oldest(i);
            assert_eq!(dropped, i >= 4);
        }
        assert_eq!(q.len(), 4);
        assert_eq!(q.dropped_count(), 6);
        assert_eq!(q.take_high_water(), 4);

        let mut drained = Vec::with_capacity(8);
        let n = q.drain_into(&mut drained, 8);
        assert_eq!(n, 4);
        assert_eq!(drained, vec![6, 7, 8, 9]);
        assert!(q.is_empty());
    }

    #[test]
    fn drain_into_respects_max_items_and_reuses_buffer() {
        let q = BoundedRingQueue::new(16);
        for i in 1..=10u32 {
            assert!(!q.push_drop_oldest(i));
        }
        let mut buf = Vec::with_capacity(16);
        assert_eq!(q.drain_into(&mut buf, 4), 4);
        assert_eq!(buf, vec![1, 2, 3, 4]);
        assert_eq!(q.len(), 6);

        buf.clear();
        assert_eq!(q.drain_into(&mut buf, 10), 6);
        assert_eq!(buf, vec![5, 6, 7, 8, 9, 10]);
        assert!(q.is_empty());
    }

    #[test]
    fn try_push_rejects_when_full_without_dropping_oldest() {
        let q = BoundedRingQueue::new(2);
        assert!(q.try_push(10).is_ok());
        assert!(q.try_push(20).is_ok());
        assert_eq!(q.try_push(30), Err(30));
        assert_eq!(q.dropped_count(), 1);
        assert_eq!(q.pop(), Some(10));
        assert_eq!(q.pop(), Some(20));
        assert_eq!(q.pop(), None);
    }
}
