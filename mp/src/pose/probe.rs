// SPDX-License-Identifier: GPL-3.0-or-later
//! Phase 0 read-only `crSkeleton` diagnostic probe (`[debug] skeleton_probe = true`).
//!
//! Logs Checks **R1–R6** and **W4** from `docs/research/mp2/anim-sync.md` §9 to
//! `GotTwoApplesMP.log` once per session automatically (as soon as the local player ped is live)
//! and on demand whenever the configured `skeleton_probe_key` (default `Home` / `0x24`) is pressed.

use std::time::{Duration, Instant};

use gottwoapples_game::entity::{GameThread, read_matrix_veh};
use gottwoapples_game::mem::{PoolSlab, USER_MIN_ADDR};
use gottwoapples_game::ped::pose::{
    BoneTransform, CORE_BONE_COUNT, PALETTE_IDX_PELVIS, PALETTE_LEN, POSE_PALETTE_V1,
    QUAT_IDENTITY, SkeletonBindModel, entity_tilt_quat, quat_angle_deg, vec3_dist,
};
use gottwoapples_game::ped::skeleton::{
    RawTrs, SkeletonCache, SkeletonRefresh, build_skeleton_cache, classify_region_a,
    compare_bind_axes, probe_candidate_bones, read_bone_object_transform, read_bone_slot,
    read_slot_trs_raw, refresh_skeleton_cache, resolve_ped_skeleton_chain,
};
use gottwoapples_game::ped::{PedContext, read_ped_model_hash64};

use crate::logger::LogHandle;
use crate::pose::hooks::{PoseHookEngine, SkinMtxHitStats};

/// Canonical palette index of `SKEL_L_Foot` (used in Check R4 alongside `SKEL_Pelvis`).
const PALETTE_IDX_L_FOOT: usize = 22;

/// Number of frames sampled for Check R4 (`MainTick` vs `skin_mtx_ped` lag comparison).
const R4_WINDOW_FRAMES: usize = 60;

/// Interval for Check W4 periodic hook-hit breakdown while `skeleton_probe = true`.
const W4_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// Minimum cooldown between spontaneous Check R5 tilt logs.
const R5_TILT_COOLDOWN: Duration = Duration::from_secs(3);

/// Multi-frame state for Check R4 (`MainTick` vs `skin_mtx_ped` timing).
struct R4Window {
    frames: usize,
    skin_samples_seen: usize,
    prev_skin_pelvis: Option<BoneTransform>,
    prev_skin_lfoot: Option<BoneTransform>,
    last_skin_seq: u64,
    same_max_quat_deg: f32,
    same_max_pos_m: f32,
    lag1_max_quat_deg: f32,
    lag1_max_pos_m: f32,
}

impl R4Window {
    fn new() -> Self {
        Self {
            frames: 0,
            skin_samples_seen: 0,
            prev_skin_pelvis: None,
            prev_skin_lfoot: None,
            last_skin_seq: 0,
            same_max_quat_deg: 0.0,
            same_max_pos_m: 0.0,
            lag1_max_quat_deg: 0.0,
            lag1_max_pos_m: 0.0,
        }
    }
}

/// Captures previous-frame `obj_base[0..4]` for 2-frame Check R2 classification.
struct R2Pending {
    skel: u64,
    prev_obj: Vec<RawTrs>,
    slot_indices: Vec<usize>,
    parents_for_slots: Vec<i16>,
}

/// Phase 0 diagnostic runner driven on the game thread (`MainTick`).
pub struct SkeletonProbe {
    enabled: bool,
    trigger_key_vk: u32,
    key_was_down: bool,
    auto_ran_once: bool,
    pending_run: bool,
    r2_pending: Option<R2Pending>,
    r4_window: Option<R4Window>,
    last_w4_at: Instant,
    last_w4_stats: SkinMtxHitStats,
    last_r5_tilt_at: Instant,
    /// Cached bind model of the first probed local model (for Check R6 cross-model comparison).
    baseline_model: Option<(u64, SkeletonBindModel)>,
    /// Model hashes already compared via Check R6 so we don't spam the same pair.
    r6_compared_models: Vec<u64>,
    local_cache: Option<SkeletonCache>,
}

impl SkeletonProbe {
    pub fn new(enabled: bool, trigger_key_vk: u32) -> Self {
        let now = Instant::now();
        Self {
            enabled,
            trigger_key_vk,
            key_was_down: false,
            auto_ran_once: false,
            pending_run: enabled,
            r2_pending: None,
            r4_window: None,
            last_w4_at: now,
            last_w4_stats: SkinMtxHitStats::default(),
            last_r5_tilt_at: now - R5_TILT_COOLDOWN,
            baseline_model: None,
            r6_compared_models: Vec::new(),
            local_cache: None,
        }
    }

    /// Runs one `MainTick` step of the Phase 0 probe. No-op when `!self.enabled`.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        local_ped: u64,
        copy_ped: Option<u64>,
        engine: &PoseHookEngine,
        logger: &LogHandle,
        now: Instant,
    ) {
        if !self.enabled || (local_ped as usize) < USER_MIN_ADDR {
            return;
        }

        // Poll debug trigger key (edge-triggered when game window has focus).
        if self.trigger_key_vk != 0 {
            let down = crate::input::foreground_is_our_process()
                && crate::input::key_down(self.trigger_key_vk as i32);
            if down && !self.key_was_down {
                self.pending_run = true;
                logger.important(format!(
                    "[POSE-PROBE] Manual re-run triggered via key 0x{:02X} ({})",
                    self.trigger_key_vk,
                    crate::config::vk_display_name(self.trigger_key_vk)
                ));
            }
            self.key_was_down = down;
        }

        // Resolve local skeleton and keep local cache fresh for R4/R5/R6.
        let local_chain = resolve_ped_skeleton_chain(gt, ctx.base, ctx.rvas, local_ped);
        if !local_chain.is_valid() {
            return;
        }

        let local_skel = local_chain.skel;
        let local_model = read_ped_model_hash64(ctx, local_ped);
        let need_rebuild = match self.local_cache.as_mut() {
            Some(c) => {
                refresh_skeleton_cache(c, local_skel, local_model)
                    == SkeletonRefresh::RebuildRequired
            }
            None => true,
        };
        if need_rebuild {
            self.local_cache =
                build_skeleton_cache(gt, ctx.base, ctx.rvas, local_skel, local_model);
        }

        if let Some(ref cache) = self.local_cache {
            // Keep local capture active inside `skin_mtx_ped` so Check R4 can measure lag!
            engine.set_local_capture_target(
                local_ped,
                cache.header.skel,
                cache.header.total_bones,
                cache.header.n_slots,
                &cache.bind.palette_bone_idx,
            );
        }

        // 1. Complete 2-frame Check R2 if pending from the previous frame.
        if let Some(pending) = self.r2_pending.take() {
            self.finish_r2(local_skel, &pending, logger);
        }

        // 2. Step Check R4 60-frame timing window if active.
        if self.r4_window.is_some() {
            self.step_r4(engine, logger);
        }

        // 3. Execute one-shot probe (auto once on first valid ped, or on debug key press).
        if self.pending_run || !self.auto_ran_once {
            self.pending_run = false;
            self.auto_ran_once = true;
            self.run_full_probe(gt, ctx, local_ped, local_chain, copy_ped, logger);
        }

        // 4. Opportunistic Check R5 tilt logger (fires when CEntity tilts during ragdoll/swim/dive).
        if now.duration_since(self.last_r5_tilt_at) >= R5_TILT_COOLDOWN
            && let Some(tf) = read_matrix_veh(local_ped as usize, ctx.rvas)
            && tf.up[2] < 0.98
        {
            self.last_r5_tilt_at = now;
            let tilt = entity_tilt_quat(tf.right, tf.forward, tf.up);
            let tilt_deg = quat_angle_deg(tilt, QUAT_IDENTITY);
            let pelv_str = self
                .local_cache
                .as_ref()
                .and_then(|c| {
                    let b = c.bind.palette_bone_idx[PALETTE_IDX_PELVIS];
                    (b >= 0)
                        .then(|| read_bone_object_transform(&c.header, b as usize))
                        .flatten()
                })
                .map(|t| {
                    format!(
                        "pelvis_q=[{:.3},{:.3},{:.3},{:.3}] pelvis_p=[{:.3},{:.3},{:.3}]",
                        t.quat[0], t.quat[1], t.quat[2], t.quat[3], t.pos[0], t.pos[1], t.pos[2]
                    )
                })
                .unwrap_or_else(|| "pelvis=unavailable".into());
            logger.info(format!(
                "[POSE-PROBE][R5-TILT] CEntity up=[{:.3},{:.3},{:.3}] tilt={:.1}deg {}",
                tf.up[0], tf.up[1], tf.up[2], tilt_deg, pelv_str
            ));
        }

        // 5. Check R6 automatic cross-model comparison if local player swapped models (zero alloc steady-state).
        if local_model != 0
            && self.baseline_model.as_ref().is_none_or(|(m, _)| *m != local_model)
            && !self.r6_compared_models.contains(&local_model)
            && let Some(bind) = self.local_cache.as_ref().map(|c| c.bind.clone())
        {
            self.maybe_compare_r6(local_model, &bind, "local_player", logger);
        }

        // 6. Periodic Check W4 skin_mtx_* hook-hit breakdown every 5 seconds.
        if now.duration_since(self.last_w4_at) >= W4_LOG_INTERVAL {
            let stats = engine.hit_stats();
            let d = stats.delta_since(self.last_w4_stats);
            self.last_w4_at = now;
            self.last_w4_stats = stats;
            logger.info(format!(
                "[POSE-PROBE][W4] 5s skin_mtx hits: local_ped={} | copy: ped={} base={} lod={} mp_3x4={} mp_dq={} alias={} | applied={} (last_bones={}, last_remap={}) | unmatched: base={} lod={} mp_3x4={} mp_dq={} same_p0={}",
                d.local_hits_ped,
                d.copy_hits_ped,
                d.copy_hits_base,
                d.copy_hits_lod,
                d.copy_hits_mp_3x4,
                d.copy_hits_mp_dq,
                d.copy_alias_hits,
                d.applied_calls,
                d.last_applied_bones,
                d.last_remap_len,
                d.unmatched_base,
                d.unmatched_lod,
                d.unmatched_mp_3x4,
                d.unmatched_mp_dq,
                d.unmatched_same_part0,
            ));
        }
    }

    fn run_full_probe(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        local_ped: u64,
        local_chain: gottwoapples_game::ped::skeleton::ResolvedSkeletonChain,
        copy_ped: Option<u64>,
        logger: &LogHandle,
    ) {
        let local_model = read_ped_model_hash64(ctx, local_ped);
        logger.important(format!(
            "[POSE-PROBE] ===== Phase 0 crSkeleton Diagnostic (Checks R1-R6) ====="
        ));

        // --- Check R1: pointer chain for local player + mirror copy + up to 2 nearby live NPCs ---
        logger.important(format!(
            "[POSE-PROBE][R1] local ped=0x{:X} model=0x{:016X} ent_id={} slot_tbl=0x{:X} anim_owner=0x{:X} skel_wrap=0x{:X} skel=0x{:X}",
            local_chain.ped,
            local_model,
            local_chain.ent_id,
            local_chain.slot_tbl,
            local_chain.anim_owner,
            local_chain.skel_wrap,
            local_chain.skel,
        ));

        let mut extra_peds: Vec<(&'static str, u64)> = Vec::new();
        if let Some(cp) = copy_ped.filter(|&p| (p as usize) >= USER_MIN_ADDR && p != local_ped) {
            extra_peds.push(("mirror_copy", cp));
        }
        if let Some(slab) = ctx.ped_slab {
            for npc in sample_live_npcs(slab, local_ped, copy_ped, 2) {
                extra_peds.push(("pool_npc", npc));
            }
        }

        let mut probed_extra_caches: Vec<(&'static str, u64, SkeletonCache)> = Vec::new();
        for (label, ped) in extra_peds {
            let ch = resolve_ped_skeleton_chain(gt, ctx.base, ctx.rvas, ped);
            let mh = read_ped_model_hash64(ctx, ped);
            logger.important(format!(
                "[POSE-PROBE][R1] {label} ped=0x{:X} model=0x{:016X} ent_id={} slot_tbl=0x{:X} anim_owner=0x{:X} skel_wrap=0x{:X} skel=0x{:X}",
                ch.ped, mh, ch.ent_id, ch.slot_tbl, ch.anim_owner, ch.skel_wrap, ch.skel
            ));
            if ch.is_valid()
                && let Some(c) = build_skeleton_cache(gt, ctx.base, ctx.rvas, ch.skel, mh)
            {
                probed_extra_caches.push((label, mh, c));
            }
        }

        // --- Check R3: bone counts & candidate bone tag coverage ---
        if let Some(ref cache) = self.local_cache {
            let rep = probe_candidate_bones(gt, ctx.base, ctx.rvas, &cache.header);
            logger.important(format!(
                "[POSE-PROBE][R3] local model=0x{:016X}: part0={} total={} n_slots={} | palette core={}/{} extra={}/{} | candidates={}/{} missing=[{}]",
                local_model,
                rep.part0_bones,
                rep.total_bones,
                rep.n_slots,
                cache.bind.mapped_core_count,
                CORE_BONE_COUNT,
                cache.bind.mapped_extra_count,
                PALETTE_LEN - CORE_BONE_COUNT,
                rep.found.len(),
                rep.found.len() + rep.missing.len(),
                rep.missing.join(", "),
            ));

            // Record baseline model for Check R6.
            if self.baseline_model.is_none() && cache.bind.is_humanoid() {
                self.baseline_model = Some((local_model, cache.bind.clone()));
                logger.info(format!(
                    "[POSE-PROBE][R6] Stored baseline rest-pose bind model 0x{:016X} (pelvis_bind_z={:.3}m)",
                    local_model, cache.bind.pelvis_bind_z
                ));
            }

            // --- Check R2: start 2-frame Region A vs Region B snapshot on slots 0..4 ---
            let mut prev_obj = Vec::with_capacity(4);
            let mut slot_indices = Vec::with_capacity(4);
            let mut parents_for_slots = Vec::with_capacity(4);
            for b in 0..4usize.min(cache.header.total_bones_usize()) {
                if let Some(s) = read_bone_slot(&cache.header, b)
                    && let Some(raw) = read_slot_trs_raw(cache.header.obj_base, s)
                {
                    prev_obj.push(raw);
                    slot_indices.push(s);
                    parents_for_slots.push(*cache.bind.parents.get(b).unwrap_or(&-1));
                }
            }
            if !prev_obj.is_empty() {
                self.r2_pending = Some(R2Pending {
                    skel: cache.header.skel,
                    prev_obj,
                    slot_indices,
                    parents_for_slots,
                });
            }

            // --- Check R5: CEntity up vector & pelvis object transform ---
            if let Some(tf) = read_matrix_veh(local_ped as usize, ctx.rvas) {
                let tilt = entity_tilt_quat(tf.right, tf.forward, tf.up);
                let tilt_deg = quat_angle_deg(tilt, QUAT_IDENTITY);
                let pelv = {
                    let b = cache.bind.palette_bone_idx[PALETTE_IDX_PELVIS];
                    (b >= 0)
                        .then(|| read_bone_object_transform(&cache.header, b as usize))
                        .flatten()
                };
                if let Some(t) = pelv {
                    logger.important(format!(
                        "[POSE-PROBE][R5] local CEntity up=[{:.3},{:.3},{:.3}] tilt={:.2}deg | SKEL_Pelvis q=[{:.3},{:.3},{:.3},{:.3}] pos=[{:.3},{:.3},{:.3}]",
                        tf.up[0],
                        tf.up[1],
                        tf.up[2],
                        tilt_deg,
                        t.quat[0],
                        t.quat[1],
                        t.quat[2],
                        t.quat[3],
                        t.pos[0],
                        t.pos[1],
                        t.pos[2],
                    ));
                }
            }
        }

        for (label, mh, c) in &probed_extra_caches {
            let rep = probe_candidate_bones(gt, ctx.base, ctx.rvas, &c.header);
            logger.important(format!(
                "[POSE-PROBE][R3] {label} model=0x{:016X}: part0={} total={} n_slots={} | palette core={}/{} extra={}/{} | candidates={}/{} missing=[{}]",
                mh,
                rep.part0_bones,
                rep.total_bones,
                rep.n_slots,
                c.bind.mapped_core_count,
                CORE_BONE_COUNT,
                c.bind.mapped_extra_count,
                PALETTE_LEN - CORE_BONE_COUNT,
                rep.found.len(),
                rep.found.len() + rep.missing.len(),
                rep.missing.join(", "),
            ));
            self.maybe_compare_r6(*mh, &c.bind, label, logger);
        }

        // --- Check R4: launch 60-frame MainTick vs skin_mtx_ped comparison ---
        self.r4_window = Some(R4Window::new());
    }

    fn finish_r2(&self, local_skel: u64, pending: &R2Pending, logger: &LogHandle) {
        if pending.skel != local_skel {
            return;
        }
        let Some(ref cache) = self.local_cache else {
            return;
        };
        let hdr = &cache.header;
        let mut cur_obj = Vec::with_capacity(pending.slot_indices.len());
        let mut cur_reg_a = Vec::with_capacity(pending.slot_indices.len());
        for &s in &pending.slot_indices {
            let Some(o) = read_slot_trs_raw(hdr.obj_base, s) else {
                return;
            };
            let Some(a) = read_slot_trs_raw(hdr.buf, s) else {
                return;
            };
            cur_obj.push(o);
            cur_reg_a.push(a);
        }
        let cls = classify_region_a(
            &pending.prev_obj,
            &cur_obj,
            &cur_reg_a,
            &pending.parents_for_slots,
        );
        logger.important(format!(
            "[POSE-PROBE][R2] Region A verdict='{}' (vs_prev_obj={:.2}deg/{:.4}m, vs_cur_obj={:.2}deg, vs_local={:.2}deg)",
            cls.verdict,
            cls.max_diff_vs_prev_obj_deg,
            cls.max_pos_diff_vs_prev_obj_m,
            cls.max_diff_vs_cur_obj_deg,
            cls.max_diff_vs_local_deg,
        ));
        for (i, &s) in pending.slot_indices.iter().enumerate() {
            let a = cur_reg_a[i];
            let b = cur_obj[i];
            logger.info(format!(
                "[POSE-PROBE][R2]   slot[{s}] RegA q=[{:.3},{:.3},{:.3},{:.3}] p=[{:.3},{:.3},{:.3}] s=[{:.2},{:.2},{:.2}] | ObjB q=[{:.3},{:.3},{:.3},{:.3}] p=[{:.3},{:.3},{:.3}]",
                a.quat[0], a.quat[1], a.quat[2], a.quat[3],
                a.pos[0], a.pos[1], a.pos[2],
                a.scale[0], a.scale[1], a.scale[2],
                b.quat[0], b.quat[1], b.quat[2], b.quat[3],
                b.pos[0], b.pos[1], b.pos[2],
            ));
        }
    }

    fn step_r4(&mut self, engine: &PoseHookEngine, logger: &LogHandle) {
        let (Some(cache), Some(w)) = (self.local_cache.as_ref(), self.r4_window.as_mut()) else {
            return;
        };
        let pelv_b = cache.bind.palette_bone_idx[PALETTE_IDX_PELVIS];
        let lfoot_b = cache.bind.palette_bone_idx[PALETTE_IDX_L_FOOT];
        let mt_pelv = (pelv_b >= 0)
            .then(|| read_bone_object_transform(&cache.header, pelv_b as usize))
            .flatten();
        let mt_lfoot = (lfoot_b >= 0)
            .then(|| read_bone_object_transform(&cache.header, lfoot_b as usize))
            .flatten();

        if let Some(snap) = engine.latest_local_snapshot()
            && snap.skel == cache.header.skel
        {
            if snap.seq != w.last_skin_seq {
                w.skin_samples_seen += 1;
            }
            let sk_pelv = ((snap.valid_mask & (1u64 << PALETTE_IDX_PELVIS)) != 0)
                .then_some(snap.palette_bones[PALETTE_IDX_PELVIS]);
            let sk_lfoot = ((snap.valid_mask & (1u64 << PALETTE_IDX_L_FOOT)) != 0)
                .then_some(snap.palette_bones[PALETTE_IDX_L_FOOT]);

            if let (Some(mp), Some(sp)) = (mt_pelv, sk_pelv) {
                w.same_max_quat_deg = w.same_max_quat_deg.max(quat_angle_deg(mp.quat, sp.quat));
                w.same_max_pos_m = w.same_max_pos_m.max(vec3_dist(mp.pos, sp.pos));
            }
            if let (Some(mf), Some(sf)) = (mt_lfoot, sk_lfoot) {
                w.same_max_quat_deg = w.same_max_quat_deg.max(quat_angle_deg(mf.quat, sf.quat));
                w.same_max_pos_m = w.same_max_pos_m.max(vec3_dist(mf.pos, sf.pos));
            }
            if let (Some(mp), Some(pp)) = (mt_pelv, w.prev_skin_pelvis) {
                w.lag1_max_quat_deg = w.lag1_max_quat_deg.max(quat_angle_deg(mp.quat, pp.quat));
                w.lag1_max_pos_m = w.lag1_max_pos_m.max(vec3_dist(mp.pos, pp.pos));
            }
            if let (Some(mf), Some(pf)) = (mt_lfoot, w.prev_skin_lfoot) {
                w.lag1_max_quat_deg = w.lag1_max_quat_deg.max(quat_angle_deg(mf.quat, pf.quat));
                w.lag1_max_pos_m = w.lag1_max_pos_m.max(vec3_dist(mf.pos, pf.pos));
            }
            if snap.seq != w.last_skin_seq {
                w.last_skin_seq = snap.seq;
                w.prev_skin_pelvis = sk_pelv;
                w.prev_skin_lfoot = sk_lfoot;
            }
        }

        w.frames += 1;
        if w.frames >= R4_WINDOW_FRAMES {
            let verdict = if w.skin_samples_seen == 0 {
                "skin_mtx_ped did not fire for local ped"
            } else if w.same_max_quat_deg <= w.lag1_max_quat_deg + 0.05 {
                "MainTick matches latest skin_mtx_ped (0-frame lag / quiescent)"
            } else {
                "MainTick lags skin_mtx_ped by ~1 frame"
            };
            logger.important(format!(
                "[POSE-PROBE][R4] 60f MainTick vs skin_mtx_ped ({} skin snaps): same_max={:.2}deg/{:.4}m | lag1_max={:.2}deg/{:.4}m | verdict='{}'",
                w.skin_samples_seen,
                w.same_max_quat_deg,
                w.same_max_pos_m,
                w.lag1_max_quat_deg,
                w.lag1_max_pos_m,
                verdict,
            ));
            self.r4_window = None;
        }
    }

    pub fn maybe_compare_r6(
        &mut self,
        other_model: u64,
        other_bind: &SkeletonBindModel,
        label: &str,
        logger: &LogHandle,
    ) {
        if other_model == 0 || !other_bind.is_humanoid() {
            return;
        }
        let Some((base_model, ref base_bind)) = self.baseline_model else {
            self.baseline_model = Some((other_model, other_bind.clone()));
            return;
        };
        if base_model == other_model || self.r6_compared_models.contains(&other_model) {
            return;
        }
        self.r6_compared_models.push(other_model);
        let cmp = compare_bind_axes(base_bind, other_bind);
        let over_str = if cmp.per_bone_over_2deg.is_empty() {
            "none".to_owned()
        } else {
            cmp.per_bone_over_2deg
                .iter()
                .take(8)
                .map(|(n, d)| format!("{n}={d:.1}deg"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        logger.important(format!(
            "[POSE-PROBE][R6] Rest-pose bind axes diff base=0x{:016X} vs {label}=0x{:016X}: compared={}/{} max={:.2}deg ({}) over_2deg=[{}] (pelvis_z {:.3}m vs {:.3}m)",
            base_model,
            other_model,
            cmp.compared_bones,
            CORE_BONE_COUNT,
            cmp.max_angle_deg,
            cmp.worst_bone_name,
            over_str,
            base_bind.pelvis_bind_z,
            other_bind.pelvis_bind_z,
        ));
    }
}

/// Samples up to `limit` live non-local, non-copy peds from `ped_slab` for Checks R1/R3/R6.
fn sample_live_npcs(
    slab: &PoolSlab,
    local_ped: u64,
    copy_ped: Option<u64>,
    limit: usize,
) -> Vec<u64> {
    let mut out = Vec::with_capacity(limit);
    for slot in 0..slab.max_count {
        if out.len() >= limit {
            break;
        }
        let Some(ent) = slab.entity_ptr(slot) else {
            continue;
        };
        let ent_u64 = ent as u64;
        if ent_u64 == local_ped || Some(ent_u64) == copy_ped {
            continue;
        }
        if slab.slot_if_live(ent, None).is_some() {
            out.push(ent_u64);
        }
    }
    out
}

/// Re-export helper so callers can inspect the palette length used in logs.
pub const fn palette_core_names_count() -> usize {
    let _ = POSE_PALETTE_V1[0].name;
    CORE_BONE_COUNT
}
