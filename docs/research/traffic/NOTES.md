# Co-op traffic sync: reading, suppressing and recreating ambient traffic

Target: `game_scarlett_master.exe` 1.0.2.1 (sha256 `e95020b2…8993`). All addresses are RVAs. Static research only:
nothing here was run in the game. Each quoted instruction, function start, native signature, global reference and data
value is re-checked against the exe by `python -I docs/research/traffic/tools/check_notes.py` (run from
`menyoo-dx12-src`). The dumps are in `disasm/` (made with `tools/disfn.py`). Proposed keys: `rvas-proposed.json`.

Confidence words: **high** = read straight from the code, one clear path; **medium** = code read but the meaning
depends on an assumption or on a path not fully followed; **low** = guess from names or partial code. Everything
marked *in game* needs the test of the same number at the end.

## Verdict

* **Reading traffic is easy and cheap.** The vehicle and ped pools the trainer already uses hold every car and person
  around the player. Per entity we can read the population type (4 bits at `entity+0xE8`), parked or not, the driver
  ped, and whether a ped is a player, with code paths quoted below (high).
* **Which population types mean "ambient" is not settled statically.** The field, its writer and its readers are
  clear, but the value the game gives ordinary traffic is not: the spawn code gives internal values 4 and 5, while
  Kerosene reports in game that `IS_ENTITY_A_MISSION_ENTITY` (internal 6 or 7) said yes for all 18 ordinary peds and
  cars around the player. The first in-game test (T1, a census) decides it. Design the classifier around **our own
  exclusion lists** (players, our copies, our spawns, bodyguards, the player's car) and treat the pop type as a
  setting filled in from T1.
* **The trainer's "Disable Traffic" density write does nothing for traffic.** `veh_density_mult_1/2` in rvas.json
  are a render-scale limit and the calmed-wave height scaler (high). Only its 115 m delete sweep works. Real vehicle
  density: two per-frame values and two persistent caps (high).
* **No usable per-area switch-off was found.** The game only populates around the local player, so the follower
  (a player standing in someone else's traffic area) can simply switch its own population off globally: persistent
  vehicle caps 0 and max ambient ped density 0, then delete its own leftovers in a radius once. That is effectively
  per-area, because the follower is inside the owner's area by definition. Area natives exist
  (`_ADD_AMBIENT_BLOCKING_SPHERE`, `_ADD_POPULATION_BLOCKING_AREA`, `ADD_AMBIENT_SPAWN_RESTRICTION`) but their effect
  on road traffic is unproven and they have capacity hazards (medium/low). Not recommended for the first version.
* **Copies: drive them ourselves (option B).** Copy cars are spawned like today's co-op cars and moved with the same
  snapshot interpolation (`drive_coop_car`), with a cosmetic driver ped. AI-driven copies (option A) would diverge at
  the first junction. Peds: same idea, walking driven by a go-to task toward the snapshot position.
* **Network:** cap 16 cars and 12 peds per owner area, sent at 10 Hz (cars) and 5 Hz (peds): about 12 KB/s per
  follower.

## Recommended design in plain words

1. **Areas, not a fixed grid.** The server makes player B a *follower* of player A when they are closer than about
   80 m, and lets go above about 120 m (hysteresis). The owner is whoever was there first (ties: lower player id).
   A follower never owns traffic itself. Far apart, everyone keeps their own traffic. The game spawns traffic around
   its own player only, so a follower more than ~120 m from its owner would see empty streets; that is why the
   area is tied to the owner's position and not to a world grid. Fixed world cells can still be used on the server
   as an index, but ownership should follow the owner's distance.
2. **Owner** (normal game, nothing suppressed): 2 times a second, scan the vehicle and ped pools within ~100 m, keep
   what the classifier calls ambient (see Q1), up to 16 cars and 12 peds nearest first, give each a stable net id,
   send "spawn" (model, colours, driver model) once and "state" (position, rotation, velocity, steering/brake if
   available) at 10 Hz for cars and 5 Hz for peds. Send "gone" when it dies, leaves range or is deleted.
3. **Follower**: on becoming a follower, save and set the persistent caps (`veh_density_cap_random` /
   `veh_density_cap_parked` = 0, `max_ambient_ped_density` = 0), also set the per-frame densities to 0 every tick,
   and delete its own ambient entities within ~150 m (pop-filtered, at most 8 per tick, never players, copies,
   our spawns, its own car or bodyguards). Then show the owner's copies: spawn each with the co-op car path, mark
   it so the game leaves it alone (T2 decides how), seat a cosmetic driver ped, and drive it each tick with
   `drive_coop_car`. On leaving follower mode: delete all copies (driver first, then car) and restore the saved caps.
4. **Our own logic ignores copies** by keeping their entity ids in a set: the clear-area sweep, "Disable Traffic",
   bodyguard/attacker code and the owner's own scan all skip that set. Do not rely on the pop type for this.

## Q1. Enumerating and classifying ambient vehicles and peds

### 1.1 Pools and ids (high)

The trainer's `vehicle_pool` (0x0ABBE8C8) and `ped_pool` (0x0ABB6918) are the right pools. The game's own driver
lookup shows the pool layout and the id format the trainer already assumes: the slot index is `id & 0x1FFFF`, the
kind is `id & 0x3E0000`; a slot is live when its flags (u32 array at +0x28) hold the pool's mask at +0x30 and
`flags & 0x7FE0000 == id & 0xFFFE0000` (generation check); the entity is `storage + index * elem_size`.

```asm
0x04eb37f9: mov      edx, dword ptr [rcx + rax*4 + 0x44]
0x04eb37fd: cmp      rdx, 0x1ffff
0x04eb3809: mov      rcx, qword ptr [rip + 0x5d03108]   ; -> rva 0xabb6918 (ped_pool)
0x04eb381d: mov      r8, qword ptr [rcx + 0x28]
0x04eb3821: mov      r8d, dword ptr [r8 + rax*4]
0x04eb3825: andn     r9d, r8d, dword ptr [rcx + 0x30]
0x04eb382b: and      r8d, 0x7fe0000
0x04eb3832: cmp      r8d, edx
0x04eb3845: imul     eax, dword ptr [rcx + 8]
0x04eb3849: add      rax, qword ptr [rcx]
```

Kind values (high): vehicle = 0x40000, ped = 0x60000 (`veh_parked_comp` 0x04EB34D0 tests `cmp eax, 0x40000`;
`is_ped_a_player_by_id` 0x04E52860 tests 0x60000). `entity+0x30` is a byte index into the pool-by-kind table
0x0ABBE7C0 (used by `destroy_entity`, 1.5 below).

### 1.2 Population type (field: high; meaning: medium/open)

**Field.** 4 bits at `entity+0xE8`, bits 18-21 (`bextr` control 0x412 = start 18, length 4). The native returns a
script value through a table:

```asm
0x03c2fd39: mov      ecx, 0x412
0x03c2fd3e: bextr    ecx, dword ptr [rax + 0xe8], ecx
0x03c2fd4b: jmp      0x3c2fd60
0x03c2fd60: dec      ecx
0x03c2fd64: cmp      ecx, 7
0x03c2fd6b: lea      rdx, [rip + 0x2906ef2]   ; -> rva 0x6536c64
0x03c2fd72: mov      eax, dword ptr [rdx + rax*4]
```

The table at 0x06536C64 is `[1, 3, 4, 5, 6, 7, 8, 9]`: internal 1..8 map to script 1,3,4,5,6,7,8,9; internal 0 and
9..15 give 0. `get_entity_pop_type_h` = 0x03C2FD10 (`GET_ENTITY_POPULATION_TYPE` handler 0x03C0A5A0),
`pop_internal_to_script` = 0x03C2FD60.

**Mission test.** `IS_ENTITY_A_MISSION_ENTITY` (handler 0x03C0D820, impl 0x020843F0) is true for internal 6 or 7:

```asm
0x02084419: mov      ecx, 0x380000
0x0208441e: and      ecx, dword ptr [rax + 0xe8]
0x02084424: cmp      ecx, 0x180000
0x0208442a: sete     al
```

A third reader, `pop_is_random_not_scripted` 0x0059FC40, is true when the value is neither 6/7 nor 4:

```asm
0x0059fc48: and      ecx, 0x380000
0x0059fc4e: cmp      ecx, 0x180000
0x0059fc57: and      eax, 0x3c0000
0x0059fc5c: cmp      eax, 0x100000
```

**Writer (new).** `entity_set_pop_from_params` 0x00F3DEB0, reached from `veh_create_from_params` 0x00F3DE40 (which
reads the model at params+0x630), copies the low 4 bits of **params+0x638** into bits 18-21 and moves the old value
into bits 22-25 (`entity_prev_pop_mask` 0x3C00000):

```asm
0x00f3deb6: mov      eax, dword ptr [rdx + 0x638]
0x00f3debf: mov      ecx, dword ptr [rcx + 0xe8]
0x00f3deca: and      eax, 0xf
0x00f3decd: and      ecx, 0xfc03ffff
0x00f3ded3: shl      edx, 4
0x00f3ded6: shl      eax, 0x12
0x00f3dedb: and      edx, 0x3c00000
0x00f3deeb: mov      dword ptr [rsi + 0xe8], eax
```

So the trainer key `veh_create_pop_type_off` = 0x634 (used by the Rainbomizer filter) is **not** the pop type; the
game reads params+0x634 as the second argument of the factory instead:

```asm
0x00f3de49: mov      ecx, dword ptr [rcx + 0x630]
0x00f3de4f: mov      edx, dword ptr [rsi + 0x634]
```

The spawners write +0x634/+0x638 as one qword (low dword +0x634, high dword +0x638):

```asm
0x03011e17: movabs   rdx, 0x500000004
0x03011e41: mov      qword ptr [rsi + 0x634], rdx
0x0310b6ab: movabs   rax, 0x50000000a
0x0310b6d9: mov      qword ptr [r12 + 0x634], rax
0x0310bd7a: mov      dword ptr [rsi + 0x638], 5
0x0311a6bf: movabs   rax, 0x40000000a
0x0311a6c9: mov      qword ptr [rsi + 0x634], rax
0x009aa09b: movabs   rdx, 0x10000001a
0x009aa0b9: mov      qword ptr [r14 + 0x634], rdx
```

* `spawn_cheat_vehicle` (0x3011D30, what the trainer and co-op use): pop param **5**, +0x634 = 4.
* Rainbomizer's vehicle callsite 2 (fn 0x0310A8E0): **5** (both of its spawns); callsite 3 (fn 0x0311A650): **4**.
* fn 0x009A9FB0: **1**.

The Rainbomizer filter (`pop != 7 && pop != 9` on params+0x634) therefore never filters anything: the values there
are 4, 0xA and 0x1A. Side finding only; fixing it is out of scope here.

**Names.** The game's `ePopType` parser enum at 0x0652C770 (12-byte entries `{hash, value, pad}`, hashes checked by
joaat in the checker): 0 `POPTYPE_UNKNOWN`, 1 `POPTYPE_RANDOM_PERMANENT`, 2 `POPTYPE_RANDOM_PATROL`,
3 `POPTYPE_RANDOM_SCENARIO`, 4 `POPTYPE_RANDOM_PERSCHAR`, 5 unknown (0xF52FE1BF), 6 `POPTYPE_PERMANENT`,
7 `POPTYPE_MISSION`, 8 `POPTYPE_REPLAY`, 9 `POPTYPE_TOOL`, 10 `NUM_POPTYPES`. If the script value is this enum, the
internal values read: 1 RANDOM_PERMANENT, 2 RANDOM_SCENARIO, 3 RANDOM_PERSCHAR, 4 (unknown 5), 5 PERMANENT,
6 MISSION, 7 REPLAY, 8 TOOL. The mission test (6, 7 = MISSION, REPLAY) fits that reading.

**What is still open (needs T1).** Under that reading the cheat spawn (internal 5) is PERMANENT, which fits a
player-spawned car, but the ambient spawner at callsite 2 also uses 5, and Kerosene's in-game note (their
`src/world.cpp`, 2026-12-06: "IS_ENTITY_A_MISSION_ENTITY … was true for all 18 ordinary peds and vehicles around
you") says ordinary traffic has internal 6 or 7. Both cannot be the whole story: either most ambient entities are
made by another path (scripts), or the value is changed after creation. Static reading cannot settle it in reasonable
time; T1 (a census of internal value per kind of entity) settles it in five minutes.

**Classifier to implement** (works whatever T1 finds):

* skip: the local ped and its current and last car; every player ped (`is_ped_a_player_by_id`) and every car a
  player drives or rides in; our copies (id set); what the trainer spawned (id set); bodyguards and attackers;
  co-op remote avatars and their cars;
* skip peds sitting in a vehicle (they travel with the car as its driver/passenger);
* then a pop-type allow-list, as a setting filled from T1. Until T1: allow every value except 8 (TOOL).
  If T1 shows story-mission characters with a value ordinary traffic never has, add that value to the deny list.

### 1.3 Parked or driven (high)

`_GET_IS_VEHICLE_PARKED` (handler 0x04A83AE0, impl 0x04AB1810): a component of the car (`veh_parked_comp`
0x04EB34D0, by car id) has flags at +0x10; parked = bit 1 or bit 3.

```asm
0x04ab1839: mov      ecx, dword ptr [rax + 0x9c]
0x04ab183f: call     0x4eb34d0
0x04ab1849: mov      ecx, dword ptr [rax + 0x10]
0x04ab184e: test     cl, 2
0x04ab1853: and      ecx, 8
```

Read it from the trainer as `comp = veh_parked_comp(id); parked = comp != 0 && (u32[comp+0x10] & 0xA) != 0`.
A car without a driver that is not parked is an abandoned/crashed car: sync it like a parked one (sent once, then
only when it moves).

### 1.4 Driver (high)

`GET_DRIVER_OF_VEHICLE` (handler 0x04A82E70) → impl 0x0213CC40 → `veh_seat_list` 0x04EB3750 (= the seat manager
`get_veh_seat_mgr(id)` + 0x40) → `seat_list_driver_ped` 0x04EB37F0, which takes the driver seat index from the first
byte of the list and the occupant id at `+0x44 + 4*index` (0x1FFFF = empty), and resolves it in the ped pool (quoted
in 1.1). It returns `CPed*`. The trainer's `read_ped_seat_in` already walks the same list.

### 1.5 Players and pool budgets (high)

* `IS_PED_A_PLAYER` (handler 0x04BCFB50) → 0x02145070 → 0x04E52850 → `is_ped_a_player_by_id` 0x04E52860 (u32 id).
* `_GET_NUM_FREE_SLOTS_IN_PED_POOL` (handler 0x04BCB700) → `ped_pool_free_slots` 0x04E4BC50 = budget − used, where
  `ped_pool_budget` 0x04E4BC80 = min(a configured count, `[ped_pool+0xC]`):

```asm
0x04e4bc8f: mov      edx, dword ptr [rax + 0x58]
0x04e4bc92: mov      ecx, dword ptr [rax + 0x5c]
0x04e4bca8: mov      ecx, dword ptr [rcx + 0xc]
0x04e4bcab: cmp      ecx, eax
0x04e4bc60: sub      eax, dword ptr [rcx + 0x10]
```

The numbers are runtime config, not in the exe; T6 reads them.

## Q2. Suppressing population

### 2.1 What the trainer does today (high)

`src/hook.rs`: with `LOOP_EX_DISABLE_TRAFFIC` it calls `direct_set_veh_density(0)` every tick and every 18 ticks
`apply_clear_area(vehicles, 115 m)`; with `LOOP_EX_DISABLE_NPCS` the same with `direct_set_ped_density(0)` and peds.

* `direct_set_veh_density` writes `veh_density_mult_1` 0x06DC9B8C and `veh_density_mult_2` 0x06DC9B98. Neither is a
  vehicle density. The only writers are the implementations of `GRAPHICS::_SET_SCRIPT_RENDER_SCALE_LIMIT` (handler
  0x04A97C20) and `WATER::SET_CALMED_WAVE_HEIGHT_SCALER` (handler 0x04A8E870):

```asm
0x04a97c45: call     0x4a97e20
0x04a97e20: vmovss   dword ptr [rip + 0x2331d64], xmm0   ; -> rva 0x6dc9b8c
0x04a8e895: call     0x4aa3740
0x04aa3744: vucomiss xmm0, xmm1
0x04aa374a: vmovss   dword ptr [rip + 0x2326446], xmm0   ; -> rva 0x6dc9b98
```

  So "Disable Traffic" writes 0 into the script render-scale limit and the calmed-wave scaler (the native itself
  refuses values <= 0 for the latter). If the world ever looked odd with Empty World on, this is a suspect. The
  implementation task should stop writing these two and use 2.2.
* `direct_set_ped_density` writes six floats; four of them (0x06DD5880, 0x06DD5888, 0x06DD588C, 0x06DD5894) sit in the
  per-frame block the game resets every frame (2.3), so they only count if written after the reset in the same
  frame (frame order unknown, T3).
* `apply_clear_area` deletes up to 32 entities per pool around the player and excludes only the player's ped, its
  current car and bodyguards. With co-op it would also delete remote players' avatars, their cars, our copies and
  mission characters. It must take the classifier of 1.2 before it is used in follower mode.

### 2.2 Vehicle density (high)

Per frame: random 0x0A4A7D14, on-roads 0x0A4A7D18, parked 0x0A4A7D20. `veh_density_reset_frame` 0x0095C700 puts
1.0 back every frame:

```asm
0x0095c700: vbroadcastss xmm0, dword ptr [rip + 0x566a7cf]   ; -> rva 0x5fc6ed8 (1.0)
0x0095c709: mov      dword ptr [rip + 0x9b4b60d], 0x3f800000   ; -> rva 0xa4a7d20
0x0095c713: vmovlps  qword ptr [rip + 0x9b4b5f9], xmm0   ; -> rva 0xa4a7d14
```

The setters `veh_density_set_random_this_frame` 0x0095C720 and `veh_density_set_parked_this_frame` 0x0095C760 take
the new value if the current one is still 1.0, else the smaller of the two (so several callers in one frame keep the
lowest):

```asm
0x0095c720: vmovss   xmm1, dword ptr [rip + 0x9b4b5ec]   ; -> rva 0xa4a7d14
0x0095c731: vaddss   xmm2, xmm1, dword ptr [rip + 0x566a80f]   ; -> rva 0x5fc6f48 (-1.0)
0x0095c739: vminss   xmm1, xmm1, xmm0
0x0095c745: vcmpless xmm2, xmm2, dword ptr [rip + 0x566a7b2]   ; -> rva 0x5fc6f00 (1e-6)
0x0095c74e: vblendvps xmm0, xmm1, xmm0, xmm2
0x0095c754: vmovss   dword ptr [rip + 0x9b4b5b8], xmm0   ; -> rva 0xa4a7d14
```

`SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME` (handler 0x04A92990, impl 0x04A9E360) calls both;
`SET_RANDOM_…` (0x04A90FD0) → 0x04AA0520 → 0x0095C720; `SET_PARKED_…` (0x04A908C0) → 0x04AA0E80 → 0x0095C760.

**Persistent caps** (no per-frame reset; the setter is the only writer and one consumer reads each):
`_SET_VEHICLE_DENSITY_MULTIPLIER_CAP` (handler 0x04A928F0, impl 0x04A9E3A0) → `veh_density_cap_random_set`
0x03109200 and `veh_density_cap_parked_set` 0x03109210:

```asm
0x03109200: vmovss   dword ptr [rip + 0x739eb14], xmm0   ; -> rva 0xa4a7d1c
0x03109210: vmovss   dword ptr [rip + 0x739eb0c], xmm0   ; -> rva 0xa4a7d24
0x0513f348: vminss   xmm0, xmm0, dword ptr [rip + 0x53689cc]   ; -> rva 0xa4a7d1c
0x04f566a0: vmovss   xmm0, dword ptr [rip + 0x5551678]   ; -> rva 0xa4a7d20
0x04f566b8: vminss   xmm0, xmm0, dword ptr [rip + 0x5551664]   ; -> rva 0xa4a7d24
```

The consumers multiply the per-frame value by other factors and clamp with the cap, so a cap of 0 gives 0 whatever
the per-frame value is. This is the follower's switch: no frame-order problem, one write on entry, one on exit. Save
the current caps first and restore them (their start value is not in the exe; expect 1.0).

### 2.3 Ped density (high for the code, medium for the effect)

Per frame: `ped_density_reset_frame` 0x0062F310 writes 1.0 over the eight floats 0x06DD5880..0x06DD589F every frame;
`SET_PED_DENSITY_MULTIPLIER_THIS_FRAME` (0x04BD8960) → 0x04BE15A0 → `ped_density_set_this_frame` 0x03B6D4F0 stores
0x06DD5880 without a min; it is read times 0x06DD5870 by 0x04ED4F00. Scenario (0x04BDB5E0 → 0x04BDF5B0) and wandering
(0x04BDBD40 → 0x04BDF080) setters write the neighbours.

```asm
0x0062f319: vmovups  ymmword ptr [rip + 0x67a655f], ymm0   ; -> rva 0x6dd5880
0x03b6d4f0: vmovss   dword ptr [rip + 0x3268388], xmm0   ; -> rva 0x6dd5880
0x04ed4f00: vmovss   xmm0, dword ptr [rip + 0x1f00978]   ; -> rva 0x6dd5880
```

**Persistent:** `POPULATION::_SET_MAX_AMBIENT_PED_DENSITY_MULTIPLIER` (0x04506C90) → 0x04512260 →
`max_ambient_ped_density_set` 0x03B6E490 stores 0x06D31B58 when 0 <= v <= 1; fn 0x00040580 takes the minimum of it and
the area's density:

```asm
0x03b6e4a8: vmovss   dword ptr [rip + 0x31c36a8], xmm0   ; -> rva 0x6d31b58
0x000405c3: vmovss   xmm0, dword ptr [rip + 0x6cf158d]   ; -> rva 0x6d31b58
0x000405d3: vminss   xmm0, xmm0, xmm7
0x000405eb: vmaxss   xmm6, xmm6, dword ptr [rax + 0xc0]
```

Note the `vmaxss` right after: when 0x055C4C20 says so, a floor from another object raises the value again (unknown
condition, T3). Scenario peds may not go through this path; keep the per-frame scenario setter at 0 too.

### 2.4 Area-limited tools (medium/low; not recommended for v1)

* `PLAYER::_ADD_AMBIENT_BLOCKING_SPHERE` (handler 0x044FBC10, impl `ambient_blocking_sphere_add` 0x0451D020 →
  0x02D08830): appends `{centre, radius}` (32-byte entries) to an array at 0x09E439B0, count 0x09E439A4, **without a
  capacity check**, then switches off (`byte [obj+0x74] = 0`) every object of a 128-entry list (0x9E42260+0x428)
  inside the sphere. New objects are tested by 0x02D080B0. Removal: `_REMOVE_ALL_AMBIENT_NEARBY_BLOCKING_SPHERES`
  (0x045053F0 → 0x04513720) and `_REMOVE_ALL_AMBIENT_BLOCKING_SPHERES` (0x045053B0 → 0x04513740). What those 128
  objects are (traffic generators? ambient events?) is not known, so whether this stops road traffic is unknown.

```asm
0x02d08856: mov      ecx, dword ptr [rip + 0x713b148]   ; -> rva 0x9e439a4
0x02d0886a: lea      edx, [rcx + 1]
0x02d0886d: shl      rcx, 5
0x02d08871: mov      dword ptr [rip + 0x713b12d], edx   ; -> rva 0x9e439a4
0x02d08877: vmovaps  xmmword ptr [rcx + rax + 0x1750], xmm0
0x02d08942: mov      byte ptr [rax + 0x74], bl
```

* `PED::_ADD_POPULATION_BLOCKING_AREA` (handler 0x04BC6630 → 0x04BEF750 → `pop_blocking_area_add` 0x05C20280): takes
  a 64-byte script-area struct, at most 16 areas, an expiry from a float at +0x34 seconds added to the game time
  (0x0ABBEF40); returns a handle or -1. The struct's shape types (8, or > 13 with a hash at +0x38) are not decoded.

```asm
0x05c202c1: cmp      dword ptr [rsi + 0x374], 0xf
0x05c202f6: mov      ecx, dword ptr [rbx]
0x05c202f8: cmp      ecx, 8
0x05c2032e: vmovss   xmm0, dword ptr [rbx + 0x34]
0x05c20340: add      eax, dword ptr [rip + 0x4f9ebfa]   ; -> rva 0xabbef40
```

* `POPULATION::ADD_AMBIENT_SPAWN_RESTRICTION` (handler 0x044FBC70, impl 0x01C29100): seven int arguments; the first
  is a volume handle resolved by 0x013975D0, so it needs a `VOLUME::CREATE_VOLUME_*` volume first; it also checks a
  thread-local flag (gs:[0x58] slot) that looks like "running inside a script thread". Not usable from the trainer
  tick without more work.
* `MISC::CLEAR_AREA` (handler 0x03E82F40, impl `clear_area_impl` 0x05A9A300, `(pos, radius, u64 flags)`) and
  `CLEAR_AREA_OF_PEDS` (0x04BC77D0 → 0x05B84430): Kerosene passes flags 0x0B5C0583 (unconfirmed) and reports the
  game's clear spared the ordinary peds and cars in their test. Not a reliable remover; keep our own sweep.
* `VEHICLE::_CLEAR_AMBIENT_VEHICLE_POPULATION` (0x03CCE090 → 0x03CEA980) only sets a one-byte request flag 0x092DFAC0
  (read by 0x002E3F10). Possibly a cheap "remove all ambient cars" for a follower on entry; untested (T4).
* `VEHICLE::SET_VEHICLE_POPULATION_BUDGET` (0x03CD8BC0 → 0x03CDC750) accepts 0..2 only (budget levels, not counts).

### 2.5 Deleting entities (high for the code)

`destroy_entity` 0x009EA7E0 (trainer key) does not delete at once: it sets a "pending" bit at `[comp+0x6A4]` and
writes the entity's id into a ring buffer (0x0A4A0410, size 0x0A4A0408, position 0x0A4A0418) that the game drains
later. If the bit is already set it returns 0 and queues nothing.

```asm
0x009ea7f8: lock bts dword ptr [rax + 0x6a4], 0
0x009ea80a: mov      r8d, dword ptr [rip + 0x9ab5bf7]   ; -> rva 0xa4a0408
0x009ea81c: div      r8d
0x009ea821: lock cmpxchg dword ptr [rip + 0x9ab5bef], edx   ; -> rva 0xa4a0418
0x009ea82f: mov      rcx, qword ptr [rip + 0x9ab5bda]   ; -> rva 0xa4a0410
0x009ea889: mov      dword ptr [rcx + r8*8], r9d
```

Consequences: (1) more deletions in one frame than the ring holds overwrite older entries, and those entities keep
the pending bit and can never be queued again (a leak). Read the size once at runtime and stay well below it per
frame; the current 32 + 32 per 18 ticks is fine, the follower sweep should do at most 8 per tick. (2) It does not
handle occupants itself: delete a copy's driver ped first, then the car. (3) `apply_clear_area` declares it as
`fn(u64, u8)`; the second argument is ignored. (4) **The pending bit protects cars only**: the record it tests comes
from `veh_delete_record`, which returns 0 for a person, so every request for a person is queued again, and asking
for a person the game already tore down crashes the game (2.7).

### 2.6 Follower suppression recipe (recommended)

1. On entry: save caps, `veh_density_cap_random_set(0)`, `veh_density_cap_parked_set(0)`,
   `max_ambient_ped_density_set(0)`.
2. Every tick: `veh_density_set_random_this_frame(0)`, `veh_density_set_parked_this_frame(0)`,
   `ped_density_set_this_frame(0)`, scenario and wandering setters 0 (cheap; covers the cap paths' gaps).
3. Sweep: 2 times a second, delete own ambient cars and peds within 150 m that pass the classifier, at most 8 per
   tick, driver before car.
4. On exit: delete copies, restore caps (`*_set(saved)`), stop the per-frame calls.

### 2.7 How the game finishes a delete, and the follower crash (code: high; cause: high)

**The crash** (Tide once, Andy twice, 2026-12-08, each time seconds after a player became the other's traffic
follower): `0xC0000005` writing 0x14 at 0x024A5EEE on a game thread, stack 0x024A5EEE, 0x0124D715, 0x0138BBCA,
0x020789AA, 0x03B2077C, ... thread start; no trainer frame.

**1. It is the drain of `destroy_entity`'s ring.** `entity_delete_drain_step` 0x02078990 passes the ring's struct
(capacity 0x0A4A0408, entries 0x0A4A0410, write position 0x0A4A0418, read position +0x14) to `entity_delete_drain`
0x0138BAF0:

```asm
0x0207899c: lea      rcx, [rip + 0x8427a65]   ; -> rva 0xa4a0408
0x020789a3: mov      dl, 1
0x020789a5: call     0x138baf0
```

The drain checks each id the way 1.1 describes (slot index; pool by the kind in bits 17-21 through 0x0ABBE7C0;
generation in bits 22-31 against the slot flags' bits 17-26; live mask) and dispatches on `entity+0x30`, which is
the pool kind, not a state: 2 (car) to `veh_remove` 0x02363D20, 3 (person) to `ped_remove_thunk` 0x0124D700, which
calls `ped_remove_step1` 0x024A5ED0; anything else through the vtable (+0x278).

```asm
0x0138bb66: mov      ebx, 0x511
0x0138bb6b: bextr    ebx, edi, ebx
0x0138bb7d: mov      r15d, 0xa11
0x0138bb83: shr      edi, 0x16
0x0138bb8b: bextr    r15d, r13d, r15d
0x0138bb90: cmp      r15d, edi
0x0138bbb0: movzx    eax, byte ptr [rdi + 0x30]
0x0138bbb4: cmp      eax, 2
0x0138bbb9: cmp      eax, 3
0x0138bbc5: call     0x124d700
```

**2. Step 1 for a person uses its delete record without checking it exists.** `ped_remove_step1` reads the id at
+0x9C, gets the person's **delete record** from `ped_delete_record` 0x04E59150 and marks it (`lock bts [rec+0x14],
0`); when the bit was clear it queues the person in a second ring (capacity 0x0760E6E0, entries 0x0760E6E8, write
0x0760E6F0, read 0x0760E6F4) for the teardown:

```asm
0x024a5ee3: mov      ecx, dword ptr [rsi + 0x9c]
0x024a5ee9: call     0x4e59150
0x024a5eee: lock bts dword ptr [rax + 0x14], 0
0x024a5ef4: jb       0x24a5f75
0x024a5f0d: lock cmpxchg dword ptr [rip + 0x51687db], edx   ; -> rva 0x760e6f0
0x024a5f71: mov      dword ptr [r14 + rdi*4], edx
```

**3. The record is an entity-component lookup.** For a person's id (kind 0x60000) the record's slot is the u16 at
`table[idx * stride + 0x12]` (stride 0x0ABBEECC, table 0x0ABBEED8); 0xFFFF means none and the function returns 0;
else the record is `store[+0x120] + slot * store[+0x128]` (store 0x0ABBEEE8). `ped_teardown` uses an identical copy,
0x00BB8540. The car's record, `veh_delete_record` 0x04DB6340, is the same with slot 0xD and kind 0x40000:

```asm
0x04e59152: and      eax, 0x3e0000
0x04e59157: cmp      eax, 0x60000
0x04e59164: imul     ecx, dword ptr [rip + 0x5d65d61]   ; -> rva 0xabbeecc
0x04e59172: add      ecx, 0x12
0x04e59175: movzx    eax, word ptr [rax + rcx*2]
0x04e59179: cmp      rax, 0xffff
0x04e59198: xor      eax, eax
0x00bb8562: add      ecx, 0x12
0x04db6347: cmp      eax, 0x40000
0x04db6362: add      ecx, 0xd
```

The crash registers are exactly this "no record" path: rcx = slot x 308 + 0x12 in all three crashes (0x33CE, 0x3636,
0x616: slots 43, 45 and 5), and in Andy's two the drain's r11 = slot x 0x400 (0xB400, 0x1400) and r15 = the slot's
generation (3), equal to the id's. **A live person, under its own id, whose delete record was gone.**

**4. `destroy_entity` refuses a second request for cars only** (its lookup is `veh_delete_record`; for a person it
gets 0 and queues the request with no check, 2.5):

```asm
0x009ea7ee: call     0x4db6340
0x009ea7f3: test     rax, rax
0x009ea7f6: je       0x9ea80a
```

**5. Teardown.** `ped_teardown_drain` 0x024A5900 takes up to 12 people a call from the second ring (slot re-checked)
and calls `ped_teardown` 0x024A5B10, which clears the queued bit, sets flag 4 in the record's byte +0x10 and hands
the person on (0x0376F790; the slot is freed later, by a path not followed here):

```asm
0x024a5b35: call     0xbb8540
0x024a5b3a: lock and dword ptr [rax + 0x14], 0xfffffffe
0x024a5b42: or       byte ptr [rax + 0x10], 4
```

The two markers of step 1 (`ped_mark_removing_a` 0x00C572C0 and `ped_mark_removing_b` 0x02363EC0, chosen by its
bool) skip a person whose record has flag 2; `veh_remove` skips a car whose record has 0xA at +0x6A0 and sets 2
while it runs. None of them checks the record exists:

```asm
0x00c572d0: call     0x4e59150
0x00c572d5: test     byte ptr [rax + 0x10], 2
0x02363ed3: test     byte ptr [rax + 0x10], 2
0x02363d47: call     0x4db6340
0x02363d4c: mov      r15d, dword ptr [rax + 0x6a0]
0x02363d53: test     r15b, 0xa
0x02363d93: mov      dword ptr [rdi + 0x6a0], r15d
```

The game's own population code removes people with the step-1 thunk directly, not through `destroy_entity` (for
example the people of a car it removes, 0x03106B10):

```asm
0x03106b90: xor      edx, edx
0x03106b95: call     0x124d700
```

**Cause.** The follower's sweep (`sweep_own_traffic`, `src/hook.rs`) ran every tick for its first 3 s and twice a
second after that, remembered nothing it had asked for, and `destroy_entity` re-queues people every time. A person
stays live in its pool slot for a while after the game took it apart (record gone, slot not yet freed); the sweep
asked for it again, and the game's drain used the missing record. Andy's run rules the population caps out: his
rvas.json had no population keys (no hold at all), only the sweep ran, and he crashed seconds after "you show player
#1's traffic here", with 0 copies to show. Confidence: high for the mechanism (every step quoted, registers match);
medium-high that the re-asked person came from the sweep (the only path asking for the game's own people over and
over; copies and co-op removals ask once per entity).

**Guards** (`src/coop/removal.rs`, `destroy_entity_checked` in `src/hook.rs`; every co-op `destroy_entity` goes
through it): (1) live in the car or ped pool this tick, and its id names that very slot (index, kind, generation: a
slot used again is another entity); (2) its delete record exists (new keys `ped_delete_record`,
`veh_delete_record`) and is neither queued (person +0x14 bit 0, car +0x6A4 bit 0) nor being removed (person byte
+0x10 & 6, car +0x6A0 & 0xA); (3) not asked for in the last 10 s. The follower sweeps a kind only while its
population is held at 0 (the caps of 2.2/2.3; without them the game makes new traffic as fast as it goes) and only
when its records can be checked; people in a car go with the car, and the car only after each of them could. Still
at most 8 requests a tick. What is left: the game may start removing a person between our check and its drain
(within a frame); the guards take away the repeated requests, not that window. Rate-limited log lines say what was
asked and what was held back ("Co-op: traffic: removals: ...", and the first 8 "not removing ... no delete record").

## Q3. Recreating traffic on the follower

### 3.1 Option A (AI driver) or B (we drive it)

| | A: AI driver with wander / drive-to | B: kinematic copy, cosmetic driver |
|---|---|---|
| Looks | real driving, but **different** from the owner's car within seconds (other turns, other lane changes, other crashes) | the owner's car, same path |
| Network | spawn + a correction every second or two | 10 Hz states (~40-48 B each) |
| Corrections | visible teleports when the copy is pulled back | small; same code as co-op player cars |
| CPU | AI task per car | one `drive_coop_car` per car per tick (a few memory writes) |
| Code | new | exists (`src/coop/interp.rs`, `drive_coop_car` in `src/hook.rs`) |

**Recommend B** (high confidence for the reasoning, medium for the look: test T5). Both players must see the same
car hit the same lamp post; only B gives that. A is only worth trying later for far cars (> 80 m) to save bandwidth.

Native task impls, if A is tried: `TASK_VEHICLE_DRIVE_WANDER` (0x044C9430 → `task_vehicle_drive_wander_h`
0x01B7E0E0), `TASK_VEHICLE_DRIVE_TO_COORD` (0x044C9120 → 0x044DA7D0). The trainer already drives wander/drive-to
through its own keys `task_vehicle_drive_wander` 0x44DA6E0 and `task_vehicle_drive_to_coord` 0x44D8A40.

### 3.2 Spawning a copy

* Car: the co-op path (`spawn_cheat_vehicle`). Colours/livery from the owner's "spawn" message.
* Driver: `create_ped_direct` with the owner's driver model, then into the driver seat (trainer key
  `set_ped_into_vehicle_direct`, or the native's impl `set_ped_into_vehicle` 0x04C03010 from `SET_PED_INTO_VEHICLE`
  0x04BF8EA0). Make it inert: `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS` (0x04BD5CB0 → 0x013CE0A0) so it does not flee or
  get out when hit, `SET_PED_KEEP_TASK` (0x04BD95E0 → 0x02144690). A ped in the driver seat with no driving task may
  brake the car between our velocity writes: T5 compares with and without a driver.
* Peds: `create_ped_direct` with the owner's model and outfit; walk them with `TASK_GO_STRAIGHT_TO_COORD`
  (0x044C5BE0 → 0x044E7260) toward the latest snapshot plus `SET_PED_DESIRED_MOVE_BLEND_RATIO` (0x044C3900 →
  0x044EDB50) from the owner's speed, and teleport when more than 3 m off (upstream 3.3.x used the same pair, names
  only). How ambient peds walk on the owner (`TASK_WANDER_STANDARD` 0x044CA780 → 0x05E52770) does not matter for
  copies; copies follow snapshots.

### 3.3 Population type for copies

Copies must not be removed by the follower's own population code (it now wants zero ambient cars), must not count as
the follower's ambient budget, and must be skipped by our own sweeps.

* Our sweeps: the copy id set (always).
* The game: the safe bet is a value the game treats as non-random. Two candidates, chosen by T2:
  (a) leave what `spawn_cheat_vehicle` gives (internal 5 by the static reading of 1.2; whether the population code
  keeps such cars while the follower's density is 0 is exactly what T2 checks),
  (b) write internal 6 into the bits after spawning: `u32[e+0xE8] = (u32[e+0xE8] & ~0x3C0000) | (6 << 18)`. This is
  what upstream menyoo-dx12 3.3.1 does for its remote proxy cars ("pop_type = 6 in-place via
  entity_pop_type_flags_off"). `SET_ENTITY_AS_MISSION_ENTITY` (0x03C12F00 → 0x01852B70) is not an option from the
  trainer tick: it needs the current script handler (null without a script thread) and registers the entity with
  that script.
* Peds made by `create_ped_direct`: pop value unknown; T1 reads it.

## Q4. Costs and limits

* **Counts.** Not in the exe: pool sizes and the ped budget are runtime config (`[pool+0xC]`, 1.5). Upstream 3.2.x
  syncs "up to 12 nearest vehicles and 12 NPCs within 65 m" (its CHANGELOG). T6 measures a busy street.
* **Enumeration.** `find_nearby_entities_in_pool` walks every slot of a pool with `FastSafeReader`. For a scan at
  2 Hz: read the whole flags array in one `safe_read` (4 bytes x max count, a few KB), then only for live slots read
  the entity's packed position and the pop dword. With a few hundred slots per pool that should stay well under
  0.1 ms per scan (estimate; T6 can time it);
  no VirtualQuery is involved (`safe_read` is ReadProcessMemory on our own process). States at 10 Hz then read only
  the tracked entities (<= 28) by pointer, after an `is_entity_live_in_pool` check.
* **Network per follower.** Car state ~44 B (id 2, pos 12, quaternion 8 as 4 x i16, velocity 6 as 3 x i16 at
  1/100 m/s, steer/brake/flags 4, timestamp 4, header share ~8) x 16 cars x 10 Hz ≈ 7 KB/s; ped state ~24 B x 12 x
  5 Hz ≈ 1.5 KB/s; spawn messages (model, colours, driver model, outfit ~40-120 B) only on change. Round up: about
  12 KB/s down per follower, the same up for the owner per follower area. Cap: 16 cars + 12 peds per owner, nearest
  first, re-chosen at 2 Hz with a little hysteresis so cars at the edge do not flicker.
* **Spawn rate.** Follower spawns at most 2 copies per tick (model streaming); copies waiting for their model are
  simply not shown yet.

## Q5. Hints from upstream menyoo-dx12 3.3.3 and other mods

* Upstream key names (names only, values not used): `entity_pop_type_flags_off` (= our `entity_pop_flags_off` 0xE8,
  used in 3.3.1 for proxy cars), `delete_vehicle_helper`, `destroy_ped_deferred`, `destroy_vehicle_now`,
  `veh_get_ped_in_seat`, `veh_get_ped_seat_idx`, `veh_get_max_seats`, `veh_seat_mgr_driver_seat_off`,
  `veh_params_ctor/dtor`, `rainbo_ped_ambient_callsite_5/6`, `task_go_straight_to_coord`, `task_go_to_coord_simple`,
  `set_ped_desired_move_blend`, `veh_ctrl_get/set_throttle/brake/steering/handbrake`, `get_phys_velocity_inner`,
  `g_game_time_ms`. Upstream CHANGELOG 3.2.x: "Host-Authoritative Proximity Traffic & NPC Sync (<= 85 m)", up to 12
  cars and 12 NPCs within 65 m, nothing sent when apart, teardown beyond 95 m. Same shape as the design above.
  The `veh_ctrl_*` names suggest steering/throttle can be read and written: worth adding to car states later so
  copies turn their wheels.
* Kerosene (ACDevkit, commit 2e42fa0, 2026-12-07): no traffic sync; useful facts in `src/world.cpp`: the in-game
  observation in 1.2, the density natives it calls every frame (not checked in game by them), and that the game's
  `CLEAR_AREA` did not remove ordinary peds/cars.
* VISE (letilav0/VISE) native list: handler RVAs used here were each re-checked against the exe by the native hash in
  the handler (`movabs rcx, <hash>`); see the checker.

## Natives cited

Handler = the native's entry (it writes its hash with `movabs rcx, <hash>` when called with a negative argument
count); impl = what it calls with the unpacked arguments (for ped natives, after the ped handle resolver). The
checker re-verifies both for each row. Names and handler RVAs come from the VISE 1.0.2.1 native list.
`DELETE_ENTITY` and `_SET_RANDOM_VEHICLE_WANDER_ENABLED` are listed for the implementation task (script-side
delete; switching a car's random wandering off) but were not followed further. The on-roads density setter
writes 0x0A4A7D18 (read by fn 0x03110A40); the follower does not need it once the caps are 0.

| Native | Hash | Handler | Impl |
|---|---|---|---|
| `ENTITY::DELETE_ENTITY` | 0x42E65B68B32C7387 | 0x03C06FF0 | 0x03C353C0 |
| `ENTITY::GET_ENTITY_POPULATION_TYPE` | 0x492847A4521D779D | 0x03C0A5A0 | 0x03C2FD10 |
| `ENTITY::IS_ENTITY_A_MISSION_ENTITY` | 0xB24B442EEC7E6F09 | 0x03C0D820 | 0x020843F0 |
| `ENTITY::SET_ENTITY_AS_MISSION_ENTITY` | 0xF7D1A79123E63D77 | 0x03C12F00 | 0x01852B70 |
| `GRAPHICS::_SET_SCRIPT_RENDER_SCALE_LIMIT` | 0x263FB676CF507EBB | 0x04A97C20 | 0x04A97E20 |
| `MISC::CLEAR_AREA` | 0x15882A4EC477D569 | 0x03E82F40 | 0x05A9A300 |
| `MISC::CLEAR_AREA_OF_PEDS` | 0x13EF4B1E67AE2185 | 0x04BC77D0 | 0x05B84430 |
| `PED::IS_PED_A_PLAYER` | 0x73934974EDACB3CB | 0x04BCFB50 | 0x02145070 |
| `PED::SET_BLOCKING_OF_NON_TEMPORARY_EVENTS` | 0x9268240B607556B2 | 0x04BD5CB0 | 0x013CE0A0 |
| `PED::SET_PED_DENSITY_MULTIPLIER_THIS_FRAME` | 0x20E10293D13ADD21 | 0x04BD8960 | 0x04BE15A0 |
| `PED::SET_PED_INTO_VEHICLE` | 0x61E3F9C208A4F29D | 0x04BF8EA0 | 0x04C03010 |
| `PED::SET_PED_KEEP_TASK` | 0xF043FD1068E2C789 | 0x04BD95E0 | 0x02144690 |
| `PED::SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME` | 0x5E3FC76785AA9EBC | 0x04BDB5E0 | 0x04BDF5B0 |
| `PED::_ADD_POPULATION_BLOCKING_AREA` | 0xA9B6118CA4C44E16 | 0x04BC6630 | 0x04BEF750 |
| `PED::_GET_NUM_FREE_SLOTS_IN_PED_POOL` | 0x356EA71DCEC88712 | 0x04BCB700 | 0x0057A860 |
| `PED::_SET_WANDERING_PED_DENSITY_MULTIPLIER_THIS_FRAME` | 0x1DF591DA54F2AAC0 | 0x04BDBD40 | 0x04BDF080 |
| `PLAYER::_ADD_AMBIENT_BLOCKING_SPHERE` | 0xB3396977EDBC959E | 0x044FBC10 | 0x0451D020 |
| `PLAYER::_REMOVE_ALL_AMBIENT_BLOCKING_SPHERES` | 0xC450180DA3DD9F1F | 0x045053B0 | 0x04513740 |
| `PLAYER::_REMOVE_ALL_AMBIENT_NEARBY_BLOCKING_SPHERES` | 0x0BEF45D465F8523F | 0x045053F0 | 0x04513720 |
| `POPULATION::ADD_AMBIENT_SPAWN_RESTRICTION` | 0x041DB127F268CA75 | 0x044FBC70 | 0x01C29100 |
| `POPULATION::_SET_MAX_AMBIENT_PED_DENSITY_MULTIPLIER` | 0x370CEFE995818886 | 0x04506C90 | 0x04512260 |
| `TASK::SET_PED_DESIRED_MOVE_BLEND_RATIO` | 0x8E96ED3AE167D537 | 0x044C3900 | 0x044EDB50 |
| `TASK::TASK_GO_STRAIGHT_TO_COORD` | 0xB0E190742894A84B | 0x044C5BE0 | 0x044E7260 |
| `TASK::TASK_VEHICLE_DRIVE_TO_COORD` | 0x9A6288581D5D55D0 | 0x044C9120 | 0x044DA7D0 |
| `TASK::TASK_VEHICLE_DRIVE_WANDER` | 0x62CC82FFB7FEBD6A | 0x044C9430 | 0x01B7E0E0 |
| `TASK::TASK_WANDER_STANDARD` | 0xD8B095E444631F88 | 0x044CA780 | 0x05E52770 |
| `VEHICLE::GET_DRIVER_OF_VEHICLE` | 0x9C8175D8D69C4A3E | 0x04A82E70 | 0x0213CC40 |
| `VEHICLE::SET_PARKED_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME` | 0xC729E2B501205689 | 0x04A908C0 | 0x04AA0E80 |
| `VEHICLE::SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME` | 0x6F1E15F3E06E2BBB | 0x04A90FD0 | 0x04AA0520 |
| `VEHICLE::SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME` | 0x03D84ECC9F9C8B14 | 0x04A92990 | 0x04A9E360 |
| `VEHICLE::SET_VEHICLE_POPULATION_BUDGET` | 0x9A7EE6A1D6661AD0 | 0x03CD8BC0 | 0x03CDC750 |
| `VEHICLE::_CLEAR_AMBIENT_VEHICLE_POPULATION` | 0xDDC1721536129101 | 0x03CCE090 | 0x03CEA980 |
| `VEHICLE::_GET_IS_VEHICLE_PARKED` | 0x37092468DD860B52 | 0x04A83AE0 | 0x04AB1810 |
| `VEHICLE::_SET_RANDOM_VEHICLE_WANDER_ENABLED` | 0x92D2F165D48A28BA | 0x04A91020 | 0x04AA0470 |
| `VEHICLE::_SET_VEHICLE_DENSITY_MULTIPLIER_CAP` | 0x5500241FDEFFE663 | 0x04A928F0 | 0x04A9E3A0 |
| `VEHICLE::_SET_VEHICLE_DENSITY_MULTIPLIER_ON_ROADS_THIS_FRAME` | 0x48E24B3273B0167D | 0x04A92940 | 0x04A9E390 |
| `WATER::SET_CALMED_WAVE_HEIGHT_SCALER` | 0x72311B09CC69CACF | 0x04A8E870 | 0x04AA3740 |

## Risks

* **Pop-type meaning (biggest).** If ordinary traffic is internal 6/7, "mission entity" means nothing in GTA VI, and
  writing 6 into copies would not protect them either. T1 and T2 come first.
* **Frame order.** The per-frame density values are reset by 0x0095C700 / 0x0062F310; if the trainer's tick runs
  before the reset, per-frame writes are lost. The persistent caps avoid this for vehicles; for peds the max density
  has an override (`vmaxss`, 2.3).
* **Delete ring overflow** (2.5): keep deletions per frame low.
* **Deleting what the game is deleting** (2.7): a person asked to go after the game tore it down crashes the game.
  Every co-op removal checks the delete record first and is never repeated within 10 s.
* **Blocking-sphere array overflow** (2.4) if that native is ever used: no capacity check.
* **Followers lose their own traffic beyond the owner's population radius.** Acceptable inside ~120 m; that is why
  the follow distance is limited.
* **Two owners meeting:** when two owner areas touch, the later owner becomes a follower of the earlier (server
  rule) and must suppress; expect one second of swapped cars. Hysteresis on distance keeps this rare.
* **Existing global "Empty World" / Disable Traffic** writes the wrong floats today (2.1).

## Round 2: earlier, further, smoother; damage both ways

Reported on build 34855c3 (first two-player test): copies popped in and out late; a follower could not hurt
copies; a person the owner killed stood there on the follower's screen. What round 2 changes, and on what it rests.
Still protocol v2: everything new is a trailing byte, a record tail or a packet kind only sent to builds that say
they know it (`tides_coop_proto` docs, "Round 2").

### R2.1 Why copies came late, and what changed

* **The cap, not the radius.** An owner shared the 16 cars and 12 people nearest its group. On a busy street those
  are all within ~60 m, so anything further only appeared once it was among the nearest 16. Now an owner reads its
  traffic within `traffic_radius` (320 m) and shares the `traffic_cars` (32) and `traffic_peds` (24) nearest its
  group; the server sends each follower the ones nearest to it (at most 64 and 48 in a set).
* **Rates.** Whole sets (cars and people) `traffic_hz` (10) a second; between them updates of the cars within 150 m
  of the group that moved, so near cars get `traffic_update_hz` (20) samples a second, people 10. Older servers get
  the old single list (16 + 12, 10 Hz cars, 5 Hz people).
* **Packets.** A set no longer has to fit one packet: it goes in parts that share a seq. A part moves what it carries
  at once; only a complete set removes what it lacks, so a lost packet never makes copies blink. Updates never
  remove anything.
* **Bytes.** Car record 47 B (51 with a damage tail), person 30 B (32). A full set of 32 cars and 24 people is about
  2.3 KB in two packets: 23 KB/s at 10 Hz, plus updates (about 16 near cars x 47 B x 10 Hz = 7.5 KB/s): about
  30 KB/s per follower. The server caps each follower at `traffic_kbps` (48 KB/s) and drops updates before sets
  (bots test it at 10 % loss and 30 ms jitter).
* **Model loading.** The follower spawns copies within `traffic_show_cars` (260 m) / `traffic_show_peds` (150 m)
  of itself. Entries further out, and the drivers of cars about to spawn, only have their models requested (the
  "announce ring", at most 24 models at a time, every 10th tick), so they are loaded when the entry comes in.
* **Where a copy appears.** A copy is now placed where it is drawn this frame (the interpolation track's sample at
  the drawn clock, `Track::peek`), not at its newest state, which is up to 300 ms ahead of it. Car copies still go
  through the one-at-a-time spawn queue; the position is taken when the spawned car arrives, so a car whose model
  loaded late still appears where it is.
* **Grace.** A copy that leaves the list stays `traffic_grace_ms` (1.5 s; cars at least 1 s) and comes back as the
  same entity if it returns: cars at the edge of the caps no longer blink.
* **Stop-and-go.** The same reading again within 400 ms (an update and a set can carry it) is not pushed as a new
  sample, or the copy would stop for a moment.

### R2.2 Owner to follower: what the owner's game did

Read on the owner at every scan, sent as record tails only when there is something to say (an unhurt car or person
costs nothing):

* **Person.** Dead (`is_ped_dead_safe` or health 0), knocked over (`read_ped_ragdolling`, the player-sync reader),
  health share (`read_ped_health`, which does not create the component). The follower kills the copy once with
  `set_ped_health_value(0)` (`health_comp_set_health`, the game's own death: the path player copies use), knocks it
  over with `trigger_ped_nm_ragdoll` (again after 1.2 s if it got up while the owner's is still down), and sets its
  health to the owner's share. A dead or knocked-over copy is not walked: the body lies where it fell until the
  owner's game removes it (it leaves the list), then goes after the grace. People already dead when first seen are
  spawned after the living, and killed on arrival.
* **Car.** Part health from the verified getters (sync-state NOTES section 11: engine, body and petrol tank health
  are one minus the part's damage, 0..1). **Wrecked** = engine at 0. **Blown up** = engine and petrol tank at 0,
  said for 3 s after the owner's game saw the change (a car that was a wreck when first seen is never said to blow
  up, so a follower arriving later does not set off old blasts). The follower puts the part health on the copy with
  the verified setters (as player cars) and blows the copy up once with `spawn_explosion_at` (the explosive-ammo
  helper: `add_explosion_native`, else `add_explosion`), tag 1 at the car 0.4 m up, as the trainer's own "explode
  vehicle". *Inference, in game R2-5*: that an exploded car reads 0 for engine and petrol tank; nothing in the exe
  was found that says "exploded" (no `EXPLODE_VEHICLE` or `IS_ENTITY_DEAD` key exists in this workspace).
* **On fire.** No verified reader exists, so `cstat::ON_FIRE` is never set (the bit is kept for later). A blast
  started by `spawn_explosion_at` sets fire by itself.

### R2.3 Follower to owner: hits

* **Copies can be hurt.** With hits on (`traffic_hits`, and a server that says round 2), copies spawn without the
  damage proofs player copies get (`call_damage_proof(false)` clears the six proof flags), cars too. They still
  ignore events (`set_traffic_person_inert`), so they do not flee, but bullets, blasts, melee and cars hurt them.
  With hits off they are proofed as before.
* **Detection.** Ten times a second the follower reads the copies within 150 m: person health share, dead,
  knocked over; car part health and whether its cosmetic driver is dead. A health drop of 4 % or more, a part drop
  of 3 % or more (collected and sent at most every 250 ms per copy), death, a knock-over the owner did not cause,
  engine at 0 (wrecked), engine and petrol tank at 0 (blown up), and a dead driver become hits (`hit::DAMAGED`,
  `KILLED`, `RAGDOLL`, `EXPLODED`, `DRIVER_KILLED`). Kills, wrecks and blasts are sent three times 150 ms apart with
  one seq; the owner applies each (attacker, seq) once. At most 20 new damage hits a second; the server allows 30.
* **No echoes.** Copies within 25 m of a blast the owner's game had (put on a copy here) are not read for hits for
  3 s, and a copy is not read for 0.5 s after the owner's state was put on it: what happened there is not sent back.
  A healthier state from the owner is not put back on a copy for 1.5 s after a hit (the hit may still be on its way).
* **Confirmation.** A copy killed or wrecked here waits for the owner's game to say so too (its next set). If it
  does not within 5 s (the hit was lost, or the owner's game disagrees), the copy is removed and spawned again as it
  is there.
* **Owner.** The server checks that the sender follows that owner, the id is one of the owner's entities of that
  kind within 250 m of the sender, and the rate; it passes the hit with the owner's own key and the attacker. The
  owner's game applies it to the real entity: `set_ped_health_value(0)`, `apply_ped_health_damage` (share x maximum),
  `trigger_ped_nm_ragdoll`, part health lowered to the hit's (never raised) or the engine to 0, `spawn_explosion_at`
  at the car, or the driver killed. Never the player, the car the player is in, or another player's copy.

### R2.4 Cost of the readers

Every reader is by entity pointer after the pool walk (`find_nearby_entities_in_pool`, `FastSafeReader`, no
VirtualQuery per frame). The part health getters and setters take a script handle: `get_entity_script_handle`
(`get_script_handle_for_entity` `0x02A6520`, mode 2) looks the entity's handle up and only creates one when it has
none, so reading every shared car 20 times a second adds one handle per car, not one per read. No new rvas.json keys:
every function used is already in `config/rvas.json`; a missing key disables only its part and says so once in the
log ("traffic: ... missing from rvas.json ...").

## In-game tests (for the implementation task)

* **T1 census.** Log for every live vehicle and ped within 100 m: internal pop `(u32[e+0xE8] >> 18) & 0xF`, previous
  `(>> 22) & 0xF`, script value via `get_entity_pop_type_h`, `IS_ENTITY_A_MISSION_ENTITY`, parked (1.3), has driver,
  driver is player. Do it on a busy street, at a parking lot, during a story mission, and after spawning a car with
  the trainer and a ped with `create_ped_direct`. Decide the allow-list of 1.2 and the copy value of 3.3.
* **T2 copy survival.** With follower suppression on (caps 0), spawn 5 copies, do not drive them, walk 100 m away and
  look away for 60 s, come back. Once with the spawn's own pop value, once with internal 6 written. Keep the variant
  where all five survive.
* **T3 densities.** Caps 0 (no per-frame calls): count new cars appearing in 2 minutes of driving. Then per-frame
  setters only (caps 1.0). Then `max_ambient_ped_density_set(0)` for peds. Confirms 2.2/2.3 and the frame order.
* **T4 clear ambient cars.** Call `clear_ambient_vehicle_population` (0x03CEA980) once; count cars before and after.
* **T5 copy looks.** Drive a copy with `drive_coop_car` at 10 Hz snapshots, with and without a driver ped; watch for
  braking jerks and wheel rotation.
* **T6 counts.** On the busiest street found: live vehicles and peds within 65 m and 100 m, `[pool+0xC]` and
  `[pool+0x10]` of both pools, `ped_pool_free_slots()`, and the delete ring size `[0x0A4A0408]`.
* **T7 old floats.** Read 0x06DC9B8C and 0x06DC9B98 with Disable Traffic off and on; check render scale and water
  look with it on (confirms the bug in 2.1).
* **T8 two owners.** Two players approach from 300 m; check the hand-over (follower suppresses, copies appear,
  nothing doubled) and the release at 120 m (copies go, own traffic returns within ~10 s).
* **T9 follower crash (2.7).** Two players walk and drive together for 10 minutes, part beyond 120 m and meet again
  three times. No crash; the follower's log shows "traffic: removals: ..." lines every few seconds while it sweeps,
  and any "not removing ... no delete record" line is a request the old code would have crashed on.

Round 2 (both players on this build and its server):

* **R2-1 range.** Drive side by side down a busy street, then 100 m apart. Copies should appear 200-260 m out (cars)
  and 100-150 m (people), not pop in close. The follower's log line every 30 s ("traffic: showing player #N's: C cars
  listed (S spawned) ...; L lists/s of which U updates/s") should show about 10 sets and 10 updates a second.
* **R2-2 no blinking.** Stand where traffic thins out at the edge; copies should not vanish and come back.
* **R2-3 owner kills.** The owner shoots a pedestrian: the follower's copy falls dead and stays there until the
  owner's game removes the body. The owner knocks someone over with a car: the copy falls too.
* **R2-4 owner wrecks.** The owner shoots a car's engine until it dies: the follower's copy shows the same damage
  (smoke) and stops where the owner's car stops.
* **R2-5 owner blows a car up** (explosive ammo or a grenade). The follower sees one blast at the copy; the owner's log
  says "traffic: your traffic car #K blew up (engine E, body B, petrol tank P)". If it never says so, an exploded car
  does not read 0 for engine and petrol tank: note the values in that line or in "damage set" lines and report.
* **R2-6 follower kills.** The follower shoots a pedestrian copy and runs another over: the follower's log says "traffic:
  you killed person #N: told player #M"; the owner's log says "traffic: player #F killed your person #N: done here
  too" and that person dies in the owner's game. Bodies stay on both screens.
* **R2-7 follower wrecks and blows up.** The follower shoots a moving car's driver ("you killed the driver of car #N"),
  then blows the car up: the owner's car stops, then blows up where it is in the owner's game; one blast on each
  screen, no second blast on the follower's.
* **R2-8 lost hits.** With an owner on an older build (or `traffic_hits = false` on the owner), the follower kills a
  person: after 5 s "traffic: person #N you killed is alive in player #M's game ...: shown alive again" and the
  person is back.

## Confidence summary

| Claim | Confidence |
|---|---|
| Pools, id format, live test (1.1) | high |
| Pop field at +0xE8 bits 18-21, writer from params+0x638, mission test 6/7 | high |
| Meaning of internal values; which value ordinary traffic has | **open** (T1) |
| Parked flag, driver lookup, player test (1.3-1.5) | high |
| `veh_density_mult_1/2` are not densities (2.1) | high |
| Vehicle per-frame densities and persistent caps (2.2) | high (code), medium (effect, T3) |
| Ped per-frame density and max ambient ped density (2.3) | high (code), medium (effect, T3) |
| Area natives (2.4) | medium (code), low (effect) |
| destroy_entity is a deferred ring buffer (2.5) | high |
| The game's delete steps; a person's record is not null-checked; destroy_entity re-queues people (2.7) | high |
| The follower crash came from the sweep re-asking for torn-down people (2.7) | medium-high |
| Option B for copies (3.1) | high (reasoning), medium (looks, T5) |
| Pop value for copies (3.3) | open (T2) |
| Counts/bandwidth (4) | medium (estimates; T6) |
| Round 2 rates, sets in parts, grace, bytes (R2.1) | high (unit, server and bots tests); looks: in game R2-1, R2-2 |
| Part health getters/setters for traffic cars (R2.2) | high (sync-state section 11) |
| "Blown up" = engine and petrol tank at 0 (R2.2) | **open** (in game R2-5) |
| Kill / knock over / blast paths on copies and on the owner's traffic (R2.2, R2.3) | high (the player-sync and explosive-ammo paths); effect in game R2-3 to R2-7 |
| Copies hurt by the world once their proof flags are cleared (R2.3) | medium (in game R2-6) |

## How to re-check

From `menyoo-dx12-src`:

```
python -I docs/research/traffic/tools/check_notes.py
```

It hashes the exe, decodes every quoted instruction above and in `disasm/*.txt`, checks every function in
`rvas-proposed.json` is a function start that is dumped and named here, every native handler contains its hash and
calls the listed implementation, every global is referenced by the listed functions, every offset appears in its
evidence instruction, and the data tables. Options: `--exe`, `--pylib`, `--no-sha`.
