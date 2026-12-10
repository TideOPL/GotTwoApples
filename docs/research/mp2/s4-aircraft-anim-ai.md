# MP2 Spike S4: Aircraft Breakage, Animation/Task State Sync, and Copy-to-AI Handoff

> **Scope & Provenance:** Research-only spike (no code modified). All findings come from direct code audit of `menyoo-dx12-src` (`src/hook.rs`, `src/coop.rs`, `src/coop/{cars,loco,interp,sync,traffic,police,removal}.rs`, `crates/gottwoapples-coop-proto/`, `server/`), verified `1.0.2.1` (`game_scarlett_master.exe`) RVAs in `config/rvas.json` (schema v28), prior static-analysis notes (`docs/research/{vise,carinput,loco2,sync-state,netcode,traffic,popin}/NOTES.md` and their `rvas-proposed.json` / `leonida-natives-refresh-proposal.tsv` tables cross-checked against [`letilav0/VISE`](https://github.com/letilav0/VISE) commit `dc80dbc`), and live session log evidence from `GotTwoApples.log` (1,837 lines, 747 Bottcher jet repro).
>
> **Verification legend:**
> - **Verified (code)** — confirmed directly in Rust source (`file:line`).
> - **Verified (1.0.2.1 exe / VISE)** — RVA, hash, offset, or ABI confirmed against `game_scarlett_master.exe` `1.0.2.1` in `config/rvas.json` or `docs/research/*`.
> - **Unverified** — marked explicitly with **[UNVERIFIED — Test: ...]** and the exact in-game test required to confirm.

---

# Part A: Aircraft — Why Getting into a Plane Breaks Co-Op Until Game Restart

## A.1 Reported Failure & Live Log Evidence (`GotTwoApples.log`)

**User report:** After getting into a plane — specifically the 747 airliner **"Bottcher (jet)"**, model `0x719e595bd68e4625` — **every vehicle the player enters afterwards is invisible on the peer's screen, even after disconnecting and rejoining a server. Only a full game restart fixes it.**

**Observed timeline in `GotTwoApples.log` (1,837 lines, jet flyer's client):**
1. **Lines 123–1160 (before the jet):** Every `"carinput: our car inputs ... (comp 0x...)"` line reports **`comp 0x26ca9c2a0`** (455 lines across Thrax and other cars; `0x26ca9c2a0` also appeared on copy `#133`). Occasional traffic car spawn aborts with `submit_vehicle_create invalid model/bounds/pool` also occurred before the jet.
2. **Line 1167 (entering the 747 jet):** `"registering your car (model 0x719e595bd68e4625) ... is car #4175 on the server"`.
3. **Line 1168 onward (jet + all later vehicles):** `"carinput: our car inputs ... (comp 0x...)"` switches to **`comp 0x26caa0080`** and remains `0x26caa0080` for **every subsequent vehicle** — Buzzard (`0x964e35f77d2e6f77`), Avarus (`0x94a0ad092c470c9d`), Übermacht APOC, Bravado Aphid — **including after disconnecting and rejoining a brand-new server at line ~1325**. `"my car ..."` lines continue printing for each new vehicle.
4. **Lines 1413, 1555, 1662, 1773, 1781, 1786 (after disconnect & rejoin on new server):** This same game now **repeatedly fails to spawn the peer's car**:
   `traffic: co-op car #1 (model 0x98616824b640027a) spawn aborted (submit_vehicle_create invalid model/bounds/pool): cleared inflight` — **6 consecutive aborts** on a normal ground vehicle, never succeeding.

---

## A.2 Direct Trace of the Four Code Questions

### 1. How is the car-input `comp` pointer found? Is it cached in a `static` or `OnceCell`?

**No Rust cache exists anywhere.** Every call resolves `comp` fresh from the live vehicle pointer:
- `read_coop_car_reading` (`src/hook.rs:3083–3096`) calls `coop_comp(base, rvas, rvas.fn_veh_steer_comp, veh)` at 20 Hz.
- `coop_comp` (`src/hook.rs:2976–2985`) reads `id = safe_read::<u32>(veh + 0x9C)` (`ped_entity_id`) and invokes `veh_steer_comp` (`0x04EC2D10`, ECS vehicle component slot `0x0C`, verified in `docs/research/carinput/NOTES.md` §2).
- `log_our_car_inputs` (`src/hook.rs:3140–3155`) only keeps `static CARINPUT_SENDER_LOG: Mutex<Option<Instant>>` as a 1-second log rate-limiter; it prints the live `comp` argument passed in from `read_coop_car_reading`.
- Receiver-side `drive_coop_car_by_inputs` (`src/hook.rs:3407`) and `apply_coop_car_status` (`src/hook.rs:3727`) likewise call `coop_comp(..., fn_veh_steer_comp, car.entity)` fresh every tick.
- `src/coop/cars.rs` never sees or stores a component pointer at all (`CarBook` only holds `entity: u64`, `model: u64`, and `VehStatus`/`VehInputs`).

**Then why did `comp` print `0x26ca9c2a0` for 455 lines, switch to `0x26caa0080` at the 747 jet, and stay `0x26caa0080` for Buzzard/Avarus/APOC/Aphid?**
- First, `cur_veh` (`read_current_vehicle` at `base + 0x0AB760C8`, `src/hook.rs:10482`) was **not** stuck on the jet: `read_coop_car_states` (`src/hook.rs:2893, 2918`) reads `model = read_entity_model_hash64(veh)` (`veh+0x20 -> +0x60`) directly from `veh`, and the log printed distinct model hashes for Buzzard (`0x964e35f77d2e6f77`), Avarus (`0x94a0ad092c470c9d`), APOC, and Aphid.
- Second, with default `keep_spawned_vehicles = false` (`GotTwoApples.ini`), trainer vehicle spawns call `spawn_cheat_vehicle` (`0x03011D30`, `src/hook.rs:12751–12795`), which **deletes the previous vehicle in `cheat_vehicle_handle` (`0x06A93230`) right before creating the new one**. In RAGE's ECS slot-`0x0C` component pool (`0x04EC2D10`), deleting a vehicle and immediately spawning the next vehicle recycles the **exact same LIFO-freed pool slot** (`0x26ca9c2a0` for Thrax → other trainer cars → copy `#133` when no trainer car occupied that slot).
- At line 1167, the 747 jet allocated a different slot `0x26caa0080` (`+0x3DE0` = 15,840 bytes higher — either because slot `0x26ca9c2a0` remained occupied by an undeleted vehicle/copy, or because the ECS component buffer grew/reallocated), and every subsequent trainer spawn (Buzzard → Avarus → APOC → Aphid) replaced the prior cheat vehicle in that exact slot `0x26caa0080`.
- **[UNVERIFIED — Test A1]:** After spawning/entering the 747 jet, walk on foot to a **random ambient street car** (do *not* spawn via trainer) and get in. If `carinput: our car inputs ... (comp ...)` prints a *different* `comp` address, the `0x26caa0080` repetition is purely LIFO slot reuse (and a symptom of a slot/pool shift at the jet, not a stuck pointer). If a random street car *also* prints `0x26caa0080`, then `veh_steer_comp` (`0x04EC2D10`) or `veh+0x9C` inside the engine is corrupted.

### 2. Does any process-lifetime static survive leave/rejoin?

**Yes — several in `src/hook.rs` (and one path in `src/coop.rs` bypasses `clear_coop_car_state` entirely):**
- **`join_lobby_from` (`src/coop.rs:2601–2608`) bypasses `clear_coop_car_state()`:** Clicking Join directly while already in a session calls `leave_for_new_session()` (`src/coop.rs:2473–2476`) on the UI thread, which runs `CoopRuntime::teardown()` (`src/coop.rs:2386`) and queues entity despawns in `deferred_despawn`, **without calling `clear_coop_car_state()` (`src/hook.rs:34098`) or clearing `COOP_PEER_SIDE`**. Only explicit Leave (`apply_coop_leave_lobby`, `src/hook.rs:34123`) or server-side kick (`step_coop_main_tick`, `src/hook.rs:39242–39247`) calls `clear_coop_car_state()`.
- **Even `clear_coop_car_state()` (`src/hook.rs:34098–34121`) leaves these process-lifetime statics untouched:**
  - `ASYNC_VEH_DONE` (`src/hook.rs:6206`) & `HAS_ASYNC_VEH_WORK` (`src/hook.rs:6207`) — and clearing `ASYNC_VEH_INFLIGHT` (`src/hook.rs:34105`) does **not** cancel requests already queued inside the engine's `submit_vehicle_create` queue (`0x007920B0`).
  - `COOP_MODELS_REQUESTED` (`src/hook.rs:2555, 34192–34199`) — capped at **32** ped `fwModelId`s and **never cleared or released** (`release_str_request` is never called for these stack-local `token`s!), pinning up to 32 ped models permanently in streaming memory and refusing all further peer model requests once full.
  - `COOP_ACT_SENDER` (`src/hook.rs:4181`), `COOP_CAR_READ_LOG` (`src/hook.rs:3570`), `PENDING_SPAWN` / `PENDING_VEH_DROP` / `PENDING_VEH_WARP` (`src/hook.rs:2487–2489`).
- **Engine-resident state (persists across any disconnect/rejoin until process exit):**
  - `g_RawVehiclePool` (`0x0ABBE8C8`), vehicle fragment/streaming memory pools, and the `0x04ABE250` (`submit_vehicle_create`) internal `atArray` / `0x007920B0` queue + headroom gate `0x01642A80`.
  - `POPTYPE_MISSION` (`7`, owner `6`) vehicles spawned via `submit_vehicle_create` (`0x04AB8A9D`) that were leaked, orphaned during disconnect, or adopted without `SET_VEHICLE_AS_NO_LONGER_NEEDED`.
  - `cheat_vehicle_handle` (`0x06A93230`) and `VEH_BUDGET_HOLD` (`mgr + 0xAC` via `SET_VEHICLE_POPULATION_BUDGET`, `0x03CDC750`).

### 3. Does the sender still send valid car states after the jet?

**Yes (verified in code + log):**
- `"registering your car (model ...)"` (`src/coop/cars.rs:512`) and `"my car {model:#x}: ..."` (`src/hook.rs:3591`) only execute inside `CarBook::local_tick` and `read_coop_car_states` (`src/hook.rs:2872–2934`) for vehicles actively returned by `CarBook::reports()` (`src/coop/cars.rs:520–533`).
- `send_car_states` (`src/coop.rs:2177–2236`) sends a `VEHICLE_STATE` packet at 20 Hz for every entry in `self.book.reports()` whose `entity` is present in `local.car_states` (which is the exact vector returned by `read_coop_car_states`).
- Look/kit read (`read_vehicle_looks`, `src/hook.rs:4609`) is optional (`TAG_VEH_LOOKS`); the peer does **not** need `VehLooks` to spawn a co-op car (unlike traffic cars which wait up to `LOOK_WAIT_MS = 1500 ms` only when `tflag::HAS_LOOK` is set).
- On a fresh server after disconnect + rejoin, `CarBook`, `SeatKeeper`, `Session`, and server `vehicles` start completely empty. Therefore, **the sender is still registering and transmitting Buzzard/Avarus/APOC/Aphid normally**; the failure to render them happens on the **receiving game's vehicle-spawn pipeline** (and symmetrically on the flyer's own game when trying to spawn the peer's `co-op car #1`!).

### 4. What does the peer need to spawn and display our car?

Tracing `server/src/lib.rs:696–730` → `src/coop/cars.rs:305–406, 544–561` → `src/hook.rs:6431–6535, 38885–38894`:
1. Sender reports `VEHICLE_STATE` with `model != 0`, finite `pos` (`|x|,|y|,|z| < MAX_COORD = 100_000`), finite `vel` (`< MAX_SPEED = 1_000`), valid unit quaternion `rot`.
2. Server assigns `vehicle_id`, broadcasts `VehicleEntry` in `SNAPSHOT` to peers within `stream_radius` (`500 m`).
3. Peer's `CarBook::spawn_wants()` (`src/coop/cars.rs:544–561`) emits a spawn request when `c.entity == 0 && !c.lost && newest_ms >= c.respawn_at_ms && dist_to_me <= COPY_SPAWN_M (150 m)`.
4. Peer's `request_coop_car` (`src/hook.rs:6431–6473`):
   - **Critical code defect (`src/hook.rs:6435–6473`):** When `rvas.fn_submit_vehicle_create != 0`, it calls `submit_async_vehicle_create` (`0x04ABE250`) and **returns unconditionally at line 6472** — with **zero fallback** to `spawn_cheat_vehicle` (`0x03011D30`) even if `submit_vehicle_create` fails immediately with `out_status != 5`!
   - `COOP_VEH_ASKED` (`src/hook.rs:6441`) enforces an **8-second cooldown** per `vehicle_id` even on immediate rejection (and even when `build_vehicle_create_request` returns `None`!).
5. `step_async_vehicle_creates` (`src/hook.rs:6360–6417`) drains `ASYNC_VEH_DONE` and calls `finish_coop_car_spawned` (`src/hook.rs:6510–6535`), which calls `car_spawned`, `teleport_entity_native`, `bypass_vehicle_immobilizer`, `call_damage_proof(true)`, and ensures pop `6` or `7`.
6. Once `c.entity != 0`, `step_coop_main_tick` (`src/hook.rs:38828–38871`) drives the copy via `drive_coop_car_by_inputs` (if `inputs_wanted` succeeds) or `drive_coop_car`.

---

## A.3 Every State That Can Break or Get Stuck (Flyer's Game & Peer's Game)

| Subsystem | Flyer's Game | Peer's Game | Survives Leave/Rejoin? | Code / RVA Evidence |
|---|---|---|---|---|
| **`submit_vehicle_create` (`0x04ABE250`) `out_status == 2` + no fallback** | Peer's `co-op car #1` (`0x98616824b640027a`) aborts 6× with `invalid model/bounds/pool` | Flyer's Buzzard/Avarus/APOC/Aphid abort on every 8 s retry → **every vehicle invisible**, peer ped floats/sits in midair | **YES (until game restart)** — engine pool/headroom/queue state (`0x01642A80` / `0x007920B0`) | `src/hook.rs:6309–6357, 6435–6473`; `docs/research/vise/NOTES.md:164–172`; `GotTwoApples.log:1413–1786` |
| **747 jet (`0x719e595bd68e4625`) footprint + `POPTYPE_MISSION = 7` / `owner = 6` copies** | Spawning/keeping a 747 jet consumes huge vehicle/fragment/streaming headroom; adopted/orphaned mission copies aren't released with `SET_VEHICLE_AS_NO_LONGER_NEEDED` | Attempting to spawn the 747 jet via `submit_vehicle_create` (`POPTYPE_MISSION = 7`, `owner = 6`) saturates/poisons `0x01642A80` headroom or streaming/queue state | **YES (until game restart)** | `docs/research/vise/NOTES.md:166–167` (`0x04AB8A9D`, `0x04AB8720`, `0x01642A80`); `src/hook.rs:37501–37546` |
| **`VEH_BUDGET_HOLD` (`SET_VEHICLE_POPULATION_BUDGET(0)`, `0x03CDC750`)** | When Follower, holds `mgr+0xAC = 0` | When Follower, holds `mgr+0xAC = 0` — may directly trip `0x01642A80` pool headroom check (explains pre-jet traffic `out_status == 2`!) | Cleared on leave, but immediately re-engaged on rejoin as Follower | `src/hook.rs:38425–38464`; `docs/research/traffic/NOTES.md` §2.2 **[UNVERIFIED — Test A3]** |
| **Unguarded `carinput` writes on aircraft** | `read_coop_car_reading` reads car keys (`steering/throttle/brake/handbrake`) on planes and sets `vstat::INPUTS` instead of gating on `vehicle_is_road_class_safe` | `inputs_wanted` never checks `wheeled`; writes `CI_FORCED (0x20000)` to car keys on planes; after 60 frames with `won == 0`, calls `enable_copy_ci_keys` (`0x03826C90`) to force-enable car keys on an aircraft; yaw-only fix ignores pitch/roll; on exit writes `handbrake = 1.0` | No (per-copy `CarInputSide`), but pollutes every aircraft copy in flight | `src/hook.rs:3083–3096, 3395–3473, 3619–3627, 38848–38866`; `src/coop/cars.rs:1037`; `docs/research/carinput/NOTES.md` §2 |
| **High-altitude spawn silence (`|z| >= 2650 m`)** | Flying above `2650 m` sends valid `VEHICLE_STATE` (`MAX_COORD = 100_000`) | `build_vehicle_create_request` returns `None` silently (`pos[2].abs() >= 2650.0`), while `COOP_VEH_ASKED` still records an 8 s cooldown | No (recovers below `2650 m`) | `src/hook.rs:6248–6255, 6451–6470` |
| **High-speed EMA lag (`±120 m/s` clamp), 6 m snap, `bWarp = 1` `CPortalTracker` overflow** | In vehicles, sender sends 100 ms finite-difference EMA (`fd_vel`, NOT `GET_ENTITY_SPEED_VECTOR`), clamped `±120 m/s` | `drive_coop_car` (`dist > 6 m` snap, `±12 m/s` pull, `Z * 0.5`) and `drive_coop_car_by_inputs` (`cap_mps = 4.0`, `snap_m = 6.0`) snap every tick; `teleport_entity_native` sets `bWarp = 1` when `dist > 12 m`, which **overflows the 64-slot `CPortalTracker` ring buffer** if hit repeatedly! | **Engine ring buffer / portal tracker corruption may persist until restart** **[UNVERIFIED — Test A5]** | `src/hook.rs:2775–2806, 2903, 11553, 11621–11623, 38575–38625`; `src/coop/cars.rs:955, 1214` |
| **Seat indexing (`driver_seat != 0`), `COOP_MAX_SEAT = 3`, 5 m entry radius** | `read_ped_seat_in` hardcodes seat `0` as driver (does NOT read `list+0x00` / `sm+0x40` unlike `resolve_driver_seat_idx` and `read_vehicle_seats`) and caps scan at 16 seats; if an aircraft has `driver_seat != 0`, pilot is marked passenger → `CarBook::local_tick` never registers aircraft! | Peers in seats `4..15` fail `seat <= COOP_MAX_SEAT (3)` (`hook.rs:38969`) and are never seated; F/Y entry requires `dist < 5.0 m` from aircraft center (too small for a 747!) → native enter steals seat → `Claiming` 1.5 s timeout + 5 s lockout | No (clears on exit/leave) | `src/hook.rs:2816–2862, 5616, 5639, 16955, 34856, 38636–38638, 38969`; `crates/gottwoapples-coop-proto/src/seat.rs:101–120` |
| **Copy distance & traffic role churn at airspeed** | Flying at `100 m/s` crosses traffic `80 m / 120 m` hysteresis in `0.4 s` and `COPY_SPAWN_M (150 m)` / `COPY_KEEP_M (250 m)` in `1.0 s` | Rapid `Follower ↔ Solo ↔ Owner` oscillation, `adopt_traffic_copy` firing while airborne, repeated car copy spawn/destroy churn (`VANISH_WAIT_MS` backoff up to 30 s) | No | `src/coop/cars.rs:47–54`; `server/src/traffic.rs` |
| **Un-reset statics on leave / direct rejoin** | `join_lobby_from` skips `clear_coop_car_state()`; `COOP_MODELS_REQUESTED` (cap 32) never clears or releases `strRequest` tokens; `ASYNC_VEH_INFLIGHT.clear()` orphans engine queue jobs | Same; orphaned `submit_vehicle_create` completions keep arriving or leaking until destroyed | **YES (until game restart)** | `src/coop.rs:2473–2476, 2601–2608`; `src/hook.rs:2555, 34098–34121, 34192–34199` |
| **`bypass_vehicle_immobilizer` + `apply_coop_car_looks` + trainer drop offset** | `drop_vehicle_in_front_of_player` spawns a 747 5.8 m in front of the player at `+0.55 m` Z (clipping into player/buildings); `bypass_vehicle_immobilizer` Layer 4 invokes raw callback `[fuel_comp + cb_fn_off]` unconditionally | `finish_coop_car_spawned` runs `bypass_vehicle_immobilizer` (all 5 raw-offset layers) and `apply_coop_car_looks` (5 retries) on aircraft without checking `vehicle_is_road_class_safe` | Only if raw write corrupts non-road component **[UNVERIFIED — Test A6]** | `src/hook.rs:5514, 6528, 12637, 29895–30146` |

---

## A.4 Ranked Root Causes & Proposed Fixes

### Rank 1 (Primary — Directly Evidenced in `GotTwoApples.log`): Permanent `submit_vehicle_create` (`0x04ABE250`) `out_status == 2` Rejection After the 747 Jet, With Zero Fallback

- **Why this is #1:** It is the **only** mechanism that directly explains **every single observation simultaneously**:
  1. Why vehicles become **completely invisible** (not merely jittery or misaligned) on the peer's screen.
  2. Why the failure **persists after leaving and rejoining a brand-new server** and only recovers on **full game restart** (because `0x04AB8720` / `0x01642A80` pool/headroom/queue state lives inside `game_scarlett_master.exe`, outside `Session`).
  3. Why the flyer's own log recorded **6 consecutive `co-op car #1 (model 0x98616824b640027a) spawn aborted (submit_vehicle_create invalid model/bounds/pool)` failures** immediately after rejoining a new server post-jet (`GotTwoApples.log:1413, 1555, 1662, 1773, 1781, 1786`), while the sender's own `"registering your car"` and `"my car"` lines kept working normally.
  4. Why `out_status == 2` **cannot** be bad bounds (`build_vehicle_create_request` already validates `|x|,|y| < 32700`, `|z| < 2650`, `model != 0` before calling `0x04ABE250`) and **cannot** be an invalid model (`0x98616824b640027a` is a valid peer-driven car) — isolating the failure squarely to **`0x01642A80` (pool/budget headroom)** or an internal `0x04AB8720` resource/streaming gate poisoned by the 747 jet (`0x719e595bd68e4625`) + `POPTYPE_MISSION = 7` copies (+ possibly `VEH_BUDGET_HOLD = 0`).
- **Fixes:**
  1. **Always fall back to `spawn_cheat_vehicle` (`0x03011D30`) for `CoopCar` (player vehicles!) when `submit_vehicle_create` returns `out_status != 5`** — player vehicles are far higher priority than ambient traffic and must never stay permanently invisible when the async queue rejects them.
  2. **Inspect & log diagnostics on every `out_status != 5`** (`g_RawVehiclePool` live count vs capacity, count of `pop == 6/7` vehicles in pool, `VEH_BUDGET_HOLD` / `mgr+0xAC`, `pos`, `model`, `out_status`, `req_id`) so the exact failing gate inside `0x04AB8720`/`0x01642A80` is pinned in one test run.
  3. **Disassemble `0x01642A80` (`0x04AB8720`)** to verify whether it checks `vehicle_population_budget` (`mgr+0xAC`), mission-vehicle count, or streaming memory budget — if it checks `mgr+0xAC`, **never hold `SET_VEHICLE_POPULATION_BUDGET(0)` while spawning copies** (or lift it temporarily / omit it).
  4. **Never leak `POPTYPE_MISSION = 7` / `owner = 6` copies**: release adopted/unneeded vehicles properly (Part C) and reserve `submit_vehicle_create` headroom for player cars (cap traffic copies well below vehicle pool headroom, and block/substitute oversized airliners like `0x719e595bd68e4625` or cap aircraft copies to 1).
  5. **In MP2:** Track a clear separation between player-car spawning and traffic-car spawning, and never allow `COOP_VEH_ASKED` to record an 8 s lockout when `build_vehicle_create_request` returns `None`.

### Rank 2 (High — Direct Aircraft Code Bug): Unguarded `carinput` Writes & `enable_copy_ci_keys` on Aircraft

- **Mechanism:** `vehicle_is_road_class_safe` (`veh_type` in `{0, 2, 7}` and `veh_class_byte <= 6`, `src/hook.rs:17350–17377`) is only checked for legacy `SET_VEHICLE_STEER_BIAS`, **not** for `carinput`. Both sender (`read_coop_car_reading:3083`) and receiver (`inputs_wanted:1037` / `step_coop_main_tick:38849`) run car-only keys (`steering`, `throttle`, `brake`, `handbrake`) with `CI_FORCED` (`0x20000`) on planes/helis/blimps, call `veh_set_ci_enabled_h` (`0x03826C90`) after 60 failed readback frames, ignore pitch/roll in `drive_coop_car_by_inputs`, and apply `handbrake = 1.0` on exit.
- **Fixes:**
  1. **Gate `carinput` strictly on `vehicle_is_road_class_safe(veh, rvas)`** on **both** sender (`read_coop_car_reading` — do not set `vstat::INPUTS` for non-road vehicles) and receiver (`inputs_wanted` — pass `wheeled` and fall back to full-3D kinematic sync for aircraft/boats).
  2. **For aircraft in MP2 (optional Phase 2):** Read and apply the aircraft CI keys already identified in `docs/research/carinput/NOTES.md` §2 — `yaw` (`0xFDFFBE30`), `pitch` (`0x3F4BB8CC`), `roll` (`0xCB2448C6`), `strafe` (`0xC90654B7`), and `throttle` (`0xEA0151DC`) — **only** after logging their `KeyDef`s in-game, and use full quaternion SLERP (pitch + roll + yaw) rather than yaw-only correction.

### Rank 3 (High — Airborne Physics & `CPortalTracker` Risk): Velocity EMA + `±120 m/s` Clamp + 6 m Snap + `bWarp = 1` Ring Overflow

- **Mechanism:** In vehicles, `step_coop_main_tick` (`src/hook.rs:38624`) ignores `GET_ENTITY_SPEED_VECTOR` (`0x02084AF0`) and sends 100 ms EMA finite-difference velocity clamped to `±120 m/s`. In flight, `drive_coop_car` (`dist > 6.0 m` snap, `±12 m/s` pull, `Z * 0.5`) snaps repeatedly, and whenever `dist > 12.0 m`, `teleport_entity_native` (`src/hook.rs:11553, 11623`) passes `bWarp = 1` to `CEntity::SetMatrix` — risking **64-slot `CPortalTracker` ring-buffer overflow** (explicitly warned at `src/hook.rs:11621`). Above `2650 m` Z, `build_vehicle_create_request` silently drops spawns.
- **Fixes:**
  1. **Use `read_entity_velocity_native` (`GET_ENTITY_SPEED_VECTOR`, `0x02084AF0`) for vehicles too** (on `cur_veh`), raising the clamp to `±350 m/s` (matches protocol `MAX_SPEED = 1000.0`).
  2. **Aircraft kinematic profile in `drive_coop_car`:** Scale snap threshold with speed (`snap_m = (6.0 + speed * 0.15).min(30.0)`), use full 3D velocity pull (`Z * 1.0`, not `0.5`, pull cap scaled to `max(12.0, speed * 0.4)`), full quaternion SLERP every frame, and **never pass `bWarp = 1`** on airborne streaming updates (keep `bWarp = false` unless truly teleporting >100 m across interiors).
  3. **Extend copy stream/keep radii for aircraft** (e.g. `COPY_SPAWN_M = 400 m`, `COPY_KEEP_M = 600 m` for `veh_type ∈ {1, 5, 6}`) and pause traffic role handoffs when altitude AGL > 50 m.

### Rank 4 (Medium-High): Seat Indexing Mismatch, `COOP_MAX_SEAT = 3`, and 5 m Cockpit Radius

- **Mechanism:**
  - `read_ped_seat_in` (`src/hook.rs:2816–2862`) does **not** read `driver_seat` (`list + 0x00`), unlike `resolve_driver_seat_idx` (`src/hook.rs:16955`) and `read_vehicle_seats` (`src/hook.rs:34856`). If any aircraft has `driver_seat != 0`, the pilot fails `game_seat == 0` (`src/hook.rs:38638`) and `CarBook::local_tick` never registers the plane.
  - `COOP_MAX_SEAT = 3` (`src/hook.rs:5616, 38969`) blocks seats `4..15` on multi-seat planes/helis even though `read_ped_seat_in` and server `MAX_SEAT` support `0..15`.
  - `coop_try_enter_peer_car` (`src/hook.rs:5639`) checks `dist(veh_center, local_pos) < 5.0 m`, unreachable on a 747 whose cockpit/door is >10–20 m from origin.
- **Fixes:**
  1. Make `read_ped_seat_in` read `driver_seat = safe_read::<i8>(list + 0)` and normalize `driver_seat -> 0` (matching `read_vehicle_seats`).
  2. Raise `COOP_MAX_SEAT` to `15` (and query `VEHICLE::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS`, handler `0x04A84370`, hash `0xEA19D1F9563AA0E3`, or `last` byte at `list + 2`).
  3. Increase `coop_try_enter_peer_car` radius for aircraft (or check bounding radius / `18.0 m` for `veh_type ∈ {1, 5, 6}`).

### Rank 5 (Medium): Un-Reset Statics Across Leave/Rejoin & Unprotected Non-Road Component Writes

- **Mechanism:** `join_lobby_from` skips `clear_coop_car_state()`; `COOP_MODELS_REQUESTED` leaks up to 32 `strRequest` tokens forever; `ASYNC_VEH_DONE`/`HAS_ASYNC_VEH_WORK`/`COOP_ACT_SENDER`/`PENDING_*` aren't cleared on leave; `bypass_vehicle_immobilizer` (including Layer 4 raw function-pointer callback) and `apply_coop_car_looks` run on aircraft.
- **Fixes:**
  1. Ensure **every** session teardown/rejoin path invokes a single `reset_all_coop_hook_state()` on the main tick (clearing `ASYNC_VEH_DONE`, `HAS_ASYNC_VEH_WORK`, `COOP_ACT_SENDER`, `PENDING_*`, releasing and clearing `COOP_MODELS_REQUESTED`).
  2. Gate `apply_coop_car_looks` and `read_vehicle_looks` on `vehicle_is_road_class_safe`; in `bypass_vehicle_immobilizer`, skip Layers 3–5 on non-road aircraft (keep Layer 1 door-unlock + Layer 2 seat-mgr unlock only).

### Rank 6 (Ruled Out as Root Cause / Diagnostic Signal): `comp 0x26ca9c2a0 → 0x26caa0080` Shift

- **Verdict:** No Rust cache exists; `cur_veh` genuinely advanced to each new vehicle. The shift from `0x26ca9c2a0` to `0x26caa0080` at the 747 jet is consistent with LIFO ECS slot reuse (`keep_spawned_vehicles = false`) after slot `0x26ca9c2a0` stayed occupied or the ECS component pool grew. Still worth confirming with **Test A1** (steal a street car post-jet) in case an engine-side ECS corruption occurred.

---

## A.5 Confirming Log Lines in `GotTwoApples.log` & In-Game Verification Plan

**Exact log patterns to grep in BOTH players' `GotTwoApples.log` files during a repro:**

| What to Confirm | Exact Log Pattern (`GotTwoApples.log`) | Source (`file:line`) |
|---|---|---|
| **Root Cause 1 (async spawn abort)** | `co-op car #\d+ \(model 0x[0-9a-f]+\) spawn aborted \(submit_vehicle_create` | `src/hook.rs:6348–6354, 34612` |
| **Root Cause 1 (async callback fail/timeout)** | `spawn aborted \(submit_vehicle_create (callback failed/dead\|10 s timeout)\)` | `src/hook.rs:6381, 6416` |
| **Root Cause 1 (car registered & spawned attempt)** | `spawning a copy of car #\d+ \(model 0x[0-9a-f]+\) via submit_vehicle_create` | `src/hook.rs:6459` |
| **Root Cause 1 (sender still sending)** | `registering your car \(model 0x` / `your car \(model 0x.*\) is car #\d+ on the server` / `my car 0x` | `src/coop/cars.rs:442, 512`; `src/hook.rs:3591` |
| **Root Cause 1 (budget hold active?)** | `vehicle population budget held at 0` vs `vehicle population budget back at` | `src/hook.rs:38450, 38456` |
| **Root Cause 2 (carinput on aircraft)** | `carinput: copy #\d+ driven by its driver's controls` + `carinput: copy #\d+ comp 0x.*: no definition for` / `key .* never read back as written, enabling` / `want/got .* won 0/` | `src/hook.rs:3342, 3365, 3428, 3480`; `src/coop/cars.rs:1315` |
| **Root Cause 2 (wheeled gate check)** | `car #\d+: not a wheeled road car, its steering is left alone` | `src/hook.rs:3624` |
| **Root Cause 3 (copy culled/vanished)** | `car #\d+ vanished from your game \(.*, \d+ in a row\): shown again in` | `src/coop/cars.rs:664` |
| **Root Cause 4 (seat desync)** | `you ride in car #\d+, seat \d+ \(a passenger:` (while pilot!) / `no free seat in that player's car` / `the server did not hand car #\d+ over to you` | `src/coop.rs:2088`; `src/hook.rs:5645`; `src/coop/cars.rs:467` |
| **Rank 6 (`comp` slot check)** | `carinput: our car inputs .* \(comp 0x[0-9a-f]+\)` | `src/hook.rs:3153` |

**In-game verification tests for unverified Part A hypotheses:**
- **Test A1 (Street car `comp` check):** After entering the 747 jet (`0x719e595bd68e4625`), get out on foot and steal a random ambient street car. Confirm whether `carinput: our car inputs ... (comp 0x...)` changes from `0x26caa0080`.
- **Test A2 (Peer-side log capture on 747 jet):** Capture **both** players' `GotTwoApples.log` files during the exact 747 jet repro (entering jet → exiting → spawning Buzzard/Avarus → leaving & rejoining server). Confirm whether the peer's log also shows `spawn aborted (submit_vehicle_create invalid model/bounds/pool)` for Buzzard/Avarus, and whether forcing fallback to `spawn_cheat_vehicle` (`fn_submit_vehicle_create = 0` in `rvas.json`) immediately makes all post-jet vehicles visible again!
- **Test A3 (`VEH_BUDGET_HOLD` vs `out_status == 2`):** Temporarily zero `veh_population_budget_set` in `rvas.json` (or log `mgr+0xAC` and `g_RawVehiclePool` `[pool+0xC]`/`[pool+0x10]` on every `out_status == 2`) while Follower and during 747 jet repro to distinguish budget-0 rejection from vehicle/fragment pool exhaustion in `0x01642A80`.
- **Test A4 (`carinput` off on aircraft):** Test with `[coop] car_inputs = false` when entering the 747 jet to confirm whether disabling `CI_FORCED` writes + `enable_copy_ci_keys` prevents any aircraft-side crash/corruption.
- **Test A5 (`bWarp = 1` high-speed flight):** Fly a smaller jet (e.g. fighter/private jet) at >120 m/s for 60 s and log `teleport_entity_native` `is_far_warp` counts (`dist > 12 m`) on the peer to verify whether repeated `bWarp = 1` triggers `CPortalTracker` stalls/despawns.
- **Test A6 (`bypass_vehicle_immobilizer` on 747):** Log which Layers (1–5) mutate memory on `0x719e595bd68e4625`, specifically whether Layer 4 (`fuel_comp+0x10` + callback) fires on a plane.

---

# Part B: Animation & Task State Sync

## B.1 Current Baseline (What Is Sent and Applied Today)

- **Wire format today (`crates/gottwoapples-coop-proto/src/lib.rs:424–441, 1255–1439`):**
  - `PlayerState`: `pos`, `vel`, `heading_deg`, `ped_model`, `weapon_hash`, `vehicle_id`, `seat`, `flags` (`IN_VEHICLE`).
  - `ActionState` (`TAG_ACTIONS`): `flags` (`AIMING`, `RAGDOLL`, `IN_AIR`, `SHOOTING`, `SWIMMING`, `UNDER_WATER`, `DEAD`, `JUMPING`, `CLIMBING`, `VAULTING`, `FALLING`, `SPRINTING`, `RELOADING`, `AIM_HIT`), `aim_at [f32; 3]`, monotonic counters (`shots u16`, `jumps u8`, `ragdolls u8`, `melees u8`), `stance u8` (`0..=4`), `anim_dict u32`, `anim_clip u32`, `anim_flags u8`, `anim_seq u8`, `walk_style u32`, `wanted Option<WantedLevel>`.
  - `ActionExtra` (`TAG_ACTION_EXTRA`): `climbs u8`, `climb_kind u8`, `climb_pos [f32; 3]`, `climb_heading_deg f32`.
- **On-foot locomotion today (`src/coop/loco.rs:291–385`, `src/hook.rs:4950–5340`):**
  - Copies walk via `TASK_GO_STRAIGHT_TO_COORD` (`0x044E7260`, `final_heading = 40000.0` sentinel) + `TASK::_UPDATE_PED_TASK_TRAVEL_SPEED` (`0x044D2180`, `mode = 3` m/s) / `SET_PED_DESIRED_MOVE_BLEND_RATIO` (`0x044EDB50`) + `CTravelSpeed::SpeedToMBR` (`0x051F7CD0`) + `set_ped_loco_move_rate` (`[loco+0x1D1C]`) + `SET_ENTITY_COORDS_NO_OFFSET` (`0x05872C60`, `clear_tasks = 0`).
  - **Already wired on copies:** stance, walk style, aiming (`TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` `0x044E65E0`), mirrored bullets (`SHOOT_SINGLE_BULLET_BETWEEN_COORDS` `0x03EB4010`, `damage = 0`), native jump/climb (`TASK_JUMP` `0x044E3330`, `TASK_CLIMB` `0x044EB1D0`), ragdoll (`give_ped_nm_message` `0x04BE4600`), trainer-triggered emotes (`TASK_PLAY_ANIM` `0x044F2930`).
  - **Key gaps & broken paths found in code audit:**
    1. **Move-blend ratio (MBR) is NOT sent by the sender** — the receiver estimates speed from velocity, losing exact analog-stick walk/jog/run gait transitions and startup/stop strides (`GET_PED_CURRENT_MOVE_BLEND_RATIO` `0x04BE9FE0` is already in `config/rvas.json`!).
    2. **Reload is read (`act::RELOADING`, bit 12) on sender, NEVER replayed on receiver** (`MAKE_PED_RELOAD` `0x04AA6150` is verified in `loco2/rvas-proposed.json` but not wired into `apply_coop_peer_actions`).
    3. **Melee is BROKEN on both ends:** Sender (`src/hook.rs:4413–4416`) only checks `input_fire_held() && weapon_hash == 0` (misses kicks, pistol-whips, blocks, combos); receiver's `task_put_ped_into_melee` in `config/rvas.json:923` is **`0x0`** (zeroed out after VISE caught that old `0x044E3D10` was `_TASK_INTIMIDATED_2`!).
    4. **Cover is completely unsynced** (no read, no wire bit, no apply).
    5. **Vehicle enter / exit / seat-shuffle animations are completely unsynced** (copies pop/warp instantly into seats via `SET_PED_INTO_VEHICLE_DIRECT`).
    6. **Active task tree & ambient scenarios / world anims / ladders / parachute / phone / item-interactions are not read** (only trainer-launched emotes in `COOP_LOCAL_ANIM` are synced).

---

## B.2 Cheap Per-Frame Readers on the Local Player Ped

All fast readers fall into two zero-overhead tiers (no `VirtualQuery`, no `scrThread` TLS, sub-microsecond on the main tick):

1. **Direct ECS component memory reads (1 component lookup → multiple flags/fields):**
   - **Ped state/airborne/shooting component (`ped_shooting_comp` = `0x04FA1860(ped + 0x9C)`):** One single call yields `IS_PED_SHOOTING` (`+0xE58 & 0x02`), `IS_PED_CLIMBING` (`+0xE45 & 0x04`), `IS_PED_VAULTING` (`+0xE59 & 0x01`), `IS_PED_FALLING` (`+0xE5B & 0x40`), and `IS_PED_JUMPING` (`0x04BE7660`, reads same component).
   - **Ped ragdoll/swim/in-air component (`get_ped_ragdoll_comp` = `0x04E63D10(ped + 0x9C)`):** Byte `+0x234` holds both `IS_ENTITY_IN_AIR` (`& 0x10`) and `IS_PED_SWIMMING` (`& 0x40`).
   - **Ped ragdoll state component (`ped_ragdoll_state_comp` = `0x050F21C0(ped + 0x9C)`):** `u32[+0x4AC] & 0xF == 6` (`IS_PED_RAGDOLL` `0x02144A90`).
   - **Ped locomotion component (`get_ped_loco_comp` = `0x04D9F7C0(ped + 0x9C)`):** `u32[+0x14]` current stance, `u32[+0x18]` target stance (`0..=4`), `loco+0x1490` live 2D MoveBlendRatio vector (read cleanly by `GET_PED_CURRENT_MOVE_BLEND_RATIO` `0x04BE9FE0`).
   - **Ped water component (`entity_water_comp` = `0x04DD1230(ped + 0x9C)`):** `f32[+0x44] == 1.0` (`IS_PED_SWIMMING_UNDER_WATER` `0x02144910`).
   - **Ped motion/clipset component (`get_ped_motion_comp` = `0x050BCCA0`, `get_ped_anim_owner` = `0x04DB7870`):** Active clipset hash at `+0xE4`, blend clipset at `+0xF4` (`config/rvas.json:329–331, 705, 888`).
   - **Ped task component (`get_ped_task_comp` = `0x04DD79F0(ped + 0x9C)`):** Returns `CPedIntelligence` / task-tree component (`src/hook.rs:18805`, `config/rvas.json:631`).
2. **Task-tree inspection (universal state signal):**
   - **Script tasks (for monitoring *copy* health):** `TASK::GET_SCRIPT_TASK_STATUS` (`0x044F5070`, handler `0x044BF470`, hash `0x79CD772A880E4147`, `(&ScriptHandle, u32 cmd_id) -> i32`: `0=waiting, 1=performing, 7=not running`). Verified `cmd_id`s in `loco2/rvas-proposed.json:119–123`: `0x02` (`achieve_heading`), `0x13` (`climb`), `0x4E` (`go_straight`), `0x54` (`go_to_coord_while_aiming`), `0x70` (`jump`). **Limitation:** only tracks *script-assigned* tasks — returns `7` for player-input locomotion/cover/melee/enter-vehicle tasks on the local player ped!
   - **Engine task tree (`CTaskTree` inside `get_ped_task_comp` `0x04DD79F0` + `TASK::GET_IS_TASK_ACTIVE`):** In RAGE, `CPedIntelligence` holds primary/secondary/motion `CTaskTree`s where each active `CTask` carries an integer `eTaskTypeIndex` (verified examples in `1.0.2.1` from `loco2/NOTES.md`: `CTaskGun = 0x152`, `CTaskJump = 0x1B7`). **[UNVERIFIED — Test B1]:** Extract the exact `TASK::GET_IS_TASK_ACTIVE` handler/impl RVA from VISE `profiles/natives.1.0.2.1.json` and read the `CTaskTree` primary/secondary head pointer + `CTask::GetTaskType()` vtable/offset from `get_ped_task_comp(0x04DD79F0)`. Once extracted, reading `(primary_leaf_task_id: u16, secondary_leaf_task_id: u16)` takes ~5 pointer dereferences per frame and exposes *every* player state (cover, melee, ladder, enter/exit vehicle, parachute, arrest, interaction) in 4 bytes!

---

## B.3 Prioritised "Discrete State" Sync List (Read Method, Apply Method, Evidence)

| Pri | State | Cheap Read Method (Local Player) | Reproduce / Apply Method (Copy Ped) | Status & Evidence (`1.0.2.1` / VISE / `rvas.json`) |
|---|---|---|---|---|
| **P0** | **Move-blend ratio & 4-gait locomotion** (idle / walk `0.101–1.0` / brisk `1.001–1.5` / run `1.501–2.0` / sprint `2.001–3.0`) | `PED::GET_PED_CURRENT_MOVE_BLEND_RATIO` (`0x04BE9FE0`, handler `0x04BCC240`, hash `0x2D3AC8F409FE9A1E`, `(CPed*, *mut f32 x, *mut f32 y) -> u8`, reads `loco+0x1490`) + `TASK::GET_PED_DESIRED_MOVE_BLEND_RATIO` (`0x044F5840`, handler `0x044BF300`, hash `0x357AEC127AE82B59`, `(CPed*) -> f32`) + `TASK::IS_PED_SPRINTING` (`0x020F4420`, handler `0x044C14B0`) + `ENTITY::GET_ENTITY_SPEED_VECTOR` (`0x02084AF0`). | `TASK::TASK_GO_STRAIGHT_TO_COORD` (`0x044E7260`, `final_heading = 40000.0`) + `TASK::_UPDATE_PED_TASK_TRAVEL_SPEED` (`0x044D2180`, `mode = 3` m/s) or `TASK::SET_PED_DESIRED_MOVE_BLEND_RATIO` (`0x044EDB50`) + `CTravelSpeed::SpeedToMBR` (`0x051F7CD0`) + `PED::SET_PED_DESIRED_HEADING` (`0x04BE1470`, radians) + `ENTITY::SET_ENTITY_COORDS_NO_OFFSET` (`0x05872C60`, `clear_tasks = 0`) + `set_ped_loco_move_rate` (`[loco+0x1D1C]` ≤ 1.12×). **Never call** `PED::_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED` (`0x04BE6210`) as speed→MBR (it is inverted: MBR→m/s). | **Verified (`rvas.json`, `loco2/NOTES.md`, `netcode/NOTES.md:347–358`).** Apply wired; **add sender MBR `(u8 quantised 0..300)`** to MP2 state packet so analog walk/jog matches 1:1. |
| **P0** | **Stance / crouch / stealth / prone** (`0=stand, 1=crouch, 2=stealth, 3=alert, 4=prone`) | `get_ped_loco_comp` (`0x04D9F7C0`) → `u32[+0x14]` current, `u32[+0x18]` target. (`IS_PED_DUCKING` is a stub returning 0 in `1.0.2.1`.) | `set_ped_stance` (`0x04BE0420`) / `loco_set_stance` (`0x00A00F00`); fallback `PED::FORCE_PED_MOTION_STATE` (`0x04BEC560`, handler `0x04BCA100`, hash `0xB0A8F2350D769A2F` — VISE ABI warning: `p2` unread) or `TASK::TASK_DUCK` (`0x044E9AD0`, handler `0x044C4C30`). | **Verified (`rvas.json:711, 716, 912`, `sync-state/NOTES.md`, `netcode/NOTES.md:355`).** Already wired. |
| **P0** | **Aiming, firing & reloading** | `PLAYER::IS_PLAYER_FREE_AIMING` (`0x04515A10`) + `worldprobe_raycast_sync` (`0x012952E0`, 120 m) + `PED::IS_PED_SHOOTING` (`0x02144960`, `[comp_0x04FA1860+0xE58] & 2`) + ammo delta (`get_ped_ammo_by_type_h` `0x05E8BEC0`, `get_ped_ammo_type_from_weapon_h` `0x05A8C8D0`) + **`PED::IS_PED_RELOADING`** (`0x02144A40`, handler `0x04BD1550`, hash `0x739BA6AEDB4EFF39`, `[comp+0x13] & 0x10`). | `TASK::TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` (`0x044E65E0`, cmd `0x54`) + `MISC::SHOOT_SINGLE_BULLET_BETWEEN_COORDS` (`0x03EB4010`, `damage = 0`; **arg8 `speed` before arg9 `is_invisible`**) + **`WEAPON::MAKE_PED_RELOAD`** (`0x04AA6150`, handler `0x04A8BDA0`, hash `0x008104EC861E1AEE`, `(CPed*) -> u8`). Clear on exit via `TASK::_CLEAR_PED_TASKS_ADVANCED(&h, 0, 1, 0, 0)` (`0x044F74C0`). | **Verified (`rvas.json`, `loco2/rvas-proposed.json:17–24`).** Aim & bullets wired; **reload apply (`MAKE_PED_RELOAD`) not yet wired** — **[UNVERIFIED — Test B2]** confirm `MAKE_PED_RELOAD` plays reload anim on copy without clearing walk task or consuming infinite clip. |
| **P1** | **Vehicle enter / exit / seat shuffle** | `PED::IS_PED_GETTING_INTO_A_VEHICLE` (handler `0x04BF5B70`, hash `0xA8DDB87144F9D4D4`), `PED::GET_VEHICLE_PED_IS_ENTERING` (handler `0x04BF4FC0`, hash `0x27C85A0306D96E51`), `PED::GET_VEHICLE_PED_IS_USING` (handler `0x04BF5050`, hash `0xE5D157829F6B52FE`), `ped_get_seat_index` (`0x02146820`), `ped_get_vehicle` (`0x04E58980`). Send `(entering_veh_id, target_seat)` on rising edge; send `exiting` flag when player triggers exit while still seated. | `TASK::TASK_ENTER_VEHICLE` (handler `0x04BFA020`, hash `0xB92F63573DF1AF55`), `TASK::TASK_LEAVE_ANY_VEHICLE` (handler `0x044C7440`, hash `0xC090DDB8AFB2AB20`), `TASK::TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT` (handler `0x044C8410`, hash `0x4259BC148557FDF6`). Keep a 2.5 s timeout fallback to `set_ped_into_vehicle_direct` / `SET_PED_INTO_VEHICLE` (`0x04C03010`) so copies never get stuck outside a moving car. | **Hashes & handlers verified (VISE / `leonida-natives-refresh-proposal.tsv`); impl RVAs not yet in `rvas.json`.** **[UNVERIFIED — Test B3]:** Extract impl RVAs from the 6 handlers and test animated enter/exit on a copy ped (verify `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS` doesn't block door-open anim). |
| **P1** | **Jump, vault, climb, ladder, fall & in-air** | Single component `0x04FA1860`: `PED::IS_PED_JUMPING` (`0x04BE7660`), `PED::IS_PED_CLIMBING` (`0x02144F70`, `+0xE45 & 4`), `PED::IS_PED_VAULTING` (`0x00FC4250`, `+0xE59 & 1`), `PED::IS_PED_FALLING` (`0x02144E40`, `+0xE5B & 0x40`); plus `IS_ENTITY_IN_AIR` (`[0x04E63D10+0x234] & 0x10`). | `TASK::TASK_JUMP` (`0x044E3330`, cmd `0x70`), `TASK::TASK_CLIMB` (`0x044EB1D0`, cmd `0x13`) after `ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` (`0x01B74350`, pre-ledge align), `TASK::TASK_CLIMB_LADDER` (handler `0x044C4690`, hash `0xD7A5C7EB49367806`). For sustained falling/skydiving: track XYZ + velocity directly without jump re-trigger. | **Jump/vault/climb/fall verified & wired (`rvas.json:1024, 1075–1079`, `loco2/NOTES.md`).** Ladder impl RVA & parachute natives (`IS_PED_IN_PARACHUTE_FREE_FALL` / `GET_PED_PARACHUTE_STATE`) need extraction from VISE **[UNVERIFIED — Test B4]**. |
| **P1** | **Cover** (in cover, low/high cover, peeking, blind-fire) | `PED::IS_PED_USING_ACTION_MODE` (handler `0x04BD1C70`, hash `0x2F7A08BAFF18CB97`); `PED::IS_PED_IN_COVER` & `IS_PED_IN_COVER_FACING_LEFT` (standard RAGE natives — extract `1.0.2.1` handler/impl from VISE `profiles/natives.1.0.2.1.json`, or read `CTaskCover` from `get_ped_task_comp` `0x04DD79F0`). Send `(in_cover, facing_left, cover_pos, cover_heading)`. | `TASK::TASK_PUT_PED_DIRECTLY_INTO_COVER` (handler `0x044C7CF0`, hash `0x941E0131BE8DC6C1` — **VISE ABI warning:** internal cells `+0x30`, `+0x38`, `+0x40`, `+0x50` and trailing `+0x60` are unread in `1.0.2.1`!). While peeking/aiming from cover, combine with `aim_at` + mirrored bullets. | **`TASK_PUT_PED_DIRECTLY_INTO_COVER` handler & ABI verified (`leonida-natives-refresh-proposal.tsv:72`).** Read native RVAs & impl need extraction **[UNVERIFIED — Test B5]**: confirm copy snaps into wall cover and exits cleanly via `_CLEAR_PED_TASKS_ADVANCED(&h, 0, 1, 0, 0)`. |
| **P1** | **Melee combat** (punches, kicks, gun-whip, grapples) | Replace button heuristic (`input_fire_held && weapon == 0`, `src/hook.rs:4413`) with `PED::GET_MELEE_TARGET_FOR_PED` (handler `0x04BCB5B0`, hash `0xED6802C6E75C1611`) + `PED::IS_PED_IN_COMBAT` (handler `0x03CD46A0`, hash `0x9959D871B7A60E03`) + `CTaskMelee` check via `get_ped_task_comp` (`0x04DD79F0`). | **`TASK::TASK_PUT_PED_DIRECTLY_INTO_MELEE`** (handler `0x044C7DD0`, hash `0x789001C6E3932EB5` — **VISE `high_abi_mismatch`: `p0` @ `+0x0` is loaded as 64-bit `qword`, NOT 32-bit `int`!**), or **`PED::_SET_PED_MELEE_ACTION`** (handler `0x04BD9C20`, hash `0xC8E38BF83B750BDF`), or `TASK::TASK_COMBAT_PED` (`0x044EA980`, handler `0x044C4990`). Currently **broken** because `config/rvas.json:923` has `"task_put_ped_into_melee": "0x0"`. | **Handlers & ABI verified (`leonida-natives-refresh-proposal.tsv:13, 21, 41, 61, 73`).** Impl RVAs for `TASK_PUT_PED_DIRECTLY_INTO_MELEE` & `_SET_PED_MELEE_ACTION` need extraction **[UNVERIFIED — Test B6]**: verify copy swings at hidden melee dummy (`coop_melee_target`) with zero crash on 64-bit `p0`. |
| **P1** | **Ragdoll & getting up** | `ped_ragdoll_state_comp` (`0x050F21C0`) `u32[+0x4AC] & 0xF == 6` (`IS_PED_RAGDOLL` `0x02144A90`, handler `0x04BD1410`) + `TASK::IS_PED_GETTING_UP` (handler `0x044C0660`, hash `0x0D0FF113D58B1E2A`). | `give_ped_nm_message` (`0x04BE4600`, `_REQUEST_RAGDOLL_FOR_PED` impl) + `ped_set_can_ragdoll_direct` (`0x04BE1B40`). Re-trigger while remote stays ragdolled (`ragdoll_retrigger`). | **Ragdoll verified & wired (`rvas.json:959, 1023`, `sync-state/NOTES.md`).** `IS_PED_GETTING_UP` handler verified; impl unextracted **[UNVERIFIED — Test B7]**. |
| **P2** | **Swimming & underwater** | `get_ped_ragdoll_comp` (`0x04E63D10`) `+0x234 & 0x40` (`IS_PED_SWIMMING` `0x021448F0`, handler `0x04BD1AB0`), `PED::IS_PED_SWIMMING_UNDER_WATER` (`0x02144910`, handler `0x04BD1A30`, `entity_water_comp` `0x04DD1230 + 0x44 == 1.0`). | Water physics enters swim motion automatically once copy is in water; drive horizontal swim via `TASK_GO_STRAIGHT_TO_COORD` + MBR, and underwater depth via `SET_ENTITY_COORDS_NO_OFFSET` (`clear_tasks = 0`) + `SET_PED_DESIRED_HEADING`. | **Verified (`rvas.json:529, 960`, `sync-state/NOTES.md`).** Read wired; underwater vertical tracking needs in-game check **[UNVERIFIED — Test B8]**. |
| **P2** | **Scenarios, phone, item interactions & hands-up** | `PED::IS_PED_USING_ANY_SCENARIO` (handler `0x0445FC30`, hash `0x7F07AEBCA854B5CF`), `TASK::_GET_SCENARIO_TYPE_OF_POINT_PED_IS_USING` (handler `0x0445F1E0`, hash `0xAA78625DD2FA8E44`), `PED::IS_PED_RUNNING_MOBILE_PHONE_TASK` (handler `0x04BD18B0`, hash `0x7D0DA88AD501AD08`), `TASK::IS_PED_RUNNING_TASK_ITEM_INTERACTION` (handler `0x044C08D0`, hash `0x0742F4121381B7F0`). | `TASK::TASK_START_SCENARIO_IN_PLACE_HASH` (handler `0x044C85F0`, hash `0xEDD6EAB0ADB4ABC9`), `TASK::TASK_START_SCENARIO_AT_POSITION` (handler `0x044C8540`, hash `0xCB50C32EB2E09E03`), `task_use_nearest_scenario_to_pos` (`0x044DCE90` in `rvas.json`), `TASK::TASK_HANDS_UP` (`0x044E4910`, handler `0x044C6A30`), `task_cower` (`0x044EA840`), `TASK::TASK_CARRIABLE` (handler `0x044C45B0`). Exit via `PED::SET_PED_SHOULD_PLAY_IMMEDIATE_SCENARIO_EXIT` (handler `0x04462480`, hash `0xADDBC5CF0E3FC5AC`) + `CLEAR_PED_TASKS` (`0x044F7490`). | **Handlers verified (`leonida-natives-refresh-proposal.tsv`); `0x044DCE90`, `0x044E4910`, `0x044EA840` in `rvas.json`.** Scenario read/start impl RVAs need extraction **[UNVERIFIED — Test B9]**. |
| **P2** | **Emotes, scripted anims & walk styles** | Trainer emotes: `COOP_LOCAL_ANIM` `(dict, clip, flags, seq)`; walk style: `ACTIVE_LOCO_STYLE_HASH` (or `get_ped_motion_comp` `0x050BCCA0` `+0xE4`/`+0xF4`). Known-clip check: `ENTITY::IS_ENTITY_PLAYING_ANIM` (handler `0x03C0E3E0`, hash `0x593B6EB7211B62A3`) + `ENTITY::GET_ENTITY_ANIM_CURRENT_TIME` (handler `0x03C09840`, hash `0x61D7758C9D8ADFC7`). *(Arbitrary unknown game-triggered clip discovery requires reading `get_ped_anim_owner` `0x04DB7870` — **[UNVERIFIED — Test B10]**.)* | `STREAMING::REQUEST_ANIM_DICT` (`0x04469DE0`) / `HAS_ANIM_DICT_LOADED` (`0x04469400`) + `TASK::TASK_PLAY_ANIM` (`0x044F2930`) / `TASK::PLAY_ENTITY_SCRIPTED_ANIM` (handler `0x044C15B0`, hash `0xB818030E885E113A`), stop via `TASK::STOP_ANIM_TASK` (handler `0x044C41A0`, hash `0x2BF15FF56800C95E`) or `CLEAR_PED_SECONDARY_TASK` (`0x044F75D0`, fixed in `rvas.json:758`!). Walk style via `loco_set_motion_style` (`0x031F88B0`) / `loco_reset_motion_style` (`0x031F8920`). | **Emotes & walk styles verified & wired (`rvas.json:757–758, 916–917`).** Note `clear_ped_tasks` (`0x044F7490`) & `clear_ped_secondary_task` (`0x044F75D0`) are now fixed in `config/rvas.json` (previously broken `_CLEAR_PED_MOVE_TARGET` / `_CLEAR_PED_REACTION_TASK`). |

## B.4 Recommended MP2 Wire Budget & ABI Guardrails

- **Compact MP2 per-tick ped state delta (~12 bytes added to core state):**
  - `mbr_x: i8`, `mbr_y: i8` (or `mbr_mag: u8`, `0..=255` mapping `0.0..=3.0` — 1–2 B)
  - `state_bits: u32` (existing 14 `act::*` bits + `IN_COVER`, `COVER_LEFT`, `MELEE`, `GETTING_UP`, `ENTERING_VEH`, `EXITING_VEH`, `ON_LADDER`, `SCENARIO`, `PHONE` — 4 B)
  - `stance: u8` (1 B) + `primary_task_id: u16`, `secondary_task_id: u16` (4 B, once `CTaskTree` offset is extracted)
  - Event counters (`shots u16`, `jumps u8`, `climbs u8`, `ragdolls u8`, `melees u8`, `reloads u8`) — monotonic wrapping counters so lost UDP packets never lose edges.
  - Optional rare tails (sent only when active/changed): `aim_at`, `climb_origin`, `entering_veh_id + seat`, `cover_pos + heading`, `scenario_hash`, `anim_dict + anim_clip + phase_u8`.
- **Mandatory `1.0.2.1` ABI guardrails when wiring the new natives (`docs/research/vise/NOTES.md` §5, `leonida-natives-refresh-proposal.tsv`):**
  1. All vector (`Vec4A`) and `ScriptHandle` pointer arguments **must be `#[repr(C, align(16))]`** (80+ engine functions execute `vmovaps`/`vmovdqa`).
  2. `TASK_PUT_PED_DIRECTLY_INTO_MELEE` (`0x044C7DD0`) reads `p0` as a **64-bit `qword`** (not `u32`).
  3. `TASK_PUT_PED_DIRECTLY_INTO_COVER` (`0x044C7CF0`) skips internal cells `+0x30/+0x38/+0x40/+0x50` and trailing `+0x60`; `FORCE_PED_MOTION_STATE` (`0x04BCA100`) skips middle cell `p2@+0x18`.
  4. `SHOOT_SINGLE_BULLET_BETWEEN_COORDS` (`0x03EB4010`) puts `f32 speed` at arg 8 **before** `u8 is_invisible` at arg 9 (swapped vs GTA V).
  5. Always use verified `clear_ped_tasks` (`0x044F7490`), `clear_ped_tasks_advanced_h` (`0x044F74C0`), `clear_ped_secondary_task` (`0x044F75D0`), and `clear_ped_tasks_immediately` (`0x01C97670`) — never the old mislabelled `0x044F7690` (`_CLEAR_PED_MOVE_TARGET`).

---

# Part C: Turning a Traffic Copy into Live Autonomous AI

## C.1 How Traffic Copies Are Born Today (What Must Be Undone)

Understanding every mutation applied at copy spawn tells us the exact inverse needed for a clean handoff without despawning:

| Entity | Spawn Path | State Set at Birth (Must Be Undone for Live AI) |
|---|---|---|
| **Traffic Car Copy** | Primary: `submit_vehicle_create` (`0x04ABE250`, `src/hook.rs:6309, 36228`)<br>Fallback: `spawn_cheat_vehicle` (`0x03011D30`, `src/hook.rs:36277`)<br>Completion: `finish_traffic_car_spawned` (`src/hook.rs:36293–36325`) | 1. **`POPTYPE_MISSION = 7` and mission owner `6`** written directly into `CVehicleCreationParams` (`+0x638 = 7`, `+0x644 = 6`, `0x04AB8A9D`), or `pop = 6` (`POPTYPE_PERMANENT`) via `write_copy_pop` (`entity+0xE8` bits 18–21).<br>2. **`call_damage_proof(veh, true)`** when `TRAFFIC_DAMAGEABLE == false` (`src/hook.rs:36312–36314`).<br>3. **`bypass_vehicle_immobilizer(veh)`** (`src/hook.rs:36311`) — unlocks doors/ignition/tracker (harmless to keep).<br>4. Driven kinematically every frame via `drive_coop_car` (`teleport_entity_native` + `set_entity_velocity_native`), or if ever promoted to `carinput`: `CI_FORCED` (`0x20000`) writes + `veh_keep_engine_on_abandoned_h(&h, 1)`.<br>5. Driver ped is spawned **asynchronously** (`tick % 3 == 1`, `src/hook.rs:38291–38318`) — so a moving car copy may temporarily have `driver == 0` at the moment the owner leaves! |
| **Traffic Ped / Car Driver Copy** | `spawn_traffic_person` (`src/hook.rs:36095–36110`) → `spawn_coop_peer_ped` (`src/hook.rs:34167–34285`) → `create_ped_direct` (`0x03B6A750`) | 1. **`PedCreationParams`:** `params+0x04 = 7` (`POPTYPE_MISSION`), `params+0x08 = 6` (`src/hook.rs:34235–34236`), then **`ped_set_mission_owner(new_ped, 6)` (`0x00CDD5B0`, `src/hook.rs:34275–34279`)**, then `write_copy_pop` (`pop = 6` at `entity+0xE8` bits 18–21, `src/hook.rs:36102`).<br>2. **`call_damage_proof(ped, true)`** at `src/hook.rs:34274` (only cleared at `src/hook.rs:36104–36107` when `TRAFFIC_DAMAGEABLE == true`!).<br>3. **`set_traffic_person_inert(ped, true)`** (`src/hook.rs:36101, 36114–36128`): sets BOTH `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS(&h, 1)` (`0x013CE0A0`) **AND** `SET_PED_KEEP_TASK(ped, 1)` (`0x02144690`).<br>4. Pedestrian copy may have `hidden_for_vehicle == true` (alpha 0 / no collision) and `loco_boosted == true` (`[loco+0x1D1C]` move-rate override) and an active `TASK_GO_STRAIGHT_TO_COORD` (`0x044E7260`). |

---

## C.2 Audit of Today's `adopt_traffic_copy` (`src/hook.rs:37501–37546`) — 7 Concrete Bugs/Gaps

GotTwoApples already has a first-pass adoption path (`TrafficBook::on_role` `Follower → Solo/Owner` at `src/coop/traffic.rs:1669–1713` → `adopt_traffic_copy` at `src/hook.rs:37501–37546`). Auditing it line-by-line reveals **7 bugs/gaps** that MP2 must fix:

1. **`SET_PED_KEEP_TASK(ped, 0)` is NEVER called!** `set_traffic_person_inert(base, rvas, ped, false)` (`src/hook.rs:36123`) guards `fn_set_ped_keep_task` behind **`if inert && ...`**! Adopted drivers and peds therefore keep `keep_task = true` forever, preventing normal GTA AI event reactions (fleeing gunfire, braking for threats, exiting wrecked cars).
2. **Mission owner `6` is NEVER released — explaining why the game won't despawn adopted copies on its own:** `adopt_traffic_copy` only rewrites `entity+0xE8` bits 18–21 to `5` (`POPTYPE_RANDOM_WANDER`). It never clears `ped_set_mission_owner(..., 6)` (`0x00CDD5B0`) or calls `SET_ENTITY_AS_NO_LONGER_NEEDED` / `SET_PED_AS_NO_LONGER_NEEDED` (`0x01556AED`) / `SET_VEHICLE_AS_NO_LONGER_NEEDED`. That is why `check_adopted_traffic` (`src/hook.rs:37548–37576`) explicitly comments *"the game does not clean up former copies by itself"* and manually deletes adopted copies past `ADOPTED_DROP_M = 200.0 m`.
3. **Damage proof is NEVER cleared when `TRAFFIC_DAMAGEABLE == false`:** If `traffic_hits = false` (or older server), adopted cars and peds stay invincible forever (`call_damage_proof(false)` is never called on adoption).
4. **Driverless moving cars are left dead in the road:** `adopt_traffic_copy` (`src/hook.rs:37510`) skips `issue_task_vehicle_drive_wander` whenever `a.driver == 0` (either because the driver hadn't spawned yet in `tick % 3 == 1`, or because the owner's car was moving with a delayed driver). A moving car copy without a driver needs a driver ped spawned & warped into seat `resolve_driver_seat_idx` (`0`) before issuing `TASK_VEHICLE_DRIVE_WANDER` (whereas genuinely *parked* cars with `tflag::PARKED` should stay parked without spawning a driver!).
5. **No pre-handoff cleanup of active copy tasks / move-rate boost / `carinput` / engine:**
   - Adopted peds do not reset `apply_loco_move_rate(..., None)` (so a sprinting traffic copy keeps a boosted `[loco+0x1D1C]` rate) and do not call `CLEAR_PED_TASKS` (`0x044F7490`) before `TASK_WANDER_STANDARD`.
   - Adopted vehicles do not ensure engine ON (`veh_set_engine_on_h(&h, 1, 1, 0)`) or clear `veh_keep_engine_on_abandoned_h(&h, 0)` or write neutral `veh_ci_store` once (if `carinput` was ever active).
6. **Non-road vehicles (planes, helicopters, boats, trains) get road `TASK_VEHICLE_DRIVE_WANDER`:** Passing driving style `786_603` (`0xC00AB`) to `TASK_VEHICLE_DRIVE_WANDER` on an aircraft or boat does not pilot it safely; check `vehicle_is_road_class_safe(veh, rvas)` first.
7. **Two RVA/ABI discrepancies to verify in-game:**
   - **`task_vehicle_drive_wander` RVA mismatch:** `config/rvas.json:645` has `0x044DA6E0` (called with 5 args `(&ped_h, &veh_h, speed, 0.0, driving_style)` at `src/hook.rs:21699–21706`), while `docs/research/traffic/rvas-proposed.json:37, 493–498` verified native `TASK::TASK_VEHICLE_DRIVE_WANDER` (`0x62CC82FFB7FEBD6A`, handler `0x044C9430`) → impl **`0x01B7E0E0`** (`docs/research/traffic/NOTES.md:547–549` notes both exist; `0x044DA6E0` is the trainer's autopilot entry). **[UNVERIFIED — Test C1]:** Verify in-game that `0x044DA6E0` vs `0x01B7E0E0` actually makes an adopted traffic driver accelerate, steer along lanes, and stop at red lights.
   - **`TASK_WANDER_STANDARD` (`0x05E52770`) heading unit:** `adopt_traffic_copy` (`src/hook.rs:37539–37544`) passes `heading` in **degrees**, whereas `GoStraightParams::final_heading` and `SET_ENTITY_HEADING` (`0x03C27550`) in `1.0.2.1` take **radians** (`docs/research/loco2/NOTES.md`). **[UNVERIFIED — Test C2]:** Verify whether `0x05E52770` expects degrees or radians (or ignores heading when `0.0` / `flags = 0`).

---

## C.3 Verified Functions, RVAs, Offsets & ABIs for Copy → Live AI

| Role | Key / Native | Verified `1.0.2.1` RVA (Handler / Impl) | Signature & Notes | Evidence |
|---|---|---|---|---|
| **Entity pop bits** | `entity_pop_flags_off` | Offset **`+0xE8`** on `CEntity` | Bits `18..21` = current pop (`0x3C0000`), bits `22..25` = previous pop (`0x3C00000`). Ambient random = **`5`**, `POPTYPE_PERMANENT` = **`6`**, `POPTYPE_MISSION` = **`7`**. Shift prev pop into bits `22..25` as `entity_set_pop_from_params` (`0x00F3DEB0`) does. | `docs/research/traffic/rvas-proposed.json:86–89, 523–582`; `src/hook.rs:34785–34819` |
| **Read pop / mission test** | `ENTITY::GET_ENTITY_POPULATION_TYPE` / `IS_ENTITY_A_MISSION_ENTITY` | `0x03C0A5A0` → **`0x03C2FD10`** / `0x03C0D820` → **`0x020843F0`** | `(*const ScriptHandle) -> u32 / bool` (mission = internal pop `6` or `7`). | `docs/research/traffic/rvas-proposed.json:9, 11, 331–354` |
| **Mission owner setter** | `ped_set_mission_owner` | **`0x00CDD5B0`** | `(u64 ped, u32 owner)` — called with `6` at ped spawn (`src/hook.rs:34278`). **[UNVERIFIED — Test C3]:** Check whether passing `0` clears mission ownership cleanly without `scrThread` TLS. | `config/rvas.json:695`; `src/hook.rs:34275–34279` |
| **Release to game cleanup** | `ENTITY::SET_PED_AS_NO_LONGER_NEEDED` (+ `SET_VEHICLE_AS_NO_LONGER_NEEDED` / `SET_ENTITY_AS_NO_LONGER_NEEDED`) | Impl **`0x01556AED`** (`SET_PED_AS_NO_LONGER_NEEDED` — zeros 16 B handle!) | **VISE ABI warning (`vise/NOTES.md:218`):** executes `vmovups [rsi], xmm0` — **zeros 16 bytes** at the handle out-pointer! Must pass `&mut ScriptHandle` (`#[repr(C, align(16))]`). Also check whether `SET_*_AS_NO_LONGER_NEEDED` requires `scrThread` TLS (`0x00A54D90`) like `SET_ENTITY_AS_MISSION_ENTITY` (`0x01852B70`) does! **[UNVERIFIED — Test C3]** | `docs/research/vise/NOTES.md:218`; `docs/research/traffic/NOTES.md:576–578` |
| **Clear event blocking** | `PED::SET_BLOCKING_OF_NON_TEMPORARY_EVENTS` | `0x04BD5CB0` → **`0x013CE0A0`** | `(*const ScriptHandle ped, u8 block)` — pass **`0`** so AI reacts to traffic/threats again. | `config/rvas.json`; `docs/research/traffic/rvas-proposed.json:42, 373–378` |
| **Clear keep-task flag** | `PED::SET_PED_KEEP_TASK` | `0x04BD95E0` → **`0x02144690`** | `(u64 ped, u8 keep)` — pass **`0`** on handoff (currently skipped in `set_traffic_person_inert(..., false)`!). | `config/rvas.json:1018`; `docs/research/traffic/rvas-proposed.json:41, 421–426` |
| **Clear copy tasks** | `TASK::CLEAR_PED_TASKS` / `TASK::_CLEAR_PED_TASKS_ADVANCED` | `0x044BD630` → **`0x044F7490`** / `0x044BD540` → **`0x044F74C0`** | `(*const ScriptHandle)` / `(*const ScriptHandle, 0, 1, 0, 0)`. Clears residual `TASK_GO_STRAIGHT_TO_COORD` cleanly before wander. | `config/rvas.json:632, 1047`; `docs/research/vise/NOTES.md:64` |
| **Seat ped into driver seat** | `set_ped_into_vehicle_direct` / `PED::SET_PED_INTO_VEHICLE` | `rvas.fn_set_ped_into_vehicle_direct` / `0x04BF8EA0` → **`0x04C03010`** | `(CPed*, CVehicle*, find_any_pass=0, internal_seat)` with `internal_seat = resolve_driver_seat_idx(veh)` (`get_veh_seat_mgr` `0x04EB3780` `+0x40`). | `src/hook.rs:16955, 17010–17016`; `docs/research/traffic/rvas-proposed.json:43` |
| **Ensure engine ON / auto-off** | `VEHICLE::SET_VEHICLE_ENGINE_ON` / `SET_VEHICLE_KEEP_ENGINE_ON_WHEN_ABANDONED` | `0x04A93160` → **`0x01B8A8E0`** / `0x04A93B50` → `rvas.fn_veh_keep_engine_on_abandoned_h` | `(&h, 1, 1, 0)` (allow normal autostart) and `(&h, 0)` (don't keep engine running if abandoned later). | `docs/research/sync-state/rvas-proposed.json:28`; `src/hook.rs:3380–3386` |
| **Release `carinput` override** | `veh_ci_store` | **`0x01631990`** | `(u32 veh_id, u64 key64, const CiValue* /*align 16*/, u32 0x20000)` — write neutral `{0, 0, 0, 0}` once if `carinput` was active, so `ci_resolve` (`0x051D7610`) clears latched/stale values and AI writers (`0x0185DAC0`) take over next frame. | `docs/research/carinput/NOTES.md` §3–5 (`src/hook.rs:3210, 3512`) |
| **Clear damage proofs** | `call_damage_proof(false)` | `rvas.fn_set_entity_proofs` (6 bools all `0`) | Clears bullet/fire/explosion/collision/melee/drown invincibility set during spawn. | `src/hook.rs:36106, 36313` |
| **Autonomous car driving** | `TASK::TASK_VEHICLE_DRIVE_WANDER` | Trainer key **`0x044DA6E0`**; native handler `0x044C9430` → **`0x01B7E0E0`** | `(&ped_h, &veh_h, speed_mps /*12..20*/, 0.0, driving_style /*786_603 = 0xC00AB normal*/)`. | `config/rvas.json:645`; `docs/research/traffic/NOTES.md:547–549`; `src/hook.rs:21682–21709` |
| **Autonomous ped walking** | `TASK::TASK_WANDER_STANDARD` / `TASK::_TASK_WANDER_WITH_FLAGS` | `0x044CA780` → **`0x05E52770`** / `0x044CA840` → *(impl unextracted)* | `(&ped_h, f32 heading, i32 flags=0)`. | `config/rvas.json:1020`; `docs/research/traffic/rvas-proposed.json:38, 76, 499–504` |
| **Safe deferred deletion fallback** | `destroy_entity_checked` (`ped_delete_record` `0x04E59150`, `veh_delete_record` `0x04DB6340`, `destroy_entity`) | `0x04E59150` / `0x04DB6340` | Safety-net fallback if native ambient culling still ignores demoted copies past `ADOPTED_DROP_M` (200 m). | `docs/research/traffic/NOTES.md` §2.7; `src/hook.rs:37550–37576` |

---

## C.4 Complete Step-by-Step Handoff Recipes for MP2

### Recipe 1: Vehicle Copy → Live Autonomous AI

1. **Validate liveness & class:** Confirm `is_entity_live_in_pool(vehicle_pool, veh)` and `veh != cur_veh`. Check `vehicle_is_road_class_safe(veh, rvas)` (`veh_type ∈ {0, 2, 7}`, `veh_class_byte <= 6`).
   - *If non-road (plane, heli, boat, train):* Do **not** issue `TASK_VEHICLE_DRIVE_WANDER`! Either keep parked/drifting if stationary on ground/water, or schedule safe fade + `destroy_entity_checked` when out of sight (or, for MP2 aircraft AI later, wire `TASK_HELI_MISSION` / `TASK_PLANE_MISSION` / `TASK_BOAT_MISSION`).
2. **Release network driving overrides:**
   - Stop calling `drive_coop_car` / `drive_coop_car_by_inputs` on `veh`.
   - If `carinput` was active, write neutral inputs once (`veh_ci_store` `0x01631990`) and call `veh_keep_engine_on_abandoned_h(&vh, 0)`.
   - Clear invincibility: `call_damage_proof(base, rvas, veh, false)`.
3. **Demote population & mission ownership:**
   - Rewrite `entity+0xE8` bits 18–21 from `6`/`7` → **`5`** (`POPTYPE_RANDOM_WANDER`, shifting previous pop into bits 22–25 via `write_entity_pop`).
   - If **Test C3** confirms `SET_VEHICLE_AS_NO_LONGER_NEEDED` is `scrThread`-free (or finds the inner owner-clearing helper for `params+0x644`), call it with a 16-byte-aligned `ScriptHandle` so the engine's ambient culler reclaims the car naturally at distance. Otherwise keep `check_adopted_traffic` (`ADOPTED_DROP_M = 200 m`) as a bounded safety net.
4. **Branch on parked vs moving (`tflag::PARKED` or `speed < 0.5 m/s && driver == 0`):**
   - **Parked car (`driver == 0`):** Leave engine off, leave parked, done — game treats it as an ambient parked car.
   - **Moving / driven car:**
     - If `driver == 0` (or `driver` not live in `ped_pool`): spawn a driver ped right now (`create_ped_direct` with `params+0x04 = 5`, `params+0x08 = 0` — born ambient, not mission! — or `spawn_traffic_person` followed by Step 5), unlock doors, and warp into `resolve_driver_seat_idx(veh)` via `warp_any_ped_into_vehicle`.
     - If `driver` is live: verify seated in driver seat (`read_vehicle_seats`); run **Ped AI Restoration** on `driver`:
       - `write_entity_pop(driver, 5)` + clear mission owner (Test C3).
       - `call_damage_proof(driver, false)`.
       - `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS(&dh, 0)` (`0x013CE0A0`).
       - **`SET_PED_KEEP_TASK(driver, 0)` (`0x02144690`)** *(fixes current bug!)*.
       - `CLEAR_PED_TASKS(&dh)` (`0x044F7490`).
     - Ensure vehicle engine is running (`veh_set_engine_on_h(&vh, 1, 1, 0)`, `0x01B8A8E0`) and handbrake is off (`veh_ci_store` neutral or `SET_VEHICLE_HANDBRAKE(&vh, 0)`).
     - Issue **`TASK_VEHICLE_DRIVE_WANDER`** (`0x044DA6E0` or verified `0x01B7E0E0`, `speed = current_speed.clamp(10.0, 22.0)`, `driving_style = 786_603`), preserving the car's current velocity so there is zero frame-0 braking hitch!

### Recipe 2: Pedestrian Copy → Live Autonomous AI

1. **Validate liveness & death state:** Confirm `is_entity_live_in_pool(ped_pool, ped)`. If already dead (`is_ped_dead_safe`), only demote pop → `5` + clear mission owner + leave corpse for natural cleanup (do not task a corpse!).
2. **Restore visibility & movement state:**
   - If `hidden_for_vehicle`, restore alpha (`reset_entity_alpha`) and collision (`set_entity_collision(ped, 1, 1, 1)`).
   - Reset locomotion move-rate override (`apply_loco_move_rate(..., None)` so `[loco+0x1D1C]` returns to `1.0`).
   - Clear damage proofs (`call_damage_proof(ped, false)`).
3. **Demote population & mission ownership:**
   - `write_entity_pop(ped, 5)` (`POPTYPE_RANDOM_WANDER`).
   - Clear mission owner `6` (`ped_set_mission_owner(ped, 0)` or `SET_PED_AS_NO_LONGER_NEEDED(&mut aligned_h)` once verified in **Test C3**).
4. **Restore AI autonomy & issue wander:**
   - `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS(&h, 0)` (`0x013CE0A0`).
   - **`SET_PED_KEEP_TASK(ped, 0)` (`0x02144690`)**.
   - `CLEAR_PED_TASKS(&h)` (`0x044F7490` — clears residual `TASK_GO_STRAIGHT_TO_COORD`).
   - If not ragdolling, issue **`TASK_WANDER_STANDARD(&h, heading, 0)` (`0x05E52770`)** (using verified heading unit from **Test C2**).

---

## C.5 Risks & In-Game Verification Plan (Part C)

| Risk | Impact | Mitigation / In-Game Test |
|---|---|---|
| **Population hold still active (`caps = 0`) during handoff** | If adopted entities are demoted to `pop = 5` *while* `step_population_hold` still holds ambient caps at `0` (e.g. a 1-frame ordering race), GTA's ambient culler immediately deletes them (`popin/NOTES.md` M2)! | Always release `step_population_hold` (`caps → 1.0`, `budget → saved`) **before** demoting adopted copies to `pop = 5`. Verify ordering in MP2's ownership-handoff tick. |
| **Mission owner (`6`) leaks pool slots or blocks ambient culling** | Without clearing mission owner `6` (from `submit_vehicle_create` `+0x644 = 6` and `ped_set_mission_owner(ped, 6)`), GTA never auto-despawns adopted entities, forcing `ADOPTED_DROP_M = 200 m` manual reaping — and if unmanaged, exhausts `0x01642A80` pool headroom (Part A Rank 1!). | **[UNVERIFIED — Test C3]:** On an adopted ped & car: (a) test `ped_set_mission_owner(ped, 0)` (`0x00CDD5B0`), (b) test `SET_PED_AS_NO_LONGER_NEEDED` (`0x01556AED`) & `SET_VEHICLE_AS_NO_LONGER_NEEDED` (16-byte-aligned handle, check for `scrThread` TLS null-deref!), then move 250 m away with `check_adopted_traffic` disabled and verify whether the game engine culls them automatically within 30 s. |
| **`task_vehicle_drive_wander` `0x044DA6E0` vs `0x01B7E0E0` & initial braking** | Wrong RVA or missing engine-on / handbrake-off causes adopted cars to slam on brakes and stall in traffic. | **[UNVERIFIED — Test C1]:** Adopt 5 moving traffic copies (with `SET_PED_KEEP_TASK(0)` + `CLEAR_PED_TASKS` + `veh_set_engine_on_h(1,1,0)`), compare `0x044DA6E0` vs `0x01B7E0E0`, and observe for 60 s: smooth lane-following, traffic-light stops, horn/swerve reactions, and panic-flee when a shot is fired nearby. |
| **`TASK_WANDER_STANDARD` (`0x05E52770`) heading unit** | Passing degrees to a radian function causes peds to spin to a random direction on adoption. | **[UNVERIFIED — Test C2]:** Adopt a pedestrian facing East (`90°` / `1.57 rad`) and test `0x05E52770` with `90.0` vs `1.57` vs `0.0`; observe whether the ped continues walking straight or turns abruptly. |
| **Driverless moving car at handoff** | Spawning a driver ped synchronously on the exact handoff frame can fail if the driver model isn't loaded (`traffic_model_ready == None`). | Fall back to any already-resident ambient ped model (e.g. a cached resident civilian `fwModelId` from `ped_pool`) so a moving car never stalls driverless while waiting to stream a specific driver skin. |
| **Re-following / re-handover thrash** | In current co-op (`src/coop/traffic.rs:1714–1721`), flipping `Solo → Follower` immediately destroys all adopted copies (mitigated partly by `adopted_hold` rescue at `src/coop.rs:1751–1800`). In MP2's per-vehicle ownership transfer, an entity handed to AI when its owner leaves should seamlessly become eligible for ownership transfer again if another player approaches it. | In MP2, give every entity a deterministic `net_id` and keep adopted entities in a short-lived `local_ai` registry (just like `adopted_hold`) so if a peer enters range within grace, the car is claimed in place without despawn/respawn pop-in. |
| **Double-free crash on manual fallback deletion** | Calling raw `destroy_entity` on an adopted ped whose delete record was already torn down by the game's ambient culler crashes `ped_remove_step1` (`docs/research/traffic/NOTES.md` §2.7). | Every safety-net deletion past `ADOPTED_DROP_M` **must** go through `destroy_entity_checked` (`ped_delete_record` `0x04E59150`, `veh_delete_record` `0x04DB6340`, `RemovalBook`), never raw `fn_destroy_entity`. |
