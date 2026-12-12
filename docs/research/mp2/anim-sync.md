# 1:1 Player Animation Sync by Streaming `crSkeleton` Poses (GotTwoApples MP)

> **Scope & Provenance:** Research-only architecture and reverse-engineering plan (docs only; zero code or `config/rvas.json` modified).
> - **Game target:** GTA VI Xbox Series `1.0.2.1` (`game_scarlett_master.exe`, PE64 `ImageBase = 0x140000000`, `SizeOfImage = 0x0B06D000`, `TimeDateStamp = 0x6AF783D4`).
> - **Evidence reused from this workspace:**
>   - `config/rvas.json` (schema v28, read-only) — already contains **all 16 verified skeleton & GPU skinning-matrix RVAs** (`get_ped_expr_slot`, `get_ped_anim_owner`, `skel_bone_id_to_idx`, and all 4 `skin_mtx_*` hook groups across 9 callsites).
>   - `GotTwoApples-public/src/hook.rs` (`resolve_ped_skeleton_ptr`, `sync_player_body_skeleton`, `with_scaled_player_skeleton`, `menyoo_skin_mtx_*_wrapper`, `install_skin_mtx_hook`) — shipping, in-game-proven GPU skinning-matrix skeleton override code (v2.0.1–v2.6.0 Body Sculptor) on this exact build.
>   - `crates/gottwoapples-game` (`entity.rs`, `ped.rs`, `ped/rvas.rs`, `ped/looks.rs`, `rva.rs`, `mem.rs`), `crates/gottwoapples-hookhub`, `crates/gottwoapples-mp-proto`, `mp/src/sync/players.rs`, `mp/src/sync/players/{track,seat,looks}.rs`, and `mp-server/src/{server,config}.rs`.
>   - Prior research notes: `docs/research/mp2/{s1-loading-hookhub,s4-aircraft-anim-ai,s5-perf,passenger-models}.md`, `docs/research/loco2/NOTES.md`, `docs/research/looks/NOTES.md`, and `docs/research/vise/{NOTES.md,leonida-natives-refresh-proposal.tsv}`.
>   - Reference video contact sheet (`anim-video/{sheet.jpg,f13.png,panel.png,topright.png}`, from `larp_X4CfKLulMB.mp4`, 18 s).
>
> **Verification legend:**
> - **Verified (in-game / shipping code)** — RVA, offset, struct layout, and runtime behavior already proven in live GTA VI `1.0.2.1` gameplay by GotTwoApples's Body Sculptor or MP v3.
> - **Verified (1.0.2.1 exe / VISE)** — address, hash, or ABI confirmed against `game_scarlett_master.exe` `1.0.2.1` in `config/rvas.json` or `docs/research/*`.
> - **[UNVERIFIED — Check ...]** — requires a targeted in-game log check in Phase 0/1; exact fields to log are listed in §9.

---

## Executive Verdict

Today's MP v3 animation sync drives remote player copies with discrete locomotion tasks (`TASK_GO_STRAIGHT_TO_COORD`, `TASK_JUMP`, `TASK_CLIMB`, `GIVE_PED_NM_MESSAGE`, `mp/src/sync/players.rs`), which fundamentally cannot reproduce 1:1 arbitrary animations (vaulting/climbing onto vehicles, stumbles, exact ragdoll tumbles, melee/cover/scenario transitions, analog stride phases, or vehicle enter/exit).

The reference video (`Co-op host - mirror-bones 7dc`, channels `pose more 31/s 31.2 kB/s`, `crowd 32/s 34.3 kB/s`, `look 18/s 8.8 kB/s`) demonstrates that streaming the live skeleton pose (~30 Hz) and applying it directly onto the copy's skeleton produces rock-solid 1:1 sync across walking, running, stumbling, climbing onto a van roof (`f13.png`), and jumping off.

**Key discovery in our own codebase:** GotTwoApples **already has the entire `crSkeleton` read/write and flicker-free GPU skinning-matrix hook infrastructure proven in-game** (built for the Body Sculptor in `GotTwoApples-public/src/hook.rs:8892-9250, 14171-14779`, with every RVA already populated in `config/rvas.json`):

1. **Read (Q1):** Every ped's live `rage::crSkeleton*` is resolved via `ped+0x9C -> get_ped_expr_slot (0x04D9FA40) -> get_ped_anim_owner (0x04DB7870) -> +0x80 -> +0x40`. Its contiguous pose buffer `buf = *(u64*)(skel + 0x00)` holds verified 48-byte (`0x30`) object-space TRS (`quat [f32; 4]`, `pos [f32; 4]`, `scale [f32; 4]`) transforms at `obj_base = buf + (n_slots + 1) * 0x30`, indexed through `map_base = buf + n_slots * 0x60 + 0x30` (`i16[n_bones]`). Bone tags are **32-bit lowercase JOAAT hashes** resolved once per spawn/outfit via `skel_bone_id_to_idx` (`0x000746E0`).
2. **Write (Q2):** Use the **proven "Save -> Overwrite -> Upload -> Restore" sandwich** across the **4 verified `skin_mtx_*` GPU skinning upload hooks** (`0x035AC160 -> 0x0355B170`, `0x04E3334B -> 0x04E333F0`, `0x033819EF`/`0x00446F31 -> 0x0534DBA0`, and `0x039E31E8`..`0x0133A798 -> 0x0534D620`). This executes strictly *after* all animation/IK/ragdoll passes and *immediately before* `3x4` and Dual-Quaternion skinning matrix generation — giving **zero flicker**, **zero physics/ragdoll corruption**, and **automatic propagation to MetaPed clothing sub-skeletons (`part1..N`) and LODs**.
3. **Root motion (Q3):** Keep `PlayerState` flowing at 30 Hz (for blips, nametags, weapons, bullets, seating, culling, and fallback), but while fresh pose data is active on foot, **drive the copy's `CEntity` root kinematically** to the interpolated `(pos, heading)` via `ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` (`0x01B74350`, `bWarp = 0`), sampling `PlayerTrack` and `PoseTrack` on the **exact same playback clock `t_play`** (~80–100 ms buffer). Fold any non-upright `CEntity` pitch/roll (ragdoll/swim/skydive) into the streamed root quaternion.
4. **Cross-model (Q4):** Never transmit raw bone indices or object-space positions. Stream a **canonical bone-tag palette** (`~30` core body bones + optional `~20` close-range finger/prop bones) as **parent-relative local rotations** + bind-height-scaled pelvis delta, reconstructed on the receiver using the **copy's own `invBindPose` (`part0+0x30`, `skel+0x1A0`) bone lengths** and rigidly propagated to all unmapped twist/clothing/hair sub-bones. Automatically fall back to task sync on animals/non-humanoids (`< 12` core bones matched).
5. **Bandwidth (Q5):** Packing smallest-three **48-bit quaternions (6 B/bone, `0.005°` precision)** with a **stateless sparse `bone_mask: u64`** (omitting bones changed `< 0.5°`, periodic full keyframe every 0.5 s) cuts payload size from the reference video's `~1,006 B/pkt` down to **`~226 B` full keyframe / `~190–200 B` moving / `~82 B` idle** (~4.5x smaller!). Combined with capability gating (`caps::PED_POSE = 1 << 8` — `1 << 7` is taken by `caps::VEHICLE_LOOKS`, `PacketType::PlayerPose = 19`) and server distance-tiered relay (`30 Hz <= 25 m`, `15 Hz 25–60 m`, `10 Hz 60–120 m`, `0 Hz > 120 m`), **8 clustered players take only `46 kB/s` client RX and `370 kB/s` server TX**.
6. **Vehicles & Fallback (Q6–Q7):** Pose sync naturally covers **car enter/exit animations** (with temporary copy-vs-vehicle no-collision) and **seated upper-body poses** (steering, gear shifts, ducking, drive-by lean at ~15 Hz / ~1.8 kB/s), while preserving 100% backward compatibility and smooth 150 ms cross-fade fallback to today's task-based sync whenever a peer lacks `caps::PED_POSE` or poses go stale (`> 250 ms`).
7. **Phased rollout (Q8):** Phase 0 (1-hour live diagnostic log), Phase 1 (local **mirror-bones** test ped with zero networking, matching the reference video), Phase 2 (protocol + server relay unit-tested headlessly), Phase 3 (networked on-foot pose sync + HookHub `skin_mtx_*` sharing with `bin\dxgi.dll`), Phase 4 (vehicle enter/exit + seated poses + fingers + held-weapon alignment + 8-player load test).

---

## Reference Video Analysis (`larp_X4CfKLulMB.mp4`)

Direct inspection of the contact sheet (`sheet.jpg`, `f13.png`, `panel.png`, `topright.png`):

| Overlay / Visual Element | Observed Value | Engineering Implication |
|---|---|---|
| Top-right mode header (`topright.png`) | `Co-op host - mirror-bones 7dc` · `mirror 0 ms · 0% loss` · `Crowd shared 95` · `Apart 0 m` · `Tick 13 /s` (`f13.png`) | Built with a **local mirror-bones loopback mode** (`Apart 0 m`) first to validate 1:1 skeleton read/write before testing across WAN latency. |
| Bottom-right channel telemetry (`panel.png`) | `in 1.7 kB/s`, `out 78.9 kB/s`<br>`crowd: 32/s, 34.3 kB/s`<br>**`pose more: 31/s, 31.2 kB/s`**<br>`look: 18/s, 8.8 kB/s` | `pose more` sends **~1,006 B per update at ~31 Hz** (likely ~100–160 bones with rotations/positions or uncompressed/wide quats). Our canonical palette + smallest-three 48-bit quats + sparse mask achieves the same visual fidelity in **~190–226 B/update** (~4.5x less bandwidth). |
| Climb-onto-van frames (`sheet.jpg` row 4, `f13.png`) | Copy ped grips the van roof edge, swings legs up the side panel, stands on the roof, and jumps off in exact lockstep with the local player. | Confirms the copy's `CEntity` root is placed **kinematically** along the sender's trajectory (not driven by `TASK_GO_STRAIGHT_TO_COORD` / `TASK_CLIMB`), with local collision against the player/van suppressed during close overlap. |
| Clothing & limbs (`f13.png`) | Shorts, t-shirt, shoes, elbows, wrists, and head match 1:1 without exploded clothing meshes. | Confirms MetaPed clothing sub-skeletons (`part1..N`) are updated in lockstep with `part0` bones during GPU skinning upload. |

---

## 1. Read: Where the Local Ped's Final Skeleton Lives

### 1.1 Verified Pointer Chain (`CPed*` -> `rage::crSkeleton*`)

**Status: Verified (in-game / shipping code)** — proven in `GotTwoApples-public/src/hook.rs:14171-14199` (`resolve_ped_skeleton_ptr`) using keys already present in `config/rvas.json`:

```text
CPed* ped
  ├─ +0x9C (offsets.ped_entity_id, rvas.json:243)       -> u32 ent_id
  ├─ call get_ped_expr_slot(ent_id)  [RVA 0x04D9FA40]   -> u64 slot_tbl      (rvas.json:704)
  ├─ call get_ped_anim_owner(slot_tbl) [RVA 0x04DB7870] -> u64 anim_owner    (rvas.json:705)
  ├─ *(u64*)(anim_owner + 0x80)                         -> u64 skel_wrap
  └─ *(u64*)(skel_wrap + 0x40)                          -> rage::crSkeleton* skel
```

- **Why this path instead of `fragInst` (`[ped + 0x38]`, `offsets.entity_ph_inst`):** In GTA VI `1.0.2.1`, `ped+0x38` points to `phInst` / `fragInst`, whose internal cache-entry skeleton offset is not yet mapped in `rvas.json`. By contrast, the ECS chain above (`0x04D9FA40 -> 0x04DB7870 -> +0x80 -> +0x40`) is **already verified in-game** and returns the **exact same `crSkeleton*` pointer** passed to all four GPU skinning-matrix upload functions (`0x04E333F0`, `0x0534DBA0`, `0x0534D620`, `0x0355B170`).
- **Call cost:** `get_ped_expr_slot` (`0x04D9FA40`) and `get_ped_anim_owner` (`0x04DB7870`) are leaf ECS/accessor functions (no script lock, no `scrThread` TLS, ~20–40 ns total). Paired with Tier 2 `veh_read` (`crates/gottwoapples-game/src/mem.rs`), resolving `skel` costs **< 0.1 µs**.
- **Verified (in-game — Check R1, session 15:48:53):** Confirmed `resolve_ped_skeleton_ptr` returns a valid non-null `skel` on both the local player ped and spawned mirror copy peds (Lucia and non-story models). Neither `0x04D9FA40` nor `0x04DB7870` takes a player index; they operate on any pooled ped's `ent_id`.

### 1.2 Exact `crSkeleton` & Transform Buffer Layout

**Status: Verified (in-game / shipping code)** — `GotTwoApples-public/src/hook.rs:8917-8961, 14363-14382, 14463-14527`:

| Struct & Offset | Type | Meaning | Provenance |
|---|---|---|---|
| `skel + 0x00` | `*mut u8` (`buf`) | Base pointer of contiguous skeleton transform + slot-map buffer | Verified (`hook.rs:8917`) |
| `skel + 0x18` | `*const u8` (`part0`) | Base body `crSkeletonData*` descriptor | Verified (`hook.rs:14463`) |
| `part0 + 0x30` | `*const Mat44` (`inv_bind_p0`) | Array of `part0_bones` inverse bind-pose matrices (64 B each: column-major `c0@+0x00, c1@+0x10, c2@+0x20, c3@+0x30`) | Verified (`hook.rs:14363-14382, 14473`) |
| `part0 + 0x40` | `*const i16` (`parents_p0`) | Parent bone index (`-1` = root) for `b_idx in 0..part0_bones` | Verified (`hook.rs:14479, 14519`) |
| `skel + 0x198` | `*const i16` (`parents_sub`) | Parent bone index for attached MetaPed clothing/accessory sub-skeleton bones `b_idx in part0_bones..total_bones` | Verified (`hook.rs:14480, 14525`) |
| `skel + 0x1A0` | `*const Mat44` (`inv_bind_sub`) | Inverse bind-pose matrices (64 B each) for sub-skeleton bones `b_idx - part0_bones` | Verified (`hook.rs:14478, 14486`) |
| `skel + 0x1D0` | `i32` (`part0_bones`) | Base body bone count (sanity range `16..=1024`) | Verified (`hook.rs:14466-14468`) |
| `skel + 0x1D4` | `i32` (`total_bones` / `n_bones`) | Total bone count across `part0` + all MetaPed clothing/hair sub-skeletons (`part0_bones..=1536`) | Verified (`hook.rs:8918, 14467-14468`) |
| `skel + 0x1D8` | `i32` (`n_slots`) | Unique transform slot count in `buf` (`1..=4096`) | Verified (`hook.rs:8919, 8925-8926`) |

**Layout of the contiguous buffer `buf = *(u64*)(skel + 0x00)`:**

```text
buf + 0x00
 ├── [Region A]  (n_slots + 1) * 0x30 bytes   — VERIFIED Local-Space TRS array (Check R2, 48 B/slot):
 │                 +0x00: quat  [f32; 4]  ([x, y, z, w], Hamilton unit quat relative to parent)
 │                 +0x10: pos   [f32; 4]  ([x, y, z, _], local translation in parent frame)
 │                 +0x20: scale [f32; 4]  ([sx, sy, sz, _], bone-local scale, normally [1, 1, 1])
 ├── [Region B]  obj_base = buf + (n_slots + 1) * 0x30
 │               n_slots * 0x30 bytes         — VERIFIED Object-Space (ped-local) TRS array (48 B/slot):
 │                 +0x00: quat  [f32; 4]  ([x, y, z, w], unit quaternion in ped/object space)
 │                 +0x10: pos   [f32; 4]  ([x, y, z, _], translation in metres from CEntity origin; origin is near pelvis z ≈ 0.056 m, NOT at feet)
 │                 +0x20: scale [f32; 4]  ([sx, sy, sz, _], bone-local scale, normally [1, 1, 1])
 └── [Region C]  map_base = buf + n_slots * 0x60 + 0x30   (= obj_base + n_slots * 0x30)
                 n_bones * 2 bytes            — VERIFIED i16 bone_idx -> slot_idx indirection table:
                   slot = *(i16*)(map_base + b_idx * 2)   (valid when 0 <= slot < n_slots)
```

- **Verified RAGE FK Convention (Check R2, in-game session 15:48:53):**
  - Region A holds **local-space TRS** (`vs_local = 0.00 deg` across live frames).
  - Quaternions are **Hamilton `[x, y, z, w]`**; Forward Kinematics from Region A reproduces Region B (`obj_base`) exactly:
    ```rust
    obj[child].q = quat_mul(obj[parent].q, local[child].q);
    obj[child].p = add(obj[parent].p, quat_rot(obj[parent].q, local[child].p));
    ```
  - **Worked numerical check from live log (Lucia, 15:48:53):**
    - `slot[0]` (`SKEL_ROOT`, `parent = -1`): `ObjB q = [0, 0, 1, 0]`, `p = [0.000, 0.012, 0.056]`.
    - `slot[1]` (`SKEL_Pelvis`, `parent = 0`): `RegA local q = [0, 0.707, 0, 0.707]`, `p = [0, 0, 0]` -> `obj[0].q * local[1].q = [-0.707, 0, 0.707, 0]`, `p = [0.000, 0.012, 0.056]`, matching `ObjB slot[1]` exactly.
    - `slot[2]` (`parent = 1`): `RegA local q = [0.036, 0.001, -0.025, 0.999]`, `p = [0.094, 0.020, -0.093]` -> rotating `local[2].p` by `obj[1].q` and adding `obj[1].p` yields `[0.093, -0.008, -0.038]`, matching `ObjB slot[2]` (`[0.093, -0.008, -0.038]`) to `< 1 mm`, and `obj[1].q * local[2].q` matches `ObjB slot[2].q` (`[-0.706, 0.043, 0.706, -0.009]`) to `< 0.05°`.
    - This fixture is locked into a unit test (`r2_logged_region_a_fk_reproduces_region_b` in `crates/gottwoapples-game/src/ped/pose.rs`).
- **Why `map_base` indirection exists:** MetaPed composes a base body (`part0_bones`) plus clothing/hair/accessory sub-skeletons (`part0_bones..total_bones`). Multiple sub-skeleton bones sharing the same bone name can alias onto the same `slot` in `obj_base`. Both readers and writers must resolve `b_idx -> slot = map_base[b_idx]` and deduplicate writes by `slot` (e.g. a `[u64; 64]` bitset covering up to 4,096 slots, matching `hook.rs:8930, 8995-8997`).
- **Deriving local transforms from Region B (`obj_base`):** Because `obj[child].q = obj[parent].q * local[child].q` and `obj[child].p = obj[parent].p + rotate(obj[parent].q, local[child].p)`, parent-relative local rotations and translations are recovered losslessly from `obj_base`:
  ```rust
  local[child].q = quat_mul(quat_conj(obj[parent].q), obj[child].q);
  local[child].p = quat_rot_inv(obj[parent].q, sub(obj[child].p, obj[parent].p));
  ```

### 1.3 Bone Counts & Bone-Tag Mapping (Story vs. Non-Story Models)

- **Tag-to-Index Lookup (Verified in-game):**
  - `skel_bone_id_to_idx` — RVA **`0x000746E0`** (`config/rvas.json:706`).
  - Verified ABI (`GotTwoApples-public/src/hook.rs:14492-14504`):
    ```rust
    type SkelBoneIdToIdxFn = extern "system" fn(skel: u64, bone_tag_hash: u32, out_idx: *mut i32) -> bool;
    ```
  - **CRITICAL GTA VI DIFFERENCE vs. GTA V:** GTA VI `1.0.2.1` keys bones by **32-bit lowercase JOAAT hash** of the bone name string (`joaat_lower_const` at `hook.rs:14154-14169`), NOT GTA V's legacy 16-bit integer `eBoneTag` IDs!
  - **Already verified live bone names in GTA VI `1.0.2.1` (`hook.rs:14508-14649`):**
    - Spine/Torso/Head (11): `SKEL_Pelvis`, `SKEL_Spine_Root`, `SKEL_Spine0`, `SKEL_Spine1`, `SKEL_Spine2`, `SKEL_Spine3`, `SKEL_Spine4`, `SKEL_Spine5`, `SKEL_Spine6`, `SKEL_Neck0`, `SKEL_Head`. *(Note GTA VI has **7** spine joints `Spine0..Spine6` vs GTA V's 4!)*
    - Arms & Prop Anchors (10): `SKEL_L_Clavicle`, `SKEL_R_Clavicle`, `SKEL_L_UpperArm`, `SKEL_R_UpperArm`, `SKEL_L_Forearm`, `SKEL_R_Forearm`, `SKEL_L_Hand`, `SKEL_R_Hand`, `PH_L_Hand`, `PH_R_Hand`.
    - Legs (6): `SKEL_L_Thigh`, `SKEL_R_Thigh`, `SKEL_L_Calf`, `SKEL_R_Calf`, `SKEL_L_Foot`, `SKEL_R_Foot`.
  - *(Note: `ENTITY::GET_ENTITY_BONE_INDEX_BY_NAME` handler `0x03C09B00`, hash `0x3893EDB145357016` in `docs/research/vise/leonida-natives-refresh-proposal.tsv:41` is the script-native wrapper, unnecessary since `0x000746E0` takes `skel` directly with zero handle lookup.)*
- **Bone counts across models:**
  - `hook.rs:14468` bounds `part0_bones` to `16..=1024` and `total_bones` to `16..=1536`, reflecting GTA VI's high-detail MetaPed skeletons (story protagonists Jason `0xfbf1dae41545b75d` & Lucia `0x6b13b6b43f959856` carry facial rigs, corrective/twist bones, and MetaPed clothing sub-skeletons, whereas ambient NPCs carry lighter rigs and animals carry non-humanoid skeletons).
  - **Verified (in-game — Check R3 & real skeleton dumps):**
    - Lucia (`0x6B13B6B43F959856` / `0x7993ED5CA8978529`): `part0_bones = 596`, `total_bones = 812–918` (fluctuates as MetaPed clothing parts stream), `palette_core = 30/30`, `palette_extra = 21/21`, `candidates = 66/68` (`IK_Root`/`IK_Head` absent).
    - Jason (`0xFBF1DAE41545B75D`): `part0_bones = 560`, `total_bones = 851` (291 MetaPed clothing bones), `palette_core = 30/30`, `palette_extra = 21/21`.
    - Ambient NPC (`0x1EB9238F686A8FFC`): `total_bones = 131`, `palette_core = 21/30`, with `SKEL_Pelvis` bind axes rotated `~180°` relative to Jason/Lucia.
    - **Verified real parent topology (`1.0.2.1` dumps of Jason & Lucia):** `SKEL_Pelvis` and `SKEL_Spine_Root` are **siblings both parented to `SKEL_ROOT`** (`local_p = [0, 0, 0]`), `SKEL_L_Clavicle` / `SKEL_R_Clavicle` are children of `SKEL_Spine6`, and `SKEL_Head` descends through `SKEL_Neck0 -> SKEL_Neck1 -> SKEL_Neck2 -> SKEL_Head`. Trimmed real fixtures live in `crates/gottwoapples-game/tests/fixtures/{jason_standing,jason_midjump,lucia_standing,lucia_midjump}.json` (all 4 verified against `fk_from_local_trs_scaled` to `< 0.1°` / `< 1 mm`).

### 1.4 Cheap Per-Frame Read Strategy & Frame Timing

- **Stable Skeleton Cache Key — `(skel, part0_bones, model_hash)` (NOT `buf`, `total_bones`, or `n_slots`!):**
  - **Live finding (session 15:48:53):** Keying the cache on `(skel, buf, total_bones, n_slots)` caused full cache rebuilds every 15–150 ms (`mirror_ms max = 6.8 ms`) because RAGE dynamically swaps `skel->buf` and fluctuates `n_slots` (`884/878`, `812/806`, LOD `70`) as MetaPed clothing parts and LODs stream.
  - **Fix:** Key `SkeletonCache` strictly on `(skel, part0_bones, model_hash)`. On steady-state frames, `refresh_skeleton_cache` silently updates `header.buf` / `header.n_slots` (`Unchanged`) with zero log spam and zero `0x000746E0` calls; when MetaPed clothing sub-skeletons change (`total_bones`, `parents_sub`, or `inv_bind_sub` changes), it cheaply re-reads `parents_sub[0..sub_count]` and `inv_bind_sub[0..sub_count]` and rebuilds the sub-skeleton topological list & `ClothingBoneMap` (`ClothingUpdated`) without re-resolving `part0` bone tags or `part0` `invBindPose`.
  - Likewise, `begin_pose_overwrite` inside the `skin_mtx_*` hooks validates `n_bones >= expected_part0_bones && n_bones <= MAX_SKELETON_BONES && (1..=4096).contains(&n_slots)` instead of requiring exact `n_slots` equality (which previously rejected ~30% of skinning hits during slot fluctuations).
- **Frame Timing — `MainTick` (`0x00B0C9BD`) vs. `skin_mtx_ped_callsite` (`0x035AC160`):**
  - **Verified (in-game — Check R4 / W4, session 15:48:53):** `skin_mtx_ped_callsite` (`0x035AC160`) **never fires** (`ped = 0, local_ped = 0` over all 5 s windows); all live ped skinning hits arrive via `base` (`0x04E3334B`, ~490/5 s) and `mp_3x4` (`0x0534D620`, ~165/5 s), plus occasional `lod`.
  - **Consequence:** Do **not** rely on `skin_mtx_ped_callsite` for local-player pose capture. Reading the local player's full `obj_base` (`0..total_bones`, including MetaPed clothing sub-skeletons) directly inside `MainTick` (`0x00B0C9BD`) via `read_all_object_transforms_fast` (1 × 32-byte `veh_read` per bone, ~851–918 bones ≈ ~25–45 µs) is simple, reliable, and captures both body and clothing bones on every ped model.

---

## 2. Write: Driving a Copy Ped to an Arbitrary Pose (Zero Flicker)

### 2.1 Evaluation of the Three Write Options

| Option | Mechanism | Flicker Risk | Physics / IK / Ragdoll Stability | Clothing Sub-Skeletons (`part1..N`) | Verdict |
|---|---|---|---|---|---|
| **Option A: GPU Skinning Upload Sandwich (`skin_mtx_*`)** | Hook the 4 verified skinning upload functions (`config/rvas.json:380-392`). On a pose-synced copy: **Save** `obj_base` -> **Overwrite** `obj_base` -> call `orig(...)` -> **Restore** `obj_base`. | **Zero.** Executes strictly after all anim/IK/ragdoll jobs finish and immediately before GPU `3x4` & Dual-Quaternion skinning matrices are built. | **Highest.** Restoring `obj_base` immediately means the game's own anim graph, physics capsule, IK, and ragdoll solver never see mutated bone memory and never diverge or explode. | **100% Automatic.** `0x0355B170` + `0x0534D620` + `0x0534DBA0` upload `part0` and all attached MetaPed clothing parts in the same pass (`hook.rs:9094-9115`). | **RECOMMENDED** |
| **Option B: Direct `crSkeleton` overwrite in `MainTick` / `CamUpdate` (+ anim freeze)** | Write `obj_base` from `MainTick` (`0x00B0C9BD`) or `CamUpdate` (`0x00A81960`) and try to suppress the copy's animation graph. | **High.** Even with `FREEZE_ENTITY_POSITION` (`0x03C08A00`) or `clear_ped_tasks_immediately` (`0x01C97670`), GTA VI's idle motion tree, breathing, head-look, and foot-IK still overwrite `obj_base` every frame unless a new per-ped anim-eval bypass hook is reverse-engineered. `CamUpdate` can also race async anim worker jobs. | **Medium–Low.** Mutating persistent `obj_base` feeds mutated positions back into next frame's IK/cloth/ragdoll. | Clothing sub-bones drift or snap back if animation jobs overwrite them out of order. | **Not Recommended** (probe `CamUpdate` only as Check W4) |
| **Option C: Engine "pose override" (`TASK_PLAY_ANIM` / synthetic `crClip` / IK natives)** | Feed poses through RAGE's animation/clip or IK APIs. | Low if supported, but **no per-bone pose-override native exists** in `1.0.2.1`. Authoring synthetic `crClip`/`crAnimation` blocks at 30 Hz is invasive and still overridden by ragdoll/IK layers. | Still fought by foot-IK and ragdoll transitions. | Complex. | **Rejected** |

### 2.2 The 4 Verified `skin_mtx_*` Hook Points (`config/rvas.json:380-392`)

All 9 callsites and 4 target signatures are **Verified (in-game / shipping code)** in `GotTwoApples-public/src/hook.rs:9048-9250` and already exist in `config/rvas.json`:

| Hook Group | Callsite RVA(s) | Original Target RVA | Verified x64 Signature | How Target Copy Is Identified |
|---|---|---|---|---|
| **1. Per-Ped Skinning Upload** | `skin_mtx_ped_callsite`: `0x035AC160` | `0x0355B170` | `(draw_buf: u64, ped: u64, mode: u32, frame: u32, flag: u8)` | Direct `ped` pointer match (covers base `part0` + all attached MetaPed clothing sub-skeletons in one call) |
| **2. Base `grmMatrixSet::Update`** | `skin_mtx_callsite`: `0x04E3334B` | `0x04E333F0` | `(job: *mut u8)` (`skel = *(u64*)(job+0x00)`, `mode = *(u32*)(job+0x10)`) | `skel` pointer match (worker-thread base `3x4` matrix job) |
| **3. MetaPed LOD Remapped Upload** | `skin_mtx_lod_callsite_1`: `0x033819EF`<br>`skin_mtx_lod_callsite_2`: `0x00446F31` | `0x0534DBA0` | `(skel: u64, out_buf: u64, count: u32, remap: u64)` | `skel` pointer match (LOD mesh upload) |
| **4. MetaPed Drawable (`3x4` & DQ+Scale)** | `skin_mtx_mp_callsite_1..5`:<br>`0x039E31E8`, `0x039E3254`, `0x003B1A18`, `0x003B1D47`, `0x0133A798` | `0x0534D620` | `(out_mset: u64, skel: u64, remap: u64, count: u32, is_dq: u8)` | `skel` pointer match (both `3x4` `is_dq == 0` and Dual-Quaternion+Scale `is_dq == 1`) |

**Thread-Local Re-entrancy Guard (`IN_POSE_WRAP`):**
Just like `IN_BODY_SKEL_WRAP` (`hook.rs:1108, 8896, 9001`), because `0x0355B170` (Hook 1) internally calls `0x0534D620` / `0x0534DBA0` / `0x04E333F0` (Hooks 2–4) on the same thread, a `thread_local! Cell<bool>` ensures a nested call sees the already-overwritten `obj_base` once and never double-saves/double-overwrites! Meanwhile, worker-thread jobs dispatched asynchronously to Hooks 2–4 (which do not run inside Hook 1's call stack) still match `skel` and apply the exact same pose!

### 2.3 Worker-Thread Concurrency & Lock-Free Triple Buffering (Multi-Player Ready)

`GotTwoApples-public/src/hook.rs:8903` uses a single global spinlock (`BODY_SKEL_SPIN`) because Body Sculptor only targets 1 ped (`local_player_ped`). For MP with **8–32 remote copies** skinned across RAGE worker threads simultaneously:

1. **Pre-compute FK once per frame on `MainTick` (NOT on skinning workers!):**
   - On `MainTick`, for each visible pose-driven copy (`dist <= 120 m`):
     - Sample `PoseTrack` at `t_play`, run NLERP + forward kinematics (`~3 µs/copy`), and write a flat array of `PoseWrite { slot: u16, quat: [f32; 4], pos: [f32; 3] }` (plus unmapped child bone propagations — or compute unmapped child propagation on the worker right from `obj_base`, see §4.3) into the copy's **back slot of a 3-slot triple buffer**.
     - Atomically publish `published_idx` (`Ordering::Release`).
2. **Fixed lock-free slot table (`MAX_POSE_COPIES = 32`):**
   - `ACTIVE_POSE_COUNT: AtomicU32` — **0.00 ms fast path** when offline or no pose-driven copies exist (`if ACTIVE_POSE_COUNT.load(Relaxed) == 0 { orig(...); return; }`).
   - Each slot `PoseCopySlot` has its own `ped: AtomicU64`, `skel: AtomicU64`, `in_flight: AtomicU32`, `skel_spin: AtomicBool` (serializing only two worker jobs that hit the *exact same* `skel` concurrently; zero contention between different players!), and a fixed inline `SaveBuf` (`saved_ptr`, `saved_q`, `saved_pos` — zero worker stack bloat, zero heap allocations!).
3. **Coexistence with `bin\dxgi.dll` (GotTwoApples Menu Body Sculptor):**
   - **CRITICAL:** `GotTwoApples-public` patches the exact same 9 `skin_mtx_*` callsites (`hook.rs:9173-9250`), and currently its `patch_tail_jump_callsite` (`:9127`) rejects any callsite whose target != `expected_target`. Since `GotTwoApplesMP.dll` loads ~20 s *before* `bin\dxgi.dll` (`docs/research/mp2/s1-loading-hookhub.md` §1.3), naive patching would break Body Sculptor (or vice versa).
   - **Solution:** Add a `SkinMtxChain` / `allow_foreign_e8_chain` convention (or extend `crates/gottwoapples-hookhub` ABI minor v1.2 with `skin_mtx` wrapper registration) so `bin\dxgi.dll` (sculpting `local_player_ped`) and `GotTwoApplesMP.dll` (posing remote copies) chain cleanly in either load order!

### 2.4 Capsule, Collision, Foot-IK, Ragdoll, and Held Weapons Under Option A

- **Foot-IK:** Because the sender's finalized `obj_base` **already contains GTA VI's real foot-IK, stair stepping, slope lean, and hand-on-ledge placement** against identical static map geometry, overwriting `obj_base` at `skin_mtx_*` displays the sender's true IK directly without the copy's own local IK bending knees against slightly offset ground.
- **Ragdoll:** **Do NOT trigger local `GIVE_PED_NM_MESSAGE` on a pose-driven copy!** Running two independent Euphoria/NaturalMotion ragdoll physics simulations on sender and receiver always diverges within 100 ms. Instead, keep `SET_PED_CAN_RAGDOLL(copy, false)` (`0x04BE1B40`) on pose-driven copies and stream the sender's actual ragdolled `crSkeleton` pose directly — producing **exact 1:1 tumbles, impacts, and get-up animations**!
- **Physics capsule & collision:** The copy's `CPed` entity (`phInst` at `ped+0x38`) remains live at the interpolated world position:
  - Normal on-foot combat: bullets/projectiles still hit the copy's capsule cleanly.
  - Close proximity / climbing / vehicle entry (`dist_to_local < 1.2 m` or `EnteringVehicle` / `ExitingVehicle` / `Climbing` / `Vaulting` / `Ragdoll`): suppress capsule push-apart against nearby vehicles or the local player (`set_entity_collision` `0x020833E0` or `ENTITY::SET_ENTITY_NO_COLLISION_ENTITY` handler `0x03C14850`) so the copy smoothly climbs onto a van roof (`f13.png`) or steps through a car door frame without getting pushed away!
- **Held weapons / attached props ([UNVERIFIED — Check W1]):**
  - Because Option A restores `obj_base` immediately after `orig(...)`, a held weapon entity attached to `PH_R_Hand` may read `PH_R_Hand` *earlier* in the frame (before `skin_mtx_*`), causing the gun to float at the copy's un-overridden hand position while the arms are posed elsewhere!
  - **Two clean mitigations (choose based on Phase 1 Test W1):**
    1. **Weapon-matrix alignment (recommended if W1 shows weapon lag):** On `MainTick` / `CamUpdate`, resolve the copy's held weapon entity via already-verified `WEAPON::GET_CURRENT_PED_WEAPON_ENTITY_INDEX` (`0x0213CE40`, `rvas.json:1072`) + `entity_from_script_handle` (`0x007BA630`, `rvas.json:1068`), compute `M_world_hand = M_entity * M_obj_posed(PH_R_Hand)` (with weapon grip offset), and apply via `CEntity::SetMatrix(..., bWarp = false)`.
    2. **Keep underlying aim task:** Keep `TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD` (`0x044E65E0`) active when `pflag::AIMING` is set so the copy's underlying `PH_R_Hand` is already raised near the aim vector (also gives accurate muzzle origins for `SHOOT_SINGLE_BULLET_BETWEEN_COORDS` `0x03EB4010`).
- **Shadows & TAA motion vectors ([UNVERIFIED — Check W2, W3]):**
  - Hooking all 4 `skin_mtx_*` groups covers main render, LODs, Dual-Quaternion meshes, and shadow-caster skinning uploads (confirm shadow pose match in Phase 1 Check W2).
  - If TAA/DLSS exhibits motion-vector ghosting on posed copies (Check W3), inspect whether `buf` Region A (`buf + 0x00 .. obj_base`, Check R2) feeds previous-frame skinning matrices.

---

## 3. Root Motion, Kinematic Placement & 30 Hz Interpolation

### 3.1 Exact Coordinate Frame Coupling

Every rendered bone vertex is transformed by:

```text
M_world(bone) = M_entity(CEntity +0x40..+0x80) * M_obj(crSkeleton obj_base[slot]) * InvBindPose[b_idx]
```

Because `M_obj` is in **entity-local space**, any mismatch between the copy's `M_entity` `(pos, heading)` and the sender's `M_entity` `(pos, heading)` at the same instant immediately causes **foot sliding, moonwalking, or poses rotated into thin air** (e.g. climbing beside a van instead of on its side panel).

### 3.2 Recommended Root Strategy While Pose-Driven

**Keep `PlayerState` streaming at 30 Hz, and switch the copy's on-foot root driver from task-locomotion to kinematic placement whenever pose data is fresh:**

| Aspect | Task-Only Mode (Today / Fallback) | Pose-Driven Mode (New) |
|---|---|---|
| `PlayerState` (30 Hz) | Active (drives `apply_copy_movement` + `apply_discrete_state`) | **Still Active** (drives blips, nametags, server culling, weapon equip, mirrored bullets, health/death, vehicle seat table, and instant fallback) |
| Copy locomotion tasks | `TASK_GO_STRAIGHT_TO_COORD`, `TASK_JUMP`, `TASK_CLIMB`, `GIVE_PED_NM_MESSAGE` | **Paused/Cleared** (`CLEAR_PED_TASKS` `0x044F7490` once on entry to `PoseDriven`, inert idle, `SET_PED_CAN_RAGDOLL(false)`) |
| Copy `M_entity` `(pos, heading)` | Driven by game AI walker + soft convergence + 3–6 m snaps | **Placed every frame** to `PlayerTrack` interpolated `(pos(t_play), heading(t_play))` via **`ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` (`0x01B74350`, `rvas.json:1043`, `clear_tasks=0, bWarp=0`)** for `dist <= 20 m` (and `teleport_entity` only on teleports `> 20 m`). Zero `CPortalTracker` 64-slot ring overflow! |
| Copy velocity / gravity | Native physics velocity | Set `set_velocity_with_handle` (`0x05DAA7E0`) to `[0, 0, 0]` (or freeze vertical gravity when climbing/airborne via `phys_freeze` `0x02FF4790`) so gravity never drops the copy between `MainTick` and render while climbing a van or jumping! |
| Non-upright `CEntity` tilt (ragdoll / swim / skydive) | Handled by native tasks | **Fold `CEntity` pitch/roll into the root bone!** Sender computes `q_yaw = quat_from_heading(heading_rad)` and `q_tilt = conj(q_yaw) * q_entity`, then transmits `q_root_wire = q_tilt * q_obj[root]` (or transmits a 6 B `entity_quat` in `PlayerPose`). Receiver places `M_entity` upright at `heading(t_play)` and gets **100% accurate 3D orientation** during dives, swims, skydives, and ragdolls without fighting `CPed` upright constraints! *(Verify `CEntity` tilt behavior in Check R5.)* |

### 3.3 Shared Playback Timeline (`t_play`) & Pose Interpolation

`mp/src/sync/players/track.rs` already maintains a monotonic sender-clock-mapped interpolation buffer (`PlayerTrack`, `MIN_INTERP_DELAY_MS = 100.0`, `MAX_INTERP_DELAY_MS = 300.0`, `TRACK_HISTORY = 32`).

- **Strict Clock Synchronization:** `PoseTrack` (ring buffer of 16 decoded poses per peer, keyed by packet `header.timestamp_ms`) MUST sample at the **exact same `t_play = sampled.at_ms`** returned by `PlayerTrack::sample(now)`!
  - This guarantees `M_entity(t_play)` and `M_obj(t_play)` are locked to the **same millisecond** of sender time — zero torso-before-capsule twist on sharp turns, zero foot-compression mismatch on jump landings.
  - On LAN / low-jitter links (`jitter < 15 ms`), `MIN_INTERP_DELAY_MS` for pose-driven peers can optionally tighten from `100 ms` to `66–80 ms` (2–2.5 packets at 30 Hz) for snappier responsiveness.
- **Between-Packet Interpolation (30 Hz -> 60/120/144 FPS):**
  - Given bracketing pose keyframes `(P0 @ t0, P1 @ t1)` with `alpha = ((t_play - t0) / (t1 - t0)).clamp(0.0, 1.0)`:
    - **Rotations:** Hemisphere-aligned **NLERP** per bone:
      ```rust
      let dot = q0[0]*q1[0] + q0[1]*q1[1] + q0[2]*q1[2] + q0[3]*q1[3];
      let sign = if dot < 0.0 { -1.0 } else { 1.0 };
      let q = normalize([
          q0[0] + (sign * q1[0] - q0[0]) * alpha,
          q0[1] + (sign * q1[1] - q0[1]) * alpha,
          q0[2] + (sign * q1[2] - q0[2]) * alpha,
          q0[3] + (sign * q1[3] - q0[3]) * alpha,
      ]);
      ```
      At 33.3 ms intervals (typical joint sweep `< 20°`), NLERP has `< 0.05°` error vs. SLERP and takes **~10 ns/bone** (`< 0.5 µs` for 50 bones).
    - **Pelvis translation delta:** Linear interpolation `lerp(pelvis0, pelvis1, alpha)` (reset/snap if `PlayerTrack` signaled `snapped == true`).
    - **Packet delay / loss:** Hold the newest pose for up to `100 ms` (never unbounded rotational extrapolation, which hyper-extends knees/elbows!); between `100–250 ms` smoothly cross-fade out to `TaskOnly` (§7).

---

## 4. Cross-Model Skeleton Retargeting (Story vs. Non-Story)

### 4.1 Why Raw Indices and Object-Space Positions Break Cross-Model

1. **Raw `b_idx` / `slot` indices are unstable** across story models (Jason vs. Lucia), non-story NPCs, and **even across outfits on the same player** (MetaPed adds/removes clothing sub-skeleton bones, changing `total_bones` and `n_slots`).
2. **Raw `pos_obj` positions break proportions:** Copying Jason's (taller) object-space bone coordinates onto Lucia or a shorter NPC stretches limbs and pulls joints out of sockets.

### 4.2 Canonical Bone-Tag Palette (`POSE_PALETTE_V1`)

Every bone on the wire is addressed by its fixed index `0..K` in a versioned canonical palette (`palette_ver = 1`), resolved locally on each client via `skel_bone_id_to_idx(skel, joaat_lower(name), &mut b_idx)` (`0x000746E0`):

- **Tier 1 — Core Full-Body (30 bones, bits `0..30` of `bone_mask: u64`):**
  - **Root / Pelvis (2):** `SKEL_ROOT`, `SKEL_Pelvis`
  - **Spine / Neck / Head (10):** `SKEL_Spine_Root`, `SKEL_Spine0`, `SKEL_Spine1`, `SKEL_Spine2`, `SKEL_Spine3`, `SKEL_Spine4`, `SKEL_Spine5`, `SKEL_Spine6`, `SKEL_Neck0`, `SKEL_Head` *(plus `SKEL_Neck1` if confirmed by Check R3 — 31 bones)*
  - **Left Arm (4):** `SKEL_L_Clavicle`, `SKEL_L_UpperArm`, `SKEL_L_Forearm`, `SKEL_L_Hand`
  - **Right Arm (4):** `SKEL_R_Clavicle`, `SKEL_R_UpperArm`, `SKEL_R_Forearm`, `SKEL_R_Hand`
  - **Left Leg (4):** `SKEL_L_Thigh`, `SKEL_L_Calf`, `SKEL_L_Foot`, `SKEL_L_Toe0`
  - **Right Leg (4):** `SKEL_R_Thigh`, `SKEL_R_Calf`, `SKEL_R_Foot`, `SKEL_R_Toe0`
  - **Prop / Weapon Anchors (2):** `PH_L_Hand`, `PH_R_Hand`
- **Tier 2 — Close-Range Fingers & Extras (up to 22 bones, bits `32..54`, sent only when `<= 25 m`):**
  - Left & Right fingers (`SKEL_{L,R}_Finger{0..4}{0..1}` = 20 proximal/middle phalanges — tips follow rigidly or curl analytically; exact GTA VI finger names confirmed in Check R3), plus `IK_Head` / jaw if useful.

### 4.3 Exact Same-Model Path (with Clothing Bones) vs. Cross-Model `RestNormalized` Retargeting

**What broke in the 6e8516a live test (session 16:20:28) and how real dumps resolved both issues:**
1. **Static clothing on same-model mirror (`Jason -> Jason` with shirt on, `bones=560/851`):** `read_part0_object_transforms` and `LocalPoseFrame` only captured `part0` (`0..560`), leaving all 291 MetaPed clothing bones (`560..851`) in the frozen copy's static idle drape, and `refresh_skeleton_cache` never read `inv_bind_sub` (`skel + 0x1A0`).
2. **Broken cross-model retargeting (`Jason -> Lucia` legs folded into chest; NPC `0x1EB9238F686A8FFC` twisted):**
   - Real GTA VI `1.0.2.1` dumps revealed that **`SKEL_Pelvis` and `SKEL_Spine_Root` are siblings both parented to `SKEL_ROOT`**, and `SKEL_L/R_Clavicle` are children of `SKEL_Spine6`. Because `reconstruct_canonical_rotations` previously skipped `SKEL_ROOT` and moved only `SKEL_Pelvis`, jumping lifted Lucia's pelvis/legs (`+0.30 m`) while leaving `SKEL_ROOT` + `SKEL_Spine_Root` + upper torso stuck at ground height (`-0.035 m`), shoving her legs straight into her chest!
   - Meanwhile, `DirectLocal` carried Jason's raw rest-axis offsets (up to `10.1°` vs Lucia and **`179.7°`** on NPC `0x1EB9238F686A8FFC`'s `SKEL_Pelvis`), twisting limbs whenever rest axes differed.

**Verified Two-Path Pose Pipeline:**

#### Path A — Exact Same-Model Path (Base Body + MetaPed Clothing Sub-Skeletons)
When source and copy share the same `part0` skeleton (`part0` pointer equal or `part0_skeletons_match`: identical `part0_bones`, identical `part0` parent hierarchy, and matching core palette bone indices):
1. **Capture full skeleton (`0..total_bones`):** Read `obj_base` for all `0..total_bones` via `read_all_object_transforms_fast` (zero steady-state allocs).
2. **Match clothing parts (`ClothingBoneMap` via `build_clothing_bone_map`):** On spawn or `ClothingUpdated`, partition `part0_bones..total_bones` into connected clothing sub-trees (`part_index >= 1`, `attach_bone` in `part0`) and match destination parts to source parts by optional `(part, tag)` and topological parent + bind-local TRS signature (`< 5 mm` pos, `< 2°` rot, `>= 80%` part coverage).
3. **Apply full local TRS + rigid clothing fallback (`apply_exact_local_pose_pure` & `hooks.rs`):**
   - **`part0` bones (`0..part0_bones`):** Copy full parent-relative local TRS `(local_q, local_p)` (including root-level `part0` bones and facial/corrective translations) so all 560 Jason / 596 Lucia `part0` bones match **1:1** (`< 0.05° / < 1 mm` on real dumps).
   - **Matched MetaPed clothing parts:** Copy full local TRS `(local_q, local_p)` from the matched source bone `s = clothing_map.dst_to_src[d]` (preserving cloth/hair physics drape, bounce, and flutter 1:1 even if parts loaded in a different order).
   - **Unmatched MetaPed clothing parts:** Follow their `part0` attach bone rigidly via rest geometry `obj_new = obj_attach_new * inv(obj_attach_rest) * obj_clothing_rest` (walked through the part's parent map with `(q_bind_local, v_bind_local)` from `inv_bind_sub`, falling back to live `orig_bones` FK if `inv_bind_sub` is invalid/unavailable).

#### Path B — Cross-Model / Network Path (`RestNormalized` Default)
When source and copy have different skeletons (Jason ↔ Lucia ↔ NPC) or arrive over the compact 51-bone network palette (`POSE_PALETTE_V1`):
1. **Default mode is `RetargetMode::RestNormalized`** (legacy `DirectLocal` kept opt-in behind `[debug] pose_direct_local = true`):
   - **Verified palette parent chain:** `SKEL_Pelvis` and `SKEL_Spine_Root` both parent to `SKEL_ROOT`; `SKEL_L_Clavicle` and `SKEL_R_Clavicle` parent to `SKEL_Spine6`.
   - **Rest-relative object-space delta:** Per canonical bone `k` (including `SKEL_ROOT`), compute the source's object-space rotation delta from its own `invBindPose` rest orientation:
     ```rust
     D_obj_src[k] = q_tilted_src[k] * conj(q_bind_obj_src[k]);
     D_rel[k]     = conj(D_obj_src[cp]) * D_obj_src[k];
     ```
   - **Apply onto destination bind pose:** Reconstruct virtual chain `D_obj_virtual[k]` (automatically composing missing intermediate canonical bones such as `SKEL_Spine5`/`SKEL_Spine6` on lighter NPCs) and apply onto the receiver's bind pose:
     ```rust
     q_obj_dst[k] = D_obj_virtual[k] * q_bind_obj_dst[k];
     ```
   - **Walk destination's real parent chain:**
     - Position `SKEL_ROOT` at `dst_root_bind_pos + root_delta * height_ratio` and `SKEL_Pelvis` at `dst_pelvis_bind_pos + pelvis_delta * height_ratio` (where `height_ratio = (dst_pelvis_bind_z / src_pelvis_bind_z).clamp(0.75, 1.35)` uses standing pelvis-to-foot bind leg height). Keeping `SKEL_ROOT` moving with `SKEL_Pelvis` ensures `SKEL_Spine_Root` and the upper torso move cleanly with the hips on jumps/crouches!
     - Extra/unmapped intermediate `part0` bones (e.g. `SKEL_Neck2`, forearm twist helpers) receive **identity deltas** from their bind pose (`new_q[u] = new_q[p] * q_bind_local[u]`), preserving the receiver's own live scaled bone lengths `v_rel`.
     - MetaPed clothing sub-skeleton bones (`is_clothing`) follow their `part0` attach bone rigidly via `(q_bind_local, v_bind_local)` (`obj_attach_new * inv(obj_attach_rest) * obj_clothing_rest`, falling back to live FK when `inv_bind_sub` is unavailable).
2. **Offline Real-Dump Verification (`crates/gottwoapples-game/tests/pose_retarget.rs`):**
   - Verified on trimmed real Jason (`_1` standing, `_9` mid-jump) and Lucia (`_15` standing, `_16` mid-jump) dumps plus a synthetic NPC with 180°-flipped Pelvis bind axes, 90°-rotated arm axes, missing `Spine5..6`, and extra unmapped chain bones with stale 45° idle twists:
     - Foot/hand/head directions vs. pelvis: **`1.0°–6.8°`** across Jason ↔ Lucia standing & mid-jump (all `< 10°`).
     - Knee flexion match: **`0.4°`** error with identical bend-plane hinge sign.
     - Mid-jump pelvis height prediction: Jason → Lucia predicts `+0.294 m` vs real Lucia mid-jump `+0.298 m` (`4 mm` error); Lucia → Jason predicts `+0.412 m` vs real Jason mid-jump `+0.408 m` (`4 mm` error).
     - Rest-pose sanity: when source is at bind rest, every mapped & unmapped destination bone stays within **`< 1.0°`** of rest (zero bones flip `> 90°`).
3. **Non-Humanoid / Animal Guard:**
   - If `mapped_core_bones < 12` (e.g., player swapped to a dog/alligator/bird via `Play As Animals`), mark the copy as non-humanoid and stay in `TaskOnly` fallback automatically.

---

## 5. Wire Format, Compression, Capability Gating & 8+ Player Scaling

### 5.1 Protocol v3 Integration (`crates/gottwoapples-mp-proto`)

Reuses the existing v3 capability & packet extension pattern (`crates/gottwoapples-mp-proto/src/lib.rs:116-200`):

- **Capability bit:**
  ```rust
  // crates/gottwoapples-mp-proto/src/lib.rs (pub mod caps)
  pub const PED_POSE: u32 = 1 << 8; // 0x0000_0100 (1 << 7 is taken by caps::VEHICLE_LOOKS)
  ```
  Added to `caps::ALL_V3` (clients advertise in `Hello::caps`, server intersects in `Welcome::caps = hello.caps & cfg.server_caps`).
- **Packet type:**
  ```rust
  // crates/gottwoapples-mp-proto/src/lib.rs (pub enum PacketType)
  PlayerPose = 19, // unreliable 30 Hz stream, relayed immediately like PlayerState (9)
  ```
- **Backward compatibility:**
  - `mp-server` checks `(other.caps & caps::PED_POSE) != 0` before relaying `PacketType::PlayerPose` — old clients (1.0.0 / 1.0.1) **never receive packet type 19** and never hit `DecodeError::UnknownPacketType(19)`.
  - New clients connected to an older server see `(negotiated_caps & caps::PED_POSE) == 0` and do not transmit `PlayerPose`, continuing seamlessly with `PlayerState` task sync.

### 5.2 Smallest-Three Quantised Quaternion Encoding

Every bone and root rotation in `PlayerPoseMsg` uses `crates/gottwoapples-mp-proto/src/wire.rs`'s **48-bit smallest-three** encoding (`quantize_quat_48` / `dequantize_quat_48`):
1. Find `max_idx = argmax_i |q[i]|` (`0..=3`). Because `|q| = 1`, `|q[max_idx]| >= 0.5` and all three remaining components lie strictly inside `[-1/sqrt(2), +1/sqrt(2)]` (`±0.70710678`).
2. Canonicalize hemisphere: if `q[max_idx] < 0.0`, negate all 4 components (`-q` is the identical rotation).
3. Pack `max_idx` (2 bits) + 3 × 15-bit quantized components (`0..=32767`) + 1 spare bit = **6 bytes/bone**.
4. Decode reconstructs `q[max_idx] = (1.0 - a*a - b*b - c*c).max(0.0).sqrt()` and normalizes defensively.

- **Worst-case angular reconstruction error:** **`< 0.009°`** (analytical bound `0.0086°` at the `(±0.5, ±0.5, ±0.5, ±0.5)` corner, verified across 2,000+ random & corner quaternions to be well below the `< 0.05°` target).

### 5.3 Exact `PlayerPose` Wire Layout (`crates/gottwoapples-mp-proto/src/pose.rs`, MTU-Safe `<= 1200 B`)

Because networked copies are spawned with the sender's own `model_hash`, the primary network path is the **exact same-model `part0` local-rotation path** (aiming for **150+ bones** up to **`MAX_BONES_PER_PACKET = 186`** at 48-bit smallest-three inside one 1200 B datagram). Cross-model `RestNormalized` (`POSE_BONE_SET_PALETTE_V1 = 1`, `pose_flag::CROSS_MODEL_PALETTE`) remains supported over the exact same wire format as a fallback.

```text
Offset  Size   Field
------  ----   -------------------------------------------------------------------------
 0      18 B   G2MP v3 common Header (packet_type = 19, seq, ack, ack_bits, timestamp_ms)
18       2 B   player_id: u16           (stamped by server on relay; matches PlayerStateMsg)
20       2 B   pose_seq: u16            (monotonic per-sender pose sequence; wrapping u16)
22       4 B   sender_timestamp_ms: u32 (sender pose capture timestamp in ms)
26       8 B   model_hash: u64          (ped model hash; matches PlayerState::model_hash)
34       4 B   bone_set_id: u32         (canonical bone-order id agreed per model_hash;
                                         1 = POSE_BONE_SET_PALETTE_V1 cross-model fallback)
38       1 B   flags: u8                (bit 0: KEYFRAME, bit 1: DELTA, bit 2: CROSS_MODEL_PALETTE,
                                         bit 3: SEATED, bit 4: RAGDOLL, bit 5: HAS_ROOT_QUAT,
                                         bit 7: wire-only HAS_CLOTHING)
39       2 B   pelvis_bind_z_mm: u16    (sender neutral pelvis height in mm, e.g. 960)
41       6 B   pelvis_delta_q16: [i16; 3] (pelvis offset from bind in 0.5 mm ticks, ±16.3835 m)
47       6 B   root_quat_48: [u8; 6]    (48-bit smallest-three root/pelvis orientation w/ tilt)
53       1 B   bone_encoding: u8        (0 = IndexList, 1 = Bitmask — auto-selected per packet)
-- If bone_encoding == 0 (IndexList — optimal for tiny/widely spaced sparse deltas):
54       1 B   bone_count: u8           (0..=186)
55     2*N B   bone_indices: [u16; N]   (strictly ascending, each < 1024)
55+2N  6*N B   bone_quats: [[u8; 6]; N] (48-bit smallest-three local rotations)
-- If bone_encoding == 1 (Bitmask — optimal for dense sets / 150+ bone keyframes):
54       1 B   mask_base_byte: u8       (0..=127; bit 0 of mask[0] is bone mask_base_byte * 8)
55       1 B   mask_len_bytes: u8       (1..=128; base + len <= 128, covering indices 0..1024)
56       M B   mask: [u8; M]            (LSB-first bitmask; popcount N <= 186)
56+M   6*N B   bone_quats: [[u8; 6]; N] (48-bit smallest-three local rotations in ascending bit order)
-- Optional trailing clothing-parts section (present iff wire HAS_CLOTHING bit is set):
+0       1 B   part_count: u8           (1..=16)
For each part:
  +0     4 B   part_hash: u32           (stable clothing sub-skeleton signature)
  +4     1 B   bone_count: u8           (1..=128)
  +5   2*K B   bone_indices: [u16; K]   (strictly ascending part-local indices < 1024)
  +5+2K 6*K B  bone_quats: [[u8; 6]; K] (48-bit smallest-three local rotations)
```

**Why Hybrid Bitmask / IndexList + Stateless Sparse Deltas + Optional Clothing Budget:**
- **Never send relative `q_diff = inv(q_prev) * q_cur` on unreliable UDP:** Every bone rotation is an **absolute** local rotation. Periodic keyframes (`pose_flag::KEYFRAME`, default every 15 frames / 0.5 s via `POSE_KEYFRAME_INTERVAL`) carry the sender's full chosen bone set, while intermediate frames (`pose_flag::DELTA`, built via `PlayerPoseMsg::build_delta_bones`) omit bones changed `< 0.5°` — giving 100% single-packet self-healing on UDP loss and zero-copy server fan-out.
- **Auto-selected `IndexList` vs `Bitmask`:** The encoder automatically picks whichever representation is strictly smaller per packet (`IndexList` wins for small/widely-spaced deltas like 6 bones across `0..596`, while `Bitmask` fits up to **186 bones** in `0..186` or **160+ bones** even across raw Lucia `0..596` indices inside `1200 B`).
- **Optional clothing-part rotations (`trim_clothing_to_budget`):** Senders include clothing sub-skeleton rotations only while they fit within `MAX_PACKET_SIZE = 1200 B`; any omitted or trimmed clothing parts fall back cleanly to the receiver's rigid-follow against their `part0` attach bone.

**Packet Size Breakdown (48-bit smallest-three, incl. 18 B Header + 35 B fixed pose header = 53 B):**

| Pose State | `part0` Bones | Encoding | Optional Clothing | Total UDP Datagram |
|---|---:|---|---:|---:|
| Idle sparse delta (6 bones across `0..596`) | 6 | `IndexList` | 0 | **103 B** |
| Cross-model `POSE_PALETTE_V1` full | 51 | `Bitmask` | 0 | **369 B** |
| Moving sparse delta (~55 active `part0` bones) | 55 | `Bitmask` | 0 | **~410 B** |
| Close-range keyframe (160 `part0` bones in `0..192`) | 160 | `Bitmask` | 0–18 bones | **1,040 – 1,199 B** |
| Close-range max keyframe (186 `part0` bones in `0..186`) | 186 | `Bitmask` | 0 (rigid-follow) | **1,196 B** |

*(All strictly `<= MAX_PACKET_SIZE = 1200 B`. A 30 Hz close-range stream of 2 Hz 160-bone keyframes + 28 Hz 55-bone sparse deltas averages **~13.5–17 kB/s** — roughly half the reference mod's `~31 kB/s` while carrying 150–186 `part0` bones at `< 0.009°` precision.)*

### 5.4 Scaling to 8+ Players (`mp-server` Distance-Tiered Immediate Relay)

`mp-server/src/server.rs` (`Server::on_player_pose`, configured by `Config::pose_tiers: PoseRelayTiers`) relays `PlayerPose` immediately (unreliable, latest-wins via `Client::last_pose_seq`, never delayed for `tick()`) only to recipients that negotiated `caps::PED_POSE`, using the positions already tracked from `PlayerState`:

| Distance (`sender` <-> `recipient`) | Server Relay Rate | Clothing Section |
|---|---:|---|
| **0 – 25 m (`Close`)** | **30 Hz** (`0 ms` min interval) | Preserved as sent |
| **25 – 60 m (`Mid`)** | **15 Hz** (`60 ms` min interval, 400 ms keyframe bypass cooldown) | Stripped (receiver rigid-follow) |
| **60 – 120 m (`Far`)** | **10 Hz** (`90 ms` min interval, 400 ms keyframe bypass cooldown) | Stripped (receiver rigid-follow) |
| **> 120 m (`Culled`)** | **0 Hz** (not sent) | Receiver uses `PlayerState` task fallback |

**Measured 8-Player Budget (`server::tests::player_pose_8_player_byte_budget`):**
With 8 players streaming 160-bone keyframes (2 Hz) + 55-bone sparse deltas (28 Hz) at 30 Hz across a realistic street spread (`0, 8, 16, 22, 45, 55, 65, 105 m`), single-player TX is **~13.6 kB/s** (`<= 18 kB/s`), peak client RX is **< 80 kB/s**, and total server egress stays **< 550 kB/s** (`< 4.5 Mbps`, comfortable over home upload / Cloudflare Tunnel).

---

## 6. Vehicles: Enter/Exit & Seated Poses

Coordinates directly with the seat decision table in `mp/src/sync/players/seat.rs` and non-story passenger fixes in `docs/research/mp2/passenger-models.md`:

### 6.1 Entering a Vehicle (`EnteringVehicle`)

1. **Sender side:** While the local player walks to the door, pulls the handle, steps in, and sits down, `current_vehicle` (`0x0AB760C8`) has not yet settled into full occupancy (and `PED::IS_PED_GETTING_INTO_A_VEHICLE` handler `0x04BF5B70` is true). `PlayerState` remains on foot (`!IN_VEHICLE`, `state_id = EnteringVehicle`) while `PlayerPose` continues streaming at 30 Hz.
2. **Receiver side:** Because the copy is still on foot and pose-driven:
   - `M_entity` smoothly follows the sender's interpolated `(pos, heading)` right up to the door and into the seat cavity, while `skin_mtx_*` displays the **exact door-reach, step-in, and sit-down skeleton pose** — **working identically for both story and non-story models without relying on `TASK_ENTER_VEHICLE`!**
   - **Collision guard:** Whenever `target.state_id == EnteringVehicle` (or `ExitingVehicle`), suppress copy-vs-vehicle collision (`set_entity_collision` `0x020833E0` or `ENTITY::SET_ENTITY_NO_COLLISION_ENTITY` handler `0x03C14850`) so the car chassis/door physics box does not shove the copy backward mid-entry.
   - **Door hinge visual polish (Phase 4 optional):** Pose sync moves the ped's arm, not the car's door entity. Syncing door open/shut flags from the vehicle owner using already-verified `veh_door_open` (`0x04A9DB30`) / `veh_door_shut` (`0x04A9DE80`) (`config/rvas.json:589-590`) makes the car door swing in lockstep with the ped's hand.

### 6.2 Seated Inside a Vehicle (`InVehicle`)

1. Once `decide_vehicle_seat` (`mp/src/sync/players/seat.rs:108`) transitions to `WarpIntoSeat` / `KeepInSeat`, `warp_ped_into_vehicle_seat` (`set_ped_into_vehicle_direct` `0x04C03280`) attaches the copy ped rigidly to the vehicle's seat — **do NOT override `M_entity` while seated** (the engine locks the ped to the car at 200+ mph with zero lag!).
2. **Seated Upper-Body Pose Streaming (15 Hz, `pose_flags::SEATED`):**
   - Continue streaming `PlayerPose` at ~15 Hz while seated. Because legs barely move in a seat, sparse `bone_mask` automatically compresses to ~12–16 upper-body/arm/neck/head bones (`~1.8 kB/s`), reproducing **steering-wheel turns, gear shifting, glancing left/right, ducking under gunfire, and leaning out the window to shoot**!
   - When `remote.hidden_for_vehicle == true` (`HideNearPosition` waiting for the car copy to spawn), skip registering the copy in the `skin_mtx_*` override table.
   - **[UNVERIFIED — Check V1]:** Confirm in Phase 1/4 that seated `obj_base` transforms are in seat-relative `CEntity` space (matching driver and passenger seats across same-model vehicles) and that `skin_mtx_*` hooks fire identically while a ped is seated inside a vehicle. If seated pelvis origin differs slightly between copy and local ped, apply **upper-body-only (`SKEL_Spine0` and above)** while seated so the hips stay locked to the seat cushion!

### 6.3 Exiting a Vehicle (`ExitingVehicle`)

- When the sender triggers exit (or bails out at speed), `PlayerState` flips `IN_VEHICLE -> ON_FOOT` (and/or `state_id = ExitingVehicle`).
- On `ExitingVehicle`, bypass `SEAT_EXIT_GRACE` (`400 ms`, `seat.rs:64`), call `detach_ped_from_vehicle` (`0x0078D0C0`), disable copy-vs-vehicle collision for `1.2 s`, and immediately resume kinematic root + 30 Hz `PlayerPose` — seamlessly reproducing both calm step-outs and high-speed dive-and-tumble bail-out ragdolls!

---

## 7. Fallback Strategy (Old Clients, Stale Poses, Non-Humanoids)

Pose Sync is **strictly additive** and never removes today's task-based locomotion path (`apply_copy_movement` + `apply_discrete_state`):

```text
                ┌───────────────────────────────────────────────────────┐
                │                    PoseMode::TaskOnly                 │
                │  (Old client / !caps::PED_POSE / animal / no RVAs)    │
                │  Runs existing apply_copy_movement + discrete state.  │
                └──────────────┬─────────────────────────────▲──────────┘
                               │ valid PlayerPose rx         │ blend_weight == 0
                               │ & humanoid (>=12 bones)     │ (after 150 ms out)
                               ▼                             │
                ┌──────────────────────────┐    ┌───────────────────────┐
                │  PoseMode::PoseDriven    │───▶│  PoseMode::BlendingOut│
                │  blend: 0.0 -> 1.0 (150ms│    │  pose_age > 250 ms    │
                │  Kinematic root + skin_  │◀───│  blend: 1.0 -> 0.0    │
                │  mtx overwrite.          │    │  Re-enables walker.   │
                └──────────────────────────┘    └───────────────────────┘
                       fresh pose arrives before fade completes
```

- **Smooth Cross-Fade (Zero Visual Pop):** Inside the `skin_mtx_*` save -> overwrite -> upload -> restore sandwich, when `blend_weight < 1.0`, each bone NLERPs between the copy's live native task pose (`orig_obj`) and the streamed target pose by `blend_weight` (`150 ms` ramp on entry and on `> 250 ms` stale timeout). Because `place_ped_kinematic_root` uses `bWarp = 0, clear_tasks = 0`, the copy's own task animation stays running underneath as the fallback layer, and physics/walker handback immediately re-enables during `BlendingOut`.
- **Mixed Sessions:** Because `mp-server` tracks `Client::caps` per connection (`mp-server/src/server.rs:56`), an old 1.0.1 client and new 1.0.2+ clients can share the same lobby: updated clients get 1:1 pose sync with each other while automatically rendering the old client via `TaskOnly`, and the server never sends `PacketType::PlayerPose` to the old client.
- **RVA / Hook Failure Resilience:** If any required RVA (`get_ped_expr_slot`, `get_ped_anim_owner`, `skel_bone_id_to_idx`, or all 4 `skin_mtx_*` hooks) is missing or fails to patch, MP logs a single info/warn line (using `MissingRvaLogOnce`), omits `caps::PED_POSE` from `Hello::caps`, and runs `TaskOnly` cleanly.
- **User Opt-Out & Lazy Zero-Cost Hooks:** Exposed as `[sync] pose_sync = true` (on by default in MP) in `mp.ini` (`mp/src/config.rs`). `skin_mtx_*` hooks are installed lazily only when the first pose-driven remote copy (or debug mirror/probe flag) becomes active; with `pose_sync = false` and no active copies, zero hooks are installed and zero per-frame work runs.

---

## 8. Risks & Mitigations

| # | Risk | Severity | Concrete Mitigation |
|---|---|---|---|
| **R1** | **`skin_mtx_*` hook collision with GotTwoApples Menu (`bin\dxgi.dll`)** — both DLLs target the exact 9 callsites (`config/rvas.json:380-392`), and `GotTwoApplesMP.dll` loads ~20 s earlier (`s1-loading-hookhub.md` §1.3). | **High** | Add shared `skin_mtx_*` chaining in `gottwoapples-hookhub` (ABI v1.2, process-owned stubs + per-slot `in_flight` refcount) OR update both DLLs to chain foreign `E8` targets. Test **both** standalone and co-loaded with Body Sculptor active! |
| **R2** | **Multi-threaded worker crashes / stack overflow / lock contention inside `skin_mtx_*`** — Hooks 2–4 run concurrently on RAGE render/skinning worker threads with small stacks. | **High** | Zero heap allocs, zero panics (`catch_unwind` not needed if all logic is bounds-checked slice loops), zero global spinlock across different copies: pre-compute FK on `MainTick` into per-copy lock-free triple buffers, use per-copy `skel_spin` + pre-allocated inline `SaveBuf` only for same-`skel` concurrency. |
| **R3** | **Dangling `crSkeleton*` / `buf` during copy despawn, model swap, or `PedLooks` outfit apply** — engine frees or reallocates `skel`/`buf` while a worker thread is skinning. | **High** | Unregister the copy from the `skin_mtx_*` override table (`active = 0`, wait for `in_flight == 0`) **before** calling `despawn_player_copy`, `apply_ped_outfit`, or `ModelSwapAction::SwapNow`. Re-validate `(skel, buf, n_bones, n_slots)` every frame on `MainTick` via `veh_read`. |
| **R4** | **Held weapon / prop floating off `PH_R_Hand`** — Option A restores `obj_base` right after `skin_mtx_*`; weapon attachment may sample `PH_R_Hand` earlier in the frame. | **Medium** | Explicitly verify in Phase 1 (Check W1). If weapon lags behind posed hand, update weapon entity `Mat34V` from `M_entity * M_obj_posed(PH_R_Hand)` via `GET_CURRENT_PED_WEAPON_ENTITY_INDEX` (`0x0213CE40`) or keep aim task active while `pflag::AIMING`. |
| **R5** | **TAA / DLSS motion-vector ghosting** — if renderer computes per-bone velocity from `buf` Region A instead of previous-frame `grmMatrixSet`. | **Medium** | Check visually while sprinting/jumping in Phase 1 (Check W3) and inspect `buf` Region A in Phase 0 (Check R2). If Region A stores prev-frame object transforms, save/overwrite/restore both current and previous frames consistently. |
| **R6** | **`CPortalTracker` 64-slot ring overflow** from per-frame kinematic root updates. | **Medium** | Never pass `bWarp = 1` during kinematic tracking; always use `ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` (`0x01B74350`, proven `bWarp = 0, bClearTasks = 0` for `dist <= 20 m` in `loco2/NOTES.md`) or `CEntity::SetMatrix(..., bWarp = false)`. |
| **R7** | **Cross-model bone-axis mismatch (story vs. NPC) or animal distortion.** | **Medium** | Verify rest-pose axes in Check R6 (switch to bind-delta encoding `conj(q_bind_local) * q_local` if axes differ — 0 wire overhead). Gate on `mapped_core_bones >= 12` so animals fall back to `TaskOnly`. |
| **R8** | **Packet-loss pose glitches or 8+ player bandwidth saturation on Cloudflare Tunnel.** | **Low–Med** | Use stateless sparse-bone absolute masks (self-healing on 1 packet) + 2 Hz keyframes + distance-tiered relay (`30/15/10/0 Hz` at `25/60/120 m`). |
| **R9** | **Double-load / unload safety** if DLL unloads while `skin_mtx_*` hooks are installed. | **Medium** | Follow HookHub's process-owned `VirtualAlloc` dispatcher pattern (`crates/gottwoapples-hookhub/src/callsite.rs`) so unregistering waits for `in_flight == 0` without unmapping active trampoline code. |

---

## 9. Live In-Game Verification Checklist (Phase 0 Diagnostic Logging)

Before writing any networking code, run a single read-only diagnostic build (or temporary debug command in `mp`) and log the following checks to `GotTwoApplesMP.log`:

| Check ID | Question Answered | Exact Data to Log in Game | Expected / Pass Criterion |
|---|---|---|---|
| **Check R1** | Does `resolve_ped_skeleton_ptr` work on copy peds? | Log `(ped, ent_id, slot_tbl, anim_owner, skel_wrap, skel)` for local player + 1 spawned Jason copy + 1 spawned non-story NPC copy. | Non-null, valid user-space `skel` on all 3 peds. |
| **Check R2** | What is in `buf` Region A (`buf + 0x00 .. (n_slots + 1) * 0x30`)? | On local player while walking, dump first 4 slots (`slot 0..3`) of Region A vs. Region B (`obj_base`): `(quat, pos, scale)` across 2 consecutive frames `N-1`, `N`. | Identify whether Region A is **local-space TRS** (matches `conj(q_parent)*q_child`) or **prev-frame object-space TRS** (matches frame `N-1` `obj_base`). |
| **Check R3** | Exact bone counts & canonical tag coverage across models | On Jason (`0xfbf1dae41545b75d`), Lucia (`0x6b13b6b43f959856`), 2 non-story human NPCs, and 1 animal: log `(part0_bones, total_bones, n_slots)` and test `skel_bone_id_to_idx` (`0x000746E0`) for all ~55 candidate bone names (`SKEL_ROOT`, `SKEL_Pelvis`, `SKEL_Spine_Root`, `SKEL_Spine0..6`, `SKEL_Neck0..2`, `SKEL_Head`, `SKEL_{L,R}_{Clavicle,UpperArm,Forearm,Hand,Thigh,Calf,Foot,Toe0}`, `PH_{L,R}_Hand`, `SKEL_{L,R}_Finger{0..4}{0..2}`). | Pin final `POSE_PALETTE_V1` bone name list with 100% verified `1.0.2.1` hit rates across story & non-story humans. |
| **Check R4** | Timing of `obj_base` read (`MainTick` vs. `skin_mtx_ped_callsite`) | Compare `obj_base[SKEL_Pelvis]` & `obj_base[SKEL_L_Foot]` read inside `MainTick` (`0x00B0C9BD`) vs. `skin_mtx_ped_callsite` (`0x035AC160`) across 60 frames while sprinting/jumping. | Confirm zero tearing; measure whether `MainTick` lags `skin_mtx_ped` by 0 or 1 frame. |
| **Check R5** | Does `CEntity` tilt during ragdoll, swim, or skydive? | Log `CEntity` `up` vector (`+0x60`) and `SKEL_Pelvis` `(quat, pos)` while standing, ragdolling (`GIVE_PED_NM_MESSAGE`), climbing a van, and swimming. | Confirm whether `up.z` stays `1.0` or tilts (validates root-tilt folding formula in §3.2). |
| **Check R6** | Do story & non-story skeletons share rest-pose bone axes? | Compare `q_bind_local[k]` derived from `invBindPose` (`part0+0x30`) on Jason vs. Lucia vs. non-story NPC for all 30 Tier-1 bones. | If max angular diff `< 2°`, raw `q_local` works directly; if `> 2°`, enable bind-delta retargeting (`conj(q_bind_local) * q_local`). |
| **Check W1** | Held weapon alignment under `skin_mtx_*` restore | In Phase 1 mirror mode, equip pistol + rifle and aim/fire/sprint/climb; observe whether copy's gun stays glued to `PH_R_Hand`. | If gun floats, enable weapon-entity `SetMatrix` sync from `M_entity * M_obj_posed(PH_R_Hand)`. |
| **Check W2** | Shadow-pass & LOD skinning parity | In Phase 1 mirror mode, check copy's ground shadow in bright sunlight and step back 30–60 m (LOD transition). | Shadow and distant LOD match posed silhouette with zero T-pose/idle pop. |
| **Check W3** | TAA / DLSS ghosting check | Sprint and jump in Phase 1 mirror mode with TAA/DLSS/FSR on. | Clean silhouette with no severe motion-vector smearing. |
| **Check W4** | `skin_mtx_*` hit breakdown on copy ped | Log per-hook hit counters (`ped`, `base`, `lod`, `mp_3x4`, `mp_dq`) on the spawned test copy ped over 5 s. | Confirms which of the 4 hook groups fire for NPC/copy peds (and whether `0x0355B170` fires for every pass or workers hit `0x0534D620` directly). |
| **Check V1** | Seated vehicle skeleton space | Sit in driver & passenger seats of a car in Phase 1 mirror mode (with copy seated in an identical car or passenger seat) and log `obj_base[SKEL_Pelvis]` + `skin_mtx_*` hits. | Confirms seated poses align cleanly in seat space (and determines full-body vs. upper-body-only while seated). |

---

## 10. Phased Implementation Plan

Every phase produces a self-contained, testable milestone without breaking existing MP v3 sessions:

### Phase 0: Read-Only Skeleton Diagnostic Probe — **VERIFIED IN-GAME (Session 15:48:53)**
- **Implemented:**
  - `crates/gottwoapples-game/src/ped/skeleton.rs`: resolves `CPed* -> crSkeleton*` (`ResolvedSkeletonChain`), reads validated `SkeletonHeader` (`buf`, `part0`, `part0_bones`, `total_bones`, `n_slots`, `obj_base`, `map_base`, `invBindPose`, `parents`), resolves bone tags via `skel_bone_id_to_idx` (`0x000746E0`, lowercase JOAAT), probes all 68 candidate names (`PROBE_CANDIDATE_BONES`), classifies Region A (`classify_region_a`), compares rest-pose bind axes (`compare_bind_axes`), and collects full-skeleton (`0..total_bones`, all parts) dumps (`collect_full_skeleton_dump`). Zero `config/rvas.json` edits.
  - `mp/src/pose/probe.rs` + `mp/src/pose/dump.rs`: logs Checks **R1–R6** & **W4** (`[POSE-PROBE]`) to `GotTwoApplesMP.log` via `[debug] skeleton_probe_key` (default `Home` / `0x24`, off LarpCity's `F5/F7/F8/F9/F10`) and dumps the local player's full skeleton (all parts: tags, parent indices, `part_index`, `attach_bone`, Region A, Region B, `invBindPose`, model hash) to compact JSON `< 2 MB` at `mods\GotTwoApplesMP\skeleton_dump_<model>_<n>.json` via `[debug] skeleton_dump_key` (default `Insert` / `0x2D`), behind debug flags (default `false`).
- **Live results (session 15:48:53):**
  - **R1 PASS:** `resolve_ped_skeleton_ptr` resolves both local player and spawned copy peds.
  - **R2 VERIFIED:** Region A = `local-space TRS` (`vs_local = 0.00 deg`); Hamilton xyzw FK (`obj[c].q = obj[p].q * local[c].q`, `obj[c].p = obj[p].p + rotate(obj[p].q, local[c].p)`) reproduces Region B exactly (locked in unit test fixture).
  - **R3 PARTIAL PASS:** Lucia (`0x6B13B6B43F959856`): `part0=596`, `total=884/812`, `palette_core=30/30`, `extra=21/21`, `candidates=66/68` (`IK_Root`/`IK_Head` absent). Secondary ped (`0xB7B4FC806678D5D2`): `part0=560`, `30/30` core, `21/21` extra.
  - **R4 / W4 VERIFIED:** `skin_mtx_ped` never fires (`ped=0, local_ped=0`); skinning hits arrive via `base` and `mp_3x4` (+ occasional `lod`). Local capture reads `obj_base` directly on `MainTick`.
  - **R6 VERIFIED:** `0xB7B4FC806678D5D2` vs Lucia `invBindPose` rest axes differ up to `10.11°` (`SKEL_L_Clavicle`, `SKEL_Head=7.6°`, `SKEL_Spine0..6=2.2..5.2°`).

### Phase 1: Local "Mirror-Bones" Prototype — No Networking — **CLOTHING & CROSS-MODEL RETARGET IMPLEMENTED**
- **Implemented & offline-verified against real Jason & Lucia dumps:**
  1. **Full-skeleton same-model path + LIVE-relative MetaPed clothing reattach (`pose.rs`, `skeleton.rs`, `hooks.rs`, `mirror.rs`):** Captures `part0` local rotations and drives every MetaPed clothing bone (`part0_bones..total_bones`) by **LIVE-relative reattach** by default: `rel = inv(copy_orig_obj[parent]) * copy_orig_obj[bone]` from the copy's own pre-override pose, re-applied under the overridden parent (`new_obj[bone] = new_obj[parent] * rel`). Live Beta 12 testing (`7d24cd2`, Jason mirror) proved that copying source clothing local TRS (`LocalTrsCopy`) misposes shirts/shorts when source and copy MetaPed part orders, slot aliasing, or collapsed parents differ; `build_clothing_bone_map` therefore defaults every clothing bone to LIVE-relative reattach and only enables `LocalTrsCopy` when both tag slices are provided AND the entire parent tag chain up to the `part0` attach bone is verified identical. The networked receiver follows the exact same rule, keeping wire clothing rotations optional.
  2. **Cross-model `RestNormalized` default (`pose.rs`, `hooks.rs`, `mirror.rs`, `tests/pose_retarget.rs`):** Replaced `DirectLocal` with rest-relative `RestNormalized` as the default (fixing `SKEL_ROOT` / `SKEL_Pelvis` / `SKEL_Spine_Root` sibling alignment, `SKEL_Spine6` -> clavicle topology, identity deltas on extra intermediate destination bones, leg-height pelvis scaling, and rigid clothing attach). Legacy `DirectLocal` remains opt-in via `[debug] pose_direct_local = true` (default `false`).
  3. **Full-skeleton dump & debug key defaults off LarpCity F5/F7–F10 (`dump.rs`, `skeleton.rs`, `config.rs`):**
     - `skeleton_probe_key = Home (0x24)`
     - `mirror_model_key = Delete (0x2E)`
     - `skeleton_dump_key = Insert (0x2D)` — writes schema v2 compact JSON (`< 2 MB`) covering ALL parts (`0..total_bones`, per-bone `part_index`, `attach_bone`, tag, parent, Region A, Region B, `invBindPose`, bind quat/pos, and `model_hash`) to `mods\GotTwoApplesMP\skeleton_dump_<model>_<n>.json` on a background thread.
  4. **Zero-thrash skeleton cache + spawn bone-group logging (`skeleton.rs`, `hooks.rs`, `mirror.rs`):** Keyed skeleton caches on `(skel, part0_bones, model_hash)`, refreshing both `parents_sub` and `inv_bind_sub` on `ClothingUpdated`, and logging on spawn / clothing change the exact path per bone group (`part0_path`, `clothing_path`) and unmapped bone counts (`unmapped_part0`, `unmapped_clothing`).
  5. **Mirror outfit sync & valid spawn guard (`mirror.rs`):** Mirrors player MetaPed looks via `ped/looks.rs` (mode 1 additive), defers spawn past `[0, 0, 1]` loading placeholder, and unregisters from `skin_mtx_*` before any MetaPed mutation or model switch (`Delete`).
  - **Default-off zero-cost guarantee:** when `[debug]` flags are off (default: `skeleton_probe = false`, `mirror_ped = false`, `pose_direct_local = false`), `PoseDebugRuntime::try_start` is never invoked, installing **zero** `skin_mtx_*` hooks and **zero** extra `MainTick` callbacks.
- **In-game test checklist (for person):**
  1. Set `[debug] skeleton_probe = true` and `[debug] mirror_ped = true` in `mp.ini` (plus `profile = true` in `[mp]` for `profile.log`).
  2. Wear full clothes (shirt, jacket, pants, shoes) as Jason and as Lucia; walk, sprint, crouch, jump, climb, ragdoll — verify 1:1 zero-flicker body **and** clothing sync on same-model mirror.
  3. Press `Insert` (`0x2D`) to capture full-skeleton (all parts, `< 2 MB`) `skeleton_dump_<model>_<n>.json` files; press `Home` (`0x24`) to re-run Phase 0 checks.
  4. Equip weapons and aim/shoot (Check **W1**), check sunlight shadows & LODs (Check **W2**), check TAA/DLSS ghosting (Check **W3**).
  5. Press `Delete` (`0x2E`) (or set `mirror_model = lucia` / `jason` / `<hash>`) to swap the mirror copy to another model — verify clean `RestNormalized` cross-model retargeting (no folded legs/chest, knees bending properly, clothing following rigidly) and check the spawn log line (`part0_path=... clothing_path=... unmapped_part0=... unmapped_clothing=...`).
  6. Check `profile.log` (`pose_mirror` line: target avg `< 0.3 ms`, max `< 2 ms`) and `GotTwoApplesMP.log` (verify zero skeleton-cache thrashing spam).

### Phase 2: Wire Protocol v3 (`caps::PED_POSE`), `mp-server` Relay & `mp/src/net/` Queues — **IMPLEMENTED & VERIFIED HEADLESSLY**
- **Implemented:**
  - `crates/gottwoapples-mp-proto/src/{lib.rs,pose.rs,tests.rs}`: added `caps::PED_POSE = 1 << 8` (in `caps::ALL_V3`), `PacketType::PlayerPose = 19`, `Payload::PlayerPose(PlayerPoseMsg)`, `RootPoseData`, `BoneRotation`, `ClothingPartPose`, and `pose_flag`. Supports sender-chosen sparse `part0` bone sets (up to `MAX_BONES_PER_PACKET = 186` bones at 48-bit smallest-three `< 0.009°` precision, auto-switching between compact `IndexList` and `Bitmask` encodings within `MAX_PACKET_SIZE = 1200 B`), periodic keyframes + stateless sparse deltas (`build_delta_bones` / `apply_onto_bones`), cross-model `POSE_BONE_SET_PALETTE_V1` fallback, and optional clothing-part rotations (`trim_clothing_to_budget`). Verified with encode/decode round-trip, `< 0.05°` (`< 0.01°` actual) precision, budget, malformed-wire, and 5,000+ randomized fuzz tests.
  - `mp-server/src/{config.rs,lib.rs,server.rs}` & `mp-server/tests/integration.rs`: added `PoseRelayTier` / `PoseRelayTiers` (`30 / 15 / 10 / 0 Hz` at `25 / 60 / 120 m`) and immediate unreliable latest-wins `Server::on_player_pose` relay gated strictly on `caps::PED_POSE` (old clients never receive packet type 19), preserving clothing at `<= 25 m` and stripping it beyond `25 m`. Verified with unit and UDP integration tests covering relay, latest-wins, cap isolation, distance tiers, and an 8-player byte budget.
  - `mp/src/net/mod.rs`: added `OutboundState::PlayerPose`, `InboundMsg::PlayerPose`, `OutboundSender::send_player_pose` on the existing bounded drop-oldest `BoundedRingQueue`s (zero socket work on the game thread), off-thread `caps::PED_POSE` suppression against older servers, and atomic profiler counters (`poses_in`, `poses_out`, `pose_bytes_in`, `pose_bytes_out`) on `NetQueues` / `NetStatsSnapshot`.
- **Verified:** `cargo +stable-x86_64-pc-windows-msvc test --release --workspace -- --test-threads=1` and release builds of `gottwoapples-mp` and `gottwoapples-mp-server`.

### Phase 3: Networked On-Foot Pose Sync, `PoseTrack` Interpolation & Fallback — **IMPLEMENTED & VERIFIED HEADLESSLY**
- **Implemented:**
  1. **Sender (`mp/src/sync/players/pose.rs`, `crates/gottwoapples-game/src/ped/{pose.rs,skeleton.rs}`, `mp/src/sync/players.rs`, `mp/src/config.rs`, `mp/src/runtime.rs`):**
     - **On by default in MP** via `[sync] pose_sync = true` in `mp.ini` (live toggleable via `live_pose_sync()`; gates `caps::PED_POSE` negotiation on `StartHosting` / `Join`).
     - Deterministic ancestor-closed sparse `part0` bone set (`Part0BoneSet`, capped at `MAX_NETWORK_PART0_BONES = 168` for `<= 1200 B` MTU safety on skeletons up to 1,024 bones: Priority 1 = all mapped `POSE_PALETTE_V1` + ancestors, Priority 2 = non-leaf non-head body/limb/twist bones, Priority 3 = remaining shallow body bones; FNV-1a `bone_set_id >= 2`).
     - Selective reader `read_selected_object_transforms` reads only the `<= 168` selected `part0` bones (~5x faster than full-skeleton capture).
     - `PoseSender` transmits at **30 Hz while moving/animating** and **~10 Hz when idle**, emitting a full `KEYFRAME` every `POSE_KEYFRAME_INTERVAL` (15 frames / 0.5 s at 30 Hz) and stateless sparse `DELTA` packets (`>= 0.5°` bone change) in between via the non-blocking `OutboundSender::send_player_pose` queue (zero game-thread socket work). Automatically pauses and resets baseline while in/entering/exiting a vehicle or dead.
  2. **Receiver (`mp/src/sync/players/pose.rs`, `mp/src/sync/players.rs`, `mp/src/pose/{mod.rs,hooks.rs}`):**
     - Per-player `PoseTrack` (16-frame ring buffer, `pose_seq` ordering, delta assembly onto keyframe baseline) anchored to `PlayerTrack::timestamp_anchor()` and sampled on the **exact same `t_play = sampled.at_ms` clock** as position interpolation, performing hemisphere-aligned NLERP between bracketing poses and bounded newest-hold (never rotational extrapolation).
     - Exact same-model path (`decode_same_model_into` -> `publish_exact_local_pose`, with **LIVE-relative clothing reattach** across all `crSkeleton*` aliases via `PedSkeletonSet`) and automatic cross-model `RestNormalized` fallback (`decode_cross_model` -> `reconstruct_canonical_rotations` -> `publish_copy_pose`) when models differ.
     - `PoseModeController`: `TaskOnly <-> PoseDriven <-> BlendingOut` with **150 ms cross-fade** and **250 ms stale timeout**, falling back immediately to `TaskOnly` whenever a peer is in / entering / exiting a vehicle (Phase 4 scope), dead, or `pose_sync = false`.
     - **Root & capsule agreement:** During `PoseDriven`, `place_ped_kinematic_root` (`0x01B74350`, `clear_tasks = 0, bWarp = 0`) places the copy's capsule on `t_play` (smoothly lerped during entry cross-fade) with `phys_freeze_entity` + `set_ped_can_ragdoll(false)` and close/climb/ragdoll collision guard while `pelvis_delta_m` drives vertical hip offset inside the skeleton and the copy's own task animation stays alive underneath; `apply_discrete_state` suppresses only `sync_jump`/`sync_ragdoll` while pose-driven. On `BlendingOut`/`TaskOnly`, physics/ragdoll/collision restore immediately and `apply_copy_movement` resumes seamlessly as bones fade `1.0 -> 0.0`.
     - **Safe unregister barriers:** Unregisters the copy's network slot (`PoseHookEngine::release_network_slot`, blocking until `in_flight == 0`) BEFORE despawn, respawn, `ModelSwapAction::SwapNow`, `step_metaped_item_queue`, `ApplyOutfit`, `RunItemRound`, vehicle seat warp/hide, roster leave, and `on_session_end`.
  3. **Lazy Zero-Cost Hooks (`mp/src/pose/{mod.rs,hooks.rs}`, `mp/src/runtime.rs`):**
     - Process-wide lazy hook manager (`register_pose_hook_context` / `ensure_pose_hook_engine` / `shutdown_shared_pose_hooks`) shares one `PoseHookEngine` (slot `0` reserved for mirror, slots `1..32` dynamically allocated via `alloc_network_slot`/`release_network_slot`) and installs `skin_mtx_*` hooks **only** when the first pose-driven copy appears (or debug mirror/probe flags are enabled). With `pose_sync = false` and no copies, zero hooks are installed and zero cost is incurred.
  4. **Profiler (`mp/src/profiler.rs`, `mp/src/sync/players.rs`):**
     - Emits 5-second `pose_sync(5s): poses_in ..., poses_out ..., copies ..., skin_hits ..., us/frame p50 ... / p95 ... / max ... (n=...)` counters in `profile.log` (omitted when idle).
  5. **Headless Unit & Fixture Verification:**
     - Real Jason & Lucia dump fixture tests (`crates/gottwoapples-game/tests/pose_retarget.rs`, `mp/src/sync/players/pose.rs`) verifying `Part0BoneSet` encode -> 48-bit wire round-trip -> `PoseTrack` NLERP -> `apply_exact_local_pose_pure` (`< 0.15°` core rotation error, `< 2 cm` position error on mid-jump) and reordered-part LIVE-relative clothing attachment.
     - `PoseTrack` NLERP & delta assembly, `PoseModeController` 150 ms cross-fade / 250 ms stale timeout, `PoseSender` 30 Hz moving / 10 Hz idle & 15-frame keyframe cadence, `PlayerSyncModule` pose RX / vehicle fallback / stale timeout / zero-hook checks, `MpConfig` `[sync] pose_sync`, and `MpProfiler` `pose_sync(5s)` log formatting.
- **In-game test checklist (next):**
  1. 2-player LAN & WAN co-op: walking, sprinting, jumping, climbing vans, ragdolling, weapon aim/fire, swapping models/outfits mid-session — verify clothes stay properly attached on torso/legs (LIVE-relative reattach) and capsule/pelvis agree with zero floating or sinking on jumps.
  2. Mixed-version test: 1 old client (no `caps::PED_POSE`) + 2 new clients on updated server — verify zero disconnects/errors and automatic `TaskOnly` fallback for the old client.
  3. Vehicle transition test: enter and exit vehicles — verify clean immediate fallback to `TaskOnly` while entering/in/exiting vehicles and smooth resume on foot.
  4. Packet-loss / disconnect stress test: throttle/drop packets and verify smooth 150 ms cross-fade to `TaskOnly` after 250 ms stale timeout and back with zero T-pose/freeze.
  5. Verify Gate 2 performance target (`s5-perf.md`): total MP `MainTick` median **`< 1.0 ms/frame`** with `pose_sync(5s)` logged in `profile.log` and zero hitches `> 50 ms`.

### Phase 3.1: Teleport / Snap Pose Reset & Cloth-Safe Warp (Beta 13 Fix) — **IMPLEMENTED & VERIFIED HEADLESSLY**
- **Root cause (Beta 13 + `/tp` chat commands & waypoint teleports):**
  1. `PoseTrack::reset_on_snap()` previously trimmed history to 1 sample instead of clearing it, leaving pre-teleport bone state (`hist`, `assembled_bones`, `last_rx_at`) active and allowing `PoseDriven` (`blend_weight = 1.0`) to interpolate or apply partial deltas across the jump.
  2. Incoming `PlayerState` teleports (`PushOutcome::Jumped`) did not drop `PoseMode` or block late pre-jump `PlayerPose` packets.
  3. Teleports `<= 20 m` used `ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET` (`0x01B74350`, `bWarp = 0`), skipping RAGE's cloth/IK/physics teleport reset, while `> 20 m` warps called `CPed::TeleportInner` (`0x01CAAD90`) while the copy was still physics-frozen and actively overwritten by `PoseHookEngine` skinning workers.
  4. On the sender side, local teleports did not reset `PoseSender`'s delta baseline, so the first post-teleport packet could be a delta against the pre-teleport skeleton or capture a transient warp frame.
  5. Live-relative clothing reattach (`rel = inv(copy_orig_obj[parent]) * copy_orig_obj[bone]`) preserved any stretched world-space cloth offset (`> 1.5 m`) instead of clamping back to bind pose.
- **Implemented fix:**
  - **Receiver snap/teleport reset (`mp/src/sync/players.rs`, `mp/src/sync/players/pose.rs`, `mp/src/pose/{mod.rs,hooks.rs}`):**
    - On any `PlayerState` teleport (`PushOutcome::Jumped`, with on-foot jump floor aligned to `correction_threshold_m`) OR live copy snap (`err_m > correction_threshold_m` or `Stuck` snap): immediately drop `PoseMode` to `TaskOnly` (`blend_weight = 0.0`, no `BlendingOut`), clear `PoseTrack` (`hist`, `assembled_bones`, `last_rx_at`), arm `awaiting_keyframe` + timestamp `snap_barrier` so pre-jump poses and post-jump non-keyframe deltas are rejected, and clear all cached skeleton/clothing state (`cache`, `skel_set`, `decoded_local_pose_scratch`, triple-buffered `PoseHookEngine` slot frames).
    - Execute the shared `execute_copy_snap_warp` path in strict order: (1) unregister/release the `PoseHookEngine` slot (`in_flight == 0` + clear all 3 cached frames), (2) unfreeze physics & restore ragdoll/collision (`CopyPhysicsOverride::restore`), (3) warp via `teleport_entity` (`CPed::TeleportInner` `0x01CAAD90`, `bWarp = 1, bFlag6 = 1, bResetCamPortal = 1`) regardless of distance so world-space cloth simulation, IK, and physics restart at the destination, (4) apply post-warp velocity.
    - Hold `TaskOnly` on the snap tick itself and re-enter `PoseDriven` only once fresh post-jump `KEYFRAME` samples arrive, using the normal 150 ms cross-fade ramp (`POSE_CROSSFADE_MS`).
    - Emit a structured log line (`[players] snap reset copy ... reason=... err=... thresh=... actions=[...]`) naming every action taken.
  - **Clothing reattach safety guard (`crates/gottwoapples-game/src/ped/pose.rs`, `mp/src/pose/hooks.rs`):**
    - Added `live_clothing_rel_or_bind` (`MAX_LIVE_CLOTH_BONE_OFFSET_M = 1.5 m`): preserves normal draped clothing offsets (`<= 1.5 m`) verbatim, but falls back to `(q_bind_local, v_bind_local)` if a clothing bone's live offset is non-finite or stretched past `1.5 m`.
  - **Sender side (`mp/src/sync/players.rs`, `mp/src/sync/players/track.rs`):**
    - Detects local teleports (`is_local_teleport_jump` past `correction_threshold_m`), bypasses `SendCadence` immediately so peers receive the teleport `PlayerState` before post-jump poses, calls `pose_sender.reset_stream_baseline()`, clears cached local skeleton state, skips 1 settle tick so RAGE updates the post-warp skeleton, and transmits a fresh full `KEYFRAME` (never a delta against the pre-teleport pose).
  - **Solo in-game repro (`mp/src/pose/mirror.rs`, `mp/src/config.rs`):**
    - With `[debug] mirror_ped = true`, pressing **`End`** (`[debug] mirror_teleport_key = 0x23`, configurable; off LarpCity's `F5, F7–F10`) toggles the mirror copy between `1.5 m` right and `15 m` ahead through the exact same `execute_copy_snap_warp` + `TaskOnly` + cache/clothing-map reset + 150 ms fade-in path and logs `[POSE-MIRROR] snap reset copy ... actions=[...]`. Local player teleports while `mirror_ped = true` also route through this path.

### Phase 4: Vehicles (Enter/Exit + Seated Poses), Fingers & 8-Player Scale Polish (~2 days)
- **Scope:**
  - Keep Pose Sync active during `EnteringVehicle` / `ExitingVehicle` with temporary copy-vs-vehicle no-collision and immediate exit detach when `ExitingVehicle` fires.
  - Enable 15 Hz seated upper-body pose sync (verified via Check **V1**), leaving `M_entity` owned by `set_ped_into_vehicle_direct`.
  - Enable optional close-range (`<= 25 m`) 32-bit finger tier and (if Check **W1** requires it) held-weapon `PH_R_Hand` matrix alignment + optional vehicle door open/shut sync (`0x04A9DB30` / `0x04A9DE80`).
- **In-game test:**
  1. Enter/exit cars as driver & passenger (both story and non-story models — verifying zero regression against `passenger-models.md`!), steer/duck/aim from inside moving vehicles, bail out at speed.
  2. 8-player stress test (`tides-bots` / multi-client): verify client RX `<= 50 kB/s`, server TX `<= 400 kB/s`, and `MainTick < 1.0 ms/frame`.

---

## Appendix: Complete Reused RVA & Offset Reference (`config/rvas.json` Schema v28)

Every key below **already exists** in `config/rvas.json` (read-only; no schema bump required for Phase 0–3):

| Category | `config/rvas.json` Key | Value (`1.0.2.1`) | Role in Pose Sync |
|---|---|---:|---|
| **Skeleton Read** | `offsets.ped_entity_id` | `0x9C` | `CPed* -> u32 ent_id` |
| **Skeleton Read** | `functions.get_ped_expr_slot` | `0x04D9FA40` | `(u32 ent_id) -> u64 slot_tbl` |
| **Skeleton Read** | `functions.get_ped_anim_owner` | `0x04DB7870` | `(u64 slot_tbl) -> u64 anim_owner` (`+0x80 -> +0x40 -> crSkeleton*`) |
| **Bone Mapping** | `functions.skel_bone_id_to_idx` | `0x000746E0` | `(u64 skel, u32 joaat_lower, *mut i32) -> bool` |
| **Skin Hook 1 (Ped)** | `hooks.skin_mtx_ped_callsite` / `_orig_target` | `0x035AC160` / `0x0355B170` | Per-ped skinning upload (`part0` + MetaPed clothing sub-skeletons) |
| **Skin Hook 2 (Base)** | `hooks.skin_mtx_callsite` / `_orig_target` | `0x04E3334B` / `0x04E333F0` | `grmMatrixSet::Update(SkinJob*)` (`skel = *(u64*)job`) |
| **Skin Hook 3 (LOD)** | `hooks.skin_mtx_lod_callsite_1..2` / `_orig_target` | `0x033819EF`, `0x00446F31` / `0x0534DBA0` | MetaPed remapped LOD matrix upload |
| **Skin Hook 4 (MP/DQ)** | `hooks.skin_mtx_mp_callsite_1..5` / `_orig_target` | `0x039E31E8`, `0x039E3254`, `0x003B1A18`, `0x003B1D47`, `0x0133A798` / `0x0534D620` | MetaPed drawable upload (`3x4` & Dual-Quaternion+Scale) |
| **Root Placement** | `functions.set_entity_coords_heading_no_offset_h` | `0x01B74350` | Kinematic root update (`clear_tasks=0, bWarp=0` for steady-state tracking) |
| **Snap / Cloth Warp** | `functions.ped_teleport_inner` | `0x01CAAD90` | `CPed::TeleportInner` (`bWarp=1, bFlag6=1, bResetCamPortal=1`) used on copy snap/teleport after unfreezing physics so cloth & IK restart cleanly |
| **Root / Physics** | `functions.set_entity_velocity_h` | `0x05DAA7E0` | Zero/match linear velocity while pose-driven |
| **Root / Physics** | `functions.phys_freeze` / `phys_unfreeze` | `0x02FF4790` / `0x02FF4850` | Optional anti-gravity hold during airborne/climb pose frames |
| **Collision / Ragdoll** | `functions.set_entity_collision` | `0x020833E0` | Temporary collision disable during close overlap / vehicle enter-exit |
| **Collision / Ragdoll** | `functions.ped_set_can_ragdoll_direct` | `0x04BE1B40` | Disable local ragdoll physics so streamed ragdoll poses play 1:1 |
| **Tasks / Cleanup** | `functions.clear_ped_tasks` | `0x044F7490` | Clear ambient/locomotion tasks when entering `PoseDriven` |
| **Weapons (Check W1)** | `functions.get_current_ped_weapon_entity_index` | `0x0213CE40` | Resolve copy's held weapon entity for `PH_R_Hand` alignment |
| **Vehicle Doors (Opt.)** | `functions.veh_door_open` / `veh_door_shut` | `0x04A9DB30` / `0x04A9DE80` | Optional Phase 4 vehicle door swing sync during `EnteringVehicle` |
