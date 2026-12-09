# Shared traffic pop-in while standing still

Read-only research for GotTwoApples (`menyoo-dx12-src`) investigating the report:

> *"Vehicles still pop in and out even when not moving around?"*

Evidence: code audit of `src/coop/traffic.rs`, `src/hook.rs`, `src/coop.rs`, `src/config.rs`, the co-op protocol crate, `server/src/traffic.rs`, `server/src/lib.rs`, `server/src/config.rs`, prior research (`docs/research/traffic/NOTES.md`, `docs/research/police/NOTES.md`), the installed configs (`GotTwoApples.ini`, `gottwoapples-server.ini`, `rvas.json`), the full 2,154-line session log (`<LarpCity folder>\bin\GotTwoApples\GotTwoApples.log`, ~19 minutes of 2-player play), and deterministic simulations of the ranking, server-ID, and wire-budget logic.

---

## Verdict (plain words)

Even when both players stand completely still, **shared vehicles pop out and back in for four overlapping reasons — two major bugs in how copies are tracked and kept alive, one leak in follower traffic suppression, and one bandwidth/spawn bottleneck:**

1. **The follower's 1.5 s grace period is broken by the server, so passing cars constantly knock stationary cars out and respawn them under new IDs (Biggest traffic-code bug).**
   - On a busy street, the owner's game has **64+ cars** within 320 m (`GotTwoApples.log` line 29 hits the 64-car scan ceiling on the very first tick), but only shares the **32 nearest** (`traffic_cars = 32`) with **no stickiness or hysteresis** (`TrafficBook::build_report` → `nearest_first`).
   - Even when both players stand still, moving traffic driving past pushes parked/slower cars from rank #32 to #33 for a second or two, then lets them slide back into the top 32.
   - **The killer bug (`server/src/traffic.rs:391–394`):** the server's `take_report` **immediately deletes** any car missing from a single 10 Hz set, erasing its server ID. When that same car returns to the top 32 even 200 ms later, the server gives it a **brand-new server ID**. The follower's `leaving` grace (`traffic_grace_ms = 1500`) matches by server ID, so it **never rescues the car** (0% rescue rate in simulation!). Instead, the old copy dies after 1.5 s and a fresh copy spawns — often briefly duplicating on top of the old one or vanishing and popping back in.
   - **Compounding bug (`server/src/traffic.rs:391, 458`):** `take_report` runs `upsert` *before* `retain` (and `on_traffic_report` runs `upsert` on each arriving part first), so whenever the owner already has 32 cars, `have[1] >= caps.0` **silently drops every incoming replacement car for a full set cycle**.
   - **In the log:** the server burned through **~5,189 IDs in ~19 minutes (~4.5 new IDs/s)**; in one 45-second on-foot follower stretch (lines 2010–2103), **~35–45 car copies** (~1 car/s) were destroyed by `drop_left`.

2. **The game itself deletes car copies (both traffic copies and co-op cars) because they are spawned as ordinary ambient cars (`pop = 5`), detached from the cheat slot, and never marked as mission entities.**
   - `spawn_cheat_vehicle` spawns every car copy with internal population type **5 (`POPTYPE_RANDOM_WANDER`)** — the exact same pop type as **59 of 64 (92%) ordinary ambient cars** (log line 29).
   - `apply_traffic_car_spawned` immediately detaches the copy from `cheat_vehicle_handle` (`give_back_cheat_slot`) and calls `write_copy_pop`, which **does nothing** because `traffic_copy_pop = 0` in `GotTwoApples.ini` (default). Meanwhile, a follower's game has its ambient vehicle caps forced to **0** — so the game's ambient culler actively deletes the copies.
   - When the game deletes a traffic car copy, `step_coop_traffic` (`src/hook.rs:35020–35022`) calls `traffic_entity_gone` **with zero logging**, waits `RESPAWN_AFTER_MS = 2000 ms`, and respawns it — classic pop-out / pop-in while standing still.
   - **In the log:** co-op car copies (same `spawn_cheat_vehicle` path, *with* vanish logging) were culled by the game at **52 m (16 s old), 106 m (5.0 s old), 120 m, 158 m, 161 m** (lines 269, 281, 285, 1149, 1322), **even while Tide was Traffic Owner**. On the follower side, up to **10–11 listed traffic cars were unspawned at once** (lines 933, 1280) and `removals` reported **14 entities already `gone` before deletion**.

3. **On the follower, the game's own local traffic keeps spawning despite caps = 0, then pops out 1 second later via the fade sweep.**
   - `step_population_hold` zeroes random/parked vehicle caps and `ped_density_set_this_frame`, but does **not** set `veh_density_set_on_roads_this_frame`, `veh_population_budget`, or wandering/scenario ped densities (`docs/research/traffic/NOTES.md` §2.2–2.3).
   - **In the log:** even minutes into steady-state following (long after the initial 110–140 entity sweep), the follower's game continuously spawned **10–30 own people/cars every 10 seconds** (over 750+ entities across steady-state following), which appeared on screen, stayed solid up to 500 ms (`SWEEP_EVERY`), faded out over 1 s, and vanished.

4. **Car looks bloat every set, stall spawning for 1.5 s, and a `try_lock` tick drop briefly un-holds population.**
   - `car_police_fields` reads 24-part `TrafficLook` (**201 B extra → 253 B/car**) for **all 32 cars, not just police cars**, and re-sends them every `2000 ms` in lockstep (up to **9 KB / 9 UDP packets in a single set**), pushing steady-state bandwidth to ~42 KB/s against the 48 KB/s cap, clipping `Partial` updates to 4 cars when looks ride on them, and holding back new cars for up to `LOOK_WAIT_MS = 1500 ms`.
   - `COOP_VEH_INFLIGHT` spawns only 1 car at a time and **is never cleared if `PENDING_SPAWN` or `PENDING_VEH_DROP` times out**, freezing all traffic car spawns for **10 seconds**.
   - **Bonus bug found in the log (lines 1660–1667):** when the overlay thread briefly holds `COOP_RUNTIME`, `tick_network_and_peers` (`src/coop.rs:2264`) returns `CoopTickActions::default()` (`follower = false`), which for one tick **restores population caps to 1.00**, un-fades all fading traffic back to solid, and wipes peer/car side state.

5. **Solved: the odd `"get_ped_health_comp or health_comp_set_health missing from rvas.json"` line (log line 376).**
   - Both keys **are** present and loaded from `rvas.json` (lines 926–927: `0x01a596c0` and `0x0186a850`).
   - `apply_traffic_hit` (`src/hook.rs:34009–34011`) calls `set_ped_health_value` (`src/hook.rs:3009–3025`) when player #2 kills person `#1958` (line 375). `set_ped_health_value` returns `false` not only when an RVA key is `0`, but **also when `get_ped_health_comp(ped, 1)` returns null (`hc <= 0x10000`) for that individual ped**. The caller assumes *any* `false` return means the keys are missing from `rvas.json` and logs the misleading once-per-session error. (The same false-error check also exists on `hit::DAMAGED` when `cur <= 0.0`, in `step_coop_traffic:35080`, and in `apply_life_event:34926`.)

---

## 1. Session Evidence (`GotTwoApples.log` & Installed Configs)

### 1.1 Active configuration during the session
- **Client (`<LarpCity folder>\bin\GotTwoApples\GotTwoApples.ini`)**:
  - `keep_spawned_vehicles = false` (line 15) — spawning a new trainer car deletes the previous one in `cheat_vehicle_handle`.
  - `share_traffic = true` (line 147), `traffic_copy_pop = 0` (line 148 — **leaves copies at pop type 5!**), `traffic_skip_pop = 8` (line 149).
  - `traffic_radius = 320`, `traffic_show_cars = 260`, `traffic_show_peds = 150`, `traffic_cars = 32`, `traffic_peds = 24`, `traffic_hz = 10`, `traffic_update_hz = 20`, `traffic_grace_ms = 1500`, `traffic_hits = true`, `traffic_fade_ms = 1000`.
- **Server (`<LarpCity folder>\bin\GotTwoApples\gottwoapples-server.ini`)**:
  - Dedicated server on `127.0.0.1:8001` (`port = 8001`, no `[traffic]` section → 100% defaults from `server/src/config.rs:90–94`: `traffic_cars = 32`, `traffic_peds = 24`, `traffic_hz = 10`, `traffic_update_hz = 20`, `traffic_kbps = 48`).
- **RVAs (`<LarpCity folder>\bin\GotTwoApples\rvas.json`)**: `869` keys loaded (log line 4), including `get_ped_health_comp` (line 926), `health_comp_set_health` (line 927), `veh_density_set_random_this_frame`, `veh_density_set_parked_this_frame`, `veh_density_cap_random_set`, `veh_density_cap_parked_set`, `ped_density_set_this_frame`, `max_ambient_ped_density_set`, `ped_delete_record`, `veh_delete_record`, `dispatch_unit_table`.
- **Network quality**: 0% packet loss and `0–11 ms` ping throughout the entire session (Tide hosted `gottwoapples-server` locally on `127.0.0.1:8001`).

### 1.2 Role timeline (~19 minutes real time, 38 × 30 s heartbeats)
Contrary to the assumption that Tide was owner most of the time, the log shows an almost **50/50 split** between Owner (~10.0 min) and Follower (~10.5 min), with **8 Solo transitions** (from hospital respawns, splitting >120 m, and Andy reconnecting as `#3`):

| Log lines | Role | Approx. real duration | Notable events |
|---|---|---:|---|
| 14–15 | Solo | <5 s | Joined server as `#1`; Andy (`#2`) arrives |
| 16–448 | **Owner** (`#2` follows) | ~5.5 min | First scan hits 64-car / 48-ped cap (line 29); co-op car copies `#1005`/`#206` culled by game at 52/106/161 m (269, 281, 285); false `rvas.json` error on `#1958` (375–376); Tide dies & respawns at hospital (431–444) |
| 449–452 | Solo | ~5 s | Split >120 m after hospital respawn |
| 453–554 | **Owner** (`#2` follows) | ~2.0 min | Andy dies & respawns >400 m away (549–556) |
| 555–562 | Solo | ~5 s | Andy jumps 414.5 m back (564) |
| 563–704 | **Owner** (`#2` follows) | ~1.5 min | Heavy combat & police dispatch both ways |
| 705–710 | Solo | ~5 s | Split >120 m |
| 711–933 | **Follower** of `#2` | ~1.5 min | Initial 140-entity fade sweep (743); steady removals of 6–10 cars / 5 s; Tide spawns trainer cars `#2988`, `#3027` |
| 934–951 | Solo | ~10 s | Adopted 44 copies (934–935), then immediately destroyed them on re-following (952) |
| 952–1470 | **Follower** of `#2` | ~5.5 min | First list `0 cars, 0 people` (953); 110-entity sweep (956); continuous 10–46 local fades / 10 s; `#1182` copy culled at 120 m & 158 m (1149, 1322); 34 listed / 23 spawned gap (1280) |
| 1471–1482 | Solo | ~15 s | Adopted 54 copies; Andy disconnects (`#2`) and rejoins (`#3`) |
| 1483–1578 | **Owner** (`#3` follows) | ~1.0 min | 15 dispatch units shown from `#3` |
| 1579–1602 | Solo | ~15 s | Split >120 m |
| 1603–1899 | **Follower** of `#3` | ~2.0 min | 114-entity sweep (1633); **`COOP_RUNTIME.try_lock()` tick drop bounces caps 0 → 1.0 → 0 (1660–1667)**; `not asked: 6 gone` (1623) |
| 1900–1933 | Solo | ~20 s | Adopted 47 copies (1900–1901) |
| 1934–2154 | **Follower** of `#3` | ~1.5 min | First list `0 cars, 0 people` (1935); on-foot stretch (2010–2103): **45 cars + 54 people removed vs only 13 local fades** |

### 1.3 Concrete numbers from the log

| Metric | Observed in `GotTwoApples.log` | What it proves |
|---|---|---|
| First owner scan within 320 m (line 29) | **`64 cars, 48 people`** (`cars [5: 59, 7: 5]`, `people [3: 23, 5: 23, 7: 2]`, delete ring `700`) | Immediately saturates `MAX_CARS_SET = 64` (2× the `32` sharing cap), and **92.2% of ambient cars are pop type `5`** (`POPTYPE_RANDOM_WANDER`) |
| Owner active key pool (16 stats lines) | **`68–102 keys`** (avg `84.5`), **`9.2–16.3 sends/s`** (median `14.3`) | Continuously tracking ~50–64 cars + ~25–48 peds competing for 32/24 slots |
| Server ID burn rate (`#206` → `#5189`) | **`~5,189` IDs in ~19 min (`~4.5 new IDs/s`)**; first 90 s `#206` → `#1005` (`~8.9 IDs/s`) | Massive ID churn through `take_report` deleting & reallocating server IDs |
| Follower listed vs spawned gap (16 stats lines) | Cars: `32–42 listed`, **`23–40 spawned`** (gaps of **10–11 unspawned** at lines 933, 1280; avg gap `3.8`). Peds: `24–35 listed`, `23–30 spawned` | Copies constantly waiting in `RESPAWN_AFTER_MS` (2 s), `LOOK_WAIT_MS` (1.5 s), or the 1-at-a-time spawn queue |
| Follower packet rates (16 stats lines) | **`25.1–28.2 lists/s`** (avg `26.6`), **`4.3–6.6 updates/s`** (avg `5.6`) → **`20.0–22.1 set-parts/s`** (avg `21.0`) | ~8–9 sets/s averaging `2.3–2.6` parts/set (looks spilling sets past 2 packets); dispatch adds another `~7.8–7.9 sets/s` each way (`6,408` sent, `6,154` received) |
| Steady-state follower copy destruction (on-foot stretch, lines 2010–2103, ~45 s) | `removals`: **`45 cars, 54 people` (99 total)** vs `following`: only **`13` local fades removed** (`3+6+2+2` across lines 2018, 2041, 2072, 2102) | **~86 traffic/dispatch copies (~35–45 car copies, ~1 car/s!) destroyed by `drop_left`** even while on foot in one area |
| Steady-state follower local-traffic leakage (excluding first 20 s after role switch) | **`2–57` own entities started fading every 10 s** (typically `10–29` / 10 s; **>750 local entities** across ~10 min of following) | Holding caps at 0 does **not** stop the follower's game from spawning new local cars & peds, which pop in and fade out over 1 s |
| Game-side culling of pop-type-5 copies | Co-op cars culled with no trainer spawn: `#1005` at **52 m (16.0 s old)** & **106 m (5.0 s old, 2 in a row)**; `#206` at **161 m (63.7 s old)**; `#1182` at **120 m (71.3 s old)** & **158 m (102.1 s old)** | Proves `spawn_cheat_vehicle` copies (pop type 5, detached from `cheat_vehicle_handle`) are deleted by GTA VI's culler as close as 52 m and as fast as 5 s |
| Entities already deleted by game before removal queue | **`not asked: N gone`** × 9 windows (**14 entities**, incl. `6 gone` at line 1623) + `1 being removed by the game` (740) + `2 already queued` (447) | Confirms game-side culling is racing with our removal queue |
| `COOP_RUNTIME.try_lock()` tick drop | Lines **1660–1667**: `Population: your own cars/people back (caps 1.00)` → `copies can be shot` → `your own cars/people held at 0` | Single contended tick momentarily drops follower state, restores caps to `1.00`, unfades fading entities, and resets peer/car side state |

---

## 2. Complete Taxonomy: Every Way a Shared Car Can Pop In & Out While Standing Still

| # | Mechanism | Primary Code Paths | Seen in `GotTwoApples.log`? | Severity while standing still |
|---|---|---|---|---|
| **M1** | Stateless top-32 cap reshuffling + **server `take_report` immediate ID erasure breaking `grace_ms`** + **`upsert_in` cap-before-retain bug** | `src/coop/traffic.rs:1978–2007`, `1354–1405`; `server/src/traffic.rs:383–492`; `server/src/lib.rs:784–789` | **YES (Primary)** — ~4.5 IDs/s, ~1 car copy destroyed/s while on foot | **Critical** |
| **M2** | **Game engine culling pop-type-5 car copies** (`traffic_copy_pop = 0`, detached from `cheat_vehicle_handle`) + silent 2 s `RESPAWN_AFTER_MS` respawn | `src/hook.rs:33952–33966`, `32724–32733`, `4982–5003`, `35020–35026`; `src/coop/traffic.rs:1686–1701` | **YES (Primary)** — co-op copies culled at 52–161 m (5 s old); 10–11 unspawned traffic gap; 14 `not asked: gone` | **Critical** |
| **M3** | **Follower's own local traffic leaking past `caps = 0`**, then fading out over 1 s and vanishing | `src/hook.rs:35182–35288`, `33700–33859`, `33640–33690` | **YES (Primary on Follower)** — 10–30 own entities/10 s (>750 total) continuously popping in & fading out | **High** |
| **M4** | **201-byte `TrafficLook` sent on ALL 32 cars every 2 s** (lockstep 9-pkt / 9 KB spikes), `LOOK_WAIT_MS = 1500 ms` spawn hold, `Partial` 4-car clip, Part-vs-Partial seq race | `src/hook.rs:33238–33255`; `src/coop/traffic.rs:1601`, `1874–1906`; `server/src/traffic.rs:282–294`; `server/src/lib.rs:765–780`, `1050–1085`, `1149` | **YES (Amplifier)** — 24 parts on cars (177, 242), 2.3–2.6 parts/set, 4.3–6.6 updates/s, only 98 looks marked `done` | **Medium-High** |
| **M5** | **Serial 1-car-at-a-time spawn queue** + un-cleared `COOP_VEH_INFLIGHT` **10 s freeze** on timeout/preemption + 8 s `TRAFFIC_VEH_ASKED` lockout + leaked preload tokens | `src/hook.rs:33926–33948`, `11171–11203`, `11230–11239`, `11308–11355`, `33862–33886` | **Likely amplifier** — contributes to persistent 3–11 unspawned car backlog | **Medium** |
| **M6** | **`COOP_RUNTIME.try_lock()` contention** returns `CoopTickActions::default()`, resetting `TRAFFIC_FOLLOWER`, bouncing caps `0 → 1.0 → 0`, unfading entities | `src/coop.rs:2264–2266`; `src/hook.rs:34970`, `35183`, `35317`, `35553`, `35625` | **YES (Confirmed)** — lines 1660–1667 | **Medium (bursty)** |
| **M7** | **Owner's own game ambient churn** (frustum/pool despawn & respawn around camera, wreck pressure) | Native game population manager; `src/hook.rs:33477–33592` | **YES** — 60+ explosions, heavy combat, 68–102 owner keys | **Medium (unavoidable baseline)** |
| **M8** | **Police/dispatch exclusion flipping & `expire_dispatch` 2 s zero-grace wipe** | `src/hook.rs:33228–33235`, `33505`; `src/coop/traffic.rs:1324–1345`, `2054–2100` | **YES (When wanted)** — `expire_dispatch` fired at lines 460, 559, 1463 | **Medium (wanted only)** |
| **M9** | **Role transitions (`Solo ↔ Owner ↔ Follower`)**: `on_role(Follower)` destroys all adopted copies at once; first list `0 cars, 0 people` | `src/coop/traffic.rs:1132–1183`; `server/src/traffic.rs:131–202` | **YES (On respawn/split)** — 8 transitions (934→953, 1900→1935); **not** flapping while still (`80 m / 120 m` hysteresis works) | **Low when still / High on respawn** |
| **M10** | **Out-of-order set parts** (`SetAssembler`) | `crates/gottwoapples-coop-proto/src/traffic.rs:940–989`; `src/coop/traffic.rs:1247–1263` | **Not seen** (0% loss, 0–11 ms ping); follower `SetAssembler` safely skips `keep_cars` on incomplete sets | **Low (safe on follower)** |
| **M11** | **Server per-receiver gating (`lists_for`) & follower `show_cars_m = 260 m`** | `server/src/traffic.rs:525–550`; `src/coop/traffic.rs:1590–1612` | **Not active** (`owner cap == server cap == 32`; `show_cars_m` only gates spawn, never despawns) | **None at default caps** |
| **M12** | **Follower `sweep_own_traffic` hitting copies** | `src/hook.rs:33734–33742`, `32974–33008` | **Prevented** for bound copies (`t.copies` + `session_entities` + `cheat_vehicle_handle`); only hits unbound cars after `PENDING_VEH_DROP` preemption/timeout or orphaned `c.driver` after `entity_gone` | **Low (edge cases only)** |

### Detailed traces of the top mechanisms

#### M1. Stateless cap-32 reshuffling + server ID erasure + cap-before-retain bug (Simulation 1)
Follow a stationary parked car **Car X** sitting 95 m from two stationary players on a busy block with 64 cars in 320 m:
1. `scan_own_traffic` (`src/hook.rs:33502`) calls `group_candidates(..., limit = MAX_CARS_SET = 64)`. Car X is at rank #31.
2. `TrafficBook::build_report` (`src/coop/traffic.rs:1978–1980`) calls stateless `nearest_first(&mut seen, |c| c.pos, points, 32)`. Car X is included under owner key `k = 42`; server assigns `server_id = 500`.
3. Moving ambient traffic drives down a road 40 m away. Two moving cars enter closer than 95 m → Car X drops to rank #33 (still inside the owner's 64-car scan, so the owner keeps `(Car X, k = 42)` in `self.keys`).
4. **Server wipes `server_id = 500` immediately (`server/src/traffic.rs:391–394`):**
   ```rust
   let kept = self.upsert(owner, cars, peds, now, alloc);
   let has_peds = peds.is_some();
   self.ents.retain(|e| e.owner != owner || e.dispatched || kept.contains(&e.id) || (!e.body.is_car() && !has_peds));
   ```
   Because `k = 42` was not in that one 32-car set, `self.ents` deletes `(owner, key = 42, id = 500)` immediately.
5. **And notice the cap-before-retain bug in those same 4 lines (`server/src/traffic.rs:438–465`):** `upsert_in` counts `have[1]` *before* `retain` deletes the departed car! When the owner already holds 32 cars (`have[1] == 32`), `if have[1] >= caps.0 { continue; }` **drops the incoming moving car on that whole set cycle** (and `on_traffic_report` at `server/src/lib.rs:785` already hit the same cap on every `Part`!). Then `retain` removes Car X, leaving `self.ents` with 31 cars until the next set 100 ms later.
6. Follower's `keep_cars` (`src/coop/traffic.rs:1354–1365`) moves `id = 500` into `self.leaving` for `1500 ms` (`grace_ms`). Note also that `draws()` (`src/coop/traffic.rs:1470`) **stops driving cars in `self.leaving`** — `id = 500` stops receiving updates immediately.
7. Two seconds (or even **200 ms**) later, the moving car passes by and Car X climbs back to rank #32. The owner reports Car X with its same owner key `k = 42`.
8. Server's `upsert_in` searches `self.ents` for `(owner, key = 42)` — **not found** — and allocates a **brand-new `server_id = 501`**.
9. Follower receives `id = 501`. `upsert_cars` (`src/coop/traffic.rs:1399`) checks `self.leaving` for `c.id == 501 && c.model == n.model` — **no match** against `id = 500`!
   - **`traffic_grace_ms` (`docs/research/traffic/NOTES.md` R2.1: *"cars at the edge of the caps no longer blink"*) is completely defeated.**
   - If Car X returned in <1.5 s, the follower spawns `id = 501` **on top of `id = 500`** (duplicate overlap), then destroys `id = 500` at 1.5 s. If Car X returned after >1.5 s (or stalled behind `LOOK_WAIT_MS = 1500 ms`), `id = 500` pops out and `id = 501` pops back in!

**Simulation 1 (60 s, 10 Hz, two 100%-stationary players 25 m apart, 64 cars in 320 m = 36 parked + 28 moving on 4 nearby roads, zero game culling):**

| Configuration | Churn server IDs (60 s) | Cap-before-retain drops | Follower destroys (total / ≤150 m / parked) | Grace rescues | Parked-car pop-out→in blinks | Duplicate overlaps (events / ticks) |
|---|---:|---:|---:|---:|---:|---:|
| **A. Current** (`cap=32`, stateless, immediate server retain, cap-before-retain bug, `grace=1.5 s`) | **73** (1.22/s) | **73** | **71 / 71 / 31** | **0** | **15** | **12** (117 ticks) |
| **B. Fix retain order + 6 s server ID grace only** (`cap=32`, `grace=1.5 s`) | 58 (0.97/s) | **0** | 59 / 59 / 19 | **14** | 11 | **0** |
| **C. Sticky membership** (`keep ≤ 140 m`, `hyst = 35 m`, `dwell = 6 s`) + 6 s server ID grace + 4 s follower grace (`cap=32`) | 47 (0.78/s) | **0** | 44 / **22** / **7** | 0* | **3** | **0** |
| **D. Same sticky + `cap = 48`** | 54 (0.90/s) | **0** | 49 / **0** / 12 | 0* | 6 | **0** |

*\*In C and D, sticky membership itself prevented short dips, so cars only left once they were genuinely far out (0 destroys within 150 m at `cap=48`!).*

#### M2. Game-side culling of pop-type-5 copies + silent respawn
- `spawn_cheat_vehicle` (`0x3011D30`) sets `params+0x638 = 5` (`POPTYPE_RANDOM_WANDER`, `docs/research/traffic/NOTES.md:159`, `docs/research/police/NOTES.md:102–103`).
- `GotTwoApples.log` line 29 confirms **59/64 ordinary ambient cars in GTA VI have internal pop type `5`** (the other 5 have `7`).
- Every traffic car copy (`apply_traffic_car_spawned`, `src/hook.rs:33952–33966`) and co-op car copy (`apply_coop_car_spawned`, `src/hook.rs:4963–4974`):
  1. Calls `give_back_cheat_slot`, detaching it from `cheat_vehicle_handle` (as `src/hook.rs:4977–4979` warns: *"a car let go of from that slot is one the game cleans up once you are away from it"*).
  2. Calls `write_copy_pop` (traffic copies only — co-op cars don't even call it!), which is a **no-op** when `traffic_copy_pop = 0` (`src/hook.rs:32726`).
  3. By contrast, ped copies (`spawn_coop_peer_ped`, `src/hook.rs:32602–32606`) explicitly call `ped_set_mission_owner(new_ped, 6)`. Car copies get **zero** mission-entity protection.
- On a follower, `step_population_hold` sets ambient vehicle caps to `0.0`. The game's population culler therefore sees 30–40 pop-type-5 "ambient" cars when its target budget is `0` and actively deletes them (even within 52–120 m, as proven by the co-op car vanish logs at lines 269, 281, 285, 1149, 1322).
- When a traffic car copy is culled, `step_coop_traffic` (`src/hook.rs:35020–35022`) silently calls `traffic_entity_gone(c.entity)` with **no log message**. `TrafficBook::entity_gone` (`src/coop/traffic.rs:1691–1697`) sets `c.entity = 0; c.driver = 0; c.respawn_at_ms = now + 2000.0`:
  - **Bug 1:** Completely invisible in logs — impossible to distinguish from owner-side removal without instrumentation.
  - **Bug 2:** Zeroes `c.driver = 0` without queueing the old driver ped for destruction; if the game deleted only the car, the orphaned driver ped is immediately swept/faded.
  - **Visual result:** Car vanishes, stays gone for `2.0 s` + serial spawn queue wait (+ `LOOK_WAIT_MS` if it was a new ID), then pops right back in!

#### M3. Follower's own local traffic leaking past population hold at 0
- `step_population_hold` (`src/hook.rs:35216–35286`) calls only:
  - Vehicles: `veh_density_cap_random_set(0)`, `veh_density_cap_parked_set(0)`, `veh_density_set_random_this_frame(0)`, `veh_density_set_parked_this_frame(0)`.
  - Peds: `max_ambient_ped_density_set(0)`, `ped_density_set_this_frame(0)`.
- Missing from `step_population_hold` (all RVAs already catalogued in `docs/research/traffic/NOTES.md` §2.2–2.3):
  - `VEHICLE::_SET_VEHICLE_DENSITY_MULTIPLIER_ON_ROADS_THIS_FRAME` (`0x04A9E390` → `0x0A4A7D18`),
  - `VEHICLE::SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME` (`0x04A9E360`),
  - `VEHICLE::SET_VEHICLE_POPULATION_BUDGET` (`0x03CDC750`),
  - `PED::_SET_WANDERING_PED_DENSITY_MULTIPLIER_THIS_FRAME` (`0x04BDF080`), plus scenario ped density and the `vmaxss` floor override on `max_ambient_ped_density` (`0x000405eb`).
- In addition, `docs/research/traffic/NOTES.md:670` warns that per-frame density values are reset every frame by `0x0095C700` / `0x0062F310`; if the trainer tick runs before that reset, per-frame zeros are wiped.
- Result in `GotTwoApples.log`: **10–30 local entities every 10 s** continuously spawn in the follower's world, appear solid for up to `500 ms` (`SWEEP_EVERY`), fade out over `1000 ms` (`FadeBook`), and are destroyed — visibly popping in and fading out even while standing still.

#### M4. All-car 201-byte `TrafficLook` bloat, `LOOK_WAIT_MS`, `Partial` clipping & Part-vs-Partial seq race (Simulation 2)
- `car_police_fields` (`src/hook.rs:33238–33255`) reads `TrafficLook` for **every car** (not just police). Live cars in GTA VI routinely have 24–30 mod parts (log lines 57, 160, 177, 233, 242: `24 parts (more not sent)` / `parts 30`), so every look is **201 bytes** (`9 + 24 × 8`), inflating a car record from **47 B → 253 B** (5.4× larger!).
- Both the owner (`look_due`, `src/coop/traffic.rs:1874`) and server (`LookLedger::gate`, `server/src/traffic.rs:282`) resend every car's look every **`LOOK_EVERY_MS = 2000 ms`**. Worse, when a follower joins, `LookLedger` is empty so all 32 cars receive looks on Set #0 and expire in **lockstep every 2.0 s** — an **8,999-byte / 9-packet thundering herd**!
- **Three concrete side effects:**
  1. **Bandwidth & packet-loss sensitivity:** Traffic + updates + active dispatch (`pass_dispatch_on` shares the exact same `ft.bytes` 48 KB/s bucket at `server/src/lib.rs:1149`) hits **42.2 KB/s** steady state (88% of `48 KB/s`) *before* churn `LOOK_FIRST_SETS = 3` bursts or a 3rd player's dispatch. A 9-packet set has `(1 - 0.95^9) = 37%` failure probability at 5% UDP loss vs `9.8%` for a 2-packet set.
  2. **`Partial` updates clipped to 4 cars:** `pass_traffic_on` (`server/src/lib.rs:1059–1060`) runs `looks_for` on `Partial` updates and keeps only packet 0 of `split_set` (`1182 / 253 = 4` cars!).
  3. **`LOOK_WAIT_MS = 1500 ms` spawn freeze (`src/coop/traffic.rs:1601`):** Because *every* ambient car gets `tflag::HAS_LOOK`, any new or re-ID'd car that first arrives without its look payload is **blocked from spawning for 1.5 seconds**.
  4. **Server Part-vs-Partial seq race (`server/src/lib.rs:765–780`):** A `Partial` update (`seq = N+1`, sent 45 ms after a multi-part set `seq = N`) sets `pt.report_seq = Some(N+1)`. If the final part of `seq = N` arrives after `seq = N+1` (just 45 ms of jitter), `!newer && pt.report_seq != Some(t.seq)` **drops that part and aborts set `N`**.

**Simulation 2 (60 s, 32 cars + 24 peds + 16 near updates + 8 dispatch cars & 10 dispatch peds, synchronized follower start):**

| Config | Avg BW | Peak set size | Avg set-parts/s | Updates/s |
|---|---:|---:|---:|---:|
| **1. Current** (all-car 24-part looks every 2 s, 48 KB/s) | 42.2 KB/s | **8,999 B (9 pkts)** | 23.5 | 10.0* |
| **2. Police-only looks (2 s, none in updates), 48 KB/s** | 39.1 KB/s | **2,721 B (3 pkts)** | 20.5 | 10.0 |
| **3. All-car looks every 15 s (none in updates), 64 KB/s** | 38.6 KB/s | 8,999 B (1st set only) | 20.5 | 10.0 |
| **4. `cap = 48` cars + police-only looks (2 s, none in updates), 72 KB/s** | 48.7 KB/s | **3,473 B (3 pkts)** | 30.0 | 10.0 |

*\*In `GotTwoApples.log`, follower `updates/s` was `4.3–6.6/s` mainly because the owner sent `14.0–16.3 sends/s` total (~8–9 sets/s + ~5–6 non-empty updates/s at the game's frame pacing), plus brief budget drops during look spikes.*

#### M5. Serial vehicle spawn queue & un-cleared `COOP_VEH_INFLIGHT` 10 s freeze
- `request_traffic_car` (`src/hook.rs:33926–33948`) shares a single global `COOP_VEH_INFLIGHT` lock with co-op cars (1 vehicle streaming/spawning at a time) and adds `want.id` to `TRAFFIC_VEH_ASKED` for **8 seconds**.
- If a model fails to load (`step_pending_vehicle_spawn` at `src/hook.rs:11319–11323`, 240 ticks) or `step_pending_veh_drop` times out (`src/hook.rs:11200–11202`, 120 ticks) or a manual vehicle spawn calls `start_vehicle_spawn_ex` and overwrites `PENDING_SPAWN` / `PENDING_VEH_DROP` (`src/hook.rs:11230–11239`), **neither `COOP_VEH_INFLIGHT` nor `COOP_SLOT_BEFORE` is cleared/restored**:
  - **All traffic car spawning freezes for the full 10 seconds** (`inflight.elapsed() < 10 s`).
  - Any already-spawned unbound car left behind is immediately faded/swept by `sweep_own_traffic`.
- Minor streaming leak: `traffic_model_ready` (`src/hook.rs:33879–33882`) calls `request_model_by_id(&mut token, mid)` into a stack-local `u32` and **never calls `release_str_request`**, pinning preloaded models in streaming memory for the rest of the session.

#### M6. `COOP_RUNTIME.try_lock()` tick drop (proven at log lines 1660–1667)
- `tick_network_and_peers` (`src/coop.rs:2264–2266`):
  ```rust
  let Ok(mut rt) = COOP_RUNTIME.try_lock() else {
      return out; // CoopTickActions::default(): follower=false, damageable=false, peers=[], cars=[]
  };
  ```
- Whenever the UI/render thread holds `COOP_RUNTIME` at the moment the main game tick runs, `step_coop_main_tick` executes on an empty `CoopTickActions::default()`:
  - `TRAFFIC_FOLLOWER` flips to `false` → `step_population_hold` **restores population caps to `1.00`** (`Population: your own cars back`, line 1660; `your own people back`, line 1661) and `fade_frame` **un-fades all fading local traffic back to solid alpha 255**.
  - `COOP_PEER_SIDE` and `COOP_CAR_SIDE` are wiped, forcing peers to re-equip weapons and re-dress (lines 1664–1665) and releasing active co-op car inputs.
  - On the next tick, `TRAFFIC_FOLLOWER` flips back to `true`, logging `copies can be shot` (line 1663) and re-engaging the hold (lines 1666–1667).

---

## 3. Owner Side vs Follower Side Pop-In

Why did the player notice pop-in across the session (which was ~50% Owner and ~50% Follower)?

### What happens on the **OWNER** side
1. **Native GTA VI ambient pop-in (baseline):** Even standing completely still, GTA VI's own ambient vehicle manager culls and spawns cars around the camera frustum and under vehicle-pool pressure (this session had **60+ car explosions** and up to **17 active dispatched police units**, saturating the vehicle pool with wrecks).
2. **Game culling of co-op car copies & other players' dispatched police car copies:** Being Traffic Owner only means *ambient* traffic is native. The owner **still spawns copies** via `spawn_cheat_vehicle` (pop type `5`, detached from `cheat_vehicle_handle`) for:
   - **Other players' co-op cars** — directly logged while Tide was Owner at lines **269** (`#1005`, 52 m, 16 s old), **281** (`#206`, 161 m, 63.7 s old), and **285** (`#1005`, 106 m, 5.0 s old, 2 in a row)!
   - **Other players' dispatched police cars** (`on_dispatch` → `request_traffic_car`, up to **9–15 dispatch units shown** while Tide was Owner at lines 611, 657, 1528) — which suffer the exact same pop-type-5 culling, `expire_dispatch` 2 s zero-grace wipes (lines 460, 559), and 90 s `DISPATCH_CARS` key-loss flips.
3. **Trainer `keep_spawned_vehicles = false` (`GotTwoApples.ini:15`):** Each time Tide spawned a new trainer vehicle, the game immediately deleted Tide's previous vehicle 4–10 m away (lines 153, 227, 860), and co-op then respawned it 2 s later as a copy (if owned by `#2`), making it visibly pop out and pop back in right next to the player.

### What happens on the **FOLLOWER** side (far worse)
The follower inherits **100% of the owner's ambient pop-in**, and then stacks all four co-op pop-in multipliers on top:
1. **M1:** Passing cars evicting parked/slower cars past rank #32 → server deletes `server_id` → follower `grace_ms` fails → ~1 car copy destroyed and respawned every second even while standing still.
2. **M2:** Follower's own game culling pop-type-5 copies aggressively under `caps = 0` → silent 2 s vanish & respawn.
3. **M3:** Follower's own local traffic leaking past `caps = 0` (10–30 entities / 10 s) → appearing solid for 0.5 s, fading out over 1 s, and vanishing.
4. **M4 + M5 + M6:** 1.5 s `LOOK_WAIT_MS` spawn stalls, 9-packet synchronized look spikes, 10 s `COOP_VEH_INFLIGHT` freezes on spawn timeout, and `try_lock` cap-bounce glitches (lines 1660–1667).

---

## 4. Solved Mystery: `"get_ped_health_comp or health_comp_set_health missing from rvas.json"`

**Observed in `GotTwoApples.log`:**
```
375: [GotTwoApples] Co-op: traffic: player #2 killed your person #1958: done here too
376: [GotTwoApples] Co-op: traffic: get_ped_health_comp or health_comp_set_health missing from rvas.json: people cannot be hurt or killed by hits
...
395: [GotTwoApples] Co-op: traffic: player #2 killed your person #1958: done here too
```

**Why this is a false positive (both keys ARE loaded):**
- Installed `<LarpCity folder>\bin\GotTwoApples\rvas.json` has both keys:
  - Line 926: `"get_ped_health_comp": "0x01a596c0"`
  - Line 927: `"health_comp_set_health": "0x0186a850"`
- `RvaTable::load` (`src/trainer.rs:2921–2922`) parses both keys into `fn_get_ped_health_comp` and `fn_health_comp_set_health`, and the log proves `get_ped_health_comp` worked throughout the session (lines 9, 431 `health Some((0.0, 100.0))`, 444 `health Some((100.0, 100.0))`).

**Exact code path that fired:**
1. At line 375, `TrafficBook::on_hits` logged `"player #2 killed your person #1958: done here too"` and emitted a `HitOrder { car: false, kind: hit::KILLED, entity }`.
2. `apply_traffic_hit` (`src/hook.rs:34008–34011`) ran:
   ```rust
   (false, hit::KILLED) => {
       if !set_ped_health_value(base, rvas, o.entity, 0.0) {
           traffic_missing_once(2, "get_ped_health_comp or health_comp_set_health missing from rvas.json: people cannot be hurt or killed by hits");
       }
   }
   ```
3. Inside `set_ped_health_value` (`src/hook.rs:3009–3025`):
   ```rust
   if ped <= 0x10000 || !hp.is_finite() || rvas.fn_get_ped_health_comp == 0 || rvas.fn_health_comp_set_health == 0 {
       return false;
   }
   let hc = get_hc(ped, 1);
   if hc <= 0x10000 {
       return false; // <-- RETURNS FALSE EVEN WHEN BOTH RVA KEYS ARE VALID!
   }
   ```
4. For ped `#1958`, `is_entity_live_in_pool` passed, so `get_ped_health_comp(ped, 1)` was called — and returned null (`<= 0x10000`) for that specific ped (e.g., an ambient ped mid-teardown or lacking an allocatable `CHealthComponent`). That made `set_ped_health_value` return `false`, which `apply_traffic_hit` misreported as missing `rvas.json` keys! Because `#1958` wasn't killed on attempt 1, Andy's follower confirmation timer (`CONFIRM = 5 s`) later reset `#1958` and Andy killed `#1958` again at line 395 (`traffic_missing_once` only logs once).
5. **Same false-positive bug exists in three sibling call sites:**
   - `apply_traffic_hit` `(false, hit::DAMAGED)` (`src/hook.rs:34013–34020`): `apply_ped_health_damage` (`src/hook.rs:5203–5233`) returns `None` when `hc <= 0x10000`, `dmg <= 0.0`, OR `cur <= 0.0` (already dead), yet logs `"missing from rvas.json"`.
   - `step_coop_traffic` (`src/hook.rs:35080–35082`): same `!set_ped_health_value(...)` check.
   - `apply_life_event` (`src/hook.rs:34925–34928`): same `!set_ped_health_value(...)` check.

**Fix:** Guard `traffic_missing_once(2, ...)` explicitly with `if rvas.fn_get_ped_health_comp == 0 || rvas.fn_health_comp_set_health == 0`, and log a distinct diagnostic if `hc <= 0x10000` when the RVAs are present.

---

## 5. Concrete Fixes Ranked by Value / Effort

| Rank | Fix | Impact on Standing-Still Pop-In | Effort | Files Touched |
|---:|---|---|---|---|
| **1** | **Server-side entity ID grace + fix `take_report` cap-before-retain bug** | Eliminates 100% of duplicate overlaps, 100% of 1-cycle replacement drops, and restores `traffic_grace_ms` from 0% → working | **Low** | `server/src/traffic.rs`, `server/src/lib.rs` |
| **2** | **Owner-side sticky membership + distance hysteresis** (with optional parked stability & `traffic_grace_ms = 4000`) | Cuts destroys within 150 m by **69%** at `cap=32` (and **100%** at `cap=48`); cuts parked-car blinks by **80%** | **Low–Med** | `src/coop/traffic.rs`, `src/config.rs`, `crates/gottwoapples-coop-proto/src/traffic.rs` |
| **3** | **Protect car copies from game culling (`traffic_copy_pop = 6` after T2 verify + co-op cars too) & log `traffic_entity_gone` + fix driver orphan** | Eliminates silent game-engine culling of copies under follower `caps = 0` and on owner | **Low** | `src/hook.rs`, `src/config.rs`, `src/coop/traffic.rs`, `src/coop.rs` |
| **4** | **Fix `COOP_RUNTIME.try_lock()` tick drop (`Option<CoopTickActions>`)** | Eliminates momentary `caps 0 → 1.0 → 0` bounces, un-fading flashes, and peer/car state resets | **Low** | `src/coop.rs`, `src/hook.rs` |
| **5** | **Stop sending 201-byte `TrafficLook` every 2 s on all non-police cars + no looks in `Partial` updates + fix `on_traffic_report` Part-vs-Partial seq race** | Cuts peak set size **9 KB (9 pkts) → 2.7 KB (3 pkts)**, removes 1.5 s `LOOK_WAIT_MS` stalls on ordinary cars, enables raising `traffic_cars` to 40–48 | **Low–Med** | `src/hook.rs`, `src/coop/traffic.rs`, `server/src/traffic.rs`, `server/src/lib.rs`, `server/src/config.rs` |
| **6** | **Close follower population-suppression leaks** (add on-roads density, vehicle budget, wandering ped density) | Stops the continuous 10–30/10 s local traffic pop-in & 1 s fade-out stream on followers | **Medium** | `src/hook.rs`, `src/trainer.rs`, `config/rvas.json`, `config/rvas.example.json` |
| **7** | **Fix `COOP_VEH_INFLIGHT` 10 s timeout/preemption freeze & `traffic_model_ready` `strRequest` token leak** | Prevents 10 s stalls in traffic car spawning and streaming memory ref leaks | **Low** | `src/hook.rs` |
| **8** | **Fix `set_ped_health_value` false RVA missing log + preserve adopted copies briefly on Solo→Follower bounce** | Eliminates false error message & softens brief >120 m bounces | **Low** | `src/hook.rs`, `src/coop/traffic.rs` |
| **9** | **Add targeted pop-in diagnostic counters/logs** | Pinpoints any remaining vanish to exact source (game cull vs eviction vs budget vs spawn stall) | **Low** | `src/coop/traffic.rs`, `src/hook.rs`, `server/src/traffic.rs`, `server/src/lib.rs` |

---

### Detailed implementation specs

#### Fix 1 — Server-side entity ID grace + fix `take_report` cap-before-retain (`server/src/traffic.rs`, `server/src/lib.rs`)
1. **Fix cap-before-retain in `Traffic::take_report` (`server/src/traffic.rs:383–394, 423–492`):**
   - For a complete set (`take_report`), mark existing entries of `(owner, !dispatched)` whose `key` is NOT in `incoming` as **dormant (`missing_since: Some(now)`)** *before* counting `have` and inserting new entries!
   - Count `have` over **active** (`missing_since.is_none()`) entries only, so incoming replacement cars immediately fill vacated slots on the same set cycle instead of being dropped by `have[1] >= caps.0`.
   - In `on_traffic_report` (`server/src/lib.rs:784–789`), when `whole.is_some()`, call **only** `take_report` (do not run `upsert` right before `take_report`), and for intermediate `Part` packets allow `upsert` to update existing entries (or wait for `take_report` to enforce `caps` so part 0 never drops new cars when `have == 32`).
2. **Add server-side ID grace (`SERVER_ID_GRACE = 6 s`, >= client `grace_ms`):**
   - Add `missing_since: Option<Instant>` to `TrafficEnt` (`server/src/traffic.rs:336`).
   - Dormant entries (`missing_since.is_some()`) are **omitted** from `lists_for` and `near_for`, so followers still drop them after `grace_ms`, **but** `upsert_in` still matches them by `(owner, key, is_car)` and reactivates them with their **exact same `server_id`** (clearing `missing_since = None`) if the owner re-reports them within `SERVER_ID_GRACE` (`6 s`)!
   - `Traffic::expire` (`server/src/traffic.rs:513`) removes dormant entries once `now - missing_since > SERVER_ID_GRACE`.
   - Also keep `owner.keys` in `TrafficBook::build_report` (`src/coop/traffic.rs:2001`) for a short grace (e.g., 6 s) if an entity briefly drops out of the 64-car scan (`group_candidates`).

#### Fix 2 — Owner-side sticky membership + distance hysteresis (`src/coop/traffic.rs`, `src/config.rs`)
1. Replace stateless `nearest_first(&mut seen, ..., max_cars)` in `TrafficBook::build_report` (`src/coop/traffic.rs:1978–1980`) with a **sticky selector** (`sticky_select` in `src/coop/traffic.rs`):
   - Track `active_cars: Vec<(u64, Instant)>` (entity pointer + `admitted_at`) on `TrafficBook`.
   - Keep every still-live incumbent in `cars` (within `radius_m`) first.
   - Fill free slots up to `max_cars` with the nearest newcomers.
   - Only evict the farthest incumbent when a newcomer is closer by a hysteresis margin:
     - Outside `sticky_keep_m` (default `140 m`): evict if `newcomer_dist + 35 m < incumbent_dist` and incumbent has dwelled `>= 6 s`.
     - Inside `sticky_keep_m` (`<= 140 m`, i.e., right around the players): evict only if `newcomer_dist + 70 m < incumbent_dist` (e.g., a car driving right next to a player at 25 m can evict a car at 100 m+, never a car at 80 m) and incumbent has dwelled `>= 6 s`.
   - Apply the same sticky hysteresis to `peds` (with `20 m` margin, `4 s` dwell) and to `server::Traffic::lists_for` if `owner_cap > server_cap`.
2. **Tune defaults (`src/config.rs:886, 890`, `src/coop/traffic.rs:186, 191`):**
   - Raise default `traffic_grace_ms` from `1500` → **`4000`** (now that Fix 1 actually makes `grace_ms` match by server ID!).
   - Keep `draws()` smoothly extrapolating/holding copies in `self.leaving` (or at least keep checking `is_entity_live_in_pool` and clamping parked copies in place) instead of abruptly abandoning them during grace.
   - Once Fix 5 reduces look overhead, consider raising default `traffic_cars` from `32` → **`48`** and `server` `traffic_kbps` from `48` → **`72`** (Simulation 1 Mode D shows **0 destroys within 150 m** at `cap = 48`!).

#### Fix 3 — Protect car copies from game culling + fix `entity_gone` (`src/hook.rs`, `src/config.rs`, `src/coop/traffic.rs`, `src/coop.rs`)
1. **Run in-game test T2 (`docs/research/traffic/NOTES.md:780`) to confirm `traffic_copy_pop = 6` (`POPTYPE_MISSION`):**
   - Set `[coop] traffic_copy_pop = 6` in `GotTwoApples.ini` (already supported by `write_copy_pop` at `src/hook.rs:32724`, which writes `(v & 0xF) << 18` into `entity+0xE8` — verified `IS_ENTITY_A_MISSION_ENTITY` is true for internal `6` or `7`).
   - If T2 confirms copies with pop `6` survive 60 s under `caps = 0` without breaking `destroy_entity_checked` or `veh_delete_record`, change default `coop_traffic_copy_pop` in `src/config.rs:881` from `0` → **`6`**.
   - **Also call `write_copy_pop(rvas, veh)` (or write pop `6`) in `apply_coop_car_spawned` (`src/hook.rs:4963–4974`)** so player co-op cars stop vanishing at 52–161 m too!
   - Also check `adopt_traffic_copy` (`src/hook.rs`): when a follower adopts copies on becoming Solo/Owner, restore pop type back to `5` (`POPTYPE_RANDOM_WANDER`) so the game can clean them up normally once the player drives away (currently `ADOPTED_DROP_M = 200 m` handles manual cleanup).
2. **Fix `TrafficBook::entity_gone` (`src/coop/traffic.rs:1686–1701`):**
   - Return `Vec<u64>` of orphaned drivers (`if c.driver != 0`) so `step_coop_traffic` queues them for clean removal instead of dropping them into `sweep_own_traffic`.
   - Increment a `gone_cars` / `gone_peds` counter and log (rate-limited) when a live traffic car copy vanishes from `vehicle_pool` (with distance from player and age in seconds, just like co-op cars!).

#### Fix 4 — Fix `COOP_RUNTIME.try_lock()` tick drop (`src/coop.rs`, `src/hook.rs`)
- Change `tick_network_and_peers` (`src/coop.rs:2258`) to return `Option<CoopTickActions>`: return `None` when `COOP_RUNTIME.try_lock()` fails (while `is_active()` is true).
- In `step_coop_main_tick` (`src/hook.rs:35486`), if `None`, **return early** without calling `step_coop_traffic` or updating `TRAFFIC_FOLLOWER`, `TRAFFIC_DAMAGEABLE`, `COOP_PEER_SIDE`, or `COOP_CAR_SIDE`. `step_traffic_world` then keeps the existing `TRAFFIC_FOLLOWER` hold and `FADES` completely intact for that single frame.

#### Fix 5 — Trim `TrafficLook` wire bloat & fix Part-vs-Partial seq race (`src/hook.rs`, `src/coop/traffic.rs`, `server/src/traffic.rs`, `server/src/lib.rs`)
1. **Do not resend 201-byte looks every 2 s on all 32 ordinary traffic cars:**
   - Option A (recommended default, `[coop] traffic_looks = police` vs `all`): In `car_police_fields` (`src/hook.rs:33240`), read/send `TrafficLook` only when `law == Some(true)` (or `preset != 0` / special variant), OR send non-police looks **only on first sight + change** (`LOOK_EVERY_MS = 15_000` for non-law cars, `2_000` for law cars) and **stagger** `LookLedger::sent` jitter across cars (`+ (id % 20) * 100 ms`) so all 32 cars never fire in lockstep.
   - Only set `tflag::HAS_LOOK` / wait `LOOK_WAIT_MS` for `tflag::LAW` cars (or reduce `LOOK_WAIT_MS` to `400 ms` for non-law cars) so ordinary cars never stall 1.5 s waiting for a look before spawning.
   - **Never attach looks to `ListKind::Partial` updates** (`server/src/lib.rs:1059` — call `strip_looks(&mut cars)` on updates), so `Partial` updates always fit all ~16–24 moving near cars in one packet instead of clipping to 4 cars.
   - In `apply_copy_police` (`src/hook.rs:34537`), when `look.cut == true` (car had >24 parts, so `fit.missing` may stay non-zero), mark `look_done = true` once preset + applicable parts are applied on try 1 instead of retrying 5 times per car.
2. **Fix Part-vs-Partial seq race (`server/src/lib.rs:765–780`):**
   - Track `report_set_seq` separately from `report_partial_seq` on `PlayerTraffic` (just like the client already keeps `self.car_seq` separate from `Partial` in `TrafficBook::on_msg:1240`!), so a `Partial` update never invalidates in-flight `Part` packets of the preceding set.
3. **Budget headroom (`server/src/config.rs:94`, `server/src/lib.rs:1149`):**
   - Give `pass_dispatch_on` its own small dedicated reserve (or raise default `traffic_kbps` from `48` → `64`–`72`) so active 3-star police chases never starve traffic sets or trigger `expire_dispatch` 2 s wipes.

#### Fix 6 — Close follower population-suppression leaks (`src/hook.rs`, `src/trainer.rs`, `config/rvas.json`)
- Add verified RVAs from `docs/research/traffic/NOTES.md` §2.2–2.3 to `rvas.json` / `RvaTable`:
  - `veh_density_set_on_roads_this_frame`: `0x04A9E390` (inner of `_SET_VEHICLE_DENSITY_MULTIPLIER_ON_ROADS_THIS_FRAME`)
  - `veh_density_set_this_frame`: `0x04A9E360` (inner of `SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME`)
  - `veh_population_budget_set`: `0x03CDC750` (inner of `SET_VEHICLE_POPULATION_BUDGET`)
  - `wandering_ped_density_set_this_frame`: `0x04BDF080` (inner of `_SET_WANDERING_PED_DENSITY_MULTIPLIER_THIS_FRAME`)
- Call them in `step_population_hold` (`src/hook.rs:35279–35285`) when `want_veh && !VEH_LIFTED` / `want_ped && !PED_LIFTED` (saving/restoring budget on hold start/end), and verify per-frame call ordering against the engine's per-frame density reset (`0x0095C700` / `0x0062F310`).

#### Fix 7 — Fix `COOP_VEH_INFLIGHT` timeout/preemption freeze & `traffic_model_ready` token leak (`src/hook.rs`)
- Whenever `step_pending_vehicle_spawn` (`src/hook.rs:11319, 11348, 11352`), `step_pending_veh_drop` (`src/hook.rs:11200`), or `start_vehicle_spawn_ex` (`src/hook.rs:11230–11239`) cancels or times out a `VehPostSpawn::TrafficCar` or `VehPostSpawn::CoopCar` job:
  - Clear `*COOP_VEH_INFLIGHT = None`.
  - Restore `cheat_vehicle_handle` from `COOP_SLOT_BEFORE` if `cheat_vehicle_handle` is detached.
  - Log a rate-limited diagnostic (`traffic: car #id spawn timed out (streaming / veh_drop)`).
- In `traffic_model_ready` (`src/hook.rs:33875–33884`), store the `u32` streaming `token` inside `TRAFFIC_MODELS_ASKED` and call `release_str_request(base, rvas, &mut token)` when entries expire after 5 s (or once `is_loaded(mid) != 0`), preventing unbounded streaming ref-count leaks.

#### Fix 8 — Fix `set_ped_health_value` false RVA warning & Solo→Follower adopt preservation (`src/hook.rs`, `src/coop/traffic.rs`)
- In `apply_traffic_hit` (`src/hook.rs:34008–34020`), `step_coop_traffic` (`35080–35082`), and `apply_life_event` (`34925–34928`), only call `traffic_missing_once(2, ...)` when `rvas.fn_get_ped_health_comp == 0 || rvas.fn_health_comp_set_health == 0` (not when `get_hc(ped, 1)` returns null or `cur <= 0.0`).
- In `TrafficBook::on_role` (`src/coop/traffic.rs:1171–1183`), when transitioning `Solo → Follower`, instead of immediately destroying all `self.adopted` entities (which had server IDs from the same owner seconds earlier!), move them into `self.leaving` (with their original `a.id` and `grace_ms`) so any car still present in the owner's first list is seamlessly reused instead of destroyed and respawned!

#### Fix 9 — Diagnostic log lines to add (`src/coop/traffic.rs`, `src/hook.rs`, `server/src/traffic.rs`, `server/src/lib.rs`)
1. **Follower 30 s stats line (`TrafficBook::stats_line`, `src/coop/traffic.rs:1098`):** append:
   - `culled C cars / P peds` (count of `entity_gone` events in the 30 s window),
   - `left L cars (R rescued)` (count of `keep_cars` evictions vs `leaving` rescues — verifies Fix 1 & Fix 2 live!),
   - `spawn_fail F` (timeout/preemption count), `look_wait W` (cars delayed by `LOOK_WAIT_MS`).
2. **Follower `traffic_entity_gone` (`src/hook.rs:35020`):** rate-limited log (max 5/10 s):
   - `"traffic: copy car #{id} (model {:#x}, pop {pop}) vanished from your game ({dist:.0} m, {age:.1} s old): respawning in 2 s"`.
3. **Owner 30 s stats line (`src/coop/traffic.rs:1112`):** append:
   - `scanned S cars (shared C, evicted E)` — shows exact pool density vs cap churn.
4. **Server status / 30 s log (`server/src/lib.rs`):** log per-follower `sent_bytes / 30 s`, `dropped_sets`, `dropped_updates`, `dispatch_dropped`, `id_allocs`, and `id_rescues` (dormant `TrafficEnt` reactivations).

---

## 6. In-Game Test Plan

Run all tests with 2 players (Owner = P1, Follower = P2) on the same busy Vice City intersection (where `first look` logs `64 cars`), **without firing weapons or getting wanted** first, then with wanted level:

1. **P1 — Baseline stationary count (before vs after Fix 1 + Fix 2):**
   - P1 and P2 stand on the sidewalk 20 m apart, completely still, facing a street with both parked cars (within 30–140 m) and moving traffic, for **2 minutes**.
   - **Pass criteria:**
     - Zero parked cars within 140 m disappear and reappear on P2's screen.
     - Server ID growth rate drops from ~4.5/s to **<0.8/s** (mostly genuinely departing moving traffic).
     - P2's 30 s stats show `left` evictions inside 140 m = **0**, `rescued > 0` whenever a car dips out briefly, and `removals` during stationary play drops from ~1 car/s to **<0.2/s** (departing road traffic only).
     - Zero duplicate cars stacked on the same spot.
2. **P2 — Copy survival under `caps = 0` (T2 verification for Fix 3):**
   - With `traffic_copy_pop = 0` vs `traffic_copy_pop = 6`: P2 follows P1 while standing still for 2 minutes, turning the camera 180° away for 30 s and back.
   - **Pass criteria:**
     - With `traffic_copy_pop = 6`, P2's new `culled C cars` counter stays **0** (and co-op car copies `#N` do not log `vanished from your game` at 50–160 m).
     - Verify `destroy_entity_checked` still cleanly removes pop-6 copies when P1 drives >320 m away (no `no delete record` or crash).
3. **P3 — Follower local-traffic leak check (Fix 6):**
   - After the initial 10 s settle on becoming follower, watch P2's `following: X of your own people / cars started fading out` lines for 2 minutes while standing still (0 stars).
   - **Pass criteria:** Steady-state local fades drop from **10–30 / 10 s** down to **0–2 / 10 s** (no random cars popping in and fading out on P2's screen).
4. **P4 — Look bandwidth & spawn-delay check (Fix 5 + Fix 7):**
   - P2 walks within 80 m of P1 on a 64-car intersection, then both trigger 3 stars (active dispatch).
   - **Pass criteria:**
     - Follower stats show `set-parts/s ≈ 20` (2 parts/set at `cap=32`, or 3 at `cap=48`), `updates/s ≈ 8–10`, `dropped_sets = 0`, `dropped_updates = 0`, `dispatch_dropped = 0`.
     - `cars listed` vs `cars spawned` gap stays **<= 2** once initial spawn completes (down from 10–11), and police cars still show the owner's agency livery + working sirens.
5. **P5 — Overlay lock contention check (Fix 4):**
   - While P2 is following P1, rapidly open/close/scroll the trainer overlay (F7) for 30 s.
   - **Pass criteria:** Zero `Population: your own cars back` / `your own cars held at 0` flicker pairs in `GotTwoApples.log`, and peers do not re-dress/re-equip weapons.
6. **P6 — Brief split & rejoin check (Fix 8):**
   - P2 moves 130 m from P1 (adopts copies), waits 2 s, moves back to 75 m (re-follows P1).
   - **Pass criteria:** Nearby adopted cars stay on screen seamlessly (rescued via `leaving` IDs) instead of all vanishing and re-spawning.
7. **P7 — False `rvas.json` warning check (Fix 8):**
   - P2 shoots 20+ pedestrian copies in a busy firefight (including peds already dying/ragdolling).
   - **Pass criteria:** P1's log never emits `"get_ped_health_comp or health_comp_set_health missing from rvas.json"` when both keys exist in `rvas.json`.
