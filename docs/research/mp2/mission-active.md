# MP Mid-Mission Detection: Why `can_join` Misfired in Free Roam & New Signal Plan

- **Target build:** GTA VI Xbox Series `1.0.2.1` (`game_scarlett_master.exe`)
- **Affected code:** `mp/src/sync/mission_lock.rs`, `crates/gottwoapples-game/src/missions.rs`, `crates/gottwoapples-game/src/missions/backend.rs`
- **Evidence sources:**
  - Live session log `G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP\GotTwoApplesMP.log` (Gate 2 loop `17:10:46`–`17:11:54` and `2026-12-11 03:21:57.524`)
  - Static engine research: [`s3-missions-blips.md`](s3-missions-blips.md), [`../radio/NOTES.md`](../radio/NOTES.md), [`../leonida/leonida-natives.tsv`](../leonida/leonida-natives.tsv)
  - Existing codebase evidence: `src/hook.rs:28646-28674`, `crates/gottwoapples-game/src/missions.rs:653-684`, `crates/gottwoapples-game/src/missions/backend.rs:94-131,874-888`, `config/rvas.json:124,805,855`

---

## 1. Incident Summary

When hosting or joining GotTwoApples MP from plain single-player free roam, `mission_lock` reported an active mission:

- **Gate 2 (refusal ON):** every host attempt was immediately kicked back out (`GotTwoApplesMP.log`, lines 40–276):
  ```text
  17:10:46.907 | WARN  | [mission_lock] refusing MP session (mid-mission: Finish or quit your mission first.); leave_queued=true
  ```
- **After commit `75230f9` (refusal OFF by default):** the same free-roam misfire recurred on `2026-12-11 03:21:57.524` (`GotTwoApplesMP.log`, lines 26818–26820):
  ```text
  03:21:57.524 | WARN  | [mission_lock] mid-mission check says 'Finish or quit your mission first.' (unverified in game, not refusing); entering lock
  03:21:57.524 | INFO  | [mission_lock] entered: hidden=224 (tracked=224, skipped=4, already_hidden=3), activities_disabled=0 (saved_bits=0x00000090), autosave=0->0
  ```

Because refusal had to be switched off (`refuse_mid_mission = false`), players are currently not prevented from entering MP in the middle of an active story mission.

---

## 2. What the Old Check Actually Reads (`ERR_MISSION_ACTIVE` / `can_join`)

Trace from `MissionLockModule::perform_enter` (`mp/src/sync/mission_lock.rs`) down to `MissionLock::can_join` (`crates/gottwoapples-game/src/missions.rs:669-684`):

1. `LiveLockEngine::can_join` lazily constructs `MissionLock::new(title_base, rvas, live_lock_config())` (with `baseline_mission_hash: None`) and calls `MissionLock::can_join(gt)`.
2. `MissionLock::can_join` returns `Err(ERR_MISSION_ACTIVE)` (`"Finish or quit your mission first."`) if **either** of two independent checks fires:

| Term | Source in `LiveGameBackend` | RVA (`1.0.2.1`) | Condition that returns `Err(ERR_MISSION_ACTIVE)` |
|---|---|---|---|
| **Term A (`g_bOnMission`)** | `read_on_mission_flag()` (`veh_read::<u8>`) | `0x09E40E38` (`RVA_ON_MISSION_FLAG`, written by `MISC::SET_MISSION_FLAG` `0x03E95DE0`) | `!self.applied_mission_flag && byte != 0` |
| **Term B (`get_active_mission_hash`)** | `get_active_mission_hash(gt)` (`extern "system" fn() -> u32`) | `0x0289E1E0` (`config/rvas.json:805`) | `active_hash != 0 && self.baseline_mission_hash != Some(active_hash)` |

Both terms collapse into the single opaque string `ERR_MISSION_ACTIVE`, with no raw values logged.

---

## 3. Why the Old Check Misfires in Plain Free Roam (Disassembly-Proven)

Direct x64 disassembly of `game_scarlett_master.exe` (`1.0.2.1`) proves **exactly** why the old check misfires on every free-roam join:

### 3.1 `get_active_mission_hash()` (`0x0289E1E0`) Reads a Persisted Save-Slot Profile Stat, Not Live Mission State

Disassembling `0x0289E1E0` reveals it does **not** check whether a mission script is running at all:

```asm
0x0289e1eb: mov   edx, 0x702d5a0c   ; StatId base hash
0x0289e1f3: mov   r9d, 0xd609028b   ; StatId sub hash
0x0289e1fe: call  0x001807d0        ; StatId ctor
0x0289e203: call  0x010d5ce0        ; is_singleplayer()
0x0289e20a: mov   eax, 0x5b5eeffe   ; SP stat prefix (stat_prefix_sp_global)
0x0289e20f: mov   ecx, 0x994edfe1   ; MP stat prefix
0x0289e214: cmovne ecx, eax
0x0289e21d: call  0x012d0610        ; stat_id_is_valid   (rvas.json:763)
0x0289e22b: call  0x0332f740        ; stat_id_is_set     (rvas.json:764)
0x0289e239: call  0x00ca3610        ; stat_id_get_int    (rvas.json:765)
```

Its **only two callers** in the entire executable confirm its true role:
- **`0x0289E150` (`call@0x0289E15A`):** calls `0x0289E1E0()`, falls back to `0x0F5265EF` if zero, and passes the hash to `get_text_by_hash` (`0x010FBF80`, `rvas.json:575`) to build the **save-slot mission label string** (e.g. last-completed mission title stored in the save header).
- **`0x028BB580` (`call@0x028BB591`):** calls `0x0289E1E0()`, looks up its index in `g_mission_mgr` (`0x07BDBFF0`, metadata array `[+0x20]` / `u16` count `[+0x28]`), packs `(idx << 8) & 0x3FF00`, and reads two float progress stats (`0x08568710`, `0x08568700`) via `stat_id_get_float` (`0x00AFF980`) for **save-file metadata**.

Because this profile stat persists in the save file across free roam (which `src/hook.rs:28646-28649` had already run into in-game as *"a completed intro mission stat"*), **`0x0289E1E0` returns a non-zero hash in plain free roam**.

### 3.2 `LiveLockEngine` Never Captured a Baseline — and a Boot Baseline Would Still Be Unsound

1. `MissionLock` exposes `capture_mission_baseline(&mut self, gt)` (`crates/gottwoapples-game/src/missions.rs:657-661`) specifically to mirror `src/hook.rs:28657` (`BASELINE_SAVED_MISSION_STAT_HASH`), but nothing in `mp/` ever calls it. As a result, `self.baseline_mission_hash` is unconditionally `None`, so **every** non-zero return from `0x0289E1E0` fires `Err(ERR_MISSION_ACTIVE)` on every free-roam join.
2. **Even with a boot-time baseline, `0x0289E1E0` is fundamentally unsuitable as an MP pre-join guard:**
   - **Post-mission free roam false positive:** if the player boots in free roam (`baseline = H_intro`), plays and completes a story mission (`stat = H_next`), returns to free roam (`0x0289E1E0` keeps returning `H_next`), and then starts MP, `H_next != H_intro` misfires for the rest of the play session.
   - **Mid-mission load false negative:** if the player loads directly into a mid-mission checkpoint save (or if `LiveLockEngine` lazily initializes on first join), capturing the baseline at that moment whitelists the active mission hash.
   - **Zero observability:** OR-ing Term A and Term B into one error string prevented the log from showing whether `g_bOnMission` was `0` while `active_mission_hash` was non-zero.

---

## 4. The New Signal & Supporting Evidence

### 4.1 Primary New Signal: `g_bOnMission` (`0x09E40E38`) Isolated from `get_active_mission_hash()`

- **Address & writer:** `RVA 0x09E40E38` (`g_bOnMission`, `u8`), written directly by `MISC::SET_MISSION_FLAG(bool)` (`0x37A6A63FE57FA549`, handler `0x03E90DF0` -> `scrThread`-free impl `0x03E95DE0`: `cmp byte [0x09E40E38], cl; je ret; mov byte [0x09E40E38], cl; ret`).
- **Static binary evidence (direct disassembly of `game_scarlett_master.exe`):**
  - **10 RIP-relative xrefs** across the binary (`0x00B440CE`, `0x0162D878`, `0x01903371`, `0x01FBF733`, `0x029DF018`, `0x02A9C9FB`, `0x03A57FE4`, `0x03E95DE1`, `0x03E95DE9`, `0x051236C1`):
    - **Only writers:** `MISC::SET_MISSION_FLAG` (`0x03E95DE0`) and session teardown reset (`0x029DF018`).
    - **Runtime gameplay gates:** read directly by `0x03A57FD0` (immediate early branch on `g_bOnMission != 0` before touching `g_LocalPlayer` `0x0AB56E38`), `0x02A9C9EE` (player context check), `0x0162D876` (ped-pool context check), and `veh_has_radio_player` (`0x05123680`, `../radio/NOTES.md` §1.1 & §1.3, which disables emergency-vehicle radio type `3` whenever `[0x09E40E38] != 0`).
  - These engine consumers prove `0x09E40E38` is a **transient runtime gameplay flag** (`0` in normal free roam, `1` while a mission script has asserted `MISC::SET_MISSION_FLAG(true)`), **not** a persisted profile stat.
  - **No self-triggering:** `MissionLockConfig::use_set_mission_flag` defaults to `false`, and `detect_mission` runs before `enter()`.
  - **`scrThread`-free & zero-syscall:** read directly via Tier-2 VEH `veh_read::<u8>(title_base + rva)`.
- **Optional `rvas.json` override (`mission_flow_active_flag`):**
  - `mp/src/sync/mission_lock.rs` also probes the optional `rvas.json` key `"mission_flow_active_flag"` via `veh_read::<u8>`.
  - When absent (the default today), it degrades gracefully to `None` and `MissionCheckReport::evaluate_new_signal` uses `g_bOnMission` (`0x09E40E38`).
  - If in-game testing later shows that an ambient script can set `g_bOnMission = 1` or that a stricter mission-flow byte inside `*g_mission_mgr` (`0x07BDBFF0`) is needed, populating `"mission_flow_active_flag"` in `rvas.json` switches the new signal without recompiling.

### 4.2 Corroborating Diagnostics Logged on Every Session Start

On **every** session start (even when both old and new signals are `false`), `MissionLockModule::perform_enter` now emits a single immediately-flushed diagnostic line:

```text
[mission_lock] mission check: old=<bool> (err='<str|none>') new=<bool> (on_mission_flag=<u8|n/a>, flow_flag=<u8|n/a>, active_hash=0x<XXXXXXXX>, activity_bits=<0xXXXXXXXX|n/a>, player_act_flags=<0xXXXXXXXX|n/a>) refuse_mid_mission=<bool> -> <action>
```

| Field | Source RVA | Expected in Free Roam | Expected Mid Story Mission | Why We Log It |
|---|---|---|---|---|
| `old` | `MissionLock::can_join` | `true` (misfire from `active_hash != 0`) | `true` | Proves old check's misfire side-by-side with `new`. |
| `new` | `evaluate_new_signal(on_mission_flag, flow_flag)` | `false` | `true` | Drives refusal when `refuse_mid_mission` is enabled. |
| `on_mission_flag` | `0x09E40E38` (`g_bOnMission`) | `0` | `1` | Directly confirms whether `MISC::SET_MISSION_FLAG` is clean in free roam and set during story missions. |
| `flow_flag` | optional `mission_flow_active_flag` | `n/a` (key absent) | `n/a` (or `1` if configured) | Verifies graceful degradation today and override hook if added later. |
| `active_hash` | `0x0289E1E0` (`get_active_mission_hash`) | non-zero (sticky stat hash) | non-zero (active mission hash) | Captures the exact hash that caused the old check to misfire. |
| `activity_bits` | `0x07BD6178` (`g_ActivityTypeEnabledBits`) | `0x00000090` (bits 4 & 7, observed `03:21:57`) | likely changes (e.g. bits 4/7 cleared during mission lockouts) | Corroborates how `CScriptInstanceManager` toggles activity types during real missions vs free roam. |
| `player_act_flags` | `[0x0A94B7A8] + 0x178` (`PLAYER::_BLOCK_PLAYER_ACTIVITY_FLAGS`) | `0x00000000` (unverified) | possibly non-zero during missions | Corroborating signal with zero extra native calls. |

### 4.3 Note on `g_mission_mgr` (`0x07BDBFF0`) & Follow-Up Candidates

Disassembly of `0x02896F49`, `0x028BB59A`, `0x02B1C5D0`, and `0x05988526` confirms `g_mission_mgr` (`0x07BDBFF0`) is a **mission-catalog / lookup table singleton** (`+0x20` entries array, `+0x28` `u16` entry count, `+0x30`/`+0x38`/`+0x40` cleared by `0x02B1C5D0`), not an active-mission boolean.

If the in-game test plan (§7) ever shows `on_mission_flag == 1` in free roam or `on_mission_flag == 0` during a real story mission, the next static targets are:

1. **`g_ActivityTypeEnabledBits` (`0x07BD6178`):** compare the logged mid-mission bitmask against the free-roam `0x00000090` baseline.
2. **`g_ScriptStateMgr` (`0x0A9EC928`, `s3-missions-blips.md` §3.1C):** inspect mission/script flow state fields written alongside `0x028BBF90`.
3. **Active mission script thread detection (`g_scr_threads` `0x09DF7858`):** cross-reference non-persistent script thread hashes against the mission catalog once observed in-game.

---

## 5. Proposed `config/rvas.json` Keys (Not Edited Here)

`config/rvas.json` is intentionally untouched. `MissionRvas::from_table` and `MissionLockModule` already fall back safely when these keys are absent:

```json
{
  "globals": {
    "g_b_on_mission": "0x09e40e38",
    "g_activity_type_enabled_bits": "0x07bd6178"
  }
}
```

| Proposed Key | Verified `1.0.2.1` RVA | Behavior When Missing From `rvas.json` |
|---|---|---|
| `g_b_on_mission` | `0x09e40e38` | `MissionRvas::from_table` falls back to `RVA_ON_MISSION_FLAG` (`0x09E40E38`); if explicitly set to `"0x0"`, `read_on_mission_flag()` returns `None` and `new_signal` degrades to `false`. |
| `g_activity_type_enabled_bits` | `0x07bd6178` | `MissionRvas::from_table` falls back to `RVA_ACTIVITY_TYPE_ENABLED_BITS` (`0x07BD6178`) or `get_activity_type_enabled` (`0x004DA930`). |
| `mission_flow_active_flag` *(optional, future)* | *(TBD only if `g_b_on_mission` proves insufficient)* | `read_optional_flag_rva` returns `None` (`flow_flag=n/a`) and `evaluate_new_signal` falls back to `g_b_on_mission`. |

---

## 6. Configuration (`detect` / `refuse` Split)

- **`refuse_mid_mission` remains `false` (OFF) by default** until the in-game test plan confirms `new=false` in free roam and `new=true` during a real story mission.
- **Refusal is driven exclusively by `new_signal`:** even when `refuse_mid_mission` is turned ON, an `old=true, new=false` free-roam misfire does **not** refuse the session.
- **How to enable refusal for testing (precedence order):**
  1. **`mp.ini` `[mission_lock]` section** (parsed directly by `mission_lock.rs` on every session start):
     ```ini
     [mission_lock]
     refuse_mid_mission = true
     ```
     > **Note on `mp/src/config.rs`:** `MpConfig::to_ini_string()` (`mp/src/config.rs:277-309`) currently rewrites only `[mp]` and `[server]` when the user saves settings in the in-game MP menu, which would drop a manually added `[mission_lock]` section. Until `config.rs` preserves or adds a `refuse_mid_mission` field (proposed line under `[mp]` or `[mission_lock]`: `refuse_mid_mission = false`), use the environment variable below if you change menu settings during the same run.
  2. **Environment variable fallback** (used whenever `[mission_lock] refuse_mid_mission` is not present in `mp.ini`):
     ```powershell
     $env:GOTTWOAPPLES_MP_REFUSE_MID_MISSION = "1"
     ```
     Accepts `1`/`true`/`yes`/`on` and `0`/`false`/`no`/`off`.

---

## 7. In-Game Verification Plan

Run these four checks in order and inspect `G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP\GotTwoApplesMP.log` for `[mission_lock] mission check:` lines:

| Step | Game State | Config | Expected Log & Behavior |
|---|---|---|---|
| **M1 — Plain free roam (observe)** | Load SP save in plain free roam (not in a mission). Host or join MP. | Default (`refuse_mid_mission` unset / `false`) | Logs `[mission_lock] mission check: old=true (err='Finish or quit your mission first.') new=false (on_mission_flag=0, flow_flag=n/a, active_hash=0x<non-zero>, activity_bits=0x00000090, ...) refuse_mid_mission=false -> enter (old-only)`. Session enters lock normally. Confirms `active_hash != 0` was the misfire and `on_mission_flag == 0` in free roam. |
| **M2 — Active story mission (observe)** | Leave MP. Walk into a story mission marker and wait until mission objective/HUD is active. Host or join MP. | Default (`refuse_mid_mission` unset / `false`) | Logs `old=true ... new=true (on_mission_flag=1, flow_flag=n/a, active_hash=0x..., activity_bits=0x..., ...) refuse_mid_mission=false -> enter (refuse off)`. Leave MP immediately after capturing the log line. Record `on_mission_flag`, `active_hash`, `activity_bits`, and `player_act_flags`. |
| **M3 — Post-mission free roam (observe)** | Complete or quit the story mission and return to free roam. Host or join MP. | Default (`refuse_mid_mission` unset / `false`) | Logs `new=false (on_mission_flag=0, ..., activity_bits=0x00000090, ...)` even if `active_hash` changed to the newly finished mission hash. |
| **M4 — Opt-in refusal live check** | Set `[mission_lock] refuse_mid_mission = true` in `mp.ini` (or `$env:GOTTWOAPPLES_MP_REFUSE_MID_MISSION = "1"`). Join MP once in **free roam**, then once **mid-mission**. | `refuse_mid_mission = true` | **Free roam:** logs `new=false ... refuse_mid_mission=true -> enter (old-only)` and enters MP cleanly (no kick!). **Mid-mission:** logs `new=true ... refuse_mid_mission=true -> refuse`, queues clean Leave, shows HUD notice `"Finish or quit your mission before joining MP"`, and does NOT enter `MissionLock`. |

### Decision Rule After M1–M4

- **If M1–M4 all match expectations:** flip `refuse_mid_mission` default to `true` (and optionally add `g_b_on_mission` to `config/rvas.json` and `refuse_mid_mission` to `mp/src/config.rs`).
- **If M1 shows `on_mission_flag=1` in free roam, or M2 shows `on_mission_flag=0` mid-mission:** inspect the logged `activity_bits` and `player_act_flags` delta between M1 and M2, and check `g_ScriptStateMgr` (`0x0A9EC928`) to locate a dedicated `mission_flow_active_flag` RVA (which plugs straight into the existing `RVA_KEY_MISSION_FLOW_ACTIVE_FLAG` hook without code changes).
