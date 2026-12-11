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

pub const OFF_ANIM_OWNER_SKEL_WRAP: u64 = 0x80;
pub const OFF_SKEL_WRAP_SKEL: u64 = 0x40;

pub const OFF_SKEL_BUF: u64 = 0x00;
pub const OFF_SKEL_PART0: u64 = 0x18;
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

// ---------------------------------------------------------------------------
// `crSkeleton` Header, Buffer Layout & Raw TRS Reader
// ---------------------------------------------------------------------------

/// Cache key invalidating a [`SkeletonCache`] whenever the skeleton pointer or bone/slot counts
/// change (spawn, model swap, or MetaPed outfit change).
pub type SkeletonCacheKey = (u64, i32, i32);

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
    pub const fn cache_key(&self) -> SkeletonCacheKey {
        (self.skel, self.total_bones, self.n_slots)
    }

    #[inline]
    pub const fn total_bones_usize(&self) -> usize {
        self.total_bones as usize
    }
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

fn read_inv_bind_cols(inv_bind_arr: u64, idx: usize) -> Option<(Vec3, Vec3, Vec3, Vec3)> {
    let addr = (inv_bind_arr as usize).checked_add(idx.checked_mul(64)?)?;
    if addr < USER_MIN_ADDR {
        return None;
    }
    let c0 = veh_read::<[f32; 3]>(addr)?;
    let c1 = veh_read::<[f32; 3]>(addr + 0x10)?;
    let c2 = veh_read::<[f32; 3]>(addr + 0x20)?;
    let c3 = veh_read::<[f32; 3]>(addr + 0x30)?;
    if c0.iter().chain(&c1).chain(&c2).chain(&c3).all(|v| v.is_finite()) {
        Some((c0, c1, c2, c3))
    } else {
        None
    }
}

/// Cached live skeleton header + bind-pose retargeting model (`(skel, total_bones, n_slots)`).
#[derive(Clone, Debug)]
pub struct SkeletonCache {
    pub key: SkeletonCacheKey,
    pub header: SkeletonHeader,
    pub bind: SkeletonBindModel,
}

/// Builds a [`SkeletonCache`] for `skel` on the game thread (called once per spawn/outfit change).
pub fn build_skeleton_cache(
    gt: &GameThread,
    base: u64,
    rvas: &RvaTable,
    skel: u64,
) -> Option<SkeletonCache> {
    let header = read_skeleton_header(skel)?;
    let p0_nb = header.part0_bones as usize;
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

    // 2. Read inverse bind-pose matrices (`part0+0x30` + `skel+0x1A0`).
    let mut q_bind_obj = vec![QUAT_IDENTITY; nb];
    let mut p_bind_obj = vec![[0.0f32; 3]; nb];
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
        }
    }

    // 3. Resolve all canonical `POSE_PALETTE_V1` bone tags once via `skel_bone_id_to_idx`.
    let mut palette_bone_idx = [-1i16; PALETTE_LEN];
    for (k, spec) in POSE_PALETTE_V1.iter().enumerate() {
        if let Some(b_idx) = lookup_bone_index_hash(gt, base, rvas, skel, nb, spec.tag_hash) {
            palette_bone_idx[k] = b_idx as i16;
        }
    }

    let bind = SkeletonBindModel::build(parents, q_bind_obj, p_bind_obj, palette_bone_idx);
    Some(SkeletonCache {
        key: header.cache_key(),
        header,
        bind,
    })
}

/// Checks whether an existing cached skeleton still matches `(skel, total_bones, n_slots)` and
/// `buf` pointer without calling any game functions.
pub fn cache_matches_live(cache: &SkeletonCache, skel: u64) -> Option<SkeletonHeader> {
    let hdr = read_skeleton_header(skel)?;
    if hdr.cache_key() == cache.key && hdr.buf == cache.header.buf {
        Some(hdr)
    } else {
        None
    }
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
}
