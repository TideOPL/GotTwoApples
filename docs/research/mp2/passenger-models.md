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
