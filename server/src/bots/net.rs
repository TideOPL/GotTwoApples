// SPDX-License-Identifier: GPL-3.0-or-later
//! A bot's UDP socket with a bad network in front of it: a share of the packets lost and the rest
//! held back a random time (jitter, which also reorders them), both on the way out and on the way in.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

/// A small fast random number generator (SplitMix64), so a run can be repeated from its seed.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x6A09_E667_F3BC_C909)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in [0, 1).
    pub fn unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    /// A number in [lo, hi).
    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }

    /// True with probability `p`.
    pub fn chance(&mut self, p: f32) -> bool {
        p > 0.0 && self.unit() < p
    }
}

/// How bad the simulated network is.
#[derive(Clone, Copy, Debug, Default)]
pub struct Impairment {
    /// Share of packets lost, 0..1, in each direction.
    pub loss: f32,
    /// Each packet that gets through is held back 0..jitter ms, in each direction.
    pub jitter_ms: u32,
}

type Queue = BinaryHeap<(Reverse<(Instant, u64)>, Vec<u8>)>;

/// One bot's socket to the server, through the [`Impairment`].
pub struct Link {
    sock: UdpSocket,
    server: SocketAddr,
    imp: Impairment,
    rng: Rng,
    outgoing: Queue,
    incoming: Queue,
    order: u64,
    /// Packets handed to the link, and how many of them it lost.
    pub sent: u64,
    pub lost_out: u64,
    /// Packets that arrived at the socket, and how many of them it lost.
    pub received: u64,
    pub lost_in: u64,
}

impl Link {
    pub fn new(sock: UdpSocket, server: SocketAddr, imp: Impairment, seed: u64) -> Self {
        Self {
            sock,
            server,
            imp,
            rng: Rng::new(seed),
            outgoing: Queue::new(),
            incoming: Queue::new(),
            order: 0,
            sent: 0,
            lost_out: 0,
            received: 0,
            lost_in: 0,
        }
    }

    fn hold(&mut self, now: Instant) -> Reverse<(Instant, u64)> {
        let delay = Duration::from_micros((self.rng.unit() * self.imp.jitter_ms as f32 * 1000.0) as u64);
        self.order += 1;
        Reverse((now + delay, self.order))
    }

    /// Queues a packet for the server (it may be lost or held back).
    pub fn send(&mut self, bytes: Vec<u8>, now: Instant) {
        self.sent += 1;
        if self.rng.chance(self.imp.loss) {
            self.lost_out += 1;
            return;
        }
        let key = self.hold(now);
        self.outgoing.push((key, bytes));
    }

    /// Sends a packet straight away, past the simulated network (the `BYE` when leaving).
    pub fn send_now(&self, bytes: &[u8]) {
        let _ = self.sock.send_to(bytes, self.server);
    }

    /// Sends what is due, reads the socket, and returns the packets due to arrive by `now`.
    pub fn pump(&mut self, now: Instant) -> Vec<Vec<u8>> {
        while self.outgoing.peek().is_some_and(|(Reverse((at, _)), _)| *at <= now) {
            if let Some((_, b)) = self.outgoing.pop() {
                let _ = self.sock.send_to(&b, self.server);
            }
        }
        let mut buf = [0u8; 2048];
        loop {
            match self.sock.recv_from(&mut buf) {
                Ok((n, _)) => {
                    self.received += 1;
                    if self.rng.chance(self.imp.loss) {
                        self.lost_in += 1;
                        continue;
                    }
                    let key = self.hold(now);
                    self.incoming.push((key, buf[..n].to_vec()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                // Windows reports an earlier send to a closed port here: carry on reading.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                Err(_) => break,
            }
        }
        let mut due = Vec::new();
        while self.incoming.peek().is_some_and(|(Reverse((at, _)), _)| *at <= now) {
            if let Some((_, b)) = self.incoming.pop() {
                due.push(b);
            }
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_is_repeatable_and_in_range() {
        let (mut a, mut b) = (Rng::new(7), Rng::new(7));
        for _ in 0..1000 {
            let x = a.unit();
            assert_eq!(x, b.unit());
            assert!((0.0..1.0).contains(&x));
        }
        let lost = (0..10_000).filter(|_| a.chance(0.1)).count();
        assert!((800..1200).contains(&lost), "{lost}");
    }
}
