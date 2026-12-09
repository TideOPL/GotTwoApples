# Car copies driven by the friend's inputs: the control-input setter in our build

Game: `game_scarlett_master.exe` 1.0.2.1 (Xbox), SHA-256 `e95020b2…08993`. Static analysis only: nothing was run
in game. Every address, instruction, native, offset and constant below is re-checked against the exe by
[`tools/check_notes.py`](tools/check_notes.py) (see [Check](#check)).

## Verdict, in plain words

- **We can drive a car copy with the friend's steering, throttle, brake and handbrake, and it is one call per
  input per frame.** Every car has a "control input" component: a small table of named values (`steering`,
  `throttle`, `brake`, `handbrake`, … keyed by the joaat of the name). Everything that drives a car (AI tasks,
  the player's controls, cutscenes, scripts) writes into that table, and the car's physics reads it.
- **The setter is `veh_ci_store` = `0x01631990`**: `(vehicle entity id, key, &value, flags)`. The vehicle id is
  the same `CVehicle+0x9C` id the trainer already uses. The script native `_SET_VEHICLE_CONTROL_INPUT_FLOAT`
  (handler `0x038268E0`) is a thin wrapper around it.
- **Writes last one frame.** Once per frame the game applies the writes of that frame and then empties the list;
  a key nobody wrote that frame goes back to its default (unless that key is "latched" in the car's data).
  So the copy must be written **every frame**, which is what ViceOnline does.
- **Use the write flag `0x20000` ("forced").** When several writers set the same key in a frame, a priority rule
  picks the winner. A `0x20000` write beats every other writer (AI tasks, the player pipeline, modifiers,
  scripts), whatever order they run in; only an *earlier* `0x20000` write that same frame beats it, and only one
  other place in the whole exe uses `0x20000` (a steering write at `0x0121DC50`). So nothing has to be disabled
  on the copy: no task clearing, no dummy driver, no flags on the car.
- **ViceOnline does exactly this.** Their PS5 payload calls the PS5 build of the same store function with
  **flags `0x20000`** (their own log line: `"mpvi: copy inputs on (mode %d flags %x)"`, with mode 1, flags
  `0x20000` in their data), from the car found by entity id `+0x9C`. Their reader walks the same table layout we
  found (`comp+0x1C` count, `comp+0x20` entries, flags at entry `+0xE`). Two independent routes give the same
  answer.
- **Reading our own car's inputs (to send them) is just as direct:** `veh_get_steering_from_comp` (already in
  rvas), `veh_get_throttle_from_comp` `0x04EC2D60`, `veh_get_brake_from_comp` `0x04EC2F00`,
  `veh_get_handbrake_from_comp` `0x04FCF9D0`, all on the component that `veh_steer_comp` (already in rvas)
  returns. `steering` is stored as a fraction of the car's full lock (−1…1), not as an angle.
- **The steer bias we apply today is the wrong tool**: `SET_VEHICLE_STEER_BIAS` writes `steering` with flags
  `0x1002`, an *additive* bias on top of what drives the car, not the steering itself.
- **Confidence:** high for the setter, keys, value layout, flag rules and the "write every frame" need (read in
  the code and matched by ViceOnline's working payload). Medium for the physics side on a copy with **no
  driver** (engine state, any "no driver" braking is outside this component): the test plan below checks that
  first, with a ghost-in-seat fallback (what ViceOnline does).

## Contents

1. [Method and tools](#1-method-and-tools)
2. [Where the inputs live](#2-where-the-inputs-live)
3. [How a write is stored: the setter chain](#3-how-a-write-is-stored-the-setter-chain)
4. [Who wins: the write-priority rule](#4-who-wins-the-write-priority-rule)
5. [Do writes survive the frame? The per-frame resolve](#5-do-writes-survive-the-frame-the-per-frame-resolve)
6. [Who writes the inputs (player, AI, scripts, cutscenes)](#6-who-writes-the-inputs)
7. [Reading the inputs (the sender's own car)](#7-reading-the-inputs)
8. [The seven candidates from the Leonida notes](#8-the-seven-candidates-from-the-leonida-notes)
9. [Natives](#9-natives)
10. [Bridge to ViceOnline's payload](#10-bridge-to-viceonlines-payload)
11. [Proposal for our code](#11-proposal-for-our-code)
12. [In-game test plan and log lines](#12-in-game-test-plan-and-log-lines)
13. [Limits](#13-limits)
14. [Check](#check)

---

## 1. Method and tools

All tools are in [`tools/`](tools/), run from `menyoo-dx12-src` with `python -I` (they put
`E:/Gta 6 xbox/re-tools/pylib` on the path for pefile/capstone/numpy; the exe is read, never run or changed).

- [`tools/cre.py`](tools/cre.py): disassemble whole functions (`.pdata` bounds), address ranges, find uses of a
  joaat word or constant (`hits`), direct callers and rip-relative refs (`xref`), calls (`calls`), vtable
  pointers (`ptr`), containing function (`fn`).
- [`tools/keynames.py`](tools/keynames.py): joaat name guesses for the keys (12 named, see §2).
- [`tools/make_dumps.py`](tools/make_dumps.py): writes the dumps in [`disasm/`](disasm/) (every function this note
  relies on, whole).
- [`tools/check_notes.py`](tools/check_notes.py): re-verifies this note against the exe (and the PS5 payload when
  the LeonidaLoader file is present).
- [`rvas-proposed.json`](rvas-proposed.json): the proposed rvas keys, signatures, offsets and constants, with the
  instructions that prove each one.

Path taken: the four joaat words (`steering` `0x74D5E091`, `throttle` `0xEA0151DC`, `brake` `0x0E83633C`,
`handbrake` `0x281E61A5`) appear in code almost only as 64-bit keys `hash << 32`
(`movabs rdx, 0x74d5e09100000000`) passed to one store function, `0x05299A50`. From there: its callers (and the
flags each passes), its internals, the per-frame resolve that consumes the writes, the getters, the natives, and
finally the seven candidate functions the Leonida research listed.

## 2. Where the inputs live

**The control-input component ("CI component", "comp")** is vehicle component slot `0xC`, found from the vehicle
entity id by `veh_steer_comp` `0x04EC2D10` (already in rvas). The id must be a vehicle id (`id & 0x3E0000 ==
0x40000`):

```asm
0x04ec2d10: mov      eax, ecx
0x04ec2d12: and      eax, 0x3e0000
0x04ec2d17: cmp      eax, 0x40000
0x04ec2d1c: jne      0x4ec2d58
0x04ec2d32: add      ecx, 0xc
0x04ec2d35: movzx    eax, word ptr [rax + rcx*2]
```

Layout (offsets from the component; each with its proof in `rvas-proposed.json`):

| Offset | What | Evidence |
|---|---|---|
| `+0x08` | owner entity (tagged pointer, `& ~0xF`); its `+0x9C` is the vehicle id, `+0xFA` its class byte | `0x0185DAD6`, `0x0185DAEE`, `0x0185DAF4` |
| `+0x10` | key definitions (hash map, one `KeyDef` per key) | `veh_ci_def_of` `0x04EC2F60` |
| `+0x1C` / `+0x20` | current values: count, pointer to 16-byte entries | `0x054943EA`, `0x054943F7` |
| `+0x28` / `+0x30` | per-component override definitions | (ViceOnline checks `+0x28` is 0 before its fast read) |
| `+0x58` / `+0x5C` / `+0x60` | this frame's writes ("change list"): capacity, count, pointer to 0x18-byte entries `{key64, value(8), flags & 0x3FFFF, hold}` | `0x0529A381`, `0x0529A386`, `0x05299D3B` |
| `+0x68` / `+0x6C` / `+0x70` | timed writes (written with a hold time, re-applied every frame until it runs out) | `0x051D720C`, `0x0529A429`, `0x0529A435` |
| `+0xF4` | time accumulated since the last resolve | `0x051D717E` |
| `+0xF8` | dirty (something was written) | `0x051D7168`, `0x051D71D5` |
| `+0x148` | steering wheel angle in radians, cached at each resolve | `0x051D71EA` |

**A current-value entry** is 16 bytes: `u32 0, u32 hash, value(8) {f32 or i32, …}, …`; the code points at the
value (`entry+8`), so the bytes after the value are at value`+5` = **enabled** (0 refuses every write) and
value`+6` = **flags**: bit 0 latched (keeps its value between frames), bit 1 written in the last resolve, bit 2
written by a modifier (`0x400`), bit 3 written without the additive flags.

**A value** is 8 bytes `{f32 value, u32 type}` (type 0 float, 1 int); `0x04EC2E30` builds a float one.
**A key** is `joaat(name) << 32`.

**`KeyDef`** (from `veh_ci_def_of` `0x04EC2F60`): `+0` type, `+4` default, `+8` min, `+0xC` max, `+0x10` mode
(2 = latched), `+0x14` per-key flags (the priority bits of §4). Every write is clamped to `[min, max]` and
refused if its type differs from the definition (§3). The definitions come from the car's data, so the ranges
and the latched mode are logged in game (§12), not read here.

**Keys** (joaat names confirmed with [`tools/keynames.py`](tools/keynames.py)): `steering` `0x74D5E091`,
`throttle` `0xEA0151DC`, `brake` `0x0E83633C`, `handbrake` `0x281E61A5`, `rearsteering` `0xCF46BC1A`,
`rearbrake` `0x72510704`, `burnout` `0x6C30709D`, `yaw` `0xFDFFBE30`, `pitch` `0x3F4BB8CC`, `roll`
`0xCB2448C6`, `strafe` `0xC90654B7`, `horn` `0x3E34681F`. Eleven more hashes are used but unnamed
(`0x3E97D654`, `0x0BE03207`, `0x0ED3880E`, `0xAEC06827`, `0x6AA906A9`, `0x8D02449C`, `0x7B94A32B`, `0x2071354C`,
`0xA20456F1`, `0xC6CCCBBC`, `0x67B210B4`); none is needed for driving a car.

**Units.** `steering` is stored as a fraction of the car's full lock, −1…1. Proof: the composite writer
`0x0185DAC0` multiplies its steering angle by `0x05415810(id, class)`, which is `1 / 0x04FE3520(id, class)`
(the car's maximum steering angle); `0x04FE3410` multiplies the stored value back by that maximum to get the
angle (cached at `comp+0x148`); ViceOnline clamps the stored value to ±1 before sending it.

```asm
0x05415814: call     0x4fe3520
0x05415819: vmovss   xmm1, dword ptr [rip + 0xbb16b7]   ; 1.0 at 0x5fc6ed8
0x05415825: vdivss   xmm1, xmm1, xmm0
0x04fe342d: call     0x4ec2da0
0x04fe345a: call     0x4fe3520
0x04fe345f: vmulss   xmm0, xmm0, xmm6
```

`throttle` and `brake` are floats, `handbrake` a float read as "on" when `> 0` (§7). Whether throttle goes
negative for reverse is in the car's definition (logged by the test, §12); ViceOnline sends throttle as 0…1.

## 3. How a write is stored: the setter chain

`veh_ci_store` `0x01631990` `(u32 vehicle_id, u64 key64, const CiValue* v, u32 flags)`: finds the component and
calls the component-level store with hold time 0. The value is loaded with `vmovaps`, so **the value must be
16-byte aligned**.

```asm
0x0163199c: vmovaps  xmm6, xmmword ptr [r8]
0x016319a1: mov      esi, r9d
0x016319a4: mov      rdi, rdx
0x016319a7: call     0x4ec2d10
0x016319ac: test     rax, rax
0x016319af: je       0x16319d1
0x016319bc: mov      r9d, esi
0x016319c4: mov      dword ptr [rsp + 0x20], 0
0x016319cc: call     0x5299a50
```

`veh_ci_store_comp` `0x05299A50` `(comp, key64, &value, flags, hold)` copies the 8-byte value and calls the inner
store `0x05299CA0` as `(comp, key64, &copy, hold, flags)`:

```asm
0x05299a54: mov      eax, dword ptr [rsp + 0x60]
0x05299a58: mov      r10, qword ptr [r8]
0x05299a60: mov      dword ptr [rsp + 0x20], r9d
0x05299a65: mov      r9d, eax
0x05299a6b: call     0x5299ca0
```

The inner store, in order: (1) the key must have a definition (`0x04EC2F60`) and be **enabled**
(`0x0529A9F0`: value`+5` ≠ 0); (2) a nonzero hold time sends the write to the timed list; (3) write flags 0x100
and 0x80 take special paths (not used by us); (4) the type must match the definition and floats are clamped to
`[min, max]`; (5) write flags `0x2`/`0x4`/`0x8`/`0x10` go to the additive / pending map (0x2 is the additive
bias of `SET_VEHICLE_STEER_BIAS`); (6) otherwise the priority rule (§4) decides against an existing write of the
same key this frame; the winner replaces or appends the change-list entry, and the component is marked dirty
(`0x0529A9D0`).

```asm
0x05299cd1: call     0x4ec2f60
0x05299cd9: je       0x5299f1e
0x05299cec: call     0x529a9f0
0x05299cf3: je       0x5299f1e
0x05299d3b: and      ebx, 0x3ffff
0x05299d4a: test     r15d, r15d
0x05299d4d: jne      0x529a409
0x05299dad: vmovss   xmm2, dword ptr [rdi + 0xc]
0x05299db2: vmovss   xmm1, dword ptr [rdi + 8]
0x05299dba: vminss   xmm2, xmm2, xmm0
0x05299dbe: vcmpltss xmm0, xmm0, xmm1
0x05299dc3: vblendvps xmm1, xmm2, xmm1, xmm0
0x0529a9fe: cmp      byte ptr [rax + 5], 0
```

## 4. Who wins: the write-priority rule

`ci_write_wins` `0x0529AA10` `(def_flags, existing_write_or_null, new_write)`. Write flags seen in the exe
(a scan of every caller of `0x05299A50`, `0x01631990` and `0x0185DAC0`): `0` (104 call sites, plain), `0x1`
strong (21), `0x400` modifiers (24, the per-key processor objects `0x0381xxxx`), `0x800` AI-side writers (19),
`0x1000` scripts (OR-ed in by the natives), `0x2000` animation/cutscene playback (`0x04C36620`), `0x1002`
steer bias, `0x4001`, `0x8400`, and **`0x20000` once** (`0x0121DC50`, steering).

```asm
0x0529aa20: test     rdx, rdx
0x0529aa23: jne      0x529aaf4
0x0529aa29: mov      eax, dword ptr [r8 + 8]
0x0529aa2d: test     eax, 0x20001
0x0529aa32: jne      0x529ab27
0x0529aa38: bt       ecx, 8
0x0529aa3c: jb       0x529ab58
0x0529aaf4: mov      r9d, dword ptr [rdx + 8]
0x0529aaf8: bt       r9d, 0x11
0x0529aafd: jb       0x529ab23
0x0529aaff: mov      eax, dword ptr [r8 + 8]
0x0529ab03: mov      r11d, r9d
0x0529ab06: and      r11d, 2
0x0529ab0d: and      r10d, 0x20001
0x0529ab14: or       r11d, r10d
0x0529ab17: jne      0x529ab27
0x0529ab19: test     r9b, 1
0x0529ab1d: je       0x529aa38
0x0529ab23: xor      esi, esi
0x0529ab27: mov      sil, 1
```

In words, for a new write of a key:

1. Nothing written yet this frame: a new write with `0x20000` or `0x1` wins at once.
2. Something written already: if the existing write has `0x20000`, **the new one loses**; else if the existing
   one is additive (`0x2`) or the new one has `0x20000`/`0x1`, the new one wins; else if the existing one is
   strong (`0x1`), the new one loses.
3. Otherwise the key's definition flags decide: def `0x100` refuses modifier writes (`0x400`), def `0x200`
   refuses `0x800`, def `0x400` refuses `0x1000`; def `0x2` keeps the first writer; def `0x80`/`0x20`/`0x40`
   protect an existing `0x1000`/`0x400`/`0x800` write from other sources; def `0x10` keeps the minimum, def `0x8`
   the maximum; else the last writer wins.

So **`0x20000` wins against everything except an earlier `0x20000` write of the same key in the same frame**, and
the definition flags (including the `0x140` that AI tasks set, §8) never block it. A plain script write (the
native, `0x1000`) loses to any strong AI write; that is why the native alone is not enough on a car with an AI
driver.

## 5. Do writes survive the frame? The per-frame resolve

`ci_resolve_driver` `0x051D7140` does its work only for a component that was written to since the last resolve
(dirty byte `+0xF8`, set by every accepted write): it caches the wheel angle at `+0x148`, calls `ci_resolve`
`0x051D7610`, then **empties the change list** (`+0x5C = 0`) and the timed count:

```asm
0x051d7168: movzx    ecx, byte ptr [rcx + 0xf8]
0x051d716f: call     0x4da4370
0x051d7178: je       0x51d72a9
0x051d717e: vmovss   xmm0, dword ptr [rsi + 0xf4]
0x051d71a1: call     0x51d74f0
0x051d71a8: jne      0x51d71d2
0x051d71d5: mov      byte ptr [rsi + 0xf8], 0
0x051d71e5: call     0x4fe3410
0x051d71ea: vmovss   dword ptr [rsi + 0x148], xmm0
0x051d7207: call     0x51d7610
0x051d720c: mov      dword ptr [rsi + 0x6c], r12d
0x051d7210: mov      dword ptr [rsi + 0x5c], r12d
```

In `ci_resolve`, a key with a write this frame takes that value (plus any additive bias, clamped) and gets
flag bit 1; a key with **no** write this frame is reset to its default unless it is latched (value flags bit 0),
and loses bits 1–3 either way:

```asm
0x051d782a: mov      r12b, byte ptr [r15 + 6]
0x051d7831: test     r12b, 1
0x051d7835: jne      0x51d787f
0x051d786c: call     0x4ec2e80
0x051d7878: mov      dword ptr [r15], eax
0x051d787f: and      al, 0xf1
0x051d7881: mov      byte ptr [r15 + 6], al
```

Consequences for the copy:

- **Write every frame.** A frame without our write puts the inputs back to their defaults at the next resolve
  (or keeps the last value for a latched key). That is harmless (a coasting car), but the inputs must be
  rewritten each frame.
- **Stopping needs one last write.** When nothing at all writes to the component, it stays clean and the resolve
  does not run, so the last values stay. On release, write neutral values once (ViceOnline zeroes the four
  inputs on release, payload `0x8cf70`–`0x8cfaf`).
- **Order does not matter.** The resolve runs inside the control-input system update (`0x03D1DB80`,
  `0x03D1DE20`, called from `0x03D1D7F0` / `0x03D1DA80`, which are only referenced by address: `lea` at
  `0x03D1D79F` and `0x03D1D9C1`, a job-system callback), so its position
  relative to our main-thread tick (`main_tick_callsite` `0x00B0C9BD`) cannot be fixed statically. It does not
  need to be: with `0x20000`, our write wins between two resolves whenever it lands. The cost is at most one
  frame of latency.
- **The resolve can be held back** for a car: `0x051D74F0` lets it run when `comp+0xF9` bit 0 is set, or when
  the car has no record from `0x04DA0DF0`, or that record's `+0x60` ≠ 0 or `+0x14` bit 5 is set. While it is
  held back, the change list is kept, and with `0x20000` the *first* write of the window stays. A local copy
  should resolve every frame; the read-back log (§12) shows it if not.
- **Hold time.** A nonzero fifth argument of `0x05299A50` keeps re-applying the write for that long (timed list,
  counted down with `comp+0xF4 × 1000.0` (`0x06159C28`), so milliseconds). We pass 0, as ViceOnline does.
- **Thread.** Our tick runs on the main thread with engine TLS, the same place script natives run; the native
  `_SET_VEHICLE_CONTROL_INPUT_FLOAT` reaches the same store from there, so calling `0x01631990` from our tick is
  as safe as a script doing it.

## 6. Who writes the inputs

- **Composite "driving inputs" writer** `veh_set_driving_inputs` `0x0185DAC0` `(comp, const DrivingInputs*,
  flags)`: `{+0 steer angle, +8 rear steer angle, +0xC throttle, +0x10 brake, u8 +0x14 handbrake}`, always with
  flags `| 0x1` (strong). Used by AI driving tasks (`0x046CCE30` from task `0x046CA7F0`), by the parked/no-driver
  case `0x0185DA30` (zeros and handbrake on, called from `0x04883730`, a ped task step that holds the car handle at `task+0x110`), and by
  animation/cutscene playback `0x04C36620` (flags `0x2000`).

```asm
0x0185dae4: mov      esi, r8d
0x0185dae7: or       esi, 1
0x0185dafa: call     0x5415810
0x0185daff: vmulss   xmm1, xmm0, xmm6
0x0185db22: movabs   rdx, 0x74d5e09100000000
0x0185db7f: movabs   rdx, 0xcf46bc1a00000000
0x0185db9d: vmovss   xmm1, dword ptr [rbx + 0xc]
0x0185dbbc: movabs   rdx, 0xea0151dc00000000
0x0185dbda: vmovss   xmm1, dword ptr [rbx + 0x10]
0x0185dbf9: movabs   rdx, 0xe83633c00000000
0x0185dc17: cmp      byte ptr [rbx + 0x14], 0
0x0185dc43: movabs   rdx, 0x281e61a500000000
```

- **Strong (`0x1`) writers** of throttle, brake, steering: `0x02E15650` / `0x02E15820` / `0x02E15BE0` (a small
  state machine `0x02E155E0`), `0x00ACB6D0` (steering, 13 callers including the AI vehicle tasks
  `0x049A36B0`/`0x049A3A70`), `0x04ACB400`, and others; many AI vehicle-task writers in `0x049A3xxx`–`0x049A6xxx`
  write with flags 0 through the task's component pointer (`task+0x260`).
- **AI-side (`0x800`) writers** of throttle/yaw/pitch/roll: `0x00476260`, `0x01A496A0`, `0x016BA9D0`,
  `0x04693930`, `0x05E87CB0`, `0x018FA700`, `0x049A73A0`.
- **Modifiers (`0x400`)**: the per-key processor objects the component initializer `0x03D1EE50` builds (steering
  `0x0381AEF0`, handbrake `0x0381C970`, throttle/brake `0x0381D280`, yaw/pitch/roll `0x03820500`, rearbrake
  `0x0381CEB0`); these are data-driven input mappings and the likely route of the player's pad into the table.
- **Scripts (`0x1000`)**: the natives of §9.
- **Forced (`0x20000`)**: only `0x0121DC50`, a steering write from `0x0121DA70`:

```asm
0x0121dc78: call     0x5415810
0x0121dc9b: movabs   rdx, 0x74d5e09100000000
0x0121dca8: mov      r9d, 0x20000
0x0121dcb7: call     0x5299a50
```

Which writer serves the player's own car does not matter for us: the sender reads the *resolved* values (§7),
whoever wrote them, and the copy's writes beat all of them.

## 7. Reading the inputs

On the sender's own car: `comp = veh_steer_comp(vehicle_id)`, then:

| Input | Getter | Returns |
|---|---|---|
| steering | `veh_get_steering_from_comp` `0x054943E0` (in rvas) | f32 −1…1; **0 unless written in the last resolve** (value flags bit 1) |
| throttle | `veh_get_throttle_from_comp` `0x04EC2D60` | f32 |
| brake | `veh_get_brake_from_comp` `0x04EC2F00` | f32 |
| handbrake | `veh_get_handbrake_from_comp` `0x04FCF9D0` | bool, value `> 0` |
| any key | `veh_ci_fetch` `0x04EC2DA0` `(comp, &out8, key64)` | the value if latched or written in the last resolve, else the default |
| wheel angle | `comp+0x148` | f32 radians (what the wheels show) |

```asm
0x04ec2d69: movabs   r8, 0xea0151dc00000000
0x04ec2d73: call     0x4ec2da0
0x04ec2d86: jmp      0x4ec2d90
0x04ec2f09: movabs   r8, 0xe83633c00000000
0x04fcf9da: movabs   r8, 0x281e61a500000000
0x04fcf9fc: vucomiss xmm0, xmm1
0x04fcfa00: seta     al
0x054943fe: call     0x5048660
0x05494405: je       0x549442d
0x0504866e: mov      al, byte ptr [rax + 6]
0x05048671: and      al, 2
0x04ec2dfa: movzx    ecx, byte ptr [rax + 6]
0x04ec2e04: test     dl, 1
0x04ec2e07: je       0x4ec2dd1
```

`0x04EC2D90` turns a value into a float (0.0 when its type is int). The trainer already reads steering this way
(`read_coop_car_states`, `VehicleState::steering` / `VehStatus::steer`); the protocol comment calling it an
"angle" should say "fraction of full lock".

## 8. The seven candidates from the Leonida notes

| Candidate | What it is | Role for us |
|---|---|---|
| `0x00565560` | `(comp, key64) → bool`: does this kind of vehicle use this key (a switch on the key hash, tests on the class byte `+0xFA`); used by address from `0x03822890` (`lea` at `0x03822D72`), `0x05B3C270`, `0x05B93760` | not a setter |
| `0x01284C80` | AI vehicle task hook (vtable slot `+0xE0` of 19 task vtables): when the task's component (`task+0x260`) changes, ORs def flags `0x140` into throttle, brake, handbrake and steering (via `0x01284F10` get / `0x01284F30` set) | makes modifiers lose and AI `0x800` writes stick; irrelevant to `0x20000` |
| `0x0185DAC0` | the composite "driving inputs" writer (§6) | optional for us (needs the steer angle, not the fraction) |
| `0x021336B0` | the cleanup of `0x01284C80` (vtable slot `+0x450`): clears `0x140` (`and` with `0xfffffebf`) | none |
| `0x03822890` | static initializer that registers `0x00565560` with the key tables | none |
| `0x03D1EE50` | component initializer: builds the per-key processor objects (`comp+0xE0`, §6) | none |
| `0x049FD260` | AI code reading this frame's *pending* writes of steering, brake, throttle, handbrake through `0x05299C40` (change-list lookup) | none |

```asm
0x01284df2: movabs   r14, 0xea0151dc00000000
0x01284e0a: call     0x1284f10
0x01284e12: mov      ebx, 0x140
0x01284e1d: or       r8d, ebx
0x01284e23: call     0x1284f30
0x021336ff: mov      edi, 0xfffffebf
0x0213370a: and      r8d, edi
0x049fd79e: movabs   r8, 0x74d5e09100000000
0x049fd7ad: call     0x5299c40
```

## 9. Natives

Handler → impl and hash are checked from the exe. "Flags" is what the impl passes to the store.

| Native | Handler | Impl | Notes |
|---|---|---|---|
| `_SET_VEHICLE_CONTROL_INPUT_FLOAT` `0x67ECBD982B3D09A5` | `0x038268E0` | `0x05D96B10` | `(&veh, hash, f32, flags)`: flags `| 0x1000`, key = hash rotated to `<< 32`, then `0x01631990` |
| `_SET_VEHICLE_CONTROL_INPUT_INT` `0xB400FB7162A3A5BE` | `0x03826940` | `0x05D96A80` | int keys |
| `_TRY_GET_VEHICLE_CONTROL_INPUT_VALUE` `0x2FB102F52A8CC950` | `0x03826A10` | `0x03826D90` | `(&veh, hash, f32*) → bool`, through `0x03826E10` and `0x04EC2DA0` |
| `_TRY_GET_VEHICLE_CONTROL_INPUT_INT` `0x42BCC36F0815FE67` | `0x038269A0` | `0x03826E60` | |
| `_SET_VEHICLE_CONTROL_INPUT_ENABLED` `0xCE8D72FFBB04E340` | `0x03826AE0` | `0x03826C90` | `(&veh, hash, bool)` → `0x04FDADB0`; sets the enabled byte |
| `SET_VEHICLE_BRAKE` `0xA1F1DEE0AEDBD5CF` | `0x04A92090` | `0x04A9EDB0` | → `0x05299B70`, flags 0 |
| `SET_VEHICLE_HANDBRAKE` `0x3B1668EF6E41AE51` | `0x04A93540` | `0x05E8B6B0` | → `0x05299B00`, flags 0, ViceOnline calls it 3× |
| `_IS_VEHICLE_HANDBRAKE_ON` `0x2BDACD959D4223F0` | `0x04A8A160` | `0x04AA7740` | → `0x04FCF9D0` |
| `SET_VEHICLE_STEER_BIAS` `0x1611B03C7B2551EE` | `0x04A94900` | `0x04A9C210` | flags `0x1002`: additive bias; ViceOnline's "mode 2" alternative |
| `_SET_VEHICLE_SMOOTH_STEERING` `0x8604DA1A956F997C` | `0x04A94720` | `0x04A9C3F0` | a bit on another component |
| `SET_VEHICLE_ENGINE_ON` `0x3465D18749B305EB` | `0x04A93160` | `0x01B8A8E0` | in rvas as `veh_set_engine_on_h` |
| `SET_VEHICLE_KEEP_ENGINE_ON_WHEN_ABANDONED` `0x17C5DC7CEAB64580` | `0x04A93B50` | `0x04A9CF60` | `(&veh, bool)`; ViceOnline calls it once |
| `SET_VEHICLE_FORWARD_SPEED` `0x60ED09180606D50B` | `0x04A933C0` | `0x0213B820` | ViceOnline 2× (hand-over / spawn with speed) |
| `SET_ENTITY_VELOCITY` `0x91692E90E3664484` | `0x03C14F10` | `0x05DAA7E0` | the trainer calls the inner `set_entity_velocity` `0x0028B690` directly |
| `TASK_VEHICLE_TEMP_ACTION` `0x4CC61ED63BD62311` | `0x044CA420` | `0x044D61F0` | not needed |

The native FLOAT impl, for the fallback:

```asm
0x05d96b3a: mov      esi, r9d
0x05d96b3d: vmovaps  xmm6, xmm2
0x05d96b44: call     0xd35050
0x05d96b5a: or       esi, 0x1000
0x05d96b74: mov      ecx, dword ptr [rbx + 0x9c]
0x05d96b7f: rorx     rdx, rdi, 0x20
0x05d96b85: mov      r9d, esi
0x05d96b8d: call     0x1631990
```

## 10. Bridge to ViceOnline's payload

Payload addresses are in the PS5 LeonidaLoader payload (see [`../leonida/NOTES.md`](../leonida/NOTES.md) §3);
`check_notes.py` decodes these lines from that file when it is present.

**The setter** (payload `0x8d187`) takes the game lock, then calls PS5 `0xa48cd0` with `rdi` = component,
`rsi` = `hash << 32`, `xmm0` = the 8-byte value `{f32, type 0}`, `edx` = 0, `ecx` = the dword at payload
`0x1196e8`:

```payload
0x08d1ab: mov      ecx, dword ptr [rip + 0x8c537]  ; 0x1196e8
0x08d1b1: vmovsd   xmm0, qword ptr [rbp - 0x18]
0x08d1b6: shl      rbx, 0x20
0x08d1ba: mov      eax, 0xa48cd0
0x08d1bf: mov      rdi, r14
0x08d1c2: xor      edx, edx
0x08d1c4: mov      rsi, rbx
0x08d1c7: call     rax
```

In the SysV ABI that is `(comp, key64, value, 0, 0x20000)`, the same argument order as our inner store
`0x05299CA0` `(comp, key64, &value, hold, flags)`: **hold 0, flags `0x20000`**. Their own log names the second
global "flags" (dwords at payload `0x1196e4` = 1 "mode", `0x1196e8` = `0x20000`):

```payload
0x088a36: mov      esi, dword ptr [rip + 0x90ca8]  ; 0x1196e4
0x088a3c: mov      edx, dword ptr [rip + 0x90ca6]  ; 0x1196e8
0x088a42: lea      rdi, [rip + 0x53683]  ; 0xdc0cc "mpvi: copy inputs on (mode %d flags %x)"
```

The four writes per frame (mode 1; mode 2 calls one native with one float instead):

```payload
0x0889e2: mov      esi, 0x74d5e091
0x0889e7: call     0x8d187
0x0889f5: mov      esi, 0xea0151dc
0x088a0b: mov      esi, 0xe83633c
0x088a1e: mov      esi, 0x281e61a5
0x088a23: call     0x8d187
```

**The component** is found from the car's `+0x9C` id (payload `0x8d139`), PS5 `0x6865f0` = our `veh_steer_comp`
`0x04EC2D10`:

```payload
0x08d14b: mov      edi, dword ptr [rbx + 0x9c]
0x08d151: mov      eax, 0x6865f0
```

**Their reader** (payload `0x8e602`, used for the sender and for the read-back check) walks our layout: it
requires `comp+0x28` = 0, scans up to 64 entries from `comp+0x1C`/`+0x20`, matches `u32 0, u32 hash`, accepts the
value when the flags byte has bit 0 or 1 (`& 3`), and otherwise falls back to the definitions at `comp+0x10`:

```payload
0x08e62c: cmp      dword ptr [rdi + 0x28], 0
0x08e63d: mov      eax, dword ptr [rdi + 0x1c]
0x08e640: mov      rcx, qword ptr [rdi + 0x20]
0x08e67c: cmp      dword ptr [rax - 8], 0
0x08e682: cmp      dword ptr [rax - 4], esi
0x08e694: test     byte ptr [rax + 6], 3
0x08e69a: mov      eax, dword ptr [rax]
0x08e6a8: mov      rdi, qword ptr [rdi + 0x10]
```

They log the wheel angle from `comp+0x148` in milliradians (`× 1000.0`, payload `0xd3640`), the same cache as
ours:

```payload
0x088b05: vmovss   xmm0, dword ptr [r15 + 0x148]
0x088b0e: vmulss   xmm0, xmm0, dword ptr [rip + 0x4ab2a]  ; 0xd3640
```

**What they send** (payload `0x8caef`–`0x8cc78`): one packed u32: steering clamped to ±1 × 127 (low byte),
throttle clamped to 0…1 × 255 (`<< 8`), brake × 255 (`<< 16`), handbrake `> 0.5` (bit 24), one more bit from
`0x8e800` (bit 25, likely direction), and bit 31 "valid". They count the frames whose written value reads back
("won %u/%u") and log `"mpvi: copy inputs released (%u of %u frames read back as written)"` when the copy stops.

## 11. Proposal for our code

### 11.1 rvas keys to add (values in [`rvas-proposed.json`](rvas-proposed.json))

| Key | Value | Signature |
|---|---|---|
| `veh_ci_store` | `0x01631990` | `void (u32 veh_id, u64 key64, const CiValue* v /*16-aligned*/, u32 flags)` |
| `veh_ci_fetch` | `0x04EC2DA0` | `CiValue* (Comp*, CiValue* out8, u64 key64)` |
| `veh_ci_def_of` | `0x04EC2F60` | `KeyDef* (Comp*, u64 key64)` (for the test log) |
| `veh_get_throttle_from_comp` | `0x04EC2D60` | `f32 (Comp*)` |
| `veh_get_brake_from_comp` | `0x04EC2F00` | `f32 (Comp*)` |
| `veh_get_handbrake_from_comp` | `0x04FCF9D0` | `bool (Comp*)` |
| `veh_set_ci_float_h` | `0x05D96B10` | `void (&ScriptHandle, u64 hash, f32, u32 flags)` (fallback) |
| `veh_set_ci_enabled_h` | `0x03826C90` | `void (&ScriptHandle, u64 hash, bool)` (fallback) |
| `veh_keep_engine_on_abandoned_h` | `0x04A9CF60` | `void (&ScriptHandle, bool)` |
| optional: `veh_ci_store_comp` `0x05299A50`, `veh_tryget_ci_value_h` `0x03826D90`, `veh_set_brake_h` `0x04A9EDB0`, `veh_set_handbrake_h` `0x05E8B6B0`, `veh_set_driving_inputs` `0x0185DAC0` | | |

Already in rvas and re-checked here: `veh_steer_comp` `0x04EC2D10`, `veh_get_steering_from_comp` `0x054943E0`,
`veh_set_steer_bias_h` `0x04A9C210`, `set_entity_velocity` `0x0028B690`, `veh_set_engine_on_h` `0x01B8A8E0`.

Constants:

```rust
#[repr(C, align(16))]
struct CiValue { v: f32, ty: u32, _pad: [u32; 2] } // ty 0 = float; 16-aligned (vmovaps)

const CI_FORCED: u32 = 0x20000; // wins against every other writer (§4)
const KEY_STEERING: u64 = 0x74D5E091 << 32;  // −1..1, fraction of full lock
const KEY_THROTTLE: u64 = 0xEA0151DC << 32;
const KEY_BRAKE: u64 = 0x0E83633C << 32;
const KEY_HANDBRAKE: u64 = 0x281E61A5 << 32; // 1.0 on, 0.0 off

fn ci_write(base: u64, rvas: &RvaTable, veh_id: u32, key: u64, v: f32) {
    let val = CiValue { v, ty: 0, _pad: [0; 2] };
    // SAFETY: verified `veh_ci_store(u32 id, u64 key64, const CiValue* (16-aligned), u32 flags)`;
    // it null-checks the component and refuses unknown or disabled keys itself.
    let f: extern "system" fn(u32, u64, *const CiValue, u32) =
        unsafe { std::mem::transmute((base + rvas.fn_veh_ci_store) as usize) };
    f(veh_id, key, &val, CI_FORCED);
}
```

`veh_id` is `CVehicle+0x9C`, the trainer's `ped_entity_id` offset.

### 11.2 Sender (our own car), at the send rate

1. `comp = veh_steer_comp(id)`; if none, send no inputs (the receiver falls back, §11.5).
2. Read steering, throttle, brake, handbrake with the §7 getters (steering through `veh_ci_fetch` if the
   "0 unless written" rule of `0x054943E0` gets in the way when the car is idle).
3. Send them with the car state: steering `i8` (× 127, as today), throttle `i8` (× 127, signed in case the
   car's definition allows reverse throttle; ViceOnline uses 0…255), brake `u8` (× 255), handbrake one bit.
   This is a protocol change (Wren's crate): one 4-byte field next to `VehicleState::steering`.

### 11.3 Receiver: per frame, for each Draw car copy near enough to drive

1. Inputs at the render time: the latest received inputs (steering/throttle/brake may be interpolated between
   the two samples the track already uses; handbrake is taken as is).
2. `ci_write` the four keys with `CI_FORCED`, **every frame**, from the main tick (where `drive_coop_car` runs
   now). Stop calling `veh_set_steer_bias_h` for copies driven this way.
3. On claim (once): engine on (`veh_set_engine_on_h`) and `veh_keep_engine_on_abandoned_h(&h, true)`.
4. Correction (replaces the 25 %-slide tier and softens the pull tier of `drive_coop_car`):
   - error `e = track_pos(now) − copy_pos`; `v_cmd = v_friend + k·e` with `k ≈ 1.5 /s`, `|k·e| ≤ 4 m/s`,
     `z × 0.5`;
   - write it with `set_entity_velocity` (`0x0028B690`) only when it matters: `|e| > 0.25 m` or
     `|v_copy − v_cmd| > 0.75 m/s`, and then blend `v = v_copy + 0.3 (v_cmd − v_copy)` so the wheels and engine,
     driven by the inputs, do most of the work;
   - heading: leave it to the steering; fix the rotation only when the yaw error exceeds ~10°;
   - **snap** (teleport + velocity, as today) only beyond 6 m, after a jump in the track, or when the car is
     upside down / airborne for more than ~1 s.
5. Read-back check (next frame, before writing): `veh_ci_fetch` the four keys and compare with last frame's
   values (±0.01); count frames "won" for the log.
6. On release (the copy becomes ours, is parked or is removed): write steering 0, throttle 0, brake 0 once
   (handbrake 1.0 if it should stay parked, else 0), then stop writing. A clean component is not resolved, so
   without this last write the copy keeps its last inputs.

### 11.4 Order of the per-frame write and the correction

Inputs first, then the velocity correction, in the same tick. The inputs take effect at the next resolve
(≤ 1 frame), the velocity at once; both are rewritten next frame, so the order has no lasting effect.

### 11.5 Fallbacks, in order

1. Writes refused (read-back shows the default every frame): the key may be disabled on that car; call
   `veh_set_ci_enabled_h(&h, hash, true)` once, then retry.
2. Direct call misbehaves (wrong RVA, crash in test): the native impl `veh_set_ci_float_h(&h, hash, v, 0x20000)`
   (stored flags `0x21000`, same priority) through the script handle.
3. Inputs read back right but the car does not move (no driver, engine off): seat the friend's ghost in the
   driver seat with no task (ViceOnline does this: "mpv: ghost warp seat"); engine on and keep-on.
4. All else: keep today's velocity + pull drive (the code stays, chosen by a flag), and use only the
   brake/handbrake natives for looks.

## 12. In-game test plan and log lines

All lines go to the co-op log with the `carinput:` prefix.

1. **Definitions, once per copy** (confirms keys, type, range, latched mode, enabled):
   `carinput: copy #{id} comp {comp:#x} def steering type {t} default {d} min {lo} max {hi} mode {m} flags
   {f:#x} enabled {e}` for the four keys (from `veh_ci_def_of` and the value entry's `+5`/`+6` bytes).
   Expect type 0; steering −1…1; throttle 0…1 or −1…1; brake and handbrake 0…1.
2. **Sender, once a second**: `carinput: our car inputs steer {s:.2} thr {t:.2} brk {b:.2} hb {h} wheel {mrad}
   mrad (comp {comp:#x})`. Drive, steer, brake, pull the handbrake; check the numbers follow.
3. **Receiver, once a second per copy**: `carinput: copy #{id} want/got steer {w}/{g} thr {w}/{g} brk {w}/{g}
   hb {w}/{g} (x100) won {n}/{m} frames, err {cm} cm, corr {cm_s} cm/s, speed {copy}/{theirs} cm/s, snaps {k}`.
   Pass: `won` ≥ 95 % of frames; error mostly under 50 cm at 50 km/h.
4. **Release**: `carinput: copy #{id} inputs released ({n} of {m} frames read back as written)`.
5. **Problems**: `carinput: copy #{id}: no control component (id {id:#x})`; `carinput: veh_ci_store not in
   rvas, velocity drive`; `carinput: copy #{id}: key {name} refused (enabled {e}), enabling`.

Scenarios, in this order: (a) friend's car parked, friend accelerates straight: the copy must roll on its own
(else fallback 3); (b) full lock left and right at low speed: the copy's front wheels turn the same way (sign of
steering); (c) handbrake turn; (d) hard brake to a stop; (e) a jump (snap path); (f) the friend gets out (release
line, copy stays put).

## 13. Limits

- Static analysis only; nothing ran in game. The physics response of a copy with no driver, the key ranges and
  latched modes (data, not code) are for the test to confirm.
- The exact frame position of the resolve relative to our tick is not fixed statically (job system, §5); the
  design does not depend on it.
- The player's pad route into the table is inferred (modifier objects, §6), not traced end to end; the sender does
  not depend on it.
- ViceOnline's payload is a PS5 build of the same game version: their flags and layout match ours, but PS5
  addresses are not ours (bridged by behaviour, not by address).

## Check

```
cd menyoo-dx12-src
python -I docs/research/carinput/tools/make_dumps.py     # rewrites disasm/ from the exe
python -I docs/research/carinput/tools/check_notes.py    # exit 0 = everything above matches the exe
test -s docs/research/carinput/NOTES.md
```
