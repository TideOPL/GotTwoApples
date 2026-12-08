# Co-op sync state: how to read (sender) and set (copy) ped and car state

Research for the board task "Reverse-engineer ped and car state readers for richer co-op sync".
No trainer code was changed. Everything here is **static** analysis of
`G:\GTA 6 Xbox\GTA 6 Xbox dump\game_scarlett_master.exe` (GTA VI Xbox Series 1.0.2.1,
SHA-256 `e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993`, same hash as the
VISE profile for 1.0.2.1). Nothing was run in the game.

- Proposed keys: [`rvas-proposed.json`](rvas-proposed.json) (the real `rvas.json` files were not touched).
- In-game checks for what is not proven statically: [`CHECKLIST.md`](CHECKLIST.md).
- Full disassembly of every function quoted here: [`disasm/`](disasm/) (produced by
  [`tools/disfn.py`](tools/disfn.py); rerun with
  `PYTHONPATH="E:/Gta 6 xbox/re-tools/pylib" python -I tools/disfn.py "E:/Gta 6 xbox/re-tools/pylib" "<exe>" 60 name=rva ...`).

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

```
==== set_ped_stance @ 0x4be0420
0x04be0430: cmp      edx, 5                     ; stance must be < 5
0x04be0445: call     0x4d9f7c0                  ; get_ped_loco_comp(entity_id)
0x04be04a0: jmp      0xa00f00                   ; loco_set_stance(loco, stance, immediate, 0)
==== loco_set_stance @ 0xa00f00
0x00a00f13: cmp      dword ptr [rcx + 0x18], edx   ; loco+0x18 vs requested stance
0x00a00f22: mov      r8d, 0x4dce2f16               ; stance-change event
0x00a00f58: call     0x77bc60                      ; stance_can(loco, stance)
0x00a00f61: lea      rcx, [rsi + 0x10]
0x00a00f6b: call     0x77bc00                      ; stance_commit(loco+0x10, stance)
==== stance_commit @ 0x77bc00   (rcx = loco+0x10)
0x0077bc06: mov      eax, dword ptr [rcx + 8]      ; loco+0x18: target stance
0x0077bc0d: mov      dword ptr [rcx + 8], edx      ; write new target
0x0077bc17: cmp      dword ptr [rcx + 4], edx      ; loco+0x14: current stance
0x0077bc26: mov      eax, dword ptr [rip + 0xa443318]   ; -> rva 0xabbef44 (clock)
0x0077bc2c: mov      dword ptr [rcx + 0x38], eax   ; loco+0x48: time of change
==== stance_can @ 0x77bc60   (rcx = loco)
0x0077bc66: mov      eax, dword ptr [rcx + 0x14]   ; already in this stance -> true
0x0077bc82: test     byte ptr [rcx + 0x170], 0x40  ; crouch(1) gated by this bit
```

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

```
==== ragdoll_inner @ 0x2144a90
0x02144aaf: call     0x526e340                     ; handle -> CPed*
0x02144ab9: mov      ecx, dword ptr [rax + 0x9c]   ; entity id
0x02144abf: call     0x50f21c0                     ; ped component, slot 0x38
0x02144ac9: mov      eax, dword ptr [rax + 0x4ac]
0x02144acf: and      eax, 0xf
0x02144ad2: cmp      eax, 6                        ; 6 = ragdolling
==== ragdoll_state_comp @ 0x50f21c0
0x050f21c7: cmp      eax, 0x60000                  ; entity kind must be ped
0x050f21e2: add      ecx, 0x38                     ; component slot 0x38
0x050f21f8: imul     rax, qword ptr [rcx + 0x388]
0x050f2200: add      rax, qword ptr [rcx + 0x380]
```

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

```
==== swim_inner @ 0x21448f0
0x021448f5: mov      ecx, dword ptr [rcx + 0x9c]
0x021448fb: jmp      0xdcf180
==== swim_by_id @ 0xdcf180
0x00dcf184: call     0x4e63d10                     ; existing key get_ped_ragdoll_comp
0x00dcf18e: mov      al, byte ptr [rax + 0x234]
0x00dcf194: and      al, 0x40                      ; bit 6 = swimming
==== swimuw_inner @ 0x2144910
0x0214491f: call     0x4dd1230                     ; water/buoyancy component
0x02144929: vmovss   xmm0, dword ptr [rip + 0x3e825a7]   ; -> rva 0x5fc6ed8 (1.0f)
0x02144931: vcmpeqss xmm0, xmm0, dword ptr [rax + 0x44]   ; under water <=> [+0x44] == 1.0
```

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

```
==== ent_health @ 0x5dab190
0x05dab1b0: call     0x7ba630                      ; handle -> entity with health
0x05dab1d0: call     0x2ba4e0                      ; entity_get_health_cur_max(ent, &cur, &tmp)
0x05dab1ea: vcvttss2si ecx, xmm0                   ; int, but 0<h<1 rounds up to 1
==== h_get_float @ 0x2ba4e0   (rcx=entity, rdx=&cur, r8=&max)
0x002ba4e7: movzx    eax, byte ptr [rcx + 0x30]    ; entity type (existing entity_type offset)
0x002ba4f4: cmp      eax, 2                        ; type 2 / 3 use other paths
0x002ba4fe: mov      ecx, dword ptr [rbx + 0x9c]
0x002ba504: call     0x4e7da80                     ; health component by id
0x002ba526: mov      rax, qword ptr [rax + 0x10]
0x002ba52a: vmovss   xmm0, dword ptr [rax + 0x40]  ; current
0x002ba52f: vmovss   dword ptr [rdi], xmm0
0x002ba533: vmovss   xmm0, dword ptr [rax + 0x38]  ; max
```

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

```
==== SET_ENTITY_HEALTH @ 0x3c13be0
0x03c13c0b: vmovups  xmm0, xmmword ptr [rax + 0x18]   ; arg 2: killer ScriptHandle
0x03c13c10: cmp      dword ptr [rax + 0x28], 0         ; arg 3 -> r9b
0x03c13c14: mov      r10d, dword ptr [rax + 0x30]      ; arg 4 -> [rsp+0x20] byte
0x03c13c28: mov      edx, dword ptr [rax + 0x10]       ; arg 1: health (int)
0x03c13c34: call     0x3c273d0
==== set_entity_health_inner @ 0x3c273d0
0x03c273de: test     edx, edx                          ; negative health ignored
0x03c27415: call     0x7ba630
0x03c2743e: call     0xfe30c0                          ; health component (peds)
0x03c27450: vcvtsi2ss xmm1, xmm0, esi                  ; stored as float
```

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

```
==== SET_VEHICLE_ENGINE_ON @ 0x4a93160
0x04a93186: cmp      dword ptr [rax + 0x20], 0
0x04a9318e: setne    r9b                               ; arg 3 -> r9
0x04a93192: cmp      dword ptr [rax + 0x18], 0
0x04a93196: setne    r8b                               ; arg 2 -> r8
0x04a9319a: cmp      dword ptr [rax + 0x10], 0
0x04a931a2: setne    dl                                ; arg 1 -> rdx
0x04a931a5: call     0x1b8a8e0
==== set_engine_on @ 0x1b8a8e0
0x01b8a90a: call     0xd35050
0x01b8a924: call     0x1b8a940                         ; (veh, on, instantly, xmm3, [rsp+0x20]=no_autostart)
```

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
==== veh_set_headlights_native @ 0x4a9e550   (disasm/trainer-existing.txt)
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

```
==== engine_health @ 0x1733d60          (GET_VEHICLE_ENGINE_HEALTH 0xBC4DDF7E6F240053 -> 0x04A865D0)
0x01733d6d: mov      edx, 0xc647b0e0                   ; part hash: engine
0x01733d76: call     0x1733d90                         ; veh_get_part_damage(&h, part)
0x01733d7b: vmovss   xmm1, dword ptr [rip + 0x4893155] ; -> rva 0x5fc6ed8 (1.0)
0x01733d83: vsubss   xmm0, xmm1, xmm0                  ; 1 - damage
==== petrol_health @ 0x4aaa890          (GET_VEHICLE_PETROL_TANK_HEALTH 0x92AF6741E1A564CA -> 0x04A87020)
0x04aaa89d: mov      edx, 0x1a5b72cc                   ; part hash: petrol tank
0x04aaa8a6: call     0x1733d90
0x04aaa8b3: vsubss   xmm0, xmm1, xmm0
==== part_damage @ 0x1733d90
0x01733db4: call     0xd35050
0x01733dc7: call     0x4db7b80                         ; damage component by id
0x01733de3: call     0x389ab0
0x01733df5: call     0x389a50                          ; find part record
0x01733dff: mov      r8d, 0x3e8
0x01733e14: jmp      0x4f7c510                         ; damage value of the record
==== body_health @ 0x1a9c9c0            (GET_VEHICLE_BODY_HEALTH 0x81CC3E91BDEEC47A -> 0x04A86150)
0x01a9c9ed: mov      edx, 0x7570e9f7                   ; part hash: body
0x01a9c9f6: call     0x1733d90
0x01a9ca3d: call     0x1a9cb10                         ; plus extra terms (doors/panels?)
```

- **Read**: `veh_get_engine_health_h(&h)` `0x01733D60`, `veh_get_petrol_tank_health_h(&h)`
  `0x04AAA890`, `veh_get_body_health_h(&h)` `0x01A9C9C0` (all `-> f32`), or the generic
  `veh_get_part_damage_h(&h, part_hash) -> f32` `0x01733D90`. A component lookup plus a short
  record search; fine at the co-op send rate, probably fine per frame. Confidence: high for engine
  and petrol, medium for body (extra terms not decoded, C10).
- **Set (copy)**: all three setters are `(&handle, f32 health)` and store `1 − health` through
  `0x05B3B140(&h, part, damage, 1, ...)`:

```
==== set_engine_health @ 0x4a9d900      (SET_VEHICLE_ENGINE_HEALTH 0x74B9AB107423A466 -> 0x04A93100)
0x04a9d904: vmovss   xmm0, dword ptr [rip + 0x15295cc] ; 1.0
0x04a9d911: mov      edx, 0xc647b0e0                   ; engine
0x04a9d919: vsubss   xmm2, xmm0, xmm1                  ; damage = 1 - health
0x04a9d944: call     0x5b3b140
==== set_body_health @ 0x4a9ee20        (SET_VEHICLE_BODY_HEALTH 0x0D73985FAA33551B -> 0x04A91FD0)
0x04a9ee31: mov      edx, 0x7570e9f7                   ; body
0x04a9ee64: call     0x5b3b140
==== set_petrol_impl @ 0x4a9ca40        (SET_VEHICLE_PETROL_TANK_HEALTH 0x1C4136B3954D6E71 -> 0x04A94170)
0x04a9ca51: mov      edx, 0x1a5b72cc                   ; petrol tank
0x04a9ca84: call     0x5b3b140
```

- **Naming note**: the existing key `veh_set_shader_tint_param` (`0x04A9D900`) is in fact the
  `SET_VEHICLE_ENGINE_HEALTH` impl (part hash `0xC647B0E0`). Not renamed here; the proposed file
  adds `veh_set_engine_health_h` with the same RVA.
- Visual deformation is a separate system: `_GET_VEHICLE_PERMANENT_DEFORMATION` `0x04A86F50`,
  `_SET_VEHICLE_DEFORMATION_SCALE` `0x04A92890`, windows/tyres/doors (`IS_VEHICLE_TYRE_BURST`
  `0x04A8AAF0`, `IS_VEHICLE_WINDOW_INTACT` `0x04A8ABD0`, `IS_VEHICLE_DOOR_DAMAGED` `0x04A89F80`)
  — not decoded; follow-up if dents should match.

## 12. Which seat a ped is in

`PED::GET_SEAT_PED_IS_USING` (`0xDDD5FF1AB18934A8`, `0x04BF4CF0`) → `0x02146820(CPed*) -> i32`:

```
==== seat_ped_is_using @ 0x2146820
0x02146826: mov      edi, 0xfffffffd                   ; -3 = not in a vehicle
0x02146839: call     0x4e58980                         ; vehicle the ped is in (by ped id)
0x02146849: call     0x4eb3780                         ; existing key get_veh_seat_mgr
0x0214684e: lea      rcx, [rax + 0x40]                 ; seat list
0x02146855: call     0x50e1d80                         ; index of ped in list
0x0214685c: dec      edi                               ; slot 0 (driver) -> -1
==== seat_index_of @ 0x50e1d80
0x050e1d84: movzx    r9d, byte ptr [rcx + 2]           ; last slot index
0x050e1d93: mov      r8, qword ptr [rip + 0x5ad4b7e]   ; -> rva 0xabb6918 (existing ped_pool)
0x050e1da4: mov      esi, dword ptr [rcx + r9*4 + 0x44]; slot entity id (0x1FFFF = empty)
0x050e1def: cmp      r11, rdx                          ; == this ped?
0x050e1e06: mov      eax, r9d                          ; found: slot index
```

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

Handle resolvers (all `(*const ScriptHandle) -> entity*` or null; they differ only in the class
hash they test through the entity's vtable `+8`):

```
==== veh_handle_to_ent @ 0xd35050          (handle_to_vehicle)
0x00d35055: call     0x4372d0
0x00d35065: mov      edx, 0xf820aaa9
0x00d3506d: call     qword ptr [rax + 8]
==== handle_to_ped @ 0x526e340             (handle_to_ped)
0x0526e345: call     0x4372d0
0x0526e355: mov      edx, 0x94821659
0x0526e35d: call     qword ptr [rax + 8]
==== h_handle_comp @ 0x7ba630              (handle_to_health_entity)
0x007ba635: call     0x4372d0
0x007ba645: mov      edx, 0x291dd2f1
0x007ba64d: call     qword ptr [rax + 8]
```

Component getters (`(u32 entity_id) -> comp*` or null). Ped components check kind `0x60000`,
vehicle components kind `0x40000`; the generic ones use the `0x0ABBF3B0` archetype table:

```
==== horn_input_comp @ 0x4f3aef0           (ped_input_history_comp, ped slot 0x2b)
0x04f3aef7: cmp      eax, 0x60000
0x04f3af12: add      ecx, 0x2b
==== steer_comp @ 0x4ec2d10                (veh_steer_comp, vehicle slot 0xc)
0x04ec2d17: cmp      eax, 0x40000
0x04ec2d32: add      ecx, 0xc
==== health_comp_by_id @ 0x4e7da80         (entity_health_comp_by_id)
0x04e7da85: lea      rdx, [rip + 0x5d41924]   ; -> rva 0xabbf3b0
0x04e7daa4: movzx    r8d, byte ptr [rdx + 0x57]
==== damage_comp_by_id @ 0x4db7b80         (veh_damage_comp_by_id)
0x04db7b85: lea      rdx, [rip + 0x5e07824]   ; -> rva 0xabbf3b0
0x04db7ba4: movzx    r8d, byte ptr [rdx + 0x4d]
==== water_comp @ 0x4dd1230                (entity_water_comp)
0x04dd1235: lea      rdx, [rip + 0x5dee174]   ; -> rva 0xabbf3b0
0x04dd1254: movzx    r8d, byte ptr [rdx + 0x7b]
```

Small getters and impls:

```
==== ped_max_health @ 0x5e8f380            (ped_get_max_health: CPed* -> i32)
0x05e8f389: call     0x88b860
0x05e8f38e: vcvttss2si eax, xmm0
==== health_state @ 0x4be9a50              (ped_get_health_state: CPed* -> u32, 6 when null)
0x04be9a55: mov      ecx, dword ptr [rcx + 0x9c]
0x04be9a5b: jmp      0x4e23940
0x04be9a60: mov      eax, 6
==== ped_vehicle_of @ 0x4e58980            (ped_get_vehicle: u32 ped id -> CVehicle*)
0x04e58984: call     0x4dd7540
0x04e58995: jmp      0x4e589b0
==== set_lights @ 0x58e01f0                (veh_set_lights_h: &h, i32 mode)
0x058e0210: mov      esi, edx
0x058e0212: call     0xd35050
==== siren_audio_impl @ 0x4aa6ec0          (veh_is_siren_audio_on_h: &h -> bool)
0x04aa6ee0: call     0xd35050
==== seat_index_of_tail @ 0x50e1e06        (end of seat_list_index_of: returns the slot)
0x050e1e06: mov      eax, r9d
0x050e1e0d: ret
```

`set_lights` continues in `0x058E0240(veh, mode)`; `siren_audio_impl` continues as shown in
section 8. Full listings: `disasm/veh3.txt`, `disasm/veh6.txt`, `disasm/veh7.txt`,
`disasm/health2.txt`, `disasm/misc.txt`, `disasm/seat-tail.txt`.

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
