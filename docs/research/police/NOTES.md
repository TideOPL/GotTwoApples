# Police and wanted level in co-op traffic

Research for the follow-up task that fixes police in shared traffic. Docs only: no trainer code was changed.
The person's report: *"Cop cars / wanted system is a bit buggy and spawns in the wrong variant of vehicles."*

Exe: `game_scarlett_master.exe` 1.0.2.1, sha256 `e95020b2…8993` (the same build as `docs/research/traffic` and
`docs/research/looks`). Everything below was read from that exe with `re-tools` (capstone + pefile). Every
instruction quoted in an `asm` block, every dump in `disasm/` and every key in `rvas-proposed.json` is re-checked
against the exe by `tools/check_notes.py` (see *How to re-check*). Native names come from the VISE catalogue for
1.0.2.1; each handler was checked to hold that native's hash and to reach the listed inner function. A name tells
you what the native is called, not what every argument means: where the meaning comes only from the name, the
text says so.

## Verdict

1. **The wrong variant has a clear cause: a copy only gets the model's default look.** In this game a police car's
   look (agency livery, paint, light bar and other parts) is a *kit + preset* chosen when the car is created. A copy
   spawned by model hash runs the same creation code, finds no preset in its look record and takes the model's
   **default preset**, which is a fixed pick (the first preset of the model's kits not marked by bit 0 of its
   definition flags). The owner's police car almost always used a different preset, so the follower sees the
   same model in the wrong variant. Fix: send the owner car's kit, preset and fitted items for traffic cars (at least
   police ones) and apply them on the copy the same way player-car looks are applied (`veh_apply_preset_native`, then the
   item diff, see `docs/research/looks/NOTES.md`). Nothing in the preset path is special to police, so that recipe
   works for police cars. Confidence: **high** for the mechanism; **medium** that this is exactly what the person saw
   (test T1).
2. **Sirens and lights are a separate per-car state.** `IS_VEHICLE_SIREN_ON` reads the door-lock component's siren
   state (byte +0x60, bits 3-5, values 0-5). The trainer's `veh_set_siren_h` (`SET_VEHICLE_SIREN`) only flips a
   flag in another component. To mirror sirens, send the owner car's siren state and apply it with
   `_SET_EMERGENCY_VEHICLE_SIREN_STATE` (inner 0x04AA26A0) *after* the preset, because the game only accepts a
   state the car has an item for. Confidence: **high** for where the state lives; **medium** for what a copy with an inert
   driver shows and plays (test T6).
3. **The game keeps a table of dispatched cops, and our sweep ignores it.** The cops the wanted system sends are
   registered in a 110-slot table (`0x09999C80`) that holds the cop's ped handle and the player it was sent for.
   Police cars are created with the same population type as ordinary traffic (5, `POPTYPE_RANDOM_WANDER`, now named),
   so the population type cannot tell them apart. Neither the owner scan nor the follower sweep
   checks for police, so:
   * the **follower deletes its own dispatched cops** (stars but cops vanish; the game sends more, which also vanish);
   * the **owner shares its dispatched cops as plain traffic**: default look, no siren, inert driver, so they no
     longer act like a chase on the follower's screen.
   Confidence: **high** (the table and the trainer code), **medium** for dispatched units' population type (test T4).
4. **The trainer's "ignored by all" uses the wrong natives and can switch cop dispatch off.** rvas.json
   `set_everyone_ignore_player` (0x02F52320) is really the inner of `SET_DISPATCH_COPS_FOR_PLAYER`, and
   `set_police_ignore_player` (0x02F522C0) is the inner of `_SET_WANTED_ALERT_SUPPRESSION_BLOCKED`.
   `apply_ignored_by_all(false)` (menu toggle off, *Fix world prompts*) writes 0 to the dispatch flag of the local
   player, so after that the player may get stars but no cops. Confidence: **high** that the trainer writes this
   flag; **medium** that 0 means "no cops" (from the native's name; test T5).
5. **Recommended design:** keep the wanted level per player. Each game runs its own wanted system and dispatch.
   Share each player's dispatched units with peers as copies with the right look and siren, whoever owns the
   traffic. Followers must never sweep dispatched units. Ambient police patrols stay ordinary traffic but get the
   look recipe and siren state. Details, costs and risks are in Q4.

## Q1. Why police copies show the wrong variant, and what a copy needs

### How the game marks a car as police

`VEHICLE::_IS_LAW_ENFORCEMENT_VEHICLE` (handler 0x04A89010, inner 0x04AA8490) resolves the handle and tail-calls
`veh_is_law_enforcement` 0x0506C670. That tests the joaat tag **"police"** (0x79FBB0C5) in a 160-bit tag set at
**vehicle component +0x680** (component 0xD, `veh_delete_record` 0x04DB6340). If the vehicle has no component, it
falls back to the model: `model_is_law_enforcement` 0x056AABA0 reads byte +0x407, bit 2, of the model record.

```asm
0x0506c67a: call     0x4db6340
0x0506c684: add      rax, 0x680
0x0506c68a: mov      edx, 0x79fbb0c5
0x0506c697: jmp      0x1a2a90
0x0506c69c: mov      ecx, dword ptr [rsi + 0x5c]
0x0506c6a4: jmp      0x56aaba0
0x056aaba9: mov      al, byte ptr [rax + 0x407]
0x056aabaf: and      al, 4
```

The tag set is five dwords. `tags_test` 0x001A2A90 looks the tag hash up in the global tag table `0x08566280` and
does a `bt`. `tags_add` 0x0049FDC0 sets one bit, and `tags_or` 0x00890730 ORs one set into another:

```asm
0x001a2ac0: mov      ecx, dword ptr [rsi + rcx*4]
0x001a2ac3: bt       ecx, eax
0x0049fdfa: or       dword ptr [rsi + rcx*4], eax
0x00890732: or       dword ptr [rcx], eax
0x00890749: or       dword ptr [rcx + 0x10], eax
```

The same +0x680 set is checked against a list of required tags elsewhere (0x00D35E5B..0x00D35EE3 in
`disasm/q1-police-identity.txt`), so tags on the vehicle drive game logic in general, not only this native.

Peds: `PED::_IS_PED_A_COP` (handler 0x03E8C080, inner 0x05DC3680) → ped component (`ped_delete_record` 0x04E59150) →
`ped_is_cop` 0x04EF62D0, which tests **byte +0x3C bit 0**:

```asm
0x05dc368f: call     0x4e59150
0x05dc369d: jmp      0x4ef62d0
0x04ef62d5: test     byte ptr [rcx + 0x3c], 1
```

### How the game picks a police car

Police models are picked **by tag**. Two spawners build a model request whose required-tag set (request + 0x1330)
gets the "police" tag through `tags_add`, then ask 0x00950480 for a matching model:

* `police_vehicle_spawn` 0x02D2E830, a virtual method (no direct callers; 54 pointers to it in `.rdata`). It
  queues the vehicle with the picked model at params+0x630 and the qword 0x500000004 at params+0x634, i.e.
  params+0x634 = 4 and params+0x638 = **5**. The traffic notes showed that the vehicle population type is taken from params+0x638, so
  the pop is **5 = `POPTYPE_RANDOM_WANDER`**, exactly like ordinary traffic.

  ```asm
  0x02d2e9de: mov      edx, 0x79fbb0c5
  0x02d2ea24: call     0x49fdc0
  0x02d2ea34: call     0x950480
  0x02d2eaa4: movabs   rdx, 0x500000004
  0x02d2eab7: mov      dword ptr [rdi + 0x630], eax
  0x02d2eabd: mov      qword ptr [rdi + 0x634], rdx
  ```

* `ambient_police_helper` 0x0310CBF0, called by the ambient car spawner 0x0310A8E0 (at 0x0310B637). It works from
  the population-set store `0x0A9EC8E0` and builds a second request with the "police" tag:

  ```asm
  0x0310cc44: mov      rax, qword ptr [rip + 0x78dfc95]
  0x0310d004: mov      edx, 0x79fbb0c5
  0x0310d0dd: call     0x49fdc0
  0x0310d0ef: call     0x950480
  ```

Which jurisdiction or agency a model belongs to comes from population sets. `LAW::_GET_JURISDICTION_AT_COORDS`
(0x03E860C0) and `LAW::_GET_COP_POPULATION_SET_FOR_JURISDICTION` (0x03E84F40) return them, and
`VEHICLE::_PICK_VEHICLE_MODEL_FROM_POPULATION_SET` (0x04A8C4F0, inner 0x0213B970) picks a model plus a second u32
from one. What that second value means is open. None of this matters for copies: the owner already picked the model
and we copy its hash exactly. **The model is right on copies. What differs is the look.**

### Where the look comes from, and why a copy gets the default

Every vehicle runs `veh_init_look` 0x003303F0 when it is created (called from 0x051EC740). It reads the vehicle's
look record (`veh_look_record` 0x004A90C0 = vehicle component +0xF8: kit at +0, preset at +0x48). If the record is
invalid or empty (kit and preset both 0, which jumps to the same default path at 0x003308C3), it clears it and asks `veh_default_preset_for_model` 0x03815BC0 → `veh_default_preset` 0x03815A10. With a
preset it tail-jumps into `veh_apply_preset` 0x03815BE0 (the function `veh_apply_preset_native` uses):

```asm
0x00330409: call     0x4a90c0
0x00330411: mov      ebp, dword ptr [rax]
0x00330413: mov      ebx, dword ptr [rax + 0x48]
0x0033042f: call     0x3815820
0x0033045c: call     0x3815bc0
0x00330476: mov      dl, 1
0x00330478: mov      r8d, ebx
0x0033048e: jmp      0x3815be0
0x004a90c9: add      rax, 0xf8
```

`veh_default_preset` looks the model up by its 64-bit hash in the model-kits store `0x0A922F30` (entries offset from
the shop data base `0x0AB83EC0`). It walks the model's kits (+0x44 count, +0x48 list), and in each kit the presets
(+0x2C count, +0x30 list). It returns the **first preset whose definition byte +0x80 has bit 0 clear**
(`preset_def_flag` 0x00005970 is `and al, 1`). Failing that, it returns the first preset of the kit named like the
model. There is no randomness:

```asm
0x03815a20: mov      r8, qword ptr [rip + 0x710d509]
0x03815af4: mov      ebx, dword ptr [r11 + 0x44]
0x03815b01: mov      r12, qword ptr [r11 + 0x48]
0x03815b17: mov      r13d, dword ptr [rax + 0x2c]
0x03815b34: mov      cl, byte ptr [rax + 0x80]
0x03815b3a: call     0x5970
0x03815b41: je       0x3815ba1
0x03815ba1: mov      eax, dword ptr [r15 + 0x20]
0x00005972: and      al, 1
```

A copy is created with an empty look record, so it always gets that default. The owner's police car was created by
the spawners above, which give it its own preset (agency livery and so on), stored in its look record and mod
component (kit +0x2E0, preset +0x2E4; see the looks notes).

### What applying a preset does to the tags

`veh_apply_preset` calls `veh_kit_set` 0x03D452C0 at 0x03815EF5 and the preset writer 0x03D45450 at 0x03815EFF.
`veh_kit_set` finds the kit in the kit store `0x0A922F20` and stores it at mod component +0x2E0. It fills the kit's
tag bits at mod component +0x2E8 and **ORs them into the vehicle's tag set at +0x680**:

```asm
0x03815ef5: call     0x3d452c0
0x03815eff: call     0x3d45450
0x03d452c7: cmp      dword ptr [rcx + 0x2e0], edx
0x03d452d3: mov      r8, qword ptr [rip + 0x6bddc46]
0x03d453ba: mov      dword ptr [rcx + 0x2e0], eax
0x03d453fc: add      rsi, 0x2e8
0x03d45403: lea      rcx, [rax + 0x680]
0x03d4540d: call     0x890730
```

So applying the owner's kit/preset to a copy also gives the copy the kit's tags. Whether the bare model already
carries "police" in the instance set (so `_IS_LAW_ENFORCEMENT_VEHICLE` is true on a bare copy) is **open**: tags
are only ever ORed, and the model-level flag at +0x407 exists. Test T2 settles it.

### Sirens and emergency lights

Three different things, on two components:

| What | Where | Read | Write |
|---|---|---|---|
| Siren state 0-5 (lights and siren pattern) | door-lock component (`get_veh_door_lock_comp` 0x04E9DBE0) byte **+0x60 bits 3-5** | `IS_VEHICLE_SIREN_ON` 0x04A8A7E0 → 0x04AA6E70 → `siren_state_on` 0x051BA590 (`test cl, 0x38`) | `_SET_EMERGENCY_VEHICLE_SIREN_STATE` 0x04A8F360 → 0x04AA26A0 → `veh_siren_state_set` 0x019B8100 |
| Siren flag | component 0x4E24670, dword +0x18 bit 5 | (none found) | `SET_VEHICLE_SIREN` 0x04A94660 → 0x04A9C510 (= trainer `veh_set_siren_h`) |
| AI may use siren | vehicle | | `_SET_VEHICLE_AI_CAN_USE_SIREN` 0x04A91A20 → 0x04A9F730 |
| Siren with no driver (audio) | audio flag 0x24 | | `AUDIO::SET_SIREN_WITH_NO_DRIVER` 0x04BF9430 → 0x05E8F9C0 |

```asm
0x04aa6ea9: mov      cl, byte ptr [rax + 0x60]
0x04aa6eb0: jmp      0x51ba590
0x051ba590: test     cl, 0x38
0x04aa26d4: cmp      esi, 3
0x04aa26d9: cmp      edi, 5
0x04aa26f1: mov      dl, 4
0x04aa2702: call     0x19b8100
0x04a9c54c: mov      ecx, dword ptr [rax + 0x18]
0x04a9c551: and      edx, 0x20
0x04a9c566: mov      dword ptr [rax + 0x18], ecx
```

`veh_siren_state_set(comp, source=4, state, mode, p4, force)` only changes anything when the state differs or
`force` is set. For a non-zero state it checks that the car has that state's item, looking up the hash from the
table at `0x065462B0` = [0, 0x4033CB99, 0xD3E033B7, 0x30A142F2, 0x4B149EA1, 0x27C96086] in the list at comp
+0x6C/+0x70. If the car lacks it but has item 0x4033CB99, it uses state 1. Then it writes bits 3-5:

```asm
0x019b8113: movzx    r13d, byte ptr [rcx + 0x60]
0x019b8156: lea      rax, [rip + 0x4b8e153]
0x019b815d: mov      r8d, dword ptr [rax + rbx*4]
0x019b8166: call     0x3d1ddc0
0x019b8174: mov      r8d, 0x4033cb99
0x019b81a0: and      r13b, 0xc7
0x019b81a4: and      al, 0x38
0x019b81a9: mov      byte ptr [rsi + 0x60], r13b
```

Where the per-car item list at +0x6C/+0x70 comes from was not traced. Because a state is refused without its item,
**apply the preset first, then the siren state**. The trainer already masks these bits (`VEH_SIREN_BITS = 0x38` on
the door-lock component), so the owner can read the state directly: `(byte [doorlock+0x60] >> 3) & 7`.

Extras: `IS_VEHICLE_EXTRA_TURNED_ON` (0x04A8A040 → 0x04AA7860) reads byte +0x5A bit 1 of an entry of component
0x4F1BF10. On this build extras and toggles are kit items (looks notes), so the item diff should carry them. That
extras need nothing else is **open** (test T1 compares them).

### What a police copy needs

1. Model (already sent).
2. Kit, preset and fitted items: the looks recipe. Read on the owner from `get_veh_mod_comp` (+0x2E0 kit, +0x2E4
   preset, +0x304/+0x308 items). Apply on the copy with `veh_apply_preset_native` 0x04ABD8E0 (inner of
   `_APPLY_VEHICLE_PRESET_BY_HASH`, handler 0x04A7E950), then add/remove items. Paint comes with the preset and items
   (paint slots are mod slots, looks notes).
3. Siren state 0-5 from door-lock +0x60 bits 3-5, applied with 0x04AA26A0 after step 2.
4. Optionally `SET_SIREN_WITH_NO_DRIVER(copy, true)` so a copy with an inert driver still plays its siren (test T6).

## Q2. Wanted system and dispatch

### The dispatched-unit table

Dispatched law units are registered in a global table of **0x6E = 110 record pointers at `0x09999C80`**. The
live-record count is the byte at `0x09999FF8`, and the byte at `0x09999FF9` counts those whose player object is
active. A record holds:

* **+0x58**: the unit's handle in the ped pool `0x0ABB6918` (the trainer's `ped_pool`);
* **+0x88**: the handle of the player object it was sent for (pool `0x0A02CEB8`);
* +0xA4: its slot index;
* +0xA6: flags (bit 3 frees the slot on the next recount).

`dispatch_unit_register` 0x02F42C00 refuses a new record when the record pool at `[0x09E44DC8]` is full (+0xC ==
+0x10) or the ped's pool flag byte +0x37 bit 0 is set. Otherwise it clones the record into the first free slot
through `dispatch_table_insert` 0x02F43250. `dispatch_table_recount` 0x04FB5840 recounts the table.

```asm
0x02f42c06: mov      rax, qword ptr [rip + 0x6f021bb]
0x02f42c0d: mov      edx, dword ptr [rax + 0xc]
0x02f42c10: cmp      edx, dword ptr [rax + 0x10]
0x02f42c19: mov      r8d, dword ptr [rcx + 0x58]
0x02f42c26: mov      rax, qword ptr [rip + 0x7c73ceb]
0x02f42c65: test     byte ptr [r8 + rdx + 0x37], 1
0x02f42c85: cmp      edi, 0x6e
0x02f42c91: call     0x2f43250
0x02f43269: lea      rcx, [rip + 0x6a56a10]
0x02f4327c: mov      word ptr [rsi + 0xa4], di
0x02f43283: inc      byte ptr [rip + 0x6a56d6f]
0x04fb5873: mov      ecx, dword ptr [rax + 0x88]
0x04fb5886: cmp      dword ptr [rax + 0x2b58], 1
0x04fb5897: test     byte ptr [r15 + 0xa6], 8
0x04fb58b8: mov      byte ptr [rip + 0x49e4739], dil
0x04fb58bf: mov      byte ptr [rip + 0x49e4734], bl
```

`LAW::_GET_DISPATCHED_LAW_PEDS_FOR_PED` (handler 0x03E85290, inner `get_dispatched_law_peds_h` 0x03EB2B70) uses
`dispatch_collect_for_ped` 0x003F1440. For each record it checks `dispatch_rec_valid` 0x003F15C0, takes the
record's player object (`player_obj_from_handle` 0x04FCDFB0), compares that player's ped (player object +0x2A78)
with the given ped, and returns the unit's ped from the ped pool:

```asm
0x003f1452: cmp      byte ptr [rip + 0x95a8b9f], 0
0x003f1476: lea      r13, [rip + 0x95a8803]
0x003f14a7: mov      r14d, dword ptr [rax + 0x58]
0x003f14ab: mov      r15d, dword ptr [rax + 0x88]
0x003f14c4: call     0x4fcdfb0
0x003f14ce: mov      edx, dword ptr [rax + 0x2a78]
0x003f152e: cmp      rax, rbx
0x003f1544: mov      rcx, qword ptr [rip + 0xa7c53cd]
0x003f1599: mov      qword ptr [rcx + rax*8], rdx
0x003f15cc: mov      rax, qword ptr [rip + 0xa7c5345]
0x04fcdfb8: mov      rdx, qword ptr [rip + 0x505eef9]
```

**How to tell dispatched units from traffic:** walk the 110 slots, collect the ped handles at +0x58 (and the player
at +0x88). A ped in that set is a dispatched unit. A vehicle with such a ped in any seat is a dispatched vehicle. This is
a plain memory read, cheaper than the native, which needs a script array. Wider tests, which also match
ambient patrols: `_IS_PED_A_COP` (ped component +0x3C bit 0) and `_IS_LAW_ENFORCEMENT_VEHICLE` (tag "police").

That the table holds peds only (not their cars) is inferred from the native's name and the ped-pool lookups;
confidence **high** for peds, cars are reached through their occupants.

### Spawning, budget, population type

* **Who spawns.** `LAW::_REQUEST_POLICE_SPAWN_AT_COORDS` (0x03E8F7F0, inner 0x03E974A0) shows the request
  path. It finds the player's law object (0x03E97520), and with the law manager `0x0A9515F0` it queues a request
  through 0x02F38E10, a 0x40-byte entry in an array on the player object (cap +0x23A0, count +0x23A4, data +0x23A8).
  0x02F39F40 consumes those entries and turns them into response objects (0x0165E650). Ordinary wanted-level dispatch presumably uses the same
  machinery; the exact spawn call that creates the cop ped and car was not traced.
* **Own budget.** The record pool at `[0x09E44DC8]` and the 110-slot table are dispatch's own limits. The
  trainer's population caps (`veh_density_cap_*`, `max_ambient_ped_density` and the per-frame density floats)
  are different globals. `PED::SET_CREATE_RANDOM_COPS` (0x04BD5F60 → 0x04BE37F0) writes the bytes `0x06DD58A8` and
  `0x06DD58AA` in the ped-population block. The trainer never writes them, so random cops are not switched off
  by the caps; they are just held down by the density caps like other ambient peds. **Open:** whether the
  follower's zero caps stop the *actual* creation of dispatched peds and cars (test T3). Answered as "probably not"
  (medium) in "Followers and wanted levels" below; the trainer lifts the caps when no unit comes.

  ```asm
  0x04be37f0: mov      byte ptr [rip + 0x21f20b2], cl
  0x04be37f6: mov      byte ptr [rip + 0x21f20ae], cl
  ```
* **Population type.** Police cars from `police_vehicle_spawn` get pop 5 (`POPTYPE_RANDOM_WANDER`, see Q1), the same
  as ordinary traffic. The census in the trainer log (cars `[5: 59, 7: 5]`, people `[3: 41, 5: 6, 7: 1]`) fits that.
  Whether wanted-level dispatch units also get 5 (rather than 1/2, or a mission type) is **open** (test T4). Either
  way, **the trainer's pop filter (by default it skips only value 8) does not protect them**.
* **Value 5 named.** The traffic notes left entry 5 of the `POPTYPE` table at `0x0652C770` unnamed. Its hash
  0xF52FE1BF is joaat("POPTYPE_RANDOM_WANDER").

### What the current co-op code does to police

From `src/hook.rs` / `src/coop/traffic.rs` as they are today:

* `scan_own_traffic` (owner) skips player cars and pops in `traffic_skip_pop` (by default only value 8, `REPLAY` in the table above). Dispatched cops and their
  cars are **shared as ordinary traffic**: model only, kinematic copy, inert driver. On the follower they look like
  random parked-colour cop cars drifting along the owner's chase path.
* `sweep_own_traffic` (follower) deletes everything near the follower except `traffic_exclusions` (session entities,
  peers, own ped/cars, trainer-spawned lists). **The follower's own dispatched cops and cars are deleted.** If the
  follower is wanted, dispatch keeps sending units and the sweep keeps removing them: wasted spawns, cops
  appearing and vanishing. The long run of "removals: N cars, N people asked to go" lines in the follower log is
  consistent with that, though it also includes ordinary leftovers.
* `TrafficCar` (protocol) has no kit, preset, items, siren or role field. The round-2 work going on now adds a status
  tail (health, wrecked, fire) and a `LIGHTS` flag; the police fields of Q4 would extend that format.

## Q3. Wanted-level natives and functions

| Native | Handler | Inner | What it does (verified) |
|---|---|---|---|
| `PLAYER::GET_PLAYER_WANTED_LEVEL` | 0x03E885A0 | 0x0053C100 | `ped_player_info` 0x0053C150 → `get_wanted_component` 0x04F68B80; returns [info+0x5F2C] unless the override at [info+0x56F0] answers |
| `PLAYER::SET_PLAYER_WANTED_LEVEL` | 0x03E91DB0 | 0x03E952C0 | `set_wanted_level` 0x02367480(ped, level, 1, 1, 1) (trainer key) |
| `PLAYER::CLEAR_PLAYER_WANTED_LEVEL` | 0x03E83400 | 0x03EB8530 | clears through 0x020A0320 → 0x05828B60(x, 5, 0) |
| `PLAYER::SET_MAX_WANTED_LEVEL` | 0x03E90B70 | 0x03E960C0 | clamps to 6, jmp 0x0582F070 → 0x0582F080 (trainer `set_max_wanted_level`) |
| `PLAYER::GET_MAX_WANTED_LEVEL` | 0x03E86760 | 0x03EB0D10 | |
| `PLAYER::_IS_WANTED_LEVEL_DISABLED` | 0x03E8C7E0 | 0x020A0A20 | |
| `LAW::GET_WANTED_SCORE` | 0x03E88620 | 0x03EAF350 | |
| `PLAYER::SET_DISPATCH_COPS_FOR_PLAYER` | 0x03E90440 | 0x03E966D0 | `player_obj_by_index` 0x01397390, needs [obj+0x2B58]==1, jmp 0x02F52320: bit 7 of [obj+0xB271], [[obj+0x2AA0]+0x4017], [..+0x1AC4] = the bool |
| `LAW::_SET_WANTED_ALERT_SUPPRESSION_BLOCKED` | 0x03E91A00 | 0x03E95590 | same lookup, jmp 0x02F522C0: bit 32 of qword [obj+0xB240] |
| `PLAYER::SET_POLICE_IGNORE_PLAYER` | 0x03E90FF0 | 0x03E95C70 | takes the ped; entry 6 with hash 0x48391B87 on component 0x51CCAF0 (+0x10), else `police_ignore_fallback` 0x03E95CD0 (bit 11 of [0x20A0320(ped)+0x10]) |
| `PLAYER::SET_EVERYONE_IGNORE_PLAYER` | 0x03E90490 | 0x03E96610 | same as above with entry 7 |
| `LAW::_SET_WANTED_SUPPRESSED` | 0x03E91E30 | 0x03E952A0 | bit 7 of the global byte `0x0A1E8940` (all players) |
| `PED::SET_CREATE_RANDOM_COPS` | 0x04BD5F60 | 0x04BE37F0 | bytes `0x06DD58A8`, `0x06DD58AA` |
| `LAW::_SET_WANTED_DISPATCH_SEARCH_ENABLED` | 0x03E91C20 | 0x03E953C0 | not decoded |
| `LAW::_SET_USE_DISPATCH_RESPONSE` | 0x03E917C0 | 0x03E95740 | not decoded |
| `LAW::_SET_INCIDENT_DISPATCH_ENABLED` | 0x03E90830 | 0x03E962C0 | not decoded |
| `LAW::_SET_MISSION_DISPATCH_ENABLED` | 0x03E90C70 | 0x03E95FF0 | not decoded |
| `LAW::_REQUEST_POLICE_SPAWN_AT_COORDS` | 0x03E8F7F0 | 0x03E974A0 | Q2 |
| `LAW::_GET_DISPATCHED_LAW_PEDS_FOR_PED` | 0x03E85290 | 0x03EB2B70 | Q2 |
| `LAW::_GET_NUM_LAW_PURSUERS` | 0x03E868C0 | 0x03EB0CB0 | not decoded |
| `LAW::_GET_JURISDICTION_AT_COORDS` | 0x03E860C0 | 0x056F4350 | Q1 |
| `LAW::_GET_COP_POPULATION_SET_FOR_JURISDICTION` | 0x03E84F40 | 0x018BE9A0 | Q1 |
| `LAW::_SET_LAW_IGNORE_PED` | 0x03E90A40 | 0x03E960E0 | not decoded |
| `LAW::_SET_ALL_POLICE_IGNORE_PED` | 0x03E8FFC0 | 0x03E96EA0 | not decoded |
| `LAW::_SET_ALL_LAW_IGNORE_PED` | 0x03E8FE00 | 0x03E96F30 | not decoded |
| `VEHICLE::_SET_LAW_IGNORE_VEHICLE` | 0x04A90190 | 0x04AA17E0 | not decoded |
| `VEHICLE::SET_VEHICLE_INFLUENCES_WANTED_LEVEL` | 0x04A93970 | 0x0213B5B0 | not decoded |

Vehicle and ped natives from Q1, all checked the same way: `_IS_LAW_ENFORCEMENT_VEHICLE` 0x04A89010,
`_IS_PED_A_COP` 0x03E8C080, `SET_VEHICLE_SIREN` 0x04A94660, `IS_VEHICLE_SIREN_ON` 0x04A8A7E0,
`_SET_EMERGENCY_VEHICLE_SIREN_STATE` 0x04A8F360, `_SET_VEHICLE_AI_CAN_USE_SIREN` 0x04A91A20,
`SET_SIREN_WITH_NO_DRIVER` 0x04BF9430, `IS_VEHICLE_EXTRA_TURNED_ON` 0x04A8A040,
`_PICK_VEHICLE_MODEL_FROM_POPULATION_SET` 0x04A8C4F0, `_APPLY_VEHICLE_PRESET_BY_HASH` 0x04A7E950.

Quotes for the rows marked verified:

```asm
0x0053c106: call     0x53c150
0x0053c112: mov      ecx, dword ptr [rax + 0x56f0]
0x0053c127: mov      esi, dword ptr [rdi + 0x5f2c]
0x0053c155: mov      ecx, dword ptr [rcx + 0x9c]
0x0053c15b: jmp      0x4f68b80
0x03e952cf: call     0x2367480
0x03eb8567: call     0x5828b60
0x03e960c0: cmp      ecx, 6
0x03e960cb: jmp      0x582f070
0x0582f070: jmp      0x582f080
0x03e966d7: call     0x1397390
0x03e966e1: cmp      dword ptr [rax + 0x2b58], 1
0x03e966f4: jmp      0x2f52320
0x013973cb: cmp      dword ptr [r9 + rax + 0x2c2c], ecx
0x02f52325: mov      al, byte ptr [rcx + 0xb271]
0x02f5233f: mov      byte ptr [rcx + 0xb271], al
0x02f52351: mov      byte ptr [rax + 0x4017], bl
0x02f52370: mov      dword ptr [rax + 0x1ac4], ecx
0x03e955b4: jmp      0x2f522c0
0x02f52301: and      rax, qword ptr [rcx + 0xb240]
0x02f5230b: mov      qword ptr [rcx + 0xb240], rax
0x03e95c8e: mov      edx, 6
0x03e95c93: mov      r8d, 0x48391b87
0x03e95cb6: jmp      0x3e95cd0
0x03e96633: mov      r8d, 0x48391b87
0x03e952a0: mov      al, byte ptr [rip + 0x635369a]
0x03e952ad: mov      byte ptr [rip + 0x635368d], cl
```

The player object the trainer gets from `get_ped_net_player` is the same kind of object as the natives' player object:
`set_wanted_level` reads its +0xB224 (wanted floor, as `read_live_wanted_level` does) and +0x2A78 (its ped handle,
also read by the dispatch collector at 0x003F14CE). `get_wanted_comp_ex` 0x00D01E10 is the player-info getter the
trainer's wanted read uses, and the 0x5F2C read matches `wanted_level_off`:

```asm
0x023674bf: call     0xd01e10
0x023674cd: mov      r12d, dword ptr [rax + 0x5f2c]
0x023674de: call     0xe4f330
0x023674eb: mov      eax, dword ptr [rbx + 0xb224]
0x02367518: mov      ecx, dword ptr [rbx + 0x2a78]
```

### Trainer keys that are mislabelled

| rvas.json key | Value | Really |
|---|---|---|
| `set_everyone_ignore_player` | 0x02F52320 | inner of `SET_DISPATCH_COPS_FOR_PLAYER` (only caller: the jmp at 0x03E966F4) |
| `set_police_ignore_player` | 0x02F522C0 | inner of `_SET_WANTED_ALERT_SUPPRESSION_BLOCKED` (only caller: the jmp at 0x03E955B4) |
| `veh_set_siren_h` | 0x04A9C510 | `SET_VEHICLE_SIREN` (the +0x18 flag), not the siren state `IS_VEHICLE_SIREN_ON` reads |

`apply_ignored_by_all(base, rvas, ignore)` passes `ignore` to both 0x02F522C0 and 0x02F52320. With `false` (menu
toggle off, `FixWorldPrompts`) it stores **0 in the dispatch-cops flag** of the local player; with `true` it stores 1.
If 1 means "dispatch cops", as the native's name says, then the player gets no cops after the toggle is turned off or
after *Fix world prompts*, until something sets the flag again. The zombie-mode restore (`fn_set_police_ignore_player(np, 0)`)
only touches the alert-suppression bit. The follow-up should rename the keys and use the real ignore natives
(`SET_POLICE_IGNORE_PLAYER` / `SET_EVERYONE_IGNORE_PLAYER` inners, which take the ped).

## Q4. Recommended co-op design

**Wanted level: per player, not shared.** Each game keeps running its own wanted system, dispatch and AI for its
own player. Sharing stars would mean writing a peer's level into the local game, which spawns a second chase.
Showing a peer's stars (read `get_player_wanted_level_h` on the peer's own machine and send the number) is a cheap
UI extra.

**Dispatched units: shared as the dispatching player's entities, never as traffic, never swept.**

1. Owner scan: skip any vehicle whose seat holds a ped from the dispatch table (and the peds themselves).
2. Every player (owner or follower) sends its own dispatched cars to peers on a separate list (or a `DISPATCHED`
   flag on `TrafficCar`), with kit, preset, items and siren state. Peers show them as kinematic copies like traffic.
   They are not deleted when traffic ownership changes.
3. Follower sweep: never delete a ped that is in the dispatch table, or a vehicle that has one in any seat. Optional
   extra safety: never delete a ped with `_IS_PED_A_COP` or a car with `_IS_LAW_ENFORCEMENT_VEHICLE` while the
   local player's wanted level is > 0.
4. If T3 shows that the follower's zero caps block its own dispatch, lift the caps while the follower is wanted
   (only the vehicle/ped caps). The sweep keeps removing ordinary traffic; rule 3 keeps the cops.

**Ambient police (patrols, parked cop cars): ordinary traffic, with looks.** Add to `TrafficCar` (sent once per car, or when
it changes): `kit: u32`, `preset: u32`, `items: Vec<u32>` (capped, e.g. 24), `siren: u8` (0-5), plus a `POLICE` flag bit.
Apply on the copy: `veh_apply_preset_native` → item diff → `veh_set_emergency_siren_state_h` (state) →
optionally `veh_set_siren_no_driver_h(copy, 1)`. The same recipe can later be used for all traffic, which fixes wrong
colours on ordinary cars too.

**Fix the dispatch flag** (Q3): stop calling 0x02F52320 from "ignored by all", or call it with 1 on reset.

### Costs

* Protocol: ~12 bytes + 4 per item per police car, once per car (not per tick); siren 1 byte when it changes.
* Owner: one dispatch-table walk (110 pointers) per scan; reading mod component and door-lock byte per police car.
* Follower: one preset apply + item diff per police copy at spawn (looks code already does this for player cars).
* Sweep: the same table walk, done once per sweep tick before deleting.

### Risks

* **The copy becomes a real police car to the follower's game** once the kit's tags are ORed in, and its
  inert driver is a cop ped (if the ped model carries the cop flag). Hitting or killing a copy may give the follower
  stars. Tests T8; possible mitigations are `SET_VEHICLE_INFLUENCES_WANTED_LEVEL(copy, false)` and
  `_SET_LAW_IGNORE_VEHICLE`, whose meaning comes only from their names.
* The dispatch-table layout (+0x58 ped handle, +0x88 player handle) is read from two functions each. If a future
  build moves it the filter silently matches nothing. Fall back to `_IS_PED_A_COP` + `_IS_LAW_ENFORCEMENT_VEHICLE`
  and log the table count (`0x09999FF8`) so a mismatch shows.
* `veh_siren_state_set` refuses states whose item the car lacks; if the item list is not filled by the preset,
  copies will show state 1 or nothing (T6).
* Applying presets costs shop-data lookups; with ≤ 64 copies it is small, but do it at spawn, not per frame.
* Writing the dispatch flag back to 1 changes current trainer behaviour for "ignored by all"; the ignore itself
  should come from the real ignore natives.

### In-game tests

| # | Setup | Look at | Expect |
|---|---|---|---|
| T1 | Owner near a police patrol car; follower within 80 m | Owner: mod comp +0x2E0 kit, +0x2E4 preset, items. Follower: same on the copy | Before the fix they differ (copy = default preset); after, they match and the livery looks the same |
| T2 | Follower spawns a bare copy (model only) of a police model | `_IS_LAW_ENFORCEMENT_VEHICLE` on it, then again after applying the owner's preset | Tells whether "police" comes from the model or the kit |
| T3 | Follower gets 2 stars while inside the owner's area | Byte `0x09999FF8`, table peds near the follower, sweep log | Today: units registered then swept. After the fix: cops arrive and stay. If none are registered at all, the caps block dispatch |
| T4 | Owner gets 3 stars | Pop values (entity +0xE8 bits 18-21) of table peds and their cars | Tells whether dispatched units are 5 like traffic |
| T5 | Trainer fresh; toggle "ignored by all" on/off; run *Fix world prompts* | Bit 7 of [player obj + 0xB271] each time; then get stars | If cops stop coming after the flag goes to 0, Q3's reading holds |
| T6 | Owner's police car with lights on | Owner: (door-lock +0x60 >> 3) & 7. Copy: apply it, then `IS_VEHICLE_SIREN_ON`, lights, sound; try with `SET_SIREN_WITH_NO_DRIVER` | Lights and siren on the copy match |
| T7 | Owner wanted, follower watching | Follower sees the owner's cops with the right livery and sirens; nothing flickers or churns | |
| T8 | Follower rams or shoots a copied cop car/driver | Follower's wanted level | Answered by the code: no witness, no stars; the stand-in reports it (T9) |

## Confidence summary

| Claim | Confidence | Basis |
|---|---|---|
| Copies get the model's fixed default preset, not the owner's | high | `veh_init_look`, `veh_default_preset` |
| The looks recipe (kit/preset/items) fixes police variants | high (mechanism) / medium (what the person saw) | same code path as player cars; T1 |
| Applying a kit ORs its tags into the car's tag set | high | `veh_kit_set` 0x03D453FC..0x03D4540D |
| "police" tag on bare copies | open | T2 |
| Siren state = door-lock +0x60 bits 3-5, set via 0x04AA26A0 | high | quotes above |
| Copies show lights/sound with an inert driver | open | T6 |
| Dispatch table at 0x09999C80, ped at +0x58, player at +0x88 | high | 0x02F42C00, 0x003F1440, 0x04FB5840 |
| Police cars from the tag spawner get pop 5 | high | 0x02D2EAA4..0x02D2EABD |
| Dispatched units' pop type | medium (likely 5) | T4 |
| Our caps do not cover dispatch's own limits | high | separate globals |
| Our caps do not block dispatch creation | medium | no direct call path from the dispatch spawners to a density gate ("Followers and wanted levels"); the guard lifts them if no unit comes |
| A follower's crimes give no stars (no witness: own people held at 0, copies inert) | high (mechanism) | `wanted_add_crime` adds points only for reported records; T9 |
| `set_wanted_level(ped, n, 1, 1, 1)` reports a crime like the script command | high | 0x023675BE..0x02367712 |
| Sweep deletes follower's cops; owner shares cops as plain traffic | high | trainer code |
| Trainer "ignored by all" writes the dispatch-cops flag | high | 0x03E966F4, 0x02F52320 |
| 0 in that flag means "no cops" | medium | native name; T5 |
| POPTYPE value 5 = RANDOM_WANDER | high | joaat 0xF52FE1BF |

## What was built from this (police task)

The design of Q4, as the trainer, the server and the protocol now do it (code: `src/coop/police.rs`,
`src/coop/traffic.rs`, the police section of `src/hook.rs`, `crates/tides-coop-proto/src/traffic.rs`,
`server/src/traffic.rs`):

* **Looks on every traffic car.** Car records end with the siren state and, with a car's first three sets and every
  2 s after, its look (kit, preset, up to 24 parts, colours first; a longer list is marked cut and only adds parts).
  The server sends each player a car's look when it changed or 2 s passed; copies hold the last look. A copy is
  fitted like a player's car (preset, then the parts), then gets the siren state with
  `veh_set_emergency_siren_state_h` and `veh_set_siren_no_driver_h`; both are tried again a few times when the game
  does not take them. A car flagged with a look waits up to 1.5 s for it before it is spawned as the bare model.
* **Players' own police cars**: the car status record carries the siren state (a tenth byte, `vstat::SIREN_STATE`);
  copies set it after their look.
* **Dispatched units.** Each sharing game walks the dispatch table (at most every 100 ms, only when the count byte is
  not 0) and resolves the ped handles as `dispatch_collect_for_ped` does. Units, cars with a unit in a seat, and
  cars a unit left less than 90 s ago are left out of the owner's traffic scan and never swept by a follower. Every
  player sends its units in dispatch sets (packet kinds 13/14, at most 16 cars and 24 people, 10 a second, empty
  sets for 1 s after the last unit) whatever its role; the server passes them to police-capable players within
  400 m, with looks gated like traffic. Copies of another player's units are shown in any role, never adopted or
  removed with the traffic, go 2 s after that player's sets stop, and can be hurt (hits go to that player, who
  applies them in any role).
* **Keys**: `set_police_ignore_player` and `set_everyone_ignore_player` are read as
  `set_wanted_alert_suppression_blocked` and `set_dispatch_cops_for_player` (old names still load). "Ignored by
  all" now uses `set_police_ignore_player_h` / `set_everyone_ignore_player_h` on the player's ped; turning it off
  and *Fix world prompts* set the dispatch-cops flag to 1 (never 0). Zombie mode uses the real police-ignore native.
* **Open questions answered by the log** (lines start with `Co-op: police:`, each said a few times at most):
  T2 (`T2: copy police car #.. police tag before its look .., after ..`), T3 (`T3: following and wanted ..` every
  10 s; the guard that replaced the note is in "Followers and wanted levels"), T4 (`T4: dispatched unit .. population ..;
  their car .. population ..`), T6 (`T6: copy car #.. siren state .. set, the game reads ..`).

## Followers and wanted levels

The report: a follower (a player shown another player's traffic) "literally cannot get a wanted level; the cops
don't shoot you or anything". The follower log of that session (`TidesTrainer.prev.log`, pid 164908, the build
before the police task) shows "your own cars held at 0", "your own people held at 0" and sweeps of 112 cars and 96
people, its own cops included. There are three causes. The first is the main one.

### 1. Stars come only from reported crimes, and a follower has no one to report them

A crime reaches the wanted level through `crime_to_wanted` (0x01DD72B0, 16 callers). `LAW::REPORT_CRIME`'s inner
(handler 0x03E8F370, inner 0x03E99BC0) is one of them: it builds the crime with 0x05834D60 and hands it over.
`crime_to_wanted` checks the criminal's ped handle at +0x100 and then jumps to `wanted_add_crime` (0x02DC30C0) with the
wanted component:

```asm
0x03e99bd5: call     0x5834d60
0x03e99c6c: call     0x1dd72b0
0x01dd72b7: mov      r8d, dword ptr [rcx + 0x100]
0x01dd73f2: jmp      0x2dc30c0
```

`wanted_add_crime` merges the crime into the component's record list (+0x1460). It adds points straight away only
when the record carries the *reported* bit (+0xE2 bit 2), through `wanted_set_points_reason` (0x05828EB0, set points
and then `wanted_update_level` 0x009B1440). Otherwise it goes to `crime_record_update` (0x01E835B0). That is where a
report sets the bit and tells the player object (`player_incident_reported` 0x05BB9D70, which reaches the same
points setter through 0x01DBF270):

```asm
0x02dc31e1: lea      rcx, [rdi + 0x1460]
0x02dc31ee: call     0x5a855b0
0x02dc31fa: test     byte ptr [rbx + 0xe2], 4
0x02dc3201: je       0x2dc323c
0x02dc3282: add      ebp, dword ptr [rdi + 0x5f28]
0x02dc3290: call     0x5828eb0
0x02dc3237: call     0x1e835b0
0x01e83690: or       byte ptr [r15 + 0xe2], 4
0x01e83883: call     0x5bb9d70
```

Scripts can skip the witness with `LAW::_IMMEDIATELY_REPORT_INCIDENT` (handler 0x03E825E0). Its inner 0x03EB9680
finds the player object and jumps to the same handler:

```asm
0x03eb96a0: jmp      0x5bb9d70
```

The game has a witness system: `ARE_WITNESSES_ACTIVE` (0x03E82BD0), `_SUPPRESS_WITNESS_REPORTS_FOR_PED`
(0x03E92830), `_MAKE_PED_REPORT_CRIME` (0x03E8E5D0). An unreported crime gives no stars.

A follower has no witnesses near it:

* Its own population is held at 0, and the sweep removes what is left within 150 m.
* The people around it are the owner's copies. Each is made by `spawn_traffic_person` as a mission ped (owner 6),
  with `set_blocking_of_non_temporary_events` on and its task kept (`set_traffic_person_inert`). They never react, so
  they never report.

So whatever the follower does to them gives no stars. Whether a copy could be a witness at all was not traced; the
fix does not depend on it.

### 2. Ambient patrols are blocked by the caps; dispatch is not, as far as direct calls go

The random car density is the per-frame value (0x0A4A7D14) times its factors, limited by the cap
`veh_density_cap_random` (0x0A4A7D1C). `veh_random_density_is_zero` (0x00274720) is `0 >= density`. With the caps at
0 the ambient car gate (0x0310A850) says no to `ambient_vehicle_update` (0x00A2ECF0). The ambient car spawner
(0x0310A8E0) then never runs, and it is the only caller of the ambient police helper (0x0310CBF0, Q1):

```asm
0x0513f300: vmovss   xmm0, dword ptr [rip + 0x5368a0c]   ; -> rva 0xa4a7d14
0x0513f348: vminss   xmm0, xmm0, dword ptr [rip + 0x53689cc]   ; -> rva 0xa4a7d1c
0x00274724: call     0x513f300
0x0027472d: vucomiss xmm1, xmm0
0x00274731: setae    al
0x0310a8a1: call     0x274720
0x0310a8a8: jne      0x310a8cf
0x00a2ed1b: call     0x310a850
0x00a2ed75: call     0x310a8e0
0x0310b637: call     0x310cbf0
```

Parked cars (0x04F566A0: per-frame 0x0A4A7D20, cap 0x0A4A7D24) and people (0x00040580: cap 0x06D31B58) are limited the
same way. `max_ped_density` raises the people density to the random-cops floor only when both create-random-cops
bytes are set (0x055C4C10). The trainer never writes those bytes.

```asm
0x04f566a0: vmovss   xmm0, dword ptr [rip + 0x5551678]   ; -> rva 0xa4a7d20
0x04f566b8: vminss   xmm0, xmm0, dword ptr [rip + 0x5551664]   ; -> rva 0xa4a7d24
0x000405c3: vmovss   xmm0, dword ptr [rip + 0x6cf158d]   ; -> rva 0x6d31b58
0x000405d3: vminss   xmm0, xmm0, xmm7
```

Dispatch spawns through its own code. Its spawn-point validator `dispatch_spawn_point_ok` (0x009A68D0) is called from
the dispatch code: 0x02F2D740, 0x02F2DA30, 0x02F2FB90, 0x02F30110, 0x02F303D0, 0x02F30F00, 0x02F31560, 0x02F32A60,
0x02F36100, 0x05830810 and 0x01AE3F20. It checks the dispatch blocking areas (0x02F2DC00: 0x20-byte entries from
0x098F8290, in-use flag at +0x18, first at 0x098F82A8):

```asm
0x009a6d93: call     0x2f2dc00
0x02f2dc05: test     byte ptr [rip + 0x69ca69c], 1   ; -> rva 0x98f82a8
```

`police_vehicle_spawn` (0x02D2E830) queues its car through the generic async spawn queue (0x007920B0 → 0x00792100 →
0x00792150), which has no density check. A search of every direct call from these functions, 5 levels deep (504
functions), found none that reaches a density getter or gate (0x00274720, 0x0513F300, 0x04F566A0, 0x00040580,
0x00040610, 0x04ED4F00, 0x0310A850, 0x00A2ECF0) or a cap setter (0x03109200, 0x03109210, 0x03B6E490). Calls
through vtables are not covered, so this is **medium** confidence. It answers the open point of Q2 / T3 as "probably not".
The trainer's guard below covers the other case.

### 3. The old build swept its own cops, and nothing in co-op makes police ignore the player

The sweep of the build the person ran removed dispatched units and their cars. The police task fixed that: units and
their cars are never swept. The trainer writes the police-ignore natives, ped flags 7/57/96/97/113/193 and the
dispatch-cops flag only from "Ignored by all", "Never wanted", "No open-carry panic", the CCTV shield and zombie mode,
never from co-op. The follower path only touches the copies (inert, as above).

### `set_wanted_level` is a reported crime

`set_wanted_level` (0x02367480, the trainer's key) is what `SET_PLAYER_WANTED_LEVEL`'s inner 0x03E952C0 calls, as
`(ped, level, 1, 1, 1)`. When it raises the level it does the following:

* builds a crime with the same constructor as `REPORT_CRIME` (type 0x1e);
* with the fourth argument, marks it reported (flags | 0x48);
* with the fifth, starts the response (0x04FD5630, 0x05BB3250);
* hands the crime to `crime_to_wanted`;
* when the points are below the new level's threshold, sets them with reason 4.

```asm
0x023675be: mov      eax, dword ptr [rip + 0x4aa1568]   ; -> rva 0x6e08b2c
0x02367606: mov      dword ptr [rsp + 0x40], 0x1e
0x02367623: call     0x5834d60
0x023676ba: test     r13b, r13b
0x023676bf: or       rcx, 0x48
0x023676cd: test     bpl, bpl
0x023676e8: call     0x4fd5630
0x023676fb: call     0x5bb3250
0x02367712: call     0x1dd72b0
0x02367566: cmp      eax, dword ptr [r14 + 0x5f28]
0x02367739: call     0x5828eb0
```

Calling it with `(ped, level, 1, 1, 1)` therefore reports a crime the way the game's own script command does, and
the game answers it like any reported crime. In solo play, the trainer's own wanted-level option brings cops this way.

### What was built (follower police, `src/coop/police.rs`, `src/coop/traffic.rs`, `src/hook.rs`)

* **Stand-in witness.**
  * `TrafficBook::observe` records the crimes the player does to copies (`police::CopyCrime`, `CrimeSeen`): a person
    hurt or killed, a driver killed, a car blown up, police or not. Only a follower records them.
  * `police::by_player` keeps a crime when the player fired in the last 3 s (any copy within the 150 m that is
    read), or was right there: 8 m on foot, 15 m in a car for a kill, 30 m for a car blown up. A bump with a car is
    not a crime. Other players' cars and shots can hurt copies too, which is why this check exists.
  * `police::StandIn` waits 1.5 s for the game's own stars, so a dispatched unit or one of its own people may see
    the crime first. If the game's level is still below what the crimes bring, it calls `set_wanted_level(ped, n,
    1, 1, 1)`. A civilian is 1 star; police killed, or a police car or its driver, is 2. Each 5 kills or blasts within
    a minute add 1 star, up to 3; more is left to the game's own units. At most one report every 2 s.
  * Nothing is reported while "Never wanted", "Ignored by all" or "No open-carry panic" is on.
* **Cops are kept.** While the follower is wanted, or the hold is lifted, the sweep also keeps every cop
  (`_IS_PED_A_COP`) and police car (`_IS_LAW_ENFORCEMENT_VEHICLE`, or a car with a cop in it). A unit the game has
  just made may not be in the dispatch table yet, and a lift lets the game's own patrols out.
* **Guard** (`police::Guard`, once a second). If the follower has stars and no unit is in the dispatch table after
  8 s, the hold is lifted:
  * the car caps and most-people cap go back to their saved values, and the per-frame zeros stop;
  * the hold itself stays, so ordinary traffic is still swept and police is kept;
  * kinds the player holds with "Disable Traffic" / "Disable NPCs" are never lifted.

  The hold comes back 5 s after the stars are gone. If units came after a lift, the next stars lift it at once. If
  none came 20 s after a lift, the log says the caps are not the cause.
* **Log lines** (`Co-op: police: ...`):

  | Event | Log line |
  |---|---|
  | Stars change | `you are wanted: N stars (your game's own wanted level) while following ...`, `your wanted level went from A to B stars`, `your stars are gone` |
  | Stand-in report | `you got N stars: you killed person #.. (1 crime on the owner's copies). No one in your game can report it ... wanted now N` |
  | A copy's death not counted | `copy #.. (Killed) .. m from you was not counted as your crime ...` |
  | Units come | `dispatch sent police for you: N units in the dispatch table (S stars), with your own population held at 0 (the caps do not stop dispatch)`, or `.. s after the hold was lifted for them ..` |
  | Guard | `guard: no unit came in 8 s ...: lifting the hold until your stars are gone ...`, `police: lifted for the police: car caps back at ..`, `.. most ambient people back at ..`, `guard: no stars for 5 s: your own population is held at 0 again`, `guard: still no unit 20 s after the lift ...` |
  | Sweep | `following: N police units and N of their cars ... kept (never swept); N other cops / police cars kept too ...` |
  | T3 | the line now says whether the population is held, or lifted for the police |
* No new rvas.json key. It uses `set_wanted_level`, `ped_is_shooting`, `ped_is_cop_h`, `veh_is_law_enforcement_h`, the
  dispatch table keys and the population keys. A missing key leaves out only its part, and is said once.

### In-game test (T9)

| Step | Expect in the follower's `TidesTrainer.log` |
|---|---|
| Follow a player; shoot one of the owner's people dead | `you got 1 stars: you killed person #..`, then `dispatch sent police for you: N units ..` within a few seconds; cops arrive and shoot |
| Kill one of the cops | the game's own stars go up (its unit saw it); no stand-in line unless the game did not |
| Kill 5 people quickly | the stand-in raises to 2 stars, then 3 at 10 |
| No unit in 8 s (if the caps do block dispatch) | `guard: no unit came in 8 s ..` and `lifted for the police ..`; units then come (`.. s after the hold was lifted ..`). Own traffic appears and is swept; cops stay |
| Lose the stars | `your stars are gone`; after a lift, `held at 0 again` 5 s later |
| Watch another player kill a copy far away | `copy #.. was not counted as your crime`, no stars |

## How to re-check

From `menyoo-dx12-src`:

```
python -I docs/research/police/tools/check_notes.py
```

It checks the exe hash, every `asm` line in this file and every line in `disasm/*.txt`, every function, native,
global, offset, constant, the siren item table and the `POPTYPE` table against the exe. The dumps were made with
`tools/disfn.py` (a copy of the traffic one):

```
python -I docs/research/police/tools/disfn.py "E:/Gta 6 xbox/re-tools/pylib" "G:/GTA 6 Xbox/GTA 6 Xbox dump/game_scarlett_master.exe" 260 name=0xRVA [name=0xA..0xB] ...
```

| Dump | Contents |
|---|---|
| `disasm/q1-police-identity.txt` | law-vehicle test, tag set helpers, cop flag, the two police model spawners, popset pick |
| `disasm/q1-helpers.txt` | preset flag test, model-level law flag |
| `disasm/q1-preset-kit.txt` | look record, `veh_init_look`, default preset, `veh_kit_set`, the kit/preset calls in `veh_apply_preset` |
| `disasm/q1-sirens-extras.txt` | siren natives, door-lock component, siren state writer, extras |
| `disasm/q2-dispatch.txt` | dispatch table register/insert/recount/collect, pop write of the police spawner, dispatch toggles |
| `disasm/q3-wanted.txt` | wanted get/set/clear/max, alert suppression, ignore natives, player lookup |
| `disasm/q5-follower-wanted.txt` | the raise path of `set_wanted_level`, `REPORT_CRIME` / `_IMMEDIATELY_REPORT_INCIDENT` inners, crime → wanted, record update, points setter, density getters and gates, the ambient car spawner, dispatch spawn-point validator and blocking areas |
