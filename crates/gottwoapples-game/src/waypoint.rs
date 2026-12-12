// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the local player's map waypoint for `/tp` (teleport to waypoint) and finds safe ground
//! under it.
//!
//! The source order follows Tide's Trainer `read_active_waypoint` (confirmed working in game):
//! primary pause-map waypoint, the active waypoint `CBlip*`, the pause-map marker, the newest
//! `ADD MARKER` point of interest, the user waypoint pin, GPS route slots, the alternate map pin,
//! the scripted GPS waypoint, route-tagged blips in `g_BlipPool`, then the primary map blip.
//! The trainer's last two fallbacks (pause-map focus and cursor position) are left out because
//! they follow the map cursor rather than a placed waypoint.
//!
//! Pause-map waypoints are 2D: their stored height is often `0`, so [`landing_z`] asks the
//! game's world heightmap for the ground height instead.

use crate::entity::GameThread;
use crate::mem::{USER_MIN_ADDR, veh_read};
use crate::missions::backend::{
    RVA_MAP_MARKER_ACTIVE_ID, RVA_MAP_MARKER_POS, RVA_MAP_PIN_ALT_ACTIVE, RVA_MAP_PIN_ALT_POS,
    RVA_WAYPOINT_ACTIVE, RVA_WAYPOINT_BLIP_PTR, RVA_WAYPOINT_PIN_ACTIVE, RVA_WAYPOINT_PIN_POS,
    RVA_WAYPOINT_POS,
};
use crate::rva::RvaTable;

/// A waypoint read from game memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Waypoint {
    /// World position as stored by the game. The height (`pos[2]`) is often `0` for pause-map
    /// waypoints; use [`landing_z`] to get a safe height.
    pub pos: [f32; 3],
    /// Which game structure it came from (for the log).
    pub source: &'static str,
}

/// `CBlip` offsets (Tide's Trainer `read_cblip_pos_and_flags`).
const OFF_BLIP_POS: usize = 0x20;
const OFF_BLIP_ROUTE_FLAGS: usize = 0xB0;
const OFF_BLIP_STATE: usize = 0xC1;
const OFF_BLIP_ATTACHED_ENTITY: usize = 0x110;
/// `eBlipState` above this is an active blip.
const BLIP_STATE_ACTIVE_ABOVE: u8 = 3;
/// Route flag on GPS-routed blips (the waypoint and scripted objectives).
const BLIP_FLAG_ROUTE: u16 = 0x0400;
/// Second GPS route slot sits this far after `gps_route_slots_base`.
const GPS_ROUTE_SLOT1_DELTA: u64 = 0x1D0;
/// `g_BlipPool` free-slot mask offset.
const OFF_POOL_VALID_MASK: u64 = 0x30;

/// Whether `v` holds a finite, on-map position that is not at the origin (Tide's Trainer
/// `valid_xy`).
pub fn valid_waypoint_xyz(v: [f32; 4]) -> bool {
    v[..3].iter().all(|c| c.is_finite())
        && v[0].abs() < 20_000.0
        && v[1].abs() < 20_000.0
        && (v[0].abs() > 1.0 || v[1].abs() > 1.0)
}

fn addr(title_base: u64, rva: u64) -> Option<usize> {
    if title_base < USER_MIN_ADDR as u64 || rva == 0 {
        return None;
    }
    usize::try_from(title_base.checked_add(rva)?).ok()
}

fn read_at<T: Copy>(base: u64, off: u64) -> Option<T> {
    veh_read::<T>(usize::try_from(base.checked_add(off)?).ok()?)
}

/// Reads an `active flag == 1` / `[f32; 4]` position pair.
fn read_flag_slot(title_base: u64, active_rva: u64, pos_rva: u64) -> Option<[f32; 3]> {
    if veh_read::<u8>(addr(title_base, active_rva)?)? != 1 {
        return None;
    }
    let v = veh_read::<[f32; 4]>(addr(title_base, pos_rva)?)?;
    valid_waypoint_xyz(v).then_some([v[0], v[1], v[2]])
}

/// Reads an active `CBlip`'s position.
fn read_blip_pos(blip: u64) -> Option<[f32; 3]> {
    let b = usize::try_from(blip).ok()?;
    if b < USER_MIN_ADDR {
        return None;
    }
    if veh_read::<u8>(b.checked_add(OFF_BLIP_STATE)?)? <= BLIP_STATE_ACTIVE_ABOVE {
        return None;
    }
    let v = veh_read::<[f32; 4]>(b.checked_add(OFF_BLIP_POS)?)?;
    valid_waypoint_xyz(v).then_some([v[0], v[1], v[2]])
}

fn read_blip_ptr_global(title_base: u64, rva: u64) -> Option<[f32; 3]> {
    read_blip_pos(veh_read::<u64>(addr(title_base, rva)?)?)
}

/// Newest pause-map `ADD MARKER` point of interest in the `g_map_marker_mgr` Swiss table.
fn read_poi_marker(title_base: u64, rvas: &RvaTable) -> Option<[f32; 3]> {
    let k = |key: &str| rvas.get(key).unwrap_or(0);
    let (count_off, groups_off, g_stride, b_stride, e_off, e_stride, cnt_off, max_entries) = (
        k("map_marker_groups_count_off"),
        k("map_marker_groups_ptr_off"),
        k("map_marker_group_stride"),
        k("map_marker_bucket_stride"),
        k("map_marker_entries_off"),
        k("map_marker_entry_stride"),
        k("map_marker_count_off"),
        k("map_marker_max_entries"),
    );
    if count_off == 0
        || groups_off == 0
        || g_stride == 0
        || b_stride == 0
        || e_stride < 20
        || cnt_off == 0
        || max_entries == 0
    {
        return None;
    }
    let mgr = veh_read::<u64>(addr(title_base, rvas.get("g_map_marker_mgr")?)?)?;
    if (mgr as usize) < USER_MIN_ADDR {
        return None;
    }
    let group_count = read_at::<u32>(mgr, count_off)?;
    let groups = read_at::<u64>(mgr, groups_off)?;
    if group_count == 0 || group_count > 256 || (groups as usize) < USER_MIN_ADDR {
        return None;
    }
    let max_cnt = max_entries.min(256) as i32;
    let mut best: Option<(u32, [f32; 3])> = None;
    for g in 0..u64::from(group_count) {
        let Some(group) = groups.checked_add(g.checked_mul(g_stride)?) else {
            break;
        };
        let Some(ctrl) = read_at::<[u8; 16]>(group, 0) else {
            continue;
        };
        for j in 0..16u64 {
            if ctrl[j as usize] & 0x80 != 0 {
                continue; // empty or deleted slot
            }
            let Some(bucket) = group.checked_add(16).and_then(|p| p.checked_add(j * b_stride))
            else {
                continue;
            };
            let Some(count) = read_at::<i32>(bucket, cnt_off) else {
                continue;
            };
            if count <= 0 || count > max_cnt {
                continue;
            }
            let Some(entry) = bucket
                .checked_add(e_off)
                .and_then(|p| p.checked_add((count - 1) as u64 * e_stride))
            else {
                continue;
            };
            let (Some(v), Some(blip_id)) =
                (read_at::<[f32; 4]>(entry, 0), read_at::<u32>(entry, 16))
            else {
                continue;
            };
            if valid_waypoint_xyz(v) && best.is_none_or(|(prev, _)| blip_id >= prev) {
                best = Some((blip_id, [v[0], v[1], v[2]]));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// GPS route slots: `*(u8*)slot == 1` -> position at `+0x10` (or `+0x20`).
fn read_gps_route_slots(title_base: u64, rvas: &RvaTable) -> Option<[f32; 3]> {
    let base_rva = rvas.get("gps_route_slots_base").unwrap_or(0);
    let slot1 = if base_rva != 0 { base_rva.saturating_add(GPS_ROUTE_SLOT1_DELTA) } else { 0 };
    let slots = [
        base_rva,
        slot1,
        rvas.get("gps_route_slot0").unwrap_or(0),
        rvas.get("gps_route_slot1").unwrap_or(0),
    ];
    for rva in slots {
        let Some(a) = addr(title_base, rva) else { continue };
        if veh_read::<u8>(a) != Some(1) {
            continue;
        }
        for off in [0x10usize, 0x20] {
            if let Some(v) = a.checked_add(off).and_then(veh_read::<[f32; 4]>)
                && valid_waypoint_xyz(v)
            {
                return Some([v[0], v[1], v[2]]);
            }
        }
    }
    None
}

/// Route-tagged active blips in `g_BlipPool`, preferring ones not attached to an entity.
fn read_routed_pool_blip(title_base: u64, rvas: &RvaTable) -> Option<[f32; 3]> {
    let pool = veh_read::<u64>(addr(title_base, rvas.get("blip_pool")?)?)?;
    if (pool as usize) < USER_MIN_ADDR {
        return None;
    }
    let off = |key: &str, fallback: u64| rvas.get(key).unwrap_or(fallback);
    let storage = read_at::<u64>(pool, off("pool_storage", 0x00))?;
    let elem_size = read_at::<u32>(pool, off("pool_elem_size", 0x08))?;
    let max_count = read_at::<u32>(pool, off("pool_max_count", 0x0C))?;
    let flags_ptr = read_at::<u64>(pool, off("pool_flags", 0x28))?;
    if (storage as usize) < USER_MIN_ADDR
        || (flags_ptr as usize) < USER_MIN_ADDR
        || !(0xA0..=4096).contains(&elem_size)
        || !(1..=16_384).contains(&max_count)
    {
        return None;
    }
    let valid_mask = read_at::<u32>(pool, OFF_POOL_VALID_MASK).unwrap_or(0);
    let mut attached_routed = None;
    for i in 0..u64::from(max_count) {
        let Some(fl) = read_at::<u32>(flags_ptr, i * 4) else {
            break;
        };
        let used = if valid_mask != 0 { fl & valid_mask == valid_mask } else { fl != 0 };
        if !used {
            continue;
        }
        let blip = storage + i * u64::from(elem_size);
        if read_at::<u8>(blip, OFF_BLIP_STATE as u64).unwrap_or(0) <= BLIP_STATE_ACTIVE_ABOVE {
            continue;
        }
        if read_at::<u16>(blip, OFF_BLIP_ROUTE_FLAGS as u64).unwrap_or(0) & BLIP_FLAG_ROUTE == 0 {
            continue;
        }
        let Some(v) = read_at::<[f32; 4]>(blip, OFF_BLIP_POS as u64) else {
            continue;
        };
        if !valid_waypoint_xyz(v) {
            continue;
        }
        let attached = read_at::<u64>(blip, OFF_BLIP_ATTACHED_ENTITY as u64)
            .is_some_and(|p| (p as usize) >= USER_MIN_ADDR);
        if !attached {
            return Some([v[0], v[1], v[2]]);
        }
        attached_routed.get_or_insert([v[0], v[1], v[2]]);
    }
    attached_routed
}

/// Reads the active map waypoint on the game thread, or `None` if no waypoint is set.
pub fn read_waypoint(_gt: &GameThread, title_base: u64, rvas: &RvaTable) -> Option<Waypoint> {
    if title_base < USER_MIN_ADDR as u64 {
        return None;
    }
    let get = |key: &str, fallback: u64| rvas.get(key).unwrap_or(fallback);
    let found = |pos: [f32; 3], source: &'static str| Some(Waypoint { pos, source });

    if let Some(p) = read_flag_slot(
        title_base,
        get("waypoint_active", RVA_WAYPOINT_ACTIVE),
        get("waypoint_pos", RVA_WAYPOINT_POS),
    ) {
        return found(p, "waypoint");
    }
    if let Some(p) = read_blip_ptr_global(title_base, get("waypoint_blip_ptr", RVA_WAYPOINT_BLIP_PTR))
    {
        return found(p, "waypoint blip");
    }
    if let (Some(a_id), Some(a_pos)) = (
        addr(title_base, get("map_marker_active_id", RVA_MAP_MARKER_ACTIVE_ID)),
        addr(title_base, get("map_marker_pos", RVA_MAP_MARKER_POS)),
    ) && veh_read::<u32>(a_id).is_some_and(|id| id != 0)
        && let Some(v) = veh_read::<[f32; 4]>(a_pos)
        && valid_waypoint_xyz(v)
    {
        return found([v[0], v[1], v[2]], "map marker");
    }
    if let Some(p) = read_poi_marker(title_base, rvas) {
        return found(p, "map POI marker");
    }
    if let Some(p) = read_flag_slot(
        title_base,
        get("waypoint_pin_active", RVA_WAYPOINT_PIN_ACTIVE),
        get("waypoint_pin_pos", RVA_WAYPOINT_PIN_POS),
    ) {
        return found(p, "waypoint pin");
    }
    if let Some(p) = read_gps_route_slots(title_base, rvas) {
        return found(p, "GPS route");
    }
    if let Some(p) = read_flag_slot(
        title_base,
        get("map_pin_alt_active", RVA_MAP_PIN_ALT_ACTIVE),
        get("map_pin_alt_pos", RVA_MAP_PIN_ALT_POS),
    ) {
        return found(p, "alternate map pin");
    }
    if let (Some(a_act), Some(a_pos)) = (
        addr(title_base, get("gps_waypoint_active", 0)),
        addr(title_base, get("gps_waypoint_pos", 0)),
    ) && veh_read::<u8>(a_act).is_some_and(|b| b != 0)
        && let Some(v) = veh_read::<[f32; 4]>(a_pos)
        && valid_waypoint_xyz(v)
    {
        return found([v[0], v[1], v[2]], "GPS waypoint");
    }
    if let Some(p) = read_routed_pool_blip(title_base, rvas) {
        return found(p, "routed blip");
    }
    if let Some(p) = read_blip_ptr_global(title_base, get("primary_map_blip_ptr", 0)) {
        return found(p, "primary map blip");
    }
    None
}

/// Ground height from the game's world heightmap at `(x, y)` (always resident, coarse away from
/// the player). `None` if the address is missing or the answer looks wrong.
pub fn world_height_at(_gt: &GameThread, title_base: u64, rvas: &RvaTable, x: f32, y: f32) -> Option<f32> {
    if !x.is_finite() || !y.is_finite() || x.abs() >= 60_000.0 || y.abs() >= 60_000.0 {
        return None;
    }
    let f_addr = addr(title_base, rvas.get("get_world_height_at_xy")?)?;
    // SAFETY: caller holds `&GameThread`; `get_world_height_at_xy` is a verified pure
    // `fn(f32, f32) -> f32` heightmap sampler (used by Tide's Trainer waypoint teleport).
    let f: extern "system" fn(f32, f32) -> f32 = unsafe { core::mem::transmute(f_addr) };
    let h = f(x, y);
    (h.is_finite() && (-30.0..=1500.0).contains(&h)).then_some(h)
}

/// Height above a waypoint's ground height to place the player, so they stand on the ground
/// instead of dropping onto it (same clearance as Tide's Trainer).
pub const LANDING_CLEARANCE_M: f32 = 1.2;

/// Whether a stored waypoint height is a real ground height. Pause-map pins with no height store
/// exactly `0` or a large negative sentinel (e.g. `-200`).
pub fn has_real_height(z: f32) -> bool {
    z.is_finite() && (-50.0..=1500.0).contains(&z) && z.abs() > 0.05
}

/// Picks the height to land at for a waypoint whose stored height is `stored_z`.
///
/// A real stored height wins: in game the map marker's height is the actual ground, while the
/// world heightmap (`ground`) is coarse and can read tens of metres higher (rooftops, terrain
/// tiles), which dropped players from the sky. The heightmap is only used when the waypoint has
/// no height, then the player's own height (`fallback_z`).
pub fn choose_landing_z(stored_z: f32, ground: Option<f32>, fallback_z: f32) -> f32 {
    if has_real_height(stored_z) {
        return stored_z + LANDING_CLEARANCE_M;
    }
    match ground {
        Some(g) => g.max(0.0) + LANDING_CLEARANCE_M,
        None => fallback_z.clamp(15.0, 90.0),
    }
}

/// Safe landing height for a waypoint at `pos` (see [`choose_landing_z`]).
pub fn landing_z(gt: &GameThread, title_base: u64, rvas: &RvaTable, pos: [f32; 3], fallback_z: f32) -> f32 {
    choose_landing_z(pos[2], world_height_at(gt, title_base, rvas, pos[0], pos[1]), fallback_z)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waypoint_validation_rejects_origin_nan_and_far_values() {
        assert!(valid_waypoint_xyz([120.0, -340.0, 12.0, 0.0]));
        assert!(valid_waypoint_xyz([120.0, -340.0, 0.0, 0.0]));
        assert!(!valid_waypoint_xyz([0.5, 0.5, 15.0, 0.0]));
        assert!(!valid_waypoint_xyz([f32::NAN, 1.0, 1.0, 0.0]));
        assert!(!valid_waypoint_xyz([25_000.0, 10.0, 1.0, 0.0]));
    }

    fn close(got: f32, want: f32) {
        assert!((got - want).abs() < 1e-4, "got {got}, want {want}");
    }

    #[test]
    fn landing_height_uses_ground_for_flat_waypoints_and_trusts_real_heights() {
        // Real stored heights (seen in game: map marker z 4.1 / 3.4 / 2.9) are used as is,
        // even when the coarse heightmap reads much higher (it read ~30 m for the 3.4 m one).
        close(choose_landing_z(3.4, Some(30.2), 20.0), 4.6);
        close(choose_landing_z(4.1, Some(8.1), 20.0), 5.3);
        close(choose_landing_z(120.0, Some(40.0), 20.0), 121.2);
        close(choose_landing_z(-3.0, Some(10.0), 20.0), -1.8);
        // No stored height (z = 0 or a sentinel): heightmap, else the player's height.
        close(choose_landing_z(0.0, Some(40.0), 20.0), 41.2);
        close(choose_landing_z(-200.0, Some(-5.0), 20.0), 1.2);
        close(choose_landing_z(0.0, None, 200.0), 90.0);
        close(choose_landing_z(-200.0, None, 30.0), 30.0);
        assert!(!has_real_height(0.0) && !has_real_height(-200.0) && !has_real_height(f32::NAN));
    }
}
