# GotTwoApples MP v3 Server Load Test (32–100 Simulated Players)

> **Scope:** Empirical load test of the unmodified `gottwoapples-mp-server` (`1.0.1`, protocol v3) running strictly locally on `127.0.0.1` (`public = false`, `tunnel = false`, `upnp = false`, no server-list heartbeat) using the new headless UDP load generator [`mp-server/examples/loadtest.rs`](../../mp-server/examples/loadtest.rs). No server, protocol, or client runtime code was modified.

---

## Executive Verdict

**Can one unmodified `gottwoapples-mp-server` hold 64 players with 30 Hz ~1 KB `PlayerPose` sync enabled?**

**No — not in its current single-threaded, unculled state.**

The server stayed completely stable (zero panics, zero warnings/errors, zero kicks, zero timeouts, zero wire packet drops on loopback) and enforced its `MAX_PLAYERS_LIMIT = 64` cap cleanly (`64 admitted / 36 refused` with `RefuseReason::ServerFull`), **but it saturates 100% of one CPU core at ~42–45 players** and collapses into unbounded queue latency at 64 players:

- **At 64 players (pose ON, 2-minute runs):** Single-core CPU hits **93.6–99.6% median (102.9% peak)**; inbound packets pile up inside the unbounded `mpsc::channel` (`mp-server/src/lib.rs:343`) faster than the single server loop can relay them. Round-trip ping climbs linearly from sub-millisecond to **28.7 s** (64-bot run) and **50.7 s** (100-bot run) after 2 minutes, while server RSS grows linearly from **10–14 MB to 94–162 MB** (+0.75 to +1.32 MB/s of queued packets). Once lag passes `MAX_RTO_MS = 2,000 ms`, a reliable-channel retransmission storm amplifies reliable egress by ~10×.
- **Even with `PlayerPose` completely disabled (`--no-pose`) at 64 players:** The server *still* saturates **98.5% of 1 core** and builds a **2.2 s** backlog in 30 seconds (`152.5 kpps` ceiling), proving that **O(n²) unculled `PlayerState`/`VehicleState` fan-out (`~162.5 kpps`) + per-datagram `sync_snapshots` (`lib.rs:454, 464`)** already exceeds the single-threaded server loop before pose sync is even added.
- **At 32 players (pose ON, 30 s):** The server is completely healthy on CPU (**43.0% of 1 core**, **0.17 ms median / 2.92 ms p99 ping**, **6.62 MB flat RSS**, **0.00% drops**, exact **29.99 / 15.99 / 10.04 Hz** pose tiers).
- **Bandwidth reality check (home upload vs. dedicated host):** Even when CPU is healthy at 32 players (20 clustered), server upload is **20.65 MB/s (173.2 Mbps)**. Unthrottled 64-player demand with ~1 KB poses is **~40 MB/s (~335 Mbps, ~194 kpps)** server egress and **~1.0 MB/s (~8.5 Mbps)** peak Close-cluster client download. A player's home *download* can handle 8.5 Mbps, but a typical residential *upload* (10–40 Mbps cable / 50–100 Mbps mid-tier fiber) cannot host more than **~8–12 clustered players** with ~1 KB poses — 32–64+ players requires a dedicated server (≥500 Mbps–1 Gbps NIC) plus spatial culling and smaller pose deltas.

---

## 1. Test Environment & Workload

- **Host:** Windows x64, 16 logical CPUs, loopback UDP (`127.0.0.1`, ports `21020–21025`).
- **Server binary:** `target/release/gottwoapples-mp-server.exe` (`--max-players 64 --private --no-tunnel --no-upnp`, explicit local INI, `MP_PUBLIC=false`, no `MP_MASTER_URL`).
- **Load generator:** `target/release/examples/loadtest.exe` (6 worker threads multiplexing non-blocking `UdpSocket`s; `caps::ALL_V3` = `RELIABLE_EVENTS | TRAFFIC_REGISTRY | AIRCRAFT_SYNC | VEHICLE_RADIO | CHAT | WORLD_SYNC | PED_LOOKS | VEHICLE_LOOKS | PED_POSE`; 5 ms join stagger).
- **Spatial layout (for admitted bots):**
  - **20 bots (`CloseCluster`)**: orbiting at `r = 4.5–10.2 m` (`<= 21 m` pairwise diameter, so all `20 × 19 = 380` intra-cluster pairs remain strictly in `PoseRelayTier::Close <= 25 m`; 18 walking/running + 2 slow cruisers).
  - **12 bots (`MidRing`)**: `r = 38–46 m` from origin (`28–56 m` from CloseCluster; 4 drivers at `18 m/s`, 8 on foot).
  - **14 bots (`FarRing`)**: `r = 78–102 m` from origin (`68–112 m` from CloseCluster; 6 drivers at `26 m/s`, 8 on foot).
  - **18 bots (`OuterCulled`)**: `r = 160–480 m` from origin (`> 145 m` from CloseCluster; 10 fast drivers at `34 m/s`, 8 on foot).
  - Total drivers at 64 admitted: **22 / 64 (34.4%)**, each sending 30 Hz `VehicleState` (~103 B avg, periodic `VehicleRadio` every 2.5 s) plus `PlayerState` (`pflag::IN_VEHICLE`).
- **Pose payload (`gottwoapples_mp_proto::pose`):** Every connected bot sends 30 Hz `PlayerPoseMsg` with `bone_set_id = 0x560`, 2 MetaPed clothing parts (10 bones each = `171 B`), and bitmask-encoded `part0` rotations: **1,060 B** keyframes (136 bones) every 15 frames and **962 B** deltas (120 bones) on intervening frames (**~969 B** average TX; **~803 B** after server clothing strip beyond 25 m).
- **Reliable events:** Initial + periodic `PedLooks` (12 items, every 20–30 s), `VehicleLooks` (10 parts, drivers), and `Chat` (every 15–25 s), plus the server's 1 Hz multi-part reliable roster broadcast and 1 Hz bidirectional `Ping`/`Pong`.

Repro command:
```powershell
cargo +stable-x86_64-pc-windows-msvc build --release -p gottwoapples-mp-server --bin gottwoapples-mp-server --example loadtest
cargo +stable-x86_64-pc-windows-msvc run --release -p gottwoapples-mp-server --example loadtest -- --bots 100 --secs 120 --addr 127.0.0.1:21020
```

---

## 2. Measured Results

### 2.1 Primary 2-Minute Runs (`100 bots` & `64 bots`, `MP_MAX_PLAYERS=64`) + Scaling Sweeps

| Metric | **100 bots · 120 s** *(cap 64, pose ON)* | **64 bots · 120 s** *(cap 64, pose ON)* | **64 bots · 30 s** *(pose OFF)* | **48 bots · 30 s** *(pose ON)* | **32 bots · 30 s** *(pose ON)* |
| :--- | ---: | ---: | ---: | ---: | ---: |
| **Joins admitted / refused** | **64 / 36** | **64 / 0** | 64 / 0 | 48 / 0 | 32 / 0 |
| **Refusal reason** | `36× ServerFull` (`"The server is full."`) | — | — | — | — |
| **Join latency (p50 / p99 / max)** | 0.88 / 28.88 / 37.76 ms | 0.51 / 14.67 / 17.35 ms | 0.59 / 5.46 / 7.08 ms | 0.70 / 5.83 / 5.83 ms | 0.68 / 2.00 / 2.00 ms |
| **Server CPU (1-core median / max)** | **93.6% / 102.9%** | **99.6% / 102.9%** | **98.5% / 101.2%** | **88.9% / 97.1%** | **43.0% / 52.4%** |
| **Server CPU (16-core system median)** | 5.85% | 6.22% | 6.15% | 5.55% | 2.69% |
| **Server RSS (min → end / peak)** | **13.6 → 161.7 / 166.5 MB** | **10.1 → 94.3 / 98.5 MB** | 7.6 → 8.5 / 9.0 MB | 7.2 → 10.7 / 11.0 MB | **6.6 → 6.6 / 6.7 MB** |
| **Server Private Mem (end)** | 158.9 MB | 91.7 MB | 3.6 MB | 5.8 MB | 1.8 MB |
| **Client TX bytes/s (p50 / p99)** | 31.3 / 34.4 KB/s | 31.0 / 34.1 KB/s | 2.3 / 5.4 KB/s | 30.7 / 33.7 KB/s | 30.6 / 33.7 KB/s |
| **Client TX pkts/s (p50 / p99)** | 96.7 / 126.8 pps | 85.4 / 115.5 pps | 38.8 / 68.9 pps | 67.1 / 97.2 pps | 65.9 / 95.9 pps |
| **Client RX bytes/s (p50 / p99)** | **475.0 / 657.8 KB/s** (3.89 / 5.39 Mbps) | **538.0 / 788.4 KB/s** (4.41 / 6.46 Mbps) | 189.8 / 189.8 KB/s (1.55 Mbps) | 590.9 / 879.8 KB/s (4.84 / 7.21 Mbps) | 775.0 / 775.0 KB/s (6.35 Mbps) |
| **Client RX pkts/s (p50 / p99)** | 1,919.8 / 2,092.8 pps | 2,413.2 / 2,660.3 pps | 2,393.0 / 2,393.0 pps | 2,285.0 / 2,553.9 pps | 1,877.9 / 1,877.9 pps |
| **Aggregate Server RX** | 2.02 MB/s · 6.84 kpps | 2.00 MB/s · 6.12 kpps | 0.21 MB/s · 3.14 kpps | 1.48 MB/s · 3.64 kpps | 0.98 MB/s · 2.29 kpps |
| **Aggregate Server TX** | **27.06 MB/s (227 Mbps) · 118.1 kpps** | **30.97 MB/s (260 Mbps) · 149.7 kpps** | 11.80 MB/s (99 Mbps) · 152.5 kpps | 30.35 MB/s (255 Mbps) · 110.9 kpps | 20.65 MB/s (173 Mbps) · 56.6 kpps |
| **Ping RTT (p50 / p99 / max)** | **26,660 / 50,238 / 50,656 ms** | **8,469 / 27,736 / 28,687 ms** | 753 / 2,147 / 2,198 ms | 1,086 / 1,801 / 1,808 ms | **0.17 / 2.92 / 5.87 ms** |
| **PlayerState relay lat (p50 / p99)** | 25,684 / 50,263 ms | 8,344 / 27,701 ms | 750 / 2,136 ms | 1,085 / 1,801 ms | **1 / 3 ms** |
| **PlayerState undelivered (backlog)** | **42.34%** (100% late >100 ms) | **24.17%** (100% late >100 ms) | 6.50% (100% late >100 ms) | 6.69% (96.7% late >100 ms) | **0.00%** (0.00% late >50 ms) |
| **Close-core (`<=20 m`) pose wire drops** | **0.00%** (0 / 809,393) | **0.00%** (0 / 1,070,589) | — | **0.00%** (0 / 308,328) | **0.00%** (0 / 319,991) |
| **Out-of-order / Decode / Send errors** | 0 / 0 / 0 | 0 / 0 / 0 | 0 / 0 / 0 | 0 / 0 / 0 | 0 / 0 / 0 |
| **Kicks / Server TO / Client TO** | **0 / 0 / 0** | **0 / 0 / 0** | 0 / 0 / 0 | 0 / 0 / 0 | 0 / 0 / 0 |
| **Reliable client retransmits** | **8,629** (on 863 enqueued) | **3,441** (on 863 enqueued) | 134 (on 252 enq) | 134 (on 187 enq) | **0** (on 116 enq) |
| **Server log WARN/ERROR/panics** | **0** (stderr empty) | **0** (stderr empty) | **0** (stderr empty) | **0** (stderr empty) | **0** (stderr empty) |

*Note on `run100` vs. `run64` throughput difference:* Both runs hold 64 active players once the extra 36 bots receive `ServerFull` in the first 0.5 s. In `run100`, the initial join + refusal burst pushed the `pkt_rx` backlog past `MAX_RTO_MS = 2,000 ms` a few seconds earlier, triggering the reliable-retransmission positive feedback loop sooner (`6.84 kpps` inbound / `8,629` retransmits vs. `6.12 kpps` / `3,441` in `run64`) and driving backlog latency to 50.7 s instead of 28.7 s.

---

### 2.2 Pose Relay Rate & Clothing Stripping by Distance Tier

Every `PlayerPose` packet was classified against the sender/receiver distance at its capture timestamp (`PoseRelayTiers::default()` = `25 / 60 / 120 m`):

| Tier (`PoseRelayTiers`) | Target Rate | **32 bots (healthy)** | **48 bots (knee)** | **64 bots (120 s)** | **100 bots (120 s)** | Avg Wire Size | Clothing Retained |
| :--- | :---: | ---: | ---: | ---: | ---: | ---: | :---: |
| **Close (`<= 25 m`)** | **30 Hz** | **29.99 Hz** | 28.01 Hz | 22.55 Hz | 17.05 Hz | 968.5 B | **100.0%** |
| **Mid (`25–60 m`)** | **15 Hz** | **15.99 Hz**\* | 14.68 Hz | 12.70 Hz | 10.98 Hz | 802.9 B | **0.0%** |
| **Far (`60–120 m`)** | **10 Hz** | **10.04 Hz** | 9.40 Hz | 8.50 Hz | 9.23 Hz | 808.5 B | **0.0%** |
| **Culled (`> 120 m`)** | **0 Hz** | — | 0.01 Hz | **0.00 Hz** (395 / 242k pair-s) | **0.00 Hz** (348 / 242k pair-s) | 803.9 B | **0.0%** |

*\*Mid tier measures ~15.99 Hz at 32 bots because `PoseRelayTiers::default().keyframe_bypass_cooldown = 400 ms` forwards periodic 2 Hz keyframes immediately even when they fall slightly inside the 60 ms mid interval.*

**Key finding:** The server's distance-tiered pose scheduler and clothing stripper (`mp-server/src/server.rs:801-918`) work **100% accurately** (exact 30 / 16 / 10 / 0 Hz at 32 bots, 100.0% clothing in Close, 0.0% clothing in Mid/Far, 0.00 Hz in Culled). The drop from 30 Hz → 22.55 / 17.05 Hz in the 64/100-bot runs is **purely CPU starvation** (the server only drained ~58–76% of the queued inbound frames during the 120 s window), NOT packet loss on the wire (`0.00%` sequence gaps across 1.07 million Close-core poses).

---

### 2.3 Server TX Bandwidth Breakdown by Packet Type & Spatial Group (64 bots, 120 s)

| Packet Type | Steady-State PPS | Server TX MB/s (Mbps) | Share of Bytes | Share of Packets | Avg Size |
| :--- | ---: | ---: | ---: | ---: | ---: |
| `PlayerPose` | 24,842.6 pps | **20.57 MB/s (172.54 Mbps)** | **66.4%** | 16.6% | 868.2 B |
| `PlayerState` | 91,702.5 pps | 6.38 MB/s (53.55 Mbps) | 20.6% | **61.3%** | 73.0 B |
| `VehicleState` | 31,522.4 pps | 3.10 MB/s (26.05 Mbps) | 10.0% | 21.1% | 103.3 B |
| `ReliableEvents` | 1,458.2 pps | 0.91 MB/s (7.62 Mbps)\* | 2.9% | 1.0% | 653.4 B |
| `Ping` / `Pong` / `AckOnly` | 124.2 pps | <0.01 MB/s (0.03 Mbps) | <0.1% | 0.1% | 28.2 B |
| **Measured Total (CPU-throttled)** | **149,650.0 pps** | **30.97 MB/s (259.79 Mbps)** | 100% | 100% | 217.0 B |
| **Unthrottled 64-Player Demand** | **~194,000 pps** | **~40.0 MB/s (~335 Mbps)** | — | — | ~216 B |

*\*Under healthy latency (32 bots), `ReliableEvents` is only `0.02 MB/s (0.19 Mbps)` / `121.6 pps`. Under >2 s queue lag at 64/100 bots, RTO retransmissions inflate reliable TX to `7.6–14.8 Mbps`.*

**Per-group Client RX (64 bots, 120 s measured vs. unthrottled estimate):**
- **Close cluster (`<= 25 m`, n=20):** `788.4 KB/s` (`6.46 Mbps`, `2,660 pps`) measured → **~1,040 KB/s (~8.5 Mbps, ~3,450 pps)** unthrottled.
- **Mid ring (`38–46 m`, n=12):** `553.4 KB/s` (`4.53 Mbps`, `2,433 pps`).
- **Far ring (`78–102 m`, n=14):** `437.9 KB/s` (`3.59 Mbps`, `2,293 pps`).
- **Outer spread (`160–480 m`, n=18):** `175.2 KB/s` (`1.44 Mbps`, `1,960 pps`) — **zero pose packets**, yet still receives **~1,960 pps** of unculled `PlayerState` + `VehicleState` from all 63 other players!

---

### 2.4 Queue Collapse Timeline (`run100`, 100 bots → 64 admitted, 120 s)

| Elapsed | Server CPU (1-core) | Server RSS | Inbound RX | Outbound TX | Ping RTT (avg / max) | Relay Lat (avg / max) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `t = 10 s` | 89.5% | 19.8 MB | 1.97 MB/s (5.6 kpps) | 25.53 MB/s (117.6 kpps) | 1,706 / 3,963 ms | 3,044 / 3,969 ms |
| `t = 31 s` | 96.4% | 45.2 MB | 1.99 MB/s (5.4 kpps) | 26.54 MB/s (121.7 kpps) | 10,216 / 12,245 ms | 10,164 / 12,249 ms |
| `t = 63 s` | 99.9% | 83.6 MB | 2.01 MB/s (6.5 kpps) | 26.92 MB/s (117.9 kpps) | 24,167 / 26,268 ms | 24,127 / 26,268 ms |
| `t = 94 s` | 94.8% | 126.4 MB | 2.04 MB/s (7.9 kpps) | 27.75 MB/s (118.2 kpps) | 37,020 / 39,128 ms | 37,012 / 39,137 ms |
| `t = 114 s` | 96.3% | 155.1 MB | 2.06 MB/s (8.6 kpps) | 28.82 MB/s (119.6 kpps) | 46,096 / 48,155 ms | 46,082 / 48,160 ms |

Handles stayed flat at `84–85` and steady-state thread count stayed flat at `4` across every run — zero handle or thread leaks. The entire RSS growth (`13.6 MB → 164.1 MB`, `+1.32 MB/s`) is queued `Vec<u8>` datagrams stuck in `pkt_rx`.

---

## 3. Bottlenecks Identified (Ranked by Severity)

1. **O(n²) Unculled `PlayerState` & `VehicleState` Fan-Out + Single-Threaded Synchronous `send_to` (`mp-server/src/config.rs:249`, `server.rs:968-992`, `lib.rs:92-100, 455-467`)**
   - `Config::default().max_relay_distance_m` is `None`. Every `PlayerState` and `VehicleState` is fanned out at full 30 Hz to all `N - 1` clients — **162,540 `sendto()` syscalls/s** at 64 players (22 drivers) even with pose sync OFF.
   - Each recipient allocates a fresh heap copy (`base_bytes.to_vec()`, `server.rs:912, 985`) just to patch 6 ACK bytes (`bytes[8..14]`), and `serve()` executes every `UdpSocket::send_to` synchronously on the single `g2a-mp-server` loop thread. On Windows Winsock loopback, this caps single-thread output at **~150–160 kpps** (`run64_nopose`).
2. **Per-Datagram `sync_snapshots(&server)` Mutex + Full Roster Clone/Sort (`mp-server/src/lib.rs:433-440, 454, 464`)**
   - `serve()` calls `sync_snapshots(&server)` after **every single incoming packet** (up to 6,800×/s!). Each call locks two `Mutex`es, scans all 64 clients to find `host_name()`, allocates a new `Vec<RosterEntry>` cloning all 64 player `String` names, and sorts it — **~435,000 `String` clones/s** purely to refresh a snapshot that is only read on console `status`/`players` or 1 Hz heartbeat polls.
3. **Unbounded `mpsc::channel` Ingress Queue (`mp-server/src/lib.rs:343, 417`)**
   - `g2a-mp-udp-rx` pushes every datagram into an unbounded `mpsc::channel` with zero drop-oldest backpressure. The instant the main loop falls 1% behind inbound rate, latency grows without bound (`+0.25 to +0.42 s` per wall-clock second) and RSS climbs linearly (`~1 MB/s`, ~3.6 GB/hour). Because UDP state streams are latest-wins, stale queued `PlayerState`/`PlayerPose` packets are actively harmful: processing 40-second-old states wastes 100% of CPU while starving fresh `Ping`/`ReliableEvents` packets.
4. **Reliable-Channel RTO Retransmit Amplification (`crates/gottwoapples-mp-proto/src/events.rs:37`, `server.rs:1360-1375`)**
   - `MAX_RTO_MS = 2,000 ms`. As soon as server queue latency exceeds 2 s, neither side receives ACKs in time; every `PedLooks`, `VehicleLooks`, `Chat`, and **1 Hz multi-part server roster** (~6 `ReliableEvents` per client/s at 64 players) retransmits every 2 s, compounding inbound `AckOnly` + `ReliableEvents` PPS by +50% (`5.5k → 8.6 kpps`).
5. **Full `PlayerPose` Decode + Double Re-Encode on Server Relay (`mp-server/src/server.rs:294, 775-904`)**
   - On every incoming 1 KB `PlayerPose`, the server fully decodes and dequantizes all 120–136 quaternions (`PlayerPoseMsg::read`), clones the entire `Vec<BoneRotation>`, re-quantizes & re-encodes it for Close peers, and strips clothing + re-encodes a *second* time for Mid/Far peers — ~2,000 full pose encode/decodes per second (~400,000 quaternion pack/unpacks/s) even though the server only needs `player_id` (bytes `18..20`), `pose_seq` (`20..22`), `flags` (`38`), and the clothing slice offset.
6. **Bandwidth vs. Home Upload & `PlayerPose` Byte Budget (`pose.rs`, `anim-sync.md` §5)**
   - With ~1 KB poses (120–136 bones + clothing at 30 Hz), `PlayerPose` consumes **66% of server TX bytes**: **~173 Mbps at 32 players** and **~229 Mbps unthrottled at 64 players** (total server TX **~335 Mbps**).
   - Compare against real-world residential upload speeds (**10–40 Mbps** typical cable, **50–100 Mbps** mid-tier fiber) and Cloudflare Quick Tunnel overhead: a home host cannot serve 32 or 64 players at ~1 KB/pose, and even on a 1 Gbps VPS, 64 players clustered closely consumes a third of the NIC.
   - Note that `docs/research/mp2/anim-sync.md` §5 designed a **51-bone sparse canonical palette** (~190–226 B/pkt) rather than 120–160 bones (~1 KB/pkt); shrinking pose deltas by 4–5× cuts pose egress from ~229 Mbps down to **~45–55 Mbps**.
7. **Linear `Vec<Client>` Lookups (`mp-server/src/server.rs:94, 227-233`)**
   - `client_by_addr` does an O(n) linear scan on every incoming packet (`O(n)` per datagram). Minor at 64 compared to `sendto` and `sync_snapshots`, but grows linearly past 100 players.

---

## 4. What Would Need to Change to Go Beyond 64 Players (e.g., 100–250+)

### 4.1 Hard Caps & Wire Limits Found in Code
| Component | Location | Current Limit | Change Needed for >64 |
| :--- | :--- | :--- | :--- |
| **`player_id` wire width** | `conn.rs:49`, `player.rs:217`, `pose.rs:246`, `vehicle.rs:333`, `events.rs:671` | **`u16` (`1..=65,535`)** | **Already wide enough** — no wire break needed for player IDs. |
| **Config hard cap** | `mp-server/src/config.rs:22` | `MAX_PLAYERS_LIMIT: u8 = 64` | Raise limit (up to `255` with `u8`, or widen to `u16` for >255). |
| **`Welcome` / `InfoResponse` / `ServerInfo` counts** | `conn.rs:55, 344-346`, `server.rs:39-40, 200` | `players: u8`, `max_players: u8` (**max 255**) | Supports **up to 255** wire-compatibly; >255 requires a v4 or capability-gated `u16` extension. |
| **WebSocket bridge cap** | `mp-server/src/ws.rs:23, 29` | `MAX_WS_PEERS = 64`, `PEER_TX_QUEUE = 128` | Raise `MAX_WS_PEERS` (and `PEER_TX_QUEUE` to 512+); note Cloudflare Quick Tunnel will still bottleneck on bandwidth well before 64. |
| **Cached vehicle looks** | `mp-server/src/server.rs:32` | `MAX_CACHED_VEHICLE_LOOKS = 128` | Scale with `max_players` (e.g. `max_players * 4`) so late joiners don't lose active vehicle looks. |
| **Traffic entity registry** | `mp-server/src/registry.rs:19` | `DEFAULT_MAX_ENTITIES = 256` | Scale or spatially partition per region if traffic sync is active with >64 players. |
| **1 Hz full roster over reliable UDP** | `mp-server/src/session_events.rs:111-158`, `server.rs:1360-1370` | `O(N²)` bytes/s (`~N/10` reliable events × `N` clients every 1 s) | Switch to **delta/on-change** roster events + slower ping-only broadcast (every 5–10 s, unreliable or compact binary packet instead of `$G2MP:R:` ASCII chat strings). |
| **Client inbound ring buffer** | `mp/src/net/mod.rs:53` | `INBOUND_STATE_CAPACITY = 256` | At 64–100 players, a 30 FPS frame receives 115–200+ packets; any 50 ms game hitch drops states. Raise to `1024–2048` or coalesce latest state per `player_id` on `mp-net`. |
| **Client GPU skinning / game pools** | `docs/research/mp2/anim-sync.md:188` | `MAX_POSE_COPIES = 32` (and GTA VI ped/vehicle pool limits) | Client & server should enforce a **top-K nearest pose cap** (e.g. only stream poses for the closest 16–24 players to each recipient, falling back to `PlayerState` task sync beyond that). |

### 4.2 Recommended Server Architecture Changes (Not Implemented Here)

Ordered by highest impact per engineering effort:

1. **Throttle `sync_snapshots` to `tick()` or dirty-only (`mp-server/src/lib.rs:454, 464`)** — *trivial fix, immediate large CPU win.*
   - Only update `info_snapshot` / `roster_snapshot` when a player joins/leaves or on the 1 Hz roster tick, never on every `PlayerState`/`PlayerPose` datagram.
2. **Bound `pkt_rx` & shed stale unreliable traffic (`mp-server/src/lib.rs:343`)** — *prevents latency/RSS death spiral.*
   - Replace unbounded `mpsc::channel` with a bounded channel (e.g. `sync_channel(2048)` or drop-oldest for unreliable packet types `9, 10, 14, 19` while prioritizing `Hello/Ping/Pong/ReliableEvents/Bye`). Alternatively, run non-blocking UDP `recv_from` directly on the server thread (or coalesce per `(src, packet_type)` before processing) so queue delay can never exceed a few milliseconds.
3. **Distance-tiered rate limiting & spatial interest management for `PlayerState` and `VehicleState` (`mp-server/src/server.rs`, `config.rs`)** — *breaks `O(n²)`.*
   - Today `PlayerPose` is tiered (`30/15/10/0 Hz` at `25/60/120 m`), while `PlayerState` and `VehicleState` are sent at **30 Hz across the entire map (`∞ m`)**.
   - Recommended tiers for `PlayerState` / `VehicleState`: **30 Hz** (`<= 120 m`), **10 Hz** (`120–300 m`), **2 Hz** (`300–800 m`), **0.5–1 Hz blip-only** (`> 800 m`). In our 64-player topology, this alone cuts `PlayerState` + `VehicleState` PPS by **~60–75%** (from `162 kpps` → `~45–60 kpps`), immediately unblocking 64 players on a single core!
4. **Top-K nearest pose cap + tighter pose wire budget (`mp-server/src/server.rs:808-856`, `pose.rs`)** — *caps worst-case crowd bandwidth.*
   - Cap each recipient to at most **16–24 nearest pose senders** (`<= 25 m` @ 30 Hz, `25–50 m` @ 15 Hz, `50–90 m` @ 8–10 Hz, `> 90 m` culled) so a 64- or 100-player meetup in one parking lot cannot explode into `N × (N-1)` 1 KB streams.
   - Keep steady-state `PlayerPose` deltas closer to the sparse 51-bone target (`~200–350 B` rather than `~1 KB`) when >16 players are nearby, and consider **zero-copy header-patching** for `PlayerPose` relay (patch `player_id` at offset `18..20`, stamp `(ack, ack_bits)` at `8..14`, and truncate clothing bytes directly without decoding/re-encoding 136 quaternions per packet).
5. **Eliminate per-recipient `Vec<u8>` allocations & batch UDP sends (`mp-server/src/server.rs:912, 985`, `lib.rs:92-100`)** — *doubles/triples PPS ceiling.*
   - Reuse a single scratch `[u8; MAX_PACKET_SIZE]` buffer when patching bytes `8..14` per recipient and sending immediately (eliminating ~190,000 heap alloc/frees per second).
   - Replace `Vec<Client>` linear scans with `HashMap<SocketAddr, usize>` + `HashMap<u16, usize>` (and a spatial grid for >100 players).
   - For 100+ players on Windows/Linux, offload UDP `send_to` to 1–2 dedicated TX threads (or batched `WSASendMsg` / `sendmmsg`) and raise `SO_RCVBUF` / `SO_SNDBUF` to `4–8 MB`.
6. **Packet coalescing / multi-entity framing (future protocol v3 cap or v4)** — *for 100–250 players.*
   - Packing 10–15 `PlayerState` updates (~73 B each) into one ~1,100 B UDP datagram per recipient at 30 Hz cuts `sendto()` syscalls by **10×** (from `121 kpps` → `~12 kpps` at 64 players, or `~30 kpps` at 100 players), eliminating syscall overhead as a bottleneck altogether.

---

## 5. Summary Verdict Table

| Target Scale | Current Unmodified Server | After Recommended Fixes (#1–#5) | Minimum Host Upload Needed (Pose ON, clustered) |
| :--- | :--- | :--- | :--- |
| **8–16 players** | **Ready** (<20% CPU, <1 ms RTT) | **Ready** | ~15–60 Mbps (~1 KB pose) or ~5–15 Mbps (~250 B sparse pose) |
| **32 players** | **CPU OK (43%, 0.17 ms RTT)**, high TX (**173 Mbps**) | **Ready** (<15% CPU) | Dedicated host (~175 Mbps @ 1 KB pose; ~50 Mbps @ sparse/tiered) |
| **64 players** | **Fails** (100% CPU, 29–51 s lag, unbounded RSS) | **Viable on 1 core** (~30–50% CPU) | Dedicated host (~100–150 Mbps with state tiering + top-16 pose cap) |
| **100+ players** | **Hard-capped at 64** (`ServerFull`) | **Viable** (raise `MAX_PLAYERS_LIMIT`, add spatial grid + packet coalescing) | Dedicated 1 Gbps server + interest management + client top-K copy cap |


---

## After fixes

Server-side fixes #1–#5 from §3 and §4.2 were implemented in `mp-server` with zero wire-format changes (existing v3 clients remain 100% compatible):

1. **Dirty-only & 1 Hz `sync_snapshots` (`mp-server/src/lib.rs`, `server.rs`)** — `info_snapshot` and `roster_snapshot` refresh only on join, leave/kick/timeout, transport metadata changes, and the 1 Hz roster tick instead of on every incoming datagram.
2. **Bounded latest-wins burst intake (`mp-server/src/intake.rs`, `lib.rs`, `ws.rs`)** — replaced the unbounded `mpsc::channel` with `BurstCoalescer` / `PacketIntake`: drains UDP sockets in bursts, coalesces unreliable state streams (`PlayerState = 9`, `VehicleState = 10`, `EntityState = 14`, `PlayerPose = 19`) latest-wins per `(sender, type)`, and preserves all `Hello`, `Ping`, `Pong`, `ReliableEvents`, `Bye`, `InfoRequest`, `AckOnly`, and version-mismatch packets in a separate FIFO queue ahead of bulk state updates.
3. **Configurable distance tiers for `PlayerState` / `VehicleState` (`mp-server/src/config.rs`, `server.rs`)** — added `StateRelayTiers` (`30 Hz` `<= 120 m`, `10 Hz` `120–300 m`, `2 Hz` `300–800 m`, `1 Hz` `> 800 m`) with immediate bypass on first state after join, teleport discontinuities, and vehicle/seat changes.
4. **Zero-decode `PlayerPose` header patching, clothing truncation & nearest-24 cap (`mp-server/src/server.rs`, `config.rs`)** — caps each recipient to its nearest `24` `PED_POSE`-capable senders (`PoseRelayTiers::max_senders_per_recipient = 24`), validates and relays `PlayerPose` directly by patching `player_id` and per-recipient `(ack, ack_bits)` without decoding/re-encoding bone quaternions, and strips Mid/Far clothing by clearing wire bit `HAS_CLOTHING` and truncating at the clothing byte offset.
5. **Zero-allocation scratch relay, O(1) lookups & batched Windows UDP I/O (`mp-server/src/server.rs`, `lib.rs`, `rio.rs`)** — reuses a single `[u8; MAX_PACKET_SIZE]` scratch buffer per send, replaces `Vec<Client>` linear scans with `HashMap<SocketAddr, usize>` + `HashMap<u16, usize>` and flat index-aligned per-peer relay tables, raises UDP `SO_SNDBUF`/`SO_RCVBUF` to `4 MB`, and batches IPv4 UDP RX/TX on Windows via Winsock Registered I/O (`RIOSendEx` / `RIOReceiveEx`, with automatic `UdpSocket` fallback).

### Measured Results After Fixes (Local `127.0.0.1`, `MP_MAX_PLAYERS=64`, Pose ON, 120 s)

| Metric | **64 bots · 120 s** *(before)* | **64 bots · 120 s** *(after)* | **100 bots · 120 s** *(before)* | **100 bots · 120 s** *(after)* |
| :--- | ---: | ---: | ---: | ---: |
| **Joins admitted / refused** | 64 / 0 | **64 / 0** | 64 / 36 | **64 / 36** (`36× ServerFull`) |
| **Join latency (p50 / p99 / max)** | 0.51 / 14.67 / 17.35 ms | **0.35 / 1.44 / 1.44 ms** | 0.88 / 28.88 / 37.76 ms | **0.36 / 1.88 / 2.16 ms** |
| **Server CPU (1-core median / max)** | 99.6% / 102.9% | **57.2% / 68.0%** *(user ~0.8%)* | 93.6% / 102.9% | **59.0% / 74.4%** |
| **Server CPU (16-core system median)** | 6.22% | **3.58%** | 5.85% | **3.69%** |
| **Server RSS (start → end / peak)** | 10.1 → 94.3 / 98.5 MB | **9.21 → 8.47 / 9.25 MB** *(flat)* | 13.6 → 161.7 / 166.5 MB | **9.15 → 8.45 / 9.19 MB** *(flat)* |
| **Server Private Mem (start → end)** | 91.7 MB (end) | **4.29 → 3.64 MB** *(flat)* | 158.9 MB (end) | **4.20 → 3.61 MB** *(flat)* |
| **Handles / Steady threads** | 84–85 / 4 | **77 / 2** | 84–85 / 4 | **77 / 2** |
| **Aggregate Server RX** | 2.00 MB/s · 6.12 kpps | **1.98 MB/s · 5.12 kpps** | 2.02 MB/s · 6.84 kpps | **1.98 MB/s · 5.12 kpps** |
| **Aggregate Server TX** | 30.97 MB/s (260 Mbps) · 149.7 kpps | **26.16 MB/s (219.5 Mbps) · 113.8 kpps** | 27.06 MB/s (227 Mbps) · 118.1 kpps | **26.16 MB/s (219.5 Mbps) · 113.8 kpps** |
| **Client RX bytes/s (p50 / p99)** | 538.0 / 788.4 KB/s | **467.1 / 752.0 KB/s** (3.83 / 6.16 Mbps) | 475.0 / 657.8 KB/s | **467.1 / 752.0 KB/s** (3.83 / 6.16 Mbps) |
| **Outer spread (`160–480 m`) Client RX** | 175.2 KB/s · 1,960 pps | **45.4 KB/s · 435.3 pps** *(4.5× lower)* | — | **45.4 KB/s · 435.3 pps** |
| **Ping RTT (p50 / p99 / max)** | 8,469 / 27,736 / 28,687 ms | **0.07 / 1.90 / 3.55 ms** | 26,660 / 50,238 / 50,656 ms | **0.06 / 1.84 / 4.52 ms** |
| **PlayerState relay lat (p50 / p99 / max)** | 8,344 / 27,701 ms | **1 / 3 / 9 ms** *(0.00% late >50 ms)* | 25,684 / 50,263 ms | **1 / 3 / 19 ms** *(0.00% late >50 ms)* |
| **VehicleState relay lat (p50 / p99 / max)** | — | **1 / 3 / 9 ms** *(0.00% late >50 ms)* | — | **1 / 3 / 19 ms** *(0.00% late >50 ms)* |
| **PlayerPose relay lat (p50 / p99 / max)** | — | **1 / 3 / 9 ms** *(0.00% late >50 ms)* | — | **1 / 3 / 19 ms** *(0.00% late >50 ms)* |
| **Close-core (`<= 20 m`) pose seq drops** | 0.00% (0 / 1,070,589) | **0.00%** (0 / 1,425,431) | 0.00% (0 / 809,393) | **0.00%** (0 / 1,425,413) |
| **Close (`<= 25 m`) pose rate & clothing** | 22.55 Hz · 100.0% | **29.99 Hz · 100.0%** (968.5 B avg) | 17.05 Hz · 100.0% | **29.99 Hz · 100.0%** (968.5 B avg) |
| **Mid (`25–60 m`) pose rate & clothing** | 12.70 Hz · 0.0% | **11.33 Hz · 0.1%** (803.4 B avg)\* | 10.98 Hz · 0.0% | **11.33 Hz · 0.1%** (803.4 B avg)\* |
| **Far (`60–120 m`) pose rate & clothing** | 8.50 Hz · 0.0% | **3.14 Hz · 0.0%** (810.4 B avg)\* | 9.23 Hz · 0.0% | **3.14 Hz · 0.0%** (810.4 B avg)\* |
| **Culled (`> 120 m`) pose rate** | 0.00 Hz | **0.00 Hz** (117 / 242k pair-s) | 0.00 Hz | **0.00 Hz** (125 / 242k pair-s) |
| **Out-of-order / Decode / Send errors** | 0 / 0 / 0 | **0 / 0 / 0** | 0 / 0 / 0 | **0 / 0 / 0** |
| **Kicks / Server TO / Client TO** | 0 / 0 / 0 | **0 / 0 / 0** | 0 / 0 / 0 | **0 / 0 / 0** |
| **Reliable client retransmits** | 3,441 (on 863 enq) | **0** (on 863 enq) | 8,629 (on 863 enq) | **0** (on 863 enq) |
| **Server log WARN/ERROR/panics** | 0 (stderr empty) | **0** (stderr empty) | 0 (stderr empty) | **0** (stderr empty) |

*\*Mid (`11.33 Hz`) and Far (`3.14 Hz`) aggregate pair-second rates reflect the intentional nearest-24 pose sender cap per recipient (each CloseCluster recipient keeps all 19 CloseCluster peers at 29.99 Hz plus its 5 nearest MidRing peers, culling the remaining 21 farther Mid/Far pose streams). Likewise, `loadtest`'s `PlayerState`/`VehicleState` `undelivered` ratios (`42.38%` / `49.25%`) compare against an unculled 30 Hz × 63 fan-out and reflect intentional `StateRelayTiers` throttling (`69.7 kpps` `PlayerState` + `21.1 kpps` `VehicleState` vs. `162.5 kpps` unculled).*

**Verdict after fixes:** One `gottwoapples-mp-server` instance now holds **64 simultaneous players with 30 Hz ~1 KB `PlayerPose` sync enabled** comfortably on a single CPU core (**57.2% median**, **0.07 ms median / 1.90 ms p99 ping RTT**, **flat 9.2 MB RSS**, **0 retransmits**, **29.99 Hz Close-tier pose** with **0.00% drops**) and cleanly refuses excess connections (`64 admitted / 36 ServerFull`) under a 100-bot burst.
