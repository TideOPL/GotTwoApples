// SPDX-License-Identifier: GPL-3.0-or-later
//! Vehicle seat decision table and game-thread seat warp / detach / hide helpers.
//!
//! Pure decision logic ([`decide_vehicle_seat`]) is separated from RAGE engine natives so
//! every on-foot <-> seated <-> waiting-for-car-copy transition is deterministically unit-tested
//! without a live game.

use std::time::Duration;

use gottwoapples_game::entity::{GameThread, ScriptHandle, get_script_handle, set_position_light, teleport_entity};
use gottwoapples_game::mem::{PoolSlab, USER_MIN_ADDR, veh_read};
use gottwoapples_game::ped::{PedContext, rvas as ped_rvas};
use gottwoapples_game::vehicle::logical_to_raw_seat;

/// Cooldown between repeated seat-warp attempts if an initial warp did not take.
pub const SEAT_RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// Maximum supported passenger seat index (`0` = driver/pilot, `1..=15` = passengers).
pub const MAX_SEAT_INDEX: u8 = 15;
/// Distance above which a hidden waiting-for-vehicle copy uses full teleport instead of light move.
const HIDDEN_TELEPORT_DIST_M: f32 = 12.0;

/// Pure inputs to the per-tick remote-player vehicle seat decision table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeatInput {
    /// Whether the remote player's sampled state reports being inside a vehicle.
    pub remote_in_vehicle: bool,
    /// Network id of the vehicle from `PlayerState::vehicle_net_id` (`0` = unknown).
    pub vehicle_net_id: u32,
    /// Target normalized seat (`0` = driver, `1+` = passenger).
    pub seat: u8,
    /// Resolved remote vehicle copy entity from `world.vehicle_entity(vehicle_net_id)`.
    pub resolved_vehicle_entity: Option<u64>,
    /// Whether `resolved_vehicle_entity` is currently live in the vehicle pool slab.
    pub vehicle_is_live: bool,
    /// Entity pointer of the vehicle this ped copy is currently seated in (`0` = none).
    pub currently_seated_veh: u64,
    /// Network id of the vehicle this ped copy was seated into (`None` if not seated / unknown).
    pub currently_seated_net_id: Option<u32>,
    /// Seat index this ped copy is currently seated in.
    pub currently_seated_seat: Option<u8>,
    /// Whether this ped copy is currently hidden (alpha 0, no collision, frozen) waiting for a car.
    pub currently_hidden: bool,
    /// True when the local player currently occupies `(vehicle_net_id, seat)` (guard against
    /// warping a remote copy into the exact seat the local player is sitting in).
    pub local_occupies_same_seat: bool,
    /// True when the retry cooldown since the last warp attempt has elapsed.
    pub seat_retry_due: bool,
    /// Last known / interpolated world position of the remote player.
    pub target_pos: [f32; 3],
    /// Whether the vehicle this copy is seated in (`currently_seated_veh`) is still live.
    pub seated_vehicle_live: bool,
    /// True while the remote's vehicle has been unresolved/not live for less than
    /// [`SEAT_LOST_GRACE`]: keeps a seated copy in its live car during a switch to another
    /// vehicle whose copy has not spawned yet.
    pub seat_lost_grace: bool,
    /// True while `!remote_in_vehicle` has lasted for less than [`SEAT_EXIT_GRACE`]:
    /// ignores brief packet/flag flickers while the seated vehicle is still live so the
    /// copy only detaches when the remote really left the car.
    pub seat_exit_grace: bool,
}

/// How long a seated copy stays in its car while switching to another unresolved vehicle copy.
pub const SEAT_LOST_GRACE: Duration = Duration::from_millis(2_000);
/// Brief debounce before pulling a copy out of a live vehicle when `remote_in_vehicle` drops.
pub const SEAT_EXIT_GRACE: Duration = Duration::from_millis(400);

/// Action returned by [`decide_vehicle_seat`] for the game-thread executor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SeatDecision {
    /// Remote player is on foot and copy is already on foot & visible.
    OnFoot,
    /// Remote player exited a vehicle; detach copy from vehicle (and unhide if needed) and drop
    /// back to on-foot locomotion sync.
    DetachToOnFoot { unhide: bool },
    /// Remote player exited a vehicle while we were still hiding the copy waiting for the car;
    /// restore visibility/collision/physics and drop back to on-foot sync.
    UnhideToOnFoot,
    /// Target vehicle copy is live: warp (or re-seat) the copy into `(veh_entity, seat)`.
    WarpIntoSeat {
        veh_entity: u64,
        seat: u8,
        unhide_first: bool,
    },
    /// Copy is already seated in the target `(veh_entity, seat)`; keep seated and skip on-foot walk.
    KeepInSeat { veh_entity: u64, seat: u8 },
    /// Remote player is in a vehicle whose copy vanished while we were seated in it: detach and
    /// hide near `pos` until the vehicle copy respawns.
    DetachAndHide { pos: [f32; 3] },
    /// Remote player is in a vehicle whose copy is not spawned yet (or `vehicle_net_id == 0`):
    /// hide near `pos` (applying alpha/collision/freeze flags on entry) until the car spawns.
    HideNearPosition {
        pos: [f32; 3],
        apply_hide_flags: bool,
    },
}

impl SeatDecision {
    /// Returns `true` when on-foot movement (`apply_copy_movement`) should run this tick.
    #[inline]
    pub const fn run_on_foot_movement(self) -> bool {
        matches!(
            self,
            Self::OnFoot | Self::DetachToOnFoot { .. } | Self::UnhideToOnFoot
        )
    }
}

/// Deterministic decision table mapping [`SeatInput`] to [`SeatDecision`].
pub fn decide_vehicle_seat(i: &SeatInput) -> SeatDecision {
    if !i.remote_in_vehicle {
        if i.currently_seated_veh != 0 {
            if i.seated_vehicle_live
                && i.seat_exit_grace
                && !i.currently_hidden
                && !i.local_occupies_same_seat
            {
                return SeatDecision::KeepInSeat {
                    veh_entity: i.currently_seated_veh,
                    seat: i.currently_seated_seat.unwrap_or(0),
                };
            }
            return SeatDecision::DetachToOnFoot {
                unhide: i.currently_hidden,
            };
        }
        if i.currently_hidden {
            return SeatDecision::UnhideToOnFoot;
        }
        return SeatDecision::OnFoot;
    }

    let valid_seat = i.seat <= MAX_SEAT_INDEX;
    let target_veh = i
        .resolved_vehicle_entity
        .filter(|&v| v != 0 && i.vehicle_is_live && valid_seat && !i.local_occupies_same_seat);

    match target_veh {
        Some(veh_entity) => {
            let same_seat = i.currently_seated_veh == veh_entity
                && i.currently_seated_seat == Some(i.seat);
            if same_seat && !i.currently_hidden {
                return SeatDecision::KeepInSeat {
                    veh_entity,
                    seat: i.seat,
                };
            }
            if !i.seat_retry_due {
                // Previous warp attempt for this vehicle/seat failed and is cooling down;
                // stay hidden near the vehicle until the retry interval elapses.
                return SeatDecision::HideNearPosition {
                    pos: i.target_pos,
                    apply_hide_flags: !i.currently_hidden,
                };
            }
            SeatDecision::WarpIntoSeat {
                veh_entity,
                seat: i.seat,
                unhide_first: i.currently_hidden,
            }
        }
        None => {
            if i.local_occupies_same_seat {
                if i.currently_seated_veh != 0 {
                    return SeatDecision::DetachAndHide { pos: i.target_pos };
                }
                return SeatDecision::HideNearPosition {
                    pos: i.target_pos,
                    apply_hide_flags: !i.currently_hidden,
                };
            }
            // While the vehicle we are ALREADY seated in is live and the remote is still in
            // the same vehicle (or temporarily reports `net_id == 0`), keep the copy seated
            // even if the `SyncWorld.vehicle_copies` lookup misses past `SEAT_LOST_GRACE`.
            // Only detach after `SEAT_LOST_GRACE` if the remote moved to a different `net_id`.
            let same_or_unknown_net_id = i.vehicle_net_id == 0
                || i.currently_seated_net_id == Some(i.vehicle_net_id);
            if i.currently_seated_veh != 0
                && i.seated_vehicle_live
                && !i.currently_hidden
                && (same_or_unknown_net_id || i.seat_lost_grace)
            {
                SeatDecision::KeepInSeat {
                    veh_entity: i.currently_seated_veh,
                    seat: i.currently_seated_seat.unwrap_or(i.seat),
                }
            } else if i.currently_seated_veh != 0 {
                SeatDecision::DetachAndHide { pos: i.target_pos }
            } else {
                SeatDecision::HideNearPosition {
                    pos: i.target_pos,
                    apply_hide_flags: !i.currently_hidden,
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Game-thread seat warp, detach, hide & unhide helpers
// ---------------------------------------------------------------------------

/// Resolves a vehicle's internal driver seat index (`sm + veh_seat_list_off`, fallback `0`).
fn resolve_driver_seat_idx(gt: &GameThread, ctx: &PedContext<'_>, veh: u64) -> i32 {
    let r_sm = ped_rvas::resolve_rva(
        ctx.rvas,
        "get_veh_seat_mgr",
        ped_rvas::RVA_GET_VEH_SEAT_MGR,
    );
    if ctx.base == 0 || r_sm == 0 || (veh as usize) < USER_MIN_ADDR {
        return 0;
    }
    let veh_id = match ctx.veh_slab {
        Some(slab) => slab
            .read_field_in_entity::<u32>(veh as usize, ctx.rvas.ped_entity_id as usize)
            .or_else(|| {
                (veh as usize)
                    .checked_add(ctx.rvas.ped_entity_id as usize)
                    .and_then(veh_read::<u32>)
            }),
        None => (veh as usize)
            .checked_add(ctx.rvas.ped_entity_id as usize)
            .and_then(veh_read::<u32>),
    };
    let Some(veh_id) = veh_id.filter(|&id| id != 0) else {
        return 0;
    };
    let _ = gt;
    // SAFETY: verified 1-arg ECS component lookup `get_veh_seat_mgr(u32 ent_id) -> comp*`.
    let get_sm: extern "system" fn(u32) -> u64 =
        unsafe { core::mem::transmute((ctx.base + r_sm) as usize) };
    let sm = get_sm(veh_id);
    if (sm as usize) < USER_MIN_ADDR {
        return 0;
    }
    veh_read::<i8>((sm + ctx.rvas.veh_seat_list_off) as usize)
        .filter(|&ds| (0..=16).contains(&ds))
        .map_or(0, i32::from)
}

/// Warps a remote player ped copy into `(veh, seat)` on the game thread (`0` = driver/pilot).
///
/// Mirrors the proven `warp_any_ped_into_vehicle` recipe from `src/hook.rs:16878`:
/// 1. Unlocks `veh` via `veh_set_lock_flag(&vh, 1)` so locked cars never reject or eject.
/// 2. Calls `set_ped_into_vehicle_direct(ped, veh, 0, internal_seat)` when available.
/// 3. Falls back to `get_ped_seat_warp_comp(ped)` + `warp_ped_into_vehicle(comp, veh, internal_seat, 0x10, -1.0)`.
pub fn warp_ped_into_vehicle_seat(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    veh: u64,
    seat: u8,
) -> bool {
    if ctx.base == 0 || (ped as usize) < USER_MIN_ADDR || (veh as usize) < USER_MIN_ADDR {
        return false;
    }
    let driver_raw = resolve_driver_seat_idx(gt, ctx, veh);
    let internal_seat = if seat == 0 {
        driver_raw
    } else {
        logical_to_raw_seat(seat, driver_raw.clamp(0, 15) as u8)
    };

    let fn_unlock = ped_rvas::resolve_rva(
        ctx.rvas,
        "veh_set_lock_flag",
        ped_rvas::RVA_VEH_SET_LOCK_FLAG,
    );
    if fn_unlock != 0
        && let Some(vh) = get_script_handle(gt, ctx.base, ctx.rvas, veh)
    {
        // SAFETY: verified `veh_set_lock_flag(*const ScriptHandle, u32)` on main thread.
        let unlock: extern "system" fn(*const ScriptHandle, u32) =
            unsafe { core::mem::transmute((ctx.base + fn_unlock) as usize) };
        unlock(&vh, 1);
    }

    let fn_direct = ped_rvas::resolve_rva(
        ctx.rvas,
        "set_ped_into_vehicle_direct",
        ped_rvas::RVA_SET_PED_INTO_VEHICLE_DIRECT,
    );
    if fn_direct != 0 {
        // SAFETY: verified 4-arg `SET_PED_INTO_VEHICLE_DIRECT(CPed*, CVehicle*, 0, seat)` on main thread.
        let set_into: extern "system" fn(u64, u64, u8, i32) =
            unsafe { core::mem::transmute((ctx.base + fn_direct) as usize) };
        set_into(ped, veh, 0, internal_seat);
        return true;
    }

    let fn_comp = ped_rvas::resolve_rva(
        ctx.rvas,
        "get_ped_seat_warp_comp",
        ped_rvas::RVA_GET_PED_SEAT_WARP_COMP,
    );
    let fn_warp = ped_rvas::resolve_rva(
        ctx.rvas,
        "warp_ped_into_vehicle",
        ped_rvas::RVA_WARP_PED_INTO_VEHICLE,
    );
    if fn_comp != 0 && fn_warp != 0 {
        // SAFETY: verified 1-arg `GetPedSeatWarpComp(CPed*) -> comp*` + 5-arg `WarpPedIntoVehicle`.
        let get_comp: extern "system" fn(u64) -> u64 =
            unsafe { core::mem::transmute((ctx.base + fn_comp) as usize) };
        let comp = get_comp(ped);
        if (comp as usize) >= USER_MIN_ADDR {
            let warp: extern "system" fn(u64, u64, i32, u64, f32) =
                unsafe { core::mem::transmute((ctx.base + fn_warp) as usize) };
            warp(comp, veh, internal_seat, 0x10u64, -1.0);
            return true;
        }
    }

    false
}

/// Detaches a ped copy from its current vehicle on the game thread.
///
/// `ped_detach_from_vehicle` (`0x078D0C0`) takes the ped's SEAT COMPONENT
/// (`get_ped_seat_warp_comp(ped)`), not the ped: passing the ped made the game read
/// `[ped + 8] & !0xF` as an entity and crash on `+0x9C` (Gate 2 crash on join, read of `0xffc`).
/// Same call as the trainer's working version (`src/hook.rs` `detach_ped_from_vehicle`), with
/// its `0x4_0000_0000` flags. Safe on a ped that is not in a vehicle.
pub fn detach_ped_from_vehicle(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64) {
    if ctx.base == 0 || (ped as usize) < USER_MIN_ADDR {
        return;
    }
    let fn_comp = ped_rvas::resolve_rva(
        ctx.rvas,
        "get_ped_seat_warp_comp",
        ped_rvas::RVA_GET_PED_SEAT_WARP_COMP,
    );
    let fn_detach = ped_rvas::resolve_rva(
        ctx.rvas,
        "ped_detach_from_vehicle",
        ped_rvas::RVA_PED_DETACH_FROM_VEHICLE,
    );
    if fn_comp == 0 || fn_detach == 0 {
        return;
    }
    // SAFETY: verified 1-arg `GetPedSeatWarpComp(CPed*) -> comp*` on the main thread.
    let get_comp: extern "system" fn(u64) -> u64 =
        unsafe { core::mem::transmute((ctx.base + fn_comp) as usize) };
    let comp = get_comp(ped);
    if (comp as usize) < USER_MIN_ADDR {
        return;
    }
    // SAFETY: `ped_detach_from_vehicle(seat_comp*, u64 flags)` as the trainer calls it.
    let detach: extern "system" fn(u64, u64) =
        unsafe { core::mem::transmute((ctx.base + fn_detach) as usize) };
    detach(comp, 0x0000_0004_0000_0000);
}

/// Hides a ped copy while its remote vehicle copy has not spawned yet: alpha 0, collision off,
/// physics frozen so it cannot collide with traffic or fall through the world.
pub fn hide_ped_copy(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64) {
    if ctx.base == 0 || (ped as usize) < USER_MIN_ADDR {
        return;
    }
    if let Some(rva) = ctx.rvas.get("set_entity_alpha") {
        // SAFETY: verified `set_entity_alpha(CEntity*, u32 alpha=0, u8 skin=0)` on main thread.
        let f: extern "system" fn(u64, u32, u8) =
            unsafe { core::mem::transmute((ctx.base + rva) as usize) };
        f(ped, 0, 0);
    }
    if ctx.rvas.fn_set_entity_collision != 0 {
        // SAFETY: verified `CEntity::SetCollision(CEntity*, toggle=0, keep_physics=1, record=1)`.
        let f: extern "system" fn(u64, u8, u8, u8) =
            unsafe { core::mem::transmute((ctx.base + ctx.rvas.fn_set_entity_collision) as usize) };
        f(ped, 0, 1, 1);
    }
    if ctx.rvas.fn_phys_freeze != 0 {
        // SAFETY: verified `phys_freeze(CEntity*)` on main thread.
        let f: extern "system" fn(u64) =
            unsafe { core::mem::transmute((ctx.base + ctx.rvas.fn_phys_freeze) as usize) };
        f(ped);
    }
}

/// Restores a previously hidden ped copy back to normal visibility, collision, and physics.
pub fn unhide_ped_copy(_gt: &GameThread, ctx: &PedContext<'_>, ped: u64) {
    if ctx.base == 0 || (ped as usize) < USER_MIN_ADDR {
        return;
    }
    let reset_alpha_rva = ped_rvas::resolve_rva(
        ctx.rvas,
        "reset_entity_alpha",
        ped_rvas::RVA_RESET_ENTITY_ALPHA,
    );
    if reset_alpha_rva != 0 {
        // SAFETY: verified `reset_entity_alpha(CEntity*)` on main thread.
        let f: extern "system" fn(u64) =
            unsafe { core::mem::transmute((ctx.base + reset_alpha_rva) as usize) };
        f(ped);
    }
    if ctx.rvas.fn_set_entity_collision != 0 {
        // SAFETY: verified `CEntity::SetCollision(CEntity*, toggle=1, keep_physics=1, record=1)`.
        let f: extern "system" fn(u64, u8, u8, u8) =
            unsafe { core::mem::transmute((ctx.base + ctx.rvas.fn_set_entity_collision) as usize) };
        f(ped, 1, 1, 1);
    }
    if ctx.rvas.fn_phys_unfreeze != 0 {
        // SAFETY: verified `phys_unfreeze(CEntity*)` on main thread.
        let f: extern "system" fn(u64) =
            unsafe { core::mem::transmute((ctx.base + ctx.rvas.fn_phys_unfreeze) as usize) };
        f(ped);
    }
}

/// Moves a hidden ped copy near `pos` so its attached entity blip stays with the remote player
/// while waiting for the vehicle copy to spawn.
pub fn park_hidden_ped_near(
    gt: &GameThread,
    ctx: &PedContext<'_>,
    ped: u64,
    here: Option<[f32; 3]>,
    pos: [f32; 3],
) {
    if ctx.base == 0 || (ped as usize) < USER_MIN_ADDR || !pos.iter().all(|v| v.is_finite()) {
        return;
    }
    let far = here.is_some_and(|h| {
        let dx = pos[0] - h[0];
        let dy = pos[1] - h[1];
        let dz = pos[2] - h[2];
        (dx * dx + dy * dy + dz * dz).sqrt() > HIDDEN_TELEPORT_DIST_M
    });
    if far {
        let _ = teleport_entity(gt, ctx.ped_slab, ctx.base, ctx.rvas, ped, pos, None, true);
    } else {
        let _ = set_position_light(gt, ctx.ped_slab, ped, pos);
    }
}

/// Checks via O(1) Tier 1 pool-slab liveness whether `veh` is live in `veh_slab`.
#[inline]
pub fn is_vehicle_live(veh_slab: Option<&PoolSlab>, veh: u64) -> bool {
    if (veh as usize) < USER_MIN_ADDR {
        return false;
    }
    match veh_slab {
        Some(slab) => slab.slot_if_live(veh as usize, None).is_some(),
        None => true,
    }
}
