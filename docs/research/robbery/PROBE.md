# In-Game Research Probe Guide (FT1 Population Census & Phase R0 Store Robbery)

This debug probe lets you capture the in-game data needed for **FT1** (`docs/plans/sync/00-FOUNDATION.md`) and **Phase R0** (`docs/plans/sync/ROBBERY-SYNC.md`) while playing normally. Everything is **off by default** and has zero cost unless enabled.

## 1. Enable the probe

Edit `mods\GotTwoApplesMP\mp.ini` and set `research_probe = true` under `[debug]`:

```ini
[debug]
research_probe = true
census_key = PageUp            ; 0x21 — FT1 population census (100 m)
robbery_probe_key = PageDown   ; 0x22 — R0 robbery probe start/stop (100 ms change-only)
store_marker_key = Num7        ; 0x67 — R0.8 append store counter to stores-marked.json
mission_lock_toggle_key = Num9 ; 0x69 — R0.6 live-toggle suppress_ambient_events
```

- All four keys are configurable (use key names like `PageUp`, `PageDown`, `Num0`–`Num9`, `Num+`, `Num-`, `F1`–`F12`, or hex virtual-key codes like `0x21`).
- The defaults avoid LarpCity (`F5`, `F7`–`F10`), MP/pose debug keys (`F11`, `Insert`, `Home`, `Delete`, `End`), and Trainer numpad arrows (`Num2`/`4`/`5`/`6`/`8`/`0`).
- Make sure **NumLock is ON** if using the default `Num7` / `Num9` keys.
- Launch the game normally and check `mods\GotTwoApplesMP\GotTwoApplesMP.log` for `[PROBE] Research probe ENABLED`.

---

## 2. What to run in game

### Test A — Population-Type Census (FT1)
Goal: settle which population types are ambient vs script/permanent (`Empty World` vs `sixm`).

1. Stay in **single player** (do not join an MP session yet).
2. Stand on a **busy street** with moving traffic, parked cars, and pedestrians around you, and press **`PageUp`**.
3. If you see a **police car or cop on foot**, stand nearby and press **`PageUp`** again.
4. Walk **inside a robbable store** near the clerk and press **`PageUp`** once more.

Each press writes a `[PROBE][FT1]` block listing every ped and vehicle within 100 m (population type internal + script, mission flag, model hash, distance, in-vehicle/scenario for peds, driver/speed/class/parked for vehicles).

### Test B — Single-Player Store Hold-Up (R0.1–R0.5)
Goal: capture how a store robbery starts, which script runs it, how the clerk reacts, how cash is paid, and when the wanted level + cops arrive.

1. Stand just **outside** a robbable store in single player.
2. Press **`PageDown`** to **start** the robbery probe (`[PROBE][R0] Robbery probe STARTED`).
3. Walk inside, approach the clerk, and **rob the store normally** (trigger the prompt or aim at the clerk, wait for hands up / till / cash payout, pick up or receive the cash, trigger the alarm / wanted stars, wait ~10 seconds for cops to dispatch, then walk back outside).
4. Press **`PageDown`** to **stop** the probe (`[PROBE][R0] Robbery probe STOPPED`).

### Test C — Multiplayer Session + Mission-Lock Toggle (R0.6)
Goal: test whether MP's `suppress_ambient_events` blocks store robberies.

1. In `mp.ini` (or via the `F11` MP Settings menu), set **`empty_world = false`** so ambient clerks and cops are not removed during the test.
2. Open the MP menu (`F11`) and **Host** a session (or join a test server). Confirm `[mission_lock]` entered in the log (by default `suppress_ambient_events = true`, `block_activity_types = 0`).
3. Go to a different (unrobbed) store.
4. Press **`PageDown`** to start the robbery probe.
5. **With `suppress_ambient_events` ON (default):** walk in and try to start a hold-up. Wait ~5 seconds to see whether prompts / clerk reaction work or are blocked.
6. Press **`Num9`** to flip `suppress_ambient_events` **OFF** (logged as `[PROBE][R0.6] Toggled suppress_ambient_events: true -> false`).
7. Walk out and back in if needed, then try robbing the store again.
8. Press **`PageDown`** to stop the robbery probe. (Optionally press **`Num9`** again to test flipping it back ON.)

### Test D — Mark Robbable Stores (R0.8)
Goal: build `config/stores.json`.

1. At each robbable store you visit (in SP or MP), stand **at the store counter facing the clerk** and press **`Num7`**.
2. Each press appends one JSON entry `{interior, pos, heading, nearest_ped_model, nearest_ped_pos}` to `mods\GotTwoApplesMP\stores-marked.json` and logs `[PROBE][STORE] Marked store #N`.
3. Repeat for as many stores as you visit (even 3–5 stores is a great start).

---

## 3. What to send back

When done, close the game (or leave the session) and send back these two files from your game folder:

1. **`mods\GotTwoApplesMP\GotTwoApplesMP.log`** (contains all `[PROBE][FT1]`, `[PROBE][R0]`, `[PROBE][R0.6]`, and `[PROBE][STORE]` lines)
2. **`mods\GotTwoApplesMP\stores-marked.json`** (all marked store counters)

After testing, set `research_probe = false` in `mp.ini` (and restore `empty_world = true` if desired) to return to zero overhead.
