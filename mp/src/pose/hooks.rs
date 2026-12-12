// SPDX-License-Identifier: GPL-3.0-or-later
//! Lock-free multi-copy `skin_mtx_*` Save -> Overwrite -> Upload -> Restore wrapper built on
//! `gottwoapples-hookhub` ABI v1.2 shared chaining.
//!
//! Coexists cleanly with `bin\dxgi.dll` (GotTwoApples menu Body Sculptor) in either load order:
//! HookHub installs each `skin_mtx_*` callsite ONCE (or chains over an older foreign `E8` hook)
//! and invokes every registered DLL's `before -> orig -> after` sandwich in LIFO order.
//!
//! Zero heap allocations and zero panics inside worker-thread callbacks.

use std::cell::{Cell, UnsafeCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use gottwoapples_game::mem::{USER_MIN_ADDR, veh_read};
use gottwoapples_game::ped::pose::{
    BoneTransform, LocalPoseFrame, MAX_SKELETON_BONES, PALETTE_LEN, QUAT_IDENTITY, Quat,
    ReconstructedCanonical, RetargetMode, SkeletonBindModel, TopoBoneEntry, Vec3,
    live_clothing_rel_or_bind, quat_conj, quat_mul, quat_nlerp, quat_normalize, quat_rot,
    quat_rot_inv, vec3_add, vec3_lerp, vec3_sub,
};
use gottwoapples_game::ped::rvas::resolve_rva;
use gottwoapples_game::ped::skeleton::{
    MAX_PED_SKEL_ALIASES, OFF_SKEL_BUF, OFF_SKEL_N_SLOTS, OFF_SKEL_PART0, OFF_SKEL_TOTAL_BONES,
    TRS_STRIDE,
};
use gottwoapples_game::rva::RvaTable;
use gottwoapples_hookhub::{
    HookHub, HubError, SkinMtxArgs, SkinMtxCallbacks, SkinMtxGroup, SkinMtxGroupSpec, SkinMtxToken,
};

/// Maximum simultaneously pose-driven copies (1 in Phase 1 mirror; 32 ready for Phase 3 MP).
pub const MAX_POSE_COPIES: usize = 32;
/// Maximum distinct `crSkeleton*` aliases registered per copy ped (e.g., `anim_skel` from
/// `0x003B1680` plus `entity_skel`/`frag_skel` from `CPed::GetSkeleton()` `0x04E258A0`).
pub const MAX_SLOT_SKELS: usize = MAX_PED_SKEL_ALIASES;
/// Maximum distinct unmatched `(group, skel)` diagnostic samples tracked per 5-second window.
pub const MAX_UNMATCHED_SAMPLES: usize = 8;

// Verified `grmMatrixSet::Update` (`BASE_ORIG` `0x04E333F0`) job struct offsets.
const OFF_BASE_JOB_REMAP: usize = 0x18;
const OFF_BASE_JOB_COUNT: usize = 0x20;

// Verified GTA VI 1.0.2.1 `skin_mtx_*` hook RVAs (`config/rvas.json:380-392`).
const RVA_SKIN_MTX_CALLSITE: u64 = 0x04E3_334B;
const RVA_SKIN_MTX_ORIG_TARGET: u64 = 0x04E3_33F0;
const RVA_SKIN_MTX_LOD_CS_1: u64 = 0x0338_19EF;
const RVA_SKIN_MTX_LOD_CS_2: u64 = 0x0044_6F31;
const RVA_SKIN_MTX_LOD_ORIG_TARGET: u64 = 0x0534_DBA0;
const RVA_SKIN_MTX_MP_CS_1: u64 = 0x039E_31E8;
const RVA_SKIN_MTX_MP_CS_2: u64 = 0x039E_3254;
const RVA_SKIN_MTX_MP_CS_3: u64 = 0x003B_1A18;
const RVA_SKIN_MTX_MP_CS_4: u64 = 0x003B_1D47;
const RVA_SKIN_MTX_MP_CS_5: u64 = 0x0133_A798;
const RVA_SKIN_MTX_MP_ORIG_TARGET: u64 = 0x0534_D620;
const RVA_SKIN_MTX_PED_CALLSITE: u64 = 0x035A_C160;
const RVA_SKIN_MTX_PED_ORIG_TARGET: u64 = 0x0355_B170;

thread_local! {
    /// Re-entrancy guard (exact port of `IN_BODY_SKEL_WRAP` in `GotTwoApples-public/src/hook.rs`):
    /// `0x0355B170` (`Ped`) internally calls `0x0534D620` / `0x0534DBA0` / `0x04E333F0` on the
    /// same thread, so nested calls see the already-overwritten `obj_base` once without
    /// double-saving or deadlocking on `skel_spin`.
    static IN_POSE_WRAP: Cell<bool> = const { Cell::new(false) };
}

/// Snapshot of atomic hook-hit & unmatched-call counters for Check W4 and 5-second mirror telemetry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkinMtxHitStats {
    pub copy_hits_ped: u64,
    pub copy_hits_base: u64,
    pub copy_hits_lod: u64,
    pub copy_hits_mp_3x4: u64,
    pub copy_hits_mp_dq: u64,
    /// Copy matches routed via a secondary `crSkeleton*` alias (`matched_skel != primary anim_skel`,
    /// e.g. `CPed::GetSkeleton()` / `fragInst` cloth uploaders).
    pub copy_alias_hits: u64,
    pub local_hits_ped: u64,
    pub applied_calls: u64,
    pub last_applied_bones: u32,
    pub last_remap_len: u32,
    /// Unmatched hook calls observed while at least one copy slot is active.
    pub unmatched_ped: u64,
    pub unmatched_base: u64,
    pub unmatched_lod: u64,
    pub unmatched_mp_3x4: u64,
    pub unmatched_mp_dq: u64,
    /// Unmatched `Base`/`Lod`/`Mp` calls whose `skel->part0` matched an active copy slot's `part0`
    /// (diagnostic signal for same-model peds or any undiscovered copy sub-skeleton).
    pub unmatched_same_part0: u64,
}

impl SkinMtxHitStats {
    pub fn delta_since(self, prev: Self) -> Self {
        Self {
            copy_hits_ped: self.copy_hits_ped.saturating_sub(prev.copy_hits_ped),
            copy_hits_base: self.copy_hits_base.saturating_sub(prev.copy_hits_base),
            copy_hits_lod: self.copy_hits_lod.saturating_sub(prev.copy_hits_lod),
            copy_hits_mp_3x4: self.copy_hits_mp_3x4.saturating_sub(prev.copy_hits_mp_3x4),
            copy_hits_mp_dq: self.copy_hits_mp_dq.saturating_sub(prev.copy_hits_mp_dq),
            copy_alias_hits: self.copy_alias_hits.saturating_sub(prev.copy_alias_hits),
            local_hits_ped: self.local_hits_ped.saturating_sub(prev.local_hits_ped),
            applied_calls: self.applied_calls.saturating_sub(prev.applied_calls),
            last_applied_bones: self.last_applied_bones,
            last_remap_len: self.last_remap_len,
            unmatched_ped: self.unmatched_ped.saturating_sub(prev.unmatched_ped),
            unmatched_base: self.unmatched_base.saturating_sub(prev.unmatched_base),
            unmatched_lod: self.unmatched_lod.saturating_sub(prev.unmatched_lod),
            unmatched_mp_3x4: self.unmatched_mp_3x4.saturating_sub(prev.unmatched_mp_3x4),
            unmatched_mp_dq: self.unmatched_mp_dq.saturating_sub(prev.unmatched_mp_dq),
            unmatched_same_part0: self
                .unmatched_same_part0
                .saturating_sub(prev.unmatched_same_part0),
        }
    }
}

/// One coalesced unmatched `skin_mtx_*` call sample collected lock-free on worker threads for the
/// 5-second diagnostic summary (`group`, `skel`, bone count, `count`, `remap` pointer/length).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnmatchedCallSample {
    pub group_id: u32,
    pub is_dq: bool,
    pub skel: u64,
    pub part0: u64,
    pub total_bones: i32,
    pub count: u32,
    pub remap_ptr: u64,
    pub same_part0_as_copy: bool,
    pub hits: u64,
}

impl UnmatchedCallSample {
    pub const fn group_label(&self) -> &'static str {
        match (self.group_id, self.is_dq) {
            (0, _) => "Base",
            (1, _) => "Lod",
            (2, false) => "Mp3x4",
            (2, true) => "MpDq",
            (3, _) => "Ped",
            _ => "?",
        }
    }
}

struct UnmatchedSampleTable {
    spin: AtomicBool,
    len: UnsafeCell<usize>,
    entries: UnsafeCell<[UnmatchedCallSample; MAX_UNMATCHED_SAMPLES]>,
}

unsafe impl Sync for UnmatchedSampleTable {}

impl UnmatchedSampleTable {
    fn new() -> Self {
        Self {
            spin: AtomicBool::new(false),
            len: UnsafeCell::new(0),
            entries: UnsafeCell::new([UnmatchedCallSample::default(); MAX_UNMATCHED_SAMPLES]),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &self,
        group_id: u32,
        is_dq: bool,
        skel: u64,
        part0: u64,
        total_bones: i32,
        count: u32,
        remap_ptr: u64,
        same_part0_as_copy: bool,
    ) {
        if self
            .spin
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        // SAFETY: exclusive access under `spin` try-lock.
        unsafe {
            let len = &mut *self.len.get();
            let arr = &mut *self.entries.get();
            for entry in arr.iter_mut().take(*len) {
                if entry.group_id == group_id && entry.is_dq == is_dq && entry.skel == skel {
                    entry.hits = entry.hits.saturating_add(1);
                    entry.count = entry.count.max(count);
                    if remap_ptr != 0 {
                        entry.remap_ptr = remap_ptr;
                    }
                    entry.same_part0_as_copy |= same_part0_as_copy;
                    if total_bones > 0 {
                        entry.total_bones = total_bones;
                    }
                    self.spin.store(false, Ordering::Release);
                    return;
                }
            }
            let sample = UnmatchedCallSample {
                group_id,
                is_dq,
                skel,
                part0,
                total_bones,
                count,
                remap_ptr,
                same_part0_as_copy,
                hits: 1,
            };
            if *len < MAX_UNMATCHED_SAMPLES {
                arr[*len] = sample;
                *len += 1;
            } else if same_part0_as_copy {
                // Prefer keeping same-part0 samples over unrelated ambient peds.
                if let Some(evict) = arr.iter_mut().find(|e| !e.same_part0_as_copy) {
                    *evict = sample;
                }
            }
        }
        self.spin.store(false, Ordering::Release);
    }

    fn take_sorted(&self) -> Vec<UnmatchedCallSample> {
        while self
            .spin
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
        // SAFETY: exclusive access under `spin`.
        let mut out = unsafe {
            let len = &mut *self.len.get();
            let arr = &*self.entries.get();
            let v = arr[..*len].to_vec();
            *len = 0;
            v
        };
        self.spin.store(false, Ordering::Release);
        out.sort_by(|a, b| {
            b.same_part0_as_copy
                .cmp(&a.same_part0_as_copy)
                .then_with(|| b.hits.cmp(&a.hits))
        });
        out
    }
}

/// Which pose reconstruction path a [`PreparedPoseFrame`] carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PreparedPoseMode {
    /// Cross-model / network canonical 51-bone palette (`DirectLocal` or `RestNormalized`).
    #[default]
    Canonical,
    /// Exact same-model full-`part0` local rotations + copy local translations + full hierarchy FK.
    ExactLocal,
}

/// Pre-computed pose + topological propagation table published on `MainTick` into one
/// buffer of a copy's 3-slot triple buffer.
#[derive(Clone)]
struct PreparedPoseFrame {
    mode: PreparedPoseMode,
    topo_gen: u64,
    expected_part0_bones: i32,
    blend_weight: f32,
    recon: ReconstructedCanonical,
    exact: LocalPoseFrame,
    entries: Vec<TopoBoneEntry>,
}

impl Default for PreparedPoseFrame {
    fn default() -> Self {
        Self {
            mode: PreparedPoseMode::Canonical,
            topo_gen: 0,
            expected_part0_bones: 0,
            blend_weight: 0.0,
            recon: ReconstructedCanonical::default(),
            exact: LocalPoseFrame::default(),
            entries: Vec::new(),
        }
    }
}

/// Heap-owned per-copy scratch & save buffer (keeps RAGE skinning worker stacks tiny).
struct PoseWorkerScratch {
    orig_q: [Quat; MAX_SKELETON_BONES],
    orig_pos: [Vec3; MAX_SKELETON_BONES],
    new_q: [Quat; MAX_SKELETON_BONES],
    new_pos: [Vec3; MAX_SKELETON_BONES],
    valid: [bool; MAX_SKELETON_BONES],
    slot_idx: [u16; MAX_SKELETON_BONES],
    saved_count: usize,
    saved_ptr: [usize; MAX_SKELETON_BONES],
    saved_q: [Quat; MAX_SKELETON_BONES],
    saved_pos: [Vec3; MAX_SKELETON_BONES],
}

impl PoseWorkerScratch {
    fn new() -> Box<Self> {
        // Heap-allocate directly to avoid blowing main/init stack during initialization.
        Box::new(Self {
            orig_q: [QUAT_IDENTITY; MAX_SKELETON_BONES],
            orig_pos: [[0.0; 3]; MAX_SKELETON_BONES],
            new_q: [QUAT_IDENTITY; MAX_SKELETON_BONES],
            new_pos: [[0.0; 3]; MAX_SKELETON_BONES],
            valid: [false; MAX_SKELETON_BONES],
            slot_idx: [0; MAX_SKELETON_BONES],
            saved_count: 0,
            saved_ptr: [0; MAX_SKELETON_BONES],
            saved_q: [QUAT_IDENTITY; MAX_SKELETON_BONES],
            saved_pos: [[0.0; 3]; MAX_SKELETON_BONES],
        })
    }
}

/// One copy ped's lock-free triple-buffered override slot.
struct PoseCopySlot {
    active: AtomicBool,
    ped: AtomicU64,
    /// Primary `crSkeleton*` (`anim_skel`).
    skel: AtomicU64,
    /// All registered `crSkeleton*` aliases for this copy ped (`skels[0] == primary`,
    /// `skels[1..skel_count]` = `CPed::GetSkeleton()` / `fragInst` / cloth aliases).
    skels: [AtomicU64; MAX_SLOT_SKELS],
    skel_count: AtomicUsize,
    /// Copy ped's `part0` (`crSkeletonData*`) pointer for diagnostic `same_part0` tagging ONLY.
    part0_ptr: AtomicU64,
    in_flight: AtomicU32,
    skel_spin: AtomicBool,
    /// Index (`0..3`) of the latest published [`PreparedPoseFrame`].
    published_idx: AtomicUsize,
    /// Next writer index (`0..3`) owned exclusively by `MainTick`.
    next_write_idx: AtomicUsize,
    frames: [UnsafeCell<PreparedPoseFrame>; 3],
    /// Lazily allocated only for slots that are actually activated (zero RAM waste for unused slots).
    scratch: UnsafeCell<Option<Box<PoseWorkerScratch>>>,
}

unsafe impl Sync for PoseCopySlot {}

impl PoseCopySlot {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            ped: AtomicU64::new(0),
            skel: AtomicU64::new(0),
            skels: std::array::from_fn(|_| AtomicU64::new(0)),
            skel_count: AtomicUsize::new(0),
            part0_ptr: AtomicU64::new(0),
            in_flight: AtomicU32::new(0),
            skel_spin: AtomicBool::new(false),
            published_idx: AtomicUsize::new(0),
            next_write_idx: AtomicUsize::new(1),
            frames: [
                UnsafeCell::new(PreparedPoseFrame::default()),
                UnsafeCell::new(PreparedPoseFrame::default()),
                UnsafeCell::new(PreparedPoseFrame::default()),
            ],
            scratch: UnsafeCell::new(None),
        }
    }

    #[inline]
    fn acquire_spin(&self) {
        while self
            .skel_spin
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
    }

    #[inline]
    fn release_spin(&self) {
        self.skel_spin.store(false, Ordering::Release);
    }
}

/// Tear-free post-animation canonical snapshot of the local player captured directly inside
/// `skin_mtx_ped_callsite` (`0x035AC160`) before GPU upload (used for Phase 1 mirror AND Check R4).
#[derive(Clone, Copy, Debug)]
pub struct LocalSkinSnapshot {
    pub seq: u64,
    pub skel: u64,
    pub total_bones: i32,
    pub n_slots: i32,
    /// Canonical palette transforms (`0..PALETTE_LEN`), valid when bit `k` is set in `valid_mask`.
    pub palette_bones: [BoneTransform; PALETTE_LEN],
    pub valid_mask: u64,
}

impl Default for LocalSkinSnapshot {
    fn default() -> Self {
        Self {
            seq: 0,
            skel: 0,
            total_bones: 0,
            n_slots: 0,
            palette_bones: [BoneTransform::default(); PALETTE_LEN],
            valid_mask: 0,
        }
    }
}

/// Lock-free double-buffered local-player pose capture state (written inside `skin_mtx_ped`,
/// read on `MainTick`).
struct LocalCaptureState {
    ped: AtomicU64,
    skel: AtomicU64,
    expected_n_bones: AtomicU32,
    expected_n_slots: AtomicU32,
    /// Canonical `palette_bone_idx` published by `MainTick` (`-1` when absent).
    palette_bone_idx: [std::sync::atomic::AtomicI32; PALETTE_LEN],
    write_spin: AtomicBool,
    published_idx: AtomicUsize,
    seq: AtomicU64,
    bufs: [UnsafeCell<LocalSkinSnapshot>; 2],
}

unsafe impl Sync for LocalCaptureState {}

impl LocalCaptureState {
    fn new() -> Self {
        Self {
            ped: AtomicU64::new(0),
            skel: AtomicU64::new(0),
            expected_n_bones: AtomicU32::new(0),
            expected_n_slots: AtomicU32::new(0),
            palette_bone_idx: std::array::from_fn(|_| std::sync::atomic::AtomicI32::new(-1)),
            write_spin: AtomicBool::new(false),
            published_idx: AtomicUsize::new(0),
            seq: AtomicU64::new(0),
            bufs: [
                UnsafeCell::new(LocalSkinSnapshot::default()),
                UnsafeCell::new(LocalSkinSnapshot::default()),
            ],
        }
    }
}

/// Shared runtime engine driving the 4 `skin_mtx_*` HookHub wrapper callbacks.
pub struct PoseHookEngine {
    active_copy_count: AtomicU32,
    /// Bitmask of allocated network copy slots (bit 0 reserved for Phase 1 mirror; bits `1..32`
    /// allocated dynamically to networked remote player copies).
    network_slot_mask: AtomicU32,
    slots: Box<[PoseCopySlot; MAX_POSE_COPIES]>,
    local_cap: LocalCaptureState,
    // Check W4 & periodic diagnostic hit counters.
    copy_hits_ped: AtomicU64,
    copy_hits_base: AtomicU64,
    copy_hits_lod: AtomicU64,
    copy_hits_mp_3x4: AtomicU64,
    copy_hits_mp_dq: AtomicU64,
    copy_alias_hits: AtomicU64,
    local_hits_ped: AtomicU64,
    applied_calls: AtomicU64,
    last_applied_bones: AtomicU32,
    last_remap_len: AtomicU32,
    unmatched_ped: AtomicU64,
    unmatched_base: AtomicU64,
    unmatched_lod: AtomicU64,
    unmatched_mp_3x4: AtomicU64,
    unmatched_mp_dq: AtomicU64,
    unmatched_same_part0: AtomicU64,
    unmatched_samples: UnmatchedSampleTable,
}

impl PoseHookEngine {
    pub fn new() -> Arc<Self> {
        let slots: Vec<PoseCopySlot> = (0..MAX_POSE_COPIES).map(|_| PoseCopySlot::new()).collect();
        let slots_arr: Box<[PoseCopySlot; MAX_POSE_COPIES]> = slots
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!());
        Arc::new(Self {
            active_copy_count: AtomicU32::new(0),
            network_slot_mask: AtomicU32::new(0),
            slots: slots_arr,
            local_cap: LocalCaptureState::new(),
            copy_hits_ped: AtomicU64::new(0),
            copy_hits_base: AtomicU64::new(0),
            copy_hits_lod: AtomicU64::new(0),
            copy_hits_mp_3x4: AtomicU64::new(0),
            copy_hits_mp_dq: AtomicU64::new(0),
            copy_alias_hits: AtomicU64::new(0),
            local_hits_ped: AtomicU64::new(0),
            applied_calls: AtomicU64::new(0),
            last_applied_bones: AtomicU32::new(0),
            last_remap_len: AtomicU32::new(0),
            unmatched_ped: AtomicU64::new(0),
            unmatched_base: AtomicU64::new(0),
            unmatched_lod: AtomicU64::new(0),
            unmatched_mp_3x4: AtomicU64::new(0),
            unmatched_mp_dq: AtomicU64::new(0),
            unmatched_same_part0: AtomicU64::new(0),
            unmatched_samples: UnmatchedSampleTable::new(),
        })
    }

    /// Current number of active pose-driven copy slots (`0` on idle fast path).
    #[inline]
    pub fn active_copy_count(&self) -> u32 {
        self.active_copy_count.load(Ordering::Relaxed)
    }

    /// Cumulative `skin_mtx_*` upload calls where a copy pose overwrite was applied.
    #[inline]
    pub fn applied_calls(&self) -> u64 {
        self.applied_calls.load(Ordering::Relaxed)
    }

    /// Cumulative matched copy hits across all 4 `skin_mtx_*` hook groups.
    #[inline]
    pub fn total_copy_skin_hits(&self) -> u64 {
        self.copy_hits_ped.load(Ordering::Relaxed)
            + self.copy_hits_base.load(Ordering::Relaxed)
            + self.copy_hits_lod.load(Ordering::Relaxed)
            + self.copy_hits_mp_3x4.load(Ordering::Relaxed)
            + self.copy_hits_mp_dq.load(Ordering::Relaxed)
    }

    /// Allocates an exclusive copy slot (`1..MAX_POSE_COPIES`; slot `0` stays reserved for the
    /// Phase 1 local mirror ped) for a networked remote player copy.
    pub fn alloc_network_slot(&self) -> Option<usize> {
        let mut cur = self.network_slot_mask.load(Ordering::Acquire);
        loop {
            let mut chosen = None;
            for idx in 1..MAX_POSE_COPIES {
                let bit = 1u32 << idx;
                if (cur & bit) == 0 {
                    chosen = Some((idx, cur | bit));
                    break;
                }
            }
            let (idx, next) = chosen?;
            match self.network_slot_mask.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(idx),
                Err(actual) => cur = actual,
            }
        }
    }

    /// Unregisters a previously allocated networked copy slot (waiting for `in_flight == 0`) and
    /// returns it to the free pool.
    pub fn release_network_slot(&self, slot_idx: usize) {
        if slot_idx == 0 || slot_idx >= MAX_POSE_COPIES {
            return;
        }
        self.unregister_copy_slot(slot_idx);
        let bit = 1u32 << slot_idx;
        self.network_slot_mask.fetch_and(!bit, Ordering::AcqRel);
    }

    /// Reads a snapshot of all per-hook hit and unmatched counters (Check W4 + 5 s telemetry).
    pub fn hit_stats(&self) -> SkinMtxHitStats {
        SkinMtxHitStats {
            copy_hits_ped: self.copy_hits_ped.load(Ordering::Relaxed),
            copy_hits_base: self.copy_hits_base.load(Ordering::Relaxed),
            copy_hits_lod: self.copy_hits_lod.load(Ordering::Relaxed),
            copy_hits_mp_3x4: self.copy_hits_mp_3x4.load(Ordering::Relaxed),
            copy_hits_mp_dq: self.copy_hits_mp_dq.load(Ordering::Relaxed),
            copy_alias_hits: self.copy_alias_hits.load(Ordering::Relaxed),
            local_hits_ped: self.local_hits_ped.load(Ordering::Relaxed),
            applied_calls: self.applied_calls.load(Ordering::Relaxed),
            last_applied_bones: self.last_applied_bones.load(Ordering::Relaxed),
            last_remap_len: self.last_remap_len.load(Ordering::Relaxed),
            unmatched_ped: self.unmatched_ped.load(Ordering::Relaxed),
            unmatched_base: self.unmatched_base.load(Ordering::Relaxed),
            unmatched_lod: self.unmatched_lod.load(Ordering::Relaxed),
            unmatched_mp_3x4: self.unmatched_mp_3x4.load(Ordering::Relaxed),
            unmatched_mp_dq: self.unmatched_mp_dq.load(Ordering::Relaxed),
            unmatched_same_part0: self.unmatched_same_part0.load(Ordering::Relaxed),
        }
    }

    /// Drains and returns the coalesced unmatched `skin_mtx_*` samples collected since the last
    /// drain, sorted with `same_part0_as_copy` entries first, then highest hit count.
    pub fn take_unmatched_samples(&self) -> Vec<UnmatchedCallSample> {
        self.unmatched_samples.take_sorted()
    }

    /// Registers all live `crSkeleton*` aliases belonging to copy slot `slot_idx` (e.g. primary
    /// `anim_skel` plus `CPed::GetSkeleton()` / `fragInst` cloth skeletons) and its `part0` pointer
    /// (used for unmatched diagnostics only). Must be called from `MainTick`.
    pub fn set_slot_skels(&self, slot_idx: usize, skels: &[u64], part0_ptr: u64) {
        if slot_idx >= MAX_POSE_COPIES {
            return;
        }
        let slot = &self.slots[slot_idx];
        let mut dedup = [0u64; MAX_SLOT_SKELS];
        let mut count = 0usize;
        for &s in skels {
            if (s as usize) >= USER_MIN_ADDR
                && count < MAX_SLOT_SKELS
                && !dedup[..count].contains(&s)
            {
                dedup[count] = s;
                count += 1;
            }
        }
        for (i, dst) in slot.skels.iter().enumerate() {
            dst.store(dedup[i], Ordering::Release);
        }
        slot.skel_count.store(count, Ordering::Release);
        slot.part0_ptr.store(part0_ptr, Ordering::Release);
        if count > 0 {
            slot.skel.store(dedup[0], Ordering::Release);
        }
    }

    /// Configures local-player snapshot capture inside `skin_mtx_ped_callsite` (`0x035AC160`).
    /// Pass `ped = 0` to disable capture.
    pub fn set_local_capture_target(
        &self,
        ped: u64,
        skel: u64,
        total_bones: i32,
        n_slots: i32,
        palette_bone_idx: &[i16; PALETTE_LEN],
    ) {
        if ped == 0 || skel == 0 {
            self.local_cap.ped.store(0, Ordering::Release);
            self.local_cap.skel.store(0, Ordering::Release);
            return;
        }
        // Only rewrite bone index table if skel/counts changed.
        let prev_skel = self.local_cap.skel.load(Ordering::Relaxed);
        let prev_nb = self.local_cap.expected_n_bones.load(Ordering::Relaxed);
        let prev_ns = self.local_cap.expected_n_slots.load(Ordering::Relaxed);
        if prev_skel != skel || prev_nb != total_bones as u32 || prev_ns != n_slots as u32 {
            for (k, &b_idx) in palette_bone_idx.iter().enumerate() {
                self.local_cap.palette_bone_idx[k].store(i32::from(b_idx), Ordering::Relaxed);
            }
            self.local_cap
                .expected_n_bones
                .store(total_bones.max(0) as u32, Ordering::Relaxed);
            self.local_cap
                .expected_n_slots
                .store(n_slots.max(0) as u32, Ordering::Relaxed);
            self.local_cap.skel.store(skel, Ordering::Release);
        }
        self.local_cap.ped.store(ped, Ordering::Release);
    }

    /// Reads the latest tear-free local-player snapshot captured by `skin_mtx_ped_callsite`.
    pub fn latest_local_snapshot(&self) -> Option<LocalSkinSnapshot> {
        let seq = self.local_cap.seq.load(Ordering::Acquire);
        if seq == 0 {
            return None;
        }
        let idx = self.local_cap.published_idx.load(Ordering::Acquire) & 1;
        // SAFETY: writer only mutates the non-published buffer (`1 - published_idx`) while
        // `published_idx` is flipped after Release; copy is small and bounded.
        let snap = unsafe { *self.local_cap.bufs[idx].get() };
        (snap.seq != 0 && snap.valid_mask != 0).then_some(snap)
    }

    /// Publishes a copy ped's pre-computed canonical pose (cross-model / network path) into slot
    /// `slot_idx` (`0..MAX_POSE_COPIES`) using lock-free triple buffering. Must be called
    /// exclusively from `MainTick`.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_copy_pose(
        &self,
        slot_idx: usize,
        ped: u64,
        skel: u64,
        topo_gen: u64,
        bind: &SkeletonBindModel,
        recon: ReconstructedCanonical,
        blend_weight: f32,
    ) {
        if slot_idx >= MAX_POSE_COPIES || ped == 0 || skel == 0 {
            return;
        }
        let slot = &self.slots[slot_idx];
        self.ensure_slot_scratch(slot);

        let w_idx = self.pick_write_buf(slot);
        // SAFETY: `MainTick` is the sole writer, and workers only read `published_idx` (never `w_idx`).
        unsafe {
            let dst = &mut *slot.frames[w_idx].get();
            let need_topo = dst.topo_gen != topo_gen || dst.mode != PreparedPoseMode::Canonical;
            dst.mode = PreparedPoseMode::Canonical;
            dst.expected_part0_bones = bind.part0_bones as i32;
            dst.blend_weight = blend_weight;
            dst.recon = recon;
            if need_topo {
                dst.entries.clear();
                dst.entries.extend_from_slice(&bind.topo_entries);
                dst.topo_gen = topo_gen;
            }
        }
        self.commit_slot_publish(slot, w_idx, ped, skel);
    }

    /// Publishes an exact same-model full-`part0` local-rotation pose into slot `slot_idx`
    /// (`0..MAX_POSE_COPIES`) using lock-free triple buffering (zero steady-state heap allocs).
    /// Must be called exclusively from `MainTick`.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_exact_local_pose(
        &self,
        slot_idx: usize,
        ped: u64,
        skel: u64,
        topo_gen: u64,
        bind: &SkeletonBindModel,
        local_pose: &LocalPoseFrame,
        blend_weight: f32,
    ) {
        if slot_idx >= MAX_POSE_COPIES || ped == 0 || skel == 0 {
            return;
        }
        let slot = &self.slots[slot_idx];
        self.ensure_slot_scratch(slot);

        let w_idx = self.pick_write_buf(slot);
        // SAFETY: `MainTick` is the sole writer, and workers only read `published_idx` (never `w_idx`).
        unsafe {
            let dst = &mut *slot.frames[w_idx].get();
            let need_topo = dst.topo_gen != topo_gen || dst.mode != PreparedPoseMode::ExactLocal;
            dst.mode = PreparedPoseMode::ExactLocal;
            dst.expected_part0_bones = bind.part0_bones as i32;
            dst.blend_weight = blend_weight;
            local_pose.copy_into(&mut dst.exact);
            if need_topo {
                dst.entries.clear();
                dst.entries.extend_from_slice(&bind.full_topo_entries);
                dst.topo_gen = topo_gen;
            }
        }
        self.commit_slot_publish(slot, w_idx, ped, skel);
    }

    fn ensure_slot_scratch(&self, slot: &PoseCopySlot) {
        if !slot.active.load(Ordering::Acquire) {
            slot.acquire_spin();
            unsafe {
                let sc = &mut *slot.scratch.get();
                if sc.is_none() {
                    *sc = Some(PoseWorkerScratch::new());
                }
            }
            slot.release_spin();
        }
    }

    #[inline]
    fn pick_write_buf(&self, slot: &PoseCopySlot) -> usize {
        let pub_idx = slot.published_idx.load(Ordering::Acquire) % 3;
        let mut w_idx = slot.next_write_idx.load(Ordering::Relaxed) % 3;
        if w_idx == pub_idx {
            w_idx = (w_idx + 1) % 3;
        }
        w_idx
    }

    #[inline]
    fn commit_slot_publish(&self, slot: &PoseCopySlot, w_idx: usize, ped: u64, skel: u64) {
        slot.published_idx.store(w_idx, Ordering::Release);
        slot.next_write_idx.store((w_idx + 1) % 3, Ordering::Relaxed);
        slot.ped.store(ped, Ordering::Release);
        slot.skel.store(skel, Ordering::Release);
        let cur_count = slot.skel_count.load(Ordering::Acquire);
        if cur_count == 0 {
            slot.skels[0].store(skel, Ordering::Release);
            slot.skel_count.store(1, Ordering::Release);
        } else if slot.skels[0].load(Ordering::Acquire) != skel {
            slot.skels[0].store(skel, Ordering::Release);
        }
        if !slot.active.swap(true, Ordering::AcqRel) {
            self.active_copy_count.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Unregisters copy slot `slot_idx` and waits for any in-flight skinning worker on that slot
    /// to finish restoring `obj_base` (`in_flight == 0 && !skel_spin`).
    ///
    /// MUST be called BEFORE despawning, model-swapping, or mutating outfits on the copy ped!
    pub fn unregister_copy_slot(&self, slot_idx: usize) {
        if slot_idx >= MAX_POSE_COPIES {
            return;
        }
        let slot = &self.slots[slot_idx];
        let was_active = slot.active.swap(false, Ordering::AcqRel);
        slot.ped.store(0, Ordering::Release);
        slot.skel.store(0, Ordering::Release);
        slot.skel_count.store(0, Ordering::Release);
        slot.part0_ptr.store(0, Ordering::Release);
        for s in &slot.skels {
            s.store(0, Ordering::Release);
        }
        if was_active {
            self.active_copy_count.fetch_sub(1, Ordering::AcqRel);
        }
        let mut spins = 0u32;
        while slot.in_flight.load(Ordering::Acquire) != 0
            || slot.skel_spin.load(Ordering::Acquire)
        {
            spins = spins.saturating_add(1);
            if spins < 64 {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
        // Clear all cached triple-buffered pose frames & topology entries so no stale pre-snap
        // pose or clothing offset can ever survive across a teleport, despawn, or outfit change.
        slot.acquire_spin();
        // SAFETY: `slot.active == false`, `in_flight == 0`, and `skel_spin` is held exclusively.
        unsafe {
            for f in &slot.frames {
                let dst = &mut *f.get();
                dst.topo_gen = 0;
                dst.expected_part0_bones = 0;
                dst.blend_weight = 0.0;
                dst.recon = ReconstructedCanonical::default();
                dst.exact = LocalPoseFrame::default();
                dst.entries.clear();
            }
        }
        slot.release_spin();
    }

    /// Unregisters all copy slots and disables local capture (used on shutdown).
    pub fn clear_all(&self) {
        self.local_cap.ped.store(0, Ordering::Release);
        self.local_cap.skel.store(0, Ordering::Release);
        for i in 0..MAX_POSE_COPIES {
            if self.slots[i].active.load(Ordering::Acquire) {
                self.unregister_copy_slot(i);
            }
        }
    }

    /// Captures the local player's canonical bones inside `skin_mtx_ped_callsite` (`0x035AC160`).
    fn capture_local_from_ped_hook(&self, ped: u64) {
        if ped == 0 || ped != self.local_cap.ped.load(Ordering::Acquire) {
            return;
        }
        self.local_hits_ped.fetch_add(1, Ordering::Relaxed);
        let skel = self.local_cap.skel.load(Ordering::Acquire);
        if (skel as usize) < USER_MIN_ADDR {
            return;
        }
        // Try-lock so we never stall a skinning thread if two calls ever overlap.
        if self
            .local_cap
            .write_spin
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let exp_nb = self.local_cap.expected_n_bones.load(Ordering::Relaxed) as i32;
        let exp_ns = self.local_cap.expected_n_slots.load(Ordering::Relaxed) as i32;
        let buf = veh_read::<u64>((skel + OFF_SKEL_BUF) as usize).unwrap_or(0) as usize;
        let n_bones = veh_read::<i32>((skel + OFF_SKEL_TOTAL_BONES) as usize).unwrap_or(0);
        let n_slots = veh_read::<i32>((skel + OFF_SKEL_N_SLOTS) as usize).unwrap_or(0);

        if buf >= USER_MIN_ADDR
            && n_bones > 0
            && n_bones == exp_nb
            && n_slots > 0
            && n_slots == exp_ns
            && n_slots <= 4096
        {
            let ns = n_slots as usize;
            let obj_base = buf + (ns + 1) * TRS_STRIDE;
            let map_base = buf + ns * 0x60 + TRS_STRIDE;

            let next_idx = 1 - (self.local_cap.published_idx.load(Ordering::Relaxed) & 1);
            let next_seq = self.local_cap.seq.load(Ordering::Relaxed).wrapping_add(1);
            let mut valid_mask = 0u64;

            // SAFETY: exclusive writer via `write_spin`; readers read `published_idx != next_idx`.
            unsafe {
                let dst = &mut *self.local_cap.bufs[next_idx].get();
                dst.seq = next_seq;
                dst.skel = skel;
                dst.total_bones = n_bones;
                dst.n_slots = n_slots;
                for k in 0..PALETTE_LEN {
                    let b_idx = self.local_cap.palette_bone_idx[k].load(Ordering::Relaxed);
                    if b_idx < 0 || b_idx >= n_bones {
                        continue;
                    }
                    let slot = *((map_base + (b_idx as usize) * 2) as *const i16);
                    if slot < 0 || (slot as i32) >= n_slots {
                        continue;
                    }
                    let tptr = obj_base + (slot as usize) * TRS_STRIDE;
                    let qptr = tptr as *const f32;
                    let pptr = (tptr + 0x10) as *const f32;
                    let q = [*qptr, *qptr.add(1), *qptr.add(2), *qptr.add(3)];
                    let pos = [*pptr, *pptr.add(1), *pptr.add(2)];
                    if q.iter().chain(&pos).all(|v| v.is_finite()) {
                        dst.palette_bones[k] = BoneTransform {
                            quat: quat_normalize(q),
                            pos,
                        };
                        valid_mask |= 1u64 << k;
                    }
                }
                dst.valid_mask = valid_mask;
            }
            if valid_mask != 0 {
                self.local_cap.published_idx.store(next_idx, Ordering::Release);
                self.local_cap.seq.store(next_seq, Ordering::Release);
            }
        }
        self.local_cap.write_spin.store(false, Ordering::Release);
    }

    fn find_slot_by_ped(&self, ped: u64) -> Option<usize> {
        if ped == 0 || self.active_copy_count.load(Ordering::Relaxed) == 0 {
            return None;
        }
        for i in 0..MAX_POSE_COPIES {
            let s = &self.slots[i];
            if s.active.load(Ordering::Acquire) && s.ped.load(Ordering::Acquire) == ped {
                return Some(i);
            }
        }
        None
    }

    /// Resolves `skel` against every active copy slot's registered `crSkeleton*` set (`anim_skel`
    /// plus `CPed::GetSkeleton()` / `fragInst` aliases). Returns `(slot_idx, is_alias)`.
    fn find_slot_by_skel(&self, skel: u64) -> Option<(usize, bool)> {
        if skel == 0 || self.active_copy_count.load(Ordering::Relaxed) == 0 {
            return None;
        }
        for i in 0..MAX_POSE_COPIES {
            let s = &self.slots[i];
            if !s.active.load(Ordering::Acquire) {
                continue;
            }
            if s.skel.load(Ordering::Acquire) == skel {
                return Some((i, false));
            }
            let cnt = s.skel_count.load(Ordering::Acquire).min(MAX_SLOT_SKELS);
            for k in 0..cnt {
                if s.skels[k].load(Ordering::Acquire) == skel {
                    return Some((i, k > 0));
                }
            }
        }
        None
    }

    fn matches_any_active_copy_part0(&self, part0: u64) -> bool {
        if (part0 as usize) < USER_MIN_ADDR || self.active_copy_count.load(Ordering::Relaxed) == 0
        {
            return false;
        }
        for i in 0..MAX_POSE_COPIES {
            let s = &self.slots[i];
            if s.active.load(Ordering::Acquire) && s.part0_ptr.load(Ordering::Acquire) == part0 {
                return true;
            }
        }
        false
    }

    fn record_unmatched_skel_call(
        &self,
        group_id: u32,
        is_dq: bool,
        skel: u64,
        count: u32,
        remap_ptr: u64,
    ) {
        if self.active_copy_count.load(Ordering::Relaxed) == 0 {
            return;
        }
        match (group_id, is_dq) {
            (0, _) => {
                self.unmatched_base.fetch_add(1, Ordering::Relaxed);
            }
            (1, _) => {
                self.unmatched_lod.fetch_add(1, Ordering::Relaxed);
            }
            (2, false) => {
                self.unmatched_mp_3x4.fetch_add(1, Ordering::Relaxed);
            }
            (2, true) => {
                self.unmatched_mp_dq.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
        let (part0, total_bones) = if (skel as usize) >= USER_MIN_ADDR {
            let p0 = veh_read::<u64>((skel + OFF_SKEL_PART0) as usize).unwrap_or(0);
            let nb = veh_read::<i32>((skel + OFF_SKEL_TOTAL_BONES) as usize).unwrap_or(0);
            (p0, nb)
        } else {
            (0, 0)
        };
        let same_p0 = self.matches_any_active_copy_part0(part0);
        if same_p0 {
            self.unmatched_same_part0.fetch_add(1, Ordering::Relaxed);
        }
        self.unmatched_samples.record(
            group_id,
            is_dq,
            skel,
            part0,
            total_bones,
            count,
            remap_ptr,
            same_p0,
        );
    }

    /// Saves `matched_skel`'s `obj_base`, runs 2-pass topological FK + clothing/sub-bone
    /// propagation (including fallback-bone propagation when `map_base[b] == -1`), and writes the
    /// posed transforms into `matched_skel`'s `obj_base`. Returns `slot_idx + 1` on success (`0` if
    /// skipped).
    fn begin_pose_overwrite(
        &self,
        slot_idx: usize,
        matched_skel: u64,
        remap_count: u32,
    ) -> usize {
        if IN_POSE_WRAP.with(|c| c.get()) {
            return 0;
        }
        let slot = &self.slots[slot_idx];
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        if !slot.active.load(Ordering::Acquire) {
            slot.in_flight.fetch_sub(1, Ordering::AcqRel);
            return 0;
        }

        IN_POSE_WRAP.with(|c| c.set(true));
        slot.acquire_spin();

        let primary_skel = slot.skel.load(Ordering::Acquire);
        let skel = if (matched_skel as usize) >= USER_MIN_ADDR {
            matched_skel
        } else {
            primary_skel
        };
        let is_alias = skel != primary_skel;
        if !slot.active.load(Ordering::Relaxed) || (skel as usize) < USER_MIN_ADDR {
            slot.release_spin();
            IN_POSE_WRAP.with(|c| c.set(false));
            slot.in_flight.fetch_sub(1, Ordering::AcqRel);
            return 0;
        }

        let pub_idx = slot.published_idx.load(Ordering::Acquire) % 3;
        // SAFETY: `skel_spin` serializes concurrent workers on this slot; `published_idx` is
        // immutable while `MainTick` only writes to a different buffer of the 3-slot ring.
        let applied = unsafe {
            let frame = &*slot.frames[pub_idx].get();
            let Some(scratch) = (&mut *slot.scratch.get()).as_deref_mut() else {
                slot.release_spin();
                IN_POSE_WRAP.with(|c| c.set(false));
                slot.in_flight.fetch_sub(1, Ordering::AcqRel);
                return 0;
            };
            scratch.saved_count = 0;

            let buf = veh_read::<u64>((skel + OFF_SKEL_BUF) as usize).unwrap_or(0) as usize;
            let n_bones = veh_read::<i32>((skel + OFF_SKEL_TOTAL_BONES) as usize).unwrap_or(0);
            let n_slots = veh_read::<i32>((skel + OFF_SKEL_N_SLOTS) as usize).unwrap_or(0);
            let min_bones = if is_alias {
                1
            } else {
                frame.expected_part0_bones
            };

            if buf < USER_MIN_ADDR
                || n_bones <= 0
                || n_bones < min_bones
                || n_bones > MAX_SKELETON_BONES as i32
                || n_slots <= 0
                || n_slots > 4096
                || frame.blend_weight <= 0.0
                || frame.entries.is_empty()
            {
                0usize
            } else {
                let ns = n_slots as usize;
                let nb = n_bones as usize;
                let obj_base = buf + (ns + 1) * TRS_STRIDE;
                let map_base = buf + ns * 0x60 + TRS_STRIDE;
                let fallback_base = map_base + nb * 2;
                let count = frame.entries.len().min(MAX_SKELETON_BONES);
                let w = frame.blend_weight.clamp(0.0, 1.0);
                let is_exact = frame.mode == PreparedPoseMode::ExactLocal;

                // Pass 1 (read-only on `obj_base`): compute all transforms cleanly without
                // aliased-slot mutation hazards!
                for i in 0..count {
                    scratch.valid[i] = false;
                    let entry = frame.entries[i];
                    let b_idx = entry.bone_idx as usize;
                    if b_idx >= nb {
                        continue;
                    }
                    let s_raw = *((map_base + b_idx * 2) as *const i16);
                    let (read_su, write_slot) = if s_raw >= 0 && (s_raw as i32) < n_slots {
                        (s_raw as usize, s_raw as u16)
                    } else if s_raw == -1 {
                        // Collapsed bone (`map_base[b] == -1`): mirror `LOD_ORIG` (`0x0534DC50`)
                        // fallback lookup so descendant clothing chains still propagate through `b`
                        // without clobbering the fallback bone's own slot (`u16::MAX` sentinel).
                        let fb = *((fallback_base + b_idx * 2) as *const i16);
                        if fb >= 0 && (fb as usize) < nb {
                            let s_fb = *((map_base + (fb as usize) * 2) as *const i16);
                            if s_fb >= 0 && (s_fb as i32) < n_slots {
                                (s_fb as usize, u16::MAX)
                            } else {
                                continue;
                            }
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    };
                    let tptr = obj_base + read_su * TRS_STRIDE;
                    let qptr = tptr as *const f32;
                    let pptr = (tptr + 0x10) as *const f32;

                    let oq = quat_normalize([*qptr, *qptr.add(1), *qptr.add(2), *qptr.add(3)]);
                    let op = [*pptr, *pptr.add(1), *pptr.add(2)];
                    if !op.iter().all(|v| v.is_finite()) {
                        continue;
                    }
                    scratch.orig_q[i] = oq;
                    scratch.orig_pos[i] = op;
                    scratch.slot_idx[i] = write_slot;

                    let pe = entry.parent_entry;
                    let has_parent = pe >= 0 && (pe as usize) < i && scratch.valid[pe as usize];

                    let (nq, np) = if is_exact {
                        if frame.exact.is_valid(b_idx) {
                            let src_lq = frame.exact.local_quats[b_idx];
                            if has_parent {
                                let pi = pe as usize;
                                let copy_lq =
                                    quat_normalize(quat_mul(quat_conj(scratch.orig_q[pi]), oq));
                                let copy_lp = quat_rot_inv(
                                    scratch.orig_q[pi],
                                    vec3_sub(op, scratch.orig_pos[pi]),
                                );
                                let eff_lq = if w >= 0.999 {
                                    src_lq
                                } else {
                                    quat_nlerp(copy_lq, src_lq, w)
                                };
                                let eff_lp =
                                    if entry.is_pelvis && frame.exact.has_pelvis_local_pos {
                                        if w >= 0.999 {
                                            frame.exact.pelvis_local_pos
                                        } else {
                                            vec3_lerp(copy_lp, frame.exact.pelvis_local_pos, w)
                                        }
                                    } else if frame.exact.is_pos_valid(b_idx) {
                                        let src_lp = frame.exact.local_pos[b_idx];
                                        if w >= 0.999 {
                                            src_lp
                                        } else {
                                            vec3_lerp(copy_lp, src_lp, w)
                                        }
                                    } else {
                                        copy_lp
                                    };
                                (
                                    quat_normalize(quat_mul(scratch.new_q[pi], eff_lq)),
                                    vec3_add(
                                        scratch.new_pos[pi],
                                        quat_rot(scratch.new_q[pi], eff_lp),
                                    ),
                                )
                            } else {
                                let q = if w >= 0.999 {
                                    src_lq
                                } else {
                                    quat_nlerp(oq, src_lq, w)
                                };
                                let p = if entry.is_root && frame.exact.has_root_pos {
                                    if w >= 0.999 {
                                        frame.exact.root_pos
                                    } else {
                                        vec3_lerp(op, frame.exact.root_pos, w)
                                    }
                                } else if entry.is_pelvis && frame.exact.has_pelvis_local_pos {
                                    if w >= 0.999 {
                                        frame.exact.pelvis_pos
                                    } else {
                                        vec3_lerp(op, frame.exact.pelvis_pos, w)
                                    }
                                } else if frame.exact.is_pos_valid(b_idx) {
                                    let src_rp = frame.exact.local_pos[b_idx];
                                    if w >= 0.999 {
                                        src_rp
                                    } else {
                                        vec3_lerp(op, src_rp, w)
                                    }
                                } else {
                                    op
                                };
                                (q, p)
                            }
                        } else if has_parent {
                            let pi = pe as usize;
                            // Unmatched bone (including unmatched MetaPed clothing parts):
                            // rigid-follow of the parent/attach bone's LIVE pose, with bind
                            // fallback if live cloth offset is exploded (> MAX_LIVE_CLOTH_BONE_OFFSET_M).
                            let (copy_lq, copy_lp) = if entry.is_clothing {
                                live_clothing_rel_or_bind(
                                    &entry,
                                    scratch.orig_q[pi],
                                    scratch.orig_pos[pi],
                                    oq,
                                    op,
                                )
                            } else {
                                (
                                    quat_mul(quat_conj(scratch.orig_q[pi]), oq),
                                    quat_rot_inv(
                                        scratch.orig_q[pi],
                                        vec3_sub(op, scratch.orig_pos[pi]),
                                    ),
                                )
                            };
                            (
                                quat_normalize(quat_mul(scratch.new_q[pi], copy_lq)),
                                vec3_add(
                                    scratch.new_pos[pi],
                                    quat_rot(scratch.new_q[pi], copy_lp),
                                ),
                            )
                        } else {
                            (oq, op)
                        }
                    } else if entry.palette_idx >= 0
                        && (frame.recon.valid_mask & (1u64 << (entry.palette_idx as usize))) != 0
                    {
                        let target_q = frame.recon.q_obj[entry.palette_idx as usize];
                        let q = if w >= 0.999 {
                            target_q
                        } else {
                            quat_nlerp(oq, target_q, w)
                        };
                        let p = if entry.is_root && frame.recon.has_root_pos {
                            if w >= 0.999 {
                                frame.recon.root_pos
                            } else {
                                vec3_lerp(op, frame.recon.root_pos, w)
                            }
                        } else if entry.is_pelvis {
                            if w >= 0.999 {
                                frame.recon.pelvis_pos
                            } else {
                                vec3_lerp(op, frame.recon.pelvis_pos, w)
                            }
                        } else if has_parent {
                            let pi = pe as usize;
                            let v_rel = quat_rot_inv(
                                scratch.orig_q[pi],
                                vec3_sub(op, scratch.orig_pos[pi]),
                            );
                            vec3_add(scratch.new_pos[pi], quat_rot(scratch.new_q[pi], v_rel))
                        } else {
                            op
                        };
                        (q, p)
                    } else if has_parent {
                        let pi = pe as usize;
                        let (q_rel, v_rel) = if entry.is_clothing {
                            // Unmatched clothing sub-skeleton bone: rigid-follow of the attach
                            // bone's LIVE pose (never freeze cloth at bind pose), with bind
                            // fallback if live cloth offset is exploded across a teleport.
                            live_clothing_rel_or_bind(
                                &entry,
                                scratch.orig_q[pi],
                                scratch.orig_pos[pi],
                                oq,
                                op,
                            )
                        } else if frame.recon.mode == RetargetMode::RestNormalized
                            && entry.has_valid_bind
                        {
                            let live_v = quat_rot_inv(
                                scratch.orig_q[pi],
                                vec3_sub(op, scratch.orig_pos[pi]),
                            );
                            (entry.q_bind_local, live_v)
                        } else {
                            let live_q = quat_mul(quat_conj(scratch.orig_q[pi]), oq);
                            let live_v = quat_rot_inv(
                                scratch.orig_q[pi],
                                vec3_sub(op, scratch.orig_pos[pi]),
                            );
                            (live_q, live_v)
                        };
                        (
                            quat_normalize(quat_mul(scratch.new_q[pi], q_rel)),
                            vec3_add(scratch.new_pos[pi], quat_rot(scratch.new_q[pi], v_rel)),
                        )
                    } else {
                        (oq, op)
                    };

                    scratch.new_q[i] = nq;
                    scratch.new_pos[i] = np;
                    scratch.valid[i] = true;
                }

                // Pass 2: deduplicate by transform `slot` (first/shallowest bone wins), save
                // original `(quat, pos)`, and overwrite `obj_base[slot]`.
                let mut slot_seen = [0u64; 64];
                let mut saved = 0usize;
                for i in 0..count {
                    if !scratch.valid[i] || scratch.slot_idx[i] == u16::MAX {
                        continue;
                    }
                    let su = scratch.slot_idx[i] as usize;
                    let word = su >> 6;
                    let bit = 1u64 << (su & 63);
                    if word >= slot_seen.len() || (slot_seen[word] & bit) != 0 {
                        continue;
                    }
                    slot_seen[word] |= bit;

                    let tptr = obj_base + su * TRS_STRIDE;
                    if saved < MAX_SKELETON_BONES {
                        scratch.saved_ptr[saved] = tptr;
                        scratch.saved_q[saved] = scratch.orig_q[i];
                        scratch.saved_pos[saved] = scratch.orig_pos[i];
                        saved += 1;

                        let qptr = tptr as *mut f32;
                        let pptr = (tptr + 0x10) as *mut f32;
                        let nq = scratch.new_q[i];
                        let np = scratch.new_pos[i];
                        *qptr = nq[0];
                        *qptr.add(1) = nq[1];
                        *qptr.add(2) = nq[2];
                        *qptr.add(3) = nq[3];
                        *pptr = np[0];
                        *pptr.add(1) = np[1];
                        *pptr.add(2) = np[2];
                    }
                }
                scratch.saved_count = saved;
                saved
            }
        };

        if applied == 0 {
            slot.release_spin();
            IN_POSE_WRAP.with(|c| c.set(false));
            slot.in_flight.fetch_sub(1, Ordering::AcqRel);
            return 0;
        }

        self.applied_calls.fetch_add(1, Ordering::Relaxed);
        self.last_applied_bones
            .store(applied as u32, Ordering::Relaxed);
        if remap_count > 0 {
            self.last_remap_len.store(remap_count, Ordering::Relaxed);
        }
        slot_idx + 1
    }

    /// Restores every saved `obj_base[slot]` transform and releases the slot's spinlock + guard.
    fn end_pose_overwrite(&self, token: usize) {
        if token == 0 || token > MAX_POSE_COPIES {
            return;
        }
        let slot_idx = token - 1;
        let slot = &self.slots[slot_idx];
        // SAFETY: `skel_spin` is still held from `begin_pose_overwrite`.
        unsafe {
            if let Some(scratch) = (&mut *slot.scratch.get()).as_deref_mut() {
                for k in 0..scratch.saved_count {
                    let tptr = scratch.saved_ptr[k];
                    let qptr = tptr as *mut f32;
                    let pptr = (tptr + 0x10) as *mut f32;
                    let oq = scratch.saved_q[k];
                    let op = scratch.saved_pos[k];
                    *qptr = oq[0];
                    *qptr.add(1) = oq[1];
                    *qptr.add(2) = oq[2];
                    *qptr.add(3) = oq[3];
                    *pptr = op[0];
                    *pptr.add(1) = op[1];
                    *pptr.add(2) = op[2];
                }
                scratch.saved_count = 0;
            }
        }
        slot.release_spin();
        IN_POSE_WRAP.with(|c| c.set(false));
        slot.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

// ---------------------------------------------------------------------------
// C-ABI HookHub Callbacks (dispatched from process-owned x64 stubs)
// ---------------------------------------------------------------------------

unsafe extern "system" fn pose_skin_mtx_before(args: *const SkinMtxArgs, user_data: usize) -> usize {
    if args.is_null() || user_data == 0 {
        return 0;
    }
    let a = unsafe { &*args };
    let engine = unsafe { &*(user_data as *const PoseHookEngine) };

    match a.group_id {
        // SkinMtxGroup::Base (0): `(job: *mut u8)` -> `skel = *(u64*)job`,
        // `remap = *(u64*)(job+0x18)`, `count = *(u16*)(job+0x20)`.
        0 => {
            let job = a.base_job() as usize;
            if job < USER_MIN_ADDR {
                return 0;
            }
            let Some(skel) = veh_read::<u64>(job) else {
                return 0;
            };
            let count = u32::from(veh_read::<u16>(job + OFF_BASE_JOB_COUNT).unwrap_or(0));
            if let Some((slot_idx, is_alias)) = engine.find_slot_by_skel(skel) {
                engine.copy_hits_base.fetch_add(1, Ordering::Relaxed);
                if is_alias {
                    engine.copy_alias_hits.fetch_add(1, Ordering::Relaxed);
                }
                return engine.begin_pose_overwrite(slot_idx, skel, count);
            }
            let remap_ptr = veh_read::<u64>(job + OFF_BASE_JOB_REMAP).unwrap_or(0);
            engine.record_unmatched_skel_call(0, false, skel, count, remap_ptr);
            0
        }
        // SkinMtxGroup::Lod (1): `(skel, out_buf, count, remap)`
        1 => {
            let skel = a.lod_skel();
            let count = a.lod_count();
            if let Some((slot_idx, is_alias)) = engine.find_slot_by_skel(skel) {
                engine.copy_hits_lod.fetch_add(1, Ordering::Relaxed);
                if is_alias {
                    engine.copy_alias_hits.fetch_add(1, Ordering::Relaxed);
                }
                return engine.begin_pose_overwrite(slot_idx, skel, count);
            }
            engine.record_unmatched_skel_call(1, false, skel, count, a.lod_remap());
            0
        }
        // SkinMtxGroup::Mp (2): `(out_mset, skel, remap, count, is_dq)`
        2 => {
            let skel = a.mp_skel();
            let count = a.mp_count();
            let is_dq = a.mp_is_dq();
            if let Some((slot_idx, is_alias)) = engine.find_slot_by_skel(skel) {
                if is_dq {
                    engine.copy_hits_mp_dq.fetch_add(1, Ordering::Relaxed);
                } else {
                    engine.copy_hits_mp_3x4.fetch_add(1, Ordering::Relaxed);
                }
                if is_alias {
                    engine.copy_alias_hits.fetch_add(1, Ordering::Relaxed);
                }
                return engine.begin_pose_overwrite(slot_idx, skel, count);
            }
            engine.record_unmatched_skel_call(2, is_dq, skel, count, a.mp_remap());
            0
        }
        // SkinMtxGroup::Ped (3): `(draw_buf, ped, mode, frame, flag)`
        3 => {
            let ped = a.ped_ptr();
            // Tear-free local player capture (Phase 1 mirror + Phase 0 Check R4).
            engine.capture_local_from_ped_hook(ped);
            if let Some(slot_idx) = engine.find_slot_by_ped(ped) {
                engine.copy_hits_ped.fetch_add(1, Ordering::Relaxed);
                return engine.begin_pose_overwrite(slot_idx, 0, 0);
            }
            if engine.active_copy_count.load(Ordering::Relaxed) > 0 {
                engine.unmatched_ped.fetch_add(1, Ordering::Relaxed);
            }
            0
        }
        _ => 0,
    }
}

unsafe extern "system" fn pose_skin_mtx_after(token: usize, user_data: usize) {
    if token == 0 || user_data == 0 {
        return;
    }
    let engine = unsafe { &*(user_data as *const PoseHookEngine) };
    engine.end_pose_overwrite(token);
}

// ---------------------------------------------------------------------------
// HookHub Installation Helper
// ---------------------------------------------------------------------------

/// Summary of `skin_mtx_*` groups installed via HookHub.
#[derive(Clone, Debug, Default)]
pub struct SkinMtxInstallReport {
    pub ped_callsites: usize,
    pub base_callsites: usize,
    pub lod_callsites: usize,
    pub mp_callsites: usize,
    pub errors: Vec<String>,
}

impl SkinMtxInstallReport {
    pub fn total_callsites(&self) -> usize {
        self.ped_callsites + self.base_callsites + self.lod_callsites + self.mp_callsites
    }
}

/// Registers all 4 `skin_mtx_*` hook groups (across 9 callsites) with HookHub.
///
/// Only called when `[debug] skeleton_probe = true` or `[debug] mirror_ped = true`.
/// Whichever DLL loads first installs the shared stubs; the other chains or attaches cleanly.
pub fn install_skin_mtx_hooks(
    hub: &HookHub,
    base: u64,
    rvas: &RvaTable,
    engine: &PoseHookEngine,
) -> (Vec<SkinMtxToken>, SkinMtxInstallReport) {
    let mut tokens = Vec::with_capacity(4);
    let mut report = SkinMtxInstallReport::default();

    let cbs = SkinMtxCallbacks {
        before: pose_skin_mtx_before,
        after: Some(pose_skin_mtx_after),
        user_data: engine as *const PoseHookEngine as usize,
    };

    let mut reg_group = |group: SkinMtxGroup, cs_rvas: &[u64], orig_rva: u64| -> Result<usize, HubError> {
        let callsites: Vec<usize> = cs_rvas
            .iter()
            .copied()
            .filter(|&r| r != 0)
            .map(|r| (base as usize).wrapping_add(r as usize))
            .collect();
        if callsites.is_empty() || orig_rva == 0 {
            return Err(HubError::UnreadableCallsite);
        }
        let spec = SkinMtxGroupSpec {
            group,
            callsites: &callsites,
            expected_orig_target: (base as usize).wrapping_add(orig_rva as usize),
            allow_foreign_e8_chain: true,
        };
        let tok = hub.register_skin_mtx(spec, cbs)?;
        let n = tok.patched_callsites();
        tokens.push(tok);
        Ok(n)
    };

    // 1. Per-ped skinning upload (0x035AC160 -> 0x0355B170)
    let ped_cs = resolve_rva(rvas, "skin_mtx_ped_callsite", RVA_SKIN_MTX_PED_CALLSITE);
    let ped_orig = resolve_rva(rvas, "skin_mtx_ped_orig_target", RVA_SKIN_MTX_PED_ORIG_TARGET);
    match reg_group(SkinMtxGroup::Ped, &[ped_cs], ped_orig) {
        Ok(n) => report.ped_callsites = n,
        Err(e) => report.errors.push(format!("Ped: {e}")),
    }

    // 2. Base grmMatrixSet::Update (0x04E3334B -> 0x04E333F0)
    let base_cs = resolve_rva(rvas, "skin_mtx_callsite", RVA_SKIN_MTX_CALLSITE);
    let base_orig = resolve_rva(rvas, "skin_mtx_orig_target", RVA_SKIN_MTX_ORIG_TARGET);
    match reg_group(SkinMtxGroup::Base, &[base_cs], base_orig) {
        Ok(n) => report.base_callsites = n,
        Err(e) => report.errors.push(format!("Base: {e}")),
    }

    // 3. MetaPed LOD remapped upload (0x033819EF, 0x00446F31 -> 0x0534DBA0)
    let lod_cs1 = resolve_rva(rvas, "skin_mtx_lod_callsite_1", RVA_SKIN_MTX_LOD_CS_1);
    let lod_cs2 = resolve_rva(rvas, "skin_mtx_lod_callsite_2", RVA_SKIN_MTX_LOD_CS_2);
    let lod_orig = resolve_rva(rvas, "skin_mtx_lod_orig_target", RVA_SKIN_MTX_LOD_ORIG_TARGET);
    match reg_group(SkinMtxGroup::Lod, &[lod_cs1, lod_cs2], lod_orig) {
        Ok(n) => report.lod_callsites = n,
        Err(e) => report.errors.push(format!("Lod: {e}")),
    }

    // 4. MetaPed drawable upload 3x4 & DQ+Scale (5 callsites -> 0x0534D620)
    let mp_cs = [
        resolve_rva(rvas, "skin_mtx_mp_callsite_1", RVA_SKIN_MTX_MP_CS_1),
        resolve_rva(rvas, "skin_mtx_mp_callsite_2", RVA_SKIN_MTX_MP_CS_2),
        resolve_rva(rvas, "skin_mtx_mp_callsite_3", RVA_SKIN_MTX_MP_CS_3),
        resolve_rva(rvas, "skin_mtx_mp_callsite_4", RVA_SKIN_MTX_MP_CS_4),
        resolve_rva(rvas, "skin_mtx_mp_callsite_5", RVA_SKIN_MTX_MP_CS_5),
    ];
    let mp_orig = resolve_rva(rvas, "skin_mtx_mp_orig_target", RVA_SKIN_MTX_MP_ORIG_TARGET);
    match reg_group(SkinMtxGroup::Mp, &mp_cs, mp_orig) {
        Ok(n) => report.mp_callsites = n,
        Err(e) => report.errors.push(format!("Mp: {e}")),
    }

    (tokens, report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::FRAC_PI_2;
    use gottwoapples_game::mem::VehGuard;
    use gottwoapples_game::ped::pose::{
        PALETTE_IDX_PELVIS, PALETTE_IDX_ROOT, quat_angle_deg, quat_from_axis_angle, vec3_dist,
    };

    #[test]
    fn sandwich_overwrites_canonical_and_unmapped_and_restores_exact_obj_base() {
        let _veh = VehGuard::install().expect("install VEH");

        // Build a synthetic crSkeleton + contiguous `buf` matching GTA VI 1.0.2.1 layout:
        // 4 bones: 0=ROOT, 1=Pelvis, 2=Spine_Root (mapped), 3=Unmapped shirt sub-bone (child of 2)
        // 4 slots, with bone 2 and an extra bone 4 aliasing onto slot 2 to prove 2-pass safety!
        let n_bones: i32 = 5;
        let n_slots: i32 = 4;
        let buf_len = (n_slots as usize) * 0x60 + TRS_STRIDE + (n_bones as usize) * 2 + 64;
        let mut buf = vec![0u8; buf_len];
        let buf_addr = buf.as_mut_ptr() as usize;
        let obj_base = buf_addr + ((n_slots as usize) + 1) * TRS_STRIDE;
        let map_base = buf_addr + (n_slots as usize) * 0x60 + TRS_STRIDE;

        // Populate `map_base`: bones 0..4 -> slots 0..4, bone 4 aliases slot 2.
        let slot_map: [i16; 5] = [0, 1, 2, 3, 2];
        unsafe {
            for (b, &s) in slot_map.iter().enumerate() {
                *((map_base + b * 2) as *mut i16) = s;
            }
        }

        // Initial neutral `obj_base` transforms.
        let init_q = [QUAT_IDENTITY; 4];
        let init_p = [
            [0.0f32, 0.0, 0.0],
            [0.0, 0.0, 0.96],
            [0.0, 0.0, 1.10],
            [0.0, 0.15, 1.10], // unmapped shirt bone +0.15m forward of Spine_Root
        ];
        unsafe {
            for s in 0..4usize {
                let tptr = obj_base + s * TRS_STRIDE;
                let qptr = tptr as *mut f32;
                let pptr = (tptr + 0x10) as *mut f32;
                let sptr = (tptr + 0x20) as *mut f32;
                for k in 0..4 {
                    *qptr.add(k) = init_q[s][k];
                }
                for k in 0..3 {
                    *pptr.add(k) = init_p[s][k];
                    *sptr.add(k) = 1.0;
                }
            }
        }

        let mut skel_mem = vec![0u8; 0x200];
        let skel_addr = skel_mem.as_mut_ptr() as u64;
        unsafe {
            *(skel_addr as *mut u64) = buf_addr as u64;
            *((skel_addr + OFF_SKEL_TOTAL_BONES) as *mut i32) = n_bones;
            *((skel_addr + OFF_SKEL_N_SLOTS) as *mut i32) = n_slots;
        }

        let parents = vec![-1i16, 0, 1, 2, 2];
        let q_bind = vec![QUAT_IDENTITY; 5];
        let p_bind = vec![
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.96],
            [0.0, 0.0, 1.10],
            [0.0, 0.15, 1.10],
            [0.0, 0.0, 1.10],
        ];
        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;
        pal[2] = 2; // SKEL_Spine_Root
        let bind = SkeletonBindModel::build(parents, q_bind, p_bind, pal);

        // Target pose: rotate Pelvis & Spine_Root +90 deg around Z and crouch -0.20m.
        let q_rot90 = quat_from_axis_angle([0.0, 0.0, 1.0], FRAC_PI_2);
        let mut recon = ReconstructedCanonical::default();
        recon.pelvis_pos = [0.0, 0.0, 0.76];
        recon.q_obj[PALETTE_IDX_PELVIS] = q_rot90;
        recon.q_obj[2] = q_rot90;
        recon.valid_mask = (1u64 << PALETTE_IDX_PELVIS) | (1u64 << 2);

        let engine = PoseHookEngine::new();
        engine.publish_copy_pose(0, 0xDEAD_BEEF, skel_addr, 1, &bind, recon, 1.0);

        // Execute Save + Overwrite.
        let tok = engine.begin_pose_overwrite(0, skel_addr, 0);
        assert_eq!(tok, 1);

        // Verify posed `obj_base` during GPU upload window:
        // - Pelvis moved to [0, 0, 0.76] with q_rot90
        // - Spine_Root moved to [0, 0, 0.90] with q_rot90
        // - Unmapped shirt bone (slot 3) rotated +90 deg around Z -> [-0.15, 0.0, 0.90]!
        unsafe {
            let read_slot = |s: usize| -> (Quat, Vec3) {
                let tptr = obj_base + s * TRS_STRIDE;
                let qp = tptr as *const f32;
                let pp = (tptr + 0x10) as *const f32;
                ([*qp, *qp.add(1), *qp.add(2), *qp.add(3)], [*pp, *pp.add(1), *pp.add(2)])
            };
            let (qp1, pp1) = read_slot(1);
            assert!(quat_angle_deg(qp1, q_rot90) < 0.01);
            assert!(vec3_dist(pp1, [0.0, 0.0, 0.76]) < 1e-4);

            let (qp2, pp2) = read_slot(2);
            assert!(quat_angle_deg(qp2, q_rot90) < 0.01);
            assert!(vec3_dist(pp2, [0.0, 0.0, 0.90]) < 1e-4);

            let (qp3, pp3) = read_slot(3);
            assert!(quat_angle_deg(qp3, q_rot90) < 0.01);
            assert!(
                vec3_dist(pp3, [-0.15, 0.0, 0.90]) < 1e-4,
                "unmapped shirt bone pos {pp3:?}"
            );
        }

        // Execute Restore -> every slot must match exact initial transforms!
        engine.end_pose_overwrite(tok);
        unsafe {
            for s in 0..4usize {
                let tptr = obj_base + s * TRS_STRIDE;
                let qp = tptr as *const f32;
                let pp = (tptr + 0x10) as *const f32;
                let q = [*qp, *qp.add(1), *qp.add(2), *qp.add(3)];
                let p = [*pp, *pp.add(1), *pp.add(2)];
                assert!(quat_angle_deg(q, init_q[s]) < 1e-4);
                assert!(vec3_dist(p, init_p[s]) < 1e-5);
            }
        }

        engine.unregister_copy_slot(0);
    }

    #[test]
    fn exact_local_sandwich_reproduces_r2_fk_clothing_and_tolerates_slot_count_fluctuation() {
        use gottwoapples_game::ped::pose::{capture_exact_local_pose, fk_from_local_trs};

        let _veh = VehGuard::install().expect("install VEH");

        // 12 part0 bones + 2 clothing sub-skeleton bones (bone 12 = unique slot, bone 13 = aliased onto slot 2).
        // First 4 bones match the live R2 fixture convention (`SKEL_ROOT`, `SKEL_Pelvis`, `Thigh`, `Calf`).
        let part0_bones = 12usize;
        let total_bones = 14usize;
        let n_slots = 13i32;

        let parents: Vec<i16> = vec![
            -1, 0, 1, 2, 3, 1, 5, 6, 1, 8, 9, 10, // part0 (0..12)
            9, 2, // clothing: 12 child of bone 9, 13 aliases bone 2
        ];
        let copy_lq: Vec<Quat> = vec![
            [0.0, 0.0, 1.0, 0.0],
            quat_normalize([0.0, 0.70710677, 0.0, 0.70710677]),
            quat_normalize([-0.023, 0.039, -0.016, 0.999]),
            quat_normalize([0.0, 0.0, -0.050, 0.999]),
            QUAT_IDENTITY,
            QUAT_IDENTITY,
            QUAT_IDENTITY,
            QUAT_IDENTITY,
            QUAT_IDENTITY,
            QUAT_IDENTITY,
            QUAT_IDENTITY,
            QUAT_IDENTITY,
            quat_from_axis_angle([0.0, 1.0, 0.0], 0.25), // clothing
            QUAT_IDENTITY,
        ];
        let copy_lp: Vec<Vec3> = vec![
            [0.000, 0.012, 0.056],
            [0.000, 0.000, 0.000],
            [0.094, 0.020, -0.093],
            [0.446, 0.000, 0.000],
            [0.420, 0.000, 0.000],
            [0.094, 0.020, 0.093],
            [0.446, 0.000, 0.000],
            [0.420, 0.000, 0.000],
            [-0.10, 0.0, 0.0],
            [-0.15, 0.0, 0.0],
            [-0.15, 0.0, 0.0],
            [-0.12, 0.0, 0.0],
            [0.0, 0.14, 0.0], // clothing offset from bone 9
            [0.0, 0.0, 0.0],
        ];
        let copy_init_obj = fk_from_local_trs(&parents, &copy_lq, &copy_lp);

        // Source (same model) jumps + bends leg + rotates torso (bone 9) + non-palette bone 11!
        let mut src_lq = copy_lq[..part0_bones].to_vec();
        let mut src_lp = copy_lp[..part0_bones].to_vec();
        src_lp[0] = [0.02, 0.01, 0.40];
        src_lq[2] = quat_mul(src_lq[2], quat_from_axis_angle([0.0, 0.0, 1.0], 0.8));
        src_lq[3] = quat_mul(src_lq[3], quat_from_axis_angle([0.0, 0.0, 1.0], -1.2));
        src_lq[9] = quat_from_axis_angle([0.0, 1.0, 0.0], 0.55);
        src_lq[11] = quat_from_axis_angle([1.0, 0.0, 0.0], -0.7);
        let src_obj = fk_from_local_trs(&parents[..part0_bones], &src_lq, &src_lp);
        let src_valid = vec![true; part0_bones];

        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;
        let src_bind = SkeletonBindModel::build_with_part0(
            part0_bones,
            parents[..part0_bones].to_vec(),
            copy_init_obj[..part0_bones].iter().map(|t| t.quat).collect(),
            copy_init_obj[..part0_bones].iter().map(|t| t.pos).collect(),
            pal,
        );
        let dst_bind = SkeletonBindModel::build_with_part0(
            part0_bones,
            parents.clone(),
            copy_init_obj.iter().map(|t| t.quat).collect(),
            copy_init_obj.iter().map(|t| t.pos).collect(),
            pal,
        );
        let captured = capture_exact_local_pose(&src_bind, &src_obj, &src_valid, QUAT_IDENTITY)
            .expect("capture exact local");

        // Allocate synthetic crSkeleton buffer with `n_slots = 13` (and later test `n_slots` change!).
        let buf_len = (n_slots as usize) * 0x60 + TRS_STRIDE + total_bones * 2 + 128;
        let mut buf = vec![0u8; buf_len];
        let buf_addr = buf.as_mut_ptr() as usize;
        let obj_base = buf_addr + ((n_slots as usize) + 1) * TRS_STRIDE;
        let map_base = buf_addr + (n_slots as usize) * 0x60 + TRS_STRIDE;

        // Bone 0..13 -> slots 0..13; bone 13 aliases slot 2.
        let slot_map: [i16; 14] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 2];
        unsafe {
            for (b, &s) in slot_map.iter().enumerate() {
                *((map_base + b * 2) as *mut i16) = s;
            }
            for s in 0..(n_slots as usize) {
                let tptr = obj_base + s * TRS_STRIDE;
                let qp = tptr as *mut f32;
                let pp = (tptr + 0x10) as *mut f32;
                let sp = (tptr + 0x20) as *mut f32;
                for k in 0..4 {
                    *qp.add(k) = copy_init_obj[s].quat[k];
                }
                for k in 0..3 {
                    *pp.add(k) = copy_init_obj[s].pos[k];
                    *sp.add(k) = 1.0;
                }
            }
        }

        let mut skel_mem = vec![0u8; 0x200];
        let skel_addr = skel_mem.as_mut_ptr() as u64;
        unsafe {
            *(skel_addr as *mut u64) = buf_addr as u64;
            *((skel_addr + OFF_SKEL_TOTAL_BONES) as *mut i32) = total_bones as i32;
            *((skel_addr + OFF_SKEL_N_SLOTS) as *mut i32) = n_slots;
        }

        let engine = PoseHookEngine::new();
        engine.publish_exact_local_pose(0, 0xCAFE_BABE, skel_addr, 1, &dst_bind, &captured, 1.0);

        let tok = engine.begin_pose_overwrite(0, skel_addr, 0);
        assert_eq!(tok, 1);

        // Verify ALL 12 part0 bones match `src_obj` within 0.05 deg / 0.1 mm, AND clothing bone 12
        // followed posed bone 9 cleanly!
        unsafe {
            let read_slot = |s: usize| -> (Quat, Vec3) {
                let tptr = obj_base + s * TRS_STRIDE;
                let qp = tptr as *const f32;
                let pp = (tptr + 0x10) as *const f32;
                ([*qp, *qp.add(1), *qp.add(2), *qp.add(3)], [*pp, *pp.add(1), *pp.add(2)])
            };
            for b in 0..part0_bones {
                let (q, p) = read_slot(b);
                assert!(
                    quat_angle_deg(q, src_obj[b].quat) < 0.05,
                    "slot {b} quat err {}",
                    quat_angle_deg(q, src_obj[b].quat)
                );
                assert!(
                    vec3_dist(p, src_obj[b].pos) < 1e-4,
                    "slot {b} pos err {}",
                    vec3_dist(p, src_obj[b].pos)
                );
            }
            let (q12, p12) = read_slot(12);
            let want_q12 = quat_normalize(quat_mul(src_obj[9].quat, copy_lq[12]));
            let want_p12 = vec3_add(src_obj[9].pos, quat_rot(src_obj[9].quat, copy_lp[12]));
            assert!(quat_angle_deg(q12, want_q12) < 0.05);
            assert!(vec3_dist(p12, want_p12) < 1e-4);
        }

        // Restore must match exact initial transforms.
        engine.end_pose_overwrite(tok);
        unsafe {
            for s in 0..(n_slots as usize) {
                let tptr = obj_base + s * TRS_STRIDE;
                let qp = tptr as *const f32;
                let pp = (tptr + 0x10) as *const f32;
                let q = [*qp, *qp.add(1), *qp.add(2), *qp.add(3)];
                let p = [*pp, *pp.add(1), *pp.add(2)];
                assert!(quat_angle_deg(q, copy_init_obj[s].quat) < 1e-4);
                assert!(vec3_dist(p, copy_init_obj[s].pos) < 1e-5);
            }
        }

        engine.unregister_copy_slot(0);
    }

    #[test]
    fn exact_local_sandwich_copies_matched_clothing_trs_and_restores_cleanly() {
        use gottwoapples_game::ped::pose::{
            build_clothing_bone_map, capture_exact_local_pose_for_dst_into, fk_from_local_trs,
        };

        let _veh = VehGuard::install().expect("install VEH");

        let part0_bones = 16usize;
        let total_bones = 18usize;
        let n_slots = 18i32;

        // Bones 0..16 = part0, bones 16..18 = matched shirt chain attached to bone 9.
        let parents: Vec<i16> = vec![
            -1, 0, 1, 2, 3, 1, 5, 6, 0, 8, 9, 10, 11, 12, 10, 14, 9, 16,
        ];
        let mut rest_lq = vec![QUAT_IDENTITY; total_bones];
        rest_lq[0] = [0.0, 0.0, 1.0, 0.0];
        rest_lq[16] = quat_from_axis_angle([0.0, 1.0, 0.0], 0.15);
        rest_lq[17] = quat_from_axis_angle([1.0, 0.0, 0.0], -0.10);
        let rest_lp: Vec<Vec3> = vec![
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.10, 0.0, -0.10],
            [0.44, 0.0, 0.0],
            [0.42, 0.0, 0.0],
            [0.10, 0.0, 0.10],
            [0.44, 0.0, 0.0],
            [0.42, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.25],
            [0.0, 0.0, 0.25],
            [0.0, 0.0, 0.15],
            [0.0, 0.0, 0.08],
            [0.0, 0.0, 0.10],
            [-0.15, 0.0, 0.05],
            [0.14, 0.0, 0.0],
            [0.0, 0.12, -0.02], // shirt collar
            [0.0, 0.04, -0.24], // shirt hem
        ];
        let rest_obj = fk_from_local_trs(&parents, &rest_lq, &rest_lp);

        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;
        let bind = SkeletonBindModel::build_with_part0(
            part0_bones,
            parents.clone(),
            rest_obj.iter().map(|t| t.quat).collect(),
            rest_obj.iter().map(|t| t.pos).collect(),
            pal,
        );
        let mut tags = vec![0u32; total_bones];
        tags[16] = 0x5101;
        tags[17] = 0x5102;
        let cmap = build_clothing_bone_map(&bind, &bind, Some(&tags), Some(&tags));
        assert_eq!(cmap.copied_clothing_bones, 2);
        assert_eq!(cmap.rigid_clothing_bones, 0);

        // Source jumps + shirt billows upward/outward via cloth sim (both rotation & translation!).
        let mut src_lq = rest_lq.clone();
        let mut src_lp = rest_lp.clone();
        src_lp[0] = [0.0, 0.0, 0.42];
        src_lq[9] = quat_from_axis_angle([0.0, 0.0, 1.0], 0.45);
        src_lq[16] = quat_from_axis_angle([1.0, 0.0, 0.0], 0.60);
        src_lp[17] = [0.03, 0.11, -0.16];
        let src_obj = fk_from_local_trs(&parents, &src_lq, &src_lp);
        let src_valid = vec![true; total_bones];

        let mut frame = LocalPoseFrame::default();
        assert!(capture_exact_local_pose_for_dst_into(
            &bind,
            &bind,
            Some(&cmap),
            &src_obj,
            &src_valid,
            QUAT_IDENTITY,
            &mut frame,
        ));

        let buf_len = (n_slots as usize) * 0x60 + TRS_STRIDE + total_bones * 2 + 128;
        let mut buf = vec![0u8; buf_len];
        let buf_addr = buf.as_mut_ptr() as usize;
        let obj_base = buf_addr + ((n_slots as usize) + 1) * TRS_STRIDE;
        let map_base = buf_addr + (n_slots as usize) * 0x60 + TRS_STRIDE;
        unsafe {
            for b in 0..total_bones {
                *((map_base + b * 2) as *mut i16) = b as i16;
                let tptr = obj_base + b * TRS_STRIDE;
                let qp = tptr as *mut f32;
                let pp = (tptr + 0x10) as *mut f32;
                let sp = (tptr + 0x20) as *mut f32;
                for k in 0..4 {
                    *qp.add(k) = rest_obj[b].quat[k];
                }
                for k in 0..3 {
                    *pp.add(k) = rest_obj[b].pos[k];
                    *sp.add(k) = 1.0;
                }
            }
        }
        let mut skel_mem = vec![0u8; 0x200];
        let skel_addr = skel_mem.as_mut_ptr() as u64;
        unsafe {
            *(skel_addr as *mut u64) = buf_addr as u64;
            *((skel_addr + OFF_SKEL_TOTAL_BONES) as *mut i32) = total_bones as i32;
            *((skel_addr + OFF_SKEL_N_SLOTS) as *mut i32) = n_slots;
        }

        let engine = PoseHookEngine::new();
        engine.publish_exact_local_pose(0, 0xFACE_B00C, skel_addr, 1, &bind, &frame, 1.0);
        let tok = engine.begin_pose_overwrite(0, skel_addr, 0);
        assert_eq!(tok, 1);

        // Both shirt bones (12 and 13) must match `src_obj` 1:1 (including cloth translation)!
        unsafe {
            for b in 0..total_bones {
                let tptr = obj_base + b * TRS_STRIDE;
                let qp = tptr as *const f32;
                let pp = (tptr + 0x10) as *const f32;
                let q = [*qp, *qp.add(1), *qp.add(2), *qp.add(3)];
                let p = [*pp, *pp.add(1), *pp.add(2)];
                assert!(quat_angle_deg(q, src_obj[b].quat) < 0.05, "bone {b} quat err");
                assert!(vec3_dist(p, src_obj[b].pos) < 1e-4, "bone {b} pos err");
            }
        }

        engine.end_pose_overwrite(tok);
        engine.unregister_copy_slot(0);
    }

    #[test]
    fn multi_skel_alias_routes_lod_mp_dq_remapped_clothing_and_logs_unmatched() {
        use gottwoapples_game::ped::pose::{
            build_clothing_bone_map, capture_exact_local_pose_for_dst_into, fk_from_local_trs,
        };
        use gottwoapples_game::ped::skeleton::resolve_skin_upload_slot;

        let _veh = VehGuard::install().expect("install VEH");

        // 16 part0 bones + 2 clothing bones (16 = shirt collar on bone 10, 17 = shirt hem on 16).
        let part0_bones = 16usize;
        let total_bones = 18usize;
        let n_slots = 18i32;

        let parents: Vec<i16> = vec![
            -1, 0, 1, 2, 3, 1, 5, 6, 0, 8, 9, 10, 11, 12, 10, 14, // part0
            10, 16, // clothing
        ];
        let mut rest_lq = vec![QUAT_IDENTITY; total_bones];
        rest_lq[0] = [0.0, 0.0, 1.0, 0.0];
        let rest_lp: Vec<Vec3> = (0..total_bones)
            .map(|i| match i {
                0 => [0.0, 0.0, 0.0],
                16 => [0.0, 0.12, -0.02],
                17 => [0.0, 0.05, -0.22],
                _ => [0.0, 0.0, 0.08],
            })
            .collect();
        let rest_obj = fk_from_local_trs(&parents, &rest_lq, &rest_lp);

        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;
        let bind = SkeletonBindModel::build_with_part0(
            part0_bones,
            parents.clone(),
            rest_obj.iter().map(|t| t.quat).collect(),
            rest_obj.iter().map(|t| t.pos).collect(),
            pal,
        );
        let mut tags = vec![0u32; total_bones];
        tags[16] = 0x6101;
        tags[17] = 0x6102;
        let cmap = build_clothing_bone_map(&bind, &bind, Some(&tags), Some(&tags));

        // Animate source: torso twist + jump + shirt billow.
        let mut src_lq = rest_lq.clone();
        let mut src_lp = rest_lp.clone();
        src_lp[0] = [0.0, 0.0, 0.35];
        src_lq[9] = quat_from_axis_angle([0.0, 0.0, 1.0], 0.55);
        src_lq[16] = quat_from_axis_angle([1.0, 0.0, 0.0], 0.45);
        src_lp[17] = [0.02, 0.14, -0.15];
        let src_obj = fk_from_local_trs(&parents, &src_lq, &src_lp);
        let src_valid = vec![true; total_bones];

        let mut frame = LocalPoseFrame::default();
        assert!(capture_exact_local_pose_for_dst_into(
            &bind,
            &bind,
            Some(&cmap),
            &src_obj,
            &src_valid,
            QUAT_IDENTITY,
            &mut frame,
        ));

        let part0_dummy = vec![0u8; 0x80];
        let part0_ptr = part0_dummy.as_ptr() as u64;

        // Helper building a synthetic crSkeleton + buffer with optional collapsed bone (`map_base = -1`).
        let make_skel = |collapsed_bone: Option<(usize, i16)>| -> (Vec<u8>, Vec<u8>, usize, Vec<i16>, Vec<i16>) {
            let buf_len =
                (n_slots as usize) * 0x60 + TRS_STRIDE + total_bones * 4 + 128;
            let mut buf = vec![0u8; buf_len];
            let buf_addr = buf.as_mut_ptr() as usize;
            let obj_base = buf_addr + ((n_slots as usize) + 1) * TRS_STRIDE;
            let map_base = buf_addr + (n_slots as usize) * 0x60 + TRS_STRIDE;
            let fb_base = map_base + total_bones * 2;
            let mut map_vec = vec![0i16; total_bones];
            let mut fb_vec = vec![0i16; total_bones];
            unsafe {
                for b in 0..total_bones {
                    let s = if collapsed_bone.is_some_and(|(cb, _)| cb == b) {
                        -1i16
                    } else {
                        b as i16
                    };
                    let fb = if let Some((cb, fbi)) = collapsed_bone {
                        if cb == b { fbi } else { b as i16 }
                    } else {
                        b as i16
                    };
                    map_vec[b] = s;
                    fb_vec[b] = fb;
                    *((map_base + b * 2) as *mut i16) = s;
                    *((fb_base + b * 2) as *mut i16) = fb;

                    let tptr = obj_base + b * TRS_STRIDE;
                    let qp = tptr as *mut f32;
                    let pp = (tptr + 0x10) as *mut f32;
                    let sp = (tptr + 0x20) as *mut f32;
                    for k in 0..4 {
                        *qp.add(k) = rest_obj[b].quat[k];
                    }
                    for k in 0..3 {
                        *pp.add(k) = rest_obj[b].pos[k];
                        *sp.add(k) = 1.0;
                    }
                }
            }
            let mut skel_mem = vec![0u8; 0x200];
            let skel_addr = skel_mem.as_mut_ptr() as u64;
            unsafe {
                *((skel_addr + OFF_SKEL_BUF) as *mut u64) = buf_addr as u64;
                *((skel_addr + OFF_SKEL_PART0) as *mut u64) = part0_ptr;
                *((skel_addr + OFF_SKEL_TOTAL_BONES) as *mut i32) = total_bones as i32;
                *((skel_addr + OFF_SKEL_N_SLOTS) as *mut i32) = n_slots;
            }
            (skel_mem, buf, obj_base, map_vec, fb_vec)
        };

        // Primary `anim_skel` (0x003B1680 body path) vs alias `entity_skel` (CPed::GetSkeleton()
        // cloth path with bone 10 collapsed to fallback bone 9!) vs unrelated `other_skel`.
        let (anim_mem, _anim_buf, anim_obj_base, _, _) = make_skel(None);
        let (ent_mem, _ent_buf, ent_obj_base, ent_map, ent_fb) = make_skel(Some((10, 9)));
        let (other_mem, _other_buf, other_obj_base, _, _) = make_skel(None);

        let anim_skel = anim_mem.as_ptr() as u64;
        let entity_skel = ent_mem.as_ptr() as u64;
        let other_skel = other_mem.as_ptr() as u64;

        let engine = PoseHookEngine::new();
        engine.set_slot_skels(0, &[anim_skel, entity_skel], part0_ptr);
        engine.publish_exact_local_pose(0, 0xBEEF_0001, anim_skel, 1, &bind, &frame, 1.0);
        let user_data = Arc::as_ptr(&engine) as usize;

        // Clothing remap table referencing spine (9), collapsed bone (10 -> fb 9), and shirt (16, 17).
        let remap: [u16; 4] = [9, 10, 16, 17];

        // 1. Primary `anim_skel` on `Mp` 3x4 matches with `is_alias = false`.
        let mp_primary = SkinMtxArgs {
            a0: 0,
            a1: anim_skel,
            a2: remap.as_ptr() as u64,
            a3: remap.len() as u64,
            a4: 0,
            group_id: 2,
            _pad: 0,
        };
        let tok1 = unsafe { pose_skin_mtx_before(&mp_primary, user_data) };
        assert_eq!(tok1, 1);
        unsafe {
            let t16 = anim_obj_base + 16 * TRS_STRIDE;
            let p16 = [
                *((t16 + 0x10) as *const f32),
                *((t16 + 0x14) as *const f32),
                *((t16 + 0x18) as *const f32),
            ];
            assert!(vec3_dist(p16, src_obj[16].pos) < 1e-4);
            pose_skin_mtx_after(tok1, user_data);
        }

        // 2. Alias `entity_skel` on `Lod` (GPU cloth sim `0x00446940`) matches via alias list,
        //    writes `entity_skel`'s own `obj_base` (leaving `anim_skel` untouched), propagates
        //    through collapsed bone 10 -> shirt bones 16 & 17, and restores `entity_skel` cleanly!
        let lod_alias = SkinMtxArgs {
            a0: entity_skel,
            a1: 0,
            a2: remap.len() as u64,
            a3: remap.as_ptr() as u64,
            a4: 0,
            group_id: 1,
            _pad: 0,
        };
        let tok2 = unsafe { pose_skin_mtx_before(&lod_alias, user_data) };
        assert_eq!(tok2, 1);
        unsafe {
            // Every remapped bone resolves through `map_base` + `fallback_base` to a posed slot!
            for &b in &remap {
                let (res_b, slot) =
                    resolve_skin_upload_slot(&ent_map, &ent_fb, b as usize, n_slots as usize)
                        .expect("remapped slot");
                let tptr = ent_obj_base + slot * TRS_STRIDE;
                let qp = tptr as *const f32;
                let pp = (tptr + 0x10) as *const f32;
                let q = [*qp, *qp.add(1), *qp.add(2), *qp.add(3)];
                let p = [*pp, *pp.add(1), *pp.add(2)];
                assert!(
                    quat_angle_deg(q, src_obj[res_b].quat) < 0.1,
                    "entity_skel remapped bone {b} (resolved {res_b}) quat mismatch"
                );
                assert!(
                    vec3_dist(p, src_obj[res_b].pos) < 0.002,
                    "entity_skel remapped bone {b} (resolved {res_b}) pos mismatch"
                );
            }
            // `anim_skel` remained completely untouched during `entity_skel`'s upload window!
            let a9 = anim_obj_base + 9 * TRS_STRIDE;
            let ap9 = [
                *((a9 + 0x10) as *const f32),
                *((a9 + 0x14) as *const f32),
                *((a9 + 0x18) as *const f32),
            ];
            assert!(vec3_dist(ap9, rest_obj[9].pos) < 1e-5);

            pose_skin_mtx_after(tok2, user_data);

            // `entity_skel` restored byte-for-byte to `rest_obj`!
            for b in [9usize, 16, 17] {
                let tptr = ent_obj_base + b * TRS_STRIDE;
                let pp = (tptr + 0x10) as *const f32;
                let p = [*pp, *pp.add(1), *pp.add(2)];
                assert!(vec3_dist(p, rest_obj[b].pos) < 1e-5);
            }
        }

        // 3. Alias `entity_skel` on `Mp` DQ+Scale (`0x039E3100`) also matches!
        let mp_dq_alias = SkinMtxArgs {
            a0: 0,
            a1: entity_skel,
            a2: remap.as_ptr() as u64,
            a3: remap.len() as u64,
            a4: 1,
            group_id: 2,
            _pad: 0,
        };
        let tok3 = unsafe { pose_skin_mtx_before(&mp_dq_alias, user_data) };
        assert_eq!(tok3, 1);
        unsafe { pose_skin_mtx_after(tok3, user_data) };

        // 4. Unrelated ped `other_skel` (even sharing `part0`!) returns 0, leaves `other_skel`
        //    untouched, and populates unmatched diagnostics + sample table.
        let mp_other = SkinMtxArgs {
            a0: 0,
            a1: other_skel,
            a2: remap.as_ptr() as u64,
            a3: remap.len() as u64,
            a4: 0,
            group_id: 2,
            _pad: 0,
        };
        let tok_other = unsafe { pose_skin_mtx_before(&mp_other, user_data) };
        assert_eq!(tok_other, 0);
        unsafe {
            let o16 = other_obj_base + 16 * TRS_STRIDE;
            let op16 = [
                *((o16 + 0x10) as *const f32),
                *((o16 + 0x14) as *const f32),
                *((o16 + 0x18) as *const f32),
            ];
            assert!(vec3_dist(op16, rest_obj[16].pos) < 1e-5);
        }

        let st = engine.hit_stats();
        assert_eq!(st.copy_hits_mp_3x4, 1);
        assert_eq!(st.copy_hits_lod, 1);
        assert_eq!(st.copy_hits_mp_dq, 1);
        assert_eq!(st.copy_alias_hits, 2);
        assert_eq!(st.applied_calls, 3);
        assert_eq!(st.last_remap_len, 4);
        assert_eq!(st.unmatched_mp_3x4, 1);
        assert_eq!(st.unmatched_same_part0, 1);

        let samples = engine.take_unmatched_samples();
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].skel, other_skel);
        assert_eq!(samples[0].group_label(), "Mp3x4");
        assert_eq!(samples[0].count, 4);
        assert_eq!(samples[0].remap_ptr, remap.as_ptr() as u64);
        assert!(samples[0].same_part0_as_copy);
        assert_eq!(samples[0].hits, 1);

        engine.unregister_copy_slot(0);
    }

    #[test]
    fn unmatched_clothing_follows_live_attach_pose_not_bind_in_exact_and_canonical_hooks() {
        use gottwoapples_game::ped::pose::{capture_exact_local_pose, fk_from_local_trs};

        let _veh = VehGuard::install().expect("install VEH");

        // 12 part0 bones + 1 unmatched clothing bone (12, attached to bone 2 = Spine_Root).
        let part0_bones = 12usize;
        let total_bones = 13usize;
        let n_slots = 13i32;

        let parents: Vec<i16> = vec![-1, 0, 1, 2, 3, 2, 5, 2, 7, 1, 9, 1, 2];
        let rest_lq = vec![QUAT_IDENTITY; total_bones];
        let rest_lp: Vec<Vec3> = (0..total_bones)
            .map(|i| match i {
                0 => [0.0, 0.0, 0.0],
                1 => [0.0, 0.0, 0.96],
                2 => [0.0, 0.0, 0.14],
                12 => [0.0, 0.10, 0.0], // bind offset
                _ => [0.0, 0.0, 0.10],
            })
            .collect();
        let rest_obj = fk_from_local_trs(&parents, &rest_lq, &rest_lp);

        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;
        pal[2] = 2; // Spine_Root
        let src_bind = SkeletonBindModel::build_with_part0(
            part0_bones,
            parents[..part0_bones].to_vec(),
            rest_obj[..part0_bones].iter().map(|t| t.quat).collect(),
            rest_obj[..part0_bones].iter().map(|t| t.pos).collect(),
            pal,
        );
        let dst_bind = SkeletonBindModel::build_with_part0(
            part0_bones,
            parents.clone(),
            rest_obj.iter().map(|t| t.quat).collect(),
            rest_obj.iter().map(|t| t.pos).collect(),
            pal,
        );

        // Give copy's clothing bone (12) a LIVE drape rotation (60 deg) & offset distinct from bind!
        let live_cloth_q = quat_from_axis_angle([1.0, 0.0, 0.0], 1.05);
        let live_cloth_p = [0.04, 0.18, -0.05];
        let mut copy_live_lq = rest_lq.clone();
        let mut copy_live_lp = rest_lp.clone();
        copy_live_lq[12] = live_cloth_q;
        copy_live_lp[12] = live_cloth_p;
        let copy_live_obj = fk_from_local_trs(&parents, &copy_live_lq, &copy_live_lp);

        // Source rotates Spine_Root (2) +90 deg around Z.
        let q_rot90 = quat_from_axis_angle([0.0, 0.0, 1.0], FRAC_PI_2);
        let mut src_lq = rest_lq[..part0_bones].to_vec();
        src_lq[2] = q_rot90;
        let src_obj = fk_from_local_trs(&parents[..part0_bones], &src_lq, &rest_lp[..part0_bones]);
        let src_valid = vec![true; part0_bones];

        let buf_len = (n_slots as usize) * 0x60 + TRS_STRIDE + total_bones * 4 + 128;
        let mut buf = vec![0u8; buf_len];
        let buf_addr = buf.as_mut_ptr() as usize;
        let obj_base = buf_addr + ((n_slots as usize) + 1) * TRS_STRIDE;
        let map_base = buf_addr + (n_slots as usize) * 0x60 + TRS_STRIDE;
        unsafe {
            for b in 0..total_bones {
                *((map_base + b * 2) as *mut i16) = b as i16;
                let tptr = obj_base + b * TRS_STRIDE;
                let qp = tptr as *mut f32;
                let pp = (tptr + 0x10) as *mut f32;
                let sp = (tptr + 0x20) as *mut f32;
                for k in 0..4 {
                    *qp.add(k) = copy_live_obj[b].quat[k];
                }
                for k in 0..3 {
                    *pp.add(k) = copy_live_obj[b].pos[k];
                    *sp.add(k) = 1.0;
                }
            }
        }
        let mut skel_mem = vec![0u8; 0x200];
        let skel_addr = skel_mem.as_mut_ptr() as u64;
        unsafe {
            *((skel_addr + OFF_SKEL_BUF) as *mut u64) = buf_addr as u64;
            *((skel_addr + OFF_SKEL_TOTAL_BONES) as *mut i32) = total_bones as i32;
            *((skel_addr + OFF_SKEL_N_SLOTS) as *mut i32) = n_slots;
        }

        let want_q12 = quat_normalize(quat_mul(q_rot90, live_cloth_q));
        let want_p12 = vec3_add(src_obj[2].pos, quat_rot(q_rot90, live_cloth_p));

        let engine = PoseHookEngine::new();

        // Mode A: ExactLocal (unmatched clothing bone 12).
        let exact = capture_exact_local_pose(&src_bind, &src_obj, &src_valid, QUAT_IDENTITY)
            .expect("exact pose");
        engine.publish_exact_local_pose(0, 0x1111_2222, skel_addr, 1, &dst_bind, &exact, 1.0);
        let tok_e = engine.begin_pose_overwrite(0, skel_addr, 0);
        assert_eq!(tok_e, 1);
        unsafe {
            let t12 = obj_base + 12 * TRS_STRIDE;
            let qp = t12 as *const f32;
            let pp = (t12 + 0x10) as *const f32;
            let q = [*qp, *qp.add(1), *qp.add(2), *qp.add(3)];
            let p = [*pp, *pp.add(1), *pp.add(2)];
            assert!(quat_angle_deg(q, want_q12) < 0.05, "ExactLocal cloth froze at bind!");
            assert!(vec3_dist(p, want_p12) < 1e-4, "ExactLocal cloth pos froze at bind!");
        }
        engine.end_pose_overwrite(tok_e);

        // Mode B: Canonical RestNormalized (unmatched clothing bone 12).
        let mut recon = ReconstructedCanonical::default();
        recon.mode = RetargetMode::RestNormalized;
        recon.pelvis_pos = src_obj[1].pos;
        recon.q_obj[PALETTE_IDX_ROOT] = QUAT_IDENTITY;
        recon.q_obj[PALETTE_IDX_PELVIS] = QUAT_IDENTITY;
        recon.q_obj[2] = q_rot90;
        recon.valid_mask = (1u64 << PALETTE_IDX_ROOT) | (1u64 << PALETTE_IDX_PELVIS) | (1u64 << 2);
        engine.publish_copy_pose(0, 0x1111_2222, skel_addr, 2, &dst_bind, recon, 1.0);
        let tok_c = engine.begin_pose_overwrite(0, skel_addr, 0);
        assert_eq!(tok_c, 1);
        unsafe {
            let t12 = obj_base + 12 * TRS_STRIDE;
            let qp = t12 as *const f32;
            let pp = (t12 + 0x10) as *const f32;
            let q = [*qp, *qp.add(1), *qp.add(2), *qp.add(3)];
            let p = [*pp, *pp.add(1), *pp.add(2)];
            assert!(quat_angle_deg(q, want_q12) < 0.05, "Canonical cloth froze at bind!");
            assert!(vec3_dist(p, want_p12) < 1e-4, "Canonical cloth pos froze at bind!");
        }
        engine.end_pose_overwrite(tok_c);
        engine.unregister_copy_slot(0);
    }

    #[test]
    fn unregister_copy_slot_clears_cached_frames_on_snap() {
        use gottwoapples_game::ped::pose::{capture_exact_local_pose, fk_from_local_trs};

        let _veh = VehGuard::install().expect("install VEH");

        let part0_bones = 12usize;
        let parents: Vec<i16> = vec![-1, 0, 1, 2, 3, 2, 5, 2, 7, 1, 9, 1];
        let rest_lq = vec![QUAT_IDENTITY; part0_bones];
        let rest_lp: Vec<Vec3> = (0..part0_bones)
            .map(|i| [0.0, 0.0, i as f32 * 0.1])
            .collect();
        let rest_obj = fk_from_local_trs(&parents, &rest_lq, &rest_lp);

        let mut pal = [-1i16; PALETTE_LEN];
        pal[PALETTE_IDX_ROOT] = 0;
        pal[PALETTE_IDX_PELVIS] = 1;
        pal[2] = 2;
        let bind = SkeletonBindModel::build_with_part0(
            part0_bones,
            parents,
            rest_obj.iter().map(|t| t.quat).collect(),
            rest_obj.iter().map(|t| t.pos).collect(),
            pal,
        );
        let src_valid = vec![true; part0_bones];
        let exact = capture_exact_local_pose(&bind, &rest_obj, &src_valid, QUAT_IDENTITY)
            .expect("exact pose");

        let engine = PoseHookEngine::new();
        let fake_skel = 0x0000_7FF0_0001_0000u64;
        engine.publish_exact_local_pose(0, 0x1111_2222, fake_skel, 42, &bind, &exact, 1.0);
        assert!(engine.slots[0].active.load(Ordering::Acquire));

        engine.unregister_copy_slot(0);
        assert!(!engine.slots[0].active.load(Ordering::Acquire));
        assert_eq!(engine.slots[0].skel.load(Ordering::Acquire), 0);
        for i in 0..3 {
            // SAFETY: slot 0 is unregistered and no workers are in flight.
            let frame = unsafe { &*engine.slots[0].frames[i].get() };
            assert_eq!(frame.topo_gen, 0);
            assert_eq!(frame.expected_part0_bones, 0);
            assert_eq!(frame.blend_weight, 0.0);
            assert!(frame.entries.is_empty());
        }
    }
}
