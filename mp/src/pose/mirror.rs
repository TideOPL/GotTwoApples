// SPDX-License-Identifier: GPL-3.0-or-later
//! Phase 1 local "mirror-bones" prototype (`[debug] mirror_ped = true`, zero networking).
//!
//! Spawns ONE test copy ped 1.5 m to the local player's right, drives its root kinematically
//! next to the local player (`ENTITY::_SET_ENTITY_COORDS_AND_HEADING_NO_OFFSET`, `bWarp = 0`),
//! captures the local player's canonical pose every frame, reconstructs cross-model-safe FK,
//! and writes it through HookHub's shared `skin_mtx_*` Save -> Overwrite -> Upload -> Restore
//! sandwich.
//!
//! Supports switching the mirror ped's model via `[debug] mirror_model = <name|hash>` in
//! `mp.ini` AND cycling live via `[debug] mirror_model_key` (default `F9`).

use std::time::{Duration, Instant};

use gottwoapples_game::entity::{GameThread, read_matrix_veh};
use gottwoapples_game::mem::{PoolSlab, USER_MIN_ADDR};
use gottwoapples_game::ped::model_req::ModelRequestBook;
use gottwoapples_game::ped::pose::{
    BoneTransform, CORE_BONE_COUNT, PALETTE_LEN, RetargetMode, capture_canonical_pose,
    entity_tilt_quat, reconstruct_canonical_rotations,
};
use gottwoapples_game::ped::skeleton::{
    SkeletonCache, build_skeleton_cache, cache_matches_live, read_canonical_object_transforms,
    resolve_ped_skeleton_chain,
};
use gottwoapples_game::ped::{
    AiLockOptions, CopyHandle, CopySpawnOptions, InvincibilityMode, PedContext, PedOrderTier,
    SpawnError, clear_ped_tasks_pub, despawn_player_copy, phys_freeze_entity,
    place_ped_kinematic_root, read_ped_model_hash64, release_all_model_requests,
    set_entity_collision, set_ped_can_ragdoll, spawn_player_copy,
};
use gottwoapples_game::rva::RvaTable;

use crate::logger::LogHandle;
use crate::pose::hooks::{PoseHookEngine, SkinMtxHitStats};
use crate::pose::probe::SkeletonProbe;
use crate::profiler::MpProfiler;

/// Horizontal offset to the local player's right in metres.
pub const MIRROR_RIGHT_OFFSET_M: f32 = 1.5;

/// Copy slot index dedicated to the Phase 1 local mirror ped inside [`PoseHookEngine`].
const MIRROR_COPY_SLOT: usize = 0;

/// Verified fallback protagonist hashes (`config/rvas.json:100-101`).
const FALLBACK_LUCIA_HASH: u64 = 0x6B13_B6B4_3F95_9856;
const FALLBACK_JASON_HASH: u64 = 0xFBF1_DAE4_1545_B75D;

/// Interval for periodic 5-second mirror diagnostics to `GotTwoApplesMP.log`.
const MIRROR_STATS_INTERVAL: Duration = Duration::from_secs(5);

/// Desired model policy for the Phase 1 mirror ped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MirrorModelSpec {
    /// Always match the local player's current model.
    SameAsLocal,
    /// Lucia (`protag_model_hash_0`).
    Lucia,
    /// Jason (`protag_model_hash_1`).
    Jason,
    /// Opposite protagonist (Jason -> Lucia, anything else -> Jason).
    OtherProtag,
    /// Explicit 64-bit model hash from `mp.ini` or sampled live NPC.
    Hash(u64),
}

impl MirrorModelSpec {
    /// Parses `[debug] mirror_model` from `mp.ini`.
    pub fn parse(raw: &str) -> Self {
        let s = raw.trim();
        if s.is_empty() {
            return Self::SameAsLocal;
        }
        let lower = s.to_ascii_lowercase();
        match lower.as_str() {
            "same" | "local" | "player" | "0" => Self::SameAsLocal,
            "lucia" | "protag0" => Self::Lucia,
            "jason" | "protag1" => Self::Jason,
            "other" | "swap" | "opposite" => Self::OtherProtag,
            _ => {
                if let Some(hex) = lower.strip_prefix("0x") {
                    if let Ok(h) = u64::from_str_radix(hex, 16)
                        && h != 0
                    {
                        return Self::Hash(h);
                    }
                } else if let Ok(h) = lower.parse::<u64>()
                    && h != 0
                {
                    return Self::Hash(h);
                }
                Self::SameAsLocal
            }
        }
    }

    /// Resolves this policy into a concrete 64-bit model hash given the local player's model & `RvaTable`.
    pub fn resolve_hash(&self, local_model: u64, rvas: &RvaTable) -> u64 {
        let lucia = if rvas.protag_model_hash_0 != 0 {
            rvas.protag_model_hash_0
        } else {
            FALLBACK_LUCIA_HASH
        };
        let jason = if rvas.protag_model_hash_1 != 0 {
            rvas.protag_model_hash_1
        } else {
            FALLBACK_JASON_HASH
        };
        match *self {
            Self::SameAsLocal => {
                if local_model != 0 {
                    local_model
                } else {
                    jason
                }
            }
            Self::Lucia => lucia,
            Self::Jason => jason,
            Self::OtherProtag => {
                if local_model == jason {
                    lucia
                } else {
                    jason
                }
            }
            Self::Hash(h) => h,
        }
    }

    pub fn label(&self) -> String {
        match *self {
            Self::SameAsLocal => "same".into(),
            Self::Lucia => "lucia".into(),
            Self::Jason => "jason".into(),
            Self::OtherProtag => "other_protag".into(),
            Self::Hash(h) => format!("0x{h:016X}"),
        }
    }
}

/// Phase 1 local mirror-bones controller driven on `MainTick`.
pub struct MirrorPedController {
    enabled: bool,
    cycle_key_vk: u32,
    cycle_key_was_down: bool,
    custom_ini_spec: Option<MirrorModelSpec>,
    active_spec: MirrorModelSpec,
    cycle_index: usize,
    retarget_mode: RetargetMode,

    models: ModelRequestBook,
    copy: Option<CopyHandle>,
    local_cache: Option<SkeletonCache>,
    copy_cache: Option<SkeletonCache>,
    copy_topo_gen: u64,
    local_obj_scratch: Vec<BoneTransform>,

    epoch: Instant,
    last_spawn_log_at: Instant,
    last_stats_at: Instant,
    last_stats_hits: SkinMtxHitStats,
    window_frames: u32,
    window_us_sum: u64,
    window_us_max: u32,
}

impl MirrorPedController {
    pub fn new(enabled: bool, mirror_model_raw: &str, cycle_key_vk: u32) -> Self {
        let initial_spec = MirrorModelSpec::parse(mirror_model_raw);
        let custom_ini_spec = match &initial_spec {
            MirrorModelSpec::Hash(_) => Some(initial_spec.clone()),
            _ => None,
        };
        let now = Instant::now();
        Self {
            enabled,
            cycle_key_vk,
            cycle_key_was_down: false,
            custom_ini_spec,
            active_spec: initial_spec,
            cycle_index: 0,
            retarget_mode: RetargetMode::RestNormalized,
            models: ModelRequestBook::default(),
            copy: None,
            local_cache: None,
            copy_cache: None,
            copy_topo_gen: 0,
            local_obj_scratch: Vec::with_capacity(256),
            epoch: now,
            last_spawn_log_at: now - Duration::from_secs(10),
            last_stats_at: now,
            last_stats_hits: SkinMtxHitStats::default(),
            window_frames: 0,
            window_us_sum: 0,
            window_us_max: 0,
        }
    }

    /// Returns the currently live mirror copy's `CPed*` pointer (for Phase 0 Check R1/R3/R6).
    #[inline]
    pub fn copy_ped_ptr(&self) -> Option<u64> {
        self.copy
            .as_ref()
            .filter(|c| c.is_valid())
            .map(|c| c.entity)
    }

    /// Tears down the mirror ped safely on the game thread (unregistering `skin_mtx` first!).
    pub fn despawn_copy(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        engine: &PoseHookEngine,
        logger: &LogHandle,
        reason: &str,
    ) {
        engine.unregister_copy_slot(MIRROR_COPY_SLOT);
        self.copy_cache = None;
        if let Some(mut handle) = self.copy.take() {
            let outcome = despawn_player_copy(gt, ctx, &mut handle);
            logger.info(format!(
                "[POSE-MIRROR] Despawned mirror ped 0x{:X} ({reason}): {outcome:?}",
                handle.entity
            ));
        }
    }

    /// Releases outstanding model streaming requests on shutdown.
    pub fn release_models(&mut self, gt: &GameThread, ctx: &PedContext<'_>) {
        let _ = release_all_model_requests(gt, ctx, &mut self.models);
    }

    /// Runs one `MainTick` frame of the Phase 1 mirror prototype.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        gt: &GameThread,
        ctx: &PedContext<'_>,
        local_ped: u64,
        engine: &PoseHookEngine,
        mut probe: Option<&mut SkeletonProbe>,
        profiler: &MpProfiler,
        logger: &LogHandle,
        now: Instant,
    ) {
        if !self.enabled || (local_ped as usize) < USER_MIN_ADDR {
            return;
        }
        let t0 = Instant::now();
        let now_ms = self.epoch.elapsed().as_secs_f64() * 1000.0;

        // 1. Poll live model-cycle debug key (default F9).
        if self.cycle_key_vk != 0 {
            let down = crate::input::foreground_is_our_process()
                && crate::input::key_down(self.cycle_key_vk as i32);
            if down && !self.cycle_key_was_down {
                self.cycle_mirror_model(ctx, local_ped, logger);
            }
            self.cycle_key_was_down = down;
        }

        // 2. Read local player transform, model hash, and crSkeleton*.
        let Some(local_tf) = read_matrix_veh(local_ped as usize, ctx.rvas) else {
            return;
        };
        let local_pos = local_tf.pos;
        let local_heading_deg = local_tf.heading_deg();
        let local_model = read_ped_model_hash64(ctx, local_ped);
        let desired_model = self.active_spec.resolve_hash(local_model, ctx.rvas);

        let local_chain = resolve_ped_skeleton_chain(gt, ctx.base, ctx.rvas, local_ped);
        if !local_chain.is_valid() {
            return;
        }
        let local_skel = local_chain.skel;
        let local_cache_ok = self
            .local_cache
            .as_ref()
            .and_then(|c| cache_matches_live(c, local_skel))
            .is_some();
        if !local_cache_ok {
            if let Some(c) = build_skeleton_cache(gt, ctx.base, ctx.rvas, local_skel) {
                logger.important(format!(
                    "[POSE-MIRROR] Local skeleton cached: ped=0x{:X} skel=0x{:X} model=0x{:016X} bones={}/{} slots={} palette_core={}/{} extra={}/{}",
                    local_ped,
                    c.header.skel,
                    local_model,
                    c.header.part0_bones,
                    c.header.total_bones,
                    c.header.n_slots,
                    c.bind.mapped_core_count,
                    CORE_BONE_COUNT,
                    c.bind.mapped_extra_count,
                    PALETTE_LEN - CORE_BONE_COUNT,
                ));
                self.local_cache = Some(c);
            } else {
                return;
            }
        }
        if let Some(ref local_cache) = self.local_cache {
            // Keep tear-free local capture enabled inside `skin_mtx_ped`.
            engine.set_local_capture_target(
                local_ped,
                local_cache.header.skel,
                local_cache.header.total_bones,
                local_cache.header.n_slots,
                &local_cache.bind.palette_bone_idx,
            );
        } else {
            return;
        }

        // Compute horizontal target position 1.5 m to the local player's right (stays level even
        // when the player ragdolls/tilts).
        let (sn, cs) = local_heading_deg.to_radians().sin_cos();
        let mirror_pos = [
            local_pos[0] + cs * MIRROR_RIGHT_OFFSET_M,
            local_pos[1] + sn * MIRROR_RIGHT_OFFSET_M,
            local_pos[2],
        ];

        // 3. Ensure mirror copy is live AND has the desired model.
        let need_respawn = match self.copy.as_ref() {
            None => true,
            Some(c) => !c.is_live(ctx.ped_slab) || c.model_hash != desired_model,
        };
        if need_respawn {
            if self.copy.is_some() {
                self.despawn_copy(gt, ctx, engine, logger, "model switch or despawned");
            }
            let opts = CopySpawnOptions {
                tier: PedOrderTier::Friend,
                ai_lock: AiLockOptions::default(),
                invincibility: InvincibilityMode::Full,
                fallback_model_hash: 0,
                allow_fallback_while_loading: false,
                initial_outfit_hash: 0,
            };
            match spawn_player_copy(
                gt,
                ctx,
                &mut self.models,
                desired_model,
                mirror_pos,
                local_heading_deg,
                opts,
                now_ms,
            ) {
                Ok(mut handle) => {
                    // Lock mirror ped for clean 1:1 kinematic + skin_mtx pose playback.
                    if let Some(sh) = handle.ensure_script_handle(gt, ctx) {
                        clear_ped_tasks_pub(gt, ctx, sh);
                    }
                    let _ = set_ped_can_ragdoll(gt, ctx, handle.entity, false);
                    let _ = set_entity_collision(gt, ctx, handle.entity, false);
                    let _ = phys_freeze_entity(gt, ctx, handle.entity);
                    logger.important(format!(
                        "[POSE-MIRROR] Spawned mirror ped=0x{:X} ent_id={} model=0x{:016X} (spec='{}') at [{:.2},{:.2},{:.2}]",
                        handle.entity,
                        handle.entity_id,
                        handle.model_hash,
                        self.active_spec.label(),
                        mirror_pos[0],
                        mirror_pos[1],
                        mirror_pos[2],
                    ));
                    self.copy = Some(handle);
                }
                Err(SpawnError::ModelLoading(_)) => {
                    // Async streaming in progress; retry next frame silently.
                    self.record_timing(t0, profiler);
                    return;
                }
                Err(e) => {
                    if now.duration_since(self.last_spawn_log_at) >= Duration::from_secs(3) {
                        self.last_spawn_log_at = now;
                        logger.warn(format!(
                            "[POSE-MIRROR] Waiting/failed to spawn mirror model 0x{:016X}: {e:?}",
                            desired_model
                        ));
                    }
                    self.record_timing(t0, profiler);
                    return;
                }
            }
        }

        // 4. Drive mirror ped's root kinematically 1.5 m to the local player's right.
        let Some(ref mut copy) = self.copy else {
            self.record_timing(t0, profiler);
            return;
        };
        let copy_ped = copy.entity;
        let copy_model = copy.model_hash;
        let copy_sh = copy.ensure_script_handle(gt, ctx);
        let copy_cur_pos = read_matrix_veh(copy_ped as usize, ctx.rvas).map(|t| t.pos);
        let _ = place_ped_kinematic_root(
            gt,
            ctx,
            copy_ped,
            copy_sh,
            copy_cur_pos,
            mirror_pos,
            local_heading_deg,
        );

        // 5. Resolve & cache mirror copy's crSkeleton*.
        let copy_chain = resolve_ped_skeleton_chain(gt, ctx.base, ctx.rvas, copy_ped);
        if !copy_chain.is_valid() {
            self.record_timing(t0, profiler);
            return;
        }
        let copy_skel = copy_chain.skel;
        let copy_cache_ok = self
            .copy_cache
            .as_ref()
            .and_then(|c| cache_matches_live(c, copy_skel))
            .is_some();
        if !copy_cache_ok {
            if let Some(c) = build_skeleton_cache(gt, ctx.base, ctx.rvas, copy_skel) {
                self.copy_topo_gen = self.copy_topo_gen.wrapping_add(1).max(1);
                logger.important(format!(
                    "[POSE-MIRROR] Copy skeleton cached: ped=0x{:X} skel=0x{:X} model=0x{:016X} bones={}/{} slots={} topo={} palette_core={}/{} extra={}/{} humanoid={} mode={:?}",
                    copy_ped,
                    c.header.skel,
                    copy_model,
                    c.header.part0_bones,
                    c.header.total_bones,
                    c.header.n_slots,
                    c.bind.topo_entries.len(),
                    c.bind.mapped_core_count,
                    CORE_BONE_COUNT,
                    c.bind.mapped_extra_count,
                    PALETTE_LEN - CORE_BONE_COUNT,
                    c.bind.is_humanoid(),
                    self.retarget_mode,
                ));
                if let Some(p) = probe.as_deref_mut() {
                    p.maybe_compare_r6(copy_model, &c.bind, "mirror_copy", logger);
                }
                self.copy_cache = Some(c);
            } else {
                self.record_timing(t0, profiler);
                return;
            }
        }

        let (copy_skel_hdr, copy_mapped_core) = {
            let (Some(local_cache), Some(copy_cache)) =
                (self.local_cache.as_ref(), self.copy_cache.as_ref())
            else {
                self.record_timing(t0, profiler);
                return;
            };
            if !copy_cache.bind.is_humanoid() || !local_cache.bind.is_humanoid() {
                engine.unregister_copy_slot(MIRROR_COPY_SLOT);
                self.record_timing(t0, profiler);
                return;
            }

            // 6. Capture local player's canonical pose (prefer tear-free `skin_mtx_ped` snapshot;
            //    fall back to direct `veh_read` from `local_skel` if snapshot hasn't fired yet).
            let nb_local = local_cache.header.total_bones_usize();
            if self.local_obj_scratch.len() < nb_local {
                self.local_obj_scratch
                    .resize(nb_local, BoneTransform::default());
            }
            let mut populated = 0usize;
            if let Some(snap) = engine.latest_local_snapshot()
                && snap.skel == local_cache.header.skel
                && snap.total_bones == local_cache.header.total_bones
            {
                for k in 0..PALETTE_LEN {
                    if (snap.valid_mask & (1u64 << k)) != 0 {
                        let b_idx = local_cache.bind.palette_bone_idx[k];
                        if b_idx >= 0 && (b_idx as usize) < nb_local {
                            self.local_obj_scratch[b_idx as usize] = snap.palette_bones[k];
                            populated += 1;
                        }
                    }
                }
            }
            if populated < 12 {
                populated = read_canonical_object_transforms(
                    &local_cache.header,
                    &local_cache.bind,
                    &mut self.local_obj_scratch,
                );
            }

            if populated >= 12 {
                let root_tilt = entity_tilt_quat(local_tf.right, local_tf.forward, local_tf.up);
                if let Some(canonical) = capture_canonical_pose(
                    &local_cache.bind,
                    &self.local_obj_scratch,
                    root_tilt,
                    self.retarget_mode,
                ) {
                    let recon = reconstruct_canonical_rotations(&canonical, &copy_cache.bind);
                    engine.publish_copy_pose(
                        MIRROR_COPY_SLOT,
                        copy_ped,
                        copy_cache.header.skel,
                        copy_cache.header.total_bones,
                        copy_cache.header.n_slots,
                        self.copy_topo_gen,
                        &copy_cache.bind,
                        recon,
                        1.0,
                    );
                }
            }
            (copy_cache.header, copy_cache.bind.mapped_core_count)
        };

        // 7. Record frame timing into profiler & emit 5-second mirror diagnostics.
        self.record_timing(t0, profiler);
        if now.duration_since(self.last_stats_at) >= MIRROR_STATS_INTERVAL {
            let stats = engine.hit_stats();
            let d = stats.delta_since(self.last_stats_hits);
            self.last_stats_at = now;
            self.last_stats_hits = stats;
            let avg_ms = if self.window_frames > 0 {
                (self.window_us_sum as f64 / f64::from(self.window_frames)) * 0.001
            } else {
                0.0
            };
            let max_ms = f64::from(self.window_us_max) * 0.001;
            self.window_frames = 0;
            self.window_us_sum = 0;
            self.window_us_max = 0;

            logger.info(format!(
                "[POSE-MIRROR] 5s: copy_ped=0x{:X} skel=0x{:X} model=0x{:016X} ({}) bones={}/{} pal={}/{} | hits(5s): ped={} base={} lod={} mp3x4={} mpdq={} applied={} (last_bones={}) | mirror_ms avg={:.3} max={:.3}",
                copy_ped,
                copy_skel_hdr.skel,
                copy_model,
                self.active_spec.label(),
                copy_skel_hdr.part0_bones,
                copy_skel_hdr.total_bones,
                copy_mapped_core,
                CORE_BONE_COUNT,
                d.copy_hits_ped,
                d.copy_hits_base,
                d.copy_hits_lod,
                d.copy_hits_mp_3x4,
                d.copy_hits_mp_dq,
                d.applied_calls,
                d.last_applied_bones,
                avg_ms,
                max_ms,
            ));
        }
    }

    fn cycle_mirror_model(&mut self, ctx: &PedContext<'_>, local_ped: u64, logger: &LogHandle) {
        let mut choices = vec![
            MirrorModelSpec::SameAsLocal,
            MirrorModelSpec::Lucia,
            MirrorModelSpec::Jason,
        ];
        if let Some(ref custom) = self.custom_ini_spec {
            choices.push(custom.clone());
        }
        if let Some(slab) = ctx.ped_slab
            && let Some(npc_hash) = find_live_non_protag_npc_hash(ctx, slab, local_ped, self.copy_ped_ptr())
        {
            choices.push(MirrorModelSpec::Hash(npc_hash));
        }
        self.cycle_index = (self.cycle_index + 1) % choices.len();
        self.active_spec = choices[self.cycle_index].clone();
        logger.important(format!(
            "[POSE-MIRROR] Cycled mirror model via key 0x{:02X} ({}) -> '{}'",
            self.cycle_key_vk,
            crate::config::vk_display_name(self.cycle_key_vk),
            self.active_spec.label()
        ));
    }

    #[inline]
    fn record_timing(&mut self, t0: Instant, profiler: &MpProfiler) {
        let us = t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
        self.window_frames = self.window_frames.saturating_add(1);
        self.window_us_sum = self.window_us_sum.saturating_add(u64::from(us));
        self.window_us_max = self.window_us_max.max(us);
        profiler.record_pose_mirror_us(us);
    }
}

/// Finds the first live non-protagonist NPC model hash in `ped_slab` so F9 cycling can also
/// test cross-model retargeting against an already-loaded ambient NPC model in the world.
fn find_live_non_protag_npc_hash(
    ctx: &PedContext<'_>,
    slab: &PoolSlab,
    local_ped: u64,
    copy_ped: Option<u64>,
) -> Option<u64> {
    let lucia = if ctx.rvas.protag_model_hash_0 != 0 {
        ctx.rvas.protag_model_hash_0
    } else {
        FALLBACK_LUCIA_HASH
    };
    let jason = if ctx.rvas.protag_model_hash_1 != 0 {
        ctx.rvas.protag_model_hash_1
    } else {
        FALLBACK_JASON_HASH
    };
    for slot in 0..slab.max_count {
        let Some(ent) = slab.entity_ptr(slot) else {
            continue;
        };
        let ent_u64 = ent as u64;
        if ent_u64 == local_ped || Some(ent_u64) == copy_ped {
            continue;
        }
        if slab.slot_if_live(ent, None).is_none() {
            continue;
        }
        let h = read_ped_model_hash64(ctx, ent_u64);
        if h != 0 && h != lucia && h != jason {
            return Some(h);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_model_spec_parses_names_and_hex_hashes() {
        let mut rvas = RvaTable::default();
        rvas.protag_model_hash_0 = 0x6B13_B6B4_3F95_9856;
        rvas.protag_model_hash_1 = 0xFBF1_DAE4_1545_B75D;

        assert_eq!(MirrorModelSpec::parse(""), MirrorModelSpec::SameAsLocal);
        assert_eq!(MirrorModelSpec::parse("same"), MirrorModelSpec::SameAsLocal);
        assert_eq!(MirrorModelSpec::parse("Lucia"), MirrorModelSpec::Lucia);
        assert_eq!(MirrorModelSpec::parse("jason"), MirrorModelSpec::Jason);
        assert_eq!(MirrorModelSpec::parse("other"), MirrorModelSpec::OtherProtag);
        assert_eq!(
            MirrorModelSpec::parse("0x1122334455667788"),
            MirrorModelSpec::Hash(0x1122_3344_5566_7788)
        );
        assert_eq!(
            MirrorModelSpec::OtherProtag.resolve_hash(rvas.protag_model_hash_1, &rvas),
            rvas.protag_model_hash_0
        );
        assert_eq!(
            MirrorModelSpec::OtherProtag.resolve_hash(rvas.protag_model_hash_0, &rvas),
            rvas.protag_model_hash_1
        );
    }
}
