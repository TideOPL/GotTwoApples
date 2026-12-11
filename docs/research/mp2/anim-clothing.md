# Mirror-Bones Clothing Skin Uploads — RE Diagnosis & Fix

**Build analyzed:** GTA VI `1.0.2.1` (`game_scarlett_master.exe`, PE64 `ImageBase = 0x140000000`)  
**Regression baseline:** Beta 11 (`608e8f1`), live log `G:\GTA 6 Xbox\LarpCity\mods\GotTwoApplesMP\GotTwoApplesMP.log` (session `17:02:48`)

---

## 1. Symptom & Live Log Evidence (Beta 11 `608e8f1`)

In Beta 11, the mirror copy ped's base body walked 1:1 with the local player while its MetaPed shirt and shorts stayed behind / did not follow the overridden body.

The live log from `17:02:48` proved the clothing math was already running on `MainTick` and writing into `anim_skel`'s 918-bone `obj_base`, yet clothing upload hooks were not matching:

- Clothing map built cleanly on `MainTick`:
  - `clothing_path=LocalTrsCopy(234..322)+RigidAttach(0) parts=182/182 .. 275/275`
- Hook hit breakdown over 5-second windows (~30 FPS):
  - `base ≈ 444..445 / 5s` (~3 calls/frame)
  - `mp_3x4 ≈ 148 / 5s` (~1 call/frame — **exact 3:1 `Base:Mp3x4` ratio**)
  - `lod = 0 / 5s`, `mp_dq = 0 / 5s`, `ped = 0 / 5s`
  - `applied ≈ 593..600 / 5s (last_bones=918)`

Crucially, `lod = 0` and `mp_dq = 0` and `mp_3x4 = 1/frame` meant **only the single main-body upload callsite (`0x003B1D47` + its 3 `Base` helper calls)** was matching the copy ped's registered `crSkeleton*`. Every clothing/cloth-sim skin upload was missing `find_slot_by_skel(skel)`.

---

## 2. Static RE of `game_scarlett_master.exe`

### 2.1 Complete Audit of All `skin_mtx_*` Callsites & `ALLOC_MSET` (`0x04E33370`)

All four HookHub `skin_mtx_*` groups (9 `E8 rel32` callsites) and their targets were disassembled end-to-end:

| Group | Target RVA | Callsite RVA(s) | Caller Function | Skeleton Source | Role |
|---|---|---|---|---|---|
| `Base` | `0x04E333F0` | `0x04E3334B` (via `0x04E33280`) | `0x003B1680` (3x/frame), `0x00079D80` | `[ped+0xD8]->+0x80->+0x40` (or `cacheEntry+0x110`) | Secondary / rel-parent matrix sets (`job+0x00=skel`, `+0x18=remap`, `+0x20=count`) |
| `Mp` | `0x0534D620` | `0x003B1A18`, `0x003B1D47` | `0x003B1680` (`CPedDrawHandler::Update` `0x035B3B30`) | **`[ped+0xD8]->+0x80->+0x40` (`anim_skel`)** | Main ped body 3x4 upload (`is_dq = 0`), 1x/frame (`[r15+0xB0]` remap, `[r15+lod*4+0xB8]` count) |
| `Mp` | `0x0534D620` | `0x039E31E8`, `0x039E3254` | `0x0527ACE0 -> 0x0527AD90 -> 0x039E3100` | **`ped->vtable[+0xA8]()` (`0x04E258A0`)** | **Per-part MetaPed cloth skinning upload** (loops `0..[cloth_mgr+0x1404]`, `is_dq = (flags & 8) >> 3`, remap via `0x027BA1D0`, writes GPU matrix handles into `[rdi+0x3C8]`) |
| `Mp` | `0x0534D620` | `0x0133A798` | `0x01339D40` | **`ped->vtable[+0xA8]()` (`0x04E258A0`)** | Secondary per-part / shadow draw upload |
| `Lod` | `0x0534DBA0` | `0x00446F31` | `0x0527ACE0 -> 0x00446940` | **`ped->vtable[+0xA8]()` (`0x04E258A0`)** | **GPU cloth-sim skinning upload** (iterates `[0xAAF6BD4]` active cloth pieces in `0xAAF40A0+0x2B38`, resolves `CCharacterCloth` -> `ped_ent_id` @ `+0x140C` -> `CPed*`, remap via `0x0527B400`) |
| `Lod` | `0x0534DBA0` | `0x033819EF` | `0x04DE5BD0 -> 0x04DE6020 -> 0x03381650` | **`ped->vtable[+0xA8]()` (`0x04E258A0`)** | 4-slot ped LOD / cloth upload (`byte [ped+0x30] == 3`, remap via `0x0527B400`) |
| `Ped` | `0x0355B170` | `0x035AC160` | `0x035AB540` | `byte [ped+0x30] == 4` (non-`CPed`) | Not invoked for `CPed` (`type == 3`); explains `ped = 0` |

Other callers of `ALLOC_MSET` (`0x04E33370`) were also audited:
- `0x04DE5C80` copies pre-built matrix buffers (`memcpy`) rather than reading `crSkeleton`.
- `0x04F48740` gates on `cmp byte [rdi+0x30], 2` (vehicle/prop entities, not `CPed`).

No new HookHub group or callsite is needed: **every body, MetaPed clothing, and GPU cloth-sim upload already passes through the 4 existing HookHub groups / 9 callsites.**

### 2.2 Root Cause #1 (Primary): Two Distinct `crSkeleton*` Resolution Paths on `CPed`

GTA VI `1.0.2.1` resolves a `CPed`'s `crSkeleton*` through **two separate pointer chains**:

1. **Path A — `anim_skel` (the only path previously registered in `PoseCopySlot.skel`):**
   - ECS chain (`skeleton.rs::resolve_ped_skeleton_chain`): `ped+0x9C -> 0x04D9FA40 -> 0x04DB7870 (anim_owner) -> +0x80 (skel_wrap) -> +0x40 (crSkeleton*)`.
   - Direct equivalent in `0x003B1680` (`0x003B1B8D`, for `byte [ped+0x30] == 3`): `0x05028560(ped)` = `*(u64*)(ped + 0xD8) -> +0x80 -> +0x40`, stored in `[rsp+0x50]`.
   - Drives **only** the single `MP_CS_4` (`0x003B1D47`) body upload + 3 `BASE_ORIG` calls per frame — matching the live log's `mp_3x4=148, base=444` (exact 3:1 ratio).

2. **Path B — `CPed::GetSkeleton()` (`vtable[+0xA8]` = `0x04E258A0`, previously unregistered):**
   - Verified across all 12 `CPed` vtables (`0x061F7650`, `0x062E6510`, ..., `0x06512FA0`): `vtable[+0xA8] == 0x04E258A0`.
   - `0x04E258A0(ped)` calls `CEntity::GetFragInst()` (`0x04E258F0`): for `CPed` (`(byte [ped+0x30] & 0xFE) == 2`), calls `0x04E25990(ped->ent_id)` -> `frag_inst = *(u64*)(comp + 0x18)` (fallback `*(u64*)(ped + 0x38)` when `(byte [ped+0xB0] & 0x10) != 0`).
   - Then `0x04E25940(cache_entry = *(u64*)(frag_inst + 0x170), default_skel = *(u64*)(frag_inst + 0x1A0))`:
     - If `cache_entry != 0`: returns `*(u64*)(*(u64*)(cache_entry + 0x100) + 0x1A0)` (else checks `+0x468` / `+0x4A0 -> +0x100 -> +0x1A0`).
     - Else returns `default_skel` (`*(u64*)(frag_inst + 0x1A0)`).
   - If null, falls back to `0x04E25A00(*(u64*)(ped + 0xF0))` = `*(u64*)(*(u64*)(ped + 0xF0) + 0x10)`.
   - Additionally, `0x00079D80` (`BASE_WRAP` caller, `0x00079E1B`) can pass `*(u64*)(cache_entry + 0x110)`.
   - **All 4 MetaPed cloth / GPU-cloth uploaders (`0x00446940`, `0x039E3100`, `0x03381650`, `0x01339D40`) pass `ped->vtable[+0xA8]()` (`0x04E258A0`) into `LOD_ORIG` / `MP_ORIG`.** Because `PoseCopySlot` only registered `anim_skel`, every clothing upload arrived with a distinct `crSkeleton*`, missed `find_slot_by_skel`, returned `0`, and uploaded the copy's own task-animated pose!

### 2.3 Root Cause #2: Overwriting Hardcoded `slot.skel` & Broken Chains Across Collapsed Bones (`map_base[b] == -1`)

1. `PoseHookEngine::begin_pose_overwrite` previously reloaded `slot.skel` instead of overwriting the **`matched_skel`** passed to the hook callback. With multiple `crSkeleton*` aliases per copy ped, overwriting `slot.skel` left `entity_skel`'s `obj_base` untouched.
2. In `LOD_ORIG` (`0x0534DBA0` @ `0x0534DC40..0x0534DC5A`) and `MP_ORIG` (`0x0534D620`, which tail-calls `LOD_ORIG` when `is_dq == 0`):
   ```text
   obj_base      = buf + (n_slots + 1) * 0x30
   map_base      = buf + n_slots * 0x60 + 0x30                 (i16[total_bones])
   fallback_base = buf + n_slots * 0x60 + 0x30 + total_bones*2 (i16[total_bones])
   ```
   For each `b = remap[i]`, if `map_base[b] == -1`, the uploader substitutes `b = fallback_base[b]` and reads `obj_base[map_base[b]]`. Previously, `begin_pose_overwrite` skipped any bone with `map_base[b] == -1`, leaving `scratch.valid[i] = false` and severing FK propagation to any child clothing bones descending from a collapsed intermediate bone.

### 2.4 Root Cause #3: Unmatched Clothing Bones Frozen to Bind Pose Instead of Live Attach Pose

In both `mp/src/pose/hooks.rs` (lines 784 and 835) and `crates/gottwoapples-game/src/ped/pose.rs` (`apply_exact_local_pose_pure` and `apply_reconstructed_pose_pure`), unmatched clothing bones (`entry.is_clothing && entry.has_valid_bind`) overwrote the bone's local transform with `(entry.q_bind_local, entry.v_bind_local)` instead of computing the live parent-relative offset `(conj(orig_q[p]) * oq, rot_inv(orig_q[p], op - orig_pos[p]))`. That froze unmatched clothing bones to T-pose bind relative to their parent instead of rigidly following the attach bone's live pose (`obj_attach_new * inv(obj_attach_live) * obj_clothing_live`).

---

## 3. Implemented Fix & Diagnostics

### 3.1 Multi-Skeleton `CPed` Resolution (`crates/gottwoapples-game/src/ped/skeleton.rs`)
- Added verified GTA VI `1.0.2.1` RVAs/offsets (`RVA_ENTITY_GET_SKELETON = 0x04E258A0`, `RVA_ENTITY_GET_FRAG_INST = 0x04E258F0`, `RVA_GET_PED_ANIM_DIRECT = 0x05028560`, `fragInst`/`cacheEntry`/`ped+0xF0` offsets).
- Added `PedSkeletonSet` (`MAX_PED_SKEL_ALIASES = 8`) and `resolve_ped_skeleton_set(gt, base, rvas, ped)` collecting and deduplicating every validated `crSkeleton*` on a `CPed` (`anim_chain_skel`, `d8_anim_skel`, `entity_skel`, `frag_default_skel`, `frag_cache_skel`, `frag_alt_skel`, `ped_f0_skel`), guarded by `is_valid_skeleton_ptr` (using zero-syscall `veh_read` and accepting small part-only skeletons down to 1 bone).
- Added `SkeletonHeader::fallback_base()` and pure `resolve_skin_upload_slot(map_base, fallback_base, bone_idx, n_slots)` matching `0x0534DC40..0x0534DC5A`.

### 3.2 Multi-Skeleton Routing, Collapsed-Bone Propagation & Unmatched Telemetry (`mp/src/pose/hooks.rs`, `mirror.rs`, `probe.rs`, `crates/gottwoapples-hookhub/src/skin_mtx.rs`)
- Extended `SkinMtxArgs` with zero-cost `const fn` accessors (`lod_count`, `lod_remap`, `mp_remap`, `mp_count`, preserving exact `#[repr(C)]` size `0x30`).
- Expanded `PoseCopySlot` to hold up to `MAX_SLOT_SKELS = 8` registered `crSkeleton*` aliases plus `part0_ptr` (diagnostic-only — never used to blind-match other peds of the same model!).
- Updated `begin_pose_overwrite(slot_idx, matched_skel, remap_count)` to save, overwrite, and restore the **actual `matched_skel`** passed to the hook callback, and to propagate through collapsed bones (`map_base[b] == -1`) via `fallback_base[b]` without clobbering the fallback bone's own slot (`u16::MAX` write sentinel).
- Added lock-free unmatched call counters (`unmatched_base`, `unmatched_lod`, `unmatched_mp_3x4`, `unmatched_mp_dq`, `unmatched_ped`, `unmatched_same_part0`, `copy_alias_hits`, `last_remap_len`) and an 8-entry lock-free `UnmatchedSampleTable` (coalescing `(group, skel, bones, count, remap_ptr, same_part0, hits)` with zero heap allocations on worker threads, active only when `active_copy_count > 0`).
- Updated `mirror.rs` to resolve & register `PedSkeletonSet` every tick, log distinct alias discovery once on change, and emit a 5-second diagnostic summary with matched vs unmatched counts per group, alias hits, `last_remap`, and top unmatched `skel` samples.
- Preserved **zero hooks and zero cost** when `[debug] skeleton_probe = false` and `[debug] mirror_ped = false` (verified by `default_config_installs_zero_pose_hooks`).

### 3.3 Clothing `(part, tag)` Copy & Live-Pose Rigid Attach (`crates/gottwoapples-game/src/ped/pose.rs`, `mp/src/pose/hooks.rs`)
- Refined `build_clothing_bone_map` so `(part, tag)` matching binds each destination part to its matched source part (`dst_part_to_src_part`), preventing cross-part tag collisions while matching reordered clothing parts cleanly.
- Fixed unmatched clothing bones in **both** `ExactLocal` and `Canonical` paths (`hooks.rs` and `pose.rs`) to rigidly follow their parent/attach bone's **live** pose (`conj(orig_q[p]) * oq`, `rot_inv(orig_q[p], op - orig_pos[p])`) instead of freezing at bind pose.

---

## 4. Verification & Test Coverage

New and updated unit tests (synthetic + real `jason_*.json` / `lucia_*.json` fixtures):
- `mp::pose::hooks::tests::multi_skel_alias_routes_lod_mp_dq_remapped_clothing_and_logs_unmatched` — tests C-ABI `pose_skin_mtx_before`/`after` across primary `anim_skel` (`Mp3x4`), alias `entity_skel` (`Lod` & `MpDq` with `remap` table + collapsed bone `map_base = -1 -> fallback_base`), exact save/restore on each skeleton's own `obj_base`, and unmatched same-`part0` ped telemetry.
- `mp::pose::hooks::tests::unmatched_clothing_follows_live_attach_pose_not_bind_in_exact_and_canonical_hooks` — verifies unmatched clothing bones preserve live drape offset (do NOT freeze at bind) in both `ExactLocal` and `Canonical(RestNormalized)` hooks.
- `gottwoapples_game::ped::skeleton::tests::ped_skeleton_set_deduplicates_and_resolve_skin_upload_slot_handles_fallback` — tests `PedSkeletonSet` deduplication, small-part `is_valid_skeleton_ptr`, and `resolve_skin_upload_slot` direct + fallback resolution.
- `gottwoapples_game::ped::pose::tests::clothing_bone_map_copies_same_part_trs_and_rigidly_attaches_unmatched_parts` & `clothing_bone_map_matches_by_part_and_tag_without_cross_part_collision` — verifies `(part, tag)` matching without cross-part collisions, matched local TRS copy, and live-pose rigid follow.
- `pose_retarget::real_fixture_remapped_clothing_upload_and_live_rigid_attach` — verifies remapped clothing upload + collapsed-bone fallback + `(part, tag)` copy + live rigid-attach against real `lucia_standing.json` and `lucia_midjump.json` fixtures.
