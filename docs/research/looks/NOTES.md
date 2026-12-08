# Looks for co-op: dressing a ped that is not the player, fitting a car (GTA VI Xbox 1.0.2.1)

Task 2dfe5758, written for the co-op looks task (529f3af3). Static analysis of
`game_scarlett_master.exe` (PE timestamp 1794606036, SizeOfImage 0x0B06D000); the game was not run.

How sure each statement is:

- **in game**: someone saw it work in the game (the person, or Kerosene's logs on the same build).
- **static**: read from the disassembly; the instructions are quoted in the evidence appendix (E*, P*, G, N).
- **unproven**: an inference. The in-game test plan (section 7) says how to settle it.

Files here:

- `NOTES.md`: this file.
- `rvas-proposed.json`: proposed rvas.json keys, each with a native hash or signature and a comment. The real rvas files are untouched.
- `verify_looks.py`: re-finds every RVA on the exe and regenerates the evidence appendix. See section 8.

## 1. Answers

### Q1. Can a non-player ped be dressed item by item, or only by outfit?

**Item by item: yes, statically**, through the same call the trainer's Wardrobe already uses on the player.

- **The call.** `apply_metaped_item_direct` (0x019E4E60) takes a `CPed*` (P1). Its core, 0x02778520, only checks preconditions on that ped (P2).
- **No player check.** Neither function reads `local_player_ped`. Neither does any function they call directly (scan G). The same holds for the outfit and removal paths.
- **In game so far:**
  - The chain works on the local player: the person confirmed Wardrobe works. Wardrobe goes through `step_metaped_item_queue` (`src/hook.rs:22143`), then `invoke_apply_metaped_item_ped` (`src/hook.rs:22095`), then 0x019E4E60.
  - On an NPC or a co-op copy: **unproven** until test T1.
- **Requirements, from P2:**
  - The ped has a draw handler (`[ped+0x28] != 0`) and a MetaPed object (`get_ped_metaped_data` on `ped+0x9C`).
  - The item belongs to the ped's MetaPed type (gender/skeleton). The trainer's queue already validates this.
  - The item record's +0x3D8 must equal the core's 5th argument, which 0x019E4E60 passes as 0. The trainer's rvas calls this offset `outfit_record_token_off`; reading it as "not held by an outfit request still in flight" is an interpretation.
  - Fewer than 24 requests are pending on that ped, and fewer than 256 in the global queue.
- **Outfit path, also fine for any ped.** `stream_and_apply_metaped_outfit` (0x02797AE0, P5) turns any pooled ped into a pool handle and passes the game's own callbacks. There is no script callback anywhere in it.
- **What failed for Kerosene was a different path.** Their failure (`research/wardrobe/NOTES.md`, "the dress call doesn't dress") came from the look-inventory natives: `_FETCH_OUTFIT_COLLECTION_KITS_ASYNC` and `_ADD_INVENTORY_ITEM_TO_PED`. Those need the calling script's context (P12), so a plugin can't use them. Their 0x01CF4740 only puts headphones back (P10). Neither is the direct item path, which Kerosene never tried.

### Q2. How to read a car's preset and paint (to send) and apply them (to the copy)?

Everything lives in the car's **mod component**, `get_veh_mod_comp(*(u32*)(veh+0x9C))` = 0x04E68150 (E6), which is null for a car that has none.

**The component's fields:**

| Field | Offset | Notes |
|---|---|---|
| kit | +0x2E0 | u32 |
| current preset | +0x2E4 | u32, 0 = none |
| fitted item count | +0x304 | u32 |
| fitted item pointers | +0x308 | each item's hash is at +0x20 |
| an item's slot | `*(u32*)(*(u64*)(item+0x10)+0x0C)` | (E9, E11, E12, E15, E16) |

**Paint and livery are items too.** Each is the item fitted in its paint or livery slot:

| Slot | rvas key | Hash |
|---|---|---|
| primary paint | `veh_paint_cat_primary` | 0xFDB508CB |
| secondary paint | `veh_paint_cat_secondary` | 0x96853611 |
| tertiary paint | `veh_paint_cat_tertiary` | 0x5A3D8325 |
| trim | `veh_paint_cat_trim` | 0x32A87BF6 |
| Livery | (`veh_mod_categories`) | 0x805D8F10 |

So "kit + preset + fitted item hashes" is the whole look.

**Read (static):**
- `kit = *(u32*)(comp+0x2E0)` and `preset = *(u32*)(comp+0x2E4)`.
- Then `for i in 0..*(u32*)(comp+0x304) { items.push(*(u32*)(items_ptr[i]+0x20)) }`, with `items_ptr = *(u64*)(comp+0x308)`.
- No allocation and no game call besides the leaf accessor.
- The trainer's current reader (`read_vehicle_looks`, `src/hook.rs:2792`) gets the same items slot by slot through `get_veh_mod_by_cat`, but it never reads the preset or the kit.

**Apply on the copy, in this order (static; in game for the native shapes):**

1. Skip the car while `get_veh_mod_comp(ecs) == 0`. The mod and preset functions don't null-check it (E4, E5, E15).
2. If the preset is not 0 and differs from the copy's +0x2E4: call `veh_apply_preset_native(&handle16, preset)` = 0x04ABD8E0, the inner of `_APPLY_VEHICLE_PRESET_BY_HASH` (E14, E15).
   - This sets the kit and the preset, removes fitted items the preset doesn't have, and fits the preset's items.
   - Kerosene saw this work in game (`research/vehicles/NOTES.md`).
3. Diff the fitted lists, then fit what is missing and remove what the friend doesn't have:
   - Missing on the copy: `veh_add_mod_item_native(&h, item)` 0x04ABE000.
   - Extra on the copy: `veh_remove_mod_item_native(&h, item)` 0x04AA5360.
   - Fitting an item replaces whatever was in its slot (0x03D1E560 removes first).
4. Nothing else. Paint and livery came with the items.

### What this changes in today's co-op code (for 529f3af3)

1. **Crash risk.** `apply_vehicle_looks` (`src/hook.rs:2830`) calls `veh_add_mod_item_native` without checking the mod component.
   - That native passes a null component on to 0x03D1E490 → 0x03D1E560, whose first access is `[comp+0x304]` (E4, E8, E9).
   - A copy car without the component would fault as soon as one received item is valid. Guard with `get_veh_mod_comp`.
2. **The "livery byte" is not a livery.** `veh_get_livery_byte` 0x04AB43E0 and `veh_set_livery_byte` 0x04AA3BB0 are the inners of the natives VISE names `VEHICLE::_GET_AUTOPILOT_ACTIVE` / `_SET_AUTOPILOT_ACTIVE` (N, E19).
   - They read and write byte +0xBC of an object hanging off ECS column 0x11.
   - Nothing in the exe ties them to the livery. The livery travels in the fitted items (slot 0x805D8F10).
   - Stop sending it and stop writing it on the copy. Keep it under "suspect" until a test says otherwise.
3. **No preset or kit is sent.** Parts outside the copy's kit do not fit (Kerosene, in game). Send `kit` and `preset` and apply the preset first.
4. **Parts the friend removed stay on the copy.** The apply only adds. Remove the extras (step 3 above).
5. **Clothes:** the co-op path re-applies the outfit, then queues every item 1.5 s later (`apply_coop_peer_looks`, `src/hook.rs:3115`). That is the recommended path.
   - Whether an outfit re-apply clears items the friend took off is **unproven** (T2).
   - If it doesn't: strip their categories with `metaped_remove_categories` (0x027AB720, any ped, P6) before re-queuing.

## 2. Natives: how the trainer calls them, and how to find a new one

- **Today.** The trainer has no hash resolver. A `*_native` key in rvas.json holds the RVA of the native's **inner** function. The trainer calls it directly:
  - signature: `extern "system" fn(*const ScriptHandle /*16 bytes*/, u32, ...)`;
  - for example `veh_add_mod_item_native` (`src/hook.rs:2830`).
- **Handler shape (E1, E2).** `handler(ctx)`:
  - `ctx+0x10` is the argument count; args are 8-byte cells at `*ctx`, and a 16-byte handle takes two cells.
  - The handler takes the recursive lock 0x0AAD44E0 (`call 0x4B40`, E3), loads the cells into C arguments, calls the inner, and releases the lock (`jmp 0x4D9DAB0`).
  - When the count is negative, it first stores its own hash at `*args` (`movabs rcx, <hash>; mov [rax], rcx`) and then carries on.
- **The lock.** The trainer skips it. That works in practice: its native calls run from the game's main-thread hook. `native_lock_acquire` / `native_lock_release` are proposed only as a fallback (rvas-proposed.json).
- **New native.** `python -I verify_looks.py native 0x<hash>` finds the 8-byte hash in .text and takes the function holding it from .pdata (that's the handler). It then lists the handler's calls; the call that is not the lock is the inner. Block N shows it for every native used here.
- **VISE's map.** `profiles/natives.1.0.2.1.json` (VISE) gives the handler RVA. It matched our exe for every native checked here (block N, and the 17 checked during the research).

## 3. Goal (a): clothes on a ped that is not the player

### Candidate paths, ranked

| # | Path | Functions (our exe) | Any ped? | Plugin-safe? | Verdict |
|---|---|---|---|---|---|
| 1 | Direct item apply through the trainer's queue (`enqueue_metaped_item_for_ped`, `src/hook.rs:2880`) | `build_metaped_item_handle_12b` 0x01A67930 (P3), `request_metaped_handle_stream` 0x007A0E80, `is_metaped_handle_loaded` 0x019E4DD0 (P4), `apply_metaped_item_direct` 0x019E4E60 (P1, P2) | yes (static, G) | yes: zeroed delegates are skipped (P1) | **Recommended** for pieces |
| 2 | Outfit apply (`apply_metaped_outfit_for_ped`, `src/hook.rs:18247`) | `lookup_metaped_outfit` 0x0075E940, `stream_and_apply_metaped_outfit` 0x02797AE0 (P5) | yes (pool handle of any ped) | yes: game-owned callbacks | **Recommended** as the base layer |
| 3 | Take pieces off | `metaped_remove_categories` 0x027AB720 (P6, P7), `remove_shop_item_by_cat` 0x03E99E20 (P8, `_REMOVE_OUTFIT_KIT_FROM_PED`) | yes | yes | Use for removals |
| 4 | Look-inventory natives (Kerosene's first try) | `_FORCE_APPLY_OUTFIT_FROM_COLLECTION_TO_PED` → 0x02772770 fill; `_FETCH_OUTFIT_COLLECTION_KITS_ASYNC` → 0x027993D0 build; `_ADD_INVENTORY_ITEM_TO_PED` → 0x027782F0 → 0x019E4E60 | yes | **no**: build and apply look up the calling script's context through 0x01C17700 (P12), which a hook thread doesn't have (Kerosene: null faults) | Rejected |
| 5 | 0x01CF4740 "re-dress" (RESURRECT_PED, warp into vehicle) | Kerosene's signature, unique on our exe | yes | yes | Rejected: only re-applies the headphones category 0xBCC9A791 (P10, Kerosene in game) |

Note on row 4: 0x027782F0, the last step of the look-inventory path, ends in the same 0x019E4E60 (P13). The direct path is what that script machinery reduces to, minus the script context.

### Argument layouts (as the trainer already calls them)

- `build_metaped_item_handle_12b(out: *mut [u8;12], item: u32, metaped_type: u8, variation: u32)` (P3) writes:

  | Byte | Value |
  |---|---|
  | `h[0..4]` | item |
  | `h[4..8]` | variation |
  | `h[8]` | `(type<<4)+1` |
  | `h[9]` | 0 |
  | `h[0xA]` | LOD mask, default 3 |
  | `h[0xB]` | 0xFF |

  The trainer then sets the LOD mask to 0x0F for the local player, or with `metaped_set_handle_lod_mask` for other peds.
- `apply_metaped_item_direct(ped: *mut CPed, h12: *const [u8;12], mode: u8, extra: u64, del_a: *const [u8;32], del_b: *const [u8;32]) -> bool` (P1):
  - Both delegate pointers must be valid. They are copied with a 32-byte load, so never pass null; pass zeroed 32-byte buffers.
  - `{ctx, invoke, copy, destroy}`: B's `invoke` is called on failure only if it is non-null.
  - `mode` is the trainer's `metaped_apply_replace_flag` (`src/hook.rs:2376`): 2 = replace for an item in non-stack mode, 1 otherwise.
  - Returns true when queued, not when drawn.
- `stream_and_apply_metaped_outfit(token: *mut u32, ped: *mut CPed, mode: u32, outfit12: *const [u8;12], detail: u8, filter: *const ...)` (P5). The trainer passes `mode 2`, detail 2 for the local player and 0 otherwise.
- `metaped_remove_categories(ped: *mut CPed, cats: *const { data: *const u32, count: u32, pad: u32 }, removed_out: *mut ..., flags: u8)` (P6):
  - `flags 0` = the ped's default from 0x04E59150 +0x2A.
  - The trainer uses 1 and Kerosene uses 0x1D.
- MetaPed parts on any ped (read side, P7). They hang off `get_ped_metaped_data(ecs)` (0x00FE83B0):

  | Field | Location |
  |---|---|
  | count | +0x160 |
  | blocks of 3 parts | +0x168 |
  | part i | `blocks[i/3] + (i%3)*0x28` |
  | item hash | `*(*(part)+0x50)` |
  | category | `*(*(part)+0x54)` |

  This is what `read_equipped_metaped_parts` (`src/hook.rs:21902`) walks.

### Requirements (P2)

- The ped is spawned and has a draw handler (`[ped+0x28]`). Right after spawning it may not: the trainer's 1.5 s delay before queuing items covers this.
- The item's MetaPed type matches the ped's. A co-op copy uses the friend's own model, so it matches.
- The item is streamed: the queue waits up to 90 ticks on `is_metaped_handle_loaded`.
- The ped has fewer than 24 pending applies. The queue does one item per tick after streaming, so it stays far below.
- No script context needed.

### Risks

- **Mismatched type.** The trainer's skeleton check rejects it (counted as "Skip"). Calling 0x019E4E60 around the queue loses that check.
- **Stale copy.** A copy destroyed between queuing and applying: the queue resolves `target_ped` again and checks it in the ped pool before applying (`src/hook.rs:22143`). Keep it that way.
- **Removal.** Items the friend took off: see 1, point 5.

### Recommended path and fallback

- **Recommended (today's co-op shape):** `apply_metaped_outfit_for_ped(copy, outfit)`, then after about 1.5 s, `enqueue_metaped_item_for_ped(copy, item, var)` for each item.
- **Fallback, if T1 shows item applies don't take on NPCs:** outfit only, plus `metaped_remove_categories` for pieces the friend took off.

## 4. Goal (b): a car's paint, preset, livery and parts

### Data model (static)

- **Mod component** = ECS column 0x1E of a vehicle id:
  - `get_veh_mod_comp` 0x04E68150 (E6);
  - `veh_has_mod_comp` 0x05301D10 (E7);
  - Kerosene's `get_veh_mod_comp_any` 0x04E681D0 (E20) goes through the per-archetype table and gives the same component.
  - All return 0 when the car has no component.
- **Shop data:** three indexes share one entry base, `veh_shop_data_base` 0x0AB83EC0. An entry is the base + a u32 offset, with +0x19 == 1 meaning valid and +0x20 = hash.
  - item store 0x0AB83EB8 (existing key `g_veh_shop_item_store`, E8);
  - preset store 0x0A922F18 (E15): a preset's +0x28 is the model hash64 it belongs to, and its kit is `[[preset+0x10]+0x10]`;
  - kit store 0x0A922F20 (E18, E21): a kit's +0x2C is the preset count, +0x30 the preset pointers.
- **The kit's slots, not the fitted parts:** `veh_get_available_categories` (0x03816DB0, E21).

### Candidate paths, ranked

| # | Path | Functions | Outside the shop? | Verdict |
|---|---|---|---|---|
| 1 | Preset + fitted-item diff (section 1, Q2) | read: component +0x2E0/+0x2E4/+0x304/+0x308; apply: `veh_apply_preset_native` 0x04ABD8E0, `veh_add_mod_item_native` 0x04ABE000, `veh_remove_mod_item_native` 0x04AA5360 | yes (static: no shop or player gate in 0x03D1E490 / 0x03D1E560 / 0x03D1E200 / 0x03815BE0, G). In game: Kerosene's preset apply, and the trainer's Customs paint on your own car | **Recommended** |
| 2 | Per-slot read and fit (today's code) | `veh_get_available_categories` + `get_veh_mod_by_cat` 0x01244DC0 (E12, E21), or `veh_get_mod_in_slot_native` 0x04AB35E0 (E13); fit with 0x04ABE000 | yes | Fallback if reading the component directly ever misreads. No preset, no removals |
| 3 | Native-array versions | `_GET_MOD_ITEMS_ON_VEHICLE` 0x04AB04A0 (E11), `_GET_POSSIBLE_PRESETS_FOR_VEHICLE` 0x04AAC8C0 (E17) | yes | Not needed: they fill script arrays; read the component, or call `get_veh_kit_preset_items` 0x03816A40 (E18) |
| 4 | Livery byte | `veh_get_livery_byte` / `veh_set_livery_byte` | n/a | **Drop** (1, point 2) |
| 5 | `SET_VEHICLE_MOD_KIT` (0x3A33F4F946FA55EE) to set the kit | inner 0x04A9CCF0 → 0x03D45FF0 | n/a | Not a kit setter: it takes a small index (> 0 or -1) and writes component +0x518 (byte) and +0x51C (float) (E23). Don't use for the kit |

**Kerosene's "mod items only work in the mod shop" is not supported by the code:**
- 0x04ABE000 only resolves the car and its component before tail-jumping (E4).
- 0x03D1E490 needs only the item to be in the shop item store (E8).
- 0x03D1E560 has no reference to a shop, a menu or the player (G); it reads the fitted list and fits.

The likely cause of their failure is the component or the call shape, not the location.

### Read (to send)

```text
ecs   = *(u32*)(veh + 0x9C)                     // rvas offsets.ped_entity_id
comp  = get_veh_mod_comp(ecs)                   // 0x04E68150; skip the car if 0
kit   = *(u32*)(comp + 0x2E0)
preset= *(u32*)(comp + 0x2E4)                   // 0 = none
n     = *(u32*)(comp + 0x304); arr = *(u64*)(comp + 0x308)
items = [ *(u32*)(arr[i] + 0x20) for i in 0..n ]
slot(i) = *(u32*)( *(u64*)(arr[i] + 0x10) + 0x0C )   // only if the receiver wants (slot,item) pairs
```

Read on the game's main thread: the component is changed there, and the list can be reallocated while a part is fitted. Optional: list the presets the copy's current kit allows with `get_veh_kit_preset_items(ecs, &arr)` (0x03816A40), then free the array with the trainer's `copy_and_free_engine_u32_array` (E18, E22).

### Apply (on the copy)

```text
comp = get_veh_mod_comp(ecs_copy); if comp == 0 -> retry later (component may come with streaming), give up after N tries
if preset != 0 && *(u32*)(comp+0x2E4) != preset: veh_apply_preset_native(&h16, preset)   // 0x04ABD8E0
re-read the copy's fitted list
for item in friend.items not in copy.items: veh_add_mod_item_native(&h16, item)        // 0x04ABE000
for item in copy.items not in friend.items: veh_remove_mod_item_native(&h16, item)     // 0x04AA5360
```

What the code guarantees (E15):
- A preset that doesn't belong to the copy's model is ignored silently: it must equal `[[veh+0x20]+0x60]`.
- Applying the preset the car already has is a no-op that returns success (0x03815E48), unless bit 0x02 of component +0x4E9 is set.

If the friend's car has **no preset** but a kit:
- The copy, same model, most likely has the same default kit. **Unproven**: T6 compares the two kits.
- If they differ, the only kit setter found is 0x03D452C0 (component, kit hash). It looks the kit up in the kit store, returns on an unknown hash (E16), and is called only by preset apply and one other caller.
- Calling it alone is **unproven**; don't use it until T6 says it is needed.

### Risks

- **Null component.** The mod and preset functions don't check it (E4, E5, E15). Always guard.
- **Items not in the copy's kit.** They don't fit, and nothing reports it. Apply the preset first; compare after a re-read, and stop retrying after a few tries (the co-op code already gives up after 5).
- **The car is a remote copy.** Nothing in these functions syncs to other machines (G lists only shop stores and a pending-change manager, 0x092E1398), so this is local only, as wanted.
- **Threading.** The trainer calls inners without the native lock. If a crash ever shows up inside 0x03D1E560 while the game's own scripts tune the same car, take `native_lock_acquire(base+0x0AAD44E0)` around the calls (E1, E3).

### Recommended path and fallback

- **Recommended:** path 1.
- **Fallback:** path 2 (today's slot-by-slot fit) with the component guard added. Without the preset it may leave parts unfitted when the kits differ.

## 5. Kerosene's claims, checked on our exe

| Claim | Our exe | Status |
|---|---|---|
| Mod-item natives F8D9.. / BAF4.. / 5F92.. resolve to these handlers | handlers 0x04A7E390 / 0x04A8CF40 / 0x04A82780 → inners 0x04ABE000 / 0x04AA5360 / 0x04AB35E0 (N) | confirmed |
| They "do nothing outside the mod shop" | No shop/player gate in the chain (E4, E8, E9, G); they need the mod component (no null check) | **not supported**; the component is the requirement |
| 0x04E681D0 / 0x01244DC0 involved | 0x04E681D0 = mod component accessor (E20), 0x01244DC0 = item in a slot (E12, trainer `get_veh_mod_by_cat`) | confirmed |
| `_APPLY_VEHICLE_PRESET_BY_HASH` 0x6641A3E95C5A9BCF works | handler 0x04A7E950 → 0x04ABD8E0 → 0x03815BE0 sets kit, preset, parts (N, E14-E16) | confirmed statically; in game per Kerosene |
| `_GET_POSSIBLE_PRESETS_FOR_VEHICLE` 0xC16C62D9131B10A7 works | handler 0x04A85620 → 0x04AAC8C0 → 0x03816A40, presets of the current kit (N, E17, E18) | confirmed |
| MetaPed removal 0x027AB720 | signature matches, any CPed (P6) | confirmed |
| Look-inventory fill 0x02772770 | matches (P9); the path needs script context (P12) | confirmed, not usable |
| Re-dress 0x01CF4740 (signature given), used by RESURRECT_PED 0x02963850 | signature unique; called at 0x029639D2, also from 0x01628D2C; headphones category only (P10, P11) | confirmed; not a re-dress |
| Other signatures (0x0526E340, 0x00FE83B0, 0x01AD8D40, 0x01AD8A60, 0x027993D0, 0x0384FD20) | all match byte for byte (P9) | confirmed |

## 6. Upstream menyoo-dx12 v3.3.3 key names, matched on our exe

Upstream ships only the names (`upstream-new-rvas-keys.txt`, values blanked). Their changelog says car paint, mods and plates, and MetaPed outfits, sync to other players through "direct component walks" and the MetaPed item queue. That matches paths 1/1 above. The names below are matched **by what the function does**; upstream's values are unknown.

| Upstream key | Our exe | Confidence |
|---|---|---|
| `get_veh_mod_comp` | 0x04E68150 (E6) | high (same role) |
| `veh_mod_comp_kit_hash_off` / `_installed_count_off` / `_installed_arr_off` / `veh_mod_item_hash_off` | 0x2E0 / 0x304 / 0x308 / 0x20 | high |
| `apply_veh_mod_item_by_hash` | 0x03D1E490 (E8) | high |
| `veh_mod_comp_apply_item` | 0x03D1E560 (E9) | high |
| `remove_veh_mod_item_by_hash` | 0x03D1E200 (E10) | high |
| `get_veh_kit_preset_items` / `_inner` | 0x03816A40 / 0x03816A70 (E18) | high |
| `get_veh_visual_comp` | maybe 0x04E24670 (ECS column 0x11, E19) | low |
| `get_veh_installed_mods`, `get_veh_installed_mod_cats`, `get_veh_mod_kit_hash`, `has_veh_mod_tag`, `veh_mod_comp_find_attr`, `veh_mod_comp_remove_item`, `veh_plate_*`, `get_veh_plate_data` | not identified (not needed: the fields are read directly) | none |
| `ped_wardrobe_item_count_off` / `_chunk_ptrs_off` / `_slot_stride` / `_item_hash_off` / `_cat_hash_off` | probably 0x160 / 0x168 / 0x28 / 0x50 / 0x54 of the MetaPed object (P7) | medium (`_container_off` unknown) |
| `g_metaped_item_catalogs`, `metaped_lookup_item_inner`, `metaped_is_protected_cat`, `inv_*` | not identified; `inv_*` belongs to the inventory/script path (row 4 of section 3) | none |

## 7. In-game test plan

Logs go to `TidesTrainer.log` in the trainer folder (`crate::larp_hold::log`, `src/larp_hold.rs:69`). That logger adds `[Tide's Trainer] ` and the co-op messages carry it too, so the lines read `[Tide's Trainer] [Tide's Trainer] Co-op: ...`. The tests only use menu items that exist today; T4-T6 need task 529f3af3's code and say what that code should log.

**T1: item by item on an NPC (settles Q1).**
1. Stand next to an NPC of the same gender as your character.
2. Player > Wardrobe > Outfits & More > Clothing Part Saver & Transfer > `Inspect Current Ped Clothes`.
3. `Copy All Inspected -> Clipboard`.
4. `Apply Clipboard -> Nearest NPC (N)`.

Expected:
- The tag `MetaPed Queue / Applied` reads `Q:N | OK:a | Skip:b`. Then Q drops to 0 and OK rises by about N.
- The NPC wears your pieces within a few seconds.
- This path writes no log line; the counters are the evidence.

If it fails:
- OK rises but nothing changes on the NPC: the apply was accepted but not drawn. Report it; the fallback is outfit only.
- Skip rises by N: wrong gender, or the NPC was not drawable.

**T2: co-op copy, a piece taken off.**
1. Two players, co-op on. The friend takes off a hat (Wardrobe).

Expected:
- Log: `Co-op: dressing a player (outfit 0x..., N items)` with N one lower.
- The copy no longer wears the hat. If it still does, an outfit re-apply does not clear extra items: add `metaped_remove_categories` (section 3).

**T3: mod items outside the shop (settles Kerosene's claim).**
1. On a street car, away from any mod shop: Vehicles > Customs, pick a primary paint.

Expected:
- Toast `Painted vehicle: <name>`, and the car repaints.
- Then Vehicles > Dynamic LSC Vehicle Mods > `Scan Current Vehicle Mod Slots`, then `1-Click Max Out Vehicle (LSC Full Upgrade)`: parts appear.

This exercises `veh_add_mod_item_native` (0x04ABE000) outside a shop.

**T4: preset and fitted list on the copy (needs 529f3af3).** Suggested log lines for that code:
- Sender: `Co-op: my car kit 0x<kit> preset 0x<preset> parts <n>`.
- Receiver: `Co-op: fitting a player's car (kit 0x.., preset 0x.., parts n): component 0x<ptr|0>, preset now 0x.., missing m, extra e`.

Steps:
1. The friend's car has a preset and some Customs parts.
2. The friend changes the paint.

Expected:
- The receiver line shows the same preset, then `missing 0 extra 0` on the next try.
- The copy repaints.
- `component 0x0` on every try means the copy has no mod component: report it, it decides whether the copy must be spawned differently.

**T5: the livery byte.** With 529f3af3's logging, log `veh_get_livery_byte` for your own car while you change the Livery slot in Customs.
- If the byte doesn't follow the livery, the "suspect" entry is confirmed: remove it from co-op.
- Do **not** write it on a car with a driver.

**T6: kits without a preset.** Spawn the same model twice (the copy and a fresh spawn), with 529f3af3's logging of +0x2E0/+0x2E4.
- Expected: same kit, preset 0.
- If the kits differ, 0x03D452C0 becomes a candidate; test it alone on a spawned car before using it in co-op.

## 8. How to re-check

```text
cd menyoo-dx12-src/docs/research/looks
python -I verify_looks.py check                       # PASS expected
python -I verify_looks.py excerpts --write            # regenerate the appendix
python -I verify_looks.py native 0xF8D9720AB9633C40   # any native hash -> handler and inner
python -I verify_looks.py sig 0x04E68150              # a unique byte signature for a function
```

`check` does four things:
1. Confirms the exe is build 1.0.2.1.
2. Re-finds every RVA in `rvas-proposed.json` (native hash → handler → inner, a unique signature, or first bytes).
3. Compares the `existing` ones with the real `rvas.json`, read only.
4. Fails if any RVA named in this file or in the JSON is missing from the disassembly blocks below.

The script adds `re-tools/pylib` (capstone, pefile) to its own path; `LOOKS_PYLIB`, `LOOKS_EXE` and
`LOOKS_RVAS` override the defaults. It reads the exe and rvas.json only, and writes nothing but this file's
appendix. Only `asm` blocks count as quotes; the pseudo-code blocks above don't.

## Evidence appendix

Generated from the exe by `verify_looks.py`. Each heading states what the excerpt shows. `; ...` marks skipped instructions.

<!-- evidence:begin (generated by `python -I verify_looks.py excerpts --write`; do not edit by hand) -->

Executable: `game_scarlett_master.exe`, PE timestamp 1794606036, SizeOfImage 0x0B06D000 (1.0.2.1 as expected).

#### N. Native handlers: the inner call and the hash stored in the error stub

```asm
; VEHICLE::_ADD_MOD_ITEM_TO_VEHICLE 0xF8D9720AB9633C40 -> handler 0x04A7E390
0x04a7e3c1: e8 3a fc 03 00                 call     0x4abe000
0x04a7e3d7: 48 b9 40 3c 63 b9 0a 72 d9 f8  movabs   rcx, 0xf8d9720ab9633c40
; VEHICLE::_REMOVE_MOD_ITEM_FROM_VEHICLE 0xBAF45734DD937C4E -> handler 0x04A8CF40
0x04a8cf71: e8 ea 83 01 00                 call     0x4aa5360
0x04a8cf87: 48 b9 4e 7c 93 dd 34 57 f4 ba  movabs   rcx, 0xbaf45734dd937c4e
; VEHICLE::_GET_CURRENT_MOD_ITEM_IN_SLOT_ON_VEHICLE 0x5F92584040AFFA8B -> handler 0x04A82780
0x04a827b1: e8 2a 0e 03 00                 call     0x4ab35e0
0x04a827d0: 48 b9 8b fa af 40 40 58 92 5f  movabs   rcx, 0x5f92584040affa8b
; VEHICLE::_APPLY_VEHICLE_PRESET_BY_HASH 0x6641A3E95C5A9BCF -> handler 0x04A7E950
0x04a7e981: e8 5a ef 03 00                 call     0x4abd8e0
0x04a7e997: 48 b9 cf 9b 5a 5c e9 a3 41 66  movabs   rcx, 0x6641a3e95c5a9bcf
; VEHICLE::_GET_POSSIBLE_PRESETS_FOR_VEHICLE 0xC16C62D9131B10A7 -> handler 0x04A85620
0x04a85652: e8 69 72 02 00                 call     0x4aac8c0
0x04a85668: 48 b9 a7 10 1b 13 d9 62 6c c1  movabs   rcx, 0xc16c62d9131b10a7
; VEHICLE::_GET_MOD_ITEMS_ON_VEHICLE 0xA94B764BC661FD57 -> handler 0x04A844F0
0x04a84522: e8 79 bf 02 00                 call     0x4ab04a0
0x04a84538: 48 b9 57 fd 61 c6 4b 76 4b a9  movabs   rcx, 0xa94b764bc661fd57
; VEHICLE::_GET_PURCHASABLE_PAINT_RGB 0xCC9674C536710C5C -> handler 0x04A858D0
0x04a858ff: e8 7c 81 02 00                 call     0x4aada80
0x04a8591f: 48 b9 5c 0c 71 36 c5 74 96 cc  movabs   rcx, 0xcc9674c536710c5c
; VEHICLE::SET_VEHICLE_MOD_KIT 0x3A33F4F946FA55EE -> handler 0x04A93DF0
0x04a93e21: e8 ca 8e 00 00                 call     0x4a9ccf0
0x04a93e37: 48 b9 ee 55 fa 46 f9 f4 33 3a  movabs   rcx, 0x3a33f4f946fa55ee
; VEHICLE::_GET_AUTOPILOT_ACTIVE 0xF15B520E5BC58EDA -> handler 0x04A81EE0
0x04a81f0e: e8 cd 24 03 00                 call     0x4ab43e0
0x04a81f2e: 48 b9 da 8e c5 5b 0e 52 5b f1  movabs   rcx, 0xf15b520e5bc58eda
; VEHICLE::_SET_AUTOPILOT_ACTIVE 0xBA00E44BE991C666 -> handler 0x04A8E440
0x04a8e475: e8 36 57 01 00                 call     0x4aa3bb0
0x04a8e48b: 48 b9 66 c6 91 e9 4b e4 00 ba  movabs   rcx, 0xba00e44be991c666
; PED::_REMOVE_OUTFIT_KIT_FROM_PED 0xD91AA37E72B91618 -> handler 0x03E8F1D0
0x03e8f201: e8 1a ac 00 00                 call     0x3e99e20
0x03e8f217: 48 b9 18 16 b9 72 7e a3 1a d9  movabs   rcx, 0xd91aa37e72b91618
; PED::RESURRECT_PED 0x74639FCA8E43717C -> handler 0x04BD5550
0x04bd557e: e8 1d ec 00 00                 call     0x4be41a0
0x04bd5594: 48 b9 7c 71 43 8e ca 9f 63 74  movabs   rcx, 0x74639fca8e43717c
; MISC::_FORCE_APPLY_OUTFIT_FROM_COLLECTION_TO_PED 0x445E49C55E96BD9E -> handler 0x03E84630
0x03e8466a: e8 f1 f2 02 00                 call     0x3eb3960
0x03e8468a: 48 b9 9e bd 96 5e c5 49 5e 44  movabs   rcx, 0x445e49c55e96bd9e
; MISC::_FETCH_OUTFIT_COLLECTION_KITS_ASYNC 0x7CB2C44217AD78A0 -> handler 0x03E840E0
0x03e8410b: e8 40 1d 03 00                 call     0x3eb5e50
0x03e84128: 48 b9 a0 78 ad 17 42 c4 b2 7c  movabs   rcx, 0x7cb2c44217ad78a0
; INVENTORY::_ADD_INVENTORY_ITEM_TO_PED 0xCB938A84ADA7AA53 -> handler 0x03E829C0
0x03e829f9: e8 12 67 03 00                 call     0x3eb9110
0x03e82a16: 48 b9 53 aa a7 ad 84 8a 93 cb  movabs   rcx, 0xcb938a84ada7aa53
```

#### G. Player gate scan: globals touched by the apply functions (direct callees included)

```asm
; local_player_ped = 0x0ab56e38; 'hit' would mean the function or a direct callee reads it
0x019e4e60 apply_metaped_item_direct: 1 direct callees; local_player_ped not referenced
    globals read by the function itself: none
0x02778520 MetaPed apply core: 8 direct callees; local_player_ped not referenced
    globals read by the function itself: 0x07895ad8, 0x07895adc, 0x07895ae0, 0x07895ae8, 0x07895af0, 0x078996f8, 0x078996fc, 0x07899700, 0x07899708, 0x07899710, 0x0abbe7c0, 0x0abbef44
0x02797ae0 stream_and_apply_metaped_outfit: 1 direct callees; local_player_ped not referenced
    globals read by the function itself: 0x0abb6918
0x027ab720 metaped_remove_categories: 3 direct callees; local_player_ped not referenced
    globals read by the function itself: none
0x03d1e490 apply_veh_mod_item_by_hash: 1 direct callees; local_player_ped not referenced
    globals read by the function itself: 0x0ab83eb8, 0x0ab83ec0
0x03d1e560 veh_mod_comp_apply_item: 10 direct callees; local_player_ped not referenced
    globals read by the function itself: 0x092e1398
0x03d1e200 remove_veh_mod_item_by_hash: 7 direct callees; local_player_ped not referenced
    globals read by the function itself: 0x092e1398, 0x0ab83eb8, 0x0ab83ec0
0x03815be0 veh preset apply: 15 direct callees; local_player_ped not referenced
    globals read by the function itself: 0x0a922f18, 0x0a922f30, 0x0ab83ec0
```

#### E1. `_ADD_MOD_ITEM_TO_VEHICLE` handler 0x04A7E390: args = 16-byte vehicle handle (cells 0-1) + item (cell 2); lock 0x0AAD44E0 around the inner call

```asm
0x04a7e390: 56                             push     rsi
0x04a7e391: 57                             push     rdi
0x04a7e392: 48 83 ec 38                    sub      rsp, 0x38
0x04a7e396: 83 79 10 00                    cmp      dword ptr [rcx + 0x10], 0
0x04a7e39a: 48 89 ce                       mov      rsi, rcx
0x04a7e39d: 78 35                          js       0x4a7e3d4
0x04a7e39f: 48 8d 3d 3a 61 05 06           lea      rdi, [rip + 0x605613a]   ; -> 0x0aad44e0
0x04a7e3a6: 48 89 f9                       mov      rcx, rdi
0x04a7e3a9: e8 92 67 58 fb                 call     0x4b40
0x04a7e3ae: 48 8b 06                       mov      rax, qword ptr [rsi]
0x04a7e3b1: 48 8d 4c 24 20                 lea      rcx, [rsp + 0x20]
0x04a7e3b6: c5 f8 10 00                    vmovups  xmm0, xmmword ptr [rax]
0x04a7e3ba: 8b 50 10                       mov      edx, dword ptr [rax + 0x10]
0x04a7e3bd: c5 f8 29 01                    vmovaps  xmmword ptr [rcx], xmm0
0x04a7e3c1: e8 3a fc 03 00                 call     0x4abe000
0x04a7e3c6: 48 89 f9                       mov      rcx, rdi
0x04a7e3c9: 48 83 c4 38                    add      rsp, 0x38
0x04a7e3cd: 5f                             pop      rdi
0x04a7e3ce: 5e                             pop      rsi
0x04a7e3cf: e9 dc f6 31 00                 jmp      0x4d9dab0
0x04a7e3d4: 48 8b 06                       mov      rax, qword ptr [rsi]
0x04a7e3d7: 48 b9 40 3c 63 b9 0a 72 d9 f8  movabs   rcx, 0xf8d9720ab9633c40
0x04a7e3e1: 48 89 08                       mov      qword ptr [rax], rcx
0x04a7e3e4: eb b9                          jmp      0x4a7e39f
```

#### E2. `_APPLY_VEHICLE_PRESET_BY_HASH` handler 0x04A7E950 (same shape: handle + preset)

```asm
0x04a7e950: 56                             push     rsi
0x04a7e951: 57                             push     rdi
0x04a7e952: 48 83 ec 38                    sub      rsp, 0x38
0x04a7e956: 83 79 10 00                    cmp      dword ptr [rcx + 0x10], 0
0x04a7e95a: 48 89 ce                       mov      rsi, rcx
0x04a7e95d: 78 35                          js       0x4a7e994
0x04a7e95f: 48 8d 3d 7a 5b 05 06           lea      rdi, [rip + 0x6055b7a]   ; -> 0x0aad44e0
0x04a7e966: 48 89 f9                       mov      rcx, rdi
0x04a7e969: e8 d2 61 58 fb                 call     0x4b40
0x04a7e96e: 48 8b 06                       mov      rax, qword ptr [rsi]
0x04a7e971: 48 8d 4c 24 20                 lea      rcx, [rsp + 0x20]
0x04a7e976: c5 f8 10 00                    vmovups  xmm0, xmmword ptr [rax]
0x04a7e97a: 8b 50 10                       mov      edx, dword ptr [rax + 0x10]
0x04a7e97d: c5 f8 29 01                    vmovaps  xmmword ptr [rcx], xmm0
0x04a7e981: e8 5a ef 03 00                 call     0x4abd8e0
0x04a7e986: 48 89 f9                       mov      rcx, rdi
0x04a7e989: 48 83 c4 38                    add      rsp, 0x38
0x04a7e98d: 5f                             pop      rdi
0x04a7e98e: 5e                             pop      rsi
0x04a7e98f: e9 1c f1 31 00                 jmp      0x4d9dab0
0x04a7e994: 48 8b 06                       mov      rax, qword ptr [rsi]
0x04a7e997: 48 b9 cf 9b 5a 5c e9 a3 41 66  movabs   rcx, 0x6641a3e95c5a9bcf
0x04a7e9a1: 48 89 08                       mov      qword ptr [rax], rcx
0x04a7e9a4: eb b9                          jmp      0x4a7e95f
```

#### E3. Native lock: acquire 0x00004B40 (recursive, owner thread id) and release 0x04D9DAB0

```asm
0x00004b40: 41 57                          push     r15
0x00004b42: 41 56                          push     r14
0x00004b44: 56                             push     rsi
0x00004b45: 57                             push     rdi
0x00004b46: 55                             push     rbp
0x00004b47: 53                             push     rbx
0x00004b48: 48 83 ec 28                    sub      rsp, 0x28
0x00004b4c: 8b 69 1c                       mov      ebp, dword ptr [rcx + 0x1c]
0x00004b4f: 48 8b 19                       mov      rbx, qword ptr [rcx]
0x00004b52: 65 48 8b 04 25 58 00 00 00     mov      rax, qword ptr gs:[0x58]
0x00004b5b: 48 89 ce                       mov      rsi, rcx
0x00004b5e: 48 8b 00                       mov      rax, qword ptr [rax]
; ...
0x04d9dab0: 48 8b 01                       mov      rax, qword ptr [rcx]
0x04d9dab3: ff 49 10                       dec      dword ptr [rcx + 0x10]
0x04d9dab6: 75 2a                          jne      0x4d9dae2
0x04d9dab8: 49 b8 00 00 00 00 ff ff ff ff  movabs   r8, 0xffffffff00000000
0x04d9dac2: 44 8d 48 ff                    lea      r9d, [rax - 1]
0x04d9dac6: 48 89 c2                       mov      rdx, rax
0x04d9dac9: 4d 09 c1                       or       r9, r8
0x04d9dacc: f0 4c 0f b1 09                 lock cmpxchg qword ptr [rcx], r9
0x04d9dad1: 48 39 c2                       cmp      rdx, rax
0x04d9dad4: 75 ec                          jne      0x4d9dac2
0x04d9dad6: f7 c2 fe ff ff ff              test     edx, 0xfffffffe
0x04d9dadc: 0f 85 6e c1 27 fb              jne      0x19c50
0x04d9dae2: c3                             ret      
```

#### E4. 0x04ABE000 = trainer `veh_add_mod_item_native`: vehicle from handle (0x00D35050), ECS id +0x9C, mod component 0x04E68150, tail-jump to 0x03D1E490 with NO null check of the component

```asm
0x04abe000: 56                             push     rsi
0x04abe001: 48 83 ec 30                    sub      rsp, 0x30
0x04abe005: 48 8b 01                       mov      rax, qword ptr [rcx]
0x04abe008: 48 8b 49 08                    mov      rcx, qword ptr [rcx + 8]
0x04abe00c: 48 89 44 24 20                 mov      qword ptr [rsp + 0x20], rax
0x04abe011: 48 89 4c 24 28                 mov      qword ptr [rsp + 0x28], rcx
0x04abe016: 48 85 c0                       test     rax, rax
0x04abe019: 74 2b                          je       0x4abe046
0x04abe01b: 48 8d 4c 24 20                 lea      rcx, [rsp + 0x20]
0x04abe020: 89 d6                          mov      esi, edx
0x04abe022: e8 29 70 27 fc                 call     0xd35050
0x04abe027: 48 85 c0                       test     rax, rax
0x04abe02a: 74 1a                          je       0x4abe046
0x04abe02c: 8b 88 9c 00 00 00              mov      ecx, dword ptr [rax + 0x9c]
0x04abe032: e8 19 a1 3a 00                 call     0x4e68150
0x04abe037: 48 89 c1                       mov      rcx, rax
0x04abe03a: 89 f2                          mov      edx, esi
0x04abe03c: 48 83 c4 30                    add      rsp, 0x30
0x04abe040: 5e                             pop      rsi
0x04abe041: e9 4a 04 26 ff                 jmp      0x3d1e490
0x04abe046: 90                             nop      
0x04abe047: 48 83 c4 30                    add      rsp, 0x30
0x04abe04b: 5e                             pop      rsi
0x04abe04c: c3                             ret      
```

#### E5. 0x04AA5360 = trainer `veh_remove_mod_item_native`: same, tail-jump to 0x03D1E200(comp, item, 0)

```asm
0x04aa5382: e8 c9 fc 28 fc                 call     0xd35050
0x04aa5387: 48 85 c0                       test     rax, rax
0x04aa538a: 74 1d                          je       0x4aa53a9
0x04aa538c: 8b 88 9c 00 00 00              mov      ecx, dword ptr [rax + 0x9c]
0x04aa5392: e8 b9 2d 3c 00                 call     0x4e68150
0x04aa5397: 48 89 c1                       mov      rcx, rax
0x04aa539a: 89 f2                          mov      edx, esi
0x04aa539c: 45 31 c0                       xor      r8d, r8d
0x04aa539f: 48 83 c4 30                    add      rsp, 0x30
0x04aa53a3: 5e                             pop      rsi
0x04aa53a4: e9 57 8e 27 ff                 jmp      0x3d1e200
0x04aa53a9: 90                             nop      
0x04aa53aa: 48 83 c4 30                    add      rsp, 0x30
0x04aa53ae: 5e                             pop      rsi
0x04aa53af: c3                             ret      
```

#### E6. 0x04E68150 `get_veh_mod_comp`: ECS column 0x1E of a vehicle id (0 when the car has none)

```asm
0x04e68150: 89 c8                          mov      eax, ecx
0x04e68152: 25 00 00 3e 00                 and      eax, 0x3e0000
0x04e68157: 3d 00 00 04 00                 cmp      eax, 0x40000
0x04e6815c: 75 3a                          jne      0x4e68198
0x04e6815e: 81 e1 ff ff 01 00              and      ecx, 0x1ffff
0x04e68164: 0f af 0d 79 5e d5 05           imul     ecx, dword ptr [rip + 0x5d55e79]   ; -> 0x0abbdfe4
0x04e6816b: 48 8b 05 7e 5e d5 05           mov      rax, qword ptr [rip + 0x5d55e7e]   ; -> 0x0abbdff0
0x04e68172: 83 c1 1e                       add      ecx, 0x1e
0x04e68175: 0f b7 04 48                    movzx    eax, word ptr [rax + rcx*2]
0x04e68179: 48 3d ff ff 00 00              cmp      rax, 0xffff
0x04e6817f: 74 17                          je       0x4e68198
0x04e68181: 48 8b 0d 78 5e d5 05           mov      rcx, qword ptr [rip + 0x5d55e78]   ; -> 0x0abbe000
0x04e68188: 48 0f af 81 e8 01 00 00        imul     rax, qword ptr [rcx + 0x1e8]
0x04e68190: 48 03 81 e0 01 00 00           add      rax, qword ptr [rcx + 0x1e0]
0x04e68197: c3                             ret      
0x04e68198: 31 c0                          xor      eax, eax
0x04e6819a: c3                             ret      
```

#### E7. 0x05301D10 `veh_has_mod_comp`: same column, returns a bool (what `_GET_MOD_ITEMS_ON_VEHICLE` checks first)

```asm
0x05301d10: 89 c8                          mov      eax, ecx
0x05301d12: 25 00 00 3e 00                 and      eax, 0x3e0000
0x05301d17: 3d 00 00 04 00                 cmp      eax, 0x40000
0x05301d1c: 75 31                          jne      0x5301d4f
0x05301d1e: 81 e1 ff ff 01 00              and      ecx, 0x1ffff
0x05301d24: 0f af 0d b9 c2 8b 05           imul     ecx, dword ptr [rip + 0x58bc2b9]   ; -> 0x0abbdfe4
0x05301d2b: 48 8b 05 be c2 8b 05           mov      rax, qword ptr [rip + 0x58bc2be]   ; -> 0x0abbdff0
0x05301d32: 83 c1 1e                       add      ecx, 0x1e
0x05301d35: 66 83 3c 48 ff                 cmp      word ptr [rax + rcx*2], -1
0x05301d3a: 74 13                          je       0x5301d4f
0x05301d3c: 48 8b 05 bd c2 8b 05           mov      rax, qword ptr [rip + 0x58bc2bd]   ; -> 0x0abbe000
0x05301d43: 48 83 b8 e0 01 00 00 00        cmp      qword ptr [rax + 0x1e0], 0
0x05301d4b: 0f 95 c0                       setne    al
0x05301d4e: c3                             ret      
0x05301d4f: 31 c0                          xor      eax, eax
0x05301d51: eb fb                          jmp      0x5301d4e
```

#### E8. 0x03D1E490 `apply_veh_mod_item_by_hash`(comp, item): looks the item up in the shop item store 0x0AB83EB8 (entries at 0x0AB83EC0 + offset, +0x20 hash, +0x19 must be 1), then 0x03D1E560(comp, entry, 0, 1)

```asm
0x03d1e490: 56                             push     rsi
0x03d1e491: 57                             push     rdi
0x03d1e492: 48 8b 05 1f 5a e6 06           mov      rax, qword ptr [rip + 0x6e65a1f]   ; -> 0x0ab83eb8
0x03d1e499: 48 85 c0                       test     rax, rax
0x03d1e49c: 41 0f 94 c0                    sete     r8b
0x03d1e4a0: 85 d2                          test     edx, edx
0x03d1e4a2: 41 0f 94 c1                    sete     r9b
0x03d1e4a6: 45 08 c1                       or       r9b, r8b
0x03d1e4a9: 0f 85 ad 00 00 00              jne      0x3d1e55c
0x03d1e4af: 80 78 20 01                    cmp      byte ptr [rax + 0x20], 1
0x03d1e4b3: 75 06                          jne      0x3d1e4bb
0x03d1e4b5: 80 78 21 01                    cmp      byte ptr [rax + 0x21], 1
0x03d1e4b9: 75 3e                          jne      0x3d1e4f9
0x03d1e4bb: 44 8b 40 14                    mov      r8d, dword ptr [rax + 0x14]
0x03d1e4bf: 4d 85 c0                       test     r8, r8
0x03d1e4c2: 0f 84 94 00 00 00              je       0x3d1e55c
0x03d1e4c8: 4c 8b 48 18                    mov      r9, qword ptr [rax + 0x18]
0x03d1e4cc: 4c 8b 15 ed 59 e6 06           mov      r10, qword ptr [rip + 0x6e659ed]   ; -> 0x0ab83ec0
0x03d1e4d3: 49 c1 e0 02                    shl      r8, 2
0x03d1e4d7: 45 31 db                       xor      r11d, r11d
0x03d1e4da: 43 8b 34 19                    mov      esi, dword ptr [r9 + r11]
0x03d1e4de: 49 8d 04 32                    lea      rax, [r10 + rsi]
0x03d1e4e2: 48 85 f6                       test     rsi, rsi
0x03d1e4e5: 48 0f 45 f0                    cmovne   rsi, rax
0x03d1e4e9: 39 56 20                       cmp      dword ptr [rsi + 0x20], edx
0x03d1e4ec: 74 53                          je       0x3d1e541
0x03d1e4ee: 49 83 c3 04                    add      r11, 4
0x03d1e4f2: 4d 39 d8                       cmp      r8, r11
0x03d1e4f5: 75 e3                          jne      0x3d1e4da
0x03d1e4f7: eb 63                          jmp      0x3d1e55c
0x03d1e4f9: 44 8b 40 14                    mov      r8d, dword ptr [rax + 0x14]
0x03d1e4fd: 41 ff c8                       dec      r8d
0x03d1e500: 78 5a                          js       0x3d1e55c
0x03d1e502: 4c 8b 48 18                    mov      r9, qword ptr [rax + 0x18]
0x03d1e506: 4c 8b 15 b3 59 e6 06           mov      r10, qword ptr [rip + 0x6e659b3]   ; -> 0x0ab83ec0
0x03d1e50d: 45 31 db                       xor      r11d, r11d
0x03d1e510: 43 8d 34 03                    lea      esi, [r11 + r8]
0x03d1e514: d1 ee                          shr      esi, 1
0x03d1e516: 41 8b 3c b1                    mov      edi, dword ptr [r9 + rsi*4]
0x03d1e51a: 49 8d 04 3a                    lea      rax, [r10 + rdi]
0x03d1e51e: 48 85 ff                       test     rdi, rdi
0x03d1e521: 48 0f 45 f8                    cmovne   rdi, rax
0x03d1e525: 8b 7f 20                       mov      edi, dword ptr [rdi + 0x20]
0x03d1e528: 39 d7                          cmp      edi, edx
0x03d1e52a: 74 15                          je       0x3d1e541
0x03d1e52c: 77 07                          ja       0x3d1e535
0x03d1e52e: ff c6                          inc      esi
0x03d1e530: 41 89 f3                       mov      r11d, esi
0x03d1e533: eb 05                          jmp      0x3d1e53a
0x03d1e535: ff ce                          dec      esi
0x03d1e537: 41 89 f0                       mov      r8d, esi
0x03d1e53a: 45 39 c3                       cmp      r11d, r8d
0x03d1e53d: 7e d1                          jle      0x3d1e510
0x03d1e53f: eb 1b                          jmp      0x3d1e55c
0x03d1e541: 48 85 c0                       test     rax, rax
0x03d1e544: 74 16                          je       0x3d1e55c
0x03d1e546: 80 78 19 01                    cmp      byte ptr [rax + 0x19], 1
0x03d1e54a: 75 10                          jne      0x3d1e55c
0x03d1e54c: 48 89 c2                       mov      rdx, rax
0x03d1e54f: 45 31 c0                       xor      r8d, r8d
0x03d1e552: 41 b1 01                       mov      r9b, 1
0x03d1e555: 5f                             pop      rdi
0x03d1e556: 5e                             pop      rsi
0x03d1e557: e9 04 00 00 00                 jmp      0x3d1e560
0x03d1e55c: 90                             nop      
0x03d1e55d: 5f                             pop      rdi
0x03d1e55e: 5e                             pop      rsi
0x03d1e55f: c3                             ret      
```

#### E9. 0x03D1E560 `veh_mod_comp_apply_item`: first use of the component is [comp+0x304]/[comp+0x308] (faults on a null component); 0x03D1E9B0 = "already fitted?" over that list

```asm
0x03d1e560: 41 57                          push     r15
0x03d1e562: 41 56                          push     r14
0x03d1e564: 41 55                          push     r13
0x03d1e566: 41 54                          push     r12
0x03d1e568: 56                             push     rsi
0x03d1e569: 57                             push     rdi
0x03d1e56a: 55                             push     rbp
0x03d1e56b: 53                             push     rbx
0x03d1e56c: 48 81 ec 58 04 00 00           sub      rsp, 0x458
0x03d1e573: 48 89 ce                       mov      rsi, rcx
0x03d1e576: 45 89 c7                       mov      r15d, r8d
0x03d1e579: 48 89 d7                       mov      rdi, rdx
0x03d1e57c: 44 8b 42 20                    mov      r8d, dword ptr [rdx + 0x20]
0x03d1e580: 8b 89 04 03 00 00              mov      ecx, dword ptr [rcx + 0x304]
0x03d1e586: 44 89 cd                       mov      ebp, r9d
0x03d1e589: 48 8b 96 08 03 00 00           mov      rdx, qword ptr [rsi + 0x308]
0x03d1e590: e8 1b 04 00 00                 call     0x3d1e9b0
0x03d1e595: 84 c0                          test     al, al
0x03d1e597: 74 47                          je       0x3d1e5e0
0x03d1e599: 48 8b 86 90 02 00 00           mov      rax, qword ptr [rsi + 0x290]
0x03d1e5a0: 48 85 c0                       test     rax, rax
0x03d1e5a3: 0f 84 ec 03 00 00              je       0x3d1e995
0x03d1e5a9: 8b 48 0c                       mov      ecx, dword ptr [rax + 0xc]
0x03d1e5ac: 48 8d 50 10                    lea      rdx, [rax + 0x10]
0x03d1e5b0: 48 85 c9                       test     rcx, rcx
0x03d1e5b3: 0f 84 17 03 00 00              je       0x3d1e8d0
; ...
0x03d1e9b0: 85 c9                          test     ecx, ecx
0x03d1e9b2: 74 27                          je       0x3d1e9db
0x03d1e9b4: 89 c8                          mov      eax, ecx
0x03d1e9b6: 45 31 c9                       xor      r9d, r9d
0x03d1e9b9: 48 8d 0c c5 f8 ff ff ff        lea      rcx, [rax*8 - 8]
0x03d1e9c1: 4a 8b 04 0a                    mov      rax, qword ptr [rdx + r9]
0x03d1e9c5: 44 39 40 20                    cmp      dword ptr [rax + 0x20], r8d
0x03d1e9c9: 0f 94 c0                       sete     al
0x03d1e9cc: 74 0c                          je       0x3d1e9da
0x03d1e9ce: 4d 8d 51 08                    lea      r10, [r9 + 8]
0x03d1e9d2: 4c 39 c9                       cmp      rcx, r9
0x03d1e9d5: 4d 89 d1                       mov      r9, r10
0x03d1e9d8: 75 e7                          jne      0x3d1e9c1
0x03d1e9da: c3                             ret      
0x03d1e9db: 31 c0                          xor      eax, eax
0x03d1e9dd: c3                             ret      
```

#### E10. 0x03D1E200 `remove_veh_mod_item_by_hash`(comp, item, 0): same fitted list, same item store

```asm
0x03d1e200: 41 57                          push     r15
0x03d1e202: 41 56                          push     r14
0x03d1e204: 56                             push     rsi
0x03d1e205: 57                             push     rdi
0x03d1e206: 55                             push     rbp
0x03d1e207: 53                             push     rbx
0x03d1e208: 48 83 ec 68                    sub      rsp, 0x68
0x03d1e20c: 48 89 ce                       mov      rsi, rcx
0x03d1e20f: 48 8b 49 08                    mov      rcx, qword ptr [rcx + 8]
0x03d1e213: 44 89 c3                       mov      ebx, r8d
0x03d1e216: 89 d5                          mov      ebp, edx
0x03d1e218: e8 63 03 1b 01                 call     0x4ece580
0x03d1e21d: 48 85 c0                       test     rax, rax
0x03d1e220: 0f 84 49 02 00 00              je       0x3d1e46f
0x03d1e226: 8b 8e 04 03 00 00              mov      ecx, dword ptr [rsi + 0x304]
0x03d1e22c: 48 8b 96 08 03 00 00           mov      rdx, qword ptr [rsi + 0x308]
0x03d1e233: 41 89 e8                       mov      r8d, ebp
0x03d1e236: e8 75 07 00 00                 call     0x3d1e9b0
0x03d1e23b: 84 c0                          test     al, al
0x03d1e23d: 0f 84 2c 02 00 00              je       0x3d1e46f
0x03d1e243: 48 8b 0d 6e 5c e6 06           mov      rcx, qword ptr [rip + 0x6e65c6e]   ; -> 0x0ab83eb8
0x03d1e24a: 48 85 c9                       test     rcx, rcx
0x03d1e24d: 0f 94 c0                       sete     al
0x03d1e250: 85 ed                          test     ebp, ebp
0x03d1e252: 0f 94 c2                       sete     dl
0x03d1e255: 08 c2                          or       dl, al
0x03d1e257: 0f 85 12 02 00 00              jne      0x3d1e46f
```

#### E11. 0x04AB04A0 (`_GET_MOD_ITEMS_ON_VEHICLE` inner): has-component check, then count +0x304, item pointers +0x308, item hash +0x20

```asm
0x04ab04dc: 8b b8 9c 00 00 00              mov      edi, dword ptr [rax + 0x9c]
0x04ab04e2: 89 f9                          mov      ecx, edi
0x04ab04e4: e8 27 18 85 00                 call     0x5301d10
0x04ab04e9: 84 c0                          test     al, al
0x04ab04eb: 0f 84 17 01 00 00              je       0x4ab0608
0x04ab04f1: 89 f9                          mov      ecx, edi
0x04ab04f3: e8 58 7c 3b 00                 call     0x4e68150
0x04ab04f8: 48 8b 0e                       mov      rcx, qword ptr [rsi]
0x04ab04fb: 48 89 c7                       mov      rdi, rax
; ...
0x04ab056a: 83 bf 04 03 00 00 00           cmp      dword ptr [rdi + 0x304], 0
0x04ab0571: 0f 84 91 00 00 00              je       0x4ab0608
0x04ab0577: 4c 8b bf 08 03 00 00           mov      r15, qword ptr [rdi + 0x308]
0x04ab057e: 48 8d 5c 24 28                 lea      rbx, [rsp + 0x28]
0x04ab0583: 49 8b 07                       mov      rax, qword ptr [r15]
0x04ab0586: 4c 8b 36                       mov      r14, qword ptr [rsi]
0x04ab0589: 8b 68 20                       mov      ebp, dword ptr [rax + 0x20]
```

#### E12. 0x01244DC0 = trainer `get_veh_mod_by_cat`(out*, ecs, slot): accessor 0x04E681D0 (null-checked), walks +0x304/+0x308, slot of an item = [[item+0x10]+0x0C], 0x00019DA0 is just `*out = ecx`

```asm
0x01244dc0: 41 57                          push     r15
0x01244dc2: 41 56                          push     r14
0x01244dc4: 41 55                          push     r13
0x01244dc6: 41 54                          push     r12
0x01244dc8: 56                             push     rsi
0x01244dc9: 57                             push     rdi
0x01244dca: 53                             push     rbx
0x01244dcb: 48 83 ec 30                    sub      rsp, 0x30
0x01244dcf: 48 89 ce                       mov      rsi, rcx
0x01244dd2: 89 d1                          mov      ecx, edx
0x01244dd4: 44 89 c7                       mov      edi, r8d
0x01244dd7: e8 f4 33 c2 03                 call     0x4e681d0
0x01244ddc: 31 c9                          xor      ecx, ecx
0x01244dde: 48 85 c0                       test     rax, rax
0x01244de1: 74 49                          je       0x1244e2c
0x01244de3: 44 8b b0 04 03 00 00           mov      r14d, dword ptr [rax + 0x304]
0x01244dea: 4d 85 f6                       test     r14, r14
0x01244ded: 74 3d                          je       0x1244e2c
0x01244def: 4c 8b b8 08 03 00 00           mov      r15, qword ptr [rax + 0x308]
0x01244df6: 49 c1 e6 03                    shl      r14, 3
0x01244dfa: 45 31 e4                       xor      r12d, r12d
0x01244dfd: 48 8d 5c 24 2c                 lea      rbx, [rsp + 0x2c]
0x01244e02: 4f 8b 2c 27                    mov      r13, qword ptr [r15 + r12]
0x01244e06: 48 89 da                       mov      rdx, rbx
0x01244e09: 49 8b 45 10                    mov      rax, qword ptr [r13 + 0x10]
0x01244e0d: 8b 48 0c                       mov      ecx, dword ptr [rax + 0xc]
0x01244e10: e8 8b 4f dd fe                 call     0x19da0
0x01244e15: 39 7c 24 2c                    cmp      dword ptr [rsp + 0x2c], edi
0x01244e19: 74 0d                          je       0x1244e28
0x01244e1b: 49 83 c4 08                    add      r12, 8
0x01244e1f: 4d 39 e6                       cmp      r14, r12
0x01244e22: 75 de                          jne      0x1244e02
0x01244e24: 31 c9                          xor      ecx, ecx
0x01244e26: eb 04                          jmp      0x1244e2c
0x01244e28: 41 8b 4d 20                    mov      ecx, dword ptr [r13 + 0x20]
0x01244e2c: 89 0e                          mov      dword ptr [rsi], ecx
0x01244e2e: 48 83 c4 30                    add      rsp, 0x30
0x01244e32: 5b                             pop      rbx
0x01244e33: 5f                             pop      rdi
0x01244e34: 5e                             pop      rsi
0x01244e35: 41 5c                          pop      r12
0x01244e37: 41 5d                          pop      r13
0x01244e39: 41 5e                          pop      r14
0x01244e3b: 41 5f                          pop      r15
0x01244e3d: c3                             ret      
; ...
0x00019da0: 89 0a                          mov      dword ptr [rdx], ecx
0x00019da2: c3                             ret      
```

#### E13. 0x04AB35E0 (`_GET_CURRENT_MOD_ITEM_IN_SLOT_ON_VEHICLE` inner): 0x01244DC0 on the car's ECS id, 0xFFFFFFFF when the handle doesn't resolve

```asm
0x04ab35e0: 56                             push     rsi
0x04ab35e1: 57                             push     rdi
0x04ab35e2: 48 83 ec 38                    sub      rsp, 0x38
0x04ab35e6: 48 8b 01                       mov      rax, qword ptr [rcx]
0x04ab35e9: 48 8b 49 08                    mov      rcx, qword ptr [rcx + 8]
0x04ab35ed: 48 89 44 24 28                 mov      qword ptr [rsp + 0x28], rax
0x04ab35f2: 48 89 4c 24 30                 mov      qword ptr [rsp + 0x30], rcx
0x04ab35f7: 48 85 c0                       test     rax, rax
0x04ab35fa: 74 2b                          je       0x4ab3627
0x04ab35fc: 48 8d 4c 24 28                 lea      rcx, [rsp + 0x28]
0x04ab3601: 89 d6                          mov      esi, edx
0x04ab3603: e8 48 1a 28 fc                 call     0xd35050
0x04ab3608: 48 85 c0                       test     rax, rax
0x04ab360b: 74 1a                          je       0x4ab3627
0x04ab360d: 8b 90 9c 00 00 00              mov      edx, dword ptr [rax + 0x9c]
0x04ab3613: 48 8d 7c 24 28                 lea      rdi, [rsp + 0x28]
0x04ab3618: 41 89 f0                       mov      r8d, esi
0x04ab361b: 48 89 f9                       mov      rcx, rdi
0x04ab361e: e8 9d 17 79 fc                 call     0x1244dc0
0x04ab3623: 8b 07                          mov      eax, dword ptr [rdi]
0x04ab3625: eb 05                          jmp      0x4ab362c
0x04ab3627: b8 ff ff ff ff                 mov      eax, 0xffffffff
0x04ab362c: 48 83 c4 38                    add      rsp, 0x38
0x04ab3630: 5f                             pop      rdi
0x04ab3631: 5e                             pop      rsi
0x04ab3632: c3                             ret      
```

#### E14. 0x04ABD8E0 (`_APPLY_VEHICLE_PRESET_BY_HASH` inner): vehicle from handle, then 0x03815BE0(veh, 0, preset, 0)

```asm
0x04abd8e0: 56                             push     rsi
0x04abd8e1: 48 83 ec 30                    sub      rsp, 0x30
0x04abd8e5: 48 8b 01                       mov      rax, qword ptr [rcx]
0x04abd8e8: 48 8b 49 08                    mov      rcx, qword ptr [rcx + 8]
0x04abd8ec: 48 89 44 24 20                 mov      qword ptr [rsp + 0x20], rax
0x04abd8f1: 48 89 4c 24 28                 mov      qword ptr [rsp + 0x28], rcx
0x04abd8f6: 48 85 c0                       test     rax, rax
0x04abd8f9: 74 26                          je       0x4abd921
0x04abd8fb: 48 8d 4c 24 20                 lea      rcx, [rsp + 0x20]
0x04abd900: 89 d6                          mov      esi, edx
0x04abd902: e8 49 77 27 fc                 call     0xd35050
0x04abd907: 48 85 c0                       test     rax, rax
0x04abd90a: 74 15                          je       0x4abd921
0x04abd90c: 48 89 c1                       mov      rcx, rax
0x04abd90f: 31 d2                          xor      edx, edx
0x04abd911: 41 89 f0                       mov      r8d, esi
0x04abd914: 45 31 c9                       xor      r9d, r9d
0x04abd917: 48 83 c4 30                    add      rsp, 0x30
0x04abd91b: 5e                             pop      rsi
0x04abd91c: e9 bf 82 d5 fe                 jmp      0x3815be0
0x04abd921: 90                             nop      
0x04abd922: 48 83 c4 30                    add      rsp, 0x30
0x04abd926: 5e                             pop      rsi
0x04abd927: c3                             ret      
```

#### E15. 0x03815BE0 preset apply: preset store 0x0A922F18, preset entry +0x28 must equal the car model's 64-bit hash ([[veh+0x20]+0x60]); component +0x2E4 == preset -> nothing to do; 0x03D452C0 sets the kit, 0x03D45450 the preset; then every fitted item not in the preset is removed (0x03D1E200) and the preset's parts fitted (0x03D1E560)

```asm
0x03815be0: 41 57                          push     r15
0x03815be2: 41 56                          push     r14
0x03815be4: 41 55                          push     r13
0x03815be6: 41 54                          push     r12
0x03815be8: 56                             push     rsi
0x03815be9: 57                             push     rdi
0x03815bea: 55                             push     rbp
0x03815beb: 53                             push     rbx
0x03815bec: 48 83 ec 78                    sub      rsp, 0x78
0x03815bf0: 48 8b 2d 21 d3 10 07           mov      rbp, qword ptr [rip + 0x710d321]   ; -> 0x0a922f18
0x03815bf7: 48 89 cf                       mov      rdi, rcx
0x03815bfa: 4c 89 ce                       mov      rsi, r9
0x03815bfd: 89 d3                          mov      ebx, edx
0x03815bff: 48 85 ed                       test     rbp, rbp
0x03815c02: 0f 94 c0                       sete     al
0x03815c05: 45 85 c0                       test     r8d, r8d
0x03815c08: 0f 94 c1                       sete     cl
0x03815c0b: 08 c1                          or       cl, al
0x03815c0d: 0f 85 bc 00 00 00              jne      0x3815ccf
0x03815c13: 80 7d 20 01                    cmp      byte ptr [rbp + 0x20], 1
0x03815c17: 75 06                          jne      0x3815c1f
0x03815c19: 80 7d 21 01                    cmp      byte ptr [rbp + 0x21], 1
0x03815c1d: 75 3d                          jne      0x3815c5c
0x03815c1f: 8b 45 14                       mov      eax, dword ptr [rbp + 0x14]
0x03815c22: 48 85 c0                       test     rax, rax
0x03815c25: 0f 84 a4 00 00 00              je       0x3815ccf
0x03815c2b: 48 8b 4d 18                    mov      rcx, qword ptr [rbp + 0x18]
0x03815c2f: 4c 8b 25 8a e2 36 07           mov      r12, qword ptr [rip + 0x736e28a]   ; -> 0x0ab83ec0
0x03815c36: 48 c1 e0 02                    shl      rax, 2
0x03815c3a: 31 d2                          xor      edx, edx
0x03815c3c: 44 8b 0c 11                    mov      r9d, dword ptr [rcx + rdx]
0x03815c40: 4f 8d 2c 0c                    lea      r13, [r12 + r9]
0x03815c44: 4d 85 c9                       test     r9, r9
0x03815c47: 4d 0f 45 cd                    cmovne   r9, r13
0x03815c4b: 45 39 41 20                    cmp      dword ptr [r9 + 0x20], r8d
0x03815c4f: 74 54                          je       0x3815ca5
0x03815c51: 48 83 c2 04                    add      rdx, 4
0x03815c55: 48 39 d0                       cmp      rax, rdx
0x03815c58: 75 e2                          jne      0x3815c3c
0x03815c5a: eb 73                          jmp      0x3815ccf
; ...
0x03815ca5: 4d 85 ed                       test     r13, r13
0x03815ca8: 74 25                          je       0x3815ccf
0x03815caa: 41 80 7d 19 01                 cmp      byte ptr [r13 + 0x19], 1
0x03815caf: 75 1e                          jne      0x3815ccf
0x03815cb1: 49 8b 45 28                    mov      rax, qword ptr [r13 + 0x28]
0x03815cb5: 48 8b 4f 20                    mov      rcx, qword ptr [rdi + 0x20]
0x03815cb9: 48 85 c9                       test     rcx, rcx
0x03815cbc: 74 06                          je       0x3815cc4
0x03815cbe: 48 8b 49 60                    mov      rcx, qword ptr [rcx + 0x60]
0x03815cc2: eb 02                          jmp      0x3815cc6
0x03815cc4: 31 c9                          xor      ecx, ecx
0x03815cc6: 48 39 c8                       cmp      rax, rcx
0x03815cc9: 0f 84 d8 00 00 00              je       0x3815da7
; ...
0x03815dbd: 8b 8f 9c 00 00 00              mov      ecx, dword ptr [rdi + 0x9c]
0x03815dc3: e8 88 23 65 01                 call     0x4e68150
0x03815dc8: 49 89 c6                       mov      r14, rax
0x03815dcb: 39 a8 e4 02 00 00              cmp      dword ptr [rax + 0x2e4], ebp
0x03815dd1: 75 0d                          jne      0x3815de0
0x03815dd3: 41 f6 86 e9 04 00 00 02        test     byte ptr [r14 + 0x4e9], 2
0x03815ddb: 41 b7 01                       mov      r15b, 1
0x03815dde: 74 68                          je       0x3815e48
; ...
0x03815ec3: 48 8b 48 10                    mov      rcx, qword ptr [rax + 0x10]
0x03815ec7: e8 d4 6a 9d fc                 call     0x1ec9a0
0x03815ecc: 8b 50 04                       mov      edx, dword ptr [rax + 4]
0x03815ecf: 4c 8b 40 08                    mov      r8, qword ptr [rax + 8]
0x03815ed3: 4c 89 f1                       mov      rcx, r14
0x03815ed6: e8 c5 f3 52 00                 call     0x3d452a0
0x03815edb: 49 8b 45 10                    mov      rax, qword ptr [r13 + 0x10]
0x03815edf: 4c 8d 7c 24 64                 lea      r15, [rsp + 0x64]
0x03815ee4: 4c 89 fa                       mov      rdx, r15
0x03815ee7: 8b 48 10                       mov      ecx, dword ptr [rax + 0x10]
0x03815eea: e8 b1 3e 80 fc                 call     0x19da0
0x03815eef: 41 8b 17                       mov      edx, dword ptr [r15]
0x03815ef2: 4c 89 f1                       mov      rcx, r14
0x03815ef5: e8 c6 f3 52 00                 call     0x3d452c0
0x03815efa: 4c 89 f1                       mov      rcx, r14
0x03815efd: 89 ea                          mov      edx, ebp
0x03815eff: e8 4c f5 52 00                 call     0x3d45450
; ...
0x03815e45: 45 31 ff                       xor      r15d, r15d
0x03815e48: 44 89 f8                       mov      eax, r15d
0x03815e4b: 48 83 c4 78                    add      rsp, 0x78
0x03815e4f: 5b                             pop      rbx
0x03815e50: 5d                             pop      rbp
0x03815e51: 5f                             pop      rdi
0x03815e52: 5e                             pop      rsi
0x03815e53: 41 5c                          pop      r12
0x03815e55: 41 5d                          pop      r13
0x03815e57: 41 5e                          pop      r14
0x03815e59: 41 5f                          pop      r15
0x03815e5b: c3                             ret      
; ...
0x03815f43: 41 8b 86 04 03 00 00           mov      eax, dword ptr [r14 + 0x304]
0x03815f4a: 48 85 c0                       test     rax, rax
0x03815f4d: 0f 84 a9 00 00 00              je       0x3815ffc
0x03815f53: 49 8b be 08 03 00 00           mov      rdi, qword ptr [r14 + 0x308]
0x03815f5a: 4c 8d 3c c7                    lea      r15, [rdi + rax*8]
0x03815f5e: 48 8b 0f                       mov      rcx, qword ptr [rdi]
0x03815f61: 8b 45 00                       mov      eax, dword ptr [rbp]
0x03815f64: 8b 51 20                       mov      edx, dword ptr [rcx + 0x20]
0x03815f67: 48 85 c0                       test     rax, rax
0x03815f6a: 74 1d                          je       0x3815f89
0x03815f6c: 48 8b 0e                       mov      rcx, qword ptr [rsi]
0x03815f6f: 48 c1 e0 03                    shl      rax, 3
0x03815f73: 45 31 c0                       xor      r8d, r8d
0x03815f76: 4e 8b 0c 01                    mov      r9, qword ptr [rcx + r8]
0x03815f7a: 41 39 51 20                    cmp      dword ptr [r9 + 0x20], edx
0x03815f7e: 74 14                          je       0x3815f94
0x03815f80: 49 83 c0 08                    add      r8, 8
0x03815f84: 4c 39 c0                       cmp      rax, r8
0x03815f87: 75 ed                          jne      0x3815f76
0x03815f89: 4c 89 f1                       mov      rcx, r14
0x03815f8c: 41 89 d8                       mov      r8d, ebx
0x03815f8f: e8 6c 82 50 00                 call     0x3d1e200
; ...
0x03815fe0: 4c 89 f1                       mov      rcx, r14
0x03815fe3: 41 89 d8                       mov      r8d, ebx
0x03815fe6: 41 b1 01                       mov      r9b, 1
0x03815fe9: e8 72 85 50 00                 call     0x3d1e560
```

#### E16. 0x03D45450 writes the preset to component +0x2E4 (after finding it in the store); 0x03D452C0 compares the kit at +0x2E0 and looks the new kit up in the kit store 0x0A922F20 (unknown hash -> return)

```asm
0x03d45504: 48 85 ff                       test     rdi, rdi
0x03d45507: 74 4c                          je       0x3d45555
0x03d45509: 80 7f 19 01                    cmp      byte ptr [rdi + 0x19], 1
0x03d4550d: 75 46                          jne      0x3d45555
0x03d4550f: 89 91 e4 02 00 00              mov      dword ptr [rcx + 0x2e4], edx
; ...
0x03d452c0: 56                             push     rsi
0x03d452c1: 57                             push     rdi
0x03d452c2: 53                             push     rbx
0x03d452c3: 48 83 ec 20                    sub      rsp, 0x20
0x03d452c7: 39 91 e0 02 00 00              cmp      dword ptr [rcx + 0x2e0], edx
0x03d452cd: 0f 84 72 01 00 00              je       0x3d45445
0x03d452d3: 4c 8b 05 46 dc bd 06           mov      r8, qword ptr [rip + 0x6bddc46]   ; -> 0x0a922f20
0x03d452da: 4d 85 c0                       test     r8, r8
0x03d452dd: 0f 94 c0                       sete     al
0x03d452e0: 85 d2                          test     edx, edx
0x03d452e2: 41 0f 94 c1                    sete     r9b
0x03d452e6: 41 08 c1                       or       r9b, al
0x03d452e9: 0f 85 56 01 00 00              jne      0x3d45445
0x03d452ef: 41 80 78 20 01                 cmp      byte ptr [r8 + 0x20], 1
0x03d452f4: 75 07                          jne      0x3d452fd
0x03d452f6: 41 80 78 21 01                 cmp      byte ptr [r8 + 0x21], 1
0x03d452fb: 75 42                          jne      0x3d4533f
0x03d452fd: 41 8b 40 14                    mov      eax, dword ptr [r8 + 0x14]
0x03d45301: 48 85 c0                       test     rax, rax
0x03d45304: 0f 84 3b 01 00 00              je       0x3d45445
0x03d4530a: 4d 8b 40 18                    mov      r8, qword ptr [r8 + 0x18]
0x03d4530e: 4c 8b 0d ab eb e3 06           mov      r9, qword ptr [rip + 0x6e3ebab]   ; -> 0x0ab83ec0
0x03d45315: 48 c1 e0 02                    shl      rax, 2
0x03d45319: 45 31 d2                       xor      r10d, r10d
0x03d4531c: 47 8b 1c 10                    mov      r11d, dword ptr [r8 + r10]
0x03d45320: 4b 8d 3c 19                    lea      rdi, [r9 + r11]
0x03d45324: 4d 85 db                       test     r11, r11
0x03d45327: 4c 0f 45 df                    cmovne   r11, rdi
0x03d4532b: 41 39 53 20                    cmp      dword ptr [r11 + 0x20], edx
0x03d4532f: 74 5f                          je       0x3d45390
```

#### E17. 0x04AAC8C0 (`_GET_POSSIBLE_PRESETS_FOR_VEHICLE` inner) reads its list through 0x03816A40(ecs, out16)

```asm
0x04aac8fd: c5 f8 57 c0                    vxorps   xmm0, xmm0, xmm0
0x04aac901: 48 8d 54 24 30                 lea      rdx, [rsp + 0x30]
0x04aac906: c5 f8 29 02                    vmovaps  xmmword ptr [rdx], xmm0
0x04aac90a: 8b 88 9c 00 00 00              mov      ecx, dword ptr [rax + 0x9c]
0x04aac910: e8 2b a1 d6 fe                 call     0x3816a40
; ...
0x04aac988: 48 8b 7c 24 38                 mov      rdi, qword ptr [rsp + 0x38]
0x04aac98d: 85 db                          test     ebx, ebx
0x04aac98f: 74 7a                          je       0x4aaca0b
; ...
0x04aac9e3: 42 8b 04 a7                    mov      eax, dword ptr [rdi + r12*4]
0x04aac9e7: 4c 89 f1                       mov      rcx, r14
0x04aac9ea: 48 89 da                       mov      rdx, rbx
0x04aac9ed: 89 44 24 2c                    mov      dword ptr [rsp + 0x2c], eax
```

#### E18. 0x03816A40 `get_veh_kit_preset_items`(ecs, {cap,count,data}*): kit = component +0x2E0, then 0x03816A70 finds the kit in the kit store 0x0A922F20 and appends each preset's hash (+0x20) of the kit's list (+0x2C count, +0x30 pointers); array grown with 0x04D9C140 (game heap)

```asm
0x03816a40: 56                             push     rsi
0x03816a41: 48 83 ec 20                    sub      rsp, 0x20
0x03816a45: 48 89 d6                       mov      rsi, rdx
0x03816a48: e8 03 17 65 01                 call     0x4e68150
0x03816a4d: 48 85 c0                       test     rax, rax
0x03816a50: 74 13                          je       0x3816a65
0x03816a52: 8b 88 e0 02 00 00              mov      ecx, dword ptr [rax + 0x2e0]
0x03816a58: 48 89 f2                       mov      rdx, rsi
0x03816a5b: 48 83 c4 20                    add      rsp, 0x20
0x03816a5f: 5e                             pop      rsi
0x03816a60: e9 0b 00 00 00                 jmp      0x3816a70
0x03816a65: 90                             nop      
0x03816a66: 48 83 c4 20                    add      rsp, 0x20
0x03816a6a: 5e                             pop      rsi
0x03816a6b: c3                             ret      
; ...
0x03816a80: 48 89 d6                       mov      rsi, rdx
0x03816a83: 48 8b 15 96 c4 10 07           mov      rdx, qword ptr [rip + 0x710c496]   ; -> 0x0a922f20
0x03816a8a: 48 85 d2                       test     rdx, rdx
0x03816a8d: 0f 94 c0                       sete     al
0x03816a90: 85 c9                          test     ecx, ecx
0x03816a92: 41 0f 94 c0                    sete     r8b
0x03816a96: 41 08 c0                       or       r8b, al
0x03816a99: 0f 85 5d 01 00 00              jne      0x3816bfc
0x03816a9f: 80 7a 20 01                    cmp      byte ptr [rdx + 0x20], 1
0x03816aa3: 75 06                          jne      0x3816aab
0x03816aa5: 80 7a 21 01                    cmp      byte ptr [rdx + 0x21], 1
0x03816aa9: 75 41                          jne      0x3816aec
; ...
0x03816b45: 41 80 7a 19 01                 cmp      byte ptr [r10 + 0x19], 1
0x03816b4a: 0f 85 ac 00 00 00              jne      0x3816bfc
0x03816b50: 41 8b 7a 2c                    mov      edi, dword ptr [r10 + 0x2c]
0x03816b54: 48 85 ff                       test     rdi, rdi
0x03816b57: 0f 84 9f 00 00 00              je       0x3816bfc
0x03816b5d: 49 8b 5a 30                    mov      rbx, qword ptr [r10 + 0x30]
0x03816b61: 48 c1 e7 03                    shl      rdi, 3
0x03816b65: 45 31 f6                       xor      r14d, r14d
0x03816b68: bd 01 00 00 00                 mov      ebp, 1
0x03816b6d: 4a 8b 04 33                    mov      rax, qword ptr [rbx + r14]
0x03816b71: 8b 4e 04                       mov      ecx, dword ptr [rsi + 4]
0x03816b74: 44 8b 78 20                    mov      r15d, dword ptr [rax + 0x20]
0x03816b78: 3b 0e                          cmp      ecx, dword ptr [rsi]
0x03816b7a: 75 40                          jne      0x3816bbc
0x03816b7c: 41 89 cc                       mov      r12d, ecx
0x03816b7f: 41 d1 ec                       shr      r12d, 1
0x03816b82: 83 f9 02                       cmp      ecx, 2
0x03816b85: 44 0f 42 e5                    cmovb    r12d, ebp
0x03816b89: 41 01 cc                       add      r12d, ecx
0x03816b8c: b9 04 00 00 00                 mov      ecx, 4
0x03816b91: 4a 8d 14 a5 00 00 00 00        lea      rdx, [r12*4]
0x03816b99: e8 a2 55 58 01                 call     0x4d9c140
```

#### E19. Trainer `veh_get_livery_byte` 0x04AB43E0 / `veh_set_livery_byte` 0x04AA3BB0: byte +0xBC of the object at +0x200 of ECS column 0x11 (0x04E24670), only when bit 24 of +0x130 is set (0x056DCB60)

```asm
0x04ab4409: 8b 88 9c 00 00 00              mov      ecx, dword ptr [rax + 0x9c]
0x04ab440f: e8 5c 02 37 00                 call     0x4e24670
0x04ab4414: 48 85 c0                       test     rax, rax
0x04ab4417: 74 0c                          je       0x4ab4425
0x04ab4419: 8b 88 30 01 00 00              mov      ecx, dword ptr [rax + 0x130]
0x04ab441f: 0f ba e1 18                    bt       ecx, 0x18
0x04ab4423: 72 07                          jb       0x4ab442c
0x04ab4425: 31 c0                          xor      eax, eax
0x04ab4427: 48 83 c4 38                    add      rsp, 0x38
0x04ab442b: c3                             ret      
0x04ab442c: 48 8b 90 00 02 00 00           mov      rdx, qword ptr [rax + 0x200]
0x04ab4433: e8 28 87 c2 00                 call     0x56dcb60
0x04ab4438: 48 85 c0                       test     rax, rax
0x04ab443b: 74 e8                          je       0x4ab4425
0x04ab443d: 8a 80 bc 00 00 00              mov      al, byte ptr [rax + 0xbc]
0x04ab4443: eb e2                          jmp      0x4ab4427
; ...
0x04aa3bdc: 8b 88 9c 00 00 00              mov      ecx, dword ptr [rax + 0x9c]
0x04aa3be2: e8 89 0a 38 00                 call     0x4e24670
0x04aa3be7: 48 85 c0                       test     rax, rax
0x04aa3bea: 74 0c                          je       0x4aa3bf8
0x04aa3bec: 8b 88 30 01 00 00              mov      ecx, dword ptr [rax + 0x130]
0x04aa3bf2: 0f ba e1 18                    bt       ecx, 0x18
0x04aa3bf6: 72 06                          jb       0x4aa3bfe
0x04aa3bf8: 48 83 c4 30                    add      rsp, 0x30
0x04aa3bfc: 5b                             pop      rbx
0x04aa3bfd: c3                             ret      
0x04aa3bfe: 48 8b 90 00 02 00 00           mov      rdx, qword ptr [rax + 0x200]
0x04aa3c05: e8 56 8f c3 00                 call     0x56dcb60
0x04aa3c0a: 48 85 c0                       test     rax, rax
0x04aa3c0d: 74 e9                          je       0x4aa3bf8
0x04aa3c0f: 88 98 bc 00 00 00              mov      byte ptr [rax + 0xbc], bl
0x04aa3c15: eb e1                          jmp      0x4aa3bf8
; ...
0x04e24670: 89 c8                          mov      eax, ecx
0x04e24672: 25 00 00 3e 00                 and      eax, 0x3e0000
0x04e24677: 3d 00 00 04 00                 cmp      eax, 0x40000
0x04e2467c: 75 3a                          jne      0x4e246b8
0x04e2467e: 81 e1 ff ff 01 00              and      ecx, 0x1ffff
0x04e24684: 0f af 0d 59 99 d9 05           imul     ecx, dword ptr [rip + 0x5d99959]   ; -> 0x0abbdfe4
0x04e2468b: 48 8b 05 5e 99 d9 05           mov      rax, qword ptr [rip + 0x5d9995e]   ; -> 0x0abbdff0
0x04e24692: 83 c1 11                       add      ecx, 0x11
0x04e24695: 0f b7 04 48                    movzx    eax, word ptr [rax + rcx*2]
0x04e24699: 48 3d ff ff 00 00              cmp      rax, 0xffff
0x04e2469f: 74 17                          je       0x4e246b8
0x04e246a1: 48 8b 0d 58 99 d9 05           mov      rcx, qword ptr [rip + 0x5d99958]   ; -> 0x0abbe000
0x04e246a8: 48 0f af 81 18 01 00 00        imul     rax, qword ptr [rcx + 0x118]
0x04e246b0: 48 03 81 10 01 00 00           add      rax, qword ptr [rcx + 0x110]
0x04e246b7: c3                             ret      
0x04e246b8: 31 c0                          xor      eax, eax
0x04e246ba: c3                             ret      
; ...
0x056dcb60: 31 c0                          xor      eax, eax
0x056dcb62: 0f ba e1 18                    bt       ecx, 0x18
0x056dcb66: 48 0f 42 c2                    cmovb    rax, rdx
0x056dcb6a: c3                             ret      
```

#### E20. 0x04E681D0 (Kerosene's mod-component accessor, used by 0x01244DC0): same component through the per-archetype column table 0x0ABBF3B0 (works for any entity kind), 0 when absent

```asm
0x04e681d0: b8 11 05 00 00                 mov      eax, 0x511
0x04e681d5: 48 8d 15 d4 71 d5 05           lea      rdx, [rip + 0x5d571d4]   ; -> 0x0abbf3b0
0x04e681dc: c4 e2 78 f7 c1                 bextr    eax, ecx, eax
0x04e681e1: 4c 69 c0 38 02 00 00           imul     r8, rax, 0x238
0x04e681e8: 41 8b 44 10 14                 mov      eax, dword ptr [r8 + rdx + 0x14]
0x04e681ed: 85 c0                          test     eax, eax
0x04e681ef: 74 41                          je       0x4e68232
0x04e681f1: 4c 01 c2                       add      rdx, r8
0x04e681f4: 44 0f b6 42 78                 movzx    r8d, byte ptr [rdx + 0x78]
0x04e681f9: 41 81 f8 ff 00 00 00           cmp      r8d, 0xff
0x04e68200: 74 30                          je       0x4e68232
0x04e68202: 81 e1 ff ff 01 00              and      ecx, 0x1ffff
0x04e68208: 4c 8b 4a 20                    mov      r9, qword ptr [rdx + 0x20]
0x04e6820c: 0f af c1                       imul     eax, ecx
0x04e6820f: 44 01 c0                       add      eax, r8d
0x04e68212: 41 0f b7 04 41                 movzx    eax, word ptr [r9 + rax*2]
0x04e68217: 48 3d ff ff 00 00              cmp      rax, 0xffff
0x04e6821d: 74 13                          je       0x4e68232
0x04e6821f: 48 8b 4a 30                    mov      rcx, qword ptr [rdx + 0x30]
0x04e68223: 41 c1 e0 04                    shl      r8d, 4
0x04e68227: 4a 0f af 44 01 08              imul     rax, qword ptr [rcx + r8 + 8]
0x04e6822d: 4a 03 04 01                    add      rax, qword ptr [rcx + r8]
0x04e68231: c3                             ret      
0x04e68232: 31 c0                          xor      eax, eax
0x04e68234: c3                             ret      
```

#### E21. 0x03816DB0 = trainer `veh_get_available_categories`(ecs, {cap,count,data}*): the SLOTS of the car's kit (component +0x2E0 looked up in the kit store 0x0A922F20), not what is fitted; null-checked

```asm
0x03816db0: 41 57                          push     r15
0x03816db2: 41 56                          push     r14
0x03816db4: 41 55                          push     r13
0x03816db6: 41 54                          push     r12
0x03816db8: 56                             push     rsi
0x03816db9: 57                             push     rdi
0x03816dba: 55                             push     rbp
0x03816dbb: 53                             push     rbx
0x03816dbc: 48 83 ec 38                    sub      rsp, 0x38
0x03816dc0: 48 89 d6                       mov      rsi, rdx
0x03816dc3: e8 88 13 65 01                 call     0x4e68150
0x03816dc8: 48 85 c0                       test     rax, rax
0x03816dcb: 0f 84 ac 03 00 00              je       0x381717d
0x03816dd1: 48 8b 15 48 c1 10 07           mov      rdx, qword ptr [rip + 0x710c148]   ; -> 0x0a922f20
0x03816dd8: 48 85 d2                       test     rdx, rdx
0x03816ddb: 0f 84 9c 03 00 00              je       0x381717d
0x03816de1: 8b 80 e0 02 00 00              mov      eax, dword ptr [rax + 0x2e0]
0x03816de7: 85 c0                          test     eax, eax
0x03816de9: 0f 84 8e 03 00 00              je       0x381717d
0x03816def: 80 7a 20 01                    cmp      byte ptr [rdx + 0x20], 1
0x03816df3: 75 06                          jne      0x3816dfb
0x03816df5: 80 7a 21 01                    cmp      byte ptr [rdx + 0x21], 1
0x03816df9: 75 41                          jne      0x3816e3c
0x03816dfb: 8b 4a 14                       mov      ecx, dword ptr [rdx + 0x14]
0x03816dfe: 48 85 c9                       test     rcx, rcx
0x03816e01: 0f 84 76 03 00 00              je       0x381717d
0x03816e07: 48 8b 52 18                    mov      rdx, qword ptr [rdx + 0x18]
0x03816e0b: 4c 8b 05 ae d0 36 07           mov      r8, qword ptr [rip + 0x736d0ae]   ; -> 0x0ab83ec0
0x03816e12: 48 c1 e1 02                    shl      rcx, 2
0x03816e16: 45 31 c9                       xor      r9d, r9d
0x03816e19: 46 8b 14 0a                    mov      r10d, dword ptr [rdx + r9]
0x03816e1d: 4b 8d 3c 10                    lea      rdi, [r8 + r10]
0x03816e21: 4d 85 d2                       test     r10, r10
0x03816e24: 4c 0f 45 d7                    cmovne   r10, rdi
0x03816e28: 41 39 42 20                    cmp      dword ptr [r10 + 0x20], eax
0x03816e2c: 74 60                          je       0x3816e8e
0x03816e2e: 49 83 c1 04                    add      r9, 4
0x03816e32: 4c 39 c9                       cmp      rcx, r9
0x03816e35: 75 e2                          jne      0x3816e19
0x03816e37: e9 41 03 00 00                 jmp      0x381717d
```

#### E22. Game heap pair: 0x04D9C140(align, size) grows those arrays; trainer `game_heap_free` 0x04D9C130 frees them

```asm
0x04d9c130: e9 1b 00 00 00                 jmp      0x4d9c150
; ...
0x04d9c140: 48 89 c8                       mov      rax, rcx
0x04d9c143: 48 89 d1                       mov      rcx, rdx
0x04d9c146: 48 89 c2                       mov      rdx, rax
0x04d9c149: e9 12 00 00 00                 jmp      0x4d9c160
```

#### E23. `SET_VEHICLE_MOD_KIT` inner 0x04A9CCF0: takes an index (> 0, or -1), null-checks the component and writes +0x518 (byte) / +0x51C (float) through 0x03D45FF0 / 0x03D46040 - not the kit hash at +0x2E0

```asm
0x04a9cd1c: 85 f6                          test     esi, esi
0x04a9cd1e: 0f 9e c1                       setle    cl
0x04a9cd21: 83 fe ff                       cmp      esi, -1
0x04a9cd24: 0f 95 c2                       setne    dl
0x04a9cd27: 84 d1                          test     cl, dl
0x04a9cd29: 75 24                          jne      0x4a9cd4f
0x04a9cd2b: 8b 88 9c 00 00 00              mov      ecx, dword ptr [rax + 0x9c]
0x04a9cd31: e8 1a b4 3c 00                 call     0x4e68150
0x04a9cd36: 48 85 c0                       test     rax, rax
0x04a9cd39: 74 14                          je       0x4a9cd4f
0x04a9cd3b: 48 89 c1                       mov      rcx, rax
0x04a9cd3e: 83 fe ff                       cmp      esi, -1
0x04a9cd41: 74 13                          je       0x4a9cd56
0x04a9cd43: 89 f2                          mov      edx, esi
0x04a9cd45: 48 83 c4 30                    add      rsp, 0x30
0x04a9cd49: 5e                             pop      rsi
0x04a9cd4a: e9 a1 92 2a ff                 jmp      0x3d45ff0
0x04a9cd4f: 90                             nop      
0x04a9cd50: 48 83 c4 30                    add      rsp, 0x30
0x04a9cd54: 5e                             pop      rsi
0x04a9cd55: c3                             ret      
0x04a9cd56: 48 83 c4 30                    add      rsp, 0x30
0x04a9cd5a: 5e                             pop      rsi
; ...
0x03d45ff0: 56                             push     rsi
0x03d45ff1: 57                             push     rdi
0x03d45ff2: 48 83 ec 28                    sub      rsp, 0x28
0x03d45ff6: 48 89 ce                       mov      rsi, rcx
0x03d45ff9: 48 8b 89 98 02 00 00           mov      rcx, qword ptr [rcx + 0x298]
0x03d46000: 48 85 c9                       test     rcx, rcx
0x03d46003: 74 25                          je       0x3d4602a
0x03d46005: 0f be fa                       movsx    edi, dl
0x03d46008: 89 fa                          mov      edx, edi
0x03d4600a: e8 71 02 13 01                 call     0x4e76280
0x03d4600f: c5 fa 2a c0                    vcvtsi2ss xmm0, xmm0, eax
0x03d46013: c5 fa 58 05 2d 0f 28 02        vaddss   xmm0, xmm0, dword ptr [rip + 0x2280f2d]   ; -> 0x05fc6f48
0x03d4601b: c5 fa 11 86 1c 05 00 00        vmovss   dword ptr [rsi + 0x51c], xmm0
0x03d46023: 40 88 be 18 05 00 00           mov      byte ptr [rsi + 0x518], dil
0x03d4602a: 48 83 c4 28                    add      rsp, 0x28
0x03d4602e: 5f                             pop      rdi
0x03d4602f: 5e                             pop      rsi
0x03d46030: c3                             ret      
; ...
0x03d46040: c6 81 18 05 00 00 ff           mov      byte ptr [rcx + 0x518], 0xff
0x03d46047: c7 81 1c 05 00 00 00 00 80 bf  mov      dword ptr [rcx + 0x51c], 0xbf800000
0x03d46051: c3                             ret      
```

#### P1. 0x019E4E60 = trainer `apply_metaped_item_direct`(ped, &handle12, mode, extra, &delegateA32, &delegateB32): copies both 32-byte delegates (never pass NULL), calls 0x02778520, and on failure calls delegate B only if its function pointer is set (zeroed delegates are safe)

```asm
0x019e4e60: 56                             push     rsi
0x019e4e61: 57                             push     rdi
0x019e4e62: 53                             push     rbx
0x019e4e63: 48 81 ec 90 00 00 00           sub      rsp, 0x90
0x019e4e6a: 48 8b b4 24 d8 00 00 00        mov      rsi, qword ptr [rsp + 0xd8]
0x019e4e72: 48 8b 84 24 d0 00 00 00        mov      rax, qword ptr [rsp + 0xd0]
0x019e4e7a: 4c 8d 54 24 70                 lea      r10, [rsp + 0x70]
0x019e4e7f: 4c 8d 5c 24 50                 lea      r11, [rsp + 0x50]
0x019e4e84: c5 fc 10 06                    vmovups  ymm0, ymmword ptr [rsi]
0x019e4e88: c4 c1 7c 11 02                 vmovups  ymmword ptr [r10], ymm0
0x019e4e8d: c5 fc 10 00                    vmovups  ymm0, ymmword ptr [rax]
0x019e4e91: 48 8d 44 24 40                 lea      rax, [rsp + 0x40]
0x019e4e96: c4 c1 7c 11 03                 vmovups  ymmword ptr [r11], ymm0
0x019e4e9b: 48 8b 3a                       mov      rdi, qword ptr [rdx]
0x019e4e9e: 48 89 38                       mov      qword ptr [rax], rdi
0x019e4ea1: 8b 52 08                       mov      edx, dword ptr [rdx + 8]
0x019e4ea4: 4c 89 4c 24 28                 mov      qword ptr [rsp + 0x28], r9
0x019e4ea9: 45 31 c9                       xor      r9d, r9d
0x019e4eac: 4c 89 54 24 38                 mov      qword ptr [rsp + 0x38], r10
0x019e4eb1: 4c 89 5c 24 30                 mov      qword ptr [rsp + 0x30], r11
0x019e4eb6: 48 c7 44 24 20 00 00 00 00     mov      qword ptr [rsp + 0x20], 0
0x019e4ebf: 89 50 08                       mov      dword ptr [rax + 8], edx
0x019e4ec2: 48 89 c2                       mov      rdx, rax
0x019e4ec5: c5 f8 77                       vzeroupper 
0x019e4ec8: e8 53 36 d9 00                 call     0x2778520
0x019e4ecd: 84 c0                          test     al, al
0x019e4ecf: 75 1b                          jne      0x19e4eec
0x019e4ed1: 48 8b 56 08                    mov      rdx, qword ptr [rsi + 8]
0x019e4ed5: 48 85 d2                       test     rdx, rdx
0x019e4ed8: 74 12                          je       0x19e4eec
0x019e4eda: 48 8b 0e                       mov      rcx, qword ptr [rsi]
0x019e4edd: 89 c3                          mov      ebx, eax
0x019e4edf: 48 85 c9                       test     rcx, rcx
0x019e4ee2: 74 04                          je       0x19e4ee8
0x019e4ee4: ff d2                          call     rdx
0x019e4ee6: eb 02                          jmp      0x19e4eea
0x019e4ee8: ff d2                          call     rdx
0x019e4eea: 89 d8                          mov      eax, ebx
0x019e4eec: 48 81 c4 90 00 00 00           add      rsp, 0x90
0x019e4ef3: 5b                             pop      rbx
0x019e4ef4: 5f                             pop      rdi
0x019e4ef5: 5e                             pop      rsi
0x019e4ef6: c3                             ret      
```

#### P2. 0x02778520 apply core: preconditions only (ped non-null, queue 0x07895AD8.. not full, [ped+0x28] set, MetaPed object 0x00FE83B0(ped+0x9C), item record 0x02778940, LOD 0x055B1FC0, record +0x3D8, <= 0x17 pending); no reference to the local player anywhere in it

```asm
0x02778520: 41 57                          push     r15
0x02778522: 41 56                          push     r14
0x02778524: 41 55                          push     r13
0x02778526: 41 54                          push     r12
0x02778528: 56                             push     rsi
0x02778529: 57                             push     rdi
0x0277852a: 55                             push     rbp
0x0277852b: 53                             push     rbx
0x0277852c: 48 81 ec 08 01 00 00           sub      rsp, 0x108
0x02778533: 48 89 ce                       mov      rsi, rcx
0x02778536: 49 89 d6                       mov      r14, rdx
0x02778539: 8b 0d a1 d5 11 05              mov      ecx, dword ptr [rip + 0x511d5a1]   ; -> 0x07895ae0
0x0277853f: 8b 15 97 d5 11 05              mov      edx, dword ptr [rip + 0x511d597]   ; -> 0x07895adc
0x02778545: 31 c0                          xor      eax, eax
0x02778547: 48 85 f6                       test     rsi, rsi
0x0277854a: 0f 84 c9 03 00 00              je       0x2778919
0x02778550: 29 d1                          sub      ecx, edx
0x02778552: 81 f9 ff 00 00 00              cmp      ecx, 0xff
0x02778558: 0f 87 bb 03 00 00              ja       0x2778919
0x0277855e: 48 83 7e 28 00                 cmp      qword ptr [rsi + 0x28], 0
0x02778563: 0f 84 c4 03 00 00              je       0x277892d
0x02778569: 8b 8e 9c 00 00 00              mov      ecx, dword ptr [rsi + 0x9c]
0x0277856f: 44 89 cd                       mov      ebp, r9d
0x02778572: 44 88 44 24 47                 mov      byte ptr [rsp + 0x47], r8b
0x02778577: e8 34 fe 86 fe                 call     0xfe83b0
0x0277857c: 48 85 c0                       test     rax, rax
0x0277857f: 0f 84 a8 03 00 00              je       0x277892d
0x02778585: 41 8b 56 08                    mov      edx, dword ptr [r14 + 8]
0x02778589: 48 8d 4c 24 70                 lea      rcx, [rsp + 0x70]
0x0277858e: 49 89 c4                       mov      r12, rax
0x02778591: 89 51 08                       mov      dword ptr [rcx + 8], edx
0x02778594: 49 8b 06                       mov      rax, qword ptr [r14]
0x02778597: 48 89 01                       mov      qword ptr [rcx], rax
0x0277859a: e8 a1 03 00 00                 call     0x2778940
0x0277859f: 48 85 c0                       test     rax, rax
0x027785a2: 0f 84 85 03 00 00              je       0x277892d
0x027785a8: 41 8a 56 0a                    mov      dl, byte ptr [r14 + 0xa]
0x027785ac: 8a 48 39                       mov      cl, byte ptr [rax + 0x39]
0x027785af: 48 89 c7                       mov      rdi, rax
0x027785b2: 41 89 d7                       mov      r15d, edx
0x027785b5: e8 06 9a e3 02                 call     0x55b1fc0
0x027785ba: 84 c0                          test     al, al
0x027785bc: 0f 84 6b 03 00 00              je       0x277892d
0x027785c2: 48 8b 9c 24 70 01 00 00        mov      rbx, qword ptr [rsp + 0x170]
0x027785ca: 48 39 9f d8 03 00 00           cmp      qword ptr [rdi + 0x3d8], rbx
0x027785d1: 0f 85 56 03 00 00              jne      0x277892d
0x027785d7: 4c 89 e1                       mov      rcx, r12
0x027785da: e8 c1 f3 e4 fd                 call     0x5c79a0
0x027785df: 83 78 04 17                    cmp      dword ptr [rax + 4], 0x17
0x027785e3: 0f 87 44 03 00 00              ja       0x277892d
```

#### P3. 0x01A67930 = trainer `build_metaped_item_handle_12b`(out, item, type, variation): kind nibble 1 = item

```asm
0x01a67930: 56                             push     rsi
0x01a67931: 57                             push     rdi
0x01a67932: 55                             push     rbp
0x01a67933: 53                             push     rbx
0x01a67934: 48 83 ec 28                    sub      rsp, 0x28
0x01a67938: 44 89 c0                       mov      eax, r8d
0x01a6793b: 44 89 c5                       mov      ebp, r8d
0x01a6793e: 89 11                          mov      dword ptr [rcx], edx
0x01a67940: 44 89 49 04                    mov      dword ptr [rcx + 4], r9d
0x01a67944: 66 c7 41 09 00 03              mov      word ptr [rcx + 9], 0x300
0x01a6794a: 48 89 ce                       mov      rsi, rcx
0x01a6794d: c6 41 0b ff                    mov      byte ptr [rcx + 0xb], 0xff
0x01a67951: 44 89 cf                       mov      edi, r9d
0x01a67954: 89 d3                          mov      ebx, edx
0x01a67956: c0 e0 04                       shl      al, 4
0x01a67959: 40 80 e5 0f                    and      bpl, 0xf
0x01a6795d: fe c0                          inc      al
0x01a6795f: 88 41 08                       mov      byte ptr [rcx + 8], al
0x01a67962: 89 e9                          mov      ecx, ebp
0x01a67964: e8 57 00 3e 02                 call     0x3e479c0
```

#### P4. 0x019E4DD0 = trainer `is_metaped_handle_loaded`

```asm
0x019e4dd0: 56                             push     rsi
0x019e4dd1: 57                             push     rdi
0x019e4dd2: 48 83 ec 28                    sub      rsp, 0x28
0x019e4dd6: 48 89 ce                       mov      rsi, rcx
0x019e4dd9: 48 8d 7c 24 20                 lea      rdi, [rsp + 0x20]
0x019e4dde: 48 89 f9                       mov      rcx, rdi
0x019e4de1: 48 89 f2                       mov      rdx, rsi
0x019e4de4: e8 87 23 16 ff                 call     0xb47170
0x019e4de9: 8a 56 0a                       mov      dl, byte ptr [rsi + 0xa]
0x019e4dec: 48 89 f9                       mov      rcx, rdi
0x019e4def: e8 cc 2e db 00                 call     0x2797cc0
0x019e4df4: 90                             nop      
0x019e4df5: 48 83 c4 28                    add      rsp, 0x28
0x019e4df9: 5f                             pop      rdi
0x019e4dfa: 5e                             pop      rsi
0x019e4dfb: c3                             ret      
```

#### P5. 0x02797AE0 = trainer `stream_and_apply_metaped_outfit`(token*, ped, mode, &outfit12, detail, filter): pool handle of ANY ped (ped pool 0x0ABB6918), game-owned delegates 0x02797BD0 / 0x02797BE0 / 0x02797CA0 / 0x00AC0700 / 0x00004380, then 0x007A0E80 (stream request) - no script callback needed

```asm
0x02797ae0: 56                             push     rsi
0x02797ae1: 57                             push     rdi
0x02797ae2: 48 81 ec 98 00 00 00           sub      rsp, 0x98
0x02797ae9: 4d 89 ca                       mov      r10, r9
0x02797aec: 45 89 c3                       mov      r11d, r8d
0x02797aef: 4c 8b 8c 24 d8 00 00 00        mov      r9, qword ptr [rsp + 0xd8]
0x02797af7: 44 8a 84 24 d0 00 00 00        mov      r8b, byte ptr [rsp + 0xd0]
0x02797aff: 48 85 d2                       test     rdx, rdx
0x02797b02: 74 2a                          je       0x2797b2e
0x02797b04: 48 8b 35 0d ee 41 08           mov      rsi, qword ptr [rip + 0x841ee0d]   ; -> 0x0abb6918
0x02797b0b: 48 2b 16                       sub      rdx, qword ptr [rsi]
0x02797b0e: 8b 7e 08                       mov      edi, dword ptr [rsi + 8]
0x02797b11: 48 89 d0                       mov      rax, rdx
0x02797b14: 31 d2                          xor      edx, edx
0x02797b16: 48 f7 f7                       div      rdi
0x02797b19: 48 8b 76 28                    mov      rsi, qword ptr [rsi + 0x28]
0x02797b1d: ba 00 00 fe ff                 mov      edx, 0xfffe0000
0x02797b22: 25 ff ff 01 00                 and      eax, 0x1ffff
0x02797b27: 23 14 86                       and      edx, dword ptr [rsi + rax*4]
0x02797b2a: 09 c2                          or       edx, eax
0x02797b2c: eb 05                          jmp      0x2797b33
0x02797b2e: ba ff ff 01 00                 mov      edx, 0x1ffff
0x02797b33: 48 8d 44 24 44                 lea      rax, [rsp + 0x44]
0x02797b38: 48 8d 35 91 00 00 00           lea      rsi, [rip + 0x91]   ; -> 0x02797bd0
0x02797b3f: 48 8d 3d ba 8b 32 fe           lea      rdi, [rip - 0x1cd7446]   ; -> 0x00ac0700
0x02797b46: 89 10                          mov      dword ptr [rax], edx
0x02797b48: 49 8b 12                       mov      rdx, qword ptr [r10]
0x02797b4b: 48 89 50 04                    mov      qword ptr [rax + 4], rdx
0x02797b4f: 41 8b 52 08                    mov      edx, dword ptr [r10 + 8]
0x02797b53: 89 50 0c                       mov      dword ptr [rax + 0xc], edx
0x02797b56: 44 88 58 10                    mov      byte ptr [rax + 0x10], r11b
0x02797b5a: 4c 8d 5c 24 38                 lea      r11, [rsp + 0x38]
0x02797b5f: 41 8b 52 08                    mov      edx, dword ptr [r10 + 8]
0x02797b63: 41 89 53 08                    mov      dword ptr [r11 + 8], edx
0x02797b67: 49 8b 12                       mov      rdx, qword ptr [r10]
0x02797b6a: 49 89 13                       mov      qword ptr [r11], rdx
0x02797b6d: 48 8d 54 24 78                 lea      rdx, [rsp + 0x78]
0x02797b72: 4c 89 1a                       mov      qword ptr [rdx], r11
0x02797b75: 48 89 72 08                    mov      qword ptr [rdx + 8], rsi
0x02797b79: 48 8d 35 00 c8 86 fd           lea      rsi, [rip - 0x2793800]   ; -> 0x00004380
0x02797b80: 48 89 7a 10                    mov      qword ptr [rdx + 0x10], rdi
0x02797b84: 4c 8d 5c 24 58                 lea      r11, [rsp + 0x58]
0x02797b89: 48 8d 3d 10 01 00 00           lea      rdi, [rip + 0x110]   ; -> 0x02797ca0
0x02797b90: 48 89 54 24 28                 mov      qword ptr [rsp + 0x28], rdx
0x02797b95: 48 89 72 18                    mov      qword ptr [rdx + 0x18], rsi
0x02797b99: 48 8d 35 40 00 00 00           lea      rsi, [rip + 0x40]   ; -> 0x02797be0
0x02797ba0: 49 89 03                       mov      qword ptr [r11], rax
0x02797ba3: 4c 89 d2                       mov      rdx, r10
0x02797ba6: 4c 89 5c 24 20                 mov      qword ptr [rsp + 0x20], r11
0x02797bab: 49 89 73 08                    mov      qword ptr [r11 + 8], rsi
0x02797baf: 48 8d 35 ca c7 86 fd           lea      rsi, [rip - 0x2793836]   ; -> 0x00004380
0x02797bb6: 49 89 7b 10                    mov      qword ptr [r11 + 0x10], rdi
0x02797bba: 49 89 73 18                    mov      qword ptr [r11 + 0x18], rsi
0x02797bbe: e8 bd 92 00 fe                 call     0x7a0e80
0x02797bc3: 90                             nop      
0x02797bc4: 48 81 c4 98 00 00 00           add      rsp, 0x98
0x02797bcb: 5f                             pop      rdi
0x02797bcc: 5e                             pop      rsi
0x02797bcd: c3                             ret      
```

#### P6. 0x027AB720 = trainer `metaped_remove_categories` (Kerosene's removal; signature matches): any CPed, flags 0 -> ped default from 0x04E59150 +0x2A

```asm
0x027ab720: 41 56                          push     r14
0x027ab722: 56                             push     rsi
0x027ab723: 57                             push     rdi
0x027ab724: 55                             push     rbp
0x027ab725: 53                             push     rbx
0x027ab726: 48 83 ec 30                    sub      rsp, 0x30
0x027ab72a: 48 85 c9                       test     rcx, rcx
0x027ab72d: 74 48                          je       0x27ab777
0x027ab72f: 83 7a 08 00                    cmp      dword ptr [rdx + 8], 0
0x027ab733: 48 89 d7                       mov      rdi, rdx
0x027ab736: 74 3f                          je       0x27ab777
0x027ab738: 8b a9 9c 00 00 00              mov      ebp, dword ptr [rcx + 0x9c]
0x027ab73e: 44 89 cb                       mov      ebx, r9d
0x027ab741: 4c 89 c6                       mov      rsi, r8
0x027ab744: 89 e9                          mov      ecx, ebp
0x027ab746: e8 65 cc 83 fe                 call     0xfe83b0
0x027ab74b: 49 89 c6                       mov      r14, rax
0x027ab74e: 84 db                          test     bl, bl
0x027ab750: 75 0a                          jne      0x27ab75c
0x027ab752: 89 e9                          mov      ecx, ebp
0x027ab754: e8 f7 d9 6a 02                 call     0x4e59150
0x027ab759: 8a 58 2a                       mov      bl, byte ptr [rax + 0x2a]
0x027ab75c: c5 f8 10 07                    vmovups  xmm0, xmmword ptr [rdi]
0x027ab760: 48 8d 54 24 20                 lea      rdx, [rsp + 0x20]
0x027ab765: 4c 89 f1                       mov      rcx, r14
0x027ab768: 41 89 d8                       mov      r8d, ebx
0x027ab76b: 49 89 f1                       mov      r9, rsi
0x027ab76e: c5 f8 29 02                    vmovaps  xmmword ptr [rdx], xmm0
0x027ab772: e8 09 d1 1e 01                 call     0x3998880
0x027ab777: 90                             nop      
0x027ab778: 48 83 c4 30                    add      rsp, 0x30
0x027ab77c: 5b                             pop      rbx
0x027ab77d: 5d                             pop      rbp
0x027ab77e: 5f                             pop      rdi
0x027ab77f: 5e                             pop      rsi
0x027ab780: 41 5e                          pop      r14
0x027ab782: c3                             ret      
```

#### P7. The MetaPed object's component list (0x03998880 passes object+0xC8 to 0x027A9AA0): count +0x98 (object +0x160), blocks of 3 at +0xA0 (object +0x168), entries 0x28 apart, definition +0x54 category, +0x50 item

```asm
0x03998880: 41 57                          push     r15
0x03998882: 41 56                          push     r14
0x03998884: 41 54                          push     r12
0x03998886: 56                             push     rsi
0x03998887: 57                             push     rdi
0x03998888: 55                             push     rbp
0x03998889: 53                             push     rbx
0x0399888a: 48 83 ec 40                    sub      rsp, 0x40
0x0399888e: c5 f8 57 c0                    vxorps   xmm0, xmm0, xmm0
0x03998892: 4c 89 cf                       mov      rdi, r9
0x03998895: 44 89 c3                       mov      ebx, r8d
0x03998898: 49 89 d6                       mov      r14, rdx
0x0399889b: 48 89 ce                       mov      rsi, rcx
0x0399889e: c5 f8 29 44 24 20              vmovaps  xmmword ptr [rsp + 0x20], xmm0
0x039988a4: 44 8b 7a 08                    mov      r15d, dword ptr [rdx + 8]
0x039988a8: 4d 85 ff                       test     r15, r15
0x039988ab: 74 1f                          je       0x39988cc
0x039988ad: 4c 89 f8                       mov      rax, r15
0x039988b0: b9 04 00 00 00                 mov      ecx, 4
0x039988b5: 48 c1 e0 02                    shl      rax, 2
0x039988b9: 48 8d 14 80                    lea      rdx, [rax + rax*4]
0x039988bd: e8 7e 38 40 01                 call     0x4d9c140
0x039988c2: 48 89 44 24 28                 mov      qword ptr [rsp + 0x28], rax
0x039988c7: 44 89 7c 24 20                 mov      dword ptr [rsp + 0x20], r15d
0x039988cc: c4 c1 78 10 06                 vmovups  xmm0, xmmword ptr [r14]
0x039988d1: 48 8d 54 24 30                 lea      rdx, [rsp + 0x30]
0x039988d6: 48 8d 8e c8 00 00 00           lea      rcx, [rsi + 0xc8]
0x039988dd: 4c 8d 44 24 20                 lea      r8, [rsp + 0x20]
0x039988e2: c5 f8 29 02                    vmovaps  xmmword ptr [rdx], xmm0
0x039988e6: e8 b5 11 e1 fe                 call     0x27a9aa0
; ...
0x027a9ab0: 44 8b b1 98 00 00 00           mov      r14d, dword ptr [rcx + 0x98]
0x027a9ab7: 41 ff ce                       dec      r14d
0x027a9aba: 0f 88 df 00 00 00              js       0x27a9b9f
; ...
0x027a9ae2: 44 89 f2                       mov      edx, r14d
0x027a9ae5: 45 89 f1                       mov      r9d, r14d
0x027a9ae8: 48 c1 e1 02                    shl      rcx, 2
0x027a9aec: 49 0f af d7                    imul     rdx, r15
0x027a9af0: 48 c1 ea 21                    shr      rdx, 0x21
0x027a9af4: 44 8d 04 52                    lea      r8d, [rdx + rdx*2]
0x027a9af8: 45 29 c1                       sub      r9d, r8d
0x027a9afb: 4f 8d 24 89                    lea      r12, [r9 + r9*4]
0x027a9aff: 45 31 c9                       xor      r9d, r9d
0x027a9b02: 49 c1 e4 03                    shl      r12, 3
0x027a9b06: 4c 03 a4 d3 a0 00 00 00        add      r12, qword ptr [rbx + rdx*8 + 0xa0]
0x027a9b0e: 48 8b 17                       mov      rdx, qword ptr [rdi]
0x027a9b11: 4d 8b 04 24                    mov      r8, qword ptr [r12]
0x027a9b15: 45 8b 40 54                    mov      r8d, dword ptr [r8 + 0x54]
0x027a9b19: 46 39 04 0a                    cmp      dword ptr [rdx + r9], r8d
0x027a9b1d: 74 0b                          je       0x27a9b2a
; ...
0x027a9b5c: 49 8b 04 24                    mov      rax, qword ptr [r12]
0x027a9b60: 8b 50 50                       mov      edx, dword ptr [rax + 0x50]
```

#### P8. 0x03E99E20 = trainer `remove_shop_item_by_cat` (`PED::_REMOVE_OUTFIT_KIT_FROM_PED` inner): takes any ped's 16-byte handle, CPed via 0x0526E340, MetaPed type 0x02799490, item lookup 0x00065FB0

```asm
0x03e99e20: 56                             push     rsi
0x03e99e21: 57                             push     rdi
0x03e99e22: 53                             push     rbx
0x03e99e23: 48 83 ec 30                    sub      rsp, 0x30
0x03e99e27: c5 f9 6f 01                    vmovdqa  xmm0, xmmword ptr [rcx]
0x03e99e2b: c4 e2 79 17 c0                 vptest   xmm0, xmm0
0x03e99e30: 0f 84 a3 00 00 00              je       0x3e99ed9
0x03e99e36: c4 e3 79 16 c0 01              vpextrd  eax, xmm0, 1
0x03e99e3c: 89 d6                          mov      esi, edx
0x03e99e3e: c4 e3 79 16 c2 03              vpextrd  edx, xmm0, 3
0x03e99e44: c5 f9 7e c1                    vmovd    ecx, xmm0
0x03e99e48: c4 c3 79 16 c0 02              vpextrd  r8d, xmm0, 2
0x03e99e4e: 48 c1 e2 20                    shl      rdx, 0x20
0x03e99e52: 48 c1 e0 20                    shl      rax, 0x20
0x03e99e56: 49 09 d0                       or       r8, rdx
0x03e99e59: 48 09 c1                       or       rcx, rax
0x03e99e5c: 48 89 4c 24 20                 mov      qword ptr [rsp + 0x20], rcx
0x03e99e61: 4c 89 44 24 28                 mov      qword ptr [rsp + 0x28], r8
0x03e99e66: 74 71                          je       0x3e99ed9
0x03e99e68: 48 8d 4c 24 20                 lea      rcx, [rsp + 0x20]
0x03e99e6d: e8 ce 44 3d 01                 call     0x526e340
0x03e99e72: 48 85 c0                       test     rax, rax
0x03e99e75: 74 62                          je       0x3e99ed9
0x03e99e77: 48 89 c7                       mov      rdi, rax
0x03e99e7a: 48 8b 40 20                    mov      rax, qword ptr [rax + 0x20]
0x03e99e7e: 48 85 c0                       test     rax, rax
0x03e99e81: 74 06                          je       0x3e99e89
0x03e99e83: 48 8b 48 60                    mov      rcx, qword ptr [rax + 0x60]
0x03e99e87: eb 02                          jmp      0x3e99e8b
0x03e99e89: 31 c9                          xor      ecx, ecx
0x03e99e8b: e8 00 f6 8f fe                 call     0x2799490
0x03e99e90: 89 c1                          mov      ecx, eax
0x03e99e92: 89 f2                          mov      edx, esi
0x03e99e94: 89 c3                          mov      ebx, eax
0x03e99e96: e8 15 c1 1c fc                 call     0x65fb0
0x03e99e9b: 48 85 c0                       test     rax, rax
0x03e99e9e: 74 17                          je       0x3e99eb7
0x03e99ea0: 8b 8f 9c 00 00 00              mov      ecx, dword ptr [rdi + 0x9c]
0x03e99ea6: 89 f2                          mov      edx, esi
0x03e99ea8: 45 31 c0                       xor      r8d, r8d
```

#### P9. Kerosene's routines, first bytes on our exe (signatures in NOTES): 0x0526E340, 0x00FE83B0, 0x01AD8D40, 0x01AD8A60, 0x02772770, 0x027993D0, 0x0384FD20, 0x01CF4740

```asm
0x0526e340: 56                             push     rsi
0x0526e341: 48 83 ec 20                    sub      rsp, 0x20
0x0526e345: e8 86 8f 1c fb                 call     0x4372d0
; ...
0x00fe83b0: 89 c8                          mov      eax, ecx
0x00fe83b2: 25 00 00 3e 00                 and      eax, 0x3e0000
0x00fe83b7: 3d 00 00 06 00                 cmp      eax, 0x60000
0x00fe83bc: 75 34                          jne      0xfe83f2
; ...
0x01ad8d40: 56                             push     rsi
0x01ad8d41: 57                             push     rdi
0x01ad8d42: 53                             push     rbx
0x01ad8d43: 48 83 ec 20                    sub      rsp, 0x20
0x01ad8d47: 48 89 ce                       mov      rsi, rcx
; ...
0x01ad8a60: 41 b0 02                       mov      r8b, 2
0x01ad8a63: e9 a8 03 00 00                 jmp      0x1ad8e10
; ...
0x02772770: 55                             push     rbp
0x02772771: 41 57                          push     r15
0x02772773: 41 56                          push     r14
0x02772775: 41 55                          push     r13
0x02772777: 41 54                          push     r12
0x02772779: 56                             push     rsi
0x0277277a: 57                             push     rdi
0x0277277b: 53                             push     rbx
0x0277277c: 48 81 ec a8 00 00 00           sub      rsp, 0xa8
; ...
0x027993d0: 41 56                          push     r14
0x027993d2: 56                             push     rsi
0x027993d3: 57                             push     rdi
0x027993d4: 53                             push     rbx
0x027993d5: 48 81 ec 98 00 00 00           sub      rsp, 0x98
0x027993dc: 89 ce                          mov      esi, ecx
; ...
0x0384fd20: 56                             push     rsi
0x0384fd21: 57                             push     rdi
0x0384fd22: 48 83 ec 78                    sub      rsp, 0x78
0x0384fd26: 44 8b 01                       mov      r8d, dword ptr [rcx]
0x0384fd29: 49 81 f8 ff ff 01 00           cmp      r8, 0x1ffff
0x0384fd30: 0f 84 da 00 00 00              je       0x384fe10
; ...
0x01cf4740: 41 57                          push     r15
0x01cf4742: 41 56                          push     r14
0x01cf4744: 56                             push     rsi
0x01cf4745: 57                             push     rdi
0x01cf4746: 55                             push     rbp
0x01cf4747: 53                             push     rbx
0x01cf4748: 48 81 ec c8 02 00 00           sub      rsp, 0x2c8
0x01cf474f: 48 89 cf                       mov      rdi, rcx
0x01cf4752: 48 85 d2                       test     rdx, rdx
```

#### P10. 0x01CF4740 (Kerosene's "re-dress"): called from RESURRECT_PED's chain (0x02963850 at 0x029639D2) and from `warp_ped_into_vehicle` 0x01628870 (at 0x01628D2C); works on category 0xBCC9A791 (joaat "headphones") via 0x01AD8AB0 and 0x027AB6C0 before filling (0x02772770) and building (0x027993D0)

```asm
0x029639c8: e8 e3 c6 ee 00                 call     0x38500b0
0x029639cd: 48 89 f9                       mov      rcx, rdi
0x029639d0: 31 d2                          xor      edx, edx
0x029639d2: e8 69 0d 39 ff                 call     0x1cf4740
; ...
0x01628870: 41 57                          push     r15
0x01628872: 41 56                          push     r14
0x01628874: 41 55                          push     r13
; ...
0x01628d24: 72 0b                          jb       0x1628d31
0x01628d26: 48 89 f1                       mov      rcx, rsi
0x01628d29: 48 89 fa                       mov      rdx, rdi
0x01628d2c: e8 0f ba 6c 00                 call     0x1cf4740
; ...
0x01cf4806: e8 35 79 0a 03                 call     0x4d9c140
0x01cf480b: 89 f1                          mov      ecx, esi
0x01cf480d: ba 91 a7 c9 bc                 mov      edx, 0xbcc9a791
0x01cf4812: 49 89 d8                       mov      r8, rbx
0x01cf4815: 48 89 43 08                    mov      qword ptr [rbx + 8], rax
0x01cf4819: c7 03 01 00 00 00              mov      dword ptr [rbx], 1
0x01cf481f: e8 8c 42 de ff                 call     0x1ad8ab0
0x01cf4824: 84 c0                          test     al, al
0x01cf4826: 75 3f                          jne      0x1cf4867
0x01cf4828: c7 44 24 3c 00 00 00 00        mov      dword ptr [rsp + 0x3c], 0
0x01cf4830: 48 8b 4c 24 40                 mov      rcx, qword ptr [rsp + 0x40]
0x01cf4835: 48 85 c9                       test     rcx, rcx
0x01cf4838: 74 05                          je       0x1cf483f
0x01cf483a: e8 f1 78 0a 03                 call     0x4d9c130
0x01cf483f: 89 f1                          mov      ecx, esi
0x01cf4841: e8 2a 42 de ff                 call     0x1ad8a70
0x01cf4846: e9 29 ff ff ff                 jmp      0x1cf4774
0x01cf484b: 89 f1                          mov      ecx, esi
0x01cf484d: ba 91 a7 c9 bc                 mov      edx, 0xbcc9a791
0x01cf4852: 41 b0 01                       mov      r8b, 1
0x01cf4855: 45 31 c9                       xor      r9d, r9d
0x01cf4858: c6 44 24 20 00                 mov      byte ptr [rsp + 0x20], 0
0x01cf485d: e8 5e 6e ab 00                 call     0x27ab6c0
```

#### P11. RESURRECT_PED inner 0x04BE41A0 reaches 0x02963850

```asm
0x04be4266: 66 c7 47 44 00 01              mov      word ptr [rdi + 0x44], 0x100
0x04be426c: 88 47 46                       mov      byte ptr [rdi + 0x46], al
0x04be426f: c5 f8 77                       vzeroupper 
0x04be4272: e8 d9 f5 d7 fd                 call     0x2963850
```

#### P12. Script-callback lookup 0x01C17700 (current script thread from TLS gs:[0x58], +0x1478): called by the inners of `_FETCH_OUTFIT_COLLECTION_KITS_ASYNC` (0x03EB5E50 at 0x03EB5E90) and `_ADD_INVENTORY_ITEM_TO_PED` (0x03EB9110 at 0x03EB91C5)

```asm
0x01c17700: 41 56                          push     r14
0x01c17702: 56                             push     rsi
0x01c17703: 57                             push     rdi
0x01c17704: 55                             push     rbp
0x01c17705: 53                             push     rbx
0x01c17706: 48 83 ec 50                    sub      rsp, 0x50
0x01c1770a: 48 89 d7                       mov      rdi, rdx
0x01c1770d: 8b 05 19 14 1f 05              mov      eax, dword ptr [rip + 0x51f1419]   ; -> 0x06e08b2c
0x01c17713: 65 48 8b 14 25 58 00 00 00     mov      rdx, qword ptr gs:[0x58]
0x01c1771c: 44 89 c3                       mov      ebx, r8d
0x01c1771f: 48 89 ce                       mov      rsi, rcx
0x01c17722: 48 8b 04 c2                    mov      rax, qword ptr [rdx + rax*8]
0x01c17726: 80 b8 08 00 00 00 00           cmp      byte ptr [rax + 8], 0
0x01c1772d: 0f 84 18 01 00 00              je       0x1c1784b
0x01c17733: 65 48 8b 04 25 58 00 00 00     mov      rax, qword ptr gs:[0x58]
0x01c1773c: 48 8b 00                       mov      rax, qword ptr [rax]
0x01c1773f: 48 8b 88 78 14 00 00           mov      rcx, qword ptr [rax + 0x1478]
0x01c17746: 48 8b 01                       mov      rax, qword ptr [rcx]
0x01c17749: ff 50 20                       call     qword ptr [rax + 0x20]
; ...
0x03eb5e86: 48 8d 4c 24 58                 lea      rcx, [rsp + 0x58]
0x03eb5e8b: 48 8d 54 24 50                 lea      rdx, [rsp + 0x50]
0x03eb5e90: e8 6b 18 d6 fd                 call     0x1c17700
; ...
0x03eb91bd: 89 74 24 2c                    mov      dword ptr [rsp + 0x2c], esi
0x03eb91c1: 89 44 24 20                    mov      dword ptr [rsp + 0x20], eax
0x03eb91c5: e8 36 e5 d5 fd                 call     0x1c17700
```

#### P13. 0x027782F0 (Kerosene: puts a built look inventory on the ped) ends in the same 0x019E4E60

```asm
0x027782f0: 41 56                          push     r14
0x027782f2: 56                             push     rsi
0x027782f3: 57                             push     rdi
0x027782f4: 55                             push     rbp
0x027782f5: 53                             push     rbx
0x027782f6: 48 81 ec 80 00 00 00           sub      rsp, 0x80
; ...
0x0277837b: 41 b0 02                       mov      r8b, 2
0x0277837e: c5 f8 77                       vzeroupper 
0x02778381: e8 da ca 26 ff                 call     0x19e4e60
```

#### P14. 0x0075E940 = trainer `lookup_metaped_outfit` (first instructions; unchanged key)

```asm
0x0075e940: 56                             push     rsi
0x0075e941: 48 83 ec 20                    sub      rsp, 0x20
0x0075e945: 48 b8 00 00 00 00 00 00 03 ff  movabs   rax, 0xff03000000000000
0x0075e94f: 44 89 01                       mov      dword ptr [rcx], r8d
0x0075e952: 48 89 ce                       mov      rsi, rcx
0x0075e955: 48 89 41 04                    mov      qword ptr [rcx + 4], rax
0x0075e959: 89 d0                          mov      eax, edx
0x0075e95b: f7 d0                          not      eax
```

<!-- evidence:end -->
