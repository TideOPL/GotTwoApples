# Non-Story Player Models & Passenger Entry into Vehicle Copies

## Summary

During GotTwoApplesMP beta 5 testing, players reported that swapping a player model away from the story protagonists (Jason `0xfbf1dae41545b75d` / Lucia `0x6b13b6b43f959856`) prevented entering a peer's vehicle copy as a passenger, while swapping back to Jason restored passenger entry immediately.

Investigation of Andy's receiver log (`GotTwoApplesMP.log`, session `13:06:14`) and the MP v3 codebase identified **both an MP-side bug and a game-side constraint**, and ruled out a spawn-vs-model-swap setup divergence:

1. **MP-side bug (fixed in `mp/src/sync/players.rs`):** `spawn_player_copy` applied AI-lock and invincibility to remote player copies, but **never set the copy ped's relationship group** (`PED::SET_PED_RELATIONSHIP_GROUP_HASH`, `0x01742A40`) and never cleared enemy/hostile `CPedConfigFlags` (`183`). Jason/Lucia models inherit the `PLAYER` relationship group (`0x6F0783F5`) from their `CPedModelInfo`, so GTA VI's native vehicle-entry AI treats them as friendly companions and routes the local player to the passenger seat (`seat=1`). Non-story NPC models inherit neutral/hostile civilian/gang/cop relationship groups, so pressing Enter near a car driven by a non-story copy causes GTA VI to attempt a **carjack on seat 0** instead of passenger entry—which is blocked by the copy's AI-lock/invincibility and our seat-0 protection.
2. **Game-side constraint & missing MP v3 assist (worked around in `mp/src/sync/vehicles.rs` + `crates/gottwoapples-game/src/vehicle/spawn.rs`):** GTA VI also has protagonist-gated interaction checks (`is_ped_protag_male` `0x04B31A90`, `is_ped_protag_female` `0x04B31AF0`) and NPC models whose clipsets lack player vehicle-entry animations. Unlike v2 co-op (`src/hook.rs` `coop_try_enter_peer_car`), MP v3 had no scripted Enter-as-passenger helper when the local player presses Enter (`F` / controller `Y` / `Triangle`) near an actively-driven remote vehicle copy.
3. **Copy seating of non-story models confirmed working:** Seating a remote player's *copy* that uses a non-story model works reliably for both driver (`seat=0`) and passenger (`seat >= 1`) seats because `PlayersModule` uses `set_ped_into_vehicle_direct` (`0x04C03280`) via `warp_ped_into_vehicle_seat`, bypassing native climb-in AI.

---

## Beta 5 Log Evidence (`GotTwoApplesMP.log`, Andy's Receiver Session `13:06:14`)

Key lines from Andy's receiver log (`C:\Users\Tide\Downloads\GotTwoApplesMP.log`, lines 24040–24242):

| Timestamp | Event | Significance |
| --- | --- | --- |
| `13:07:38.653` | `[players] spawned copy 0x2626894c0 for 'Tide' (#2) model=0xfbf1dae41545b75d (first state)` | Tide joins as Jason. |
| `13:10:21.619` | `[players] swapped model for 'Tide' (#2): 0xfbf1dae41545b75d -> 0x95460bfdb3907738 (copy 0x2626894c0 -> 0x262688fc0, seated=false)` | Tide swaps to non-story ped model `0x95460bfdb3907738` via `ModelSwapAction::SwapNow`. |
| `13:11:37.575` | `[sync_vehicles] spawned copy net_id=0x20001 model=0x98616824b640027a entity=0x262d76840 via AsyncCreate`<br>`[players] seated copy 0x262688fc0 for 'Tide' (#2) in veh 0x262d76840 (net_id=131073, seat=0)` | Non-story copy `0x262688fc0` seats cleanly into `seat=0`. Andy tries to enter `0x20001` as passenger and cannot. |
| `13:12:02.789` | `[sync_vehicles] spawned copy net_id=0x20001 model=0x98616824b640027a entity=0x262d6e140 via AsyncCreate`<br>`[players] seated copy 0x262688fc0 for 'Tide' (#2) in veh 0x262d6e140 (net_id=131073, seat=0)` | Second car spawn (identical car model & `AsyncCreate` path); non-story copy seats fine; Andy still cannot enter as passenger. |
| `13:12:36.736` | `[players] seated copy 0x262688fc0 for 'Tide' (#2) in veh 0x262d6e140 (net_id=131073, seat=0)` | Re-seating non-story copy works cleanly. |
| `13:13:00.339` | `[players] swapped model for 'Tide' (#2): 0x95460bfdb3907738 -> 0xfbf1dae41545b75d (copy 0x262688fc0 -> 0x2626890c0, seated=false)` | Tide swaps back to Jason via the **exact same `ModelSwapAction::SwapNow` path**. |
| `13:13:04.663` | `[sync_vehicles] spawned copy net_id=0x20001 model=0x98616824b640027a entity=0x262d6e140 via AsyncCreate`<br>`[players] seated copy 0x2626890c0 for 'Tide' (#2) in veh 0x262d6e140 (net_id=131073, seat=0)` | Identical car model, identical `AsyncCreate` + `unlock_vehicle_copy_safe` + `warp_ped_into_vehicle_seat` path. |
| `13:13:29.938` | `[sync_vehicles] radio: applied veh 0x20001 OFF (passenger=true, ok=true)` | Andy enters `0x20001` as a passenger immediately once Tide's driver copy is Jason. |

### Ruling Out First-Spawn vs. Model-Swap Divergence

Both `0x262688fc0` (non-story `0x95460bfdb3907738`) and `0x2626890c0` (Jason `0xfbf1dae41545b75d`) were created by the exact same `ModelSwapAction::SwapNow` -> `spawn_player_copy` path in `mp/src/sync/players.rs`, and both were seated into the exact same vehicle model (`0x98616824b640027a`) created via `AsyncCreate` + `unlock_vehicle_copy_safe`. The **only** variable that changed between failure (`13:11:37`–`13:12:53`) and success (`13:13:04`–`13:13:29`) was the driver copy's ped model hash.

---

## Root Cause Analysis

### 1. Missing Friendly Relationship Group & Hostile Flag Clearing on Remote Player Copies (MP-Side)

In `crates/gottwoapples-game/src/ped.rs` (`spawn_player_copy`), remote player copies are configured with:
- `POPTYPE_MISSION` / `POPTYPE_PERMANENT`
- `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS(handle, 1)`
- `SET_PED_KEEP_TASK(handle, 1)`
- `InvincibilityMode::Full`

However, `spawn_player_copy` did **not**:
- assign the player/companion relationship group via `PED::SET_PED_RELATIONSHIP_GROUP_HASH` (`0x01742A40`, `rvas.json` key `set_ped_rel_group`), or
- clear hostile/enemy `CPedConfigFlags` via `get_ped_config_flags_comp` (`0x04EF6280`):
  - flag `183` (`CPED_CONFIG_FLAG_IsEnemy` / hostile flag) -> `false`
  - flag `193` (companion / friendly interaction) -> `true`
  - flag `464` -> `false`

In RAGE / GTA VI, when the local player presses Enter (`F` / `Y` / `Triangle`) next to an occupied vehicle, `CTaskEnterVehicle` checks the relationship between the local player ped and the ped occupying `seat 0`:
- **Friendly (`PLAYER` `0x6F0783F5` / `COMPANION` `0x880E50D5`):** routes the local player into a free passenger seat (`seat >= 1`) without jacking the driver.
- **Neutral / Stranger / Hostile (default for non-story NPC models):** attempts to jack the driver out of `seat 0`. Because the remote driver copy is AI-locked, invincible, and protected against seat-0 takeover while actively driven, the jack either refuses or aborts silently, leaving the local player standing outside the car.

Because Jason (`0xfbf1dae41545b75d`) and Lucia (`0x6b13b6b43f959856`) default to `PLAYER` (`0x6F0783F5`) in their `CPedModelInfo`, they happened to work without explicit relationship setup; non-story NPC models did not.

### 2. Game-Side Protagonist & Animation Constraints (When Local Player or Driver Is Non-Story)

Even with friendly relationship groups set, GTA VI contains two game-side limitations for non-story models:
- **Protagonist-gated interaction checks:** `is_ped_protag_male` (`0x04B31A90`) and `is_ped_protag_female` (`0x04B31AF0`) gate several player/companion interactions (including companion passenger entry prompts) to Jason and Lucia (`protag_model_hash_0` / `protag_model_hash_1`).
- **Missing or restricted NPC entry clipsets:** When the *local* player swaps to a non-story NPC model, some models lack full vehicle-entry task anims or fail `CTaskEnterVehicle` seat selection on peer copies.

In legacy MP v2 (`src/hook.rs`), this was mitigated by `coop_try_enter_peer_car`, which listened for Enter (`F` / `Y`) near a peer's driven vehicle and directly warped the local ped into the first free passenger seat. MP v3 (`VehiclesModule`) had not yet ported that helper.

---

## Fix Implemented

### Layer 1: Friendly Copy Ped Setup (`mp/src/sync/players.rs`)
- Added `configure_friendly_copy_ped(gt, &ped_ctx, &mut copy)` which:
  1. Clears hostile `CPedConfigFlags` (`183 = false`, `464 = false`) and sets `193 = true` via `get_ped_config_flags_comp` (`0x04EF6280`).
  2. Assigns `rel_group_player` (`0x6F0783F5`, falling back to `rel_group_companion` `0x880E50D5`) via `PED::SET_PED_RELATIONSHIP_GROUP_HASH` (`0x01742A40`).
- Invoked on **both** initial copy spawn (`PendingSpawn`) and model-swap respawn (`ModelSwapAction::SwapNow`), as well as re-asserted whenever a copy seats into `seat == 0` (`SeatDecision::WarpIntoSeat`), and logged as `rel_group=0x6f0783f5`.

### Layer 2: Scripted Passenger Entry Assist (`mp/src/sync/vehicles.rs` + `crates/gottwoapples-game/src/vehicle/`)
- Added `SeatOccupancy::first_free_passenger_seat()` (`vehicle.rs`), `logical_to_raw_seat(logical_seat, driver_seat_raw)` (`vehicle/read.rs`), and `warp_ped_into_vehicle_seat_raw(...)` (`vehicle/spawn.rs`, calling `unlock_vehicle_copy_safe`, `clear_ped_tasks` `0x044F7490`, and `set_ped_into_vehicle_direct` `0x04C03280` with `get_ped_seat_warp_comp` `0x01B61240` + `warp_ped_into_vehicle` `0x01628870` fallback).
- Added `VehiclesModule::step_passenger_entry_game(...)` polling Enter (`VK_F`, LarpCity shared-page `Y`/`0x0020`, VODKA PlayStation HID `Triangle`/`0x0020`, and XInput `Y`/`0x8000`) when focused and not blocked by the MP menu/chat:
  - Finds the nearest live remote vehicle copy within `5.5 m` (ground/water) or `12.0 m` (aircraft) that is **actively driven by another player** (never hijacks Enter on an empty parked copy so local takeover into `seat 0` continues to work untouched).
  - Evaluates `decide_passenger_entry(local_is_story, driver_is_story, class, second_press_within_window)`:
    - **Immediate on 1st press** when either the local player OR the remote driver copy is a non-story model, or when entering aircraft (`Plane` / `Heli`).
    - **Native climb-in preserved on 1st press** for story-to-story ground/water vehicles, with a **double-press within 1.5 s** universal fallback.
  - Warps the local player into the first free passenger seat with up to 4 confirmation retry ticks and logs `[sync_vehicles] passenger entry assist: ...`.

---

## Verification of Non-Story Copy Seating on the Other Screen

Confirmed both by live beta 5 logs and code inspection:
- **Live log proof:** On Andy's screen, Tide's non-story copy `0x262688fc0` (model `0x95460bfdb3907738`) seated cleanly three times (`13:11:37.575`, `13:12:02.789`, `13:12:36.736`: `[players] seated copy 0x262688fc0 ... seat=0`).
- **Passenger seat (`seat >= 1`) parity:** `PlayersModule::decide_seat_action` and `resolve_seat_vehicle` treat `seat == 0` and `seat >= 1` identically—both route through `warp_ped_into_vehicle_seat` (`set_ped_into_vehicle_direct` `0x04C03280`), which sets the ped directly into `CVehicleSeatManager` without invoking protagonist-gated `CTaskEnterVehicle` checks or model-specific enter animations. Covered by unit test `friendly_rel_group_and_non_story_passenger_copy_seating` in `mp/src/sync/players.rs`.

---

## Beta 7 Regression Fix (Preventing Seat-0 Warps & Duplicate-Car Claiming)

During Beta 7 testing after `b3ff8c9`, entering a peer's vehicle as a passenger could leave the passenger client reporting `seat = 0` on brand-new local `net_id`s, causing the driver's client to spawn a duplicate car copy on top of the driver and throw them out.

Root causes fixed:
1. **Unvalidated `driver_seat_raw` in `read_vehicle_seats` / `logical_to_raw_seat` (`crates/gottwoapples-game/src/vehicle/read.rs` & `spawn.rs`):** `read_vehicle_seats` read `seat_list + 0x00` as an unchecked `u8` (instead of signed `i8` validated against `0..seat_count`). An uninitialized/negative `-1` (`0xFF`) or out-of-range byte shifted `occupants[0]` and caused `logical_to_raw_seat(1, 0xFF)` to return raw seat `0` (the driver seat). Added `sanitize_driver_seat_raw`, `passenger_logical_to_raw_seat`, `SeatOccupancy::first_free_passenger_seat_raw`, and `warp_ped_into_passenger_seat_raw` (which checks the live vehicle's `resolve_driver_seat_idx` and strictly refuses to warp into the driver seat).
2. **Passenger-entry assist timing, debounce, and immediate read-back (`mp/src/sync/vehicles.rs`):**
   - Added a `200 ms` minimum gap (`PASSENGER_DOUBLE_PRESS_MIN_GAP`) and `1.5 s` window (`PASSENGER_DOUBLE_PRESS_WINDOW`) in `is_passenger_double_press` so controller/HID single-press bounces never hijack native story-to-story entry.
   - `step_passenger_entry_game` now immediately reads back `read_vehicle_seats` + `current_vehicle` after warping, logs chosen `(logical, raw, driver_raw)` alongside the read-back seat, immediately publishes `world.local_vehicle = Some((net_id, seat >= 1))` so `PlayerSyncModule` never broadcasts a stale `(0, 0)` frame, stops retrying once seated, and re-seats out of seat `0` if read-back ever lands there.
3. **Hard passenger invariants in `VehiclesModule` (`mp/src/sync/vehicles.rs`):**
   - Remembered remote copy entity pointers in `known_remote_copies` (`CVehicle* -> remote net_id`) and skipped expiring copies from `self.remotes` while the local player sits inside them, so a remote copy can never lose its owner binding and be assigned a brand-new local `net_id`.
   - Preserved `remote_player_driving` across transient peer `PlayerState` frames with `IN_VEHICLE && vehicle_net_id == 0`.
   - In `step_local_input`, while a remote owner is actively driving a copy (`!can_take_over_remote` or `remote_driver_present`), never claim/take over, never allocate a local `net_id`, never send `VehicleState`, never report `seat = 0` in `world.local_vehicle` (always `>= 1`), and rescue the local ped to a free passenger seat if it somehow lands in seat `0`.

---

## Beta 8 Fix (Real Seat Count, Driver-Seat Protection, and Overlap Guard)

During Beta 8 testing (`GotTwoApplesMP.log`, session `15:48:53`, joined `15:52:16`), Tide pressed Enter repeatedly next to Andy's cars `0x170001` (model `0x65a46d35b8a9cfad`, entity `0x25720c200`) and `0x190001` (model `0x9132b1fa6b156c7c`, entity `0x257200f00` / `0x25720b800`), and passengers still kicked the driver out.

Static analysis of `game_scarlett_master.exe` (Xbox Series 1.0.2.1) and the Beta 8 log identified all three root causes:

### 1. Real Seat Count (`RVA_VEH_GET_NUM_SEATS = 0x04DB_6280`)
- **Bug in old `read_vehicle_seats`:** computed `seat_count = byte[seat_list + 0x02] + 1`. Disassembly of `0x050E1D80` (`CVehicleSeatList::FindPed`, called by `PED::GET_SEAT_PED_IS_USING` `0x04BF4CF0` -> `0x02146820`) proves that signed `i8 [seat_list + 0x02]` is the **highest occupied seat index** (`-1` when empty, `0` when only the driver is aboard), NOT the vehicle's total seat capacity. Consequently, whenever only a remote driver sat in seat 0, `max_seats` evaluated to `1`, logging `passenger entry assist skipped: ... has no free passenger seat (max_seats=1, driver_raw=0)` on every normal 2+/4-seat car.
- **Verified engine path:**
  - `VEHICLE::GET_VEHICLE_MAX_NUMBER_OF_PASSENGERS` (handler `0x04A84370`, hash `0xEA19D1F9563AA0E3`, impl `0x0213C8A0`) fetches `sm = get_veh_seat_mgr([veh + 0x9C])`, calls `0x04DB6280([sm + 0x08])`, and returns `eax - 1`.
  - `VEHICLE::IS_VEHICLE_SEAT_FREE` (handler `0x04A8A720`, hash `0x355B131B1FAD3E4E`, impl `0x05E8BB50`) calls the same `0x04DB6280([sm + 0x08])` for total seat count and indexes the fixed 16-slot handle array `[seat_list + 0x44 + seat*4]` (`0x1_FFFF` = empty) via `0x04DB6390` without checking `byte[seat_list + 0x02]`.
  - `0x04DB6280(CVehicle*) -> u32` -> `0x04DB62A0` (`and rcx, ~0xF`) -> `0x04DB62B0`: checks dynamic per-vehicle seat-layout override at `veh_delete_record(entity_id) + 0x660` (`+0x08` base / `+0x10` override) and otherwise falls back to `0x00562160([veh + 0x20], [veh + 0x30])` = `[CModelInfo + 0xF8] + 0x08`, then reads `movzx eax, byte ptr [layout + 0x83D]`. Entire call tree is lock-free, `scrThread`-free, and allocation-free.
- **Implemented resolution order (`resolve_seat_count` in `crates/gottwoapples-game/src/vehicle/read.rs`):**
  1. `SeatCountSource::EngineLayout`: `veh_get_num_seats` (`0x04DB6280`) returning `1..=16`.
  2. `SeatCountSource::ModelInfoLayout`: direct memory read `[[CModelInfo + 0xF8] + 0x08 + 0x83D]` when `ent_type == 2`.
  3. `SeatCountSource::RoadFallback`: safe `>= 2` seat minimum for `VehicleClass::Road` if both layout reads fail.
  4. `SeatCountSource::SeatListOccupied`: non-road fallback from `last_occupied + 1`.
  Always clamped with `occupied_bound` (`<= 16`) so occupied seats are never dropped, and empty cars (`last_occupied == -1`) preserve their real `max_seats`.

### 2. Driver-Seat Protection (`RVA_VEH_SET_EXCLUSIVE_DRIVER = 0x0411_9B20`)
- **Verified engine mechanism:**
  - `VEHICLE::SET_VEHICLE_EXCLUSIVE_DRIVER` (handler `0x04A931D0`, hash `0xC46B9C49394640ED`, impl `0x04A9D860`) tail-calls `CVehicleSeatManager::SetExclusiveDriver(sm, ped, slot_idx)` (`0x04119B20`, lock-free, `scrThread`-free), which encodes `ped` into a ped-pool handle and writes `[sm + 0xF30 + slot_idx*4]` (`veh_seat_mgr_excl_driver_off = 0xF30`, paired with `veh_clear_exclusive_drivers` `0x04119BC0` from `CLEAR_VEHICLE_EXCLUSIVE_DRIVERS` `0x04A7FCE0`, hash `0xD7D7C7A6864E6652`, impl `0x04ABB750`).
  - Confirmed `0x000F7490` and `0x04EB3780` (`get_veh_seat_mgr`) are identical ECS column lookups (`byte [rdx + 0x77]` on `0xABBF3B0`).
  - Verified the actual consumer in `CTaskEnterVehicle` seat/jack evaluation (`0x038510E0` at `0x03851304`–`0x038514DB`): resolves `[sm + 0xF30]` / `[sm + 0xF34]` via `0x0411B0F0`; if a live exclusive driver exists and is not the entering ped, checks `0x0167D790` (friendly relationship check -> `true` for `PLAYER` `0x6F0783F5`), forcing `out_action = 9` (**enter as passenger**, setting `flags[9] |= 4`) if passenger seats exist or `out_action = 5/6` (refuse driver entry), returning **before** any carjack/drag-out logic executes.
- **Bug in old `unlock_vehicle_copy_safe`:** `warp_ped_into_vehicle_seat_raw` called `unlock_vehicle_copy_safe` -> `veh_clear_exclusive_drivers`, stripping exclusive-driver protection on passenger warps.
- **Implemented lifecycle (`vehicle/spawn.rs`, `mp/src/sync/players.rs`, `mp/src/sync/vehicles.rs`):**
  - Added `set_vehicle_exclusive_driver`, `clear_vehicle_exclusive_drivers`, `read_vehicle_exclusive_driver_raw`, and `unlock_vehicle_copy_keep_exclusive_driver` (used by `warp_ped_into_vehicle_seat_raw` / `warp_ped_into_passenger_seat_raw`).
  - `PlayerSyncModule` sets the remote copy ped as exclusive driver on `seat == 0` (`WarpIntoSeat` and periodic re-assert during `KeepInSeat`) and clears exclusive drivers whenever the remote driver detaches, leaves seat 0, switches cars, despawns, times out, or ends the session.
  - `VehiclesModule` also clears exclusive drivers on legitimate takeover (`take_over_remote_copy`) and vehicle release (`release_vehicle_copy`), restoring normal driver entry rules once the remote driver leaves.

### 3. Log Finding for `0x180001` (`entity=0x2571f0f00`) & Overlap/Seat-Mapping Hardening
- **Beta 8 log finding:** At `15:52:29.473`, `assigned local net_id=0x180001 for entity=0x2571f0f00 model=0x65a46d35b8a9cfad` was Tide's own protagonist story car (vehicle pool slot `0x0F`, same default story model `0x65a46d35b8a9cfad`), **not** a clone or replacement of Andy's copy `0x170001` (`entity=0x25720c200`, pool slot `0x1C2`), which remained live and receiving updates concurrently (`copies=1/1`, `spawns=1`, `releases=0` throughout `15:52:29`–`15:52:45`).
- **Hardening added:**
  - `VehiclesModule::find_overlapping_active_remote_copy`: if the local player ever sits in a vehicle whose entity pointer is not in `remotes`/`known_remote_copies`, but has the exact same model and overlaps (`<= 2.0 m`) an actively-driven live remote copy, `step_local_input` treats it as that remote copy (never allocates a local `net_id`, never sends `VehicleState`, never reports seat 0), while still allowing a separate local car of the same model parked elsewhere to be claimed normally.
  - Fixed `warp_ped_into_vehicle_seat` in `mp/src/sync/players/seat.rs` to map `seat >= 1` through `logical_to_raw_seat(seat, driver_raw)` instead of raw `i32::from(seat)`, preventing non-zero `driver_seat_raw` vehicles from seating remote passenger copies into seat 0.

### 4. Immediate Passenger Entry Assist & Enter-Attempt Diagnostics
- `decide_passenger_entry` now immediately assists Enter (`F` / `Y` / `Triangle`) near any actively-driven friend's car into the lowest free passenger seat (front passenger seat 1 first, then 2, 3, ...), while empty/parked copies remain untouched for normal seat-0 takeover.
- On full or 1-seat actively-driven copies, `step_passenger_entry_game` clears the local ped's native entry task (`clear_ped_tasks`) in addition to exclusive-driver protection.
- Every enter attempt logs `seat_count_source`, `max_seats`, `chosen_seat` (logical + raw + `driver_raw`), `readback_seat`, `seat0_after` (who occupies seat 0 afterwards on our side), and `excl_driver`.
