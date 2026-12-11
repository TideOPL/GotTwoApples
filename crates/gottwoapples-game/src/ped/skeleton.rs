// SPDX-License-Identifier: GPL-3.0-or-later
//! Live `rage::crSkeleton` pointer resolution, header/transform-buffer readers, bone-tag lookup,
//! and Phase 0 diagnostic helpers (Checks R1–R6) for GotTwoApples MP.
//!
//! All RVA lookups resolve through `RvaTable::get(...)` first (every key is already present in
//! `config/rvas.json` schema v28) with verified GTA VI `1.0.2.1` constants as fallback.
//! All memory reads use Tier 2 zero-syscall `veh_read` so invalid/unmapped pointers never crash.

use crate::entity::GameThread;
use crate::mem::{USER_MIN_ADDR, veh_read};
use crate::ped::pose::{
    BoneTransform, CORE_BONE_COUNT, MAX_SKELETON_BONES, PALETTE_LEN, POSE_PALETTE_V1, QUAT_IDENTITY,
    Quat, SkeletonBindModel, Vec3, bind_pos_from_inv, bind_quat_from_inv, joaat_lower_const,
    quat_angle_deg, quat_conj, quat_mul, quat_normalize, vec3_dist,
};
use crate::ped::rvas::resolve_rva;
use crate::rva::RvaTable;

// ---------------------------------------------------------------------------
// Verified GTA VI 1.0.2.1 RVAs & `crSkeleton` Struct Offsets
// (Matches `config/rvas.json` and `GotTwoApples-public/src/hook.rs`)
// ---------------------------------------------------------------------------

pub const RVA_GET_PED_EXPR_SLOT: u64 = 0x04D9_FA40;
pub const RVA_GET_PED_ANIM_OWNER: u64 = 0x04DB_7870;
pub const RVA_SKEL_BONE_ID_TO_IDX: u64 = 0x0007_46E0;
/// `CPed::GetSkeleton()` (`vtable[+0xA8]`, verified on all `CPed` vtables in `game_scarlett_master.exe`).
/// Used by all 4 MetaPed / GPU-cloth skin upload paths (`0x00446940` `LOD_CS_2`, `0x039E3100`
/// `MP_CS_1/2`, `0x03381650` `LOD_CS_1`, `0x01339D40` `MP_CS_5`), which can return a distinct
/// `crSkeleton*` from `anim_owner->+0x80->+0x40` (`0x003B1680`).
pub const RVA_ENTITY_GET_SKELETON: u64 = 0x04E2_58A0;
/// `CEntity::GetFragInst()` (`0x04E258F0`, called by `CPed::GetSkeleton()`).
pub const RVA_ENTITY_GET_FRAG_INST: u64 = 0x04E2_58F0;
/// Direct `CPed` anim-owner getter (`[ped + 0xD8]`, called by `0x003B1680` @ `0x003B1B90`).
pub const RVA_GET_PED_ANIM_DIRECT: u64 = 0x0502_8560;

pub const OFF_PED_ANIM_OWNER_DIRECT: u64 = 0xD8;
pub const OFF_PED_FALLBACK_SKEL_WRAP: u64 = 0xF0;
pub const OFF_FALLBACK_SKEL_PTR: u64 = 0x10;
pub const OFF_FRAG_CACHE_ENTRY: u64 = 0x170;
pub const OFF_FRAG_DEFAULT_SKEL: u64 = 0x1A0;
pub const OFF_CACHE_ENTRY_INST: u64 = 0x100;
pub const OFF_CACHE_ENTRY_ALT_SKEL: u64 = 0x110;
pub const OFF_CACHE_ENTRY_ALT_468: u64 = 0x468;
pub const OFF_CACHE_ENTRY_ALT_4A0: u64 = 0x4A0;

pub const OFF_ANIM_OWNER_SKEL_WRAP: u64 = 0x80;
pub const OFF_SKEL_WRAP_SKEL: u64 = 0x40;

pub const OFF_SKEL_BUF: u64 = 0x00;
pub const OFF_SKEL_PART0: u64 = 0x18;
/// Array of `crSkeletonData*` pointers (`parts[0]` = `OFF_SKEL_PART0`, `parts[k]` = `skel + 0x18 + k*8`).
pub const OFF_SKEL_PARTS_ARRAY: u64 = 0x18;
pub const OFF_PART0_INV_BIND: u64 = 0x30;
pub const OFF_PART0_PARENTS: u64 = 0x40;
pub const OFF_SKEL_PARENTS_SUB: u64 = 0x198;
pub const OFF_SKEL_INV_BIND_SUB: u64 = 0x1A0;
pub const OFF_SKEL_PART0_BONES: u64 = 0x1D0;
pub const OFF_SKEL_TOTAL_BONES: u64 = 0x1D4;
pub const OFF_SKEL_N_SLOTS: u64 = 0x1D8;

/// Byte stride of one TRS transform slot in `buf` (`quat [f32;4]`, `pos [f32;4]`, `scale [f32;4]`).
pub const TRS_STRIDE: usize = 0x30;

/// Full candidate bone name list probed by Phase 0 Check R3 (`docs/research/mp2/anim-sync.md` §9).
pub const PROBE_CANDIDATE_BONES: &[&str] = &[
    // Core torso / head
    "SKEL_ROOT",
    "SKEL_Pelvis",
    "SKEL_Spine_Root",
    "SKEL_Spine0",
    "SKEL_Spine1",
    "SKEL_Spine2",
    "SKEL_Spine3",
    "SKEL_Spine4",
    "SKEL_Spine5",
    "SKEL_Spine6",
    "SKEL_Neck0",
    "SKEL_Neck1",
    "SKEL_Neck2",
    "SKEL_Head",
    // Left arm
    "SKEL_L_Clavicle",
    "SKEL_L_UpperArm",
    "SKEL_L_Forearm",
    "SKEL_L_Hand",
    // Right arm
    "SKEL_R_Clavicle",
    "SKEL_R_UpperArm",
    "SKEL_R_Forearm",
    "SKEL_R_Hand",
    // Left leg
    "SKEL_L_Thigh",
    "SKEL_L_Calf",
    "SKEL_L_Foot",
    "SKEL_L_Toe0",
    // Right leg
    "SKEL_R_Thigh",
    "SKEL_R_Calf",
    "SKEL_R_Foot",
    "SKEL_R_Toe0",
    // Prop anchors
    "PH_L_Hand",
    "PH_R_Hand",
    // Left fingers (0..4, phalanges 0..2)
    "SKEL_L_Finger00",
    "SKEL_L_Finger01",
    "SKEL_L_Finger02",
    "SKEL_L_Finger10",
    "SKEL_L_Finger11",
    "SKEL_L_Finger12",
    "SKEL_L_Finger20",
    "SKEL_L_Finger21",
    "SKEL_L_Finger22",
    "SKEL_L_Finger30",
    "SKEL_L_Finger31",
    "SKEL_L_Finger32",
    "SKEL_L_Finger40",
    "SKEL_L_Finger41",
    "SKEL_L_Finger42",
    // Right fingers (0..4, phalanges 0..2)
    "SKEL_R_Finger00",
    "SKEL_R_Finger01",
    "SKEL_R_Finger02",
    "SKEL_R_Finger10",
    "SKEL_R_Finger11",
    "SKEL_R_Finger12",
    "SKEL_R_Finger20",
    "SKEL_R_Finger21",
    "SKEL_R_Finger22",
    "SKEL_R_Finger30",
    "SKEL_R_Finger31",
    "SKEL_R_Finger32",
    "SKEL_R_Finger40",
    "SKEL_R_Finger41",
    "SKEL_R_Finger42",
    // IK helpers
    "IK_Root",
    "IK_Head",
    "IK_L_Hand",
    "IK_R_Hand",
    "IK_L_Foot",
    "IK_R_Foot",
];

// ---------------------------------------------------------------------------
// Pointer-Chain Resolution (`CPed*` -> `rage::crSkeleton*`)
// ---------------------------------------------------------------------------

/// Full diagnostic trace of the verified `CPed* -> crSkeleton*` pointer chain (Check R1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResolvedSkeletonChain {
    pub ped: u64,
    pub ent_id: u32,
    pub slot_tbl: u64,
    pub anim_owner: u64,
    pub skel_wrap: u64,
    pub skel: u64,
}

impl ResolvedSkeletonChain {
    #[inline]
    pub const fn is_valid(&self) -> bool {
        (self.skel as usize) >= USER_MIN_ADDR
    }
}

/// Resolves `CPed* -> rage::crSkeleton*` on the game thread using the verified ECS accessor chain:
/// `ped+0x9C -> get_ped_expr_slot -> get_ped_anim_owner -> +0x80 -> +0x40`.
///
/// Exact port of `GotTwoApples-public/src/hook.rs:14171-14199`.
pub fn resolve_ped_skeleton_chain(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped: u64,
) -> ResolvedSkeletonChain {
    let mut chain = ResolvedSkeletonChain {
        ped,
        ..ResolvedSkeletonChain::default()
    };
    let r_slot = resolve_rva(rvas, "get_ped_expr_slot", RVA_GET_PED_EXPR_SLOT);
    let r_anim = resolve_rva(rvas, "get_ped_anim_owner", RVA_GET_PED_ANIM_OWNER);
    if base == 0 || (ped as usize) < USER_MIN_ADDR || r_slot == 0 || r_anim == 0 {
        return chain;
    }

    let Some(ent_id) = veh_read::<u32>((ped + rvas.ped_entity_id) as usize) else {
        return chain;
    };
    chain.ent_id = ent_id;

    // SAFETY: verified leaf ECS accessor `(u32 ent_id) -> u64 slot_tbl` on game thread.
    let get_slot: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((base + r_slot) as usize) };
    let slot_tbl = get_slot(ent_id);
    chain.slot_tbl = slot_tbl;
    if (slot_tbl as usize) < USER_MIN_ADDR {
        return chain;
    }

    // SAFETY: verified leaf ECS accessor `(u64 slot_tbl) -> u64 anim_owner` on game thread.
    let get_anim: extern "system" fn(u64) -> u64 =
        unsafe { core::mem::transmute((base + r_anim) as usize) };
    let anim_owner = get_anim(slot_tbl);
    chain.anim_owner = anim_owner;
    if (anim_owner as usize) < USER_MIN_ADDR {
        return chain;
    }

    let Some(skel_wrap) = veh_read::<u64>((anim_owner + OFF_ANIM_OWNER_SKEL_WRAP) as usize) else {
        return chain;
    };
    chain.skel_wrap = skel_wrap;
    if (skel_wrap as usize) < USER_MIN_ADDR {
        return chain;
    }

    let skel = veh_read::<u64>((skel_wrap + OFF_SKEL_WRAP_SKEL) as usize)
        .filter(|&p| (p as usize) >= USER_MIN_ADDR)
        .unwrap_or(0);
    chain.skel = skel;
    chain
}

/// Convenience wrapper returning only the validated `crSkeleton*` pointer.
#[inline]
pub fn resolve_ped_skeleton_ptr(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped: u64,
) -> Option<u64> {
    let chain = resolve_ped_skeleton_chain(gt, base, rvas, ped);
    chain.is_valid().then_some(chain.skel)
}

/// Maximum distinct `crSkeleton*` pointers tracked per `CPed` across animation, entity/frag, and
/// clothing/cloth-sim upload paths.
pub const MAX_PED_SKEL_ALIASES: usize = 8;

/// Lightweight validation for any candidate `crSkeleton*` pointer (including small part-only
/// skeletons whose bone count may be `< 16`).
pub fn is_valid_skeleton_ptr(skel: u64) -> bool {
    if (skel as usize) < USER_MIN_ADDR {
        return false;
    }
    let Some(buf) = veh_read::<u64>((skel + OFF_SKEL_BUF) as usize) else {
        return false;
    };
    let Some(total_bones) = veh_read::<i32>((skel + OFF_SKEL_TOTAL_BONES) as usize) else {
        return false;
    };
    let Some(n_slots) = veh_read::<i32>((skel + OFF_SKEL_N_SLOTS) as usize) else {
        return false;
    };
    (buf as usize) >= USER_MIN_ADDR
        && (1..=MAX_SKELETON_BONES as i32).contains(&total_bones)
        && (1..=4096).contains(&n_slots)
}

/// Complete deduplicated set of live `rage::crSkeleton*` pointers belonging to one `CPed*`.
///
/// In GTA VI `1.0.2.1`, skinning uploads resolve a ped's skeleton through TWO distinct paths:
/// - **Path A (`anim_skel`):** `0x003B1680` (main body `MP_CS_4` + 3x `BASE_ORIG`) uses
///   `[ped + 0xD8] -> +0x80 -> +0x40` (equivalent to the ECS `get_ped_anim_owner` chain).
/// - **Path B (`entity_skel` / `frag_skel`):** `CPed::GetSkeleton()` (`vtable[+0xA8]` = `0x04E258A0`,
///   reading `fragInst + 0x170 -> +0x100 -> +0x1A0` / `fragInst + 0x1A0` / `ped + 0xF0 -> +0x10`)
///   is used by ALL MetaPed clothing and GPU-cloth uploaders (`0x00446940` `LOD_CS_2`, `0x039E3100`
///   `MP_CS_1/2`, `0x03381650` `LOD_CS_1`, `0x01339D40` `MP_CS_5`), while `0x00079D80` (`BASE`)
///   can also read `fragCacheEntry + 0x110`.
///
/// Registering every distinct valid pointer in this set with `PoseHookEngine` ensures every
/// body and clothing skin upload for the copy ped receives the save -> overwrite -> upload -> restore
/// sandwich.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PedSkeletonSet {
    pub primary: u64,
    pub anim_chain_skel: u64,
    pub d8_anim_skel: u64,
    pub entity_skel: u64,
    pub frag_default_skel: u64,
    pub frag_cache_skel: u64,
    pub frag_alt_skel: u64,
    pub ped_f0_skel: u64,
    pub skels: [u64; MAX_PED_SKEL_ALIASES],
    pub count: usize,
}

impl PedSkeletonSet {
    #[inline]
    pub fn as_slice(&self) -> &[u64] {
        &self.skels[..self.count]
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        self.count > 0 && (self.primary as usize) >= USER_MIN_ADDR
    }

    /// `true` when this ped exposes more than one distinct live `crSkeleton*` pointer.
    #[inline]
    pub const fn has_distinct_aliases(&self) -> bool {
        self.count > 1
    }

    /// Appends `skel` into `self.skels` if non-zero, not already present, and space remains.
    pub fn push_unique(&mut self, skel: u64) {
        if (skel as usize) < USER_MIN_ADDR || self.count >= MAX_PED_SKEL_ALIASES {
            return;
        }
        if self.skels[..self.count].contains(&skel) {
            return;
        }
        if self.count == 0 {
            self.primary = skel;
        }
        self.skels[self.count] = skel;
        self.count += 1;
    }
}

/// Resolves every live `rage::crSkeleton*` alias belonging to `ped` on the game thread.
///
/// Always puts the primary `anim_skel` first (`skels[0]`) when valid, followed by any distinct
/// validated skeleton pointers from `[ped+0xD8]`, `CPed::GetSkeleton()` (`0x04E258A0`),
/// `CEntity::GetFragInst()` (`0x04E258F0`: `fragInst+0x1A0`, `cacheEntry+0x100->+0x1A0`,
/// `cacheEntry+0x110`, `cacheEntry+0x468/+0x4A0->+0x100->+0x1A0`), and `[ped+0xF0]->+0x10`.
pub fn resolve_ped_skeleton_set(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    ped: u64,
) -> PedSkeletonSet {
    let mut set = PedSkeletonSet::default();
    if base == 0 || (ped as usize) < USER_MIN_ADDR {
        return set;
    }

    // 1. Path A (ECS anim owner chain): primary `anim_skel`.
    let chain = resolve_ped_skeleton_chain(gt, base, rvas, ped);
    if chain.is_valid() && is_valid_skeleton_ptr(chain.skel) {
        set.anim_chain_skel = chain.skel;
        set.push_unique(chain.skel);
    }

    // 2. Path A2 (`0x003B1680` @ `0x003B1B90`): `[ped + 0xD8] -> +0x80 -> +0x40`.
    if let Some(anim_owner) = veh_read::<u64>((ped + OFF_PED_ANIM_OWNER_DIRECT) as usize)
        .filter(|&p| (p as usize) >= USER_MIN_ADDR)
        && let Some(skel_wrap) = veh_read::<u64>((anim_owner + OFF_ANIM_OWNER_SKEL_WRAP) as usize)
            .filter(|&p| (p as usize) >= USER_MIN_ADDR)
        && let Some(d8_skel) = veh_read::<u64>((skel_wrap + OFF_SKEL_WRAP_SKEL) as usize)
            .filter(|&p| is_valid_skeleton_ptr(p))
    {
        set.d8_anim_skel = d8_skel;
        set.push_unique(d8_skel);
    }

    // 3. Path B (`CPed::GetSkeleton()` `0x04E258A0` — used by all MetaPed cloth & GPU-cloth paths).
    let r_get_skel = resolve_rva(rvas, "entity_get_skeleton", RVA_ENTITY_GET_SKELETON);
    if r_get_skel != 0 {
        // SAFETY: verified `CEntity::GetSkeleton(CEntity*) -> crSkeleton*` on game thread.
        let get_skel: extern "system" fn(u64) -> u64 =
            unsafe { core::mem::transmute((base + r_get_skel) as usize) };
        let ent_skel = get_skel(ped);
        if is_valid_skeleton_ptr(ent_skel) {
            set.entity_skel = ent_skel;
            set.push_unique(ent_skel);
        }
    }

    // 4. Path B2 (`CEntity::GetFragInst()` `0x04E258F0`): inspect `fragInst` default/cache/alt skels.
    let r_get_frag = resolve_rva(rvas, "entity_get_frag_inst", RVA_ENTITY_GET_FRAG_INST);
    if r_get_frag != 0 {
        // SAFETY: verified `CEntity::GetFragInst(CEntity*) -> fragInst*` on game thread.
        let get_frag: extern "system" fn(u64) -> u64 =
            unsafe { core::mem::transmute((base + r_get_frag) as usize) };
        let frag_inst = get_frag(ped);
        if (frag_inst as usize) >= USER_MIN_ADDR {
            if let Some(def_skel) = veh_read::<u64>((frag_inst + OFF_FRAG_DEFAULT_SKEL) as usize)
                .filter(|&p| is_valid_skeleton_ptr(p))
            {
                set.frag_default_skel = def_skel;
                set.push_unique(def_skel);
            }
            if let Some(cache_entry) = veh_read::<u64>((frag_inst + OFF_FRAG_CACHE_ENTRY) as usize)
                .filter(|&p| (p as usize) >= USER_MIN_ADDR)
            {
                if let Some(inst) = veh_read::<u64>((cache_entry + OFF_CACHE_ENTRY_INST) as usize)
                    .filter(|&p| (p as usize) >= USER_MIN_ADDR)
                    && let Some(c_skel) = veh_read::<u64>((inst + OFF_FRAG_DEFAULT_SKEL) as usize)
                        .filter(|&p| is_valid_skeleton_ptr(p))
                {
                    set.frag_cache_skel = c_skel;
                    set.push_unique(c_skel);
                }
                if let Some(alt_skel) =
                    veh_read::<u64>((cache_entry + OFF_CACHE_ENTRY_ALT_SKEL) as usize)
                        .filter(|&p| is_valid_skeleton_ptr(p))
                {
                    set.frag_alt_skel = alt_skel;
                    set.push_unique(alt_skel);
                }
                for alt_off in [OFF_CACHE_ENTRY_ALT_468, OFF_CACHE_ENTRY_ALT_4A0] {
                    if let Some(sub) = veh_read::<u64>((cache_entry + alt_off) as usize)
                        .filter(|&p| (p as usize) >= USER_MIN_ADDR)
                        && let Some(inst) = veh_read::<u64>((sub + OFF_CACHE_ENTRY_INST) as usize)
                            .filter(|&p| (p as usize) >= USER_MIN_ADDR)
                        && let Some(s) = veh_read::<u64>((inst + OFF_FRAG_DEFAULT_SKEL) as usize)
                            .filter(|&p| is_valid_skeleton_ptr(p))
                    {
                        set.push_unique(s);
                    }
                }
            }
        }
    }

    // 5. Fallback wrapper `[ped + 0xF0] -> +0x10` (`0x04E25A00`).
    if let Some(wrap) = veh_read::<u64>((ped + OFF_PED_FALLBACK_SKEL_WRAP) as usize)
        .filter(|&p| (p as usize) >= USER_MIN_ADDR)
        && let Some(f0_skel) = veh_read::<u64>((wrap + OFF_FALLBACK_SKEL_PTR) as usize)
            .filter(|&p| is_valid_skeleton_ptr(p))
    {
        set.ped_f0_skel = f0_skel;
        set.push_unique(f0_skel);
    }

    set
}

// ---------------------------------------------------------------------------
// `crSkeleton` Header, Buffer Layout & Raw TRS Reader
// ---------------------------------------------------------------------------

/// Primary cache key for a [`SkeletonCache`]: `(skel, part0_bones, model_hash)`.
///
/// Deliberately excludes `buf`, `total_bones`, and `n_slots`: RAGE dynamically swaps `buf`
/// and fluctuates MetaPed clothing sub-skeleton slot counts (`884/878`, `812/806`, LOD `70`)
/// every few frames while `part0` remains constant for the ped's lifetime.
pub type SkeletonCacheKey = (u64, i32, u64);

/// Validated metadata and buffer pointers read from a live `rage::crSkeleton*`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkeletonHeader {
    pub skel: u64,
    pub buf: usize,
    pub part0: u64,
    pub part0_bones: i32,
    pub total_bones: i32,
    pub n_slots: i32,
    /// `buf + (n_slots + 1) * 0x30` (verified object-space TRS array).
    pub obj_base: usize,
    /// `buf + n_slots * 0x60 + 0x30` (verified `i16[total_bones]` bone -> slot map).
    pub map_base: usize,
    pub inv_bind_p0: u64,
    pub parents_p0: u64,
    pub parents_sub: u64,
    pub inv_bind_sub: u64,
}

impl SkeletonHeader {
    #[inline]
    pub const fn cache_key(&self, model_hash: u64) -> SkeletonCacheKey {
        (self.skel, self.part0_bones, model_hash)
    }

    #[inline]
    pub const fn part0_bones_usize(&self) -> usize {
        self.part0_bones as usize
    }

    #[inline]
    pub const fn total_bones_usize(&self) -> usize {
        self.total_bones as usize
    }

    /// `buf + n_slots * 0x60 + 0x30 + total_bones * 2`: `i16[total_bones]` fallback bone table
    /// read by `LOD_ORIG` (`0x0534DBA0`) & `MP_ORIG` (`0x0534D620`) when `map_base[bone] == -1`.
    #[inline]
    pub const fn fallback_base(&self) -> usize {
        self.map_base + (self.total_bones as usize) * 2
    }
}

/// Pure model of the exact `LOD_ORIG` (`0x0534DBA0`) / `MP_ORIG` (`0x0534D620`) bone-to-slot
/// resolution (`0x0534DC40..0x0534DC5A`):
/// 1. `slot = map_base[bone_idx]`.
/// 2. If `slot == -1`, `fb = fallback_base[bone_idx]`, `slot = map_base[fb]`.
///
/// Returns `(resolved_bone_idx, slot_idx)` when `0 <= slot < n_slots`.
pub fn resolve_skin_upload_slot(
    map_base: &[i16],
    fallback_base: &[i16],
    bone_idx: usize,
    n_slots: usize,
) -> Option<(usize, usize)> {
    let raw = *map_base.get(bone_idx)?;
    if raw >= 0 && (raw as usize) < n_slots {
        return Some((bone_idx, raw as usize));
    }
    if raw == -1 {
        let fb = *fallback_base.get(bone_idx)?;
        if fb >= 0 {
            let fbu = fb as usize;
            let fb_slot = *map_base.get(fbu)?;
            if fb_slot >= 0 && (fb_slot as usize) < n_slots {
                return Some((fbu, fb_slot as usize));
            }
        }
    }
    None
}

/// Reads and validates a `crSkeleton` header using zero-syscall `veh_read`.
pub fn read_skeleton_header(skel: u64) -> Option<SkeletonHeader> {
    if (skel as usize) < USER_MIN_ADDR {
        return None;
    }
    let buf = veh_read::<u64>((skel + OFF_SKEL_BUF) as usize)? as usize;
    let part0 = veh_read::<u64>((skel + OFF_SKEL_PART0) as usize)?;
    let part0_bones = veh_read::<i32>((skel + OFF_SKEL_PART0_BONES) as usize)?;
    let total_bones = veh_read::<i32>((skel + OFF_SKEL_TOTAL_BONES) as usize)?;
    let n_slots = veh_read::<i32>((skel + OFF_SKEL_N_SLOTS) as usize)?;

    if buf < USER_MIN_ADDR
        || (part0 as usize) < USER_MIN_ADDR
        || !(16..=1024).contains(&part0_bones)
        || !(16..=MAX_SKELETON_BONES as i32).contains(&total_bones)
        || total_bones < part0_bones
        || !(1..=4096).contains(&n_slots)
    {
        return None;
    }

    let inv_bind_p0 = veh_read::<u64>((part0 + OFF_PART0_INV_BIND) as usize)
        .filter(|&p| (p as usize) >= USER_MIN_ADDR)?;
    let parents_p0 = veh_read::<u64>((part0 + OFF_PART0_PARENTS) as usize).unwrap_or(0);
    let parents_sub = veh_read::<u64>((skel + OFF_SKEL_PARENTS_SUB) as usize).unwrap_or(0);
    let inv_bind_sub = veh_read::<u64>((skel + OFF_SKEL_INV_BIND_SUB) as usize).unwrap_or(0);

    let ns = n_slots as usize;
    let obj_base = buf.checked_add((ns + 1).checked_mul(TRS_STRIDE)?)?;
    let map_base = buf.checked_add(ns.checked_mul(0x60)?.checked_add(TRS_STRIDE)?)?;

    Some(SkeletonHeader {
        skel,
        buf,
        part0,
        part0_bones,
        total_bones,
        n_slots,
        obj_base,
        map_base,
        inv_bind_p0,
        parents_p0,
        parents_sub,
        inv_bind_sub,
    })
}

/// Raw 48-byte TRS slot (`quat`, `pos`, `scale`) read from `buf` Region A or Region B (`obj_base`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RawTrs {
    pub quat: Quat,
    pub pos: Vec3,
    pub scale: Vec3,
}

/// Reads one 48-byte TRS slot at `array_base + slot * 0x30` via `veh_read`.
pub fn read_slot_trs_raw(array_base: usize, slot: usize) -> Option<RawTrs> {
    let tptr = array_base.checked_add(slot.checked_mul(TRS_STRIDE)?)?;
    if tptr < USER_MIN_ADDR {
        return None;
    }
    let quat = veh_read::<[f32; 4]>(tptr)?;
    let pos = veh_read::<[f32; 3]>(tptr + 0x10)?;
    let scale = veh_read::<[f32; 3]>(tptr + 0x20)?;
    if !quat.iter().chain(&pos).chain(&scale).all(|v| v.is_finite()) {
        return None;
    }
    Some(RawTrs {
        quat: quat_normalize(quat),
        pos,
        scale,
    })
}

/// Reads `slot = map_base[bone_idx]` via `veh_read`, validating `0 <= slot < n_slots`.
#[inline]
pub fn read_bone_slot(hdr: &SkeletonHeader, bone_idx: usize) -> Option<usize> {
    if bone_idx >= hdr.total_bones_usize() {
        return None;
    }
    let slot = veh_read::<i16>(hdr.map_base.checked_add(bone_idx * 2)?)?;
    if slot >= 0 && (slot as i32) < hdr.n_slots {
        Some(slot as usize)
    } else {
        None
    }
}

/// Reads one bone's live object-space `(quat, pos)` from `obj_base[map_base[bone_idx]]`.
#[inline]
pub fn read_bone_object_transform(hdr: &SkeletonHeader, bone_idx: usize) -> Option<BoneTransform> {
    let slot = read_bone_slot(hdr, bone_idx)?;
    let raw = read_slot_trs_raw(hdr.obj_base, slot)?;
    Some(BoneTransform {
        quat: raw.quat,
        pos: raw.pos,
    })
}

/// Reads live object-space transforms for ALL `total_bones` (used for diagnostics) into `out`.
pub fn read_all_object_transforms(hdr: &SkeletonHeader, out: &mut Vec<BoneTransform>) -> bool {
    let nb = hdr.total_bones_usize();
    out.resize(nb, BoneTransform::default());
    let mut ok_count = 0usize;
    for (b_idx, dst) in out.iter_mut().enumerate().take(nb) {
        if let Some(t) = read_bone_object_transform(hdr, b_idx) {
            *dst = t;
            ok_count += 1;
        }
    }
    ok_count >= 16
}

/// Fast per-frame capture helper for the exact same-model path: reads ALL `part0` object-space
/// bone transforms (`0..hdr.part0_bones`) using a single 32-byte `veh_read` per slot (`quat` +
/// `pos`) into reusable caller scratch buffers. Returns the count of valid bones read.
pub fn read_part0_object_transforms(
    hdr: &SkeletonHeader,
    out: &mut Vec<BoneTransform>,
    valid_out: &mut Vec<bool>,
) -> usize {
    read_object_transforms_range(hdr, hdr.part0_bones_usize(), out, valid_out)
}

/// Fast per-frame capture helper for the full skeleton (`0..hdr.total_bones`, including MetaPed
/// clothing sub-skeletons): reads object-space `(quat, pos)` using a single 32-byte `veh_read` per
/// bone into reusable caller scratch buffers (zero heap allocations in steady state).
pub fn read_all_object_transforms_fast(
    hdr: &SkeletonHeader,
    out: &mut Vec<BoneTransform>,
    valid_out: &mut Vec<bool>,
) -> usize {
    read_object_transforms_range(hdr, hdr.total_bones_usize(), out, valid_out)
}

/// Fast per-frame capture helper reading ONLY the selected `bone_indices` (e.g. a networked
/// [`crate::ped::pose::Part0BoneSet`], `<= 168` bones) into caller-owned `part0`-sized scratch
/// buffers (`out`, `valid_out`). Uses one 32-byte `veh_read` per selected bone (~5x faster than
/// reading the entire 918-bone skeleton).
pub fn read_selected_object_transforms(
    hdr: &SkeletonHeader,
    bone_indices: &[u16],
    out: &mut Vec<BoneTransform>,
    valid_out: &mut Vec<bool>,
) -> usize {
    let nb = hdr.part0_bones_usize().min(hdr.total_bones_usize());
    let ns = hdr.n_slots;
    if out.len() < nb {
        out.resize(nb, BoneTransform::default());
    }
    valid_out.clear();
    valid_out.resize(nb, false);

    let mut count = 0usize;
    for &b_u16 in bone_indices {
        let b_idx = b_u16 as usize;
        if b_idx >= nb {
            continue;
        }
        let Some(slot_addr) = hdr.map_base.checked_add(b_idx * 2) else {
            continue;
        };
        let Some(slot) = veh_read::<i16>(slot_addr) else {
            continue;
        };
        if slot < 0 || (slot as i32) >= ns {
            continue;
        }
        let Some(tptr) = hdr.obj_base.checked_add((slot as usize) * TRS_STRIDE) else {
            continue;
        };
        if tptr < USER_MIN_ADDR {
            continue;
        }
        let Some(qp) = veh_read::<[f32; 8]>(tptr) else {
            continue;
        };
        let q = [qp[0], qp[1], qp[2], qp[3]];
        let pos = [qp[4], qp[5], qp[6]];
        if q.iter().chain(&pos).all(|v| v.is_finite()) {
            out[b_idx] = BoneTransform {
                quat: quat_normalize(q),
                pos,
            };
            valid_out[b_idx] = true;
            count += 1;
        }
    }
    count
}

fn read_object_transforms_range(
    hdr: &SkeletonHeader,
    count_limit: usize,
    out: &mut Vec<BoneTransform>,
    valid_out: &mut Vec<bool>,
) -> usize {
    let nb = count_limit.min(hdr.total_bones_usize());
    let ns = hdr.n_slots;
    if out.len() < nb {
        out.resize(nb, BoneTransform::default());
    }
    valid_out.clear();
    valid_out.resize(nb, false);

    let mut count = 0usize;
    for b_idx in 0..nb {
        let Some(slot_addr) = hdr.map_base.checked_add(b_idx * 2) else {
            break;
        };
        let Some(slot) = veh_read::<i16>(slot_addr) else {
            continue;
        };
        if slot < 0 || (slot as i32) >= ns {
            continue;
        }
        let Some(tptr) = hdr.obj_base.checked_add((slot as usize) * TRS_STRIDE) else {
            continue;
        };
        if tptr < USER_MIN_ADDR {
            continue;
        }
        // Single 32-byte read covers `quat [f32;4]` @ +0x00 and `pos [f32;3]` @ +0x10.
        let Some(qp) = veh_read::<[f32; 8]>(tptr) else {
            continue;
        };
        let q = [qp[0], qp[1], qp[2], qp[3]];
        let pos = [qp[4], qp[5], qp[6]];
        if q.iter().chain(&pos).all(|v| v.is_finite()) {
            out[b_idx] = BoneTransform {
                quat: quat_normalize(q),
                pos,
            };
            valid_out[b_idx] = true;
            count += 1;
        }
    }
    count
}

/// Fast per-frame capture helper: reads ONLY the mapped canonical palette bones (`<= 51` reads)
/// into a sparse `total_bones`-sized scratch buffer (for `capture_canonical_pose`).
pub fn read_canonical_object_transforms(
    hdr: &SkeletonHeader,
    bind: &SkeletonBindModel,
    out: &mut Vec<BoneTransform>,
) -> usize {
    let nb = hdr.total_bones_usize();
    if out.len() < nb {
        out.resize(nb, BoneTransform::default());
    }
    let mut count = 0usize;
    for &b_raw in &bind.palette_bone_idx {
        if b_raw >= 0 && (b_raw as usize) < nb {
            let bu = b_raw as usize;
            if let Some(t) = read_bone_object_transform(hdr, bu) {
                out[bu] = t;
                count += 1;
            }
        }
    }
    count
}

// ---------------------------------------------------------------------------
// Bone-Tag Lookup (`skel_bone_id_to_idx`) & Cached `SkeletonCache`
// ---------------------------------------------------------------------------

/// Calls verified `skel_bone_id_to_idx(skel, joaat_lower, &mut out_idx) -> bool` (`0x000746E0`).
pub fn lookup_bone_index_hash(
    _gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    skel: u64,
    total_bones: usize,
    tag_hash: u32,
) -> Option<usize> {
    let r_lookup = resolve_rva(rvas, "skel_bone_id_to_idx", RVA_SKEL_BONE_ID_TO_IDX);
    if base == 0 || r_lookup == 0 || (skel as usize) < USER_MIN_ADDR || total_bones == 0 {
        return None;
    }
    // SAFETY: verified ABI `(skel: u64, bone_tag_hash: u32, out_idx: *mut i32) -> bool`.
    let lookup_fn: extern "system" fn(u64, u32, *mut i32) -> bool =
        unsafe { core::mem::transmute((base + r_lookup) as usize) };
    let mut out_idx = -1i32;
    if lookup_fn(skel, tag_hash, &mut out_idx) && out_idx >= 0 && (out_idx as usize) < total_bones {
        Some(out_idx as usize)
    } else {
        None
    }
}

/// Convenience wrapper hashing ASCII bone name with [`joaat_lower_const`].
#[inline]
pub fn lookup_bone_index(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    skel: u64,
    total_bones: usize,
    bone_name: &[u8],
) -> Option<usize> {
    lookup_bone_index_hash(
        gt,
        base,
        rvas,
        skel,
        total_bones,
        joaat_lower_const(bone_name),
    )
}

fn inv_bind_cols_are_valid(c0: Vec3, c1: Vec3, c2: Vec3) -> bool {
    let n0 = (c0[0] * c0[0] + c0[1] * c0[1] + c0[2] * c0[2]).sqrt();
    let n1 = (c1[0] * c1[0] + c1[1] * c1[1] + c1[2] * c1[2]).sqrt();
    let n2 = (c2[0] * c2[0] + c2[1] * c2[1] + c2[2] * c2[2]).sqrt();
    if !(0.5..=1.5).contains(&n0) || !(0.5..=1.5).contains(&n1) || !(0.5..=1.5).contains(&n2) {
        return false;
    }
    let det = c0[0] * (c1[1] * c2[2] - c1[2] * c2[1])
        - c1[0] * (c0[1] * c2[2] - c0[2] * c2[1])
        + c2[0] * (c0[1] * c1[2] - c0[2] * c1[1]);
    det.is_finite() && det.abs() > 0.25
}

fn read_inv_bind_cols(inv_bind_arr: u64, idx: usize) -> Option<(Vec3, Vec3, Vec3, Vec3)> {
    let addr = (inv_bind_arr as usize).checked_add(idx.checked_mul(64)?)?;
    if addr < USER_MIN_ADDR {
        return None;
    }
    let c0 = veh_read::<[f32; 3]>(addr)?;
    let c1 = veh_read::<[f32; 3]>(addr + 0x10)?;
    let c2 = veh_read::<[f32; 3]>(addr + 0x20)?;
    let c3 = veh_read::<[f32; 3]>(addr + 0x30)?;
    if c0.iter().chain(&c1).chain(&c2).chain(&c3).all(|v| v.is_finite())
        && inv_bind_cols_are_valid(c0, c1, c2)
    {
        Some((c0, c1, c2, c3))
    } else {
        None
    }
}

/// Cached live skeleton header + `part0` & clothing bind-pose model, keyed on
/// `(skel, part0_bones, model)`.
///
/// Dynamic `buf` pointer swaps and MetaPed clothing sub-skeleton fluctuations are refreshed
/// cheaply via [`refresh_skeleton_cache`] without re-running `skel_bone_id_to_idx` or
/// re-reading `part0` `invBindPose`.
#[derive(Clone, Debug)]
pub struct SkeletonCache {
    pub key: SkeletonCacheKey,
    pub model_hash: u64,
    pub header: SkeletonHeader,
    pub bind: SkeletonBindModel,
    pub cached_total_bones: i32,
    pub cached_parents_sub: u64,
    pub cached_inv_bind_sub: u64,
}

/// Outcome of [`refresh_skeleton_cache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkeletonRefresh {
    /// Same `(skel, part0_bones, model_hash)` and clothing sub-skeleton unchanged (`header` refreshed).
    Unchanged,
    /// Same `part0`, but MetaPed clothing sub-skeleton parent/bind mapping was cheaply rebuilt.
    ClothingUpdated,
    /// `skel`, `part0_bones`, or `model_hash` changed (or header unreadable): full rebuild needed.
    RebuildRequired,
}

/// Builds a [`SkeletonCache`] for `(skel, model_hash)` on the game thread (called once per spawn / model swap).
pub fn build_skeleton_cache(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    skel: u64,
    model_hash: u64,
) -> Option<SkeletonCache> {
    let header = read_skeleton_header(skel)?;
    let p0_nb = header.part0_bones_usize();
    let nb = header.total_bones_usize();

    // 1. Read parent bone indices (`part0+0x40` + `skel+0x198`).
    let mut parents = vec![-1i16; nb];
    if (header.parents_p0 as usize) >= USER_MIN_ADDR {
        for (i, slot) in parents.iter_mut().enumerate().take(p0_nb) {
            *slot = veh_read::<i16>((header.parents_p0 as usize) + i * 2).unwrap_or(-1);
        }
    }
    if (header.parents_sub as usize) >= USER_MIN_ADDR && nb > p0_nb {
        for (i, slot) in parents.iter_mut().enumerate().skip(p0_nb) {
            *slot = veh_read::<i16>((header.parents_sub as usize) + (i - p0_nb) * 2).unwrap_or(-1);
        }
    }

    // 2. Read inverse bind-pose matrices (`part0+0x30` + `skel+0x1A0`) with validity flags.
    let mut q_bind_obj = vec![QUAT_IDENTITY; nb];
    let mut p_bind_obj = vec![[0.0f32; 3]; nb];
    let mut bind_valid = vec![false; nb];
    for b_idx in 0..nb {
        let cols = if b_idx < p0_nb {
            read_inv_bind_cols(header.inv_bind_p0, b_idx)
        } else if (header.inv_bind_sub as usize) >= USER_MIN_ADDR {
            read_inv_bind_cols(header.inv_bind_sub, b_idx - p0_nb)
        } else {
            None
        };
        if let Some((c0, c1, c2, c3)) = cols {
            q_bind_obj[b_idx] = bind_quat_from_inv(c0, c1, c2);
            p_bind_obj[b_idx] = bind_pos_from_inv(c0, c1, c2, c3);
            bind_valid[b_idx] = true;
        }
    }

    // 3. Resolve all canonical `POSE_PALETTE_V1` bone tags once via `skel_bone_id_to_idx`.
    let mut palette_bone_idx = [-1i16; PALETTE_LEN];
    for (k, spec) in POSE_PALETTE_V1.iter().enumerate() {
        if let Some(b_idx) = lookup_bone_index_hash(gt, base, rvas, skel, nb, spec.tag_hash) {
            palette_bone_idx[k] = b_idx as i16;
        }
    }

    let bind = SkeletonBindModel::build_with_part0_and_validity(
        p0_nb,
        parents,
        q_bind_obj,
        p_bind_obj,
        bind_valid,
        palette_bone_idx,
    );
    Some(SkeletonCache {
        key: header.cache_key(model_hash),
        model_hash,
        cached_total_bones: header.total_bones,
        cached_parents_sub: header.parents_sub,
        cached_inv_bind_sub: header.inv_bind_sub,
        header,
        bind,
    })
}

/// Refreshes a cached skeleton's live buffer pointers (`buf`, `obj_base`, `map_base`, `n_slots`)
/// without calling any game functions, and cheaply updates the MetaPed clothing sub-skeleton
/// parent & `invBindPose` mapping if `total_bones`, `parents_sub`, or `inv_bind_sub` changed.
pub fn refresh_skeleton_cache(
    cache: &mut SkeletonCache,
    skel: u64,
    model_hash: u64,
) -> SkeletonRefresh {
    let Some(live) = read_skeleton_header(skel) else {
        return SkeletonRefresh::RebuildRequired;
    };
    if live.cache_key(model_hash) != cache.key {
        return SkeletonRefresh::RebuildRequired;
    }
    cache.header = live;

    if live.total_bones != cache.cached_total_bones
        || live.parents_sub != cache.cached_parents_sub
        || live.inv_bind_sub != cache.cached_inv_bind_sub
    {
        let p0_nb = live.part0_bones_usize();
        let nb = live.total_bones_usize();
        let sub_len = nb.saturating_sub(p0_nb);
        let mut sub_parents = vec![-1i16; sub_len];
        let mut sub_q_bind = vec![QUAT_IDENTITY; sub_len];
        let mut sub_p_bind = vec![[0.0f32; 3]; sub_len];
        let mut sub_bind_valid = vec![false; sub_len];
        if sub_len > 0 {
            if (live.parents_sub as usize) >= USER_MIN_ADDR {
                for (i, slot) in sub_parents.iter_mut().enumerate() {
                    *slot = veh_read::<i16>((live.parents_sub as usize) + i * 2).unwrap_or(-1);
                }
            }
            if (live.inv_bind_sub as usize) >= USER_MIN_ADDR {
                for i in 0..sub_len {
                    if let Some((c0, c1, c2, c3)) = read_inv_bind_cols(live.inv_bind_sub, i) {
                        sub_q_bind[i] = bind_quat_from_inv(c0, c1, c2);
                        sub_p_bind[i] = bind_pos_from_inv(c0, c1, c2, c3);
                        sub_bind_valid[i] = true;
                    }
                }
            }
        }
        cache.bind.update_sub_skeleton_with_bind(
            &sub_parents,
            &sub_q_bind,
            &sub_p_bind,
            &sub_bind_valid,
        );
        cache.cached_total_bones = live.total_bones;
        cache.cached_parents_sub = live.parents_sub;
        cache.cached_inv_bind_sub = live.inv_bind_sub;
        return SkeletonRefresh::ClothingUpdated;
    }

    SkeletonRefresh::Unchanged
}

// ---------------------------------------------------------------------------
// Live Full-Skeleton Dump Collector (Real-Data Fixture Capture, default Insert)
// ---------------------------------------------------------------------------

/// Raw column vectors of one RAGE 4x4 `invBindPose` entry (`part0 + 0x30` or `skel + 0x1A0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InvBindCols {
    pub c0: Vec3,
    pub c1: Vec3,
    pub c2: Vec3,
    pub c3: Vec3,
}

/// Complete snapshot of one skeleton bone (`part0` or MetaPed clothing sub-skeleton) for real-data
/// JSON dumps (default `Insert`).
#[derive(Clone, Debug, PartialEq)]
pub struct BoneDumpEntry {
    pub index: usize,
    pub parent: i16,
    pub slot: i16,
    /// `0` = base body (`part0`), `1..=N` = connected MetaPed clothing sub-skeleton part.
    pub part_index: u16,
    /// Nearest `part0` ancestor bone index (`index` for `part0`, `-1` if detached).
    pub attach_bone: i16,
    pub tag_hash: Option<u32>,
    pub tag_name: Option<&'static str>,
    pub reg_a: Option<RawTrs>,
    pub reg_b: Option<RawTrs>,
    pub inv_bind: Option<InvBindCols>,
    pub bind_quat: Option<Quat>,
    pub bind_pos: Option<Vec3>,
}

/// Complete skeleton snapshot (`0..total_bones`: `part0` + all MetaPed clothing parts) captured on
/// demand (default `Insert`) for offline unit tests and cross-model retargeting verification.
#[derive(Clone, Debug, PartialEq)]
pub struct SkeletonPart0Dump {
    pub model_hash: u64,
    pub skel: u64,
    pub part0: u64,
    pub buf: usize,
    pub part0_bones: i32,
    pub total_bones: i32,
    pub n_slots: i32,
    /// Number of MetaPed clothing sub-skeleton parts (`0` when `total_bones == part0_bones`).
    pub part_count: u16,
    pub entity_pos: Vec3,
    pub entity_heading_deg: f32,
    pub entity_up: Vec3,
    pub known_tags: Vec<(&'static str, u32, usize)>,
    pub bones: Vec<BoneDumpEntry>,
}

/// Alias highlighting that [`SkeletonPart0Dump`] captures all parts (`0..total_bones`).
pub type SkeletonFullDump = SkeletonPart0Dump;

/// Captures the local player's FULL skeleton (`0..total_bones`: `part0` + all MetaPed clothing
/// sub-skeleton parts — tags, parent indices, part indices, attach bones, Region A, Region B,
/// raw `invBindPose` columns + derived bind quat/pos, and slot counts) on the game thread.
#[allow(clippy::too_many_arguments)]
pub fn collect_full_skeleton_dump(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    skel: u64,
    model_hash: u64,
    entity_pos: Vec3,
    entity_heading_deg: f32,
    entity_up: Vec3,
) -> Option<SkeletonFullDump> {
    let hdr = read_skeleton_header(skel)?;
    let p0_nb = hdr.part0_bones_usize();
    let nb = hdr.total_bones_usize();

    // 1. Read all parent indices (`part0+0x40` + `skel+0x198`) so we can resolve `part_index` and
    //    `attach_bone` for every MetaPed clothing bone.
    let mut parents = vec![-1i16; nb];
    if (hdr.parents_p0 as usize) >= USER_MIN_ADDR {
        for (b, slot) in parents.iter_mut().enumerate().take(p0_nb) {
            *slot = veh_read::<i16>((hdr.parents_p0 as usize) + b * 2).unwrap_or(-1);
        }
    }
    if (hdr.parents_sub as usize) >= USER_MIN_ADDR && nb > p0_nb {
        for (b, slot) in parents.iter_mut().enumerate().skip(p0_nb) {
            *slot = veh_read::<i16>((hdr.parents_sub as usize) + (b - p0_nb) * 2).unwrap_or(-1);
        }
    }

    let mut part_indices = vec![0u16; nb];
    let mut attach_bones = vec![-1i16; nb];
    for (b, slot) in attach_bones.iter_mut().enumerate().take(p0_nb) {
        *slot = b as i16;
    }
    let mut sub_root_to_part: Vec<(usize, u16)> = Vec::new();
    let mut next_part = 1u16;
    for b in p0_nb..nb {
        let mut cur = b;
        let mut sub_root = b;
        let mut attach = -1i16;
        for _ in 0..64 {
            let p = parents[cur] as i32;
            if p < 0 || (p as usize) >= nb || p == cur as i32 {
                break;
            }
            let pu = p as usize;
            if pu < p0_nb {
                attach = pu as i16;
                break;
            }
            sub_root = pu;
            cur = pu;
        }
        attach_bones[b] = attach;
        let part_id = if let Some(&(_, pid)) =
            sub_root_to_part.iter().find(|&&(sr, _)| sr == sub_root)
        {
            pid
        } else {
            let pid = next_part;
            next_part = next_part.saturating_add(1);
            sub_root_to_part.push((sub_root, pid));
            pid
        };
        part_indices[b] = part_id;
    }
    let part_count = next_part.saturating_sub(1);

    // 2. Reverse-map all known candidate bone tags via verified `skel_bone_id_to_idx`.
    let mut tag_by_bone: Vec<Option<(&'static str, u32)>> = vec![None; nb];
    let mut known_tags = Vec::with_capacity(PROBE_CANDIDATE_BONES.len());
    for &name in PROBE_CANDIDATE_BONES {
        let hash = joaat_lower_const(name.as_bytes());
        if let Some(idx) = lookup_bone_index_hash(gt, base, rvas, skel, nb, hash) {
            known_tags.push((name, hash, idx));
            if idx < nb && tag_by_bone[idx].is_none() {
                tag_by_bone[idx] = Some((name, hash));
            }
        }
    }

    // 3. Read Region A, Region B, and `invBindPose` (`inv_bind_p0` + `inv_bind_sub`) for ALL bones.
    let mut bones = Vec::with_capacity(nb);
    for b in 0..nb {
        let slot = hdr
            .map_base
            .checked_add(b * 2)
            .and_then(veh_read::<i16>)
            .unwrap_or(-1);
        let (reg_a, reg_b) = if slot >= 0 && (slot as i32) < hdr.n_slots {
            let su = slot as usize;
            (
                read_slot_trs_raw(hdr.buf, su),
                read_slot_trs_raw(hdr.obj_base, su),
            )
        } else {
            (None, None)
        };
        let inv_cols = if b < p0_nb {
            read_inv_bind_cols(hdr.inv_bind_p0, b)
        } else if (hdr.inv_bind_sub as usize) >= USER_MIN_ADDR {
            read_inv_bind_cols(hdr.inv_bind_sub, b - p0_nb)
        } else {
            None
        };
        let (inv_bind, bind_quat, bind_pos) = if let Some((c0, c1, c2, c3)) = inv_cols {
            (
                Some(InvBindCols { c0, c1, c2, c3 }),
                Some(bind_quat_from_inv(c0, c1, c2)),
                Some(bind_pos_from_inv(c0, c1, c2, c3)),
            )
        } else {
            (None, None, None)
        };
        let (tag_name, tag_hash) = match tag_by_bone[b] {
            Some((name, hash)) => (Some(name), Some(hash)),
            None => (None, None),
        };
        bones.push(BoneDumpEntry {
            index: b,
            parent: parents[b],
            slot,
            part_index: part_indices[b],
            attach_bone: attach_bones[b],
            tag_hash,
            tag_name,
            reg_a,
            reg_b,
            inv_bind,
            bind_quat,
            bind_pos,
        });
    }

    Some(SkeletonFullDump {
        model_hash,
        skel: hdr.skel,
        part0: hdr.part0,
        buf: hdr.buf,
        part0_bones: hdr.part0_bones,
        total_bones: hdr.total_bones,
        n_slots: hdr.n_slots,
        part_count,
        entity_pos,
        entity_heading_deg,
        entity_up,
        known_tags,
        bones,
    })
}

/// Compatibility wrapper delegating to [`collect_full_skeleton_dump`].
#[allow(clippy::too_many_arguments)]
pub fn collect_part0_skeleton_dump(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    skel: u64,
    model_hash: u64,
    entity_pos: Vec3,
    entity_heading_deg: f32,
    entity_up: Vec3,
) -> Option<SkeletonPart0Dump> {
    collect_full_skeleton_dump(
        gt,
        base,
        rvas,
        skel,
        model_hash,
        entity_pos,
        entity_heading_deg,
        entity_up,
    )
}

// ---------------------------------------------------------------------------
// Phase 0 Diagnostic Helpers (Checks R2, R3, R6)
// ---------------------------------------------------------------------------

/// Result of probing [`PROBE_CANDIDATE_BONES`] against a live skeleton (Check R3).
#[derive(Clone, Debug)]
pub struct BoneProbeReport {
    pub part0_bones: i32,
    pub total_bones: i32,
    pub n_slots: i32,
    pub found: Vec<(&'static str, usize)>,
    pub missing: Vec<&'static str>,
}

/// Probes all [`PROBE_CANDIDATE_BONES`] via `skel_bone_id_to_idx` on `skel`.
pub fn probe_candidate_bones(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    hdr: &SkeletonHeader,
) -> BoneProbeReport {
    let nb = hdr.total_bones_usize();
    let mut found = Vec::with_capacity(PROBE_CANDIDATE_BONES.len());
    let mut missing = Vec::new();
    for &name in PROBE_CANDIDATE_BONES {
        if let Some(idx) = lookup_bone_index(gt, base, rvas, hdr.skel, nb, name.as_bytes()) {
            found.push((name, idx));
        } else {
            missing.push(name);
        }
    }
    BoneProbeReport {
        part0_bones: hdr.part0_bones,
        total_bones: hdr.total_bones,
        n_slots: hdr.n_slots,
        found,
        missing,
    }
}

/// Check R2 classification of `buf` Region A (`buf + 0x00 .. obj_base`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RegionAClassification {
    /// Max quaternion error (deg) between Region A[slot] and previous-frame `obj_base[slot]`.
    pub max_diff_vs_prev_obj_deg: f32,
    /// Max position error (m) between Region A[slot] and previous-frame `obj_base[slot]`.
    pub max_pos_diff_vs_prev_obj_m: f32,
    /// Max quaternion error (deg) between Region A[slot] and current-frame `obj_base[slot]`.
    pub max_diff_vs_cur_obj_deg: f32,
    /// Max quaternion error (deg) between Region A[slot] and `conj(q_obj[parent]) * q_obj[b]`.
    pub max_diff_vs_local_deg: f32,
    /// Human-readable classification verdict.
    pub verdict: &'static str,
}

/// Compares Region A (`buf + slot*0x30`) against current `obj_base`, previous-frame `obj_base`,
/// and computed parent-relative local rotations across `0..count` bones (Check R2).
pub fn classify_region_a(
    prev_obj: &[RawTrs],
    cur_obj: &[RawTrs],
    cur_reg_a: &[RawTrs],
    parents: &[i16],
) -> RegionAClassification {
    let n = prev_obj.len().min(cur_obj.len()).min(cur_reg_a.len());
    let mut max_prev_deg = 0.0f32;
    let mut max_prev_pos = 0.0f32;
    let mut max_cur_deg = 0.0f32;
    let mut max_local_deg = 0.0f32;
    let mut local_samples = 0usize;

    for i in 0..n {
        max_prev_deg = max_prev_deg.max(quat_angle_deg(cur_reg_a[i].quat, prev_obj[i].quat));
        max_prev_pos = max_prev_pos.max(vec3_dist(cur_reg_a[i].pos, prev_obj[i].pos));
        max_cur_deg = max_cur_deg.max(quat_angle_deg(cur_reg_a[i].quat, cur_obj[i].quat));
        if i < parents.len() {
            let p = parents[i];
            if p >= 0 && (p as usize) < n {
                let q_loc = quat_normalize(quat_mul(quat_conj(cur_obj[p as usize].quat), cur_obj[i].quat));
                max_local_deg = max_local_deg.max(quat_angle_deg(cur_reg_a[i].quat, q_loc));
                local_samples += 1;
            }
        }
    }

    let verdict = if local_samples > 0 && max_local_deg < 1.0 && max_local_deg < max_prev_deg {
        "local-space TRS"
    } else if max_prev_deg < 1.0 && max_prev_pos < 0.01 {
        "prev-frame object-space TRS"
    } else if max_cur_deg < 1.0 {
        "current-frame object-space TRS"
    } else {
        "other/mixed (inspect raw dump)"
    };

    RegionAClassification {
        max_diff_vs_prev_obj_deg: max_prev_deg,
        max_pos_diff_vs_prev_obj_m: max_prev_pos,
        max_diff_vs_cur_obj_deg: max_cur_deg,
        max_diff_vs_local_deg: max_local_deg,
        verdict,
    }
}

/// Result of comparing rest-pose `q_bind_local` across two models (Check R6).
#[derive(Clone, Debug)]
pub struct BindAxisComparison {
    pub compared_bones: usize,
    pub max_angle_deg: f32,
    pub worst_bone_name: &'static str,
    pub per_bone_over_2deg: Vec<(&'static str, f32)>,
}

/// Compares `q_bind_local` across all shared Tier-1 core bones of two [`SkeletonBindModel`]s
/// (Check R6: determines whether models share identical rest-pose bone axes).
pub fn compare_bind_axes(a: &SkeletonBindModel, b: &SkeletonBindModel) -> BindAxisComparison {
    let mut compared_bones = 0usize;
    let mut max_angle_deg = 0.0f32;
    let mut worst_bone_name = "none";
    let mut per_bone_over_2deg = Vec::new();

    for k in 0..CORE_BONE_COUNT {
        if let (Some(qa), Some(qb)) = (a.canonical_bind_local(k), b.canonical_bind_local(k)) {
            let deg = quat_angle_deg(qa, qb);
            compared_bones += 1;
            if deg > max_angle_deg {
                max_angle_deg = deg;
                worst_bone_name = POSE_PALETTE_V1[k].name;
            }
            if deg > 2.0 {
                per_bone_over_2deg.push((POSE_PALETTE_V1[k].name, deg));
            }
        }
    }

    BindAxisComparison {
        compared_bones,
        max_angle_deg,
        worst_bone_name,
        per_bone_over_2deg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ped::pose::quat_from_axis_angle;

    #[test]
    fn classify_region_a_identifies_local_and_prev_frame_buffers() {
        let q0 = quat_from_axis_angle([0.0, 0.0, 1.0], 0.4);
        let q_loc1 = quat_from_axis_angle([1.0, 0.0, 0.0], 0.6);
        let q1 = quat_normalize(quat_mul(q0, q_loc1));

        let prev_obj = [
            RawTrs {
                quat: QUAT_IDENTITY,
                pos: [0.0, 0.0, 0.9],
                scale: [1.0; 3],
            },
            RawTrs {
                quat: quat_from_axis_angle([0.0, 1.0, 0.0], 0.2),
                pos: [0.0, 0.0, 1.2],
                scale: [1.0; 3],
            },
        ];
        let cur_obj = [
            RawTrs {
                quat: q0,
                pos: [0.0, 0.0, 0.95],
                scale: [1.0; 3],
            },
            RawTrs {
                quat: q1,
                pos: [0.0, 0.0, 1.25],
                scale: [1.0; 3],
            },
        ];
        let reg_a_local = [
            RawTrs {
                quat: q0,
                pos: [0.0, 0.0, 0.95],
                scale: [1.0; 3],
            },
            RawTrs {
                quat: q_loc1,
                pos: [0.0, 0.0, 0.30],
                scale: [1.0; 3],
            },
        ];
        let parents = [-1i16, 0i16];

        let c_local = classify_region_a(&prev_obj, &cur_obj, &reg_a_local, &parents);
        assert_eq!(c_local.verdict, "local-space TRS");
        assert!(c_local.max_diff_vs_local_deg < 0.01);

        let c_prev = classify_region_a(&prev_obj, &cur_obj, &prev_obj, &parents);
        assert_eq!(c_prev.verdict, "prev-frame object-space TRS");
        assert!(c_prev.max_diff_vs_prev_obj_deg < 0.01);
    }

    #[test]
    fn probe_candidate_list_covers_all_core_palette_bones() {
        for spec in POSE_PALETTE_V1.iter().take(CORE_BONE_COUNT) {
            assert!(
                PROBE_CANDIDATE_BONES.contains(&spec.name),
                "core palette bone {} missing from PROBE_CANDIDATE_BONES",
                spec.name
            );
        }
    }

    #[test]
    fn skeleton_cache_key_ignores_buf_and_slot_fluctuations_and_refreshes_clothing_cheaply() {
        use crate::mem::VehGuard;
        let _veh = VehGuard::install().expect("install VEH");

        // Build a synthetic crSkeleton + part0 + two buffers + sub-skeleton parents.
        let p0_bones: i32 = 20;
        let mut parents_p0 = vec![0i16; p0_bones as usize];
        parents_p0[0] = -1;
        for b in 1..p0_bones as usize {
            parents_p0[b] = (b - 1) as i16;
        }
        let inv_bind_p0 = vec![0u8; (p0_bones as usize) * 64];

        let mut part0_mem = vec![0u8; 0x80];
        let part0_addr = part0_mem.as_mut_ptr() as u64;
        unsafe {
            *((part0_addr + OFF_PART0_INV_BIND) as *mut u64) = inv_bind_p0.as_ptr() as u64;
            *((part0_addr + OFF_PART0_PARENTS) as *mut u64) = parents_p0.as_ptr() as u64;
        }

        let buf_a = vec![0u8; 0x8000];
        let buf_b = vec![0u8; 0x8000];
        let sub_parents_1: [i16; 3] = [5, 20, 21];
        let sub_parents_2: [i16; 5] = [5, 20, 21, 10, 23];

        let mut skel_mem = vec![0u8; 0x200];
        let skel_addr = skel_mem.as_mut_ptr() as u64;
        unsafe {
            *((skel_addr + OFF_SKEL_BUF) as *mut u64) = buf_a.as_ptr() as u64;
            *((skel_addr + OFF_SKEL_PART0) as *mut u64) = part0_addr;
            *((skel_addr + OFF_SKEL_PART0_BONES) as *mut i32) = p0_bones;
            *((skel_addr + OFF_SKEL_TOTAL_BONES) as *mut i32) = p0_bones + 3;
            *((skel_addr + OFF_SKEL_N_SLOTS) as *mut i32) = 23;
            *((skel_addr + OFF_SKEL_PARENTS_SUB) as *mut u64) = sub_parents_1.as_ptr() as u64;
        }

        let model_a = 0x6B13_B6B4_3F95_9856u64;
        let hdr0 = read_skeleton_header(skel_addr).expect("initial header");
        let bind0 = SkeletonBindModel::build_with_part0(
            p0_bones as usize,
            parents_p0.iter().copied().chain(sub_parents_1).collect(),
            vec![QUAT_IDENTITY; (p0_bones + 3) as usize],
            vec![[0.0; 3]; (p0_bones + 3) as usize],
            [-1i16; PALETTE_LEN],
        );
        let mut cache = SkeletonCache {
            key: hdr0.cache_key(model_a),
            model_hash: model_a,
            cached_total_bones: hdr0.total_bones,
            cached_parents_sub: hdr0.parents_sub,
            cached_inv_bind_sub: hdr0.inv_bind_sub,
            header: hdr0,
            bind: bind0,
        };

        // 1. Swap `buf` pointer AND fluctuate `n_slots` (simulating RAGE double-buffering + MetaPed slot flip):
        //    must stay `Unchanged` (NO rebuild!) and update `cache.header`.
        unsafe {
            *((skel_addr + OFF_SKEL_BUF) as *mut u64) = buf_b.as_ptr() as u64;
            *((skel_addr + OFF_SKEL_N_SLOTS) as *mut i32) = 19;
        }
        assert_eq!(
            refresh_skeleton_cache(&mut cache, skel_addr, model_a),
            SkeletonRefresh::Unchanged
        );
        assert_eq!(cache.header.buf, buf_b.as_ptr() as usize);
        assert_eq!(cache.header.n_slots, 19);

        // 2. Change MetaPed clothing sub-skeleton (`total_bones` + `parents_sub` + `inv_bind_sub`):
        //    must return `ClothingUpdated` and populate valid clothing bind transforms without full rebuild!
        let mut sub_inv_bind = vec![0f32; 5 * 16];
        for i in 0..5 {
            let base = i * 16;
            sub_inv_bind[base] = 1.0; // c0 = [1,0,0]
            sub_inv_bind[base + 5] = 1.0; // c1 = [0,1,0]
            sub_inv_bind[base + 10] = 1.0; // c2 = [0,0,1]
            // c3 = -p_bind -> p_bind = [0.1 * i, 0.2, 1.3]
            sub_inv_bind[base + 12] = -(0.1 * i as f32);
            sub_inv_bind[base + 13] = -0.2;
            sub_inv_bind[base + 14] = -1.3;
        }
        unsafe {
            *((skel_addr + OFF_SKEL_TOTAL_BONES) as *mut i32) = p0_bones + 5;
            *((skel_addr + OFF_SKEL_PARENTS_SUB) as *mut u64) = sub_parents_2.as_ptr() as u64;
            *((skel_addr + OFF_SKEL_INV_BIND_SUB) as *mut u64) = sub_inv_bind.as_ptr() as u64;
        }
        assert_eq!(
            refresh_skeleton_cache(&mut cache, skel_addr, model_a),
            SkeletonRefresh::ClothingUpdated
        );
        assert_eq!(cache.bind.total_bones, (p0_bones + 5) as usize);
        assert_eq!(cache.bind.parents[23], 10);
        assert_eq!(cache.bind.parents[24], 23);
        assert_eq!(cache.bind.part_count, 2);
        assert!(cache.bind.bind_valid[23]);
        assert!((cache.bind.p_bind_obj[23][0] - 0.3).abs() < 1e-5);
        assert!((cache.bind.p_bind_obj[23][2] - 1.3).abs() < 1e-5);

        // 3. Model swap invalidates cache key -> `RebuildRequired`.
        assert_eq!(
            refresh_skeleton_cache(&mut cache, skel_addr, 0xFBF1_DAE4_1545_B75D),
            SkeletonRefresh::RebuildRequired
        );
    }

    #[test]
    fn ped_skeleton_set_deduplicates_and_resolve_skin_upload_slot_handles_fallback() {
        use crate::mem::VehGuard;
        let _veh = VehGuard::install().expect("install VEH");

        // Validate small clothing-part skeleton (4 bones < 16 still passes `is_valid_skeleton_ptr`).
        let buf = vec![0u8; 0x1000];
        let mut small_skel = vec![0u8; 0x200];
        let small_addr = small_skel.as_mut_ptr() as u64;
        unsafe {
            *((small_addr + OFF_SKEL_BUF) as *mut u64) = buf.as_ptr() as u64;
            *((small_addr + OFF_SKEL_TOTAL_BONES) as *mut i32) = 4;
            *((small_addr + OFF_SKEL_N_SLOTS) as *mut i32) = 4;
        }
        assert!(is_valid_skeleton_ptr(small_addr));
        assert!(!is_valid_skeleton_ptr(0));

        let mut set = PedSkeletonSet::default();
        assert!(!set.is_valid());
        set.push_unique(0x0000_0001_0000_1000);
        set.push_unique(0x0000_0001_0000_1000); // duplicate ignored
        set.push_unique(0x0000_0001_0000_2000); // distinct alias (e.g. CPed::GetSkeleton())
        set.push_unique(0); // null ignored
        assert!(set.is_valid());
        assert!(set.has_distinct_aliases());
        assert_eq!(set.primary, 0x0000_0001_0000_1000);
        assert_eq!(set.as_slice(), &[0x0000_0001_0000_1000, 0x0000_0001_0000_2000]);

        // Test exact `LOD_ORIG` (`0x0534DBA0`) bone -> slot + fallback resolution.
        let map_base = [0i16, 1, -1, 3, -1];
        let fallback_base = [0i16, 1, 1, 3, -1];
        assert_eq!(resolve_skin_upload_slot(&map_base, &fallback_base, 0, 4), Some((0, 0)));
        assert_eq!(resolve_skin_upload_slot(&map_base, &fallback_base, 2, 4), Some((1, 1)));
        assert_eq!(resolve_skin_upload_slot(&map_base, &fallback_base, 3, 4), Some((3, 3)));
        assert_eq!(resolve_skin_upload_slot(&map_base, &fallback_base, 4, 4), None);
    }
}
