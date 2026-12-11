# Vehicle Lights, Indicators, Brake Lights, and Doors — Static Proof & Session Log Diagnosis

Static analysis of `game_scarlett_master.exe` (GTA VI Xbox Series `1.0.2.1`, PE64 `ImageBase = 0x140000000`) cross-checked against the session log (`GotTwoApplesMP.log`, 26,849 lines, 5,212 `local lights raw` entries, 672 `lights applied` entries, 0 `doors applied` entries).

No edits were made to `config/rvas.json` or `src/hook.rs`. Every proposed RVA below has a verified `1.0.2.1` default in `crates/gottwoapples-game/src/vehicle.rs` while respecting explicit `rvas.json` overrides (including `"0x0"`).

---

## 1. Root Cause of the Headlight "Flash and Turn Off" Bug

### What the log showed
In `GotTwoApplesMP.log`, local player vehicles (e.g. `0x50001`, `0x10008`, `0x10012`, `0x40001`) exhibited two striking anomalies:
1. **Manual mode (`mode=1` / `mode=2`):** `state60` flipped `0x01 ↔ 0x41` roughly every ~1–2 s with `low=0 high=0 mask20=0x0`, and pressing the headlight button produced `state60=0x02 (mode=2) low=1 mask20=0x20040` for less than 1 second before snapping straight back to `state60=0x01 (mode=1) low=0 mask20=0x0`:
   ```text
   21:08:38.072 | local lights raw: net_id=0x50001 state60=0x41 (mode=1) low=0 high=0 mask20=0x0 lock28=0x0 f61=0x10 f63=0x10 entries=19 -> lights=0 high=0
   21:08:39.108 | local lights raw: net_id=0x50001 state60=0x01 (mode=1) low=0 high=0 mask20=0x0 lock28=0x0 f61=0x10 f63=0x10 entries=19 -> lights=0 high=0
   21:08:40.270 | local lights raw: net_id=0x50001 state60=0x02 (mode=2) low=1 high=0 mask20=0x20040 lock28=0x0 f61=0x10 f63=0x30 entries=19 -> lights=1 high=0
   21:08:41.301 | local lights raw: net_id=0x50001 state60=0x01 (mode=1) low=0 high=0 mask20=0x0 lock28=0x0 f61=0x10 f63=0x10 entries=19 -> lights=0 high=0
   ```
2. **Nighttime auto mode (`mode=0`, e.g. `0x40001` at `22:59:18..23:00:27`):** `mask20` alternated every ~15 frames (~0.5 s at 30 fps) between `state60=0x00 (mode=0) low=1 mask20=0x20040` and `state60=0x40 (mode=0) low=0 mask20=0x0`, causing peers to see auto headlights strobe.
3. **Nearby remote copies (`0x10001` at `21:01:26..21:01:35`):** `apply_vehicle_status` had to re-apply `lights=1 high_beams=1` every single second despite `lock28=0x200e0` being set.

### Static proof: why this happened
Disassembly of `game_scarlett_master.exe` proves:

1. **`get_veh_door_lock_comp` (`0x04E9DBE0`) is actually `CVehicleLightsComponent`, NOT a door-lock component.** (The real door-lock component getter used by `SET_VEHICLE_DOORS_LOCKED` is `0x000F7490`.)
2. **Bit `0x40` of `comp + 0x60` is NOT a player headlight toggle — it is the light-dirty flush bit:**
   - Set by `0x0006CDFA` (`or byte ptr [rdi + 0x60], 0x40`) inside the core channel writer `0x0006C4F0` whenever *any* light channel changes (headlights, brake lights, reverse lights, interior light, indicators, etc.), and also at `0x0006D5D5` and `0x04EC1BD6`.
   - Cleared on the render/flush pass at `0x04EC1244`:
     ```asm
     0x04ec1244: movzx    eax, byte ptr [rsi + 0x60]
     0x04ec1248: test     al, 0x40
     0x04ec124a: jne      0x4ec1252
     0x04ec1251: ret
     0x04ec1252: and      al, 0xbf         ; clears dirty bit 0x40
     0x04ec1257: mov      byte ptr [rsi + 0x60], al
     0x04ec125f: jmp      0x6cf40          ; rebuild/flush lights
     ```
   - On component init/stream-in (`0x04EC1519`), `or byte ptr [rdx + 0x60], 0xc0` sets both bit `0x80` (init) and bit `0x40` (dirty), producing `state60=0xc0 entries=0` on every freshly spawned vehicle.
3. **`veh_set_doors_locked_direct` (`0x04A9D2E0`) is actually `SET_VEHICLE_INTERIORLIGHT(CVehicle*, u8)`** (writes `LIGHT_HASH_INTERIOR = 0xBD3F844B` via `0x0006BE10`, which sets dirty bit `0x40`!). Real `VEHICLE::SET_VEHICLE_DOORS_LOCKED` (`0x04A92FE0`, hash `0xF8A2AA2669087595`) calls `veh_set_lock_flag` (`0x00FC4FD0` -> `0x000F7490`).
4. **`veh_door_lock_set_state` (`0x019B8030`) is actually `CVehicleLightsComponent::SetSirenState`** (calls `siren_from_byte` `0x051BA590` and writes bits `3..5` of `comp + 0x60` via `0x019B8100`).
5. **The trainer's `bypass_vehicle_immobilizer` (`src/hook.rs:29815-29894`)** — invoked **every 15 ticks (~250–500 ms)** by both `step_disable_clone_key` (`src/hook.rs:30092`, on the player's car + 6 nearest vehicles within 14 m) and `step_spawned_car_keys` (`src/hook.rs:44020`, automatically on every trainer-spawned car within 18 m) — runs while `bin\dxgi.dll` is loaded alongside `GotTwoApplesMP.dll` and performs all of the following on `CVehicleLightsComponent`:
   - Calls `0x04A9D2E0(veh, 1)` (`SET_VEHICLE_INTERIORLIGHT`, setting dirty bit `0x40` -> `0x41`/`0x40`);
   - Writes `0` to `comp + 0x20` (`OFF_VEH_LIGHTS_MASK` -> turns OFF headlights, high beams, DRL, indicators, brake lights);
   - Writes `0` to `comp + 0x28` (`OFF_VEH_LIGHTS_LOCK` -> unlocks script-locked channels on nearby copies);
   - Clears bits `0x0A` in `comp + 0x61` and `0x42` in `comp + 0x63`;
   - Calls `0x019B8030(comp, 0, 0, 0)` (`SetSirenState(0)` -> turns off sirens);
   - Runs `compute_unlocked_door_flags` (`src/hook.rs:29760`):
     ```rust
     if (old & 0x38) != 0 || (old & 7) >= 2 {
         Some((old & !0x3f) | 1)
     }
     ```
     which **forcibly overwrites `mode = 2` (headlights ON) straight back to `mode = 1` (headlights OFF)** within 15 frames of every button press!
6. **The same broken Layer 1 block existed in `crates/gottwoapples-game/src/vehicle/spawn.rs` (`unlock_vehicle_copy_safe`)**, clobbering `CVehicleLightsComponent` on every newly spawned MP copy. That copy-side bug is **fixed in this task** (now calls real `veh_set_lock_flag` `0x00FC4FD0`).

> **Note for the follow-up trainer task (`src/hook.rs`):** Fixing `src/hook.rs` was outside this task's file ownership. See §6 below for the exact changes needed in `src/hook.rs` so the trainer stops turning off the player's own headlights and so its menu headlight/door toggles use the real natives.

---

## 2. `CVehicleLightsComponent` (`0x04E9DBE0`) Layout & Bit Meanings

| Offset | Type | Meaning | Static proof |
|---|---|---|---|
| `+0x08` | `u64` | Owning `CVehicle*` (tagged, masked with `~0xF`) | `0x04EC4291` |
| `+0x20` | `u64` | **Active light-channel bitmask** (read by `_GET_LIGHTS_STATE` via `0x0006BD00` -> `0x04EC39F0`: `bt [comp+0x20], bit`) | `0x04EC39F0`, `0x0006CCAF`, `0x0006CD89` |
| `+0x28` | `u64` | **Script/override locked bitmask** (`_GET_LIGHTS_FLAG` `0x010DBDA0`; non-override `0x0006BE10` writers are rejected when bit is set) | `0x0006C58E`, `0x0006CC11` |
| `+0x60` | `u8` | **Bits `0..=2` (`& 0x07`)**: headlight switch mode (`0 = AUTO`, `1 = OFF`, `2 = ON`, `3 = special/parking`).<br>**Bits `3..=5` (`& 0x38`)**: emergency siren state (`0..=5`).<br>**Bit `6` (`0x40`)**: light-dirty flush flag (set `0x0006CDFA`, cleared `0x04EC1252`).<br>**Bit `7` (`0x80`)**: stream-in init flag (`0x04EC1519`). | `0x04EC4270`, `0x05D96809`, `0x051BA590`, `0x0006CDFA`, `0x04EC1252`, `0x04EC1519` |
| `+0x61` | `u8` | Light component flags (`0x02` = overridden, `0x08` = headlights disabled, `0x10` = normal active, `0x20` = streaming) | `0x04EC1852`, `0x04EC1B48` |
| `+0x63` | `u8` | Light component flags (`0x02` = forced off, `0x10` = normal, `0x20` = flush pending, `0x40` = can operate lights) | `0x04A9CF2C`, `0x04EC1240`, `0x04EC4B14` |
| `+0x6C` | `u32` | Streamed light-entry count (`0` until light entries finish streaming) | `0x0006C57F` |
| `+0x70` | `u64` | Pointer to streamed light-entry array (`0x28` bytes per entry) | `0x0006C582`, `0x0006BD30` |

### Player Headlight Toggle (`0x05D96750`) & Dashboard Reader (`0x04EC3DC0`)
The player button cycles a 4-state enum (`0x14..=0x17`) at `0x05D967A4` using the 4-byte lookup table `0x00020201`:
- `0x14` (`r14=0`, OFF): `headlight_set(comp, prio=3, mode=1)` + `HIGH_BEAMS = 0`
- `0x15` (`r14=1`, LOW): `headlight_set(comp, prio=3, mode=2)` + `HIGH_BEAMS = 0`
- `0x16` (`r14=2`, HIGH): `headlight_set(comp, prio=3, mode=2)` + `HIGH_BEAMS = 1`
- `0x17` (`r14=3`, AUTO): `headlight_set(comp, prio=3, mode=0)` (engine computes time-of-day / tunnel darkness at `0x04EC469E..0x04EC474F` and turns on `LIGHT_HASH_HEADLIGHTS` automatically when dark, or `LIGHT_HASH_DRL` in daytime).

The game's own dashboard reader (`0x04EC3DC0`) checks `0x0006BD00(comp, 0xE3A0BAC9)` (high beams) then `0x0006BD00(comp, 0xC6A2C4F2)` (low beams). That is why reading `_GET_LIGHTS_STATE` / `0x0006BD00` automatically reflects both manual modes and nighttime/tunnel auto lights.

### Verified Light-Channel JOAAT Hashes (`1.0.2.1`)

| Channel | JOAAT Hash | Static `.rdata` RVA | Observed `mask20` bit | Proof / Caller |
|---|---|---|---|---|
| Headlights / Low beams | `0xC6A2_C4F2` | `0x06700B88` | `0x40` (bit 6) | `SET_VEHICLE_LIGHTS` `0x058E027E`, `0x04EC3E06` |
| High beams / Fullbeam | `0xE3A0_BAC9` | `0x06700B8C` | `0x80` (bit 7) | `SET_VEHICLE_FULLBEAM` `0x04A9D660`, `0x05D9684B` |
| Daytime running (DRL) | `0x3EDD_8F5C` | `0x066CEA34` | `0x20` (bit 5) | `SET_VEHICLE_LIGHTS` `0x058E031F`, `0x04EC4577` |
| Special / Parking (mode 3) | `0x82C2_0DEF` | `0x06544B94` | — | `headlight_set` `0x04EC4603` |
| Indicator Left | `0xE91D_4563` | `0x06700B84` | — | `SET_VEHICLE_INDICATOR_LIGHTS` `0x04A9D383` (`arg1 != 0`), `0x04EC3E9B` |
| Indicator Right | `0xF9C8_D7FC` | `0x066CEA30` | — | `SET_VEHICLE_INDICATOR_LIGHTS` `0x04A9D38A` (`arg1 == 0`), `0x04EC3EAC` |
| Hazard Lights (both) | `0x4549_7C0D` | `0x06700B80` | — | `0x0006C862` (mutual exclusion), `0x04EC3E8A` |
| Brake Lights | `0x6D5B_C0DC` | `0x06700B7C` | `0x100` (bit 8) | `SET_VEHICLE_BRAKE_LIGHTS` `0x05A17C2F` |
| Interior Cabin Light | `0xBD3F_844B` | `0x06700B78` | — | `0x04A9D303` (misnamed `veh_set_doors_locked_direct`) |

---

## 3. Indicators, Hazards, and Brake Lights

### Why indicators didn't sync
1. **Sender (`read.rs`):** `read_vehicle` never queried indicator channels (relied on `opts.indicators_override`, always `None`).
2. **Receiver (`vehicle.rs` / `apply.rs`):** `RVA_VEH_SET_INDICATOR_LIGHTS_H` and `RVA_VEH_SET_BRAKE_LIGHTS_H` were both `0`.
3. **Engine mutual exclusion (`0x0006C840..0x0006C9A9`):** Inside `0x0006C4F0`:
   - Turning ON `INDICATOR_LEFT` (`0xE91D4563`) automatically turns OFF `INDICATOR_RIGHT` (`0xF9C8D7FC`) and `HAZARD` (`0x45497C0D`).
   - Turning ON `INDICATOR_RIGHT` automatically turns OFF `INDICATOR_LEFT` and `HAZARD`.
   - Turning ON `HAZARD` automatically turns OFF both `INDICATOR_LEFT` and `INDICATOR_RIGHT`.
   - Furthermore, `0x04EC3E40` auto-cancels turn signals when steering straightens!
4. **Solution (zero wire protocol changes):**
   - **Sender:** Queries `LIGHT_HASH_INDICATOR_LEFT`, `LIGHT_HASH_INDICATOR_RIGHT`, and `LIGHT_HASH_HAZARD` via `0x0006BD00` (`read_lights_state_channel`), encoding `(hazard || left, hazard || right)` onto the existing `vflag::INDICATOR_LEFT` and `vflag::INDICATOR_RIGHT` bits (both bits set = `Hazard`). Also reads `LIGHT_HASH_BRAKE_LIGHTS` (`0x6D5BC0DC`).
   - **Receiver:** Decodes `IndicatorMode::{Off, Left, Right, Hazard}` and applies via `VEHICLE::_SET_LIGHTS_STATE` (`0x04AA1640`, priority 4 **locked** in `comp + 0x28`, immune to steering auto-cancel `0x04EC3E40`), clearing inactive channels before enabling the active channel. Falls back to `VEHICLE::SET_VEHICLE_INDICATOR_LIGHTS` (`0x04A9D340`) if `_SET_LIGHTS_STATE` is disabled. Holds via `IndicatorApply` readback every 250 ms.
   - **Brake lights:** Applied via verified `VEHICLE::SET_VEHICLE_BRAKE_LIGHTS` (`0x05A17BC0`), which locks `0x6D5BC0DC` on `on=1` (`0x019B8E40`) and unlocks on `on=0` (`0x0006D920`).

---

## 4. Doors (Open / Closed per Door `0..=5`)

### Why doors didn't sync
1. **Sender (`vehicle.rs` / `read.rs`):** `RVA_VEH_GET_DOOR_ANGLE_RATIO_H` was `0`, so `read_vehicle_doors_with_handle` always returned `None` and `doors_open` was always `0`.
2. **Receiver (`apply.rs` / `config/rvas.json`):**
   - `veh_door_shut` (`0x04A9DE80`) in `config/rvas.json` is **NOT `SET_VEHICLE_DOOR_SHUT`**! Its handler (`0x04A92CE0`, hash `0x148D253A58F70D6A`) calls `0x04A9DE30 -> 0x04A9DE80 -> 0x0380C8F0`, which only flips bit `0x10` of `[CDoor + 0x5C]` and never closes the door.
   - `veh_door_open` (`0x04A9DB30`) had its boolean arguments **swapped**: handler `0x04A92E20` (`SET_VEHICLE_DOOR_OPEN`) passes `r8b = loose` (`arg2`) and `r9b = open_instantly` (`arg3`), whereas `apply.rs` called `f(veh, d, 1, 0)` (`loose = 1, open_instantly = 0`).

### Verified Door RVAs (`1.0.2.1`)

| Native / Helper | Native Hash | Handler RVA | Verified Impl RVA | Signature & Notes |
|---|---|---|---|---|
| `VEHICLE::GET_VEHICLE_DOOR_ANGLE_RATIO` | `0x098A5D55219FEBD4` | `0x04A86410` | **`0x04AA_C040`** | `(*const ScriptHandle, i32 door_idx) -> f32` (lock-free, class mask `0x707f`, clamps `[CDoor->state + 0x08]` to `0..=1`) |
| `VEHICLE::SET_VEHICLE_DOOR_OPEN` | `0x5B98DBEDAAF31C6D` | `0x04A92E20` | **`0x04A9_DAD0`** (handle)<br>**`0x04A9_DB30`** (`CVehicle*`) | `(*const ScriptHandle / CVehicle*, i32 door_idx, u8 loose, u8 open_instantly)` |
| `VEHICLE::SET_VEHICLE_DOOR_SHUT` | `0xE02F15F695C3DB46` | `0x04A92E90` | **`0x04A9_D9C0`** (handle)<br>**`0x04A9_DA10`** (`CVehicle*`) | `(*const ScriptHandle / CVehicle*, i32 door_idx, u8 close_instantly)` |
| `VEHICLE::SET_VEHICLE_DOORS_SHUT` | `0xA4EE0DA55B00329B` | `0x04A93040` | `0x01AB_A3B0` | `(*const ScriptHandle, u8 close_instantly)` |
| `VEHICLE::IS_VEHICLE_DOOR_FULLY_OPEN` | — | `0x04A8A010` | `0x04AA_78D0` | `(*const ScriptHandle, i32 door_idx) -> u8` |
| `VEHICLE::IS_VEHICLE_DOOR_DAMAGED` | — | `0x04A89F80` | `0x04AA_79A0` | `(*const ScriptHandle, i32 door_idx) -> u8` |
| `get_veh_door_comp` | — | — | `0x04F1_BF10` | `(u32 entity_id) -> CDoorComp*` (`+0x24` count, `+0x30` `CDoor[count]` stride `0xC0`, door idx at `+0x60`) |

---

## 5. Proposed `config/rvas.json` Keys (Not Edited Here)

All keys below are already defaulted in `crates/gottwoapples-game/src/vehicle.rs` via `resolve_rva` and fall back gracefully when absent from `config/rvas.json`:

```json
{
  "veh_get_lights_state_h": "0x04ab14c0",
  "veh_get_lights_state_comp": "0x0006bd00",
  "veh_set_lights_h": "0x058e01f0",
  "veh_set_headlight_state_h": "0x05e8b870",
  "veh_set_lights_state_h": "0x04aa1640",
  "veh_set_fullbeam_h": "0x04a9d610",
  "veh_set_brake_lights_h": "0x05a17bc0",
  "veh_set_indicator_lights_h": "0x04a9d340",
  "veh_get_door_angle_ratio_h": "0x04aac040",
  "veh_set_door_open_h": "0x04a9dad0",
  "veh_set_door_shut_h": "0x04a9d9c0",
  "veh_door_shut_direct": "0x04a9da10",
  "get_veh_door_comp": "0x04f1bf10"
}
```

> **Do NOT reuse the existing `veh_door_shut` (`0x04a9de80`), `veh_set_doors_locked_direct` (`0x04a9d2e0`), or `veh_door_lock_set_state` (`0x019b8030`) keys** until a future `rvas.json` cleanup fixes them — in the current `config/rvas.json` they point to the wrong functions!

---

## 6. Follow-Up Fixes Required in the Trainer (`src/hook.rs`, Out of Scope Here)

1. **`bypass_vehicle_immobilizer` (`src/hook.rs:29815-29894`) — CRITICAL for player headlights & sirens:**
   - Remove the Layer 1 calls to `fn_veh_set_doors_locked_direct` (`0x04A9D2E0` = interior light), `fn_get_veh_door_lock_comp` (`0x04E9DBE0` = `CVehicleLightsComponent` raw writes to `+0x20`, `+0x28`, `+0x60`, `+0x61`, `+0x63`), `fn_veh_door_lock_set_state` (`0x019B8030` = `SetSirenState`), and `compute_unlocked_door_flags`.
   - Replace Layer 1 with a single call to the real `VEHICLE::SET_VEHICLE_DOORS_LOCKED(&ScriptHandle, 1)` (`rvas.fn_veh_set_lock_flag` = `0x00FC4FD0`).
   - Until this is applied in the trainer (`bin\dxgi.dll`), any trainer-spawned car (`step_spawned_car_keys`) or any car near a player with "Disable Clone Key" enabled (`step_disable_clone_key`) will have its `mode=2` headlights forced back to `mode=1` OFF every 15 ticks by `dxgi.dll`.
2. **`apply_vehicle_light_channel` (`src/hook.rs:20634`) — Trainer headlight / high-beam menu toggles:**
   - `CVehicleEngineComp + 0x278` + `veh_set_neon_flags` (`0x00FB00B0`) is a vehicle damage/options buffer (`_SET_VEHICLE_DAMAGE_ENABLED`), not headlights.
   - Replace with `VEHICLE::_SET_HEADLIGHT_STATE_OF_VEHICLE` (`0x05E8B870`, `mode = 2` on / `1` off / `0` auto) + `VEHICLE::SET_VEHICLE_LIGHTS` (`0x058E01F0`, `mode = 2` / `1`) for headlights, and `VEHICLE::_SET_LIGHTS_STATE` (`0x04AA1640`, `LIGHT_HASH_HIGH_BEAMS = 0xE3A0BAC9`) or `VEHICLE::SET_VEHICLE_FULLBEAM` (`0x04A9D610`) for high beams.
3. **`apply_vehicle_doors` (`src/hook.rs:17417`) — Trainer door open/shut menu:**
   - Pass `(veh, d, /*loose=*/0, /*open_instantly=*/0)` to `veh_door_open` (`0x04A9DB30`).
   - Use `0x04A9D9C0` / `0x04A9DA10` (`SET_VEHICLE_DOOR_SHUT`) instead of `0x04A9DE80`.
