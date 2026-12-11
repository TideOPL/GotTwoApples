// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded, latest-wins packet intake replacing the unbounded `mpsc::channel`.
//!
//! Incoming unreliable state packets (`PlayerState = 9`, `VehicleState = 10`,
//! `EntityState = 14`, `PlayerPose = 19`) are coalesced per `(SocketAddr, packet_type)` so a
//! burst or momentary CPU spike can never accumulate a multi-second backlog or unbounded RSS.
//! Control and reliable packets (`Hello`, `Ping`, `Pong`, `Bye`, `InfoRequest`,
//! `ReliableEvents`, `EntityAdmitRequest`, `AckOnly`, and version-mismatch probes) are placed
//! in a separate FIFO queue, drained ahead of bulk state updates, and never dropped.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use gottwoapples_mp_proto::{HEADER_SIZE, LEGACY_V2_MAGIC, MAGIC, PROTO_VERSION, PacketType};

/// Maximum distinct `(SocketAddr, packet_type)` keys held in the coalescing map at once
/// (far above `64 * 4 = 256` legitimate players while bounding memory under spoofed floods).
const MAX_COALESCED_KEYS: usize = 4096;
/// Maximum reusable `Vec<u8>` buffers kept in the freelist to avoid per-packet allocations.
const MAX_POOL_BUFFERS: usize = 512;
/// Maximum control/reliable packets drained in one burst before yielding back to the main loop.
const MAX_RELIABLE_PER_BURST: usize = 512;
/// Maximum sequence backward distance treated as in-burst UDP reordering rather than a reconnect.
const REORDER_WINDOW: u16 = 1000;

/// Classification of an incoming raw datagram for intake queuing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IntakeKind {
    /// Latest-wins unreliable state packet, coalesced by `(src, packet_type)`.
    CoalescedState { packet_type: u8, seq: u16 },
    /// Control / reliable / version-mismatch packet that must never be dropped.
    Reliable,
    /// Unrelated non-G2MP/non-MYCP junk datagram that `Packet::decode` would ignore anyway.
    Ignore,
}

#[inline]
fn classify_datagram(bytes: &[u8]) -> IntakeKind {
    if bytes.len() < 5 {
        return IntakeKind::Ignore;
    }
    let magic = &bytes[0..4];
    if magic == LEGACY_V2_MAGIC {
        return IntakeKind::Reliable;
    }
    if magic != MAGIC {
        return IntakeKind::Ignore;
    }
    if bytes[4] != PROTO_VERSION {
        // Keep wrong-version G2MP datagrams so the server returns a clean VersionMismatch Refuse.
        return IntakeKind::Reliable;
    }
    if bytes.len() < HEADER_SIZE {
        return IntakeKind::Ignore;
    }
    let ty = bytes[5];
    if is_coalesced_state_type(ty) {
        let seq = if ty == PacketType::PlayerPose as u8 && bytes.len() >= 22 {
            u16::from_le_bytes([bytes[20], bytes[21]])
        } else {
            u16::from_le_bytes([bytes[6], bytes[7]])
        };
        IntakeKind::CoalescedState { packet_type: ty, seq }
    } else {
        IntakeKind::Reliable
    }
}

/// Returns `true` for unreliable state packet types that are coalesced latest-wins per
/// `(sender, packet_type)` within a burst: `PlayerState (9)`, `VehicleState (10)`,
/// `EntityState (14)`, and `PlayerPose (19)`.
#[inline]
pub fn is_coalesced_state_type(packet_type: u8) -> bool {
    matches!(packet_type, 9 | 10 | 14 | 19)
}

#[inline]
fn is_older_in_burst(incoming_seq: u16, existing_seq: u16) -> bool {
    let behind = existing_seq.wrapping_sub(incoming_seq);
    behind != 0 && behind < REORDER_WINDOW
}

struct CoalescedEntry {
    seq: u16,
    bytes: Vec<u8>,
}

/// Single-threaded bounded burst coalescer used directly on the server loop for direct UDP
/// socket burst draining and wrapped by [`PacketIntake`] for multi-producer (WebSocket) mode.
pub struct BurstCoalescer {
    reliable: VecDeque<(SocketAddr, Vec<u8>)>,
    latest: HashMap<(SocketAddr, u8), CoalescedEntry>,
    pool: Vec<Vec<u8>>,
    coalesced_overwrites: u64,
}

impl BurstCoalescer {
    pub fn new() -> Self {
        Self {
            reliable: VecDeque::with_capacity(64),
            latest: HashMap::with_capacity(256),
            pool: Vec::with_capacity(MAX_POOL_BUFFERS),
            coalesced_overwrites: 0,
        }
    }

    #[inline]
    fn take_buf(&mut self, min_cap: usize) -> Vec<u8> {
        if let Some(mut b) = self.pool.pop() {
            b.clear();
            if b.capacity() < min_cap {
                b.reserve(min_cap - b.capacity());
            }
            b
        } else {
            Vec::with_capacity(min_cap.max(128))
        }
    }

    #[inline]
    fn recycle_buf(&mut self, mut buf: Vec<u8>) {
        if self.pool.len() < MAX_POOL_BUFFERS && buf.capacity() <= 2048 {
            buf.clear();
            self.pool.push(buf);
        }
    }

    /// Returns `true` if any reliable or coalesced state packets are queued.
    #[inline]
    pub fn has_work(&self) -> bool {
        !self.reliable.is_empty() || !self.latest.is_empty()
    }

    /// Pushes a raw datagram slice into the burst. Returns `true` if accepted (not ignored junk).
    #[inline]
    pub fn push_slice(&mut self, src: SocketAddr, bytes: &[u8]) -> bool {
        let kind = classify_datagram(bytes);
        match kind {
            IntakeKind::CoalescedState { packet_type, seq } => {
                let key = (src, packet_type);
                if let Some(existing) = self.latest.get_mut(&key) {
                    if is_older_in_burst(seq, existing.seq) {
                        return false;
                    }
                    existing.seq = seq;
                    existing.bytes.clear();
                    existing.bytes.extend_from_slice(bytes);
                    self.coalesced_overwrites = self.coalesced_overwrites.saturating_add(1);
                } else if self.latest.len() < MAX_COALESCED_KEYS {
                    let mut buf = self.take_buf(bytes.len());
                    buf.extend_from_slice(bytes);
                    self.latest.insert(key, CoalescedEntry { seq, bytes: buf });
                }
                true
            }
            IntakeKind::Reliable => {
                let mut buf = self.take_buf(bytes.len());
                buf.extend_from_slice(bytes);
                self.reliable.push_back((src, buf));
                true
            }
            IntakeKind::Ignore => false,
        }
    }

    /// Pushes an owned `Vec<u8>` datagram into the burst. Returns `true` if accepted.
    #[inline]
    pub fn push_vec(&mut self, src: SocketAddr, bytes: Vec<u8>) -> bool {
        let kind = classify_datagram(&bytes);
        match kind {
            IntakeKind::CoalescedState { packet_type, seq } => {
                let key = (src, packet_type);
                if let Some(existing) = self.latest.get_mut(&key) {
                    if is_older_in_burst(seq, existing.seq) {
                        self.recycle_buf(bytes);
                        return false;
                    }
                    let old = std::mem::replace(&mut existing.bytes, bytes);
                    existing.seq = seq;
                    self.recycle_buf(old);
                    self.coalesced_overwrites = self.coalesced_overwrites.saturating_add(1);
                } else if self.latest.len() < MAX_COALESCED_KEYS {
                    self.latest.insert(key, CoalescedEntry { seq, bytes });
                }
                true
            }
            IntakeKind::Reliable => {
                self.reliable.push_back((src, bytes));
                true
            }
            IntakeKind::Ignore => false,
        }
    }

    /// Recycles any buffers left in `reliable_out` / `state_out` back into the internal pool.
    #[inline]
    pub fn recycle(
        &mut self,
        reliable_out: &mut Vec<(SocketAddr, Vec<u8>)>,
        state_out: &mut Vec<(SocketAddr, Vec<u8>)>,
    ) {
        for (_, buf) in reliable_out.drain(..) {
            self.recycle_buf(buf);
        }
        for (_, buf) in state_out.drain(..) {
            self.recycle_buf(buf);
        }
    }

    /// Drains queued reliable (FIFO) and coalesced state packets into the caller's reusable vecs.
    #[inline]
    pub fn drain_into(
        &mut self,
        reliable_out: &mut Vec<(SocketAddr, Vec<u8>)>,
        state_out: &mut Vec<(SocketAddr, Vec<u8>)>,
    ) {
        let take_rel = self.reliable.len().min(MAX_RELIABLE_PER_BURST);
        for _ in 0..take_rel {
            if let Some(item) = self.reliable.pop_front() {
                reliable_out.push(item);
            }
        }
        for ((src, _ty), entry) in self.latest.drain() {
            state_out.push((src, entry.bytes));
        }
    }

    /// Returns the number of unreliable state packets superseded by newer packets in the same burst.
    pub fn coalesced_overwrites(&self) -> u64 {
        self.coalesced_overwrites
    }
}

impl Default for BurstCoalescer {
    fn default() -> Self {
        Self::new()
    }
}

struct IntakeState {
    coalescer: BurstCoalescer,
    waiting: bool,
    woken: bool,
    closed: bool,
}

/// Thread-safe bounded, latest-wins packet intake shared by UDP reader threads, the optional
/// WebSocket bridge, and the main server loop.
pub struct PacketIntake {
    state: Mutex<IntakeState>,
    cvar: Condvar,
}

impl PacketIntake {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(IntakeState {
                coalescer: BurstCoalescer::new(),
                waiting: false,
                woken: false,
                closed: false,
            }),
            cvar: Condvar::new(),
        }
    }

    /// Pushes a raw datagram slice from `src`. Returns `false` once [`Self::close`] has been called.
    pub fn push_slice(&self, src: SocketAddr, bytes: &[u8]) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return false;
        }
        if guard.coalescer.push_slice(src, bytes) && guard.waiting {
            guard.waiting = false;
            self.cvar.notify_one();
        }
        true
    }

    /// Pushes an owned `Vec<u8>` datagram from `src` (used by the WebSocket bridge).
    /// Returns `false` once [`Self::close`] has been called.
    pub fn push_vec(&self, src: SocketAddr, bytes: Vec<u8>) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return false;
        }
        if guard.coalescer.push_vec(src, bytes) && guard.waiting {
            guard.waiting = false;
            self.cvar.notify_one();
        }
        true
    }

    /// Wakes the server thread immediately (e.g. for a control command or shutdown).
    pub fn wake(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.woken = true;
        if guard.waiting {
            guard.waiting = false;
            self.cvar.notify_one();
        }
    }

    /// Marks the intake closed so producers stop cleanly and wakes the server thread.
    pub fn close(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed = true;
        guard.woken = true;
        self.cvar.notify_all();
    }

    /// Recycles any buffers left in `reliable_out` / `state_out`, waits up to `timeout` if no
    /// packets are ready, and drains the current burst into `reliable_out` (FIFO) and `state_out`
    /// (latest-wins per `(sender, type)`).
    pub fn wait_and_drain(
        &self,
        reliable_out: &mut Vec<(SocketAddr, Vec<u8>)>,
        state_out: &mut Vec<(SocketAddr, Vec<u8>)>,
        timeout: Duration,
    ) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.coalescer.recycle(reliable_out, state_out);

        if !guard.coalescer.has_work() && !guard.woken && !guard.closed && !timeout.is_zero() {
            guard.waiting = true;
            let (g, _) = self
                .cvar
                .wait_timeout(guard, timeout)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
            guard.waiting = false;
        }
        guard.woken = false;
        guard.coalescer.drain_into(reliable_out, state_out);
    }

    /// Non-blocking drain of the currently queued burst (reusing buffers in `reliable_out` and
    /// `state_out`). Returns `true` if any packets were drained.
    pub fn try_drain(
        &self,
        reliable_out: &mut Vec<(SocketAddr, Vec<u8>)>,
        state_out: &mut Vec<(SocketAddr, Vec<u8>)>,
    ) -> bool {
        self.wait_and_drain(reliable_out, state_out, Duration::ZERO);
        !reliable_out.is_empty() || !state_out.is_empty()
    }

    /// Returns the number of unreliable state packets superseded by newer packets in the same burst.
    pub fn coalesced_overwrites(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .coalescer
            .coalesced_overwrites()
    }
}

impl Default for PacketIntake {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gottwoapples_mp_proto::{
        BoneRotation, Bye, ByeReason, CompactCarState, CompactEntityState, EntityStateEntry,
        EntityStateMsg, EventPayload, Hello, InfoRequest, MP_VERSION, Packet, Payload, Ping,
        PlayerPoseMsg, PlayerState, PlayerStateMsg, Pong, ReliableEvent, ReliableEventsMsg,
        VehicleState, caps, pose_flag,
    };

    fn test_addr(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[test]
    fn coalesces_unreliable_states_latest_wins_and_never_drops_reliable() {
        let intake = PacketIntake::new();
        let a = test_addr(40_001);
        let b = test_addr(40_002);

        let mut expected_reliable_types = Vec::new();
        for i in 1u16..=10 {
            let ps = Packet::new(
                i,
                0,
                0,
                u32::from(i) * 33,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState { pos: [f32::from(i), 0.0, 0.0], ..PlayerState::default() },
                }),
            )
            .encode()
            .unwrap();
            assert!(intake.push_slice(a, &ps));

            let vs = Packet::new(
                100 + i,
                0,
                0,
                u32::from(i) * 33,
                Payload::VehicleState(VehicleState {
                    net_id: 7,
                    pos: [f32::from(i) * 2.0, 0.0, 0.0],
                    ..VehicleState::default()
                }),
            )
            .encode()
            .unwrap();
            assert!(intake.push_slice(a, &vs));

            let es = Packet::new(
                200 + i,
                0,
                0,
                u32::from(i) * 33,
                Payload::EntityState(EntityStateMsg {
                    entries: vec![EntityStateEntry {
                        net_id: 99,
                        state: CompactEntityState::Vehicle(CompactCarState {
                            pos: [f32::from(i), 1.0, 0.0],
                            ..CompactCarState::default()
                        }),
                    }],
                }),
            )
            .encode()
            .unwrap();
            assert!(intake.push_slice(a, &es));

            let pose = Packet::new(
                300 + i,
                0,
                0,
                u32::from(i) * 33,
                Payload::PlayerPose(PlayerPoseMsg {
                    pose_seq: 500 + i,
                    flags: pose_flag::KEYFRAME,
                    bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
                    ..PlayerPoseMsg::default()
                }),
            )
            .encode()
            .unwrap();
            assert!(intake.push_slice(a, &pose));

            let (pkt, ty) = match i % 6 {
                1 => (
                    Packet::new(
                        i,
                        0,
                        0,
                        i.into(),
                        Payload::Hello(Hello {
                            nonce: u32::from(i),
                            mp_version: MP_VERSION.into(),
                            player_name: format!("P{i}"),
                            caps: caps::ALL_V3,
                        }),
                    ),
                    PacketType::Hello,
                ),
                2 => (
                    Packet::new(
                        i,
                        0,
                        0,
                        i.into(),
                        Payload::Ping(Ping { client_time_ms: i.into(), nonce: i.into() }),
                    ),
                    PacketType::Ping,
                ),
                3 => (
                    Packet::new(
                        i,
                        0,
                        0,
                        i.into(),
                        Payload::Pong(Pong {
                            client_time_ms: i.into(),
                            server_rx_ms: i.into(),
                            server_tx_ms: i.into(),
                            nonce: i.into(),
                        }),
                    ),
                    PacketType::Pong,
                ),
                4 => (
                    Packet::new(
                        i,
                        0,
                        0,
                        i.into(),
                        Payload::ReliableEvents(ReliableEventsMsg {
                            events: vec![ReliableEvent {
                                event_seq: i,
                                sender_id: 1,
                                payload: EventPayload::Chat { text: format!("msg-{i}") },
                            }],
                        }),
                    ),
                    PacketType::ReliableEvents,
                ),
                5 => (
                    Packet::new(
                        i,
                        0,
                        0,
                        i.into(),
                        Payload::Bye(Bye { reason: ByeReason::Leaving, session_token: 42 }),
                    ),
                    PacketType::Bye,
                ),
                _ => (
                    Packet::new(i, 0, 0, i.into(), Payload::InfoRequest(InfoRequest { nonce: i.into() })),
                    PacketType::InfoRequest,
                ),
            };
            assert!(intake.push_slice(a, &pkt.encode().unwrap()));
            expected_reliable_types.push((i, ty));
        }

        // Push an out-of-order older PlayerState (seq=5) and older PlayerPose (pose_seq=504)
        // for sender A; the newer seq=10 / pose_seq=510 must win!
        let stale_ps = Packet::new(
            5,
            0,
            0,
            100,
            Payload::PlayerState(PlayerStateMsg {
                player_id: 0,
                state: PlayerState { pos: [999.0, 0.0, 0.0], ..PlayerState::default() },
            }),
        )
        .encode()
        .unwrap();
        assert!(intake.push_slice(a, &stale_ps));

        let stale_pose = Packet::new(
            304,
            0,
            0,
            100,
            Payload::PlayerPose(PlayerPoseMsg {
                pose_seq: 504,
                flags: pose_flag::KEYFRAME,
                bones: vec![BoneRotation::new(0, [0.0, 0.0, 0.0, 1.0])],
                ..PlayerPoseMsg::default()
            }),
        )
        .encode()
        .unwrap();
        assert!(intake.push_slice(a, &stale_pose));

        for i in 1u16..=3 {
            let ps_b = Packet::new(
                i,
                0,
                0,
                u32::from(i) * 33,
                Payload::PlayerState(PlayerStateMsg {
                    player_id: 0,
                    state: PlayerState { pos: [0.0, f32::from(i), 0.0], ..PlayerState::default() },
                }),
            )
            .encode()
            .unwrap();
            assert!(intake.push_slice(b, &ps_b));
        }

        let mut legacy = Vec::from(LEGACY_V2_MAGIC);
        legacy.push(2);
        legacy.extend_from_slice(&[0u8; 16]);
        assert!(intake.push_slice(b, &legacy));

        let mut rel = Vec::new();
        let mut states = Vec::new();
        assert!(intake.try_drain(&mut rel, &mut states));

        assert_eq!(rel.len(), expected_reliable_types.len() + 1);
        for (idx, (exp_seq, exp_ty)) in expected_reliable_types.iter().enumerate() {
            let (src, bytes) = &rel[idx];
            assert_eq!(*src, a);
            let pkt = Packet::decode(bytes).expect("valid reliable packet");
            assert_eq!(pkt.header.packet_type, *exp_ty);
            assert_eq!(pkt.header.seq, *exp_seq);
        }
        assert_eq!(rel.last().unwrap().0, b);
        assert_eq!(&rel.last().unwrap().1[0..4], &LEGACY_V2_MAGIC);

        assert_eq!(states.len(), 5);
        for (src, bytes) in &states {
            let pkt = Packet::decode(bytes).expect("valid state packet");
            match (*src, pkt.payload) {
                (s, Payload::PlayerState(m)) if s == a => {
                    assert_eq!(pkt.header.seq, 10, "newest PlayerState seq must win");
                    assert_eq!(m.state.pos[0], 10.0);
                }
                (s, Payload::VehicleState(v)) if s == a => {
                    assert_eq!(pkt.header.seq, 110, "newest VehicleState seq must win");
                    assert_eq!(v.pos[0], 20.0);
                }
                (s, Payload::EntityState(_)) if s == a => {
                    assert_eq!(pkt.header.seq, 210, "newest EntityState seq must win");
                }
                (s, Payload::PlayerPose(p)) if s == a => {
                    assert_eq!(p.pose_seq, 510, "newest PlayerPose pose_seq must win");
                }
                (s, Payload::PlayerState(m)) if s == b => {
                    assert_eq!(pkt.header.seq, 3);
                    assert_eq!(m.state.pos[1], 3.0);
                }
                other => panic!("unexpected coalesced entry: {other:?}"),
            }
        }
    }
}
