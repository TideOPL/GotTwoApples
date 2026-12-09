# Co-op sync state: how to read (sender) and set (copy) ped and car state

Research note on reading and applying ped and vehicle state for richer co-op sync.
No trainer code was changed. Everything here is **static** analysis of
`game_scarlett_master.exe` (GTA VI Xbox Series 1.0.2.1,
SHA-256 `e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993`, same hash as the
VISE profile for 1.0.2.1). Nothing was run in the game.

- Proposed keys: [`rvas-proposed.json`](rvas-proposed.json) (the real `rvas.json` files were not touched).
- In-game checks for what is not proven statically: [`CHECKLIST.md`](CHECKLIST.md).
- Raw disassembly dumps and local analysis scripts are excluded from the public repository.

## Summary table

| State | Read (sender) | Set (copy) | Static proof | Needs in-game check |
|---|---|---|---|---|
| Crouch / stance | `loco+0x14` (current), `loco+0x18` (target); `IS_PED_DUCKING` is a stub | existing `set_ped_stance` | setter path proven; which field the game's own crouch toggles is inferred | **yes** |
| Ragdoll | `(u32[ragcomp+0x4AC] & 0xF) == 6` or `ped_is_ragdoll_h` | existing `give_ped_nm_message` (= `_REQUEST_RAGDOLL_FOR_PED` impl) | read proven | value meanings other than 6 |
| Swimming | `byte[get_ped_ragdoll_comp+0x234] & 0x40` or `ped_is_swimming(CPed*)` | none (physics follows water) | proven | no |
| Under water | `f32[water_comp+0x44] == 1.0` | none | proven | float meaning (submerge level) |
| Health | `entity_get_health_cur_max(ent,&cur,&max)` (what `GET_ENTITY_HEALTH` uses) | `set_entity_health_h` | proven | none for read; set side effects |
| Armour | `ped_get_total_armour(CPed*) -> f32` | `ped_set_armour(CPed*, i32)` **behaves like a timer** | read proven; set semantics unclear | **yes** |
| Shooting | `byte[shootcomp+0xE58] & 2` or `ped_is_shooting(CPed*)` | n/a (copy fires via tasks) | proven | flag lifetime (per frame?) |
| Engine on | `byte[get_veh_fuel_comp+0x10] & 4` | `veh_set_engine_on_h(&h,on,instantly,no_autostart)` | proven | no |
| Lights | `byte[get_veh_door_lock_comp+0x60] & 7` (headlight state); `byte[get_veh_engine_comp+0x278]` (headlight request) | `veh_set_lights_h(&h, 0..2)`, existing headlights/highbeams natives | proven | which value = on/off |
| Siren | `byte[get_veh_door_lock_comp+0x60] & 0x38 != 0` | `veh_set_siren_h(&h, u8)` | proven | no |
| Horn | `ped_is_pressing_horn(CPed*)` (input timestamp of control 0xC5, 250 ms window) | `veh_play_horn_for_duration_h(&h, i32)`, `veh_stop_horn_h(&h)` | proven | duration unit |
| Steering angle | `veh_get_steering_angle_h(&h) -> f32` | `veh_set_steer_bias_h(&h, f32)` (writes the same key) | proven | unit, whether AI/driver overwrites it |
| Car health | part damage `veh_get_part_damage_h(&h, part) -> 0..1`; engine/petrol/body getters | engine/petrol/body setters (0..1) | proven | body getter maths; deformation not covered |
| Seat | `ped_get_seat_index(CPed*) -> i32` (-1 driver, -3 none) | existing `set_ped_into_vehicle_direct` / `warp_ped_into_vehicle` | proven | no |

## How natives work in this build (needed to read the excerpts)

Every native handler the VISE profile lists (e.g. `PED::IS_PED_RAGDOLL` at `0x04BD1410`) is a
thin wrapper with one argument, a native context:

```
ctx+0x00  u64* args   (8-byte cells; a ScriptHandle is 16 bytes = 2 cells)
ctx+0x08  u64* ret
ctx+0x10  i32  argc   (negative: the handler writes its own 64-bit hash into args[0] instead)
```

The wrapper takes the global script lock (`lea rcx,[rip+..] ; -> 0x0AAD44E0`, `call 0x4b40`,
leaves through `jmp 0x4d9dab0`), unpacks the arguments and calls a typed implementation. The
typed implementation is what we should call: no lock, no context, plain x64 ABI. Two shapes:

- **handle impls** (`..._h` in `rvas-proposed.json`): first argument is `*const ScriptHandle`
  (16 bytes, same struct as `trainer::ScriptHandle`, made by the existing
  `get_script_handle_for_entity` `0x02A6520`). They resolve it with `0x00D35050` (vehicle check,
  class hash `0xF820AAA9`), `0x0526E340` (ped check, `0x94821659`) or `0x007BA630` (any entity
  with health, `0x291DD2F1`).
- **pointer impls**: first argument is the `CPed*` / `CEntity*` itself, and they read the entity
  id at `+0x9C` (existing offset `ped_entity_id`).

The component getters behind all of them (`0x050F21C0`, `0x04FA1860`, `0x04D9F7C0`,
`0x04E9DBE0`, `0x050572A0`, `0x04EC2D10`, `0x04E7DA80`, `0x04DB7B80`, ...) are 10–20
instruction ECS index lookups (entity-id → slot table → array base + index × stride). They take
no lock, allocate nothing and return null when the entity has no such component. **All reads
below are cheap enough to do every frame on the game thread** (the trainer's main-tick hook).
Do not call the context wrappers from other threads, and do not add per-frame `VirtualQuery`:
null-check the component pointer the getter returns and read the field.

Shared constant: `0x05FC6ED8` is the float `1.0` (read from the file:
`struct.unpack('<f', ...)` → `1.0`). Shared global: `0x0ABBEF40` is a millisecond game clock
(compared against timestamps in the horn reader and added to durations in the armour setter).

---

## 1. Crouch / stance

**`PED::IS_PED_DUCKING` (`0xD694CD2B5ED980B4`, handler `0x04BD0190`) is a stub: it always
returns 0.** It resolves the ped and then writes a constant zero:

```
==== IS_PED_DUCKING @ 0x4bd0190
0x04bd01c8: call     0x526e340                  ; handle -> CPed* (result ignored)
0x04bd01cd: mov      rax, qword ptr [rsi + 8]   ; ctx->ret
0x04bd01d8: mov      qword ptr [rax], 0         ; always false
```

So the game's crouch has to be read from the locomotion component, the same one the trainer's
`set_ped_stance` (`0x04BE0420`) drives. `set_ped_stance(CPed*, stance<5, immediate)` gets
`get_ped_loco_comp` (`0x04D9F7C0`, existing key) and tail-calls `0x00A00F00(loco, stance, immediate, 0)`:

*(Verified chain: `set_ped_stance` `0x04BE0420` checks `stance < 5`, resolves `get_ped_loco_comp` `0x04D9F7C0`, and
tail-jumps to `loco_set_stance` `0x00A00F00`. `loco_set_stance` compares `[loco+0x18]` against requested stance, posts
event `0x4DCE2F16`, checks `stance_can` `0x0077BC60` (checks `[loco+0x14]` and crouch gate `[loco+0x170] & 0x40`), and
commits via `stance_commit` `0x0077BC00(loco+0x10, stance)` which writes target stance `[loco+0x18]`, compares current
stance `[loco+0x14]`, and stamps change time `[loco+0x48]` from clock `0x0ABBEF44`.)*

- **Read**: `u32 [get_ped_loco_comp(ped.entity_id) + 0x14]` = current stance,
  `+0x18` = target stance. Stance values (from the trainer's own doc on `apply_ped_stance_native`):
  0 standing, 1 crouch, 2 low stealth, 3 alert/combat, 4 prone/low crawl (5 is rejected).
- **Set**: existing `set_ped_stance(CPed*, u32, u8 immediate)`.
- **Cost**: one ECS lookup + one u32 read. Safe per frame.
- **Confidence**: medium. Proven: `loco_set_stance` always posts event `0x4DCE2F16` with the new
  stance, and only with `immediate = 1` commits it directly (`stance_can`, then `stance_commit`
  writes `+0x18` after comparing `+0x14`). Not proven: that the player's own crouch button and the
  non-immediate event end up in the same two fields (likely, since `stance_can` gates crouch with
  a per-ped flag). In-game check C1.
- Note: `PED::FORCE_PED_MOTION_STATE` `0x04BCA100`, `TASK::TASK_SET_CROUCH_MOVEMENT` `0x044C8120`
  (→ `0x044DF180`) exist but were not needed.

## 2. Ragdoll

`PED::IS_PED_RAGDOLL` (`0xA7E3A4AAB81B1688`, handler `0x04BD1410`) → `0x02144A90(&handle)`:

*(Verified at `ragdoll_inner` `0x02144A90` and `ragdoll_state_comp` `0x050F21C0`: resolves ped handle via `0x0526E340`,
reads `[ped+0x9C]`, looks up ped ECS slot `0x38` (requiring kind `0x60000`), and checks `(u32[comp+0x4AC] & 0xF) == 6`.)*

- **Read**: `comp = ped_ragdoll_state_comp(entity_id)`; ragdoll ⇔ `(u32[comp+0x4AC] & 0xF) == 6`.
  The low nibble is a state enum; syncing the whole nibble would also carry the other states
  (meanings unknown, check C2).
- **Set (copy)**: `_REQUEST_RAGDOLL_FOR_PED` (`0x04BD49E0`) calls `0x04BE4600(CPed*, args)` —
  that is the trainer's existing `give_ped_nm_message`, so the copy side is already there.
- **Cost**: ECS lookup + u32 read. Safe per frame. Replaces the `up.z < 0.5` guess.
- **Confidence**: high for "is ragdoll".

## 3. Swimming and under water

`PED::IS_PED_SWIMMING` (`0xED6A4B3D621CD89C`, `0x04BD1AB0`) → `0x021448F0(CPed*)`;
`PED::IS_PED_SWIMMING_UNDER_WATER` (`0xAC66D0CB3FDB7965`, `0x04BD1A30`) → `0x02144910(CPed*)`:

*(Verified at `swim_inner` `0x021448F0` → `swim_by_id` `0x00DCF180` and `swimuw_inner` `0x02144910`: swimming tests
`byte[get_ped_ragdoll_comp(id)+0x234] & 0x40` (`0x04E63D10`); under-water calls `entity_water_comp` (`0x04DD1230`) and
compares `f32[comp+0x44] == 1.0f` (`0x05FC6ED8`).)*

- **Read**: swimming ⇔ `byte[get_ped_ragdoll_comp(id)+0x234] & 0x40` (or call `ped_is_swimming(CPed*)`
  `0x021448F0`, a 5-instruction function). Under water ⇔ `f32[entity_water_comp(id)+0x44] == 1.0`
  (or `ped_is_swimming_under_water(CPed*)` `0x02144910`).
- `+0x44` looks like a 0..1 submerge level (the native only tests `== 1.0`); syncing it as a float
  is possible but unproven (C3).
- **Set**: none; the copy swims when it is in water. Not needed.
- **Cost**: safe per frame. **Confidence**: high.
- Note: the existing key name `get_ped_ragdoll_comp` (`0x04E63D10`) is misleading; the game uses
  that component's `+0x234` for the swim flag. Name kept, only noted.

## 4. Health and armour

### Health

`ENTITY::GET_ENTITY_HEALTH` (`0x158C3F087DC97878`, `0x03C09F50`) → `0x05DAB190(&handle)` →
`0x002BA4E0(entity, &cur, &max)`:

*(Verified at `ent_health` `0x05DAB190` and `h_get_float` `0x002BA4E0`: resolves handle via `0x007BA630`, checks entity
type `[ent+0x30]`, looks up health component via `0x04E7DA80` using `[ent+0x9C]`, and reads current float `[[comp+0x10]+0x40]`
and max float `[[comp+0x10]+0x38]`, rounding `0 < h < 1` up to `1` in the integer wrapper.)*

- **Read**: call `entity_get_health_cur_max(CEntity*, *mut f32 cur, *mut f32 max)` `0x002BA4E0`.
  It is what the native itself uses, covers peds, vehicles and objects, and handles the
  "no health component" fallback (`0x002BA570`). For peds it reads
  `[[health_comp_by_id(id)+0x10]+0x40]` / `+0x38` — the same leaf offsets the trainer already
  has (`health_comp_cur_off`, `health_comp_max_off`), but through `0x04E7DA80`, not the trainer's
  `get_ped_health_comp` `0x01A596C0` (which goes through `0x05049640` and `[+0x20]+0x68`, a
  different path — likely why the current reading is not reliable).
- `PED::GET_PED_MAX_HEALTH` → `0x05E8F380(CPed*) -> i32` and `_GET_PED_HEALTH_STATE` →
  `0x04BE9A50(CPed*) -> u32` (returns 6 for null; enum not decoded) are also available.
- **Set (copy)**: `ENTITY::SET_ENTITY_HEALTH` (`0x742054EA53D89812`, `0x03C13BE0`) →
  `0x03C273D0(&handle, i32 health, &killer_handle, u8, u8 on stack)`:

*(Verified at `SET_ENTITY_HEALTH` `0x03C13BE0` → `set_entity_health_inner` `0x03C273D0`: unpacks health (arg 1),
16-byte killer `ScriptHandle` (arg 2), and two bool flags (args 3–4); ignores negative health, resolves entity via
`0x007BA630`, fetches ped health component via `0x00FE30C0`, and converts health to `f32`.)*

  Pass a zeroed killer handle and 0/0 for the two flags. Effects of the flags: C4.
- **Cost**: read is an ECS lookup + 2 float reads. Safe per frame. **Confidence**: high (read).

### Armour

`PED::_GET_PED_TOTAL_ARMOUR` (`0x6FC6758E4241EB7C`, `0x04BCDA20`) → `0x05E8F2C0(CPed*) -> f32`:

```
==== _GET_PED_TOTAL_ARMOUR @ 0x4bcda20
0x04bcda64: call     0x5e8f2c0
0x04bcda7f: vmovss   dword ptr [rax], xmm0             ; float result
==== ped_total_armour @ 0x5e8f2c0
0x05e8f2d4: mov      r9d, 6                            ; all zones
0x05e8f2dd: call     0xfe08b0                          ; sums zone armour via damage comp 0x4db7b80
0x05e8f2e2: vmovss   xmm0, dword ptr [rsi]
```

- **Read**: `ped_get_total_armour(CPed*) -> f32` `0x05E8F2C0`. Safe per frame. Confidence: high.
  Per-zone armour natives exist too (`_GET_PED_ARMOUR_ON_BODY_PART` `0x04BCB960`).
- **Set**: `PED::SET_PED_ARMOUR` (`0x344739AAF8F29535`, `0x04BD7A70`) → `0x04BE2430(CPed*, i32)`,
  but its body **does not store an amount**: for `n > 0` it stores
  `max(old, clock + n*1000)` into `[armour_comp+0x10]`, i.e. an expiry time; for `n <= 0` it
  calls a clear function:

```
==== set_armour @ 0x4be2430
0x04be243c: call     0x24d7fb0                         ; ped component slot 0x3e
0x04be244a: imul     edx, esi, 0x3e8                   ; n * 1000
0x04be2458: jmp      0x2d9e200
==== armour_set @ 0x2d9e200
0x02d9e200: add      edx, dword ptr [rip + 0x7e20d3a]   ; -> rva 0xabbef40 (ms clock)
0x02d9e206: mov      eax, dword ptr [rcx + 0x10]
0x02d9e20b: cmovbe   edx, eax
0x02d9e20e: mov      dword ptr [rcx + 0x10], edx
```

  So "SET_PED_ARMOUR(ped, n)" in this build looks like "armour active for n seconds" or a
  regen/protection timer, not GTA V's 0..100 armour. **Do not use it to mirror an armour value
  until C5 is done.** For the copy, mirroring armour may not matter (the copy is a puppet); the
  trainer's `ped_replenish_armor` `0x0C65570` can top it up if needed.

## 5. Shooting

`PED::IS_PED_SHOOTING` (`0x32F80E5ECB9E97D7`, `0x04BD1930`) → `0x02144960(CPed*)`:

```
==== shoot_inner @ 0x2144960
0x02144969: mov      ecx, dword ptr [rcx + 0x9c]
0x0214496f: call     0x4fa1860                         ; ped component slot 0x25
0x02144979: mov      al, byte ptr [rax + 0xe58]
0x0214497f: and      al, 2                             ; bit 1 = shooting
==== shoot_comp @ 0x4fa1860
0x04fa1867: cmp      eax, 0x60000                      ; ped
0x04fa1882: add      ecx, 0x25                         ; slot 0x25
0x04fa1898: imul     rax, qword ptr [rcx + 0x258]
0x04fa18a0: add      rax, qword ptr [rcx + 0x250]
```

- **Read**: `byte[ped_shooting_comp(id) + 0xE58] & 2`, or call `ped_is_shooting(CPed*)` `0x02144960`.
  This is the game's own flag, not input; replaces the input guess. Count rising edges per frame
  for `shots`. Whether it is set only on the frame of a shot or for the whole burst is C6.
- **Set**: n/a — the copy fires through tasks/weapon code (separate task).
- **Cost**: safe per frame. **Confidence**: high.
- Related: `_IS_PED_AIMING` `0x04BCFC60`, `IS_PED_RELOADING` `0x04BD1550`,
  `PLAYER::IS_PLAYER_FREE_AIMING` `0x04503140` (not decoded here).

## 6. Engine on

`VEHICLE::GET_IS_VEHICLE_ENGINE_RUNNING` (`0xD33613CFE552CF8A`, `0x04A839C0`) → `0x04AB1900(&handle)`:

```
==== engine_running_impl @ 0x4ab1900
0x04ab191f: call     0xd35050                          ; handle -> CVehicle*
0x04ab1929: mov      ecx, dword ptr [rax + 0x9c]
0x04ab192f: call     0x50572a0                         ; existing key get_veh_fuel_comp
0x04ab1939: mov      al, byte ptr [rax + 0x10]
0x04ab193c: and      al, 4                             ; bit 2 = engine running
```

- **Read**: `byte[get_veh_fuel_comp(veh.entity_id) + 0x10] & 4`. The trainer already calls that
  getter (`hook.rs` uses `fn_get_veh_fuel_comp`). Safe per frame. Confidence: high.
- **Set (copy)**: `VEHICLE::SET_VEHICLE_ENGINE_ON` (`0x3465D18749B305EB`, `0x04A93160`) →
  `0x01B8A8E0(&handle, u8 on, u8 instantly, u8 disable_auto_start)`:

*(Verified at `SET_VEHICLE_ENGINE_ON` `0x04A93160` → `set_engine_on` `0x01B8A8E0` → `0x01B8A940`: unpacks `on`,
`instantly`, and `disable_auto_start` from arg cells 1–3, resolves vehicle via `0x00D35050`, and forwards to `0x01B8A940`.)*

  Argument order matches GTA V's `SET_VEHICLE_ENGINE_ON(veh, value, instantly, disableAutoStart)`.

## 7. Lights

Two places hold light state:

1. **Headlight state byte** in the component the trainer calls `get_veh_door_lock_comp`
   (`0x04E9DBE0`). `VEHICLE::_GET_HEADLIGHT_STATE` (`0x869C1F4818C690F1`, `0x04A83380`) →
   `0x04AB2360(&handle) -> u32`:

```
==== headlight_state_impl @ 0x4ab2360
0x04ab2395: call     0x4e9dbe0                         ; existing key get_veh_door_lock_comp
0x04ab239f: mov      cl, byte ptr [rax + 0x60]
0x04ab23a2: call     0x4ec3e20
==== headlight_from_byte @ 0x4ec3e20
0x04ec3e20: mov      eax, ecx
0x04ec3e22: and      al, 7                             ; low 3 bits = headlight state
```

2. **Headlight / high-beam request** in `get_veh_engine_comp` (`0x04DB7A10`) `+0x278`: the trainer's
   verified `veh_set_headlights_native` (`0x04A9E550`) copies the 36-byte block at `+0x278`,
   writes byte 0 and commits it with `veh_set_neon_flags`:

```
==== veh_set_headlights_native @ 0x4a9e550
0x04a9e582: call     0x4db7a10                         ; get_veh_engine_comp
0x04a9e58c: vmovups  ymm0, ymmword ptr [rax + 0x278]
0x04a9e5a3: mov      byte ptr [rdx], bl                ; byte 0 = headlights on/off
0x04a9e5ae: call     0xfb00b0                          ; veh_set_neon_flags (commit)
```

- **Read**: `byte[get_veh_door_lock_comp(id)+0x60] & 7` (game's state) and/or
  `byte[get_veh_engine_comp(id)+0x278]` (headlights), `+0x279` (high beams, per the trainer's
  `apply_vehicle_light_channel`). Safe per frame. Which state values mean off/on/full is C7.
- **Set (copy)**: `VEHICLE::SET_VEHICLE_LIGHTS` (`0x6AD351829D60F5F1`, `0x04A93C10`) →
  `0x058E01F0(&handle, i32 mode)`; modes ≥ 3 are ignored, 1 and 2 take separate branches
  (`0x058E0259: cmp edi,3 ; setae al`, `0x058E026D: cmp edi,2`, `0x058E02BE: cmp edi,1`).
  Or keep the trainer's `veh_set_headlights_native` / `veh_set_highbeams_native`.
- Other light natives: `_GET_LIGHTS_STATE(veh, light_hash)` `0x04A83F70` → `0x04AB14C0`,
  `_GET_LIGHTS_FLAG` `0x04A83F10` → `0x04AB1520`, `SET_VEHICLE_INDICATOR_LIGHTS` `0x04A938A0`,
  `SET_VEHICLE_BRAKE_LIGHTS` `0x04A92030` (not decoded).
- **Warning (existing trainer code)**: `rvas.json` names `get_veh_door_lock_comp+0x60` "door lock
  flags" (`veh_door_lock_flags_off`), and `hook.rs` (~line 25394) rewrites the u32 at `+0x60`
  with `compute_unlocked_door_flags`. The game's own siren and headlight readers use the low byte
  of that same u32. Unlocking a car with that path may change its lights/siren state. Flagged
  only; not changed (out of scope).

## 8. Siren

`VEHICLE::IS_VEHICLE_SIREN_ON` (`0x2BD8340A7E0612F6`, `0x04A8A7E0`) → `0x04AA6E70(&handle)`:

```
==== siren_on_impl @ 0x4aa6e70
0x04aa6e9f: call     0x4e9dbe0                         ; get_veh_door_lock_comp
0x04aa6ea9: mov      cl, byte ptr [rax + 0x60]
0x04aa6eb0: jmp      0x51ba590
==== siren_from_byte @ 0x51ba590
0x051ba590: test     cl, 0x38                          ; bits 3..5 = siren
0x051ba593: setne    al
```

- **Read**: `byte[get_veh_door_lock_comp(id)+0x60] & 0x38 != 0`. `IS_VEHICLE_SIREN_AUDIO_ON`
  (`0x04A8A780` → `0x04AA6EC0`) additionally calls `0x009ACD90(id, 0)` for the muted case.
  Safe per frame. Confidence: high.
- **Set (copy)**: `VEHICLE::SET_VEHICLE_SIREN` (`0xBF8DB1700AE93DC1`, `0x04A94660`) →
  `0x04A9C510(&handle, u8 on)`:

```
==== set_siren @ 0x4a9c510
0x04a9c542: call     0x4e24670                         ; existing key get_veh_variation_comp_fast
0x04a9c54c: mov      ecx, dword ptr [rax + 0x18]
0x04a9c55e: and      ecx, 0xffffffdf
0x04a9c564: or       ecx, edx                          ; bit 5 = siren enabled
0x04a9c566: mov      dword ptr [rax + 0x18], ecx
0x04a9c57a: mov      edx, 0x45
0x04a9c588: jmp      rax                               ; notify listener (event 0x45)
```

  The existing `veh_set_siren` key (`0x0B40850`) is a different function; this one is the native's
  own impl and only writes on change.

## 9. Horn

`PED::_IS_PED_PRESSING_HORN` (`0x379EC409C764E2E7`, `0x04BD1390`) → `0x04BE7370(CPed*)`:

```
==== ped_horn_impl @ 0x4be7370
0x04be737f: call     0x4f3aef0                         ; ped component slot 0x2b (input history)
0x04be7389: add      rax, 0x10
0x04be738d: mov      edx, 0xc5                         ; control id 0xC5 (vehicle horn)
0x04be7395: call     0x50e52e0                         ; -> u32 [rax + 0xc5*4] = last press time
0x04be739a: mov      ecx, dword ptr [rip + 0x5fd7ba0]  ; -> rva 0xabbef40 (ms clock)
0x04be73a0: sub      ecx, eax
0x04be73a4: cmp      ecx, 0xfa                         ; pressed within 250 ms
==== horn_last_time @ 0x50e52e0
0x050e52e2: mov      eax, dword ptr [rcx + rax*4]
```

- **Read**: `ped_is_pressing_horn(CPed*)` `0x04BE7370`, or
  `clock - u32[ped_input_history_comp(id) + 0x10 + 0xC5*4] < 250`. Driven by the player's input,
  so it is right for the sender (local player) and meaningless for AI. Safe per frame.
  Confidence: high. There is no "is horn sounding" vehicle getter in the profile.
- **Set (copy)**: `VEHICLE::_PLAY_VEHICLE_HORN_FOR_DURATION` (`0x73018455AC002583`, `0x04A8C540`) →
  `0x04AA5940(&handle, i32 duration)` → `0x04AA58D0(veh, 0, duration)`;
  `VEHICLE::_STOP_VEHICLE_HORN` (`0xF11E7CCD193A47CC`, `0x04A95A40`) → `0x04A9A770(&handle)` →
  `0x0158B360(veh, 0)`:

```
==== horn_duration @ 0x4aa5940
0x04aa5962: call     0xd35050
0x04aa596f: xor      edx, edx
0x04aa5971: mov      r8d, esi                          ; duration
0x04aa5979: jmp      0x4aa58d0
==== stop_horn @ 0x4a9a770
0x04a9a78f: call     0xd35050
0x04a9a79c: xor      edx, edx
0x04a9a7a2: jmp      0x158b360
```

  Suggested sync: send "horn held" while the reader is true; the copy plays the horn in short
  slices (e.g. 300) and stops when it goes false. Duration unit (ms?) is C8.

## 10. Steering angle

`VEHICLE::_GET_VEHICLE_STEERING_ANGLE` (`0x44C7D18B3358FD04`, `0x04A87160`) → `0x04AAA740(&handle) -> f32`:

```
==== steer_angle_impl @ 0x4aaa740
0x04aaa75f: call     0xd35050
0x04aaa76f: call     0x4ec2d10                         ; vehicle component slot 0xc
0x04aaa77b: jmp      0x54943e0
==== steer_get @ 0x54943e0
0x054943ed: movabs   rsi, 0x74d5e09100000000           ; value key 0x74D5E091
0x054943fe: call     0x5048660                         ; has value?
0x05494415: call     0x4ec2da0                         ; fetch
0x0549441a: vmovss   xmm0, dword ptr [rbx]
```

- **Read**: `veh_get_steering_angle_h(&handle) -> f32` `0x04AAA740`, or
  `veh_get_steering_from_comp(veh_steer_comp(id)) -> f32` `0x054943E0` (no handle needed).
  A few small calls; safe per frame (or send at the co-op send rate). Confidence: high for the
  read; unit (radians vs. −1..1) is C9.
- **Set (copy)**: `VEHICLE::SET_VEHICLE_STEER_BIAS` (`0x1611B03C7B2551EE`, `0x04A94900`) →
  `0x04A9C210(&handle, f32)` writes **the same key** into the same component:

```
==== steer_bias @ 0x4a9c210
0x04a9c24c: call     0x4ec2d10                         ; same component
0x04a9c264: call     0x4ec2e30                         ; pack the float
0x04a9c272: movabs   rdx, 0x74d5e09100000000           ; same key 0x74D5E091
0x04a9c27f: mov      r9d, 0x1002
0x04a9c28e: call     0x5299a50                         ; store
```

  Whether a driven/AI-free copy keeps the value or the vehicle's own update overwrites it each
  frame is C9.

## 11. Car health / damage

In this build the vehicle health natives are **per-part damage fractions** (0..1), not GTA V's
0..1000. `GET_VEHICLE_ENGINE_HEALTH` and `GET_VEHICLE_PETROL_TANK_HEALTH` are `1.0 − damage(part)`:

*(Verified across `GET_VEHICLE_ENGINE_HEALTH` `0x04A865D0` → `0x01733D60` (part `0xC647B0E0`),
`GET_VEHICLE_PETROL_TANK_HEALTH` `0x04A87020` → `0x04AAA890` (part `0x1A5B72CC`), and `GET_VEHICLE_BODY_HEALTH`
`0x04A86150` → `0x01A9C9C0` (part `0x7570E9F7` plus extra terms from `0x01A9CB10`): all call `veh_get_part_damage`
`0x01733D90` (resolves vehicle via `0x00D35050`, damage component `0x04DB7B80`, part lookup `0x00389AB0` / `0x00389A50`
→ `0x04F7C510`) and return `1.0 - damage` (`0x05FC6ED8`).)*

- **Read**: `veh_get_engine_health_h(&h)` `0x01733D60`, `veh_get_petrol_tank_health_h(&h)`
  `0x04AAA890`, `veh_get_body_health_h(&h)` `0x01A9C9C0` (all `-> f32`), or the generic
  `veh_get_part_damage_h(&h, part_hash) -> f32` `0x01733D90`. A component lookup plus a short
  record search; fine at the co-op send rate, probably fine per frame. Confidence: high for engine
  and petrol, medium for body (extra terms not decoded, C10).
- **Set (copy)**: all three setters are `(&handle, f32 health)` and store `1 − health` through
  `0x05B3B140(&h, part, damage, 1, ...)`:

*(Verified at `SET_VEHICLE_ENGINE_HEALTH` `0x04A93100` → `0x04A9D900` (part `0xC647B0E0`), `SET_VEHICLE_BODY_HEALTH`
`0x04A91FD0` → `0x04A9EE20` (part `0x7570E9F7`), and `SET_VEHICLE_PETROL_TANK_HEALTH` `0x04A94170` → `0x04A9CA40`
(part `0x1A5B72CC`): each computes `damage = 1.0 - health` and calls `0x05B3B140`.)*

- **Naming note**: the existing key `veh_set_shader_tint_param` (`0x04A9D900`) is in fact the
  `SET_VEHICLE_ENGINE_HEALTH` impl (part hash `0xC647B0E0`). Not renamed here; the proposed file
  adds `veh_set_engine_health_h` with the same RVA.
- Visual deformation is a separate system: `_GET_VEHICLE_PERMANENT_DEFORMATION` `0x04A86F50`,
  `_SET_VEHICLE_DEFORMATION_SCALE` `0x04A92890`, windows/tyres/doors (`IS_VEHICLE_TYRE_BURST`
  `0x04A8AAF0`, `IS_VEHICLE_WINDOW_INTACT` `0x04A8ABD0`, `IS_VEHICLE_DOOR_DAMAGED` `0x04A89F80`)
  — not decoded; follow-up if dents should match.

## 12. Which seat a ped is in

`PED::GET_SEAT_PED_IS_USING` (`0xDDD5FF1AB18934A8`, `0x04BF4CF0`) → `0x02146820(CPed*) -> i32`:

*(Verified at `seat_ped_is_using` `0x02146820` and `seat_index_of` `0x050E1D80`: defaults to `-3`, resolves vehicle via
`0x04E58980`, fetches `get_veh_seat_mgr` `0x04EB3780`, searches seat list `[mgr+0x40]` (last slot byte `+0x2`, slot
entity IDs at `+0x44 + 4*i` resolved via `ped_pool` `0x0ABB6918`, empty sentinel `0x1FFFF`), and decrements slot index
so driver slot `0` returns `-1`.)*

- **Read**: `ped_get_seat_index(CPed*) -> i32` `0x02146820`: −3 not in a vehicle, −1 driver,
  0.. passenger seats, −2 in a vehicle but not in its seat list (entering/exiting). Loop of ≤16
  slots; safe per frame. Confidence: high. Raw layout if needed: seat list at
  `get_veh_seat_mgr(veh_id)+0x40`, last index byte at `+0x42`, entity ids at `+0x84 + 4*i`.
- `ped_get_vehicle(entity_id) -> CVehicle*` `0x04E58980` gives the vehicle itself.
- Others: `GET_PED_IN_VEHICLE_SEAT` `0x04A85110` → `0x04AAE900(out_handle*, &veh_handle, i32 seat)`
  (returns a ScriptHandle through a hidden first argument), `GET_VEHICLE_PED_IS_USING` `0x04BF5050`,
  `IS_PED_IN_ANY_VEHICLE` `0x04BF5E90`, `_GET_DRIVER_SEAT_INDEX` `0x04BF3F30`.
- **Set (copy)**: existing `set_ped_into_vehicle_direct` (`0x04C03280`) / `warp_ped_into_vehicle`
  (`0x01628870`) with the synced seat index.

---

## Appendix: helper functions named in `rvas-proposed.json`

Handle resolvers (all `(*const ScriptHandle) -> entity*` or null; each calls `0x004372D0` and checks the entity's
class hash through vtable `+0x8`):
- `handle_to_vehicle` (`0x00D35050`): class hash `0xF820AAA9`
- `handle_to_ped` (`0x0526E340`): class hash `0x94821659`
- `handle_to_health_entity` (`0x007BA630`): class hash `0x291DD2F1`

Component getters (`(u32 entity_id) -> comp*` or null; ped components check kind `0x60000`, vehicle components kind
`0x40000`, generic ones index archetype table `0x0ABBF3B0`):
- `ped_input_history_comp` (`0x04F3AEF0`): ped kind `0x60000`, slot `0x2B`
- `veh_steer_comp` (`0x04EC2D10`): vehicle kind `0x40000`, slot `0x0C`
- `entity_health_comp_by_id` (`0x04E7DA80`): table `0x0ABBF3B0`, slot offset `+0x57`
- `veh_damage_comp_by_id` (`0x04DB7B80`): table `0x0ABBF3B0`, slot offset `+0x4D`
- `entity_water_comp` (`0x04DD1230`): table `0x0ABBF3B0`, slot offset `+0x7B`

Small getters and impls:
- `ped_get_max_health` (`0x05E8F380`, `CPed* -> i32`): calls `0x0088B860` and truncates float to `i32`
- `ped_get_health_state` (`0x04BE9A50`, `CPed* -> u32`): reads `[ped+0x9C]` and tail-jumps to `0x04E23940` (`6` when null)
- `ped_get_vehicle` (`0x04E58980`, `u32 ped_id -> CVehicle*`): calls `0x04DD7540` and tail-jumps to `0x04E589B0`
- `veh_set_lights_h` (`0x058E01F0`, `&h, i32 mode`): resolves vehicle via `0x00D35050` and continues in `0x058E0240(veh, mode)`
- `veh_is_siren_audio_on_h` (`0x04AA6EC0`, `&h -> bool`): resolves vehicle via `0x00D35050` and continues as shown in section 8
- `seat_list_index_of` (`0x050E1D80`, tail at `0x050E1E06`): returns matching slot index (`r9d`)

## Existing keys this research touches (no edits made)

| Existing key | RVA | What the game uses it for (from the natives above) |
|---|---|---|
| `get_ped_ragdoll_comp` | `0x04E63D10` | `+0x234` bit 6 = swimming |
| `get_veh_fuel_comp` | `0x050572A0` | `+0x10` bit 2 = engine running |
| `get_veh_door_lock_comp` | `0x04E9DBE0` | `+0x60` low byte: bits 0–2 headlight state, bits 3–5 siren |
| `get_veh_variation_comp_fast` | `0x04E24670` | `+0x18` bit 5 = siren enabled (written by `SET_VEHICLE_SIREN`) |
| `veh_set_shader_tint_param` | `0x04A9D900` | actually `SET_VEHICLE_ENGINE_HEALTH` impl |
| `give_ped_nm_message` | `0x04BE4600` | called by `_REQUEST_RAGDOLL_FOR_PED` |
| `get_ped_loco_comp` | `0x04D9F7C0` | `+0x14` current stance, `+0x18` target stance |
| `get_veh_seat_mgr` | `0x04EB3780` | `+0x40` seat list used by `GET_SEAT_PED_IS_USING` |
| `ped_pool` (global) | `0x0ABB6918` | resolves seat-list entity ids |

## Sources

- VISE `profiles/natives.1.0.2.1.json` (6,829 natives with handler RVAs for this exact build) and
  `docs/re-deep/*.md` (github `letilav0/VISE`). Every RVA above was re-checked by disassembling our
  copy of the exe; the VISE names were only used to find the handlers.
- Trainer source (read only): `src/hook.rs` `coop_local_actions_and_looks`,
  `apply_ped_stance_native`, `apply_vehicle_light_channel`, door-lock code near line 25394.
