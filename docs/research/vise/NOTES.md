# What VISE (`letilav0/VISE`) Gives GotTwoApples Co-Op

> **Scope & Provenance:** Read-only code audit of [`letilav0/VISE`](https://github.com/letilav0/VISE) (MIT License) at commit **`dc80dbc27895aa6ebf8474f8ab39a1b61eb9cf03`** (`2026-12-09 17:08:20 +0330`, PR #94 `virtual-pad-merge`) against GotTwoApples (`menyoo-dx12-src`) and GTA VI Xbox Series `1.0.2.1` (`game_scarlett_master.exe`, PE64 `ImageBase = 0x140000000`, `SizeOfImage = 0x0B06D000`, `TimeDateStamp = 0x6AF783D4`). No VISE binaries were executed; no VISE source tree was copied into this repo; every address claim below states whether it was verified directly against `game_scarlett_master.exe` (via PE `.pdata` + Capstone disassembly / byte-pattern match) or `config/rvas.json`.

---

## Plain-Words Verdict

**VISE gives GotTwoApples co-op two immediate, high-impact wins, two small polish wins, and a clear "do not copy" answer on the rest:**

1. **Biggest win — replace `spawn_cheat_vehicle` with VISE's `scarlett::submit_vehicle_create` (`0x04ABE250`, verified in `exe`).** Disassembly of `0x04ABE250` → `0x04AB8920` → `0x007920B0` proves it is completely `scrThread`-free, spawns vehicles directly at any `(pos, heading, rotation)` with up to 9 inline mods, **never touches `cheat_vehicle_handle` (`0x06A93230`)**, supports concurrent async spawns + a custom completion callback, and **natively writes `POPTYPE_MISSION` (`params+0x638 = 7`, `params+0x644 = 6`) from birth** — solving both pop-type-5 game culling (`popin/NOTES.md` §2 M2) and the 1-at-a-time `COOP_VEH_INFLIGHT` 10 s freeze (`popin/NOTES.md` §2 M5) at the engine boundary.
2. **Second biggest win — VISE's 100%-disassembly-verified 6,829-native catalog exposed real misidentifications in our `config/rvas.json`, including an active co-op bug.** Diffing all 6,829 VISE handlers (`0` embedded-hash mismatches in `exe`) against `config/rvas.json` caught **`fn_clear_ped_tasks` (`0x044F7690`, called 29× in `src/hook.rs`, including `spawn_coop_peer_ped` and `clear_ped_tasks_now`)** pointing to `TASK::_CLEAR_PED_MOVE_TARGET` instead of real `TASK::CLEAR_PED_TASKS` (`0x044F7490`) / `TASK::CLEAR_PED_TASKS_IMMEDIATELY` (`0x01C97670`), plus ~35 older trainer-wave misnamed keys (`set_ped_rel_group_hash`, `set_ped_can_ragdoll`, `get_blip_*` = `INTERIOR::*`, `start_script_fire_*` = `STREAMING::_ADD_PREFETCH_FRUSTUM*`, `wep_set_*` = fishing rod natives, etc.). Meanwhile, all 440 resolved rows in `leonida-natives.tsv` and all 23 rows in `natives-motion.json` still match VISE `dc80dbc` 1:1 on hash/name/handler-RVA, though 35 `leonida-natives.tsv` entries carry useful VISE ABI warnings.
3. **Small co-op polish wins worth taking:**
   - **Per-player blip colors (`0x029E9CB0`, verified in `exe`):** Keep our `ScriptResourceBlip` path (it is **safer and more capable** than VISE's `scrThread`-bound `GameUI.blip`), and add `0x029E9CB0(handle, res.words[7], 1, color_hash)` — the `scrThread`-free inner of `MAP::_BLIP_OVERRIDE_COLOUR` — to color-code each friend's minimap dot.
   - **Optional game-native join/leave/kill toasts (`0x01390610` + `0x05A7A070`, verified in `exe`):** Disassembly reveals our existing `ui_game_feed_post` (`0x05A79F60` → `0x05A7A070`) is *already* the game's own Type-11 toast wrapper over the exact `hud.ctor_type11` (`0x05A7A130`) + `hud.set_string` (`0x00C1B970`) + `hud.post` (`0x01CA1CD0`) pipeline that VISE's `game_ui.cpp` reconstructs manually. Calling `0x05A7A070(hud_mgr, seconds, text)` gives native feed toasts with 2 RVAs and zero `scrThread` TLS — whereas VISE's `game_ui.cpp` itself warns *"not run in game"* (and has `enable_picture_path = false` + an RVA typo on `radio_object_global_rva`).
4. **Do NOT adopt for co-op:**
   - **Keep our `spawn_coop_peer_ped` (`0x03B6A750`)** over VISE's `scarlett::submit_ped_create_task` (ours is synchronous, zero-TLS, already sets `pop = 7` + mission owner `6`; theirs requires an active `scrThread` with `kPedTaskTypeHash` and GC strong-handle pinning).
   - **Keep our DX12 Server Info HUD pill (`docs/research/hud/NOTES.md`)** — GTA VI has no persistent non-blocking corner status widget.
   - **Do NOT use Fast Run physics hooks (`fast_run_hooks.hpp`) for normal co-op catch-up** — `loco2/NOTES.md` Phase 1 solves sprint lag with zero inline code hooks. (Only worth porting for GotTwoApples's own Fast Run cheat, or much later if friends want `2x..5x` Fast Run synced in co-op.)
   - **Skip VISE's `xinput1_4.dll` proxy / `vise-mnk.asi`** — Larp already has native 1:1 MnK and `LARP_TRAINER=1` shared-page button holding (`src/larp_hold.rs`).
   - **Zero multiplayer/netcode in VISE** — VISE is offline SP only, and its `NETWORK::` audit confirms 44/102 `NETWORK::` natives are dead NOOPs/constants in `1.0.2.1`, validating our custom `gottwoapples-server` architecture.
   - **Native ABI alignment audit:** Good news — we have **0 active 16-byte alignment crashes** in `src/hook.rs` today (all vector/handle structs already use `#[repr(C, align(16))]`), though 3 call sites should tighten `*const [f32; 4]` to `*const trainer::Vec4A`.

---

## Ranked Recommendations

| Rank | Recommendation | Co-Op / Trainer Value | Effort | Target Files |
|---:|---|---|---|---|
| **1** | **Adopt `0x04ABE250` (`scarlett::submit_vehicle_create`) for co-op & traffic vehicle spawns** | Eliminates pop-type-5 vehicle culling natively (`POPTYPE_MISSION = 7`, owner `6`), removes `cheat_vehicle_handle` clobbering, spawns at exact `(pos, heading, mods)`, enables concurrent async spawns (fixes `COOP_VEH_INFLIGHT` 10 s freeze) | **Medium (1–2 days)** | `src/hook.rs`, `src/trainer.rs`, `config/rvas.json`, `config/rvas.example.json` |
| **2** | **Fix misidentified `config/rvas.json` keys uncovered by VISE catalog diff** (start with `clear_ped_tasks` `0x044F7690` → `0x044F7490` / `clear_ped_tasks_advanced_h`, `set_ped_rel_group_hash`, `set_ped_can_ragdoll`, `get_entity_player_is_free_aiming_at` swap) | Fixes real silent no-ops/wrong-native bugs across `spawn_coop_peer_ped` (29 `fn_clear_ped_tasks` sites!), bodyguards, and trainer toggles | **Low–Med (0.5–1 day)** | `config/rvas.json`, `config/rvas.example.json`, `src/hook.rs` |
| **3** | **Add `scrThread`-free per-player blip colors via `0x029E9CB0`** (`_BLIP_OVERRIDE_COLOUR` inner) | Color-codes each co-op player's minimap blip while keeping our safer `ScriptResourceBlip` + literal UTF-8 name pipeline | **Low (2–3 hours)** | `src/hook.rs`, `src/coop/blips.rs`, `src/trainer.rs`, `config/rvas.json` |
| **4** | **Optional native GTA VI Type-11 feed toasts for co-op join/leave/kills via `0x01390610` + `0x05A7A070`** | Game-native bottom-left feed toasts without 15-RVA manual record building or `scrThread` TLS; keep DX12 toasts as fallback/menu-open UI | **Low (3–4 hours)** | `src/hook.rs`, `src/coop.rs`, `src/config.rs`, `config/rvas.json` |
| **5** | **Guard `DOES_ENTITY_EXIST` all-ones GUID lanes + tighten 3 `*const [f32; 4]` FFI signatures to `*const trainer::Vec4A`** | Prevents rare half-built pool-slot crash (`0x00437490`) and makes 16-byte vector alignment compile-time enforced | **Low (1–2 hours)** | `src/hook.rs` |
| **6** | **Adopt `PedLockComponent` direct unlock (`0x051CCAF0` + `0x019D0A70`) & `LookFillItem` (`0x02772770`) reference** | Eliminates script-thread-mismatched freeze/collision lockups (noclip/freecam) and informs single-frame flash-free co-op wardrobe dressing | **Low–Med (0.5–1 day)** | `src/hook.rs`, `config/rvas.json` |
| **7** | **Annotate `leonida-natives.tsv` with VISE's 35 ABI flags** | Prevents future 64-bit hash truncation, 16-byte `DELETE_PED` stack corruption, and unread-slot bugs when porting more natives | **Low (done)** | `docs/research/vise/leonida-natives-refresh-proposal.tsv` |
| **8** | **Optional trainer upgrade: Engine-native Fast Run hooks (`fast_run_hooks.hpp`, credit `@ApolloVulpez`)** | Smooth `1.01x..5.0x` local Fast Run with full native collision; NOT needed for normal co-op catch-up (`loco2` Phase 1 handles that hook-free) | **Medium (1–2 days)** | `src/hook.rs` (new module), `src/trainer.rs` |

---

## 1. Native Catalog Audit & Refresh Proposal

### 1.1 Verification of VISE's `profiles/natives.1.0.2.1.json`

Verified directly against `game_scarlett_master.exe`:
- **Total entries in VISE (`dc80dbc`):** **6,829** native handlers across 58 namespaces, backed by **1,051** binary-audited ABI/behavior patches in `docs/ragetools-pr-patches.json`.
- **Embedded 64-bit hash check against `exe`:** **6,829 / 6,829 matched (`0` mismatches)**; resolved to **6,711** unique non-boilerplate implementation RVAs (excluding native lock `0x00004B40`, unlock `0x04D9DAB0`, and `HandleToPed` `0x0526E340`).
- **Issue #80 `IS_THIS_MODEL_A_CAR` / `HELI` / `JETSKI` swap verified in `exe`:**
  - `VEHICLE::IS_THIS_MODEL_A_CAR`: hash `0x53852E42645E00E9`, handler `0x04A89840` → impl `0x0213BDB0` (`[CVehicleModelInfo+0x1DC] == 0`) — *verified in `exe`*.
  - `VEHICLE::IS_THIS_MODEL_A_HELI`: hash `0x6241EB3F464A92E9`, handler `0x04A898A0` → impl `0x0213BD70` (`[+0x1DC] == 5`) — *verified in `exe`*.
  - `VEHICLE::_IS_THIS_MODEL_A_JETSKI`: hash `0xB9874E62FB539C94`, handler `0x04A89900` → impl `0x0213BD20` (`[+0x1DC] in 9..11`) — *verified in `exe`*.
  - None of those three are in our `config/rvas.json` or `leonida-natives.tsv` (we read `model_info_veh_type = 0x1dc` directly).

### 1.2 Diff Against Our `config/rvas.json` (Critical Findings!)

Out of **557** keys in `config/rvas.json` (`functions`), **0** are raw native handlers, **180** match verified native implementation RVAs in `exe`, and **377** are engine-internal helpers.

**Good news:** Every recently added co-op locomotion, car-input, traffic-density, police, and blip impl key (`task_go_straight_to_coord_h`, `update_ped_task_travel_speed`, `set_entity_coords_no_offset_h`, `get_entity_speed_vector`, `veh_set_ci_*`, `set_blip_*`, `ped_is_jumping`, `ped_is_sprinting`, `set_blocking_of_non_temporary_events_h`, `set_ped_keep_task`, etc.) matches VISE **100%**.

**Bad news — High-priority misidentifications found in `config/rvas.json` (all verified in `exe`):**

| Our `config/rvas.json` Key | Our RVA | Actual Verified Native (Handler in `exe`) | Active Calls in `src/` | Impact / Correct `1.0.2.1` Impl |
|---|---|---|---|---|
| **`clear_ped_tasks`** | `0x044F7690` | **`TASK::_CLEAR_PED_MOVE_TARGET`** (`0x044BD400`) | **`hook.rs` ×29** (incl. `spawn_coop_peer_ped:32619`, `clear_ped_tasks_now:4360`) | **Co-op & trainer bug!** Only clears move target, not active tasks. Real `TASK::CLEAR_PED_TASKS` (`0x044BD630`) → **`0x044F7490`** (`*const ScriptHandle` → calls `0x044F74C0` `clear_ped_tasks_advanced_h` which we already have!). |
| **`clear_ped_tasks_immediately`** | `0x044F75D0` | **`TASK::CLEAR_PED_SECONDARY_TASK`** (`0x044BD4D0`) | *(unused outside `trainer.rs`)* | Real `TASK::CLEAR_PED_TASKS_IMMEDIATELY` (`0x044BD5C0`) → **`0x01C97670`** (`*const ScriptHandle, bool, bool`). |
| **`clear_ped_secondary_task`** | `0x044F7620` | **`TASK::_CLEAR_PED_REACTION_TASK`** (`0x044BD470`) | `hook.rs` ×6 (`clear_ped_secondary_task_now:4367`) | Real `CLEAR_PED_SECONDARY_TASK` is `0x044F75D0` (`CPed*`). |
| **`set_ped_rel_group_hash`** | `0x04BE0310` | **`PED::_SET_PED_PATH_PROFILE`** (`0x04BDA2A0`) | `hook.rs` ×6 | Real `SET_PED_RELATIONSHIP_GROUP_HASH` (`0x04BDA5D0`) → **`0x01742A40`**. |
| **`set_ped_rel_group_default`** | `0x04BDFEB0` | **`PED::_SET_PED_WALK_STYLE`** (`0x04BDAA60`) | `hook.rs` ×6 | Bodyguard default rel-group writes walk style instead! |
| **`add_ped_to_player_group`** | `0x04BE5A90` | **`PED::_REMOVE_FOLLOWER_FROM_PED`** (`0x04BD3DE0`) | `hook.rs` ×2 | Opposite of adding to group! Real `SET_PED_AS_GROUP_MEMBER` (`0x04BD7B80`) → `0x04BE21E0`. |
| **`set_ped_can_ragdoll`** | `0x04BE3170` | **`PED::SET_ENABLE_SCUBA`** (`0x04BD6B90`) | `hook.rs` ×2 | Already superseded in co-op by `ped_set_can_ragdoll_direct = 0x04BE1B40` (verified real `SET_PED_CAN_RAGDOLL` in `exe`). |
| **`get_entity_player_is_free_aiming_at`** / **`get_player_target_entity`** | `0x04516C90` / `0x045188C0` | **`_GET_PLAYER_IDEAL_AIM_TARGET`** / **`GET_ENTITY_PLAYER_IS_FREE_AIMING_AT`** | `hook.rs` ×1 each | Swapped / shifted (`0x045188C0` is `GET_ENTITY_PLAYER_IS_FREE_AIMING_AT`). |
| **`ped_get_move_blend_ratio_for_speed`** | `0x04BE6210` | `PED::_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED` (`0x04BD3050`) | *(removed in `loco2`)* | Confirmed inverted (`MBR → m/s`, not `m/s → MBR`, matching `loco2/NOTES.md` Cause 1). |
| **`get_blip_coords` / `does_blip_exist` / `get_primary_blip_handle` / `get_blip_from_entity`** | `0x03EB14B0` / `0x03EA0540` / `0x03EB1510` / `0x03EB1550` | **`INTERIOR::GET_INTERIOR_LOCATION_AND_NAMEHASH` / `IS_INTERIOR_READY` / `GET_INTERIOR_FROM_PRIMARY_VIEW` / `_GET_INTERIOR_BY_NAME_HASH`** | *(unused — new co-op blips use `0x015446D0` etc.)* | Safe to remove or fix (`MAP::DOES_BLIP_EXIST` impl = `0x020F47A0`, `MAP::GET_BLIP_COORDS` impl = `0x05E53670`, `MAP::GET_BLIP_FROM_ENTITY` impl = `0x044D1690`). |
| **`create_object`** ↔ **`create_object_no_offset`** | `0x04C22070` / `0x04C21710` | **`OBJECT::CREATE_OBJECT_NO_OFFSET`** / **`OBJECT::CREATE_OBJECT`** | `lib.rs` ×1 | Swapped. |
| **`give_weapon_to_ped`** / **`remove_all_ped_weapons`** | `0x04AA9650` / `0x04AA54E0` | **`WEAPON::GIVE_LOADOUT_TO_PED`** / **`WEAPON::_REMOVE_ALL_PED_AMMO`** | `hook.rs` ×2 / ×6 | Names reflect earlier guesses; co-op uses inventory transaction path `arm_ped_with_weapon`. |
| **`start_script_fire_handle` / `start_script_fire_timed` / `stop_entity_fire`** | `0x03C38090` / `0x03C38390` / `0x03C38B20` | **`STREAMING::_ADD_PREFETCH_FRUSTUM` / `_TIMED` / `ENTITY::_ADD_ENTITY_TRACKING_TRAILS`** | `hook.rs` ×0 / ×2 / ×2 | World-fire trainer actions are calling prefetch frustum & tracking trails! |
| **`wep_set_soot` / `dirt` / `rust` / `never_degrade_native`** | `0x04A98D90` / `0x04AA2480` / `0x04A98E70` / `0x04AA24F0` | **`OBJECT::_UPDATE_FISHING_ROD_*` / `_SET_FISHING_ROD_LINE_*`** | `hook.rs` ×11 total | Weapon-cleanliness toggles are calling fishing-rod natives! |
| **`veh_set_headlights_native` / `highbeams_native` / `livery_byte` / `neon_channels` / `fuel_rate` / `shader_tint_param` / `primary_rgb_native` / `lock_flag` / `door_control` / `reduce_grip`** | `0x04A9E550`, `0x04A9E4E0`, `0x04AA3BB0`, `0x04A9E430`, `0x04AA5B50`, `0x04A9D900`, `0x04AA19C0`, `0x04A9D230`, `0x04A9DC10`, `0x04AA4A00` | **`_SET_VEHICLE_DAMAGE_ENABLED`, `_MODE_ENABLED`, `_SET_AUTOPILOT_ACTIVE`, `SET_VEHICLE_DAMAGE_SCALES`, `_OVERRIDE_NITROUS_CAPACITY`, `SET_VEHICLE_ENGINE_HEALTH`, `_SET_INTERIOR_DIRT_COLOUR`, `SET_VEHICLE_IS_CONSIDERED_BY_PLAYER`, `SET_VEHICLE_DOOR_OPEN_FOR_PATHFINDER`, `RESET_VEHICLE_WHEELS`** | `hook.rs` ×2–10 each | Older trainer vehicle-modifier keys shifted by earlier community table; note `veh_set_shader_tint_param` (`0x04A9D900`) duplicates `veh_set_engine_health_h` (`0x04A9D900`)! |
| **`audio_play_pain` / `ped_speech_hash` / `stop_ped_speech_hash` / `is_ambient_speech_playing` / `set_ambient_voice_hash` / `set_mood_or_animal_hash` / `play_sound_hash_on_ped`** | `0x018DA790`, `0x03CDD5F0`, `0x03CEA7E0`, `0x03CE1050`, `0x03CDD760`, `0x03CDD150`, `0x03CDD710` | **`PED::_SET_PED_COMBAT_STYLE`, `_MOD`, `_CLEAR_*`, `IS_PED_INCAPACITATED`, `_SET_PED_COMBAT_BEHAVIOUR`, `SET_PED_FIRING_PATTERN`, `_SET_PED_COMBAT_GOAL`** | *(unused — speech uses `speech_play_ped_direct` `0x01799750`)* | Safe to remove; `play_pain_native = 0x04C0DA60` IS genuine `AUDIO::PLAY_PAIN`. |
| **`set_ped_height_cm` / `ft_in` / `set_ped_clipset_blend` / `task_put_ped_into_melee` / `world_set_wind_or_scale` / `set_disable_veh_keyless_global` / `ped_set_metab_*`** | `0x03E95DF0`, `0x03E95EB0`, `0x04BE5F00`, `0x044E3D10`, `0x03E957B0`, `0x04AA1740`, `0x04BDFE10`..`0x04BE2720` | **`PED::_SET_MISSION_ENTITY_DIRT_PRESET`, `_DIRT_LEVEL`, `PED::PLAY_FACIAL_ANIM`, `TASK::_TASK_INTIMIDATED_2`, `MISC::SET_TIME_SCALE`, `VEHICLE::_SET_LEVEL_CROSSINGS_DISABLED`, `PED::*WETNESS*`/`_CLEAR_PED_SWEAT`** | `hook.rs` ×2–5 | Older trainer wave mislabels (non-co-op). |

*(All 180 matched entries were verified directly against `game_scarlett_master.exe` 1.0.2.1.)*

### 1.3 Refresh Proposal for `leonida-natives.tsv` & `natives-motion.json`

Diffed against VISE `dc80dbc`:
- **`docs/research/leonida/leonida-natives.tsv` (461 rows):** **440/440 resolved rows match VISE `dc80dbc` 1:1** (`0` renamed, `0` handler RVA changes, `0` missing hashes). The 21 blank rows (`(unresolved PS5 game+0x...)`) remain PS5-only offsets not resolvable by name.
- **What IS new and worth adding to `leonida-natives.tsv`:** **35 of the 440 resolved rows** now carry non-trivial binary ABI/behavior warnings in VISE's `docs/ragetools-pr-patches.json` — notably:
  - **1 `critical_crash_hazard`:** `ENTITY::ATTACH_ENTITY_TO_ENTITY_PHYSICALLY` (`arg@+0x10` is a 64-bit `qword`, not 32-bit `int`).
  - **11 `high_abi_mismatch`:** 6 `STREAMING::*` + 2 `TXD::*` natives require 64-bit `MM3-64` hashes; `MISC::_REQUEST_OUTFIT_COLLECTION` writes 32-bit `mov dword [ret], eax` without clearing upper 32 bits; `TASK::TASK_GO_STRAIGHT_TO_COORD` copies an 80-byte AVX2 struct by value; `LAW::REPORT_CRIME`, `TASK::TASK_PUT_PED_DIRECTLY_INTO_MELEE`, `WEAPON::GET_PED_WEAPON_GUID_AT_ATTACH_POINT` take 64-bit `qword` args.
  - **23 `medium_behavior_stub`:** unread trailing/middle cells on `TASK_CLIMB`, `TASK_JUMP`, `GET_SCRIPT_TASK_STATUS`, `_CLEAR_PED_TASKS_ADVANCED`, `FORCE_PED_MOTION_STATE`, `TASK_FOLLOW_TO_OFFSET_OF_ENTITY`, `PLAY_PAIN`, `ENABLE_CONTROL_ACTION`, `GRAPHICS::*PTFX*`, etc.
- **Proposal artifact:** [`leonida-natives-refresh-proposal.tsv`](leonida-natives-refresh-proposal.tsv) preserves all 461 rows and appends `vise_status` + `vise_abi_note` columns without touching `docs/research/leonida/`.
- **`docs/research/netcode/natives-motion.json` (23 entries) & `natives-net.json` (128 entries):** **0 diffs** against VISE `dc80dbc`.

---

## 2. GameUI Bridge vs Our Co-Op Blips, Notifications & Server Info HUD

### 2.1 Verification Status & Caveats in VISE (`core/src/game_ui.cpp`, `docs/game-ui-native-bridge.md`)

- **Static verification against `game_scarlett_master.exe`:**
  - All **50 / 50 `SymbolSpec` byte patterns** (15 HUD, 2 prompt, 8 picture, 4 override, 6 page/text, 2 radio, 6 pause, 7 settings) and **9 / 9 `DataPointerCheck` vtable pointers** in `core/src/game_ui.cpp:110-245` matched `game_scarlett_master.exe` 100%.
  - All **48 locate steps** across `profiles/1.0.2.1.json:18-90` (`script_tick`, `script_context` = `0x00A54D90`, `hud_hint`, `interaction_text`, `text_labels`, `text_messages`) resolved uniquely and passed every `expect` check in `exe`.
- **Critical runtime caveats VISE itself documents:**
  - `docs/game-ui-native-bridge.md:58-60`: *"This work was built and byte-checked but not launched with the game. Which surfaces are verified by bytes only: all of them... treat 'implemented' as 'address-checked and code-reviewed', not 'seen drawing'."*
  - `core/src/game_ui.cpp:85-88`: `enable_picture_path = false` — enabling picture hooks *"faulted at boot (`0xc0000096`) before any script called them"*.
  - **Bug spotted in VISE (`core/src/game_ui.cpp:78`):** `radio_object_global_rva = 0x4AB5CDF8u` is a 1-digit typo for `0x0AB5CDF8` (`0x14AB5CDF8 - 0x140000000`, exceeds `SizeOfImage = 0x0B06D000`).
  - By contrast, VISE's standalone `hud_hint.cpp` (`VISE::_SHOW_HINT`, Type 7), `text_labels.cpp` (`VISE::_SET_TEXT_LABEL`), `interaction_text.cpp`, and `text_messages.cpp` (`VISE::_ADD_TEXT_MESSAGE`) shipped in v0.3.1/v0.3.2 with pattern-located profiles and CTests.

### 2.2 Map Blips & POIs — Keep Our `ScriptResourceBlip`, Borrow Per-Player Color (`0x029E9CB0`)

Comparing VISE's `scripts/lib/game_ui.luau:839-1303` (`GameUI.blip` / `GameUI.map`) against GotTwoApples (`src/hook.rs:36544-36901`, `ScriptResourceBlip`, `coop_blip_caps`, `step_coop_player_blips`):

| Dimension | VISE `GameUI.blip` / `GameUI.map` | GotTwoApples `ScriptResourceBlip` (`src/hook.rs:36544`) |
|---|---|---|
| Creation calls | Script natives `MAP::BLIP_ADD_FOR_ENTITY` (`0x044BC040` → `0x044F8DE0`) & `MAP::BLIP_ADD_FOR_COORDS` (`0x044BBFE0` → `0x044F8F20`) | Inner ctors `0x029E97C0` (`blip_add_for_entity_res`) & `0x029E9930` (`blip_add_for_coords_res`) *(verified in `exe` & `rvas.json`)* |
| `scrThread` TLS required? | **YES.** Disassembly of `0x044F8DE0:0x044f8e69` and `0x044F8F20:0x044f8f4e` proves both call **`0x00A54D90` (`GetCurrentGtaScriptHandler`)**. Blips vanish whenever the host script exits (forcing VISE's `sync_pois()` 30-tick recreate loop). | **NO.** Zero `scrThread` TLS; `Box<ScriptResourceBlip>` (`0x40` B, `align(16)`) stays pinned on the Rust heap until `0x058EF0B0` (`Destroy`) + `0x01AAEF80` (`~CScriptResource_Blip`). |
| Custom UTF-8 player names | **Not supported** (`MAP::_BLIP_SET_TEXT_BY_HASH` only; `game_ui.luau:1023` notes arbitrary words require text-table hooks) | **Supported natively** via `0x0375E010` (`blip_text_ctor`) → `0x00C1B770` (`blip_set_text_direct`) → `0x00C1B950` (`blip_text_dtor`) *(verified in `rvas.json`)* |
| Per-player blip color | Calls `MAP::_BLIP_OVERRIDE_COLOUR` (`0x044BC410` → `0x044F8A80`, requires `scrThread` TLS) | Not yet wired |

**Verdict:** **Our blip path is strictly safer and better suited to our main-tick architecture.** Do NOT switch to VISE's script-native blip wrapper.

**Direct win to borrow:** Disassembling VISE's `MAP::_BLIP_OVERRIDE_COLOUR` (`0x044F8A80`, verified in `exe`) shows it only uses `0x00A54D90` to look up the `CScriptResource_Blip`, then tail-calls **`0x029E9CB0`** with **zero `scrThread` TLS**:
```asm
; 0x044F8AA7..0x044F8ABB (game_scarlett_master.exe)
mov ecx, dword ptr [rax + 0x10]   ; u32 blip_handle (= res.handle())
mov rdx, qword ptr [rax + 0x38]   ; u64 weak_ref    (= res.words[7])
mov r8d, ebx                      ; u8  enable      (1 = override, 0 = clear)
mov r9d, esi                      ; u32 color_hash  (HudColorMgr hash)
jmp 0x29e9cb0                     ; scrThread-free inner: writes (color_hash << 32) | 1 to [blip_ui+0xA0]
```
Verified color hashes from VISE (`scripts/lib/game_ui.luau:131-135`, `docs/re-shards/hud-ui-camera-1.0.2.1.md`): `COLOR_WHITE = 0x41DD2EAF`, `COLOR_YELLOW = 0x96085F9C`, `COLOR_RED = 0x333FC632` (and standard JOAAT32 `COLOR_*` HUD color hashes). This gives per-peer colored co-op blips with 1 RVA (`0x029E9CB0`) and ~15 lines of Rust.

### 2.3 Game-Native HUD Notices for Join / Leave / Kills

Currently, `src/coop.rs:490,1177,1752,2810` pushes join/leave notices to our DX12 overlay toast stack (`src/render.rs:4269`).

**Key disassembly discovery in `game_scarlett_master.exe`:** Our existing `rvas.json` key **`ui_game_feed_post` (`0x05A79F60`)** (and `cheat_show_feed` `0x03011B60`) jumps directly into **`0x05A7A070(hud_mgr, f32 seconds, const char* text)`**, which executes:
1. `call 0x05A7A130` — **the exact `hud.ctor_type11` (toast) constructor** used in VISE `core/src/game_ui.cpp:62`,
2. `call 0x00C1B970` — **the exact `hud.set_string`** used in VISE `core/src/game_ui.cpp:52`,
3. sets category `0xBC0DEBB4` and calls `0x05A7A170` → allocates `0x68` B (`0x04F97130`), copies record, and tail-calls **`0x01CA1CD0` (`hud.post(mgr, 11, rec)`)** — **the exact queue poster** in VISE `core/src/game_ui.cpp:50`!

**Verdict:**
- **For join / leave / kill feed notices:** **Yes, as an optional toggle (e.g., `coop_native_notices`).** Calling `0x01390610()` (`hud_manager_getter`, verified in `exe`) + `0x05A7A070(mgr, 4.5, cstr)` (or `0x05A79F60(mgr, cstr)` which auto-computes duration) reuses the game's own native Type-11 toast path with **2 RVAs, zero `scrThread` TLS, zero manual struct reconstruction, and proper destructor cleanup** — strictly lower risk than porting VISE's un-run 15-symbol `game_ui.cpp` builder. Keep our DX12 overlay toasts when the trainer menu is open (or as fallback if `hud_manager_getter` returns null).
- **For richer banners/hints later:** VISE's `hud_hint.cpp` (`VISE::_SHOW_HINT` / Type-7 title + body box, all 18 locate steps verified in `exe`: manager `0x01390610`, alloc `0x04F97130`, base_init `0x058B8960`, vtable `0x061C9710`, vtable2 `0x061C97C8`, part_init `0x058E5090`, set_string `0x00C1B970`, post `0x01CA1CD0`, native lock `0x0AAD44E0` / `0x00004B40` / `0x04D9DAB0`) is the cleanest reference if we ever want a titled mission/event banner.
- **Pause-menu rows (`game_ui.cpp:193-206`):** Requires 4 inline detours + 6 symbols, is untested in-game, caps at 4 rows, and only opens alert pages. **Skip** — our DX12 trainer menu already provides full co-op UI without risking pause-menu crashes.

### 2.4 Could the Server-Info HUD Use a Native Element?

**No — keep our DX12 top-left pill (`docs/research/hud/NOTES.md`).**
- None of GTA VI's native HUD surfaces (`tip`/`toast`/`banner`/`big`/`card`/`choice`, alert pages, interaction prompts, list menus, or pause rows) is a persistent, non-blocking, single-line corner status badge with a live color-coded latency dot and 400 ms refresh.
- Pinning a native Type-7 hint (`seconds = 0`) permanently occupies GTA's top-left help box, collides with gameplay tutorials/prompts, forces re-posting every time ping or player count changes (triggering notification animations/sounds), and cannot auto-hide cleanly against our trainer menu rect.

---

## 3. Ped & Vehicle Creation vs `popin/NOTES.md` §2

### 3.1 Vehicles: VISE's `scarlett::submit_vehicle_create` (`0x04ABE250`) Is a Major Co-Op Upgrade

Comparing our `spawn_cheat_vehicle` (`0x03011D30`, `src/hook.rs:4934-5006, 11120-11260`) against VISE's `scarlett::submit_vehicle_create` (`plugins/vise-menu/src/scarlett_runtime.cpp:327-390, 1308-1402`, calling **`0x04ABE250`**):

Direct disassembly of both functions in `game_scarlett_master.exe` proves:

| Property | Our `spawn_cheat_vehicle` (`0x03011D30`) | VISE `submit_vehicle_create` (`0x04ABE250` → `0x04AB8920` → `0x007920B0`) |
|---|---|---|
| **`CVehicleCreationParams` pop type** | **`0x03011E17: movabs rdx, 0x500000004; mov [rsi+0x634], rdx`** → `params+0x638 = 5` (**`POPTYPE_RANDOM_WANDER`** — culled aggressively by game engine under follower `caps = 0`, `popin/NOTES.md` M2!) | **`0x04AB8A9D: movabs rax, 0x700000005; mov [rsi+0x634], rax; mov word [rsi+0x644], 6`** → **`params+0x638 = 7` (`POPTYPE_MISSION`) & owner `6`** — **protected from ambient culling from birth!** |
| **`scrThread` TLS required?** | No | **No.** `0x04AB85F0` only checks `[0x0AA552D0] != 0` & queue lock `[0x0A922F10]`; `0x04AB8720` validates model (`0x00BF810`), world bounds, and pool headroom (`0x01642A80`); `0x04AB8800` checks vehicle model type (`+0x99`). |
| **`cheat_vehicle_handle` (`0x06A93230`)** | **Clobbered** (deletes previous cheat car; forces `COOP_SLOT_BEFORE` + `give_back_cheat_slot` dance) | **Never touched.** Player's own trainer vehicle is completely isolated from co-op/traffic spawns. |
| **Spawn position, heading & mods** | Always spawns at `local_player_ped` forward offset, then teleported away after materialization | Spawns **directly at `req.position` (`z <= -100.0` triggers `FindGroundZ` `0x00FDBA70`), `req.heading` (radians), `req.rotation`, `req.variation_hash`, and up to 9 `req.inline_mods`** in one request (`0xC0`-byte `align(16)` struct). |
| **Concurrency & completion** | Serialized 1-at-a-time via `COOP_VEH_INFLIGHT` + `PENDING_VEH_DROP` (10 s freeze on timeout/preemption, `popin/NOTES.md` M5) | **Concurrent async queue** (`0x007920B0` — already in our `rvas.json` as `rainbo_veh_orig_target`!). Returns unique `request_id` (`out_status == 5`) and forwards a caller-supplied `0x60`-byte callback struct (`[+0x00]` on-success functor, `[+0x20]` on-fail functor, `[+0x40]` aux) directly to `0x007920B0` (`0x04ABE682..0x04ABE6B7`). |
| **Internal tracking array growth** | N/A | Appends `{request_id, pos}` to a dynamic `atArray` (`0x04ABE81B` grows 1.5× via `0x05CD0920`). |

**Bonus pool-safety detail from `scarlett_runtime.cpp:1372-1380`:** When polling `g_RawVehiclePool` (`0x0ABBE8C8`, already in our `rvas.json`) after an async spawn, VISE rejects unsettled `0xFFFFFFFF` GUID lanes from `get_script_handle_for_entity` (`0x002A6520`) because `ENTITY::DOES_ENTITY_EXIST` (`0x00437490`) faults on half-built pool slots (`0xFFFFFFFFFFFFFFFF`). Worth mirroring in our pool readers if we ever call `DOES_ENTITY_EXIST` on newly spawned slots.

**Caveat when adopting `0x04ABE250`:** Since copies spawn with `POPTYPE_MISSION` (`7`), `adopt_traffic_copy` (when a follower transitions to Solo/Owner) should still demote adopted traffic copies back to pop type `5` (`POPTYPE_RANDOM_WANDER`) so the game cleans them up naturally once players drive away (matching `popin/NOTES.md` Fix 3).

### 3.2 Peds: Keep Our `spawn_coop_peer_ped` (`0x03B6A750`)

Comparing our `spawn_coop_peer_ped` (`src/hook.rs:32506-32628`) against VISE's `scarlett::submit_ped_create_task` (`plugins/vise-menu/src/scarlett_runtime.cpp:3323-3400, 3577-3633`):
- **How VISE does it:** Calls `PED::_CREATE_PED_OUTFIT_VARIANT` (`0x84FAC91ED5FE7B56`, 14 cells), which **requires running on a hooked `scrThread`** whose `scrProgram` type-range table (`prog+0x144/+0x148`) contains `kPedTaskTypeHash` (`0x50C400F33D4A0D55`), then pins the returned async task via `0x0381A110` (`TaskPin`), polls `status >= 5` over up to 300 frames, and unpins via `0x0205D410` (`TaskUnpin`) — leaking pinned handles if timed out to avoid heap corruption (`scarlett_runtime.cpp:3628`).
- **Why VISE needed it:** VISE runs inside `script_tick` (`0x03DE2550`) and previously crashed calling `PED::_CREATE_PED_OUTFIT` with `scriptResourceId = 0` (`larp-image+0x558f29b`).
- **Why our path is already better:** GotTwoApples runs from our main-tick hook (no `scrThread` TLS needed) and calls `fn_ped_params_ctor` (`0x009AC2E0`) + `fn_create_ped_direct` (`0x03B6A750`) **synchronously**, ALREADY writes `pop = 7` (`POPTYPE_MISSION`) into `params+0x04`, and calls `ped_set_mission_owner(new_ped, 6)` (`0x00CDD5B0`) + `set_coop_ped_ai_inert`.
- **One real fix to apply in `spawn_coop_peer_ped`:** Replace the misnamed `fn_clear_ped_tasks` (`0x044F7690` = `_CLEAR_PED_MOVE_TARGET`) at `src/hook.rs:32619` with real `clear_ped_tasks_advanced_h` (`0x044F74C0`) or `0x044F7490`!
- **Secondary references from `scarlett_runtime.cpp` (all verified in `exe`):**
  - `PedLockComponent` direct unlock (`0x051CCAF0` + `LockTable::Remove` `0x019D0A70`, `scarlett_runtime.hpp:210-242`): unlocks `Freeze` (`kind=0`) and `Collision` (`kind=2`) tokens regardless of owning script thread ID — handy if noclip/freecam or a frozen copy ever sticks.
  - `LookFillItem` (`0x02772770`) + `LookOnBuilt` (`0x0384FD20`) + `OutfitCollectionRequest` (`0x027993D0`, `scarlett_runtime.cpp:94-105`): 2-phase live MetaPed clothing application without a naked flash frame — useful reference for co-op wardrobe sync.

---

## 4. Engine-Native Fast Run Hooks & Locomotion vs `loco2/NOTES.md`

### 4.1 Binary Verification of `plugins/vise-menu/src/fast_run_hooks.hpp`

Credited to `@ApolloVulpez` / `QuicksilverVI` (MIT). Verified **100% byte-for-byte against `game_scarlett_master.exe`**:
- **4 inline hook sites:**
  - Physics integrator `kPhysSiteRva = 0x0023777B` (13 B `C5 F9 6F 45 00 48 8D 94 24 C0 00 00 00`) — scales `dt4[0..3] *= phys_factor` when collider `[rsi+8] == player_phys`.
  - Angular rotation undo `kRotSiteRva = 0x04447440` (8 B `C5 80 59 DA C5 E8 57 D2`) — multiplies `xmm3` by `1/mult` so turning isn't accelerated.
  - Contact solver `kContactSiteRva = 0x00399287` (6 B `C5 F8 28 74 24 40`) — scales collider velocity `[rsi+0xD0]` & `[rsi+0x150]` by `mult` entering contacts (unscaled before integration).
  - Anim-context timestep `kAnimCtxSiteRva = 0x04EDEBB3` (8 B `C5 FA 10 B1 90 01 00 00`) — scales stride animation `dt` by `1.0 + 0.35 * (mult - 1.0)` when `[rcx+8] == anim_node`.
- **Collider speed-cap hook:** **25 / 25** `E8` call sites (`kSpeedCapCalls`, `fast_run_hooks.hpp:82-88`) verified targeting `kSpeedCapRva = 0x051EE9B0`, plus `kStepMaxRva = 0x06159EC0` (`0.066667f = 1/15 s`), and globals `kGameDtRva = 0x0ABBEF4C`, `kPhysLevelRva = 0x0ABBF348`, `kLocalPlayerRva = 0x0AB56E38` *(already in `rvas.json`)*, `kCompStrideRva = 0x0ABBEECC`, `kCompMapRva = 0x0ABBEED8`, `kCompPoolsRva = 0x0ABBEEE8`.

### 4.2 Are These Useful for Co-Op Copies Keeping Up (`loco2/NOTES.md`)?

**No for normal co-op walking/sprinting; only useful as a trainer Fast Run upgrade (or future Fast-Run-in-co-op support).**
- **Why not for normal catch-up:** `loco2/NOTES.md` proved the 396 snaps in our session came from 7 software bugs (inverted `_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED`, 8-frame snap-freeze lockout, finite `final_heading`, 1.5 m order churn, 100 ms EMA velocity, missing `SET_BLOCKING_OF_NON_TEMPORARY_EVENTS`, zero convergence). Fixing those with `TASK::_UPDATE_PED_TASK_TRAVEL_SPEED` (`0x044D2180`, `mode=3`), `set_ped_loco_move_rate` up to `1.12x`, and `SET_ENTITY_COORDS_NO_OFFSET` (`0x05872C60`) solves normal sprint catch-up cleanly with **zero inline code hooks** and zero `SuspendThread` patching of 29 physics/anim call sites.
- **Where it IS useful:**
  1. **Trainer Fast Run feature:** Replaces velocity/coordinate hacks with true collision-respecting `1.01x..5.0x` running.
  2. **Future Fast-Run-in-co-op:** If a remote friend runs at `3x` speed (`~21 m/s`), `MBR = 3.0` + `1.12x` move-rate physically cannot keep up without continuous teleports. Because `fast_run_hooks.hpp` keys on `phCollider*` (`resolve_phys(ped_ptr)`), generalizing its single `SharedSlots::player_phys` to a small fixed array of `(peer_phys, factor)` entries would let remote peer copies run at `mult`x with real wall/stair collision — **Medium–High effort**, defer until `loco2` Phase 1–4 is complete.

---

## 5. Native Calling ABI & 16-Byte Alignment Audit

### 5.1 What VISE Documents (`docs/abi.md`, `docs/natives-abi-1.1.md`, `core/src/core_dll.cpp`, `plugins/luau/src/plugin.cpp`)

1. **16-byte aligned vector/struct pointer arguments (`plugins/luau/src/plugin.cpp:1861-2029`):** Game impls load/store vector args with aligned 16-byte SSE/AVX (`vmovaps` / `vmovdqa`), which `#GP` fault on 8-byte-aligned buffers. VISE copies any non-16-byte-aligned Luau `buf` into a 16-byte-aligned bounce buffer and writes it back after the call.
2. **32-byte aligned `scrNativeCallContext` buffers + 128-byte return scratch (`core/src/core_dll.cpp:824-835`):** GTA VI `1.0.2.1` native handlers emit AVX2 `vmovaps`/`vmovups ymm`, and **28 struct-returning natives** write 16–80 bytes into `[ctx+8]` (`OBJECT::_COMPUTE_OBJECT_PATH_POINT` writes 80 B!). VISE allocates `alignas(32) uint64_t args_buf[16]` and `alignas(32) uint64_t res_buf[16]` (128 B).
3. **16-byte handle out-pointer zeroing (`docs/re-deep/ped-spawning-population-1.0.2.1.md:23,119-122`):** `PED::DELETE_PED` (`0x01A23369`), `ENTITY::DELETE_ENTITY` (`0x05ABEED7`), and `ENTITY::SET_PED_AS_NO_LONGER_NEEDED` (`0x01556AED`) execute `vmovups [rsi], xmm0`, zeroing **16 bytes** (not 4).

### 5.2 Audit of GotTwoApples (`src/hook.rs`, `src/trainer.rs`, `config/rvas.json`)

Ran an automated Capstone scan across all 557 functions in `config/rvas.json` + all `extern "system" fn` call sites in `src/hook.rs`:
- **80 functions in `config/rvas.json` execute aligned 16-byte `vmovaps`/`vmovdqa` on non-stack pointer arguments** (including co-op hot paths: `fn_get_entity_speed_vector` `0x02084AF0`, `fn_set_entity_velocity_h` `0x05DAA7E0`, `fn_set_entity_coords_no_offset_h` `0x05872C60`, `fn_set_blip_coords` `0x044EF2D0`, `fn_blip_add_for_entity_res` `0x029E97C0`, `fn_blip_add_for_coords_res` `0x029E9930`, `fn_veh_set_driving_inputs` `0x0185DAC0`, `fn_task_go_straight_to_coord_h` `0x044E7260`, `fn_clear_ped_tasks_advanced_h` `0x044F74C0`, `fn_worldprobe_raycast_sync` `0x012952E0`).
- **Result: ZERO active 16-byte alignment crashes found in `src/hook.rs`!**
  - `trainer::Vec4A` (`src/trainer.rs:359-361`) and `trainer::ScriptHandle` (`src/trainer.rs:364-366`) are both `#[repr(C, align(16))]`.
  - `ScriptResourceBlip` (`src/hook.rs:36544`), `Mat44` (`src/hook.rs:32559`), `ExplosionArgs`, and `PedCreationParams` are all `#[repr(C, align(16))]`.
- **Minor type-safety cleanup:** Three call sites (`src/hook.rs:14234` `fn_add_explosion_native`, `30859` `fn_start_script_fire_timed`, `31290-31295` `fn_attach_entity_to_entity`) declare `*const [f32; 4]` (align 4) on the `extern "system" fn` and pass `&p.0` from a local `#[repr(C, align(16))] struct AlignedVec4([f32; 4])`. Safe today, but changing those signatures to `*const trainer::Vec4A` prevents future callers from accidentally passing a 4-byte-aligned `[f32; 4]`.
- **Future native-handler invoker rule:** GotTwoApples calls native *impls* directly (not handlers), so we aren't exposed to the 80-byte `[ctx+8]` AVX2 return overflow today — if we ever add a generic handler invoker, enforce `#[repr(C, align(32))]` on `args`/`res` with `>= 128 B` return scratch.

---

## 6. Input (XInput Merge / MnK) & Multiplayer / Network

### 6.1 Input (`adapters/xinput1_4/`, `plugins/vise-mnk/`, `docs/mnk-controls.md`)

- **What VISE built:**
  - `adapters/xinput1_4/proxy.cpp` + `pad_merge.hpp` (PR #94, `dc80dbc`): `xinput1_4.dll` proxy with `vise_xinput_set_virtual_pad_mode(1)` merge mode (ORs buttons, takes `max` triggers, adds & clamps sticks on Slot 0 while a physical controller is plugged in), plus `vise_xinput_get_raw_state` (unmasked physical pad read).
  - `plugins/vise-mnk/`: 125 Hz Win32 Raw Input thread feeding both `SDL3.dll` (`SDL_AttachVirtualJoystick`) and XInput Slot 0, with automatic zero-overhead standby on LarpCity / CNF-Larp / LARPSLOP (which have native PC MnK).
- **Verdict for GotTwoApples:** **Do NOT port.** Under Larp, Larp reads controllers directly (DualSense via HID, Xbox via its own XInput thread) and provides native MnK + `LARP_TRAINER=1` shared-memory button holding (`0x5A524F580000`, `src/larp_hold.rs:1-66`). Our `dxgi.dll` proxy cannot intercept Larp's controller thread via `xinput1_4.dll`.
- **One optional interop nicety:** If users run VISE alongside GotTwoApples on non-Larp runners, probing `GetModuleHandleW(L"xinput1_4.dll")` → `vise_xinput_get_raw_state` as an optional fallback in `src/lib.rs:835` would let GotTwoApples read unmasked controller buttons even when VISE suppresses XInput. Low priority.

### 6.2 Multiplayer / Network

- **VISE contains zero multiplayer, co-op, socket, or netcode implementation** (strictly offline single-player).
- **Useful negative confirmation (`docs/ragetools-prs/phase3-medium-cleanup.md:98-185, 260-263, 352`):** VISE's 100% disassembly of the `NETWORK` namespace (102 natives) confirms **44 / 102 `NETWORK::` natives in `1.0.2.1` are pure 57-byte NOOPs or 73-byte hardcoded-constant stubs** (`NETWORK::_CAN_ACCESS_MULTIPLAYER` → `0`, `NETWORK_GET_ENTITY_IS_NETWORKED` → `0`, `_NETWORK_GET_ENTITY_OWNER` → `255`, `_IS_REPLICATED_OBJECT_REGISTERED` → `0`, `_SET_LOCAL_PED_NETWORK_VISIBLE` → NOOP, `NETWORK_BAIL` → NOOP). GTA VI's built-in multiplayer replication is compiled out of `1.0.2.1`, confirming our external `gottwoapples-server` + local-puppet design is the right architecture.

---

## 7. Licensing & Attribution Requirements

- **VISE License (`LICENSE`, lines 1–21):** Standard **MIT License**, `Copyright (c) 2026 letilav0`.
- **If we reuse VISE code or substantial data tables** (e.g., struct layouts/helpers ported from `scarlett_runtime.cpp`, `fast_run_hooks.hpp`, `hud_hint.cpp`, or catalog data from `profiles/natives.1.0.2.1.json`):
  1. Include VISE's MIT copyright and permission notice (`Copyright (c) 2026 letilav0`) in our license/attribution file (e.g., `THIRD_PARTY_NOTICES.md`) and/or file header comments.
  2. Preserve upstream MIT attributions that VISE itself carries for specific subsystems if we port code derived from them:
     - **Fast Run physics hooks (`fast_run_hooks.hpp`):** `@ApolloVulpez` / [`QuicksilverVI`](https://github.com/ApolloVulpez/QuicksilverVI) (MIT).
     - **Async task spawner, MetaPed look-inventory dressing (`LookFillItem`), managed array unpack, native first-person (`scarlett_runtime.cpp`):** `ACDevkit/Kerosene` & `ACDevkit/ViceHook` (MIT); `ChuangHoward902/first-person-native` (MIT).
     - **Native catalog / ABI metadata (`profiles/natives.1.0.2.1.json`, `ragetools-pr-patches.json`):** `ragetools/vi-natives`, `reditec/SparkIV` (MIT), `reditec/openrage` (MIT).
     - **World POI catalog:** `shyncf-source/gta6-runtime-hashes`.
- **If we only use independently verified RVAs / engine facts** (e.g., `0x04ABE250`, `0x029E9CB0`, `0x05A7A070`, `0x044F7490` verified directly in `game_scarlett_master.exe`) and write our own Rust code from scratch: factual addresses/offsets are not copyrightable, though crediting `letilav0/VISE` in code comments is still good practice.

---

## Appendix: Refresh Proposal

- [`leonida-natives-refresh-proposal.tsv`](leonida-natives-refresh-proposal.tsv): Generated refresh proposal for `leonida-natives.tsv` with `vise_status` and `vise_abi_note` columns covering all 461 entries (440 matched, 21 unresolved PS5, 35 non-trivial VISE ABI/behavior notes). Local executable diffing scripts are omitted from the public repository.
