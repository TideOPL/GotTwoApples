# Looks for co-op: dressing a ped that is not the player, fitting a car (GTA VI Xbox 1.0.2.1)

Static analysis of
`game_scarlett_master.exe` (PE timestamp 1794606036, SizeOfImage 0x0B06D000); the game was not run.

How sure each statement is:

- **in game**: someone saw it work in the game (the person, or Kerosene's logs on the same build).
- **static**: verified statically against the executable; findings and RVAs are summarized in the evidence appendix (E*, P*, G, N).
- **unproven**: an inference. The in-game test plan (section 7) says how to settle it.

Files here:

- `NOTES.md`: this file.
- `rvas-proposed.json`: proposed rvas.json keys, each with a native hash or signature and a comment. The real rvas files are untouched.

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

Logs go to `GotTwoApples.log` in the trainer folder (`crate::larp_hold::log`, `src/larp_hold.rs:69`). That logger adds `[GotTwoApples] ` and the co-op messages carry it too, so the lines read `[GotTwoApples] [GotTwoApples] Co-op: ...`. The tests only use menu items that exist today; T4-T6 need task 529f3af3's code and say what that code should log.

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

## 8. Verification & Evidence Summary

All RVAs, native handlers, offsets, and player-gate checks below were statically verified against `game_scarlett_master.exe` 1.0.2.1 (PE timestamp `1794606036`, `SizeOfImage = 0x0B06D000`). Raw disassembly excerpts and local verification scripts are omitted from the public repository; every finding and RVA is retained below and in [`rvas-proposed.json`](rvas-proposed.json).

### N. Verified Native Handlers (Hash -> Handler -> Inner)

| Native | Hash | Handler RVA | Inner RVA |
|---|---|---|---|
| `VEHICLE::_ADD_MOD_ITEM_TO_VEHICLE` | `0xF8D9720AB9633C40` | `0x04A7E390` | `0x04ABE000` |
| `VEHICLE::_REMOVE_MOD_ITEM_FROM_VEHICLE` | `0xBAF45734DD937C4E` | `0x04A8CF40` | `0x04AA5360` |
| `VEHICLE::_GET_CURRENT_MOD_ITEM_IN_SLOT_ON_VEHICLE` | `0x5F92584040AFFA8B` | `0x04A82780` | `0x04AB35E0` |
| `VEHICLE::_APPLY_VEHICLE_PRESET_BY_HASH` | `0x6641A3E95C5A9BCF` | `0x04A7E950` | `0x04ABD8E0` |
| `VEHICLE::_GET_POSSIBLE_PRESETS_FOR_VEHICLE` | `0xC16C62D9131B10A7` | `0x04A85620` | `0x04AAC8C0` |
| `VEHICLE::_GET_MOD_ITEMS_ON_VEHICLE` | `0xA94B764BC661FD57` | `0x04A844F0` | `0x04AB04A0` |
| `VEHICLE::_GET_PURCHASABLE_PAINT_RGB` | `0xCC9674C536710C5C` | `0x04A858D0` | `0x04AADA80` |
| `VEHICLE::SET_VEHICLE_MOD_KIT` | `0x3A33F4F946FA55EE` | `0x04A93DF0` | `0x04A9CCF0` |
| `VEHICLE::_GET_AUTOPILOT_ACTIVE` | `0xF15B520E5BC58EDA` | `0x04A81EE0` | `0x04AB43E0` |
| `VEHICLE::_SET_AUTOPILOT_ACTIVE` | `0xBA00E44BE991C666` | `0x04A8E440` | `0x04AA3BB0` |
| `PED::_REMOVE_OUTFIT_KIT_FROM_PED` | `0xD91AA37E72B91618` | `0x03E8F1D0` | `0x03E99E20` |
| `PED::RESURRECT_PED` | `0x74639FCA8E43717C` | `0x04BD5550` | `0x04BE41A0` |
| `MISC::_FORCE_APPLY_OUTFIT_FROM_COLLECTION_TO_PED` | `0x445E49C55E96BD9E` | `0x03E84630` | `0x03EB3960` |
| `MISC::_FETCH_OUTFIT_COLLECTION_KITS_ASYNC` | `0x7CB2C44217AD78A0` | `0x03E840E0` | `0x03EB5E50` |
| `INVENTORY::_ADD_INVENTORY_ITEM_TO_PED` | `0xCB938A84ADA7AA53` | `0x03E829C0` | `0x03EB9110` |

### G. Player Gate Scan (No `local_player_ped` `0x0AB56E38` References)

None of the following apply functions (or their direct callees) reference `local_player_ped` (`0x0AB56E38`):
- `0x019E4E60` (`apply_metaped_item_direct`): 1 direct callee, no globals read directly.
- `0x02778520` (MetaPed apply core): 8 direct callees; reads queue/runtime globals `0x07895AD8`..`0x07895AF0`, `0x078996F8`..`0x07899710`, `0x0ABBE7C0`, `0x0ABBEF44`.
- `0x02797AE0` (`stream_and_apply_metaped_outfit`): 1 direct callee; reads `0x0ABB6918` (ped pool).
- `0x027AB720` (`metaped_remove_categories`): 3 direct callees, no globals read directly.
- `0x03D1E490` (`apply_veh_mod_item_by_hash`): 1 direct callee; reads `0x0AB83EB8`, `0x0AB83EC0`.
- `0x03D1E560` (`veh_mod_comp_apply_item`): 10 direct callees; reads `0x092E1398`.
- `0x03D1E200` (`remove_veh_mod_item_by_hash`): 7 direct callees; reads `0x092E1398`, `0x0AB83EB8`, `0x0AB83EC0`.
- `0x03815BE0` (vehicle preset apply): 15 direct callees; reads `0x0A922F18`, `0x0A922F30`, `0x0AB83EC0`.

### E1-E23. Vehicle Mod & Preset Evidence

- **E1.** `_ADD_MOD_ITEM_TO_VEHICLE` handler `0x04A7E390`: args = 16-byte vehicle handle (cells 0-1) + item (cell 2); acquires lock `0x0AAD44E0` around the inner call.
- **E2.** `_APPLY_VEHICLE_PRESET_BY_HASH` handler `0x04A7E950`: same shape (handle + preset).
- **E3.** Native lock: recursive acquire `0x00004B40` (owner thread id) and release `0x04D9DAB0`.
- **E4.** `0x04ABE000` (`veh_add_mod_item_native`): resolves vehicle from handle (`0x00D35050`), reads ECS id `+0x9C`, fetches mod component `0x04E68150`, and tail-jumps to `0x03D1E490` with no null check of the component.
- **E5.** `0x04AA5360` (`veh_remove_mod_item_native`): same lookup, tail-jumps to `0x03D1E200(comp, item, 0)`.
- **E6.** `0x04E68150` (`get_veh_mod_comp`): ECS column `0x1E` of a vehicle id (returns `0` when absent).
- **E7.** `0x05301D10` (`veh_has_mod_comp`): same column, returns bool (checked by `_GET_MOD_ITEMS_ON_VEHICLE`).
- **E8.** `0x03D1E490` (`apply_veh_mod_item_by_hash(comp, item)`): looks up item in shop item store `0x0AB83EB8` (entries at `0x0AB83EC0 + offset`, `+0x20` hash, `+0x19 == 1`), then calls `0x03D1E560(comp, entry, 0, 1)`.
- **E9.** `0x03D1E560` (`veh_mod_comp_apply_item`): immediately accesses `[comp+0x304]/[comp+0x308]` (faults on null component); `0x03D1E9B0` checks whether already fitted.
- **E10.** `0x03D1E200` (`remove_veh_mod_item_by_hash(comp, item, 0)`): uses the same fitted list and item store.
- **E11.** `0x04AB04A0` (`_GET_MOD_ITEMS_ON_VEHICLE` inner): checks has-component, then reads count `+0x304`, item pointers `+0x308`, item hash `+0x20`.
- **E12.** `0x01244DC0` (`get_veh_mod_by_cat(out*, ecs, slot)`): null-checked accessor `0x04E681D0`, walks `+0x304/+0x308`, slot = `[[item+0x10]+0x0C]`; `0x00019DA0` writes `*out = ecx`.
- **E13.** `0x04AB35E0` (`_GET_CURRENT_MOD_ITEM_IN_SLOT_ON_VEHICLE` inner): calls `0x01244DC0` on ECS id; returns `0xFFFFFFFF` on invalid handle.
- **E14.** `0x04ABD8E0` (`_APPLY_VEHICLE_PRESET_BY_HASH` inner): resolves vehicle from handle, calls `0x03815BE0(veh, 0, preset, 0)`.
- **E15.** `0x03815BE0` (preset apply): looks up preset store `0x0A922F18`, verifies preset `+0x28` equals model 64-bit hash `[[veh+0x20]+0x60]`; skips if `[comp+0x2E4] == preset`; calls `0x03D452C0` (kit) and `0x03D45450` (preset), removes non-preset items (`0x03D1E200`), and fits preset parts (`0x03D1E560`).
- **E16.** `0x03D45450` writes preset to `[comp+0x2E4]`; `0x03D452C0` compares kit `[comp+0x2E0]` and looks up new kit in kit store `0x0A922F20` (returns on unknown hash).
- **E17.** `0x04AAC8C0` (`_GET_POSSIBLE_PRESETS_FOR_VEHICLE` inner) populates via `0x03816A40(ecs, out16)`.
- **E18.** `0x03816A40` (`get_veh_kit_preset_items(ecs, {cap,count,data}*)`): reads kit `[comp+0x2E0]`, calls `0x03816A70` on kit store `0x0A922F20`, appends preset hashes (`+0x20`) from `+0x2C/+0x30`, growing via game heap `0x04D9C140`.
- **E19.** `0x04AB43E0` / `0x04AA3BB0` (misnamed `veh_get/set_livery_byte`, actually `_GET/_SET_AUTOPILOT_ACTIVE`): accesses byte `+0xBC` of object at `+0x200` of ECS column `0x11` (`0x04E24670`), gated by bit 24 of `+0x130` (`0x056DCB60`).
- **E20.** `0x04E681D0` (mod-component accessor used by `0x01244DC0`): per-archetype column table `0x0ABBF3B0`, returns `0` when absent.
- **E21.** `0x03816DB0` (`veh_get_available_categories`): returns slots of kit `[comp+0x2E0]` from kit store `0x0A922F20`, null-checked.
- **E22.** Game heap pair: `0x04D9C140(align, size)` allocates/grows arrays; `0x04D9C130` (`game_heap_free`) frees them.
- **E23.** `0x04A9CCF0` (`SET_VEHICLE_MOD_KIT` inner): null-checks component and writes `+0x518` (byte) / `+0x51C` (float) via `0x03D45FF0` / `0x03D46040` (not the kit hash at `+0x2E0`).

### P1-P14. MetaPed Outfit & Clothing Evidence

- **P1.** `0x019E4E60` (`apply_metaped_item_direct(ped, &handle12, mode, extra, &delegateA32, &delegateB32)`): copies both 32-byte delegates (must be non-null; zeroed delegates are safe), calls `0x02778520`, and invokes delegate B on failure only if its function pointer is non-null.
- **P2.** `0x02778520` (apply core): checks ped non-null, queue `0x07895AD8..` not full, `[ped+0x28]` set, MetaPed object `0x00FE83B0(ped+0x9C)`, item record `0x02778940`, LOD `0x055B1FC0`, `[record+0x3D8]`, and `<= 0x17` pending; never reads local player.
- **P3.** `0x01A67930` (`build_metaped_item_handle_12b(out, item, type, variation)`): kind nibble `1` = item.
- **P4.** `0x019E4DD0` (`is_metaped_handle_loaded`).
- **P5.** `0x02797AE0` (`stream_and_apply_metaped_outfit(token*, ped, mode, &outfit12, detail, filter)`): resolves pool handle of any ped (`0x0ABB6918`), uses game-owned delegates `0x02797BD0` / `0x02797BE0` / `0x02797CA0` / `0x00AC0700` / `0x00004380`, then streams via `0x007A0E80` (no script callback needed).
- **P6.** `0x027AB720` (`metaped_remove_categories`): works on any `CPed*`; flags `0` resolves ped default from `0x04E59150` `+0x2A`.
- **P7.** MetaPed component list (`0x03998880` passes `obj+0xC8` to `0x027A9AA0`): count at `+0x98` (`obj+0x160`), blocks of 3 at `+0xA0` (`obj+0x168`), entries `0x28` bytes apart, definition `+0x54` category, `+0x50` item.
- **P8.** `0x03E99E20` (`remove_shop_item_by_cat`, `PED::_REMOVE_OUTFIT_KIT_FROM_PED` inner): takes any 16-byte ped handle, resolves `CPed*` via `0x0526E340`, MetaPed type `0x02799490`, item lookup `0x00065FB0`.
- **P9.** Kerosene routine entry RVAs verified on 1.0.2.1: `0x0526E340`, `0x00FE83B0`, `0x01AD8D40`, `0x01AD8A60`, `0x02772770`, `0x027993D0`, `0x0384FD20`, `0x01CF4740`.
- **P10.** `0x01CF4740` ("re-dress"): called from `RESURRECT_PED` chain (`0x02963850` at `0x029639D2`) and `warp_ped_into_vehicle` (`0x01628870` at `0x01628D2C`); touches category `0xBCC9A791` (joaat `"headphones"`) via `0x01AD8AB0` / `0x027AB6C0` before filling (`0x02772770`) and building (`0x027993D0`).
- **P11.** `RESURRECT_PED` inner `0x04BE41A0` calls `0x02963850`.
- **P12.** Script-callback lookup `0x01C17700` reads current script thread from TLS `gs:[0x58]`, `+0x1478`; called by `_FETCH_OUTFIT_COLLECTION_KITS_ASYNC` inner (`0x03EB5E50` at `0x03EB5E90`) and `_ADD_INVENTORY_ITEM_TO_PED` inner (`0x03EB9110` at `0x03EB91C5`).
- **P13.** `0x027782F0` (applies a built look inventory to a ped) delegates to `0x019E4E60`.
- **P14.** `0x0075E940` (`lookup_metaped_outfit`): verified unchanged key.
