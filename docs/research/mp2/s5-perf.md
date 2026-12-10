# MP Spike S5: Co-op Per-Frame Cost Audit & Design for Fast, Safe Game-Memory Reads

**Scope:** Research and architecture specification for the new standalone MP DLL (`mp2`). No code modified.
**Target:** GotTwoApples (`menyoo-dx12-src`, Rust 1.88 / edition 2024) running inside GTA VI Xbox Series 1.0.2.1 (`game_scarlett_master.exe`) under LarpCity on Windows x64.
**Performance Goal (Gate 2):** Total MP main-thread cost **< 1.0 ms/frame median**, **0 MP-caused hitches > 50 ms**, eliminating the current 10–15 fps co-op drop on RTX 5080 / 64 GB (and larger drops on RTX 5070-class machines).

---

## Executive Summary

Today's co-op spends an estimated **3.2–6.1 ms/frame average** on a **Follower** and **2.9–5.4 ms/frame average (with 10–28 ms spikes every 100 ms)** on an **Owner** in a 4-player session (3 friends, 48 car copies, 24 ped copies at 60 fps). That matches the observed 10–15 fps loss (at 60 fps, +3.3 to +5.6 ms/frame drops framerate to 45–50 fps).

Five root causes account for >90% of that cost:
1. **Per-read `ReadProcessMemory` syscalls (`src/trainer.rs:4802-4816`)**: `safe_read<T>` performs a full kernel transition (`NtReadVirtualMemory`) on every single primitive read. A live-entity check (`is_entity_live_in_pool`, `src/trainer.rs:9616-9670`) alone issues **9 `ReadProcessMemory` syscalls**—re-reading constant pool headers every time—and a matrix read (`read_entity_basis_and_pos`, `:5168-5187`) issues **4 syscalls** for one contiguous 64-byte `Mat34V`. Steady-state co-op makes **~1,550–1,800 `ReadProcessMemory` calls/frame** on a follower (spiking to **~2,450** on 10 Hz watch ticks and **~3,100+** on 10 Hz owner scan ticks).
2. **Cold `VirtualQuery` syscalls under LarpCity (`src/trainer.rs:4709-4766, 5459-5558, 9694`)**: `find_nearby_entities_in_pool` constructs a fresh `FastSafeReader::new()` on every call, discarding its region cache and issuing **4–6 cold `VirtualQuery` syscalls per pool walk**. Under LarpCity, each `VirtualQuery` costs **0.1–2.0 ms** (`src/trainer.rs:4799-4801`) due to huge emulated arenas and kernel VAD-lock walks—hidden from `profile.log` because `FastSafeReader` does not open `Sect::MemoryChecks`.
3. **Excessive per-copy native calls**: Every car copy runs `GetScriptHandleForEntity` + `SET_ENTITY_VELOCITY` (plus frequent `CEntity::SetMatrix` teleports that re-read `Mat34V` + vtable = 7 extra RPMs) every frame; every walking traffic ped runs `GET_ENTITY_SPEED_VECTOR` + `GET_PED_CURRENT_MOVE_BLEND_RATIO` + `SpeedToMBR` + `SET_PED_DESIRED_MOVE_BLEND_RATIO` every frame (**~340–400 native/virtual calls/frame**).
4. **Unbatched full-pool scans + linear `Vec` lookups + game-thread net pump**: Owner scans walk full pools at 20 Hz (cars) / 10 Hz (peds), `scan_own_life` walks both pools at 4 Hz, follower sweeps walk both pools at 2 Hz (60 Hz for 3 s), all using linear `contains`/`position` scans; `Session::pump` (`src/coop.rs:1411-1538`) drains up to 512 packets and performs synchronous UDP `send_to` (`:1385`) on the game thread.
5. **Synchronous file open/close per log line (`src/larp_hold.rs:70-79`)**: Every `coop_log` calls `OpenOptions::append(true).open(...)` on the game thread (and `profiler::write_lines` on the Present thread), causing 0.2–2.0 ms NTFS/Defender stalls per line and multi-millisecond hitches during event bursts.

**Recommended Architecture for `mp2`:**
- **Fast Safe Reads (§2):** Two-tier reader: **Tier 1** zero-syscall pool-slab & image-slab bounds validation (~3–4 ns/read, covers ~90% of reads) + **Tier 2** Win64 leaf-function assembly probe backed by a narrow first-chance VEH checking exact faulting RIPs (~2–4 ns/read on valid pointers, zero syscalls, LarpCity-mirror safe, TEB stack-guard safe).
- **Incremental Pool Scans & O(1) Indexes (§3):** 64-slot/frame cursor sweep using the engine's existing 10-bit slot generation counter (`flags[i] & 0x07FE_0000`) to skip unchanged entities, paired with flat slot-indexed tables + bitsets for O(1) exclusions.
- **Off-Thread Pipeline (§4):** Dedicated `mp-net` thread (UDP/WS RX+TX, encode/decode, `Client`/`CarBook`/`TrafficBook`, ranking, sticky selection) + dedicated `mp-log` thread (persistent `BufWriter<File>`), connected to the game thread via wait-free `TripleBuf<T>` (latest snapshots) and bounded lock-free queues (`rtrb` or `std::sync::mpsc::sync_channel`).
- **Time-Sliced Budget & Gate 2 Telemetry (§5):** 3-tier `FrameBudget` (0.80 ms soft cap / 1.00 ms hard cap, distance-tiered car rates, 1 spawn/frame cap, emergency hitch breaker) + expanded `profile.log` reporting p50/p95/p99 per MP sub-phase and asserting **0 steady-state memory syscalls**.

---

## 1. Cost Model of Today's Co-op

### 1.1 Reference Workload & Unit Costs

**Benchmark scenario:** 4 players in one area at **60 fps** (`16.67 ms` frame budget):
- **3 remote friends** (assume 2 on foot, 1 driving a session car; all 3 with nametags & blips).
- **48 car copies** (3 session/friend cars + 45 shared traffic cars; ~70% = **32 traffic cars** have a live cosmetic driver ped; ~40% = **18 cars** exceed the 2° orientation or 2.5 m error threshold requiring `SetMatrix` in a given frame).
- **24 people copies** (shared walking traffic pedestrians, ~50% = **12** soft-converging, capped at `orders_per_frame = 6` go-straight orders by `LOCO_BUDGET`).

**Empirical unit costs (Windows 11 x64 under LarpCity):**
| Primitive | Mechanism | Code Location | Est. Cost (Typical) | Notes |
| :--- | :--- | :--- | ---: | :--- |
| `safe_read<T>` | `ReadProcessMemory(GetCurrentProcess(), ...)` + `profiler::scope` | `src/trainer.rs:4802-4816` | **1.0–1.8 µs** (2.5 µs w/ profiler ON) | Ring-0 `NtReadVirtualMemory` + `MmCopyVirtualMemory`; profiler adds 2× QPC + 4 atomic RMWs. |
| `safe_write<T>` (hit) | TLS 64-slot `REGION_CACHE` (50 ms TTL) + `write_unaligned` | `src/trainer.rs:4739-4825` | **0.05–0.15 µs** | Calls `Instant::now()` + linear scan of up to 64 entries on every write. |
| `VirtualQuery` (cold / TTL miss) | `VirtualQuery` kernel VAD walk | `src/trainer.rs:4709-4736, 5510-5518` | **100–2,000 µs (0.1–2.0 ms)** | Measured in code comment (`src/trainer.rs:4799-4801`): grows with LarpCity's huge memory blocks. |
| Simple ECS / leaf native | Direct function call (`veh_steer_comp`, `SpeedToMBR`, `GET_PED_CURRENT_MBR`) | `src/hook.rs:2976, 36449, 36478` | **0.3–1.0 µs** | Pure user-mode RAGE lookup; fast individually, expensive in bulk. |
| Heavy native (`GetScriptHandleForEntity`, `SET_ENTITY_VELOCITY`, `GET_ENTITY_SPEED_VECTOR`, `SetMatrix`, `SetPosition`) | Hash/script-handle table + physics/portal update | `src/hook.rs:11234, 11496, 11535, 18500` | **1.5–6.0 µs** | `SetMatrix` / `SetPosition` update physics + world/portal spatial grid; `GetScriptHandleForEntity` touches global script handle registry. |
| `coop_log` / `larp_hold::log` | `OpenOptions::append(true).open` + `writeln!` + close | `src/larp_hold.rs:70-79` | **150–2,000 µs** | Synchronous `CreateFileW` + `WriteFile` + `CloseHandle` on game thread (NTFS + Defender). |
| UDP `send_to` | Synchronous Winsock `sendto` | `src/coop.rs:1385` | **15–60 µs** | Runs directly inside `Session::pump` on game thread. |

### 1.2 Exact Operation Counts by Subsystem (Verified from Code)

First, verify the per-call primitive expansion of the most-called helpers:
- **`is_entity_live_in_pool`** (`src/trainer.rs:9616-9670`): **9 `safe_read`s** (`pool`, `storage`, `elem_size`, `max_count`, `flags_ptr`, `valid_mask`, `flags[idx]`, `vtable`, `vtable[1]`) = **9 RPM syscalls**.
- **`read_entity_basis_and_pos`** (`src/trainer.rs:5168-5187`): **4 `safe_read`s** (`right`, `fwd`, `up`, `raw_pos`) = **4 RPM syscalls**.
- **`teleport_entity_native` (vehicle)** (`src/hook.rs:11535-11640`): calls `read_entity_basis_and_pos` (4) + `entity_type` (1) + `vtable` (1) + `vtable+0x170` (1) = **7 RPM syscalls** + **1 `CEntity::SetMatrix`**.
- **`set_entity_position_light`** (`src/hook.rs:2747-2764`): `vtable` (1) + `vtable+0x178` (1) = **2 RPM syscalls** + **1 `CEntity::SetPosition`**.
- **`set_entity_velocity_native`** (`src/hook.rs:11496-11530`): **2 natives** (`get_entity_script_handle` + `SET_ENTITY_VELOCITY`).
- **`read_entity_velocity_native`** (`src/hook.rs:11234-11248`): **2 natives** (`get_entity_script_handle` + `GET_ENTITY_SPEED_VECTOR`).

#### A. Follower Role — Steady-State Per-Frame Cost (3 Friends, 48 Car Copies, 24 People Copies)

| Subsystem (file:line) | Cadence | RPM / call | Natives / call | Cold VQ / call | Amortized / Frame (60 fps) | Est. Avg Time (ms/f) | Spike Cost on Active Tick |
| :--- | :--- | ---: | ---: | ---: | :--- | ---: | :--- |
| **1. Traffic cars loop** (`hook.rs:38105-38161`) — 45 cars, 32 drivers, ~18 `SetMatrix` | Every frame | 45×9 + 32×9 + 45×4 + 18×7 = **999** | 45×2 + 18×1 = **108** | 0 | **999 RPM, 108 natives** | **1.55–2.60 ms** | Same (every frame) |
| **2. Session/friend cars + radio** (`hook.rs:38810-38884, 3395-3473, 5842-5940`) — 3 cars | Every frame | 3×(9 + 14) + 19 = **88** | 3×11 + 6 = **39** | 0 | **88 RPM, 39 natives** | **0.18–0.32 ms** | Same (every frame) |
| **3. Traffic ped copies** (`hook.rs:38185-38246, 36730-36888`) — 24 walking peds | Every frame | 24×(9 + 4 + 1) + 12×2 + 6 = **366** | 24×5 + 12 + 18 + 8 = **158** | 0 | **366 RPM, 158 natives** | **0.75–1.35 ms** | Same (every frame) |
| **4. 3 Friends (Loop 1 + Loop 2 + Nametags + Blips)** (`hook.rs:38916-39348, 39558`) | Every frame | ~60 (loop 1) + 44 (loop 2+cam2) + 11 (nametag hook) = **115** | ~28 | 0 | **115 RPM, 28 natives** | **0.20–0.38 ms** | Same (every frame) |
| **5. Local player gather + pop hold** (`hook.rs:38558-38746, 38326-38495`) | Every frame | **33** | 12 + 7 = **19** | 0 | **33 RPM, 19 natives** | **0.08–0.15 ms** | Same (every frame) |
| **6. `Session::pump` + `render` + `traffic_frame`** (`coop.rs:1411-1538, 2238-2334`) | Every frame | 0 | 0 (1–4 UDP `send_to` @ 20 Hz) | 0 | 0 RPM, ~1 `send_to`/f | **0.15–0.45 ms** | Up to **2–4 ms** on 512-pkt burst |
| **7. Follower damage watch** (`read_traffic_copies`, `hook.rs:38263, 36334-36358`) | **10 Hz** (1/6 f) | ~48×14 + 24×9 = **888** | ~48×5 + 24×3 = **312** | 0 | **148 RPM, 52 natives** | **0.28–0.50 ms** | **1.7–3.0 ms** every 100 ms |
| **8. Follower sweep** (`sweep_own_traffic`, `hook.rs:35833-35996`) | **2 Hz** (1/30 f; 60 Hz first 3 s) | ~120 | ~25 | **8–12** (2× `FastSafeReader::new()`) | 4 RPM, 1 native, **0.33 VQ** | **0.10–0.50 ms** | **1.5–20 ms** spike every 500 ms (60 Hz during join!) |
| **9. `scan_own_life`** (`hook.rs:38718, 37930-37949`) | **4 Hz** (1/15 f) | ~260 | ~64 | **8–12** (2× `FastSafeReader::new()`) | 17 RPM, 4 natives, **0.67 VQ** | **0.12–0.60 ms** | **1.8–20 ms** spike every 250 ms |
| **10. Periodic `coop_log` + `profiler::write_lines`** (`larp_hold.rs:70-79, profiler.rs:324`) | Bursty / 0.2 Hz | 0 | 0 | 0 | File open/write/close | **0.02–0.15 ms** | **2–25 ms** on join/spawn bursts |
| **FOLLOWER TOTAL** | — | — | — | — | **~1,770 RPM/f, ~409 natives/f, ~1.0 cold VQ/f** | **3.4–7.0 ms/f** | **5–25 ms** periodic spikes |

#### B. Owner Role — Extra Spike Load (`scan_own_traffic` + `scan_own_dispatch`)

When a player is the traffic **Owner** (not a follower, so traffic-copy driving is 0, while 3 friends + 3 friend cars still run), `scan_own_traffic` (`src/hook.rs:35600-35725`) fires at **20 Hz** (cars-only update) and **10 Hz** (full cars + peds set, `src/coop/traffic.rs:212-213, 2419-2441`):
- **Single 10 Hz Full Owner Scan Tick (`with_peds = true`):**
  - `traffic_exclusions` + exclude vehicle-seat loop (`:35618-35633`): ~85 RPM + 4 natives.
  - `group_candidates(vehicle_pool, limit=96)` (`:35559-35594`): **1× `find_nearby_entities_in_pool(..., scan_cap=384)`** -> **4–6 cold `VirtualQuery`s** + full vehicle pool walk with linear `exclude.contains(&ent)` + **redundant `read_entity_basis_and_pos` (`:35586`)** on up to ~120–384 cars (**~480–1,536 RPM**).
  - Car inspection loop (`:35635-35667`, ~60 nearby cars): per car `read_vehicle_seats` (~14 RPM + 1 native) + `read_entity_pop` (1) + `is_player_ped` (1+1) + `seen_car_of` (`read_entity_basis_and_pos` 4 + `model` 2 + `parked` 2+1 + `driver_model` 2 + `steering` 1+2 + `read_car_parts` 4 natives + `car_police_fields` linear search + `traffic_measured_vel` linear search) = **~27 RPM + ~9 natives/car** -> **~1,620 RPM + ~540 natives**.
  - `group_candidates(ped_pool, limit=64)`: **1× `find_nearby_entities_in_pool(..., scan_cap=256)`** -> **4–6 cold `VirtualQuery`s** + redundant `read_entity_basis_and_pos` on ~64–256 peds (**~256–1,024 RPM**).
  - Ped inspection loop (`:35671-35699`, ~48 nearby peds): `in_cars.contains(&q)` + `read_entity_pop` (1) + `is_player_ped` (1+1) + `seen_ped_of` (`read_entity_basis_and_pos` 4 + `model` 2 + `read_entity_velocity_native` 2 natives + `read_ped_health` 2+1 + `is_ped_dead_safe` 1+1 + `read_ped_ragdolling` 2+1) = **~13 RPM + ~6 natives/ped** -> **~624 RPM + ~288 natives**.
  - **One 10 Hz owner scan tick alone:** **~3,065–4,800 RPM syscalls + ~835 native calls + 8–12 cold `VirtualQuery` syscalls = 8–28 ms in a single frame** (plus another **~2,100 RPM + 4–6 cold VQ** on the intervening 20 Hz car-only ticks, plus `scan_own_dispatch` at 10 Hz when wanted!).
  - **Amortized Owner Total (60 fps):** **~1,100–1,500 RPM/f + ~260 natives/f + ~2.7 cold VQ/f = 3.0–7.5 ms/f average**, with **10–28 ms hitches 10× per second**!

### 1.3 Top 10 Hotspots (Ranked by Frame-Time Impact)

| Rank | Hotspot | File & Line | Why It Hurts | Est. Impact (Avg / Spike) |
| :---: | :--- | :--- | :--- | :--- |
| **1** | **`safe_read` → `ReadProcessMemory` per primitive** | `src/trainer.rs:4802-4816` | Kernel transition on every `u32`/`u64`/`[f32; 3]` read; multiplies every higher-level loop by 1.0–2.5 µs. | **1.8–4.0 ms/f** (every frame) |
| **2** | **`is_entity_live_in_pool` (9 RPMs/call, zero caching)** | `src/trainer.rs:9616-9670`; called at `src/hook.rs:38106, 38117, 38186, 38830, 38922, 39194` | Re-reads pool pointer + 5 constant header fields + flags + vtable + vtable[1] = **9 RPMs × ~110 calls/f = ~990 RPM/f** on follower. | **1.0–1.8 ms/f** (part of #1) |
| **3** | **Cold `FastSafeReader::new()` `VirtualQuery` storms in pool walks** | `src/trainer.rs:9694, 5510-5518`; callers `src/hook.rs:35584, 35896, 35948, 37934, 37941` | Discards region cache on every pool walk; triggers 4–6 cold `VirtualQuery`s (0.1–2 ms each under LarpCity) per walk, untimed by profiler. | **0.4–1.5 ms/f avg** / **2–24 ms spikes** |
| **4** | **`scan_own_traffic` + `group_candidates` (10–20 Hz owner scans)** | `src/hook.rs:35559-35725, 35395-35472` | Full vehicle + ped pool walks, redundant `read_entity_basis_and_pos` (`:35586`) discarding positions `find_nearby_entities_in_pool` already read, per-car seat/part/police reads, linear `contains`. | **1.5–3.5 ms/f avg** (owner) / **8–28 ms spikes** @ 10 Hz |
| **5** | **`walk_traffic_ped` per-frame native reads & pacing** | `src/hook.rs:36730-36888` (`:36843-36844`, `:37185-37215`) | Calls `read_entity_velocity_native` (`GetScriptHandleForEntity` + `GET_ENTITY_SPEED_VECTOR`), `read_ped_current_mbr_native`, `ped_speed_to_mbr_native` (1 RPM + native), and `SET_PED_DESIRED_MOVE_BLEND_RATIO` for **all 24 peds every frame** (even though actual speed/MBR are largely diagnostic!). | **0.55–1.0 ms/f** |
| **6** | **`drive_coop_car` + `teleport_entity_native` per-car natives & duplicate reads** | `src/hook.rs:2775-2807, 11496-11530, 11535-11640` | Every car copy calls `GetScriptHandleForEntity` + `SET_ENTITY_VELOCITY` every frame; turning/drifting cars call `teleport_entity_native`, which re-reads `Mat34V` (4 RPM) + type/vtable (3 RPM) + `CEntity::SetMatrix`. | **0.45–0.90 ms/f** |
| **7** | **`read_traffic_copies` (10 Hz follower hit watch)** | `src/hook.rs:38263, 36334-36358` | Reads all 48 cars + 24 peds within 150 m in a single tick (all 3 car parts via script handle + driver liveness/dead + ped health/ragdoll = ~888 RPM + 312 natives in one frame). | **0.28–0.50 ms/f avg** / **1.7–3.0 ms spikes** @ 10 Hz |
| **8** | **Game-thread `Session::pump` (up to 512 pkts + sync UDP `send_to` + `COOP_RUNTIME` lock)** | `src/coop.rs:1383-1391, 1411-1538, 3708-3750` | Decodes up to 512 packets, runs interpolation/bookkeeping, encodes sets, and calls blocking `UdpSocket::send_to` on the game thread; `Mutex` contention with UI causes `try_lock` frame drops. | **0.15–0.45 ms/f avg** / **2–4 ms burst** |
| **9** | **Duplicate peer loop + triple camera read + per-frame nametag/blip allocs** | `src/hook.rs:38558, 39189-39250, 39278-39348, 39558` | Reads `cam_mat_base` + FOV **3×/frame** (15 RPM); re-checks peer liveness & `Mat34V` in a second loop (`:39189`) right after loop 1 (`:38916`); allocates `Vec`s and clones `String` names every frame in `refresh_coop_nametag_snapshot_fast` and `step_coop_player_blips`. | **0.12–0.25 ms/f** |
| **10** | **File open/close on every log line (`larp_hold::log` & `profiler::write_lines`)** | `src/larp_hold.rs:70-79`, `src/coop.rs:72-74`, `src/profiler.rs:324-334` | Opens, appends, and closes `GotTwoApples.log` synchronously on the game thread for every `coop_log`; same for `profile.log` on the Present thread. | **0.02–0.15 ms/f avg** / **2–25 ms hitches** |

---

## 2. Fast, Safe Game-Memory Reads (Zero Syscalls Per Read)

### 2.1 LarpCity Memory Specifics

Any safe-read design must account for three emulator realities observed in this codebase (`src/lib.rs:330-475`, `src/trainer.rs:4798-4801`, `src/larp_hold.rs:17-102`):
1. **Non-preferred title image base:** LarpCity maps `game_scarlett_master.exe` at a dynamic base (often NOT `0x1_4000_0000`, which may be occupied by LarpCity or ASLR), discovered at runtime via `auto_detect_title_image_base` (`src/lib.rs:330-475`). Code must never assume fixed high/low address bounds for title code or globals.
2. **Mirrored / aliased memory arenas (`VirtualAlloc2` / `MapViewOfFile`):** Xbox console memory models expose large multi-GiB physical allocations through multiple virtual views (cached, write-combined, GPU-visible mirrors) and custom placeholder arenas where `BaseAddress != AllocationBase` (`src/lib.rs:391, 461`). Because regions are multi-GiB, `VirtualQuery` walks huge PTE spans and acquires Windows' process-wide VAD lock (`AddressCreationLock`), costing **0.1–2.0 ms per call**.
3. **Emulator-installed VEH / guard pages:** LarpCity may install its own first-chance VEH (for guest exception translation, write-watch / dirty-page tracking, or memory-mirror sync). A mod's exception handler **must never swallow non-probe exceptions** and **must not blindly strip `PAGE_GUARD` bits** on pages belonging to thread stacks or emulator dirty tracking.

### 2.2 Evaluation of the Three Candidate Approaches

| Criterion | Option A: VEH + Guarded Leaf Trampoline | Option B: Background `VirtualQuery` Map + Direct Reads | Option C: Pool-Bounds & Image-Bounds Validation |
| :--- | :--- | :--- | :--- |
| **Hot-path latency** | **~2–4 ns/read** (0 syscalls, 0 locks) | **~5–30 ns/read** (TLS L1 hit ~5 ns; binary search ~20–30 ns) | **~2–4 ns/read** (2 compares + 1 direct load) |
| **Syscalls per frame** | **0** | 0 on game thread, **thousands/sec on worker** (still contends on process VAD lock!) | **0** (refresh pool headers once on init / 1 Hz) |
| **Crash safety on TOCTOU unmap** | **100% crash-proof** (MMU catches unmapped page atomically) | **UNSAFE** — a page freed between sweeps causes an unhandled `0xC0000005` CTD! | **Safe for static pools** (game allocates pools for session lifetime); **cannot cover arbitrary heap/ECS pointers** |
| **LarpCity non-preferred base & mirrors** | **Works automatically** (CPU MMU resolves all mapped views) | Works if full 47-bit user VA space is swept, but slow & VAD-lock heavy on huge arenas | Works for pools/image once `base` is detected; misses heap/mirrored components |
| **`PAGE_GUARD` hazard** | Touching a `PAGE_GUARD` page fires `STATUS_GUARD_PAGE_VIOLATION` (`0x80000001`) and clears the guard bit! Must restrict to `0xC0000005` or filter stack/emulator guards. | **Avoids touching `PAGE_GUARD`** (`mbi.Protect` inspected before deref). | Never touches guard pages (pools & `.data` are normal `PAGE_READWRITE`). |
| **Debugger ergonomics** | First-chance `0xC0000005` pauses WinDbg/VS on bad pointers (fine if bad pointers are rare; noisy if probing blindly). | No exceptions raised in debugger. | No exceptions raised in debugger. |

### 2.3 Recommendation: Two-Tier Layered Safe Reader (Option C + Option A)

Combine **Tier 1 (Pool-Bounds + Image-Bounds Fast Path)** for the ~90% of reads hitting known static slabs with **Tier 2 (VEH-Guarded Leaf Assembly Read Trampoline)** for the remaining ~10% of arbitrary pointer chases (ECS components, `model_info`, vtables, globals validation):

1. **Tier 1 (`PoolSlab` / `ImageSlab`)**:
   - At session start (and sanity-checked at 1 Hz via Tier 2), read each pool header (`vehicle_pool`, `ped_pool`, `object_pool`) once into a `Copy` `PoolSlab { storage, elem_size, max_count, flags_ptr, valid_mask }`.
   - Pool liveness + generation check + `Mat34V` read become **pure bounds-checked direct reads** inside `[storage, storage + max_count * elem_size)` and `[flags_ptr, flags_ptr + max_count * 4)`.
   - Zero syscalls, zero exceptions, zero `PAGE_GUARD` risk, **~4 ns for liveness + ~3 ns for a single 64-byte `Mat34V` read** (replacing 13 `ReadProcessMemory` syscalls = ~18–25 µs → **~2,500× faster**!).
2. **Tier 2 (`veh_read<T>` / `veh_read_bytes`)**:
   - A tiny **Win64 leaf `global_asm!` copy routine** using **only volatile registers** (`rax`, `rcx`, `rdx`, `r8`, `r9`) so `rsp` is never modified and no `.pdata` unwind table is needed.
   - A first-chance VEH (`AddVectoredExceptionHandler(1, veh_handler)`) checks ONLY:
     1. `ExceptionCode == EXCEPTION_ACCESS_VIOLATION` (`0xC0000005`) with `ExceptionInformation[0] == 0` (read fault) — OR `STATUS_IN_PAGE_ERROR` (`0xC0000006`).
     2. `ContextRecord.Rip` equals one of the **two exact probe instruction addresses** (`g2a_probe_qword` or `g2a_probe_byte`).
     3. On match: sets `ContextRecord.Rip = g2a_probe_fault as u64`, increments an atomic `VEH_READ_FAULTS` counter, and returns `EXCEPTION_CONTINUE_EXECUTION`.
     4. On anything else: immediately returns `EXCEPTION_CONTINUE_SEARCH` (~3 ns overhead, never touches LarpCity or game faults!).
   - **Why we reject Option B (background `VirtualQuery` sweep):** Under LarpCity, `VirtualQuery` contends on the kernel VAD lock (`AddressCreationLock`) across multi-GiB arenas, AND a cached map cannot prevent TOCTOU crashes when transient ECS/heap allocations are freed between sweeps. Option C + Option A gives **both** zero-syscall speed and hardware-enforced crash immunity.
   - **What about `safe_write`?** Co-op writes almost exclusively via engine natives; the few direct writes (`write_entity_pop`, `set_ped_loco_move_rate`, `release_population_hold_direct`) can either use Tier 1 (`PoolSlab` / `ImageSlab`) or a symmetric `g2a_probe_write_*` trampoline checking `ExceptionInformation[0] == 1` (write violation), retiring the 64-entry 50 ms `VirtualQuery` cache (`src/trainer.rs:4701-4766`) completely.

### 2.4 Rust Sketch Code (Stable Rust 1.88, `x86_64-pc-windows-msvc`)

```rust
//! Fast two-tier safe memory reader for mp2 (Windows x64).
//! Tier 1: Bounds-checked pool slab reads (0 syscalls, 0 exceptions, ~4 ns).
//! Tier 2: Win64 leaf-function probe + exact-RIP VEH (0 syscalls, ~3 ns valid, fault-safe).

use core::arch::global_asm;
use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_GUARD_PAGE, EXCEPTION_IN_PAGE_ERROR,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
    EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
};

/// Upper bound of canonical 48-bit user-mode virtual addresses on Windows x64.
const USER_MAX_ADDR: usize = 0x0000_7FFF_FFFF_0000;
const USER_MIN_ADDR: usize = 0x1_0000;

static VEH_INSTALLED: AtomicBool = AtomicBool::new(false);
static VEH_READ_FAULTS: AtomicU64 = AtomicU64::new(0);
/// Optional: allow catching `STATUS_GUARD_PAGE_VIOLATION` outside the current thread's stack
/// (useful for unit tests and guard-page hardening; keep `false` under LarpCity if the emulator
/// uses `PAGE_GUARD` for dirty-page write watches on title memory).
static CATCH_NON_STACK_GUARD_PAGE: AtomicBool = AtomicBool::new(false);

// Win64 leaf function: modifies ONLY volatile registers (rax, rcx, rdx, r8, r9).
// `rsp` is never touched, no callee-saved registers are clobbered -> valid Win64 leaf ABI.
global_asm!(
    r#"
    .section .text
    .globl g2a_guarded_copy
    .globl g2a_probe_qword
    .globl g2a_probe_byte
    .globl g2a_probe_fault
    .align 16
g2a_guarded_copy:
    // rcx = dst (*mut u8), rdx = src (*const u8), r8 = len (usize)
    test r8, r8
    jz .Lg2a_ok
.Lg2a_loop8:
    cmp r8, 8
    jb .Lg2a_loop1
g2a_probe_qword:
    mov r9, qword ptr [rdx]
    mov qword ptr [rcx], r9
    add rdx, 8
    add rcx, 8
    sub r8, 8
    jnz .Lg2a_loop8
    jmp .Lg2a_ok
.Lg2a_loop1:
    test r8, r8
    jz .Lg2a_ok
g2a_probe_byte:
    mov r9b, byte ptr [rdx]
    mov byte ptr [rcx], r9b
    inc rdx
    inc rcx
    dec r8
    jnz .Lg2a_loop1
.Lg2a_ok:
    mov eax, 1
    ret
g2a_probe_fault:
    xor eax, eax
    ret
    "#
);

unsafe extern "C" {
    fn g2a_guarded_copy(dst: *mut u8, src: *const u8, len: usize) -> u8;
    static g2a_probe_qword: u8;
    static g2a_probe_byte: u8;
    static g2a_probe_fault: u8;
}

/// Reads current thread's `[StackLimit, StackBase)` from Windows x64 TEB (`gs:[0x10]`, `gs:[0x08]`).
#[inline(always)]
unsafe fn current_thread_stack_bounds() -> (usize, usize) {
    let base: usize;
    let limit: usize;
    unsafe {
        core::arch::asm!(
            "mov {}, gs:[0x08]",
            "mov {}, gs:[0x10]",
            out(reg) base,
            out(reg) limit,
            options(nostack, readonly, preserves_flags),
        );
    }
    (limit, base)
}

unsafe extern "system" fn veh_handler(ep: *mut EXCEPTION_POINTERS) -> i32 {
    if ep.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let rec = unsafe { (*ep).ExceptionRecord };
    let ctx = unsafe { (*ep).ContextRecord };
    if rec.is_null() || ctx.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    let rip = unsafe { (*ctx).Rip } as usize;
    let p_qword = (&raw const g2a_probe_qword) as usize;
    let p_byte = (&raw const g2a_probe_byte) as usize;
    if rip != p_qword && rip != p_byte {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    let code = unsafe { (*rec).ExceptionCode };
    let handled = match code {
        EXCEPTION_ACCESS_VIOLATION => {
            // ExceptionInformation[0] == 0 means a read access violation.
            unsafe { (*rec).NumberParameters >= 2 && (*rec).ExceptionInformation[0] == 0 }
        }
        EXCEPTION_IN_PAGE_ERROR => true,
        EXCEPTION_GUARD_PAGE if CATCH_NON_STACK_GUARD_PAGE.load(Ordering::Relaxed) => {
            // Never intercept a fault inside our own thread's stack!
            let fault_addr = unsafe { (*rec).ExceptionInformation[1] };
            let (stack_lo, stack_hi) = unsafe { current_thread_stack_bounds() };
            fault_addr < stack_lo || fault_addr >= stack_hi
        }
        _ => false,
    };

    if !handled {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    VEH_READ_FAULTS.fetch_add(1, Ordering::Relaxed);
    unsafe { (*ctx).Rip = (&raw const g2a_probe_fault) as u64 };
    EXCEPTION_CONTINUE_EXECUTION
}

pub struct VehGuard(*mut c_void);

impl VehGuard {
    /// Installs the first-chance VEH once. Hold for DLL lifetime; drop on unload.
    pub fn install() -> Option<Self> {
        let h = unsafe { AddVectoredExceptionHandler(1, Some(veh_handler)) };
        if h.is_null() {
            return None;
        }
        VEH_INSTALLED.store(true, Ordering::Release);
        Some(Self(h))
    }
}

impl Drop for VehGuard {
    fn drop(&mut self) {
        VEH_INSTALLED.store(false, Ordering::Release);
        unsafe { RemoveVectoredExceptionHandler(self.0) };
    }
}

/// Tier 2: Fast, syscall-free safe read of any `Copy` value (works across any base/mirror).
#[inline]
pub fn fast_read<T: Copy>(addr: usize) -> Option<T> {
    let len = size_of::<T>();
    if len == 0 || addr < USER_MIN_ADDR {
        return None;
    }
    let end = addr.checked_add(len)?;
    if end > USER_MAX_ADDR || !VEH_INSTALLED.load(Ordering::Acquire) {
        return None;
    }
    let mut out = MaybeUninit::<T>::uninit();
    let ok = unsafe { g2a_guarded_copy(out.as_mut_ptr().cast::<u8>(), addr as *const u8, len) };
    (ok != 0).then(|| unsafe { out.assume_init() })
}

/// Tier 1: Validated snapshot of one RAGE pool (`vehicle_pool`, `ped_pool`, `object_pool`).
#[derive(Clone, Copy, Debug)]
pub struct PoolSlab {
    pub storage: usize,
    pub elem_size: usize,
    pub max_count: usize,
    pub flags_ptr: usize,
    pub valid_mask: u32,
}

impl PoolSlab {
    /// Loads & validates pool metadata via Tier 2 `fast_read`. Call at init & 1 Hz sanity check.
    pub fn load(pool_ptr_addr: usize, off_storage: usize, off_elem: usize, off_max: usize, off_flags: usize) -> Option<Self> {
        let pool = fast_read::<u64>(pool_ptr_addr)? as usize;
        let storage = fast_read::<u64>(pool.checked_add(off_storage)?)? as usize;
        let elem_size = fast_read::<u32>(pool.checked_add(off_elem)?)? as usize;
        let max_count = fast_read::<u32>(pool.checked_add(off_max)?)? as usize;
        let flags_ptr = fast_read::<u64>(pool.checked_add(off_flags)?)? as usize;
        let valid_mask = fast_read::<u32>(pool.checked_add(0x30)?)?;

        if storage < USER_MIN_ADDR || flags_ptr < USER_MIN_ADDR
            || !(64..=32_768).contains(&elem_size)
            || max_count == 0 || max_count > 32_768
        {
            return None;
        }
        // Probe first and last byte of both slabs once via Tier 2 to confirm backing memory exists.
        let storage_bytes = elem_size.checked_mul(max_count)?;
        let flags_bytes = max_count.checked_mul(4)?;
        fast_read::<u8>(storage)?;
        fast_read::<u8>(storage.checked_add(storage_bytes - 1)?)?;
        fast_read::<u32>(flags_ptr)?;
        fast_read::<u32>(flags_ptr.checked_add(flags_bytes - 4)?)?;

        Some(Self { storage, elem_size, max_count, flags_ptr, valid_mask })
    }

    /// O(1), 0-syscall slot index + live/generation check (~4 ns).
    #[inline]
    pub fn slot_if_live(&self, ent: usize, expected_gen: Option<u32>) -> Option<(u32, u32)> {
        if ent < self.storage {
            return None;
        }
        let off = ent - self.storage;
        let idx = off / self.elem_size;
        if idx >= self.max_count || off % self.elem_size != 0 {
            return None;
        }
        // SAFETY: `flags_ptr..flags_ptr + max_count*4` validated; pool array lives for session.
        let fl = unsafe { core::ptr::read_volatile((self.flags_ptr + idx * 4) as *const u32) };
        let live = if self.valid_mask != 0 { (fl & self.valid_mask) == self.valid_mask } else { fl != 0 };
        if !live {
            return None;
        }
        if let Some(gen_bits) = expected_gen {
            if (fl & 0x07FE_0000) != (gen_bits & 0x07FE_0000) {
                return None;
            }
        }
        Some((idx as u32, fl))
    }

    /// Single contiguous 64-byte `Mat34V` read directly from a validated live pool entity (~3 ns).
    #[inline]
    pub fn read_field_in_entity<T: Copy>(&self, ent: usize, field_off: usize) -> Option<T> {
        let off = ent.checked_sub(self.storage)?;
        if off >= self.max_count * self.elem_size || off % self.elem_size != 0 {
            return None;
        }
        if field_off.checked_add(size_of::<T>())? > self.elem_size {
            return None;
        }
        // Still routed through `g2a_guarded_copy` if paranoia mode is on, or direct read in Tier 1.
        Some(unsafe { core::ptr::read_unaligned((ent + field_off) as *const T) })
    }
}
```

### 2.5 Failure Modes & Mitigations

| Failure Mode | Mechanism | Mitigation |
| :--- | :--- | :--- |
| **1. `PAGE_GUARD` stripped on emulator dirty-tracking page** | Touching a `PAGE_GUARD` page raises `0x80000001` and Windows clears `PAGE_GUARD` atomically. | Default `CATCH_NON_STACK_GUARD_PAGE = false`; Tier 1 confines 90% of reads to known `PAGE_READWRITE` pool/image slabs; never blindly scan arbitrary unknown addresses with Tier 2 (keep `VirtualQuery` ONLY for one-time startup `auto_detect_title_image_base`). |
| **2. LarpCity VEH installed *after* ours** | `AddVectoredExceptionHandler(1, ...)` prepends to the VEH list. If LarpCity installs later, it runs first. | Even if LarpCity's VEH runs first, our faulting RIP is inside `mp2.dll` (host code, not guest code), so LarpCity ignores it and chains to us. Conversely, our VEH checks `rip == p_qword || rip == p_byte` first and chains everything else to LarpCity. |
| **3. DLL unload while another thread is inside `g2a_guarded_copy`** | If `mp2.dll` unloads while a worker thread faults, `veh_handler` is gone. | Only call `fast_read` on the game thread (per §4, workers never read game memory); remove VEH only after game-tick hook is unhooked and drained. |
| **4. Pool reallocated on title reload / map transition** | `storage` or `flags_ptr` changes if the game tears down pools during a full reload. | Re-validate pool pointer (`fast_read::<u64>(base + pool_rva)`) once per frame (1 × 3 ns read!); if the pool pointer or `storage` changed, rebuild `PoolSlab` and clear the entity index. |
| **5. Torn 64-byte read if read off main thread** | Another thread writes `Mat34V` concurrently. | Enforce main-thread-only reads (§4). On the main thread, RAGE entity transforms are quiescent during the tick hook. |
| **6. Hardware watchpoints / Debugger first-chance breaks** | WinDbg/VS breaks on first-chance `0xC0000005`. | Keep bad-pointer rate at 0 in steady state via Tier 1 liveness + generation checks; document `sxd av` in dev docs. |

### 2.6 Testing Outside the Game (Unit Tests with Guard Pages)

All tests run under `cargo +stable-x86_64-pc-windows-msvc test --release` in a normal Windows process with **no game or LarpCity required**:
1. **Unmapped / Null / Non-canonical address tests:** `fast_read::<u64>(0)`, `fast_read::<u64>(0x1000)`, `fast_read::<u64>(0x0000_7FFF_FFFF_FFF0)`, `fast_read::<u64>(usize::MAX)` -> all return `None` without raising exceptions (`VEH_READ_FAULTS` unchanged for pre-filtered addresses).
2. **`PAGE_NOACCESS` guard-page boundary straddle test (ASAN-style guard page):**
   - `VirtualAlloc(null, 2 * 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)`
   - `VirtualProtect(base + 4096, 4096, PAGE_NOACCESS, &mut old)`
   - Write sentinel `0xDEAD_BEEF_CAFE_BABEu64` at `base + 4088` (`page_end - 8`).
   - Assert `fast_read::<u64>(base + 4088) == Some(0xDEAD_BEEF_CAFE_BABE)`.
   - Assert `fast_read::<u64>(base + 4092) == None` (**4-byte straddle across `PAGE_NOACCESS` boundary!**) and `VEH_READ_FAULTS` incremented by 1.
   - Assert `fast_read::<u8>(base + 4096) == None` (byte loop fault at `g2a_probe_byte`).
   - Assert `fast_read::<[u8; 64]>(base + 4064) == None` (64-byte `Mat34V` straddle).
   - Clean up with `VirtualFree(..., MEM_RELEASE)`.
3. **Win32 `PAGE_GUARD` one-shot violation test:**
   - Allocate 1 page with `PAGE_READWRITE | PAGE_GUARD`.
   - With `CATCH_NON_STACK_GUARD_PAGE = true`: assert `fast_read::<u64>(page) == None` (catches `0x80000001` cleanly without crashing), while confirming that normal thread stack growth inside the same test still succeeds (TEB stack-bound check passes `0x80000001` on stack to OS).
4. **Concurrent decommit / TOCTOU stress test:**
   - Thread A toggles `VirtualAlloc(MEM_COMMIT)` / `VirtualFree(MEM_DECOMMIT)` on a 64 KiB region 10,000 times.
   - Thread B calls `fast_read::<[u64; 8]>(ptr)` in a tight loop.
   - Assert zero crashes, every `Some(v)` matches the written pattern (never partial garbage if validated with magic), and throughput > 50M reads/sec when committed.
5. **Pool-slab bounds & generation test:**
   - Construct a synthetic `PoolSlab` backed by `VirtualAlloc` with 512 slots (`elem_size = 256`, `valid_mask = 0x8000_0000`).
   - Test valid live slot, misaligned pointer (`storage + 13`), out-of-bounds pointer (`storage + 512 * 256`), dead slot (`flags = 0`), and recycled slot with mismatched generation bits (`0x0002_0000` vs `0x0004_0000`).
6. **Microbenchmark assertion:**
   - Time 1,000,000 `fast_read::<[u32; 16]>` (64-byte `Mat34V`) calls vs. 10,000 `ReadProcessMemory` calls -> verify `fast_read` is **< 10 ns/read** (>100× faster than `ReadProcessMemory`).

---

## 3. Incremental Pool Scans & Hash-Map Entity Indexes

### 3.1 Why Today's Pool Scans Stall

Today, every pool scan calls `find_nearby_entities_in_pool` (`src/trainer.rs:9682-9759`):
- Walks **every slot `0..max_count`** in a single frame (called 2× in `scan_own_traffic`, 2× in `sweep_own_traffic`, 2× in `scan_own_life`, 1× in `scan_own_dispatch`).
- Allocates a fresh `FastSafeReader::new()` (`:9694`), incurring 4–6 cold `VirtualQuery` syscalls per call.
- Checks `exclude.contains(&ent)` linearly (`:9732`) for every live entity.
- Throws away the `pos` it just read, forcing `group_candidates` (`src/hook.rs:35586`) to re-read `read_entity_basis_and_pos` (4 RPMs each) for up to `scan_cap = 384` vehicles and `256` peds!
- Downstream state tables all do linear `Vec` scans: `traffic_measured_vel` (`src/hook.rs:35110`), `CAR_POLICE_READ` (`:35340`), `in_cars.contains(&q)` (`:35673`), `COOP_CAR_SIDE` (`:38829, :5908`), `TRAFFIC_PED_SIDE` (`:38223`), `COOP_PEER_SIDE` (`:38951, :39190`), and `TrafficBook::keys` (`src/coop/traffic.rs:2447`).

### 3.2 Incremental Scanner with Engine Generation Counters

From verified 1.0.2.1 pool disassembly (`docs/research/traffic/NOTES.md:62-78`, `src/coop/police.rs:37-51`), every pool slot `i` has a 32-bit flags word `flags[i]` containing:
- **Live mask bits:** `(fl & valid_mask) == valid_mask`
- **10-bit engine generation counter:** `fl & 0x07FE_0000` (incremented whenever a slot is reused for a new entity).

We exploit this directly:

1. **Fixed `N = 64` slots per frame per pool (`PoolScanner`):**
   - `flags[cursor..cursor + 64]` is **256 bytes** (4 contiguous L1 cache lines) read directly from `PoolSlab`.
   - For a 512-slot pool, a full discovery pass finishes every **8 frames (133 ms / 7.5 Hz)**; for a 1024-slot pool, every **16 frames (266 ms / 3.75 Hz)**.
   - Total CPU time for 64 slots: **~1–5 µs/frame** (zero syscalls!).
2. **Generation-delta diffing (`prev_flags: Vec<u32>`):**
   - Compare `fl = slab.flags[i]` against `prev_flags[i]`:
     - **Unchanged dead (`!live && !was_live`):** skip (1 branch, ~1 ns).
     - **Became dead (`!live && was_live`):** remove slot `i` from `EntityIndex`, clear bit in `live_bits`, push `PoolEvent::Despawned { slot, ent, gen }`.
     - **New or recycled (`live && (!was_live || (fl ^ prev) & GEN_MASK != 0)`):** read immutable metadata **once** (`model_hash64`, `entity_id`, `pop_type`, `is_law`), insert into `EntityIndex`, push `PoolEvent::Spawned`.
     - **Still live, same generation (`live && same_gen`):** skip static metadata reads completely! Only update `pos` if within the discovery slice (1 direct 16-byte `ped_pos_packed` read = ~2 ns).
3. **Active-Set Refresh (Separate from Discovery):**
   - The ~48–64 entities actively synced to peers are updated directly by their cached `(slot_idx, expected_gen)` at the send cadence (e.g., 16 cars/frame across 3 frames = 20 Hz at 60 fps) using **1 `flags[slot_idx]` check + 1 64-byte `Mat34V` read** (~7 ns/entity). No pool scan needed!

### 3.3 O(1) Entity Index Data Structures (Zero Linear Scans)

Replace every `Vec<u64>` / `Vec<Side>` lookup with two cache-friendly structures (zero extra crate dependencies using a tiny `FxU64Hasher` with `std::collections::HashMap`, or `rustc-hash`):

```rust
/// Bitset indexed by pool slot (`max_count <= 4096` -> 512 bytes = 8 cache lines).
/// Replaces `exclude.contains(&ent)` and `in_cars.contains(&q)` with a 1 ns bit test.
pub struct SlotBitset {
    words: Vec<u64>,
}

impl SlotBitset {
    pub fn new(max_count: usize) -> Self {
        Self { words: vec![0; max_count.div_ceil(64)] }
    }
    #[inline] pub fn clear(&mut self) { self.words.fill(0); }
    #[inline] pub fn set(&mut self, slot: usize) { self.words[slot >> 6] |= 1u64 << (slot & 63); }
    #[inline] pub fn unset(&mut self, slot: usize) { self.words[slot >> 6] &= !(1u64 << (slot & 63)); }
    #[inline] pub fn test(&self, slot: usize) -> bool { (self.words[slot >> 6] & (1u64 << (slot & 63))) != 0 }
}

/// Stable handle to a tracked pool entity: immune to ABA pointer reuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EntityKey {
    pub slot: u16,
    pub gen: u16, // (flags & 0x07FE_0000) >> 17
}

#[derive(Clone, Copy, Debug)]
pub struct IndexedEntity {
    pub key: EntityKey,
    pub ptr: usize,
    pub entity_id: u32,
    pub model_hash64: u64,
    pub pop_type: u8,
    pub is_law: bool,
    pub last_pos: [f32; 3],
    pub last_vel: [f32; 3],
    pub last_pos_ms: f64,
}

/// Primary O(1) pool mirror: direct slot indexing (no hashing for pool pointers!)
/// + fast secondary hash map from network `net_id: u16` -> `EntityKey`.
pub struct PoolIndex {
    pub slab: PoolSlab,
    cursor: usize,
    prev_flags: Vec<u32>,
    slots: Vec<Option<IndexedEntity>>, // O(1) direct index by `slot`
    pub excluded: SlotBitset,          // local player, peers, copies, trainer spawns
    pub seated_in_car: SlotBitset,     // ped slots currently occupying vehicles
    by_net_id: std::collections::HashMap<u16, EntityKey, FxBuildHasher>,
}

const GEN_MASK: u32 = 0x07FE_0000;

impl PoolIndex {
    /// Incremental scan of `budget_slots` (e.g. 64) slots per frame (~2-5 us total).
    pub fn scan_slice(
        &mut self,
        budget_slots: usize,
        off_pos: usize,
        off_ent_id: usize,
        off_pop: usize,
        now_ms: f64,
    ) -> usize {
        let max = self.slab.max_count;
        if max == 0 {
            return 0;
        }
        let n = budget_slots.min(max);
        let mut live_touched = 0usize;
        for _ in 0..n {
            let i = self.cursor;
            self.cursor = if i + 1 == max { 0 } else { i + 1 };

            let fl = unsafe { core::ptr::read_volatile((self.slab.flags_ptr + i * 4) as *const u32) };
            let prev = self.prev_flags[i];
            let live = if self.slab.valid_mask != 0 {
                (fl & self.slab.valid_mask) == self.slab.valid_mask
            } else {
                fl != 0
            };
            let was_live = if self.slab.valid_mask != 0 {
                (prev & self.slab.valid_mask) == self.slab.valid_mask
            } else {
                prev != 0
            };
            self.prev_flags[i] = fl;

            if !live {
                if was_live {
                    self.slots[i] = None;
                }
                continue;
            }
            live_touched += 1;
            let ent = self.slab.storage + i * self.slab.elem_size;
            let gen = ((fl & GEN_MASK) >> 17) as u16;
            let changed = !was_live || ((fl ^ prev) & GEN_MASK) != 0 || self.slots[i].is_none();

            // 16-byte direct read of packed position (~2 ns).
            let Some(raw_pos) = self.slab.read_field_in_entity::<[u32; 4]>(ent, off_pos) else {
                continue;
            };
            let pos = unpack_sector_pos(raw_pos);

            if changed {
                let entity_id = self.slab.read_field_in_entity::<u32>(ent, off_ent_id).unwrap_or(0);
                let pop_word = self.slab.read_field_in_entity::<u32>(ent, off_pop).unwrap_or(0);
                // Pointer chase `[ent+0x20] -> [mi+0x60]` via Tier 2 VEH read (only once per spawn!).
                let model_hash64 = self.slab.read_field_in_entity::<u64>(ent, 0x20)
                    .and_then(|mi| fast_read::<u64>(mi as usize + 0x60))
                    .unwrap_or(0);
                self.slots[i] = Some(IndexedEntity {
                    key: EntityKey { slot: i as u16, gen },
                    ptr: ent,
                    entity_id,
                    model_hash64,
                    pop_type: ((pop_word >> 18) & 0xF) as u8,
                    is_law: false, // filled lazily by budgeted P1 task if needed
                    last_pos: pos,
                    last_vel: [0.0; 3],
                    last_pos_ms: now_ms,
                });
            } else if let Some(entry) = &mut self.slots[i] {
                let dt = ((now_ms - entry.last_pos_ms) * 0.001) as f32;
                if dt > 0.005 {
                    let k = (dt / 0.1).clamp(0.05, 1.0);
                    for a in 0..3 {
                        let v = ((pos[a] - entry.last_pos[a]) / dt).clamp(-120.0, 120.0);
                        entry.last_vel[a] += (v - entry.last_vel[a]) * k;
                    }
                    entry.last_pos = pos;
                    entry.last_pos_ms = now_ms;
                }
            }
        }
        live_touched
    }

    /// O(1) lookup of an entity pointer without any hash or syscall.
    #[inline]
    pub fn get_by_ptr(&self, ent: usize) -> Option<&IndexedEntity> {
        let off = ent.checked_sub(self.slab.storage)?;
        let idx = off / self.slab.elem_size;
        if idx >= self.slab.max_count || off % self.slab.elem_size != 0 {
            return None;
        }
        self.slots[idx].as_ref()
    }
}
```

**Complexity improvement:**
- `exclude.contains(&ent)` (`O(|exclude|)` per live entity ≈ 110 comparisons × 400 live entities = 44,000 compares/scan) → **`SlotBitset::test(i)` (`O(1)`, 1 instruction)**.
- `COOP_CAR_SIDE` / `TRAFFIC_PED_SIDE` / `COOP_PEER_SIDE` / `TRAFFIC_MOTION` / `CAR_POLICE_READ` linear searches → **direct `slots[idx]` or `HashMap<u16, ..., FxBuildHasher>` (`O(1)`)**.
- Static metadata (`model_hash64`, `entity_id`, `pop_type`, `look`, `is_law`) read **once per entity lifetime** instead of 10–20× per second!

---

## 4. Moving Work Off the Game Thread

### 4.1 Thread-Boundary Partition

| Work Item | Current Thread (`menyoo-dx12`) | Target Thread (`mp2`) | Rationale |
| :--- | :--- | :--- | :--- |
| **UDP / WebSocket RX** | `gottwoapples-coop-rx` (`coop.rs:1278`) | **`mp-net` worker** | Already off-thread; merge into unified `mp-net` event loop. |
| **UDP / WebSocket TX (`send_to`)** | **Game thread** (`coop.rs:1385`) | **`mp-net` worker** | Removes synchronous Winsock syscalls from game tick. |
| **Packet decode / encode / protocol `Client`** | **Game thread** (`coop.rs:1411-1538`, up to 512 pkts/tick) | **`mp-net` worker** | Zero deserialization, validation, or packet allocation on game thread. |
| **Entity books (`CarBook`, `TrafficBook`), sticky selection, `rank_for_group_sticky`, timeout/grace sweeps** | **Game thread** (`coop.rs:1458-1536`) | **`mp-net` worker** | Pure Rust data structures; no game pointers dereferenced. |
| **Snapshot interpolation / dead-reckoning** | **Game thread** (`coop.rs:2238-2313`) | **Split:** Ring management & Hermite/spline coefficients on **`mp-net`**; tiny 1-line linear/slerp advance `(base_pos + vel * dt)` at exact `frame_now` on **Game thread** | Avoids half-tick worker-phase jitter while keeping game-thread math < 15 µs for 75 entities. |
| **File logging (`GotTwoApples.log` & `profile.log`)** | **Game thread** (`larp_hold.rs:70-79`) & **Present thread** (`profiler.rs:324-334`) | **`mp-log` worker** (single persistent `BufWriter<File>`, flushed every 500 ms or on error/shutdown) | Eliminates 100% of `CreateFileW`/NTFS/Defender hitches from both game and render threads. |
| **Server host log drain (`poll_host`)** | **Game thread** (`coop.rs:2423`) | **`mp-log` worker** (direct pipe) | Zero string formatting/file I/O on game thread. |
| **Nametag 3D→2D projection math** | **Present thread** (`render.rs:5121`) | **Present thread** (reading lock-free `TripleBuf<NametagSnap>`) | Only 3–31 peers (~2 µs); eliminates `COOP_TAG_PEERS` mutex + per-frame `Vec`/`String` allocations. |
| **All game memory reads (`PoolSlab` / `fast_read`)** | Game thread | **MUST stay on Game thread** | Game mutates pools/components on main thread without locks; reading off-thread risks torn reads & UAF. |
| **All native & virtual calls (velocity, `SetMatrix`, tasks, spawns, destroys, blips, radio, pop caps)** | Game thread | **MUST stay on Game thread** | RAGE engine TLS, physics, script-handle table, and entity pools are strictly main-thread-affine. |

### 4.2 Channel & Synchronization Primitives Comparison

Note from `Cargo.lock`: `menyoo-dx12-src` intentionally maintains a minimal dependency tree (no `crossbeam`, `flume`, `rtrb`, or `parking_lot` currently).

| Primitive | Topology | Lock-Free / Wait-Free | Extra Crates | Best Use in `mp2` |
| :--- | :--- | :--- | :---: | :--- |
| **`std::sync::mpsc::sync_channel(N)`** | Bounded MPSC | **Lock-free bounded array** (uses `crossbeam-channel` internals since Rust 1.67; workspace is Rust 1.88) | **0** | **`mp-log` channel** (MPSC: game, Present, `mp-net`, host server → `mp-log`), using `try_send` so producers never block. |
| **`rtrb`** | Bounded SPSC ring | **Wait-free** (cache-line padded atomic head/tail, zero CAS retry, zero alloc per push) | **1 tiny crate** (0 transitive deps) | **Game → `mp-net`** (`LocalSample`, `SpawnAck`, `EntityGone`) and **`mp-net` → Game** (`SpawnCmd`, `DespawnCmd`, `HitOrder`, `WorldSync`). |
| **`crossbeam-channel`** | Bounded MPMC + `select!` | Lock-free bounded array | 2 crates (`crossbeam-channel`, `crossbeam-utils`) | Good alternative if `mp-net` needs `select!` across multiple internal channels (WS + UDP + timers + game cmds). |
| **Custom `TripleBuf<T>` (~55 lines of `std::sync::atomic`)** | SPSC latest-state | **Wait-free** (1 `AtomicUsize::swap`, ~5 ns, 0 allocations after init, drops stale frames automatically) | **0** | **`mp-net` → Game (`FrameTargets`)**, **Game → Present (`NametagSnap`, `HudSnap`)**. Completely replaces `COOP_RUNTIME` `Mutex` and eliminates `COOP_TRY_LOCK_DROPS` (`src/coop.rs:3715`)! |

**Recommendation:**
1. **`TripleBuf<T>` (zero deps)** for all latest-state snapshots (`FrameTargets`, `NametagSnap`, `HudSnap`): writer always overwrites the back slot and swaps; reader always gets the freshest frame in ~5 ns with zero lock contention and zero heap allocation (reusing pre-sized `Vec` buffers inside the 3 slots).
2. **`rtrb` (wait-free SPSC, 0 transitive deps)** — or **`std::sync::mpsc::sync_channel`** if strict zero-new-deps is preferred — for discrete event/command streams (`SpawnCmd`, `DespawnCmd`, `LocalTrafficBatch`, `HitOrder`).
3. **`std::sync::mpsc::sync_channel(512)`** for **`mp-log`**: any thread calls `try_send(LogLine)`; on `TrySendError::Full`, increment `LOG_DROPPED: AtomicU64` instead of blocking the game thread!

```rust
/// Zero-dependency wait-free Triple Buffer for latest-frame state handoff.
/// Slot indices: 0, 1, 2. `shared` packs `(slot_idx: bits 0..2) | (dirty_bit: bit 2)`.
pub struct TripleBuf<T> {
    slots: [core::cell::UnsafeCell<T>; 3],
    shared: core::sync::atomic::AtomicUsize,
}

unsafe impl<T: Send> Sync for TripleBuf<T> {}

pub struct TripleWriter<T> {
    buf: std::sync::Arc<TripleBuf<T>>,
    back: usize,
}

pub struct TripleReader<T> {
    buf: std::sync::Arc<TripleBuf<T>>,
    front: usize,
}

impl<T> TripleWriter<T> {
    #[inline]
    pub fn back_mut(&mut self) -> &mut T {
        // SAFETY: writer exclusively owns `self.back`.
        unsafe { &mut *self.buf.slots[self.back].get() }
    }

    /// Publishes `back` as the new latest snapshot (wait-free, 1 atomic swap).
    #[inline]
    pub fn publish(&mut self) {
        let prev = self.buf.shared.swap(self.back | 0b100, Ordering::AcqRel);
        self.back = prev & 0b11;
    }
}

impl<T> TripleReader<T> {
    /// Swaps in the newest published snapshot if one arrived; returns `&T`.
    #[inline]
    pub fn read(&mut self) -> &T {
        if (self.buf.shared.load(Ordering::Relaxed) & 0b100) != 0 {
            let prev = self.buf.shared.swap(self.front, Ordering::AcqRel);
            self.front = prev & 0b11;
        }
        // SAFETY: reader exclusively owns `self.front`.
        unsafe { &*self.buf.slots[self.front].get() }
    }
}
```

---

## 5. Per-Frame Budget Scheme & Gate 2 Acceptance Criteria

### 5.1 Three-Tier Time-Sliced Budget (`FrameBudget`)

With Tier 1/2 fast reads + off-thread net/log, steady-state costs drop from **3.4–7.0 ms/f** to **~0.25–0.55 ms/f**. To guarantee we **never** exceed **1.0 ms median** or trigger a **>50 ms hitch** during heavy spawns, intersections, or joins, `mp2`'s main-thread tick uses a strict **`FrameBudget`** (measured via `QueryPerformanceCounter` / `Instant` at phase boundaries, not per read):

| Tier | Budget Envelope | What Runs | Key Throttles & Savings vs. Today |
| :--- | :--- | :--- | :--- |
| **P0 — Mandatory** | Target **< 0.30 ms** (always runs) | 1. Swap `TripleBuf<FrameTargets>` (< 1 µs).<br>2. Read local ped + cam + vehicle via Tier 1/2 (~10 µs).<br>3. Apply **3 friends** (single loop — merge loops 1 & 2, reuse `Mat34V` & camera read for nametags!).<br>4. Apply **visible/near car copies** (`< 60 m` every frame; `60–150 m` at 30 Hz even/odd; `> 150 m` at 15 Hz 4-way stagger) + **cached `ScriptHandle`** per copy entity (eliminates ~100 `GetScriptHandleForEntity` calls/frame!).<br>5. Apply **24 traffic peds**: skip `read_entity_velocity_native` + `read_ped_current_mbr_native` unless verbose walk diagnostics are explicitly enabled (saves **72 native calls/frame**!), and use 3-point piecewise MBR map for traffic peds (saves **24 `SpeedToMBR` calls/frame**!). | Cuts follower P0 from ~2.8 ms down to **~0.20–0.35 ms**! |
| **P1 — Periodic / Incremental** | Runs while `elapsed < 0.65 ms` | 1. **Incremental pool scan:** 64 veh + 64 ped slots (~5 µs).<br>2. **Owner active-car refresh:** max 16 cars/frame (covers 48 cars at 20 Hz, 0 pool walks!).<br>3. **Follower damage watch:** stagger **8 entities/frame** (covers 48 cars + 24 peds in 9 frames = 150 ms, zero 10 Hz spike!).<br>4. **Radio / siren / car-status edges:** only on changed state, max 2 cars/frame.<br>5. **Blip health check:** 1 peer every 30 ticks (instead of all peers every 90 ticks). | Completely flattens the 10 Hz / 20 Hz / 4 Hz / 2 Hz sawtooth spikes! |
| **P2 — Heavy Work Queue** | Runs while `elapsed < 0.80 ms` | **Time-sliced priority-aged queue** for expensive engine operations:<br>• **Spawns:** max **1 vehicle OR 1 ped spawn per frame** (never both in one frame).<br>• **Despawns (`destroy_entity_checked`):** max **2 entities/frame** (down from 8/frame burst).<br>• **Vehicle looks (`apply_vehicle_looks`):** max **1 car/frame**.<br>• **Model preload (`traffic_model_ready`):** max **2 models/frame**. | Eliminates spawn/sweep/look frame-time spikes; guarantees no burst ever approaches 50 ms. |
| **Emergency Hitch Breaker** | Hard cutoff **1.20 ms** | If any single native call (e.g. cold spawn) pushes `elapsed >= 1.20 ms`, immediately abort P1/P2 for this frame, increment `budget_deferred`, and resume at the saved queue cursor next frame. | Prevents cascading multi-op hitches. |

```rust
pub struct FrameBudget {
    start: std::time::Instant,
    p1_cutoff_us: u64,   // 650 us
    p2_cutoff_us: u64,   // 800 us
    hard_cutoff_us: u64, // 1200 us
    pub deferred: u32,
}

impl FrameBudget {
    #[inline]
    pub fn start_frame() -> Self {
        Self {
            start: std::time::Instant::now(),
            p1_cutoff_us: 650,
            p2_cutoff_us: 800,
            hard_cutoff_us: 1200,
            deferred: 0,
        }
    }

    #[inline]
    pub fn elapsed_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }

    #[inline]
    pub fn allow_p1(&self) -> bool {
        self.elapsed_us() < self.p1_cutoff_us
    }

    #[inline]
    pub fn allow_p2(&self) -> bool {
        self.elapsed_us() < self.p2_cutoff_us
    }

    #[inline]
    pub fn overrun(&self) -> bool {
        self.elapsed_us() >= self.hard_cutoff_us
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WorkPriority {
    Despawn = 0,     // free pool slots first
    PeerSpawn = 1,   // remote player copies before traffic
    TrafficSpawn = 2,
    ApplyLook = 3,
    ModelPreload = 4,
}
```

### 5.2 Projected Cost After Redesign (Same 3 Friends + 48 Cars + 24 Peds Workload)

| Component | Today (`menyoo-dx12`) | Redesigned (`mp2`) | Speedup / Change |
| :--- | ---: | ---: | :--- |
| Memory reads (`ReadProcessMemory` / `VirtualQuery`) | ~1,770 RPM/f + ~1.0 cold VQ/f (**2.0–4.5 ms/f**) | **0 RPM/f, 0 VQ/f** (~1,200 Tier 1/2 reads @ ~4 ns = **0.005 ms/f**) | **~400× faster** |
| Car copies (48 cars, distance-tiered + cached `ScriptHandle`) | ~147 natives + ~18 `SetMatrix` (**0.50–1.0 ms/f**) | ~35–55 natives + ~10 `SetMatrix` (**0.14–0.28 ms/f**) | **~3.5× faster** |
| Traffic peds (24 peds, diag reads off, 3-pt MBR map) | ~158 natives/f (**0.55–1.0 ms/f**) | ~30–40 natives/f (**0.08–0.15 ms/f**) | **~6× faster** |
| 3 Friends (single merged loop, 1 camera read) | ~115 RPM + 28 natives (**0.20–0.38 ms/f**) | 0 RPM + ~18 natives (**0.04–0.08 ms/f**) | **~5× faster** |
| Pool scans & owner updates (incremental 64 slots/f + `PoolIndex`) | 8–28 ms spikes @ 10 Hz (**1.5–3.5 ms/f avg**) | ~64 slots + 16 active cars (**0.03–0.08 ms/f**, flat) | **~30× faster, zero spikes** |
| Net pump / encode / decode / UDP `send_to` | **0.15–0.45 ms/f** (game thread) | **< 0.01 ms/f** (`TripleBuf` swap; work on `mp-net`) | **Off-thread** |
| Logging (`GotTwoApples.log` / `profile.log`) | **2–25 ms hitches** (sync file open/close) | **< 0.001 ms/f** (`try_send` to `mp-log`) | **Off-thread** |
| **TOTAL MAIN-THREAD MP COST** | **3.4–7.5 ms/f avg (10–28 ms spikes)** | **0.32–0.65 ms/f median (< 1.2 ms p99)** | **~8–12× faster; passes Gate 2 with headroom** |

### 5.3 `profile.log` Extensions & Gate 2 Acceptance Criteria

Today's `src/profiler.rs:20-52, 254-301` has four blind spots that must be fixed in `mp2`'s profiler:
1. It computes **mean and max** per `Sect`, not **median (p50) and p95/p99** — yet Gate 2 is defined on **median < 1 ms/frame**. Store a bounded ring of per-frame `mp_total_us: Vec<u32>` (300–600 frames per 5 s window = 2.4 KB, sorted once every 5 s on `mp-log`, not Present!) to report **p50 / p95 / p99 / max**.
2. `Sect::CoopPlayers` merges peers, 48 cars, 24 peds, sweeps, blips, and spawns into one bucket. Split into granular `MpSect` scopes.
3. `Sect::MemoryChecks` calls `Instant::now()` + 4 atomics per read, distorting micro-reads. Replace with a thread-local `u64` counter flushed once per frame!
4. `profiler::write_lines` (`src/profiler.rs:324-334`) opens/closes `profile.log` synchronously on the Present thread — route it through `mp-log`.

#### Proposed `profile.log` Sections & Format

Every 5 seconds, `mp-log` writes one summary line (and individual hitch lines whenever `frame_ms >= 50.0`):

```text
HH:MM:SS | 60 fps, frame p50 16.6 / p99 18.2 / max 22.1 ms, hitches 0 (mp_caused 0)
  | mp_total p50 0.44 / p95 0.72 / p99 0.94 / max 1.48 ms
  | breakdown(p50 ms): local 0.02, scan 0.03, peers 0.06, cars 0.21, peds 0.09, queue 0.02, net_xfer 0.01
  | off_thread(p50/max ms): mp_net 0.38/1.90, mp_overlay 0.05/0.18
  | counts(5s): reads 342000, veh_faults 0, mem_syscalls 0, natives 28400, spawns 12, despawns 9, deferred 3, log_drops 0
  | scene: role=follower peers=3 cars=48 peds=24
```

Hitch line format (emitted whenever `frame_ms >= 50.0`, attributing cause cleanly):
```text
HH:MM:SS hitch 64.2 ms | mp_total 0.51 ms (local 0.02, scan 0.03, peers 0.07, cars 0.24, peds 0.11, queue 0.03, net_xfer 0.01) | mp_overlay 0.06 ms | spawns 0, despawns 0 | NOT caused by MP (0.9% of frame)
```
An MP-caused hitch is defined as any frame with `frame_ms >= 50.0` where `(mp_total_ms + mp_overlay_ms) >= 5.0` OR `(mp_total_ms + mp_overlay_ms) >= 0.25 * frame_ms` (or any single `mp_total_ms >= 50.0` regardless of frame time).

#### Gate 2 Acceptance Matrix

Test protocol: **5-minute continuous co-op run** in a dense city area with **4 players (3 friends), 48 car copies, 24 ped copies**, measured across **both Owner and Follower roles** (including driving at highway speed, combat/gunfire, and 1 follower join/leave cycle):

| Metric (`profile.log` field) | Gate 2 Pass Threshold | Hard Fail Condition |
| :--- | :--- | :--- |
| **`mp_total` median (p50)** | **< 1.00 ms/frame** (target: `<= 0.65 ms`) | Any 5 s window with `mp_total p50 >= 1.00 ms` in steady state |
| **`mp_total` p95** | **< 1.50 ms/frame** | Sustained `p95 >= 2.00 ms` |
| **`mp_total` p99** | **< 2.50 ms/frame** | Sustained `p99 >= 4.00 ms` |
| **`mp_total` max** | **< 10.0 ms/frame** (even during spawns/joins) | Any single frame with `mp_total >= 50.0 ms` |
| **MP-caused hitches (`mp_caused`)** | **0** over the entire 5-minute run | `>= 1` hitch > 50 ms where `mp_total + mp_overlay >= 5.0 ms` |
| **`mp_overlay` median (p50)** | **< 0.25 ms/frame** (Present thread) | `p50 >= 0.50 ms` |
| **`mp_net_xfer` median (p50)** | **< 0.03 ms/frame** (game-thread handoff) | `p50 >= 0.10 ms` (indicates blocking/lock contention) |
| **`mem_syscalls` (steady state)** | **0** (zero `ReadProcessMemory` / `VirtualQuery` after init) | `> 0` in steady state |
| **`veh_faults` (steady state)** | **0** (except rare 1–2 on sudden entity teardown) | `> 10` per 5 s window (indicates stale pointer bug) |
| **`log_drops`** | **0** in steady state | Non-zero in steady state (indicates log spam on hot path) |
| **FPS delta vs. MP-off baseline** | **<= 2 fps delta** at 60 fps (<= 5% frame-time increase) | **> 5 fps loss** attributable to MP |
