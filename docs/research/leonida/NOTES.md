# LeonidaMenu v0.6 "ViceOnline": how its co-op syncs, and what Tide's Trainer can borrow

Research for the board task "Research: how LeonidaMenu's ViceOnline multiplayer works (smooth
player/ped/traffic sync), and what to borrow for Tide's Trainer co-op". **Static analysis only** of
`re-third-party/LeonidaMenu_v0.6/LeonidaMenu_v0.6/LeonidaLoader_v0.6.elf` (PS5, game 01.002.001). Nothing
was run, no server was contacted, and no third-party code is copied here. Everything below is written
in our own words; addresses are the evidence. No trainer or server code was changed.

## Verdict, in plain words

**Their smoothness comes from three choices, and we can copy all three:**

1. **Players talk directly to each other, about 60 times a second.** ViceOnline is peer-to-peer UDP
   (encrypted). Their server only introduces the two consoles, punches a hole through the routers, and
   passes packets on when that fails ("relayed"). Each state packet goes straight to the friend
   while it is fresh, and the friend's copy is aimed at where the player will be **now**: the newest
   sample carried forward by its own age. We send through our server at 20 Hz and draw the
   friend about two snapshots in the past.
2. **The friend's person is walked by the game, never pushed.** Their copy (they call it the "ghost") gets one
   "go straight to this point" task aimed about a quarter of a second ahead of the friend. The task is
   renewed only when the point has moved enough, at most every 8 frames. Its pace is a **continuous** move
   blend worked out from the walk/run/sprint speeds measured on that very ghost. Standing turns use a
   "turn to heading" task. Its position is put right only when it is more than **6 m** off (or stuck),
   with no per-frame position nudges, so there is no foot sliding and no gait popping.
3. **A friend's car is driven by the friend's own inputs.** The copy car gets the sender's steering,
   throttle, brake and handbrake written into its controls every frame. The game's physics drives it,
   so wheels, suspension and steering look right, and a small velocity correction keeps it on the
   friend's path.

Their "Host the world" / "Sync area" is the same owner/follower idea as our traffic: one console (the
host) owns ambient people and cars near the players. It sends them over a separate bulk channel, and the
other console hides its own population (fading it out) and shows puppets. What they do and we do
not: **damage, kills, car hits and car-jacks on a puppet go to the host as events**, and the host
applies them; **wanted stars are simply copied** from the friend (only raised, only within 200 m);
and the bulk channel is **switched off when the link is relayed** (a relay too slow for traffic would
only make it worse).

**Best value for us, in order** (details in section 7):

| # | Change | Fixes | Effort |
|---|---|---|---|
| 1 | Walk the friend's copy with one go-straight task + continuous move blend (calibrated speeds), renewed on target change (≥ 8 frames apart), heading task when standing, snap only past ~6 m, no position nudges | "friends' movement not smooth" | 2–3 days + tuning |
| 2 | Same for traffic people (`walk_traffic_ped`): continuous blend, lead ≈ 0.25 s + speed term, drop the 10 %/frame position pull | sliding / pace jumps of traffic people | 1 day |
| 3 | Draw players at "newest sample + age × velocity" (dead reckoning) instead of two snapshots back; send player state at 30–60 Hz (server forwards at once) | latency, "rubber band" feel | 2–4 days (protocol) |
| 4 | Car copies driven by the sender's inputs (steering/throttle/brake/handbrake) + velocity correction | car copies look stiff / slide | 3–5 days (input component RE first) |
| 5 | Wanted level: copy the friend's stars (raise only, within a distance) as a fallback to the stand-in | police for followers | 0.5 day |
| 6 | Follower: fade population out instead of deleting at once; keep a candidate list of the nearest ~96 and send the closest | traffic pop-in close | 1–2 days |

---

## Method and tools (all in [`tools/`](tools/), run with `python -I`)

The loader ELF has a symbol table (functions named) and DWARF, but only for libpng. **The menu that
runs inside the game is a second ELF embedded in the loader's `.rodata`** (file offset `0x4fe5d0`, size
`0x11b718`). That payload is **stripped** (3 dynamic symbols). Its code was followed through its log strings
(it logs a lot, e.g. `"mp loco: err %d max %d dz %d cm, v %d cm/s, mode %d, tasks %d"`).

- [`tools/syms.py`](tools/syms.py): sections/segments and symbol search (loader).
- [`tools/loader.py`](tools/loader.py): loader disassembler with symbol names, GOT import names and
  string xrefs (`fn ol_tick`, `callers ol_tick`, `strx <regex>`).
- [`tools/got.py`](tools/got.py): loader GOT slot → imported function.
- [`tools/inner.py`](tools/inner.py): the embedded payload, read straight out of the loader file:
  `strx <regex>` (strings with code xrefs), `fn <addr>` (function by prologue/call-target bounds),
  `dis`, `callers`, `imm64`, `immx`.
- [`tools/natcalls.py`](tools/natcalls.py): every game-function call site of the payload (see 1.4).
- [`tools/strs.py`](tools/strs.py), [`tools/dwarf_cus.py`](tools/dwarf_cus.py): string and CU listing.
- [`tools/xbox_find.py`](tools/xbox_find.py): finds 32-bit constants (e.g. field-name hashes) in **our**
  Xbox exe and the function that holds each one (the bridge for section 6).
- [`tools/check_notes.py`](tools/check_notes.py): re-verifies the key facts of this file (see "Check").

pyelftools/capstone live in a venv: `E:/Gta 6 xbox/re-tools/venv-elf` (created for this task);
`xbox_find.py` uses pefile from `re-tools/pylib`.

Address spaces used below: **loader** = loader ELF vaddr (symbol names given); **payload** = vaddr in the
embedded ELF; **PS5 game+X** = a game handler offset the payload calls (absolute = `0x400000 + X`);
**our RVA** = our Xbox exe (`game_scarlett_master.exe` 1.0.2.1).

### 1.4 (method note) How the payload calls the game

There are no native hashes in the payload (none of our 151 known hashes occur as 8-byte values, and
`imm64` finds only 231 distinct 64-bit immediates, none of them native-like). Every native call goes
through one invoker, payload `0x5b9cf`:

```
payload 0x5b9cf  invoke(handler_off edi, args rsi, argc edx, ret rcx)
0x05b9f8: mov qword ptr [rbp-0x48], rsi     ; ctx+0  = args
0x05b9fc: mov qword ptr [rbp-0x40], rcx     ; ctx+8  = ret
0x05ba00: mov dword ptr [rbp-0x38], edx     ; ctx+0x10 = argc
0x05ba2d: add rax, 0x400000                 ; PS5 game base is fixed
0x05ba3a: call rax                          ; the game's own native handler
```

So they call **PS5 handler addresses** directly: 1,481 call sites, 461 distinct handlers
(`natcalls.py` with no function argument). The context layout is the same as ours (args at `+0`,
ret at `+8`, argc at `+0x10`; see `../netcode/NOTES.md`). Without the PS5 executable, handler names
are **inferred** from argument shapes, return use and the log line next to each call. Section 6 says
how sure each one is. Other game code is called by absolute address (`mov eax, imm; call rax`), and
engine structures are read directly (e.g. the packed entity position at `+0x70`).

---

## 1. Transport and topology

### 1.1 Who does the networking

Two halves, joined by a shared-memory "box" in the game process at `0x9200000000`:

- **In the game** (payload): reads the player and world each frame, writes its outgoing state record,
  events and bulk data into the box, reads the friend's records from it, and drives the copies.
- **The loader** (a separate PS5 process): does all networking. Its main loop
  (`main+0x3792`, loader `0xaa42`) calls `ol_tick(now_ms)`, then waits on the socket with
  `poll(timeout = min(ol_tick's answer, 16 ms))` (loader `0xaa8f`–`0xaae1`). Incoming packets therefore wake it at
  once, and the box is pumped at least every 16 ms. The box is read and written through
  `kernel_proc_copyout/copyin` (`kio`, loader `0x18300`) or ps5debug (`dbg_read`/`dbg_write`). The
  status line `"online: mem via %s, read %d B avg %u us max %u us%s"` reports which, and
  `": too slow, the bulk channel (Sync area) is not carried"` (loader `0x49a590`) shows the bulk data is
  dropped when those reads are slow.

### 1.2 Topology: rendezvous server + direct peers + relay fallback

- One UDP socket (`socket`, `bind`, `getsockname` in `ol_tick` at `0x12184`–`0x121c8`), IPv4 `sockaddr_in`
  (`sendto(..., addrlen 0x10)`), receive buffer 1,500 B (`recvfrom(..., 0x5dc)` at `0x10f30`).
- **Server**: a single hard-coded host name with a pinned IPv4 fallback (`ol_tick` `0x1200c`, `0x12119`,
  `"online: DNS failed (%d), using the pinned address"`). It handles create/join by ID + password,
  the **roster** (`ol_roster`: `"online: roster v%u: %d members, host m%u epoch %u"`), heartbeats
  (`"online: server lost (no heartbeat answer for 15 s), play goes on"`), and NAT punching
  (`"online: peer m%u punching (%s)"`). Play goes on when the server is lost: it is not in the data path.
- **Peers** send to each other directly (`ol_psend`, link state byte `peer+3` = 1/2, address `peer+0x28`).
  `"Players in a session see each other's IP address"` (payload string) is the user-visible consequence.
- **"relayed"**: when punching fails the link state becomes 3 and `ol_psend` wraps the (already
  end-to-end encrypted) packet in a server envelope of kind `0x1a` with the target member id and
  sends it to the server (`ol_psend` `0x334d2`–`0x3351e`, only if the payload is < `0x47d` B). The status
  bar shows `", relayed"`. When relayed, the Sync area is not carried (`", relayed (Sync area off)"`,
  payload `0xe88b2`; `"mpa: sync area off (%s)"`): only the player state goes through the relay.

### 1.3 Security

X25519 key agreement (`ol_x25519`), ChaCha20-Poly1305 AEAD (`ol_chacha_xor`, `ol_aead_tag`,
`ol_seal`/`ol_open`). The server's public key is built in (`"online: no server key (OL_SRV_PK is zero):
Online off"`). There is a self-test at start-up (`"online: self-test ok (random %s)"`).

### 1.4 Packet layout

Every packet starts with an 8-byte header that is authenticated but not encrypted:
`u8 kind, u8 1, u16 sender id, u32 per-link sequence`. Then come the encrypted body and a 16-byte tag
(`ol_ssend`/`ol_psend`: `len + 0x18` = 8 header + 16 tag; body ≤ `0x499` = 1,177 B).

| Kind | Size of body | What (evidence) |
|---|---|---|
| < 0x40 | — | client↔server (roster, session, heartbeat); `ol_tick` `0x10f8a`: `kind < 0x40` from the server, `≥ 0x40` → `ol_prx` |
| 0x1a | wrapped | relay envelope (to the server, for member X) |
| 0x40 | 12 | link hello / punch (`ol_tick` `0x12c2a`, `0x12c52`) |
| 0x42 | 4 | link keep-alive/ping (`0x12b93`) |
| **0x44** | `0x184 + 64·n` | **state frame**: 12-byte header + the **376-byte (`0x178`) player record** from the box + up to 6 event records of 64 B (`0x13cd1`–`0x13cfc`) |
| 0x45 | ≤ `0x480` + 8 | **bulk chunk**: Sync area data, the 2,816-byte (`0xb00`) block cut into chunks (`0x1394e`); `"rx … bulk %u (incomplete %u)"` |
| 0x46 / 0x47 | 12 / ≤ chunk | blob offer / blob chunk: identity (outfit, look, name) "blobs" (`0x1409c`, `0x1413c`) |

**Events** ride inside state frames: a 32-slot ring of 64-byte records (`seq u16, type, len ≤ 56,
FNV-1a checksum folded to 16 bits`). Each frame repeats the newest few not yet acknowledged, so a lost
packet costs nothing (`ol_tick` `0x139b2`–`0x13bea`; payload `"mp: in %d lost %d | rtt %d ms D %d ms
age %d ms off %d ms | ev in %d out %d drop %d ring %d | %s"`). Records carry a layout id
(`0x1a48014c`) and FNV check, and menus of different builds ignore each other (`"mp: peer layout %x,
ours %x: ignored (both menus must be the same build)"`).

**Send rate**: the game side rebuilds the record every game frame (payload sender `0x88c7a` runs per
frame and reads the frame time to compute fps, `0x8b1ba`). The loader sends a 0x44 frame per pump when
there is a new record, with a pump at least every 16 ms. That is about 30–60 frames a second, capped by the
game's frame rate. Their status line prints the measured `tx %.1f fr/s`. (We did not pin an exact
divider; treat "≈ frame rate" as likely, not proven.)

**Quantisation**: positions are sent as floats (no packing found in the state path). The engine's own
packed position (below) is read and turned into floats. Sizes are small anyway (376-byte record).

---

## 2. The friend's person ("ghost"): how it is driven

Code: payload `0x75d31`–`0x7ee34` (one big per-frame function: life, stance, combat, scenarios,
locomotion) plus small task helpers at `0x8cd1c`–`0x8f2c1`.

### 2.1 Samples, not a deep buffer

Each frame the ghost code copies **the two newest remote records** (`2 × 0x178` bytes from the box at
`0x92000004c0`, payload `0x75f65`–`0x75f81`), checks each (FNV, layout id) and uses the newest. There is no
playout buffer: the target is the newest sample **carried forward by its age along its velocity**
(dead reckoning; the stats line reports `age %d ms` and `rtt`). This is the main difference from our
`coop::interp` (which draws ~2 snapshots ≈ 100 ms+ in the past).

### 2.2 Position read straight from the engine

The ghost's own position is read from the entity, not through a native: `f32 x,y` at `+0x70/+0x74`,
`f32 z` at `+0x78`, `i16` cell x/y at `+0x7c/+0x7e`, with **world = cell × 32 m + f32** (payload
`0x7b4ec`–`0x7b544`, `0x8ea9d`–`0x8eabd`; constant 32.0 at payload `0xd3a74`). The sender reads the local
player the same way (`0x88ce2`–`0x88cfa`). This is **the same layout as ours** (`rvas.json` offset
`ped_pos_packed` = `0x70`).

### 2.3 Locomotion: one task, continuous pace, rare corrections

Default tuning (an int table at payload `0x119728`–`0x11975c`, values in brackets):

- **Lead point** = remote position + velocity × (**250 ms** [`0x11975c`] + a speed term × 0.5)
  (`0x7e3b3`–`0x7e3fb`).
- **Order**: a go-straight-to-point task at the lead point, with move blend and final heading
  (helper `0x8edce` → PS5 game+`0x6d308a0`: `ped, vec3 target, f32 move blend, i32 -1 (no timeout),
  0, f32 0.25, f32 heading`, the same 0x50-byte argument block as our `TASK_GO_STRAIGHT_TO_COORD`).
  It is first issued when the ghost starts moving (`0x7e491`, mode 1 → 2). It is **renewed only when the
  lead point has moved away from the current target by more than a threshold, and at least 8 frames
  [`0x119754`] after the last order** (`0x7e9e0`–`0x7ea34`).
- **Pace = continuous move blend from measured gait speeds** (`0x8ed5f`): the ghost's own walk, run and
  sprint speeds are measured (`"mp loco: ghost speeds walk %d run %d sprint %d cm/s"`, stored at
  payload `0x1654e0/e4/e8`), and the friend's speed `v` maps to
  `v/v_walk` (0–1), `1 + (v − v_walk)/(v_run − v_walk)` (1–2), `2 + (v − v_run)/(v_sprint − v_run)` (2–3),
  3 above. It is clamped to at least 1.0 when the task is renewed (`0x7ea28`). So the gait blends smoothly
  through walk/jog/run instead of switching between 1, 2 and 3.
- **Standing turns**: a turn-to-heading task with a 1,500 ms timeout (`0x7ec9b` via helper `0x8ecc4`
  → game+`0x6d29cd0` `(ped, heading, 1500)`; log `"mp loco: standing turn did not follow, step %d"`).
- **Direct velocity / heading** only in special cases (falling, jumps, failed task: `0x7e80c` helper
  `0x8ec6e` → game+`0x6b69ae0` `(ent, vx, vy, vz)`, then game+`0x6b5fa60` `(ent, heading)`), and a
  `"mp loco: ghost %s failed, position only"` fallback.
- **Snap** (teleport) only when the error passes **6 m** [`0x119740` = 600 cm × 0.01] or the ghost has been
  stuck for 16 frames (`0x7d00c`–`0x7d059`, `"mp loco: snap (err %d cm, dz %d cm)"`). No per-frame
  position correction was found in the normal walking path.
- **Task budget**: before giving any task, `0x61d96` checks that a game pool (PS5 `0xdc27100`, almost
  certainly the task pool) has **400 free slots** (`count + 0x190 < capacity`). They also count
  `tasks/s` and natives per frame (`"natives avg %d peak %d, tasks/s %d"`).
- **Logging** every 30 frames when the error is ≥ 31 cm or the friend is moving faster than 0.3 m/s
  (`0x7b582`–`0x7b5a4`).

### 2.4 Actions

- **Aiming / shooting**: a "go to coord while aiming at coord" task with move blend and aim point
  (game+`0x6d46230`, 13 cells; `"mpc: aim task cls %d mbr %d aim %d %d %d"`), re-given when it ends
  (`"mpc: aim task not running … again"`). Shots are events (`"mpc: shot +%d (counter %d, ammo %d,
  by %s) at %d %d %d"`, `"mpc: ghost fires %d (weapon %x dmg %d) to %d %d %d"`). Old shots are dropped
  (`"mpc: %d remote shots dropped (age %d ms)"`). Weapon given by row, with reload mirrored.
- **Stance**: crouch / cover / duck / action mode as tasks (`"mp stance: ghost cover %s at %d %d"`,
  game+`0x6d3ec20`; `"ghost action mode %d"`, game+`0x6c4cdc0`). The sender sends
  `posture, flags, gait, motion state` (`"mp stance: me posture %d flags %x gait %d ms %x v%d"`).
- **Animations / scenarios**: the friend's clip dict/clip and phase (`"mp anim: ghost plays %x/%x fl %x
  phase %d pct"`); scenarios started by a task with up to 3 tries (`"no task 72 after 3 tries"`).
- **Ragdoll / death**: `"mp life: peer ragdoll -> ghost knocked"`, `"peer died (state %d): ghost killed"`,
  respawn, `"ghost dead here, peer alive: made again"`.

---

## 3. Cars

Code: payload `0x85694` (copy of the friend's car: "mpv"/"mpvi") and the sender `0x88c7a`.

- **The copy is driven by the friend's inputs.** Every frame the copy car gets four control
  values written by **hashed name**: `steering` `0x74d5e091`, `throttle` `0xea0151dc`, `brake`
  `0x0e83633c`, `handbrake` `0x281e61a5` (joaat of those words; payload `0x889df`–`0x88a23`, and zeroed on
  release `0x8cf70`–`0x8cfaf`). The setter `0x8d187` takes the game's lock (PS5 `0x401050` / `0x401000`), then calls
  a hash-keyed parameter setter on the car's control component (PS5 `0xa48cd0`). The component is found from
  the entity id at `+0x9c` (`0x8d139` → PS5 `0x6865f0`; **`+0x9c` is our `ped_entity_id` too**). An
  alternative mode (`mode 2`) uses a native instead (game+`0x6d9e720`, `(vehicle, f32)`).
- The **sender reads its own car's inputs the same way** (`"mpvi: our car's inputs unreadable (comp %x,
  table2 %d)"`). They check the write took: `"mpvi: steer %d/%d thr %d/%d brk %d/%d hb %d/%d (want/got x100)
  won %u/%u wheel %d mrad pedal %d rpm %d dir %d/%d"`, `"copy inputs released (%u of %u frames read back
  as written)"`.
- **Path correction**: a velocity compensation and yaw error (`"mpv: drive err %d cm z %d cm spd %d
  cm/s comp %d,%d cm/s yaw err %d mrad steer %d pct air %d age %d ms"`), and a snap when far
  (`"mpv: snap %d cm (z %d cm) at %d cm/s, copy %d cm/s, age %d ms"`).
- **Hand-over**: when you get into the friend's car copy it becomes yours (`"mpv: we drive the copy of
  %x: it is our car %x now"`, `"mpv: hand-over: our car %x is now the copy of %x"`); a parked copy is put
  in place (`"mpv: parked copy put in place (%d cm off)"`). Looks (paint, dirt, mods) go as versioned
  events (`"mpv: look v%u try %u: %u added, %u removed"`).
- The ghost gets in and out with tasks, falling back to a warp into the seat (`"mpv: ghost enter task, seat
  %d"`, `"mpv: ghost warp seat %d by %s"`).

Ours (`coop::cars`, `interp`): the copy is moved to the interpolated state every frame (velocity + pull),
and the copy's wheels and steering are whatever physics makes of that push.

---

## 4. "Host the world", "Sync area (peds + traffic)", "Shared world up to (m)"

### 4.1 Roles and world

- **Host the world**: a preference; the two consoles agree on one host (`"mpw: role %s (us %x pref %d,
  peer %x pref %d)"`), and the server's roster also names a host with an **epoch** (`"mp onl: host epoch
  %d -> %d"`, `"mpr: hosting, epoch %d"`). The follower takes the host's **time, clock rate, weather (with
  crossfade) and season** (`"mpw: following the host (%s)"`, `"mpw: weather crossfade %x -> %x"`,
  `"mpw: clock rate %d -> %d ms per game minute"`) and blocks its own changes (`"mpw: local time /
  weather request dropped (synced from host)"`, `"Freeze time / console clock off while synced"`).

### 4.2 Sync area: who owns ambient people and cars

- **The host owns them.** It scans the game's pools directly (payload `0x93fff`: pool pointer PS5
  `0xdc27180`, index < `0x1fff`), keeps the **96 nearest candidates** (`0x941c9`: `cmp ecx, 0x60`), and
  picks what to send (`"popctl: host picks %d peds %d vehicles (candidates %d, gone %d)"`, `0x7f912`).
- **Replication ("mpr")**: a fixed-layout bulk block per direction (`"mpr: v%d layout %x tx %x (%d B per
  direction), dir ctrl+0x400"`; loader block size `0xb00` = 2,816 B, sent as ≤ 1,152-byte chunks of kind
  0x45). Records are per entity id: `"mpr: id %d spawn %s model %x outfit %x look %x (%d items)"`,
  `"mpr: id %d changed (… ): new puppet"`, `"mpr: id %d gone"`, `"mpr: flush %d entities"`. Stats:
  `"mpr: %s | in %d lost %d bad %d | out %d avg %d B, records %d sent %d idle | host ids %d, ready %d |
  oor %d full %d"` ("idle" records are skipped).
- **The follower ("mpp")** quiets its own population **with a fade** (`"popctl: quiet, removed %d (%d
  faded), fading %d, wanted %d"`, PS5 `0x938f0`), switches random trains off, and makes **puppets** from
  the host's records with model + outfit + look (`"mpp: + ped id %x model %x look %x made %x in %u
  frames"`, `"+ car id %x … made %x in %u frames"`). Puppet people are walked by tasks (`"tasks/s"`,
  `"ped err avg %d max %d cm"`) and snapped when off (`"mpp: snap id %x %d cm (dz %d cm)"`); puppet cars
  are snapped by distance at speed (`"mpp: snap car id %x %d cm (z %d cm) at %d cm/s"`), and seated
  drivers are warped into seats when a task fails.
- **Taking a puppet's car**: `"mpp: car id %x released (our player took it)"`, `"mph: we take puppet vehicle %d"`.
- **Hits go to the host ("mph")**: `"mph: hit sent: puppet %d dmg %d kind %d flags %d bone %x"`, host side
  `"mph: hit %d applied: dmg %d kind %d flags %d (how %d) -> death state %d"`; car hits as engine/body
  deltas (`"mph: vehicle hit sent: puppet %d engine -%d body -%d (/1000) kind %d"`); jacks
  (`"mph: jack %d: %d occupant(s) out, car %s"`); aims (`"mph: aimed at %d (react %d)"`, the host makes the
  person react). Events have an age limit (`"mph: event %x too old, dropped"`). The host's own bullets are
  shown on the follower as visuals only (`"mpa: host: mirrored bullets visual only (hit applies the
  damage)"`); deaths and wrecks then come with the replication (`"mpa: NPC death / wreck mirror off (repl
  carries them)"`).
- **Without the Sync area** (off, or relayed), kills and wrecks are still told as events with a position,
  and the other side finds the nearest matching person/car of its own (`"mp life: peer kill at %d %d ->
  our ped %x at %d m"`, `"peer wreck at %d %d -> our vehicle %x (%s model)"`). That is a cheap way to keep
  "I shot that man" consistent with no traffic sync at all.

### 4.3 Shared world distance

`"Shared world up to (m)"` gates what is shared. For example, the friend's wanted stars are copied only
within **200 m** (distance² compared with `40000.0`, payload `0x77e05`; `"mp life: peer now %d stars,
%d m away: not shared"`). When shared, ours is **raised** to theirs, capped at 6 (`0x68f03`: reads our
level, game+`0x6bbbb20`, sets and applies if lower; `"mp life: peer now %d stars -> ours %d -> %d"`).
Explosions are shown within limits (`"mp life: peer explosion at %d m not shown (too %s)"`).

### 4.4 Compared with ours (`traffic/NOTES.md`, `src/coop/traffic.rs`)

| | ViceOnline | Tide's Trainer |
|---|---|---|
| Owner | host console, chosen by preference + server epoch | owner chosen by the server |
| Path | peer-to-peer bulk channel; off when relayed | through tides-server |
| What is sent | nearest of ≤ 96 candidates, fixed-layout records, idle ones skipped | sets at `set_hz` + updates at `update_hz` |
| Follower's own population | faded out, trains off | held at 0 and swept |
| People copies | go-to tasks, error in cm, snap | go-straight (1 s refresh, integer pace) + 10 %/frame position pull, snap > 3 m |
| Damage | follower → host as hit events, host applies, replication confirms | hits → owner, owner's lists confirm, undo after `CONFIRM` |
| Without traffic sync | kill/wreck events mapped to the nearest local entity | — |

The designs match closely. Theirs differs in the follower fade, the event-only fallback, and the
movement details of section 2.

---

## 5. Our known pains → what they do

| Pain | What ViceOnline does | Borrow? |
|---|---|---|
| Friends' movement less smooth | direct P2P at frame rate, dead reckoning on the newest sample, single go-straight task with continuous calibrated move blend, renew ≥ 8 frames apart only when the target moved, heading task when standing, snap only > 6 m, no position nudges | **yes** (proposals 1, 3) |
| Traffic pop-in close | follower fades its own population; host sends the nearest of a 96-candidate list; puppets keep model/outfit/look via records | partly (proposal 6); our announce ring already preloads models |
| Police for followers | wanted stars copied from the friend (raise only, ≤ 6, within 200 m) | **yes, as a fallback** to our stand-in (proposal 5) |
| Deaths / damage of ambient peds | hits / car hits / jacks to the host, host applies, replication confirms; host bullets visual only on the follower; kill/wreck events by position when traffic sync is off | we already do the first part; add the position fallback (proposal 7) |

---

## 6. Bridge to our build (PS5 handler → native → our RVA)

The PS5 names are **inferred** (no PS5 executable here, no hashes in the payload). Confidence: high =
the log line and argument shape leave little doubt; medium = the shape fits and the namespace region
fits; low = a guess. Our RVAs are from `config/rvas.json` (`functions`) and `../netcode/natives-motion.json`
(each handler proven there by its self-hash).

| PS5 game+ | Args seen (cells) | Inferred native | Conf. | Our handler / impl |
|---|---|---|---|---|
| `0x6c7c1d0` | () → handle | PLAYER::PLAYER_PED_ID | high | known (`PLAYER::PLAYER_PED_ID` in our research) |
| `0x6b5d2e0` | (ent, bool) → vec3 | ENTITY::GET_ENTITY_COORDS | high | — (we read `+0x70` directly, as they do) |
| `0x6b64340` | (ent, 0) → vec3 | ENTITY::GET_ENTITY_VELOCITY | medium | — |
| `0x6aeeb50` | (ped, bool) → handle | PED::GET_VEHICLE_PED_IS_IN | medium | — |
| `0x6d308a0` | (ped, vec3, f32 mbr, −1, 0, 0.25, f32 heading) | TASK::TASK_GO_STRAIGHT_TO_COORD | medium | handler `0x044C5BE0`, impl **`0x044E7260`** (`task_go_straight_to_coord_h`, params `GoStraightParams` in `hook.rs`) |
| `0x6d29cd0` | (ped, f32 heading, 1500) | TASK::TASK_ACHIEVE_HEADING | medium–high | handler **`0x044C42E0`** (impl not yet in rvas) |
| `0x6b69ae0` | (ent, vx, vy, vz) | ENTITY::SET_ENTITY_VELOCITY | medium | handler `0x03C14F10`, impl **`0x028B690`** (`set_entity_velocity`) |
| `0x6b5fa60` | (ent, f32) | ENTITY::SET_ENTITY_HEADING | low–medium | — |
| (none: pace) | — | their own speed→blend map; ours: TASK::SET_PED_DESIRED_MOVE_BLEND_RATIO | — | handler `0x044C3900`, impl **`0x044EDB50`** (`set_ped_desired_move_blend_ratio`) |
| `0x6d46230` | 13 cells, mbr + aim xyz | TASK::TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD | medium | handler `0x044C5F80`, impl `0x44E65E0` |
| `0x6d3ec20` | 13 cells, cover pos | TASK::TASK_PUT_PED_DIRECTLY_INTO_COVER | low | — |
| `0x6bc4550` | () → f32 | MISC::GET_FRAME_TIME | medium | — |
| `0x6bbbb20` / `0x6bb9b40` | (player) → int | PLAYER::GET_PLAYER_WANTED_LEVEL (and friends) | medium | `PLAYER::GET_PLAYER_WANTED_LEVEL`, `SET_PLAYER_WANTED_LEVEL` (police research) |

**Engine facts that carry over 1:1** (same offsets on both builds):

- packed entity position at `+0x70` (f32 x,y,z, i16 cell x,y ×32 m) = our `ped_pos_packed`;
- entity id at `+0x9c` = our `ped_entity_id`.

**Car inputs (joaat names, the same on every platform)**: functions in **our** exe that reference all four
names (`xbox_find.py` + intersection, see "Check"): `0x0565560`, `0x1284C80`, `0x185DAC0`, `0x21336B0`,
`0x3822890`, `0x3D1EE50`, `0x49FD260` (three more refer to steering/throttle/brake only). One of them is,
or calls, the hash-keyed control-parameter setter. Finding it is the first step of proposal 4.

---

## 7. Proposals for our code (ranked by value / effort)

1. **Friend's person: replace the hidden leader + follow-offset with the go-straight scheme**
   (`src/hook.rs`, the per-peer driver that uses `CoopPeerSide.leader`; keep the leader only as a
   fallback). Per frame, per on-foot copy:
   - target = newest state + velocity × (0.25 s + 0.5 × a speed term); 0.25 s as a setting;
   - issue `task_go_straight_to_coord_h` (`GoStraightParams`, timeout −1, final heading = theirs) only when
     the target moved more than ~1.5 m or turned more than ~20° from the last order, **and** ≥ 8 frames
     (≈ 130 ms) since the last order;
   - every frame `set_ped_desired_move_blend_ratio(copy, mbr)` with a **continuous** `mbr` from the
     piecewise-linear map of 2.3, using walk/run/sprint speeds measured on the copy (or, first,
     `_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED`, handler `0x04BD3050` / impl `0x4BE6210`, which already
     respects the walk style);
   - standing: `TASK_ACHIEVE_HEADING(copy, heading, 1500)` when the heading differs by > ~25°;
   - no per-frame position writes; snap only past ~6 m, or when no progress for ~16 frames;
   - add a task budget: at most N task orders per frame for all copies (they check 400 free task slots).
   Pure logic (target, renew rule, blend map) belongs in a new `coop::loco` module with unit tests, the
   game calls stay in `hook.rs`. **Value: high. Effort: 2–3 days plus in-game tuning.**
2. **Traffic people**: apply the same rules to `walk_traffic_ped` (`hook.rs`): lead 0.25 s + speed term
   instead of a fixed 1 s; continuous blend instead of `pace` 1/2/3 (the thresholds 0.3/2.4/5.5 m/s
   cause gait pops); renew on change with an 8-frame floor instead of every second; **remove the
   `set_entity_position_light` 10 %/frame pull** (it slides feet), and keep the snap at ~6 m.
   **High value, about 1 day.**
3. **Latency**: for players only, draw at "newest + age × velocity" (clamped, e.g. ≤ 250 ms) instead of
   `MIN_DELAY_MS` behind (`src/coop/interp.rs`: a `Track::dead_reckon(now)` beside `sample`). Raise the player
   state rate to 30–60 Hz with the server forwarding at once (tides-server; a direct P2P path is a
   bigger, optional step). Keep Hermite interpolation for cars and traffic. **Medium-high value, 2–4 days
   (protocol + server).**
4. **Cars by inputs**: find our control-parameter setter among the functions in section 6 (in-game: watch
   which one runs when the player steers; or read their callers for a `(component, hash, value)` shape).
   Then send steering/throttle/brake/handbrake (4 × i8 is enough) in the car state, write them into the copy
   each frame, and keep a **velocity correction** (`set_entity_velocity` impl `0x028B690`) proportional to
   the path error instead of the position pull; snap only when far. `src/coop/cars.rs` (Draw state) +
   `hook.rs`. **High value for cars, 3–5 days, the RE step is the risk.**
5. **Wanted fallback**: if the friend has more stars and is within X m (setting, 200 m like theirs),
   raise ours (`src/coop/police.rs` next to `StandIn`). It is simple and covers what the stand-in misses.
   **Medium value, 0.5 day.**
6. **Pop-in**: on followers, fade own people/cars out (alpha down over ~1 s, then remove) instead of
   sweeping at once; on owners, rank candidates by distance to the *nearest* player and send the closest
   first (`traffic.rs`, `TrafficBook`). **Medium value, 1–2 days.**
7. **Kill / wreck events with a position** as a fallback when traffic sync is off or the copy is unknown:
   the receiver applies them to its nearest matching person/car within a few metres.
   **Low-medium value, 1 day.**

Not worth copying: their mailbox / second-process design (a PS5 constraint); their own crypto (we
trust our transport); per-build layout ids in our case (we already version the protocol).

---

## 8. Limits, and what an in-game test should confirm

- PS5 native names are inferred (section 6). The **techniques** do not depend on the names. Our
  equivalents are already proven in our exe, except `TASK_ACHIEVE_HEADING`'s impl (handler only).
- Exact meanings of the go-straight fields `+0x18`/`+0x1c` (they pass 0 and 0.25) are unknown. Test:
  issue the same order with 0.25 in `unknown_1c` and see if the stop is softer (slide distance?).
- The frame send rate is "about the frame rate" (section 1.4), not an exact figure.
- The car-input setter in our exe is not yet identified (section 6 list).
- Tests: (T1) one copy walking a recorded track with proposal 1 vs today: foot sliding, gait pops, lag;
  (T2) traffic people with proposal 2 at 30 people; (T3) task budget: count tasks per second, check the
  task pool stays healthy; (T4) car inputs: write steering on a parked car with the engine on and see the
  wheels turn.

## LeonidaWebServer (checked briefly)

`LeonidaWebServer/*.mjs` is the PC side of the phone's web-browser app: a headless browser that renders
pages and sends them to the PS5 as pictures (`README.txt`: port 9050, `webrender.cfg`/`webrender.token`).
In the loader that is the `wr_*` / `wf_*` / `wh_*` code. It has nothing to do with ViceOnline.

## Check

`python -I docs/research/leonida/tools/check_notes.py` (from `menyoo-dx12-src`, with the venv's python:
`"E:/Gta 6 xbox/re-tools/venv-elf/Scripts/python.exe"`) re-reads the loader and our exe and checks:
the embedded ELF offset, the loader functions and strings cited, the payload strings and their xref
functions, the tuning table and float constants, the invoker shape, the joaat names, and the Xbox
functions holding all four car-input names. It needs `pefile` from `re-tools/pylib` for the last part.

## Files

- `NOTES.md` (this file), `tools/*.py` (helpers above, no third-party code).

---

## 9. Addendum: exact native names (PS5 handler table)

`leonida-natives.tsv` names 440 of the 461 game functions the payload calls (name, call count, our Xbox
handler, hash). It joins each PS5 handler address with the `ps5_handler` column of
github `NotHGM/gta6-hash-database` `data/natives/natives.tsv` (hash → PS5 handler), then the hash with
VISE `profiles/natives.1.0.2.1.json` (hash → our handler). Native hashes are the same on every platform.

Corrections and confirmations to section 6:
- `game+0x6b69ae0` is **SET_ENTITY_COORDS_NO_OFFSET**, not SET_ENTITY_VELOCITY (that one is `0x6b61490`,
  21 calls). With `0x6b5fa60` = SET_ENTITY_HEADING, the pair at `0x8ec6e` is a **position snap**.
- Confirmed: TASK_GO_STRAIGHT_TO_COORD (`0x6d308a0`, ours `0x044C5BE0`), TASK_ACHIEVE_HEADING
  (`0x6d29cd0`, ours `0x044C42E0`), TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD, GET_ENTITY_COORDS.
- `0x6b64340` is GET_ENTITY_SPEED_VECTOR; `0x6aeeb50` is GET_VEHICLE_PED_IS_USING.
- Also called and worth a look: SET_VEHICLE_STEER_BIAS (5), SET_VEHICLE_HANDBRAKE (3),
  SET_VEHICLE_FORWARD_SPEED (2), SET_ENTITY_ANGULAR_VELOCITY (7), _UPDATE_PED_TASK_TRAVEL_SPEED (2),
  FORCE_PED_MOTION_STATE (2), SET_ENTITY_ALPHA / RESET_ENTITY_ALPHA, the *_DENSITY_MULTIPLIER_THIS_FRAME set,
  and the wanted set (SET_PLAYER_WANTED_LEVEL, _SET_WANTED_SUPPRESSED, REPORT_POLICE_SPOTTED_PLAYER…).
