# On-Foot Player Locomotion, Aiming, Firing (with Bullets), and Jumping

> **Scope:** Read-only research against GTA VI Xbox Series 1.0.2.1 (`game_scarlett_master.exe`, SHA-256 `e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993`), the GotTwoApples codebase (`<repo>`), a live co-op session log (`<LarpCity folder>\bin\GotTwoApples\GotTwoApples.log`, ~13:30–14:00, 2,154 lines, Tide hosting + friend Andy), and static comparison with LeonidaMenu v0.6 (`LeonidaLoader_v0.6.elf`). Every Xbox address and ABI below was statically verified and summarized in [`rvas-proposed.json`](rvas-proposed.json) (raw disassembly dumps are omitted from the public repo).

---

## Plain-Words Verdict

Friends' on-foot copies fall behind and teleport every second while running/sprinting — **396 snaps on Andy's copy (388 `too far`, peaking at 5–9 snaps in 5 seconds) and 2,214 snaps on traffic ped copies** in a single ~30-minute session at 0–11 ms ping and 0% packet loss — because **seven bugs stack on top of each other**:

1. **The game's speed-to-blend native we call is backwards.** `PED::_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED` (`0x04BE6210`) actually converts **MoveBlendRatio → m/s**, *not* m/s → MoveBlendRatio. Whenever Andy walked slowly (`<= 1.55 m/s`), the returned speed (`2.0–3.0 m/s`) slipped under our `<= 3.05` sanity check and told the copy to **run**; whenever Andy ran faster, it returned `> 3.05` (e.g. `3.295` for `1.64 m/s`) and fell back to our 3-point map.
2. **Sprint blend saturates at `3.0` with zero position convergence.** `SET_PED_DESIRED_MOVE_BLEND_RATIO` (`0x044EDB50`) clamps at `3.0`. Once a copy lags by even 1 m behind a sprinting friend, blend pins at `3.00`, leaving zero catch-up margin; with all position convergence removed in `walk_coop_peer`, the gap grows monotonically until the 6 m teleport.
3. **Every snap freezes the copy dead for 8 frames.** On a snap, `walk_coop_peer` teleports with `CPed::TeleportInner` (clearing locomotion/tasks) and **zeroes the copy's velocity**, while `loco.rs` sets `last_task = frame` — locking out the next go-straight order for `min_frames = 8` (133–400 ms!). The friend runs 1–3 m ahead before the copy even starts accelerating from zero, trapping it in a permanent snap loop (even hitting **`0.0 orders/s` across 5 snaps in 5 s** at log L938).
4. **Go-straight orders constantly brake and restart.** We send targets only 3–6 m ahead, always pass a finite `final_heading` instead of the game's verified `40000.0` ("no final heading") sentinel (so the ped brakes to align heading near the waypoint), and renew whenever the lead point moves `1.5 m` (restarting the task 2.0–2.6 times/s even on a straight sprint).
5. **Sender velocity has ~100 ms of artificial lag.** Co-op ignores the already-verified `read_entity_velocity_native` (`GET_ENTITY_SPEED_VECTOR`, `0x02084AF0`) and instead sends finite-difference position through a 100 ms EMA, causing stops and sharp turns to overshoot and feel out of sync.
6. **Player copies can be hijacked by AI events.** Unlike traffic copies, `spawn_coop_peer_ped` never calls `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS` or `SET_PED_KEEP_TASK` (both already in `rvas.json`!), so nearby explosions/gunfire interrupt the copy's walk task while `loco.rs` assumes it is still running.
7. **Aiming, firing, and jumping are either unwired or hacked:**
   - **Aiming:** The sender already sends `act::AIMING` + `aim_at` (though `aim_at` is an un-raycasted 60 m camera point), but the receiver **never reads `act::AIMING` at all**. Replacing the receiver with `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` (`0x044E65E0`) handles both standing and moving aim in one verified native.
   - **Firing & bullets:** Today the receiver spawns an invisible ped and runs `TASK_COMBAT_PED` (which freezes walking and rarely shoots). Switching to `MISC::SHOOT_SINGLE_BULLET_BETWEEN_COORDS` (`0x03EB4010`, noting **`speed` precedes `is_invisible` in GTA VI**!) driven by ammo-delta shot counts spawns real tracers, audio, muzzle/impact VFX from the copy's weapon entity, and accepts **`damage = 0`** to guarantee **zero double damage** alongside `PKT_TRAFFIC_HIT` / `PKT_LIFE` (with optional opt-in PvP via victim-applied `APPLY_DAMAGE_TO_PED`).
   - **Jumping & climbing:** Today the sender ignores the already-verified `ped_is_jumping` (`0x04BE7660`) and checks keyboard/XInput + EMA `vel[2] > 1.2`, while the receiver teleports `+0.25 m` up with a fake `vz = 5.5` and freezes walking for `900 ms`. Reading `IS_PED_JUMPING` / `IS_PED_CLIMBING` / `IS_PED_VAULTING` / `IS_ENTITY_IN_AIR` and replaying `TASK_JUMP` (`0x044E3330`) and `TASK_CLIMB` (`0x044EB1D0`) gives real jump, vault, and climb animations with zero artificial freeze.

**Bottom line:** Fixing locomotion (Phase 1) requires **zero protocol changes** and stops the >6 m snap loop immediately. Adding aiming (Phase 2), synced bullets (Phase 3), and native jump/vault/climb (Phase 4) fits cleanly inside protocol v2 with **100% backward compatibility** with existing v2 servers and trainers.

---

## 1. Root Causes of On-Foot Lag, Drift, and Out-of-Sync Movement

### 1.1 Session Log Evidence (`GotTwoApples.log`)

Quantitative breakdown from the session log (`<LarpCity folder>\bin\GotTwoApples\GotTwoApples.log`, 2 players, Tide hosting on `127.0.0.1:8001` with friend Andy, ping `0–11 ms`, packet loss `0%`, `players drawn now (+0..+11 ms)`, `30 states/s passed on at once`):

| Metric | Value in Log | Evidence Lines |
|---|---|---|
| Player walk 5 s windows | 213 | `5-log-stats.txt:4` |
| Total player snaps | **396** (`too far`: **388**, `no progress`: 2, `jumped`: 6) | `5-log-stats.txt:5` |
| High-snap windows (`>= 3` snaps in 5 s) | **61 / 213 windows (28.6%)** | `5-log-stats.txt:81-142` |
| Peak player snap burst | **8–9 `too far` snaps in 5 s** (~1.6–1.8 teleports/sec!) | Log L620, L973, L1904 |
| Snap loop with near-zero orders | **5 snaps (`10.5 m`), `0.0 orders/s`, `blend 3.00-3.00`**; **9 snaps (`11.3 m`), `0.2 orders/s`** | Log L938, L737, L1540, L1904, L1908 |
| Straight-sprint order churn | `1.8–2.6 go-straight orders/s` continuously during runs | Log L494, L500, L508, L512, L520 |
| Speed-to-blend warning | `3.2952294 for 1.64 m/s` (154/213 windows mixed game+ours, 13 game-only, 43 ours-only) | Log L41; `5-log-stats.txt:7,13` |
| Traffic ped snaps (137 windows) | **2,214** (`too far`: **1,639**, `no progress`: 9, `jumped`: 566, up to 91 snaps [79 `too far`] in 5 s) | `5-log-stats.txt:9-10, 42` |
| Player firing / aiming log lines | **0 aiming, 0 `"I fired for"` lines** | `5-log-stats.txt:16-18` |

The network link was **not** the problem (`ping 0–11 ms`, `lost 0%`, `30 states/s` live forwarding). Every single snap happened inside local on-foot locomotion execution.

---

### 1.2 Seven Proven Root Causes (Code + Disassembly)

#### Cause 1 — `PED::_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED` (`0x04BE6210`) is inverted (`MBR → m/s`, not `m/s → MBR`)

- **Code:** `carry_out_walk_plan` (`src/hook.rs:34214-34237`) calls `fn_ped_get_move_blend_ratio_for_speed(ent, v)` passing speed `v` in `m/s`, and `loco::pick_blend` (`src/coop/loco.rs:196-201`) accepts any return value in `[0.0, 3.05]`.
- **Static verification:**
  - `0x04BE6210(CPed* ped, f32 arg)` writes `arg` into a 16-byte `CTravelSpeed` struct `{ value: f32, pad: 0.5f, unit: u32 = 0, gait: u32 = 5 }` (`0x04be6223: movabs rax, 0x500000000`), calls `CTravelSpeed::InitFromMBR` (`0x009C7A60`, which clamps `arg` to `[0.0, 3.0]` and sets `unit = 0`), and then calls `CTravelSpeed::Convert` (`0x04E2D5A0`) with **`r9d = 2` (target unit = metres per second)**!
  - Inside `CTravelSpeed::Convert` (`0x04E2D5A0`):
    - `unit == 0` is **MoveBlendRatio** (`0.0..3.0`).
    - `unit == 1` is **normalized gait fraction** (`0.0..1.0`).
    - `unit == 2` is **speed in metres per second** (`m/s`).
  - With `src.unit == 0` and `dst_unit == 2`, `0x04E2D5A0` jumps (`0x04e2d73e`) straight to `MBRToSpeed_inner` (`0x04E2EAB0`) and returns **speed in m/s for that MoveBlendRatio**.
- **Consequence:**
  - When `v = 1.64 m/s`, the game interpreted it as `MBR = 1.64` (fast jog/run) and returned **`3.2952294 m/s`** (Log L41).
  - Worse, whenever `v <= ~1.55 m/s` (starting, stopping, or walking), `MBRToSpeed_inner(ped, v)` returned `~1.0–3.0 m/s`, which **passed** `loco::pick_blend`'s `<= 3.05` check and commanded **`MBR = 2.08–2.95` (full run!)** while the friend was barely walking (visible in Log L39–L40, L43–L44, and 154/213 mixed windows).
- **Engine's real `m/s → MBR` paths (verified):**
  1. **`TASK::_UPDATE_PED_TASK_TRAVEL_SPEED` (`0x044D2180`, handler `0x044CBD10`)** — accepts `ScriptTravelSpeed { pad: [u32; 2], value: f32, mode: i32, gait: i32 }` where **`mode = 3`** decrements to `unit = 2` (`m/s`, `0x031C7FD0`, `1-locomotion.txt:1136-1165`) and calls the **same** live task updater `0x00D498F0` (`[task_vtable + 0x448]`) as `SET_PED_DESIRED_MOVE_BLEND_RATIO`, **without** clamping input to `3.0`! (This is the exact native LeonidaMenu calls every frame at ELF `0x7ea76..0x7eb40`.)
  2. **`SpeedToMBR_inner` (`0x051F7CD0`, `6-deep.txt:552-813`)** — the engine's actual `m/s → MBR` function called by `CTravelSpeed::Convert` when `src.unit == 2, dst_unit == 0`, reading the ped's own 4-gait speed table at `loco + 0x1424..0x1444` (`GetGaitMinMaxSpeed`, `0x04E2E330`).

#### Cause 2 — GTA VI's 4-gait MBR scale, hard `3.0` sprint ceiling, and zero position convergence

- **Disassembly proof** (`CTravelSpeed::InitFromMBR` `0x009C7A60`, `6-deep.txt:128-162`): GTA VI has **four** on-foot gaits inside `[0, 3]`, not GTA V's three:
  - Gait 1 (walk): `MBR ∈ [0.101, 1.000]`
  - Gait 2 (brisk walk / light jog): `MBR ∈ [1.001, 1.500]`
  - Gait 3 (run): `MBR ∈ [1.501, 2.000]`
  - Gait 4 (sprint): `MBR ∈ [2.001, 3.000]`
- `SET_PED_DESIRED_MOVE_BLEND_RATIO` (`0x044EDB50`, `1-locomotion.txt:293,331`) hard-clamps `blend` to `3.0`, and `PED::SET_PED_MOVE_RATE_OVERRIDE` (`0x04BE35C0`, `1-locomotion.txt:2134`) clamps to `1.15x` (though direct write `set_ped_loco_move_rate` at `hook.rs:9607` writes `[loco + 0x1D1C]` up to `2.5x`).
- **Why copies fall behind during sprint:**
  - When Andy sprints at full player speed (`~6.5–7.5 m/s`, especially with tap-sprint), `loco::plan` (`src/coop/loco.rs:380`) computes `speed = v + clamp(0.5 * along, -1.5, 1.5)` → `8.0–8.5 m/s` → clamped to `MBR = 3.00` (`5-log-stats.txt:83-103`: `blend 2.84-3.00`, `3.00-3.00`).
  - At `MBR = 3.00`, the NPC copy's top speed is **at best equal to** (and slightly slower during acceleration/turns than) the player's top sprint speed. There is **zero surplus speed** left to close any gap caused by latency, turns, obstacles, or startup acceleration.
  - Because `walk_coop_peer` (`src/hook.rs:34318-34395`) performs **zero position convergence** while walking, every 0.3 m lost on a turn or stride transition accumulates until `err_m > 6.0 m` triggers a hard snap.
- **How LeonidaMenu avoids this (`ELF 0x7eb42..0x7ebee`) + Xbox verification (`1-locomotion.txt:1832-1921`, `6-deep.txt:2, 1645-1751`):**
  - Every frame, after updating travel speed (`target_speed = clamp(v + 0.6 * along, 0.5*v, min(9.0, 1.4*v + 1.0))`), apply a **bounded, gentle position correction** using **`ENTITY::SET_ENTITY_COORDS_NO_OFFSET` (`0x05872C60` → `0x01B74440` → `0x059BF440`)** with **`clear_tasks = 0, clear_area = 0, flag6 = 0, p5 = 0.0`**.
  - **Disassembly proof that `SET_ENTITY_COORDS_NO_OFFSET` preserves active tasks & animations:**
    - `0x01B74551..0x01B745BD` compares `dist_sq` against `[0x0615ADA0] = 400.0` (`20 m` squared). Below 20 m with `r8b = 0, r9b = 0, r15b = 0`, it calls `PedSetCoordsNoOffset_Inner` (`0x059BF440`) with `flags = 0`, `clear_area = 0`.
    - Inside `0x059BF440` (`6-deep.txt:1679-1727`), bit `0x10` of `flags` is `0` → skips `0x3C9D9F0` (task/ragdoll clear) and calls `0x1CAAD40` with **`bClearTasks = 0`**, updating the ped's world position and physics capsule **without interrupting the running walk/sprint/aim/jump task**!
    - By contrast, `teleport_entity_native` (`hook.rs:9946`) calls `CPed::TeleportInner(..., bWarp=1, bFlag6=1, bResetCamPortal=1)` which explicitly nukes locomotion anchors and active tasks, while `set_entity_position_light` only writes the raw matrix and gets snapped back by physics.
  - Adding a small rate-override boost (`set_ped_loco_move_rate` up to `1.12x` when `along > 1.2 m` at sprint) plus bounded `SET_ENTITY_COORDS_NO_OFFSET` convergence (`step = min(err * 0.12, 0.04 + 0.12 * max(0, err - 1.0))` per 60 Hz frame, dt-scaled, skipped when `< 0.05 m`) closes sprint gaps invisibly without ever reaching 6 m!

#### Cause 3 — The Snap-Freeze Loop (`loco.rs:368-374` + `hook.rs:34368-34372`)

- **Code:**
  - `src/coop/loco.rs:368-374`:
    ```rust
    if let Some(why) = snap {
        self.forget();
        self.last_task = Some(i.frame);   // <-- BUG: locks out go-straight for min_frames (8)!
        plan.snap = Some(why);
        return plan;
    }
    let free = self.last_task.is_none_or(|f| i.frame.saturating_sub(f) >= u64::from(s.min_frames));
    ```
  - `src/hook.rs:34368-34372`:
    ```rust
    let _ = teleport_entity_native(base, rvas, p_ptr, target_pos, Some(...), false);
    set_entity_velocity_native(base, rvas, p_ptr, [0.0, 0.0, 0.0]); // <-- BUG: stops ped dead!
    st.pace = 0;
    return; // <-- no go-straight issued this frame!
    ```
- **Mechanism & log proof:**
  - Every snap wipes the copy's task, zeroes its velocity to `[0, 0, 0]`, and **forbids any new walk order for 8 frames** (`133 ms` at 60 FPS, `267 ms` at 30 FPS, `400 ms` at 20 FPS).
  - During those 8 frozen frames, a sprinting friend moves **1.0–3.0 m away**; then the copy takes another ~0.5–0.8 s to accelerate from `0 m/s` back to sprint, immediately losing another 2–3 m — leaving it **4–5 m behind right after every snap**, guaranteeing another snap ~0.7 s later!
  - Worse, during FPS dips (e.g., Log L925–L938: 75 cars + 37 peds removed + 44 copies adopted) or high speed (>10 m/s), `err_m > 6.0 m` triggers *again* inside the 8-frame lockout window, resetting `last_task = frame` forever: **Log L938 shows `0.0 orders/s, 5 snaps (up to 10.5 m)`**, **L1904 shows `0.2 orders/s, 9 snaps (up to 11.3 m)`**, **L620 shows `0.8 orders/s, 8 snaps`**, **L973 shows `1.0 orders/s, 8 snaps`**!
- **Fix:**
  1. On a snap, **do NOT set `self.last_task = Some(i.frame)`** (clear `self.last_task = None`) — or better yet, **issue the new moving `Go` order on the very same frame right after teleporting**!
  2. On a snap while moving, **preserve horizontal velocity** (`[peer.vel[0], peer.vel[1], 0.0]`) instead of zeroing to `[0, 0, 0]`, and if `err_m <= 20 m`, prefer `SET_ENTITY_COORDS_NO_OFFSET` (`0x05872C60`) / `_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` (`0x01B74350`) with `clear_tasks = 0` so sprint stride doesn't reset to idle!

#### Cause 4 — Short Target Horizon, Always Passing `final_heading`, and 1.5 m Order Churn

- **Code & Disassembly:**
  - `src/coop/loco.rs:168-176, 387-399`: target is `max(lead, here + (renew_m + AHEAD_EXTRA_M) * fwd)` = only **`3.0 m`** ahead at walk/jog and `~4.2–6.0 m` ahead at sprint.
  - `walk_go_straight` (`src/hook.rs:34273`) writes `final_heading: if heading_deg.is_finite() { heading_deg.to_radians() } else { 40000.0 }`. Since `heading_deg` is always finite, **`40000.0` is never sent!**
  - Disassembly of `GoStraight_SetHeading` (`0x011F2B40`, `6-deep.txt:1116-1120`) confirms `[0x0615B728] = 40000.0f` is the exact "no final heading" sentinel. Passing a real `final_heading` on a 3–6 m waypoint causes `CTaskMoveGoToPointAndStandStill` (`0x034F0420`) to **decelerate/brake** approaching the target to turn to `final_heading`!
  - Renew condition `dist_xy(lead, o.lead) > 1.5 m` (`loco.rs:387`): at 7 m/s, `lead` moves `1.5 m` every `0.21 s` even on a dead-straight sprint — causing **2.0–2.6 full task replacements per second** (Log L494, L508, L512, L520). Each call goes through `SetScriptTask` (`0x01A5F680`, `6-deep.txt:1855-2076`), replacing the running task and interrupting sprint buildup.
- **Fix (matching proven LeonidaMenu horizon geometry at ELF `0x7e4ed..0x7ea2c`):**
  - Smooth travel direction `dir_xy` with EMA (`alpha = 0.4` on direction vector).
  - Project moving waypoint **`horizon = (2.0 * speed).max(8.0)` m** ahead of predicted `pos` (8 m at walk, **14 m** at 7 m/s sprint — the ped never sees the endpoint as "about to arrive").
  - Pass **`final_heading = 40000.0`** whenever `moving == true` (only pass real `heading_deg.to_radians()` on the final standing arrival order!).
  - Renew moving orders **only** when:
    1. Travel direction turns by `> 20°` (`dot(old_dir, new_dir) < cos(20°)`), OR
    2. Remaining forward projection to `o.target` drops below `0.5 * horizon` (halfway to the far target), OR
    3. Lateral cross-track error from the ordered ray exceeds `1.5 m`, OR
    4. **`GET_SCRIPT_TASK_STATUS(&h, 0x4E) >= 3`** (the go-straight task ended or was interrupted!).
  - Straight-line sprint renewal drops from `2.4 orders/s` to **`~0.8 orders/s`** with zero braking!

#### Cause 5 — 100 ms Lagged Finite-Difference Sender Velocity (`src/hook.rs:35357-35379`)

- **Code:** `step_coop_main_tick` (`src/hook.rs:35357-35379`) ignores `read_entity_velocity_native` (`hook.rs:9589`, calling verified `ENTITY::GET_ENTITY_SPEED_VECTOR` `0x02084AF0`, `1-locomotion.txt:2892-2946`) and instead differentiates `(pos - prev_pos) / dt` through an EMA with `tau = 100 ms`.
- **Why this causes "out of sync" stops and turns:**
  - On a sudden stop or 90° cut, the sender keeps reporting stale forward velocity for ~150–250 ms.
  - Receiver's `dead_reckon` (`src/coop/interp.rs:384-426`) extrapolates along that stale velocity AND `loco::lead_point` projects another `250 + 50*v` ms ahead — **double-extrapolating** every stop and corner so the copy visibly runs past the friend and then doubles back!
- **Fix:**
  - Read live world velocity from **`read_entity_velocity_native(base, rvas, ped)`** (`0x02084AF0`, already in `rvas.json:1018`!) on foot, with zero EMA (or at most a tiny 25 ms filter if jitter is seen; fallback to finite-diff only if `get_entity_speed_vector == 0`).
  - Also pass `loco_lead_ms` down to `120 ms + 25 ms/(m/s)` (since `dead_reckon` is already drawing at `now + ping` — currently `interp.rs` dead-reckons to *now* AND `loco.rs` adds another 250–600 ms of lead on top!).

#### Cause 6 — Missing `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS` & `SET_PED_KEEP_TASK` on Player Copies

- **Code:** `spawn_traffic_person` (`hook.rs:33896`) calls `set_traffic_person_inert` (blocking non-temporary events + keep task), whereas **`spawn_coop_peer_ped` (`hook.rs:32540-32613`) calls neither** — even though both `set_blocking_of_non_temporary_events_h` (`0x013CE0A0`) and `set_ped_keep_task` (`0x02144690`) are **already in `rvas.json:1010-1011`**!
- **Impact:** Whenever cars explode, gunfire erupts, or police arrive (constant throughout `GotTwoApples.log` L471–L543), GTA VI's AI event queue overrides the copy's `TASK_GO_STRAIGHT_TO_COORD` with flee/flinch/duck reactions while `loco.rs` still thinks its order is active.
- **Fix:** Call `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS(&h, true)` (`0x013CE0A0`) and `SET_PED_KEEP_TASK(new_ped, true)` (`0x02144690`) in `spawn_coop_peer_ped` immediately after adding to world, and verify task liveness with `GET_SCRIPT_TASK_STATUS(&h, 0x4E)` (`0x044F5070`).

#### Cause 7 — Sluggish Stops, Wide Standing Heading Deadband, and No Turn Fallback

- **Code:** `loco.rs:407-454`:
  - `MOVING_OFF_MPS = 0.25` (combined with 100 ms EMA) delays stopping; then line 432 forces `speed >= walk_mps (1.5)` even when `off_xy <= ARRIVE_M (0.4 m)`, making the copy take an extra step!
  - Standing turns wait **`TURN_AFTER_GO_FRAMES = 45` (0.75–1.5 s)**, ignore errors up to `turn_deg = 25°`, retry only every `90` frames, and have **no fallback** if `TASK_ACHIEVE_HEADING` (`0x05E53090`) doesn't turn the ped.
- **Fix (verified 3-step standing heading escalation, matching LeonidaMenu `ELF 0x7ec00..0x7ed69`):**
  1. On stop transition when `off_xy <= 0.45 m`, do NOT issue a new `walk_mps` go-straight order; immediately set desired speed `0.0` (via `_UPDATE_PED_TASK_TRAVEL_SPEED` `0.0 m/s` or `SET_PED_DESIRED_MOVE_BLEND_RATIO(0.0)`) and let the ped halt cleanly.
  2. Tighten standing heading deadband to **`12°`** (`TURN_AFTER_GO_FRAMES = 15`, `TURN_RETRY_FRAMES = 30`).
  3. Escalate standing turns in 3 steps (all verified **radians**):
     - **Step 0 (immediate):** `PED::SET_PED_DESIRED_HEADING(ped, heading_rad)` (`0x04BE1470`, `1-locomotion.txt:1446-1505`) — zero task churn, smooth upper/lower body turn.
     - **Step 1 (after 10 frames if `|delta| > 15°`):** `TASK::TASK_ACHIEVE_HEADING(&h, heading_rad, 1000)` (`0x05E53090`, `1-locomotion.txt:1256-1331`).
     - **Step 2 (after 25 frames if still `> 12°`):** smoothly slew `ENTITY::SET_ENTITY_HEADING(&h, stepped_rad)` (`0x03C27550`, `1-locomotion.txt:1620-1755`) at `4.0 rad/s` (`~230°/s`).

### 1.3 Summary of Concrete Locomotion Fixes with Numbers

| Parameter / Mechanism | Current Value | Proposed Value | Expected Effect |
|---|---|---|---|
| Speed control native | `SET_PED_DESIRED_MOVE_BLEND_RATIO` + inverted `_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED` | **`TASK::_UPDATE_PED_TASK_TRAVEL_SPEED` (`0x044D2180`, `mode=3`, `gait=5`)** (fallback: `ped_speed_to_mbr_inner` `0x051F7CD0`) | True per-ped `m/s` pace across all 4 gaits; kills false `2.08–2.95` walk surges |
| Speed catch-up formula | `v + clamp(0.5 * along, ±1.5)` clamped to `MBR 3.0` | `clamp(v + 0.6 * along, 0.5*v, min(9.5, 1.4*v + 1.0))` + `move_rate` up to `1.12x` when sprinting & `along > 1.2 m` | Gives sprint copies real catch-up headroom |
| Soft position convergence | **None** (`0 cm/frame`) | `SET_ENTITY_COORDS_NO_OFFSET(&h, pos, 0, 0, 0, 0.0)` (`0x05872C60`): `step = min(err * 0.12, 0.04 + 0.12 * max(0, err - 1.0)) * (dt*60)` if `err > 0.05 m` | Closes residual drift invisibly without killing animations |
| Moving target horizon | `max(lead, 3.0 m)` + finite `final_heading` | `horizon = max(2.0 * v, 8.0 m)` along EMA dir (`α = 0.4`), **`final_heading = 40000.0`** | Eliminates waypoint braking completely |
| Moving order renewal | `dist(lead, old_lead) > 1.5 m` (~2.4/s!) | `turn > 20°` OR `remaining_proj < 0.5 * horizon` OR `lateral_err > 1.5 m` OR `task_status(0x4E) >= 3` | Cuts task churn by ~65–75% |
| On snap (`err > snap_m`) | `TeleportInner` + zero vel + `last_task = frame` (8-frame freeze!) | Preserve `[vx, vy, 0]` vel, `last_task = None`, immediately issue moving `Go` same frame (`SET_ENTITY_COORDS_NO_OFFSET` if `<= 20 m`) | Eliminates snap-freeze loop (`0.0 orders/s` bug) |
| Sender velocity | Finite-diff + 100 ms EMA | Live **`read_entity_velocity_native`** (`GET_ENTITY_SPEED_VECTOR` `0x02084AF0`) | Removes ~100 ms lag on stops and sharp turns |
| Copy AI protection | None on player copies | `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS(true)` + `SET_PED_KEEP_TASK(true)` at spawn | Prevents explosions/gunfire from hijacking walk task |
| Standing heading | Wait 45 frames, `25°` deadband, `TASK_ACHIEVE_HEADING` only | Wait 15 frames, `12°` deadband, 3-step `SET_PED_DESIRED_HEADING` → `TASK_ACHIEVE_HEADING` → `SET_ENTITY_HEADING` (4 rad/s) | Crisp, reliable facing when stopped |

---

## 2. Syncing Aiming (Standing and Moving)

### 2.1 Why Aiming Fails Today

1. **Receiver ignores `act::AIMING` completely:** `coop_local_actions_and_looks` (`src/hook.rs:3855-3860`) already computes `act::AIMING` via `is_player_aiming_live` (which checks `input_aim_held()`, `PLAYER::IS_PLAYER_FREE_AIMING` `0x04515A10`, and `[player_comp+0x10B0]+0x15FA & 1`) and populates `ActionState::aim_at`, **but `apply_coop_peer_actions` (`src/hook.rs:4412-4600`) never reads `a.flags & act::AIMING`!**
2. **Sender `aim_at` has severe close-range parallax:** `src/hook.rs:3850` sets `aim_at = cam_pos + cam_fwd * 60.0` instead of raycasting from the camera — even though `worldprobe_raycast_camera` already exists at `src/hook.rs:30750`! Because GTA's third-person camera sits offset behind the right shoulder, aiming at a target 5 m away puts the 60 m camera point several degrees off from the ped's muzzle-to-target vector.
3. **Weapon equip runs too late and doesn't retry:** `step_coop_main_tick` (`src/hook.rs:35850`) equips the peer's weapon *after* `apply_coop_peer_actions`, throttled to 1.0 s, treats `0x5595784F` (`weapon_unarmed_human`) as an armed weapon instead of unarmed (Log L311–L1969), and sets `st.weapon = peer.weapon_hash` even when `arm_ped_with_weapon` returns `false`!

### 2.2 What to Send

Almost everything needed is **already on the wire** in `PlayerState` + `ActionState`:
- `ActionState::flags`: existing `act::AIMING` (`1 << 0`) with a **12-frame (~200 ms) release grace window** on the sender (or receiver) so brief aim flicker between shots doesn't drop the stance; add new optional bit `act::AIM_HIT` (`1 << 13`) indicating `aim_at` came from a real raycast hit.
- `ActionState::aim_at: [f32; 3]`: populated using **`worldprobe_raycast_camera`** (`hook.rs:30750`) cast from `cam_pos + cam_fwd * 0.5` out to **`120 m`** (excluding local ped), falling back to `cam_pos + cam_fwd * 120.0` on miss. Throttle the raycast to **every 3 frames** while aiming (free ~0.02 ms), and force an **immediate raycast on any shot frame** so bullet impacts are pixel-accurate.
- `PlayerState::weapon_hash: u32`: already sent every `STATE`. Normalize `0x5595784F` (`rvas.weapon_unarmed_human`) to `0` (unarmed) on both sender and receiver, and equip on receiver **before** running actions/aiming (retrying up to every 250 ms while `st.weapon != want` instead of giving up on failure).

### 2.3 Verified Native & Exact ABI: `TASK::TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD`

Our scan of the TASK handler block confirmed:
- Classic GTA V hash `TASK_AIM_GUN_AT_COORD` (`0x6671F3EEC681BDA1`) is not present under that hash in GTA VI Xbox 1.0.2.1.
- **`TASK::TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD`** (handler `0x044C5F80`, hash `0xC7A4753FEECEA54C`, impl **`0x044E65E0`** → shared inner `0x044E6030`) handles **both standing aim and moving/strafing aim in one task** — eliminating task-switch flicker when a player starts/stops strafing while ADS!
- **Exact verified x64 ABI of `0x044E65E0`** (`2-aiming.txt:1-130`, `6-deep.txt:1263-1358`):
  ```rust
  // fn_task_go_to_coord_while_aiming_h = 0x044E65E0
  extern "system" fn(
      ped: *const ScriptHandle,      // rcx: 16-byte script handle
      go_coord: *const Vec4A,        // rdx: world destination XYZ
      aim_coord: *const Vec4A,       // r8:  world aim point XYZ
      move_blend: f32,               // xmm3: 0.0 standing, 1.0 walk, 2.0 run
      slow_dist: f32,                // [rsp+0x20]: -> task+0x234 (pass 0.5)
      firing_pattern: u32,           // [rsp+0x28]: -> task+0x268 (pass 0)
      flags: u32,                    // [rsp+0x30]: OR'd into u16 [task+0x280] (pass 0x10; bit 0x40 enables arg8)
      arg8_opt: u32,                 // [rsp+0x38]: -> task+0x250 only if flags & 0x40 != 0 (pass 0)
      rel_entity: *const ScriptHandle, // [rsp+0x40]: MUST point to 16 zero bytes (NOT NULL! dereferenced at 0x044E6638)
  )
  ```
- **Critical safety detail proven at `0x044E6638`:** `arg9` (`rel_entity`) is loaded unconditionally with `vmovdqa xmm0, xmmword ptr [rax]`. Passing a null pointer will crash; pass `&ScriptHandle([0; 4])` so `vptest xmm0, xmm0` takes the world-coordinate branch (`0x044E66B2` → `0x05338810`).
- **Script task command ID = `0x54`** (`0x044E6722: mov dword ptr [rsp+0x40], 0x54`). Query **`TASK::GET_SCRIPT_TASK_STATUS(&h, 0x54)` (`0x044F5070`)** to know if the aim task is still active (`< 3`) or finished (`7`).
- **Optional head-look IK when unarmed:** `IK::_INVERSE_KINEMATICS_REQUEST_LOOK_AT` (`0x03E93450` → `0x03E93B50`, `2-aiming.txt:298-485`) can add subtle head-tracking later, but is unnecessary for armed aiming because `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` drives full weapon-aim IK and torso twist natively.

### 2.4 Standing Aim Edge Case & Coexistence with the Go-Straight Walker

1. **Standing aim (`speed < 0.35 m/s`):**
   - Passing `go_coord = here` with `move_blend = 0.0` makes the ped stand in place aiming at `aim_at`.
   - **Edge case (observed in LeonidaMenu `ELF 0x78ea2..0x79180`):** in some stances `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` finishes immediately on arrival (`GET_SCRIPT_TASK_STATUS(&h, 0x54) >= 3`). Guard this by checking task status: if it ended while still standing & aiming, alternate `go_coord = here + aim_dir_xy * 0.5` with `move_blend = 0.0` (so the ped stays planted but never finishes arrival).
2. **Moving/strafing aim (`speed >= 0.35 m/s`):**
   - Set `go_coord = target_pos + move_dir * (1.5 * speed).max(3.0)` and `move_blend = if speed < 2.4 { 1.0 } else { 2.0 }` (and update live speed via `TASK::_UPDATE_PED_TASK_TRAVEL_SPEED` `mode=3`).
3. **Renewal rate (avoiding task-restart twitch):**
   - Re-issue `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` **at most every 6 frames** (~100 ms) ONLY when:
     - Aim direction changed (`dot(old_aim_dir, new_aim_dir) < 0.94`, ~20°), OR
     - Movement class changed (standing ↔ walking ↔ running), OR
     - Moving direction turned `> 25°`, OR
     - `GET_SCRIPT_TASK_STATUS(&h, 0x54) >= 3` (task died/finished).
4. **Coexistence with `walk_coop_peer`:**
   - Aiming **replaces** the old `hold = 1` gunfire path! When `peer_aiming && armed`:
     - Ensure weapon is equipped *before* entering aim state (and set `_SET_PED_INFINITE_AMMO_CLIP(&h, 1)` `0x04AA0800` so the copy never auto-reloads mid-aim).
     - `walk_coop_peer` **skips** `TASK_GO_STRAIGHT_TO_COORD` and standing turns, **but still runs bounded soft position convergence** (`SET_ENTITY_COORDS_NO_OFFSET` with `clear_tasks = 0`) and hard snap (`> snap_m`).
     - When `peer_aiming` turns OFF (after the 12-frame grace window): call **`TASK::_CLEAR_PED_TASKS_ADVANCED(&h, 0, 1, 0, 0)` (`0x044F74C0`, `1-locomotion.txt:2571-2648`)** once, call `st.loco.forget()`, and hand straight back to the go-straight walker on the next tick!

---

## 3. Syncing Firing, Bullet Travel, and Damage Authority

### 3.1 Why Firing & Bullets Fail Today

1. **Receiver uses AI `TASK_COMBAT_PED` on an invisible dummy ped (`src/hook.rs:4502-4539`):** Spawning a hidden ped at `aim_at` and asking the copy's combat AI to shoot it fails because AI checks line-of-sight, relationship groups, weapon readiness, and target validity — and it freezes locomotion (`hold = 1`) while never syncing individual shots.
2. **Sender full-auto shot detection misses bursts:** `PED::IS_PED_SHOOTING` (`0x02144960`, `3-firing.txt:465-479`: `([comp_0x04FA1860 + 0xE58] & 2) != 0`) stays continuously `true` during full-auto fire, so rising-edge detection counts only 1 shot for an entire magazine! Even combined with `detect_weapon_shot_rising_edge` (`CWeapon +0x30C/+0x310`), counting **ammo delta** is rock-solid across semi-auto, burst, shotgun, and high-RoF full-auto weapons.
3. **Improved Sender Shot Detection:**
   - Resolve current ammo type via **`WEAPON::GET_PED_AMMO_TYPE_FROM_WEAPON(&h, weapon_hash)` (`0x05A8C8D0`, `3-firing.txt:1032-1054`)** and read ammo count every frame via **`WEAPON::GET_PED_AMMO_BY_TYPE(&h, ammo_type)` (`0x05E8BEC0`, `3-firing.txt:909-949`)**.
   - When `ammo` decreases on the same weapon (`delta = (prev_ammo - cur_ammo).clamp(1, 4)`), add `delta` to `ActionState::shots: u16` and refresh `aim_at` immediately via `worldprobe_raycast_camera`.
   - Keep `detect_weapon_shot_rising_edge` + `IS_PED_SHOOTING` rising edge (with 3-frame hold) as a fallback when the player has infinite ammo enabled (`ammo` doesn't drop!).

### 3.2 Verified Bullet-Travel Native: `MISC::SHOOT_SINGLE_BULLET_BETWEEN_COORDS` (`0x03EB4010`)

Statically verified across handler `0x03E844A0`, impl `0x03EB4010`, and inner `0x03EB3A90`.

**CRITICAL GTA VI ABI DISCOVERY — ARGUMENTS 8 AND 9 ARE SWAPPED RELATIVE TO GTA V!**
Tracing handler `0x03E844A0` (`3-firing.txt:14-35`) → impl `0x03EB4010` (`3-firing.txt:46-78`) → `0x03EB3A90` (`6-deep.txt:1543-1567`):

```rust
// fn_shoot_single_bullet_between_coords_h = 0x03EB4010
// Handler 0x03E844A0 (hash 0x389F90D37989AB34)
extern "system" fn(
    start: *const Vec4A,             // rcx: [arg+0x00] muzzle/origin world XYZ
    end: *const Vec4A,               // rdx: [arg+0x10] target/impact world XYZ
    damage: i32,                     // r8d: [arg+0x20] -> f32 [struct+0x24] (>= 0; 0 IS VALID!)
    perfect_acc: u8,                 // r9b: [arg+0x28]!=0 -> [struct+0x5C] (flag bit 0x2)
    weapon_hash: u32,                // [rsp+0x20]: [arg+0x30] -> [struct+0x20] (0x1A1810 lookup)
    owner_ped: *const ScriptHandle,  // [rsp+0x28]: [arg+0x38] (16B -> handle_to_ped 0x526E340)
    is_audible: u8,                  // [rsp+0x30]: [arg+0x48]!=0 -> [struct+0x5D] (0 adds silent bit 0x10)
    speed: f32,                      // [rsp+0x38]: [arg+0x50] -> [struct+0x28] -> [fireParams+0x144] (-1.0 = default!)
    is_invisible: u8,                // [rsp+0x40]: [arg+0x58]!=0 -> [struct+0x5E] (1 sets flag 0x1000 = invisible!)
)
```

- **Proof `damage = 0` produces full visual + audio bullet travel with zero damage (`6-deep.txt:1378-1380, 1561-1563, 1622`):**
  - `0x03EB3ADB` only rejects `damage < 0.0` (`jb 0x3eb3fe4`). With `damage = 0`, it resolves the weapon info (`0x1A1810` → `0x216C50` → `0x10170E0`), builds the orthonormal bullet basis from `end - start`, resolves `owner_ped` via `handle_to_ped`, sets `[fireParams + 0x138] = 0.0f` (`damage`), leaves `is_audible = 1` and `is_invisible = 0`, and calls **`CWeapon::Fire` (`0x00E0A0A0`)**!
  - Result: **visible tracer, weapon-accurate audio, muzzle flash at `start`, bullet travel, impact sparks/decals/glass breaks, and ZERO double damage!**
- **Exact muzzle origin (`start`):**
  1. Call **`WEAPON::GET_CURRENT_PED_WEAPON_ENTITY_INDEX(&mut wep_handle, copy_ped, 0)` (`0x0213CE40`, `3-firing.txt:816-878`)** to get the copy's held weapon entity; if valid, read its world position via `read_entity_basis_and_pos` and offset `+0.35 m` along `dir = normalize(aim_at - wep_pos)` so the bullet never clips the copy's own capsule.
  2. Fallback (if unarmed/weapon object not spawned): `start = copy_pos + 0.45 * copy_up + 0.80 * dir`.
  3. Clamp bullet length `>= 1.0 m` (if `|aim_at - start| < 1.0`, extend `end = start + dir * 20.0`).
- **Why `SHOOT_SINGLE_BULLET_BETWEEN_COORDS` beats `_TASK_FORCE_SHOOT_AT_COORD_WHILE_AIMING` (`0x044E7950`):**
  - We also disassembled `TASK::_TASK_FORCE_SHOOT_AT_COORD_WHILE_AIMING` (`0x044C59B0` → `0x044E7950`, `3-firing.txt:263-402`). It finds the copy's active `CTaskGun` (`0x152`), forces fire mode `2` (`0x79F3D0`), sets the target coord (`0x1096890`), and runs for `duration_ms` (`0x1832E90`).
  - **Trade-off:** `_TASK_FORCE_SHOOT_AT_COORD_WHILE_AIMING` triggers native recoil animations on the copy's weapon, *but* fires AI-timed live rounds that deal **real engine damage** (no `damage = 0` override!), causing double damage on shared traffic and uncontrolled fire rates. **`SHOOT_SINGLE_BULLET_BETWEEN_COORDS` is the right primary primitive** because it gives 1:1 shot parity, exact trajectory, exact weapon hash, and explicit `damage = 0` control.
- **Burst safety caps (per peer, per frame):**
  - Track `st.last_shots: u16`; compute `delta = a.shots.wrapping_sub(st.last_shots)`.
  - Drop burst if `delta == 0`, `delta > 8` (initial sync / reconnect / long stall), or state age `> 1.0 s`.
  - Cap shots spawned per frame to **`4`** so a single packet burst never hitches the frame.
  - Also pass `owner_ped = &copy_handle` so the copy ignores its own bullets and impacts attribute correctly.

### 3.3 Per-Shot Events vs `shots: u16` Counter + `aim_at`

- **Verdict: Keep `ActionState::shots: u16` + `ActionState::aim_at` (already in v2!).**
  - A monotonic wrapping counter in every 30 Hz `STATE` (`PLAYER_UPDATE`) is **self-healing under UDP packet loss**: if packet `N` drops, packet `N+1` carries `shots = prev + 2`, so zero shots are lost without needing a separate ACK/resend layer.
  - The only caveat — firing multiple shots in a single 33 ms window shares the newest `aim_at` — is visually negligible (<0.5° aim sweep in 33 ms).
  - If a sender fires while hip-firing (`act::AIMING == 0`), force `aim_at` raycast on the shot frame AND briefly enter aim pose on the receiver for ~350 ms (`fire_aim_hold`) so hip-fire shots still raise the copy's gun toward the target!

### 3.4 Damage Authority Matrix (Zero Double Damage)

How damage works today in GotTwoApples:
- **Shared traffic (`src/coop/traffic.rs`, `src/hook.rs:33969-34051`):** Follower traffic copies are damageable (`TRAFFIC_DAMAGEABLE = true`). Every 100 ms `read_traffic_copies` detects HP drop / death / ragdoll / car damage and sends `PKT_TRAFFIC_HIT` to the traffic Owner, who applies it in `apply_traffic_hit` and broadcasts the new health/death back.
- **Solo traffic fallback (`PKT_LIFE`):** When traffic sharing is off, kills/wrecks are broadcast by position/model via `PKT_LIFE`.
- **Player copies (`src/hook.rs:32601, 3723-3779`):** Spawned with `call_damage_proof(..., true)` (`DPF_NotDamagedByAnything` — completely invincible); health/death is purely **victim-authoritative** from `PedStatus` + `act::DEAD`.

**Clean Authority Table (guarantees zero double damage and zero hit-echo loops):**

| Target Hit by Friend A's Shot | Who Applies Real Damage | Mirrored Bullet `damage` on Receiver | Mechanism |
|---|---|---|---|
| **Shared traffic ped/car** (A = owner, B = follower) | **A's local game** directly; B mirrors via `TrafficMsg` | **`0` (visual/audio/VFX only)** | Prevents B's mirrored bullet from causing a fake `PKT_TRAFFIC_HIT` echo back to A! |
| **Shared traffic ped/car** (A = follower, B = owner) | **A's local copy** → `PKT_TRAFFIC_HIT` → **B's `apply_traffic_hit`** | **`0` (visual/audio/VFX only)** | Prevents double damage on B (once from mirrored bullet, once from `PKT_TRAFFIC_HIT`)! |
| **Non-shared traffic** (traffic sync OFF) | Each local game + `PKT_LIFE` kill/wreck sync | **`0`** (or optional tunable `coop_solo_bullet_dmg`, default `0`) | Avoids desynced ghost NPC kills; bullets still shatter glass/sparks/sound |
| **Player B (PvP, opt-in `coop_pvp = false` default)** | **Shooter A detects hit** → sends `PKT_PLAYER_HIT` → **Victim B applies to self** | **`0` (visual/audio/VFX only)** | Victim-authoritative health via `PED::APPLY_DAMAGE_TO_PED` (`0x04BE15B0`) or `apply_ped_health_damage`; Victim's normal `PedStatus`/`act::DEAD` syncs back to everyone. Zero double damage! |

> **Side bug spotted in Log L376 (`src/hook.rs:34009-34020`):** `traffic: get_ped_health_comp or health_comp_set_health missing from rvas.json: people cannot be hurt or killed by hits` fired even though BOTH keys exist in `rvas.json:926-927`. Cause: `set_ped_health_value` (`hook.rs:3009-3025`) returns `false` both when RVAs are `0` *and* when `get_hc(ped, 1)` returns null on an exotic/uninitialized ped. Check `rvas.fn_get_ped_health_comp == 0 || rvas.fn_health_comp_set_health == 0` before logging that RVA-missing warning.

---

## 4. Syncing Jumping, Vaulting, and Climbing

### 4.1 Why Jumping Doesn't Work Today

- **Sender (`src/hook.rs:3947-3963`):** Never calls `ped_is_jumping_native` (`0x04BE7660`, already in `hook.rs:9562` and `rvas.json:1016`!) or `read_ped_in_air_flag` (`hook.rs:9582`). Instead it checks `input_jump_held()` (keyboard/XInput only) and waits up to 600 ms for the 100 ms-lagged EMA `vel[2] > 1.2`!
- **Receiver (`src/hook.rs:4482-4489`):** Teleports the copy `+0.25 m` upward via `set_entity_position_light`, slams velocity to `[vx, vy, 5.5]`, and sets `busy_until = 900 ms` (`hold = 2`, disabling ALL walking for nearly a full second) — producing a stiff levitating pop with no jump animation and zero vaulting/climbing support.

### 4.2 Verified Native Detection on Sender

All four on-foot airborne/parkour predicates take **`(CPed*) -> u8`** directly and read bitfields from the **same component `0x04FA1860(ped->0x9C)`** (sub-microsecond, zero handle lookup!):

| Predicate | Handler | Hash | Impl RVA | Exact Check Proven in Disasm |
|---|---|---|---|---|
| `PED::IS_PED_JUMPING` | `0x04BD0EA0` | `0xFF5F4068312543A6` | **`0x04BE7660`** *(already in `rvas.json`!)* | `([comp+0xE40] & 2) \| ([comp+0xE58] & 0x80) != 0` (`6-deep.txt:2212-2216`) |
| `PED::IS_PED_CLIMBING` | `0x04BCFF40` | `0xB74019DCAC1734B0` | **`0x02144F70`** | `([comp+0xE45] & 4) != 0` (`4-jumping.txt:86-111`) |
| `PED::IS_PED_VAULTING` | `0x04BD1CD0` | `0x0A8CF4A1EE838F2E` | **`0x00FC4250`** | `([comp+0xE59] & 1) != 0` (`4-jumping.txt:146-170`) |
| `PED::IS_PED_FALLING` | `0x04BD0500` | `0x0E3B205C046D5EFD` | **`0x02144E40`** | `([comp+0xE5B] & 0x40) != 0` (`4-jumping.txt:205-219`) |
| `ENTITY::IS_ENTITY_IN_AIR` | `0x03C0DED0` | `0xB68DFF497791C813` | **`0x02084190`** (or `[ragdoll_comp+0x234] & 0x10`) | Already wrapped as `read_ped_in_air_flag` (`hook.rs:9582`)! |
| `TASK::IS_PED_SPRINTING` | `0x044C14B0` | `0xD3F03E97A81BA832` | **`0x020F4420`** *(already in `rvas.json`!)* | Already wrapped as `ped_is_sprinting_native` (`hook.rs:9572`)! |

- **Sender logic:**
  - Every tick on foot, set live state bits in `ActionState::flags`: `act::IN_AIR`, `act::JUMPING`, `act::CLIMBING`, `act::VAULTING`, `act::FALLING`, `act::SPRINTING`.
  - On rising edge of `IS_PED_JUMPING` (when not climbing/vaulting): increment `ActionState::jumps`.
  - On rising edge of `IS_PED_CLIMBING || IS_PED_VAULTING`: increment `ActionExtra::climbs`, record `climb_kind` (`1 = vault, 2 = climb`), and snapshot exact **`climb_pos`** and **`climb_heading_deg`** at takeoff!

### 4.3 Verified Native Replay on Receiver (`TASK_JUMP` & `TASK_CLIMB`)

Disassembly (`4-jumping.txt:443-940`) reveals a remarkably clean engine design:
- **`TASK::TASK_JUMP`** (handler `0x044C6EF0`, hash `0xFB1F984EF51BF79E`, impl **`0x044E3330(*const ScriptHandle)`**): allocates `CTaskJump` (`0x01934B20`, task ID `0x1B7`) with **`flags = 0`**, and submits script command **`0x70`**.
- **`TASK::TASK_CLIMB`** (handler `0x044C4720`, hash `0xBCAEED0E7626033D`, impl **`0x044EB1D0(*const ScriptHandle)`**): allocates the **exact same `CTaskJump` (`0x01934B20`)** with **`flags = 1` (vault/climb)**, and submits script command **`0x13`**.
- *(Also verified: `TASK::_TASK_JUMP_TO_COORD` `0x044E34F0` sets `[task+0x10C]=1, [task+0x110]=target_coord` on the same `CTaskJump`, but is not needed at takeoff since landing coord isn't known yet.)*

**Exact Receiver Replay Rules (Zero 900 ms Freeze!):**
1. **Jump (`a.jumps != st.last_jumps`):**
   - Preserve horizontal momentum (do NOT zero velocity!). If copy is within `2.5 m` and not already jumping/in-air: call **`TASK_JUMP(&handle)` (`0x044E3330`)** and set `st.air_mode = JumpPending { started_frame: frame }`.
   - Do **not** cancel or overwrite with `TASK_GO_STRAIGHT_TO_COORD` while `IS_PED_JUMPING(copy) || read_ped_in_air_flag(copy)` is true (or within the 12-frame engagement window).
   - While airborne, apply gentle **XY-only** soft convergence (`SET_ENTITY_COORDS_NO_OFFSET` preserving `here[2]`) if horizontal error `> 0.8 m`, never fighting the jump's Z arc.
   - **Failure fallback (after 12 frames ~200 ms):** if `TASK_JUMP` did not engage (`!jumping && !in_air`) while remote still reports `act::IN_AIR | act::JUMPING`, switch to smooth XYZ `SET_ENTITY_COORDS_NO_OFFSET` tracking until remote lands.
   - **Landing handoff:** the moment both copy and remote are on the ground (or after `1.8 s` safety timeout), exit `air_mode`, call `st.loco.forget()`, and resume go-straight immediately!
2. **Climb / Vault (`extra.climbs != st.last_climbs`):**
   - Climbing/vaulting only attaches if the ped is right at the obstacle facing it!
   - If `dist(here, extra.climb_pos) <= 2.5 m`, align the copy to the exact ledge start via **`ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET(&h, &extra.climb_pos, extra.climb_heading_deg.to_radians(), 0, 0, 0.0)` (`0x01B74350`, `1-locomotion.txt:2023-2071`, heading is in radians!)**, then immediately call **`TASK_CLIMB(&h)` (`0x044EB1D0`)**!
   - Monitor `IS_PED_CLIMBING(copy) || IS_PED_VAULTING(copy)`; if after 12 frames it did not attach (e.g., slight dynamic-prop difference), fall back cleanly to smooth XYZ `SET_ENTITY_COORDS_NO_OFFSET` until remote clears `act::CLIMBING | act::VAULTING`.
3. **Falling (`act::FALLING` without jump/climb, e.g., walked off a roof):**
   - Let physics fall naturally; apply XY-only soft convergence if `> 1.0 m` off, or XYZ soft convergence if copy didn't enter `IS_PED_FALLING`/`IN_AIR` within 12 frames.

---

## 5. Concrete Implementation Plan (Ranked by Value / Effort)

### 5.1 Priority Ranking

| Rank | Phase | Scope | Protocol Change? | New RVAs | Effort | User-Visible Impact |
|---|---|---|---|---|---|---|
| **1 (P0)** | **Phase 1: Locomotion Overhaul** | Fix inverted blend call (`_UPDATE_PED_TASK_TRAVEL_SPEED` `mode=3`), kill snap-freeze loop, far horizon + `40000.0` sentinel, angle/proj renewal, bounded `SET_ENTITY_COORDS_NO_OFFSET` convergence, live `GET_ENTITY_SPEED_VECTOR` velocity, `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS` + `SET_PED_KEEP_TASK` at spawn, 3-step standing turn | **None** | 7 (+4 existing wired) | Medium (1–2 days) | **Huge:** eliminates >95% of 6 m teleports, fixes run/sprint lag, crisp stops & turns |
| **2 (P1)** | **Phase 2: Aiming Sync** | Camera raycast `aim_at` (120 m, 3-frame throttle), fix weapon equip order + unarmed hash `0x5595784F`, drive standing & moving aim with `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` (`0x044E65E0`) + `GET_SCRIPT_TASK_STATUS(..., 0x54)` + clean `CLEAR_PED_TASKS_ADVANCED` handoff | Optional bit `act::AIM_HIT` (100% compat) | 2 (+2 from Ph1) | Low-Med (1 day) | **High:** friends visibly aim & strafe accurately where they aim |
| **3 (P1)** | **Phase 3: Synced Firing + Bullet Travel** | Ammo-delta + cooldown + `IS_PED_SHOOTING` shot counter, weapon muzzle lookup (`GET_CURRENT_PED_WEAPON_ENTITY_INDEX`), `SHOOT_SINGLE_BULLET_BETWEEN_COORDS` (`0x03EB4010`, `damage=0`, **`speed` before `is_invisible`**), remove old `aim_target`/`TASK_COMBAT_PED` hack, fix L376 health-comp warning | **None** (uses existing `shots: u16` + `aim_at`) | 4 (+2 optional reload) | Low-Med (1 day) | **High:** visible tracers, gun audio, muzzle/impact VFX, zero double damage |
| **4 (P2)** | **Phase 4: Native Jump, Vault & Climb** | Native sender predicates (`IS_PED_JUMPING`/`CLIMBING`/`VAULTING`/`FALLING`/`IN_AIR`), `TASK_JUMP` (`0x044E3330`) & `TASK_CLIMB` (`0x044EB1D0`) replay + pre-climb ledge alignment (`0x01B74350`) + 12-frame engagement monitor & fallback | New `act::*` bits + `ext::TAG_ACTION_EXTRA = 8` (100% v2 compat!) | 6 (+2 existing wired) | Low-Med (1 day) | **High:** real jump, fence vault, and ledge climb animations |
| **5 (P3)** | **Phase 5: Opt-in PvP Hits & Reload Polish** | Shooter raycast / `HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY` PvP detection → `PKT_PLAYER_HIT = 17` → victim `APPLY_DAMAGE_TO_PED` (`0x04BE15B0`); optional `MAKE_PED_RELOAD` (`0x04AA6150`) | `caps::PVP_HITS` + `PKT_PLAYER_HIT = 17` | 3 (optional) | Medium (1–2 days) | **Medium:** opt-in friendly fire / PvP with zero double damage |

---

### 5.2 Backward-Compatible Protocol Changes (`crates/gottwoapples-coop-proto` & `server`)

All additions stay inside **`COOP_PROTO_VER = 2`** and interoperate cleanly with older v2 trainers and unmodified v2 servers:

1. **New bits in `ActionState::flags: u32`** (`crates/gottwoapples-coop-proto/src/lib.rs:1250`, older builds ignore unknown bits by documented contract):
   ```rust
   pub const JUMPING: u32     = 1 << 7;  // native PED::IS_PED_JUMPING
   pub const CLIMBING: u32    = 1 << 8;  // native PED::IS_PED_CLIMBING
   pub const VAULTING: u32    = 1 << 9;  // native PED::IS_PED_VAULTING
   pub const FALLING: u32     = 1 << 10; // native PED::IS_PED_FALLING
   pub const SPRINTING: u32   = 1 << 11; // native TASK::IS_PED_SPRINTING
   pub const RELOADING: u32   = 1 << 12; // native PED::IS_PED_RELOADING
   pub const AIM_HIT: u32     = 1 << 13; // aim_at came from a live camera raycast hit
   ```
2. **New TLV Extension Record `ext::TAG_ACTION_EXTRA: u8 = 8`** (instead of appending after `ActionState::wanted`, which is optional and omitted when `None` at `lib.rs:1333`!):
   - **Why a TLV tag is safe everywhere:**
     - Older v2 clients automatically skip unknown TLV tags (`ext::find` in `lib.rs:1112`).
     - Unmodified v2 servers **already pass all non-`TAG_TRAFFIC` TLVs verbatim** in `PLAYER_UPDATE` (`server/src/lib.rs:547`) and merge them into the next snapshot (`server/src/lib.rs:548`).
     - Updated v2 servers simply add `ext::TAG_ACTION_EXTRA` to `keep_only` (`server/src/lib.rs:1248`).
   - **Wire layout (19 bytes, little-endian, extensible at end via `have`):**
     ```rust
     pub struct ActionExtra {
         pub have: u8,              // bit 0 = CLIMB fields valid
         pub climbs: u8,            // wrapping counter on IS_PED_CLIMBING || IS_PED_VAULTING edge
         pub climb_kind: u8,        // 0 = none, 1 = vault, 2 = climb
         pub climb_pos: [f32; 3],   // world XYZ at climb/vault start
         pub climb_heading_deg: f32,// heading facing obstacle at climb/vault start
     }
     ```
     Send whenever `climbs != 0` (or for 2 s after each climb event; at 19 bytes × 30 Hz = 570 B/s it is tiny).
3. **Phase 5 Optional PvP Packet (`PKT_PLAYER_HIT: u8 = 17`):**
   - Gated by `caps::PVP_HITS: u8 = 1 << 2` in `HELLO`/`WELCOME` (identical pattern to `caps::LIFE_EVENTS` / `PKT_LIFE = 16`).
   - Payload: `{ seq: u16, target_id: u16, weapon_hash: u32, damage: u16, bone: u16 }` (12 bytes; server stamps `attacker_id: u16` and forwards only to `target_id` within stream radius, rate-limited to 30/s).

---

### 5.3 Per-Frame Sequence in `src/hook.rs`

#### Sender Side (`step_coop_main_tick` + `coop_local_actions_and_looks`)
1. Read `pos`, `fwd`, `up` via `read_entity_basis_and_pos(ped, rvas)`.
2. **Velocity (Phase 1):** Read `vel` via `read_entity_velocity_native(base, rvas, ped)` (`0x02084AF0`); fall back to raw finite-diff only if unavailable.
3. **Weapon (Phase 2):** Read `weapon_hash`; normalize `rvas.weapon_unarmed_human` (`0x5595784F`) → `0`.
4. **Native movement flags (Phase 4):** Query `ped_is_jumping` (`0x04BE7660`), `ped_is_climbing` (`0x02144F70`), `ped_is_vaulting` (`0x00FC4250`), `ped_is_falling` (`0x02144E40`), `read_ped_in_air_flag`, `ped_is_sprinting` (`0x020F4420`). Set `act::*` bits; on rising edge of jump → increment `a.jumps`; on rising edge of climb/vault → increment `extra.climbs`, snapshot `climb_pos` & `climb_heading_deg`.
5. **Aiming & raycast (Phase 2):** Determine `aiming` via `is_player_aiming_live` with 12-frame release grace; while aiming (every 3 frames) or on a shot frame (immediately), cast `worldprobe_raycast_camera` from `cam_pos + cam_fwd * 0.5` out to `120 m` (fallback `cam_pos + cam_fwd * 120.0`), writing `a.aim_at` and `act::AIM_HIT`.
6. **Shots (Phase 3):** Poll `GET_PED_AMMO_BY_TYPE(&h, ammo_type)` (`0x05E8BEC0`) for ammo decrement (fallback: `detect_weapon_shot_rising_edge` + `IS_PED_SHOOTING` rising edge); add `delta` (`1..=4`) to `a.shots`, refresh `a.aim_at` immediately.
7. Pack `PlayerState`, `TAG_ACTIONS`, `TAG_PED_STATUS`, and `TAG_ACTION_EXTRA` (when `climbs != 0`) into `coop::update_local`.

#### Receiver Side (per remote peer in `step_coop_main_tick`)
1. **Life & vehicle seat** (`apply_coop_peer_life` / vehicle seating) — unchanged.
2. **Weapon FIRST (Phase 2 — moved ABOVE actions!):** Normalize `0x5595784F` → `0`. If `st.weapon != want_weapon` and `due(st.weapon_try, 0.25)`: equip via `arm_ped_with_weapon` (or `sync_ped_default_unarmed_weapon` if `0`), set `_SET_PED_INFINITE_AMMO_CLIP(&h, 1)` once armed, and only update `st.weapon = want_weapon` on success!
3. **Actions & Combat State (`apply_coop_peer_actions`):**
   - **Ragdoll / Melee / Emote:** unchanged (ragdoll/melee sets `mode = HoldAirOrRagdoll`, emote sets `mode = Emote`).
   - **Climb / Vault (Phase 4):** On `extra.climbs` change → if `dist <= 2.5 m`, align with `_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET(..., 0, 0, 0.0)` (`0x01B74350`) and call `TASK_CLIMB(&h)` (`0x044EB1D0`); enter `AirMode::Climb`.
   - **Jump (Phase 4):** On `a.jumps` change (if not climbing) → if `dist <= 2.5 m` and not airborne, call `TASK_JUMP(&h)` (`0x044E3330`); enter `AirMode::Jump`.
   - **Airborne monitor:** While in `AirMode`, check `IS_PED_JUMPING | IS_PED_CLIMBING | IS_PED_VAULTING | IN_AIR` on copy. If engaged, skip go-straight & run XY-only convergence; if failed to engage after 12 frames while remote is still airborne/climbing, run smooth XYZ `SET_ENTITY_COORDS_NO_OFFSET` until remote lands; on landing, exit `AirMode` and `st.loco.forget()`.
   - **Bullets (Phase 3):** Compute `delta = a.shots.wrapping_sub(st.last_shots)` (ignore if `0`, `> 8`, or stale `> 1 s`; cap at `4`/frame). Compute muzzle `start` (`GET_CURRENT_PED_WEAPON_ENTITY_INDEX` `0x0213CE40` + `0.35 * dir`, fallback `here + 0.45*up + 0.80*dir`). Call `SHOOT_SINGLE_BULLET_BETWEEN_COORDS(&start, &end, 0, 1, weapon_hash, &copy_h, 1, -1.0, 0)` (`0x03EB4010`) for each shot; extend `st.fire_aim_until = now + 350 ms`.
   - **Aiming (Phase 2):** `want_aim = armed && !air_mode && !ragdoll && (aiming_with_grace || now < st.fire_aim_until)`.
     - If `want_aim`: call `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD(&h, &go, &aim_at, blend, 0.5, 0, 0x10, 0, &ZERO_HANDLE)` (`0x044E65E0`) on change / every `>= 6` frames / when `GET_SCRIPT_TASK_STATUS(&h, 0x54) >= 3`; update live speed via `_UPDATE_PED_TASK_TRAVEL_SPEED` (`0x044D2180`, `mode=3`).
     - If `!want_aim && st.was_aiming`: call `_CLEAR_PED_TASKS_ADVANCED(&h, 0, 1, 0, 0)` (`0x044F74C0`), `st.loco.forget()`.
4. **On-Foot Locomotion (`walk_coop_peer`, Phase 1):**
   - If `want_aim`: skip `TASK_GO_STRAIGHT_TO_COORD` & turns; run hard snap (`> snap_m`) OR bounded `SET_ENTITY_COORDS_NO_OFFSET` soft convergence.
   - If `AirMode` active: run XY-only convergence (or XYZ fallback if task failed after 12 frames).
   - Otherwise (normal walking/running/sprinting/standing):
     - Query `GET_SCRIPT_TASK_STATUS(&h, 0x4E)` if `st.loco.has_order()` — if `>= 3`, `st.loco.forget()` so interrupted tasks recover immediately!
     - Run updated `st.loco.plan(...)`:
       - On snap: teleport (prefer `SET_ENTITY_COORDS_NO_OFFSET` if `<= 20 m`, else `teleport_entity_native`), preserve horizontal vel if moving, **clear `last_task`**, and **immediately issue moving `Go` in the same frame**!
       - On moving `Go`: pass `horizon = max(2.0 * v, 8.0)` and **`final_heading = 40000.0`**.
       - Every moving frame: update speed via **`TASK::_UPDATE_PED_TASK_TRAVEL_SPEED(ped, &ScriptTravelSpeed { value: target_mps, mode: 3, gait: 5 })`** (`0x044D2180`), apply `set_ped_loco_move_rate` (`1.0..1.12x` only if sprinting & `along > 1.2 m`), AND apply bounded `SET_ENTITY_COORDS_NO_OFFSET(..., 0, 0, 0, 0.0)` soft convergence!
       - On standing: stop cleanly (`0.0 m/s`), run 3-step heading escalation (`SET_PED_DESIRED_HEADING` → `TASK_ACHIEVE_HEADING` → `SET_ENTITY_HEADING` at 4 rad/s).

---

### 5.4 New `rvas.json` Keys (All Statically Verified in `game_scarlett_master.exe` 1.0.2.1)

Full machine-readable spec in [`rvas-proposed.json`](rvas-proposed.json). Verification method for every entry: `.pdata` function start + native handler hash (`movabs rcx, <hash>`) + exact register/stack argument trace on `game_scarlett_master.exe` 1.0.2.1.

| Phase | Proposed `rvas.json` Key | Impl RVA | Handler RVA | Native Name | Verification File |
|---|---|---|---|---|---|
| 1 | `update_ped_task_travel_speed` | `0x044D2180` | `0x044CBD10` | `TASK::_UPDATE_PED_TASK_TRAVEL_SPEED` | `1-locomotion.txt:1040-1227` |
| 1 | `ped_speed_to_mbr_inner` | `0x051F7CD0` | *(internal)* | `CTravelSpeed::SpeedToMBR` | `6-deep.txt:552-813` |
| 1 | `set_entity_coords_no_offset_h` | `0x05872C60` | `0x03C136D0` | `ENTITY::SET_ENTITY_COORDS_NO_OFFSET` | `1-locomotion.txt:1777-1985`, `6-deep.txt:1645-1847` |
| 1 | `set_ped_desired_heading` | `0x04BE1470` | `0x04BD89B0` | `PED::SET_PED_DESIRED_HEADING` | `1-locomotion.txt:1412-1592` |
| 1 | `set_entity_heading_h` | `0x03C27550` | `0x03C13B80` | `ENTITY::SET_ENTITY_HEADING` | `1-locomotion.txt:1594-1755` |
| 1 | `get_script_task_status_h` | `0x044F5070` | `0x044BF470` | `TASK::GET_SCRIPT_TASK_STATUS` | `1-locomotion.txt:2669-2756`, `6-deep.txt:1849-1853` |
| 1 | `clear_ped_tasks_advanced_h` | `0x044F74C0` | `0x044BD540` | `TASK::_CLEAR_PED_TASKS_ADVANCED` | `1-locomotion.txt:2537-2648` |
| 2 | `task_go_to_coord_while_aiming_h` | `0x044E65E0` | `0x044C5F80` | `TASK::TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` | `2-aiming.txt:1-130`, `6-deep.txt:1263-1358` |
| 2 | `set_ped_infinite_ammo_clip_h` | `0x04AA0800` | `0x04A90C30` | `WEAPON::_SET_PED_INFINITE_AMMO_CLIP` | `3-firing.txt:1911-1975` |
| 3 | `shoot_single_bullet_between_coords_h` | `0x03EB4010` | `0x03E844A0` | `MISC::SHOOT_SINGLE_BULLET_BETWEEN_COORDS` | `3-firing.txt:1-78`, `6-deep.txt:1360-1643` |
| 3 | `get_current_ped_weapon_entity_index` | `0x0213CE40` | `0x04A82850` | `WEAPON::GET_CURRENT_PED_WEAPON_ENTITY_INDEX` | `3-firing.txt:775-878` |
| 3 | `get_ped_ammo_by_type_h` | `0x05E8BEC0` | `0x04A84F50` | `WEAPON::GET_PED_AMMO_BY_TYPE` | `3-firing.txt:880-949` |
| 3 | `get_ped_ammo_type_from_weapon_h` | `0x05A8C8D0` | `0x04A84FB0` | `WEAPON::GET_PED_AMMO_TYPE_FROM_WEAPON` | `3-firing.txt:1003-1054` |
| 4 | `task_jump_h` | `0x044E3330` | `0x044C6EF0` | `TASK::TASK_JUMP` | `4-jumping.txt:443-690` |
| 4 | `task_climb_h` | `0x044EB1D0` | `0x044C4720` | `TASK::TASK_CLIMB` | `4-jumping.txt:692-939` |
| 4 | `set_entity_coords_heading_no_offset_h` | `0x01B74350` | `0x03C135B0` | `ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` | `1-locomotion.txt:1987-2071` |
| 4 | `ped_is_climbing` | `0x02144F70` | `0x04BCFF40` | `PED::IS_PED_CLIMBING` | `4-jumping.txt:53-111` |
| 4 | `ped_is_vaulting` | `0x00FC4250` | `0x04BD1CD0` | `PED::IS_PED_VAULTING` | `4-jumping.txt:113-170` |
| 4 | `ped_is_falling` | `0x02144E40` | `0x04BD0500` | `PED::IS_PED_FALLING` | `4-jumping.txt:172-219` |
| 5 | `apply_damage_to_ped` | `0x04BE15B0` | `0x04BD88B0` | `PED::APPLY_DAMAGE_TO_PED` | `3-firing.txt:1178-1444` |
| 5 | `make_ped_reload` | `0x04AA6150` | `0x04A8BDA0` | `WEAPON::MAKE_PED_RELOAD` | `3-firing.txt:1056-1124` |
| 5 | `is_ped_reloading_h` | `0x02144A40` | `0x04BD1550` | `PED::IS_PED_RELOADING` | `3-firing.txt:1126-1176` |

> **Existing `rvas.json` anomaly to clean up:** `ped_get_move_blend_ratio_for_speed = 0x04BE6210` (`rvas.json:1009`) must be retired from speed→blend (it is `MBR → m/s`). Also note `get_entity_player_is_free_aiming_at` in `rvas.json:728` lists `0x04516C90`, whereas handler `0x044FF1E0` actually calls `0x045188C0` (`2-aiming.txt:532-596`).

---

### 5.5 Proposed `[coop]` Tunables (`src/config.rs` / `src/coop/loco.rs`)

Keep all existing `loco_*` keys backward-compatible and add minimal, well-clamped knobs:

| Config Key (`[coop]`) | Default | Range | Purpose |
|---|---|---|---|
| `loco_horizon_s` | `2.0` | `0.8..=4.0` | Moving go-straight target horizon multiplier (`max(horizon_s * v, loco_horizon_min_m)`) |
| `loco_horizon_min_m` | `8.0` | `3.0..=16.0` | Minimum moving waypoint distance ahead (prevents arrival braking) |
| `loco_catchup` | `0.6` *(was `0.5`)* | `0.0..=1.5` | Along-track speed catch-up gain (`m/s` per `m`) |
| `loco_converge_gain` | `0.12` | `0.0..=0.35` | Soft per-frame `SET_ENTITY_COORDS_NO_OFFSET` gain (`0` disables soft convergence) |
| `loco_converge_base_m` | `0.04` | `0.0..=0.20` | Base max convergence step per 60 Hz frame (`m`) |
| `loco_sprint_rate_max` | `1.12` | `1.0..=1.30` | Max move-rate boost while sprinting & lagging `> 1.2 m` |
| `loco_turn_deg` | `12.0` *(was `25.0`)* | `5.0..=45.0` | Standing heading turn threshold |
| `coop_aim_sync` | `true` | `bool` | Enable `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` aiming sync |
| `coop_bullet_sync` | `true` | `bool` | Enable `SHOOT_SINGLE_BULLET_BETWEEN_COORDS` mirrored bullet travel |
| `coop_jump_sync` | `true` | `bool` | Enable native `TASK_JUMP` / `TASK_CLIMB` replay |
| `coop_pvp` | `false` | `bool` | Phase 5 opt-in player-vs-player damage routing |

*(Set `loco_game_blend` default to `false` for the old inverted native, or repurpose it to select `_UPDATE_PED_TASK_TRAVEL_SPEED` `mode=3` vs fallback `ped_speed_to_mbr_inner`.)*

---

### 5.6 Diagnostic Log Lines (Low-Noise, Actionable)

Extend the existing 5-second `Co-op: walk:` summary (`hook.rs:34184`) and add one-shot / rate-limited lines:
- **Startup (once):**
  `Co-op: walk: travel-speed mode=m/s (0x044d2180), horizon max(2.0*v, 8.0m), soft-converge 0.12 (0.04m/f), aim=on, bullets=on (dmg=0), jump/climb=on`
- **Every 5 s (`walk_log_tick`):**
  `Co-op: walk: players' copies: up to 1 copies, 0.7 orders/s (go 0.6, turn 0.1, aim 0.0), 0 snaps (far 0, stuck 0, jmp 0), err mean 0.24 m / max 0.85 m, converge max 0.03 m/f, speed 0.0-7.4 m/s (travel-speed)`
  *(Adding `err mean / max` makes it trivial to verify convergence in logs even when snaps drop to 0!)*
- **Rate-limited action telemetry (1 line per 5 s window when active, never per-bullet spam):**
  - `Co-op: actions: Andy aimed 4.2 s (raycast hit 88%), fired 14 bullets (0 dropped), jumped 2, climbed/vaulted 1 (0 fallbacks)`
- **Failure fallback (rate-limited 1/10 s):**
  - `Co-op: jump: Andy's copy jump/climb task did not engage in 12 frames, following position until landing`

---

### 5.7 In-Game Test Plan (2 Players, Xbox 1.0.2.1 under LarpCity)

Run each test in order after each phase lands; record the 5 s `Co-op: walk:` and `Co-op: actions:` log lines:

| # | Test Scenario | What to Do In-Game | Concrete Pass Criteria |
|---|---|---|---|
| **T1** | **Straight sprint (30 s)** | Friend sprints full speed (holding & tapping sprint) down a straight boulevard for 30 s while host runs alongside | **0 `too far` snaps** (down from 5–8 per 5 s!), `go` rate `<= 1.0 orders/s`, `err max < 1.5 m`, smooth sprint stride with no braking hiccups |
| **T2** | **Slalom, 90° cuts & hard stops** | Friend sprints, cuts sharp 90°/180° turns around corners, and stops dead repeatedly | Copy stops within **< 0.5 m and < 250 ms**, turns to match friend's heading within **`< 15°` in < 0.6 s**, no overshoot-and-double-back |
| **T3** | **Chaos / explosions nearby** | Blow up 3–4 traffic cars right next to the friend's copy while they walk | Copy never flees, ducks, or drops walk task (`SET_BLOCKING_OF_NON_TEMPORARY_EVENTS` + `GET_SCRIPT_TASK_STATUS` check) |
| **T4** | **Standing & strafing aim** | Friend equips pistol & rifle, aims standing, sweeps 180° left/right, aims up/down at streetlamp/car, then strafes in a circle while ADS, then releases ADS and sprints | Copy equips weapon before aiming, raises gun smoothly toward same target (no parallax miss at 5 m!), strafes smoothly while aiming, returns to full sprint within 1 frame of releasing ADS |
| **T5** | **Semi-auto, full-auto & hip-fire** | Friend fires 5 single pistol shots, a 20-round full-auto rifle burst into a wall/car, and 3 hip-fire shots | Every shot (1:1 count in `actions:` log) spawns a visible tracer + gunshot audio + bullet hole/sparks at the same impact point; muzzle origin is at the gun barrel; copy does not freeze locomotion |
| **T6** | **Traffic double-damage check** | (a) Follower shoots an owner traffic ped once with a pistol; (b) Owner shoots a traffic ped once. Check ped health & hit counts | Ped takes **exact single-bullet damage** (no double-hit on owner, no fake `PKT_TRAFFIC_HIT` echo from follower); zero `get_ped_health_comp missing` false warnings |
| **T7** | **Jump, fence vault & ledge climb** | Friend does standing jump, running jump, vaults a low fence/hood, climbs a chest-high wall, and steps off a ledge (fall) | Copy plays real jump, vault, and climb animations in sync at the same obstacle, resumes running immediately on landing (no 900 ms freeze); if blocked, smoothly falls back after 12 frames |
| **T8** | **Mixed-version compatibility** | Connect one updated trainer + one older v2 trainer to an unmodified v2 server | Both join cleanly; older client ignores new `act::*` bits & `TAG_ACTION_EXTRA` with zero decode errors or kicks |
