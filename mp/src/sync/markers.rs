// SPDX-License-Identifier: GPL-3.0-or-later
//! Remote player map/radar blips and simple floating nameplates (`sync_markers`).
//!
//! Registered in [`crate::sync::modules`] AFTER `players` (so `SyncWorld.player_copies` and
//! `SyncWorld.player_positions` are fresh for the current frame) and BEFORE `mission_lock` (so
//! every live blip handle we create is recorded in `SyncWorld.marker_blips` before `mission_lock`
//! sweeps the blip pool).
//!
//! Design:
//! - **Nameplates:** super simple — just the player's name in small plain white text with a thin
//!   dark drop-shadow above their head (no boxes, pills, icons, health bars, or distance). Hidden
//!   when behind the camera, off screen, farther than ~150 m, or while paused. Computed once per
//!   frame on `MainTick` and published to `gottwoapples_mp_ui::nameplates` via a non-blocking
//!   buffer so `Present` never blocks and preserves the 0.000 ms idle path when no peers exist.
//! - **Player blips:** long-range map-wide blips on both the pause map and radar, labelled with
//!   the player's name and coloured deterministically per player. Prefers an entity-attached blip
//!   on the remote copy ped (follows automatically on foot and in vehicles); falls back to a
//!   coords blip moved via `SET_BLIP_COORDS` when a far player has no copy ped yet (or if entity
//!   blip creation fails). Every created blip is destroyed cleanly on player leave, toggle-off,
//!   or session end — never leaked.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::ThreadId;

use gottwoapples_game::blips::{
    BlipCapabilities, OwnedBlip, create_coords_blip, create_entity_blip, destroy_blip,
    destroy_vanished_blip, ensure_blip_long_range, is_blip_live, peer_color_hash, set_blip_color,
    set_blip_coords, set_blip_text,
};
use gottwoapples_game::camera::{CameraFrame, project_point_aspect_independent, read_camera_frame};
use gottwoapples_game::entity::{
    GameThread, read_matrix_in_slab, read_matrix_veh, read_position_veh,
};
use gottwoapples_game::mem::{USER_MIN_ADDR, veh_read};
use gottwoapples_game::pools::WorldPools;
use gottwoapples_game::rva::RvaTable;
use gottwoapples_mp_ui::{
    MAX_NAMEPLATES, NameplateEntry, clear_nameplates, last_viewport_size, publish_nameplates,
    truncate_nameplate_label,
};

use crate::logger::LogHandle;
use crate::session::{RosterChange, RosterPlayer};
use crate::sync::world::{RemotePlayerPos, with_world};
use crate::sync::{SessionStartInfo, SyncModule, TickCtx};

/// Maximum distance (meters) at which a remote player's floating nameplate is shown.
pub const NAMEPLATE_MAX_DIST_M: f32 = 150.0;

/// Head anchor vertical offset (meters above ped origin) by posture.
pub const HEAD_OFFSET_STANDING_M: f32 = 1.05;
pub const HEAD_OFFSET_CROUCHED_M: f32 = 0.80;
pub const HEAD_OFFSET_VEHICLE_M: f32 = 1.00;
pub const HEAD_OFFSET_DEAD_M: f32 = 0.50;

/// Minimum distance (meters) before a far-player coords blip is moved via `SET_BLIP_COORDS`.
pub const COORDS_MOVE_THRESHOLD_M: f32 = 0.75;

/// Ticks to wait before retrying after coords-blip creation fails.
pub const BLIP_RETRY_COOLDOWN_TICKS: u64 = 60;

/// Periodic liveness check cadence (ticks, ~1.5 s at 60 fps) against `g_BlipManager`.
pub const BLIP_HEALTH_CHECK_INTERVAL_TICKS: u64 = 90;

static NAMEPLATES_ENABLED: AtomicBool = AtomicBool::new(true);
static PLAYER_BLIPS_ENABLED: AtomicBool = AtomicBool::new(true);

/// Enables or disables floating remote-player nameplates (default `true`).
///
/// Exposed for Settings integration without touching `runtime.rs` / `menu.rs` / `config.rs`.
pub fn set_nameplates_enabled(enabled: bool) {
    NAMEPLATES_ENABLED.store(enabled, Ordering::Release);
    if !enabled {
        clear_nameplates();
    }
}

/// Returns whether floating remote-player nameplates are currently enabled.
#[inline]
pub fn nameplates_enabled() -> bool {
    NAMEPLATES_ENABLED.load(Ordering::Acquire)
}

/// Enables or disables map/radar player blips (default `true`).
///
/// Exposed for Settings integration without touching `runtime.rs` / `menu.rs` / `config.rs`.
pub fn set_player_blips_enabled(enabled: bool) {
    PLAYER_BLIPS_ENABLED.store(enabled, Ordering::Release);
}

/// Returns whether map/radar player blips are currently enabled.
#[inline]
pub fn player_blips_enabled() -> bool {
    PLAYER_BLIPS_ENABLED.load(Ordering::Acquire)
}

#[inline]
fn dist_3d(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

#[inline]
fn is_valid_world_pos(p: [f32; 3]) -> bool {
    p.iter().all(|v| v.is_finite() && v.abs() < 100_000.0)
}

/// Computes the 3D head-anchor position for a remote player's nameplate.
///
/// Uses `live_pos` (and `live_up` when seated in a tilted vehicle) if valid,
/// falling back to `fallback_pos` when no live copy ped transform is readable.
pub fn compute_head_anchor(
    live_pos: Option<[f32; 3]>,
    live_up: Option<[f32; 3]>,
    fallback_pos: [f32; 3],
    in_vehicle: bool,
    crouched: bool,
    dead: bool,
) -> Option<[f32; 3]> {
    let valid_live = live_pos.filter(|&p| {
        is_valid_world_pos(p)
            && !(p[0] == 0.0
                && p[1] == 0.0
                && p[2] == 0.0
                && (fallback_pos[0] != 0.0 || fallback_pos[1] != 0.0 || fallback_pos[2] != 0.0))
    });
    let base = valid_live.or_else(|| is_valid_world_pos(fallback_pos).then_some(fallback_pos))?;
    let height_m = if dead {
        HEAD_OFFSET_DEAD_M
    } else if crouched {
        HEAD_OFFSET_CROUCHED_M
    } else if in_vehicle {
        HEAD_OFFSET_VEHICLE_M
    } else {
        HEAD_OFFSET_STANDING_M
    };

    if in_vehicle
        && !dead
        && let Some(u) = live_up
        && u.iter().all(|v| v.is_finite())
    {
        let ulen = (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt();
        if (0.5..=1.5).contains(&ulen) && u[2] / ulen > 0.5 {
            return Some([
                base[0] + (u[0] / ulen) * height_m,
                base[1] + (u[1] / ulen) * height_m,
                base[2] + (u[2] / ulen) * height_m,
            ]);
        }
    }
    Some([base[0], base[1], base[2] + height_m])
}

/// Projects a batch of remote player nameplate candidates through `cam` for a
/// viewport of `(viewport_w, viewport_h)`, returning closest-first visible entries
/// capped at [`MAX_NAMEPLATES`].
pub fn build_visible_nameplates(
    cam: &CameraFrame,
    viewport_w: u32,
    viewport_h: u32,
    peers: &[(u16, &str, [f32; 3])],
) -> Vec<NameplateEntry> {
    if peers.is_empty() || viewport_w == 0 || viewport_h == 0 {
        return Vec::new();
    }
    let aspect = (viewport_w as f32 / viewport_h as f32).max(0.1);
    let mut out = Vec::with_capacity(peers.len().min(MAX_NAMEPLATES));

    for &(_player_id, raw_name, head_world) in peers {
        let label = truncate_nameplate_label(raw_name);
        if label.is_empty() {
            continue;
        }
        let Some(proj) = project_point_aspect_independent(head_world, cam, NAMEPLATE_MAX_DIST_M)
        else {
            continue;
        };
        let ndc_x = proj.x_by_aspect / aspect;
        if !ndc_x.is_finite() || ndc_x.abs() > 1.0 {
            continue;
        }
        out.push(NameplateEntry {
            label,
            x_by_aspect: proj.x_by_aspect,
            ndc_y: proj.ndc_y,
            dist_m: proj.dist_m,
        });
    }

    out.sort_by(|a, b| a.dist_m.total_cmp(&b.dist_m));
    out.truncate(MAX_NAMEPLATES);
    out
}

// ---------------------------------------------------------------------------
// Pure Blip Lifecycle Bookkeeping (entity-preferred with far-player coords fallback)
// ---------------------------------------------------------------------------

/// Current backing mode for one remote player's map/radar blip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BlipKind {
    Entity(u64),
    Coords([f32; 3]),
}

/// Snapshot of one remote player's marker inputs on the current tick.
#[derive(Clone, Copy, Debug)]
pub struct BlipTarget<'a> {
    pub player_id: u16,
    pub name: &'a str,
    /// Live copy ped pointer (`0` when far / not yet spawned).
    pub live_ped: u64,
    /// Best known world position (live ped position if readable, else `PlayerState.pos`).
    pub pos: [f32; 3],
}

/// Minimal engine operation planned by [`BlipBook::plan`].
#[derive(Clone, Debug, PartialEq)]
pub enum BlipOp {
    Remove {
        player_id: u16,
        reason: &'static str,
    },
    CreateEntity {
        player_id: u16,
        ped: u64,
        name: String,
    },
    CreateCoords {
        player_id: u16,
        pos: [f32; 3],
        name: String,
    },
    MoveCoords {
        player_id: u16,
        pos: [f32; 3],
    },
    SetName {
        player_id: u16,
        name: String,
    },
}

#[derive(Clone, Debug)]
struct BlipBookEntry {
    player_id: u16,
    kind: Option<BlipKind>,
    name: String,
    failed_entity_ped: u64,
    retry_after_tick: u64,
}

/// Pure, unit-testable state machine tracking one map/radar blip per remote player.
///
/// Prefers an entity-attached blip on the player's live copy ped; falls back to
/// a coords blip at their last known position when no copy exists (far players
/// or entity-blip failure), upgrades back to an entity blip once the copy spawns,
/// moves coords blips beyond [`COORDS_MOVE_THRESHOLD_M`], and removes blips when
/// players leave or blips are disabled.
#[derive(Clone, Debug, Default)]
pub struct BlipBook {
    entries: Vec<BlipBookEntry>,
}

impl BlipBook {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn active_count(&self) -> usize {
        self.entries.iter().filter(|e| e.kind.is_some()).count()
    }

    pub fn tracked_kind(&self, player_id: u16) -> Option<BlipKind> {
        self.entries
            .iter()
            .find(|e| e.player_id == player_id)
            .and_then(|e| e.kind)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Computes the minimal list of blip operations to reconcile `targets` on `tick`.
    pub fn plan(
        &mut self,
        enabled: bool,
        caps: BlipCapabilities,
        tick: u64,
        targets: &[BlipTarget<'_>],
    ) -> Vec<BlipOp> {
        let mut ops = Vec::new();
        if !enabled || !caps.any_create() {
            let reason = if !enabled {
                "blips disabled"
            } else {
                "blip RVAs unavailable"
            };
            for e in &self.entries {
                if e.kind.is_some() {
                    ops.push(BlipOp::Remove {
                        player_id: e.player_id,
                        reason,
                    });
                }
            }
            return ops;
        }

        // 1. Remove blips for players who left or timed out.
        let mut gone_ids = Vec::new();
        for e in &self.entries {
            if !targets.iter().any(|t| t.player_id == e.player_id) {
                if e.kind.is_some() {
                    ops.push(BlipOp::Remove {
                        player_id: e.player_id,
                        reason: "player left",
                    });
                }
                gone_ids.push(e.player_id);
            }
        }
        if !gone_ids.is_empty() {
            self.entries.retain(|e| !gone_ids.contains(&e.player_id));
        }

        // 2. Reconcile each active remote player.
        for t in targets {
            let idx = match self.entries.iter().position(|e| e.player_id == t.player_id) {
                Some(i) => i,
                None => {
                    self.entries.push(BlipBookEntry {
                        player_id: t.player_id,
                        kind: None,
                        name: String::new(),
                        failed_entity_ped: 0,
                        retry_after_tick: 0,
                    });
                    self.entries.len() - 1
                }
            };
            let e = &mut self.entries[idx];
            let ped_valid = (t.live_ped as usize) >= USER_MIN_ADDR;
            let can_try_entity = caps.can_entity && ped_valid && e.failed_entity_ped != t.live_ped;
            let pos_valid = is_valid_world_pos(t.pos);

            match e.kind {
                Some(BlipKind::Entity(old_ped)) => {
                    if ped_valid && old_ped == t.live_ped {
                        if caps.can_text && e.name != t.name {
                            ops.push(BlipOp::SetName {
                                player_id: t.player_id,
                                name: t.name.to_owned(),
                            });
                        }
                    } else {
                        ops.push(BlipOp::Remove {
                            player_id: t.player_id,
                            reason: if ped_valid {
                                "copy ped replaced"
                            } else {
                                "copy ped despawned"
                            },
                        });
                        if can_try_entity {
                            ops.push(BlipOp::CreateEntity {
                                player_id: t.player_id,
                                ped: t.live_ped,
                                name: t.name.to_owned(),
                            });
                        } else if caps.can_coords && pos_valid {
                            ops.push(BlipOp::CreateCoords {
                                player_id: t.player_id,
                                pos: t.pos,
                                name: t.name.to_owned(),
                            });
                        }
                    }
                }
                Some(BlipKind::Coords(last_pos)) => {
                    if can_try_entity {
                        ops.push(BlipOp::Remove {
                            player_id: t.player_id,
                            reason: "upgrading to entity blip",
                        });
                        ops.push(BlipOp::CreateEntity {
                            player_id: t.player_id,
                            ped: t.live_ped,
                            name: t.name.to_owned(),
                        });
                    } else {
                        if caps.can_move
                            && pos_valid
                            && dist_3d(last_pos, t.pos) >= COORDS_MOVE_THRESHOLD_M
                        {
                            ops.push(BlipOp::MoveCoords {
                                player_id: t.player_id,
                                pos: t.pos,
                            });
                        }
                        if caps.can_text && e.name != t.name {
                            ops.push(BlipOp::SetName {
                                player_id: t.player_id,
                                name: t.name.to_owned(),
                            });
                        }
                    }
                }
                None => {
                    if tick < e.retry_after_tick {
                        continue;
                    }
                    if can_try_entity {
                        ops.push(BlipOp::CreateEntity {
                            player_id: t.player_id,
                            ped: t.live_ped,
                            name: t.name.to_owned(),
                        });
                    } else if caps.can_coords && pos_valid {
                        ops.push(BlipOp::CreateCoords {
                            player_id: t.player_id,
                            pos: t.pos,
                            name: t.name.to_owned(),
                        });
                    }
                }
            }
        }

        ops
    }

    pub fn note_created_entity(&mut self, player_id: u16, ped: u64, name: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = Some(BlipKind::Entity(ped));
            e.name.clear();
            e.name.push_str(name);
            e.failed_entity_ped = 0;
            e.retry_after_tick = 0;
        }
    }

    pub fn note_created_coords(&mut self, player_id: u16, pos: [f32; 3], name: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = Some(BlipKind::Coords(pos));
            e.name.clear();
            e.name.push_str(name);
            e.retry_after_tick = 0;
        }
    }

    pub fn note_entity_failed(&mut self, player_id: u16, ped: u64, tick: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = None;
            e.failed_entity_ped = ped;
            // Allow immediate coords fallback on the next tick.
            e.retry_after_tick = tick;
        }
    }

    pub fn note_coords_failed(&mut self, player_id: u16, tick: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = None;
            e.retry_after_tick = tick.saturating_add(BLIP_RETRY_COOLDOWN_TICKS);
        }
    }

    pub fn note_moved_coords(&mut self, player_id: u16, pos: [f32; 3]) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id)
            && matches!(e.kind, Some(BlipKind::Coords(_)))
        {
            e.kind = Some(BlipKind::Coords(pos));
        }
    }

    pub fn note_named(&mut self, player_id: u16, name: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.name.clear();
            e.name.push_str(name);
        }
    }

    pub fn note_removed(&mut self, player_id: u16) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = None;
            e.name.clear();
        }
    }

    pub fn note_vanished(&mut self, player_id: u16, tick: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.player_id == player_id) {
            e.kind = None;
            e.name.clear();
            e.retry_after_tick = tick;
        }
    }
}

// ---------------------------------------------------------------------------
// Live Game-Thread MarkersModule
// ---------------------------------------------------------------------------

struct LiveMarkerBlip {
    player_id: u16,
    name: String,
    blip: OwnedBlip,
}

/// Built-in `markers` [`SyncModule`] managing map-wide player blips and simple nameplates.
pub struct MarkersModule {
    logger: Option<LogHandle>,
    session_active: bool,
    local_player_id: u16,
    frame: u64,
    roster_names: HashMap<u16, String>,
    pools: WorldPools,

    book: BlipBook,
    live_blips: Vec<LiveMarkerBlip>,
    deferred_destroys: Vec<OwnedBlip>,
    primary_style_failed: bool,
    published_any_nameplates: bool,

    // Per-session once-only logging guards.
    logged_blip_created: HashSet<u16>,
    logged_blip_failed: HashSet<u16>,
    logged_missing_blip_rvas: bool,
    logged_missing_text_rvas: bool,
    logged_cam_fail: bool,

    // Cached game-thread identity so `on_session_end` can destroy blips immediately on MainTick.
    game_thread_id: Option<ThreadId>,
    cached_title_base: u64,
    cached_rvas: Option<RvaTable>,
}

impl MarkersModule {
    pub fn new(logger: Option<LogHandle>) -> Self {
        Self {
            logger,
            session_active: false,
            local_player_id: 0,
            frame: 0,
            roster_names: HashMap::new(),
            pools: WorldPools::new(),
            book: BlipBook::new(),
            live_blips: Vec::new(),
            deferred_destroys: Vec::new(),
            primary_style_failed: false,
            published_any_nameplates: false,
            logged_blip_created: HashSet::new(),
            logged_blip_failed: HashSet::new(),
            logged_missing_blip_rvas: false,
            logged_missing_text_rvas: false,
            logged_cam_fail: false,
            game_thread_id: None,
            cached_title_base: 0,
            cached_rvas: None,
        }
    }

    #[inline]
    pub fn live_blip_count(&self) -> usize {
        self.live_blips.len()
    }

    fn log_info(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
            log.info(msg);
        }
    }

    fn log_warn(&self, ctx_logger: Option<&LogHandle>, msg: impl Into<String>) {
        if let Some(log) = ctx_logger.or(self.logger.as_ref()) {
            log.warn(msg);
        }
    }

    fn resolve_player_name(&self, player_id: u16, session_roster: &[RosterPlayer]) -> String {
        if let Some(n) = self.roster_names.get(&player_id)
            && !n.trim().is_empty()
        {
            return n.clone();
        }
        if let Some(p) = session_roster.iter().find(|p| p.id == player_id)
            && !p.name.trim().is_empty()
        {
            return p.name.clone();
        }
        format!("Player #{player_id}")
    }

    fn drain_deferred_destroys(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable) {
        if self.deferred_destroys.is_empty() {
            return;
        }
        let items = std::mem::take(&mut self.deferred_destroys);
        for b in items {
            destroy_blip(gt, base, rvas, b);
        }
    }

    fn remove_live_blip(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        player_id: u16,
    ) {
        if let Some(idx) = self.live_blips.iter().position(|b| b.player_id == player_id) {
            let entry = self.live_blips.remove(idx);
            let handle = entry.blip.handle();
            with_world(|w| {
                w.marker_blips.remove(&handle);
            });
            destroy_blip(gt, base, rvas, entry.blip);
        }
        self.book.note_removed(player_id);
    }

    fn destroy_all_blips_on_game_thread(&mut self, gt: &GameThread, base: u64, rvas: &RvaTable) {
        self.drain_deferred_destroys(gt, base, rvas);
        let live = std::mem::take(&mut self.live_blips);
        self.book.clear();
        with_world(|w| w.marker_blips.clear());
        for entry in live {
            destroy_blip(gt, base, rvas, entry.blip);
        }
    }

    fn step_blips(
        &mut self,
        gt: &GameThread,
        base: u64,
        rvas: &RvaTable,
        targets: &[BlipTarget<'_>],
        ctx_logger: Option<&LogHandle>,
    ) {
        let enabled = player_blips_enabled();
        let caps = BlipCapabilities::from_rvas(rvas);

        if enabled && !caps.any_create() {
            if !self.logged_missing_blip_rvas {
                self.logged_missing_blip_rvas = true;
                let reason =
                    BlipCapabilities::missing_core_reason(rvas).unwrap_or("missing blip RVAs");
                self.log_warn(
                    ctx_logger,
                    format!("[markers] player blips unavailable: {reason}"),
                );
            }
        } else if enabled && !caps.can_text && !self.logged_missing_text_rvas {
            self.logged_missing_text_rvas = true;
            self.log_info(
                ctx_logger,
                "[markers] blip_text_* RVAs missing: player blips will render without name labels",
            );
        }

        // Periodic health check against `g_BlipManager`: recreate if the engine deleted a blip.
        if enabled && caps.any_create() && self.frame % BLIP_HEALTH_CHECK_INTERVAL_TICKS == 0 {
            let mut vanished = Vec::new();
            let mut i = 0;
            while i < self.live_blips.len() {
                let h = self.live_blips[i].blip.handle();
                if !is_blip_live(gt, base, rvas, h) {
                    vanished.push(self.live_blips.remove(i));
                } else {
                    i += 1;
                }
            }
            for entry in vanished {
                let h = entry.blip.handle();
                with_world(|w| {
                    w.marker_blips.remove(&h);
                });
                destroy_vanished_blip(gt, base, rvas, entry.blip);
                self.book.note_vanished(entry.player_id, self.frame);
            }
        }

        let ops = self.book.plan(enabled, caps, self.frame, targets);
        if ops.is_empty() {
            return;
        }

        let primary_style = rvas.blip_style_coop_player as u32;
        let fallback_style = rvas.blip_style_coop_fallback as u32;
        let pick_styles = |primary_failed: bool| -> (u32, u32) {
            if !primary_failed && primary_style != 0 {
                (primary_style, fallback_style)
            } else {
                (fallback_style, 0)
            }
        };

        for op in ops {
            match op {
                BlipOp::Remove { player_id, .. } => {
                    self.remove_live_blip(gt, base, rvas, player_id);
                }
                BlipOp::CreateEntity {
                    player_id,
                    ped,
                    name,
                } => {
                    let (first, second) = pick_styles(self.primary_style_failed);
                    let mut used_style = first;
                    let mut created = create_entity_blip(gt, base, rvas, ped, first);
                    if created.is_none() && second != 0 && second != first {
                        self.primary_style_failed = true;
                        used_style = second;
                        created = create_entity_blip(gt, base, rvas, ped, second);
                    }
                    if let Some(blip) = created {
                        let handle = blip.handle();
                        if caps.can_text {
                            set_blip_text(gt, base, rvas, handle, &name);
                        }
                        let color = peer_color_hash(player_id);
                        let colored = if caps.can_color {
                            set_blip_color(gt, base, rvas, &blip, color)
                        } else {
                            false
                        };
                        let _ = ensure_blip_long_range(gt, base, rvas, handle);
                        with_world(|w| {
                            w.marker_blips.insert(handle);
                        });
                        self.live_blips.push(LiveMarkerBlip {
                            player_id,
                            name: name.clone(),
                            blip,
                        });
                        self.book.note_created_entity(player_id, ped, &name);
                        if self.logged_blip_created.insert(player_id) {
                            self.log_info(
                                ctx_logger,
                                format!(
                                    "[markers] created entity blip {handle:#x} (style={used_style:#x}, color={:#x}) for '{name}' (#{player_id})",
                                    if colored { color } else { 0 }
                                ),
                            );
                        }
                    } else {
                        self.book.note_entity_failed(player_id, ped, self.frame);
                        if self.logged_blip_failed.insert(player_id) {
                            self.log_warn(
                                ctx_logger,
                                format!(
                                    "[markers] entity blip create failed for '{name}' (#{player_id}, style={used_style:#x}); falling back to coords blip"
                                ),
                            );
                        }
                    }
                }
                BlipOp::CreateCoords {
                    player_id,
                    pos,
                    name,
                } => {
                    let (first, second) = pick_styles(self.primary_style_failed);
                    let mut used_style = first;
                    let mut created = create_coords_blip(gt, base, rvas, pos, first);
                    if created.is_none() && second != 0 && second != first {
                        self.primary_style_failed = true;
                        used_style = second;
                        created = create_coords_blip(gt, base, rvas, pos, second);
                    }
                    if let Some(blip) = created {
                        let handle = blip.handle();
                        if caps.can_text {
                            set_blip_text(gt, base, rvas, handle, &name);
                        }
                        let color = peer_color_hash(player_id);
                        let colored = if caps.can_color {
                            set_blip_color(gt, base, rvas, &blip, color)
                        } else {
                            false
                        };
                        let _ = ensure_blip_long_range(gt, base, rvas, handle);
                        with_world(|w| {
                            w.marker_blips.insert(handle);
                        });
                        self.live_blips.push(LiveMarkerBlip {
                            player_id,
                            name: name.clone(),
                            blip,
                        });
                        self.book.note_created_coords(player_id, pos, &name);
                        if self.logged_blip_created.insert(player_id) {
                            self.log_info(
                                ctx_logger,
                                format!(
                                    "[markers] created coords blip {handle:#x} (style={used_style:#x}, color={:#x}) for '{name}' (#{player_id})",
                                    if colored { color } else { 0 }
                                ),
                            );
                        }
                    } else {
                        self.book.note_coords_failed(player_id, self.frame);
                        if self.logged_blip_failed.insert(player_id) {
                            self.log_warn(
                                ctx_logger,
                                format!(
                                    "[markers] coords blip create failed for '{name}' (#{player_id}, style={used_style:#x})"
                                ),
                            );
                        }
                    }
                }
                BlipOp::MoveCoords { player_id, pos } => {
                    if let Some(entry) = self
                        .live_blips
                        .iter()
                        .find(|b| b.player_id == player_id && !b.blip.is_entity())
                    {
                        let _ = set_blip_coords(gt, base, rvas, entry.blip.handle(), pos);
                        self.book.note_moved_coords(player_id, pos);
                    }
                }
                BlipOp::SetName { player_id, name } => {
                    if let Some(entry) = self
                        .live_blips
                        .iter_mut()
                        .find(|b| b.player_id == player_id)
                    {
                        set_blip_text(gt, base, rvas, entry.blip.handle(), &name);
                        entry.name = name.clone();
                        self.book.note_named(player_id, &name);
                    }
                }
            }
        }
    }
}

impl Drop for MarkersModule {
    fn drop(&mut self) {
        if self.published_any_nameplates {
            clear_nameplates();
            self.published_any_nameplates = false;
        }
    }
}

fn is_game_paused(base: u64, rvas: &RvaTable) -> bool {
    if (base as usize) < USER_MIN_ADDR || rvas.g_is_game_paused == 0 {
        return false;
    }
    let Some(addr) = base.checked_add(rvas.g_is_game_paused) else {
        return false;
    };
    veh_read::<u8>(addr as usize).is_some_and(|v| v != 0)
}

impl SyncModule for MarkersModule {
    fn name(&self) -> &'static str {
        "markers"
    }

    fn attach_logger(&mut self, logger: LogHandle) {
        self.logger = Some(logger);
    }

    fn on_session_start(&mut self, info: &SessionStartInfo) {
        self.session_active = true;
        self.local_player_id = info.local_player_id;
        self.frame = 0;
        self.roster_names.clear();
        self.primary_style_failed = false;
        self.logged_blip_created.clear();
        self.logged_blip_failed.clear();
        self.logged_missing_blip_rvas = false;
        self.logged_missing_text_rvas = false;
        self.logged_cam_fail = false;
        if self.published_any_nameplates {
            clear_nameplates();
            self.published_any_nameplates = false;
        }
        with_world(|w| w.marker_blips.clear());
    }

    fn on_session_end(&mut self, _reason: &str) {
        self.session_active = false;
        self.local_player_id = 0;
        self.roster_names.clear();

        if self.published_any_nameplates {
            clear_nameplates();
            self.published_any_nameplates = false;
        }

        let on_game_thread = self.game_thread_id == Some(std::thread::current().id())
            && self.cached_title_base != 0;
        if on_game_thread
            && let Some(rvas) = self.cached_rvas.clone()
        {
            let base = self.cached_title_base;
            // SAFETY: `self.game_thread_id` was recorded inside `on_tick` while holding
            // `ctx.game: Some(&GameThread)` and matches the current thread.
            let gt = unsafe { GameThread::assert_current_thread() };
            self.destroy_all_blips_on_game_thread(&gt, base, &rvas);
        } else {
            // Never call game natives off-thread: defer any live blip teardown to the next game tick.
            let live = std::mem::take(&mut self.live_blips);
            self.deferred_destroys
                .extend(live.into_iter().map(|e| e.blip));
            self.book.clear();
            with_world(|w| w.marker_blips.clear());
        }
    }

    fn on_roster_change(&mut self, change: &RosterChange, roster: &[RosterPlayer]) {
        for p in roster {
            if p.id != 0 {
                self.roster_names.insert(p.id, p.name.clone());
            }
        }
        match change {
            RosterChange::Joined { player_id, name } => {
                if *player_id != 0 {
                    self.roster_names.insert(*player_id, name.clone());
                }
            }
            RosterChange::Left { player_id, .. } => {
                self.roster_names.remove(player_id);
            }
            RosterChange::Synced => {}
        }
    }

    fn on_tick(&mut self, ctx: &mut TickCtx<'_>) {
        if !self.session_active {
            return;
        }
        self.frame = self.frame.saturating_add(1);

        if ctx.game.is_some() && ctx.title_base != 0 {
            self.game_thread_id = Some(std::thread::current().id());
            if self.cached_title_base != ctx.title_base || self.cached_rvas.is_none() {
                self.cached_title_base = ctx.title_base;
                self.cached_rvas = Some(ctx.rvas.clone());
            }
        }

        if let Some(gt) = ctx.game
            && ctx.title_base != 0
        {
            self.drain_deferred_destroys(gt, ctx.title_base, ctx.rvas);
        }

        // Snapshot remote players from `SyncWorld` (written by `players` earlier this frame).
        let local_id = self.local_player_id;
        let remotes: Vec<(u16, u64, Option<RemotePlayerPos>)> = with_world(|w| {
            let mut ids: Vec<u16> = w
                .player_copies
                .keys()
                .chain(w.player_positions.keys())
                .copied()
                .filter(|&id| id != 0 && id != local_id)
                .collect();
            ids.sort_unstable();
            ids.dedup();
            ids.into_iter()
                .map(|id| {
                    let ent = w.player_copies.get(&id).map_or(0, |c| c.entity);
                    let pos = w.player_positions.get(&id).copied();
                    (id, ent, pos)
                })
                .collect()
        });

        // Fast ~0-cost path when no remote players are present.
        if remotes.is_empty() {
            if !self.live_blips.is_empty()
                && let Some(gt) = ctx.game
                && ctx.title_base != 0
            {
                self.step_blips(gt, ctx.title_base, ctx.rvas, &[], ctx.logger);
            }
            if self.published_any_nameplates {
                clear_nameplates();
                self.published_any_nameplates = false;
            }
            return;
        }

        let Some(gt) = ctx.game else {
            return;
        };
        if ctx.title_base == 0 {
            return;
        }

        self.pools.refresh_frame(ctx.title_base, ctx.rvas);
        let ped_slab = self.pools.peds.as_ref().map(|p| &p.slab);

        struct ResolvedPeer {
            player_id: u16,
            name: String,
            live_ped: u64,
            blip_pos: [f32; 3],
            head_pos: Option<[f32; 3]>,
        }

        let mut resolved = Vec::with_capacity(remotes.len());
        for (player_id, copy_ent, state_pos) in remotes {
            let name = self.resolve_player_name(player_id, &ctx.session.roster);
            let live_ped = if (copy_ent as usize) >= USER_MIN_ADDR {
                copy_ent
            } else {
                0
            };

            let live_xf = if live_ped != 0 {
                match ped_slab {
                    Some(slab) => read_matrix_in_slab(slab, live_ped as usize, ctx.rvas)
                        .or_else(|| read_matrix_veh(live_ped as usize, ctx.rvas)),
                    None => read_matrix_veh(live_ped as usize, ctx.rvas),
                }
            } else {
                None
            };
            let live_pos = live_xf.map(|t| t.pos).or_else(|| {
                (live_ped != 0)
                    .then(|| read_position_veh(live_ped as usize, ctx.rvas))
                    .flatten()
            });
            let live_up = live_xf.map(|t| t.up);

            let (fallback_pos, in_vehicle, crouched, dead) = match state_pos {
                Some(p) => (p.pos, p.in_vehicle, p.crouched, p.dead),
                None => ([f32::NAN; 3], false, false, false),
            };
            let blip_pos = live_pos
                .filter(|&p| is_valid_world_pos(p))
                .unwrap_or(fallback_pos);
            let head_pos =
                compute_head_anchor(live_pos, live_up, fallback_pos, in_vehicle, crouched, dead);

            resolved.push(ResolvedPeer {
                player_id,
                name,
                live_ped,
                blip_pos,
                head_pos,
            });
        }

        // 1. Reconcile long-range player blips (entity-attached preferred, coords fallback for far peers).
        let blip_targets: Vec<BlipTarget<'_>> = resolved
            .iter()
            .map(|p| BlipTarget {
                player_id: p.player_id,
                name: p.name.as_str(),
                live_ped: p.live_ped,
                pos: p.blip_pos,
            })
            .collect();
        self.step_blips(gt, ctx.title_base, ctx.rvas, &blip_targets, ctx.logger);

        // 2. Project and publish simple floating nameplates once per frame.
        if !nameplates_enabled() || is_game_paused(ctx.title_base, ctx.rvas) {
            if self.published_any_nameplates {
                clear_nameplates();
                self.published_any_nameplates = false;
            }
            return;
        }

        let Some(cam) = read_camera_frame(ctx.title_base, ctx.rvas) else {
            if !self.logged_cam_fail {
                self.logged_cam_fail = true;
                self.log_warn(
                    ctx.logger,
                    "[markers] nameplate projection skipped: unable to read valid camera matrix (cam_mat_base)",
                );
            }
            if self.published_any_nameplates {
                clear_nameplates();
                self.published_any_nameplates = false;
            }
            return;
        };

        let (vw, vh) = last_viewport_size();
        let candidates: Vec<(u16, &str, [f32; 3])> = resolved
            .iter()
            .filter_map(|p| p.head_pos.map(|h| (p.player_id, p.name.as_str(), h)))
            .collect();
        let visible = build_visible_nameplates(&cam, vw, vh, &candidates);
        if visible.is_empty() {
            if self.published_any_nameplates {
                clear_nameplates();
                self.published_any_nameplates = false;
            }
        } else {
            publish_nameplates(&visible);
            self.published_any_nameplates = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::modules;

    fn full_blip_caps() -> BlipCapabilities {
        BlipCapabilities {
            can_entity: true,
            can_coords: true,
            can_move: true,
            can_text: true,
            can_text_by_hash: true,
            can_color: true,
            can_sprite: true,
            can_scale: true,
        }
    }

    fn test_cam() -> CameraFrame {
        CameraFrame {
            pos: [0.0, 0.0, 0.0],
            right: [1.0, 0.0, 0.0],
            forward: [0.0, 1.0, 0.0],
            up: [0.0, 0.0, 1.0],
            vfov_deg: 60.0,
        }
    }

    #[test]
    fn markers_module_is_registered_after_players_and_before_mission_lock() {
        let mods = modules();
        let names: Vec<&str> = mods.iter().map(|m| m.name()).collect();
        let idx_players = names
            .iter()
            .position(|&n| n == "players")
            .expect("players registered");
        let idx_markers = names
            .iter()
            .position(|&n| n == "markers")
            .expect("markers registered");
        let idx_lock = names
            .iter()
            .position(|&n| n == "mission_lock")
            .expect("mission_lock registered");
        assert!(
            idx_players < idx_markers && idx_markers < idx_lock,
            "expected players < markers < mission_lock, got {names:?}"
        );
    }

    #[test]
    fn blip_book_handles_far_coords_upgrade_to_entity_move_rename_replace_and_leave() {
        let mut book = BlipBook::new();
        let caps = full_blip_caps();

        // 1. Far player without a live copy ped yet -> creates a coords blip immediately.
        let ops = book.plan(
            true,
            caps,
            1,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia",
                live_ped: 0,
                pos: [500.0, 600.0, 10.0],
            }],
        );
        assert_eq!(
            ops,
            vec![BlipOp::CreateCoords {
                player_id: 2,
                pos: [500.0, 600.0, 10.0],
                name: "Lucia".into(),
            }]
        );
        book.note_created_coords(2, [500.0, 600.0, 10.0], "Lucia");
        assert_eq!(book.tracked_kind(2), Some(BlipKind::Coords([500.0, 600.0, 10.0])));

        // 2. Tiny jitter (< COORDS_MOVE_THRESHOLD_M) does NOT spam SET_BLIP_COORDS.
        let ops = book.plan(
            true,
            caps,
            2,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia",
                live_ped: 0,
                pos: [500.2, 600.1, 10.0],
            }],
        );
        assert!(ops.is_empty());

        // 3. Far player moves 5 m -> MoveCoords emitted.
        let ops = book.plan(
            true,
            caps,
            3,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia",
                live_ped: 0,
                pos: [505.0, 600.0, 10.0],
            }],
        );
        assert_eq!(
            ops,
            vec![BlipOp::MoveCoords {
                player_id: 2,
                pos: [505.0, 600.0, 10.0],
            }]
        );
        book.note_moved_coords(2, [505.0, 600.0, 10.0]);

        // 4. Copy ped streams in -> upgrades coords blip to entity-attached blip.
        let ops = book.plan(
            true,
            caps,
            4,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia",
                live_ped: 0x2000_1111,
                pos: [505.0, 600.0, 10.0],
            }],
        );
        assert_eq!(
            ops,
            vec![
                BlipOp::Remove {
                    player_id: 2,
                    reason: "upgrading to entity blip",
                },
                BlipOp::CreateEntity {
                    player_id: 2,
                    ped: 0x2000_1111,
                    name: "Lucia".into(),
                },
            ]
        );
        book.note_created_entity(2, 0x2000_1111, "Lucia");
        assert_eq!(book.tracked_kind(2), Some(BlipKind::Entity(0x2000_1111)));

        // 5. Roster rename updates label in-place without recreating blip.
        let ops = book.plan(
            true,
            caps,
            5,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia Caminos",
                live_ped: 0x2000_1111,
                pos: [505.0, 600.0, 10.0],
            }],
        );
        assert_eq!(
            ops,
            vec![BlipOp::SetName {
                player_id: 2,
                name: "Lucia Caminos".into(),
            }]
        );
        book.note_named(2, "Lucia Caminos");

        // 6. Copy ped despawns while player moves far away -> falls back cleanly to coords blip.
        let ops = book.plan(
            true,
            caps,
            6,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia Caminos",
                live_ped: 0,
                pos: [900.0, 900.0, 12.0],
            }],
        );
        assert_eq!(
            ops,
            vec![
                BlipOp::Remove {
                    player_id: 2,
                    reason: "copy ped despawned",
                },
                BlipOp::CreateCoords {
                    player_id: 2,
                    pos: [900.0, 900.0, 12.0],
                    name: "Lucia Caminos".into(),
                },
            ]
        );
        book.note_created_coords(2, [900.0, 900.0, 12.0], "Lucia Caminos");

        // 7. Toggling blips off removes active blips cleanly.
        let ops = book.plan(
            false,
            caps,
            7,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia Caminos",
                live_ped: 0,
                pos: [900.0, 900.0, 12.0],
            }],
        );
        assert_eq!(
            ops,
            vec![BlipOp::Remove {
                player_id: 2,
                reason: "blips disabled",
            }]
        );
        book.note_removed(2);
        assert_eq!(book.active_count(), 0);

        // 8. Re-enabling and then player leaving removes cleanly without leak.
        let ops = book.plan(
            true,
            caps,
            8,
            &[BlipTarget {
                player_id: 2,
                name: "Lucia Caminos",
                live_ped: 0x2000_2222,
                pos: [10.0, 20.0, 5.0],
            }],
        );
        assert_eq!(ops.len(), 1);
        book.note_created_entity(2, 0x2000_2222, "Lucia Caminos");
        let ops = book.plan(true, caps, 9, &[]);
        assert_eq!(
            ops,
            vec![BlipOp::Remove {
                player_id: 2,
                reason: "player left",
            }]
        );
        book.note_removed(2);
        assert_eq!(book.active_count(), 0);
    }

    #[test]
    fn blip_book_falls_back_to_coords_when_entity_create_fails_and_recovers_on_vanish() {
        let mut book = BlipBook::new();
        let caps = full_blip_caps();

        let target = [BlipTarget {
            player_id: 5,
            name: "Jason",
            live_ped: 0x2000_5555,
            pos: [100.0, 200.0, 15.0],
        }];
        let ops = book.plan(true, caps, 10, &target);
        assert!(matches!(ops.as_slice(), [BlipOp::CreateEntity { .. }]));

        // Entity blip failed for this ped -> immediate coords fallback on the next tick.
        book.note_entity_failed(5, 0x2000_5555, 10);
        let ops = book.plan(true, caps, 11, &target);
        assert_eq!(
            ops,
            vec![BlipOp::CreateCoords {
                player_id: 5,
                pos: [100.0, 200.0, 15.0],
                name: "Jason".into(),
            }]
        );
        book.note_created_coords(5, [100.0, 200.0, 15.0], "Jason");

        // Vanish triggers immediate recreation on next tick.
        book.note_vanished(5, 20);
        let ops = book.plan(true, caps, 20, &target);
        assert!(matches!(ops.as_slice(), [BlipOp::CreateCoords { .. }]));

        // Coords create failure respects retry cooldown.
        book.note_coords_failed(5, 20);
        assert!(book.plan(true, caps, 20 + BLIP_RETRY_COOLDOWN_TICKS - 1, &target).is_empty());
        assert!(!book.plan(true, caps, 20 + BLIP_RETRY_COOLDOWN_TICKS, &target).is_empty());
    }

    #[test]
    fn head_anchor_and_visible_nameplates_filter_distance_frustum_and_sort_closest_first() {
        // Posture-aware head anchor prefers live_pos over fallback.
        let h_stand = compute_head_anchor(
            Some([1.0, 10.0, 2.0]),
            None,
            [99.0, 99.0, 99.0],
            false,
            false,
            false,
        )
        .expect("standing head");
        assert!((h_stand[2] - (2.0 + HEAD_OFFSET_STANDING_M)).abs() < 1e-4);

        let h_crouch = compute_head_anchor(None, None, [1.0, 10.0, 2.0], false, true, false)
            .expect("crouch fallback");
        assert!((h_crouch[2] - (2.0 + HEAD_OFFSET_CROUCHED_M)).abs() < 1e-4);

        let cam = test_cam();
        let peers = [
            (2u16, "FartherPeer", [0.0, 80.0, 0.0]),
            (3u16, "CloserPeer", [0.0, 15.0, 0.0]),
            (4u16, "BehindPeer", [0.0, -10.0, 0.0]),
            (5u16, "TooFarPeer", [0.0, 160.0, 0.0]),
            (6u16, "OffscreenPeer", [200.0, 10.0, 0.0]),
            (
                7u16,
                "PlayerWithAVeryLongNameThatExceedsTwentyFourCharacters",
                [1.0, 30.0, 0.0],
            ),
        ];

        let visible = build_visible_nameplates(&cam, 1920, 1080, &peers);
        assert_eq!(visible.len(), 3, "expected only 3 visible peers: {visible:?}");
        assert_eq!(visible[0].label, "CloserPeer");
        assert!(visible[1].label.ends_with("..."));
        assert!(visible[1].label.chars().count() <= 24);
        assert_eq!(visible[2].label, "FartherPeer");
    }

    #[test]
    fn toggle_setters_default_true_and_round_trip() {
        assert!(nameplates_enabled());
        assert!(player_blips_enabled());

        set_nameplates_enabled(false);
        set_player_blips_enabled(false);
        assert!(!nameplates_enabled());
        assert!(!player_blips_enabled());

        set_nameplates_enabled(true);
        set_player_blips_enabled(true);
        assert!(nameplates_enabled());
        assert!(player_blips_enabled());
    }
}
