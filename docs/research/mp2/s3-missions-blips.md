# MP Spike S3: Hiding Mission Blips & Blocking Mission Starts in Multiplayer

- **Target build:** GTA VI Xbox `1.0.2.1` (`game_scarlett_master.exe`, PE64 `ImageBase = 0x140000000`, `SizeOfImage = 0x0B06D000`)
- **Scope:** Research only — no code modified.
- **Requirement:** While in multiplayer, remove all mission/story blips from both the pause map and minimap, AND prevent players from starting story missions (e.g., walking into a mission trigger). On leaving MP, restore everything cleanly without corrupting single-player saves or unhiding blips the game itself hid.
- **Evidence sources:** Direct Capstone x64 disassembly and E8/RIP-relative scans of `game_scarlett_master.exe`, VISE `1.0.2.1` native catalog (`natives.json`, 6,829 natives), and existing repo code (`config/rvas.json`, `src/hook.rs`, `src/coop.rs`, `src/trainer.rs`).

---

## Executive Summary

1. **Critical Pool Correction:** `config/rvas.json`'s `"blip_pool": "0x9e576c8"` (walked by `src/trainer.rs:6564-6615` for routed waypoints/POIs) is **not** the `CBlip` pool — it is a spatial entity/map-marker pool. The real `CBlip` `fwBasePool` is **`g_CBlipPool = 0x07BC6828`**, where every minimap/pause-map blip lives, keyed by `handle = (pool_idx << 8) | gen`.
2. **Telling Blips Apart:** GTA VI's `CBlip` struct (`g_CBlipPool` element) classifies blips through **four complementary, verifiable signals**:
   - **Identity exclusions (100% static):** our co-op peer handles (`COOP_BLIP_RT`), the local player's ped (`CBlip+0xB0` target entity == `local_player_ped`), and the player's waypoint/pins (`waypoint_blip_ptr` `0x09DD7D80`, `BLIP_STYLE_WAYPOINT` `0x85C4987B`).
   - **Live radar category index (`g_BlipCategoryMap = [0x09E24DC0]`):** populated automatically by `CBlipPropertyCategory` (`vtable 0x0619A890`) across 8 category IDs queried by `MAP::_GET_RADAR_BLIPS_BY_CATEGORY` (`0, 1, 2, 3, 4, 5, 6, 0xC`).
   - **Exact owning script hash (`g_scr_threads` `0x09DF7858` -> `GtaThread+0x378` `CGameScriptHandler` -> resource list `+0x30` where `type == 0x0010`):** maps every script-created blip handle to its exact `GtaThread+0x2B8` `script_hash`.
   - **Style, priority & sprite fields on `CBlip`:** `primary_style_hash` (`+0x88`), full style/modifier `atArray<u32>` (`+0x40..+0x48`), priority/type hash (`+0x110`) + rank (`+0x119`) + layer (`+0x11A`), and sprite override (`+0x128`).
   - *Unverified statically (strings stripped in master exe):* exact semantic labels for categories `0..6, 0xC` and the specific runtime story-mission style/script hashes (captured in one 5-second in-game dump, Test T1).
3. **Hiding & Restoring Blips:** GTA VI has **no `SET_BLIP_DISPLAY` or `SET_BLIP_ALPHA` natives**. Instead, the engine itself hides and restores blips using the hardcoded modifier **`BLIP_MODIFIER_HIDDEN = 0xB946AEF0`** (`joaat("BLIP_MODIFIER_HIDDEN")`).
   - Both **`MAP::BLIP_ADD_MODIFIER` impl (`0x044F8BA0`)** and **`MAP::BLIP_REMOVE_MODIFIER` impl (`0x044F88B0`, when `mod_hash != 0`)** are **100% `scrThread`-free**, handle **both** entity-attached blips (via `CBlipComponent::AddModifier` `0x001ABE80` / `RemoveModifier` `0x037EB750`) and coords/area/volume/location blips (via `0x00C1BB10` / `0x017F70E0`), and are non-destructive.
   - Checking `CBlip+0x44/+0x48` for `0xB946AEF0` *before* hiding guarantees we never record blips the game already hid, making leave-time restoration exact.
   - A 250–500 ms game-thread sweep re-hides blips recreated by scripts or streamed in with entities, and prunes stale/recycled handles via the 7-bit generation byte.
4. **Blocking Mission Starts Safely (Zero Save Corruption):**
   - **Do NOT kill persistent story/launcher script threads** with `TERMINATE_THREAD` (`0x03DE0EF0`) — that risks permanent SP soft-lock until reload.
   - **Recommended reversible stack:**
     1. **Pre-join guard:** refuse MP join while `is_real_active_mission_running()` (`src/hook.rs:28740`) is true.
     2. **Save protection (mandatory):** save and set **`g_autosave_blocked` (`0x09DF77C0`) = `1`** while in MP (checked directly by `MISC::_REQUEST_AUTO_SAVE` `0x04481C60` and `autosave_check` `0x044817F0`), restoring its prior value on leave.
     3. **Primary mission-trigger block:** disable mission/activity launcher types in `CScriptInstanceManager` via **`MISC::_SET_ACTIVITY_TYPE_ENABLED(type, false)` (`0x01E44FB0`, `scrThread`-free)** across the mission/activity subset of the verified toggleable mask **`0x1EFC` (`{2, 3, 4, 5, 6, 7, 9, 10, 11, 12}`)** (and/or per-instance `MISC::_SET_INSTANCE_ENABLED(handle, false)` `0x015A47D0` on `g_ScriptInstancePool` `0x0A922EC8`), saving the pre-MP bitset at **`0x07BD6178`** for exact restoration.
     4. **Secondary engine gate:** test and optionally combine **`MISC::SET_MISSION_FLAG(true)` (`0x03E95DE0` -> `g_bOnMission` `0x09E40E38`)**, **`EVENT::_SET_SUPPRESS_AMBIENT_EVENTS(true)` (`0x03C23730` -> `0x092C740B`)**, and **`PLAYER::_BLOCK_PLAYER_ACTIVITY_FLAGS` (`0x028535D0` -> `[0x0A94B7A8]+0x178`)** — all `scrThread`-free and 100% reversible. Keep `MISC::_SET_ALL_SCRIPT_AREAS_DISABLED` (`0x03C1DC60`) only as a fallback because it disables *all* script areas (likely including shops/interiors).

---

## 1. Telling Blips Apart

### 1.1 Critical Correction: `g_CBlipPool` (`0x07BC6828`) vs `rvas.json` `blip_pool` (`0x09E576C8`)

Existing code in `src/trainer.rs:6564-6615` and `config/rvas.json:87` reads `"blip_pool": "0x9e576c8"` with fields `+0x20` (pos), `+0xb0` (flags, `0x0400` = route), `+0xc1` (state), `+0x110` (attached entity). Disassembly proves **`0x09E576C8` is NOT the `CBlip` pool**:
- `0x007BA550` resolves an entity via `entity_from_script_handle` (`0x007BA630`), reads `[ent+0xA0]`/`[ent+0xA4]`, resolves via `0x04F57870`, and indexes `0x09E576C8` (`0x00093D90` also indexes it in a 32 m spatial grid). It is a secondary map-entity/route structure, not the `CBlip` pool used by `MAP::*` natives.
- The **true `CBlip` pool** (`fwBasePool`) is **`g_CBlipPool = 0x07BC6828`**, proven across all core blip engine paths:
  - `blip_lookup_handle` (`0x015446D0`) -> `0x00C1A850` -> `0x00C1A870` -> **`CBlipPool_lookup` (`0x00C1A900`)**, which loads `r8 = [0x07BC6828]`, validates `(flags[idx] & valid_mask) == valid_mask` and generation byte `((flags[idx] >> 24) & 0x7F) == (handle & 0x7F)`, computes `storage + idx * elem_size`, and rejects slots where `byte [CBlip + 0x14A] != 0` (`pending_delete`).
  - `CBlip_ctor` (`0x02A58430..0x02A58495`) encodes handles from `g_CBlipPool`:
    ```
    idx    = (cblip_ptr - pool.storage) / pool.elem_size
    gen    = (pool.flags[idx] >> 24) & 0x7F
    handle = (idx << 8) | gen            // verified: rorx eax, (gen_shifted | idx), 0x18
    ```
  - `CBlipManager_update` (`0x0060A150`), `CBlipManager_clear` (`0x02A56690`), and `0x05856D55..0x05856DAE` all iterate `g_CBlipPool` (`[0x07BC6828]`) using standard `fwBasePool` header offsets:
    - `+0x00`: `storage` (`u64` pointer to contiguous `CBlip` array)
    - `+0x08`: `elem_size` (`u32`)
    - `+0x0C`: `max_count` (`u32`)
    - `+0x10`: `active_count` (`u32`)
    - `+0x28`: `flags` (`u32*`, high byte bits `24..30` = 7-bit generation)
    - `+0x30`: `valid_mask` (`u32`, slot is valid iff `(flags[i] & valid_mask) == valid_mask`, compiled as `andn edx, fl, valid_mask; jnz invalid`)

### 1.2 Verified `CBlip` Struct Layout (`g_CBlipPool` `0x07BC6828` Element)

Every offset below is directly verified by disassembly of `CBlip_ctor` (`0x02A58430`), `CBlip::AddProperty` (`0x013CACE0`), `CBlip::RemoveProperty` (`0x00C1C620`), `CBlip::AddModifier` (`0x00C1BB10`), `CBlip::RemoveModifier` (`0x017F70E0`), `MAP::SET_BLIP_SPRITE` (`0x01544690`), `MAP::GET_BLIP_COORDS` (`0x05E53670`), `HUD::SET_BLIP_SCALE` (`0x044F7DB0`), and the 21 `CBlipProperty` subclasses:

| Offset | Type | Meaning | Binary Evidence |
|---|---|---|---|
| `+0x00` | `u32` | Property SwissTable group count | `0x013CACE0` (`CBlip::AddProperty`), `0x00C1C620` (`RemoveProperty`) |
| `+0x04` | `u32` | Property SwissTable active count | `0x013CACE0` |
| `+0x08` | `void*` | Property SwissTable groups (16-slot, stride `0x210`), keyed by property type ID (`prop->vtable+0x20`); values are refcounted property stacks (`refcount` at `entry+0x10`) | `0x013CACE0`, `0x00C1C620` |
| `+0x10..+0x18` | `atArray` | Property evaluation list | `0x00C1C000` |
| `+0x40` | `u32` | `applied_hashes.capacity` | `0x00C1BB10`, `0x017F70E0` |
| `+0x44` | `u32` | `applied_hashes.count` | `0x00C1BB10`, `0x017F70E0` |
| `+0x48` | `u32*` | **`applied_hashes.data`** — index 0 is base style hash, followed by all currently applied modifier hashes (including `0xB946AEF0` `BLIP_MODIFIER_HIDDEN` when hidden!) | `0x00C1BB10`, `0x017F70E0`, global def table `0x0999AA00` (count `u16` `0x0999AA08`, lookup `0x013CAC80`) |
| `+0x50` | `CBlip*` | Self pointer | `0x02A584FE` |
| `+0x58..+0x70` | `void*[4]` | 4 optional `0x68`-byte animation/pulse sub-structs | `CBlipProperty` `[14]` `0x01AAEFE0` |
| `+0x88` | `u32` | **`primary_style_hash`** — cached base style JOAAT32 hash | `0x02A58430`, `0x00C1BB10`; e.g., `0x4849BA91` co-op player, `0x85C4987B` `BLIP_STYLE_WAYPOINT`, `0x1857A152` `BLIP_STYLE_OBJECTIVE`, `0x318C617C` `BLIP_STYLE_ENEMY`, `0xEC972124` `BLIP_STYLE_PICKUP`, `0xB38A23C0` `BLIP_STYLE_RADIUS` |
| `+0xB0` | `CBlipTarget*` | Polymorphic target object (entity / coords / radius / volume / area) | `vtable+0x28` = `GetCoords` (`0x05E53670`); `vtable+0x68` = `SetScale` (`0x044F7DB0`); entity extraction via `0x05E538F0` + **`0x0534B3E0`** |
| `+0xC0..+0x11B` | `CBlipVisualState` | Inline visual state (`0x00420340` returns `blip + 0xC0`, ctor `0x01FBE3C0`): | |
| `+0xC0` | sub-struct | Blip label/text object | `0x00C1B770` (`blip_set_text_direct`) |
| `+0xF0..+0xFC` | `u32[4]` | 4 RGBA color slots (alpha bytes at `+0xF3/+0xF7/+0xFB/+0xFF`) | `CBlipPropertyAlpha` (`vtable 0x06319D20` -> `0x05967410` -> `0x05967430`) |
| `+0x10C` | `f32` | Max display distance/range (`FLT_MAX` default) | `0x00C1BEF0` |
| `+0x110` | `u32` | **`priority_type_hash`** — blip priority/type hash from global priority table `[0x0999AA58]` (count `[0x0999AA60]`) | `CBlipProperty` `[17]` (`vtable 0x06319F40` -> `0x01586310`) |
| `+0x114` | `u16` | Visual/registration flags (bit 0 = registered `0x02A584C0`; bit 2 = prop `[18]` `0x02A489F0`; bit 4 = high-priority `[0x0999AA8C]`; bit 13 = `0x02A5861E`) | `0x02A584C0`, `0x01586310`, `0x02A5861E` |
| `+0x118` | `u8` | Visual dirty counter | `0x01FBE3C0` |
| `+0x119` | `u8` | **`priority_rank`** (`count - 1 - idx` in `[0x0999AA58]`) | `0x01586310` |
| `+0x11A` | `u8` | **`layer_index`** (from `[0x07BC7E58]+0xBA8`, count `u16` `+0xBB0`) | `0x01586310` |
| `+0x11B` | `u8` | Update phase (`0x80` or alternating `0/1`) | `0x0060A150` |
| `+0x128` | `void*` | **`CBlipSpriteOverride*`** (`{ vtable=0x063161F0, u32 sprite_hash }` at `+0x08`) | `MAP::SET_BLIP_SPRITE` (`0x01544690` -> `0x00C1BA00`) |
| `+0x130` | `void*` | `CBlipTextOverride*` | `0x00C1B770` |
| `+0x138` | `void*` | Pointer from `g_BlipManager+0x640/+0x648` lookup | `CBlipProperty` `[20]` (`vtable 0x0631A590` -> `0x013A2540`) |
| `+0x140` | `u32` | **`blip_handle`** (`(pool_idx << 8) | gen`) | `0x02A58480..0x02A58495` |
| `+0x144` | `u32` | `pool_index` | `0x02A58495` |
| `+0x14A` | `u8` | **`pending_delete`** (`1` = queued for removal; `CBlipPool_lookup` returns `NULL`) | `0x00C1A900` |
| `+0x14B` | `u8` | **`is_initialized`** (`1` = live; `0` = async command queued via `0x00C1B850`) | `0x00C1BB10`, `0x017F70E0` |

**Extracting the attached `CEntity*` from `CBlip + 0xB0` (`CBlipTarget`):**
- `0x05E538F0(target)` calls virtual RTTI check (`target->vtable+0x00`) to confirm the target is an entity target (`CBlipTargetEntity`), then **`0x0534B3E0(target)`** (13 E8 callers, including `0x044F897E` inside `blip_mod_helper`) reads:
  - `idx = dword [target + 0x0C]` (`0x7FFFFFFF` = none, masked by `0x1FFFF`)
  - `type_byte = byte [target + 0x4A]` (`1..4`, decremented to `0..3` to index global pool pointer table **`0x0619B3C0`**):
    - `type_byte == 1` -> `0x0ABBE8C8` (`vehicle_pool`, matches `config/rvas.json:9`)
    - `type_byte == 2` -> `0x0ABB6918` (`ped_pool`, matches `config/rvas.json:8`)
    - `type_byte == 3` -> `0x0ABBE2E8` (`object_pool`, matches `config/rvas.json:10`)
    - `type_byte == 4` -> `0x0ABBE2E8` (`object_pool` / pickups)
  - Validates `(flags[idx] & valid_mask) == valid_mask` and returns `storage + idx * elem_size` (the `CEntity*`).

### 1.3 Live Radar Category Index (`[0x09E24DC0]`)

`CBlipPropertyCategory` (`vtable 0x0619A890`, `OnApply = 0x01B962C0`, `OnRemove = 0x016C32B0`) registers/unregisters every blip handle (`CBlip+0x140`) into the global SwissTable **`g_BlipCategoryMap = [0x09E24DC0]`** (16-slot groups, stride `0x190`, keyed by `u32 category_id`, value = `atArray<u32>` of blip handles).

Disassembly of `MAP::_GET_RADAR_BLIPS_BY_CATEGORY` (`0x044BF400` -> `0x044F5130` -> `0x0226C9C0`) proves it queries **exactly 8 category IDs** into 8 separate output arrays:
- **`0, 1, 2, 3, 4, 5, 6, 0xC (12)`**
- Each lookup (`0x0226C9C0`) filters handles against `0x02A58980(g_BlipManager, handle)` (bitset at `[0x0999ABD0] + 0xB38` = active radar blips).

> **Unverified statically:** Because `game_scarlett_master.exe` is a shipping master build with parStructure/enum strings stripped, the semantic label of each integer in `{0, 1, 2, 3, 4, 5, 6, 0xC}` (e.g., which ID is Story Mission, Side Activity/Stranger, Shop/Service, Player, Law/Enemy, Pickup/Vehicle, etc.) **cannot be read from `.rdata`**. Test **T1** (Section 4.4) dumps every live blip's `(handle, category_id, primary_style_hash, priority_type_hash, sprite_hash, owner_script_hash, world_xyz)` once in-game to lock down the exact mapping in seconds.

### 1.4 Exact Script Ownership Mapping (`g_scr_threads` -> `CGameScriptHandler`)

Every blip created by a game script (`MAP::BLIP_ADD_FOR_*`) is registered as a `CScriptResource_Blip` on that script thread's `CGameScriptHandler`:
- Walk **`g_scr_threads` (`0x09DF7858`, already in `config/rvas.json:123`)** (`atArray<GtaThread*>`).
- For each live `GtaThread*`:
  - `script_hash = *(u32*)(thread + 0x2B8)` (verified in `src/hook.rs:28760` and `GetCurrentGtaScriptHandler` `0x00A54D90`).
  - `handler = *(u64*)(thread + 0x378)` (`CGameScriptHandler*`, verified by `0x00A54D90`).
  - Under `handler + 0x78` critical section (`0x00004B40` / `0x04D9DAB0`, or safely snapshotted on the game thread where scripts are not concurrently mutating), walk the singly-linked resource list starting at `node = *(u64*)(handler + 0x30)` with `next = *(u64*)(node + 0x28)` (verified by `CGameScriptHandler::GetResource` `0x0548F2D0`):
    - **`*(u16*)(node + 0x08) == 0x0010`** -> **`SCRIPT_RESOURCE_BLIP`**
    - **`*(u32*)(node + 0x10)`** -> **`blip_handle`**

This gives an **O(N_threads + N_resources) exact map `blip_handle -> owner_script_hash`** with zero guesswork:
- **Our co-op blips (`COOP_BLIP_RT`):** created via `blip_add_for_entity_res` (`0x029E97C0`) / `blip_add_for_coords_res` (`0x029E9930`) directly on our Rust heap (`Box<ScriptResourceBlip>` in `src/hook.rs:39471-39525`). They are **never** attached to any `GtaThread`, and their handles are directly known in `COOP_BLIP_RT`.
- **Script-owned mission/contact/activity/shop blips:** appear in the `0x0010` resource list of their owning script thread (`owner_script_hash != 0`).
- **Engine/world blips (player arrow, waypoint, pins, cops, static map POIs):** not owned by any script thread (`owner_script_hash == 0`), distinguished by target entity, waypoint pointer/style, and category.

### 1.5 Classification Matrix (How to Tell Every Blip Class Apart)

| Blip Class | Keep Visible in MP? | Deterministic Identification Rules (Evaluated in Order) | Verification Status |
|---|---|---|---|
| **1. Our Co-op Player Blips** | **KEEP** | `handle` is in `COOP_BLIP_RT` active handle set (belt-and-suspenders: also `owner_script_hash == 0` and `primary_style_hash` is `0x4849BA91` or `0xFAAB68A9`). | **Verified** (`src/hook.rs:39471-39525`, `config/rvas.json:231-232`) |
| **2. Local Player's Own Blip** | **KEEP** | `CBlip+0xB0` entity target resolves via `0x05E538F0` + `0x0534B3E0` to `*(u64*)(base + local_player_ped)` (`0x0AB56E38`). | **Verified** (`0x0534B3E0` + `0x0619B3C0` table) |
| **3. Player Waypoint & Map Pins** | **KEEP** | `primary_style_hash == 0x85C4987B` (`BLIP_STYLE_WAYPOINT`), OR `cblip_ptr == *(u64*)(base + 0x09DD7D80)` (`waypoint_blip_ptr`), OR coordinates match `waypoint_pos` (`0x09DD7D60`) / `waypoint_pin_pos` (`0x09DD7DC0`) / `map_marker_pos` (`0x076CFF70`) / `map_pin_alt_pos` (`0x076D4D50`) within `1.0 m`. | **Verified** (`config/rvas.json:38-39,82-84,161-164`; `0x85C4987B` confirmed in `docs/research/vise/NOTES.md`) |
| **4. Story / Mission Markers & Contact Starters** | **HIDE** | Category ID in `MISSION_CATEGORIES` (from `[0x09E24DC0]`), OR `primary_style_hash` in `MISSION_STYLE_HASHES` (e.g., `0x1857A152` `BLIP_STYLE_OBJECTIVE` plus story-contact styles), OR `priority_type_hash` (`+0x110`) in `MISSION_PRIORITY_HASHES`, OR `owner_script_hash` in `MISSION_LAUNCHER_SCRIPTS`. | Mechanism **Verified**; exact category IDs & story-contact hashes **Unverified -> Test T1** |
| **5. Side Activities / Strangers / Random Events** | **HIDE** (configurable; default hide to prevent SP script takeover) | Category ID in `ACTIVITY_CATEGORIES` (from `[0x09E24DC0]`) or activity launcher `owner_script_hash` / style hash. | Mechanism **Verified**; exact IDs/hashes **Unverified -> Test T1** |
| **6. Shops / Services / Venues (Barber, Clothing, Ammu-Nation, Mechanic, Food)** | **KEEP** | Category ID in `SHOP_SERVICE_CATEGORIES` (from `[0x09E24DC0]`) and NOT owned by a mission/activity script. | Mechanism **Verified**; exact IDs **Unverified -> Test T1** |
| **7. Law / Police / Ambient Enemies / Personal Vehicle** | **KEEP** (or policy-driven) | Entity-attached (`0x0534B3E0 != 0`) with non-mission category / non-mission owner script (e.g., cop blip or player vehicle blip). | Mechanism **Verified**; exact IDs **Unverified -> Test T1** |

**Important fallback policy:** If Test T1 shows that story mission markers share a clean dedicated `category_id` in `[0x09E24DC0]` (very likely, given the 8 distinct radar categories `0..6, 0xC`), classification is a single table lookup after the keep-list checks (1–3). If any mission markers also appear under a broader category, the `owner_script_hash` + `primary_style_hash` (`+0x88`) + `priority_type_hash` (`+0x110`) + `sprite_hash` (`+0x128 -> +0x08`) fields give secondary exact discrimination.

---

## 2. Hiding and Restoring Blips

### 2.1 Why `SET_BLIP_DISPLAY` / `SET_BLIP_ALPHA` Do Not Exist in GTA VI

Auditing all 76 `MAP::*` natives in VISE `natives.json` confirms GTA VI migrated from GTA V's imperative `SET_BLIP_DISPLAY(blip, 0)` / `SET_BLIP_ALPHA(blip, 0)` API to RAGE9/RDR2's **modifier-stack architecture** (`MAP::BLIP_ADD_MODIFIER` / `MAP::BLIP_REMOVE_MODIFIER`).

### 2.2 Recommended Mechanism: `BLIP_MODIFIER_HIDDEN` (`0xB946AEF0`)

`joaat("BLIP_MODIFIER_HIDDEN") = 0xB946AEF0` is **hardcoded inside `game_scarlett_master.exe` itself** (4 verified `.text` immediate occurrences):
- **`0x055BE640`** (imm at `0x055BE6D0`): calls `CBlipComponent::AddModifier(comp, sub_id, 0xB946AEF0)` (`0x001ABE80`) to hide an entity's blip.
- **`0x052C6F00`** (imm at `0x052C6F90`): calls `CBlipComponent::RemoveModifier(comp, sub_id, 0xB946AEF0)` (`0x037EB750`) to unhide it.
- **`0x03983990`** (`0x039839BE`) and **`0x05A6ED70`** (`0x05A6EDCD`): engine internal visibility toggles using the same modifier hash.

**Both native implementations are 100% `scrThread`-free and cover all blip types:**
1. **`blip_add_modifier_impl` (`0x044F8BA0`, called by `MAP::BLIP_ADD_MODIFIER` handler `0x044BC2F0` at `0x044BC316`):**
   - Signature: `extern "system" fn(blip_handle: u32, mod_hash: u32) -> u8`
   - Calls `blip_lookup_handle` (`0x015446D0`) -> if `NULL`, returns `0`.
   - Calls `blip_mod_helper` (`0x044F8930(cblip, mod_hash, /*add=*/1)`):
     - Checks if `CBlip+0xB0` is an entity target (`0x05E538F0` + `0x0534B3E0`).
     - If entity-attached and the entity has a `CBlipComponent`, calls **`CBlipComponent::AddModifier` (`0x001ABE80`)**, which both records the modifier on the component AND applies it to the live `CBlip` via `0x00C1BB10` (so the component won't immediately fight our change!).
     - Otherwise falls back to **`blip_add_modifier_direct` (`0x00C1BB10`)**, which handles coords, radius, volume, area, and static location blips (or queues an async command via `0x00C1B850` if `CBlip+0x14B == 0`).
2. **`blip_remove_modifier_impl` (`0x044F88B0`, called by `MAP::BLIP_REMOVE_MODIFIER` handler `0x044BC550` at `0x044BC576`):**
   - Signature: `extern "system" fn(blip_handle: u32, mod_hash: u32) -> u8`
   - **CRITICAL CALLING CONSTRAINT:** Only pass **`mod_hash != 0`** (always `0xB946AEF0`). When `mod_hash == 0`, `0x044F88B0` branches to `GetCurrentGtaScriptHandler` (`0x00A54D90`), which reads `scrThread` TLS and would crash from a non-script hook! When `mod_hash != 0`, it skips `0x00A54D90` completely and mirrors `0x044F8BA0` via `0x044F8930(cblip, mod_hash, /*add=*/0)` -> `CBlipComponent::RemoveModifier` (`0x037EB750`) or `blip_remove_modifier_direct` (`0x017F70E0`).

### 2.3 Comparison With Alternative Hiding Mechanisms

| Mechanism | Addresses | Pros | Cons / Verdict |
|---|---|---|---|
| **`BLIP_MODIFIER_HIDDEN` (`0xB946AEF0`) via `0x044F8BA0` / `0x044F88B0`** | `0x044F8BA0`, `0x044F88B0` | Native engine mechanism; `scrThread`-free; refcounted property stack (`CBlip+0x08`); handles entity `CBlipComponent` AND coords/area blips; non-destructive; exact pre-check via `CBlip+0x44/+0x48`. | **RECOMMENDED.** Verify in Test T2 that `0xB946AEF0` hides on *both* minimap and pause map (and suppresses GPS/legend entry). |
| Direct `CBlipPropertyVisibility` (`[0x07BC7E58]+0x218` minimap bitset + `[0x07C32790]->vt+0x110/+0x118` pause map) | `vtable 0x0631A2B0`, `OnApply 0x01978870`, `OnRemove 0x016C3300` | Directly touches minimap bitset and pause-map UI. | Bypasses `CBlip`'s property SwissTable (`+0x08`) and `CBlipComponent`; next property refresh overwrites it. Use only if Test T2 discovers `BLIP_MODIFIER_HIDDEN` leaves pause-map icons visible. |
| `CBlipPropertyAlpha` (`CBlip+0xF3/+0xF7/+0xFB/+0xFF = 0`) | `vtable 0x06319D20`, `0x05967410` | Visually transparent. | Overwritten on next style/property recalc; invisible blip may still remain clickable/selectable in pause map legend. **Do not use.** |
| `MAP::REMOVE_BLIP` / `blip_destroy_res` (`0x058EF0B0`) | `0x058EF0B0` | Removes blip immediately. | **Destructive & irreversible:** scripts hold the old `blip_handle` and will either never recreate it on MP leave (permanently missing mission markers!) or spam-recreate it every frame. **Do not use.** |
| `MAP::_SET_BLIP_TYPE_ENABLED` (`0x044C2B70` -> `0x044EF100` -> `0x0225FCC0`) | `[0x074F8B28]` (`rdi+0xA0AC0` in `0x0584214D`) | `scrThread`-free. | **Misleading name!** Disassembly of `0x0225FCC0` shows it flips a bit in `[0x074F8B28]+0x20` and pushes only the single highest-priority active entry (`tzcnt` -> `[+0x30]`) to `0x0198C780` — it is a single-active-mode/filter selector, **not** a bulk per-category blip visibility toggle. **Do not use.** |

### 2.4 Exact Restore Guarantee & Polling Strategy

**Why naive hide/restore breaks:** Story scripts routinely create mission blips with `BLIP_MODIFIER_HIDDEN` already attached (e.g., while the player is inside an interior, in combat, or at the wrong time of day). Blindly calling `blip_remove_modifier(h, 0xB946AEF0)` on every mission blip when leaving MP would reveal blips that are supposed to be hidden!

**Exact Restore Protocol:**
1. Maintain `hidden_by_mp: HashSet<u32>` (storing full 32-bit `blip_handle = (idx << 8) | gen`).
2. Before hiding a classified mission/activity blip `cblip` (`handle = *(u32*)(cblip + 0x140)`):
   - Read `count = *(u32*)(cblip + 0x44)` and `ptr = *(u64*)(cblip + 0x48)`.
   - Scan `ptr[0..count.min(64)]` for `0xB946AEF0`:
     - If **already present** AND `!hidden_by_mp.contains(&handle)`: **skip it** (the game itself hid this blip; do NOT add it to `hidden_by_mp`).
     - If **not present**: call `blip_add_modifier_impl(handle, 0xB946AEF0)`. If it returns non-zero (or `0xB946AEF0` is now in `applied_hashes`), insert `handle` into `hidden_by_mp`.
3. **Polling strategy during MP (every 250–500 ms on the game thread):**
   - Scripts may destroy and recreate mission blips when the player crosses zones, time-of-day advances, or entities stream in/out.
   - Because `g_CBlipPool` typically holds only ~100–600 active blips, a full pool scan + `g_scr_threads` resource snapshot takes **< 0.15 ms** on the game thread.
   - Each sweep (e.g., every 15 ticks @ 60 Hz ≈ 250 ms):
     1. Prune `hidden_by_mp`: remove any `h` where `blip_lookup_handle(h) == 0` (the 7-bit generation byte ensures recycled pool slots have a different handle and are safely distinguished!).
     2. Re-snapshot `g_BlipCategoryMap` (`[0x09E24DC0]`) + `g_scr_threads` (`0x09DF7858`) `0x0010` resource map.
     3. Walk `g_CBlipPool` (`[0x07BC6828]`): for every valid, non-`pending_delete` (`+0x14A == 0`) blip that classifies as **HIDE**, apply step 2 above.
     4. *Edge case:* if a script explicitly calls `BLIP_REMOVE_MODIFIER(h, 0xB946AEF0)` on a blip already in `hidden_by_mp`, step 2 sees `0xB946AEF0` missing and immediately re-applies it on the next 250 ms sweep (note: keep `h` in `hidden_by_mp` so it still restores on leave).
4. **On leaving MP (disconnect / toggle off / DLL unload):**
   - Iterate `for h in hidden_by_mp.drain()`:
     - If `blip_lookup_handle(h) != 0`, call `blip_remove_modifier_impl(h, 0xB946AEF0)`.
   - Blips the game hid stay hidden; blips recreated during MP are revealed; blips destroyed during MP are safely skipped.

---

## 3. Blocking Mission Starts

### 3.1 How GTA VI Launches Missions & Activities (Binary Architecture)

Disassembly of `game_scarlett_master.exe` reveals **five distinct layers** involved in mission/activity launching, world triggers, and save state:

#### Mechanism A: `CScriptInstanceManager` & `MISC::_SET_ACTIVITY_TYPE_ENABLED` (Primary Candidate)
GTA VI manages world mission/activity/encounter starters through **`CScriptInstanceManager`** (`0x0A922BF8..0x0A922EC8`) and **`g_ScriptInstancePool` (`0x0A922EC8`)**:
- **`g_ScriptInstancePool` (`0x0A922EC8`)** is a standard `fwBasePool` of active script-launcher instances:
  - `inst + 0x00` (`u32`): instance state (written by `MISC::_SET_INSTANCE_STATE` `0x04A8FFC0` -> `0x0173CD90`).
  - `inst + 0x08` (`[u8; 16]`): 128-bit instance GUID (hashed via `0x05258940`).
  - `inst + 0x50` (`u8`): `enabled` byte (written by `MISC::_SET_INSTANCE_ENABLED` `0x04A8FE80` -> `0x015A47D0` -> `0x015A4820`: `mov [rcx+0x50], dl`).
  - `inst + 0x54` (`u8`): lock/bypass byte checked in `CScriptInstanceManager::Update` (`0x04A9AC30` at `0x04A9AD84`).
  - Handle encoding matches `CBlip` (`(idx << 8) | gen`, verified in `0x01B9B9BA..0x01B9B9EC` and `0x015A47D0`).
- **Activity-type bitset (`0x07BD6178`) & valid type mask (`0x1EFC`):**
  - `0x004DA930(u8 activity_type) -> bool` reads bit `activity_type` from the global bitset at **`0x07BD6178`** (`bt [0x07BD6178 + (t>>5)*4], t`).
  - `0x052D2E40(u8 activity_type) -> bool` (called right before `0x004DA930` inside instance eligibility check `0x02B2D000`) proves the exact set of toggleable `activity_type` IDs:
    ```asm
    0x052D2E40: mov eax, 0x1efc    ; binary 0001_1110_1111_1100 -> bits {2,3,4,5,6,7,9,10,11,12}
    0x052D2E45: cmp cl, 0xd
    0x052D2E48: setb dl
    0x052D2E4B: shrx eax, eax, ecx
    0x052D2E50: and al, dl
    0x052D2E52: ret
    ```
  - **`MISC::_SET_ACTIVITY_TYPE_ENABLED(u8 activity_type, bool enabled)`** (`0x04A8DD10` -> `0x05C491B0` -> **`0x01E44FB0`**) is **100% `scrThread`-free**:
    - Rejects `activity_type < 2` (matching bits 0 & 1 unset in `0x1EFC`).
    - Sets/clears bit `activity_type` in **`0x07BD6178`**.
    - Updates the active-type SwissTable at **`0x0A922DA8`/`0x0A922DB0`**.
    - Iterates all registered script-instance definitions in **`0x0A922BF8`/`0x0A922C00`** (`0xE0`-byte definition records where `byte [def + 0x20] == activity_type`):
      - When **`enabled == false`** (`0x01E45579..0x01E455A1`): checks `0x02B2AD60` (availability) and calls `0x02B29480(guid, activity_type)` to deactivate/remove active instances of that type!
      - When **`enabled == true`** (`0x01E45549..0x01E45577` / `0x01E455A3`): re-registers matching instances into the active list (`0x004DACD0`), **cleanly reversing the disable!**
- **Note on `MISC::_SHUTDOWN_UNAVAILABLE_INSTANCES` (`0x04A95620` -> `0x04A9AC30`):**
  - `0x04A9AC30` iterates `g_ScriptInstancePool` (`0x0A922EC8`) and triggers teardown (`0x02B2DA30` -> `0x013E1ED0`) for unavailable instances, **but** at `0x04A9ADAA..0x04A9AE16` it reads `gs:[0x58]` TLS (`0x06E08B2C`) when `byte [def + 0x20] == 1`. **Do NOT call `0x04A9AC30` directly from a non-script hook** — the game's own script/update loop already evaluates `0x07BD6178` via `0x02B2D000` (`0x02B2D042` / `0x02B2D0D8`).
- **Note on `MISC::_SET_SCRIPT_GLOBAL_FLAG` (`0x04A91170` -> `0x04AA0390`):**
  - `scrThread`-free bitset toggle on **`0x0A922EB0`** (read by `0x00410080` inside `0x02B2B270`/`0x02B2B2F0`/`0x04A9AC48`). Bit meanings are stripped; do not toggle blindly without in-game capture.

#### Mechanism B: `MISC::SET_MISSION_FLAG(bool)` (`0x03E90DF0` -> `0x03E95DE0` -> `g_bOnMission` `0x09E40E38`)
- `0x03E95DE0(bool on_mission)` is **100% `scrThread`-free**: it simply writes `byte [0x09E40E38] = (cl != 0)`.
- `0x09E40E38` has 26 xrefs across the engine and is reset to `0` on session teardown in `0x029DEF70` (at `0x029DF017`, right beside `g_autosave_blocked` `0x09DF77C0`).
- **Important nuance discovered in VISE `natives.json`:** GTA VI `1.0.2.1` has **`MISC::SET_MISSION_FLAG` (`0x37A6A63FE57FA549`)** but **no `GET_MISSION_FLAG` native** (and `on_mission_getter` `0x01903370` has 0 E8 callers in `.text`, meaning engine systems read `[0x09E40E38]` directly via RIP-relative loads).
- **Risk & side effects:** Setting `g_bOnMission = 1` tells C++ engine subsystems (autosave, random events, ambient scenarios, possibly wanted/hospital/respawn behavior) that a mission is active, which **may** suppress mission triggers if launchers check it indirectly, **but** could also alter respawn/save/shop behavior if left set without testing. Must be verified in Test **T3** & **T5** before relying on it alone.

#### Mechanism C: Autosave Blocker (`g_autosave_blocked = 0x09DF77C0`) — Mandatory Save Protection
- **`MISC::_REQUEST_AUTO_SAVE` (`0x04460FB0` -> `0x04481C60`)** and **`autosave_check` (`0x04461180` -> `0x044817F0`)** both immediately test `cmp byte [0x09DF77C0], 0` and abort (returning `0`) when non-zero.
- `0x028BBF90` sets `0x09DF77C0 = 1` alongside `g_ScriptStateMgr` (`0x0A9EC928`); `0x029DF00B` clears it on session reset.
- **Why this is essential:** Holding `byte [0x09DF77C0] = 1` during MP (saving the original byte on join and restoring it on leave) guarantees that **even if a script tries to trigger an autosave while MP state (disabled activities, hidden blips, co-op peds, altered flags) is active, the player's SP save file cannot be overwritten or corrupted.**

#### Mechanism D: `PLAYER::_BLOCK_PLAYER_ACTIVITY_FLAGS` / `_UNLOCK_PLAYER_ACTIVITY_FLAGS` & `EVENT::_SET_SUPPRESS_AMBIENT_EVENTS`
- **`PLAYER::_BLOCK_PLAYER_ACTIVITY_FLAGS(u32 mask)` (`0x044FCBA0` -> `0x0451BEA0` -> `0x028535D0`)** and **`PLAYER::_UNLOCK_PLAYER_ACTIVITY_FLAGS(u32 mask)` (`0x0450A4B0` -> `0x0450D360` -> `0x028535F0`)**:
  - **100% `scrThread`-free:** load `rax = [0x0A94B7A8]` (already in `config/rvas.json:130` as `g_rel_temp_mgr`) and perform `or dword [rax + 0x178], ecx` / `and dword [rax + 0x178], ~ecx`.
  - Cleanly reversible by saving the pre-MP `u32` at `[0x0A94B7A8] + 0x178` (or unlocking only the bits we added). Individual bit meanings are unverified statically -> Test **T3**.
- **`EVENT::_SET_SUPPRESS_AMBIENT_EVENTS(bool)` (`0x03C16390` -> `0x03C23730`)**:
  - **100% `scrThread`-free:** writes `byte [0x092C740B]` (read by `0x01E0A570`). Stops random ambient encounters from firing in MP without touching shops or story state; completely reversible.

#### Mechanism E: `MISC::_SET_ALL_SCRIPT_AREAS_DISABLED(bool)` (`0x03C1A450` -> `0x03C1DC60` -> `0x02365DF0`)
- **100% `scrThread`-free:** writes `byte [0x0751AA90]` (`g_bAllScriptAreasDisabled`), sets dirty flag `byte [0x0AB76D38] = 1`, and resets `dword [0x0AB76BB8] = 0`.
- Checked by `0x0537E620` (4 E8 callers: `0x006D6D40`, `0x006D6DB2`, `0x03C1DC67`, `0x0537E55B` — the script-area query/activation gate `0x0537E550`).
- **High collateral risk:** Script areas (`MISC::*_SCRIPT_AREA*`) are used for **both** mission trigger zones **and** non-mission world zones (shops, interiors, elevators, scenario zones). Disabling *all* script areas will almost certainly disable shops/services too. **Keep as a fallback only** if `CScriptInstanceManager` + `SET_MISSION_FLAG` fail to stop walk-in mission triggers in Test T3.

#### Mechanism F: Script Thread Termination (`TERMINATE_THREAD` `0x03DE0EF0` / `_REQUEST_THREAD_EXIT` `0x044815E0`) — NOT Recommended
- **`SCRIPT::_REQUEST_THREAD_EXIT` (`0x04461290` -> `0x044815E0`, already in `rvas.json` as `terminate_script_thread`)** sets `thread + 0x3A8 = 3` and `thread + 0x39D = 0` (graceful shutdown request).
- **`SCRIPT::TERMINATE_THREAD` (`0x04468B10` -> `0x03DE0EF0`)** immediately invokes `vtable+0x50` on the thread in `[0x098C1848]`.
- **Why NOT to kill mission-launcher / story-director scripts:**
  1. Persistent story controllers (`script_hash_main` `0x5B5EEFFE` and mission-flow/trigger director threads) are started once at session boot and are **not automatically respawned** if terminated — killing them permanently breaks SP story progression until the player reloads a save!
  2. Unlike GTA V (`mission_triggerer_a..d` strings), shipping GTA VI `1.0.2.1` strips script name strings from `.rdata`, so script hashes must be identified by runtime observation (`g_scr_threads` + `g_mission_mgr` `0x07BDBFF0` / `is_real_active_mission_running` in `src/hook.rs:28740-28848`).
  3. **Safe use only:** If a *newly launched* transient story-mission script somehow slips past Mechanisms A+B while in MP (detected via `is_real_active_mission_running()`), issuing a graceful `_REQUEST_THREAD_EXIT` (`0x044815E0`) on *only* that transient mission thread (never on `main` or persistent controllers) is a reasonable emergency failsafe — and even then, only after `g_autosave_blocked` (`0x09DF77C0`) is already `1`.

### 3.2 Safety, Reversibility & Risk Matrix

| Mechanism | `scrThread`-Free? | Reversible on MP Leave? | Save-Corruption Risk | Collateral Impact on Shops / Freeroam | Verdict |
|---|---|---|---|---|---|
| **Pre-join guard (`is_real_active_mission_running`)** | Yes | N/A | **Eliminates** mid-mission MP entry | None | **REQUIRED** |
| **`g_autosave_blocked` (`0x09DF77C0 = 1`)** | Yes (direct byte) | **100%** (restore saved byte) | **Prevents** SP save corruption during MP | None (manual save/SP resumes on leave) | **REQUIRED** |
| **`MISC::_SET_ACTIVITY_TYPE_ENABLED` (`0x01E44FB0`)** on mission/activity subset of `0x1EFC` | **Yes** | **100%** (restore `0x07BD6178` bits via `0x01E44FB0`) | None (with autosave blocked) | **Low** — only disables chosen `activity_type` IDs; shops/freeroam stay intact if shop type is excluded (Test T3/T5) | **PRIMARY** |
| **`MISC::_SET_INSTANCE_ENABLED` (`0x015A47D0`)** on mission slots in `g_ScriptInstancePool` (`0x0A922EC8`) | **Yes** | **100%** (restore `inst+0x50`) | None | **Minimal** — surgical per-instance toggle | **PRIMARY (companion)** |
| **`MISC::SET_MISSION_FLAG` (`0x03E95DE0` -> `0x09E40E38`)** | **Yes** | **100%** (restore saved byte) | Low (blocks autosave too; restore on leave) | **Medium** — may affect ambient events, respawn, or some shops; verify in Test T3 & T5 | **SECONDARY (test in T3/T5)** |
| **`EVENT::_SET_SUPPRESS_AMBIENT_EVENTS` (`0x03C23730` -> `0x092C740B`)** | **Yes** | **100%** (restore saved byte) | None | **Low** — suppresses random world events only | **RECOMMENDED** |
| **`PLAYER::_BLOCK_PLAYER_ACTIVITY_FLAGS` (`0x028535D0` / `0x028535F0`)** | **Yes** | **100%** (unlock added bits) | None | Unknown until bitmask mapped in Test T3 | **OPTIONAL (test in T3)** |
| **`MISC::_SET_ALL_SCRIPT_AREAS_DISABLED` (`0x03C1DC60`)** | **Yes** | **100%** (set `false`) | None | **High** — disables all script areas including shops/interiors | **FALLBACK ONLY** |
| **`SCRIPT::TERMINATE_THREAD` (`0x03DE0EF0`) on launcher scripts** | Yes | **NO** (launcher does not restart) | **High** (soft-locked SP flow) | Breaks SP until reload | **DO NOT USE** |

---

## 4. Recommendation: Step-by-Step Algorithm & Verified Addresses

### 4.1 State Struct (`MpMissionBlocker`)

Keep all MP suppression state in one game-thread-owned struct (so disconnect, crash-guard, or DLL unload can cleanly unwind every change):

```rust
struct MpMissionBlocker {
    active: bool,
    // Saved pre-MP state for exact restoration:
    saved_autosave_blocked: u8,         // 0x09DF77C0
    saved_mission_flag: u8,             // 0x09E40E38 (if enabled)
    saved_suppress_ambient: u8,         // 0x092C740B
    saved_activity_type_mask: u32,      // 0x07BD6178 (bits in 0x1EFC we disabled)
    disabled_activity_types: Vec<u8>,   // exact types we turned off via 0x01E44FB0
    disabled_instances: Vec<(u32, u8)>, // (instance_handle, prev_enabled) via 0x015A47D0
    // Blip suppression state:
    hidden_by_mp: HashSet<u32>,         // full 32-bit blip handles we applied 0xB946AEF0 to
    last_sweep_tick: u64,
}
```

### 4.2 Step-by-Step Lifecycle Algorithm (Game Thread Only)

#### Phase 0 — Pre-Join Guard (Before Entering MP)
1. Call existing `is_real_active_mission_running(base, rvas)` (`src/hook.rs:28740-28848`).
2. If true, refuse MP join with a HUD message: *"Finish or quit the active mission before joining multiplayer."* (Prevents mid-mission script state from leaking into MP or being corrupted.)

#### Phase 1 — On MP Join (`enter_mp`)
1. **Lock autosave:**
   - `saved_autosave_blocked = *(u8*)(base + 0x09DF77C0)`
   - `*(u8*)(base + 0x09DF77C0) = 1`
2. **Block mission & activity starts:**
   - Read current enabled bitset `cur = *(u32*)(base + 0x07BD6178)` (or call `get_activity_type_enabled(t)` `0x004DA930`).
   - For each `t` in `MP_BLOCKED_ACTIVITY_TYPES` (subset of `{2, 3, 4, 5, 6, 7, 9, 10, 11, 12}` confirmed by Test T3):
     - If `(cur & (1 << t)) != 0`, call `set_activity_type_enabled(t, 0)` (`0x01E44FB0`) and push `t` to `disabled_activity_types`.
   - Suppress ambient events: save `*(u8*)(base + 0x092C740B)`, call `set_suppress_ambient_events(1)` (`0x03C23730`).
   - *(If Test T3 confirms `SET_MISSION_FLAG` is needed and safe for shops/respawn)*: save `*(u8*)(base + 0x09E40E38)`, call `set_mission_flag(1)` (`0x03E95DE0`).
3. **Run an immediate blip sweep** (Phase 2, step 2) so all mission blips disappear on the very first MP frame.
4. Set `active = true`.

#### Phase 2 — Periodic MP Tick (`tick_mp`, every ~15 game ticks / 250 ms)
1. **Re-assert save guard:** if `*(u8*)(base + 0x09DF77C0) == 0`, set it back to `1`.
2. **Blip sweep:**
   - **Prune vanished handles:** retain only `h` in `hidden_by_mp` where `blip_lookup_handle(h) != 0` (`0x015446D0`).
   - **Build lookup sets (all read-only on game thread):**
     - `coop_handles`: active handles from `COOP_BLIP_RT`.
     - `local_ped = *(u64*)(base + 0x0AB56E38)`.
     - `waypoint_ptr = *(u64*)(base + 0x09DD7D80)`.
     - `cat_by_handle`: read `[0x09E24DC0]` SwissTable buckets for categories `{0, 1, 2, 3, 4, 5, 6, 0xC}` (or query via `0x0226C9C0` — direct read of `[0x09E24DC0]` is read-only and zero-allocation!).
     - `owner_by_handle`: walk `g_scr_threads` (`0x09DF7858`) -> `GtaThread+0x378` -> `handler+0x30` resource list (`type == 0x0010` -> `handle` at `+0x10`, `script_hash` at `GtaThread+0x2B8`).
   - **Walk `g_CBlipPool` (`pool = *(u64*)(base + 0x07BC6828)`):**
     - For `i in 0..pool.max_count`:
       - Skip if `(pool.flags[i] & pool.valid_mask) != pool.valid_mask`.
       - `cblip = pool.storage + i * pool.elem_size`.
       - Skip if `*(u8*)(cblip + 0x14A) != 0` (`pending_delete`).
       - `handle = *(u32*)(cblip + 0x140)`.
       - **Keep-list checks (never hide):**
         1. `coop_handles.contains(&handle)` -> continue.
         2. `cblip == waypoint_ptr || *(u32*)(cblip + 0x88) == 0x85C4987B` -> continue.
         3. Target entity (`0x05E538F0(cblip+0xB0)` -> `0x0534B3E0`) == `local_ped` -> continue.
       - **Mission/activity classification:**
         - Check `cat_by_handle.get(&handle)` against `HIDE_CATEGORIES` (populated from Test T1), OR `*(u32*)(cblip + 0x88)` (`primary_style_hash`) against `HIDE_STYLE_HASHES`, OR `*(u32*)(cblip + 0x110)` (`priority_type_hash`) against `HIDE_PRIORITY_HASHES`, OR `owner_by_handle.get(&handle)` against `HIDE_SCRIPT_HASHES`.
         - If not classified as mission/activity -> continue.
       - **Already-hidden check (`CBlip+0x44/+0x48`):**
         - Scan `hashes[0..count]` for `0xB946AEF0`.
         - If present -> continue (either we already hid it, or the game hid it).
       - **Hide:**
         - Call `blip_add_modifier_impl(handle, 0xB946AEF0)` (`0x044F8BA0`).
         - If returned non-zero, `hidden_by_mp.insert(handle)`.
3. **Mission-instance watchdog (optional, if `g_ScriptInstancePool` per-instance mode is used):**
   - Walk `g_ScriptInstancePool` (`[0x0A922EC8]`) for newly spawned mission instances where `*(u8*)(inst + 0x50) != 0` and disable via `set_instance_enabled(handle, 0)` (`0x015A47D0`), recording `(handle, 1)` in `disabled_instances`.

#### Phase 3 — On MP Leave / Disconnect / Unload (`leave_mp`)
1. If `!active`, return.
2. **Restore blips (exact):**
   - For `h` in `hidden_by_mp.drain()`:
     - If `blip_lookup_handle(h) != 0`, call `blip_remove_modifier_impl(h, 0xB946AEF0)` (`0x044F88B0`).
3. **Re-enable mission & activity launchers:**
   - For `(h, prev)` in `disabled_instances.drain()`:
     - Call `set_instance_enabled(h, prev)` (`0x015A47D0`).
   - For `t` in `disabled_activity_types.drain()`:
     - Call `set_activity_type_enabled(t, 1)` (`0x01E44FB0`).
   - Restore `set_suppress_ambient_events(saved_suppress_ambient)` (`0x03C23730`).
   - *(If `SET_MISSION_FLAG` was set)*: restore `set_mission_flag(saved_mission_flag)` (`0x03E95DE0`).
4. **Restore autosave last (after all game state is back to normal):**
   - `*(u8*)(base + 0x09DF77C0) = saved_autosave_blocked`.
5. Set `active = false`.

---

### 4.3 Verified Address & Function Table (`game_scarlett_master.exe` 1.0.2.1)

Every entry below was verified directly in `game_scarlett_master.exe` via Capstone disassembly and E8-call / RIP-relative cross-reference scan.

#### A. Blip Globals & Functions

| Symbol / Role | Native Name & Hash | Handler RVA | Impl / Global RVA | E8-Call / Xref Verification | `scrThread`-Free? | Signature / Type |
|---|---|---|---|---|---|---|
| **`g_CBlipPool`** | *(engine global)* | — | **`0x07BC6828`** | Loaded by `0x00C1A900` (`CBlipPool_lookup`), `0x02A58430` (`CBlip_ctor`), `0x0060A150`, `0x05856D55` | Yes (read) | `fwBasePool*` (`CBlip` pool) |
| **`g_BlipManager`** | *(engine global)* | — | **`0x0999ABD0`** | Loaded by `0x00C1A840`, `0x05856CF6` | Yes (read) | `CBlipManager*` (`+0xB38` radar bitset) |
| **`g_BlipCategoryMap`** | *(engine global)* | — | **`0x09E24DC0`** | Loaded by `0x044F5143`, `0x01B962C0` (`OnApply`), `0x016C32B0` (`OnRemove`) | Yes (read) | `SwissTable<u32, atArray<u32>>*` |
| `g_BlipStyleDefTable` | *(engine global)* | — | **`0x0999AA00`** (`u16` cnt `0x0999AA08`) | Lookup `0x013CAC80`, used by `0x00C1BB10` | Yes (read) | Style/modifier def array |
| `g_BlipPriorityTable` | *(engine global)* | — | **`0x0999AA58`** (cnt `0x0999AA60`) | Used by `0x01586310` (`CBlipProperty` `[17]`) | Yes (read) | Priority hash table |
| `BLIP_MODIFIER_HIDDEN` | *(JOAAT32 hash)* | — | **`0xB946AEF0`** (imm32) | 4 `.text` hits: `0x039839BE`, `0x052C6F90`, `0x055BE6D0`, `0x05A6EDCD` | N/A | `const u32 = 0xB946_AEF0` |
| **`blip_lookup_handle`** | *(already in `rvas.json:1032`)* | — | **`0x015446D0`** | 15+ E8 callers (`0x044F8BAB`, `0x044F88BB`, `0x0154469F`, ...) -> `0x00C1A850` -> `0x00C1A870` -> `0x00C1A900` | **Yes** | `fn(handle: u32) -> *mut CBlip` |
| **`blip_add_modifier_impl`** | `MAP::BLIP_ADD_MODIFIER` (`0x662D364ABF16DE2F`) | `0x044BC2F0` | **`0x044F8BA0`** | 1 E8 caller `0x044BC316`; calls `0x015446D0` -> `0x044F8930` (`0x001ABE80`) / `0x00C1BB10` | **Yes** | `fn(handle: u32, mod_hash: u32) -> u8` |
| **`blip_remove_modifier_impl`** | `MAP::BLIP_REMOVE_MODIFIER` (`0xB059D7BD3D78C16F`) | `0x044BC550` | **`0x044F88B0`** | 1 E8 caller `0x044BC576`; calls `0x015446D0` -> `0x044F8930` (`0x037EB750`) / `0x017F70E0` | **Yes iff `mod_hash != 0`** | `fn(handle: u32, mod_hash: u32) -> u8` |
| `blip_add_modifier_direct` | *(inner helper)* | — | `0x00C1BB10` | 15+ E8 callers (`0x001ABEB9`, `0x00508B75`, ...) | **Yes** | `fn(cblip: u64, mod_hash: u32, ...) -> u8` |
| `blip_remove_modifier_direct` | *(inner helper)* | — | `0x017F70E0` | 15+ E8 callers (`0x00508ABF`, ...) | **Yes** | `fn(cblip: u64, mod_hash: u32) -> u8` |
| `CBlipTarget_is_entity` | *(inner helper)* | — | **`0x05E538F0`** | Called by `0x044F8974` before `0x0534B3E0` | **Yes** | `fn(target: u64) -> u64` |
| `CBlipTarget_get_entity` | *(inner helper)* | — | **`0x0534B3E0`** | 13 E8 callers (`0x044F897E`, `0x0226D203`, ...); uses pool ptr table `0x0619B3C0` | **Yes** | `fn(target: u64) -> *mut CEntity` |
| `get_radar_blips_by_cat` | `MAP::_GET_RADAR_BLIPS_BY_CATEGORY` (`0x85C1827BF34DD7A0`) | `0x044BF400` | `0x044F5130` -> `0x0226C9C0` | Disassembled `0x044F5130` (queries `0..6, 0xC`) & `0x0226C9C0` | **Yes** | Reference for reading `[0x09E24DC0]` directly |
| `g_scr_threads` | *(already in `rvas.json:123`)* | — | **`0x09DF7858`** | Used by `src/hook.rs:28760`; `GtaThread+0x2B8` = `script_hash`, `+0x378` = `CGameScriptHandler*` (`0x00A54D90`), `handler+0x30` = resource list (`0x0548F2D0`, `type 0x0010` = blip) | Yes (read) | `atArray<GtaThread*>` |

#### B. Mission-Blocking & Save-Guard Globals & Functions

| Symbol / Role | Native Name & Hash | Handler RVA | Impl / Global RVA | E8-Call / Xref Verification | `scrThread`-Free? | Signature / Type |
|---|---|---|---|---|---|---|
| **`g_autosave_blocked`** | *(checked by `MISC::_REQUEST_AUTO_SAVE` `0x84760FFBBA83E5AF`)* | `0x04460FB0` | **`0x09DF77C0`** | Checked by `0x04481C60` (1 E8 caller `0x04460FCE`) and `0x044817F0` (1 E8 caller `0x0446119E`); reset at `0x029DF00B` | **Yes** | `u8` (`1` = autosave blocked) |
| **`g_ActivityTypeEnabledBits`** | *(checked by `0x004DA930`)* | — | **`0x07BD6178`** | Read by `0x004DA930` (4 E8 callers: `0x004DA8C7`, `0x01E44FDF`, `0x02B2D042`, `0x02B2D0D8`); valid mask `0x1EFC` in `0x052D2E40` | **Yes** | `u32[]` bitset (bits `2..7, 9..12`) |
| **`set_activity_type_enabled`** | `MISC::_SET_ACTIVITY_TYPE_ENABLED` (`0xE92A63AAFC1B8176`) | `0x04A8DD10` (`-> 0x05C491B0`) | **`0x01E44FB0`** | 1 E8 caller `0x01747362` (tail-jumped from `0x05C491B0`); updates `0x07BD6178`, `0x0A922DA8`/`0x0A922DB0`, and instances in `0x0A922BF8`/`0x0A922C00` | **Yes** | `fn(activity_type: u8, enabled: u8)` |
| **`g_ScriptInstancePool`** | *(engine global)* | — | **`0x0A922EC8`** | Used by `0x015A47D0`, `0x0173CD90`, `0x0213BED0`, `0x01B9B9BA`, `0x04A9AC30` | Yes (read) | `fwBasePool*` (`inst+0x50` = enabled) |
| **`set_instance_enabled`** | `MISC::_SET_INSTANCE_ENABLED` (`0x82C5FC3BCF4C3D2F`) | `0x04A8FE80` | **`0x015A47D0`** | 1 E8 caller `0x04A8FEAA` -> `0x015A4820` (`mov [inst+0x50], dl`) | **Yes** | `fn(inst_handle: u32, enabled: u8)` |
| `set_instance_state` | `MISC::_SET_INSTANCE_STATE` (`0xDC187D6CAD049810`) | `0x04A8FFC0` | `0x0173CD90` | 1 E8 caller `0x04A8FFE6` | **Yes** | `fn(inst_handle: u32, state: u32)` |
| **`g_bOnMission`** | *(written by `MISC::SET_MISSION_FLAG`)* | — | **`0x09E40E38`** | 26 exe xrefs; reset at `0x029DF017` | **Yes** | `u8` (`1` = on mission) |
| **`set_mission_flag`** | `MISC::SET_MISSION_FLAG` (`0x37A6A63FE57FA549`) | `0x03E90DF0` | **`0x03E95DE0`** | 1 E8 caller `0x03E90E17` | **Yes** | `fn(on_mission: u8)` |
| **`set_suppress_ambient_events`** | `EVENT::_SET_SUPPRESS_AMBIENT_EVENTS` (`0xE2FA57BA011ABD92`) | `0x03C16390` | **`0x03C23730`** (writes `0x092C740B`) | 1 E8 caller `0x03C163B7`; getter `0x01E0A570` (caller `0x02519D77`) | **Yes** | `fn(suppress: u8)` |
| `block_player_activity_flags` | `PLAYER::_BLOCK_PLAYER_ACTIVITY_FLAGS` (`0xCB97AF87361838B0`) | `0x044FCBA0` (`-> 0x0451BEA0`) | **`0x028535D0`** | ORs `ecx` into `[0x0A94B7A8]+0x178` (`g_rel_temp_mgr`) | **Yes** | `fn(mask: u32)` |
| `unlock_player_activity_flags` | `PLAYER::_UNLOCK_PLAYER_ACTIVITY_FLAGS` (`0xC0A47B91D6754971`) | `0x0450A4B0` (`-> 0x0450D360`) | **`0x028535F0`** | ANDs `~ecx` into `[0x0A94B7A8]+0x178` | **Yes** | `fn(mask: u32)` |
| `set_all_script_areas_disabled` *(fallback only)* | `MISC::_SET_ALL_SCRIPT_AREAS_DISABLED` (`0x0888FECCDB7E6084`) | `0x03C1A450` | `0x03C1DC60` (`-> 0x02365DF0`, writes `0x0751AA90`) | 1 E8 caller `0x03C1A477`; getter `0x0537E620` (4 E8 callers: `0x006D6D40`, `0x006D6DB2`, `0x03C1DC67`, `0x0537E55B`) | **Yes** | `fn(disabled: u8)` |
| `request_thread_exit` *(failsafe only)* | `SCRIPT::_REQUEST_THREAD_EXIT` (`rvas.json` `terminate_script_thread`) | `0x04461290` | `0x044815E0` | 1 E8 caller `0x044612B3`; sets `thread+0x3A8 = 3`, `thread+0x39D = 0` | **Yes** | `fn(thread_id: u32)` |

---

### 4.4 Unverified Items & In-Game Verification Plan

Everything below **cannot** be determined from static analysis of the stripped master executable and must be confirmed with targeted in-game tests before shipping:

| ID | Unverified Item | Concrete In-Game Test Procedure | Pass / Expected Outcome |
|---|---|---|---|
| **T1** | Exact semantic labels for the 8 radar category IDs (`0, 1, 2, 3, 4, 5, 6, 0xC`) in `g_BlipCategoryMap` (`[0x09E24DC0]`), and runtime story-mission `primary_style_hash` (`+0x88`) / `priority_type_hash` (`+0x110`) / `owner_script_hash` (`GtaThread+0x2B8`) values. | Load an SP freeroam save with at least 1 story mission marker, 1 side activity, 1 shop, 1 waypoint, and 1 co-op peer blip active. Run a one-shot diagnostic hotkey on the game thread that walks `g_CBlipPool` (`0x07BC6828`), cross-references `[0x09E24DC0]` and `g_scr_threads` (`0x09DF7858`) `0x0010` resources, and logs `(handle, cat_id, style_hash, prio_hash, prio_rank, sprite_hash, owner_script_hash, attached_ent, world_xyz)` to file. Match coordinates against the pause map legend. | Produces the exact `HIDE_CATEGORIES`, `SHOP_SERVICE_CATEGORIES`, `HIDE_STYLE_HASHES`, and `HIDE_SCRIPT_HASHES` constants. |
| **T2** | Whether `BLIP_MODIFIER_HIDDEN` (`0xB946AEF0`) via `0x044F8BA0` / `0x044F88B0` hides blips on **both** the minimap AND the pause map (including legend list & GPS auto-snapping), and cleanly restores them without side effects. | Pick one story-mission blip handle from T1. Call `blip_add_modifier_impl(h, 0xB946AEF0)`. Check minimap, open pause map, check legend. Then call `blip_remove_modifier_impl(h, 0xB946AEF0)` and re-check both. Also verify a blip that *already* had `0xB946AEF0` in `CBlip+0x44/+0x48` stays untouched. | Blip vanishes from both minimap and pause map immediately on add, and reappears identically on remove. *(If pause map still shows an icon, investigate `CBlipPropertyVisibility` `0x01978870` / `[0x07C32790]->vt+0x110`.)* |
| **T3** | Which bits in `0x1EFC` (`{2, 3, 4, 5, 6, 7, 9, 10, 11, 12}`) correspond to story missions vs side activities vs shops in `MISC::_SET_ACTIVITY_TYPE_ENABLED` (`0x01E44FB0`), and whether disabling them (+ optionally `SET_MISSION_FLAG(1)` `0x03E95DE0` / `PLAYER::_BLOCK_PLAYER_ACTIVITY_FLAGS` `0x028535D0`) stops walking into a story mission marker from starting the mission. | Stand 20 m outside a story mission trigger. First dump `*(u32*)(base + 0x07BD6178)` and live `g_ScriptInstancePool` (`0x0A922EC8`) entries. Disable types in `0x1EFC` one group at a time via `0x01E44FB0(t, 0)` and walk directly into the mission trigger zone / interact prompt. Repeat with `SET_MISSION_FLAG(1)` if needed. Then re-enable via `0x01E44FB0(t, 1)` (and `SET_MISSION_FLAG(0)`), step out and back into the trigger. | Mission does **not** start while disabled; after re-enabling on leave, walking into the trigger launches the mission normally. |
| **T4** | Script blip recreation & entity stream-in resilience. | With MP suppression active, teleport 2 km away from a story mission marker and teleport back, advance in-game clock by 12 hours, and switch interiors. Observe whether any mission blip reappears for > 250 ms. | Polling sweep catches recreated/streamed-in blips within 250 ms and leaves zero leaked handles in `hidden_by_mp`. |
| **T5** | Shop/service preservation & freeroam integrity during MP. | With MP suppression active (exact config from T1–T3), walk into a clothing store, barber, weapon shop, and vehicle mod shop, verify their blips stay visible, and confirm player death/respawn and wanted level work normally. | Shops remain visible and usable; if `SET_MISSION_FLAG(1)` breaks shops or respawn, drop `SET_MISSION_FLAG` and rely on `CScriptInstanceManager` + `EVENT::_SET_SUPPRESS_AMBIENT_EVENTS`. |
| **T6** | Autosave blocking & save integrity across MP join -> play -> leave. | Note timestamp of latest SP autosave. Join MP (confirm `*(u8*)(base + 0x09DF77C0) == 1`), perform an action that normally triggers autosave (e.g., buy item / change outfit), confirm no autosave writes. Leave MP (confirm `0x09DF77C0` restored to `0`), verify mission blips return, start a story mission, and confirm SP save loads cleanly after restart. | Zero autosaves during MP; SP story progression and saves remain 100% intact after leaving MP. |
